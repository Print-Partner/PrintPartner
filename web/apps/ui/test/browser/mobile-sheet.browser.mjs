// Verifies GRE-2216 in real Chromium. At 390x844, Farm (printers and the send queue) and
// Today are one column with no horizontal overflow; a printer's and a send's details open
// in a bottom sheet across the full width, which keeps Tab and Shift+Tab inside; Escape and a
// downward swipe on the handle close it and return focus to the row; and axe finds no WCAG 2.2 AA violation with it open. At
// 1440x900 the same details open as a full-height side panel on the right. Run
// `npm run build` first. Standalone: `node test/browser/mobile-sheet.browser.mjs`. Exits 77
// when no Chromium is installed.
import { log } from "node:console";
import { createRequire } from "node:module";
import process from "node:process";
import { chromium } from "playwright-core";
import { fakeCore } from "./coreFixture.mjs";
import { chromiumExecutable, serveDist } from "./harness.mjs";

const AXE = createRequire(import.meta.url).resolve("axe-core/axe.min.js");
const TAGS = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"];
const PHONE = { width: 390, height: 844 };
const DESKTOP = { width: 1440, height: 900 };

const overflow = (page) =>
  page.evaluate(
    () =>
      globalThis.document.documentElement.scrollWidth -
      globalThis.document.documentElement.clientWidth,
  );
/** How many distinct left edges a row's cells start from: 1 when it is stacked. */
const columnCount = (row) =>
  row.evaluate((element) => {
    const cells = [...element.children].map((cell) => cell.getBoundingClientRect());
    return new Set(cells.filter((r) => r.width > 0).map((r) => Math.round(r.left))).size;
  });
/** Pairs of Today's sections, beds, printers or tasks that sit side by side, not stacked. */
const sideBySide = (page) =>
  page.evaluate(() => {
    const blocks = [
      ...globalThis.document.querySelectorAll("main section, main .pp-beds > li, main ol > li"),
    ];
    const boxes = blocks.map((block) => block.getBoundingClientRect());
    const name = (block) =>
      block.ariaLabel ?? (block.querySelector("h2, h3") ?? block).textContent.slice(0, 40);
    return blocks.flatMap((block, i) =>
      blocks.slice(i + 1).flatMap((other, offset) => {
        const [a, b] = [boxes[i], boxes[i + 1 + offset]];
        const level = a.top < b.bottom && b.top < a.bottom && a.height > 0 && b.height > 0;
        return !block.contains(other) && level ? [`${name(block)} | ${name(other)}`] : [];
      }),
    );
  });
const focusedText = (page) =>
  page.evaluate(() => globalThis.document.activeElement?.textContent?.trim() ?? null);

async function sheetBox(page, name) {
  const sheet = page.getByRole("dialog", { name });
  await sheet.waitFor({ timeout: 10_000 });
  // Let the enter transition settle before measuring.
  await page.waitForTimeout(300);
  return sheet.boundingBox();
}

async function axeViolations(page) {
  await page.addScriptTag({ path: AXE });
  return page.evaluate(async (tags) => {
    const results = await globalThis.axe.run(globalThis.document, {
      runOnly: { type: "tag", values: tags },
    });
    return results.violations.map((v) => `${v.id} (${v.nodes.length})`);
  }, TAGS);
}

/**
 * Tab from the last control and Shift+Tab from the first must stay in the dialog and wrap
 * to its other end. Returns the problems found.
 */
async function trapProblems(page, name) {
  const sheet = page.getByRole("dialog", { name });
  const controls = sheet.locator("a[href], button, input, select, textarea, [tabindex='0']");
  const last = (await controls.count()) - 1;
  const focused = () =>
    controls.evaluateAll((all) => all.indexOf(globalThis.document.activeElement));
  const problems = [];
  await controls.last().focus();
  await page.keyboard.press("Tab");
  const next = await focused();
  if (next !== 0) problems.push(`Tab from the last control went to control ${next}, not 0`);
  await controls.first().focus();
  await page.keyboard.press("Shift+Tab");
  const back = await focused();
  if (back !== last) problems.push(`Shift+Tab from the first went to control ${back}, not ${last}`);
  return problems;
}

async function swipeDown(page, handle) {
  const box = await handle.boundingBox();
  const x = box.x + box.width / 2;
  const y = box.y + box.height / 2;
  await page.mouse.move(x, y);
  await page.mouse.down();
  await page.mouse.move(x, y + 60, { steps: 4 });
  await page.mouse.move(x, y + 160, { steps: 4 });
  await page.mouse.up();
}

async function checkPhone(browser, origin) {
  const context = await browser.newContext({ viewport: PHONE, reducedMotion: "reduce" });
  const page = await context.newPage();
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message));
  const problems = [];
  try {
    await page.goto(`${origin}/farm`, { waitUntil: "load" });
    const printers = page.getByRole("table", { name: "Printers" });
    await printers.waitFor({ timeout: 20_000 });
    const queue = page.getByRole("grid", { name: "Send queue" });
    await queue.waitFor({ timeout: 20_000 });
    const farmOverflow = await overflow(page);
    if (farmOverflow > 0) problems.push(`Farm overflows sideways by ${farmOverflow}px`);
    const columns = await columnCount(printers.locator("tbody tr").first());
    if (columns !== 1) problems.push(`a printer row spans ${columns} columns, not one`);
    const queueColumns = await columnCount(queue.locator("tbody tr").first());
    if (queueColumns !== 1) problems.push(`a queue row spans ${queueColumns} columns, not one`);

    const opener = printers.getByRole("button").first();
    const printerName = (await opener.textContent()).trim();
    await opener.focus();
    await page.keyboard.press("Enter");
    const box = await sheetBox(page, printerName);
    if (Math.round(box.x) !== 0 || Math.round(box.width) !== PHONE.width) {
      problems.push(`phone sheet is ${box.width}px wide at x=${box.x}, not the full width`);
    }
    if (Math.abs(box.y + box.height - PHONE.height) > 1) {
      problems.push(`phone sheet ends at ${box.y + box.height}, not the bottom edge`);
    }
    const inside = await page
      .getByRole("dialog", { name: printerName })
      .evaluate((sheet) => sheet.contains(globalThis.document.activeElement));
    if (!inside) problems.push("focus did not move into the sheet");
    problems.push(...(await trapProblems(page, printerName)));
    const sheetOverflow = await overflow(page);
    if (sheetOverflow > 0) problems.push(`open sheet overflows sideways by ${sheetOverflow}px`);
    const violations = await axeViolations(page);
    if (violations.length) problems.push(`axe with the sheet open: ${violations.join(", ")}`);

    await page.keyboard.press("Escape");
    await page.getByRole("dialog").waitFor({ state: "detached" });
    await page.waitForTimeout(50);
    if ((await focusedText(page)) !== printerName) {
      problems.push(`Escape left focus on ${await focusedText(page)}`);
    }

    await opener.click();
    await sheetBox(page, printerName);
    await swipeDown(page, page.locator(".pp-sheet-handle"));
    await page.getByRole("dialog").waitFor({ state: "detached", timeout: 5_000 });
    await page.waitForTimeout(50);
    if ((await focusedText(page)) !== printerName) {
      problems.push(`swipe-down left focus on ${await focusedText(page)}`);
    }

    const job = queue.getByRole("button").first();
    const file = (await job.textContent()).trim();
    await job.click();
    const jobBox = await sheetBox(page, file);
    if (Math.round(jobBox.width) !== PHONE.width) problems.push("job sheet is not full width");
    const jobOverflow = await overflow(page);
    if (jobOverflow > 0) problems.push(`job sheet overflows sideways by ${jobOverflow}px`);
    await page.keyboard.press("Escape");
    await page.getByRole("dialog").waitFor({ state: "detached" });

    await page.goto(`${origin}/today`, { waitUntil: "load" });
    await page.locator("h1").waitFor({ timeout: 20_000 });
    await page.waitForFunction(() => !globalThis.document.querySelector("[aria-busy=true]"), null, {
      timeout: 20_000,
    });
    // Each list has its own read, and stacking needs two rows to compare.
    for (const name of ["Tonight's printers", "Ranked tasks"]) {
      const rows = page.getByRole("list", { name }).getByRole("listitem");
      await rows.nth(1).waitFor({ timeout: 20_000 });
    }
    const todayOverflow = await overflow(page);
    if (todayOverflow > 0) problems.push(`Today overflows sideways by ${todayOverflow}px`);
    const beside = await sideBySide(page);
    if (beside.length) problems.push(`Today sets blocks side by side: ${beside.join("; ")}`);

    if (errors.length) problems.push(`page errors: ${errors.join("; ")}`);
  } finally {
    await context.close();
  }
  if (problems.length) throw new Error(`chromium 390x844 mobile-sheet: ${problems.join("; ")}`);
  log(
    "PASS chromium 390x844 mobile-sheet: Farm, Queue and Today one column with 0px overflow; bottom sheet full width and traps focus; Escape and swipe-down return focus; axe 0 violations",
  );
}

async function checkDesktop(browser, origin) {
  const context = await browser.newContext({ viewport: DESKTOP, reducedMotion: "reduce" });
  const page = await context.newPage();
  const problems = [];
  try {
    await page.goto(`${origin}/farm`, { waitUntil: "load" });
    const printers = page.getByRole("table", { name: "Printers" });
    await printers.waitFor({ timeout: 20_000 });
    const opener = printers.getByRole("button").first();
    const name = (await opener.textContent()).trim();
    await opener.click();
    const box = await sheetBox(page, name);
    if (Math.abs(box.x + box.width - DESKTOP.width) > 1) problems.push("panel is not on the right edge");
    if (Math.round(box.y) !== 0 || Math.abs(box.height - DESKTOP.height) > 1) {
      problems.push(`panel is ${box.height}px tall at y=${box.y}, not full height`);
    }
    if (box.width >= DESKTOP.width / 2) problems.push(`panel is ${box.width}px wide`);
    if (await page.locator(".pp-sheet-handle").isVisible()) problems.push("handle shows on desktop");
  } finally {
    await context.close();
  }
  if (problems.length) throw new Error(`chromium 1440x900 mobile-sheet: ${problems.join("; ")}`);
  log("PASS chromium 1440x900 mobile-sheet: details open as a full-height right panel");
}

const executablePath = chromiumExecutable();
if (!executablePath) {
  log("SKIP chromium: Chrome or Chromium not found; set PLAYWRIGHT_CHROMIUM_EXECUTABLE");
  process.exit(77);
}
const server = await serveDist({ core: fakeCore(3) });
const origin = `http://127.0.0.1:${server.address().port}`;
const browser = await chromium.launch({ headless: true, executablePath });
try {
  await checkPhone(browser, origin);
  await checkDesktop(browser, origin);
} finally {
  await browser.close();
  server.close();
}
