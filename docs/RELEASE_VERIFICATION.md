# Local release verification · 13 December 2026

> **Record of the 13 December 2026 release.** Accounts, the passenger site, card payment code, AWS files and the national timetable came later. See the [launch plan](LAUNCH_PLAN.md) for the current status.

**Decision.** Ready for a local demonstration and further staging work. The release uses a synthetic timetable, guest identities and mock payments. No hosted service or independent-host failure tolerance is claimed.

The [improvement plan](IMPROVEMENTS.md) records the hypotheses and acceptance checks. The [tested revision](https://github.com/Rajatjyoti-arch/railway-ticketing-platform/commit/3cd86e90257af263ac437e806a8c3b0bde115336) includes the final query, stricter benchmark and browser recovery tests.

## What changed under load

The mixed journey searches, checks availability, registers for admission, polls for a grant, holds a seat, replays the hold, checks out, and waits for confirmation. Every tenth successful journey in the passing run then cancels. The database audit checks registrations, claims, refunds, booking/payment combinations, event counts and confirmation conflicts. Each journey in this workload represents one passenger.

| 60-second trial at 120 arrivals/s | Started | Dropped | Completed successfully | Failed | HTTP 429 responses | Confirmation p99 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| First attempt, database audit unavailable | 5,586 | 1,614 | 4,935 | 651 | 34,473 | 11.38 s |
| Profiled baseline | 6,306 | 895 | 5,917 | 389 | 26,458 | 8.66 s |
| Deadline check moved outside the count | 6,091 | 1,110 | 5,735 | 356 | 31,758 | 11.03 s |
| Set difference | 7,201 | 0 | 7,201 | 0 | 0 | 2.398 s |
| Repeat with mandatory read checks | 7,201 | 0 | 7,201 | 0 | 0 | 2.349 s |

[All trials and query timings](benchmarks/availability-2026-12-13.json) · [Full final run](benchmarks/mixed-120-2026-12-13.json)

The single host ran PostgreSQL 17.12 on Btrfs, two release-mode API processes and k6 with 512 virtual users. Four trains each had 2,000 General seats. The admission budget was 32 per train per second. The fixture simulated 128 transport peers. The first attempt lacked an LLVM library during the final audit. The remaining runs used JIT off and pg_stat_statements. The exploratory runs shared the laptop with other work, including compilation. These are observations from a single machine, with variable scheduling and database statistics.

The generator can start one extra journey at the window boundary. Drops are missed starts. HTTP 429 counts include intermediate retries. Failed journeys include cancellations that failed after confirmation. The failure audits found 135 and 148 holds without payments, respectively. They remained subject to normal expiry. The first trial has no completed database audit. It contributes no evidence of seat safety.

### Diagnosis and fix

An analyzed fixture already treated the cutoff as a one-time filter. A live plan on a new sale estimated one eligible row, scanned the claim index 2,000 times and rejected 2,154,600 row pairs. Moving the deadline alone left that nested loop in place.

The [availability query](../crates/api/src/availability.rs) now subtracts occupied seat numbers for the interval from eligible seat numbers with SQL EXCEPT. Both inputs are constrained by train. Class, quota, boarding and shared-berth rules still apply. The write path retains its transactional segment claims. The profiled baseline averaged 196.162 ms across 2,173 availability count queries. The final run averaged 6.796 ms across 7,201 calls. Those numbers include different levels of concurrent work.

For a separate comparison, both SQL variants returned 1,600 free seats on each of five paired executions with 2,000 seats and 400 occupied across three segments. Median execution before analyzing the fixture was 3.682 ms for the original query and 2.434 ms for the new query. After ANALYZE the respective medians were 2.658 and 1.963 ms. The [overnight regression](../crates/api/tests/reservations/availability.rs) checks a departed origin, an open downstream stop, disjoint intervals, an overlapping interval, class, quota and shared-berth exclusion.

### Final accounting

- All **14,402** expected logical reads returned successfully. The runner rejects a result missing even one of the two reads per completed journey.
- All **7,201** journeys reached confirmation. The client retried 89 temporary inventory conflicts using the same command key and admission grant. No starts were missed.
- Confirmation p50 was 1.294 s, p95 was 2.119 s and p99 was 2.349 s. Queue p99 was 1.869 s and the final hold request p99 was 60.2 ms. The full run through drain took 63.66 s, or about **6,787 confirmations/minute** over that interval.
- 721 cancellations reached REFUNDED. The remaining 6,480 paid bookings held 19,440 segment claims. The audit found zero conflicting assignments, incomplete confirmations or invalid booking/payment pairs. These checks describe the tested history and final state.

### Reproduce

Use a disposable PostgreSQL database with permission to create schemas. To match the profile use PostgreSQL 17 with JIT disabled, pg_stat_statements enabled, and no concurrent benchmark. Install k6 and psql on PATH and set DATABASE_URL. The runner starts the two API processes.

```sh
cargo build -p railway-api --release --locked
python3 bench/run.py --mixed --runs 4 --seats 2000 --rate 120 --duration 60 \
  --accounts 7600 --grants-per-run 32 --peers 128 --cooldown 10 \
  --output /tmp/railway-mixed-120.json
```

## Release checks

| Boundary | Result and evidence |
| --- | --- |
| Database | All 46 PostgreSQL reservation tests passed, including owner history, session revocation, read-only readiness, cutoffs and provider outages. The populated migration test upgraded an existing 0014 database through 0018. |
| Browser | [Chromium test](../scripts/browser/smoke.cjs) dropped committed hold, checkout and cancellation responses, exercised mobile waitlist promotion and an expired session, and checked search and confirmation with axe. The one-command launcher isolated its database and removed it on shutdown. |
| API | [OpenAPI 3.1](openapi.json) covers 19 operations. The [contract check](../scripts/check-contract.py) checks routes, DTO fields and 18 examples. |
| Database recovery | [Writer reroute](RECOVERY.md) preserved the original paid booking and verified a new hold through the same API without a restart. The old writer and replacement were on one physical host. A [separate readiness test](../crates/api/tests/reservations/readiness.rs) received 503 on a read-only session and 200 after writes were restored. |
| Payments and alerts | Provider outages defer uncertain attempts with jitter. Five consecutive failures open a per-replica circuit. Nine Prometheus fixtures passed, including sustained HTTP 429 traffic, provider failure, review clearance and stale samples. |
| Private infrastructure | [Terraform](../ops/terraform/README.md) passed formatting, validation and four tests with a mocked AWS provider. The [release renderer](../ops/gitops/release.py) rejects mutable image tags. No cloud resources were created. |
| Cluster | [Kind drill](https://github.com/Rajatjyoti-arch/railway-ticketing-platform/actions/runs/49122967632) replaced a pod, verified a paid booking across rollout and rollback, required four API replicas and at least two projectors, restored Redis and checked the projected event. |
| Event pipeline | [CI](https://github.com/Rajatjyoti-arch/railway-ticketing-platform/actions/runs/49122968585) verified crash recovery, malformed events, Redis rebuild, tests and browser flow on `3cd86e9`. |

[Open release gates](PROJECT_PLAN.md#remaining-release-gates-in-order) · [Earlier storage, transport and overload drills](BACKEND_TESTING_REPORT.md)
