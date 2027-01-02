//! Email and password sign-in. Sessions are the same opaque bearer tokens the CLI issues.
use crate::{
    http::ApiError,
    reservation::{Error, Reservations},
    sessions,
    traffic::ClientNetwork,
};
use argon2::{
    Argon2, PasswordHash, PasswordHasher, PasswordVerifier,
    password_hash::{SaltString, rand_core::OsRng},
};
use axum::{
    Extension, Json,
    extract::{Request, State},
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use std::{
    net::{IpAddr, Ipv4Addr},
    sync::{Arc, LazyLock},
    time::Duration,
};
use tokio::sync::Semaphore;
use uuid::Uuid;

const FREE_ATTEMPTS: i32 = 5;
// Each hash uses about 19 MiB and a full core. Bound both across all requests.
static HASHING: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(2)));
static UNKNOWN_ACCOUNT: LazyLock<String> = LazyLock::new(|| hash("no such account"));

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Registration {
    name: String,
    email: String,
    password: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Login {
    email: String,
    password: String,
}

#[derive(Serialize, FromRow)]
pub(crate) struct Profile {
    pub account_id: Uuid,
    pub name: String,
    pub email: Option<String>,
    pub email_confirmed: bool,
    pub is_admin: bool,
}

#[derive(Serialize)]
pub(crate) struct SignedIn {
    pub token: String,
    pub profile: Profile,
}

fn hash(password: &str) -> String {
    Argon2::default()
        .hash_password(password.as_bytes(), &SaltString::generate(&mut OsRng))
        .expect("default Argon2 parameters are valid")
        .to_string()
}

fn matches(password: &str, stored: &str) -> bool {
    PasswordHash::new(stored).is_ok_and(|parsed| {
        Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok()
    })
}

async fn off_thread<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Error> {
    let permit = tokio::time::timeout(Duration::from_secs(3), HASHING.clone().acquire_owned())
        .await
        .map_err(|_| Error::SignInBusy)?
        .expect("semaphore stays open");
    // The work owns the permit. A disconnected client cannot free it early.
    tokio::task::spawn_blocking(move || {
        let result = work();
        drop(permit);
        result
    })
    .await
    .map_err(|_| Error::SignInBusy)
}

fn normal_email(raw: &str) -> Result<String, Error> {
    let email = raw.trim().to_lowercase();
    let valid = email.len() <= 254
        && !email.chars().any(|c| c.is_whitespace() || c.is_control())
        && email.split_once('@').is_some_and(|(user, host)| {
            !user.is_empty()
                && !host.contains('@')
                && host.contains('.')
                && host.split('.').all(|label| !label.is_empty())
        });
    if valid {
        Ok(email)
    } else {
        Err(Error::Invalid("enter a valid email address"))
    }
}

/// Trim a person's name and collapse inner spaces.
pub(crate) fn clean_name(raw: &str) -> Result<String, Error> {
    let name = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if !(2..=80).contains(&name.chars().count()) || name.chars().any(char::is_control) {
        return Err(Error::Invalid("names must contain 2 to 80 characters"));
    }
    Ok(name)
}

fn check_password(password: &str) -> Result<(), Error> {
    if password.chars().count() < 10 || password.len() > 128 {
        return Err(Error::Invalid("use a password of 10 to 128 characters"));
    }
    Ok(())
}

pub async fn register(
    pool: &PgPool,
    name: &str,
    email: &str,
    password: &str,
) -> Result<(Uuid, String), Error> {
    let (name, email) = (clean_name(name)?, normal_email(email)?);
    check_password(password)?;
    let secret = password.to_owned();
    let hashed = off_thread(move || hash(&secret)).await?;
    let owner = Uuid::new_v4();
    // One transaction, so a failure never leaves the address taken without a link.
    let mut tx = pool.begin().await?;
    let inserted = sqlx::query(
        "INSERT INTO accounts(owner_id,email,display_name,password_hash) VALUES($1,$2,$3,$4)
         ON CONFLICT (email) DO NOTHING",
    )
    .bind(owner)
    .bind(&email)
    .bind(name)
    .bind(hashed)
    .execute(&mut *tx)
    .await?;
    if inserted.rows_affected() == 0 {
        return Err(Error::EmailTaken);
    }
    crate::mail::queue_link(&mut tx, &email, "confirm").await?;
    let token = sessions::issue_on(&mut tx, owner).await?;
    tx.commit().await?;
    Ok((owner, token))
}

/// Unknown, wrong and paused sign-ins give one answer, so it reveals no accounts.
pub async fn login(
    pool: &PgPool,
    email: &str,
    password: &str,
    network: IpAddr,
) -> Result<(Uuid, String), Error> {
    let (owner, verified) = verify(pool, email, password, network).await?;
    let mut tx = pool.begin().await?;
    // Checking takes a while. A password changed meanwhile must not open a session,
    // and the lock makes a later change wait, so that it ends this session too.
    let current: Option<Uuid> = sqlx::query_scalar(
        "SELECT owner_id FROM accounts WHERE owner_id=$1 AND password_hash=$2 FOR SHARE",
    )
    .bind(owner)
    .bind(verified)
    .fetch_optional(&mut *tx)
    .await?;
    let token = sessions::issue_on(&mut tx, current.ok_or(Error::LoginFailed)?).await?;
    tx.commit().await?;
    Ok((owner, token))
}

/// Check a password. Returns the account and the stored hash that matched.
async fn verify(
    pool: &PgPool,
    email: &str,
    password: &str,
    network: IpAddr,
) -> Result<(Uuid, String), Error> {
    if password.len() > 128 {
        return Err(Error::LoginFailed);
    }
    let email = normal_email(email)?;
    let digest = Sha256::digest(email.as_bytes()).to_vec();
    // Count the attempt before checking it, so parallel guesses cannot share one.
    let admitted = sqlx::query(
        "INSERT INTO sign_in_failures AS f(email_digest,network) VALUES($1,$2::inet)
         ON CONFLICT (email_digest,network) DO UPDATE SET last_at=clock_timestamp(),
             failures=CASE WHEN f.last_at<clock_timestamp()-interval '15 minutes' THEN 1
                           ELSE f.failures+1 END
         WHERE f.failures<$3 OR f.last_at<clock_timestamp()-interval '1 minute'",
    )
    .bind(&digest)
    .bind(network.to_string())
    .bind(FREE_ATTEMPTS)
    .execute(pool)
    .await?;
    if admitted.rows_affected() == 0 {
        return Err(Error::LoginFailed);
    }
    let account: Option<(Uuid, String)> =
        sqlx::query_as("SELECT owner_id,password_hash FROM accounts WHERE email=$1")
            .bind(email)
            .fetch_optional(pool)
            .await?;
    let (owner, stored) = match account {
        Some((owner, stored)) => (Some(owner), stored),
        None => (None, UNKNOWN_ACCOUNT.clone()),
    };
    let secret = password.to_owned();
    let hash = stored.clone();
    let correct = off_thread(move || matches(&secret, &hash)).await?;
    let Some(owner) = owner.filter(|_| correct) else {
        return Err(Error::LoginFailed);
    };
    sqlx::query("DELETE FROM sign_in_failures WHERE email_digest=$1 AND network=$2::inet")
        .bind(digest)
        .bind(network.to_string())
        .execute(pool)
        .await?;
    Ok((owner, stored))
}

/// Ends every other session, so whoever learned the old password is signed out.
pub async fn change_password(
    pool: &PgPool,
    owner: Uuid,
    current: &str,
    new: &str,
    network: IpAddr,
) -> Result<String, Error> {
    check_password(new)?;
    let email: Option<String> = sqlx::query_scalar("SELECT email FROM accounts WHERE owner_id=$1")
        .bind(owner)
        .fetch_optional(pool)
        .await?;
    // Signing in again also limits guesses made from a stolen session.
    let email = email.ok_or(Error::NotFound)?;
    let (_, verified) = verify(pool, &email, current, network).await?;
    let hashed = hash_password(new).await?;
    let mut tx = pool.begin().await?;
    // A reset may have finished since the check. It must not be undone.
    let current: Option<Uuid> = sqlx::query_scalar(
        "SELECT owner_id FROM accounts WHERE owner_id=$1 AND password_hash=$2 FOR UPDATE",
    )
    .bind(owner)
    .bind(verified)
    .fetch_optional(&mut *tx)
    .await?;
    let token = set_password(&mut tx, current.ok_or(Error::LoginFailed)?, hashed).await?;
    tx.commit().await?;
    Ok(token)
}

async fn hash_password(password: &str) -> Result<String, Error> {
    let secret = password.to_owned();
    off_thread(move || hash(&secret)).await
}

/// Ends every session and unused reset link along with the old password, then opens
/// a new session.
async fn set_password(
    tx: &mut Transaction<'_, Postgres>,
    owner: Uuid,
    hashed: String,
) -> Result<String, sqlx::Error> {
    // First, because its lock keeps sign-ins out until the sessions are gone.
    sqlx::query("UPDATE accounts SET password_hash=$2 WHERE owner_id=$1")
        .bind(owner)
        .bind(hashed)
        .execute(&mut **tx)
        .await?;
    for sql in [
        "DELETE FROM api_sessions WHERE owner_id=$1",
        "DELETE FROM email_links WHERE owner_id=$1 AND purpose='reset'",
    ] {
        sqlx::query(sql).bind(owner).execute(&mut **tx).await?;
    }
    sessions::issue_on(tx, owner).await
}

/// Choose a new password with a link from an email. Opening the link proves the
/// address, so it also takes the account back from anyone who registered it falsely.
pub async fn reset_password(
    pool: &PgPool,
    token: &str,
    new: &str,
) -> Result<(Uuid, String), Error> {
    check_password(new)?;
    // Refuse a bad link before spending work on the password.
    let known: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM email_links WHERE token_digest=$1 AND expires_at>clock_timestamp())",
    )
    .bind(Sha256::digest(token.as_bytes()).to_vec())
    .fetch_one(pool)
    .await?;
    if !known {
        return Err(Error::LinkExpired);
    }
    let hashed = hash_password(new).await?;
    let mut tx = pool.begin().await?;
    let owner = crate::mail::redeem(&mut tx, token, "reset").await?;
    let session = set_password(&mut tx, owner, hashed).await?;
    sqlx::query("UPDATE accounts SET email_verified_at=coalesce(email_verified_at,clock_timestamp()) WHERE owner_id=$1")
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok((owner, session))
}

pub async fn confirm_email(pool: &PgPool, token: &str) -> Result<(), Error> {
    let mut tx = pool.begin().await?;
    let owner = crate::mail::redeem(&mut tx, token, "confirm").await?;
    sqlx::query("UPDATE accounts SET email_verified_at=clock_timestamp() WHERE owner_id=$1")
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

async fn profile(pool: &PgPool, owner: Uuid) -> Result<Profile, Error> {
    let found = sqlx::query_as(
        "SELECT owner_id AS account_id,display_name AS name,email,email_verified_at IS NOT NULL AS email_confirmed,is_admin FROM accounts WHERE owner_id=$1",
    )
    .bind(owner)
    .fetch_optional(pool)
    .await?;
    // Operator-issued and demo sessions have no account row.
    Ok(found.unwrap_or(Profile {
        account_id: owner,
        name: "Guest".into(),
        email: None,
        email_confirmed: false,
        is_admin: false,
    }))
}

/// Emails may not be verified, so an address alone does not prove who registered it.
/// The person must also give the account ID shown only while they are signed in.
pub async fn grant_admin(pool: &PgPool, email: &str, account: Uuid) -> Result<(), Error> {
    let changed = sqlx::query("UPDATE accounts SET is_admin=true WHERE email=$1 AND owner_id=$2")
        .bind(normal_email(email)?)
        .bind(account)
        .execute(pool)
        .await?;
    if changed.rows_affected() == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

async fn sign_out_everywhere(pool: &PgPool, update: &str, email: &str) -> Result<(), Error> {
    let mut tx = pool.begin().await?;
    let owner: Uuid = sqlx::query_scalar(update)
        .bind(normal_email(email)?)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::NotFound)?;
    sqlx::query("DELETE FROM api_sessions WHERE owner_id=$1")
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// Removes the role and signs the account out everywhere.
pub async fn revoke_admin(pool: &PgPool, email: &str) -> Result<(), Error> {
    let update = "UPDATE accounts SET is_admin=false WHERE email=$1 RETURNING owner_id";
    sign_out_everywhere(pool, update, email).await
}

/// For an address registered by someone who does not own it. That account keeps its
/// trips under a placeholder, and the address can be registered again.
pub async fn release_email(pool: &PgPool, email: &str) -> Result<(), Error> {
    let update = "UPDATE accounts SET is_admin=false,
             email='released-'||owner_id||'@invalid.example',email_verified_at=NULL
         WHERE email=$1 RETURNING owner_id";
    sign_out_everywhere(pool, update, email).await
}

/// Create an account without revealing whether the address is already registered.
/// Used where email confirmation is required: the person proves the address by
/// email before the account can do anything, so sign-up gives one answer whatever
/// the address. A new address gets a link to confirm it; one already in use gets a
/// link to choose a password, which signs in and takes the account back from a
/// false sign-up. Either way the caller learns nothing and is not signed in.
pub(crate) async fn register_pending(
    pool: &PgPool,
    name: &str,
    email: &str,
    password: &str,
) -> Result<(), Error> {
    let (name, email) = (clean_name(name)?, normal_email(email)?);
    check_password(password)?;
    let secret = password.to_owned();
    // Hash even when the address is taken, so the wait does not reveal it.
    let hashed = off_thread(move || hash(&secret)).await?;
    let owner = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    let inserted = sqlx::query(
        "INSERT INTO accounts(owner_id,email,display_name,password_hash) VALUES($1,$2,$3,$4)
         ON CONFLICT (email) DO NOTHING",
    )
    .bind(owner)
    .bind(&email)
    .bind(name)
    .bind(hashed)
    .execute(&mut *tx)
    .await?;
    let purpose = if inserted.rows_affected() == 1 {
        "confirm"
    } else {
        "reset"
    };
    crate::mail::queue_link(&mut tx, &email, purpose).await?;
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn register_route(
    State(service): State<Reservations>,
    Json(input): Json<Registration>,
) -> Result<Response, ApiError> {
    let pool = service.pool();
    // With email confirmation, sign-up proves the address by email and reveals no
    // accounts. Without it there is no such channel, so the account is usable at
    // once and a taken address is reported so the person signs in instead.
    if service.confirmed_email {
        register_pending(pool, &input.name, &input.email, &input.password).await?;
        return Ok(StatusCode::ACCEPTED.into_response());
    }
    let (owner, token) = register(pool, &input.name, &input.email, &input.password).await?;
    let profile = profile(pool, owner).await?;
    Ok(Json(SignedIn { token, profile }).into_response())
}

pub(crate) async fn login_route(
    State(service): State<Reservations>,
    client: Option<Extension<ClientNetwork>>,
    Json(input): Json<Login>,
) -> Result<Json<SignedIn>, ApiError> {
    let pool = service.pool();
    let network = client.map_or(Ipv4Addr::UNSPECIFIED.into(), |Extension(client)| client.0);
    let (owner, token) = login(pool, &input.email, &input.password, network).await?;
    let profile = profile(pool, owner).await?;
    Ok(Json(SignedIn { token, profile }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewPassword {
    current: String,
    new: String,
}

pub(crate) async fn password_route(
    State(service): State<Reservations>,
    Extension(owner): Extension<Uuid>,
    client: Option<Extension<ClientNetwork>>,
    Json(input): Json<NewPassword>,
) -> Result<Json<SignedIn>, ApiError> {
    let pool = service.pool();
    let network = client.map_or(Ipv4Addr::UNSPECIFIED.into(), |Extension(client)| client.0);
    let token = change_password(pool, owner, &input.current, &input.new, network).await?;
    let profile = profile(pool, owner).await?;
    Ok(Json(SignedIn { token, profile }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Forgotten {
    email: String,
}

/// Always gives the same answer, so it reveals no accounts.
pub(crate) async fn forgot_route(
    State(service): State<Reservations>,
    Json(input): Json<Forgotten>,
) -> Result<StatusCode, ApiError> {
    let email = normal_email(&input.email)?;
    crate::mail::request_link(service.pool(), &email, "reset")
        .await
        .map_err(Error::from)?;
    Ok(StatusCode::ACCEPTED)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reset {
    token: String,
    new: String,
}

pub(crate) async fn reset_route(
    State(service): State<Reservations>,
    Json(input): Json<Reset>,
) -> Result<Json<SignedIn>, ApiError> {
    let (owner, token) = reset_password(service.pool(), &input.token, &input.new).await?;
    let profile = profile(service.pool(), owner).await?;
    Ok(Json(SignedIn { token, profile }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Confirmation {
    token: String,
}

pub(crate) async fn confirm_route(
    State(service): State<Reservations>,
    Json(input): Json<Confirmation>,
) -> Result<StatusCode, ApiError> {
    confirm_email(service.pool(), &input.token).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn resend_route(
    State(service): State<Reservations>,
    Extension(owner): Extension<Uuid>,
) -> Result<StatusCode, ApiError> {
    if let Some(email) = profile(service.pool(), owner).await?.email {
        crate::mail::request_link(service.pool(), &email, "confirm")
            .await
            .map_err(Error::from)?;
    }
    Ok(StatusCode::ACCEPTED)
}

pub(crate) async fn me(
    State(service): State<Reservations>,
    Extension(owner): Extension<Uuid>,
) -> Result<Json<Profile>, ApiError> {
    Ok(Json(profile(service.pool(), owner).await?))
}

/// Runs after authentication and reads the role each time, so removal is immediate.
pub(crate) async fn require_admin(
    State(pool): State<PgPool>,
    Extension(owner): Extension<Uuid>,
    request: Request,
    next: Next,
) -> Response {
    match profile(&pool, owner).await {
        Ok(profile) if profile.is_admin => next.run(request).await,
        Ok(_) => ApiError::from(Error::AdminOnly).into_response(),
        Err(error) => ApiError::from(error).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emails_and_names_are_normalized_or_rejected() {
        assert_eq!(
            normal_email(" Asha@Example.COM ").unwrap(),
            "asha@example.com"
        );
        for bad in ["", "a", "a@b", "@b.co", "a@@b.co", "a b@c.co", "a@b..co"] {
            assert!(normal_email(bad).is_err(), "{bad}");
        }
        assert_eq!(clean_name("  Asha   Rao ").unwrap(), "Asha Rao");
        assert!(clean_name("A").is_err());
        assert!(clean_name("A\u{7}bc").is_err());
    }

    #[test]
    fn hashes_are_salted_and_verify_only_the_same_password() {
        let (a, b) = (hash("correct horse"), hash("correct horse"));
        assert_ne!(a, b);
        assert!(matches("correct horse", &a));
        assert!(!matches("wrong horse", &a));
        assert!(!matches("correct horse", "not a hash"));
    }
}
