// @vitest-environment node
import { spawnSync } from "node:child_process";
import { copyFileSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

const browser = fileURLToPath(new URL("./browser/", import.meta.url));
const scripts = readdirSync(browser).filter((name) => name.endsWith(".browser.mjs"));

// Exercise the real launcher with stand-ins. The two leaders cannot finish until
// both have started, so a serial runner fails without relying on a speed threshold.
function run(group: string[], outcomes: Record<string, string> = {}) {
  const dir = mkdtempSync(join(tmpdir(), "pp-browser-groups-"));
  try {
    copyFileSync(join(browser, "all.mjs"), join(dir, "all.mjs"));
    const pair = group[0] === "webkit" ? ["font-requests", "mobile-sheet"] : ["send-now", "reflow"];
    for (const script of scripts) {
      const name = script.split(".")[0];
      const partner = pair.find((other) => other !== name);
      const barrier = group.length && pair.includes(name) ? `
        writeFileSync("${name}", "");
        for (let i = 0; i < 200 && !existsSync("${partner}"); i++) await delay(10);
        if (!existsSync("${partner}")) throw Error("checks did not overlap");
      ` : "";
      writeFileSync(join(dir, script), `
        import { existsSync, writeFileSync } from "node:fs";
        import { setTimeout as delay } from "node:timers/promises";
        console.log("${script}");
        ${barrier}
        ${outcomes[name] ?? ""}
      `);
    }
    const result = spawnSync(process.execPath, ["all.mjs", ...group], {
      cwd: dir, encoding: "utf8", timeout: 15_000,
    });
    expect(result.error).toBeUndefined();
    return { status: result.status, names: result.stdout.trim().split("\n").filter(Boolean) };
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

it("runs each browser script once, with two independent starts per hosted group", () => {
  const webkit = run(["webkit"]);
  const chromium = run(["chromium"]);
  expect([webkit.status, chromium.status]).toEqual([0, 0]);
  expect([...webkit.names, ...chromium.names].sort()).toEqual(scripts);
  const local = run([]);
  expect(local.status).toBe(0);
  expect(local.names.sort()).toEqual(scripts);
  expect(run(["unknown"])).toEqual({ status: 1, names: [] });
});

it("finishes the group and reports a failure before a skip, including a killed child", () => {
  const skip = { "send-now": "process.exit(77)" };
  const skipped = run(["chromium"], skip);
  expect(skipped.status).toBe(77);
  const failed = run(["chromium"], { ...skip, reflow: "process.exit(12)" });
  expect(failed.status).toBe(12);
  expect(failed.names.sort()).toEqual(skipped.names.sort());
  const killed = run(["chromium"], { ...skip, reflow: "process.kill(process.pid)" });
  expect(killed.status).toBe(1);
  expect(killed.names.sort()).toEqual(skipped.names);
});
