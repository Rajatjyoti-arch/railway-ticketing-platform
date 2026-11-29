use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

pub async fn issue(pool: &PgPool, owner: Uuid) -> Result<String, sqlx::Error> {
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    sqlx::query("INSERT INTO api_sessions VALUES ($1,$2,clock_timestamp() + interval '1 hour')")
        .bind(Sha256::digest(token.as_bytes()).to_vec())
        .bind(owner)
        .execute(pool)
        .await?;
    Ok(token)
}

pub async fn authenticate(
    pool: &PgPool,
    token: &str,
) -> Result<Option<(Uuid, DateTime<Utc>)>, sqlx::Error> {
    if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(None);
    }
    sqlx::query_as(
        "SELECT owner_id, expires_at FROM api_sessions WHERE token_hash=$1 AND expires_at > clock_timestamp()",
    )
    .bind(Sha256::digest(token.as_bytes()).to_vec())
    .fetch_optional(pool)
    .await
}
