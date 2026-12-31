// Run only against an isolated "railway-api demo" with fresh fixtures.
const assert = require("node:assert/strict");
const { execFileSync } = require("node:child_process");
const { readFileSync } = require("node:fs");
const { resolve } = require("node:path");
const { chromium } = require("playwright");

// npm runs this file from scripts/browser, but callers name paths from the repository root.
const root = resolve(__dirname, "../..");

const base = process.env.DEMO_URL || "http://127.0.0.1:18053";
assert.match(base, /^http:\/\/(localhost|127\.0\.0\.1):\d+$/);
const shots = process.env.SHOTS;
const button = (page, name) => page.getByRole("button", { name, exact: true });
const heading = (page, name) => page.getByRole("heading", { name, exact: true }).waitFor();
const errors = [];
const password = "a long test phrase";
const unique = Date.now();

async function inspect(page, name) {
  await page.evaluate(() => document.fonts.ready);
  // Judge the settled page, not a frame halfway through a change. Loops and scroll effects never finish.
  await page.evaluate(() => Promise.all(document.getAnimations()
    .filter(a => a.timeline === document.timeline && a.effect.getComputedTiming().endTime !== Infinity).map(a => a.finished.catch(() => {}))));
  assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), `${name} scrolls sideways`);
  await page.evaluate(readFileSync(require.resolve("axe-core/axe.min.js"), "utf8"));
  const problems = await page.evaluate(async () =>
    (await axe.run()).violations.map(v => [v.id, v.nodes.map(n => [n.target, n.failureSummary])]));
  assert.deepEqual(problems, [], name);
  if (shots) await page.screenshot({ path: `${shots}/${name}.png`, fullPage: true });
}

async function open(browser, width) {
  const context = await browser.newContext({ viewport: { width, height: 900 }, timezoneId: "America/New_York" });
  const page = await context.newPage();
  page.on("pageerror", e => errors.push(e.message));
  page.on("console", m => { if (/Content Security Policy|unique "key"/.test(m.text())) errors.push(m.text()); });
  page.setDefaultTimeout(8000);
  await page.addInitScript(() => {
    window.shift = 0;
    new PerformanceObserver(list => {
      for (const entry of list.getEntries()) if (!entry.hadRecentInput) window.shift += entry.value;
    }).observe({ type: "layout-shift", buffered: true });
  });
  const response = await page.goto(base);
  assert.match(response.headers()["content-security-policy"], /frame-ancestors 'none'/);
  assert.equal(response.headers()["x-robots-tag"], "noindex");
  await heading(page, "Ganga Express");
  assert.equal(await page.locator(".timetable li").count(), 3);
  const shift = await page.evaluate(() => window.shift);
  assert(shift < 0.1, `the page jumped by ${shift} while loading`);
  return page;
}

async function register(page, name) {
  await heading(page, "Sign in");
  await button(page, "Create an account").click();
  const email = page.getByLabel("Email");
  assert.equal(await page.locator("[aria-invalid=true]").count(), 0);
  await email.fill("not an address");
  await email.press("Tab");
  assert.equal(await email.getAttribute("aria-invalid"), "true");
  await page.getByLabel("Full name").fill(name);
  await page.getByLabel("Email").fill(`${name.split(" ")[0].toLowerCase()}-${unique}@example.com`);
  assert.equal(await email.getAttribute("aria-invalid"), "false");
  await page.getByLabel("Password").fill(password);
  await button(page, "Create account").click();
}

/** Presses for as long as the button asks. */
const hold = (page, action) => button(page, `Hold to ${action}`).click({ delay: 1100 });
const accountMenu = page => page.getByRole("button", { name: /, account menu$/ });

async function goTo(page, code) {
  const field = page.getByRole("combobox", { name: "To", exact: true });
  await field.fill(code);
  await field.press("Enter");
}
async function choose(page, count, action) {
  await page.getByRole("combobox", { name: "Passengers", exact: true }).selectOption(String(count));
  await button(page, action).click();
}
async function nameAll(page, names) {
  for (const [i, name] of names.entries()) {
    const group = page.getByRole("group", { name: `Passenger ${i + 1}` });
    await group.getByLabel("Full name").fill(name);
    await group.getByLabel("Age").fill(String(30 + i));
  }
}

// A drop after commit must trigger a read, never an automatic second POST.
async function interruptOnce(page, action) {
  let calls = 0;
  await page.route(`**/v1/bookings/*/${action}*`, async route => {
    calls++;
    assert.equal((await route.fetch()).status(), 200);
    await route.abort("connectionreset");
  });
  return () => assert.equal(calls, 1);
}

async function main() {
  const browser = await chromium.launch({ executablePath: process.env.CHROME_BIN });
  try {
    const first = await open(browser, 1366);
    await inspect(first, "search");
    const rejected = await first.request.post(base + "/demo/session", { headers: { Origin: "https://unrelated.example", "X-Rail-Demo": "1" } });
    assert.equal(rejected.status(), 403);

    // Commit the hold but drop its answer. Reload, then check the client
    // sends the same key again and recovers exactly one booking.
    const keys = [];
    let sending;
    await first.route("**/v1/holds", async route => {
      keys.push(route.request().headers()["idempotency-key"]);
      if (keys.length !== 1) return route.continue();
      assert.equal((await route.fetch()).status(), 200);
      // Meanwhile the form stays, and its button shows the progress.
      sending = await first.evaluate(() => [!!document.querySelector(".to-progress[data-busy] button:disabled"), document.querySelectorAll(".traveller").length, document.querySelector(".to-progress-note")?.textContent]);
      await route.abort("connectionreset");
    });
    await choose(first, 2, "Choose Ganga Express");
    await button(first, "Sign in or create an account").click();
    await register(first, "Asha Rao");
    await heading(first, "Who is travelling?");
    await inspect(first, "book");
    await nameAll(first, ["Asha Rao", "Dev Rao"]);
    await button(first, "Hold 2 seats for 5 minutes").click();
    await heading(first, "We did not get an answer");
    assert.deepEqual(sending, [true, 2, "Holding your seats"]);
    await inspect(first, "recover");
    await first.reload();
    await button(first, "Check request").click();
    await heading(first, "Pay to confirm your seats");
    assert(keys[0] && keys.length === 2 && keys[0] === keys[1]);
    await first.getByText(/Held for \d:\d\d/).waitFor();
    await inspect(first, "held");
    const oneCheckout = await interruptOnce(first, "checkout");
    await button(first, "Pay ₹1,410").click();
    await heading(first, "You are booked");
    assert.match(await first.locator(".pnr b").innerText(), /^\d{3} \d{3} \d{4}$/);
    await first.getByRole("cell", { name: "Dev Rao" }).waitFor();
    await inspect(first, "ticket");
    oneCheckout();

    await first.getByRole("link", { name: "My trips", exact: true }).click();
    await heading(first, "My trips");
    await first.getByText("Confirmed").waitFor();
    assert.equal(await first.locator(".trips li").count(), 1);
    await inspect(first, "trips");
    await first.context().setOffline(true);
    await first.getByText(/You are offline/).waitFor();
    await first.context().setOffline(false);
    await first.getByText(/You are offline/).waitFor({ state: "hidden" });
    await first.getByRole("link", { name: "New Delhi to Howrah Junction" }).click();
    await button(first, "Cancel this trip").click();
    // It appears once the refund has been read again.
    await button(first, "Keep trip").waitFor();
    assert.equal(await first.evaluate(() => document.activeElement.textContent), "Keep trip");
    await button(first, "Keep trip").click();
    await button(first, "Cancel this trip").click();
    const offer = await first.getByText(/you cannot undo this/).innerText();
    const offered = /You will get (₹[\d,.]+)/.exec(offer)?.[1];
    assert(offered || /No refund is due/.test(offer), offer);
    const oneCancel = await interruptOnce(first, "cancel");
    // A quick press must not cancel anything. It offers another way instead.
    await button(first, "Hold to cancel trip").click();
    await button(first, "Cancel trip without holding").waitFor();
    await heading(first, "You are booked");
    await hold(first, "cancel trip");
    // What comes back depends on how soon the train leaves, so it must match the offer.
    await heading(first, offered ? "Cancelled, refunded" : "Cancelled, no refund due");
    if (offered) await first.getByText(offered, { exact: true }).waitFor();
    oneCancel();
    await first.unroute("**/v1/bookings/*/cancel*");
    console.log("Sign-up, dropped hold, payment and cancellation answers, names, PNR and refund passed.");

    // One passenger takes the evening train's six general seats. Another joins
    // the waitlist on a phone, then receives a freed seat automatically.
    let streamed = false;
    first.on("response", r => { if (r.url().endsWith("/queue/events") && r.status() === 200) streamed = true; });
    await first.getByRole("link", { name: "Find a train", exact: true }).click();
    await choose(first, 6, "Choose Sunset Rajdhani");
    await nameAll(first, ["One Rao", "Two Rao", "Three Rao", "Four Rao", "Five Rao", "Six Rao"]);
    await button(first, "Hold 6 seats for 5 minutes").click();
    await heading(first, "Pay to confirm your seats");
    assert(streamed);
    const second = await open(browser, 390);
    await inspect(second, "search-mobile");
    await button(second, "Join waitlist for Sunset Rajdhani").click();
    await button(second, "Sign in or create an account").click();
    await button(second, "Continue as a guest").click();
    await heading(second, "Join the waitlist");
    await button(second, "Join waitlist").click();
    await second.getByText(/Waiting with ticket/).waitFor();
    // Anyone else now sees that a queue exists.
    const third = await open(browser, 820);
    await third.getByText("People are waiting for seats").waitFor();
    await inspect(third, "search-tablet");
    await button(first, "Release these seats").click();
    await hold(first, "release seats");
    await heading(first, "Cancelled");
    await second.getByText("Held, not paid").waitFor();
    await inspect(second, "trips-mobile");
    await second.getByRole("link", { name: "New Delhi to Howrah Junction" }).click();
    await heading(second, "Add passenger details");
    await nameAll(second, ["Meera Das"]);
    await button(second, "Save passengers").click();
    await button(second, "Pay ₹705").waitFor();
    // The payment settles between the page's two reads, so the first one is stale.
    const booking = /\/v1\/bookings\/[0-9a-f-]{36}$/;
    let stale = false;
    await second.route(booking, async route => {
      const response = await route.fetch();
      if (stale) return route.fulfill({ response });
      stale = true;
      await second.waitForTimeout(1500);
      await route.fulfill({ response, json: { ...await response.json(), state: "HELD", pnr: null } });
    });
    await button(second, "Pay ₹705").click();
    await heading(second, "You are booked");
    assert(stale);
    await second.unroute(booking);
    await inspect(second, "ticket-mobile");
    console.log("Waiting room, waitlist offer and mobile payment passed.");

    // Search controls
    await second.getByRole("link", { name: "Find a train", exact: true }).click();
    await goTo(second, "NDLS");
    await second.getByText("Choose two different stations to see trains.").waitFor();
    assert.equal(await second.locator(".timetable li").count(), 0);
    // Record any moment in which the old results are shown for the new search.
    await second.evaluate(() => {
      window.shown = 0;
      new MutationObserver(() => {
        const busy = document.querySelector(".results-head p")?.textContent !== "Checking seats";
        if (!window.loaded && document.querySelector(".timetable")) window.shown++;
        if (!busy) window.loaded = true;
      }).observe(document.querySelector("#root"), { childList: true, subtree: true, characterData: true });
    });
    await goTo(second, "HWH");
    await heading(second, "Ganga Express");
    assert.equal(await second.evaluate(() => window.shown), 0, "old results shown for a new search");
    assert.equal(await second.locator(".times small").count(), 2);
    const day = new Date(Date.now() + 3 * 86400000).toLocaleDateString("sv-SE", { timeZone: "Asia/Kolkata" });
    await second.getByLabel("Travel date").fill(day);
    await second.getByRole("combobox", { name: "Class", exact: true }).selectOption("3A");
    await second.getByLabel("Tatkal").check();
    await second.getByText(/Tatkal opens .* at 10:00/).first().waitFor();
    assert.equal(await second.getByRole("combobox", { name: "Passengers", exact: true }).locator("option").count(), 4);
    await second.goto(base + "/sign-in?next=//unrelated.example/");
    // A search engine must see the same answer a person does.
    assert.equal((await second.goto(base + "/nowhere")).status(), 404);
    await heading(second, "This page does not exist");
    await inspect(second, "not-found-mobile");
    for (const [from, to] of [["nowhere-zzzz", "howrah-junction-hwh"], ["new-delhi-ndls", "new-delhi-ndls"]]) {
      assert.equal((await second.goto(`${base}/trains/${from}/${to}`)).status(), 404);
      await heading(second, "This page does not exist");
    }
    const route = await second.goto(base + "/trains/new-delhi-ndls/howrah-junction-hwh");
    assert.equal(route.status(), 200);
    assert.match(await route.text(), /<title>New Delhi to Howrah Junction trains \| Railpass<\/title>/);
    await heading(second, "New Delhi to Howrah Junction trains");
    assert.equal(await second.title(), "New Delhi to Howrah Junction trains | Railpass");
    assert.match(await second.locator("link[rel=canonical]").getAttribute("href"), /\/trains\/new-delhi-ndls\/howrah-junction-hwh$/);

    // Scrolling the home page ends at a booking panel that works, and searching leaves the film.
    await second.goto(base);
    await button(second, "Book a train").click();
    await heading(second, "Where to?");
    await second.waitForFunction(() => document.querySelector(".glass").getBoundingClientRect().top < innerHeight / 2);
    await inspect(second, "film-end-mobile");
    // Changing the search keeps the panel, and the field in use, on the screen.
    const kind = second.getByRole("combobox", { name: "Class", exact: true });
    await kind.focus();
    await kind.selectOption("3A");
    await second.waitForURL(/class=3A/);
    assert.ok(await kind.evaluate(field => {
      const { top, bottom } = field.getBoundingClientRect();
      return field === document.activeElement && field.value === "3A" && top > 0 && bottom < innerHeight;
    }));
    await button(second, "Show trains").click();
    await heading(second, "Find a train");
    assert.match(second.url(), /\/search\?from=NDLS/);

    // With no network at all, the page comes from the device.
    await second.evaluate(() => navigator.serviceWorker.ready);
    await second.context().setOffline(true);
    await second.goto(base + "/trips");
    await heading(second, "We cannot reach Railpass");
    await inspect(second, "offline-mobile");
    await second.context().setOffline(false);
    await second.getByRole("link", { name: "Try again" }).click();
    await heading(second, "My trips");
    console.log("Film, missing page and offline page passed.");

    // Saved routes, figures that roll and a search inside my trips.
    await first.getByRole("link", { name: "Find a train", exact: true }).click();
    const heart = button(first, "Save New Delhi to Howrah Junction"), saved = first.getByRole("navigation", { name: "Saved routes" });
    assert.equal(await heart.getAttribute("aria-pressed"), "false");
    await heart.click();
    await saved.getByRole("link", { name: "New Delhi to Howrah Junction" }).waitFor();
    // It must be right from the first moment it shows, not one drawing later.
    await first.addInitScript(() => {
      window.hearts = [];
      const look = () => { const heart = document.querySelector(".heart"); if (heart) window.hearts.push(heart.getAttribute("aria-pressed")); };
      new MutationObserver(look).observe(document, { subtree: true, childList: true, attributes: true, attributeFilter: ["aria-pressed"] });
    });
    await first.reload();
    await heart.waitFor();
    assert.deepEqual(await first.evaluate(() => [...new Set(window.hearts)]), ["true"]);
    const fare = first.locator(".timetable li", { hasText: "Ganga Express" }).locator(".offer b").first();
    await first.getByRole("combobox", { name: "Passengers", exact: true }).selectOption("1");
    const one = await fare.innerText();
    await first.getByRole("combobox", { name: "Passengers", exact: true }).selectOption("2");
    await fare.locator(".rolls").first().waitFor();
    assert.notEqual(await fare.locator(".visually-hidden").textContent(), one);
    await inspect(first, "saved");
    await heart.click();
    await saved.waitFor({ state: "detached" });
    // A browser that refuses to store anything still keeps every route until the page closes.
    await first.evaluate(() => { Storage.prototype.setItem = () => { throw new Error("full"); }; });
    await heart.click();
    await button(first, "Swap stations").click();
    const back = button(first, "Save Howrah Junction to New Delhi");
    await back.click();
    await saved.getByRole("link", { name: "Howrah Junction to New Delhi" }).waitFor();
    assert.equal(await saved.getByRole("link").count(), 2);
    await first.reload();
    await back.waitFor();
    assert.equal(await saved.count(), 0);
    await first.getByRole("link", { name: "My trips", exact: true }).click();
    await first.getByText("Released").or(first.getByText("Cancelled")).first().waitFor();
    const all = await first.locator(".trips li").count();
    assert(all > 1);
    await button(first, "Search these trips").click();
    const box = first.getByRole("textbox", { name: "Search these trips" });
    await first.waitForFunction(() => document.activeElement.getAttribute("aria-label") === "Search these trips");
    await box.fill("ganga");
    assert.equal(await first.locator(".trips li").count(), 1);
    await box.fill("no such place");
    await first.getByText(/No trip here matches/).waitFor();
    await inspect(first, "trips-search");
    await box.press("Escape");
    assert.equal(await first.locator(".trips li").count(), all);
    // An answer that arrives late must not replace a newer one.
    let late, asked = 0;
    await first.route("**/v1/me/trips", async route => {
      if (asked++) return route.continue();
      const answer = await route.fetch(), body = await answer.json();
      await new Promise(done => { late = done; });
      await route.fulfill({ response: answer, json: { ...body, bookings: [], waiting: [] } });
    });
    const refresh = button(first, "Refresh trips"), newer = first.waitForResponse(r => r.url().endsWith("/v1/me/trips"));
    await refresh.click();
    await refresh.click();
    await newer;
    while (!late) await first.waitForTimeout(20);
    const older = first.waitForResponse(r => r.url().endsWith("/v1/me/trips"));
    late();
    await (await older).finished();
    await first.waitForTimeout(200);
    assert.equal(await first.locator(".trips li").count(), all);
    await first.unroute("**/v1/me/trips");
    // The ticket leans while it is dragged and comes back when it is let go.
    await first.getByRole("link", { name: "New Delhi to Howrah Junction" }).first().click();
    const ticket = first.getByRole("article", { name: "Ticket" });
    const place = await ticket.locator("h2").boundingBox();
    await first.mouse.move(place.x + 20, place.y + 10);
    await first.mouse.down();
    await first.mouse.move(place.x + 220, place.y + 60, { steps: 4 });
    assert(await ticket.evaluate(card => Number(card.style.getPropertyValue("--turn-x")) > .1));
    await first.mouse.up();
    assert(await ticket.evaluate(card => Number(card.style.getPropertyValue("--turn-x")) === 0));
    // Pulling my trips down asks the server again.
    const phone = await browser.newContext({ viewport: { width: 390, height: 780 }, hasTouch: true, isMobile: true });
    const pulled = await phone.newPage();
    await pulled.goto(base + "/sign-in?next=/trips");
    await button(pulled, "Continue as a guest").click();
    await pulled.getByText("You have no trips yet.").waitFor();
    const touch = await phone.newCDPSession(pulled);
    const finger = (type, y) => touch.send("Input.dispatchTouchEvent", { type, touchPoints: type === "touchEnd" ? [] : [{ x: 200, y }] });
    const pullBy = async far => {
      await finger("touchStart", 150);
      for (let y = 150; y <= 150 + far; y += 20) await finger("touchMove", y);
      await finger("touchEnd");
    };
    let reads = 0;
    pulled.on("request", r => { if (r.url().endsWith("/v1/me/trips")) reads++; });
    await pullBy(60);
    await pulled.waitForTimeout(300);
    assert.equal(reads, 0, "a short pull must not refresh");
    await pullBy(320);
    await pulled.waitForFunction(() => document.querySelector(".pulls").dataset.pull === "home");
    assert.equal(reads, 1);
    await phone.close();
    console.log("Saved routes, trip search, ticket and pull to refresh passed.");

    // An unanswered request must never be sent under a different sign-in.
    await first.unroute("**/v1/holds");
    let sent = 0;
    await first.route("**/v1/holds", route => { sent++; return route.abort("connectionreset"); });
    await first.getByRole("link", { name: "Find a train", exact: true }).click();
    await choose(first, 1, "Choose Eastern Mail");
    await nameAll(first, ["Asha Rao"]);
    await button(first, "Hold seat for 5 minutes").click();
    await heading(first, "We did not get an answer");
    const token = await first.evaluate(() => sessionStorage.getItem("session"));
    const revoked = await first.request.delete(base + "/v1/session", { headers: { Authorization: "Bearer " + token } });
    assert.equal(revoked.status(), 204);
    await first.reload();
    // Signed out, the page must not reveal whose journey it was.
    await first.getByText(/sent from this tab/).waitFor();
    assert.equal(await first.locator("main").getByText(/Howrah/).count(), 0);
    await button(first, "Sign in").click();
    await button(first, "Continue as a guest").click();
    await heading(first, "Nothing is waiting");
    assert.equal(await first.evaluate(() => sessionStorage.getItem("pending")), null);
    assert.equal(sent, 1);
    // The menu opens from its button, closes with Escape and gives the focus back.
    await accountMenu(first).click();
    assert.equal(await accountMenu(first).getAttribute("aria-expanded"), "true");
    await inspect(first, "menu");
    await first.keyboard.press("Escape");
    await button(first, "Sign out").waitFor({ state: "hidden" });
    assert.match(await first.evaluate(() => document.activeElement.getAttribute("aria-label")), /account menu$/);
    await accountMenu(first).click();
    await button(first, "Sign out").click();
    assert.equal(await first.evaluate(() => sessionStorage.length), 0);
    console.log("Search rules, session isolation and sign-out passed.");

    // Administration needs the operator command line to grant access.
    if (process.env.RAILWAY_BIN) {
      const admin = await open(browser, 1100);
      await admin.getByRole("link", { name: "Sign in", exact: true }).click();
      await register(admin, "Oper Ator");
      await admin.waitForURL(base + "/search");
      await admin.getByRole("link", { name: "My trips", exact: true }).click();
      const account = /account ID is ([0-9a-f-]{36})/.exec(await admin.getByText(/account ID is/).innerText())[1];
      execFileSync(resolve(root, process.env.RAILWAY_BIN), ["grant-admin", `oper-${unique}@example.com`, account]);
      await admin.reload();
      await accountMenu(admin).click();
      await admin.getByRole("link", { name: "Administration" }).click();
      await heading(admin, "Upcoming trains");
      const field = (label, value, index = 0) => admin.getByLabel(label).nth(index).fill(value);
      await field("Train number", "rx9");
      await field("Train name", "River Express");
      for (const [i, code, name, at, km] of [[0, "NDLS", "New Delhi", "07:00", "0"], [1, "HWH", "Howrah Junction", "21:30", "1447"]]) {
        await field("Station code", code, i);
        await field("Station name", name, i);
        await field(/India time/, `${day}T${at}`, i);
        await field("Kilometres", km, i);
      }
      await admin.getByLabel("Seats", { exact: true }).fill("12");
      await button(admin, "Publish train").click();
      await admin.getByText("River Express is published.").waitFor();
      await admin.getByLabel("Base fare").fill("60");
      await button(admin, "Save fare").click();
      await admin.getByText("Sleeper fare saved.").waitFor();
      await inspect(admin, "admin");
      await admin.goto(`${base}/?from=NDLS&to=HWH&date=${day}`);
      // Identical searches share an answer for five seconds, so a new train may need one more try.
      const river = admin.getByRole("heading", { name: "River Express", exact: true });
      for (let i = 0; i < 7; i++) {
        await admin.getByRole("button", { name: /^(Choose|Join waitlist)/ }).first().waitFor();
        if (await river.count()) break;
        await admin.waitForTimeout(1000);
        await admin.reload();
      }
      await river.waitFor();
      assert.equal(await admin.locator(".timetable li").count(), 4);
      await admin.getByRole("link", { name: "My trips", exact: true }).click();
      await button(admin, "Change password").click();
      await admin.getByLabel("Current password").fill(password);
      await admin.getByLabel("New password").fill(`${password} again`);
      await button(admin, "Change password").click();
      await admin.getByText("Every other device is signed out.").waitFor();
      await inspect(admin, "password");
      console.log("Administration and password change passed.");
    }
    assert.deepEqual(errors, []);
    console.log("Every page passed axe and fits its screen.");
  } finally { await browser.close(); }
}

main().catch(error => { console.error(error); process.exitCode = 1; });
