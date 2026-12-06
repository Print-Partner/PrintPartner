//! GRE-435: replays every `fixtures/integrations/home-assistant` payload
//! through the ported adapter, as Node's `home-assistant.fixtures.test.ts`
//! and `home-assistant.test.ts` do.

use pp_services::home_assistant::{
    HaFailure, HaFuture, HaReply, HaRequest, HaStatus, HomeAssistantConfig, HomeAssistantTransport,
    HostState, MAX_ERROR_RESPONSE_BYTES, MAX_METADATA_RESPONSE_BYTES, get_status, list_devices,
    map_ha_state, normalize_base_url, sanitize_filename, test_connection, upload_file,
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::PathBuf, sync::Mutex};

const BASE: &str = "http://192.168.1.10:8123";
const TOKEN: &str = "synthetic-fixture-token";

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../fixtures/integrations/home-assistant")
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(fixture_dir().join(name)).unwrap()
}

/// Answers each request with the next queued reply and records it.
struct Scripted {
    replies: Mutex<Vec<HaReply>>,
    seen: Mutex<Vec<HaRequest>>,
}

fn scripted(mut replies: Vec<HaReply>) -> Scripted {
    replies.reverse();
    Scripted {
        replies: Mutex::new(replies),
        seen: Mutex::default(),
    }
}

impl Scripted {
    fn seen(&self) -> Vec<HaRequest> {
        self.seen.lock().unwrap().clone()
    }
}

impl HomeAssistantTransport for Scripted {
    fn request(&self, request: HaRequest) -> HaFuture<'_> {
        self.seen.lock().unwrap().push(request);
        let reply = self.replies.lock().unwrap().pop().unwrap();
        Box::pin(async move { reply })
    }
}

fn http(status: u16, body: &[u8]) -> HaReply {
    let body = Some(body.to_vec());
    HaReply::Http { status, body }
}

fn ok(body: Value) -> HaReply {
    http(200, body.to_string().as_bytes())
}

fn failed(kind: HaFailure, detail: &str) -> HaReply {
    let detail = detail.into();
    HaReply::Failed { kind, detail }
}

fn config(entity: Option<&str>) -> HomeAssistantConfig {
    HomeAssistantConfig {
        base_url: Some(BASE.into()),
        token: Some(TOKEN.into()),
        entity_id: entity.map(str::to_owned),
        webhook_id: None,
    }
}

/// Node's expected statuses, as the JSON the status route serves.
fn expected_statuses() -> Value {
    let part = "part.gcode";
    json!({
        "state-complete.json": {"state": "complete", "message": "Complete · part.gcode", "filename": part},
        "state-done.json": {"state": "complete", "message": "Complete · part.gcode", "filename": part},
        "state-empty.json": {"state": "offline", "message": ""},
        "state-error.json": {"state": "error", "message": "error"},
        "state-failure.json": {"state": "error", "message": "failure"},
        "state-finished.json": {"state": "complete", "message": "Complete · part.gcode", "filename": part},
        "state-idle.json": {"state": "idle", "message": "Idle"},
        "state-missing.json": {"state": "offline", "message": "Offline"},
        "state-normalized.json": {"state": "printing", "message": " Printing "},
        "state-paused.json": {"state": "paused", "message": "paused", "progress": 76, "filename": part},
        "state-printing.json": {"state": "printing", "message": "Printing part.gcode", "progress": 42, "filename": part},
        "state-ready.json": {"state": "idle", "message": "Idle"},
        "state-standby.json": {"state": "idle", "message": "Idle"},
        "state-unavailable.json": {"state": "offline", "message": "unavailable"},
        "state-unknown.json": {"state": "offline", "message": "unknown"},
        "state-unrecognized.json": {"state": "unknown", "message": "warming_up"},
    })
}

const CONNECTIONS: [(&str, &str); 2] = [
    ("api-running.json", "Connected"),
    ("api-running-version.json", "Connected (HA 2024.1.0)"),
];
const WEBHOOKS: [&str; 2] = ["webhook-upload.json", "webhook-response.json"];

#[test]
fn ticket_t_60_home_assistant_every_fixture_is_replayed() {
    let on_disk: BTreeSet<String> = std::fs::read_dir(fixture_dir())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".json"))
        .collect();
    assert_eq!(on_disk.len(), 20);
    for name in &on_disk {
        let payload: Value = serde_json::from_slice(&fixture(name)).unwrap();
        assert!(payload.is_object(), "{name}");
    }
    let statuses = expected_statuses();
    let covered: BTreeSet<String> = (statuses.as_object().unwrap().keys().cloned())
        .chain(CONNECTIONS.map(|(name, _)| name.to_owned()))
        .chain(WEBHOOKS.map(str::to_owned))
        .collect();
    assert_eq!(covered, on_disk);
}

#[tokio::test]
async fn ticket_t_60_home_assistant_status_fixtures() {
    for (name, expected) in expected_statuses().as_object().unwrap() {
        let transport = scripted(vec![http(200, &fixture(name))]);
        let actual = get_status(&transport, &config(Some("sensor.printer_state"))).await;
        assert_eq!(&serde_json::to_value(actual).unwrap(), expected, "{name}");
        let [sent] = &transport.seen()[..] else {
            panic!("{name}")
        };
        let url = format!("{BASE}/api/states/sensor.printer_state");
        assert_eq!((&sent.url, sent.bearer.as_deref()), (&url, Some(TOKEN)));
        let limits = (sent.timeout_ms, sent.max_redirects, sent.max_body);
        assert_eq!(limits, (10_000, 5, MAX_METADATA_RESPONSE_BYTES));
        assert!(sent.post.is_none());
    }
}

#[tokio::test]
async fn ticket_t_60_home_assistant_connection_fixtures() {
    for (name, message) in CONNECTIONS {
        let transport = scripted(vec![http(200, &fixture(name))]);
        let actual = test_connection(&transport, &config(None)).await;
        assert_eq!((actual.ok, actual.message.as_str()), (true, message));
        let [sent] = &transport.seen()[..] else {
            panic!("{name}")
        };
        let url = format!("{BASE}/api/");
        assert_eq!((&sent.url, sent.timeout_ms), (&url, 8_000));
    }
}

#[tokio::test]
async fn ticket_t_60_home_assistant_webhook_fixtures() {
    let descriptor: Value = serde_json::from_slice(&fixture("webhook-upload.json")).unwrap();
    let transport = scripted(vec![http(200, &fixture("webhook-response.json"))]);
    let mut cfg = config(None);
    cfg.webhook_id = Some("fixture/id".into());
    let actual = upload_file(&transport, &cfg, b"; fixture gcode\n", "part.gcode").await;
    let expected = json!({"ok": true, "remote_path": "part.gcode", "started": false,
        "message": "Sent part.gcode to Home Assistant webhook"});
    assert_eq!(serde_json::to_value(actual).unwrap(), expected);
    let [sent] = &transport.seen()[..] else {
        panic!()
    };
    let text = |v: &Value| v.as_str().unwrap().to_owned();
    let path = text(&descriptor["path"]).replace("{webhook_id}", "fixture%2Fid");
    assert_eq!(sent.url, format!("{BASE}{path}"));
    assert_eq!(descriptor["method"], "POST");
    assert!(sent.bearer.is_none(), "no Authorization on the webhook");
    let limits = (sent.timeout_ms, sent.max_redirects, sent.max_body);
    assert_eq!(limits, (60_000, 0, MAX_ERROR_RESPONSE_BYTES));
    let (content_type, body) = sent.post.clone().unwrap();
    let prefix = format!("{}; boundary=", text(&descriptor["content_type"]));
    let boundary = content_type.strip_prefix(&prefix).unwrap();
    let fields = &descriptor["fields"];
    let expected = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{}\"\r\nContent-Type: application/octet-stream\r\n\r\n{}\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"filename\"\r\n\r\n{}\r\n--{boundary}--\r\n",
        text(&fields["file"]["filename"]),
        text(&fields["file"]["content"]),
        text(&fields["filename"]),
    );
    assert_eq!(String::from_utf8(body).unwrap(), expected);
}

#[test]
fn ticket_t_60_home_assistant_pure_helpers() {
    let base = normalize_base_url("  http://h:8123/// ");
    assert_eq!(base.as_deref(), Some("http://h:8123"));
    assert_eq!(normalize_base_url("   "), None);
    assert_eq!(sanitize_filename(" a/b\\c.gcode "), "a_b_c.gcode");
    assert_eq!(sanitize_filename("   "), "print.gcode");
    assert_eq!(map_ha_state(Some(" DONE ")), HostState::Complete);
    let cfg = HomeAssistantConfig::from_value(&json!({
        "baseUrl": "http://h", "token": null, "api_key": "k", "entityId": "sensor.x", "webhook_id": 7
    }));
    assert_eq!(cfg.base_url.as_deref(), Some("http://h"));
    let read = (cfg.bearer(), cfg.entity_id.as_deref());
    assert_eq!(read, (Some("k"), Some("sensor.x")));
    assert!(cfg.webhook_id.is_none());
    let redacted = HomeAssistantConfig::from_value(&json!({"token": "****"}));
    assert!(redacted.bearer().is_none());
}

#[tokio::test]
async fn ticket_t_60_home_assistant_connection_edge_cases() {
    let entity = config(Some("sensor.x"));
    let idle = || {
        vec![
            ok(json!({"version": "2024.1.0"})),
            ok(json!({"state": "idle"})),
        ]
    };
    let then = |second| vec![ok(json!({})), second];
    let refused = failed(HaFailure::BeforeRequest, "Could not reach Home Assistant");
    let big = HaReply::Http {
        status: 200,
        body: None,
    };
    let cases = [
        (idle(), true, "Connected (HA 2024.1.0) · sensor.x: idle"),
        (
            vec![http(401, b"")],
            false,
            "Unauthorized — check your Long-Lived Access Token",
        ),
        (
            then(http(404, b"{}")),
            false,
            "Connected but entity 'sensor.x' was not found",
        ),
        (
            then(http(500, b"")),
            true,
            "Connected (entity check returned HTTP 500)",
        ),
        (
            then(refused),
            true,
            "Connected (entity 'sensor.x' unreachable)",
        ),
        (then(ok(json!({}))), true, "Connected · sensor.x: unknown"),
        (vec![big], false, "Home Assistant response is too large"),
    ];
    for (replies, ok, message) in cases {
        let result = test_connection(&scripted(replies), &entity).await;
        assert_eq!((result.ok, result.message.as_str()), (ok, message));
    }
    let encoded = scripted(vec![ok(json!({})), ok(json!({}))]);
    test_connection(&encoded, &config(Some("a b"))).await;
    assert_eq!(encoded.seen()[1].url, format!("{BASE}/api/states/a%20b"));

    let none = scripted(vec![]);
    let mut missing = config(None);
    missing.base_url = Some(" ".into());
    let message = test_connection(&none, &missing).await.message;
    assert_eq!(message, "base_url is required");
    let mut no_token = config(None);
    no_token.token = None;
    let message = test_connection(&none, &no_token).await.message;
    assert_eq!(message, "token (Long-Lived Access Token) is required");
    assert!(none.seen().is_empty());
}

#[tokio::test]
async fn ticket_t_60_home_assistant_status_and_device_edge_cases() {
    let cfg = config(Some("sensor.printer_state"));
    let cfg_ref = &cfg;
    let read = move |reply| async move { get_status(&scripted(vec![reply]), cfg_ref).await };
    let printing = json!({"state": "printing", "attributes": {"progress": "75.8"}});
    let printing = read(ok(printing)).await;
    let read_back = (printing.state, printing.progress, printing.message.as_str());
    assert_eq!(read_back, (HostState::Printing, Some(76), "printing"));
    let clamped = json!({"state": "paused", "attributes": {"progress": 140.2, "filename": " "}});
    let clamped = read(ok(clamped)).await;
    assert_eq!((clamped.progress, clamped.filename), (Some(100), None));
    let missing = "Entity 'sensor.printer_state' not found in Home Assistant";
    assert_eq!(read(http(404, b"")).await, HaStatus::offline(missing));
    let refused = "Could not reach Home Assistant";
    let status = read(failed(HaFailure::BeforeRequest, refused)).await;
    assert_eq!(status, HaStatus::offline(refused));

    let none = scripted(vec![]);
    let message = get_status(&none, &config(None)).await.message;
    assert_eq!(message, "entity_id is required");
    let mut redacted = cfg.clone();
    redacted.token = Some("****".into());
    let message = get_status(&none, &redacted).await.message;
    assert_eq!(message, "token is required");
    assert!(list_devices(&none, &config(None)).await.is_empty());
    assert!(none.seen().is_empty());

    let idle = scripted(vec![ok(json!({"state": "idle", "attributes": {}}))]);
    let devices = serde_json::to_value(list_devices(&idle, &cfg).await).unwrap();
    let expected = json!([{"id": "sensor.printer_state", "name": "Home Assistant · sensor.printer_state",
        "type": "home_assistant", "status": "idle"}]);
    assert_eq!(devices, expected);
}

#[tokio::test]
async fn ticket_t_60_home_assistant_upload_edge_cases() {
    let mut cfg = config(None);
    let result = upload_file(&scripted(vec![]), &cfg, b"; gcode", "part.gcode").await;
    assert!(!result.ok && result.message.contains("webhook_id"));
    cfg.webhook_id = Some(" print_received ".into());

    let failing = scripted(vec![http(500, b"Internal Server Error")]);
    let message = upload_file(&failing, &cfg, b"; gcode", "part.gcode").await;
    let message = message.message;
    assert_eq!(
        message,
        "HA webhook returned HTTP 500: Internal Server Error"
    );
    let url = failing.seen()[0].url.clone();
    assert_eq!(url, format!("{BASE}/api/webhook/print_received"));

    // A timeout after the POST went out is not retried and says so.
    let timed_out = failed(HaFailure::Uncertain, "Home Assistant request timed out");
    let uncertain = scripted(vec![timed_out]);
    let result = upload_file(&uncertain, &cfg, b"x", "a/b.gcode").await;
    assert!(!result.ok && result.message.contains("may have received a_b.gcode"));
    assert!(!result.message.contains("print_received"));
    assert_eq!(uncertain.seen().len(), 1);
}
