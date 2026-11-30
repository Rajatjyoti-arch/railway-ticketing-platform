//! Dedicated broker, Redis and test DB. All fixture keys, schemas and topics are unique.
use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use railway_api::{
    MIGRATOR,
    availability::{self, AvailabilityCache},
    events::{Projector, WorkerError},
    reservation::{HoldRequest, Reservations},
};
use rdkafka::{
    ClientConfig, Message,
    admin::{AdminClient, AdminOptions, NewTopic, TopicReplication},
    client::DefaultClientContext,
    consumer::{Consumer, StreamConsumer},
    message::Headers,
    producer::{FutureProducer, FutureRecord},
};
use sqlx::PgPool;
use std::{
    process::{Child, Command},
    time::Duration,
};
use tokio::time::{sleep, timeout};
use tower::ServiceExt;
use uuid::Uuid;

struct Publisher(Child);
impl Drop for Publisher {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn read(app: &Router, run: Uuid, from: i32, to: i32) -> serde_json::Value {
    let response = app
        .clone()
        .oneshot(
            Request::get(format!(
                "/v1/runs/{run}/availability?from_stop={from}&to_stop={to}"
            ))
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PostgreSQL, Kafka and Redis"]
async fn relay_crash_duplicate_delivery_and_cache_loss() -> Result<(), WorkerError> {
    let base = std::env::var("DATABASE_URL")?;
    let brokers = std::env::var("KAFKA_BROKERS")?;
    let cache_url = std::env::var("REDIS_URL")?;
    let tag = format!("events_{}", Uuid::new_v4().simple());
    let topic = format!("railway.test.{tag}");
    let dead_letter = format!("{topic}.dead");
    let admin: AdminClient<DefaultClientContext> = ClientConfig::new()
        .set("bootstrap.servers", &brokers)
        .create()?;
    let kafka_options = AdminOptions::new()
        .operation_timeout(Some(Duration::from_secs(10)))
        .request_timeout(Some(Duration::from_secs(15)));
    let created = admin
        .create_topics(
            &[
                NewTopic::new(&topic, 2, TopicReplication::Fixed(1)),
                NewTopic::new(&dead_letter, 1, TopicReplication::Fixed(1)),
            ],
            &kafka_options,
        )
        .await?;
    assert!(created.iter().all(Result::is_ok), "{created:?}");
    let db = PgPool::connect(&base).await?;
    sqlx::query(&format!("CREATE SCHEMA {tag}"))
        .execute(&db)
        .await?;
    let separator = if base.contains('?') { "&" } else { "?" };
    let url = format!("{base}{separator}options%5Bsearch_path%5D={tag}&application_name={tag}");
    let pool = PgPool::connect(&url).await?;
    MIGRATOR.run(&pool).await?;
    let run = Uuid::new_v4();
    let owner = Uuid::new_v4();
    sqlx::query("INSERT INTO train_runs VALUES($1,'E2E','2030-01-01',4)")
        .bind(run)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO seats VALUES($1,1),($1,2)")
        .bind(run)
        .execute(&pool)
        .await?;
    let service = Reservations::new(pool.clone(), 600).unwrap();
    let cache = AvailabilityCache::new(&cache_url)?;
    let app = availability::router(pool.clone(), Some(cache.clone()));
    let projector = Projector::new(&brokers, &topic, &tag, cache, Some(&dead_letter))?;
    let warm = read(&app, run, 0, 3).await;
    assert_eq!(warm["available_seats"], 2);
    let booking = service
        .hold(
            owner,
            "hold",
            HoldRequest {
                run_id: run,
                from_stop: 1,
                to_stop: 3,
                passengers: 1,
                travel_class: Default::default(),
                quota: Default::default(),
            },
        )
        .await
        .unwrap();
    sqlx::query("UPDATE outbox_events SET payload=payload-'class'-'quota' WHERE booking_id=$1")
        .bind(booking.id)
        .execute(&pool)
        .await?;
    assert_eq!(read(&app, run, 0, 3).await, warm);

    // Pause ONLY the acknowledgement in this fixture. The relay has already received
    // a broker delivery report when this trigger sleeps. Its 5s statement timeout
    // also rolls back the acknowledgement if the backend outlives the killed client.
    sqlx::raw_sql(
        "CREATE FUNCTION pause_ack() RETURNS trigger LANGUAGE plpgsql AS
        $$ BEGIN PERFORM pg_sleep(30); RETURN NEW; END $$;
        CREATE TRIGGER pause_ack BEFORE UPDATE OF published_at ON outbox_events
        FOR EACH ROW EXECUTE FUNCTION pause_ack()",
    )
    .execute(&pool)
    .await?;
    let start = || -> std::io::Result<Publisher> {
        Command::new(env!("CARGO_BIN_EXE_railway-api"))
            .arg("publish-outbox")
            .env("DATABASE_URL", &url)
            .env("KAFKA_TOPIC", &topic)
            .spawn()
            .map(Publisher)
    };
    let mut first = start()?;
    timeout(Duration::from_secs(20), async {
        loop {
            if let Some(status) = first.0.try_wait()? {return Err(format!("publisher exited {status}").into());}
            let sleeping: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_stat_activity
                WHERE application_name=$1 AND wait_event='PgSleep' AND query LIKE 'UPDATE outbox_events SET published_at=%')")
                .bind(&tag).fetch_one(&db).await?;
            if sleeping {return Ok::<_,WorkerError>(());}
            sleep(Duration::from_millis(25)).await;
        }
    }).await??;
    drop(first);
    sqlx::query("DROP TRIGGER pause_ack ON outbox_events")
        .execute(&pool)
        .await?;
    let pending: bool = sqlx::query_scalar(
        "SELECT published_at IS NULL AND lease_token IS NOT NULL FROM outbox_events",
    )
    .fetch_one(&pool)
    .await?;
    assert!(pending);
    let first_event = timeout(Duration::from_secs(20), projector.project_one()).await??;
    assert_eq!(first_event.booking_id, booking.id);
    assert_eq!(read(&app, run, 0, 3).await["available_seats"], 1);
    assert_eq!(read(&app, run, 0, 1).await["available_seats"], 2);

    let restarted = start()?;
    let duplicate = timeout(Duration::from_secs(30), projector.project_one()).await??;
    assert_eq!(duplicate.event_id, first_event.event_id);
    assert_eq!(duplicate.aggregate_version, 1);

    // Remove this fixture's entire Redis footprint while its booking is still active.
    let mut redis = redis::Client::open(cache_url)?
        .get_multiplexed_async_connection()
        .await?;
    redis::cmd("DEL")
        .arg(format!("rail:availability:v1:{{{run}}}"))
        .arg(format!("rail:event:{{{run}}}:{}", first_event.event_id))
        .query_async::<()>(&mut redis)
        .await?;
    let rebuilt = read(&app, run, 0, 3).await;
    assert_eq!(rebuilt["available_seats"], 1);
    assert_eq!(read(&app, run, 0, 3).await, rebuilt);
    assert_eq!(
        service.get(owner, booking.id).await.unwrap().seat_numbers,
        booking.seat_numbers
    );
    let claims: i64 =
        sqlx::query_scalar("SELECT count(*) FROM seat_segment_claims WHERE booking_id=$1")
            .bind(booking.id)
            .fetch_one(&pool)
            .await?;
    assert_eq!(claims, 2);
    service.cancel(owner, booking.id).await.unwrap();
    let released = timeout(Duration::from_secs(15), projector.project_one()).await??;
    assert_eq!(
        (released.booking_id, released.aggregate_version),
        (booking.id, 2)
    );
    assert_eq!(read(&app, run, 0, 3).await["available_seats"], 2);
    timeout(Duration::from_secs(5), async {
        loop {
            let count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM outbox_events WHERE published_at IS NOT NULL",
            )
            .fetch_one(&pool)
            .await?;
            if count == 2 {
                return Ok::<_, sqlx::Error>(());
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await??;
    // Pass both a historical event and a real Tatkal hold through Kafka.
    assert_eq!(
        first_event.payload.travel_class,
        railway_api::quota::TravelClass::SL
    );
    assert_eq!(
        first_event.payload.quota,
        railway_api::quota::Quota::General
    );
    let tatkal = Uuid::new_v4();
    sqlx::query("INSERT INTO train_runs VALUES($1,'TATKAL',CURRENT_DATE,4)")
        .bind(tatkal)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO seats(run_id,seat_no,travel_class) VALUES($1,1,'3A')")
        .bind(tatkal)
        .execute(&pool)
        .await?;
    sqlx::query(
        "INSERT INTO run_stops(run_id,stop_index,station_code,departure_at)
                 VALUES($1,0,'START',now()+interval '1 hour')",
    )
    .bind(tatkal)
    .execute(&pool)
    .await?;
    use railway_api::quota::{self, Quota, TravelClass};
    quota::allow(&pool, owner).await.unwrap();
    quota::configure(&pool, tatkal, TravelClass::ThreeTierAc, 0, 3, &[1])
        .await
        .unwrap();
    let writer: FutureProducer = ClientConfig::new()
        .set("bootstrap.servers", &brokers)
        .create()?;
    let key = tatkal.to_string();
    let delivery = writer
        .send(
            FutureRecord::to(&topic)
                .key(&key)
                .payload("bad booking event"),
            Duration::from_secs(5),
        )
        .await
        .map_err(|(error, _)| error)?;
    let tatkal_booking = service
        .hold(
            owner,
            "tatkal",
            HoldRequest {
                run_id: tatkal,
                from_stop: 0,
                to_stop: 3,
                passengers: 1,
                travel_class: TravelClass::ThreeTierAc,
                quota: Quota::Tatkal,
            },
        )
        .await
        .unwrap();
    let event = timeout(Duration::from_secs(15), projector.project_one()).await??;
    assert_eq!(event.booking_id, tatkal_booking.id);
    assert_eq!(event.payload.travel_class, TravelClass::ThreeTierAc);
    assert_eq!(event.payload.quota, Quota::Tatkal);
    let rejected: StreamConsumer = ClientConfig::new()
        .set("bootstrap.servers", &brokers)
        .set("group.id", format!("{tag}-dead"))
        .set("auto.offset.reset", "earliest")
        .create()?;
    rejected.subscribe(&[&dead_letter])?;
    {
        let rejected = timeout(Duration::from_secs(15), rejected.recv()).await??;
        let locator = format!("{topic}:{}:{}", delivery.partition, delivery.offset);
        assert_eq!(rejected.payload(), Some("bad booking event".as_bytes()));
        assert_eq!(rejected.key(), Some(locator.as_bytes()));
        let headers = rejected.headers().unwrap();
        assert!(
            headers.iter().any(|h| h.key == "railway-reason"
                && h.value == Some("invalid_booking_event".as_bytes()))
        );
    }
    drop(restarted);
    drop(projector);
    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {tag} CASCADE"))
        .execute(&db)
        .await?;
    let deleted = admin
        .delete_topics(&[&topic, &dead_letter], &kafka_options)
        .await?;
    assert!(deleted.iter().all(Result::is_ok), "{deleted:?}");
    Ok(())
}
