use super::{Body, Error, Fixture, Request, StatusCode, Uuid, http, to_bytes};
use axum::Router;
use railway_api::{accounts, maintenance, passengers::Traveller};
use serde_json::{Value, json};
use tower::ServiceExt;

fn app(f: &Fixture) -> Router {
    let pool = f.service.pool().clone();
    http::router(
        f.service.clone().require_travellers(true),
        None,
        Default::default(),
        pool.clone(),
        None,
    )
    .merge(railway_api::search::router(pool))
}

async fn call(
    app: &Router,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    request = request.header("idempotency-key", Uuid::new_v4().to_string());
    let body = match body {
        Some(value) => {
            request = request.header("content-type", "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 256 * 1024).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn traveller(name: &str, age: i16) -> Traveller {
    Traveller {
        name: name.into(),
        age,
    }
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn sign_in_hides_which_accounts_exist_and_pauses_guessing() {
    let f = Fixture::new(1, 120).await;
    let app = app(&f);
    let person =
        json!({"name":" Asha  Rao ","email":"Asha@Example.com","password":"long enough 1"});
    let (status, body) = call(
        &app,
        "POST",
        "/v1/auth/register",
        None,
        Some(person.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["profile"]["name"], "Asha Rao");
    assert_eq!(body["profile"]["email"], "asha@example.com");
    let token = body["token"].as_str().unwrap().to_owned();
    let (_, me) = call(&app, "GET", "/v1/me", Some(&token), None).await;
    assert_eq!(me, body["profile"]);
    let stored: String = sqlx::query_scalar("SELECT password_hash FROM accounts")
        .fetch_one(f.service.pool())
        .await
        .unwrap();
    assert!(stored.starts_with("$argon2id$") && !stored.contains("long enough"));
    let (status, body) = call(&app, "POST", "/v1/auth/register", None, Some(person)).await;
    assert_eq!(
        (status, &body["code"]),
        (StatusCode::CONFLICT, &json!("email_taken"))
    );
    let short = json!({"name":"Bo","email":"b@example.com","password":"short"});
    let (status, _) = call(&app, "POST", "/v1/auth/register", None, Some(short)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let login = |email: &str, password: &str| {
        let body = json!({"email":email,"password":password});
        let app = app.clone();
        async move { call(&app, "POST", "/v1/auth/login", None, Some(body)).await }
    };
    let unknown = login("nobody@example.com", "long enough 1").await;
    let mut wrong = (StatusCode::OK, Value::Null);
    for _ in 0..5 {
        wrong = login("asha@example.com", "wrong password").await;
    }
    assert_eq!(unknown.0, StatusCode::UNAUTHORIZED);
    assert_eq!(unknown, wrong);
    // The right password is refused with the same answer during the pause.
    assert_eq!(login("asha@example.com", "long enough 1").await, unknown);
    sqlx::query("UPDATE sign_in_failures SET last_at=now()-interval '61 seconds'")
        .execute(f.service.pool())
        .await
        .unwrap();
    assert_eq!(
        login("ASHA@example.com", "long enough 1").await.0,
        StatusCode::OK
    );
    f.clean().await;
}

fn train(origin: &str) -> Value {
    json!({
        "service_code":"RX101","service_name":"River Express","origin_date":origin,
        "stops":[
            {"station_code":"AAA","station_name":"Alpha","departure_at":format!("{origin}T06:00:00+05:30"),"distance_km":0},
            {"station_code":"BBB","station_name":"Beta","departure_at":format!("{origin}T09:00:00+05:30"),"distance_km":200},
            {"station_code":"CCC","station_name":"Gamma","departure_at":format!("{origin}T12:00:00+05:30"),"distance_km":500}],
        "coaches":[{"class":"SL","seats":10,"tatkal_seats":2},{"class":"3A","seats":4}]
    })
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn administrators_publish_a_train_that_passengers_book_with_names_fare_and_pnr() {
    let f = Fixture::new(1, 120).await;
    let (app, pool) = (app(&f), f.service.pool());
    let (admin_id, admin) =
        accounts::register(pool, "Op Erator", "op@example.com", "long enough 1")
            .await
            .unwrap();
    let (buyer_id, buyer) =
        accounts::register(pool, "Asha Rao", "asha@example.com", "long enough 1")
            .await
            .unwrap();
    let publish = |token: String, body: Value| {
        let app = app.clone();
        async move { call(&app, "POST", "/v1/admin/trains", Some(&token), Some(body)).await }
    };
    assert_eq!(
        publish(admin.clone(), train("2030-02-01")).await.0,
        StatusCode::FORBIDDEN
    );
    for path in ["/v1/admin/overview"] {
        assert_eq!(
            call(&app, "GET", path, None, None).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            call(&app, "GET", path, Some(&buyer), None).await.0,
            StatusCode::FORBIDDEN
        );
    }
    // An address registered by someone else must not receive the role.
    let other = accounts::grant_admin(pool, "OP@example.com", Uuid::new_v4()).await;
    assert!(matches!(other, Err(Error::NotFound)));
    accounts::grant_admin(pool, "OP@example.com", admin_id)
        .await
        .unwrap();
    let (status, created) = publish(admin.clone(), train("2030-02-01")).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(
        publish(admin.clone(), train("2030-02-01")).await.0,
        StatusCode::CONFLICT
    );
    let mut backwards = train("2030-02-02");
    backwards["stops"][2]["distance_km"] = json!(100);
    assert_eq!(
        publish(admin.clone(), backwards).await.0,
        StatusCode::BAD_REQUEST
    );

    let (_, found) = call(
        &app,
        "GET",
        "/v1/search?from=AAA&to=CCC&origin_date=2030-02-01",
        None,
        None,
    )
    .await;
    let journey = &found["journeys"][0];
    assert_eq!(journey["service_name"], "River Express");
    assert_eq!(journey["distance_km"], 500);
    // 5000 + 45*500 = 27500 paise. Tatkal adds 30 percent, then rounds up to 500.
    assert_eq!(
        journey["fares"]["SL"],
        json!({"GENERAL":27500,"TATKAL":36000})
    );
    let (_, stations) = call(&app, "GET", "/v1/stations", None, None).await;
    assert_eq!(stations["stations"].as_array().unwrap().len(), 3);

    let hold = json!({"run_id":created["run_id"],"from_stop":0,"to_stop":2,"passengers":2});
    let (status, held) = call(&app, "POST", "/v1/holds", Some(&buyer), Some(hold)).await;
    assert_eq!(status, StatusCode::OK, "{held}");
    assert_eq!(held["fare_minor"], 55000);
    let booking = format!("/v1/bookings/{}", held["id"].as_str().unwrap());
    // A later price change must not alter an existing hold.
    let price = json!({"base_minor":9999,"per_km_minor":99,"tatkal_percent":30});
    let (status, _) = call(&app, "PUT", "/v1/admin/fares/SL", Some(&admin), Some(price)).await;
    assert_eq!(status, StatusCode::OK);
    let checkout = format!("{booking}/checkout");
    let (status, body) = call(&app, "POST", &checkout, Some(&buyer), None).await;
    assert_eq!(
        (status, &body["code"]),
        (StatusCode::CONFLICT, &json!("travellers_required"))
    );

    let put = |token: String, body: Value| {
        let (app, path) = (app.clone(), format!("{booking}/travellers"));
        async move {
            call(
                &app,
                "PUT",
                &path,
                Some(&token),
                Some(json!({"travellers":body})),
            )
            .await
        }
    };
    let one = json!([{"name":"Asha Rao","age":31}]);
    let two = json!([{"name":"Asha Rao","age":31},{"name":"Dev  Rao","age":4}]);
    assert_eq!(put(buyer.clone(), one).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(
        put(admin.clone(), two.clone()).await.0,
        StatusCode::NOT_FOUND
    );
    let (status, saved) = put(buyer.clone(), two.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(saved["travellers"][1], json!({"name":"Dev Rao","age":4}));
    let (status, payment) = call(&app, "POST", &checkout, Some(&buyer), None).await;
    assert_eq!(
        (status, &payment["amount_minor"]),
        (StatusCode::OK, &json!(55000))
    );
    assert_eq!(put(buyer.clone(), two).await.0, StatusCode::CONFLICT);
    assert_eq!(
        call(&app, "GET", &booking, Some(&buyer), None).await.1["pnr"],
        Value::Null
    );
    f.service.payment_tick(&f.payments(false)).await.unwrap();
    let (_, ticket) = call(&app, "GET", &booking, Some(&buyer), None).await;
    assert_eq!(ticket["state"], "CONFIRMED");
    let pnr = ticket["pnr"].as_str().unwrap();
    assert!(pnr.len() == 10 && pnr.bytes().all(|b| b.is_ascii_digit()));
    // Names stay out of the event stream.
    let leaked: i64 =
        sqlx::query_scalar("SELECT count(*) FROM outbox_events WHERE payload::text ILIKE '%rao%'")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(leaked, 0);
    let (_, seen) = call(&app, "GET", "/v1/admin/overview", Some(&admin), None).await;
    let row = &seen["trains"].as_array().unwrap();
    let row = row.iter().find(|t| t["service_code"] == "RX101").unwrap();
    assert_eq!((&row["seats"], &row["confirmed"]), (&json!(14), &json!(2)));
    assert_eq!(seen["paid_minor"], 55000);
    let email = json!({"email":"asha@example.com","account_id":buyer_id});
    let path = "/v1/admin/tatkal-eligibility";
    let (status, _) = call(&app, "POST", path, Some(&admin), Some(email)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(f.count("tatkal_eligible_accounts").await, 1);
    assert_eq!(f.count("admin_actions").await, 3);
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn names_cannot_change_while_checkout_commits() {
    let f = Fixture::new(8, 120).await;
    let service = f.service.clone().require_travellers(true);
    let held = service
        .hold(f.owner, "race", f.request(0, 3, 1))
        .await
        .unwrap();
    service
        .set_travellers(f.owner, held.id, &[traveller("First Name", 30)])
        .await
        .unwrap();
    // Hold the booking lock as checkout does, and commit its payment while the edit waits.
    let mut tx = f.service.pool().begin().await.unwrap();
    sqlx::query("SELECT id FROM bookings WHERE id=$1 FOR UPDATE")
        .bind(held.id)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO payments(booking_id,attempt_id,amount_minor,state) VALUES($1,$2,10000,'PENDING')")
        .bind(held.id)
        .bind(Uuid::new_v4())
        .execute(&mut *tx)
        .await
        .unwrap();
    let (editor, owner) = (service.clone(), f.owner);
    let edit = tokio::spawn(async move {
        editor
            .set_travellers(owner, held.id, &[traveller("Second Name", 40)])
            .await
    });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!edit.is_finished());
    tx.commit().await.unwrap();
    assert!(matches!(
        edit.await.unwrap(),
        Err(Error::TransitionConflict)
    ));
    let kept = service.get(f.owner, held.id).await.unwrap();
    assert_eq!(kept.travellers[0]["name"], "First Name");
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn cleanup_removes_only_finished_old_records() {
    let f = Fixture::new(2, 120).await;
    let pool = f.service.pool();
    let live = railway_api::sessions::issue(pool, f.owner).await.unwrap();
    railway_api::sessions::issue(pool, f.owner).await.unwrap();
    sqlx::query("UPDATE api_sessions SET expires_at=now()-interval '2 days' WHERE token_hash<>sha256($1::text::bytea)")
        .bind(&live)
        .execute(pool)
        .await
        .unwrap();
    f.service
        .hold(f.owner, "a", f.request(0, 3, 1))
        .await
        .unwrap();
    f.service
        .hold(f.owner, "b", f.request(0, 3, 1))
        .await
        .unwrap();
    sqlx::query("UPDATE outbox_events SET created_at=now()-interval '90 days'")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE outbox_events SET published_at=now()-interval '40 days'
         WHERE event_id=(SELECT event_id FROM outbox_events LIMIT 1)",
    )
    .execute(pool)
    .await
    .unwrap();
    assert_eq!(maintenance::purge(pool, true).await.unwrap(), 2);
    assert_eq!(f.count("api_sessions").await, 1);
    assert_eq!(f.count("outbox_events").await, 1, "unpublished events stay");
    // Without Kafka nothing will ever publish them.
    assert_eq!(maintenance::purge(pool, false).await.unwrap(), 1);
    assert_eq!(f.count("outbox_events").await, 0);
    assert_eq!(f.count("bookings").await, 2);
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn a_stranger_cannot_lock_an_owner_out_or_guess_in_parallel() {
    let f = Fixture::new(1, 120).await;
    let pool = f.service.pool().clone();
    accounts::register(&pool, "Asha Rao", "asha@example.com", "long enough 1")
        .await
        .unwrap();
    let from = |last: u8, password: &'static str| {
        let pool = pool.clone();
        async move {
            let network = std::net::Ipv4Addr::new(192, 0, 2, last).into();
            accounts::login(&pool, "asha@example.com", password, network).await
        }
    };
    // A burst that includes the right password gets no more tries than a slow guesser.
    let guesses = futures_util::future::join_all((0..12).map(|_| from(1, "wrong password")));
    assert!(guesses.await.iter().all(Result::is_err));
    let counted: i32 = sqlx::query_scalar("SELECT failures FROM sign_in_failures")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(counted, 5);
    assert!(from(1, "long enough 1").await.is_err());
    from(2, "long enough 1").await.unwrap();
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn unfinished_uploads_do_not_occupy_booking_slots() {
    let f = Fixture::new(1, 120).await;
    let app = app(&f);
    let token = railway_api::sessions::issue(f.service.pool(), f.owner)
        .await
        .unwrap();
    let mut stalled = tokio::task::JoinSet::new();
    for i in 0..40 {
        let request = Request::post("/v1/holds")
            .header("authorization", format!("Bearer {token}"))
            .header("idempotency-key", format!("slow-{i}"))
            .header("content-type", "application/json")
            .body(Body::from_stream(futures_util::stream::pending::<
                Result<Vec<u8>, std::io::Error>,
            >()))
            .unwrap();
        stalled.spawn(app.clone().oneshot(request));
    }
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let (status, _) = call(&app, "GET", "/v1/me/trips", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    stalled.abort_all();
    let large = json!({"padding":"x".repeat(70_000)});
    let (status, _) = call(&app, "POST", "/v1/holds", Some(&token), Some(large)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn a_partly_priced_route_cannot_be_booked_for_the_flat_price() {
    let f = Fixture::new(2, 120).await;
    sqlx::query(
        "INSERT INTO run_stops(run_id,stop_index,station_code,departure_at,distance_km) VALUES
         ($1,0,'AAA','2030-01-01 21:00+05:30',0),($1,1,'BBB','2030-01-01 22:00+05:30',NULL),
         ($1,3,'CCC','2030-01-02 06:00+05:30',500)",
    )
    .bind(f.run)
    .execute(f.service.pool())
    .await
    .unwrap();
    let priced = f.service.hold(f.owner, "priced", f.request(0, 3, 1)).await;
    assert_eq!(priced.unwrap().fare_minor, Some(27500));
    let unpriced = f
        .service
        .hold(f.owner, "unpriced", f.request(0, 1, 1))
        .await;
    assert!(matches!(unpriced, Err(Error::FareUnavailable)));
    assert_eq!(f.count("bookings").await, 1);
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn operators_can_remove_an_administrator_and_free_an_address() {
    let f = Fixture::new(1, 120).await;
    let (app, pool) = (app(&f), f.service.pool());
    let mut gated = train("2030-03-01");
    gated["waiting_room"] =
        json!({"grants_per_second":8,"capacity":100,"opens_at":"2030-02-20T10:00:00+05:30"});
    let (id, token) = accounts::register(pool, "Op Erator", "op@example.com", "long enough 1")
        .await
        .unwrap();
    accounts::grant_admin(pool, "op@example.com", id)
        .await
        .unwrap();
    let path = "/v1/admin/trains";
    let (status, _) = call(&app, "POST", path, Some(&token), Some(gated)).await;
    assert_eq!(status, StatusCode::CREATED);
    // The new train is never bookable without the waiting room.
    assert_eq!(f.count("sales").await, 1);
    accounts::revoke_admin(pool, "op@example.com")
        .await
        .unwrap();
    let overview = "/v1/admin/overview";
    let (status, _) = call(&app, "GET", overview, Some(&token), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let network = std::net::Ipv4Addr::LOCALHOST.into();
    let (_, again) = accounts::login(pool, "op@example.com", "long enough 1", network)
        .await
        .unwrap();
    let (status, _) = call(&app, "GET", overview, Some(&again), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    accounts::release_email(pool, "op@example.com")
        .await
        .unwrap();
    let (owner, _) = accounts::register(pool, "Real Owner", "op@example.com", "long enough 2")
        .await
        .unwrap();
    assert_ne!(owner, id);
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn a_health_check_from_the_proxy_address_needs_no_visitor_address() {
    use railway_api::traffic::{AddressSource, TrustedProxy};
    let f = Fixture::new(1, 120).await;
    let app = http::router(
        f.service.clone(),
        None,
        Default::default(),
        f.service.pool().clone(),
        TrustedProxy::new("127.0.0.1", AddressSource::RealIp),
    );
    let mut request = Request::get("/health/ready").body(Body::empty()).unwrap();
    let peer = std::net::SocketAddr::from(([127, 0, 0, 1], 4000));
    request
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(peer));
    assert_eq!(app.oneshot(request).await.unwrap().status(), StatusCode::OK);
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn cancelled_payments_cannot_pile_up_for_the_shared_worker() {
    let f = Fixture::new(8, 120).await;
    let mut last = None;
    for i in 0..4 {
        let key = format!("pay-{i}");
        let held = f.service.hold(f.owner, &key, f.request(0, 3, 1)).await;
        let id = held.unwrap().id;
        let paid = f.service.checkout(f.owner, id).await;
        if i == 3 {
            assert!(matches!(paid, Err(Error::AccountLimit)));
            last = Some(id);
            break;
        }
        paid.unwrap();
        // The provider was contacted, so only the worker may close this one.
        sqlx::query("UPDATE payments SET charge_started_at=now() WHERE booking_id=$1")
            .bind(id)
            .execute(f.service.pool())
            .await
            .unwrap();
        f.service.cancel(f.owner, id).await.unwrap();
    }
    sqlx::query("UPDATE payments SET state='FAILED'")
        .execute(f.service.pool())
        .await
        .unwrap();
    f.service.checkout(f.owner, last.unwrap()).await.unwrap();
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn a_new_password_signs_out_everyone_who_knew_the_old_one() {
    let f = Fixture::new(1, 120).await;
    let (app, pool) = (app(&f), f.service.pool());
    let network = std::net::Ipv4Addr::LOCALHOST.into();
    let (_, mine) = accounts::register(pool, "Asha Rao", "asha@example.com", "long enough 1")
        .await
        .unwrap();
    let (_, stolen) = accounts::login(pool, "asha@example.com", "long enough 1", network)
        .await
        .unwrap();
    let path = "/v1/me/password";
    for (current, new, expected) in [
        (
            "not the password",
            "long enough 2",
            StatusCode::UNAUTHORIZED,
        ),
        ("long enough 1", "short", StatusCode::BAD_REQUEST),
        ("long enough 1", "long enough 2", StatusCode::OK),
    ] {
        let body = json!({"current":current,"new":new});
        let (status, answer) = call(&app, "PUT", path, Some(&mine), Some(body)).await;
        assert_eq!(status, expected);
        if status == StatusCode::OK {
            let fresh = answer["token"].as_str().unwrap();
            let (status, _) = call(&app, "GET", "/v1/me", Some(fresh), None).await;
            assert_eq!(status, StatusCode::OK);
        }
    }
    for old in [&mine, &stolen] {
        let (status, _) = call(&app, "GET", "/v1/me", Some(old), None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let old = accounts::login(pool, "asha@example.com", "long enough 1", network).await;
    assert!(matches!(old, Err(Error::LoginFailed)));
    accounts::login(pool, "asha@example.com", "long enough 2", network)
        .await
        .unwrap();
    f.clean().await;
}
