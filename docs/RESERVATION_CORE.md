# Reservation core: implementation contract

The Rust API binds to loopback. An operator issues one-hour bearer sessions with the local CLI. PostgreSQL stores the token digest and account UUID. Each API process accepts up to 32 concurrent business requests and returns HTTP 429 at capacity. Health probes remain available separately.

## Domain and ownership

A train run identifies a service and its origin departure date. Stops are zero-indexed. A journey from stop 0 to stop 3 occupies segments 0, 1, and 2. The same seat may be reused for [0,1) and [1,3). One passenger keeps one seat across their journey; groups of 1–6 passengers receive all requested seats or none.

`seat_segment_claims` has a primary key on `(run_id, seat_no, segment)`. This database constraint, not a cache or in-process lock, arbitrates competing allocations. Seat assignments remain in `booking_seats` after cancellation/expiry for audit. The allocation transaction inserts the booking, all assignments and claims, and an outbox event together. Failed partial claims roll back. The service makes up to four attempts when another transaction takes a candidate seat. Exhausted contention returns `409 inventory_busy` with `Retry-After: 1`. The original key and unconsumed admission grant can be retried. A request with no eligible allocation returns `409 inventory_unavailable`.

Each successful hold gets up to 300 seconds by default (`HOLD_SECONDS`) using database wall time after acquiring claims. The boarding cutoff can shorten this deadline. The transaction commit establishes ownership; the hold deadline remains authoritative if a response is delayed. The allocator selects the lowest suitable seat numbers after checking waitlist priority. It makes no guarantee of adjacent seats or individual seat preferences.

## Commands and responses

| Method and path | Behavior |
| --- | --- |
| `GET /health/live` | Process liveness; no database dependency |
| `GET /health/ready` | Checks for a writable primary within 500 ms, including pool acquisition |
| `GET /v1/me/trips` | Returns the owner’s latest 20 bookings with payment state and latest 20 active waiting entries in one snapshot |
| `DELETE /v1/session` | Revokes the current bearer token without revoking sibling sessions |
| `POST /v1/holds` | Creates or replays a hold; requires a bearer session and `Idempotency-Key` |
| `GET /v1/bookings/{id}` | Current booking and historical seat assignments, scoped to identity |
| `POST /v1/bookings/{id}/cancel` | Cancels once; repeated cancellation cannot release another booking's claims |

Hold body:

```json
{
  "run_id": "00000000-0000-4000-8000-000000000001",
  "from_stop": 0,
  "to_stop": 3,
  "passengers": 2
}
```

Responses include booking UUID, run UUID, interval, passenger count, state, version, deadline and seat numbers. Hold creation and replay both return HTTP 200. Invalid inputs return 400, missing/other-owner bookings return 404, allocation/idempotency conflicts return 409, and database failures return 503. Retry ambiguous failures with the **same** idempotency key.

The key is scoped to the asserted owner and must contain 1–128 ASCII bytes. A different request with a committed key returns a conflict. A replay returns the booking's **current** state and original identity; it does not extend the deadline or resurrect a cancelled booking. Failed allocation attempts are rolled back and do not reserve an idempotency key. Retention is indefinite in this initial implementation.

## Passengers, fare and PNR

The hold fixes the group fare from the class prices and route distance, so later price changes do not affect it. Runs without any distances use a flat ₹100 per passenger, but never with Stripe. A route with only some distances returns `409 fare_unavailable` where the price is unknown. `PUT /v1/bookings/{id}/travellers` replaces every passenger's name and age while the booking is held and unpaid. Checkout returns `409 travellers_required` until that is complete, unless `REQUIRE_TRAVELLERS=false`. Confirmation assigns a unique ten-digit PNR. Names are stored in `booking_passengers` and never enter events, logs or trip lists.

## Expiration, confirmation, cancellation

Each API replica runs an expiry worker that processes up to 100 due holds per second. The worker scans the indexed hold deadlines. A timetable correction that advances boarding shortens existing deadlines in the timetable transaction. Workers lock bookings using `FOR UPDATE SKIP LOCKED`, release only their claims, update state/version and append an event in one transaction. Multiple instances can run the worker. A backlog may temporarily retain expired inventory; Redis TTL is not involved.

The internal `confirm` operation is available to internal reservation code. It has **no public HTTP endpoint**. It locks the booking, checks a fresh `clock_timestamp()` after any lock wait, verifies the claim count, and confirms without releasing inventory. An overdue hold becomes expired and cannot be confirmed, even if the sweeper has not run. Repeated confirmation is idempotent. Cancellation and expiry use the same booking row as their serialization boundary.

Mock checkout serializes settlement and cancellation on the booking row. Ordinary cancellation of a confirmed booking closes at the boarding stop's cutoff and returns `409 cancellation_closed`. A retry after cutoff returns a cancellation that already committed. Cancelling a paid booking before cutoff releases its claims and records a refund obligation within one transaction. See the [payment and refund policy](INTEGRATIONS.md#payments) and [complete HTTP contract](openapi.json).

## Transactions and failure boundary

- A lost HTTP response can be recovered using the committed idempotency key.
- An outbox insert failure aborts the allocation transaction; no partial booking survives.
- Confirmed claims survive the hold deadline and are released only by cancellation.
- Postgres durability and constraints form the allocation safety boundary. The [recovery drills](OPERATIONS.md#exercise-primary-loss) verify fencing, standby promotion, and restore using disposable local databases.
- Each booking version has one durable outbox row. The relay publishes it with a stable event ID. The availability consumer tolerates duplicate delivery and rebuilds counts from current claims. See the [event pipeline and recovery procedure](LOCAL_DEVELOPMENT.md#run-the-event-pipeline).
- The binary uses a bounded 12-connection pool, 3-second acquisition timeout, 2-second lock timeout and 5-second statement timeout. These are starting values, not a capacity plan.
- SQL statement parameters are bound; raw database errors are logged server-side and not returned to clients.
- Startup applies embedded migrations by default. Set `AUTO_MIGRATE=false` to check them instead, and run `railway-api migrate` before a release. See [schema releases](OPERATIONS.md#schema-releases).
- An account may keep two unpaid holds and waiting entries per train, counted together. Further new commands return `409 account_limit`. Replays are exempt, and a waitlist offer replaces its waiting entry. A new account starts with a fresh allowance, so public sales still need a waiting room and sign-up controls.
- Each client address may send 120 requests per second to the search, booking and queue route groups of an API instance, with at most 4, 8 and 4 unfinished at once. Sign-in allows 30 per minute. Request bodies are limited to 64 KB and 10 seconds, and are received before a request takes a shared slot.

## Verification

```sh
export DATABASE_URL='postgres://railway:local-development-only@127.0.0.1:55432/railway'
cargo test -p railway-api --test reservations --locked -- --ignored --test-threads=1
```

Tests create unique schemas and remove those schemas after success; they do not truncate application tables. A panicking test can leave its `test_<uuid>` schema for inspection. Run them on a dedicated local/CI database whose user can create schemas.

Coverage includes simultaneous seat contention, simultaneous identical commands, segment reuse, group atomicity, ownership checks, stale cancellation, duplicate sweepers, late confirmation, confirmation surviving expiry, a deadline crossed while waiting for a lock, transaction rollback on outbox failure, service re-creation, and HTTP request/replay behavior. These are correctness tests, not throughput benchmarks or a formal proof.

## Cancellation charges

A passenger who cancels a paid trip gets the fare back, less a charge:

| Before departure from the boarding stop | Kept |
| --- | --- |
| 72 hours or more | A flat charge for each passenger |
| 24 to 72 hours | 25%, and at least the flat charge |
| 8 to 24 hours | 50%, and at least the flat charge |
| Less than 8 hours, or any Tatkal ticket | Everything |

The flat charge is ₹240 in 1A and EC, ₹200 in 2A and FC, ₹180 in 3A, 3E and CC, ₹120 in SL and ₹60 in 2S. A shared RAC berth costs only ₹60 for each passenger (₹30 in 2S) until 30 minutes before departure. The tables `cancellation_fees` and `cancellation_windows` hold these values. They follow the rules reported since April 2026, and [IRCTC's own page still shows older time limits](RAILWAY_PRACTICE.md).

The site shows the refund before the passenger confirms. The amount is fixed when the trip is cancelled and saved with the payment, so retries never return more. A payment that arrives after its hold ended is always returned in full.
