// Verifies GRE-2549 in real Chromium: a Plan the user typed on stays open when the session ends,
// and leaving it loads sign-in as a new document, so a save that still waited is never sent.
// Signing in where a session ended loads a new document too, also at an address with a section.
// Synthetic data only. Run `npm run build` first. Standalone:
// `node test/browser/signed-out.browser.mjs`. Exits 77 when no Chromium is installed.
import { log } from "node:console";
import process from "node:process";
import { chromium } from "playwright-core";
import { fakeCore } from "./coreFixture.mjs";
import { chromiumExecutable, serveDist } from "./harness.mjs";

const NOTE =
  "You were signed out. Copy any text you have not saved before you sign in. What this page shows may be out of date, so after you sign in, check your last change before you repeat it.";
const REFUSED = { type: "about:blank", title: "Unauthorized", status: 401, detail: "refused" };

const SIGNED_IN = {
  user: {
    user_id: "user-1",
    login: "owner",
    display_name: "Owner",
    email: "owner@example.com",
    provider: "email",
    is_admin: true,
    hasPassword: true,
  },
};

const executablePath = chromiumExecutable();
if (!executablePath) {
  log("SKIP chromium: Chrome or Chromium not found; set PLAYWRIGHT_CHROMIUM_EXECUTABLE");
  process.exit(77);
}
const session = { ended: false };
const writes = [];
const base = fakeCore(3);
const server = await serveDist({
  core: (pathname, request) =>
    session.ended && pathname.startsWith("/api/")
      ? { status: 401, body: REFUSED }
      : base(pathname, request),
  // The first save gets no answer, so the ones after it wait for their turn.
  raw: (pathname, request, response) => {
    if (request.method === "GET" || request.method === "HEAD") return false;
    if (pathname === "/auth/login") {
      session.ended = false;
      response
        .writeHead(200, { "content-type": "application/json" })
        .end(JSON.stringify(SIGNED_IN));
      return true;
    }
    writes.push(`${request.method} ${pathname}`);
    return true;
  },
});
const origin = `http://127.0.0.1:${server.address().port}`;
const browser = await chromium.launch({ headless: true, executablePath });
const problems = [];
const expect = (ok, problem) => ok || problems.push(problem);
try {
  const page = await browser.newPage();
  await page.goto(`${origin}/builds/3/plan`, { waitUntil: "load" });
  await page.evaluate(() => (globalThis.oldDocument = true));
  const name = page.getByRole("textbox", { name: "Name", exact: true });
  const customer = page.getByRole("textbox", { name: "Customer" });
  await name.fill("Kept kit");
  await customer.fill("Acme Tools");
  await customer.press("Tab");
  await page.waitForTimeout(300);
  expect(writes.length === 1, `${writes.length} saves were sent before the first was answered`);

  session.ended = true;
  // The Board is another page, so its read is refused there; a tab of this Build is not.
  await page.getByRole("link", { name: "History" }).click();
  await page.getByText(NOTE).waitFor({ timeout: 10_000 });
  await page.getByRole("link", { name: "Plan", exact: true }).click();
  expect((await customer.inputValue()) === "Acme Tools", "the Customer was lost");

  // The user signs in from another tab, and only then leaves this page.
  session.ended = false;
  await page.getByRole("link", { name: "Board" }).click();
  await page.waitForURL(`${origin}/login?next=%2Fboard`, { timeout: 10_000 });
  await page.getByRole("heading", { name: "Sign in" }).waitFor({ timeout: 10_000 });
  await page.waitForTimeout(1_500);
  expect(!(await page.evaluate(() => globalThis.oldDocument)), "the old document was not left");
  expect(writes.length === 1, `writes after leaving: ${writes.join(", ")}`);

  await page.goto(`${origin}/farm`, { waitUntil: "load" });
  await page.getByRole("heading", { name: "Farm", exact: true }).waitFor({ timeout: 10_000 });
  await page.evaluate(() => (globalThis.oldDocument = true));
  session.ended = true;
  await page.evaluate(() => {
    globalThis.history.pushState(null, "", "/settings#printers");
    globalThis.dispatchEvent(new globalThis.PopStateEvent("popstate"));
  });
  await page.waitForURL(`${origin}/login?next=%2Fsettings%23printers`, { timeout: 10_000 });
  await page.getByLabel("Email").fill("owner@example.com");
  await page.getByLabel("Password").fill("a long password");
  await page.getByRole("button", { name: "Sign in" }).click();
  await page.waitForURL(`${origin}/settings#printers`, { timeout: 10_000 });
  await page.getByRole("heading", { name: "Printers", exact: true }).waitFor({ timeout: 10_000 });
  expect(!(await page.evaluate(() => globalThis.oldDocument)), "sign-in kept the old document");
} finally {
  await browser.close();
  server.closeAllConnections();
  server.close();
}
if (problems.length) throw new Error(`chromium signed-out: ${problems.join("; ")}`);
log(
  "PASS chromium signed-out: text kept, sign-in and the page after it loaded afresh, no waiting save sent",
);
