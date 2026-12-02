# Rust core

Active. Rust owns replacement behaviour; `pp-core` composes operation owners. Node still owns live compatibility operations.

When composing Rust operations, read the [crate map](../docs/architecture.md#crates-and-allowed-edges).

Run from the repository root:

```sh
cargo fmt --manifest-path rust/Cargo.toml --all -- --check
python3 rust/scripts/check-boundaries.py
python3 -B rust/scripts/check-ast-grep.py
just ci --fast
```

## New code

These apply to new operations and new modules. Code that predates them changes when a ticket already rewrites it, or under [Simplification after cutover](../docs/architecture.md#simplification-after-cutover).

- **Typed data.** Rows and stored JSON deserialize into named structs and enums where storage reads them. Keep `serde_json::Value` for documents Rust stores without reading.
- **Typed errors.** An operation returns its family's error enum, and callers branch on its variants.
  - The enum names every failure a caller can act on: not found, conflict, busy, refused, changed, no space.
  - Storage failures no caller handles go in `WriterFailure::Internal`, which the family's enum wraps. It is the one public variant that carries an opaque `anyhow::Error`. A crate-private error type may carry one too.
  - A family's error enum never implements `From<anyhow::Error>`: with it, any `?` falls into the opaque variant unnoticed. `WriterFailure` has the one sanctioned conversion, and it sorts an error by type into `Auth`, `Busy` or `Internal`. Where a family calls an older helper that returns `anyhow`, convert at that call with `WriterFailure::from`.
  - Never match on an error's text.
  - A handle constructor that only validates startup configuration may return `anyhow::Result`.
- **One way in to storage.** A write runs through the crate-private `write` helper (`crates/pp-storage/src/write.rs`), on the writer thread, in one transaction. A read runs through the crate-private `read` helper (`crates/pp-storage/src/read.rs`), on the reader pool, in one read transaction. Both run the caller's closure inside that transaction and report failure as `WriterFailure`. The closure checks the credential first, with `authorize`, so the check and the work see the same data. The older read families that run on the writer thread are not a model for new reads.
- **Transport shapes live in `pp-api`.** Storage and services return domain results and typed errors. `pp-api` turns them into status codes, response bodies and MCP results, once, for HTTP and MCP alike. A new family implements `ToProblem` for its error enum and sets its `code` with a `ProblemCode` ([Map a new family's error](../docs/problem-responses.md#map-a-new-familys-error)).
- **Product contract.** Behaviour comes from the pages under `docs/`. Where Node did something by accident of JavaScript, choose the simpler correct behaviour and say so in the PR ([ADR 0016](../docs/adr/0016-rust-owns-its-data-formats.md)).
- **Sized for one user.** Print Partner runs for one person on one machine. Use simple caps and standard platform mechanisms for limits, locks and recovery.

## Design checklist

Check new modules and PR diffs against these five failure modes before sending code for review:

- **Single owner.** Give each SQL table, setting key, file directory, and operation policy one owner. Storage writes go through `pp-storage`, transport mapping lives in `pp-api`, and runtime startup and worker composition live in `pp-core` ([Operation families and write ownership](../docs/architecture.md#operation-families-and-write-ownership)). Never add a second writer or a shadow copy.
- **One way to do one task.** Move callers to the chosen interface and delete the old path in the same PR. Do not leave an old helper beside its replacement or copy pre-rule patterns such as writer-thread reads or `From<anyhow::Error>` on family error enums.
- **No importable internals.** Keep transaction seams ([write.rs](crates/pp-storage/src/write.rs), [read.rs](crates/pp-storage/src/read.rs)), raw SQL, and internal state `pub(crate)` or private so external callers cannot skip `authorize`, validation, or transaction bounds. [check-boundaries.py](scripts/check-boundaries.py) enforces crate edges; module visibility enforces internal seams.
- **No hand-synced lists.** Derive secondary lists from one source or enforce agreement in a check. `pp-api`'s `export-rust-client` generates `web/packages/rust-client`, [check-boundaries.py](scripts/check-boundaries.py) validates `Cargo.toml` edges against `ALLOWED`, and [check-ast-grep.py](scripts/check-ast-grep.py) validates `desktop-rebuild-baseline/` counts against `crates/`.
- **Deep modules over pass-throughs.** Keep `authorize`, invariant checks, and persistence inside one family method. Do not add single-caller forwarding wrappers or split load, validate, and save into separate public stages that force callers to coordinate them.

## Ast-grep ratchet

[check-ast-grep.py](scripts/check-ast-grep.py) enforces exact rule counts against `origin/main` across `crates/**/*.rs`. Run `python3 -B rust/scripts/check-ast-grep.py` and `ast-grep test --config rust/sgconfig.yml --skip-snapshot-tests` from the repository root.

- **No new `no-unwrap-expect` hits.** [ast-grep-baseline.json](ast-grep-baseline.json) pins the count for `no-unwrap-expect`. Place unit tests under `crates/*/src/**/tests.rs`, `crates/*/src/**/tests/**`, or `crates/*/tests/**`, or inside an item or module annotated with `#[cfg(test)]`. Production code returns `Result` or uses combinators instead of `.unwrap()` or `.expect(...)`. If a PR removes an existing hit, lower `ast-grep-baseline.json` to match.
- **No new `no-writer-family-literal` hits.** [no-writer-family-literal.yml](rules/no-writer-family-literal.yml) flags string literals naming Node-owned families (`covers`, `kit-catalog`, `path-hints`, `manifests`, `thumbs`, `custom_filaments`, `ambrosia_fallback`, `assistant-domain`) outside `crates/*/tests/**` and `crates/*/src/**/tests*`. Inline `#[cfg(test)]` code in a production file is not exempt. Put tests that name those paths in an out-of-line test file, or add `// ast-grep-ignore: no-writer-family-literal -- <reason>` only when Rust legitimately reads that path without writing it.
- **Feature-gate placement.** [desktop-rebuild-baseline](desktop-rebuild-baseline) stores one JSON file per crate with `module`, `item`, and `statement` counts for `desktop_rebuild` cfg gates. Place new gates on modules (`mod`, `use`) or items (`fn`, `struct`, `enum`, `impl`, `const`, `type`, `trait`), never on statements or `cfg!(feature = "desktop_rebuild")` inside function bodies. `check-ast-grep.py` rejects any increase in `statement` over `origin/main`.
- **Updating baseline counts.** When a PR adds or removes module or item gates, regenerate the files with `python3 -B rust/scripts/check-ast-grep.py --write-placement-baseline`, then check `git diff rust/desktop-rebuild-baseline/` to verify only the touched crate changed and `statement` did not rise. Never raise `ast-grep-baseline.json` counts in feature or fix PRs.

## Sandbox test environment

Two host environment mismatches fail Rust builds and tests inside clean sandboxes or worktrees:

- **`Unsafe data directory permissions` in storage tests.** On Unix, [lease.rs](crates/pp-storage/src/lease.rs) checks that each data directory is owned by the current user and has no group or world write bits (`mode & 0o700 == 0o700` and `mode & 0o022 == 0`). Tests that pass `tempfile::tempdir()` to `WriterOwner::open` fail when the shell `umask` sets group write (`0002`) or `TMPDIR` is group- or world-writable. Run Rust tests with `umask 0022` and a private `0700` `TMPDIR`:

```sh
umask 0022
mkdir -p "$HOME/.cache/pp-tmp" && chmod 700 "$HOME/.cache/pp-tmp"
export TMPDIR="$HOME/.cache/pp-tmp"
```

- **Missing desktop manifest at compile time.** [pp-compat/build.rs](crates/pp-compat/build.rs) and [pp-core/build.rs](crates/pp-core/build.rs) embed `PP_DESKTOP_RELEASE_MANIFEST`, defaulting to gitignored `rust/bundle-manifest.json`, and abort the build with `Generate the measured desktop manifest before building Rust` when neither exists. For `cargo clippy`, `cargo check`, or unit tests that do not launch Node or verify release bytes, export `PP_DESKTOP_RELEASE_MANIFEST` pointing to a temporary file containing `{}` and delete that file afterward. Runtime tests such as `pp-core`'s `runtime_m0` and `incompatible_storage` need the real manifest from `just ci --only web-assets` and `PP_TEST_NODE` pointing to the measured `node` binary ([Run a job locally](../docs/development/ci.md#run-a-job-locally)).

## Guardrails

- GRE-1646 enables `desktop_rebuild` by default on the crates the Rust-only image builds. `pp-desktop` and `pp-drivers` stay off unless named. Do not enable `PP_DESKTOP_REBUILD` by default. The Rust-only image is the one place that sets it.
- Do not add mutation fallback to Node or write SQL outside `pp-storage`.
- Do not send real prints during tests.
