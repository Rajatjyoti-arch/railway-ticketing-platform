use crate::payment_provider::{
    CURRENCY, Observation, Outcome, PaymentOrder, PaymentProvider, ProviderError,
};
use crate::reservation::{Error, Reservations, transition};
use serde::Serialize;
use sqlx::FromRow;
use uuid::Uuid;

#[derive(Debug, Serialize, FromRow)]
pub struct Payment {
    pub booking_id: Uuid,
    pub attempt_id: Uuid,
    pub amount_minor: i64,
    pub state: String,
}

impl Reservations {
    #[tracing::instrument(name = "payment.checkout", skip_all)]
    pub async fn checkout(&self, owner: Uuid, id: Uuid) -> Result<Payment, Error> {
        let mut tx = self.pool().begin().await?;
        let (state, passengers): (String, i32) = sqlx::query_as(
            "SELECT state, passengers FROM bookings WHERE owner_id=$1 AND id=$2 FOR UPDATE",
        )
        .bind(owner)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::NotFound)?;
        if let Some(payment) =
            sqlx::query_as::<_, Payment>("SELECT * FROM payments WHERE booking_id=$1")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?
        {
            return Ok(payment);
        }
        let valid: bool =
            sqlx::query_scalar("SELECT least(expires_at, booking_cutoff(run_id,from_stop)) > clock_timestamp() FROM bookings WHERE id=$1")
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
        if state != "HELD" || !valid {
            return Err(Error::TransitionConflict);
        }
        let payment = sqlx::query_as(
            "INSERT INTO payments (booking_id, attempt_id, amount_minor, state)
            VALUES ($1,$2,$3,'PENDING') RETURNING *",
        )
        .bind(id)
        .bind(Uuid::new_v4())
        .bind(i64::from(passengers) * 10000)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(payment)
    }

    /// Called by the mock provider transport. A callback only requests a ledger lookup.
    pub async fn enqueue_callback(&self, event: Uuid, attempt: Uuid) -> Result<(), Error> {
        let saved: Option<Uuid> = sqlx::query_scalar(
            "INSERT INTO payment_inbox(event_id,attempt_id)
            SELECT $1, attempt_id FROM payments WHERE attempt_id=$2
            ON CONFLICT(event_id) DO UPDATE SET event_id=excluded.event_id RETURNING attempt_id",
        )
        .bind(event)
        .bind(attempt)
        .fetch_optional(self.pool())
        .await?;
        match saved {
            None => Err(Error::NotFound),
            Some(id) if id != attempt => Err(Error::KeyConflict),
            Some(_) => Ok(()),
        }
    }

    #[tracing::instrument(name = "payment.reconcile", skip_all)]
    async fn reconcile(&self, attempt: Uuid, observation: Observation) -> Result<(), Error> {
        let mut tx = self.pool().begin().await?;
        // All paths acquire the booking lock before updating the payment row.
        let (id, state): (Uuid, String) = sqlx::query_as(
            "SELECT b.id,b.state FROM bookings b JOIN payments p
            ON p.booking_id=b.id WHERE p.attempt_id=$1 FOR UPDATE OF b",
        )
        .bind(attempt)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::NotFound)?;
        let payment: Payment = sqlx::query_as("SELECT * FROM payments WHERE booking_id=$1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
        if observation.amount_minor != payment.amount_minor || observation.currency != CURRENCY {
            return Err(Error::TransitionConflict);
        }
        let next = match (payment.state.as_str(), observation.outcome) {
            ("PENDING", Outcome::Captured) => {
                let eligible: bool = sqlx::query_scalar("SELECT least(expires_at, booking_cutoff(run_id,from_stop)) > clock_timestamp() AND
                    passengers*(to_stop-from_stop)=(SELECT count(*) FROM seat_segment_claims WHERE booking_id=$1)
                    FROM bookings WHERE id=$1").bind(id).fetch_one(&mut *tx).await?;
                if state == "HELD" && eligible {
                    transition(&mut tx, id, "CONFIRMED", "BookingConfirmed", false).await?;
                    "PAID"
                } else {
                    if state == "HELD" {
                        transition(&mut tx, id, "EXPIRED", "BookingExpired", true).await?;
                    }
                    "REFUND_PENDING"
                }
            }
            ("REVIEW_REQUIRED", Outcome::Captured) => "REFUND_PENDING",
            ("REVIEW_REQUIRED", Outcome::Refunded) => "REFUNDED",
            ("PENDING" | "REVIEW_REQUIRED", Outcome::Declined) => {
                if state == "HELD" {
                    transition(&mut tx, id, "CANCELLED", "BookingCancelled", true).await?;
                }
                "FAILED"
            }
            ("REFUND_PENDING", Outcome::Refunded) => "REFUNDED",
            _ => payment.state.as_str(),
        };
        sqlx::query("UPDATE payments SET state=$2 WHERE booking_id=$1 AND state<>$2")
            .bind(id)
            .bind(next)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE payment_inbox SET processed_at=clock_timestamp() WHERE attempt_id=$1 AND processed_at IS NULL")
            .bind(attempt).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn payment_tick(&self, provider: &impl PaymentProvider) -> Result<(), Error> {
        let overdue: Vec<Uuid> = sqlx::query_scalar(
            "UPDATE payments p SET state='REVIEW_REQUIRED', retry_after=clock_timestamp()
             FROM bookings b
             WHERE p.booking_id=b.id AND p.state='PENDING'
               AND p.charge_started_at IS NOT NULL
               AND p.created_at<=statement_timestamp()-interval '5 minutes'
               AND (b.state<>'HELD' OR least(b.expires_at,booking_cutoff(b.run_id,b.from_stop))<=statement_timestamp())
             RETURNING p.attempt_id",
        ).fetch_all(self.pool()).await?;
        for attempt in overdue {
            tracing::warn!(%attempt, "payment outcome requires review");
        }
        let attempts: Vec<(Uuid, i64, String)> = sqlx::query_as(
            "WITH work AS (
                SELECT attempt_id FROM payments
                WHERE state IN ('PENDING','REFUND_PENDING','REVIEW_REQUIRED') AND retry_after <= statement_timestamp()
                UNION
                SELECT attempt_id FROM payment_inbox WHERE processed_at IS NULL
             )
             SELECT p.attempt_id, p.amount_minor, p.state FROM work JOIN payments p USING (attempt_id)
             WHERE p.retry_after <= statement_timestamp()
             ORDER BY greatest(p.created_at,p.retry_after), p.attempt_id LIMIT 64",
        )
        .fetch_all(self.pool())
        .await?;
        for (attempt, amount_minor, state) in attempts {
            let order = PaymentOrder {
                attempt_id: attempt,
                amount_minor,
                currency: CURRENCY,
            };
            match tokio::time::timeout(
                std::time::Duration::from_secs(5),
                self.process_attempt(order, &state, provider),
            )
            .await
            {
                Ok(Ok(true)) => continue,
                Ok(Ok(false)) => {}
                Ok(Err(error)) => {
                    tracing::error!(%attempt, ?error, "payment reconciliation failed")
                }
                Err(_) => tracing::warn!(%attempt, "payment reconciliation timed out"),
            }
            sqlx::query(
                "UPDATE payments SET retry_after=clock_timestamp()+CASE WHEN state='REVIEW_REQUIRED'
                     THEN interval '1 minute' ELSE interval '5 seconds' END
                 WHERE attempt_id=$1 AND state=$2",
            ).bind(attempt).bind(state).execute(self.pool()).await?;
        }
        Ok(())
    }
    async fn process_attempt(
        &self,
        order: PaymentOrder,
        state: &str,
        provider: &impl PaymentProvider,
    ) -> Result<bool, Error> {
        let mut observation = provider.observe(order.attempt_id).await?;
        let mut sent = false;
        match (state, &observation) {
            ("PENDING", None) => {
                if self.record_dispatch(order.attempt_id).await? {
                    provider.capture(order).await?;
                    sent = true;
                } else {
                    // A known-undispatched, ineligible hold has no charge to recover.
                    // Once dispatch was recorded, reconcile even after the hold expires.
                    let result = sqlx::query(
                        "UPDATE payments p SET state='FAILED' FROM bookings b
                         WHERE p.attempt_id=$1 AND b.id=p.booking_id AND p.state='PENDING'
                           AND p.charge_started_at IS NULL
                           AND (b.state<>'HELD' OR least(b.expires_at,booking_cutoff(b.run_id,b.from_stop))<=clock_timestamp())",
                    )
                    .bind(order.attempt_id)
                    .execute(self.pool())
                    .await?;
                    return Ok(result.rows_affected() == 1);
                }
            }
            ("REVIEW_REQUIRED", None) => {
                observation = provider.close_unsubmitted(order).await?;
            }
            ("REFUND_PENDING", Some(found)) if found.outcome == Outcome::Captured => {
                if found.amount_minor != order.amount_minor || found.currency != order.currency {
                    return Err(Error::TransitionConflict);
                }
                provider.refund(order).await?;
                sent = true;
            }
            _ => {}
        }
        if sent {
            observation = provider.observe(order.attempt_id).await?;
        }
        if let Some(found) = observation {
            self.reconcile(order.attempt_id, found).await?;
            return Ok(true);
        }
        Ok(false)
    }

    async fn record_dispatch(&self, attempt: Uuid) -> Result<bool, Error> {
        // The durable marker commits before contacting the provider. Two workers may
        // submit the same order, so every adapter must reuse its idempotency key.
        let eligible = sqlx::query(
            "UPDATE payments p SET charge_started_at=coalesce(p.charge_started_at,clock_timestamp())
             FROM bookings b WHERE p.attempt_id=$1 AND b.id=p.booking_id AND p.state='PENDING'
               AND b.state='HELD' AND least(b.expires_at,booking_cutoff(b.run_id,b.from_stop))>clock_timestamp()",
        )
        .bind(attempt)
        .execute(self.pool())
        .await?;
        Ok(eligible.rows_affected() == 1)
    }
}

impl From<ProviderError> for Error {
    fn from(error: ProviderError) -> Self {
        Self::PaymentProvider(error)
    }
}
