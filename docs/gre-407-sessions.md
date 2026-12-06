# GRE-407 (`T-17-sessions`): Session, API-Key, WebSocket, MCP, and Desktop-Envelope Contract

Rust owns browser session cookies (`pp_session`), tenant API keys (`ppk_...`),
tenant derivation, live job WebSocket authority, key-only MCP admission, and
desktop gateway bootstrap/sign-out without Node dual writes or fallback.

## Ownership boundaries and `pp-services` clarification

| Layer | Crate / module | Responsibility |
| --- | --- | --- |
| Storage authority | [`pp-storage::auth`](../rust/crates/pp-storage/src/auth.rs), [`keys.rs`](../rust/crates/pp-storage/src/auth/keys.rs), [`policy.rs`](../rust/crates/pp-storage/src/auth/policy.rs), [`authority.rs`](../rust/crates/pp-storage/src/auth/authority.rs), [`subscriptions.rs`](../rust/crates/pp-storage/src/jobs/subscriptions.rs) | SQLite `sessions` & `api_keys_v1` transactions under single [`WriterOwner`](storage.md#one-writer), `AuthLifetimes`, `AuthPolicy`, `authority_change` stream revalidation |
| HTTP / WS / MCP admission | [`pp-api::auth`](../rust/crates/pp-api/src/auth/http.rs), [`loopback.rs`](../rust/crates/pp-api/src/loopback.rs), [`jobs.rs`](../rust/crates/pp-api/src/jobs.rs), [`mcp.rs`](../rust/crates/pp-api/src/mcp.rs) | Root-only auth & API-key routes, cookie/API-key extraction, `/ws/jobs/{id}` `1008` closes, key-only `/mcp` & key-bound `SessionKeys` |
| Gateway & bootstrap | [`pp-gateway`](../rust/crates/pp-gateway/src/lib.rs), [`rust_only.rs`](../rust/crates/pp-gateway/src/rust_only.rs) | Single-use `/__desktop/bootstrap` -> `pp_desktop_<port>` cookie, `Host`/`Origin` checks, `POST /auth/logout` `SignOut::{EndsRuntime, KeepsServing}` |
| Composition & proofs | [`pp-core::rebuild_api`](../rust/crates/pp-core/src/rebuild_api.rs), [`ticket_t_17_sessions.rs`](../rust/crates/pp-core/tests/ticket_t_17_sessions.rs) | Composes `product_router`, `read_router`, `draft_router`, `job_router`, and `Gateway::start_rust_only` end-to-end |

- **`pp-services` stale path clarification:** [`pp-services`](../rust/crates/pp-services/README.md)
  holds **no** session-cookie, password, or API-key authentication logic.
  `pp_services::mcp_domain::McpSession` stores only in-memory staged proposals
  after [`pp-api::mcp`](../rust/crates/pp-api/src/mcp.rs) has already
  authenticated the caller's `ppk_` key. Composed session, API-key, WebSocket,
  MCP, and desktop-gateway proofs therefore live in
  [`ticket_t_17_sessions.rs`](../rust/crates/pp-core/tests/ticket_t_17_sessions.rs),
  complementing storage proofs in
  [`auth_operations.rs`](../rust/crates/pp-storage/tests/auth_operations.rs)
  and credential HTTP proofs in
  [`ticket_t_17_credentials.rs`](../rust/crates/pp-api/tests/ticket_t_17_credentials.rs).

## Root-only routing, credential extraction, and MCP isolation

- **Root-only auth & API-key paths:** `/auth/me`, `/auth/status`,
  `/auth/register`, `/auth/login`, `/auth/logout`, `/auth/forgot-password`,
  `/auth/reset-password`, `/auth/change-password`, `/settings/api-keys`,
  `/settings/api-keys/{id}`, `/settings/api-keys/{id}/regenerate`, and `/health`
  are mounted only at `/`. Authenticated requests to prefixed paths
  (`/api/v1/auth/*`, `/api/v2/auth/*`, `/api/v1/settings/api-keys*`,
  `/api/v2/settings/api-keys*`) answer `404`, while unauthenticated requests
  to `/api/v1/*` or `/api/v2/*` fail closed `401` at the nested API guard
  before route lookup.
- **Credential separation:**
  - `/auth/me` and `/settings/api-keys*` read only `pp_session` via
    [`wire::session`](../rust/crates/pp-api/src/auth/wire.rs) and reject API
    keys with `401`.
  - API and job routes (`/api/v2/plans`, `/api/v1/jobs`, `/ws/jobs/{id}`) accept
    either a single `pp_session` cookie or one API key (`Authorization: Bearer <key>`
    or `X-Print-Partner-API-Key: <key>`) via
    [`loopback::principal`](../rust/crates/pp-api/src/loopback.rs), rejecting
    duplicate `pp_session` cookies, empty/oversized tokens (`> 4096` bytes), and
    mixed cookie + API-key headers with `401`.
  - `/mcp` and `/api/v1/mcp` accept **only** valid `ppk_` API keys scoped to the
    configured `api_key_tenant` (`401 Valid API key required` for cookies,
    mixed cookie + key headers, unknown/expired/revoked keys) and bind each
    `mcp-session-id` in memory to the opening `key_id` (`404 Not Found: Session not found`
    for any other key, including a newly rotated key).

## Legacy formats, TTL expiration, and tenant derivation

- **Legacy `pp_session` cookies and schema upgrade:** Any non-empty cookie token
  (`<= 4096` bytes) whose SHA-256 hex digest matches `sessions.id` with
  `expires_at > now` resolves. Pre-`provider` Node `sessions` tables receive
  `provider TEXT NOT NULL DEFAULT 'email'` during `WriterOwner` schema upgrade;
  unrecognized `provider` values fail closed.
- **Legacy `ppk_` API keys:** Keys are `ppk_<64 hex>` (68 chars) with
  `id = key_<16 hex>` and HMAC-SHA256(`"print-partner:settings-api-key:v1"`, raw)
  stored as `keyHash` in `app_settings` (`api_keys_v1`). Legacy base64-encoded
  or un-hashed `keyHash` values migrate transparently to 64-hex HMAC digests on
  load/resolution while preserving access across `WriterOwner` restart; the raw
  base64 string itself never authenticates (`401`).
- **TTL expiration (`AuthLifetimes`):** `AuthLifetimes::default()` issues
  14-day sessions (`1,209,600` seconds; `HttpOnly; SameSite=Lax; Path=/`) and
  non-expiring API keys (`expiresAt: null`). `AuthLifetimes::shorter(session, key)`
  enforces bounded lifetimes in SQLite; once expired, HTTP routes and `/mcp`
  immediately return `401`, and open `/ws/jobs/{id}` streams close with
  `(1008, "Session expired")`.
- **Tenant derivation & `OwnerMappingRequired` (`403`):**
  - `SessionTenantPolicy::SingleAccountDefault` ([`desktop_policy`](../rust/crates/pp-core/src/rebuild_api.rs))
    maps the single account (`user_id` UUID `!= "default"`) to tenant `"default"`,
    aligning session-created plans/jobs/keys with `DESKTOP_TENANT = "default"`.
  - `SessionTenantPolicy::AccountTenant` sets `tenant_id = user.user_id`, isolating
    plans, jobs, `/ws/jobs/{id}`, API keys, and `/mcp` per user.
  - When `SingleAccountDefault` sees more than one row in `users`, `/health`
    reports `200` with `owner_mapping_required: true`, `authenticated: false`,
    and `degraded_detail: "Explicit account owner mapping is required"`, while
    `/auth/me`, `/auth/login`, `/api/v2/plans`, `/settings/api-keys*`,
    `/api/v1/jobs`, and `/ws/jobs/{id}` fail closed with `403`
    (`"Explicit account owner mapping is required"`).

## Immediate invalidation and desktop provenance

- **Revocation across HTTP, live WebSockets, `/mcp`, and restart:**
  - `POST /auth/logout` deletes the presented `pp_session` row and clears the
    cookie (`Max-Age=0`), leaving sibling sessions and tenant API keys intact.
  - `POST /auth/change-password` and `POST /auth/reset-password` revoke every
    `sessions` and `password_reset_tokens` row for that user and issue a fresh
    session while preserving active tenant `ppk_` API keys.
  - `DELETE /settings/api-keys/{id}` and `POST /settings/api-keys/{id}/regenerate`
    deactivate the prior key (`isActive: false`).
  - All `pp-storage::auth` writes execute inside `jobs::authority_change`,
    revalidating live `JobSubscription` streams before releasing the writer gate
    so affected `/ws/jobs/{id}` sockets close immediately with
    `(1008, "Session revoked")` and zero leaked post-revocation frames, `/mcp`
    immediately returns `401`, and revocations persist across `WriterOwner`
    shutdown/reopen with no Node writer.
- **Desktop bootstrap cookie & envelope provenance:**
  - `Gateway::start_rust_only` redeems a single-use 60-second
    `/__desktop/bootstrap?token=...` URL into an `HttpOnly; SameSite=Strict`
    `pp_desktop_<port>` cookie.
  - Valid `pp_desktop_<port>` admission and retired Node compatibility headers
    (`x-pp-principal`, `x-pp-signature`) never establish or escalate a local
    account session when `pp_session` is missing, arbitrary, or revoked (`401`
    on HTTP, WS, and `/mcp`).
  - `POST /auth/logout` through `Gateway::start_rust_only` invokes Rust
    `auth_router` first to revoke the account session cleanly without dual writes
    or Node fallback, then either clears gateway sessions and cancels
    `shutdown_requested` (`SignOut::EndsRuntime`) or keeps the gateway serving
    `/health` and `/login` (`SignOut::KeepsServing`) while keeping the revoked
    account session `401`.

## Verification

[`ticket_t_17_sessions.rs`](../rust/crates/pp-core/tests/ticket_t_17_sessions.rs)
contains four composed integration suites:

1. `ticket_t_17_sessions_legacy_formats_and_ttl_expiration`
2. `ticket_t_17_sessions_tenant_derivation_and_owner_mapping_required`
3. `ticket_t_17_sessions_revocation_invalidates_http_ws_and_mcp_across_reopen`
4. `ticket_t_17_sessions_desktop_bootstrap_and_logout_without_node_fallback`

Run locally with a private `0700` `TMPDIR` and a temporary empty release manifest
outside the repository so no `rust/bundle-manifest.json` or `web/node_modules`
artifact is left behind:

```sh
umask 0022
mkdir -p "$HOME/.cache/pp-tmp" && chmod 700 "$HOME/.cache/pp-tmp"
TMP_MANIFEST="$(mktemp "$HOME/.cache/pp-tmp/pp-manifest-XXXXXX.json")"
trap 'rm -f "$TMP_MANIFEST"' EXIT
printf '{}' > "$TMP_MANIFEST"

TMPDIR="$HOME/.cache/pp-tmp" PP_DESKTOP_RELEASE_MANIFEST="$TMP_MANIFEST" \
  cargo nextest run --locked --manifest-path rust/Cargo.toml --no-tests=fail -E 'test(ticket_t_17_sessions)' --status-level=pass
PP_DESKTOP_RELEASE_MANIFEST="$TMP_MANIFEST" \
  cargo clippy --locked --manifest-path rust/Cargo.toml -p pp-core --test ticket_t_17_sessions -- -D warnings
cargo fmt --manifest-path rust/Cargo.toml --all -- --check
ast-grep scan --config rust/sgconfig.yml rust/crates/pp-core/tests/ticket_t_17_sessions.rs
python3 -B scripts/check-large-files.py
just guidance
```
