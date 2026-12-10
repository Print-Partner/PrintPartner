# Building

The repository has two build trees:

- `web/` holds the React web UI (`web/apps/ui`), the generated Rust client and the scripts that run the pinned pre-cutover Node source. GRE-1115 deleted the Node server.
- `rust/` holds the Rust workspace. [Architecture](../architecture.md#crates-and-allowed-edges) lists its crates.

## Web

Use Node 22 and npm 10 or later. From the repository root:

```sh
cd web
npm ci
npm run quality
```

Run `npm run quality` before you open a PR that changes `web/`. The root [README](../../README.md#local-development) describes the dev server and the package layout.

## Rust

Use the toolchain pinned in `rust-toolchain.toml`. These commands check formatting and lints for the whole workspace and build the headless launcher:

```sh
cargo fmt --manifest-path rust/Cargo.toml --all --check
cargo clippy --manifest-path rust/Cargo.toml --locked --workspace --all-targets -- -D warnings
cargo build --manifest-path rust/Cargo.toml --locked -p pp-server
```

The image crates compile `desktop_rebuild` by default, so `cargo build -p pp-server` and `cargo test -p pp-core` run the Rust-only route. `pp-desktop` and `pp-drivers` stay off unless you pass `--features desktop_rebuild`. `--no-default-features` still builds the old path:

```sh
cargo check --manifest-path rust/Cargo.toml --locked -p pp-server --no-default-features
```

The workspace also has these checks:

- `python3 rust/scripts/check-boundaries.py --self-test` checks that each crate depends only on the crates it is allowed to use.
- `python3 rust/scripts/check-ast-grep.py` checks the ast-grep lint counts against `rust/ast-grep-baseline.json`. Its `no-writer-family-literal` rule flags family path components from GRE-402 no-writer declarations in Rust string literals, including inline `#[cfg(test)]` code. Under `rust/`, it scans `crates/**/*.rs` and exempts only `crates/*/tests/**`, `crates/*/src/**/tests.rs`, and `crates/*/src/**/tests/**` by path. This rule starts at a zero baseline. Legitimate format names, empty-directory setup, and inline test literals need per-line `ast-grep-ignore: no-writer-family-literal` comments with reasons.

[Continuous integration](ci.md) lists the checks that every PR runs on Linux, macOS and Windows. [rust/README.md](../../rust/README.md) has the full command list. Some tests need the built web assets and the desktop bundle manifest that it describes.

## Desktop app

[pp-desktop/README.md](../../rust/crates/pp-desktop/README.md) describes how to run the native development app.

`rust/scripts/stage-desktop.py` builds the unsigned desktop stage that [pp-desktop/README.md](../../rust/crates/pp-desktop/README.md#create-an-unsigned-target-native-stage) describes. It copies the static builds named in `ARTIFACTS` in `rust/scripts/desktop_workspaces.py`, the replacement UI when it was built, and `package.json`. It ships no Node, server, workspace packages or `node_modules`. `rust/scripts/build-desktop-manifest.py` measures those builds, and `rust/scripts/check-macos-bundle.py` checks an installed macOS app against that manifest. A new static build that the desktop runtime serves goes in `ARTIFACTS`, which the stager, the manifest builder and the checker share. `python3 rust/scripts/stage-desktop.py --self-test` runs the stager tests. [Desktop app](../desktop.md) describes the app itself.
