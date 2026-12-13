use super::{Body, Duration, Fixture, Request, StatusCode, Uuid, http, to_bytes};
use axum::{Router, http::Method, response::Response};
use railway_api::{admission, queue_stream::QueueStreams, quota, search, sessions};
use serde_json::{Value, json};
use tower::ServiceExt;

fn router(f: &Fixture, streams: QueueStreams) -> Router {
    http::router(
        f.service.clone(),
        None,
        streams,
        f.service.pool().clone(),
        None,
    )
}

async fn private(
    app: &Router,
    method: Method,
    path: &str,
    token: Option<&str>,
    status: StatusCode,
) -> Response {
    let mut request = Request::builder().uri(path).method(method);
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), status);
    assert_eq!(response.headers()["cache-control"], "no-store");
    response
}

async fn trips(app: &Router, token: &str) -> Value {
    let response = private(
        app,
        Method::GET,
        "/v1/me/trips",
        Some(token),
        StatusCode::OK,
    )
    .await;
    let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let body = std::str::from_utf8(&bytes).unwrap();
    for key in [
        "owner_id",
        "idempotency_key",
        "attempt_id",
        "lease_token",
        "signing_key",
        token,
    ] {
        assert!(
            !body.contains(key),
            "private response exposed a secret or internal field"
        );
    }
    let data: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(data["as_of"].as_str().is_some());
    data
}

async fn timetable(f: &Fixture) {
    sqlx::query(
        "INSERT INTO run_stops(run_id,stop_index,station_code,departure_at) VALUES
        ($1,0,'AAA','2030-01-01 21:00:00+05:30'),
        ($1,1,'BBB','2030-01-01 23:30:00+05:30'),
        ($1,3,'CCC','2030-01-02 06:00:00+05:30')",
    )
    .bind(f.run)
    .execute(f.service.pool())
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn trips_isolate_owners_show_refunds_and_replace_promoted_waiters() {
    let f = Fixture::new(3, 120).await;
    timetable(&f).await;
    let pool = f.service.pool();
    let app = router(&f, QueueStreams::default());
    let other = Uuid::new_v4();
    let token = sessions::issue(pool, f.owner).await.unwrap();
    let rival = sessions::issue(pool, other).await.unwrap();
    let request = f.request(1, 3, 2);
    let paid = f
        .service
        .hold(f.owner, "private-hold", request.clone())
        .await
        .unwrap();
    let second = f
        .service
        .hold(other, "private-hold", f.request(1, 3, 1))
        .await
        .unwrap();
    let payment = f.service.checkout(f.owner, paid.id).await.unwrap();
    f.service.payment_tick(&f.payments(false)).await.unwrap();
    let waiting = f
        .service
        .join_waitlist(f.owner, "private-wait", request.clone(), None, false)
        .await
        .unwrap();
    let their_wait = f
        .service
        .join_waitlist(other, "private-wait", request, None, false)
        .await
        .unwrap();
    let mine = trips(&app, &token).await;
    let data = mine.to_string();
    for value in [f.owner, other, second.id, their_wait.id, payment.attempt_id] {
        assert!(!data.contains(&value.to_string()));
    }
    assert!(!data.contains("private-"));
    assert_eq!(mine["bookings"].as_array().unwrap().len(), 1);
    let booking = &mine["bookings"][0];
    assert_eq!(booking["id"], json!(paid.id));
    assert_eq!(booking["origin"], "BBB");
    assert_eq!(booking["destination"], "CCC");
    assert_eq!(booking["payment"], "PAID");
    assert_eq!(booking["amount_minor"], 20_000);
    assert_eq!(booking["seat_numbers"], json!(paid.seat_numbers));
    assert_eq!(mine["waiting"][0]["id"], json!(waiting.id));
    let theirs = trips(&app, &rival).await;
    assert_eq!(theirs["bookings"][0]["id"], json!(second.id));
    assert_eq!(theirs["waiting"][0]["id"], json!(their_wait.id));
    assert!(theirs["bookings"][0]["payment"].is_null());

    f.service.cancel(f.owner, paid.id).await.unwrap();
    assert_eq!(
        trips(&app, &token).await["bookings"][0]["payment"],
        "REFUND_PENDING"
    );
    f.service.payment_tick(&f.payments(false)).await.unwrap();
    f.service.promote_waiters().await.unwrap();
    let offer = f
        .service
        .waitlist_status(f.owner, waiting.id)
        .await
        .unwrap()
        .booking_id
        .unwrap();
    let updated = trips(&app, &token).await;
    assert_eq!(updated["waiting"], json!([]));
    assert_eq!(updated["bookings"][0]["id"], json!(offer));
    assert_eq!(updated["bookings"][0]["state"], "HELD");
    assert_eq!(updated["bookings"][1]["id"], json!(paid.id));
    assert_eq!(updated["bookings"][1]["state"], "CANCELLED");
    assert_eq!(updated["bookings"][1]["payment"], "REFUNDED");
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn trips_limit_each_collection_after_filtering_and_resolve_time_ties() {
    let f = Fixture::new(23, 120).await;
    let pool = f.service.pool();
    let token = sessions::issue(pool, f.owner).await.unwrap();
    let request = f.request(0, 2, 1);
    let mut bookings = Vec::new();
    for i in 0..22 {
        let booking = f
            .service
            .hold(f.owner, &format!("hold-{i}"), request.clone())
            .await
            .unwrap();
        bookings.push(booking.id);
    }
    // Give the lowest UUID the newest timestamp. The rest tie and sort by ID.
    bookings.sort_unstable();
    sqlx::query("UPDATE bookings SET created_at=now()-CASE WHEN id=$1 THEN interval '0' ELSE interval '1 minute' END")
        .bind(bookings[0]).execute(pool).await.unwrap();
    bookings[1..].reverse();
    let mut waiting = Vec::new();
    for i in 0..23 {
        let waiter = f
            .service
            .join_waitlist(f.owner, &format!("wait-{i}"), request.clone(), None, false)
            .await
            .unwrap();
        waiting.push(waiter.id);
    }
    f.service
        .withdraw(f.owner, waiting.pop().unwrap())
        .await
        .unwrap();
    sqlx::query("UPDATE waitlist_entries SET boarding_deadline=now() WHERE id=$1")
        .bind(waiting.pop().unwrap())
        .execute(pool)
        .await
        .unwrap();
    waiting.reverse();
    let data = trips(&router(&f, QueueStreams::default()), &token).await;
    for (key, expected) in [("bookings", bookings), ("waiting", waiting)] {
        let ids: Vec<_> = data[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["id"].clone())
            .collect();
        assert_eq!(json!(ids), json!(expected[..20]));
    }
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn signout_revokes_only_the_presented_session_and_stops_new_grants_on_open_streams() {
    let f = Fixture::new(1, 120).await;
    let pool = f.service.pool();
    let streams = QueueStreams::default();
    let app = router(&f, streams.clone());
    let token = sessions::issue(pool, f.owner).await.unwrap();
    let sibling = sessions::issue(pool, f.owner).await.unwrap();
    for (method, path) in [
        (Method::GET, "/v1/me/trips"),
        (Method::DELETE, "/v1/session"),
    ] {
        private(&app, method, path, None, StatusCode::UNAUTHORIZED).await;
    }
    admission::enable(pool, f.run, 1, 2).await.unwrap();
    admission::join(pool, f.run, f.owner).await.unwrap();
    let path = format!("/v1/runs/{}/queue/events", f.run);
    let stream = private(&app, Method::GET, &path, Some(&token), StatusCode::OK).await;
    private(
        &app,
        Method::DELETE,
        "/v1/session",
        Some(&token),
        StatusCode::NO_CONTENT,
    )
    .await;
    private(
        &app,
        Method::GET,
        "/v1/me/trips",
        Some(&token),
        StatusCode::UNAUTHORIZED,
    )
    .await;
    private(
        &app,
        Method::DELETE,
        "/v1/session",
        Some(&token),
        StatusCode::UNAUTHORIZED,
    )
    .await;
    assert_eq!(trips(&app, &sibling).await["bookings"], json!([]));
    assert_eq!(admission::admit(pool).await.unwrap(), 1);
    // Reconnecting the listener forces a durable refresh on the old stream.
    let listener_pool = pool.clone();
    let listener = tokio::spawn(async move { streams.listen(&listener_pool).await });
    let bytes = tokio::time::timeout(Duration::from_secs(5), to_bytes(stream.into_body(), 4096))
        .await
        .expect("revoked stream must end on refresh")
        .unwrap();
    listener.abort();
    let body = std::str::from_utf8(&bytes).unwrap();
    assert!(body.contains("WAITING"));
    assert!(!body.contains("ADMITTED") && !body.contains("grant"));
    let resumed = private(&app, Method::GET, &path, Some(&sibling), StatusCode::OK).await;
    let bytes = to_bytes(resumed.into_body(), 4096).await.unwrap();
    assert!(std::str::from_utf8(&bytes).unwrap().contains("ADMITTED"));
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn search_reports_overnight_times_gate_and_only_applicable_tatkal_windows() {
    let f = Fixture::new(2, 120).await;
    timetable(&f).await;
    let pool = f.service.pool();
    let journey = |from: &str| {
        let app = search::router(pool.clone());
        let path = format!("/v1/search?from={from}&to=CCC&origin_date=2030-01-01");
        async move {
            let response = app
                .oneshot(Request::get(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = to_bytes(response.into_body(), 8192).await.unwrap();
            let data: Value = serde_json::from_slice(&bytes).unwrap();
            data["journeys"][0].clone()
        }
    };
    let result = journey("BBB").await;
    assert_eq!(result["gated"], false);
    assert_eq!(result["departure_at"], "2030-01-01T18:00:00Z");
    assert_eq!(result["destination_at"], "2030-01-02T00:30:00Z");
    admission::enable(pool, f.run, 1, 10).await.unwrap();
    let opening = quota::configure(pool, f.run, quota::TravelClass::SL, 1, 3, &[2])
        .await
        .unwrap();
    assert_eq!(journey("AAA").await["tatkal_opens"], json!({}));
    let active = journey("BBB").await;
    assert_eq!(active["gated"], true);
    let expected: chrono::DateTime<chrono::Utc> =
        serde_json::from_value(active["tatkal_opens"]["SL"].clone()).unwrap();
    assert_eq!(expected, opening);
    sqlx::query("UPDATE tatkal_pools SET opens_at=now()-interval '1 minute'")
        .execute(pool)
        .await
        .unwrap();
    quota::chart(pool, f.run, quota::TravelClass::SL)
        .await
        .unwrap();
    assert_eq!(journey("BBB").await["tatkal_opens"], json!({}));
    f.clean().await;
}
