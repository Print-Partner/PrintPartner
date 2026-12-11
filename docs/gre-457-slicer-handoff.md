# GRE-457 Local Slicer Handoff: Staging & Native Dispatch (`T-45-handoff`)

> **Retired gates:** RET-04 removed the `desktop_rebuild` Cargo feature and the `PP_DESKTOP_REBUILD` switch (GRE-2204, GRE-2209, GRE-2219). This page records the slice as it shipped. Every `desktop_rebuild` or `PP_DESKTOP_REBUILD` condition below now always holds, and the flag-off behavior it describes no longer exists.

`pp_services::handoff` (`rust/crates/pp-services/src/handoff.rs`) implements hash-verified managed-Plate 3MF staging, allowlisted direct native slicer argument dispatch, and atomic durable handoff history under the `desktop_rebuild` feature.

## Gate Separation

- **Installed-Mac slicer open**: Launching an installed `OrcaSlicer.app` / `BambuStudio.app` on macOS remains a parent evidence gate on `GRE-381`. This slice validates staging, allowlist/argument guards, replacement/traversal rejection, and real mock-executable dispatch.
- **Production gateway cutover**: Switching live desktop/gateway ownership remains at `GRE-593`; no dual write or mutation fallback to Node is added.

## Managed-Plate 3MF Staging

- `LocalHandoffStore::stage_managed_plate` validates `StageRequest` fields: positive `build_id`, `plate_revision_id`, `plate_ordinal`, `instance_id` (`[a-z0-9-]`, length `1..=32`, starting with an ASCII lowercase letter, rejecting Windows reserved device names `con`/`prn`/`aux`/`nul`/`com0..9`/`lpt0..9`), 64-hex `expected_sha256`, and non-empty ZIP/3MF structure (`[Content_Types].xml` + non-empty `.model` entry, capped at `MAX_ZIP_ENTRIES = 4096` and `MAX_ZIP_UNCOMPRESSED = 256 MiB`).
- Files stage under `0700` symlink-free directories at `<root>/staged/<instance_id>/profile-<build_id>/revision-<rev>/plate-<ordinal>-<sha256>.3mf`.
- Staging writes an exclusive `0600` temp file, calls `sync_all`, publishes via `hard_link` + temp unlink without replacing existing destinations (`HandoffError::StagingConflict` on differing hash for the same ordinal), and re-opens the destination without following symlinks (`O_NOFOLLOW`, reparse-point refusal, `(dev, ino)` equality, `0600` mode, and `nlink == 1` on Unix) to re-verify SHA-256 (`HandoffError::HashMismatch`).

## Allowlisted Native Argument Dispatch

- `DispatchSpec` and `LocalHandoffStore::stage_and_dispatch` reject relative paths, `..`, symlinks/reparse points anywhere under `allowed_roots`, non-regular files, non-executable or world-writable binaries (`HandoffError::UnsafePermissions`), and paths outside `allowed_roots` (`HandoffError::OutsideRoot`).
- Basenames must match the built-in slicer allowlist (`OrcaSlicer`, `BambuStudio`, `Bambu Studio`, with `.exe` on Windows) or caller-configured `extra_allowed_names`. Shells, interpreters, and script extensions (`sh`, `bash`, `zsh`, `dash`, `cmd`, `cmd.exe`, `powershell`, `pwsh`, `osascript`, `.sh`, `.bat`, `.cmd`, `.ps1`, etc.) are unconditionally refused (`HandoffError::ShellForbidden`) even if placed in `extra_allowed_names`.
- `validate_dispatch_args` permits strictly one argument — the staged `.3mf` file path — rejecting leading `-`, print/slice/send/upload action flags (`--print`, `--slice`, `--send`, `--upload`, etc.), extra arguments, control/NUL bytes, traversal, and non-`.3mf` paths. No print start is possible.
- `LocalHandoffStore::stage_and_dispatch` re-verifies the staged `.3mf` hash (`sha256_hex`) and executable containment, `(dev, ino)`, and SHA-256 immediately before `std::process::Command` spawns directly with `env_clear()` and a minimal safe environment allowlist (no shell).

## Durable History & HTTP Boundary

- `<root>/history.json` (`version: 1`) is written atomically (`create_new` at `0600` + `sync_all` + `rename` + `sync_dir`) **only after** staging, pre-exec identity/hash recheck, and zero-exit dispatch succeed. Failed checks, `HandoffError::ExecutableReplaced`, spawn failures, or `HandoffError::NonZeroExit` commit nothing.
- On restart, `LocalHandoffStore::load_history_records` and `stage_and_dispatch` reload committed records without following symlinks (failing closed with `HandoffError::HistoryCorrupt` or `HandoffError::UnsafePermissions` if malformed or unsafe), so matching handoffs return `HandoffOutcome { already_delivered: true, .. }` without re-dispatching.
- HTTP boundary tests in `rust/crates/pp-api/tests/ticket_t_45_handoff.rs` verify [Local slicer handoff](api.md#local-slicer-handoff) routes (`/api/v2/slicer-instances`, `/api/v2/slicer-instances/discovery`, `/api/v2/plans/{id}/exports/slicer-handoff`), session/loopback guards, stale revision `409`, tampered artifact `409`, changed STL `409`, zero `durable_jobs`, empty `exports/`, and `404` refusal of legacy Node aliases (`/slicer-instances/:id/open-accepted-plates` and `/api/v1/...`).

## Verification

```sh
cargo nextest run --locked --manifest-path rust/Cargo.toml --no-tests=fail -E 'test(ticket_t_45_handoff)'
cargo nextest run --locked --manifest-path rust/Cargo.toml -p pp-services -p pp-api -E 'test(slicer) | test(handoff) | test(managed_plate)'
cargo clippy --locked --manifest-path rust/Cargo.toml -p pp-services -p pp-api --all-targets -- -D warnings
cargo fmt --manifest-path rust/Cargo.toml --all -- --check
python3 -B rust/scripts/check-boundaries.py
python3 -B rust/scripts/check-ast-grep.py
python3 -B scripts/check-large-files.py
just guidance
```
