# Launch plan

Updated 23 December 2026. Railpass is **not ready for real passengers**. This page says what is finished and what is missing.

## Status

| Part | Status |
| --- | --- |
| Booking, queue, waitlist, refunds | Working and tested locally, including races, crashes and load |
| Website | Search over [every Indian station and running passenger train](TIMETABLE.md), booking, tickets, trips, waitlist, waiting room, sign-in and administration, for phone and desktop |
| Accounts | Email and password. Passwords can be changed. No email verification or password reset |
| Card payments | Stripe code written. Tested only against a local imitation, never with Stripe |
| Hosting | Terraform and a guide for a private AWS test site. Never deployed |
| Reviews | Whole-repo simplification audit with ponytail, and Cloudflare's security audit with a second check of each finding. Confirmed findings of medium severity or above are fixed, except those that need the email service below |

## Needed before real passengers

1. **Permission to sell the tickets.** For Indian Railways this means authorisation through IRCTC. For another operator, a contract.
2. **Real fares and a refund policy.** The current fares are samples.
3. **Payments.** Test the Stripe code in a Stripe sandbox, confirm that the account can accept rupees, and decide how to support UPI.
4. **An email or SMS service.** It is needed for address verification, password reset, tickets and waitlist offers.
5. **Sign-up protection.** Verify addresses and limit bulk registration before public sales.
6. **Hosting.** Deploy the test site, then add the items under [Before production](AWS_DEPLOYMENT.md#before-production).
7. **Legal pages and data rules.** Privacy, terms and support pages, and how long to keep passenger names.
8. **An independent security test.** Automated audits miss things, and no person has tested this yet.

## Waiting list rule

Seats go to the front of the queue as they come free, passenger by passenger, so a waiting group never leaves seats empty and nobody overtakes it. The list has a length limit. Both follow the [published Indian Railways practice](RAILWAY_PRACTICE.md). Set `WAITLIST_RULES=whole-groups` to keep groups together instead.
