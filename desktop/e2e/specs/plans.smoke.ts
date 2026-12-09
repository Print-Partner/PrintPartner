import { browser, expect } from "@wdio/globals";
import { createHash, randomBytes } from "node:crypto";
import { mkdirSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { PNG } from "pngjs";
import {
  exePath,
  launcherPid,
  readStartIdentity,
  recordDescendants,
  requestSignal,
} from "../src/owned-lifecycle.ts";

function outputDir(): string {
  const dir = process.env.GRE492_OUTPUT;
  if (!dir) {
    throw new Error("GRE492_OUTPUT is required");
  }
  return dir;
}

function sha256(bytes: Buffer): string {
  return createHash("sha256").update(bytes).digest("hex");
}

async function heading(): Promise<string> {
  return browser.$("h1").getText();
}

async function waitForHeading(text: string): Promise<void> {
  await browser.waitUntil(async () => (await heading()) === text, {
    timeout: 60000,
    timeoutMsg: `expected the native heading ${text}`,
  });
}

// A new Rust-owned library opens at the replacement UI's first-run form.
// Create a disposable owner with a random password that is never written down.
async function completeFirstRun(): Promise<void> {
  await waitForHeading("Set up Print Partner");
  const password = randomBytes(18).toString("base64url");
  await browser.$('input[name="email"]').setValue("desktop-smoke@example.invalid");
  await browser.$('input[name="password"]').setValue(password);
  await browser.$('input[name="confirm"]').setValue(password);
  await browser.$('button[type="submit"]').click();
}

function pngFacts(bytes: Buffer): {
  width: number;
  height: number;
  distinctColors: number;
  center: [number, number, number, number];
} {
  const png = PNG.sync.read(bytes);
  const colors = new Set<string>();
  const step = Math.max(1, Math.floor((png.width * png.height) / 4000));
  for (let index = 0; index < png.width * png.height; index += step) {
    const offset = index * 4;
    colors.add(
      `${png.data[offset]},${png.data[offset + 1]},${png.data[offset + 2]},${png.data[offset + 3]}`,
    );
  }
  const x = Math.floor(png.width / 2);
  const y = Math.floor(png.height / 2);
  const center = (y * png.width + x) * 4;
  return {
    width: png.width,
    height: png.height,
    distinctColors: colors.size,
    center: [png.data[center] ?? 0, png.data[center + 1] ?? 0, png.data[center + 2] ?? 0, png.data[center + 3] ?? 0],
  };
}


describe("native desktop", () => {
  before(async () => {
    const window = await browser.getWindowHandle();
    expect(window).toBe("main");
    // Select through WebDriver. The product intentionally exposes no global native IPC API.
    await browser.switchToWindow(window);
  });
  it("refuses a signal to an unowned pid", () => {
    const before = readStartIdentity(1);
    expect(before).not.toBeNull();
    expect(requestSignal(1, "SIGTERM")).toBe("refused");
    expect(readStartIdentity(1)).toBe(before);
  });

  it("creates the owner, then opens Today, Settings and Builds", async () => {
    await completeFirstRun();
    await waitForHeading("Today");
    const today = new URL(await browser.getUrl());
    expect(today.pathname).toBe("/today");
    expect(today.search).not.toContain("token=");

    await browser.$('nav[aria-label="Main"] a[href="/settings"]').click();
    await waitForHeading("Settings");

    await browser.$('nav[aria-label="Main"] a[href="/builds"]').click();
    await waitForHeading("Builds");
    const builds = new URL(await browser.getUrl());
    expect(builds.pathname).toBe("/builds");

    const launcher = launcherPid();
    expect(launcher).not.toBeNull();
    if (launcher === null) {
      return;
    }
    const binary = process.env.GRE492_APP_BINARY;
    if (!binary) throw new Error("GRE492_APP_BINARY is required");
    expect(exePath(launcher)).toBe(realpathSync(binary));
    const runningBinarySha256 = sha256(readFileSync(`/proc/${launcher}/exe`));
    expect(runningBinarySha256).toBe(sha256(readFileSync(binary)));
    const descendants = recordDescendants(launcher);
    // The desktop runtime is Rust only: the stage ships no Node, and no Node
    // process runs under the app.
    const nodeDescendants = descendants.filter((pid) => /(^|\/)node(\.exe)?$/.test(exePath(pid) ?? ""));
    expect(nodeDescendants).toEqual([]);

    mkdirSync(outputDir(), { recursive: true });
    const screenshotPath = `${outputDir()}/builds.png`;
    await browser.saveScreenshot(screenshotPath);
    const bytes = readFileSync(screenshotPath);
    const pixels = pngFacts(bytes);
    expect(pixels.width).toBeGreaterThan(100);
    expect(pixels.height).toBeGreaterThan(100);
    expect(pixels.distinctColors).toBeGreaterThan(8);
    const receipt = {
      pathname: builds.pathname,
      heading: "Builds",
      todayPath: today.pathname,
      windowHandle: await browser.getWindowHandle(),
      launcherPid: launcher,
      launcherStartIdentity: readStartIdentity(launcher),
      runningBinarySha256,
      descendantPids: descendants,
      screenshotPath,
      screenshotSha256: sha256(bytes),
      pixels,
    };
    writeFileSync(`${outputDir()}/builds-receipt.json`, `${JSON.stringify(receipt, null, 2)}\n`);
  });

});
