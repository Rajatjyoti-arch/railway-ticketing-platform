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
            sqlx::query_scalar("SELECT expires_at > clock_timestamp() FROM bookings WHERE id=$1")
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

    /// Replaying after a provider timeout returns the original durable outcome.
    pub async fn mock_charge(&self, attempt: Uuid, decline: bool) -> Result<(), Error> {
        sqlx::query(
            "INSERT INTO mock_charges SELECT p.attempt_id,p.amount_minor,
            CASE WHEN b.state='HELD' AND b.expires_at>clock_timestamp() THEN $2 ELSE 'DECLINED' END
            FROM payments p JOIN bookings b ON b.id=p.booking_id
            WHERE p.attempt_id=$1 AND p.state='PENDING'  ON CONFLICT DO NOTHING",
        )
        .bind(attempt)
        .bind(if decline { "DECLINED" } else { "CAPTURED" })
        .execute(self.pool())
        .await?;
        Ok(())
    }

    #[tracing::instrument(name = "payment.reconcile", skip_all)]
    pub async fn reconcile(&self, attempt: Uuid) -> Result<(), Error> {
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
        let Some((outcome, amount)) = sqlx::query_as::<_, (String, i64)>(
            "SELECT outcome,amount_minor FROM mock_charges WHERE attempt_id=$1",
        )
        .bind(attempt)
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Ok(());
        };
        if amount != payment.amount_minor {
            return Err(Error::TransitionConflict);
        }
        let next = match (payment.state.as_str(), outcome.as_str()) {
            ("PENDING", "CAPTURED") => {
                let eligible: bool = sqlx::query_scalar("SELECT expires_at > clock_timestamp() AND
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
            ("PENDING", "DECLINED") => {
                if state == "HELD" {
                    transition(&mut tx, id, "CANCELLED", "BookingCancelled", true).await?;
                }
                "FAILED"
            }
            ("REFUND_PENDING", "REFUNDED") => "REFUNDED",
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

    pub async fn payment_tick(&self, decline: bool) -> Result<(), Error> {
        let attempts: Vec<(Uuid, String)> = sqlx::query_as(
            "WITH work AS (
                SELECT attempt_id FROM payments
                WHERE state IN ('PENDING','REFUND_PENDING') AND retry_after <= statement_timestamp()
                UNION
                SELECT attempt_id FROM payment_inbox WHERE processed_at IS NULL
             )
             SELECT p.attempt_id, p.state FROM work JOIN payments p USING (attempt_id)
             WHERE p.retry_after <= statement_timestamp()
             ORDER BY p.created_at, p.attempt_id LIMIT 64",
        )
        .fetch_all(self.pool())
        .await?;
        for (attempt, state) in attempts {
            if let Err(error) = self.process_attempt(attempt, &state, decline).await {
                tracing::error!(%attempt, ?error, "deferring failed payment reconciliation");
                sqlx::query("UPDATE payments SET retry_after=clock_timestamp()+interval '5 seconds' WHERE attempt_id=$1")
                    .bind(attempt).execute(self.pool()).await?;
            }
        }
        Ok(())
    }
    async fn process_attempt(
        &self,
        attempt: Uuid,
        state: &str,
        decline: bool,
    ) -> Result<(), Error> {
        if state == "PENDING" {
            self.mock_charge(attempt, decline).await?;
        } else if state == "REFUND_PENDING" {
            sqlx::query("UPDATE mock_charges SET outcome='REFUNDED' WHERE attempt_id=$1 AND outcome='CAPTURED'")
                    .bind(attempt).execute(self.pool()).await?;
        }
        self.reconcile(attempt).await
    }
}
