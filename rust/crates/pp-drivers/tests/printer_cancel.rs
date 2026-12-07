//! Expected-job print cancel tests for Moonraker, PrusaLink, and Bambu drivers
//! against loopback TCP/HTTP simulators (GRE-2153).
use md5::{Digest, Md5};
use pp_drivers::{
    CancelOutcome, CancelRefusal, State, bambu, cancel::filenames_match, moonraker_driver,
    prusalink,
};
use pp_net::outbound::{HttpGuard, SystemResolver};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::Notify,
    task::JoinHandle,
};

const USER: &str = "fixture-user";
const PASSWORD: &str = "synthetic-fixture-password";
const NONCE_1: &str = "fixture-nonce-1";
const NONCE_2: &str = "fixture-nonce-2";

fn guard() -> HttpGuard {
    HttpGuard::new(
        Arc::new(SystemResolver),
        Duration::from_secs(5),
        2 * 1024 * 1024,
    )
    .unwrap()
}

#[derive(Clone, Debug)]
struct RecordedRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl RecordedRequest {
    fn authorized(&self) -> bool {
        self.headers.contains_key("authorization")
    }
}

async fn read_http_request(socket: &mut tokio::net::TcpStream) -> Option<RecordedRequest> {
    let mut bytes = Vec::new();
    let head_end = loop {
        if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            break end + 4;
        }
        let mut chunk = [0; 4096];
        let count = socket.read(&mut chunk).await.ok()?;
        if count == 0 {
            return None;
        }
        bytes.extend_from_slice(&chunk[..count]);
    };
    let head = String::from_utf8(bytes[..head_end].to_vec()).unwrap();
    let mut lines = head.split("\r\n");
    let request_line: Vec<_> = lines.next().unwrap().split(' ').collect();
    let headers: HashMap<String, String> = lines
        .filter_map(|line| line.split_once(": "))
        .map(|(k, v)| (k.to_ascii_lowercase(), v.to_owned()))
        .collect();
    let length: usize = headers
        .get("content-length")
        .map_or(0, |v| v.parse().unwrap());
    let mut body = bytes[head_end..].to_vec();
    while body.len() < length {
        let mut chunk = [0; 4096];
        let count = socket.read(&mut chunk).await.ok()?;
        if count == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..count]);
    }
    Some(RecordedRequest {
        method: request_line[0].to_owned(),
        path: request_line[1].to_owned(),
        headers,
        body,
    })
}

#[derive(Clone)]
enum Action {
    Respond(u16, String),
    DropSocket,
    Stall(Arc<Notify>),
}

impl Action {
    fn json(status: u16, value: Value) -> Self {
        Self::Respond(status, value.to_string())
    }
}

struct MoonrakerSim {
    origin: String,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    task: JoinHandle<()>,
}

impl MoonrakerSim {
    async fn start(query_action: Action, cancel_action: Action) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let log = requests.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let (log, query_action, cancel_action) =
                    (log.clone(), query_action.clone(), cancel_action.clone());
                tokio::spawn(async move {
                    let Some(req) = read_http_request(&mut socket).await else {
                        return;
                    };
                    let path_only = req.path.split('?').next().unwrap_or(&req.path).to_owned();
                    log.lock().unwrap().push(req);
                    let action = match path_only.as_str() {
                        "/printer/objects/query" => query_action,
                        "/printer/print/cancel" => cancel_action,
                        _ => Action::Respond(404, "{}".into()),
                    };
                    match action {
                        Action::Respond(status, body) => {
                            let response = format!(
                                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = socket.write_all(response.as_bytes()).await;
                        }
                        Action::DropSocket => {}
                        Action::Stall(notify) => {
                            notify.notify_one();
                            std::future::pending::<()>().await;
                        }
                    }
                });
            }
        });
        Self {
            origin,
            requests,
            task,
        }
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().unwrap().clone()
    }

    fn post_cancels(&self) -> Vec<RecordedRequest> {
        self.requests()
            .into_iter()
            .filter(|r| r.method == "POST" && r.path == "/printer/print/cancel")
            .collect()
    }
}

impl Drop for MoonrakerSim {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn moonraker_print_stats(state: &str, filename: Option<&str>, duration: Option<f64>) -> Action {
    let mut stats = serde_json::Map::new();
    stats.insert("state".into(), json!(state));
    if let Some(name) = filename {
        stats.insert("filename".into(), json!(name));
    }
    if let Some(seconds) = duration {
        stats.insert("print_duration".into(), json!(seconds));
    }
    Action::json(
        200,
        json!({
            "result": {
                "status": {
                    "print_stats": Value::Object(stats),
                    "virtual_sdcard": { "progress": 0.42 }
                }
            }
        }),
    )
}

#[test]
fn filenames_match_handles_whitespace_and_empty_inputs() {
    assert!(filenames_match("benchy.gcode", Some("benchy.gcode")));
    assert!(filenames_match("  benchy.gcode ", Some(" benchy.gcode ")));
    assert!(!filenames_match("", Some("")));
    assert!(!filenames_match("   ", Some("benchy.gcode")));
    assert!(!filenames_match("benchy.gcode", None));
    assert!(!filenames_match("benchy.gcode", Some("   ")));
    assert!(!filenames_match("benchy.gcode", Some("other.gcode")));
}

#[tokio::test]
async fn moonraker_cancel_matches_expected_job_and_sends_single_post() {
    for (state, raw_name, duration, expected_secs) in [
        ("printing", " bracket.gcode ", Some(125.6), Some(126)),
        ("paused", "bracket.gcode", Some(0.0), Some(0)),
        ("printing", "bracket.gcode", None, None),
    ] {
        let sim = MoonrakerSim::start(
            moonraker_print_stats(state, Some(raw_name), duration),
            Action::json(200, json!({"result": "ok"})),
        )
        .await;
        let driver = moonraker_driver::Driver::new(guard(), &sim.origin, Some("secret-key"));
        let outcome = driver.cancel_print("  bracket.gcode ").await;
        assert_eq!(
            outcome,
            CancelOutcome::Cancelled {
                filename: "bracket.gcode".into(),
                printed_seconds: expected_secs,
            }
        );
        let posts = sim.post_cancels();
        assert_eq!(posts.len(), 1, "must send exactly one cancel POST");
        assert!(posts[0].body.is_empty());
        assert_eq!(
            posts[0].headers.get("x-api-key").map(String::as_str),
            Some("secret-key")
        );
    }
}

#[tokio::test]
async fn moonraker_cancel_refuses_without_sending_post_on_mismatch_idle_empty_or_offline() {
    // Empty/whitespace expected filename makes zero network calls at all.
    let sim = MoonrakerSim::start(
        moonraker_print_stats("printing", Some("a.gcode"), Some(10.0)),
        Action::json(200, json!({"result": "ok"})),
    )
    .await;
    let driver = moonraker_driver::Driver::new(guard(), &sim.origin, None);
    for blank in ["", "   \t\n"] {
        assert!(matches!(
            driver.cancel_print(blank).await,
            CancelOutcome::Refused(CancelRefusal::Rejected(_))
        ));
    }
    assert!(sim.requests().is_empty());

    // Changed job sends 0 POSTs.
    let changed = MoonrakerSim::start(
        moonraker_print_stats("printing", Some("other.gcode"), Some(50.0)),
        Action::json(200, json!({"result": "ok"})),
    )
    .await;
    let outcome = moonraker_driver::Driver::new(guard(), &changed.origin, None)
        .cancel_print("benchy.gcode")
        .await;
    assert_eq!(
        outcome,
        CancelOutcome::Refused(CancelRefusal::ChangedJob {
            expected: "benchy.gcode".into(),
            actual: Some("other.gcode".into()),
        })
    );
    assert!(changed.post_cancels().is_empty());

    // Idle / standby / complete / error send 0 POSTs.
    for (raw_state, expected_state) in [
        ("standby", State::Idle),
        ("cancelled", State::Idle),
        ("complete", State::Complete),
        ("error", State::Error),
    ] {
        let idle = MoonrakerSim::start(
            moonraker_print_stats(raw_state, Some("benchy.gcode"), Some(50.0)),
            Action::json(200, json!({"result": "ok"})),
        )
        .await;
        let outcome = moonraker_driver::Driver::new(guard(), &idle.origin, None)
            .cancel_print("benchy.gcode")
            .await;
        assert_eq!(
            outcome,
            CancelOutcome::Refused(CancelRefusal::NotPrinting {
                state: expected_state,
            }),
            "{raw_state}"
        );
        assert!(idle.post_cancels().is_empty());
    }

    // Non-2xx status query -> Offline with 0 POSTs.
    let err_status = MoonrakerSim::start(
        Action::Respond(503, "busy".into()),
        Action::json(200, json!({"result": "ok"})),
    )
    .await;
    assert!(matches!(
        moonraker_driver::Driver::new(guard(), &err_status.origin, None)
            .cancel_print("benchy.gcode")
            .await,
        CancelOutcome::Refused(CancelRefusal::Offline(_))
    ));
    assert!(err_status.post_cancels().is_empty());

    // Unreachable port / bad scheme -> Offline with 0 POSTs.
    let closed_port = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    for bad_url in [
        format!("http://127.0.0.1:{closed_port}"),
        "https://127.0.0.1:7125".into(),
    ] {
        assert!(matches!(
            moonraker_driver::Driver::new(guard(), &bad_url, None)
                .cancel_print("benchy.gcode")
                .await,
            CancelOutcome::Refused(CancelRefusal::Offline(_))
        ));
    }
}

#[tokio::test]
async fn moonraker_cancel_handles_rejected_4xx_and_never_retries_500_or_drop() {
    for status in [400, 401, 403, 404, 409, 422] {
        let sim = MoonrakerSim::start(
            moonraker_print_stats("printing", Some("benchy.gcode"), Some(42.0)),
            Action::Respond(status, "cannot cancel".into()),
        )
        .await;
        let outcome = moonraker_driver::Driver::new(guard(), &sim.origin, None)
            .cancel_print("benchy.gcode")
            .await;
        assert!(
            matches!(outcome, CancelOutcome::Refused(CancelRefusal::Rejected(_))),
            "{status}: {outcome:?}"
        );
        assert_eq!(sim.post_cancels().len(), 1);
    }

    for (name, action) in [
        ("http-500", Action::Respond(500, "internal error".into())),
        ("drop-socket", Action::DropSocket),
    ] {
        let sim = MoonrakerSim::start(
            moonraker_print_stats("printing", Some("benchy.gcode"), Some(42.0)),
            action,
        )
        .await;
        let outcome = moonraker_driver::Driver::new(guard(), &sim.origin, None)
            .cancel_print("benchy.gcode")
            .await;
        assert_eq!(
            match &outcome {
                CancelOutcome::Unknown {
                    filename,
                    printed_seconds,
                    ..
                } => Some((filename.as_str(), *printed_seconds)),
                _ => None,
            },
            Some(("benchy.gcode", Some(42))),
            "{name}: {outcome:?}"
        );
        assert_eq!(sim.post_cancels().len(), 1, "{name} must never retry POST");
    }
}

#[tokio::test]
async fn moonraker_cancel_timeout_on_post_is_unknown_and_never_retries() {
    let stalled = Arc::new(Notify::new());
    let sim = MoonrakerSim::start(
        moonraker_print_stats("printing", Some("benchy.gcode"), Some(12.0)),
        Action::Stall(stalled.clone()),
    )
    .await;
    let driver = moonraker_driver::Driver::new(guard(), &sim.origin, None);
    let task = tokio::spawn(async move { driver.cancel_print("benchy.gcode").await });
    // Wait for the GET to succeed and the stalled POST to arrive before pausing time.
    tokio::time::timeout(Duration::from_secs(10), stalled.notified())
        .await
        .expect("cancel POST did not reach stalled simulator");
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(16)).await;
    let outcome = task.await.unwrap();
    assert!(
        matches!(
            outcome,
            CancelOutcome::Unknown {
                ref filename,
                printed_seconds: Some(12),
                ..
            } if filename == "benchy.gcode"
        ),
        "{outcome:?}"
    );
    assert_eq!(sim.post_cancels().len(), 1);
}

fn md5(value: &str) -> String {
    hex::encode(Md5::digest(value.as_bytes()))
}

fn valid_digest_nonce(header: &str, method: &str, path: &str) -> Option<String> {
    let fields: HashMap<_, _> = header
        .strip_prefix("Digest ")?
        .split(", ")
        .filter_map(|part| part.split_once('='))
        .map(|(k, v)| (k, v.trim_matches('"')))
        .collect();
    let realm = fields.get("realm").copied()?;
    let nonce = fields.get("nonce").copied()?;
    let nc = fields.get("nc").copied()?;
    let cnonce = fields.get("cnonce").copied()?;
    let username = fields.get("username").copied()?;
    let uri = fields.get("uri").copied()?;
    let response = fields.get("response").copied()?;
    let qop = fields.get("qop").copied()?;
    let ha1 = md5(&format!("{username}:{realm}:{PASSWORD}"));
    let ha2 = md5(&format!("{method}:{path}"));
    let expected = md5(&format!("{ha1}:{nonce}:{nc}:{cnonce}:auth:{ha2}"));
    (uri == path && response == expected && qop == "auth").then(|| nonce.to_owned())
}

#[derive(Clone, Copy)]
enum PrusaAuthMode {
    /// Standard PrusaLink: every unauthenticated request gets 401 + Digest.
    DigestAll,
    /// Status and job read cleanly without 401; DELETE is challenged once with 401 + Digest.
    ChallengeOnDeleteOnly,
    /// No 401 challenge on any route.
    Open,
}

#[derive(Clone)]
struct PrusaConfig {
    auth: PrusaAuthMode,
    accepted_nonce: &'static str,
    status_action: Action,
    job_action: Action,
    delete_action: Action,
    drop_delete_probe: bool,
}

struct PrusaSim {
    origin: String,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    task: JoinHandle<()>,
}

impl PrusaSim {
    async fn start(cfg: PrusaConfig) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let log = requests.clone();
        let task = tokio::spawn(async move {
            let mut status_gets = 0usize;
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let (log, cfg) = (log.clone(), cfg.clone());
                let Some(req) = read_http_request(&mut socket).await else {
                    continue;
                };
                if req.method == "GET" && req.path == "/api/v1/status" && !req.authorized() {
                    status_gets += 1;
                    if cfg.drop_delete_probe && status_gets >= 3 {
                        log.lock().unwrap().push(req);
                        continue;
                    }
                }
                log.lock().unwrap().push(req.clone());
                tokio::spawn(async move {
                    let needs_auth = match cfg.auth {
                        PrusaAuthMode::DigestAll => true,
                        PrusaAuthMode::ChallengeOnDeleteOnly => req.method == "DELETE",
                        PrusaAuthMode::Open => false,
                    };
                    if needs_auth {
                        let ok_auth = req
                            .headers
                            .get("authorization")
                            .and_then(|h| valid_digest_nonce(h, &req.method, &req.path))
                            .is_some_and(|nonce| nonce == cfg.accepted_nonce);
                        if !ok_auth {
                            let stale = req
                                .headers
                                .get("authorization")
                                .is_some_and(|_| cfg.accepted_nonce != NONCE_1);
                            let challenge = format!(
                                "Digest realm=\"Printer API\", nonce=\"{NONCE_1}\", qop=\"auth\", algorithm=MD5{}",
                                if stale { ", stale=true" } else { "" }
                            );
                            let response = format!(
                                "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: {challenge}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            );
                            let _ = socket.write_all(response.as_bytes()).await;
                            return;
                        }
                    }
                    let action = if req.method == "GET" && req.path == "/api/v1/status" {
                        cfg.status_action
                    } else if req.method == "GET" && req.path == "/api/v1/job" {
                        cfg.job_action
                    } else if req.method == "DELETE" && req.path.starts_with("/api/v1/job/") {
                        cfg.delete_action
                    } else {
                        Action::Respond(404, "{}".into())
                    };
                    match action {
                        Action::Respond(status, body) => {
                            let response = format!(
                                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = socket.write_all(response.as_bytes()).await;
                        }
                        Action::DropSocket => {}
                        Action::Stall(notify) => {
                            notify.notify_one();
                            std::future::pending::<()>().await;
                        }
                    }
                });
            }
        });
        Self {
            origin,
            requests,
            task,
        }
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().unwrap().clone()
    }

    fn deletes(&self) -> Vec<RecordedRequest> {
        self.requests()
            .into_iter()
            .filter(|r| r.method == "DELETE")
            .collect()
    }
}

impl Drop for PrusaSim {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn prusa_driver(origin: &str, password: Option<&str>) -> prusalink::Driver {
    prusalink::Driver::new(guard(), origin, USER, password, None)
}

fn prusa_printing_status() -> Action {
    Action::json(200, json!({"printer": {"state": "PRINTING"}}))
}

fn prusa_printing_job(id: u64, filename: &str, time_printing: u64) -> Action {
    Action::json(
        200,
        json!({
            "id": id,
            "state": "PRINTING",
            "file": {
                "name": "SHORT.BGC",
                "display_name": filename,
                "path": "/usb/SHORT.BGC"
            },
            "time_printing": time_printing
        }),
    )
}

#[tokio::test]
async fn prusalink_cancel_digest_and_open_send_one_delete_and_return_cancelled() {
    for (auth, delete_status) in [
        (PrusaAuthMode::DigestAll, 204),
        (PrusaAuthMode::ChallengeOnDeleteOnly, 200),
        (PrusaAuthMode::Open, 204),
    ] {
        let sim = PrusaSim::start(PrusaConfig {
            auth,
            accepted_nonce: NONCE_1,
            status_action: prusa_printing_status(),
            job_action: prusa_printing_job(42, "bracket.bgcode", 305),
            delete_action: Action::Respond(delete_status, String::new()),
            drop_delete_probe: false,
        })
        .await;
        let outcome = prusa_driver(&sim.origin, Some(PASSWORD))
            .cancel_print(" bracket.bgcode ")
            .await;
        assert_eq!(
            outcome,
            CancelOutcome::Cancelled {
                filename: "bracket.bgcode".into(),
                printed_seconds: Some(305),
            }
        );
        let deletes = sim.deletes();
        match auth {
            PrusaAuthMode::DigestAll => {
                assert_eq!(deletes.len(), 1);
                assert_eq!(deletes[0].path, "/api/v1/job/42");
                assert!(deletes[0].authorized());
                assert!(deletes[0].body.is_empty());
            }
            PrusaAuthMode::ChallengeOnDeleteOnly => {
                assert_eq!(deletes.len(), 2);
                assert!(!deletes[0].authorized());
                assert!(deletes[1].authorized());
                assert_eq!(deletes[1].path, "/api/v1/job/42");
            }
            PrusaAuthMode::Open => {
                assert_eq!(deletes.len(), 1);
                assert!(!deletes[0].authorized());
                assert_eq!(deletes[0].path, "/api/v1/job/42");
            }
        }
    }
}

#[tokio::test]
async fn prusalink_cancel_refuses_idle_changed_and_missing_id_without_delete() {
    // 204 Idle on /api/v1/status -> NotPrinting { Idle }, 0 DELETEs.
    let idle = PrusaSim::start(PrusaConfig {
        auth: PrusaAuthMode::DigestAll,
        accepted_nonce: NONCE_1,
        status_action: Action::Respond(204, String::new()),
        job_action: prusa_printing_job(42, "bracket.bgcode", 10),
        delete_action: Action::Respond(204, String::new()),
        drop_delete_probe: false,
    })
    .await;
    assert_eq!(
        prusa_driver(&idle.origin, Some(PASSWORD))
            .cancel_print("bracket.bgcode")
            .await,
        CancelOutcome::Refused(CancelRefusal::NotPrinting { state: State::Idle })
    );
    assert!(idle.deletes().is_empty());

    // Changed job -> ChangedJob, 0 DELETEs.
    let changed = PrusaSim::start(PrusaConfig {
        auth: PrusaAuthMode::DigestAll,
        accepted_nonce: NONCE_1,
        status_action: prusa_printing_status(),
        job_action: prusa_printing_job(42, "other.bgcode", 10),
        delete_action: Action::Respond(204, String::new()),
        drop_delete_probe: false,
    })
    .await;
    assert_eq!(
        prusa_driver(&changed.origin, Some(PASSWORD))
            .cancel_print("bracket.bgcode")
            .await,
        CancelOutcome::Refused(CancelRefusal::ChangedJob {
            expected: "bracket.bgcode".into(),
            actual: Some("other.bgcode".into()),
        })
    );
    assert!(changed.deletes().is_empty());

    // Missing job id in /api/v1/job -> Rejected, 0 DELETEs.
    let no_id = PrusaSim::start(PrusaConfig {
        auth: PrusaAuthMode::DigestAll,
        accepted_nonce: NONCE_1,
        status_action: prusa_printing_status(),
        job_action: Action::json(
            200,
            json!({"state": "PRINTING", "file": {"display_name": "bracket.bgcode"}}),
        ),
        delete_action: Action::Respond(204, String::new()),
        drop_delete_probe: false,
    })
    .await;
    assert!(matches!(
        prusa_driver(&no_id.origin, Some(PASSWORD))
            .cancel_print("bracket.bgcode")
            .await,
        CancelOutcome::Refused(CancelRefusal::Rejected(_))
    ));
    assert!(no_id.deletes().is_empty());
}

#[tokio::test]
async fn prusalink_cancel_refuses_empty_offline_and_probe_drop_without_delete() {
    // Empty filename: zero network calls.
    let sim = PrusaSim::start(PrusaConfig {
        auth: PrusaAuthMode::DigestAll,
        accepted_nonce: NONCE_1,
        status_action: prusa_printing_status(),
        job_action: prusa_printing_job(42, "bracket.bgcode", 10),
        delete_action: Action::Respond(204, String::new()),
        drop_delete_probe: false,
    })
    .await;
    assert!(matches!(
        prusa_driver(&sim.origin, Some(PASSWORD))
            .cancel_print("   ")
            .await,
        CancelOutcome::Refused(CancelRefusal::Rejected(_))
    ));
    assert!(sim.requests().is_empty());

    // Missing password / auth failure / closed port / bad URL / probe drop before DELETE -> Offline, 0 DELETEs.
    let closed_port = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    for (url, pw) in [
        (sim.origin.as_str(), None),
        (sim.origin.as_str(), Some("wrong-password")),
        (&format!("http://127.0.0.1:{closed_port}"), Some(PASSWORD)),
        ("https://127.0.0.1:8080", Some(PASSWORD)),
    ] {
        assert!(
            matches!(
                prusa_driver(url, pw).cancel_print("bracket.bgcode").await,
                CancelOutcome::Refused(CancelRefusal::Offline(_))
            ),
            "{url}"
        );
    }
    let probe_drop = PrusaSim::start(PrusaConfig {
        auth: PrusaAuthMode::DigestAll,
        accepted_nonce: NONCE_1,
        status_action: prusa_printing_status(),
        job_action: prusa_printing_job(42, "bracket.bgcode", 10),
        delete_action: Action::Respond(204, String::new()),
        drop_delete_probe: true,
    })
    .await;
    assert!(matches!(
        prusa_driver(&probe_drop.origin, Some(PASSWORD))
            .cancel_print("bracket.bgcode")
            .await,
        CancelOutcome::Refused(CancelRefusal::Offline(_))
    ));
    assert!(probe_drop.deletes().is_empty());
}

#[tokio::test]
async fn prusalink_cancel_handles_404_409_and_never_retries_authenticated_delete_on_500_drop_or_401()
 {
    for status in [400, 403, 404, 409, 422] {
        let sim = PrusaSim::start(PrusaConfig {
            auth: PrusaAuthMode::DigestAll,
            accepted_nonce: NONCE_1,
            status_action: prusa_printing_status(),
            job_action: prusa_printing_job(42, "bracket.bgcode", 99),
            delete_action: Action::Respond(status, "no such job".into()),
            drop_delete_probe: false,
        })
        .await;
        assert!(matches!(
            prusa_driver(&sim.origin, Some(PASSWORD))
                .cancel_print("bracket.bgcode")
                .await,
            CancelOutcome::Refused(CancelRefusal::Rejected(_))
        ));
        assert_eq!(sim.deletes().len(), 1);
    }

    // Stale nonce after ChallengeOnDeleteOnly: 1 unauthenticated DELETE + at most 1 authenticated DELETE, never 2 authenticated DELETEs.
    let stale_after_challenge = PrusaSim::start(PrusaConfig {
        auth: PrusaAuthMode::ChallengeOnDeleteOnly,
        accepted_nonce: NONCE_2,
        status_action: prusa_printing_status(),
        job_action: prusa_printing_job(42, "bracket.bgcode", 99),
        delete_action: Action::Respond(204, String::new()),
        drop_delete_probe: false,
    })
    .await;
    assert!(matches!(
        prusa_driver(&stale_after_challenge.origin, Some(PASSWORD))
            .cancel_print("bracket.bgcode")
            .await,
        CancelOutcome::Refused(CancelRefusal::Rejected(_))
    ));
    let auth_deletes: Vec<_> = stale_after_challenge
        .deletes()
        .into_iter()
        .filter(RecordedRequest::authorized)
        .collect();
    assert_eq!(auth_deletes.len(), 1);

    for (name, action) in [
        ("http-500", Action::Respond(500, "boom".into())),
        ("drop-socket", Action::DropSocket),
    ] {
        let sim = PrusaSim::start(PrusaConfig {
            auth: PrusaAuthMode::DigestAll,
            accepted_nonce: NONCE_1,
            status_action: prusa_printing_status(),
            job_action: prusa_printing_job(42, "bracket.bgcode", 77),
            delete_action: action,
            drop_delete_probe: false,
        })
        .await;
        let outcome = prusa_driver(&sim.origin, Some(PASSWORD))
            .cancel_print("bracket.bgcode")
            .await;
        assert!(
            matches!(
                outcome,
                CancelOutcome::Unknown {
                    ref filename,
                    printed_seconds: Some(77),
                    ..
                } if filename == "bracket.bgcode"
            ),
            "{name}: {outcome:?}"
        );
        let deletes = sim.deletes();
        assert_eq!(deletes.len(), 1, "{name}");
        assert!(deletes[0].authorized(), "{name}");
    }
}

#[tokio::test]
async fn prusalink_cancel_timeout_on_delete_is_unknown_and_never_retries() {
    let stalled = Arc::new(Notify::new());
    let sim = PrusaSim::start(PrusaConfig {
        auth: PrusaAuthMode::DigestAll,
        accepted_nonce: NONCE_1,
        status_action: Action::json(200, json!({"printer": {"state": "PAUSED"}})),
        job_action: prusa_printing_job(42, "bracket.bgcode", 88),
        delete_action: Action::Stall(stalled.clone()),
        drop_delete_probe: false,
    })
    .await;
    let driver = prusa_driver(&sim.origin, Some(PASSWORD));
    let task = tokio::spawn(async move { driver.cancel_print("bracket.bgcode").await });
    // Wait for Digest status/job reads and the authenticated DELETE to stall before pausing time.
    tokio::time::timeout(Duration::from_secs(10), stalled.notified())
        .await
        .expect("cancel DELETE did not reach stalled simulator");
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(16)).await;
    let outcome = task.await.unwrap();
    assert!(
        matches!(
            outcome,
            CancelOutcome::Unknown {
                ref filename,
                printed_seconds: Some(88),
                ..
            } if filename == "bracket.bgcode"
        ),
        "{outcome:?}"
    );
    let deletes = sim.deletes();
    assert_eq!(deletes.len(), 1);
    assert!(deletes[0].authorized());
}

#[tokio::test]
async fn bambu_cancel_returns_unsupported_without_network_io() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let config = bambu::Config::from_stored(&json!({
        "host": "127.0.0.1",
        "port": port,
        "serial": "01P00A000000000",
        "access_code": "12345678",
    }))
    .unwrap();
    let driver = bambu::Driver::new(guard(), config);
    for outcome in [
        bambu::cancel_unsupported(),
        driver.cancel_print("plate.3mf"),
    ] {
        assert!(matches!(
            outcome,
            CancelOutcome::Refused(CancelRefusal::Unsupported(ref msg))
                if msg.contains("status-only")
        ));
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(100), listener.accept())
            .await
            .is_err(),
        "bambu cancel must perform zero network I/O"
    );
}
