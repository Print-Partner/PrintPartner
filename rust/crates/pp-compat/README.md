# pp-compat

Holds the local log files, log redaction policy, and the legacy `Status` enum while its live surface moves into `pp-core` under `GRE-1115` (`RET-02`). Legacy Node supervision, private IPC forwarding, and manifest embedding have been retired.

Current ownership and allowed dependencies: [Architecture](../../../docs/architecture.md#crates-and-allowed-edges) and [ADR 0009](../../../docs/adr/0009-keep-crates-and-deepen-modules.md). [ADR 0007](../../../docs/adr/0007-rust-crate-layout.md) is historical dependency evidence only.

## Purpose

- Owns local rotated log files (`core.log`, and read-only views of existing `desktop.jsonl` and `compat.log`) and the one redaction policy (`redact`).
- Re-exports the legacy compatibility `Status` enum for `pp-core` until `pp-compat` retires into `pp-core`.

## Not responsible for

- Listeners, sessions, routing, and ownership decisions: `pp-gateway`.
- The storage lease, startup order, runtime lifecycle, and shutdown receipts: `pp-core`. No SQL; only `pp-storage` writes SQL.

## Interface

| Item | What it does |
| --- | --- |
| `Status` | Legacy compatibility status enum re-exported as `pp_core::CoreStatus`. |
| `redact` | `Scrubber`, `scrub`, `REDACTED`: the scrub policy for logs, the Logs view, and opt-in Sentry. |
| `CoreLog`, `log_folder`, `recent_logs`, `recent_diagnostics` | Log writing (`CoreLog::diagnostic_records` with `desktop_rebuild`) and bounded reads. |

## Effects and flags

- Log files are private to the current user. On Unix (`src/logs/unix.rs`) the directory gets mode 0700 and each file 0600, and entries are opened relative to the directory descriptor with `openat` and rotated with `renameat`. On Windows (`src/logs/windows.rs`) the directory and each file get a protected DACL that grants only the current user (the checks accept no ACE for any other account, SYSTEM and Administrators included), the directory stays open without `FILE_SHARE_DELETE` so it cannot be renamed or replaced while logs are open, every entry operation (append open, exclusive create, the archive security open, and the replacing rotation rename) runs through `pp_os::Dir` relative to that handle, never by path, and every open except the archive security open refuses a reparse point (that open cannot read attributes, so a reparse point is restricted, refused by the log checks, and given its saved DACL back; its target is never written). The read-only tail readers (`recent_logs`, `recent_diagnostics`, and `CoreLog::diagnostic_records`) open by path without following symlinks/reparse points. Both platforms refuse hard-linked logs.
- Cargo feature `desktop_rebuild` (default on): enables `CoreLog::diagnostic_records`. `pp-core` enables it with its own `desktop_rebuild` feature.

## Tests

- Unit tests in `src/logs.rs`, `src/logs/diagnostics.rs`, `src/logs/tests/core.rs`, and `src/redact.rs`.

```sh
cargo nextest run --manifest-path rust/Cargo.toml -p pp-compat
cargo nextest run --manifest-path rust/Cargo.toml -p pp-compat --no-default-features
```
