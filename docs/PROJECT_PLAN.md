# Railway ticketing platform · delivery plan

> **Record of the 13 December 2026 release.** Accounts, the passenger site, card payment code, AWS files and the national timetable came later. See the [launch plan](LAUNCH_PLAN.md) for the current status.

## Release map · 13 December 2026

The local deliverable is a runnable passenger demo, the reservation API, failure drills, deployment artifacts and reproducible acceptance tests. The original milestones below explain the design. Use this table for the current release decision.

| Milestone | Delivered | Evidence |
| --- | --- | --- |
| 0 · Foundation | Locked Rust workspace, private development stack, CI, one-command local demo | [Setup](LOCAL_DEVELOPMENT.md) |
| 1 · Reservation core | Atomic group claims, idempotent replay, boarding and cancellation deadlines | [Safety boundary](RESERVATION_CORE.md) |
| 2 · Mock payments | Signed notifications, leases, late refunds, exponential retry, circuit recovery, manual-review alert | [Payment policy](INTEGRATIONS.md) |
| 3 · Events | Versioned Kafka outbox, replay-safe Redis invalidation, quarantine and rebuild | [Event pipeline](LOCAL_DEVELOPMENT.md#run-the-event-pipeline) |
| 4 · Admission | Durable scoped tickets, global and train budgets, SSE reconnect and proof-of-work support | [Queue operations](LOCAL_DEVELOPMENT.md#operate-a-flash-sale) |
| 5 · Measurement | Disk load, forced transport and storage faults, history and consistency audits | [Current results](RELEASE_VERIFICATION.md) · [Earlier drills](BACKEND_TESTING_REPORT.md) |
| 6 · Release and recovery | Local writer reroute, PITR, kind with KEDA, Argo CD release renderer and tested Terraform backup policy | [Deployment](DEPLOYMENT.md) · [Recovery](RECOVERY.md) · [Vault](../ops/terraform/README.md) |
| 7 · Railway rules | Segment reuse, General and Tatkal, RAC, FIFO waitlist promotion | [Rules](TATKAL_QUOTA.md) |
| 8 · Handoff | Passenger journey with browser recovery, OpenAPI, runbooks, load evidence | [Demo](../README.md#quick-start) · [API contract](openapi.json) · [Improvement decisions](IMPROVEMENTS.md) |

### Remaining release gates in order

1. **Private staging.** Establish an approved AWS account and budget, network boundaries, least-privilege roles, secret storage, signed image promotion and an isolated database. Verify an Argo CD sync and rollback, edge TLS and access restrictions. Keep the guest issuer and synthetic timetable disabled. The current Terraform root provisions only the backup vault.
2. **Independent recovery.** Exercise a failed machine and a partition with an external fencing mechanism. Restore from off-host WAL and base backups, verify the writer endpoint and check every acknowledged payment, claim and event. Measure detection, recovery and data loss. Abort promotion on uncertain ownership.
3. **Identity and money.** Select identity and hosted payment test tenants. Verify account linking, key rotation and revocation, capture and settlement totals, duplicate notifications, late refunds and reconciliation with an independent ledger. Keep real funds disabled until sign-off.
4. **Operational readiness.** Use separate generators and representative data to set an admission budget per release. Test the hosted edge, a long soak and failure headroom. Verify alert routing, responder permissions, recovery targets and a rollback with the on-call team.
5. **Public experience.** Approve accurate operator contact, privacy, terms, support delivery and consent. Complete public indexing and accessibility checks on the chosen domain. The [launch checklist](LAUNCH_CHECKLIST.md) tracks conditional requirements and evidence.

## Goal and scope

Build a production-minded backend for a flash-sale railway reservation system. The project's central claim is **no conflicting seat allocations within a stated failure model**. Throughput and latency claims will come from reproducible tests, not the technology choices alone.

The long-term workload to investigate is one million users in a waiting room during a ticket release. Waiting sessions, requests per second, admitted booking attempts, successful bookings, and passenger tickets are different metrics and must be reported separately. The system must shed or queue excess demand rather than assume unlimited database or payment capacity.

This is an independent educational design inspired by high-demand ticketing. It does not claim to reproduce Indian Railways' reservation rules or infrastructure.

### Initial product boundary

- Fixed route per train run, with ordered stops and seats grouped by coach and class.
- A train run is identified by its service and **origin departure date**, including overnight journeys.
- A passenger has one seat for the entire interval from boarding to destination; seats can be reused for non-overlapping intervals.
- A reservation may contain one to six passengers; the first implementation allocates the complete group or none of it.
- Authenticated booking, temporary holds, mock payment, confirmation, expiration, and cancellation.
- General and Tatkal inventory, FIFO waitlist offers, and a dedicated shared-berth coach for RAC.
- One write region initially. Search and availability may be stale; successful holds and booking status use durable authoritative state.

External payment, real passenger data, regulatory compliance, and production operations are outside the initial scope. Until they are addressed and validated, the project is a prototype rather than a production-ready ticketing service.

## Architecture decisions

1. **Postgres owns allocations.** For every `(train run, seat, segment)`, at most one active claim may exist. Durable database constraints enforce this invariant even when requests, workers, or caches race.
2. **The reservation operation has one transactional boundary.** Booking state, all required seat-segment claims, idempotency result, and outbox record commit together where applicable. External services are never called while the transaction is open.
3. **Redis is an accelerator.** Its cached availability counts can be stale; losing Redis must not erase or create authoritative reservations. Redis TTL notifications do not decide hold expiration.
4. **Kafka distributes committed events.** A transactional outbox bridges Postgres and Kafka. Consumers deduplicate and handle replay; Kafka does not make external database or payment effects automatically exactly once.
5. **Payment and booking are related state machines.** Unknown payment outcomes are reconciled; a late successful payment after release creates a refund obligation instead of resurrecting a booking.
6. **Admission protects the system.** A waiting room enforces global and per-inventory budgets. Signed tokens are scoped and replay-controlled; signatures alone are insufficient.
7. **Start with a modular reservation core.** Additional network services, sharding, and Kafka command serialization need measured justification. Scaling application pods alone does not eliminate a hot seat or train bottleneck.

### Critical invariants

- No two active bookings own the same physical seat on the same train-run segment. Quota labels do not create additional physical seats.
- A confirmed passenger owns every segment of their itinerary until a valid cancellation or other defined release.
- A group either receives all its requested claims in one transaction or receives none.
- Only one valid state transition wins when confirmation, expiry, and cancellation compete. Deadline checks use fresh database time after acquiring the relevant lock.
- Retrying the same operation with the same idempotency key and payload does not duplicate its effects; reuse with a different payload is rejected.
- A successful payment eventually corresponds to valid fulfillment or a durable, reconciled refund obligation.
- Events can be delivered more than once without repeating the underlying business effect.

## Launch acceptance

The [launch checklist](LAUNCH_CHECKLIST.md) tracks acceptance for the backend, passenger frontend, identity and payments, and hosted deployment. Use its relevant section when each phase starts.

## Original milestones and historical progress

Every milestone requires runnable documentation and meaningful checks. Keep unfinished behavior explicit. Estimates and throughput objectives are provisional until tested on documented hardware.

### Progress — 2026-12-04

- The sustained workload and failure drills cover local API replica loss, slow mock captures, process-level Redis outage, broker recovery with live alerts, and a schema-compatible application rollback. See the [capacity report](CAPACITY.md#sustained-local-mixed-workload) and [operations guide](OPERATIONS.md#rehearse-backlog-detection-and-binary-rollback-locally).
- Independent physical hosts, the hosted topology, and live identity and payment providers remain outside the local test environment.

### Progress — 2026-11-29

- Foundation: local tooling, GitHub repository, CI, dependency containers and the Rust workspace are operational.
- PostgreSQL enforces seat ownership per train run and route segment. Group holds, idempotent requests, owner-scoped reads, cancellation, expiry and outbox writes are implemented. See the [reservation contract](RESERVATION_CORE.md).
- The API authenticates local bearer sessions and bounds concurrent business requests. Each booking has one mock payment attempt. Signed callbacks and background reconciliation can settle an attempt. A captured payment for a released seat creates a refund obligation.
- The reservation suite covers contention, route overlap, checkout and ownership against PostgreSQL. A separate HTTP test kills the API after checkout, restarts it, retries checkout and verifies confirmation, cancellation and refund.
- The outbox relay now publishes committed booking versions to Kafka. Availability reads use a Redis cache per train and itinerary, with invalidation on delivery and lazy rebuild from PostgreSQL. The recovery test kills a relay after broker acknowledgement, observes duplicate delivery and removes the fixture’s cached data while the booking remains active.

- Gated train runs enforce durable FIFO admission, expiring account-scoped grants, a shared global rate and a per-run rate. Queue events use a shared listener with durable refresh on reconnect. Optional per-sale proof-of-work adds friction to new joins.
- The local product supports station search, ordinary group bookings, waitlist offers, optional RAC shared berths and transactional upgrades with the original payment. RAC inventory occupies a dedicated coach in this simulation.
- Local k6 spike results, a logical restore audit and a synchronous standby promotion drill are recorded in the [capacity report](CAPACITY.md) and [operations guide](OPERATIONS.md). The local depth test held one million stored queue entries. A separate sustained loopback test verified live delivery and reconnects with a configurable stream cap. Queue requests use a dedicated PostgreSQL pool. An earlier disposable kind rollout passed. The current scope covers local validation and regression CI.
- The payment worker has a provider interface and keeps possible captures pending through expiry and lost responses. A verified external identity can resolve to a stable internal owner. See the [integration contracts](INTEGRATIONS.md).
- General and Tatkal allocate by fare class and itinerary. Tatkal adds origin-date opening, local eligibility and chart release. The [quota contract](TATKAL_QUOTA.md) defines the operator commands and coverage.
- Remaining production decisions include identity and payment providers, further railway quota policies, an external SLO and physical failure domains. The [capacity report](CAPACITY.md) records validation across Linux guests sharing one laptop.

### 0. Foundation and specification

**Build**

- Initialize the Rust workspace, version control, basic CI, formatting and linting. Provide a minimal local dependency setup with services started on demand.
- Document requirements, failure boundaries, domain identities, booking/payment states, hold deadline policy, API idempotency, and the allocation algorithm before implementing distributed behavior.
- Record initial architecture decisions and threat/failure assumptions.

**Acceptance**

- A new contributor can follow the documented setup and run the available checks.
- The team can explain exactly when a hold becomes authoritative, how it expires, and what happens when payment succeeds too late.

### 1. Domain model and durable reservation core

**Build**

- Model train runs, ordered stops, segments, seats, passengers, bookings, claims, and allocation history.
- Add Postgres migrations and a uniqueness constraint for each active physical seat-segment claim. Ensure the uniqueness design remains valid if tables are partitioned later.
- Implement transactional group holds, idempotent retries, expiration, cancellation, and authoritative booking reads. Select seat candidates optimistically and retry bounded conflicts.
- Add structured logs, health/readiness endpoints, and basic traces and metrics. Keep database pools and in-flight work bounded.

**Acceptance**

- Real Postgres integration tests cover simultaneous competing claims, non-overlapping segment reuse, overlapping segments, multiple passengers, rollback, retries, expiration, and cancellation.
- Concurrent attempts cannot both commit a conflicting claim; one group cannot leave partial claims. Check both API-visible results and durable records.
- Killing a request or worker around commit and retrying with the same key returns or recovers one logical result.

### 2. Mock payment saga and recovery

**Build**

- Persist payment attempts, stable provider idempotency references, payment state, and a verified webhook inbox.
- Make mock payments able to succeed, fail, time out, arrive late, duplicate, and arrive out of order.
- Implement conditional booking confirmation, expiry races, reconciliation, and durable refund obligations. Choose and document a bounded hold/grace policy.

**Acceptance**

- Duplicate and out-of-order callbacks cannot duplicate payment effects or invalidate booking ownership.
- Unknown outcomes are queried/reconciled rather than assumed failed. A late successful payment after expiration is tracked through refund completion.
- Reconciliation and refunds survive process restarts and are observable.

### 3. Outbox, messaging, and read models

**Build**

- Write versioned events in the same transaction as state changes. Relay outbox records to Kafka with at-least-once delivery.
- Add idempotent consumers with stable event IDs; preserve per-aggregate ordering or detect and repair version gaps.
- Project stale-tolerant search and availability into Redis and provide rebuild/reconciliation procedures. Use primary reads for immediate booking status when necessary.

**Acceptance**

- Crashes before and after publication, duplicate delivery, and replay do not create duplicate business effects.
- Redis can be lost and rebuilt without changing authoritative bookings. Document projection lag and stale-data behavior.

### 4. Waiting room, admission, and customer updates

**Build**

- Add a documented fairness policy, persistent/recoverable queue identity, and global plus per-train admission limits.
- Bind signed, short-lived admission grants to the sale and user/session. Prevent replay while allowing idempotent retries.
- Add layered rate limits, risk-based challenge hooks, backpressure, and bounded queues. Keep account recovery and accessibility in mind.
- Add SSE updates with reconnect, heartbeat, coalescing, and durable-state refresh on missed events.

**Acceptance**

- Requests cannot bypass admission; excess traffic receives a bounded waiting, retry, or rejection response instead of exhausting booking resources.
- Queue recovery and reconnect tests do not issue duplicate admissions. Losing an SSE message does not lose booking state.

### 5. Measurement, fault injection, and optimization

**Build**

- Add open-arrival-rate k6 scenarios for distributed demand, one hot train, sold-out inventory, retries, and scheduled spikes; separately test long-lived waiting-room connections.
- Inject API/worker crashes, Redis loss, broker outage, delayed/duplicated webhooks, database failover, and slow dependencies as environments permit.
- Record workload mix, request/booking/ticket units, hardware, service configuration, offered and achieved load, generator saturation, resource use, queue wait, errors, p50/p95/p99 latency, and recovery time.
- Inspect operation histories and invariant checks, not just final database counts.

**Acceptance**

- Publish reproducible baseline results and explicit bottlenecks. Verify no conflicting claims in the tested histories and state the scope of the evidence.
- Identify safe admission limits empirically. Do not claim one-million-user or production readiness until the corresponding test and failure model are actually demonstrated.

### 6. Deployment and operational recovery

**Build**

- Choose AWS or GCP after budget and account availability are known. Add Terraform, GitOps, Kubernetes manifests, secrets management, and pre-scaling for scheduled releases.
- Add OpenTelemetry, Prometheus, Grafana, useful alerts, dashboards, runbooks, backups, and restore procedures. Use KEDA where background backlog can actually be parallelized.
- Specify write-region availability, synchronous durability policy, replica promotion, primary fencing, recovery point and recovery time objectives.

**Acceptance**

- Validate configuration against the target environment. Perform and document a restore and a failover drill; stop writes if safe ownership cannot be established.
- Verify resource limits, total database connection budget, graceful shutdown, and reserved capacity for callbacks, reconciliation, and expiration workers.

### 7. Railway allocation extensions

**Build**

- Specify and implement waitlist ordering, promotion and payment policy, quota ownership and transfers, and RAC shared-resource rules.
- Ensure a released seat cannot bypass an eligible waitlist because a promotion worker is delayed.
- Consider sharding by train run or command serialization only if measured contention demands it. Require a migration, routing, fencing, and replay design before adoption.

**Acceptance**

- Each new policy has tests for segment compatibility, ordering, cancellation, group semantics, concurrent purchases, and failure recovery. Original seat ownership invariants remain valid.

### 8. Final evidence and handoff

**Build**

- Prepare architecture and data-flow diagrams, decision records, API examples, a benchmark methodology and results, failure-model analysis, capacity plan, and reproducible demo.
- Separate measured performance from goals and explicitly document unresolved limitations, resource costs, and risks.

**Acceptance**

- Another developer can reproduce the documented tests and understand what is—and is not—proven. All implementation and operational claims are supported by observed results.

## Planned technical stack

- Rust, Axum, Tokio, SQLx; REST at the edge, SSE for updates, and gRPC only at boundaries that benefit from it.
- Postgres for authoritative state; Redis for cached read models; Kafka for committed events; PgBouncer where connection pressure warrants it.
- Local development first; Docker/Compose or a compatible container runtime, then Kubernetes, KEDA, Terraform, and GitOps when supported by the deployment environment.
- OpenTelemetry, Prometheus, and Grafana for observability; k6 and fault injection for testing.

Pin compatible dependency and container versions during implementation. Validate actual library versions, runtime requirements, and infrastructure configurations rather than assuming the planned stack is already installed or working.

## Open decisions and constraints

- AWS is the candidate for staging. Cloud budget, final topology and supported recovery objectives remain open.
- Local policy uses a 120-second hold capped at the boarding cutoff. General groups have up to six passengers and Tatkal groups up to four. Revalidate the simulated cancellation and refund policies with the operator before launch.
- Local resource limits may require running only the dependencies needed by the current milestone. Large-scale benchmarks require appropriately sized infrastructure and load generators.
- Treat account credentials, secrets, passenger information, and payment data as sensitive. Use test fixtures and mock providers; never commit credentials.
- Partitioning a Postgres table does not distribute writes across database servers. Design constraints and partition keys together; benchmark before adding shards.
- Formal proof of correctness is not assumed. The deliverable is an explicit invariant argument supported by database constraints, tests, history analysis, and stated failure assumptions.
