# Pairing and devices

A signed-in user can pair another device, such as a phone on the shop network, with a six-digit code instead of a password. Settings -> Sharing and devices lists every signed-in session and revokes any one of them. This page is the backend contract (GRE-2171, part of GRE-350 T-18) and the replacement UI's screens for it (GRE-2172). Pairing does not open the network listener. Sharing stays off by default; see [Network sharing](network-sharing.md).

## Rules

- A pairing code is six random digits, single use, and expires 5 minutes after it is issued. Issuing a new code deletes the account's unredeemed one.
- A redeemed code creates an ordinary session for the account that issued it: the same user, admin flag and capabilities, the same 14-day lifetime, and the same `pp_session` cookie. There is no read-only role.
- Storage keeps only `SHA-256("pp-pairing:" + code)`. Codes, session tokens and their digests never appear in logs, tracing fields, error bodies or history.
- Redemption is limited to 5 attempts per source address per 10 minutes and 20 attempts from all sources per hour. A source over its limit is locked out until its oldest attempt leaves the window; a full global window locks out every source. A refused attempt counts; a rate-limited one does not.
- Revoking a device deletes its session. Its next HTTP request gets `401`, its `/api/v1/events` stream and job WebSockets close at once, and other sessions keep working.

## Schema 56

Step 56 runs only with `desktop_rebuild` and copies `backups/pre-schema56.db` first, like every step from 38.

- `sessions` gains nullable `device_name`, `user_agent`, `created_at`, `last_seen_at`, `paired_at` and `pairing_metadata` columns. Existing rows keep every value and get `NULL` in the new columns. The `sessions_device_created` trigger stamps `created_at` and `last_seen_at` on each new session. `last_seen_at` then moves forward at most once a minute, when the session is resolved (for example `GET /auth/me`).
- `pairing_codes` holds one row per issued code: issuing user and provider, code digest, `created_at`, `expires_at`, `consumed_at`, and the paired device id. The next issue or redemption deletes expired rows.
- `pairing_attempts` holds the source address and time of each counted attempt. Each redemption deletes rows older than an hour.

## Routes

The routes live on `auth_router` beside `/settings/api-keys` and follow its guards: exact Host and Origin, an Origin on every unsafe method, and no versioned `/api/v1` or `/api/v2` alias.

| Method | Path | Session | Result |
| --- | --- | --- | --- |
| `POST` | `/auth/pairing-codes` | Required | `201` `{code, qr_url, expires_at, ttl_seconds}` with `Cache-Control: no-store` |
| `POST` | `/auth/pairing-codes/redeem` | None | `200` `{user, device}` and a `pp_session` cookie; `401` for an unknown, expired, used or malformed code; `429` when rate limited |
| `GET` | `/settings/devices` | Required | `200` `{total, devices}` |
| `DELETE` | `/settings/devices/{id}` | Required | `200` `{"success":true}`; `404` for an unknown id or another account's device |

`qr_url` is `<origin>/login#pairing-code=<code>`. The code is in the fragment, so a browser never sends it to the server or a proxy log. The redeem body is `{"code": "123456", "device_name": "Shop tablet"}`; `device_name` is optional and clipped to 64 characters, and the `User-Agent` header is stored clipped to 256.

Each device has `id`, `device_name`, `user_agent`, `provider`, `created_at`, `last_seen_at`, `paired_at`, `expires_at` and `current`. `id` is the first 32 hex digits of `SHA-256("pp-device:" + session digest)`; it identifies the session but cannot be used as one. `current` marks the caller's own session.

## Replacement UI

GRE-2172 adds the four routes to `pp-api`'s client contract as `createPairingCode`, `redeemPairingCode`, `listDevices` and `revokeDevice`, so `@print-partner/rust-client` generates them. `web/apps/ui` calls them through `src/core/devices.ts`.

- Settings -> Sharing and devices lists every session: name (or "Unnamed device"), user agent, sign-in provider, paired or signed-in time, last seen, session end, and a "Current device" tag. It never shows a token or digest.
- Pair a device issues a code and shows it with a countdown from `ttl_seconds`, Copy code, Copy pairing link, and a QR code of `qr_url`. `src/settings/qr.ts` draws the QR code in the page (byte mode, level M, versions 1 to 10); no request leaves the page.
- Revoke ends another device's session at once and reads the list again. Revoking the current device asks first, then opens `/login` on success.
- **Revoke this device** and the header's **Sign out** list unsaved Plan edits by Build, including saves the core has yet to confirm. **Cancel** keeps the page and the edits. The user can still sign out if a save never finishes. Plan fields are read-only until the sign-out request finishes.
- `/login` has a "Pair with a 6-digit code" form with an optional device name. A `/login#pairing-code=<code>` link opens it with the code filled in and replaces the history entry without the fragment, keeping `?next=`. A refusal shows "Invalid or expired pairing code" (`401`) or "Too many pairing attempts; try again later" (`429`) and never repeats the code. A success opens the `next` page.

Network sharing and HTTPS trust are still set where Print Partner runs, not on this screen.

## Redemption

Redemption runs in one `BEGIN IMMEDIATE` transaction on the auth writer:

1. Delete attempts older than an hour and expired codes.
2. Count the source's attempts in the last 10 minutes and all attempts in the last hour.
3. Compare the presented digest with every live code in constant time, without stopping at a match, or with a fixed decoy when no code is live.
4. Stop with `429` if either window is full. Otherwise record the attempt.
5. Claim the matching code with `UPDATE ... WHERE consumed_at IS NULL AND expires_at > now`, create the session, and store its device metadata.

The writer runs one transaction at a time and the claim is conditional, so concurrent redemptions of one code have at most one winner. A refused or rate-limited attempt still commits its bookkeeping.

## Revocation

`DELETE /settings/devices/{id}` and logout run on the auth writer. After each auth commit the writer rechecks every job subscription, so a revoked session's job WebSocket closes with `1008 Session revoked`, and wakes every `/api/v1/events` stream, so a revoked session's stream re-reads, fails authentication and ends. Neither waits for a heartbeat. `GET /ws/printers` rechecks its credential before each 15-second heartbeat, so a revoked session's printer stream ends within one heartbeat.

## Tests

`cargo nextest run -E 'test(ticket_t_18)'` runs the storage cases (schema 56 on existing sessions, hashing, replay, expiry, concurrent redemption, both rate limits), the job-stream revocation case, and the HTTP cases (routes, `429`, cross-account refusal, SSE closing on revoke, no secret in responses or logs).
