# Whole-runtime cutover runbook

This runbook executes the [whole-runtime cutover](architecture.md#whole-runtime-cutover-and-rollback) defined in [ADR 0010](adr/0010-whole-runtime-cutover.md) and [ADR 0016](adr/0016-rust-owns-its-data-formats.md). Node and Rust never share a live data directory. Production execution requires separate owner approval after a timed rehearsal on a copy of the production data.

## Prerequisites and artifact pinning (Step 1)

1. Pin both release artifacts by commit and digest before touching data:
   - Pinned Node runtime (image digest or `web/apps/server` build + `node --version`).
   - Pinned Rust runtime (`pp-server` binary SHA-256 or `ghcr.io/print-partner/pp-server@sha256:...` digest, plus `rust/bundle-manifest.json` SHA-256).
2. Inventory the Node installation:
   - Supported input schema version (`31` through `34`; upgrade older installations once on Node v3.3.0 before cutover).
   - Database size (`print-partner.db*`), managed roots (`repos/`, `sources/`, `exports/`, `thumbs/`, `covers/`, `manifests/`, `assistant-domain/`, `custom_filaments.json`, `kit-catalog.*`, `path-hints.yaml`), account count (must be 1 owner account), `tenant_id` values (must be `default`), open working drafts, Checkoff links, unmatched prints, and pending printer sends.
   - Confirm free disk space at the Rust destination: at least `1x` total installation bytes plus `1x` database bytes plus `64 MiB` (plus one extra database copy for startup preflight; see [Node import](node-import.md#import)).
3. Confirm no print job is actively uploading or awaiting an unknown send result without a recorded job ID. Never retry or replay an unknown send during cutover.

## Rehearsal on a disposable copy (Step 2)

Run the timed rehearsal harness on a disposable copy of the production data folder or full backup archive (or fall back to the synthetic installation when no production copy is available, labeling the report as synthetic per [Synthetic installations](storage.md#synthetic-installations)):

```sh
# Build measured web assets and release pp-server first:
just ci --only web-assets
cargo build --locked --manifest-path rust/Cargo.toml --release -p pp-server

# Rehearse on a disposable copy of a real stopped Node folder or .tar.gz full backup:
python3 scripts/cutover-rehearsal.py \
  --from-copy /path/to/disposable-node-copy \
  --owner-email owner@example.test \
  --owner-password-env PP_REHEARSAL_PASSWORD \
  --report-json /tmp/cutover-rehearsal.json \
  --report-md /tmp/cutover-rehearsal.md

# Or run the synthetic fallback rehearsal (must be labeled synthetic):
python3 scripts/cutover-rehearsal.py --synthetic-seed 1138
```

`scripts/cutover-rehearsal.py` executes Steps 1 through 5 and the Rollback drill end-to-end against live Node and Rust-only `pp-server` processes plus a loopback Moonraker simulator, recording per-phase millisecond timings without printing secrets, passwords, cookies, bootstrap tokens, or API keys.

## Consistent Node backup and restore proof (Step 3)

1. Exclude external writes and take a consistent whole-installation backup through Node's supported backup endpoint (`POST /backups`), never a live `.db` file copy.
2. Drain and stop Node cleanly (`SIGTERM` / `docker stop`). Confirm exit `0`, zero running Node processes, and no `.desktop-lease` entry in the stopped data directory.
3. Record the SHA-256 digest of the backup archive and the stopped Node directory.
4. Restore the backup archive into a separate disposable Node directory (`POST /backups/restore`) and confirm immutable IDs (Builds, accepted Plan revisions, Required units, accepted Plates), open drafts, and unmatched prints match before proceeding.
5. Retain the pre-cutover Node copy and matching backup archive untouched for 90 days ([ADR 0010](adr/0010-whole-runtime-cutover.md#acceptance-window-2026-11-15)).

## Dry run and one-time import (Step 4)

Run the dry run first against the stopped Node folder (or full backup archive for installations within the 20 GiB / 100,000-entry archive limits; see [Dry-running a large installation from a snapshot](node-import.md#dry-running-a-large-installation-from-a-snapshot)):

```sh
PP_DESKTOP_REBUILD=1 pp-server import --from <stopped-node-dir-or-backup.tar.gz> --data <new-rust-dir> --dry-run
```

Verify the dry run exits `0`, lists zero unknown stored JSON shapes, zero non-`default` tenants, zero extra accounts, and zero missing current Source revisions. Then run the one-time import into a new empty directory:

```sh
PP_DESKTOP_REBUILD=1 pp-server import --from <stopped-node-dir-or-backup.tar.gz> --data <new-rust-dir>
```

Check all post-import gates before starting `pp-server`:

- Last output line reads `destination: an imported installation, ready to start with --data`.
- `<new-rust-dir>/.pp-rust-owned.json` exists and `<new-rust-dir>/import-report.json` has `"complete": true`.
- `sessions` and `password_reset_tokens` are empty; imported `queued` and `sending` sends arrived in `printer_send_queue` as `error` so nothing auto-sends on boot.
- The pre-cutover Node folder is byte-for-byte unchanged.
- Mutual exclusion holds: Node refuses `<new-rust-dir>` (`.pp-rust-owned.json`), Rust refuses the unmarked Node folder unchanged, and Rust refuses an unsupported newer schema with exit `78` (`EX_CONFIG`).

## Rust-only validation, go/no-go, and restart (Step 5)

Start `pp-server` in Rust-only mode (`PP_DESKTOP_REBUILD=1`) pointed at `<new-rust-dir>`:

```sh
PP_DESKTOP_REBUILD=1 PP_LISTEN_ADDR=127.0.0.1:8080 \
  pp-server --data <new-rust-dir> --web web --commit <pinned-sha> --status-file /tmp/pp-server.status.json
```

Validate before normal mutations or printer effects:

1. **Readiness and isolation:** `pp-server healthcheck liveness` and `pp-server healthcheck readiness` exit `0`; `GET /__runtime` reports `rust.state: "ready"` and `compat.state: "not_used"`; zero child processes exist under `pp-server`.
2. **Authentication and UI:** obtain one single-use URL with `pp-server bootstrap-url --data <new-rust-dir>`, confirm single-use redemption and no token in logs, confirm `GET /` serves the replacement UI (`apps/ui/dist/index.html`) with a style nonce, and sign in with the imported owner account.
3. **First-run and MCP:** `GET /api/v2/first-run` reports `data_state: "imported"`, `sharing_off: true`, and `import_summary.complete: true`. Existing API keys authenticate on `/api/v1/mcp` while missing or invalid keys fail closed (`401`/`403`).
4. **Data parity:** compare Builds, accepted Plan history, Plates, Required-unit tokens, open drafts, Checkoff links, unmatched prints, and send-queue items against the Step 1 inventory.
5. **Exports and backup:** verify checklist HTML, STL pack, managed 3MF, kit bundle export, and Rust whole-installation backup (`POST /api/v2/installation/backup`).
6. **Restart persistence:** stop `pp-server` with `SIGTERM` (exit `0`, complete shutdown receipt with `storage_released: true` and `compat_reaped: true`), start it again on `<new-rust-dir>`, and confirm state persists with zero replayed printer sends.

Record the owner go/no-go decision and authority switch.

## Acceptance window (Step 6)

Observe 7 days of real printing on Rust with no fallback to Node, including an evening Checkoff session and a clean restart ([ADR 0010](adr/0010-whole-runtime-cutover.md#acceptance-window-2026-11-15)). Keep the pre-cutover Node copy and matching pinned Node artifact for 90 days. Retire Node, old screens, and `pp-compat` only after the acceptance window passes under separate approval.

## Rollback procedure

Prefer fix-forward once Rust has accepted new writes. A rollback restores the pre-cutover state and **loses post-cutover changes**; it requires informed owner approval and cannot undo physical printer sends or Spoolman deductions.

1. Stop Rust cleanly (`SIGTERM` / `docker stop`) and wait for a complete shutdown receipt.
2. Leave `<new-rust-dir>` (database, `import-report.json`, logs, and managed files) untouched as post-mortem evidence. Never point Node at `<new-rust-dir>`.
3. Restore the verified pre-cutover Node backup archive (database and matching managed files) into a clean Node data directory, or switch back to the untouched pre-cutover Node directory.
4. Start the pinned Node runtime against that restored Node directory and verify pre-cutover Builds, drafts, and Checkoff state.
5. Reconcile any unknown printer sends or Spoolman effects explicitly before resuming sends.

## Rehearsal evidence

- [GRE-1110 timed rehearsal record (synthetic fallback)](records/gre-1110-cutover-rehearsal.md)
