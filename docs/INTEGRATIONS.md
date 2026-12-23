# Identity, payments and quota policy

## Identity

Bookings continue to reference an internal owner UUID. The session service resolves a verified identity using the exact issuer and subject. A unique PostgreSQL key makes repeated and concurrent logins for that identity resolve to one owner. Issuers are separate namespaces. The identity mapping and new bearer session commit together. Local demo sessions still use the existing command.

Choose an identity provider and approved audiences before enabling sign-in. The adapter must validate the token signature and issuer, audience and expiry claims before asking the session service to issue a local bearer token. Wire authorization-code flow, state, nonce and PKCE according to the selected provider and client. If existing owners need account linking, prove control of both accounts before creating the link. The current mapping deliberately does not use email to infer ownership. See the [OpenID Connect specification](https://openid.net/specs/openid-connect-core-1_0.html).

## Payments

The reservation worker calls a provider interface for capture, lookup and refund. The default adapter is the PostgreSQL mock, and [Stripe cards](#stripe-cards) can replace it. The checkout API still creates one durable attempt per booking. The worker records when dispatch may have started before it calls the adapter. After cancellation or hold expiry, an attempt with no dispatch marker can fail locally even when the provider is unavailable. An attempt with a dispatch marker remains eligible for provider reconciliation and late refunds. Retries reuse the attempt UUID. Refunds use their own operation key derived from that UUID. The provider calls happen outside the booking transaction.

The worker checks the provider's terminal outcome, amount and currency before settling. A capture may confirm a still-eligible hold. A capture discovered after the booking releases its seat creates a refund obligation. The worker learns the result of a lost refund response by looking up that same attempt. Provider lookup gaps and failures are deferred so they can be revisited and later attempts can run. Local tests inject lost capture and refund responses, expire the original hold, reallocate the seat, then verify the refund and the new owner's claims.

Before connecting a real sandbox, choose a provider with a hosted checkout and verify how it handles payment-method collection, user approval, idempotency retention, signed notifications, terminal lookup and full refunds. Binding a live attempt to its original provider account and storing external payment references must precede provider changes. For the first sandbox, use an isolated database and verify delayed, duplicate and out-of-order events alongside capture and refund timeouts.

Each replica leases up to eight due attempts for 15 seconds and runs them concurrently. A lease fences local settlement and returns unfinished work to the queue if a worker dies. The provider operation still uses the durable idempotency key after a retry.

An unresolved capture moves to `REVIEW_REQUIRED` on its next due pass once its hold has ended and the payment attempt is at least five minutes old. Checkout status surfaces that state and the worker logs its attempt ID. A verified late capture starts a refund. A provider can report a definitive failure when it can prevent every subsequent capture for that order. The mock provider does this by atomically closing the ledger entry under the same idempotency key used for capture.

### Stripe cards

Stripe is written but **has not been run against Stripe itself**. Tests use a local imitation of its server and browser script. The simulator remains the default.

1. Checkout creates one Stripe payment per attempt, with `capture_method=manual`, and returns a `client_secret`. Repeating checkout resumes the same payment.
2. The customer enters the card in Stripe's frame. Approval only reserves the money. Card numbers never reach this site.
3. The payment worker checks that the seats are still held, then captures. If the hold has ended or was cancelled, it cancels the approval instead, so normally no refund is needed.
4. If an answer is lost after capture and the hold ends meanwhile, the existing late-capture rule refunds the customer.

Webhooks only wake the worker, which reads the real state from Stripe. A missing webhook delays settlement by at most the retry delay of 16 seconds.

| Setting | Value |
| --- | --- |
| `PAYMENT_PROVIDER` | `simulated` (default) or `stripe` |
| `STRIPE_SECRET_KEY` | Secret or restricted key. It needs write access to PaymentIntents and Refunds |
| `STRIPE_PUBLISHABLE_KEY` | Must be from the same mode as the secret key |
| `STRIPE_WEBHOOK_SECRET` | Signing secret for `POST /v1/stripe/webhooks` |
| `STRIPE_ALLOW_LIVE` | `true` is required before a live key is accepted |

Before relying on it, use a Stripe sandbox and test cards to verify approval, decline, 3D Secure, abandonment, webhooks and refunds. Subscribe the webhook to `payment_intent.*`, `charge.refunded` and `refund.failed`. Confirm that the account can accept rupees. Manual capture does not cover UPI, which needs its own flow. A failed refund returns to `REFUND_PENDING`, is logged as an error and counts on the Administration page. A full refund made in the Stripe dashboard cancels the ticket and releases its seats. Disputes are logged as errors for a person to answer in Stripe and do not change the booking. Add `charge.dispute.created` to the webhook for this. Payouts are not tracked.

Each payment records its provider, and a worker settles only its own. After switching, keep one instance with the previous provider running until its refunds finish.

### Outage and recovery policy

Each replica has a circuit breaker shared by its reservation service clones. Five consecutive reconciliation timeouts (five seconds each), unavailable responses or provider ledger errors open the circuit. After ten seconds, one due attempt probes recovery. A successful provider response closes the circuit even when the payment itself was declined. A failed or abandoned probe keeps other calls paused for another ten seconds. A late response from an earlier generation cannot close a newer circuit. Restarting a replica resets only its local breaker. Watch the `payment provider circuit opened` and `payment provider circuit closed` logs per replica.

An open circuit defers external work while still allowing local expiry, closure of known-undispatched payments and escalation to review. PostgreSQL stores the retry counter and due time alongside the lease. Each deferral chooses a new delay from the upper half of an exponentially increasing window, starting at 1–2 seconds. The window tops out at 16 seconds for pending captures and 60 seconds for refunds or terminal callback checks. Review checks use 45–60 seconds. Changing payment stage resets the backoff, so a late capture can trigger a refund immediately. The bounds apply to delay between attempts, not elapsed time to resolution during a persistent outage.

Run `cargo test -p railway-api --locked --lib payments::resilience` for the time-controlled breaker and delay tests. With `DATABASE_URL` set to a disposable PostgreSQL database, run `cargo test -p railway-api --locked --test reservations payment_resilience -- --ignored` for closure, escalation and restart recovery during an outage.

## Inventory policy

The [General and Tatkal reservation contract](TATKAL_QUOTA.md) describes configured inventory, origin-based opening times, the local eligibility rule and chart release.
