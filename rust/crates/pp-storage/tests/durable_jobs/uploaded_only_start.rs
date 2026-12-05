//! Uploaded-only and bound-start printer integration tests for durable jobs.

use super::*;

#[test]
fn split_printer_upload_reconciles_to_uploaded_only() {
    let (path, owner) = fixture();
    let queued = enqueue(&owner, "uploaded-only", printer("uploaded-only-printer"));
    let worker = owner.job_worker(admission()).unwrap();
    let claimed_attempt!(_, mut lease) = worker.claim().unwrap().unwrap();
    worker
        .update(
            &mut lease,
            WorkerOperation::BeginEffect(intent(
                EffectOperation::PrinterUpload,
                "uploaded-only-printer",
            )),
        )
        .unwrap();
    worker
        .update(
            &mut lease,
            WorkerOperation::ConfirmEffect(receipt("uploaded-only-printer")),
        )
        .unwrap();
    let uncertain = worker.update(&mut lease, WorkerOperation::Fail).unwrap();
    let mut changed_receipt = receipt("uploaded-only-printer");
    changed_receipt.receipt_id = "different-receipt".into();
    assert!(
        call(
            &owner,
            UserOperation::Reconcile {
                job_id: queued.job_id.clone(),
                expected_version: uncertain.state_version,
                expected_generation: uncertain.generation,
                effect_hash: "b".repeat(64),
                decision: Decision::ConfirmSucceeded,
                receipt: Some(changed_receipt),
            },
        )
        .is_err()
    );
    assert!(
        call(
            &owner,
            UserOperation::Reconcile {
                job_id: queued.job_id.clone(),
                expected_version: uncertain.state_version,
                expected_generation: uncertain.generation,
                effect_hash: "b".repeat(64),
                decision: Decision::ConfirmNoEffect,
                receipt: None,
            },
        )
        .is_err()
    );
    let resolved = job(call(
        &owner,
        UserOperation::Reconcile {
            job_id: queued.job_id.clone(),
            expected_version: uncertain.state_version,
            expected_generation: uncertain.generation,
            effect_hash: "b".repeat(64),
            decision: Decision::ConfirmSucceeded,
            receipt: Some(receipt("uploaded-only-printer")),
        },
    )
    .unwrap());
    assert!(resolved.state.terminal());
    assert_eq!(resolved.snapshot().status, "done");
    assert_eq!(
        resolved.snapshot().message,
        "Uploaded only; print not started"
    );
    assert_eq!(resolved.effects.len(), 1);
    assert!(resolved.effects[0].confirmed);
    assert_eq!(resolved.result, Some(receipt("uploaded-only-printer")));
    assert!(
        worker
            .update(&mut lease, WorkerOperation::Heartbeat)
            .is_err()
    );

    owner.shutdown().unwrap();
    let owner = WriterOwner::open(&path, Limits::default()).unwrap().0;
    let recovered = get(&owner, &queued.job_id);
    assert!(recovered.state.terminal());
    assert_eq!(recovered.snapshot().status, "done");
    assert_eq!(recovered.effects, resolved.effects);
    assert_eq!(recovered.result, resolved.result);
    let listed = match call(
        &owner,
        UserOperation::List(JobListQuery {
            status: Some("done".into()),
            ..Default::default()
        }),
    )
    .unwrap()
    {
        Outcome::List(records) => records,
        _ => panic!("job list"),
    };
    assert!(listed.iter().any(|record| record.job_id == queued.job_id));
    let newer = enqueue(&owner, "newer-terminal", Payload::CheckSourceUpdates {});
    let worker = owner.job_worker(admission()).unwrap();
    let claimed_attempt!(claimed, mut lease) = worker.claim().unwrap().unwrap();
    assert_eq!(claimed.job_id, newer.job_id);
    worker
        .update(&mut lease, WorkerOperation::Finish(None))
        .unwrap();
    owner.shutdown().unwrap();
    let raw = Connection::open(path.join("print-partner.db")).unwrap();
    raw.execute(
        "UPDATE durable_jobs SET updated=updated-172800, document=json_set(document,'$.updated_at',updated-172800) WHERE id=?1",
        [&queued.job_id],
    )
    .unwrap();
    drop(raw);
    let owner = WriterOwner::open(&path, Limits::default()).unwrap().0;
    assert_eq!(owner.retain_jobs(1, 1).unwrap(), 1);
    assert!(
        call(
            &owner,
            UserOperation::Get {
                job_id: queued.job_id.clone(),
            },
        )
        .is_err()
    );
    let child = enqueue(
        &owner,
        "start-from-retained-parent",
        Payload::PrinterStart(PrinterStartRequest::new(queued.job_id)),
    );
    let Payload::PrinterStart(request) = child.payload else {
        panic!("printer start payload")
    };
    assert_eq!(request.printer_id(), Some("uploaded-only-printer"));
    owner.shutdown().unwrap();
}
#[test]
fn uploaded_only_parent_authorizes_one_bound_start_without_reupload() {
    let (path, owner) = fixture();
    let queued = enqueue(&owner, "uploaded-parent", printer("deliberate-printer"));
    let worker = owner.job_worker(admission()).unwrap();
    let claimed_attempt!(_, mut lease) = worker.claim().unwrap().unwrap();
    let upload_intent = intent(EffectOperation::PrinterUpload, "deliberate-printer");
    worker
        .update(
            &mut lease,
            WorkerOperation::BeginEffect(upload_intent.clone()),
        )
        .unwrap();
    worker
        .update(
            &mut lease,
            WorkerOperation::ConfirmEffect(receipt("deliberate-printer")),
        )
        .unwrap();
    let uncertain = worker.update(&mut lease, WorkerOperation::Fail).unwrap();
    let parent = job(call(
        &owner,
        UserOperation::Reconcile {
            job_id: queued.job_id.clone(),
            expected_version: uncertain.state_version,
            expected_generation: uncertain.generation,
            effect_hash: upload_intent.content_hash.clone(),
            decision: Decision::ConfirmSucceeded,
            receipt: Some(receipt("deliberate-printer")),
        },
    )
    .unwrap());
    let parent_before = serde_json::to_value(&parent).unwrap();
    let start_payload = || Payload::PrinterStart(PrinterStartRequest::new(&parent.job_id));
    let first = enqueue(&owner, "deliberate-start", start_payload());
    assert_eq!(first.kind, JobKind::PrinterUpload);
    assert_eq!(first.payload.kind(), JobKind::PrinterUpload);
    let Payload::PrinterStart(request) = &first.payload else {
        panic!("printer start payload")
    };
    assert_eq!(request.printer_id(), Some("deliberate-printer"));
    assert_eq!(request.upload_effect(), Some(&parent.effects[0]));
    assert!(
        call(
            &owner,
            UserOperation::Enqueue {
                key: "forged-start-binding".into(),
                payload_version: 1,
                payload: first.payload.clone(),
            },
        )
        .is_err()
    );
    let (_, foreign_token) = register(&owner, "foreign-start@example.com");
    assert!(
        session_call(
            &owner,
            policy(),
            &foreign_token,
            UserOperation::Enqueue {
                key: "foreign-start".into(),
                payload_version: 1,
                payload: start_payload(),
            },
        )
        .is_err()
    );
    let same = enqueue(&owner, "deliberate-start", start_payload());
    assert_eq!(same.job_id, first.job_id);
    assert!(
        call(
            &owner,
            UserOperation::Enqueue {
                key: "duplicate-deliberate-start".into(),
                payload_version: 1,
                payload: start_payload(),
            },
        )
        .is_err()
    );
    assert_eq!(
        serde_json::to_value(get(&owner, &parent.job_id)).unwrap(),
        parent_before
    );
    call(
        &owner,
        UserOperation::Cancel {
            job_id: first.job_id,
        },
    )
    .unwrap();
    let retry = enqueue(&owner, "retried-deliberate-start", start_payload());
    let claimed_attempt!(claimed, mut start_lease) = worker.claim().unwrap().unwrap();
    assert_eq!(claimed.job_id, retry.job_id);
    enqueue(&owner, "same-printer-upload", printer("deliberate-printer"));
    assert!(worker.claim().unwrap().is_none());
    for operation in [
        EffectOperation::PrinterUpload,
        EffectOperation::PrinterUploadAndStart,
        EffectOperation::SpoolmanDeduction,
        EffectOperation::LocalArtifact,
    ] {
        assert!(
            worker
                .update(
                    &mut start_lease,
                    WorkerOperation::BeginEffect(intent(operation, "deliberate-printer")),
                )
                .is_err()
        );
    }
    let mut wrong_content = intent(EffectOperation::PrinterStart, "deliberate-printer");
    wrong_content.content_hash = "c".repeat(64);
    assert!(
        worker
            .update(
                &mut start_lease,
                WorkerOperation::BeginEffect(wrong_content),
            )
            .is_err()
    );
    worker
        .update(
            &mut start_lease,
            WorkerOperation::BeginEffect(intent(
                EffectOperation::PrinterStart,
                "deliberate-printer",
            )),
        )
        .unwrap();
    worker
        .update(
            &mut start_lease,
            WorkerOperation::ConfirmEffect(receipt("deliberate-printer")),
        )
        .unwrap();
    let done = worker
        .update(
            &mut start_lease,
            WorkerOperation::Finish(Some(receipt("deliberate-printer"))),
        )
        .unwrap();
    assert_eq!(done.state, PersistentState::Succeeded);
    assert_eq!(done.effects.len(), 1);
    assert_eq!(
        done.effects[0].intent.operation,
        EffectOperation::PrinterStart
    );
    assert!(
        call(
            &owner,
            UserOperation::Enqueue {
                key: "start-after-success".into(),
                payload_version: 1,
                payload: start_payload(),
            },
        )
        .is_err()
    );
    owner.shutdown().unwrap();
    let owner = WriterOwner::open(&path, Limits::default()).unwrap().0;
    assert_eq!(
        enqueue(&owner, "retried-deliberate-start", start_payload()).job_id,
        retry.job_id
    );
    owner.shutdown().unwrap();
}
#[test]
fn admitted_unconfirmed_upload_reaches_uploaded_only() {
    let (_, owner) = fixture();
    let parent = uploaded_only_parent(&owner, "unconfirmed-upload", "unconfirmed-printer");
    assert_eq!(parent.state, PersistentState::UploadedOnly);
    assert_eq!(parent.effects.len(), 1);
    assert!(parent.effects[0].confirmed);
    assert_eq!(parent.result, Some(receipt("unconfirmed-printer")));
    owner.shutdown().unwrap();
}
#[test]
fn start_child_rejects_wrong_target_and_basis() {
    let (_, owner) = fixture();
    let parent = uploaded_only_parent(&owner, "effect-parent", "effect-printer");
    let child = job(enqueue_start(&owner, "effect-child", &parent.job_id).unwrap());
    let worker = owner.job_worker(admission()).unwrap();
    let claimed_attempt!(claimed, mut lease) = worker.claim().unwrap().unwrap();
    assert_eq!(claimed.job_id, child.job_id);
    assert!(
        worker
            .update(
                &mut lease,
                WorkerOperation::BeginEffect(intent(
                    EffectOperation::PrinterStart,
                    "wrong-printer",
                )),
            )
            .is_err()
    );
    let mut wrong_basis = intent(EffectOperation::PrinterStart, "effect-printer");
    wrong_basis.basis_hash = "e".repeat(64);
    assert!(
        worker
            .update(&mut lease, WorkerOperation::BeginEffect(wrong_basis),)
            .is_err()
    );
    owner.shutdown().unwrap();
}
#[test]
fn start_child_cannot_finish_without_confirmed_start() {
    let (_, owner) = fixture();
    let parent = uploaded_only_parent(&owner, "finish-parent", "finish-printer");
    let child = job(enqueue_start(&owner, "finish-child", &parent.job_id).unwrap());
    let worker = owner.job_worker(admission()).unwrap();
    let claimed_attempt!(claimed, mut lease) = worker.claim().unwrap().unwrap();
    assert_eq!(claimed.job_id, child.job_id);
    assert!(
        worker
            .update(&mut lease, WorkerOperation::Finish(None))
            .is_err()
    );
    assert!(
        worker
            .update(
                &mut lease,
                WorkerOperation::Finish(Some(receipt("finish-printer"))),
            )
            .is_err()
    );
    worker
        .update(
            &mut lease,
            WorkerOperation::BeginEffect(intent(EffectOperation::PrinterStart, "finish-printer")),
        )
        .unwrap();
    assert!(
        worker
            .update(&mut lease, WorkerOperation::Finish(None))
            .is_err()
    );
    worker
        .update(
            &mut lease,
            WorkerOperation::ConfirmEffect(receipt("finish-printer")),
        )
        .unwrap();
    let done = worker
        .update(&mut lease, WorkerOperation::Finish(None))
        .unwrap();
    assert_eq!(done.state, PersistentState::Succeeded);
    assert_eq!(done.result, Some(receipt("finish-printer")));
    owner.shutdown().unwrap();
}
#[test]
fn confirmed_combined_receipt_cannot_be_rewritten() {
    let (_, owner) = fixture();
    let queued = enqueue(&owner, "combined-receipt", printer("combined-printer"));
    let worker = owner.job_worker(admission()).unwrap();
    let claimed_attempt!(_, mut lease) = worker.claim().unwrap().unwrap();
    worker
        .update(
            &mut lease,
            WorkerOperation::BeginEffect(intent(
                EffectOperation::PrinterUploadAndStart,
                "combined-printer",
            )),
        )
        .unwrap();
    worker
        .update(
            &mut lease,
            WorkerOperation::ConfirmEffect(receipt("combined-printer")),
        )
        .unwrap();
    let uncertain = worker.update(&mut lease, WorkerOperation::Fail).unwrap();
    let mut forged = receipt("combined-printer");
    forged.receipt_id = "forged".into();
    assert!(reconcile(&owner, &uncertain, Decision::ConfirmSucceeded, Some(forged),).is_err());
    let resolved = job(reconcile(
        &owner,
        &uncertain,
        Decision::ConfirmSucceeded,
        Some(receipt("combined-printer")),
    )
    .unwrap());
    assert_eq!(resolved.state, PersistentState::Succeeded);
    assert_eq!(resolved.job_id, queued.job_id);
    owner.shutdown().unwrap();
}
#[test]
fn printer_finish_rejects_ancillary_result_then_accepts_primary_receipt() {
    let (_, owner) = fixture();
    let worker = owner.job_worker(admission()).unwrap();
    for (index, start) in [false, true].into_iter().enumerate() {
        let printer_id = format!("finish-primary-printer-{index}");
        let mut payload = printer(&printer_id);
        let Payload::PrinterUpload {
            start: requested_start,
            ..
        } = &mut payload
        else {
            unreachable!()
        };
        *requested_start = start;
        let queued = enqueue(&owner, &format!("finish-primary-{index}"), payload);
        let claimed_attempt!(claimed, mut lease) = worker.claim().unwrap().unwrap();
        assert_eq!(claimed.job_id, queued.job_id);
        assert!(
            worker
                .update(&mut lease, WorkerOperation::Finish(None))
                .is_err()
        );
        let upload = distinct_intent(
            EffectOperation::PrinterUpload,
            &printer_id,
            600 + index as u64,
        );
        let upload_receipt = begin_and_confirm(
            &worker,
            &mut lease,
            upload,
            &format!("finish-upload-{index}"),
        );
        let primary_receipt = if start {
            let start = distinct_intent(
                EffectOperation::PrinterStart,
                &printer_id,
                610 + index as u64,
            );
            begin_and_confirm(&worker, &mut lease, start, &format!("finish-start-{index}"))
        } else {
            upload_receipt
        };
        let spoolman = distinct_intent(
            EffectOperation::SpoolmanDeduction,
            &format!("spoolman:finish:{index}"),
            620 + index as u64,
        );
        let spoolman_receipt = begin_and_confirm(
            &worker,
            &mut lease,
            spoolman,
            &format!("finish-spoolman-{index}"),
        );
        assert!(
            worker
                .update(&mut lease, WorkerOperation::Finish(Some(spoolman_receipt)),)
                .is_err()
        );
        let succeeded = worker
            .update(
                &mut lease,
                WorkerOperation::Finish(Some(primary_receipt.clone())),
            )
            .unwrap();
        assert_eq!(succeeded.state, PersistentState::Succeeded);
        assert_eq!(succeeded.result, Some(primary_receipt));
    }
    owner.shutdown().unwrap();
}
#[test]
fn active_and_failed_parents_cannot_authorize_start() {
    let (_, owner) = fixture();
    let queued = enqueue(&owner, "wrong-state-parent", printer("wrong-state-printer"));
    assert!(enqueue_start(&owner, "from-queued", &queued.job_id).is_err());
    let worker = owner.job_worker(admission()).unwrap();
    let claimed_attempt!(running, mut lease) = worker.claim().unwrap().unwrap();
    assert!(enqueue_start(&owner, "from-running", &running.job_id).is_err());
    let admitted = worker
        .update(
            &mut lease,
            WorkerOperation::BeginEffect(intent(
                EffectOperation::PrinterUpload,
                "wrong-state-printer",
            )),
        )
        .unwrap();
    assert!(enqueue_start(&owner, "from-admitted", &admitted.job_id).is_err());
    let uncertain = worker.update(&mut lease, WorkerOperation::Fail).unwrap();
    assert!(enqueue_start(&owner, "from-uncertain", &uncertain.job_id).is_err());
    let failed = job(reconcile(&owner, &uncertain, Decision::ConfirmNoEffect, None).unwrap());
    assert_eq!(failed.state, PersistentState::Failed);
    assert!(enqueue_start(&owner, "from-failed", &failed.job_id).is_err());
    let cancelled = enqueue(&owner, "cancelled-parent", printer("cancelled-printer"));
    let cancelled = job(call(
        &owner,
        UserOperation::Cancel {
            job_id: cancelled.job_id,
        },
    )
    .unwrap());
    assert!(enqueue_start(&owner, "from-cancelled", &cancelled.job_id).is_err());
    assert!(enqueue_start(&owner, "from-missing", "missing-parent").is_err());
    owner.shutdown().unwrap();
}
#[test]
fn succeeded_and_nonprinter_parents_cannot_authorize_start() {
    let (_, owner) = fixture();
    let worker = owner.job_worker(admission()).unwrap();
    let mut no_start = printer("no-start-printer");
    let Payload::PrinterUpload { start, .. } = &mut no_start else {
        unreachable!()
    };
    *start = false;
    let queued = enqueue(&owner, "no-start-parent", no_start);
    let claimed_attempt!(_, mut lease) = worker.claim().unwrap().unwrap();
    worker
        .update(
            &mut lease,
            WorkerOperation::BeginEffect(intent(
                EffectOperation::PrinterUpload,
                "no-start-printer",
            )),
        )
        .unwrap();
    worker
        .update(
            &mut lease,
            WorkerOperation::ConfirmEffect(receipt("no-start-printer")),
        )
        .unwrap();
    let succeeded = worker
        .update(
            &mut lease,
            WorkerOperation::Finish(Some(receipt("no-start-printer"))),
        )
        .unwrap();
    assert!(enqueue_start(&owner, "from-succeeded", &succeeded.job_id).is_err());
    assert_eq!(succeeded.job_id, queued.job_id);
    let mut reconciled_no_start = printer("reconciled-no-start-printer");
    let Payload::PrinterUpload { start, .. } = &mut reconciled_no_start else {
        unreachable!()
    };
    *start = false;
    enqueue(&owner, "reconciled-no-start-parent", reconciled_no_start);
    let claimed_attempt!(_, mut lease) = worker.claim().unwrap().unwrap();
    worker
        .update(
            &mut lease,
            WorkerOperation::BeginEffect(intent(
                EffectOperation::PrinterUpload,
                "reconciled-no-start-printer",
            )),
        )
        .unwrap();
    let uncertain = worker.update(&mut lease, WorkerOperation::Fail).unwrap();
    let reconciled = job(reconcile(
        &owner,
        &uncertain,
        Decision::ConfirmSucceeded,
        Some(receipt("reconciled-no-start-printer")),
    )
    .unwrap());
    assert_eq!(reconciled.state, PersistentState::Succeeded);
    assert!(enqueue_start(&owner, "from-reconciled", &reconciled.job_id).is_err());
    let parent = uploaded_only_parent(&owner, "child-parent", "child-parent-printer");
    let child = job(enqueue_start(&owner, "child-parent-child", &parent.job_id).unwrap());
    assert!(enqueue_start(&owner, "from-child", &child.job_id).is_err());
    let nonprinter = enqueue(&owner, "nonprinter-parent", Payload::CheckSourceUpdates {});
    assert!(enqueue_start(&owner, "from-nonprinter", &nonprinter.job_id).is_err());
    owner.shutdown().unwrap();
}
#[test]
fn uploaded_only_does_not_consume_active_queue_capacity() {
    let (_, owner) = fixture();
    let parent = uploaded_only_parent(&owner, "cap-parent", "cap-printer");
    assert_eq!(parent.state, PersistentState::UploadedOnly);
    for index in 0..1024 {
        enqueue(
            &owner,
            &format!("active-cap-{index}"),
            Payload::CheckSourceUpdates {},
        );
    }
    assert!(
        call(
            &owner,
            UserOperation::Enqueue {
                key: "active-cap-overflow".into(),
                payload_version: 1,
                payload: Payload::CheckSourceUpdates {},
            },
        )
        .is_err()
    );
    owner.shutdown().unwrap();
}
