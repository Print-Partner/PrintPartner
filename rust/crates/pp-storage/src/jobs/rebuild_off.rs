//! Off-mode (`not(feature = "desktop_rebuild")`) durable job stubs.

use super::{AttemptLease, JobKind, JobRecord, Outcome, Payload, TransactionDecision};
use anyhow::{Result, anyhow, ensure};
use rusqlite::Transaction;
use std::ops::ControlFlow;

pub(super) const PRUNE_HOLD: &str = "";

pub(super) type ReservedSource = ();

#[derive(Default)]
pub(super) struct ClaimLoopState(std::marker::PhantomData<()>);

pub(super) struct ClaimContext;

impl ClaimContext {
    pub(super) fn accepts_kind(&self, _kind: JobKind) -> bool {
        true
    }

    pub(super) fn accepts_job(&self, _id: &str) -> bool {
        true
    }

    pub(super) fn awaits_owner_input(
        &self,
        _tx: &Transaction<'_>,
        _job: &JobRecord,
    ) -> Result<bool> {
        Ok(false)
    }

    pub(super) fn check_claim_authority(
        &self,
        _tx: &Transaction<'_>,
        _job: &mut JobRecord,
        _state: &mut ClaimLoopState,
    ) -> Result<ControlFlow<Option<TransactionDecision>, ()>> {
        Ok(ControlFlow::Continue(()))
    }

    pub(super) fn reserve_source(
        &self,
        _tx: &Transaction<'_>,
        _job: &mut JobRecord,
    ) -> Result<ControlFlow<Option<TransactionDecision>, ReservedSource>> {
        Ok(ControlFlow::Continue(()))
    }

    pub(super) fn finish_claim(
        &self,
        _tx: &Transaction<'_>,
        job: JobRecord,
        lease: AttemptLease,
        _reserved: ReservedSource,
        _state: &ClaimLoopState,
    ) -> Result<TransactionDecision> {
        Ok(TransactionDecision::Outcome(Outcome::Claimed(Some((
            job, lease,
        )))))
    }

    pub(super) fn finish_unclaimed(
        &self,
        _tx: &Transaction<'_>,
        _state: &ClaimLoopState,
    ) -> Result<TransactionDecision> {
        Ok(TransactionDecision::Outcome(Outcome::Claimed(None)))
    }
}

pub(super) fn halt_sync_on_recovery(
    _tx: &Transaction<'_>,
    job: JobRecord,
    _detail: Option<&'static str>,
) -> Result<Option<JobRecord>> {
    Ok(Some(job))
}

pub(super) fn after_attempt_recovered(
    _tx: &Transaction<'_>,
    _job: &JobRecord,
    _restart: bool,
) -> Result<()> {
    Ok(())
}

pub(super) fn settle_ended_uploads(_tx: &Transaction<'_>) -> Result<()> {
    Ok(())
}

pub(super) fn claimed_source_id(payload: &Payload, source_id: Option<i64>) -> Result<i64> {
    match payload {
        Payload::ImportScan { project_id } | Payload::ExtractSourceDocs { project_id } => {
            ensure!(
                source_id.is_none(),
                "Individual Source attempt uses its stored Source"
            );
            Ok(i64::try_from(*project_id)?)
        }
        Payload::Sync { project_ids } => {
            let id = source_id.ok_or_else(|| anyhow!("Sync attempt requires Source"))?;
            if let Some(ids) = project_ids {
                ensure!(
                    u64::try_from(id).is_ok_and(|id| ids.contains(&id)),
                    "Source outside Sync scope"
                );
            }
            Ok(id)
        }
        Payload::CheckSourceUpdates {} => {
            source_id.ok_or_else(|| anyhow!("Wildcard Source attempt requires Source"))
        }
        _ => Err(anyhow!("Attempt is not Source work")),
    }
}

pub(super) fn retained_authority_resource(
    _tx: &Transaction<'_>,
    _job: &JobRecord,
) -> Option<String> {
    None
}

pub(super) fn is_supplied_source_import(_payload: &Payload) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::super::{GroupBy, PrinterStartRequest, encode, now};
    use super::*;
    use rusqlite::Connection;

    fn assert_job_eq(actual: &JobRecord, expected: &JobRecord) {
        assert_eq!(encode(actual).unwrap(), encode(expected).unwrap());
        assert_eq!(actual.fence, expected.fence);
        assert_eq!(actual.worker, expected.worker);
    }

    fn sample_job(kind: JobKind, payload: Payload) -> JobRecord {
        JobRecord {
            job_id: "off-mode-claim-stub".into(),
            tenant: "default".into(),
            kind,
            payload_version: 1,
            payload,
            state: super::super::PersistentState::Queued,
            state_version: 1,
            attempt: 0,
            generation: 0,
            lease_until: None,
            created_at: now(),
            updated_at: now(),
            finished_at: None,
            cancel_requested: false,
            progress: None,
            effects: vec![],
            result: None,
            recovery: None,
            fence: None,
            worker: None,
        }
    }

    fn setup_db() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(include_str!("schema.sql"))
            .unwrap();
        connection
    }

    fn assert_no_job_rows(connection: &Connection) {
        for table in [
            "durable_jobs",
            "durable_job_history",
            "durable_job_keys",
            "durable_job_reconciliations",
        ] {
            let count: i64 = connection
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(count, 0, "unexpected row in {table}");
        }
    }

    #[test]
    fn off_mode_claim_context_methods_are_permissive_no_ops() {
        let mut connection = setup_db();
        let changes_before = connection.total_changes();
        let tx = connection.transaction().unwrap();

        let context = ClaimContext;
        for kind in JobKind::ALL {
            assert!(context.accepts_kind(kind), "{kind:?}");
        }
        assert!(context.accepts_job(""));
        assert!(context.accepts_job("any-job-id"));

        let mut job = sample_job(JobKind::CheckSourceUpdates, Payload::CheckSourceUpdates {});
        let original = job.clone();
        let mut state = ClaimLoopState::default();

        assert!(!context.awaits_owner_input(&tx, &job).unwrap());
        assert!(matches!(
            context
                .check_claim_authority(&tx, &mut job, &mut state)
                .unwrap(),
            ControlFlow::Continue(())
        ));
        assert_job_eq(&job, &original);

        assert!(matches!(
            context.reserve_source(&tx, &mut job).unwrap(),
            ControlFlow::Continue(())
        ));
        assert_job_eq(&job, &original);

        let lease = AttemptLease {
            job_id: job.job_id.clone(),
            tenant: job.tenant.clone(),
            generation: 1,
            version: 2,
            fence: "fence-1".into(),
            worker: "worker-1".into(),
        };
        let decision = context
            .finish_claim(&tx, job.clone(), lease.clone(), (), &state)
            .unwrap();
        match decision {
            TransactionDecision::Outcome(Outcome::Claimed(Some((claimed_job, claimed_lease)))) => {
                assert_job_eq(&claimed_job, &job);
                assert_eq!(claimed_lease.job_id(), lease.job_id());
                assert_eq!(claimed_lease.tenant, lease.tenant);
                assert_eq!(claimed_lease.generation, lease.generation);
                assert_eq!(claimed_lease.version, lease.version);
                assert_eq!(claimed_lease.fence, lease.fence);
                assert_eq!(claimed_lease.worker, lease.worker);
            }
            _ => panic!("expected Outcome::Claimed(Some(..))"),
        }

        let unclaimed = context.finish_unclaimed(&tx, &state).unwrap();
        assert!(matches!(
            unclaimed,
            TransactionDecision::Outcome(Outcome::Claimed(None))
        ));

        tx.commit().unwrap();
        assert_eq!(connection.total_changes(), changes_before);
        assert_no_job_rows(&connection);
    }

    #[test]
    fn off_mode_claimed_source_id_covers_all_payload_variants_and_errors() {
        assert_eq!(
            claimed_source_id(&Payload::ImportScan { project_id: 7 }, None).unwrap(),
            7
        );
        assert_eq!(
            claimed_source_id(&Payload::ImportScan { project_id: 7 }, Some(7))
                .unwrap_err()
                .to_string(),
            "Individual Source attempt uses its stored Source"
        );
        assert!(
            claimed_source_id(
                &Payload::ImportScan {
                    project_id: u64::MAX
                },
                None
            )
            .is_err()
        );

        assert_eq!(
            claimed_source_id(&Payload::ExtractSourceDocs { project_id: 9 }, None).unwrap(),
            9
        );
        assert_eq!(
            claimed_source_id(&Payload::ExtractSourceDocs { project_id: 9 }, Some(9))
                .unwrap_err()
                .to_string(),
            "Individual Source attempt uses its stored Source"
        );
        assert!(
            claimed_source_id(
                &Payload::ExtractSourceDocs {
                    project_id: u64::MAX
                },
                None
            )
            .is_err()
        );

        assert_eq!(
            claimed_source_id(&Payload::Sync { project_ids: None }, Some(42)).unwrap(),
            42
        );
        assert_eq!(
            claimed_source_id(&Payload::Sync { project_ids: None }, None)
                .unwrap_err()
                .to_string(),
            "Sync attempt requires Source"
        );

        let scoped = Payload::Sync {
            project_ids: Some(vec![3, 5]),
        };
        assert_eq!(claimed_source_id(&scoped, Some(5)).unwrap(), 5);
        assert_eq!(
            claimed_source_id(&scoped, Some(4)).unwrap_err().to_string(),
            "Source outside Sync scope"
        );
        assert_eq!(
            claimed_source_id(&scoped, Some(-1))
                .unwrap_err()
                .to_string(),
            "Source outside Sync scope"
        );
        assert_eq!(
            claimed_source_id(&scoped, None).unwrap_err().to_string(),
            "Sync attempt requires Source"
        );

        assert_eq!(
            claimed_source_id(&Payload::CheckSourceUpdates {}, Some(11)).unwrap(),
            11
        );
        assert_eq!(
            claimed_source_id(&Payload::CheckSourceUpdates {}, None)
                .unwrap_err()
                .to_string(),
            "Wildcard Source attempt requires Source"
        );

        let non_source_payloads = [
            Payload::ExportStlPack {
                profile_id: 1,
                missing_only: false,
                group_by: GroupBy::ColorDir,
                unit_tokens: vec![],
                filename_grouping: None,
            },
            Payload::ExportChecklistHtml { profile_id: 1 },
            Payload::ExportKitBundle {
                profile_id: 1,
                include_print_progress: false,
            },
            Payload::ExportAcceptedPlate3mf {
                profile_id: 1,
                expected_plate_revision_id: 2,
            },
            Payload::ExportDirect3mf {
                profile_id: 1,
                tokens: vec![],
            },
            Payload::PrinterUpload {
                printer_id: "p1".into(),
                artifact_path: "a.gcode".into(),
                filename: "a.gcode".into(),
                start: false,
                profile_id: None,
                host_name: None,
                checkoff_units: vec![],
                unlabeled_names: vec![],
            },
            Payload::PrinterStart(PrinterStartRequest::new("upload-1")),
        ];
        for payload in non_source_payloads {
            for source_id in [None, Some(1)] {
                assert_eq!(
                    claimed_source_id(&payload, source_id)
                        .unwrap_err()
                        .to_string(),
                    "Attempt is not Source work"
                );
            }
        }
    }

    #[test]
    fn off_mode_retained_authority_resource_and_supplied_source_import_are_no_ops() {
        let mut connection = setup_db();
        let changes_before = connection.total_changes();
        let tx = connection.transaction().unwrap();

        let mut sync_job = sample_job(
            JobKind::Sync,
            Payload::Sync {
                project_ids: Some(vec![1, 2]),
            },
        );
        sync_job.state = super::super::PersistentState::ReconciliationRequired;
        sync_job.generation = 2;

        assert_eq!(retained_authority_resource(&tx, &sync_job), None);
        tx.commit().unwrap();
        assert_eq!(connection.total_changes(), changes_before);
        assert_no_job_rows(&connection);

        let payloads = [
            Payload::Sync { project_ids: None },
            Payload::ImportScan { project_id: 1 },
            Payload::ExtractSourceDocs { project_id: 1 },
            Payload::CheckSourceUpdates {},
            Payload::ExportChecklistHtml { profile_id: 1 },
            Payload::PrinterStart(PrinterStartRequest::new("upload-1")),
        ];
        for payload in payloads {
            assert!(!is_supplied_source_import(&payload));
        }
    }
}
