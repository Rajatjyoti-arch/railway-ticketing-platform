// Sign-up, confirmation, tickets and password reset, read from a local mailbox.
// Needs RAILWAY_BIN and an empty DATABASE_URL. Run from the repository root.
const assert = require("node:assert/strict");
const net = require("node:net");
const { spawn } = require("node:child_process");
const { readFileSync } = require("node:fs");
const { chromium } = require("playwright");

const { RAILWAY_BIN: bin, DATABASE_URL: database, SHOTS: shots } = process.env;
assert(bin && database, "set RAILWAY_BIN and DATABASE_URL");
const base = "http://127.0.0.1:18065";
const inbox = [];
// Just enough of a mail server to keep each message.
const mail = net.createServer(socket => {
  let text = "", message = null;
  socket.on("error", () => {});
  socket.write("220 test\r\n");
  socket.on("data", data => {
    text += data;
    for (let end; (end = text.indexOf("\r\n")) >= 0;) {
      const line = text.slice(0, end);
      text = text.slice(end + 2);
      if (message !== null) {
        if (line !== ".") { message += `${line}\n`; continue; }
        inbox.push(Buffer.from(message.replace(/=\n/g, "").replace(/=([0-9A-F]{2})/g, (_, hex) => String.fromCharCode(parseInt(hex, 16))), "latin1").toString());
        message = null;
        socket.write("250 kept\r\n");
      } else if (/^DATA/.test(line)) { message = ""; socket.write("354 go\r\n"); }
      else if (/^QUIT/.test(line)) socket.end("221 bye\r\n");
      else socket.write("250 ok\r\n");
    }
  });
});
const received = async subject => {
  for (let i = 0; i < 80; i++) {
    const at = inbox.findIndex(m => m.includes(subject));
    if (at >= 0) return inbox.splice(at, 1)[0];
    await new Promise(done => setTimeout(done, 100));
  }
  throw new Error(`no email: ${subject}`);
};
const link = (message, page) => new RegExp(`http://127\\.0\\.0\\.1:18065/${page}#[0-9a-f]{64}`).exec(message)[0];

async function main() {
  await new Promise(done => mail.listen(18066, "127.0.0.1", done));
  const server = spawn(bin, ["demo"], { stdio: "inherit", env: { ...process.env, BIND_ADDR: "127.0.0.1:18065", RUST_LOG: "warn",
    SMTP_URL: "smtp://127.0.0.1:18066", MAIL_FROM: "Railpass <tickets@example.com>", PUBLIC_URL: base } });
  const browser = await chromium.launch(process.env.CHROME_BIN ? { executablePath: process.env.CHROME_BIN } : {});
  try {
    for (let i = 0; !(await fetch(`${base}/health/ready`).catch(() => null))?.ok; i++) {
      assert(i < 100, "server did not start");
      await new Promise(done => setTimeout(done, 200));
    }
    const context = await browser.newContext({ viewport: { width: 1000, height: 900 } });
    const page = await context.newPage();
    page.setDefaultTimeout(9000);
    const button = name => page.getByRole("button", { name, exact: true });
    const heading = name => page.getByRole("heading", { name, exact: true }).waitFor();
    const inspect = async name => {
      await page.evaluate(readFileSync(require.resolve("axe-core/axe.min.js"), "utf8"));
      const problems = await page.evaluate(async () => (await axe.run()).violations.map(v => [v.id, v.nodes.map(n => n.failureSummary)]));
      assert.deepEqual(problems, [], name);
      if (shots) await page.screenshot({ path: `${shots}/${name}.png`, fullPage: true });
    };
    await page.goto(base);
    await button("Choose Sunset Rajdhani").click();
    await button("Sign in or create an account").click();
    await button("Create an account").click();
    await page.getByLabel("Full name").fill("Asha Rao");
    await page.getByLabel("Email").fill("asha@example.com");
    await page.getByLabel("Password").fill("a long test phrase");
    await button("Create account").click();
    await heading("Check your email");
    await inspect("sign-up-sent");
    // Sign-up sends a link instead of signing in, so the answer reveals no accounts.
    // Signing in before the address is confirmed shows the reminder to confirm it.
    await button("Back to sign in").click();
    await page.getByLabel("Email").fill("asha@example.com");
    await page.getByLabel("Password").fill("a long test phrase");
    await button("Sign in").click();
    await heading("Confirm your email first");
    await inspect("email-first");
    // The link opens in another tab, as it does from a mail app.
    const other = await context.newPage();
    await other.goto(link(await received("Confirm your email address"), "confirm-email"));
    await other.getByRole("button", { name: "Confirm email address" }).click();
    await other.getByRole("heading", { name: "Your email is confirmed" }).waitFor();
    await other.close();
    await button("I have confirmed it").click();
    await page.getByLabel("Full name").fill("Asha Rao");
    await page.getByLabel("Age").fill("31");
    await button("Hold seat for 5 minutes").click();
    await button("Pay ₹705").click();
    await heading("You are booked");
    const pnr = (await page.locator(".pnr b").innerText()).replaceAll(" ", "");
    const ticket = await received("Your ticket, New Delhi to Howrah Junction");
    assert(ticket.includes(`PNR ${pnr}`) && ticket.includes("Not valid for travel"));
    if (shots) {
      const letter = await context.newPage();
      await letter.setContent(ticket.slice(ticket.indexOf("<!doctype")));
      await letter.screenshot({ path: `${shots}/letter.png`, fullPage: true });
      await letter.close();
    }
    await button("Asha, account menu").click();
    await button("Sign out").click();
    await page.getByRole("link", { name: "Sign in", exact: true }).click();
    await page.getByRole("link", { name: "Forgot your password?" }).click();
    await heading("Reset your password");
    await inspect("forgot-password");
    await page.getByLabel("Email").fill("asha@example.com");
    await button("Send link").click();
    await heading("Check your email");
    const reset = link(await received("Choose a new password"), "new-password");
    await page.goto(reset);
    await inspect("new-password");
    await page.getByLabel("New password").fill("another long phrase");
    await button("Save password").click();
    await heading("My trips");
    await page.getByText("Confirmed").waitFor();
    await page.goto(reset.replace("#", "?again#"));
    await page.getByLabel("New password").fill("a third long phrase");
    await button("Save password").click();
    await heading("This link no longer works");
    await inspect("link-expired");
    console.log("Confirmed address, emailed ticket and one-time password reset passed.");
  } finally {
    await browser.close();
    server.kill();
    mail.close();
  }
}
main().catch(error => { console.error(error); process.exit(1); });
