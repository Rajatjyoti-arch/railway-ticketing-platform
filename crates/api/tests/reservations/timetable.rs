use super::*;
use axum::{Router, body::Body, http::Request};
use serde_json::json;
use tower::ServiceExt;

async fn read(app: &Router, path: String) -> serde_json::Value {
    let request = Request::get(path).body(Body::empty()).unwrap();
    let answer = app.clone().oneshot(request).await.unwrap();
    let bytes = axum::body::to_bytes(answer.into_body(), 65536).await;
    serde_json::from_slice(&bytes.unwrap()).unwrap()
}

/// A daily overnight train that leaves at 23:00 and reaches the second station at 01:00.
async fn overnight(f: &Fixture) -> chrono::NaiveDate {
    sqlx::raw_sql(
        "INSERT INTO stations(code,name) VALUES('A','Alpha'),('BB','Beta'),('CC','Gamma');
         INSERT INTO services VALUES('12999','Night Mail','Mail',127,'{SL,1A}',false),
             ('56999','Village Passenger','Passenger',127,'{}',false);
         INSERT INTO service_stops VALUES('12999',0,'A',1380,1380,0),('12999',1,'BB',1500,1505,120),
             ('12999',2,'CC',1800,1800,400),('56999',0,'A',600,600,0),('56999',1,'CC',900,900,400);",
    )
    .execute(f.service.pool())
    .await
    .unwrap();
    sqlx::query_scalar("SELECT (now() AT TIME ZONE 'Asia/Kolkata')::date+3")
        .fetch_one(f.service.pool())
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn first_booking_creates_a_timetabled_train_once() {
    let f = Fixture::new(1, 120).await;
    let day = overnight(&f).await;
    let pool = f.service.pool();
    let app = railway_api::search::router(pool.clone())
        .merge(railway_api::availability::router(pool.clone(), None));
    // Passengers search by the day they board, one day after this train starts.
    let search = format!("/v1/search?from=BB&to=CC&origin_date={day}");
    let found = read(&app, search.clone()).await;
    let journey = &found["journeys"][0];
    assert_eq!(journey["origin_date"], json!(day.pred_opt().unwrap()));
    assert_eq!(journey["distance_km"], 280);
    let run: Uuid = journey["run_id"].as_str().unwrap().parse().unwrap();
    let seats = format!("/v1/runs/{run}/availability?from_stop=1&to_stop=2&class=SL");
    let free = read(&app, seats.clone()).await["available_seats"].as_i64();
    assert_eq!(free, Some(518));
    assert_eq!(f.count("train_runs").await, 1);

    let holds = (0..4).map(|i| {
        let service = f.service.clone();
        async move {
            let mut request = service_request(run);
            request.passengers = 2;
            service
                .hold(Uuid::new_v4(), &format!("first-{i}"), request)
                .await
        }
    });
    let mut berths = std::collections::HashSet::new();
    for held in futures_util::future::join_all(holds).await {
        berths.extend(held.unwrap().seat_numbers);
    }
    assert_eq!(berths.len(), 8);
    assert!(berths.contains(&101001), "coach S1, berth 1");
    assert_eq!(f.count("train_runs").await, 2);
    assert_eq!(read(&app, seats).await["available_seats"], 510);
    let again = read(&app, search).await;
    assert_eq!(again["journeys"].as_array().unwrap().len(), 1);
    assert_eq!(again["journeys"][0]["run_id"], json!(run));
    assert_eq!(again["journeys"][0]["fares"], journey["fares"]);
    f.clean().await;
}

fn service_request(run_id: Uuid) -> HoldRequest {
    HoldRequest {
        run_id,
        from_stop: 1,
        to_stop: 2,
        passengers: 1,
        travel_class: Default::default(),
        quota: Default::default(),
    }
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn only_open_dates_of_reserved_trains_can_be_booked() {
    let f = Fixture::new(1, 120).await;
    let day = overnight(&f).await;
    let run = |number: &str, day: chrono::NaiveDate| -> Uuid {
        let id = format!(
            "{number}000-{}-8000-8000-00000000{}",
            day.format("%Y"),
            day.format("%m%d")
        );
        id.parse().unwrap()
    };
    let far = day + chrono::Days::new(90);
    for (key, id) in [
        ("unreserved", run("56999", day)),
        ("too early", run("12999", far)),
        ("unknown", run("12998", day)),
        ("random", Uuid::new_v4()),
    ] {
        let refused = f.service.hold(f.owner, key, service_request(id)).await;
        assert!(matches!(refused, Err(Error::NotFound)), "{key}");
    }
    assert_eq!(f.count("train_runs").await, 1);
    let app = railway_api::search::router(f.service.pool().clone());
    let path = format!("/v1/search?from=A&to=CC&origin_date={day}&unreserved=true");
    let found = read(&app, path).await;
    assert_eq!(found["journeys"][0]["service_code"], "56999");
    assert_eq!(found["journeys"][0]["fares"], json!({}));
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn stations_and_repeated_searches_are_served_without_the_database() {
    let f = Fixture::new(1, 120).await;
    let day = overnight(&f).await;
    let limits = std::sync::Arc::new(railway_api::traffic::PeerLimits::new(None));
    let app = railway_api::search::router(f.service.pool().clone()).layer(
        axum::middleware::from_fn_with_state(limits, railway_api::traffic::limit_peer),
    );
    let get = |path: String, headers: &[(&str, &str)]| {
        let mut request = Request::get(path);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        app.clone().oneshot(request.body(Body::empty()).unwrap())
    };
    let stations = || "/v1/stations".to_owned();
    let search = format!("/v1/search?from=A&to=CC&origin_date={day}");
    let list = get(stations(), &[]).await.unwrap();
    assert_eq!(list.headers()["cache-control"], "public, max-age=60");
    let tag = list.headers()["etag"].to_str().unwrap().to_owned();
    let found = get(search.clone(), &[]).await.unwrap();
    assert_eq!(found.headers()["cache-control"], "no-store");
    // From here on, only kept answers can work.
    f.service.pool().close().await;
    let packed = get(stations(), &[("accept-encoding", "gzip, br")])
        .await
        .unwrap();
    assert_eq!(packed.headers()["content-encoding"], "gzip");
    let known = get(stations(), &[("if-none-match", &tag)]).await.unwrap();
    assert_eq!(known.status(), 304);
    assert_eq!(
        read(&app, search.clone()).await["journeys"][0]["service_code"],
        "12999"
    );
    let other = get(search.replace("to=CC", "to=BB"), &[]).await.unwrap();
    assert_eq!(other.status(), 503);
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn search_and_ticket_agree_on_the_arrival_time_at_a_stop_along_the_way() {
    let f = Fixture::new(1, 120).await;
    let day = overnight(&f).await;
    let pool = f.service.pool();
    // The train reaches BB at 01:00 and leaves at 01:05.
    let path = format!("/v1/search?from=A&to=BB&origin_date={day}");
    let fresh = || railway_api::search::router(pool.clone());
    let planned = read(&fresh(), path.clone()).await["journeys"][0].clone();
    let run: Uuid = planned["run_id"].as_str().unwrap().parse().unwrap();
    let mut request = service_request(run);
    (request.from_stop, request.to_stop) = (0, 1);
    f.service.hold(f.owner, "along", request).await.unwrap();
    let booked = read(&fresh(), path).await["journeys"][0].clone();
    assert_eq!(booked["destination_at"], planned["destination_at"]);
    let trip: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT arrival_at FROM run_stops WHERE run_id=$1 AND stop_index=1")
            .bind(run)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(json!(trip), planned["destination_at"]);
    f.clean().await;
}
