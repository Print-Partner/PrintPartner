# Network sharing

**Share on network** is a switch in the desktop app's tray, on an own install on macOS and Linux (GRE-1679) and Windows (GRE-1680). It is off by default. While it is on, phones, tablets and other computers on the home network open this install's screens over plain HTTP after they sign in or pair. They see the same library as the desktop window, not a copy. Desktop startup keeps the Rust gateway on loopback; the switch opens a second listener on this computer's home-network address, after the owner agrees to share over plain HTTP. The Docker launcher sets an explicit listener instead and has no switch; see [Docker image](docker.md#run).

## Rules

- Sharing is off by default.
- Every device on the network must sign in or pair with the desktop app before it can use the UI.
- MCP needs an API key on every listener, loopback included.

## Share on network switch (GRE-1679)

Code: [`pp-core/src/sharing.rs`](../rust/crates/pp-core/src/sharing.rs), [`pp-desktop/src/share.rs`](../rust/crates/pp-desktop/src/share.rs), `share_status`, `SHARE_CONSENT`, `shared_message` and `share_failed_message` in [`pp-desktop/src/tray.rs`](../rust/crates/pp-desktop/src/tray.rs).

Turn it on:

1. Open the desktop app on its own install and set a password (first run does this), or make a pairing code in Settings -> Sharing and devices.
2. In the tray, choose **Share on network**. A question titled `Share on your home network?` says that sharing is plain HTTP, that nothing is encrypted and anyone on the network can read what is sent, including a password, and that it is for a trusted network and never public Wi-Fi. Cancel is the default. Nothing is bound or saved until you choose **Share over plain HTTP**.
3. The item shows a check mark and the line under it reads `Shared at http://<this computer's home-network address>:8080`. A dialog shows the same address.
4. On the other device, open that address. Sign in with the account's email and password, or enter a six-digit pairing code on the sign-in page.

Choose **Share on network** again to turn it off. The line reads `Not shared on the network`.

- **Where it is.** Only the tray of an own install on macOS, Linux and Windows has the switch (`sharing::HAS_SWITCH` in `pp-core`). A [Connected app](desktop.md#connected-app) has none: it shares nothing. A Docker install has none: `CoreHandle::share_on_network()` returns `None` on a server start. A start without the switch never reads the saved choice.
- **Windows (GRE-1680).** The switch, the saved choice and the peer check are the same code as on macOS and Linux. What differs:
  - The question is a Windows message box (`windows::confirm` in `pp-desktop`) with OK and Cancel. rfd's message box on Windows cannot name buttons and makes OK the default, so Print Partner calls `MessageBoxW` itself with `MB_DEFBUTTON2`: Cancel is the default, and the text ends `Choose OK to share over plain HTTP. Cancel changes nothing.` (`tray::ok_cancel_text`).
  - Port fallback also moves on when Windows answers `WSAEACCES` (`PermissionDenied`): Windows says that for a port inside a range Hyper-V, WSL or Docker Desktop reserved (`netsh interface ipv4 show excludedportrange protocol=tcp`), and for a port another program holds with `SO_EXCLUSIVEADDRUSE`. See `lan_port_taken` in [`pp-gateway/src/lan.rs`](../rust/crates/pp-gateway/src/lan.rs). On macOS and Linux that error still ends the search.
  - Windows Defender Firewall asks once, when Print Partner first listens, whether to allow it, and blocks it on a network Windows calls Public whatever was answered. The dialog after sharing turns on says to allow it on private networks and to set the network to Private (`tray::firewall_hint`). Nothing checks this from the app; see "Not built yet".
  - Saving the choice uses `pp-os`'s write-through moves (`publish_rename`, `publish_new`), as every other data-directory file does on Windows.
- **Off.** A fresh install has no `share-on-network.json` and opens no network socket. Another device gets a refused connection.
- **Owner approval.** [Architecture](architecture.md#authentication-lan-and-mcp) requires informed owner approval before an insecure LAN option opens. The tray question is that approval. `ShareOnNetwork::turn_on` takes a `PlainHttpApproved` value, which the tray makes only after **Share over plain HTTP** (OK on Windows) is chosen. The next start reopens the listener on that earlier approval; turning the switch off withdraws it.
- **Home network only.** The switch never binds `0.0.0.0`. It asks the OS which address it routes from and binds that one address on port 8080, only if it is a private IPv4 address: `10.0.0.0/8`, `172.16.0.0/12` or `192.168.0.0/16`. A computer whose routed address is public, carrier-grade NAT (`100.64.0.0/10`), link-local or IPv6, or that has no network, gets `This computer has no home-network address` and nothing is bound or saved. Other interfaces on the computer, such as a VPN or a second network, do not get the listener.
- **Peers.** The gateway answers a request the LAN listener accepted with `403 Outside the home network` unless its TCP peer is a private IPv4 address or this computer. The check is the first thing `handle` in [`pp-gateway/src/lib.rs`](../rust/crates/pp-gateway/src/lib.rs) does, before any route, so it covers the page, static assets, `/health`, `/__runtime` and every product route alike. The peer is the address recorded when the connection was accepted; `Forwarded` and `X-Forwarded-For` headers do not change it, and a request with no recorded peer is refused. A connection that a router forwards from the internet keeps its public source address and is refused. This cannot see a peer that a NAT in front of this computer rewrites to a private address, so do not forward a router port to the shared address.
- **On.** [Port fallback](#runtime-lan-listener-toggle-and-port-fallback-gre-374) applies: the tray line and the dialog name the port that was bound, and the dialog says which port was in use. The address shown is the address bound, never `127.0.0.1`.
- **Nobody could sign in.** With no password, no live pairing code and no live paired device, the listener [refuses before it binds](#lan-requires-auth-gre-375). The dialog says to set a password or make a pairing code; sharing stays off and nothing is saved.
- **Saved choice.** `share-on-network.json` in the data directory holds `{"version":1,"enabled":true}` or `false`. Turning on opens the listener, then saves. Turning off saves, then closes the listener and its connections. The loopback listener, the desktop window and the printer watchers keep running either way.
- **A save that fails.** A save can fail before the new file is in place or after it (the directory sync follows publication), so after any failed save the switch reads the file back and acts on what it holds.
  - Turning on: if the file reads on, sharing stays on. Otherwise the listener closes.
  - Turning off: the listener always closes. If the file still reads on, the dialog `Share on network was not saved` says sharing is off now and that Print Partner will share again the next time it starts, and the tray line reads `Not shared now; shares again at next start`.
  - Turning off, with the new file in place but the directory sync failed: the file reads off now, but a crash or power loss could bring the earlier "on" back. This is not reported as saved. The dialog says the data folder did not confirm the choice, and the tray line reads `Not shared now; next start not confirmed` until a save lands or the next start reads the file. The same line and dialog cover a file that cannot be read back.
  - Turning on with the directory sync failed keeps sharing on, because the file reads on; a crash could then leave the next start off, which is the safe direction.
  - To retry a save of Off, turn the switch on and off again.
  - `ShareFailure::NotSaved { shares_at_next_start }` and `ShareOnNetwork::shares_at_next_start()` carry the saved state; `shared()` is the live state.
- **Next start.** The desktop launcher reads the file after the gateway is serving and reopens the listener when it says on. If the listener cannot open (nobody could sign in, no home-network address, no port), or the file is unreadable or from another version, sharing is off for that run and the file is left as it is. The tray line then says what the next start will do.
- **Backups.** The file is not a backup root, so a backup restored on another computer does not turn sharing on there.
- **What a network device gets.** The admission in [LAN requires auth](#lan-requires-auth-gre-375), [LAN WebSocket and rebinding](#lan-websocket-and-rebinding-gre-376) and the [inbound guard](#inbound-guard-contract-gre-454) is unchanged: a literal-IP `Host`, a matching `Origin`, the sign-in page until a session exists, and no trust from the address. Devices and sessions are listed and revoked in Settings -> Sharing and devices ([Pairing and devices](pairing-and-devices.md)).
- **First-run status.** `GET /api/v2/first-run` reports `sharing_off: false` while the listener serves.
- **Pairing link.** A pairing code made in the desktop window carries a link and QR code for the window's own loopback address. On the other device, open the shared address and type the code.

Checks:

- `cargo nextest run --locked --manifest-path rust/Cargo.toml --no-tests=fail -E 'test(ticket_gre_1679)'` runs:
  - `pp-core`'s `network/tests/share_on_network.rs`: off on a fresh install, refusal with nobody able to sign in, a signed-in LAN peer reading the same library, wrong-Origin and keyless MCP refusals, off closing the socket, the next start, bad files, binding only the home address or nothing, and a save of On or Off that fails before and after publication, including an Off whose directory sync fails.
  - `pp-gateway`'s `tests/ticket_t_40.rs`: `403` from the gateway for a LAN request from a public peer, with or without a forged forwarding header, on the document, a static asset, `/health`, `/__runtime` and a product route; home-network peers are served.
  - `sharing::tests`: which addresses count as the home network, and the address shown.
  - `pp-core/tests/share_on_network_runtime.rs`: a real launcher start on macOS, Linux or Windows has the switch and starts off; a server start has none.
  - `pp-desktop/tests/tray_status_badge.rs`: menu order, the consent question, and the texts for each failure.
  
  These tests bind `127.0.0.1` only; the bind answer is injected.
- `cargo nextest run --locked --manifest-path rust/Cargo.toml --no-tests=fail -E 'test(ticket_gre_1680)'` runs the Windows port rule (`pp-gateway`'s `tests/ticket_t_38.rs`) and the Windows question and firewall texts (`pp-desktop`'s `tests/tray_status_badge.rs`). The `rust (windows tests)` job runs the GRE-1679 and GRE-1680 tests of `pp-core`, `pp-gateway` and `pp-desktop` on Windows.

Not built yet:

- HTTPS for the switch. The listener and TLS primitives exist ([Optional LAN HTTPS (GRE-378)](#optional-lan-https-gre-378)); the switch serves plain HTTP inside the home network, which is why it asks first.
- mDNS discovery, and a control that runs the [firewall self-test](#lan-self-test-and-macos-firewall-guidance-gre-379). If the page does not open, allow Print Partner through the computer's firewall by hand; that section lists the macOS steps, and [Windows](#share-on-network-switch-gre-1679) above lists the Windows ones.
- A switch inside Settings (GRE-1339) and the phone bench (GRE-1104).

The Docker image does not use this setting. It requires sign-in. See [Docker image](docker.md).

## Runtime LAN listener toggle and port fallback (GRE-374)

The desktop gateway can open a second listener for the local network while it runs. The [Share on network switch](#share-on-network-switch-gre-1679) turns it on. Code: [`pp-gateway/src/lan.rs`](../rust/crates/pp-gateway/src/lan.rs), [`pp-core/src/network.rs`](../rust/crates/pp-core/src/network.rs).

- **Off by default.** `Gateway::start_rust_only` and desktop `CoreRuntime` start with the LAN listener off: `enabled: false`, `address`, `requested_port` and `actual_port` `null`, `fallback_used: false`. `GET /__runtime` adds a `lan` object only while the listener runs.
- **Control.** `Gateway::lan_control()` and `CoreRuntime::lan_control()` return a `LanListenerControl` with `enable(config)`, `disable()` and `status()`. Calls run on the gateway's runtime, one at a time.
  - `enable` with `LanListenerConfig { bind_ip, preferred_port }`. The default is `0.0.0.0:8080` (`DEFAULT_LAN_PORT`). Tests bind `127.0.0.1`.
  - `enable` while the listener runs with the same config returns its status. With another config it fails with `LanError::Reconfigure` and the running listener stays. Disable first.
  - `enable` while the gateway drains or after it stopped fails with `LanError::Stopping`.
  - `disable` is idempotent. It stops only the LAN accept task, closes only LAN connections, and drops the LAN socket. The loopback listener, desktop sessions and cookies, printer watchers, shutdown state and runtime workers keep running.
  - `Gateway::stop` closes a running LAN listener before the loopback listener.
- **Port fallback.** `preferred_port` is tried first. On `AddrInUse`, or on Windows `PermissionDenied` for a reserved port (GRE-1680), the next `LAN_FALLBACK_SCAN_COUNT` (10) ports are tried in order, stopping at 65535. If they are all in use, the OS picks a port (`bind_ip:0`). `preferred_port: 0` asks the OS directly.
  - On success, status reports `enabled: true`, the bound `address`, `requested_port`, `actual_port`, and `fallback_used: true` when `preferred_port` is not 0 and the bound port differs from it.
  - Any other bind error, or a taken port on every port including the OS port, returns `LanError::Bind`. The listener stays off and no task starts.
- **Admission.** The gateway marks each request the LAN listener accepted with `pp_gateway::LanRequest`. Plaintext HTTP LAN requests get the explicit-listener checks below: a literal IP `Host`, matching `http://` `Origin`, no forwarded headers, and no `Sec-Fetch-Site: cross-site`; on the optional LAN HTTPS listener (`enable_https`), `pp-gateway` admits a literal IP or an active certificate DNS SAN with matching `https://` `Origin` (see [Inbound guard contract](#inbound-guard-contract-gre-454) and [Optional LAN HTTPS](#optional-lan-https-gre-378), while desktop product-route HTTPS admission follows with desktop wiring). On desktop, `pp-core` adds `pp_api::NetworkAdmission` only to marked requests, so loopback requests keep the desktop authority. LAN peers sign in or pair; see [LAN requires auth](#lan-requires-auth-gre-375).

## LAN requires auth (GRE-375)

The LAN listener never serves a runtime nobody on the network can sign in to, and a LAN socket earns no trust from its address. Code: [`pp-gateway/src/lan.rs`](../rust/crates/pp-gateway/src/lan.rs), `lan_peer` in [`pp-gateway/src/lib.rs`](../rust/crates/pp-gateway/src/lib.rs), `StoredLanAuthReady` in [`pp-core/src/network.rs`](../rust/crates/pp-core/src/network.rs).

- **Enable fails closed.** Each `enable` that would bind asks a `LanAuthReady` gate first, before any socket exists. A gateway with no gate (`Gateway::set_lan_auth_ready` never called) refuses with `LanError::AuthRequired`. The desktop runtime attaches `StoredLanAuthReady`, which reads storage in one deferred transaction (`auth::Request::CheckLanAuthReady`) and reports ready when any of these holds:
  - a user has a non-blank `password_hash`;
  - a pairing code is unconsumed and unexpired;
  - a paired device session (`paired_at` set) is unexpired.

  OAuth-only users, blank hashes, spent or expired codes and expired device sessions do not count: `enable` returns `LanError::AuthRequired` and the listener stays off. A failed check returns `LanError::AuthCheckUnavailable`, also off. A listener already running keeps running.
- **No trust from the socket.** A peer at `127.0.0.1` on the LAN socket is a LAN peer. `/__desktop/bootstrap` answers `403` on the LAN socket and leaves the token unspent. A desktop session cookie still admits a request, as in GRE-374.
- **Without a desktop session**, the gateway counts a LAN request for the drain and grants nothing; the product routes verify any account session or API key against storage:
  - `GET /__runtime` answers `401`.
  - `GET /login` and static UI (`/assets/*`, `/icons/*`, `/favicon.ico`, `/logo.png`, `/manifest.json`) are served.
  - Other page navigations answer `303 See Other` to `/login` (`cache-control: no-store`, `referrer-policy: no-referrer`) unless the request carries a non-empty `pp_session` cookie.
  - `POST /auth/login`, `POST /auth/pairing-codes/redeem`, `GET /auth/me`, `GET /auth/status` and `GET /health` (and their `/api/v1` forms) go to the product routes, which refuse what needs a session.
  - MCP goes to its key guard, as before.
  - Every other path, WebSocket upgrades included (`/ws/printers`, `/ws/jobs/*`, `/ws/profile-sync`), needs a non-empty `pp_session` cookie, an `Authorization` header or an `X-Print-Partner-API-Key` header. Without one the gateway answers `401` before dispatch or upgrade.
- **Sign-out over LAN** (`POST /auth/logout`) revokes only the caller's account session. It never ends the desktop runtime or clears desktop sessions, unlike a loopback desktop sign-out.
- **Prompt revocation.** `pp_api::printer_stream::SessionRevocations` is one notifier shared by the auth routes and `/ws/printers`. Sign-out, a password change or reset, a device revocation (`DELETE /settings/devices/{id}`) and an API key revocation or rotation bump it; each open printer socket then checks its own credential against storage and closes with `1008 Authentication required` if it no longer reads. Sockets of other sessions stay open. Without a notice, sockets still recheck at each heartbeat.
- **MCP over LAN.** Every runtime turns off rmcp's fixed loopback Host and Origin allowlists. The key guard's `admit` checks the loopback authority, or the validated `NetworkAdmission` authority on the explicit and LAN listeners, so a LAN peer with a valid key gets `200`. Missing and invalid keys and account cookies alone are refused.

Checks:

- `cargo nextest run --locked --manifest-path rust/Cargo.toml --no-tests=fail -E 'test(ticket_t_39)'` runs [`pp-gateway/tests/ticket_t_39.rs`](../rust/crates/pp-gateway/tests/ticket_t_39.rs) (gate, admission matrix, LAN sign-out) and `pp-core`'s `network::ticket_t_39_tests` (stored readiness, sign-in and pairing over LAN, HTTP and `/ws/printers`, revocation within 2 seconds, MCP keys).

## LAN WebSocket and rebinding (GRE-376)

Code: [`pp-gateway/src/ws_limit.rs`](../rust/crates/pp-gateway/src/ws_limit.rs), `handle` and `serve_connection` in [`pp-gateway/src/lib.rs`](../rust/crates/pp-gateway/src/lib.rs).

- **Per-IP WebSocket cap.** A network peer, on the runtime LAN listener or an explicit `PP_LISTEN_ADDR` listener, holds at most `DEFAULT_MAX_WS_PER_IP` (8) upgraded WebSockets at once. The key is the TCP peer address the gateway accepted (`ConnectInfo`), with IPv4-mapped IPv6 folded into IPv4. `Forwarded` and `X-Forwarded-*` never change it; they are refused anyway. The next upgrade gets `429 Too Many Requests` before any product route runs, so `/ws/jobs/{id}` never calls `subscribe` for it. Desktop loopback upgrades are counted but never refused, because the loopback peer is the desktop itself.
- **Order.** Host, Origin, forwarded headers, `Sec-Fetch-Site` and the LAN credential check run first, so a rebinding (`Host: attacker.example:<port>` or `localhost:<port>`), foreign or missing `Origin`, spoofed or cross-site upgrade fails `400`, `401` or `403` without taking a place. The cap check runs last, just before dispatch.
- **Place lifetime.** A `101` response's permit moves into the connection's transport, which hyper hands to the WebSocket handler. The place comes back when that handler drops the socket: a close frame, a dropped TCP connection, a server close such as `1008` after revocation, or `1000` after a terminal job snapshot. Any other answer to an upgrade (`401`, `403`, `404`, `503`) frees the place at once. `Gateway::respond` callers own the transport, so the permit lives as long as they keep the `101` response. `respond` is a test seam: only `pp-gateway`'s unit tests and the default-off `test-support` feature, which only `[dev-dependencies]` entries enable, compile it (GRE-1414).
- **`/__runtime`.** `gateway.active_upgrades` reports live permits, loopback included: `0` when idle.
- **Tuning.** `Gateway::set_max_ws_per_ip(cap)` accepts 1 through 8; tests lower the cap with it. Nothing raises it.
- **`/ws/jobs/{id}` over LAN.** A signed-in or paired tablet gets the job's current public snapshot on each connect. A tablet that disconnects while the job moves gets the fresh state when it reconnects. A job that ended (`done`, `error`, `cancelled`) is retained: each reconnect sends that terminal snapshot, then closes `1000`.
- **Revocation.** `POST /auth/logout` over LAN and `DELETE /settings/devices/{id}` close that session's job sockets with `1008` and free their places. The revoked cookie then gets `401` before upgrade, and `subscribe` is never called.

Checks:

- `cargo nextest run --locked --manifest-path rust/Cargo.toml --no-tests=fail -E 'test(ticket_t_40)'` runs [`pp-gateway/src/tests/ticket_t_40.rs`](../rust/crates/pp-gateway/src/tests/ticket_t_40.rs) (cap, per-address budgets, place release, refused upgrades, rebinding and spoofing matrix on the explicit and LAN listeners, loopback counting; gate-free), the `ws_limit` unit tests, and `pp-core`'s `network::ticket_t_40_tests` (LAN `/ws/jobs/{id}` reconnect and terminal retention, the cap, rebinding fixtures, and sign-out and device revocation over real storage).

## LAN self-test and macOS firewall guidance (GRE-379)

The LAN self-test tells the user whether another device on the network could reach the running HTTP or HTTPS LAN listener, and if not, which stage failed. No setting or UI runs it yet. Code: [`pp-gateway/src/lan_self_test.rs`](../rust/crates/pp-gateway/src/lan_self_test.rs), `self_test` and `self_test_https` in [`pp-gateway/src/lan.rs`](../rust/crates/pp-gateway/src/lan.rs).

- **Entry points.** `LanListenerControl::self_test(hostname)` follows the active listener's protocol (HTTP on plaintext HTTP, HTTPS with OS platform roots on HTTPS) and `self_test_https(hostname, ca_cert_pem)` requires an active HTTPS listener (`https_not_enabled` on HTTP) with an optional explicit CA PEM; both use `SystemLanProbe`. `self_test_with(probe, hostname)` and `self_test_with_ca(probe, hostname, ca_cert_pem)` take any `LanSelfTestProbe` (`route`, `resolve_host`, `get_health`, `get_health_https`, `timeout`), so tests script each network call; `get_health_https` defaults to `io::ErrorKind::Unsupported`. All run on the gateway's runtime, snapshot listener status, leaf fingerprint, TLS swap revision, and generation before and after probing, and invalidate any succeeded or failed probe if the listener stops or changes mid-probe (revalidating `Bind` first for `listener_off`, `https_not_enabled`, or `loopback_bind`; otherwise failing the active stage with `listener_changed` and later stages `skipped`, resetting `guidance` to the literal IP when the endpoint is unchanged, and clearing stale `lan_address` and `guidance` when the endpoint changes). Neither changes the listener.
- **Stages.** `Bind`, `Route`, `Dns`, `Reachability` run in that order. The first failure ends the test; later stages report `skipped`. `Dns` also reports `skipped` when no hostname is given.
  - `Bind` fails with `listener_off` when the listener is off or the gateway is gone, `https_not_enabled` when `self_test_https` or `self_test_with_ca` runs on plaintext HTTP, and `loopback_bind` when it is bound to `127.0.0.1`, `::1` or an IPv4-mapped loopback address.
  - `Route` turns a wildcard bind (`0.0.0.0`, `::`) into the address the OS would send from, and checks an explicit bind's own address. It fails with `no_route` on a route lookup error, `not_routable` for a loopback, unspecified, multicast or broadcast address, and `link_local_only` for `169.254.0.0/16` or `fe80::/10`. The LAN address is that address with the listener's actual bound port (HTTPS preserves an IPv4-mapped IPv6 address for certificate verification and URL formatting while normalizing with `.to_canonical()` for routability checks and DNS comparison).
  - `Dns` on plaintext HTTP preserves GRE-379 behavior (passing any trimmed, non-empty name to `resolve_host`); on HTTPS it validates hostname syntax (`pp_net::lan_tls::LanAddress::parse`) and preserves any trailing dot in `lookup`, `Host`, and the reported `https://` URL before calling `resolve_host`. It fails with `dns_failed` on an invalid HTTPS hostname (such as `localhost`), a resolver error, or a timeout, `dns_empty` with no addresses, `dns_loopback_only` when every resolved address is loopback or unspecified (such as `localhost` on plaintext HTTP), and `dns_mismatch` when the LAN address is not among them. On HTTPS with a validated hostname, every unique resolved IP is promoted into `targets` at the bound port.
  - `Reachability` rejects any target list containing a loopback or unspecified IP (`loopback_target`) before probing. Plaintext HTTP sends `GET /health` to `<LAN address>:<actual port>` with literal `Host`; HTTPS calls `get_health_https` across all `targets` within one checked deadline (`with_optional_timeout` / `checked_add`, falling back cleanly on oversized `Duration` values without panicking), verifying SNI (stripped of any trailing dot), canonical `Host` (preserving any tested trailing dot), explicit CA PEM or OS platform roots, and the listener's active leaf SHA-256 fingerprint immediately after the TLS handshake and before writing `GET /health`. `200` passes (adopting any verified HTTPS hostname into `guidance.url`); otherwise it fails with `listener_changed`, `timeout`, `refused`, `reset`, `invalid_response`, `io` or `http_status` and keeps `https://<LAN address>:<actual port>` in `guidance.url`.
- **Loopback is never evidence.** The self-test never probes a loopback or unspecified target (`loopback_target`) and never falls back to `127.0.0.1` or `localhost`. A listener whose `127.0.0.1:<port>/health` answers `200` still fails at `Bind`, `Route`, `Dns` or `Reachability` as above.
- **`SystemLanProbe`.** `route` connects an unbound UDP socket toward a documentation address (`192.0.2.1` or `2001:db8::1`) and reads the local address the OS picked; a UDP connect sends no packet. A host with no default route fails at `Route`. `resolve_host` uses the system resolver. `get_health` and `get_health_https` (`connect_tls_explicit_root` / `connect_tls_platform_root`) flush `GET /health` and read only the status line. Each stage budget is 3 seconds (`LAN_SELF_TEST_TIMEOUT`).
- **Report.** `outcome` is `{"status": "reachable", "url"}` (`http://<lan>` or `https://<authority>`) or `{"status": "failed", "stage", "failure"}`. `steps` lists all four stages with `passed`, `failed` or `skipped`. `listener` is the `LanListenerStatus`, and `lan_address` is the LAN address once `Route` passed.
- **macOS firewall guidance.** Once `Route` passes, `guidance` names the listener's actual address and port: `lan_address`, `actual_port`, `requested_port`, `fallback_used` and `url` (`http://<LAN address>:<actual port>` on HTTP listeners, `https://<authority>` on HTTPS listeners), never the preferred port after a fallback and never loopback. Its `steps` tell the user to:
  1. Open System Settings -> Network -> Firewall, choose Options…, and set Print Partner to Allow incoming connections.
  2. Turn on Print Partner in System Settings -> Privacy & Security -> Local Network.
  3. Join the other device to the same network, avoid guest networks, AP or client isolation and VPNs, and allow TCP `<actual port>` through any other firewall.
  4. Open the URL on the other device and sign in or pair. After a fallback, this step says which port was in use and which one the listener chose.
  5. Run the self-test again after each change.

  The report holds no token, cookie, password or key.

Checks:

- `cargo nextest run --locked --manifest-path rust/Cargo.toml --no-tests=fail -E 'test(ticket_t_43)'` runs [`pp-gateway/tests/ticket_t_43.rs`](../rust/crates/pp-gateway/tests/ticket_t_43.rs) (each stage's failures while localhost `/health` answers `200`, a healthy probe, and the guidance after a port fallback; gate-free) and `pp-core`'s `network::ticket_t_43_tests` (the desktop gateway over real storage: fallback address and port in the report and guidance, and no `Reachable` from localhost `/health`). These tests bind `0.0.0.0` with an OS port and stand in for the LAN path with a scripted `route` of `192.0.2.x`. HTTPS self-test coverage and `lan_self_test` unit tests run under `ticket_t_42` / `lan_self_test`.

## Inbound guard contract (GRE-454)

All Rust-only HTTP, WebSocket, and MCP endpoints are admitted by [`pp-gateway`](../rust/crates/pp-gateway/src/lib.rs) (with [`rust_only`](../rust/crates/pp-gateway/src/rust_only.rs) and [`pp_net::inbound`](../rust/crates/pp-net/src/inbound.rs)) in front of [`pp-api`](../rust/crates/pp-api/src/loopback.rs) guards:

- **Exact `Host` and URI authority.** Desktop loopback (`Gateway::start_rust_only`) requires a single `Host` equal to the bound loopback `127.0.0.1:<port>` or `[::1]:<port>` and an origin-form request target (`pp_net::target::CanonicalTarget`). Explicit and LAN HTTP listeners require a single literal IPv4 or IPv6 `Host` (no DNS names such as `localhost` or `attacker.example`, no `0.0.0.0` or `[::]` unspecified/multicast addresses, no `@` userinfo, valid port, and matching URI authority if present). On the optional LAN HTTPS listener (`LanHttps`, [`pp_net::inbound::https_origin`](../rust/crates/pp-net/src/inbound.rs)), `pp-gateway` admits a literal IP or a non-localhost DNS SAN configured on the active certificate (`allowed_dns_names`); desktop product-route HTTPS admission in `pp-core` / `pp-api` is deferred to the desktop wiring follow-up slice. Invalid `Host` or authority mismatches fail (`400` or `403`) before reaching product handlers.
- **`Forwarded` and `X-Forwarded-*` rejection.** `Forwarded`, `X-Forwarded-Host`, `X-Forwarded-Proto`, and `X-Forwarded-For` never spoof admitted `Host`, `Origin`, or CSP WebSocket origins on loopback, and `pp-net::inbound` plus `pp-api` route guards ([`loopback::admit`](../rust/crates/pp-api/src/loopback.rs), [`auth::http`](../rust/crates/pp-api/src/auth/http.rs)) actively refuse them with `403`.
- **Exact `Origin` on unsafe methods and WebSocket upgrades.** On HTTP listeners (loopback and plaintext explicit/LAN), any presented `Origin` must be single-valued and equal `http://{Host}` (exact scheme and port); on optional LAN HTTPS (`LanHttps`), `pp-gateway` requires matching the canonical `https://` authority (`pp_net::inbound::https_origin`, canonical IP/case-folded DNS host and default `:443`), while desktop product-route HTTPS admission in `pp-core` / `pp-api` follows with desktop wiring. Unsafe HTTP methods (`POST`, `PUT`, `PATCH`, `DELETE`, except API-key-authenticated MCP endpoints) and all `Upgrade` requests (including WebSocket handshakes on `/ws/printers` and `/ws/jobs/1`) require `Origin` and fail `403` when missing, foreign, wrong-scheme, wrong-port, or duplicated, even with a valid desktop session cookie.
- **`Sec-Fetch-Site: cross-site` refusal.** Explicit network listener admission (`pp-net::inbound`) and `pp-api` HTTP/WS/MCP guards refuse `Sec-Fetch-Site: cross-site` with `403` (preserving only GET/HEAD OAuth callbacks in `auth::http`).
- **No arbitrary CORS reflection.** Neither `pp-gateway` nor `pp-api` emits `Access-Control-Allow-Origin`, `Access-Control-Allow-Credentials`, or `Access-Control-Allow-Methods` on foreign `Origin` requests, `OPTIONS` preflights, or accepted same-origin responses.
- **Bootstrap, session isolation, and retired direct-3MF.** `/__desktop/bootstrap` redeems one-time tokens only on `GET` requests with valid `Host` and `Origin` (and non-`cross-site` on explicit listeners), leaving the token unconsumed on refusal and issuing `HttpOnly; SameSite=Strict` cookies on success. Unauthenticated `/__runtime`, `/auth/logout`, and `/api/v1/*` fail `401`. Authenticated `POST /jobs/export-direct-3mf` and `POST /api/v1/jobs/export-direct-3mf` return `410` (`direct_3mf_job_retired`) at the gateway.
- **MCP API-key guard.** `/mcp` and `/api/v1/mcp` bypass the desktop session cookie at the gateway so [`pp-api::mcp`](../rust/crates/pp-api/src/mcp.rs) enforces API-key authentication (`Authorization: Bearer ppk_...` or `X-Print-Partner-API-Key: ppk_...`) on both loopback and explicit listeners; look-alike paths (`/mcp/`, `/api/v1/mcp/`, `/MCP`) remain gated by the desktop cookie (`401`). Keyless `POST` (same-origin) and `GET` requests fail `401`, and desktop/account session cookies alone never authorize MCP (`401`). A valid API key with foreign/mismatched `Origin`, `Forwarded`/`X-Forwarded-*`, `Sec-Fetch-Site: cross-site`, or invalid `Host` fails `403`, while a valid API key with same-origin or omitted `Origin` (non-browser client) succeeds.

### Cleared GRE-454 decisions (2026-12-05)

- Keep the explicit literal-IP listener admission rule in [`rust/crates/pp-net/src/inbound.rs`](../rust/crates/pp-net/src/inbound.rs) (literal IPv4/IPv6 + port, no DNS names, no `Forwarded`/`X-Forwarded-*`, exact `Origin == http://{Host}`, `Sec-Fetch-Site: cross-site` refused); do not add a configured-origin allowlist.
- Keep `web/apps/server` (direct Node deployment) frozen and out of scope per [AGENTS.md](../AGENTS.md).
- Native macOS process isolation proof (`GRE-347`) was canceled; GRE-454 covers HTTP, WebSocket, CSP, iframe/capability isolation, and MCP guard fixtures.

Checks:

- `cargo nextest run --locked --manifest-path rust/Cargo.toml --no-tests=fail -E 'test(ticket_t_15_guards)' --status-level=pass` covers [`pp-gateway/src/tests/ticket_t_15_guards.rs`](../rust/crates/pp-gateway/src/tests/ticket_t_15_guards.rs), [`pp-api/tests/ticket_t_15_guards.rs`](../rust/crates/pp-api/tests/ticket_t_15_guards.rs), [`pp-api/src/mcp/tests/ticket_t_15_guards.rs`](../rust/crates/pp-api/src/mcp/tests/ticket_t_15_guards.rs), and `pp-core`'s [`network/tests/product_admission.rs`](../rust/crates/pp-core/src/network/tests/product_admission.rs) under default features (`desktop_rebuild`). The `pp-core` test drives the composed product router with no gateway in front: a non-loopback peer without the `NetworkAdmission` marker gets `403`, and with it the product still refuses a missing session (`401`) and a Host or Origin other than the admitted authority (`403`) (GRE-1414).
- `cargo nextest run --locked --manifest-path rust/Cargo.toml -p pp-gateway -p pp-api --no-default-features --no-tests=fail -E 'test(ticket_t_15_guards)' --status-level=pass` covers the gate-free `pp-gateway` and `pp-api` auth guard suites without `desktop_rebuild`.

## Content security policy

The gateway sets `Content-Security-Policy` on every document and asset it serves. The policy depends on which UI build the gateway serves. `pp-core` names it with `pp_gateway::ServedUi` when it starts the Rust-only gateway:

- The old `apps/web` build, in every runtime (Node-backed, or Rust-only with `ServedUi::Legacy`): `frame-src 'none'; object-src 'none'; base-uri 'self'; frame-ancestors 'none'`, unchanged.
- The replacement `apps/ui` build on a Rust-only runtime (`desktop_rebuild` with `PP_DESKTOP_REBUILD=1` or `true`, and `ServedUi::Replacement`): the policy in [`replacement-csp.txt`](../rust/crates/pp-gateway/src/replacement-csp.txt), for the replacement UI (GRE-1117):

  ```text
  default-src 'none'; script-src 'self'; style-src 'self' 'nonce-<nonce>'; font-src 'self'; img-src 'self'; connect-src 'self' ws://<host>/ws/printers; worker-src 'self'; manifest-src 'self'; frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'
  ```

  Scripts, styles, fonts, images, workers and connections stay on the gateway's own origin. `connect-src` also names the printer event stream by its full `ws://` URL, because older WebKit builds do not match `ws:` to `'self'`. The gateway builds that URL for each response from the authority admission accepted for the request: `127.0.0.1:<port>` on the desktop's loopback listener, or the literal-IP Host the browser used on an explicit `PP_LISTEN_ADDR` listener. On the optional LAN HTTPS listener, the gateway emits `wss://<authority>/ws/printers` for the admitted IP or DNS SAN authority (see [Optional LAN HTTPS](#optional-lan-https-gre-378)). A browser at a LAN address or a different published port therefore gets its own WebSocket origin. There is no `'unsafe-inline'` and no `'unsafe-eval'`, and `base-uri` is `'none'`.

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

## Optional LAN HTTPS (GRE-378)

`pp-gateway` can serve the LAN listener over HTTPS using `LanListenerControl::enable_https` (`enable_https_using` in tests) while leaving the loopback listener over HTTP. Both default (`desktop_rebuild`) and `--no-default-features` builds include the TLS listener and self-test changes without changing the auth or pairing model:

- **Bounded PEM validation and canonical material (`pp-net::lan_tls`).** `decode_strict_pem_blocks` rejects PEM inputs larger than `MAX_PEM_BYTES` (64 KiB), `issue_leaf` and `generate_ca` reject generated PEMs exceeding `MAX_PEM_BYTES`, and `ValidatedLanTls` exposes canonical re-encoded certificate chain, private key (`PrivateKeyPem`), and optional CA certificates alongside `platform_root_client_config` and `connect_tls_platform_root`.
- **Gateway LAN HTTPS listener, atomic runtime snapshot, and WebSocket teardown.** `LanManager` holds one atomic `LanSnapshot` of status and `LanTlsHandle` so `GET /__runtime` reports consistent `lan.https` and `lan.tls` metadata without keys. Accepted TCP streams run `rustls` handshakes behind a listener-scoped concurrency cap (`DEFAULT_MAX_PENDING_TLS_HANDSHAKES`, 32), `TLS_HANDSHAKE_TIMEOUT` (5 s), and listener cancellation, `ServedUi::Replacement` emits `wss://<authority>/ws/printers` in `connect-src`, and `TrackedStream` carries listener-scoped cancellation and `TaskTrackerToken` tracking so `disable()` closes upgraded LAN HTTP/HTTPS WebSockets and frees per-IP permits while keeping loopback streams open.
- **Strict HTTPS self-test ([GRE-2185](https://linear.app/greetz/issue/GRE-2185)).** `LanListenerControl::self_test_https` and `self_test_with_ca` require an active HTTPS listener (`LanSelfTestFailure::HttpsNotEnabled` on plaintext HTTP), reject `LanSelfTestProbe` implementations without HTTPS support (`io::ErrorKind::Unsupported`), validate HTTPS hostnames via `pp_net::lan_tls::LanAddress::parse` preserving trailing dots in `Host` and reported `https://` URLs (without restricting plaintext HTTP resolver inputs), adopt any verified HTTPS hostname in `guidance.url` only after `Reachability` passes, pre-scan all resolved targets for loopback/unspecified IPs before probing, verify DNS-only and IP certificates (SNI, `Host`, explicit CA or OS platform roots, and active leaf SHA-256 fingerprint before writing HTTP), avoid panics on oversized probe `Duration`s, and preserve a single failed stage when invalidating succeeded or failed probes if the listener stops or changes mid-probe.
- **Follow-up slices.** Desktop product-route HTTPS admission (`pp-core` / `pp-api`), `SecretStore`-backed `LanTlsManager`, `Secure` auth/pairing cookies over `https://` admissions, and desktop runtime wiring follow under `GRE-378`. Physical second-device LAN HTTPS manual trust and browser handshake verification (`lan-https-second-device`) is tracked in [GRE-2182](https://linear.app/greetz/issue/GRE-2182).

Checks:

- `cargo nextest run --locked --manifest-path rust/Cargo.toml -p pp-net -p pp-gateway -E 'test(ticket_t_42)'` and `lan_self_test` unit tests cover PEM bounds/canonicalization (including valid large IPv6 SAN lists alongside >64 KiB `issue_leaf` SAN rejection), HTTPS enable/reconfigure guards, `/__runtime` metadata redaction, native platform-root trust plus untrusted-CA and hostname-mismatch rejections, gateway `wss://` CSP and admission against a stand-in product router, pending TLS handshake cap (timeout and cancellation capacity release), upgraded LAN WebSocket closure preserving loopback sockets, `ticket_t_42_https_self_test_explicit_and_platform_roots` and `platform_root_self_test_child` (explicit CA and OS platform roots, `HttpsNotEnabled`, `Unsupported` fallback, wire `Host` preservation on trailing-dot hosts, literal-IP `guidance.url` fallback on `Reachability` failure, multi-target/mixed-loopback pre-scan, zero-HTTP-hit leaf mismatch rejection, mid-probe succeeded/failed listener change invalidation), and `read_health_status` / `parse_hostname` / `http_self_test` / `invalidate_changed` / `oversized_probe_timeout` unit tests.
