use super::{Arc, Barrier, Body, Error, Fixture, JoinSet, Request, StatusCode, Uuid, to_bytes};
use axum::{Router, extract::ConnectInfo, middleware};
use railway_api::{
    admission,
    reservation::ACCOUNT_LIMIT,
    schema,
    traffic::{PeerLimits, limit_peer},
};
use std::net::SocketAddr;
use tower::ServiceExt;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires PostgreSQL"]
async fn parallel_holds_stop_at_the_account_limit_without_blocking_replays_or_others() {
    let f = Fixture::new(40, 120).await;
    let service = f.service.clone().with_account_limit(ACCOUNT_LIMIT);
    let barrier = Arc::new(Barrier::new(10));
    let mut tasks = JoinSet::new();
    for i in 0..10 {
        let (service, barrier) = (service.clone(), barrier.clone());
        let (owner, request) = (f.owner, f.request(0, 3, 2));
        tasks.spawn(async move {
            barrier.wait().await;
            let key = format!("hoard-{i}");
            (key.clone(), service.hold(owner, &key, request).await)
        });
    }
    let mut held = Vec::new();
    while let Some(result) = tasks.join_next().await {
        match result.unwrap() {
            (key, Ok(booking)) => held.push((key, booking.id)),
            // Contention on the same lowest seats is retryable, not a grant.
            (_, Err(Error::AccountLimit | Error::AllocationBusy)) => {}
            (_, other) => panic!("unexpected result {other:?}"),
        }
    }
    assert_eq!(held.len() as i64, ACCOUNT_LIMIT);
    let (key, id) = &held[0];
    let replay = service.hold(f.owner, key, f.request(0, 3, 2)).await;
    assert_eq!(replay.unwrap().id, *id);
    let next = || service.hold(f.owner, "next", f.request(0, 3, 2));
    assert!(matches!(next().await, Err(Error::AccountLimit)));
    service
        .hold(Uuid::new_v4(), "other", f.request(0, 3, 2))
        .await
        .unwrap();
    // Releasing or outliving a hold gives the allowance back.
    service.cancel(f.owner, *id).await.unwrap();
    next().await.unwrap();
    f.force_due(held[1].1).await;
    service
        .hold(f.owner, "after expiry", f.request(0, 3, 2))
        .await
        .unwrap();
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn waiting_groups_are_limited_and_visible_in_availability() {
    let f = Fixture::new(6, 120).await;
    let service = f.service.clone().with_account_limit(ACCOUNT_LIMIT);
    let blocker = service
        .hold(Uuid::new_v4(), "one seat", f.request(0, 2, 1))
        .await
        .unwrap();
    let app = railway_api::availability::router(f.service.pool().clone(), None);
    let read = |from: i32, to: i32| {
        let path = format!(
            "/v1/runs/{}/availability?from_stop={from}&to_stop={to}",
            f.run
        );
        let app = app.clone();
        async move {
            let request = Request::get(path).body(Body::empty()).unwrap();
            let body = app.oneshot(request).await.unwrap().into_body();
            let bytes = to_bytes(body, 4096).await.unwrap();
            let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            (
                value["available_seats"].as_i64().unwrap(),
                value["waitlist_required"].as_bool().unwrap(),
            )
        }
    };
    assert_eq!(read(0, 2).await, (5, false));
    let join =
        |key: &'static str| service.join_waitlist(f.owner, key, f.request(0, 2, 6), None, false);
    let first = join("a").await.unwrap();
    join("b").await.unwrap();
    assert!(matches!(join("c").await, Err(Error::AccountLimit)));
    assert_eq!(join("a").await.unwrap().id, first.id);
    // Five seats are free, yet the queued group of six goes first.
    assert_eq!(read(0, 2).await, (5, true));
    assert_eq!(read(2, 3).await, (6, false));
    assert!(matches!(
        service
            .hold(Uuid::new_v4(), "skip", f.request(0, 2, 1))
            .await,
        Err(Error::Unavailable)
    ));
    // Promotion is exempt from the direct hold limit.
    f.force_due(blocker.id).await;
    service.expire_due().await.unwrap();
    service.promote_waiters().await.unwrap();
    let offered = service.waitlist_status(f.owner, first.id).await.unwrap();
    assert_eq!(offered.state, "OFFERED");
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn schema_check_accepts_a_newer_database_and_refuses_an_older_one() {
    let f = Fixture::new(1, 120).await;
    let pool = f.service.pool();
    schema::verify(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO _sqlx_migrations(version,description,success,checksum,execution_time)
         VALUES (999999,'future release',true,'\\x00',0)",
    )
    .execute(pool)
    .await
    .unwrap();
    schema::verify(pool).await.unwrap();
    let options = std::env::var("DATABASE_URL")
        .unwrap()
        .parse::<sqlx::postgres::PgConnectOptions>()
        .unwrap()
        .options([("search_path", f.schema.as_str())]);
    schema::apply(&options).await.unwrap();
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version=19")
        .execute(pool)
        .await
        .unwrap();
    let error = schema::verify(pool).await.unwrap_err().to_string();
    assert!(error.contains("missing migration 19"), "{error}");
    f.clean().await;
}

#[tokio::test]
async fn one_noisy_client_is_limited_while_another_continues() {
    let app = Router::new()
        .route("/", axum::routing::get(|| async { "ok" }))
        .layer(middleware::from_fn_with_state(
            Arc::new(PeerLimits::new(None)),
            limit_peer,
        ));
    let send = |ip: [u8; 4]| {
        let app = app.clone();
        async move {
            let mut request = Request::get("/").body(Body::empty()).unwrap();
            let peer = ConnectInfo(SocketAddr::from((ip, 4000)));
            request.extensions_mut().insert(peer);
            app.oneshot(request).await.unwrap().status()
        }
    };
    let mut refused = 0;
    for _ in 0..200 {
        if send([192, 0, 2, 1]).await == StatusCode::TOO_MANY_REQUESTS {
            refused += 1;
        }
    }
    assert!(refused > 0);
    assert_eq!(send([192, 0, 2, 2]).await, StatusCode::OK);
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn a_large_batch_of_ended_holds_returns_every_seat_in_one_pass() {
    let f = Fixture::new(1, 120).await;
    let pool = f.service.pool();
    sqlx::query(
        "INSERT INTO bookings(id,owner_id,idempotency_key,request,run_id,from_stop,to_stop,
             passengers,state,expires_at)
         SELECT gen_random_uuid(),gen_random_uuid(),'burst','{}',$1,0,1,1,'HELD',
             now()-interval '1 second' FROM generate_series(1,250)",
    )
    .bind(f.run)
    .execute(pool)
    .await
    .unwrap();
    assert_eq!(f.service.expire_due().await.unwrap(), 250);
    assert_eq!(f.service.expire_due().await.unwrap(), 0);
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn waitlist_offers_cannot_add_to_the_account_allowance() {
    let f = Fixture::new(40, 120).await;
    let service = f.service.clone().with_account_limit(ACCOUNT_LIMIT);
    let mut refused = 0;
    for i in 0..6 {
        let key = format!("loop-{i}");
        let joined = service
            .join_waitlist(f.owner, &key, f.request(0, 3, 6), None, false)
            .await;
        match joined {
            Ok(_) => service.promote_waiters().await.unwrap(),
            Err(Error::AccountLimit) => refused += 1,
            Err(other) => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(refused, 4);
    assert_eq!(f.count("bookings").await, ACCOUNT_LIMIT);
    let direct = service.hold(f.owner, "direct", f.request(0, 3, 1)).await;
    assert!(matches!(direct, Err(Error::AccountLimit)));
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn unused_turns_free_waiting_room_places_and_trains_share_the_budget() {
    let f = Fixture::new(1, 120).await;
    let pool = f.service.pool();
    admission::enable(pool, f.run, 32, 2).await.unwrap();
    for _ in 0..2 {
        admission::join(pool, f.run, Uuid::new_v4()).await.unwrap();
    }
    let late = Uuid::new_v4();
    let full = admission::join(pool, f.run, late).await;
    assert!(matches!(full, Err(Error::QueueFull)));
    sqlx::query("UPDATE queue_entries SET expires_at=now()-interval '2 minutes'")
        .execute(pool)
        .await
        .unwrap();
    admission::join(pool, f.run, late).await.unwrap();
    let taken: i32 = sqlx::query_scalar("SELECT participants FROM sales")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(taken, 1);

    // Forty people are ahead for one train. The other train's only passenger
    // must still be admitted in the same second.
    let other = Uuid::new_v4();
    sqlx::query("INSERT INTO train_runs VALUES ($1,'OTHER','2030-01-01',4)")
        .bind(other)
        .execute(pool)
        .await
        .unwrap();
    admission::enable(pool, f.run, 32, 100).await.unwrap();
    admission::enable(pool, other, 32, 100).await.unwrap();
    for _ in 0..40 {
        admission::join(pool, f.run, Uuid::new_v4()).await.unwrap();
    }
    let single = Uuid::new_v4();
    admission::join(pool, other, single).await.unwrap();
    assert_eq!(admission::admit(pool).await.unwrap(), 32);
    let state = admission::status(pool, other, single).await.unwrap().state;
    assert_eq!(state, "ADMITTED");
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn refused_waitlist_requests_do_not_wait_for_the_train() {
    let f = Fixture::new(4, 120).await;
    let service = f.service.clone().with_account_limit(ACCOUNT_LIMIT);
    for key in ["one", "two"] {
        let held = service.hold(f.owner, key, f.request(0, 3, 1)).await;
        held.unwrap();
    }
    let mut busy = f.service.pool().begin().await.unwrap();
    sqlx::query("SELECT id FROM train_runs WHERE id=$1 FOR UPDATE")
        .bind(f.run)
        .execute(&mut *busy)
        .await
        .unwrap();
    let join = service.join_waitlist(f.owner, "three", f.request(0, 3, 1), None, false);
    let refused = tokio::time::timeout(std::time::Duration::from_secs(2), join).await;
    assert!(matches!(refused, Ok(Err(Error::AccountLimit))));
    busy.rollback().await.unwrap();

    admission::enable(f.service.pool(), f.run, 1, 10)
        .await
        .unwrap();
    let mut busy = f.service.pool().begin().await.unwrap();
    sqlx::query("SELECT id FROM train_runs WHERE id=$1 FOR UPDATE")
        .bind(f.run)
        .execute(&mut *busy)
        .await
        .unwrap();
    let join = service.join_waitlist(Uuid::new_v4(), "four", f.request(0, 3, 1), None, false);
    let refused = tokio::time::timeout(std::time::Duration::from_secs(2), join).await;
    assert!(matches!(refused, Ok(Err(Error::AdmissionRequired))));
    busy.rollback().await.unwrap();
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn a_waiting_group_takes_free_seats_now_and_keeps_its_place_for_the_rest() {
    let f = Fixture::new(6, 120).await;
    let service = f.service.clone().railway_waitlist(true);
    let blocker = service
        .hold(Uuid::new_v4(), "one", f.request(0, 3, 1))
        .await
        .unwrap();
    let join = |owner: Uuid, key: &'static str, count: i32| {
        service.join_waitlist(owner, key, f.request(0, 3, count), None, false)
    };
    let group = join(f.owner, "group", 6).await.unwrap();
    let later = Uuid::new_v4();
    let single = join(later, "single", 1).await.unwrap();
    // Two workers at once must not offer or split twice.
    let (a, b) = tokio::join!(service.promote_waiters(), service.promote_waiters());
    a.and(b).unwrap();
    let offered = join(f.owner, "group", 6).await.unwrap();
    assert_eq!((offered.id, offered.passengers), (group.id, 5));
    assert_eq!(offered.state, "OFFERED");
    let booking = service.get(f.owner, offered.booking_id.unwrap()).await;
    assert_eq!(booking.unwrap().seat_numbers.len(), 5);
    let waiting: Vec<(Uuid, i32, i64)> = sqlx::query_as(
        "SELECT owner_id,passengers,ticket FROM waitlist_entries WHERE state='WAITING' ORDER BY ticket",
    )
    .fetch_all(service.pool())
    .await
    .unwrap();
    assert_eq!(
        waiting,
        [(f.owner, 1, group.ticket), (later, 1, single.ticket)]
    );
    // The sixth passenger is still ahead of the later request.
    f.force_due(blocker.id).await;
    service.expire_due().await.unwrap();
    service.promote_waiters().await.unwrap();
    let state = service
        .waitlist_status(later, single.id)
        .await
        .unwrap()
        .state;
    assert_eq!(state, "WAITING");
    let held: i64 = sqlx::query_scalar(
        "SELECT sum(passengers) FROM bookings WHERE owner_id=$1 AND state='HELD'",
    )
    .bind(f.owner)
    .fetch_one(service.pool())
    .await
    .unwrap();
    assert_eq!(held, 6);
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn the_waiting_list_has_a_limit() {
    let f = Fixture::new(6, 120).await;
    let service = f.service.clone().railway_waitlist(true);
    let join = |key: &'static str, to: i32| {
        service.join_waitlist(Uuid::new_v4(), key, f.request(to - 1, to, 6), None, false)
    };
    join("a", 1).await.unwrap();
    join("b", 1).await.unwrap();
    assert!(matches!(join("c", 1).await, Err(Error::QuotaWaitlistFull)));
    // Another part of the route has its own berths.
    join("d", 2).await.unwrap();
    f.clean().await;
}
