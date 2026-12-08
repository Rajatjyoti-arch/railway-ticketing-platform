use super::{Error, Fixture, HoldRequest};
use railway_api::quota::{self, Quota, TravelClass};
use uuid::Uuid;

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn generated_quota_releases_match_fifo_group_model() {
    let class = TravelClass::ThreeTierAc;
    for seed in 0..8_u32 {
        let f = Fixture::new(0, 120).await;
        let pool = f.service.pool();
        sqlx::query(
            "INSERT INTO seats(run_id,seat_no,travel_class) SELECT $1,generate_series(1,4),'3A'",
        )
        .bind(f.run)
        .execute(pool)
        .await
        .unwrap();
        quota::configure(pool, f.run, class, 0, 3, &[1, 2])
            .await
            .unwrap();
        sqlx::query("UPDATE tatkal_pools SET opens_at=now()-interval '1 second' WHERE run_id=$1")
            .bind(f.run)
            .execute(pool)
            .await
            .unwrap();
        quota::allow(pool, f.owner).await.unwrap();

        let request = |quota, passengers| HoldRequest {
            quota,
            travel_class: class,
            ..f.request(0, 3, passengers)
        };
        let mut occupied = Vec::new();
        for seat in 1..=4 {
            let quota = if seat <= 2 {
                Quota::Tatkal
            } else {
                Quota::General
            };
            let booking = f
                .service
                .hold(f.owner, &format!("initial-{seat}"), request(quota, 1))
                .await
                .unwrap();
            assert_eq!(booking.seat_numbers, [seat]);
            occupied.push(booking.id);
        }
        let tatkal = f
            .service
            .join_waitlist(f.owner, "tatkal", request(Quota::Tatkal, 2), None, false)
            .await
            .unwrap();
        assert!(matches!(
            f.service
                .join_waitlist(
                    f.owner,
                    "tatkal-overflow",
                    request(Quota::Tatkal, 1),
                    None,
                    false
                )
                .await,
            Err(Error::QuotaWaitlistFull),
        ));
        // Enumerate all three-place sequences of single and two-person groups.
        let mut queue = Vec::new();
        for i in 0..3 {
            let passengers = 1 + ((seed >> i) & 1) as i32;
            let owner = Uuid::new_v4();
            let wait = f
                .service
                .join_waitlist(
                    owner,
                    "general",
                    request(Quota::General, passengers),
                    None,
                    false,
                )
                .await
                .unwrap();
            queue.push((owner, wait.id, passengers as usize));
        }
        let withdrawn = if seed.is_multiple_of(2) {
            Some(1)
        } else {
            None
        };
        if let Some(i) = withdrawn {
            let (owner, id, _) = queue[i];
            assert_eq!(
                f.service.withdraw(owner, id).await.unwrap().state,
                "CANCELLED"
            );
        }
        f.service.promote_waiters().await.unwrap();
        assert!(
            f.service
                .waitlist_status(queue[0].0, queue[0].1)
                .await
                .unwrap()
                .booking_id
                .is_none()
        );

        // A freed Tatkal seat can only enter the General pool after charting.
        f.service.cancel(f.owner, occupied[0]).await.unwrap();
        f.service.promote_waiters().await.unwrap();
        assert!(
            f.service
                .waitlist_status(queue[0].0, queue[0].1)
                .await
                .unwrap()
                .booking_id
                .is_none()
        );
        quota::chart(pool, f.run, class).await.unwrap();
        assert_eq!(
            f.service
                .waitlist_status(f.owner, tatkal.id)
                .await
                .unwrap()
                .state,
            "CANCELLED"
        );
        let mut free = Vec::new();
        let mut offered = vec![Vec::new(); queue.len()];
        for seat in [1, 3, 4] {
            if seat != 1 {
                f.service
                    .cancel(f.owner, occupied[(seat - 1) as usize])
                    .await
                    .unwrap();
            }
            free.push(seat);
            for (i, &(_, _, passengers)) in queue.iter().enumerate() {
                if Some(i) == withdrawn || !offered[i].is_empty() {
                    continue;
                }
                if free.len() < passengers {
                    break;
                }
                offered[i] = free.drain(..passengers).collect();
            }
            // One head-of-queue candidate per call can advance for this journey.
            for _ in &queue {
                f.service.promote_waiters().await.unwrap();
            }
            let mut expected_claims = vec![(2, occupied[1])];
            for (i, &(owner, id, _)) in queue.iter().enumerate() {
                let actual = f.service.waitlist_status(owner, id).await.unwrap();
                match actual.booking_id {
                    Some(id) => {
                        assert_eq!(
                            actual.state, "OFFERED",
                            "seed={seed}, seat={seat}, queue={i}"
                        );
                        let hold = f.service.get(owner, id).await.unwrap();
                        assert_eq!(
                            hold.seat_numbers, offered[i],
                            "seed={seed}, seat={seat}, queue={i}"
                        );
                        expected_claims.extend(offered[i].iter().map(|&seat| (seat, id)));
                    }
                    None => {
                        assert!(offered[i].is_empty(), "seed={seed}, seat={seat}, queue={i}");
                        assert_eq!(
                            actual.state,
                            if Some(i) == withdrawn {
                                "CANCELLED"
                            } else {
                                "WAITING"
                            }
                        );
                    }
                }
            }
            expected_claims.extend(
                ((seat + 1)..=4)
                    .filter(|&s| s >= 3)
                    .map(|s| (s, occupied[(s - 1) as usize])),
            );
            expected_claims.sort_unstable();
            let actual: Vec<(i32, Uuid, i32)> = sqlx::query_as(
                "SELECT seat_no, booking_id, segment FROM seat_segment_claims ORDER BY seat_no,booking_id,segment",
            ).fetch_all(pool).await.unwrap();
            let expected: Vec<_> = expected_claims
                .into_iter()
                .flat_map(|(seat, id)| (0..3).map(move |segment| (seat, id, segment)))
                .collect();
            assert_eq!(actual, expected, "seed={seed}, seat={seat}");
        }
        f.clean().await;
    }
}
