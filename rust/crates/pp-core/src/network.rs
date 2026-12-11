use axum::{
    Router,
    extract::Request,
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
};

/// Bind the server's explicit listener, or the saved loopback port. The origin
/// always names loopback, so local probes reach either listener.
pub(super) async fn bind(
    listen: Option<std::net::SocketAddr>,
    lease: Option<&pp_storage::lease::StorageLease>,
) -> anyhow::Result<(tokio::net::TcpListener, Option<crate::OriginChange>, String)> {
    use anyhow::Context;
    let (listener, origin_change) = match listen {
        Some(address) => (
            tokio::net::TcpListener::bind(address)
                .await
                .context("Bind PP_LISTEN_ADDR")?,
            None,
        ),
        None => crate::origin::bind_origin(lease.context("Storage lease unavailable")?).await?,
    };
    let mut address = listener.local_addr()?;
    if listen.is_some() {
        address.set_ip(if address.is_ipv4() {
            std::net::Ipv4Addr::LOCALHOST.into()
        } else {
            std::net::Ipv6Addr::LOCALHOST.into()
        });
    }
    Ok((listener, origin_change, format!("http://{address}")))
}

pub(super) fn for_listener(routes: Router, listen: Option<std::net::SocketAddr>) -> Router {
    if listen.is_some() {
        routes.layer(axum::middleware::from_fn(network_admission))
    } else {
        for_desktop_lan(routes)
    }
}

/// Desktop routes: requests the runtime LAN listener accepted get the same
/// admission as an explicit listener; loopback requests pass unchanged.
pub(super) fn for_desktop_lan(routes: Router) -> Router {
    routes.layer(axum::middleware::from_fn(desktop_lan_admission))
}

async fn desktop_lan_admission(request: Request, next: Next) -> Response {
    if request
        .extensions()
        .get::<pp_gateway::LanRequest>()
        .is_some()
    {
        network_admission(request, next).await
    } else {
        next.run(request).await
    }
}

/// The LAN listener's readiness gate over storage (GRE-375): it reports
/// ready only while a password, a live pairing code or a live paired device
/// session exists, so turning LAN on never exposes a runtime nobody on the
/// network can sign in to.
pub(crate) struct StoredLanAuthReady(pp_storage::auth::rebuild::RebuildAuthClient);

impl StoredLanAuthReady {
    const WAIT: std::time::Duration = std::time::Duration::from_secs(2);

    pub(crate) fn new(writer: &pp_storage::WriterOwner) -> anyhow::Result<Self> {
        Ok(Self(writer.rebuild_auth_with_policy(
            crate::rebuild_api::desktop_policy(),
            pp_storage::auth::rebuild::AuthLifetimes::default(),
        )?))
    }
}

impl pp_gateway::LanAuthReady for StoredLanAuthReady {
    fn ready(
        &self,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<bool, pp_gateway::LanAuthCheckError>> + Send>,
    > {
        let client = self.0.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || client.lan_auth_ready(Self::WAIT))
                .await
                .ok()
                .and_then(Result::ok)
                .ok_or(pp_gateway::LanAuthCheckError::Unavailable)
        })
    }
}

pub(super) async fn network_admission(mut request: Request, next: Next) -> Response {
    // MCP clients send no Origin; the MCP key guard decides for those paths.
    let admitted = if matches!(request.uri().path(), "/mcp" | "/api/v1/mcp") {
        pp_net::inbound::authority(&request)
    } else {
        pp_net::inbound::origin(&request)
    };
    let Ok((origin, host)) = admitted else {
        return StatusCode::FORBIDDEN.into_response();
    };
    request
        .extensions_mut()
        .insert(pp_api::NetworkAdmission { origin, host });
    next.run(request).await
}

#[cfg(test)]
#[path = "network/tests/trust_classes.rs"]
mod trust_classes_tests;

#[cfg(test)]
#[path = "network/tests/product_admission.rs"]
mod product_admission_tests;

#[cfg(test)]
#[path = "network/tests/share_on_network.rs"]
mod share_on_network_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, extract::ConnectInfo, http::Request};
    use pp_gateway::{Gateway, RustStatus, ServedUi};
    use pp_storage::{Limits, WriterOwner};
    use std::{
        net::SocketAddr,
        sync::{Arc, Mutex},
    };

    pub(super) async fn gateway(
        listen: Option<SocketAddr>,
    ) -> (Gateway, Arc<Mutex<WriterOwner>>, tempfile::TempDir) {
        let root = pp_testkit::private_temp_dir(None).unwrap();
        let owner = Arc::new(Mutex::new(
            WriterOwner::open(&root.path().join("data"), Limits::default())
                .unwrap()
                .0,
        ));
        let listener =
            tokio::net::TcpListener::bind(listen.unwrap_or_else(|| "127.0.0.1:0".parse().unwrap()))
                .await
                .unwrap();
        let origin = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let routes = crate::rebuild_api::product_router_with_updates(
            owner.clone(),
            &origin,
            None,
            crate::rebuild_api::RuntimeInputs {
                server: crate::rebuild_api::ServerOptions {
                    explicit_listener: listen.is_some(),
                    ..Default::default()
                },
                ..crate::rebuild_api::RuntimeInputs::detached()
            },
        )
        .unwrap();
        let hosts = Arc::new(crate::printer_status::StoredMoonrakerHosts::new(
            owner.lock().unwrap().client(),
        ));
        let (_, status) = tokio::sync::watch::channel(RustStatus::Ready);
        let gateway = Gateway::start_rust_only_with_network(
            listener,
            pp_gateway::RustOnlyMode {
                network: listen.is_some(),
                sign_out: pp_gateway::SignOut::EndsRuntime,
            },
            ServedUi::Replacement(std::sync::Arc::new(std::collections::BTreeMap::from([(
                "index.html".to_owned(),
                std::sync::Arc::from(&b"<!doctype html>"[..]),
            )]))),
            move |_| for_listener(routes, listen),
            status,
            hosts,
        )
        .unwrap();
        gateway.set_lan_auth_ready(Arc::new(
            super::StoredLanAuthReady::new(&owner.lock().unwrap()).unwrap(),
        ));
        (gateway, owner, root)
    }

    fn request(
        method: &str,
        path: &str,
        host: &str,
        origin: &str,
        cookie: Option<&str>,
    ) -> Request<Body> {
        request_from("192.0.2.10:12345", (method, path, host), origin, cookie)
    }

    /// One request from `peer` with the given Host, Origin and cookie.
    pub(super) fn request_from(
        peer: &str,
        (method, path, host): (&str, &str, &str),
        origin: &str,
        cookie: Option<&str>,
    ) -> Request<Body> {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("host", host)
            .header("origin", origin)
            .extension(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
        if let Some(cookie) = cookie {
            request = request.header("cookie", cookie);
        }
        request.body(Body::empty()).unwrap()
    }

    pub(super) async fn desktop_cookie(gateway: &mut Gateway, host: &str, origin: &str) -> String {
        let url = gateway.take_launch_target().unwrap().into_url();
        let path = url.strip_prefix(gateway.origin()).unwrap();
        let response = gateway
            .respond(request("GET", path, host, origin, None))
            .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        pp_testkit::session_cookie(response.headers()["set-cookie"].to_str().unwrap())
    }

    pub(super) async fn exchange(
        gateway: &Gateway,
        request: Request<Body>,
    ) -> (StatusCode, String) {
        let response = gateway.respond(request).await;
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 16384)
            .await
            .unwrap();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }

    const HOST: &str = "192.0.2.20:8080";
    const ORIGIN: &str = "http://192.0.2.20:8080";

    /// One MCP request from the remote peer with only `headers`: the status, the
    /// `mcp-session-id` it issued, and its JSON-RPC answer or error body (`Null`
    /// when it has none).
    async fn mcp(
        gateway: &Gateway,
        target: (&str, &str, &str),
        headers: &[(&str, &str)],
        body: &serde_json::Value,
    ) -> (StatusCode, Option<String>, serde_json::Value) {
        mcp_from(gateway, "192.0.2.10:12345", target, headers, body).await
    }

    /// `mcp` from the transport peer `peer`.
    pub(super) async fn mcp_from(
        gateway: &Gateway,
        peer: &str,
        (method, path, host): (&str, &str, &str),
        headers: &[(&str, &str)],
        body: &serde_json::Value,
    ) -> (StatusCode, Option<String>, serde_json::Value) {
        use http_body_util::BodyExt;
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("host", host)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .extension(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = gateway
            .respond(request.body(Body::from(body.to_string())).unwrap())
            .await;
        let status = response.status();
        let session = response
            .headers()
            .get("mcp-session-id")
            .map(|value| value.to_str().unwrap().to_owned());
        // rmcp may hold the event stream open after its answer, so stop at the
        // first complete event that carries data; a plain body ends by itself.
        let mut stream = response.into_body();
        let mut text = String::new();
        loop {
            let event = text
                .split_inclusive('\n')
                .filter(|line| line.ends_with('\n'))
                .filter_map(|line| line.strip_prefix("data:"))
                .map(str::trim)
                .find(|data| !data.is_empty());
            if let Some(event) = event {
                return (status, session, serde_json::from_str(event).unwrap());
            }
            match tokio::time::timeout(std::time::Duration::from_secs(5), stream.frame()).await {
                Ok(Some(Ok(frame))) => {
                    if let Ok(data) = frame.into_data() {
                        text.push_str(&String::from_utf8_lossy(&data));
                    }
                }
                _ => break,
            }
        }
        let answer = serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
        (status, session, answer)
    }

    pub(super) fn initialize() -> serde_json::Value {
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "explicit-listener", "version": "0"},
            },
        })
    }

    /// Signs in through the explicit listener and makes an API key with that
    /// session, as the Docker docs describe. Returns the desktop and account
    /// cookies and the key as a bearer value.
    async fn api_key(gateway: &mut Gateway) -> (String, String) {
        let desktop = desktop_cookie(gateway, HOST, ORIGIN).await;
        let post = |path: &str, cookie: &str, body: serde_json::Value| {
            let mut request = request("POST", path, HOST, ORIGIN, Some(cookie));
            *request.body_mut() = Body::from(body.to_string());
            request
                .headers_mut()
                .insert("content-type", "application/json".parse().unwrap());
            request
        };
        let account =
            serde_json::json!({"email": "owner@example.com", "password": "password-1234"});
        let registered = gateway
            .respond(post("/auth/register", &desktop, account))
            .await;
        assert_eq!(registered.status(), StatusCode::OK);
        let session =
            pp_testkit::session_cookie(registered.headers()["set-cookie"].to_str().unwrap());
        // Its body holds a gateway admission until dropped.
        drop(registered);
        let cookies = format!("{desktop}; {session}");
        let (status, created) = exchange(
            gateway,
            post("/settings/api-keys", &cookies, serde_json::json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let created: serde_json::Value = serde_json::from_str(&created).unwrap();
        (
            cookies,
            format!("Bearer {}", created["key"].as_str().unwrap()),
        )
    }

    pub(super) async fn shutdown(gateway: Gateway, owner: Arc<Mutex<WriterOwner>>) {
        gateway.drain().await;
        gateway.stop().await.unwrap();
        Arc::into_inner(owner)
            .unwrap()
            .into_inner()
            .unwrap()
            .shutdown()
            .unwrap();
    }

    /// GRE-1459: on the explicit listener, MCP answers a remote peer on its API
    /// key alone, through the same guard as loopback.
    #[tokio::test]
    async fn explicit_listener_admits_mcp_with_a_valid_key_from_a_remote_peer() {
        let (mut gateway, owner, _root) = gateway(Some("0.0.0.0:0".parse().unwrap())).await;
        let (_, bearer) = api_key(&mut gateway).await;
        for path in ["/mcp", "/api/v1/mcp"] {
            let target = ("POST", path, HOST);
            // A key, no cookie, no Origin: how an MCP client connects.
            let keyed = [("authorization", bearer.as_str())];
            let (status, session, answer) = mcp(&gateway, target, &keyed, &initialize()).await;
            assert_eq!(status, StatusCode::OK, "{path}: {answer}");
            assert!(
                answer["result"]["serverInfo"].is_object(),
                "{path}: {answer}"
            );
            let session = session.expect("an MCP session");
            let headers = [
                ("authorization", bearer.as_str()),
                ("mcp-session-id", session.as_str()),
                ("mcp-protocol-version", "2025-06-18"),
            ];
            let notified =
                serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
            let (status, _, _) = mcp(&gateway, target, &headers, &notified).await;
            assert_eq!(status, StatusCode::ACCEPTED, "{path}");
            let list = serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"});
            let (status, _, answer) = mcp(&gateway, target, &headers, &list).await;
            assert_eq!(status, StatusCode::OK, "{path}: {answer}");
            let tools = answer["result"]["tools"].as_array().unwrap();
            assert!(
                tools.iter().any(|tool| tool["name"] == "list_plans"),
                "{path}"
            );
            let call = serde_json::json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                                          "params": {"name": "list_plans", "arguments": {}}});
            let (status, _, answer) = mcp(&gateway, target, &headers, &call).await;
            assert_eq!(status, StatusCode::OK, "{path}: {answer}");
            assert_ne!(answer["result"]["isError"], true, "{path}: {answer}");
            assert!(
                answer["result"]["content"][0]["text"].is_string(),
                "{path}: {answer}"
            );
        }
        shutdown(gateway, owner).await;
    }

    /// GRE-1459: on the explicit listener, MCP without a valid key is refused
    /// with the guard's codes and creates no session, and leaving out Origin
    /// stays limited to the MCP paths.
    #[tokio::test]
    async fn explicit_listener_refuses_mcp_without_a_valid_key() {
        let (mut gateway, owner, _root) = gateway(Some("0.0.0.0:0".parse().unwrap())).await;
        let (cookies, bearer) = api_key(&mut gateway).await;
        let keyed = ("authorization", bearer.as_str());
        let wrong = (
            "authorization",
            "Bearer ppk_0000000000000000000000000000000000000000",
        );
        for path in ["/mcp", "/api/v1/mcp"] {
            for (name, method, host, headers, expected) in [
                (
                    "no key, no Origin",
                    "POST",
                    HOST,
                    vec![],
                    StatusCode::FORBIDDEN,
                ),
                (
                    "no key, same Origin",
                    "POST",
                    HOST,
                    vec![("origin", ORIGIN)],
                    StatusCode::UNAUTHORIZED,
                ),
                (
                    "no key, GET stream",
                    "GET",
                    HOST,
                    vec![],
                    StatusCode::UNAUTHORIZED,
                ),
                (
                    "no key, DELETE",
                    "DELETE",
                    HOST,
                    vec![("origin", ORIGIN)],
                    StatusCode::UNAUTHORIZED,
                ),
                (
                    "wrong key",
                    "POST",
                    HOST,
                    vec![wrong],
                    StatusCode::UNAUTHORIZED,
                ),
                (
                    "cookies only",
                    "POST",
                    HOST,
                    vec![("origin", ORIGIN), ("cookie", cookies.as_str())],
                    StatusCode::UNAUTHORIZED,
                ),
                (
                    "key, foreign Origin",
                    "POST",
                    HOST,
                    vec![keyed, ("origin", "http://192.0.2.21:8080")],
                    StatusCode::FORBIDDEN,
                ),
                (
                    "key, forwarded",
                    "POST",
                    HOST,
                    vec![keyed, ("x-forwarded-host", HOST)],
                    StatusCode::FORBIDDEN,
                ),
                (
                    "key, DNS Host",
                    "POST",
                    "attacker.example:8080",
                    vec![keyed],
                    StatusCode::FORBIDDEN,
                ),
            ] {
                let (status, session, answer) =
                    mcp(&gateway, (method, path, host), &headers, &initialize()).await;
                assert_eq!(status, expected, "{path} {name}: {answer}");
                assert!(session.is_none(), "{path} {name}");
            }
        }
        // Outside MCP, an unsafe request without Origin is still refused.
        let mut login = request("POST", "/auth/login", HOST, ORIGIN, Some(&cookies));
        login.headers_mut().remove("origin");
        assert_eq!(exchange(&gateway, login).await.0, StatusCode::FORBIDDEN);
        shutdown(gateway, owner).await;
    }

    /// GRE-374: on desktop, requests the runtime LAN listener accepted get
    /// explicit-listener admission and the MCP key guard; loopback requests
    /// keep the desktop authority, and turning LAN off leaves them serving.
    #[tokio::test]
    async fn ticket_t_38_desktop_lan_listener_admission_and_mcp_key_guard() {
        let (mut gateway, owner, _root) = gateway(None).await;
        let origin = gateway.origin().to_owned();
        let host = origin.trim_start_matches("http://").to_owned();
        let cookie = desktop_cookie(&mut gateway, &host, &origin).await;
        let lan = gateway.lan_control();
        assert!(!lan.status().enabled, "LAN starts off");
        // GRE-375: the LAN listener binds only once an account can sign in.
        let account =
            serde_json::json!({"email": "owner@example.com", "password": "password-1234"});
        let local = ("POST", "/auth/register", host.as_str());
        let mut register = request_from("127.0.0.1:40000", local, &origin, Some(&cookie));
        *register.body_mut() = Body::from(account.to_string());
        register
            .headers_mut()
            .insert("content-type", "application/json".parse().unwrap());
        assert_eq!(gateway.respond(register).await.status(), StatusCode::OK);
        let config = pp_gateway::LanListenerConfig {
            bind_ip: std::net::Ipv4Addr::LOCALHOST.into(),
            preferred_port: 0,
        };
        let address = lan.enable(config).await.unwrap().address.unwrap();
        let remote = format!("http://{address}");
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let send = |method: reqwest::Method, path: &str, headers: &[(&str, &str)]| {
            let mut request = client.request(method, format!("{remote}{path}"));
            for (name, value) in headers {
                request = request.header(*name, *value);
            }
            request.send()
        };
        // The LAN Host reaches the product routes, which check it against the
        // LAN authority: account login is still required.
        let plans = send(
            reqwest::Method::GET,
            "/api/v1/plans",
            &[("cookie", &cookie)],
        )
        .await
        .unwrap();
        assert_eq!(plans.status(), StatusCode::UNAUTHORIZED);
        let foreign = [
            ("cookie", cookie.as_str()),
            ("origin", "http://192.0.2.21:8080"),
        ];
        let login = send(reqwest::Method::POST, "/auth/login", &foreign)
            .await
            .unwrap();
        assert_eq!(login.status(), StatusCode::FORBIDDEN);
        let forwarded = [
            ("cookie", cookie.as_str()),
            ("x-forwarded-host", "evil.example"),
        ];
        let plans = send(reqwest::Method::GET, "/api/v1/plans", &forwarded)
            .await
            .unwrap();
        assert_eq!(plans.status(), StatusCode::FORBIDDEN);
        // MCP on the LAN socket answers only to the key guard.
        let mcp_headers = [
            ("content-type", "application/json"),
            ("accept", "application/json, text/event-stream"),
        ];
        for path in ["/mcp", "/api/v1/mcp"] {
            for (extra, expected) in [
                (vec![], StatusCode::FORBIDDEN),
                (vec![("origin", remote.as_str())], StatusCode::UNAUTHORIZED),
                (
                    vec![("authorization", "Bearer ppk_not_a_real_key")],
                    StatusCode::UNAUTHORIZED,
                ),
                (vec![("cookie", cookie.as_str())], StatusCode::FORBIDDEN),
            ] {
                let headers: Vec<_> = mcp_headers.iter().copied().chain(extra).collect();
                let response = client
                    .post(format!("{remote}{path}"))
                    .headers(
                        headers
                            .iter()
                            .map(|(name, value)| {
                                (
                                    reqwest::header::HeaderName::from_static(name),
                                    value.parse().unwrap(),
                                )
                            })
                            .collect(),
                    )
                    .body(initialize().to_string())
                    .send()
                    .await
                    .unwrap();
                assert_eq!(response.status(), expected, "{path} {headers:?}");
                assert!(response.headers().get("mcp-session-id").is_none());
                let body = response.text().await.unwrap();
                if expected == StatusCode::UNAUTHORIZED {
                    assert!(body.contains("Valid API key required"), "{path}: {body}");
                }
                assert!(
                    !body.contains("Loopback transport required"),
                    "{path}: {body}"
                );
            }
        }
        lan.disable().await.unwrap();
        assert!(!lan.status().enabled);
        assert!(tokio::net::TcpStream::connect(address).await.is_err());
        // Loopback keeps the desktop authority and session.
        let (status, body) = exchange(
            &gateway,
            request_from(
                "127.0.0.1:40000",
                ("GET", "/__runtime", &host),
                &origin,
                Some(&cookie),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, _) = exchange(
            &gateway,
            request_from(
                "127.0.0.1:40000",
                ("GET", "/api/v1/plans", &host),
                &origin,
                Some(&cookie),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        // Re-enable so shutdown proves `stop` closes a running LAN listener.
        let again = lan.enable(config).await.unwrap().address.unwrap();
        shutdown(gateway, owner).await;
        assert!(tokio::net::TcpStream::connect(again).await.is_err());
    }

    #[tokio::test]
    async fn explicit_listener_keeps_account_origin_and_mcp_gates_for_remote_peers() {
        for listen in [Some("0.0.0.0:0".parse().unwrap()), None] {
            let (mut gateway, owner, _root) = gateway(listen).await;
            let origin = if listen.is_some() {
                "http://192.0.2.20:8080".to_owned()
            } else {
                gateway.origin().to_owned()
            };
            let host = origin.trim_start_matches("http://");
            let cookie = desktop_cookie(&mut gateway, host, &origin).await;
            let (status, body) = exchange(
                &gateway,
                request("GET", "/api/v1/plans", host, &origin, Some(&cookie)),
            )
            .await;
            if listen.is_none() {
                assert_eq!(status, StatusCode::FORBIDDEN);
                assert!(body.contains("Loopback transport required"));
                // Without the explicit listener, MCP stays loopback-only, key or not.
                for path in ["/mcp", "/api/v1/mcp"] {
                    let keyed = [("authorization", "Bearer ppk_not_a_real_key")];
                    let target = ("POST", path, host);
                    let (status, _, answer) = mcp(&gateway, target, &keyed, &initialize()).await;
                    assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {answer}");
                    assert_eq!(answer["detail"], "Loopback transport required", "{path}");
                }
            } else {
                assert_eq!(
                    status,
                    StatusCode::UNAUTHORIZED,
                    "account login remains required"
                );
                for (method, path, host, origin, cookie, expected) in [
                    (
                        "POST",
                        "/auth/login",
                        host,
                        "http://192.0.2.21:8080",
                        Some(cookie.as_str()),
                        StatusCode::FORBIDDEN,
                    ),
                    (
                        "GET",
                        "/api/v1/plans",
                        "attacker.example:8080",
                        "http://attacker.example:8080",
                        Some(cookie.as_str()),
                        StatusCode::FORBIDDEN,
                    ),
                    // The desktop cookie is not an MCP key (GRE-1459).
                    (
                        "POST",
                        "/mcp",
                        host,
                        origin.as_str(),
                        Some(cookie.as_str()),
                        StatusCode::UNAUTHORIZED,
                    ),
                    (
                        "POST",
                        "/api/v1/mcp",
                        host,
                        origin.as_str(),
                        Some(cookie.as_str()),
                        StatusCode::UNAUTHORIZED,
                    ),
                    (
                        "GET",
                        "/health",
                        host,
                        origin.as_str(),
                        None,
                        StatusCode::UNAUTHORIZED,
                    ),
                ] {
                    let (status, body) =
                        exchange(&gateway, request(method, path, host, origin, cookie)).await;
                    assert_eq!(status, expected, "{method} {path}");
                    if path == "/health" {
                        assert!(
                            !body.contains("\"authentication_required\""),
                            "no health JSON"
                        );
                    }
                }
                // A LAN peer's unknown key, with no cookie, reaches the MCP guard
                // and is refused there.
                for path in ["/mcp", "/api/v1/mcp"] {
                    let mut keyed = request("POST", path, host, &origin, None);
                    keyed.headers_mut().insert(
                        "authorization",
                        "Bearer ppk_not_a_real_key".parse().unwrap(),
                    );
                    let (status, body) = exchange(&gateway, keyed).await;
                    assert_eq!(status, StatusCode::UNAUTHORIZED, "keyed POST {path}");
                    assert!(
                        body.contains("Valid API key required"),
                        "keyed POST {path}: {body}"
                    );
                }
            }
            shutdown(gateway, owner).await;
        }
    }
}

/// GRE-375 (`T-39`): the desktop LAN listener over real storage. It binds
/// only once a password, a live pairing code or a live paired device session
/// exists; a LAN peer signs in or pairs, then uses HTTP and `/ws/printers`;
/// revoking its session closes its socket at once and leaves other sessions
/// and the desktop runtime running; and MCP answers a LAN peer's valid key.
#[cfg(test)]
mod ticket_t_39_tests {
    use super::tests::{initialize, shutdown};
    use axum::http::StatusCode;
    use pp_gateway::{Gateway, LanError, LanListenerConfig, RustStatus, ServedUi};
    use pp_storage::{Limits, WriterOwner};
    use serde_json::{Value, json};
    use std::{
        sync::{Arc, Mutex},
        time::Duration,
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
    };

    pub(super) const LAN: LanListenerConfig = LanListenerConfig {
        bind_ip: std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
        preferred_port: 0,
    };
    const PAST: &str = "2000-01-01T00:00:00.000Z";
    const FUTURE: &str = "2999-01-01T00:00:00.000Z";

    /// The desktop composition from `start_rust_resources`: product and
    /// status routes sharing one revocation notifier, the desktop LAN
    /// admission, and the stored LAN auth gate.
    pub(super) async fn desktop() -> (Gateway, Arc<Mutex<WriterOwner>>, tempfile::TempDir) {
        desktop_sharing(Default::default()).await
    }

    /// `desktop` with the Share on network flag first-run status reads.
    pub(super) async fn desktop_sharing(
        sharing: crate::sharing::SharingFlag,
    ) -> (Gateway, Arc<Mutex<WriterOwner>>, tempfile::TempDir) {
        let root = pp_testkit::private_temp_dir(None).unwrap();
        let writer = WriterOwner::open(&root.path().join("data"), Limits::default())
            .unwrap()
            .0;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let revocations = pp_api::printer_stream::SessionRevocations::default();
        let cancel_worker = writer
            .job_worker_with_policy(
                crate::rebuild_api::desktop_policy(),
                super::ticket_t_40_tests::admission(),
            )
            .unwrap();
        let status_routes = crate::printer_status::StatusRoutes::new(
            &writer,
            &origin,
            Arc::new(tokio::sync::Notify::new()),
            cancel_worker,
        )
        .unwrap()
        .with_revocations(revocations.clone());
        let lan_auth = super::StoredLanAuthReady::new(&writer).unwrap();
        let hosts = Arc::new(crate::printer_status::StoredMoonrakerHosts::new(
            writer.client(),
        ));
        let owner = Arc::new(Mutex::new(writer));
        let routes = crate::rebuild_api::product_router_with_updates(
            owner.clone(),
            &origin,
            None,
            crate::rebuild_api::RuntimeInputs::detached()
                .with_revocations(revocations)
                .with_sharing(sharing),
        )
        .unwrap();
        let (_, status) = tokio::sync::watch::channel(RustStatus::Ready);
        let gateway = Gateway::start_rust_only(
            listener,
            ServedUi::Replacement(std::sync::Arc::new(std::collections::BTreeMap::from([(
                "index.html".to_owned(),
                std::sync::Arc::from(&b"<!doctype html>"[..]),
            )]))),
            move |watchers| super::for_listener(routes.merge(status_routes.mount(watchers)), None),
            status,
            hosts,
            pp_gateway::SignOut::EndsRuntime,
        )
        .unwrap();
        gateway.set_lan_auth_ready(Arc::new(lan_auth));
        (gateway, owner, root)
    }

    /// A client that reports redirects instead of following them.
    fn client() -> reqwest::Client {
        let redirect = reqwest::redirect::Policy::none();
        reqwest::Client::builder()
            .no_proxy()
            .redirect(redirect)
            .build()
            .unwrap()
    }

    /// One request to `base` with its own Origin, the cookie and JSON body.
    pub(super) async fn send(
        base: &str,
        method: &str,
        path: &str,
        cookie: Option<&str>,
        body: Option<Value>,
    ) -> reqwest::Response {
        let mut request = client()
            .request(method.parse().unwrap(), format!("{base}{path}"))
            .header("origin", base);
        if let Some(cookie) = cookie {
            request = request.header("cookie", cookie);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        request.send().await.unwrap()
    }

    pub(super) fn account(response: &reqwest::Response) -> String {
        let set = response.headers()["set-cookie"].to_str().unwrap();
        pp_testkit::session_cookie(set)
    }

    /// Redeems the launch target on loopback, registers the owner there and
    /// returns `(desktop cookie, desktop + account cookies)`.
    pub(super) async fn owner_session(gateway: &mut Gateway) -> (String, String) {
        let local = gateway.origin().to_owned();
        let launch = gateway.take_launch_target().unwrap().into_url();
        let redeemed = client().get(launch).send().await.unwrap();
        assert_eq!(redeemed.status(), StatusCode::SEE_OTHER);
        let desktop = account(&redeemed);
        let body = json!({"email": "owner@example.com", "password": "password-1234"});
        let registered = send(&local, "POST", "/auth/register", Some(&desktop), Some(body)).await;
        assert_eq!(registered.status(), StatusCode::OK);
        let both = format!("{desktop}; {}", account(&registered));
        (desktop, both)
    }

    pub(super) async fn sign_in(lan: &str) -> String {
        let body = json!({"email": "owner@example.com", "password": "password-1234"});
        let signed = send(lan, "POST", "/auth/login", None, Some(body)).await;
        assert_eq!(signed.status(), StatusCode::OK);
        account(&signed)
    }

    /// Sends a WebSocket upgrade; returns the status line and the socket
    /// after the response head.
    async fn upgrade(base: &str, path: &str, cookie: Option<&str>) -> (String, TcpStream) {
        let host = base.trim_start_matches("http://");
        let mut socket = TcpStream::connect(host).await.unwrap();
        let mut head = format!(
            "GET {path} HTTP/1.1\r\nHost: {host}\r\nOrigin: {base}\r\nConnection: Upgrade\r\n\
             Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n"
        );
        if let Some(cookie) = cookie {
            head.push_str(&format!("Cookie: {cookie}\r\n"));
        }
        socket
            .write_all(format!("{head}\r\n").as_bytes())
            .await
            .unwrap();
        let mut response = Vec::new();
        while !response.ends_with(b"\r\n\r\n") {
            response.push(socket.read_u8().await.unwrap());
        }
        let status = String::from_utf8(response).unwrap();
        (status.lines().next().unwrap().to_owned(), socket)
    }

    pub(super) enum Frame {
        Text(Value),
        Close(u16),
    }

    /// The next server frame, or `None` when nothing arrives within `wait`.
    pub(super) async fn frame(socket: &mut TcpStream, wait: Duration) -> Option<Frame> {
        tokio::time::timeout(wait, async {
            let opcode = socket.read_u8().await.unwrap() & 0x0f;
            let length = match socket.read_u8().await.unwrap() & 0x7f {
                126 => usize::from(socket.read_u16().await.unwrap()),
                127 => usize::try_from(socket.read_u64().await.unwrap()).unwrap(),
                short => usize::from(short),
            };
            let mut payload = vec![0; length];
            socket.read_exact(&mut payload).await.unwrap();
            match opcode {
                1 => Frame::Text(serde_json::from_slice(&payload).unwrap()),
                8 => Frame::Close(u16::from_be_bytes([payload[0], payload[1]])),
                other => panic!("unexpected opcode {other}"),
            }
        })
        .await
        .ok()
    }

    /// Opens `/ws/printers` with `cookie` and reads its snapshot. The stream
    /// opens after the producer's first publish, so a `503` is retried.
    async fn printers(base: &str, cookie: &str) -> TcpStream {
        for _ in 0..50 {
            let (status, mut socket) = upgrade(base, "/ws/printers", Some(cookie)).await;
            if status.contains(" 503 ") {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
            assert!(status.contains(" 101 "), "{status}");
            match frame(&mut socket, Duration::from_secs(5)).await {
                Some(Frame::Text(snapshot)) => assert_eq!(snapshot["type"], "snapshot"),
                _ => panic!("no snapshot"),
            }
            return socket;
        }
        panic!("printer stream never opened");
    }

    async fn closed_with_policy(socket: &mut TcpStream) {
        let started = std::time::Instant::now();
        match frame(socket, Duration::from_secs(2)).await {
            Some(Frame::Close(code)) => assert_eq!(code, 1008),
            _ => panic!("socket still open {:?} after revocation", started.elapsed()),
        }
    }

    async fn still_open(socket: &mut TcpStream) {
        assert!(
            frame(socket, Duration::from_millis(300)).await.is_none(),
            "an unrevoked socket closed"
        );
    }

    #[tokio::test]
    async fn ticket_t_39_lan_enable_needs_a_password_pairing_code_or_paired_device() {
        let (gateway, owner, root) = desktop().await;
        let lan = gateway.lan_control();
        let refused = |result: Result<pp_gateway::LanListenerStatus, LanError>| {
            assert!(matches!(result, Err(LanError::AuthRequired)), "{result:?}");
        };
        refused(lan.enable(LAN).await);
        let db = rusqlite::Connection::open(root.path().join("data/print-partner.db")).unwrap();
        // OAuth-only and blank-password users, spent and expired codes, and an
        // expired paired session give a LAN peer no way in.
        db.execute_batch(&format!(
            "INSERT INTO users(id,display_name,created_at) VALUES('oauth','OAuth','{PAST}');
             INSERT INTO users(id,display_name,password_hash,created_at) VALUES('blank','Blank','  ','{PAST}');
             INSERT INTO pairing_codes(id,user_id,provider,code_digest,created_at,expires_at,consumed_at)
               VALUES('spent','oauth','github','{0}','{PAST}','{FUTURE}','{PAST}'),
                     ('expired','oauth','github','{0}','{PAST}','{PAST}',NULL);
             INSERT INTO sessions(id,user_id,expires_at,provider,paired_at)
               VALUES('old-device','oauth','{PAST}','github','{PAST}');",
            "0".repeat(64)
        ))
        .unwrap();
        refused(lan.enable(LAN).await);
        assert!(!lan.status().enabled);
        // Each of the three ways in is enough by itself: renew the expired
        // code, or the expired paired session, then expire it again.
        for (table, id) in [("pairing_codes", "expired"), ("sessions", "old-device")] {
            let expire = |at: &str| format!("UPDATE {table} SET expires_at='{at}' WHERE id='{id}'");
            let (enable, undo) = (expire(FUTURE), expire(PAST));
            db.execute_batch(&enable).unwrap();
            assert!(lan.enable(LAN).await.unwrap().enabled, "{enable}");
            lan.disable().await.unwrap();
            db.execute_batch(&undo).unwrap();
            refused(lan.enable(LAN).await);
        }
        // The seeded users close registration, so set a password in place.
        db.execute_batch("UPDATE users SET password_hash='scrypt:configured' WHERE id='blank'")
            .unwrap();
        assert!(
            lan.enable(LAN).await.unwrap().enabled,
            "configured password"
        );
        drop(db);
        shutdown(gateway, owner).await;
    }

    #[tokio::test]
    async fn ticket_t_39_lan_peer_signs_in_streams_and_loses_a_revoked_session_at_once() {
        let (mut gateway, owner, _root) = desktop().await;
        let local = gateway.origin().to_owned();
        let (desktop, owner_cookies) = owner_session(&mut gateway).await;
        let address = gateway.lan_control().enable(LAN).await.unwrap().address;
        let lan = format!("http://{}", address.unwrap());
        let shutdown_requested = gateway.shutdown_requested();

        // A 127.0.0.1 peer on the LAN socket earns nothing from its address.
        let plans = send(&lan, "GET", "/api/v1/plans", None, None).await;
        assert_eq!(plans.status(), StatusCode::UNAUTHORIZED);
        let (status, _) = upgrade(&lan, "/ws/printers", None).await;
        assert!(status.contains(" 401 "), "{status}");
        let page = client()
            .get(format!("{lan}/"))
            .header("accept", "text/html")
            .send()
            .await
            .unwrap();
        assert_eq!(page.status(), StatusCode::SEE_OTHER);
        assert_eq!(page.headers()["location"], "/login");
        let bootstrap = send(&lan, "GET", "/__desktop/bootstrap?token=0", None, None).await;
        assert_eq!(bootstrap.status(), StatusCode::FORBIDDEN);
        // A made-up account cookie passes the gateway and fails in storage.
        let forged = send(
            &lan,
            "GET",
            "/api/v1/plans",
            Some("pp_session=forged"),
            None,
        )
        .await;
        assert_eq!(forged.status(), StatusCode::UNAUTHORIZED);

        // Sign in twice over LAN: HTTP and the printer stream work for both.
        let (first, second) = (sign_in(&lan).await, sign_in(&lan).await);
        for cookie in [&first, &second] {
            let plans = send(&lan, "GET", "/api/v1/plans", Some(cookie), None).await;
            assert_eq!(plans.status(), StatusCode::OK);
        }
        let mut first_socket = printers(&lan, &first).await;
        let mut second_socket = printers(&lan, &second).await;

        // Signing out over LAN revokes only that session, at once.
        let out = send(&lan, "POST", "/auth/logout", Some(&first), None).await;
        assert_eq!(out.status(), StatusCode::OK);
        closed_with_policy(&mut first_socket).await;
        still_open(&mut second_socket).await;
        let plans = send(&lan, "GET", "/api/v1/plans", Some(&first), None).await;
        assert_eq!(plans.status(), StatusCode::UNAUTHORIZED);
        let (status, _) = upgrade(&lan, "/ws/printers", Some(&first)).await;
        assert!(status.contains(" 401 "), "{status}");
        let plans = send(&lan, "GET", "/api/v1/plans", Some(&second), None).await;
        assert_eq!(plans.status(), StatusCode::OK);
        assert!(
            tokio::time::timeout(Duration::from_millis(100), shutdown_requested.wait())
                .await
                .is_err(),
            "LAN sign-out keeps the desktop runtime"
        );
        let runtime = send(&local, "GET", "/__runtime", Some(&desktop), None).await;
        assert_eq!(runtime.status(), StatusCode::OK, "desktop session kept");
        let plans = send(&local, "GET", "/api/v1/plans", Some(&owner_cookies), None).await;
        assert_eq!(plans.status(), StatusCode::OK, "owner session kept");

        // Pair a device over LAN, then revoke it from Settings -> Devices.
        let created = send(
            &local,
            "POST",
            "/auth/pairing-codes",
            Some(&owner_cookies),
            None,
        )
        .await;
        assert_eq!(created.status(), StatusCode::CREATED);
        let code = created.json::<Value>().await.unwrap()["code"].clone();
        let body = json!({"code": code, "device_name": "Tablet"});
        let paired = send(&lan, "POST", "/auth/pairing-codes/redeem", None, Some(body)).await;
        assert_eq!(paired.status(), StatusCode::OK);
        let device = account(&paired);
        let id = paired.json::<Value>().await.unwrap()["device"]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let plans = send(&lan, "GET", "/api/v1/plans", Some(&device), None).await;
        assert_eq!(plans.status(), StatusCode::OK);
        let mut device_socket = printers(&lan, &device).await;
        let path = format!("/settings/devices/{id}");
        let revoked = send(&local, "DELETE", &path, Some(&owner_cookies), None).await;
        assert_eq!(revoked.status(), StatusCode::OK);
        closed_with_policy(&mut device_socket).await;
        still_open(&mut second_socket).await;
        let plans = send(&lan, "GET", "/api/v1/plans", Some(&device), None).await;
        assert_eq!(plans.status(), StatusCode::UNAUTHORIZED);
        let (status, _) = upgrade(&lan, "/ws/printers", Some(&device)).await;
        assert!(status.contains(" 401 "), "{status}");
        drop((first_socket, second_socket, device_socket));
        shutdown(gateway, owner).await;
    }

    #[tokio::test]
    async fn ticket_t_39_desktop_lan_mcp_answers_a_valid_key() {
        let (mut gateway, owner, _root) = desktop().await;
        let local = gateway.origin().to_owned();
        let (_, owner_cookies) = owner_session(&mut gateway).await;
        let created = send(
            &local,
            "POST",
            "/settings/api-keys",
            Some(&owner_cookies),
            Some(json!({})),
        )
        .await;
        assert_eq!(created.status(), StatusCode::CREATED);
        let key = created.json::<Value>().await.unwrap()["key"]
            .as_str()
            .unwrap()
            .to_owned();
        let address = gateway.lan_control().enable(LAN).await.unwrap().address;
        let lan = format!("http://{}", address.unwrap());
        let session = sign_in(&lan).await;
        let bearer = format!("Bearer {key}");
        for path in ["/mcp", "/api/v1/mcp"] {
            let keyed = ("authorization", bearer.as_str());
            let (origin, cookie) = (("origin", lan.as_str()), ("cookie", session.as_str()));
            let wrong = ("authorization", "Bearer ppk_not_a_real_key");
            for (headers, expected) in [
                (vec![keyed], StatusCode::OK),
                (
                    vec![("x-print-partner-api-key", key.as_str())],
                    StatusCode::OK,
                ),
                (vec![keyed, origin], StatusCode::OK),
                (vec![origin], StatusCode::UNAUTHORIZED),
                (vec![wrong], StatusCode::UNAUTHORIZED),
                (vec![origin, cookie], StatusCode::UNAUTHORIZED),
                (vec![cookie], StatusCode::FORBIDDEN),
            ] {
                let mut request = client()
                    .post(format!("{lan}{path}"))
                    .header("content-type", "application/json")
                    .header("accept", "application/json, text/event-stream")
                    .body(initialize().to_string());
                for (name, value) in &headers {
                    request = request.header(*name, *value);
                }
                let response = request.send().await.unwrap();
                assert_eq!(response.status(), expected, "{path} {headers:?}");
                assert_eq!(
                    response.headers().contains_key("mcp-session-id"),
                    expected == StatusCode::OK,
                    "{path} {headers:?}"
                );
            }
        }
        shutdown(gateway, owner).await;
    }
}

/// GRE-376 (`T-40`): `/ws/jobs/{id}` over the desktop LAN listener and real
/// storage. A tablet reconnects to a fresh snapshot and keeps terminal
/// outcomes; the per-IP cap answers `429`; and rebinding, spoofed, cross-site
/// and revoked upgrades fail with an HTTP status before `subscribe`.
#[cfg(test)]
mod ticket_t_40_tests {
    use super::tests::shutdown;
    use super::ticket_t_39_tests::{
        Frame, LAN, account, desktop, frame, owner_session, send, sign_in,
    };
    use axum::http::StatusCode;
    use pp_storage::{
        auth::Secret,
        jobs::{
            AtomicJobClient, CompletedResult, Credential, JobKind, Outcome, Payload,
            ServerWorkerClient, SourceUpdatesResult, UserOperation, WorkerAdmission,
            WorkerOperation,
        },
    };
    use serde_json::{Value, json};
    use std::{sync::atomic::AtomicBool, time::Duration};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
    };

    const WAIT: Duration = Duration::from_secs(5);

    /// Shared by the status routes' cancel worker and source-update claims.
    pub(super) fn admission() -> WorkerAdmission {
        WorkerAdmission {
            kinds: vec![
                (JobKind::CheckSourceUpdates, 1),
                (JobKind::PrinterCancel, 1),
            ],
            total: 2,
            per_resource: 1,
            lease_seconds: 60,
        }
    }

    fn jobs(
        owner: &std::sync::Mutex<pp_storage::WriterOwner>,
    ) -> (AtomicJobClient, ServerWorkerClient) {
        let owner = owner.lock().unwrap();
        let policy = crate::rebuild_api::desktop_policy();
        let worker = owner.job_worker_with_policy(policy, admission()).unwrap();
        (owner.jobs(policy).unwrap(), worker)
    }

    fn submit(client: &AtomicJobClient, cookie: &str, operation: UserOperation) -> Outcome {
        let token = cookie.strip_prefix("pp_session=").unwrap().to_owned();
        let credential = Credential::Session(Secret::new(token));
        client
            .submit(credential, operation, &AtomicBool::new(false), WAIT)
            .unwrap()
            .receive()
            .unwrap()
    }

    fn enqueue(client: &AtomicJobClient, cookie: &str, key: &str) -> String {
        let operation = UserOperation::Enqueue {
            key: key.into(),
            payload_version: 1,
            payload: Payload::CheckSourceUpdates {},
        };
        match submit(client, cookie, operation) {
            Outcome::Job(job, _) => job.job_id,
            _ => panic!("enqueued job expected"),
        }
    }

    fn finished() -> WorkerOperation {
        WorkerOperation::FinishPublic {
            artifact: None,
            result: Box::new(CompletedResult::SourceUpdates(SourceUpdatesResult {
                checked: vec![],
                skipped: vec![],
                updates_available: 0,
                checked_count: 0,
            })),
        }
    }

    /// A WebSocket upgrade to `base`: same-origin by default, with each of
    /// `replace` taking the place of the header of that name. Returns the
    /// status line and the socket after the response head.
    async fn upgrade(base: &str, path: &str, replace: &[(&str, &str)]) -> (String, TcpStream) {
        let address = base.trim_start_matches("http://");
        let mut headers = vec![("host", address), ("origin", base)];
        headers.retain(|(name, _)| replace.iter().all(|(set, _)| set != name));
        headers.extend_from_slice(replace);
        let mut head = format!(
            "GET {path} HTTP/1.1\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
             Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n"
        );
        for (name, value) in headers.iter().filter(|(_, value)| !value.is_empty()) {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        let mut socket = TcpStream::connect(address).await.unwrap();
        socket
            .write_all(format!("{head}\r\n").as_bytes())
            .await
            .unwrap();
        let mut response = Vec::new();
        while !response.ends_with(b"\r\n\r\n") {
            response.push(socket.read_u8().await.unwrap());
        }
        let status = String::from_utf8(response).unwrap();
        (status.lines().next().unwrap().to_owned(), socket)
    }

    /// Opens `/ws/jobs/{job}` with `cookie` and returns its first snapshot.
    async fn open(base: &str, job: &str, cookie: &str) -> (Value, TcpStream) {
        let path = format!("/ws/jobs/{job}");
        let (status, mut socket) = upgrade(base, &path, &[("cookie", cookie)]).await;
        assert!(status.contains(" 101 "), "{path}: {status}");
        match frame(&mut socket, WAIT).await {
            Some(Frame::Text(snapshot)) => {
                assert_eq!(snapshot["job_id"], job);
                (snapshot, socket)
            }
            _ => panic!("no snapshot on {path}"),
        }
    }

    /// Reopens until the per-IP cap has a place again.
    async fn open_when_free(base: &str, job: &str, cookie: &str) -> TcpStream {
        let path = format!("/ws/jobs/{job}");
        for _ in 0..100 {
            let (status, socket) = upgrade(base, &path, &[("cookie", cookie)]).await;
            if status.contains(" 101 ") {
                return socket;
            }
            assert!(status.contains(" 429 "), "{status}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("no WebSocket place came back for {path}");
    }

    async fn closes_with(socket: &mut TcpStream, code: u16) {
        match frame(socket, WAIT).await {
            Some(Frame::Close(closed)) => assert_eq!(closed, code),
            _ => panic!("expected close {code}"),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ticket_t_40_lan_tablet_reconnects_and_keeps_terminal_outcomes() {
        let (mut gateway, owner, _root) = desktop().await;
        owner_session(&mut gateway).await;
        let address = gateway.lan_control().enable(LAN).await.unwrap().address;
        let lan = format!("http://{}", address.unwrap());
        let tablet = sign_in(&lan).await;
        let (client, worker) = jobs(&owner);

        // Connect, then drop the socket while the job starts and moves.
        let job = enqueue(&client, &tablet, "t40-done");
        let (snapshot, socket) = open(&lan, &job, &tablet).await;
        assert_eq!(snapshot["status"], "pending");
        drop(socket);
        let mut lease = worker.claim().unwrap().unwrap().lease;
        worker
            .update(&mut lease, WorkerOperation::Progress(40))
            .unwrap();
        let (snapshot, mut socket) = open(&lan, &job, &tablet).await;
        assert_eq!(snapshot["status"], "running");
        assert_eq!(snapshot["progress"], 40);
        assert!(
            frame(&mut socket, Duration::from_millis(200))
                .await
                .is_none()
        );
        drop(socket);
        worker.update(&mut lease, finished()).unwrap();

        // A failed job and a cancelled one end while nobody listens.
        let failed = enqueue(&client, &tablet, "t40-error");
        let mut lease = worker.claim().unwrap().unwrap().lease;
        worker.update(&mut lease, WorkerOperation::Fail).unwrap();
        let cancelled = enqueue(&client, &tablet, "t40-cancel");
        let cancel = UserOperation::Cancel {
            job_id: cancelled.clone(),
        };
        submit(&client, &tablet, cancel);

        // Each reconnect gets the retained terminal snapshot, then 1000.
        for _ in 0..2 {
            for (job, status) in [
                (&job, "done"),
                (&failed, "error"),
                (&cancelled, "cancelled"),
            ] {
                let (snapshot, mut socket) = open(&lan, job, &tablet).await;
                assert_eq!(snapshot["status"], status, "{job}");
                closes_with(&mut socket, 1000).await;
            }
        }
        let detail = send(
            &lan,
            "GET",
            &format!("/api/v1/jobs/{job}"),
            Some(&tablet),
            None,
        )
        .await;
        assert_eq!(detail.status(), StatusCode::OK);
        assert_eq!(detail.json::<Value>().await.unwrap()["status"], "done");
        shutdown(gateway, owner).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ticket_t_40_lan_job_socket_cap_rebinding_and_revocation_fail_before_subscribe() {
        let (mut gateway, owner, _root) = desktop().await;
        let local = gateway.origin().to_owned();
        let (_, owner_cookies) = owner_session(&mut gateway).await;
        gateway.set_max_ws_per_ip(2).unwrap();
        let address = gateway.lan_control().enable(LAN).await.unwrap().address;
        let lan = format!("http://{}", address.unwrap());
        let port = address.unwrap().port();
        let tablet = sign_in(&lan).await;
        let (client, _worker) = jobs(&owner);
        let job = enqueue(&client, &tablet, "t40-cap");
        let path = format!("/ws/jobs/{job}");

        // Rebinding, spoofed and cross-site upgrades answer before upgrade.
        let rebound = format!("attacker.example:{port}");
        let rebound_origin = format!("http://{rebound}");
        let named = format!("localhost:{port}");
        let named_origin = format!("http://{named}");
        let cookie = ("cookie", tablet.as_str());
        for (replace, expected) in [
            (vec![("origin", "http://attacker.example")], " 403 "),
            (vec![("origin", "")], " 403 "),
            (
                vec![("host", &rebound), ("origin", &rebound_origin)],
                " 403 ",
            ),
            (vec![("host", &named), ("origin", &named_origin)], " 403 "),
            (vec![("forwarded", "for=192.0.2.9;proto=https")], " 403 "),
            (vec![("x-forwarded-for", "192.0.2.9")], " 403 "),
            (vec![("x-forwarded-host", &rebound)], " 403 "),
            (vec![("x-forwarded-proto", "https")], " 403 "),
            (vec![("sec-fetch-site", "cross-site")], " 403 "),
            (vec![], " 401 "),
            (vec![("cookie", "pp_session=forged")], " 401 "),
        ] {
            let mut headers = replace.clone();
            if !headers.iter().any(|(name, _)| *name == "cookie") && !replace.is_empty() {
                headers.push(cookie);
            }
            let (status, _) = upgrade(&lan, &path, &headers).await;
            assert!(status.contains(expected), "{replace:?}: {status}");
        }

        // Two sockets fill the address's places; the third gets 429.
        let (_, first) = open(&lan, &job, &tablet).await;
        let (_, mut second) = open(&lan, &job, &tablet).await;
        let (status, _) = upgrade(&lan, &path, &[cookie]).await;
        assert!(status.contains(" 429 "), "{status}");
        drop(first);
        let mut third = open_when_free(&lan, &job, &tablet).await;

        // Sign-out over LAN closes the tablet's sockets 1008, frees their
        // places, and its cookie is refused before upgrade.
        let out = send(&lan, "POST", "/auth/logout", Some(&tablet), None).await;
        assert_eq!(out.status(), StatusCode::OK);
        for socket in [&mut second, &mut third] {
            let mut closed = None;
            while let Some(next) = frame(socket, WAIT).await {
                if let Frame::Close(code) = next {
                    closed = Some(code);
                    break;
                }
            }
            assert_eq!(closed, Some(1008));
        }
        drop((second, third));
        let (status, _) = upgrade(&lan, &path, &[cookie]).await;
        assert!(status.contains(" 401 "), "signed out: {status}");

        // A paired device reads the same job until Settings -> Devices
        // revokes it.
        let created = send(
            &local,
            "POST",
            "/auth/pairing-codes",
            Some(&owner_cookies),
            None,
        )
        .await;
        assert_eq!(created.status(), StatusCode::CREATED);
        let code = created.json::<Value>().await.unwrap()["code"].clone();
        let body = json!({"code": code, "device_name": "Tablet"});
        let paired = send(&lan, "POST", "/auth/pairing-codes/redeem", None, Some(body)).await;
        assert_eq!(paired.status(), StatusCode::OK);
        let device = account(&paired);
        let id = paired.json::<Value>().await.unwrap()["device"]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let mut socket = open_when_free(&lan, &job, &device).await;
        let revoke = format!("/settings/devices/{id}");
        let revoked = send(&local, "DELETE", &revoke, Some(&owner_cookies), None).await;
        assert_eq!(revoked.status(), StatusCode::OK);
        let mut closed = None;
        while let Some(next) = frame(&mut socket, WAIT).await {
            if let Frame::Close(code) = next {
                closed = Some(code);
                break;
            }
        }
        assert_eq!(closed, Some(1008), "revoked device socket");
        drop(socket);
        let (status, _) = upgrade(&lan, &path, &[("cookie", device.as_str())]).await;
        assert!(status.contains(" 401 "), "revoked device: {status}");
        shutdown(gateway, owner).await;
    }
}

/// GRE-379 (`T-43`): the LAN self-test over real storage and the desktop
/// gateway. Port fallback's actual address and port reach the report and the
/// macOS firewall guidance, and `127.0.0.1:<port>/health` answering `200`
/// never makes the LAN `Reachable`.
#[cfg(test)]
mod ticket_t_43_tests {
    use super::tests::shutdown;
    use super::ticket_t_39_tests::{desktop, owner_session};
    use pp_gateway::{
        LanListenerConfig, LanProbeFuture, LanSelfTestFailure, LanSelfTestOutcome,
        LanSelfTestProbe, LanSelfTestStage, SystemLanProbe,
    };
    use std::{
        io,
        net::{IpAddr, Ipv4Addr, SocketAddr},
        sync::{Arc, Mutex},
    };

    const LAN_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 20));
    const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
    const WILDCARD: IpAddr = IpAddr::V4(Ipv4Addr::UNSPECIFIED);

    /// Routes to `route`, and answers `get_health` by sending the real
    /// request to `forward`, which stands in for the LAN path to this host.
    struct Probe {
        route: Option<IpAddr>,
        forward: SocketAddr,
        asked: Arc<Mutex<Vec<SocketAddr>>>,
    }

    impl Probe {
        fn new(route: Option<IpAddr>, forward: SocketAddr) -> Self {
            Self {
                route,
                forward,
                asked: Arc::default(),
            }
        }
    }

    impl LanSelfTestProbe for Probe {
        fn route(&self, _bind_ip: IpAddr) -> io::Result<IpAddr> {
            self.route
                .ok_or_else(|| io::ErrorKind::NetworkUnreachable.into())
        }

        fn resolve_host<'a>(&'a self, host: &'a str) -> LanProbeFuture<'a, Vec<IpAddr>> {
            unreachable!("no hostname is given: {host}")
        }

        fn get_health(&self, target: SocketAddr) -> LanProbeFuture<'_, u16> {
            self.asked.lock().unwrap().push(target);
            SystemLanProbe.get_health(self.forward)
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ticket_t_43_self_test_reports_actual_fallback_port_and_ignores_localhost_health() {
        let (mut gateway, owner, _root) = desktop().await;
        owner_session(&mut gateway).await;
        let lan = gateway.lan_control();

        // A loopback-only listener fails at Bind although /health answers.
        let loopback = LanListenerConfig {
            bind_ip: LOOPBACK,
            preferred_port: 0,
        };
        let status = lan.enable(loopback).await.unwrap();
        let local = SocketAddr::new(LOOPBACK, status.actual_port.unwrap());
        assert_eq!(SystemLanProbe.get_health(local).await.unwrap(), 200);
        let report = lan
            .self_test_with(Probe::new(Some(LAN_IP), local), None)
            .await;
        let failure = report.failure().map(|(stage, _)| stage);
        assert_eq!(failure, Some(LanSelfTestStage::Bind), "{report:?}");
        lan.disable().await.unwrap();

        // Hold the preferred port so the wildcard listener falls back.
        let taken = std::net::TcpListener::bind((WILDCARD, 0)).unwrap();
        let preferred = taken.local_addr().unwrap().port();
        let wildcard = LanListenerConfig {
            bind_ip: WILDCARD,
            preferred_port: preferred,
        };
        let status = lan.enable(wildcard).await.unwrap();
        assert!(status.fallback_used, "{status:?}");
        let port = status.actual_port.unwrap();
        assert_ne!(port, preferred);
        let local = SocketAddr::new(LOOPBACK, port);
        let target = SocketAddr::new(LAN_IP, port);
        assert_eq!(SystemLanProbe.get_health(local).await.unwrap(), 200);

        // Localhost answers 200 throughout; none of these is Reachable.
        let no_route = lan.self_test_with(Probe::new(None, local), None).await;
        let failure = no_route.failure().map(|(stage, _)| stage);
        assert_eq!(failure, Some(LanSelfTestStage::Route), "{no_route:?}");
        let closed = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let unreachable = Probe::new(Some(LAN_IP), closed);
        let asked = unreachable.asked.clone();
        let report = lan.self_test_with(unreachable, None).await;
        assert_eq!(
            report.failure(),
            Some((
                LanSelfTestStage::Reachability,
                &LanSelfTestFailure::Refused { target }
            ))
        );
        assert_eq!(*asked.lock().unwrap(), vec![target]);
        assert!(!no_route.is_reachable() && !report.is_reachable());

        // The failure's guidance names the actual address and fallback port.
        let guidance = report.guidance.as_ref().unwrap();
        assert_eq!(report.lan_address, Some(target));
        assert_eq!(report.listener, status);
        assert_eq!((guidance.lan_address, guidance.actual_port), (LAN_IP, port));
        assert_eq!(guidance.requested_port, Some(preferred));
        assert!(guidance.fallback_used);
        assert_eq!(guidance.url, format!("http://{target}"));
        let json = serde_json::to_string(&report).unwrap();
        assert!(!json.contains("127.0.0.1"), "{json}");
        assert!(!json.contains(&format!("{LAN_IP}:{preferred}")), "{json}");

        // The desktop product's /health over the LAN listener: Reachable.
        let healthy = Probe::new(Some(LAN_IP), local);
        let asked = healthy.asked.clone();
        let report = lan.self_test_with(healthy, None).await;
        assert_eq!(
            report.outcome,
            LanSelfTestOutcome::Reachable {
                url: format!("http://{target}")
            }
        );
        assert_eq!(*asked.lock().unwrap(), vec![target]);
        assert_eq!(report.guidance.unwrap().actual_port, port);
        drop(taken);
        shutdown(gateway, owner).await;
    }
}
