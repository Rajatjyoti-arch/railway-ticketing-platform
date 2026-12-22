# Launch plan

> Approved 2026-12-22. Work on branch `claude/practical-ptolemy-z047t2`. **Updated the same day: the owner deferred Stripe and AWS.** Skip steps 3 and 5. Payments stay simulated, and email and password sign-in replaces Cognito.

## Context

You want this turned into a real business: full frontend, backend, database, AWS deployment and payments, built while you sleep. You chose **real business**, **deploy overnight**, **Stripe**, and **your own review links**.

**What you can expect by morning:** a complete, tested app in Stripe test mode. It will also be live on AWS as a private test site, if the setup below is done first. **It will not be ready to sell real tickets.** That also needs things only you can get:
- permission to sell the tickets (for Indian Railways, that means authorisation through IRCTC; for another operator, a contract)
- a verified Stripe account that can accept rupees
- privacy, refund and terms pages checked by a lawyer
- an independent security test

## Before you sleep

| # | What I need | Why |
| --- | --- | --- |
| 1 | **Approve this plan and stay for a few minutes** | My first steps are to push this plan to the repo and show you a secure form for the Stripe key |
| 2 | **A Stripe test key** (`sk_test_…`), entered in that form, never in chat | The Stripe account I can see is **live**. I will not use it |
| 3 | **An AWS monthly limit**, e.g. "$50" | I won't create anything on AWS without one |
| 4 | **Working AWS credentials**, added as environment variables in this cloud environment's settings. Use a separate AWS account or a restricted, temporary login, not your root account | The current ones are rejected. New variables only load in a **new session** |
| 5 | **Links** for ponytail and the Cloudflare audit skill | I couldn't find either one |
| 6 | **Auto mode**, if the mode menu offers it | Otherwise I may stop at a permission prompt while you sleep |

**Because of item 4, choose one route:**
- **Deploy overnight:** after I push the plan, add the AWS credentials, start a new session on this repo and branch, and say "Follow docs/LAUNCH_PLAN.md, AWS limit $__".
- **Build tonight, deploy tomorrow (simpler):** stay in this session. I build everything, and we deploy together once you're awake.

If something is missing, I skip only the part that needs it and say so in the morning report.

## Build steps

Work stays on `claude/practical-ptolemy-z047t2`, with small commits pushed after each step. Nothing is merged to `main`.

**1. Fix the four review problems**
- Limit active holds and waitlist entries per account and train (`reservation.rs`, `waitlist.rs`).
- Add `waitlist_required` to availability, so the site never offers seats that can't be booked (`availability.rs`).
- Move migrations into a separate `migrate` command without the 5s limit. Let an older app version start on a newer database (`main.rs`).
- Apply per-visitor limits to search, availability and booking, reusing `traffic::PeerLimits`. Update it to read the visitor address correctly behind CloudFront.

**2. Complete the backend and database**
- Passenger names and ages, a PNR, and fares by class and distance, replacing the fixed ₹100 (`payments.rs:58`). Fares are sample values until you supply real ones.
- Scheduled deletion of expired sessions and old events.
- Login through Amazon Cognito, connected to the existing `sessions::issue_for_external_identity`.
- A small admin area for trains, fares and payments needing review.

**3. Stripe, test mode only**
- Add a Stripe adapter behind the existing `PaymentProvider` trait, with signed webhooks. Keep the mock for tests.
- Authorise the card first and capture only if the seats are still held, so an expired hold normally needs no refund. This covers cards; UPI would need a different flow later.
- Extend the hold from 2 to 10 minutes, so customers have time to pay.
- Make webhooks trigger pending payments immediately.
- Refuse to start with a live key unless a separate setting allows it.

**4. New frontend**
- React and TypeScript in `web/`: search, results, passenger details, payment, ticket with PNR, my trips, waitlist, waiting room, login and admin.
- Mobile first, accessible, with an original design. It won't copy IRCTC branding.
- Keep the connection-recovery behaviour from `rail.js`. The current demo stays until the new site passes the same tests.

**5. AWS test site (Terraform in `ops/terraform/staging`)**
- CloudFront for HTTPS and the frontend, one container on ECS Fargate, a small private PostgreSQL on RDS with backups, Cognito, Secrets Manager, and basic alarms. Mumbai region.
- **No Kafka, Redis or Kubernetes at first.** The app works without them and they would add most of the cost.
- Before creating anything, I price the plan using current AWS prices. If it is over your limit, I don't deploy.
- A budget alert is created first. AWS alerts warn you but **do not stop spending**, so I also include a one-command teardown.
- The site stays behind a login and is hidden from search engines.

**6. Reviews**
- Use the built-in code, security, design and accessibility reviews, plus dependency and secret scans.
- Read your linked skills before running them. I skip anything unsafe and tell you why.
- Fix serious findings and list the rest.

## Limits I will keep
- No live payments, real passenger data, domain purchases or changes to your other AWS resources.
- No merging to `main`, and no skipped tests to make results look good.
- If time or access runs out, steps 1–3 come before visual polish, and I report unfinished work as unfinished.

## Verification
- Run everything in `ci.yml`, plus new tests for each fix above.
- Stripe test cards: success, decline, extra bank check, abandoned payment, duplicate webhook, late payment and refund.
- Full browser test on desktop and mobile: sign up, search, book, pay, cancel, refund.
- Repeat the mixed load test, to confirm the changes haven't slowed booking.
- On AWS: a complete test booking, a restart mid-payment, a backup restore, and a check that the database is not public.

**Morning report:** the site link if deployed, what works, what doesn't, test results, security findings, estimated monthly cost, and your next steps.

---

## Progress on 22 December 2026

| Step | Status |
| --- | --- |
| 1. Review fixes | Done. An API init container runs `migrate`, instead of a separate Job, so ordering is automatic |
| 2. Backend and database | Done, with email and password sign-in instead of Cognito. Holds last 5 minutes, configurable to 10 |
| 3. Stripe | Deferred by the owner. Payments are simulated |
| 4. Frontend | Done. The old demo page is removed |
| 5. AWS | Deferred by the owner. Nothing was created |
| 6. Reviews | Built-in security, design and accessibility reviews done. No external skill links were supplied |

### Needed before real passengers

- Permission to sell the tickets, real fares and a refund policy
- A payment provider and a verified merchant account
- An email or SMS service, for address verification, password reset, tickets and waitlist offers
- Hosting with HTTPS, backups, alerts and a tested restore. Behind CloudFront, the per-client limits need changing first, because `TRUSTED_PROXY_IP` accepts one fixed proxy address
- Sign-up protection, because each new account gets its own hold allowance
- Privacy, terms and support pages, a data retention policy for passenger names, and an independent security test
