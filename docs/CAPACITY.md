# Flash-sale capacity baseline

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

## Queue depth and live streams

- **Stored queue depth.** Two release-mode API replicas shared PostgreSQL with 1,000,000 synthetic waiting entries spread across four train runs. The table and indexes occupied 198 MiB. Eight audited one-second windows issued 256 grants, with 32 globally and at most eight per run in each window. No run skipped an earlier ticket. A 100-request reconnect sample with eight client threads measured 18.78 ms p99. The fixture preloaded rows directly to isolate scheduler performance at depth.
- **Live notification delivery.** A single release-mode API held 128 loopback SSE connections and rejected the 129th with HTTP 429. After dispatch resumed it delivered 128 unique grants in 2.859 s. API resident memory rose from 10,188 KiB to 12,904 KiB. The change includes connection establishment and caches and is specific to this run. The regression suite separately verifies reconciliation when PostgreSQL notifications are missed before a listener starts.

Full results are in the [queue-depth result](benchmarks/backlog.json) and [stream result](benchmarks/streams.json).

## Capacity model

Treat waiting sessions, queue updates, grants, successful bookings and passenger tickets as separate rates. At one million HTTP pollers and a two-second interval, demand would reach 500,000 status reads/s before authentication. SSE uses targeted notifications on one PostgreSQL LISTEN connection per API process. The current 128-stream limit would require at least 7,813 instances for a million simultaneous streams. A separate edge tier could shard updates by sale and check a particular grant when its ticket reaches the admitted range. Grant redemption would still commit with the durable hold. The stored-depth test exercised neither live client fan-out at that population nor a simultaneous million-account join burst.

For an admission budget A grants/s, successful conversion fraction C, and P passengers per booking, sustained ticket throughput is roughly 60 × A × C × P until a slower dependency dominates. For an SSE edge, measure connections per pod and memory/connection, then size for loss of one failure domain. Size DB connections across all replicas and rolling surges. Run a multi-generator sustained test with realistic payment latency before assigning an external SLO or purchasing infrastructure.

## Reproduce

Use a disposable PostgreSQL database, PostgreSQL client utilities, k6 and the release binary. The runner creates its own random schema and synthetic sessions. It removes only that fixture during cleanup.

```sh
cargo build --release --locked
python3 bench/streams.py
python3 bench/backlog.py
python3 bench/run.py --runs 1 --restore --output /tmp/hot.json
python3 bench/run.py --runs 4 --output /tmp/distributed.json
python3 bench/run.py --runs 1 --seats 24 --output /tmp/sold-out.json
```
