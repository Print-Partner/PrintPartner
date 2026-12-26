// A named group runs two sequences side by side. Only the first WebKit
// sequence uses the display. The long Send now checks get their own process.
import { spawn } from "node:child_process";
import { error } from "node:console";
import { once } from "node:events";
import process from "node:process";
import { URL, fileURLToPath } from "node:url";

const groups = {
  webkit: [
    [
      "font-requests.browser.mjs",
      "frame.browser.mjs",
      "builds.browser.mjs",
      "csp.browser.mjs",
      "plate-preview.browser.mjs",
    ],
    [
      "mobile-sheet.browser.mjs",
      "beds-expand.browser.mjs",
      "schedule.browser.mjs",
      "queue-move.browser.mjs",
    ],
  ],
  chromium: [
    ["send-now.browser.mjs"],
    [
      "reflow.browser.mjs",
      "fleet-spools.browser.mjs",
      "signed-out.browser.mjs",
      "phone-tables.browser.mjs",
    ],
  ],
};

async function runSequence(checks) {
  const statuses = [];
  for (const check of checks) {
    const script = fileURLToPath(new URL(check, import.meta.url));
    try {
      const child = spawn(process.execPath, [script], { stdio: "inherit" });
      const [code, signal] = await once(child, "close");
      if (signal) error(check, "terminated by", signal);
      statuses.push(code ?? 1);
    } catch (cause) {
      error(check, cause);
      statuses.push(1);
    }
  }
  return statuses;
}

const [group] = process.argv.slice(2);
if (group !== undefined && !Object.hasOwn(groups, group)) {
  throw new Error(`Unknown group ${group}; expected ${Object.keys(groups).join(" or ")}`);
}
// No group means the local command. Keep it serial, in the original order.
const sequences = group === undefined ? [Object.values(groups).flat(2)] : groups[group];
const statuses = (await Promise.all(sequences.map(runSequence))).flat();
// Report the first failure in script order, then a missing engine, then success.
process.exitCode = statuses.find((s) => s !== 0 && s !== 77) ?? (statuses.includes(77) ? 77 : 0);
