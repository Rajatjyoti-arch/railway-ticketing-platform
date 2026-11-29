use sqlx::{PgPool, postgres::PgListener};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::watch;
use uuid::Uuid;

type Subscribers = HashMap<(Uuid, Uuid), watch::Sender<()>>;

#[derive(Clone, Default)]
pub struct QueueStreams(Arc<Mutex<Subscribers>>);

impl QueueStreams {
    pub fn subscribe(&self, run: Uuid, owner: Uuid) -> watch::Receiver<()> {
        let mut subscribers = self.0.lock().expect("queue subscribers");
        subscribers.retain(|_, s| s.receiver_count() > 0);
        subscribers
            .entry((run, owner))
            .or_insert_with(|| watch::channel(()).0)
            .subscribe()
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
        listener.listen("railway_queue_admitted_v1").await?;
        // A disconnect can lose notifications. After LISTEN is active, ask all
        // local subscribers to reconcile once against durable state.
        for subscriber in self.0.lock().expect("queue subscribers").values() {
            subscriber.send_replace(());
        }
        while let Some(message) = listener.try_recv().await? {
            if let Some((run, owner)) = message.payload().split_once('/')
                && let (Ok(run), Ok(owner)) = (run.parse(), owner.parse())
                && let Some(s) = self.0.lock().expect("queue subscribers").get(&(run, owner))
            {
                s.send_replace(());
            }
        }
        Ok(())
    }
}
