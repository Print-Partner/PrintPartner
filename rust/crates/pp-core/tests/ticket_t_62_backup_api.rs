//! GRE-439 (`T-62-backup-api`): HTTP-boundary backup/restore lifecycle,
//! mutual exclusion, streaming/request limits, security boundaries, consumer
//! refresh, coherent rollback, restart persistence, and legacy `/backups*`
//! retirement proof suite.

#[path = "support/installation_server.rs"]
mod support_installation;
#[path = "support/installation_response.rs"]
mod support_installation_response;

use pp_api::admin::AdminHttpConfig;
use pp_core::{
    DesktopRebuild,
    rebuild_api::{desktop_policy, product_router},
};
use pp_storage::{
    Limits, WriterOwner,
    archive::{self, MetadataScope},
    ownership_marker::WriterGate,
    restore::CONFIRMATION,
};
use pp_testkit::{Installation, restore_fixture::table_rows};
use reqwest::Method;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::Read,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use support_installation::Server;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const BACKUP_CREATE: &str = "/api/v2/installation/backup";
const BACKUP_ARCHIVE: &str = "/api/v2/installation/backup/archive";
const RESTORE_STAGE: &str = "/api/v2/installation/restore/stage";
const RESTORE_ACTIVATE: &str = "/api/v2/installation/restore";

const OWNER_EMAIL: &str = "owner@example.test";
const OWNER_PASSWORD: &str = "password-1234";

const KEPT_TABLES: [&str; 6] = [
    "build_profiles",
    "plan_drafts",
    "plan_draft_parts",
    "plan_snapshots",
    "plan_revisions",
    "plan_decisions",
];

const INSTALLATION_ROUTES: [(Method, &str); 5] = [
    (Method::POST, BACKUP_CREATE),
    (Method::HEAD, BACKUP_ARCHIVE),
    (Method::GET, BACKUP_ARCHIVE),
    (Method::POST, RESTORE_STAGE),
    (Method::POST, RESTORE_ACTIVATE),
];

struct HeldOwner {
    release: std::sync::mpsc::Sender<()>,
    thread: std::thread::JoinHandle<()>,
}

impl HeldOwner {
    fn acquire(owner: &Arc<Mutex<WriterOwner>>) -> Self {
        let (release, released) = std::sync::mpsc::channel();
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let owner = Arc::clone(owner);
        let thread = std::thread::spawn(move || {
            let guard = owner.lock().unwrap();
            held_tx.send(()).unwrap();
            let _ = released.recv();
            drop(guard);
        });
        held_rx.recv().unwrap();
        Self { release, thread }
    }

    fn release(self) {
        self.release.send(()).unwrap();
        self.thread.join().unwrap();
    }
}

async fn restart_server(server: Server, flag: &str) -> Server {
    let (data, root, cookie) = server.shutdown().await;
    let opened = WriterOwner::open_with_gate(&data, Limits::default(), WriterGate::SwitchOn);
    let mut restarted = Server::serve(opened.unwrap().0, data, root, Some(flag)).await;
    restarted.cookie = cookie;
    restarted
}

fn open_marked_owner(data: &Path) -> WriterOwner {
    WriterOwner::open_with_gate(data, Limits::default(), WriterGate::SwitchOn)
        .unwrap()
        .0
}

async fn start_seeded(flag: &str) -> Server {
    let installation = Installation::with_builds_drafts_and_history().unwrap();
    let data = installation.path().canonicalize().unwrap();
    let owner = open_marked_owner(&data);
    Server::start(owner, data, installation, Some(flag)).await
}

async fn install_json(request: reqwest::RequestBuilder) -> (u16, Value) {
    let r = request.send().await.unwrap();
    let cc = r
        .headers()
        .get("cache-control")
        .map(|v| v.to_str().unwrap());
    assert_eq!(cc, Some("private, no-store"));
    (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
}

async fn api_json(s: &Server, m: Method, path: &str, body: Value) -> (u16, Value) {
    let r = s.request(m, path).json(&body).send().await.unwrap();
    (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
}

async fn put_ok(s: &Server, path: &str, body: Value) {
    let (status, resp) = api_json(s, Method::PUT, path, body).await;
    assert_eq!(status, 200, "PUT {path}: {resp}");
}

async fn post_backup(s: &Server) -> (u16, Value) {
    install_json(s.request(Method::POST, BACKUP_CREATE)).await
}

async fn dl_backup(s: &Server) -> Vec<u8> {
    let (status, resp) = s.exchange(Method::GET, BACKUP_ARCHIVE).await;
    assert_eq!(status, 200);
    resp.bytes().await.unwrap().to_vec()
}

async fn stage_bytes(s: &Server, archive: Vec<u8>) -> (u16, Value) {
    let req = s
        .request(Method::POST, RESTORE_STAGE)
        .header("Content-Type", "application/gzip")
        .body(archive);
    install_json(req).await
}

async fn restore_with_body(s: &Server, body: Value) -> (u16, Value) {
    install_json(s.request(Method::POST, RESTORE_ACTIVATE).json(&body)).await
}

async fn restore_confirm(s: &Server, id: &str) -> (u16, Value) {
    restore_with_body(s, json!({ "restore_id": id, "confirmation": CONFIRMATION })).await
}

fn snapshot_kept_state(data: &Path) -> BTreeMap<String, String> {
    let db = Connection::open_with_flags(
        data.join("print-partner.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    let mut state = BTreeMap::new();
    for table in KEPT_TABLES {
        state.insert(format!("table {table}"), table_rows(&db, table).unwrap());
    }
    for name in ["repos", "exports"] {
        state.insert(
            format!("root {name}"),
            format!("{:?}", pp_testkit::snapshot(&data.join(name)).unwrap()),
        );
    }
    state
}

fn dir_names(dir: &Path, prefix: &str) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with(prefix))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn session_token_from_cookie(cookie: &str) -> String {
    cookie
        .split(';')
        .find_map(|p| p.trim().strip_prefix("pp_session="))
        .unwrap()
        .to_owned()
}

async fn req(c: &reqwest::Client, m: Method, url: &str, h: &[(&str, &str)]) -> reqwest::Response {
    let mut r = c.request(m, url);
    for (k, v) in h {
        r = r.header(*k, *v);
    }
    r.send().await.unwrap()
}

async fn req_json(
    c: &reqwest::Client,
    url: &str,
    h: &[(&str, &str)],
    b: &Value,
) -> reqwest::Response {
    let mut r = c.post(url).json(b);
    for (k, v) in h {
        r = r.header(*k, *v);
    }
    r.send().await.unwrap()
}

async fn login_with_preserved_user(server: &mut Server) {
    let creds = json!({ "email": OWNER_EMAIL, "password": OWNER_PASSWORD });
    let url = format!("{}/auth/login", server.origin);
    let resp = req_json(&server.client, &url, &[("Origin", &server.origin)], &creds).await;
    assert_eq!(resp.status(), 200);
    server.cookie = pp_testkit::session_cookie(resp.headers()["set-cookie"].to_str().unwrap());
}

async fn create_api_key(server: &Server) -> String {
    let (status, body) = api_json(server, Method::POST, "/settings/api-keys", json!({})).await;
    assert_eq!(status, 201);
    body["key"].as_str().unwrap().to_owned()
}

fn mcp_init_body() -> Value {
    json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t62", "version": "1.0" } }
    })
}

async fn mcp_post(
    c: &reqwest::Client,
    origin: &str,
    hdrs: &[(&str, &str)],
    body: &Value,
) -> reqwest::Response {
    let mut r = c
        .post(format!("{origin}/mcp"))
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .body(body.to_string());
    for (k, v) in hdrs {
        r = r.header(*k, *v);
    }
    r.send().await.unwrap()
}

async fn mcp_init_session(c: &reqwest::Client, origin: &str, api_key: &str) -> String {
    let bearer = format!("Bearer {api_key}");
    let resp = mcp_post(
        c,
        origin,
        &[("Authorization", &bearer), ("Origin", origin)],
        &mcp_init_body(),
    )
    .await;
    assert_eq!(resp.status(), 200);
    let sid = resp.headers()["mcp-session-id"]
        .to_str()
        .unwrap()
        .to_owned();
    let ack = mcp_post(
        c,
        origin,
        &[
            ("Authorization", &bearer),
            ("Origin", origin),
            ("mcp-session-id", &sid),
            ("mcp-protocol-version", "2025-06-18"),
        ],
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    )
    .await;
    assert_eq!(ack.status(), 202);
    sid
}

async fn mcp_propose(s: &Server, api_key: &str, sid: &str, name: &str) -> String {
    let bearer = format!("Bearer {api_key}");
    let call = json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": { "name": "propose_create_build", "arguments": { "name": name, "request": "Restore consumer check", "urls": [] } }
    });
    let hdrs = [
        ("Authorization", bearer.as_str()),
        ("Origin", &s.origin),
        ("mcp-session-id", sid),
        ("mcp-protocol-version", "2025-06-18"),
    ];
    let resp = mcp_post(&s.client, &s.origin, &hdrs, &call).await;
    assert_eq!(resp.status(), 200);
    let text = resp.text().await.unwrap();
    let data = text
        .lines()
        .filter_map(|l| l.strip_prefix("data:"))
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap();
    let rpc: Value = serde_json::from_str(data).unwrap();
    assert_ne!(rpc["result"]["isError"], json!(true), "{rpc}");
    let inner: Value =
        serde_json::from_str(rpc["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    inner["action"]["id"].as_str().unwrap().to_owned()
}

async fn send_chunked_stage_without_content_length(server: &Server) -> (u16, String, Value) {
    let authority = server.origin.strip_prefix("http://").unwrap();
    let mut stream = tokio::net::TcpStream::connect(authority).await.unwrap();
    let raw_req = format!(
        "POST {RESTORE_STAGE} HTTP/1.1\r\nHost: {authority}\r\nOrigin: {}\r\nCookie: {}\r\nContent-Type: application/gzip\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\nhello\r\n0\r\n\r\n",
        server.origin, server.cookie
    );
    let _ = stream.write_all(raw_req.as_bytes()).await;
    let _ = stream.flush().await;
    let mut raw = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut raw))
        .await
        .unwrap()
        .unwrap();
    let text = String::from_utf8(raw).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let mut lines = head.lines();
    let status: u16 = lines
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let cc = lines
        .find_map(|l| {
            l.split_once(':')
                .filter(|(k, _)| k.eq_ignore_ascii_case("cache-control"))
                .map(|(_, v)| v.trim().to_owned())
        })
        .unwrap_or_default();
    (
        status,
        cc,
        serde_json::from_str(body).unwrap_or(Value::Null),
    )
}

fn build_tar_gz(name: &[u8], data: &[u8], raw_name_override: bool) -> Vec<u8> {
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    {
        let mut builder = tar::Builder::new(&mut gz);
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        if raw_name_override {
            header.as_mut_bytes()[..name.len()].copy_from_slice(name);
            header.set_entry_type(tar::EntryType::Regular);
            header.set_cksum();
            builder.append(&header, data).unwrap();
        } else {
            builder
                .append_data(&mut header, std::str::from_utf8(name).unwrap(), data)
                .unwrap();
        }
        builder.finish().unwrap();
    }
    gz.finish().unwrap()
}

fn assert_archive_headers(headers: &reqwest::header::HeaderMap, size: Option<u64>) {
    assert_eq!(headers["content-type"], "application/gzip");
    assert_eq!(headers["cache-control"], "private, no-store");
    assert_eq!(
        headers["content-disposition"],
        "attachment; filename=\"print-partner-backup.tar.gz\""
    );
    if let Some(expected_len) = size {
        assert_eq!(headers["content-length"], expected_len.to_string().as_str());
    }
}

fn tar_and_db_bytes(gz_bytes: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let mut tar_bytes = Vec::new();
    flate2::read::GzDecoder::new(std::io::Cursor::new(gz_bytes))
        .read_to_end(&mut tar_bytes)
        .unwrap();
    let mut archive = tar::Archive::new(std::io::Cursor::new(&tar_bytes));
    let mut db = Vec::new();
    for entry in archive.entries().unwrap() {
        let mut entry = entry.unwrap();
        let path = entry.path().unwrap().to_string_lossy().into_owned();
        assert!(
            !path.contains(".pp-secrets")
                && !path.starts_with("backups")
                && !path.contains(".pp-restore"),
            "forbidden entry: {path}"
        );
        if path == archive::DATABASE_FILE {
            entry.read_to_end(&mut db).unwrap();
        }
    }
    assert!(!db.is_empty());
    (tar_bytes, db)
}

fn assert_no_secrets(haystacks: &[(&str, &[u8])], needles: &[&str]) {
    for (label, haystack) in haystacks {
        for needle in needles {
            assert!(
                !haystack
                    .windows(needle.len())
                    .any(|w| w == needle.as_bytes()),
                "secret {needle} leaked in {label}"
            );
        }
    }
}

struct ConsumerExpect<'a> {
    later_id: i64,
    plans: &'a Value,
    drafts: &'a Value,
    history: &'a Value,
    pre_id: &'a str,
    post_id: &'a str,
}

async fn assert_consumers_match_backup(s: &Server, e: &ConsumerExpect<'_>) {
    assert_eq!(s.json(Method::GET, "/api/v2/plans").await.1, *e.plans);
    assert_eq!(
        s.json(Method::GET, "/api/v2/plans/29/drafts").await.1,
        *e.drafts
    );
    assert_eq!(
        s.json(Method::GET, "/api/v2/plans/29/history").await.1,
        *e.history
    );
    assert_eq!(
        s.json(Method::GET, &format!("/api/v2/plans/{}", e.later_id))
            .await
            .0,
        404
    );
    assert_eq!(
        s.json(Method::GET, "/settings/date-format").await.1["format"],
        "iso"
    );
    let health = s.json(Method::GET, "/health").await.1;
    let orders = health["modules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["module"] == "orders")
        .unwrap();
    assert_eq!(orders["state"], "on");

    let (status, proposals) = s.json(Method::GET, "/api/v2/proposals").await;
    assert_eq!(status, 200, "{proposals}");
    let actions = proposals["actions"].as_array().unwrap();
    assert_eq!(actions.len(), 1, "{proposals}");
    assert_eq!(actions[0]["id"], e.pre_id);
    assert_eq!(actions[0]["state"], "invalidated_by_restore");
    assert!(!proposals.to_string().contains(e.post_id));
}

async fn race_held_owner<T, F1, F2, W>(
    owner: &Arc<Mutex<WriterOwner>>,
    first: F1,
    second: F2,
    while_held: W,
) -> (T, T)
where
    F1: std::future::Future<Output = T>,
    F2: std::future::Future<Output = T>,
    W: std::future::Future<Output = ()>,
{
    let held = HeldOwner::acquire(owner);
    tokio::pin!(first, second);
    let (first_lost, refused) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::select! {
            res = &mut first => (true, res),
            res = &mut second => (false, res),
        }
    })
    .await
    .expect("competing request refused");
    while_held.await;
    held.release();
    let winner = if first_lost {
        second.await
    } else {
        first.await
    };
    (refused, winner)
}

async fn start_direct_backup_router(
    owner: &Arc<Mutex<WriterOwner>>,
    flag: Option<&str>,
) -> (String, pp_api::serving::Serving) {
    let reads = owner
        .lock()
        .unwrap()
        .accepted_reads_with_policy(desktop_policy())
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let config = AdminHttpConfig::from_startup(&origin, "default", flag).unwrap();
    let router = pp_api::backup::backup_router(config, Arc::clone(owner), reads);
    (origin, pp_api::serving::Serving::start(listener, router))
}

async fn assert_legacy_routes_404(
    client: &reqwest::Client,
    origin: &str,
    cookies: &str,
    label: &str,
) {
    let legacy_routes = [
        (Method::GET, "/backups"),
        (Method::POST, "/backups"),
        (Method::GET, "/backups/storage"),
        (Method::GET, "/backups/a.tar.gz"),
        (Method::GET, "/backups/a.tar.gz/preflight"),
        (Method::POST, "/backups/validate"),
        (Method::POST, "/backups/restore"),
        (Method::DELETE, "/backups/a.tar.gz"),
    ];
    for prefix in ["", "/api/v1"] {
        for (method, route) in &legacy_routes {
            let path = format!("{prefix}{route}");
            let response = client
                .request(method.clone(), format!("{origin}{path}"))
                .header("Origin", origin)
                .header("Cookie", cookies)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 404, "{label} {method} {path}");
        }
    }
}

#[tokio::test]
async fn ticket_t_62_backup_api_flag_off_routes_absent_and_no_dirs_created() {
    let root = pp_testkit::private_temp_dir(None).unwrap();
    let data = root.path().join("data");
    pp_testkit::create_private_dir_all(&data).unwrap();
    let owner = open_marked_owner(&data);
    let owner = Arc::new(Mutex::new(owner));

    for flag in [None, Some("0"), Some("false"), Some("TRUE"), Some("")] {
        let router = product_router(
            DesktopRebuild::from_value(flag),
            Arc::clone(&owner),
            "http://127.0.0.1:9",
            None,
        )
        .unwrap();
        assert!(
            router.is_none(),
            "product_router must return None when flag={flag:?}"
        );

        let (reads_origin, mut serving) = start_direct_backup_router(&owner, flag).await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for (method, path) in INSTALLATION_ROUTES {
            let url = format!("{reads_origin}{path}");
            let response = req(&client, method.clone(), &url, &[("Origin", &reads_origin)]).await;
            assert_eq!(response.status(), 404, "{method} {path} flag={flag:?}");
            assert_eq!(response.text().await.unwrap(), "");
        }
        serving.stop().await.unwrap();
    }

    assert!(!data.join(".pp-restore").exists());
    assert!(!data.join("backups").exists());
    assert!(dir_names(&data.join("backups"), "export-").is_empty());

    let owner = Arc::into_inner(owner).unwrap().into_inner().unwrap();
    owner.shutdown().unwrap();
}

#[tokio::test]
async fn ticket_t_62_backup_api_lifecycle_digest_guard_and_zero_secret_leakage() {
    let installation = Installation::with_builds_drafts_and_history().unwrap();
    let data = installation.path().canonicalize().unwrap();

    // Migrate to current Rust schema first so secret tables exist, then seed
    // both SQLite secret rows and a host `.pp-secrets/secrets.json` file.
    let owner = open_marked_owner(&data);
    owner.shutdown().unwrap();

    let pp_secrets_dir = data.join(".pp-secrets");
    pp_os::create_private_dir(&pp_secrets_dir).unwrap();
    std::fs::write(
        pp_secrets_dir.join("secrets.json"),
        br#"{"default":{"github_pat":"SENTINEL_PP_SECRETS_FILE"}}"#,
    )
    .unwrap();

    let integrations = r#"[{"id":"moon-1","type":"moonraker","name":"Voron","config":{"base_url":"http://u:SENTINEL_T62_MOON_PASS@moon.invalid:7125/?api_key=SENTINEL_T62_MOON_QUERY","api_key":"SENTINEL_T62_MOON_KEY","enabled":true},"created_at":"2026-10-02T00:00:00.000Z","updated_at":"2026-10-02T00:00:00.000Z"}]"#;
    {
        let db = Connection::open(data.join(archive::DATABASE_FILE)).unwrap();
        db.execute_batch("INSERT INTO notification_webhooks(id,tenant_id,url,events_json,secret,enabled,created_at,updated_at) VALUES('nwh-t62','default','https://notify.invalid/SENTINEL_T62_NOTIF_URL','[\"job.done\"]','SENTINEL_T62_NOTIF_SECRET',1,'2026-10-02T00:00:00.000Z','2026-10-02T00:00:00.000Z');").unwrap();
        for (key, value) in [
            ("github_pat", "SENTINEL_T62_GITHUB_PAT"),
            (
                "discord_notify_webhook_url",
                "https://discord.com/api/webhooks/1/SENTINEL_T62_DISCORD",
            ),
            (
                "integration_webhooks_v1",
                r#"[{"id":"w1","url":"https://hooks.invalid/SENTINEL_T62_INT_WH_URL","secret":"SENTINEL_T62_INT_WH_SECRET"}]"#,
            ),
            ("integrations", integrations),
        ] {
            db.execute("INSERT INTO app_settings(tenant_id,key,value) VALUES('default',?1,?2) ON CONFLICT(tenant_id,key) DO UPDATE SET value=excluded.value", [key, value]).unwrap();
        }
    }

    let owner = open_marked_owner(&data);
    let mut server = Server::start(owner, data.clone(), (), Some("1")).await;
    let pre_session_token = session_token_from_cookie(&server.cookie);
    let pre_api_key = create_api_key(&server).await;

    Connection::open(data.join(archive::DATABASE_FILE)).unwrap().execute_batch("INSERT INTO plan_shares(id,token,from_user_id,plan_id,plan_name,recipient_email,bundle_json,status,created_at) SELECT 'share-t62','SENTINEL_T62_SHARE_TOKEN',id,29,'Twenty-nine','x@y.invalid','{}','pending','2026-10-02T00:00:00.000Z' FROM users LIMIT 1;").unwrap();

    // No backup created yet -> HEAD and GET both return 404.
    assert_eq!(server.exchange(Method::HEAD, BACKUP_ARCHIVE).await.0, 404);
    let (get_missing, missing_body) = server.json(Method::GET, BACKUP_ARCHIVE).await;
    assert_eq!(get_missing, 404);
    assert_eq!(missing_body["detail"], "No backup has been created");

    // 1) Create backup -> verify response shape and absence of path leakage.
    let (status, created1) = install_json(server.request(Method::POST, BACKUP_CREATE)).await;
    assert_eq!(status, 200, "{created1}");
    assert_eq!(created1["name"], "print-partner-backup.tar.gz");
    assert!(created1.get("path").is_none(), "{created1}");
    assert!(!created1.to_string().contains(&data.display().to_string()));
    let sha1 = created1["sha256"].as_str().unwrap().to_owned();
    let size1 = created1["size_bytes"].as_u64().unwrap();
    assert_eq!(sha1.len(), 64);
    assert!(sha1.bytes().all(|b| b.is_ascii_hexdigit()));
    assert!(size1 > 0);
    assert_eq!(dir_names(&data.join("backups"), "export-").len(), 1);

    // 2) HEAD and GET with matching sha256.
    let archive1_url = format!("{BACKUP_ARCHIVE}?sha256={sha1}");
    let (head_status, head_resp) = server.exchange(Method::HEAD, &archive1_url).await;
    assert_eq!(head_status, 200);
    assert_archive_headers(head_resp.headers(), Some(size1));
    assert!(head_resp.bytes().await.unwrap().is_empty());

    let (get_status, get_resp) = server.exchange(Method::GET, &archive1_url).await;
    assert_eq!(get_status, 200);
    assert_archive_headers(get_resp.headers(), None);
    let gz_bytes = get_resp.bytes().await.unwrap().to_vec();
    assert_eq!(gz_bytes.len() as u64, size1);
    assert_eq!(hex::encode(Sha256::digest(&gz_bytes)), sha1);

    let scratch = tempfile::tempdir().unwrap();
    let validated_path = scratch.path().join("t62-validated.tar.gz");
    std::fs::write(&validated_path, &gz_bytes).unwrap();
    let meta = archive::validate(&validated_path, archive::Limits::backup()).unwrap();
    assert_eq!(meta.scope, MetadataScope::Full);
    assert_eq!(meta.created_at, created1["created_at"].as_str().unwrap());
    assert_eq!(meta.app_version, created1["app_version"].as_str().unwrap());

    // 3) Verify ZERO `.pp-secrets` entries and ZERO plaintext secret leakage.
    let (tar_bytes, db_bytes) = tar_and_db_bytes(&gz_bytes);
    assert_no_secrets(
        &[("gzip", &gz_bytes), ("tar", &tar_bytes), ("db", &db_bytes)],
        &[
            "SENTINEL_PP_SECRETS_FILE",
            "SENTINEL_T62_GITHUB_PAT",
            "SENTINEL_T62_DISCORD",
            "SENTINEL_T62_INT_WH_URL",
            "SENTINEL_T62_INT_WH_SECRET",
            "SENTINEL_T62_MOON_PASS",
            "SENTINEL_T62_MOON_QUERY",
            "SENTINEL_T62_MOON_KEY",
            "SENTINEL_T62_NOTIF_URL",
            "SENTINEL_T62_NOTIF_SECRET",
            "SENTINEL_T62_SHARE_TOKEN",
            pre_api_key.as_str(),
            pre_session_token.as_str(),
        ],
    );

    // 4) Second create replaces first archive -> stale digest returns 409 on HEAD & GET.
    std::fs::write(
        data.join("repos/source-a/part.stl"),
        b"solid a\nendsolid a\nupdated\n",
    )
    .unwrap();
    let (status, created2) = install_json(server.request(Method::POST, BACKUP_CREATE)).await;
    assert_eq!(status, 200, "{created2}");
    let sha2 = created2["sha256"].as_str().unwrap().to_owned();
    assert_ne!(sha2, sha1);
    assert_eq!(dir_names(&data.join("backups"), "export-").len(), 1);

    let (stale_head, stale_head_resp) = server.exchange(Method::HEAD, &archive1_url).await;
    assert_eq!(stale_head, 409);
    assert!(
        stale_head_resp
            .headers()
            .get("content-disposition")
            .is_none()
    );
    assert_eq!(
        stale_head_resp.headers()["cache-control"],
        "private, no-store"
    );

    let (stale_get, stale_get_body) =
        install_json(server.request(Method::GET, &archive1_url)).await;
    assert_eq!(stale_get, 409);
    assert_eq!(stale_get_body["type"], "urn:print-partner:problem:conflict");
    assert_eq!(
        stale_get_body["detail"],
        "A newer backup replaced this one; create a backup again"
    );

    let archive2_bytes = server
        .exchange(Method::GET, &format!("{BACKUP_ARCHIVE}?sha256={sha2}"))
        .await
        .1
        .bytes()
        .await
        .unwrap()
        .to_vec();
    assert_eq!(hex::encode(Sha256::digest(&archive2_bytes)), sha2);

    // 5) Also exercise pp_api::backup::backup_router directly with PP_DESKTOP_REBUILD="true".
    let (d_origin, mut d_serving) = start_direct_backup_router(&server.owner, Some("true")).await;
    let d_hdrs = [
        ("Origin", d_origin.as_str()),
        ("Cookie", server.cookie.as_str()),
    ];
    assert_eq!(
        req(
            &server.client,
            Method::GET,
            &format!("{d_origin}{BACKUP_ARCHIVE}"),
            &d_hdrs
        )
        .await
        .status(),
        404
    );
    let d_create = req(
        &server.client,
        Method::POST,
        &format!("{d_origin}{BACKUP_CREATE}"),
        &d_hdrs,
    )
    .await;
    assert_eq!(d_create.status(), 200);
    let d_sha = d_create.json::<Value>().await.unwrap()["sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    let d_dl = req(
        &server.client,
        Method::GET,
        &format!("{d_origin}{BACKUP_ARCHIVE}?sha256={d_sha}"),
        &d_hdrs,
    )
    .await;
    assert_eq!(d_dl.status(), 200);
    assert_eq!(
        hex::encode(Sha256::digest(d_dl.bytes().await.unwrap())),
        d_sha
    );
    d_serving.stop().await.unwrap();

    // 6) Stage and restore archive2; verify host `.pp-secrets/secrets.json` survives intact.
    let (stage_status, preview) = stage_bytes(&server, archive2_bytes).await;
    assert_eq!(stage_status, 200, "{preview}");
    let (restore_status, outcome) = restore_with_body(
        &server,
        json!({ "restore_id": preview["restore_id"], "confirmation": preview["confirmation"] }),
    )
    .await;
    assert_eq!(restore_status, 200, "{outcome}");
    assert_eq!(
        outcome["restored_schema_version"],
        preview["schema_version"]
    );
    assert_eq!(
        std::fs::read_to_string(pp_secrets_dir.join("secrets.json")).unwrap(),
        r#"{"default":{"github_pat":"SENTINEL_PP_SECRETS_FILE"}}"#
    );

    login_with_preserved_user(&mut server).await;
    assert_eq!(
        std::fs::read(data.join("repos/source-a/part.stl")).unwrap(),
        b"solid a\nendsolid a\nupdated\n"
    );

    server.stop().await;
}

#[tokio::test]
async fn ticket_t_62_backup_api_slot_and_restore_exclusion() {
    let mut server = start_seeded("1").await;

    assert_eq!(post_backup(&server).await.0, 200);
    let archive_bytes = dl_backup(&server).await;

    let (post_status, post_build) = api_json(
        &server,
        Method::POST,
        "/api/v2/plans",
        json!({"name": "Post-backup Build"}),
    )
    .await;
    assert_eq!(post_status, 200, "{post_build}");
    let post_build_id = post_build["id"].as_i64().unwrap();
    std::fs::write(server.data.join("exports/post-backup.3mf"), b"post").unwrap();
    let mutated_snapshot = snapshot_kept_state(&server.data);

    // 1) Backup-slot exclusion while owner lock is held: competing create & download get 503.
    let (refused_create, winner) = race_held_owner(
        &server.owner,
        server.request(Method::POST, BACKUP_CREATE).send(),
        server.request(Method::POST, BACKUP_CREATE).send(),
        async {
            assert_eq!(server.exchange(Method::HEAD, BACKUP_ARCHIVE).await.0, 503);
            let (get_busy, get_busy_body) =
                install_json(server.request(Method::GET, BACKUP_ARCHIVE)).await;
            assert_eq!(get_busy, 503);
            assert_eq!(get_busy_body["detail"], "A backup is already running");
        },
    )
    .await;
    let refused_create = refused_create.unwrap();
    assert_eq!(refused_create.status(), 503);
    assert_eq!(
        refused_create.headers()["cache-control"],
        "private, no-store"
    );
    assert_eq!(
        refused_create.json::<Value>().await.unwrap()["detail"],
        "A backup is already running"
    );
    assert_eq!(winner.unwrap().status(), 200);
    assert_eq!(server.exchange(Method::GET, BACKUP_ARCHIVE).await.0, 200);

    // 2) Stage semaphore exclusion while owner lock is held: competing stage & restore get 503 restore_busy.
    let (refused_stage, staged) = race_held_owner(
        &server.owner,
        stage_bytes(&server, archive_bytes.clone()),
        stage_bytes(&server, archive_bytes.clone()),
        async {
            let (status, body) = restore_confirm(&server, &"0".repeat(32)).await;
            assert_eq!(status, 503, "{body}");
            assert_eq!(body["code"], "restore_busy");
        },
    )
    .await;
    assert_eq!(refused_stage.0, 503, "{}", refused_stage.1);
    assert_eq!(refused_stage.1["code"], "restore_busy");
    assert_eq!(refused_stage.1["detail"], "A restore is already running");
    assert_eq!(staged.0, 200, "{}", staged.1);
    let restore_id = staged.1["restore_id"].as_str().unwrap().to_owned();

    // 3) Restore activation semaphore exclusion while owner lock is held.
    let zero_id = "0".repeat(32);
    let (refused_restore, winner_restore) = race_held_owner(
        &server.owner,
        restore_confirm(&server, &zero_id),
        restore_confirm(&server, &zero_id),
        async {
            let (status, body) = stage_bytes(&server, archive_bytes.clone()).await;
            assert_eq!(status, 503, "{body}");
            assert_eq!(body["code"], "restore_busy");
            assert_eq!(body["detail"], "A restore is already running");
        },
    )
    .await;
    assert_eq!(refused_restore.0, 503, "{}", refused_restore.1);
    assert_eq!(refused_restore.1["code"], "restore_busy");
    assert_eq!(refused_restore.1["detail"], "A restore is already running");
    assert_eq!(winner_restore.0, 404, "{}", winner_restore.1);
    assert_eq!(winner_restore.1["code"], "restore_not_found");
    assert_eq!(snapshot_kept_state(&server.data), mutated_snapshot);

    // 4) Held reader triggers storage Refusal::Busy (503 restore_busy) past READER_DRAIN (5s).
    let held_reader = server
        .owner
        .lock()
        .unwrap()
        .client()
        .reader(Duration::from_secs(1))
        .unwrap();
    let (timed_out_status, timed_out_body) = restore_confirm(&server, &restore_id).await;
    assert_eq!(timed_out_status, 503, "{timed_out_body}");
    assert_eq!(timed_out_body["code"], "restore_busy");
    assert_eq!(
        timed_out_body["detail"],
        "Storage work is still active; try again"
    );
    drop(held_reader);

    // Live data stayed coherent; retrying the same restore_id succeeds cleanly.
    assert_eq!(snapshot_kept_state(&server.data), mutated_snapshot);
    assert_eq!(
        server
            .json(Method::GET, &format!("/api/v2/plans/{post_build_id}"))
            .await
            .0,
        200
    );
    let (retry_status, retry_body) = restore_confirm(&server, &restore_id).await;
    assert_eq!(retry_status, 200, "{retry_body}");
    login_with_preserved_user(&mut server).await;
    assert!(!server.data.join("exports/post-backup.3mf").exists());
    assert_eq!(
        server
            .json(Method::GET, &format!("/api/v2/plans/{post_build_id}"))
            .await
            .0,
        404
    );

    server.stop().await;
}

#[tokio::test]
async fn ticket_t_62_backup_api_limits_and_security_boundaries() {
    let server = start_seeded("1").await;

    // 1) Missing/bogus session (401), foreign Origin (403), missing Origin (403), and foreign Host (403).
    for (method, path) in INSTALLATION_ROUTES {
        let url = format!("{}{path}", server.origin);
        for (label, hdrs) in [
            ("anon", vec![("Origin", server.origin.as_str())]),
            (
                "bogus",
                vec![
                    ("Origin", server.origin.as_str()),
                    ("Cookie", "pp_session=bogus-session-token"),
                ],
            ),
        ] {
            let resp = req(&server.client, method.clone(), &url, &hdrs).await;
            assert_eq!(resp.status(), 401, "{label} {method} {path}");
            assert_eq!(resp.headers()["cache-control"], "private, no-store");
        }
        let foreign = req(
            &server.client,
            method.clone(),
            &url,
            &[
                ("Origin", "http://evil.example"),
                ("Cookie", &server.cookie),
            ],
        )
        .await;
        assert_eq!(foreign.status(), 403, "foreign origin {method} {path}");
    }
    for path in [BACKUP_CREATE, RESTORE_STAGE, RESTORE_ACTIVATE] {
        let no_origin = req(
            &server.client,
            Method::POST,
            &format!("{}{path}", server.origin),
            &[("Cookie", &server.cookie)],
        )
        .await;
        assert_eq!(no_origin.status(), 403, "missing origin POST {path}");
    }
    let foreign_host = server
        .request(Method::POST, BACKUP_CREATE)
        .header("Host", "evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(
        foreign_host.status(),
        403,
        "foreign host POST {BACKUP_CREATE}"
    );

    // 2) Missing Content-Length on stage -> 411 Content-Length is required.
    let (status_411, cache_411, body_411) =
        send_chunked_stage_without_content_length(&server).await;
    assert_eq!(status_411, 411, "{body_411}");
    assert_eq!(cache_411, "private, no-store");
    assert_eq!(body_411["detail"], "Content-Length is required");

    assert_eq!(post_backup(&server).await.0, 200);
    let valid_bytes = dl_backup(&server).await;

    // 3) Corrupt `.tar.gz` variants -> 422 Invalid backup archive, leaving .pp-restore empty.
    let mut truncated = valid_bytes.clone();
    truncated.truncate(valid_bytes.len() / 2);
    let mut trailing = valid_bytes.clone();
    trailing.push(0x42);

    for (label, bad_bytes) in [
        ("non-gzip", b"not a backup".to_vec()),
        ("truncated-gzip", truncated),
        ("trailing-garbage", trailing),
        (
            "traversal-entry",
            build_tar_gz(b"../escape.txt", b"evil-escape", true),
        ),
        (
            "undeclared-root",
            build_tar_gz(b"outside/file.txt", b"undeclared", false),
        ),
    ] {
        let (status, body) = stage_bytes(&server, bad_bytes).await;
        assert_eq!(status, 422, "{label}: {body}");
        assert_eq!(body["detail"], "Invalid backup archive", "{label}: {body}");
        assert!(
            dir_names(&server.data.join(".pp-restore"), "").is_empty(),
            "{label}"
        );
    }

    // 4) Unknown / traversal restore_id -> 404 restore_not_found.
    for bad_id in [
        "0".repeat(32),
        "../../etc".into(),
        format!("../staged-{}", "0".repeat(32)),
        "A".repeat(32),
        "not-hex".into(),
    ] {
        let (status, body) = restore_confirm(&server, &bad_id).await;
        assert_eq!(status, 404, "{bad_id}: {body}");
        assert_eq!(body["code"], "restore_not_found", "{bad_id}: {body}");
    }

    // 5) Stage a real archive, then check mismatched confirmation (400) & unknown/malformed JSON (400).
    let (staged_status, preview) = stage_bytes(&server, valid_bytes).await;
    assert_eq!(staged_status, 200, "{preview}");
    let restore_id = preview["restore_id"].as_str().unwrap().to_owned();

    for wrong_conf in ["yes", "", &CONFIRMATION[..CONFIRMATION.len() - 1]] {
        let (status, body) = restore_with_body(
            &server,
            json!({ "restore_id": restore_id, "confirmation": wrong_conf }),
        )
        .await;
        assert_eq!(status, 400, "{wrong_conf}: {body}");
        assert_eq!(body["detail"], "Restore confirmation does not match");
    }

    let (extra_status, extra_body) = restore_with_body(&server, json!({ "restore_id": restore_id, "confirmation": CONFIRMATION, "extra_field": "disallowed" })).await;
    assert_eq!(extra_status, 400, "{extra_body}");
    assert_eq!(extra_body["type"], "urn:print-partner:problem:validation");

    let (array_status, array_body) = restore_with_body(&server, json!([])).await;
    assert_eq!(array_status, 400, "{array_body}");
    assert_eq!(
        array_body["type"],
        "urn:print-partner:problem:malformed-request"
    );

    let raw_malformed = server
        .request(Method::POST, RESTORE_ACTIVATE)
        .header("Content-Type", "application/json")
        .body("{not-json")
        .send()
        .await
        .unwrap();
    assert_eq!(raw_malformed.status(), 400);
    assert_eq!(
        raw_malformed.json::<Value>().await.unwrap()["type"],
        "urn:print-partner:problem:malformed-request"
    );

    server.stop().await;
}

#[tokio::test]
async fn ticket_t_62_backup_api_consumer_refresh_coherent_rollback_and_restart_recovery() {
    let mut server = start_seeded("true").await;
    let data = server.data.clone();

    put_ok(&server, "/api/v2/modules/orders", json!({ "on": true })).await;
    put_ok(&server, "/settings/date-format", json!({ "format": "iso" })).await;

    let pre_api_key = create_api_key(&server).await;
    let mcp_session = mcp_init_session(&server.client, &server.origin, &pre_api_key).await;
    let pre_proposal_id =
        mcp_propose(&server, &pre_api_key, &mcp_session, "Pre-backup Proposal").await;

    let (proposals_before_status, proposals_before) =
        server.json(Method::GET, "/api/v2/proposals").await;
    assert_eq!(proposals_before_status, 200, "{proposals_before}");
    assert_eq!(proposals_before["actions"].as_array().unwrap().len(), 1);
    assert_eq!(proposals_before["actions"][0]["id"], pre_proposal_id);
    assert_eq!(proposals_before["actions"][0]["state"], "pending");

    let backed_up_state = snapshot_kept_state(&data);
    let plans_before = server.json(Method::GET, "/api/v2/plans").await.1;
    let drafts_before = server.json(Method::GET, "/api/v2/plans/29/drafts").await.1;
    let history_before = server.json(Method::GET, "/api/v2/plans/29/history").await.1;

    assert_eq!(post_backup(&server).await.0, 200);
    let archive_bytes = dl_backup(&server).await;

    // Post-backup mutations across Builds, proposals, settings, modules, and files.
    let (later_status, later_build) = api_json(
        &server,
        Method::POST,
        "/api/v2/plans",
        json!({ "name": "Post-backup Build" }),
    )
    .await;
    assert_eq!(later_status, 200, "{later_build}");
    let later_build_id = later_build["id"].as_i64().unwrap();
    let post_proposal_id =
        mcp_propose(&server, &pre_api_key, &mcp_session, "Post-backup Proposal").await;

    put_ok(&server, "/api/v2/modules/orders", json!({ "on": false })).await;
    put_ok(
        &server,
        "/settings/date-format",
        json!({ "format": "mdy_12h" }),
    )
    .await;
    std::fs::remove_file(data.join("repos/source-a/part.stl")).unwrap();
    std::fs::write(data.join("exports/post-backup.3mf"), b"post-backup").unwrap();
    let mutated_state = snapshot_kept_state(&data);
    assert_ne!(mutated_state, backed_up_state);

    // Stage backup, then verify failed/wrong-confirmation restore keeps live data coherent.
    let (stage_status, preview) = stage_bytes(&server, archive_bytes).await;
    assert_eq!(stage_status, 200, "{preview}");
    let restore_id = preview["restore_id"].as_str().unwrap().to_owned();

    assert_eq!(
        restore_with_body(
            &server,
            json!({ "restore_id": restore_id, "confirmation": "no" })
        )
        .await
        .0,
        400
    );
    assert_eq!(
        restore_with_body(
            &server,
            json!({ "restore_id": restore_id, "confirmation": CONFIRMATION, "unexpected": true })
        )
        .await
        .0,
        400
    );
    assert_eq!(restore_confirm(&server, &"0".repeat(32)).await.0, 404);

    assert_eq!(snapshot_kept_state(&data), mutated_state);
    assert_eq!(
        server
            .json(Method::GET, &format!("/api/v2/plans/{later_build_id}"))
            .await
            .0,
        200
    );
    assert_eq!(
        server.json(Method::GET, "/settings/date-format").await.1["format"],
        "mdy_12h"
    );
    assert_eq!(
        server.json(Method::GET, "/api/v2/proposals").await.1["actions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // Confirm restore.
    let pre_restore_cookie = server.cookie.clone();
    let (restore_status, outcome) = restore_confirm(&server, &restore_id).await;
    assert_eq!(restore_status, 200, "{outcome}");
    assert_eq!(
        outcome["restored_schema_version"],
        preview["schema_version"]
    );

    // 1) Pre-restore cookie & API key return 401 immediately after restore (ADR 0018).
    assert_eq!(server.json(Method::GET, "/api/v2/plans").await.0, 401);
    assert_eq!(server.json(Method::GET, "/api/v2/proposals").await.0, 401);
    assert_eq!(server.json(Method::POST, BACKUP_CREATE).await.0, 401);

    let bearer = format!("Bearer {pre_api_key}");
    let key_hdrs = [
        ("Origin", server.origin.as_str()),
        ("Authorization", bearer.as_str()),
    ];
    for (method, path) in [
        (Method::GET, "/api/v2/plans"),
        (Method::GET, "/api/v2/proposals"),
        (Method::POST, BACKUP_CREATE),
    ] {
        let resp = req(
            &server.client,
            method.clone(),
            &format!("{}{path}", server.origin),
            &key_hdrs,
        )
        .await;
        assert_eq!(resp.status(), 401, "stale API key {method} {path}");
    }
    assert_eq!(
        mcp_post(&server.client, &server.origin, &key_hdrs, &mcp_init_body())
            .await
            .status(),
        401
    );

    // 2) Re-authenticate & verify consumers immediately reflect restored state without restart.
    login_with_preserved_user(&mut server).await;
    let expect = ConsumerExpect {
        later_id: later_build_id,
        plans: &plans_before,
        drafts: &drafts_before,
        history: &history_before,
        pre_id: &pre_proposal_id,
        post_id: &post_proposal_id,
    };
    assert_consumers_match_backup(&server, &expect).await;

    let (apply_status, apply_body) = api_json(
        &server,
        Method::POST,
        &format!("/api/v2/proposals/{pre_proposal_id}/apply"),
        json!({}),
    )
    .await;
    assert_eq!(apply_status, 409, "{apply_body}");
    assert_eq!(apply_body["code"], "invalidated_by_restore");
    assert_eq!(snapshot_kept_state(&data), backed_up_state);

    // 3) Full Server / WriterOwner shutdown & reopen preserves restored state and clears transient slots.
    let mut server = restart_server(server, "true").await;
    let plans_url = format!("{}/api/v2/plans", server.origin);
    assert_eq!(
        req(
            &server.client,
            Method::GET,
            &plans_url,
            &[("Origin", &server.origin), ("Cookie", &pre_restore_cookie)]
        )
        .await
        .status(),
        401
    );
    assert_eq!(
        server.json(Method::GET, "/api/v2/plans").await.1,
        plans_before
    );

    login_with_preserved_user(&mut server).await;
    assert_consumers_match_backup(&server, &expect).await;

    assert_eq!(snapshot_kept_state(&data), backed_up_state);
    assert!(!data.join(".pp-restore").exists());
    assert!(dir_names(&data.join("backups"), "export-").is_empty());
    assert_eq!(server.exchange(Method::HEAD, BACKUP_ARCHIVE).await.0, 404);
    assert_eq!(server.json(Method::GET, BACKUP_ARCHIVE).await.0, 404);
    let (stale_restore_id, stale_restore_body) = restore_confirm(&server, &restore_id).await;
    assert_eq!(stale_restore_id, 404);
    assert_eq!(stale_restore_body["code"], "restore_not_found");
    assert_eq!(post_backup(&server).await.0, 200);

    server.stop().await;
}

#[tokio::test]
async fn ticket_t_62_backup_api_legacy_node_routes_retired_404() {
    // 1) Directly against pp_core::rebuild_api::product_router.
    let server = start_seeded("1").await;
    std::fs::create_dir_all(server.data.join("backups")).unwrap();
    std::fs::write(server.data.join("backups/a.tar.gz"), b"legacy-archive").unwrap();
    assert_legacy_routes_404(
        &server.client,
        &server.origin,
        &server.cookie,
        "product_router",
    )
    .await;
    assert!(!server.data.join(".pp-restore").exists());
    assert_eq!(
        std::fs::read(server.data.join("backups/a.tar.gz")).unwrap(),
        b"legacy-archive"
    );
    server.stop().await;

    // 2) Against the full Rust-only Gateway wrapping product_router (no SPA fallback or Node proxy).
    let root = pp_testkit::private_temp_dir(None).unwrap();
    let data = root.path().join("data");
    pp_testkit::create_private_dir_all(&data).unwrap();
    let owner = Arc::new(Mutex::new(open_marked_owner(&data)));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let product = product_router(
        DesktopRebuild::from_value(Some("1")),
        Arc::clone(&owner),
        &origin,
        None,
    )
    .unwrap()
    .unwrap();
    let (_status, receiver) = tokio::sync::watch::channel(pp_gateway::RustStatus::Ready);
    let hosts = Arc::new(pp_core::printer_status::StoredMoonrakerHosts::new(
        owner.lock().unwrap().client(),
    ));
    let mut gateway = pp_gateway::Gateway::start_rust_only(
        listener,
        pp_gateway::ServedUi::Replacement(std::sync::Arc::new(std::collections::BTreeMap::from([
            (
                "index.html".to_owned(),
                std::sync::Arc::from(&b"<html><body>ui</body></html>"[..]),
            ),
        ]))),
        move |_| product,
        receiver,
        hosts,
        pp_gateway::SignOut::KeepsServing,
    )
    .unwrap();

    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let launch_url = gateway.take_launch_target().unwrap().into_url();
    let bootstrap = req(&client, Method::GET, launch_url.as_str(), &[]).await;
    assert_eq!(bootstrap.status(), 303);
    let desktop_cookie =
        pp_testkit::session_cookie(bootstrap.headers()["set-cookie"].to_str().unwrap());
    let creds = json!({ "email": OWNER_EMAIL, "password": OWNER_PASSWORD });
    let reg_url = format!("{origin}/auth/register");
    let register = req_json(
        &client,
        &reg_url,
        &[("Origin", &origin), ("Cookie", &desktop_cookie)],
        &creds,
    )
    .await;
    assert_eq!(register.status(), 200);
    let session_cookie =
        pp_testkit::session_cookie(register.headers()["set-cookie"].to_str().unwrap());
    let cookies = format!("{desktop_cookie}; {session_cookie}");

    assert_legacy_routes_404(&client, &origin, &cookies, "gateway").await;
    let html_nav = req(
        &client,
        Method::GET,
        &format!("{origin}/backups"),
        &[("Accept", "text/html"), ("Cookie", &cookies)],
    )
    .await;
    assert_eq!(html_nav.status(), 404);
    assert!(!data.join("backups").exists());
    assert!(!data.join(".pp-restore").exists());

    gateway.drain().await;
    gateway.stop().await.unwrap();
    Arc::into_inner(owner)
        .unwrap()
        .into_inner()
        .unwrap()
        .shutdown()
        .unwrap();
}
