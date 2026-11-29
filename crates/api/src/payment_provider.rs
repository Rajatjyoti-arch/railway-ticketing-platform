use sqlx::PgPool;
use std::future::Future;
use uuid::Uuid;

pub const CURRENCY: [u8; 3] = *b"INR";

#[derive(Clone, Copy)]
pub struct PaymentOrder {
    pub attempt_id: Uuid,
    pub amount_minor: i64,
    pub currency: [u8; 3],
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Captured,
    Declined,
    Refunded,
}

pub struct Observation {
    pub amount_minor: i64,
    pub currency: [u8; 3],
    pub outcome: Outcome,
}

#[derive(Debug)]
pub enum ProviderError {
    Unavailable,
    Ledger(sqlx::Error),
    UnrecognizedOutcome,
}

// Capture and refund each use the attempt ID in their own idempotency namespace.
// A timeout leaves the outcome unknown. Only a verified terminal observation may
// advance the booking, and lookup must resolve the original attempt after a restart.
pub trait PaymentProvider: Send + Sync {
    fn capture(
        &self,
        order: PaymentOrder,
    ) -> impl Future<Output = Result<(), ProviderError>> + Send;
    fn observe(
        &self,
        attempt: Uuid,
    ) -> impl Future<Output = Result<Option<Observation>, ProviderError>> + Send;
    // Return a definitive outcome only if the provider can fence all later
    // captures on this order. An empty lookup alone is insufficient.
    fn close_unsubmitted(
        &self,
        _order: PaymentOrder,
    ) -> impl Future<Output = Result<Option<Observation>, ProviderError>> + Send {
        async { Ok(None) }
    }

    fn refund(&self, order: PaymentOrder)
    -> impl Future<Output = Result<(), ProviderError>> + Send;
}

pub struct MockProvider {
    pool: PgPool,
    decline: bool,
}

impl MockProvider {
    pub fn new(pool: PgPool, decline: bool) -> Self {
        Self { pool, decline }
    }
}

impl PaymentProvider for MockProvider {
    async fn capture(&self, order: PaymentOrder) -> Result<(), ProviderError> {
        sqlx::query(
            "INSERT INTO mock_charges(attempt_id,amount_minor,outcome)
             VALUES($1,$2,$3) ON CONFLICT DO NOTHING",
        )
        .bind(order.attempt_id)
        .bind(order.amount_minor)
        .bind(if self.decline { "DECLINED" } else { "CAPTURED" })
        .execute(&self.pool)
        .await
        .map_err(ProviderError::Ledger)?;
        Ok(())
    }

    async fn observe(&self, attempt: Uuid) -> Result<Option<Observation>, ProviderError> {
        let row: Option<(i64, String)> =
            sqlx::query_as("SELECT amount_minor,outcome FROM mock_charges WHERE attempt_id=$1")
                .bind(attempt)
                .fetch_optional(&self.pool)
                .await
                .map_err(ProviderError::Ledger)?;
        let Some((amount_minor, outcome)) = row else {
            return Ok(None);
        };
        let outcome = match outcome.as_str() {
            "CAPTURED" => Outcome::Captured,
            "DECLINED" => Outcome::Declined,
            "REFUNDED" => Outcome::Refunded,
            _ => return Err(ProviderError::UnrecognizedOutcome),
        };
        Ok(Some(Observation {
            amount_minor,
            currency: CURRENCY,
            outcome,
        }))
    }

    async fn close_unsubmitted(
        &self,
        order: PaymentOrder,
    ) -> Result<Option<Observation>, ProviderError> {
        sqlx::query(
            "INSERT INTO mock_charges(attempt_id,amount_minor,outcome)
             VALUES($1,$2,'DECLINED') ON CONFLICT DO NOTHING",
        )
        .bind(order.attempt_id)
        .bind(order.amount_minor)
        .execute(&self.pool)
        .await
        .map_err(ProviderError::Ledger)?;
        self.observe(order.attempt_id).await
    }

    async fn refund(&self, order: PaymentOrder) -> Result<(), ProviderError> {
        sqlx::query(
            "UPDATE mock_charges SET outcome='REFUNDED'
             WHERE attempt_id=$1 AND amount_minor=$2 AND outcome='CAPTURED'",
        )
        .bind(order.attempt_id)
        .bind(order.amount_minor)
        .execute(&self.pool)
        .await
        .map_err(ProviderError::Ledger)?;
        Ok(())
    }
}
