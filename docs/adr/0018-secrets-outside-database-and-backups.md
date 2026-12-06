# Secrets stay outside the database and backup archives

Status: Accepted 2026-12-05 by maintainer (D. Chad Lynch). Supersedes the 2026-11-13 architect's ruling on GRE-412 in [Node import](../node-import.md#copied-unchanged).

Plaintext service credentials and bearer tokens must not remain permanently inside Print Partner's SQLite database or travel inside whole-installation backup archives. This aligns Print Partner's credential handling with OWASP ASVS V2.10 (service authentication verification), OWASP ASVS V6.2 (protecting stored secrets outside general application and backup data), and CWE-312 (cleartext storage of sensitive information).

## Decision

1. **Move plaintext secrets out of SQLite via `native_secrets`:** Plaintext external credentials—including `github_pat`, Discord and outbound webhook URLs/secrets, and integration credentials (`moonraker`, `prusalink`, `spoolman`, `bambu`, `home_assistant`, `ai_assistant`, `slicer_sidecar`)—move out of SQLite into the OS keychain on desktop (namespace `com.poitee.printpartner`, [ADR 0005](0005-desktop-product-identity.md#data-keychain-signing-and-updates)) and a `0600` non-backup secret file in Docker via `pp_storage::native_secrets`.
2. **Scrub all secrets from whole-installation backup archives:** Every archive built by `pp_storage::archive` (`WriterOwner::create_archive` and `InstallationClient::export_backup`) scrubs all secret settings, secret JSON fields, credentialed URL components, and ephemeral credential/session/webhook/share tables from a temporary SQLite snapshot copy before archiving ([Storage](../storage.md#backup-archive-secret-scrubbing)). The live source database stays untouched, deleted bytes are overwritten and compacted out of the snapshot (`PRAGMA secure_delete = ON`, `PRAGMA journal_mode = DELETE`, and `VACUUM INTO`) so no credential bytes linger in freelist pages or unallocated space, and corrupt `integrations` JSON fails closed instead of writing an archive.
3. **Retain host secret-store entries across restore:** Restoring an archive preserves `users` (account records and password hashes needed for single-user sign-in) and non-secret integration/application metadata while keeping local host secret-store entries untouched without overwriting them from backups. Integrations with absent credentials load cleanly with `has_api_key = false` and `has_password = false` and report missing credentials without breaking intact integrations or settings.
4. **Idempotent SQLite migration without logging values:** An idempotent SQLite migration (Slice 2, following `GRE-2165`) migrates and clears plaintext secret values from `app_settings` and integration configs into `native_secrets` without logging any secret value (extending [GRE-1006 log redaction](../gre-1006-log-redaction.md)).

## Scope and staging (`GRE-1006`)

- **Slice 1 (`GRE-2165`, this record):** Adopts ADR 0018 and enforces backup archive snapshot scrubbing in `pp_storage::archive`.
- **Node import (`docs/node-import.md`):** Until Slice 2 moves runtime secret storage to `native_secrets`, the one-time Node import ([ADR 0016](0016-rust-owns-its-data-formats.md)) continues to copy `github_pat` and `discord_notify_webhook_url` byte-exact from legacy Node databases while printing only their keys in reports. Any subsequent whole-installation backup archive scrubs those values before tarring.
- **Slice 2 (follows `GRE-2165`):** Wires `native_secrets` runtime storage (OS keychain on desktop, `0600` non-backup secret file in Docker), runs the idempotent SQLite cleanup migration, and exposes missing-credential status cleanly on restore.

## Consequences

- Backup archives are portable and safe to inspect or store without exposing external API keys, passwords, LAN access codes, PATs, webhooks, session tokens, password reset tokens, or share tokens.
- Restoring a backup onto another host—or after clearing the local host secret store—requires re-entering external service credentials whose values were excluded from the archive, while Builds, Plans, Plates, Checkoff history, `users`, and non-secret integration definitions survive intact.
- Restored databases contain no active `sessions` rows, so authenticated browser sessions must sign in again after restore.
