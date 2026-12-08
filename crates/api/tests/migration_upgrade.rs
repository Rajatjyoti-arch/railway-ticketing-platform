//! Rehearse upgrading a populated 0014 database and verify the 0015 backfill.
use railway_api::{MIGRATOR, reservation::Reservations};
use sqlx::{migrate::Migrator, postgres::PgPoolOptions};
use std::{borrow::Cow, time::Duration};
use uuid::Uuid;

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn populated_schema_upgrades_from_0014() {
    let url =
        std::env::var("DATABASE_URL").expect("set DATABASE_URL to a disposable test database");
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .unwrap();
    let schema = format!("test_upgrade_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await
        .unwrap();
    let search_path = format!("SET search_path TO {schema}");
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .acquire_timeout(Duration::from_secs(10))
        .after_connect(move |connection, _| {
            let sql = search_path.clone();
            Box::pin(async move {
                sqlx::query(&sql).execute(&mut *connection).await?;
                Ok(())
            })
        })
        .connect(&url)
        .await
        .unwrap();

    let before_0015 = Migrator {
        migrations: Cow::Owned(
            MIGRATOR
                .iter()
                .filter(|m| m.version <= 14)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    };
    before_0015.run(&pool).await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT max(version) FROM _sqlx_migrations WHERE success")
            .fetch_one(&pool)
            .await
            .unwrap(),
        14
    );

    let run_id = Uuid::new_v4();
    let owner_id = Uuid::new_v4();
    let booking_id = Uuid::new_v4();
    let attempt_id = Uuid::new_v4();
    let event_id = Uuid::new_v4();
    let wait_id = Uuid::new_v4();
    let departure = "2030-01-02 10:00:00+05:30";
    sqlx::query("INSERT INTO train_runs VALUES ($1,'UPGRADE','2030-01-02',4)")
        .bind(run_id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO run_stops(run_id,stop_index,station_code,departure_at) VALUES ($1,1,'ST01',$2::timestamptz)")
        .bind(run_id).bind(departure).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO bookings(id,owner_id,idempotency_key,request,run_id,from_stop,to_stop,passengers,state,expires_at) VALUES ($1,$2,'upgrade-hold','{}',$3,1,3,1,'HELD','2031-01-01 00:00:00+00')")
        .bind(booking_id).bind(owner_id).bind(run_id).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO seats(run_id,seat_no) VALUES ($1,1)")
        .bind(run_id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO booking_seats(booking_id,run_id,seat_no) VALUES ($1,$2,1)")
        .bind(booking_id)
        .bind(run_id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO seat_segment_claims(run_id,seat_no,segment,booking_id) VALUES ($1,1,1,$2),($1,1,2,$2)")
        .bind(run_id)
        .bind(booking_id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO outbox_events(event_id,booking_id,aggregate_version,event_type,payload) VALUES ($1,$2,1,'BookingHeld','{}')")
        .bind(event_id).bind(booking_id).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO payments(booking_id,attempt_id,amount_minor,state,charge_started_at) VALUES ($1,$2,10000,'PENDING',clock_timestamp())")
        .bind(booking_id).bind(attempt_id).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO waitlist_entries(id,owner_id,run_id,from_stop,to_stop,passengers,idempotency_key) VALUES ($1,$2,$3,1,3,1,'upgrade-wait')")
        .bind(wait_id).bind(Uuid::new_v4()).bind(run_id).execute(&pool).await.unwrap();

    MIGRATOR.run(&pool).await.unwrap();

    let backfill_applied: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM _sqlx_migrations WHERE version=15 AND success)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(backfill_applied);
    let expiry: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT expires_at FROM bookings WHERE id=$1")
            .bind(booking_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    let cutoff: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT departure_at FROM run_stops WHERE run_id=$1 AND stop_index=1")
            .bind(run_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        expiry, cutoff,
        "legacy hold should be shortened to boarding cutoff"
    );

    let deadline: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT boarding_deadline FROM waitlist_entries WHERE id=$1")
            .bind(wait_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        deadline, cutoff,
        "existing waiter should receive its cutoff during backfill"
    );
    let payment: (String, Option<Uuid>, Option<chrono::DateTime<chrono::Utc>>) =
        sqlx::query_as("SELECT state,lease_token,lease_until FROM payments WHERE attempt_id=$1")
            .bind(attempt_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(payment, ("PENDING".to_owned(), None, None));
    let reservations = Reservations::new(pool.clone(), 120).unwrap();
    let existing = reservations.get(owner_id, booking_id).await.unwrap();
    assert_eq!(existing.seat_numbers, [1]);
    let replay = reservations.checkout(owner_id, booking_id).await.unwrap();
    assert_eq!(replay.attempt_id, attempt_id);
    let claims: Vec<i32> = sqlx::query_scalar(
        "SELECT segment FROM seat_segment_claims WHERE booking_id=$1 ORDER BY segment",
    )
    .bind(booking_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(claims, [1, 2]);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM outbox_events WHERE event_id=$1 AND published_at IS NULL"
        )
        .bind(event_id)
        .fetch_one(&pool)
        .await
        .unwrap(),
        1,
        "unpublished event must survive the upgrade",
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT state FROM waitlist_statuses WHERE id=$1")
            .bind(wait_id)
            .fetch_one(&pool)
            .await
            .unwrap(),
        "WAITING",
    );

    // New writes use the trigger and new payment columns while legacy rows remain readable.
    let new_wait_id = Uuid::new_v4();
    sqlx::query("INSERT INTO waitlist_entries(id,owner_id,run_id,from_stop,to_stop,passengers,idempotency_key) VALUES ($1,$2,$3,1,2,1,'post-upgrade-wait')")
        .bind(new_wait_id).bind(Uuid::new_v4()).bind(run_id).execute(&pool).await.unwrap();
    let new_deadline: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT boarding_deadline FROM waitlist_entries WHERE id=$1")
            .bind(new_wait_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        new_deadline, cutoff,
        "new waiters should receive a trigger-computed deadline"
    );
    sqlx::query("UPDATE payments SET lease_token=$1,lease_until=clock_timestamp()+interval '30 seconds' WHERE attempt_id=$2")
        .bind(Uuid::new_v4()).bind(attempt_id).execute(&pool).await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM payments WHERE attempt_id=$1 AND state='PENDING' AND lease_token IS NOT NULL")
            .bind(attempt_id).fetch_one(&pool).await.unwrap(),
        1,
    );

    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
}
