#![cfg(feature = "desktop_rebuild")]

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
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

const PROFILE: &str = "GRE-2037 synthetic Orca process";
const STREAM: &str = "/ws/profile-sync";
const LIBRARY: &str = "/profile-library";
const WAIT: Duration = Duration::from_secs(20);

#[tokio::test]
async fn rust_only_launcher_refuses_legacy_profile_sync_stream() {
    let root = tempfile::tempdir().unwrap();
    let sandbox = root.path().join("rust");
    fs::create_dir(&sandbox).unwrap();
    let child = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "profile_sync_in_child"])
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
#[ignore = "run by the launcher profile-sync proof in Rust-only mode"]
async fn profile_sync_in_child() {
    assert_eq!(
        std::env::var("PP_DESKTOP_REBUILD").as_deref(),
        Ok("1"),
        "expected rebuild gate enabled"
    );
    let fixture = Fixture::create(PathBuf::from(
        std::env::var_os("PP_PROFILE_SYNC_PROOF").unwrap(),
    ));
    rust_refuses_legacy_stream(&fixture).await;
}

async fn rust_refuses_legacy_stream(fixture: &Fixture) {
    let input = image("2.3.2.60", "0.24");
    fixture.save(&input);
    for auth in ["/auth/register", "/auth/login"] {
        let (runtime, mut api) = start(&fixture.data).await;
        api.sign_in(auth).await;
        let (status, _) = api.upgrade().await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(api.get(LIBRARY).await.status(), StatusCode::NOT_FOUND);
        stop(runtime).await;
        fixture.assert_no_profile();
        fixture.assert_source_and_ownership(&input);
    }
}

struct Fixture {
    data: PathBuf,
    profile: PathBuf,
}

impl Fixture {
    fn create(root: PathBuf) -> Self {
        let data = pp_storage::lease::prepare_directory(&root.join("data")).unwrap();
        let orca = root.join("synthetic-orca");
        let config = orca.join(".config/OrcaSlicer/user/default");
        for kind in ["machine", "process", "filament"] {
            fs::create_dir_all(config.join(kind)).unwrap();
        }
        let settings = json!({
            "version": 1,
            "settings": {
                "slicer_orca_dir": orca,
                "slicer_prusa_dir": root.join("no-prusa"),
                "slicer_bambu_dir": root.join("no-bambu"),
            },
        });
        fs::write(data.join("desktop-settings.json"), settings.to_string()).unwrap();
        Self {
            data,
            profile: config.join("process/synthetic.json"),
        }
    }

    fn save(&self, input: &Value) {
        fs::write(&self.profile, input.to_string()).unwrap();
    }

    fn assert_source_and_ownership(&self, expected: &Value) {
        let actual: Value = serde_json::from_slice(&fs::read(&self.profile).unwrap()).unwrap();
        assert_eq!(actual, *expected);
    }

    fn database(&self) -> rusqlite::Connection {
        rusqlite::Connection::open_with_flags(
            self.data.join("print-partner.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }

    fn assert_no_profile(&self) {
        let count: i64 = self
            .database()
            .query_row(
                "SELECT count(*) FROM process_profiles WHERE name = ?1",
                [PROFILE],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 0);
    }
}

fn image(version: &str, layer_height: &str) -> Value {
    json!({
        "from": "User",
        "name": PROFILE,
        "print_settings_id": PROFILE,
        "version": version,
        "layer_height": layer_height,
    })
}

async fn start(data: &Path) -> (CoreRuntime, Api) {
    let mut input = release::launch(data.to_owned());
    input.bundle.node = data.join("not-a-node-executable");
    let mut runtime = CoreRuntime::start_for_launcher(input).await.unwrap();
    assert!(runtime.rust_only());
    assert!(runtime.handle().compat_status().is_none());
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

    async fn upgrade(&self) -> (StatusCode, TcpStream) {
        let host = self.origin.strip_prefix("http://").unwrap();
        timeout(WAIT, async {
            let mut socket = TcpStream::connect(host).await.unwrap();
            let request = format!(
                "GET {STREAM} HTTP/1.1\r\nHost: {host}\r\nOrigin: {}\r\nCookie: {}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n",
                self.origin, self.cookie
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
