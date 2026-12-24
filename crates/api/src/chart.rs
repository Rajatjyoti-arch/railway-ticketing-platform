//! Prepares each train's final passenger list some hours before it leaves.
use crate::reservation::{Error, Reservations};
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

/// Long enough for one unpaid offer to lapse and reach the next passenger.
const LAST_OFFERS_MINUTES: i32 = 10;

impl Reservations {
    /// Release unsold Tatkal berths to everyone and stop new waiting requests. Seats
    /// that are still free can be booked directly until the train leaves.
    pub async fn prepare_charts(&self, hours: i32) -> Result<usize, Error> {
        let due: Vec<Uuid> = sqlx::query_scalar(
            "SELECT r.id FROM train_runs r
             WHERE r.origin_date BETWEEN current_date-2 AND current_date+2
               AND NOT EXISTS (SELECT 1 FROM charts c WHERE c.run_id=r.id)
               AND booking_cutoff(r.id,0)<=clock_timestamp()+make_interval(hours => $1)
             ORDER BY r.origin_date,r.id LIMIT 100",
        )
        .bind(hours)
        .fetch_all(self.pool())
        .await?;
        let mut prepared = 0;
        for run in due {
            let mut tx = self.pool().begin().await?;
            // The same lock joining the waiting list takes, so none slips in behind.
            sqlx::query("SELECT id FROM train_runs WHERE id=$1 FOR UPDATE")
                .bind(run)
                .execute(&mut *tx)
                .await?;
            let created = sqlx::query(
                "INSERT INTO charts(run_id,closes_at)
                 VALUES($1,clock_timestamp()+make_interval(mins => $2)) ON CONFLICT DO NOTHING",
            )
            .bind(run)
            .bind(LAST_OFFERS_MINUTES)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            // Another server may have prepared it a moment ago.
            if created == 0 {
                continue;
            }
            sqlx::query(
                "UPDATE tatkal_pools SET released_at=clock_timestamp()
                 WHERE run_id=$1 AND released_at IS NULL AND opens_at<=clock_timestamp()",
            )
            .bind(run)
            .execute(&mut *tx)
            .await?;
            end_waiting(&mut tx, run, Some("TATKAL"), None).await?;
            tx.commit().await?;
            prepared += 1;
        }
        Ok(prepared)
    }

    /// End the requests that were never offered a seat, once the last offers are over.
    pub async fn close_waiting_lists(&self) -> Result<u64, Error> {
        let due: Vec<Uuid> = sqlx::query_scalar(
            "SELECT run_id FROM charts WHERE closed_at IS NULL AND closes_at<=clock_timestamp()
             ORDER BY closes_at LIMIT 100",
        )
        .fetch_all(self.pool())
        .await?;
        let mut ended = 0;
        for run in due {
            let mut tx = self.pool().begin().await?;
            sqlx::query("SELECT id FROM train_runs WHERE id=$1 FOR UPDATE")
                .bind(run)
                .execute(&mut *tx)
                .await?;
            ended += end_waiting(&mut tx, run, None, None).await?;
            sqlx::query(
                "UPDATE charts SET closed_at=coalesce(closed_at,clock_timestamp()) WHERE run_id=$1",
            )
            .bind(run)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
        }
        Ok(ended)
    }
}

/// Mark waiting requests as unconfirmed and queue the news to their passengers.
pub(crate) async fn end_waiting(
    tx: &mut Transaction<'_, Postgres>,
    run: Uuid,
    quota: Option<&str>,
    class: Option<&str>,
) -> Result<u64, sqlx::Error> {
    let ended: i64 = sqlx::query_scalar(
        "WITH ended AS (
            UPDATE waitlist_entries SET state='CANCELLED',unconfirmed_at=clock_timestamp()
            WHERE run_id=$1 AND state='WAITING' AND ($2::text IS NULL OR quota=$2)
              AND ($3::text IS NULL OR travel_class=$3) RETURNING id,owner_id
         ), told AS (
            INSERT INTO emails(owner_id,kind,waitlist_id)
            SELECT e.owner_id,'unconfirmed',e.id FROM ended e JOIN accounts a USING (owner_id)
            WHERE a.email_verified_at IS NOT NULL ON CONFLICT DO NOTHING
         ) SELECT count(*) FROM ended",
    )
    .bind(run)
    .bind(quota)
    .bind(class)
    .fetch_one(&mut **tx)
    .await?;
    Ok(ended as u64)
}
