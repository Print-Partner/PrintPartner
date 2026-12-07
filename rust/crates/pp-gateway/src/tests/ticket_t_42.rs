#![cfg(test)]
//! GRE-378: Optional LAN HTTPS gateway lifecycle, admission, CSP, and self-test.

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
    DEFAULT_CA_VALIDITY_DAYS as CA_DAYS, DEFAULT_LEAF_VALIDITY_DAYS as LEAF_DAYS, GeneratedCert,
    LanAddress, LanTlsHandle, LanTlsMode, connect_tls_explicit_root, connect_tls_with_config,
    generate_ca, issue_leaf, platform_root_client_config, validate_material,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, future::Future, io, net::*, pin::Pin, time::*};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const WILDCARD: IpAddr = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
const LAN_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 55));

struct AlwaysReady;
impl LanAuthReady for AlwaysReady {
    fn ready(&self) -> Pin<Box<dyn Future<Output = Result<bool, LanAuthCheckError>> + Send>> {
        Box::pin(async { Ok(true) })
    }
}

struct ForwardProbe(SocketAddr);
impl LanSelfTestProbe for ForwardProbe {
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
    fn get_health_https<'a>(
        &'a self,
        _: SocketAddr,
        server_name: Option<&'a str>,
        ca: Option<&'a str>,
    ) -> LanProbeFuture<'a, u16> {
        let (to, host, ca) = (
            self.0,
            server_name.map(str::to_owned),
            ca.map(str::to_owned),
        );
        Box::pin(async move {
            SystemLanProbe
                .get_health_https(to, host.as_deref(), ca.as_deref())
                .await
        })
    }
    fn timeout(&self) -> Duration {
        Duration::from_secs(2)
    }
}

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

async fn start_gw() -> Gateway {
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
    let prod = move |_| {
        axum::Router::new()
            .route("/api/v1/echo", echo.clone())
            .route("/ws/live", live.clone())
            .route("/health", route_get(|| async { "ok" }))
    };
    Gateway::start_rust_only(l, ui, prod, st, Arc::new(NoHosts), SignOut::EndsRuntime).unwrap()
}

async fn ws_upgrade<S: AsyncReadExt + AsyncWriteExt + Unpin>(
    s: &mut S,
    host: &str,
    origin: &str,
    ck: &str,
) {
    let req = format!(
        "GET /ws/live HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\nCookie: {ck}\r\n\
         Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let b = s.read_u8().await.unwrap();
        head.push(b);
    }
    let text = String::from_utf8(head).unwrap();
    assert!(text.lines().next().unwrap().contains(" 101 "), "{text}");
}

fn issue_tls(sans: &[&str]) -> (GeneratedCert, LanTlsHandle) {
    let now = SystemTime::now();
    let ca = generate_ca(now, CA_DAYS).unwrap();
    let addrs: Vec<_> = sans.iter().map(|s| LanAddress::parse(s).unwrap()).collect();
    let leaf = issue_leaf(&ca.cert_pem, ca.key_pem.expose(), &addrs, now, LEAF_DAYS).unwrap();
    let mode = LanTlsMode::PerInstallCa;
    let key = leaf.key_pem.expose();
    let v = validate_material(mode, &leaf.cert_pem, key, Some(&ca.cert_pem), &addrs, now).unwrap();
    (ca, LanTlsHandle::new(v).unwrap())
}

struct Tls<'a>(SocketAddr, &'a str, String);
impl Tls<'_> {
    async fn call(
        &self,
        sni: &str,
        h: &str,
        m: &str,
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
        let mut b = hyper::Request::builder()
            .method(m.parse::<Method>().unwrap())
            .uri(p)
            .header("host", h);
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
        let (st, _, body) = self.call("127.0.0.1", &self.2, "GET", p, ck, None).await;
        (st, body)
    }
    async fn post(&self, h: &str, ck: &str, orig: &str) -> StatusCode {
        self.call(
            "bench.local",
            h,
            "POST",
            "/api/v1/echo",
            Some(ck),
            Some(orig),
        )
        .await
        .0
    }
}

fn cfg(bind_ip: IpAddr) -> LanListenerConfig {
    LanListenerConfig {
        bind_ip,
        preferred_port: 0,
    }
}

#[tokio::test]
async fn ticket_t_42_https_enable_runtime_csp_and_guards() {
    let mut gw = start_gw().await;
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
    let (_ca2, other) = issue_tls(&["127.0.0.1"]);
    let r2 = lan.enable_https(cfg(LOOPBACK), other).await;
    assert!(matches!(r2, Err(LanError::Reconfigure { current }) if current == on));

    let addr = on.address.unwrap();
    let (ck, ip_h) = (gw.test_session().await, addr.to_string());
    let t = Tls(addr, &ca.cert_pem, ip_h.clone());
    let (st, body) = t.ip("/__runtime", Some(&ck)).await;
    assert_eq!(st, StatusCode::OK);
    assert!(!std::str::from_utf8(&body).unwrap().contains("PRIVATE KEY"));
    let rt: Value = serde_json::from_slice(&body).unwrap();
    let tj = &rt["lan"]["tls"];
    assert_eq!(rt["lan"]["enabled"], true);
    assert_eq!(rt["lan"]["https"], true);
    assert_eq!(tj["mode"], "per_install_ca");
    assert_eq!(tj["manual_trust_required"], true);
    assert_eq!(
        tj["leaf_fingerprint_sha256"],
        tls.info().leaf_fingerprint_sha256
    );
    assert_eq!(
        tj["ca_fingerprint_sha256"],
        json!(tls.info().ca_fingerprint_sha256)
    );

    for (sni, h, canon) in [
        ("127.0.0.1", ip_h.as_str(), ip_h.as_str()),
        ("bench.local", "bench.local:443", "bench.local"),
    ] {
        let (st, hd, _) = t.call(sni, h, "GET", "/", Some(&ck), None).await;
        let csp = hd.get("content-security-policy").unwrap().to_str().unwrap();
        assert_eq!(st, StatusCode::OK);
        assert!(
            csp.contains(&format!("connect-src 'self' wss://{canon}/ws/printers")),
            "{csp}"
        );
        assert!(!csp.contains(&format!("ws://{canon}")), "{csp}");
    }

    assert_eq!(
        t.post("bench.local", &ck, "https://bench.local:443").await,
        StatusCode::OK
    );
    assert_eq!(
        t.post("bench.local", &ck, "http://bench.local").await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        t.post("evil.local", &ck, "https://evil.local").await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        t.ip("/__desktop/bootstrap?token=x", None).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(t.ip("/__runtime", None).await.0, StatusCode::UNAUTHORIZED);

    let lb_h = gw.origin().strip_prefix("http://").unwrap().to_owned();
    let mut lb_ws = TcpStream::connect(&lb_h).await.unwrap();
    ws_upgrade(&mut lb_ws, &lb_h, gw.origin(), &ck).await;
    let tcp_ws = TcpStream::connect(addr).await.unwrap();
    let (mut lan_ws, _) = connect_tls_explicit_root(tcp_ws, Some(&ca.cert_pem), "127.0.0.1")
        .await
        .unwrap();
    ws_upgrade(&mut lan_ws, &ip_h, &format!("https://{ip_h}"), &ck).await;
    let (_, rt_body) = t.ip("/__runtime", Some(&ck)).await;
    let rt: Value = serde_json::from_slice(&rt_body).unwrap();
    assert_eq!(rt["gateway"]["active_upgrades"], 2);

    let mut stalled_to = TcpStream::connect(addr).await.unwrap();
    assert_eq!(t.ip("/health", None).await.0, StatusCode::OK);
    let mut buf = [0u8; 8];
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(7), stalled_to.read(&mut buf)).await,
        Ok(Ok(0) | Err(_))
    ));
    let _stalled = TcpStream::connect(addr).await.unwrap();
    let stop = lan.disable();
    tokio::time::timeout(Duration::from_millis(1500), stop)
        .await
        .expect("fast")
        .unwrap();
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(1), lan_ws.read(&mut buf)).await,
        Ok(Ok(0) | Err(_))
    ));
    assert_eq!(
        (lan.status(), lan.tls_info()),
        (LanListenerStatus::OFF, None)
    );
    let r = handle(
        State(gw.state.clone()),
        get(&gw, "/__runtime", Some(&ck), None),
    )
    .await;
    assert_eq!(r.status(), StatusCode::OK);
    let rt: Value =
        serde_json::from_slice(&r.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(rt.get("lan").is_none(), "{rt}");
    assert_eq!(rt["gateway"]["active_upgrades"], 1);
    lb_ws.write_all(&[0x89, 0x80, 0, 0, 0, 0]).await.unwrap();
    let mut pong = [0u8; 2];
    tokio::time::timeout(Duration::from_secs(1), lb_ws.read_exact(&mut pong))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pong, [0x8a, 0x00]);
    drop(lb_ws);
    gw.stop().await.unwrap();
}

#[tokio::test]
async fn ticket_t_42_https_self_test_explicit_and_platform_roots() {
    let gw = start_gw().await;
    gw.set_lan_auth_ready(Arc::new(AlwaysReady));
    let (ca, tls) = issue_tls(&["127.0.0.1", "192.0.2.55"]);
    let (wrong_ca, _) = issue_tls(&["127.0.0.1"]);

    let lan = gw.lan_control();
    let st = lan.enable_https(cfg(WILDCARD), tls.clone()).await.unwrap();
    let port = st.actual_port.unwrap();
    let (fwd, url) = (
        SocketAddr::new(LOOPBACK, port),
        format!("https://{LAN_IP}:{port}"),
    );
    let ok = lan
        .self_test_with_ca(ForwardProbe(fwd), None, Some(&ca.cert_pem))
        .await;
    assert!(ok.is_reachable() && ok.outcome == LanSelfTestOutcome::Reachable { url: url.clone() });

    let plat_cfg = platform_root_client_config(Some(&ca.cert_pem)).unwrap();
    let (_, fp) = connect_tls_with_config(
        TcpStream::connect(fwd).await.unwrap(),
        plat_cfg,
        "127.0.0.1",
    )
    .await
    .unwrap();
    assert_eq!(
        fp.as_deref(),
        Some(tls.info().leaf_fingerprint_sha256.as_str())
    );

    for ca_opt in [Some(wrong_ca.cert_pem.as_str()), None] {
        let bad = lan.self_test_with_ca(ForwardProbe(fwd), None, ca_opt).await;
        assert!(!bad.is_reachable());
        assert_eq!(
            bad.failure().map(|(s, _)| s),
            Some(LanSelfTestStage::Reachability)
        );
        assert_eq!(
            bad.guidance.as_ref().map(|g| g.url.as_str()),
            Some(url.as_str())
        );
    }
    let http_only = lan
        .self_test_with_ca(HttpOnlyProbe(fwd), None, Some(&ca.cert_pem))
        .await;
    assert_eq!(
        http_only.failure().map(|(s, _)| s),
        Some(LanSelfTestStage::Reachability)
    );

    lan.disable().await.unwrap();
    let (dns_ca, dns_tls) = issue_tls(&["bench.local"]);
    let st = lan.enable_https(cfg(WILDCARD), dns_tls).await.unwrap();
    let port = st.actual_port.unwrap();
    let (fwd, dns_url) = (
        SocketAddr::new(LOOPBACK, port),
        format!("https://bench.local:{port}"),
    );
    let ok_dns = lan
        .self_test_with_ca(
            ForwardProbe(fwd),
            Some("bench.local"),
            Some(&dns_ca.cert_pem),
        )
        .await;
    assert_eq!(
        ok_dns.outcome,
        LanSelfTestOutcome::Reachable {
            url: dns_url.clone()
        }
    );
    assert_eq!(
        ok_dns.guidance.as_ref().map(|g| g.url.as_str()),
        Some(dns_url.as_str())
    );
    let dns_cfg = platform_root_client_config(Some(&dns_ca.cert_pem)).unwrap();
    assert!(
        connect_tls_with_config(
            TcpStream::connect(fwd).await.unwrap(),
            dns_cfg,
            "bench.local"
        )
        .await
        .is_ok()
    );
    for host in [None, Some("other.local")] {
        let bad_dns = lan
            .self_test_with_ca(ForwardProbe(fwd), host, Some(&dns_ca.cert_pem))
            .await;
        assert_eq!(
            bad_dns.failure().map(|(s, _)| s),
            Some(LanSelfTestStage::Reachability)
        );
    }

    lan.disable().await.unwrap();
    let st = lan.enable(cfg(WILDCARD)).await.unwrap();
    let http_fwd = SocketAddr::new(LOOPBACK, st.actual_port.unwrap());
    for rep in [
        lan.self_test_https(None, None).await,
        lan.self_test_with_ca(ForwardProbe(http_fwd), None, None)
            .await,
    ] {
        assert_eq!(
            rep.failure(),
            Some((LanSelfTestStage::Bind, &LanSelfTestFailure::HttpsNotEnabled))
        );
    }
    gw.stop().await.unwrap();
}
