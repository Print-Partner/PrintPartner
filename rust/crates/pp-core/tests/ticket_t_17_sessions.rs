//! GRE-407 (`T-17-sessions`): composed `pp-core` HTTP, WebSocket, MCP (`/mcp`),
//! and `Gateway::start_rust_only` proofs for legacy `pp_session` cookies and
//! `ppk_` API keys, TTL expiration, single-user vs multi-user tenant derivation
//! and `OwnerMappingRequired` (`403`), session/key invalidation across restart,
//! and desktop bootstrap/envelope non-privilege and clean sign-out.

use axum::http::Method;
use pp_api::{problem::without_envelope, serving::Serving};
use pp_core::{
    DesktopRebuild,
    rebuild_api::{
        AuthHttpConfig, AuthRoutes, CookieTransport, ProviderClient, ResetMailer, desktop_policy,
        draft_router, job_router, product_router, read_router,
    },
};
use pp_gateway::{
    Gateway, HostReadError, MoonrakerHost, MoonrakerHosts, RustStatus, ServedUi, SignOut,
};
use pp_storage::{
    Limits, WriterOwner,
    auth::{
        AuthPolicy, FirstUserTenant, RegistrationPolicy, Secret, SessionTenantPolicy,
        rebuild::AuthLifetimes,
    },
    jobs::{
        CompletedResult, Credential as JobCredential, JobKind, Outcome as JobOutcome,
        Payload as JobPayload, SourceUpdatesResult, UserOperation, WorkerAdmission,
        WorkerOperation,
    },
};
use reqwest::{Client, header::HeaderMap};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    ops::Deref,
    path::Path,
    sync::{Arc, Mutex, atomic::AtomicBool},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

const PASSWORD: &str = "sessions-pass-1234";
const LEGACY_KEY: &str = "ppk_1212121212121212121212121212121212121212121212121212121212121212";
const LEGACY_KEY_B64: &str =
    "cHBrXzEyMTIxMjEyMTIxMjEyMTIxMjEyMTIxMjEyMTIxMjEyMTIxMjEyMTIxMjEyMTIxMjEyMTIxMjEyMTIxMjEyMTI=";
const LEGACY_KEY_HMAC: &str = "02ea6a27919f5a598dfab53b246d464dde14dcb5233309302dfbfb19d21a1d7a";
const PLAINTEXT_KEY: &str = "ppk_3434343434343434343434343434343434343434343434343434343434343434";
const OWNER_MSG: &str = "Explicit account owner mapping is required";

struct NoHosts;
impl MoonrakerHosts for NoHosts {
    fn read(
        &self,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Vec<MoonrakerHost>, HostReadError>> + Send>,
    > {
        Box::pin(async { Ok(Vec::new()) })
    }
}

struct ApiClient {
    origin: String,
    client: Client,
}

impl ApiClient {
    fn new(origin: String) -> Self {
        let b = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none());
        Self {
            origin,
            client: b.timeout(Duration::from_secs(10)).build().unwrap(),
        }
    }

    async fn send(
        &self,
        m: Method,
        p: &str,
        hs: &[(&str, &str)],
        body: Option<Value>,
    ) -> reqwest::Response {
        let mut r = self
            .client
            .request(m, format!("{}{p}", self.origin))
            .header("Origin", &self.origin);
        for (k, v) in hs {
            r = r.header(*k, *v);
        }
        if let Some(b) = body {
            r = r.json(&b);
        }
        r.send().await.unwrap()
    }

    async fn json(
        &self,
        m: Method,
        p: &str,
        hs: &[(&str, &str)],
        body: Option<Value>,
    ) -> (u16, Value, HeaderMap) {
        let r = self.send(m, p, hs, body).await;
        let st = r.status().as_u16();
        let out = r.headers().clone();
        let val = r.json::<Value>().await.unwrap_or(Value::Null);
        (st, without_envelope(val), out)
    }

    async fn get(&self, p: &str, ck: &str) -> (u16, Value) {
        self.get_h(p, &[("Cookie", ck)]).await
    }
    async fn get_h(&self, p: &str, hs: &[(&str, &str)]) -> (u16, Value) {
        let (s, v, _) = self.json(Method::GET, p, hs, None).await;
        (s, v)
    }
    async fn key_get(&self, p: &str, key: &str) -> (u16, Value) {
        self.get_h(p, &[("Authorization", &format!("Bearer {key}"))])
            .await
    }
    async fn post(&self, p: &str, ck: &str, b: Value) -> (u16, Value, HeaderMap) {
        self.json(Method::POST, p, &[("Cookie", ck)], Some(b)).await
    }
    async fn post_anon(&self, p: &str, b: Value) -> (u16, Value, HeaderMap) {
        self.json(Method::POST, p, &[], Some(b)).await
    }
    async fn del(&self, p: &str, ck: &str) -> (u16, Value) {
        let (s, v, _) = self.json(Method::DELETE, p, &[("Cookie", ck)], None).await;
        (s, v)
    }

    async fn register(&self, email: &str, extra: Option<&str>) -> (String, Value) {
        let h: Vec<_> = extra.map(|c| ("Cookie", c)).into_iter().collect();
        let body = json!({ "email": email, "password": PASSWORD });
        let (st, v, rh) = self
            .json(Method::POST, "/auth/register", &h, Some(body))
            .await;
        assert_eq!(st, 200, "register {email}: {v}");
        (set_cookie(&rh), v)
    }

    async fn login(&self, email: &str, pass: &str, extra: Option<&str>) -> String {
        let h: Vec<_> = extra.map(|c| ("Cookie", c)).into_iter().collect();
        let body = json!({ "email": email, "password": pass });
        let (st, v, rh) = self.json(Method::POST, "/auth/login", &h, Some(body)).await;
        assert_eq!(st, 200, "login {email}: {v}");
        set_cookie(&rh)
    }

    async fn create_plan(&self, hs: &[(&str, &str)], name: &str) -> i64 {
        let (st, b, _) = self
            .json(
                Method::POST,
                "/api/v2/plans",
                hs,
                Some(json!({ "name": name })),
            )
            .await;
        assert_eq!(st, 200, "create plan {name}: {b}");
        b["id"].as_i64().unwrap()
    }

    async fn create_key(&self, ck: &str) -> (String, String, Value) {
        let (st, b, _) = self.post("/settings/api-keys", ck, json!({})).await;
        assert_eq!(st, 201, "create api key: {b}");
        (
            b["id"].as_str().unwrap().to_owned(),
            b["key"].as_str().unwrap().to_owned(),
            b,
        )
    }

    async fn ws_err(&self, p: &str, hs: &[(&str, &str)]) -> (u16, Value) {
        WsStream::connect(&self.origin, p, hs)
            .await
            .err()
            .expect("expected WS rejection")
    }
    async fn ws_ck(&self, j: &str, ck: &str) -> WsStream {
        WsStream::connect(&self.origin, &format!("/ws/jobs/{j}"), &[("Cookie", ck)])
            .await
            .unwrap()
    }
    async fn ws_key(&self, j: &str, key: &str) -> WsStream {
        WsStream::connect(
            &self.origin,
            &format!("/ws/jobs/{j}"),
            &[("Authorization", &format!("Bearer {key}"))],
        )
        .await
        .unwrap()
    }

    async fn mcp_post(
        &self,
        p: &str,
        hs: &[(&str, &str)],
        body: Value,
    ) -> (u16, Option<String>, Value) {
        let mut req = self
            .client
            .post(format!("{}{p}", self.origin))
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json")
            .body(body.to_string());
        for (k, v) in hs {
            req = req.header(*k, *v);
        }
        let mut resp = req.send().await.unwrap();
        let st = resp.status().as_u16();
        let sid = resp
            .headers()
            .get("mcp-session-id")
            .map(|v| v.to_str().unwrap().to_owned());
        if st == 202 {
            return (st, sid, Value::Null);
        }
        if st >= 300 {
            let text = resp.text().await.unwrap();
            return (
                st,
                sid,
                serde_json::from_str(&text).unwrap_or(Value::String(text)),
            );
        }
        if resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .contains("application/json")
        {
            return (st, sid, resp.json::<Value>().await.unwrap_or(Value::Null));
        }
        let mut raw = String::new();
        while let Ok(Ok(Some(chunk))) =
            tokio::time::timeout(Duration::from_secs(5), resp.chunk()).await
        {
            raw.push_str(std::str::from_utf8(&chunk).unwrap());
            if let Some(m) = raw
                .lines()
                .filter_map(|l| l.strip_prefix("data:"))
                .find_map(|d| serde_json::from_str(d.trim()).ok())
            {
                return (st, sid, m);
            }
        }
        (st, sid, Value::Null)
    }

    async fn mcp_open_auth(&self, auth: (&str, &str)) -> String {
        let (st, sid, msg) = self
            .mcp_post("/mcp", &[auth], mcp_init_body("t17-sessions"))
            .await;
        assert_eq!(st, 200, "mcp init: {msg}");
        let sid = sid.expect("mcp-session-id");
        let hs = [
            auth,
            ("mcp-session-id", &sid),
            ("mcp-protocol-version", "2025-06-18"),
        ];
        assert_eq!(
            self.mcp_post(
                "/mcp",
                &hs,
                json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
            )
            .await
            .0,
            202
        );
        sid
    }

    async fn mcp_open_key(&self, key: &str) -> String {
        self.mcp_open_auth(("Authorization", &format!("Bearer {key}")))
            .await
    }

    async fn mcp_list_auth(&self, p: &str, auth: (&str, &str), sid: &str) -> (u16, Value) {
        let call = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "list_plans", "arguments": {} } });
        let hs = [
            auth,
            ("mcp-session-id", sid),
            ("mcp-protocol-version", "2025-06-18"),
        ];
        let (st, _, msg) = self.mcp_post(p, &hs, call).await;
        if st != 200 {
            return (st, msg);
        }
        (
            st,
            serde_json::from_str(msg["result"]["content"][0]["text"].as_str().unwrap()).unwrap(),
        )
    }

    async fn mcp_list_key(&self, key: &str, sid: &str) -> (u16, Value) {
        self.mcp_list_auth("/mcp", ("Authorization", &format!("Bearer {key}")), sid)
            .await
    }

    async fn bad_sess(&self, ck: &str, job_id: &str) {
        for p in ["/auth/me", "/api/v2/plans", "/settings/api-keys"] {
            assert_eq!(self.get(p, ck).await.0, 401, "GET {p}");
        }
        assert_eq!(
            self.ws_err(&format!("/ws/jobs/{job_id}"), &[("Cookie", ck)])
                .await
                .0,
            401
        );
    }

    async fn bad_key(&self, key: &str, job_id: &str, mcp_sid: Option<&str>) {
        assert_eq!(self.key_get("/api/v2/plans", key).await.0, 401);
        let b = format!("Bearer {key}");
        assert_eq!(
            self.ws_err(&format!("/ws/jobs/{job_id}"), &[("Authorization", &b)])
                .await
                .0,
            401
        );
        let init = mcp_init_body("t17-revoked");
        for p in ["/mcp", "/api/v1/mcp"] {
            assert_eq!(
                self.mcp_post(p, &[("Authorization", &b)], init.clone())
                    .await
                    .0,
                401
            );
            if let Some(sid) = mcp_sid {
                assert_eq!(
                    self.mcp_list_auth(p, ("Authorization", &b), sid).await.0,
                    401
                );
            }
        }
    }
}

struct ComposedServer {
    api: ApiClient,
    owner: Arc<Mutex<WriterOwner>>,
    policy: AuthPolicy,
    serving: Option<Serving>,
}

impl Deref for ComposedServer {
    type Target = ApiClient;
    fn deref(&self) -> &Self::Target {
        &self.api
    }
}

impl ComposedServer {
    async fn open(data: &Path, policy: AuthPolicy, tenant: &str) -> Self {
        Self::start(data, policy, AuthLifetimes::default(), tenant, false, false).await
    }

    async fn start(
        data: &Path,
        policy: AuthPolicy,
        lifetimes: AuthLifetimes,
        tenant: &str,
        multi: bool,
        reset: bool,
    ) -> Self {
        let owner = WriterOwner::open_with_job_feature_admission(data, Limits::default())
            .unwrap()
            .0;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let rb = DesktopRebuild::from_value(Some("1"));
        let drafts = draft_router(rb, &owner, policy, lifetimes, &origin, tenant, None)
            .unwrap()
            .unwrap();
        let jobs = job_router(rb, &owner, policy, &origin, tenant)
            .unwrap()
            .unwrap();
        let owner = Arc::new(Mutex::new(owner));
        let http = AuthHttpConfig::new(&origin, CookieTransport::LoopbackHttp, multi, None, reset)
            .unwrap();
        let auth = AuthRoutes {
            http,
            policy,
            lifetimes,
            providers: ProviderClient::new(None, None).unwrap(),
            mail: ResetMailer::disabled(),
        };
        let reads = read_router(rb, Arc::clone(&owner), auth, &origin, tenant, None)
            .unwrap()
            .unwrap();
        let serving = Serving::start(listener, reads.merge(drafts).merge(jobs));
        Self {
            api: ApiClient::new(origin),
            owner,
            policy,
            serving: Some(serving),
        }
    }

    fn enqueue(&self, ck: &str, idem: &str) -> String {
        enqueue_check_job(&self.owner, self.policy, session_token(ck), idem)
    }

    fn finish(&self, job_id: &str) {
        finish_queued_job(&self.owner, self.policy, job_id);
    }

    async fn shutdown(mut self) {
        if let Some(mut s) = self.serving.take() {
            s.stop().await.unwrap();
        }
        Arc::into_inner(self.owner)
            .expect("router still holds WriterOwner")
            .into_inner()
            .unwrap()
            .shutdown()
            .unwrap();
    }
}

struct GatewayHarness {
    api: ApiClient,
    desktop_cookie: String,
    owner: Arc<Mutex<WriterOwner>>,
    gateway: Gateway,
    _assets: tempfile::TempDir,
}

impl Deref for GatewayHarness {
    type Target = ApiClient;
    fn deref(&self) -> &Self::Target {
        &self.api
    }
}

impl GatewayHarness {
    async fn start(data: &Path, sign_out: SignOut) -> Self {
        let assets = pp_testkit::private_temp_dir(None).unwrap();
        std::fs::write(
            assets.path().join("index.html"),
            "<!doctype html><html><body>Print Partner</body></html>",
        )
        .unwrap();
        let owner = Arc::new(Mutex::new(
            WriterOwner::open_with_job_feature_admission(data, Limits::default())
                .unwrap()
                .0,
        ));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let product = product_router(
            DesktopRebuild::from_value(Some("1")),
            Arc::clone(&owner),
            &origin,
            None,
        )
        .unwrap()
        .unwrap();
        let (_tx, rx) = tokio::sync::watch::channel(RustStatus::Ready);
        let ui = ServedUi::Legacy(assets.path().to_path_buf());
        let mut gw = Gateway::start_rust_only(
            listener,
            ui,
            move |_| product,
            rx,
            Arc::new(NoHosts),
            sign_out,
        )
        .unwrap();
        let api = ApiClient::new(origin);
        let boot = api
            .client
            .get(gw.take_launch_target().unwrap().into_url())
            .send()
            .await
            .unwrap();
        assert_eq!(boot.status(), 303);
        let desktop_cookie =
            pp_testkit::session_cookie(boot.headers()["set-cookie"].to_str().unwrap());
        Self {
            api,
            desktop_cookie,
            owner,
            gateway: gw,
            _assets: assets,
        }
    }

    fn cookies_with(&self, ck: &str) -> String {
        format!("{}; {ck}", self.desktop_cookie)
    }

    async fn shutdown(self) {
        self.gateway.drain().await;
        self.gateway.stop().await.unwrap();
        Arc::into_inner(self.owner)
            .expect("gateway still holds WriterOwner")
            .into_inner()
            .unwrap()
            .shutdown()
            .unwrap();
    }
}

fn mcp_init_body(name: &str) -> Value {
    json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": name, "version": "1.0" } }
    })
}

fn set_cookie(h: &HeaderMap) -> String {
    pp_testkit::session_cookie(h["set-cookie"].to_str().unwrap())
}
fn session_token(cookie: &str) -> &str {
    cookie.strip_prefix("pp_session=").unwrap()
}
fn sha256_hex(raw: &str) -> String {
    hex::encode(Sha256::digest(raw.as_bytes()))
}

fn db_str(data: &Path, sql: &str, p: &[&dyn rusqlite::ToSql]) -> String {
    open_db(data, true).query_row(sql, p, |r| r.get(0)).unwrap()
}

fn open_db(data: &Path, read_only: bool) -> Connection {
    let p = data.join("print-partner.db");
    let db = if read_only {
        Connection::open_with_flags(p, OpenFlags::SQLITE_OPEN_READ_ONLY)
    } else {
        Connection::open(p)
    }
    .unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    db
}

fn enqueue_check_job(
    owner: &Mutex<WriterOwner>,
    policy: AuthPolicy,
    token: &str,
    idem: &str,
) -> String {
    let jobs = owner.lock().unwrap().jobs(policy).unwrap();
    let cancel = AtomicBool::new(false);
    let payload = JobPayload::CheckSourceUpdates {};
    let op = UserOperation::Enqueue {
        key: idem.to_owned(),
        payload_version: 1,
        payload,
    };
    let out = jobs
        .submit(
            JobCredential::Session(Secret::new(token.to_owned())),
            op,
            &cancel,
            Duration::from_secs(5),
        )
        .unwrap()
        .receive()
        .unwrap();
    let JobOutcome::Job(job, _) = out else {
        panic!("expected enqueued job");
    };
    job.job_id
}

fn finish_queued_job(owner: &Mutex<WriterOwner>, policy: AuthPolicy, job_id: &str) {
    let adm = WorkerAdmission {
        kinds: vec![(JobKind::CheckSourceUpdates, 1)],
        total: 1,
        per_resource: 1,
        lease_seconds: 60,
    };
    let worker = owner
        .lock()
        .unwrap()
        .job_worker_with_policy(policy, adm)
        .unwrap();
    let mut lease = worker.claim().unwrap().unwrap().lease;
    assert_eq!(lease.job_id(), job_id);
    let res = SourceUpdatesResult {
        checked: vec![],
        skipped: vec![],
        updates_available: 0,
        checked_count: 0,
    };
    worker
        .update(
            &mut lease,
            WorkerOperation::FinishPublic {
                artifact: None,
                result: Box::new(CompletedResult::SourceUpdates(res)),
            },
        )
        .unwrap();
}

struct WsStream(TcpStream);

impl WsStream {
    async fn connect(
        origin: &str,
        path: &str,
        hdrs: &[(&str, &str)],
    ) -> Result<Self, (u16, Value)> {
        let host = origin.strip_prefix("http://").unwrap();
        let mut stream = TcpStream::connect(host).await.unwrap();
        let mut req = format!(
            "GET {path} HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n"
        );
        for (k, v) in hdrs {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str("\r\n");
        stream.write_all(req.as_bytes()).await.unwrap();

        let mut head = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !head.ends_with(b"\r\n\r\n") {
                let mut byte = [0u8; 1];
                stream.read_exact(&mut byte).await.unwrap();
                head.push(byte[0]);
            }
        })
        .await
        .expect("ws handshake timeout");

        let hdr_text = String::from_utf8(head).unwrap();
        let status: u16 = hdr_text.split_whitespace().nth(1).unwrap().parse().unwrap();
        if status == 101 {
            return Ok(Self(stream));
        }
        let len = hdr_text
            .lines()
            .find_map(|l| {
                l.split_once(':')
                    .filter(|(n, _)| n.eq_ignore_ascii_case("content-length"))
                    .map(|(_, v)| v.trim().parse().unwrap())
            })
            .unwrap_or(0);
        let mut body = vec![0u8; len];
        if len > 0 {
            stream.read_exact(&mut body).await.unwrap();
        }
        Err((
            status,
            without_envelope(serde_json::from_slice(&body).unwrap_or(Value::Null)),
        ))
    }

    async fn read_frame(&mut self) -> (u8, Vec<u8>) {
        tokio::time::timeout(Duration::from_secs(6), async {
            let hdr = read_bytes(&mut self.0, 2).await;
            let len = match hdr[1] & 0x7f {
                126 => u16::from_be_bytes(read_bytes(&mut self.0, 2).await.try_into().unwrap())
                    as usize,
                127 => u64::from_be_bytes(read_bytes(&mut self.0, 8).await.try_into().unwrap())
                    as usize,
                n => n as usize,
            };
            (hdr[0] & 0x0f, read_bytes(&mut self.0, len).await)
        })
        .await
        .expect("ws frame read timeout")
    }

    async fn next_text(&mut self) -> Value {
        let (op, payload) = self.read_frame().await;
        assert_eq!(op, 1, "expected text frame, got opcode {op}");
        serde_json::from_slice(&payload).unwrap()
    }

    async fn expect_close(mut self, expected_code: u16, expected_reason: &str) {
        let (op, payload) = self.read_frame().await;
        assert_eq!(
            op,
            8,
            "expected close frame (no leaked text frames), got opcode {op} payload={}",
            String::from_utf8_lossy(&payload)
        );
        let code = u16::from_be_bytes([payload[0], payload[1]]);
        let reason = String::from_utf8(payload[2..].to_vec()).unwrap();
        assert_eq!((code, reason.as_str()), (expected_code, expected_reason));
    }
}

async fn read_bytes(s: &mut TcpStream, len: usize) -> Vec<u8> {
    let mut buf = vec![0u8; len];
    if len > 0 {
        s.read_exact(&mut buf).await.unwrap();
    }
    buf
}

#[tokio::test]
async fn ticket_t_17_sessions_legacy_formats_and_ttl_expiration() {
    let data = pp_testkit::private_temp_dir(None).unwrap();
    let policy = AuthPolicy {
        registration: RegistrationPolicy::Open,
        first_user: FirstUserTenant::NewUser,
        session_tenant: SessionTenantPolicy::AccountTenant,
    };

    // 1. Seed legacy pre-`provider` session row and legacy base64/plaintext `api_keys_v1`.
    let server = ComposedServer::open(data.path(), policy, "default").await;
    let (reg_cookie, reg_body) = server.register("legacy@example.test", None).await;
    let tenant = reg_body["user"]["user_id"].as_str().unwrap().to_owned();
    let job_id = server.enqueue(&reg_cookie, "legacy-job");
    server.shutdown().await;

    let legacy_token = "legacy-node-cookie-token-1";
    let legacy_digest = sha256_hex(legacy_token);
    let keys_json = json!([
        { "id": "legacy_b64", "keyHash": LEGACY_KEY_B64, "createdAt": "2025-01-01T00:00:00.000Z", "lastUsedAt": null, "expiresAt": null, "isActive": true },
        { "id": "legacy_raw", "keyHash": PLAINTEXT_KEY, "createdAt": "2025-01-01T00:00:00.000Z", "lastUsedAt": null, "expiresAt": null, "isActive": true }
    ]);
    {
        let db = open_db(data.path(), false);
        db.execute_batch("ALTER TABLE sessions DROP COLUMN provider; DELETE FROM sessions;")
            .unwrap();
        db.execute(
            "INSERT INTO sessions(id,user_id,expires_at) VALUES(?1,?2,'2999-01-01T00:00:00.000Z')",
            params![legacy_digest, tenant],
        )
        .unwrap();
        db.execute(
            "INSERT INTO app_settings(tenant_id,key,value) VALUES(?1,'api_keys_v1',?2)",
            params![tenant, keys_json.to_string()],
        )
        .unwrap();
    }

    let server = ComposedServer::open(data.path(), policy, &tenant).await;
    let legacy_cookie = format!("pp_session={legacy_token}");
    let (st, me) = server.get("/auth/me", &legacy_cookie).await;
    assert_eq!(st, 200);
    assert_eq!(me["user"]["provider"], "email");

    let dup_cookie = format!("{legacy_cookie}; {legacy_cookie}");
    for hdrs in [
        vec![("Cookie", dup_cookie.as_str())],
        vec![("Cookie", "pp_session=")],
        vec![
            ("Cookie", legacy_cookie.as_str()),
            ("X-Print-Partner-API-Key", LEGACY_KEY),
        ],
    ] {
        assert_eq!(
            server.get_h("/api/v2/plans", &hdrs).await.0,
            401,
            "expected 401 for {hdrs:?}"
        );
    }

    let plan_id = server
        .create_plan(
            &[("X-Print-Partner-API-Key", LEGACY_KEY)],
            "Legacy Key Plan",
        )
        .await;
    assert!(plan_id > 0);
    for key in [LEGACY_KEY, PLAINTEXT_KEY] {
        assert_eq!(server.key_get("/auth/me", key).await.0, 401);
        assert_eq!(server.key_get("/settings/api-keys", key).await.0, 401);
    }

    let mut ws_legacy = server.ws_key(&job_id, LEGACY_KEY).await;
    assert_eq!(ws_legacy.next_text().await["job_id"], job_id);
    drop(ws_legacy);

    let mcp_sid = server.mcp_open_key(LEGACY_KEY).await;
    let (mcp_st, mcp_plans) = server.mcp_list_key(LEGACY_KEY, &mcp_sid).await;
    assert_eq!(mcp_st, 200);
    assert_eq!(mcp_plans["plans"][0]["id"], plan_id);

    server.bad_key(LEGACY_KEY_B64, &job_id, None).await;
    server.shutdown().await;
    {
        let stored = db_str(
            data.path(),
            "SELECT value FROM app_settings WHERE tenant_id=?1 AND key='api_keys_v1'",
            &[&tenant],
        );
        let arr: Value = serde_json::from_str(&stored).unwrap();
        assert_eq!(arr[0]["keyHash"], LEGACY_KEY_HMAC);
        assert!(arr[0]["lastUsedAt"].is_string());
        assert_ne!(arr[1]["keyHash"], PLAINTEXT_KEY);
        let bad_hash = sha256_hex("bad-provider-token");
        open_db(data.path(), false)
            .execute("INSERT INTO sessions(id,user_id,expires_at,provider) VALUES(?1,?2,'2999-01-01T00:00:00.000Z','unknown')", params![bad_hash, tenant])
            .unwrap();
    }

    // 2. Short TTL expiration across HTTP, live WS (1008 "Session expired"), and MCP.
    let short =
        AuthLifetimes::shorter(Duration::from_secs(2), Some(Duration::from_secs(2))).unwrap();
    let s = ComposedServer::start(data.path(), policy, short, &tenant, false, false).await;
    assert_eq!(
        s.get("/auth/me", "pp_session=bad-provider-token").await.0,
        500
    );
    assert_eq!(
        s.get_h("/api/v2/plans", &[("X-Print-Partner-API-Key", LEGACY_KEY)])
            .await
            .0,
        200
    );

    let short_ck = s.login("legacy@example.test", PASSWORD, None).await;
    assert_ne!(session_token(&short_ck), legacy_token);
    let (short_key_id, short_key, key_meta) = s.create_key(&short_ck).await;
    assert!(short_key.starts_with("ppk_") && short_key.len() == 68);
    assert!(short_key_id.starts_with("key_") && key_meta["expiresAt"].is_string());

    let short_mcp_sid = s
        .mcp_open_auth(("X-Print-Partner-API-Key", &short_key))
        .await;
    let mut ws_short_sess = s.ws_ck(&job_id, &short_ck).await;
    let mut ws_short_key = s.ws_key(&job_id, &short_key).await;
    assert_eq!(ws_short_sess.next_text().await["job_id"], job_id);
    assert_eq!(ws_short_key.next_text().await["job_id"], job_id);

    tokio::time::sleep(Duration::from_millis(2400)).await;
    ws_short_sess.expect_close(1008, "Session expired").await;
    ws_short_key.expect_close(1008, "Session expired").await;

    s.bad_sess(&short_ck, &job_id).await;
    s.bad_key(&short_key, &job_id, Some(&short_mcp_sid)).await;

    open_db(data.path(), false)
        .execute(
            "UPDATE sessions SET expires_at='2000-01-01T00:00:00.000Z' WHERE id=?1",
            [&legacy_digest],
        )
        .unwrap();
    s.bad_sess(&legacy_cookie, &job_id).await;
    s.shutdown().await;
}

#[tokio::test]
async fn ticket_t_17_sessions_tenant_derivation_and_owner_mapping_required() {
    // 1. Single-user default tenant derivation (`desktop_policy()`).
    let single_dir = pp_testkit::private_temp_dir(None).unwrap();
    let single = ComposedServer::open(single_dir.path(), desktop_policy(), "default").await;
    let (owner_cookie, owner_reg) = single.register("single@example.test", None).await;
    assert_ne!(owner_reg["user"]["user_id"], "default");
    let (_, owner_key, _) = single.create_key(&owner_cookie).await;
    let default_plan_id = single
        .create_plan(&[("Cookie", &owner_cookie)], "Default Tenant Plan")
        .await;

    let (st, plans_by_key) = single.key_get("/api/v2/plans", &owner_key).await;
    assert_eq!(st, 200);
    assert_eq!(plans_by_key["profiles"][0]["id"], default_plan_id);

    let mcp_sid = single.mcp_open_key(&owner_key).await;
    let (mcp_st, mcp_plans) = single.mcp_list_key(&owner_key, &mcp_sid).await;
    assert_eq!(mcp_st, 200);
    assert_eq!(mcp_plans["plans"][0]["id"], default_plan_id);

    let dup_reg = single
        .post_anon(
            "/auth/register",
            json!({ "email": "second@example.test", "password": PASSWORD }),
        )
        .await;
    assert_eq!(dup_reg.0, 403);
    single.shutdown().await;
    let pt = db_str(
        single_dir.path(),
        "SELECT tenant_id FROM build_profiles WHERE id=?1",
        &[&default_plan_id],
    );
    let kt = db_str(
        single_dir.path(),
        "SELECT tenant_id FROM app_settings WHERE key='api_keys_v1'",
        &[],
    );
    assert_eq!((pt.as_str(), kt.as_str()), ("default", "default"));

    // 2. Multi-user account-tenant derivation (`AccountTenant`) + cross-tenant isolation.
    let multi_dir = pp_testkit::private_temp_dir(None).unwrap();
    let multi_policy = AuthPolicy {
        registration: RegistrationPolicy::Open,
        first_user: FirstUserTenant::NewUser,
        session_tenant: SessionTenantPolicy::AccountTenant,
    };
    let server = ComposedServer::start(
        multi_dir.path(),
        multi_policy,
        AuthLifetimes::default(),
        "default",
        true,
        false,
    )
    .await;
    let (cookie_a, reg_a) = server.register("user-a@example.test", None).await;
    let (cookie_b, reg_b) = server.register("user-b@example.test", None).await;
    let tenant_a = reg_a["user"]["user_id"].as_str().unwrap().to_owned();
    let tenant_b = reg_b["user"]["user_id"].as_str().unwrap().to_owned();
    assert_ne!(tenant_a, tenant_b);
    assert_ne!(tenant_a, "default");

    let (st, me_a) = server.get("/auth/me", &cookie_a).await;
    assert_eq!(st, 200);
    assert_eq!(me_a["multi_user"], true);

    let plan_a = server.create_plan(&[("Cookie", &cookie_a)], "Plan A").await;
    let plan_b = server.create_plan(&[("Cookie", &cookie_b)], "Plan B").await;
    let job_a = server.enqueue(&cookie_a, "job-a");
    let (key_a_id, key_a, _) = server.create_key(&cookie_a).await;
    let (_, key_b, _) = server.create_key(&cookie_b).await;

    let (st, list_b) = server.get("/api/v2/plans", &cookie_b).await;
    assert_eq!(st, 200);
    let ids_b: Vec<i64> = list_b["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_i64().unwrap())
        .collect();
    assert_eq!(ids_b, vec![plan_b]);
    assert!(!ids_b.contains(&plan_a));

    assert_eq!(
        server.get(&format!("/jobs/{job_a}"), &cookie_b).await.0,
        404
    );
    server
        .ws_ck(&job_a, &cookie_b)
        .await
        .expect_close(1008, "Job not found")
        .await;
    assert_eq!(
        server
            .del(&format!("/settings/api-keys/{key_a_id}"), &cookie_b)
            .await
            .0,
        404
    );
    assert_eq!(
        server
            .post(
                &format!("/settings/api-keys/{key_a_id}/regenerate"),
                &cookie_b,
                json!({})
            )
            .await
            .0,
        404
    );
    server.shutdown().await;

    let ta = ComposedServer::start(
        multi_dir.path(),
        multi_policy,
        AuthLifetimes::default(),
        &tenant_a,
        true,
        false,
    )
    .await;
    let mcp_sid_a = ta.mcp_open_key(&key_a).await;
    let (st, plans_a) = ta.mcp_list_key(&key_a, &mcp_sid_a).await;
    assert_eq!(st, 200);
    assert_eq!(plans_a["plans"].as_array().unwrap().len(), 1);
    assert_eq!(plans_a["plans"][0]["id"], plan_a);
    ta.bad_key(&key_b, &job_a, Some(&mcp_sid_a)).await;
    ta.shutdown().await;

    // 3. `OwnerMappingRequired` (`403`) when single-user policy sees multiple users.
    let gw = GatewayHarness::start(multi_dir.path(), SignOut::KeepsServing).await;
    let cookies_a = gw.cookies_with(&cookie_a);
    let (st, health) = gw.get("/health", &cookies_a).await;
    assert_eq!(st, 200);
    assert_eq!(health["owner_mapping_required"], true);
    assert_eq!(health["authenticated"], false);
    assert_eq!(health["degraded_detail"], OWNER_MSG);

    let (st, auth_status) = gw.get("/auth/status", &gw.desktop_cookie).await;
    assert_eq!(st, 200);
    assert_eq!(auth_status["setup_required"], false);

    let login_payload = json!({ "email": "user-a@example.test", "password": PASSWORD });
    let (st, login_body, _) = gw
        .post("/auth/login", &gw.desktop_cookie, login_payload)
        .await;
    assert_eq!(st, 403);
    assert_eq!(login_body["detail"], OWNER_MSG);

    let ck_a_hdr = [("Cookie", cookies_a.as_str())];
    for (method, path) in [
        (Method::GET, "/auth/me"),
        (Method::GET, "/api/v2/plans"),
        (Method::GET, "/settings/api-keys"),
        (Method::POST, "/settings/api-keys"),
        (Method::GET, "/api/v1/jobs"),
    ] {
        let body = (method == Method::POST).then(|| json!({}));
        let (st, resp, _) = gw.json(method.clone(), path, &ck_a_hdr, body).await;
        assert_eq!(st, 403, "{method} {path}: {resp}");
        assert_eq!(resp["detail"], OWNER_MSG, "{method} {path}");
    }

    let ws_err = gw.ws_err(&format!("/ws/jobs/{job_a}"), &ck_a_hdr).await;
    assert_eq!(ws_err.0, 403);
    assert_eq!(ws_err.1["detail"], OWNER_MSG);
    gw.shutdown().await;
}

#[tokio::test]
async fn ticket_t_17_sessions_revocation_invalidates_http_ws_and_mcp_across_reopen() {
    let data = pp_testkit::private_temp_dir(None).unwrap();
    let policy = desktop_policy();
    let server = ComposedServer::start(
        data.path(),
        policy,
        AuthLifetimes::default(),
        "default",
        false,
        true,
    )
    .await;

    let (s1, _) = server.register("revoke@example.test", None).await;
    let s2 = server.login("revoke@example.test", PASSWORD, None).await;
    let _plan_id = server.create_plan(&[("Cookie", &s1)], "Revoke Plan").await;
    let (k1_id, k1, _) = server.create_key(&s1).await;
    let (k2_id, k2, _) = server.create_key(&s1).await;
    let job1 = server.enqueue(&s2, "revoke-job-1");

    // Root-only routing on auth & api-key paths (unauthenticated `/api/v{1,2}/*` fails closed 401; authenticated -> 404).
    assert_eq!(server.get_h("/api/v1/auth/me", &[]).await.0, 401);
    assert_eq!(server.get_h("/api/v2/auth/me", &[]).await.0, 401);
    for (method, path) in [
        (Method::GET, "/api/v1/auth/me"),
        (Method::GET, "/api/v2/auth/me"),
        (Method::POST, "/api/v1/auth/logout"),
        (Method::GET, "/api/v1/settings/api-keys"),
        (Method::GET, "/api/v2/settings/api-keys"),
    ] {
        let body = (method == Method::POST).then(|| json!({}));
        assert_eq!(
            server.json(method, path, &[("Cookie", &s1)], body).await.0,
            404,
            "root-only leaked: {path}"
        );
    }

    // 1. `POST /auth/logout` closes s1's WS `1008 "Session revoked"` with zero leaked `done` frame; s2 receives `done`.
    let mut ws_s1 = server.ws_ck(&job1, &s1).await;
    let mut ws_s2 = server.ws_ck(&job1, &s2).await;
    assert_eq!(ws_s1.next_text().await["status"], "pending");
    assert_eq!(ws_s2.next_text().await["status"], "pending");

    let (st, out_body, out_hdrs) = server.post("/auth/logout", &s1, json!({})).await;
    assert_eq!(st, 200);
    assert_eq!(out_body, json!({ "ok": true }));
    assert!(
        out_hdrs["set-cookie"]
            .to_str()
            .unwrap()
            .contains("Max-Age=0")
    );

    server.finish(&job1);
    ws_s1.expect_close(1008, "Session revoked").await;
    let mut f = ws_s2.next_text().await;
    if f["status"] == "running" {
        f = ws_s2.next_text().await;
    }
    assert_eq!(f["status"], "done");
    ws_s2.expect_close(1000, "").await;
    let job2 = server.enqueue(&s2, "revoke-job-2");
    server.bad_sess(&s1, &job2).await;
    assert_eq!(server.get("/auth/me", &s2).await.0, 200);

    // 2. `POST /auth/change-password` revokes all prior sessions (s2 & s3) and mints s4.
    let s3 = server.login("revoke@example.test", PASSWORD, None).await;
    let mut ws_s2 = server.ws_ck(&job2, &s2).await;
    let mut ws_s3 = server.ws_ck(&job2, &s3).await;
    assert_eq!(ws_s2.next_text().await["job_id"], job2);
    assert_eq!(ws_s3.next_text().await["job_id"], job2);

    let pass2 = "changed-pass-1234";
    let body = json!({ "current_password": PASSWORD, "new_password": pass2 });
    let (st, chg_body, chg_hdrs) = server.post("/auth/change-password", &s3, body).await;
    assert_eq!(st, 200);
    assert_eq!(chg_body["ok"], true);
    let s4 = set_cookie(&chg_hdrs);

    ws_s2.expect_close(1008, "Session revoked").await;
    ws_s3.expect_close(1008, "Session revoked").await;
    server.bad_sess(&s2, &job2).await;
    server.bad_sess(&s3, &job2).await;

    // 3. `POST /auth/reset-password` revokes all prior sessions (s4 & s5) and mints s6.
    let s5 = server.login("revoke@example.test", pass2, None).await;
    let mut ws_s4 = server.ws_ck(&job2, &s4).await;
    let mut ws_s5 = server.ws_ck(&job2, &s5).await;
    assert_eq!(ws_s4.next_text().await["job_id"], job2);
    assert_eq!(ws_s5.next_text().await["job_id"], job2);

    let (st, forgot, _) = server
        .post_anon(
            "/auth/forgot-password",
            json!({ "email": "revoke@example.test" }),
        )
        .await;
    assert_eq!(st, 200);
    let reset_url = reqwest::Url::parse(forgot["dev_reset_url"].as_str().unwrap()).unwrap();
    let reset_tok = reset_url
        .query_pairs()
        .find(|(k, _)| k == "token")
        .unwrap()
        .1
        .into_owned();
    let rst_payload = json!({ "token": reset_tok, "password": "reset-pass-1234" });
    let (st, rst_body, rst_hdrs) = server.post_anon("/auth/reset-password", rst_payload).await;
    assert_eq!(st, 200, "{rst_body}");
    let s6 = set_cookie(&rst_hdrs);

    ws_s4.expect_close(1008, "Session revoked").await;
    ws_s5.expect_close(1008, "Session revoked").await;
    server.bad_sess(&s4, &job2).await;
    server.bad_sess(&s5, &job2).await;
    assert_eq!(server.get("/auth/me", &s6).await.0, 200);

    // 4. API-key regenerate & revoke immediately invalidate HTTP, live WS `1008`, and `/mcp`.
    let mcp_sid_k1 = server.mcp_open_key(&k1).await;
    assert_eq!(server.mcp_list_key(&k1, &mcp_sid_k1).await.0, 200);
    let mut ws_k1 = server.ws_key(&job2, &k1).await;
    let mut ws_k2 = server.ws_key(&job2, &k2).await;
    assert_eq!(ws_k1.next_text().await["job_id"], job2);
    assert_eq!(ws_k2.next_text().await["job_id"], job2);

    let (st, regen_body, _) = server
        .post(
            &format!("/settings/api-keys/{k1_id}/regenerate"),
            &s6,
            json!({}),
        )
        .await;
    assert_eq!(st, 201, "{regen_body}");
    let k1_new_id = regen_body["id"].as_str().unwrap().to_owned();
    let k1_new = regen_body["key"].as_str().unwrap().to_owned();

    ws_k1.expect_close(1008, "Session revoked").await;
    server.bad_key(&k1, &job2, Some(&mcp_sid_k1)).await;

    assert_eq!(server.mcp_list_key(&k1_new, &mcp_sid_k1).await.0, 404);
    let mcp_sid_k1_new = server.mcp_open_key(&k1_new).await;

    for id in [&k2_id, &k1_new_id] {
        let (st, body) = server.del(&format!("/settings/api-keys/{id}"), &s6).await;
        assert_eq!(st, 200);
        assert_eq!(body, json!({ "success": true }));
    }
    ws_k2.expect_close(1008, "Session revoked").await;
    server.bad_key(&k2, &job2, Some(&mcp_sid_k1_new)).await;
    server.bad_key(&k1_new, &job2, Some(&mcp_sid_k1_new)).await;
    server.bad_key("ppk_unknown_key", &job2, None).await;
    server.shutdown().await;

    // 5. Persistence across WriterOwner shutdown/reopen with no Node writer.
    assert!(!data.path().join(".desktop-owner.json").exists());
    let rows: i64 = open_db(data.path(), true)
        .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 1);

    let r = ComposedServer::open(data.path(), policy, "default").await;
    for revoked in [&s1, &s2, &s3, &s4, &s5] {
        r.bad_sess(revoked, &job2).await;
    }
    for revoked_key in [&k1, &k1_new, &k2] {
        r.bad_key(revoked_key, &job2, None).await;
    }
    let (st, me_after) = r.get("/auth/me", &s6).await;
    assert_eq!(st, 200);
    assert_eq!(me_after["user"]["email"], "revoke@example.test");
    r.shutdown().await;
}

#[tokio::test]
async fn ticket_t_17_sessions_desktop_bootstrap_and_logout_without_node_fallback() {
    let data = pp_testkit::private_temp_dir(None).unwrap();

    // 1. Desktop mode (`SignOut::EndsRuntime`) via `Gateway::start_rust_only` + `product_router`.
    let gw = GatewayHarness::start(data.path(), SignOut::EndsRuntime).await;
    let (_, runtime_info) = gw.get("/__runtime", &gw.desktop_cookie).await;
    assert_eq!(runtime_info["compat"]["state"], "not_used");
    assert_eq!(runtime_info["rust"]["state"], "ready");

    let (acct_cookie, _) = gw
        .register("desktop@example.test", Some(&gw.desktop_cookie))
        .await;
    let both = gw.cookies_with(&acct_cookie);
    let plan_id = gw
        .create_plan(&[("Cookie", &both)], "Desktop Session Plan")
        .await;
    let (_, api_key, _) = gw.create_key(&both).await;
    let job_id = enqueue_check_job(
        &gw.owner,
        desktop_policy(),
        session_token(&acct_cookie),
        "desktop-job",
    );

    // Trusted desktop bootstrap cookie + forged envelope headers never escalate missing or arbitrary sessions.
    let zero_sig = "0".repeat(64);
    let forged = gw.cookies_with("pp_session=arbitrary-forged-token");
    let dc = gw.desktop_cookie.as_str();
    let jpath = format!("/ws/jobs/{job_id}");
    for hdrs in [
        vec![("Cookie", dc)],
        vec![
            ("Cookie", dc),
            ("x-pp-principal", "deadbeef"),
            ("x-pp-signature", &zero_sig),
        ],
        vec![
            ("Cookie", &forged),
            ("x-pp-principal", "deadbeef"),
            ("x-pp-signature", &zero_sig),
        ],
    ] {
        for p in [
            "/auth/me",
            "/api/v2/plans",
            "/settings/api-keys",
            "/api/v1/jobs",
        ] {
            assert_eq!(gw.get_h(p, &hdrs).await.0, 401, "expected 401 on {p}");
        }
        assert_eq!(gw.ws_err(&jpath, &hdrs).await.0, 401);
    }

    let init = mcp_init_body("t17-desktop-mcp");
    let bearer_key = format!("Bearer {api_key}");
    let orig = gw.origin.as_str();
    for hdrs in [
        vec![("Origin", orig), ("Cookie", dc)],
        vec![
            ("Origin", orig),
            ("Cookie", &both),
            ("x-pp-principal", "deadbeef"),
        ],
        vec![
            ("Origin", orig),
            ("Cookie", &both),
            ("Authorization", &bearer_key),
        ],
    ] {
        assert_eq!(
            gw.mcp_post("/mcp", &hdrs, init.clone()).await.0,
            401,
            "MCP must refuse"
        );
    }

    let mcp_sid = gw.mcp_open_key(&api_key).await;
    let (st, mcp_plans) = gw.mcp_list_key(&api_key, &mcp_sid).await;
    assert_eq!(st, 200);
    assert_eq!(mcp_plans["plans"][0]["id"], plan_id);

    let mut ws_acct = gw.ws_ck(&job_id, &both).await;
    assert_eq!(ws_acct.next_text().await["job_id"], job_id);
    let shutdown_wait = gw.gateway.shutdown_requested();
    let (st, body, hdrs) = gw.post("/auth/logout", &both, json!({})).await;
    assert_eq!(st, 200);
    assert_eq!(body, json!({ "ok": true }));
    assert!(hdrs["set-cookie"].to_str().unwrap().contains("Max-Age=0"));
    ws_acct.expect_close(1008, "Session revoked").await;
    tokio::time::timeout(Duration::from_secs(2), shutdown_wait.wait())
        .await
        .expect("SignOut::EndsRuntime shutdown");
    assert_eq!(gw.get("/auth/me", &both).await.0, 401);
    gw.shutdown().await;

    // 2. Reopen under `SignOut::KeepsServing`: old session stays revoked even with fresh desktop bootstrap.
    let gw = GatewayHarness::start(data.path(), SignOut::KeepsServing).await;
    gw.bad_sess(&gw.cookies_with(&acct_cookie), &job_id).await;

    let acct_cookie_2 = gw
        .login("desktop@example.test", PASSWORD, Some(&gw.desktop_cookie))
        .await;
    let both_2 = gw.cookies_with(&acct_cookie_2);
    let mut ws_2 = gw.ws_ck(&job_id, &both_2).await;
    assert_eq!(ws_2.next_text().await["job_id"], job_id);

    let shutdown_wait = gw.gateway.shutdown_requested();
    assert_eq!(gw.post("/auth/logout", &both_2, json!({})).await.0, 200);
    ws_2.expect_close(1008, "Session revoked").await;
    assert!(
        tokio::time::timeout(Duration::from_millis(100), shutdown_wait.wait())
            .await
            .is_err()
    );

    let (st, health) = gw.get("/health", &gw.desktop_cookie).await;
    assert_eq!(st, 200);
    assert_eq!(health["authenticated"], false);
    let login_page = gw
        .send(
            Method::GET,
            "/login",
            &[("Accept", "text/html"), ("Cookie", &gw.desktop_cookie)],
            None,
        )
        .await;
    assert_eq!(login_page.status(), 200);
    gw.bad_sess(&both_2, &job_id).await;

    let acct_cookie_3 = gw
        .login("desktop@example.test", PASSWORD, Some(&gw.desktop_cookie))
        .await;
    assert_eq!(
        gw.get("/api/v2/plans", &gw.cookies_with(&acct_cookie_3))
            .await
            .0,
        200
    );
    gw.shutdown().await;
}
