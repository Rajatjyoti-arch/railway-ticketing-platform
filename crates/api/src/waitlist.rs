use crate::{
    admission,
    quota::{self, Quota, TravelClass},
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
    #[serde(rename = "class")]
    pub travel_class: TravelClass,
    pub quota: Quota,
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
        if accept_rac && request.quota == Quota::Tatkal {
            return Err(Error::Invalid("RAC offers use the general pool"));
        }
        if key.is_empty() || key.len() > 128 || !key.is_ascii() {
            return Err(Error::Invalid("invalid idempotency key"));
        }
        // Refuse what cannot succeed before waiting for the train's lock, so refused
        // requests never delay real ones. Both rules are checked again under the lock.
        let (known, active, gated): (bool, i64, bool) = sqlx::query_as(
            "SELECT EXISTS(SELECT 1 FROM waitlist_entries WHERE owner_id=$1 AND idempotency_key=$3),
                (SELECT count(*) FROM bookings WHERE owner_id=$1 AND run_id=$2
                    AND state='HELD' AND expires_at>clock_timestamp())
              + (SELECT count(*) FROM waitlist_entries WHERE owner_id=$1 AND run_id=$2
                    AND state='WAITING' AND boarding_deadline>clock_timestamp()),
                EXISTS(SELECT 1 FROM sales WHERE run_id=$2)",
        )
        .bind(owner)
        .bind(request.run_id)
        .bind(key)
        .fetch_one(self.pool())
        .await?;
        if !known && active >= self.account_limit {
            return Err(Error::AccountLimit);
        }
        if !known && gated && grant.is_none() {
            return Err(Error::AdmissionRequired);
        }
        self.ensure_run(request.run_id).await?;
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
        let inserted=sqlx::query("INSERT INTO waitlist_entries(id,owner_id,idempotency_key,run_id,from_stop,to_stop,passengers,accept_rac,travel_class,quota)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) ON CONFLICT(owner_id,idempotency_key) DO NOTHING")
            .bind(id).bind(owner).bind(key).bind(request.run_id).bind(request.from_stop).bind(request.to_stop).bind(request.passengers).bind(accept_rac).bind(request.travel_class.code()).bind(request.quota.code())
            .execute(&mut *tx).await?.rows_affected();
        let entry: Entry = sqlx::query_as(
            "SELECT * FROM waitlist_statuses WHERE owner_id=$1 AND idempotency_key=$2",
        )
        .bind(owner)
        .bind(key)
        .fetch_one(&mut *tx)
        .await?;
        let requested: i32 = sqlx::query_scalar(
            "SELECT coalesce(requested,passengers) FROM waitlist_entries WHERE id=$1",
        )
        .bind(entry.id)
        .fetch_one(&mut *tx)
        .await?;
        if (
            entry.run_id,
            entry.from_stop,
            entry.to_stop,
            requested,
            entry.accept_rac,
            entry.travel_class,
            entry.quota,
        ) != (
            request.run_id,
            request.from_stop,
            request.to_stop,
            request.passengers,
            accept_rac,
            request.travel_class,
            request.quota,
        ) {
            return Err(Error::KeyConflict);
        }
        if inserted == 1 {
            crate::reservation::require_bookable(&mut tx, &request).await?;
            let charted: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM charts WHERE run_id=$1)")
                    .bind(request.run_id)
                    .fetch_one(&mut *tx)
                    .await?;
            if charted {
                return Err(Error::WaitlistClosed);
            }
            quota::check(&mut tx, owner, &request).await?;
            self.check_allowance(&mut tx, owner, request.run_id, id)
                .await?;
            let capacity: i64 = sqlx::query_scalar(
                "SELECT greatest(count(*) FILTER(WHERE rac_berth IS NULL),
                                 count(*) FILTER(WHERE rac_berth IS NOT NULL AND $2))
                 FROM quota_inventory s
                 WHERE s.run_id=$1 AND s.travel_class=$3 AND quota_allows(s.tatkal_reserved,
                     s.released_at,s.opens_at,s.quota_from,s.quota_to,$4,$5,$6)",
            )
            .bind(request.run_id)
            .bind(accept_rac)
            .bind(request.travel_class.code())
            .bind(request.quota.code())
            .bind(request.from_stop)
            .bind(request.to_stop)
            .fetch_one(&mut *tx)
            .await?;
            if capacity < i64::from(request.passengers) {
                return Err(Error::Invalid("group exceeds train inventory"));
            }
            if self.railway_waitlist && request.quota == Quota::General {
                // Count only journeys that compete for the same berths.
                let full: bool = sqlx::query_scalar(
                    "SELECT coalesce(sum(passengers),0)>waitlist_limit($2,$3) FROM active_waiters
                     WHERE run_id=$1 AND travel_class=$2 AND quota='GENERAL' AND state='WAITING'
                       AND from_stop<$5 AND to_stop>$4",
                )
                .bind(request.run_id)
                .bind(request.travel_class.code())
                .bind(capacity)
                .bind(request.from_stop)
                .bind(request.to_stop)
                .fetch_one(&mut *tx)
                .await?;
                if full {
                    return Err(Error::QuotaWaitlistFull);
                }
            }
            if request.quota == Quota::Tatkal {
                let waiting: i64 = sqlx::query_scalar(
                    "SELECT coalesce(sum(passengers),0) FROM active_waiters
                     WHERE run_id=$1 AND travel_class=$2 AND quota='TATKAL' AND state='WAITING'",
                )
                .bind(request.run_id)
                .bind(request.travel_class.code())
                .fetch_one(&mut *tx)
                .await?;
                if waiting > capacity {
                    return Err(Error::QuotaWaitlistFull);
                }
            }
            admission::redeem(&mut tx, &request, owner, grant).await?;
        }
        tx.commit().await?;
        Ok(entry)
    }

    pub async fn waitlist_status(&self, owner: Uuid, id: Uuid) -> Result<Entry, Error> {
        sqlx::query_as("SELECT * FROM waitlist_statuses WHERE id=$1 AND owner_id=$2")
            .bind(id)
            .bind(owner)
            .fetch_optional(self.pool())
            .await?
            .ok_or(Error::NotFound)
    }
    pub async fn withdraw(&self, owner: Uuid, id: Uuid) -> Result<Entry, Error> {
        sqlx::query("UPDATE waitlist_entries SET state='CANCELLED' WHERE id=$1 AND owner_id=$2 AND state='WAITING' AND boarding_deadline>clock_timestamp()")
            .bind(id).bind(owner).execute(self.pool()).await?;
        let current = self.waitlist_status(owner, id).await?;
        if current.state == "OFFERED" {
            return Err(Error::TransitionConflict);
        }
        Ok(current)
    }

    /// Offer seats in queue order. Under the railway rules, a group at the front that is
    /// too large for the free seats is offered those now, and the rest keeps its place.
    pub async fn promote_waiters(&self) -> Result<(), Error> {
        self.offer_seats().await?;
        if self.railway_waitlist && self.split_waiting_groups().await? {
            self.offer_seats().await?;
        }
        Ok(())
    }

    async fn split_waiting_groups(&self) -> Result<bool, Error> {
        let split = sqlx::query(
            "WITH front AS (
                SELECT w.id,(SELECT count(*) FROM quota_inventory s WHERE s.run_id=w.run_id
                    AND s.rac_berth IS NULL AND s.travel_class=w.travel_class
                    AND quota_allows(s.tatkal_reserved,s.released_at,s.opens_at,s.quota_from,s.quota_to,
                                     w.quota,w.from_stop,w.to_stop)
                    AND NOT EXISTS (SELECT 1 FROM seat_segment_claims c WHERE c.run_id=s.run_id
                        AND c.seat_no=s.seat_no AND c.segment>=w.from_stop AND c.segment<w.to_stop)) AS free
                FROM active_waiters w WHERE w.state='WAITING' AND w.passengers>1
                  AND NOT EXISTS (SELECT 1 FROM charts c WHERE c.run_id=w.run_id AND c.closes_at<=clock_timestamp())
                  AND NOT EXISTS (SELECT 1 FROM active_waiters older
                    WHERE older.run_id=w.run_id AND older.travel_class=w.travel_class AND older.quota=w.quota
                      AND older.ticket<w.ticket AND older.from_stop<w.to_stop AND older.to_stop>w.from_stop)
                ORDER BY w.ticket LIMIT 16
             ), chosen AS (
                SELECT w.*,f.free FROM waitlist_entries w JOIN front f USING (id)
                WHERE w.state='WAITING' AND f.free BETWEEN 1 AND w.passengers-1
                FOR UPDATE OF w SKIP LOCKED
             ), rest AS (
                INSERT INTO waitlist_entries(id,ticket,owner_id,idempotency_key,run_id,from_stop,to_stop,
                    passengers,accept_rac,travel_class,quota)
                SELECT gen_random_uuid(),ticket,owner_id,chr(31)||'rest:'||gen_random_uuid(),run_id,from_stop,
                    to_stop,passengers-free,accept_rac,travel_class,quota FROM chosen
             )
             UPDATE waitlist_entries w SET passengers=c.free,requested=coalesce(w.requested,w.passengers)
             FROM chosen c WHERE w.id=c.id",
        )
        .execute(self.pool())
        .await?;
        Ok(split.rows_affected() > 0)
    }

    async fn offer_seats(&self) -> Result<(), Error> {
        let candidates:Vec<(Uuid,Uuid,bool)>=sqlx::query_as("SELECT w.id,w.owner_id,kind.shared FROM active_waiters w
          CROSS JOIN (VALUES(false),(true)) kind(shared)
          WHERE (NOT kind.shared OR (w.accept_rac AND w.state='WAITING'))
          AND (w.state<>'WAITING' OR NOT EXISTS (SELECT 1 FROM charts c WHERE c.run_id=w.run_id AND c.closes_at<=clock_timestamp()))
          AND NOT EXISTS (SELECT 1 FROM active_waiters older
            WHERE older.run_id=w.run_id AND older.travel_class=w.travel_class AND older.quota=w.quota AND older.ticket<w.ticket AND older.from_stop<w.to_stop AND older.to_stop>w.from_stop
            AND (NOT kind.shared OR (older.accept_rac AND older.state='WAITING')))
          AND w.passengers <= (SELECT count(*) FROM (SELECT 1 FROM quota_inventory s WHERE s.run_id=w.run_id
            AND (s.rac_berth IS NOT NULL)=kind.shared AND s.travel_class=w.travel_class
            AND quota_allows(s.tatkal_reserved,s.released_at,s.opens_at,s.quota_from,s.quota_to,
                             w.quota,w.from_stop,w.to_stop) AND NOT EXISTS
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
                travel_class: entry.travel_class,
                quota: entry.quota,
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
                Ok(_)
                | Err(
                    Error::Unavailable
                    | Error::AllocationBusy
                    | Error::TransitionConflict
                    | Error::BookingClosed
                    | Error::FareUnavailable
                    | Error::QuotaClosed
                    | Error::QuotaIneligible,
                ) => {}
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
                "SELECT ticket FROM waitlist_entries WHERE id=$1 AND state IN ('WAITING','OFFERED') AND boarding_deadline>clock_timestamp() FOR UPDATE",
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
        AND from_stop<$3 AND to_stop>$2 AND ($4::bigint IS NULL OR ticket<$4)
        AND travel_class=$6 AND quota=$7)",
    )
    .bind(request.run_id)
    .bind(request.from_stop)
    .bind(request.to_stop)
    .bind(ticket)
    .bind(shared)
    .bind(request.travel_class.code())
    .bind(request.quota.code())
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
        sqlx::query("SELECT id FROM train_runs WHERE id=$1 FOR SHARE")
            .bind(request.run_id)
            .execute(&mut *tx)
            .await?;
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
        crate::reservation::require_bookable(&mut tx, request).await?;
        priority(&mut tx, request, Some(waiter), false).await?;
        if !crate::reservation::claim_group(&mut tx, id, request, false).await? {
            return Err(Error::Unavailable);
        }
        let upgraded = sqlx::query(
            "UPDATE bookings SET shared_berth=false,version=version+1
             WHERE id=$1 AND (state='CONFIRMED' OR expires_at>clock_timestamp())
               AND booking_cutoff(run_id,from_stop)>clock_timestamp()",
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
        crate::mail::about_booking(&mut tx, id, "upgraded").await?;
        tx.commit().await?;
        Ok(())
    }
}
