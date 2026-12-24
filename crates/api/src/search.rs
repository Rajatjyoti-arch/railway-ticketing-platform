use axum::{
    Router,
    body::Bytes,
    extract::{Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use flate2::{Compression, write::GzEncoder};
use moka::future::Cache;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool};
use std::{io::Write, sync::Arc, time::Duration};
use tokio::sync::{Semaphore, SemaphorePermit};
use uuid::Uuid;

#[derive(Clone, Deserialize, Eq, Hash, PartialEq)]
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

#[derive(Clone)]
struct Catalog {
    pool: PgPool,
    permits: Arc<Semaphore>,
    /// The station list, ready to send. It changes only when trains are published.
    stations: Cache<(), StationList>,
    /// Popular searches repeat many times a second. Seats are never part of an answer,
    /// and a booking uses its own price, so a few seconds of age do no harm.
    searches: Cache<Search, Bytes>,
}

#[derive(Clone)]
struct StationList {
    plain: Bytes,
    gzip: Bytes,
    tag: HeaderValue,
}

const SEARCH_AGE: Duration = Duration::from_secs(5);
const STATIONS_AGE: Duration = Duration::from_secs(60);

pub fn router(pool: PgPool) -> Router {
    Router::new()
        .route("/v1/search", get(search))
        .route("/v1/stations", get(stations))
        .with_state(Catalog {
            pool,
            permits: Arc::new(Semaphore::new(4)),
            stations: Cache::builder().time_to_live(STATIONS_AGE).build(),
            // An answer is at most about 30 KB, so this stays below 32 MB.
            searches: Cache::builder()
                .weigher(|_, answer: &Bytes| answer.len() as u32)
                .max_capacity(32 << 20)
                .time_to_live(SEARCH_AGE)
                .build(),
        })
}

/// Wait briefly for a turn. Turns are given in order, so one busy client cannot
/// keep the others out.
pub(crate) async fn turn(permits: &Semaphore) -> Option<SemaphorePermit<'_>> {
    let wait = Duration::from_millis(500);
    tokio::time::timeout(wait, permits.acquire())
        .await
        .ok()?
        .ok()
}

fn unavailable(error: impl std::fmt::Display) -> StatusCode {
    tracing::error!(%error, "timetable read failed");
    StatusCode::SERVICE_UNAVAILABLE
}

impl Catalog {
    async fn read_stations(&self) -> Result<StationList, StatusCode> {
        let _permit = turn(&self.permits)
            .await
            .ok_or(StatusCode::TOO_MANY_REQUESTS)?;
        let rows: Vec<Station> = sqlx::query_as(
            "SELECT code,name,state,round(latitude::numeric,3)::real AS latitude,
                 round(longitude::numeric,3)::real AS longitude,trains FROM stations ORDER BY name,code LIMIT 10000",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(unavailable)?;
        let build = move || {
            let plain = serde_json::json!({"stations": rows}).to_string();
            let mut gzip = GzEncoder::new(Vec::new(), Compression::best());
            gzip.write_all(plain.as_bytes())?;
            let tag = format!("\"{:x}\"", Sha256::digest(&plain));
            Ok::<_, std::io::Error>(StationList {
                gzip: gzip.finish()?.into(),
                plain: plain.into(),
                tag: tag.parse().expect("a digest is a valid header"),
            })
        };
        // Compressing the national list takes long enough to hold up other requests.
        tokio::task::spawn_blocking(build)
            .await
            .map_err(unavailable)?
            .map_err(unavailable)
    }
}

async fn stations(State(catalog): State<Catalog>, headers: HeaderMap) -> Response {
    // Visitors who arrive together share one read.
    let list = match catalog
        .stations
        .try_get_with((), catalog.read_stations())
        .await
    {
        Ok(list) => list,
        Err(status) => return status.into_response(),
    };
    let shared = [
        (header::ETAG, list.tag.clone()),
        (
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=60"),
        ),
        (header::VARY, HeaderValue::from_static("accept-encoding")),
        (
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        ),
    ];
    let has = |name, wanted: &str| {
        let value = headers.get(name).and_then(|v| v.to_str().ok());
        value.is_some_and(|v| v.split(',').any(|part| part.trim() == wanted))
    };
    // A content delivery network may mark the tag as weak after compressing.
    let tag = list.tag.to_str().expect("a digest is text");
    if has(header::IF_NONE_MATCH, tag) || has(header::IF_NONE_MATCH, &format!("W/{tag}")) {
        return (StatusCode::NOT_MODIFIED, shared).into_response();
    }
    if has(header::ACCEPT_ENCODING, "gzip") {
        return (shared, [(header::CONTENT_ENCODING, "gzip")], list.gzip).into_response();
    }
    (shared, list.plain).into_response()
}

async fn search(State(catalog): State<Catalog>, Query(q): Query<Search>) -> Response {
    let valid = |s: &str| {
        (1..=8).contains(&s.len())
            && s.bytes()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
    };
    if !valid(&q.from) || !valid(&q.to) || q.from == q.to {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let read = catalog.read_journeys(&q);
    match catalog.searches.try_get_with(q.clone(), read).await {
        Ok(answer) => ([(header::CONTENT_TYPE, "application/json")], answer).into_response(),
        Err(status) => status.into_response(),
    }
}

impl Catalog {
    async fn read_journeys(&self, q: &Search) -> Result<Bytes, StatusCode> {
        let _permit = turn(&self.permits)
            .await
            .ok_or(StatusCode::TOO_MANY_REQUESTS)?;
        let mut rows:Vec<Journey>=sqlx::query_as("SELECT * FROM (SELECT * FROM (SELECT DISTINCT ON (r.id) r.id AS run_id,r.service_code,r.origin_date,
      a.stop_index AS from_stop,b.stop_index AS to_stop,a.departure_at,coalesce(b.arrival_at,b.departure_at) AS destination_at,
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
      .bind(&q.from).bind(&q.to).bind(q.origin_date).bind(q.after).bind(q.unreserved).fetch_all(&self.pool).await.map_err(unavailable)?;
        let more = rows.len() > 50;
        rows.truncate(50);
        let after = rows.last().filter(|_| more).map(|r| r.run_id);
        let answer = serde_json::json!({"journeys": rows, "next_after": after});
        Ok(answer.to_string().into())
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
