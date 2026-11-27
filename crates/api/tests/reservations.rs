//! Run explicitly against a test database. Each test uses and removes its own schema.
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use railway_api::{
    MIGRATOR, http,
    reservation::{Booking, Error, HoldRequest, Reservations},
};
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::{sync::Arc, time::Duration};
use tokio::{sync::Barrier, task::JoinSet};
use tower::ServiceExt;
use uuid::Uuid;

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
            service: Reservations::new(pool, hold_seconds).unwrap(),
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
        }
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
    let app = http::router(f.service.clone());
    let request = || {
        Request::builder()
            .method("POST")
            .uri("/v1/holds")
            .header("content-type", "application/json")
            .header("x-user-id", f.owner.to_string())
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
                .header("x-user-id", Uuid::new_v4().to_string())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    f.clean().await;
}
