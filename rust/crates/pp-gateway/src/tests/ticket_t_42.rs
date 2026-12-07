#![cfg(test)]
//! GRE-378: Optional LAN HTTPS gateway lifecycle, admission, CSP, and WebSocket shutdown.

use super::*;
use crate::slice0_mount::{NoHosts, get};
use axum::{
    extract::ws::{Message, WebSocketUpgrade},
    routing::get as route_get,
};
use http_body_util::{BodyExt, Empty};
use hyper::{HeaderMap, Method, body::Bytes};
use hyper_util::rt::TokioIo;
use pp_net::lan_tls::{
    DEFAULT_CA_VALIDITY_DAYS as CA_D, DEFAULT_LEAF_VALIDITY_DAYS as LEAF_D, GeneratedCert,
    LanAddress, LanTlsHandle, LanTlsMode, connect_tls_explicit_root, connect_tls_platform_root,
    connect_tls_with_config, generate_ca, issue_leaf, platform_root_client_config,
    validate_material,
};
use serde_json::Value;
use std::{collections::BTreeMap, future::Future, io, net::*, pin::Pin, time::*};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::Notify,
};

const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

struct AlwaysReady;
impl LanAuthReady for AlwaysReady {
    fn ready(&self) -> Pin<Box<dyn Future<Output = Result<bool, LanAuthCheckError>> + Send>> {
        Box::pin(async { Ok(true) })
    }
}

async fn start_gw(block: Arc<Notify>) -> Gateway {
    start_gw_with_health_hosts(block, Arc::default()).await
}

async fn start_gw_with_health_hosts(
    block: Arc<Notify>,
    health_hosts: Arc<std::sync::Mutex<Vec<String>>>,
) -> Gateway {
    let l = tokio::net::TcpListener::bind((LOOPBACK, 0)).await.unwrap();
    let (_tx, st) = tokio::sync::watch::channel(RustStatus::Ready);
    let html = &b"<!doctype html><html><head><title>PP</title></head><body></body></html>"[..];
    let ui = ServedUi::Replacement(Arc::new(BTreeMap::from([(
        "index.html".into(),
        html.into(),
    )])));
    let echo = route_get(|| async { "ok" }).post(|| async { "ok" });
    let live = route_get(|ws: WebSocketUpgrade| async move {
        ws.on_upgrade(|mut s| async move {
            while let Some(Ok(m)) = s.recv().await {
                if matches!(m, Message::Close(_)) {
                    break;
                }
            }
        })
    });
    let blocked = route_get(move |ws: WebSocketUpgrade| {
        let block = Arc::clone(&block);
        async move {
            ws.on_upgrade(move |s| async move {
                block.notified().await;
                drop(s);
            })
        }
    });
    let health = route_get(move |headers: HeaderMap| {
        let hosts = Arc::clone(&health_hosts);
        async move {
            let host = headers
                .get("host")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            hosts.lock().unwrap().push(host);
            "ok"
        }
    });
    let prod = move |_| {
        axum::Router::new()
            .route("/api/v1/echo", echo.clone())
            .route("/ws/live", live.clone())
            .route("/ws/blocked", blocked.clone())
            .route("/health", health.clone())
    };
    Gateway::start_rust_only(l, ui, prod, st, Arc::new(NoHosts), SignOut::EndsRuntime).unwrap()
}

async fn ws_upgrade<S: AsyncReadExt + AsyncWriteExt + Unpin>(
    s: &mut S,
    path: &str,
    host: &str,
    origin: &str,
    ck: &str,
) {
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\nCookie: {ck}\r\n\
         Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(s.read_u8().await.unwrap());
    }
    let text = String::from_utf8(head).unwrap();
    assert!(text.starts_with("HTTP/1.1 101"), "{text}");
}

fn issue_tls(sans: &[&str]) -> (GeneratedCert, LanTlsHandle) {
    let now = SystemTime::now();
    let ca = generate_ca(now, CA_D).unwrap();
    let addrs: Vec<_> = sans.iter().map(|s| LanAddress::parse(s).unwrap()).collect();
    let leaf = issue_leaf(&ca.cert_pem, ca.key_pem.expose(), &addrs, now, LEAF_D).unwrap();
    let v = validate_material(
        LanTlsMode::PerInstallCa,
        &leaf.cert_pem,
        leaf.key_pem.expose(),
        Some(&ca.cert_pem),
        &addrs,
        now,
    )
    .unwrap();
    (ca, LanTlsHandle::new(v).unwrap())
}

fn cfg(bind_ip: IpAddr) -> LanListenerConfig {
    LanListenerConfig {
        bind_ip,
        preferred_port: 0,
    }
}

struct Tls<'a>(SocketAddr, &'a str, String);
impl Tls<'_> {
    async fn call(
        &self,
        sni: &str,
        h: &str,
        m: Method,
        p: &str,
        ck: Option<&str>,
        o: Option<&str>,
    ) -> (StatusCode, HeaderMap, Bytes) {
        let tcp = TcpStream::connect(self.0).await.unwrap();
        let (tls, _) = connect_tls_explicit_root(tcp, Some(self.1), sni)
            .await
            .unwrap();
        let (mut s, c) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
            .await
            .unwrap();
        tokio::spawn(async move {
            let _ = c.await;
        });
        let mut b = hyper::Request::builder().method(m).uri(p).header("host", h);
        if p == "/" {
            b = b.header("accept", "text/html");
        }
        if let Some(v) = ck {
            b = b.header("cookie", v);
        }
        if let Some(v) = o {
            b = b.header("origin", v);
        }
        let r = s
            .send_request(b.body(Empty::<Bytes>::new()).unwrap())
            .await
            .unwrap();
        (
            r.status(),
            r.headers().clone(),
            r.into_body().collect().await.unwrap().to_bytes(),
        )
    }
    async fn ip(&self, p: &str, ck: Option<&str>) -> (StatusCode, Bytes) {
        let (st, _, b) = self
            .call("127.0.0.1", &self.2, Method::GET, p, ck, None)
            .await;
        (st, b)
    }
    async fn post(&self, h: &str, ck: &str, o: &str) -> StatusCode {
        self.call(
            "bench.local",
            h,
            Method::POST,
            "/api/v1/echo",
            Some(ck),
            Some(o),
        )
        .await
        .0
    }
}

async fn plat_fp(addr: SocketAddr, ca: &str, sni: &str) -> String {
    let cfg = platform_root_client_config(Some(ca)).unwrap();
    connect_tls_with_config(TcpStream::connect(addr).await.unwrap(), cfg, sni)
        .await
        .unwrap()
        .1
        .unwrap()
}

#[tokio::test]
async fn platform_root_child() {
    let Ok(addr_str) = std::env::var("PP_T42_PLATFORM_ADDR") else {
        return;
    };
    let addr: SocketAddr = addr_str.parse().unwrap();
    let want_fp = std::env::var("PP_T42_PLATFORM_FP").unwrap();
    let (_, fp) = connect_tls_platform_root(TcpStream::connect(addr).await.unwrap(), "bench.local")
        .await
        .unwrap();
    assert_eq!(fp.as_deref(), Some(want_fp.as_str()));
    assert!(
        connect_tls_platform_root(TcpStream::connect(addr).await.unwrap(), "wrong.local")
            .await
            .is_err()
    );
    println!("PP_T42_PLATFORM_ROOT_CHILD_OK");
}

#[tokio::test]
async fn ticket_t_42_https_enable_runtime_csp_and_guards() {
    let block = Arc::new(Notify::new());
    let mut gw = start_gw(Arc::clone(&block)).await;
    gw.set_max_pending_tls_handshakes(2);
    let lan = gw.lan_control();
    let (ca, tls) = issue_tls(&["127.0.0.1", "bench.local"]);
    let res = lan.enable_https(cfg(LOOPBACK), tls.clone()).await;
    assert!(matches!(res, Err(LanError::AuthRequired)));
    assert!(!lan.status().https && lan.tls_info().is_none());

    gw.set_lan_auth_ready(Arc::new(AlwaysReady));
    let on = lan.enable_https(cfg(LOOPBACK), tls.clone()).await.unwrap();
    assert!(on.enabled && on.https && lan.tls_info().as_ref() == Some(&tls.info()));
    assert_eq!(
        lan.enable_https(cfg(LOOPBACK), tls.clone()).await.unwrap(),
        on
    );
    let r1 = lan.enable(cfg(LOOPBACK)).await;
    assert!(matches!(r1, Err(LanError::Reconfigure { current }) if current == on));
    let (other_ca, other) = issue_tls(&["127.0.0.1"]);
    let r2 = lan.enable_https(cfg(LOOPBACK), other).await;
    assert!(matches!(r2, Err(LanError::Reconfigure { current }) if current == on));

    let addr = on.address.unwrap();
    let (ck, ip_h) = (gw.test_session().await, addr.to_string());
    let t = Tls(addr, &ca.cert_pem, ip_h.clone());
    let (st, body) = t.ip("/__runtime", Some(&ck)).await;
    assert_eq!(st, StatusCode::OK);
    assert!(!std::str::from_utf8(&body).unwrap().contains("PRIVATE KEY"));
    let rt: Value = serde_json::from_slice(&body).unwrap();
    assert!(rt["lan"]["enabled"] == true && rt["lan"]["https"] == true);
    assert_eq!(rt["lan"]["tls"], serde_json::to_value(tls.info()).unwrap());
    assert_eq!(
        plat_fp(addr, &ca.cert_pem, "127.0.0.1").await,
        tls.info().leaf_fingerprint_sha256
    );
    assert!(
        connect_tls_platform_root(TcpStream::connect(addr).await.unwrap(), "127.0.0.1")
            .await
            .is_err()
    );
    for (bad_ca, sni) in [
        (Some(ca.cert_pem.as_str()), "wrong.local"),
        (Some(other_ca.cert_pem.as_str()), "127.0.0.1"),
    ] {
        let bad_cfg = platform_root_client_config(bad_ca).unwrap();
        assert!(
            connect_tls_with_config(TcpStream::connect(addr).await.unwrap(), bad_cfg, sni)
                .await
                .is_err()
        );
    }
    #[cfg(target_os = "linux")]
    {
        let mut ca_file = tempfile::NamedTempFile::new().unwrap();
        io::Write::write_all(&mut ca_file, ca.cert_pem.as_bytes()).unwrap();
        io::Write::flush(&mut ca_file).unwrap();
        let out = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "ticket_t_42::platform_root_child", "--nocapture"])
            .env("SSL_CERT_FILE", ca_file.path())
            .env_remove("SSL_CERT_DIR")
            .env("PP_T42_PLATFORM_ADDR", addr.to_string())
            .env("PP_T42_PLATFORM_FP", tls.info().leaf_fingerprint_sha256)
            .output()
            .await
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "stdout={stdout}\nstderr={stderr}");
        assert!(
            stdout.contains("1 passed; 0 failed"),
            "stdout={stdout}\nstderr={stderr}"
        );
        assert!(
            stdout.contains("PP_T42_PLATFORM_ROOT_CHILD_OK"),
            "stdout={stdout}\nstderr={stderr}"
        );
    }

    for (sni, h, canon) in [
        ("127.0.0.1", ip_h.as_str(), ip_h.as_str()),
        ("bench.local", "bench.local:443", "bench.local"),
    ] {
        let (st, hd, _) = t.call(sni, h, Method::GET, "/", Some(&ck), None).await;
        let csp = hd.get("content-security-policy").unwrap().to_str().unwrap();
        assert_eq!(st, StatusCode::OK);
        assert!(
            csp.contains(&format!("connect-src 'self' wss://{canon}/ws/printers")),
            "{csp}"
        );
        assert!(!csp.contains(&format!("ws://{canon}")), "{csp}");
    }

    for (h, orig, want) in [
        ("bench.local", "https://bench.local:443", StatusCode::OK),
        ("bench.local", "http://bench.local", StatusCode::FORBIDDEN),
        ("evil.local", "https://evil.local", StatusCode::FORBIDDEN),
    ] {
        assert_eq!(t.post(h, &ck, orig).await, want);
    }
    assert_eq!(
        t.ip("/__desktop/bootstrap?token=x", None).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(t.ip("/__runtime", None).await.0, StatusCode::UNAUTHORIZED);

    fn tmo<F: Future>(ms: u64, f: F) -> tokio::time::Timeout<F> {
        tokio::time::timeout(Duration::from_millis(ms), f)
    }
    let eof = |r: Result<io::Result<usize>, _>| matches!(r, Ok(Ok(0) | Err(_)));
    let lb_h = gw.origin().strip_prefix("http://").unwrap().to_owned();
    let mut lb_ws = TcpStream::connect(&lb_h).await.unwrap();
    ws_upgrade(&mut lb_ws, "/ws/live", &lb_h, gw.origin(), &ck).await;
    let tcp_ws = TcpStream::connect(addr).await.unwrap();
    let (mut lan_ws, _) = connect_tls_explicit_root(tcp_ws, Some(&ca.cert_pem), "127.0.0.1")
        .await
        .unwrap();
    ws_upgrade(
        &mut lan_ws,
        "/ws/blocked",
        &ip_h,
        &format!("https://{ip_h}"),
        &ck,
    )
    .await;
    let (_, rt_body) = t.ip("/__runtime", Some(&ck)).await;
    assert_eq!(
        serde_json::from_slice::<Value>(&rt_body).unwrap()["gateway"]["active_upgrades"],
        2
    );

    let (started, mut buf) = (Instant::now(), [0u8; 8]);
    let mut stalled_a = TcpStream::connect(addr).await.unwrap();
    let mut stalled_b = TcpStream::connect(addr).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(gw.last_tls_handshake_available_permits(), Some(0));
    let mut overflow = TcpStream::connect(addr).await.unwrap();
    assert!(eof(tmo(500, overflow.read(&mut buf)).await));
    lb_ws.write_all(&[0x89, 0x80, 0, 0, 0, 0]).await.unwrap();
    let mut pong = [0u8; 2];
    tmo(1000, lb_ws.read_exact(&mut pong))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pong, [0x8a, 0x00]);
    assert!(tmo(3000, stalled_a.read(&mut buf)).await.is_err());
    assert!(
        eof(tmo(4000, stalled_a.read(&mut buf)).await)
            && eof(tmo(1000, stalled_b.read(&mut buf)).await)
            && started.elapsed() >= Duration::from_secs(4)
    );
    assert_eq!(gw.last_tls_handshake_available_permits(), Some(2));
    assert_eq!(t.ip("/health", None).await.0, StatusCode::OK);

    let mut cancel_a = TcpStream::connect(addr).await.unwrap();
    let mut cancel_b = TcpStream::connect(addr).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(gw.last_tls_handshake_available_permits(), Some(0));
    let mut overflow2 = TcpStream::connect(addr).await.unwrap();
    assert!(eof(tmo(500, overflow2.read(&mut buf)).await));
    tmo(500, lan.disable()).await.expect("fast").unwrap();
    assert!(
        eof(tmo(1000, cancel_a.read(&mut buf)).await)
            && eof(tmo(1000, cancel_b.read(&mut buf)).await)
            && eof(tmo(1000, lan_ws.read(&mut buf)).await)
    );
    assert_eq!(gw.last_tls_handshake_available_permits(), Some(2));
    assert_eq!(
        (lan.status(), lan.tls_info()),
        (LanListenerStatus::OFF, None)
    );
    let r = handle(
        State(gw.state.clone()),
        get(&gw, "/__runtime", Some(&ck), None),
    )
    .await;
    let rt: Value =
        serde_json::from_slice(&r.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(
        rt.get("lan").is_none() && rt["gateway"]["active_upgrades"] == 1,
        "{rt}"
    );
    block.notify_one();
    drop(lb_ws);
    gw.stop().await.unwrap();
}

const WILDCARD: IpAddr = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
const LAN_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 55));

struct HttpOnlyProbe(SocketAddr);
impl LanSelfTestProbe for HttpOnlyProbe {
    fn route(&self, _: IpAddr) -> io::Result<IpAddr> {
        Ok(LAN_IP)
    }
    fn resolve_host<'a>(&'a self, _: &'a str) -> LanProbeFuture<'a, Vec<IpAddr>> {
        Box::pin(async { Ok(vec![LAN_IP]) })
    }
    fn get_health(&self, _: SocketAddr) -> LanProbeFuture<'_, u16> {
        let to = self.0;
        Box::pin(async move { SystemLanProbe.get_health(to).await })
    }
    fn timeout(&self) -> Duration {
        Duration::from_secs(2)
    }
}

struct TestProbe {
    addr: SocketAddr,
    route_ip: IpAddr,
    names: Vec<IpAddr>,
    resolved: Arc<std::sync::Mutex<Vec<String>>>,
    asked: Arc<std::sync::Mutex<Vec<SocketAddr>>>,
    gate: Option<(Arc<Notify>, Arc<Notify>)>,
    post_gate: Option<(Arc<Notify>, Arc<Notify>)>,
}
impl TestProbe {
    fn new(addr: SocketAddr) -> Self {
        Self {
            addr,
            route_ip: LAN_IP,
            names: vec![LAN_IP],
            resolved: Arc::default(),
            asked: Arc::default(),
            gate: None,
            post_gate: None,
        }
    }
    fn with_route(mut self, ip: IpAddr) -> Self {
        self.route_ip = ip;
        self
    }
    fn fwd(&self, target: SocketAddr) -> io::Result<SocketAddr> {
        (target.ip().to_canonical() == LAN_IP)
            .then_some(self.addr)
            .ok_or(io::ErrorKind::ConnectionRefused.into())
    }
}
impl LanSelfTestProbe for TestProbe {
    fn route(&self, _: IpAddr) -> io::Result<IpAddr> {
        Ok(self.route_ip)
    }
    fn resolve_host<'a>(&'a self, host: &'a str) -> LanProbeFuture<'a, Vec<IpAddr>> {
        self.resolved.lock().unwrap().push(host.to_owned());
        let (names, gate) = (self.names.clone(), self.gate.clone());
        Box::pin(async move {
            if let Some((e, g)) = gate {
                e.notify_one();
                g.notified().await;
            }
            Ok(names)
        })
    }
    fn get_health(&self, target: SocketAddr) -> LanProbeFuture<'_, u16> {
        let to = self.fwd(target);
        Box::pin(async move { SystemLanProbe.get_health(to?).await })
    }
    fn get_health_https<'a>(
        &'a self,
        target: SocketAddr,
        sni: Option<&'a str>,
        ca: Option<&'a str>,
        expected_leaf: Option<&'a str>,
    ) -> LanProbeFuture<'a, (u16, Option<String>)> {
        self.asked.lock().unwrap().push(target);
        let to = self.fwd(target);
        let verify = sni
            .map(str::to_owned)
            .unwrap_or_else(|| target.ip().to_string());
        let ca = ca.map(str::to_owned);
        let expected_leaf = expected_leaf.map(str::to_owned);
        let post_gate = self.post_gate.clone();
        Box::pin(async move {
            let res = SystemLanProbe
                .get_health_https(to?, Some(&verify), ca.as_deref(), expected_leaf.as_deref())
                .await;
            if let Some((e, g)) = post_gate
                && matches!(res, Ok((200, Some(_))))
            {
                e.notify_one();
                g.notified().await;
            }
            res
        })
    }
    fn timeout(&self) -> Duration {
        Duration::from_secs(2)
    }
}

fn validate_leaf(
    ca: &str,
    cert: &str,
    key: &str,
    sans: &[LanAddress],
    now: SystemTime,
) -> pp_net::lan_tls::ValidatedLanTls {
    validate_material(LanTlsMode::PerInstallCa, cert, key, Some(ca), sans, now).unwrap()
}

fn validated_signed(ca: &GeneratedCert, sans: &[&str]) -> pp_net::lan_tls::ValidatedLanTls {
    let now = SystemTime::now();
    let addrs: Vec<_> = sans.iter().map(|s| LanAddress::parse(s).unwrap()).collect();
    let lf = issue_leaf(&ca.cert_pem, ca.key_pem.expose(), &addrs, now, LEAF_D).unwrap();
    validate_leaf(&ca.cert_pem, &lf.cert_pem, lf.key_pem.expose(), &addrs, now)
}

fn issue_signed(ca: &GeneratedCert, sans: &[&str]) -> LanTlsHandle {
    LanTlsHandle::new(validated_signed(ca, sans)).unwrap()
}

fn cfg_port(bind_ip: IpAddr, preferred_port: u16) -> LanListenerConfig {
    LanListenerConfig {
        bind_ip,
        preferred_port,
    }
}

async fn bind_https(l: &LanListenerControl, b: IpAddr, p: u16, tls: LanTlsHandle) -> SocketAddr {
    SocketAddr::new(
        LOOPBACK,
        l.enable_https(cfg_port(b, p), tls)
            .await
            .unwrap()
            .actual_port
            .unwrap(),
    )
}

async fn rebind_new_port(
    lan: &LanListenerControl,
    old_port: u16,
    tls: LanTlsHandle,
) -> LanListenerStatus {
    lan.disable().await.unwrap();
    let hold = std::net::TcpListener::bind((WILDCARD, old_port)).unwrap();
    let next = lan.enable_https(cfg_port(WILDCARD, 0), tls).await.unwrap();
    drop(hold);
    assert_ne!(next.actual_port, Some(old_port));
    next
}

async fn st(l: &LanListenerControl, p: TestProbe, h: Option<&str>, ca: &str) -> LanSelfTestReport {
    l.self_test_with_ca(p, h, Some(ca)).await
}

async fn spawn_gated(
    lan: &LanListenerControl,
    mut probe: TestProbe,
    post: bool,
    ca: &str,
) -> (tokio::task::JoinHandle<LanSelfTestReport>, Arc<Notify>) {
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let pair = Some((Arc::clone(&entered), Arc::clone(&release)));
    if post {
        probe.post_gate = pair;
    } else {
        probe.gate = pair;
    }
    let (l, c) = (lan.clone(), ca.to_owned());
    let mut fut = tokio::spawn(async move { st(&l, probe, Some("bench.local"), &c).await });
    tokio::select! {
        _ = entered.notified() => {}
        done = &mut fut => panic!("probe exited before gate: {done:?}"),
    }
    (fut, release)
}

#[tokio::test]
async fn platform_root_self_test_child() {
    let Ok(ca_path) = std::env::var("PP_T42_ST_CA_PATH") else {
        return;
    };
    let read_env = |k: &str| std::fs::read_to_string(std::env::var(k).unwrap()).unwrap();
    let (ca_pem, cert_pem, key_pem) = (
        std::fs::read_to_string(ca_path).unwrap(),
        read_env("PP_T42_ST_CERT_PATH"),
        read_env("PP_T42_ST_KEY_PATH"),
    );
    let addrs = ["192.0.2.55", "bench.local"].map(|s| LanAddress::parse(s).unwrap());
    let tls = LanTlsHandle::new(validate_leaf(
        &ca_pem,
        &cert_pem,
        &key_pem,
        &addrs,
        SystemTime::now(),
    ))
    .unwrap();
    let gw = start_gw(Arc::default()).await;
    gw.set_lan_auth_ready(Arc::new(AlwaysReady));
    let lan = gw.lan_control();
    let fwd = bind_https(&lan, WILDCARD, 0, tls).await;
    let want_url = format!("https://bench.local:{}", fwd.port());
    for rep in [
        lan.self_test_with_ca(TestProbe::new(fwd), Some("bench.local"), None)
            .await,
        lan.self_test_with(TestProbe::new(fwd), Some("bench.local"))
            .await,
    ] {
        assert_eq!(
            rep.outcome,
            LanSelfTestOutcome::Reachable {
                url: want_url.clone()
            },
            "{rep:?}"
        );
    }
    gw.stop().await.unwrap();
    println!("PP_T42_PLATFORM_ROOT_SELF_TEST_CHILD_OK");
}

#[tokio::test]
async fn ticket_t_42_https_self_test_explicit_and_platform_roots() {
    use LanSelfTestFailure as F;
    use LanSelfTestStage as St;
    let gw_hosts = Arc::new(std::sync::Mutex::new(Vec::new()));
    let gw = start_gw_with_health_hosts(Arc::default(), Arc::clone(&gw_hosts)).await;
    gw.set_lan_auth_ready(Arc::new(AlwaysReady));
    // SAN lists only LAN_IP (no 127.0.0.1) so TestProbe must verify 192.0.2.55.
    let (ca, tls) = issue_tls(&["192.0.2.55"]);
    let (wrong_ca, _) = issue_tls(&["192.0.2.55"]);
    let (lo_ca, lo_tls) = issue_tls(&["127.0.0.1"]);

    let (lan, mk) = (gw.lan_control(), TestProbe::new);
    let fwd = bind_https(&lan, WILDCARD, 0, tls.clone()).await;
    let url = format!("https://{LAN_IP}:{}", fwd.port());
    fn g_url(r: &LanSelfTestReport) -> Option<&str> {
        r.guidance.as_ref().map(|g| g.url.as_str())
    }
    let assert_reachable = |r: &LanSelfTestReport, want: &str| {
        assert_eq!(
            r.outcome,
            LanSelfTestOutcome::Reachable { url: want.into() },
            "{r:?}"
        );
    };
    let ok = st(&lan, mk(fwd), None, &ca.cert_pem).await;
    assert_reachable(&ok, &url);
    assert_eq!(
        plat_fp(fwd, &ca.cert_pem, "192.0.2.55").await,
        tls.info().leaf_fingerprint_sha256
    );

    let fail_reach = |r: &LanSelfTestReport| {
        assert_eq!(r.failure().map(|(s, _)| s), Some(St::Reachability), "{r:?}")
    };
    let fail_tls_io = |r: &LanSelfTestReport| {
        assert!(
            matches!(r.failure(), Some((St::Reachability, F::Io { error, .. })) if !error.is_empty()),
            "{r:?}"
        );
    };
    for ca_opt in [Some(wrong_ca.cert_pem.as_str()), None] {
        let bad = lan.self_test_with_ca(mk(fwd), None, ca_opt).await;
        fail_tls_io(&bad);
        assert_eq!(g_url(&bad), Some(url.as_str()));
    }
    for rep in [
        lan.self_test_with(HttpOnlyProbe(fwd), None).await,
        lan.self_test_with_ca(HttpOnlyProbe(fwd), None, Some(&ca.cert_pem))
            .await,
    ] {
        assert!(
            matches!(
                rep.failure(),
                Some((St::Reachability, F::Io { error, .. })) if error.contains("HTTPS")
            ),
            "{rep:?}"
        );
    }

    #[cfg(target_os = "linux")]
    {
        let now = SystemTime::now();
        let st_ca = generate_ca(now, CA_D).unwrap();
        let st_addrs = [
            LanAddress::parse("192.0.2.55").unwrap(),
            LanAddress::parse("bench.local").unwrap(),
        ];
        let st_leaf = issue_leaf(
            &st_ca.cert_pem,
            st_ca.key_pem.expose(),
            &st_addrs,
            now,
            LEAF_D,
        )
        .unwrap();
        let wr = |s: &str| {
            let mut f = tempfile::NamedTempFile::new().unwrap();
            io::Write::write_all(&mut f, s.as_bytes()).unwrap();
            io::Write::flush(&mut f).unwrap();
            f
        };
        let (ca_f, cert_f, key_f) = (
            wr(&st_ca.cert_pem),
            wr(&st_leaf.cert_pem),
            wr(st_leaf.key_pem.expose()),
        );
        let out = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "ticket_t_42::platform_root_self_test_child",
                "--nocapture",
            ])
            .env("SSL_CERT_FILE", ca_f.path())
            .env_remove("SSL_CERT_DIR")
            .env("PP_T42_ST_CA_PATH", ca_f.path())
            .env("PP_T42_ST_CERT_PATH", cert_f.path())
            .env("PP_T42_ST_KEY_PATH", key_f.path())
            .output()
            .await
            .unwrap();
        let (stdout, stderr) = (
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        assert!(
            out.status.success()
                && stdout.contains("1 passed; 0 failed")
                && stdout.contains("PP_T42_PLATFORM_ROOT_SELF_TEST_CHILD_OK"),
            "stdout={stdout}\nstderr={stderr}"
        );
    }

    lan.disable().await.unwrap();
    let fwd_lo = bind_https(&lan, WILDCARD, 0, lo_tls).await;
    fail_tls_io(&st(&lan, mk(fwd_lo), None, &lo_ca.cert_pem).await);

    lan.disable().await.unwrap();
    let (dns_ca, dns_tls) = issue_tls(&["bench.local"]);
    let d_ca = dns_ca.cert_pem.as_str();
    let fwd = bind_https(&lan, WILDCARD, 0, dns_tls).await;
    let ip_url = format!("https://{LAN_IP}:{}", fwd.port());
    for (raw, canon) in [
        ("Bench.Local.", "bench.local."),
        ("Bench.Local", "bench.local"),
    ] {
        let want_url = format!("https://{canon}:{}", fwd.port());
        let probe = mk(fwd);
        let resolved = Arc::clone(&probe.resolved);
        gw_hosts.lock().unwrap().clear();
        let ok_rep = st(&lan, probe, Some(raw), d_ca).await;
        assert_eq!(resolved.lock().unwrap().as_slice(), [canon]);
        assert_eq!(
            gw_hosts.lock().unwrap().as_slice(),
            [format!("{canon}:{}", fwd.port())]
        );
        assert_reachable(&ok_rep, &want_url);
        assert_eq!(g_url(&ok_rep), Some(want_url.as_str()));
    }
    let _ = plat_fp(fwd, d_ca, "bench.local").await;
    for bad_host in [
        ".",
        "bad..local",
        "-bad.local",
        "*.local",
        "localhost",
        "bench.local:8443",
        "bench.local\r\nEvil: 1",
    ] {
        let p = mk(fwd);
        let asked_names = Arc::clone(&p.resolved);
        let rep = st(&lan, p, Some(bad_host), d_ca).await;
        assert!(
            matches!(rep.failure(), Some((St::Dns, F::DnsFailed { host, .. })) if host == bad_host),
            "{bad_host:?}: {rep:?}"
        );
        assert!(asked_names.lock().unwrap().is_empty(), "{bad_host:?}");
    }
    for host in [None, Some("other.local")] {
        let rep = st(&lan, mk(fwd), host, d_ca).await;
        fail_tls_io(&rep);
        assert_eq!(g_url(&rep), Some(ip_url.as_str()));
    }

    let mut multi = mk(fwd);
    multi.names = vec![LAN_IP, "2001:db8::99".parse().unwrap()];
    fail_reach(&st(&lan, multi, Some("bench.local"), d_ca).await);
    let lb_tgt = SocketAddr::new(LOOPBACK, fwd.port());
    for pair in [vec![LAN_IP, LOOPBACK], vec![LOOPBACK, LAN_IP]] {
        let mut with_lb = mk(fwd);
        with_lb.names = pair.clone();
        let asked = Arc::clone(&with_lb.asked);
        let lb_rep = st(&lan, with_lb, Some("bench.local"), d_ca).await;
        assert_eq!(
            lb_rep.failure(),
            Some((St::Reachability, &F::LoopbackTarget { target: lb_tgt })),
            "{pair:?}"
        );
        assert_eq!(g_url(&lb_rep), Some(ip_url.as_str()), "{pair:?}");
        assert!(asked.lock().unwrap().is_empty(), "{pair:?}");
    }

    // Same-CA different leaf fails fingerprint check before writing HTTP; disabling mid-probe fails Bind/ListenerOff.
    let gw2_hosts = Arc::new(std::sync::Mutex::new(Vec::new()));
    let gw2 = start_gw_with_health_hosts(Arc::default(), Arc::clone(&gw2_hosts)).await;
    gw2.set_lan_auth_ready(Arc::new(AlwaysReady));
    let other_leaf = issue_signed(&dns_ca, &["bench.local"]);
    let other_fwd = bind_https(&gw2.lan_control(), LOOPBACK, 0, other_leaf.clone()).await;
    let fp_rep = st(&lan, mk(other_fwd), Some("bench.local"), d_ca).await;
    assert!(
        matches!(
            fp_rep.failure(),
            Some((St::Reachability, F::Io { error, .. }))
                if error == "TLS peer certificate does not match active listener"
        ),
        "{fp_rep:?}"
    );
    assert!(gw2_hosts.lock().unwrap().is_empty());
    gw2.lan_control().disable().await.unwrap();

    let assert_changed = |r: &LanSelfTestReport, want: LanListenerStatus| {
        assert_eq!(
            r.failure(),
            Some((St::Reachability, &F::ListenerChanged)),
            "{r:?}"
        );
        assert_eq!(r.listener, want);
    };

    let (fut, release) = spawn_gated(&lan, mk(fwd), false, d_ca).await;
    lan.disable().await.unwrap();
    let rebound = bind_https(&gw2.lan_control(), WILDCARD, fwd.port(), other_leaf.clone()).await;
    assert_eq!(rebound.port(), fwd.port());
    release.notify_one();
    let stale = fut.await.unwrap();
    assert_eq!(stale.failure(), Some((St::Bind, &F::ListenerOff)));
    assert!(!stale.listener.enabled);

    // Mid-probe disable + re-enable HTTPS on a new port fails Reachability even when the old probe fails.
    let fail_fwd = bind_https(&lan, WILDCARD, 0, dns_tls_reissue(&dns_ca)).await;
    assert_ne!(fail_fwd.port(), rebound.port());
    gw2.lan_control().disable().await.unwrap();
    let (fut_f, release_f) = spawn_gated(&lan, mk(fail_fwd), false, d_ca).await;
    let switched_a = rebind_new_port(&lan, fail_fwd.port(), other_leaf).await;
    release_f.notify_one();
    let assert_changed_cleared = |r: &LanSelfTestReport, want: LanListenerStatus| {
        assert_changed(r, want);
        assert!(r.lan_address.is_none() && r.guidance.is_none());
    };
    assert_changed_cleared(&fut_f.await.unwrap(), switched_a);

    // Mid-probe disable + re-enable HTTPS after a successful probe also invalidates and drops stale guidance.
    let ok_fwd = SocketAddr::new(LOOPBACK, switched_a.actual_port.unwrap());
    let (fut_o, release_o) = spawn_gated(&lan, mk(ok_fwd), true, d_ca).await;
    let now = SystemTime::now();
    let dual_addrs = ["bench.local", "other.local"].map(|s| LanAddress::parse(s).unwrap());
    let dual_leaf = issue_leaf(d_ca, dns_ca.key_pem.expose(), &dual_addrs, now, LEAF_D).unwrap();
    let rot_tls = LanTlsHandle::new(validate_leaf(
        d_ca,
        &dual_leaf.cert_pem,
        dual_leaf.key_pem.expose(),
        &dual_addrs,
        now,
    ))
    .unwrap();
    let switched_b = rebind_new_port(&lan, ok_fwd.port(), rot_tls.clone()).await;
    release_o.notify_one();
    assert_changed_cleared(&fut_o.await.unwrap(), switched_b);

    // Hot-swapping allowlist or cert mid-probe resets guidance to literal IP instead of keeping the old hostname.
    let rot_fwd = SocketAddr::new(LOOPBACK, switched_b.actual_port.unwrap());
    let rot_ip_url = format!("https://{LAN_IP}:{}", rot_fwd.port());
    let assert_same_ep_ip = |r: &LanSelfTestReport| {
        assert_changed(r, switched_b);
        assert_eq!(r.lan_address, Some(SocketAddr::new(LAN_IP, rot_fwd.port())));
        assert_eq!(g_url(r), Some(rot_ip_url.as_str()));
        assert!(
            !r.guidance
                .as_ref()
                .unwrap()
                .steps
                .iter()
                .any(|s| s.contains("bench.local"))
        );
    };

    let (fut_n, release_n) = spawn_gated(&lan, mk(rot_fwd), true, d_ca).await;
    let (before_info, before_rev) = rot_tls.info_with_revision();
    let narrowed = validate_leaf(
        d_ca,
        &dual_leaf.cert_pem,
        dual_leaf.key_pem.expose(),
        &dual_addrs[1..],
        now,
    );
    rot_tls.swap(narrowed).unwrap();
    let (after_info, after_rev) = rot_tls.info_with_revision();
    assert_eq!(
        (after_info.leaf_fingerprint_sha256, after_rev),
        (before_info.leaf_fingerprint_sha256, before_rev + 1)
    );
    release_n.notify_one();
    assert_same_ep_ip(&fut_n.await.unwrap());
    let fresh_narrow = st(&lan, mk(rot_fwd), Some("bench.local"), d_ca).await;
    assert_eq!(
        fresh_narrow.failure(),
        Some((
            St::Reachability,
            &F::HttpStatus {
                target: SocketAddr::new(LAN_IP, rot_fwd.port()),
                status: 403
            }
        ))
    );
    assert_eq!(g_url(&fresh_narrow), Some(rot_ip_url.as_str()));

    rot_tls
        .swap(validated_signed(&dns_ca, &["bench.local"]))
        .unwrap();
    let (fut_r, release_r) = spawn_gated(&lan, mk(rot_fwd), true, d_ca).await;
    rot_tls
        .swap(validated_signed(&dns_ca, &["other.local"]))
        .unwrap();
    release_r.notify_one();
    assert_same_ep_ip(&fut_r.await.unwrap());
    let fresh_rot = st(&lan, mk(rot_fwd), Some("bench.local"), d_ca).await;
    fail_tls_io(&fresh_rot);
    assert_eq!(g_url(&fresh_rot), Some(rot_ip_url.as_str()));

    // Mid-DNS rebind from 0.0.0.0 to 127.0.0.1 reports Bind/LoopbackBind.
    let (fut_lb, release_lb) = spawn_gated(&lan, mk(rot_fwd), false, d_ca).await;
    lan.disable().await.unwrap();
    let lb_status = lan
        .enable_https(cfg_port(LOOPBACK, 0), dns_tls_reissue(&dns_ca))
        .await
        .unwrap();
    release_lb.notify_one();
    let rebound_lb = fut_lb.await.unwrap();
    assert_eq!(
        rebound_lb.failure(),
        Some((
            St::Bind,
            &F::LoopbackBind {
                address: lb_status.address.unwrap()
            }
        ))
    );
    assert_eq!(rebound_lb.listener, lb_status);
    assert!(rebound_lb.lan_address.is_none() && rebound_lb.guidance.is_none());
    assert_eq!(
        rebound_lb.step(St::Route).unwrap().status,
        LanSelfTestStatus::Skipped
    );
    gw2.stop().await.unwrap();

    // HTTPS preserves an IPv4-mapped IPv6 route for cert SAN verification and URL formatting,
    // while canonicalizing for DNS comparison.
    let mapped_ip = IpAddr::V6(Ipv4Addr::new(192, 0, 2, 55).to_ipv6_mapped());
    let (mapped_ca, mapped_tls) = issue_tls(&["::ffff:192.0.2.55", "bench.local"]);
    lan.disable().await.unwrap();
    let mapped_fwd = bind_https(&lan, WILDCARD, 0, mapped_tls).await;
    let mapped_url = format!("https://[::ffff:192.0.2.55]:{}", mapped_fwd.port());
    let mapped_rep = st(
        &lan,
        mk(mapped_fwd).with_route(mapped_ip),
        None,
        &mapped_ca.cert_pem,
    )
    .await;
    assert_reachable(&mapped_rep, &mapped_url);
    assert_eq!(
        mapped_rep.lan_address,
        Some(SocketAddr::new(mapped_ip, mapped_fwd.port()))
    );
    assert_eq!(g_url(&mapped_rep), Some(mapped_url.as_str()));
    let mapped_dns_rep = st(
        &lan,
        mk(mapped_fwd).with_route(mapped_ip),
        Some("bench.local"),
        &mapped_ca.cert_pem,
    )
    .await;
    assert_reachable(
        &mapped_dns_rep,
        &format!("https://bench.local:{}", mapped_fwd.port()),
    );

    for bind_ip in [WILDCARD, LOOPBACK] {
        lan.disable().await.unwrap();
        let port = lan
            .enable(cfg_port(bind_ip, 0))
            .await
            .unwrap()
            .actual_port
            .unwrap();
        let http_fwd = SocketAddr::new(LOOPBACK, port);
        for rep in [
            lan.self_test_https(None, None).await,
            lan.self_test_with_ca(mk(http_fwd), None, None).await,
        ] {
            assert_eq!(rep.failure(), Some((St::Bind, &F::HttpsNotEnabled)));
        }
    }
    gw.stop().await.unwrap();
}

fn dns_tls_reissue(ca: &GeneratedCert) -> LanTlsHandle {
    issue_signed(ca, &["bench.local"])
}
