# Local development guide

Use the [project README](../README.md) for the short booking demo. This guide covers the local stack, event pipeline, waiting room and optional services.

## Passenger demo

On Linux, use Python 3, Cargo, the build prerequisites below and native PostgreSQL 17 server tools on PATH. If needed, run `export PATH="$(pg_config --bindir):$PATH"`. The demo runs as an ordinary user. The launcher also needs Node.js 22 with npm, and builds the React site in `web/`. Set `RAILWAY_WEB_DIR` to a finished build to skip that step.

```sh
python3 scripts/demo-local.py --port 18053
```

Open [Railpass on port 18053](http://127.0.0.1:18053/). The launcher starts a private temporary PostgreSQL cluster on a Unix socket. Ctrl+C stops both processes and discards those fixtures. It ignores an inherited database or Redis URL. Set `RAILWAY_BIN` only when using a known prebuilt binary.

For an existing **disposable local** PostgreSQL database, run `npm ci && npm run build` in `web/`, then `cargo run --locked -p railway-api -- demo` from the repository root with the local DATABASE_URL. This alternative persists demo rows. It seeds three services in each direction for the next seven origin dates, inserting inventory only for new runs. Restart to extend the window. Use a separate database for real data. Default API mode excludes the guest issuer, and serves the site only when `WEB_DIR` names a build.

For frontend work, keep the API running on port 8080 and run `npm run dev` in `web/`.

Create an account or continue as a guest. Both use a one-hour bearer session in this tab’s session storage. Guests are eligible for Tatkal, and signing out discards access to their trips. New accounts need `allow-tatkal` or an administrator. Fares are samples based on class and distance, and no card details are collected. To exercise a waitlist, hold all six General Sleeper seats on Sunset Rajdhani. In a separate private window, join the waitlist for the same trip. Release the first hold, then open My trips in the second window to see the new offer.

### Accounts and administration

Grant the first administrator from the command line after they create an account. An address alone does not prove who owns an account, so the command also needs the account ID shown in their My trips page. The Administration page then publishes trains, sets fares and allows Tatkal booking. Each change is recorded in `admin_actions`.

```sh
cargo run --locked -p railway-api -- grant-admin you@example.com ACCOUNT_ID
```

`revoke-admin you@example.com` removes the role and signs that account out everywhere. `release-email someone@example.com` frees an address that a stranger registered.

### Email

Email is off until `SMTP_URL` is set. Once it is on, passengers must confirm their address before they book, and they get tickets, cancellations, waiting list offers and password reset links by email.

To try it without sending anything, start a local mailbox and read the messages at <http://127.0.0.1:8025>:

```sh
docker compose --profile mail up -d mail
export SMTP_URL=smtp://127.0.0.1:1025 MAIL_FROM='Railpass <tickets@example.com>' PUBLIC_URL=http://127.0.0.1:8080
```

Any provider with SMTP works, for example Amazon SES with `smtps://USER:PASSWORD@email-smtp.ap-south-1.amazonaws.com`. Percent-encode special characters in the password. Plain `smtp://` is refused except on this machine, and `PUBLIC_URL` must use HTTPS.

Messages are saved with the change they report and sent by a worker, which retries for a day. A crash just after sending can repeat a message. Links are stored only as digests, work once, and expire after 24 hours, or 30 minutes for a password.

| Setting | Default | Effect |
| --- | --- | --- |
| `HOLD_SECONDS` | `300` | Time to pay for a hold or waitlist offer, up to 600 |
| `DATABASE_POOL_SIZE` | `12` | PostgreSQL connections the request handlers share. Raise it on a larger host, keeping every replica and the migration task under the database’s own `max_connections` |
| `REQUIRE_TRAVELLERS` | `true` | Refuse payment until every passenger has a name and age |
| `WAITLIST_RULES` | `railway` | Limit the waiting list and fill groups in part. `whole-groups` waits until a group's seats are all free |
| `CHART_HOURS` | `8` | Prepare the [final passenger list](TATKAL_QUOTA.md) this long before departure. `0` turns it off |
| `CANCELLATION_RULES` | `railway` | Keep a [cancellation charge](RESERVATION_CORE.md#cancellation-charges). `full-refund` returns everything |
| `PUBLIC_URL` | unset | The site's own address, such as `https://rail.example`. Emails, shared links and the sitemap use it |
| `SMTP_URL`, `MAIL_FROM` | unset | [Send email](#email) and require confirmed addresses. Needs `PUBLIC_URL` |
| `AUTO_MIGRATE` | `true` | Apply migrations at startup, or only check them when `false` |
| `WEB_DIR` | unset | Serve a built site from this directory |
| `SEARCH_ENGINES` | unset | Set `allow` to let search engines list the public pages and offer them a sitemap. Needs `PUBLIC_URL`. Passenger pages always stay hidden |
| `EVENT_PIPELINE` | `kafka` | Set `off` when no relay runs, so events older than 30 days are removed |
| `PGHOST`, `PGUSER`, … | unset | Standard PostgreSQL variables, used when `DATABASE_URL` is missing |

### Describe a trip in words

The box above the search form sends one sentence to `POST /v1/ask`. A language model reports the places, day, class and number of people. The server turns "tomorrow" or "Friday" into a date, the site matches the places to real stations, and the ordinary search does the rest. The box appears only when `AI_URL` names an OpenAI-compatible server.

`docker compose --profile ai up -d ai` starts Qwen3 4B with llama.cpp on port 8081, for `AI_URL=http://127.0.0.1:8081/v1`. It needs about 3.5 GB of memory. On a four-core computer without a graphics card, the first answer took 10 seconds and later ones about 5. Questions are not logged, and this model sends nothing to the internet. Each visitor can ask 10 times a minute.

On 28 test sentences in English, Hindi and Hinglish, the model got 160 of 168 details right. Passengers should check the form, and the box tells them to.

### Shared answers

Each server keeps the answer to a search for five seconds and the station list for a minute, so many visitors asking the same thing cost one database read. Browsers also keep the station list for a minute. A newly published train or price can take that long to appear in search. Seat counts and bookings never use these copies.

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

### Browser regression

With a fresh launcher on port 18053, run the following in a second terminal. These tests create, pay and cancel synthetic bookings. Browser downloads are only needed for testing.

```sh
npm ci --prefix scripts/browser --ignore-scripts
scripts/browser/node_modules/.bin/playwright install chromium --only-shell
npm test --prefix scripts/browser
python3 scripts/check-contract.py
```

Set `RAILWAY_BIN` and the demo’s `DATABASE_URL` to include the administration checks. Set `CHROME_BIN` to an existing Chromium executable to skip the browser download. See [the HTTP contract](openapi.json) for requests, responses and error examples. The contract excludes the local-only guest issuer.

## Requirements for Compose

- Rust and Cargo (the project is currently developed with Rust 1.99.1).
- CMake, a C/C++ build toolchain and zlib development files for the bundled Kafka client.
- Rootless Podman and `podman-compose`, or a compatible Docker Compose installation.
- Enough memory for the services you start; run only the components needed for the current task.

## Start the database

The Compose configuration is for local development only. It binds ports to localhost and uses intentionally public, fixed development credentials; never use them in another environment.

```sh
podman-compose up -d postgres
podman-compose ps
```

Wait until `podman-compose ps` reports Postgres as healthy before running the database test. The database listens on `127.0.0.1:55432`. Its named volume persists across ordinary stops. `podman-compose down` removes containers but preserves named volumes; do not add `-v` unless you intend to delete the local data.

```sh
export DATABASE_URL='postgres://railway:local-development-only@127.0.0.1:55432/railway'
cargo test -p railway-api --test postgres --locked -- --ignored
```

If using `.env`, copy `.env.example` and run `set -a; . ./.env; set +a` in your shell to export its variables; Cargo does not load `.env` automatically. Never store real secrets in the repository.

## Run the API and checks

```sh
export DATABASE_URL='postgres://railway:local-development-only@127.0.0.1:55432/railway'
cargo run -p railway-api
# In another terminal:
curl http://127.0.0.1:8080/health/live
```

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo test -p railway-api --test reservations --locked -- --ignored --test-threads=1
```

The API applies embedded migrations on startup. To try a booking, start it, then seed a local demo train in another terminal:

```sh
podman-compose exec -T postgres psql -U railway -d railway -v ON_ERROR_STOP=1 < scripts/seed-demo.sql
# Export DATABASE_URL in this terminal too. The CLI issues a one-hour local session.
TOKEN=$(cargo run --quiet -p railway-api -- issue-session 00000000-0000-4000-8000-000000000002)
curl --fail-with-body http://127.0.0.1:8080/v1/holds \
  -H 'Content-Type: application/json' \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Idempotency-Key: demo-booking-1' \
  -d '{"run_id":"00000000-0000-4000-8000-000000000001","from_stop":0,"to_stop":3,"passengers":2}'
```

Use the returned booking UUID for checkout. Repeat the same POST to read the latest payment state. The local worker reconciles up to 64 attempts per pass. The fixed demo fare is INR 100 per passenger and the original 120-second hold deadline applies throughout checkout.

```sh
curl -X POST -H "Authorization: Bearer $TOKEN" "http://127.0.0.1:8080/v1/bookings/$BOOKING_ID/checkout"
```

The default mock provider captures a charge. Set `MOCK_PAYMENT_OUTCOME=decline` at startup to exercise a declined payment. The provider ledger commits separately from booking confirmation. Reconciliation uses the persisted attempt UUID to recover a captured charge after a lost response. Late captures and cancellations of paid tickets create a durable refund obligation that the worker processes idempotently.

To enable callback delivery, configure `MOCK_WEBHOOK_KEY` with at least 32 random bytes. POST JSON containing UUID fields `event_id` and `attempt_id` to `/v1/mock/webhooks`, with the hexadecimal HMAC-SHA256 of the raw body in `X-Mock-Signature`. A successful response means the notification was recorded. The worker checks the provider ledger for the actual outcome. Polling also recovers missing notifications.

## Optional services

Redis and a single-node Kafka-compatible Redpanda development broker are opt-in. They are not production clusters. Start them to exercise event publication and cached availability.

```sh
podman-compose --profile cache up -d redis
podman-compose --profile broker up -d redpanda
```

Redis listens on `127.0.0.1:56379`; the broker advertises `localhost:19092` to host clients and `redpanda:9092` within the Compose network. The CI recovery test runs against single-node Apache Kafka and Redis. The application currently connects to one Redis endpoint. Redis Cluster routing and replicated-broker failover remain future work.

If the broker image pull hits Docker Hub's anonymous rate limit, retry later, authenticate with Docker Hub, or use Google's public image cache and tag the image for the Compose configuration:

```sh
podman pull mirror.gcr.io/redpandadata/redpanda:v26.3.1
podman tag mirror.gcr.io/redpandadata/redpanda:v26.3.1 docker.redpanda.com/redpandadata/redpanda:v26.3.1
podman-compose --profile broker up -d redpanda
```

## Run the event pipeline

Create the local topic once. The publisher and consumer must use the same topic. Export these variables in each terminal, along with the database URL shown above.

```sh
podman-compose exec redpanda rpk topic create railway.booking.v1 --partitions 3 --replicas 1 --brokers redpanda:9092
export KAFKA_BROKERS=127.0.0.1:19092
export REDIS_URL=redis://127.0.0.1:56379/
```

Run each command in a separate terminal. Restart the API with `REDIS_URL` exported to enable cached reads.

```sh
cargo run -p railway-api -- publish-outbox
cargo run -p railway-api -- project-availability
cargo run -p railway-api
```

Query the demo train after seeding it. The response gives the number of physical seats free across every segment in the interval and the database snapshot time (`as_of`). A later hold can still lose a race.

```sh
curl --fail-with-body 'http://127.0.0.1:8080/v1/runs/00000000-0000-4000-8000-000000000001/availability?from_stop=0&to_stop=3'
```

Run the crash and cache recovery checks against dedicated development services. The test account needs permission to create schemas and Kafka topics. Tests use unique names and delete their fixture topics and schemas on success.

```sh
cargo test -p railway-api --lib stale_fill --locked -- --ignored
cargo test -p railway-api --test event_delivery --locked -- --ignored
```

### Delivery and recovery

- **Publish.** A relay leases one committed event for 15 seconds. PostgreSQL releases its row lock before the network call. The relay sends the event to Kafka keyed by train run and marks it published after broker acknowledgement. Its lease token fences a superseded relay. A crash in between can publish two records with the same event ID. A newer version of the same booking waits until the older version is marked published. A delayed duplicate may arrive later.
- **Consume.** The consumer invalidates the train's cached counts and records the event ID in one Redis script, then commits its Kafka offset. If a dependency fails, it reconnects and resumes from committed offsets. Redis remembers event IDs for 60 seconds. Older replays can trigger an extra cache miss. Invalidating the entire run also handles gaps and out-of-order arrivals because the next read queries current claims.
- **Read and rebuild.** On a cache miss, one SQL statement counts seats with no overlapping claim. A Redis generation check prevents a slow query from repopulating a cache invalidated during that read. Cache entries expire within 15 seconds of hash creation, even if the publisher stops. After Redis loss the first read of each itinerary rebuilds it from PostgreSQL. Each API instance admits up to 32 availability requests and four concurrent database lookups. Excess reads receive HTTP 429. A Redis outage still allows bounded database reads; booking writes use PostgreSQL directly.
- **Inspect lag.** The query below shows the current backlog and the age of its oldest event. Inspect consumer offsets separately with `rpk group describe railway-availability-v1`. Set up the [optional dead-letter topic](OPERATIONS.md#quarantine-a-malformed-booking-event) to isolate malformed records and preserve their source coordinates. Unsupported schema versions pause projection for replay after upgrade. Processing is currently serial within each worker, and published outbox retention is an open operational decision.

```sql
SELECT count(*) AS pending,
       now() - min(created_at) AS oldest_pending_age
FROM outbox_events
WHERE published_at IS NULL;
```

## Operate a flash sale

Enable a waiting room on an existing train run before the sale. Ordinary runs continue to accept direct holds. The example admits up to eight accounts per database-clock second for that run and accepts up to 1,000 distinct participants during its lifetime.

```sh
cargo run -p railway-api -- enable-sale "$RUN_ID" 8 1000
curl -X POST -H "Authorization: Bearer $TOKEN" "http://127.0.0.1:8080/v1/runs/$RUN_ID/queue"
curl -N -H "Authorization: Bearer $TOKEN" "http://127.0.0.1:8080/v1/runs/$RUN_ID/queue/events"
```

Append an RFC 3339 timestamp such as `2030-01-01T10:00:00+05:30` to the enable command to open admission at a scheduled time. Customers may join before opening. The dispatcher starts issuing grants at or after the configured time. Tickets are ordered by assigned sequence and reconnects preserve that sequence.

The initial POST joins or resumes the owner's ticket. For a 3A Tatkal journey, join with `?class=3A&quota=TATKAL`. A new join without these fields uses Sleeper General. The dispatcher preserves each ticket until its selected quota opens, and a grant can only be redeemed in that class and quota. GET on the same URL returns current state. The events endpoint streams snapshots, coalesces unchanged states and sends heartbeats. Reconnect with the same session to read the durable state. When admitted, send the returned `grant` in `X-Admission-Grant` with the hold request. A successful hold consumes the grant in its seat allocation transaction. A retry of the same successful request returns its booking. Unused grants expire after 30 seconds. Rejoining after expiry places the owner at the tail. Each account can create one successful booking per gated run.

The dispatcher chooses the oldest eligible tickets, with a per-run allowance and a global allowance of 32 grants per database-clock second shared by all API replicas. Adjacent windows can admit a burst near their boundary. Queue state and the signing key survive restarts in Postgres. Local abuse controls include per-account registration, a 120 queue request/second transport-peer limit per API instance, 32 concurrent business requests, eight concurrent queue requests, and 128 open SSE streams per instance by default. Deployments behind a proxy see the proxy as the peer. Large public sales need edge enforcement and a measured waiting-room tier.

Set `QUEUE_MAX_STREAMS` and `QUEUE_STREAM_MAX_AGE_SECONDS` when running the API to tune stream capacity and lifetime. Stream lifetime defaults to 30 seconds and ends earlier on known session expiry or server shutdown. The queue uses a separate PostgreSQL pool to protect booking and worker connections.

`GET /metrics` exports request-duration histograms by route and status, plus `railway_queue_streams_active` for occupied SSE slots. SSE duration measures the time to send the headers. Keep metrics on an internal route. See the [deployment and recovery guide](OPERATIONS.md).

The [capacity report](CAPACITY.md) gives measured hot-train, distributed and sold-out results with the k6 harness and its audit. The [design evidence](DESIGN_EVIDENCE.md) connects public flash-sale behavior to architecture decisions.

## Search, waitlist and shared berths

Holds, waitlist requests and availability can specify a fare class and either General or Tatkal quota. The [Tatkal reservation guide](TATKAL_QUOTA.md) covers configuring seats, authorizing local accounts, and releasing unused quota at charting.

Search accepts uppercase station codes and the train's origin date. Results contain the stop indices to use for holds and an opaque run UUID. Follow the returned `next_after` UUID with `after` for another page. For repeated stations on one run, search returns the earliest valid boarding–destination pair.

```sh
curl 'http://127.0.0.1:8080/v1/search?from=NDLS&to=HWH&origin_date=2030-01-01'
```

A passenger can POST the hold payload to `/v1/waitlist` with a bearer session, an idempotency key and, for a gated run, the admission grant. The service offers a group the seats that are free as a normal hold, and the rest of the group keeps its place as a separate waiting entry. The list accepts up to 60% of a class's berths in AC classes and 30% in others, and at least 12 passengers. With `WAITLIST_RULES=whole-groups` it offers only entire groups. The owner reads `GET /v1/waitlist/{id}` to find the booking and checks out through its normal endpoint. Withdraw a pending entry with `POST /v1/waitlist/{id}/cancel`. Once an offer exists, cancel its booking.

Add `?accept_rac=true` to the waitlist request to accept a shared berth in the demo's dedicated RAC coach. Each RAC berth has two separately claimable places per route segment. `shared_berth` and `rac_places` in the booking identify the accommodation. The demo charges the same fixed fare. An upgrade atomically acquires full seats and releases shared claims, preserves the booking, payment and original deadline, and emits one versioned event. For overlapping journeys, older eligible entries take precedence for their resource type. Disjoint trips may proceed. Head-of-line blocking of smaller groups is an explicit fairness choice.

Operators can set `sales.proof_bits` to a value from 0 to 22. Zero disables the challenge. On HTTP 428, read `GET /v1/runs/{id}/queue/challenge` using the same session. For the advertised window, SHA-256 of the 32 decoded challenge bytes followed by an unsigned big-endian 64-bit nonce must have at least the requested number of leading zero bits. Submit `window.nonce` as decimal integers in `X-Queue-Proof`. Reconnecting to an existing waiting or admitted ticket preserves its place. A public rollout would need an accessible alternative to client computation.
