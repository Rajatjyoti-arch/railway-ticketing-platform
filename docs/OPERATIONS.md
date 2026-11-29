# Deployment and recovery

## Kubernetes

The base in `ops/k8s` runs two API replicas, one outbox relay and one availability projector behind a ClusterIP service. The application accepts SIGTERM and gives HTTP connections time to drain. SSE streams rotate after 30 seconds by default and drain on SIGTERM. Workers recover unfinished work from PostgreSQL leases and committed Kafka offsets.

Build the image with `docker build -t railway-api:local .`. For a local kind cluster, load it with `kind load docker-image railway-api:local --name CLUSTER`. For a shared cluster, use a Kustomize overlay to select an image in an accessible registry pinned by digest. Provision the namespace-scoped `railway-connections` Secret from a secret manager before applying the base. It supplies `DATABASE_URL`, `REDIS_URL` and `KAFKA_BROKERS`. Create the booking topic with enough partitions for the consumer replicas. Keep the service and metrics private until an authenticated edge, TLS and a trusted proxy policy are configured.

```sh
kubectl apply -k ops/k8s
kubectl rollout status deployment/railway-api
kubectl port-forward service/railway-api 8080:8080
```

A steady-state deployment with two API replicas and one relay has a maximum of 46 application PostgreSQL connections. Each API uses up to 12 for bookings and background work and five for waiting-room reads, joins and its listener. The relay uses up to 12. The projector uses Kafka and Redis. Budget for rolling surge pods, probes that share the pools, migrations, incident access and other clients when sizing PostgreSQL. All DB-using processes currently run migrations on startup. Schema changes must remain compatible with overlapping versions.

The Kubernetes smoke workflow builds the image, starts disposable dependencies on kind, deploys the base, removes one API pod, and checks readiness and metrics through the Service. The dependency deployments in that workflow are ephemeral test fixtures.

## Investigate a slow sale

1. Compare queue wait and successful hold latency separately. Inspect HTTP 429s, scoped per-replica peer limits and the number of `WAITING` entries by run. Raising the admission rate increases concurrent writes to a hot train.
2. Compare the oldest unpublished outbox event with the Kafka consumer lag. If the relay is down, booking commits accumulate in PostgreSQL. If the projector is down, cached counts age out within 15 seconds. Neither condition transfers seat ownership.
3. Query overdue holds and old pending or refund-pending payments. Leave reconciliation enabled during recovery. The [reservation contract](RESERVATION_CORE.md) describes release and confirmation transitions.
4. Treat the current PostgreSQL primary as the sole writer. Fence an old writer before promoting a standby. Recovery of acknowledged bookings depends on which standby acknowledged the commit and how promotion is coordinated.

The load runner can exercise a logical backup and restore on a disposable database. Pass `--restore`; it renames only its own randomly generated fixture schema, restores the dump with its original name and reruns the booking audit. Timings include restore and verification of the fixture. They exclude detection, operator response and full-instance recovery.

## Exercise primary loss

Run `python3 scripts/failover-drill.py` as a non-root user with matching PostgreSQL server/client binaries on PATH and a built debug API binary (or `RAILWAY_BIN`). The drill creates isolated clusters with private Unix sockets, enables synchronous remote apply and confirms a paid booking. It stops the old primary immediately, kills the original API, promotes the verified standby and starts the API against it. A replay must return the same confirmed booking, and a rival must receive an inventory conflict.

On the development laptop the drill recovered one acknowledged booking and its two claims and verified the rival was rejected in 0.341 seconds from initiating the stop. This small, single-host exercise measures manual-sequence primitives. Network partitions, stale client routing, cross-zone latency, quorum selection and remote fencing still require a distributed environment. Entrust failover to a tested cluster manager or managed database before exposing a public sale.

## Local observability

Run the API on port 8080. On Linux, `podman-compose --profile observe up -d prometheus grafana` makes the configured Prometheus instance available on loopback port 19090 and the Railway API Grafana dashboard on port 13000. The dashboard shows request rate, response p99, load shedding and server errors by route. Histograms measure response headers. The `railway_queue_streams_active` gauge reports occupied SSE slots per API process. Before raising the stream cap, verify the file-descriptor budget and memory under realistic reconnect traffic.

Set `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT=http://127.0.0.1:4318/v1/traces` to export spans to a local OTLP/HTTP receiver. Request spans use route templates. Allocation, checkout, reconciliation and outbox publication have operation spans. Without an exporter endpoint the application keeps local JSON logs and Prometheus metrics. A local OTLP receiver captured protobuf spans for a station-search request. The local Grafana dashboard uses a provisioned Prometheus data source.

## Native loopback services

The API and workers can run against native PostgreSQL, Redis or Valkey, and Apache Kafka with the same environment variables as Compose. For example, when a container namespace is unavailable, start a disposable PostgreSQL cluster with the installed server binaries on PATH.

```sh
rail_lab=$(mktemp -d /tmp/railway-db.XXXXXX)
initdb -A trust -D "$rail_lab/data"
pg_ctl -D "$rail_lab/data" -l "$rail_lab/postgres.log" -o "-k $rail_lab -h '' -p 55439" start
export DATABASE_URL="postgres://$(id -un)@localhost:55439/postgres?host=$rail_lab"
cargo run -p railway-api
```

The example uses a private Unix socket and a disposable cluster owned by the current user. When the API is stopped, run `pg_ctl -D "$rail_lab/data" -m fast stop`. Redis and Kafka are optional for testing checkout, the waiting room and the reservation core.

A separate local broker-stop drill confirmed a paid booking with Kafka offline. PostgreSQL retained both outbox rows. Restarting the single broker allowed the relay to publish both within 14.8 seconds of restart initiation. The original booking retained its two claims. The time covers a single development broker and its retry lease.


## TLS edge failover drill

Run `python3 bench/tls_edge.py --connections 1024` with PostgreSQL, NGINX, OpenSSL and the release binary available locally. Set `NGINX_BIN` to pass a specific binary. The harness starts two API processes and an NGINX TLS listener bound to loopback, trusts a temporary certificate in its clients, and creates a disposable PostgreSQL schema. It holds streams open through the proxy timeout, kills one API replica, and checks queue tickets, grant uniqueness and paid booking completion on the surviving replica. Use `--socket-peer-only` to measure aggregation under the default per-socket-peer rate limit.

`TRUSTED_PROXY_IP` enables the waiting-room limiter to read a single `X-Real-IP` value from one configured socket peer. The proxy must overwrite that header with its observed client address. Keep the API listener behind that trusted peer and use network isolation to protect the trust boundary. Direct traffic from any other peer uses its transport address. An invalid, missing or repeated address from the configured proxy receives HTTP 400.
