use super::{Body, Fixture, HoldRequest, Request, StatusCode, Uuid, to_bytes};
use railway_api::quota::{self, TravelClass};
use tower::ServiceExt;

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn overnight_availability_checks_the_boarding_stop_and_exact_inventory_interval() {
    let f = Fixture::new(1, 120).await;
    let pool = f.service.pool();
    let run = Uuid::new_v4();
    // This service departed yesterday in India. Later stops still accept boardings.
    sqlx::query(
        "INSERT INTO train_runs VALUES ($1,'NIGHT',(now() AT TIME ZONE 'Asia/Kolkata')::date-1,5)",
    )
    .bind(run)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO run_stops(run_id,stop_index,station_code,departure_at)
         SELECT id,i,'ST'||i,CASE WHEN i=0
           THEN (origin_date + time '23:00') AT TIME ZONE 'Asia/Kolkata'
           ELSE now() + i * interval '1 hour' END
         FROM train_runs CROSS JOIN generate_series(0,4) i WHERE id=$1",
    )
    .bind(run)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO seats(run_id,seat_no,travel_class,rac_berth,rac_half) VALUES
         ($1,1,'SL',NULL,NULL),($1,2,'SL',NULL,NULL),
         ($1,3,'3A',NULL,NULL),($1,4,'3A',NULL,NULL),
         ($1,5,'SL',1,1),($1,6,'SL',1,2)",
    )
    .bind(run)
    .execute(pool)
    .await
    .unwrap();
    quota::configure(pool, run, TravelClass::SL, 1, 3, &[2])
        .await
        .unwrap();
    let app = railway_api::availability::router(pool.clone(), None);
    let count = |from: i32, to: i32, class: &str, quota: &str| {
        let app = app.clone();
        let path = format!(
            "/v1/runs/{run}/availability?from_stop={from}&to_stop={to}&class={class}&quota={quota}"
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
    assert_eq!(count(0, 1, "SL", "GENERAL").await, 0);
    assert_eq!(count(0, 4, "3A", "GENERAL").await, 0);
    assert_eq!(count(1, 4, "SL", "GENERAL").await, 1);
    let request = HoldRequest {
        run_id: run,
        ..f.request(2, 3, 1)
    };
    let held = f.service.hold(f.owner, "middle", request).await.unwrap();
    assert_eq!(held.seat_numbers, [1]);
    // The claim covers [2,3). Both touching intervals can reuse the same seat.
    for (from, to, expected) in [(1, 2, 1), (3, 4, 1), (2, 3, 0), (1, 4, 0)] {
        assert_eq!(
            count(from, to, "SL", "GENERAL").await,
            expected,
            "{from} to {to}"
        );
    }
    assert_eq!(count(2, 3, "3A", "GENERAL").await, 2);
    assert_eq!(count(2, 3, "3A", "TATKAL").await, 0);
    assert_eq!(count(2, 3, "SL", "TATKAL").await, 1);
    assert_eq!(count(2, 4, "SL", "TATKAL").await, 0);
    f.clean().await;
}
