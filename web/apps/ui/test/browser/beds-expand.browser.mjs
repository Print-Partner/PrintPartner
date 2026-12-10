// Verifies GRE-2211 in real Chromium: on Today, each bed's plate expands in place from the
// keyboard, Esc collapses it and returns focus to its trigger, only one plate stays open,
// the page has no horizontal overflow at 1440x900 and 390x844, and reduced motion makes the
// expand instant. Run `npm run build` first. Exits 77 when no Chromium is installed.
import { log } from "node:console";
import process from "node:process";
import { chromium } from "playwright-core";
import { fakeCore } from "./coreFixture.mjs";
import { chromiumExecutable, serveDist } from "./harness.mjs";

const VIEWPORTS = [
  { width: 1440, height: 900 },
  { width: 390, height: 844 },
];

async function checkViewport(browser, url, viewport) {
  const context = await browser.newContext({ viewport, reducedMotion: "reduce" });
  const page = await context.newPage();
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message));
  const problems = [];
  const size = `${viewport.width}x${viewport.height}`;
  try {
    await page.goto(url, { waitUntil: "load" });
    const first = page.getByRole("button", { name: /^Plate 1 · / });
    const second = page.getByRole("button", { name: /^Plate 2 · / });
    await first.waitFor({ timeout: 20_000 });

    const scrollBefore = await page.evaluate(() => globalThis.scrollY);
    await first.focus();
    await page.keyboard.press("Enter");
    if ((await first.getAttribute("aria-expanded")) !== "true")
      problems.push("Enter did not expand");
    const region = page.getByRole("region", { name: /^Plate 1 · / });
    if (!(await region.isVisible())) problems.push("plate 1 region not visible after Enter");
    if (!(await region.getByText("Not recorded").first().isVisible())) {
      problems.push("expanded detail lacks the Not recorded fallback");
    }
    if ((await page.evaluate(() => globalThis.scrollY)) !== scrollBefore) {
      problems.push("expanding moved the scroll position");
    }
    if (!page.url().endsWith("/today"))
      problems.push(`expanding changed the route to ${page.url()}`);

    const durations = await region.evaluate((el) => {
      const style = globalThis.getComputedStyle(el);
      return [style.animationDuration, style.transitionDuration];
    });
    if (durations.some((d) => d !== "0s")) {
      problems.push(`reduced motion left durations ${durations.join(", ")}`);
    }

    const overflow = await page.evaluate(
      () =>
        globalThis.document.documentElement.scrollWidth -
        globalThis.document.documentElement.clientWidth,
    );
    if (overflow > 0) problems.push(`horizontal overflow of ${overflow}px while expanded`);

    await second.focus();
    await page.keyboard.press("Space");
    if ((await second.getAttribute("aria-expanded")) !== "true")
      problems.push("Space did not expand");
    if ((await first.getAttribute("aria-expanded")) !== "false") {
      problems.push("plate 1 stayed open after plate 2 expanded");
    }

    await page
      .getByRole("region", { name: /^Plate 2 · / })
      .getByRole("link")
      .focus();
    await page.keyboard.press("Escape");
    if ((await second.getAttribute("aria-expanded")) !== "false")
      problems.push("Esc did not collapse");
    const focused = await page.evaluate(() => globalThis.document.activeElement?.textContent);
    if (!focused?.startsWith("Plate 2 · ")) problems.push(`Esc left focus on ${focused}`);

    if (errors.length) problems.push(`page errors: ${errors.join("; ")}`);
  } finally {
    await context.close();
  }
  if (problems.length) throw new Error(`chromium ${size} beds-expand: ${problems.join("; ")}`);
  log(
    `PASS chromium ${size} beds-expand: Enter/Space expand, one open, Esc returns focus, no overflow, reduced motion 0s`,
  );
}

const executablePath = chromiumExecutable();
if (!executablePath) {
  log("SKIP chromium: Chrome or Chromium not found; set PLAYWRIGHT_CHROMIUM_EXECUTABLE");
  process.exit(77);
}
const server = await serveDist({ core: fakeCore(3) });
const url = `http://127.0.0.1:${server.address().port}/today`;
const browser = await chromium.launch({ headless: true, executablePath });
try {
  for (const viewport of VIEWPORTS) await checkViewport(browser, url, viewport);
} finally {
  await browser.close();
  server.close();
}
