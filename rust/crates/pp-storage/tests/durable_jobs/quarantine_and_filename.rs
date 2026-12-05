//! Filename-grouping, quarantine, and invalid-row diagnostic integration tests for durable jobs.

use super::*;

fn filename_payload(grouping: FilenameExport) -> Payload {
    Payload::ExportStlPack {
        profile_id: 1,
        missing_only: false,
        group_by: GroupBy::ColorDir,
        unit_tokens: vec![],
        filename_grouping: Some(grouping),
    }
}

fn filename_definition() -> FilenameExport {
    FilenameExport {
        definition: FilenameGrouping {
            name: "Print settings".into(),
            rules: vec![FilenameRule {
                suffix: "-A".into(),
                group: "Aesthetic".into(),
            }],
            overrides: [("part.stl".into(), "Unassigned".into())].into(),
        },
        arrangement: Arrangement::Group,
        group: Some("Aesthetic".into()),
        role: Some("Structural".into()),
    }
}

#[test]
fn filename_grouping_rejects_padded_reserved_labels_before_admission() {
    let (_path, owner) = fixture();
    for (index, reserved) in [" conflict ", "\tUnassigned\n", "\u{feff}CONFLICT\u{feff}"]
        .into_iter()
        .enumerate()
    {
        let mut grouping = filename_definition();
        grouping.definition.rules[0].group = reserved.into();
        assert!(
            call(
                &owner,
                UserOperation::Enqueue {
                    key: format!("reserved-rule-{index}"),
                    payload_version: 1,
                    payload: filename_payload(grouping),
                },
            )
            .is_err()
        );
    }
    for (index, reserved) in [" conflict ", "\u{feff}Conflict\t"].into_iter().enumerate() {
        let mut grouping = filename_definition();
        grouping
            .definition
            .overrides
            .insert("part.stl".into(), reserved.into());
        assert!(
            call(
                &owner,
                UserOperation::Enqueue {
                    key: format!("reserved-override-{index}"),
                    payload_version: 1,
                    payload: filename_payload(grouping),
                },
            )
            .is_err()
        );
    }
    let mut grouping = filename_definition();
    grouping.definition.rules[0].group = "\u{0085}Aesthetic\u{0085}".into();
    assert!(
        call(
            &owner,
            UserOperation::Enqueue {
                key: "non-js-whitespace".into(),
                payload_version: 1,
                payload: filename_payload(grouping),
            },
        )
        .is_err()
    );
    owner.shutdown().unwrap();
}

#[test]
fn filename_grouping_normalizes_before_hashing_and_persistence() {
    let (path, owner) = fixture();
    let canonical = filename_definition();
    let mut padded = canonical.clone();
    padded.definition.name = "\u{feff} Print settings \t".into();
    padded.definition.rules[0].suffix = "\n -A \r".into();
    padded.definition.rules[0].group = "\u{00a0} Aesthetic \u{feff}".into();
    padded
        .definition
        .overrides
        .insert("part.stl".into(), " Unassigned ".into());
    padded.group = Some(" Aesthetic ".into());
    padded.role = Some("\tStructural\n".into());
    let first = enqueue(&owner, "normalized-filename", filename_payload(padded));
    assert_eq!(first.payload, filename_payload(canonical.clone()));
    let same = enqueue(
        &owner,
        "normalized-filename",
        filename_payload(canonical.clone()),
    );
    assert_eq!(first.job_id, same.job_id);
    assert_eq!(first.state_version, same.state_version);
    let mut bounded = canonical.clone();
    bounded.definition.rules[0].group = format!(" {} ", "A".repeat(80));
    bounded.group = None;
    let bounded = enqueue(&owner, "trim-before-length", filename_payload(bounded));
    let Payload::ExportStlPack {
        filename_grouping: Some(grouping),
        ..
    } = bounded.payload
    else {
        panic!("Expected filename grouping");
    };
    assert_eq!(grouping.definition.rules[0].group, "A".repeat(80));
    owner.shutdown().unwrap();
    let (owner, _) = WriterOwner::open(&path, Limits::default()).unwrap();
    assert_eq!(
        get(&owner, &first.job_id).payload,
        filename_payload(canonical)
    );
    owner.shutdown().unwrap();
}

#[test]
fn gre_526_startup_surfaces_queued_oversized_documents() {
    let (path, owner) = fixture();
    let damaged = enqueue(&owner, "damaged", Payload::CheckSourceUpdates {});
    let healthy = enqueue(&owner, "healthy", Payload::CheckSourceUpdates {});
    owner.shutdown().unwrap();
    let raw = Connection::open(path.join("print-partner.db")).unwrap();
    let document = format!("{{\"padding\":\"{}\"}}", "x".repeat(JOB_DOC_SIZE_LIMIT));
    raw.execute(
        "UPDATE durable_jobs SET document=?2 WHERE id=?1",
        rusqlite::params![damaged.job_id, document],
    )
    .unwrap();
    drop(raw);

    for _ in 0..2 {
        let (owner, _) = WriterOwner::open(&path, Limits::default()).unwrap();
        let Outcome::Quarantined(rows) = call(
            &owner,
            UserOperation::Quarantined {
                before: None,
                limit: 200,
            },
        )
        .unwrap() else {
            panic!("Expected quarantine list");
        };
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].job_id, damaged.job_id);
        assert!(rows[0].reason.contains("131072-byte limit"));
        let Outcome::List(rows) =
            call(&owner, UserOperation::List(JobListQuery::default())).unwrap()
        else {
            panic!("Expected list");
        };
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].job_id, healthy.job_id);
        owner.shutdown().unwrap();
    }
    let stored: (String, String, i64) = readonly(&path)
        .query_row(
            "SELECT document,state,version FROM durable_jobs WHERE id=?1",
            [&damaged.job_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        stored,
        (document, "quarantined".into(), damaged.state_version + 1)
    );
}

#[test]
fn gre_526_recovery_growth_does_not_block_startup_or_restart() {
    let (path, owner) = fixture();
    let damaged = enqueue(&owner, "damaged", Payload::CheckSourceUpdates {});
    let healthy = enqueue(&owner, "healthy", Payload::CheckSourceUpdates {});
    owner.shutdown().unwrap();
    let raw = Connection::open(path.join("print-partner.db")).unwrap();
    let original: String = raw
        .query_row(
            "SELECT document FROM durable_jobs WHERE id=?1",
            [&damaged.job_id],
            |row| row.get(0),
        )
        .unwrap();
    let mut value: serde_json::Value = serde_json::from_str(&original).unwrap();
    value["state"] = "running".into();
    value["state_version"] = 9.into();
    value["generation"] = 9.into();
    value["attempt"] = 1.into();
    value["lease_until"] = 0.into();
    value["_attempt_fence"] = "".into();
    value["_attempt_worker"] = "".into();
    value["recovery"] = "".into();
    let width = JOB_DOC_SIZE_LIMIT - serde_json::to_string(&value).unwrap().len();
    value["recovery"] = "x".repeat(width).into();
    let document = serde_json::to_string(&value).unwrap();
    assert_eq!(document.len(), JOB_DOC_SIZE_LIMIT);
    raw.execute("UPDATE durable_jobs SET document=?2,state='running',version=9,generation=9,lease_until=0 WHERE id=?1",
        rusqlite::params![damaged.job_id, document]).unwrap();
    drop(raw);

    for _ in 0..2 {
        let (owner, _) = WriterOwner::open(&path, Limits::default()).unwrap();
        let Outcome::Quarantined(rows) = call(
            &owner,
            UserOperation::Quarantined {
                before: None,
                limit: 200,
            },
        )
        .unwrap() else {
            panic!("Expected quarantine list");
        };
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].job_id, damaged.job_id);
        assert!(
            call(
                &owner,
                UserOperation::Get {
                    job_id: damaged.job_id.clone()
                }
            )
            .is_err()
        );
        let Outcome::List(rows) =
            call(&owner, UserOperation::List(JobListQuery::default())).unwrap()
        else {
            panic!("Expected list");
        };
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].job_id, healthy.job_id);
        owner.shutdown().unwrap();
    }
    let stored: (String, String, i64) = readonly(&path)
        .query_row(
            "SELECT document,state,version FROM durable_jobs WHERE id=?1",
            [&damaged.job_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(stored, (document, "quarantined".into(), 10));
}

#[test]
fn gre_526_startup_and_load_skip_and_log_invalid_saved_rows() {
    use sha2::{Digest, Sha256};
    const CHILD_DATA_DIR: &str = "PP_GRE_526_CHILD_DATA_DIR";
    if let Some(path) = std::env::var_os(CHILD_DATA_DIR) {
        let (owner, _) = WriterOwner::open(&PathBuf::from(path), Limits::default()).unwrap();
        let records = match call(&owner, UserOperation::List(JobListQuery::default())).unwrap() {
            Outcome::List(records) => records,
            _ => panic!("Expected list"),
        };
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].state, PersistentState::Queued);
        assert_eq!(records[0].generation, 2);
        assert_eq!(get(&owner, &records[0].job_id).job_id, records[0].job_id);
        owner.shutdown().unwrap();
        return;
    }

    let (path, owner) = fixture();
    let healthy = enqueue(&owner, "healthy", Payload::CheckSourceUpdates {});
    owner
        .job_worker(admission())
        .unwrap()
        .claim()
        .unwrap()
        .unwrap();
    owner.shutdown().unwrap();
    let raw = Connection::open(path.join("print-partner.db")).unwrap();
    let document: String = raw
        .query_row(
            "SELECT document FROM durable_jobs WHERE id=?1",
            [&healthy.job_id],
            |row| row.get(0),
        )
        .unwrap();
    let mut oversized: serde_json::Value = serde_json::from_str(&document).unwrap();
    oversized["job_id"] = "oversized-row".into();
    oversized["recovery"] = "x".repeat(JOB_DOC_SIZE_LIMIT).into();
    let oversized = serde_json::to_string(&oversized).unwrap();
    assert!(oversized.len() > JOB_DOC_SIZE_LIMIT);
    for (id, document) in [("corrupt-row", "{}"), ("oversized-row", oversized.as_str())] {
        // Valid JSON with invalid job data can be inserted despite the JSON expression index.
        raw.execute(
            "INSERT INTO durable_jobs(id,tenant,kind,state,resource,version,generation,lease_until,created,updated,document)
             SELECT ?1,tenant,kind,state,resource,version,generation,lease_until,created,updated,?2 FROM durable_jobs WHERE id=?3",
            rusqlite::params![id, document, healthy.job_id],
        ).unwrap();
    }
    drop(raw);

    let output = child_process::command(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "quarantine_and_filename::gre_526_startup_and_load_skip_and_log_invalid_saved_rows",
            "--nocapture",
        ])
        .env(CHILD_DATA_DIR, &path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let log = String::from_utf8(output.stderr).unwrap();
    for id in ["corrupt-row", "oversized-row"] {
        let job_ref = hex::encode(Sha256::digest(id.as_bytes()));
        assert!(
            log.contains(&format!("job_ref={}", &job_ref[..16])),
            "{log}"
        );
        assert!(!log.contains(id), "{log}");
    }
    assert!(
        log.contains(&format!("exceeding the {JOB_DOC_SIZE_LIMIT}-byte limit")),
        "{log}"
    );
    let raw = readonly(&path);
    let stored: String = raw
        .query_row(
            "SELECT document FROM durable_jobs WHERE id='oversized-row'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stored, oversized);
    let corrupt: String = raw
        .query_row(
            "SELECT document FROM durable_jobs WHERE id='corrupt-row'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(corrupt, "{}");
}

#[test]
fn gre_526_startup_diagnostics_are_bounded_and_redacted() {
    const CHILD_DATA_DIR: &str = "PP_GRE_526_REDACTION_CHILD_DATA_DIR";
    if let Some(path) = std::env::var_os(CHILD_DATA_DIR) {
        let (owner, _) = WriterOwner::open(&PathBuf::from(path), Limits::default()).unwrap();
        let Outcome::Quarantined(rows) = call(
            &owner,
            UserOperation::Quarantined {
                before: None,
                limit: 200,
            },
        )
        .unwrap() else {
            panic!("Expected quarantine list");
        };
        assert_eq!(rows.len(), 20);
        for row in rows {
            assert_eq!(
                row.reason,
                "Invalid durable job document; operator inspection required"
            );
        }
        let Outcome::List(rows) =
            call(&owner, UserOperation::List(JobListQuery::default())).unwrap()
        else {
            panic!("Expected list");
        };
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].state, PersistentState::Queued);
        owner.shutdown().unwrap();
        return;
    }

    let (path, owner) = fixture();
    let healthy = enqueue(&owner, "healthy", Payload::CheckSourceUpdates {});
    owner.shutdown().unwrap();
    let raw = Connection::open(path.join("print-partner.db")).unwrap();
    let original: String = raw
        .query_row(
            "SELECT document FROM durable_jobs WHERE id=?1",
            [&healthy.job_id],
            |row| row.get(0),
        )
        .unwrap();
    let mut document: serde_json::Value = serde_json::from_str(&original).unwrap();
    document["state"] = format!("sensitive-document-value{}", "x".repeat(8192)).into();
    let document = serde_json::to_string(&document).unwrap();
    for index in 0..20 {
        let id = format!("sensitive-row-id\n{}-{index}", "y".repeat(8192));
        raw.execute("INSERT INTO durable_jobs(id,tenant,kind,state,resource,version,generation,lease_until,created,updated,document)
            SELECT ?1,tenant,kind,state,resource,version,generation,lease_until,created,updated,?2 FROM durable_jobs WHERE id=?3",
            rusqlite::params![id, document, healthy.job_id]).unwrap();
    }
    drop(raw);
    let output = child_process::command(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "quarantine_and_filename::gre_526_startup_diagnostics_are_bounded_and_redacted",
            "--nocapture",
        ])
        .env(CHILD_DATA_DIR, &path)
        .output()
        .unwrap();
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {log}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(!log.contains("sensitive-"), "{log}");
    assert!(log.lines().count() <= 27, "{log}");
    assert!(log.lines().all(|line| line.len() <= 200), "{log}");
    assert!(
        log.contains("Additional invalid durable job rows skipped: 12"),
        "{log}"
    );
}

#[test]
fn invalid_attempts_do_not_consume_worker_capacity_but_keep_printer_reservations() {
    for effect_admitted in [false, true] {
        for expired in [false, true] {
            for total in [1, 4] {
                let (path, owner) = fixture();
                let damaged = enqueue(&owner, "damaged", printer("uncertain-printer"));
                let mut limits = admission();
                limits.total = total;
                let worker = owner.job_worker(limits.clone()).unwrap();
                let claimed_attempt!(_, mut lease) = worker.claim().unwrap().unwrap();
                if effect_admitted {
                    worker
                        .update(
                            &mut lease,
                            WorkerOperation::BeginEffect(intent(
                                EffectOperation::PrinterUpload,
                                "uncertain-printer",
                            )),
                        )
                        .unwrap();
                }
                let blocked = enqueue(&owner, "blocked", printer("uncertain-printer"));
                let healthy = enqueue(&owner, "healthy", printer("healthy-printer"));
                owner.shutdown().unwrap();
                let raw = Connection::open(path.join("print-partner.db")).unwrap();
                raw.execute(
                    "UPDATE durable_jobs SET document='{}',lease_until=?2 WHERE id=?1",
                    rusqlite::params![damaged.job_id, if expired { 0 } else { i64::MAX }],
                )
                .unwrap();
                let before: (String, String, String, i64, i64, i64) = raw.query_row(
                    "SELECT document,state,resource,version,generation,lease_until FROM durable_jobs WHERE id=?1",
                    [&damaged.job_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
                ).unwrap();
                drop(raw);

                let (owner, _) = WriterOwner::open(&path, Limits::default()).unwrap();
                let Outcome::Quarantined(records) = call(
                    &owner,
                    UserOperation::Quarantined {
                        before: None,
                        limit: 1,
                    },
                )
                .unwrap() else {
                    panic!("Expected quarantined rows");
                };
                assert_eq!(records.len(), 1);
                assert_eq!(records[0].job_id, damaged.job_id);
                assert!(!records[0].reason.is_empty());
                assert_eq!(
                    records[0].uncertain_resource.as_deref(),
                    Some("printer:uncertain-printer")
                );
                let worker = owner.job_worker(limits).unwrap();
                let claimed_attempt!(claimed, mut lease) = worker.claim().unwrap().unwrap();
                assert_eq!(claimed.job_id, healthy.job_id);
                worker.update(&mut lease, WorkerOperation::Fail).unwrap();
                assert!(worker.claim().unwrap().is_none());
                assert_eq!(get(&owner, &blocked.job_id).state, PersistentState::Queued);
                owner.shutdown().unwrap();
                let after: (String, String, String, i64, i64, Option<i64>) = readonly(&path).query_row(
                    "SELECT document,state,resource,version,generation,lease_until FROM durable_jobs WHERE id=?1",
                    [&damaged.job_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
                ).unwrap();
                assert_eq!(after.0, before.0); // Preserve the damaged document exactly.
                assert_eq!(after.1, "quarantined");
                assert_eq!(after.2, before.2); // Preserve the uncertain resource reservation.
                assert_eq!(after.3, before.3 + 1);
                assert_eq!(after.4, before.4);
                assert_eq!(after.5, None);
                let event: String = readonly(&path).query_row(
                    "SELECT event FROM durable_job_history WHERE job_id=?1 ORDER BY version DESC LIMIT 1",
                    [&damaged.job_id], |row| row.get(0),
                ).unwrap();
                assert_eq!(event, "document_quarantined_resource_uncertain");
            }
        }
    }
}

#[test]
fn list_limit_skips_invalid_newest_rows_and_returns_a_usable_cursor() {
    let (path, owner) = fixture();
    let older = enqueue(&owner, "older", Payload::CheckSourceUpdates {});
    let healthy = enqueue(&owner, "healthy", Payload::CheckSourceUpdates {});
    let damaged = enqueue(&owner, "damaged", Payload::CheckSourceUpdates {});
    owner.shutdown().unwrap();
    let raw = Connection::open(path.join("print-partner.db")).unwrap();
    // Give each row a distinct, deterministic ordering in both document and index.
    for (id, updated) in [
        (&older.job_id, 1),
        (&healthy.job_id, 2),
        (&damaged.job_id, 3),
    ] {
        raw.execute(
            "UPDATE durable_jobs SET updated=?2,document=json_set(document,'$.updated_at',?2) WHERE id=?1",
            rusqlite::params![id, updated],
        ).unwrap();
    }
    raw.execute(
        "UPDATE durable_jobs SET document='{}' WHERE id=?1",
        [&damaged.job_id],
    )
    .unwrap();
    drop(raw);
    let (owner, _) = WriterOwner::open(&path, Limits::default()).unwrap();
    let mut query = JobListQuery {
        limit: 1,
        ..JobListQuery::default()
    };
    for expected in [&healthy.job_id, &older.job_id] {
        let Outcome::List(records) = call(&owner, UserOperation::List(query.clone())).unwrap()
        else {
            panic!("Expected list");
        };
        assert_eq!(records.len(), 1);
        assert_eq!(&records[0].job_id, expected);
        query.before = Some((records[0].updated_at, records[0].job_id.clone()));
    }
    let Outcome::List(records) = call(&owner, UserOperation::List(query)).unwrap() else {
        panic!("Expected list");
    };
    assert!(records.is_empty());
    owner.shutdown().unwrap();
}

#[test]
fn bound_printer_start_finish_none_uses_confirmed_start_receipt() {
    let (_, owner) = fixture();
    let parent = uploaded_only_parent(&owner, "finish-child-parent", "finish-child-printer");
    let child = job(enqueue_start(&owner, "finish-child", &parent.job_id).unwrap());
    let Payload::PrinterStart(request) = &child.payload else {
        panic!("start payload")
    };
    let mut start = request.upload_effect().unwrap().intent.clone();
    start.operation = EffectOperation::PrinterStart;
    let worker = owner.job_worker(admission()).unwrap();
    let claimed_attempt!(claimed, mut lease) = worker.claim().unwrap().unwrap();
    assert_eq!(claimed.job_id, child.job_id);
    assert!(
        worker
            .update(&mut lease, WorkerOperation::Finish(None))
            .is_err()
    );
    let receipt = begin_and_confirm(&worker, &mut lease, start, "child-start-result");
    let done = worker
        .update(&mut lease, WorkerOperation::Finish(None))
        .unwrap();
    assert_eq!(done.state, PersistentState::Succeeded);
    assert_eq!(done.progress, Some(100));
    assert_eq!(done.result, Some(receipt));
    assert_eq!(
        serde_json::to_value(get(&owner, &child.job_id)).unwrap(),
        serde_json::to_value(done).unwrap()
    );
    owner.shutdown().unwrap();
}
