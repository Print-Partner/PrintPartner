//! Spoolman deduction and effect-outcome reconciliation integration tests for durable jobs.

use super::*;

#[test]
fn uploaded_only_parent_is_inert() {
    let (path, owner) = fixture();
    let parent = uploaded_only_parent(&owner, "inert-parent", "inert-printer");
    let cancelled = job(call(
        &owner,
        UserOperation::Cancel {
            job_id: parent.job_id.clone(),
        },
    )
    .unwrap());
    assert_eq!(cancelled.state, PersistentState::UploadedOnly);
    assert_eq!(cancelled.state_version, parent.state_version);
    for decision in [
        Decision::ConfirmSucceeded,
        Decision::ConfirmNoEffect,
        Decision::Abandon,
    ] {
        assert!(reconcile(&owner, &parent, decision, None).is_err());
    }
    let worker = owner.job_worker(admission()).unwrap();
    assert!(worker.claim().unwrap().is_none());
    owner.shutdown().unwrap();
    let owner = WriterOwner::open(&path, Limits::default()).unwrap().0;
    assert_eq!(
        get(&owner, &parent.job_id).state,
        PersistentState::UploadedOnly
    );
    assert!(
        owner
            .job_worker(admission())
            .unwrap()
            .claim()
            .unwrap()
            .is_none()
    );
    owner.shutdown().unwrap();
}
#[test]
fn denied_start_settles_uploaded_only_and_authorizes_bound_child() {
    let (_, owner) = fixture();
    let queued = enqueue(
        &owner,
        "denied-start-parent",
        printer("denied-start-printer"),
    );
    let worker = owner.job_worker(admission()).unwrap();
    let claimed_attempt!(_, mut lease) = worker.claim().unwrap().unwrap();
    let upload_intent = distinct_intent(EffectOperation::PrinterUpload, "denied-start-printer", 1);
    let upload_receipt = distinct_receipt(&upload_intent, "upload-receipt");
    worker
        .update(
            &mut lease,
            WorkerOperation::BeginEffect(upload_intent.clone()),
        )
        .unwrap();
    worker
        .update(
            &mut lease,
            WorkerOperation::ConfirmEffect(upload_receipt.clone()),
        )
        .unwrap();
    let upload_bytes = serde_json::to_vec(&get(&owner, &queued.job_id).effects[0]).unwrap();
    let start_intent = distinct_intent(EffectOperation::PrinterStart, "denied-start-printer", 2);
    worker
        .update(
            &mut lease,
            WorkerOperation::BeginEffect(start_intent.clone()),
        )
        .unwrap();
    let uncertain = worker.update(&mut lease, WorkerOperation::Fail).unwrap();
    let settled = job(reconcile(&owner, &uncertain, Decision::ConfirmNoEffect, None).unwrap());
    assert_eq!(settled.state, PersistentState::UploadedOnly);
    assert_eq!(settled.snapshot().status, "done");
    assert_eq!(settled.result, Some(upload_receipt.clone()));
    assert_eq!(settled.effects.len(), 2);
    assert!(!settled.effects[0].no_effect);
    assert!(settled.effects[1].no_effect);
    assert_eq!(
        serde_json::to_vec(&settled.effects[0]).unwrap(),
        upload_bytes
    );
    let audit = reconciliations(&owner, &settled.job_id);
    assert_eq!(audit[0].decision, "ConfirmNoEffect");
    assert_eq!(audit[0].receipt, None);
    assert_eq!(audit[0].target, start_intent.target);
    let parent_bytes = serde_json::to_vec(&settled).unwrap();
    let child = job(enqueue_start(&owner, "denied-start-child", &settled.job_id).unwrap());
    let Payload::PrinterStart(request) = &child.payload else {
        panic!("printer start payload")
    };
    assert_eq!(request.upload_effect(), Some(&settled.effects[0]));
    assert_eq!(request.upload_effect().unwrap().receipt, settled.result);
    assert_eq!(
        serde_json::to_vec(&get(&owner, &settled.job_id)).unwrap(),
        parent_bytes
    );
    assert!(enqueue_start(&owner, "denied-start-second", &settled.job_id).is_err());
    let claimed_attempt!(claimed, mut child_lease) = worker.claim().unwrap().unwrap();
    assert_eq!(claimed.job_id, child.job_id);
    for operation in [
        EffectOperation::PrinterUpload,
        EffectOperation::PrinterUploadAndStart,
    ] {
        assert!(
            worker
                .update(
                    &mut child_lease,
                    WorkerOperation::BeginEffect(distinct_intent(
                        operation,
                        "denied-start-printer",
                        3,
                    )),
                )
                .is_err()
        );
    }
    let mut child_start = upload_intent;
    child_start.operation = EffectOperation::PrinterStart;
    worker
        .update(&mut child_lease, WorkerOperation::BeginEffect(child_start))
        .unwrap();
    worker
        .update(
            &mut child_lease,
            WorkerOperation::ConfirmEffect(upload_receipt.clone()),
        )
        .unwrap();
    worker
        .update(
            &mut child_lease,
            WorkerOperation::Finish(Some(upload_receipt)),
        )
        .unwrap();
    assert!(enqueue_start(&owner, "denied-start-third", &settled.job_id).is_err());
    owner.shutdown().unwrap();
}
#[test]
fn confirmed_spoolman_settles_to_upload_receipt_and_subject_audit() {
    let (_, owner) = fixture();
    let queued = enqueue(&owner, "spoolman-parent", printer("spoolman-printer"));
    let worker = owner.job_worker(admission()).unwrap();
    let claimed_attempt!(_, mut lease) = worker.claim().unwrap().unwrap();
    let upload_intent = distinct_intent(EffectOperation::PrinterUpload, "spoolman-printer", 10);
    let upload_receipt = distinct_receipt(&upload_intent, "upload-receipt-10");
    worker
        .update(&mut lease, WorkerOperation::BeginEffect(upload_intent))
        .unwrap();
    worker
        .update(
            &mut lease,
            WorkerOperation::ConfirmEffect(upload_receipt.clone()),
        )
        .unwrap();
    let spoolman_intent = distinct_intent(EffectOperation::SpoolmanDeduction, "spoolman:1", 11);
    let spoolman_receipt = distinct_receipt(&spoolman_intent, "spoolman-receipt-1");
    worker
        .update(
            &mut lease,
            WorkerOperation::BeginEffect(spoolman_intent.clone()),
        )
        .unwrap();
    worker
        .update(
            &mut lease,
            WorkerOperation::ConfirmEffect(spoolman_receipt.clone()),
        )
        .unwrap();
    let uncertain = worker.update(&mut lease, WorkerOperation::Fail).unwrap();
    let settled = job(reconcile(
        &owner,
        &uncertain,
        Decision::ConfirmSucceeded,
        Some(spoolman_receipt.clone()),
    )
    .unwrap());
    assert_eq!(settled.state, PersistentState::UploadedOnly);
    assert_eq!(settled.result, Some(upload_receipt));
    assert_eq!(settled.effects[1].receipt, Some(spoolman_receipt.clone()));
    assert!(settled.effects[1].confirmed);
    let audit = reconciliations(&owner, &queued.job_id);
    assert_eq!(audit[0].receipt, Some(spoolman_receipt));
    assert_eq!(audit[0].target, spoolman_intent.target);
    enqueue(&owner, "after-spoolman", printer("spoolman-printer"));
    assert!(worker.claim().unwrap().is_some());
    owner.shutdown().unwrap();
}
#[test]
fn confirmed_spoolman_rejects_changed_or_denied_outcome() {
    let (path, owner) = fixture();
    enqueue(
        &owner,
        "spoolman-reject",
        printer("spoolman-reject-printer"),
    );
    let worker = owner.job_worker(admission()).unwrap();
    let claimed_attempt!(_, mut lease) = worker.claim().unwrap().unwrap();
    let upload = distinct_intent(
        EffectOperation::PrinterUpload,
        "spoolman-reject-printer",
        20,
    );
    worker
        .update(&mut lease, WorkerOperation::BeginEffect(upload.clone()))
        .unwrap();
    worker
        .update(
            &mut lease,
            WorkerOperation::ConfirmEffect(distinct_receipt(&upload, "upload-receipt-20")),
        )
        .unwrap();
    let spoolman = distinct_intent(EffectOperation::SpoolmanDeduction, "spoolman:20", 21);
    let spoolman_receipt = distinct_receipt(&spoolman, "spoolman-receipt-20");
    worker
        .update(&mut lease, WorkerOperation::BeginEffect(spoolman.clone()))
        .unwrap();
    worker
        .update(
            &mut lease,
            WorkerOperation::ConfirmEffect(spoolman_receipt.clone()),
        )
        .unwrap();
    let uncertain = worker.update(&mut lease, WorkerOperation::Fail).unwrap();
    let raw = readonly(&path);
    let before: (String, i64, i64) = raw
        .query_row(
            "SELECT document,(SELECT COUNT(*) FROM durable_job_history WHERE job_id=?1),(SELECT COUNT(*) FROM durable_job_reconciliations WHERE job_id=?1) FROM durable_jobs WHERE id=?1",
            [&uncertain.job_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    drop(raw);
    let mut forged = spoolman_receipt.clone();
    forged.receipt_id = "forged-spoolman".into();
    assert!(reconcile(&owner, &uncertain, Decision::ConfirmSucceeded, Some(forged),).is_err());
    assert!(reconcile(&owner, &uncertain, Decision::ConfirmNoEffect, None).is_err());
    let raw = readonly(&path);
    let after: (String, i64, i64) = raw
        .query_row(
            "SELECT document,(SELECT COUNT(*) FROM durable_job_history WHERE job_id=?1),(SELECT COUNT(*) FROM durable_job_reconciliations WHERE job_id=?1) FROM durable_jobs WHERE id=?1",
            [&uncertain.job_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(after, before);
    drop(raw);
    let abandoned = job(reconcile(&owner, &uncertain, Decision::Abandon, None).unwrap());
    assert_eq!(abandoned.state, PersistentState::ReconciliationRequired);
    assert!(abandoned.effects.iter().all(|effect| !effect.no_effect));
    let audit = reconciliations(&owner, &abandoned.job_id);
    assert_eq!(audit[0].decision, "Abandon");
    assert_eq!(audit[0].receipt, None);
    let settled = job(reconcile(
        &owner,
        &abandoned,
        Decision::ConfirmSucceeded,
        Some(spoolman_receipt),
    )
    .unwrap());
    assert_eq!(settled.state, PersistentState::UploadedOnly);
    owner.shutdown().unwrap();
}
#[test]
fn denying_spoolman_deduction_preserves_confirmed_print() {
    let (_, owner) = fixture();
    enqueue(&owner, "started-print", printer("started-printer"));
    let worker = owner.job_worker(admission()).unwrap();
    let claimed_attempt!(_, mut lease) = worker.claim().unwrap().unwrap();
    begin_and_confirm(
        &worker,
        &mut lease,
        intent(EffectOperation::PrinterUpload, "started-printer"),
        "upload-receipt",
    );
    let start_receipt = begin_and_confirm(
        &worker,
        &mut lease,
        intent(EffectOperation::PrinterStart, "started-printer"),
        "start-receipt",
    );
    worker
        .update(
            &mut lease,
            WorkerOperation::BeginEffect(intent(EffectOperation::SpoolmanDeduction, "spool:3")),
        )
        .unwrap();
    let uncertain = worker.update(&mut lease, WorkerOperation::Fail).unwrap();
    let settled = job(reconcile(&owner, &uncertain, Decision::ConfirmNoEffect, None).unwrap());
    assert_eq!(settled.state, PersistentState::Succeeded);
    assert_eq!(settled.result, Some(start_receipt));
    assert!(settled.effects[0].confirmed);
    assert!(settled.effects[1].confirmed);
    assert!(settled.effects[2].no_effect);
    let audit = reconciliations(&owner, &settled.job_id);
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].decision, "ConfirmNoEffect");
    assert_eq!(audit[0].receipt, None);
    let stored = get(&owner, &settled.job_id);
    assert_eq!(stored.state, PersistentState::Succeeded);
    assert_eq!(stored.result, settled.result);
    assert!(stored.effects[2].no_effect);
    owner.shutdown().unwrap();
}
#[test]
fn unresolved_spoolman_settles_by_either_explicit_decision() {
    let (_, owner) = fixture();
    let worker = owner.job_worker(admission()).unwrap();
    for (index, (start_confirmed, decision)) in [false, true]
        .into_iter()
        .flat_map(|start_confirmed| {
            [Decision::ConfirmNoEffect, Decision::ConfirmSucceeded]
                .into_iter()
                .map(move |decision| (start_confirmed, decision))
        })
        .enumerate()
    {
        let printer_id = format!("unresolved-spoolman-printer-{index}");
        enqueue(
            &owner,
            &format!("unresolved-spoolman-{index}"),
            printer(&printer_id),
        );
        let claimed_attempt!(_, mut lease) = worker.claim().unwrap().unwrap();
        let upload = distinct_intent(
            EffectOperation::PrinterUpload,
            &printer_id,
            30 + index as u64,
        );
        let upload_receipt = begin_and_confirm(
            &worker,
            &mut lease,
            upload,
            &format!("upload-receipt-3{index}"),
        );
        let primary_receipt = if start_confirmed {
            let start = distinct_intent(
                EffectOperation::PrinterStart,
                &printer_id,
                35 + index as u64,
            );
            begin_and_confirm(
                &worker,
                &mut lease,
                start,
                &format!("start-receipt-3{index}"),
            )
        } else {
            upload_receipt
        };
        let spoolman = distinct_intent(
            EffectOperation::SpoolmanDeduction,
            &format!("spoolman:3{index}"),
            40 + index as u64,
        );
        let spoolman_receipt = distinct_receipt(&spoolman, &format!("spoolman-receipt-3{index}"));
        worker
            .update(&mut lease, WorkerOperation::BeginEffect(spoolman))
            .unwrap();
        let uncertain = worker.update(&mut lease, WorkerOperation::Fail).unwrap();
        let supplied = (decision == Decision::ConfirmSucceeded).then_some(spoolman_receipt.clone());
        let settled = job(reconcile(&owner, &uncertain, decision, supplied).unwrap());
        assert_eq!(
            settled.state,
            if start_confirmed {
                PersistentState::Succeeded
            } else {
                PersistentState::UploadedOnly
            }
        );
        assert_eq!(settled.result, Some(primary_receipt));
        let spoolman_effect = settled.effects.last().unwrap();
        assert_eq!(
            spoolman_effect.no_effect,
            decision == Decision::ConfirmNoEffect
        );
        assert_eq!(
            spoolman_effect.receipt,
            (decision == Decision::ConfirmSucceeded).then_some(spoolman_receipt.clone())
        );
        let audit = reconciliations(&owner, &settled.job_id);
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0].decision, format!("{decision:?}"));
        assert_eq!(
            audit[0].receipt,
            (decision == Decision::ConfirmSucceeded).then_some(spoolman_receipt)
        );
    }
    owner.shutdown().unwrap();
}
#[test]
fn spoolman_before_upload_settles_without_order_dependence() {
    let (_, owner) = fixture();
    let worker = owner.job_worker(admission()).unwrap();
    for (index, confirm_upload) in [true, false].into_iter().enumerate() {
        let printer_id = format!("spoolman-first-printer-{index}");
        enqueue(
            &owner,
            &format!("spoolman-first-{index}"),
            printer(&printer_id),
        );
        let claimed_attempt!(_, mut lease) = worker.claim().unwrap().unwrap();
        let spoolman = distinct_intent(
            EffectOperation::SpoolmanDeduction,
            &format!("spoolman:first:{index}"),
            50 + index as u64,
        );
        begin_and_confirm(
            &worker,
            &mut lease,
            spoolman,
            &format!("spoolman-first-receipt-{index}"),
        );
        let upload = distinct_intent(
            EffectOperation::PrinterUpload,
            &printer_id,
            60 + index as u64,
        );
        let upload_receipt = distinct_receipt(&upload, &format!("upload-last-receipt-{index}"));
        worker
            .update(&mut lease, WorkerOperation::BeginEffect(upload))
            .unwrap();
        if confirm_upload {
            worker
                .update(
                    &mut lease,
                    WorkerOperation::ConfirmEffect(upload_receipt.clone()),
                )
                .unwrap();
        }
        let uncertain = worker.update(&mut lease, WorkerOperation::Fail).unwrap();
        let (decision, supplied) = if confirm_upload {
            (Decision::ConfirmSucceeded, Some(upload_receipt.clone()))
        } else {
            (Decision::ConfirmNoEffect, None)
        };
        let settled = job(reconcile(&owner, &uncertain, decision, supplied).unwrap());
        if confirm_upload {
            assert_eq!(settled.state, PersistentState::UploadedOnly);
            assert_eq!(settled.result, Some(upload_receipt));
        } else {
            assert_eq!(settled.state, PersistentState::Failed);
            assert!(settled.effects[1].no_effect);
            assert!(settled.effects[0].confirmed);
        }
    }
    owner.shutdown().unwrap();
}
#[test]
fn reconciliation_does_not_infer_start_or_combined_outcomes() {
    let (_, owner) = fixture();
    let worker = owner.job_worker(admission()).unwrap();
    enqueue(
        &owner,
        "combined-denied",
        printer("combined-denied-printer"),
    );
    let claimed_attempt!(_, mut lease) = worker.claim().unwrap().unwrap();
    let combined = distinct_intent(
        EffectOperation::PrinterUploadAndStart,
        "combined-denied-printer",
        70,
    );
    worker
        .update(&mut lease, WorkerOperation::BeginEffect(combined))
        .unwrap();
    let uncertain = worker.update(&mut lease, WorkerOperation::Fail).unwrap();
    let failed = job(reconcile(&owner, &uncertain, Decision::ConfirmNoEffect, None).unwrap());
    assert_eq!(failed.state, PersistentState::Failed);
    assert!(failed.effects[0].no_effect);
    assert!(failed.result.is_none());

    enqueue(&owner, "unknown-start", printer("unknown-start-printer"));
    let claimed_attempt!(_, mut lease) = worker.claim().unwrap().unwrap();
    let upload = distinct_intent(EffectOperation::PrinterUpload, "unknown-start-printer", 71);
    begin_and_confirm(&worker, &mut lease, upload, "unknown-start-upload");
    let start = distinct_intent(EffectOperation::PrinterStart, "unknown-start-printer", 72);
    worker
        .update(&mut lease, WorkerOperation::BeginEffect(start))
        .unwrap();
    let uncertain = worker.update(&mut lease, WorkerOperation::Fail).unwrap();
    let abandoned = job(reconcile(&owner, &uncertain, Decision::Abandon, None).unwrap());
    assert_eq!(abandoned.state, PersistentState::ReconciliationRequired);
    assert!(!abandoned.effects[1].no_effect);
    assert!(!abandoned.effects[1].confirmed);

    let mut no_start = printer("no-start-spoolman-printer");
    let Payload::PrinterUpload { start, .. } = &mut no_start else {
        unreachable!()
    };
    *start = false;
    enqueue(&owner, "no-start-spoolman", no_start);
    let claimed_attempt!(_, mut lease) = worker.claim().unwrap().unwrap();
    let upload = distinct_intent(
        EffectOperation::PrinterUpload,
        "no-start-spoolman-printer",
        73,
    );
    begin_and_confirm(&worker, &mut lease, upload, "no-start-upload");
    let spoolman = distinct_intent(EffectOperation::SpoolmanDeduction, "spoolman:no-start", 74);
    let spoolman_receipt =
        begin_and_confirm(&worker, &mut lease, spoolman, "no-start-spoolman-receipt");
    let uncertain = worker.update(&mut lease, WorkerOperation::Fail).unwrap();
    let succeeded = job(reconcile(
        &owner,
        &uncertain,
        Decision::ConfirmSucceeded,
        Some(spoolman_receipt),
    )
    .unwrap());
    assert_eq!(succeeded.state, PersistentState::Succeeded);
    owner.shutdown().unwrap();
}
#[test]
fn archived_uploaded_only_document_keeps_denied_and_confirmed_effect_facts() {
    let (path, owner) = fixture();
    enqueue(
        &owner,
        "archive-facts-parent",
        printer("archive-facts-printer"),
    );
    let worker = owner.job_worker(admission()).unwrap();
    let claimed_attempt!(_, mut lease) = worker.claim().unwrap().unwrap();
    let upload = distinct_intent(EffectOperation::PrinterUpload, "archive-facts-printer", 80);
    let upload_receipt =
        begin_and_confirm(&worker, &mut lease, upload, "archive-facts-upload-receipt");
    let spoolman = distinct_intent(
        EffectOperation::SpoolmanDeduction,
        "spoolman:archive-facts",
        81,
    );
    begin_and_confirm(
        &worker,
        &mut lease,
        spoolman,
        "archive-facts-spoolman-receipt",
    );
    let start = distinct_intent(EffectOperation::PrinterStart, "archive-facts-printer", 82);
    worker
        .update(&mut lease, WorkerOperation::BeginEffect(start))
        .unwrap();
    let uncertain = worker.update(&mut lease, WorkerOperation::Fail).unwrap();
    let parent = job(reconcile(&owner, &uncertain, Decision::ConfirmNoEffect, None).unwrap());
    assert_eq!(parent.state, PersistentState::UploadedOnly);
    assert_eq!(parent.result, Some(upload_receipt));
    assert!(parent.effects[1].confirmed);
    assert!(parent.effects[2].no_effect);
    let before: String = readonly(&path)
        .query_row(
            "SELECT document FROM durable_jobs WHERE id=?1",
            [&parent.job_id],
            |row| row.get(0),
        )
        .unwrap();
    owner.shutdown().unwrap();
    let owner = WriterOwner::open(&path, Limits::default()).unwrap().0;
    let after: String = readonly(&path)
        .query_row(
            "SELECT document FROM durable_jobs WHERE id=?1",
            [&parent.job_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(after, before);
    owner.shutdown().unwrap();
    let raw = Connection::open(path.join("print-partner.db")).unwrap();
    raw.execute(
        "UPDATE durable_jobs SET updated=updated-172800, document=json_set(document,'$.updated_at',updated-172800) WHERE id=?1",
        [&parent.job_id],
    )
    .unwrap();
    drop(raw);
    let owner = WriterOwner::open(&path, Limits::default()).unwrap().0;
    assert_eq!(owner.retain_jobs(1, 1).unwrap(), 1);
    assert_eq!(
        readonly(&path)
            .query_row(
                "SELECT COUNT(*) FROM durable_job_reconciliations WHERE job_id=?1",
                [&parent.job_id],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
        0
    );
    let child = job(enqueue_start(&owner, "archive-facts-child", &parent.job_id).unwrap());
    let Payload::PrinterStart(request) = child.payload else {
        panic!("printer start payload")
    };
    assert_eq!(request.upload_effect(), Some(&parent.effects[0]));
    assert_eq!(
        request.upload_effect().unwrap().receipt.as_ref(),
        parent.result.as_ref()
    );
    owner.shutdown().unwrap();
}
#[test]
fn effect_outcome_wire_is_legacy_compatible_and_omits_false() {
    let unresolved = r#"{"intent":{"operation":"printer_upload","basis_hash":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","content_hash":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","target":"printer"},"attempt":1,"generation":1,"confirmed":false,"receipt":null}"#;
    let unresolved_effect: EffectReceipt = serde_json::from_str(unresolved).unwrap();
    assert!(!unresolved_effect.no_effect);
    assert_eq!(
        serde_json::to_string(&unresolved_effect).unwrap(),
        unresolved
    );
    let confirmed = r#"{"intent":{"operation":"printer_upload","basis_hash":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","content_hash":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","target":"printer"},"attempt":1,"generation":1,"confirmed":true,"receipt":{"receipt_id":"legacy","content_hash":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","target":"printer"}}"#;
    let confirmed_effect: EffectReceipt = serde_json::from_str(confirmed).unwrap();
    assert!(!confirmed_effect.no_effect);
    assert_eq!(serde_json::to_string(&confirmed_effect).unwrap(), confirmed);
    assert!(
        !serde_json::to_string(&receipt("printer"))
            .unwrap()
            .contains("no_effect")
    );

    let (path, owner) = fixture();
    enqueue(&owner, "legacy-reconcile", printer("legacy-printer"));
    let worker = owner.job_worker(admission()).unwrap();
    let claimed_attempt!(_, mut lease) = worker.claim().unwrap().unwrap();
    worker
        .update(
            &mut lease,
            WorkerOperation::BeginEffect(intent(EffectOperation::PrinterUpload, "legacy-printer")),
        )
        .unwrap();
    let uncertain = worker.update(&mut lease, WorkerOperation::Fail).unwrap();
    assert!(
        !serde_json::to_string(&uncertain)
            .unwrap()
            .contains("no_effect")
    );
    owner.shutdown().unwrap();
    let owner = WriterOwner::open(&path, Limits::default()).unwrap().0;
    let recovered = get(&owner, &uncertain.job_id);
    let settled = job(reconcile(
        &owner,
        &recovered,
        Decision::ConfirmSucceeded,
        Some(receipt("legacy-printer")),
    )
    .unwrap());
    assert_eq!(settled.state, PersistentState::UploadedOnly);
    owner.shutdown().unwrap();
}
