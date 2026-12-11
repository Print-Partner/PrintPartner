//! Durable job helpers for printer uploads, job subscription collection, and
//! recovery/prune integration.

use super::{
    AttemptLease, AuthorityDisposition, AuthorityRefusalPhase, AuthorityRefusalReason,
    ClaimedAttempt, CommittedRefusal, EffectOperation, JobFailure, JobKind, JobRecord,
    JobSubscriptions, Outcome, Payload, PersistentState, PrinterUploadResult, SettingsClient,
    TransactionDecision, auth, fail_source_unavailable, now, owned, proven_primary_printer_receipt,
    prune, record_refusal, refusal_reason, reserved_resources, resources_overlap, save,
    subscriptions,
};
use crate::auth::AuthPolicy;
use anyhow::{Result, anyhow, ensure};
use rusqlite::{Transaction, params};
use std::ops::ControlFlow;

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

pub(super) struct SourceReservation {
    token: u64,
    tenant: String,
    id: i64,
    client: SettingsClient,
}

pub(super) type ReservedSource = Option<SourceReservation>;

pub(super) struct ClaimPlan {
    job: JobRecord,
    lease: AttemptLease,
    source: ReservedSource,
}

impl ClaimPlan {
    pub(super) fn into_claimed(self, state: &mut crate::catalog::State) -> Result<ClaimedAttempt> {
        let source_work = self
            .source
            .map(|source| -> Result<_> {
                state.activate(source.token, source.tenant, source.id);
                let proof = state.proof(source.token)?;
                Ok(crate::catalog::lease(source.client, proof))
            })
            .transpose()?;
        Ok(ClaimedAttempt {
            job: self.job,
            lease: self.lease,
            source_work,
        })
    }
}

enum SourceBinding {
    None,
    Individual(i64),
    Wildcard,
}

/// Sync reserves each target's Source when it claims the target.
fn source_binding(payload: &Payload) -> Result<SourceBinding> {
    Ok(match payload {
        Payload::ImportScan { project_id }
        | Payload::ExtractSourceDocs { project_id }
        | Payload::SuppliedSourceImport { project_id, .. } => {
            SourceBinding::Individual(i64::try_from(*project_id)?)
        }
        Payload::CheckSourceUpdates {} => SourceBinding::Wildcard,
        _ => SourceBinding::None,
    })
}

pub(super) struct ClaimFilter<'a> {
    pub(super) job_id: Option<&'a str>,
    pub(super) kind: Option<JobKind>,
}

#[derive(Default)]
pub(super) struct ClaimLoopState {
    refused: bool,
}

pub(super) struct ClaimContext<'a> {
    pub(super) filter: ClaimFilter<'a>,
    pub(super) policy: Option<AuthPolicy>,
    pub(super) catalog_state: &'a crate::catalog::State,
    pub(super) storage: SettingsClient,
}

impl ClaimContext<'_> {
    pub(super) fn accepts_kind(&self, kind: JobKind) -> bool {
        self.filter.kind.is_none_or(|requested| requested == kind)
    }

    pub(super) fn accepts_job(&self, id: &str) -> bool {
        self.filter.job_id.is_none_or(|target| target == id)
    }

    pub(super) fn awaits_owner_input(&self, tx: &Transaction<'_>, job: &JobRecord) -> Result<bool> {
        Ok(self.filter.job_id.is_none() && crate::uploads::awaits_owner_input(tx, job)?)
    }

    pub(super) fn check_claim_authority(
        &self,
        tx: &Transaction<'_>,
        job: &mut JobRecord,
        state: &mut ClaimLoopState,
    ) -> Result<ControlFlow<Option<TransactionDecision>, ()>> {
        let refusal = match job.authority_disposition {
            AuthorityDisposition::PhysicalOwner => None,
            AuthorityDisposition::LegacyMissing => Some(AuthorityRefusalReason::MissingOriginal),
            AuthorityDisposition::Original => {
                let Some(policy) = self.policy else {
                    if state.refused {
                        prune(tx, 1000, 10000)?;
                    }
                    return Ok(ControlFlow::Break(Some(
                        TransactionDecision::ErrorAfterCommit(
                            auth::AuthorityFailure::PolicyRequired.into(),
                        ),
                    )));
                };
                refusal_reason(tx, job, policy)?
            }
        };
        if let Some(reason) = refusal {
            if self.filter.job_id.is_some() {
                crate::uploads::record_targeted_authority_refusal(tx, job)?;
            } else if job.kind == JobKind::SuppliedSourceImport {
                crate::uploads::record_recovered_authority_refusal(tx, job)?;
            }
            let phase = if self.filter.job_id.is_some() {
                AuthorityRefusalPhase::TargetedClaim
            } else {
                AuthorityRefusalPhase::Claim
            };
            if job.kind == JobKind::Sync && crate::source_sync::has_batch(tx, &job.job_id)? {
                *job =
                    crate::source_sync::refuse_authority(tx, job.clone(), reason.failure().into())?
                        .job;
            } else {
                record_refusal(tx, job, reason, phase, None)?;
            }
            if self.filter.job_id.is_some() {
                return Ok(ControlFlow::Break(Some(TransactionDecision::Refused(
                    CommittedRefusal {
                        job: job.clone(),
                        failure: reason.failure(),
                    },
                ))));
            }
            state.refused |= job.state.terminal();
            return Ok(ControlFlow::Break(None));
        }
        Ok(ControlFlow::Continue(()))
    }

    pub(super) fn reserve_source(
        &self,
        tx: &Transaction<'_>,
        job: &mut JobRecord,
    ) -> Result<ControlFlow<Option<TransactionDecision>, ReservedSource>> {
        let source = match source_binding(&job.payload)? {
            SourceBinding::Individual(id) => {
                if crate::catalog::get(tx, &job.tenant, id)?.is_none() {
                    fail_source_unavailable(tx, job)?;
                    return Ok(ControlFlow::Break(None));
                }
                if self.catalog_state.source_busy(&job.tenant, id) {
                    if self.filter.job_id.is_some() {
                        return Ok(ControlFlow::Break(Some(
                            TransactionDecision::ErrorAfterCommit(anyhow!(
                                crate::catalog::SourceBusy
                            )),
                        )));
                    }
                    return Ok(ControlFlow::Break(None));
                }
                Some(SourceReservation {
                    token: self.catalog_state.next_token()?,
                    tenant: job.tenant.clone(),
                    id,
                    client: self.storage.clone(),
                })
            }
            SourceBinding::None | SourceBinding::Wildcard => None,
        };
        Ok(ControlFlow::Continue(source))
    }

    pub(super) fn finish_claim(
        &self,
        tx: &Transaction<'_>,
        job: JobRecord,
        lease: AttemptLease,
        source: ReservedSource,
        state: &ClaimLoopState,
    ) -> Result<TransactionDecision> {
        if state.refused {
            prune(tx, 1000, 10000)?;
        }
        Ok(TransactionDecision::Claimed(ClaimPlan {
            job,
            lease,
            source,
        }))
    }

    pub(super) fn finish_unclaimed(
        &self,
        tx: &Transaction<'_>,
        state: &ClaimLoopState,
    ) -> Result<TransactionDecision> {
        if state.refused {
            prune(tx, 1000, 10000)?;
        }
        Ok(TransactionDecision::Outcome(Outcome::Claimed(None)))
    }
}

pub(super) fn claimed_source_id(payload: &Payload, source_id: Option<i64>) -> Result<i64> {
    match source_binding(payload)? {
        SourceBinding::Individual(id) => {
            ensure!(
                source_id.is_none(),
                "Individual Source attempt uses its stored Source"
            );
            Ok(id)
        }
        SourceBinding::Wildcard => {
            source_id.ok_or_else(|| anyhow!("Wildcard Source attempt requires Source"))
        }
        SourceBinding::None => Err(anyhow!("Attempt is not Source work")),
    }
}

pub(super) fn retained_authority_resource(tx: &Transaction<'_>, job: &JobRecord) -> Option<String> {
    if job.kind == JobKind::Sync
        && job.state == PersistentState::ReconciliationRequired
        && job.effects.is_empty()
        && job.authority_refusal.as_ref().is_some_and(|refusal| {
            refusal.phase == AuthorityRefusalPhase::SourceWriter
                && refusal.generation == job.generation - 1
        })
        && let Ok(retained) = crate::source_sync::retained_authority_resource(tx, job)
    {
        Some(retained)
    } else {
        None
    }
}

pub(super) fn is_supplied_source_import(payload: &Payload) -> bool {
    matches!(payload, Payload::SuppliedSourceImport { .. })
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
            "estimated_duration_seconds": result.estimated_duration_seconds,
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
                result.estimated_duration_seconds,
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
