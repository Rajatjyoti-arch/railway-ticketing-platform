use axum::{
    Router,
    extract::{MatchedPath, Request},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use prometheus::{
    Encoder, GaugeVec, HistogramOpts, HistogramVec, IntCounterVec, IntGauge, Opts, Registry,
    TextEncoder,
};
use sqlx::PgPool;
use std::sync::LazyLock;

static HTTP: LazyLock<HistogramVec> = LazyLock::new(|| {
    HistogramVec::new(
        HistogramOpts::new(
            "railway_http_duration_seconds",
            "Time until the HTTP response headers are ready",
        )
        .buckets(vec![
            0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0,
        ]),
        &["route", "status"],
    )
    .unwrap()
});
pub(crate) static QUEUE_STREAMS: LazyLock<IntGauge> = LazyLock::new(|| {
    IntGauge::new(
        "railway_queue_streams_active",
        "Waiting-room SSE slots currently in use",
    )
    .expect("valid queue stream metric")
});

pub(crate) static PAYMENT_CIRCUIT: LazyLock<IntCounterVec> = LazyLock::new(|| {
    let transitions = IntCounterVec::new(
        Opts::new(
            "railway_payment_circuit_transitions_total",
            "Number of transitions into each provider circuit state on this replica",
        ),
        &["state"],
    )
    .expect("valid circuit transition metric");
    // Export a baseline so a first opening is visible to increase().
    for state in ["open", "half_open", "closed"] {
        transitions.with_label_values(&[state]);
    }
    transitions
});
static PAYMENT_REVIEWS: LazyLock<IntGauge> = LazyLock::new(|| {
    IntGauge::new(
        "railway_payment_reviews_outstanding",
        "Outstanding payments requiring review, including those awaiting retry",
    )
    .expect("valid payment review metric")
});
static BACKLOG_AGE: LazyLock<GaugeVec> = LazyLock::new(|| {
    GaugeVec::new(
        Opts::new(
            "railway_work_backlog_age_seconds",
            "Age of the oldest eligible item, or zero when empty",
        ),
        &["work"],
    )
    .expect("valid backlog age metric")
});
static BACKLOG_SAMPLED_AT: LazyLock<IntGauge> = LazyLock::new(|| {
    IntGauge::new(
        "railway_work_backlog_sample_timestamp_seconds",
        "Unix timestamp of the last successful PostgreSQL backlog sample",
    )
    .expect("valid backlog sample timestamp")
});

pub async fn refresh_work_backlog(pool: &PgPool) -> Result<(), sqlx::Error> {
    // MIN uses the partial work indexes and avoids scanning completed history.
    let (holds, payments, outbox, reviews, sampled_at): (f64, f64, f64, i64, i64) = sqlx::query_as(
        "SELECT
            coalesce(extract(epoch FROM statement_timestamp() - (
                SELECT min(expires_at) FROM bookings WHERE state='HELD' AND expires_at<=statement_timestamp()
            )), 0)::float8,
            coalesce(extract(epoch FROM statement_timestamp() - (
                SELECT min(retry_after) FROM payments WHERE state IN ('PENDING','REFUND_PENDING','REVIEW_REQUIRED')
                    AND retry_after<=statement_timestamp()
            )), 0)::float8,
            coalesce(extract(epoch FROM statement_timestamp() - (
                SELECT min(created_at) FROM outbox_events WHERE published_at IS NULL
            )), 0)::float8,
            (SELECT count(*) FROM payments WHERE state='REVIEW_REQUIRED'),
            extract(epoch FROM statement_timestamp())::bigint",
    )
    .fetch_one(pool)
    .await?;
    for (kind, seconds) in [
        ("hold_expiry", holds),
        ("payment", payments),
        ("outbox", outbox),
    ] {
        BACKLOG_AGE.with_label_values(&[kind]).set(seconds.max(0.0));
    }
    PAYMENT_REVIEWS.set(reviews);
    BACKLOG_SAMPLED_AT.set(sampled_at);
    Ok(())
}

static METRICS: LazyLock<Registry> = LazyLock::new(|| {
    let registry = Registry::new();
    registry.register(Box::new(HTTP.clone())).unwrap();
    registry.register(Box::new(QUEUE_STREAMS.clone())).unwrap();
    registry
        .register(Box::new(PAYMENT_CIRCUIT.clone()))
        .unwrap();
    registry
        .register(Box::new(PAYMENT_REVIEWS.clone()))
        .unwrap();
    registry.register(Box::new(BACKLOG_AGE.clone())).unwrap();
    registry
        .register(Box::new(BACKLOG_SAMPLED_AT.clone()))
        .unwrap();
    registry
});
pub fn instrument(app: Router) -> Router {
    app.layer(middleware::from_fn(record))
        .route("/metrics", get(scrape))
}
async fn record(request: Request, next: Next) -> Response {
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map(|p| p.as_str().to_owned())
        .unwrap_or_else(|| "unmatched".into());
    let start = std::time::Instant::now();
    let span = tracing::info_span!("http.request",http.route=%route,http.response.status_code=tracing::field::Empty);
    let response = tracing::Instrument::instrument(next.run(request), span.clone()).await;
    span.record("http.response.status_code", response.status().as_u16());

    HTTP.with_label_values(&[&route, response.status().as_str()])
        .observe(start.elapsed().as_secs_f64());
    response
}
async fn scrape() -> Response {
    let mut output = Vec::new();
    TextEncoder::new()
        .encode(&METRICS.gather(), &mut output)
        .expect("encode metrics");
    (
        [("content-type", "text/plain; version=0.0.4; charset=utf-8")],
        output,
    )
        .into_response()
}
