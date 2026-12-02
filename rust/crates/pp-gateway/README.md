# pp-gateway

The HTTP front door for one running app. It admits browser sessions, serves the React assets, and sends each route to its selected Rust or Node owner. Desktop startup uses loopback; an explicit headless listener can accept network peers.

Current ownership and allowed dependencies: [Architecture](../../../docs/architecture.md#crates-and-allowed-edges) and [ADR 0009](../../../docs/adr/0009-keep-crates-and-deepen-modules.md). [ADR 0007](../../../docs/adr/0007-rust-crate-layout.md) is historical dependency evidence only.

## Purpose

- Listener admission: loopback by default with an exact configured `Host`; explicit headless mode validates a literal-IP `Host` and matching browser `Origin`. Both modes check `Origin` on effects and use single-use 60-second bootstrap links that become a `pp_desktop_<port>` session cookie.
- Serves `apps/web/dist` with gzip negotiation (`src/assets.rs`) and forwards admitted routes through `pp_compat::Endpoint`.
- Answers a few routes itself: `/__desktop/bootstrap`, `/__desktop/rate-limit`, `/__runtime`, `POST /auth/logout`, and `/legal/summary` once that route is Rust-owned. It refuses `/mcp`.
- Defines `RustStatus`, which `/__runtime` reports for a runtime started with `Gateway::start_rust_only`. `pp-core` owns the sender.
- Closes a connection when a write stays pending because the peer accepts no bytes for 30 seconds (`stall::WRITE_STALL`). A peer that stops reading while socket buffers still have room is not detected. At shutdown, `text/event-stream` product responses stop counting toward the drain as soon as draining begins.
- Serves each connection through `pp_net::http1::serve`: after the last response it shuts down the write side and drains unread request bytes for up to two seconds before it closes, so a client still sending an over-limit body gets the 413 instead of a reset (GRE-1264). An upgraded connection skips the linger and stays with its upgrade handler. A stopping gateway closes lingering connections at once.
- Runs Moonraker status watchers from `pp_drivers::moonraker` and the request drain used at shutdown. With Node, watchers take hosts from Node's `/__desktop/moonraker-hosts` and the gateway answers cached statuses itself. In a Rust-only runtime they take hosts from the caller's `MoonrakerHosts` source, and an authenticated product route answers through `MoonrakerStatus`.
- Runs on-demand Moonraker and PrusaLink reads for the Rust-only runtime's printer-host routes (`printer_host::HostReads`: connection test, print-file browse, camera list) through `pp_drivers::moonraker_driver` and `pp_drivers::prusalink`. Read-only; no upload or print start.
- Temporary ownership code (`ownership`): which runtime owns each operation participant, and the cutover record that moves one from Node to Rust.

## Not responsible for

- Authentication, API keys, and MCP handlers: `pp-api`. This crate does not depend on `pp-api`.
- SQL of any kind: `pp-storage`. Printer protocols: `pp-drivers`, which is not send authority.
- Spawning or restarting Node: `pp-compat`. Startup order, the storage lease, and shutdown receipts: `pp-core`.

## Interface

| Item | What it does |
| --- | --- |
| `Gateway::start(listener, assets, compat, owners)` | Validates `operations.json` against `OperationOwners` and starts serving. |
| `Gateway::start_rust_only(listener, ui, product, status, hosts, sign_out)` | No Node child. `ServedUi::Legacy(root)` serves the old build from disk with its existing CSP and gzip negotiation. `ServedUi::Replacement(snapshot)` serves only the bytes release verification retained, without disk reads or gzip sibling lookup: an asset body shares the retained allocation, and each document is a copy templated with a fresh style nonce under `src/replacement-csp.txt` ([Content security policy](../../../docs/network-sharing.md#content-security-policy)). Release verification (`pp_core::rust_release::snapshot_rust_only_release`) already refuses a snapshot without `index.html` or with one over 1 MiB, before `pp-core` binds; gateway startup repeats that check for a snapshot built any other way. `product` builds Rust routes from a `MoonrakerStatus` lookup; `hosts` supplies the printer status source. `sign_out` is a `SignOut`, below. |
| `Gateway::start_rust_only_with_network(listener, mode, ui, product, status, hosts)` | `mode` is a `RustOnlyMode`: explicit headless admission when `mode.network` is true, and `mode.sign_out` as below. `ui` is served as `start_rust_only` serves it. Preserves the real `ConnectInfo` peer and validates the browser-visible IP authority, including a published Docker port. Bootstrap admission remains required; `pp-core` keeps the product's account-login guards. `/mcp` and `/api/v1/mcp` go to the product's API-key guard, and only on those two paths may an unsafe request omit Origin. See [Docker admission](../../../docs/docker.md#run). |
| `AssetSnapshot`, `REPLACEMENT_DOCUMENT`, `MAX_REPLACEMENT_DOCUMENT_BYTES` | Immutable verified replacement UI byte map (`Arc<BTreeMap<String, Arc<[u8]>>>`), `"index.html"`, and its 1 MiB size ceiling enforced by both `pp_core::rust_release` and gateway startup. |
| `SignOut` | What `POST /auth/logout` does after the Rust routes revoke the account session. `EndsRuntime` (the desktop app) clears every desktop session and requests shutdown. `KeepsServing` (the headless `pp-server`) does neither, so the browser keeps its admission and can sign in again. Node-backed starts behave as `EndsRuntime`. `pp-core` passes `KeepsServing` for `pp-server` and `EndsRuntime` for the desktop launcher. |
| `Gateway` methods | `origin`, `take_launch_target`, `bootstrap_minter`, `monitoring_control`, `printer_observations`, `shutdown_requested`, `begin_drain`, `wait_idle`, `finish_drain`, `stop`. |
| `LaunchTarget`, `BootstrapMinter`, `MonitoringControl`, `ShutdownRequested` | First sign-in URL, new browser links, watcher suspend/resume, logout-triggered shutdown. |
| `printer_host::HostReads` | `new()` (8 s deadline, 2 MiB replies), `test`, `browse`, `cameras` for one `HostTarget` (`Moonraker { base_url, api_key }` or `PrusaLink { base_url, username, password, storage }`); JSON values in Node's shapes. Read-only. |
| `MUTATION_DRAIN` | 5-second bound for in-flight mutations at shutdown. |
| `ownership` | Source Sync admission: `admit_bundled_source_sync`, `boot_bundled_source_sync`, `Owner`, `AdmissionError`. |
| `ownership::manifest` | `admit_bundled_manifest` builds the `OwnershipIndex` (`lookup`, `resources_for`, `admit_rollback`). |
| `ownership::cutover` | `recover`, `plan`, `CutoverPlan::commit`, `append_evidence`, `OperationOwners::owner_of`. |
| `ownership::resources`, `ownership::live_formats` | Table and file resource sets per operation, and the data formats each side can read. |

### Bundled manifests

Both JSON files are compiled in with `include_str!`. Do not edit them by hand.

- `operations.json`: the HTTP route registry. Each route has `owner` (`compat`), `effect`, and `operation`; `denied` lists refused routes. `rust/scripts/gateway-operations.py` writes it from `fixtures/http/routes-inventory.json`, which `rust/scripts/inspect-node-routes.mjs` produces from the built Node server. The pp-core test `ticket_t_7_ownership_http_registry_matches_fastify_union` runs the script with `--check`.
- `ownership-manifest.json` (schema `pp-ownership-manifest-v2`): `operations`, `node_participants`, `resources`, and `live_formats`. `admit_bundled_manifest` admits it, `tests/ticket_t_7_*.rs` check it, and `web/apps/server/src/assistant/operation-resources.test.ts` checks its resource sets against Node. The repo has no generator script for it.
- `scripts/operation-inventory.py` reads both to write `docs/parity/operation-inventory.md`.

```sh
python3 rust/scripts/gateway-operations.py fixtures/http/routes-inventory.json          # rewrite
python3 rust/scripts/gateway-operations.py fixtures/http/routes-inventory.json --check  # verify
```

## Effects and flags

- Accepts TCP on the caller's listener: loopback by default, or an explicit headless IP listener through `start_rust_only_with_network`. Spawns Tokio tasks on the caller's runtime.
- Forwards requests over the Node child's Unix socket. Moonraker watchers open connections to configured printers.
- Writes in the data directory: `source-sync-admission.json`, `operation-cutover.json`, and `operation-cutover-evidence.jsonl`.
- Embeds `web/apps/server/src/data/source-sync-ownership.json`, `node-fenced-participants.json`, and root `LICENSE-SUMMARY.md` at compile time.
- Reads no environment variables. Cargo features: none.

## Tests

- Unit tests in `src/lib.rs`, `src/ticket_t_2.rs`, `src/ticket_t_3.rs`, `src/ticket_t_11.rs`, and `src/ticket_t_4_watcher_proof.rs` (Rust-only watchers against recorded Moonraker bodies). They borrow scratch and cleanup helpers from `pp-storage/tests/common/`.
- `tests/ticket_t_19.rs` (bootstrap links, logout) and `tests/ticket_t_68.rs` (`Host` and `Origin` rejections).
- `tests/ticket_t_7_ownership*.rs`, `ticket_t_7_operation_resources.rs`, and `ticket_t_7_live_formats.rs` cover the manifests; `src/ownership/cutover.rs` retains unit tests until `ownership::cutover` retires.

```sh
cargo nextest run --manifest-path rust/Cargo.toml -p pp-gateway
```

Replacement document navigation uses SPA fallback for extensionless paths such
as `/today`, `/farm/log` and `/builds/12/history`. `/api`, `/ws`, `/health`,
`/assets` and `/icons` remain service or asset namespaces; missing files return
404. Legacy client-path selection is unchanged.
