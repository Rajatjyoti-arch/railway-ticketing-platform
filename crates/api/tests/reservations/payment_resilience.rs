use super::{Fixture, PaymentOrder, PaymentProvider, Reservations, Uuid};
use railway_api::payment_provider::{Observation, ProviderError};
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Default)]
struct Outage(AtomicUsize);

impl PaymentProvider for Outage {
    async fn observe(&self, _: Uuid) -> Result<Option<Observation>, ProviderError> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Err(ProviderError::Unavailable)
    }

    async fn capture(&self, _: PaymentOrder) -> Result<(), ProviderError> {
        panic!("capture during outage")
    }

    async fn refund(&self, _: PaymentOrder, _: i64) -> Result<(), ProviderError> {
        panic!("refund during outage")
    }
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn consecutive_failures_defer_work_but_do_not_block_expiry_and_review() {
    let f = Fixture::new(3, 120).await;
    let pool = f.service.pool();
    let outage = Outage::default();
    let first = f
        .service
        .hold(f.owner, "live", f.request(0, 2, 1))
        .await
        .unwrap();
    let live = f.service.checkout(f.owner, first.id).await.unwrap();
    for n in 1..=6 {
        sqlx::query("UPDATE payments SET retry_after=now()")
            .execute(pool)
            .await
            .unwrap();
        assert_eq!(f.service.clone().payment_tick(&outage).await.unwrap(), 1);
        let data: (i16, bool, bool, bool) = sqlx::query_as(
            "SELECT retry_count, retry_after>clock_timestamp(), charge_started_at IS NULL,
                lease_token IS NULL AND lease_until IS NULL FROM payments WHERE attempt_id=$1",
        )
        .bind(live.attempt_id)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(data, (n.min(5), true, true, true));
    }
    assert_eq!(outage.0.load(Ordering::Relaxed), 5);
    assert_eq!(f.service.payment_tick(&outage).await.unwrap(), 0);

    // While the circuit is open, expiry is still definitive for a payment
    // without a dispatch marker. An ambiguous attempt must stay recoverable.
    for (key, dispatched) in [("never-sent", false), ("ambiguous", true)] {
        let b = f
            .service
            .hold(f.owner, key, f.request(0, 2, 1))
            .await
            .unwrap();
        let p = f.service.checkout(f.owner, b.id).await.unwrap();
        if dispatched {
            sqlx::query("UPDATE payments SET created_at=now()-interval '6 minutes',charge_started_at=now() WHERE attempt_id=$1")
                .bind(p.attempt_id).execute(pool).await.unwrap();
        }
        f.force_due(b.id).await;
        assert_eq!(f.service.payment_tick(&outage).await.unwrap(), 1);
        assert_eq!(
            f.service.checkout(f.owner, b.id).await.unwrap().state,
            if dispatched {
                "REVIEW_REQUIRED"
            } else {
                "FAILED"
            }
        );
    }

    assert_eq!(outage.0.load(Ordering::Relaxed), 5);
    assert_eq!(f.service.expire_due().await.unwrap(), 2);
    let recovered = Reservations::new(pool.clone(), 120).unwrap();
    assert_eq!(recovered.payment_tick(&f.payments(false)).await.unwrap(), 0);
    sqlx::query("UPDATE payments SET retry_after=now()")
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(recovered.payment_tick(&f.payments(false)).await.unwrap(), 2);
    let result: (String, i16) =
        sqlx::query_as("SELECT state,retry_count FROM payments WHERE attempt_id=$1")
            .bind(live.attempt_id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(result, ("PAID".to_owned(), 0));
    assert_eq!(
        recovered.get(f.owner, first.id).await.unwrap().state,
        "CONFIRMED"
    );
    f.clean().await;
}
