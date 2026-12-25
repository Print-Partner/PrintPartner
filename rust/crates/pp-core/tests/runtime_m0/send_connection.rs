//! GRE-2554: a print confirmed for a printer goes to the host that printer
//! had then, or nowhere. Two loopback Moonraker simulators stand for two
//! machines, and the printer's connection is edited from one to the other
//! through the route Settings uses.
use super::{QUEUE, UPLOAD, add, create_build, sends, settled};
use crate::watcher_proof::{
    proof_data, run_in_child, seed_settings, shut_down, signed_in, start_rust_only,
};
use axum::http::StatusCode;
use pp_storage::send_queue::writes::MISSING_ARTIFACT;
use pp_testkit::moonraker::RoutedPrinter;
use serde_json::{Value, json};

const PRINTERS: &str = "/api/v2/printers";
const INTEGRATIONS: &str = "/api/v2/integrations";
const START: &str = "/printer/print/start?filename=plate.gcode";

#[tokio::test]
async fn gre_2554_a_confirmed_start_follows_no_edited_connection() {
    let data = crate::temporary("send-connection");
    run_in_child("send_queue::connection::proof_in_child", &data).await;
    let _ = std::fs::remove_dir_all(data);
}

/// The page: a signed-in session against the core at `origin`.
struct Page {
    origin: String,
    cookie: String,
}

impl Page {
    async fn call(&self, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let cookie = Some(self.cookie.as_str());
        let (status, _, body) =
            crate::request(&self.origin, path, method, cookie, None, None, body).await;
        (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }

    async fn ok(&self, method: &str, path: &str, body: Option<Value>) -> Value {
        let (status, answer) = self.call(method, path, body).await;
        assert_eq!(status, StatusCode::OK, "{method} {path}: {answer}");
        answer
    }

    /// The host the page has for its one printer: its `integration.connection`.
    async fn shown(&self) -> Value {
        let farm = self.ok("GET", PRINTERS, None).await;
        let connection = farm["printers"][0]["integration"]["connection"].clone();
        assert!(connection.is_string(), "{farm}");
        connection
    }

    async fn settled(&self, id: &str) -> Value {
        settled(&self.origin, &self.cookie, id).await
    }
}

#[tokio::test]
#[ignore = "runs in an isolated subprocess with explicit environment"]
async fn proof_in_child() {
    let machine = || {
        let accepted = |path: &str, status| (path.to_owned(), status, b"{}".to_vec());
        RoutedPrinter::start(vec![accepted(UPLOAD, 201), accepted(START, 200)]).unwrap()
    };
    let (first, second) = (machine(), machine());
    let received = || [&first, &second].map(|machine| sends(machine.request_lines()).len());
    let data = proof_data();
    seed_settings(&data, &[("feature_toggles", json!({"farm": true}))]);
    let (runtime, origin, desktop) = start_rust_only(&data).await;
    let cookie = signed_in(&origin, &desktop, 1).await;
    let build = create_build(&origin, &cookie).await;
    let page = Page { origin, cookie };

    let host = json!({"kind": "moonraker", "name": "Voron", "base_url": first.url()});
    let host = page.ok("POST", INTEGRATIONS, Some(host)).await;
    let printer = json!({"name": "Voron", "model": "voron-2.4-350", "bed_width_mm": 350,
        "bed_depth_mm": 350, "bed_height_mm": 340, "integration_id": host["id"]});
    let printer = page.ok("POST", PRINTERS, Some(printer)).await;
    let printer = printer["id"].as_str().unwrap();
    let settings = format!("{INTEGRATIONS}/{}", host["id"].as_str().unwrap());
    let edit = |change: Value| page.ok("PATCH", &settings, Some(change));
    let queued = async || {
        let item = add(&page.origin, &page.cookie, printer, build, true).await;
        item["id"].as_str().unwrap().to_owned()
    };
    let start = async |id: &str, connection: &Value| {
        let body = json!({"printer_id": printer, "connection": connection});
        page.call("POST", &format!("{QUEUE}/{id}/dispatch"), Some(body))
            .await
    };

    // The start is confirmed on the first machine, and the printer's
    // connection is the second one's before the page sends it.
    let id = queued().await;
    let confirmed = page.shown().await;
    edit(json!({"base_url": second.url()})).await;
    let (status, refused) = start(&id, &confirmed).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["code"], "send_connection_changed", "{refused}");
    let detail = refused["detail"].as_str().unwrap();
    assert!(detail.contains("connection changed"), "{detail}");
    let queue = page.ok("GET", QUEUE, None).await;
    let item = &queue["items"][0];
    assert_eq!(
        json!([
            item["id"],
            item["state"],
            item["upload_job_id"],
            item["error"]
        ]),
        json!([id, "queued", null, null])
    );
    assert_eq!(received(), [0, 0]);

    // Asked again, the page has the second machine and the print starts there.
    // A new name is still the same host.
    let confirmed = page.shown().await;
    edit(json!({"name": "Voron 2.4"})).await;
    let (status, sent) = start(&id, &confirmed).await;
    assert_eq!(status, StatusCode::OK, "{sent}");
    assert_eq!(page.settled(&id).await["state"], "done");
    assert_eq!(received(), [0, 2]);

    // Nobody confirmed this file for a machine, so it goes to the address the
    // printer has when it is sent.
    let id = queued().await;
    edit(json!({"base_url": first.url()})).await;
    let drained = page
        .ok("POST", &format!("{QUEUE}/drain"), Some(json!({})))
        .await;
    assert_eq!(drained["results"][0]["item_id"], id.as_str(), "{drained}");
    assert_eq!(page.settled(&id).await["state"], "done");
    assert_eq!(received(), [2, 2]);

    // GRE-2586: losing the staged file must not let a stale confirmation
    // change the queue. Try the same item again on the current connection.
    let id = queued().await;
    let confirmed = page.shown().await;
    edit(json!({"base_url": second.url()})).await;
    std::fs::rename(data.join("exports/printer-uploads"), data.join("aside")).unwrap();
    let before = page.settled(&id).await;
    assert_eq!(before["state"], "queued");
    let (status, refused) = start(&id, &confirmed).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["code"], "send_connection_changed", "{refused}");
    assert_eq!(page.settled(&id).await, before);
    assert_eq!(received(), [2, 2]);

    let (status, refused) = start(&id, &page.shown().await).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["detail"], MISSING_ARTIFACT);
    let failed = page.settled(&id).await;
    assert_eq!(failed["state"], "error");
    assert_eq!(failed["error"], MISSING_ARTIFACT);
    assert_eq!(failed["outcome_unknown"], false);
    assert_eq!(failed.get("upload_job_id"), Some(&Value::Null));
    assert_eq!(received(), [2, 2]);
    shut_down(runtime).await;
}
