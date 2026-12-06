//! Archived replay, reconciliation truth-table, and retention history integration tests for durable jobs.

use super::*;

#[test]
fn archived_enqueue_replay_rejects_mismatched_identity_without_writes() {
    for field in ["tenant", "job_id"] {
        let (path, owner) = fixture();
        let parent = uploaded_only_parent(&owner, "replay-identity", "replay-printer");
        owner.shutdown().unwrap();
        let raw = Connection::open(path.join("print-partner.db")).unwrap();
        raw.execute(
            "UPDATE durable_jobs SET updated=updated-172800,document=json_set(document,'$.updated_at',updated-172800)",
            [],
        ).unwrap();
        drop(raw);
        let owner = WriterOwner::open(&path, Limits::default()).unwrap().0;
        assert_eq!(owner.retain_jobs(1, 1).unwrap(), 1);
        owner.shutdown().unwrap();
        let raw = Connection::open(path.join("print-partner.db")).unwrap();
        raw.execute(
            "UPDATE durable_job_keys SET archived_document=json_set(archived_document,?1,'other-identity') WHERE job_id=?2",
            rusqlite::params![format!("$.{field}"), parent.job_id],
        ).unwrap();
        let snapshot = || {
            raw.query_row(
            "SELECT archived_document,(SELECT COUNT(*) FROM durable_jobs),(SELECT COUNT(*) FROM durable_job_history),(SELECT COUNT(*) FROM durable_job_keys) FROM durable_job_keys WHERE job_id=?1",
            [&parent.job_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?, row.get::<_, i64>(3)?)),
        ).unwrap()
        };
        let before = snapshot();
        let owner = WriterOwner::open(&path, Limits::default()).unwrap().0;
        let error = call(
            &owner,
            UserOperation::Enqueue {
                key: "replay-identity".into(),
                payload_version: 1,
                payload: parent.payload.clone(),
            },
        )
        .err()
        .expect("Mismatched archived identity must reject replay");
        assert_eq!(error.to_string(), "Job not found");
        assert_eq!(snapshot(), before);
        owner.shutdown().unwrap();
    }
}
#[test]
fn archived_started_child_blocks_new_key_and_replays_original_key() {
    let (path, owner) = fixture();
    let parent = uploaded_only_parent(&owner, "archive-parent", "archive-printer");
    let child = job(enqueue_start(&owner, "archive-child", &parent.job_id).unwrap());
    let worker = owner.job_worker(admission()).unwrap();
    let claimed_attempt!(_, mut lease) = worker.claim().unwrap().unwrap();
    worker
        .update(
            &mut lease,
            WorkerOperation::BeginEffect(intent(EffectOperation::PrinterStart, "archive-printer")),
        )
        .unwrap();
    worker
        .update(
            &mut lease,
            WorkerOperation::ConfirmEffect(receipt("archive-printer")),
        )
        .unwrap();
    worker
        .update(
            &mut lease,
            WorkerOperation::Finish(Some(receipt("archive-printer"))),
        )
        .unwrap();
    owner.shutdown().unwrap();
    let raw = Connection::open(path.join("print-partner.db")).unwrap();
    raw.execute(
        "UPDATE durable_jobs SET updated=updated-172800, document=json_set(document,'$.updated_at',updated-172800)",
        [],
    )
    .unwrap();
    drop(raw);
    let owner = WriterOwner::open(&path, Limits::default()).unwrap().0;
    assert_eq!(owner.retain_jobs(1, 1).unwrap(), 2);
    assert_eq!(
        readonly(&path)
            .query_row("SELECT COUNT(*) FROM durable_jobs", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert!(enqueue_start(&owner, "archive-new-key", &parent.job_id).is_err());
    assert_eq!(
        job(enqueue_start(&owner, "archive-child", &parent.job_id).unwrap()).job_id,
        child.job_id
    );
    let raw = readonly(&path);
    for (sql, expected) in [
        (
            "EXPLAIN QUERY PLAN SELECT document FROM durable_jobs WHERE tenant=?1 AND json_extract(document,'$.payload.payload.uploaded_job_id')=?2",
            "durable_jobs_printer_start_parent",
        ),
        (
            "EXPLAIN QUERY PLAN SELECT archived_document FROM durable_job_keys WHERE tenant=?1 AND archived_document IS NOT NULL AND json_extract(archived_document,'$.payload.payload.uploaded_job_id')=?2",
            "durable_job_keys_archived_printer_start_parent",
        ),
    ] {
        let details = raw
            .prepare(sql)
            .unwrap()
            .query_map(rusqlite::params!["default", parent.job_id], |row| {
                row.get::<_, String>(3)
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert!(details.iter().any(|detail| detail.contains(expected)));
    }
    let details = raw
        .prepare("EXPLAIN QUERY PLAN SELECT document FROM durable_jobs WHERE tenant=?1 AND json_extract(document,'$.payload.payload.uploaded_job_id')=?2 UNION ALL SELECT archived_document FROM durable_job_keys WHERE tenant=?1 AND archived_document IS NOT NULL AND json_extract(archived_document,'$.payload.payload.uploaded_job_id')=?2")
        .unwrap()
        .query_map(rusqlite::params!["default", parent.job_id], |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert!(
        details.iter().any(|detail| detail
            .contains("SEARCH durable_jobs USING INDEX durable_jobs_printer_start_parent")),
        "{details:?}"
    );
    assert!(
        details.iter().any(|detail| detail.contains(
            "SEARCH durable_job_keys USING INDEX durable_job_keys_archived_printer_start_parent"
        )),
        "{details:?}"
    );
    assert!(
        !details
            .iter()
            .any(|detail| detail.contains("SCAN durable_")),
        "{details:?}"
    );
    drop(raw);
    owner.shutdown().unwrap();
}
#[test]
fn reachable_printer_reconciliation_truth_table_has_no_stranded_shape() {
    fn sequences(
        prefix: &mut Vec<EffectOperation>,
        remaining: &mut Vec<EffectOperation>,
        result: &mut Vec<Vec<EffectOperation>>,
    ) {
        if !prefix.is_empty() {
            result.push(prefix.clone());
        }
        for index in 0..remaining.len() {
            let operation = remaining.remove(index);
            prefix.push(operation);
            sequences(prefix, remaining, result);
            prefix.pop();
            remaining.insert(index, operation);
        }
    }
    let (_, owner) = fixture();
    let worker = owner.job_worker(admission()).unwrap();
    let mut operation_sequences = Vec::new();
    sequences(
        &mut Vec::new(),
        &mut vec![
            EffectOperation::SpoolmanDeduction,
            EffectOperation::PrinterUpload,
            EffectOperation::PrinterStart,
            EffectOperation::PrinterUploadAndStart,
        ],
        &mut operation_sequences,
    );
    let mut reachable = 0;
    let mut saw_spoolman_only = [false; 2];
    let mut saw_spoolman_first_upload = false;
    for start in [false, true] {
        for last_confirmed in [false, true] {
            for (case, operations) in operation_sequences.iter().enumerate() {
                let printer_id =
                    format!("truth-printer-{}-{last_confirmed}-{case}", u8::from(start));
                let mut payload = printer(&printer_id);
                let Payload::PrinterUpload {
                    start: payload_start,
                    ..
                } = &mut payload
                else {
                    unreachable!()
                };
                *payload_start = start;
                enqueue(
                    &owner,
                    &format!("truth-{}-{last_confirmed}-{case}", u8::from(start)),
                    payload,
                );
                let claimed_attempt!(_, mut lease) = worker.claim().unwrap().unwrap();
                let mut last_receipt = None;
                let mut scenario_receipts = Vec::new();
                let mut valid = true;
                for (index, operation) in operations.iter().copied().enumerate() {
                    let target = if operation == EffectOperation::SpoolmanDeduction {
                        format!("spoolman:truth:{case}:{index}")
                    } else {
                        printer_id.clone()
                    };
                    let effect_intent = distinct_intent(
                        operation,
                        &target,
                        1_000_000
                            + (u64::from(start) * 100_000)
                            + (u64::from(last_confirmed) * 50_000)
                            + (case as u64 * 100)
                            + index as u64,
                    );
                    let effect_receipt =
                        distinct_receipt(&effect_intent, &format!("truth-receipt-{case}-{index}"));
                    if worker
                        .update(&mut lease, WorkerOperation::BeginEffect(effect_intent))
                        .is_err()
                    {
                        valid = false;
                        break;
                    }
                    if index + 1 < operations.len() || last_confirmed {
                        worker
                            .update(
                                &mut lease,
                                WorkerOperation::ConfirmEffect(effect_receipt.clone()),
                            )
                            .unwrap();
                    }
                    scenario_receipts.push((operation, effect_receipt.clone()));
                    last_receipt = Some(effect_receipt);
                }
                if !valid {
                    worker.update(&mut lease, WorkerOperation::Fail).unwrap();
                    continue;
                }
                reachable += 1;
                let uncertain = worker.update(&mut lease, WorkerOperation::Fail).unwrap();
                let succeeded =
                    reconcile(&owner, &uncertain, Decision::ConfirmSucceeded, last_receipt);
                let terminal = match succeeded {
                    Ok(outcome) => job(outcome),
                    Err(_) => {
                        job(reconcile(&owner, &uncertain, Decision::ConfirmNoEffect, None).unwrap())
                    }
                };
                assert!(terminal.state.terminal());
                let confirmed = |operation| {
                    terminal.effects.iter().any(|effect| {
                        effect.intent.operation == operation
                            && effect.confirmed
                            && !effect.no_effect
                    })
                };
                let unresolved = |operation| {
                    terminal.effects.iter().any(|effect| {
                        effect.intent.operation == operation
                            && !effect.confirmed
                            && !effect.no_effect
                    })
                };
                let confirmed_upload = terminal
                    .effects
                    .iter()
                    .filter(|effect| {
                        effect.intent.operation == EffectOperation::PrinterUpload
                            && effect.confirmed
                            && !effect.no_effect
                    })
                    .count()
                    == 1;
                let start_proven = confirmed(EffectOperation::PrinterStart)
                    || confirmed(EffectOperation::PrinterUploadAndStart);
                let ordinary_success = start_proven || (!start && confirmed_upload);
                let uploaded_only = start
                    && confirmed_upload
                    && !start_proven
                    && !unresolved(EffectOperation::PrinterStart)
                    && !unresolved(EffectOperation::PrinterUploadAndStart)
                    && !terminal.effects.iter().any(|effect| {
                        effect.intent.operation == EffectOperation::PrinterUploadAndStart
                    });
                assert!(!(ordinary_success && uploaded_only));
                assert_eq!(
                    terminal.state,
                    if ordinary_success {
                        PersistentState::Succeeded
                    } else if uploaded_only {
                        PersistentState::UploadedOnly
                    } else {
                        PersistentState::Failed
                    }
                );
                if ordinary_success {
                    let expected_operation =
                        if operations.contains(&EffectOperation::PrinterUploadAndStart) {
                            EffectOperation::PrinterUploadAndStart
                        } else if start {
                            EffectOperation::PrinterStart
                        } else {
                            EffectOperation::PrinterUpload
                        };
                    let expected = scenario_receipts
                        .iter()
                        .find(|(operation, _)| *operation == expected_operation)
                        .map(|(_, receipt)| receipt.clone());
                    assert_eq!(terminal.result, expected);
                }
                if operations == &[EffectOperation::SpoolmanDeduction] {
                    saw_spoolman_only[usize::from(start)] = true;
                    assert_eq!(terminal.state, PersistentState::Failed);
                }
                if operations.first() == Some(&EffectOperation::SpoolmanDeduction)
                    && operations.contains(&EffectOperation::PrinterUpload)
                {
                    saw_spoolman_first_upload = true;
                }
            }
        }
    }
    assert_eq!(reachable, 30);
    assert_eq!(saw_spoolman_only, [true, true]);
    assert!(saw_spoolman_first_upload);
    owner.shutdown().unwrap();
}
#[test]
fn ticket_t_28_recovery_global_and_per_tenant_history_limits() {
    let (_, owner) = fixture();
    let (_, a) = register(&owner, "history-a@example.com");
    let (_, b) = register(&owner, "history-b@example.com");
    let worker = session_worker(&owner);
    for token in [&a, &b] {
        for index in 0..3 {
            session_call(
                &owner,
                policy(),
                token,
                UserOperation::Enqueue {
                    key: format!("history-{index}"),
                    payload_version: 1,
                    payload: Payload::CheckSourceUpdates {},
                },
            )
            .unwrap();
            let claimed_attempt!(_, mut lease) = worker.claim().unwrap().unwrap();
            worker
                .update(&mut lease, WorkerOperation::Finish(None))
                .unwrap();
        }
    }
    assert_eq!(owner.retain_jobs(2, 3).unwrap(), 3);
    let mut total = 0;
    for token in [&a, &b] {
        match session_call(
            &owner,
            policy(),
            token,
            UserOperation::List(JobListQuery::default()),
        )
        .unwrap()
        {
            Outcome::List(records) => {
                assert!(records.len() <= 2);
                total += records.len();
            }
            _ => panic!("history list"),
        }
    }
    assert_eq!(total, 3);
    owner.shutdown().unwrap();
}
#[test]
fn ticket_t_28_recovery_old_completed_history_expires_but_uncertainty_survives() {
    let (path, owner) = fixture();
    let done = enqueue(&owner, "old-done", Payload::CheckSourceUpdates {});
    let worker = owner.job_worker(admission()).unwrap();
    let claimed_attempt!(_, mut lease) = worker.claim().unwrap().unwrap();
    worker
        .update(&mut lease, WorkerOperation::Finish(None))
        .unwrap();
    let pending = enqueue(&owner, "old-uncertain", printer("p"));
    let claimed_attempt!(_, mut lease) = worker.claim().unwrap().unwrap();
    worker
        .update(
            &mut lease,
            WorkerOperation::BeginEffect(intent(EffectOperation::PrinterUpload, "p")),
        )
        .unwrap();
    worker.update(&mut lease, WorkerOperation::Fail).unwrap();
    owner.shutdown().unwrap();
    let raw = Connection::open(path.join("print-partner.db")).unwrap();
    raw.execute_batch("UPDATE durable_jobs SET updated=updated-172800,document=json_set(document,'$.updated_at',updated-172800);").unwrap();
    drop(raw);
    let (owner, _) = WriterOwner::open(&path, Limits::default()).unwrap();
    match call(&owner, UserOperation::List(JobListQuery::default())).unwrap() {
        Outcome::List(records) => {
            assert_eq!(records.len(), 1);
            assert_eq!(records[0].job_id, pending.job_id);
        }
        _ => panic!("list"),
    };
    assert_eq!(
        enqueue(&owner, "old-done", Payload::CheckSourceUpdates {}).job_id,
        done.job_id
    );
    owner.shutdown().unwrap();
}
