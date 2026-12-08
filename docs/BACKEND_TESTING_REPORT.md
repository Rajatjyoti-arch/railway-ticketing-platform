# Backend verification report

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

## Release checks still open

| Open check | Evidence needed |
|---|---|
| Hosted identity and payments | Run key rotation, audience restrictions, account linking, real sandbox settlement, webhook verification and late refund reconciliation. The application currently uses local bearer sessions and a mock payment ledger. |
| Independent-host failure and hosted edge | Rehearse actual host loss, fencing, off-host WAL recovery and routing to the new writer. Run DNS, certificate renewal, mobile reconnect, CORS and browser credential checks against the intended edge. |
| Kubernetes, artifact and deployment controls | Run the cluster workflow and then verify the target environment's network policy, service identities, secret rotation and image provenance. The laptop's rootless Podman hit a user-namespace capability error. |
| Limits and broader testing | Check a full primary WAL volume, longer resource trends, multi-replica cache and broker failure, generated waitlist and quota histories, and load beyond the admission budget with a larger load-generator account fixture. |
| Production operations | Verify alert paging and responder access, agree performance and recovery objectives, and measure those objectives under staging conditions. |

For setup and commands, see the [testing guide](BACKEND_TESTING.md). The workspace changes were verified locally.
