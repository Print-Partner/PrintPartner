# pp-compat

Supervises the Node compatibility server as a child process and forwards requests to it over a private channel: a Unix socket, or a named pipe on Windows. It retires with Node.

Current ownership and allowed dependencies: [Architecture](../../../docs/architecture.md#crates-and-allowed-edges) and [ADR 0009](../../../docs/adr/0009-keep-crates-and-deepen-modules.md). [ADR 0007](../../../docs/adr/0007-rust-crate-layout.md) is historical dependency evidence only.

## Purpose

- Spawns, watches, restarts with backoff, crash-guards, and stops the Node child (`Supervisor`).
- Forwards HTTP to the child over a per-generation private channel with a private key (`Endpoint::forward`).
- Owns the local log files and the one redaction policy.

## Not responsible for

- Listeners, sessions, routing, and ownership decisions: `pp-gateway`.
- The storage lease, startup order, and shutdown receipts: `pp-core`. No SQL; only `pp-storage` writes SQL.
- Product behavior. Node owns the operations it still serves.

## Interface

| Item | What it does |
| --- | --- |
| `Supervisor::start`, `start_with_config`, `disarm_restarts`, `shutdown` | Child lifecycle. `SpawnSpec` and `SupervisorConfig` configure it; `shutdown` returns `CompatExit`. |
| `CompatHandle` | Clonable handle: `status` (`watch` of `Status`), `endpoint()`, `recover()` after the crash guard trips. |
| `Endpoint` | `forward`, `rate_limit_bucket`, `bound_to`. |
| `Bundle` | Node bundle paths and release identity passed into `SpawnSpec`. |
| `redact` | `Scrubber`, `scrub`, `REDACTED`: the scrub policy for logs, the Logs view, and opt-in Sentry. |
| `CoreLog`, `log_folder`, `recent_logs`, `recent_diagnostics` | Log writing and bounded reads. |

## Effects and flags

- Platform code lives in `src/unix.rs` and `src/windows.rs`; shared code calls `platform::` and never names an OS.
- The child gets a cleared environment plus the inherited names in `platform::INHERITED_ENV` (Unix: `PATH`, `HOME`, `TMPDIR`, `LANG`, `LC_ALL`, `TZ`; Windows: `PATH`, `SystemRoot`, `TEMP`, `TMP`, `USERPROFILE`, `LOCALAPPDATA`, `APPDATA`, `TZ`) and `PP_COMMIT`.
- Unix: Node binds `<runtime_dir>/<generation>.sock`, and the core removes it on stop. Windows: the core creates `\\.\pipe\printpartner-compat-<generation>` as the first instance, with a DACL that grants only the current user and `PIPE_REJECT_REMOTE_CLIENTS`, and always keeps one instance listening; Node dials in and serves one request per connection. Node keeps four dials outstanding, each connecting or connected and not yet used, and replaces one as soon as the core sends a request on it rather than when it closes, so long-lived WebSocket streams cannot use them up; a core request that still finds no dial within 5 seconds fails instead of waiting forever. There is no TCP fallback. Writes logs under `<data>/logs/`.
- Log files are private to the current user. On Unix the directory gets mode 0700 and each file 0600, and entries are opened relative to the directory descriptor. On Windows (`src/logs/windows.rs`) the directory and each file get a protected DACL that grants only the current user (the checks accept no ACE for any other account, SYSTEM and Administrators included), the directory stays open without `FILE_SHARE_DELETE` so it cannot be renamed or replaced while logs are open, every entry operation (append open, exclusive create, the archive security open, and the replacing rotation rename) runs through `pp_os::Dir` relative to that handle, never by path, and every open except the archive security open refuses a reparse point (that open cannot read attributes, so a reparse point is restricted, refused by the log checks, and given its saved DACL back; its target is never written). The read-only tail readers (`recent_logs`, `recent_diagnostics`) still open by path and are pinned only while some other `Logs` in the process holds the directory open. The Unix side still calls `openat` and `renameat` through libc. Both refuse hard-linked logs.
- `build.rs` copies the bundle manifest into `OUT_DIR`. Source: `PP_DESKTOP_RELEASE_MANIFEST`, else `rust/bundle-manifest.json`. The build fails if the file is missing; generate it with `rust/scripts/build-desktop-manifest.py` (`just ci --only web-assets`). A change to the file or variable rebuilds the crate.
- Cargo feature `desktop_rebuild` (default on): enables `CoreLog::diagnostic_records`. `pp-core` enables it with its own `desktop_rebuild` feature.

## Tests

- Unit tests in `src/logs.rs` and `src/redact.rs`.
- `Endpoint::fake` gives other crates' tests an endpoint with no child process and a `FakeChild` that answers in Node's place: it accepts on a Unix socket, or on Windows dials the core's named pipe and keeps one dial queued, as Node does.

```sh
cargo nextest run --manifest-path rust/Cargo.toml -p pp-compat
cargo nextest run --manifest-path rust/Cargo.toml -p pp-compat --features desktop_rebuild
```
