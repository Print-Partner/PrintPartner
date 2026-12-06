//! GRE-1334 (T-16): Rust MCP needs a valid Settings API key for every trust
//! class, on `/mcp` and `/api/v1/mcp`, as `ticket-t-16-mcp-keys.test.ts` proves
//! for Node.
//!
//! - desktop: the default loopback listener and the desktop gateway's own
//!   `127.0.0.1` peer.
//! - loopback: another process on the same computer, from `127.0.0.1` or `::1`.
//! - LAN: the explicit `0.0.0.0` listener and private-network peers, IPv4 and
//!   IPv6.
//!
//! No class reaches the MCP transport without a key, including on a fresh
//! installation with no keys at all: there is no loopback-bind exemption.

use super::tests::{
    desktop_cookie, exchange, gateway, initialize, mcp_from, request_from, shutdown,
};
use axum::{body::Body, http::StatusCode};
use pp_gateway::Gateway;
use std::net::SocketAddr;

const PATHS: [&str; 2] = ["/mcp", "/api/v1/mcp"];
const LAN_HOST: &str = "192.0.2.20:8080";
const LAN_ORIGIN: &str = "http://192.0.2.20:8080";
const LAN_PEERS: [&str; 3] = [
    "192.168.1.20:40000",
    "192.0.2.10:40001",
    "[2001:db8::10]:40002",
];
const BOGUS: &str = "Bearer ppk_0000000000000000000000000000000000000000";

struct TrustClass {
    name: &'static str,
    listen: Option<SocketAddr>,
    peers: &'static [&'static str],
}

/// The listener's own Host and Origin for this class.
struct Site {
    host: String,
    origin: String,
}

struct Key {
    id: String,
    secret: String,
}

impl Key {
    fn bearer(&self) -> String {
        format!("Bearer {}", self.secret)
    }
    /// The two headers an MCP client may carry the key in.
    fn headers(&self) -> [(&'static str, String); 2] {
        [
            ("authorization", self.bearer()),
            ("x-print-partner-api-key", self.secret.clone()),
        ]
    }
}

fn rpc(id: u64, method: &str, params: serde_json::Value) -> serde_json::Value {
    serde_json::json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

fn list_tools() -> serde_json::Value {
    serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
}

/// Asserts a refusal: the expected status, no session, and no MCP answer.
fn refused(
    (status, session, answer): (StatusCode, Option<String>, serde_json::Value),
    expected: StatusCode,
    label: &str,
) {
    assert_eq!(status, expected, "{label}: {answer}");
    assert!(session.is_none(), "{label}: issued a session");
    assert!(
        !answer.to_string().contains("protocolVersion"),
        "{label}: {answer}"
    );
}

fn post_json(
    peer: &str,
    site: &Site,
    path: &str,
    cookies: &str,
    body: serde_json::Value,
) -> axum::http::Request<Body> {
    let mut request = request_from(
        peer,
        ("POST", path, &site.host),
        &site.origin,
        Some(cookies),
    );
    *request.body_mut() = Body::from(body.to_string());
    request
        .headers_mut()
        .insert("content-type", "application/json".parse().unwrap());
    request
}

/// Registers the owner from `peer` and returns the desktop and account cookies.
async fn sign_in(gateway: &mut Gateway, peer: &str, site: &Site) -> String {
    let desktop = desktop_cookie(gateway, &site.host, &site.origin).await;
    let account = serde_json::json!({"email": "owner@example.com", "password": "password-1234"});
    let registered = gateway
        .respond(post_json(peer, site, "/auth/register", &desktop, account))
        .await;
    assert_eq!(registered.status(), StatusCode::OK);
    let session = pp_testkit::session_cookie(registered.headers()["set-cookie"].to_str().unwrap());
    drop(registered);
    format!("{desktop}; {session}")
}

async fn create_key(gateway: &Gateway, peer: &str, site: &Site, cookies: &str) -> Key {
    let request = post_json(
        peer,
        site,
        "/settings/api-keys",
        cookies,
        serde_json::json!({}),
    );
    let (status, created) = exchange(gateway, request).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let created: serde_json::Value = serde_json::from_str(&created).unwrap();
    let secret = created["key"].as_str().unwrap().to_owned();
    assert!(secret.starts_with("ppk_"), "a Settings key");
    Key {
        id: created["id"].as_str().unwrap().to_owned(),
        secret,
    }
}

/// A fresh installation has no Settings keys and no account. Nothing gets in.
async fn fresh_installation_refuses_everything(gateway: &Gateway, class: &TrustClass, site: &Site) {
    for peer in class.peers {
        for path in PATHS {
            let same_origin = ("origin", site.origin.as_str());
            for (case, method, headers, expected) in [
                (
                    "no key, same Origin",
                    "POST",
                    vec![same_origin],
                    StatusCode::UNAUTHORIZED,
                ),
                ("no key, no Origin", "POST", vec![], StatusCode::FORBIDDEN),
                ("no key, DELETE", "DELETE", vec![], StatusCode::FORBIDDEN),
                (
                    "no key, GET stream",
                    "GET",
                    vec![],
                    StatusCode::UNAUTHORIZED,
                ),
                (
                    "bogus key",
                    "POST",
                    vec![("authorization", BOGUS)],
                    StatusCode::UNAUTHORIZED,
                ),
                (
                    "bogus custom key",
                    "POST",
                    vec![("x-print-partner-api-key", &BOGUS[7..])],
                    StatusCode::UNAUTHORIZED,
                ),
            ] {
                let target = (method, path, site.host.as_str());
                let label = format!("{} {peer} {path} fresh {case}", class.name);
                refused(
                    mcp_from(gateway, peer, target, &headers, &initialize()).await,
                    expected,
                    &label,
                );
            }
        }
    }
}

/// Opens a session with `key` in `header` and drives it through a tool call.
async fn session_works(
    gateway: &Gateway,
    peer: &str,
    (path, host): (&str, &str),
    header: (&str, &str),
    label: &str,
) -> String {
    let target = ("POST", path, host);
    let (status, session, answer) = mcp_from(gateway, peer, target, &[header], &initialize()).await;
    assert_eq!(status, StatusCode::OK, "{label}: {answer}");
    assert!(
        answer["result"]["serverInfo"].is_object(),
        "{label}: {answer}"
    );
    let session = session.unwrap_or_else(|| panic!("{label}: no MCP session"));
    let headers = [
        header,
        ("mcp-session-id", session.as_str()),
        ("mcp-protocol-version", "2025-06-18"),
    ];
    let notified = serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
    let (status, _, _) = mcp_from(gateway, peer, target, &headers, &notified).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{label}");
    let (status, _, answer) = mcp_from(gateway, peer, target, &headers, &list_tools()).await;
    assert_eq!(status, StatusCode::OK, "{label}: {answer}");
    let tools = answer["result"]["tools"].as_array().unwrap();
    assert!(
        tools.iter().any(|tool| tool["name"] == "list_plans"),
        "{label}"
    );
    let call = rpc(
        3,
        "tools/call",
        serde_json::json!({"name": "list_plans", "arguments": {}}),
    );
    let (status, _, answer) = mcp_from(gateway, peer, target, &headers, &call).await;
    assert_eq!(status, StatusCode::OK, "{label}: {answer}");
    assert_ne!(answer["result"]["isError"], true, "{label}: {answer}");
    assert!(
        answer["result"]["content"][0]["text"].is_string(),
        "{label}: {answer}"
    );
    session
}

async fn contract(class: TrustClass) {
    let (mut gateway, owner, _root) = gateway(class.listen).await;
    let site = if class.listen.is_some() {
        Site {
            host: LAN_HOST.into(),
            origin: LAN_ORIGIN.into(),
        }
    } else {
        let origin = gateway.origin().to_owned();
        Site {
            host: origin.trim_start_matches("http://").into(),
            origin,
        }
    };
    let host = site.host.as_str();
    let owner_peer = class.peers[0];

    fresh_installation_refuses_everything(&gateway, &class, &site).await;

    let cookies = sign_in(&mut gateway, owner_peer, &site).await;
    let first = create_key(&gateway, owner_peer, &site, &cookies).await;
    let second = create_key(&gateway, owner_peer, &site, &cookies).await;
    let first_bearer = first.bearer();
    let keyed = ("authorization", first_bearer.as_str());

    for peer in class.peers {
        for path in PATHS {
            let label = format!("{} {peer} {path}", class.name);
            let target = ("POST", path, host);
            // Neither cookie is an MCP key.
            let cookie_only = [("origin", site.origin.as_str()), ("cookie", &cookies)];
            refused(
                mcp_from(&gateway, peer, target, &cookie_only, &initialize()).await,
                StatusCode::UNAUTHORIZED,
                &format!("{label} cookies only"),
            );
            // A valid key does not excuse a spoofed authority.
            let dns_status = if class.listen.is_none() {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::FORBIDDEN
            };
            for (case, host, headers, expected) in [
                (
                    "foreign Origin",
                    host,
                    vec![keyed, ("origin", "http://192.0.2.21:8080")],
                    StatusCode::FORBIDDEN,
                ),
                (
                    "forwarded",
                    host,
                    vec![keyed, ("x-forwarded-host", host)],
                    StatusCode::FORBIDDEN,
                ),
                ("DNS Host", "attacker.example:8080", vec![keyed], dns_status),
            ] {
                refused(
                    mcp_from(
                        &gateway,
                        peer,
                        ("POST", path, host),
                        &headers,
                        &initialize(),
                    )
                    .await,
                    expected,
                    &format!("{label} key, {case}"),
                );
            }
            for (name, value) in first.headers() {
                let label = format!("{label} {name}");
                let session =
                    session_works(&gateway, peer, (path, host), (name, &value), &label).await;
                // The session belongs to the key that opened it.
                let stolen = [
                    ("authorization", second.bearer()),
                    ("mcp-session-id", session),
                    ("mcp-protocol-version", "2025-06-18".into()),
                ];
                let stolen: Vec<_> = stolen.iter().map(|(n, v)| (*n, v.as_str())).collect();
                let (status, _, answer) =
                    mcp_from(&gateway, peer, target, &stolen, &list_tools()).await;
                assert_eq!(
                    status,
                    StatusCode::NOT_FOUND,
                    "{label} second key: {answer}"
                );
            }
        }
    }

    // Sharing is off by default: the loopback listener refuses LAN peers, key or not.
    if class.listen.is_none() {
        for peer in LAN_PEERS {
            for path in PATHS {
                let (status, session, answer) = mcp_from(
                    &gateway,
                    peer,
                    ("POST", path, host),
                    &[keyed],
                    &initialize(),
                )
                .await;
                let label = format!("{} LAN {peer} {path}", class.name);
                assert_eq!(status, StatusCode::FORBIDDEN, "{label}: {answer}");
                assert_eq!(answer["detail"], "Loopback transport required", "{label}");
                assert!(session.is_none(), "{label}");
            }
        }
    }

    // Revocation takes effect on the next request, even inside an open session.
    let open = session_works(&gateway, owner_peer, (PATHS[0], host), keyed, class.name).await;
    let revoke = request_from(
        owner_peer,
        ("DELETE", &format!("/settings/api-keys/{}", first.id), host),
        &site.origin,
        Some(&cookies),
    );
    let (status, body) = exchange(&gateway, revoke).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for peer in class.peers {
        for path in PATHS {
            let label = format!("{} {peer} {path} revoked", class.name);
            for (name, value) in first.headers() {
                refused(
                    mcp_from(
                        &gateway,
                        peer,
                        ("POST", path, host),
                        &[(name, &value)],
                        &initialize(),
                    )
                    .await,
                    StatusCode::UNAUTHORIZED,
                    &format!("{label} {name}"),
                );
            }
            let in_session = [keyed, ("mcp-session-id", open.as_str())];
            refused(
                mcp_from(
                    &gateway,
                    peer,
                    ("POST", path, host),
                    &in_session,
                    &list_tools(),
                )
                .await,
                StatusCode::UNAUTHORIZED,
                &format!("{label} open session"),
            );
            // The other key is untouched.
            let second_bearer = second.bearer();
            session_works(
                &gateway,
                peer,
                (path, host),
                ("authorization", &second_bearer),
                &format!("{label} second key"),
            )
            .await;
        }
    }
    shutdown(gateway, owner).await;
}

#[tokio::test]
async fn ticket_t_16_mcp_trust_classes_desktop() {
    contract(TrustClass {
        name: "desktop",
        listen: None,
        peers: &["127.0.0.1:50000"],
    })
    .await;
}

#[tokio::test]
async fn ticket_t_16_mcp_trust_classes_loopback() {
    contract(TrustClass {
        name: "loopback",
        listen: None,
        peers: &["127.0.0.1:50001", "[::1]:50002"],
    })
    .await;
}

#[tokio::test]
async fn ticket_t_16_mcp_trust_classes_lan() {
    contract(TrustClass {
        name: "LAN",
        listen: Some("0.0.0.0:0".parse().unwrap()),
        peers: &LAN_PEERS,
    })
    .await;
}
