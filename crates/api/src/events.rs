use crate::availability::AvailabilityCache;
use rdkafka::{
    ClientConfig, Message,
    consumer::{CommitMode, Consumer, StreamConsumer},
    message::{BorrowedMessage, Header, OwnedHeaders},
    producer::{FutureProducer, FutureRecord},
};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool, types::Json};
use std::time::Duration;
use uuid::Uuid;

const KAFKA_DELIVERY_TIMEOUT_MS: &str = "5000";

pub type WorkerError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Serialize, Deserialize, FromRow, Debug)]
pub struct BookingEvent {
    pub schema_version: i32,
    pub event_id: Uuid,
    pub booking_id: Uuid,
    pub aggregate_version: i64,
    pub event_type: String,
    pub payload: Json<BookingSnapshot>,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct BookingSnapshot {
    pub run_id: Uuid,
    pub from_stop: i32,
    pub to_stop: i32,
    pub state: String,
    pub seats: Vec<i32>,
    #[serde(default)]
    pub shared_berth: bool,
    #[serde(default, rename = "class")]
    pub travel_class: crate::quota::TravelClass,
    #[serde(default)]
    pub quota: crate::quota::Quota,
    pub expires_at: chrono::DateTime<chrono::Utc>,
}

pub struct Relay {
    pool: PgPool,
    producer: FutureProducer,
    topic: String,
}

impl Relay {
    pub fn new(pool: PgPool, brokers: &str, topic: String) -> Result<Self, WorkerError> {
        let producer = producer_config(brokers).create()?;
        Ok(Self {
            pool,
            producer,
            topic,
        })
    }

    async fn claim(&self, token: Uuid) -> Result<Option<BookingEvent>, WorkerError> {
        Ok(sqlx::query_as(
            "WITH candidate AS (
                SELECT o.event_id FROM outbox_events o
                WHERE o.published_at IS NULL
                  AND (o.lease_until IS NULL OR o.lease_until <= statement_timestamp())
                  AND NOT EXISTS (SELECT 1 FROM outbox_events prior
                      WHERE prior.booking_id=o.booking_id AND prior.published_at IS NULL
                        AND prior.aggregate_version < o.aggregate_version)
                ORDER BY o.created_at, o.event_id LIMIT 1 FOR UPDATE OF o SKIP LOCKED
             )
             UPDATE outbox_events o SET lease_token=$1,
                lease_until=clock_timestamp()+interval '15 seconds'
             FROM candidate c WHERE o.event_id=c.event_id
             RETURNING 1 AS schema_version,o.event_id,o.booking_id,o.aggregate_version,o.event_type,o.payload"
        ).bind(token).fetch_optional(&self.pool).await?)
    }

    #[tracing::instrument(name = "outbox.publish", skip_all)]
    async fn publish(&self, event: &BookingEvent) -> Result<(), WorkerError> {
        let key = event.payload.run_id.to_string();
        let bytes = serde_json::to_vec(event)?;
        self.producer
            .send(
                FutureRecord::to(&self.topic).key(&key).payload(&bytes),
                Duration::from_millis(200),
            )
            .await
            .map_err(|(err, _)| err)?;
        Ok(())
    }

    async fn acknowledge(&self, event_id: Uuid, token: Uuid) -> Result<bool, WorkerError> {
        let changed = sqlx::query(
            "UPDATE outbox_events SET published_at=clock_timestamp(), lease_token=NULL, lease_until=NULL
             WHERE event_id=$1 AND lease_token=$2 AND published_at IS NULL"
        ).bind(event_id).bind(token).execute(&self.pool).await?;
        Ok(changed.rows_affected() == 1)
    }

    pub async fn run(&self) -> Result<(), WorkerError> {
        loop {
            let token = Uuid::new_v4();
            if let Some(event) = self.claim(token).await? {
                self.publish(&event).await?;
                if !self.acknowledge(event.event_id, token).await? {
                    tracing::warn!(event_id=%event.event_id, "outbox lease superseded");
                }
            } else {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
}

fn producer_config(brokers: &str) -> ClientConfig {
    let mut config = ClientConfig::new();
    config
        .set("bootstrap.servers", brokers)
        .set("enable.idempotence", "true")
        .set("acks", "all")
        .set("message.timeout.ms", KAFKA_DELIVERY_TIMEOUT_MS);
    config
}

struct DeadLetter {
    topic: String,
    producer: FutureProducer,
}

impl DeadLetter {
    async fn publish(&self, msg: &BorrowedMessage<'_>, reason: &str) -> Result<(), WorkerError> {
        let locator = format!("{}:{}:{}", msg.topic(), msg.partition(), msg.offset());
        let headers = OwnedHeaders::new()
            .insert(Header {
                key: "railway-source",
                value: Some(locator.as_bytes()),
            })
            .insert(Header {
                key: "railway-reason",
                value: Some(reason.as_bytes()),
            });
        let mut record = FutureRecord::to(&self.topic).key(&locator).headers(headers);
        if let Some(payload) = msg.payload() {
            record = record.payload(payload);
        }
        self.producer
            .send(record, Duration::from_millis(200))
            .await
            .map_err(|(error, _)| error)?;
        Ok(())
    }
}

pub struct Projector {
    consumer: StreamConsumer,
    cache: AvailabilityCache,
    dead_letter: Option<DeadLetter>,
}

impl Projector {
    pub fn new(
        brokers: &str,
        topic: &str,
        group: &str,
        cache: AvailabilityCache,
        dead_letter_topic: Option<&str>,
    ) -> Result<Self, WorkerError> {
        let consumer: StreamConsumer = ClientConfig::new()
            .set("bootstrap.servers", brokers)
            .set("group.id", group)
            .set("enable.auto.commit", "false")
            .set("enable.auto.offset.store", "false")
            .set("auto.offset.reset", "earliest")
            .create()?;
        consumer.subscribe(&[topic])?;
        let dead_letter = if let Some(destination) = dead_letter_topic {
            if destination.is_empty() || destination == topic {
                return Err("dead-letter topic must be distinct from the input topic".into());
            }
            Some(DeadLetter {
                topic: destination.into(),
                producer: producer_config(brokers)
                    .set("allow.auto.create.topics", "false")
                    .create()?,
            })
        } else {
            None
        };
        Ok(Self {
            consumer,
            cache,
            dead_letter,
        })
    }

    pub async fn project_one(&self) -> Result<BookingEvent, WorkerError> {
        loop {
            let msg = self.consumer.recv().await?;
            let payload = msg.payload().unwrap_or_default();
            let event = match serde_json::from_slice::<BookingEvent>(payload) {
                Ok(event) => event,
                Err(_) => {
                    // Future producers may change the shape as well as the version.
                    if let Ok(value) = serde_json::from_slice::<serde_json::Value>(payload)
                        && let Some(version) = value
                            .get("schema_version")
                            .and_then(|version| version.as_i64())
                        && version != 1
                    {
                        return Err(unsupported_schema(&msg, version));
                    }
                    self.quarantine(&msg, "invalid_booking_event").await?;
                    continue;
                }
            };
            if event.schema_version != 1 {
                return Err(unsupported_schema(&msg, i64::from(event.schema_version)));
            }
            if msg.key() != Some(event.payload.run_id.to_string().as_bytes()) {
                self.quarantine(&msg, "run_key_mismatch").await?;
                continue;
            }
            self.cache
                .invalidate(event.payload.run_id, event.event_id)
                .await?;
            self.consumer.commit_message(&msg, CommitMode::Sync)?;
            return Ok(event);
        }
    }

    async fn quarantine(&self, msg: &BorrowedMessage<'_>, reason: &str) -> Result<(), WorkerError> {
        let Some(dead_letter) = &self.dead_letter else {
            return Err(format!(
                "{reason} at {}:{}:{} (dead-letter topic disabled)",
                msg.topic(),
                msg.partition(),
                msg.offset(),
            )
            .into());
        };
        dead_letter.publish(msg, reason).await?;
        self.consumer.commit_message(msg, CommitMode::Sync)?;
        tracing::warn!(
            reason,
            topic = msg.topic(),
            partition = msg.partition(),
            offset = msg.offset(),
            "booking event sent to dead-letter topic"
        );
        Ok(())
    }

    pub async fn run(&self) -> Result<(), WorkerError> {
        loop {
            self.project_one().await?;
        }
    }
}
fn unsupported_schema(msg: &BorrowedMessage<'_>, version: i64) -> WorkerError {
    format!(
        "unsupported booking schema {version} at {}:{}:{}",
        msg.topic(),
        msg.partition(),
        msg.offset(),
    )
    .into()
}
