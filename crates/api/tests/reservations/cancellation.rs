use super::{Error, Fixture, Uuid};
use railway_api::reservation::Reservations;

/// A paid Sleeper booking for two at 1,000 rupees, leaving after this long.
async fn paid(f: &Fixture, service: &Reservations, key: &str, leaves: &str) -> Uuid {
    let pool = service.pool();
    let booking = service
        .hold(f.owner, key, f.request(0, 3, 2))
        .await
        .unwrap();
    sqlx::query("UPDATE bookings SET fare_minor=100000 WHERE id=$1")
        .bind(booking.id)
        .execute(pool)
        .await
        .unwrap();
    service.checkout(f.owner, booking.id).await.unwrap();
    service.payment_tick(&f.payments(false)).await.unwrap();
    sqlx::query(
        "INSERT INTO run_stops(run_id,stop_index,station_code,departure_at)
         VALUES($1,0,'AAA',now()+$2::interval) ON CONFLICT (run_id,stop_index)
         DO UPDATE SET departure_at=excluded.departure_at",
    )
    .bind(f.run)
    .bind(leaves)
    .execute(pool)
    .await
    .unwrap();
    booking.id
}

async fn payment(service: &Reservations, id: Uuid) -> (String, Option<i64>) {
    sqlx::query_as("SELECT state,refund_minor FROM payments WHERE booking_id=$1")
        .bind(id)
        .fetch_one(service.pool())
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn the_refund_shrinks_as_departure_approaches() {
    let f = Fixture::new(2, 120).await;
    let service = f.service.clone().cancellation_charges(true);
    for (leaves, change, refund) in [
        ("73 hours", "", 76000),
        ("71 hours", "", 75000),
        ("25 hours", "", 75000),
        ("23 hours", "", 50000),
        ("9 hours", "", 50000),
        ("7 hours", "", 0),
        ("10 days", "quota='TATKAL'", 0),
        ("2 hours", "shared_berth=true", 88000),
        ("20 minutes", "shared_berth=true", 0),
        // A cheap ticket never costs more than was paid.
        ("10 days", "fare_minor=fare_minor", 76000),
    ] {
        let id = paid(&f, &service, &format!("{leaves}{change}"), leaves).await;
        if !change.is_empty() {
            sqlx::query(&format!("UPDATE bookings SET {change} WHERE id=$1"))
                .bind(id)
                .execute(service.pool())
                .await
                .unwrap();
        }
        let quoted: i64 = sqlx::query_scalar("SELECT cancellation_refund($1)")
            .bind(id)
            .fetch_one(service.pool())
            .await
            .unwrap();
        assert_eq!(quoted, refund, "{leaves} {change}");
        service.cancel(f.owner, id).await.unwrap();
        // Asking again must not change the amount.
        service.cancel(f.owner, id).await.unwrap();
        service.payment_tick(&f.payments(false)).await.unwrap();
        let settled = if refund > 0 { "REFUNDED" } else { "PAID" };
        assert_eq!(payment(&service, id).await, (settled.into(), Some(refund)));
        let returned: Option<i64> = sqlx::query_scalar(
            "SELECT refunded_minor FROM mock_charges JOIN payments USING (attempt_id) WHERE booking_id=$1",
        )
        .bind(id)
        .fetch_one(service.pool())
        .await
        .unwrap();
        assert_eq!(returned.unwrap_or(0), refund);
        sqlx::query("UPDATE run_stops SET departure_at=now()+interval '30 days'")
            .execute(service.pool())
            .await
            .unwrap();
    }
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn a_small_fare_is_never_exceeded_and_late_payments_come_back_in_full() {
    let f = Fixture::new(2, 120).await;
    let service = f.service.clone().cancellation_charges(true);
    let cheap = service
        .hold(f.owner, "cheap", f.request(0, 3, 2))
        .await
        .unwrap();
    sqlx::query("UPDATE bookings SET fare_minor=10000 WHERE id=$1")
        .bind(cheap.id)
        .execute(service.pool())
        .await
        .unwrap();
    service.checkout(f.owner, cheap.id).await.unwrap();
    service.payment_tick(&f.payments(false)).await.unwrap();
    service.cancel(f.owner, cheap.id).await.unwrap();
    assert_eq!(payment(&service, cheap.id).await, ("PAID".into(), Some(0)));

    // The hold ended while the payment was in flight. That is not the passenger's choice.
    let late = service
        .hold(f.owner, "late", f.request(0, 3, 2))
        .await
        .unwrap();
    service.checkout(f.owner, late.id).await.unwrap();
    sqlx::query("UPDATE payments SET charge_started_at=now() WHERE booking_id=$1")
        .bind(late.id)
        .execute(service.pool())
        .await
        .unwrap();
    let order = sqlx::query(
        "INSERT INTO mock_charges(attempt_id,amount_minor,outcome)
         SELECT attempt_id,amount_minor,'CAPTURED' FROM payments WHERE booking_id=$1",
    );
    order.bind(late.id).execute(service.pool()).await.unwrap();
    service.cancel(f.owner, late.id).await.unwrap();
    for _ in 0..2 {
        sqlx::query("UPDATE payments SET retry_after=now()")
            .execute(service.pool())
            .await
            .unwrap();
        service.payment_tick(&f.payments(false)).await.unwrap();
    }
    let (state, refund) = payment(&service, late.id).await;
    assert_eq!(state, "REFUNDED");
    assert_ne!(refund, Some(0));
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn nothing_is_cancelled_for_less_than_the_refund_shown() {
    let f = Fixture::new(2, 120).await;
    let service = f.service.clone().cancellation_charges(true);
    let id = paid(&f, &service, "slow to decide", "23 hours").await;
    // The page still shows the refund from an hour and a bit ago.
    let stale = service.cancel_for(f.owner, id, Some(75000)).await;
    assert!(matches!(stale, Err(Error::RefundChanged)));
    let booking = service.get(f.owner, id).await.unwrap();
    assert_eq!(booking.state, "CONFIRMED");
    assert_eq!(payment(&service, id).await, ("PAID".into(), None));
    service.cancel_for(f.owner, id, Some(50000)).await.unwrap();
    // A repeat after a lost answer succeeds without checking again.
    let again = service.cancel_for(f.owner, id, Some(75000)).await.unwrap();
    assert_eq!(again.state, "CANCELLED");
    let settled = payment(&service, id).await;
    assert_eq!(settled, ("REFUND_PENDING".into(), Some(50000)));
    f.clean().await;
}
