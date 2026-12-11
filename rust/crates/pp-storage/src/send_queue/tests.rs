use super::*;
use crate::{Limits, WriterOwner, read_model::farm::Farm};
use std::path::Path;

fn open(directory: &Path) {
    let (owner, _) = WriterOwner::open(directory, Limits::default()).unwrap();
    owner.shutdown().unwrap();
}

fn database(directory: &Path) -> Connection {
    Connection::open(directory.join("print-partner.db")).unwrap()
}

fn store(directory: &Path, tenant: &str, value: &str) {
    database(directory)
        .execute(
            "INSERT INTO app_settings(tenant_id,key,value) VALUES(?1,?2,?3)",
            params![tenant, LEGACY_KEY, value],
        )
        .unwrap();
}

fn setting(directory: &Path, tenant: &str) -> Option<String> {
    database(directory)
        .query_row(
            "SELECT value FROM app_settings WHERE tenant_id=?1 AND key=?2",
            params![tenant, LEGACY_KEY],
            |row| row.get(0),
        )
        .optional()
        .unwrap()
}

fn table(directory: &Path) -> Vec<(String, i64, String, String)> {
    database(directory)
        .prepare("SELECT tenant_id,position,id,state FROM printer_send_queue ORDER BY tenant_id,position")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn queue(directory: &Path, tenant: &str) -> Vec<Value> {
    let mut connection = database(directory);
    let tx = connection.transaction().unwrap();
    crate::read_model::farm::queue_list(&tx, tenant).unwrap()
}

fn sends(items: Vec<Value>) -> Value {
    serde_json::to_value(Farm::parse(vec![], vec![], vec![], vec![], items).send_queue()).unwrap()
}

fn legacy_queue() -> Value {
    json!([
        {"id": "q-done", "filename": "plate-1.gcode", "artifact_path": "/data/exports/printer-uploads/a/plate-1.gcode",
         "printer_id": "p-moon", "match": "pinned", "wait_for_idle": true, "start": true, "profile_id": 7,
         "checkoff_units": [{"part_id": 11, "unit_index": 0, "object_name": "bracket_ppu_1"}],
         "state": "done", "upload_job_id": "job-1", "host_name": "Micron",
         "created_at": "2026-11-05T01:00:00.000Z", "updated_at": "2026-11-05T01:05:00.000Z"},
        {"id": "q-sending", "filename": "plate-2.gcode", "artifact_path": "/data/exports/printer-uploads/b/plate-2.gcode",
         "printer_id": "p-moon", "wait_for_idle": false, "start": false, "profile_id": 7, "state": "sending",
         "upload_job_id": "job-2", "created_at": "2026-11-05T02:00:00.000Z", "updated_at": "2026-11-05T02:00:00.000Z"},
        {"id": " q-queued ", "filename": "plate-3.gcode", "artifact_path": "/data/exports/printer-uploads/c/plate-3.gcode",
         "printer_id": "p-prusa", "state": "queued", "error": "  old  ",
         "created_at": "2026-11-05T03:00:00.000Z", "updated_at": "2026-11-05T03:00:00.000Z"}
    ])
}

#[test]
fn ticket_t_26_open_moves_a_clean_legacy_queue_into_the_table() {
    let directory = pp_testkit::private_temp_dir(None).unwrap();
    open(directory.path());
    let legacy = legacy_queue();
    store(directory.path(), "default", &legacy.to_string());
    let other = json!([{"id": "q-other", "filename": "x.gcode", "artifact_path": "/x/x.gcode",
        "printer_id": "p-moon", "state": "queued"}]);
    store(directory.path(), "acme", &other.to_string());
    let before = sends(queue(directory.path(), "default"));

    open(directory.path());

    assert_eq!(setting(directory.path(), "default"), None);
    assert_eq!(setting(directory.path(), "acme"), None);
    let row = |tenant: &str, position, id: &str, state: &str| {
        (tenant.to_owned(), position, id.to_owned(), state.to_owned())
    };
    assert_eq!(
        table(directory.path()),
        vec![
            row("acme", 0, "q-other", "queued"),
            row("default", 0, "q-done", "done"),
            row("default", 1, "q-sending", "error"),
            row("default", 2, "q-queued", "queued"),
        ],
        "each tenant keeps its own items, ids and order"
    );
    let items = queue(directory.path(), "default");
    assert_eq!(items[0], legacy[0], "a finished item moves unchanged");
    let interrupted = &items[1];
    assert_eq!(interrupted["state"], "error");
    assert_eq!(interrupted["error"], INTERRUPTED_ERROR);
    assert_ne!(interrupted["updated_at"], legacy[1]["updated_at"]);
    let mut expected = legacy[1].clone();
    for key in ["state", "error", "updated_at"] {
        expected[key] = interrupted[key].clone();
    }
    assert_eq!(interrupted, &expected, "only the interruption changed");
    assert_eq!(
        items[2],
        json!({"id": "q-queued", "filename": "plate-3.gcode",
            "artifact_path": "/data/exports/printer-uploads/c/plate-3.gcode", "printer_id": "p-prusa",
            "wait_for_idle": true, "start": false, "state": "queued", "error": "old",
            "created_at": "2026-11-05T03:00:00.000Z", "updated_at": "2026-11-05T03:00:00.000Z"}),
        "the item reads as Node's parseItem reads it"
    );
    let mut after = sends(items);
    assert_eq!(after["items"][1]["error"], INTERRUPTED_ERROR);
    for key in ["state", "error", "updated_at"] {
        after["items"][1][key] = before["items"][1][key].clone();
    }
    assert_eq!(
        after, before,
        "the farm read is unchanged apart from the interruption"
    );

    let rows = table(directory.path());
    let read = queue(directory.path(), "default");
    open(directory.path());
    assert_eq!(
        (table(directory.path()), queue(directory.path(), "default")),
        (rows, read)
    );
}

#[test]
fn ticket_t_26_open_leaves_an_unclean_legacy_queue_untouched() {
    let item = r#""id":"q","filename":"a.gcode","artifact_path":"/a.gcode","printer_id":"p","state":"queued""#;
    for value in [
        "{}".to_owned(),
        "not json".to_owned(),
        String::new(),
        format!("[{{{item}}},{{{item}}}]"),
        r#"[{"id":"q","filename":"a.gcode","printer_id":"p","state":"queued"}]"#.to_owned(),
        format!(r#"[{{{item},"profile_id":"7"}}]"#),
        format!(r#"[{{{item},"profile_id":0}}]"#),
        format!(r#"[{{{item},"checkoff_units":{{}}}}]"#),
        format!(r#"[{{{item},"checkoff_units":[{{"part_id":"1","unit_index":0}}]}}]"#),
        format!(r#"[{{{item},"state":"sent"}}]"#),
        format!(
            r#"[{{"id":"{}","filename":"a.gcode","artifact_path":"/a.gcode","printer_id":"p","state":"queued"}}]"#,
            "q".repeat(129)
        ),
    ] {
        let directory = pp_testkit::private_temp_dir(None).unwrap();
        open(directory.path());
        store(directory.path(), "default", &value);
        let before = queue(directory.path(), "default");
        open(directory.path());
        assert_eq!(
            setting(directory.path(), "default").as_deref(),
            Some(value.as_str()),
            "{value}"
        );
        assert!(table(directory.path()).is_empty(), "{value}");
        assert_eq!(queue(directory.path(), "default"), before, "{value}");
    }
}

#[test]
fn ticket_t_26_open_interrupts_a_stale_send_in_a_kept_setting() {
    let directory = pp_testkit::private_temp_dir(None).unwrap();
    open(directory.path());
    let kept = json!([
        {"id": "q1", "filename": "a.gcode", "artifact_path": "/a.gcode", "printer_id": "p",
         "state": "sending", "updated_at": "2026-11-05T01:00:00.000Z"},
        {"id": "q2", "filename": "b.gcode", "printer_id": "p", "state": "queued"}
    ]);
    store(directory.path(), "default", &kept.to_string());
    open(directory.path());
    assert!(
        table(directory.path()).is_empty(),
        "q2 has no artifact path"
    );
    let stored: Value =
        serde_json::from_str(&setting(directory.path(), "default").unwrap()).unwrap();
    assert_eq!(stored[1], kept[1]);
    let mut expected = kept[0].clone();
    expected["state"] = json!("error");
    expected["error"] = json!(INTERRUPTED_ERROR);
    expected["updated_at"] = stored[0]["updated_at"].clone();
    assert_eq!(stored[0], expected);
    assert_ne!(stored[0]["updated_at"], kept[0]["updated_at"]);
    let again = setting(directory.path(), "default");
    open(directory.path());
    assert_eq!(
        setting(directory.path(), "default"),
        again,
        "a second open changes nothing"
    );
}

#[test]
fn ticket_t_26_open_interrupts_two_stale_sends_on_one_printer() {
    let directory = pp_testkit::private_temp_dir(None).unwrap();
    open(directory.path());
    let stale = |id: &str| {
        json!({"id": id, "filename": "a.gcode", "artifact_path": "/a.gcode",
            "printer_id": "p-moon", "state": "sending"})
    };
    store(
        directory.path(),
        "default",
        &json!([stale("q1"), stale("q2")]).to_string(),
    );
    open(directory.path());
    assert_eq!(setting(directory.path(), "default"), None);
    let row = |position, id: &str| {
        (
            "default".to_owned(),
            position,
            id.to_owned(),
            "error".to_owned(),
        )
    };
    assert_eq!(table(directory.path()), vec![row(0, "q1"), row(1, "q2")]);
    for item in queue(directory.path(), "default") {
        assert_eq!(item["error"], INTERRUPTED_ERROR);
    }
}

#[test]
fn ticket_t_26_a_legacy_setting_wins_over_table_rows() {
    let directory = pp_testkit::private_temp_dir(None).unwrap();
    open(directory.path());
    let one = json!([{"id": "q1", "filename": "a.gcode", "artifact_path": "/a.gcode",
        "printer_id": "p", "state": "queued"}]);
    store(directory.path(), "default", &one.to_string());
    open(directory.path());
    let two = json!([{"id": "q2", "filename": "b.gcode", "artifact_path": "/b.gcode",
        "printer_id": "p", "state": "cancelled"}]);
    store(directory.path(), "default", &two.to_string());
    assert_eq!(rows(&database(directory.path()), "default").unwrap(), None);
    assert_eq!(
        queue(directory.path(), "default"),
        two.as_array().unwrap().clone()
    );

    open(directory.path());
    assert_eq!(
        setting(directory.path(), "default"),
        Some(two.to_string()),
        "items already in the table are never merged with a setting"
    );
    assert_eq!(
        table(directory.path()),
        vec![(
            "default".to_owned(),
            0,
            "q1".to_owned(),
            "queued".to_owned()
        )]
    );
}

#[test]
fn an_error_item_reads_outcome_unknown_only_when_send_now_refuses_it() {
    let connection = Connection::open_in_memory().unwrap();
    connection
        .execute_batch(include_str!("../jobs/schema.sql"))
        .unwrap();
    for (id, tenant, kind, state) in [
        (
            "job-held",
            "default",
            "printer-upload",
            "reconciliation_required",
        ),
        ("job-failed", "default", "printer-upload", "failed"),
        (
            "job-quarantined",
            "default",
            "printer-upload",
            "quarantined",
        ),
        (
            "job-other",
            "other",
            "printer-upload",
            "reconciliation_required",
        ),
        ("job-sync", "default", "sync", "reconciliation_required"),
    ] {
        connection
            .execute(
                "INSERT INTO durable_jobs(id,tenant,kind,state,resource,version,generation,created,updated,document) VALUES(?1,?2,?3,?4,'',1,1,0,0,'{}')",
                params![id, tenant, kind, state],
            )
            .unwrap();
    }
    let item = |state: &str, job: Option<&str>, error: Option<&str>| json!({"id": "q", "state": state, "upload_job_id": job, "error": error});
    let cases = [
        (item("queued", None, None), false),
        (
            item("error", Some("job-held"), Some(UNKNOWN_OUTCOME_ERROR)),
            true,
        ),
        (
            item("error", Some("job-held"), Some(INTERRUPTED_ERROR)),
            true,
        ),
        (
            item(
                "error",
                Some("job-failed"),
                Some("Upload failed (HTTP 500)"),
            ),
            false,
        ),
        // Send now and Reconcile cannot resolve a quarantined job, so the
        // read does not offer its item for reconciliation.
        (
            item("error", Some("job-quarantined"), Some("Upload failed")),
            false,
        ),
        // A send Node started has no Rust job: Node's restart text decides.
        (
            item("error", Some("node-job"), Some(INTERRUPTED_ERROR)),
            true,
        ),
        (item("error", None, Some(INTERRUPTED_ERROR)), true),
        (
            item("error", None, Some("Artifact file missing on disk")),
            false,
        ),
        // Another tenant's or kind's job is no Rust upload of this item.
        (
            item("error", Some("job-other"), Some(UNKNOWN_OUTCOME_ERROR)),
            false,
        ),
        (
            item("error", Some("job-sync"), Some(INTERRUPTED_ERROR)),
            true,
        ),
        (item("done", Some("job-held"), None), false),
    ];
    let (mut items, expected): (Vec<_>, Vec<_>) = cases.into_iter().unzip();
    mark_outcomes(Some(&connection), "default", &mut items).unwrap();
    let marked: Vec<_> = items
        .iter()
        .map(|item| item["outcome_unknown"].clone())
        .collect();
    assert_eq!(
        marked,
        expected.into_iter().map(Value::Bool).collect::<Vec<_>>()
    );

    // Items still in Node's setting have no Rust job.
    let mut legacy = vec![
        item("error", Some("job-held"), Some("Upload failed")),
        item("error", Some("job-held"), Some(INTERRUPTED_ERROR)),
    ];
    mark_outcomes(None, "default", &mut legacy).unwrap();
    assert_eq!(
        (&legacy[0]["outcome_unknown"], &legacy[1]["outcome_unknown"]),
        (&json!(false), &json!(true))
    );
}

#[test]
fn gre_2227_schema_58_keeps_every_pre_58_row_and_reinstalls_idempotently() {
    let directory = tempfile::tempdir().unwrap();
    open(directory.path());
    let db = database(directory.path());
    db.execute_batch(
        "INSERT INTO printer_send_queue(tenant_id,position,id,filename,artifact_path,printer_id,profile_id,match,wait_for_idle,start,state,checkoff_units,created_at,updated_at)
         VALUES('default',0,'q1','a.gcode','/a','p1',7,'pinned',1,0,'queued','[{\"part_id\":4,\"unit_index\":0}]','2026-11-06T00:00:00.000Z','2026-11-06T00:00:00.000Z');
         INSERT INTO print_link_grams(tenant_id,link_id,grams,units,basis,grams_per_mm,updated_at)
         VALUES('default','l1',12.5,1,'estimated',0.0025,'2026-11-06T00:00:00.000Z');
         ALTER TABLE printer_send_queue DROP COLUMN estimated_duration_seconds;
         ALTER TABLE printer_send_queue DROP COLUMN estimated_grams;
         ALTER TABLE printer_send_queue DROP COLUMN filament_color_id;
         ALTER TABLE print_link_grams DROP COLUMN estimated_duration_seconds;
         UPDATE app_settings SET value='57' WHERE tenant_id='default' AND key='schema_version';",
    )
    .unwrap();
    let rows = |db: &Connection| -> (String, String) {
        let queue = "SELECT json_array(id,filename,profile_id,state,checkoff_units,estimated_duration_seconds,estimated_grams,filament_color_id) FROM printer_send_queue";
        let grams = "SELECT json_array(link_id,grams,units,basis,grams_per_mm,estimated_duration_seconds) FROM print_link_grams";
        let one = |sql: &str| db.query_row(sql, [], |row| row.get(0)).unwrap();
        (one(queue), one(grams))
    };
    drop(db);
    let (owner, ready) = WriterOwner::open(directory.path(), Limits::default()).unwrap();
    assert_eq!((ready.version, ready.previous_version), (58, 57));
    owner.shutdown().unwrap();
    assert!(directory.path().join("backups/pre-schema58.db").exists());
    let db = database(directory.path());
    let upgraded = rows(&db);
    assert_eq!(
        upgraded,
        (
            r#"["q1","a.gcode",7,"queued","[{\"part_id\":4,\"unit_index\":0}]",null,null,null]"#
                .into(),
            r#"["l1",12.5,1,"estimated",0.0025,null]"#.into()
        )
    );
    // A step re-run after a crash adds nothing and changes no row.
    for table in ["printer_send_queue", "print_link_grams"] {
        install_schedule_columns(&db, table).unwrap();
    }
    assert_eq!(rows(&db), upgraded);
    drop(db);
    open(directory.path());
}
