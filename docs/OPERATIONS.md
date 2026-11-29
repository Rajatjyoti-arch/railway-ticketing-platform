# Deployment and recovery

## Upgrade across migrations 0014 and 0015

Schedule a maintenance window for this upgrade. Drain and stop old API and relay processes before applying the new schema. Old dispatchers ignore class-specific queue rules and old payment workers ignore payment leases. Start a single new process to apply the migrations, then bring up the other replicas and verify queue status, hold expiry and payment reconciliation before opening admission. On a large database, rehearse the deadline backfill and index creation on a restored copy to measure the write pause.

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

Run as a non-root user with matching PostgreSQL server/client binaries on PATH and a built debug API binary or `RAILWAY_BIN`.

```sh
python3 scripts/failover-drill.py
python3 scripts/failover-drill.py --vm-standby --output /tmp/railway-vm-failover.json
python3 scripts/failover-drill.py --pitr --output /tmp/railway-pitr.json
```

The default uses two PostgreSQL processes on private Unix sockets. `--vm-standby` streams WAL over TCP into a Linux guest using the [QEMU prerequisites](CAPACITY.md#linux-guest-capacity). The guest uses an ext4 data disk backed by a temporary image in the host cache directory. This path requires `mkfs.ext4` and guest kernel support for virtio block and ext4. Both wait for a synchronous `remote_apply` standby before confirming a paid booking. The drill stops the old primary immediately, checks that it has stopped, and verifies the standby reached the recorded WAL position before promotion. It restarts the API against the new primary. Replaying the original request returns the same confirmed booking, a rival receives an inventory conflict, and a new request on another train can commit. The audit checks the seat claims, payment and outbox. Operators can then chart the recovered Tatkal pool, close it to fresh Tatkal claims, and retain the original booking.

`--pitr` takes and verifies a physical base backup before creating the booking, archives WAL through a named restore point, deletes the seat claims in the source, then archives that deletion too. It stops the original cluster and brings up the backup at the named point, before the deletion. The same API audit verifies recovery of the booking and its claims.

The guest drill then stops and starts QEMU with the same disk. It checks the changed PostgreSQL start time and reads both the original confirmed booking and a hold created after promotion. It also checks the retained claims, payment and Tatkal chart release. The disk-backed run verified both bookings 4.059 seconds after the restart began. [Disk-backed recovery result](benchmarks/vm-failover-disk.json)

The [TCP standby drill](benchmarks/vm-failover.json) recovered the acknowledged booking in 0.481 seconds. The [point-in-time recovery drill](benchmarks/pitr.json) restored it in 0.547 seconds. These are fixture timings from initiating the stop to a verified new write. Both exclude detection and intervention time. The PITR archive and the guest were on the development laptop. The two runs establish recovery for the checked booking and restore point.

The worker-hardening rerun recovered the confirmed booking and verified a fresh hold through a disk-backed standby reboot. It also restored the booking from archived WAL in the local point-in-time recovery drill. The standby and all backup files were on one physical host. [Standby reboot rerun](benchmarks/hardened-standby-reboot.json) · [PITR rerun](benchmarks/hardened-pitr.json)

## Recover on separate infrastructure

For an infrastructure drill, put the writer and standby in distinct failure domains. Keep base backups and a continuous WAL archive in independently recoverable storage and verify WAL coverage and backup integrity. Maintain an incident path that can reach the cluster manager and backup storage during an application outage. Decide the acceptable write pause and recovery targets before changing commit settings. [PostgreSQL standby and failover](https://www.postgresql.org/docs/current/warm-standby-failover.html) · [PostgreSQL continuous archiving](https://www.postgresql.org/docs/current/continuous-archiving.html)

1. Record confirmed booking IDs and the writer timeline and WAL position. Stop admission if the writer's ownership is uncertain. Fence the old writer through the deployment's cluster manager or infrastructure control plane before promoting.
2. Select the standby on the correct timeline with the required WAL. Promote and move writer traffic. Reconnect workers and pools. Check that the old writer remains isolated and rebuild it from the new timeline before it serves traffic.
3. For data corruption, choose a WAL restore target before the damaging write and restore into a fresh cluster. Verify quota configuration, a sample of acknowledged bookings and payments, seat claims, and unpublished outbox records. Compare the restored state with reconciliation inputs before resuming checkout and publication.
4. Attempt booking replay, an overlapping allocation and a fresh booking. Record outage detection, fencing, promotion or restoration, rerouting, and the first successful write. Compare lost acknowledged operations against the recovery target. Repeat with the primary unreachable, the standby unavailable, and the original site inaccessible.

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
