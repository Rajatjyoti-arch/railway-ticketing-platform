# Railway ticketing platform

An in-progress Rust backend project exploring high-contention railway bookings. The first goal is correct, durable seat-segment allocation under concurrent requests; scaling experiments follow a working baseline. See [the project plan](docs/PROJECT_PLAN.md).

**Current status:** a Postgres-backed reservation core with segment claims, group holds, idempotency, cancellation, expiry, transactional outbox records, and concurrent integration tests. Payments, authentication, admission queues, event publication, and scale claims are not implemented. Read the [reservation contract](docs/RESERVATION_CORE.md) for the behavior and limitations.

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
curl --fail-with-body http://127.0.0.1:8080/v1/holds \
  -H 'Content-Type: application/json' \
  -H 'X-User-Id: 00000000-0000-4000-8000-000000000002' \
  -H 'Idempotency-Key: demo-booking-1' \
  -d '{"run_id":"00000000-0000-4000-8000-000000000001","from_stop":0,"to_stop":3,"passengers":2}'
```

`X-User-Id` is a development-only identity header, **not authentication**. Keep the API on localhost. Reusing the key returns the same booking without renewing its hold. Hold lifetime is 120 seconds; the background worker releases expired claims.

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
