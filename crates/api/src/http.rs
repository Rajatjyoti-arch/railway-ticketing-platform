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

pub fn router(service: Reservations) -> Router {
    Router::new()
        .route("/health/live", get(|| async { "ok" }))
        .route("/health/ready", get(ready))
        .route("/v1/holds", post(hold))
        .route("/v1/bookings/{id}", get(booking))
        .route("/v1/bookings/{id}/cancel", post(cancel))
        .with_state(service)
}

// Development identity only: NOT authentication. The binary binds to loopback.
fn owner(headers: &HeaderMap) -> Result<Uuid, ApiError> {
    headers
        .get("x-user-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| Uuid::parse_str(v).ok())
        .ok_or(ApiError(Error::Invalid(
            "x-user-id must be a UUID (development identity only)",
        )))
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
    headers: HeaderMap,
    Json(request): Json<HoldRequest>,
) -> Result<Json<Booking>, ApiError> {
    let user = owner(&headers)?;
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
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Booking>, ApiError> {
    Ok(Json(service.get(owner(&headers)?, id).await?))
}

async fn cancel(
    State(service): State<Reservations>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Booking>, ApiError> {
    Ok(Json(service.cancel(owner(&headers)?, id).await?))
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
