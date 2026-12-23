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
use tokio::sync::{Semaphore, SemaphorePermit};
use uuid::Uuid;

#[derive(Deserialize)]
struct Search {
    from: String,
    to: String,
    origin_date: chrono::NaiveDate,
    after: Option<Uuid>,
    /// List trains without reservations instead, whose tickets are sold at stations.
    #[serde(default)]
    unreserved: bool,
}

#[derive(Serialize, FromRow)]
struct Journey {
    run_id: Uuid,
    service_code: String,
    origin_date: chrono::NaiveDate,
    from_stop: i32,
    to_stop: i32,
    departure_at: Option<chrono::DateTime<chrono::Utc>>,
    destination_at: Option<chrono::DateTime<chrono::Utc>>,
    gated: bool,
    tatkal_opens: serde_json::Value,
    service_name: Option<String>,
    distance_km: Option<i32>,
    fares: serde_json::Value,
}

#[derive(Serialize, FromRow)]
struct Station {
    code: String,
    name: String,
    state: Option<String>,
    latitude: Option<f32>,
    longitude: Option<f32>,
    trains: i32,
}

pub fn router(pool: PgPool) -> Router {
    Router::new()
        .route("/v1/search", get(search))
        .route(
            "/v1/stations",
            // The national list is close to a megabyte before compression.
            get(stations).layer(tower_http::compression::CompressionLayer::new()),
        )
        .with_state((pool, Arc::new(Semaphore::new(4))))
}

/// Wait briefly for a turn. Turns are given in order, so one busy client cannot
/// keep the others out.
pub(crate) async fn turn(permits: &Semaphore) -> Option<SemaphorePermit<'_>> {
    let wait = std::time::Duration::from_millis(500);
    tokio::time::timeout(wait, permits.acquire())
        .await
        .ok()?
        .ok()
}

async fn stations(State((pool, permits)): State<(PgPool, Arc<Semaphore>)>) -> Response {
    let Some(_permit) = turn(&permits).await else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    let rows: Result<Vec<Station>, _> = sqlx::query_as(
        "SELECT code,name,state,latitude,longitude,trains FROM stations ORDER BY name,code LIMIT 10000",
    )
    .fetch_all(&pool)
    .await;
    match rows {
        Ok(rows) => Json(serde_json::json!({"stations": rows})).into_response(),
        Err(error) => {
            tracing::error!(%error, "station list failed");
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }
}

async fn search(
    State((pool, permits)): State<(PgPool, Arc<Semaphore>)>,
    Query(q): Query<Search>,
) -> Response {
    let valid = |s: &str| {
        (1..=8).contains(&s.len())
            && s.bytes()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
    };
    if !valid(&q.from) || !valid(&q.to) || q.from == q.to {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Some(_permit) = turn(&permits).await else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    let rows:Result<Vec<Journey>,_>=sqlx::query_as("SELECT * FROM (SELECT * FROM (SELECT DISTINCT ON (r.id) r.id AS run_id,r.service_code,r.origin_date,
      a.stop_index AS from_stop,b.stop_index AS to_stop,a.departure_at,b.departure_at AS destination_at,
      EXISTS(SELECT 1 FROM sales s WHERE s.run_id=r.id) AS gated,
      coalesce((SELECT jsonb_object_agg(p.travel_class,p.opens_at) FROM tatkal_pools p
         WHERE p.run_id=r.id AND p.released_at IS NULL AND p.from_stop<=a.stop_index
           AND p.to_stop>=b.stop_index),'{}') AS tatkal_opens,
      r.service_name,b.distance_km-a.distance_km AS distance_km,
      coalesce((SELECT jsonb_object_agg(c.travel_class,jsonb_build_object(
           'GENERAL',journey_fare(r.id,a.stop_index,b.stop_index,c.travel_class,'GENERAL'),
           'TATKAL',journey_fare(r.id,a.stop_index,b.stop_index,c.travel_class,'TATKAL')))
         FROM (SELECT DISTINCT travel_class FROM seats s WHERE s.run_id=r.id) c),'{}') AS fares
      FROM train_runs r JOIN run_stops a ON a.run_id=r.id
      JOIN run_stops b ON b.run_id=r.id AND b.stop_index>a.stop_index
      WHERE a.station_code=$1 AND b.station_code=$2 AND NOT $5 AND r.origin_date BETWEEN $3::date-5 AND $3
        AND coalesce((a.departure_at AT TIME ZONE 'Asia/Kolkata')::date,r.origin_date)=$3
      ORDER BY r.id,a.stop_index,b.stop_index) dated
    UNION ALL
    -- Trains nobody has booked yet exist only in the timetable.
    SELECT * FROM (SELECT DISTINCT ON (s.number) service_run(s.number,o.day),s.number,o.day,a.stop_index,b.stop_index,
      india_time(o.day,a.departs),india_time(o.day,b.arrives),false,
      coalesce((SELECT jsonb_object_agg(c,tatkal_opening(o.day,c)) FROM unnest(s.classes) c WHERE c<>'1A'),'{}'),
      s.name,b.distance_km-a.distance_km,
      coalesce((SELECT jsonb_object_agg(c,jsonb_build_object(
           'GENERAL',distance_fare(b.distance_km-a.distance_km,c,'GENERAL'),
           'TATKAL',distance_fare(b.distance_km-a.distance_km,c,'TATKAL'))) FROM unnest(s.classes) c),'{}')
      FROM service_stops a JOIN service_stops b ON b.number=a.number AND b.stop_index>a.stop_index
      JOIN services s ON s.number=a.number
      CROSS JOIN LATERAL (SELECT $3::date-a.departs/1440 AS day) o
      WHERE a.station_code=$1 AND b.station_code=$2 AND (cardinality(s.classes)=0)=$5
        AND (s.days >> (extract(isodow FROM o.day)::integer-1)) & 1 = 1
        AND $3 BETWEEN (statement_timestamp() AT TIME ZONE 'Asia/Kolkata')::date
                   AND (statement_timestamp() AT TIME ZONE 'Asia/Kolkata')::date+60
        AND NOT EXISTS(SELECT 1 FROM train_runs r WHERE r.service_code=s.number AND r.origin_date=o.day)
      ORDER BY s.number,a.stop_index,b.stop_index) planned
    ) found WHERE $4::uuid IS NULL OR run_id>$4 ORDER BY run_id LIMIT 51")
      .bind(q.from).bind(q.to).bind(q.origin_date).bind(q.after).bind(q.unreserved).fetch_all(&pool).await;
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

#[cfg(test)]
mod tests {
    use super::router;
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use sqlx::postgres::PgPoolOptions;
    use tower::ServiceExt;

    #[tokio::test]
    async fn invalid_search_inputs_are_rejected_without_querying_the_database() {
        let pool = PgPoolOptions::new()
            .connect_lazy("postgres://test:test@127.0.0.1:1/unused")
            .unwrap();
        let app = router(pool);

        for path in [
            "/v1/search?from=&to=ABC&origin_date=2030-01-01",
            "/v1/search?from=ABC&to=ABC&origin_date=2030-01-01",
            "/v1/search?from=ABC&to=XYZ",
            "/v1/search?from=ABC&to=XYZ&origin_date=2030-02-30",
        ] {
            let response = app
                .clone()
                .oneshot(Request::get(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{path}");
        }
    }
}
