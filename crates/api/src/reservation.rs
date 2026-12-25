use crate::quota::{self, Quota, TravelClass};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use uuid::Uuid;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HoldRequest {
    pub run_id: Uuid,
    pub from_stop: i32,
    pub to_stop: i32,
    pub passengers: i32,
    #[serde(
        default,
        skip_serializing_if = "TravelClass::is_default",
        rename = "class"
    )]
    pub travel_class: TravelClass,
    #[serde(default, skip_serializing_if = "Quota::is_default")]
    pub quota: Quota,
}

impl HoldRequest {
    pub fn validate(&self) -> Result<(), Error> {
        if self.from_stop < 0 || self.to_stop <= self.from_stop {
            return Err(Error::Invalid(
                "journey must have increasing non-negative stop indices",
            ));
        }
        if !(1..=6).contains(&self.passengers) {
            return Err(Error::Invalid("passengers must be between 1 and 6"));
        }
        if self.quota == Quota::Tatkal && self.passengers > 4 {
            return Err(Error::Invalid(
                "Tatkal permits up to four passengers per booking",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, FromRow)]
pub struct Booking {
    pub id: Uuid,
    pub run_id: Uuid,
    pub from_stop: i32,
    pub to_stop: i32,
    pub passengers: i32,
    #[serde(rename = "class")]
    pub travel_class: String,
    pub quota: String,
    pub state: String,
    pub version: i64,
    pub expires_at: DateTime<Utc>,
    pub seat_numbers: Vec<i32>,
    pub shared_berth: bool,
    pub rac_places: serde_json::Value,
    pub fare_minor: Option<i64>,
    pub pnr: Option<String>,
    pub travellers: serde_json::Value,
}

#[derive(Debug)]
pub enum Error {
    Invalid(&'static str),
    NotFound,
    Unavailable,
    AllocationBusy,
    QueueFull,
    QuotaWaitlistFull,
    QuotaClosed,
    BookingClosed,
    CancellationClosed,
    AccountLimit,
    TravellersRequired,
    TrainExists,
    EmailUnconfirmed,
    WaitlistClosed,
    RefundChanged,
    LinkExpired,
    FareUnavailable,
    EmailTaken,
    LoginFailed,
    SignInBusy,
    AdminOnly,
    QuotaIneligible,
    ProofRequired,
    AdmissionRequired,
    KeyConflict,
    TransitionConflict,
    Database(sqlx::Error),
    PaymentProvider(crate::payment_provider::ProviderError),
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

const EXPIRY_BATCH: usize = 100;

/// Unpaid holds and waiting entries one account may keep per train, counted together.
/// A waitlist offer turns one into the other, so it cannot add to the total.
pub const ACCOUNT_LIMIT: i64 = 2;

#[derive(Clone)]
pub struct Reservations {
    pool: PgPool,
    hold_seconds: i32,
    pub(crate) account_limit: i64,
    pub(crate) railway_waitlist: bool,
    pub(crate) confirmed_email: bool,
    pub(crate) cancellation_charges: bool,
    pub(crate) require_travellers: bool,
    pub(crate) stripe: Option<std::sync::Arc<crate::stripe::StripeProvider>>,
    pub(crate) provider_breaker: crate::payments::ProviderBreaker,
}

impl Reservations {
    pub fn new(pool: PgPool, hold_seconds: i32) -> Result<Self, Error> {
        if !(1..=600).contains(&hold_seconds) {
            return Err(Error::Invalid(
                "hold duration must be between 1 and 600 seconds",
            ));
        }
        Ok(Self {
            pool,
            hold_seconds,
            account_limit: ACCOUNT_LIMIT,
            railway_waitlist: false,
            confirmed_email: false,
            cancellation_charges: false,
            require_travellers: false,
            stripe: None,
            provider_breaker: Default::default(),
        })
    }

    pub fn with_account_limit(mut self, limit: i64) -> Self {
        self.account_limit = limit;
        self
    }

    /// Limit the waiting list and fill groups in part, as Indian Railways does.
    /// Otherwise a waiting group gets all its seats together, however long that takes.
    pub fn railway_waitlist(mut self, enabled: bool) -> Self {
        self.railway_waitlist = enabled;
        self
    }

    /// Accounts must confirm their email address before they hold or wait for seats, so
    /// throwaway accounts cannot take a train.
    pub fn require_confirmed_email(mut self, required: bool) -> Self {
        self.confirmed_email = required;
        self
    }

    /// Keep part of the fare when a paid trip is cancelled, more so near departure.
    /// Otherwise every cancellation is refunded in full.
    pub fn cancellation_charges(mut self, enabled: bool) -> Self {
        self.cancellation_charges = enabled;
        self
    }

    /// Refuse checkout until every passenger has a name and age.
    pub fn require_travellers(mut self, required: bool) -> Self {
        self.require_travellers = required;
        self
    }

    pub fn with_stripe(mut self, stripe: std::sync::Arc<crate::stripe::StripeProvider>) -> Self {
        self.stripe = Some(stripe);
        self
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Successful commands are durably idempotent; failed allocations can be retried.
    /// Unique seat-segment claims arbitrate races with bounded candidate retries.
    pub async fn hold(
        &self,
        owner: Uuid,
        key: &str,
        request: HoldRequest,
    ) -> Result<Booking, Error> {
        self.hold_with_grant(owner, key, request, None).await
    }
    pub async fn hold_with_grant(
        &self,
        owner: Uuid,
        key: &str,
        request: HoldRequest,
        grant: Option<&str>,
    ) -> Result<Booking, Error> {
        if key.starts_with('\u{1f}') {
            return Err(Error::Invalid("idempotency key uses a reserved prefix"));
        }
        self.allocate(owner, key, request, grant, None, false).await
    }

    #[tracing::instrument(name = "inventory.allocate", skip_all)]
    pub(crate) async fn allocate(
        &self,
        owner: Uuid,
        key: &str,
        request: HoldRequest,
        grant: Option<&str>,
        waiter: Option<Uuid>,
        shared: bool,
    ) -> Result<Booking, Error> {
        request.validate()?;
        if key.is_empty() || key.len() > 128 || !key.is_ascii() {
            return Err(Error::Invalid(
                "idempotency key must contain 1 to 128 ASCII bytes",
            ));
        }
        let payload = serde_json::to_value(&request).expect("HoldRequest is serializable");
        let mut tries = 0;
        while tries < 4 {
            tries += 1;
            let mut tx = self.pool.begin().await?;
            sqlx::query("SET LOCAL lock_timeout = '2s'")
                .execute(&mut *tx)
                .await?;
            sqlx::query("SET LOCAL statement_timeout = '5s'")
                .execute(&mut *tx)
                .await?;
            let stops: Option<i32> =
                sqlx::query_scalar("SELECT stop_count FROM train_runs WHERE id = $1 FOR SHARE")
                    .bind(request.run_id)
                    .fetch_optional(&mut *tx)
                    .await?;
            let Some(stops) = stops else {
                // The first booking on a timetabled train creates its coaches.
                tx.rollback().await?;
                self.ensure_run(request.run_id).await?;
                tries -= 1;
                continue;
            };
            if request.to_stop >= stops {
                return Err(Error::Invalid("destination is outside this route"));
            }
            let id = Uuid::new_v4();
            let inserted = sqlx::query(
                "INSERT INTO bookings (id, owner_id, idempotency_key, request, run_id,
                 from_stop, to_stop, passengers, state, shared_berth,expires_at,travel_class,quota)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,'HELD',$10,
                         clock_timestamp() + make_interval(secs => $9::double precision),$11,$12)
                 ON CONFLICT (owner_id, idempotency_key) DO NOTHING",
            )
            .bind(id)
            .bind(owner)
            .bind(key)
            .bind(&payload)
            .bind(request.run_id)
            .bind(request.from_stop)
            .bind(request.to_stop)
            .bind(request.passengers)
            .bind(f64::from(self.hold_seconds))
            .bind(shared)
            .bind(request.travel_class.code())
            .bind(request.quota.code())
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if inserted == 0 {
                let (existing_id, existing_request): (Uuid, serde_json::Value) = sqlx::query_as(
                    "SELECT id, request FROM bookings WHERE owner_id = $1 AND idempotency_key = $2",
                )
                .bind(owner)
                .bind(key)
                .fetch_one(&mut *tx)
                .await?;
                if existing_request != payload {
                    return Err(Error::KeyConflict);
                }
                tx.commit().await?;
                return self.get(owner, existing_id).await;
            }
            require_bookable(&mut tx, &request).await?;
            quota::check(&mut tx, owner, &request).await?;
            crate::waitlist::priority(&mut tx, &request, waiter, shared).await?;
            if waiter.is_none() {
                self.check_allowance(&mut tx, owner, request.run_id, id)
                    .await?;
                crate::admission::redeem(&mut tx, &request, owner, grant).await?;
            }
            if !claim_group(&mut tx, id, &request, shared).await? {
                tx.rollback().await?;
                tokio::task::yield_now().await;
                continue;
            }
            // Set the deadline after claims are acquired, not before contention waits.
            let priced: Option<bool> = sqlx::query_scalar(
                "UPDATE bookings SET
                    fare_minor=passengers*journey_fare(run_id,from_stop,to_stop,travel_class,quota),
                    expires_at = least(booking_cutoff(run_id,from_stop),
                    clock_timestamp() + make_interval(secs => $2::double precision))
                 WHERE id=$1 AND booking_cutoff(run_id,from_stop)>clock_timestamp()
                 RETURNING fare_minor IS NOT NULL AND (NOT $3 OR EXISTS(
                     SELECT 1 FROM run_stops s WHERE s.run_id=bookings.run_id AND s.distance_km IS NOT NULL))",
            )
            .bind(id)
            .bind(f64::from(self.hold_seconds))
            // The flat simulation price must never be charged to a real card.
            .bind(self.stripe.is_some())
            .fetch_optional(&mut *tx)
            .await?;
            match priced {
                None => return Err(Error::BookingClosed),
                Some(false) => return Err(Error::FareUnavailable),
                Some(true) => {}
            }
            if let Some(waiter) = waiter {
                sqlx::query(
                    "UPDATE waitlist_entries SET state='OFFERED',booking_id=$2 WHERE id=$1",
                )
                .bind(waiter)
                .bind(id)
                .execute(&mut *tx)
                .await?;
            }
            emit(&mut tx, id, "BookingHeld").await?;
            if waiter.is_some() {
                crate::mail::about_booking(&mut tx, id, "offer").await?;
            }
            tx.commit().await?;
            return self.get(owner, id).await;
        }
        Err(Error::AllocationBusy)
    }

    /// Refuse a new hold or waiting entry beyond the account's allowance. The lock
    /// stops parallel requests from each seeing a count below it. Take it before
    /// claiming any seats.
    pub(crate) async fn check_allowance(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        owner: Uuid,
        run: Uuid,
        new: Uuid,
    ) -> Result<(), Error> {
        let key = (owner.as_u128() ^ run.as_u128().rotate_left(64)) as i64;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(key)
            .execute(&mut **tx)
            .await?;
        let (active, unconfirmed): (i64, bool) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM bookings WHERE owner_id=$1 AND run_id=$2 AND id<>$3
                     AND state='HELD' AND expires_at>clock_timestamp())
                  + (SELECT count(*) FROM waitlist_entries WHERE owner_id=$1 AND run_id=$2 AND id<>$3
                     AND state='WAITING' AND boarding_deadline>clock_timestamp()),
                EXISTS(SELECT 1 FROM accounts WHERE owner_id=$1 AND email_verified_at IS NULL)",
        )
        .bind(owner)
        .bind(run)
        .bind(new)
        .fetch_one(&mut **tx)
        .await?;
        if self.confirmed_email && unconfirmed {
            return Err(Error::EmailUnconfirmed);
        }
        if active >= self.account_limit {
            return Err(Error::AccountLimit);
        }
        Ok(())
    }

    pub(crate) async fn ensure_run(&self, run: Uuid) -> Result<(), Error> {
        let exists: bool = sqlx::query_scalar("SELECT ensure_run($1)")
            .bind(run)
            .fetch_one(&self.pool)
            .await?;
        if exists { Ok(()) } else { Err(Error::NotFound) }
    }

    pub async fn get(&self, owner: Uuid, id: Uuid) -> Result<Booking, Error> {
        sqlx::query_as(
            "SELECT b.id, b.run_id, b.from_stop, b.to_stop, b.passengers, b.state, b.travel_class, b.quota,
                    b.version, b.expires_at,b.shared_berth,b.fare_minor,b.pnr,
                    COALESCE((SELECT jsonb_agg(jsonb_build_object('name',p.full_name,'age',p.age) ORDER BY p.position)
                        FROM booking_passengers p WHERE p.booking_id=b.id),'[]'::jsonb) AS travellers,
                    COALESCE((SELECT jsonb_agg(jsonb_build_object('seat_no',s.seat_no,'berth',s.rac_berth,'half',s.rac_half) ORDER BY s.seat_no)
                        FROM booking_seats bs JOIN seats s USING(run_id,seat_no)
                        WHERE bs.booking_id=b.id AND b.shared_berth AND s.rac_berth IS NOT NULL),'[]'::jsonb) AS rac_places,
                    ARRAY(SELECT bs.seat_no FROM booking_seats bs JOIN seats s USING(run_id,seat_no) WHERE bs.booking_id=b.id AND (s.rac_berth IS NOT NULL)=b.shared_berth ORDER BY bs.seat_no) AS seat_numbers
             FROM bookings b WHERE b.id = $1 AND b.owner_id = $2"
        ).bind(id).bind(owner).fetch_optional(&self.pool).await?.ok_or(Error::NotFound)
    }

    pub async fn cancel(&self, owner: Uuid, id: Uuid) -> Result<Booking, Error> {
        self.cancel_for(owner, id, None).await
    }

    /// Cancel only if at least `quoted` comes back, which is what the passenger agreed
    /// to. The refund can shrink while they are deciding.
    pub async fn cancel_for(
        &self,
        owner: Uuid,
        id: Uuid,
        quoted: Option<i64>,
    ) -> Result<Booking, Error> {
        let mut tx = self.pool.begin().await?;
        let state: Option<String> = sqlx::query_scalar(
            "SELECT state FROM bookings WHERE id = $1 AND owner_id = $2 FOR UPDATE",
        )
        .bind(id)
        .bind(owner)
        .fetch_optional(&mut *tx)
        .await?;
        let state = state.ok_or(Error::NotFound)?;
        if state == "CONFIRMED" {
            let open: bool = sqlx::query_scalar(
                "SELECT booking_cutoff(run_id,from_stop)>clock_timestamp() FROM bookings WHERE id=$1",
            )
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
            if !open {
                return Err(Error::CancellationClosed);
            }
        }
        if state == "HELD" || state == "CONFIRMED" {
            let expired: bool = sqlx::query_scalar(
                "SELECT state = 'HELD' AND least(expires_at, booking_cutoff(run_id,from_stop)) <= clock_timestamp() FROM bookings WHERE id = $1"
            ).bind(id).fetch_one(&mut *tx).await?;
            let (next, event) = if expired {
                ("EXPIRED", "BookingExpired")
            } else {
                ("CANCELLED", "BookingCancelled")
            };
            // Worked out once, so the amount checked is the amount returned.
            let refund: Option<i64> = sqlx::query_scalar(
                "SELECT CASE WHEN $2 THEN cancellation_refund($1) ELSE amount_minor END
                 FROM payments WHERE booking_id=$1 AND state='PAID'",
            )
            .bind(id)
            .bind(self.cancellation_charges)
            .fetch_optional(&mut *tx)
            .await?;
            if refund.zip(quoted).is_some_and(|(now, shown)| now < shown) {
                return Err(Error::RefundChanged);
            }
            transition(&mut tx, id, next, event, true).await?;
            sqlx::query(
                "UPDATE payments SET refund_minor=$2,retry_count=0,retry_after=clock_timestamp(),
                     state=CASE WHEN $2>0 THEN 'REFUND_PENDING' ELSE state END
                 WHERE booking_id=$1 AND state='PAID'",
            )
            .bind(id)
            .bind(refund)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        self.get(owner, id).await
    }

    /// Internal only, with no public endpoint. Settlement confirms through
    /// `reconcile`; this serves tests that need a confirmed booking without a payment.
    pub async fn confirm(&self, owner: Uuid, id: Uuid) -> Result<Booking, Error> {
        let mut tx = self.pool.begin().await?;
        let state: Option<String> = sqlx::query_scalar(
            "SELECT state FROM bookings WHERE id = $1 AND owner_id = $2 FOR UPDATE",
        )
        .bind(id)
        .bind(owner)
        .fetch_optional(&mut *tx)
        .await?;
        match state.as_deref() {
            None => return Err(Error::NotFound),
            Some("CONFIRMED") => {}
            Some("HELD") => {
                let valid: bool = sqlx::query_scalar(
                    "SELECT least(expires_at, booking_cutoff(run_id,from_stop)) > clock_timestamp() FROM bookings WHERE id = $1",
                )
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
                if !valid {
                    transition(&mut tx, id, "EXPIRED", "BookingExpired", true).await?;
                    tx.commit().await?;
                    return Err(Error::TransitionConflict);
                }
                let complete: bool = sqlx::query_scalar(
                    "SELECT (SELECT count(*) FROM seat_segment_claims WHERE booking_id = b.id)
                      = b.passengers * (b.to_stop - b.from_stop) FROM bookings b WHERE b.id = $1",
                )
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
                if !complete {
                    return Err(Error::TransitionConflict);
                }
                transition(&mut tx, id, "CONFIRMED", "BookingConfirmed", false).await?;
            }
            _ => return Err(Error::TransitionConflict),
        }
        tx.commit().await?;
        self.get(owner, id).await
    }

    pub async fn expire_due(&self) -> Result<usize, Error> {
        // A popular sale creates many holds that all end within seconds, so keep
        // going until none are due instead of returning seats 100 per second.
        let mut total = 0;
        loop {
            let count = self.expire_batch().await?;
            total += count;
            if count < EXPIRY_BATCH {
                return Ok(total);
            }
        }
    }

    async fn expire_batch(&self) -> Result<usize, Error> {
        let mut tx = self.pool.begin().await?;
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM bookings WHERE state = 'HELD' AND expires_at <= statement_timestamp()
             ORDER BY expires_at, id LIMIT $1 FOR UPDATE SKIP LOCKED",
        )
        .bind(EXPIRY_BATCH as i64)
        .fetch_all(&mut *tx)
        .await?;
        for id in &ids {
            transition(&mut tx, *id, "EXPIRED", "BookingExpired", true).await?;
        }
        tx.commit().await?;
        Ok(ids.len())
    }
}

pub(crate) async fn require_bookable(
    tx: &mut Transaction<'_, Postgres>,
    request: &HoldRequest,
) -> Result<(), Error> {
    let open: bool = sqlx::query_scalar("SELECT booking_cutoff($1,$2)>clock_timestamp()")
        .bind(request.run_id)
        .bind(request.from_stop)
        .fetch_one(&mut **tx)
        .await?;
    if !open {
        return Err(Error::BookingClosed);
    }
    Ok(())
}

pub(crate) async fn claim_group(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    request: &HoldRequest,
    shared: bool,
) -> Result<bool, Error> {
    let seats: Vec<i32> = sqlx::query_scalar(
                "SELECT s.seat_no FROM quota_inventory s WHERE s.run_id=$1 AND (s.rac_berth IS NOT NULL)=$5
                    AND s.travel_class=$6 AND quota_allows(s.tatkal_reserved,s.released_at,s.opens_at,
                        s.quota_from,s.quota_to,$7,$2,$3) AND NOT EXISTS (
                    SELECT 1 FROM seat_segment_claims c WHERE c.run_id = s.run_id
                    AND c.seat_no = s.seat_no AND c.segment >= $2 AND c.segment < $3)
                 ORDER BY s.seat_no LIMIT $4",
            )
            .bind(request.run_id)
            .bind(request.from_stop)
            .bind(request.to_stop)
            .bind(i64::from(request.passengers))
            .bind(shared)
            .bind(request.travel_class.code())
            .bind(request.quota.code())
            .fetch_all(&mut **tx)
            .await?;
    if seats.len() != request.passengers as usize {
        return Err(Error::Unavailable);
    }
    sqlx::query(
        "INSERT INTO booking_seats (booking_id, run_id, seat_no)
                         SELECT $1, $2, unnest($3::integer[])",
    )
    .bind(id)
    .bind(request.run_id)
    .bind(&seats)
    .execute(&mut **tx)
    .await?;
    let claimed = sqlx::query(
        "INSERT INTO seat_segment_claims (booking_id, run_id, seat_no, segment)
                 SELECT $1, $2, s, g FROM unnest($3::integer[]) s,
                 generate_series($4::integer, $5::integer - 1) g
                 ORDER BY s, g ON CONFLICT (run_id, seat_no, segment) DO NOTHING",
    )
    .bind(id)
    .bind(request.run_id)
    .bind(&seats)
    .bind(request.from_stop)
    .bind(request.to_stop)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    let required = (request.passengers * (request.to_stop - request.from_stop)) as u64;
    Ok(claimed == required)
}

pub(crate) async fn transition(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    state: &str,
    event: &str,
    release: bool,
) -> Result<(), Error> {
    if release {
        // Dispatch also takes the booking lock. An empty marker here proves
        // the provider was never called for this attempt.
        sqlx::query(
            "UPDATE payments SET state='FAILED'
             WHERE booking_id=$1 AND state='PENDING' AND charge_started_at IS NULL",
        )
        .bind(id)
        .execute(&mut **tx)
        .await?;
        sqlx::query("DELETE FROM seat_segment_claims WHERE booking_id = $1")
            .bind(id)
            .execute(&mut **tx)
            .await?;
    }
    let was_confirmed: bool = sqlx::query_scalar(
        "UPDATE bookings SET state=$2,version=version+1 WHERE id=$1 RETURNING pnr IS NOT NULL",
    )
    .bind(id)
    .bind(state)
    .fetch_one(&mut **tx)
    .await?;
    match event {
        "BookingConfirmed" => crate::mail::about_booking(tx, id, "ticket").await?,
        // Seats that were never paid for need no message.
        "BookingCancelled" if was_confirmed => {
            crate::mail::about_booking(tx, id, "cancelled").await?
        }
        _ => {}
    }
    emit(tx, id, event).await
}

pub(crate) async fn emit(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    event: &str,
) -> Result<(), Error> {
    sqlx::query(
        "INSERT INTO outbox_events (event_id, booking_id, aggregate_version, event_type, payload)
         SELECT $1, b.id, b.version, $2,
           jsonb_build_object('booking_id', b.id, 'state', b.state, 'version', b.version,
             'run_id', b.run_id, 'from_stop', b.from_stop, 'to_stop', b.to_stop,
             'expires_at', b.expires_at, 'shared_berth', b.shared_berth,
             'class', b.travel_class, 'quota', b.quota,
             'seats', ARRAY(SELECT bs.seat_no FROM booking_seats bs JOIN seats s USING(run_id,seat_no) WHERE bs.booking_id=b.id AND (s.rac_berth IS NOT NULL)=b.shared_berth ORDER BY bs.seat_no))
         FROM bookings b WHERE b.id = $3"
    ).bind(Uuid::new_v4()).bind(event).bind(id).execute(&mut **tx).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_invalid_journeys_and_group_sizes() {
        let mut request = HoldRequest {
            run_id: Uuid::new_v4(),
            from_stop: 0,
            to_stop: 2,
            passengers: 2,
            travel_class: Default::default(),
            quota: Default::default(),
        };
        assert!(request.validate().is_ok());
        request.to_stop = 0;
        assert!(request.validate().is_err());
        request.to_stop = 2;
        for count in [0, 7, -1] {
            request.passengers = count;
            assert!(request.validate().is_err());
        }
    }
}
