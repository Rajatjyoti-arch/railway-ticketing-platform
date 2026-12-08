use super::{Body, Fixture, Request, StatusCode, http};
use railway_api::sessions;
use tower::ServiceExt;
use uuid::Uuid;

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn private_booking_and_waitlist_routes_enforce_ownership_and_disable_caching() {
    let f = Fixture::new(2, 120).await;
    let pool = f.service.pool();
    let other = Uuid::new_v4();
    let expired = Uuid::new_v4();
    let owner_token = sessions::issue(pool, f.owner).await.unwrap();
    let other_token = sessions::issue(pool, other).await.unwrap();
    let expired_token = sessions::issue(pool, expired).await.unwrap();
    sqlx::query("UPDATE api_sessions SET expires_at=now()-interval '1 second' WHERE owner_id=$1")
        .bind(expired)
        .execute(pool)
        .await
        .unwrap();

    let held = f
        .service
        .hold(f.owner, "ownership-hold", f.request(0, 3, 1))
        .await
        .unwrap();
    let waiting = f
        .service
        .join_waitlist(f.owner, "ownership-wait", f.request(0, 3, 1), None, false)
        .await
        .unwrap();
    let app = http::router(
        f.service.clone(),
        None,
        Default::default(),
        pool.clone(),
        None,
    );
    let booking = format!("/v1/bookings/{}", held.id);
    let waitlist = format!("/v1/waitlist/{}", waiting.id);

    let call = |method: &'static str, path: String, token: Option<&String>| {
        let mut request = Request::builder().method(method).uri(path);
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        app.clone().oneshot(request.body(Body::empty()).unwrap())
    };

    let routes = [
        ("GET", booking.clone()),
        ("POST", format!("{booking}/checkout")),
        ("POST", format!("{booking}/cancel")),
        ("GET", waitlist.clone()),
        ("POST", format!("{waitlist}/cancel")),
    ];
    for (method, path) in &routes {
        for (token, expected) in [
            (None, StatusCode::UNAUTHORIZED),
            (Some(&expired_token), StatusCode::UNAUTHORIZED),
            (Some(&other_token), StatusCode::NOT_FOUND),
        ] {
            let response = call(method, path.clone(), token).await.unwrap();
            assert_eq!(response.status(), expected, "{method} {path}");
            assert_eq!(response.headers()["cache-control"], "no-store");
        }
    }
    assert_eq!(f.service.get(f.owner, held.id).await.unwrap().state, "HELD");
    assert_eq!(
        f.service
            .waitlist_status(f.owner, waiting.id)
            .await
            .unwrap()
            .state,
        "WAITING"
    );
    assert_eq!(f.count("payments").await, 0);
    assert_eq!(f.count("seat_segment_claims").await, 3);
    assert_eq!(f.count("outbox_events").await, 1);

    for (method, path) in routes {
        let response = call(method, path.clone(), Some(&owner_token))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{method} {path}");
        assert_eq!(response.headers()["cache-control"], "no-store");
    }
    assert_eq!(f.count("payments").await, 1);
    assert_eq!(f.count("seat_segment_claims").await, 0);
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn admitted_queue_streams_only_show_each_passengers_grant() {
    use axum::body::to_bytes;
    use railway_api::admission;

    let f = Fixture::new(2, 120).await;
    let pool = f.service.pool();
    admission::enable(pool, f.run, 8, 16).await.unwrap();
    let mut passengers = Vec::new();
    for owner in [f.owner, Uuid::new_v4()] {
        let token = sessions::issue(pool, owner).await.unwrap();
        let joined = admission::join(pool, f.run, owner).await.unwrap();
        passengers.push((token, joined.ticket));
    }
    assert_eq!(admission::admit(pool).await.unwrap(), 2);
    let app = http::router(
        f.service.clone(),
        None,
        Default::default(),
        pool.clone(),
        None,
    );
    let mut grants = Vec::new();
    for (token, ticket) in passengers {
        let request = Request::get(format!("/v1/runs/{}/queue/events", f.run))
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["cache-control"], "no-store");
        let body = to_bytes(response.into_body(), 4096).await.unwrap();
        let body = std::str::from_utf8(&body).unwrap();
        let mut data = body.lines().filter_map(|line| line.strip_prefix("data: "));
        let event: serde_json::Value = serde_json::from_str(data.next().unwrap()).unwrap();
        assert_eq!(event["state"], "ADMITTED");
        assert_eq!(event["ticket"], ticket);
        grants.push(event["grant"].as_str().unwrap().to_owned());
        assert_eq!(data.next(), None);
    }
    assert_ne!(grants[0], grants[1]);
    f.clean().await;
}
