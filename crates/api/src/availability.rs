use crate::quota::{Quota, TravelClass};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use redis::aio::{ConnectionManager, ConnectionManagerConfig};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use std::{sync::Arc, time::Duration};
use tokio::sync::Semaphore;
use uuid::Uuid;

#[derive(Clone)]
pub struct AvailabilityCache(ConnectionManager);

fn run_key(run: Uuid) -> String {
    format!("rail:availability:v1:{{{run}}}")
}

impl AvailabilityCache {
    pub fn new(url: &str) -> redis::RedisResult<Self> {
        let config = ConnectionManagerConfig::new()
            .set_number_of_retries(1)
            .set_response_timeout(Some(Duration::from_millis(250)))
            .set_connection_timeout(Some(Duration::from_millis(250)));
        Ok(Self(ConnectionManager::new_lazy_with_config(
            redis::Client::open(url)?,
            config,
        )?))
    }

    // Keep one short-lived hash per queried train. Hits never extend its lifetime.
    async fn lookup(&self, run: Uuid, field: &str) -> redis::RedisResult<(String, String)> {
        redis::cmd("EVAL")
            .arg(
                "local gen = redis.call('HGET', KEYS[1], 'generation')
             if not gen then
               gen = ARGV[1]
               redis.call('HSET', KEYS[1], 'generation', gen)
               redis.call('EXPIRE', KEYS[1], 15)
             end
             return {gen, redis.call('HGET', KEYS[1], ARGV[2]) or ''}",
            )
            .arg(1)
            .arg(run_key(run))
            .arg(Uuid::new_v4().to_string())
            .arg(field)
            .query_async(&mut self.0.clone())
            .await
    }

    async fn fill(
        &self,
        run: Uuid,
        field: &str,
        generation: &str,
        value: &str,
    ) -> redis::RedisResult<()> {
        redis::cmd("EVAL")
            .arg(
                "if redis.call('HGET', KEYS[1], 'generation') == ARGV[1] then
               redis.call('HSET', KEYS[1], ARGV[2], ARGV[3])
             end
             return 1",
            )
            .arg(1)
            .arg(run_key(run))
            .arg(generation)
            .arg(field)
            .arg(value)
            .query_async(&mut self.0.clone())
            .await
    }

    pub async fn invalidate(&self, run: Uuid, event: Uuid) -> redis::RedisResult<()> {
        redis::cmd("EVAL")
            .arg(
                "if redis.call('SET', KEYS[2], '1', 'NX', 'EX', 60) then
               redis.call('DEL', KEYS[1])
             end
             return 1",
            )
            .arg(2)
            .arg(run_key(run))
            .arg(format!("rail:event:{{{run}}}:{event}"))
            .query_async(&mut self.0.clone())
            .await
    }
}

#[derive(Deserialize)]
struct Journey {
    from_stop: i32,
    to_stop: i32,
    #[serde(default, rename = "class")]
    travel_class: TravelClass,
    #[serde(default)]
    quota: Quota,
}

#[derive(Serialize, Deserialize)]
struct Count {
    available_seats: i64,
    waitlist_required: bool,
    as_of: chrono::DateTime<chrono::Utc>,
}

// Route length, free seats, whether anyone is queued, and the read time.
type Snapshot = (i32, i64, bool, chrono::DateTime<chrono::Utc>);

#[derive(Clone)]
struct Reads {
    pool: PgPool,
    cache: Option<AvailabilityCache>,
    requests: Arc<Semaphore>,
    database_reads: Arc<Semaphore>,
}

pub fn router(pool: PgPool, cache: Option<AvailabilityCache>) -> Router {
    Router::new()
        .route("/v1/runs/{id}/availability", get(read))
        .with_state(Reads {
            pool,
            cache,
            requests: Arc::new(Semaphore::new(32)),
            database_reads: Arc::new(Semaphore::new(4)),
        })
}

async fn read(
    State(state): State<Reads>,
    Path(run): Path<Uuid>,
    Query(q): Query<Journey>,
) -> Response {
    if q.from_stop < 0 || q.to_stop <= q.from_stop || q.to_stop >= 1000 {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Ok(_request) = state.requests.try_acquire() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    let field = format!(
        "{}/{}/{}/{}",
        q.from_stop,
        q.to_stop,
        q.travel_class.code(),
        q.quota.code()
    );
    let mut generation = None;
    if let Some(cache) = &state.cache {
        match cache.lookup(run, &field).await {
            Ok((token, value)) => {
                if let Ok(count) = serde_json::from_str::<Count>(&value) {
                    return Json(count).into_response();
                }
                generation = Some(token);
            }
            Err(error) => tracing::warn!(%error, "availability cache read failed"),
        }
    }
    let Some(_read) = crate::search::turn(&state.database_reads).await else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    let result: Result<Option<Snapshot>, _> = sqlx::query_as(
        // Subtract occupied numbers once per run. A correlated anti-join
        // can scan all claims per seat when a new sale lacks statistics.
        "SELECT r.stop_count,
         CASE WHEN $3 >= r.stop_count OR booking_cutoff(r.id,$2)<=statement_timestamp()
           THEN 0::bigint ELSE (
             SELECT count(*) FROM (
               SELECT s.seat_no FROM quota_inventory s
               WHERE s.run_id=$1 AND s.rac_berth IS NULL AND s.travel_class=$4
                 AND quota_allows(s.tatkal_reserved,s.released_at,s.opens_at,
                       s.quota_from,s.quota_to,$5,$2,$3)
               EXCEPT
               SELECT c.seat_no FROM seat_segment_claims c
               WHERE c.run_id=$1 AND c.segment >= $2 AND c.segment < $3
             ) free_seats
         ) END,
         -- Same rule as waitlist::priority: anyone queued for an overlapping
         -- journey goes first, so a direct hold would be refused.
         EXISTS(SELECT 1 FROM active_waiters w WHERE w.run_id=$1 AND w.travel_class=$4
           AND w.quota=$5 AND w.from_stop<$3 AND w.to_stop>$2),
         statement_timestamp() FROM train_runs r WHERE r.id=$1
         UNION ALL
         -- Nobody has booked this timetabled train yet, so every berth is free.
         SELECT (SELECT count(*)::integer FROM service_stops p WHERE p.number=o.number),
           CASE WHEN a.number IS NULL OR india_time(o.day,a.departs)<=statement_timestamp()
                  OR ($5='TATKAL' AND tatkal_opening(o.day,$4)>statement_timestamp()) THEN 0
             ELSE (SELECT count(*) FROM planned_seats($4) p WHERE p.tatkal=($5='TATKAL')
                     AND EXISTS(SELECT 1 FROM services s WHERE s.number=o.number AND $4=ANY(s.classes))) END,
           false,statement_timestamp()
         FROM open_service($1) o LEFT JOIN service_stops a ON a.number=o.number AND a.stop_index=$2
         WHERE NOT EXISTS(SELECT 1 FROM train_runs WHERE id=$1)",
    )
    .bind(run)
    .bind(q.from_stop)
    .bind(q.to_stop)
    .bind(q.travel_class.code())
    .bind(q.quota.code())
    .fetch_optional(&state.pool)
    .await;
    drop(_read);
    let count = match result {
        Ok(Some((stops, ..))) if q.to_stop >= stops => {
            return StatusCode::BAD_REQUEST.into_response();
        }
        Ok(Some((_, available_seats, waitlist_required, as_of))) => Count {
            available_seats,
            waitlist_required,
            as_of,
        },
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(error) => {
            tracing::error!(%error, "availability database read failed");
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
    };
    if let (Some(cache), Some(token)) = (&state.cache, generation) {
        let value = serde_json::to_string(&count).expect("seat count is serializable");
        if let Err(error) = cache.fill(run, &field, &token, &value).await {
            tracing::warn!(%error, "availability cache fill failed");
        }
    }
    Json(count).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires Redis"]
    async fn stale_fill_after_invalidation_or_cache_loss_is_discarded() {
        let cache = AvailabilityCache::new(&std::env::var("REDIS_URL").unwrap()).unwrap();
        let run = Uuid::new_v4();
        let (old, _) = cache.lookup(run, "0/2").await.unwrap();
        let event = Uuid::new_v4();
        cache.invalidate(run, event).await.unwrap();
        let (new, _) = cache.lookup(run, "0/2").await.unwrap();
        assert_ne!(new, old);
        cache.fill(run, "0/2", &new, "fresh").await.unwrap();
        cache.fill(run, "0/2", &old, "stale").await.unwrap();
        cache.invalidate(run, event).await.unwrap();
        assert_eq!(
            cache.lookup(run, "0/2").await.unwrap(),
            (new, "fresh".into())
        );
    }
}
