#!/usr/bin/env node
// Runs a Node tool from the pre-cutover commit instead of the working tree, so
// it keeps working once web/apps/server is deleted (GRE-1115).
//
//   node scripts/pinned-node.mjs scripts/synthetic-dataset/generate.mts --seed 1138 /tmp/out
//
// The script path is relative to web/ at that commit. It runs with
// `--conditions=development --import tsx` from the caller's directory, so
// relative arguments keep their meaning. The pinned server, workspace packages
// and script come from `git archive`; third-party packages come from this
// checkout's web/node_modules. Keep PINNED_COMMIT equal to
// PRE_RETIREMENT_NODE_COMMIT in rust/crates/pp-storage/src/tests.rs and
// docs/history/README.md.
import { execFileSync, spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readdirSync, rmSync, symlinkSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";

export const PINNED_COMMIT = "4acbe1a9fbf478aafcbc2d7c13e9c08f3ca247f0";

const web = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const repo = resolve(web, "..");

// What the pinned tools import: the server, its workspace packages, the tools,
// and the autosave golden that storage-fixtures/prepare.mts reads.
const PINNED_PATHS = [
  "web/package.json",
  "web/tsconfig.base.json",
  "web/apps/server/package.json",
  "web/apps/server/src",
  "web/packages/contracts/package.json",
  "web/packages/contracts/src",
  "web/packages/domain/package.json",
  "web/packages/domain/src",
  "web/scripts/synthetic-dataset",
  "web/scripts/storage-fixtures",
  "fixtures/contracts/desktop/autosave-v1.json",
];

const WORKSPACE_PACKAGES = { contracts: "packages/contracts", domain: "packages/domain", server: "apps/server" };

export function materialize(root, commit = PINNED_COMMIT) {
  try {
    execFileSync("git", ["cat-file", "-e", `${commit}^{tree}`], { cwd: repo, stdio: "ignore" });
  } catch {
    throw new Error(`commit ${commit} is not in this clone; run rust/scripts/fetch-historical-schema-commits.sh`);
  }
  const archive = execFileSync("git", ["archive", "--format=tar", commit, "--", ...PINNED_PATHS], {
    cwd: repo,
    maxBuffer: 512 * 1024 * 1024,
  });
  execFileSync("tar", ["-x", "-C", root], { input: archive });
  const modules = join(root, "web/node_modules");
  const scope = join(modules, "@print-partner");
  mkdirSync(scope, { recursive: true });
  for (const entry of readdirSync(join(web, "node_modules"))) {
    if (entry !== "@print-partner") symlinkSync(join(web, "node_modules", entry), join(modules, entry));
  }
  for (const [name, path] of Object.entries(WORKSPACE_PACKAGES)) symlinkSync(join(root, "web", path), join(scope, name));
  return join(root, "web");
}

function main([script, ...args]) {
  if (!script) {
    process.stderr.write("usage: node scripts/pinned-node.mjs <script under web/ at the pinned commit> [args...]\n");
    return 2;
  }
  const root = mkdtempSync(join(tmpdir(), "pp-pinned-node-"));
  try {
    const pinnedWeb = materialize(root);
    const result = spawnSync(
      process.execPath,
      ["--conditions=development", "--import", "tsx", join(pinnedWeb, script), ...args],
      { stdio: "inherit" },
    );
    if (result.error) throw result.error;
    return result.status ?? 1;
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = main(process.argv.slice(2));
}
