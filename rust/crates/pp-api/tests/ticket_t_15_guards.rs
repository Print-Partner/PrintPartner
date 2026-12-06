//! GRE-454 (T-15-guards): gate-free `pp-api` auth guards across loopback and
//! `NetworkAdmission` (runs under both default and `--no-default-features`).

#[path = "../../pp-storage/tests/common/scratch.rs"]
mod scratch;

use axum::http::{HeaderMap, HeaderName, HeaderValue, Request};
use axum::middleware::{self, Next};
use axum::{Router, body::Body, extract::ConnectInfo};
use pp_api::NetworkAdmission;
use pp_api::auth::{AuthHttpConfig, CookieTransport, ProviderClient, ResetMailer, auth_router};
use pp_storage::auth::{AuthPolicy, FirstUserTenant, RegistrationPolicy, SessionTenantPolicy};
use pp_storage::{Limits, WriterOwner};
use scratch::Scratch;
use std::net::SocketAddr;
use tower::ServiceExt;

const LAN_HOST: &str = "192.0.2.20:8080";
const LAN_ORIG: &str = "http://192.0.2.20:8080";
const LAN_PEER: &str = "192.0.2.10:40000";

fn no_cors(h: &HeaderMap) {
    assert!(!h.contains_key("access-control-allow-origin"));
    assert!(!h.contains_key("access-control-allow-credentials"));
    assert!(!h.contains_key("access-control-allow-methods"));
}

struct R<'a>(&'a Router, &'a str);

impl R<'_> {
    async fn hit(&self, m: &str, u: &str, hs: &[(&str, &str)], b: &str) -> (u16, HeaderMap) {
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
            .insert(ConnectInfo(self.1.parse::<SocketAddr>().unwrap()));
        let resp = self.0.clone().oneshot(req).await.unwrap();
        no_cors(resp.headers());
        (resp.status().as_u16(), resp.headers().clone())
    }
    async fn g403(&self, hs: &[(&str, &str)]) {
        assert_eq!(self.hit("GET", "/auth/me", hs, "").await.0, 403);
    }
    async fn p403(&self, hs: &[(&str, &str)]) {
        assert_eq!(
            self.hit("POST", "/settings/api-keys", hs, "{}").await.0,
            403
        );
    }
}

#[tokio::test]
async fn ticket_t_15_guards_auth_host_origin_forwarded_cross_site_and_cors() {
    let dir = Scratch::new("pp-api-t15-auth-");
    let owner = WriterOwner::open(&dir, Limits::default()).unwrap().0;
    let pol = AuthPolicy {
        registration: RegistrationPolicy::FirstAccountOnly,
        first_user: FirstUserTenant::NewUser,
        session_tenant: SessionTenantPolicy::SingleAccountDefault,
    };
    let auth = owner.auth_with_policy(pol).unwrap();
    let (host, orig) = ("127.0.0.1:41501", "http://127.0.0.1:41501");
    let cfg = AuthHttpConfig::new(orig, CookieTransport::LoopbackHttp, false, None, false).unwrap();
    let r = auth_router(
        cfg,
        auth,
        ProviderClient::new(None, None).unwrap(),
        ResetMailer::disabled(),
    );

    let lb = R(&r, "127.0.0.1:40000");
    let base = [
        ("host", host),
        ("origin", orig),
        ("content-type", "application/json"),
    ];
    assert_eq!(lb.hit("GET", "/auth/me", &base, "").await.0, 401);
    assert_eq!(
        lb.hit("POST", "/settings/api-keys", &base, "{}").await.0,
        401
    );
    let reg = r#"{"email":"t15-auth@example.test","password":"password-1234"}"#;
    let (st, rh) = lb.hit("POST", "/auth/register", &base, reg).await;
    let sc = rh["set-cookie"].to_str().unwrap();
    assert!(st == 200 && sc.contains("HttpOnly") && sc.contains("SameSite=Lax"));
    let c = pp_testkit::session_cookie(sc);
    R(&r, LAN_PEER)
        .g403(&[("host", host), ("origin", orig), ("cookie", &c)])
        .await;

    let net_r = r.clone().layer(middleware::from_fn(
        |mut req: Request<Body>, next: Next| async move {
            req.extensions_mut().insert(NetworkAdmission {
                origin: LAN_ORIG.into(),
                host: LAN_HOST.into(),
            });
            next.run(req).await
        },
    ));
    for (router, peer, h, o) in [
        (r, "127.0.0.1:40000", host, orig),
        (net_r, LAN_PEER, LAN_HOST, LAN_ORIG),
    ] {
        let g = R(&router, peer);
        let (ip, port) = h.rsplit_once(':').unwrap();
        let bads = [
            "attacker.example".into(),
            format!("localhost:{port}"),
            format!("{ip}:41502"),
            format!("0.0.0.0:{port}"),
            format!("user@127.0.0.1:{port}"),
        ];
        for bh in &bads {
            g.g403(&[("host", bh), ("origin", o), ("cookie", &c)]).await;
        }
        g.g403(&[
            ("host", h),
            ("host", "attacker.example"),
            ("origin", o),
            ("cookie", &c),
        ])
        .await;
        for (k, v) in [
            ("forwarded", "host=attacker.example"),
            ("x-forwarded-host", h),
            ("x-forwarded-proto", "https"),
            ("x-forwarded-for", "203.0.113.9"),
            ("sec-fetch-site", "cross-site"),
        ] {
            g.g403(&[("host", h), ("origin", o), ("cookie", &c), (k, v)])
                .await;
        }
        let (ws, wpo) = (format!("https://{h}"), format!("http://{ip}:41502"));
        for os in [
            &[][..],
            &["http://attacker.example"],
            &[ws.as_str()],
            &[wpo.as_str()],
            &[o, o],
        ] {
            let mut hs = vec![
                ("host", h),
                ("cookie", &c),
                ("content-type", "application/json"),
            ];
            hs.extend(os.iter().map(|v| ("origin", *v)));
            g.p403(&hs).await;
        }
        let opt = [
            ("host", h),
            ("origin", "http://attacker.example"),
            ("cookie", &c),
            ("access-control-request-method", "POST"),
        ];
        assert_eq!(g.hit("OPTIONS", "/auth/me", &opt, "").await.0, 403);
        assert_eq!(
            g.hit(
                "GET",
                "/auth/me",
                &[("host", h), ("origin", o), ("cookie", &c)],
                ""
            )
            .await
            .0,
            200
        );
    }
    owner.shutdown().unwrap();
}
