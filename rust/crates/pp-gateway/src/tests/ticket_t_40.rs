//! GRE-376 (`T-40`): a network peer holds at most `DEFAULT_MAX_WS_PER_IP`
//! upgraded WebSockets, keyed on its TCP address; the next upgrade gets `429`
//! before the product route runs, and a closed or refused upgrade frees its
//! place. Rebinding, spoofed and cross-site upgrades fail before the cap and
//! the product route. `pp-core`'s `network::ticket_t_40_tests` run
//! `/ws/jobs/{id}` over real storage.
use crate::{
    DEFAULT_MAX_WS_PER_IP, Gateway, HostReadError, LanAuthCheckError, LanAuthReady,
    LanListenerConfig, MoonrakerHost, MoonrakerHosts, RustOnlyMode, RustStatus, ServedUi, SignOut,
};
use axum::{
    body::Body,
    extract::{
        ConnectInfo, State,
        ws::{Message, WebSocketUpgrade, rejection::WebSocketUpgradeRejection},
    },
    http::{Request, Response, StatusCode},
    response::IntoResponse,
    routing::get,
};
use http_body_util::BodyExt;
use std::{
    future::Future,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

const KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";

struct NoHosts;
impl MoonrakerHosts for NoHosts {
    fn read(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<MoonrakerHost>, HostReadError>> + Send>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

struct Ready;
impl LanAuthReady for Ready {
    fn ready(&self) -> Pin<Box<dyn Future<Output = Result<bool, LanAuthCheckError>> + Send>> {
        Box::pin(async { Ok(true) })
    }
}

/// `/ws/live` holds a real socket until the client closes it, or answers a
/// bare `101` in process, where no transport exists. `/ws/refuse` refuses
/// the upgrade. Both count their calls.
async fn live(
    State(calls): State<Arc<AtomicUsize>>,
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response<Body> {
    calls.fetch_add(1, Ordering::SeqCst);
    match ws {
        Ok(ws) => ws.on_upgrade(|mut socket| async move {
            while let Some(Ok(message)) = socket.recv().await {
                if matches!(message, Message::Close(_)) {
                    break;
                }
            }
        }),
        Err(_) => StatusCode::SWITCHING_PROTOCOLS.into_response(),
    }
}

async fn refuse(State(calls): State<Arc<AtomicUsize>>) -> StatusCode {
    calls.fetch_add(1, Ordering::SeqCst);
    StatusCode::FORBIDDEN
}

struct Fixture {
    gateway: Gateway,
    calls: Arc<AtomicUsize>,
    /// The listener's own `ip:port`, a valid literal-IP Host.
    host: String,
    cookie: String,
    _ui: tempfile::TempDir,
}

impl Fixture {
    async fn start(network: bool, cap: usize) -> Self {
        let ui = tempfile::tempdir().unwrap();
        std::fs::write(ui.path().join("index.html"), "<!doctype html>").unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let product = axum::Router::new()
            .route("/ws/live", get(live))
            .route("/ws/refuse", get(refuse))
            .with_state(calls.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = listener.local_addr().unwrap().to_string();
        let (_status, receiver) = tokio::sync::watch::channel(RustStatus::Ready);
        let mut gateway = Gateway::start_rust_only_with_network(
            listener,
            RustOnlyMode {
                network,
                sign_out: SignOut::KeepsServing,
            },
            // $TMPDIR may be a symlink; the legacy root must be canonical.
            ServedUi::Legacy(ui.path().canonicalize().unwrap()),
            move |_| product,
            receiver,
            Arc::new(NoHosts),
        )
        .unwrap();
        gateway.set_max_ws_per_ip(cap).unwrap();
        let launch = gateway.take_launch_target().unwrap().into_url();
        let target = launch.strip_prefix(gateway.origin()).unwrap().to_owned();
        let mut fixture = Self {
            gateway,
            calls,
            host,
            cookie: String::new(),
            _ui: ui,
        };
        let redeemed = fixture.respond("GET", &target, &[], "127.0.0.1").await;
        assert_eq!(redeemed.status(), StatusCode::SEE_OTHER);
        fixture.cookie =
            pp_testkit::session_cookie(redeemed.headers()["set-cookie"].to_str().unwrap());
        fixture
    }

    /// One in-process request from `peer` with the listener's Host.
    async fn respond(
        &self,
        method: &str,
        target: &str,
        headers: &[(&str, &str)],
        peer: &str,
    ) -> Response<Body> {
        let mut request = Request::builder().method(method).uri(target);
        if !headers.iter().any(|(name, _)| *name == "host") {
            request = request.header("host", &self.host);
        }
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let mut request = request.body(Body::empty()).unwrap();
        let peer = SocketAddr::new(peer.parse().unwrap(), 50000);
        request.extensions_mut().insert(ConnectInfo(peer));
        self.gateway.respond(request).await
    }

    /// A same-origin upgrade with the desktop cookie, plus `extra` headers.
    async fn upgrade(&self, path: &str, peer: &str, extra: &[(&str, &str)]) -> Response<Body> {
        let origin = format!("http://{}", self.host);
        let mut headers = vec![
            ("origin", origin.as_str()),
            ("cookie", self.cookie.as_str()),
            ("connection", "Upgrade"),
            ("upgrade", "websocket"),
            ("sec-websocket-version", "13"),
            ("sec-websocket-key", KEY),
        ];
        headers.extend_from_slice(extra);
        self.respond("GET", path, &headers, peer).await
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    async fn active_upgrades(&self) -> u64 {
        let runtime = self
            .respond(
                "GET",
                "/__runtime",
                &[("cookie", &self.cookie)],
                "127.0.0.1",
            )
            .await;
        assert_eq!(runtime.status(), StatusCode::OK);
        let body = runtime.into_body().collect().await.unwrap().to_bytes();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        body["gateway"]["active_upgrades"].as_u64().unwrap()
    }
}

#[test]
fn ticket_t_40_default_cap_is_eight() {
    assert_eq!(DEFAULT_MAX_WS_PER_IP, 8);
}

#[tokio::test]
async fn ticket_t_40_cap_refuses_the_next_upgrade_per_peer_address() {
    let fixture = Fixture::start(true, 2).await;
    assert!(fixture.gateway.set_max_ws_per_ip(0).is_err());
    assert!(
        fixture
            .gateway
            .set_max_ws_per_ip(DEFAULT_MAX_WS_PER_IP + 1)
            .is_err()
    );
    assert_eq!(fixture.active_upgrades().await, 0);
    let (a, b) = ("192.0.2.10", "192.0.2.11");
    let mut held = Vec::new();
    for _ in 0..2 {
        let response = fixture.upgrade("/ws/live", a, &[]).await;
        assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
        held.push(response);
    }
    // cap + 1 from the same address: 429, and the product never runs.
    let refused = fixture.upgrade("/ws/live", a, &[]).await;
    assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
    // The same address in IPv4-mapped form is the same peer.
    let mapped = fixture.upgrade("/ws/live", "::ffff:192.0.2.10", &[]).await;
    assert_eq!(mapped.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(fixture.calls(), 2);
    // Another address has its own budget.
    let other = fixture.upgrade("/ws/live", b, &[]).await;
    assert_eq!(other.status(), StatusCode::SWITCHING_PROTOCOLS);
    assert_eq!(fixture.calls(), 3);
    assert_eq!(fixture.active_upgrades().await, 3);
    // Ending one of a's sockets frees one place at once.
    held.pop();
    let again = fixture.upgrade("/ws/live", a, &[]).await;
    assert_eq!(again.status(), StatusCode::SWITCHING_PROTOCOLS);
    assert_eq!(fixture.calls(), 4);
    drop((held, other, again));
    assert_eq!(fixture.active_upgrades().await, 0);
}

#[tokio::test]
async fn ticket_t_40_refused_upgrades_never_hold_a_place() {
    let fixture = Fixture::start(true, 1).await;
    let peer = "192.0.2.10";
    // The product refuses, or no route matches: neither keeps the place.
    for _ in 0..4 {
        let refused = fixture.upgrade("/ws/refuse", peer, &[]).await;
        assert_eq!(refused.status(), StatusCode::FORBIDDEN);
        let missing = fixture.upgrade("/ws/missing", peer, &[]).await;
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    }
    assert_eq!(fixture.calls(), 4);
    assert_eq!(fixture.active_upgrades().await, 0);
    let live = fixture.upgrade("/ws/live", peer, &[]).await;
    assert_eq!(live.status(), StatusCode::SWITCHING_PROTOCOLS);
    assert_eq!(fixture.active_upgrades().await, 1);
    drop(live);
    assert_eq!(fixture.active_upgrades().await, 0);
}

#[tokio::test]
async fn ticket_t_40_rebinding_and_spoofed_upgrades_fail_before_the_cap() {
    let fixture = Fixture::start(true, 1).await;
    let port = fixture.host.rsplit(':').next().unwrap().to_owned();
    let peer = "192.0.2.10";
    let rebound = format!("attacker.example:{port}");
    let rebound_origin = format!("http://{rebound}");
    let named = format!("localhost:{port}");
    let named_origin = format!("http://{named}");
    let wrong_port = format!("http://127.0.0.1:{}", port.parse::<u16>().unwrap() ^ 1);
    let forwarded = format!("for=192.0.2.99;host={}", fixture.host);
    for (headers, expected) in [
        (vec![("origin", "http://attacker.example")], 403),
        (vec![("origin", wrong_port.as_str())], 403),
        (vec![("origin", "null")], 403),
        (
            vec![
                ("host", rebound.as_str()),
                ("origin", rebound_origin.as_str()),
            ],
            403,
        ),
        (
            vec![("host", named.as_str()), ("origin", named_origin.as_str())],
            403,
        ),
        (vec![("forwarded", forwarded.as_str())], 403),
        (vec![("x-forwarded-for", "192.0.2.99")], 403),
        (vec![("x-forwarded-host", fixture.host.as_str())], 403),
        (vec![("x-forwarded-proto", "https")], 403),
        (vec![("sec-fetch-site", "cross-site")], 403),
        (vec![("cookie", "pp_desktop_0=forged")], 401),
    ] {
        // Each case replaces the default header of the same name.
        let mut request = Request::builder()
            .uri("/ws/live")
            .header("connection", "Upgrade")
            .header("upgrade", "websocket")
            .header("sec-websocket-version", "13")
            .header("sec-websocket-key", KEY);
        let replaces = |name: &str| headers.iter().any(|(set, _)| *set == name);
        if !replaces("host") {
            request = request.header("host", &fixture.host);
        }
        if !replaces("origin") {
            request = request.header("origin", format!("http://{}", fixture.host));
        }
        if !replaces("cookie") {
            request = request.header("cookie", &fixture.cookie);
        }
        for (name, value) in &headers {
            request = request.header(*name, *value);
        }
        let mut request = request.body(Body::empty()).unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(peer.parse().unwrap(), 50000)));
        let response = fixture.gateway.respond(request).await;
        assert_eq!(response.status().as_u16(), expected, "{headers:?}");
        assert_eq!(fixture.calls(), 0, "{headers:?} reached the product");
    }
    // A missing Origin is refused too.
    let headers = [
        ("cookie", fixture.cookie.as_str()),
        ("connection", "Upgrade"),
        ("upgrade", "websocket"),
    ];
    let response = fixture.respond("GET", "/ws/live", &headers, peer).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(fixture.calls(), 0);
    // None of them took the peer's one place.
    assert_eq!(fixture.active_upgrades().await, 0);
    let live = fixture.upgrade("/ws/live", peer, &[]).await;
    assert_eq!(live.status(), StatusCode::SWITCHING_PROTOCOLS);
    assert_eq!(fixture.calls(), 1);
}

#[tokio::test]
async fn ticket_t_40_desktop_loopback_upgrades_are_counted_not_capped() {
    let fixture = Fixture::start(false, 1).await;
    let port = fixture.host.rsplit(':').next().unwrap().to_owned();
    // A DNS name for loopback is a rebinding Host: 400 before the product.
    let named = format!("localhost:{port}");
    let named_origin = format!("http://{named}");
    let response = fixture
        .upgrade(
            "/ws/live",
            "127.0.0.1",
            &[("host", &named), ("origin", &named_origin)],
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(fixture.calls(), 0);
    let held: Vec<_> = loopback_upgrades(&fixture, DEFAULT_MAX_WS_PER_IP + 1).await;
    assert_eq!(fixture.calls(), DEFAULT_MAX_WS_PER_IP + 1);
    assert_eq!(
        fixture.active_upgrades().await,
        u64::try_from(held.len()).unwrap()
    );
    drop(held);
    assert_eq!(fixture.active_upgrades().await, 0);
}

/// `count` loopback upgrades, each answered `101`.
async fn loopback_upgrades(fixture: &Fixture, count: usize) -> Vec<Response<Body>> {
    let mut held = Vec::new();
    for _ in 0..count {
        let response = fixture.upgrade("/ws/live", "127.0.0.1", &[]).await;
        assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
        held.push(response);
    }
    held
}

/// Sends an upgrade on a new socket and returns the status line and the
/// socket after the response head.
async fn raw_upgrade(address: &str, path: &str, headers: &[(&str, &str)]) -> (String, TcpStream) {
    let mut socket = TcpStream::connect(address).await.unwrap();
    let mut head = format!(
        "GET {path} HTTP/1.1\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {KEY}\r\n"
    );
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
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

#[tokio::test]
async fn ticket_t_40_lan_socket_holds_its_place_until_the_websocket_closes() {
    let fixture = Fixture::start(false, 2).await;
    fixture.gateway.set_lan_auth_ready(Arc::new(Ready));
    let config = LanListenerConfig {
        bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
        preferred_port: 0,
    };
    let lan = fixture.gateway.lan_control().enable(config).await.unwrap();
    let address = lan.address.unwrap().to_string();
    let origin = format!("http://{address}");
    let tablet = [
        ("host", address.as_str()),
        ("origin", origin.as_str()),
        ("cookie", "pp_session=tablet"),
    ];
    // Rebinding, spoofed, cross-site and credential-less upgrades fail on
    // the LAN socket before the cap and the product.
    let rebound = format!("attacker.example:{}", lan.actual_port.unwrap());
    let rebound_origin = format!("http://{rebound}");
    for (replace, expected) in [
        (("origin", "http://attacker.example"), " 403 "),
        (("host", rebound.as_str()), " 403 "),
        (("x-forwarded-for", "192.0.2.99"), " 403 "),
        (("forwarded", "for=192.0.2.99"), " 403 "),
        (("sec-fetch-site", "cross-site"), " 403 "),
        (("cookie", "pp_session="), " 401 "),
    ] {
        let mut headers: Vec<_> = tablet
            .iter()
            .copied()
            .filter(|(name, _)| *name != replace.0)
            .collect();
        headers.push(replace);
        if replace.0 == "host" {
            headers.retain(|(name, _)| *name != "origin");
            headers.push(("origin", rebound_origin.as_str()));
        }
        let (status, _) = raw_upgrade(&address, "/ws/live", &headers).await;
        assert!(status.contains(expected), "{replace:?}: {status}");
    }
    let (status, _) = raw_upgrade(&address, "/ws/live", &tablet[..2]).await;
    assert!(status.contains(" 401 "), "no credential: {status}");
    assert_eq!(fixture.calls(), 0);

    // Two real sockets fill the tablet's two places; the third gets 429.
    let (status, mut first) = raw_upgrade(&address, "/ws/live", &tablet).await;
    assert!(status.contains(" 101 "), "{status}");
    let (status, second) = raw_upgrade(&address, "/ws/live", &tablet).await;
    assert!(status.contains(" 101 "), "{status}");
    let (status, _) = raw_upgrade(&address, "/ws/live", &tablet).await;
    assert!(status.contains(" 429 "), "{status}");
    let (status, _) = raw_upgrade(&address, "/ws/refuse", &tablet).await;
    assert!(status.contains(" 429 "), "{status}");
    assert_eq!(fixture.calls(), 2);
    assert_eq!(fixture.active_upgrades().await, 2);

    // A masked close frame ends the first socket; its place comes back.
    first.write_all(&[0x88, 0x80, 0, 0, 0, 0]).await.unwrap();
    let mut reopened = None;
    for _ in 0..100 {
        let (status, socket) = raw_upgrade(&address, "/ws/live", &tablet).await;
        if status.contains(" 101 ") {
            reopened = Some(socket);
            break;
        }
        assert!(status.contains(" 429 "), "{status}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let reopened = reopened.expect("place freed after close");
    // Dropping the TCP sockets frees the rest.
    drop((first, second, reopened));
    for _ in 0..100 {
        if fixture.active_upgrades().await == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(fixture.active_upgrades().await, 0);
    // Refused upgrades on the LAN socket do not leak places either.
    for _ in 0..3 {
        let (status, _) = raw_upgrade(&address, "/ws/refuse", &tablet).await;
        assert!(status.contains(" 403 "), "{status}");
    }
    let (status, _one) = raw_upgrade(&address, "/ws/live", &tablet).await;
    assert!(status.contains(" 101 "), "{status}");
    let (status, _two) = raw_upgrade(&address, "/ws/live", &tablet).await;
    assert!(status.contains(" 101 "), "{status}");
    fixture.gateway.lan_control().disable().await.unwrap();
}

/// GRE-1679 (Codex on #2173): the LAN listener answers only home-network
/// peers, and the check runs before the gateway serves anything itself: the
/// document, a static asset, `/health`, `/__runtime` and a product route.
#[tokio::test]
async fn ticket_gre_1679_lan_listener_refuses_peers_outside_the_home_network_before_any_route() {
    let fixture = Fixture::start(false, 2).await;
    let ask = |target: &'static str, peer: Option<&'static str>, lan: bool, spoof: bool| {
        let mut request = Request::builder()
            .uri(target)
            .header("host", "192.168.1.20:8080")
            .header("accept", "text/html");
        if spoof {
            request = request
                .header("x-forwarded-for", "192.168.1.44")
                .header("forwarded", "for=192.168.1.44");
        }
        let mut request = request.body(Body::empty()).unwrap();
        if let Some(peer) = peer {
            let peer = ConnectInfo(peer.parse::<SocketAddr>().unwrap());
            request.extensions_mut().insert(peer);
        }
        if lan {
            request.extensions_mut().insert(crate::LanRequest);
        }
        let gateway = &fixture.gateway;
        async move { gateway.respond(request).await }
    };
    let outside =
        "203.0.113.9:50000 8.8.8.8:443 100.64.0.5:50000 169.254.7.7:50000 [2001:db8::9]:50000";
    let served = ["/", "/login", "/index.html", "/favicon.ico", "/health"];
    for target in served.into_iter().chain(["/__runtime", "/ws/refuse"]) {
        for peer in outside.split(' ') {
            for spoof in [false, true] {
                let refused = ask(target, Some(peer), true, spoof).await;
                assert_eq!(refused.status(), StatusCode::FORBIDDEN, "{target} {peer}");
                let body = refused.into_body().collect().await.unwrap().to_bytes();
                assert_eq!(&body[..], br#"{"detail":"Outside the home network"}"#);
            }
        }
        // A LAN request with no recorded peer fails closed.
        let unknown = ask(target, None, true, false).await;
        assert_eq!(unknown.status(), StatusCode::FORBIDDEN, "{target}");
    }
    assert_eq!(fixture.calls(), 0, "no product route ran");
    // A home-network peer gets what the gateway serves; so does this computer.
    for peer in "192.168.1.44:50000 10.0.0.9:50000 172.16.5.5:50000 127.0.0.1:50000".split(' ') {
        for target in served {
            let status = ask(target, Some(peer), true, false).await.status();
            assert_ne!(status, StatusCode::FORBIDDEN, "{target} {peer}");
        }
        let document = ask("/", Some(peer), true, false).await;
        assert!(document.status().is_success() || document.status().is_redirection());
    }
    // The rule belongs to the LAN listener: a request without its marker is
    // not judged by its peer (here it only lacks the desktop session).
    let unmarked = fixture.respond("GET", "/health", &[], "203.0.113.9").await;
    assert_eq!(unmarked.status(), StatusCode::UNAUTHORIZED);
}

#[test]
fn ticket_gre_1679_home_network_peers_are_private_ipv4_or_this_computer() {
    use crate::is_home_peer;
    for peer in "192.168.1.44 10.1.2.3 172.20.0.9 127.0.0.1 ::1 ::ffff:10.0.0.2".split(' ') {
        assert!(is_home_peer(peer.parse().unwrap()), "{peer}");
    }
    let outside =
        "203.0.113.9 8.8.8.8 100.64.0.5 169.254.1.1 172.32.0.1 2001:db8::1 fd00::1 ::ffff:8.8.8.8";
    for peer in outside.split(' ') {
        assert!(!is_home_peer(peer.parse().unwrap()), "{peer}");
    }
}
