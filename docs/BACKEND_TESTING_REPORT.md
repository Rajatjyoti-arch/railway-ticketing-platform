# Backend verification report

See [13 December verification](RELEASE_VERIFICATION.md) for the latest mixed workload, query changes, browser checks and deployment evidence.

**8 December 2026 · local working tree based on `76285fe`**

Three lower-cost hosted agents implemented transport, storage and capacity fixtures, and reservation and migration tests. The integrated pass reviewed their changes, strengthened the storage failure fixtures, added an authenticated response-cache control, and ran the relevant suites against disposable services.

## Correctness and recovery

| Check | Observed result |
|---|---|
| Interrupted hold upload | The client closed before sending the full body. The API left no booking for that key. Two complete requests with the same key returned one hold and no payment. |
| Lost checkout response | One connection closed and a second timed out after upstream success. A restart and repeated checkout preserved one attempt, one mock charge and six seat-segment claims. Cancellation refunded that charge and released all six claims. |
| PostgreSQL stops | API liveness stayed 200. Readiness and booking returned 503 while the database was unavailable. After restart, replay returned the original hold and a second passenger received a different seat. |
| Database delay before and after commit | A four-second database statement delay caused the passenger deadline to expire and left no hold. A separate loopback proxy delayed PostgreSQL’s commit acknowledgement by four seconds. That passenger timed out even though the hold was already durable. The same key recovered the correct outcome in each case. Health checks and an unrelated hold succeeded during both delays. |
| Full tablespace | A private 16 MiB tmpfs ran out of space while the outbox trigger was making the final write for a group hold. PostgreSQL reported ENOSPC and the API returned 503. The failed request left no booking, assignments, claims or event. After freeing space, retrying and crashing PostgreSQL, two acknowledged holds survived with the expected claims. The portable SQLSTATE simulation also passed. |
| Full WAL archive | A paid booking confirmed while a private 96 MiB archive volume was full. PostgreSQL reported the failed WAL segment. After freeing space, the segment archived successfully and the restore recovered the paid booking to the point before deliberate fixture data loss. |
| Primary loss and point-in-time restore | Fresh runs recovered a confirmed Tatkal booking, payment, both claims and both outbox rows. Each accepted a fresh hold. The disk-backed Linux guest also rebooted after promotion and preserved the new hold. Both processes or guests used one physical host. |
| Kafka and Redis | The live event test passed for duplicate publication, broker offsets, malformed-event quarantine, class and quota compatibility, and cache-loss recovery. The Redis stale-fill regression passed separately. |
| Observability | Prometheus rule fixtures passed. In a live drill, two outbox events remained pending while the relay was paused. The alert fired after 118.29 seconds and cleared 15.09 seconds after starting the relay. The paid booking was still confirmed. |
| Generated reservation histories | Four fixed seeds, two synthetic passengers, singles and groups, and 192 generated commands plus seed fixtures. The independent model checked booking receipts, exact seat-segment claim tuples and the payment attempt state after each command. |
| Migration and permissions | A populated 0014 → 0015 upgrade retained the hold, its two claims, a pending payment and an unpublished event, and filled the waitlist deadline. The current service could replay the old payment attempt. Anonymous and expired sessions received 401. Another passenger received 404 on the five booking and waitlist routes. Owners had working positive controls. Two admitted passengers each received only their own grant over SSE. |

**Production code change.** The authentication middleware sends `Cache-Control: no-store` for protected responses. The ownership regression checks it on successful reads and mutations and on denied requests. The existing queue stream cache behavior now uses the same middleware. The CI workflow now runs the populated migration test and the expanded checkout smoke.

**Test results.** Formatting, Clippy, workspace tests, all 37 PostgreSQL reservation tests, the populated migration, PostgreSQL connectivity, event delivery, Redis stale-fill and Prometheus rule tests passed locally. PostgreSQL 18.7, Redis 7.4.12, Redpanda 26.3.1 and Prometheus 3.16 were used for these local runs. CI provisions its own supported service versions. [CI configuration](../.github/workflows/ci.yml)

The dependency audit scanned 292 locked crates using the cached RustSec snapshot from 4 December. The `pin-project-lite` update cleared the yanked warning. The two remaining lockfile advisories concern `rsa` and `libsqlite3-sys`, which had no active dependency path with the selected features across target platforms. The reachable `chrono` crate retains a maintenance advisory. [Advisory details](OPERATIONS.md#dependency-review-on-4-december-2026)

## Local capacity

The mixed fixture used two API replicas, four trains, a 32-grant-per-second global budget and eight grants per train per second. The table counts all started journeys, including bookings later cancelled. The p99 measures time from passenger arrival until observed confirmation. k6 can begin one iteration at the boundary of its scheduled window.

| Workload | Started | Confirmed | Sold out | Generator drops | Confirmation p99 | Peak queued |
|---|---:|---:|---:|---:|---:|---:|
| 8/s for 12 s | 97 | 97 | 0 | 0 | 2.14 s | 5 |
| 24/s for 12 s | 289 | 289 | 0 | 0 | 2.21 s | 14 |
| 40/s for 12 s | 480 | 480 | 0 | 0 | 4.69 s | 109 |
| 16/s for 16 s, slow mock payment and one replica killed | 256 | 256 | 0 | 0 | 2.54 s | 11 |
| 10/s for 120 s, then a 10 s cooldown | 1,200 | 1,200 | 0 | 0 | 2.19 s | 10 |
| Single train with 24 seats | 233 | 24 | 209 | 0 | 1.85 s | — |

The audit found zero conflicting or incomplete confirmations and zero invalid booking/payment pairs in all six runs. At 40 arrivals per second the configured admission budget queued work, then the fixture drained. The soak ended with 1,080 paid tickets and 120 refunds. The sampled peak was 106 descriptors on one replica. The two surviving API processes each held 26 descriptors and about 14 MiB resident memory after cooldown. They started near 10 MiB with 15 descriptors each. Two minutes of traffic and a short cooldown provide a resource sample. A longer run with repeated warm-up and cooldown cycles is needed to distinguish pool or allocator retention from long-term growth. [Machine-readable results](benchmarks/testing-local-2026-12-08.json)

## Follow-up verification

The local suite now passes **39 PostgreSQL reservation tests**. Eight generated group sequences preserve FIFO priority across Tatkal chart release. They compare each offer and every live segment claim against an independent model. The additional contention regression forces four consecutive claim collisions, checks the original admission grant remains available, then replays the same key and verifies a single successful hold.

A 128 MiB private volume backed the primary’s WAL. PostgreSQL logged real ENOSPC while the API handled a booking, and that request received 503. After space was freed and the writer restarted, the failed key had zero previous rows. The prior acknowledged hold survived, the same-key retry produced one durable hold, and a new booking succeeded. The final audit found three distinct bookings, three allocations, three claims and three events.

The five-minute pre-fix disk run at 44 arrivals/s observed 13,199 of 13,200 confirmations. One request received `inventory_unavailable` with spare stock. The old 90 arrivals/s run produced the same symptom. Exhausted claim retries now return `inventory_busy` so the client can replay the same key and grant. The runner retries that specific response and retains strict checks for eligible conversion and dropped iterations.

After the fix, a four-minute disk-backed run at 28 arrivals/s confirmed all 6,721 started journeys with 2.23 s confirmation p99. After cooldown, API replicas held 27 descriptors each and roughly 19 MiB resident memory. At 120 arrivals/s for one minute, the disk-backed run confirmed all 7,200 journeys, with 2.33 s p99 and 54 retryable inventory responses. A new single-peer 90 arrivals/s run confirmed all 5,401 started journeys. The 180 arrivals/s overload exceeded this single-host setup’s measured envelope. The instrumented repeat recorded 558 missed starts from the load generator, 75 client errors and zero conflicting or incomplete confirmations. The audit found 5 unpaid holds, which remain subject to normal expiry. These benchmarks share one machine between PostgreSQL, the API and the load generator, so they bracket this fixture’s capacity and include contention in the load generator itself. [Sustained-load and WAL evidence](benchmarks/testing-sustained-2026-12-08.json)

GitHub CI passed on the contention fix, including Kafka and Redis recovery. The Kubernetes smoke workflow passed on the preceding code revision, including API replica replacement and service routing in kind. [GitHub CI](https://github.com/Rajatjyoti-arch/railway-ticketing-platform/actions/runs/48032363897) · [Kubernetes smoke](https://github.com/Rajatjyoti-arch/railway-ticketing-platform/actions/runs/48031929392)

## Release checks still open

| Open check | Evidence needed |
|---|---|
| Hosted identity and payments | Run key rotation, audience restrictions, account linking, real sandbox settlement, webhook verification and late refund reconciliation. The application currently uses local bearer sessions and a mock payment ledger. |
| Independent-host failure and hosted edge | Rehearse actual host loss, fencing, off-host WAL recovery and routing to the new writer. Run DNS, certificate renewal, mobile reconnect, CORS and browser credential checks against the intended edge. |
| Kubernetes, artifact and deployment controls | Verify the target environment’s network policy, service identities, secret rotation and image provenance. The GitHub kind smoke exercises the manifests with disposable services. |
| Limits and broader testing | Measure longer resource trends and run multi-replica cache and broker failure drills. Repeat the overload tests using a load generator on separate hardware to isolate the service ceiling. |
| Production operations | Verify alert paging and responder access, agree performance and recovery objectives, and measure those objectives under staging conditions. |

For setup and commands, see the [testing guide](BACKEND_TESTING.md). The workspace changes were verified locally.
