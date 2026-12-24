// Visitors searching and booking real routes. Started by bench/national.py.
import http from "k6/http";
import { check, sleep } from "k6";
import { SharedArray } from "k6/data";
import { Counter, Trend } from "k6/metrics";
import exec from "k6/execution";

const fixture = new SharedArray("fixture", () => [JSON.parse(open(__ENV.FIXTURE))])[0];
const bases = __ENV.BASE_URL.split(",");
const seconds = Number(__ENV.DURATION);
const booked = new Counter("booked"), failed = new Counter("failed"), busy = new Counter("busy");
const searching = new Trend("search_ms", true), counting = new Trend("seats_ms", true);
const holding = new Trend("hold_ms", true), first = new Trend("first_booking_ms", true);
const arrivals = (exec, rate) => ({ executor: "constant-arrival-rate", exec, rate, timeUnit: "1s", duration: `${seconds}s`, preAllocatedVUs: 60, maxVUs: 400 });

export const options = {
  scenarios: {
    search: arrivals("search", Number(__ENV.SEARCHES)),
    book: arrivals("book", Number(__ENV.BOOKINGS)),
    // Everyone wants the same train, and nobody has booked it yet.
    rush: { executor: "per-vu-iterations", exec: "rush", vus: fixture.rush.users, iterations: 1, startTime: `${seconds / 2}s` },
  },
  summaryTrendStats: ["med", "p(95)", "p(99)", "max"],
};

const fail = step => { failed.add(1); console.warn(step); };
const base = () => bases[Math.floor(Math.random() * bases.length)];
const pick = list => list[Math.floor(Math.random() * list.length)];
const visitor = () => ({ "x-real-ip": `10.${Math.floor(Math.random() * 250)}.${Math.floor(Math.random() * 250)}.7` });

function trains(headers) {
  // Half of all visitors ask about one of a few popular routes.
  const [from, to] = pick(Math.random() < .5 ? fixture.popular : fixture.pairs);
  const day = pick(fixture.days);
  const answer = http.get(`${base()}/v1/search?from=${from}&to=${to}&origin_date=${day}`, { headers, tags: { name: "search" } });
  searching.add(answer.timings.duration);
  if (!check(answer, { "search answered": r => r.status === 200 })) { fail(`search ${answer.status}`); return []; }
  return answer.json("journeys").filter(j => j.fares.SL);
}
function seats(train, headers) {
  const answer = http.get(`${base()}/v1/runs/${train.run_id}/availability?from_stop=${train.from_stop}&to_stop=${train.to_stop}`, { headers, tags: { name: "seats" } });
  counting.add(answer.timings.duration);
  if (!check(answer, { "seats answered": r => r.status === 200 })) fail(`seats ${answer.status}`);
}
export function search() {
  const headers = visitor();
  for (const train of trains(headers).slice(0, 3)) seats(train, headers);
}
function reserve(train, token, metric) {
  const headers = { ...visitor(), authorization: `Bearer ${token}`, "content-type": "application/json", "idempotency-key": `n-${exec.scenario.name}-${exec.scenario.iterationInTest}` };
  const body = JSON.stringify({ run_id: train.run_id, from_stop: train.from_stop, to_stop: train.to_stop, passengers: 1 });
  let held;
  for (let attempt = 0; attempt < 12; attempt++) {
    held = http.post(`${base()}/v1/holds`, body, { headers, tags: { name: "hold" } });
    metric.add(held.timings.duration);
    // The site repeats the same request while others are choosing the same seats.
    if (held.status !== 429 && held.json("code") !== "inventory_busy") break;
    busy.add(1);
    sleep(.05 * 1.5 ** attempt * (0.5 + Math.random()));
  }
  if (held.status !== 200) { fail(`hold ${held.status} ${held.body}`); return; }
  const id = held.json("id");
  const paid = http.post(`${base()}/v1/bookings/${id}/checkout`, null, { headers, tags: { name: "checkout" } });
  if (paid.status !== 200) { fail(`checkout ${paid.status}`); return; }
  for (let i = 0; i < 40; i++) {
    sleep(.25);
    const now = http.get(`${base()}/v1/bookings/${id}`, { headers, tags: { name: "booking" } });
    if (now.status === 200 && now.json("state") === "CONFIRMED") { booked.add(1); return; }
  }
  fail(`not confirmed ${id}`);
}
export function book() {
  const headers = visitor(), found = trains(headers);
  if (!found.length) return;
  const train = pick(found);
  seats(train, headers);
  reserve(train, fixture.users[exec.scenario.iterationInTest], holding);
}
export function rush() {
  reserve(fixture.rush, fixture.users[fixture.users.length - 1 - exec.scenario.iterationInTest], first);
}
export const handleSummary = data => ({ [__ENV.SUMMARY]: JSON.stringify(data.metrics) });
