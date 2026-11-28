use crate::reservation::{Booking, Error, HoldRequest, Reservations};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::json;
use uuid::Uuid;

use crate::{payments::Payment, sessions};
use axum::{
    Extension,
    body::Bytes,
    extract::Request,
    middleware::{self, Next},
};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::{sync::Arc, time::Instant};
use tokio::sync::Semaphore;

pub fn router(service: Reservations, webhook_key: Option<Vec<u8>>) -> Router {
    let protected = Router::new()
        .route("/v1/holds", post(hold))
        .route("/v1/bookings/{id}", get(booking))
        .route("/v1/bookings/{id}/cancel", post(cancel))
        .route("/v1/bookings/{id}/checkout", post(checkout))
        .route_layer(middleware::from_fn_with_state(
            service.clone(),
            authenticate,
        ));
    let mut writes = protected;
    if let Some(key) = webhook_key {
        writes = writes.route(
            "/v1/mock/webhooks",
            post(callback).layer(Extension(Arc::new(key))),
        );
    }
    let writes = writes.layer(middleware::from_fn_with_state(
        Arc::new(Semaphore::new(32)),
        limit,
    ));
    Router::new()
        .merge(writes)
        .route("/health/live", get(|| async { "ok" }))
        .route("/health/ready", get(ready))
        .with_state(service)
}

async fn limit(State(slots): State<Arc<Semaphore>>, request: Request, next: Next) -> Response {
    let Ok(_permit) = slots.try_acquire_owned() else {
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

async fn authenticate(
    State(service): State<Reservations>,
    mut request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let token = request
        .headers()
        .get("authorization")
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .unwrap_or("");
    let Some(owner) = sessions::authenticate(service.pool(), token)
        .await
        .map_err(Error::from)?
    else {
        return Ok(StatusCode::UNAUTHORIZED.into_response());
    };
    request.extensions_mut().insert(owner);
    Ok(next.run(request).await)
}

async fn checkout(
    State(service): State<Reservations>,
    Extension(owner): Extension<Uuid>,
    Path(id): Path<Uuid>,
) -> Result<Json<Payment>, ApiError> {
    Ok(Json(service.checkout(owner, id).await?))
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

async fn ready(State(service): State<Reservations>) -> Result<&'static str, ApiError> {
    sqlx::query("SELECT 1")
        .execute(service.pool())
        .await
        .map_err(Error::from)?;
    Ok("ready")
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
    Ok(Json(service.hold(user, key, request).await?))
}

async fn booking(
    State(service): State<Reservations>,
    Extension(user): Extension<Uuid>,
    Path(id): Path<Uuid>,
) -> Result<Json<Booking>, ApiError> {
    Ok(Json(service.get(user, id).await?))
}

async fn cancel(
    State(service): State<Reservations>,
    Extension(user): Extension<Uuid>,
    Path(id): Path<Uuid>,
) -> Result<Json<Booking>, ApiError> {
    Ok(Json(service.cancel(user, id).await?))
}

struct ApiError(Error);
impl From<Error> for ApiError {
    fn from(error: Error) -> Self {
        Self(error)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code, message) = match self.0 {
            Error::Invalid(message) => (StatusCode::BAD_REQUEST, "invalid_request", message),
            Error::NotFound => (StatusCode::NOT_FOUND, "not_found", "resource not found"),
            Error::Unavailable => (
                StatusCode::CONFLICT,
                "inventory_unavailable",
                "no allocation available; contention may be temporary",
            ),
            Error::KeyConflict => (
                StatusCode::CONFLICT,
                "idempotency_conflict",
                "key already used with a different request",
            ),
            Error::TransitionConflict => (
                StatusCode::CONFLICT,
                "state_conflict",
                "booking can no longer transition",
            ),
            Error::Database(error) => {
                tracing::error!(error = %error, "database operation failed");
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "database_unavailable",
                    "retry later using the same idempotency key",
                )
            }
        };
        (status, Json(json!({"code": code, "message": message}))).into_response()
    }
}
