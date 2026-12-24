# How large railway booking systems work, and what Railpass does

Researched on 23 and 24 December 2026 to settle design questions by real practice. IRCTC's cancellation page and the Wikipedia article on CRIS were read directly. The news pages could not be opened from the build environment, so those facts come from search summaries. Check the originals before relying on a number. No internal IRCTC architecture document was found.

## Architecture

| Area | Reported practice | Railpass |
| --- | --- | --- |
| Inventory | Indian Railways keeps one Passenger Reservation System behind every channel. It runs on OpenVMS clusters with transaction routing middleware and [regional centres](https://en.wikipedia.org/wiki/Centre_for_Railway_Information_Systems). IRCTC is a website in front of it | One PostgreSQL database decides every seat. The website never does |
| Website load | IRCTC's 2014 rebuild used the [GemFire in-memory grid](https://www.forbes.com/sites/benkepes/2015/01/05/pivotal-helps-india-railways-keep-on-moving-and-selling-tickets/). China's 12306 [did the same for seat queries](https://tanzu.vmware.com/content/blog/case-study-scaling-reservations-for-the-world-s-largest-train-system-china-railways-corporation) | Seat counts can come from Redis and are only advice. A booking always checks PostgreSQL |
| Sale opening | 12306 is reported to separate queries from orders and to queue orders | A waiting room admits a set number each second, shared fairly between trains |
| Capacity | About 25,000 bookings a minute today, with a [target of 150,000](https://www.tribuneindia.com/news/india/just-like-airlines-now-you-can-choose-your-seat-when-travelling-by-train) | Tested at 120 a second (7,200 a minute) on one laptop. Not comparable with a national system |
| Bots | A content delivery network with bot filtering, and [about 30 million suspicious accounts closed in 2025](https://www.newsonair.gov.in/over-3-crore-suspicious-user-ids-deactivated-using-aadhaar-cybersecurity-railways-minister-ashwini-vaishnaw/) | Per-client limits. A bot filter and verified accounts are still needed |

## Questions settled this way

| Question | Railway practice | Decision |
| --- | --- | --- |
| Should a waiting group block smaller bookings? | Nobody overtakes the list, and each passenger in a group is confirmed separately | The same. Free seats go to the front group at once, and the rest of it keeps its place |
| What if only part of a group is confirmed? | [IRCTC refunds the whole group](https://contents.irctc.co.in/en/eticketCancel.html), less a small charge, if all of it cancels up to 30 minutes before departure | Each part is paid for separately and can be cancelled for a full refund |
| How long may the list be? | [60% of berths in AC classes and 30% in others](https://www.theweek.in/wire-updates/national/2025/06/29/del48-rail-enhances-waiting-list.html) since June 2025 | The same, and at least 12 passengers |
| How early does booking open? | 60 days | 60 days for timetabled trains |
| When does Tatkal open? | The day before, 10:00 for AC and 11:00 for other classes | The same. One berth in ten, and none in first AC |
| How many passengers per booking? | Six, or four in Tatkal | The same |
| What does cancelling cost? | A flat charge, then 25% and 50% nearer departure. Sources disagree on the times: [IRCTC's page](https://contents.irctc.co.in/en/eticketCancel.html) says 48, 12 and 4 hours, and news reports say [72, 24 and 8 since April 2026](https://www.businesstoday.in/india/story/indian-railways-revises-cancellation-charges-rules-heres-what-travellers-should-know-522104-2026-03-24) | The newer times, with IRCTC's flat charges. [Details](RESERVATION_CORE.md#cancellation-charges) |
| When is the passenger list final? | About 8 hours before departure, reported from 2025 | 8 hours, then 10 minutes of last offers |
| Who may book? | Verified accounts first | Confirmed email addresses, on sites that send email |

## Next, in this order

1. **Early access.** Railways restrict the [first 15 minutes of a sale](https://www.newsonair.gov.in/railways-to-allow-general-ticket-booking-online-only-for-aadhaar-verified-users-during-first-15-minutes-from-next-month) to verified people. An email address is weaker proof than a national ID.
2. **Monthly limits.** IRCTC allows [12 tickets a month, or 24 with a verified identity](https://www.thenewsminute.com/article/now-book-24-train-tickets-month-if-irctc-user-id-linked-aadhaar-164709).
3. **Prepaid waiting.** Railways take the fare when a passenger joins the waiting list and refund it if no berth comes free. Railpass asks for payment only when it offers a seat.
4. **Growth.** Add read replicas for search. Split inventory by train only when one database is measured to be the limit, because a seat belongs to exactly one train.
