#![cfg(feature = "desktop_rebuild")]
//! GRE-456 runtime ownership and restart survival for native slicer discovery
//! (`GET /api/v2/slicer-instances/discovery`), wired through
//! `LocalInbox::with_macos_fixture_roots` and `exports_router_with_slicer`
//! on disposable Rust-owned SQLite with zero Node process execution.

use axum::{Extension, Router};
use pp_api::{
    NetworkAdmission, accepted::AcceptedHttpConfig, auth::auth_router,
    exports::exports_router_with_slicer, serving::Serving,
};
use pp_core::{
    DesktopRebuild,
    rebuild_api::{
        AuthHttpConfig, CookieTransport, LocalInbox, ProviderClient, ResetMailer, desktop_policy,
        product_router,
    },
};
use pp_services::native_slicers::{Handoff, NativeRoots};
use pp_storage::{Limits, WriterOwner, auth::rebuild::AuthLifetimes, ownership_marker::WriterGate};
use pp_testkit::{Fixture, Installation, MARKER_FILE, Marker, session_cookie};
use reqwest::{Client, Method, StatusCode, header};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio::net::TcpListener;

const DISCOVERY: &str = "/api/v2/slicer-instances/discovery";
const PICKER: &str = "/api/v2/slicer-instances";
const TENANT: &str = "default";

struct RuntimeServer {
    origin: String,
    client: Client,
    cookie: String,
    serving: Option<Serving>,
    owner: Arc<Mutex<WriterOwner>>,
    data: PathBuf,
}

impl RuntimeServer {
    async fn start(data: PathBuf, slicer: Option<Arc<dyn Handoff>>, cookie: String) -> Self {
        let (owner, _) =
            WriterOwner::open_with_gate(&data, Limits::default(), WriterGate::SwitchOn).unwrap();
        let marker_bytes = fs::read(data.join(MARKER_FILE)).unwrap();
        assert_eq!(Marker::parse(&marker_bytes).unwrap().owner, "rust");

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let policy = desktop_policy();
        let auth = auth_router(
            AuthHttpConfig::new(&origin, CookieTransport::LoopbackHttp, false, None, false)
                .unwrap(),
            owner
                .rebuild_auth_with_policy(policy, AuthLifetimes::default())
                .unwrap(),
            ProviderClient::new(None, None).unwrap(),
            ResetMailer::disabled(),
        );
        let exports = exports_router_with_slicer(
            AcceptedHttpConfig::from_startup(&origin, TENANT, Some("1")).unwrap(),
            owner.accepted_reads_with_policy(policy).unwrap(),
            slicer,
        );
        let router = auth.merge(exports);
        Self {
            origin,
            client: Client::builder().no_proxy().build().unwrap(),
            cookie,
            serving: Some(Serving::start(listener, router)),
            owner: Arc::new(Mutex::new(owner)),
            data,
        }
    }

    async fn register(&mut self) {
        let response = self
            .client
            .post(format!("{}/auth/register", self.origin))
            .header(header::ORIGIN, &self.origin)
            .json(&json!({"email": "owner@example.test", "password": "password-1234"}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let set_cookie = response.headers()[header::SET_COOKIE].to_str().unwrap();
        self.cookie = session_cookie(set_cookie);
    }

    fn request(&self, method: Method, path: &str, authenticated: bool) -> reqwest::RequestBuilder {
        let builder = self
            .client
            .request(method, format!("{}{path}", self.origin))
            .header(header::ORIGIN, &self.origin);
        if authenticated {
            builder.header(header::COOKIE, &self.cookie)
        } else {
            builder
        }
    }

    async fn shutdown(mut self) -> (PathBuf, String) {
        if let Some(mut serving) = self.serving.take() {
            serving.stop().await.unwrap();
        }
        let owner = Arc::into_inner(self.owner).expect("all routers dropped before owner shutdown");
        owner.into_inner().unwrap().shutdown().unwrap();
        (self.data, self.cookie)
    }
}

fn write_bundle(root: &Path, name: &str, executable: &str, version: &str) {
    let contents = root.join(name).join("Contents");
    fs::create_dir_all(contents.join("MacOS")).unwrap();
    let binary = contents.join("MacOS").join(executable);
    fs::write(&binary, b"fixture, never executed").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
    }
    fs::write(
        contents.join("Info.plist"),
        format!(
            "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>CFBundleExecutable</key><string>{executable}</string><key>CFBundleShortVersionString</key><string>{version}</string></dict></plist>"
        ),
    )
    .unwrap();
}

fn sqlite_read_only_stats(data: &Path) -> (i64, i64) {
    let sql = rusqlite::Connection::open_with_flags(
        data.join("print-partner.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let jobs: i64 = sql
        .query_row("SELECT COUNT(*) FROM durable_jobs", [], |row| row.get(0))
        .unwrap();
    let data_version: i64 = sql
        .query_row("PRAGMA data_version", [], |row| row.get(0))
        .unwrap();
    (jobs, data_version)
}

async fn fetch_discovery_no_store(server: &RuntimeServer) -> Value {
    let response = server
        .request(Method::GET, DISCOVERY, true)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    response.json().await.unwrap()
}

#[tokio::test]
async fn ticket_t_44_discovery_runtime_wires_fixture_roots_and_survives_restart() {
    let installation = Installation::create(Fixture::Empty).unwrap();
    let data = installation.path().canonicalize().unwrap();
    let fixtures = tempfile::tempdir().unwrap();
    let home = fixtures.path().join("home");
    let apps = fixtures.path().join("Applications");
    let roots = NativeRoots {
        home_dir: home.clone(),
        system_applications: apps.clone(),
    };
    write_bundle(&apps, "OrcaSlicer.app", "OrcaSlicer", "2.3.1");
    let orca_config = home.join("Library/Application Support/OrcaSlicer");
    fs::create_dir_all(&orca_config).unwrap();
    write_bundle(&apps, "BambuStudio.app", "wrong-executable", "2.2.0");

    let expected = json!({
        "slicers": [
            {
                "kind": "orca",
                "state": "installed",
                "version": "2.3.1",
                "config_dir": orca_config.display().to_string(),
            },
            {
                "kind": "bambu",
                "state": "invalid_bundle",
                "problem": "executable",
            }
        ]
    });

    let adapter: Arc<dyn Handoff> = Arc::new(LocalInbox::with_macos_fixture_roots(
        data.clone(),
        roots.clone(),
    ));
    let mut server = RuntimeServer::start(data.clone(), Some(adapter), String::new()).await;
    server.register().await;

    let before = sqlite_read_only_stats(&data);
    assert_eq!(before.0, 0);
    assert_eq!(
        server
            .request(Method::GET, DISCOVERY, false)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        server
            .request(Method::GET, DISCOVERY, false)
            .header(header::AUTHORIZATION, "Bearer key-not-desktop")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(fetch_discovery_no_store(&server).await, expected);

    let picker = server
        .request(Method::GET, PICKER, true)
        .send()
        .await
        .unwrap();
    assert_eq!(picker.status(), StatusCode::OK);
    assert_eq!(
        picker.json::<Value>().await.unwrap(),
        json!({"instances": [], "default_instance_id": null})
    );

    let after = sqlite_read_only_stats(&data);
    assert_eq!(after, before);
    assert!(!data.join("slicer-handoff").exists());

    let old_origin = server.origin.clone();
    let (data, cookie) = server.shutdown().await;
    assert!(
        Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(format!("{old_origin}{DISCOVERY}"))
            .send()
            .await
            .is_err()
    );

    let restarted_adapter: Arc<dyn Handoff> =
        Arc::new(LocalInbox::with_macos_fixture_roots(data.clone(), roots));
    let restarted = RuntimeServer::start(data.clone(), Some(restarted_adapter), cookie).await;
    assert_eq!(fetch_discovery_no_store(&restarted).await, expected);
    assert_eq!(sqlite_read_only_stats(&data).0, 0);
    assert!(!data.join("slicer-handoff").exists());
    restarted.shutdown().await;
}

#[tokio::test]
async fn ticket_t_44_discovery_runtime_refuses_headless_and_network_admission() {
    let installation = Installation::create(Fixture::Empty).unwrap();
    let data = installation.path().canonicalize().unwrap();
    let mut headless = RuntimeServer::start(data.clone(), None, String::new()).await;
    headless.register().await;
    let response = headless
        .request(Method::GET, DISCOVERY, true)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let (data, cookie) = headless.shutdown().await;

    // `product_router` with detached (non-local-desktop) inputs also omits local slicer routes.
    let (owner, _) =
        WriterOwner::open_with_gate(&data, Limits::default(), WriterGate::SwitchOn).unwrap();
    let owner = Arc::new(Mutex::new(owner));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let detached_router = product_router(
        DesktopRebuild::from_value(Some("1")),
        Arc::clone(&owner),
        &origin,
        None,
    )
    .unwrap()
    .unwrap();
    let mut detached_serving = Serving::start(listener, detached_router);
    let client = Client::builder().no_proxy().build().unwrap();
    let detached_reply = client
        .get(format!("{origin}{DISCOVERY}"))
        .header(header::ORIGIN, &origin)
        .header(header::COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(detached_reply.status(), StatusCode::NOT_FOUND);
    detached_serving.stop().await.unwrap();

    // `NetworkAdmission` (LAN/shared listener) refuses even a valid session on the mounted router.
    let fixture_dir = tempfile::tempdir().unwrap();
    let roots = NativeRoots {
        home_dir: fixture_dir.path().join("home"),
        system_applications: fixture_dir.path().join("Applications"),
    };
    let adapter: Arc<dyn Handoff> = Arc::new(LocalInbox::with_macos_fixture_roots(data, roots));
    let network_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let network_origin = format!("http://{}", network_listener.local_addr().unwrap());
    let reads = owner
        .lock()
        .unwrap()
        .accepted_reads_with_policy(desktop_policy())
        .unwrap();
    let network_router: Router = exports_router_with_slicer(
        AcceptedHttpConfig::from_startup(&network_origin, TENANT, Some("1")).unwrap(),
        reads,
        Some(adapter),
    )
    .layer(Extension(NetworkAdmission {
        origin: network_origin.clone(),
        host: network_origin.strip_prefix("http://").unwrap().to_owned(),
    }));
    let mut network_serving = Serving::start(network_listener, network_router);
    let lan_reply = client
        .get(format!("{network_origin}{DISCOVERY}"))
        .header(header::ORIGIN, &network_origin)
        .header(header::COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(lan_reply.status(), StatusCode::FORBIDDEN);
    network_serving.stop().await.unwrap();

    let owner = Arc::into_inner(owner).expect("routers dropped");
    owner.into_inner().unwrap().shutdown().unwrap();
}
