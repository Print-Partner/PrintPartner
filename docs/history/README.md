# Historical archives

This directory preserves pre-cutover Node and compatibility reference records
archived under `GRE-1115` ([ADR 0010](../adr/0010-whole-runtime-cutover.md),
[Simplification after cutover](../architecture.md#simplification-after-cutover)).
Pages here are historical reference material, not active runtime authority.

- [Reviewed operation resource sets](reviewed-operation-resources.md): all 82
  reviewed operation resource unions, 8 Node-owned operations (69 participant
  IDs), and 10 `live_formats` entries preserved from the compatibility ownership
  manifest before RET-02 removes the manifest and gateway proxy code.

## Pre-cutover Node reference

Commit `4acbe1a9fbf478aafcbc2d7c13e9c08f3ca247f0` (2026-12-05, #2085) is the
retrievable pre-cutover Node source. The oracles that prove historical data
stays readable run from it. `web/apps/server`, `web/packages/contracts` and
`web/packages/domain` were deleted from the working tree in GRE-1115:

- The `pp-storage` schema-parity tests (`ticket_t_7_migrations*` in
  `rust/crates/pp-storage/src/tests.rs`, `PRE_RETIREMENT_NODE_COMMIT`) extract
  the Node server, `@print-partner/contracts`, `@print-partner/domain` and
  `web/scripts/storage-fixtures` from that commit with `git archive`. They
  still load third-party npm packages from `web/node_modules`.
- The source-artifact and source-archive checks in
  `.github/workflows/desktop-runtime.yml` check out that commit into
  `node-oracle/` and build its server there
  ([SourcePath replay](../../rust/tests/source-artifacts/source-path-replay.md)).
- `web/scripts/pinned-node.mjs` (`PINNED_COMMIT`) extracts the same sources
  plus `web/scripts/synthetic-dataset` and `web/scripts/storage-fixtures`, and
  runs those tools from them (`npm run fixture:synthetic`,
  `npm run fixture:synthetic:copy`, `npm run fixture:storage:*`, and the
  schema 31 fixture in `desktop-packaged-smoke.yml`). It also loads
  third-party packages from `web/node_modules`.

The root `web/package.json` declares the Node server's third-party
dependencies, at the versions the server used, and `zod` for the contracts
package, so `npm ci` installs them for these oracles. `web/knip.jsonc` lists
them as intentionally unused.

The Node parity generators (`fixtures/parity/*/generate.mjs`), the
`rust/crates/pp-storage/tests/fixtures/*-node.m*s` scripts that imported the
server, and `web/scripts/desktop-parity` were deleted with the server. Their
recorded outputs stay, and the Rust tests replay them. To regenerate one,
check out `4acbe1a9` and run its generator there.

`fixtures/parity/jobs-model/generate.mjs` read only the contracts package and
was deleted with it. The contracts package was also the Zod source of the
draft-7 schemas in `web/scripts/desktop-contracts/schemas` and the target of
the Rust-to-Zod lane (`rust-wire.generated.ts`). The checked-in schemas are now
the authority, and `npm run contracts:verify` checks only the Rust side
([Desktop wire schemas](../../web/scripts/desktop-contracts/README.md)).

Change all four places together if the reference moves.
