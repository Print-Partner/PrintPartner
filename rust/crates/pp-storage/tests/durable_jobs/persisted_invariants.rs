//! Persisted effect-outcome and parent/child corruption invariant integration tests for durable jobs.

use super::*;

#[test]
fn invalid_persisted_effect_outcomes_fail_closed() {
    let (path, owner) = fixture();
    let parent = denied_start_parent(&owner, "tamper-unresolved", "tamper-unresolved-printer", 90);
    owner.shutdown().unwrap();
    let raw = Connection::open(path.join("print-partner.db")).unwrap();
    raw.execute(
        "UPDATE durable_jobs SET document=json_remove(document,'$.effects[1].no_effect') WHERE id=?1",
        [&parent.job_id],
    )
    .unwrap();
    drop(raw);
    assert_invalid_job_skipped_on_restart(&path, &parent.job_id);

    let (path, owner) = fixture();
    let parent = denied_start_parent(&owner, "tamper-conflict", "tamper-conflict-printer", 100);
    owner.shutdown().unwrap();
    let raw = Connection::open(path.join("print-partner.db")).unwrap();
    raw.execute(
        "UPDATE durable_jobs SET document=json_set(document,'$.effects[0].no_effect',json('true')) WHERE id=?1",
        [&parent.job_id],
    )
    .unwrap();
    drop(raw);
    assert_invalid_job_skipped_on_restart(&path, &parent.job_id);

    let (path, owner) = fixture();
    let parent = denied_start_parent(&owner, "tamper-running", "tamper-running-printer", 110);
    owner.shutdown().unwrap();
    let raw = Connection::open(path.join("print-partner.db")).unwrap();
    raw.execute(
        "UPDATE durable_jobs SET state='running',document=json_set(document,'$.state','running') WHERE id=?1",
        [&parent.job_id],
    )
    .unwrap();
    drop(raw);
    assert_invalid_job_skipped_on_restart(&path, &parent.job_id);

    for (index, operation) in ["printer_start", "printer_upload_and_start"]
        .into_iter()
        .enumerate()
    {
        let (path, owner) = fixture();
        let parent = denied_start_parent(
            &owner,
            &format!("tamper-confirmed-{index}"),
            &format!("tamper-confirmed-printer-{index}"),
            120 + index as u64,
        );
        owner.shutdown().unwrap();
        let raw = Connection::open(path.join("print-partner.db")).unwrap();
        raw.execute(
            "UPDATE durable_jobs SET document=json_set(json_remove(document,'$.effects[1].no_effect'),'$.effects[1].confirmed',json('true'),'$.effects[1].intent.operation',?2,'$.effects[1].receipt',json_object('receipt_id',?3,'content_hash',json_extract(document,'$.effects[1].intent.content_hash'),'target',json_extract(document,'$.effects[1].intent.target'))) WHERE id=?1",
            rusqlite::params![parent.job_id, operation, format!("tampered-confirmed-{index}")],
        )
        .unwrap();
        drop(raw);
        assert_invalid_job_skipped_on_restart(&path, &parent.job_id);
    }

    let (path, owner) = fixture();
    let parent = denied_start_parent(&owner, "tamper-receipt", "tamper-receipt-printer", 112);
    owner.shutdown().unwrap();
    let raw = Connection::open(path.join("print-partner.db")).unwrap();
    raw.execute(
        "UPDATE durable_jobs SET document=json_set(document,'$.effects[0].receipt.content_hash',?2) WHERE id=?1",
        rusqlite::params![parent.job_id, "f".repeat(64)],
    )
    .unwrap();
    drop(raw);
    assert_invalid_job_skipped_on_restart(&path, &parent.job_id);

    let (path, owner) = fixture();
    let parent = denied_start_parent(&owner, "tamper-operation", "tamper-operation-printer", 115);
    owner.shutdown().unwrap();
    let raw = Connection::open(path.join("print-partner.db")).unwrap();
    raw.execute(
        "UPDATE durable_jobs SET document=json_set(document,'$.effects[1].intent.operation','local_artifact') WHERE id=?1",
        [&parent.job_id],
    )
    .unwrap();
    drop(raw);
    assert_invalid_job_skipped_on_restart(&path, &parent.job_id);
}
#[test]
fn uploaded_only_result_tamper_rejects_decode_and_child_binding() {
    let (path, owner) = fixture();
    enqueue(&owner, "tamper-result", printer("tamper-result-printer"));
    let worker = owner.job_worker(admission()).unwrap();
    let claimed_attempt!(_, mut lease) = worker.claim().unwrap().unwrap();
    let upload = distinct_intent(EffectOperation::PrinterUpload, "tamper-result-printer", 120);
    begin_and_confirm(&worker, &mut lease, upload, "tamper-upload-receipt");
    let spoolman = distinct_intent(
        EffectOperation::SpoolmanDeduction,
        "spoolman:tamper-result",
        121,
    );
    let spoolman_receipt =
        begin_and_confirm(&worker, &mut lease, spoolman, "tamper-spoolman-receipt");
    let uncertain = worker.update(&mut lease, WorkerOperation::Fail).unwrap();
    let parent = job(reconcile(
        &owner,
        &uncertain,
        Decision::ConfirmSucceeded,
        Some(spoolman_receipt),
    )
    .unwrap());
    let raw = Connection::open(path.join("print-partner.db")).unwrap();
    raw.execute(
        "UPDATE durable_jobs SET document=json_set(document,'$.result',json_extract(document,'$.effects[1].receipt')) WHERE id=?1",
        [&parent.job_id],
    )
    .unwrap();
    drop(raw);
    assert!(enqueue_start(&owner, "tampered-result-child", &parent.job_id).is_err());
    owner.shutdown().unwrap();
    assert_invalid_job_skipped_on_restart(&path, &parent.job_id);
}
#[test]
fn retained_parent_rejects_embedded_job_id_mismatch_without_writes() {
    let (path, owner) = fixture();
    let parent = uploaded_only_parent(&owner, "live-id-parent", "live-id-printer");
    let raw = Connection::open(path.join("print-partner.db")).unwrap();
    raw.execute(
        "UPDATE durable_jobs SET document=json_set(document,'$.job_id','embedded-other-id') WHERE id=?1",
        [&parent.job_id],
    )
    .unwrap();
    let before: (String, i64, i64) = raw
        .query_row(
            "SELECT document,(SELECT COUNT(*) FROM durable_job_history),(SELECT COUNT(*) FROM durable_job_keys) FROM durable_jobs WHERE id=?1",
            [&parent.job_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    drop(raw);
    assert!(enqueue_start(&owner, "live-id-child", &parent.job_id).is_err());
    let raw = readonly(&path);
    let after: (String, i64, i64) = raw
        .query_row(
            "SELECT document,(SELECT COUNT(*) FROM durable_job_history),(SELECT COUNT(*) FROM durable_job_keys) FROM durable_jobs WHERE id=?1",
            [&parent.job_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(after, before);
    drop(raw);
    owner.shutdown().unwrap();

    let (path, owner) = fixture();
    let parent = uploaded_only_parent(&owner, "archive-id-parent", "archive-id-printer");
    owner.shutdown().unwrap();
    let raw = Connection::open(path.join("print-partner.db")).unwrap();
    raw.execute(
        "UPDATE durable_jobs SET updated=updated-172800,document=json_set(document,'$.updated_at',updated-172800) WHERE id=?1",
        [&parent.job_id],
    )
    .unwrap();
    drop(raw);
    let owner = WriterOwner::open(&path, Limits::default()).unwrap().0;
    assert_eq!(owner.retain_jobs(1, 1).unwrap(), 1);
    let raw = Connection::open(path.join("print-partner.db")).unwrap();
    raw.execute(
        "UPDATE durable_job_keys SET archived_document=json_set(archived_document,'$.job_id','embedded-other-id') WHERE job_id=?1",
        [&parent.job_id],
    )
    .unwrap();
    let before: (String, i64, i64) = raw
        .query_row(
            "SELECT archived_document,(SELECT COUNT(*) FROM durable_jobs),(SELECT COUNT(*) FROM durable_job_history) FROM durable_job_keys WHERE job_id=?1",
            [&parent.job_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    drop(raw);
    assert!(enqueue_start(&owner, "archive-id-child", &parent.job_id).is_err());
    let raw = readonly(&path);
    let after: (String, i64, i64) = raw
        .query_row(
            "SELECT archived_document,(SELECT COUNT(*) FROM durable_jobs),(SELECT COUNT(*) FROM durable_job_history) FROM durable_job_keys WHERE job_id=?1",
            [&parent.job_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(after, before);
    drop(raw);
    owner.shutdown().unwrap();
}
#[test]
fn denied_start_child_failure_allows_only_a_fresh_deliberate_key() {
    let (_, owner) = fixture();
    let parent = uploaded_only_parent(&owner, "denied-child-parent", "denied-child-printer");
    let parent_before = serde_json::to_vec(&parent).unwrap();
    let child = job(enqueue_start(&owner, "denied-child", &parent.job_id).unwrap());
    let Payload::PrinterStart(request) = &child.payload else {
        panic!("printer start payload")
    };
    let upload = request.upload_effect().unwrap().clone();
    let mut start = upload.intent.clone();
    start.operation = EffectOperation::PrinterStart;
    let worker = owner.job_worker(admission()).unwrap();
    let claimed_attempt!(claimed, mut lease) = worker.claim().unwrap().unwrap();
    assert_eq!(claimed.job_id, child.job_id);
    worker
        .update(&mut lease, WorkerOperation::BeginEffect(start))
        .unwrap();
    let uncertain = worker.update(&mut lease, WorkerOperation::Fail).unwrap();
    assert!(enqueue_start(&owner, "denied-child-fresh", &parent.job_id).is_err());
    assert_eq!(
        job(enqueue_start(&owner, "denied-child", &parent.job_id).unwrap()).job_id,
        child.job_id
    );
    let failed = job(reconcile(&owner, &uncertain, Decision::ConfirmNoEffect, None).unwrap());
    assert_eq!(failed.state, PersistentState::Failed);
    assert_eq!(failed.effects.len(), 1);
    assert_eq!(
        failed.effects[0].intent.operation,
        EffectOperation::PrinterStart
    );
    assert!(failed.effects[0].no_effect);
    assert!(!failed.effects[0].confirmed);
    assert!(failed.effects[0].receipt.is_none());
    assert_eq!(
        job(enqueue_start(&owner, "denied-child", &parent.job_id).unwrap()).job_id,
        child.job_id
    );
    let retry = job(enqueue_start(&owner, "denied-child-fresh", &parent.job_id).unwrap());
    assert_ne!(retry.job_id, child.job_id);
    assert!(retry.effects.is_empty());
    assert_eq!(
        serde_json::to_vec(&get(&owner, &parent.job_id)).unwrap(),
        parent_before
    );
    owner.shutdown().unwrap();
}
#[test]
fn persisted_effect_outcome_truth_table_accepts_exactly_three_shapes() {
    let (path, owner) = fixture();
    let worker = owner.job_worker(admission()).unwrap();
    let cases = [
        (false, false, false, true),
        (false, false, true, false),
        (false, true, false, true),
        (false, true, true, false),
        (true, false, false, false),
        (true, false, true, true),
        (true, true, false, false),
        (true, true, true, false),
    ];
    for (index, (confirmed, no_effect, has_receipt, valid)) in cases.into_iter().enumerate() {
        let printer_id = format!("outcome-printer-{index}");
        let queued = enqueue(&owner, &format!("outcome-{index}"), printer(&printer_id));
        let claimed_attempt!(claimed, mut lease) = worker.claim().unwrap().unwrap();
        assert_eq!(claimed.job_id, queued.job_id);
        let combined = distinct_intent(
            EffectOperation::PrinterUploadAndStart,
            &printer_id,
            300 + index as u64,
        );
        worker
            .update(&mut lease, WorkerOperation::BeginEffect(combined))
            .unwrap();
        let uncertain = worker.update(&mut lease, WorkerOperation::Fail).unwrap();
        let failed = job(reconcile(&owner, &uncertain, Decision::ConfirmNoEffect, None).unwrap());
        assert_eq!(failed.state, PersistentState::Failed);
        let raw = Connection::open(path.join("print-partner.db")).unwrap();
        let document: String = raw
            .query_row(
                "SELECT document FROM durable_jobs WHERE id=?1",
                [&failed.job_id],
                |row| row.get(0),
            )
            .unwrap();
        let mut document: serde_json::Value = serde_json::from_str(&document).unwrap();
        document["effects"][0]["confirmed"] = confirmed.into();
        document["effects"][0]["no_effect"] = no_effect.into();
        document["effects"][0]["receipt"] = if has_receipt {
            serde_json::json!({
                "receipt_id": format!("outcome-receipt-{index}"),
                "content_hash": document["effects"][0]["intent"]["content_hash"],
                "target": document["effects"][0]["intent"]["target"]
            })
        } else {
            serde_json::Value::Null
        };
        raw.execute(
            "UPDATE durable_jobs SET document=?2 WHERE id=?1",
            rusqlite::params![failed.job_id, document.to_string()],
        )
        .unwrap();
        drop(raw);
        assert_eq!(
            call(
                &owner,
                UserOperation::Get {
                    job_id: failed.job_id,
                },
            )
            .is_ok(),
            valid,
            "outcome case {index}"
        );
    }
    owner.shutdown().unwrap();
}
#[test]
fn duplicate_confirmed_upload_parent_rejects_read_and_bind_but_allows_restart() {
    let (path, owner) = fixture();
    let parent = uploaded_only_parent(&owner, "duplicate-upload-parent", "duplicate-printer");
    let raw = Connection::open(path.join("print-partner.db")).unwrap();
    raw.execute(
        "UPDATE durable_jobs SET document=json_insert(document,'$.effects[#]',json_extract(document,'$.effects[0]')) WHERE id=?1",
        [&parent.job_id],
    )
    .unwrap();
    let before: (String, i64, i64, i64) = raw
        .query_row(
            "SELECT document,(SELECT COUNT(*) FROM durable_jobs),(SELECT COUNT(*) FROM durable_job_history),(SELECT COUNT(*) FROM durable_job_keys) FROM durable_jobs WHERE id=?1",
            [&parent.job_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    drop(raw);
    assert!(
        call(
            &owner,
            UserOperation::Get {
                job_id: parent.job_id.clone(),
            },
        )
        .is_err()
    );
    assert!(enqueue_start(&owner, "duplicate-upload-child", &parent.job_id).is_err());
    let after: (String, i64, i64, i64) = readonly(&path)
        .query_row(
            "SELECT document,(SELECT COUNT(*) FROM durable_jobs),(SELECT COUNT(*) FROM durable_job_history),(SELECT COUNT(*) FROM durable_job_keys) FROM durable_jobs WHERE id=?1",
            [&parent.job_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(after, before);
    owner.shutdown().unwrap();
    assert_invalid_job_skipped_on_restart(&path, &parent.job_id);
}
#[test]
fn uploaded_only_persisted_proof_rejects_independent_corruptions() {
    let (path, owner) = fixture();
    let parent = denied_start_parent(
        &owner,
        "proof-corruption-parent",
        "proof-corruption-printer",
        400,
    );
    let raw = Connection::open(path.join("print-partner.db")).unwrap();
    let original: String = raw
        .query_row(
            "SELECT document FROM durable_jobs WHERE id=?1",
            [&parent.job_id],
            |row| row.get(0),
        )
        .unwrap();
    for case in 0..4 {
        let mut document: serde_json::Value = serde_json::from_str(&original).unwrap();
        match case {
            0 => {
                let denied_start = document["effects"][1].clone();
                document["effects"]
                    .as_array_mut()
                    .unwrap()
                    .push(denied_start);
            }
            1 => document["payload"]["payload"]["printer_id"] = "other-printer".into(),
            2 => document["effects"]
                .as_array_mut()
                .unwrap()
                .push(serde_json::json!({
                    "intent": {
                        "operation": "spoolman_deduction",
                        "basis_hash": "c".repeat(64),
                        "content_hash": "d".repeat(64),
                        "target": "spoolman:unresolved"
                    },
                    "attempt": 1,
                    "generation": 1,
                    "confirmed": false,
                    "receipt": null
                })),
            3 => document["payload"]["payload"]["start"] = false.into(),
            _ => unreachable!(),
        }
        raw.execute(
            "UPDATE durable_jobs SET document=?2 WHERE id=?1",
            rusqlite::params![parent.job_id, document.to_string()],
        )
        .unwrap();
        assert!(
            call(
                &owner,
                UserOperation::Get {
                    job_id: parent.job_id.clone(),
                },
            )
            .is_err(),
            "proof corruption {case}"
        );
        assert!(
            enqueue_start(
                &owner,
                &format!("proof-corruption-child-{case}"),
                &parent.job_id,
            )
            .is_err(),
            "proof binding {case}"
        );
    }
    raw.execute(
        "UPDATE durable_jobs SET document=?2 WHERE id=?1",
        rusqlite::params![parent.job_id, original],
    )
    .unwrap();
    drop(raw);
    assert_eq!(
        get(&owner, &parent.job_id).state,
        PersistentState::UploadedOnly
    );
    owner.shutdown().unwrap();
}
#[test]
fn non_uploaded_confirmed_receipt_mismatch_fails_get() {
    let (path, owner) = fixture();
    let worker = owner.job_worker(admission()).unwrap();
    let mut no_start = printer("receipt-mismatch-printer");
    let Payload::PrinterUpload { start, .. } = &mut no_start else {
        unreachable!()
    };
    *start = false;
    let queued = enqueue(&owner, "receipt-mismatch", no_start);
    let claimed_attempt!(claimed, mut lease) = worker.claim().unwrap().unwrap();
    assert_eq!(claimed.job_id, queued.job_id);
    let upload = distinct_intent(
        EffectOperation::PrinterUpload,
        "receipt-mismatch-printer",
        500,
    );
    let upload_receipt = begin_and_confirm(&worker, &mut lease, upload, "receipt-mismatch");
    let succeeded = worker
        .update(&mut lease, WorkerOperation::Finish(Some(upload_receipt)))
        .unwrap();
    assert_eq!(succeeded.state, PersistentState::Succeeded);
    let raw = Connection::open(path.join("print-partner.db")).unwrap();
    raw.execute(
        "UPDATE durable_jobs SET document=json_set(document,'$.effects[0].receipt.content_hash',?2) WHERE id=?1",
        rusqlite::params![succeeded.job_id, "f".repeat(64)],
    )
    .unwrap();
    drop(raw);
    assert!(
        call(
            &owner,
            UserOperation::Get {
                job_id: succeeded.job_id,
            },
        )
        .is_err()
    );
    owner.shutdown().unwrap();
}
#[test]
fn denied_effect_on_running_fails_get() {
    let (path, owner) = fixture();
    let worker = owner.job_worker(admission()).unwrap();

    let denied = enqueue(&owner, "running-denied", printer("running-denied-printer"));
    let claimed_attempt!(claimed, mut lease) = worker.claim().unwrap().unwrap();
    assert_eq!(claimed.job_id, denied.job_id);
    worker
        .update(
            &mut lease,
            WorkerOperation::BeginEffect(distinct_intent(
                EffectOperation::PrinterUploadAndStart,
                "running-denied-printer",
                501,
            )),
        )
        .unwrap();
    let uncertain = worker.update(&mut lease, WorkerOperation::Fail).unwrap();
    let failed = job(reconcile(&owner, &uncertain, Decision::ConfirmNoEffect, None).unwrap());
    let raw = Connection::open(path.join("print-partner.db")).unwrap();
    raw.execute(
        "UPDATE durable_jobs SET document=json_set(document,'$.state','running') WHERE id=?1",
        [&failed.job_id],
    )
    .unwrap();
    drop(raw);
    assert!(
        call(
            &owner,
            UserOperation::Get {
                job_id: failed.job_id,
            },
        )
        .is_err()
    );
    owner.shutdown().unwrap();
}
#[test]
fn live_child_binding_corruption_fails_get() {
    let (path, owner) = fixture();

    let parent = uploaded_only_parent(&owner, "live-binding-parent", "live-binding-printer");
    let child = job(enqueue_start(&owner, "live-binding-child", &parent.job_id).unwrap());
    let raw = Connection::open(path.join("print-partner.db")).unwrap();
    raw.execute(
        "UPDATE durable_jobs SET document=json_set(document,'$.payload.payload.binding.upload_effect.no_effect',json('true')) WHERE id=?1",
        [&child.job_id],
    )
    .unwrap();
    drop(raw);
    assert!(
        call(
            &owner,
            UserOperation::Get {
                job_id: child.job_id,
            },
        )
        .is_err()
    );
    owner.shutdown().unwrap();
}
#[test]
fn archived_parent_tenant_and_child_binding_corruptions_fail_without_writes() {
    let (path, owner) = fixture();
    let parent = uploaded_only_parent(&owner, "archive-tenant-parent", "archive-tenant-printer");
    owner.shutdown().unwrap();
    let raw = Connection::open(path.join("print-partner.db")).unwrap();
    raw.execute(
        "UPDATE durable_jobs SET updated=updated-172800,document=json_set(document,'$.updated_at',updated-172800) WHERE id=?1",
        [&parent.job_id],
    )
    .unwrap();
    drop(raw);
    let owner = WriterOwner::open(&path, Limits::default()).unwrap().0;
    assert_eq!(owner.retain_jobs(1, 1).unwrap(), 1);
    let raw = Connection::open(path.join("print-partner.db")).unwrap();
    raw.execute(
        "UPDATE durable_job_keys SET archived_document=json_set(archived_document,'$.tenant','other-tenant') WHERE job_id=?1",
        [&parent.job_id],
    )
    .unwrap();
    let before: (String, i64, i64, i64) = raw
        .query_row(
            "SELECT archived_document,(SELECT COUNT(*) FROM durable_jobs),(SELECT COUNT(*) FROM durable_job_history),(SELECT COUNT(*) FROM durable_job_keys) FROM durable_job_keys WHERE job_id=?1",
            [&parent.job_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    drop(raw);
    assert!(enqueue_start(&owner, "archive-tenant-child", &parent.job_id).is_err());
    let after: (String, i64, i64, i64) = readonly(&path)
        .query_row(
            "SELECT archived_document,(SELECT COUNT(*) FROM durable_jobs),(SELECT COUNT(*) FROM durable_job_history),(SELECT COUNT(*) FROM durable_job_keys) FROM durable_job_keys WHERE job_id=?1",
            [&parent.job_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(after, before);
    owner.shutdown().unwrap();

    let (path, owner) = fixture();
    let parent = uploaded_only_parent(&owner, "archive-binding-parent", "archive-binding-printer");
    let child = job(enqueue_start(&owner, "archive-binding-child", &parent.job_id).unwrap());
    call(
        &owner,
        UserOperation::Cancel {
            job_id: child.job_id.clone(),
        },
    )
    .unwrap();
    owner.shutdown().unwrap();
    let raw = Connection::open(path.join("print-partner.db")).unwrap();
    raw.execute(
        "UPDATE durable_jobs SET updated=updated-172800,document=json_set(document,'$.updated_at',updated-172800)",
        [],
    )
    .unwrap();
    drop(raw);
    let owner = WriterOwner::open(&path, Limits::default()).unwrap().0;
    assert_eq!(owner.retain_jobs(1, 1).unwrap(), 2);
    let raw = Connection::open(path.join("print-partner.db")).unwrap();
    let valid_document: String = raw
        .query_row(
            "SELECT archived_document FROM durable_job_keys WHERE job_id=?1",
            [&child.job_id],
            |row| row.get(0),
        )
        .unwrap();
    drop(raw);
    assert_eq!(
        job(enqueue_start(&owner, "archive-binding-child", &parent.job_id).unwrap()).job_id,
        child.job_id
    );
    let raw = Connection::open(path.join("print-partner.db")).unwrap();
    raw.execute(
        "UPDATE durable_job_keys SET archived_document=json_set(archived_document,'$.payload.payload.binding.upload_effect.no_effect',json('true')) WHERE job_id=?1",
        [&child.job_id],
    )
    .unwrap();
    let before: (String, i64, i64, i64) = raw
        .query_row(
            "SELECT archived_document,(SELECT COUNT(*) FROM durable_jobs),(SELECT COUNT(*) FROM durable_job_history),(SELECT COUNT(*) FROM durable_job_keys) FROM durable_job_keys WHERE job_id=?1",
            [&child.job_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    drop(raw);
    assert!(enqueue_start(&owner, "archive-binding-child", &parent.job_id).is_err());
    let after: (String, i64, i64, i64) = readonly(&path)
        .query_row(
            "SELECT archived_document,(SELECT COUNT(*) FROM durable_jobs),(SELECT COUNT(*) FROM durable_job_history),(SELECT COUNT(*) FROM durable_job_keys) FROM durable_job_keys WHERE job_id=?1",
            [&child.job_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(after, before);
    let raw = Connection::open(path.join("print-partner.db")).unwrap();
    raw.execute(
        "UPDATE durable_job_keys SET archived_document=?2 WHERE job_id=?1",
        rusqlite::params![child.job_id, valid_document],
    )
    .unwrap();
    drop(raw);
    assert_eq!(
        job(enqueue_start(&owner, "archive-binding-child", &parent.job_id).unwrap()).job_id,
        child.job_id
    );
    owner.shutdown().unwrap();
}
