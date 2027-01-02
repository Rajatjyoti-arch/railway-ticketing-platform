# Deployment and recovery

## Upgrade across migrations 0014 and 0015

Schedule a maintenance window for this upgrade. Drain and stop old API and relay processes before applying the new schema. Old dispatchers ignore class-specific queue rules and old payment workers ignore payment leases. Start a single new process to apply the migrations, then bring up the other replicas and verify queue status, hold expiry and payment reconciliation before opening admission. On a large database, rehearse the deadline backfill and index creation on a restored copy to measure the write pause.

## Schema releases

`railway-api migrate` applies pending migrations on its own connection. It has no statement timeout, so long index builds can finish, and it gives up after waiting 30 seconds for a lock. Repeating it is safe. With `AUTO_MIGRATE=false`, the API, relay and operator commands refuse to start when the database lacks one of their migrations or a checksum differs. The Kubernetes manifests set this and run `migrate` in an API init container.

A binary accepts a database that is **newer** than itself, so the previous image can restart after a rollback. This is only safe when each migration keeps the previous release working. Add columns and indexes first, and remove or rename things one release later. The release before migration 0020 charges a flat ₹100 per passenger, so stop new sales before rolling back past it. Migrations 0014 and 0015 do not meet this rule and still need the maintenance window above.

## Writer readiness and deployment

`GET /health/live` checks the process. `GET /health/ready` returns 503 if pool acquisition and the database query exceed 500 ms, PostgreSQL is in recovery or the transaction is read-only. A saturation failure can remove capacity during a spike. Check pool pressure, active requests and rejection rate before scaling further. A writable connection alone cannot prove a previous writer has been fenced. Use the [writer recovery procedure](RECOVERY.md).

Migrations 0016–0018 add the payment retry counter, owner history indexes and a partial index for review work. Measure index build time and write blocking on a staging copy before rollout. Keep only one migrator active during upgrades. For optional autoscaling, GitOps and rollback, see [deployment profiles](DEPLOYMENT.md).

## Kubernetes

The base in `ops/k8s` runs two API replicas, one outbox relay and one availability projector behind a ClusterIP service. The application accepts SIGTERM and gives HTTP connections time to drain. SSE streams rotate after 30 seconds by default and drain on SIGTERM. Workers recover unfinished work from PostgreSQL leases and committed Kafka offsets.

Build the image with `docker build -t railway-api:local .`. For a local kind cluster, load it with `kind load docker-image railway-api:local --name CLUSTER`. For a shared cluster, use a Kustomize overlay to select an image in an accessible registry pinned by digest. Provision the namespace-scoped `railway-connections` Secret from a secret manager before applying the base. It supplies `DATABASE_URL`, `REDIS_URL` and `KAFKA_BROKERS`. Create the booking topic with enough partitions for the consumer replicas. Keep the service and metrics private until an authenticated edge, TLS and a trusted proxy policy are configured.

```sh
kubectl apply -k ops/k8s
kubectl rollout status deployment/railway-api
kubectl port-forward service/railway-api 8080:8080
```

A steady-state deployment with two API replicas and one relay has a maximum of `2 × DATABASE_POOL_SIZE + 22` application PostgreSQL connections, which is 46 at the default of 12. Each API uses up to `DATABASE_POOL_SIZE` (12 by default) for bookings and background work and five for waiting-room reads, joins and its listener. The relay keeps a fixed 12, whatever `DATABASE_POOL_SIZE` the API processes use. Raise the database’s `max_connections`, or the reserve, before raising the pool. The projector uses Kafka and Redis. Budget for rolling surge pods, probes that share the pools, migrations, incident access and other clients when sizing PostgreSQL. All DB-using processes currently run migrations on startup. Schema changes must remain compatible with overlapping versions.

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

Every API samples PostgreSQL backlog ages every 15 seconds. One failed sample leaves the prior values and timestamp intact. The dashboard and rules exclude samples older than 60 seconds. Age is measured since the overdue hold deadline, the due payment's scheduled retry, or the unpublished outbox record's creation. Payment retry age measures scheduling delay. Investigate repeated provider failures and `REVIEW_REQUIRED` transitions in reconciliation logs. The local rules flag old work above 30 seconds, stale samples, unavailable scrape targets and sustained excess 5xx. Inspect their state on the local Prometheus Alerts page.

The local API availability indicator is non-5xx responses divided by eligible responses on `/v1/*`. Its denominator includes 2xx, 3xx and 5xx. Track 429 and customer confirmation separately. The provisional target is 99.5%, with a budget of 0.5% of eligible requests. The warning uses a five-minute window and a floor of one eligible request per second. A live launch needs a review of the target, measurement window, error budget policy and paging destination.

Run the alert examples with `promtool test rules ops/observability/railway-rules.test.yaml`. They verify backlog age and stale sample handling across two targets, sustained 5xx, rejection bursts and recovery, low-volume and missing-series behavior, unresolved payment reviews and repeated provider circuit failures.

### Investigate rejected requests

Grafana plots the five-minute 5xx ratio alongside `railway:api_rejection_ratio:rate5m`. The latter divides HTTP 429 responses by **all responses on matched `/v1/*` routes** across API replicas, including other 4xx responses. Health probes, static assets and metrics traffic are excluded. Each retry counts as a request. Compare this indicator with journey completions and queue wait to assess passenger impact. The recording rules aggregate request rates and retain no passenger, booking or train identifiers.

With traffic but no 429 series the rejection ratio is zero. With no traffic it has no sample. If every response is 429, the chart shows 100% rejected and zero observed 5xx. There were no eligible requests for the availability objective in that window.

`RailwayApiRejections` warns when the five-minute rejection ratio stays above 5% for two minutes with more than one business request per second. This is a provisional local threshold.

1. Use Grafana's **Load shedding** panel to identify the affected routes. Check queue capacity and stream slots for waiting-room requests. Check peer limits and concurrency logs for admission and checkout pressure.
2. Compare 5xx, response latency, database saturation and worker backlog. If dependencies are saturated, reduce admissions and preserve headroom for checkout and reconciliation. If one replica or route is limiting healthy demand, check traffic distribution and validate capacity before adjusting its limit.
3. Verify the alert clears under continuing traffic and that queue waits and confirmed journeys recover. A quiet period alone cannot demonstrate recovery.

### Investigate a payment outage

The Grafana dashboard tracks circuit transitions per API replica and a shared database count of outstanding reviews. The [retry policy](INTEGRATIONS.md#outage-and-recovery-policy) explains the cooldown and reconciliation deadline. The rules are local indicators. They require a configured notification channel to reach a responder.

- `RailwayProviderUnavailable` fires when a replica repeatedly opens its payment circuit with no successful recovery. The rule checks a one-minute increase of at least two openings and no closures for a full minute. Compare the affected replica with its peers. Inspect provider connectivity, latency, ledger errors and database availability. If failures persist, pause new admissions and keep reconciliation workers running. An alert clearing during quiet traffic does not prove recovery. Verify a successful probe, resumed confirmations and a draining backlog.
- `RailwayPaymentReviewRequired` fires after one minute of outstanding reviews, even when every retry is scheduled in the future. Each replica samples the same rows. The rule uses the maximum fresh count to avoid double counting. Check the following query with an authorized read-only database connection.

```sql
SELECT attempt_id, created_at, charge_started_at, retry_after
FROM payments
WHERE state = 'REVIEW_REQUIRED'
ORDER BY created_at
LIMIT 50;
```

Match each attempt to the provider ledger using its original key. An empty lookup is inconclusive. Preserve the dispatch marker and allow the worker to reconcile terminal evidence. A late capture requires a refund. Verify the refund completes before closing the incident. Keep attempt identifiers in restricted incident notes and out of metric labels.

### Rehearse backlog detection and binary rollback locally

Use disposable PostgreSQL and Kafka, a release API binary, and the pinned Prometheus version from Compose on PATH. Create a disposable topic, then run:

```sh
export DRILL_KAFKA_TOPIC=railway.drill.alert
python3 scripts/backlog-alert-drill.py
```

The drill creates its own PostgreSQL schema, confirms a paid booking with publication paused, waits for the actual rule to fire, and starts the relay. It verifies that both events publish, the alert clears, and the original payment and seat remain intact. For a broker outage rehearsal, leave the disposable broker stopped and set `DRILL_KAFKA_START_SCRIPT` to an executable that starts that broker in the foreground. The drill starts the relay before checkout and launches the broker after the alert fires. The topic must exist on the broker when it starts or be eligible for automatic creation.

The checkout restart smoke test also accepts `RAILWAY_BIN` and `RAILWAY_ROLLBACK_BIN`. Use binaries with compatible migration histories on an isolated database. It creates the checkout on the first binary, then restarts on the second and verifies replay of the same attempt, confirmation, cancellation and refund. This checks application rollback on one schema version. Rehearse incompatible schema changes separately.

The single-host broker-outage run saw the outbox alert fire after 113.21 seconds. The existing relay drained its two events after broker startup and the alert cleared within 30.21 seconds. The original booking remained confirmed. A separate process-stop test warmed availability, stopped Redis, confirmed a booking, read the updated count through PostgreSQL and verified the count after an empty Redis restart. The rollback smoke test moved an in-flight checkout from `bb47217` to the schema-compatible `16d6f55`, preserving the attempt identity through payment and refund. [Broker and alert evidence](benchmarks/local-broker-outage-alert.json) · [Redis outage evidence](benchmarks/local-redis-process-outage.json)

## Passenger disconnects and database outages

Run `python3 scripts/checkout-smoke.py` against a disposable database. Its loopback proxy receives the completed checkout response and closes the client connection before forwarding any bytes. On the next retry it keeps the socket open and withholds the response until the client times out. The client retries, the drill kills and restarts the API, and PostgreSQL must show the original attempt, one mock charge for 20,000 minor units and six segment claims for the two passengers. After cancellation the same charge must be refunded and the claims released.

To exercise losing the writer while the API stays up, put PostgreSQL server and client binaries on PATH and run the following as a non-root user:

```sh
cargo build -p railway-api --locked
RAILWAY_BIN=target/debug/railway-api python3 scripts/db-reconnect-drill.py
```

The drill creates a private PostgreSQL instance on a Unix socket. It stops the instance immediately after a hold. The API must stay live, fail readiness and return HTTP 503 on the retry. After crash recovery, the same API process must return the original hold for the original key and allocate a different seat to a second passenger. This experiment covers an unavailable database and a lost checkout response in separate runs. Silent network packet loss, DNS failure and physical host loss require separate evidence.

The PostgreSQL reservation suite also terminates a dedicated queue listener connection while a passenger’s event stream stays open. It admits the passenger while reconnection is paused, then verifies the stream advances from waiting to admitted using the durable ticket state. The suite checks both queue status and streaming access with an anonymous client and a second passenger who has no entry.

The [backend testing guide](BACKEND_TESTING.md#running-the-existing-checks) includes commands for storage exhaustion, archive interruption, database delay and the wider recovery suite. The [verification report](BACKEND_TESTING_REPORT.md) records the observed outcomes.

### Dependency review on 4 December 2026

Cargo Audit 0.23.0 checked 292 locked packages against RustSec revision `8dd68b7c`. The lockfile update from `pin-project-lite` 0.2.18 to 0.2.19 cleared the yanked-package warning. Two advisories remain in the lockfile. Cargo reports no dependency path to either `rsa` or `libsqlite3-sys` for this workspace’s selected features, including across target platforms. Recheck feature changes before enabling another database driver. [RSA advisory](https://rustsec.org/advisories/RUSTSEC-2023-0071.html) · [SQLite binding advisory](https://rustsec.org/advisories/RUSTSEC-2026-0459.html)

The active application and SQLx both use `chrono` 0.4.45. RustSec flags the crate as unmaintained. Replacing it needs coordinated database timestamp, cutoff, serialization and timezone regression tests. [Chrono maintenance advisory](https://rustsec.org/advisories/RUSTSEC-2026-0543.html)

## Quarantine a malformed booking event

Create a distinct Kafka topic, provision publish and inspect permissions, and set `KAFKA_DEAD_LETTER_TOPIC` on the availability projector. For a local single broker use a single replica. Select retention and ACLs for the stored payloads when provisioning production. Give the operator read access and keep the payload out of logs. Use a delete-retention topic so both records and source positions remain inspectable.

```sh
podman-compose exec redpanda rpk topic create railway.booking.dead.v1 --partitions 1 --replicas 1 --brokers redpanda:9092
export KAFKA_DEAD_LETTER_TOPIC=railway.booking.dead.v1
cargo run -p railway-api -- project-availability
```

The projector commits the source offset after Kafka acknowledges the dead-letter write. A crash between those steps can duplicate a dead-letter record. Group by its source topic, partition and offset when inspecting. Unknown schema versions and temporary Kafka or Redis failures leave offsets available for retry. A malformed record also leaves the offset uncommitted when dead-letter delivery is disabled or unavailable.

1. Locate the run and producer from the source coordinates. Inspect the `railway-reason` header and check the corresponding outbox record.
2. Fix the producer or restore the compatible consumer first. Replay a repaired event only when it can be verified against PostgreSQL. Use its original event ID and run key when available. Recreate Redis availability from PostgreSQL for any affected run whose event cannot be repaired.
3. Check consumer lag returns to baseline and record the affected source offsets and recovery action.

## Respond to incidents

Identify one incident lead. Record the first affected sale and the start time, and use the alerts and checks in this guide to locate the failing dependency. Keep a timestamped record of any admission pause, rollback, database fencing or promotion. Verify queue recovery, payment reconciliation and a fresh booking before closing the incident. Record customer impact, the timeline and corrective actions with owners in the postmortem. Set up the actual rotation, paging destination and escalation path when the hosted service has operators.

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

`TRUSTED_PROXY_IP` accepts one address or a network such as `10.0.0.0/16`. Set `CLIENT_ADDRESS_HEADER=cloudfront-viewer-address` behind CloudFront. The default is `x-real-ip`.

`TRUSTED_PROXY_IP` enables the per-client limiters on queue, booking, search and availability routes to read a single `X-Real-IP` value from one configured socket peer. The proxy must overwrite that header with its observed client address. Keep the API listener behind that trusted peer and use network isolation to protect the trust boundary. Direct traffic from any other peer uses its transport address. An invalid, missing or repeated address from the configured proxy receives HTTP 400.
