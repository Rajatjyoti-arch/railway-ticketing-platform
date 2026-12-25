use crate::payment_provider::{
    CURRENCY, Observation, Outcome, PaymentOrder, PaymentProvider, ProviderError,
};
use crate::reservation::{Error, Reservations, transition};
use futures_util::{StreamExt, stream};
use serde::Serialize;
use sqlx::FromRow;
use std::time::Instant;
use uuid::Uuid;

mod resilience;
pub(crate) use resilience::ProviderBreaker;

pub const PAYMENT_BATCH_SIZE: usize = 8;

#[derive(Debug, Serialize, FromRow)]
pub struct Payment {
    pub booking_id: Uuid,
    pub attempt_id: Uuid,
    pub amount_minor: i64,
    pub state: String,
    /// What a cancellation returns. Empty means everything.
    pub refund_minor: Option<i64>,
}

impl Payment {
    fn refund_due(&self) -> i64 {
        self.refund_minor.unwrap_or(self.amount_minor)
    }
}

/// `Payment`, plus what the browser needs to collect a card.
#[derive(Serialize)]
pub struct Checkout {
    #[serde(flatten)]
    pub payment: Payment,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
}

impl Reservations {
    #[tracing::instrument(name = "payment.checkout", skip_all)]
    pub async fn checkout(&self, owner: Uuid, id: Uuid) -> Result<Payment, Error> {
        let mut tx = self.pool().begin().await?;
        let (state, amount): (String, i64) = sqlx::query_as(
            "SELECT state, coalesce(fare_minor, passengers*10000::bigint)
             FROM bookings WHERE owner_id=$1 AND id=$2 FOR UPDATE",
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
            // Dropping the transaction would release the booking lock a little later,
            // and the expiry worker skips locked bookings.
            tx.commit().await?;
            return Ok(payment);
        }
        let (valid, named): (bool, bool) = sqlx::query_as(
            "SELECT least(expires_at, booking_cutoff(run_id,from_stop)) > clock_timestamp(),
                (SELECT count(*) FROM booking_passengers p WHERE p.booking_id=b.id)=passengers
             FROM bookings b WHERE id=$1",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        if state != "HELD" || !valid {
            return Err(Error::TransitionConflict);
        }
        if self.require_travellers && !named {
            return Err(Error::TravellersRequired);
        }
        // Cancelled payments wait for the shared worker. One account must not fill its
        // queue by opening and cancelling. The lock stops parallel checkouts passing.
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(owner.as_u128() as i64)
            .execute(&mut *tx)
            .await?;
        let unsettled: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM payments p JOIN bookings b ON b.id=p.booking_id
             WHERE b.owner_id=$1 AND p.state='PENDING' AND b.state<>'HELD'",
        )
        .bind(owner)
        .fetch_one(&mut *tx)
        .await?;
        if unsettled >= 3 {
            return Err(Error::AccountLimit);
        }
        let payment = sqlx::query_as(
            "INSERT INTO payments (booking_id, attempt_id, amount_minor, state, provider)
            VALUES ($1,$2,$3,'PENDING',$4) RETURNING *",
        )
        .bind(id)
        .bind(Uuid::new_v4())
        .bind(amount)
        .bind(if self.stripe.is_some() {
            "stripe"
        } else {
            "simulated"
        })
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(payment)
    }

    /// Start or resume a payment. With Stripe this also returns the secret that
    /// opens the card form, until the customer has approved the payment.
    pub async fn open_payment(&self, owner: Uuid, id: Uuid) -> Result<Checkout, Error> {
        let payment = self.checkout(owner, id).await?;
        let Some(stripe) = self.stripe.as_ref().filter(|_| payment.state == "PENDING") else {
            return Ok(Checkout {
                payment,
                client_secret: None,
            });
        };
        let _slot = stripe.checkout_slot().await?;
        let reference = match self.stored_reference(payment.attempt_id).await? {
            Some(reference) => reference,
            None => {
                let created = stripe
                    .create(PaymentOrder {
                        attempt_id: payment.attempt_id,
                        amount_minor: payment.amount_minor,
                        currency: CURRENCY,
                    })
                    .await?;
                // Nobody can approve it until the reference is stored and returned. If
                // the hold has ended meanwhile, the empty payment simply stays unused.
                self.record_reference(id, &created).await?;
                created
            }
        };
        let client_secret = stripe.client_secret(&reference).await?;
        if client_secret.is_none() {
            // Already approved, so have the worker finish it now.
            self.wake_payment(&reference).await?;
        }
        Ok(Checkout {
            payment,
            client_secret,
        })
    }

    async fn stored_reference(&self, attempt: Uuid) -> Result<Option<String>, Error> {
        Ok(
            sqlx::query_scalar("SELECT provider_ref FROM payments WHERE attempt_id=$1")
                .bind(attempt)
                .fetch_one(self.pool())
                .await?,
        )
    }

    async fn record_reference(&self, booking: Uuid, reference: &str) -> Result<(), Error> {
        let mut tx = self.pool().begin().await?;
        // Lock the booking first to serialize with cancellation and expiry.
        sqlx::query("SELECT id FROM bookings WHERE id=$1 FOR UPDATE")
            .bind(booking)
            .execute(&mut *tx)
            .await?;
        let stored = sqlx::query(
            "UPDATE payments p SET provider_ref=$2,
                 charge_started_at=coalesce(p.charge_started_at,clock_timestamp())
             FROM bookings b WHERE p.booking_id=$1 AND b.id=p.booking_id AND p.state='PENDING'
               AND coalesce(p.provider_ref,$2)=$2
               AND b.state='HELD' AND b.expires_at>clock_timestamp()",
        )
        .bind(booking)
        .bind(reference)
        .execute(&mut *tx)
        .await?;
        if stored.rows_affected() == 0 {
            return Err(Error::TransitionConflict);
        }
        tx.commit().await?;
        Ok(())
    }

    /// Check this payment on the next pass instead of after its retry delay. A paid
    /// one gets a single check, in case it was refunded directly with the provider.
    pub async fn wake_payment(&self, reference: &str) -> Result<(), Error> {
        sqlx::query(
            "WITH woken AS (
                 UPDATE payments SET retry_count=0,retry_after=clock_timestamp()
                 WHERE provider_ref=$1 AND state IN ('PENDING','REFUND_PENDING','REVIEW_REQUIRED','PAID')
                 RETURNING attempt_id,state)
             INSERT INTO payment_inbox(event_id,attempt_id)
             SELECT $2,attempt_id FROM woken WHERE state='PAID' AND NOT EXISTS
                 (SELECT 1 FROM payment_inbox i WHERE i.attempt_id=woken.attempt_id AND i.processed_at IS NULL)",
        )
        .bind(reference)
        .bind(Uuid::new_v4())
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// A bank can reject a refund days after Stripe accepted it. The money is due again.
    pub async fn reopen_refund(&self, reference: &str) -> Result<(), Error> {
        let reopened = sqlx::query(
            "UPDATE payments SET state='REFUND_PENDING',retry_count=0,retry_after=clock_timestamp()
             WHERE provider_ref=$1 AND state='REFUNDED'",
        )
        .bind(reference)
        .execute(self.pool())
        .await?;
        if reopened.rows_affected() > 0 {
            tracing::error!(reference, "a completed refund failed and is due again");
        }
        Ok(())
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
            Some(_) => {
                sqlx::query(
                    "UPDATE payments SET retry_after=clock_timestamp() WHERE attempt_id=$1
                     AND state IN ('PENDING','REFUND_PENDING','REVIEW_REQUIRED')",
                )
                .bind(attempt)
                .execute(self.pool())
                .await?;
                Ok(())
            }
        }
    }

    #[tracing::instrument(name = "payment.reconcile", skip_all)]
    async fn reconcile(
        &self,
        attempt: Uuid,
        lease: Uuid,
        observation: Observation,
    ) -> Result<bool, Error> {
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
        let payment: Option<Payment> = sqlx::query_as(
            "SELECT * FROM payments WHERE booking_id=$1 AND lease_token=$2
             AND lease_until>clock_timestamp() FOR UPDATE",
        )
        .bind(id)
        .bind(lease)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(payment) = payment else {
            return Ok(false);
        };
        if observation.amount_minor != payment.amount_minor || observation.currency != CURRENCY {
            return Err(Error::TransitionConflict);
        }
        let outcome = match observation.outcome {
            // Enough came back to settle the cancellation. The rest is the charge.
            Outcome::PartlyRefunded(part)
                if payment.state == "REFUND_PENDING" && part >= payment.refund_due() =>
            {
                Outcome::Refunded
            }
            Outcome::PartlyRefunded(_) => Outcome::Captured,
            other => other,
        };
        let returned_all = observation.outcome == Outcome::Refunded;
        let next = match (payment.state.as_str(), outcome) {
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
            ("PENDING" | "REVIEW_REQUIRED", Outcome::Refunded) => {
                // Refunded directly with the provider before it settled here.
                if state == "HELD" {
                    transition(&mut tx, id, "CANCELLED", "BookingCancelled", true).await?;
                }
                "REFUNDED"
            }
            ("PENDING" | "REVIEW_REQUIRED", Outcome::Declined) => {
                if state == "HELD" {
                    transition(&mut tx, id, "CANCELLED", "BookingCancelled", true).await?;
                }
                "FAILED"
            }
            ("REFUND_PENDING", Outcome::Refunded) => "REFUNDED",
            // Refunded directly with the provider after it settled here. The ticket
            // was paid for with money the passenger now has back.
            ("PAID", Outcome::Refunded) => {
                if state == "CONFIRMED" {
                    transition(&mut tx, id, "CANCELLED", "BookingCancelled", true).await?;
                }
                "REFUNDED"
            }
            _ => payment.state.as_str(),
        };
        sqlx::query(
            "UPDATE payments SET state=$2,retry_count=0,retry_after=clock_timestamp(),
                    refund_minor=CASE WHEN $3 THEN amount_minor ELSE refund_minor END
                    WHERE booking_id=$1 AND state<>$2",
        )
        .bind(id)
        .bind(next)
        .bind(returned_all)
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE payment_inbox SET processed_at=clock_timestamp() WHERE attempt_id=$1 AND processed_at IS NULL")
            .bind(attempt).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(payment.state != next || matches!(next, "PAID" | "FAILED" | "REFUNDED"))
    }

    pub async fn payment_tick(&self, provider: &impl PaymentProvider) -> Result<usize, Error> {
        let lease = Uuid::new_v4();
        let attempts: Vec<(Uuid, i64, String, i16, i64)> = sqlx::query_as(
            "WITH due AS (
                SELECT attempt_id FROM payments
                WHERE state IN ('PENDING','REFUND_PENDING','REVIEW_REQUIRED') AND provider=$3
                  AND retry_after<=statement_timestamp()
                  AND (lease_until IS NULL OR lease_until<=statement_timestamp())
                ORDER BY retry_after,attempt_id LIMIT $2 FOR UPDATE SKIP LOCKED
             ), callbacks AS (
                SELECT p.attempt_id FROM payments p
                JOIN (SELECT DISTINCT attempt_id FROM payment_inbox WHERE processed_at IS NULL) i
                USING (attempt_id)
                WHERE p.state IN ('PAID','FAILED','REFUNDED') AND p.provider=$3 AND p.retry_after<=statement_timestamp()
                  AND (p.lease_until IS NULL OR p.lease_until<=statement_timestamp())
                ORDER BY p.retry_after,p.attempt_id
                LIMIT ($2 - (SELECT count(*) FROM due)) FOR UPDATE OF p SKIP LOCKED
             ), work AS (SELECT * FROM due UNION ALL SELECT * FROM callbacks)
             UPDATE payments p SET lease_token=$1,lease_until=clock_timestamp()+interval '15 seconds'
             FROM work WHERE p.attempt_id=work.attempt_id
             RETURNING p.attempt_id,p.amount_minor,p.state,p.retry_count,
                       coalesce(p.refund_minor,p.amount_minor)",
        )
        .bind(lease)
        .bind(PAYMENT_BATCH_SIZE as i64)
        .bind(provider.name())
        .fetch_all(self.pool())
        .await?;
        let count = attempts.len();
        let results = stream::iter(attempts)
            .map(
                |(attempt_id, amount_minor, state, retries, refund)| async move {
                    let order = PaymentOrder {
                        attempt_id,
                        amount_minor,
                        currency: CURRENCY,
                    };
                    self.run_payment_work((order, refund), state, lease, retries, provider)
                        .await
                },
            )
            .buffer_unordered(PAYMENT_BATCH_SIZE)
            .collect::<Vec<_>>()
            .await;
        for result in results {
            result?;
        }
        Ok(count)
    }

    async fn run_payment_work(
        &self,
        (order, refund): (PaymentOrder, i64),
        mut state: String,
        lease: Uuid,
        retries: i16,
        provider: &impl PaymentProvider,
    ) -> Result<(), Error> {
        if state == "PENDING" {
            let closed: Option<String> = sqlx::query_scalar(
                "UPDATE payments p SET state=CASE WHEN charge_started_at IS NULL
                     THEN 'FAILED' ELSE 'REVIEW_REQUIRED' END
                 FROM bookings b WHERE p.attempt_id=$1 AND p.lease_token=$2
                   AND p.lease_until>clock_timestamp() AND p.booking_id=b.id AND p.state='PENDING'
                   AND (p.charge_started_at IS NULL OR p.created_at<=statement_timestamp()-interval '5 minutes')
                   AND (b.state<>'HELD' OR b.expires_at<=statement_timestamp())
                 RETURNING p.state",
            )
            .bind(order.attempt_id)
            .bind(lease)
            .fetch_optional(self.pool())
            .await?;
            if let Some(next) = closed {
                state = next;
                if state == "REVIEW_REQUIRED" {
                    tracing::warn!(attempt=%order.attempt_id, "payment outcome requires review");
                }
            }
        }
        let complete = if state == "FAILED" {
            // Definitive failures need no provider lookup, including inbox retries.
            sqlx::query(
                "UPDATE payment_inbox SET processed_at=clock_timestamp()
                 WHERE attempt_id=$1 AND processed_at IS NULL",
            )
            .bind(order.attempt_id)
            .execute(self.pool())
            .await?;
            true
        } else if let Some(permit) = self.provider_breaker.enter(Instant::now()) {
            let result = tokio::time::timeout(
                resilience::ATTEMPT_TIMEOUT,
                self.process_attempt((order, refund), &state, lease, provider),
            )
            .await;
            // A decline, empty ledger, or validation mismatch isn't a provider outage.
            let unavailable = matches!(
                &result,
                Err(_)
                    | Ok(Err(Error::PaymentProvider(
                        ProviderError::Unavailable | ProviderError::Ledger(_)
                    )))
            );
            self.provider_breaker
                .finish(permit, !unavailable, Instant::now());
            match result {
                Ok(Ok(complete)) => complete,
                Ok(Err(error)) => {
                    tracing::error!(attempt=%order.attempt_id, ?error, "payment reconciliation failed");
                    false
                }
                Err(_) => {
                    tracing::warn!(attempt=%order.attempt_id, "payment reconciliation timed out");
                    false
                }
            }
        } else {
            false
        };
        // Each lease and attempt has independent random UUID bits. Mix both so
        // neither the batch nor a particular order shares a fixed jitter phase.
        let entropy = (lease.as_u128() ^ order.attempt_id.as_u128()) as u32;
        let delay_ms = resilience::retry_ms(&state, retries, entropy);
        sqlx::query(
            "UPDATE payments SET lease_token=NULL,lease_until=NULL,
                retry_count=CASE WHEN $3 OR state<>$4 THEN 0 ELSE least(retry_count+1,5) END,
                retry_after=CASE WHEN $3 OR state<>$4 THEN retry_after
                    ELSE clock_timestamp()+$5::integer * interval '1 millisecond' END
             WHERE attempt_id=$1 AND lease_token=$2",
        )
        .bind(order.attempt_id)
        .bind(lease)
        .bind(complete)
        .bind(state)
        .bind(delay_ms)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    async fn process_attempt(
        &self,
        (order, refund): (PaymentOrder, i64),
        state: &str,
        lease: Uuid,
        provider: &impl PaymentProvider,
    ) -> Result<bool, Error> {
        let mut observation = provider.observe(order.attempt_id).await?;
        let outcome = observation.as_ref().map(|found| found.outcome);
        let returned = match outcome {
            Some(Outcome::PartlyRefunded(part)) => part,
            _ => 0,
        };
        let mut sent = false;
        match (state, outcome) {
            // Checkout opens the payment, so there is nothing to approve yet.
            ("PENDING", None) if provider.customer_approves() => return Ok(false),
            ("PENDING", None) => {
                if !self.record_dispatch(order.attempt_id, lease).await? {
                    return Ok(false);
                }
                provider.capture(order).await?;
                sent = true;
            }
            ("PENDING", Some(Outcome::Authorized | Outcome::AwaitingCustomer)) => {
                if !self.record_dispatch(order.attempt_id, lease).await? {
                    // The seats are gone. Withdraw before the customer can be charged.
                    observation = provider.close_unsubmitted(order).await?;
                } else if outcome == Some(Outcome::Authorized) {
                    provider.capture(order).await?;
                    sent = true;
                } else {
                    return Ok(false);
                }
            }
            ("REVIEW_REQUIRED", None | Some(Outcome::Authorized | Outcome::AwaitingCustomer)) => {
                observation = provider.close_unsubmitted(order).await?;
            }
            ("REFUND_PENDING", Some(Outcome::Captured | Outcome::PartlyRefunded(_)))
                if refund > returned =>
            {
                if observation.as_ref().is_some_and(|found| {
                    found.amount_minor != order.amount_minor || found.currency != order.currency
                }) {
                    return Err(Error::TransitionConflict);
                }
                // Part may already have been returned directly with the provider.
                provider.refund(order, refund - returned).await?;
                sent = true;
            }
            _ => {}
        }
        if sent {
            observation = provider.observe(order.attempt_id).await?;
        }
        if let Some(found) = observation {
            return self.reconcile(order.attempt_id, lease, found).await;
        }
        Ok(false)
    }

    async fn record_dispatch(&self, attempt: Uuid, lease: Uuid) -> Result<bool, Error> {
        // Lock the booking first to serialize with cancellation and expiry.
        let mut tx = self.pool().begin().await?;
        let booking: Uuid = sqlx::query_scalar(
            "SELECT b.id FROM bookings b JOIN payments p ON p.booking_id=b.id
             WHERE p.attempt_id=$1 FOR UPDATE OF b",
        )
        .bind(attempt)
        .fetch_one(&mut *tx)
        .await?;
        let eligible = sqlx::query(
            "UPDATE payments p SET charge_started_at=coalesce(p.charge_started_at,clock_timestamp())
             FROM bookings b WHERE p.booking_id=$1 AND b.id=p.booking_id AND p.state='PENDING'
               AND p.lease_token=$2 AND p.lease_until>clock_timestamp()
               AND b.state='HELD' AND b.expires_at>clock_timestamp()",
        )
        .bind(booking)
        .bind(lease)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(eligible.rows_affected() == 1)
    }
}

impl From<ProviderError> for Error {
    fn from(error: ProviderError) -> Self {
        Self::PaymentProvider(error)
    }
}
