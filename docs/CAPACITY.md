# Flash-sale capacity baseline

See [13 December verification](RELEASE_VERIFICATION.md) for the latest mixed workload, query changes, browser checks and deployment evidence.

## Observed workload

On 29 November 2026, one release-mode API, PostgreSQL 18.7 and k6 2.4.0 ran on the same i7-1360P laptop with 16 logical CPUs and 15.3 GiB RAM. The API talked to PostgreSQL over a Unix socket. k6 opened real HTTP connections over loopback. The run used local bearer sessions and the mock payment provider. Kafka publication and availability reads were outside this workload. Test build corresponds to commit `832edf0`.

Each k6 iteration represented one distinct account seeking one seat over three route segments. Arrivals stepped from 3 journeys/s for 5 seconds to 18/s for 12 seconds, then drained. Every admitted customer attempted a hold. Successful holders repeated the request with its idempotency key and initiated checkout. The audit waited for payments to settle. All arrivals came from one IP. There were zero dropped generator iterations in all three runs. Each train was configured for eight grants per database-clock second and the global budget was 32.

| Inventory | Accounts registered | Confirmed tickets | Confirmed/min¹ | Hold HTTP p99² | Queue wait p99 | HTTP 429 responses |
|---|---:|---:|---:|---:|---:|---:|
| One train, 256 seats | 233 | 233 | 414 | 21.39 ms | 16.07 s | 150 |
| Four trains, 256 seats each | 233 | 233 | 754 | 18.25 ms | 1.88 s | 0 |
| One train, 24 seats | 233 | 24 | 43 | 19.93 ms | 16.91 s | 178 |

¹ Normalized by total elapsed time from k6 launch through payment drain. Each test ran for less than one minute. ² Includes initial hold attempts including conflicts in the sold-out case. Quantiles cover warm-up, spike and drain. Each case has one sample run. CPU saturation and independent-generator limits were not measured.

The largest observed delay was admission to the hot train. At eight one-passenger grants per second, the sustained policy ceiling for that train is 480 new tickets/min if every grant converts. Increasing replica count with the same shared budget cannot raise that ceiling. The four-train test admitted accounts sooner. Once inventory sold out, accounts continued waiting for grants; a sale-closure signal could spare users this wait.

There were zero conflicting historical seat/segment assignments, incomplete confirmations or duplicate bookings in these three workloads. The history audit expands each assigned seat across its journey and counts distinct booking IDs for each segment. These cases had no cancellations, so any repeated assignment would have been invalid. Separate integration tests cover legitimate reuse after cancellation or expiry. The hot case's logical dump restored and passed the same audit in 0.144 s for 233 bookings. Data and full quantiles are in [hot](benchmarks/hot.json), [distributed](benchmarks/distributed.json) and [sold-out](benchmarks/sold-out.json).


The booking rerun at `1b9c5c8` confirmed 232, 233, 24 tickets in the hot, distributed and sold-out workloads respectively. All three passed the seat-history audit with zero incomplete confirmations or conflicting assignments. See the [booking rerun](benchmarks/booking-after-stream-scaling.json).

## Queue depth and live streams

- **Stored queue depth.** Two release-mode API replicas shared PostgreSQL with 1,000,000 synthetic waiting entries spread across four train runs. The table and indexes occupied 198 MiB. Eight audited one-second windows issued 256 grants, with 32 globally and at most eight per run in each window. No run skipped an earlier ticket. A 100-request reconnect sample with eight client threads measured 18.78 ms p99. The fixture preloaded rows directly to isolate scheduler performance at depth.
- **Original live-stream test.** A release-mode API held 128 loopback SSE connections and rejected the 129th with HTTP 429. It delivered 128 unique grants in 2.859 s. API resident memory rose from 10,188 KiB to 12,904 KiB. See the [original stream result](benchmarks/streams.json).
- **Sustained SSE tests.** The release build at `1b9c5c8` used a 120-second stream lifetime and held each connection cohort idle for 35 seconds before reconnecting one eighth of the clients. Reconnected clients kept their original tickets. Both runs returned HTTP 429 to an overflow connection and then delivered one unique grant per account after the dispatcher resumed. The fixture used a budget of 1,000 grants/s.

| Live streams | Reconnected | Time to connect | Time to deliver all grants | Connected API RSS | Active stream shutdown |
|---:|---:|---:|---:|---:|---:|
| 8,192 | 1,024 | 3.231 s | 7.598 s | 166 MiB | 65 ms |
| 16,000 | 2,000 | 4.739 s | 15.210 s | 315 MiB | 66 ms |

Raw data is available for the [8,192-stream run](benchmarks/streams-8192.json) and the [16,000-stream run](benchmarks/streams-16000.json).

The tests used Linux loopback. The sustained generator bound to 200 loopback source addresses and allowed eight concurrent handshakes to exercise the configured stream cap with per-peer enforcement enabled. RSS includes caches and excludes the client, kernel socket buffers and PostgreSQL. The reservation regression suite verifies reconciliation after missed notifications and booking reads with the queue pool closed. See the [queue-depth result](benchmarks/backlog.json).

## Local TLS edge and replica loss

At `d5bb8c9`, NGINX terminated TLS and split HTTP/1.1 streams evenly across two local API processes sharing PostgreSQL. Each cohort stayed open for 15 seconds with a 12-second proxy read timeout, using the API's eight-second heartbeats. The harness then killed one API and started reconnecting its clients while 16 simulated passengers booked an ungated train through the proxy. Reconnected clients kept their original tickets and all waiting clients received distinct grants.

| Live TLS streams | Clients reconnected | Reconnect time | HTTP 429 retries | Confirmed bookings during outage |
|---:|---:|---:|---:|---:|
| 1,024 (socket peer) | 512 | 4.577 s | 102 | 16 |
| 1,024 (trusted proxy) | 512 | 1.520 s | 0 | 16 |
| 2,048 (trusted proxy) | 1,024 | 2.668 s | 0 | 16 |

The limiter uses the socket address by default. That puts all NGINX traffic in one bucket per API replica. For the trusted-proxy runs, NGINX overwrote the client address header and the API read it only from the configured socket peer. The generator used 200 Linux loopback source addresses. These tests used a single host and measured replica loss at the application tier. See the [TLS failover results](benchmarks/tls-replica-failover.json) and [reproduction instructions](OPERATIONS.md#tls-edge-failover-drill).

## Linux guest capacity

Two k6 guests sent TCP traffic to two release-mode API guests. Both API replicas handled every train's traffic and used one PostgreSQL 18.7 primary on the host. Each guest had two vCPUs and 384 MiB of RAM. Each k6 guest brought its own synthetic accounts and attempted 3 warm-up bookings/s followed by 18/s at the spike. Each run had four trains with 256 seats each, eight grants/s per train and 32 grants/s globally. The p99 figures come from each loader's own sample.

| Pool | Confirmed | Confirmed/min¹ | Hold p99 by loader | Queue wait p99 by loader | Conflicting seat/segment assignments |
|---|---:|---:|---:|---:|---:|
| Sleeper General | 466 | 1,111 | 67.9 / 101.6 ms | 2.79 / 2.81 s | 0 |
| 3A Tatkal | 464 | 1,074 | 86.6 / 67.3 ms | 3.00 / 2.92 s | 0 |

¹ Normalized by guest launch through payment drain, including guest startup. Each sample took about 25 seconds. Each run had zero dropped k6 iterations and incomplete confirmations. Both API replicas served successful holds and replays. A logical dump of each fixture passed the same audit after restore. Results contain per-loader metrics and per-replica hold responses. [General run](benchmarks/vm-checkout.json) · [Tatkal run](benchmarks/vm-tatkal.json)

The guests provided separate kernels and network stacks on one i7-1360P laptop. Workloads used synthetic sessions and mock payments. Kafka, Redis availability, TLS, inter-machine bandwidth, longer-duration saturation and physical-host failure were outside this checkout spike. For hardware capacity, repeat with at least two physical load generators on separate LAN hosts, a separate edge, and PostgreSQL on its intended network. Measure generator saturation, API and database CPU, pool and lock wait, WAL and storage latency, dropped arrivals, p99 by route, and confirmed throughput. Hold each offered rate long enough to see whether the queue continues growing. Repeat the steady-rate test after removing an API replica.

To reproduce the guest topology, use an x86-64 Linux host with QEMU, KVM, `cpio`, `modinfo`, the matching kernel image and e1000 module, and a static BusyBox with networking and mount applets. Arch Linux's e1000 module also requires `zstd` for unpacking. Provide matching local PostgreSQL tools, k6, and an isolated PostgreSQL TCP instance bound to loopback. The VM standby drill also needs an installed PostgreSQL server and `pg_config`. Set `RAIL_VM_KERNEL` if the running kernel's image lives outside `/usr/lib/modules/$(uname -r)/vmlinuz`.

```sh
export RAIL_VM_BUSYBOX=/path/to/static/busybox
export DATABASE_URL=postgres://railway:local-development-only@127.0.0.1:55432/railway
cargo build --release --locked -p railway-api
python3 bench/run.py --vm --runs 4 --restore --output /tmp/general-vm.json
python3 bench/run.py --vm --runs 4 --tatkal --restore --output /tmp/tatkal-vm.json
```

## Confirmation timing after worker hardening

One local release API, PostgreSQL and k6 processed a 232-passenger Tatkal spike for one train with 256 seats. All 232 passengers observed confirmation and the restored fixture passed the database audit. There were no dropped arrivals, incomplete confirmations or conflicting assignments. The run confirmed about 415 tickets/min over 33.54 seconds through drain. Arrival-to-confirmation p99 was 16.01 seconds. Queue wait p99 was 15.65 seconds and hold HTTP p99 was 29.84 ms. The new metric measures from the first queue request until the client reads `CONFIRMED`. Its polling interval is 250 to 400 ms between responses. These numbers cover a short single-host run with mock payments. [Tatkal result](benchmarks/hardened-tatkal.json)

The sold-out fixture confirmed all 24 available seats. The other 208 arrivals received the expected inventory-unavailable response, with zero unexpected outcomes and zero conflicting assignments. [Sold-out result](benchmarks/hardened-sold-out.json)

A separate PostgreSQL plan check with 20,000 live holds and zero due found an index range condition on `expires_at`. The expiry selection returned in 0.046 ms with two shared buffer hits. The previous computed cutoff filtered all 20,000 rows in 79.8 ms on the same-sized local fixture. This comparison isolates due-work selection from the cost of releasing claims and writing outbox events.

## Sustained local mixed workload

Run 16 offered booking journeys per second for 90 seconds across four train runs and two loopback API processes. Every journey reads search and availability, joins and polls the waiting room, replays the hold request, and attempts checkout. One in ten confirmed passengers cancels. PostgreSQL audit checks matching paid or refunded states, claims, outbox rows and conflicting confirmed assignments. The mixed workload reads availability from PostgreSQL and uses queue status polling. The separate SSE test covers stream reconnects.

```sh
cargo build --release --locked -p railway-api
python3 bench/run.py --mixed --runs 4 --seats 400 --output /tmp/rail-mixed.json
python3 bench/run.py --mixed --degraded --runs 4 --seats 400 --output /tmp/rail-degraded.json
```

The degraded fixture injects 250 ms of database latency into each mock capture and kills one API process after 45 seconds. The load generator retries a transport failure once through the other endpoint and retries HTTP 429 up to twice with jitter. This tests replica loss and a shared database under slower capture. It uses direct client fallback and does not measure edge rerouting or a separate payment network.

| Run | Confirmations | Refunds | Confirmation p99 | Queue wait p99 | Peak waiting | Peak payment work |
|---|---:|---:|---:|---:|---:|---:|
| Two healthy replicas | 1,441 | 145 | 2.22 s | 1.86 s | 16 | 6 |
| Slow captures and replica loss | 1,441 | 145 | 2.57 s | 1.86 s | 16 | 13 |

Both passing runs completed 2,882 search and availability reads. Neither had dropped arrivals, incomplete confirmations, conflicting confirmed assignments or mismatched payment states. The degraded run took 367 direct client fallbacks. Payment work rose under the combined fault while the peak waiting queue stayed at 16. Queueing still accounted for most of p99. Counters drained after the offered load stopped. This tested one offered rate on one physical host. A longer rate sweep is required to identify the saturation point.

Two preliminary degraded runs missed client confirmation for six and five checkouts respectively. The second run traced all five to confirmation timeouts around the replica kill. Its original observation window of roughly 13 seconds could end before a stranded 15-second payment lease expired. The final degraded run used a 25-second window and observed every confirmation. It had a maximum of 2.82 seconds, so this sample did not measure a full lease-expiry delay. Keep the earlier timeout finding in the capacity assessment. [Healthy run](benchmarks/sustained-local.json) · [Degraded run](benchmarks/sustained-local-degraded.json)

## Capacity model

Treat waiting sessions, queue updates, grants, successful bookings and passenger tickets as separate rates. At one million HTTP pollers and a two-second interval, demand would reach 500,000 status reads/s before authentication. SSE uses targeted notifications on one PostgreSQL LISTEN connection per API process. At the tested 16,000 streams per instance, one million simultaneous streams would require at least 63 equally loaded instances before accounting for failure headroom or traffic skew. The local test used HTTP/1.1 over loopback. At 16,000 connections, API RSS alone reached 315 MiB, above the Kubernetes base’s 256 MiB memory limit. TLS, intermediary timeouts, kernel socket memory, shared database capacity and reconnect bursts across hosts need their own measurements. A separate edge tier could shard updates by sale and check a particular grant when its ticket reaches the admitted range. Grant redemption would still commit with the durable hold. The stored-depth test exercised neither live client fan-out at that population nor a simultaneous million-account join burst.

For an admission budget A grants/s, successful conversion fraction C, and P passengers per booking, sustained ticket throughput is roughly 60 × A × C × P until a slower dependency dominates. For an SSE edge, measure connections per pod and memory/connection, then size for loss of one failure domain. Size DB connections across all replicas and rolling surges. Run a multi-generator sustained test with realistic payment latency before assigning an external SLO or purchasing infrastructure.

## Reproduce

Use a disposable PostgreSQL database, PostgreSQL client utilities, k6 and the release binary. The runner creates its own random schema and synthetic sessions. It removes only that fixture during cleanup.

```sh
cargo build --release --locked
python3 bench/streams.py --connections 8192 --idle-seconds 35
python3 bench/streams.py --connections 16000 --idle-seconds 35
python3 bench/backlog.py
python3 bench/run.py --runs 1 --restore --output /tmp/hot.json
python3 bench/run.py --runs 4 --output /tmp/distributed.json
python3 bench/run.py --runs 1 --seats 24 --output /tmp/sold-out.json
```
