//! GRE-375 (`T-39`): the LAN listener binds only behind a readiness gate, and
//! a LAN request earns no trust from its socket. `pp-core`'s `network` tests
//! run the same flows over real storage.
use axum::{
    body::Body,
    http::{HeaderMap, Request, StatusCode},
};
use http_body_util::BodyExt;
use hyper_util::rt::TokioIo;
use pp_gateway::{
    Gateway, HostReadError, LanAuthCheckError, LanAuthReady, LanError, LanListenerConfig,
    LanListenerStatus, MoonrakerHost, MoonrakerHosts, RustStatus, ServedUi, SignOut,
};
use std::{
    future::Future,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

const CONFIG: LanListenerConfig = LanListenerConfig {
    bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
    preferred_port: 0,
};

struct NoHosts;
impl MoonrakerHosts for NoHosts {
    fn read(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<MoonrakerHost>, HostReadError>> + Send>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// A gate whose answer the test sets.
struct Scripted(Mutex<Result<bool, LanAuthCheckError>>);
impl Scripted {
    fn new(answer: Result<bool, LanAuthCheckError>) -> Arc<Self> {
        Arc::new(Self(Mutex::new(answer)))
    }
    fn set(&self, answer: Result<bool, LanAuthCheckError>) {
        *self.0.lock().unwrap() = answer;
    }
}
impl LanAuthReady for Scripted {
    fn ready(&self) -> Pin<Box<dyn Future<Output = Result<bool, LanAuthCheckError>> + Send>> {
        let answer = *self.0.lock().unwrap();
        Box::pin(async move { answer })
    }
}

/// A gateway over a stand-in product that names the route that answered, and
/// a replacement UI with one page and one asset.
async fn gateway() -> Gateway {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (_status, receiver) = tokio::sync::watch::channel(RustStatus::Ready);
    let answer = |name: &'static str| {
        axum::routing::any(move || async move { axum::Json(serde_json::json!({"route": name})) })
    };
    Gateway::start_rust_only(
        listener,
        ServedUi::Replacement(Arc::new(std::collections::BTreeMap::from([
            (
                "index.html".to_owned(),
                Arc::from(&b"<!doctype html><title>UI</title>"[..]),
            ),
            (
                "assets/app.js".to_owned(),
                Arc::from(&b"console.log(1)"[..]),
            ),
        ]))),
        move |_| {
            axum::Router::new()
                .route("/api/v1/echo", answer("echo"))
                .route("/auth/login", answer("login"))
                .route("/auth/logout", answer("logout"))
                .route("/auth/pairing-codes/redeem", answer("redeem"))
                .route("/auth/me", answer("me"))
                .route("/health", answer("health"))
        },
        receiver,
        Arc::new(NoHosts),
        SignOut::EndsRuntime,
    )
    .unwrap()
}

/// One request on a fresh connection to `address`, with `Host` set to it.
async fn exchange(
    address: &str,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
) -> (StatusCode, HeaderMap, String) {
    let socket = tokio::net::TcpStream::connect(address).await.unwrap();
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(socket))
        .await
        .unwrap();
    let connection = tokio::spawn(connection);
    let mut request = Request::builder()
        .method(method)
        .uri(target)
        .header("host", address)
        .header("connection", "close");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = sender
        .send_request(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let (head, body) = response.into_parts();
    let body = body.collect().await.unwrap().to_bytes().to_vec();
    drop(sender);
    let _ = connection.await;
    (
        head.status,
        head.headers,
        String::from_utf8_lossy(&body).into(),
    )
}

fn local(gateway: &Gateway) -> String {
    gateway.origin().strip_prefix("http://").unwrap().to_owned()
}

#[tokio::test]
async fn ticket_t_39_enable_binds_only_when_the_gate_reports_a_way_in() {
    let gateway = gateway().await;
    let lan = gateway.lan_control();
    let gate = Scripted::new(Ok(false));
    // No gate, a "no" and a failed check each refuse before any bind.
    for (answer, refused) in [
        (None, "AuthRequired"),
        (Some(Ok(false)), "AuthRequired"),
        (
            Some(Err(LanAuthCheckError::Unavailable)),
            "AuthCheckUnavailable",
        ),
    ] {
        if let Some(answer) = answer {
            gate.set(answer);
            gateway.set_lan_auth_ready(gate.clone());
        }
        let asked = Arc::new(Mutex::new(Vec::<SocketAddr>::new()));
        let log = asked.clone();
        let bind = move |address| {
            log.lock().unwrap().push(address);
            std::net::TcpListener::bind(address)
        };
        let result = lan.enable_using(CONFIG, bind).await;
        assert_eq!(format!("{:?}", result.unwrap_err()), refused);
        assert!(asked.lock().unwrap().is_empty(), "{refused}: no bind");
        assert_eq!(lan.status(), LanListenerStatus::OFF);
    }
    gate.set(Ok(true));
    assert!(lan.enable(CONFIG).await.unwrap().enabled);
    lan.disable().await.unwrap();
    gate.set(Ok(false));
    assert!(matches!(
        lan.enable(CONFIG).await,
        Err(LanError::AuthRequired)
    ));
    gateway.stop().await.unwrap();
}

#[tokio::test]
async fn ticket_t_39_lan_socket_grants_no_trust_without_credentials() {
    let mut gateway = gateway().await;
    gateway.set_lan_auth_ready(Scripted::new(Ok(true)));
    let address = gateway
        .lan_control()
        .enable(CONFIG)
        .await
        .unwrap()
        .address
        .unwrap();
    // The peer is 127.0.0.1, but on the LAN socket that earns nothing.
    let remote = address.to_string();
    let origin = format!("http://{remote}");
    let html = ("accept", "text/html");
    let same = ("origin", origin.as_str());
    let upgrade = [
        same,
        ("connection", "Upgrade"),
        ("upgrade", "websocket"),
        ("sec-websocket-version", "13"),
        ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ=="),
    ];
    for (method, target, headers, expected) in [
        ("GET", "/__runtime", vec![], StatusCode::UNAUTHORIZED),
        ("GET", "/api/v1/echo", vec![], StatusCode::UNAUTHORIZED),
        ("POST", "/api/v1/echo", vec![same], StatusCode::UNAUTHORIZED),
        (
            "GET",
            "/ws/printers",
            upgrade.to_vec(),
            StatusCode::UNAUTHORIZED,
        ),
        ("POST", "/auth/logout", vec![same], StatusCode::UNAUTHORIZED),
        // An empty account cookie is no credential.
        (
            "GET",
            "/api/v1/echo",
            vec![("cookie", "pp_session=")],
            StatusCode::UNAUTHORIZED,
        ),
    ] {
        let (status, _, body) = exchange(&remote, method, target, &headers).await;
        assert_eq!(status, expected, "{method} {target}: {body}");
        assert!(
            !body.contains("\"route\""),
            "{method} {target} reached product"
        );
    }
    // It fits a request, but would not once it is encoded again in the redirect.
    let long = format!("/library?q={}", "%C3%A9".repeat(4096));
    // Pages other than sign-in redirect there. It opens `next` afterwards, and
    // a reset link's token stays out of it.
    for (target, location) in [
        ("/", "/login"),
        ("/builds", "/login?next=%2Fbuilds"),
        ("/builds/2/plan", "/login?next=%2Fbuilds%2F2%2Fplan"),
        (
            "/library?q=a+b%26c&next=//x.example",
            "/login?next=%2Flibrary%3Fq%3Da%2Bb%2526c%26next%3D%2F%2Fx.example",
        ),
        ("/reset-password?token=secret", "/login"),
        (long.as_str(), "/login"),
    ] {
        let (status, headers, _) = exchange(&remote, "GET", target, &[html]).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{target}");
        assert_eq!(headers["location"], location, "{target}");
        assert_eq!(headers["cache-control"], "no-store", "{target}");
        assert_eq!(headers["referrer-policy"], "no-referrer", "{target}");
    }
    // Sign-in, static UI, and the entry paths answer.
    let (status, _, body) = exchange(&remote, "GET", "/login", &[html]).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("<title>UI</title>"), "{body}");
    let (status, _, _) = exchange(&remote, "GET", "/assets/app.js", &[]).await;
    assert_eq!(status, StatusCode::OK);
    for (method, target, route) in [
        ("POST", "/auth/login", "login"),
        ("POST", "/auth/pairing-codes/redeem", "redeem"),
        ("GET", "/auth/me", "me"),
        ("GET", "/health", "health"),
    ] {
        let (status, _, body) = exchange(&remote, method, target, &[same]).await;
        assert_eq!(status, StatusCode::OK, "{method} {target}");
        assert!(body.contains(route), "{method} {target}: {body}");
    }
    // A presented account session or key goes on to the product routes,
    // which verify it against storage.
    for credential in [
        ("cookie", "pp_session=presented"),
        ("authorization", "Bearer ppk_presented"),
        ("x-print-partner-api-key", "ppk_presented"),
    ] {
        let (status, _, body) = exchange(&remote, "GET", "/api/v1/echo", &[credential]).await;
        assert_eq!(status, StatusCode::OK, "{credential:?}");
        assert!(body.contains("echo"), "{credential:?}: {body}");
    }
    let session = ("cookie", "pp_session=presented");
    let (status, _, _) = exchange(&remote, "GET", "/", &[html, session]).await;
    assert_eq!(status, StatusCode::OK);
    // Host and Origin checks still apply first.
    let foreign = [session, ("origin", "http://192.0.2.9:1")];
    let (status, _, _) = exchange(&remote, "POST", "/api/v1/echo", &foreign).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // A live bootstrap token is refused on the LAN socket and stays unspent.
    let launch = gateway.take_launch_target().unwrap().into_url();
    let target = launch.strip_prefix(gateway.origin()).unwrap().to_owned();
    let (status, headers, _) = exchange(&remote, "GET", &target, &[]).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(headers.get("set-cookie").is_none());
    let (status, headers, _) = exchange(&local(&gateway), "GET", &target, &[]).await;
    assert_eq!(status, StatusCode::SEE_OTHER, "loopback still redeems it");
    let desktop = pp_testkit::session_cookie(headers["set-cookie"].to_str().unwrap());
    // The desktop session still reaches the runtime over LAN, as in T-38.
    let (status, _, _) = exchange(&remote, "GET", "/__runtime", &[("cookie", &desktop)]).await;
    assert_eq!(status, StatusCode::OK);
    // A LAN sign-out, with or without the desktop cookie, revokes only the
    // account session in the product routes: the runtime keeps running.
    let shutdown = gateway.shutdown_requested();
    let both = format!("{desktop}; pp_session=presented");
    for cookie in ["pp_session=presented", both.as_str()] {
        let headers = [same, ("cookie", cookie)];
        let (status, _, body) = exchange(&remote, "POST", "/auth/logout", &headers).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.contains("logout"), "{body}");
    }
    let stopped = tokio::time::timeout(Duration::from_millis(100), shutdown.wait());
    assert!(stopped.await.is_err(), "LAN sign-out kept the runtime");
    let kept = [("cookie", desktop.as_str())];
    let (status, _, _) = exchange(&local(&gateway), "GET", "/__runtime", &kept).await;
    assert_eq!(status, StatusCode::OK, "desktop session kept");
    gateway.stop().await.unwrap();
}
