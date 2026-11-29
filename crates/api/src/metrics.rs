use axum::{
    Router,
    extract::{MatchedPath, Request},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use prometheus::{Encoder, HistogramOpts, HistogramVec, IntGauge, Registry, TextEncoder};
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

static METRICS: LazyLock<Registry> = LazyLock::new(|| {
    let registry = Registry::new();
    registry.register(Box::new(HTTP.clone())).unwrap();
    registry.register(Box::new(QUEUE_STREAMS.clone())).unwrap();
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
