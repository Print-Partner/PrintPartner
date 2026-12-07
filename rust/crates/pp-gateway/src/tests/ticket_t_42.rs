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
    let prod = move |_| {
        axum::Router::new()
            .route("/api/v1/echo", echo.clone())
            .route("/ws/live", live.clone())
            .route("/ws/blocked", blocked.clone())
            .route("/health", route_get(|| async { "ok" }))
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
