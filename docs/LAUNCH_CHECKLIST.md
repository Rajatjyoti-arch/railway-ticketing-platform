# Launch checklist

> **Record of the 13 December 2026 release.** Accounts, the passenger site, card payment code, AWS files and the national timetable came later. See the [launch plan](LAUNCH_PLAN.md) for the current status.

This is the acceptance checklist for the railway ticketing project. Each row records the current evidence and the work required in its owning phase. The [verified local release](RELEASE_VERIFICATION.md) includes the backend and a loopback passenger demo. The public frontend, real sign-in and payments, hosted infrastructure and independent physical hosts remain later phases. Mark an item verified when its acceptance check passes in the intended environment. Some technologies are alternatives or depend on a feature being present.

## 1. SEO, performance and launch

The local demo serves a prebuilt page, a custom 404, an offline page and an SVG icon. A response header keeps every page out of search results until `SEARCH_ENGINES=allow` is set. Unknown addresses return 404, public pages carry their own title, description and canonical address, and the build lists them in `sitemap.xml`. Public SEO and analytics require an operator and production domain.

| Area | Acceptance check |
|---|---|
| SSR and pre-rendering | Pre-render stable public pages and serve indexable search or service pages with useful server-rendered HTML where appropriate. Check rendered HTML without JavaScript. Keep queue, account and booking data private and outside static or shared cache output. |
| Crawl and migration | Serve `robots.txt` and `sitemap.xml` for the production domain. List only public, canonical, indexable URLs. Verify canonical tags, single-hop 301 redirects for moved URLs, status codes and a custom page that actually returns 404. |
| Page content and identity | Give every indexable page a unique title and description, one descriptive H1 and a readable heading hierarchy. Check headline wrapping, breadcrumbs and useful internal links. Verify Open Graph previews, favicons and Organization structured data against the site's actual operator. |
| Images and speed | Audit alt text and mark decorative images with empty alt text. Provide responsive WebP images, dimensions, lazy loading for offscreen assets, and BlurHash placeholders where they materially improve perceived loading. Keep the main above-the-fold image eager. Measure Core Web Vitals on mobile routes with a representative connection. |
| Analytics and indexing | Configure Google Analytics after the owner supplies the property and the consent rules. Verify events in a test property and exclude account IDs, queue grants and payment references. Verify domain ownership in Google Search Console and submit the production sitemap. |

## 2. UI, UX and conversion

The local [passenger app](../web/) supports search, live waiting-room grants, timed holds, checkout, refund status and waitlist offers. The [browser regression](../scripts/browser/smoke.cjs) checks keyboard cancellation, mobile layout, quota validation, interrupted requests and accessibility. Complete remaining checks on the public client.

| Area | Acceptance check |
|---|---|
| Responsive layout and primary action | Test mobile breakpoints, safe-area insets, zoom and touch target sizes. Show the primary CTA above the fold and on small screens where a sticky CTA helps. Keep it clear of the keyboard, focus and content. Use continuous corners where supported and tabular numerals for prices, countdowns and queue positions. |
| Support | Implement a contact form with server validation, accessible field errors, retry feedback and a dedicated thank-you page. Verify delivery to the operator's real inbox. |
| Loading and consistency | Add skeletons and useful loading and error states. Use stale-while-revalidate for clearly labelled search and availability data. Limit optimistic updates and undo to reversible actions. Show authoritative responses for payment, confirmation and seat ownership. |
| Interaction and motion | Support keyboard navigation and command-menu shortcuts where the application has enough actions to justify them. Test focus restoration, interruptible view transitions and reduced motion. Swipe-to-dismiss sheets must also work with a visible control and keyboard. Verify predictive back behavior on supported devices without losing fields or interrupting a payment. |
| Feature-dependent patterns | Implement and test OTP autofill once the identity flow uses one-time codes. Apply diagonal hover handling where a nested desktop menu needs it. Test menus with mouse, touch and keyboard. |

## 3. Legal, privacy and compliance

The local app uses a tab-scoped guest session, synthetic trips and simulated money with no analytics cookies. The public launch phase owns this section. The operator must supply a real contact address, approve the Privacy Policy and Terms of Service, and identify the actual data collected and retained. Verify that the cookie consent banner and preferences match the cookies and analytics in use before enabling tracking. Use the operator's approved details in the footer, contact page and structured data.

## 4. Security and access control

| Current evidence | Acceptance check for the owner of the next phase |
|---|---|
| Local token hashes and owner-scoped booking routes. Signed mock callbacks. Credential inputs come from configuration and Compose binds development services to loopback. | Real identity and deployment own least-privilege IAM, secrets provisioning and rotation, OAuth/OIDC, and token expiry and signing-key rotation where JWTs are selected. Exercise old-key overlap, revocation, session expiry, access policy and audit logging. |
| Local TLS edge and application replica-loss drill. | Public deployment must validate edge TLS and certificate renewals, encryption in transit between services, storage/backups encrypted at rest, and WAF/DDoS behavior. Review network and database roles. |
| SQLx binds business inputs and the API uses Authorization bearer sessions. The demo has a same-origin guest issuer, restrictive content policy and no auth cookies. The API supports session revocation and account-scoped trip retrieval. | Review SQL statements for parameter binding and add authorization regressions. With the browser and provider interfaces, verify CORS allowlists, cookie/CSRF handling, escaping and CSP for XSS, and outbound URL/egress controls for SSRF. Exercise the actual browser and network topology. |

## 5. Databases, caching and concurrency

| Current evidence | Acceptance check |
|---|---|
| SQLx pools, scoped migration history, indexed expiry and payment claims, query-plan measurement, set-based reservation and search reads. PostgreSQL arbitrates seat ownership with unique claims, transactions and row locks. | Profile key read and write paths with production-sized fixtures. Check query counts for N+1 regressions and record pool wait and total connections under load. Preserve the no-overbooking, idempotency, race and deadlock-retry checks. Review thread and memory behavior with a sustained load and reconnect profile. Rust uses ownership and reference counting in this application. Garbage-collector tuning applies to dependencies that run a collector. |
| Redis invalidation and rebuild for stale-tolerant availability. PostgreSQL sync standby, PITR, writable-primary readiness and live API rerouting tested locally. Admission serializes a grant window in PostgreSQL. | Apply edge caching only to safe public routes. Validate read replicas, stale-read policy, replication lag and primary fencing on independent infrastructure. Document the intended availability/consistency trade-off during partitions and leadership changes. Evaluate partitioning, sharding and distributed locks when measured contention or data volume warrants them. Preserve the physical seat ownership constraint during any transition. |

## 6. Backend architecture, APIs and resilience

| Current evidence | Acceptance check |
|---|---|
| REST `/v1`, lock and provider timeouts, bounded concurrency, per-peer and queue admission controls, idempotency and payment saga. Durable payment leases, capped exponential backoff with jitter and a per-replica circuit breaker. The [checked OpenAPI contract](openapi.json) documents 19 operations. Continuous workers run expiry and reconciliation. | Publish API compatibility and semantic release rules. Verify real gateway policy, bounded exponential backoff with jitter, and circuit-breaker behavior against the selected provider and traffic profile. Test retry boundaries and load shedding, including honest 429 accounting. Schedule any required calendar jobs with replay and missed-run handling. Measure cold starts and execution limits if a serverless component is introduced. |
| PostgreSQL outbox, Kafka pub/sub, idempotent projection, and opt-in dead-letter delivery for malformed records. | Provision the dead-letter topic and retention, document operator replay, and test it with a malformed record followed by a valid event. Exercise duplicate events, broker outage and recovery, and partial saga failures. Review unsupported schema and replay compatibility before publishing a new version. |

## 7. Networking and protocols

| Current evidence | Acceptance check |
|---|---|
| REST, SSE with heartbeat and reconnect, signed mock webhooks and a local NGINX TLS replica-loss drill. Measured queue wait, confirmation p99 and throughput. | Validate DNS, CDN, load balancer, proxy timeout/buffering and connection reuse in the hosted topology. Exercise TCP failure modes and measure HTTP/2 and HTTP/3 where the deployed edge enables them. Evaluate UDP requirements with HTTP/3. Introduce WebSockets, long polling or internal gRPC only for a concrete communication need. |
| Standby promotion uses verified WAL replay after stopping the local writer. Booking and queue deadlines use database time. | Inject network partitions and clock skew on independent hosts. Verify fencing, gateway routing, deadline behavior and recovery. Measure end-to-end latency, throughput and the tail with admitted, rejected and retried traffic visible. |

## 8. Infrastructure, deployment and scaling

| Current evidence | Acceptance check |
|---|---|
| Docker, Compose, Kubernetes Services, fixed and KEDA deployment profiles, a pinned Argo CD release renderer and a kind rollout, rollback and scaling drill. The AWS backup vault uses a mocked Terraform provider in tests. | Confirm the staging account, spend cap and platform owner before applying managed resources. Verify a real Argo CD sync and rollback against registry images. Validate packaging and choose Helm if the deployment needs it. Verify pinned build dependencies, build caching, promotion and rollback. Test rolling upgrades for compatible versions and choose canary or blue-green where release risk warrants it. Exercise feature flags with safe defaults and rollback. |
| Documented local pool/replica sizing, bounded workers, local logical restore, PITR and disk-backed VM failover drill. | Size pods vertically and scale horizontally against measured saturation and database fan-out. Test autoscaling and pre-scaling during the sale. Measure cost per workload and failover headroom. Perform independent-host and region-loss drills against durable off-host backups. Record RPO and RTO under the intended fencing and reroute mechanism. |

## 9. Observability, reliability and operations

| Current evidence | Acceptance check |
|---|---|
| OpenTelemetry tracing, structured logs, Prometheus and Grafana, liveness/readiness probes, backlog-age metrics and tested Prometheus alerts for backlog, stale samples, HTTP 429, 5xx, unresolved payments and provider outages. Local availability indicator described in the [operations guide](OPERATIONS.md#local-observability). | Confirm metric freshness and minimum traffic when evaluating an alert. Establish outbox and payment-age limits and end-to-end booking, queue and reliability SLOs with the actual owners. Verify error-budget alerts and paging delivery on the production channels. |
| Disposable failure drills cover API/relay loss, Redis rebuild, failover and PITR. | Run chaos tests for scoped real topology failures. Assign incident ownership and an on-call rotation before public launch. Test escalation, communication, rollback, postmortem and corrective action tracking using the [operations guide](OPERATIONS.md). |
