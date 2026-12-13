# Release improvements · 13 December 2026

This is the implementation plan for the follow-up to `7406775`. The first release candidate connects the browser, reservations, payments and recovery. These changes address failure modes at their boundaries. The release remains local with synthetic passengers and simulated money.

**Outcome.** All six changes shipped in `3cd86e9`. The [release verification report](RELEASE_VERIFICATION.md) records the five load trials, including three failed attempts, plus the browser, database and cluster checks. The [delivery plan](PROJECT_PLAN.md#remaining-release-gates-in-order) lists the remaining gates for a public service. The original plans and the corrections made during profiling follow.

## 1. Route traffic only to a writable database

**Problem.** The readiness probe uses `SELECT 1`. A hot standby and a connection configured for read-only transactions can answer it. Routing booking traffic there would produce avoidable errors.

**Plan.** Keep liveness independent of the database. Make readiness require both a server outside recovery and a writable transaction on the actual application connection. Bound the probe, return 503 on failure and avoid dummy writes. Treat this as a routing signal. Promotion still requires fencing the old writer and checking WAL replay.

**Acceptance.** Against PostgreSQL, force a read-only session and assert live 200, ready 503. Restore normal writes and assert ready 200. Run the existing failover drill through the stable writer endpoint and check a fresh hold, the original payment and its seat claims.

## 2. Make rejected traffic visible

**Problem.** A ratio based only on 5xx responses can look healthy while customers receive 429s. An operator needs to distinguish demand exceeding a limit from dependencies failing.

**Plan.** Publish a separate five-minute rejection ratio for business requests. Keep the 5xx SLI denominator stable. Show both in Grafana. Warn after sustained elevated rejections, with a traffic floor. Document the response and avoid high-cardinality passenger identifiers.

**Acceptance.** Prometheus fixtures cover a sustained burst, a low-volume negative case, missing 429 series, and clearance after recovery. The API error ratio stays at zero for a rejection-only burst. Verify dashboard JSON and all alert fixtures.

## 3. Recover safely after interrupted interactions

**Problem.** A guest session can expire while an old command is still in browser storage. Dropping another response can leave the passenger unsure whether the charge or cancellation committed. Fast changes to search controls must never leave a stale train actionable.

**Plan.** Use the existing booking ID and owner-scoped status view to recover checkout and cancellation. Preserve hold keys until a definitive result. Give expired guests an explicit reset without silently submitting an old command under a new identity. Keep invalid station pairs out of the results. Preserve keyboard and screen reader access, including during countdowns.

**Acceptance.** Chromium drops successful hold, checkout and cancellation responses. A refresh recovers one booking and the final refund. A revoked guest cannot repeat the old order. Exercise mobile, overnight routes, both quotas, a waitlist and the same-station case. Run accessibility checks on search and checkout.

## 4. Release evidence and handoff

**Plan.** Re-run the disk-backed mixed workload with two API replicas. Record the offered rate, confirmed journeys, cancellations, rejected requests, retries and seat audit. Reconcile the roadmap, README, local demo and launch checklist. Check OpenAPI coverage, PostgreSQL tests, browser recovery, Redis and Kafka CI, then exercise scaling and rollback in kind.

**Release gate.** Fast-forward the public default branch only when the release tree passes its checks. Keep the original review files outside the commit. Report any failed drill, generator drop or unverified external integration explicitly. No AWS resources, identity accounts, payment keys or external notification channels are needed for this pass.

## 5. Follow-up from the capacity run

**Finding.** The first 120/s pass dropped work and its post-run audit failed because the extracted PostgreSQL 17 package lacked LLVM. A rerun with JIT off and statement profiling showed availability consuming the most database time. A sample during the run attributed 254 seconds of cumulative execution to 1,747 count queries across connections. The existing query puts a journey-wide deadline check inside the seat filter.

**Plan before changing SQL.** Evaluate the cutoff once per itinerary and keep the exact class, quota, shared-berth and overlapping-segment predicates. Keep the inventory authority and rate limits unchanged. Compare both queries on the same fixture. Record before/after timings and rerun the same 120/s mixed load with JIT off. If the rate still overloads this machine, report it and find a lower passing point.

**Acceptance.** A regression covers a closed boarding point and a downstream stop on the same overnight train. Verify zero conflicting or incomplete confirmations, report every dropped start and shed request, and include failures even if a later pass succeeds.

## 6. Reproducible local start

Add a single command for an isolated native demo using PostgreSQL tools already on the contributor’s PATH. Refuse root, use private temporary storage, bind to loopback and clean up on shutdown. Keep the existing Compose and bearer-token paths. Verify startup, a browser booking and cleanup without touching an existing database.

### Query plan correction before the next trial

The first hypothesis was incomplete. PostgreSQL already showed a one-time deadline filter on an analyzed fixture. Moving it alone still left a live nested-loop anti-join. During the 120/s test, a read-only EXPLAIN ANALYZE on one run showed 2,000 claim index scans and 2,154,600 rejected row pairs. The next experiment will subtract the set of occupied seat numbers from the eligible numbers with SQL EXCEPT. This makes both inputs independently scannable. Verify matching counts both before and after ANALYZE and repeat the load without tuning the generator or weakening the audit.

### Require a usable read path

The mixed benchmark currently accepts one successful read across the entire workload. Require two successful reads per started journey, because each executes exactly one search and one availability call after bounded retries. Record the expected and observed counts before asserting so rejected runs remain auditable. Repeat the disk-backed test with this gate enabled. Preserve the existing zero-drop, booking, cancellation and inventory checks.
