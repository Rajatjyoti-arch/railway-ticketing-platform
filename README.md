# Railway Ticketing Platform

A Rust backend for railway flash sales inspired by Tatkal. Passengers can search for a journey, join a waiting room, reserve a group of seats, check out and recover their booking if the connection drops.

**The central guarantee is one active owner per train, seat and route segment.** PostgreSQL enforces that guarantee across API replicas. Two passengers can reuse the same seat on non-overlapping parts of a route, and a group gets every requested seat or the transaction rolls back. [Reservation contract](https://github.com/Rajatjyoti-arch/railway-ticketing-platform/blob/codex/booking-reliability/docs/RESERVATION_CORE.md)

[Quick start](#quick-start) · [Architecture](#architecture) · [Benchmark results](#benchmark-results) · [Test and recovery evidence](#test-and-recovery-evidence)

The tested implementation and benchmark fixtures are on the [booking reliability branch](https://github.com/Rajatjyoti-arch/railway-ticketing-platform/tree/codex/booking-reliability).

## Benchmark results

| Local workload | Confirmations | Arrival-to-confirmation p99 |
| --- | ---: | ---: |
| Disk-backed soak at 28 arrivals/s for four minutes | 6,721 / 6,721 | 2.23 s |
| Disk-backed run at 120 arrivals/s for one minute | 7,200 / 7,200 | 2.33 s |
| Overload test at 180 arrivals/s for 30 seconds | 4,768 / 4,843 started | 5.96 s |

Each run used two API replicas, four trains, PostgreSQL and a k6 load generator on one laptop. The audit found **zero conflicting seat assignments and zero incomplete confirmations** in all three runs. The overload run missed 558 scheduled starts at the load generator and had 75 client errors. Latency includes queueing and mock checkout through observed confirmation. [Benchmark data](https://github.com/Rajatjyoti-arch/railway-ticketing-platform/blob/codex/booking-reliability/docs/benchmarks/testing-sustained-2026-12-08.json) · [Verification report](https://github.com/Rajatjyoti-arch/railway-ticketing-platform/blob/codex/booking-reliability/docs/BACKEND_TESTING_REPORT.md)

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

[Design rationale](https://github.com/Rajatjyoti-arch/railway-ticketing-platform/blob/codex/booking-reliability/docs/DESIGN_EVIDENCE.md) · [Tatkal and RAC rules](https://github.com/Rajatjyoti-arch/railway-ticketing-platform/blob/codex/booking-reliability/docs/TATKAL_QUOTA.md)

## Quick start

Use a Linux development environment with Git, Rust, CMake, a C/C++ toolchain, zlib development headers, curl, Python 3 and Docker Compose or Podman Compose. The demo uses local bearer sessions and mock payments. PostgreSQL is the only service required for this flow.

### Start the database

```sh
git clone --branch codex/booking-reliability \
  https://github.com/Rajatjyoti-arch/railway-ticketing-platform.git
cd railway-ticketing-platform

podman-compose up -d postgres
podman-compose ps
```

With Docker Compose, use `docker compose` in place of `podman-compose`. Once PostgreSQL is healthy, start the API. It applies the migrations at startup.

```sh
export DATABASE_URL='postgres://railway:local-development-only@127.0.0.1:55432/railway'
cargo run --locked -p railway-api
```

### Book two seats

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

curl --fail-with-body --silent --show-error -X POST \
  -H "Authorization: Bearer $TOKEN" "$API/v1/bookings/$BOOKING_ID/checkout" |
  python3 -m json.tool
```

Repeat the checkout request to read the same payment attempt. The worker advances it to `PAID`. Fetch `GET /v1/bookings/$BOOKING_ID` with the same bearer token to see the `CONFIRMED` booking and its seat numbers. The hold covers three route segments for each passenger.

### Run the event pipeline

The development profiles bring up Redis, a Kafka-compatible Redpanda broker, Prometheus and Grafana. The guide covers topic creation, the outbox relay, the availability projector, and operating a sale with live queue updates. [Local development guide](https://github.com/Rajatjyoti-arch/railway-ticketing-platform/blob/codex/booking-reliability/docs/LOCAL_DEVELOPMENT.md#run-the-event-pipeline)

## Test and recovery evidence

| Check | Observed behavior |
| --- | --- |
| **39 PostgreSQL reservation tests** | Group atomicity, overlapping-route races, ownership, retries, expiry, quota release and waitlist order. |
| **Connection loss and restart** | An incomplete request left no booking. A lost checkout response and API restart recovered one mock charge and the expected seat claims. |
| **Database, storage and messaging failures** | Recovered acknowledged bookings after primary promotion and point-in-time restore, tested a full WAL volume, and verified Redis cache recovery and duplicate Kafka delivery. |
| **Kubernetes smoke** | Replaced an API replica and verified service routing in a disposable kind cluster. |

[GitHub CI run](https://github.com/Rajatjyoti-arch/railway-ticketing-platform/actions/runs/48032363897) · [Kubernetes smoke run](https://github.com/Rajatjyoti-arch/railway-ticketing-platform/actions/runs/48031929392) · [Testing commands](https://github.com/Rajatjyoti-arch/railway-ticketing-platform/blob/codex/booking-reliability/docs/BACKEND_TESTING.md) · [Operations runbook](https://github.com/Rajatjyoti-arch/railway-ticketing-platform/blob/codex/booking-reliability/docs/OPERATIONS.md)

**Project status.** The booking backend, mock checkout, local recovery drills and Kubernetes smoke are implemented. Hosted deployment, real sign-in, a live payment provider and recovery across independent hosts remain open. [Project plan](https://github.com/Rajatjyoti-arch/railway-ticketing-platform/blob/codex/booking-reliability/docs/PROJECT_PLAN.md)
