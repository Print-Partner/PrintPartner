# GRE-439: Installation backup/restore HTTP boundary and legacy route retirement

> **Retired gates:** RET-04 removed the `desktop_rebuild` Cargo feature and the `PP_DESKTOP_REBUILD` switch (GRE-2204, GRE-2209, GRE-2219). This page records the slice as it shipped. Every `desktop_rebuild` or `PP_DESKTOP_REBUILD` condition below now always holds, and the flag-off behavior it describes no longer exists.

`pp_core::rebuild_api::product_router` and `pp_api::backup::backup_router` serve the single-engine Rust backup and restore API under `/api/v2/installation/*` when `desktop_rebuild` is compiled and `PP_DESKTOP_REBUILD` is `1` or `true`. The frozen Node compatibility routes under `/backups*` (`web/apps/server/src/routes/backups.ts`, removed with the Node server in GRE-1115) are explicitly retired with `404` on the Rust-only runtime (`product_router` and `Gateway::start_rust_only`).

## Route-by-route audit and retirement table

`web/apps/server/src/routes/backups.ts` (at `4acbe1a9`) defined eight legacy routes, mounted at root `/` in `web/apps/server/src/app.ts` only when not mapped to a desktop tenant (`!mappedDesktopTenant()`). On the Rust-only runtime, neither root `/backups*` nor `/api/v1/backups*` prefixes exist; all sixteen method/path pairs return `404`.

| Legacy Node route (`backups.ts`) | Rust-only status | Replacement or retirement rationale |
| --- | --- | --- |
| `GET /backups/storage` (and `/api/v1/backups/storage`) | `404` (retired) | Retired under [ADR 0008](adr/0008-replace-the-old-screens.md) and [ADR 0016](adr/0016-rust-owns-its-data-formats.md). `pp_storage::restore` checks live free disk space against the 1 GiB reserve (`archive::RESERVE_BYTES`) during export, upload, and stage, answering `503` with `needed` and `available` problem extensions on shortfall ([Size: free disk space](storage.md#size-free-disk-space-not-fixed-limits)). |
| `POST /backups` (and `/api/v1/backups`) | `404` (retired) | Replaced by `POST /api/v2/installation/backup` ([Create and download](storage.md#create-and-download)). Returns `InstallationBackup` (`name`, `created_at`, `app_version`, `size_bytes`, `sha256`, `warnings`) without exposing server filesystem paths. |
| `GET /backups` (and `/api/v1/backups`) | `404` (retired) | Explicitly retired under [ADR 0008](adr/0008-replace-the-old-screens.md) and [ADR 0016](adr/0016-rust-owns-its-data-formats.md). Rust keeps at most one current `BackupFile` in memory (`<data>/backups/export-<32 hex>/`) for immediate download and exposes no server-side backup archive listing. |
| `GET /backups/:name/preflight` (and `/api/v1/backups/:name/preflight`) | `404` (retired) | Explicitly retired under [ADR 0008](adr/0008-replace-the-old-screens.md) and [ADR 0016](adr/0016-rust-owns-its-data-formats.md). Clients never name server archive paths or filenames; validation and schema preflight run on upload at `POST /api/v2/installation/restore/stage`. |
| `GET /backups/:name` (and `/api/v1/backups/:name`) | `404` (retired) | Replaced by `HEAD` and `GET /api/v2/installation/backup/archive` with optional `?sha256=<digest>` freshness guard (`409` if superseded by a newer backup). Streams the single kept archive without accepting a filename or path parameter. |
| `POST /backups/validate` (and `/api/v1/backups/validate`) | `404` (retired) | Replaced by `POST /api/v2/installation/restore/stage` ([Stage and restore routes](storage.md#stage-and-restore-routes)). Accepts raw `application/gzip` request bytes with mandatory `Content-Length`, runs archive and schema admission into `<data>/.pp-restore/staged-<32 hex>/`, and returns `RestorePreview` (`restore_id`, `created_at`, `app_version`, `schema_version`, `confirmation`). |
| `POST /backups/restore` (and `/api/v1/backups/restore`) | `404` (retired) | Replaced by the two-step flow `POST /api/v2/installation/restore/stage` -> `POST /api/v2/installation/restore` (`RestoreRequest { restore_id, confirmation }`). Rejects server filenames/paths, requires exact `CONFIRMATION`, serializes activation under `WriterOwner` and reader drain, and uses a replayable `.pp-restore/journal.json`. |
| `DELETE /backups/:name` (and `/api/v1/backups/:name`) | `404` (retired) | Explicitly retired under [ADR 0008](adr/0008-replace-the-old-screens.md) and [ADR 0016](adr/0016-rust-owns-its-data-formats.md). Subsequent `POST /api/v2/installation/backup` calls drop and delete the previous export folder automatically, and `WriterOwner::open` sweeps interrupted `export-<32 hex>` folders on startup. |

In addition, `GET /backups` with `Accept: text/html` returns `404` through `pp_gateway::Gateway::start_rust_only` rather than falling back to the SPA document shell.

## Replacement routes and HTTP boundary invariants

The replacement routes are mounted in [`pp_api::backup::backup_router`](../rust/crates/pp-api/src/backup.rs) and [`pp_api::restore`](../rust/crates/pp-api/src/restore.rs), composed into `product_router` by [`pp_core::rebuild_api::installation_backup_router`](../rust/crates/pp-core/src/rebuild_api.rs):

- **Runtime and build gating:** `product_router` returns `Ok(None)` and `backup_router` mounts an empty router (`404` on all 4 routes) unless `PP_DESKTOP_REBUILD` is exactly `"1"` or `"true"`. When off (`None`, `"0"`, `"false"`, `"TRUE"`, `""`), probes create neither `<data>/.pp-restore` nor `<data>/backups`.
- **Loopback, Origin, and credential gate:** Every request passes `AdminHttpConfig` / `Gate` admission before reaching handlers:
  - Missing or invalid session cookie or API key returns `401` with `Cache-Control: private, no-store`.
  - Foreign `Origin`, foreign `Host`, or unsafe `POST` requests without a matching `Origin` (for cookie requests) return `403`.
  - Every `200` and problem response carries `Cache-Control: private, no-store`.
  - Error responses conform to RFC 9457 (`application/problem+json`, [Problem responses](problem-responses.md)) and never echo filesystem paths or internal error chains.
- **Archive integrity, digest guard, and zero secret leakage:**
  - `HEAD` and `GET /api/v2/installation/backup/archive` answer `404` before any backup exists, `200` with `Content-Type: application/gzip`, `Content-Disposition: attachment; filename="print-partner-backup.tar.gz"`, and `Content-Length` when current, and `409` (`urn:print-partner:problem:conflict`) when `?sha256=` mismatches or a newer `POST /api/v2/installation/backup` replaced the kept archive (last repeated `sha256` query parameter wins).
  - Per [ADR 0018](adr/0018-secrets-outside-database-and-backups.md) and [Backup archive secret scrubbing](storage.md#backup-archive-secret-scrubbing), `export_backup` excludes host `.pp-secrets` files (`FULL_ROOTS` excludes `.pp-secrets`, `backups`, and `.pp-restore`) and scrubs `github_pat`, `discord_notify_webhook_url`, `integration_webhooks_v1`, `api_keys_v1`, `integrations` secrets/credentialed URLs, `notification_webhooks`, `sessions`, `password_reset_tokens`, and `plan_shares` from the temporary snapshot before compaction (`VACUUM INTO`) and tarring.
  - Restoring leaves host `.pp-secrets/secrets.json` untouched on disk.
- **Mutual exclusion (single backup slot and single restore operation):**
  - `pp_api::backup::Slot` serializes `POST /api/v2/installation/backup` and `GET /api/v2/installation/backup/archive`: while a backup create or download holds the slot, competing creates, `HEAD` checks, and `GET` downloads answer `503` (`A backup is already running`). `HEAD` inspects the slot without acquiring it so a `GET` immediately following `HEAD` is never refused as busy.
  - `pp_api::restore` serializes `POST /api/v2/installation/restore/stage` and `POST /api/v2/installation/restore` behind one semaphore (`503`, `code: "restore_busy"`, `A restore is already running`).
  - Once `InstallationClient::activate` runs on the writer thread, it pauses admission (`queue.restoring = true`) and drains readers up to the 5 s `READER_DRAIN` deadline. Requests behind `admin::Gate::guard` authenticate via `ReadClient::read` (`Envelope::Read` on the writer queue), which checks `queue.closed` and blocks behind the active control command: if readers drain and the swap begins, `reject_queued` fails queued `Gate::guard` reads with `503` so `POST /api/v2/installation/backup` never runs concurrently with an active DB swap; if an open reader prevents draining past 5 s, `activate` aborts with `503` (`code: "restore_busy"`, `Storage work is still active; try again`) without modifying live files or deleting the staged copy, and calls `resume_admission(shared, false)` so queued work safely proceeds.
- **Upload streaming and validation limits:**
  - `POST /api/v2/installation/restore/stage` requires `Content-Length` (`411 Content-Length is required` when absent, e.g. chunked transfer encoding without `Content-Length`).
  - Corrupt archives (non-gzip bytes, truncated gzip streams, trailing bytes after the gzip trailer, tar `..` path traversal entries, and undeclared archive roots) fail with `422` (`Invalid backup archive`) and leave `<data>/.pp-restore` clean.
  - `POST /api/v2/installation/restore` uses `#[serde(deny_unknown_fields)]` (`400` validation problem on unknown fields, `400` malformed-request on invalid JSON or non-object JSON), requires exact `CONFIRMATION` (`400 Restore confirmation does not match`), and refuses non-matching, traversal, uppercase, or consumed `restore_id` values with `404` (`code: "restore_not_found"`).

## Failure, consumer refresh, rollback, and restart recovery evidence

[`rust/crates/pp-core/tests/ticket_t_62_backup_api.rs`](../rust/crates/pp-core/tests/ticket_t_62_backup_api.rs) exercises the complete boundary through real loopback HTTP requests against `product_router`, `backup_router`, and `Gateway::start_rust_only`:

1. **Flag-off isolation (`ticket_t_62_backup_api_flag_off_routes_absent_and_no_dirs_created`):** Verifies `product_router` returns `Ok(None)` and `backup_router` returns `404` across all 4 routes (including `HEAD`) for `None`, `"0"`, `"false"`, `"TRUE"`, and `""`, creating no `.pp-restore` or `backups/` directories.
2. **Lifecycle, digest guard, and zero secret leakage (`ticket_t_62_backup_api_lifecycle_digest_guard_and_zero_secret_leakage`):** Runs `POST /backup` -> `HEAD`/`GET /backup/archive` -> second `POST /backup` -> `409` stale-digest refusal -> `POST /restore/stage` -> `POST /restore`, plus direct `backup_router` with `PP_DESKTOP_REBUILD="true"`. Verifies zero `.pp-secrets` entries and zero plaintext secret bytes across compressed gzip, decompressed tar, and extracted SQLite bytes, while host `.pp-secrets/secrets.json` survives restore intact.
3. **Slot and restore exclusion (`ticket_t_62_backup_api_slot_and_restore_exclusion`):** Holds `WriterOwner` to verify HTTP `503` exclusions across competing backup create, `HEAD`/`GET` download, stage, and restore (`restore_busy`), verifies an active `ReaderCheckout` causes `POST /api/v2/installation/restore` to refuse with `Refusal::Busy` (`503 restore_busy`, `Storage work is still active; try again`) after `READER_DRAIN` while leaving live state and the staged restore intact, and verifies retry succeeds after release.
4. **Limits and security boundaries (`ticket_t_62_backup_api_limits_and_security_boundaries`):** Verifies `401` anonymous/bogus session, `403` foreign `Origin` / missing `Origin` / foreign `Host`, `411` missing `Content-Length` over chunked TCP, `422` corrupt/truncated/trailing/traversal/undeclared `.tar.gz`, `404 restore_not_found`, `400` confirmation mismatch, and `400` unknown JSON fields and malformed payloads.
5. **Consumer refresh, coherent rollback, and restart recovery (`ticket_t_62_backup_api_consumer_refresh_coherent_rollback_and_restart_recovery`):** Seeds Builds, drafts, History, `orders` module state, `date_format` setting, and an MCP-staged `pending_actions` row before backup; mutates Builds, proposals, settings, modules, and files after backup; confirms failed/wrong-confirmation restores keep live state coherent; executes confirmed restore and verifies immediately (without restart) that pre-restore cookies and API keys return `401` across `/api/v2/plans`, `/api/v2/proposals`, `/api/v2/installation/backup`, and `/mcp` (ADR 0018), `POST /auth/login` re-authenticates with the preserved user, `GET /api/v2/plans`, `/drafts`, `/history`, `/api/v2/proposals` (`invalidated_by_restore` + `409` on apply), `/settings/date-format`, `/health`, and disk files immediately reflect the backup; then shuts down `Server` and `WriterOwner`, reopens from disk, and verifies restored state persists, `.pp-restore` and `backups/export-*` are clean, stale `restore_id` returns `404 restore_not_found`, and new backups succeed.
6. **Legacy route retirement (`ticket_t_62_backup_api_legacy_node_routes_retired_404`):** Verifies all 8 legacy `backups.ts` routes under both `/` and `/api/v1` (plus `Accept: text/html` on `GET /backups`) return `404` on both `product_router` and `Gateway::start_rust_only` without touching `<data>/backups` or creating `.pp-restore`.

## Verification

```sh
cargo nextest run --locked --manifest-path rust/Cargo.toml --no-tests=fail -E 'test(ticket_t_62_backup_api)' --status-level=pass
cargo fmt --manifest-path rust/Cargo.toml --all -- --check
cargo clippy --locked --manifest-path rust/Cargo.toml -p pp-core --test ticket_t_62_backup_api -- -D warnings
cargo clippy --locked --manifest-path rust/Cargo.toml --no-default-features -p pp-core --lib -- -D warnings
ast-grep scan --config rust/sgconfig.yml rust/crates/pp-core/tests/ticket_t_62_backup_api.rs
python3 -B rust/scripts/check-ast-grep.py
python3 -B rust/scripts/check-boundaries.py
python3 -B scripts/check-large-files.py
just guidance
```
