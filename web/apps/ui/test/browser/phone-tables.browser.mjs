// Verifies GRE-2576 in real Chromium. At 390 and 320 px wide, the Builds list, the Library's
// Sources, a Build's Sources and a Plan's Parts are one card per row: no word breaks that fits on a line, each
// value says what it is, nothing scrolls sideways, and axe finds no WCAG 2.2 AA violation. At
// 1440 px they are tables. Synthetic data only. Run `npm run build` first. Standalone:
// `node test/browser/phone-tables.browser.mjs [screenshot-dir]`. Exits 77 without Chromium.
import { log } from "node:console";
import path from "node:path";
import process from "node:process";
import { chromium } from "playwright-core";
import { fakeCore } from "./coreFixture.mjs";
import { axeViolations, chromiumExecutable, pageOverflow, serveDist } from "./harness.mjs";

const SHOTS = process.argv[2];
const source = (id, name, extra = {}) => ({
  id,
  name,
  url: `https://example.com/${id}.git`,
  source_kind: "github",
  source_type: "kit",
  role: "primary",
  category: "Frames",
  branch: "main",
  tag: null,
  local_path: null,
  content_available: true,
  last_synced_at: "2026-11-05T10:00:00.000Z",
  last_commit_sha: "0123456789abcdef0123456789abcdef01234567",
  current_source_revision_id: 40 + id,
  docs_url: null,
  manifest_community_slug: null,
  metadata: null,
  naming_use_defaults: true,
  update_status: "updates_available",
  update_checked_at: null,
  doc_count: 0,
  ...extra,
});
const BODIES = {
  "/api/v1/sources": {
    sources: [
      source(1, "Fixture frame kit"),
      source(2, "Fixture printed parts", { source_kind: "zip", update_status: null }),
    ],
  },
  "/api/v1/sources/activity": {
    events: [
      {
        id: 9,
        at: "2026-11-06T09:00:00.000Z",
        kind: "source.sync_failed",
        source_id: 1,
        source_name: "Fixture frame kit",
        detail: "network unreachable",
      },
    ],
  },
};
const BUILDS = 100;
const base = fakeCore(BUILDS);
// Every second Build's name takes some lines more than a card's usual height allows for.
const profiles = base("/api/v2/plans").body.profiles.map((build, index) =>
  index % 2 ? { ...build, name: `${build.name} ${"with a long name ".repeat(8)}` } : build,
);
const core = (pathname, request) => {
  if (BODIES[pathname]) return { status: 200, body: BODIES[pathname] };
  if (pathname === "/api/v2/plans") return { status: 200, body: { profiles } };
  return base(pathname, request);
};

/** Words that go on over a line although they fit on one, and cells without their name. */
const cellProblems = (table) =>
  table.evaluate((element) => {
    const { document, NodeFilter } = globalThis;
    const problems = [];
    for (const cell of element.querySelectorAll("tbody :is(th, td)")) {
      const texts = document.createTreeWalker(cell, NodeFilter.SHOW_TEXT);
      const width = cell.clientWidth;
      while (texts.nextNode()) {
        for (const { index, 0: word } of texts.currentNode.data.matchAll(/\S+/g)) {
          const range = document.createRange();
          range.setStart(texts.currentNode, index);
          range.setEnd(texts.currentNode, index + word.length);
          const boxes = [...range.getClientRects()];
          const length = boxes.reduce((sum, box) => sum + box.width, 0);
          if (new Set(boxes.map((box) => Math.round(box.top))).size > 1 && length < width)
            problems.push(`"${word}" breaks`);
        }
      }
      const [first] = cell.getClientRects();
      const isOwnLine =
        Math.round(first?.left ?? 0) === Math.round(element.getClientRects()[0].left);
      if (!isOwnLine) problems.push(`"${cell.textContent}" is beside another cell`);
      const label = globalThis.getComputedStyle(cell, "::before").content;
      const isNamed = cell.matches("th") || cell.querySelector("label") || label !== "none";
      if ((cell.textContent || cell.querySelector("input")) && !isNamed)
        problems.push(`"${cell.textContent}" has no name`);
    }
    return problems;
  });

/** Whether this is laid out as a table whose headings show. */
const isTable = (table) =>
  table.evaluate((element) => {
    const { display } = globalThis.getComputedStyle(element);
    const heading = element.tHead.getBoundingClientRect();
    return display === "table" && heading.width > 100 && heading.height > 10;
  });

/** The keys that move between Builds, after which the focused one is not on the screen. */
async function lostFocus(page, table) {
  const lost = [];
  await table.getByRole("link").first().focus();
  for (const key of ["End", "Home", "End", "ArrowUp"]) {
    await page.keyboard.press(key);
    await page.waitForTimeout(200);
    const isSeen = await page.evaluate(() => {
      const { top, bottom } = globalThis.document.activeElement.getBoundingClientRect();
      return top >= 0 && bottom <= globalThis.innerHeight;
    });
    if (!isSeen) lost.push(`${key} leaves the focused Build off the screen`);
  }
  return lost;
}

const executablePath = chromiumExecutable();
if (!executablePath) {
  log("phone-tables: SKIP, no Chromium found.");
  process.exit(77);
}
const server = await serveDist({ core });
const origin = `http://127.0.0.1:${server.address().port}`;
const browser = await chromium.launch({ executablePath });
const TABLES = [
  ["/builds", "Builds"],
  ["/library", "Sources"],
  ["/builds/3/sources", "Build Sources"],
  ["/builds/3/plan", "Parts"],
];
try {
  for (const width of [390, 320, 1440])
    for (const [address, name] of TABLES) {
      const context = await browser.newContext({
        viewport: { width, height: 844 },
        reducedMotion: "reduce",
      });
      const page = await context.newPage();
      await page.goto(origin + address);
      // The Plan's table has no name of its own; its heading says Parts.
      const table =
        name === "Parts" ? page.getByRole("table") : page.getByRole("table", { name, exact: true });
      await table.locator("tbody tr").first().waitFor({ timeout: 20_000 });
      // Such as the revision in a Build's Sources, which a second read brings.
      await page.waitForFunction(
        (element) => !/\bLoading\b/.test(element.textContent),
        await table.elementHandle(),
      );
      await page.evaluate(() => globalThis.document.fonts.ready);
      const problems = [];
      const over = await pageOverflow(page);
      if (over > 0) problems.push(`scrolls sideways by ${over}px`);
      if (width < 1000) problems.push(...(await cellProblems(table)));
      else if (!(await isTable(table))) problems.push("is not a table with headings");
      problems.push(...(await axeViolations(page)));
      if (name === "Builds") problems.push(...(await lostFocus(page, table)));
      if (SHOTS)
        await page.screenshot({
          path: path.join(SHOTS, `${name.replace(" ", "-").toLowerCase()}-${width}.png`),
        });
      log(
        `phone-tables: ${problems.length ? "FAIL" : "ok"} ${name} at ${width} ${problems.join("; ")}`,
      );
      if (problems.length) process.exitCode = 1;
      await context.close();
    }
} finally {
  await browser.close();
  server.close();
}
