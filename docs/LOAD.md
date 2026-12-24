# National timetable load test

`bench/national.py` measures the whole [Indian timetable](TIMETABLE.md) with two copies of the release build. Visitors search random and popular routes on random dates, others book real trains, and halfway through 100 people book the same train at once before anyone has booked it. It then checks every booking in the database.

```sh
cargo build --release -p railway-api
DATABASE_URL=postgres://.../disposable bench/national.py
```

## Results on 24 December 2026

20 seconds at 60 searching visitors and 20 bookings a second. PostgreSQL, both servers and k6 shared one machine with four cores, so these numbers compare versions and are not a capacity estimate.

| Version | Booked | Refused | Search p95 | Hold p99 |
| --- | ---: | ---: | ---: | ---: |
| First run | 474 | 13 | 41 ms | 207 ms |
| Requests wait up to half a second for a slot | 486 and 484 | 0 | 8 and 12 ms | 216 and 219 ms |

The first run showed that passengers who already held seats could be refused when paying during a rush. Every run gave 100 different berths to the 100 people booking the new train, and every confirmed booking was paid and owned its seats.
