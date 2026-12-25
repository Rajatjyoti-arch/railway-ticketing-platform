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
    /// Nothing is approved yet, and the customer may still act.
    AwaitingCustomer,
    /// The customer approved the amount, but it has not been taken.
    Authorized,
    Captured,
    Declined,
    /// This much was returned, and the rest was kept.
    PartlyRefunded(i64),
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
    /// The provider answered and declined to do this. Retrying unchanged will not help.
    Refused,
}

// Capture and refund each use the attempt ID in their own idempotency namespace.
// A timeout leaves the outcome unknown. Only a verified terminal observation may
// advance the booking, and lookup must resolve the original attempt after a restart.
pub trait PaymentProvider: Send + Sync {
    /// Matches `payments.provider`.
    fn name(&self) -> &'static str {
        "simulated"
    }
    /// Whether the customer must approve each payment with the provider directly.
    /// The worker then waits for approval instead of capturing on its own.
    fn customer_approves(&self) -> bool {
        false
    }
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

    /// Return `refund_minor` of a captured payment. Repeating it must not return more.
    fn refund(
        &self,
        order: PaymentOrder,
        refund_minor: i64,
    ) -> impl Future<Output = Result<(), ProviderError>> + Send;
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
        let row: Option<(i64, String, i64)> =
            sqlx::query_as("SELECT amount_minor,outcome,coalesce(refunded_minor,amount_minor) FROM mock_charges WHERE attempt_id=$1")
                .bind(attempt)
                .fetch_optional(&self.pool)
                .await
                .map_err(ProviderError::Ledger)?;
        let Some((amount_minor, outcome, refunded)) = row else {
            return Ok(None);
        };
        let outcome = match outcome.as_str() {
            "CAPTURED" => Outcome::Captured,
            "DECLINED" => Outcome::Declined,
            "REFUNDED" if refunded < amount_minor => Outcome::PartlyRefunded(refunded),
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

    async fn refund(&self, order: PaymentOrder, refund_minor: i64) -> Result<(), ProviderError> {
        sqlx::query(
            "UPDATE mock_charges SET outcome='REFUNDED',refunded_minor=$3
             WHERE attempt_id=$1 AND amount_minor=$2 AND outcome='CAPTURED'",
        )
        .bind(order.attempt_id)
        .bind(order.amount_minor)
        .bind(refund_minor)
        .execute(&self.pool)
        .await
        .map_err(ProviderError::Ledger)?;
        Ok(())
    }
}

/// The provider this deployment uses, chosen once at startup.
pub enum Provider {
    Simulated(MockProvider),
    Stripe(std::sync::Arc<crate::stripe::StripeProvider>),
}

impl PaymentProvider for Provider {
    fn name(&self) -> &'static str {
        match self {
            Self::Simulated(provider) => provider.name(),
            Self::Stripe(provider) => provider.name(),
        }
    }

    fn customer_approves(&self) -> bool {
        matches!(self, Self::Stripe(_))
    }

    async fn capture(&self, order: PaymentOrder) -> Result<(), ProviderError> {
        match self {
            Self::Simulated(provider) => provider.capture(order).await,
            Self::Stripe(provider) => provider.capture(order).await,
        }
    }

    async fn observe(&self, attempt: Uuid) -> Result<Option<Observation>, ProviderError> {
        match self {
            Self::Simulated(provider) => provider.observe(attempt).await,
            Self::Stripe(provider) => provider.observe(attempt).await,
        }
    }

    async fn close_unsubmitted(
        &self,
        order: PaymentOrder,
    ) -> Result<Option<Observation>, ProviderError> {
        match self {
            Self::Simulated(provider) => provider.close_unsubmitted(order).await,
            Self::Stripe(provider) => provider.close_unsubmitted(order).await,
        }
    }

    async fn refund(&self, order: PaymentOrder, refund_minor: i64) -> Result<(), ProviderError> {
        match self {
            Self::Simulated(provider) => provider.refund(order, refund_minor).await,
            Self::Stripe(provider) => provider.refund(order, refund_minor).await,
        }
    }
}
