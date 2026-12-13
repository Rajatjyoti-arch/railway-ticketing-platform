// Run only against an isolated "railway-api demo" with fresh fixtures.
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { chromium } = require("playwright");

const base = process.env.DEMO_URL || "http://127.0.0.1:18053";
assert.match(base, /^http:\/\/(localhost|127\.0\.0\.1):\d+$/);
const button = (page, name) => page.getByRole("button", { name, exact: true });
const title = (page, name) => page.getByRole("heading", { name, exact: true }).waitFor();
const errors = [];

async function inspect(page) {
  await page.evaluate(readFileSync(require.resolve("axe-core/axe.min.js"), "utf8"));
  const problems = await page.evaluate(async () => (await axe.run()).violations.map(v => [v.id, v.nodes.map(n => n.target)]));
  assert.deepEqual(problems, []);
}

async function passenger(browser, width) {
  const page = await browser.newPage({ viewport: { width, height: 910 }, timezoneId: "America/New_York" });
  page.on("pageerror", e => errors.push(e.message));
  page.setDefaultTimeout(12000);
  const response = await page.goto(base);
  assert.match(response.headers()["content-security-policy"], /frame-ancestors 'none'/);
  assert.equal(response.headers()["x-robots-tag"], "noindex");
  await title(page, "Ganga Express");
  assert.equal(await page.locator("article").count(), 3);
  assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  await inspect(page);
  return page;
}

async function choose(page, count, service) {
  const result = page.waitForResponse(r => r.url().includes("/availability?"));
  await page.selectOption("#people", String(count));
  await result;
  await page.locator("article").filter({ hasText: service }).getByRole("button").click();
}

// A drop after commit must trigger a read, never an automatic second POST.
async function interruptOnce(page, action) {
  let calls = 0;
  await page.route("**/v1/bookings/*/" + action, async route => {
    calls++;
    const result = await route.fetch();
    assert.equal(result.status(), 200);
    await route.abort("connectionreset");
  });
  return () => assert.equal(calls, 1);
}

async function main() {
  const browser = await chromium.launch({ executablePath: process.env.CHROME_BIN });
  try {
    const first = await passenger(browser, 1366);
    const rejected = await first.request.post(base + "/demo/session", { headers: { Origin: "https://unrelated.example", "X-Rail-Demo": "1" } });
    assert.equal(rejected.status(), 403);
    // Commit the hold but drop its HTTP response. Reload the tab, then
    // verify the client replays the same key and recovers exactly one trip.
    const keys = [];
    await first.route("**/v1/holds", async route => {
      keys.push(route.request().headers()["idempotency-key"]);
      if (keys.length !== 1) return route.continue();
      const response = await route.fetch();
      assert.equal(response.status(), 200);
      await route.abort("connectionreset");
    });
    await choose(first, 2, "Ganga Express");
    await button(first, "Hold seats").click();
    await title(first, "Check your request");
    await first.reload();
    await button(first, "Retry same request").click();
    await title(first, "Seats held");
    assert(keys[0] && keys.length === 2 && keys[0] === keys[1]);
    const oneCheckout = await interruptOnce(first, "checkout");
    await button(first, "Pay ₹200 · Simulate").click();
    await title(first, "Booking confirmed");
    await inspect(first);
    await button(first, "My trips").click();
    await button(first, "View trip").waitFor();
    assert.equal(await first.locator("#history article").count(), 1);
    await first.context().setOffline(true);
    await button(first, "Refresh").click();
    await first.getByText(/Connection interrupted/).waitFor();
    await first.context().setOffline(false);
    await button(first, "Refresh").click();
    await button(first, "View trip").click();
    await button(first, "Cancel trip").click();
    assert.equal(await first.evaluate(() => document.activeElement.textContent), "Keep trip");
    await first.keyboard.press("Escape");
    await button(first, "View trip").click();
    await button(first, "Cancel trip").click();
    const oneCancel = await interruptOnce(first, "cancel");
    await button(first, "Yes, cancel").click();
    await first.locator("dd").getByText("refunded", {exact:true}).waitFor();
    await button(first, "My trips").click();
    oneCheckout();
    oneCancel();
    await first.unroute("**/v1/bookings/*/cancel");
    await first.locator("#findLink").click();
    console.log("Dropped hold, checkout and cancellation responses, retry, offline refresh and refund passed.");

    // One guest takes the evening train's six general seats. Another
    // joins the waitlist, then receives the freed seat automatically.
    let streamed = false;
    first.on("response", r => { if (r.url().endsWith("/queue/events") && r.status() === 200) streamed = true; });
    await choose(first, 6, "Sunset Rajdhani");
    await button(first, "Hold seats").click();
    await title(first, "Seats held");
    assert(streamed);
    const second = await passenger(browser, 390);
    await button(second, "Waitlist").click();
    await button(second, "Join waitlist").click();
    await button(second, "My trips").click();
    await button(second, "Leave waitlist").waitFor();
    assert.equal(await second.locator("#history article").count(), 1);
    await button(first, "Release hold").click();
    await button(first, "Yes, cancel").click();
    await title(first, "Trip cancelled");
    await button(second, "View trip").click();
    await button(second, "Pay ₹100 · Simulate").click();
    await title(second, "Booking confirmed");
    await button(second, "Cancel trip").click();
    await button(second, "Yes, cancel").click();
    await second.locator("dd").getByText("refunded", {exact:true}).waitFor();
    await second.keyboard.press("Escape");
    await button(second, "Demo guide").click();
    await button(second, "End guest session").click();
    await second.getByText(/No journeys yet/).waitFor();
    await second.locator("#findLink").click();
    await title(second, "Ganga Express");
    await second.selectOption("#destination", "NDLS");
    assert.equal(await second.locator("#results article").count(), 0);
    assert.equal(await second.locator("#origin").evaluate(el => el.validity.valid), false);
    await second.selectOption("#destination", "HWH");
    await second.selectOption("#date", {index: 2});
    await second.selectOption("#coach", "3A");
    await second.getByLabel("Tatkal").check();
    assert.equal(await second.locator("#people option").count(), 4);
    await button(second, "Opening").last().click();
    await second.getByText(/at 10:00 IST/).waitFor();
    await second.keyboard.press("Escape");
    await second.getByLabel("General").check();
    await title(second, "Sunset Rajdhani");
    assert.equal((await second.locator("sup").first().innerText()).trim(), "+1");

    // Revoke the guest after preparing a new command. An old key must
    // never be resubmitted automatically with a different identity.
    const oldGuest = await first.evaluate(() => sessionStorage.getItem("guest"));
    const signOut = await first.request.delete(base + "/v1/session", { headers: { Authorization: "Bearer " + oldGuest } });
    assert.equal(signOut.status(), 204);
    await first.keyboard.press("Escape");
    await choose(first, 1, "Eastern Mail");
    await button(first, "Hold seats").click();
    await title(first, "Your guest session expired");
    await button(first, "Start over").click();
    assert(await first.evaluate(() => !sessionStorage.getItem("guest") && !sessionStorage.getItem("pending")));
    assert.deepEqual(errors, []);
    console.log("Queue stream, waitlist promotion, session isolation, mobile checkout, logout and axe checks passed.");
  } finally { await browser.close(); }
}

main().catch(error => { console.error(error); process.exitCode = 1; });
