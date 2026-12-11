# GRE-431 Source Watcher Lifecycle (`GRE-2169` / `GRE-2170`)

> **Retired gates:** RET-04 removed the `desktop_rebuild` Cargo feature and the `PP_DESKTOP_REBUILD` switch (GRE-2204, GRE-2209, GRE-2219). This page records the slice as it shipped. Every `desktop_rebuild` or `PP_DESKTOP_REBUILD` condition below now always holds, and the flag-off behavior it describes no longer exists.

This document records the Rust port of Node's source-watcher scheduler and wake/update coordinator (`web/apps/server/src/services/source-watcher.ts`). Per swarm ruling on `GRE-431`, delivery is split into two slices:

1. **Slice 1 (`GRE-2169`, this PR)**: Pure scheduler, coordinator, and cooperative cancellation state machine in `pp_services::watcher` (`rust/crates/pp-services/src/watcher.rs` and `rust/crates/pp-services/src/watcher/coordinator.rs`) with gate-free proof tests in `rust/crates/pp-services/tests/ticket_t_59_watcher.rs`.
2. **Slice 2 (`GRE-2170`, queued behind open PR #2119 and Wave 19 `secret-store-slice2b`)**: `pp-core` runtime adapter + `pp-storage` runtime-owner seams.

## Slice 1 Architecture (`pp_services::watcher`)

- **Gate-free pure domain crate**: `pp_services::watcher` introduces zero `desktop_rebuild` cfg gates, zero SQLite/Tokio/Reqwest runtime coupling, and zero un-gated `std::os::unix` calls. All time, tenant/source queries, GitHub remote checks, sync dispatch, notifications, and delays flow through `WatcherPort`.
- **Bounded concurrency (`1` active phase) and coalesced queueing**:
  - `SourceWatcherCoordinator` serializes `CoordinatorPhase::Startup` and `CoordinatorPhase::Scheduled` through a single active runner (`QueueState`).
  - Overlapping triggers for the active phase or an already-queued phase coalesce without launching duplicate work (`startup_runs` / `scheduled_runs` track executed phases).
  - Waiters track per-cycle/per-phase outcomes (`PhaseRunOutcome`) and cleanly recover runner ownership if an in-flight runner future is dropped mid-flight.
- **Per-tenant scheduling (`source_update_check_hours`)**:
  - `parse_interval_hours` preserves `0` (disabled) and integers `1..=168`, falling back to `24` (`DEFAULT_SOURCE_UPDATE_INTERVAL_HOURS`) for missing, blank, non-integer, negative, or out-of-range values.
  - Each tenant maintains `(interval_hours, next_check_at_ms)` in memory. First observation or interval changes initialize/reschedule without executing immediately; `0` disables periodic checks; disappeared tenants are pruned after each scheduled pass.
- **Startup sync & periodic update checks**:
  - Startup scans distinct tenants in order (`distinct_tenant_ids`), filters unsynced remote Git/GitHub sources (`is_startup_sync_candidate`), runs `sync_source`, delays `STARTUP_SYNC_DELAY_MS` (`2_000` ms) between sources, and routes notifications via `notification_channels` (`discord_notify_on_sync` / `discord_notify_on_update`).
  - Periodic checks evaluate `is_git_source` sources, pass `PhaseCancellation` into `check_remote_status` (degrading non-cancellation errors to `RemoteUpdateStatus::Unknown`), call `record_source_check(..., update_event_due(...))`, record `source_update_check_last_run_at`, and either auto-sync (`discord_auto_sync_updates`) or emit `SourceUpdateAvailable`.
- **Lifecycle loop & explicit cancellation**:
  - `run_loop` waits `STARTUP_SYNC_WAIT_MS` (`5_000` ms), runs startup sync once, then polls every `SCHEDULE_POLL_MS` (`60_000` ms).
  - `WatcherControl` distinguishes generation-scoped `phase_cancellation` (`ConfigChanged`, `NetworkOutage`, `Shutdown`) from `shutdown_cancellation` (`Shutdown` only), so transient phase cancellations abort in-flight syncs or remote checks without stopping `run_loop` or wedging subsequent runs.
- **Structural safety invariants**:
  - `WatcherPort` and `WatcherEvent` expose source-sync and update-availability primitives only; the coordinator holds no plan-publication (`accept`) or printer-send (`dispatch`) handles and cannot auto-publish plans or trigger prints.

## Slice 2 Integration Seams (`GRE-2170`)

Slice 2 wires `pp_services::watcher` into `pp-core` and opens the required `pp-storage` runtime-owner APIs without touching `rebuild_api.rs`:

1. **`CoreRuntime` adapter (`rust/crates/pp-core/src/source_watcher.rs`, `pp-core/src/lib.rs`)**: Implement `WatcherPort` over `WriterOwner`, `GithubTransport`, `SyncWorker`, and `NotificationsClient`; spawn `SourceWatcherCoordinator::run_loop()` alongside `sync_worker` / `notification_worker` under the existing `#[cfg(feature = "desktop_rebuild")]` startup block and call `shutdown()` + task join in `CoreRuntime::shutdown()`.
2. **`PhysicalOwner` sync authority (`pp-storage/src/source_sync.rs`, `pp-storage/src/jobs.rs`, `pp-core/src/sync_worker.rs`)**: Extend `JobKind::Sync` in `open_source_sync` / `sync_target_write` to accept `AuthorityDisposition::PhysicalOwner` via a sync-specific authority revalidation helper (matching `uploads.rs` `revalidate_source_authority`), keeping `Command::Authorize` strict (`job_authority_claims.rs`) and removing the redundant pre-check in `SyncWorker`.
3. **Runtime notification enqueue (`pp-storage/src/notifications.rs`)**: Add `NotificationsClient::enqueue_runtime_event` using `runtime_installation(tx, policy)?` so background worker events queue without bearer sessions.
4. **Update-available activity hook (`pp-storage/src/catalog/activity.rs`, `catalog.rs`)**: Add `SourceOutcome::UpdateAvailable` / `LocalOwner` recording for `source.update_available` in `app_events`.

## Baseline Notes & Verification

- Baseline check on untouched `pp-services`: `cargo check -p pp-services --no-default-features --all-targets` fails on `origin/main` in `exports/three_mf.rs` and `reference_sharing.rs` because `zip` is gated on `desktop_rebuild` in `rust/crates/pp-services/Cargo.toml` (`scripts/test_local_ci.py` intentionally skips `--no-default-features` on `pp-services`). All new code in `watcher.rs`, `watcher/coordinator.rs`, and `ticket_t_59_watcher.rs` is itself gate-free.
- Deterministic verification:
  - `cargo nextest run --locked --manifest-path rust/Cargo.toml -p pp-services --no-tests=fail -E 'test(ticket_t_59_watcher)' --status-level=pass`
  - `cargo clippy --locked --manifest-path rust/Cargo.toml -p pp-services --all-targets -- -D warnings`
