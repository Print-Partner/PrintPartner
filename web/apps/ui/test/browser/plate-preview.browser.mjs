// Verifies GTK-02 in real Chromium and WebKitGTK with WebGL forced off: the Production tab
// renders the inline SVG plate preview and its text equivalent with zero <canvas> elements
// and zero console or page errors. Run `npm run build` first.
import { log } from "node:console";
import process from "node:process";
import { chromium } from "playwright-core";
import { fakeCore } from "./coreFixture.mjs";
import { chromiumExecutable, runWebKitGtk as launchWebKitGtk, serveDist } from "./harness.mjs";

const INIT = `
  window.__pageErrors = [];
  window.addEventListener("error", (event) => {
    window.__pageErrors.push(event.message || String(event.error));
  });
  window.addEventListener("unhandledrejection", (event) => {
    window.__pageErrors.push(String(event.reason));
  });
  const originalGetContext = HTMLCanvasElement.prototype.getContext;
  HTMLCanvasElement.prototype.getContext = function (type, ...rest) {
    if (typeof type === "string" && type.toLowerCase().includes("webgl")) {
      return null;
    }
    return originalGetContext.call(this, type, ...rest);
  };
`;

const PROBE = `
  const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
  const deadline = Date.now() + 20000;
  while (!document.querySelector('[data-plate-preview] svg[role="img"]')) {
    if (Date.now() > deadline) throw new Error("SVG plate preview did not render");
    await sleep(50);
  }
  await document.fonts.ready;
  await sleep(150);

  const probeCanvas = document.createElement("canvas");
  const webgl1 = probeCanvas.getContext("webgl");
  const webgl2 = probeCanvas.getContext("webgl2");
  const svg = document.querySelector('[data-plate-preview] svg[role="img"]');
  const rect = svg.getBoundingClientRect();
  const unitTokens = [...svg.querySelectorAll("[data-unit-token]")].map((el) =>
    el.getAttribute("data-unit-token"),
  );
  const describedBy = svg.getAttribute("aria-describedby");
  const textEquivalent = describedBy ? document.getElementById(describedBy)?.textContent ?? "" : "";
  return JSON.stringify({
    webglDisabled: webgl1 === null && webgl2 === null,
    canvasCount: document.querySelectorAll("canvas").length,
    viewBox: svg.getAttribute("viewBox"),
    width: Math.round(rect.width),
    height: Math.round(rect.height),
    unitCount: unitTokens.length,
    textEquivalent,
    errors: window.__pageErrors,
  });
`;

async function runChromium(url) {
  const executablePath = chromiumExecutable();
  if (!executablePath) {
    return { skip: "Chrome or Chromium not found; set PLAYWRIGHT_CHROMIUM_EXECUTABLE" };
  }
  const browser = await chromium.launch({
    headless: true,
    executablePath,
    args: ["--disable-webgl", "--disable-webgl2"],
  });
  try {
    const page = await (await browser.newContext()).newPage();
    await page.addInitScript(INIT);
    await page.goto(url, { waitUntil: "load" });
    const report = JSON.parse(
      await page.evaluate(
        (source) => new (Object.getPrototypeOf(async () => {}).constructor)(source)(),
        PROBE,
      ),
    );
    return { report };
  } finally {
    await browser.close();
  }
}

async function runWebKitGtk(url) {
  const outcome = await launchWebKitGtk(
    "webkitgtk-csp.py",
    ["--disable-webgl", url, INIT, PROBE],
    60_000,
  );
  return outcome.skip ? outcome : { report: JSON.parse(outcome.stdout) };
}

function check(engine, { report }) {
  const problems = [];
  if (!report.webglDisabled) problems.push("WebGL was not forced off");
  if (report.canvasCount !== 0) problems.push(`expected 0 <canvas>, found ${report.canvasCount}`);
  if (report.viewBox !== "0 0 180000 180000") problems.push(`unexpected viewBox ${report.viewBox}`);
  if (!(report.width > 0 && report.height > 0)) {
    problems.push(`SVG has zero size (${report.width}x${report.height})`);
  }
  if (report.unitCount !== 2)
    problems.push(`expected 2 placed unit shapes, found ${report.unitCount}`);
  if (!report.textEquivalent.includes("fixture_bracket.stl")) {
    problems.push("text equivalent missing fixture_bracket.stl");
  }
  if (!report.textEquivalent.includes("fixture_gear.stl")) {
    problems.push("text equivalent missing fixture_gear.stl");
  }
  if (report.errors.length) problems.push(`page errors: ${report.errors.join("; ")}`);
  if (problems.length) throw new Error(`${engine} plate preview: ${problems.join("; ")}`);
  log(
    `PASS ${engine} plate-preview (WebGL off): SVG ${report.width}x${report.height}px ` +
      `viewBox=${report.viewBox}, ${report.unitCount} placed units, text equivalent present, 0 canvases`,
  );
}

const server = await serveDist({ core: fakeCore(3) });
const url = `http://127.0.0.1:${server.address().port}/builds/3/production`;
try {
  for (const [engine, run] of [
    ["chromium", runChromium],
    ["webkitgtk", runWebKitGtk],
  ]) {
    const outcome = await run(url);
    if (outcome.skip) {
      log(`SKIP ${engine}: ${outcome.skip}`);
      process.exitCode = 77;
      continue;
    }
    check(engine, outcome);
  }
} finally {
  server.close();
}
