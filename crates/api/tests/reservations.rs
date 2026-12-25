//! Run explicitly against a test database. Each test uses and removes its own schema.
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use railway_api::{
    MIGRATOR, http,
    payment_provider::{CURRENCY, MockProvider, PaymentOrder, PaymentProvider},
    reservation::{Booking, Error, HoldRequest, Reservations},
};
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::{sync::Arc, time::Duration};
use tokio::{sync::Barrier, task::JoinSet};
use tower::ServiceExt;
use uuid::Uuid;
#[path = "reservations/account_limits.rs"]
mod account_limits;
#[path = "reservations/accounts.rs"]
mod accounts;
#[path = "reservations/availability.rs"]
mod availability;
#[path = "reservations/cancellation.rs"]
mod cancellation;
#[path = "reservations/chart.rs"]
mod chart;
#[path = "reservations/mail.rs"]
mod mail;
#[path = "reservations/ownership.rs"]
mod ownership;
#[path = "reservations/payment_resilience.rs"]
mod payment_resilience;
#[path = "reservations/quota_histories.rs"]
mod quota_histories;
#[path = "reservations/readiness.rs"]
mod readiness;
#[path = "reservations/stripe.rs"]
mod stripe;
#[path = "reservations/timetable.rs"]
mod timetable;
#[path = "reservations/trips.rs"]
mod trips;

struct Fixture {
    admin: PgPool,
    schema: String,
    service: Reservations,
    run: Uuid,
    owner: Uuid,
}

impl Fixture {
    async fn new(seats: i32, hold_seconds: i32) -> Self {
        let url = std::env::var("DATABASE_URL").expect("set DATABASE_URL to a test database");
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect(&url)
            .await
            .unwrap();
        let schema = format!("test_{}", Uuid::new_v4().simple());
        sqlx::query(&format!("CREATE SCHEMA {schema}"))
            .execute(&admin)
            .await
            .unwrap();
        let search_path = format!("SET search_path TO {schema}");
        let pool = PgPoolOptions::new()
            .max_connections(12)
            .acquire_timeout(Duration::from_secs(10))
            .after_connect(move |connection, _| {
                let sql = search_path.clone();
                Box::pin(async move {
                    sqlx::query(&sql).execute(&mut *connection).await?;
                    sqlx::query("SET statement_timeout = '10s'")
                        .execute(connection)
                        .await?;
                    Ok(())
                })
            })
            .connect(&url)
            .await
            .unwrap();
        MIGRATOR.run(&pool).await.unwrap();
        let run = Uuid::new_v4();
        sqlx::query("INSERT INTO train_runs VALUES ($1, 'TEST', '2030-01-01', 4)")
            .bind(run)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO seats SELECT $1, generate_series(1, $2::integer)")
            .bind(run)
            .bind(seats)
            .execute(&pool)
            .await
            .unwrap();
        Self {
            admin,
            schema,
            service: Reservations::new(pool, hold_seconds)
                .unwrap()
                // Most tests drive many bookings through one owner.
                .with_account_limit(i64::MAX),
            run,
            owner: Uuid::new_v4(),
        }
    }

    fn request(&self, from: i32, to: i32, passengers: i32) -> HoldRequest {
        HoldRequest {
            run_id: self.run,
            from_stop: from,
            to_stop: to,
            passengers,
            travel_class: Default::default(),
            quota: Default::default(),
        }
    }

    fn payments(&self, decline: bool) -> MockProvider {
        MockProvider::new(self.service.pool().clone(), decline)
    }

    async fn count(&self, table: &str) -> i64 {
        sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
            .fetch_one(self.service.pool())
            .await
            .unwrap()
    }

    async fn force_due(&self, id: Uuid) {
        sqlx::query("UPDATE bookings SET expires_at = clock_timestamp() - interval '1 second' WHERE id = $1")
            .bind(id).execute(self.service.pool()).await.unwrap();
    }

    async fn clean(self) {
        self.service.pool().close().await;
        sqlx::query(&format!("DROP SCHEMA {} CASCADE", self.schema))
            .execute(&self.admin)
            .await
            .unwrap();
        self.admin.close().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires PostgreSQL"]
async fn sixty_four_contenders_only_one_seat_owner() {
    let f = Fixture::new(1, 120).await;
    let barrier = Arc::new(Barrier::new(64));
    let mut tasks = JoinSet::new();
    for i in 0..64 {
        let service = f.service.clone();
        let request = f.request(0, 3, 1);
        let barrier = barrier.clone();
        tasks.spawn(async move {
            barrier.wait().await;
            service
                .hold(Uuid::new_v4(), &format!("contender-{i}"), request)
                .await
        });
    }
    let mut winners = 0;
    while let Some(result) = tasks.join_next().await {
        match result.unwrap() {
            Ok(booking) => {
                assert_eq!(booking.seat_numbers, [1]);
                winners += 1;
            }
            Err(Error::Unavailable) => {}
            other => panic!("unexpected result {other:?}"),
        }
    }
    assert_eq!(winners, 1);
    assert_eq!(f.count("bookings").await, 1);
    assert_eq!(f.count("seat_segment_claims").await, 3);
    assert_eq!(f.count("outbox_events").await, 1);
    f.clean().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires PostgreSQL"]
async fn simultaneous_retries_produce_one_booking_and_event() {
    let f = Fixture::new(6, 120).await;
    let mut tasks = JoinSet::new();
    let barrier = Arc::new(Barrier::new(32));
    for _ in 0..32 {
        let service = f.service.clone();
        let owner = f.owner;
        let request = f.request(0, 3, 2);
        let barrier = barrier.clone();
        tasks.spawn(async move {
            barrier.wait().await;
            service.hold(owner, "same-command", request).await.unwrap()
        });
    }
    let mut first = None;
    while let Some(result) = tasks.join_next().await {
        let booking = result.unwrap();
        if let Some(id) = first {
            assert_eq!(booking.id, id);
        } else {
            first = Some(booking.id);
        }
    }
    assert_eq!(f.count("bookings").await, 1);
    assert_eq!(f.count("seat_segment_claims").await, 6);
    assert_eq!(f.count("outbox_events").await, 1);
    assert!(matches!(
        f.service
            .hold(f.owner, "same-command", f.request(0, 2, 2))
            .await,
        Err(Error::KeyConflict)
    ));
    // A new service instance recovers the same committed operation from the database.
    let restarted = Reservations::new(f.service.pool().clone(), 120).unwrap();
    assert_eq!(
        restarted
            .hold(f.owner, "same-command", f.request(0, 3, 2))
            .await
            .unwrap()
            .id,
        first.unwrap()
    );
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn segments_reuse_seats_but_overlap_is_rejected() {
    let f = Fixture::new(1, 120).await;
    let a = f
        .service
        .hold(f.owner, "a", f.request(0, 1, 1))
        .await
        .unwrap();
    let b = f
        .service
        .hold(f.owner, "b", f.request(1, 3, 1))
        .await
        .unwrap();
    assert_eq!(a.seat_numbers, b.seat_numbers);
    assert!(matches!(
        f.service.hold(f.owner, "c", f.request(0, 2, 1)).await,
        Err(Error::Unavailable)
    ));
    assert_eq!(f.count("bookings").await, 2);
    assert_eq!(f.count("seat_segment_claims").await, 3);
    assert!(matches!(
        f.service.hold(f.owner, "invalid", f.request(0, 4, 1)).await,
        Err(Error::Invalid(_))
    ));
    f.clean().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires PostgreSQL"]
async fn group_race_never_leaves_partial_allocations() {
    let f = Fixture::new(3, 120).await;
    let barrier = Arc::new(Barrier::new(16));
    let mut tasks = JoinSet::new();
    for i in 0..16 {
        let service = f.service.clone();
        let request = f.request(0, 3, 2);
        let owner = f.owner;
        let barrier = barrier.clone();
        tasks.spawn(async move {
            barrier.wait().await;
            service.hold(owner, &format!("group-{i}"), request).await
        });
    }
    let mut winners = 0;
    while let Some(result) = tasks.join_next().await {
        match result.unwrap() {
            Ok(b) => {
                assert_eq!(b.seat_numbers.len(), 2);
                winners += 1;
            }
            Err(Error::Unavailable) => {}
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(winners, 1);
    assert_eq!(f.count("bookings").await, 1);
    assert_eq!(f.count("booking_seats").await, 2);
    assert_eq!(f.count("seat_segment_claims").await, 6);
    let last = f
        .service
        .hold(f.owner, "last-seat", f.request(0, 3, 1))
        .await
        .unwrap();
    assert_eq!(last.seat_numbers, [3]);
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn cancellation_is_owned_idempotent_and_releases_inventory() {
    let f = Fixture::new(1, 120).await;
    let b = f
        .service
        .hold(f.owner, "a", f.request(0, 3, 1))
        .await
        .unwrap();
    assert!(matches!(
        f.service.cancel(Uuid::new_v4(), b.id).await,
        Err(Error::NotFound)
    ));
    assert!(matches!(
        f.service.get(Uuid::new_v4(), b.id).await,
        Err(Error::NotFound)
    ));
    assert_eq!(
        f.service.cancel(f.owner, b.id).await.unwrap().state,
        "CANCELLED"
    );
    assert_eq!(f.service.cancel(f.owner, b.id).await.unwrap().version, 2);
    assert_eq!(f.count("seat_segment_claims").await, 0);
    assert_eq!(f.count("booking_seats").await, 1);
    assert_eq!(f.count("outbox_events").await, 2);
    let next = f
        .service
        .hold(f.owner, "b", f.request(0, 3, 1))
        .await
        .unwrap();
    // Repeating cancellation must not release the new owner's claims.
    f.service.cancel(f.owner, b.id).await.unwrap();
    assert_eq!(f.count("seat_segment_claims").await, 3);
    assert_ne!(next.id, b.id);
    assert_eq!(
        f.service
            .hold(f.owner, "a", f.request(0, 3, 1))
            .await
            .unwrap()
            .state,
        "CANCELLED"
    );
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn late_confirmation_and_duplicate_sweepers_cannot_resurrect_seat() {
    let f = Fixture::new(1, 120).await;
    let b = f
        .service
        .hold(f.owner, "a", f.request(0, 3, 1))
        .await
        .unwrap();
    f.force_due(b.id).await;
    let (expiry_a, expiry_b, confirmation) = tokio::join!(
        f.service.expire_due(),
        f.service.expire_due(),
        f.service.confirm(f.owner, b.id)
    );
    assert!(expiry_a.is_ok() && expiry_b.is_ok());
    assert!(matches!(confirmation, Err(Error::TransitionConflict)));
    assert_eq!(f.service.get(f.owner, b.id).await.unwrap().state, "EXPIRED");
    assert_eq!(f.count("outbox_events").await, 2);
    assert_eq!(f.count("seat_segment_claims").await, 0);
    f.service
        .hold(f.owner, "b", f.request(0, 3, 1))
        .await
        .unwrap();
    assert!(matches!(
        f.service.confirm(f.owner, b.id).await,
        Err(Error::TransitionConflict)
    ));
    assert_eq!(f.count("seat_segment_claims").await, 3);
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn confirmation_retains_claims_and_can_be_cancelled_once() {
    let f = Fixture::new(2, 120).await;
    let b = f
        .service
        .hold(f.owner, "a", f.request(0, 3, 2))
        .await
        .unwrap();
    assert_eq!(
        f.service.confirm(f.owner, b.id).await.unwrap().state,
        "CONFIRMED"
    );
    f.force_due(b.id).await;
    assert_eq!(f.service.expire_due().await.unwrap(), 0);
    assert_eq!(f.service.confirm(f.owner, b.id).await.unwrap().version, 2);
    assert_eq!(f.count("seat_segment_claims").await, 6);
    assert_eq!(f.service.cancel(f.owner, b.id).await.unwrap().version, 3);
    assert_eq!(f.count("seat_segment_claims").await, 0);
    assert_eq!(f.count("outbox_events").await, 3);
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn deadline_is_checked_after_waiting_for_booking_lock() {
    let f = Fixture::new(1, 1).await;
    let b = f
        .service
        .hold(f.owner, "a", f.request(0, 3, 1))
        .await
        .unwrap();
    let mut lock = f.service.pool().begin().await.unwrap();
    sqlx::query("SELECT id FROM bookings WHERE id = $1 FOR UPDATE")
        .bind(b.id)
        .execute(&mut *lock)
        .await
        .unwrap();
    let service = f.service.clone();
    let owner = f.owner;
    let confirmation = tokio::spawn(async move { service.confirm(owner, b.id).await });
    tokio::time::sleep(Duration::from_millis(1200)).await;
    lock.commit().await.unwrap();
    assert!(matches!(
        confirmation.await.unwrap(),
        Err(Error::TransitionConflict)
    ));
    assert_eq!(f.count("seat_segment_claims").await, 0);
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn failed_outbox_write_rolls_back_entire_hold() {
    let f = Fixture::new(2, 120).await;
    sqlx::query("ALTER TABLE outbox_events ADD CONSTRAINT injected_failure CHECK (false)")
        .execute(f.service.pool())
        .await
        .unwrap();
    assert!(matches!(
        f.service.hold(f.owner, "a", f.request(0, 3, 2)).await,
        Err(Error::Database(_))
    ));
    assert_eq!(f.count("bookings").await, 0);
    assert_eq!(f.count("booking_seats").await, 0);
    assert_eq!(f.count("seat_segment_claims").await, 0);
    assert_eq!(f.count("outbox_events").await, 0);
    sqlx::query("ALTER TABLE outbox_events DROP CONSTRAINT injected_failure")
        .execute(f.service.pool())
        .await
        .unwrap();
    assert!(
        f.service
            .hold(f.owner, "a", f.request(0, 3, 2))
            .await
            .is_ok()
    );
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn http_hold_replay_and_owner_scoping() {
    let f = Fixture::new(2, 120).await;
    let app = http::router(
        f.service.clone(),
        None,
        Default::default(),
        f.service.pool().clone(),
        None,
    );
    let token = railway_api::sessions::issue(f.service.pool(), f.owner)
        .await
        .unwrap();
    let other = railway_api::sessions::issue(f.service.pool(), Uuid::new_v4())
        .await
        .unwrap();
    let request = || {
        Request::builder()
            .method("POST")
            .uri("/v1/holds")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {token}"))
            .header("idempotency-key", "http-command")
            .body(Body::from(serde_json::to_vec(&f.request(0, 3, 2)).unwrap()))
            .unwrap()
    };
    let response = app.clone().oneshot(request()).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 8192).await.unwrap();
    let first: Booking = serde_json::from_slice(&bytes).unwrap();
    let response = app.clone().oneshot(request()).await.unwrap();
    let replay: Booking =
        serde_json::from_slice(&to_bytes(response.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(first.id, replay.id);
    let response = app
        .oneshot(
            Request::builder()
                .uri(format!("/v1/bookings/{}", first.id))
                .header("authorization", format!("Bearer {other}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn checkout_recovers_after_capture_and_refunds_cancelled_ticket_once() {
    let f = Fixture::new(2, 120).await;
    let b = f
        .service
        .hold(f.owner, "buy", f.request(0, 3, 2))
        .await
        .unwrap();
    let (a, retry) = tokio::join!(
        f.service.checkout(f.owner, b.id),
        f.service.checkout(f.owner, b.id)
    );
    let a = a.unwrap();
    assert_eq!(a.attempt_id, retry.unwrap().attempt_id);
    assert_eq!(a.amount_minor, 20000);
    assert!(matches!(
        f.service.checkout(Uuid::new_v4(), b.id).await,
        Err(Error::NotFound)
    ));
    f.payments(false)
        .capture(PaymentOrder {
            attempt_id: a.attempt_id,
            amount_minor: a.amount_minor,
            currency: CURRENCY,
        })
        .await
        .unwrap();
    // Lost response after provider commit. New worker has only durable storage.
    let recovered = Reservations::new(f.service.pool().clone(), 120).unwrap();
    recovered.payment_tick(&f.payments(true)).await.unwrap();
    assert_eq!(
        recovered.get(f.owner, b.id).await.unwrap().state,
        "CONFIRMED"
    );
    assert_eq!(
        recovered.checkout(f.owner, b.id).await.unwrap().state,
        "PAID"
    );
    recovered.cancel(f.owner, b.id).await.unwrap();
    assert_eq!(
        recovered.checkout(f.owner, b.id).await.unwrap().state,
        "REFUND_PENDING"
    );
    recovered.payment_tick(&f.payments(false)).await.unwrap();
    recovered.payment_tick(&f.payments(false)).await.unwrap();
    assert_eq!(
        recovered.checkout(f.owner, b.id).await.unwrap().state,
        "REFUNDED"
    );
    assert_eq!(f.count("mock_charges").await, 1);
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn late_capture_and_replayed_webhooks_preserve_new_owner() {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    let f = Fixture::new(1, 120).await;
    let b = f
        .service
        .hold(f.owner, "first", f.request(0, 3, 1))
        .await
        .unwrap();
    let a = f.service.checkout(f.owner, b.id).await.unwrap();
    // A provider can only commit after the worker records dispatch intent.
    sqlx::query("UPDATE payments SET charge_started_at=now() WHERE attempt_id=$1")
        .bind(a.attempt_id)
        .execute(f.service.pool())
        .await
        .unwrap();
    f.payments(false)
        .capture(PaymentOrder {
            attempt_id: a.attempt_id,
            amount_minor: a.amount_minor,
            currency: CURRENCY,
        })
        .await
        .unwrap();
    f.force_due(b.id).await;
    f.service.expire_due().await.unwrap();
    let other = f
        .service
        .hold(f.owner, "second", f.request(0, 3, 1))
        .await
        .unwrap();
    let key = [9; 32];
    let app = http::router(
        f.service.clone(),
        Some(key.to_vec()),
        Default::default(),
        f.service.pool().clone(),
        None,
    );
    let payload =
        serde_json::json!({"event_id":Uuid::new_v4(),"attempt_id":a.attempt_id}).to_string();
    let mut mac = Hmac::<Sha256>::new_from_slice(&key).unwrap();
    mac.update(payload.as_bytes());
    let signature = hex::encode(mac.finalize().into_bytes());
    for (sig, status) in [
        ("invalid", StatusCode::UNAUTHORIZED),
        (&signature, StatusCode::ACCEPTED),
        (&signature, StatusCode::ACCEPTED),
    ] {
        let req = Request::post("/v1/mock/webhooks")
            .header("x-mock-signature", sig)
            .body(Body::from(payload.clone()))
            .unwrap();
        assert_eq!(app.clone().oneshot(req).await.unwrap().status(), status);
    }
    assert_eq!(f.count("payment_inbox").await, 1);
    f.service.payment_tick(&f.payments(false)).await.unwrap();
    assert_eq!(
        f.service.checkout(f.owner, b.id).await.unwrap().state,
        "REFUND_PENDING"
    );
    f.service.payment_tick(&f.payments(false)).await.unwrap();
    assert_eq!(
        f.service.checkout(f.owner, b.id).await.unwrap().state,
        "REFUNDED"
    );
    assert_eq!(f.service.get(f.owner, b.id).await.unwrap().state, "EXPIRED");
    let ids: Vec<Uuid> = sqlx::query_scalar("SELECT DISTINCT booking_id FROM seat_segment_claims")
        .fetch_all(f.service.pool())
        .await
        .unwrap();
    assert_eq!(ids, [other.id]);
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn decline_releases_claims_and_expired_sessions_cannot_book() {
    let f = Fixture::new(1, 120).await;
    let b = f
        .service
        .hold(f.owner, "decline", f.request(0, 2, 1))
        .await
        .unwrap();
    f.service.checkout(f.owner, b.id).await.unwrap();
    f.service.payment_tick(&f.payments(true)).await.unwrap();
    assert_eq!(
        f.service.checkout(f.owner, b.id).await.unwrap().state,
        "FAILED"
    );
    assert_eq!(f.count("seat_segment_claims").await, 0);
    let token = railway_api::sessions::issue(f.service.pool(), f.owner)
        .await
        .unwrap();
    sqlx::query("UPDATE api_sessions SET expires_at=clock_timestamp()")
        .execute(f.service.pool())
        .await
        .unwrap();
    let app = http::router(
        f.service.clone(),
        None,
        Default::default(),
        f.service.pool().clone(),
        None,
    );
    let req = Request::get(format!("/v1/bookings/{}", b.id))
        .header("authorization", format!("Bearer {token}"))
        .header("x-user-id", f.owner.to_string())
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.oneshot(req).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn availability_requires_one_free_seat_across_the_whole_journey() {
    let f = Fixture::new(2, 120).await;
    let temporary = f
        .service
        .hold(f.owner, "through", f.request(0, 2, 1))
        .await
        .unwrap();
    let second_leg = f
        .service
        .hold(f.owner, "second", f.request(1, 2, 1))
        .await
        .unwrap();
    f.service.cancel(f.owner, temporary.id).await.unwrap();
    let first_leg = f
        .service
        .hold(f.owner, "first", f.request(0, 1, 1))
        .await
        .unwrap();
    assert_ne!(second_leg.seat_numbers, first_leg.seat_numbers);
    let app = railway_api::availability::router(f.service.pool().clone(), None);
    for (from, to, status, count) in [
        (0, 1, 200, 1),
        (1, 2, 200, 1),
        (0, 2, 200, 0),
        (0, 4, 400, 0),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::get(format!(
                    "/v1/runs/{}/availability?from_stop={from}&to_stop={to}",
                    f.run
                ))
                .body(Body::empty())
                .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), status);
        if status == 200 {
            let body = to_bytes(response.into_body(), 4096).await.unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&body).unwrap()["available_seats"],
                count
            );
        }
    }
    f.clean().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires PostgreSQL"]
async fn admission_burst_reconnect_fencing_and_retry() {
    use railway_api::admission::{admit, enable, join, status};
    let f = Fixture::new(6, 120).await;
    let pool = f.service.pool();
    enable(pool, f.run, 2, 12).await.unwrap();
    sqlx::query("UPDATE admission_clock SET global_limit=3")
        .execute(pool)
        .await
        .unwrap();
    let second = Uuid::new_v4();
    sqlx::query("INSERT INTO train_runs VALUES($1,'OTHER','2030-01-02',4)")
        .bind(second)
        .execute(pool)
        .await
        .unwrap();
    enable(pool, second, 2, 12).await.unwrap();
    let first = join(pool, f.run, f.owner).await.unwrap();
    let mut burst = JoinSet::new();
    for _ in 0..11 {
        let pool = pool.clone();
        let run = f.run;
        burst.spawn(async move { join(&pool, run, Uuid::new_v4()).await.unwrap().ticket });
    }
    while let Some(joined) = burst.join_next().await {
        assert!(joined.unwrap() > first.ticket);
    }
    assert!(matches!(
        join(pool, f.run, Uuid::new_v4()).await,
        Err(Error::QueueFull)
    ));
    assert_eq!(
        join(pool, f.run, f.owner).await.unwrap().ticket,
        first.ticket
    );
    join(pool, second, f.owner).await.unwrap();
    assert!(matches!(
        f.service.hold(f.owner, "missing", f.request(0, 1, 1)).await,
        Err(Error::AdmissionRequired)
    ));
    assert_eq!(admit(pool).await.unwrap(), 3);
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM queue_entries WHERE run_id=$1 AND expires_at IS NOT NULL",
    )
    .bind(f.run)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(count, 2);
    let current = status(pool, f.run, f.owner).await.unwrap();
    let grant = current.grant.unwrap();
    assert_eq!(
        join(pool, f.run, f.owner).await.unwrap().grant.as_deref(),
        Some(grant.as_str())
    );
    let other = status(pool, second, f.owner).await.unwrap().grant.unwrap();
    assert!(matches!(
        f.service
            .hold_with_grant(f.owner, "wrong", f.request(0, 1, 1), Some(&other))
            .await,
        Err(Error::AdmissionRequired)
    ));
    assert!(matches!(
        f.service
            .hold_with_grant(Uuid::new_v4(), "stolen", f.request(0, 1, 1), Some(&grant))
            .await,
        Err(Error::AdmissionRequired)
    ));
    let mut attempts = JoinSet::new();
    for key in ["one", "two"] {
        let service = f.service.clone();
        let request = f.request(0, 2, 1);
        let owner = f.owner;
        let grant = grant.clone();
        attempts.spawn(async move {
            (
                key,
                service
                    .hold_with_grant(owner, key, request, Some(&grant))
                    .await,
            )
        });
    }
    let mut wins = 0;
    while let Some(out) = attempts.join_next().await {
        match out.unwrap() {
            (key, Ok(booking)) => {
                wins += 1;
                assert_eq!(
                    f.service
                        .hold(f.owner, key, f.request(0, 2, 1))
                        .await
                        .unwrap()
                        .id,
                    booking.id
                );
            }
            (_, Err(Error::AdmissionRequired)) => {}
            (_, bad) => panic!("unexpected grant result {bad:?}"),
        }
    }
    assert_eq!(wins, 1);
    assert_eq!(status(pool, f.run, f.owner).await.unwrap().state, "USED");
    sqlx::query("UPDATE queue_entries SET expires_at=now()-interval '1 second' WHERE run_id=$1")
        .bind(second)
        .execute(pool)
        .await
        .unwrap();
    let tail = join(pool, second, f.owner).await.unwrap();
    assert_eq!(tail.state, "WAITING");
    assert!(tail.ticket > first.ticket);
    f.clean().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires PostgreSQL"]
async fn queue_streams_reconcile_after_listener_restart() {
    use railway_api::{admission, queue_stream::QueueStreams};
    let f = Fixture::new(1, 120).await;
    let pool = f.service.pool();
    admission::enable(pool, f.run, 32, 64).await.unwrap();
    let streams = QueueStreams::default();
    let app = http::router(
        f.service.clone(),
        None,
        streams.clone(),
        f.service.pool().clone(),
        None,
    );
    let mut streams_to_read = JoinSet::new();
    for _ in 0..64 {
        let owner = Uuid::new_v4();
        let session = railway_api::sessions::issue(pool, owner).await.unwrap();
        let joined = admission::join(pool, f.run, owner).await.unwrap();
        let request = Request::get(format!("/v1/runs/{}/queue/events", f.run))
            .header("authorization", format!("Bearer {session}"))
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), 200);
        streams_to_read.spawn(async move {
            let body = to_bytes(response.into_body(), 8192).await.unwrap();
            let states: String = String::from_utf8(body.to_vec()).unwrap();
            let messages: Vec<serde_json::Value> = states
                .lines()
                .filter_map(|line| line.strip_prefix("data: "))
                .map(|data| serde_json::from_str(data).unwrap())
                .collect();
            assert_eq!(messages.first().unwrap()["state"], "WAITING");
            assert_eq!(messages.last().unwrap()["state"], "ADMITTED");
            assert_eq!(messages.last().unwrap()["ticket"], joined.ticket);
        });
    }
    // The first committed batch deliberately has no listener. LISTEN startup
    // reconciliation must recover those notifications solely from durable state.
    assert_eq!(admission::admit(pool).await.unwrap(), 32);
    let worker_streams = streams.clone();
    let listen_pool = pool.clone();
    let listener = tokio::spawn(async move {
        worker_streams.listen(&listen_pool).await;
    });
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(admission::admit(pool).await.unwrap(), 32);
    tokio::time::timeout(Duration::from_secs(8), async {
        while let Some(done) = streams_to_read.join_next().await {
            done.unwrap();
        }
    })
    .await
    .unwrap();
    listener.abort();
    let _ = listener.await;
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn queue_views_require_the_passengers_own_entry() {
    use railway_api::{admission, sessions};
    let f = Fixture::new(1, 120).await;
    let pool = f.service.pool();
    admission::enable(pool, f.run, 32, 64).await.unwrap();
    admission::join(pool, f.run, f.owner).await.unwrap();
    let other = sessions::issue(pool, Uuid::new_v4()).await.unwrap();
    let app = http::router(
        f.service.clone(),
        None,
        Default::default(),
        pool.clone(),
        None,
    );
    for suffix in ["queue", "queue/events"] {
        let path = format!("/v1/runs/{}/{suffix}", f.run);
        for (token, expected) in [
            (None, StatusCode::UNAUTHORIZED),
            (Some(&other), StatusCode::NOT_FOUND),
        ] {
            let mut req = Request::get(&path);
            if let Some(token) = token {
                req = req.header("authorization", format!("Bearer {token}"));
            }
            let response = app
                .clone()
                .oneshot(req.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), expected, "{suffix}");
        }
    }
    f.clean().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires PostgreSQL"]
async fn queue_stream_recovers_after_connected_listener_backend_is_terminated() {
    use railway_api::{admission, queue_stream::QueueStreams};

    let f = Fixture::new(1, 120).await;
    let pool = f.service.pool();
    admission::enable(pool, f.run, 32, 64).await.unwrap();

    // This pool only listens for database-wide notifications. Hold the gate
    // during the simulated outage so the admission commits with no listener.
    let gate = Arc::new(tokio::sync::RwLock::new(()));
    let listener_gate = gate.clone();
    let name = format!("queue-test-{}", Uuid::new_v4().simple());
    let options = (*pool.connect_options()).clone().application_name(&name);
    let listener_pool = PgPoolOptions::new()
        .max_connections(1)
        .after_connect(move |_, _| {
            let gate = listener_gate.clone();
            Box::pin(async move {
                drop(gate.read().await);
                Ok(())
            })
        })
        .connect_with(options)
        .await
        .unwrap();
    let streams = QueueStreams::default();
    let app = http::router(f.service.clone(), None, streams.clone(), pool.clone(), None);
    let worker_streams = streams.clone();
    let listen_pool = listener_pool.clone();
    let listener = tokio::spawn(async move { worker_streams.listen(&listen_pool).await });
    let pid: i32 = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let pid = sqlx::query_scalar(
                "SELECT pid FROM pg_stat_activity WHERE application_name=$1
                 AND state='idle' AND query LIKE 'LISTEN %railway_queue_admitted_v1%'",
            )
            .bind(&name)
            .fetch_optional(&f.admin)
            .await
            .unwrap();
            if let Some(pid) = pid {
                break pid;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("fixture listener must be active");
    let owner = Uuid::new_v4();
    let session = railway_api::sessions::issue(pool, owner).await.unwrap();
    admission::join(pool, f.run, owner).await.unwrap();
    let request = Request::get(format!("/v1/runs/{}/queue/events", f.run))
        .header("authorization", format!("Bearer {session}"))
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let stream_body = tokio::spawn(async move {
        String::from_utf8(to_bytes(response.into_body(), 8192).await.unwrap().to_vec()).unwrap()
    });

    let disconnected = gate.write().await;
    let terminated: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1, 5000)")
        .bind(pid)
        .fetch_one(&f.admin)
        .await
        .unwrap();
    assert!(terminated);
    assert_eq!(admission::admit(pool).await.unwrap(), 1);
    drop(disconnected);
    let body = tokio::time::timeout(Duration::from_secs(5), stream_body)
        .await
        .expect("stream should finish after admission")
        .unwrap();
    let states: Vec<serde_json::Value> = body
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|data| serde_json::from_str(data).unwrap())
        .collect();
    assert_eq!(states.first().unwrap()["state"], "WAITING");
    assert_eq!(states.last().unwrap()["state"], "ADMITTED");

    listener.abort();
    let _ = listener.await;
    listener_pool.close().await;
    f.clean().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires PostgreSQL"]
async fn released_seats_respect_waitlist_priority_and_group_atomicity() {
    let f = Fixture::new(2, 120).await;
    let owner = Uuid::new_v4();
    let occupied = f
        .service
        .hold(owner, "occupied", f.request(0, 2, 1))
        .await
        .unwrap();
    let head = f
        .service
        .join_waitlist(f.owner, "first", f.request(0, 2, 2), None, false)
        .await
        .unwrap();
    assert_eq!(
        head.id,
        f.service
            .join_waitlist(f.owner, "first", f.request(0, 2, 2), None, false)
            .await
            .unwrap()
            .id
    );
    let tail = f
        .service
        .join_waitlist(owner, "second", f.request(1, 2, 1), None, false)
        .await
        .unwrap();
    f.service.promote_waiters().await.unwrap();
    assert_eq!(
        f.service
            .waitlist_status(f.owner, head.id)
            .await
            .unwrap()
            .state,
        "WAITING"
    );
    let disjoint = f
        .service
        .hold(owner, "other leg", f.request(2, 3, 1))
        .await
        .unwrap();
    f.service.cancel(owner, occupied.id).await.unwrap();
    assert!(matches!(
        f.service.hold(owner, "bypass", f.request(0, 1, 1)).await,
        Err(Error::Unavailable)
    ));
    let (a, b) = tokio::join!(f.service.promote_waiters(), f.service.promote_waiters());
    a.unwrap();
    b.unwrap();
    let offered = f.service.waitlist_status(f.owner, head.id).await.unwrap();
    let booking_id = offered.booking_id.unwrap();
    assert_eq!(
        f.service
            .get(f.owner, booking_id)
            .await
            .unwrap()
            .seat_numbers
            .len(),
        2
    );
    assert!(matches!(
        f.service.withdraw(f.owner, head.id).await,
        Err(Error::TransitionConflict)
    ));
    assert_eq!(
        f.service.withdraw(owner, tail.id).await.unwrap().state,
        "CANCELLED"
    );
    f.service.cancel(f.owner, booking_id).await.unwrap();
    f.service.promote_waiters().await.unwrap();
    assert_eq!(
        f.service
            .waitlist_status(owner, tail.id)
            .await
            .unwrap()
            .state,
        "CANCELLED"
    );
    assert_eq!(
        f.service.get(owner, disjoint.id).await.unwrap().state,
        "HELD"
    );
    f.clean().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires PostgreSQL"]
async fn two_rac_places_per_berth_upgrade_paid_booking_once() {
    let f = Fixture::new(1, 120).await;
    let pool = f.service.pool();
    sqlx::query("INSERT INTO seats VALUES ($1,101,1,1),($1,102,1,2)")
        .bind(f.run)
        .execute(pool)
        .await
        .unwrap();
    let occupied = f
        .service
        .hold(f.owner, "ordinary", f.request(0, 3, 1))
        .await
        .unwrap();
    let mut entries = Vec::new();
    for _ in 0..3 {
        let owner = Uuid::new_v4();
        let entry = f
            .service
            .join_waitlist(owner, "queue", f.request(0, 3, 1), None, true)
            .await
            .unwrap();
        entries.push((owner, entry.id));
    }
    for _ in 0..3 {
        f.service.promote_waiters().await.unwrap();
    }
    let mut ids = Vec::new();
    for (index, (owner, entry)) in entries.iter().enumerate() {
        let current = f.service.waitlist_status(*owner, *entry).await.unwrap();
        if index == 2 {
            assert_eq!(current.state, "WAITING");
            continue;
        }
        let id = current.booking_id.unwrap();
        let booking = f.service.get(*owner, id).await.unwrap();
        assert!(booking.shared_berth);
        assert_eq!(booking.rac_places[0]["berth"], 1);
        let attempt = f.service.checkout(*owner, id).await.unwrap();
        f.service.payment_tick(&f.payments(false)).await.unwrap();
        ids.push((id, attempt.attempt_id, booking.seat_numbers[0]));
    }
    assert_ne!(ids[0].2, ids[1].2);
    f.service.cancel(f.owner, occupied.id).await.unwrap();
    assert!(matches!(
        f.service.hold(f.owner, "skip", f.request(0, 3, 1)).await,
        Err(Error::Unavailable)
    ));
    let (a, b) = tokio::join!(f.service.promote_waiters(), f.service.promote_waiters());
    a.unwrap();
    b.unwrap();
    let upgraded = f.service.get(entries[0].0, ids[0].0).await.unwrap();
    assert_eq!(upgraded.state, "CONFIRMED");
    assert!(!upgraded.shared_berth);
    assert_eq!(upgraded.seat_numbers, vec![1]);
    assert_eq!(upgraded.rac_places, serde_json::json!([]));
    assert!(
        f.service
            .get(entries[1].0, ids[1].0)
            .await
            .unwrap()
            .shared_berth
    );
    let attempt = f.service.checkout(entries[0].0, upgraded.id).await.unwrap();
    assert_eq!(attempt.attempt_id, ids[0].1);
    assert_eq!(attempt.state, "PAID");
    assert_eq!(f.count("mock_charges").await, 2);
    let upgrades: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM outbox_events WHERE booking_id=$1 AND event_type='RacUpgraded'",
    )
    .bind(upgraded.id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(upgrades, 1);
    f.service.promote_waiters().await.unwrap();
    assert!(
        f.service
            .waitlist_status(entries[2].0, entries[2].1)
            .await
            .unwrap()
            .booking_id
            .is_some()
    );
    f.service.cancel(entries[0].0, upgraded.id).await.unwrap();
    f.service.payment_tick(&f.payments(false)).await.unwrap();
    assert_eq!(
        f.service
            .checkout(entries[0].0, upgraded.id)
            .await
            .unwrap()
            .state,
        "REFUNDED"
    );
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn scheduled_sale_accepts_joins_before_opening_and_grants_afterward() {
    let f = Fixture::new(1, 120).await;
    let pool = f.service.pool();
    let later = chrono::Utc::now() + chrono::Duration::minutes(5);
    railway_api::admission::configure(pool, f.run, 1, 10, Some(later))
        .await
        .unwrap();
    let joined = railway_api::admission::join(pool, f.run, f.owner)
        .await
        .unwrap();
    assert_eq!(joined.state, "WAITING");
    assert_eq!(
        joined.opens_at.unwrap().timestamp_millis(),
        later.timestamp_millis()
    );
    assert_eq!(railway_api::admission::admit(pool).await.unwrap(), 0);
    let earlier = chrono::Utc::now() - chrono::Duration::minutes(1);
    railway_api::admission::configure(pool, f.run, 1, 10, Some(earlier))
        .await
        .unwrap();
    sqlx::query("UPDATE admission_clock SET grant_window=0")
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(railway_api::admission::admit(pool).await.unwrap(), 1);
    let current = railway_api::admission::status(pool, f.run, f.owner)
        .await
        .unwrap();
    assert_eq!(joined.ticket, current.ticket);
    assert!(current.grant.is_some());
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn closing_queue_pool_preserves_booking_reads() {
    let f = Fixture::new(1, 120).await;
    let pool = f.service.pool();
    let booking = f
        .service
        .hold(f.owner, "pool-isolation", f.request(0, 2, 1))
        .await
        .unwrap();
    let token = railway_api::sessions::issue(pool, f.owner).await.unwrap();
    let queue_pool = PgPoolOptions::new()
        .connect_lazy(&std::env::var("DATABASE_URL").unwrap())
        .unwrap();
    queue_pool.close().await;
    let app = http::router(
        f.service.clone(),
        None,
        Default::default(),
        queue_pool,
        None,
    );
    let get = |path: String| {
        Request::get(path)
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap()
    };

    let status = app
        .clone()
        .oneshot(get(format!("/v1/runs/{}/queue", f.run)))
        .await
        .unwrap()
        .status();
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let status = app
        .oneshot(get(format!("/v1/bookings/{}", booking.id)))
        .await
        .unwrap()
        .status();
    assert_eq!(status, StatusCode::OK);
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn verified_identity_issues_sessions_for_one_stable_owner() {
    let f = Fixture::new(1, 120).await;
    let pool = f.service.pool();
    let issuer_a = "https://issuer-a.example";
    let issuer_b = "https://issuer-b.example";
    let login = railway_api::sessions::issue_for_external_identity;
    let (first, same, other) = tokio::join!(
        login(pool, issuer_a, "account"),
        login(pool, issuer_a, "account"),
        login(pool, issuer_b, "account"),
    );
    let (owner, session) = first.unwrap();
    let (same_owner, same_session) = same.unwrap();
    let (other_owner, _) = other.unwrap();
    assert_eq!(owner, same_owner);
    assert_ne!(owner, other_owner);
    assert_ne!(session, same_session);
    for token in [session, same_session] {
        assert_eq!(
            railway_api::sessions::authenticate(pool, &token)
                .await
                .unwrap()
                .unwrap()
                .0,
            owner
        );
    }
    assert_eq!(f.count("external_identities").await, 2);
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn unknown_charge_survives_expiry_and_lost_refund_response() {
    use railway_api::payment_provider::{Observation, ProviderError};
    use std::sync::atomic::{AtomicBool, Ordering};

    struct LostResponses {
        ledger: MockProvider,
        recovery_visible: AtomicBool,
        currency_valid: AtomicBool,
    }

    impl PaymentProvider for LostResponses {
        async fn capture(&self, order: PaymentOrder) -> Result<(), ProviderError> {
            self.ledger.capture(order).await?;
            Err(ProviderError::Unavailable)
        }

        async fn observe(&self, attempt: Uuid) -> Result<Option<Observation>, ProviderError> {
            if self.recovery_visible.load(Ordering::Relaxed) {
                let mut observation = self.ledger.observe(attempt).await?;
                if let Some(found) = &mut observation
                    && !self.currency_valid.load(Ordering::Relaxed)
                {
                    found.currency = *b"USD";
                }
                Ok(observation)
            } else {
                Ok(None)
            }
        }

        async fn refund(&self, order: PaymentOrder, refund: i64) -> Result<(), ProviderError> {
            self.ledger.refund(order, refund).await?;
            Err(ProviderError::Unavailable)
        }
    }

    let f = Fixture::new(1, 120).await;
    let provider = LostResponses {
        ledger: f.payments(false),
        recovery_visible: false.into(),
        currency_valid: false.into(),
    };
    let initial = f
        .service
        .hold(f.owner, "before", f.request(0, 2, 1))
        .await
        .unwrap();
    let attempt = f.service.checkout(f.owner, initial.id).await.unwrap();
    f.service.payment_tick(&provider).await.unwrap();
    let recorded: bool = sqlx::query_scalar(
        "SELECT charge_started_at IS NOT NULL AND retry_after>clock_timestamp()
         FROM payments WHERE attempt_id=$1",
    )
    .bind(attempt.attempt_id)
    .fetch_one(f.service.pool())
    .await
    .unwrap();
    assert!(recorded);

    f.force_due(initial.id).await;
    f.service.expire_due().await.unwrap();
    let rival = f
        .service
        .hold(f.owner, "after", f.request(0, 2, 1))
        .await
        .unwrap();
    let retry = || {
        sqlx::query("UPDATE payments SET retry_after=now() WHERE attempt_id=$1")
            .bind(attempt.attempt_id)
            .execute(f.service.pool())
    };

    retry().await.unwrap();
    f.service.payment_tick(&provider).await.unwrap();
    assert_eq!(
        f.service.checkout(f.owner, initial.id).await.unwrap().state,
        "PENDING"
    );
    provider.recovery_visible.store(true, Ordering::Relaxed);
    retry().await.unwrap();
    f.service.payment_tick(&provider).await.unwrap();
    assert_eq!(
        f.service.checkout(f.owner, initial.id).await.unwrap().state,
        "PENDING"
    );
    sqlx::query("UPDATE payments SET created_at=now()-interval '6 minutes',retry_after=now() WHERE attempt_id=$1")
        .bind(attempt.attempt_id)
        .execute(f.service.pool())
        .await
        .unwrap();
    f.service.payment_tick(&provider).await.unwrap();
    assert_eq!(
        f.service.checkout(f.owner, initial.id).await.unwrap().state,
        "REVIEW_REQUIRED"
    );
    provider.currency_valid.store(true, Ordering::Relaxed);
    retry().await.unwrap();
    f.service.payment_tick(&provider).await.unwrap();
    assert_eq!(
        f.service.checkout(f.owner, initial.id).await.unwrap().state,
        "REFUND_PENDING"
    );
    f.service.payment_tick(&provider).await.unwrap();
    retry().await.unwrap();
    f.service.payment_tick(&provider).await.unwrap();
    assert_eq!(
        f.service.checkout(f.owner, initial.id).await.unwrap().state,
        "REFUNDED"
    );
    assert_eq!(
        f.service.get(f.owner, rival.id).await.unwrap().state,
        "HELD"
    );
    assert_eq!(f.count("mock_charges").await, 1);
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn tatkal_opening_class_and_chart_release_preserve_claims_and_general_fifo() {
    use railway_api::quota::{self, Quota, TravelClass};
    let f = Fixture::new(1, 120).await;
    let pool = f.service.pool();
    sqlx::query(
        "INSERT INTO seats(run_id,seat_no,travel_class) VALUES ($1,2,'3A'),($1,3,'3A'),($1,4,'3A')",
    )
    .bind(f.run)
    .execute(pool)
    .await
    .unwrap();
    let opening = quota::configure(pool, f.run, TravelClass::ThreeTierAc, 1, 3, &[2, 3])
        .await
        .unwrap();
    assert_eq!(opening.to_rfc3339(), "2029-12-31T04:30:00+00:00");
    let general = HoldRequest {
        travel_class: TravelClass::ThreeTierAc,
        ..f.request(1, 3, 1)
    };
    let tatkal = HoldRequest {
        quota: Quota::Tatkal,
        ..general.clone()
    };
    let availability = |class: &'static str, quota: &'static str| {
        let app = railway_api::availability::router(pool.clone(), None);
        let path = format!(
            "/v1/runs/{}/availability?from_stop=1&to_stop=3&class={class}&quota={quota}",
            f.run
        );
        async move {
            let response = app
                .oneshot(Request::get(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let body = to_bytes(response.into_body(), 4096).await.unwrap();
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["available_seats"]
                .as_i64()
                .unwrap()
        }
    };
    assert_eq!(availability("3A", "GENERAL").await, 1);
    assert_eq!(availability("3A", "TATKAL").await, 0);
    assert!(matches!(
        f.service.hold(f.owner, "preopen", tatkal.clone()).await,
        Err(Error::QuotaClosed)
    ));
    let general_booking = f
        .service
        .hold(f.owner, "regular", general.clone())
        .await
        .unwrap();
    assert_eq!(general_booking.seat_numbers, vec![4]);
    assert!(matches!(
        f.service
            .hold(f.owner, "cannot use reserved", general.clone())
            .await,
        Err(Error::Unavailable)
    ));
    sqlx::query("UPDATE tatkal_pools SET opens_at=now()-interval '1 second' WHERE run_id=$1")
        .bind(f.run)
        .execute(pool)
        .await
        .unwrap();
    assert!(matches!(
        f.service
            .hold(f.owner, "no eligibility", tatkal.clone())
            .await,
        Err(Error::QuotaIneligible)
    ));
    quota::allow(pool, f.owner).await.unwrap();
    assert_eq!(availability("3A", "TATKAL").await, 2);
    assert_eq!(availability("SL", "GENERAL").await, 1);
    let wrong_segment = HoldRequest {
        from_stop: 0,
        ..tatkal.clone()
    };
    assert!(matches!(
        f.service
            .hold(f.owner, "wrong segment", wrong_segment)
            .await,
        Err(Error::QuotaClosed)
    ));
    let reserved = f
        .service
        .hold(f.owner, "reserved", tatkal.clone())
        .await
        .unwrap();
    assert_eq!(reserved.seat_numbers, vec![2]);
    let connection = f
        .service
        .hold(
            f.owner,
            "reserved replay",
            HoldRequest {
                to_stop: 2,
                ..tatkal.clone()
            },
        )
        .await
        .unwrap();
    assert_eq!(connection.seat_numbers, vec![3]);
    let general_waiter = Uuid::new_v4();
    let waiting = f
        .service
        .join_waitlist(general_waiter, "first", general.clone(), None, false)
        .await
        .unwrap();
    let tatkal_waiter = f
        .service
        .join_waitlist(f.owner, "tatkal waits", tatkal.clone(), None, false)
        .await
        .unwrap();
    assert!(matches!(
        f.service
            .join_waitlist(
                f.owner,
                "two more",
                HoldRequest {
                    passengers: 2,
                    ..tatkal.clone()
                },
                None,
                false,
            )
            .await,
        Err(Error::QuotaWaitlistFull)
    ));
    f.service.cancel(f.owner, connection.id).await.unwrap();
    quota::chart(pool, f.run, TravelClass::ThreeTierAc)
        .await
        .unwrap();
    assert_eq!(availability("3A", "TATKAL").await, 0);
    assert_eq!(availability("3A", "GENERAL").await, 1);
    quota::chart(pool, f.run, TravelClass::ThreeTierAc)
        .await
        .unwrap();
    assert_eq!(
        f.service
            .waitlist_status(f.owner, tatkal_waiter.id)
            .await
            .unwrap()
            .state,
        "CANCELLED"
    );
    assert!(matches!(
        f.service.hold(f.owner, "after chart", tatkal.clone()).await,
        Err(Error::QuotaClosed)
    ));
    assert!(matches!(
        f.service
            .hold(f.owner, "cannot skip general wait", general.clone())
            .await,
        Err(Error::Unavailable)
    ));
    f.service.promote_waiters().await.unwrap();
    let offer = f
        .service
        .waitlist_status(general_waiter, waiting.id)
        .await
        .unwrap();
    let offered = f
        .service
        .get(general_waiter, offer.booking_id.unwrap())
        .await
        .unwrap();
    assert_eq!(offered.seat_numbers, vec![3]);
    assert_eq!(
        f.service
            .hold(f.owner, "reserved", tatkal)
            .await
            .unwrap()
            .id,
        reserved.id
    );
    assert_eq!(
        f.service.get(f.owner, reserved.id).await.unwrap().state,
        "HELD"
    );
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM seat_segment_claims WHERE booking_id=$1")
            .bind(reserved.id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(count, 2);
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn boarding_stop_cutoff_covers_holds_waitlists_and_existing_checkout() {
    let f = Fixture::new(3, 120).await;
    let pool = f.service.pool();
    let legacy = Uuid::new_v4();
    sqlx::query("INSERT INTO train_runs VALUES($1,'OLD',CURRENT_DATE-7,4)")
        .bind(legacy)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO seats(run_id,seat_no) VALUES($1,1)")
        .bind(legacy)
        .execute(pool)
        .await
        .unwrap();
    let past = HoldRequest {
        run_id: legacy,
        ..f.request(0, 3, 1)
    };
    assert!(matches!(
        f.service.hold(f.owner, "past-legacy", past).await,
        Err(Error::BookingClosed)
    ));
    sqlx::query(
        "INSERT INTO run_stops(run_id,stop_index,station_code,departure_at) VALUES
        ($1,0,'START',now()-interval '1 day'),($1,1,'NIGHT',now()+interval '1 minute')",
    )
    .bind(f.run)
    .execute(pool)
    .await
    .unwrap();
    assert!(matches!(
        f.service
            .hold(f.owner, "departed", f.request(0, 3, 1))
            .await,
        Err(Error::BookingClosed)
    ));
    assert!(matches!(
        f.service
            .join_waitlist(f.owner, "departed", f.request(0, 3, 1), None, false)
            .await,
        Err(Error::BookingClosed)
    ));
    let held = f
        .service
        .hold(f.owner, "overnight", f.request(1, 3, 1))
        .await
        .unwrap();
    let deadline: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT departure_at FROM run_stops WHERE run_id=$1 AND stop_index=1")
            .bind(f.run)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(held.expires_at, deadline);
    sqlx::query(
        "UPDATE run_stops SET departure_at=clock_timestamp() WHERE run_id=$1 AND stop_index=1",
    )
    .bind(f.run)
    .execute(pool)
    .await
    .unwrap();
    assert!(matches!(
        f.service.checkout(f.owner, held.id).await,
        Err(Error::TransitionConflict)
    ));
    assert_eq!(
        f.service
            .hold(f.owner, "overnight", f.request(1, 3, 1))
            .await
            .unwrap()
            .id,
        held.id
    );
    assert_eq!(f.service.expire_due().await.unwrap(), 1);
    assert_eq!(f.count("seat_segment_claims").await, 0);
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn dispatch_respects_tatkal_scope_and_preserves_the_later_class_ticket() {
    use railway_api::{
        admission,
        quota::{self, Quota, TravelClass},
    };
    let f = Fixture::new(1, 120).await;
    let pool = f.service.pool();
    let ac_owner = Uuid::new_v4();
    sqlx::query("INSERT INTO seats(run_id,seat_no,travel_class) VALUES($1,2,'3A')")
        .bind(f.run)
        .execute(pool)
        .await
        .unwrap();
    quota::configure(pool, f.run, TravelClass::SL, 0, 3, &[1])
        .await
        .unwrap();
    quota::configure(pool, f.run, TravelClass::ThreeTierAc, 0, 3, &[2])
        .await
        .unwrap();
    for owner in [f.owner, ac_owner] {
        quota::allow(pool, owner).await.unwrap();
    }
    sqlx::query(
        "UPDATE tatkal_pools SET opens_at=CASE WHEN travel_class='3A'
                    THEN now()-interval '1 minute' ELSE now()+interval '1 minute' END",
    )
    .execute(pool)
    .await
    .unwrap();
    admission::enable(pool, f.run, 1, 10).await.unwrap();

    let token = railway_api::sessions::issue(pool, f.owner).await.unwrap();
    let app = http::router(
        f.service.clone(),
        None,
        Default::default(),
        pool.clone(),
        None,
    );
    let response = app
        .oneshot(
            Request::post(format!("/v1/runs/{}/queue?class=SL&quota=TATKAL", f.run))
                .header("Authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let original: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(original["state"], "WAITING");
    assert_eq!(original["quota"], "TATKAL");
    let ac = admission::Scope {
        travel_class: Some(TravelClass::ThreeTierAc),
        quota: Some(Quota::Tatkal),
    };
    let ac_ticket = admission::join_in_scope(pool, f.run, ac_owner, None, ac)
        .await
        .unwrap();
    assert!(original["ticket"].as_i64().unwrap() < ac_ticket.ticket);
    assert_eq!(admission::admit(pool).await.unwrap(), 1);
    let ac_grant = admission::status(pool, f.run, ac_owner).await.unwrap();
    assert_eq!(ac_grant.state, "ADMITTED");
    assert!(matches!(
        f.service
            .hold_with_grant(
                ac_owner,
                "wrong-scope",
                f.request(0, 3, 1),
                ac_grant.grant.as_deref()
            )
            .await,
        Err(Error::AdmissionRequired)
    ));
    assert_eq!(
        admission::status(pool, f.run, f.owner).await.unwrap().state,
        "WAITING"
    );

    sqlx::query(
        "UPDATE tatkal_pools SET opens_at=now()-interval '1 minute' WHERE travel_class='SL'",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("UPDATE admission_clock SET grant_window=0")
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(admission::admit(pool).await.unwrap(), 1);
    let sleeper = admission::status(pool, f.run, f.owner).await.unwrap();
    assert_eq!(sleeper.state, "ADMITTED");
    assert_eq!(sleeper.ticket, original["ticket"].as_i64().unwrap());
    let request = HoldRequest {
        quota: Quota::Tatkal,
        ..f.request(0, 3, 1)
    };
    assert!(
        f.service
            .hold_with_grant(f.owner, "sleeper", request, sleeper.grant.as_deref())
            .await
            .is_ok()
    );
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn overdue_payment_enters_review_and_definitive_mock_closure_fences_capture() {
    use railway_api::payment_provider::{Observation, Outcome, ProviderError};

    struct Uncertain;
    impl PaymentProvider for Uncertain {
        async fn observe(&self, _: Uuid) -> Result<Option<Observation>, ProviderError> {
            Ok(None)
        }
        async fn capture(&self, _: PaymentOrder) -> Result<(), ProviderError> {
            panic!("expired hold")
        }
        async fn refund(&self, _: PaymentOrder, _: i64) -> Result<(), ProviderError> {
            panic!("no capture")
        }
    }

    let f = Fixture::new(1, 120).await;
    let booking = f
        .service
        .hold(f.owner, "crash", f.request(0, 2, 1))
        .await
        .unwrap();
    let payment = f.service.checkout(f.owner, booking.id).await.unwrap();
    let order = PaymentOrder {
        attempt_id: payment.attempt_id,
        amount_minor: payment.amount_minor,
        currency: CURRENCY,
    };
    sqlx::query("UPDATE payments SET created_at=now()-interval '6 minutes',charge_started_at=now()-interval '6 minutes'")
        .execute(f.service.pool()).await.unwrap();
    f.force_due(booking.id).await;
    f.service.expire_due().await.unwrap();
    f.service.payment_tick(&Uncertain).await.unwrap();
    assert_eq!(
        f.service.checkout(f.owner, booking.id).await.unwrap().state,
        "REVIEW_REQUIRED"
    );

    sqlx::query("UPDATE payments SET retry_after=now()")
        .execute(f.service.pool())
        .await
        .unwrap();
    let provider = f.payments(false);
    f.service.payment_tick(&provider).await.unwrap();
    assert_eq!(
        f.service.checkout(f.owner, booking.id).await.unwrap().state,
        "FAILED"
    );
    provider.capture(order).await.unwrap();
    assert!(
        provider
            .observe(order.attempt_id)
            .await
            .unwrap()
            .unwrap()
            .outcome
            == Outcome::Declined
    );
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn confirmed_cancellation_closes_at_boarding_but_earlier_cancellation_replays() {
    let f = Fixture::new(2, 120).await;
    let pool = f.service.pool();
    let request = f.request(1, 3, 1);
    let cancelled = f
        .service
        .hold(f.owner, "early", request.clone())
        .await
        .unwrap();
    let paid = f.service.hold(f.owner, "late", request).await.unwrap();
    for id in [cancelled.id, paid.id] {
        f.service.checkout(f.owner, id).await.unwrap();
    }
    f.service.payment_tick(&f.payments(false)).await.unwrap();
    assert_eq!(
        f.service.cancel(f.owner, cancelled.id).await.unwrap().state,
        "CANCELLED"
    );
    sqlx::query(
        "INSERT INTO run_stops(run_id,stop_index,station_code,departure_at)
                 VALUES($1,1,'BOARD',clock_timestamp())",
    )
    .bind(f.run)
    .execute(pool)
    .await
    .unwrap();
    assert!(matches!(
        f.service.cancel(f.owner, paid.id).await,
        Err(Error::CancellationClosed)
    ));
    assert_eq!(
        f.service.cancel(f.owner, cancelled.id).await.unwrap().state,
        "CANCELLED"
    );
    f.service.payment_tick(&f.payments(false)).await.unwrap();
    assert_eq!(
        f.service
            .checkout(f.owner, cancelled.id)
            .await
            .unwrap()
            .state,
        "REFUNDED"
    );
    assert_eq!(
        f.service.checkout(f.owner, paid.id).await.unwrap().state,
        "PAID"
    );
    assert_eq!(f.count("seat_segment_claims").await, 2);
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn departed_queue_restores_admission_budget_for_overnight_boarding() {
    use railway_api::admission;
    let f = Fixture::new(1, 120).await;
    let pool = f.service.pool();
    let closed = Uuid::new_v4();
    sqlx::query("INSERT INTO train_runs VALUES($1,'OLD',current_date-2,2)")
        .bind(closed)
        .execute(pool)
        .await
        .unwrap();
    admission::enable(pool, closed, 2, 100).await.unwrap();
    admission::enable(pool, f.run, 2, 100).await.unwrap();
    sqlx::query("UPDATE admission_clock SET global_limit=1")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO queue_entries(run_id,owner_id) VALUES($1,$2)")
        .bind(closed)
        .bind(f.owner)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO run_stops(run_id,stop_index,station_code,departure_at) VALUES
        ($1,0,'ORIGIN',now()-interval '6 hours'),($1,1,'BOARD',now()+interval '1 hour'),
        ($1,2,'LATER',now()+interval '2 hours'),($1,3,'FINAL',now()+interval '4 hours')",
    )
    .bind(f.run)
    .execute(pool)
    .await
    .unwrap();
    assert!(matches!(
        admission::join(pool, closed, Uuid::new_v4()).await,
        Err(Error::BookingClosed)
    ));
    assert_eq!(
        admission::status(pool, closed, f.owner)
            .await
            .unwrap()
            .state,
        "CLOSED"
    );
    admission::join(pool, f.run, f.owner).await.unwrap();
    assert_eq!(admission::admit(pool).await.unwrap(), 1);
    assert_eq!(
        admission::status(pool, f.run, f.owner).await.unwrap().state,
        "ADMITTED"
    );

    sqlx::query(
        "UPDATE run_stops SET departure_at=now()-interval '1 minute'
        WHERE run_id=$1 AND stop_index IN (1,2)",
    )
    .bind(f.run)
    .execute(pool)
    .await
    .unwrap();
    assert_eq!(
        admission::status(pool, f.run, f.owner).await.unwrap().state,
        "CLOSED"
    );
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn expired_tatkal_waiter_frees_capacity_for_downstream_boarding() {
    use railway_api::quota::{self, Quota, TravelClass};
    let f = Fixture::new(1, 120).await;
    let pool = f.service.pool();
    quota::configure(pool, f.run, TravelClass::SL, 0, 3, &[1])
        .await
        .unwrap();
    sqlx::query("UPDATE tatkal_pools SET opens_at=now()-interval '1 hour' WHERE run_id=$1")
        .bind(f.run)
        .execute(pool)
        .await
        .unwrap();
    let next = Uuid::new_v4();
    quota::allow(pool, f.owner).await.unwrap();
    quota::allow(pool, next).await.unwrap();
    let first = HoldRequest {
        quota: Quota::Tatkal,
        ..f.request(0, 3, 1)
    };
    let expired = f
        .service
        .join_waitlist(f.owner, "wait", first.clone(), None, false)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO run_stops(run_id,stop_index,station_code,departure_at)
        VALUES($1,0,'ORIGIN',now()-interval '1 minute'),($1,1,'BOARD',now()+interval '1 hour')",
    )
    .bind(f.run)
    .execute(pool)
    .await
    .unwrap();
    assert_eq!(
        f.service
            .waitlist_status(f.owner, expired.id)
            .await
            .unwrap()
            .state,
        "EXPIRED"
    );
    assert_eq!(
        f.service
            .join_waitlist(f.owner, "wait", first, None, false)
            .await
            .unwrap()
            .state,
        "EXPIRED"
    );

    let request = HoldRequest {
        quota: Quota::Tatkal,
        ..f.request(1, 3, 1)
    };
    let downstream = f
        .service
        .join_waitlist(next, "next", request, None, false)
        .await
        .unwrap();
    f.service.promote_waiters().await.unwrap();
    assert_eq!(
        f.service
            .waitlist_status(next, downstream.id)
            .await
            .unwrap()
            .state,
        "OFFERED"
    );
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn worker_closes_expired_undispatched_checkout_without_looking_up_provider() {
    use railway_api::payment_provider::{Observation, ProviderError};
    struct Offline;
    impl PaymentProvider for Offline {
        async fn observe(&self, _: Uuid) -> Result<Option<Observation>, ProviderError> {
            panic!("the provider must never receive this attempt")
        }
        async fn capture(&self, _: PaymentOrder) -> Result<(), ProviderError> {
            panic!("the hold has expired")
        }
        async fn refund(&self, _: PaymentOrder, _: i64) -> Result<(), ProviderError> {
            panic!("no capture to refund")
        }
    }
    let f = Fixture::new(1, 120).await;
    let booking = f
        .service
        .hold(f.owner, "undispatched", f.request(0, 2, 1))
        .await
        .unwrap();
    f.service.checkout(f.owner, booking.id).await.unwrap();
    f.force_due(booking.id).await;
    f.service.payment_tick(&Offline).await.unwrap();
    assert_eq!(
        f.service.checkout(f.owner, booking.id).await.unwrap().state,
        "FAILED"
    );
    assert_eq!(f.service.expire_due().await.unwrap(), 1);
    assert_eq!(f.count("seat_segment_claims").await, 0);
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn payment_replicas_lease_distinct_attempts_and_healthy_work_bypasses_slow_lookup() {
    use railway_api::payment_provider::{Observation, ProviderError};
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct MixedProvider {
        ledger: MockProvider,
        slow: Uuid,
        calls: AtomicUsize,
        entered: tokio::sync::Notify,
        resume: tokio::sync::Notify,
    }
    impl PaymentProvider for MixedProvider {
        async fn observe(&self, attempt: Uuid) -> Result<Option<Observation>, ProviderError> {
            if attempt == self.slow {
                self.calls.fetch_add(1, Ordering::Relaxed);
                self.entered.notify_one();
                self.resume.notified().await;
                return Err(ProviderError::Unavailable);
            }
            self.ledger.observe(attempt).await
        }
        async fn capture(&self, order: PaymentOrder) -> Result<(), ProviderError> {
            self.ledger.capture(order).await
        }
        async fn refund(&self, order: PaymentOrder, refund: i64) -> Result<(), ProviderError> {
            self.ledger.refund(order, refund).await
        }
    }

    let f = Fixture::new(2, 120).await;
    let slow = f
        .service
        .hold(f.owner, "slow", f.request(0, 2, 1))
        .await
        .unwrap();
    let healthy = f
        .service
        .hold(f.owner, "healthy", f.request(0, 2, 1))
        .await
        .unwrap();
    let attempt = f.service.checkout(f.owner, slow.id).await.unwrap();
    f.service.checkout(f.owner, healthy.id).await.unwrap();
    let provider = MixedProvider {
        ledger: f.payments(false),
        slow: attempt.attempt_id,
        calls: 0.into(),
        entered: Default::default(),
        resume: Default::default(),
    };
    let worker = f.service.payment_tick(&provider);
    let observer = async {
        provider.entered.notified().await;
        assert_eq!(f.service.payment_tick(&provider).await.unwrap(), 0);
        loop {
            if f.service.get(f.owner, healthy.id).await.unwrap().state == "CONFIRMED" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(provider.calls.load(Ordering::Relaxed), 1);
        provider.resume.notify_one();
    };
    tokio::time::timeout(Duration::from_secs(4), async {
        let (result, ()) = tokio::join!(worker, observer);
        assert_eq!(result.unwrap(), 2);
    })
    .await
    .unwrap();

    // A claimed attempt whose worker has disappeared can be claimed after expiry.
    sqlx::query(
        "UPDATE payments SET lease_token=$1,lease_until=now()-interval '1 second',retry_after=now()
                 WHERE attempt_id=$2",
    )
    .bind(Uuid::new_v4())
    .bind(attempt.attempt_id)
    .execute(f.service.pool())
    .await
    .unwrap();
    assert_eq!(f.service.payment_tick(&f.payments(false)).await.unwrap(), 1);
    assert_eq!(
        f.service.get(f.owner, slow.id).await.unwrap().state,
        "CONFIRMED"
    );
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn scrape_reports_durable_backlog_and_clears_after_processing() {
    let f = Fixture::new(1, 120).await;
    let booked = f
        .service
        .hold(f.owner, "metrics", f.request(0, 2, 1))
        .await
        .unwrap();
    f.service.checkout(f.owner, booked.id).await.unwrap();
    let pool = f.service.pool();
    sqlx::raw_sql(
        "UPDATE bookings SET expires_at=now()-interval '60 seconds';
         UPDATE payments SET retry_after=now()-interval '60 seconds';
         UPDATE outbox_events SET created_at=now()-interval '60 seconds';",
    )
    .execute(pool)
    .await
    .unwrap();
    let scrape = || async {
        railway_api::metrics::refresh_work_backlog(pool)
            .await
            .unwrap();
        let response = railway_api::metrics::instrument(axum::Router::new())
            .oneshot(Request::get("/metrics").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let bytes = to_bytes(response.into_body(), 16384).await.unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    };
    let before = scrape().await;
    for work in ["hold_expiry", "payment", "outbox"] {
        let prefix = format!("railway_work_backlog_age_seconds{{work=\"{work}\"}} ");
        let age: f64 = before
            .lines()
            .find_map(|line| line.strip_prefix(&prefix))
            .unwrap()
            .parse()
            .unwrap();
        assert!(age >= 60.0, "{work}: {age}");
    }
    assert!(before.contains("railway_work_backlog_sample_timestamp_seconds "));
    f.service.expire_due().await.unwrap();
    sqlx::query("UPDATE outbox_events SET published_at=now()")
        .execute(pool)
        .await
        .unwrap();
    let after = scrape().await;
    for work in ["hold_expiry", "payment", "outbox"] {
        let line = format!("railway_work_backlog_age_seconds{{work=\"{work}\"}} 0");
        assert!(after.lines().any(|sample| sample == line), "{after}");
    }
    // A review in backoff has no overdue work, but still needs an operator.
    sqlx::query("UPDATE payments SET state='REVIEW_REQUIRED',charge_started_at=now(),retry_after=now()+interval '1 minute'")
        .execute(pool).await.unwrap();
    let review = scrape().await;
    assert!(review.contains("railway_payment_reviews_outstanding 1\n"));
    assert!(review.contains("railway_work_backlog_age_seconds{work=\"payment\"} 0\n"));
    for state in ["open", "half_open", "closed"] {
        assert!(review.contains(&format!(
            "railway_payment_circuit_transitions_total{{state=\"{state}\"}} "
        )));
    }
    sqlx::query("UPDATE payments SET state='FAILED'")
        .execute(pool)
        .await
        .unwrap();
    assert!(
        scrape()
            .await
            .contains("railway_payment_reviews_outstanding 0\n")
    );
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn generated_histories_match_independent_segment_model() {
    #[derive(Clone, Debug)]
    struct ModelBooking {
        id: Uuid,
        owner: Uuid,
        from: i32,
        to: i32,
        seats: Vec<i32>,
        passengers: i32,
        state: &'static str,
        paid: bool,
    }
    #[derive(Clone)]
    struct Command {
        owner: Uuid,
        key: String,
        from: i32,
        to: i32,
        passengers: i32,
        id: Uuid,
        seats: Vec<i32>,
    }

    // Small fixed PRNG keeps histories reproducible without a new dependency.
    fn next(state: &mut u64) -> u64 {
        *state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        *state
    }
    fn overlaps(a: &ModelBooking, from: i32, to: i32) -> bool {
        a.from < to && from < a.to && matches!(a.state, "HELD" | "CONFIRMED")
    }

    for seed in [7_u64, 19, 41, 2026] {
        let f = Fixture::new(2, 120).await;
        let owners = [f.owner, Uuid::new_v4()];
        let mut rng = seed;
        let mut model: Vec<ModelBooking> = Vec::new();
        let mut commands: Vec<Command> = Vec::new();
        let mut history: Vec<String> = Vec::new();

        // Seed each generated run with a group, a second owner, and one real checkout.
        let group = f
            .service
            .hold(owners[0], &format!("s{seed}-group"), f.request(0, 1, 2))
            .await
            .unwrap();
        assert_eq!(group.seat_numbers, [1, 2], "seed={seed} group prelude");
        model.push(ModelBooking {
            id: group.id,
            owner: owners[0],
            from: 0,
            to: 1,
            seats: vec![1, 2],
            passengers: 2,
            state: "HELD",
            paid: false,
        });
        commands.push(Command {
            owner: owners[0],
            key: format!("s{seed}-group"),
            from: 0,
            to: 1,
            passengers: 2,
            id: group.id,
            seats: vec![1, 2],
        });
        history.push(format!(
            "seed={seed} group hold(owner={}, route=0..1, seats=[1,2])",
            owners[0]
        ));
        let second = f
            .service
            .hold(
                owners[1],
                &format!("s{seed}-second-owner"),
                f.request(2, 3, 1),
            )
            .await
            .unwrap();
        assert_eq!(second.seat_numbers, [1]);
        model.push(ModelBooking {
            id: second.id,
            owner: owners[1],
            from: 2,
            to: 3,
            seats: vec![1],
            passengers: 1,
            state: "HELD",
            paid: false,
        });
        commands.push(Command {
            owner: owners[1],
            key: format!("s{seed}-second-owner"),
            from: 2,
            to: 3,
            passengers: 1,
            id: second.id,
            seats: vec![1],
        });
        history.push(format!("seed={seed} hold(owner={}, route=2..3)", owners[1]));
        let payment = f.service.checkout(owners[0], group.id).await.unwrap();
        assert_eq!(payment.amount_minor, 20_000);
        assert_eq!(f.service.payment_tick(&f.payments(false)).await.unwrap(), 1);
        model[0].state = "CONFIRMED";
        model[0].paid = true;
        history.push(format!("seed={seed} checkout+capture({})", group.id));

        for step in 0..48 {
            let choice = next(&mut rng) % 10;
            let label = format!("seed={seed} step={step} op={choice}");
            if choice < 6 {
                let replay = !commands.is_empty() && choice == 0;
                let (owner, key, from, to, passengers, prior) = if replay {
                    let index = (next(&mut rng) as usize) % commands.len();
                    let c = commands[index].clone();
                    (
                        c.owner,
                        c.key,
                        c.from,
                        c.to,
                        c.passengers,
                        Some((c.id, c.seats)),
                    )
                } else {
                    let owner = owners[(next(&mut rng) % 2) as usize];
                    let from = (next(&mut rng) % 3) as i32;
                    let to = from + 1 + (next(&mut rng) % (3 - from as u64)) as i32;
                    let passengers = if next(&mut rng).is_multiple_of(4) {
                        2
                    } else {
                        1
                    };
                    let key = format!("s{seed}-k{}", commands.len());
                    (owner, key, from, to, passengers, None)
                };
                let operation =
                    format!("hold(owner={owner}, key={key}, route={from}..{to}, n={passengers})");
                if let Some((id, seats)) = prior {
                    let got = f
                        .service
                        .hold(owner, &key, f.request(from, to, passengers))
                        .await
                        .unwrap_or_else(|e| {
                            panic!("{label}; history={history:?}; retry failed: {e:?}")
                        });
                    assert_eq!(
                        (got.id, got.seat_numbers),
                        (id, seats),
                        "{label}; history={history:?}"
                    );
                } else {
                    let available: Vec<i32> = (1..=2)
                        .filter(|seat| {
                            !model
                                .iter()
                                .any(|b| b.seats.contains(seat) && overlaps(b, from, to))
                        })
                        .collect();
                    let wanted: Vec<i32> =
                        available.into_iter().take(passengers as usize).collect();
                    let result = f
                        .service
                        .hold(owner, &key, f.request(from, to, passengers))
                        .await;
                    if wanted.len() == passengers as usize {
                        let got = result.unwrap_or_else(|e| {
                            panic!("{label}; history={history:?}; expected seats {wanted:?}: {e:?}")
                        });
                        assert_eq!(got.seat_numbers, wanted, "{label}; history={history:?}");
                        model.push(ModelBooking {
                            id: got.id,
                            owner,
                            from,
                            to,
                            seats: wanted.clone(),
                            passengers,
                            state: "HELD",
                            paid: false,
                        });
                        commands.push(Command {
                            owner,
                            key,
                            from,
                            to,
                            passengers,
                            id: got.id,
                            seats: wanted,
                        });
                    } else {
                        assert!(
                            matches!(result, Err(Error::Unavailable)),
                            "{label}; history={history:?}; result={result:?}"
                        );
                    }
                }
                history.push(format!("{label} {operation}"));
            } else if choice < 8 && !model.is_empty() {
                let index = (next(&mut rng) as usize) % model.len();
                let id = model[index].id;
                let owner = model[index].owner;
                if choice == 7 && model[index].state == "HELD" && !model[index].paid {
                    f.force_due(id).await;
                    f.service.expire_due().await.unwrap_or_else(|e| {
                        panic!("{label}; history={history:?}; expiry failed: {e:?}")
                    });
                    model[index].state = "EXPIRED";
                    history.push(format!("{label} expire({id})"));
                } else {
                    let got = f.service.cancel(owner, id).await.unwrap_or_else(|e| {
                        panic!("{label}; history={history:?}; cancel failed: {e:?}")
                    });
                    if model[index].state == "HELD" || model[index].state == "CONFIRMED" {
                        model[index].state = "CANCELLED";
                    }
                    assert_eq!(
                        got.state, model[index].state,
                        "{label}; history={history:?}"
                    );
                    history.push(format!("{label} cancel({id})"));
                }
            } else if !model.is_empty() {
                let index = (next(&mut rng) as usize) % model.len();
                if model[index].state == "HELD" && !model[index].paid {
                    let id = model[index].id;
                    let owner = model[index].owner;
                    if choice == 8 && !model.iter().any(|b| b.paid) {
                        let payment = f.service.checkout(owner, id).await.unwrap_or_else(|e| {
                            panic!("{label}; history={history:?}; checkout failed: {e:?}")
                        });
                        let worked = f
                            .service
                            .payment_tick(&f.payments(false))
                            .await
                            .unwrap_or_else(|e| {
                                panic!("{label}; history={history:?}; payment worker failed: {e:?}")
                            });
                        assert_eq!(worked, 1, "{label}; history={history:?}");
                        model[index].state = "CONFIRMED";
                        model[index].paid = true;
                        assert_eq!(
                            payment.amount_minor,
                            i64::from(model[index].passengers) * 10_000,
                            "{label}; history={history:?}"
                        );
                        history.push(format!("{label} checkout+capture({id})"));
                    } else {
                        let got = f.service.confirm(owner, id).await.unwrap_or_else(|e| {
                            panic!("{label}; history={history:?}; confirm failed: {e:?}")
                        });
                        model[index].state = "CONFIRMED";
                        assert_eq!(got.state, "CONFIRMED", "{label}; history={history:?}");
                        history.push(format!("{label} confirm({id})"));
                    }
                } else {
                    history.push(format!("{label} no-op(terminal booking)"));
                }
            } else {
                history.push(format!("{label} no-op(empty model)"));
            }

            // Compare client-visible state and the complete SQL occupancy set after every command.
            for expected in &model {
                let got = f
                    .service
                    .get(expected.owner, expected.id)
                    .await
                    .unwrap_or_else(|e| panic!("{label}; history={history:?}; get failed: {e:?}"));
                assert_eq!(got.state, expected.state, "{label}; history={history:?}");
                assert_eq!(
                    got.seat_numbers, expected.seats,
                    "{label}; history={history:?}"
                );
            }
            let actual: Vec<(Uuid, i32, i32)> = sqlx::query_as(
                "SELECT booking_id, seat_no, segment FROM seat_segment_claims ORDER BY booking_id, seat_no, segment",
            )
            .fetch_all(f.service.pool()).await.unwrap();
            let mut expected: Vec<(Uuid, i32, i32)> = model
                .iter()
                .filter(|b| matches!(b.state, "HELD" | "CONFIRMED"))
                .flat_map(|b| {
                    b.seats.iter().flat_map(move |seat| {
                        (b.from..b.to).map(move |segment| (b.id, *seat, segment))
                    })
                })
                .collect();
            expected.sort_unstable();
            assert_eq!(
                actual, expected,
                "{label}; history={history:?}; model={model:?}"
            );

            let payments: Vec<(Uuid, String, i64)> = sqlx::query_as(
                "SELECT booking_id,state,amount_minor FROM payments ORDER BY booking_id",
            )
            .fetch_all(f.service.pool())
            .await
            .unwrap();
            let mut expected_payments: Vec<(Uuid, String, i64)> = model
                .iter()
                .filter(|b| b.paid)
                .map(|b| {
                    let state = if b.state == "CANCELLED" {
                        "REFUND_PENDING"
                    } else {
                        "PAID"
                    };
                    (b.id, state.to_owned(), i64::from(b.passengers) * 10_000)
                })
                .collect();
            expected_payments.sort_unstable();
            assert_eq!(
                payments, expected_payments,
                "{label}; history={history:?}; model={model:?}"
            );
        }
        assert!(
            model.iter().any(|b| b.paid),
            "seed={seed} did not reach checkout"
        );
        assert!(
            model.iter().any(|b| b.passengers == 2),
            "seed={seed} did not allocate a group"
        );
        for owner in owners {
            assert!(
                model.iter().any(|b| b.owner == owner),
                "seed={seed} did not use owner {owner}"
            );
        }
        f.clean().await;
    }
}
