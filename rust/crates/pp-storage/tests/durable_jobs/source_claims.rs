//! Source-claim, scoped-sync, and disk-quota integration tests for durable jobs.

use super::*;
use rusqlite::ErrorCode;

#[test]
fn scoped_sync_reserves_and_leases_only_listed_sources() {
    use pp_storage::catalog::Deletion;
    let (_, owner) = fixture();
    let catalog = owner.local_source_catalog();
    let first = source(&catalog, "Sync first");
    let second = source(&catalog, "Sync second");
    let outside = source(&catalog, "Outside sync");
    let removable = source(&catalog, "Unrelated deletion");
    let sync = enqueue(
        &owner,
        "scoped-sync",
        Payload::Sync {
            project_ids: Some(vec![first as u64, second as u64]),
        },
    );
    assert_eq!(deletion(&catalog, first), Deletion::ActiveWork);
    assert_eq!(deletion(&catalog, second), Deletion::ActiveWork);
    assert_eq!(
        deletion(&catalog, removable),
        Deletion::Deleted {
            source_id: removable
        }
    );
    let worker = owner.job_worker(admission()).unwrap();
    let claimed_attempt!(claimed, mut lease) = worker.claim().unwrap().unwrap();
    assert_eq!(claimed.job_id, sync.job_id);
    assert!(source_lease(&worker, &lease, None).is_err());
    assert!(source_lease(&worker, &lease, Some(outside)).is_err());
    for id in [first, second] {
        let source_work = source_lease(&worker, &lease, Some(id));
        // Sync reserves each target's Source when it claims the target.
        #[cfg(feature = "desktop_rebuild")]
        assert!(source_work.is_err());
        #[cfg(not(feature = "desktop_rebuild"))]
        source_work.unwrap().release().unwrap();
    }
    let unrelated = enqueue(
        &owner,
        "outside-import",
        Payload::ImportScan {
            project_id: outside as u64,
        },
    );
    enqueue(
        &owner,
        "overlapping-extract",
        Payload::ExtractSourceDocs {
            project_id: second as u64,
        },
    );
    let claimed_attempt!(claimed, mut other_lease) = worker.claim().unwrap().unwrap();
    assert_eq!(claimed.job_id, unrelated.job_id);
    worker
        .update(&mut other_lease, WorkerOperation::Finish(None))
        .unwrap();
    assert!(worker.claim().unwrap().is_none());
    let finish = worker.update(&mut lease, WorkerOperation::Finish(None));
    #[cfg(feature = "desktop_rebuild")]
    {
        assert_eq!(
            finish.unwrap_err().to_string(),
            "Sync operation belongs to its journal owner"
        );
        assert_eq!(get(&owner, &sync.job_id).state, PersistentState::Running);
        assert!(worker.claim().unwrap().is_none());
        call(
            &owner,
            UserOperation::Cancel {
                job_id: sync.job_id,
            },
        )
        .unwrap();
    }
    #[cfg(not(feature = "desktop_rebuild"))]
    finish.unwrap();
    assert!(worker.claim().unwrap().is_some());
    owner.shutdown().unwrap();
}

#[test]
fn legacy_scoped_sync_wildcard_column_reopens_with_payload_scope() {
    use pp_storage::catalog::Deletion;
    let (path, owner) = fixture();
    let catalog = owner.local_source_catalog();
    let id = source(&catalog, "Legacy scoped");
    let other = source(&catalog, "Legacy unrelated");
    let sync = enqueue(
        &owner,
        "legacy-sync",
        Payload::Sync {
            project_ids: Some(vec![id as u64]),
        },
    );
    owner.shutdown().unwrap();
    let raw = Connection::open(path.join("print-partner.db")).unwrap();
    raw.execute(
        "UPDATE durable_jobs SET resource='source:*' WHERE id=?1",
        [&sync.job_id],
    )
    .unwrap();
    drop(raw);
    let owner = WriterOwner::open(&path, Limits::default()).unwrap().0;
    let catalog = owner.local_source_catalog();
    assert_eq!(deletion(&catalog, id), Deletion::ActiveWork);
    assert_eq!(
        deletion(&catalog, other),
        Deletion::Deleted { source_id: other }
    );
    let worker = owner.job_worker(admission()).unwrap();
    let claimed_attempt!(_, lease) = worker.claim().unwrap().unwrap();
    assert!(source_lease(&worker, &lease, Some(other)).is_err());
    let stored: String = readonly(&path)
        .query_row(
            "SELECT resource FROM durable_jobs WHERE id=?1",
            [&sync.job_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stored, format!("source-set:{id}"));
    owner.shutdown().unwrap();
}

#[test]
fn empty_scoped_sync_does_not_reserve_any_source() {
    use pp_storage::catalog::Deletion;
    let (_, owner) = fixture();
    let catalog = owner.local_source_catalog();
    let id = source(&catalog, "Empty sync unrelated");
    enqueue(
        &owner,
        "empty-sync",
        Payload::Sync {
            project_ids: Some(vec![]),
        },
    );
    assert_eq!(deletion(&catalog, id), Deletion::Deleted { source_id: id });
    let worker = owner.job_worker(admission()).unwrap();
    let claimed_attempt!(_, lease) = worker.claim().unwrap().unwrap();
    assert!(source_lease(&worker, &lease, Some(id)).is_err());
    assert!(source_lease(&worker, &lease, None).is_err());
    owner.shutdown().unwrap();
}

fn disk_full(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<rusqlite::Error>(),
        Some(rusqlite::Error::SqliteFailure(code, _)) if code.code == ErrorCode::DiskFull
    )
}

#[test]
fn ticket_t_28_claims_writer_disk_quota_keeps_the_active_attempt() {
    let (_path, owner) = fixture();
    let worker = owner
        .job_worker(WorkerAdmission {
            kinds: vec![(JobKind::CheckSourceUpdates, 1), (JobKind::Sync, 1)],
            total: 4,
            per_resource: 4,
            lease_seconds: 60,
        })
        .unwrap();
    let held = enqueue(&owner, "held", Payload::CheckSourceUpdates {});
    let claimed_attempt!(claimed, _lease) = worker.claim().unwrap().unwrap();
    assert_eq!(claimed.job_id, held.job_id);
    assert_eq!(claimed.attempt, 1);
    assert_eq!(claimed.state, PersistentState::Running);
    let victim = enqueue(&owner, "victim", Payload::Sync { project_ids: None });
    assert_eq!(victim.attempt, 0);
    assert_eq!(victim.state, PersistentState::Queued);

    let refused = owner
        .admit_disk_quota(1)
        .expect_err("quota below the database size");
    assert!(refused.to_string().contains("below"), "{refused:#}");
    // SQLite clamps an undersized max_page_count to the current size. A refusal
    // must leave the previous limit in place so later writes can still grow.
    let before = owner.database_pages().unwrap();
    let mut grew = false;
    for index in 0..64 {
        enqueue(
            &owner,
            &format!("grow-{index}"),
            Payload::CheckSourceUpdates {},
        );
        if owner.database_pages().unwrap() > before {
            grew = true;
            break;
        }
    }
    assert!(
        grew,
        "refused disk quota froze the database at {before} pages"
    );

    let pages = owner.database_pages().unwrap();
    assert!(pages > 1, "schema occupies more than one page");
    assert_eq!(owner.admit_disk_quota(pages).unwrap(), pages);
    // SQLite clamps max_page_count above 0xfffffffe to that maximum and
    // returns it. A refusal must keep the quota admitted just above.
    let oversized = owner
        .admit_disk_quota(u32::MAX)
        .expect_err("quota above the sqlite page limit");
    assert!(oversized.to_string().contains("exceeds"), "{oversized:#}");
    let mut grew_after_oversized = false;
    for index in 0..32 {
        match call(
            &owner,
            UserOperation::Enqueue {
                key: format!("oversize-{index}"),
                payload_version: 1,
                payload: Payload::CheckSourceUpdates {},
            },
        ) {
            Ok(_) => {
                if owner.database_pages().unwrap() > pages {
                    grew_after_oversized = true;
                    break;
                }
            }
            Err(error) => {
                assert!(disk_full(&error), "{error:#}");
                break;
            }
        }
    }
    assert!(
        !grew_after_oversized,
        "refused oversized quota ({oversized}) raised the page limit past {pages}"
    );

    let mut failed_key = None;
    for index in 0..256 {
        let key = format!("fill-{index}");
        match call(
            &owner,
            UserOperation::Enqueue {
                key: key.clone(),
                payload_version: 1,
                payload: Payload::CheckSourceUpdates {},
            },
        ) {
            Ok(_) => {}
            Err(error) => {
                assert!(disk_full(&error), "{error:#}");
                failed_key = Some(key);
                break;
            }
        }
    }
    let failed_key = failed_key.expect("admitted disk quota must reject a job write");

    let still = get(&owner, &held.job_id);
    assert_eq!(still.attempt, claimed.attempt);
    assert_eq!(still.generation, claimed.generation);
    assert_eq!(still.state_version, claimed.state_version);
    assert_eq!(still.state, PersistentState::Running);
    let queued = get(&owner, &victim.job_id);
    assert_eq!(queued.attempt, 0);
    assert_eq!(queued.generation, 0);
    assert_eq!(queued.state, PersistentState::Queued);
    match call(
        &owner,
        UserOperation::History {
            job_id: victim.job_id.clone(),
            before_version: None,
            limit: 20,
        },
    )
    .unwrap()
    {
        Outcome::History(entries) => {
            assert!(entries.iter().all(|entry| entry.event != "claimed"));
        }
        _ => panic!("history"),
    }
    let still = get(&owner, &held.job_id);
    assert_eq!(still.attempt, 1);
    assert_eq!(still.generation, claimed.generation);
    assert_eq!(still.state, PersistentState::Running);

    assert_eq!(owner.admit_disk_quota(pages + 64).unwrap(), pages + 64);
    let claimed_attempt!(retried, _) = worker.claim().unwrap().unwrap();
    assert_eq!(retried.job_id, victim.job_id);
    assert_eq!(retried.attempt, 1);
    assert_eq!(retried.state, PersistentState::Running);
    let still = get(&owner, &held.job_id);
    assert_eq!(still.attempt, 1);
    assert_eq!(still.generation, claimed.generation);

    let created = enqueue(&owner, &failed_key, Payload::CheckSourceUpdates {});
    let replayed = enqueue(&owner, &failed_key, Payload::CheckSourceUpdates {});
    assert_eq!(replayed.job_id, created.job_id);
    owner.shutdown().unwrap();
}

#[cfg(feature = "desktop_rebuild")]
#[test]
fn individual_source_claim_skips_busy_head_without_mutating_it() {
    let (_, owner) = fixture();
    let catalog = owner.local_source_catalog();
    let busy_id = source(&catalog, "Busy head");
    let free_id = source(&catalog, "Free tail");
    let first = enqueue(
        &owner,
        "busy-owner",
        Payload::ImportScan {
            project_id: busy_id as u64,
        },
    );
    let mut config = admission();
    for (_, capacity) in &mut config.kinds {
        *capacity = 2;
    }
    let worker = owner.job_worker(config).unwrap();
    let mut active = worker.claim().unwrap().unwrap();
    assert_eq!(active.job.job_id, first.job_id);
    let waiting = enqueue(
        &owner,
        "busy-waiting",
        Payload::ImportScan {
            project_id: busy_id as u64,
        },
    );
    let free = enqueue(
        &owner,
        "free-tail",
        Payload::ImportScan {
            project_id: free_id as u64,
        },
    );
    worker
        .update(&mut active.lease, WorkerOperation::Finish(None))
        .unwrap();
    assert_eq!(get(&owner, &first.job_id).state, PersistentState::Succeeded);
    let before = get(&owner, &waiting.job_id);
    let mut other = worker.claim().unwrap().unwrap();
    assert_eq!(other.job.job_id, free.job_id);
    assert!(worker.claim().unwrap().is_none());
    let after = get(&owner, &waiting.job_id);
    assert_eq!(after.state_version, before.state_version);
    assert_eq!(after.attempt, before.attempt);
    assert_eq!(after.generation, before.generation);
    worker
        .update(&mut other.lease, WorkerOperation::Finish(None))
        .unwrap();
    drop(other.source_work.take());
    drop(active.source_work.take());
    let next = worker.claim().unwrap().unwrap();
    assert_eq!(next.job.job_id, waiting.job_id);
    owner.shutdown().unwrap();
}

#[cfg(feature = "desktop_rebuild")]
#[test]
fn expired_attempt_keeps_source_authority_until_drop() {
    let (_, owner) = fixture();
    let id = source(&owner.local_source_catalog(), "Expired overlap");
    let queued = enqueue(
        &owner,
        "expired-overlap",
        Payload::ExtractSourceDocs {
            project_id: id as u64,
        },
    );
    let mut config = admission();
    config.lease_seconds = 1;
    let worker = owner.job_worker(config).unwrap();
    let mut first = worker.claim().unwrap().unwrap();
    wait_for_lease_expiry(&first.job);
    assert!(worker.claim().unwrap().is_none());
    let recovered = get(&owner, &queued.job_id);
    assert_eq!(recovered.state, PersistentState::Queued);
    assert_eq!(recovered.attempt, 1);
    assert!(worker.claim().unwrap().is_none());
    let unchanged = get(&owner, &queued.job_id);
    assert_eq!(unchanged.state_version, recovered.state_version);
    assert_eq!(unchanged.attempt, recovered.attempt);
    assert_eq!(unchanged.generation, recovered.generation);
    drop(first.source_work.take());
    let second = worker.claim().unwrap().unwrap();
    assert_eq!(second.job.job_id, queued.job_id);
    assert_eq!(second.job.attempt, 2);
    owner.shutdown().unwrap();
}

#[cfg(feature = "desktop_rebuild")]
#[test]
fn duplicate_direct_and_wildcard_source_leases_are_typed_busy() {
    let (_, owner) = fixture();
    let catalog = owner.local_source_catalog();
    let id = source(&catalog, "Typed busy");
    let direct = catalog
        .begin_work(id, &AtomicBool::new(false), Duration::from_secs(5))
        .unwrap();
    let duplicate = match catalog.begin_work(id, &AtomicBool::new(false), Duration::from_secs(5)) {
        Err(error) => error,
        Ok(_) => panic!("duplicate direct Source lease accepted"),
    };
    assert!(
        duplicate
            .downcast_ref::<pp_storage::catalog::SourceBusy>()
            .is_some()
    );
    let queued = enqueue(&owner, "wildcard-busy", Payload::CheckSourceUpdates {});
    let worker = owner.job_worker(admission()).unwrap();
    let wildcard = worker.claim().unwrap().unwrap();
    assert!(wildcard.source_work.is_none());
    let duplicate = match source_lease(&worker, &wildcard.lease, Some(id)) {
        Err(error) => error,
        Ok(_) => panic!("duplicate wildcard Source lease accepted"),
    };
    assert!(
        duplicate
            .downcast_ref::<pp_storage::catalog::SourceBusy>()
            .is_some()
    );
    assert_eq!(get(&owner, &queued.job_id).state, PersistentState::Running);
    drop(direct);
    let mut released = source_lease(&worker, &wildcard.lease, Some(id)).unwrap();
    released.release().unwrap();
    owner.shutdown().unwrap();
}

#[cfg(feature = "desktop_rebuild")]
#[test]
fn abandoned_claim_reply_releases_source_authority() {
    let (_, owner) = fixture();
    let catalog = owner.local_source_catalog();
    let id = source(&catalog, "Abandoned claim");
    let queued = enqueue(
        &owner,
        "abandoned-claim",
        Payload::ImportScan {
            project_id: id as u64,
        },
    );
    let worker = owner.job_worker(admission()).unwrap();
    drop(
        worker
            .claim_pending(&AtomicBool::new(false), Duration::from_secs(5))
            .unwrap(),
    );
    catalog
        .execute(pp_storage::catalog::Request::Get { id })
        .unwrap();
    assert_eq!(get(&owner, &queued.job_id).state, PersistentState::Running);
    let mut lease = catalog
        .begin_work(id, &AtomicBool::new(false), Duration::from_secs(5))
        .unwrap();
    lease.release().unwrap();
    owner.shutdown().unwrap();
}

#[cfg(feature = "desktop_rebuild")]
#[test]
fn missing_source_job_fails_without_starving_healthy_work() {
    let (_, owner) = fixture();
    let valid_id = source(&owner.local_source_catalog(), "Healthy tail");
    let invalid = enqueue(
        &owner,
        "missing-head",
        Payload::ImportScan { project_id: 9876 },
    );
    std::thread::sleep(Duration::from_millis(1100));
    let valid = enqueue(
        &owner,
        "healthy-tail",
        Payload::ImportScan {
            project_id: valid_id as u64,
        },
    );
    let worker = owner.job_worker(admission()).unwrap();
    let claim = worker.claim().unwrap().unwrap();
    assert_eq!(claim.job.job_id, valid.job_id);
    let failed = get(&owner, &invalid.job_id);
    assert_eq!(failed.state, PersistentState::Failed);
    assert_eq!(failed.attempt, 0);
    assert_eq!(failed.generation, 0);
    assert_eq!(
        failed.recovery.as_deref(),
        Some("Source is unavailable for this job")
    );
    let history = match call(
        &owner,
        UserOperation::History {
            job_id: invalid.job_id,
            before_version: None,
            limit: 10,
        },
    )
    .unwrap()
    {
        Outcome::History(history) => history,
        _ => panic!("job history required"),
    };
    assert!(
        history
            .iter()
            .any(|entry| entry.event == "source_unavailable")
    );
    assert!(worker.claim().unwrap().is_none());
    owner.shutdown().unwrap();
}

#[cfg(feature = "desktop_rebuild")]
#[test]
fn foreign_source_job_fails_without_tenant_leak_or_starvation() {
    use pp_storage::catalog::Credentials;
    let (_, owner) = fixture();
    let (_, token) = register(&owner, "foreign-source@example.test");
    let tenant_catalog = owner.source_catalog(Credentials::Session(Secret::new(token)));
    let foreign_id = source(&tenant_catalog, "Foreign Source");
    let local_id = source(&owner.local_source_catalog(), "Local tail");
    let invalid = enqueue(
        &owner,
        "foreign-head",
        Payload::ExtractSourceDocs {
            project_id: foreign_id as u64,
        },
    );
    std::thread::sleep(Duration::from_millis(1100));
    let valid = enqueue(
        &owner,
        "local-tail",
        Payload::ExtractSourceDocs {
            project_id: local_id as u64,
        },
    );
    let worker = owner.job_worker(admission()).unwrap();
    let claim = worker.claim().unwrap().unwrap();
    assert_eq!(claim.job.job_id, valid.job_id);
    let failed = get(&owner, &invalid.job_id);
    assert_eq!(failed.state, PersistentState::Failed);
    assert_eq!(failed.attempt, 0);
    assert_eq!(failed.generation, 0);
    assert_eq!(
        failed.recovery.as_deref(),
        Some("Source is unavailable for this job")
    );
    let mut tenant_work = tenant_catalog
        .begin_work(foreign_id, &AtomicBool::new(false), Duration::from_secs(5))
        .unwrap();
    tenant_work.release().unwrap();
    owner.shutdown().unwrap();
}

#[cfg(feature = "desktop_rebuild")]
#[test]
fn individual_source_claim_prevents_overlap_with_spare_resource_capacity() {
    let (_, owner) = fixture();
    let id = source(&owner.local_source_catalog(), "Shared Source");
    let first = enqueue(
        &owner,
        "first",
        Payload::ImportScan {
            project_id: id as u64,
        },
    );
    let second = enqueue(
        &owner,
        "second",
        Payload::ExtractSourceDocs {
            project_id: id as u64,
        },
    );
    let mut config = admission();
    config.per_resource = 2;
    let worker = owner.job_worker(config).unwrap();
    let mut claimed = worker.claim().unwrap().unwrap();
    assert_eq!(claimed.job.job_id, first.job_id);
    assert!(claimed.source_work.is_some());
    let before = get(&owner, &second.job_id);
    assert!(worker.claim().unwrap().is_none());
    let after = get(&owner, &second.job_id);
    assert_eq!(after.state, PersistentState::Queued);
    assert_eq!(after.state_version, before.state_version);
    assert_eq!(after.attempt, 0);
    assert_eq!(after.generation, 0);
    worker
        .update(&mut claimed.lease, WorkerOperation::Finish(None))
        .unwrap();
    assert!(worker.claim().unwrap().is_none());
    drop(claimed.source_work.take());
    let next = worker.claim().unwrap().unwrap();
    assert_eq!(next.job.job_id, second.job_id);
    assert!(next.source_work.is_some());
    owner.shutdown().unwrap();
}
