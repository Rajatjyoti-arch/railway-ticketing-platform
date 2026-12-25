use crate::reservation::{Booking, Error, HoldRequest, Reservations};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use serde_json::json;
use uuid::Uuid;

use crate::{payments::Checkout, sessions, stripe::Changed};
use axum::{
    Extension,
    body::Bytes,
    extract::Request,
    middleware::{self, Next},
};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;

pub fn router(
    service: Reservations,
    webhook_key: Option<Vec<u8>>,
    streams: crate::queue_stream::QueueStreams,
    queue_pool: sqlx::PgPool,
    trusted_proxy: Option<crate::traffic::TrustedProxy>,
) -> Router {
    let auth = middleware::from_fn_with_state(service.pool().clone(), authenticate);
    let queue = Router::new()
        .route("/v1/runs/{id}/queue/challenge", get(challenge))
        .route("/v1/runs/{id}/queue", post(join_queue).get(queue_status))
        .route("/v1/runs/{id}/queue/events", get(queue_events))
        .layer(Extension(streams))
        .layer(Extension(queue_pool.clone()))
        .route_layer(middleware::from_fn_with_state(queue_pool, authenticate))
        .layer(middleware::from_fn_with_state(
            Arc::new(Semaphore::new(8)),
            limit,
        ))
        .layer(middleware::from_fn(receive_body))
        .layer(middleware::from_fn_with_state(
            Arc::new(crate::traffic::PeerLimits::new(trusted_proxy).concurrent(4)),
            crate::traffic::limit_peer,
        ));
    let protected = Router::new()
        .route("/v1/me/trips", get(crate::trips::recent))
        .route("/v1/me", get(crate::accounts::me))
        .route("/v1/session", delete(sign_out))
        .route("/v1/me/password", put(crate::accounts::password_route))
        .route("/v1/me/confirm-email", post(crate::accounts::resend_route))
        .route("/v1/holds", post(hold))
        .route("/v1/waitlist", post(join_waitlist))
        .route("/v1/waitlist/{id}", get(waitlist))
        .route("/v1/waitlist/{id}/cancel", post(withdraw))
        .route("/v1/bookings/{id}", get(booking))
        .route("/v1/bookings/{id}/cancel", post(cancel))
        .route("/v1/bookings/{id}/checkout", post(checkout))
        .route("/v1/bookings/{id}/travellers", put(crate::passengers::put))
        .merge(
            crate::admin::routes().route_layer(middleware::from_fn_with_state(
                service.pool().clone(),
                crate::accounts::require_admin,
            )),
        )
        .route_layer(auth);
    // Password guessing gets a much smaller allowance than ordinary requests.
    let sign_in = Router::new()
        .route("/v1/auth/register", post(crate::accounts::register_route))
        .route("/v1/auth/login", post(crate::accounts::login_route))
        .route(
            "/v1/auth/forgot-password",
            post(crate::accounts::forgot_route),
        )
        .route("/v1/auth/new-password", post(crate::accounts::reset_route))
        .route(
            "/v1/auth/confirm-email",
            post(crate::accounts::confirm_route),
        )
        .layer(middleware::from_fn(receive_body))
        .layer(middleware::from_fn_with_state(
            Arc::new(
                crate::traffic::PeerLimits::new(trusted_proxy)
                    .budget(30, 60)
                    .concurrent(4),
            ),
            crate::traffic::limit_peer,
        ));
    let mut writes = protected;
    if let Some(key) = webhook_key {
        writes = writes.route(
            "/v1/mock/webhooks",
            post(callback).layer(Extension(Arc::new(key))),
        );
    }
    if service.stripe.is_some() {
        writes = writes.route("/v1/stripe/webhooks", post(stripe_event));
    }
    let writes = writes
        .layer(middleware::from_fn_with_state(
            Arc::new(Semaphore::new(32)),
            limit,
        ))
        .layer(middleware::from_fn(receive_body))
        // One client must not occupy the shared slots, signed in or not.
        .layer(middleware::from_fn_with_state(
            Arc::new(crate::traffic::PeerLimits::new(trusted_proxy).concurrent(8)),
            crate::traffic::limit_peer,
        ));
    Router::new()
        .merge(writes)
        .merge(sign_in)
        .merge(queue)
        .route("/health/live", get(|| async { "ok" }))
        .merge(Router::new().route("/health/ready", get(ready)).layer(
            middleware::from_fn_with_state(
                Arc::new(crate::traffic::PeerLimits::new(None).concurrent(2)),
                crate::traffic::limit_peer,
            ),
        ))
        .with_state(service)
}

// The largest valid request is a train with 100 stops, at about 20 KB.
const LARGEST_BODY: usize = 64 * 1024;

/// Receive the whole body before the request takes a shared slot, so a client that
/// sends slowly delays only itself.
async fn receive_body(request: Request, next: Next) -> Response {
    let (parts, body) = request.into_parts();
    let received = axum::body::to_bytes(body, LARGEST_BODY);
    match tokio::time::timeout(Duration::from_secs(10), received).await {
        Ok(Ok(bytes)) => next.run(Request::from_parts(parts, bytes.into())).await,
        Ok(Err(_)) => StatusCode::BAD_REQUEST.into_response(),
        Err(_) => StatusCode::REQUEST_TIMEOUT.into_response(),
    }
}

async fn limit(State(slots): State<Arc<Semaphore>>, request: Request, next: Next) -> Response {
    // Wait briefly, in order, so someone paying is not refused by a moment's rush.
    let Some(_permit) = crate::search::turn(&slots).await else {
        tracing::warn!("request concurrency limit reached");
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    let start = Instant::now();
    let response = next.run(request).await;
    tracing::info!(
        status = response.status().as_u16(),
        elapsed_us = start.elapsed().as_micros() as u64,
        "request served"
    );
    response
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get("authorization")?.to_str().ok()?;
    value.strip_prefix("Bearer ")
}

async fn authenticate(
    State(pool): State<sqlx::PgPool>,
    mut request: Request,
    next: Next,
) -> Response {
    let token = bearer(request.headers()).unwrap_or_default();
    let mut response = match sessions::authenticate(&pool, token).await {
        Ok(Some((owner, expires_at))) => {
            request.extensions_mut().insert(owner);
            request.extensions_mut().insert(expires_at);
            next.run(request).await
        }
        Ok(None) => StatusCode::UNAUTHORIZED.into_response(),
        Err(error) => ApiError(Error::from(error)).into_response(),
    };
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}

async fn sign_out(
    State(service): State<Reservations>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    let token = bearer(&headers).ok_or(Error::Invalid("missing bearer token"))?;
    sessions::revoke(service.pool(), token)
        .await
        .map_err(Error::from)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn checkout(
    State(service): State<Reservations>,
    Extension(owner): Extension<Uuid>,
    Path(id): Path<Uuid>,
) -> Result<Json<Checkout>, ApiError> {
    Ok(Json(service.open_payment(owner, id).await?))
}

#[derive(serde::Deserialize)]
struct Notification {
    event_id: Uuid,
    attempt_id: Uuid,
}

async fn callback(
    State(service): State<Reservations>,
    Extension(key): Extension<Arc<Vec<u8>>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    let mut mac = Hmac::<Sha256>::new_from_slice(&key).expect("HMAC accepts all key lengths");
    mac.update(&body);
    let signature = headers
        .get("x-mock-signature")
        .and_then(|v| hex::decode(v.as_bytes()).ok());
    if !signature.is_some_and(|sig| mac.verify_slice(&sig).is_ok()) {
        return Ok(StatusCode::UNAUTHORIZED);
    }
    let notice: Notification =
        serde_json::from_slice(&body).map_err(|_| Error::Invalid("invalid notification"))?;
    service
        .enqueue_callback(notice.event_id, notice.attempt_id)
        .await?;
    Ok(StatusCode::ACCEPTED)
}

async fn stripe_event(
    State(service): State<Reservations>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    let stripe = service.stripe.as_ref().ok_or(Error::NotFound)?;
    let signature = headers
        .get("stripe-signature")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let now = chrono::Utc::now().timestamp();
    let Ok(changed) = stripe.changed_payment(signature, &body, now) else {
        return Ok(StatusCode::BAD_REQUEST);
    };
    match changed {
        Some(Changed::Payment(reference)) => service.wake_payment(&reference).await?,
        Some(Changed::RefundFailed(reference)) => service.reopen_refund(&reference).await?,
        None => {}
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn ready(State(service): State<Reservations>) -> Response {
    // Check the writer and the session in one round trip, including pool wait
    // in the budget so a saturated pool cannot outlive the Kubernetes probe.
    let writable = sqlx::query_scalar::<_, bool>(
        "SELECT NOT pg_is_in_recovery() AND NOT current_setting('transaction_read_only')::boolean",
    )
    .fetch_one(service.pool());
    let response = match tokio::time::timeout(Duration::from_millis(500), writable).await {
        Ok(Ok(true)) => "ready".into_response(),
        _ => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"code": "database_unavailable", "message": "not ready"})),
        )
            .into_response(),
    };
    ([(axum::http::header::CACHE_CONTROL, "no-store")], response).into_response()
}

async fn hold(
    State(service): State<Reservations>,
    Extension(user): Extension<Uuid>,
    headers: HeaderMap,
    Json(request): Json<HoldRequest>,
) -> Result<Json<Booking>, ApiError> {
    let key = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .ok_or(ApiError(Error::Invalid(
            "idempotency-key header is required",
        )))?;
    let grant = headers
        .get("x-admission-grant")
        .and_then(|v| v.to_str().ok());
    Ok(Json(
        service.hold_with_grant(user, key, request, grant).await?,
    ))
}

async fn booking(
    State(service): State<Reservations>,
    Extension(user): Extension<Uuid>,
    Path(id): Path<Uuid>,
) -> Result<Json<Booking>, ApiError> {
    Ok(Json(service.get(user, id).await?))
}

#[derive(serde::Deserialize)]
struct Quote {
    /// The refund shown to the passenger.
    refund_minor: Option<i64>,
}

async fn cancel(
    State(service): State<Reservations>,
    Extension(user): Extension<Uuid>,
    Path(id): Path<Uuid>,
    Query(quote): Query<Quote>,
) -> Result<Json<Booking>, ApiError> {
    Ok(Json(
        service.cancel_for(user, id, quote.refund_minor).await?,
    ))
}

pub(crate) struct ApiError(Error);
impl From<Error> for ApiError {
    fn from(error: Error) -> Self {
        Self(error)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code, message) = match self.0 {
            Error::Invalid(message) => (StatusCode::BAD_REQUEST, "invalid_request", message),
            Error::ProofRequired => (
                StatusCode::PRECONDITION_REQUIRED,
                "queue_proof_required",
                "fetch the account-scoped queue challenge",
            ),
            Error::BookingClosed => (
                StatusCode::CONFLICT,
                "booking_closed",
                "Booking has closed at the boarding stop",
            ),
            Error::CancellationClosed => (
                StatusCode::CONFLICT,
                "cancellation_closed",
                "Cancellation has closed at the boarding stop",
            ),
            Error::AccountLimit => (
                StatusCode::CONFLICT,
                "account_limit",
                "Finish or release your earlier requests first",
            ),
            Error::TravellersRequired => (
                StatusCode::CONFLICT,
                "travellers_required",
                "Enter a name and age for every passenger before paying",
            ),
            Error::TrainExists => (
                StatusCode::CONFLICT,
                "train_exists",
                "This train number is already published for that date",
            ),
            Error::FareUnavailable => (
                StatusCode::CONFLICT,
                "fare_unavailable",
                "This journey has no fare yet, so it cannot be booked",
            ),
            Error::RefundChanged => (
                StatusCode::CONFLICT,
                "refund_changed",
                "The refund is now lower than the amount shown. Check the new amount before you cancel",
            ),
            Error::WaitlistClosed => (
                StatusCode::CONFLICT,
                "waitlist_closed",
                "The passenger list for this train is final, so its waiting list has closed",
            ),
            Error::EmailUnconfirmed => (
                StatusCode::FORBIDDEN,
                "email_unconfirmed",
                "Confirm your email address first. We sent you a link",
            ),
            Error::LinkExpired => (
                StatusCode::GONE,
                "link_expired",
                "This link has expired or was already used. Ask for a new one",
            ),
            Error::EmailTaken => (
                StatusCode::CONFLICT,
                "email_taken",
                "An account already uses this email. Sign in instead",
            ),
            Error::LoginFailed => (
                StatusCode::UNAUTHORIZED,
                "login_failed",
                "Email or password is incorrect. After repeated attempts, wait a minute",
            ),
            Error::SignInBusy => (
                StatusCode::SERVICE_UNAVAILABLE,
                "sign_in_busy",
                "Sign-in is busy. Try again in a moment",
            ),
            Error::AdminOnly => (
                StatusCode::FORBIDDEN,
                "admin_only",
                "This account is not an administrator",
            ),
            Error::QuotaClosed => (
                StatusCode::CONFLICT,
                "quota_closed",
                "Quota is closed or unavailable for this journey",
            ),
            Error::QuotaIneligible => (
                StatusCode::FORBIDDEN,
                "quota_ineligible",
                "Account is not eligible for this quota",
            ),
            Error::QuotaWaitlistFull => (
                StatusCode::CONFLICT,
                "quota_waitlist_full",
                "The waiting list for this class is full",
            ),
            Error::QueueFull => (
                StatusCode::TOO_MANY_REQUESTS,
                "queue_full",
                "The waiting room for this train is full",
            ),
            Error::AdmissionRequired => (
                StatusCode::FORBIDDEN,
                "admission_required",
                "Your waiting room turn has ended, or this account already booked on this train",
            ),
            Error::NotFound => (StatusCode::NOT_FOUND, "not_found", "resource not found"),
            Error::Unavailable => (
                StatusCode::CONFLICT,
                "inventory_unavailable",
                "Not enough seats are left, or other passengers are waiting for them",
            ),
            Error::AllocationBusy => (
                StatusCode::CONFLICT,
                "inventory_busy",
                "retry the original hold using the same idempotency key and admission grant",
            ),
            Error::KeyConflict => (
                StatusCode::CONFLICT,
                "idempotency_conflict",
                "key already used with a different request",
            ),
            Error::TransitionConflict => (
                StatusCode::CONFLICT,
                "state_conflict",
                "This booking can no longer be changed",
            ),
            Error::PaymentProvider(error) => {
                tracing::error!(?error, "payment provider unavailable");
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "payment_unavailable",
                    "Retry the original checkout",
                )
            }
            Error::Database(error) => {
                tracing::error!(error = %error, "database operation failed");
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "database_unavailable",
                    "retry later using the same idempotency key",
                )
            }
        };
        let mut response =
            (status, Json(json!({"code": code, "message": message}))).into_response();
        if code == "inventory_busy" {
            response.headers_mut().insert(
                axum::http::header::RETRY_AFTER,
                axum::http::HeaderValue::from_static("1"),
            );
        }
        response
    }
}

async fn challenge(
    Extension(pool): Extension<sqlx::PgPool>,
    Extension(owner): Extension<Uuid>,
    Path(run): Path<Uuid>,
) -> Result<Json<crate::admission::Challenge>, ApiError> {
    Ok(Json(crate::admission::challenge(&pool, run, owner).await?))
}
async fn join_queue(
    Extension(pool): Extension<sqlx::PgPool>,
    Extension(owner): Extension<Uuid>,
    Path(run): Path<Uuid>,
    headers: HeaderMap,
    axum::extract::Query(scope): axum::extract::Query<crate::admission::Scope>,
) -> Result<Json<crate::admission::Status>, ApiError> {
    let proof = headers.get("x-queue-proof").and_then(|h| h.to_str().ok());
    Ok(Json(
        crate::admission::join_in_scope(&pool, run, owner, proof, scope).await?,
    ))
}
async fn queue_status(
    Extension(pool): Extension<sqlx::PgPool>,
    Extension(owner): Extension<Uuid>,
    Path(run): Path<Uuid>,
) -> Result<Json<crate::admission::Status>, ApiError> {
    Ok(Json(crate::admission::status(&pool, run, owner).await?))
}
async fn queue_events(
    Extension(pool): Extension<sqlx::PgPool>,
    Extension(owner): Extension<Uuid>,
    Extension(expires_at): Extension<chrono::DateTime<chrono::Utc>>,
    Extension(streams): Extension<crate::queue_stream::QueueStreams>,
    Path(run): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    use axum::response::sse::{Event, KeepAlive, Sse};
    use std::{convert::Infallible, time::Duration};
    let Some(mut updates) = streams.subscribe(run, owner) else {
        return Ok((StatusCode::TOO_MANY_REQUESTS, [("retry-after", "1")]).into_response());
    };
    let token = bearer(&headers).unwrap_or_default().to_owned();
    let mut shutdown = streams.shutdown();
    let mut current = crate::admission::status(&pool, run, owner).await?;
    let session_remaining = (expires_at - chrono::Utc::now())
        .to_std()
        .unwrap_or_default();
    let deadline = tokio::time::Instant::now() + streams.max_age().min(session_remaining);
    let stream = async_stream::stream! {
        let mut previous = None;
        let timeout = tokio::time::sleep_until(deadline);
        tokio::pin!(timeout);
        loop {
            if *shutdown.borrow() || tokio::time::Instant::now() >= deadline {
                break;
            }
            let done = current.state != "WAITING";
            if previous.as_ref() != Some(&current) {
                let event = Event::default().event("queue")
                    .json_data(&current).expect("serializable queue state");
                yield Ok::<_, Infallible>(event);
                previous = Some(current);
            }
            if done {
                break;
            }
            let refresh = async {
                updates.changed().await.ok()?;
                // Bound concurrent lookups when a listener reconnects and wakes
                // every client. Leave pool capacity for joins and initial snapshots.
                let _slot = streams.refresh_slot().await;
                if !matches!(sessions::authenticate(&pool, &token).await, Ok(Some((id, _))) if id == owner) {
                    return None;
                }
                crate::admission::status(&pool, run, owner).await.ok()
            };
            tokio::select! {
                biased;
                _ = shutdown.changed() => break,
                _ = &mut timeout => break,
                next = refresh => {
                    let Some(next) = next else { break; };
                    current = next;
                }
            }
        }
    };
    Ok(Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(8)))
        .into_response())
}

async fn join_waitlist(
    State(service): State<Reservations>,
    Extension(owner): Extension<Uuid>,
    axum::extract::Query(options): axum::extract::Query<WaitOptions>,
    headers: HeaderMap,
    Json(request): Json<HoldRequest>,
) -> Result<Json<crate::waitlist::Entry>, ApiError> {
    let key = headers
        .get("idempotency-key")
        .and_then(|h| h.to_str().ok())
        .ok_or(Error::Invalid("idempotency-key header is required"))?;
    let grant = headers
        .get("x-admission-grant")
        .and_then(|h| h.to_str().ok());
    Ok(Json(
        service
            .join_waitlist(owner, key, request, grant, options.accept_rac)
            .await?,
    ))
}
async fn waitlist(
    State(service): State<Reservations>,
    Extension(owner): Extension<Uuid>,
    Path(id): Path<Uuid>,
) -> Result<Json<crate::waitlist::Entry>, ApiError> {
    Ok(Json(service.waitlist_status(owner, id).await?))
}
async fn withdraw(
    State(service): State<Reservations>,
    Extension(owner): Extension<Uuid>,
    Path(id): Path<Uuid>,
) -> Result<Json<crate::waitlist::Entry>, ApiError> {
    Ok(Json(service.withdraw(owner, id).await?))
}

#[derive(serde::Deserialize)]
struct WaitOptions {
    #[serde(default)]
    accept_rac: bool,
}

#[cfg(test)]
mod slot_tests {
    use super::*;
    use axum::body::Body;
    use tower::ServiceExt;

    async fn answers(work: Duration, visitors: usize) -> Vec<StatusCode> {
        let app = Router::new()
            .route("/", get(move || tokio::time::sleep(work)))
            .layer(middleware::from_fn_with_state(
                Arc::new(Semaphore::new(1)),
                limit,
            ));
        let send = (0..visitors).map(|_| {
            let request = Request::get("/").body(Body::empty()).unwrap();
            app.clone().oneshot(request)
        });
        let answers = futures_util::future::join_all(send).await;
        answers.into_iter().map(|a| a.unwrap().status()).collect()
    }

    #[tokio::test]
    async fn a_short_rush_waits_for_a_slot_and_a_long_one_is_refused() {
        let short = answers(Duration::from_millis(50), 6).await;
        assert!(short.iter().all(|status| *status == StatusCode::OK));
        let long = answers(Duration::from_secs(1), 3).await;
        let refused = |s: &&StatusCode| **s == StatusCode::TOO_MANY_REQUESTS;
        assert_eq!(long.iter().filter(refused).count(), 2);
    }
}
