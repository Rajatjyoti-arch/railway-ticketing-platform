// Exercises the card flow against a local imitation of Stripe's server and script.
// It proves this site's behaviour, not Stripe's. Needs RAILWAY_BIN, an empty
// DATABASE_URL and a built site in web/dist.
const assert = require("node:assert/strict");
const { spawn, execFileSync } = require("node:child_process");
const { readFileSync } = require("node:fs");
const http = require("node:http");
const { chromium } = require("playwright");

const { RAILWAY_BIN: bin, DATABASE_URL: database, SHOTS: shots } = process.env;
assert(bin && database, "set RAILWAY_BIN and DATABASE_URL");
const base = "http://127.0.0.1:18063";
const intents = new Map();
const button = (page, name) => page.getByRole("button", { name, exact: true });
const heading = (page, name) => page.getByRole("heading", { name, exact: true }).waitFor();

const stripe = http.createServer(async (request, response) => {
  let body = "";
  for await (const part of request) body += part;
  const form = new URLSearchParams(body);
  const [, , , id, action] = new URL(request.url, base).pathname.split("/");
  let intent = intents.get(id);
  if (!id) {
    const key = request.headers["idempotency-key"];
    intent = [...intents.values()].find(i => i.key === key);
    if (!intent) {
      const next = `pi_${intents.size + 1}`;
      intent = { key, id: next, status: "requires_payment_method", amount: Number(form.get("amount")), currency: "inr", client_secret: `${next}_secret_x`, latest_charge: null };
      intents.set(next, intent);
    }
  } else if (action === "capture") {
    assert.equal(intent.status, "requires_capture");
    Object.assign(intent, { status: "succeeded", amount_received: intent.amount, latest_charge: { amount_refunded: 0 } });
  } else if (action === "cancel") intent.status = "canceled";
  response.setHeader("content-type", "application/json");
  response.end(JSON.stringify(intent));
});

// Stands in for the script at js.stripe.com.
const script = `window.Stripe = key => ({
  elements: ({ clientSecret }) => ({ clientSecret, create: () => { let field; const ready = []; return {
    on: (event, run) => { if (event === "ready") ready.push(run); },
    mount: node => { field = Object.assign(document.createElement("input"), { ariaLabel: "Card number" }); node.append(field); setTimeout(() => ready.forEach(run => run())); },
    destroy: () => field.remove() }; } }),
  confirmPayment: async ({ elements }) => window.approveCard(elements.clientSecret, document.querySelector("[aria-label='Card number']").value)
});`;

async function main() {
  await new Promise(done => stripe.listen(18064, "127.0.0.1", done));
  const env = { ...process.env, BIND_ADDR: "127.0.0.1:18063", WEB_DIR: "web/dist", RUST_LOG: "warn", PAYMENT_PROVIDER: "stripe",
    STRIPE_SECRET_KEY: "sk_test_x", STRIPE_PUBLISHABLE_KEY: "pk_test_x", STRIPE_WEBHOOK_SECRET: "whsec_x", STRIPE_API_BASE: "http://127.0.0.1:18064" };
  execFileSync(bin, ["migrate"], { env });
  execFileSync("psql", [database, "-qv", "ON_ERROR_STOP=1", "-f", "crates/api/web/fixtures.sql"]);
  const api = spawn(bin, [], { env, stdio: ["ignore", "inherit", "inherit"] });
  const browser = await chromium.launch({ executablePath: process.env.CHROME_BIN });
  try {
    for (let i = 0; i < 100 && !(await fetch(base + "/health/ready").then(r => r.ok, () => false)); i++) await new Promise(r => setTimeout(r, 100));
    const page = await browser.newPage({ viewport: { width: 1100, height: 900 } });
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on("pageerror", e => errors.push(e.message));
    page.on("console", m => { if (/Content Security Policy/.test(m.text())) errors.push(m.text()); });
    let blocked = true;
    await page.route("https://js.stripe.com/**", route => blocked ? route.abort() : route.fulfill({ contentType: "text/javascript", body: script }));
    await page.exposeFunction("approveCard", (secret, card) => {
      const intent = [...intents.values()].find(i => i.client_secret === secret);
      if (card === "declined") return { error: { message: "Your card was declined." } };
      if (card === "bank refused") { intent.status = "requires_payment_method"; return { error: { message: "Your bank did not approve this payment." } }; }
      intent.status = "requires_capture";
      return {};
    });
    const policy = (await page.goto(base)).headers()["content-security-policy"];
    assert(policy.includes("script-src 'self' https://js.stripe.com") && !policy.includes("unsafe"));

    const book = async () => {
      await page.getByRole("link", { name: "Find a train", exact: true }).click();
      await button(page, "Choose Ganga Express").click();
      await page.waitForURL("**/book");
      if (await button(page, "Sign in or create an account").isVisible()) {
        await button(page, "Sign in or create an account").click();
        await button(page, "Create an account").click();
        await page.getByLabel("Full name").fill("Asha Rao");
        await page.getByLabel("Email").fill("asha@example.com");
        await page.getByLabel("Password").fill("a long test phrase");
        await button(page, "Create account").click();
      }
      await heading(page, "Who is travelling?");
      await page.getByLabel("Full name").fill("Asha Rao");
      await page.getByLabel("Age").fill("31");
      await button(page, "Hold seat for 5 minutes").click();
      await heading(page, "Pay to confirm your seats");
    };
    await book();
    await button(page, "Continue to payment").click();
    await page.getByText(/card form could not load/).waitFor();
    blocked = false;
    await button(page, "Load card form again").click();
    const pay = async card => { await page.getByLabel("Card number").fill(card); await button(page, "Pay ₹705").click(); };
    await pay("declined");
    await page.getByText("Your card was declined.").waitFor();
    await pay("bank refused");
    await page.getByText("Your bank did not approve this payment.").waitFor();
    // Reloading keeps the hold and resumes the same payment.
    await page.reload();
    await button(page, "Continue to payment").click();
    await page.getByLabel("Card number").waitFor();
    await page.evaluate(readFileSync(require.resolve("axe-core/axe.min.js"), "utf8"));
    assert.deepEqual(await page.evaluate(async () => (await axe.run()).violations.map(v => v.id)), []);
    if (shots) await page.screenshot({ path: `${shots}/card.png`, fullPage: true });
    await pay("good");
    await heading(page, "You are booked");
    assert.deepEqual([...intents.values()].map(i => i.status), ["succeeded"]);

    // Releasing the seats withdraws a payment the customer left open.
    await book();
    await button(page, "Continue to payment").click();
    await page.getByLabel("Card number").waitFor();
    await button(page, "Release these seats").click();
    await button(page, "Hold to release seats").click({ delay: 1100 });
    await page.getByRole("heading", { name: /^Cancelled/ }).waitFor();
    for (let i = 0; i < 100 && intents.get("pi_2").status !== "canceled"; i++) await new Promise(r => setTimeout(r, 200));
    assert.equal(intents.get("pi_2").status, "canceled");
    assert.deepEqual(errors, []);
    console.log("Card form failure, declines, reload, approval and withdrawal passed.");
  } catch (error) {
    const open = browser.contexts()[0]?.pages()[0];
    if (open) console.error(open.url(), (await open.locator("main").innerText()).slice(0, 600));
    throw error;
  } finally { await browser.close(); api.kill(); stripe.close(); }
}

main().catch(error => { console.error(error); process.exitCode = 1; });
