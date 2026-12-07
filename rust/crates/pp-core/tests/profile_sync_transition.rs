#![cfg(feature = "desktop_rebuild")]
//! GRE-437: Rust-only profile sync. `/profile-library`, the tenant-scoped
//! `/ws/profile-sync` stream, slicer-instance reconfiguration, and synced and
//! starter profiles across a restart.

#[path = "support/desktop_http.rs"]
mod desktop_http;
#[path = "support/release.rs"]
mod release;

use pp_core::CoreRuntime;
use reqwest::{Client, StatusCode, header};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

const PROFILE: &str = "GRE-437 synthetic Orca process";
const STREAM: &str = "/ws/profile-sync";
const LIBRARY: &str = "/profile-library";
const WAIT: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(5);
const PROC: &str = ".config/OrcaSlicer/user/default/process";
const FIL: &str = ".config/OrcaSlicer/user/default/filament";

#[tokio::test]
async fn profile_sync_transition_serves_rust_profile_sync() {
    let root = pp_testkit::private_temp_dir(None).unwrap();
    let sandbox = root.path().join("rust");
    pp_testkit::create_private_dir(&sandbox).unwrap();
    let child = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "profile_sync_transition_in_child"])
        .env("PP_PROFILE_SYNC_PROOF", &sandbox)
        .env("PP_DESKTOP_REBUILD", "1")
        .kill_on_drop(true)
        .output();
    let output = timeout(Duration::from_secs(180), child)
        .await
        .unwrap()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
#[ignore = "run by profile_sync_transition_serves_rust_profile_sync in Rust-only mode"]
async fn profile_sync_transition_in_child() {
    assert_eq!(std::env::var("PP_DESKTOP_REBUILD").as_deref(), Ok("1"));
    let root = PathBuf::from(std::env::var_os("PP_PROFILE_SYNC_PROOF").unwrap());
    let data = pp_storage::lease::prepare_directory(&root.join("data")).unwrap();
    let (orca, instance) = (root.join("orca"), root.join("instance"));
    let settings = json!({"version": 1, "settings": {"slicer_orca_dir": orca}});
    fs::write(data.join("desktop-settings.json"), settings.to_string()).unwrap();
    save(&orca, PROC, PROFILE, "2.3.2.60");

    // First run: refusals, library shape, live events and reconnect.
    let (runtime, mut api) = start(&data).await;
    assert_eq!(api.get(LIBRARY).await.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        api.upgrade(&api.origin.clone()).await.0,
        StatusCode::UNAUTHORIZED
    );
    api.sign_in("/auth/register").await;
    assert_eq!(
        api.upgrade("http://evil.example").await.0,
        StatusCode::FORBIDDEN
    );
    let synced = api.entry(PROFILE).await;
    let mut keys: Vec<_> = synced.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    let shape =
        "id importedAt kind lastSyncedAt materialType name slicerFormat syncedFromSlicerVersion";
    assert_eq!(keys.join(" "), shape);
    assert_eq!(synced["kind"], "process");
    assert_eq!(synced["slicerFormat"], "orca");
    assert_eq!(synced["materialType"], Value::Null);
    assert_eq!(synced["syncedFromSlicerVersion"], "2.3.2.60");
    assert!(synced["lastSyncedAt"].as_str().unwrap().ends_with('Z'));

    let (status, mut socket) = api.upgrade(&api.origin.clone()).await;
    assert_eq!(status, StatusCode::SWITCHING_PROTOCOLS);
    save(&orca, PROC, PROFILE, "2.4.0.1");
    let event = next_text(&mut socket).await;
    assert_eq!(
        event,
        json!({"kind": "process", "slicer": "orca", "name": PROFILE, "version": "2.4.0.1"})
    );
    drop(socket);
    let (_, mut socket) = api.upgrade(&api.origin.clone()).await;
    save(&orca, PROC, PROFILE, "2.4.0.2");
    assert_eq!(next_text(&mut socket).await["version"], "2.4.0.2");

    // A slicer instance replaces the fallback root within the settle budget.
    save(&instance, PROC, "Instance process", "1.0");
    let started = Instant::now();
    write_db(
        &data,
        "INSERT INTO slicer_instances (id, name, kind, dialect, watch_path, created_at, updated_at) VALUES ('i1', 'Orca', 'orca', 'orca_json', ?1, 'now', 'now')",
        &instance,
    );
    assert_eq!(next_text(&mut socket).await["name"], "Instance process");
    assert!(started.elapsed() <= SETTLE, "{:?}", started.elapsed());
    api.entry("Instance process").await;
    let synced_id = api.entry(PROFILE).await["id"].clone();
    stop(runtime).await;

    // Second run: a starter keeps its row; synced rows keep their ids.
    write_db(
        &data,
        "INSERT INTO filament_profiles (name, material_type, nozzle_temp_c, imported_at) VALUES ('Starter PLA', 'PLA', 205, ?1)",
        Path::new("2026-01-01T00:00:00.000Z"),
    );
    let clash = save(&instance, FIL, "Starter PLA", "9.9");
    let clash_bytes = fs::read(&clash).unwrap();
    save(&instance, FIL, "Fresh PLA", "9.9");
    let (runtime, mut api) = start(&data).await;
    api.sign_in("/auth/login").await;
    api.entry("Fresh PLA").await;
    let starter = api.entry("Starter PLA").await;
    assert_eq!(starter["lastSyncedAt"], Value::Null);
    assert_eq!(starter["importedAt"], "2026-01-01T00:00:00.000Z");
    assert_eq!(api.entry(PROFILE).await["id"], synced_id);
    stop(runtime).await;
    assert_eq!(
        fs::read(&clash).unwrap(),
        clash_bytes,
        "sync never writes slicer files"
    );
}

fn save(base: &Path, kind: &str, name: &str, version: &str) -> PathBuf {
    let path = base.join(kind).join(format!("{name}.json"));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let body = json!({"from": "User", "name": name, "version": version, "layer_height": "0.2"});
    fs::write(&path, body.to_string()).unwrap();
    path
}

fn write_db(data: &Path, sql: &str, value: &Path) {
    let db = rusqlite::Connection::open(data.join("print-partner.db")).unwrap();
    db.busy_timeout(WAIT).unwrap();
    db.execute(sql, [value.to_string_lossy()]).unwrap();
}

/// The next text frame's JSON, skipping pings; panics after [`SETTLE`].
async fn next_text(socket: &mut TcpStream) -> Value {
    timeout(SETTLE, async {
        loop {
            let head = [
                socket.read_u8().await.unwrap(),
                socket.read_u8().await.unwrap(),
            ];
            let len = match head[1] & 0x7f {
                126 => usize::from(socket.read_u16().await.unwrap()),
                127 => usize::try_from(socket.read_u64().await.unwrap()).unwrap(),
                n => usize::from(n),
            };
            let mut payload = vec![0; len];
            socket.read_exact(&mut payload).await.unwrap();
            match head[0] & 0x0f {
                1 => return serde_json::from_slice(&payload).unwrap(),
                8 => panic!("socket closed: {payload:?}"),
                _ => {}
            }
        }
    })
    .await
    .expect("no profile-sync frame within the settle budget")
}

async fn start(data: &Path) -> (CoreRuntime, Api) {
    let mut input = release::launch(data.to_owned());
    input.bundle.node = data.join("not-a-node-executable");
    let mut runtime = CoreRuntime::start_for_launcher(input).await.unwrap();
    assert!(runtime.rust_only());
    let (client, cookie) = desktop_http::connect(&mut runtime, WAIT).await;
    let origin = runtime.origin().to_owned();
    let api = Api {
        client,
        origin,
        cookie,
    };
    (runtime, api)
}

async fn stop(runtime: CoreRuntime) {
    let result = timeout(WAIT, runtime.shutdown()).await.unwrap();
    assert!(result.complete(), "{result:?}");
}

struct Api {
    client: Client,
    origin: String,
    cookie: String,
}

impl Api {
    async fn sign_in(&mut self, path: &str) {
        let response = self.client.post(format!("{}{path}", self.origin))
            .header(header::ORIGIN, &self.origin)
            .header(header::COOKIE, &self.cookie)
            .json(&json!({"email": "profile-proof@example.test", "password": "profile-proof-password"}))
            .send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let account =
            pp_testkit::session_cookie(response.headers()[header::SET_COOKIE].to_str().unwrap());
        self.cookie.push_str("; ");
        self.cookie.push_str(&account);
    }

    async fn get(&self, path: &str) -> reqwest::Response {
        self.client
            .get(format!("{}{path}", self.origin))
            .header(header::ORIGIN, &self.origin)
            .header(header::COOKIE, &self.cookie)
            .send()
            .await
            .unwrap()
    }

    /// The library entry named `name`, waiting up to [`SETTLE`] for it.
    async fn entry(&self, name: &str) -> Value {
        let start = Instant::now();
        loop {
            let response = self.get(LIBRARY).await;
            assert_eq!(response.status(), StatusCode::OK);
            let body: Value = response.json().await.unwrap();
            let found = body["profiles"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["name"] == name);
            if let Some(found) = found {
                return found.clone();
            }
            assert!(start.elapsed() < SETTLE, "{name} missing: {body}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn upgrade(&self, origin: &str) -> (StatusCode, TcpStream) {
        let host = self.origin.strip_prefix("http://").unwrap();
        timeout(WAIT, async {
            let mut socket = TcpStream::connect(host).await.unwrap();
            let request = format!(
                "GET {STREAM} HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\nCookie: {}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n",
                self.cookie
            );
            socket.write_all(request.as_bytes()).await.unwrap();
            let mut headers = Vec::new();
            while !headers.ends_with(b"\r\n\r\n") {
                assert!(headers.len() < 8192);
                headers.push(socket.read_u8().await.unwrap());
            }
            let headers = std::str::from_utf8(&headers).unwrap();
            let code = headers.split_ascii_whitespace().nth(1).unwrap();
            (StatusCode::from_bytes(code.as_bytes()).unwrap(), socket)
        }).await.expect("profile-sync upgrade timed out")
    }
}
