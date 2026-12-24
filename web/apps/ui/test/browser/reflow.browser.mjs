// Verifies GRE-1024 and GRE-2546 in real Chromium. At 1440x900 and 390x844, F on Farm opens the
// Reflow preview with focus on Keep the plan, a hostile file name stays text, nothing overflows
// sideways, the strip's lines are as long as their print time, both choices stay on screen, axe
// finds no WCAG 2.2 AA violation, one Apply moves the plates and one Ctrl+Z puts them back. A
// target with a long queue never widens the dialog. Enter held on Apply never acts on the page
// behind, and Space held since before a new plan never applies it. On a phone a refusal under a
// long plan is in view, and Preview again never applies a new plan. Synthetic data only. Run
// `npm run build` first. Standalone: `node test/browser/reflow.browser.mjs [screenshot-dir]`.
// Exits 77 without Chromium.
import { log } from "node:console";
import path from "node:path";
import process from "node:process";
import { URL } from "node:url";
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
const HOSTILE = '<img src=x onerror="document.title=1">.gcode';
const PLATES = [
  { id: "q1", filename: HOSTILE, hours: 3.5, grams: 66 },
  { id: "q2", filename: "gantry-left.gcode", hours: 4.5, grams: 210 },
  { id: "q3", filename: "skirt-red.gcode", hours: 3, grams: 88 },
  { id: "q4", filename: "panel-black.gcode", hours: 2, grams: 640 },
  { id: "q5", filename: "hotend-06.gcode", hours: 1, grams: 40 },
];
const TARGET = { q1: "micron", q2: "micron", q3: "trident" };

const item = ({ id, filename }) => ({
  id,
  filename,
  printer_id: "voron",
  profile_id: 3,
  state: "queued",
  start: false,
  wait_for_idle: false,
  unit_count: 0,
  created_at: "2026-12-11T13:00:00.000Z",
  updated_at: "2026-12-11T13:00:00.000Z",
  error: null,
  upload_job_id: null,
  outcome_unknown: false,
});
const block = ({ id, filename, hours, grams }, ordinal) => ({
  id,
  kind: "queued",
  ordinal,
  filename,
  build_name: "Synthetic V kit",
  color_hex: null,
  estimated_duration_seconds: hours * 3600,
  estimated_end_at: null,
  filament_color_id: null,
  filament_label: null,
  grams,
  grams_basis: "estimated",
  parts: [],
  profile_id: 3,
  progress_percent: null,
  started_at: null,
});
const moves = Object.entries(TARGET).map(([id, to]) => ({
  item_id: id,
  build_id: 3,
  filename: PLATES.find((plate) => plate.id === id).filename,
  from_printer_id: "voron",
  to_printer_id: to,
  reason: "Same profile, a nozzle size is not recorded, filament loaded, spool has enough left",
}));
const stays = (id, code, reason) => ({
  item_id: id,
  build_id: 3,
  filename: PLATES.find((plate) => plate.id === id).filename,
  reason_code: code,
  reason,
});
const skipped = [
  stays("q4", "spool_too_light", "No printer can take this file: 2 spool too light"),
  stays("q5", "nozzle_mismatch", "No printer can take this file: 2 nozzle mismatch"),
];

/** `kept` more plates that stay make the plan too long for a phone. */
function core({ held = 1, kept = 0, refuse = false, replacement = null } = {}) {
  const more = Array.from({ length: kept }, (_, n) => ({ ...skipped[0], item_id: `kept${n}` }));
  const base = fakeCore(3);
  const before = PLATES.map(item);
  let items = before;
  let version = 3;
  let previewed = false;
  let previews = 0;
  return (pathname, request) => {
    const answer = (body) => ({ status: 200, body });
    if (request.method === "POST" && pathname === `${QUEUE}/reflow`) {
      // The dialog previews first; the next request is the apply. `check` reads the bodies.
      previewed = !previewed;
      if (previewed) {
        previews += 1;
        const plan =
          previews > 1 && replacement ? replacement : { moves, skipped: [...skipped, ...more] };
        return answer({
          mode: "preview",
          preview_id: `pv-${previews}`,
          queue_version: version,
          ...plan,
        });
      }
      if (refuse) return { status: 409, body: { code: "queue_changed", message: "changed" } };
      items = before.map((i) => ({ ...i, printer_id: TARGET[i.id] ?? i.printer_id }));
      version += 1;
      return answer({ mode: "apply", moves, version, undo_token: "undo" });
    }
    if (request.method === "POST" && pathname === `${QUEUE}/undo`) {
      items = before;
      version += 1;
      return answer({ items, version });
    }
    if (pathname === QUEUE) return answer({ items, version });
    if (pathname === "/api/v2/schedule") {
      const row = (id, name, blocks, execution, display) => ({
        printer_id: id,
        printer_name: name,
        state: { execution, bed_clear: "clear", display },
        loaded_filaments: [],
        blocks,
      });
      const queued = PLATES.map(block);
      // The second has no recorded time, and the third is short.
      const waiting = Array.from({ length: held }, (_, n) =>
        block(
          {
            id: `held${n}`,
            filename: "brackets.gcode",
            hours: [1.5, 0, 1 / 6][n] ?? 1.5,
            grams: 45,
          },
          n,
        ),
      );
      return answer({
        generated_at: "2026-12-11T13:00:00Z",
        printers: [
          row("voron", "Voron 2.4", queued, "printing", "printing"),
          row("micron", "Micron", waiting, "idle", "ready"),
          row("trident", "Trident", [], "idle", "ready"),
        ],
      });
    }
    return base(pathname, request);
  };
}

let current = core();

/** Records each POST as its path and body, and opens the preview with F, focus on `opener`. */
async function openReflow(page, origin, opener) {
  const posts = [];
  page.on("request", (request) => {
    if (request.method() !== "POST") return;
    posts.push(`${new URL(request.url()).pathname.slice(QUEUE.length)} ${request.postData()}`);
  });
  await page.goto(`${origin}/farm`, { waitUntil: "load" });
  await page.getByRole("button", { name: "Reflow the queue…" }).waitFor({ timeout: 20_000 });
  if (opener) await opener.focus();
  await page.keyboard.press("f");
  const dialog = page.getByRole("dialog", { name: "Reflow the queue" });
  await dialog.getByText("Moves 3 plates to 2 printers: 364 g, 11 h.").waitFor({ timeout: 10_000 });
  return { dialog, posts };
}

/** What is wrong with the strip's lines, which show plates of `hours`. An unknown time is 0. */
async function lineProblems(dialog, hours) {
  const widths = await dialog
    .locator(".pp-reflow-strip li")
    .evaluateAll((plates) =>
      plates.map((plate) => parseFloat(globalThis.getComputedStyle(plate, "::after").width)),
    );
  const pixels = Math.max(...widths) / Math.max(...hours);
  const isRight =
    pixels * Math.max(...hours) > 100 &&
    widths.length === hours.length &&
    hours.every((time, n) => Math.abs(widths[n] - time * pixels) < 1);
  return isRight ? [] : [`lines of ${hours} hours are ${widths}px long`];
}

const APPLIED = [
  '/reflow {"mode":"preview"}',
  '/reflow {"mode":"apply","preview_id":"pv-1"}',
  '/undo {"undo_token":"undo"}',
];

/** Holds the answer to the next Reflow request longer than a double click lasts. */
const slowNextReflow = (page) =>
  page.route(
    "**/reflow",
    async (route) => {
      await page.waitForTimeout(1100);
      await route.continue();
    },
    { times: 1 },
  );

/** Space held on Apply since before the new plan came does nothing when it is let go. */
async function checkHeldSpace(browser, origin) {
  current = core({ refuse: true });
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
  const page = await context.newPage();
  const problems = [];
  try {
    const { dialog, posts } = await openReflow(page, origin);
    await dialog.getByRole("button", { name: "Apply reflow" }).click();
    const again = dialog.getByRole("button", { name: "Preview again" });
    await again.waitFor({ timeout: 10_000 });
    await slowNextReflow(page);
    await again.click();
    await page.keyboard.press("Tab");
    await page.keyboard.down("Space");
    await dialog.getByText("Checking which queued plates can move…").waitFor({ timeout: 10_000 });
    await dialog.locator('button:not([aria-disabled]):text("Apply reflow")').waitFor();
    await page.keyboard.up("Space");
    await page.waitForTimeout(200);
    const applies = () => posts.filter((post) => post.includes('"apply"')).length;
    if (applies() !== 1) problems.push("letting go of Space applied a plan nobody had read");
    await page.keyboard.press("Space");
    await again.waitFor({ timeout: 10_000 });
    if (applies() !== 2) problems.push(`a new press of Space sent ${applies() - 1} requests`);
  } finally {
    await context.close();
  }
  if (problems.length) throw new Error(`chromium reflow by Space: ${problems.join("; ")}`);
  log("PASS chromium reflow: a held Space never applies a plan that came after it went down");
}

/** On a phone: a refusal is in view, and a second click on Preview again never applies. */
async function checkRefusalOnPhone(browser, origin) {
  current = core({ kept: 9, refuse: true });
  const context = await browser.newContext({ viewport: { width: 390, height: 844 } });
  const page = await context.newPage();
  const problems = [];
  try {
    const { dialog, posts } = await openReflow(page, origin);
    const apply = dialog.getByRole("button", { name: "Apply reflow" });
    await apply.click();
    const alert = dialog.getByRole("alert");
    await alert.waitFor({ timeout: 10_000 });
    if ((await dialog.boundingBox()).height <= 844)
      problems.push("the plan is not longer than the screen, so this checks nothing");
    const said = await alert.boundingBox();
    if (said.y < 0 || said.y + said.height > 844) problems.push(`the refusal is at y=${said.y}`);
    if (SHOTS) await page.screenshot({ path: path.join(SHOTS, "reflow-refused-390x844.png") });

    const again = await dialog.getByRole("button", { name: "Preview again" }).boundingBox();
    const at = [again.x + again.width / 2, again.y + again.height / 2];
    await page.mouse.click(...at);
    await dialog.locator('button:not([aria-disabled]):text("Apply reflow")').waitFor();
    // A double click that drifted, then an impatient click after it: neither may apply.
    await page.mouse.click(at[0] + 9, at[1]);
    if (!(await dialog.isVisible())) problems.push("a double click on Preview again closed Reflow");
    await page.waitForTimeout(1000);
    await page.mouse.click(...at);
    await page.waitForTimeout(100);
    const kinds = posts.map((post) => (post.includes('"apply"') ? "apply" : "preview")).join();
    if (kinds !== "preview,apply,preview") problems.push(`requests were ${kinds}`);
  } finally {
    await context.close();
  }
  if (problems.length) throw new Error(`chromium reflow on a phone: ${problems.join("; ")}`);
  log("PASS chromium reflow: a refusal is in view, and Preview again never applies the new plan");
}

/**
 * On the narrowest phone the two choices wrap, so Apply starts a line. A slow, shorter new plan
 * then moves it to where Preview again was: a second press there, by mouse or touch, never applies.
 */
async function checkShorterPlanOnNarrowPhone(browser, origin, touch) {
  current = core({ kept: 9, refuse: true, replacement: { moves: moves.slice(0, 1), skipped: [] } });
  const context = await browser.newContext({
    viewport: { width: 310, height: 900 },
    hasTouch: touch,
  });
  const page = await context.newPage();
  const press = (at) => (touch ? page.touchscreen.tap(...at) : page.mouse.click(...at));
  const middle = (box) => [box.x + box.width / 2, box.y + box.height / 2];
  const problems = [];
  try {
    const { dialog, posts } = await openReflow(page, origin);
    const apply = dialog.getByRole("button", { name: "Apply reflow" });
    await apply.click();
    const again = dialog.getByRole("button", { name: "Preview again" });
    await again.waitFor({ timeout: 10_000 });
    await slowNextReflow(page);
    const was = await again.boundingBox();
    await press(middle(was));
    const ready = dialog.locator('button:not([aria-disabled]):text("Apply reflow")');
    await ready.waitFor({ timeout: 10_000 });
    await page.waitForTimeout(200);
    await press(middle(was));
    const now = await ready.boundingBox();
    const keep = await dialog.getByRole("button", { name: "Keep the plan" }).boundingBox();
    if (now.y <= keep.y) problems.push("the choices did not wrap, so this checks nothing");
    if (now.x < was.x + was.width / 2 + 24)
      problems.push(`Apply is at x=${now.x}, under the press`);
    await page.waitForTimeout(900);
    const applies = () => posts.filter((post) => post.includes('"apply"')).length;
    if (applies() !== 1) problems.push("the second press applied a plan nobody had read");
    await press(middle(await ready.boundingBox()));
    await page.waitForTimeout(200);
    if (applies() !== 2) problems.push(`a press on the new Apply sent ${applies() - 1} requests`);
  } finally {
    await context.close();
  }
  const by = touch ? "touch" : "mouse";
  if (problems.length) throw new Error(`chromium reflow at 310px by ${by}: ${problems.join("; ")}`);
  log(`PASS chromium reflow: at 310px a second ${by} press never applies a shorter new plan`);
}

/** Enter held from "Move up" through Apply, with a target of eleven plates at four widths. */
async function checkHeldEnter(browser, origin) {
  current = core({ held: 9 });
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
  const page = await context.newPage();
  const problems = [];
  try {
    const opener = page.getByRole("button", { name: /Move up/ }).nth(1);
    const { dialog, posts } = await openReflow(page, origin, opener);
    for (const width of [390, 641, 768, 1440]) {
      await page.setViewportSize({ width, height: 900 });
      const wide = await dialog.evaluate((el) => el.scrollWidth - el.clientWidth);
      if (wide > 0) problems.push(`the plan overflows the ${width}px dialog by ${wide}px`);
      const hours = [1.5, 0, 1 / 6, ...Array(6).fill(1.5), 3.5, 4.5, 3];
      problems.push(...(await lineProblems(dialog, hours)).map((text) => `${width}px: ${text}`));
    }
    await page.keyboard.press("Tab");
    await page.keyboard.down("Shift");
    for (let n = 0; n < 25; n += 1) {
      await page.keyboard.down("Enter"); // Every call after the first is a repeat.
      if (n === 12) await page.keyboard.up("Shift");
      await page.waitForTimeout(40);
    }
    await dialog.waitFor({ state: "detached", timeout: 10_000 });
    const back = await opener.evaluate((el) => el === globalThis.document.activeElement);
    if (!back) problems.push("focus did not return to Move up");
    await page.keyboard.up("Enter");
    await page.keyboard.press("Control+z");
    await page
      .getByText("Undone: Reflow moved 3 plates")
      .waitFor({ state: "attached", timeout: 10_000 });
    if (posts.join() !== APPLIED.join()) problems.push(`requests were ${posts.join(", ")}`);
  } finally {
    await context.close();
  }
  if (problems.length) throw new Error(`chromium reflow: ${problems.join("; ")}`);
  log(
    "PASS chromium reflow: 11 plates on a target fit at four widths, held Enter applies once and moves nothing else",
  );
}

async function check(browser, origin, viewport) {
  current = core();
  const size = `${viewport.width}x${viewport.height}`;
  const context = await browser.newContext({ viewport, reducedMotion: "reduce" });
  const page = await context.newPage();
  const problems = [];
  page.on("pageerror", (error) => problems.push(`page error: ${error.message}`));
  const row = (text) => page.getByRole("row").filter({ hasText: text });
  try {
    const { dialog, posts } = await openReflow(page, origin);
    const focused = await page.evaluate(() => globalThis.document.activeElement?.textContent);
    if (focused !== "Keep the plan") problems.push(`Reflow opened on ${focused}`);
    if ((await dialog.locator("img").count()) !== 0) problems.push("a file name became markup");
    const wide = await dialog.evaluate((el) => el.scrollWidth - el.clientWidth);
    if (wide > 0) problems.push(`dialog overflows sideways by ${wide}px`);
    if ((await overflow(page)) > 0) problems.push("Farm overflows sideways");
    const violations = await axeViolations(page);
    if (violations.length) problems.push(`axe on the dialog: ${violations.join(", ")}`);
    for (const name of ["Keep the plan", "Apply reflow"]) {
      const box = await dialog.getByRole("button", { name }).boundingBox();
      if (!box || box.y < 0 || box.y + box.height > viewport.height)
        problems.push(`${name} is off screen`);
    }
    problems.push(...(await lineProblems(dialog, [1.5, 3.5, 4.5, 3])));
    if (SHOTS) {
      await page.screenshot({ path: path.join(SHOTS, `reflow-preview-${size}.png`) });
      await dialog
        .getByRole("region", { name: "Target printers after Reflow" })
        .screenshot({ path: path.join(SHOTS, `reflow-strip-${size}.png`) });
    }

    await dialog.getByRole("button", { name: "Apply reflow" }).dblclick({ delay: 50 });
    await dialog.waitFor({ state: "detached", timeout: 10_000 });
    await page.getByText("Last change: Reflow moved 3 plates").waitFor({ timeout: 10_000 });
    await row("skirt-red.gcode").filter({ hasText: "Trident" }).waitFor({ timeout: 10_000 });
    const after = await axeViolations(page);
    if (after.length) problems.push(`axe after Apply: ${after.join(", ")}`);
    if (SHOTS)
      await page
        .getByRole("region", { name: "Send queue" })
        .screenshot({ path: path.join(SHOTS, `reflow-applied-${size}.png`) });

    await page.keyboard.press("Control+z");
    await page
      .getByText("Undone: Reflow moved 3 plates")
      .waitFor({ state: "attached", timeout: 10_000 });
    await row("skirt-red.gcode").filter({ hasText: "Voron 2.4" }).waitFor({ timeout: 10_000 });
    if (posts.join() !== APPLIED.join()) problems.push(`requests were ${posts.join(", ")}`);
  } finally {
    await context.close();
  }
  if (problems.length) throw new Error(`chromium ${size} reflow: ${problems.join("; ")}`);
  log(
    `PASS chromium ${size} reflow: F opens on Keep the plan, 0px overflow, hostile name is text, one Apply and one Undo, axe 0 violations`,
  );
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
  await checkHeldEnter(browser, origin);
  await checkHeldSpace(browser, origin);
  await checkRefusalOnPhone(browser, origin);
  await checkShorterPlanOnNarrowPhone(browser, origin, false);
  await checkShorterPlanOnNarrowPhone(browser, origin, true);
} finally {
  await browser.close();
  server.close();
}
