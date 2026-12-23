//! Card payments through Stripe. The customer approves the card in Stripe's own form,
//! which only reserves the money. The payment worker takes it once the seats are
//! checked again, and otherwise cancels the approval.
use crate::payment_provider::{
    CURRENCY, Observation, Outcome, PaymentOrder, PaymentProvider, ProviderError,
};
use hmac::{Hmac, Mac};
use reqwest::{Client, Method, StatusCode, Url};
use serde::Deserialize;
use sha2::Sha256;
use sqlx::PgPool;
use std::time::Duration;
use tokio::sync::{Semaphore, SemaphorePermit};
use uuid::Uuid;

// Keep on the same release train as the Stripe.js address in web/src/stripe.ts.
const API_VERSION: &str = "2026-12-16.endive";
const SIGNATURE_AGE_SECONDS: i64 = 300;

pub struct Settings {
    pub secret_key: String,
    pub publishable_key: String,
    pub webhook_secret: String,
    /// Real money needs a separate decision from having a live key.
    pub allow_live: bool,
    /// Replaced only by local tests.
    pub api_base: Option<String>,
}

pub struct StripeProvider {
    client: Client,
    base: Url,
    secret_key: String,
    publishable_key: String,
    webhook_secret: String,
    pool: PgPool,
    // Checkout waits on Stripe inside a shared booking slot, so keep these few.
    checkouts: Semaphore,
}

#[derive(Deserialize)]
struct Intent {
    id: String,
    status: String,
    amount: i64,
    #[serde(default)]
    amount_received: i64,
    currency: String,
    client_secret: Option<String>,
    latest_charge: Option<Charge>,
}

#[derive(Deserialize)]
struct Charge {
    #[serde(default)]
    amount_refunded: i64,
}

#[derive(Deserialize)]
struct Refund {
    status: String,
}

#[derive(Deserialize)]
struct Event {
    #[serde(rename = "type")]
    kind: String,
    data: EventData,
}

#[derive(Deserialize)]
struct EventData {
    object: EventObject,
}

#[derive(Deserialize)]
struct EventObject {
    id: String,
    payment_intent: Option<String>,
}

impl Intent {
    fn observation(&self) -> Result<Observation, ProviderError> {
        let (outcome, amount_minor) = match self.status.as_str() {
            "requires_payment_method"
            | "requires_confirmation"
            | "requires_action"
            | "processing" => (Outcome::AwaitingCustomer, self.amount),
            "requires_capture" => (Outcome::Authorized, self.amount),
            "canceled" => (Outcome::Declined, self.amount),
            "succeeded" => {
                let refunded = self
                    .latest_charge
                    .as_ref()
                    .is_some_and(|charge| charge.amount_refunded >= self.amount_received);
                let outcome = if refunded {
                    Outcome::Refunded
                } else {
                    Outcome::Captured
                };
                (outcome, self.amount_received)
            }
            _ => return Err(ProviderError::UnrecognizedOutcome),
        };
        let mut currency = [0; 3];
        let code = self.currency.to_uppercase();
        if code.len() != 3 {
            return Err(ProviderError::UnrecognizedOutcome);
        }
        currency.copy_from_slice(code.as_bytes());
        Ok(Observation {
            amount_minor,
            currency,
            outcome,
        })
    }
}

impl StripeProvider {
    pub fn new(pool: PgPool, settings: Settings) -> Result<Self, &'static str> {
        let test = |key: &str, kinds: [&str; 2]| kinds.iter().any(|kind| key.starts_with(kind));
        let live = if test(&settings.secret_key, ["sk_test_", "rk_test_"]) {
            false
        } else if test(&settings.secret_key, ["sk_live_", "rk_live_"]) {
            true
        } else {
            return Err("STRIPE_SECRET_KEY is not a Stripe secret key");
        };
        let expected = if live { "pk_live_" } else { "pk_test_" };
        if !settings.publishable_key.starts_with(expected) {
            return Err("STRIPE_PUBLISHABLE_KEY must match the mode of STRIPE_SECRET_KEY");
        }
        if live && !settings.allow_live {
            return Err("live Stripe keys need STRIPE_ALLOW_LIVE=true");
        }
        if !settings.webhook_secret.starts_with("whsec_") {
            return Err("STRIPE_WEBHOOK_SECRET must start with whsec_");
        }
        let base = match settings.api_base {
            None => Url::parse("https://api.stripe.com").expect("valid address"),
            Some(base) => {
                let base = Url::parse(&base).map_err(|_| "STRIPE_API_BASE is not an address")?;
                // A test address must never receive a real key or leave this machine.
                if live || base.host_str() != Some("127.0.0.1") {
                    return Err("STRIPE_API_BASE is only for local tests on 127.0.0.1");
                }
                base
            }
        };
        let client = Client::builder()
            .timeout(Duration::from_secs(4))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| "Stripe client could not start")?;
        Ok(Self {
            client,
            base,
            secret_key: settings.secret_key,
            publishable_key: settings.publishable_key,
            webhook_secret: settings.webhook_secret,
            pool,
            checkouts: Semaphore::new(8),
        })
    }

    /// Held while checkout talks to Stripe.
    pub(crate) async fn checkout_slot(&self) -> Result<SemaphorePermit<'_>, ProviderError> {
        let slot = tokio::time::timeout(Duration::from_secs(2), self.checkouts.acquire());
        slot.await
            .map_err(|_| ProviderError::Unavailable)?
            .map_err(|_| ProviderError::Unavailable)
    }

    pub fn publishable_key(&self) -> &str {
        &self.publishable_key
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        key: Option<String>,
        form: &[(&str, String)],
    ) -> Result<reqwest::Response, ProviderError> {
        let url = self.base.join(path).expect("Stripe IDs are checked");
        let mut request = self
            .client
            .request(method, url)
            .bearer_auth(&self.secret_key)
            .header("stripe-version", API_VERSION);
        if let Some(key) = key {
            request = request.header("idempotency-key", key).form(form);
        }
        let response = request
            .send()
            .await
            .map_err(|_| ProviderError::Unavailable)?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        // Stripe names the problem in its request log. The body can hold customer data.
        let request_id = response
            .headers()
            .get("request-id")
            .and_then(|id| id.to_str().ok())
            .unwrap_or("unknown");
        tracing::warn!(%status, request_id, "Stripe refused a request");
        Err(
            if status.is_server_error()
                || [
                    StatusCode::TOO_MANY_REQUESTS,
                    StatusCode::UNAUTHORIZED,
                    StatusCode::FORBIDDEN,
                ]
                .contains(&status)
            {
                ProviderError::Unavailable
            } else {
                ProviderError::Refused
            },
        )
    }

    async fn intent(
        &self,
        method: Method,
        path: &str,
        key: Option<String>,
        form: &[(&str, String)],
    ) -> Result<Intent, ProviderError> {
        self.call(method, path, key, form)
            .await?
            .json()
            .await
            .map_err(|_| ProviderError::Unavailable)
    }

    async fn reference(&self, attempt: Uuid) -> Result<Option<String>, ProviderError> {
        let reference: Option<Option<String>> =
            sqlx::query_scalar("SELECT provider_ref FROM payments WHERE attempt_id=$1")
                .bind(attempt)
                .fetch_optional(&self.pool)
                .await
                .map_err(ProviderError::Ledger)?;
        Ok(reference.flatten())
    }

    async fn find(&self, reference: &str) -> Result<Intent, ProviderError> {
        let path = format!("/v1/payment_intents/{reference}?expand[]=latest_charge");
        self.intent(Method::GET, &path, None, &[]).await
    }

    /// Repeating this with one attempt returns the same Stripe payment.
    pub(crate) async fn create(&self, order: PaymentOrder) -> Result<String, ProviderError> {
        let form = [
            ("amount", order.amount_minor.to_string()),
            (
                "currency",
                String::from_utf8_lossy(&order.currency).to_lowercase(),
            ),
            ("capture_method", "manual".into()),
            ("allowed_payment_method_types[]", "card".into()),
            ("metadata[attempt_id]", order.attempt_id.to_string()),
        ];
        let key = Some(format!("create-{}", order.attempt_id));
        let intent = self
            .intent(Method::POST, "/v1/payment_intents", key, &form)
            .await?;
        // This becomes part of later addresses, so accept only the documented shape.
        let valid = intent.id.starts_with("pi_")
            && intent.id.len() <= 255
            && intent
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_');
        if !valid || intent.amount != order.amount_minor {
            return Err(ProviderError::UnrecognizedOutcome);
        }
        Ok(intent.id)
    }

    /// The browser needs this to show the card form. It works for one payment only.
    pub(crate) async fn client_secret(
        &self,
        reference: &str,
    ) -> Result<Option<String>, ProviderError> {
        let intent = self.find(reference).await?;
        let waiting = intent.observation()?.outcome == Outcome::AwaitingCustomer;
        Ok(intent.client_secret.filter(|_| waiting))
    }

    /// Check the signature and its age, then return the payment that changed.
    /// The event only says where to look. The worker reads the real state itself.
    pub(crate) fn changed_payment(
        &self,
        header: &str,
        body: &[u8],
        now: i64,
    ) -> Result<Option<Changed>, InvalidEvent> {
        let mut signed_at = None;
        let mut signatures = Vec::new();
        for part in header.split(',') {
            match part.trim().split_once('=') {
                Some(("t", value)) => signed_at = value.parse::<i64>().ok(),
                Some(("v1", value)) => signatures.extend(hex::decode(value)),
                _ => {}
            }
        }
        let signed_at = signed_at.ok_or(InvalidEvent)?;
        if now.abs_diff(signed_at) > SIGNATURE_AGE_SECONDS as u64 {
            return Err(InvalidEvent);
        }
        let mut mac = Hmac::<Sha256>::new_from_slice(self.webhook_secret.as_bytes())
            .expect("HMAC accepts all key lengths");
        mac.update(signed_at.to_string().as_bytes());
        mac.update(b".");
        mac.update(body);
        if !signatures
            .iter()
            .any(|signature| mac.clone().verify_slice(signature).is_ok())
        {
            return Err(InvalidEvent);
        }
        let event: Event = match serde_json::from_slice(body) {
            Ok(event) => event,
            // Signed, but not about a payment.
            Err(_) => return Ok(None),
        };
        let object = event.data.object;
        Ok(if event.kind.starts_with("payment_intent.") {
            Some(Changed::Payment(object.id))
        } else if event.kind == "charge.dispute.created" {
            tracing::error!(
                payment = object.payment_intent,
                "a customer disputed a charge; answer it in Stripe"
            );
            None
        } else if event.kind == "refund.failed" {
            object.payment_intent.map(Changed::RefundFailed)
        } else {
            object.payment_intent.map(Changed::Payment)
        })
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum Changed {
    Payment(String),
    RefundFailed(String),
}

#[derive(Debug, PartialEq)]
pub(crate) struct InvalidEvent;

impl PaymentProvider for StripeProvider {
    fn name(&self) -> &'static str {
        "stripe"
    }

    fn customer_approves(&self) -> bool {
        true
    }

    async fn observe(&self, attempt: Uuid) -> Result<Option<Observation>, ProviderError> {
        match self.reference(attempt).await? {
            None => Ok(None),
            Some(reference) => self.find(&reference).await?.observation().map(Some),
        }
    }

    async fn capture(&self, order: PaymentOrder) -> Result<(), ProviderError> {
        let Some(reference) = self.reference(order.attempt_id).await? else {
            return Err(ProviderError::UnrecognizedOutcome);
        };
        self.intent(
            Method::POST,
            &format!("/v1/payment_intents/{reference}/capture"),
            Some(format!("capture-{}", order.attempt_id)),
            &[("amount_to_capture", order.amount_minor.to_string())],
        )
        .await?;
        Ok(())
    }

    /// Cancelling releases the customer's money and fences every later capture.
    async fn close_unsubmitted(
        &self,
        order: PaymentOrder,
    ) -> Result<Option<Observation>, ProviderError> {
        let Some(reference) = self.reference(order.attempt_id).await? else {
            // The customer never received a form for this attempt.
            return Ok(Some(Observation {
                amount_minor: order.amount_minor,
                currency: CURRENCY,
                outcome: Outcome::Declined,
            }));
        };
        let result = self
            .intent(
                Method::POST,
                &format!("/v1/payment_intents/{reference}/cancel"),
                Some(format!("cancel-{}", order.attempt_id)),
                &[("cancellation_reason", "abandoned".into())],
            )
            .await;
        match result {
            // Refused means it already finished one way or the other. Read which.
            Ok(_) | Err(ProviderError::Refused) => self.observe(order.attempt_id).await,
            Err(error) => Err(error),
        }
    }

    async fn refund(&self, order: PaymentOrder) -> Result<(), ProviderError> {
        let Some(reference) = self.reference(order.attempt_id).await? else {
            return Err(ProviderError::UnrecognizedOutcome);
        };
        let response = self
            .call(
                Method::POST,
                "/v1/refunds",
                Some(format!("refund-{}", order.attempt_id)),
                &[
                    ("payment_intent", reference),
                    ("amount", order.amount_minor.to_string()),
                ],
            )
            .await?;
        let refund: Refund = response
            .json()
            .await
            .map_err(|_| ProviderError::Unavailable)?;
        // Stays due, so it is retried and shown to administrators.
        if ["failed", "canceled"].contains(&refund.status.as_str()) {
            tracing::error!(attempt=%order.attempt_id, "Stripe refund failed and needs attention");
            return Err(ProviderError::Refused);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(secret: &str, public: &str) -> Settings {
        Settings {
            secret_key: secret.into(),
            publishable_key: public.into(),
            webhook_secret: "whsec_local".into(),
            allow_live: false,
            api_base: None,
        }
    }

    fn pool() -> PgPool {
        sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://test@127.0.0.1:1/unused")
            .unwrap()
    }

    #[tokio::test]
    async fn live_keys_need_a_separate_decision_and_never_reach_a_test_address() {
        let make = |settings| StripeProvider::new(pool(), settings).err();
        assert_eq!(make(settings("sk_test_a", "pk_test_a")), None);
        assert!(make(settings("sk_test_a", "pk_live_a")).is_some());
        assert!(make(settings("anything", "pk_test_a")).is_some());
        assert!(make(settings("sk_live_a", "pk_live_a")).is_some());
        let mut live = settings("sk_live_a", "pk_live_a");
        live.allow_live = true;
        assert_eq!(make(live), None);
        let mut live = settings("sk_live_a", "pk_live_a");
        live.allow_live = true;
        live.api_base = Some("http://127.0.0.1:1".into());
        assert!(make(live).is_some());
        let mut remote = settings("sk_test_a", "pk_test_a");
        remote.api_base = Some("http://example.org".into());
        assert!(make(remote).is_some());
    }

    #[tokio::test]
    async fn only_fresh_correctly_signed_events_are_read() {
        let stripe = StripeProvider::new(pool(), settings("sk_test_a", "pk_test_a")).unwrap();
        let sign = |key: &str, at: i64, body: &str| {
            let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).unwrap();
            mac.update(format!("{at}.{body}").as_bytes());
            format!("t={at},v1={}", hex::encode(mac.finalize().into_bytes()))
        };
        let body = r#"{"type":"payment_intent.succeeded","data":{"object":{"id":"pi_1"}}}"#;
        let read = |header: &str, body: &str| stripe.changed_payment(header, body.as_bytes(), 1000);
        let good = sign("whsec_local", 1000, body);
        assert_eq!(read(&good, body), Ok(Some(Changed::Payment("pi_1".into()))));
        assert_eq!(
            read(&format!("{good},v1=00"), body),
            Ok(Some(Changed::Payment("pi_1".into())))
        );
        assert_eq!(
            read(&good, &body.replace("pi_1", "pi_2")),
            Err(InvalidEvent)
        );
        assert_eq!(
            read(&sign("whsec_other", 1000, body), body),
            Err(InvalidEvent)
        );
        for old in [600, 1400] {
            assert_eq!(
                read(&sign("whsec_local", old, body), body),
                Err(InvalidEvent)
            );
        }
        for bad in ["", "t=1000", "v1=00", "t=x,v1=zz"] {
            assert_eq!(read(bad, body), Err(InvalidEvent), "{bad}");
        }
        let refund =
            r#"{"type":"charge.refunded","data":{"object":{"id":"ch_1","payment_intent":"pi_1"}}}"#;
        let header = sign("whsec_local", 1000, refund);
        assert_eq!(
            read(&header, refund),
            Ok(Some(Changed::Payment("pi_1".into())))
        );
        let failed = refund.replace("charge.refunded", "refund.failed");
        assert_eq!(
            read(&sign("whsec_local", 1000, &failed), &failed),
            Ok(Some(Changed::RefundFailed("pi_1".into())))
        );
        let other = r#"{"type":"balance.available","data":{"object":{"object":"balance"}}}"#;
        assert_eq!(read(&sign("whsec_local", 1000, other), other), Ok(None));
    }
}
