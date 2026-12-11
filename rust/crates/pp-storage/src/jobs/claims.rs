//! Durable job claiming, lease checks, and resource reservation tracking.

use super::{
    AttemptLease, CancelHold, DocumentDiagnostics, EffectOperation, EffectOutcome, JobRecord,
    Outcome, Payload, PersistentState, ResultArtifact, TransactionDecision, WorkerAdmission,
    decode_row, lease_expiry, now, owned, random, rebuild, recover_in, save,
};
use anyhow::{Result, ensure};
use rusqlite::{OptionalExtension, Transaction, params};
use std::ops::ControlFlow;

pub(super) fn claim(
    tx: &Transaction<'_>,
    worker: &str,
    admission: &WorkerAdmission,
    context: rebuild::ClaimContext,
) -> Result<TransactionDecision> {
    let mut diagnostics = DocumentDiagnostics::default();
    recover_in(tx, false)?;
    let active: i64 = tx.query_row(
        "SELECT COUNT(*) FROM durable_jobs WHERE state IN ('running','effect_admitted')",
        [],
        |r| r.get(0),
    )?;
    if active >= admission.total as i64 {
        return Ok(TransactionDecision::Outcome(Outcome::Claimed(None)));
    }
    let mut state = rebuild::ClaimLoopState::default();
    for (kind, capacity) in &admission.kinds {
        if !context.accepts_kind(*kind) {
            continue;
        }
        let count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM durable_jobs WHERE kind=?1 AND state IN ('running','effect_admitted')",
            [kind.name()],
            |r| r.get(0),
        )?;
        if count >= *capacity as i64 {
            continue;
        }
        let documents = tx
            .prepare(
                "SELECT id,document FROM durable_jobs WHERE state='queued' AND kind=?1 ORDER BY created,id",
            )?
            .query_map([kind.name()], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (id, document) in documents {
            if !context.accepts_job(&id) {
                continue;
            }
            let Some(mut job) = decode_row(&id, &document, &mut diagnostics) else {
                continue;
            };
            if context.awaits_owner_input(tx, &job)? {
                continue;
            }
            let resource = job.payload.resource();
            if !resource.is_empty() {
                let count = reserved_resources(tx, &job.tenant, false)?
                    .iter()
                    .filter(|reserved| resources_overlap(&resource, reserved))
                    .count();
                if count >= admission.per_resource {
                    continue;
                }
            }
            ensure!(
                job.attempt < 100 || job.awaits_owner_cleanup(),
                "Job attempt limit reached"
            );
            match context.check_claim_authority(tx, &mut job, &mut state)? {
                ControlFlow::Continue(()) => {}
                ControlFlow::Break(Some(decision)) => return Ok(decision),
                ControlFlow::Break(None) => continue,
            }
            match context.reserve_source(tx, &mut job)? {
                ControlFlow::Continue(source) => {
                    return finalize_claim(tx, worker, admission, &context, job, source, &state);
                }
                ControlFlow::Break(Some(decision)) => return Ok(decision),
                ControlFlow::Break(None) => continue,
            }
        }
    }
    context.finish_unclaimed(tx, &state)
}

/// A printer cancel `job_id` that claimed nothing answers why: its printer's
/// hold, or full admission.
pub(super) fn held_cancel(
    tx: &Transaction<'_>,
    decision: TransactionDecision,
    job_id: Option<String>,
) -> Result<TransactionDecision> {
    let (TransactionDecision::Outcome(Outcome::Claimed(None)), Some(job_id)) = (&decision, job_id)
    else {
        return Ok(decision);
    };
    let state: Option<String> = tx
        .query_row(
            "SELECT other.state FROM durable_jobs other JOIN durable_jobs own ON own.id=?1 AND other.tenant=own.tenant AND other.resource=own.resource AND other.id<>own.id WHERE other.state IN ('running','effect_admitted','reconciliation_required','quarantined') ORDER BY other.state IN ('running','effect_admitted') LIMIT 1",
            [job_id],
            |row| row.get(0),
        )
        .optional()?;
    let hold = match state.as_deref() {
        None => CancelHold::Busy,
        Some("running" | "effect_admitted") => CancelHold::InFlight,
        Some(_) => CancelHold::Unresolved,
    };
    Ok(TransactionDecision::Outcome(Outcome::CancelHeld(hold)))
}

fn finalize_claim(
    tx: &Transaction<'_>,
    worker: &str,
    admission: &WorkerAdmission,
    context: &rebuild::ClaimContext,
    mut job: JobRecord,
    source: rebuild::ReservedSource,
    state: &rebuild::ClaimLoopState,
) -> Result<TransactionDecision> {
    job.state = PersistentState::Running;
    job.attempt += 1;
    job.generation += 1;
    let fence = random();
    job.lease_until = Some(lease_expiry(
        time::OffsetDateTime::now_utc(),
        admission.lease_seconds,
    ));
    job.fence = Some(fence.clone());
    job.worker = Some(worker.into());
    save(tx, &mut job, "claimed")?;
    let lease = AttemptLease {
        job_id: job.job_id.clone(),
        tenant: job.tenant.clone(),
        generation: job.generation,
        version: job.state_version,
        fence,
        worker: worker.into(),
    };
    context.finish_claim(tx, job, lease, source, state)
}

pub(super) fn proven_primary_printer_receipt(job: &JobRecord) -> Option<&ResultArtifact> {
    if let Payload::PrinterStart(request) = &job.payload {
        let upload = request.upload_effect()?;
        return job.effects.iter().find_map(|effect| {
            if effect.intent.operation != EffectOperation::PrinterStart
                || effect.intent.basis_hash != upload.intent.basis_hash
                || effect.intent.content_hash != upload.intent.content_hash
                || effect.intent.target != upload.intent.target
            {
                return None;
            }
            match effect.outcome().ok()? {
                EffectOutcome::Confirmed(receipt) => Some(receipt),
                _ => None,
            }
        });
    }
    let Payload::PrinterUpload {
        printer_id, start, ..
    } = &job.payload
    else {
        return None;
    };
    let confirmed = |operation| {
        job.effects.iter().find_map(|effect| {
            if effect.intent.operation != operation || effect.intent.target != *printer_id {
                return None;
            }
            match effect.outcome().ok()? {
                EffectOutcome::Confirmed(receipt) => Some(receipt),
                _ => None,
            }
        })
    };
    if let Some(receipt) = confirmed(EffectOperation::PrinterUploadAndStart) {
        return Some(receipt);
    }
    let upload = confirmed(EffectOperation::PrinterUpload)?;
    if *start {
        confirmed(EffectOperation::PrinterStart)
    } else {
        Some(upload)
    }
}

pub(super) fn completion_proven(job: &JobRecord, result: Option<&ResultArtifact>) -> bool {
    if rebuild::is_supplied_source_import(&job.payload) {
        return false;
    }
    match &job.payload {
        Payload::PrinterUpload { .. } => {
            proven_primary_printer_receipt(job).is_some_and(|primary| result == Some(primary))
        }
        Payload::PrinterStart(request) => request.upload_effect().is_some_and(|upload| {
            job.effects.iter().any(|effect| {
                effect.intent.operation == EffectOperation::PrinterStart
                    && effect.intent.basis_hash == upload.intent.basis_hash
                    && effect.intent.content_hash == upload.intent.content_hash
                    && effect.intent.target == upload.intent.target
                    && effect.confirmed
                    && effect.receipt.as_ref() == result
            })
        }),
        Payload::PrinterCancel { printer_id, .. } => job.effects.iter().any(|effect| {
            effect.intent.operation == EffectOperation::PrinterCancel
                && effect.intent.target == *printer_id
                && effect.confirmed
        }),
        Payload::ExportStlPack { .. }
        | Payload::ExportChecklistHtml { .. }
        | Payload::ExportKitBundle { .. }
        | Payload::ExportAcceptedPlate3mf { .. }
        | Payload::ExportDirect3mf { .. } => result.is_some(),
        _ => true,
    }
}

pub(super) fn settle_uploaded_only(job: &mut JobRecord) -> bool {
    let prior = job.result.clone();
    job.result = job
        .effects
        .iter()
        .find(|effect| effect.intent.operation == EffectOperation::PrinterUpload)
        .and_then(|effect| match effect.outcome().ok()? {
            EffectOutcome::Confirmed(receipt) => Some(receipt.clone()),
            _ => None,
        });
    if job.uploaded_only_proof().is_some() {
        job.state = PersistentState::UploadedOnly;
        true
    } else {
        job.result = prior;
        false
    }
}

pub(super) fn resolved_printer_failure(job: &JobRecord) -> bool {
    matches!(job.payload, Payload::PrinterUpload { .. })
        && !job.effects.is_empty()
        && job.effects.iter().all(|effect| {
            matches!(
                effect.intent.operation,
                EffectOperation::PrinterUpload
                    | EffectOperation::PrinterStart
                    | EffectOperation::PrinterUploadAndStart
                    | EffectOperation::SpoolmanDeduction
            ) && matches!(
                effect.outcome(),
                Ok(EffectOutcome::Confirmed(_) | EffectOutcome::Denied)
            )
        })
        && !job.effects.iter().any(|effect| {
            matches!(effect.outcome(), Ok(EffectOutcome::Confirmed(_)))
                && matches!(
                    effect.intent.operation,
                    EffectOperation::PrinterUpload
                        | EffectOperation::PrinterStart
                        | EffectOperation::PrinterUploadAndStart
                )
        })
}

pub(crate) fn claimed_job(tx: &Transaction<'_>, lease: &AttemptLease) -> Result<JobRecord> {
    let job = owned(tx, &lease.job_id, &lease.tenant)?;
    ensure!(
        job.worker.as_deref() == Some(lease.worker.as_str())
            && job.generation == lease.generation
            && job.state_version == lease.version
            && job.fence.as_deref() == Some(&lease.fence)
            && job.lease_until.is_some_and(|until| until > now())
            && matches!(
                job.state,
                PersistentState::Running | PersistentState::EffectAdmitted
            ),
        "Stale attempt fence"
    );
    Ok(job)
}

pub(crate) fn claimed_source(
    tx: &Transaction<'_>,
    lease: &AttemptLease,
    source_id: Option<i64>,
) -> Result<(String, i64)> {
    let job = claimed_job(tx, lease)?;
    let id = rebuild::claimed_source_id(&job.payload, source_id)?;
    Ok((job.tenant, id))
}

pub(crate) fn source_reserved(tx: &Transaction<'_>, tenant: &str, id: i64) -> Result<bool> {
    let resource = format!("source:{id}");
    Ok(reserved_resources(tx, tenant, true)?
        .iter()
        .any(|reserved| resources_overlap(&resource, reserved)))
}

// The column is retained for damaged rows. Healthy legacy scoped Sync rows may
// still have source:* in the column; their validated payload supplies the scope.
pub(super) fn reserved_resources(
    tx: &Transaction<'_>,
    tenant: &str,
    queued: bool,
) -> Result<Vec<String>> {
    let mut diagnostics = DocumentDiagnostics::default();
    let rows = tx
        .prepare("SELECT id,document,resource,state FROM durable_jobs WHERE tenant=?1 AND (state IN ('running','effect_admitted','reconciliation_required','quarantined') OR (?2 AND state='queued')) AND resource<>''")?
        .query_map(params![tenant, queued], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .map(|(id, document, resource, state)| {
            if state == "quarantined" {
                return resource;
            }
            let Some(job) = decode_row(&id, &document, &mut diagnostics) else {
                return resource;
            };
            if let Some(retained) = rebuild::retained_authority_resource(tx, &job) {
                return retained;
            }
            job.payload.resource()
        })
        .collect())
}

pub(super) fn resources_overlap(left: &str, right: &str) -> bool {
    let sources = |resource: &str| -> Option<Vec<String>> {
        if let Some(ids) = resource.strip_prefix("source-set:") {
            Some(
                ids.split(',')
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned)
                    .collect(),
            )
        } else {
            resource
                .strip_prefix("source:")
                .map(|id| vec![id.to_owned()])
        }
    };
    match (sources(left), sources(right)) {
        (Some(left), Some(right)) => {
            !left.is_empty()
                && !right.is_empty()
                && (left.iter().any(|id| id == "*")
                    || right.iter().any(|id| id == "*")
                    || left.iter().any(|id| right.contains(id)))
        }
        _ => left == right,
    }
}
