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
| Shared answers for repeated reads | 490 and 484 | 0 | 8 and 9 ms | 130 and 188 ms |

The first run showed that passengers who already held seats could be refused when paying during a rush. Every run gave 100 different berths to the 100 people booking the new train, and every confirmed booking was paid and owned its seats.

## When everyone asks for the same thing

One server, eight seconds each. Visitors in the test above ask for many different routes and dates, so shared answers make little difference there. They matter when a sale opens.

| Request | Rate | Before | With shared answers |
| --- | ---: | --- | --- |
| One popular search | 1,500 a second | 442 ms median, 4,649 of 12,000 not started | 0.25 ms median, none missed |
| The station list, on opening the site | 150 a second | 536 ms median, 797 of 1,200 refused | 7 ms median, none refused |

## Opening the site on a slow phone

Chromium with a processor four times slower, 1.6 Mbit/s and 150 ms delay, loading a real search. Checked against Google Chrome's [modern web guidance](https://github.com/GoogleChrome/modern-web-guidance).

| Measure | Before | After |
| --- | ---: | ---: |
| First paint | 1.9 s | 1.2 s |
| Page movement while loading (good is below 0.1) | 0.17 | 0 |
| Site code sent | 270 KB | 72 KB |
| Station list sent | 301 KB | 232 KB |
| Slowest response while typing a station | 40 ms | 40 ms |
