# Network sharing

The desktop app's "Share on network" setting serves the web UI to phones, tablets and other computers on the local network. This page will describe how to turn it on and how access is protected. The setting does not exist yet. Desktop startup keeps the Rust gateway on loopback; the runtime LAN listener below starts off. The Docker launcher can set an explicit listener; see [Docker image](docker.md#run).

## Rules

- Sharing is off by default.
- Every device on the network must sign in or pair with the desktop app before it can use the UI.

## To be written

The API milestone fills in these sections:

- Sign-in and sessions for a single user.
- Device pairing with a code or a QR code. The backend is in place: see [Pairing and devices](pairing-and-devices.md).
- Optional TLS and mDNS discovery.
- The firewall self-test.

The Docker image does not use this setting. It requires sign-in. See [Docker image](docker.md).

## Runtime LAN listener toggle and port fallback (GRE-374)

The desktop gateway can open a second listener for the local network while it runs. The backend is in place; no setting or UI turns it on yet. Code: [`pp-gateway/src/lan.rs`](../rust/crates/pp-gateway/src/lan.rs), [`pp-core/src/network.rs`](../rust/crates/pp-core/src/network.rs).

- **Off by default.** `Gateway::start_rust_only` and desktop `CoreRuntime` start with the LAN listener off: `enabled: false`, `address`, `requested_port` and `actual_port` `null`, `fallback_used: false`. `GET /__runtime` adds a `lan` object only while the listener runs.
- **Control.** `Gateway::lan_control()` and `CoreRuntime::lan_control()` return a `LanListenerControl` with `enable(config)`, `disable()` and `status()`. Calls run on the gateway's runtime, one at a time.
  - `enable` with `LanListenerConfig { bind_ip, preferred_port }`. The default is `0.0.0.0:8080` (`DEFAULT_LAN_PORT`). Tests bind `127.0.0.1`.
  - `enable` while the listener runs with the same config returns its status. With another config it fails with `LanError::Reconfigure` and the running listener stays. Disable first.
  - `enable` while the gateway drains or after it stopped fails with `LanError::Stopping`.
  - `disable` is idempotent. It stops only the LAN accept task, closes only LAN connections, and drops the LAN socket. The loopback listener, desktop sessions and cookies, printer watchers, shutdown state and runtime workers keep running.
  - `Gateway::stop` closes a running LAN listener before the loopback listener.
- **Port fallback.** `preferred_port` is tried first. On `AddrInUse`, the next `LAN_FALLBACK_SCAN_COUNT` (10) ports are tried in order, stopping at 65535. If they are all in use, the OS picks a port (`bind_ip:0`). `preferred_port: 0` asks the OS directly.
  - On success, status reports `enabled: true`, the bound `address`, `requested_port`, `actual_port`, and `fallback_used: true` when `preferred_port` is not 0 and the bound port differs from it.
  - Any other bind error, or `AddrInUse` on every port including the OS port, returns `LanError::Bind`. The listener stays off and no task starts.
- **Admission.** The gateway marks each request the LAN listener accepted with `pp_gateway::LanRequest`. Those requests get the explicit-listener checks below: a literal IP `Host`, matching `Origin`, no forwarded headers, no `Sec-Fetch-Site: cross-site`. On desktop, `pp-core` adds `pp_api::NetworkAdmission` only to marked requests, so loopback requests keep the desktop authority. Non-MCP requests still need a desktop session cookie, and MCP still needs an API key.
- **Known gap.** The desktop MCP router keeps rmcp's Host and Origin allowlists set to the loopback authority. Over the LAN listener, the key guard refuses missing and invalid keys, but rmcp answers a valid key with `403` because the LAN `Host` is not on its allowlist. Opening MCP to LAN peers needs that router to follow `NetworkAdmission`, as on the explicit listener.

## Inbound guard contract (GRE-454)

All Rust-only HTTP, WebSocket, and MCP endpoints are admitted by [`pp-gateway`](../rust/crates/pp-gateway/src/lib.rs) (with [`rust_only`](../rust/crates/pp-gateway/src/rust_only.rs) and [`pp_net::inbound`](../rust/crates/pp-net/src/inbound.rs)) in front of [`pp-api`](../rust/crates/pp-api/src/loopback.rs) guards:

- **Exact `Host` and URI authority.** Desktop loopback (`Gateway::start_rust_only`) requires a single `Host` equal to the bound loopback `127.0.0.1:<port>` or `[::1]:<port>` and an origin-form request target (`pp_net::target::CanonicalTarget`). Explicit network listeners (`Gateway::start_rust_only_with_network` with `mode.network = true`) require a single literal IPv4 or IPv6 `Host` (no DNS names such as `localhost` or `attacker.example`, no `0.0.0.0` or `[::]` unspecified/multicast addresses, no `@` userinfo, valid port, and matching URI authority if present). Invalid `Host` or authority mismatches fail (`400` or `403`) before reaching product handlers.
- **`Forwarded` and `X-Forwarded-*` rejection.** `Forwarded`, `X-Forwarded-Host`, `X-Forwarded-Proto`, and `X-Forwarded-For` never spoof admitted `Host`, `Origin`, or CSP WebSocket origins on loopback, and `pp-net::inbound` plus `pp-api` route guards ([`loopback::admit`](../rust/crates/pp-api/src/loopback.rs), [`auth::http`](../rust/crates/pp-api/src/auth/http.rs)) actively refuse them with `403`.
- **Exact `Origin` on unsafe methods and WebSocket upgrades.** Any presented `Origin` must be single-valued and equal `http://{Host}` (exact scheme and port). Unsafe HTTP methods (`POST`, `PUT`, `PATCH`, `DELETE`, except API-key-authenticated MCP endpoints) and all `Upgrade` requests (including WebSocket handshakes on `/ws/printers` and `/ws/jobs/1`) require `Origin` and fail `403` when missing, foreign, wrong-scheme, wrong-port, or duplicated, even with a valid desktop session cookie.
- **`Sec-Fetch-Site: cross-site` refusal.** Explicit network listener admission (`pp-net::inbound`) and `pp-api` HTTP/WS/MCP guards refuse `Sec-Fetch-Site: cross-site` with `403` (preserving only GET/HEAD OAuth callbacks in `auth::http`).
- **No arbitrary CORS reflection.** Neither `pp-gateway` nor `pp-api` emits `Access-Control-Allow-Origin`, `Access-Control-Allow-Credentials`, or `Access-Control-Allow-Methods` on foreign `Origin` requests, `OPTIONS` preflights, or accepted same-origin responses.
- **Bootstrap, session isolation, and retired direct-3MF.** `/__desktop/bootstrap` redeems one-time tokens only on `GET` requests with valid `Host` and `Origin` (and non-`cross-site` on explicit listeners), leaving the token unconsumed on refusal and issuing `HttpOnly; SameSite=Strict` cookies on success. Unauthenticated `/__runtime`, `/auth/logout`, and `/api/v1/*` fail `401`. Authenticated `POST /jobs/export-direct-3mf` and `POST /api/v1/jobs/export-direct-3mf` return `410` (`direct_3mf_job_retired`) at the gateway.
- **MCP API-key guard.** `/mcp` and `/api/v1/mcp` bypass the desktop session cookie at the gateway so [`pp-api::mcp`](../rust/crates/pp-api/src/mcp.rs) enforces API-key authentication (`Authorization: Bearer ppk_...` or `X-Print-Partner-API-Key: ppk_...`) on both loopback and explicit listeners; look-alike paths (`/mcp/`, `/api/v1/mcp/`, `/MCP`) remain gated by the desktop cookie (`401`). Keyless `POST` (same-origin) and `GET` requests fail `401`, and desktop/account session cookies alone never authorize MCP (`401`). A valid API key with foreign/mismatched `Origin`, `Forwarded`/`X-Forwarded-*`, `Sec-Fetch-Site: cross-site`, or invalid `Host` fails `403`, while a valid API key with same-origin or omitted `Origin` (non-browser client) succeeds.

### Cleared GRE-454 decisions (2026-12-05)

- Keep the explicit literal-IP listener admission rule in [`rust/crates/pp-net/src/inbound.rs`](../rust/crates/pp-net/src/inbound.rs) (literal IPv4/IPv6 + port, no DNS names, no `Forwarded`/`X-Forwarded-*`, exact `Origin == http://{Host}`, `Sec-Fetch-Site: cross-site` refused); do not add a configured-origin allowlist.
- Keep `web/apps/server` (direct Node deployment) frozen and out of scope per [AGENTS.md](../AGENTS.md).
- Native macOS process isolation proof (`GRE-347`) was canceled; GRE-454 covers HTTP, WebSocket, CSP, iframe/capability isolation, and MCP guard fixtures.

Checks:

- `cargo nextest run --locked --manifest-path rust/Cargo.toml --no-tests=fail -E 'test(ticket_t_15_guards)' --status-level=pass` covers [`pp-gateway/tests/ticket_t_15_guards.rs`](../rust/crates/pp-gateway/tests/ticket_t_15_guards.rs), [`pp-api/tests/ticket_t_15_guards.rs`](../rust/crates/pp-api/tests/ticket_t_15_guards.rs), and [`pp-api/src/mcp/tests/ticket_t_15_guards.rs`](../rust/crates/pp-api/src/mcp/tests/ticket_t_15_guards.rs) under default features (`desktop_rebuild`).
- `cargo nextest run --locked --manifest-path rust/Cargo.toml -p pp-gateway -p pp-api --no-default-features --no-tests=fail -E 'test(ticket_t_15_guards)' --status-level=pass` covers the gate-free `pp-gateway` and `pp-api` auth guard suites without `desktop_rebuild`.

## Content security policy

The gateway sets `Content-Security-Policy` on every document and asset it serves. The policy depends on which UI build the gateway serves. `pp-core` names it with `pp_gateway::ServedUi` when it starts the Rust-only gateway:

- The old `apps/web` build, in every runtime (Node-backed, or Rust-only with `ServedUi::Legacy`): `frame-src 'none'; object-src 'none'; base-uri 'self'; frame-ancestors 'none'`, unchanged.
- The replacement `apps/ui` build on a Rust-only runtime (`desktop_rebuild` with `PP_DESKTOP_REBUILD=1` or `true`, and `ServedUi::Replacement`): the policy in [`replacement-csp.txt`](../rust/crates/pp-gateway/src/replacement-csp.txt), for the replacement UI (GRE-1117):

  ```text
  default-src 'none'; script-src 'self'; style-src 'self' 'nonce-<nonce>'; font-src 'self'; img-src 'self'; connect-src 'self' ws://<host>/ws/printers; worker-src 'self'; manifest-src 'self'; frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'
  ```

  Scripts, styles, fonts, images, workers and connections stay on the gateway's own origin. `connect-src` also names the printer event stream by its full `ws://` URL, because older WebKit builds do not match `ws:` to `'self'`. The gateway builds that URL for each response from the authority admission accepted for the request: `127.0.0.1:<port>` on the desktop's loopback listener, or the literal-IP Host the browser used on an explicit `PP_LISTEN_ADDR` listener. A browser at a LAN address or a different published port therefore gets its own WebSocket origin. There is no `'unsafe-inline'` and no `'unsafe-eval'`, and `base-uri` is `'none'`.

  Each document response gets a fresh 128-bit nonce. The gateway templates its verified in-memory `index.html` copy (never a `.gz` sibling) and inserts `<meta name="pp-style-nonce" nonce="<nonce>">` right after the `<head>` start tag, or after the doctype when there is no `<head>` tag. The document is always sent uncoded, even to a client that refuses `identity`. [`web/apps/ui/src/csp.ts`](../web/apps/ui/src/csp.ts) hands the nonce to Radix's scroll lock, the one library that inserts a `<style>` element at run time, and turns on Zod's jitless mode so Zod does not probe `new Function`. Asset responses carry the same policy without a nonce.

  With both rebuild gates on, `pp-server` and `pp-desktop` select the measured
  `web/apps/ui/dist` build through the gateway's replacement entry point.
  Startup verifies the exact `replacement_frontend` inventory and retains those
  bytes in memory. Replacement requests use only that inventory, without disk
  reads or gzip sibling lookup. A changed or missing inventory refuses startup,
  as does an `index.html` over 1 MiB, or a link at `apps/ui` or `apps/ui/dist`,
  including a dangling link. `apps` and the web root are not checked: the legacy
  build shares them, and verification canonicalizes through them.

  If the replacement build is absent, startup logs that fact once and verifies
  and serves the legacy build with its existing SPA paths and policy. The
  default runtime also keeps the old build and legacy policy. Replacement SPA
  fallback covers client paths such as `/today`, `/farm/log` and
  `/builds/12/history`; file requests and service routes keep their existing
  handling. Release packaging follows in
  [GRE-1387](https://linear.app/greetz/issue/GRE-1387).

Checks:

- `cargo nextest run --locked --manifest-path rust/Cargo.toml -p pp-gateway -E 'test(csp)'` checks both policies in all three runtimes, the nonce element's placement, a fresh nonce per document, and the uncoded document for an identity-refusing client.
- `web/apps/ui/test/browser/csp.browser.mjs` (part of `npm run test:browser`) loads the built replacement UI under the template's policy in Chromium and WebKitGTK. It requires no violation while the frame loads, the printer stream opens and the command palette's scroll lock applies, and requires a planted external script, a planted inline script and an external `fetch` to be blocked without reaching the server. A control load without the policy shows all three run.
- `rust/tests/workflow_m0.py` and `rust/tests/gateway_product.py` run the Node-backed runtime and assert its legacy policy, with no `script-src`, `style-src`, `connect-src` or nonce.
