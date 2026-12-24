// Verifies GRE-1020 in real Chromium. At 1440x900 and 390x844 the Farm Send queue has no
// horizontal overflow; Shift+Down selects a range, the Move to printer picker keeps a blocked
// printer focusable with its reason, a bulk move announces moved and skipped counts, Alt+Down
// from the clicked checkbox reorders and focus follows the row, focus returns to a row after
// the move (GRE-2237), and axe finds no WCAG 2.2 AA violation with a selection
// and with the picker open. The Enter or double click that closes the picker never presses the
// page behind it, and a double click on Create never follows the link its answer puts there
// (GRE-2501). A press held on Undo while another change replaces the one it named undoes
// nothing, and an emptied queue still offers Undo (GRE-2545). Synthetic data only. Run
// `npm run build` first. Standalone: `node test/browser/queue-move.browser.mjs [screenshot-dir]`.
// Exits 77 without Chromium.
import { log } from "node:console";
import path from "node:path";
import process from "node:process";
import { chromium } from "playwright-core";
import { fakeCore } from "./coreFixture.mjs";
import {
  axeViolations,
  chromiumExecutable,
  pageOverflow as overflow,
  serveDist,
} from "./harness.mjs";

const SHOTS = process.argv[2];
const QUEUE = "/api/v2/printer-send-queue";

const send = (id, printer, state = "queued") => ({
  id,
  filename: `plate-${id}.gcode`,
  printer_id: printer,
  profile_id: 3,
  state,
  start: false,
  wait_for_idle: false,
  unit_count: 0,
  created_at: "2026-12-11T13:00:00.000Z",
  updated_at: "2026-12-11T13:00:00.000Z",
  error: null,
  upload_job_id: null,
  outcome_unknown: false,
});

// Micron and Trident share a profile; every other printer has its own bed.
const SAME = new Set(["micron", "trident"]);
const config = (id) => ({
  id,
  name: id,
  model: SAME.has(id) ? "Core One" : `Model ${id}`,
  integration_id: null,
  bed_width_mm: 250,
  bed_depth_mm: SAME.has(id) ? 220 : 300,
  bed_height_mm: 270,
  margin_mm: 5,
  max_filament_slots: 1,
});

function core() {
  const base = fakeCore(3);
  let version = 3;
  let items = [
    ...["q1", "q2", "q3", "q4"].map((id) => send(id, "micron")),
    send("q5", "micron", "done"),
  ];
  const history = [];
  let tokens = 0;
  // Every change has its own token, as in the core.
  const token = () => (history.push({ items, version }), `tok-${(tokens += 1)}`);
  return (pathname, request) => {
    if (request.method === "POST" && pathname === `${QUEUE}/undo`) {
      ({ items } = history.pop());
      version += 1;
      return { status: 200, body: { items, version } };
    }
    const again = /\/items\/([^/]+)\/requeue$/.exec(pathname);
    if (request.method === "POST" && again) {
      const undoToken = token();
      const item = {
        ...items.find((i) => i.id === again[1]),
        id: `again-${undoToken}`,
        state: "queued",
      };
      items = [...items, item];
      version += 1;
      return { status: 200, body: { item, version, undo_token: undoToken } };
    }
    if (request.method === "POST" && pathname === `${QUEUE}/move`) {
      const undoToken = token();
      const [first] = items;
      items = [...items.slice(1), { ...first, printer_id: "trident" }];
      version += 1;
      const moved = [items.at(-1)];
      return {
        status: 200,
        body: {
          moved,
          skipped: [{ id: "q2", reason: "profile_mismatch" }],
          version,
          undo_token: undoToken,
        },
      };
    }
    const reorder = /\/items\/([^/]+)\/position$/.exec(pathname);
    if (request.method === "POST" && reorder) {
      const undoToken = token();
      const at = items.findIndex((item) => item.id === reorder[1]);
      const item = items[at];
      items = [...items.slice(0, at), items[at + 1], item, ...items.slice(at + 2)];
      version += 1;
      return { status: 200, body: { item, version, undo_token: undoToken } };
    }
    if (pathname === QUEUE) return { status: 200, body: { items, version } };
    if (pathname === "/api/v2/schedule")
      return { status: 200, body: { generated_at: "2026-12-11T13:00:00Z", printers: [] } };
    const one = /^\/api\/v2\/printers\/([^/]+)$/.exec(pathname);
    if (one) return { status: 200, body: config(one[1]) };
    return base(pathname, request);
  };
}

// Each viewport starts from the same queue.
let current = core();

/**
 * Playwright scrolls each button to the same place on a phone, so the next one lies where the last
 * was pressed. Nobody scrolls there within a double click, which would do nothing.
 */
const outwaitDoubleClick = (page) => page.waitForTimeout(900);

async function doubleClickAndFocus(page, grid, undo, problems) {
  let requeues = 0;
  page.on("request", (request) => {
    if (request.method() === "POST" && request.url().endsWith("/requeue")) requeues += 1;
  });
  const settle = async () => {
    await page.waitForTimeout(500);
    return requeues;
  };
  const requeue = grid.getByRole("button", { name: "Re-queue: plate-q5.gcode" });
  await outwaitDoubleClick(page);
  await requeue.click();
  await undo.waitFor({ timeout: 10_000 });
  await requeue.dblclick({ delay: 100 });
  if ((await settle()) !== 2) problems.push(`one double click sent ${requeues - 1} re-queues`);
  await requeue.click();
  if ((await settle()) !== 3) problems.push("a separate click after a double click sent nothing");
  await requeue.focus();
  for (let n = 0; n < 6; n += 1) {
    await page.keyboard.down("Enter");
    await page.waitForTimeout(100);
  }
  await page.keyboard.up("Enter");
  if ((await settle()) !== 4) problems.push(`one held Enter sent ${requeues - 3} re-queues`);
  await undo.press("Enter");
  await page
    .waitForFunction(() => globalThis.document.activeElement?.tagName === "TR", null, {
      timeout: 10_000,
    })
    .catch(() => problems.push("Enter on Undo left focus off the queue rows"));
}

async function check(browser, origin, viewport) {
  current = core();
  const size = `${viewport.width}x${viewport.height}`;
  const context = await browser.newContext({ viewport, reducedMotion: "reduce" });
  const page = await context.newPage();
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message));
  const problems = [];
  try {
    await page.goto(`${origin}/farm`, { waitUntil: "load" });
    const grid = page.getByRole("grid", { name: "Send queue" });
    const row = (id) => grid.getByRole("row").filter({ hasText: `plate-${id}.gcode` });
    await row("q1").waitFor({ timeout: 20_000 });

    // Row shortcuts work straight from the clicked checkbox (GRE-2237).
    await page.getByRole("checkbox", { name: "Select plate-q1.gcode" }).click();
    await page.keyboard.press("Shift+ArrowDown");
    const bar = page.getByRole("group", { name: "Selected plates" });
    if (!(await bar.getByText("2 selected").isVisible()))
      problems.push("Shift+Down did not select 2");
    const queueOverflow = await overflow(page);
    if (queueOverflow > 0) problems.push(`Farm overflows sideways by ${queueOverflow}px`);
    const violations = await axeViolations(page);
    if (violations.length) problems.push(`axe on queue: ${violations.join(", ")}`);
    if (SHOTS) {
      await bar.scrollIntoViewIfNeeded();
      await page
        .getByRole("region", { name: "Send queue" })
        .screenshot({ path: path.join(SHOTS, `queue-select-${size}.png`) });
    }

    await bar.getByRole("button", { name: "Move to printer…" }).click();
    const dialog = page.getByRole("dialog", { name: "Move 2 plates to a printer" });
    const voron = dialog.getByRole("button", { name: "Voron 2.4" });
    await voron.waitFor({ timeout: 10_000 });
    if ((await voron.getAttribute("aria-disabled")) !== "true")
      problems.push("Voron is not marked unavailable");
    await voron.focus();
    if (!(await voron.evaluate((el) => el === globalThis.document.activeElement)))
      problems.push("blocked printer is not focusable");
    const why = await voron.evaluate(
      (el) =>
        globalThis.document.getElementById(el.getAttribute("aria-describedby") ?? "")?.textContent,
    );
    if (why !== "Cannot take these plates: profile mismatch.")
      problems.push(`Voron reason reads ${why}`);
    const dialogOverflow = await dialog.evaluate((el) => el.scrollWidth - el.clientWidth);
    if (dialogOverflow > 0) problems.push(`picker overflows sideways by ${dialogOverflow}px`);
    const pickerViolations = await axeViolations(page);
    if (pickerViolations.length) problems.push(`axe on picker: ${pickerViolations.join(", ")}`);
    if (SHOTS) await page.screenshot({ path: path.join(SHOTS, `queue-picker-${size}.png`) });

    await dialog.getByRole("button", { name: "Trident" }).click();
    await dialog.waitFor({ state: "detached", timeout: 10_000 });
    const said = "Moved 1 plate to Trident (1 skipped: profile mismatch).";
    await page.getByText(said).waitFor({ state: "attached", timeout: 10_000 });
    // Focus returns to a queue row, not the page body, once the picker closes.
    await page.waitForTimeout(200);
    const back = await page.evaluate(() => globalThis.document.activeElement?.tagName);
    if (back !== "TR") problems.push(`focus after the move is on ${back}, not a queue row`);

    await page.getByRole("checkbox", { name: "Select plate-q3.gcode" }).click();
    await page.keyboard.press("Alt+ArrowDown");
    await page
      .getByText(/^Moved plate-q3\.gcode down/)
      .waitFor({ state: "attached", timeout: 10_000 });
    // The announcement comes before the queue is read again, so wait for the new order with
    // focus on the row itself. The body's text also names the file, so compare elements.
    const reordered = () => {
      const { activeElement } = globalThis.document;
      const rows = [...globalThis.document.querySelectorAll("[role=grid] tbody tr")];
      const at = (id) => rows.findIndex((r) => r.textContent.includes(`plate-${id}.gcode`));
      return at("q4") >= 0 && at("q3") > at("q4") && rows[at("q3")] === activeElement;
    };
    await page.waitForFunction(reordered, null, { timeout: 10_000 }).catch(async () => {
      const tag = await page.evaluate(() => globalThis.document.activeElement?.tagName);
      const order = (await grid.getByRole("row").allTextContents()).join(" / ");
      problems.push(`after Alt+Down focus is on ${tag} and the rows read ${order}`);
    });

    await page.keyboard.press("Control+z");
    await page
      .getByText(/^Undone: Moved plate-q3\.gcode down/)
      .waitFor({ state: "attached", timeout: 10_000 });

    await grid.getByRole("button", { name: "Re-queue: plate-q5.gcode" }).click();
    const hint = "plate-q5.gcode re-queued on Micron · 0 units. Undo with Ctrl+Z.";
    await page.getByText(hint).waitFor({ state: "attached", timeout: 10_000 });
    const undo = page.getByRole("group", { name: "Queue changes" }).getByRole("button");
    await undo.waitFor({ timeout: 10_000 });
    const undoOverflow = await overflow(page);
    if (undoOverflow > 0)
      problems.push(`Farm overflows sideways by ${undoOverflow}px after re-queue`);
    const undoViolations = await axeViolations(page);
    if (undoViolations.length) problems.push(`axe after re-queue: ${undoViolations.join(", ")}`);
    if (SHOTS) {
      await undo.scrollIntoViewIfNeeded();
      await page
        .getByRole("region", { name: "Send queue" })
        .screenshot({ path: path.join(SHOTS, `queue-requeue-undo-${size}.png`) });
    }
    await outwaitDoubleClick(page);
    await undo.click();
    await page
      .getByText("Undone: Re-queued plate-q5.gcode on Micron")
      .waitFor({ state: "attached", timeout: 10_000 });
    if ((await grid.getByText("plate-q5.gcode").count()) !== 1)
      problems.push("Undo left the re-queued copy");
    await doubleClickAndFocus(page, grid, undo, problems);
    if (errors.length) problems.push(`page errors: ${errors.join("; ")}`);
  } finally {
    await context.close();
  }
  if (problems.length) throw new Error(`chromium ${size} queue-move: ${problems.join("; ")}`);
  log(
    `PASS chromium ${size} queue-move: 0px overflow, picker reasons focusable, move, reorder, re-queue and undo announced, one write per double click or held Enter, focus kept after Undo, axe 0 violations`,
  );
}

/** Cancels the picker with a held Shift+Enter, with Escape under a held Enter, then with a double click, over live buttons. */
async function checkClosingPress(browser, origin) {
  current = core();
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
  const page = await context.newPage();
  const problems = [];
  const posts = [];
  page.on("request", (request) => request.method() === "POST" && posts.push(request.url()));
  const dialog = page.getByRole("dialog", { name: "Move 1 plate to a printer" });
  const opener = page.getByRole("button", { name: "Move to printer…" });
  const openAtCancel = async () => {
    await opener.click();
    await dialog.getByRole("button", { name: "Trident" }).waitFor({ timeout: 10_000 });
    return dialog.getByRole("button", { name: "Cancel" });
  };
  try {
    await page.goto(`${origin}/farm`, { waitUntil: "load" });
    await page.getByRole("checkbox", { name: "Select plate-q2.gcode" }).click({ timeout: 20_000 });
    await (await openAtCancel()).focus();
    await page.keyboard.down("Shift");
    for (let n = 0; n < 12; n += 1) {
      await page.keyboard.down("Enter"); // Every call after the first is a repeat.
      if (n === 4) await page.keyboard.up("Shift");
      await page.waitForTimeout(40);
    }
    if (await dialog.isVisible()) problems.push("a held Enter opened the picker again");
    await page.keyboard.up("Enter");
    if (await dialog.isVisible()) await page.keyboard.press("Escape");

    // Enter held on the opener, with Escape pressed before it repeats.
    await opener.focus();
    await page.keyboard.down("Enter");
    await dialog.waitFor({ timeout: 10_000 });
    await page.keyboard.press("Escape");
    await dialog.waitFor({ state: "detached", timeout: 10_000 });
    for (let n = 0; n < 5; n += 1) await page.keyboard.down("Enter");
    if (await dialog.isVisible()) problems.push("Enter held since the opener opened it again");
    await page.keyboard.up("Enter");
    if (await dialog.isVisible()) await page.keyboard.press("Escape");

    // The keys above took less time than a double click of the opener may take.
    await page.waitForTimeout(800);
    const box = await (await openAtCancel()).boundingBox();
    const at = [box.x + box.width / 2, box.y + box.height / 2];
    await page.mouse.click(...at);
    await dialog.waitFor({ state: "detached", timeout: 10_000 });
    // Bring a reorder button under the pointer, then finish the double click.
    const under = await page.evaluate(([x, y]) => {
      const button = [...globalThis.document.querySelectorAll("button")].findLast((el) =>
        /Move to top/.test(el.textContent),
      );
      const { left, top, width, height } = button.getBoundingClientRect();
      const [dx, dy] = [left + width / 2 - x, top + height / 2 - y];
      button.style.cssText = `position: relative; left: ${-dx}px; top: ${-dy}px; z-index: 99`;
      return globalThis.document.elementFromPoint(x, y)?.closest("button") === button;
    }, at);
    if (!under) problems.push("no reorder button was under the second click");
    // Another key while the button is down does not make the second click a new one.
    await page.mouse.down();
    await page.keyboard.press("F8");
    await page.mouse.up();
    await page.waitForTimeout(900);
    if (posts.length) problems.push(`the second click sent ${posts.join(", ")}`);
    await page.mouse.click(...at);
    await page.waitForTimeout(100);
    if (posts.length !== 1) problems.push(`a later click sent ${posts.length} requests, not 1`);
  } finally {
    await context.close();
  }
  if (problems.length) throw new Error(`chromium closing press: ${problems.join("; ")}`);
  log("PASS chromium queue-move: the press that closes the picker does nothing behind it");
}

/**
 * The second press of a double click, by mouse and by touch, on what a dialog's opening or closing
 * put under it: not a print's hold, not the backdrop, and not a native select.
 */
async function checkSecondPress(browser, origin, touch) {
  current = core();
  const context = await browser.newContext({
    viewport: { width: 1440, height: 900 },
    hasTouch: touch,
  });
  const page = await context.newPage();
  const cdp = await context.newCDPSession(page);
  const problems = [];
  const [down, up] = touch
    ? ["touchStart", "touchEnd"].map((type) => async ([x, y]) => {
        const touchPoints = type === "touchStart" ? [{ x, y }] : [];
        await cdp.send("Input.dispatchTouchEvent", { type, touchPoints });
      })
    : [(at) => page.mouse.move(...at).then(() => page.mouse.down()), () => page.mouse.up()];
  const press = async (at, hold = 30) => {
    await down(at);
    await page.waitForTimeout(hold);
    // Another key pressed meanwhile changes nothing.
    await page.keyboard.press("F8");
    await up(at);
  };
  const middle = async (locator) => {
    const box = await locator.boundingBox();
    return [box.x + box.width / 2, box.y + box.height / 2];
  };
  try {
    await page.goto(`${origin}/farm`, { waitUntil: "load" });
    await page.getByRole("checkbox", { name: "Select plate-q2.gcode" }).click({ timeout: 20_000 });
    const dialog = page.getByRole("dialog", { name: "Move 1 plate to a printer" });
    const opener = page.getByRole("button", { name: "Move to printer…" });
    await opener.scrollIntoViewIfNeeded();
    const at = await middle(opener);
    await press(at);
    await dialog.waitFor({ timeout: 10_000 });
    const over = await page.evaluate(
      (point) => globalThis.document.elementFromPoint(...point)?.className,
      at,
    );
    if (over !== "pp-backdrop") problems.push(`the opener is under ${over}, not the backdrop`);
    await page.waitForTimeout(140);
    await press(at);
    await page.waitForTimeout(100);
    if (!(await dialog.isVisible())) throw new Error("a double click closed the dialog it opened");
    await page.waitForTimeout(900);
    await press(at);
    await dialog.waitFor({ state: "detached", timeout: 10_000 });

    // The backdrop press just closed the dialog. Put a native select and then a button that acts
    // on the press itself, as Start print does, where it was.
    await page.evaluate(([x, y]) => {
      const probe = globalThis.document.createElement("select");
      probe.id = "probe";
      probe.append(new globalThis.Option("one"), new globalThis.Option("two"));
      probe.style.cssText = `position: fixed; z-index: 99; width: 80px; height: 40px; left: ${x - 40}px; top: ${y - 20}px`;
      globalThis.pressed = 0;
      probe.addEventListener("pointerdown", () => (globalThis.pressed += 1));
      globalThis.document.body.append(probe);
    }, at);
    await press(at, 875);
    const state = () =>
      page.evaluate(() => {
        const probe = globalThis.document.getElementById("probe");
        return { pressed: globalThis.pressed, open: probe.matches(":open") };
      });
    const second = await state();
    if (second.pressed || second.open)
      problems.push(`the second press reached what was behind: ${JSON.stringify(second)}`);
    // Held that long, it was no double click: the next press works.
    await press(at);
    await page.waitForTimeout(200);
    const third = await state();
    if (third.pressed !== 1 || !third.open)
      problems.push(`a later press did not open the select: ${JSON.stringify(third)}`);
  } finally {
    await context.close();
  }
  const by = touch ? "touch" : "mouse";
  if (problems.length) throw new Error(`chromium second press by ${by}: ${problems.join("; ")}`);
  log(`PASS chromium queue-move: the second ${by} press of a double click does nothing`);
}

/** In a short window, a press on what the user just scrolled under the pointer works at once. */
async function checkScrolledPicker(browser, origin, by) {
  current = core();
  const context = await browser.newContext({
    viewport: { width: 390, height: 480 },
    hasTouch: by === "swipe",
  });
  const page = await context.newPage();
  const cdp = await context.newCDPSession(page);
  let moves = 0;
  page.on("request", (request) => {
    if (request.method() === "POST" && request.url().endsWith("/move")) moves += 1;
  });
  const touch = (type, ...touchPoints) =>
    cdp.send("Input.dispatchTouchEvent", { type, touchPoints });
  const press = ([x, y]) => (by === "swipe" ? page.touchscreen.tap(x, y) : page.mouse.click(x, y));
  try {
    await page.goto(`${origin}/farm`, { waitUntil: "load" });
    await page.getByRole("checkbox", { name: "Select plate-q2.gcode" }).click({ timeout: 20_000 });
    await page.getByRole("button", { name: "Move to printer…" }).click();
    const dialog = page.getByRole("dialog", { name: "Move 1 plate to a printer" });
    const trident = dialog.getByRole("button", { name: /^Trident/ });
    await trident.waitFor({ timeout: 10_000 });
    await page.waitForTimeout(900);
    const middle = async (locator) => {
      const box = await locator.boundingBox();
      return [box.x + box.width / 2, box.y + box.height / 2];
    };
    // Voron 2.4 cannot take the plate. Trident is below it, close enough to scroll there.
    const at = await middle(dialog.getByRole("button", { name: /^Voron 2.4/ }));
    const [, y] = await middle(trident);
    const far = y - at[1];
    const scroll = {
      wheel: () => page.mouse.wheel(0, far),
      swipe: async () => {
        await touch("touchStart", { x: 200, y: 400 });
        // The first 15 px or so only start the scroll.
        for (const up of [16, 40, far, far + 15]) await touch("touchMove", { x: 200, y: 400 - up });
        // Held still first, so letting go does not fling.
        await page.waitForTimeout(100);
        await touch("touchEnd");
      },
      // Dragging it, like moving focus with Tab, scrolls with no wheel, touch or arrow key.
      scrollbar: () =>
        page.evaluate((by) => {
          globalThis.document.querySelector(".pp-backdrop").scrollTop += by;
        }, far),
      keys: async () => {
        await page.keyboard.press("ArrowDown");
        await page.keyboard.press("ArrowDown");
      },
    }[by];
    await press(at);
    await scroll();
    await page.waitForTimeout(150);
    const under = await page.evaluate(
      (point) => globalThis.document.elementFromPoint(...point)?.closest("button")?.textContent,
      at,
    );
    if (!under?.startsWith("Trident")) throw new Error(`the ${by} put ${under} under the pointer`);
    await press(at);
    await dialog.waitFor({ state: "detached", timeout: 5_000 });
    if (moves !== 1) throw new Error(`the press after the ${by} sent ${moves} moves`);
  } finally {
    await context.close();
  }
  log(`PASS chromium queue-move: a press works at once on what the ${by} scrolled under it`);
}

/**
 * A swipe that scrolls the queue, or a tap on it, where the picker that is then opened has a
 * printer.
 */
async function checkPressThenPicker(browser, origin, by) {
  current = core();
  const context = await browser.newContext({
    viewport: { width: 390, height: 844 },
    hasTouch: true,
  });
  const page = await context.newPage();
  const cdp = await context.newCDPSession(page);
  let moves = 0;
  page.on("request", (request) => {
    if (request.method() === "POST" && request.url().endsWith("/move")) moves += 1;
  });
  try {
    await page.goto(`${origin}/farm`, { waitUntil: "load" });
    await page.getByRole("checkbox", { name: "Select plate-q2.gcode" }).click({ timeout: 20_000 });
    const opener = page.getByRole("button", { name: "Move to printer…" });
    const dialog = page.getByRole("dialog", { name: "Move 1 plate to a printer" });
    await opener.click();
    const box = await dialog.getByRole("button", { name: /^Trident/ }).boundingBox();
    // Near its bottom edge: a tap higher up is taken for one on Clear selection.
    const [x, y] = [box.x + 40, box.y + box.height - 5];
    await page.keyboard.press("Escape");
    await dialog.waitFor({ state: "detached" });
    const start = {
      swipe: async () => {
        await page.evaluate(() => {
          const { document } = globalThis;
          document.addEventListener("pointercancel", () => (globalThis.cancelled = true));
        });
        const touch = (type, ...touchPoints) =>
          cdp.send("Input.dispatchTouchEvent", { type, touchPoints });
        await touch("touchStart", { x, y });
        for (const up of [16, 40, 60]) await touch("touchMove", { x, y: y - up });
        // Held still first, so letting go does not fling.
        await page.waitForTimeout(100);
        await touch("touchEnd");
        if (!(await page.evaluate(() => globalThis.cancelled))) throw new Error("nothing scrolled");
      },
      tap: () => page.touchscreen.tap(x, y),
    }[by];
    await page.waitForTimeout(900);
    await start();
    const to = await opener.boundingBox();
    await page.touchscreen.tap(to.x + to.width / 2, to.y + to.height / 2);
    await dialog.waitFor({ timeout: 5_000 });
    await page.touchscreen.tap(x, y);
    await dialog.waitFor({ state: "detached", timeout: 5_000 });
    if (moves !== 1) throw new Error(`the tap after the ${by} sent ${moves} moves`);
  } finally {
    await context.close();
  }
  log(`PASS chromium queue-move: a tap works at once where a ${by} before the dialog began`);
}

/** A double click on Create, whose answer puts a link to the Build with that name under it. */
async function checkCreateTwice(browser, origin) {
  const queue = core();
  const name = "Fixture Build 00001";
  let creates = 0;
  current = (pathname, request) => {
    if (pathname === "/api/v1/sources") return { status: 200, body: { sources: [] } };
    if (request.method !== "POST" || pathname !== "/api/v2/plans") return queue(pathname, request);
    creates += 1;
    const type = "urn:print-partner:problem:validation";
    const detail = `Profile already exists: ${name}`;
    return { status: 400, body: { type, title: "Refused", status: 400, detail } };
  };
  const context = await browser.newContext({ viewport: { width: 420, height: 800 } });
  const page = await context.newPage();
  try {
    await page.goto(`${origin}/builds`, { waitUntil: "load" });
    await page.getByRole("button", { name: "Create Build" }).click({ timeout: 20_000 });
    const dialog = page.getByRole("dialog", { name: "Create Build" });
    await dialog.getByRole("textbox", { name: "Name" }).fill(name);
    const create = dialog.getByRole("button", { name: "Create", exact: true });
    await create.and(page.locator(":not([aria-disabled])")).waitFor({ timeout: 10_000 });
    const box = await create.boundingBox();
    const link = dialog.getByRole("link", { name: `Open ${name}` });
    const at = [box.x + box.width / 2, box.y + box.height / 2];
    await page.mouse.click(...at);
    await link.waitFor({ timeout: 10_000 });
    const under = await page.evaluate(
      (point) => globalThis.document.elementFromPoint(...point)?.tagName,
      at,
    );
    if (under !== "A") throw new Error(`Create is under ${under}, not the link`);
    await page.mouse.click(...at);
    await page.waitForTimeout(100);
    if (!page.url().endsWith("/builds") || !(await link.isVisible()))
      throw new Error(`a double click on Create went on to ${page.url()}`);
    if (creates !== 1) throw new Error(`a double click on Create sent ${creates} creates`);
    await page.waitForTimeout(900);
    await page.mouse.click(...at);
    await page.waitForURL(/\/builds\/\d+/, { timeout: 10_000 });
  } finally {
    await context.close();
  }
  log("PASS chromium queue-move: a double click on Create does not follow the link in its place");
}

/**
 * Undo held by Space or the mouse while another re-queue takes the place of the change it named,
 * then a queue read back empty.
 */
async function checkUndoNamesItsChange(browser, origin) {
  const queue = core();
  let emptied = false;
  let undos = 0;
  current = (pathname, request) => {
    if (request.method === "POST" && pathname === `${QUEUE}/undo`) undos += 1;
    const answer = queue(pathname, request);
    // The version the last change left, as Undo goes once the queue is newer.
    if (emptied && request.method === "GET" && pathname === QUEUE)
      return { status: 200, body: { ...answer.body, items: [] } };
    return answer;
  };
  const context = await browser.newContext({
    viewport: { width: 1440, height: 900 },
    hasTouch: true,
  });
  const page = await context.newPage();
  const cdp = await context.newCDPSession(page);
  const { keyboard, mouse } = page;
  try {
    await page.goto(`${origin}/farm`, { waitUntil: "load" });
    const farm = page.getByRole("region", { name: "Send queue" });
    const requeue = farm.getByRole("button", { name: "Re-queue: plate-q5.gcode" });
    const bar = farm.getByRole("group", { name: "Queue changes" });
    const undo = bar.getByRole("button", { name: "Undo" });
    await requeue.click({ timeout: 20_000 });
    await undo.waitFor({ timeout: 10_000 });
    // A click from script leaves the focus, and so the held press, on Undo.
    const replace = async () => {
      const answered = page.waitForResponse((response) => response.url().endsWith("/requeue"));
      await requeue.evaluate((button) => button.click());
      await answered;
      await page.waitForTimeout(300);
    };
    const nothingUndone = async (press) => {
      await page.waitForTimeout(300);
      if (undos !== 0) throw new Error(`${press} on Undo took back the change made meanwhile`);
    };

    await undo.focus();
    await keyboard.down("Space");
    await replace();
    await keyboard.down("Space"); // A repeat: the key is still down.
    await keyboard.press("Shift");
    await keyboard.up("Space");
    await nothingUndone("A held Space");

    await undo.focus();
    await keyboard.down("Space");
    await keyboard.press("Tab");
    await keyboard.press("Shift+Tab");
    if (!(await undo.evaluate((el) => el === globalThis.document.activeElement)))
      throw new Error("Shift+Tab did not go back to Undo, so this checks nothing");
    await replace();
    await keyboard.down("Space");
    await keyboard.up("Space");
    await nothingUndone("A held Space that left and came back");

    await undo.scrollIntoViewIfNeeded();
    const box = await undo.boundingBox();
    const [x, y] = [box.x + box.width / 2, box.y + box.height / 2];
    await mouse.move(x, y);
    await mouse.down();
    await replace();
    const touch = (type, ...touchPoints) =>
      cdp.send("Input.dispatchTouchEvent", { type, touchPoints });
    await touch("touchStart", { x, y });
    await touch("touchCancel");
    await mouse.up();
    await nothingUndone("A held mouse button");

    emptied = true;
    await page.waitForTimeout(600); // Past the time of a double click.
    await requeue.click();
    await farm.getByText("No sends in the queue.").waitFor({ timeout: 10_000 });
    if (SHOTS) await farm.screenshot({ path: path.join(SHOTS, "queue-empty-undo.png") });
    await undo.press("Space", { timeout: 5_000 });
    await bar.getByText(/^Undone: Re-queued/).waitFor({ timeout: 10_000 });
    if (undos !== 1) throw new Error(`Space on Undo sent ${undos} undos`);
  } finally {
    await context.close();
  }
  log("PASS chromium queue-move: Undo takes back only the change it named, on an empty queue too");
}

/** A press held on Undo while it goes away and comes back, or while it is off (GRE-2548). */
async function checkPressOutlivesUndo(browser, origin) {
  current = core();
  let undos = 0;
  let refusal = null;
  const context = await browser.newContext({
    viewport: { width: 1440, height: 900 },
    hasTouch: true,
  });
  const page = await context.newPage();
  const cdp = await context.newCDPSession(page);
  await page.route(`**${QUEUE}/undo`, async (route) => {
    undos += 1;
    if (!refusal) return route.continue();
    await refusal;
    return route.fulfill({ status: 503, json: {} });
  });
  try {
    await page.goto(`${origin}/farm`, { waitUntil: "load" });
    const farm = page.getByRole("region", { name: "Send queue" });
    const ended = farm.getByRole("row").filter({ hasText: "plate-q5.gcode" }).first();
    const undo = farm.getByRole("button", { name: "Undo" });
    const requeue = async () => {
      await ended.focus({ timeout: 20_000 });
      await page.keyboard.press("q");
      await undo.waitFor({ timeout: 10_000 });
      await page.waitForTimeout(300);
    };
    await requeue();
    await undo.scrollIntoViewIfNeeded();
    const box = await undo.boundingBox();
    const at = { x: box.x + box.width / 2, y: box.y + box.height / 2 };
    const touch = (type, ...touchPoints) =>
      cdp.send("Input.dispatchTouchEvent", { type, touchPoints });

    await touch("touchStart", at);
    await page.keyboard.press("Control+z");
    await undo.waitFor({ state: "detached", timeout: 10_000 });
    await requeue();
    await touch("touchEnd");
    await page.waitForTimeout(400);
    if (undos !== 1) throw new Error("A touch held on Undo took back a later change");

    await page.waitForTimeout(600); // Past the time of a double click.
    let answer;
    refusal = new Promise((done) => (answer = done));
    await page.keyboard.press("Control+z");
    await farm.locator('button[aria-disabled="true"]', { hasText: "Undo" }).waitFor();
    await page.mouse.move(at.x, at.y);
    await page.mouse.down();
    answer();
    await farm.getByText(/^Could not undo/).waitFor({ timeout: 10_000 });
    // The message comes first. Undo is on again once the queue has been read.
    await farm.locator("button:not([aria-disabled])", { hasText: "Undo" }).waitFor();
    await page.mouse.up();
    await page.waitForTimeout(400);
    if (undos !== 2) throw new Error("A press that began while Undo was off sent it again");
    refusal = null;
    await undo.click();
    await undo.waitFor({ state: "detached", timeout: 10_000 });
    if (undos !== 3) throw new Error(`One click on Undo sent ${undos - 2} undos`);
  } finally {
    await context.close();
  }
  log("PASS chromium queue-move: a press held on Undo while it was gone or off undoes nothing");
}

const executablePath = chromiumExecutable();
if (!executablePath) {
  log("SKIP chromium: Chrome or Chromium not found; set PLAYWRIGHT_CHROMIUM_EXECUTABLE");
  process.exit(77);
}
const server = await serveDist({ core: (pathname, request) => current(pathname, request) });
const origin = `http://127.0.0.1:${server.address().port}`;
const browser = await chromium.launch({ headless: true, executablePath });
try {
  await check(browser, origin, { width: 390, height: 844 });
  await check(browser, origin, { width: 1440, height: 900 });
  await checkClosingPress(browser, origin);
  await checkSecondPress(browser, origin, false);
  await checkSecondPress(browser, origin, true);
  for (const by of ["wheel", "swipe", "keys", "scrollbar"])
    await checkScrolledPicker(browser, origin, by);
  for (const by of ["swipe", "tap"]) await checkPressThenPicker(browser, origin, by);
  await checkCreateTwice(browser, origin);
  await checkUndoNamesItsChange(browser, origin);
  await checkPressOutlivesUndo(browser, origin);
} finally {
  await browser.close();
  server.close();
}
