use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

pub async fn issue(pool: &PgPool, owner: Uuid) -> Result<String, sqlx::Error> {
    let mut connection = pool.acquire().await?;
    issue_on(&mut connection, owner).await
}

pub(crate) async fn issue_on(
    connection: &mut PgConnection,
    owner: Uuid,
) -> Result<String, sqlx::Error> {
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    sqlx::query("INSERT INTO api_sessions VALUES ($1,$2,clock_timestamp() + interval '1 hour')")
        .bind(Sha256::digest(token.as_bytes()).to_vec())
        .bind(owner)
        .execute(connection)
        .await?;
    Ok(token)
}

/// Call only after a trusted adapter has validated issuer, subject and token claims.
/// An issuer/subject pair gets one stable owner ID even across concurrent logins.
pub async fn issue_for_external_identity(
    pool: &PgPool,
    issuer: &str,
    subject: &str,
) -> Result<(Uuid, String), sqlx::Error> {
    let mut tx = pool.begin().await?;
    let inserted = sqlx::query_scalar(
        "INSERT INTO external_identities (issuer,subject,owner_id) VALUES ($1,$2,$3)
         ON CONFLICT (issuer,subject) DO NOTHING RETURNING owner_id",
    )
    .bind(issuer)
    .bind(subject)
    .bind(Uuid::new_v4())
    .fetch_optional(&mut *tx)
    .await?;
    let owner = match inserted {
        Some(owner) => owner,
        None => {
            sqlx::query_scalar(
                "SELECT owner_id FROM external_identities WHERE issuer=$1 AND subject=$2",
            )
            .bind(issuer)
            .bind(subject)
            .fetch_one(&mut *tx)
            .await?
        }
    };
    let token = issue_on(&mut tx, owner).await?;
    tx.commit().await?;
    Ok((owner, token))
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

pub async fn revoke(pool: &PgPool, token: &str) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM api_sessions WHERE token_hash=$1")
        .bind(Sha256::digest(token.as_bytes()).to_vec())
        .execute(pool)
        .await?;
    Ok(())
}
