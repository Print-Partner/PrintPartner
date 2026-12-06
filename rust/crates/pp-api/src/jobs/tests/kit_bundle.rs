use super::*;
use crate::auth::{AuthHttpConfig, CookieTransport, ProviderClient, ResetMailer, auth_router};
use pp_storage::{
    Limits, WriterOwner,
    auth::{AuthPolicy, FirstUserTenant, RegistrationPolicy, SessionTenantPolicy},
    jobs::{JobKind, WorkerAdmission, kit_bundle::KitJobStore},
};
use reqwest::Client;
use serde_json::Value;
use std::{
    sync::{Arc, Mutex, atomic::AtomicBool},
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn policy() -> AuthPolicy {
    AuthPolicy {
        registration: RegistrationPolicy::Open,
        first_user: FirstUserTenant::NewUser,
        session_tenant: SessionTenantPolicy::AccountTenant,
    }
}

async fn bind() -> tokio::net::TcpListener {
    tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap()
}

struct Fixture {
    _dir: tempfile::TempDir,
    owner: Arc<Mutex<WriterOwner>>,
    server: crate::serving::Serving,
    origin: String,
    client: Client,
    cookie_a: String,
    cookie_b: String,
    api_key_a: String,
    wake: Option<Arc<tokio::sync::Notify>>,
}

impl Fixture {
    async fn open(with_wake: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let owner = Arc::new(Mutex::new(
            WriterOwner::open(dir.path(), Limits::default()).unwrap().0,
        ));
        let chosen = policy();
        let client = Client::builder().no_proxy().build().unwrap();

        let bound = bind().await;
        let boot_origin = format!("http://{}", bound.local_addr().unwrap());
        let auth = owner.lock().unwrap().auth_with_policy(chosen).unwrap();
        let mut bootstrap = crate::serving::Serving::start(
            bound,
            auth_router(
                AuthHttpConfig::new(
                    &boot_origin,
                    CookieTransport::LoopbackHttp,
                    false,
                    None,
                    false,
                )
                .unwrap(),
                auth,
                ProviderClient::new(None, None).unwrap(),
                ResetMailer::disabled(),
            ),
        );
        let (cookie_a, tenant_a) = register(&client, &boot_origin, "kit-a@example.test").await;
        let api_key_a = create_api_key(&client, &boot_origin, &cookie_a).await;
        let (cookie_b, _) = register(&client, &boot_origin, "kit-b@example.test").await;
        bootstrap.stop().await.unwrap();

        let db = rusqlite::Connection::open(dir.path().join("print-partner.db")).unwrap();
        db.execute(
            "INSERT INTO build_profiles (id, tenant_id, name) VALUES (1, ?1, 'Kit Profile')",
            [&tenant_a],
        )
        .unwrap();
        drop(db);

        let bound = bind().await;
        let origin = format!("http://{}", bound.local_addr().unwrap());
        let jobs = owner.lock().unwrap().jobs(chosen).unwrap();
        let config = JobsHttpConfig::from_startup(&origin, &tenant_a, Some("1")).unwrap();
        let wake = with_wake.then(|| Arc::new(tokio::sync::Notify::new()));
        let server = crate::serving::Serving::start(
            bound,
            jobs_router_with_kit_wake(config, jobs, wake.clone()),
        );
        Self {
            _dir: dir,
            owner,
            server,
            origin,
            client,
            cookie_a,
            cookie_b,
            api_key_a,
            wake,
        }
    }

    async fn post(&self, path: &str, headers: &[(&str, &str)], body: Value) -> reqwest::Response {
        let mut req = self
            .client
            .post(format!("{}{path}", self.origin))
            .header("Origin", &self.origin)
            .json(&body);
        for (name, value) in headers {
            req = req.header(*name, *value);
        }
        req.send().await.unwrap()
    }

    async fn get(&self, path: &str, auth: (&str, &str)) -> reqwest::Response {
        self.client
            .get(format!("{}{path}", self.origin))
            .header(auth.0, auth.1)
            .send()
            .await
            .unwrap()
    }

    fn store(&self) -> KitJobStore {
        KitJobStore::new(
            &self.owner.lock().unwrap(),
            policy(),
            WorkerAdmission {
                kinds: vec![(JobKind::ExportKitBundle, 1)],
                total: 1,
                per_resource: 1,
                lease_seconds: 60,
            },
        )
        .unwrap()
    }

    async fn stop(mut self) {
        self.server.stop().await.unwrap();
        let owner =
            Arc::try_unwrap(self.owner).unwrap_or_else(|_| panic!("router still holds storage"));
        owner.into_inner().unwrap().shutdown().unwrap();
    }
}

async fn register(client: &Client, origin: &str, email: &str) -> (String, String) {
    let res = client
        .post(format!("{origin}/auth/register"))
        .header("Origin", origin)
        .json(&json!({"email": email, "password": "password-1234"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{email}");
    let cookie = res.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let user: Value = crate::problem::without_envelope(res.json().await.unwrap());
    (cookie, user["user"]["user_id"].as_str().unwrap().to_owned())
}

async fn create_api_key(client: &Client, origin: &str, cookie: &str) -> String {
    let res = client
        .post(format!("{origin}/settings/api-keys"))
        .header("Origin", origin)
        .header("Cookie", cookie)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 201);
    crate::problem::without_envelope(res.json().await.unwrap())["key"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn read_ws_frame(stream: &mut tokio::net::TcpStream) -> (u8, Vec<u8>) {
    let mut head = [0u8; 2];
    stream.read_exact(&mut head).await.unwrap();
    let len = match head[1] & 0x7f {
        126 => {
            let mut ext = [0u8; 2];
            stream.read_exact(&mut ext).await.unwrap();
            u16::from_be_bytes(ext) as usize
        }
        len => len as usize,
    };
    let mut payload = vec![0u8; len];
    if len > 0 {
        stream.read_exact(&mut payload).await.unwrap();
    }
    (head[0] & 0x0f, payload)
}

#[tokio::test]
async fn kit_bundle_http_aliases_and_api_key_respect_validation_and_tenant_isolation() {
    let fx = Fixture::open(true).await;
    assert_eq!(
        fx.post("/jobs/export-kit-bundle", &[], json!({"profile_id": 1}))
            .await
            .status(),
        401
    );
    for bad in [
        json!([]),
        json!({}),
        json!({"profile_id": 0}),
        json!({"profile_id": "1"}),
        json!({"profile_id": 1.5}),
        json!({"profile_id": 1, "include_print_progress": null}),
        json!({"profile_id": 1, "include_print_progress": "true"}),
    ] {
        assert_eq!(
            fx.post("/jobs/export-kit-bundle", &[("Cookie", &fx.cookie_a)], bad)
                .await
                .status(),
            400
        );
    }

    let missing = fx
        .post(
            "/jobs/export-kit-bundle",
            &[("Cookie", &fx.cookie_a)],
            json!({"profile_id": 999}),
        )
        .await;
    assert_eq!(missing.status(), 404);
    assert_eq!(
        missing.json::<Value>().await.unwrap()["code"],
        "build_not_found"
    );
    assert_eq!(
        fx.post(
            "/jobs/export-kit-bundle",
            &[("Cookie", &fx.cookie_b)],
            json!({"profile_id": 1})
        )
        .await
        .status(),
        404
    );

    let wake = fx.wake.clone().unwrap();
    let notified = wake.notified();
    let res_a = fx
        .post(
            "/jobs/export-kit-bundle",
            &[("Cookie", &fx.cookie_a)],
            json!({"profile_id": 1}),
        )
        .await;
    assert_eq!(res_a.status(), 200);
    let id_a = res_a.json::<Value>().await.unwrap()["job_id"]
        .as_str()
        .unwrap()
        .to_owned();
    tokio::time::timeout(Duration::from_secs(1), notified)
        .await
        .expect("enqueue_kit_bundle notifies kit_wake");

    let bearer = format!("Bearer {}", fx.api_key_a);
    let res_key = fx
        .client
        .post(format!("{}/api/v1/jobs/export-kit-bundle", fx.origin))
        .header("Authorization", &bearer)
        .json(&json!({"profile_id": 1, "include_print_progress": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(res_key.status(), 200);
    let id_key = res_key.json::<Value>().await.unwrap()["job_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(id_a, id_key);

    assert_eq!(
        fx.get(
            &format!("/exports/kit-bundles/{id_a}.print-partner-kit.zip"),
            ("Cookie", &fx.cookie_a)
        )
        .await
        .status(),
        404
    );

    let store = fx.store();
    let (cancel, wait) = (AtomicBool::new(false), Duration::from_secs(5));
    let (payload_a, payload_key) = (b"PK-editable-kit".to_vec(), b"PK-accepted-kit".to_vec());
    for _ in 0..2 {
        let attempt = store.claim(&cancel, wait).unwrap().unwrap();
        let _ = store.capture(&attempt.lease, &cancel, wait).unwrap();
        let bytes = if attempt.job.job_id == id_a {
            payload_a.clone()
        } else {
            assert_eq!(attempt.job.job_id, id_key);
            payload_key.clone()
        };
        store
            .publish(&attempt.lease, None, bytes, &cancel, wait)
            .unwrap();
    }

    for (id, expected) in [(&id_a, &payload_a), (&id_key, &payload_key)] {
        let path = format!("/exports/kit-bundles/{id}.print-partner-kit.zip");
        for alias in [path.as_str(), &format!("/api/v1{path}")] {
            for auth in [
                ("Cookie", fx.cookie_a.as_str()),
                ("Authorization", bearer.as_str()),
                ("X-Print-Partner-Api-Key", fx.api_key_a.as_str()),
            ] {
                let res = fx.get(alias, auth).await;
                assert_eq!(res.status(), 200, "{alias}");
                assert_eq!(res.headers()["content-type"], "application/zip");
                assert_eq!(res.headers()["x-content-type-options"], "nosniff");
                assert_eq!(res.headers()["cache-control"], "no-store");
                assert_eq!(res.bytes().await.unwrap().as_ref(), expected.as_slice());
            }
        }
        let head = fx
            .client
            .head(format!("{}{path}", fx.origin))
            .header("Cookie", &fx.cookie_a)
            .send()
            .await
            .unwrap();
        assert_eq!(head.status(), 200);
        assert_eq!(
            head.headers()["content-length"],
            expected.len().to_string().as_str()
        );
        assert!(head.bytes().await.unwrap().is_empty());
        assert_eq!(fx.get(&path, ("Cookie", &fx.cookie_b)).await.status(), 404);
    }

    for bad in [
        "/exports/kit-bundles/not-hex.print-partner-kit.zip",
        "/exports/kit-bundles/..%2Fkit.zip",
    ] {
        assert_eq!(fx.get(bad, ("Cookie", &fx.cookie_a)).await.status(), 404);
    }
    fx.stop().await;
}

#[tokio::test]
async fn kit_bundle_ws_receives_done_snapshot_with_download_url() {
    let fx = Fixture::open(false).await;
    let res = fx
        .post(
            "/jobs/export-kit-bundle",
            &[("Cookie", &fx.cookie_a)],
            json!({"profile_id": 1}),
        )
        .await;
    assert_eq!(res.status(), 200);
    let job_id = res.json::<Value>().await.unwrap()["job_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let host = fx.origin.trim_start_matches("http://");
    let mut socket = tokio::net::TcpStream::connect(host).await.unwrap();
    let req = format!(
        "GET /ws/jobs/{job_id} HTTP/1.1\r\nHost: {host}\r\nOrigin: {}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\nCookie: {}\r\n\r\n",
        fx.origin, fx.cookie_a,
    );
    socket.write_all(req.as_bytes()).await.unwrap();
    let mut header = Vec::new();
    while !header.ends_with(b"\r\n\r\n") {
        let mut b = [0u8; 1];
        socket.read_exact(&mut b).await.unwrap();
        header.push(b[0]);
    }
    assert!(
        String::from_utf8(header)
            .unwrap()
            .starts_with("HTTP/1.1 101")
    );

    let (opcode, payload) = read_ws_frame(&mut socket).await;
    assert_eq!(opcode, 1);
    assert_eq!(
        serde_json::from_slice::<Value>(&payload).unwrap()["status"],
        "pending"
    );

    let store = fx.store();
    let (cancel, wait) = (AtomicBool::new(false), Duration::from_secs(5));
    let attempt = store.claim(&cancel, wait).unwrap().unwrap();
    store
        .publish(&attempt.lease, None, b"PK-ws".to_vec(), &cancel, wait)
        .unwrap();

    let mut frames = Vec::new();
    let close = loop {
        let (op, bytes) = tokio::time::timeout(Duration::from_secs(30), read_ws_frame(&mut socket))
            .await
            .unwrap();
        match op {
            1 => frames.push(serde_json::from_slice::<Value>(&bytes).unwrap()),
            8 => {
                break (
                    u16::from_be_bytes([bytes[0], bytes[1]]),
                    String::from_utf8(bytes[2..].to_vec()).unwrap(),
                );
            }
            other => panic!("unexpected opcode {other}"),
        }
    };
    let done = frames.last().expect("terminal frame");
    assert_eq!(done["status"], "done");
    assert_eq!(
        done["result"]["download_url"],
        format!("/exports/kit-bundles/{job_id}.print-partner-kit.zip")
    );
    assert_eq!(close, (1000, String::new()));
    drop(socket);
    fx.stop().await;
}
