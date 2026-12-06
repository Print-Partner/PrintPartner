use super::*;
use reqwest::{Client, Method, RequestBuilder};
use std::net::SocketAddr;

#[path = "tests/analysis.rs"]
mod analysis;
#[path = "tests/analysis_reads.rs"]
mod analysis_reads;
#[path = "tests/create_build.rs"]
mod create_build;
#[path = "tests/draft_parts.rs"]
mod draft_parts;
#[path = "tests/farm_status.rs"]
mod farm_status;
#[path = "tests/filament_catalog.rs"]
mod filament_catalog;
#[path = "tests/guide_notes.rs"]
mod guide_notes;
#[path = "tests/import_inputs.rs"]
mod import_inputs;
#[path = "../../tests/support/mcp_rpc.rs"]
mod mcp_rpc;
#[path = "tests/plan_checkoff.rs"]
mod plan_checkoff;
#[path = "tests/plan_history.rs"]
mod plan_history;
#[path = "tests/plan_history_changes.rs"]
mod plan_history_changes;
#[path = "tests/planning.rs"]
mod planning;
#[path = "tests/planning_reads.rs"]
mod planning_reads;
#[path = "tests/print_stats.rs"]
mod print_stats;
#[path = "tests/progress_reads.rs"]
mod progress_reads;
#[path = "tests/proposal_validation.rs"]
mod proposal_validation;
#[path = "tests/reads.rs"]
mod reads;
#[path = "tests/rebuild_plan.rs"]
mod rebuild_plan;
#[path = "tests/recipe_edits.rs"]
mod recipe_edits;
#[path = "tests/recipe_replay.rs"]
mod recipe_replay;
#[path = "tests/role_filament.rs"]
mod role_filament;
#[path = "tests/session_keys.rs"]
mod session_keys;
#[path = "tests/source_discovery.rs"]
mod source_discovery;
#[path = "tests/source_mutations.rs"]
mod source_mutations;
#[path = "tests/source_roles.rs"]
mod source_roles;
#[path = "tests/source_uploads.rs"]
mod source_uploads;
#[path = "tests/ticket_t_15_guards.rs"]
mod ticket_t_15_guards;
#[path = "tests/web_discovery.rs"]
mod web_reads;
#[path = "tests/workspace_tools.rs"]
mod workspace_tools;
#[path = "tests/writer_failures.rs"]
mod writer_failures;
use mcp_rpc::{policy, rpc};

const FIXTURE_SESSION: &str = "required-unit-fixture-secret";
/// Header value replaced by the server's own origin.
const SELF: &str = "<origin>";

fn initialize() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "ticket-t-16", "version": "0.0.1" },
        },
    })
}

struct McpServer {
    origin: String,
    client: Client,
    /// Before `owner`: the server stops before the writer shuts down.
    task: Serving,
    owner: pp_storage::WriterOwner,
    /// Last field: removed only after `owner` has dropped, even on panic.
    _directory: crate::scratch::Scratch,
}

impl McpServer {
    async fn start(flag: Option<&str>) -> Self {
        Self::routed(flag, "default").await
    }

    async fn routed(flag: Option<&str>, tenant: &str) -> Self {
        Self::open(flag, tenant, "", |config| config).await
    }

    /// The flag on for `default`, with `seed` run on the fixture first.
    async fn seeded(seed: &str) -> Self {
        Self::open(Some("1"), "default", seed, |config| config).await
    }

    async fn seeded_with_uploads(
        seed: &str,
        uploads: Option<Arc<dyn crate::catalog::SourceUploads>>,
    ) -> Self {
        let directory = crate::scratch::Scratch::new("pp-mcp-http-");
        let database = directory.join("print-partner.db");
        std::fs::write(
            &database,
            include_bytes!("../../../pp-storage/tests/fixtures/required-units/unchanged.db"),
        )
        .unwrap();
        rusqlite::Connection::open(&database)
            .unwrap()
            .execute_batch(&seed.replace(
                "<data-dir>",
                &directory.to_string_lossy().replace('\'', "''"),
            ))
            .unwrap();
        Self::serve_with(
            directory,
            Some("1"),
            "default",
            |config| config,
            None,
            uploads,
        )
        .await
    }

    async fn configured(
        flag: Option<&str>,
        tenant: &str,
        configure: impl FnOnce(McpHttpConfig) -> McpHttpConfig,
    ) -> Self {
        Self::open(flag, tenant, "", configure).await
    }

    async fn open(
        flag: Option<&str>,
        tenant: &str,
        seed: &str,
        configure: impl FnOnce(McpHttpConfig) -> McpHttpConfig,
    ) -> Self {
        Self::open_watching(flag, tenant, seed, configure, None).await
    }

    /// The flag on for `default`, `seed` run first, printers observed
    /// through `observations`.
    async fn watching(seed: &str, observations: Arc<dyn crate::farm::FarmObservations>) -> Self {
        Self::open_watching(
            Some("1"),
            "default",
            seed,
            |config| config,
            Some(observations),
        )
        .await
    }

    async fn open_watching(
        flag: Option<&str>,
        tenant: &str,
        seed: &str,
        configure: impl FnOnce(McpHttpConfig) -> McpHttpConfig,
        observations: Option<Arc<dyn crate::farm::FarmObservations>>,
    ) -> Self {
        let directory = crate::scratch::Scratch::new("pp-mcp-http-");
        let database = directory.join("print-partner.db");
        std::fs::write(
            &database,
            include_bytes!("../../../pp-storage/tests/fixtures/required-units/unchanged.db"),
        )
        .unwrap();
        rusqlite::Connection::open(&database)
            .unwrap()
            .execute_batch(&seed.replace(
                "<data-dir>",
                &directory.to_string_lossy().replace('\'', "''"),
            ))
            .unwrap();
        Self::serve(directory, flag, tenant, configure, observations).await
    }

    /// Serves the data in `directory` on a fresh loopback port.
    async fn serve(
        directory: crate::scratch::Scratch,
        flag: Option<&str>,
        tenant: &str,
        configure: impl FnOnce(McpHttpConfig) -> McpHttpConfig,
        observations: Option<Arc<dyn crate::farm::FarmObservations>>,
    ) -> Self {
        Self::serve_with(directory, flag, tenant, configure, observations, None).await
    }

    async fn serve_with(
        directory: crate::scratch::Scratch,
        flag: Option<&str>,
        tenant: &str,
        configure: impl FnOnce(McpHttpConfig) -> McpHttpConfig,
        observations: Option<Arc<dyn crate::farm::FarmObservations>>,
        uploads: Option<Arc<dyn crate::catalog::SourceUploads>>,
    ) -> Self {
        let owner = pp_storage::WriterOwner::open(&directory, pp_storage::Limits::default())
            .unwrap()
            .0;
        let (listener, origin) = mcp_rpc::listen().await;
        let config = configure(McpHttpConfig::from_startup(&origin, tenant, flag).unwrap());
        let explicit = config.explicit_listener;
        let (router, _) = match (observations, uploads) {
            (Some(observations), None) => {
                test_router_watching(&owner, config, policy(), observations)
            }
            (None, uploads) => test_router_with_uploads(&owner, config, policy(), uploads),
            (Some(observations), uploads) => {
                test_router_watching_uploads(&owner, config, policy(), observations, uploads)
            }
        };
        let router = if explicit {
            lan_peers(router, &origin)
        } else {
            router
        };
        let task = tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        Self {
            origin,
            client: Client::builder().no_proxy().build().unwrap(),
            owner,
            task: Serving(task),
            _directory: directory,
        }
    }

    /// Stops serving, shuts the writer down and serves the same data
    /// directory again, flag on for `default`, as a process restart would.
    async fn restart(self) -> Self {
        let Self {
            client,
            owner,
            task,
            _directory: directory,
            ..
        } = self;
        drop(client);
        drop(task);
        tokio::task::spawn_blocking(move || owner.shutdown())
            .await
            .unwrap()
            .unwrap();
        Self::serve(directory, Some("1"), "default", |config| config, None).await
    }

    async fn auth(&self, request: auth::Request) -> auth::Outcome {
        let client = self
            .owner
            .rebuild_auth_with_policy(policy(), Default::default())
            .unwrap();
        tokio::task::spawn_blocking(move || {
            client
                .submit(
                    request,
                    Arc::new(AtomicBool::new(false)),
                    Duration::from_secs(2),
                )
                .unwrap()
                .recv()
                .unwrap()
                .unwrap()
        })
        .await
        .unwrap()
    }

    /// Creates a Settings key through the fixture session: `(id, ppk_ secret)`.
    async fn create_key(&self) -> (String, String) {
        let created = self
            .auth(auth::Request::CreateKey {
                session: Secret::new(FIXTURE_SESSION.into()),
            })
            .await;
        let auth::Outcome::KeyCreated { info, key } = created else {
            panic!("API key creation");
        };
        (info.id, key.expose().to_owned())
    }

    async fn revoke(&self, key_id: String) {
        let revoked = self
            .auth(auth::Request::RevokeKey {
                session: Secret::new(FIXTURE_SESSION.into()),
                key_id,
            })
            .await;
        assert!(matches!(
            revoked,
            auth::Outcome::KeyChanged { changed: true, .. }
        ));
    }

    /// The status of a same-origin `tools/call` on the session in `headers`,
    /// sent without its API key, so only the key check can refuse it.
    async fn unkeyed_call_status(
        &self,
        headers: &[(String, String)],
        tool: &str,
        arguments: Value,
    ) -> u16 {
        let session_id = headers
            .iter()
            .find(|(name, _)| name == "mcp-session-id")
            .map(|(_, value)| value.as_str())
            .unwrap();
        let request = json!({ "jsonrpc": "2.0", "id": 9, "method": "tools/call",
            "params": { "name": tool, "arguments": arguments } });
        let unkeyed = [
            ("mcp-session-id", session_id),
            ("mcp-protocol-version", "2025-06-18"),
            ("origin", SELF),
        ];
        self.post("/api/v1/mcp", &unkeyed, &request).await.0
    }

    /// The names `tools/list` answers on the session in `headers`.
    async fn tool_names(&self, headers: &[(&str, &str)]) -> Vec<String> {
        let list = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" });
        let (status, body, _) = self.post("/api/v1/mcp", headers, &list).await;
        assert_eq!(status, 200, "{body}");
        rpc(&body)["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_owned())
            .collect()
    }

    /// POSTs `body` to `path`; returns status, body text and any MCP session id.
    async fn post(
        &self,
        path: &str,
        headers: &[(&str, &str)],
        body: &Value,
    ) -> (u16, String, Option<String>) {
        mcp_rpc::send(self.request(path, headers, body)).await
    }

    fn request(&self, path: &str, headers: &[(&str, &str)], body: &Value) -> RequestBuilder {
        let mut request = self
            .client
            .request(Method::POST, format!("{}{path}", self.origin))
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(body.to_string());
        for (name, value) in headers {
            request = request.header(*name, value.replace(SELF, &self.origin));
        }
        request
    }
}

/// Stands in for the headless explicit listener: a request with `x-test-peer`
/// arrives from that address with the listener's validated authority, as
/// `pp-core`'s `network_admission` would hand it over.
fn lan_peers(router: Router, origin: &str) -> Router {
    let origin = origin.to_owned();
    let host = origin.trim_start_matches("http://").to_owned();
    router.layer(middleware::from_fn(
        move |mut request: axum::extract::Request, next: Next| {
            let admission = crate::NetworkAdmission {
                origin: origin.clone(),
                host: host.clone(),
            };
            async move {
                let peer = request
                    .headers()
                    .get("x-test-peer")
                    .and_then(|value| value.to_str().ok()?.parse::<std::net::IpAddr>().ok());
                if let Some(peer) = peer {
                    let extensions = request.extensions_mut();
                    extensions.insert(axum::extract::ConnectInfo(SocketAddr::new(peer, 50_000)));
                    extensions.insert(admission);
                }
                next.run(request).await
            }
        },
    ))
}

/// The server task, stopped when its server drops.
struct Serving(tokio::task::JoinHandle<()>);

impl Drop for Serving {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ticket_t_16_mcp_requires_a_resolved_key() {
    let server = McpServer::start(Some("1")).await;
    let (_, key) = server.create_key().await;
    assert!(key.starts_with("ppk_"));
    let bearer = format!("Bearer {key}");
    let cases: [(&str, Vec<(&str, &str)>); 5] = [
        ("no credential", vec![]),
        (
            "session cookie",
            vec![("cookie", "pp_session=required-unit-fixture-secret")],
        ),
        (
            "unknown key",
            vec![(
                "authorization",
                "Bearer ppk_0000000000000000000000000000000000000000",
            )],
        ),
        (
            "malformed key",
            vec![("x-print-partner-api-key", "not-a-key")],
        ),
        (
            "two credentials",
            vec![
                ("authorization", bearer.as_str()),
                ("x-print-partner-api-key", key.as_str()),
            ],
        ),
    ];
    // Same-origin, so only the credential check can refuse. Keyless callers
    // without Origin are already refused by loopback admission (403).
    for path in ["/mcp", "/api/v1/mcp"] {
        for (name, headers) in &cases {
            let mut headers = headers.clone();
            headers.push(("origin", SELF));
            let (status, body, session) = server.post(path, &headers, &initialize()).await;
            assert_eq!(status, 401, "{path} {name}: {body}");
            assert_eq!(
                rpc(&body),
                json!({ "detail": KEY_REQUIRED }),
                "{path} {name}"
            );
            assert!(session.is_none(), "{path} {name}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ticket_t_16_mcp_accepts_a_ppk_key_until_it_is_revoked() {
    let server = McpServer::start(Some("1")).await;
    let (key_id, key) = server.create_key().await;
    let bearer = format!("Bearer {key}");
    for (path, headers) in [
        ("/mcp", vec![("authorization", bearer.as_str())]),
        (
            "/api/v1/mcp",
            vec![("x-print-partner-api-key", key.as_str())],
        ),
    ] {
        let (status, body, session) = server.post(path, &headers, &initialize()).await;
        assert_eq!(status, 200, "{path}: {body}");
        assert!(session.is_some(), "{path}");
        let result = &rpc(&body)["result"];
        assert!(result["capabilities"]["tools"].is_object(), "{body}");
        assert_eq!(result["serverInfo"], server_info()["serverInfo"]);
        // The negotiated revision is the one the client asked for (GRE-1303).
        assert_eq!(result["protocolVersion"], "2025-06-18", "{body}");
    }
    // A revision the server does not know falls back to the one it advertises.
    let mut unknown = initialize();
    unknown["params"]["protocolVersion"] = json!("2099-01-01");
    let (status, body, _) = server
        .post("/mcp", &[("authorization", bearer.as_str())], &unknown)
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        rpc(&body)["result"]["protocolVersion"],
        "2025-11-25",
        "{body}"
    );
    server.revoke(key_id).await;
    let (status, body, session) = server
        .post(
            "/api/v1/mcp",
            &[("authorization", bearer.as_str())],
            &initialize(),
        )
        .await;
    assert_eq!(status, 401, "{body}");
    assert!(session.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ticket_t_16_mcp_refuses_foreign_origin_and_host() {
    let server = McpServer::start(Some("1")).await;
    let (_, key) = server.create_key().await;
    let bearer = format!("Bearer {key}");
    let host = server.origin.strip_prefix("http://").unwrap().to_owned();
    let rebound = host.replace("127.0.0.1", "localhost");
    for (name, extra) in [
        ("foreign origin", ("origin", "http://evil.example")),
        ("other port origin", ("origin", "http://127.0.0.1:1")),
        ("rebound host", ("host", rebound.as_str())),
        ("forwarded", ("x-forwarded-host", "evil.example")),
        ("cross-site fetch", ("sec-fetch-site", "cross-site")),
    ] {
        let headers = [("authorization", bearer.as_str()), extra];
        let (status, body, session) = server.post("/api/v1/mcp", &headers, &initialize()).await;
        assert_eq!(status, 403, "{name}: {body}");
        assert!(session.is_none(), "{name}");
    }
    let same_origin = [("authorization", bearer.as_str()), ("origin", SELF)];
    let (status, body, _) = server
        .post("/api/v1/mcp", &same_origin, &initialize())
        .await;
    assert_eq!(status, 200, "{body}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ticket_t_16_mcp_lists_tools_and_write_tools_only_propose() {
    let server = McpServer::start(Some("1")).await;
    let (_, key) = server.create_key().await;
    let bearer = format!("Bearer {key}");
    let (status, body, session) = server
        .post(
            "/api/v1/mcp",
            &[("authorization", bearer.as_str())],
            &initialize(),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let session = session.unwrap();
    let headers = [
        ("authorization", bearer.as_str()),
        ("mcp-session-id", session.as_str()),
        ("mcp-protocol-version", "2025-06-18"),
    ];
    let notified = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
    let (status, body, _) = server.post("/api/v1/mcp", &headers, &notified).await;
    assert_eq!(status, 202, "{body}");

    let names = server.tool_names(&headers).await;
    for expected in ["confirm_apply", "list_pending_actions", "start_sync"] {
        assert!(
            names.iter().any(|name| name == expected),
            "{expected} in {names:?}"
        );
    }

    // An unported write tool reports a tool error and leaves nothing pending.
    let call = |id: u64, name: &str| {
        json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": { "name": name, "arguments": { "source_name": "Fixture" } } })
    };
    let (status, body, _) = server
        .post("/api/v1/mcp", &headers, &call(3, "start_sync"))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(rpc(&body)["result"]["isError"], true, "{body}");
    let (status, body, _) = server
        .post("/api/v1/mcp", &headers, &call(4, "list_pending_actions"))
        .await;
    assert_eq!(status, 200, "{body}");
    let text = rpc(&body)["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap(),
        json!({ "actions": [] })
    );

    // The session id does not stand in for the key.
    let keyless = [
        ("mcp-session-id", session.as_str()),
        ("mcp-protocol-version", "2025-06-18"),
        ("origin", SELF),
    ];
    let list = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" });
    let (status, _, _) = server.post("/api/v1/mcp", &keyless, &list).await;
    assert_eq!(status, 401);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ticket_t_16_mcp_is_absent_without_the_rebuild_flag() {
    let server = McpServer::start(None).await;
    let (_, key) = server.create_key().await;
    let bearer = format!("Bearer {key}");
    for path in ["/mcp", "/api/v1/mcp"] {
        let (status, _, _) = server
            .post(path, &[("authorization", bearer.as_str())], &initialize())
            .await;
        assert_eq!(status, 404, "{path}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ticket_t_16_mcp_refuses_a_key_from_another_tenant() {
    // The fixture session's key belongs to `default`; this listener routes `other`.
    let server = McpServer::routed(Some("1"), "other").await;
    let (_, key) = server.create_key().await;
    let bearer = format!("Bearer {key}");
    for path in ["/mcp", "/api/v1/mcp"] {
        let (status, body, session) = server
            .post(path, &[("authorization", bearer.as_str())], &initialize())
            .await;
        assert_eq!(status, 401, "{path}: {body}");
        assert_eq!(rpc(&body), json!({ "detail": KEY_REQUIRED }), "{path}");
        assert!(session.is_none(), "{path}");
    }
}

/// A server whose MCP budgets allow 3 requests a minute on a clock the test
/// advances, optionally as the explicit listener, and a valid key's
/// `Authorization` value.
async fn budgeted(explicit: bool) -> (McpServer, Arc<rate_limit::ManualClock>, String) {
    let clock = rate_limit::ManualClock::new();
    let server = McpServer::configured(Some("1"), "default", |config| {
        config
            .with_budget(3, Duration::from_secs(60), clock.clone())
            .explicit_listener(explicit)
    })
    .await;
    let (_, key) = server.create_key().await;
    (server, clock, format!("Bearer {key}"))
}

fn header(response: &reqwest::Response, name: &str) -> Option<String> {
    response
        .headers()
        .get(name)
        .map(|value| value.to_str().unwrap().to_owned())
}

/// GRE-1039: Node's application budget on Rust MCP. Requests with a valid
/// key share it; past the limit even a valid key gets the gateway's 429 until
/// the window resets. Keyless requests count against the peer's own bucket
/// (GRE-1463), whose headers they carry. A foreign Origin is refused first and
/// costs nothing. The test clock moves only when the test advances it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ticket_t_16_mcp_rate_limits_requests_before_the_key_check() {
    let (server, clock, bearer) = budgeted(false).await;
    let send = |path: &'static str, headers: Vec<(&'static str, String)>| {
        let headers: Vec<(&str, &str)> = headers
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
            .collect();
        server.request(path, &headers, &initialize()).send()
    };
    let keyed_headers = || vec![("authorization", bearer.clone())];

    let mut foreign = keyed_headers();
    foreign.push(("origin", "http://evil.example".into()));
    let refused = send("/mcp", foreign).await.unwrap();
    assert_eq!(refused.status(), 403);
    assert_eq!(header(&refused, "x-ratelimit-remaining"), None);

    for (path, remaining) in [("/mcp", "2"), ("/api/v1/mcp", "1")] {
        let keyless = send(path, vec![("origin", server.origin.clone())])
            .await
            .unwrap();
        assert_eq!(keyless.status(), 401, "{path}");
        assert_eq!(header(&keyless, "x-ratelimit-limit").as_deref(), Some("3"));
        assert_eq!(header(&keyless, "x-ratelimit-reset").as_deref(), Some("60"));
        assert_eq!(
            header(&keyless, "x-ratelimit-remaining").as_deref(),
            Some(remaining),
            "{path}"
        );
    }
    for remaining in ["2", "1", "0"] {
        let admitted = send("/mcp", keyed_headers()).await.unwrap();
        assert_eq!(admitted.status(), 200);
        assert_eq!(
            header(&admitted, "x-ratelimit-remaining").as_deref(),
            Some(remaining)
        );
    }

    // 1.5 s and then 0.5 s left: `retry-after` rounds the remainder up.
    for (advance, reset, after) in [
        (Duration::from_millis(58_500), "2", "2 seconds"),
        (Duration::from_secs(1), "1", "1 second"),
    ] {
        clock.advance(advance);
        for path in ["/mcp", "/api/v1/mcp"] {
            let limited = send(path, keyed_headers()).await.unwrap();
            assert_eq!(limited.status(), 429, "{path}");
            assert!(header(&limited, "mcp-session-id").is_none(), "{path}");
            let expected = json!({
                "statusCode": 429,
                "error": "Too Many Requests",
                "message": format!("Rate limit exceeded, retry in {after}"),
            })
            .to_string();
            for (name, value) in [
                ("content-type", "application/json; charset=utf-8"),
                ("cache-control", "no-store"),
                ("retry-after", reset),
                ("x-ratelimit-reset", reset),
                ("x-ratelimit-limit", "3"),
                ("x-ratelimit-remaining", "0"),
            ] {
                assert_eq!(
                    header(&limited, name).as_deref(),
                    Some(value),
                    "{path} {name}"
                );
            }
            assert_eq!(
                header(&limited, "content-length"),
                Some(expected.len().to_string()),
                "{path}"
            );
            assert_eq!(limited.text().await.unwrap(), expected, "{path}");
        }
    }

    // At exactly 60 s a new window starts.
    clock.advance(Duration::from_millis(500));
    let reset = send("/api/v1/mcp", keyed_headers()).await.unwrap();
    assert_eq!(reset.status(), 200);
    assert!(header(&reset, "mcp-session-id").is_some());
    assert_eq!(
        header(&reset, "x-ratelimit-remaining").as_deref(),
        Some("2")
    );
    assert_eq!(header(&reset, "x-ratelimit-reset").as_deref(), Some("60"));
}

/// GRE-1463: on the headless explicit listener, keyless and wrong-key
/// requests count against their peer's own bucket. A LAN peer that floods
/// them gets 429 once its bucket is spent, even with a valid key, while the
/// owner's valid key on another peer still answers 200 from the shared budget
/// in the same window. Other peers keep their own buckets, IPv6 peers share
/// one per /64, and refusals keep their 401 status and body.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ticket_gre_1463_a_keyless_flood_leaves_valid_keys_their_budget() {
    let (server, clock, bearer) = budgeted(true).await;
    let origin = server.origin.clone();
    let send = |peer: &str, credential: Option<&str>| {
        // Keyless requests carry the listener's Origin; keyed ones none.
        let mut headers = vec![("x-test-peer", peer)];
        match credential {
            Some(credential) => headers.push(("authorization", credential)),
            None => headers.push(("origin", origin.as_str())),
        }
        server.request("/mcp", &headers, &initialize()).send()
    };
    let assert_refused = |response: reqwest::Response, remaining: &'static str| async move {
        assert_eq!(response.status(), 401);
        assert_eq!(
            response.headers()["x-ratelimit-remaining"]
                .to_str()
                .unwrap(),
            remaining
        );
        let body: Value = response.json().await.unwrap();
        assert_eq!(body, json!({ "detail": KEY_REQUIRED }));
    };
    let assert_limited = |response: reqwest::Response| async move {
        assert_eq!(response.status(), 429);
        assert_eq!(response.headers()["retry-after"].to_str().unwrap(), "60");
        assert_eq!(
            response.headers()["x-ratelimit-remaining"]
                .to_str()
                .unwrap(),
            "0"
        );
        assert!(response.headers().get("mcp-session-id").is_none());
        let expected = json!({
            "statusCode": 429,
            "error": "Too Many Requests",
            "message": "Rate limit exceeded, retry in 1 minute",
        });
        assert_eq!(response.json::<Value>().await.unwrap(), expected);
    };
    let flooder = "192.168.1.66";
    let owner = "192.168.1.20";

    // The flood: keyless with the listener's Origin, and a bogus key without.
    for (credential, remaining) in [(None, "2"), (Some("Bearer ppk_bogus"), "1"), (None, "0")] {
        assert_refused(send(flooder, credential).await.unwrap(), remaining).await;
    }
    for credential in [None, Some("Bearer ppk_bogus"), Some(bearer.as_str())] {
        assert_limited(send(flooder, credential).await.unwrap()).await;
    }

    // The owner's valid key still answers 200 in the same window, from the
    // shared budget the flood never touched.
    let admitted = send(owner, Some(&bearer)).await.unwrap();
    assert_eq!(admitted.status(), 200);
    assert!(header(&admitted, "mcp-session-id").is_some());
    assert_eq!(header(&admitted, "x-ratelimit-limit").as_deref(), Some("3"));
    assert_eq!(
        header(&admitted, "x-ratelimit-remaining").as_deref(),
        Some("2")
    );
    // Another peer's wrong key starts its own bucket.
    assert_refused(
        send("192.168.1.30", Some("Bearer ppk_bogus"))
            .await
            .unwrap(),
        "2",
    )
    .await;

    // One host's IPv6 addresses share their /64's bucket.
    for (peer, remaining) in [("fd00::1", "2"), ("fd00::2", "1"), ("fd00::3", "0")] {
        assert_refused(send(peer, None).await.unwrap(), remaining).await;
    }
    assert_limited(send("fd00::4", None).await.unwrap()).await;
    assert_refused(send("fd00:0:0:1::1", None).await.unwrap(), "2").await;

    // The flooder's bucket resets with its window.
    clock.advance(Duration::from_secs(60));
    assert_refused(send(flooder, None).await.unwrap(), "2").await;
}

/// GRE-1463: the peer table is bounded. While it holds its limit of live
/// peers, a new peer's failures go uncounted: it is never refused for another
/// peer's failures, and tracked peers keep their own buckets. Expired windows
/// free the table for the next new peer.
#[test]
fn ticket_gre_1463_a_full_peer_table_never_refuses_a_new_peer() {
    let clock = rate_limit::ManualClock::new();
    let budgets = rate_limit::PeerBudgets::new(
        rate_limit::Rule::new(1, Duration::from_secs(60)).with_clock(Some(clock.clone())),
    );
    let peer = |n: u32| std::net::IpAddr::from(std::net::Ipv4Addr::from(0x0a00_0000 + n));
    let refused = |quota: Option<rate_limit::Quota>| quota.unwrap().rejection().is_some();
    for n in 0..1024 {
        assert!(!refused(budgets.consume(peer(n))), "{n}");
    }
    assert!(budgets.check(peer(0)).rejection().is_some());
    assert!(refused(budgets.consume(peer(0))));
    for _ in 0..3 {
        assert!(budgets.consume(peer(1024)).is_none());
        assert!(budgets.check(peer(1024)).rejection().is_none());
    }
    // Half a window later nothing has expired; at a full window all have.
    clock.advance(Duration::from_secs(30));
    assert!(budgets.consume(peer(1025)).is_none());
    clock.advance(Duration::from_secs(30));
    assert!(!refused(budgets.consume(peer(1025))));
    assert!(budgets.check(peer(1025)).rejection().is_some());
    assert!(budgets.check(peer(0)).rejection().is_none());
}
