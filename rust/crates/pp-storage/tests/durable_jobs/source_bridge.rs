//! Source-bridge reservation, lease lifetime, and uncertainty integration tests for durable jobs.

use super::*;

#[test]
fn integration_source_id_reservations_and_live_lease_have_distinct_lifetimes() {
    use pp_storage::catalog::Deletion;
    let (_, owner) = fixture();
    let catalog = owner.local_source_catalog();
    let id = source(&catalog, "Individual");
    let other = source(&catalog, "Other");
    let first = enqueue(
        &owner,
        "individual",
        Payload::ImportScan {
            project_id: id as u64,
        },
    );
    let second = enqueue(
        &owner,
        "same-source",
        Payload::ExtractSourceDocs {
            project_id: id as u64,
        },
    );
    assert_eq!(deletion(&catalog, id), Deletion::ActiveWork);
    assert_eq!(
        deletion(&catalog, other),
        Deletion::Deleted { source_id: other }
    );
    let worker = owner.job_worker(admission()).unwrap();
    let claimed_attempt!(claimed, mut lease, source_work) = worker.claim().unwrap().unwrap();
    assert_eq!(claimed.job_id, first.job_id);
    assert!(source_lease(&worker, &lease, Some(id)).is_err());
    #[cfg(feature = "desktop_rebuild")]
    let mut live = source_work.unwrap();
    #[cfg(not(feature = "desktop_rebuild"))]
    let mut live = source_lease(&worker, &lease, None).unwrap();
    #[cfg(feature = "desktop_rebuild")]
    assert!(
        source_lease(&worker, &lease, None)
            .err()
            .unwrap()
            .downcast_ref::<pp_storage::catalog::SourceBusy>()
            .is_some()
    );
    let stale = lease.clone();
    worker
        .update(&mut lease, WorkerOperation::Heartbeat)
        .unwrap();
    assert!(source_lease(&worker, &stale, None).is_err());
    worker
        .update(&mut lease, WorkerOperation::Finish(None))
        .unwrap();
    assert!(source_lease(&worker, &lease, None).is_err());
    call(
        &owner,
        UserOperation::Cancel {
            job_id: second.job_id,
        },
    )
    .unwrap();
    assert_eq!(deletion(&catalog, id), Deletion::ActiveWork);
    live.release().unwrap();
    assert_eq!(deletion(&catalog, id), Deletion::Deleted { source_id: id });
    owner.shutdown().unwrap();
}
#[test]
fn integration_drop_and_orderly_restart_keep_source_reservations() {
    use pp_storage::catalog::Deletion;
    let (path, owner) = fixture();
    let catalog = owner.local_source_catalog();
    let id = source(&catalog, "Restart");
    let queued = enqueue(
        &owner,
        "restart-source",
        Payload::ImportScan {
            project_id: id as u64,
        },
    );
    let worker = owner.job_worker(admission()).unwrap();
    let claimed_attempt!(_, old, source_work) = worker.claim().unwrap().unwrap();
    #[cfg(feature = "desktop_rebuild")]
    drop(source_work.unwrap());
    #[cfg(not(feature = "desktop_rebuild"))]
    drop(source_lease(&worker, &old, None).unwrap());
    assert_eq!(deletion(&catalog, id), Deletion::ActiveWork);
    owner.shutdown().unwrap();
    let owner = WriterOwner::open(&path, Limits::default()).unwrap().0;
    let catalog = owner.local_source_catalog();
    assert_eq!(get(&owner, &queued.job_id).state, PersistentState::Queued);
    assert_eq!(deletion(&catalog, id), Deletion::ActiveWork);
    let worker = owner.job_worker(admission()).unwrap();
    assert!(source_lease(&worker, &old, None).is_err());
    let claimed_attempt!(_, _current, source_work) = worker.claim().unwrap().unwrap();
    #[cfg(feature = "desktop_rebuild")]
    let mut live = source_work.unwrap();
    #[cfg(not(feature = "desktop_rebuild"))]
    let mut live = source_lease(&worker, &_current, None).unwrap();
    live.release().unwrap();
    call(
        &owner,
        UserOperation::Cancel {
            job_id: queued.job_id,
        },
    )
    .unwrap();
    assert_eq!(deletion(&catalog, id), Deletion::Deleted { source_id: id });
    owner.shutdown().unwrap();
}
#[test]
fn integration_wildcard_uncertainty_and_abandon_guard_until_matching_resolution() {
    use pp_storage::catalog::Deletion;
    for payload in [
        Payload::Sync { project_ids: None },
        Payload::CheckSourceUpdates {},
    ] {
        if cfg!(feature = "desktop_rebuild") && matches!(payload, Payload::Sync { .. }) {
            continue;
        }
        let (path, owner) = fixture();
        let catalog = owner.local_source_catalog();
        let id = source(&catalog, "Wildcard");
        let another = source(&catalog, "Wildcard other");
        let sync = matches!(payload, Payload::Sync { .. });
        let queued = enqueue(&owner, "wildcard", payload);
        assert_eq!(deletion(&catalog, id), Deletion::ActiveWork);
        let worker = owner.job_worker(admission()).unwrap();
        let claimed_attempt!(_, mut lease) = worker.claim().unwrap().unwrap();
        assert!(source_lease(&worker, &lease, None).is_err());
        // Sync reserves each target's Source when it claims the target.
        if cfg!(feature = "desktop_rebuild") && sync {
            assert!(source_lease(&worker, &lease, Some(id)).is_err());
        } else {
            source_lease(&worker, &lease, Some(id))
                .unwrap()
                .release()
                .unwrap();
        }
        worker
            .update(
                &mut lease,
                WorkerOperation::BeginEffect(intent(
                    EffectOperation::SourceRefresh,
                    "source-operation",
                )),
            )
            .unwrap();
        assert_eq!(deletion(&catalog, another), Deletion::ActiveWork);
        owner.shutdown().unwrap();
        let owner = WriterOwner::open(&path, Limits::default()).unwrap().0;
        let catalog = owner.local_source_catalog();
        let recovered = get(&owner, &queued.job_id);
        assert_eq!(recovered.state, PersistentState::ReconciliationRequired);
        assert_eq!(deletion(&catalog, id), Deletion::ActiveWork);
        let decide = |record: &JobRecord, hash: &str, decision| UserOperation::Reconcile {
            job_id: record.job_id.clone(),
            expected_version: record.state_version,
            expected_generation: record.generation,
            effect_hash: hash.into(),
            decision,
            receipt: None,
        };
        assert!(
            call(
                &owner,
                decide(&recovered, &"c".repeat(64), Decision::ConfirmNoEffect)
            )
            .is_err()
        );
        let abandoned = job(call(
            &owner,
            decide(&recovered, &"b".repeat(64), Decision::Abandon),
        )
        .unwrap());
        assert_eq!(deletion(&catalog, another), Deletion::ActiveWork);
        let additional = enqueue(
            &owner,
            "second-reservation",
            Payload::ImportScan {
                project_id: id as u64,
            },
        );
        call(
            &owner,
            decide(&abandoned, &"b".repeat(64), Decision::ConfirmNoEffect),
        )
        .unwrap();
        assert_eq!(
            deletion(&catalog, another),
            Deletion::Deleted { source_id: another }
        );
        assert_eq!(deletion(&catalog, id), Deletion::ActiveWork);
        call(
            &owner,
            UserOperation::Cancel {
                job_id: additional.job_id,
            },
        )
        .unwrap();
        assert_eq!(deletion(&catalog, id), Deletion::Deleted { source_id: id });
        owner.shutdown().unwrap();
    }
}
#[test]
fn integration_source_bridge_rejects_foreign_worker_missing_source_and_non_source_attempt() {
    let (_, owner) = fixture();
    let worker = owner.job_worker(admission()).unwrap();
    let foreign = owner.job_worker(admission()).unwrap();
    let missing = enqueue(&owner, "missing", Payload::ImportScan { project_id: 9876 });
    #[cfg(feature = "desktop_rebuild")]
    {
        assert!(worker.claim().unwrap().is_none());
        let failed = get(&owner, &missing.job_id);
        assert_eq!(failed.state, PersistentState::Failed);
        assert_eq!(failed.attempt, 0);
        assert_eq!(failed.generation, 0);
    }
    #[cfg(not(feature = "desktop_rebuild"))]
    let claimed_attempt!(_, lease) = worker.claim().unwrap().unwrap();
    #[cfg(not(feature = "desktop_rebuild"))]
    assert!(source_lease(&worker, &lease, None).is_err());
    #[cfg(not(feature = "desktop_rebuild"))]
    assert!(source_lease(&foreign, &lease, None).is_err());
    call(
        &owner,
        UserOperation::Cancel {
            job_id: missing.job_id,
        },
    )
    .unwrap();
    enqueue(&owner, "printer", printer("ordinary-fixture"));
    let claimed_attempt!(_, lease) = worker.claim().unwrap().unwrap();
    assert!(source_lease(&worker, &lease, Some(1)).is_err());
    assert!(source_lease(&foreign, &lease, Some(1)).is_err());
    owner.shutdown().unwrap();
}
#[test]
fn integration_wildcard_lookup_and_reservations_are_tenant_owned() {
    use pp_storage::catalog::{Credentials, Deletion};
    let (_, owner) = fixture();
    let (_, token) = register(&owner, "source-tenant@example.test");
    let tenant_catalog = owner.source_catalog(Credentials::Session(Secret::new(token.clone())));
    let tenant_id = source(&tenant_catalog, "Tenant source");
    let local_catalog = owner.local_source_catalog();
    let local_id = source(&local_catalog, "Local source");
    let queued = job(session_call(
        &owner,
        policy(),
        &token,
        UserOperation::Enqueue {
            key: "tenant-wildcard".into(),
            payload_version: 1,
            payload: Payload::CheckSourceUpdates {},
        },
    )
    .unwrap());
    let worker = session_worker(&owner);
    let claimed_attempt!(_, lease) = worker.claim().unwrap().unwrap();
    assert!(source_lease(&worker, &lease, Some(local_id)).is_err());
    let mut live = source_lease(&worker, &lease, Some(tenant_id)).unwrap();
    assert_eq!(deletion(&tenant_catalog, tenant_id), Deletion::ActiveWork);
    assert_eq!(
        deletion(&local_catalog, local_id),
        Deletion::Deleted {
            source_id: local_id
        }
    );
    live.release().unwrap();
    session_call(
        &owner,
        policy(),
        &token,
        UserOperation::Cancel {
            job_id: queued.job_id,
        },
    )
    .unwrap();
    assert_eq!(
        deletion(&tenant_catalog, tenant_id),
        Deletion::Deleted {
            source_id: tenant_id
        }
    );
    owner.shutdown().unwrap();
}
#[test]
fn integration_source_bridge_expiry_and_cancelled_admission() {
    let (_, owner) = fixture();
    let id = source(&owner.local_source_catalog(), "Expiry");
    enqueue(
        &owner,
        "expiry",
        Payload::ExtractSourceDocs {
            project_id: id as u64,
        },
    );
    let mut config = admission();
    config.lease_seconds = 1;
    let worker = owner.job_worker(config).unwrap();
    let claimed_attempt!(claimed, lease) = worker.claim().unwrap().unwrap();
    assert!(
        worker
            .begin_source_work(&lease, None, &AtomicBool::new(true), Duration::ZERO)
            .is_err()
    );
    wait_for_lease_expiry(&claimed);
    assert!(source_lease(&worker, &lease, None).is_err());
    assert_eq!(
        deletion(&owner.local_source_catalog(), id),
        pp_storage::catalog::Deletion::ActiveWork
    );
    owner.shutdown().unwrap();
}

#[test]
fn integration_individual_uncertain_reservation_survives_restart_and_matching_success() {
    use pp_storage::catalog::Deletion;
    let (path, owner) = fixture();
    let catalog = owner.local_source_catalog();
    let id = source(&catalog, "Individual uncertain");
    let other = source(&catalog, "Unreserved individual");
    let queued = enqueue(
        &owner,
        "individual-effect",
        Payload::ImportScan {
            project_id: id as u64,
        },
    );
    let worker = owner.job_worker(admission()).unwrap();
    let claimed_attempt!(_, mut lease, source_work) = worker.claim().unwrap().unwrap();
    worker
        .update(
            &mut lease,
            WorkerOperation::BeginEffect(intent(EffectOperation::SourceRefresh, "source-effect")),
        )
        .unwrap();
    #[cfg(feature = "desktop_rebuild")]
    let mut live = source_work.unwrap();
    #[cfg(not(feature = "desktop_rebuild"))]
    let mut live = source_lease(&worker, &lease, None).unwrap();
    live.release().unwrap();
    owner.shutdown().unwrap();
    let owner = WriterOwner::open(&path, Limits::default()).unwrap().0;
    let catalog = owner.local_source_catalog();
    let uncertain = get(&owner, &queued.job_id);
    assert_eq!(uncertain.state, PersistentState::ReconciliationRequired);
    assert_eq!(deletion(&catalog, id), Deletion::ActiveWork);
    assert_eq!(
        deletion(&catalog, other),
        Deletion::Deleted { source_id: other }
    );
    let resolve = |receipt| UserOperation::Reconcile {
        job_id: queued.job_id.clone(),
        expected_version: uncertain.state_version,
        expected_generation: uncertain.generation,
        effect_hash: "b".repeat(64),
        decision: Decision::ConfirmSucceeded,
        receipt: Some(receipt),
    };
    assert!(call(&owner, resolve(receipt("wrong-source-effect"))).is_err());
    assert_eq!(deletion(&catalog, id), Deletion::ActiveWork);
    call(&owner, resolve(receipt("source-effect"))).unwrap();
    assert_eq!(deletion(&catalog, id), Deletion::Deleted { source_id: id });
    owner.shutdown().unwrap();
}
