# General and Tatkal reservations

The API separates availability, holds and waitlists by train run, travel class and quota. Requests that omit both fields use Sleeper (`SL`) and `GENERAL`, including replays with existing idempotency keys. Published booking events and booking responses carry the class and quota.

| Rule | Behavior |
|---|---|
| Opening | Four-passenger limit per booking. AC opens at 10:00 and non-AC at 11:00 India time on the calendar day before the train departs its origin. `1A` is available for general booking only. |
| Inventory | An operator registers a set of ordinary seats and one eligible route interval per run and class. Tatkal journeys must fit within that interval. Non-overlapping Tatkal journeys can reuse a seat. |
| Eligibility | An operator allows a local account UUID. The reservation transaction checks eligibility and opening time before consuming a sale grant or claiming seats. |
| Waitlist | Each run, class and quota gets FIFO priority for overlapping journeys. Pending Tatkal waitlist passengers are capped at the number of seats set aside for that pool. RAC places belong to General. |
| Chart release | A single transaction closes Tatkal for that class, records the release time, and cancels entries still waiting in that quota. Existing bookings and offers retain their claims. Free segments become eligible for General, including waiting passengers and RAC upgrades. |

The opening schedule and passenger cap follow IRCTC's published material. The newer Tatkal PDF lists Executive Class in the AC group and excludes First AC from that list. Railway documentation describes the chart-release rule, segment reuse, capped Tatkal waitlisting and the absence of Tatkal RAC. [IRCTC Tatkal PDF](https://contents.irctc.co.in/en/tatkal_faq.pdf) · [IRCTC booking guide](https://contents.irctc.co.in/en/TatkalBooking.html) · [Central Railway reservation material](https://cr.indianrailways.gov.in/cris/uploads/files/1503053213468-coaching%20englishnew%20-CC.pdf) · [South Central Railway reservation material](https://scr.indianrailways.gov.in/cris/uploads/files/1338378322206-CT.pdf)

## Operate a sale

Create the train run and insert seats with their `travel_class` before configuring a quota. Existing seat records are Sleeper. Stop indices are zero-based and the destination index is exclusive for seat claims. During a rolling upgrade, wait for every booking replica to run the quota-aware version before opening a Tatkal pool.

```sh
cargo run -p railway-api -- configure-tatkal "$RUN_ID" 3A 1 3 20 21 22
cargo run -p railway-api -- allow-tatkal "$OWNER_ID"
cargo run -p railway-api -- issue-session "$OWNER_ID"
```

Send `"class": "3A"` and `"quota": "TATKAL"` in the JSON body for `POST /v1/holds` or `POST /v1/waitlist`. An unavailable or closed quota returns `409 quota_closed`, an unapproved account returns `403 quota_ineligible`, and a full Tatkal waitlist returns `409 quota_waitlist_full`. For a run with a waiting room, include its normal `X-Admission-Grant`.

```sh
curl "http://127.0.0.1:8080/v1/runs/$RUN_ID/availability?from_stop=1&to_stop=3&class=3A&quota=TATKAL"
cargo run -p railway-api -- chart-tatkal "$RUN_ID" 3A
```

The server prepares each train's chart 8 hours before it leaves its first station (`CHART_HOURS`). That releases unsold Tatkal berths to General, ends Tatkal waiting requests and refuses new ones. General passengers keep getting offers in order for 10 more minutes. Then the list closes, and everyone still waiting is told by email and in My trips. They have not paid, so there is nothing to refund. Free berths can still be booked directly until departure.

An operator can also release one class early with the command above, after its opening. Repeating the chart command succeeds without changing the release time. The train-run lock serializes the chart with allocations and waitlist joins. The database's unique physical seat-and-segment key protects ownership across both quotas and every API replica. Redis availability can lag charting or opening by up to the existing 15-second cache lifetime.

## Boarding cutoff and waiting room

Populate `run_stops.departure_at` with a timestamp for each boardable stop, including the second day of overnight services. New holds, waitlist joins and promotions close at that stop's departure timestamp. A legacy stop without a departure timestamp closes at the start of the train's origin date in India. Existing holds and waitlist entries keep their original deadline or an earlier corrected departure. A still-waiting entry reports `EXPIRED` at its deadline and frees Tatkal waitlist capacity. An existing offer continues to reference its booking and the booking shows whether its hold expired. A completed request can still be replayed to retrieve its booking.

When a waiting room is enabled, join with `POST /v1/runs/{run_id}/queue?class=3A&quota=TATKAL`. A join can happen before opening. The queue waits for both the run's sale opening and the selected Tatkal pool opening. Reconnect to the same ticket, and redeem the grant for the class and quota it was issued for. A newly joined unscoped request selects Sleeper General. Each account continues to have one ticket per run. General admission closes when the last boardable stop closes. Tatkal admission considers only the boarding stops in its configured route interval. Existing queued passengers see `CLOSED` when their admission window ends.

## Local scope

The sale waiting room still shares one admission budget per train run. This model reserves whole seats before charting and limits each Tatkal pool to one configured route interval. The operator supplies allocations, eligibility and the charting trigger. Aadhaar and OTP, station-specific pools, Premium Tatkal and its dynamic pricing, Ladies and other quotas, and railway fare and refund policies are outside this implementation.
