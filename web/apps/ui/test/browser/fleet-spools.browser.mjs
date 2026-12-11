// Verifies GRE-2233 in real Chromium. At 390x844 the Farm screen with Fleet Spools is one
// column with no horizontal overflow, and the printer sheet's slot picker fits; at 1440x900
// the spools sit in a grid. axe finds no WCAG 2.2 AA violation on either. Synthetic spools
// only. Run `npm run build` first. Standalone: `node test/browser/fleet-spools.browser.mjs
// [screenshot-dir]`. Exits 77 when no Chromium is installed.
import { log } from "node:console";
import { createRequire } from "node:module";
import path from "node:path";
import process from "node:process";
import { chromium } from "playwright-core";
import { fakeCore } from "./coreFixture.mjs";
import { chromiumExecutable, serveDist } from "./harness.mjs";

const AXE = createRequire(import.meta.url).resolve("axe-core/axe.min.js");
const TAGS = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"];
const SHOTS = process.argv[2];

const spool = (id, extra) => ({
  spool_id: `spoolman:local:spool:${id}`,
  integration_id: "local",
  filament_id: `spoolman:local:filament:${id}`,
  name: `S-${id}`,
  vendor: "Synthetic",
  material: "PLA",
  color_hex: "#2f5bc8",
  remaining_grams: 620,
  initial_grams: 1000,
  location: "Shelf A",
  lot_nr: `LOT-${id}`,
  comment: null,
  last_used: null,
  loaded_on: [],
  ...extra,
});
const SPOOLS = {
  kind: "ready",
  integrations: [
    { id: "local", status: "read" },
    { id: "garage", status: "unreachable" },
  ],
  spools: [
    spool(11, { loaded_on: [{ printer_id: "voron", printer_name: "Voron 2.4", slot: 1 }] }),
    spool(12, { material: "PETG", color_hex: "#d94f30", remaining_grams: 85, location: "Dry box" }),
    spool(13, {
      name: null,
      color_hex: null,
      remaining_grams: null,
      initial_grams: null,
      location: null,
      lot_nr: null,
    }),
  ],
};

function core() {
  const base = fakeCore(3);
  return (pathname, request) => {
    if (pathname === "/api/v2/spools") return { status: 200, body: SPOOLS };
    if (pathname === "/api/v2/printers") {
      const answer = base(pathname, request);
      const printers = answer.body.printers.map((p) =>
        p.id === "voron"
          ? {
              ...p,
              loaded_filaments: [
                {
                  slot: 1,
                  filament_color_id: null,
                  label: "",
                  spool_id: SPOOLS.spools[0].spool_id,
                },
              ],
            }
          : p,
      );
      return { ...answer, body: { printers } };
    }
    const one = /^\/api\/v2\/printers\/([^/]+)$/.exec(pathname);
    if (one) {
      return {
        status: 200,
        body: {
          id: one[1],
          name: one[1],
          model: "Voron 2.4",
          integration_id: null,
          bed_width_mm: 350,
          bed_depth_mm: 350,
          bed_height_mm: 340,
          margin_mm: 5,
          max_filament_slots: 2,
        },
      };
    }
    return base(pathname, request);
  };
}

const overflow = (page) =>
  page.evaluate(
    () =>
      globalThis.document.documentElement.scrollWidth -
      globalThis.document.documentElement.clientWidth,
  );

async function axeViolations(page) {
  await page.addScriptTag({ path: AXE });
  return page.evaluate(async (tags) => {
    const results = await globalThis.axe.run(globalThis.document, {
      runOnly: { type: "tag", values: tags },
    });
    return results.violations.map((v) => `${v.id} (${v.nodes.length})`);
  }, TAGS);
}

async function check(browser, origin, viewport) {
  const size = `${viewport.width}x${viewport.height}`;
  const context = await browser.newContext({ viewport, reducedMotion: "reduce" });
  const page = await context.newPage();
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message));
  const problems = [];
  try {
    await page.goto(`${origin}/farm`, { waitUntil: "load" });
    const panel = page.getByRole("region", { name: "Fleet Spools" });
    await panel.getByRole("heading", { name: "S-11" }).waitFor({ timeout: 20_000 });
    const lefts = await panel
      .locator(".pp-spool")
      .evaluateAll(
        (cards) => new Set(cards.map((c) => Math.round(c.getBoundingClientRect().left))).size,
      );
    const wantColumns = viewport.width < 600 ? 1 : 3;
    if (lefts !== wantColumns) problems.push(`spools sit in ${lefts} columns, not ${wantColumns}`);
    const farmOverflow = await overflow(page);
    if (farmOverflow > 0) problems.push(`Farm overflows sideways by ${farmOverflow}px`);
    const violations = await axeViolations(page);
    if (violations.length) problems.push(`axe on Farm: ${violations.join(", ")}`);
    if (SHOTS) {
      await panel.scrollIntoViewIfNeeded();
      await panel.screenshot({ path: path.join(SHOTS, `fleet-spools-${size}.png`) });
    }

    await page
      .getByRole("table", { name: "Printers" })
      .getByRole("button", { name: "Voron 2.4" })
      .click();
    const sheet = page.getByRole("dialog", { name: "Voron 2.4" });
    const slot1 = sheet.getByRole("combobox", { name: "Slot 1" });
    await slot1.waitFor({ timeout: 10_000 });
    await page.waitForTimeout(300);
    const value = await slot1.inputValue();
    if (value !== "spoolman:local:spool:11") problems.push(`slot 1 shows ${value}, not spool 11`);
    const sheetOverflow = await sheet.evaluate((el) => el.scrollWidth - el.clientWidth);
    if (sheetOverflow > 0) problems.push(`sheet overflows sideways by ${sheetOverflow}px`);
    const sheetViolations = await axeViolations(page);
    if (sheetViolations.length) problems.push(`axe on sheet: ${sheetViolations.join(", ")}`);
    if (SHOTS) {
      await sheet.getByRole("group", { name: "Loaded filament" }).scrollIntoViewIfNeeded();
      await page.screenshot({ path: path.join(SHOTS, `slot-picker-${size}.png`) });
    }
    if (errors.length) problems.push(`page errors: ${errors.join("; ")}`);
  } finally {
    await context.close();
  }
  if (problems.length) throw new Error(`chromium ${size} fleet-spools: ${problems.join("; ")}`);
  log(
    `PASS chromium ${size} fleet-spools: 0px overflow, spool grid and slot picker fit, axe 0 violations`,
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
  await check(browser, origin, { width: 390, height: 844 });
  await check(browser, origin, { width: 1440, height: 900 });
} finally {
  await browser.close();
  server.close();
}
