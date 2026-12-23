# Launch plan

Updated 23 December 2026. Railpass is **not ready for real passengers**. This page says what is finished and what is missing.

## Status

| Part | Status |
| --- | --- |
| Booking, queue, waitlist, refunds | Working and tested locally, including races, crashes and load |
| Website | Search, booking, tickets, trips, waitlist, waiting room, sign-in and administration, for phone and desktop |
| Accounts | Email and password. No email verification or password reset |
| Card payments | Stripe code written. Tested only against a local imitation, never with Stripe |
| Hosting | Terraform and a guide for a private AWS test site. Never deployed |
| Reviews | Whole-repo simplification audit with ponytail, and Cloudflare's security audit with a second check of each finding. Every confirmed finding of medium severity or above is fixed |

## Needed before real passengers

1. **Permission to sell the tickets.** For Indian Railways this means authorisation through IRCTC. For another operator, a contract.
2. **Real fares and a refund policy.** The current fares are samples.
3. **Payments.** Test the Stripe code in a Stripe sandbox, confirm that the account can accept rupees, and decide how to support UPI.
4. **An email or SMS service.** It is needed for address verification, password reset, tickets and waitlist offers.
5. **Sign-up protection.** Each new account gets its own hold allowance and waiting room place, so bulk sign-ups can crowd out real passengers.
6. **Hosting.** Deploy the test site, then add the items under [Before production](AWS_DEPLOYMENT.md#before-production).
7. **Legal pages and data rules.** Privacy, terms and support pages, and how long to keep passenger names.
8. **An independent security test.** Automated audits miss things, and no person has tested this yet.

## Decision for the owner

**Should a waiting group block smaller bookings?** Today a group of six waiting for seats stops everyone else booking that class on overlapping journeys, even when five seats are free. This is fair to the group, but one person can use it to hold up sales until departure. Alternatives are to let smaller bookings through, which can leave large groups waiting, or to give each waiting entry priority for a limited time.
