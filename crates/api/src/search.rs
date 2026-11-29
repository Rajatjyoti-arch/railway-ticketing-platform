use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool};
use std::sync::Arc;
use tokio::sync::Semaphore;
use uuid::Uuid;

#[derive(Deserialize)]
struct Search {
    from: String,
    to: String,
    origin_date: chrono::NaiveDate,
    after: Option<Uuid>,
}

#[derive(Serialize, FromRow)]
struct Journey {
    run_id: Uuid,
    service_code: String,
    origin_date: chrono::NaiveDate,
    from_stop: i32,
    to_stop: i32,
}

pub fn router(pool: PgPool) -> Router {
    Router::new()
        .route("/v1/search", get(search))
        .with_state((pool, Arc::new(Semaphore::new(4))))
}

async fn search(
    State((pool, permits)): State<(PgPool, Arc<Semaphore>)>,
    Query(q): Query<Search>,
) -> Response {
    let valid = |s: &str| {
        (2..=8).contains(&s.len())
            && s.bytes()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
    };
    if !valid(&q.from) || !valid(&q.to) || q.from == q.to {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Ok(_permit) = permits.try_acquire() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    let rows:Result<Vec<Journey>,_>=sqlx::query_as("SELECT DISTINCT ON (r.id) r.id AS run_id,r.service_code,r.origin_date,
      a.stop_index AS from_stop,b.stop_index AS to_stop FROM train_runs r JOIN run_stops a ON a.run_id=r.id
      JOIN run_stops b ON b.run_id=r.id AND b.stop_index>a.stop_index
      WHERE a.station_code=$1 AND b.station_code=$2 AND r.origin_date=$3 AND ($4::uuid IS NULL OR r.id>$4)
      ORDER BY r.id,a.stop_index,b.stop_index LIMIT 51")
      .bind(q.from).bind(q.to).bind(q.origin_date).bind(q.after).fetch_all(&pool).await;
    match rows {
        Ok(mut rows) => {
            let more = rows.len() > 50;
            rows.truncate(50);
            let after = if more {
                rows.last().map(|r| r.run_id)
            } else {
                None
            };
            Json(serde_json::json!({"journeys":rows,"next_after":after})).into_response()
        }
        Err(error) => {
            tracing::error!(%error,"station search failed");
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }
}
