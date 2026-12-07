//! GRE-435: Home Assistant reads against live loopback servers. No print is sent.
use super::*;
use axum::{
    Router,
    extract::Request,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use pp_api::printer_status::StatusLookup;
use pp_services::home_assistant::{
    HaFailure, HaReply, HaRequest, HomeAssistantTransport, MAX_ERROR_RESPONSE_BYTES as ERR_MAX,
    MAX_METADATA_RESPONSE_BYTES as META_MAX,
};
use pp_storage::{Limits, WriterOwner};
use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
};

const TOKEN: &str = "SENTINEL_HA_TOKEN";
const HOOK: &str = "SENTINEL_HA_HOOK";

/// `(method, path, Authorization)` of every request a server saw.
type Seen = Arc<Mutex<Vec<(String, String, Option<String>)>>>;

fn seen(log: &Seen) -> Vec<(String, String, Option<String>)> {
    log.lock().unwrap().drain(..).collect()
}

fn hit(method: &str, path: &str, auth: Option<&str>) -> (String, String, Option<String>) {
    (method.into(), path.into(), auth.map(str::to_owned))
}

/// Serves `answer(path)` on a loopback port and records each request.
async fn serve(answer: fn(&str) -> Response) -> (SocketAddr, Seen) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let log: Seen = Arc::default();
    let record = log.clone();
    let app = Router::new().fallback(move |request: Request| {
        let record = record.clone();
        async move {
            let auth = request.headers().get(header::AUTHORIZATION);
            let auth = auth.map(|v| v.to_str().unwrap().to_owned());
            let path = request.uri().path().to_owned();
            let method = request.method().to_string();
            record.lock().unwrap().push((method, path.clone(), auth));
            if path.starts_with("/slow") {
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
            answer(&path)
        }
    });
    tokio::spawn(async move { axum::serve(listener, app).await });
    (addr, log)
}

macro_rules! fixture {
    ($name:literal) => {
        include_bytes!(concat!(
            "../../../../../../fixtures/integrations/home-assistant/",
            $name
        ))
        .into_response()
    };
}

fn ha_server(path: &str) -> Response {
    match path {
        "/api/" => fixture!("api-running-version.json"),
        "/api/states/sensor.printer_state" => fixture!("state-printing.json"),
        "/api/states/sensor.broken" => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

fn redirect(location: String) -> Response {
    (StatusCode::FOUND, [(header::LOCATION, location)]).into_response()
}

fn redirecting(path: &str) -> Response {
    if let Some(n) = path.strip_prefix("/loop/") {
        return redirect(format!("/loop/{}", n.parse::<u32>().unwrap() + 1));
    }
    match path {
        "/same" => redirect("/api/".into()),
        "/big" => vec![b'x'; META_MAX + 1].into_response(),
        "/api/webhook/fails" => (StatusCode::BAD_GATEWAY, vec![b'e'; ERR_MAX + 1]).into_response(),
        _ => r#"{"message":"API running."}"#.into_response(),
    }
}

fn get(url: String) -> HaRequest {
    HaRequest {
        url,
        bearer: Some(TOKEN.into()),
        post: None,
        timeout_ms: 5_000,
        max_redirects: 5,
        max_body: META_MAX,
    }
}

fn post(url: String) -> HaRequest {
    let body = b"--x--\r\n".to_vec();
    HaRequest {
        bearer: None,
        post: Some(("multipart/form-data; boundary=x".into(), body)),
        timeout_ms: 300,
        max_redirects: 0,
        max_body: ERR_MAX,
        ..get(url)
    }
}

fn config(addr: SocketAddr, webhook: &str) -> HomeAssistantConfig {
    HomeAssistantConfig::from_value(
        &json!({"base_url": format!("http://{addr}"), "token": TOKEN, "webhook_id": webhook}),
    )
}

fn uncertain(detail: &str) -> HaReply {
    let (kind, detail) = (HaFailure::Uncertain, detail.into());
    HaReply::Failed { kind, detail }
}

/// The failure kind, or `None` for an HTTP reply.
fn failure(reply: &HaReply) -> Option<HaFailure> {
    let HaReply::Failed { kind, .. } = reply else {
        return None;
    };
    Some(*kind)
}

#[tokio::test(flavor = "multi_thread")]
async fn ticket_t_60_home_assistant_routes_read_a_live_server() {
    let root = pp_testkit::private_temp_dir(None).unwrap();
    let (owner, _) = WriterOwner::open(root.path(), Limits::default()).unwrap();
    let settings = owner.client();
    let (addr, log) = serve(ha_server).await;
    let row = |id: &str, entity: &str, enabled: bool| {
        json!({"id": id, "type": "home_assistant", "name": "HA", "config": {
            "base_url": format!("http://{addr}/"), "token": TOKEN, "entity_id": entity,
            "webhook_id": HOOK, "enabled": enabled,
        }})
    };
    let integrations = json!([
        row("ha-1", "sensor.printer_state", true),
        row("ha-off", "sensor.printer_state", false),
        row("ha-broken", "sensor.broken", true),
        {"id": "ha-down", "type": "home_assistant", "config": {
            "base_url": "http://127.0.0.1:9", "token": TOKEN, "entity_id": "sensor.x"}},
        {"id": "moon", "type": "moonraker", "config": {"base_url": "http://127.0.0.1:9"}},
    ]);
    let db = rusqlite::Connection::open(root.path().join("print-partner.db")).unwrap();
    let seed = |tenant: &str, key: &str, value: Value| {
        let sql = "INSERT OR REPLACE INTO app_settings (tenant_id, key, value) VALUES (?1, ?2, ?3)";
        db.execute(sql, [tenant, key, &value.to_string()]).unwrap();
    };
    let fleet = json!([{"id": "p1", "integration_id": "ha-1"}]);
    // Another tenant's row is never read.
    let other = json!([row("ha-other", "sensor.printer_state", true)]);
    for (tenant, key, value) in [
        ("default", "integrations", integrations),
        ("default", "printer.fleet", fleet),
        ("other", "integrations", other),
    ] {
        seed(tenant, key, value);
    }

    let ha = CheckedHaTransport::new().unwrap();
    let hosts = StoredPrinterHosts::new(settings.clone(), HostReads::new().unwrap(), ha.clone());
    let lookup = |id: &str| home_assistant::lookup(&settings, &ha, id.into());

    let tested = hosts.test("ha-1".into()).await;
    let message = "Connected (HA 2024.1.0) · sensor.printer_state: printing";
    let ok = json!({"ok": true, "message": message});
    assert_eq!(tested, HostAnswer::Ok(ok));
    let devices = hosts.devices("ha-1".into()).await;
    let device = json!({"id": "sensor.printer_state", "type": "home_assistant",
        "name": "Home Assistant · sensor.printer_state", "status": "printing"});
    assert_eq!(devices, HostAnswer::Ok(json!({ "devices": [device] })));
    let capabilities = hosts.capabilities("p1".into()).await;
    let status_only = (false, false, true);
    let HostAnswer::Ok(found) = capabilities else {
        panic!("{capabilities:?}")
    };
    assert_eq!((found.files, found.cameras, found.status), status_only);
    let files = hosts.files("p1".into(), String::new()).await;
    assert_eq!(files, HostAnswer::Unsupported);
    assert_eq!(hosts.devices("moon".into()).await, HostAnswer::Unsupported);

    let status = lookup("ha-1").await;
    let printing = json!({"state": "printing", "progress": 42,
        "filename": "part.gcode", "message": "Printing part.gcode"});
    assert_eq!(status, StatusLookup::Status(printing));
    let offline = |message: &str| json!({"state": "offline", "message": message});
    let others = [
        ("ha-off", "Integration disabled"),
        ("ha-broken", "Home Assistant returned HTTP 500"),
        ("ha-down", "Could not reach Home Assistant"),
    ];
    let mut answers = vec![format!("{tested:?}{devices:?}{status:?}")];
    for (id, message) in others {
        let answer = lookup(id).await;
        assert_eq!(answer, StatusLookup::Status(offline(message)), "{id}");
        answers.push(format!("{answer:?}"));
    }
    assert_eq!(lookup("moon").await, StatusLookup::NotWatched);
    for missing in ["nope", "ha-other"] {
        assert_eq!(hosts.test(missing.into()).await, HostAnswer::NotFound);
        assert_eq!(hosts.devices(missing.into()).await, HostAnswer::NotFound);
        assert_eq!(lookup(missing).await, StatusLookup::NotWatched, "{missing}");
    }
    let answers = answers.concat();
    assert!(
        !answers.contains(TOKEN) && !answers.contains(HOOK),
        "{answers}"
    );
    let bearer = format!("Bearer {TOKEN}");
    let requests = seen(&log);
    assert!(
        requests
            .iter()
            .all(|(m, _, a)| m == "GET" && a.as_ref() == Some(&bearer))
    );
    owner.shutdown().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn ticket_t_60_home_assistant_redirects_and_caps() {
    let ha = CheckedHaTransport::new().unwrap();
    let (a, log_a) = serve(redirecting).await;
    let (b, log_b) = serve(redirecting).await;
    let bearer = format!("Bearer {TOKEN}");
    let bearer = Some(bearer.as_str());

    // A same-origin hop keeps the token; a cross-origin hop (another port) loses it.
    let _ = ha.request(get(format!("http://{a}/same"))).await;
    let hops = [hit("GET", "/same", bearer), hit("GET", "/api/", bearer)];
    assert_eq!(seen(&log_a), hops);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hop = listener.local_addr().unwrap();
    let to_b = Router::new().fallback(move || async move { redirect(format!("http://{b}/api/")) });
    tokio::spawn(async move { axum::serve(listener, to_b).await });
    let reply = ha.request(get(format!("http://{hop}/api/"))).await;
    assert!(matches!(reply, HaReply::Http { status: 200, .. }));
    assert_eq!(seen(&log_b), [hit("GET", "/api/", None)]);

    // Five hops are followed; the sixth redirect is refused.
    let looped = ha.request(get(format!("http://{a}/loop/0"))).await;
    assert_eq!(looped, uncertain("Too many Home Assistant redirects"));
    assert_eq!(seen(&log_a).len(), 6);

    // A metadata body past 1 MiB is not kept.
    let big = ha.request(get(format!("http://{a}/big"))).await;
    assert!(matches!(
        big,
        HaReply::Http {
            status: 200,
            body: None
        }
    ));
    seen(&log_a);

    // A webhook error body past 64 KiB is left out of the message, and no
    // webhook POST carries an Authorization header.
    let failed = ha::upload_file(&ha, &config(a, "fails"), b"G28\n", "p.gcode").await;
    assert_eq!(failed.message, "HA webhook returned HTTP 502");
    let sent = ha::upload_file(&ha, &config(a, HOOK), b"G28\n", "p.gcode").await;
    assert!(sent.ok && sent.started == Some(false), "{sent:?}");
    let hook = format!("/api/webhook/{HOOK}");
    let posts = [
        hit("POST", "/api/webhook/fails", None),
        hit("POST", &hook, None),
    ];
    assert_eq!(seen(&log_a), posts);
}

#[tokio::test(flavor = "multi_thread")]
async fn ticket_t_60_home_assistant_uncertain_post_is_never_retried() {
    let ha = CheckedHaTransport::new().unwrap();
    let (slow, log) = serve(redirecting).await;
    let timed_out = ha.request(post(format!("http://{slow}/slow"))).await;
    assert_eq!(timed_out, uncertain("Home Assistant request timed out"));

    // A peer that reads the POST and hangs up without answering.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dropper = listener.local_addr().unwrap();
    let accepted = Arc::new(Mutex::new(0));
    let count = accepted.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            *count.lock().unwrap() += 1;
            let mut buf = [0u8; 4096];
            let _ = tokio::io::AsyncReadExt::read(&mut socket, &mut buf).await;
        }
    });
    let dropped = ha.request(post(format!("http://{dropper}/x"))).await;
    assert_eq!(failure(&dropped), Some(HaFailure::Uncertain));
    let upload = ha::upload_file(&ha, &config(dropper, HOOK), b"G28\n", "part.gcode").await;
    let message = upload.message;
    assert!(!upload.ok && !message.contains(HOOK));
    assert!(
        message.contains("may have received part.gcode"),
        "{message}"
    );

    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(seen(&log).len(), 1, "the timed-out POST was sent once");
    assert_eq!(*accepted.lock().unwrap(), 2, "each dropped POST sent once");

    // A refused address is refused before anything is sent.
    let refused = ha.request(post("http://169.254.169.254/x".into())).await;
    assert_eq!(failure(&refused), Some(HaFailure::BeforeRequest));
}
