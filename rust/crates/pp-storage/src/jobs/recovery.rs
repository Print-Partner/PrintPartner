//! Durable job restart recovery, quarantine, and retention pruning.

use super::{
    DocumentDiagnostics, JobFailure, JobRecord, PersistentState, decode_row, now, rebuild, save,
};
use anyhow::Result;
use rusqlite::{Connection, Transaction, TransactionBehavior, params};

fn quarantine(tx: &Transaction<'_>, id: &str) -> Result<()> {
    // Preserve the original document and resource; only the attempt index changes.
    let changed = tx.execute(
        "UPDATE durable_jobs SET state='quarantined',lease_until=NULL,version=version+1,updated=?2 WHERE id=?1 AND state!='quarantined'",
        params![id, now()],
    )?;
    if changed != 0 {
        tx.execute(
            "INSERT INTO durable_job_history(job_id,version,at,state,event)
             SELECT id,version,updated,state,CASE WHEN resource='' THEN 'document_quarantined' ELSE 'document_quarantined_resource_uncertain' END FROM durable_jobs WHERE id=?1",
            [id],
        )?;
    }
    Ok(())
}

/// The state an interrupted attempt recovers to, and the recovery detail.
/// A recorded effect always needs reconciliation and is never re-queued;
/// the job kind's [`super::RecoveryPolicy`] names why.
pub(super) fn recovery_decision(job: &JobRecord) -> (PersistentState, Option<&'static str>) {
    let owner_cleanup = job.awaits_owner_cleanup();
    let never_resend = job.kind.recovery_policy() == super::RecoveryPolicy::NeverResendAfterEffect;
    if job.effects.iter().any(|effect| !effect.confirmed) {
        let detail = if never_resend {
            "The send may have reached the printer; it is never resent automatically. Inspect and reconcile"
        } else {
            "Inspect effect receipts and reconcile explicitly"
        };
        (PersistentState::ReconciliationRequired, Some(detail))
    } else if !job.effects.is_empty() {
        let detail = if never_resend {
            "The printer accepted the send; it is never resent automatically. Reconcile to finish"
        } else {
            "Resume from confirmed receipts requires handler reconciliation"
        };
        (PersistentState::ReconciliationRequired, Some(detail))
    } else if job.cancel_requested && !owner_cleanup {
        (PersistentState::Cancelled, None)
    } else if job.attempt >= 100 && !owner_cleanup {
        (PersistentState::Failed, Some("Attempt limit reached"))
    } else {
        (PersistentState::Queued, None)
    }
}

/// `restart` is true at startup and false for a lease that expired while
/// this process kept running.
fn recover_attempt(tx: &Transaction<'_>, mut job: JobRecord, restart: bool) -> Result<()> {
    let (state, detail) = recovery_decision(&job);
    job.state = state;
    let Some(mut job) = rebuild::halt_sync_on_recovery(tx, job, detail)? else {
        return Ok(());
    };
    job.generation += 1;
    job.fence = None;
    job.worker = None;
    job.lease_until = None;
    if let Some(detail) = detail {
        job.recovery = Some(detail.into());
    }
    save(tx, &mut job, "attempt_recovered")?;
    rebuild::after_attempt_recovered(tx, &job, restart)?;
    Ok(())
}

pub(super) fn recover_in(tx: &Transaction<'_>, all: bool) -> Result<()> {
    let mut diagnostics = DocumentDiagnostics::default();
    let rows = tx
        .prepare("SELECT id,lease_until,state FROM durable_jobs WHERE state IN ('running','effect_admitted') OR (?1 AND state!='quarantined')")?
        .query_map([all], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<i64>>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, lease_until, state) in rows {
        let document: String = tx.query_row(
            "SELECT document FROM durable_jobs WHERE id=?1",
            [&id],
            |row| row.get(0),
        )?;
        let Some(job) = decode_row(&id, &document, &mut diagnostics) else {
            quarantine(tx, &id)?;
            continue;
        };
        if !matches!(state.as_str(), "running" | "effect_admitted") {
            continue;
        }
        if !all && !lease_until.is_some_and(|until| until <= now()) {
            continue;
        }
        if let Err(error) = recover_attempt(tx, job, all) {
            if !matches!(
                error.downcast_ref::<JobFailure>(),
                Some(JobFailure::JobDocTooLarge { .. })
            ) {
                return Err(error);
            }
            diagnostics.record(&id, &error);
            quarantine(tx, &id)?;
        }
    }
    Ok(())
}

pub(crate) fn recover(connection: &mut Connection) -> Result<()> {
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    recover_in(&tx, true)?;
    rebuild::settle_ended_uploads(&tx)?;
    tx.commit()?;
    Ok(())
}

pub(super) fn prune(tx: &Transaction<'_>, per_tenant: usize, global: usize) -> Result<usize> {
    let held = rebuild::PRUNE_HOLD;
    let mut statement = tx.prepare(&format!(
        "WITH ranked AS (
            SELECT id,document,updated,rowid AS sequence,
                   ROW_NUMBER() OVER(PARTITION BY tenant ORDER BY updated DESC,rowid DESC) AS local_rank
            FROM durable_jobs WHERE state IN ('uploaded_only','succeeded','failed','cancelled'){held}
         )
         SELECT id,document FROM ranked
         WHERE updated<=?3 OR local_rank>?1 OR id NOT IN (
             SELECT id FROM ranked WHERE local_rank<=?1 AND updated>?3
             ORDER BY updated DESC,sequence DESC LIMIT ?2
         )"
    ))?;
    let removed = statement
        .query_map(
            params![per_tenant as i64, global as i64, now() - 86400],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, document) in &removed {
        tx.execute(
            "UPDATE durable_job_keys SET archived_document=?2 WHERE job_id=?1",
            params![id, document],
        )?;
        tx.execute("DELETE FROM durable_jobs WHERE id=?1", [id])?;
    }
    Ok(removed.len())
}

#[cfg(all(test, not(feature = "desktop_rebuild")))]
mod off_mode_tests {
    use super::super::{JobKind, JobRecord, Payload, PersistentState, now, rebuild};
    use rusqlite::Connection;

    #[test]
    fn off_mode_rebuild_stubs_are_no_ops_with_zero_db_side_effects() {
        assert_eq!(rebuild::PRUNE_HOLD, "");

        let mut connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(include_str!("schema.sql"))
            .unwrap();
        let changes_before = connection.total_changes();

        let tx = connection.transaction().unwrap();
        let job = JobRecord {
            job_id: "off-mode-stub".into(),
            tenant: "default".into(),
            kind: JobKind::Sync,
            payload_version: 1,
            payload: Payload::CheckSourceUpdates {},
            state: PersistentState::Running,
            state_version: 3,
            attempt: 1,
            generation: 1,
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
        };

        let returned = rebuild::halt_sync_on_recovery(&tx, job.clone(), Some("detail"))
            .unwrap()
            .expect("off-mode stub returns job untouched");
        assert_eq!(returned.job_id, job.job_id);
        assert_eq!(returned.state, job.state);
        assert_eq!(returned.state_version, job.state_version);
        assert_eq!(returned.recovery, job.recovery);

        rebuild::after_attempt_recovered(&tx, &returned, true).unwrap();
        rebuild::after_attempt_recovered(&tx, &returned, false).unwrap();
        rebuild::settle_ended_uploads(&tx).unwrap();
        tx.commit().unwrap();

        assert_eq!(connection.total_changes(), changes_before);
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
}
