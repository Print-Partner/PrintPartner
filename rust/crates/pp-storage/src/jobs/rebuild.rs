//! `desktop_rebuild`-only durable job helpers for printer uploads, job
//! subscription collection, and recovery/prune integration.

use super::{
    EffectOperation, JobFailure, JobKind, JobRecord, JobSubscriptions, Payload, PersistentState,
    PrinterUploadResult, now, owned, proven_primary_printer_receipt, reserved_resources,
    resources_overlap, save, subscriptions,
};
use anyhow::{Result, anyhow, ensure};
use rusqlite::{Transaction, params};

pub(super) const PRUNE_HOLD: &str = crate::source_sync::PRUNE_HOLD;

pub(super) fn halt_sync_on_recovery(
    tx: &Transaction<'_>,
    job: JobRecord,
    detail: Option<&'static str>,
) -> Result<Option<JobRecord>> {
    if job.kind == JobKind::Sync {
        let halt = if job.state == PersistentState::Cancelled {
            Some(("cancelled", "Sync was cancelled"))
        } else {
            detail.map(|detail| ("fatal", detail))
        };
        if let Some((code, detail)) = halt {
            crate::source_sync::halt_job(tx, job, code, detail)?;
            return Ok(None);
        }
    }
    Ok(Some(job))
}

pub(super) fn after_attempt_recovered(
    tx: &Transaction<'_>,
    job: &JobRecord,
    restart: bool,
) -> Result<()> {
    if restart && job.kind == JobKind::PrinterUpload {
        crate::send_queue::interrupted(tx, job)?;
    }
    // A printer upload whose worker lost its lease before any effect never
    // runs again on its own: only Send now sends it (startup does the same
    // in `send_queue`).
    if !restart && job.kind == JobKind::PrinterUpload && job.state == PersistentState::Queued {
        release_printer_upload(
            tx,
            &job.tenant,
            "open",
            &job.job_id,
            crate::send_queue::NOT_ADMITTED_ERROR,
            "attempt_recovered",
        )?;
    }
    Ok(())
}

pub(super) fn settle_ended_uploads(tx: &Transaction<'_>) -> Result<()> {
    crate::uploads::settle_ended(tx)
}

/// Fails the printer upload `job_id` when it is queued or its outcome is
/// unknown, so it never runs and no longer reserves its printer, and returns
/// whether it did. The send queue calls this when the user removes the item
/// the upload was dispatched for (`subject` names the user), and at open for
/// an upload that never started. An unknown outcome is closed as
/// [`close_unresolved_upload`] records it. Any other job, or an id with no
/// Rust job (a send Node started), is left alone.
pub(crate) fn release_printer_upload(
    tx: &Transaction<'_>,
    tenant: &str,
    subject: &str,
    job_id: &str,
    reason: &str,
    event: &str,
) -> Result<bool> {
    let stored: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM durable_jobs WHERE id=?1 AND tenant=?2 AND kind=?3 AND state IN ('queued','reconciliation_required'))",
        params![job_id, tenant, JobKind::PrinterUpload.name()],
        |row| row.get(0),
    )?;
    if !stored {
        return Ok(false);
    }
    let job = owned(tx, job_id, tenant)?;
    close_unresolved_upload(tx, job, subject, UploadAnswer::Removed, reason, event)?;
    Ok(true)
}

/// The state of the tenant's printer upload `job_id`, or `None` when no Rust
/// job has that id (a send Node started).
pub(crate) fn printer_upload_state(
    tx: &Transaction<'_>,
    tenant: &str,
    job_id: &str,
) -> Result<Option<PersistentState>> {
    let stored: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM durable_jobs WHERE id=?1 AND tenant=?2 AND kind=?3)",
        params![job_id, tenant, JobKind::PrinterUpload.name()],
        |row| row.get(0),
    )?;
    if !stored {
        return Ok(None);
    }
    Ok(Some(owned(tx, job_id, tenant)?.state))
}

/// Records the user's answer for a printer upload awaiting reconciliation:
/// it printed (succeeded) or it did not (failed). Nothing is resent.
pub(crate) fn reconcile_printer_upload(
    tx: &Transaction<'_>,
    tenant: &str,
    subject: &str,
    job_id: &str,
    printed: bool,
) -> Result<()> {
    let job = owned(tx, job_id, tenant)?;
    ensure!(
        job.kind == JobKind::PrinterUpload && job.state == PersistentState::ReconciliationRequired,
        "Printer upload is not awaiting reconciliation"
    );
    let (answer, recovery) = if printed {
        (
            UploadAnswer::Printed,
            "You reconciled this send: it printed",
        )
    } else {
        (
            UploadAnswer::NotPrinted,
            "You reconciled this send: it did not print",
        )
    };
    close_unresolved_upload(
        tx,
        job,
        subject,
        answer,
        recovery,
        &format!("reconciled:{}", answer.decision()),
    )
}

/// How the user closed an unresolved printer upload.
#[derive(Clone, Copy, PartialEq, Eq)]
enum UploadAnswer {
    Printed,
    NotPrinted,
    Removed,
}

impl UploadAnswer {
    /// The decision stored in the reconciliation history.
    fn decision(self) -> &'static str {
        match self {
            Self::Printed => "UserPrinted",
            Self::NotPrinted => "UserDidNotPrint",
            Self::Removed => "UserRemoved",
        }
    }
}

/// Ends a queued or unresolved printer upload as succeeded (`printed`) or
/// failed, so it stops reserving its printer. For an unresolved one the
/// decision goes into the reconciliation history against the last effect. A
/// receipt kept from an attempt whose authority was refused is confirmed when
/// it printed; otherwise it is moved into that history record, since a
/// finished job cannot hold an unconfirmed receipt.
fn close_unresolved_upload(
    tx: &Transaction<'_>,
    mut job: JobRecord,
    subject: &str,
    answer: UploadAnswer,
    recovery: &str,
    event: &str,
) -> Result<()> {
    let printed = answer == UploadAnswer::Printed;
    if job.state == PersistentState::ReconciliationRequired {
        let mut observed = None;
        for effect in &mut job.effects {
            if effect.confirmed || effect.no_effect || effect.receipt.is_none() {
                continue;
            }
            if printed {
                effect.confirmed = true;
                observed.clone_from(&effect.receipt);
            } else {
                observed = effect.receipt.take();
            }
        }
        let effect = job
            .effects
            .last()
            .ok_or_else(|| anyhow!("Reconciliation effect required"))?;
        tx.execute(
            "INSERT INTO durable_job_reconciliations(job_id,version,subject,generation,effect_hash,basis_hash,target,decision,receipt,at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            params![
                job.job_id,
                job.state_version + 1,
                subject,
                job.generation,
                effect.intent.content_hash,
                effect.intent.basis_hash,
                effect.intent.target,
                answer.decision(),
                serde_json::to_string(&observed)?,
                now()
            ],
        )?;
    }
    // A success needs the printer's receipt, as the generic reconciliation
    // requires. "It printed" with none is the user's word alone: the job
    // fails with that stated, and only the queue item shows it printed.
    let proven = printed
        .then(|| proven_primary_printer_receipt(&job).cloned())
        .flatten();
    let uploaded = job.effects.iter().any(|effect| {
        effect.intent.operation == EffectOperation::PrinterUpload && effect.confirmed
    });
    job.recovery = Some(match (printed && proven.is_none(), uploaded) {
        (true, true) => PRINTED_WITHOUT_START_RECEIPT.into(),
        (true, false) => PRINTED_WITHOUT_RECEIPT.into(),
        (false, _) => recovery.into(),
    });
    job.state = if proven.is_some() {
        PersistentState::Succeeded
    } else {
        PersistentState::Failed
    };
    if proven.is_some() {
        job.result = proven;
    }
    save(tx, &mut job, event)
}

/// A worker's failure reason as the job keeps it: at most 500 characters.
pub(crate) fn bounded_reason(reason: &str) -> String {
    let reason = reason.trim();
    match reason.char_indices().nth(500) {
        Some((end, _)) => reason[..end].to_owned(),
        None if reason.is_empty() => "Upload failed".into(),
        None => reason.to_owned(),
    }
}

/// Node's `createPrinterCheckoffLink` after a successful printer upload: a
/// Build-bound send gets a watching Checkoff link in the job's transaction,
/// and the public result names it.
pub(super) fn link_printer_upload(
    tx: &Transaction<'_>,
    job: &JobRecord,
    result: &mut PrinterUploadResult,
) -> Result<()> {
    let Payload::PrinterUpload {
        profile_id: Some(profile_id),
        checkoff_units,
        unlabeled_names,
        ..
    } = &job.payload
    else {
        return Ok(());
    };
    let link = crate::checkoff_progress::link_upload(
        tx,
        &job.tenant,
        &serde_json::json!({
            "profile_id": profile_id,
            "integration_id": result.integration_id,
            "printer_id": result.printer_id,
            "host_name": result.host_name,
            "filename": result.filename,
            "remote_path": result.remote_path,
            "upload_job_id": job.job_id,
            "units": checkoff_units,
            "unlabeled_names": unlabeled_names,
            "started": result.started,
        }),
    )?;
    if let Some(id) = link {
        result.checkoff_units = checkoff_units.len() as u64;
        if let Some(grams) = result.filament_estimate_g
            && result.checkoff_units > 0
        {
            crate::print_grams::record_estimate(
                tx,
                &job.tenant,
                &id,
                grams,
                result.checkoff_units,
                result.filament_grams_per_mm,
            )?;
        }
        result.checkoff_link_id = Some(id);
    }
    Ok(())
}

const PRINTED_WITHOUT_RECEIPT: &str = "You reconciled this send: it printed. The printer never confirmed the upload, so this job keeps no result.";
const PRINTED_WITHOUT_START_RECEIPT: &str = "You reconciled this send: it printed. The printer confirmed the upload but never confirmed the start, so this job keeps no result.";

/// True when a queued, running or unresolved job holds `printer_id`.
pub(crate) fn printer_reserved(
    tx: &Transaction<'_>,
    tenant: &str,
    printer_id: &str,
) -> Result<bool> {
    let resource = format!("printer:{printer_id}");
    Ok(reserved_resources(tx, tenant, true)?
        .iter()
        .any(|reserved| resources_overlap(&resource, reserved)))
}

/// Collects the job changes another family's transaction makes, so they
/// publish like a job command's once that transaction commits.
pub(crate) fn begin_job_collection() {
    subscriptions::begin_collection();
}

/// Marks the collected changes as committed, for a transaction that commits
/// and then returns an error.
pub(crate) fn job_collection_committed() {
    subscriptions::mark_committed();
}

/// Publishes the collected changes when the transaction committed. A commit
/// with an unknown outcome stops every stream, as a job command's does.
pub(crate) fn end_job_collection(
    subscriptions: &JobSubscriptions,
    committed: bool,
    error: Option<&anyhow::Error>,
) {
    if committed {
        subscriptions::mark_committed();
    }
    // Empty unless the transaction committed.
    subscriptions.publish(subscriptions::finish_collection());
    if !committed
        && error
            .is_some_and(|error| matches!(error.downcast_ref(), Some(JobFailure::CommitUnknown)))
    {
        subscriptions.stop();
    }
}
