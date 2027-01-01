// Describes trips in words against a local imitation of the AI server. It proves what this
// site does with answers, not how well a model understands. Needs RAILWAY_BIN, an empty
// DATABASE_URL and a built site in web/dist.
const assert = require("node:assert/strict");
const { spawn, execFileSync } = require("node:child_process");
const { readFileSync } = require("node:fs");
const http = require("node:http");
const { chromium } = require("playwright");

const { RAILWAY_BIN: bin, DATABASE_URL: database } = process.env;
assert(bin && database, "set RAILWAY_BIN and DATABASE_URL");
const base = "http://127.0.0.1:18073";
const nothing = { from: null, to: null, day: null, class: null, passengers: null };
let answer = () => nothing, asked = [];

const model = http.createServer(async (request, response) => {
  let body = "";
  for await (const part of request) body += part;
  body = JSON.parse(body);
  assert.equal(request.url, "/v1/chat/completions");
  assert.equal(body.response_format.type, "json_schema");
  const text = body.messages.at(-1).content;
  asked.push(text);
  const content = await answer(text);
  response.statusCode = content ? 200 : 503;
  response.setHeader("content-type", "application/json");
  response.end(JSON.stringify(content ? { choices: [{ message: { content: typeof content === "string" ? content : JSON.stringify(content) } }] } : {}));
});

async function main() {
  await new Promise(done => model.listen(18074, "127.0.0.1", done));
  const env = { ...process.env, BIND_ADDR: "127.0.0.1:18073", WEB_DIR: "web/dist", RUST_LOG: "error", AI_URL: "http://127.0.0.1:18074/v1" };
  execFileSync(bin, ["migrate"], { env });
  execFileSync("psql", [database, "-qv", "ON_ERROR_STOP=1", "-f", "crates/api/web/fixtures.sql"]);
  const api = spawn(bin, [], { env, stdio: ["ignore", "inherit", "inherit"] });
  const browser = await chromium.launch({ executablePath: process.env.CHROME_BIN });
  try {
    for (let i = 0; i < 100 && !(await fetch(base + "/health/ready").then(r => r.ok, () => false)); i++) await new Promise(r => setTimeout(r, 100));
    const page = await browser.newPage({ viewport: { width: 1100, height: 900 } });
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on("pageerror", error => errors.push(error.message));
    await page.goto(base + "/search?from=NDLS&to=HWH");
    const box = page.getByLabel("Describe your trip"), note = page.locator("#ask-note");
    const say = async text => { await box.fill(text); await box.press("Enter"); };
    const field = name => page.getByLabel(name, { exact: true });

    // A sentence fills in every field, and a weekday in it beats the model's reading.
    let release;
    answer = () => new Promise(done => { release = () => done({ from: "Howrah", to: "Delhi", day: "today", class: "3A", passengers: 9 }); });
    await say("Howrah to Delhi on monday, 9 of us in 3AC");
    await note.filter({ hasText: "The AI is reading your trip" }).waitFor();
    // The form stays usable meanwhile, and choices made by hand are kept.
    await page.locator(".switch label", { hasText: "Tatkal" }).click();
    await page.waitForURL(/quota=TATKAL/);
    await page.getByLabel("Class").first().selectOption("2A");
    await page.waitForURL(/class=2A/);
    assert.equal(await box.isEditable(), false, "the sentence changed while it was read");
    release();
    await note.filter({ hasText: "Filled in: from Howrah Junction, to New Delhi" }).waitFor();
    await note.filter({ hasText: "One booking takes up to 4 people." }).waitFor();
    assert.equal(await field("From").inputValue(), "Howrah Junction");
    assert.equal(await field("To").inputValue(), "New Delhi");
    assert.equal(await page.getByLabel("Class").first().inputValue(), "2A");
    assert.match(page.url(), /quota=TATKAL/);
    assert.equal(new Date(await page.getByLabel("Travel date").inputValue()).getUTCDay(), 1);
    await page.evaluate(readFileSync(require.resolve("axe-core/axe.min.js"), "utf8"));
    assert.deepEqual(await page.evaluate(async () => (await axe.run()).violations.map(v => v.id)), []);

    // Unknown places and other subjects change nothing and say so.
    const before = page.url();
    answer = () => ({ ...nothing, to: "Atlantis" });
    await say("take me to Atlantis");
    await note.filter({ hasText: "No station is called “Atlantis”." }).waitFor();
    answer = () => nothing;
    await say("who won the match?");
    await note.filter({ hasText: "That did not sound like a train trip." }).waitFor();
    assert.equal(page.url(), before);

    // A broken, stopped or misbehaving model leaves an ordinary form behind.
    for (const broken of [() => "Sure! Here is a poem", () => null]) {
      answer = broken;
      await say("Howrah to Delhi");
      await page.getByText("The AI is starting or busy.").waitFor();
    }
    await page.getByRole("button", { name: "Show trains" }).click();

    // Limits hold without the page's help.
    const post = body => fetch(base + "/v1/ask", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
    const count = asked.length;
    assert.equal((await post({ text: "x".repeat(301) })).status, 400);
    assert.equal((await post({ text: "x".repeat(9000) })).status, 413);
    answer = () => nothing;
    const codes = [];
    for (let i = 0; i < 10; i++) codes.push((await post({ text: "hello" })).status);
    assert(codes.includes(429), "one visitor has no limit: " + codes);
    assert(asked.length - count < 10);
    await say("Howrah to Delhi");
    await page.getByText("That was a lot of questions.").waitFor();
    assert.deepEqual(errors, []);
    console.log("Describing a trip passed");
  } finally {
    await browser.close();
    api.kill("SIGTERM");
    model.close();
  }
}
main().catch(error => { console.error(error); process.exitCode = 1; });
