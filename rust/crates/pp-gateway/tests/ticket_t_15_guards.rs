//! GRE-454 (T-15-guards): gateway Host, Origin, WebSocket upgrade, Forwarded,
//! Sec-Fetch-Site, CORS, CSP/iframe, bootstrap, capability-scope, and MCP guards
//! across `Gateway::start_rust_only` and `Gateway::start_rust_only_with_network`.

#[path = "../../pp-storage/tests/common/scratch.rs"]
mod scratch;

use axum::body::{Body, to_bytes};
use axum::extract::ws::{Message, WebSocketUpgrade, rejection::WebSocketUpgradeRejection};
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Request, StatusCode};
use axum::response::IntoResponse as _;
use axum::routing::{any, get, post};
use pp_gateway::{
    Gateway, HostReadError, MoonrakerHost, MoonrakerHosts, RustOnlyMode, RustStatus, ServedUi,
    SignOut,
};
use scratch::Scratch;
use std::collections::BTreeMap;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const HTML: &str =
    "<!doctype html><html><head><title>Print Partner</title></head><body></body></html>";
const LEGACY_CSP: &str =
    "frame-src 'none'; object-src 'none'; base-uri 'self'; frame-ancestors 'none'";
const LAN_HOST: &str = "192.0.2.20:8080";
const LAN_ORIG: &str = "http://192.0.2.20:8080";
const LAN_PEER: &str = "192.0.2.10:40000";
const WS_HDRS: &[(&str, &str)] = &[
    ("connection", "Upgrade"),
    ("upgrade", "websocket"),
    ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ=="),
    ("sec-websocket-version", "13"),
];
const REPL_CSP: &str = "default-src 'none';|script-src 'self';|font-src 'self';|img-src 'self';|worker-src 'self';|manifest-src 'self';|frame-src 'none';|object-src 'none';|base-uri 'none';|form-action 'self';|frame-ancestors 'none'";

struct NoHosts;
impl MoonrakerHosts for NoHosts {
    fn read(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<MoonrakerHost>, HostReadError>> + Send>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}
#[derive(Clone, Copy)]
enum Mode {
    Loopback,
    ExplicitNetwork,
}
#[derive(Clone, Copy)]
enum Ui {
    Legacy,
    Replacement,
}

async fn hit_ws(
    State(h): State<Arc<AtomicUsize>>,
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> axum::response::Response {
    h.fetch_add(1, Ordering::SeqCst);
    match ws {
        Ok(ws) => ws.on_upgrade(|mut s| async move {
            let _ = s.send(Message::Close(None)).await;
        }),
        Err(_) => StatusCode::OK.into_response(),
    }
}
async fn hit_ok(State(h): State<Arc<AtomicUsize>>) -> StatusCode {
    h.fetch_add(1, Ordering::SeqCst);
    StatusCode::OK
}
fn no_cors(h: &HeaderMap) {
    assert!(!h.contains_key("access-control-allow-origin"));
    assert!(!h.contains_key("access-control-allow-credentials"));
    assert!(!h.contains_key("access-control-allow-methods"));
}

fn check_repl_csp(csp: &str, ws: &str, body: Option<&[u8]>, net: bool) {
    for req in REPL_CSP.split('|') {
        assert!(csp.contains(req), "missing {req}");
    }
    assert!(csp.contains(ws) && !csp.contains("'unsafe-inline'") && !csp.contains("'unsafe-eval'"));
    assert!(!net || !csp.contains("127.0.0.1"));
    if let Some(b) = body {
        let n = csp
            .split("'nonce-")
            .nth(1)
            .and_then(|s| s.split('\'').next())
            .unwrap();
        assert!(n.len() == 32 && n.bytes().all(|x| x.is_ascii_hexdigit()));
        assert!(csp.contains(&format!("style-src 'self' 'nonce-{n}';")));
        assert!(
            String::from_utf8_lossy(b)
                .contains(&format!("<meta name=\"pp-style-nonce\" nonce=\"{n}\">"))
        );
    } else {
        assert!(csp.contains("style-src 'self';") && !csp.contains("'nonce-"));
    }
}

struct Fx {
    gw: Gateway,
    hits: Arc<AtomicUsize>,
    addr: String,
    host: String,
    orig: String,
    mode: Mode,
    _dir: Scratch,
}

impl Fx {
    async fn start(mode: Mode, ui: Ui) -> Self {
        let dir = Scratch::new("pp-t15-guards-");
        let root = dir.join("site");
        std::fs::create_dir_all(root.join("assets")).unwrap();
        std::fs::write(root.join("index.html"), HTML).unwrap();
        std::fs::write(root.join("assets/app.js"), b"export default 1;").unwrap();
        let js: Arc<[u8]> = Arc::from(&b"export default 1;"[..]);
        let html: Arc<[u8]> = Arc::from(HTML.as_bytes());
        let served = match ui {
            Ui::Legacy => ServedUi::Legacy(root.canonicalize().unwrap()),
            Ui::Replacement => ServedUi::Replacement(Arc::new(BTreeMap::from([
                ("index.html".into(), html),
                ("assets/app.js".into(), js),
            ]))),
        };
        let hits = Arc::new(AtomicUsize::new(0));
        let prod = axum::Router::new()
            .route("/api/v1/plans", any(hit_ok))
            .route("/api/v1/jobs", get(hit_ok))
            .route("/ws/printers", get(hit_ws))
            .route("/ws/jobs/1", get(hit_ws))
            .route("/auth/logout", post(hit_ok))
            .route("/mcp", any(hit_ok))
            .route("/api/v1/mcp", any(hit_ok))
            .route("/jobs/export-direct-3mf", any(hit_ok))
            .route("/api/v1/jobs/export-direct-3mf", any(hit_ok))
            .fallback(hit_ok)
            .with_state(Arc::clone(&hits));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (_tx, rx) = tokio::sync::watch::channel(RustStatus::Ready);
        let net_cfg = RustOnlyMode {
            network: true,
            sign_out: SignOut::KeepsServing,
        };
        let hosts = Arc::new(NoHosts);
        let gw = match mode {
            Mode::Loopback => Gateway::start_rust_only(
                listener,
                served,
                move |_| prod,
                rx,
                hosts,
                SignOut::KeepsServing,
            )
            .unwrap(),
            Mode::ExplicitNetwork => Gateway::start_rust_only_with_network(
                listener,
                net_cfg,
                served,
                move |_| prod,
                rx,
                hosts,
            )
            .unwrap(),
        };
        let (host, orig) = match mode {
            Mode::Loopback => (addr.clone(), format!("http://{addr}")),
            Mode::ExplicitNetwork => (LAN_HOST.into(), LAN_ORIG.into()),
        };
        Self {
            gw,
            hits,
            addr,
            host,
            orig,
            mode,
            _dir: dir,
        }
    }
    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
    fn wp(&self) -> u16 {
        let p: u16 = self.host.rsplit(':').next().unwrap().parse().unwrap();
        if p == 65535 { p - 1 } else { p + 1 }
    }
    fn bs(&mut self) -> String {
        self.gw
            .take_launch_target()
            .unwrap()
            .into_url()
            .strip_prefix(self.gw.origin())
            .unwrap()
            .into()
    }
    async fn cookie(&mut self) -> String {
        let p = self.bs();
        let (st, h, _) = self.call("GET", &p, None, &[]).await;
        assert_eq!(st, 303);
        pp_testkit::session_cookie(h["set-cookie"].to_str().unwrap())
    }
    async fn raw(&self, m: &str, u: &str, hs: &[(&str, &str)]) -> (u16, HeaderMap, Vec<u8>) {
        let mut req = Request::builder()
            .method(m)
            .uri(u)
            .body(Body::empty())
            .unwrap();
        for (k, v) in hs {
            req.headers_mut().append(
                HeaderName::from_bytes(k.as_bytes()).unwrap(),
                HeaderValue::from_str(v).unwrap(),
            );
        }
        let peer = match self.mode {
            Mode::Loopback => "127.0.0.1:40000",
            Mode::ExplicitNetwork => LAN_PEER,
        };
        req.extensions_mut()
            .insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
        let (parts, body) = self.gw.respond(req).await.into_parts();
        (
            parts.status.as_u16(),
            parts.headers,
            to_bytes(body, 1 << 20).await.unwrap().to_vec(),
        )
    }
    async fn call(
        &self,
        m: &str,
        u: &str,
        c: Option<&str>,
        ex: &[(&str, &str)],
    ) -> (u16, HeaderMap, Vec<u8>) {
        let mut h = vec![("host", self.host.as_str()), ("origin", self.orig.as_str())];
        if let Some(c) = c {
            h.push(("cookie", c));
        }
        h.extend_from_slice(ex);
        self.raw(m, u, &h).await
    }
    async fn is(&self, exp: u16, m: &str, u: &str, c: Option<&str>) {
        let (s, h, _) = self.call(m, u, c, &[]).await;
        assert_eq!(s, exp, "{m} {u}");
        no_cors(&h);
    }
    async fn no_hit(&self, m: &str, u: &str, hs: &[(&str, &str)], exp: &[u16]) {
        let before = self.hits();
        let (s, h, _) = self.raw(m, u, hs).await;
        assert!(
            exp.contains(&s) && !h.contains_key("set-cookie") && self.hits() == before,
            "{m} {u}: {s}"
        );
        no_cors(&h);
    }
    async fn bh(&self, m: &str, u: &str, c: &str, hs: &[&str], o: &str) {
        let mut h = vec![("origin", o), ("cookie", c)];
        h.extend(hs.iter().map(|v| ("host", *v)));
        self.no_hit(m, u, &h, &[400, 403]).await;
    }
    async fn x403(&self, m: &str, u: &str, c: Option<&str>, ex: &[(&str, &str)]) {
        let mut h = vec![("host", self.host.as_str())];
        if let Some(c) = c {
            h.extend([("origin", self.orig.as_str()), ("cookie", c)]);
        }
        h.extend_from_slice(ex);
        self.no_hit(m, u, &h, &[403]).await;
    }
    async fn repl_ok(&self, p: &str, c: &str, acc: Option<&str>, ws: &str, html: bool, net: bool) {
        let ex: &[(&str, &str)] = if let Some(a) = acc {
            &[("accept", a)]
        } else {
            &[]
        };
        let (st, h, body) = self.call("GET", p, Some(c), ex).await;
        assert_eq!(st, 200);
        check_repl_csp(
            h["content-security-policy"].to_str().unwrap(),
            ws,
            html.then_some(body.as_slice()),
            net,
        );
        no_cors(&h);
    }
    async fn bad_bs(&self, bs: &str, hs: &[(&str, &str)], tok: &str, exp: &[u16]) {
        let (st, h, b) = self.raw("GET", bs, hs).await;
        assert!(
            exp.contains(&st)
                && !h.contains_key("set-cookie")
                && !String::from_utf8_lossy(&b).contains(tok)
        );
    }
    async fn legacy_ok(&self, p: &str, c: &str, acc: &str) {
        let (st, h, _) = self.call("GET", p, Some(c), &[("accept", acc)]).await;
        assert!(
            st == 200
                && h["content-security-policy"] == LEGACY_CSP
                && h["x-content-type-options"] == "nosniff"
                && h["cache-control"] == "no-store"
                && h["referrer-policy"] == "no-referrer"
        );
        no_cors(&h);
    }
    async fn tcp(&self, raw: &str) -> (u16, String) {
        let mut s = tokio::net::TcpStream::connect(&self.addr).await.unwrap();
        s.write_all(raw.as_bytes()).await.unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            let mut b = [0u8; 1];
            assert!(s.read(&mut b).await.unwrap() > 0);
            head.push(b[0]);
        }
        let txt = String::from_utf8(head).unwrap();
        let st = txt
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        (st, txt)
    }
    async fn ws_tcp(&self, p: &str, orig_hdr: &str, c: &str, st: u16) {
        let h = &self.host;
        let raw = format!(
            "GET {p} HTTP/1.1\r\nHost: {h}\r\n{orig_hdr}Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\nCookie: {c}\r\n\r\n"
        );
        assert_eq!(self.tcp(&raw).await.0, st);
    }
}

#[tokio::test]
async fn ticket_t_15_guards_http_ws_host_origin_cross_site_and_cors() {
    for mode in [Mode::Loopback, Mode::ExplicitNetwork] {
        let mut fx = Fx::start(mode, Ui::Legacy).await;
        let c = fx.cookie().await;
        let (ip, port) = fx.host.rsplit_once(':').unwrap();
        let (port, wp) = (port.to_owned(), fx.wp());
        let (ws, wpo) = (format!("https://{}", fx.host), format!("http://{ip}:{wp}"));

        // 1. Exact Host, DNS rebinding, wrong port, duplicate Host, and absolute-URI authority mismatch.
        let bads = [
            "attacker.example".into(),
            format!("attacker.example:{port}"),
            format!("localhost:{port}"),
            format!("0.0.0.0:{port}"),
            format!("[::]:{port}"),
            format!("user@127.0.0.1:{port}"),
        ];
        for (m, p) in [
            ("GET", "/api/v1/plans"),
            ("POST", "/api/v1/plans"),
            ("GET", "/__runtime"),
            ("POST", "/mcp"),
        ] {
            for bh in &bads {
                fx.bh(m, p, &c, &[bh], &fx.orig).await;
            }
            fx.bh(m, p, &c, &[&fx.host, &fx.host], &fx.orig).await;
            fx.bh(m, p, &c, &[&fx.host, "attacker.example"], &fx.orig)
                .await;
        }
        let wps = match mode {
            Mode::Loopback => vec![
                (format!("127.0.0.1:{wp}"), fx.orig.clone()),
                ("127.0.0.1".into(), fx.orig.clone()),
            ],
            Mode::ExplicitNetwork => vec![
                (format!("192.0.2.20:{wp}"), fx.orig.clone()),
                ("192.0.2.20:99999".into(), "http://192.0.2.20:99999".into()),
                ("192.0.2.20:".into(), "http://192.0.2.20:".into()),
            ],
        };
        for (bh, o) in wps {
            fx.bh("GET", "/api/v1/plans", &c, &[&bh], &o).await;
        }
        for abs in [
            "http://attacker.example/api/v1/plans".into(),
            format!("http://127.0.0.1:{wp}/api/v1/plans"),
            format!("{}/api/v1/plans", fx.orig),
        ] {
            fx.bh("GET", &abs, &c, &[&fx.host], &fx.orig).await;
        }
        let wire = format!(
            "GET http://attacker.example/api/v1/plans HTTP/1.1\r\nHost: {}\r\nOrigin: {}\r\nCookie: {c}\r\nConnection: close\r\n\r\n",
            fx.host, fx.orig
        );
        let h0 = fx.hits();
        assert!(matches!(fx.tcp(&wire).await.0, 400 | 403) && fx.hits() == h0);

        // 2. Exact Origin on POST/PUT/PATCH/DELETE, /auth/logout, /ws/printers, and /ws/jobs/1.
        let bad_os = [
            &[][..],
            &["http://attacker.example"],
            &["null"],
            &[""],
            &[ws.as_str()],
            &[wpo.as_str()],
            &[fx.orig.as_str(), fx.orig.as_str()],
            &[fx.orig.as_str(), "http://attacker.example"],
        ];
        for (m, p, is_ws) in [
            ("POST", "/api/v1/plans", false),
            ("PUT", "/api/v1/plans", false),
            ("PATCH", "/api/v1/plans", false),
            ("DELETE", "/api/v1/plans", false),
            ("POST", "/auth/logout", false),
            ("GET", "/ws/printers", true),
            ("GET", "/ws/jobs/1", true),
        ] {
            for os in bad_os {
                let mut h = vec![("host", fx.host.as_str()), ("cookie", &c)];
                if is_ws {
                    h.extend_from_slice(WS_HDRS);
                }
                h.extend(os.iter().map(|o| ("origin", *o)));
                fx.no_hit(m, p, &h, &[403]).await;
            }
        }
        fx.is(200, "GET", "/__runtime", Some(&c)).await;
        for p in ["/ws/printers", "/ws/jobs/1"] {
            for ol in [
                "".into(),
                "Origin: http://attacker.example\r\n".into(),
                format!("Origin: https://{}\r\n", fx.host),
            ] {
                let h0 = fx.hits();
                fx.ws_tcp(p, &ol, &c, 403).await;
                assert_eq!(fx.hits(), h0);
            }
        }

        // 3. Sec-Fetch-Site: cross-site refused on explicit network listener, and CORS non-reflection.
        if matches!(mode, Mode::ExplicitNetwork) {
            let cs = [("sec-fetch-site", "cross-site")];
            let ws_cs: Vec<_> = cs.into_iter().chain(WS_HDRS.iter().copied()).collect();
            for (m, p) in [
                ("GET", "/"),
                ("GET", "/api/v1/plans"),
                ("POST", "/api/v1/plans"),
            ] {
                fx.x403(m, p, Some(&c), &cs).await;
            }
            fx.x403("GET", "/ws/printers", Some(&c), &ws_cs).await;
            fx.x403("POST", "/mcp", None, &cs).await;
            fx.x403("GET", "/api/v1/mcp", None, &cs).await;
            fx.x403(
                "GET",
                "/api/v1/plans",
                Some(&c),
                &[("sec-fetch-site", "same-origin"), cs[0]],
            )
            .await;
            for site in ["same-origin", "none"] {
                let (s, h, _) = fx
                    .call(
                        "GET",
                        "/api/v1/plans",
                        Some(&c),
                        &[("sec-fetch-site", site)],
                    )
                    .await;
                assert_eq!(s, 200);
                no_cors(&h);
            }
        }
        for m in ["GET", "POST", "OPTIONS"] {
            let mut h = vec![
                ("host", fx.host.as_str()),
                ("origin", "http://attacker.example"),
                ("cookie", &c),
            ];
            if m == "OPTIONS" {
                h.extend([
                    ("access-control-request-method", "POST"),
                    ("access-control-request-headers", "content-type"),
                ]);
            }
            fx.no_hit(m, "/api/v1/plans", &h, &[403]).await;
        }

        // 4. Control: same-origin HTTP & TCP WS upgrades succeed and emit no CORS headers.
        let mut expected = fx.hits();
        for m in ["GET", "POST", "PUT", "PATCH", "DELETE"] {
            fx.is(200, m, "/api/v1/plans", Some(&c)).await;
            expected += 1;
            assert_eq!(fx.hits(), expected);
        }
        let oh = format!("Origin: {}\r\n", fx.orig);
        for p in ["/ws/printers", "/ws/jobs/1"] {
            fx.ws_tcp(p, &oh, &c, 101).await;
            expected += 1;
            assert_eq!(fx.hits(), expected);
        }
        let opt = [("access-control-request-method", "POST")];
        let (s, h, _) = fx.call("OPTIONS", "/api/v1/plans", Some(&c), &opt).await;
        assert_eq!(s, 200);
        no_cors(&h);
        fx.gw.stop().await.unwrap();
    }
}

#[tokio::test]
async fn ticket_t_15_guards_forwarded_csp_bootstrap_scope_retired_3mf_and_mcp_boundaries() {
    for mode in [Mode::Loopback, Mode::ExplicitNetwork] {
        // 1. Replacement UI CSP, unauth 401 on UI/assets, and Forwarded header behavior.
        {
            let mut fx = Fx::start(mode, Ui::Replacement).await;
            for p in ["/", "/today", "/assets/app.js"] {
                assert_eq!(
                    fx.call("GET", p, None, &[("accept", "text/html")]).await.0,
                    401
                );
            }
            let c = fx.cookie().await;
            let (ws, net) = (
                format!("connect-src 'self' ws://{}/ws/printers;", fx.host),
                matches!(mode, Mode::ExplicitNetwork),
            );
            for p in ["/", "/today", "/builds/12/history"] {
                fx.repl_ok(p, &c, Some("text/html"), &ws, true, net).await;
            }
            fx.repl_ok("/assets/app.js", &c, None, &ws, false, net)
                .await;

            let fwds = [
                ("forwarded", "host=attacker.example;proto=https"),
                ("x-forwarded-host", "attacker.example"),
                ("x-forwarded-proto", "https"),
                ("x-forwarded-for", "203.0.113.9"),
            ];
            match mode {
                Mode::Loopback => {
                    let (hs, h0, o0) = (
                        format!("https://{}", fx.host),
                        fx.host.as_str(),
                        fx.orig.as_str(),
                    );
                    let xfh = fwds[1];
                    fx.no_hit(
                        "GET",
                        "/api/v1/plans",
                        &[
                            ("host", "attacker.example"),
                            xfh,
                            ("origin", o0),
                            ("cookie", &c),
                        ],
                        &[400],
                    )
                    .await;
                    fx.no_hit(
                        "POST",
                        "/api/v1/plans",
                        &[("host", h0), ("origin", &hs), fwds[2], ("cookie", &c)],
                        &[403],
                    )
                    .await;
                    fx.no_hit(
                        "POST",
                        "/api/v1/plans",
                        &[
                            ("host", h0),
                            ("origin", "http://attacker.example"),
                            fwds[0],
                            xfh,
                            ("cookie", &c),
                        ],
                        &[403],
                    )
                    .await;
                    let mut h = vec![("accept", "text/html")];
                    h.extend_from_slice(&fwds);
                    let (st, rh, _) = fx.call("GET", "/", Some(&c), &h).await;
                    let csp = rh["content-security-policy"].to_str().unwrap();
                    assert!(
                        st == 200
                            && csp.contains(&ws)
                            && !csp.contains("attacker.example")
                            && !csp.contains("wss://")
                    );
                    no_cors(&rh);
                }
                Mode::ExplicitNetwork => {
                    for f in fwds {
                        for (m, p, uc) in [
                            ("GET", "/", true),
                            ("GET", "/api/v1/plans", true),
                            ("POST", "/api/v1/plans", true),
                            ("POST", "/mcp", false),
                            ("GET", "/api/v1/mcp", false),
                        ] {
                            fx.x403(m, p, uc.then_some(c.as_str()), &[f]).await;
                        }
                    }
                }
            }
            fx.gw.stop().await.unwrap();
        }

        // 2. Legacy UI CSP, Bootstrap one-time isolation, unauth 401s, retired 3MF 410, and MCP bypass boundary.
        let mut fx = Fx::start(mode, Ui::Legacy).await;
        let bs = fx.bs();
        let tok = bs.split_once("token=").unwrap().1.to_owned();
        fx.bad_bs(&bs, &[("host", "attacker.example")], &tok, &[400, 403])
            .await;
        fx.bad_bs(
            &bs,
            &[("host", &fx.host), ("origin", "http://attacker.example")],
            &tok,
            &[403],
        )
        .await;
        if matches!(mode, Mode::ExplicitNetwork) {
            fx.x403("GET", &bs, None, &[("sec-fetch-site", "cross-site")])
                .await;
        }
        for m in ["POST", "PUT", "DELETE"] {
            fx.no_hit(m, &bs, &[("host", &fx.host)], &[403]).await;
            fx.is(401, m, &bs, None).await;
        }
        let (st, h, _) = fx.call("GET", &bs, None, &[("accept", "text/html")]).await;
        let sc = h["set-cookie"].to_str().unwrap();
        assert!(
            st == 303
                && h["location"] == "/"
                && sc.contains("HttpOnly")
                && sc.contains("SameSite=Strict")
                && !sc.contains(&tok)
        );
        let c = pp_testkit::session_cookie(sc);
        fx.is(401, "GET", &bs, None).await;

        let tcp_bs = fx.gw.bootstrap_minter().mint().unwrap().into_url();
        let tp = tcp_bs.strip_prefix(fx.gw.origin()).unwrap();
        let req = format!(
            "GET {tp} HTTP/1.1\r\nHost: {}\r\nOrigin: {}\r\nConnection: close\r\n\r\n",
            fx.host, fx.orig
        );
        let (tcp_st, tcp_head) = fx.tcp(&req).await;
        assert!(
            tcp_st == 303 && tcp_head.contains("SameSite=Strict") && tcp_head.contains("HttpOnly")
        );

        for (p, acc) in [
            ("/", "text/html"),
            ("/plans", "text/html"),
            ("/plans/42/studio", "text/html"),
            ("/assets/app.js", "*/*"),
        ] {
            fx.legacy_ok(p, &c, acc).await;
        }
        for (m, p) in [
            ("GET", "/__runtime"),
            ("POST", "/auth/logout"),
            ("GET", "/api/v1/plans"),
            ("POST", "/api/v1/plans"),
            ("GET", "/api/v1/jobs"),
            ("POST", "/jobs/export-direct-3mf"),
            ("POST", "/api/v1/jobs/export-direct-3mf"),
        ] {
            fx.is(401, m, p, None).await;
        }
        for p in ["/jobs/export-direct-3mf", "/api/v1/jobs/export-direct-3mf"] {
            let (st, h, body) = fx.call("POST", p, Some(&c), &[]).await;
            assert!(st == 410 && h["cache-control"] == "no-store");
            no_cors(&h);
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&body).unwrap()["code"],
                "direct_3mf_job_retired"
            );
        }
        assert_eq!(fx.hits(), 0);
        for p in ["/mcp/", "/api/v1/mcp/", "/MCP", "/api/v1/mcp/sessions"] {
            fx.is(401, "GET", p, None).await;
        }
        assert_eq!(fx.hits(), 0);
        for p in ["/mcp", "/api/v1/mcp"] {
            assert_eq!(fx.raw("POST", p, &[("host", &fx.host)]).await.0, 200);
        }
        assert_eq!(fx.hits(), 2);
        fx.gw.stop().await.unwrap();
    }
}
