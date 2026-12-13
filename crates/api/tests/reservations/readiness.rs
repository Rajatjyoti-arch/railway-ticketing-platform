use super::{Body, Duration, PgPoolOptions, Request, Reservations, StatusCode, http, to_bytes};
use tower::ServiceExt;

async fn probe(app: &axum::Router, path: &str, status: StatusCode) {
    let request = Request::get(path).body(Body::empty()).unwrap();
    let response = tokio::time::timeout(Duration::from_secs(2), app.clone().oneshot(request))
        .await
        .expect("health probes must finish before the pool acquisition deadline")
        .unwrap();
    assert_eq!(response.status(), status);
    if path == "/health/ready" {
        assert_eq!(response.headers()["cache-control"], "no-store");
    }
    let body = to_bytes(response.into_body(), 256).await.unwrap();
    if status == StatusCode::SERVICE_UNAVAILABLE {
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
            serde_json::json!({"code":"database_unavailable", "message":"not ready"})
        );
    } else {
        assert_eq!(
            body,
            if path == "/health/live" {
                "ok"
            } else {
                "ready"
            }
        );
    }
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn readiness_requires_a_writable_session_and_fails_closed_without_blocking_liveness() {
    // One isolated session makes the setting deterministic without changing
    // any role or database defaults for concurrent tests.
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(10))
        .connect(&std::env::var("DATABASE_URL").unwrap())
        .await
        .unwrap();
    let service = Reservations::new(pool.clone(), 120).unwrap();
    let app = http::router(service, None, Default::default(), pool.clone(), None);
    let unready = StatusCode::SERVICE_UNAVAILABLE;

    sqlx::query("SET default_transaction_read_only = on")
        .execute(&pool)
        .await
        .unwrap();
    probe(&app, "/health/live", StatusCode::OK).await;
    probe(&app, "/health/ready", unready).await;
    sqlx::query("SET default_transaction_read_only = off")
        .execute(&pool)
        .await
        .unwrap();
    probe(&app, "/health/ready", StatusCode::OK).await;

    let busy = pool.acquire().await.unwrap();
    probe(&app, "/health/live", StatusCode::OK).await;
    probe(&app, "/health/ready", unready).await;
    drop(busy);
    probe(&app, "/health/ready", StatusCode::OK).await;

    pool.close().await;
    probe(&app, "/health/live", StatusCode::OK).await;
    probe(&app, "/health/ready", unready).await;
}
