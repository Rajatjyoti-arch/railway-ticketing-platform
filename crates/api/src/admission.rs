use crate::{
    quota::{Quota, TravelClass},
    reservation::{Error, HoldRequest},
};
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use uuid::Uuid;

pub async fn enable(pool: &PgPool, run: Uuid, rate: i32, capacity: i32) -> Result<(), Error> {
    configure(pool, run, rate, capacity, None).await
}

pub async fn configure(
    pool: &PgPool,
    run: Uuid,
    rate: i32,
    capacity: i32,
    opens_at: Option<DateTime<Utc>>,
) -> Result<(), Error> {
    let mut tx = pool.begin().await?;
    configure_on(&mut tx, run, rate, capacity, opens_at).await?;
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn configure_on(
    tx: &mut Transaction<'_, Postgres>,
    run: Uuid,
    rate: i32,
    capacity: i32,
    opens_at: Option<DateTime<Utc>>,
) -> Result<(), Error> {
    if !(1..=1000).contains(&rate) || !(1..=1000000).contains(&capacity) {
        return Err(Error::Invalid("invalid sale rate or capacity"));
    }
    sqlx::query("SELECT id FROM train_runs WHERE id=$1 FOR UPDATE")
        .bind(run)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(Error::NotFound)?;
    let key = [Uuid::new_v4().into_bytes(), Uuid::new_v4().into_bytes()].concat();
    sqlx::query(
        "INSERT INTO sales(run_id,signing_key,grants_per_second,capacity,opens_at)
         VALUES($1,$2,$3,$4,coalesce($5,'-infinity'))
         ON CONFLICT(run_id) DO UPDATE SET grants_per_second=excluded.grants_per_second,
           capacity=excluded.capacity, opens_at=coalesce($5,sales.opens_at)",
    )
    .bind(run)
    .bind(key)
    .bind(rate)
    .bind(capacity)
    .bind(opens_at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
pub struct Scope {
    #[serde(default, rename = "class")]
    pub travel_class: Option<TravelClass>,
    #[serde(default)]
    pub quota: Option<Quota>,
}

impl Scope {
    fn specified(self) -> bool {
        self.travel_class.is_some() || self.quota.is_some()
    }
}

#[derive(FromRow)]
struct Entry {
    ticket: i64,
    expires_at: Option<DateTime<Utc>>,
    used: bool,
    expired: bool,
    signing_key: Vec<u8>,
    opens_at: Option<DateTime<Utc>>,
    travel_class: TravelClass,
    quota: Quota,
    closed: bool,
}

#[derive(Serialize, PartialEq, Eq)]
pub struct Status {
    pub ticket: i64,
    pub state: &'static str,
    pub expires_at: Option<DateTime<Utc>>,
    pub opens_at: Option<DateTime<Utc>>,
    #[serde(rename = "class")]
    pub travel_class: TravelClass,
    pub quota: Quota,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grant: Option<String>,
}

fn mac(key: &[u8], run: Uuid, owner: Uuid, ticket: i64, expires: DateTime<Utc>) -> Hmac<Sha256> {
    let mut mac = Hmac::new_from_slice(key).expect("HMAC accepts a sale key");
    mac.update(b"railway-admission-v1");
    mac.update(run.as_bytes());
    mac.update(owner.as_bytes());
    mac.update(&ticket.to_be_bytes());
    mac.update(&expires.timestamp_micros().to_be_bytes());
    mac
}

pub async fn status(pool: &PgPool, run: Uuid, owner: Uuid) -> Result<Status, Error> {
    let row: Entry = sqlx::query_as(
        "SELECT q.ticket,q.expires_at,q.used,
        coalesce(q.expires_at<=clock_timestamp(),false) AS expired,s.signing_key,
        nullif(greatest(s.opens_at,p.opens_at),'-infinity') AS opens_at,
        q.travel_class,q.quota,
        CASE WHEN q.quota='TATKAL' THEN p.run_id IS NULL OR p.released_at IS NOT NULL
               OR last_boarding_cutoff(q.run_id,p.from_stop,p.to_stop)<=statement_timestamp()
             ELSE last_boarding_cutoff(q.run_id,0,NULL)<=statement_timestamp()
        END AS closed
        FROM queue_entries q JOIN sales s USING(run_id)
        LEFT JOIN tatkal_pools p ON q.quota='TATKAL' AND p.run_id=q.run_id AND p.travel_class=q.travel_class
        WHERE q.run_id=$1 AND q.owner_id=$2",
    )
    .bind(run)
    .bind(owner)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::NotFound)?;
    let (state, grant) = match row.expires_at {
        _ if row.used => ("USED", None),
        _ if row.closed => ("CLOSED", None),
        _ if row.expired => ("EXPIRED", None),
        None => ("WAITING", None),
        Some(deadline) => (
            "ADMITTED",
            Some(hex::encode(
                mac(&row.signing_key, run, owner, row.ticket, deadline)
                    .finalize()
                    .into_bytes(),
            )),
        ),
    };
    Ok(Status {
        ticket: row.ticket,
        state,
        expires_at: row.expires_at,
        opens_at: row.opens_at,
        travel_class: row.travel_class,
        quota: row.quota,
        grant,
    })
}

pub async fn join(pool: &PgPool, run: Uuid, owner: Uuid) -> Result<Status, Error> {
    join_in_scope(pool, run, owner, None, Scope::default()).await
}

pub async fn join_in_scope(
    pool: &PgPool,
    run: Uuid,
    owner: Uuid,
    proof: Option<&str>,
    scope: Scope,
) -> Result<Status, Error> {
    // Reconnects are read-only. An unscoped requeue keeps its original class and quota.
    let current = match status(pool, run, owner).await {
        Ok(current) => Some(current),
        Err(Error::NotFound) => None,
        Err(error) => return Err(error),
    };
    let (class, quota) = match &current {
        Some(current) if !scope.specified() => (current.travel_class, current.quota),
        _ => (
            scope.travel_class.unwrap_or_default(),
            scope.quota.unwrap_or_default(),
        ),
    };
    let selected = |current: &Status| current.travel_class == class && current.quota == quota;
    if let Some(current) = current
        && current.state != "EXPIRED"
        && selected(&current)
    {
        return Ok(current);
    }
    let mut tx = pool.begin().await?;
    let (participants,cap,key,bits,window):(i32,i32,Vec<u8>,i32,i64)=sqlx::query_as(
        "SELECT participants,capacity,signing_key,proof_bits,floor(extract(epoch FROM clock_timestamp())/30)::bigint FROM sales WHERE run_id=$1 FOR UPDATE")
        .bind(run).fetch_optional(&mut *tx).await?.ok_or(Error::NotFound)?;
    if !valid_proof(&key, run, owner, bits, window, proof) {
        return Err(Error::ProofRequired);
    }
    let run_open: bool =
        sqlx::query_scalar("SELECT last_boarding_cutoff($1,0,NULL)>statement_timestamp()")
            .bind(run)
            .fetch_one(&mut *tx)
            .await?;
    if !run_open {
        return Err(Error::BookingClosed);
    }
    if quota == Quota::Tatkal {
        let (open_pool, eligible): (bool, bool) = sqlx::query_as(
            "SELECT EXISTS(SELECT 1 FROM tatkal_pools WHERE run_id=$1 AND travel_class=$2
                 AND released_at IS NULL
                 AND last_boarding_cutoff(run_id,from_stop,to_stop)>statement_timestamp()),
                    EXISTS(SELECT 1 FROM tatkal_eligible_accounts WHERE owner_id=$3)",
        )
        .bind(run)
        .bind(class.code())
        .bind(owner)
        .fetch_one(&mut *tx)
        .await?;
        if !open_pool {
            return Err(Error::QuotaClosed);
        }
        if !eligible {
            return Err(Error::QuotaIneligible);
        }
    }
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM queue_entries WHERE run_id=$1 AND owner_id=$2)",
    )
    .bind(run)
    .bind(owner)
    .fetch_one(&mut *tx)
    .await?;
    if !exists {
        let mut participants = participants;
        if participants >= cap {
            // Turns that passed unused give their places back.
            let freed = sqlx::query(
                "DELETE FROM queue_entries WHERE run_id=$1 AND NOT used
                 AND expires_at<clock_timestamp()-interval '1 minute'",
            )
            .bind(run)
            .execute(&mut *tx)
            .await?
            .rows_affected() as i32;
            sqlx::query("UPDATE sales SET participants=participants-$2 WHERE run_id=$1")
                .bind(run)
                .bind(freed)
                .execute(&mut *tx)
                .await?;
            participants -= freed;
        }
        if participants >= cap {
            return Err(Error::QueueFull);
        }
        sqlx::query(
            "INSERT INTO queue_entries(run_id,owner_id,travel_class,quota) VALUES($1,$2,$3,$4)",
        )
        .bind(run)
        .bind(owner)
        .bind(class.code())
        .bind(quota.code())
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE sales SET participants=participants+1 WHERE run_id=$1")
            .bind(run)
            .execute(&mut *tx)
            .await?;
    } else {
        if scope.specified() {
            let changed = sqlx::query(
                "UPDATE queue_entries SET travel_class=$3, quota=$4,
                       ticket=CASE WHEN expires_at IS NULL THEN ticket ELSE nextval(pg_get_serial_sequence('queue_entries','ticket')) END,
                       expires_at=NULL, issued_window=NULL
                 WHERE run_id=$1 AND owner_id=$2 AND NOT used
                   AND (expires_at IS NULL OR expires_at<=clock_timestamp())",
            ).bind(run).bind(owner).bind(class.code()).bind(quota.code())
                .execute(&mut *tx).await?.rows_affected();
            if changed == 0 {
                tx.rollback().await?;
                let current = status(pool, run, owner).await?;
                return if selected(&current) {
                    Ok(current)
                } else {
                    Err(Error::TransitionConflict)
                };
            }
        } else {
            sqlx::query("UPDATE queue_entries SET ticket=DEFAULT, expires_at=NULL, issued_window=NULL WHERE run_id=$1 AND owner_id=$2 AND NOT used AND expires_at<=clock_timestamp()")
                .bind(run).bind(owner).execute(&mut *tx).await?;
        }
    }
    tx.commit().await?;
    status(pool, run, owner).await
}

pub async fn admit(pool: &PgPool) -> Result<u64, Error> {
    let mut tx = pool.begin().await?;
    let limit:Option<i32>=sqlx::query_scalar("UPDATE admission_clock SET grant_window=floor(extract(epoch FROM statement_timestamp()))::bigint
        WHERE singleton AND grant_window<floor(extract(epoch FROM statement_timestamp()))::bigint RETURNING global_limit")
        .fetch_optional(&mut *tx).await?;
    let Some(limit) = limit else { return Ok(0) };
    let n=sqlx::query("WITH selected AS (
        -- Share the global budget between trains: every train's first passenger, then
        -- every second one. A long queue for one train cannot starve another.
        SELECT s.run_id,c.owner_id,c.travel_class,c.quota FROM sales s CROSS JOIN LATERAL
          (SELECT owner_id,ticket,travel_class,quota,row_number() OVER (ORDER BY ticket) AS place FROM (
              (SELECT owner_id,ticket,travel_class,quota FROM queue_entries
               WHERE run_id=s.run_id AND expires_at IS NULL AND quota='GENERAL'
               ORDER BY ticket LIMIT s.grants_per_second)
              UNION ALL
              SELECT candidates.* FROM tatkal_pools p CROSS JOIN LATERAL (
                  SELECT owner_id,ticket,travel_class,quota FROM queue_entries
                  WHERE run_id=p.run_id AND travel_class=p.travel_class
                    AND expires_at IS NULL AND quota='TATKAL'
                  ORDER BY ticket LIMIT s.grants_per_second
              ) candidates
              WHERE p.run_id=s.run_id AND p.released_at IS NULL AND p.opens_at<=statement_timestamp()
                AND last_boarding_cutoff(p.run_id,p.from_stop,p.to_stop)>statement_timestamp()
          ) eligible ORDER BY ticket LIMIT s.grants_per_second) c
        WHERE s.opens_at <= statement_timestamp()
          AND last_boarding_cutoff(s.run_id,0,NULL)>statement_timestamp()
        ORDER BY c.place,c.ticket LIMIT $1
    ) UPDATE queue_entries q SET expires_at=clock_timestamp()+interval '30 seconds',
      issued_window=(SELECT grant_window FROM admission_clock WHERE singleton)
      FROM selected s WHERE q.run_id=s.run_id AND q.owner_id=s.owner_id AND q.expires_at IS NULL
        AND q.travel_class=s.travel_class AND q.quota=s.quota")
        .bind(limit).execute(&mut *tx).await?.rows_affected();
    tx.commit().await?;
    Ok(n)
}

pub(crate) async fn redeem(
    tx: &mut Transaction<'_, Postgres>,
    request: &HoldRequest,
    owner: Uuid,
    grant: Option<&str>,
) -> Result<(), Error> {
    let run = request.run_id;
    let key: Option<Vec<u8>> = sqlx::query_scalar("SELECT signing_key FROM sales WHERE run_id=$1")
        .bind(run)
        .fetch_optional(&mut **tx)
        .await?;
    let Some(key) = key else { return Ok(()) };
    let raw = grant
        .filter(|s| s.len() == 64)
        .and_then(|s| hex::decode(s).ok())
        .ok_or(Error::AdmissionRequired)?;
    let (ticket,expiry):(i64,DateTime<Utc>)=sqlx::query_as("SELECT ticket,expires_at FROM queue_entries WHERE run_id=$1 AND owner_id=$2 AND NOT used AND expires_at>clock_timestamp() AND travel_class=$3 AND quota=$4 FOR UPDATE")
        .bind(run).bind(owner).bind(request.travel_class.code()).bind(request.quota.code()).fetch_optional(&mut **tx).await?.ok_or(Error::AdmissionRequired)?;
    mac(&key, run, owner, ticket, expiry)
        .verify_slice(&raw)
        .map_err(|_| Error::AdmissionRequired)?;
    let result=sqlx::query("UPDATE queue_entries SET used=true WHERE run_id=$1 AND owner_id=$2 AND NOT used AND expires_at>clock_timestamp()")
        .bind(run).bind(owner).execute(&mut **tx).await?;
    if result.rows_affected() != 1 {
        return Err(Error::AdmissionRequired);
    }
    Ok(())
}

#[derive(Serialize)]
pub struct Challenge {
    pub challenge: String,
    pub difficulty: u32,
    pub window: i64,
}

fn challenge_bytes(key: &[u8], run: Uuid, owner: Uuid, window: i64, bits: i32) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("sale key");
    mac.update(b"railway-join-proof-v1");
    mac.update(run.as_bytes());
    mac.update(owner.as_bytes());
    mac.update(&window.to_be_bytes());
    mac.update(&bits.to_be_bytes());
    mac.finalize().into_bytes().into()
}

pub async fn challenge(pool: &PgPool, run: Uuid, owner: Uuid) -> Result<Challenge, Error> {
    let (key, bits, window): (Vec<u8>, i32, i64) = sqlx::query_as(
        "SELECT signing_key,proof_bits,
        floor(extract(epoch FROM statement_timestamp())/30)::bigint FROM sales WHERE run_id=$1",
    )
    .bind(run)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::NotFound)?;
    Ok(Challenge {
        challenge: hex::encode(challenge_bytes(&key, run, owner, window, bits)),
        difficulty: bits as u32,
        window,
    })
}

fn valid_proof(
    key: &[u8],
    run: Uuid,
    owner: Uuid,
    bits: i32,
    now_window: i64,
    proof: Option<&str>,
) -> bool {
    use sha2::Digest;
    if bits == 0 {
        return true;
    }
    let Some((window, nonce)) = proof.and_then(|p| p.split_once('.')) else {
        return false;
    };
    let (Ok(window), Ok(nonce)) = (window.parse::<i64>(), nonce.parse::<u64>()) else {
        return false;
    };
    if window != now_window && window != now_window - 1 {
        return false;
    }
    let mut hash = Sha256::new();
    hash.update(challenge_bytes(key, run, owner, window, bits));
    hash.update(nonce.to_be_bytes());
    let digest = hash.finalize();
    u32::from_be_bytes(digest[..4].try_into().unwrap()).leading_zeros() >= bits as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn proof_binds_account_sale_difficulty_and_window() {
        use sha2::Digest;
        let key = [77; 32];
        let run = Uuid::new_v4();
        let owner = Uuid::new_v4();
        let challenge = challenge_bytes(&key, run, owner, 100, 10);
        let nonce = (0u64..)
            .find(|nonce| {
                let mut hash = Sha256::new();
                hash.update(challenge);
                hash.update(nonce.to_be_bytes());
                let digest = hash.finalize();
                u32::from_be_bytes(digest[..4].try_into().unwrap()).leading_zeros() >= 10
            })
            .unwrap();
        let proof = format!("100.{nonce}");
        assert!(valid_proof(&key, run, owner, 10, 101, Some(&proof)));
        assert!(!valid_proof(&key, run, owner, 10, 102, Some(&proof)));
        assert!(!valid_proof(&key, run, owner, 10, 100, None));
        assert_ne!(
            challenge_bytes(&key, run, Uuid::new_v4(), 100, 10),
            challenge
        );
        assert_ne!(
            challenge_bytes(&key, Uuid::new_v4(), owner, 100, 10),
            challenge
        );
        assert_ne!(challenge_bytes(&key, run, owner, 100, 12), challenge);
    }
}
