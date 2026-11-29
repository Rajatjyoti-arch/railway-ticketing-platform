use crate::{
    admission,
    reservation::{Error, HoldRequest, Reservations},
};
use serde::Serialize;
use sqlx::{FromRow, Postgres, Transaction};
use uuid::Uuid;

#[derive(FromRow, Serialize)]
pub struct Entry {
    pub id: Uuid,
    pub ticket: i64,
    pub run_id: Uuid,
    pub from_stop: i32,
    pub to_stop: i32,
    pub passengers: i32,
    pub state: String,
    pub booking_id: Option<Uuid>,
    pub accept_rac: bool,
}

impl Reservations {
    pub async fn join_waitlist(
        &self,
        owner: Uuid,
        key: &str,
        request: HoldRequest,
        grant: Option<&str>,
        accept_rac: bool,
    ) -> Result<Entry, Error> {
        request.validate()?;
        if key.is_empty() || key.len() > 128 || !key.is_ascii() {
            return Err(Error::Invalid("invalid idempotency key"));
        }
        let mut tx = self.pool().begin().await?;
        let stops: i32 =
            sqlx::query_scalar("SELECT stop_count FROM train_runs WHERE id=$1 FOR UPDATE")
                .bind(request.run_id)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(Error::NotFound)?;
        if request.to_stop >= stops {
            return Err(Error::Invalid("destination outside route"));
        }
        let id = Uuid::new_v4();
        let inserted=sqlx::query("INSERT INTO waitlist_entries(id,owner_id,idempotency_key,run_id,from_stop,to_stop,passengers,accept_rac)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT(owner_id,idempotency_key) DO NOTHING")
            .bind(id).bind(owner).bind(key).bind(request.run_id).bind(request.from_stop).bind(request.to_stop).bind(request.passengers).bind(accept_rac)
            .execute(&mut *tx).await?.rows_affected();
        let entry: Entry = sqlx::query_as(
            "SELECT * FROM waitlist_entries WHERE owner_id=$1 AND idempotency_key=$2",
        )
        .bind(owner)
        .bind(key)
        .fetch_one(&mut *tx)
        .await?;
        if (
            entry.run_id,
            entry.from_stop,
            entry.to_stop,
            entry.passengers,
            entry.accept_rac,
        ) != (
            request.run_id,
            request.from_stop,
            request.to_stop,
            request.passengers,
            accept_rac,
        ) {
            return Err(Error::KeyConflict);
        }
        if inserted == 1 {
            let capacity: i64 = sqlx::query_scalar("SELECT greatest(count(*) FILTER(WHERE rac_berth IS NULL),count(*) FILTER(WHERE rac_berth IS NOT NULL AND $2)) FROM seats WHERE run_id=$1")
                .bind(request.run_id)
                .bind(accept_rac)
                .fetch_one(&mut *tx)
                .await?;
            if capacity < i64::from(request.passengers) {
                return Err(Error::Invalid("group exceeds train inventory"));
            }
            admission::redeem(&mut tx, request.run_id, owner, grant).await?;
        }
        tx.commit().await?;
        Ok(entry)
    }

    pub async fn waitlist_status(&self, owner: Uuid, id: Uuid) -> Result<Entry, Error> {
        sqlx::query_as("SELECT * FROM waitlist_entries WHERE id=$1 AND owner_id=$2")
            .bind(id)
            .bind(owner)
            .fetch_optional(self.pool())
            .await?
            .ok_or(Error::NotFound)
    }
    pub async fn withdraw(&self, owner: Uuid, id: Uuid) -> Result<Entry, Error> {
        sqlx::query("UPDATE waitlist_entries SET state='CANCELLED' WHERE id=$1 AND owner_id=$2 AND state='WAITING'")
            .bind(id).bind(owner).execute(self.pool()).await?;
        let current = self.waitlist_status(owner, id).await?;
        if current.state == "OFFERED" {
            return Err(Error::TransitionConflict);
        }
        Ok(current)
    }

    pub async fn promote_waiters(&self) -> Result<(), Error> {
        let candidates:Vec<(Uuid,Uuid,bool)>=sqlx::query_as("SELECT w.id,w.owner_id,kind.shared FROM active_waiters w
          CROSS JOIN (VALUES(false),(true)) kind(shared)
          WHERE (NOT kind.shared OR (w.accept_rac AND w.state='WAITING'))
          AND NOT EXISTS (SELECT 1 FROM active_waiters older
            WHERE older.run_id=w.run_id AND older.ticket<w.ticket AND older.from_stop<w.to_stop AND older.to_stop>w.from_stop
            AND (NOT kind.shared OR (older.accept_rac AND older.state='WAITING')))
          AND w.passengers <= (SELECT count(*) FROM (SELECT 1 FROM seats s WHERE s.run_id=w.run_id
            AND (s.rac_berth IS NOT NULL)=kind.shared AND NOT EXISTS
              (SELECT 1 FROM seat_segment_claims c WHERE c.run_id=s.run_id AND c.seat_no=s.seat_no AND c.segment>=w.from_stop AND c.segment<w.to_stop)
            LIMIT w.passengers) free)
          ORDER BY w.ticket,kind.shared LIMIT 16").fetch_all(self.pool()).await?;
        for (id, owner, shared) in candidates {
            let entry = self.waitlist_status(owner, id).await?;
            let request = HoldRequest {
                run_id: entry.run_id,
                from_stop: entry.from_stop,
                to_stop: entry.to_stop,
                passengers: entry.passengers,
            };
            let key = format!("\u{1f}waitlist:{id}");
            let outcome = if let Some(booking) = entry.booking_id {
                if shared {
                    continue;
                }
                self.upgrade_berth(booking, id, &request).await
            } else {
                self.allocate(owner, &key, request, None, Some(id), shared)
                    .await
                    .map(|_| ())
            };
            match outcome {
                Ok(_) | Err(Error::Unavailable | Error::TransitionConflict) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

pub(crate) async fn priority(
    tx: &mut Transaction<'_, Postgres>,
    request: &HoldRequest,
    waiter: Option<Uuid>,
    shared: bool,
) -> Result<(), Error> {
    let ticket = if let Some(id) = waiter {
        Some(
            sqlx::query_scalar::<_, i64>(
                "SELECT ticket FROM waitlist_entries WHERE id=$1 AND state IN ('WAITING','OFFERED') FOR UPDATE",
            )
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(Error::TransitionConflict)?,
        )
    } else {
        None
    };
    let older: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM active_waiters WHERE run_id=$1 AND (NOT $5 OR (accept_rac AND state='WAITING'))
        AND from_stop<$3 AND to_stop>$2 AND ($4::bigint IS NULL OR ticket<$4))",
    )
    .bind(request.run_id)
    .bind(request.from_stop)
    .bind(request.to_stop)
    .bind(ticket)
    .bind(shared)
    .fetch_one(&mut **tx)
    .await?;
    if older {
        Err(Error::Unavailable)
    } else {
        Ok(())
    }
}

impl Reservations {
    async fn upgrade_berth(
        &self,
        id: Uuid,
        waiter: Uuid,
        request: &HoldRequest,
    ) -> Result<(), Error> {
        let mut tx = self.pool().begin().await?;
        sqlx::query("SELECT id FROM bookings WHERE id=$1 FOR UPDATE")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        let valid: Option<bool> = sqlx::query_scalar(
            "SELECT shared_berth AND (state='CONFIRMED' OR (state='HELD' AND expires_at>clock_timestamp()))
             FROM bookings WHERE id=$1",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        if valid != Some(true) {
            return Err(Error::TransitionConflict);
        }
        priority(&mut tx, request, Some(waiter), false).await?;
        if !crate::reservation::claim_group(&mut tx, id, request, false).await? {
            return Err(Error::Unavailable);
        }
        let upgraded = sqlx::query(
            "UPDATE bookings SET shared_berth=false,version=version+1
             WHERE id=$1 AND (state='CONFIRMED' OR expires_at>clock_timestamp())",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        if upgraded.rows_affected() == 0 {
            return Err(Error::TransitionConflict);
        }
        sqlx::query(
            "DELETE FROM seat_segment_claims c USING seats s WHERE c.booking_id=$1
             AND s.run_id=c.run_id AND s.seat_no=c.seat_no AND s.rac_berth IS NOT NULL",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        crate::reservation::emit(&mut tx, id, "RacUpgraded").await?;
        tx.commit().await?;
        Ok(())
    }
}
