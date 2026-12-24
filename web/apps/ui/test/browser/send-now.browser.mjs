// Verifies GRE-2551 in real Chromium with a touch screen. A queued file is moved to another
// printer elsewhere while Production still shows the old one. Two quick taps on Send now, at
// either end or on the edge of the button, make the one request that the core refuses: the second
// tap neither sends the file to its new printer nor removes it, whatever lies under the finger by
// then. A finger or a mouse button that is down while the queue is read again, and the row
// changes, does nothing when it is lifted, nor does a second press right after it. Neither does
// the second of two taps when the row moved in between, or a finger that went down on an empty
// place which a button has taken when it is lifted, also because the browser scrolled the page. Two
// taps anywhere on a file's name do nothing to the button that comes there in between, unless the
// user scrolled to it. A tap just beside a button counts as one on it, as a phone does. A tap after
// that works.
// Also GRE-2556: while the finger that held Start print is still down and the file is being added,
// a second finger on Cancel, on Close or beside the sheet stops the Send. Chromium makes no click
// of that. And GRE-2575: a finger or mouse that slides off Start print ends the hold.
// Synthetic data only. Run `npm run build` first. Standalone:
// `node test/browser/send-now.browser.mjs`, with part of a name to run only those. Exits 77
// without Chromium.
import { Buffer } from "node:buffer";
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
  if (change === "long list") items = [send("older", "queued"), ...items];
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
  const slide = (x, y) => finger("touchMove", x, y);
  const move = () => (items = [items[0], { ...items[1], printer_id: "h2d-spare" }]);
  return { page, context, button, down, slide, up, move };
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

/** Where the two taps go, from the box of Send now. */
const TAPS = {
  "end to end": ({ left, right, middle }) => [
    [left + 6, middle],
    [right - 6, middle],
  ],
  "back to front": ({ left, right, middle }) => [
    [right - 6, middle],
    [left + 6, middle],
  ],
  "to the top edge": ({ left, right, middle, top }) => [
    [left + 6, middle],
    [right - 6, Math.ceil(top)],
  ],
  "to the bottom edge": ({ left, right, middle, bottom }) => [
    [left + 6, middle],
    [right - 6, Math.floor(bottom)],
  ],
  // A phone still gives these to the button.
  "to just above its start": ({ left, middle, top }) => [
    [left + 15, middle],
    [left + 15, top - 4],
  ],
  "to just above its middle": ({ left, middle, top }) => [
    [left + 65, middle],
    [left + 65, top - 4],
  ],
  "both just above": ({ left, top }) => [
    [left + 65, top - 4],
    [left + 65, top - 4],
  ],
  "both just above its start": ({ left, top }) => [
    [left + 15, top - 4],
    [left + 15, top - 4],
  ],
};

async function doubleTap(browser, origin, width, where) {
  const { page, context, button, down, up, move } = await open(browser, origin, width);
  const { x, y, width: across, height } = await button("Send now").boundingBox();
  const box = { left: x, right: x + across, top: y, bottom: y + height, middle: y + height / 2 };
  const [first, second] = TAPS[where](box);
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

/**
 * A finger goes down just below a button near the end of the page. A file further down is removed
 * elsewhere, so the page gets shorter and the browser scrolls it, which moves the button there.
 */
async function touchAcrossScroll(browser, origin, name) {
  const { page, context, button, down, up } = await open(browser, origin, 1380, "long list");
  const problems = [];
  // The list is read again while the finger is down, and not before.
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
  await page.evaluate(() => globalThis.scrollTo(0, globalThis.document.body.scrollHeight));
  const before = await button(name).boundingBox();
  const point = [before.x + 20, before.y + before.height + 30];
  await down(...point);
  items = items.filter(({ id }) => id !== "older");
  release();
  await page.getByText("plate-older.gcode").first().waitFor({ state: "detached" });
  await page.waitForTimeout(100);
  const isUnder = await button(name).evaluate(
    (element, [left, top]) => element.contains(globalThis.document.elementFromPoint(left, top)),
    point,
  );
  if (!isUnder) problems.push("the button did not move under the finger");
  await up();
  await page.waitForTimeout(400);
  if (writes.length) problems.push(`${name} got a touch that began beside it: ${writes}`);
  await context.close();
  return problems;
}

/** What happens elsewhere while the user taps on a file's name at the end of a phone's page. */
const TAPPED_NAMES = {
  // The row gives focus back to its group, which must not scroll the page to it.
  "a focused file moves": {
    list: () => [
      ...Array.from({ length: 15 }, (_, n) => send(`done${n}`, "done")),
      send("going", "sending"),
      send("moving", "queued"),
    ],
    change: () =>
      (items = items.map((item) =>
        item.id === "moving" ? { ...item, printer_id: "h2d-spare" } : item,
      )),
    settled: (page) => page.getByText("Bambu H2D (spare)").first().waitFor({ timeout: 5_000 }),
    /** Puts the page where it would be if the row took focus as the browser does. */
    rehearse: (row) => row.evaluate((group) => group.focus()),
  },
  // The page gets shorter, so the browser scrolls it.
  "the last file is removed": {
    list: () => [send("older", "done"), send("going", "sending"), send("moving", "queued")],
    change: () => (items = items.filter(({ id }) => id !== "older")),
    settled: (page) =>
      page.getByText("plate-older.gcode").first().waitFor({ state: "detached", timeout: 5_000 }),
  },
};

/** Two taps on a name, `apart` from each other, and another file's buttons come there in between. */
async function tapOnName(browser, origin, name, what, apart) {
  const { list, change, settled, rehearse } = TAPPED_NAMES[what];
  const problems = [];
  let point;
  for (const isRehearsal of [true, false]) {
    const { page, context, button, down, up } = await open(browser, origin, 390);
    items = list();
    await page.reload({ waitUntil: "load" });
    await button("Send now").waitFor({ timeout: 20_000 });
    await button("Send now").focus();
    await page.evaluate(() => globalThis.scrollTo(0, globalThis.document.body.scrollHeight));
    if (isRehearsal) {
      if (rehearse)
        await rehearse(page.getByRole("group", { name: "Actions for plate-moving.gcode" }));
      else {
        change();
        await settled(page);
      }
      await page.waitForTimeout(100);
      const { x, y, height } = await button(name).boundingBox();
      point = [x + 20, y + height / 2];
    } else {
      const second = [point[0] + apart, point[1]];
      const isOnName = await page.evaluate(
        ([one, other]) => {
          const [on, too] = [one, other].map((at) => globalThis.document.elementFromPoint(...at));
          return on === too && !on?.closest("button, a");
        },
        [point, second],
      );
      if (!isOnName) problems.push("the taps were not both on one name");
      const scrolled = () => page.evaluate(() => globalThis.scrollY);
      const before = await scrolled();
      await down(...point);
      change();
      await settled(page);
      await up();
      await page.waitForTimeout(100);
      if (rehearse && (await scrolled()) !== before) problems.push("the page scrolled by itself");
      await down(...second);
      await up();
      await page.waitForTimeout(400);
      if (writes.length) problems.push(`the second tap made ${writes}`);
    }
    await context.close();
  }
  return problems;
}

/** A tap on a file's name, a wheel that brings Send now under it, and at once a tap on that. */
async function tapAfterWheel(browser, origin) {
  const { page, context, button, down, up } = await open(browser, origin, 390);
  items = TAPPED_NAMES["the last file is removed"].list();
  await page.reload({ waitUntil: "load" });
  await button("Send now").waitFor({ timeout: 20_000 });
  const name = page.getByText("plate-older.gcode").first();
  await name.evaluate((text) => text.scrollIntoView({ block: "center" }));
  const from = await name.boundingBox();
  const to = await button("Send now").boundingBox();
  const point = [to.x + 20, from.y + from.height / 2];
  await page.mouse.move(...point);
  await down(...point);
  await up();
  await page.mouse.wheel(0, to.y + to.height / 2 - point[1]);
  await page.waitForFunction(
    (at) =>
      globalThis.document.elementFromPoint(...at)?.closest("button")?.textContent === "Send now",
    point,
    { timeout: 600 },
  );
  await down(...point);
  await up();
  await page.waitForTimeout(400);
  await context.close();
  return writes.length === 1 ? [] : [`the tap after the wheel made ${writes.length} requests`];
}

const IDLE_PRINTER = {
  id: "micron",
  name: "Micron",
  model: "Voron Micron",
  integration: { id: "h", kind: "moonraker", connection: "micron-machine" },
  state: { execution: "idle", bed_clear: "clear", display: "ready" },
  reason: null,
  last_heard_at: null,
  progress_percent: null,
  loaded_filaments: [],
};
const NO_UNITS = {
  file: "read",
  unit_count: 0,
  parts: [],
  unmatched: [],
  binding: "0".repeat(64),
};

const SECOND_FINGERS = [
  "Cancel",
  "Close",
  "beside the sheet",
  "from beside the sheet onto it",
  "Cancel during the hold",
  "Cancel during a hold right after Send",
];

/**
 * Start print is held until Add goes out, and a second finger stops it there. One that slides from
 * beside the sheet onto it does not, and one that comes during the hold ends that.
 */
async function stopWithSecondFinger(browser, origin, width, what, isFirstUpFirst) {
  const isSlide = what === "from beside the sheet onto it";
  const isAtOnce = what === "Cancel during a hold right after Send";
  const isDuringHold = isAtOnce || what === "Cancel during the hold";
  const { page, context } = await open(browser, origin, width);
  const answers = (path, body) =>
    page.route(`**${path}`, (route) => route.fulfill({ status: 200, json: body }));
  await answers("/api/v2/printers", { printers: [IDLE_PRINTER] });
  await answers(`${QUEUE}/checkoff-preview`, NO_UNITS);
  let answerAdd;
  let added = 0;
  await page.route(`**${QUEUE}`, (route) => {
    if (route.request().method() === "GET") return route.fallback();
    added += 1;
    const item = { ...send("added", "queued"), start: true };
    answerAdd = () => route.fulfill({ status: 200, json: { item } });
  });
  // Kept here and not in `writes`, as these run side by side.
  let dispatched = 0;
  await page.route(`**${QUEUE}/*/dispatch`, (route) => {
    dispatched += 1;
    return route.fulfill({
      status: 409,
      json: refusal("invalid_state", "The check sends nothing.").body,
    });
  });
  await page.reload({ waitUntil: "load" });
  await page.getByRole("button", { name: "Send a file" }).first().click();
  const file = { name: "plate.gcode", mimeType: "text/plain", buffer: Buffer.from("G28") };
  await page.getByLabel("Sliced file").setInputFiles(file);
  await page.getByLabel("Printer", { exact: true }).selectOption("micron");
  await page.getByRole("radio", { name: "Upload and start print" }).check();
  await page.waitForTimeout(900);
  const cdp = await context.newCDPSession(page);
  const sendButton = page.getByRole("button", { name: "Send", exact: true });
  const sendBox = await sendButton.boundingBox();
  await sendButton.click();
  await page.waitForTimeout(isAtOnce ? 100 : 900);

  const touch = (type, ...touchPoints) =>
    cdp.send("Input.dispatchTouchEvent", { type, touchPoints });
  const middleOf = async (name) => {
    const { x, y, width, height } = await page.getByRole("button", { name }).boundingBox();
    return { x: x + width / 2, y: y + height / 2 };
  };
  const first = { id: 1, ...(await middleOf("Start print")) };
  await touch("touchStart", first);
  if (isDuringHold) await page.waitForTimeout(300);
  else await page.getByText(/^Adding the file/).waitFor({ timeout: 5000 });
  await page.waitForTimeout(100);
  const isBeside = what.includes("beside the sheet");
  const button = isDuringHold ? "Cancel" : what;
  const second = { id: 2, ...(isBeside ? { x: 5, y: 5 } : await middleOf(button)) };
  if (isAtOnce) {
    // The part of Cancel nearest to where Send was, so that it counts as a double tap of that.
    const box = await page.getByRole("button", { name: button }).boundingBox();
    const near = (at, from, size) => Math.min(Math.max(at, from + 3), from + size - 3);
    second.x = near(sendBox.x + sendBox.width / 2, box.x, box.width);
    second.y = near(sendBox.y + sendBox.height / 2, box.y, box.height);
  }
  await touch("touchStart", first, second);
  if (isSlide) {
    const sheet = await page.getByRole("dialog").boundingBox();
    Object.assign(second, { x: sheet.x + sheet.width / 2, y: sheet.y + sheet.height / 2 });
    await touch("touchMove", first, second);
  }
  // A touchEnd names the fingers that are let go, and all of them when it names none.
  await touch("touchEnd", isFirstUpFirst ? first : second);
  if (isDuringHold) await page.waitForTimeout(1000);
  await touch("touchEnd");
  await page.waitForTimeout(200);
  const problems = [];
  const which = `${what}, ${isFirstUpFirst ? "first" : "second"} finger up first`;
  const isOpen = (await page.getByRole("dialog").count()) > 0;
  if (isDuringHold) {
    if (added) problems.push(`${which}: the print started`);
    await context.close();
    return problems;
  }
  if (isSlide) {
    if (!isOpen) problems.push(`${which}: the sheet closed`);
    await answerAdd();
    await page.waitForTimeout(300);
    if (dispatched !== 1) problems.push(`${which}: it was sent ${dispatched} times`);
    await context.close();
    return problems;
  }
  if (isOpen) problems.push(`${which}: the sheet stayed open`);
  await answerAdd();
  await page.waitForTimeout(300);
  if (dispatched) problems.push(`${which}: it went to the printer`);
  await context.close();
  return problems;
}

/** A press that slides from Start print to Cancel starts nothing. One that stays starts it once. */
async function slideOffHold(browser, origin, width, isMouse) {
  const problems = [];
  for (const isOff of [true, false]) {
    const opened = await open(browser, origin, width, "stale question");
    const { page, context, button } = opened;
    await button("Send now").click();
    const start = page.getByRole("button", { name: "Start print" });
    await start.waitFor({ timeout: 5_000 });
    await page.waitForTimeout(900);
    const middleOf = async (at) => {
      const { x, y, width, height } = await at.boundingBox();
      return [x + width / 2, y + height / 2];
    };
    const from = await middleOf(start);
    const [x, y] = isOff
      ? await middleOf(page.getByRole("button", { name: "Cancel" }))
      : [from[0] + 6, from[1] + 4];
    if (isMouse) {
      await page.mouse.move(...from);
      await page.mouse.down();
    } else await opened.down(...from);
    await page.waitForTimeout(200);
    const holding = page.locator("[data-holding]");
    if ((await holding.count()) !== 1) problems.push("the hold did not start");
    if (isMouse) await page.mouse.move(x, y, { steps: 5 });
    else await opened.slide(x, y);
    await page.waitForTimeout(1000);
    if (isMouse) await page.mouse.up();
    else await opened.up();
    await page.waitForTimeout(200);
    const wanted = isOff ? 0 : 1;
    if (writes.length !== wanted)
      problems.push(`a hold that ${isOff ? "left the button" : "stayed"} made ${writes.length}`);
    await context.close();
  }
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
    for (const where of ["end to end", "back to front"])
      checks.push([
        `double tap ${where} at ${width}`,
        () => doubleTap(browser, origin, width, where),
      ]);
  }
  for (const width of [960, 1380])
    for (const name of ["Send now", "Remove"])
      for (const isMouse of [false, true])
        checks.push([
          `${name} across a read at ${width}${isMouse ? ", mouse" : ""}`,
          () => tapAcrossRead(browser, origin, width, name, isMouse),
        ]);
  for (const where of ["to the top edge", "to the bottom edge"])
    checks.push([`double tap ${where}`, () => doubleTap(browser, origin, 1024, where)]);
  for (const width of [900, 1024])
    for (const where of Object.keys(TAPS).filter((name) => name.includes("just above")))
      checks.push([
        `double tap ${where} at ${width}`,
        () => doubleTap(browser, origin, width, where),
      ]);
  for (const name of ["Send now", "Remove"])
    checks.push([
      `${name} scrolled by the browser to a finger`,
      () => touchAcrossScroll(browser, origin, name),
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
  for (const what of Object.keys(TAPPED_NAMES))
    for (const name of ["Send now", "Remove"])
      for (const apart of [0, 26])
        checks.push([
          `${name} under a tapped name as ${what}, ${apart} px apart`,
          () => tapOnName(browser, origin, name, what, apart),
        ]);
  checks.push(["Send now that a wheel brought to a tap", () => tapAfterWheel(browser, origin)]);
  for (const width of [390, 1280])
    checks.push([
      `second finger stops a Send at ${width}`,
      async () => {
        const runs = SECOND_FINGERS.flatMap((what) =>
          [false, true].map((isFirstUpFirst) =>
            stopWithSecondFinger(browser, origin, width, what, isFirstUpFirst),
          ),
        );
        return (await Promise.all(runs)).flat();
      },
    ]);
  for (const width of [390, 1280])
    for (const isMouse of [false, true])
      checks.push([
        `hold that slides off at ${width}${isMouse ? ", mouse" : ""}`,
        () => slideOffHold(browser, origin, width, isMouse),
      ]);
  const wanted = process.argv[2] ?? "";
  for (const [name, run] of checks.filter(([name]) => name.includes(wanted))) {
    const problems = await run();
    log(`send-now: ${problems.length ? "FAIL" : "ok"} ${name}${problems.map((p) => `; ${p}`)}`);
    if (problems.length) process.exitCode = 1;
  }
} finally {
  await browser.close();
  server.close();
}
