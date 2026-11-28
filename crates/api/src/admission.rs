use crate::reservation::Error;
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use serde::Serialize;
use sha2::Sha256;
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use uuid::Uuid;

pub async fn enable(pool: &PgPool, run: Uuid, rate: i32, capacity: i32) -> Result<(), Error> {
    if !(1..=1000).contains(&rate) || !(1..=1000000).contains(&capacity) {
        return Err(Error::Invalid("invalid sale rate or capacity"));
    }
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT id FROM train_runs WHERE id=$1 FOR UPDATE")
        .bind(run)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::NotFound)?;
    let key = [Uuid::new_v4().into_bytes(), Uuid::new_v4().into_bytes()].concat();
    sqlx::query("INSERT INTO sales(run_id,signing_key,grants_per_second,capacity) VALUES($1,$2,$3,$4)
        ON CONFLICT(run_id) DO UPDATE SET grants_per_second=excluded.grants_per_second, capacity=excluded.capacity")
        .bind(run).bind(key).bind(rate).bind(capacity).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

#[derive(FromRow)]
struct Entry {
    ticket: i64,
    expires_at: Option<DateTime<Utc>>,
    used: bool,
    expired: bool,
    signing_key: Vec<u8>,
}

#[derive(Serialize, PartialEq, Eq)]
pub struct Status {
    pub ticket: i64,
    pub state: &'static str,
    pub expires_at: Option<DateTime<Utc>>,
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
        coalesce(q.expires_at<=clock_timestamp(),false) AS expired,s.signing_key
        FROM queue_entries q JOIN sales s USING(run_id) WHERE q.run_id=$1 AND q.owner_id=$2",
    )
    .bind(run)
    .bind(owner)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::NotFound)?;
    let (state, grant) = match row.expires_at {
        _ if row.used => ("USED", None),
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
        grant,
    })
}

pub async fn join(pool: &PgPool, run: Uuid, owner: Uuid) -> Result<Status, Error> {
    // Reconnects are read-only. New joins and requeues obtain FIFO tickets while
    // holding the sale row, so a later join on this run cannot commit ahead.
    match status(pool, run, owner).await {
        Ok(current) if current.state != "EXPIRED" => return Ok(current),
        Err(Error::NotFound) | Ok(_) => {}
        Err(error) => return Err(error),
    }
    let mut tx = pool.begin().await?;
    let (participants, cap): (i32, i32) =
        sqlx::query_as("SELECT participants,capacity FROM sales WHERE run_id=$1 FOR UPDATE")
            .bind(run)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Error::NotFound)?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM queue_entries WHERE run_id=$1 AND owner_id=$2)",
    )
    .bind(run)
    .bind(owner)
    .fetch_one(&mut *tx)
    .await?;
    if !exists && participants >= cap {
        return Err(Error::QueueFull);
    }
    if !exists {
        sqlx::query("INSERT INTO queue_entries(run_id,owner_id) VALUES($1,$2)")
            .bind(run)
            .bind(owner)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE sales SET participants=participants+1 WHERE run_id=$1")
            .bind(run)
            .execute(&mut *tx)
            .await?;
    } else {
        sqlx::query("UPDATE queue_entries SET ticket=DEFAULT, expires_at=NULL WHERE run_id=$1 AND owner_id=$2 AND NOT used AND expires_at<=clock_timestamp()")
            .bind(run).bind(owner).execute(&mut *tx).await?;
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
        SELECT s.run_id,c.owner_id FROM sales s CROSS JOIN LATERAL
          (SELECT owner_id,ticket FROM queue_entries q WHERE q.run_id=s.run_id AND q.expires_at IS NULL
           ORDER BY ticket LIMIT s.grants_per_second) c
        ORDER BY c.ticket LIMIT $1
    ) UPDATE queue_entries q SET expires_at=clock_timestamp()+interval '30 seconds'
      FROM selected s WHERE q.run_id=s.run_id AND q.owner_id=s.owner_id AND q.expires_at IS NULL")
        .bind(limit).execute(&mut *tx).await?.rows_affected();
    tx.commit().await?;
    Ok(n)
}

pub(crate) async fn redeem(
    tx: &mut Transaction<'_, Postgres>,
    run: Uuid,
    owner: Uuid,
    grant: Option<&str>,
) -> Result<(), Error> {
    let key: Option<Vec<u8>> = sqlx::query_scalar("SELECT signing_key FROM sales WHERE run_id=$1")
        .bind(run)
        .fetch_optional(&mut **tx)
        .await?;
    let Some(key) = key else { return Ok(()) };
    let raw = grant
        .filter(|s| s.len() == 64)
        .and_then(|s| hex::decode(s).ok())
        .ok_or(Error::AdmissionRequired)?;
    let (ticket,expiry):(i64,DateTime<Utc>)=sqlx::query_as("SELECT ticket,expires_at FROM queue_entries WHERE run_id=$1 AND owner_id=$2 AND NOT used AND expires_at>clock_timestamp() FOR UPDATE")
        .bind(run).bind(owner).fetch_optional(&mut **tx).await?.ok_or(Error::AdmissionRequired)?;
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
