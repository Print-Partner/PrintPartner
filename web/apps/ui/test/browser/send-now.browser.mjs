// Verifies GRE-2551 in real Chromium with a touch screen. A queued file is moved to another
// printer elsewhere while Production still shows the old one. Two quick taps on Send now, at
// either end or on the edge of the button, make the one request that the core refuses: the second
// tap neither sends the file to its new printer nor removes it, whatever lies under the finger by
// then. A finger or a mouse button that is down while the queue is read again, and the row
// changes, does nothing when it is lifted, nor does a second press right after it. Neither does
// the second of two taps when the row moved in between, or a finger that went down on an empty
// place which a button has taken when it is lifted. A tap after that works. Synthetic data only.
// Run `npm run build` first. Standalone:
// `node test/browser/send-now.browser.mjs`. Exits 77 without Chromium.
import { log } from "node:console";
import process from "node:process";
import { chromium } from "playwright-core";
import { fakeCore } from "./coreFixture.mjs";
import { chromiumExecutable, serveDist } from "./harness.mjs";

const QUEUE = "/api/v2/printer-send-queue";
const send = (id, state) => ({
  id,
  filename: `plate-${id}.gcode`,
  printer_id: "micron",
  profile_id: 3,
  state,
  start: false,
  wait_for_idle: false,
  unit_count: 0,
  created_at: "2026-11-05T19:00:00.000Z",
  updated_at: "2026-11-05T19:05:00.000Z",
  error: null,
  upload_job_id: null,
  outcome_unknown: false,
});
const refusal = (code, detail) => ({
  status: 409,
  body: { type: "about:blank", title: "Conflict", status: 409, code, detail },
});

let items;
let writes;
const base = fakeCore(3);
function core(pathname, request) {
  const dispatch = pathname.endsWith("/dispatch");
  if (request.method === "GET" || !pathname.startsWith(QUEUE)) {
    return pathname === QUEUE ? { status: 200, body: { items } } : base(pathname, request);
  }
  writes.push(`${request.method} ${pathname}`);
  // The page sends the printer it shows. Only the first request can name the old one.
  return dispatch && writes.length === 1
    ? refusal("send_moved", "This file moved to another printer, so nothing was sent.")
    : refusal("invalid_state", "The check takes no second request.");
}

/** Production with one file to send and, so that it reads the queue again, one on its way. */
async function open(browser, origin, width, change) {
  const start = change === "stale question";
  items = [send("going", "sending"), { ...send("moving", "queued"), start }];
  writes = [];
  const viewport = { width, height: 940 };
  const context = await browser.newContext({ viewport, hasTouch: true, reducedMotion: "reduce" });
  const page = await context.newPage();
  await page.goto(`${origin}/builds/3/production`, { waitUntil: "load" });
  const row = page.getByRole("group", { name: "Actions for plate-moving.gcode" });
  const button = (name) => row.getByRole("button", { name });
  await button("Send now").waitFor({ timeout: 20_000 });
  await page.evaluate(() => globalThis.document.fonts.ready);
  await button("Send now").scrollIntoViewIfNeeded();
  const cdp = await context.newCDPSession(page);
  const finger = (type, x, y) =>
    cdp.send("Input.dispatchTouchEvent", { type, touchPoints: x === undefined ? [] : [{ x, y }] });
  const down = (x, y) => finger("touchStart", x, y);
  const up = () => finger("touchEnd");
  const move = () => (items = [items[0], { ...items[1], printer_id: "h2d-spare" }]);
  return { page, context, button, down, up, move };
}

/** Two points inside the button, near its ends, as a finger's two taps can be. */
async function ends(button) {
  const { x, y, width, height } = await button.boundingBox();
  const middle = y + height / 2;
  return [
    [x + 6, middle],
    [x + width - 6, middle],
  ];
}

async function doubleTap(browser, origin, width, reversed, edge) {
  const { page, context, button, down, up, move } = await open(browser, origin, width);
  const points = await ends(button("Send now"));
  const [first, second] = reversed ? points.reverse() : points;
  if (edge) {
    const { y, height } = await button("Send now").boundingBox();
    second[1] = edge === "top" ? Math.ceil(y) : Math.floor(y + height);
  }
  move();
  await down(...first);
  await up();
  await page.getByText("so nothing was sent.").waitFor({ timeout: 5_000 });
  await page.waitForTimeout(100);
  await down(...second);
  await up();
  await page.waitForTimeout(400);
  const problems = writes.length === 1 ? [] : [`two taps made ${writes.length}: ${writes}`];
  // A tap that is not part of that one works.
  await page.waitForTimeout(800);
  const [again] = await ends(button("Send now"));
  await down(...again);
  await up();
  await page.waitForTimeout(300);
  if (writes.length !== 2) problems.push("a tap a second later did nothing");
  await context.close();
  return problems;
}

async function tapAcrossRead(browser, origin, width, name, isMouse) {
  const opened = await open(browser, origin, width);
  const { page, context, button, move } = opened;
  const mouse = {
    down: async (x, y) => {
      await page.mouse.move(x, y);
      await page.mouse.down();
    },
    up: () => page.mouse.up(),
  };
  const { down, up } = isMouse ? mouse : opened;
  const [, point] = await ends(button(name));
  const old = await button(name).elementHandle();
  move();
  await down(...point);
  await old.waitForElementState("hidden", { timeout: 5_000 });
  await up();
  await page.waitForTimeout(85);
  await down(...point);
  await up();
  await page.waitForTimeout(400);
  const problems = writes.length ? [`${name} held across a read made ${writes}`] : [];
  await context.close();
  return problems;
}

/** Two taps on one spot. The queue is read again between them, and that moves the buttons. */
async function tapAcrossChange(browser, origin, width, change) {
  const { page, context, button, down, up, move } = await open(browser, origin, width, change);
  const made = [];
  page.on("request", (request) => {
    if (request.method() !== "GET") made.push(`${request.method()} ${request.url()}`);
  });
  /** Holds every request like this one, and says when the first is there. */
  const hold = async (pattern) => {
    let release;
    let arrived;
    const released = new Promise((done) => (release = done));
    const first = new Promise((done) => (arrived = done));
    await page.route(pattern, async (route) => {
      arrived();
      await released;
      await route.continue().catch(() => {});
    });
    return { release, first };
  };
  // The row waits for its printer or its answer until the end, as with a slow core.
  const isQuestion = change === "stale question";
  const slow = await hold(isQuestion ? "**/api/v2/printers" : "**/dispatch");
  const refresh = await hold(`**${QUEUE}`);
  await refresh.first;
  const [, point] = await ends(button("Send now"));
  const old = await button("Send now").elementHandle();
  const top = (await old.boundingBox()).y;
  await down(...point);
  await up();
  if (isQuestion) move();
  // Production lists the newest first.
  else items = [...items, send("added", "queued")];
  refresh.release();
  if (isQuestion) {
    await old.waitForElementState("hidden", { timeout: 5_000 });
    slow.release();
    await page.getByText("This file moved to another printer").waitFor({ timeout: 5_000 });
  } else {
    await page.waitForFunction(
      ([element, before]) => element.getBoundingClientRect().y > before + 20,
      [old, top],
      { timeout: 5_000 },
    );
  }
  await down(...point);
  await up();
  await page.waitForTimeout(400);
  slow.release();
  await context.close();
  // The question asks first, so there the first tap sends nothing either.
  const extra = isQuestion ? made : made.slice(1);
  return extra.length ? [`the second tap made ${extra}`] : [];
}

/** A finger goes down below a button, where there is none. A file added above moves it there. */
async function touchOnEmptyPlace(browser, origin, width, name) {
  const { page, context, button, down, up } = await open(browser, origin, width);
  // High enough for the whole page, so that nothing scrolls.
  await page.setViewportSize({ width, height: 2000 });
  let release;
  let arrived;
  const released = new Promise((done) => (release = done));
  const first = new Promise((done) => (arrived = done));
  await page.route(`**${QUEUE}`, async (route) => {
    arrived();
    await released;
    await route.continue().catch(() => {});
  });
  await first;
  const row = page.getByRole("row").filter({ has: button(name) });
  const { height } = await row.boundingBox();
  const [[x, y]] = await ends(button(name));
  const point = [x, y + height];
  const under = ([left, top]) =>
    globalThis.document.elementFromPoint(left, top)?.closest("button, a")?.textContent ?? null;
  const problems = [];
  const before = await page.evaluate(under, point);
  if (before !== null) problems.push(`${before} was there from the start`);
  await down(...point);
  // As long a name as the other row's, so that both rows are as high.
  items = [...items, send("extra1", "queued")];
  release();
  await page.getByRole("group", { name: "Actions for plate-extra1.gcode" }).waitFor();
  const after = await page.evaluate(under, point);
  if (after !== name) problems.push(`${after} is there now`);
  await up();
  await page.waitForTimeout(400);
  if (writes.length) problems.push(`${name} got a touch that began beside it: ${writes}`);
  await context.close();
  return problems;
}

const executablePath = chromiumExecutable();
if (!executablePath) {
  log("send-now: SKIP, no Chromium found.");
  process.exit(77);
}
const server = await serveDist({ core });
const origin = `http://127.0.0.1:${server.address().port}`;
const browser = await chromium.launch({ executablePath });
try {
  const checks = [];
  for (const width of [900, 960, 1380]) {
    checks.push([`double tap at ${width}`, () => doubleTap(browser, origin, width, false)]);
    checks.push([`double tap back at ${width}`, () => doubleTap(browser, origin, width, true)]);
  }
  for (const width of [960, 1380])
    for (const name of ["Send now", "Remove"])
      for (const isMouse of [false, true])
        checks.push([
          `${name} across a read at ${width}${isMouse ? ", mouse" : ""}`,
          () => tapAcrossRead(browser, origin, width, name, isMouse),
        ]);
  for (const edge of ["top", "bottom"])
    checks.push([
      `double tap on the ${edge} edge`,
      () => doubleTap(browser, origin, 1024, false, edge),
    ]);
  for (const width of [900, 1024])
    for (const change of ["stale question", "file added above"])
      checks.push([
        `double tap across a ${change} at ${width}`,
        () => tapAcrossChange(browser, origin, width, change),
      ]);
  for (const width of [960, 1380])
    for (const name of ["Send now", "Remove"])
      checks.push([
        `${name} under a finger from an empty place at ${width}`,
        () => touchOnEmptyPlace(browser, origin, width, name),
      ]);
  for (const [name, run] of checks) {
    const problems = await run();
    log(`send-now: ${problems.length ? "FAIL" : "ok"} ${name}${problems.map((p) => `; ${p}`)}`);
    if (problems.length) process.exitCode = 1;
  }
} finally {
  await browser.close();
  server.close();
}
