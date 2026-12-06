//! GRE-454 (T-15-guards): real `pp-api` MCP and product router admission proofs
//! across loopback and `NetworkAdmission` (explicit headless listener) modes.

use super::*;
use crate::NetworkAdmission;
use crate::accepted::AcceptedHttpConfig;
use crate::admin::AdminHttpConfig;
use crate::auth::{AuthHttpConfig, CookieTransport, ProviderClient, ResetMailer, auth_router};
use crate::builds::{BuildHttpConfig, build_router};
use crate::catalog::{CatalogHttpConfig, admit_catalog_routes};
use crate::drafts::{DraftHttpConfig, draft_router};
use crate::jobs::{JobsHttpConfig, jobs_router};
use crate::printer_stream::{PrinterStream, printer_stream_router};
use crate::serving::Serving as TestServing;
use crate::settings::settings_router;
use axum::body::{Body, to_bytes};
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Request};
use axum::middleware::{self, Next};
use axum::{Router, response::Response};
use http_body::Body as _;
use pp_storage::auth::{AuthPolicy, FirstUserTenant, RegistrationPolicy, SessionTenantPolicy};
use pp_storage::{Limits, WriterOwner};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower::ServiceExt;

const LAN_HOST: &str = "192.0.2.20:8080";
const LAN_ORIG: &str = "http://192.0.2.20:8080";
const LAN_PEER: &str = "192.0.2.10:40000";
const WS_HDRS: &[(&str, &str)] = &[
    ("connection", "Upgrade"),
    ("upgrade", "websocket"),
    ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ=="),
    ("sec-websocket-version", "13"),
];
const PROD: &[&str] = &[
    "/api/v1/plans",
    "/api/v1/jobs",
    "/api/v1/sources",
    "/settings/date-format",
    "/api/v2/plans/1/drafts",
];
const SPOOF: &[(&str, &str)] = &[
    ("forwarded", "host=attacker.example;proto=https"),
    ("x-forwarded-proto", "https"),
    ("x-forwarded-for", "203.0.113.9"),
    ("sec-fetch-site", "cross-site"),
];

fn no_cors(h: &HeaderMap) {
    assert!(!h.contains_key("access-control-allow-origin"));
    assert!(!h.contains_key("access-control-allow-credentials"));
    assert!(!h.contains_key("access-control-allow-methods"));
}
fn pol() -> AuthPolicy {
    AuthPolicy {
        registration: RegistrationPolicy::FirstAccountOnly,
        first_user: FirstUserTenant::NewUser,
        session_tenant: SessionTenantPolicy::SingleAccountDefault,
    }
}
fn with_net(r: Router) -> Router {
    r.layer(middleware::from_fn(
        |mut req: Request<Body>, next: Next| async move {
            req.extensions_mut().insert(NetworkAdmission {
                origin: LAN_ORIG.into(),
                host: LAN_HOST.into(),
            });
            next.run(req).await
        },
    ))
}

struct Cx<'a> {
    r: Router,
    peer: &'a str,
    h: &'a str,
    o: &'a str,
    c: &'a str,
}

impl Cx<'_> {
    fn mk(&self, m: &str, u: &str, hs: &[(&str, &str)], b: &str) -> Request<Body> {
        let mut req = Request::builder()
            .method(m)
            .uri(u)
            .body(Body::from(b.to_owned()))
            .unwrap();
        for (k, v) in hs {
            req.headers_mut().append(
                HeaderName::from_bytes(k.as_bytes()).unwrap(),
                HeaderValue::from_str(v).unwrap(),
            );
        }
        req.extensions_mut()
            .insert(ConnectInfo(self.peer.parse::<SocketAddr>().unwrap()));
        req
    }
    async fn hit(
        &self,
        m: &str,
        u: &str,
        hs: &[(&str, &str)],
        b: &str,
    ) -> (u16, HeaderMap, Vec<u8>) {
        let resp: Response = self.r.clone().oneshot(self.mk(m, u, hs, b)).await.unwrap();
        let (st, hdrs) = (resp.status().as_u16(), resp.headers().clone());
        no_cors(&hdrs);
        assert!(!hdrs.contains_key("mcp-session-id"));
        (
            st,
            hdrs,
            to_bytes(resp.into_body(), 1 << 20).await.unwrap().to_vec(),
        )
    }
    async fn std(
        &self,
        exp: u16,
        m: &str,
        u: &str,
        ex: &[(&str, &str)],
        b: &str,
    ) -> (HeaderMap, Vec<u8>) {
        let mut hs = vec![
            ("host", self.h),
            ("origin", self.o),
            ("content-type", "application/json"),
        ];
        if !self.c.is_empty() {
            hs.push(("cookie", self.c));
        }
        hs.extend_from_slice(ex);
        let (st, hdrs, body) = self.hit(m, u, &hs, b).await;
        assert_eq!(st, exp, "{m} {u}");
        (hdrs, body)
    }
    async fn mcp(&self, exp: u16, m: &str, u: &str, hs_ex: &[(&str, &str)], b: &str) {
        let mut hs = Vec::with_capacity(hs_ex.len() + 3);
        if !hs_ex.iter().any(|(k, _)| *k == "host") {
            hs.push(("host", self.h));
        }
        hs.extend([
            ("content-type", "application/json"),
            ("accept", "application/json, text/event-stream"),
        ]);
        hs.extend_from_slice(hs_ex);
        assert_eq!(self.hit(m, u, &hs, b).await.0, exp, "{m} {u}");
    }
    async fn bh(&self, u: &str, bh: &str) {
        assert_eq!(
            self.hit(
                "GET",
                u,
                &[("host", bh), ("origin", self.o), ("cookie", self.c)],
                ""
            )
            .await
            .0,
            403
        );
    }
    async fn mcp_ok(&self, p: &str, oo: Option<&str>, ah: (&str, &str), b: &str) -> String {
        let mut hs = vec![
            ("host", self.h),
            ah,
            ("content-type", "application/json"),
            ("accept", "application/json, text/event-stream"),
        ];
        if let Some(ov) = oo {
            hs.push(("origin", ov));
        }
        let (st, rh, ans) = read_mcp_answer(&self.r, self.mk("POST", p, &hs, b)).await;
        assert!(st == 200 && ans["result"]["capabilities"]["tools"].is_object());
        no_cors(&rh);
        rh["mcp-session-id"].to_str().unwrap().to_owned()
    }
    async fn dup_h(&self, p: &str) {
        let hs = [
            ("host", self.h),
            ("host", "attacker.example"),
            ("origin", self.o),
            ("cookie", self.c),
        ];
        self.f("GET", p, &hs, "").await;
    }
    async fn f(&self, m: &str, u: &str, hs: &[(&str, &str)], b: &str) {
        assert_eq!(self.hit(m, u, hs, b).await.0, 403);
    }
}

async fn read_mcp_answer(r: &Router, req: Request<Body>) -> (u16, HeaderMap, Value) {
    let resp: Response = r.clone().oneshot(req).await.unwrap();
    let (st, hdrs) = (resp.status().as_u16(), resp.headers().clone());
    let (mut stream, mut text) = (resp.into_body(), String::new());
    loop {
        if let Some(d) = text
            .split_inclusive('\n')
            .filter(|l| l.ends_with('\n'))
            .filter_map(|l| l.strip_prefix("data:"))
            .map(str::trim)
            .find(|d| !d.is_empty())
        {
            return (st, hdrs, serde_json::from_str(d).unwrap());
        }
        match tokio::time::timeout(
            Duration::from_secs(2),
            std::future::poll_fn(|cx| std::pin::Pin::new(&mut stream).poll_frame(cx)),
        )
        .await
        {
            Ok(Some(Ok(f))) => {
                if let Ok(d) = f.into_data() {
                    text.push_str(&String::from_utf8_lossy(&d));
                }
            }
            _ => break,
        }
    }
    (st, hdrs, serde_json::from_str(&text).unwrap_or(Value::Null))
}

async fn tcp_ws(addr: &str, origin_line: &str, cookie: &str, expected: &str) {
    let mut sock = tokio::net::TcpStream::connect(addr).await.unwrap();
    let raw = format!(
        "GET /ws/printers HTTP/1.1\r\nHost: {addr}\r\n{origin_line}Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\nCookie: {cookie}\r\n\r\n"
    );
    sock.write_all(raw.as_bytes()).await.unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut b = [0u8; 1];
        sock.read_exact(&mut b).await.unwrap();
        head.push(b[0]);
    }
    assert!(String::from_utf8(head).unwrap().starts_with(expected));
}

struct Fx {
    origin: String,
    host: String,
    router: Option<Router>,
    stream: PrinterStream,
    serving: Option<TestServing>,
    owner: Option<Arc<Mutex<WriterOwner>>>,
    _dir: crate::scratch::Scratch,
}

impl Fx {
    async fn start() -> Self {
        let dir = crate::scratch::Scratch::new("pp-api-t15-prod-");
        let owner = Arc::new(Mutex::new(
            WriterOwner::open(&dir, Limits::default()).unwrap().0,
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = listener.local_addr().unwrap().to_string();
        let origin = format!("http://{host}");
        let (p, stream) = (pol(), PrinterStream::new(Duration::from_secs(15)));
        stream.publish(vec![]);
        let router = {
            let g = owner.lock().unwrap();
            let reads = Arc::new(g.source_reads().unwrap());
            let ac = g.rebuild_auth_with_policy(p, Default::default()).unwrap();
            let auth_cfg =
                AuthHttpConfig::new(&origin, CookieTransport::LoopbackHttp, false, None, false)
                    .unwrap();
            let mcp_cfg = McpHttpConfig::from_startup(&origin, "default", Some("1"))
                .unwrap()
                .explicit_listener(true);
            auth_router(
                auth_cfg,
                ac.clone(),
                ProviderClient::new(None, None).unwrap(),
                ResetMailer::disabled(),
            )
            .merge(build_router(
                BuildHttpConfig::from_startup(&origin, "default", Some("1")).unwrap(),
                g.build_graph_with_observations(p, reads.clone(), Default::default())
                    .unwrap(),
            ))
            .merge(draft_router(
                DraftHttpConfig::from_startup(&origin, "default", Some("1")).unwrap(),
                g.working_drafts_with_observations(p, reads, Default::default())
                    .unwrap(),
                ac,
            ))
            .merge(jobs_router(
                JobsHttpConfig::from_startup(&origin, "default", Some("1")).unwrap(),
                g.jobs(p).unwrap(),
            ))
            .merge(printer_stream_router(
                AcceptedHttpConfig::from_startup(&origin, "default", Some("1")).unwrap(),
                g.farm_reads(p).unwrap(),
                stream.clone(),
            ))
            .merge(settings_router(
                AdminHttpConfig::from_startup(&origin, "default", Some("1")).unwrap(),
                g.accepted_reads_with_policy(p).unwrap(),
                g.app_settings_with_policy(p).unwrap(),
            ))
            .merge(admit_catalog_routes(
                CatalogHttpConfig::from_startup(&origin, "default", p, Some("1")).unwrap(),
                Arc::clone(&owner),
            ))
            .merge(test_router(&g, mcp_cfg, p).0)
        };
        let serving = TestServing::start(listener, router.clone());
        Self {
            origin,
            host,
            router: Some(router),
            stream,
            serving: Some(serving),
            owner: Some(owner),
            _dir: dir,
        }
    }
    fn router(&self) -> Router {
        self.router.as_ref().unwrap().clone()
    }
    fn wp(&self) -> u16 {
        let p: u16 = self.host.rsplit(':').next().unwrap().parse().unwrap();
        if p == 65535 { p - 1 } else { p + 1 }
    }
    async fn stop(mut self) {
        self.stream.stop().await;
        if let Some(mut s) = self.serving.take() {
            s.stop().await.unwrap();
        }
        drop(self.router.take());
        if let Some(owner) = self.owner.take() {
            Arc::try_unwrap(owner)
                .unwrap_or_else(|_| panic!("owner held"))
                .into_inner()
                .unwrap()
                .shutdown()
                .unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ticket_t_15_guards_mcp_and_product_routers_admission() {
    let fx = Fx::start().await;
    let init = initialize().to_string();
    let lb = Cx {
        r: fx.router(),
        peer: "127.0.0.1:40000",
        h: &fx.host,
        o: &fx.origin,
        c: "",
    };
    for (m, p) in [
        ("POST", "/api/v1/plans"),
        ("GET", "/ws/printers"),
        ("GET", "/ws/jobs/1"),
    ] {
        lb.std(401, m, p, &[], "").await;
    }
    for p in PROD {
        lb.std(401, "GET", p, &[], "").await;
    }
    let reg = r#"{"email":"t15-prod@example.test","password":"password-1234"}"#;
    let (rh, _) = lb.std(200, "POST", "/auth/register", &[], reg).await;
    let cookie = pp_testkit::session_cookie(rh["set-cookie"].to_str().unwrap());
    let lbc = Cx {
        r: fx.router(),
        peer: "127.0.0.1:40000",
        h: &fx.host,
        o: &fx.origin,
        c: &cookie,
    };
    let (_, k1b) = lbc.std(201, "POST", "/settings/api-keys", &[], "{}").await;
    let api_key = serde_json::from_slice::<Value>(&k1b).unwrap()["key"]
        .as_str()
        .unwrap()
        .to_owned();
    let bearer = format!("Bearer {api_key}");
    let auth = ("authorization", bearer.as_str());

    let lb_mcp = test_router(
        &fx.owner.as_ref().unwrap().lock().unwrap(),
        McpHttpConfig::from_startup(&fx.origin, "default", Some("1")).unwrap(),
        pol(),
    )
    .0;
    let lb_only = Cx {
        r: lb_mcp,
        peer: LAN_PEER,
        h: &fx.host,
        o: &fx.origin,
        c: "",
    };
    for p in ["/mcp", "/api/v1/mcp"] {
        lb_only.mcp(403, "POST", p, &[auth], &init).await;
    }

    for (r, peer, h, o) in [
        (
            fx.router(),
            "127.0.0.1:40000",
            fx.host.as_str(),
            fx.origin.as_str(),
        ),
        (with_net(fx.router()), LAN_PEER, LAN_HOST, LAN_ORIG),
    ] {
        let cx = Cx {
            r,
            peer,
            h,
            o,
            c: &cookie,
        };
        let (ip, port) = h.rsplit_once(':').unwrap();
        let (ws, wpo) = (format!("https://{h}"), format!("http://{ip}:{}", fx.wp()));
        let bads = [
            "attacker.example".into(),
            format!("localhost:{port}"),
            format!("{ip}:{}", fx.wp()),
            format!("0.0.0.0:{port}"),
            format!("[::]:{port}"),
            format!("user@127.0.0.1:{port}"),
        ];
        let bad_key = "Bearer ppk_0000000000000000000000000000000000000000";

        for p in ["/mcp", "/api/v1/mcp"] {
            let unauth: &[(&str, &[(&str, &str)])] = &[
                ("POST", &[("origin", o)]),
                ("GET", &[]),
                ("GET", &[("origin", o)]),
                ("POST", &[("origin", o), ("cookie", &cookie)]),
                ("GET", &[("origin", o), ("cookie", &cookie)]),
                ("POST", &[("origin", o), ("cookie", &cookie), auth]),
                ("POST", &[("authorization", bad_key)]),
            ];
            for &(m, ex) in unauth {
                cx.mcp(401, m, p, ex, if m == "POST" { &init } else { "" })
                    .await;
            }
            cx.mcp(403, "POST", p, &[], &init).await;
            for bh in &bads {
                cx.mcp(403, "POST", p, &[("host", bh), auth], &init).await;
            }
            for &(hdr, val) in SPOOF.iter().chain(&[
                ("origin", "http://attacker.example"),
                ("origin", &ws),
                ("origin", &wpo),
                ("x-forwarded-host", h),
            ]) {
                cx.mcp(403, "POST", p, &[auth, (hdr, val)], &init).await;
            }
            for (oo, ah) in [
                (Some(o), auth),
                (None, auth),
                (None, ("x-print-partner-api-key", api_key.as_str())),
            ] {
                cx.mcp_ok(p, oo, ah, &init).await;
            }
        }

        for p in PROD {
            for bh in &bads {
                cx.bh(p, bh).await;
            }
            cx.dup_h(p).await;
            let abs = format!("http://attacker.example{p}");
            cx.std(403, "GET", &abs, &[], "").await;
        }
        for &(hdr, val) in SPOOF.iter().chain(&[("x-forwarded-host", h)]) {
            for p in PROD.iter().chain(&["/ws/printers", "/ws/jobs/1"]) {
                cx.std(403, "GET", p, &[(hdr, val)], "").await;
            }
        }
        let bad_os = [
            &[][..],
            &["http://attacker.example"],
            &[ws.as_str()],
            &[wpo.as_str()],
            &[o, o],
            &[o, "http://attacker.example"],
        ];
        for (m, p, b, is_ws) in [
            ("POST", "/api/v1/plans", r#"{"name":"Guard"}"#, false),
            ("PUT", "/settings/date-format", r#"{"format":"iso"}"#, false),
            ("PATCH", "/api/v2/plans/1/drafts/1/parts", "{}", false),
            ("DELETE", "/api/v1/plans/1", "", false),
            ("GET", "/ws/printers", "", true),
            ("GET", "/ws/jobs/1", "", true),
        ] {
            for os in bad_os {
                if is_ws && os.is_empty() {
                    continue;
                }
                let mut hs = vec![
                    ("host", h),
                    ("cookie", &cookie),
                    ("content-type", "application/json"),
                ];
                if is_ws {
                    hs.extend_from_slice(WS_HDRS);
                }
                hs.extend(os.iter().map(|v| ("origin", *v)));
                cx.f(m, p, &hs, b).await;
            }
        }
        for m in ["GET", "POST", "OPTIONS"] {
            let mut hs = vec![
                ("host", h),
                ("origin", "http://attacker.example"),
                ("cookie", &cookie),
            ];
            if m == "OPTIONS" {
                hs.push(("access-control-request-method", "POST"));
            }
            cx.f(m, "/api/v1/plans", &hs, "").await;
        }
        cx.std(200, "GET", "/api/v1/plans", &[], "").await;
        let iso = r#"{"format":"iso"}"#;
        cx.std(200, "PUT", "/settings/date-format", &[], iso).await;
        for rt in ["/jobs/export-direct-3mf", "/api/v1/jobs/export-direct-3mf"] {
            cx.std(405, "POST", rt, &[], "{}").await;
            cx.std(404, "GET", rt, &[], "").await;
        }
    }

    let (_, k2b) = lbc.std(201, "POST", "/settings/api-keys", &[], "{}").await;
    let k2: Value = serde_json::from_slice(&k2b).unwrap();
    let (k2_id, bb) = (
        k2["id"].as_str().unwrap(),
        format!("Bearer {}", k2["key"].as_str().unwrap()),
    );
    let sid = lbc.mcp_ok("/mcp", None, auth, &init).await;
    let hij = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}).to_string();
    let h_hs = [
        ("authorization", bb.as_str()),
        ("mcp-session-id", &sid),
        ("mcp-protocol-version", "2025-06-18"),
    ];
    lbc.mcp(404, "POST", "/mcp", &h_hs, &hij).await;
    let del = format!("/settings/api-keys/{k2_id}");
    let (_, db) = lbc.std(200, "DELETE", &del, &[], "").await;
    assert_eq!(
        serde_json::from_slice::<Value>(&db).unwrap()["success"],
        true
    );
    lbc.mcp(401, "POST", "/api/v1/mcp", &[("authorization", &bb)], &init)
        .await;
    tcp_ws(
        &fx.host,
        "Origin: http://attacker.example\r\n",
        &cookie,
        "HTTP/1.1 403",
    )
    .await;
    let ok_orig = format!("Origin: {}\r\n", fx.origin);
    tcp_ws(&fx.host, &ok_orig, &cookie, "HTTP/1.1 101").await;
    drop((lb, lbc));
    fx.stop().await;
}
