// Rust-only contract drift lane: the checked-in JSON schemas are the authority.
// Usage: node scripts/desktop-contracts/verify.mjs [RECEIPT-DIRECTORY]
import assert from "node:assert/strict";
import process from "node:process";
import { mkdirSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { spawnSync } from "node:child_process";
import { URL, fileURLToPath } from "node:url";

const web = fileURLToPath(new URL("../../", import.meta.url));
const repo = fileURLToPath(new URL("../../../", import.meta.url));
const base = process.argv[2] ?? tmpdir();
mkdirSync(base, { recursive: true });
const output = mkdtempSync(join(base, "pp-contracts-run-"));
const cargo = process.env.CARGO ?? "cargo";
const manifest = ["--locked", "--manifest-path", "rust/Cargo.toml"];
const checks = [];
function run(name, executable, args, cwd = repo) {
  const result = spawnSync(executable, args, { cwd, encoding: "utf8", maxBuffer: 64 * 1024 * 1024 });
  const log = `${result.stdout ?? ""}${result.stderr ?? ""}${result.error ? result.error.message : ""}`;
  writeFileSync(join(output, `${name}.log`), log);
  checks.push({ name, executable, args, exit: result.status });
  writeFileSync(join(output, "checks.json"), `${JSON.stringify(checks, null, 2)}\n`);
  assert.equal(result.status, 0, `${name}: ${log}`);
  process.stdout.write(`${name}: exit 0\n`);
}

run("wire-dtos", cargo, ["run", ...manifest, "-p", "pp-api-types", "--features", "codegen", "--bin", "generate-wire-dtos", "--", "--check"]);
run("rust-schema", cargo, ["run", ...manifest, "-p", "pp-api-types", "--features", "codegen", "--bin", "export-rust-contracts", "--", "--check", "web/scripts/rust-contracts/schemas.json"]);
run("rust-tests", cargo, ["test", ...manifest, "-p", "pp-api-types", "-p", "pp-contracts", "--features", "pp-api-types/codegen"]);
run("rust-client", process.execPath, ["scripts/rust-contracts/client.mjs", "--check"], web);
process.stdout.write(`PASS: wire DTOs, Rust schema, contract tests and rust-client match; receipts ${output}\n`);
