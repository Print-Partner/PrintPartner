// Runs every browser check even when an earlier one skips or fails, then exits with the
// worst status: a failure's code beats 77 (an engine was missing, so SKIP), which beats 0.
// With a group's name it runs only that group. Web CI gives each group its own runner, so
// keep them about as long as each other. Only the `webkit` group opens WebKitGTK.
import { spawnSync } from "node:child_process";
import process from "node:process";
import { URL, fileURLToPath } from "node:url";

const groups = {
  webkit: [
    "font-requests.browser.mjs",
    "frame.browser.mjs",
    "builds.browser.mjs",
    "csp.browser.mjs",
    "plate-preview.browser.mjs",
    "mobile-sheet.browser.mjs",
    "beds-expand.browser.mjs",
    "schedule.browser.mjs",
    "queue-move.browser.mjs",
  ],
  chromium: [
    "send-now.browser.mjs",
    "reflow.browser.mjs",
    "fleet-spools.browser.mjs",
    "signed-out.browser.mjs",
    "phone-tables.browser.mjs",
  ],
};
const [group] = process.argv.slice(2);
if (group !== undefined && !Object.hasOwn(groups, group)) {
  throw new Error(`Unknown group ${group}; expected ${Object.keys(groups).join(" or ")}`);
}
const checks = group === undefined ? Object.values(groups).flat() : groups[group];
const statuses = checks.map((check) => {
  const script = fileURLToPath(new URL(check, import.meta.url));
  // A null status means the check was killed or never started: a failure.
  return spawnSync(process.execPath, [script], { stdio: "inherit" }).status ?? 1;
});
process.exitCode = statuses.find((s) => s !== 0 && s !== 77) ?? (statuses.includes(77) ? 77 : 0);
