//! GRE-406 (`T-17-credentials`): gate-free HTTP-boundary credential lifecycle,
//! legacy Node `scrypt` -> Argon2id rehash and restart survival, reset-token
//! CAS and session revocation, hostile hash cost bounds, OAuth state/origin/
//! identity branches, and single-writer/CSRF guard proofs against `auth_router`
//! backed by `WriterOwner`.

use axum::{
    Router,
    body::Body,
    extract::ConnectInfo,
    http::{HeaderMap, HeaderName, HeaderValue, Request as HttpRequest},
    middleware::{self, Next},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use pp_api::{
    NetworkAdmission,
    auth::{
        AuthHttpConfig, CookieTransport, OAuthCredentials, ProviderClient, ResetMailer,
        auth_router, loopback_http_client_for_tests,
    },
};
use pp_storage::{
    Limits, Setting, SettingCommand, WriterOwner,
    auth::{
        AuthClient, AuthPolicy, FirstUserTenant, Outcome, Provider, RegistrationPolicy,
        Request as AuthRequest, Secret, SessionTenantPolicy,
    },
};
use reqwest::{Client, Method, Response, Url};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    net::SocketAddr,
    path::Path,
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};
use tokio::{sync::Barrier, task::JoinSet};
use tower::ServiceExt;

#[path = "../../pp-storage/tests/common/scratch.rs"]
mod scratch;
use scratch::Scratch;

const NODE_SCRYPT_HASH: &str = include_str!("../../pp-storage/tests/node-scrypt.txt");
const NODE_SCRYPT_PASS: &str = "legacy-🖨️-password";
const A2_VALID: &str = "$argon2id$v=19$m=19456,t=2,p=1$AAAAAAAAAAAAAAAAAAAAAA$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

#[derive(Clone, Copy)]
struct Options {
    registration: RegistrationPolicy,
    first_user: FirstUserTenant,
    session_tenant: SessionTenantPolicy,
    multi_user: bool,
    dev_reset: bool,
    public_origin: Option<&'static str>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            registration: RegistrationPolicy::Open,
            first_user: FirstUserTenant::NewUser,
            session_tenant: SessionTenantPolicy::AccountTenant,
            multi_user: false,
            dev_reset: false,
            public_origin: None,
        }
    }
}

struct Server {
    origin: String,
    host: String,
    client: Client,
    owner: Option<WriterOwner>,
    auth: AuthClient,
    options: Options,
    task: tokio::task::JoinHandle<()>,
    shutdown: tokio::sync::oneshot::Sender<()>,
    /// Last field: removed only after `owner` drops, even on panic.
    directory: Scratch,
}

impl Server {
    async fn start(opts: Options, providers: ProviderClient) -> Self {
        let dir = Scratch::new("pp-t17-creds-");
        let owner = WriterOwner::open(&dir, Limits::default()).unwrap().0;
        Self::from_owner(owner, dir, opts, providers).await
    }

    async fn from_owner(
        owner: WriterOwner,
        directory: Scratch,
        options: Options,
        providers: ProviderClient,
    ) -> Self {
        let pol = AuthPolicy {
            registration: options.registration,
            first_user: options.first_user,
            session_tenant: options.session_tenant,
        };
        let auth = owner.auth_with_policy(pol).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let origin = format!("http://{addr}");
        let cfg = AuthHttpConfig::new(
            &origin,
            CookieTransport::LoopbackHttp,
            options.multi_user,
            options.public_origin,
            options.dev_reset,
        )
        .unwrap();
        let router = auth_router(cfg, auth.clone(), providers, ResetMailer::disabled());
        let (shutdown, rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let svc = router.into_make_service_with_connect_info::<SocketAddr>();
            axum::serve(listener, svc)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await
                .unwrap();
        });
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap();
        Self {
            origin,
            host: addr.to_string(),
            client,
            owner: Some(owner),
            auth,
            options,
            task,
            shutdown,
            directory,
        }
    }

    fn owner(&self) -> &WriterOwner {
        self.owner.as_ref().unwrap()
    }

    fn drop_owner(&mut self) {
        self.owner.take().unwrap().shutdown().unwrap();
    }

    fn hash(&self, email: &str) -> String {
        db_hash(&self.directory, email)
    }

    fn counts(&self) -> (i64, i64, i64) {
        (
            db_count(&self.directory, "users"),
            db_count(&self.directory, "sessions"),
            db_count(&self.directory, "password_reset_tokens"),
        )
    }

    async fn send(&self, m: Method, p: &str, body: Option<Value>, ck: Option<&str>) -> Response {
        let mut req = self
            .client
            .request(m, format!("{}{p}", self.origin))
            .header("Origin", &self.origin);
        if let Some(b) = body {
            req = req.json(&b);
        }
        if let Some(c) = ck {
            req = req.header("Cookie", c);
        }
        req.send().await.unwrap()
    }

    async fn raw_get(&self, path: &str, headers: &[(&str, &str)]) -> Response {
        let mut req = self.client.get(format!("{}{path}", self.origin));
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        req.send().await.unwrap()
    }

    async fn get(&self, p: &str, ck: Option<&str>) -> (u16, Value) {
        parse_json(self.send(Method::GET, p, None, ck).await).await
    }

    async fn post(&self, p: &str, body: Value, ck: Option<&str>) -> (u16, Value) {
        parse_json(self.send(Method::POST, p, Some(body), ck).await).await
    }

    async fn post_st(&self, p: &str, body: Value, ck: Option<&str>) -> u16 {
        self.send(Method::POST, p, Some(body), ck)
            .await
            .status()
            .as_u16()
    }

    async fn del(&self, p: &str, ck: &str) -> u16 {
        let r = self.send(Method::DELETE, p, None, Some(ck)).await;
        r.status().as_u16()
    }

    async fn me(&self, ck: &str) -> u16 {
        self.send(Method::GET, "/auth/me", None, Some(ck))
            .await
            .status()
            .as_u16()
    }

    async fn register(&self, email: &str, password: &str, display_name: &str) -> Response {
        let b = json!({
            "email": email, "password": password, "display_name": display_name,
            "tenant_id": "forged-tenant", "is_admin": false,
        });
        self.send(Method::POST, "/auth/register", Some(b), None)
            .await
    }

    async fn reg_st(&self, email: &str, password: &str, name: &str) -> u16 {
        self.register(email, password, name).await.status().as_u16()
    }

    async fn login(&self, email: &str, password: &str) -> Response {
        let b = json!({"email": email, "password": password});
        self.send(Method::POST, "/auth/login", Some(b), None).await
    }

    async fn login_st(&self, email: &str, password: &str) -> u16 {
        self.login(email, password).await.status().as_u16()
    }

    async fn forgot_tok(&self, email: &str) -> String {
        let (st, b) = self
            .post("/auth/forgot-password", json!({"email": email}), None)
            .await;
        assert_eq!(st, 200);
        let url = Url::parse(b["dev_reset_url"].as_str().unwrap()).unwrap();
        url.query_pairs()
            .find(|(k, _)| k == "token")
            .unwrap()
            .1
            .into_owned()
    }

    async fn stop(self) -> Scratch {
        self.shutdown.send(()).unwrap();
        self.task.await.unwrap();
        if let Some(owner) = self.owner {
            owner.shutdown().unwrap();
        }
        self.directory
    }

    async fn restart(self, providers: ProviderClient) -> Self {
        let options = self.options;
        let dir = self.stop().await;
        let owner = WriterOwner::open(&dir, Limits::default()).unwrap().0;
        Self::from_owner(owner, dir, options, providers).await
    }

    async fn close(self) {
        drop(self.stop().await);
    }
}

fn no_providers() -> ProviderClient {
    ProviderClient::disabled()
}

fn oauth_providers() -> ProviderClient {
    let mk = |id: &str| {
        OAuthCredentials::new(id.to_owned(), Secret::new("fixture-secret".into())).unwrap()
    };
    ProviderClient::with_client(
        Some(mk("t17-github-client")),
        Some(mk("t17-discord-client")),
        loopback_http_client_for_tests(Vec::new(), None).unwrap(),
    )
}

fn cookie_pair(resp: &Response) -> String {
    let hdr = resp.headers()["set-cookie"].to_str().unwrap();
    let pair = pp_testkit::session_cookie(hdr);
    assert!(pair.starts_with("pp_session="), "unexpected cookie {hdr}");
    pair
}

fn raw_token(cookie: &str) -> &str {
    cookie.strip_prefix("pp_session=").unwrap()
}

async fn parse_json(resp: Response) -> (u16, Value) {
    let st = resp.status().as_u16();
    let val: Value = resp.json().await.unwrap();
    (st, pp_api::problem::without_envelope(val))
}

fn assert_err((st, body): (u16, Value), want_st: u16, want_detail: &str) {
    assert_eq!(st, want_st, "body={body}");
    assert_eq!(body["detail"], want_detail, "body={body}");
}

fn assert_user(body: &Value, provider: &str, has_pw: bool) {
    assert_eq!(body["user"]["provider"], provider);
    assert_eq!(body["user"]["hasPassword"], has_pw);
}

fn sha256_hex(raw: &str) -> String {
    hex::encode(Sha256::digest(raw.as_bytes()))
}

fn db_open(dir: &Path) -> Connection {
    let db = Connection::open(dir.join("print-partner.db")).unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    db
}

fn db_count(dir: &Path, table: &str) -> i64 {
    let sql = format!("SELECT count(*) FROM {table}");
    db_open(dir).query_row(&sql, [], |r| r.get(0)).unwrap()
}

fn db_hash(dir: &Path, email: &str) -> String {
    let sql = "SELECT password_hash FROM users WHERE email=?1";
    db_open(dir).query_row(sql, [email], |r| r.get(0)).unwrap()
}

fn db_set_hash(dir: &Path, email: &str, hash: &str) {
    let sql = "UPDATE users SET password_hash=?1 WHERE email=?2";
    let n = db_open(dir).execute(sql, params![hash, email]).unwrap();
    assert_eq!(n, 1, "expected user row for {email}");
}

fn db_sessions(dir: &Path) -> Vec<String> {
    db_open(dir)
        .prepare("SELECT id FROM sessions")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

async fn call_auth(auth: &AuthClient, req: AuthRequest) -> Outcome {
    let auth = auth.clone();
    tokio::task::spawn_blocking(move || {
        let cancel = Arc::new(AtomicBool::new(false));
        let wait = Duration::from_secs(5);
        auth.submit(req, cancel, wait).unwrap().recv().unwrap()
    })
    .await
    .unwrap()
    .unwrap()
}

async fn oauth_login(
    auth: &AuthClient,
    provider: Provider,
    provider_user_id: &str,
    email: Option<&str>,
) -> (String, String) {
    let req = AuthRequest::OAuthLogin {
        provider,
        provider_user_id: provider_user_id.into(),
        email: email.map(str::to_owned),
        display_name: "OAuth User".into(),
    };
    let Outcome::Session { user, token } = call_auth(auth, req).await else {
        panic!("session");
    };
    (user.user_id, format!("pp_session={}", token.expose()))
}

async fn hit(
    router: &Router,
    peer: &str,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, HeaderMap, Value) {
    let mut req = HttpRequest::builder()
        .method(method)
        .uri(path)
        .body(Body::from(body.to_owned()))
        .unwrap();
    for (k, v) in headers {
        let name = HeaderName::from_bytes(k.as_bytes()).unwrap();
        let val = HeaderValue::from_str(v).unwrap();
        req.headers_mut().append(name, val);
    }
    let addr: SocketAddr = peer.parse().unwrap();
    req.extensions_mut().insert(ConnectInfo(addr));
    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    let hdrs = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let json = serde_json::from_slice::<Value>(&bytes)
        .map(pp_api::problem::without_envelope)
        .unwrap_or(Value::Null);
    (status, hdrs, json)
}

async fn hit_st(r: &Router, peer: &str, m: &str, p: &str, hs: &[(&str, &str)], b: &str) -> u16 {
    hit(r, peer, m, p, hs, b).await.0
}

async fn hit_lb(r: &Router, m: &str, p: &str, hs: &[(&str, &str)], b: &str) -> u16 {
    hit_st(r, "127.0.0.1:42000", m, p, hs, b).await
}

#[tokio::test]
async fn ticket_t_17_credentials_full_lifecycle_and_restart_persistence() {
    let opts = Options {
        registration: RegistrationPolicy::FirstAccountOnly,
        first_user: FirstUserTenant::NewUser,
        session_tenant: SessionTenantPolicy::SingleAccountDefault,
        ..Options::default()
    };
    let s = Server::start(opts, no_providers()).await;

    let (st, sb) = s.get("/auth/status", None).await;
    assert_eq!((st, sb["setup_required"].as_bool()), (200, Some(true)));
    assert!(sb.get("recovery_email_available").is_none());
    assert_err(s.get("/auth/me", None).await, 401, "Not authenticated");

    let (st, h0) = s.get("/health", None).await;
    assert_eq!(st, 200);
    for (k, v) in [
        ("authentication_required", true),
        ("authenticated", false),
        ("single_user_setup_required", true),
        ("registration_open", true),
    ] {
        assert_eq!(h0[k], v);
    }

    let too_long = "x".repeat(4097);
    for (e, p) in [
        ("bad", "valid-pass-1"),
        ("owner@example.com", "short"),
        ("owner@example.com", &too_long),
    ] {
        assert_eq!(s.reg_st(e, p, "Owner").await, 400);
    }

    let reg = s
        .register("  OWNER@Example.COM  ", "initial-pass-1234", "\u{feff}  ")
        .await;
    assert_eq!(reg.status(), 200);
    let sc = reg.headers()["set-cookie"].to_str().unwrap().to_owned();
    for flag in ["HttpOnly", "SameSite=Lax", "Path=/", "Max-Age=1209600"] {
        assert!(sc.contains(flag), "missing {flag} in {sc}");
    }
    assert!(!sc.contains("Secure"));
    let ck1 = cookie_pair(&reg);
    let (_, rb) = parse_json(reg).await;
    let uid = rb["user"]["user_id"].as_str().unwrap().to_owned();
    assert!(uid.len() == 36 && uid != "default");
    for (k, v) in [
        ("email", "owner@example.com"),
        ("login", "owner@example.com"),
        ("display_name", "owner"),
        ("provider", "email"),
    ] {
        assert_eq!(rb["user"][k], v);
    }
    assert_eq!(rb["user"]["is_admin"], true);
    assert_eq!(rb["user"]["hasPassword"], true);
    for k in ["tenant_id", "password_hash", "hash"] {
        assert!(rb["user"].get(k).is_none());
    }

    assert_eq!(s.get("/auth/status", None).await.1["setup_required"], false);
    // FirstAccountOnly enforces registration_allowed before duplicate-email -> 403.
    for dup in ["owner@example.com", "second@example.com"] {
        assert_eq!(s.reg_st(dup, "initial-pass-1234", "Dup").await, 403);
    }

    let (st, me1) = s.get("/auth/me", Some(&ck1)).await;
    assert_eq!(st, 200);
    assert_eq!(me1["user"]["user_id"], uid);
    assert_eq!(me1["multi_user"], false);
    let (st, h1) = s.get("/health", Some(&ck1)).await;
    assert_eq!(st, 200);
    for (k, v) in [
        ("authenticated", true),
        ("single_user_setup_required", false),
        ("registration_open", false),
    ] {
        assert_eq!(h1[k], v);
    }

    // Second login creates an independent session; logout revokes only ck1.
    let login2 = s.login("owner@example.com", "initial-pass-1234").await;
    assert_eq!(login2.status(), 200);
    let ck2 = cookie_pair(&login2);
    assert_ne!(ck1, ck2);

    let out = s
        .send(Method::POST, "/auth/logout", Some(json!({})), Some(&ck1))
        .await;
    assert_eq!(out.status(), 200);
    let clr = out.headers()["set-cookie"].to_str().unwrap().to_owned();
    assert!(clr.starts_with("pp_session=;") && clr.contains("Max-Age=0"));
    assert_eq!(parse_json(out).await.1, json!({"ok": true}));
    assert_eq!((s.me(&ck1).await, s.me(&ck2).await), (401, 200));

    // Change password checks session first, rejects wrong current, rotates sessions.
    let chg_p = "/auth/change-password";
    assert_eq!(s.post_st(chg_p, json!({}), None).await, 401);
    let bad_cur = json!({"current_password": "wrong", "new_password": "rotated-pass-5678"});
    let (st, wb) = s.post(chg_p, bad_cur, Some(&ck2)).await;
    assert_eq!(
        (st, wb["code"].as_str()),
        (401, Some("current_password_rejected"))
    );
    let short_new = json!({"current_password": "initial-pass-1234", "new_password": "short"});
    assert_eq!(s.post_st(chg_p, short_new, Some(&ck2)).await, 400);

    let ok_chg =
        json!({"current_password": "initial-pass-1234", "new_password": "rotated-pass-5678"});
    let chg = s.send(Method::POST, chg_p, Some(ok_chg), Some(&ck2)).await;
    assert_eq!(chg.status(), 200);
    let ck_rot = cookie_pair(&chg);
    assert_ne!(ck_rot, ck2);
    assert_eq!(parse_json(chg).await.1, json!({"ok": true}));
    assert_eq!((s.me(&ck2).await, s.me(&ck_rot).await), (401, 200));
    assert_eq!(
        s.login_st("owner@example.com", "initial-pass-1234").await,
        401
    );

    // API key create -> regenerate -> revoke under rotated session.
    let (st, kj) = s.post("/settings/api-keys", json!({}), Some(&ck_rot)).await;
    assert_eq!(st, 201);
    let (kid, raw_key) = (
        kj["id"].as_str().unwrap(),
        kj["key"].as_str().unwrap().to_owned(),
    );
    assert!(raw_key.starts_with("ppk_"));
    let rg_p = format!("/settings/api-keys/{kid}/regenerate");
    let (st, rg) = s.post(&rg_p, json!({}), Some(&ck_rot)).await;
    assert_eq!(st, 201);
    let rg_id = rg["id"].as_str().unwrap();
    assert_ne!(rg_id, kid);
    assert_eq!(
        s.del(&format!("/settings/api-keys/{rg_id}"), &ck_rot).await,
        200
    );

    // Stop WriterOwner, inspect SQLite at rest, reopen and verify persistence.
    let dir = s.stop().await;
    let hash = db_hash(&dir, "owner@example.com");
    assert!(hash.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"));
    assert!(!hash.contains("rotated-pass-5678"));
    let sess_rows = db_sessions(&dir);
    assert_eq!(sess_rows, vec![sha256_hex(raw_token(&ck_rot))]);
    assert_ne!(sess_rows[0], raw_token(&ck_rot));

    let owner = WriterOwner::open(&dir, Limits::default()).unwrap().0;
    let s = Server::from_owner(owner, dir, opts, no_providers()).await;
    assert_eq!(s.me(&ck1).await, 401);
    assert_eq!((s.me(&ck2).await, s.me(&ck_rot).await), (401, 200));
    assert_eq!(
        s.login_st("owner@example.com", "initial-pass-1234").await,
        401
    );
    let la = s.login("owner@example.com", "rotated-pass-5678").await;
    assert_eq!(la.status(), 200);
    let ck_after = cookie_pair(&la);

    let (st, kl) = s.get("/settings/api-keys", Some(&ck_after)).await;
    assert_eq!((st, kl["total"].as_u64()), (200, Some(2)));
    assert!(!kl.to_string().contains(&raw_key) && !kl.to_string().contains("keyHash"));

    assert_eq!(
        s.post_st("/auth/logout", json!({}), Some(&ck_after)).await,
        200
    );
    assert_eq!(s.me(&ck_after).await, 401);
    let s = s.restart(no_providers()).await;
    assert_eq!(s.me(&ck_after).await, 401);

    // CookieTransport::Secure emits `; Secure`.
    let https = "https://127.0.0.1:8443";
    let cfg = AuthHttpConfig::new(https, CookieTransport::Secure, false, None, false).unwrap();
    let sec_r = auth_router(cfg, s.auth.clone(), no_providers(), ResetMailer::disabled());
    let hs = [
        ("host", "127.0.0.1:8443"),
        ("origin", https),
        ("content-type", "application/json"),
    ];
    let body = r#"{"email":"owner@example.com","password":"rotated-pass-5678"}"#;
    let (st, rh, _) = hit(&sec_r, "127.0.0.1:41000", "POST", "/auth/login", &hs, body).await;
    assert_eq!(st, 200);
    let sec_sc = rh["set-cookie"].to_str().unwrap();
    assert!(sec_sc.contains("; HttpOnly; SameSite=Lax; Secure"));
    s.close().await;
}

#[tokio::test]
async fn ticket_t_17_credentials_legacy_scrypt_rehash_and_restart() {
    let opts = Options {
        registration: RegistrationPolicy::Open,
        multi_user: true,
        ..Options::default()
    };
    let s = Server::start(opts, no_providers()).await;
    let (single, race) = ("legacy-single@example.com", "legacy-race@example.com");
    assert_eq!(s.reg_st(single, "temporary-1234", "One").await, 200);
    assert_eq!(s.reg_st(race, "temporary-1234", "Race").await, 200);
    let dir = s.stop().await;

    let legacy = NODE_SCRYPT_HASH.trim();
    assert!(legacy.starts_with("scrypt:16384:8:1:"));
    db_set_hash(&dir, single, legacy);
    db_set_hash(&dir, race, legacy);
    db_open(&dir).execute("DELETE FROM sessions", []).unwrap();

    // Reopen pure-Rust WriterOwner + auth_router (no Node writer present).
    let owner = WriterOwner::open(&dir, Limits::default()).unwrap().0;
    let s = Server::from_owner(owner, dir, opts, no_providers()).await;

    let wrong = parse_json(s.login(single, "wrong").await).await;
    assert_err(wrong, 401, "Invalid email or password");
    assert_eq!(s.hash(single), legacy);
    assert_eq!(s.counts().1, 0);

    let ok = s
        .login("  Legacy-Single@Example.COM  ", NODE_SCRYPT_PASS)
        .await;
    assert_eq!(ok.status(), 200);
    let ck_single = cookie_pair(&ok);
    let (_, lb) = parse_json(ok).await;
    assert_user(&lb, "email", true);

    let upgraded = s.hash(single);
    assert!(upgraded.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"));

    let (ra, rb) = tokio::join!(
        s.login(race, NODE_SCRYPT_PASS),
        s.login(race, NODE_SCRYPT_PASS)
    );
    assert_eq!((ra.status().as_u16(), rb.status().as_u16()), (200, 200));
    let (ck_ra, ck_rb) = (cookie_pair(&ra), cookie_pair(&rb));
    assert_ne!(ck_ra, ck_rb);
    assert!(s.hash(race).starts_with("$argon2id$v=19$m=19456,t=2,p=1$"));

    // Full WriterOwner shutdown & reopen: Argon2id hash & sessions survive without Node.
    let s = s.restart(no_providers()).await;
    assert_eq!(s.hash(single), upgraded);
    for ck in [&ck_single, &ck_ra, &ck_rb] {
        assert_eq!(s.me(ck).await, 200);
    }
    assert_eq!(s.login_st(single, NODE_SCRYPT_PASS).await, 200);
    assert_eq!(s.login_st(single, "wrong").await, 401);
    assert_eq!(s.hash(single), upgraded);
    s.close().await;
}

#[tokio::test]
async fn ticket_t_17_credentials_reset_token_cas_and_session_revocation() {
    // Non-enumeration when dev_reset = false.
    let ne_opts = Options {
        public_origin: Some("https://canonical.example"),
        ..Options::default()
    };
    let non_enum = Server::start(ne_opts, no_providers()).await;
    assert_eq!(
        non_enum
            .reg_st("known@example.com", "password-1234", "Known")
            .await,
        200
    );
    let fp = "/auth/forgot-password";
    let (sk, bk) = non_enum
        .post(fp, json!({"email": "known@example.com"}), None)
        .await;
    let (su, bu) = non_enum
        .post(fp, json!({"email": "unknown@example.com"}), None)
        .await;
    assert_eq!((sk, su), (200, 200));
    assert_eq!(bk, bu);
    assert!(bk.get("dev_reset_url").is_none());
    non_enum.close().await;

    // Reset token replacement, CAS concurrency, and session revocation across restart.
    let email = "reset-owner@example.com";
    let opts = Options {
        dev_reset: true,
        ..Options::default()
    };
    let s = Server::start(opts, no_providers()).await;
    let reg = s.register(email, "before-reset-1234", "Reset").await;
    assert_eq!(reg.status(), 200);
    let sess_reg = cookie_pair(&reg);
    let sess_a = cookie_pair(&s.login(email, "before-reset-1234").await);
    let sess_b = cookie_pair(&s.login(email, "before-reset-1234").await);
    for ck in [&sess_reg, &sess_a, &sess_b] {
        assert_eq!(s.me(ck).await, 200);
    }

    let tok1 = s.forgot_tok("  RESET-OWNER@Example.COM  ").await;
    let tok2 = s.forgot_tok(email).await;
    assert_ne!(tok1, tok2);
    assert_eq!(s.counts().2, 1);
    let row_id: String = db_open(&s.directory)
        .query_row("SELECT id FROM password_reset_tokens", [], |r| r.get(0))
        .unwrap();
    assert_eq!(row_id, sha256_hex(&tok2));
    assert_ne!(row_id, tok2);

    for bad in [
        json!({"token": tok1, "password": "candidate-pass-1"}),
        json!({"token": tok2, "password": "short"}),
    ] {
        assert_eq!(s.post_st("/auth/reset-password", bad, None).await, 400);
    }
    assert_eq!(s.counts().2, 1);

    // 4 concurrent reset submissions with tok2: strictly 1 wins (200), 3 fail (400).
    let barrier = Arc::new(Barrier::new(4));
    let mut set = JoinSet::new();
    for idx in 0..4usize {
        let (cl, orig, tok, gate) = (
            s.client.clone(),
            s.origin.clone(),
            tok2.clone(),
            barrier.clone(),
        );
        let pw = format!("winner-candidate-{idx}");
        set.spawn(async move {
            gate.wait().await;
            let url = format!("{orig}/auth/reset-password");
            let r = cl
                .post(url)
                .header("Origin", &orig)
                .json(&json!({"token": tok, "password": pw}))
                .send()
                .await
                .unwrap();
            let st = r.status().as_u16();
            let ck = (st == 200).then(|| cookie_pair(&r));
            let (_, body) = parse_json(r).await;
            (st, ck, body, pw)
        });
    }
    let (mut winners, mut losers) = (Vec::new(), Vec::new());
    while let Some(res) = set.join_next().await {
        let item = res.unwrap();
        if item.0 == 200 {
            winners.push(item);
        } else {
            losers.push(item);
        }
    }
    assert_eq!((winners.len(), losers.len()), (1, 3));
    for (st, _, b, _) in &losers {
        assert_err((*st, b.clone()), 400, "Invalid or expired reset link");
    }
    let (_, win_ck, win_body, win_pass) = winners.pop().unwrap();
    let win_ck = win_ck.unwrap();
    assert_eq!(win_body["ok"], true);
    assert_eq!(win_body["user"]["email"], email);
    assert_eq!(s.counts().2, 0);

    for old in [&sess_reg, &sess_a, &sess_b] {
        assert_eq!(s.me(old).await, 401);
    }
    assert_eq!(s.me(&win_ck).await, 200);

    let s = s.restart(no_providers()).await;
    for old in [&sess_reg, &sess_a, &sess_b] {
        assert_eq!(s.me(old).await, 401);
    }
    assert_eq!(s.me(&win_ck).await, 200);
    assert_eq!(s.login_st(email, "before-reset-1234").await, 401);
    for (_, _, _, lose_pass) in &losers {
        assert_eq!(s.login_st(email, lose_pass).await, 401);
    }
    assert_eq!(s.login_st(email, &win_pass).await, 200);

    // Expired reset token fails 400 without mutating password or active session.
    let exp_tok = s.forgot_tok(email).await;
    let dir = s.stop().await;
    let exp_sql = "UPDATE password_reset_tokens SET expires_at='2000-01-01T00:00:00.000Z'";
    db_open(&dir).execute(exp_sql, []).unwrap();
    let owner = WriterOwner::open(&dir, Limits::default()).unwrap().0;
    let s = Server::from_owner(owner, dir, opts, no_providers()).await;
    let exp_body = json!({"token": exp_tok, "password": "must-not-succeed"});
    let exp_res = s.post("/auth/reset-password", exp_body, None).await;
    assert_err(exp_res, 400, "Invalid or expired reset link");
    assert_eq!(s.me(&win_ck).await, 200);
    assert_eq!(s.login_st(email, &win_pass).await, 200);
    s.close().await;
}

#[tokio::test]
async fn ticket_t_17_credentials_hostile_hash_costs_over_http() {
    let opts = Options::default();
    let s = Server::start(opts, no_providers()).await;
    let (healthy, chg_email) = ("healthy@example.com", "change-hostile@example.com");
    assert_eq!(s.reg_st(healthy, "healthy-pass-123", "Healthy").await, 200);
    let chg_reg = s.register(chg_email, "healthy-pass-123", "Change").await;
    assert_eq!(chg_reg.status(), 200);
    let chg_ck = cookie_pair(&chg_reg);

    let sc = NODE_SCRYPT_HASH.trim();
    let hostile: Vec<(String, String)> = [
        sc.replacen(":16384:", ":1073741824:", 1),
        sc.replacen(":8:", ":4294967295:", 1),
        sc.replacen(":1:", ":999999999:", 1),
        "scrypt:16384:8:1:AAAA:AAAA".into(),
        A2_VALID.replace("m=19456", "m=4294967295"),
        A2_VALID.replace("t=2", "t=999999999"),
        A2_VALID.replace("p=1", "p=65535"),
        A2_VALID.replace("$argon2id$", "$argon2i$"),
        A2_VALID.replace(",p=1$", ",p=1,keyid=AA$"),
        "not-a-password-hash".into(),
        format!("scrypt:16384:8:1:AAAA:{}", "A".repeat(600)),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, h)| (format!("hostile{i}@example.com"), h))
    .collect();

    for (e, _) in &hostile {
        assert_eq!(s.reg_st(e, "healthy-pass-123", "Hostile").await, 200);
    }

    let dir = s.stop().await;
    let chg_hostile = A2_VALID.replace("m=19456", "m=4294967295");
    db_set_hash(&dir, chg_email, &chg_hostile);
    for (e, h) in &hostile {
        db_set_hash(&dir, e, h);
    }
    let del_sess = "DELETE FROM sessions WHERE user_id IN (SELECT id FROM users WHERE email != ?1)";
    db_open(&dir).execute(del_sess, [chg_email]).unwrap();

    let owner = WriterOwner::open(&dir, Limits::default()).unwrap().0;
    let s = Server::from_owner(owner, dir, opts, no_providers()).await;

    let t0 = Instant::now();
    for (e, _) in &hostile {
        let resp = s.login(e, NODE_SCRYPT_PASS).await;
        assert!(resp.headers().get("set-cookie").is_none());
        assert_err(parse_json(resp).await, 401, "Invalid email or password");
    }
    let chg_body =
        json!({"current_password": "healthy-pass-123", "new_password": "new-password-1234"});
    let chg_res = s
        .post("/auth/change-password", chg_body, Some(&chg_ck))
        .await;
    assert_err(chg_res, 401, "Current password is incorrect");
    assert!(
        t0.elapsed() < Duration::from_secs(5),
        "hostile hashes must reject before KDFs"
    );

    let huge = "a".repeat(4097);
    assert_eq!(s.login_st(healthy, &huge).await, 400);
    assert_eq!(s.reg_st("huge@example.com", &huge, "Huge").await, 400);
    assert_eq!(s.login_st(healthy, "healthy-pass-123").await, 200);

    let dir = s.stop().await;
    assert_eq!(db_hash(&dir, chg_email), chg_hostile);
    for (e, h) in &hostile {
        assert_eq!(&db_hash(&dir, e), h);
    }
}

#[tokio::test]
async fn ticket_t_17_credentials_oauth_state_origin_and_identity_branches() {
    let off = Server::start(Options::default(), no_providers()).await;
    let (_, ho) = off.get("/health", None).await;
    assert_eq!(ho["github_oauth_configured"], false);
    assert_eq!(ho["discord_oauth_configured"], false);
    assert_eq!(ho["capabilities"], json!([]));
    for p in ["/auth/github", "/auth/discord", "/auth/callback"] {
        assert_err(off.get(p, None).await, 501, "OAuth not configured");
    }
    assert_eq!(
        off.raw_get("/auth/discord/callback", &[]).await.status(),
        404
    );
    off.close().await;

    let opts = Options {
        dev_reset: true,
        ..Options::default()
    };
    let s = Server::start(opts, oauth_providers()).await;
    let (_, hon) = s.get("/health", None).await;
    assert_eq!(hon["github_oauth_configured"], true);
    assert_eq!(hon["discord_oauth_configured"], true);
    assert_eq!(
        hon["capabilities"],
        json!(["github_oauth", "discord_oauth"])
    );

    let mut seen = HashSet::new();
    let check_b64 = |v: &str, seen: &mut HashSet<String>| {
        let dec = URL_SAFE_NO_PAD.decode(v).unwrap();
        assert_eq!((v.len(), dec.len()), (43, 32));
        assert_eq!(URL_SAFE_NO_PAD.encode(dec), v);
        assert!(seen.insert(v.to_owned()));
    };

    let gh = s.send(Method::GET, "/auth/github", None, None).await;
    assert_eq!(gh.status(), 302);
    let gh_loc = Url::parse(gh.headers()["location"].to_str().unwrap()).unwrap();
    assert_eq!(gh_loc.host_str(), Some("github.com"));
    let gp: BTreeMap<String, String> = gh_loc.query_pairs().into_owned().collect();
    assert_eq!(gp["client_id"], "t17-github-client");
    assert_eq!(gp["redirect_uri"], format!("{}/auth/callback", s.origin));
    assert_eq!(gp["scope"], "read:user user:email");
    assert_eq!(gp["code_challenge_method"], "S256");
    check_b64(&gp["state"], &mut seen);
    check_b64(&gp["code_challenge"], &mut seen);
    let gh_sc = gh.headers()["set-cookie"].to_str().unwrap().to_owned();
    assert!(gh_sc.contains("HttpOnly") && gh_sc.contains("SameSite=Lax"));
    let gh_ck = pp_testkit::session_cookie(&gh_sc);
    let gh_val = gh_ck.strip_prefix("oauth_state=").unwrap();
    check_b64(gh_val, &mut seen);
    assert_ne!(gh_val, gp["state"]);

    let dc = s.send(Method::GET, "/auth/discord", None, None).await;
    assert_eq!(dc.status(), 302);
    let dc_loc = Url::parse(dc.headers()["location"].to_str().unwrap()).unwrap();
    assert_eq!(dc_loc.host_str(), Some("discord.com"));
    let dp: BTreeMap<String, String> = dc_loc.query_pairs().into_owned().collect();
    assert_eq!(dp["client_id"], "t17-discord-client");
    assert_eq!(
        dp["redirect_uri"],
        format!("{}/auth/discord/callback", s.origin)
    );
    assert_eq!(
        (dp["response_type"].as_str(), dp["scope"].as_str()),
        ("code", "identify email")
    );
    assert!(!dp.contains_key("code_challenge"));
    check_b64(&dp["state"], &mut seen);
    let dc_ck = pp_testkit::session_cookie(dc.headers()["set-cookie"].to_str().unwrap());
    assert_ne!(dc_ck.strip_prefix("oauth_state=").unwrap(), dp["state"]);

    for p in ["/auth/github", "/auth/discord"] {
        assert_eq!(
            s.raw_get(p, &[("Sec-Fetch-Site", "cross-site")])
                .await
                .status(),
            403
        );
    }
    for p in ["/auth/callback", "/auth/discord/callback"] {
        let r = s.raw_get(p, &[("Sec-Fetch-Site", "cross-site")]).await;
        assert_err(parse_json(r).await, 400, "Invalid OAuth state");
        for (h, v) in [
            ("Host", "evil.example"),
            ("Origin", "https://github.com"),
            ("Forwarded", "host=evil.example"),
            ("X-Forwarded-Host", "evil.example"),
        ] {
            let pq = format!("{p}?code=x&state=y");
            assert_eq!(s.raw_get(&pq, &[(h, v)]).await.status(), 403);
        }
    }

    let (gs, ds) = (&gp["state"], &dp["state"]);
    let (ghk, dck) = (gh_ck.as_str(), dc_ck.as_str());
    let big_code = "c".repeat(4097);
    fn cb(q: String, ck: Option<&str>) -> (String, Option<&str>) {
        (format!("/auth/callback?{q}"), ck)
    }
    for (pq, ck) in [
        cb(format!("state={gs}"), Some(ghk)),
        cb(format!("code=&state={gs}"), Some(ghk)),
        cb(format!("code={big_code}&state={gs}"), Some(ghk)),
        cb("code=allow".into(), Some(ghk)),
        cb(format!("code=allow&state={gs}"), None),
        cb("code=allow&state=tampered".into(), Some(ghk)),
        cb(
            format!("code=allow&state={gs}"),
            Some("oauth_state=tampered"),
        ),
        (
            format!("/auth/discord/callback?code=allow&state={gs}"),
            Some(ghk),
        ),
        cb(format!("code=allow&state={ds}"), Some(dck)),
    ] {
        let mut hs = vec![("Sec-Fetch-Site", "cross-site")];
        if let Some(c) = ck {
            hs.push(("Cookie", c));
        }
        let resp = s.raw_get(&pq, &hs).await;
        assert!(resp.headers().get("set-cookie").is_none());
        assert_err(parse_json(resp).await, 400, "Invalid OAuth state");
    }
    assert_eq!(s.counts(), (0, 0, 0));

    // OAuth-only user HTTP branches & linked identity resolution.
    let o_email = "oauth-only@example.com";
    let (o_uid, o_ck) = oauth_login(&s.auth, Provider::Github, "gh-only-406", Some(o_email)).await;
    let (st, mo) = s.get("/auth/me", Some(&o_ck)).await;
    assert_eq!(st, 200);
    assert_user(&mo, "github", false);
    assert_eq!(s.login_st(o_email, "any").await, 401);
    let chg = json!({"current_password": "irrelevant", "new_password": "password-1234"});
    let chg_res = s.post("/auth/change-password", chg, Some(&o_ck)).await;
    assert_err(chg_res, 400, "This account uses OAuth sign-in only");

    let rtok = s.forgot_tok(o_email).await;
    let rb = json!({"token": rtok, "password": "oauth-added-pass"});
    let rresp = s
        .send(Method::POST, "/auth/reset-password", Some(rb), None)
        .await;
    assert_eq!(rresp.status(), 200);
    let rck = cookie_pair(&rresp);
    assert_eq!(s.me(&o_ck).await, 401);
    let (_, ma) = s.get("/auth/me", Some(&rck)).await;
    assert_eq!(ma["user"]["user_id"], o_uid);
    assert_user(&ma, "email", true);
    assert_eq!(s.login_st(o_email, "oauth-added-pass").await, 200);

    let lreg = s
        .register("linked@example.com", "linked-pass-1234", "Linked")
        .await;
    assert_eq!(lreg.status(), 200);
    let lck = cookie_pair(&lreg);
    let link = AuthRequest::LinkIdentity {
        session: Secret::new(raw_token(&lck).into()),
        provider: Provider::Discord,
        provider_user_id: "dc-linked-406".into(),
    };
    call_auth(&s.auth, link).await;
    let (_, dc_ck_sess) = oauth_login(
        &s.auth,
        Provider::Discord,
        "dc-linked-406",
        Some("other@example.com"),
    )
    .await;
    let (_, ml) = s.get("/auth/me", Some(&dc_ck_sess)).await;
    assert_user(&ml, "discord", true);
    s.close().await;
}

#[tokio::test]
async fn ticket_t_17_credentials_single_writer_guards_and_root_routing() {
    let opts = Options {
        dev_reset: true,
        ..Options::default()
    };
    let mut s = Server::start(opts, no_providers()).await;
    let (em, pw) = ("guards@example.com", "guards-pass-1234");
    let reg = s.register(em, pw, "Guards").await;
    assert_eq!(reg.status(), 200);
    let ck = cookie_pair(&reg);
    let (_, rb) = parse_json(reg).await;
    let tenant = rb["user"]["user_id"].as_str().unwrap().to_owned();

    let dup = parse_json(s.register(em, pw, "Dup").await).await;
    assert_err(dup, 409, "Email already registered");

    let (st_k, kj) = s.post("/settings/api-keys", json!({}), Some(&ck)).await;
    assert_eq!(st_k, 201);
    let kid = kj["id"].as_str().unwrap().to_owned();

    // Auth & API-key routes are root-only (`/`), matching Node; `/api/v1` and `/api/v2` stay 404.
    let v1_del = format!("/api/v1/settings/api-keys/{kid}");
    let v1_reg = format!("/api/v1/settings/api-keys/{kid}/regenerate");
    for (m, p) in [
        (Method::GET, "/api/v1/auth/status"),
        (Method::GET, "/api/v1/auth/me"),
        (Method::GET, "/api/v2/auth/me"),
        (Method::POST, "/api/v1/auth/register"),
        (Method::POST, "/api/v1/auth/login"),
        (Method::POST, "/api/v1/auth/logout"),
        (Method::POST, "/api/v1/auth/forgot-password"),
        (Method::POST, "/api/v1/auth/reset-password"),
        (Method::POST, "/api/v1/auth/change-password"),
        (Method::GET, "/api/v1/settings/api-keys"),
        (Method::POST, "/api/v1/settings/api-keys"),
        (Method::DELETE, v1_del.as_str()),
        (Method::POST, v1_reg.as_str()),
    ] {
        let body = (m != Method::GET && m != Method::DELETE).then(|| json!({}));
        let st = s.send(m.clone(), p, body, Some(&ck)).await.status();
        assert_eq!(st, 404, "404 on {m} {p}");
    }

    let before = s.counts();
    let cfg =
        AuthHttpConfig::new(&s.origin, CookieTransport::LoopbackHttp, false, None, true).unwrap();
    let gr = auth_router(cfg, s.auth.clone(), no_providers(), ResetMailer::disabled());
    let key_regen = format!("/settings/api-keys/{kid}/regenerate");
    let key_del = format!("/settings/api-keys/{kid}");

    let (h, o, c, ct) = (
        s.host.as_str(),
        s.origin.as_str(),
        ck.as_str(),
        "application/json",
    );
    let mut bad_hs: Vec<Vec<(&str, &str)>> = vec![
        vec![("host", h), ("cookie", c), ("content-type", ct)],
        vec![
            ("host", h),
            ("origin", o),
            ("origin", o),
            ("cookie", c),
            ("content-type", ct),
        ],
    ];
    for (k, v) in [
        ("origin", "http://evil.example"),
        ("origin", "null"),
        ("host", "evil.example"),
        ("forwarded", "host=evil.example"),
        ("x-forwarded-for", "203.0.113.10"),
        ("sec-fetch-site", "cross-site"),
    ] {
        let mut hs = vec![
            ("host", if k == "host" { v } else { h }),
            ("origin", if k == "origin" { v } else { o }),
            ("cookie", c),
            ("content-type", ct),
        ];
        if !matches!(k, "host" | "origin") {
            hs.push((k, v));
        }
        bad_hs.push(hs);
    }

    let j_reg = r#"{"email":"forged@example.com","password":"password-1234"}"#;
    let j_log = r#"{"email":"guards@example.com","password":"guards-pass-1234"}"#;
    let j_chg = r#"{"current_password":"guards-pass-1234","new_password":"other-pass-1234"}"#;
    let j_rst = r#"{"token":"forged","password":"other-pass-1234"}"#;
    for (m, p, b) in [
        ("POST", "/auth/register", j_reg),
        ("POST", "/auth/login", j_log),
        ("POST", "/auth/change-password", j_chg),
        ("POST", "/auth/logout", "{}"),
        (
            "POST",
            "/auth/forgot-password",
            r#"{"email":"guards@example.com"}"#,
        ),
        ("POST", "/auth/reset-password", j_rst),
        ("POST", "/settings/api-keys", "{}"),
        ("POST", key_regen.as_str(), "{}"),
        ("DELETE", key_del.as_str(), ""),
    ] {
        for hs in &bad_hs {
            assert_eq!(hit_lb(&gr, m, p, hs, b).await, 403, "CSRF {m} {p}");
        }
    }

    // Non-loopback peer requires NetworkAdmission and obeys admitted Host/Origin.
    let lan_peer = "192.0.2.10:42000";
    let lb_h = [("host", h), ("origin", o), ("cookie", c)];
    assert_eq!(
        hit_st(&gr, lan_peer, "GET", "/auth/me", &lb_h, "").await,
        403
    );
    let lan_r = gr.clone().layer(middleware::from_fn(
        |mut req: HttpRequest<Body>, next: Next| async move {
            req.extensions_mut().insert(NetworkAdmission {
                origin: "http://192.0.2.20:8080".into(),
                host: "192.0.2.20:8080".into(),
            });
            next.run(req).await
        },
    ));
    let lan_h = [
        ("host", "192.0.2.20:8080"),
        ("origin", "http://192.0.2.20:8080"),
        ("cookie", c),
    ];
    assert_eq!(
        hit_st(&lan_r, lan_peer, "GET", "/auth/me", &lan_h, "").await,
        200
    );
    assert_eq!(
        hit_st(&lan_r, lan_peer, "GET", "/auth/me", &lb_h, "").await,
        403
    );

    // Body (> 16384 -> 400; CSRF checked first -> 403) and URI (> 16384 -> 414) limits.
    let big = format!(
        r#"{{"email":"guards@example.com","password":"{}"}}"#,
        "p".repeat(17000)
    );
    let p_ok = [("host", h), ("origin", o), ("content-type", ct)];
    let p_bad = [
        ("host", h),
        ("origin", "http://evil.example"),
        ("content-type", ct),
    ];
    assert_eq!(hit_lb(&gr, "POST", "/auth/login", &p_ok, &big).await, 400);
    assert_eq!(hit_lb(&gr, "POST", "/auth/login", &p_bad, &big).await, 403);
    let big_uri = format!("/auth/status?pad={}", "x".repeat(16400));
    assert_eq!(hit_lb(&gr, "GET", &big_uri, &[("host", h)], "").await, 414);
    assert_eq!(s.counts(), before);

    // Single-writer lock & table ownership: second WriterOwner and Settings write both refuse.
    let second = WriterOwner::open(&s.directory, Limits::default());
    assert!(format!("{:#}", second.err().unwrap()).contains("Data directory already owned"));
    let cmd = SettingCommand::Set(Setting {
        tenant,
        key: "api_keys_v1".into(),
        value: "[]".into(),
    });
    let serr = s
        .owner()
        .client()
        .submit(cmd, &AtomicBool::new(false), Duration::from_secs(5))
        .unwrap_err();
    assert_eq!(
        serr.to_string(),
        "Setting api_keys_v1 is owned by auth and changes only through auth requests"
    );

    // Per-router rate limits on an isolated router: 20/min credential mutations, 10/min key creation.
    let rcfg = AuthHttpConfig::new(o, CookieTransport::LoopbackHttp, false, None, true).unwrap();
    let rr = auth_router(
        rcfg,
        s.auth.clone(),
        no_providers(),
        ResetMailer::disabled(),
    );
    let peer = "127.0.0.1:42001";
    for attempt in 1..=21 {
        let want = if attempt <= 20 { 400 } else { 429 };
        assert_eq!(
            hit_st(&rr, peer, "POST", "/auth/login", &p_ok, "{}").await,
            want
        );
    }
    let kh = [
        ("host", h),
        ("origin", o),
        ("cookie", c),
        ("content-type", ct),
    ];
    for attempt in 1..=11 {
        let want = if attempt <= 10 { 201 } else { 429 };
        assert_eq!(
            hit_st(&rr, peer, "POST", "/settings/api-keys", &kh, "{}").await,
            want
        );
    }

    // Shutting down single WriterOwner leaves auth_router returning 503 with zero fallback.
    s.drop_owner();
    let creds = json!({"email": em, "password": pw});
    let reg_after = json!({"email": "after@example.com", "password": pw});
    let rst = json!({"token": "tok", "password": pw});
    let chg = json!({"current_password": "a", "new_password": "b"});
    for (m, p, body) in [
        (Method::GET, "/health", None),
        (Method::GET, "/auth/status", None),
        (Method::GET, "/auth/me", None),
        (Method::POST, "/auth/login", Some(creds)),
        (Method::POST, "/auth/register", Some(reg_after)),
        (Method::POST, "/auth/logout", Some(json!({}))),
        (
            Method::POST,
            "/auth/forgot-password",
            Some(json!({"email": em})),
        ),
        (Method::POST, "/auth/reset-password", Some(rst)),
        (Method::POST, "/auth/change-password", Some(chg)),
        (Method::GET, "/settings/api-keys", None),
        (Method::POST, "/settings/api-keys", Some(json!({}))),
    ] {
        let resp = parse_json(s.send(m, p, body, Some(&ck)).await).await;
        assert_err(resp, 503, "Authentication temporarily unavailable");
    }

    let s = s.restart(no_providers()).await;
    assert_eq!((s.me(&ck).await, s.login_st(em, pw).await), (200, 200));
    s.close().await;
}
