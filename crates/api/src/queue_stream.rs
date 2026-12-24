use sqlx::{PgPool, postgres::PgListener};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, SemaphorePermit, watch};
use uuid::Uuid;

/// Enough for a few tabs. One account must not use up every stream.
const STREAMS_PER_ACCOUNT: usize = 4;

type SubscriberKey = (Uuid, Uuid);
type Subscribers = HashMap<SubscriberKey, watch::Sender<()>>;

#[derive(Clone)]
pub struct QueueStreams {
    subscribers: Arc<Mutex<Subscribers>>,
    slots: Arc<Semaphore>,
    shutdown: watch::Sender<bool>,
    max_age: Duration,
    refresh_slots: Arc<Semaphore>,
}

impl Default for QueueStreams {
    fn default() -> Self {
        Self::new(128, Duration::from_secs(30)).expect("valid default stream limits")
    }
}

impl QueueStreams {
    pub fn new(max_streams: usize, max_age: Duration) -> Result<Self, &'static str> {
        if !(1..=Semaphore::MAX_PERMITS).contains(&max_streams) {
            return Err("QUEUE_MAX_STREAMS must be positive and fit semaphore capacity");
        }
        if !(Duration::from_secs(1)..=Duration::from_secs(3600)).contains(&max_age) {
            return Err("QUEUE_STREAM_MAX_AGE_SECONDS must be within 1..=3600");
        }
        Ok(Self {
            subscribers: Arc::default(),
            slots: Arc::new(Semaphore::new(max_streams)),
            shutdown: watch::channel(false).0,
            max_age,
            refresh_slots: Arc::new(Semaphore::new(2)),
        })
    }

    pub(crate) fn subscribe(&self, run: Uuid, owner: Uuid) -> Option<Subscription> {
        let key = (run, owner);
        let mut subscribers = self.subscribers.lock().expect("queue subscribers");
        let open: usize = subscribers
            .iter()
            .filter(|((_, id), _)| *id == owner)
            .map(|(_, sender)| sender.receiver_count())
            .sum();
        if open >= STREAMS_PER_ACCOUNT {
            return None;
        }
        let permit = self.slots.clone().try_acquire_owned().ok()?;
        let updates = subscribers
            .entry(key)
            .or_insert_with(|| watch::channel(()).0)
            .subscribe();
        crate::metrics::QUEUE_STREAMS.inc();
        Some(Subscription {
            subscribers: self.subscribers.clone(),
            key,
            updates: Some(updates),
            _permit: permit,
        })
    }

    pub fn stop(&self) {
        self.slots.close();
        self.shutdown.send_replace(true);
    }

    pub(crate) fn shutdown(&self) -> watch::Receiver<bool> {
        self.shutdown.subscribe()
    }

    pub(crate) fn max_age(&self) -> Duration {
        self.max_age
    }

    pub(crate) async fn refresh_slot(&self) -> SemaphorePermit<'_> {
        self.refresh_slots
            .acquire()
            .await
            .expect("refresh semaphore stays open")
    }

    pub async fn listen(&self, pool: &PgPool) {
        loop {
            if let Err(error) = self.receive(pool).await {
                tracing::error!(%error,"queue notification listener reconnecting");
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    async fn receive(&self, pool: &PgPool) -> Result<(), sqlx::Error> {
        let mut listener = PgListener::connect_with(pool).await?;
        listener.eager_reconnect(false);
        listener.listen("railway_queue_admitted_v1").await?;
        // A disconnect can lose notifications. After LISTEN is active, ask all
        // local subscribers to reconcile once against durable state.
        for subscriber in self.subscribers.lock().expect("queue subscribers").values() {
            subscriber.send_replace(());
        }
        while let Some(message) = listener.try_recv().await? {
            if let Some((run, owner)) = message.payload().split_once('/')
                && let (Ok(run), Ok(owner)) = (run.parse(), owner.parse())
                && let Some(s) = self
                    .subscribers
                    .lock()
                    .expect("queue subscribers")
                    .get(&(run, owner))
            {
                s.send_replace(());
            }
        }
        Ok(())
    }
}

pub(crate) struct Subscription {
    subscribers: Arc<Mutex<Subscribers>>,
    key: SubscriberKey,
    updates: Option<watch::Receiver<()>>,
    _permit: OwnedSemaphorePermit,
}

impl Subscription {
    pub async fn changed(&mut self) -> Result<(), watch::error::RecvError> {
        self.updates
            .as_mut()
            .expect("active subscription")
            .changed()
            .await
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        crate::metrics::QUEUE_STREAMS.dec();
        let mut subscribers = self.subscribers.lock().expect("queue subscribers");
        drop(self.updates.take());
        if let std::collections::hash_map::Entry::Occupied(entry) = subscribers.entry(self.key)
            && entry.get().receiver_count() == 0
        {
            entry.remove();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn one_account_cannot_use_every_stream() {
        let streams = QueueStreams::default();
        let owner = Uuid::new_v4();
        let open: Vec<_> = (0..STREAMS_PER_ACCOUNT)
            .map(|_| streams.subscribe(Uuid::new_v4(), owner).unwrap())
            .collect();
        assert!(streams.subscribe(Uuid::new_v4(), owner).is_none());
        assert!(streams.subscribe(Uuid::new_v4(), Uuid::new_v4()).is_some());
        drop(open);
        assert!(streams.subscribe(Uuid::new_v4(), owner).is_some());
    }

    #[tokio::test]
    async fn drops_only_the_final_subscriber_and_returns_capacity() {
        let streams = QueueStreams::new(2, Duration::from_secs(30)).unwrap();
        let run = Uuid::new_v4();
        let owner = Uuid::new_v4();
        let first = streams.subscribe(run, owner).unwrap();
        let mut second = streams.subscribe(run, owner).unwrap();
        assert!(streams.subscribe(run, owner).is_none());

        drop(first);
        streams.subscribers.lock().unwrap()[&(run, owner)].send_replace(());
        assert!(second.changed().await.is_ok());
        let other = streams.subscribe(run, Uuid::new_v4()).unwrap();
        drop(second);
        drop(other);
        assert!(streams.subscribers.lock().unwrap().is_empty());
        streams.stop();
        assert!(streams.subscribe(run, owner).is_none());
        assert!(*streams.shutdown().borrow());
    }
}
