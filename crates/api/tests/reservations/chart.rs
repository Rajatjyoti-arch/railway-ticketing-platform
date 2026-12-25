use super::{Error, Fixture, Uuid};
use railway_api::{
    quota::{self, Quota},
    reservation::HoldRequest,
};

/// Move the train so that it leaves its first station after this long.
async fn leaves(f: &Fixture, after: &str) {
    let pool = f.service.pool();
    sqlx::raw_sql("ALTER TABLE train_runs DISABLE TRIGGER USER")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE train_runs SET origin_date=(now()+$1::interval)::date")
        .bind(after)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO run_stops(run_id,stop_index,station_code,departure_at)
         VALUES($1,0,'AAA',now()+$2::interval) ON CONFLICT (run_id,stop_index)
         DO UPDATE SET departure_at=excluded.departure_at",
    )
    .bind(f.run)
    .bind(after)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn charting_offers_unsold_tatkal_berths_then_closes_the_waiting_list() {
    let f = Fixture::new(3, 120).await;
    let service = &f.service;
    leaves(&f, "9 hours").await;
    // Seat 3 is kept for Tatkal, whose sale opened the day before.
    sqlx::raw_sql("ALTER TABLE seats DISABLE TRIGGER USER; UPDATE seats SET tatkal_reserved=true WHERE seat_no=3")
        .execute(service.pool())
        .await
        .unwrap();
    sqlx::query("INSERT INTO tatkal_pools VALUES($1,'SL',0,3,now()-interval '12 hours')")
        .bind(f.run)
        .execute(service.pool())
        .await
        .unwrap();
    service
        .hold(Uuid::new_v4(), "both", f.request(0, 3, 2))
        .await
        .unwrap();
    let join = |owner: Uuid, key: &'static str| {
        service.join_waitlist(owner, key, f.request(0, 3, 1), None, false)
    };
    let first = join(f.owner, "first").await.unwrap();
    let other = Uuid::new_v4();
    let second = join(other, "second").await.unwrap();
    service.promote_waiters().await.unwrap();
    let state = async |owner, id| service.waitlist_status(owner, id).await.unwrap().state;
    assert_eq!(state(f.owner, first.id).await, "WAITING");

    assert_eq!(service.prepare_charts(8).await.unwrap(), 0, "too early");
    leaves(&f, "7 hours").await;
    // Two servers at once must prepare it only once.
    let (a, b) = tokio::join!(service.prepare_charts(8), service.prepare_charts(8));
    assert_eq!(a.unwrap() + b.unwrap(), 1);
    assert_eq!(service.prepare_charts(8).await.unwrap(), 0);
    service.promote_waiters().await.unwrap();
    assert_eq!(state(f.owner, first.id).await, "OFFERED");
    assert_eq!(state(other, second.id).await, "WAITING");
    let late = join(Uuid::new_v4(), "late").await;
    assert!(matches!(late, Err(Error::WaitlistClosed)));
    assert_eq!(
        join(other, "second").await.unwrap().id,
        second.id,
        "a repeat is not new"
    );

    assert_eq!(
        service.close_waiting_lists().await.unwrap(),
        0,
        "last offers continue"
    );
    sqlx::query("UPDATE charts SET prepared_at=now()-interval '11 minutes',closes_at=now()")
        .execute(service.pool())
        .await
        .unwrap();
    assert_eq!(service.close_waiting_lists().await.unwrap(), 1);
    assert_eq!(service.close_waiting_lists().await.unwrap(), 0);
    assert_eq!(state(other, second.id).await, "CANCELLED");
    // The offer already made is untouched, and a freed seat can be booked directly.
    assert_eq!(state(f.owner, first.id).await, "OFFERED");
    let offered = service.waitlist_status(f.owner, first.id).await.unwrap();
    f.force_due(offered.booking_id.unwrap()).await;
    service.expire_due().await.unwrap();
    service
        .hold(Uuid::new_v4(), "direct", f.request(0, 3, 1))
        .await
        .unwrap();
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn unconfirmed_passengers_are_told_and_withdrawn_ones_are_not() {
    let f = Fixture::new(1, 120).await;
    let (service, pool) = (&f.service, f.service.pool());
    leaves(&f, "5 hours").await;
    service
        .hold(Uuid::new_v4(), "only", f.request(0, 3, 1))
        .await
        .unwrap();
    for name in ["stays", "leaves"] {
        let email = format!("{name}@example.com");
        let (owner, _) = railway_api::accounts::register(pool, name, &email, "long enough 1")
            .await
            .unwrap();
        let entry = service
            .join_waitlist(owner, name, f.request(0, 3, 1), None, false)
            .await
            .unwrap();
        if name == "leaves" {
            service.withdraw(owner, entry.id).await.unwrap();
        }
    }
    sqlx::raw_sql("UPDATE accounts SET email_verified_at=now()")
        .execute(pool)
        .await
        .unwrap();
    service.prepare_charts(8).await.unwrap();
    sqlx::raw_sql("UPDATE charts SET prepared_at=now()-interval '1 hour',closes_at=now()")
        .execute(pool)
        .await
        .unwrap();
    service.close_waiting_lists().await.unwrap();
    let told: Vec<String> = sqlx::query_scalar(
        "SELECT a.email FROM emails e JOIN accounts a USING (owner_id) WHERE e.kind='unconfirmed'",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(told, ["stays@example.com"]);
    let ended: Vec<bool> = sqlx::query_scalar(
        "SELECT unconfirmed_at IS NOT NULL FROM waitlist_entries ORDER BY ticket",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(ended, [true, false]);
    // Tatkal requests end when the chart is prepared, before the last offers.
    let tatkal = HoldRequest {
        quota: Quota::Tatkal,
        ..f.request(0, 3, 1)
    };
    quota::allow(pool, f.owner).await.unwrap();
    let refused = service
        .join_waitlist(f.owner, "t", tatkal, None, false)
        .await;
    assert!(matches!(
        refused,
        Err(Error::QuotaClosed | Error::WaitlistClosed)
    ));
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn no_offer_is_made_after_the_waiting_list_should_have_closed() {
    let f = Fixture::new(2, 120).await;
    let (service, pool) = (f.service.clone().railway_waitlist(true), f.service.pool());
    leaves(&f, "7 hours").await;
    let blocker = service
        .hold(Uuid::new_v4(), "both", f.request(0, 3, 2))
        .await
        .unwrap();
    for (owner, seats) in [(f.owner, 2), (Uuid::new_v4(), 1)] {
        service
            .join_waitlist(owner, "wait", f.request(0, 3, seats), None, false)
            .await
            .unwrap();
    }
    service.prepare_charts(8).await.unwrap();
    // The last offers are over, but the closing pass has not run yet.
    sqlx::raw_sql("UPDATE charts SET prepared_at=now()-interval '11 minutes',closes_at=now()")
        .execute(pool)
        .await
        .unwrap();
    f.force_due(blocker.id).await;
    service.expire_due().await.unwrap();
    service.promote_waiters().await.unwrap();
    let waiting = "SELECT count(*) FROM waitlist_entries WHERE state='WAITING'";
    let waiting: i64 = sqlx::query_scalar(waiting).fetch_one(pool).await.unwrap();
    assert_eq!(waiting, 2);
    assert_eq!(service.close_waiting_lists().await.unwrap(), 2);
    f.clean().await;
}
