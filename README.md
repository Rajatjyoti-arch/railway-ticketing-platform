# Railway ticketing platform

An in-progress Rust backend project exploring high-contention railway bookings. The first goal is correct, durable seat-segment allocation under concurrent requests; scaling experiments follow a working baseline. See [the project plan](docs/PROJECT_PLAN.md).

The local API supports authenticated group holds, mock checkout, cancellation, expiry and refund recovery. PostgreSQL owns seat-segment claims and stores versioned outbox records. The [reservation contract](docs/RESERVATION_CORE.md) describes the ownership rules.

## Requirements

- Rust and Cargo (the project is currently developed with Rust 1.99.1).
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
podman exec -i railway-ticketing_postgres_1 psql -U railway -d railway -v ON_ERROR_STOP=1 < scripts/seed-demo.sql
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

Redis and a single-node Kafka-compatible Redpanda development broker are opt-in. They are not production clusters. Start them when their milestones need them:

```sh
podman-compose --profile cache up -d redis
podman-compose --profile broker up -d redpanda
```

Redis listens on `127.0.0.1:56379`; the broker advertises `localhost:19092` to host clients and `redpanda:9092` within the Compose network. Their configuration and compatibility must be tested as part of integration. The Redpanda development mode is not durable enough to model production Kafka guarantees.

If the broker image pull hits Docker Hub's anonymous rate limit, retry later, authenticate with Docker Hub, or use Google's public image cache and tag the image for the Compose configuration:

```sh
podman pull mirror.gcr.io/redpandadata/redpanda:v26.3.1
podman tag mirror.gcr.io/redpandadata/redpanda:v26.3.1 docker.redpanda.com/redpandadata/redpanda:v26.3.1
podman-compose --profile broker up -d redpanda
```

## Architecture direction

Postgres will own durable claims for each train run, seat, and occupied route segment. Redis will serve cache/read-model roles, and Kafka-compatible messaging will distribute committed events through a transactional outbox. A successful hold must follow a committed claim; payment completion and expiry require idempotent, durable transitions. The complete requirements and milestone gates are in the plan.
