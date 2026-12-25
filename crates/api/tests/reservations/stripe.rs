//! Runs against a local imitation. It follows Stripe's documented behaviour but does
//! not prove the real service behaves the same way.
use super::{Body, Error, Fixture, Request, Reservations, StatusCode, Uuid, http};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::HeaderMap,
    routing::{get, post},
};
use hmac::{Hmac, Mac};
use railway_api::stripe::{Settings, StripeProvider};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tower::ServiceExt;

const SIGNING: &str = "whsec_imitation";

#[derive(Default)]
struct Ledger {
    intents: HashMap<String, Value>,
    keys: HashMap<String, String>,
    calls: Vec<String>,
    /// Do the work for the next call to this action, then fail to answer.
    lose_answer: Option<&'static str>,
}

#[derive(Clone, Default)]
struct Imitation(Arc<Mutex<Ledger>>);

type Reply = (StatusCode, Json<Value>);

impl Imitation {
    async fn start(&self) -> String {
        let app = Router::new()
            .route("/v1/payment_intents", post(create))
            .route("/v1/payment_intents/{id}", get(read))
            .route("/v1/payment_intents/{id}/{action}", post(act))
            .route("/v1/refunds", post(refund))
            .with_state(self.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        address
    }

    /// What the customer does inside Stripe's form.
    fn customer(&self, status: &str) {
        for intent in self.0.lock().unwrap().intents.values_mut() {
            intent["status"] = json!(status);
        }
    }

    fn only(&self) -> Value {
        let ledger = self.0.lock().unwrap();
        assert_eq!(ledger.intents.len(), 1);
        ledger.intents.values().next().unwrap().clone()
    }

    fn count(&self, action: &str) -> usize {
        let ledger = self.0.lock().unwrap();
        ledger.calls.iter().filter(|c| *c == action).count()
    }

    fn answer(ledger: &mut Ledger, action: &str, body: Value) -> Reply {
        ledger.calls.push(action.into());
        if ledger.lose_answer
            == Some(match action {
                "capture" => "capture",
                "create" => "create",
                "refund" => "refund",
                _ => "",
            })
        {
            ledger.lose_answer = None;
            return (StatusCode::BAD_GATEWAY, Json(json!({})));
        }
        (StatusCode::OK, Json(body))
    }
}

fn form(body: &str) -> HashMap<String, String> {
    let url = reqwest::Url::parse(&format!("http://form/?{body}")).unwrap();
    url.query_pairs().into_owned().collect()
}

async fn create(State(s): State<Imitation>, headers: HeaderMap, body: String) -> Reply {
    assert_eq!(headers["authorization"], "Bearer sk_test_imitation");
    assert_eq!(headers["stripe-version"], "2026-12-16.endive");
    let form = form(&body);
    assert_eq!(form["capture_method"], "manual");
    assert_eq!(form["currency"], "inr");
    let mut ledger = s.0.lock().unwrap();
    let next = format!("pi_{}", ledger.intents.len() + 1);
    let key = headers["idempotency-key"].to_str().unwrap().to_owned();
    let id = ledger.keys.entry(key).or_insert(next).clone();
    let amount: i64 = form["amount"].parse().unwrap();
    let intent = ledger
        .intents
        .entry(id.clone())
        .or_insert_with(|| {
            json!({"id":id,"status":"requires_payment_method","amount":amount,"currency":"inr",
                   "client_secret":format!("{id}_secret_x"),"latest_charge":null})
        })
        .clone();
    Imitation::answer(&mut ledger, "create", intent)
}

async fn read(State(s): State<Imitation>, Path(id): Path<String>) -> Reply {
    let mut ledger = s.0.lock().unwrap();
    let intent = ledger.intents[&id].clone();
    Imitation::answer(&mut ledger, "read", intent)
}

async fn act(State(s): State<Imitation>, Path((id, action)): Path<(String, String)>) -> Reply {
    let mut ledger = s.0.lock().unwrap();
    let intent = ledger.intents.get_mut(&id).unwrap();
    let status = intent["status"].as_str().unwrap().to_owned();
    match (action.as_str(), status.as_str()) {
        ("capture", "requires_capture") => {
            intent["status"] = json!("succeeded");
            intent["amount_received"] = intent["amount"].clone();
            intent["latest_charge"] = json!({"id":"ch_1","amount_refunded":0});
        }
        ("cancel", "succeeded" | "canceled") | ("capture", _) => {
            ledger.calls.push(format!("{action} refused"));
            return (StatusCode::BAD_REQUEST, Json(json!({"error":{}})));
        }
        ("cancel", _) => intent["status"] = json!("canceled"),
        _ => panic!("unexpected {action}"),
    }
    let body = intent.clone();
    Imitation::answer(&mut ledger, &action, body)
}

async fn refund(State(s): State<Imitation>, body: String) -> Reply {
    let form = form(&body);
    let mut ledger = s.0.lock().unwrap();
    let intent = ledger.intents.get_mut(&form["payment_intent"]).unwrap();
    assert_eq!(intent["status"], "succeeded");
    let before = intent["latest_charge"]["amount_refunded"].as_i64().unwrap();
    let total = before + form["amount"].parse::<i64>().unwrap();
    intent["latest_charge"]["amount_refunded"] = json!(total);
    Imitation::answer(
        &mut ledger,
        "refund",
        json!({"id":"re_1","status":"pending"}),
    )
}

struct Shop {
    f: Fixture,
    stripe: Imitation,
    provider: Arc<StripeProvider>,
    service: Reservations,
    booking: Uuid,
}

impl Shop {
    async fn new() -> Self {
        let f = Fixture::new(1, 120).await;
        let stripe = Imitation::default();
        // Real cards need a real fare. This one comes to 10000 paise.
        sqlx::query(
            "INSERT INTO run_stops(run_id,stop_index,station_code,distance_km)
             VALUES ($1,0,'AAA',0),($1,3,'CCC',111)",
        )
        .bind(f.run)
        .execute(f.service.pool())
        .await
        .unwrap();
        let settings = Settings {
            secret_key: "sk_test_imitation".into(),
            publishable_key: "pk_test_imitation".into(),
            webhook_secret: SIGNING.into(),
            allow_live: false,
            api_base: Some(stripe.start().await),
        };
        let provider = StripeProvider::new(f.service.pool().clone(), settings).unwrap();
        let provider = Arc::new(provider);
        let service = f.service.clone().with_stripe(provider.clone());
        let held = service
            .hold(f.owner, "card", f.request(0, 3, 1))
            .await
            .unwrap();
        Self {
            f,
            stripe,
            provider,
            service,
            booking: held.id,
        }
    }

    async fn secret(&self) -> Option<String> {
        let opened = self.service.open_payment(self.f.owner, self.booking).await;
        opened.unwrap().client_secret
    }

    /// One worker pass, ignoring retry delays.
    async fn work(&self) {
        sqlx::query("UPDATE payments SET retry_after=now()")
            .execute(self.service.pool())
            .await
            .unwrap();
        self.service.payment_tick(&*self.provider).await.unwrap();
    }

    async fn states(&self) -> (String, String) {
        sqlx::query_as(
            "SELECT b.state,p.state FROM bookings b JOIN payments p ON p.booking_id=b.id WHERE b.id=$1",
        )
        .bind(self.booking)
        .fetch_one(self.service.pool())
        .await
        .unwrap()
    }

    async fn expect(&self, booking: &str, payment: &str) {
        assert_eq!(self.states().await, (booking.into(), payment.into()));
    }
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn an_approved_card_is_charged_once_and_refunded_on_cancellation() {
    let shop = Shop::new().await;
    let secret = shop.secret().await.unwrap();
    // Reopening the page resumes the same payment.
    assert_eq!(shop.secret().await.unwrap(), secret);
    for waiting in ["requires_payment_method", "requires_action", "processing"] {
        shop.stripe.customer(waiting);
        shop.work().await;
        shop.expect("HELD", "PENDING").await;
    }
    assert_eq!(shop.stripe.count("capture"), 0);
    shop.stripe.customer("requires_capture");
    // The form is finished, so nothing more is handed to the browser.
    assert_eq!(shop.secret().await, None);
    shop.work().await;
    shop.expect("CONFIRMED", "PAID").await;
    shop.work().await;
    assert_eq!(shop.stripe.count("capture"), 1);
    assert_eq!(shop.stripe.only()["amount_received"], 10000);
    shop.service
        .cancel(shop.f.owner, shop.booking)
        .await
        .unwrap();
    shop.work().await;
    shop.expect("CANCELLED", "REFUNDED").await;
    assert_eq!(shop.stripe.count("refund"), 1);
    shop.f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn nobody_is_charged_after_the_seats_are_gone() {
    // The customer may leave the form open, or approve just after the hold ends.
    for late in [
        "requires_payment_method",
        "requires_action",
        "requires_capture",
    ] {
        for cancelled in [false, true] {
            let shop = Shop::new().await;
            shop.secret().await.unwrap();
            shop.stripe.customer(late);
            if cancelled {
                shop.service
                    .cancel(shop.f.owner, shop.booking)
                    .await
                    .unwrap();
            } else {
                shop.f.force_due(shop.booking).await;
                shop.service.expire_due().await.unwrap();
            }
            let rival = shop.f.request(0, 3, 1);
            shop.service
                .hold(Uuid::new_v4(), "rival", rival)
                .await
                .unwrap();
            shop.work().await;
            let booking = if cancelled { "CANCELLED" } else { "EXPIRED" };
            shop.expect(booking, "FAILED").await;
            assert_eq!(shop.stripe.only()["status"], "canceled");
            assert_eq!(shop.stripe.count("capture"), 0);
            shop.f.clean().await;
        }
    }
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn lost_answers_never_charge_twice() {
    let shop = Shop::new().await;
    shop.stripe.0.lock().unwrap().lose_answer = Some("create");
    let lost = shop.service.open_payment(shop.f.owner, shop.booking).await;
    assert!(matches!(lost, Err(Error::PaymentProvider(_))));
    shop.work().await;
    shop.expect("HELD", "PENDING").await;
    shop.secret().await.unwrap();
    shop.stripe.only();
    shop.stripe.customer("requires_capture");
    shop.stripe.0.lock().unwrap().lose_answer = Some("capture");
    shop.work().await;
    shop.expect("HELD", "PENDING").await;
    // A new worker only has the database, and finds the money already taken.
    let restarted = Reservations::new(shop.service.pool().clone(), 120).unwrap();
    sqlx::query("UPDATE payments SET retry_after=now()")
        .execute(restarted.pool())
        .await
        .unwrap();
    restarted.payment_tick(&*shop.provider).await.unwrap();
    shop.expect("CONFIRMED", "PAID").await;
    assert_eq!(shop.stripe.count("capture"), 1);
    shop.service
        .cancel(shop.f.owner, shop.booking)
        .await
        .unwrap();
    shop.stripe.0.lock().unwrap().lose_answer = Some("refund");
    shop.work().await;
    shop.expect("CANCELLED", "REFUND_PENDING").await;
    shop.work().await;
    shop.expect("CANCELLED", "REFUNDED").await;
    assert_eq!(shop.stripe.count("refund"), 1);
    shop.f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn money_taken_after_the_hold_ended_is_returned() {
    let shop = Shop::new().await;
    shop.secret().await.unwrap();
    shop.stripe.customer("requires_capture");
    shop.stripe.0.lock().unwrap().lose_answer = Some("capture");
    shop.work().await;
    shop.f.force_due(shop.booking).await;
    shop.service.expire_due().await.unwrap();
    shop.work().await;
    shop.expect("EXPIRED", "REFUND_PENDING").await;
    shop.work().await;
    shop.expect("EXPIRED", "REFUNDED").await;
    shop.f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn signed_events_settle_at_once_and_forged_ones_do_nothing() {
    let shop = Shop::new().await;
    shop.secret().await.unwrap();
    let pool = shop.service.pool();
    let app = http::router(
        shop.service.clone(),
        None,
        Default::default(),
        pool.clone(),
        None,
    );
    let id = shop.stripe.only()["id"].as_str().unwrap().to_owned();
    let body = json!({"id":"evt_1","type":"payment_intent.amount_capturable_updated",
                      "data":{"object":{"id":id}}})
    .to_string();
    let send = |secret: &str, at: i64, body: String| {
        let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(format!("{at}.{body}").as_bytes());
        let signature = format!("t={at},v1={}", hex::encode(mac.finalize().into_bytes()));
        let request = Request::post("/v1/stripe/webhooks")
            .header("stripe-signature", signature)
            .body(Body::from(body))
            .unwrap();
        let app = app.clone();
        async move { app.oneshot(request).await.unwrap().status() }
    };
    let due = || async {
        sqlx::query_scalar::<_, bool>("SELECT retry_after<=clock_timestamp() FROM payments")
            .fetch_one(pool)
            .await
            .unwrap()
    };
    sqlx::query("UPDATE payments SET retry_after=now()+interval '1 hour'")
        .execute(pool)
        .await
        .unwrap();
    let now = chrono::Utc::now().timestamp();
    assert_eq!(
        send("whsec_forged", now, body.clone()).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        send(SIGNING, now - 3600, body.clone()).await,
        StatusCode::BAD_REQUEST
    );
    assert!(!due().await);
    // The event claims success early. The worker believes only Stripe itself.
    assert_eq!(
        send(SIGNING, now, body.clone()).await,
        StatusCode::NO_CONTENT
    );
    assert!(due().await);
    shop.service.payment_tick(&*shop.provider).await.unwrap();
    shop.expect("HELD", "PENDING").await;
    shop.stripe.customer("requires_capture");
    for _ in 0..3 {
        assert_eq!(
            send(SIGNING, now, body.clone()).await,
            StatusCode::NO_CONTENT
        );
        shop.service.payment_tick(&*shop.provider).await.unwrap();
    }
    shop.expect("CONFIRMED", "PAID").await;
    assert_eq!(shop.stripe.count("capture"), 1);
    // A bank rejects the refund later, so the money is due again.
    let owner = shop.f.owner;
    shop.service.cancel(owner, shop.booking).await.unwrap();
    shop.work().await;
    shop.expect("CANCELLED", "REFUNDED").await;
    let failed =
        json!({"type":"refund.failed","data":{"object":{"id":"re_1","payment_intent":id}}});
    let failed = failed.to_string();
    assert_eq!(send(SIGNING, now, failed).await, StatusCode::NO_CONTENT);
    shop.expect("CANCELLED", "REFUND_PENDING").await;
    let unknown = body.replace(&id, "pi_someone_else");
    assert_eq!(send(SIGNING, now, unknown).await, StatusCode::NO_CONTENT);
    shop.f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn a_dashboard_refund_cancels_the_ticket_and_workers_settle_only_their_own() {
    let shop = Shop::new().await;
    shop.secret().await.unwrap();
    // A simulated worker still running during a switch must not confirm this.
    sqlx::query("UPDATE payments SET retry_after=now()")
        .execute(shop.service.pool())
        .await
        .unwrap();
    let simulated = shop.f.payments(false);
    assert_eq!(shop.service.payment_tick(&simulated).await.unwrap(), 0);
    shop.expect("HELD", "PENDING").await;
    shop.stripe.customer("requires_capture");
    shop.work().await;
    shop.expect("CONFIRMED", "PAID").await;
    let reference = shop.stripe.only()["id"].as_str().unwrap().to_owned();
    // An event without a refund changes nothing.
    shop.service.wake_payment(&reference).await.unwrap();
    shop.work().await;
    shop.expect("CONFIRMED", "PAID").await;
    for intent in shop.stripe.0.lock().unwrap().intents.values_mut() {
        intent["latest_charge"]["amount_refunded"] = json!(10000);
    }
    shop.service.wake_payment(&reference).await.unwrap();
    shop.work().await;
    shop.expect("CANCELLED", "REFUNDED").await;
    let rival = shop.f.request(0, 3, 1);
    shop.service
        .hold(Uuid::new_v4(), "rival", rival)
        .await
        .unwrap();
    shop.f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn a_cancellation_charge_is_kept_from_the_card_refund_exactly_once() {
    let mut shop = Shop::new().await;
    shop.service = shop.service.cancellation_charges(true);
    sqlx::query("UPDATE bookings SET fare_minor=50000")
        .execute(shop.service.pool())
        .await
        .unwrap();
    shop.secret().await.unwrap();
    shop.stripe.customer("requires_capture");
    shop.work().await;
    shop.expect("CONFIRMED", "PAID").await;
    shop.service
        .cancel(shop.f.owner, shop.booking)
        .await
        .unwrap();
    // Stripe makes the refund, but its answer is lost.
    shop.stripe.0.lock().unwrap().lose_answer = Some("refund");
    shop.work().await;
    shop.expect("CANCELLED", "REFUND_PENDING").await;
    shop.work().await;
    shop.expect("CANCELLED", "REFUNDED").await;
    shop.work().await;
    assert_eq!(shop.stripe.count("refund"), 1);
    // Sleeper keeps a flat 120 rupees this long before departure.
    let charge = &shop.stripe.only()["latest_charge"];
    assert_eq!(charge["amount_refunded"], 38000);
    shop.f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn money_already_returned_counts_towards_the_cancellation_refund() {
    let mut shop = Shop::new().await;
    shop.service = shop.service.cancellation_charges(true);
    sqlx::query("UPDATE bookings SET fare_minor=50000")
        .execute(shop.service.pool())
        .await
        .unwrap();
    shop.secret().await.unwrap();
    shop.stripe.customer("requires_capture");
    shop.work().await;
    shop.expect("CONFIRMED", "PAID").await;
    // Staff return part of the fare on Stripe's own pages.
    for intent in shop.stripe.0.lock().unwrap().intents.values_mut() {
        intent["latest_charge"]["amount_refunded"] = json!(5000);
    }
    shop.service
        .cancel(shop.f.owner, shop.booking)
        .await
        .unwrap();
    shop.work().await;
    shop.expect("CANCELLED", "REFUNDED").await;
    // The passenger is due 380 rupees in all, not 380 more.
    let charge = &shop.stripe.only()["latest_charge"];
    assert_eq!(charge["amount_refunded"], 38000);
    shop.f.clean().await;
}
