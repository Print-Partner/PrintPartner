// Verifies GRE-1024 in real Chromium. At 1440x900 and 390x844, F on Farm opens the Reflow
// preview with focus on Keep the plan, a hostile file name stays text, nothing overflows
// sideways, both choices stay on screen, axe finds no WCAG 2.2 AA violation, one Apply moves the plates and one Ctrl+Z puts
// them back. Synthetic data only. Run `npm run build` first. Standalone:
// `node test/browser/reflow.browser.mjs [screenshot-dir]`. Exits 77 without Chromium.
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

function core() {
  const base = fakeCore(3);
  const before = PLATES.map(item);
  let items = before;
  let version = 3;
  let previewed = false;
  return (pathname, request) => {
    const answer = (body) => ({ status: 200, body });
    if (request.method === "POST" && pathname === `${QUEUE}/reflow`) {
      // The dialog previews first; the next request is the apply.
      previewed = !previewed;
      if (previewed)
        return answer({ mode: "preview", preview_id: "pv", queue_version: version, moves, skipped });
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
      const held = [block({ id: "held", filename: "brackets.gcode", hours: 1.5, grams: 45 }, 0)];
      return answer({
        generated_at: "2026-12-11T13:00:00Z",
        printers: [
          row("voron", "Voron 2.4", queued, "printing", "printing"),
          row("micron", "Micron", held, "idle", "ready"),
          row("trident", "Trident", [], "idle", "ready"),
        ],
      });
    }
    return base(pathname, request);
  };
}

let current = core();

async function check(browser, origin, viewport) {
  current = core();
  const size = `${viewport.width}x${viewport.height}`;
  const context = await browser.newContext({ viewport, reducedMotion: "reduce" });
  const page = await context.newPage();
  const problems = [];
  page.on("pageerror", (error) => problems.push(`page error: ${error.message}`));
  const posts = [];
  page.on("request", (request) => {
    if (request.method() === "POST") posts.push(new URL(request.url()).pathname);
  });
  const row = (text) => page.getByRole("row").filter({ hasText: text });
  try {
    await page.goto(`${origin}/farm`, { waitUntil: "load" });
    await page.getByRole("button", { name: "Reflow the queue…" }).waitFor({ timeout: 20_000 });
    await page.keyboard.press("f");
    const dialog = page.getByRole("dialog", { name: "Reflow the queue" });
    await dialog.getByText("Moves 3 plates to 2 printers: 364 g, 11 h.").waitFor({ timeout: 10_000 });
    await dialog.getByRole("region", { name: "Target printers after Reflow" }).waitFor();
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
    if (SHOTS) await page.screenshot({ path: path.join(SHOTS, `reflow-preview-${size}.png`) });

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
    const expected = [`${QUEUE}/reflow`, `${QUEUE}/reflow`, `${QUEUE}/undo`];
    if (posts.join() !== expected.join()) problems.push(`requests were ${posts.join(", ")}`);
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
} finally {
  await browser.close();
  server.close();
}
