//! GRE-1250: Bambu printers are status-only in the Rust-only runtime, so
//! send-queue enqueue, dispatch, drain, and `SendWorker` all refuse them
//! before reading any artifact on disk, writing any job/effect row, or
//! opening any MQTT/TLS connection.
use super::{QUEUE, create_build, post_file};
use crate::watcher_proof::{
    proof_data, run_in_child, seed_settings, shut_down, signed_in, start_rust_only,
};
use crate::{request, temporary};
use axum::http::StatusCode;
use pp_core::{
    rebuild_api::desktop_policy,
    send_worker::{SendWorker, Sent},
};
use pp_gateway::printer_host::HostSends;
use pp_storage::{
    Limits, WriterOwner,
    auth::Secret,
    jobs::{Credential as JobCredential, Outcome, Payload, UserOperation},
};
use serde_json::{Value, json};
use std::{path::Path, sync::atomic::AtomicBool, time::Duration};

const UNSUPPORTED_UPLOAD: &str = "Upload is not supported for bambu";
const UNSUPPORTED_QUEUE: &str = "Queue is not supported for bambu";

#[tokio::test]
async fn gre_1250_bambu_upload_refusal() {
    let data = temporary("bambu-refusal");
    run_in_child(
        "send_queue::bambu_refusal::gre_1250_bambu_upload_refusal_in_child",
        &data,
    )
    .await;
    let _ = std::fs::remove_dir_all(data);
}

async fn call_json(
    origin: &str,
    cookie: &str,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (status, _, bytes) = request(origin, path, method, Some(cookie), None, None, body).await;
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn open_db(data: &Path) -> rusqlite::Connection {
    let db = rusqlite::Connection::open(data.join("print-partner.db")).unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    db
}

fn count_files(directory: &Path) -> usize {
    if !directory.exists() {
        return 0;
    }
    std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                count_files(&entry.path())
            } else {
                1
            }
        })
        .sum()
}

fn assert_no_jobs_or_effects(db: &rusqlite::Connection, expected_jobs: i64) {
    let jobs: i64 = db
        .query_row("SELECT count(*) FROM durable_jobs", [], |row| row.get(0))
        .unwrap();
    assert_eq!(jobs, expected_jobs);
    let effects: i64 = db
        .query_row(
            "SELECT coalesce(sum(json_array_length(document, '$.effects')), 0) FROM durable_jobs",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(effects, 0);
    let reconciliations: i64 = db
        .query_row(
            "SELECT count(*) FROM durable_job_reconciliations",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(reconciliations, 0);
}

#[tokio::test]
#[ignore = "runs in an isolated subprocess with explicit environment"]
async fn gre_1250_bambu_upload_refusal_in_child() {
    let data = proof_data();
    let (broker, _) = pp_testkit::bambu::idle_printer("synthetic-code", "FIXTURE01")
        .await
        .unwrap();
    // No stored TLS pin, so the status watcher never connects to the broker.
    seed_settings(
        &data,
        &[
            ("feature_toggles", json!({"farm": true, "bambu": true})),
            (
                "integrations",
                json!([{
                    "id": "bambu-1",
                    "name": "Bambu host",
                    "type": "bambu",
                    "config": {
                        "host": "127.0.0.1",
                        "port": broker.addr.port(),
                        "serial": "FIXTURE01",
                        "access_code": "synthetic-code",
                    }
                }]),
            ),
            (
                "printer.fleet",
                json!([{"id": "p-bambu", "name": "X1C", "integration_id": "bambu-1"}]),
            ),
        ],
    );

    let (runtime, origin, desktop) = start_rust_only(&data).await;
    let cookie = signed_in(&origin, &desktop, 1).await;
    let build = create_build(&origin, &cookie).await;

    // Enqueue: POST /api/v2/printer-send-queue refuses Bambu before staging.
    let response = post_file(&origin, &cookie, QUEUE, "p-bambu", build, false).await;
    let status = response.status();
    let body: Value = response.json().await.unwrap();
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["detail"], UNSUPPORTED_QUEUE, "{body}");
    {
        let db = open_db(&data);
        let queue_rows: i64 = db
            .query_row("SELECT count(*) FROM printer_send_queue", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(queue_rows, 0);
        assert_no_jobs_or_effects(&db, 0);
    }
    assert_eq!(
        count_files(&data.join("exports").join("printer-uploads")),
        0
    );
    assert!(broker.log().is_empty(), "{:?}", broker.log());

    // Dispatch & Drain: seed a queued row whose staged artifact does not exist.
    let missing = data
        .join("exports")
        .join("printer-uploads")
        .join("missing")
        .join("plate.gcode");
    assert!(!missing.exists());
    {
        let db = open_db(&data);
        db.execute(
            "INSERT INTO printer_send_queue(tenant_id,position,id,filename,artifact_path,printer_id,profile_id,match,wait_for_idle,start,state,checkoff_units,upload_job_id,error,host_name,created_at,updated_at)
             VALUES('default',0,'q-bambu','plate.gcode',?1,'p-bambu',?2,'pinned',1,0,'queued',NULL,NULL,NULL,NULL,'2026-11-06T00:00:00.000Z','2026-11-06T00:00:00.000Z')",
            rusqlite::params![missing.to_string_lossy(), build],
        )
        .unwrap();
    }

    for force in [false, true] {
        let body = json!({"printer_id": "p-bambu", "force": force});
        let (status, answer) = call_json(
            &origin,
            &cookie,
            "POST",
            &format!("{QUEUE}/q-bambu/dispatch"),
            Some(body),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
        assert_eq!(answer["detail"], UNSUPPORTED_UPLOAD, "{answer}");
    }

    let (status, drained) = call_json(
        &origin,
        &cookie,
        "POST",
        &format!("{QUEUE}/drain"),
        Some(json!({"printer_id": "p-bambu"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{drained}");
    assert_eq!(
        drained,
        json!({"results": [{"item_id": "q-bambu", "error": UNSUPPORTED_UPLOAD}]})
    );
    assert!(drained["results"][0].get("job_id").is_none(), "{drained}");

    {
        let db = open_db(&data);
        let row: (String, Option<String>, Option<String>) = db
            .query_row(
                "SELECT state, error, upload_job_id FROM printer_send_queue WHERE tenant_id='default' AND id='q-bambu'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(row, ("queued".into(), None, None));
        assert_no_jobs_or_effects(&db, 0);
    }
    assert!(broker.log().is_empty(), "{:?}", broker.log());

    // Worker: shut down runtime cleanly, seed a queued printer-upload job targeting
    // p-bambu and the missing artifact, and verify SendWorker::run_next refuses it.
    shut_down(runtime).await;
    let token = cookie
        .split("; ")
        .find_map(|part| part.strip_prefix("pp_session="))
        .expect("signed_in returned pp_session cookie");
    let (owner, _) =
        WriterOwner::open_with_job_feature_admission(&data, Limits::default()).unwrap();
    let Outcome::Job(seeded_job, _) = owner
        .jobs(desktop_policy())
        .unwrap()
        .submit(
            JobCredential::Session(Secret::new(token.to_owned())),
            UserOperation::Enqueue {
                key: "gre-1250-bambu-worker".into(),
                payload_version: 1,
                payload: Payload::PrinterUpload {
                    printer_id: "p-bambu".into(),
                    artifact_path: missing.to_string_lossy().into_owned(),
                    filename: "plate.gcode".into(),
                    start: false,
                    profile_id: Some(build as u64),
                    host_name: Some("Bambu host".into()),
                    checkoff_units: Vec::new(),
                    unlabeled_names: Vec::new(),
                    checked_host: None,
                },
            },
            &AtomicBool::new(false),
            Duration::from_secs(5),
        )
        .unwrap()
        .receive()
        .unwrap()
    else {
        panic!("expected queued printer-upload job");
    };

    let worker = SendWorker::new(&owner, desktop_policy(), HostSends::new().unwrap()).unwrap();
    assert_eq!(
        worker.run_next().await.unwrap(),
        Some(Sent::Failed(UNSUPPORTED_UPLOAD.into()))
    );
    drop(worker);
    owner.shutdown().unwrap();

    let db = open_db(&data);
    let (job_state, recovery): (String, Option<String>) = db
        .query_row(
            "SELECT state, json_extract(document, '$.recovery') FROM durable_jobs WHERE id=?1",
            [&seeded_job.job_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(job_state, "failed");
    assert_eq!(recovery.as_deref(), Some(UNSUPPORTED_UPLOAD));
    assert_no_jobs_or_effects(&db, 1);
    assert!(broker.log().is_empty(), "{:?}", broker.log());
}
