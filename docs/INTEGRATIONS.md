# Identity, payments and quota policy

## Identity

Bookings continue to reference an internal owner UUID. The session service resolves a verified identity using the exact issuer and subject. A unique PostgreSQL key makes repeated and concurrent logins for that identity resolve to one owner. Issuers are separate namespaces. The identity mapping and new bearer session commit together. Local demo sessions still use the existing command.

Choose an identity provider and approved audiences before enabling sign-in. The adapter must validate the token signature and issuer, audience and expiry claims before asking the session service to issue a local bearer token. Wire authorization-code flow, state, nonce and PKCE according to the selected provider and client. If existing owners need account linking, prove control of both accounts before creating the link. The current mapping deliberately does not use email to infer ownership. See the [OpenID Connect specification](https://openid.net/specs/openid-connect-core-1_0.html).

## Payments

The reservation worker calls a provider interface for capture, lookup and refund. The configured adapter is the existing PostgreSQL mock. The checkout API still creates one durable attempt per booking. The worker records when dispatch may have started before it calls the adapter. A transport error or an unresolved lookup leaves the attempt pending, even after the hold expires. Retries reuse the attempt UUID. Refunds use their own operation key derived from that UUID. The provider calls happen outside the booking transaction.

The worker checks the provider's terminal outcome, amount and currency before settling. A capture may confirm a still-eligible hold. A capture discovered after the booking releases its seat creates a refund obligation. The worker learns the result of a lost refund response by looking up that same attempt. Provider lookup gaps and failures are deferred so they can be revisited and later attempts can run. Local tests inject lost capture and refund responses, expire the original hold, reallocate the seat, then verify the refund and the new owner's claims.

Before connecting a real sandbox, choose a provider with a hosted checkout and verify how it handles payment-method collection, user approval, idempotency retention, signed notifications, terminal lookup and full refunds. Binding a live attempt to its original provider account and storing external payment references must precede provider changes. For the first sandbox, use an isolated database and verify delayed, duplicate and out-of-order events alongside capture and refund timeouts.

## Proposed quota rules for review

Start with a general pool and a manually configured reserved pool for each train run. Tag a fixed set of ordinary seats for the reserved pool. Apply the same seat-and-segment uniqueness constraint to both pools.

- Before release, general admission can claim general seats. An eligible reserved-pool customer can claim seats from that pool. Eligibility must come from a verified server-side rule.
- A configurable release time makes remaining reserved inventory available to the general pool. Perform this as one recorded policy change serialized with holds and waitlist promotion. Existing holds and paid bookings keep their claims across the change. Their segments become available to the general pool only when the claims release.
- Waitlist promotion follows the existing FIFO policy for overlapping itineraries among entries eligible for the seat. Groups remain all-or-nothing. RAC keeps its current inventory and upgrade rules.
- Publish a versioned inventory event so cached availability can be refreshed. Report availability by pool and state the stale-read window at the API.

The product choices are who qualifies for the reserved pool, how many seats it receives, and the scheduled release rule. Once agreed, acceptance tests should cover a hold racing a release, contention among eligible passengers, cancellation after release, waitlist order, and group claims across overlapping segments.
