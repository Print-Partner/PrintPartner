// Verifies GRE-2215 in real Chromium. At 1440x900 and 390x844 the Schedule has no horizontal
// overflow; Enter expands a plate bar in place with no route change or scroll jump, Space on
// another bar keeps one plate open, Esc collapses and returns focus to the bar, reduced
// motion makes the expand instant, and axe finds no WCAG 2.2 AA violation with a plate
// expanded. Synthetic data only. Run `npm run build` first. Standalone:
// `node test/browser/schedule.browser.mjs [screenshot-dir]`. Exits 77 without Chromium.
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

const EMPTY = {
  build_name: null,
  color_hex: null,
  estimated_duration_seconds: null,
  estimated_end_at: null,
  filament_color_id: null,
  filament_label: null,
  filename: null,
  grams: null,
  grams_basis: null,
  parts: [],
  profile_id: null,
  progress_percent: null,
  started_at: null,
};
const block = (id, kind, ordinal, extra = {}) => ({ ...EMPTY, id, kind, ordinal, ...extra });
const row = (id, name, display, blocks) => ({
  printer_id: id,
  printer_name: name,
  state: { execution: display === "printing" ? "printing" : "idle", bed_clear: "clear", display },
  loaded_filaments: [],
  blocks,
});

const SCHEDULE = {
  generated_at: "2026-11-05T18:00:00.000Z",
  printers: [
    row("voron", "Voron 2.4", "printing", [
      block("r1", "active", 0, {
        build_name: "Synthetic kit",
        profile_id: 1,
        filename: "frame.gcode",
        progress_percent: 42,
        started_at: "2026-11-05T17:00:00.000Z",
        estimated_end_at: "2026-11-05T19:30:00.000Z",
        estimated_duration_seconds: 9000,
        grams: 120,
        grams_basis: "estimated",
        filament_label: "Synthetic PLA Blue",
        color_hex: "#2f5bc8",
        parts: [
          { part_id: 1, filename: "frame.stl", unit_indices: [0, 1] },
          { part_id: 2, filename: null, unit_indices: [0] },
        ],
      }),
      block("q1", "queued", 1, {
        build_name: "Synthetic kit",
        profile_id: 1,
        filename: "panels.gcode",
        estimated_duration_seconds: 3000,
        grams: 40,
        grams_basis: "estimated",
      }),
      block("q2", "queued", 2, { filename: "spare.gcode" }),
    ]),
    row("trident", "Trident", "bed_to_clear", [block("bed:trident", "bed_to_clear", 0)]),
    row("micron", "Micron", "ready", []),
  ],
};

function core() {
  const base = fakeCore(3);
  return (pathname, request) =>
    pathname === "/api/v2/schedule" ? { status: 200, body: SCHEDULE } : base(pathname, request);
}

async function check(browser, origin, viewport) {
  const size = `${viewport.width}x${viewport.height}`;
  const context = await browser.newContext({ viewport, reducedMotion: "reduce" });
  const page = await context.newPage();
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message));
  const problems = [];
  try {
    await page.goto(`${origin}/schedule`, { waitUntil: "load" });
    const first = page.getByRole("button", { name: /^Plate 1 · 42% · Voron 2\.4 · / });
    const queued = page.getByRole("button", { name: /^Plate 2 · Progress not recorded · Voron/ });
    await first.waitFor({ timeout: 20_000 });
    const collapsed = await overflow(page);
    if (collapsed > 0) problems.push(`Schedule overflows sideways by ${collapsed}px`);

    const scrollBefore = await page.evaluate(() => globalThis.scrollY);
    await first.focus();
    await page.keyboard.press("Enter");
    if ((await first.getAttribute("aria-expanded")) !== "true")
      problems.push("Enter did not expand");
    const region = page.getByRole("region", { name: /^Plate 1 · 42% · Voron/ });
    if (!(await region.isVisible())) problems.push("plate region not visible after Enter");
    if ((await page.evaluate(() => globalThis.scrollY)) !== scrollBefore) {
      problems.push("expanding moved the scroll position");
    }
    if (!page.url().endsWith("/schedule"))
      problems.push(`expanding changed the route to ${page.url()}`);
    // The swatch is data, so it keeps its real colour under forced colours.
    await page.emulateMedia({ forcedColors: "active" });
    const forced = await region
      .locator(".pp-filament-swatch")
      .evaluate((el) => globalThis.getComputedStyle(el).forcedColorAdjust);
    await page.emulateMedia({ forcedColors: "none" });
    if (forced !== "none") problems.push(`swatch forced-color-adjust is ${forced}`);
    const durations = await region.evaluate((el) => {
      const style = globalThis.getComputedStyle(el);
      return [style.animationDuration, style.animationName];
    });
    if (durations[0] !== "0s" && durations[1] !== "none") {
      problems.push(`reduced motion left the animation ${durations.join(", ")}`);
    }
    const expanded = await overflow(page);
    if (expanded > 0) problems.push(`expanded Schedule overflows sideways by ${expanded}px`);
    const violations = await axeViolations(page);
    if (violations.length) problems.push(`axe with a plate expanded: ${violations.join(", ")}`);
    if (SHOTS)
      await page.screenshot({ path: path.join(SHOTS, `schedule-${size}.png`), fullPage: true });

    await queued.focus();
    await page.keyboard.press("Space");
    if ((await queued.getAttribute("aria-expanded")) !== "true")
      problems.push("Space did not expand");
    if ((await first.getAttribute("aria-expanded")) !== "false") {
      problems.push("plate 1 stayed open after plate 2 expanded");
    }
    await page
      .getByRole("region", { name: /^Plate 2 · / })
      .getByRole("link")
      .focus();
    await page.keyboard.press("Escape");
    if ((await queued.getAttribute("aria-expanded")) !== "false")
      problems.push("Esc did not collapse");
    const focused = await page.evaluate(() => globalThis.document.activeElement?.textContent);
    if (!focused?.startsWith("Plate 2 · ")) problems.push(`Esc left focus on ${focused}`);
    if (errors.length) problems.push(`page errors: ${errors.join("; ")}`);
  } finally {
    await context.close();
  }
  if (problems.length) throw new Error(`chromium ${size} schedule: ${problems.join("; ")}`);
  log(
    `PASS chromium ${size} schedule: 0px overflow, Enter/Space expand in place, one open, Esc returns focus, reduced motion, axe 0 violations`,
  );
}

const executablePath = chromiumExecutable();
if (!executablePath) {
  log("SKIP chromium: Chrome or Chromium not found; set PLAYWRIGHT_CHROMIUM_EXECUTABLE");
  process.exit(77);
}
const server = await serveDist({ core: core() });
const origin = `http://127.0.0.1:${server.address().port}`;
const browser = await chromium.launch({ headless: true, executablePath });
try {
  await check(browser, origin, { width: 1440, height: 900 });
  await check(browser, origin, { width: 390, height: 844 });
} finally {
  await browser.close();
  server.close();
}
