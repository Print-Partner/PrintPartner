# GRE-406 (`T-17-credentials`): HTTP credentials, scrypt rehash, and guard contract

> **Retired gates:** RET-04 removed the `desktop_rebuild` Cargo feature and the `PP_DESKTOP_REBUILD` switch (GRE-2204, GRE-2209, GRE-2219). This page records the slice as it shipped. Every `desktop_rebuild` or `PP_DESKTOP_REBUILD` condition below now always holds, and the flag-off behavior it describes no longer exists.

Rust owns account credentials, sessions, password resets, OAuth state/identity
binding, and Tenant API keys across [`pp-api::auth`](../rust/crates/pp-api/src/auth/http.rs)
and [`pp-storage::auth`](../rust/crates/pp-storage/src/auth.rs) backed by a
single [`WriterOwner`](storage.md#one-writer).

## HTTP surface and root-only routing

[`auth_router`](../rust/crates/pp-api/src/auth/http.rs) mounts credential,
API-key, OAuth, and health routes only at the root prefix `/`, matching
Node's `web/apps/server/src/routes/auth.ts`,
`web/apps/server/src/routes/api-key-management.ts` (removed in GRE-1115; still at commit `4acbe1a9`),
and [`routes-inventory.json`](../fixtures/http/routes-inventory.json):

| Method | Path | Purpose | Unauthenticated / failure behavior |
| --- | --- | --- | --- |
| `GET` | `/auth/status` | First-run setup and recovery email availability | Always `200` (no account details) |
| `GET` | `/auth/me` | Current user (`provider`, `hasPassword`, `is_admin`, `multi_user`) | `401` (`Not authenticated`) or `403` when owner mapping is required |
| `POST` | `/auth/register` | Create user, hash password with Argon2id, issue session cookie | `400` validation, `403` closed / single-user exists, `409` duplicate email |
| `POST` | `/auth/login` | Verify Argon2id or legacy `scrypt` password, upgrade `scrypt`, issue session | `400` missing fields, `401` (`Invalid email or password`) |
| `POST` | `/auth/logout` | Revoke presented `pp_session` row and clear cookie (`Max-Age=0`) | Always `200` `{"ok":true}` while writer is running |
| `POST` | `/auth/change-password` | Verify current password, update hash, revoke all user sessions, mint fresh session | `401` before body parse if unauthenticated; `401` `current_password_rejected`; `400` on OAuth-only account |
| `POST` | `/auth/forgot-password` | Replace any pending reset token (`sha256` stored) and schedule mail when configured | Non-enumerating `200` (exposes `dev_reset_url` only when `dev_reset_exposure` is enabled without SMTP) |
| `POST` | `/auth/reset-password` | Redeem one-time token atomically, set Argon2id hash, revoke prior sessions, mint session | `400` (`Reset token is required`, password policy, or `Invalid or expired reset link`) |
| `GET` / `HEAD` | `/auth/github`, `/auth/discord` | Generate `state`, PKCE `S256` challenge (GitHub), `oauth_state` cookie, `302` redirect | `501` (`OAuth not configured`) when credentials absent; `403` on `cross-site` |
| `GET` / `HEAD` | `/auth/callback`, `/auth/discord/callback` | Validate `code`, `state`, and `oauth_state` browser binding, exchange, mint session | `400` (`Invalid OAuth state`) before network exchange; Discord callback `404` unless configured |
| `GET` / `HEAD` / `POST` | `/settings/api-keys` | List redacted key metadata or mint a one-time `ppk_...` tenant key (`201`) | `401` without valid `pp_session`; `keyHash` and plaintext never returned on list |
| `POST` | `/settings/api-keys/{id}/regenerate` | Atomically rotate key (`201`), invalidating prior secret | `401` unauthenticated; `404` unknown or foreign-tenant key |
| `DELETE` | `/settings/api-keys/{id}` | Revoke key (`200` `{"success":true}`) | `401` unauthenticated; `404` unknown or foreign-tenant key |
| `GET` / `HEAD` | `/health` | Auth readiness, degraded detail, OAuth capability flags | `200` even on client auth degradation; `503` if writer stopped |

Versioned `/api/v1/auth/*`, `/api/v2/auth/*`, and `/api/v1/settings/api-keys*`
paths are intentionally unmounted (`404`), pinned by
[`auth_http.rs`](../rust/crates/pp-api/tests/auth_http.rs) and
[`ticket_t_17_credentials.rs`](../rust/crates/pp-api/tests/ticket_t_17_credentials.rs).

With `desktop_rebuild` enabled, error responses render as RFC 9457
`application/problem+json` ([Problem responses](problem-responses.md)); with
`--no-default-features`, legacy `{detail, code?}` `application/json` bodies are
preserved ([`wire.rs`](../rust/crates/pp-api/src/auth/wire.rs)).

## Constant-time verification, rehash, CAS, and hostile cost bounds

- **Argon2id default & constant-time legacy `scrypt`:** New and rotated
  passwords use `Argon2::default()` (`$argon2id$v=19$m=19456,t=2,p=1$...`, 16-byte
  CSPRNG salt). Legacy Node `scrypt:16384:8:1:<salt>:<hash>` rows verify via
  `subtle::ConstantTimeEq` inside [`crypto.rs`](../rust/crates/pp-storage/src/auth/crypto.rs)
  and transparently rehash to `$argon2id$` inside the `Command::Login` writer
  transaction using compare-and-set on the loaded `password_hash` (with one bounded
  re-verify retry on `CredentialChanged`). Legacy passwords shorter than 8 UTF-16
  code units still verify without rehash. Upgraded `$argon2id$` hashes persist
  across full `WriterOwner` shutdown and reopen with no Node writer present.
- **Hostile hash cost rejection before KDF:** Before calling either KDF,
  `verify_with_kdf` rejects stored hashes exceeding 512 bytes, passwords exceeding
  4,096 bytes, `scrypt` parameters other than `16384:8:1` or salt/digest lengths
  other than `16`/`64` bytes, and Argon2id hashes with anything other than `v=19`,
  `m=19456`, `t=2`, `p=1`, 3 parameters, 22-char base64 salt, and 32-byte digest.
  Over HTTP, malformed or excessive-cost database hashes fail rapidly with `401`
  without panicking, wedging worker pools, or mutating `users.password_hash`.
- **Reset-token CAS & session revocation:** `POST /auth/forgot-password` generates
  a 32-byte random base64url token, stores only its SHA-256 hex digest in
  `password_reset_tokens` with a 1-hour expiry, and deletes any earlier token for
  that user. `POST /auth/reset-password` validates replacement password policy
  before touching the token, then atomically looks up the unexpired digest,
  updates `users.password_hash`, calls `invalidate` (deleting every `sessions`
  and `password_reset_tokens` row for that user), and issues a fresh session in
  one `BEGIN IMMEDIATE` transaction. Concurrent submissions of the same token yield
  strictly one `200` and reject duplicates with `400` (`Invalid or expired reset link`),
  and all prior sessions remain `401` after `WriterOwner` restart.
- **OAuth state, PKCE, and identity separation:** [`provider.rs`](../rust/crates/pp-api/src/auth/provider.rs)
  binds a random 32-byte `state` query parameter to an `HttpOnly; SameSite=Lax`
  `oauth_state` browser cookie digest (and PKCE `S256` verifier for GitHub),
  consuming flows at most once per matching `(provider, state, cookie)`. Gate-free
  tests verify configured/unconfigured start redirects, cross-provider/tampered
  state rejections (`400` before outbound HTTP), and `OAuthLogin`/`LinkIdentity`
  HTTP behavior (`/auth/me` `provider` + `hasPassword`, `400` OAuth-only password
  change, and password-reset recovery preserving the linked identity). Live
  fake-provider token/profile/email exchange parity is tested under
  `desktop_rebuild` in [`auth_oauth_parity.rs`](../rust/crates/pp-api/tests/auth_oauth_parity.rs)
  and [`provider_tests.rs`](../rust/crates/pp-api/src/auth/tests/provider_tests.rs).

## Inbound guards and single-writer ownership

- **HTTP admission guards:** Every request through `auth_router` must present a
  single `Host` matching the loopback listener (or admitted [`NetworkAdmission`](../rust/crates/pp-api/src/lib.rs)
  for explicit network listeners), carry zero `Forwarded` / `X-Forwarded-*`
  headers, reject `Sec-Fetch-Site: cross-site` on all non-callback routes (allowing
  `GET`/`HEAD` only on `/auth/callback` and `/auth/discord/callback`), enforce
  exact `Origin` on unsafe methods (`POST`, `DELETE`) and whenever `Origin` is
  present, enforce a `16,384`-byte body limit (`400` `Invalid JSON body`, checked
  after `Origin`/`Host` guards) and `16,384`-byte URI target limit (`414`), and apply per-peer rate
  limits (`20`/min across credential mutations, `10`/min on `POST /settings/api-keys`).
  See [Network sharing](network-sharing.md#inbound-guard-contract-gre-454) for the
  full gateway/API guard matrix.
- **Single-writer & Node retirement status:** [`WriterOwner`](storage.md#one-writer)
  holds an exclusive advisory lock on `printpartner.lock` and a `.desktop-lease`
  reservation; a second concurrent `WriterOwner::open` fails with
  `Data directory already owned`, and generic `SettingsClient` writes to
  `api_keys_v1` are refused (`Setting api_keys_v1 is owned by auth and changes only through auth requests`).
  When `WriterOwner` shuts down while `auth_router` is mounted, every auth read
  and mutation answers `503` (`Authentication temporarily unavailable`) with no
  fallback to a second writer or Node. Node's legacy `auth.ts` and
  `api-key-management.ts` were removed with the Node server (GRE-1115); the Rust-only runtime (`pp-server` and
  `pp-desktop` with `PP_DESKTOP_REBUILD=1`) owns all credential operations
  directly in Rust.

## Verification

- Storage-level credential, session, reset-rollback, hostile-cost, and key-atomicity
  proofs live in [`auth_operations.rs`](../rust/crates/pp-storage/tests/auth_operations.rs)
  (`ticket_t_17_credentials*`); HTTP-boundary proofs live in
  [`ticket_t_17_credentials.rs`](../rust/crates/pp-api/tests/ticket_t_17_credentials.rs)
  and are 100% gate-free so both commands below execute both crates:

```sh
cargo nextest run --locked --manifest-path rust/Cargo.toml --no-tests=fail -E 'test(ticket_t_17_credentials)' --status-level=pass
cargo nextest run --locked --manifest-path rust/Cargo.toml -p pp-storage -p pp-api --no-default-features --no-tests=fail -E 'test(ticket_t_17_credentials)' --status-level=pass
cargo clippy --locked --manifest-path rust/Cargo.toml -p pp-api --test ticket_t_17_credentials -- -D warnings
cargo clippy --locked --manifest-path rust/Cargo.toml --no-default-features -p pp-api --test ticket_t_17_credentials -- -D warnings
```
