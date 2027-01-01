# Railpass

[![CI](https://github.com/Rajatjyoti-arch/railway-ticketing-platform/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/Rajatjyoti-arch/railway-ticketing-platform/actions/workflows/ci.yml)

Search 9,883 Indian stations, hold seats for a group and get a ticket, with fair queues when many people want the same train. Railpass is a complete booking site: a Rust API, a React front end and PostgreSQL.

![The Railpass home page: an orange and grey train on a curve between hills, under the words Take your seat](docs/images/railpass.jpg)

Scroll, and the camera moves up to the nose, through the windscreen and into the coach, then turns to a window seat, where the booking panel waits.

![The booking panel of frosted glass over a window seat. One sentence in Hinglish has filled in the stations, date, class and passengers](docs/images/booking.jpg)

The train pictures were made with Google AI and are not photographs. The site says so in its footer.

**One seat never has two owners.** PostgreSQL enforces one active owner per train, seat and part of the route, across every copy of the server. Two passengers can still use the same seat on different parts of a journey. [How that works](docs/RESERVATION_CORE.md)

> **Test project.** Railpass is not connected to Indian Railways or IRCTC, and its tickets are not valid for travel. Payments are simulated and fares are samples.

## What it does

- **Finds real trains.** [9,883 stations and 15,159 running trains](docs/TIMETABLE.md) with their times and running days, loaded with one command.
- **Understands a sentence.** Type "kal dilli se mumbai jaana hai, 2 log, 3AC" and AI fills in the form. It runs on your own computer, and it only fills in fields, so it cannot invent a train or a price.
- **Books like a railway.** Coach and berth numbers, General and Tatkal quotas, PNRs, and a waiting list that nobody can jump. The demo also has shared RAC berths.
- **Survives a rush.** A waiting room lets people in at a steady pace, and a repeated click or lost connection never books or charges twice.
- **Follows a trip to the end.** Tickets by email, a final passenger list before departure, and cancellation charges that grow as departure approaches.
- **Handles the rest.** Accounts, password reset, trips, refunds, and an administration page for trains and fares.
- **Built to be accessible.** Works on phone and desktop and by keyboard. Every page is checked automatically for accessibility problems, and people who prefer less motion start at the booking panel.
- **Answers every touch.** You hold a button to cancel a trip, drag the ticket to lean it, pull My trips down to refresh it, and save a route with a heart. Each has a keyboard way too, except leaning the ticket, which is only for fun.
- **Shown in 3D.** The coach with your seat lit up, and a map of India built from its stations, are drawn in the browser from code.

<img src="docs/images/ticket.png" alt="A confirmed test ticket on a Vande Bharat with its PNR and two passengers, whose seats are lit in a 3D coach" width="560">

## Quick start

### See the whole site

Install [Docker Desktop](https://www.docker.com/products/docker-desktop/) on Windows, macOS or Linux. Keep about 15 GB of disk space free, and 8 GB of memory or more. Then run:

```sh
git clone https://github.com/Rajatjyoti-arch/railway-ticketing-platform.git
cd railway-ticketing-platform
docker compose --profile site up --build -d
```

Open [Railpass](http://127.0.0.1:8080/) and create an account. The first start builds the site, loads every station and train, and downloads a 2.5 GB AI model. You can book while the model is still downloading.

`docker compose --profile site stop` stops it and keeps your bookings. The timetable comes from an [independent project](docs/TIMETABLE.md#source-and-licence), so read its terms before any commercial use.

### Try the demo without Docker

On Linux, install Git, Rust, CMake, a C/C++ toolchain, zlib development headers, Node.js 22, Python 3 and PostgreSQL 17 server tools (`initdb`, `postgres` and `pg_isready` on PATH). Run as an ordinary user.

```sh
git clone https://github.com/Rajatjyoti-arch/railway-ticketing-platform.git
cd railway-ticketing-platform
python3 scripts/demo-local.py
```

Open [Railpass](http://127.0.0.1:8080/), choose a train and continue as a guest. The demo has a few made-up trains in a temporary database, and Ctrl+C discards everything.

### Run it from source

This needs the tools above, Docker or Podman Compose, and `psql`.

```sh
docker compose up -d postgres
export DATABASE_URL='postgres://railway:local-development-only@127.0.0.1:55432/railway'
cargo run --locked -p railway-api -- migrate
python3 scripts/import-timetable.py
docker compose --profile ai up -d ai
npm ci --prefix web && npm run build --prefix web
AI_URL=http://127.0.0.1:8081/v1 WEB_DIR=web/dist cargo run --locked -p railway-api
```

Leave out the `ai` line and `AI_URL` to run without AI.

[Book with curl, run the event pipeline and see every setting](docs/LOCAL_DEVELOPMENT.md) · [API reference](docs/openapi.json)

## Architecture

```mermaid
flowchart LR
    Client["Passenger site<br/>React"] -->|"REST and server-sent events"| API["Rust API replicas<br/>Axum and Tokio"]
    API -->|"Queue, holds and booking state"| DB[("PostgreSQL<br/>Seat claims and outbox")]
    API -->|"Availability reads"| Cache[("Redis")]
    DB -->|"Committed outbox rows"| Relay["Outbox relay"]
    Relay --> Broker["Kafka"]
    Broker --> Projector["Availability projector"]
    Projector -->|"Invalidate cached counts"| Cache
    Worker["Payment worker<br/>Simulated or Stripe"] <-->|"Checkout and refunds"| DB
```

| Decision | What it gives the passenger |
| --- | --- |
| **Segment claims in PostgreSQL** | A unique key on `(run_id, seat_no, segment)` prevents overlapping allocations. The hold, assignments, claims and booking event commit in one transaction. |
| **Durable waiting room** | PostgreSQL stores queue positions. Reconnecting preserves an eligible ticket, and signed admission grants are scoped to the account, train, class and quota. The API streams status updates over SSE. |
| **Idempotent checkout** | A repeated request can recover the same booking after a timeout. Payment attempts have stable IDs. The reconciliation worker resolves uncertain outcomes and refunds late captures after the seat has been released. |
| **Cached availability with a database check** | Kafka events invalidate Redis entries. Availability reads can fall back to PostgreSQL. The hold transaction always checks current claims before it commits. |
| **Trains created on first booking** | The timetable repeats, so search reads it directly. A dated train gets its coaches and berths when someone first books it, which avoids hundreds of millions of seat rows. |
| **Shared answers** | Identical searches share a result for five seconds. Seat counts and bookings never do. |
| **Railway booking rules** | General and Tatkal quotas, boarding cutoffs for overnight journeys, a limited waiting list filled in order, and RAC shared berths. |

[Design rationale](docs/DESIGN_EVIDENCE.md) · [Tatkal and RAC rules](docs/TATKAL_QUOTA.md) · [What large railways do](docs/RAILWAY_PRACTICE.md)

## Load tests

All of these ran on one computer with simulated payments. They compare versions and are not a promise of capacity.

**National timetable, 24 December 2026.** At 60 searches and 20 bookings a second, every booking succeeded, and 100 people booking the same new train at once got 100 different berths. When everyone asks for the same search, one server answered 1,500 a second in 0.25 ms. [Method and results](docs/LOAD.md)

**Flash sale, 13 December 2026.** Two servers and four trains:

| Local workload | Confirmations | Arrival-to-confirmation p99 |
| --- | ---: | ---: |
| Disk-backed soak at 28 arrivals/s for four minutes | 6,721 / 6,721 | 2.23 s |
| Latest disk-backed run at 120 arrivals/s for one minute | 7,201 / 7,201 | 2.349 s |
| Overload test at 180 arrivals/s for 30 seconds | 4,768 / 4,843 started | 5.96 s |

Each run used two API replicas, four trains, PostgreSQL and k6 on one laptop. The latest run completed **14,402 search and availability reads**, then confirmed every started journey. The generator started one extra journey on the window boundary. After 721 intentional cancellations and refunds, the database held **6,480 paid bookings and 19,440 segment claims**. The audit found zero conflicting assignments or incomplete confirmations.

The earlier overload run missed 558 scheduled starts and recorded 75 client failures. The soak and overload measurements used an earlier revision. These local results include queueing and simulated payments. One million stored queue entries and 16,000 live streams were separate experiments. [Latest evidence and failed trials](docs/RELEASE_VERIFICATION.md) · [Earlier results](docs/benchmarks/testing-sustained-2026-12-08.json) · [Capacity model](docs/CAPACITY.md)

## Tests

| Check | Observed behavior |
| --- | --- |
| **92 PostgreSQL reservation tests** | Group atomicity, overlapping-route races, ownership, account limits, retries, expiry, quota release and waitlist order. |
| **Connection loss and restart** | An incomplete request left no booking. A lost checkout response and API restart recovered one mock charge and the expected seat claims. |
| **Database, storage and messaging failures** | Recovered acknowledged bookings after primary promotion and point-in-time restore, tested a full WAL volume, and verified Redis cache recovery and duplicate Kafka delivery. |
| **Browser recovery** | Dropped committed hold, checkout and cancellation responses in Chromium. Recovered a single trip, verified the refund and promoted a waiting passenger on mobile. |
| **Kubernetes and KEDA** | Replaced an API replica, kept a paid booking across a configuration rollout and rollback of one image, scaled the API and Kafka projectors and recovered the Redis projection in kind. |
| **Writer reroute** | Shut down the primary, verified WAL replay, established a replacement synchronous standby and accepted a fresh write without restarting the API. |

[Testing commands](docs/BACKEND_TESTING.md) · [Operations runbook](docs/OPERATIONS.md) · [Recovery](docs/RECOVERY.md)

## Status

Railpass runs locally and has never been deployed.

| Part | State |
| --- | --- |
| Accounts and email | Confirmed addresses, password reset and emailed tickets. Tested with a local mailbox, not a real provider |
| [AI trip box](docs/LOCAL_DEVELOPMENT.md#describe-a-trip-in-words) | Works with a model on the same computer. The AWS test site runs without it |
| [Card payments](docs/INTEGRATIONS.md#stripe-cards) | Stripe code tested only against a local imitation |
| [AWS test site](docs/AWS_DEPLOYMENT.md) | One command puts it online. GitHub builds and starts its images on every push. Not yet deployed to AWS |
| Security | Audited with [Cloudflare's audit skill](https://github.com/cloudflare/security-audit-skill). No person has tested it yet |

The [launch plan](docs/LAUNCH_PLAN.md) lists what is needed before real passengers use it, starting with permission to sell tickets.
