# pp-api

Axum routers and the MCP server that put authenticated HTTP in front of `pp-storage` clients. `pp-core` composes these routers; this crate binds no product listener.

Current ownership and allowed dependencies: [Architecture](../../../docs/architecture.md#crates-and-allowed-edges) and [ADR 0009](../../../docs/adr/0009-keep-crates-and-deepen-modules.md). [ADR 0007](../../../docs/adr/0007-rust-crate-layout.md) is historical dependency evidence only.

## Purpose

- Owns request admission for its routes: loopback Host/Origin checks (or a `NetworkAdmission` extension from the explicit headless listener), credential extraction (session cookie or API key), body limits, rate limits, and bounded concurrency.
- Owns the auth HTTP surface: login, registration, sessions, API keys, password reset mail, and GitHub/Discord OAuth.
- Under `desktop_rebuild`, adapts Builds, drafts, Sources (catalog), Accepted Plan Checkoff, admin/legal reads, jobs, and MCP onto storage clients, matching the Node responses. It also serves Build history, a Rust-only route with no Node counterpart ([Build history](../../../docs/build-history.md)).
- Owns the route list and DTO schemas that `web/packages/rust-client` is generated from.
- Depends on `pp-storage`; `pp-services` only with `desktop_rebuild`.

## Not responsible for

- SQL, transactions, and credential/session state: `pp-storage` (for example `pp_storage::auth`).
- Listeners, bootstrap/session admission at the socket, and static assets: `pp-gateway`.
- Composing routers, starting workers, and startup/shutdown: `pp-core`.
- MCP tool policy and the product catalog: `pp-services::mcp_domain`.
- Printer protocols and outbound target policy: `pp-drivers`, `pp-net`.

## Interface

| Module | Entry points |
| --- | --- |
| `auth` | `auth_router(AuthHttpConfig, impl Into<AuthBackend>, ProviderClient, ResetMailer)`. `AuthBackend` is `Pool(AuthClient)` or, with `desktop_rebuild`, `Rebuild(RebuildAuthClient)`. `ProviderClient::disabled` or `ProviderClient::with_client(...)`; `ResetMailer::disabled` or `ResetMailer::with_connector(SmtpConfig, Arc<dyn SmtpConnector>)`; `OAuthCredentials`, `CookieTransport`, `Delivery`. |
| `builds` | `build_router(BuildHttpConfig, BuildGraphClient)`: Plan list/detail/create/delete, layers, kit manifest. |
| `drafts` | `draft_router(DraftHttpConfig, WorkingDraftClient, RebuildAuthClient)` and `admit_draft_routes`. |
| `catalog` | `admit_catalog_routes(CatalogHttpConfig, Arc<Mutex<WriterOwner>>)` and `admit_catalog_routes_with_covers(..., CoverFetcher)`: Sources, bulk category updates, covers (`GET /sources/{id}/cover`), import rules, STL naming, and `GET /sources/maintenance` (501 `source_maintenance_unsupported`). Source create reads a typed `CreateSourceRequest`. `catalog::contract` holds `CLIENT_ROUTES` for `createSource`, `readJob` (`JobSnapshot`), `uploadSourceZip` (`SourceUploadAccepted`, no request DTO; the route answers 202), `listGithubBranches` (`GithubBranchList`) and `startSourceSync` (`StartSourceSyncRequest`, `SourceSyncAccepted`); with `codegen`, `client_document` adds their schemas and fixtures to the base contract. |
| `printer_status` | `printer_status_router(AdminHttpConfig, ReadClient, Arc<dyn PrinterStatusPort>)`: `GET`/`HEAD /api/v1/integrations/{id}/status` from the watchers' cached statuses after authentication; 404 for a non-Moonraker id, 503 while monitoring is unavailable. The caller supplies the port. |
| `accepted` | `accepted_router(AcceptedHttpConfig, ReadClient)`: Checkoff and Part assembled units. `AcceptedHttpConfig::with_stock(Arc<dyn InventoryReader>)` adds `/plans/{id}/filament-shortfalls`; the caller supplies the Spoolman reader. |
| `printer_host` | `printer_host_router(AdminHttpConfig, ReadClient, Arc<dyn PrinterHostPort>, Arc<SnapshotStore>)`: `GET /printers/{id}/capabilities`, `/files`, `/cameras`, the streamed `/files/content` (capturing a Build's snapshot into the store) and `/cameras/view` at the root and under `/api/v1`, and `POST /api/v1/integrations/{id}/test` with Node's errors and per-route budgets ([Printer-host reads](../../../docs/printer-host-reads.md)). The caller supplies the port. |
| `events` | `events_router(AcceptedHttpConfig, DomainEventsClient, StreamLimits)`: the domain event stream at `/api/v1/events` as Server-Sent Events ([Domain events](../../../docs/domain-events.md#http-stream)). |
| `farm` | `farm_router(AcceptedHttpConfig, FarmClient, Arc<dyn FarmObservations>)`: read-only `/api/v2/printers`, `/api/v2/printer-checkoff`, `/api/v2/printer-checkoff/unattributed`, `/api/v2/printer-checkoff/unattributed/suggestions` and `/api/v2/printer-send-queue` ([Farm reads](../../../docs/farm-reads.md)). The caller supplies the observations. |
| `file_assignments` | `file_assignments_router(AcceptedHttpConfig, ProgressClient, Arc<SnapshotStore>, Arc<dyn PrinterHostPort>)`: `POST /printer-checkoff/file-assignments`, `/preview` and `/upload` at `/` and `/api/v1`, redeeming files/content snapshots and held uploads, and reading a print file off its printer ([Print-file assignment routes](../../../docs/records/d19-publication-client.md#print-file-assignment-routes-gre-1220-gre-1255-gre-1256)). |
| `source_files` | `source_files_router(AcceptedHttpConfig, SourceFilesClient)`: `GET /sources/{id}/files` at `/` and `/api/v1`, the files of a Source's current revision (`path`, `kind`, `size_bytes`, sorted by path). `GET /sources/{id}/thumbnail?path=` at the same prefixes: a 256 x 256 `image/png` of one STL, with an `ETag` and 304 on `If-None-Match`, at most `THUMBNAIL_CONCURRENCY` at once. |
| `history` | `history_router(AcceptedHttpConfig, HistoryClient)`: paged Build history at `/plans/{id}/history` and `/api/v2/plans/{id}/history`. |
| `planning` | `planning_router(AcceptedHttpConfig, PlanningClient)`: `/plans/{id}/build-planning` and `/plans/{id}/decisions` at `/`, `/api/v1` and `/api/v2`, with Node's data ([Build planning and decisions](../../../docs/build-planning.md)). |
| `workflow` | `workflow_router(AcceptedHttpConfig, WorkflowClient)`: `/plans/{id}/workflow` at `/`, `/api/v1`, `/api/v2`, and the task feed at `/api/v1/tasks` and `/api/v2/tasks` ([Build workflow](../../../docs/build-workflow.md)). |
| `admin` | `admin_router(AdminHttpConfig, ReadClient, AdminFiles)`: legal pages and custom filaments. |
| `first_run` | `first_run_router(AdminHttpConfig, ReadClient, Arc<dyn FirstRunPort>)`: authenticated `GET /api/v2/first-run` returning `FirstRunStatus` (`data_state`, path-free `import_summary`, `sharing_off`, `explicit_listener`) and `CLIENT_ROUTE` (`readFirstRun`) ([Node import](../../../docs/node-import.md#first-run-status)). With `codegen`: `client_document` adds `FirstRunStatus` and its fixtures to the base contract. |
| `backup` | `backup_router(AdminHttpConfig, Arc<Mutex<WriterOwner>>, ReadClient)`: whole-installation backup create and download under `/api/v2/installation/backup`, and the `restore` routes behind the same gate. |
| `restore` | Restore stage (the archive is the request body) and confirmed restore under `/api/v2/installation/restore`, mounted by `backup_router` ([Stage and restore routes](../../../docs/storage.md#stage-and-restore-routes)). |
| `jobs` | `jobs_router(JobsHttpConfig, AtomicJobClient)`: job list/read, `/ws/jobs/{id}`, and `POST /jobs/sync`, which answers 202 with `SourceSyncAccepted`. |
| `mcp` | `mcp_router(McpHttpConfig, RebuildAuthClient, McpClients)`, where `McpClients` holds the `BuildGraphClient`, `WorkflowClient`, `WorkingDraftClient`, `PlanningClient`, `ProgressClient` and accepted `ReadClient`: Streamable HTTP MCP at `/mcp` and `/api/v1/mcp`. Every request needs an API key; a session cookie alone is refused. `McpHttpConfig::explicit_listener(true)` serves the headless explicit listener: the guard checks Host and Origin against its `NetworkAdmission` instead of rmcp's loopback allowlists. `get_build_workflow` reads the `WorkflowClient` with that key. `list_plans` reads the `BuildGraphClient`, and `get_plan_decisions` and `list_plan_snapshots` read the `PlanningClient`, `get_remaining` reads the accepted `ReadClient`, and `get_printer_checkoff` reads links and unattributed prints through the `ProgressClient`, each with that key. `propose_verify_printer_checkoff` reads the link, and its `confirm_apply` runs a one-bed Checkoff burst through the `ProgressClient` under the key `mcp:<action_id>` ([MCP](../../../docs/mcp.md)). |
| `client_contract` | Base metadata: `CLIENT_ROUTES`, `ClientRoute`, `ClientAuth`. With `codegen`: `document` and `document_bytes` return the base contract, excluding the probe and send queue extensions. |
| `send_queue` | `send_queue_router(AcceptedHttpConfig, SendQueueClient, ReadClient, SendTargets)`: Add to queue, Send now, Send ready, Reconcile and Remove under `/api/v2/printer-send-queue` ([Send queue storage](../../../docs/send-queue.md#routes-gre-365)), and the Checkoff units preview, which reads the Build's Accepted Plan through the `ReadClient` ([Checkoff units a send links](../../../docs/send-queue.md#checkoff-units-a-send-links-gre-1896)). Typed answers `QueuedSendReceipt`, `SendNowReceipt` and `SendUnitsPreview`, request `ReconcileSendRequest`, and `CLIENT_ROUTES` for five of the routes. With `codegen`: `client_document` adds their metadata, schemas and fixtures to the base contract. |
| `printer_host::probe` | `printer_probe_router`, `PrinterProbePort`, request/result DTOs and `CLIENT_ROUTE` for authenticated `POST /api/v2/printers/probe`. With `codegen`: `client_document` adds probe metadata, schemas and fixtures to the base contract. |
| `problem` | With `desktop_rebuild` only (feature off, just an identity `without_envelope`): `Problem`, `FieldError`, `ProblemType` (stable types, `title`, `classify`) and their bounds, plus the one builder for error responses: `response`, `coded`, `typed`, `overloaded`, `build`, the `layer` backstop each router mounts, `parse_body` for field errors, and `without_envelope` for Node comparisons. See [Problem responses](../../../docs/problem-responses.md). |
| `fixtures` | Node/Rust parity runner: `Sandbox`, `Served`, `Exchange`, `Ledger`, `Labels` (`StateGraph` lives in `pp-testkit`). |

Every module except `auth` needs `desktop_rebuild`. `AcceptedHttpConfig::new(origin, api_key_tenant)` and `AdminHttpConfig::new(origin, api_key_tenant)` always mount their routers (GRE-2217). Each other `*HttpConfig::from_startup(origin, api_key_tenant, flag)` takes a loopback origin; `CatalogHttpConfig::from_startup` also takes an `AuthPolicy` before `flag`; the router mounts nothing unless `flag` is `1` or `true`. `pp-core` passes `Some("1")` from its gated composition. The private `loopback` module holds the shared Host/Origin and credential checks.

Binaries:

- `export-rust-client PATH` (needs `--features codegen`): composes `client_contract::document()` with `send_queue::client_document()`, `kit_catalog::client_document()`, `path_hints::client_document()`, `builds::stack_preset::client_document()`, `builds::recipe::client_document()`, `first_run::client_document()`, `catalog::contract::client_document()` and `printer_host::probe::client_document()` and writes the complete generator input (DTO schemas, routes, Rust-serialized fixtures) for `web/packages/rust-client`. `npm --prefix web/packages/rust-client run generate` and `run check` call it through `web/scripts/rust-contracts/client.mjs`.
- `auth-http-fixture DISPOSABLE_DIRECTORY [PORT] [single|open|closed] [dev-reset|production] [CONFIG_JSON]`: serves only `auth_router` over a store in that directory on `127.0.0.1` for manual auth checks. Use a disposable directory.

## Effects and flags

- Network: inbound HTTP via routers mounted by the caller. Outbound HTTPS to the GitHub and Discord OAuth endpoints (`reqwest` client supplied by the caller, no redirects or proxy, 15 s timeout), update check (`reqwest` client supplied on `AdminHttpConfig::with_update_client`), and SMTP for reset mail (`tokio-rustls` over caller-supplied `SmtpConnector`) when configured.
- Tokio: handlers are async; reset mail is sent on spawned tasks; `tokio::sync::Semaphore` bounds admission.
- Files: `fixtures::Sandbox` creates and removes a `0700` directory (`pp_testkit::StateGraph` hashes files and opens SQLite read-only in `pp-testkit`). `auth-http-fixture` opens a `WriterOwner` in its directory; `export-rust-client` writes `PATH`.
- Env: `BuildHttpConfig::new`, `CatalogHttpConfig::new`, `JobsHttpConfig::new`, and `DraftHttpConfig::new` read `PP_DESKTOP_REBUILD`. `from_startup` takes the value as an argument instead.

Cargo features:

- `desktop_rebuild` (default on; `--no-default-features` builds the auth-only crate): compiles every module except `auth`, switches `auth` errors to problem responses, adds `pp-services`, `rmcp`, `http-body`, `ryu-js`, `serde_path_to_error`, and forwards to `pp-storage/desktop_rebuild`.
- `codegen`: implies `desktop_rebuild`, adds `schemars`, forwards to `pp-storage/codegen`, and enables `export-rust-client`.

Route DTOs and client routes live once in `export-rust-client`; regenerate `web/packages/rust-client` with its generator instead of hand-editing TypeScript copies. Map every new storage family error through `ToProblem` in `src/problem/` ([New code](../../AGENTS.md#new-code)).

## Tests

- `tests/auth_*_parity.rs`: replay Node exchanges from `fixtures/parity/auth-*` at the repo root. `auth_authorization_start`, `auth_key_regenerate`, `auth_oauth`, `auth_password_change`, and `auth_session` need `desktop_rebuild`.
- `tests/auth_http.rs`: auth router behavior.
- `src/problem/tests.rs` and, with `desktop_rebuild`, `src/problem/tests/canary.rs` (`-E 'test(problem_response)'`): problem envelope, extractor rejections, field-error bounds, and the leak canary.
- `tests/builds_http.rs`, `catalog_http.rs`, `jobs_http.rs`, `manifest_options_http.rs`: mostly `desktop_rebuild`-gated tests against `fixtures/parity/*-http` and related directories.
- `tests/node_fixture_replay.rs`, `accepted_plan_checkoff_http.rs`, `admin_http.rs`: gated parity suites.
- Unit tests: `src/auth/tests/` (provider and SMTP, with `tests/fixtures/loopback-*.der`), `src/drafts/http/tests.rs`, `src/mcp/tests.rs`. Lib tests share scratch helpers from `pp-storage/tests/common`.
- Sandbox permissions: tests opening `WriterOwner` require `umask 0022` and a `0700` `TMPDIR` ([Sandbox test environment](../../AGENTS.md#sandbox-test-environment)).
- Dev-dependencies: `tokio-rustls`, `rusqlite`, `tempfile`.

```sh
cargo nextest run --manifest-path rust/Cargo.toml -p pp-api
cargo nextest run --manifest-path rust/Cargo.toml -p pp-api --no-default-features
```
