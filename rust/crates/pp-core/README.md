# pp-core

Starts and stops one running app. It opens the Rust storage writer, verifies the release, starts the gateway with `pp-api` routers, and shuts them down in a bounded order. Node-backed `CoreRuntime::start` startup has been retired; launchers and `pp-server` fail closed unless both rebuild gates are enabled.

Current ownership and allowed dependencies: [Architecture](../../../docs/architecture.md#crates-and-allowed-edges) and [ADR 0009](../../../docs/adr/0009-keep-crates-and-deepen-modules.md). [ADR 0007](../../../docs/adr/0007-rust-crate-layout.md) is historical dependency evidence only.

## Purpose

- Composes `pp-storage` and `pp-gateway` into `CoreRuntime`, run on a dedicated owner thread, and owns local log files and log redaction.
- Off-gate startup: fails closed before creating the data directory or spawning a child process.
- Rust-only startup (`start_for_launcher` for `pp-desktop`, `start_for_server` for `pp-server`/Docker, with `desktop_rebuild` and `PP_DESKTOP_REBUILD=1|true`, in `rust_startup`): the storage writer takes the lease and makes the ownership marker decision first. Release verification runs after it, only on an accepted directory; a failure shuts the writer down. Then the saved loopback listener, or the server's explicit IP listener, and the gateway with the `pp-api` routers. No Node child. The gateway serves `bundle.web_root/apps/ui/dist` with `ServedUi::Replacement` after verifying the manifest's exact `replacement_frontend` inventory. If the replacement build is absent, it logs one line and verifies and serves the legacy build with its existing policy and SPA paths. A link at `apps/ui` or `apps/ui/dist`, including a dangling link, refuses startup; `apps`, shared with the legacy build, and the web root are not checked. Verification retains the measured replacement bytes in memory; the gateway serves only that inventory, without later disk reads or gzip sibling lookup. Legacy assets still load lazily after verification. `DesktopLaunch.assets` remains the Node-backed asset input.
- Shutdown: rejects new work, drains within `MUTATION_DRAIN`, stops Node and the gateway, releases the lease, and reports a `ShutdownReceipt`.
- Keeps the desktop state files: saved port, browser preferences, and desktop settings.
- Owns process launch for performance captures; `pp-perf` owns the records.
- Behind `desktop_rebuild`: provides `pp-api` router composition (`rebuild_api`) and the Source import and acquisition worker types. `start_for_launcher` and `start_for_server` require both rebuild gates and fail closed otherwise.

## Not responsible for

- SQL, migrations, and the lease itself: `pp-storage`. Core calls its typed handles.
- Listeners, sessions, assets, and the compatibility route registry: `pp-gateway`.
- HTTP and MCP handlers: `pp-api`. Immutable Source bytes: `pp-source`.
- Windows, menus, and tray: `pp-desktop`. CLI and signals: `pp-server`.
- Measurement records and regression comparison: `pp-perf`.

## Interface

| Item | What it does |
| --- | --- |
| `CoreRuntime::start_for_launcher(DesktopLaunch)` | Desktop entry point: starts the Rust-only runtime with both rebuild gates on, and fails closed otherwise. Update checks are disabled; repository, version and cache environment overrides are ignored. |
| `CoreRuntime::start_for_server(DesktopLaunch, listen)` | `pp-server`/Docker entry point with the same rebuild gates, failing closed when either gate is off. Only this startup owner allows environment-driven update checks in the Rust-only runtime. `listen: Option<SocketAddr>` selects an explicit IP listener; `None` retains the saved loopback listener. `pp-server` parses `PP_LISTEN_ADDR` and passes it here. Desktop startup never reads that variable. |
| `CoreRuntime` methods | `origin`, `handle`, `take_launch_target`, `shutdown_requested`, `shutdown`, `origin_change`, `runtime_dir`, `desktop_rebuild`. |
| `DesktopLaunch`, `VerifiedBundle`, `CoreStatus` | Launch input (`data_dir`, `bundle`, `assets`) and legacy child status enum. |
| `RuntimeStatus`, `StatusReceiver`, `RustStatus` | What `CoreHandle::subscribe` returns: the Rust-only runtime's `RustStatus` (no child `generation` or `pid`). |
| `CoreHandle` | Clonable adapter handle: preferences and desktop settings, `suspend_monitoring`/`resume_monitoring`, `browser_launch_target`, `subscribe`, `recover_compat` (fails closed), `track_shutdown_work`, `share_on_network`. |
| `ShutdownReceipt`, `ShutdownGate`, `TrackedShutdownWork` | Shutdown evidence (`complete()`) and work that must finish before stop. |
| `rust_release` | Rust-only release verification: `snapshot_rust_only_release` (verifies identity, exact `replacement_frontend` inventory with `index.html` at most 1 MiB, and community manifests), `verify_rust_only_release`, `verify_rust_only_legacy_release` (verifies `frontend` when replacement assets are absent), `release_measures_replacement`, and re-exported snapshot types from `pp-gateway`. |
| `DesktopRebuild` | `from_env` reads the runtime switch once at start. |
| `BrowserPreference(s)`, `Theme`, `PrinterPollInterval`, `DesktopSetting(s)`, `OriginChange` | Preference and settings types. |
| `ShareOnNetwork`, `Shared`, `ShareFailure`, `PlainHttpApproved` | The [Share on network switch](../../../docs/network-sharing.md#share-on-network-switch-gre-1679) from `CoreHandle::share_on_network()`: `turn_on(PlainHttpApproved)`, `turn_off`, `shared` (live) and `shares_at_next_start` (saved). It binds one private home-network address. `None` on a server start and on Windows. |
| Log and redaction exports | `CoreLog`, `redact`, `log_folder`, `recent_diagnostics`, `recent_logs`; `pp_gateway::MUTATION_DRAIN`. |
| `perf_launch`, `perf_seed` | `capture_run`, `with_ready_app`, `write_capture`; `seed_printers` with `SimulatedPrinters`. |

Gated by `#[cfg(feature = "desktop_rebuild")]`:

- `rebuild_api`: `clients`, `router`, `read_router`, `draft_router`, `job_router`.
- `uploads` (`SourceImports`) and `source_acquisition` (`SourceAcquisitions`).
- `profile_interpreter` (`interpret_profile`), `review_observations` (`SnapshotReviewObserver`), `spoolman` (`SpoolmanInventory`, the shortfall route's inventory reader), `printer_status` (`StoredMoonrakerHosts` feeds the Rust-only gateway's watchers from storage; `StatusRoutes` mounts the authenticated status route over the gateway's lookup, and the printer-host reads over storage and the gateway's `HostReads`).
- `production::geometry` (`parse_accepted_stl`, `dimensions_um`), `layout` (`DirectoryLayout::resolve`).

Binary `pp-perf-capture` (`src/bin/pp-perf-capture.rs`, Linux only): `--kind --name --artifact --out` are required; `--package --runs --idle-secs --ready-timeout-secs --noise-pct --printers --rustc --node` are optional; the command follows `--`.

## Effects and flags

- Threads: one `pp-core-owner` thread with a current-thread Tokio runtime per `CoreRuntime`.
- Network: defaults to `127.0.0.1` on the port saved in `desktop.toml`, or a new port when that one is in use (`OriginChange::PersistedPortInUse`). An explicit `start_for_server` listener bypasses the saved port and does not write `desktop.toml`; see [Docker admission](../../../docs/docker.md#run).
- Files in the data directory: `desktop.toml`, `browser-preferences.json`, `desktop-settings.json`, `share-on-network.json`, `logs/` (`core.log` and read-only views of existing `desktop.jsonl` and `compat.log`), plus what `pp-storage` and `pp-gateway` write. Core reads its files through `pp-os` without following links and publishes them by rename, or by hard link for a first publication so a concurrent winner is never replaced. On Windows, where a directory cannot be flushed, both go through `pp-os`'s write-through moves (`publish_rename`, `publish_new`).
- Child processes: none from `CoreRuntime`. `perf_launch` spawns the measured command and reads `/proc`; `perf_seed` runs loopback Moonraker simulators on threads.
- Env: `PP_DESKTOP_REBUILD` turns the rebuild on only when it is exactly `1` or `true` and the crate is built with `desktop_rebuild`. `layout` reads `PP_PORTABLE_DIR`, `APPDATA`, `LOCALAPPDATA`, and `XDG_*_HOME`. Desktop settings pass `PP_EXCHANGE_DIR`, `PP_COMPOSE_FILE`, and other paths to the Node child.
- With the rebuild on: `review_observations` makes outbound HTTP checked by `pp_net::outbound`, and `spoolman` makes Spoolman GETs through `pp_net::outbound::HttpGuard`.
- Cargo feature `desktop_rebuild` (default on; `--no-default-features` makes `start_for_launcher` and `start_for_server` fail closed): enables the gated modules, including `CoreLog::diagnostic_records`, the optional `pp-api`, `pp-source`, `pp-net`, `reqwest`, and `axum` dependencies, and `desktop_rebuild` in `pp-storage`, `pp-source`, and `pp-api`. See [Desktop rebuild flag](../../../docs/desktop-rebuild.md).
- `build.rs` copies the bundle manifest (`PP_DESKTOP_RELEASE_MANIFEST`, else `rust/bundle-manifest.json`) into `OUT_DIR` for `rust_release`. A missing file aborts the build; a change to the file or environment variable triggers a rebuild.

## Tests

`send_worker::tests::recovery` runs the production send worker and checked driver
against `pp-testkit`'s loopback fault printer. The fake reads the complete upload,
then waits while the test verifies committed effect intent before accepting it.
Lost upload/start replies and a worker aborted before local confirmation retain
uncertainty across storage reopen. A lost reply is recorded by the worker and
keeps its `generation`; only the aborted attempt gets a new `generation` at
reopen. A second reopen changes nothing. Tests check exact request counts, the
whole staged file in the upload body, retained staged bytes, no Checkoff
completion and refused redispatch. Each test wraps the spawned worker task in an
abort-on-drop handle and bounds settlement and cancellation joins to five
seconds, so timeouts and panics abort the task instead of detaching it. An
aborted future and reopened writer model an interrupted attempt; this is not a
whole-process power-loss test. Other job kinds, route/worker cutover and final
parent receipts remain in the GRE-409 follow-ups.

- Unit tests in `src/` (`logs.rs`, `redact.rs`, `origin_tests.rs`, `review_observations_tests.rs`, `rust_release.rs`, `rust_startup/tests.rs` (Rust-only startup order on pp-testkit installations, feature only), `preferences/tests.rs`, `desktop_settings/tests.rs`, and others).
- Lifecycle: `runtime_m0.rs` (with `runtime_m0/`), `single_owner.rs`, `shutdown_gate_wait_idle.rs`, `app_launch_capture.rs`.
- Packaging and bundle layout: `bundle_community_manifests.rs`, `spa_packaging.rs`.
- Feature-only: `production_geometry.rs`, `profile_interpreter*.rs`, `source_acquisition_*.rs`, `source_import_*.rs`, and `rebuild_*_http.rs` (empty stubs without the feature).
- Fixtures: `tests/fixtures/profile-parser/node-capture.json`, `tests/support/scratch.rs`, `tests/support/process_tree.rs` (descendants from `/proc`, `ps` or a Windows ToolHelp snapshot) and `src/tests.rs` (unit-test links, special entries, file access and self-termination per platform).
- The tests run on Linux, macOS and Windows. A test that checks a Unix-only fact names its Windows counterpart in a comment. Runtime tests need built web assets and `rust/bundle-manifest.json`, and use `PP_TEST_NODE` (default `/usr/bin/node`). For `cargo clippy` or unit tests that do not launch Node, set `PP_DESKTOP_RELEASE_MANIFEST` to a temporary `{}` file, and run with `umask 0022` and a `0700` `TMPDIR` ([Sandbox test environment](../../AGENTS.md#sandbox-test-environment)).

```sh
cargo nextest run --manifest-path rust/Cargo.toml -p pp-core
cargo nextest run --manifest-path rust/Cargo.toml -p pp-core --no-default-features
```
