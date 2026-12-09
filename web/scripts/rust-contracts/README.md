# Rust contract corpora and the generated client

- `schemas.json`: draft-7 schemas exported from the native Rust wire DTOs by
  `export-rust-contracts` (`pp-api-types`, `codegen` feature). The
  `node_boundary_contracts` tests fail when it drifts from the Rust types.
- `wire-cases.json`, `negative-zero-cases.json`, `supplemental.json`: frozen
  accept/reject corpora that `pp-api-types/tests/node_boundary_contracts.rs`
  replays against the native parsers. They were recorded from the Node oracle
  before GRE-1115 deleted it; do not regenerate them.
- `client.mjs`: generates `web/packages/rust-client/src` from
  `pp_api::client_contract` with its own emitter, `rust-client-zod/1`.
  `client.test.mjs` runs the round-trip tests. See the
  [package README](../../packages/rust-client/README.md).

Check everything from `web` with `npm run contracts:verify`.
