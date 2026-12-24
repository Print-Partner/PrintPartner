//! GRE-365, GRE-1215 and GRE-1227 through the mounted Rust routes: Add to
//! queue, Send now, Send ready, Reconcile and Remove on a disposable copy of a real SQLite fixture.
//! The printer checks are a fake, so no request reaches a printer; the send
//! worker's own tests cover the uploads.
use axum::{Router, http::StatusCode};
use loopback::ORIGIN;
use pp_api::{
    accepted::{AcceptedHttpConfig, InventoryReader},
    checkoff::checkoff_router,
    send_queue::{Prepared, Restaged, SendTargets, send_queue_router},
};
use pp_storage::{
    Limits, WriterOwner,
    auth::{AuthPolicy, FirstUserTenant, RegistrationPolicy, SessionTenantPolicy},
    printer_hosts::HostIdentity,
    read_model::stock::{Inventory, InventorySpool, SpoolmanIntegration},
    send_queue::{
        INTERRUPTED_ERROR,
        writes::{NOT_PRINTED, reflow::Availability},
    },
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    pin::Pin,
    sync::{Arc, Mutex},
};

#[path = "support/loopback.rs"]
mod loopback;
#[path = "support/multipart.rs"]
mod multipart;

const DATABASE: &[u8] =
    include_bytes!("../../pp-storage/tests/fixtures/required-units/unchanged.db");
const POLICY: AuthPolicy = AuthPolicy {
    registration: RegistrationPolicy::FirstAccountOnly,
    first_user: FirstUserTenant::NewUser,
    session_tenant: SessionTenantPolicy::SingleAccountDefault,
};

/// Called with the item id.
type OnPrepare = Box<dyn FnOnce(&str) + Send>;

/// Printer checks that answer from fixed state and record removals.
#[derive(Default)]
struct Targets {
    /// Printers that are not idle.
    busy: Vec<&'static str>,
    /// Printers that started printing after the fixture was made.
    started: Mutex<Vec<&'static str>>,
    /// Items whose staged file is gone.
    missing: Vec<&'static str>,
    /// Items whose staged file is over the send limit.
    oversized: Vec<&'static str>,
    /// Removed items' ids, and refused additions' staged paths.
    discarded: Mutex<Vec<String>>,
    /// Files staged for added items, by name.
    staged: Mutex<Vec<(String, Vec<u8>)>>,
    /// Wakes sent to the worker.
    dispatches: Mutex<usize>,
    /// Runs once when the next file is staged: after Add read its units,
    /// before its write.
    on_stage: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Runs once, with the item's id, when a send next checks its printer:
    /// after the send read the item, before it claims it.
    on_prepare: Mutex<Option<OnPrepare>>,
}

impl SendTargets for Targets {
    fn prepare(&self, item: &Value, idle: bool, confirmed: Option<&HostIdentity>) -> Prepared {
        let id = item["id"].as_str().unwrap();
        let printer = item["printer_id"].as_str().unwrap();
        if let Some(hook) = self.on_prepare.lock().unwrap().take() {
            hook(id);
        }
        if self.missing.contains(&id) {
            return Prepared::Missing;
        }
        let host = HostIdentity::new("moonraker", printer, "http://127.0.0.1:1");
        if confirmed.is_some_and(|confirmed| *confirmed != host) {
            return Prepared::ConnectionChanged;
        }
        if idle && self.busy.contains(&printer) {
            return Prepared::Refused {
                status: StatusCode::CONFLICT,
                detail: "Printer is printing — wait for Idle or force dispatch".into(),
            };
        }
        Prepared::Ready {
            host_name: format!("{printer} host"),
            host,
        }
    }

    fn host(&self, printer_id: &str) -> Result<String, (StatusCode, String)> {
        match printer_id {
            "p-bambu" => Err((
                StatusCode::BAD_REQUEST,
                "Queue is not supported for bambu".into(),
            )),
            "p-none" => Err((StatusCode::NOT_FOUND, "Fleet printer not found".into())),
            printer => Ok(format!("{printer} host")),
        }
    }

    fn stage(&self, name: &str, file: &[u8]) -> std::io::Result<String> {
        if let Some(hook) = self.on_stage.lock().unwrap().take() {
            hook();
        }
        let mut staged = self.staged.lock().unwrap();
        staged.push((name.to_owned(), file.to_vec()));
        Ok(format!(
            "/data/exports/printer-uploads/{}/{name}",
            staged.len()
        ))
    }

    fn dispatched(&self) {
        *self.dispatches.lock().unwrap() += 1;
    }

    fn restage(&self, item: &Value) -> std::io::Result<Restaged> {
        let id = item["id"].as_str().unwrap();
        if self.missing.contains(&id) {
            return Ok(Restaged::Missing);
        }
        if self.oversized.contains(&id) {
            return Ok(Restaged::Refused {
                status: StatusCode::BAD_REQUEST,
                detail: "Print file exceeds the 64 MiB upload limit".into(),
            });
        }
        self.stage(item["filename"].as_str().unwrap(), b"copy")
            .map(Restaged::Copied)
    }

    fn availability(&self, printer_id: &str) -> Availability {
        match printer_id {
            id if self.busy.contains(&id) => Availability::Busy,
            id if self.started.lock().unwrap().contains(&id) => Availability::Busy,
            id if id.starts_with("off") => Availability::Offline,
            _ => Availability::Idle,
        }
    }

    fn discard(&self, item: &Value) {
        let id = item.get("id").unwrap_or(&item["artifact_path"]);
        self.discarded
            .lock()
            .unwrap()
            .push(id.as_str().unwrap().to_owned());
    }
}

struct Queue {
    root: PathBuf,
    _owner: WriterOwner,
    router: Router,
    targets: Arc<Targets>,
}

impl Queue {
    /// The fixture with items `(id, printer, state, error)`, mounted.
    fn open(targets: Targets, items: &[(&str, &str, &str, Option<&str>)]) -> Self {
        let root = tempfile::tempdir().unwrap().keep();
        std::fs::write(root.join("print-partner.db"), DATABASE).unwrap();
        // The Accepted Plan's Source snapshot, so the Plan reads as ready.
        std::fs::create_dir_all(root.join("repos/1/revisions/fixture")).unwrap();
        let owner = WriterOwner::open(&root, Limits::default()).unwrap().0;
        let sql = rusqlite::Connection::open(root.join("print-partner.db")).unwrap();
        sql.execute(
            "INSERT OR REPLACE INTO app_settings(tenant_id,key,value) VALUES('default','feature_toggles','{\"farm\":true}')",
            [],
        )
        .unwrap();
        for (position, (id, printer, state, error)) in items.iter().enumerate() {
            sql.execute(
                "INSERT INTO printer_send_queue(tenant_id,position,id,filename,artifact_path,printer_id,profile_id,match,wait_for_idle,start,state,checkoff_units,upload_job_id,error,host_name,created_at,updated_at)
                 VALUES('default',?1,?2,'a.gcode',?3,?4,NULL,'pinned',1,0,?5,NULL,NULL,?6,NULL,'2026-11-06T00:00:00.000Z','2026-11-06T00:00:00.000Z')",
                rusqlite::params![
                    position as i64,
                    id,
                    format!("/data/exports/printer-uploads/{id}/a.gcode"),
                    printer,
                    state,
                    error
                ],
            )
            .unwrap();
        }
        let targets = Arc::new(targets);
        let config = AcceptedHttpConfig::new(ORIGIN, "default").unwrap();
        let discarding = Arc::clone(&targets);
        let router = send_queue_router(
            config.clone(),
            owner.send_queue(POLICY).unwrap(),
            owner.accepted_reads_with_policy(POLICY).unwrap(),
            Arc::clone(&targets) as Arc<dyn SendTargets>,
        )
        .merge(checkoff_router(
            config,
            owner.checkoff_progress_with_policy(POLICY).unwrap(),
            Arc::new(move |item| discarding.discard(item)),
        ));
        Self {
            root,
            _owner: owner,
            router,
            targets,
        }
    }

    async fn send(&self, method: &str, path: &str, body: &str) -> (StatusCode, Value) {
        let cookie = Some("pp_session=required-unit-fixture-secret");
        loopback::send(&self.router, method, path, Some(body), cookie).await
    }

    /// Send now, naming the printer the item is on.
    async fn send_now(&self, id: &str, force: bool) -> (StatusCode, Value) {
        let printer = rusqlite::Connection::open(self.root.join("print-partner.db"))
            .unwrap()
            .query_row(
                "SELECT printer_id FROM printer_send_queue WHERE id=?1",
                [id],
                |row| row.get::<_, String>(0),
            )
            .unwrap_or_else(|_| "p-a".into());
        let path = format!("/api/v2/printer-send-queue/{id}/dispatch");
        let body = json!({"printer_id": printer, "force": force}).to_string();
        self.send("POST", &path, &body).await
    }

    async fn add(&self, parts: &[Part<'_>]) -> (StatusCode, Value) {
        self.post_form("/api/v2/printer-send-queue", parts).await
    }

    async fn post_form(&self, path: &str, parts: &[Part<'_>]) -> (StatusCode, Value) {
        let (content_type, body) = multipart::multipart(parts);
        let cookie = Some("pp_session=required-unit-fixture-secret");
        loopback::send_as(
            &self.router,
            "POST",
            path,
            Some(&content_type),
            body,
            cookie,
        )
        .await
    }

    /// Replaces the stored `feature_toggles` text.
    #[track_caller]
    fn store_toggles(&self, value: &str) {
        rusqlite::Connection::open(self.root.join("print-partner.db"))
            .unwrap()
            .execute(
                "UPDATE app_settings SET value=?1 WHERE tenant_id='default' AND key='feature_toggles'",
                [value],
            )
            .unwrap();
    }

    /// The number of queue items and of durable jobs.
    fn counts(&self) -> (i64, i64) {
        let sql = rusqlite::Connection::open(self.root.join("print-partner.db")).unwrap();
        let count = |table: &str| {
            sql.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap()
        };
        (count("printer_send_queue"), count("durable_jobs"))
    }

    /// The item's stored artifact path, host name, match and Checkoff units.
    fn stored(&self, id: &str) -> [String; 4] {
        rusqlite::Connection::open(self.root.join("print-partner.db"))
            .unwrap()
            .query_row(
                "SELECT artifact_path,host_name,match,coalesce(checkoff_units,'') FROM printer_send_queue WHERE id=?1",
                [id],
                |row| Ok([row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?]),
            )
            .unwrap()
    }

    /// The item's state and error, and its upload job's state.
    fn item(&self, id: &str) -> (String, Option<String>, Option<String>) {
        rusqlite::Connection::open(self.root.join("print-partner.db"))
            .unwrap()
            .query_row(
                "SELECT q.state,q.error,j.state FROM printer_send_queue q LEFT JOIN durable_jobs j ON j.id=q.upload_job_id WHERE q.id=?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap()
    }
}

impl Drop for Queue {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn detail(body: &Value) -> &str {
    body["detail"].as_str().unwrap_or_default()
}

#[tokio::test]
async fn ticket_t_26_send_queue_routes_need_a_session() {
    let queue = Queue::open(Targets::default(), &[("q1", "p-a", "queued", None)]);
    let (status, _) = loopback::send(
        &queue.router,
        "POST",
        "/api/v2/printer-send-queue/q1/dispatch",
        Some(r#"{"printer_id":"p-a"}"#),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(queue.item("q1"), ("queued".into(), None, None));
}

#[tokio::test]
async fn ticket_t_26_send_now_enqueues_one_upload_and_waits_for_an_idle_printer() {
    let targets = Targets {
        busy: vec!["p-b"],
        missing: vec!["gone"],
        ..Targets::default()
    };
    let queue = Queue::open(
        targets,
        &[
            ("q1", "p-a", "queued", None),
            ("busy", "p-b", "queued", None),
            ("gone", "p-c", "queued", None),
        ],
    );
    let (status, body) = queue.send_now("q1", false).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["item"]["state"], "sending");
    assert_eq!(body["item"]["upload_job_id"], body["job_id"]);
    assert_eq!(body["item"]["outcome_unknown"], false);
    assert!(body["job_id"].is_string());
    assert_eq!(queue.stored("q1")[1], "p-a host");
    assert_eq!(
        queue.item("q1"),
        ("sending".into(), None, Some("queued".into()))
    );
    assert_eq!(*queue.targets.dispatches.lock().unwrap(), 1);
    let (status, body) = queue.send_now("q1", false).await;
    assert_eq!(
        (status, detail(&body)),
        (StatusCode::CONFLICT, "Item is not dispatchable")
    );

    let (status, body) = queue.send_now("busy", false).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(detail(&body).starts_with("Printer is printing"), "{body}");
    assert_eq!(queue.item("busy"), ("queued".into(), None, None));
    let (status, _) = queue.send_now("busy", true).await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = queue.send_now("gone", false).await;
    assert_eq!(
        (status, detail(&body)),
        (StatusCode::CONFLICT, "Artifact file missing on disk")
    );
    assert_eq!(
        queue.item("gone"),
        (
            "error".into(),
            Some("Artifact file missing on disk".into()),
            None
        )
    );

    let (status, body) = queue.send_now("nope", false).await;
    assert_eq!(
        (status, detail(&body)),
        (StatusCode::NOT_FOUND, "Queue item not found")
    );
    let (status, _) = queue
        .send("POST", "/api/v2/printer-send-queue/q1/dispatch", "[]")
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn ticket_t_26_send_ready_sends_one_item_per_idle_printer() {
    let targets = Targets {
        busy: vec!["p-c"],
        ..Targets::default()
    };
    let queue = Queue::open(
        targets,
        &[
            ("a1", "p-a", "queued", None),
            ("a2", "p-a", "queued", None),
            ("b1", "p-b", "queued", None),
            ("c1", "p-c", "queued", None),
            ("e1", "p-d", "error", Some("Upload failed")),
        ],
    );
    let (status, _) = queue
        .send(
            "POST",
            "/api/v2/printer-send-queue/drain",
            r#"{"printer_id":""}"#,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, body) = queue
        .send(
            "POST",
            "/api/v2/printer-send-queue/drain",
            r#"{"printer_id":"p-b"}"#,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let results = body["results"].as_array().unwrap();
    assert_eq!(results.len(), 1, "{body}");
    assert_eq!(results[0]["item_id"], "b1");

    let (status, body) = queue
        .send("POST", "/api/v2/printer-send-queue/drain", "")
        .await;
    assert_eq!(status, StatusCode::OK);
    let sent: Vec<_> = body["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|result| (result["item_id"].clone(), result["job_id"].is_string()))
        .collect();
    assert_eq!(sent, [(json!("a1"), true)], "{body}");
    // a2 waits behind a1 on the same printer, c1 for an idle printer, and
    // the error item for its own Send now.
    for id in ["a2", "c1"] {
        assert_eq!(queue.item(id).0, "queued", "{id}");
    }
    assert_eq!(queue.item("e1").0, "error");
}

#[tokio::test]
async fn ticket_t_26_an_unknown_outcome_is_refused_until_the_user_reconciles() {
    let targets = Targets {
        busy: vec!["p-a"],
        ..Targets::default()
    };
    let queue = Queue::open(
        targets,
        &[
            ("lost", "p-a", "error", Some(INTERRUPTED_ERROR)),
            ("next", "p-a", "queued", None),
        ],
    );
    // Storage's refusal wins over the printer check.
    let (status, body) = queue.send_now("lost", false).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "send_outcome_unknown", "{body}");
    let (status, body) = queue.send_now("next", true).await;
    assert_eq!(
        (status, detail(&body)),
        (
            StatusCode::CONFLICT,
            "Another send to this printer is still unresolved"
        )
    );

    for bad in ["", r#"{"printed":"no"}"#, r#"{"printed":false,"job_id":7}"#] {
        let (status, _) = queue
            .send("POST", "/api/v2/printer-send-queue/lost/reconcile", bad)
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    }
    let (status, _) = queue
        .send(
            "POST",
            "/api/v2/printer-send-queue/next/reconcile",
            r#"{"printed":false}"#,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    // An answer about another send of the item is stale.
    let (status, body) = queue
        .send(
            "POST",
            "/api/v2/printer-send-queue/lost/reconcile",
            r#"{"printed":true,"job_id":"job-other"}"#,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "send_changed", "{body}");
    let (status, body) = queue
        .send(
            "POST",
            "/api/v2/printer-send-queue/lost/reconcile",
            r#"{"printed":false}"#,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["item"]["state"], "error");
    assert_eq!(body["item"]["error"], NOT_PRINTED);
    assert_eq!(body["item"]["outcome_unknown"], false);
    // Only a new, explicit Send now sends it again.
    assert_eq!(queue.item("lost").0, "error");
    let (status, body) = queue.send_now("lost", true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn ticket_t_26_remove_cancels_a_waiting_item_and_deletes_its_staged_file() {
    let queue = Queue::open(
        Targets::default(),
        &[("q1", "p-a", "queued", None), ("q2", "p-b", "queued", None)],
    );
    let (status, body) = queue
        .send("DELETE", "/api/v2/printer-send-queue/q1", "")
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["item"]["state"], "cancelled");
    assert_eq!(*queue.targets.discarded.lock().unwrap(), ["q1"]);
    let (status, body) = queue
        .send("DELETE", "/api/v2/printer-send-queue/q1", "")
        .await;
    assert_eq!(
        (status, detail(&body)),
        (StatusCode::CONFLICT, "Item not cancellable")
    );
    let (status, _) = queue
        .send("DELETE", "/api/v2/printer-send-queue/nope", "")
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    queue.send_now("q2", false).await;
    let (status, _) = queue
        .send("DELETE", "/api/v2/printer-send-queue/q2", "")
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "a sending item stays");
    assert_eq!(*queue.targets.discarded.lock().unwrap(), ["q1"]);
}

#[tokio::test]
async fn ticket_t_26_a_send_needs_the_farm_feature() {
    let queue = Queue::open(Targets::default(), &[("q1", "p-a", "queued", None)]);
    queue.store_toggles(r#"{"farm":false}"#);
    let (status, body) = queue.send_now("q1", false).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "FEATURE_DISABLED", "{body}");
    let (status, body) = queue
        .send("POST", "/api/v2/printer-send-queue/drain", "")
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "one problem for the whole drain"
    );
    assert_eq!(body["code"], "FEATURE_DISABLED", "{body}");
    queue.store_toggles("not json");
    let (status, body) = queue.send_now("q1", false).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body["code"], "FEATURE_TOGGLES_INVALID", "{body}");
    let (status, body) = queue
        .send("POST", "/api/v2/printer-send-queue/drain", "")
        .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body["code"], "FEATURE_TOGGLES_INVALID", "{body}");
    assert_eq!(queue.item("q1"), ("queued".into(), None, None));
    assert_eq!(*queue.targets.dispatches.lock().unwrap(), 0);
}

const GCODE: &[u8] = b"G28\nG1 X10\n";
/// A form part: field name, file name, bytes.
type Part<'a> = (&'a str, Option<&'a str>, &'a [u8]);

#[tokio::test]
async fn add_to_queue_stages_the_file_and_queues_an_item_without_sending() {
    let queue = Queue::open(Targets::default(), &[("q1", "p-a", "queued", None)]);
    let before = queue.counts();
    let (status, body) = queue
        .add(&[
            ("printer_id", None, b"p-b"),
            ("profile_id", None, b"1"),
            ("start", None, b"true"),
            ("checkoff_units", None, br#"[{"part_id":3,"unit_index":1}]"#),
            ("gcode", Some("plates/Plate 1.gcode"), GCODE),
        ])
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let item = &body["item"];
    assert_eq!(item["state"], "queued");
    assert_eq!(item["printer_id"], "p-b");
    assert_eq!(item["filename"], "Plate 1.gcode");
    assert_eq!(item["profile_id"], 1);
    assert_eq!(item["unit_count"], 1);
    assert_eq!(
        (&item["start"], &item["wait_for_idle"]),
        (&json!(true), &json!(true))
    );
    assert_eq!(
        (
            &item["error"],
            &item["upload_job_id"],
            &item["outcome_unknown"]
        ),
        (&Value::Null, &Value::Null, &json!(false))
    );
    // The staged path and host name stay server-side.
    assert!(item.get("artifact_path").is_none() && item.get("host_name").is_none());
    let id = item["id"].as_str().unwrap();
    assert_eq!(
        queue.stored(id),
        [
            "/data/exports/printer-uploads/1/Plate 1.gcode",
            "p-b host",
            "pinned",
            r#"[{"part_id":3,"unit_index":1}]"#,
        ]
    );
    assert_eq!(
        *queue.targets.staged.lock().unwrap(),
        [("Plate 1.gcode".to_owned(), GCODE.to_vec())]
    );
    assert_eq!(queue.item(id), ("queued".into(), None, None));
    assert_eq!(queue.counts(), (before.0 + 1, before.1), "no upload job");
    assert_eq!(
        *queue.targets.dispatches.lock().unwrap(),
        0,
        "the worker is not woken"
    );

    let large = vec![b';'; 3 * 1024 * 1024];
    let (status, body) = queue
        .add(&[
            ("printer_id", None, b"p-a"),
            ("profile_id", None, b"1"),
            ("file", Some("big.gco"), &large),
        ])
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a file past axum's 2 MB default: {body}"
    );

    let (_, list) = queue
        .send("POST", "/api/v2/printer-send-queue/drain", "")
        .await;
    assert_eq!(
        list["results"].as_array().unwrap().len(),
        2,
        "one item per printer: {list}"
    );
    assert_eq!(
        list["results"][1]["item_id"],
        json!(id),
        "the new item is after the stored one"
    );
}

const PRINTER: Part = ("printer_id", None, b"p-a");
const PLAN: Part = ("profile_id", None, b"1");
const FILE: Part = ("file", Some("a.gcode"), GCODE);

#[tokio::test]
async fn add_to_queue_refuses_a_bad_form_or_printer_before_staging() {
    let queue = Queue::open(Targets::default(), &[]);
    let bad = StatusCode::BAD_REQUEST;
    let cases: [(&[Part], StatusCode, &str); 7] = [
        (&[PLAN, FILE], bad, "printer_id is required"),
        (&[PRINTER, PLAN], bad, "G-code file required"),
        (
            &[PRINTER, PLAN, ("file", Some("a.stl"), GCODE)],
            bad,
            "Only .gcode / .bgcode / .gco files can be sent to a printer",
        ),
        (
            &[PRINTER, FILE],
            bad,
            "Pick a plan to bind this send (profile_id required)",
        ),
        (
            &[PRINTER, PLAN, FILE, ("gcode", Some("b.gcode"), GCODE)],
            bad,
            "Only one G-code file is allowed",
        ),
        (
            &[("printer_id", None, b"p-bambu"), PLAN, FILE],
            bad,
            "Queue is not supported for bambu",
        ),
        (
            &[("printer_id", None, b"p-none"), PLAN, FILE],
            StatusCode::NOT_FOUND,
            "Fleet printer not found",
        ),
    ];
    for (parts, expected, text) in cases {
        let (status, body) = queue.add(parts).await;
        assert_eq!((status, detail(&body)), (expected, text));
    }
    assert!(
        queue.targets.staged.lock().unwrap().is_empty(),
        "nothing was staged"
    );
    assert_eq!(queue.counts().0, 0);
}

#[tokio::test]
async fn add_to_queue_deletes_the_staged_file_when_storage_refuses_the_item() {
    let queue = Queue::open(Targets::default(), &[]);
    let (status, body) = queue.add(&[PRINTER, ("plan_id", None, b"99"), FILE]).await;
    assert_eq!(
        (status, detail(&body)),
        (StatusCode::NOT_FOUND, "Profile not found")
    );
    queue.store_toggles(r#"{"farm":false}"#);
    let (status, body) = queue.add(&[PRINTER, PLAN, FILE]).await;
    assert_eq!(
        (status, &body["code"]),
        (StatusCode::FORBIDDEN, &json!("FEATURE_DISABLED"))
    );
    assert_eq!(
        *queue.targets.discarded.lock().unwrap(),
        [
            "/data/exports/printer-uploads/1/a.gcode",
            "/data/exports/printer-uploads/2/a.gcode"
        ]
    );
    assert_eq!(queue.counts().0, 0);
}

#[tokio::test]
async fn add_to_queue_needs_a_valid_session_before_it_reads_the_upload() {
    let queue = Queue::open(Targets::default(), &[]);
    let (content_type, body) = multipart::multipart(&[
        ("printer_id", None, b"p-a"),
        ("profile_id", None, b"1"),
        ("file", Some("a.gcode"), GCODE),
    ]);
    let path = "/api/v2/printer-send-queue";
    let wrong = Some("pp_session=not-a-session");
    let (status, _) = loopback::send_as(
        &queue.router,
        "POST",
        path,
        Some(&content_type),
        body,
        wrong,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(queue.targets.staged.lock().unwrap().is_empty());
    let (status, _) = queue.send("POST", path, "{}").await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
}

#[tokio::test]
async fn ticket_t_27_upload_only_routes_are_guarded_and_require_a_boolean() {
    let path = "/api/v2/printer-send-queue/settings/upload-only";
    let queue = Queue::open(
        Targets::default(),
        &[("upload-only", "p-a", "queued", None)],
    );
    for method in ["GET", "PUT"] {
        assert_eq!(
            loopback::send(
                &queue.router,
                method,
                path,
                Some(r#"{"enabled":true}"#),
                None
            )
            .await
            .0,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(queue.send("GET", path, "").await.1["enabled"], false);
    for body in [r#"{}"#, r#"{"enabled":"true"}"#, r#"{"enabled":1}"#, "[]"] {
        assert_eq!(
            queue.send("PUT", path, body).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        queue.send("PUT", path, r#"{"enabled":true}"#).await.1["enabled"],
        true
    );
    assert_eq!(queue.send("GET", path, "").await.1["enabled"], true);
    let before = queue.counts();
    let (status, added) = queue
        .add(&[PRINTER, PLAN, FILE, ("start", None, b"true")])
        .await;
    assert_eq!(status, StatusCode::OK, "{added}");
    assert_eq!(added["item"]["start"], false);
    assert_eq!(added["item"]["state"], "queued");
    assert_eq!(
        queue.counts(),
        (before.0 + 1, before.1),
        "Add never enqueues an upload"
    );
    assert_eq!(
        *queue.targets.dispatches.lock().unwrap(),
        0,
        "mode changes never dispatch"
    );
    assert_eq!(
        queue
            .send("DELETE", "/api/v2/printer-send-queue/upload-only", "")
            .await
            .0,
        StatusCode::OK,
        "legacy queue IDs must retain their remove route"
    );
}

#[tokio::test]
async fn ticket_t_27_explicit_dispatch_and_drain_override_stale_start_flags() {
    let queue = Queue::open(
        Targets::default(),
        &[("q1", "p-a", "queued", None), ("q2", "p-b", "queued", None)],
    );
    rusqlite::Connection::open(queue.root.join("print-partner.db"))
        .unwrap()
        .execute("UPDATE printer_send_queue SET start=1", [])
        .unwrap();
    queue
        .send(
            "PUT",
            "/api/v2/printer-send-queue/settings/upload-only",
            r#"{"enabled":true}"#,
        )
        .await;
    assert_eq!(queue.item("q1").0, "queued");
    assert_eq!(queue.item("q2").0, "queued");
    assert_eq!(*queue.targets.dispatches.lock().unwrap(), 0);
    let (status, result) = queue.send_now("q1", false).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result["item"]["start"], false);
    assert_eq!(
        queue
            .send("POST", "/api/v2/printer-send-queue/drain", "{}")
            .await
            .0,
        StatusCode::OK
    );
    let sql = rusqlite::Connection::open(queue.root.join("print-partner.db")).unwrap();
    let starts: i64 = sql.query_row(
        "SELECT COUNT(*) FROM durable_jobs WHERE json_extract(document,'$.payload.payload.start')=1",
        [], |row| row.get(0)).unwrap();
    assert_eq!(starts, 0);
    assert_eq!(*queue.targets.dispatches.lock().unwrap(), 2);
}

/// Labels for Build 1's Accepted Plan (bracket.stl ×3, gear.stl ×2, and an
/// excluded Part): two bracket copies, one gear, one name for no Part.
const LABELLED: &[u8] = b"EXCLUDE_OBJECT_DEFINE NAME=bracket.stl_id_0_copy_0
EXCLUDE_OBJECT_DEFINE NAME=bracket.stl_id_0_copy_1
EXCLUDE_OBJECT_DEFINE NAME=gear.stl_id_1_copy_0
EXCLUDE_OBJECT_DEFINE NAME=spoon.stl_id_2_copy_0
G28
";

impl Queue {
    /// The preview for `LABELLED` on Build 1, without its binding, and the binding.
    async fn preview(&self) -> (Value, String) {
        let (status, mut body) = self
            .post_form(
                "/api/v2/printer-send-queue/checkoff-preview",
                &[
                    ("profile_id", None, b"1"),
                    ("file", Some("plate.gcode"), LABELLED),
                ],
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let binding = body["binding"].as_str().unwrap().to_owned();
        assert_eq!(binding.len(), 64);
        body.as_object_mut().unwrap().remove("binding");
        (body, binding)
    }

    async fn add_linked(&self, binding: &str) -> (StatusCode, Value) {
        self.add(&[
            ("printer_id", None, b"p-b"),
            ("profile_id", None, b"1"),
            ("link_checkoff", None, b"1"),
            ("checkoff_binding", None, binding.as_bytes()),
            ("file", Some("plate.gcode"), LABELLED),
        ])
        .await
    }
}

#[tokio::test]
async fn gre_1896_preview_and_add_link_the_same_units_from_the_file() {
    let queue = Queue::open(Targets::default(), &[]);
    let before = queue.counts();
    let (preview, binding) = queue.preview().await;
    assert_eq!(
        preview,
        json!({
            "file": "read",
            "unit_count": 3,
            "parts": [
                {"part_id": 1, "filename": "bracket.stl", "count": 2},
                {"part_id": 3, "filename": "gear.stl", "count": 1}
            ],
            "unmatched": ["spoon.stl_id_2_copy_0"]
        })
    );
    assert_eq!(queue.counts(), before, "the preview writes nothing");

    let (status, body) = queue.add_linked(&binding).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["item"]["unit_count"], 3);
    let stored: Value =
        serde_json::from_str(&queue.stored(body["item"]["id"].as_str().unwrap())[3]).unwrap();
    assert_eq!(
        stored,
        json!([
            {"part_id": 1, "unit_index": 0, "object_name": "bracket.stl_id_0_copy_0"},
            {"part_id": 1, "unit_index": 1, "object_name": "bracket.stl_id_0_copy_1"},
            {"part_id": 3, "unit_index": 0, "object_name": "gear.stl_id_1_copy_0"}
        ])
    );

    // Without the opt-in, Add links what the form says, as before.
    let (status, body) = queue
        .add(&[
            ("printer_id", None, b"p-b"),
            ("profile_id", None, b"1"),
            ("file", Some("plate.gcode"), LABELLED),
        ])
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["item"]["unit_count"], 0);
}

#[tokio::test]
async fn gre_1896_add_refuses_a_preview_whose_units_changed() {
    let queue = Queue::open(Targets::default(), &[]);
    let (_, binding) = queue.preview().await;
    // bracket.stl unit 1 is printed after the preview.
    rusqlite::Connection::open(queue.root.join("print-partner.db"))
        .unwrap()
        .execute(
            "UPDATE print_progress SET completed=1 WHERE part_id=1 AND unit_index=0",
            [],
        )
        .unwrap();
    let before = queue.counts();
    let (status, body) = queue.add_linked(&binding).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "send_units_changed");
    assert_eq!(queue.counts(), before, "nothing queued");
    assert!(
        queue.targets.staged.lock().unwrap().is_empty(),
        "nothing staged"
    );

    let (preview, fresh) = queue.preview().await;
    assert_ne!(fresh, binding);
    assert_eq!(
        preview["parts"][0],
        json!({"part_id": 1, "filename": "bracket.stl", "count": 2})
    );
    let (status, body) = queue.add_linked(&fresh).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let stored: Value =
        serde_json::from_str(&queue.stored(body["item"]["id"].as_str().unwrap())[3]).unwrap();
    assert_eq!(stored[0]["unit_index"], 1);
    assert_eq!(stored[1]["unit_index"], 2);

    let (status, body) = queue.add_linked("").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
async fn gre_1896_a_checkoff_during_add_refuses_it_inside_the_write() {
    let queue = Queue::open(Targets::default(), &[]);
    let (_, binding) = queue.preview().await;
    let database = queue.root.join("print-partner.db");
    // Add reads the units and checks the binding first; this lands after that.
    *queue.targets.on_stage.lock().unwrap() = Some(Box::new(move || {
        rusqlite::Connection::open(database)
            .unwrap()
            .execute(
                "UPDATE print_progress SET completed=1 WHERE part_id=1 AND unit_index=0",
                [],
            )
            .unwrap();
    }));
    let before = queue.counts();
    let (status, body) = queue.add_linked(&binding).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "send_units_changed");
    assert_eq!(queue.counts(), before, "no item and no job");
    let staged = queue.targets.staged.lock().unwrap().len();
    assert_eq!(staged, 1, "the hook ran after staging began");
    assert_eq!(
        *queue.targets.discarded.lock().unwrap(),
        ["/data/exports/printer-uploads/1/plate.gcode"],
        "the staged file is removed again"
    );
}

#[tokio::test]
async fn gre_1896_preview_says_when_the_file_cannot_be_read() {
    let queue = Queue::open(Targets::default(), &[]);
    let preview = "/api/v2/printer-send-queue/checkoff-preview";
    // A binary G-code file whose one G-code block is Heatshrink-compressed.
    let mut heatshrink = b"GCDE\x01\0\0\0\0\0".to_vec();
    heatshrink.extend([1, 0, 3, 0, 4, 0, 0, 0, 4, 0, 0, 0, 0, 0]);
    heatshrink.extend(b"G28\n");
    let truncated = &heatshrink[..16];
    for (bytes, read) in [(&heatshrink[..], "unsupported"), (truncated, "unreadable")] {
        let (status, body) = queue
            .post_form(
                preview,
                &[
                    ("profile_id", None, b"1"),
                    ("file", Some("plate.bgcode"), bytes),
                ],
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            (body["file"].as_str(), &body["unit_count"]),
            (Some(read), &json!(0))
        );
    }
    for (parts, want) in [
        (
            vec![
                ("profile_id", None, &b"999"[..]),
                ("file", Some("a.gcode"), LABELLED),
            ],
            StatusCode::NOT_FOUND,
        ),
        (
            vec![("profile_id", None, &b"1"[..])],
            StatusCode::BAD_REQUEST,
        ),
        (
            vec![("file", Some("a.gcode"), LABELLED)],
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let (status, body) = queue.post_form(preview, &parts).await;
        assert_eq!(status, want, "{body}");
    }
}

#[tokio::test]
async fn gre_1896_add_refuses_checkoff_units_cut_blank_or_broken() {
    let queue = Queue::open(Targets::default(), &[]);
    let unit = r#"{"part_id":1,"unit_index":0,"object_name":"bracket"},"#;
    let cut = format!("[{}", unit.repeat(70 * 1024 / unit.len()));
    // Valid JSON in its first 64 KiB; the field only goes past the limit.
    let padded = format!("[]{}x", " ".repeat(64 * 1024));
    let before = queue.counts();
    for raw in [cut.as_str(), padded.as_str(), "", "  "] {
        let (status, body) = queue
            .add(&[
                ("printer_id", None, b"p-b"),
                ("profile_id", None, b"1"),
                ("checkoff_units", None, raw.as_bytes()),
                ("file", Some("plate.gcode"), GCODE),
            ])
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(
            detail(&body),
            "checkoff_units must be a JSON array of at most 64 KiB"
        );
    }
    assert_eq!(queue.counts(), before);
}

/// GRE-2551: Send now goes only to the printer the user confirmed, and one that
/// names none is not sent.
#[tokio::test]
async fn gre_2551_send_now_refuses_an_item_that_moved_to_another_printer() {
    let queue = Queue::open(Targets::default(), &[("q1", "p-b", "queued", None)]);
    let path = "/api/v2/printer-send-queue/q1/dispatch";
    for (body, status, code) in [
        (
            r#"{"printer_id":"p-a"}"#,
            StatusCode::CONFLICT,
            Some("send_moved"),
        ),
        (
            r#"{"printer_id":"p-a","force":true}"#,
            StatusCode::CONFLICT,
            Some("send_moved"),
        ),
        ("", StatusCode::BAD_REQUEST, None),
        (r#"{"force":true}"#, StatusCode::BAD_REQUEST, None),
        (r#"["p-b"]"#, StatusCode::BAD_REQUEST, None),
        (r#"["p-b",true]"#, StatusCode::BAD_REQUEST, None),
        (r#"{"printer_id":""}"#, StatusCode::BAD_REQUEST, None),
        (r#"{"printer_id":"  "}"#, StatusCode::BAD_REQUEST, None),
        (
            r#"{"printer_id":"p-a","printer_id":"p-b"}"#,
            StatusCode::BAD_REQUEST,
            None,
        ),
    ] {
        let (answered, problem) = queue.send("POST", path, body).await;
        assert_eq!(answered, status, "{body}: {problem}");
        assert_eq!(problem["code"].as_str(), code, "{body}: {problem}");
        assert_eq!(queue.item("q1"), ("queued".into(), None, None));
        assert_eq!(queue.counts(), (1, 0));
        assert_eq!(*queue.targets.dispatches.lock().unwrap(), 0);
    }
    let (status, sent) = queue.send("POST", path, r#"{"printer_id":"p-b"}"#).await;
    assert_eq!(status, StatusCode::OK, "{sent}");
    assert_eq!(queue.stored("q1")[1], "p-b host");
}

/// GRE-2491: an item moved while its send runs is not sent to the printer it
/// moved to, which the send neither selected nor checked.
#[tokio::test]
async fn gre_2491_an_item_moved_during_its_send_stays_queued() {
    let queued = [("a1", "p-a", "queued", None), ("a2", "p-a", "queued", None)];
    let ready = r#"{"printer_id":"p-a"}"#;
    for (path, body, moved, busy, sent) in [
        ("a1/dispatch", ready, "a1", vec![], None),
        ("drain", ready, "a1", vec![], Some("a2")),
        // a1 is refused by its busy printer and a2 moves meanwhile, after
        // Send ready selected it for that printer and before its own check.
        ("drain", ready, "a2", vec!["p-a"], None),
    ] {
        let targets = Targets {
            busy,
            ..Targets::default()
        };
        let queue = Queue::open(targets, &queued);
        let database = queue.root.join("print-partner.db");
        *queue.targets.on_prepare.lock().unwrap() = Some(Box::new(move |_| {
            rusqlite::Connection::open(database)
                .unwrap()
                .execute(
                    "UPDATE printer_send_queue SET printer_id='p-b' WHERE id=?1",
                    [moved],
                )
                .unwrap();
        }));
        let (status, answer) = queue
            .send("POST", &format!("/api/v2/printer-send-queue/{path}"), body)
            .await;
        if path == "drain" {
            assert_eq!(status, StatusCode::OK);
            let results = answer["results"].as_array().unwrap().iter();
            let results: Vec<_> = results.filter_map(|r| r["item_id"].as_str()).collect();
            assert_eq!(results, Vec::from_iter(sent), "{answer}");
        } else {
            assert_eq!(status, StatusCode::CONFLICT);
            assert_eq!(answer["code"], "send_moved");
        }
        for id in ["a1", "a2"].into_iter().filter(|id| Some(*id) != sent) {
            assert_eq!(queue.item(id), ("queued".into(), None, None), "{path} {id}");
        }
        let jobs = usize::from(sent.is_some());
        assert_eq!(queue.counts(), (2, jobs as i64), "{path} {moved}");
        assert_eq!(*queue.targets.dispatches.lock().unwrap(), jobs);
    }
}

/// q1 and q2 queued on p-a, q3 done, q4 queued on an unconfigured printer,
/// q5 failed with its staged file gone, q6 removed with a file over the send
/// limit; p-a and p-b share a profile and p-c has a deeper bed.
fn moving_queue() -> Queue {
    moving_queue_with(Vec::new())
}

fn moving_queue_with(busy: Vec<&'static str>) -> Queue {
    let items = [
        ("q1", "p-a", "queued", None),
        ("q2", "p-a", "queued", None),
        ("q3", "p-a", "done", None),
        ("q4", "p-gone", "queued", None),
        ("q5", "p-a", "error", None),
        ("q6", "p-a", "cancelled", None),
    ];
    let targets = Targets {
        busy,
        missing: vec!["q5"],
        oversized: vec!["q6"],
        ..Targets::default()
    };
    let queue = Queue::open(targets, &items);
    let printer = |id: &str, depth: u32| {
        json!({"id": id, "name": id, "model": "MK4", "bed_width_mm": 250, "bed_depth_mm": depth,
               "bed_height_mm": 220, "margin_mm": 5, "max_filament_slots": 1, "loaded_filaments": []})
    };
    let fleet = json!([
        printer("p-a", 210),
        printer("p-b", 210),
        printer("p-c", 220)
    ]);
    rusqlite::Connection::open(queue.root.join("print-partner.db"))
        .unwrap()
        .execute(
            "INSERT OR REPLACE INTO app_settings(tenant_id,key,value) VALUES('default','printer.fleet',?1)",
            [fleet.to_string()],
        )
        .unwrap();
    queue
}

#[tokio::test]
async fn gre_1029_move_bulk_move_and_reorder_over_http_never_send() {
    let queue = moving_queue();
    // The credential comes first, even for a bad body.
    for path in ["move", "items/q1/move", "items/q1/position"] {
        let path = format!("/api/v2/printer-send-queue/{path}");
        for cookie in [None, Some("pp_session=wrong")] {
            let (status, _) =
                loopback::send(&queue.router, "POST", &path, Some("{\"x\":1}"), cookie).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
        }
        let (status, _) = queue
            .send("POST", &path, "{\"expected_version\":0,\"x\":1}")
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}");
    }
    let body = |target: &str, version: u64| {
        json!({"target_printer_id": target, "expected_version": version}).to_string()
    };
    let (status, refused) = queue
        .send(
            "POST",
            "/api/v2/printer-send-queue/items/q1/move",
            &body("p-c", 0),
        )
        .await;
    assert_eq!(
        (status, &refused["code"]),
        (StatusCode::CONFLICT, &json!("profile_mismatch"))
    );
    let (status, moved) = queue
        .send(
            "POST",
            "/api/v2/printer-send-queue/items/q1/move",
            &body("p-b", 0),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{moved}");
    assert_eq!(
        (&moved["item"]["printer_id"], &moved["version"]),
        (&json!("p-b"), &json!(1))
    );
    let (status, stale) = queue
        .send(
            "POST",
            "/api/v2/printer-send-queue/items/q2/move",
            &body("p-b", 0),
        )
        .await;
    assert_eq!(
        (status, &stale["code"]),
        (StatusCode::CONFLICT, &json!("version_changed"))
    );

    let bulk =
        json!({"item_ids": ["q2", "q3", "zz"], "target_printer_id": "p-b", "expected_version": 1});
    let (status, bulk) = queue
        .send("POST", "/api/v2/printer-send-queue/move", &bulk.to_string())
        .await;
    assert_eq!(status, StatusCode::OK, "{bulk}");
    assert_eq!(
        (&bulk["moved"][0]["id"], &bulk["skipped"], &bulk["version"]),
        (
            &json!("q2"),
            &json!([{"id": "q3", "reason": "not_queued"}, {"id": "zz", "reason": "not_found"}]),
            &json!(2)
        )
    );
    let top = json!({"to_top": true, "expected_version": 2}).to_string();
    let (status, top) = queue
        .send("POST", "/api/v2/printer-send-queue/items/q2/position", &top)
        .await;
    assert_eq!(
        (status, &top["item"]["printer_id"], &top["version"]),
        (StatusCode::OK, &json!("p-b"), &json!(3))
    );
    // Nothing was prepared, dispatched or enqueued.
    assert_eq!(
        (*queue.targets.dispatches.lock().unwrap(), queue.counts().1),
        (0, 0)
    );
}

#[tokio::test]
async fn gre_1029_moves_refuse_bad_places_and_keep_the_version_when_nothing_changes() {
    let queue = moving_queue();
    let ids = |ids: Vec<String>| {
        json!({"item_ids": ids, "target_printer_id": "p-a", "expected_version": 2}).to_string()
    };
    let (none, many) = (
        ids(vec![]),
        ids((0..201).map(|n| format!("x{n}")).collect()),
    );
    let (bad, q2) = ("400 invalid_position", "items/q2/position");
    let cases = [
        (
            "items/nope/position",
            r#"{"to_top":true,"expected_version":0}"#,
            "404 not_found",
        ),
        (q2, r#"{"expected_version":0}"#, bad),
        (
            q2,
            r#"{"position":0,"to_top":true,"expected_version":0}"#,
            bad,
        ),
        (q2, r#"{"to_top":false,"expected_version":0}"#, bad),
        (q2, r#"{"position":2,"expected_version":0}"#, bad),
        (q2, r#"{"before_id":"q9","expected_version":0}"#, bad),
        (q2, r#"{"to_top":true}"#, "400"),
        (q2, r#"{"before_id":"q1","expected_version":0}"#, "200"),
        (q2, r#"{"position":1,"expected_version":1}"#, "200"),
        ("move", &none, "400"),
        ("move", &many, "400"),
        (
            "items/q4/move",
            r#"{"target_printer_id":"p-a","expected_version":2}"#,
            "409 profile_mismatch",
        ),
    ];
    for (path, body, expected) in cases {
        let path = format!("/api/v2/printer-send-queue/{path}");
        let (status, reply) = queue.send("POST", &path, body).await;
        let got = format!(
            "{} {}",
            status.as_u16(),
            reply["code"].as_str().unwrap_or("")
        );
        assert_eq!(got.trim_end(), expected, "{path} {body} {reply}");
    }
    // Already on p-a: no row changes, so the version stays 2.
    let same = json!({"target_printer_id": "p-a", "expected_version": 2}).to_string();
    let (status, same) = queue
        .send("POST", "/api/v2/printer-send-queue/items/q2/move", &same)
        .await;
    assert_eq!((status, &same["version"]), (StatusCode::OK, &json!(2)));
    let bulk = json!({"item_ids": ["q1", " q1 ", "q1", "q4"], "target_printer_id": "p-b", "expected_version": 2});
    let (status, bulk) = queue
        .send("POST", "/api/v2/printer-send-queue/move", &bulk.to_string())
        .await;
    assert_eq!(status, StatusCode::OK, "{bulk}");
    assert_eq!(
        (
            bulk["moved"].as_array().map(Vec::len),
            &bulk["skipped"],
            &bulk["version"]
        ),
        (
            Some(1),
            &json!([{"id": "q4", "reason": "profile_mismatch"}]),
            &json!(3)
        )
    );
}

#[tokio::test]
async fn gre_2234_requeue_and_undo_over_http_never_send() {
    let queue = moving_queue();
    let path = |tail: &str| format!("/api/v2/printer-send-queue/{tail}");
    for tail in ["items/q3/requeue", "undo"] {
        let (status, _) =
            loopback::send(&queue.router, "POST", &path(tail), Some("{\"x\":1}"), None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{tail}");
        let (status, _) = queue.send("POST", &path(tail), "{\"x\":1}").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{tail}");
    }
    let cases = [
        (
            "items/q1/requeue",
            r#"{"expected_version":0}"#,
            "409 not_requeueable",
        ),
        (
            "items/nope/requeue",
            r#"{"expected_version":0}"#,
            "404 not_found",
        ),
        (
            "items/q3/requeue",
            r#"{"expected_version":7}"#,
            "409 version_changed",
        ),
        (
            "items/q3/requeue",
            r#"{"target_printer_id":"p-c","expected_version":0}"#,
            "409 profile_mismatch",
        ),
        (
            "items/q5/requeue",
            r#"{"expected_version":0}"#,
            "409 staged_file_missing",
        ),
        ("items/q6/requeue", r#"{"expected_version":0}"#, "400 "),
        ("undo", r#"{"undo_token":"nope"}"#, "404 not_found"),
    ];
    for (tail, body, expected) in cases {
        let (status, reply) = queue.send("POST", &path(tail), body).await;
        let got = format!(
            "{} {}",
            status.as_u16(),
            reply["code"].as_str().unwrap_or("")
        );
        assert_eq!(got, expected, "{tail} {body} {reply}");
    }
    // Storage refused before any copy was made.
    let staged = queue.targets.staged.lock().unwrap().len();
    assert_eq!(
        (staged, queue.targets.discarded.lock().unwrap().len()),
        (0, 0)
    );
    let body = r#"{"target_printer_id":"p-b","expected_version":0}"#;
    let (status, added) = queue.send("POST", &path("items/q3/requeue"), body).await;
    assert_eq!(status, StatusCode::OK, "{added}");
    let new = added["item"]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        (
            &added["item"]["state"],
            &added["item"]["printer_id"],
            &added["version"]
        ),
        (&json!("queued"), &json!("p-b"), &json!(1))
    );
    let undo = json!({"undo_token": added["undo_token"]}).to_string();
    let (status, undone) = queue.send("POST", &path("undo"), &undo).await;
    assert_eq!(status, StatusCode::OK, "{undone}");
    let ids: Vec<_> = undone["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].clone())
        .collect();
    assert_eq!((ids.len(), &undone["version"]), (6, &json!(2)));
    assert!(queue.targets.discarded.lock().unwrap().contains(&new));
    let (status, again) = queue.send("POST", &path("undo"), &undo).await;
    assert_eq!(
        (status, &again["code"]),
        (StatusCode::CONFLICT, &json!("already_undone"))
    );
    let (_, moved) = queue
        .send(
            "POST",
            &path("items/q1/move"),
            r#"{"target_printer_id":"p-b","expected_version":2}"#,
        )
        .await;
    assert!(moved["undo_token"].is_string(), "{moved}");
    assert_eq!(
        (*queue.targets.dispatches.lock().unwrap(), queue.counts().1),
        (0, 0)
    );
}

impl Queue {
    /// Every column of every queue row, in position order.
    fn snapshot(&self) -> Value {
        let database = rusqlite::Connection::open(self.root.join("print-partner.db")).unwrap();
        let text = |sql: &str| database.query_row(sql, [], |row| row.get::<_, String>(0));
        let columns =
            text("SELECT group_concat(name) FROM pragma_table_info('printer_send_queue')");
        let columns = columns.unwrap();
        assert_eq!(columns.split(',').count(), 20);
        let rows = text(&format!(
            "SELECT json_group_array(json_array({columns})) FROM (SELECT * FROM printer_send_queue ORDER BY position)"
        ));
        serde_json::from_str(&rows.unwrap()).unwrap()
    }
}

#[tokio::test]
async fn gre_1015_reflow_previews_without_writing_and_applies_all_or_nothing() {
    let queue = moving_queue_with(vec!["p-a"]);
    let fill = "UPDATE printer_send_queue SET host_name='host-'||id,profile_id=7,start=1,estimated_duration_seconds=90,estimated_grams=20";
    let database = rusqlite::Connection::open(queue.root.join("print-partner.db")).unwrap();
    database.execute(fill, []).unwrap();
    let path = "/api/v2/printer-send-queue/reflow";
    for cookie in [None, Some("pp_session=wrong")] {
        let (status, _) =
            loopback::send(&queue.router, "POST", path, Some("{\"x\":1}"), cookie).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    for body in [
        r#"{"x":1}"#,
        r#"{"mode":"preview","force":true}"#,
        r#"{"mode":"apply"}"#,
    ] {
        let (status, _) = queue.send("POST", path, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
    let before = queue.snapshot();
    let (status, preview) = queue.send("POST", path, r#"{"mode":"preview"}"#).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(queue.snapshot(), before, "preview writes no queue row");
    let pairs = |list: &Value, key: &str| -> Vec<(String, String)> {
        let list = list.as_array().unwrap().iter();
        list.map(|m| {
            (
                m["item_id"].as_str().unwrap().into(),
                m[key].as_str().unwrap().into(),
            )
        })
        .collect()
    };
    assert_eq!(
        (&preview["mode"], &preview["queue_version"]),
        (&json!("preview"), &json!(0))
    );
    assert_eq!(
        pairs(&preview["moves"], "to_printer_id"),
        [("q1".into(), "p-b".into()), ("q2".into(), "p-b".into())]
    );
    assert_eq!(
        pairs(&preview["skipped"], "reason_code"),
        [("q4".into(), "profile_mismatch".into())]
    );
    let apply = |id: &Value| json!({"mode": "apply", "preview_id": id}).to_string();
    let (status, missing) = queue.send("POST", path, &apply(&json!("nope"))).await;
    assert_eq!(
        (status, &missing["code"]),
        (StatusCode::NOT_FOUND, &json!("not_found"))
    );

    let move_q2 = r#"{"target_printer_id":"p-b","expected_version":0}"#;
    for stale in ["p-b printing", "q2 moved"] {
        if stale == "q2 moved" {
            let path = "/api/v2/printer-send-queue/items/q2/move";
            queue.send("POST", path, move_q2).await;
        } else {
            queue.targets.started.lock().unwrap().push("p-b");
        }
        let changed = queue.snapshot();
        let (status, refused) = queue
            .send("POST", path, &apply(&preview["preview_id"]))
            .await;
        assert_eq!(
            (status, &refused["code"]),
            (StatusCode::CONFLICT, &json!("queue_changed")),
            "{stale}"
        );
        assert_eq!(queue.snapshot(), changed, "{stale}");
        queue.targets.started.lock().unwrap().clear();
    }
    let changed = queue.snapshot();

    let (_, preview) = queue.send("POST", path, r#"{"mode":"preview"}"#).await;
    assert_eq!(preview["queue_version"], json!(1));
    let (status, applied) = queue
        .send("POST", path, &apply(&preview["preview_id"]))
        .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    assert_eq!(
        (&applied["mode"], &applied["version"]),
        (&json!("apply"), &json!(2))
    );
    assert_eq!(
        pairs(&applied["moves"], "from_printer_id"),
        [("q1".into(), "p-a".into())]
    );
    let undo = json!({"undo_token": applied["undo_token"]}).to_string();
    let (status, _) = queue
        .send("POST", "/api/v2/printer-send-queue/undo", &undo)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(queue.snapshot(), changed, "undo restores every row");
    assert_eq!(
        (*queue.targets.dispatches.lock().unwrap(), queue.counts().1),
        (0, 0),
        "nothing dispatched"
    );
}

/// Spoolman's one spool: its filament and grams left, which a test changes.
struct Stock(Mutex<(i64, f64)>);

impl InventoryReader for Stock {
    fn read(
        &self,
        _: SpoolmanIntegration,
    ) -> Pin<Box<dyn Future<Output = Option<Inventory>> + Send>> {
        let (filament_id, grams) = *self.0.lock().unwrap();
        let spool = InventorySpool {
            id: 7,
            filament_id,
            remaining_g: Some(grams),
            ..Default::default()
        };
        Box::pin(std::future::ready(Some(Inventory {
            filaments: HashMap::new(),
            spools: vec![spool],
        })))
    }
}

/// Reflow checks the filament and the exact weight Spoolman reports, at
/// preview and again at apply.
#[tokio::test]
async fn gre_1015_reflow_checks_the_spool_spoolman_reports() {
    let queue = moving_queue_with(vec!["p-a"]);
    let sql = rusqlite::Connection::open(queue.root.join("print-partner.db")).unwrap();
    sql.execute_batch(
        r#"DELETE FROM printer_send_queue WHERE id<>'q1';
           UPDATE printer_send_queue SET estimated_grams=20.5,filament_color_id='spoolman:sm:filament:3';
           UPDATE app_settings SET value='{"farm":true,"spoolman":true}' WHERE tenant_id='default' AND key='feature_toggles';
           INSERT OR REPLACE INTO app_settings(tenant_id,key,value) VALUES('default','integrations','[{"id":"sm","type":"spoolman","name":"Shop","config":{"base_url":"http://127.0.0.1:9"}}]');
           UPDATE app_settings SET value=json_set(value,'$[1].loaded_filaments',json('[{"slot":1,"filament_color_id":null,"label":"","spool_id":"spoolman:sm:spool:7"}]')) WHERE tenant_id='default' AND key='printer.fleet';"#,
    )
    .unwrap();
    let stock = Arc::new(Stock(Mutex::new((3, 20.8))));
    let router = send_queue_router(
        AcceptedHttpConfig::new(ORIGIN, "default")
            .unwrap()
            .with_stock(stock.clone()),
        queue._owner.send_queue(POLICY).unwrap(),
        queue._owner.accepted_reads_with_policy(POLICY).unwrap(),
        Arc::clone(&queue.targets) as Arc<dyn SendTargets>,
    );
    let reflow = async |body: Value| {
        let path = "/api/v2/printer-send-queue/reflow";
        let cookie = Some("pp_session=required-unit-fixture-secret");
        loopback::send(&router, "POST", path, Some(&body.to_string()), cookie).await
    };
    let (_, preview) = reflow(json!({"mode": "preview"})).await;
    assert_eq!(preview["moves"][0]["to_printer_id"], "p-b", "{preview}");
    let apply = json!({"mode": "apply", "preview_id": preview["preview_id"]});

    for changed in [(4, 20.8), (3, 20.4)] {
        *stock.0.lock().unwrap() = changed;
        let before = queue.snapshot();
        let (status, refused) = reflow(apply.clone()).await;
        assert_eq!(
            (status, &refused["code"]),
            (StatusCode::CONFLICT, &json!("queue_changed")),
            "{changed:?}"
        );
        assert_eq!(queue.snapshot(), before);
    }
    *stock.0.lock().unwrap() = (3, 20.8);
    let (status, applied) = reflow(apply).await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    assert_eq!(applied["moves"].as_array().unwrap().len(), 1);
}

impl Queue {
    /// The farm log's queue entries, newest first, as
    /// `[id, summary, builds, printers, undoes, undoable, reason]`.
    async fn log(&self) -> Vec<Value> {
        let cookie = Some("pp_session=required-unit-fixture-secret");
        let (status, page) =
            loopback::send(&self.router, "GET", "/api/v2/farm-log", None, cookie).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        let entries = page["entries"].as_array().unwrap().iter();
        entries
            .filter(|entry| entry["kind"].as_str().unwrap().starts_with("queue_"))
            .map(|entry| {
                json!([
                    entry["id"],
                    entry["summary"],
                    entry["build_ids"],
                    entry["printer_ids"],
                    entry["undoes"],
                    entry["undo"]["undoable"],
                    entry["undo"]["reason"]
                ])
            })
            .collect()
    }

    async fn undo_logged(&self, id: &str) -> (StatusCode, Value) {
        let id = id.replace(':', "%3A");
        self.send("POST", &format!("/api/v2/farm-log/{id}/undo"), "")
            .await
    }
}

/// [`moving_queue`] with two items of Build 7 and a printer called Bench.
fn logged_queue() -> Queue {
    let queue = moving_queue();
    let database = rusqlite::Connection::open(queue.root.join("print-partner.db")).unwrap();
    database
        .execute(
            "UPDATE printer_send_queue SET profile_id=7 WHERE id IN ('q1','q3')",
            [],
        )
        .unwrap();
    database
        .execute(
            "UPDATE app_settings SET value=replace(value,'\"name\":\"p-b\"','\"name\":\"Bench\"') WHERE key='printer.fleet'",
            [],
        )
        .unwrap();
    queue
}

#[tokio::test]
async fn gre_2239_a_refused_call_or_one_that_changes_no_row_logs_nothing() {
    let queue = logged_queue();
    let path = |tail: &str| format!("/api/v2/printer-send-queue/{tail}");
    for (tail, body) in [
        (
            "items/q1/move",
            r#"{"target_printer_id":"p-c","expected_version":0}"#,
        ),
        (
            "items/q1/move",
            r#"{"target_printer_id":"p-b","expected_version":9}"#,
        ),
        (
            "items/q1/move",
            r#"{"target_printer_id":"p-a","expected_version":0}"#,
        ),
        ("undo", r#"{"undo_token":"nope"}"#),
    ] {
        queue.send("POST", &path(tail), body).await;
        assert_eq!(queue.log().await, Vec::<Value>::new(), "{tail} {body}");
    }
}

#[tokio::test]
async fn gre_2239_a_queue_change_is_logged_once_and_only_the_newest_is_undone() {
    let queue = logged_queue();
    let path = |tail: &str| format!("/api/v2/printer-send-queue/{tail}");
    let (_, reordered) = queue
        .send(
            "POST",
            &path("items/q2/position"),
            r#"{"to_top":true,"expected_version":0}"#,
        )
        .await;
    assert_eq!(reordered["version"], 1, "{reordered}");
    let (_, moved) = queue
        .send(
            "POST",
            &path("items/q1/move"),
            r#"{"target_printer_id":"p-b","expected_version":1}"#,
        )
        .await;
    assert_eq!(moved["version"], 2, "{moved}");
    let reorder = json!([
        "queue_reorder:1",
        "Changed the place of a.gcode in the queue of p-a",
        [],
        ["p-a"],
        null,
        false,
        "queue_changed"
    ]);
    let mv = |undoable: bool, reason: Option<&str>| {
        json!([
            "queue_move:2",
            "Moved a.gcode from p-a to Bench",
            [7],
            ["p-a", "p-b"],
            null,
            undoable,
            reason
        ])
    };
    assert_eq!(queue.log().await, [mv(true, None), reorder.clone()]);

    // Only the newest change can be undone, by either undo route.
    let before = queue.snapshot();
    let (status, stale) = queue.undo_logged("queue_reorder:1").await;
    assert_eq!(
        (status, &stale["code"]),
        (StatusCode::CONFLICT, &json!("version_changed"))
    );
    assert_eq!(queue.snapshot(), before);
    let undo = json!({"undo_token": moved["undo_token"]}).to_string();
    let (status, _) = queue.send("POST", &path("undo"), &undo).await;
    assert_eq!(status, StatusCode::OK);
    let undone = json!([
        "queue_undo:3",
        "Undid: Moved a.gcode from p-a to Bench",
        [7],
        ["p-a", "p-b"],
        "queue_move:2",
        false,
        "undo_entry"
    ]);
    assert_eq!(
        queue.log().await,
        [undone, mv(false, Some("already_undone")), reorder]
    );
    // Each change carries the token its own answer gave; its undo carries none.
    let (_, page) = queue.send("GET", "/api/v2/farm-log", "").await;
    let token = |id: &str| {
        let entries = page["entries"].as_array().unwrap();
        &entries.iter().find(|entry| entry["id"] == id).unwrap()["undo_token"]
    };
    assert_eq!(token("queue_move:2"), &moved["undo_token"]);
    assert_eq!(token("queue_reorder:1"), &reordered["undo_token"]);
    assert_eq!(token("queue_undo:3"), &Value::Null);
    for (id, code) in [
        ("queue_move:2", json!("already_undone")),
        ("queue_undo:3", json!(null)),
    ] {
        let (status, refused) = queue.undo_logged(id).await;
        assert_eq!(
            (status, &refused["code"]),
            (StatusCode::CONFLICT, &code),
            "{refused}"
        );
    }
    let (status, _) = queue.undo_logged("queue_move:9").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    assert_eq!(
        (*queue.targets.dispatches.lock().unwrap(), queue.counts().1),
        (0, 0)
    );
}

#[tokio::test]
async fn gre_2239_a_bulk_move_is_one_farm_log_entry() {
    let queue = logged_queue();
    let (_, bulk) = queue
        .send(
            "POST",
            "/api/v2/printer-send-queue/move",
            r#"{"item_ids":["q1","q2","q4"],"target_printer_id":"p-b","expected_version":0}"#,
        )
        .await;
    assert_eq!(bulk["version"], 1, "{bulk}");
    assert_eq!(
        queue.log().await[0],
        json!([
            "queue_move:1",
            "Moved 2 queued items to Bench",
            [7],
            ["p-a", "p-b"],
            null,
            true,
            null
        ])
    );
}

#[tokio::test]
async fn gre_2239_the_farm_log_undoes_a_requeue_and_deletes_its_staged_copy() {
    let queue = moving_queue();
    let before = queue.snapshot();
    let (_, added) = queue
        .send(
            "POST",
            "/api/v2/printer-send-queue/items/q3/requeue",
            r#"{"expected_version":0}"#,
        )
        .await;
    let copy = added["item"]["id"].as_str().unwrap();
    assert_eq!(
        queue.log().await,
        [json!([
            "queue_requeue:1",
            "Queued a.gcode again for p-a",
            [],
            ["p-a"],
            null,
            true,
            null
        ])]
    );
    assert_eq!(
        *queue.targets.discarded.lock().unwrap(),
        Vec::<String>::new()
    );
    let (status, entry) = queue.undo_logged("queue_requeue:1").await;
    assert_eq!(status, StatusCode::OK, "{entry}");
    assert_eq!(
        (&entry["id"], &entry["kind"], &entry["undoes"]),
        (
            &json!("queue_undo:2"),
            &json!("queue_undo"),
            &json!("queue_requeue:1")
        )
    );
    assert_eq!(queue.snapshot(), before);
    assert_eq!(*queue.targets.discarded.lock().unwrap(), [copy]);
    // A second undo changes nothing and deletes nothing more.
    let (status, _) = queue.undo_logged("queue_requeue:1").await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(queue.targets.discarded.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn gre_2239_a_reflow_and_its_undo_each_write_one_entry() {
    let queue = moving_queue_with(vec!["p-a"]);
    let path = "/api/v2/printer-send-queue/reflow";
    let before = queue.snapshot();
    let (_, preview) = queue.send("POST", path, r#"{"mode":"preview"}"#).await;
    assert_eq!(
        queue.log().await,
        Vec::<Value>::new(),
        "a preview is not logged"
    );
    let apply = json!({"mode": "apply", "preview_id": preview["preview_id"]}).to_string();
    let (status, applied) = queue.send("POST", path, &apply).await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    let moved = applied["moves"].as_array().unwrap().len();
    assert_eq!(moved, 2, "{applied}");
    let log = queue.log().await;
    assert_eq!(log.len(), 1, "{log:?}");
    assert_eq!(
        (&log[0][0], &log[0][1], &log[0][5]),
        (
            &json!("queue_reflow:1"),
            &json!("Reflow moved 2 queued items"),
            &json!(true)
        )
    );
    let (status, _) = queue.undo_logged("queue_reflow:1").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(queue.snapshot(), before);
    let log = queue.log().await;
    assert_eq!((log.len(), &log[0][0]), (2, &json!("queue_undo:2")));
}
