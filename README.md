# Railway Ticketing Platform

A Rust backend for railway flash sales inspired by Tatkal. Passengers can search for a journey, join a waiting room, reserve a group of seats, check out and recover their booking if the connection drops.

**The central guarantee is one active owner per train, seat and route segment.** PostgreSQL enforces that guarantee across API replicas. Two passengers can reuse the same seat on non-overlapping parts of a route, and a group gets every requested seat or the transaction rolls back. [Reservation contract](docs/RESERVATION_CORE.md)

[Quick start](#quick-start) · [Architecture](#architecture) · [Benchmark results](#benchmark-results) · [Test and recovery evidence](#test-and-recovery-evidence)

[OpenAPI reference](docs/openapi.json) · [Release verification](docs/RELEASE_VERIFICATION.md) · [Deployment profiles](docs/DEPLOYMENT.md) · [Roadmap](docs/PROJECT_PLAN.md)

![Railpass search from Howrah Junction to New Delhi beside a map of India drawn from its railway stations](docs/images/railpass.png)

The site can search [9,883 Indian stations and 15,159 running trains](docs/TIMETABLE.md), loaded with one command. [Railway practice](docs/RAILWAY_PRACTICE.md) explains the design choices taken from Indian Railways and China's 12306. Railpass is independent and cannot issue real railway tickets.

## Benchmark results

| Local workload | Confirmations | Arrival-to-confirmation p99 |
| --- | ---: | ---: |
| Disk-backed soak at 28 arrivals/s for four minutes | 6,721 / 6,721 | 2.23 s |
| Latest disk-backed run at 120 arrivals/s for one minute | 7,201 / 7,201 | 2.349 s |
| Overload test at 180 arrivals/s for 30 seconds | 4,768 / 4,843 started | 5.96 s |

Each run used two API replicas, four trains, PostgreSQL and k6 on one laptop. The latest run completed **14,402 search and availability reads**, then confirmed every started journey. The generator started one extra journey on the window boundary. After 721 intentional cancellations and refunds, the database held **6,480 paid bookings and 19,440 segment claims**. The audit found zero conflicting assignments or incomplete confirmations.

The earlier overload run missed 558 scheduled starts and recorded 75 client failures. The soak and overload measurements used an earlier revision. These local results include queueing and simulated payments. One million stored queue entries and 16,000 live streams were separate experiments. [Latest evidence and failed trials](docs/RELEASE_VERIFICATION.md) · [Earlier results](docs/benchmarks/testing-sustained-2026-12-08.json) · [Capacity model](docs/CAPACITY.md)

## Why the availability query changed

On a new sale, one availability request scanned the claim index 2,000 times. Subtracting occupied seat numbers from eligible ones with SQL EXCEPT let PostgreSQL read the two sets independently. The profiled mean query time went from 196 ms in an overloaded run to 6.8 ms in the final run. PostgreSQL still checks ownership when the hold commits. [Query plans and paired measurements](docs/RELEASE_VERIFICATION.md#diagnosis-and-fix)

## Architecture

```mermaid
flowchart LR
    Client["Passenger client"] -->|"REST and server-sent events"| API["Rust API replicas<br/>Axum and Tokio"]
    API -->|"Queue, holds and booking state"| DB[("PostgreSQL<br/>Seat claims and outbox")]
    API -->|"Availability reads"| Cache[("Redis")]
    DB -->|"Committed outbox rows"| Relay["Outbox relay"]
    Relay --> Broker["Kafka"]
    Broker --> Projector["Availability projector"]
    Projector -->|"Invalidate cached counts"| Cache
    Worker["Payment worker<br/>Mock ledger"] <-->|"Checkout and refunds"| DB
```

| Decision | What it gives the passenger |
| --- | --- |
| **Segment claims in PostgreSQL** | A unique key on `(run_id, seat_no, segment)` prevents overlapping allocations. The hold, assignments, claims and booking event commit in one transaction. |
| **Durable waiting room** | PostgreSQL stores queue positions. Reconnecting preserves an eligible ticket, and signed admission grants are scoped to the account, train, class and quota. The API streams status updates over SSE. |
| **Idempotent checkout** | A repeated request can recover the same booking after a timeout. Payment attempts have stable IDs. The reconciliation worker resolves uncertain outcomes and refunds late captures after the seat has been released. |
| **Cached availability with a database check** | Kafka events invalidate Redis entries. Availability reads can fall back to PostgreSQL. The hold transaction always checks current claims before it commits. |
| **Railway booking rules** | General and Tatkal quotas, boarding cutoffs for overnight journeys, waitlist priority and RAC shared berths are exercised by PostgreSQL tests. |

[Design rationale](docs/DESIGN_EVIDENCE.md) · [Tatkal and RAC rules](docs/TATKAL_QUOTA.md)

## Quick start

### Try a complete booking

On Linux, install Git, Rust, CMake, a C/C++ toolchain, zlib development headers, Node.js 22, Python 3 and PostgreSQL 17 server tools. Ensure `initdb`, `postgres` and `pg_isready` are on PATH. Run as an ordinary user.

```sh
git clone https://github.com/Rajatjyoti-arch/railway-ticketing-platform.git
cd railway-ticketing-platform
python3 scripts/demo-local.py
```

Open [Railpass](http://127.0.0.1:8080/). Choose a train, sign up or continue as a guest, name the passengers and complete a simulated payment. **My trips** shows the booking, cancellation and refund status. Try the evening service for live admission. The launcher starts a private temporary database with seven days of synthetic trains. Ctrl+C stops the demo and discards its data. [Browser regression and waitlist walkthrough](docs/LOCAL_DEVELOPMENT.md#passenger-demo)

### Run the API with Compose

For persistent local data, use Docker Compose or Podman Compose, curl and Python 3. From the repository root, start PostgreSQL.

```sh
podman-compose up -d postgres
podman-compose ps
```

With Docker Compose, use `docker compose` in place of `podman-compose`. Once PostgreSQL is healthy, start the API. By default it applies the migrations at startup.

```sh
export DATABASE_URL='postgres://railway:local-development-only@127.0.0.1:55432/railway'
cargo run --locked -p railway-api
```

### Book two seats with curl

Open a second terminal in the repository root. Wait for readiness before seeding the demo train.

```sh
export DATABASE_URL='postgres://railway:local-development-only@127.0.0.1:55432/railway'
API=http://127.0.0.1:8080
curl --fail --silent --show-error "$API/health/ready"
podman-compose exec -T postgres psql -U railway -d railway -v ON_ERROR_STOP=1 < scripts/seed-demo.sql

TOKEN=$(target/debug/railway-api issue-session 00000000-0000-4000-8000-000000000002)
BOOKING_ID=$(
  curl --fail-with-body --silent --show-error "$API/v1/holds" \
    -H "Authorization: Bearer $TOKEN" \
    -H "Idempotency-Key: demo-$(date +%s)" \
    -H 'Content-Type: application/json' \
    -d '{"run_id":"00000000-0000-4000-8000-000000000001","from_stop":0,"to_stop":3,"passengers":2}' |
    python3 -c 'import json, sys; print(json.load(sys.stdin)["id"])'
)

curl --fail-with-body --silent --show-error -X PUT "$API/v1/bookings/$BOOKING_ID/travellers" \
  -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"travellers":[{"name":"Asha Rao","age":31},{"name":"Dev Rao","age":4}]}' > /dev/null

curl --fail-with-body --silent --show-error -X POST \
  -H "Authorization: Bearer $TOKEN" "$API/v1/bookings/$BOOKING_ID/checkout" |
  python3 -m json.tool
```

Repeat the checkout request to read the same payment attempt. The worker advances it to `PAID`. Fetch `GET /v1/bookings/$BOOKING_ID` with the same bearer token to see the `CONFIRMED` booking and its seat numbers. The hold covers three route segments for each passenger.

### Run the event pipeline

The development profiles bring up Redis, a Kafka-compatible Redpanda broker, Prometheus and Grafana. The guide covers topic creation, the outbox relay, the availability projector, and operating a sale with live queue updates. [Local development guide](docs/LOCAL_DEVELOPMENT.md#run-the-event-pipeline)

## Test and recovery evidence

| Check | Observed behavior |
| --- | --- |
| **76 PostgreSQL reservation tests** | Group atomicity, overlapping-route races, ownership, account limits, retries, expiry, quota release and waitlist order. |
| **Connection loss and restart** | An incomplete request left no booking. A lost checkout response and API restart recovered one mock charge and the expected seat claims. |
| **Database, storage and messaging failures** | Recovered acknowledged bookings after primary promotion and point-in-time restore, tested a full WAL volume, and verified Redis cache recovery and duplicate Kafka delivery. |
| **Browser recovery** | Dropped committed hold, checkout and cancellation responses in Chromium. Recovered a single trip, verified the refund and promoted a waiting passenger on mobile. |
| **Kubernetes and KEDA** | Replaced an API replica, kept a paid booking across a configuration rollout and rollback of one image, scaled the API and Kafka projectors and recovered the Redis projection in kind. |
| **Writer reroute** | Shut down the primary, verified WAL replay, established a replacement synchronous standby and accepted a fresh write without restarting the API. |

[GitHub CI run](https://github.com/Rajatjyoti-arch/railway-ticketing-platform/actions/runs/49122968585) · [Kubernetes smoke run](https://github.com/Rajatjyoti-arch/railway-ticketing-platform/actions/runs/49122967632) · [Testing commands](docs/BACKEND_TESTING.md) · [Operations runbook](docs/OPERATIONS.md)

**Project status.** Railpass runs locally. Accounts use email and password without email verification or password reset yet, and all fares are samples. [Stripe card payments](docs/INTEGRATIONS.md#stripe-cards) are written and tested only against a local imitation. The [private AWS test site](docs/AWS_DEPLOYMENT.md) passes offline checks and has never been deployed. The [launch plan](docs/LAUNCH_PLAN.md) lists what is still needed before real passengers use it.
