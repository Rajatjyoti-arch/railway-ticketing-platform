# Design evidence from public flash sales

| Source | Publicly documented behavior | Decision for this project |
|---|---|---|
| Indian Railways and CRIS | The ministry identifies CRIS as the PRS modernization organization and describes the legacy Itanium/OpenVMS deployment. A separate release reports 31,814 tickets booked during one minute on 22 May 2025. [PRS modernization](https://www.pib.gov.in/PressReleasePage.aspx?PRID=2154363&lang=1&reg=48) · [Observed record](https://www.pib.gov.in/PressReleasePage.aspx?PRID=2133796&lang=2&reg=3) | Measure booking completions separately from search, logins and queue population. Public reports of planned capacity have different dates and denominators. Oracle, Coherence and Java remain unverified for the current end-to-end booking path. |
| Ticketmaster | Its help center describes admission as capacity opens up, a time-limited turn and a separate seat-selection step. Entry does not guarantee inventory. [Ticketmaster queue](https://help.ticketmaster.com/hc/en-us/articles/9781366115985-What-is-the-queue-and-how-do-I-join) | Sign short-lived, account-scoped grants. Check physical availability at hold time. |
| BookMyShow | For Coldplay Ahmedabad the announced sale assigned randomized positions to customers in the pre-opening waiting room. [Event announcement](https://in.bmscdn.com/static/2024/11/coldplay-ahmedabad-stadium.pdf) | Fairness is a product policy. This implementation gives committed joins FIFO order within a run. A pre-opening lottery would need a separate enrollment epoch and a replayable draw. |
| Flipkart | Its CNCF case study describes failure injection for Big Billion Days across Kubernetes and VM workloads. [Flipkart reliability case study](https://www.cncf.io/case-studies/flipkart/) | Inject failures at transaction boundaries. Test an acknowledged Kafka publish with its SQL acknowledgement interrupted, and an acknowledged booking with its primary stopped. |

## Write and recovery paths

```mermaid
flowchart LR
  Client --> Queue[Authenticated waiting room]
  Queue -->|single-use grant| Hold[Hold transaction]
  Hold -->|claims + booking + event| PG[(PostgreSQL primary)]
  PG --> Relay --> Kafka --> Consumer[Availability consumer] --> Redis[(Redis)]
  Client --> Reads[Availability API] --> Redis
  Reads -->|cache miss| PG
  Client --> Checkout[Checkout]
  Checkout --> PG
  PG --> Worker[Payment reconciliation]
  Worker --> Mock[Mock provider ledger]
  Worker -->|confirm or arrange refund| PG
  PG -->|synchronous WAL in failover drill| Replica[(Standby)]
```

A train run identifies one service on its origin date. The resource key is a physical seat on a half-open route segment. Unique live claims and atomic group writes enforce ownership on the write primary. Kafka can duplicate an event, Redis can lose a cache entry, an HTTP client can lose the response, and a payment provider can acknowledge after the hold expires. Each has a separate recovery path in the [reservation contract](RESERVATION_CORE.md) and [operations guide](OPERATIONS.md).
