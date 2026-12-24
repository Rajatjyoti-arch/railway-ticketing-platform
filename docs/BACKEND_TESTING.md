# Backend correctness, security and recovery testing

> **Record of the 13 December 2026 release.** Accounts, the passenger site, card payment code, AWS files and the national timetable came later. See the [launch plan](LAUNCH_PLAN.md) for the current status.

See [13 December verification](RELEASE_VERIFICATION.md) for the latest mixed workload, query changes, browser checks and deployment evidence.

Use this guide to decide whether a change is safe to release and what evidence is still missing. The strongest ticketing test follows one passenger from queue entry through payment, interrupts the journey at a known point, and reconciles what the passenger saw with the seat claims and payment ledger. Passing tests establish confidence for the workloads, failure windows and environments exercised. They cannot establish that the service is bug-free.

## Implementation status

The [verification report](BACKEND_TESTING_REPORT.md) records the test runs, observed behavior and release checks still open.

| Work | Local implementation | Remaining scope |
|---|---|---|
| Interrupted upload and checkout replay | CI smoke truncates a hold upload and confirms a complete retry makes one hold. It also drops two completed checkout responses, then checks payment and claims through an API restart. | Real mobile devices, client implementation and the hosted edge. |
| Storage exhaustion | A private 16 MiB tmpfs tablespace produces real ENOSPC at the booking's outbox write. A portable mode injects SQLSTATE 53100 at the same point. | The archive and primary WAL drills also use separate bounded mounts. Independent storage devices and hosted volume behavior require deployment evidence. |
| Slow database | A local drill checks a rollback before commit and a delayed commit acknowledgement. It measures client deadlines, concurrent liveness and writes, and same-key replay. | WAN routing, DNS, production pool sizing and hosting-specific timeouts. |
| Generated booking histories | The seeded PostgreSQL test compares service states and live claim tuples with an independent model. | The suite enumerates eight FIFO group mixes across Tatkal chart release. Broader distributed schedules remain a separate test. |
| Compatibility and release | A populated 0014 → 0015 migration check runs in CI. The permissions test covers booking and waitlist mutations and reads. | Populated rehearsals for each future migration and verification of deployed access controls. |
| Provider and infrastructure | Local mocks and disposable hosts exercise application recovery. | Provider sandbox receipts, key rotation, physical host loss and deployment controls. |

The scope today is the Axum API, workers, local sessions, mock provider, PostgreSQL, Kafka, Redis and deployment manifests. PostgreSQL owns inventory. Redis serves availability and Kafka distributes committed events. The frontend, live identity and live payment integrations have their own future acceptance checks. [Reservation contract](RESERVATION_CORE.md) · [Integration boundaries](INTEGRATIONS.md) · [Launch checklist](LAUNCH_CHECKLIST.md)

## What already has evidence

**Existing** means the checkout contains a runnable test, drill or saved result. **Proposed** means the scenario has an acceptance criterion below and still needs execution or automation. **Deployment** means the result depends on a provider, network or infrastructure configuration. Record a fresh result for the exact revision and topology under review.

| Area | Existing evidence | Limit of that evidence |
|---|---|---|
| Allocation and policy | Contending bookings, group rollback, route overlap, expiry, boarding cutoff, class-specific admission, waitlist capacity, charting and RAC upgrade. [PostgreSQL tests](../crates/api/tests/reservations.rs) | Selected histories and schedules. Generated multi-command histories are proposed. |
| Checkout | A loopback proxy drops one completed response and withholds another until the client times out. Replay and API restart preserve one mock attempt, one charge, expected claims and a full refund. [Checkout smoke](../scripts/checkout-smoke.py) | Local mock ledger. The same smoke test checks an interrupted upload. Real provider settlement needs its own evidence. |
| Queue and sessions | A live SSE stream catches up after its PostgreSQL listener disconnects during admission. Status and stream access are checked for an anonymous client and an account without a ticket. [Queue tests](../crates/api/tests/reservations.rs) | Identity-provider rotation and mobile network changes need separate evidence. |
| Storage and messaging | Database stop/reconnect, single-broker outage, empty Redis restart, duplicate delivery, malformed record handling and stale cache fill. [Database drill](../scripts/db-reconnect-drill.py) · [Event tests](../crates/api/tests/event_delivery.rs) · [Operations evidence](OPERATIONS.md) | Independent failure domains, replica lag and silent network delay need their own drills. |
| Capacity and recovery | Mixed traffic across four trains, loss of one API process, standby promotion, a disk-backed guest reboot and point-in-time restore. [Capacity report](CAPACITY.md) · [Recovery results](OPERATIONS.md#exercise-primary-loss) | Measurements describe a single physical host and the traffic actually offered. |

## Define success before injecting a failure

Use isolated synthetic owners, an inventory of known size and a fresh run ID. Record the revision, local changes, schema version, component versions, fixture seed and configured timeouts. Keep the client request key, booking ID, attempt ID and event IDs together. Use separate IDs for two unrelated journeys. Keep credentials and unredacted provider payloads out of artifacts.

Check both **safety** and **progress**. Safety must hold after every committed operation. Progress means an eligible passenger or worker eventually advances after dependencies recover. Set the observation deadline before the run using the configured lease, retry, hold and reconciliation windows. A test that ends while the worker still owns its lease has an inconclusive recovery result.

| Invariant | How to check it |
|---|---|
| Exclusive segment ownership | Expand each active assignment over its half-open journey. A logical seat and segment can have one active booking per train. Adjacent journeys can reuse the seat. For RAC, compare logical halves and their physical berth mapping. |
| Complete groups | Each active booking has exactly the requested distinct places across every segment. A cancelled or expired booking has zero live claims. Retained historical assignments are expected. |
| Durable acknowledgement | Keep an independent client receipt for each successful mutation. After crash or failover, replay by original identity and verify the same booking, current state and committed event history. |
| Safe retries | Same owner, key and hold payload return the same booking and deadline subject to an earlier corrected cutoff. A different payload under a committed key conflicts. Replaying checkout preserves the attempt ID. |
| Money and inventory agree | In a paid fixture, compare booking, amount in minor units, currency, attempt and provider outcome. An ambiguous charge has a durable reconciliation or review path. A late capture on a released seat creates a refund obligation and leaves the new owner intact. |
| Event completeness | Each committed booking version has one durable outbox row. Broker copies may repeat an event ID. Consumer restart preserves the final projection and allows subsequent valid events to progress. |
| Ownership and fairness | Every private view and mutation is scoped to the session owner. Closed or ineligible queue entries cannot consume admission at the expense of eligible passengers. Audit eligible arrivals, grants and confirmations separately. |

### Independent inventory check

Run this read-only query in the **fixture schema**, after setup has committed. Each returned booking needs investigation. It catches missing places, extra claims and claims on the wrong journey segments, including a confirmed booking with zero claims. Run it after the fault and again after recovery. On a large fixture restrict the bookings to the test run.

```sql
SELECT b.id, b.state, b.passengers, b.from_stop, b.to_stop,
       count(c.segment) AS claims, count(DISTINCT c.seat_no) AS places
FROM bookings b
LEFT JOIN seat_segment_claims c ON c.booking_id = b.id
GROUP BY b.id
HAVING CASE WHEN b.state IN ('HELD', 'CONFIRMED') THEN
       count(c.segment) <> b.passengers * (b.to_stop - b.from_stop)
    OR count(DISTINCT c.seat_no) <> b.passengers
    OR count(*) FILTER (WHERE c.segment < b.from_stop OR c.segment >= b.to_stop) > 0
ELSE count(c.segment) <> 0 END;
```

An empty result can also mean an empty database. First assert the expected bookings exist using the client receipts. Separately check event versions, monetary outcomes and expected winners. For the lost-response fixture the expected outcome is two passengers over three segments, six claims before cancellation, one mock charge of 20,000 minor units, one refunded attempt and zero final claims. A duplicate-key query on the claims table alone would miss a booking that lost all six claims.

## Passenger, policy and concurrency test cases

| Case | Fixture and action | Observable result |
|---|---|---|
| Invalid request | Try missing fields, unknown enum values, an impossible date, malformed JSON, equal or reversed stops, the final stop as a boarding point, and group sizes just below, at and above the cap. | Contract-appropriate 4xx, useful field or error code, no claim, payment or outbox change. A valid request immediately afterwards succeeds. Search input and journey bounds have existing tests. |
| Double-click, refresh, two devices | Submit the same hold from two clients of one owner. Lose one response. Retry after cancellation and again after the original deadline. Use a changed route with the same committed key. | One booking ID. Replays return current state. Changed payload conflicts and preserves the first booking. Include waitlist join, repeated withdrawal and repeated cancellation in the matrix. |
| Two genuinely different requests | Use different keys for two passengers racing for the last seat. Repeat with one group requesting more seats than remain. | At most one conflicting winner. A rejected group owns zero claims. When stock is sufficient, all eligible groups in a controlled fixture reach confirmation. |
| Cutoffs and overnight journeys | Test just before, exactly at and just after departure at each boarding stop. Correct a timetable while a hold exists. Include an overnight run and a legacy stop without a departure timestamp. | Apply the configured station cutoff and legacy fallback. A shortened deadline cannot be extended by retry. A downstream passenger may still board. Cancellation committed before cutoff remains replayable. |
| Quota and charting | Schedule AC and Sleeper openings, race chart release with a hold and a waitlist promotion, and compare adjacent and overlapping journeys. Test the ordinary and Tatkal group limits separately. | Grants respect class, quota and opening. Existing claims survive charting, newly free segments reach eligible General passengers, expired waiters free capacity and a group is promoted together. [Local quota rules](TATKAL_QUOTA.md) |
| Shared berths and queue order | Fill both RAC halves, join a third passenger, release an ordinary seat, then race upgrade with cancellation. Include an older group too large for one freed seat. | Physical occupancy stays within two RAC places per berth and segment. Upgrade preserves payment identity. Older eligible groups retain the documented priority for overlapping journeys. |
| Checkout and worker races | Interleave checkout, expiry, cancellation, duplicate callback and worker restart. Place the interruption before dispatch, after dispatch intent, after capture and after refund acknowledgement. | Undispatched expired work closes locally. Ambiguous dispatch is reconciled. No second capture or refund. A stale worker cannot settle an attempt claimed by a newer lease. |
| Search and availability | Page across more than one page, include repeated station codes, take the last seat between search and hold, and invalidate a cache entry during an in-flight read. | Stable pagination on an unchanged fixture. Class and quota stay isolated. Stale availability may lead to an inventory conflict. It never grants ownership. |
| Long-lived sessions | Reconnect before and after grant expiry, change devices, expire a session while SSE is open, and drain an API replica. | A valid owner recovers durable queue state. Expired credentials yield no further private updates. Stream slots and database connections return to baseline. |

For generated tests, start with one train, three stops, two seats and two owners. Model occupancy as a set of tuples and track seat, payment and waitlist states independently of service code. Generate short sequences of hold, retry, advance time, checkout, cancel, promote and replay. Compare outcomes after each committed step. Introduce concurrency with barriers around the decision being tested and accept any ordering allowed by the contract. Retain the smallest failing history, the seed and the client observations as a regression. For lock-order tests capture which transaction acquired the row first. Sleep alone cannot establish the ordering.

## Failure and recovery drills

Use a test-owned process, proxy, filesystem or namespace. Keep storage quotas and network faults confined to those fixtures. Capture the instant the fault took effect and the first successful **new** booking after recovery. Preserve the state for investigation on a failed assertion.

| Boundary and status | Fault window | During the fault | After recovery |
|---|---|---|---|
| Client upload — existing | Close the client stream after sending only part of an ordinary hold body. | No complete command reaches the handler. Check the request key has no durable write. | Reconnect and send the full request with the same key. Expect one complete booking. |
| Client response — existing | Close the socket or withhold all response bytes after upstream checkout succeeds. | Client observes EOF or a read timeout. Treat the result as unknown. | Replay on a fresh connection. Check attempt, ledger, claims and refund. |
| Database availability — existing | Stop the fixture writer immediately after a successful hold while the API stays up. | Liveness stays 200. Readiness and the protected hold retry return 503. | Replay resolves to the original hold. Another passenger receives a different seat. |
| Slow database or broken connection — existing for one delayed transaction / proposed for sustained impairment | Delay responses on a fixture link, including around commit acknowledgement. Run simultaneous reads, holds and worker ticks. | Record pool wait, request deadlines, cancellations, 429/503 responses and outstanding connections. A lost acknowledgement leaves the client outcome unknown. | Replay the original key and audit exactly one outcome. Pools return to baseline and a fresh write succeeds. |
| Full volume — existing for a tablespace, archive and primary WAL | Fill a size-limited, disposable database volume while allocating a group. Repeat for a test WAL/archive destination. | Capture commit receipts and write errors. A failed archive can first produce growing WAL usage while writes continue. Observe the appropriate alert. | Restore space, restart as needed and audit receipts, claims, events and backup continuity. Establish a new restorable backup if archive continuity was lost. |
| Listener or client SSE link — existing / proposed | Existing test disconnects LISTEN while a grant commits. Extend with a slow client and bursts of ordinary reconnects. | Stream permits and refresh lookups stay bounded. Measure progress of unrelated bookings. | Each passenger reads their latest durable state. Closed streams release permits. |
| Cache and broker — existing local drills | Stop Redis with warm entries. Stop the broker after a paid booking. Restart the relay between broker acknowledgement and outbox update. | Writes still commit in PostgreSQL. Reads fall back within limits. Pending publication is observable. | Cache rebuild agrees with SQL. Relay drains backlog. Replayed events preserve the projection. After quarantine is acknowledged, the next valid record progresses. |
| Process and schema rollout — partial | Stop an API with leased payment work, restart a worker during a batch, roll a schema-compatible binary back. Rehearse migrations on a populated copy. | Other replicas can serve. Record lock time, worker lease age, passenger wait and migration errors. | Verify no stale worker overwrote a newer decision, no incompatible binary served writes and no customer command disappeared. [Upgrade procedure](OPERATIONS.md#upgrade-across-migrations-0014-and-0015) |
| Clock, name resolution and certificates — proposed / deployment | Shift a fixture client's clock, simulate dependency name resolution failure, rehearse server certificate renewal and an expired certificate in staging. | Server policy uses its authoritative clock. TLS failures are observable. Retries respect their deadline. | Restore connectivity or trust, recover pending work and verify a previously acknowledged booking. |
| Loss of primary or site — local / deployment | Local drills promote a standby and restore archived WAL. Repeat on independent hosts with backup storage reachable after loss of the primary site. | Record detection, fencing and last acknowledged writes. Select a recovery point and an authorized writer. | Compare client receipts with the recovered writer. Report the time span and count of lost acknowledged writes, plus elapsed time to an externally verified new booking. Compare them with the agreed recovery point and recovery time objectives (RPO and RTO). Verify post-promotion reboot and a subsequent backup restore. |

## Defensive security verification

Build a small permissions matrix for every route and worker command. Use synthetic accounts A and B, an expired session, an anonymous client and the intended operator role. For denied actions, record both the response and unchanged state. For each protected route, include an authorized positive control so an implementation that denies everyone cannot pass.

| Boundary | What to verify | Passing evidence |
|---|---|---|
| Object and field authorization | Booking lookup, checkout, cancellation, queue status/stream, waitlist status/withdrawal. Change the signed-in owner while keeping the fixture object constant. Review client-writable fields. | The owner succeeds where policy allows. Another passenger receives no private data and causes no mutation. Owner, fare, grant, internal status and settlement derive from trusted state. |
| Sessions and operator access | Check missing, expired and valid sessions, digest storage, and separation between the passenger API and CLI-only issuance, charting or administration. Later test OIDC issuer, audience, expiry, key rotation and stable subject mapping in the provider sandbox. | Explicit boundaries in route and deployment inventory. Old credentials expire as configured. Linking accounts requires verified ownership. |
| Input and query handling | Review parameter binding, enum validation, request/body bounds, pagination and serialization. Exercise normal boundary values and Unicode in fields with a documented character set. | Predictable errors with no state change, SQL details or secrets in customer responses. Database work and response size remain bounded. |
| Cache isolation and privacy | Compare authenticated responses for two owners through the configured proxy. Inspect cache keys for public availability by run, route, class and quota. Use synthetic markers to inspect logs, metrics, traces, DLQ and backups. | Private booking or queue data stays owner-scoped. No bearer tokens, signing keys or raw payment credentials appear in exported telemetry. Access and retention match each data store's purpose. |
| Webhooks and outbound services | Existing mock checks signature and duplicate event handling. Test provider identity, amount, currency, event freshness per provider contract and read-back of settlement in a sandbox. Review allowed outbound destinations and timeouts. | A bad or duplicate notification cannot settle another order. Only a verified result advances settlement. Outbound requests use approved endpoints and validate TLS. |
| Fair usage and resource bounds | Exercise legitimate simultaneous users on a shared NAT, a repeated join, multiple tabs and a benign traffic burst. Verify trusted proxy configuration, per-owner rules, SSE capacity and shared admission budgets across replicas. | Throttled clients receive the documented response. A reconnect preserves an eligible ticket. Other users progress. Memory, descriptors, queue depth and DB connections stay within the configured envelope. |
| Build and deployment | Review lockfile advisories against the enabled dependency graph. Check secret scanning, artifact provenance, image packages, workflow permissions, service accounts, network policies, secret rotation and restoration of encrypted backups. | Tie findings to the exact build digest and deployment. Record severity, reachability, owner and retest date. Verify only intended routes are reachable through the staged edge, including probes and metrics. |
| Browser and live deployment | When browser authentication starts, test the selected credential transport, allowed origins, cookie attributes and CSRF controls for state changes. Test TLS termination and scheme forwarding through the actual edge. | An approved origin completes the flow. A disallowed origin receives no credentialed access. Browser and server-side authorization checks each have evidence. |

Use ASVS to select versioned verification requirements for the implemented surface. Use the API Security Top 10 to check for omissions in areas such as object authorization, resource consumption and reliance on provider responses. A control passes on project evidence for that control. [OWASP ASVS](https://asvs.owasp.org/) · [OWASP API Security Top 10](https://owasp.org/API-Security/editions/2023/en/0x11-t10/)

## Compatibility, data evolution and test quality

- **API and event contracts.** Keep representative request, response and event fixtures from the previous supported version. Exercise an old client against the new API, omitted class/quota fields against their defaults, and old events through the current consumer. Check timestamps, enum names, pagination cursors, retry semantics and error codes. An unknown event schema should follow the documented retry policy without silently advancing the offset.
- **Database upgrades.** Restore a populated earlier schema with active holds, a waiting Tatkal group, pending payments, a released seat and unpublished events. Apply migrations using the documented rollout order. Verify deadlines, ownership and claim counts before reopening admission. Measure lock waits on a realistically sized copy. Where an older binary is compatible, roll back and complete a pending checkout. When it is incompatible, test the documented forward-repair or restore path.
- **Bounded input generation.** In a local harness, generate typed route inputs, JSON bodies and dates around valid boundaries using fixed seeds, a per-case time limit and a memory limit. Include leap days, repeated stations, empty collections and the largest supported passenger group. Expect a documented response, no panic, and no write on validation failure. Save minimized failing inputs as ordinary regression fixtures.
- **Resource lifetime.** During a soak, repeatedly open and close streams, abandon ordinary requests, rotate sessions and restart workers. Compare resident memory, tasks, open descriptors, pool occupancy and idle CPU after warm-up and cooldown. Separate intentional retained records, such as idempotency history, from leaked runtime resources. Project retained-data growth against disk and backup capacity.
- **Verify the checker.** Run the inventory query on an intentionally incomplete synthetic hold and on a healthy occupied train. Exercise alert rules with a healthy sample, an overdue sample and a missing sample. For benchmarks, include one deliberately undersupplied and one adequately supplied fixture so a script that counts every rejection as success is caught.

## Capacity, observability and release decisions

Measure a hot train, traffic distributed across trains, a sold-out run, a spare-capacity run, and a mixed run with search, checkout and cancellation. Add a rate sweep up to saturation and a sustained soak. Record CPU, memory, open streams, file descriptors, DB pool waits, locks, oldest due payment, overdue holds, unpublished event age, broker lag and disk growth. During cooldown verify the backlog drains, resource usage stabilizes and a fresh passenger completes checkout.

Report offered arrivals, load-generator drops, eligible customers, grants, successful holds, checkout acceptances, observed confirmations, final paid tickets, refunds and unresolved attempts. Record arrivals still waiting when the measurement window closes. Show p50/p95/p99 **arrival to confirmation** alongside queue wait and endpoint latency. Report failures separately from successful latency samples. A low p99 with many rejected eligible customers fails the spare-capacity test.

The saved degraded mixed run observed 1,441 confirmations, followed by 145 cancellations/refunds and 1,296 retained paid bookings. Its arrival-to-confirmation p99 was about 2.57 seconds on that fixture. Use a repeatable run on comparable hardware to evaluate a regression. Define target offered rate, time budget and allowed shedding before making a new capacity claim. [Degraded run](benchmarks/sustained-local-degraded.json) · [Baseline run](benchmarks/sustained-local.json)

Test alerts as behaviors. Deliberately pause the fixture relay, observe the oldest unpublished event cross the rule threshold, restore publication, and watch the alert clear. Separately stop scraping to distinguish missing telemetry from an empty backlog. For a hosted release, verify paging reaches the assigned responder and run the recovery procedure from the alert. [Alert drill](../scripts/backlog-alert-drill.py) · [Alert rules and fixtures](../ops/observability/railway-rules.test.yaml)

## Running the existing checks

From the repository root, use the Rust toolchain and native build prerequisites in the README. The integration and smoke commands need a disposable database where the test user can create schemas and run migrations. The smoke script seeds demo inventory in its configured database. The existing CI workflow provisions the services and specifies the required environment. [Local setup](LOCAL_DEVELOPMENT.md#start-the-database) · [CI workflow](../.github/workflows/ci.yml)

**Each change.** Run the workspace checks, then explicitly include the database tests marked ignored by the ordinary workspace command.

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
# Set DATABASE_URL to the disposable database before continuing.
cargo test -p railway-api --test postgres --locked -- --ignored
cargo test -p railway-api --test reservations --locked -- --ignored --test-threads=1
cargo test -p railway-api --test migration_upgrade --locked -- --ignored
cargo build -p railway-api --locked
python3 scripts/checkout-smoke.py
```

**Event pipeline and alert changes.** Start the disposable Redis and Kafka-compatible broker, export REDIS_URL and KAFKA_BROKERS for those instances, and keep DATABASE_URL set. The rule examples require promtool. [Event pipeline setup](LOCAL_DEVELOPMENT.md#run-the-event-pipeline)

```sh
cargo test -p railway-api --lib stale_fill --locked -- --ignored
cargo test -p railway-api --test event_delivery --locked -- --ignored
promtool test rules ops/observability/railway-rules.test.yaml
```

**Failure or storage changes.** The following scripts create their own local PostgreSQL instances. Run as a non-root user with matching server and client tools on PATH, including initdb, pg_ctl, psql and the PostgreSQL backup utilities.

```sh
RAILWAY_BIN=target/debug/railway-api python3 scripts/db-reconnect-drill.py
RAILWAY_BIN=target/debug/railway-api python3 scripts/db-latency-drill.py
RAILWAY_BIN=target/debug/railway-api python3 scripts/storage-fault-drill.py
# Linux with user and mount namespaces enabled.
RAILWAY_BIN=target/debug/railway-api python3 scripts/storage-fault-drill.py --bounded-volume
RAILWAY_BIN=target/debug/railway-api python3 scripts/wal-volume-drill.py --bounded-volume
RAILWAY_BIN=target/debug/railway-api python3 scripts/failover-drill.py
RAILWAY_BIN=target/debug/railway-api python3 scripts/failover-drill.py --pitr
RAILWAY_BIN=target/debug/railway-api python3 scripts/failover-drill.py --pitr --archive-full
```

**Capacity changes.** With k6, psql and a disposable DATABASE_URL, use an optimized binary. Keep the baseline and degraded results together with their commit and environment. Consult the capacity report before interpreting them.

```sh
cargo build --release -p railway-api --locked
RAILWAY_BIN=target/release/railway-api python3 bench/run.py --mixed --runs 4 --seats 400 --output /tmp/railway-baseline.json
RAILWAY_BIN=target/release/railway-api python3 bench/run.py --mixed --degraded --runs 4 --seats 400 --output /tmp/railway-degraded.json
RAILWAY_BIN=target/release/railway-api python3 bench/run.py --mixed --runs 4 --seats 400 --rate 40 --duration 12 --output /tmp/railway-admission-sweep.json
RAILWAY_BIN=target/release/railway-api python3 bench/run.py --mixed --runs 4 --seats 3600 --rate 44 --duration 300 --accounts 14000 --grants-per-run 28 --peers 128 --cooldown 20 --output /tmp/railway-soak.json
```

## Triage and sign-off

| Decision | Proposed release rule |
|---|---|
| Block release | Any overlapping confirmed ownership, partial successful group, duplicate economic charge, unauthorized access, lost acknowledged write outside the agreed RPO, or booking after the applicable cutoff. Preserve the smallest failing fixture and assign an owner immediately. |
| Hold the affected feature | Ambiguous attempts outlive the review policy without operator visibility, eligible groups starve with spare stock, a migration has no tested recovery path, or a required provider/host gate lacks evidence. |
| Investigate a regression | Compare repeated equivalent runs, quantify tail latency, conversion and recovery time, and identify where passengers waited. Set performance budgets for the intended deployment before sign-off. |
| Close a defect | Capture expected and observed behavior, add a regression that distinguishes them, verify it on the fix, rerun adjacent failure paths and independently reconcile durable state. An intermittent pass leaves the defect open. |

For each run retain the following record with the release or issue:

```text
Revision and local diff:
Environment, component versions and fixture seed:
Contract or invariant under test:
Initial inventory, passenger identities (synthetic) and expected outcome:
Action, fault boundary, clock and recovery deadline:
Client observations, response codes and correlation IDs:
Database, ledger and outbox evidence before and after recovery:
Offered work, unfinished work and latency or recovery measurements:
Result (pass / fail / inconclusive / deferred), owner and follow-up:
```

A backend reviewer signs off allocation and payment invariants. An operations reviewer verifies recovery, telemetry and migration evidence. The integration owner signs off each real provider and deployment-specific control when that phase starts. Keep open exceptions visible with their affected feature, user impact and next verification date.
