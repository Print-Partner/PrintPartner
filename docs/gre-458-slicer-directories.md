# GRE-458 (`T-46-directories`): Native profile directory mapping and watcher reconfiguration

`pp_services::directories` ([directories.rs](../rust/crates/pp-services/src/directories.rs)) maps `SLICER_ORCA_DIR`, `SLICER_PRUSA_DIR`, and `SLICER_BAMBU_DIR`, rejects unsafe paths and symlink escapes, preserves portable settings, and cancels prior watcher subscriptions atomically during reconfiguration.

## `SLICER_*_DIR` mapping and native layouts

- **Explicit overrides & native discovery** (`resolve_directories`): evaluates `Orca`, `Prusa`, `Bambu` in order, detecting `<dir>/.config/<App>/...`, `<dir>/Library/Application Support/<App>/...`, or direct app layouts (`<dir>/user/default/{machine,process,filament}` for Orca/Bambu; `<dir>/{printer,print,filament}` for Prusa), and falling back to `DiscoveryRoots`.
- **Registered instances** (`resolve_from_instances`): maps enabled `orca_json`, `bambu_json`, and `prusa_ini` entries while preserving portable fields (`exchange_dir`, `docker_socket`, `compose_file`, sibling overrides, `extra_portable`).

## Validation, persistence, and atomic watcher reconfiguration

- `validate_configured_path` rejects empty/whitespace strings, values `> 4096` bytes, control chars, relative paths, `..`, and symlink escapes via typed `DirectoriesError::InvalidPath`.
- In `pp-core`, `DesktopSettings::read` and `DesktopSettings::update` ([desktop_settings.rs](../rust/crates/pp-core/src/desktop_settings.rs)) persist these paths in `desktop-settings.json` across `StorageLease` restarts.
- `ProfileDirectoryWatcher` polls mapped `WatchRoot`s (200 ms default; `< 5s` settle budget), parses non-symlink regular `.json`/`.ini` files up to depth 2 via `read_profile`, and deduplicates `ParseError`s per fingerprint.
- `reconfigure` validates first, signals and joins the previous thread, drains pre-reconfiguration events, advances `generation`, emits `DirectoryEvent::Reconfigured`, scans the new baseline, and starts the replacement thread.

## Scope boundary and verification

- Real installed-slicer evidence remains at `GRE-382`; gateway cutover remains at `GRE-593`.
- Verify:
  - `cargo nextest run --locked --manifest-path rust/Cargo.toml --no-tests=fail -E 'test(ticket_t_46_directories)'`
  - `cargo clippy --locked --manifest-path rust/Cargo.toml -p pp-services -p pp-core --all-targets -- -D warnings`
  - `cargo fmt --manifest-path rust/Cargo.toml --all -- --check`
  - `python3 -B rust/scripts/check-boundaries.py`
- Baseline caveats: on `origin/main`, `pp-services --no-default-features` fails in `exports/three_mf.rs` and `reference_sharing.rs` (`zip` gating; see [GRE-431](gre-431-source-watcher.md#baseline-notes--verification)), and `scripts/local-ci.py --only ast-grep` skips with `ast-grep 0.51.1` instead of `0.50.0`.
