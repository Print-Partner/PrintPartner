//! Expected-job printer cancel (GRE-1128): `POST /api/v2/printers/{id}/cancel`
//! runs one durable `printer-cancel` job that sends at most once through
//! [`PrinterCancels`]. See `docs/printer-cancel.md`.

use crate::{
    accepted::{AcceptedHttpConfig, Gate, failure, internal, ok_json, read_error},
    loopback::PresentedCredential,
    problem::{ProblemCode, coded},
};
use axum::{
    Extension, Json, Router,
    extract::{Path, State, rejection::JsonRejection},
    http::StatusCode,
    response::Response,
    routing::post,
};
use pp_storage::{
    jobs::{
        AtomicJobClient, CancelHold, ClaimedAttempt, Decision, EffectIntent, EffectOperation,
        JobAccessFailure, JobRecord, Outcome, Payload, PersistentState, ResultArtifact,
        ServerWorkerClient, UserOperation, WorkerOperation,
    },
    read_model::farm::{CheckoffUnit, FarmClient},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{future::Future, pin::Pin, sync::Arc, time::Duration};

const UNSENT_AGAIN: &str =
    "The cancel may have reached the printer and is never resent. Check the printer.";
const NOT_ADMITTED: &str = "Print Partner could not record the cancel, so nothing was sent.";
const IN_FLIGHT: &str = "Another cancel for this printer is still running. Nothing was sent.";
const BUSY: &str = "Print Partner is busy. Try the cancel again; nothing was sent.";
const UNKNOWN_DETAIL: &str = "An earlier cancel for this printer has an unknown outcome. Check the printer, then reconcile it. Nothing was sent.";

/// `POST /api/v2/printers/{id}/cancel` body.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PrinterCancelRequest {
    /// The print file the user saw printing. The printer must still report it.
    pub expected_filename: String,
    /// One id per click, 1 to 64 visible ASCII characters; resending it answers
    /// the first outcome.
    pub request_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub enum PrinterCancelOutcome {
    /// The printer accepted the cancel.
    Cancelled,
    /// The cancel may have reached the printer; it is never resent.
    Unknown,
    /// Reconciled: the user found the print still running.
    NotCancelled,
}

/// `POST /api/v2/printers/{id}/cancel/reconcile` body: the user's finding for
/// a cancel whose outcome is unknown.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PrinterCancelReconcileRequest {
    /// The `job_id` the unknown cancel answered.
    pub job_id: String,
    /// True when the print stopped, false when it is still printing.
    pub cancelled: bool,
}

/// `POST /api/v2/printers/{id}/cancel` answer.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct PrinterCancelReceipt {
    /// The durable `printer-cancel` job that records the intent and effect.
    pub job_id: String,
    pub outcome: PrinterCancelOutcome,
    pub filename: String,
    /// Seconds the printer reported printing; null on a resent request.
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_storage::build_graph::wire::RequiredNullable<u64>")
    )]
    pub printed_seconds: Option<u64>,
    /// The Checkoff units still watching this print; null when unread.
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_storage::build_graph::wire::RequiredNullable<Vec<CheckoffUnit>>")
    )]
    pub affected_units: Option<Vec<CheckoffUnit>>,
    /// Always false: a cancel is a printer command.
    pub undoable: bool,
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_storage::build_graph::wire::RequiredNullable<String>")
    )]
    pub detail: Option<String>,
}

/// Why a printer takes no cancel. `ChangedJob` means another file or none;
/// `Offline` means nothing was sent; `Rejected` is the printer's refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelRefusal {
    PrinterNotFound,
    NotLinked,
    /// The host type has no cancel here (Bambu is status-only).
    Unsupported(String),
    ChangedJob {
        actual: Option<String>,
    },
    /// The printer is not printing or paused; the text names its state.
    NotPrinting(String),
    Offline(String),
    Rejected(String),
}

/// What the printer answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostCancel {
    Cancelled {
        filename: String,
        printed_seconds: Option<u64>,
    },
    Refused(CancelRefusal),
    Unknown {
        filename: String,
        printed_seconds: Option<u64>,
        detail: String,
    },
}

pub type CancelAnswer = Pin<Box<dyn Future<Output = HostCancel> + Send>>;

/// The printer side; `pp-core` implements it over the gateway drivers.
pub trait PrinterCancels: Send + Sync + 'static {
    /// Whether `printer_id` can take a cancel; reads settings on a blocking thread.
    fn check(&self, printer_id: &str) -> Result<(), CancelRefusal>;
    /// Sends at most once, only while the printer prints `expected_filename`.
    fn cancel(&self, printer_id: String, expected_filename: String) -> CancelAnswer;
}

#[derive(Clone)]
struct App {
    gate: Gate,
    jobs: AtomicJobClient,
    worker: ServerWorkerClient,
    farm: FarmClient,
    cancels: Arc<dyn PrinterCancels>,
}

/// Mounts the cancel under `/api/v2`. `worker` must admit
/// `JobKind::PrinterCancel` with one job per resource, so an unresolved
/// cancel holds its printer.
pub fn printer_cancel_router(
    config: AcceptedHttpConfig,
    jobs: AtomicJobClient,
    worker: ServerWorkerClient,
    farm: FarmClient,
    cancels: Arc<dyn PrinterCancels>,
) -> Router {
    let gate = Gate::open(config);
    let routes = Router::new()
        .route("/api/v2/printers/{id}/cancel", post(cancel))
        .route("/api/v2/printers/{id}/cancel/reconcile", post(reconcile));
    gate.guard(routes).with_state(App {
        gate,
        jobs,
        worker,
        farm,
        cancels,
    })
}

/// The status, code and detail a refusal answers; the detail is also the
/// failed job's stored reason.
fn problem(refusal: &CancelRefusal) -> (u16, &'static str, String) {
    let sent = |text: &str| format!("{text} Nothing was sent.");
    match refusal {
        CancelRefusal::PrinterNotFound => (
            404,
            ProblemCode::PrinterNotFound.as_str(),
            "Fleet printer not found".into(),
        ),
        CancelRefusal::NotLinked => (
            409,
            ProblemCode::PrinterNotLinked.as_str(),
            "Printer is not linked to a host".into(),
        ),
        CancelRefusal::Unsupported(detail) => {
            (409, ProblemCode::CancelUnsupported.as_str(), detail.clone())
        }
        CancelRefusal::ChangedJob {
            actual: Some(actual),
        } => (
            409,
            ProblemCode::CancelJobChanged.as_str(),
            sent(&format!("The printer is now printing {actual}.")),
        ),
        CancelRefusal::ChangedJob { actual: None } => (
            409,
            ProblemCode::CancelJobChanged.as_str(),
            sent("The printer reports no print file."),
        ),
        CancelRefusal::NotPrinting(state) => (
            409,
            ProblemCode::PrinterNotPrinting.as_str(),
            sent(&format!("The printer is {state}, not printing.")),
        ),
        CancelRefusal::Offline(_) => (
            503,
            ProblemCode::PrinterOffline.as_str(),
            sent("The printer could not be reached."),
        ),
        CancelRefusal::Rejected(detail) => {
            (502, ProblemCode::CancelRejected.as_str(), detail.clone())
        }
    }
}

fn status(code: u16) -> StatusCode {
    StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
}

fn refusal(refusal: &CancelRefusal) -> Response {
    let (status, code, detail) = problem(refusal);
    coded(self::status(status), &detail, code)
}

fn text(value: &str, max: usize) -> Option<&str> {
    let value = value.trim();
    (!value.is_empty() && value.len() <= max && !value.chars().any(char::is_control))
        .then_some(value)
}

/// Proves the credential against storage before the body or the printer is
/// read, so an unproven caller learns nothing about either.
/// `None` once proven; otherwise the refusal to answer.
async fn prove(app: &App, presented: &PresentedCredential) -> Option<Response> {
    let farm = app.farm.clone();
    let proof = app
        .gate
        .read(presented.clone(), move |credential, cancelled, wait| {
            farm.read(credential, cancelled, wait).map(drop)
        });
    match proof.await {
        Some(Ok(())) => None,
        Some(Err(error)) => Some(read_error(&error)),
        None => Some(internal()),
    }
}

async fn cancel(
    State(app): State<App>,
    Extension(presented): Extension<PresentedCredential>,
    Path(printer_id): Path<String>,
    body: Result<Json<PrinterCancelRequest>, JsonRejection>,
) -> Response {
    if let Some(refused) = prove(&app, &presented).await {
        return refused;
    }
    let Ok(Json(body)) = body else {
        return failure(StatusCode::BAD_REQUEST, "Invalid cancel request");
    };
    let Some(expected) = text(&body.expected_filename, 255).map(str::to_owned) else {
        return failure(StatusCode::BAD_REQUEST, "expected_filename is required");
    };
    let request_id = body.request_id;
    if request_id.is_empty()
        || request_id.len() > 64
        || !request_id.bytes().all(|b| b.is_ascii_graphic())
    {
        return failure(StatusCode::BAD_REQUEST, "request_id is invalid");
    }
    if text(&printer_id, 128).is_none_or(|id| id != printer_id) {
        return refusal(&CancelRefusal::PrinterNotFound);
    }
    let (reader, starter) = (presented.clone(), app.clone());
    let click = [printer_id.clone(), expected.clone(), request_id];
    let started = app
        .gate
        .blocking(move |cancelled, wait| start(&starter, presented, &click, &cancelled, wait))
        .await;
    let claimed = match started {
        Ok(Ok(Started::Claimed(claimed))) => claimed,
        Ok(Ok(Started::Answered(response))) => return response,
        Ok(Err(error)) => return read_error(&error),
        Err(_) => return internal(),
    };
    run(app, reader, claimed, printer_id, expected).await
}

/// `POST /api/v2/printers/{id}/cancel/reconcile`: records the user's finding
/// for a cancel whose outcome is unknown, which frees the printer for the next
/// cancel. Nothing is sent to the printer.
async fn reconcile(
    State(app): State<App>,
    Extension(presented): Extension<PresentedCredential>,
    Path(printer_id): Path<String>,
    body: Result<Json<PrinterCancelReconcileRequest>, JsonRejection>,
) -> Response {
    if let Some(refused) = prove(&app, &presented).await {
        return refused;
    }
    let Ok(Json(body)) = body else {
        return failure(StatusCode::BAD_REQUEST, "Invalid reconcile request");
    };
    if text(&body.job_id, 128).is_none_or(|id| id != body.job_id) {
        return failure(StatusCode::BAD_REQUEST, "job_id is invalid");
    }
    let jobs = app.jobs.clone();
    let answered = app
        .gate
        .blocking(move |cancelled, wait| {
            settle(&jobs, presented, &printer_id, body, &cancelled, wait)
        })
        .await;
    match answered {
        Ok(Ok(response)) => response,
        Ok(Err(error)) => match error.downcast_ref::<JobAccessFailure>() {
            Some(JobAccessFailure::NotFound) => not_found(),
            _ => read_error(&error),
        },
        Err(_) => internal(),
    }
}

fn not_found() -> Response {
    let code = ProblemCode::CancelNotFound.as_str();
    coded(StatusCode::NOT_FOUND, "Printer cancel not found", code)
}

fn settle(
    jobs: &AtomicJobClient,
    presented: PresentedCredential,
    printer_id: &str,
    body: PrinterCancelReconcileRequest,
    cancelled: &std::sync::atomic::AtomicBool,
    wait: Duration,
) -> anyhow::Result<Response> {
    let credential = || crate::jobs::job_credential(presented.clone());
    let get = UserOperation::Get {
        job_id: body.job_id,
    };
    let Outcome::Job(job, _) = jobs.submit(credential(), get, cancelled, wait)?.receive()? else {
        return Err(anyhow::anyhow!("Unexpected job outcome"));
    };
    let Payload::PrinterCancel {
        printer_id: target,
        expected_filename,
    } = &job.payload
    else {
        return Ok(not_found());
    };
    if target != printer_id {
        return Ok(not_found());
    }
    let effect = job.effects.last();
    let Some(effect) = effect.filter(|_| job.state == PersistentState::ReconciliationRequired)
    else {
        let detail = "This cancel's outcome is not unknown, so there is nothing to reconcile.";
        let code = ProblemCode::CancelNotUnknown.as_str();
        return Ok(coded(StatusCode::CONFLICT, detail, code));
    };
    let receipt = body.cancelled.then(|| ResultArtifact {
        receipt_id: job.job_id.clone(),
        content_hash: effect.intent.content_hash.clone(),
        target: printer_id.to_owned(),
    });
    let decision = match body.cancelled {
        true => Decision::ConfirmSucceeded,
        false => Decision::ConfirmNoEffect,
    };
    let settle = UserOperation::Reconcile {
        job_id: job.job_id.clone(),
        expected_version: job.state_version,
        expected_generation: job.generation,
        effect_hash: effect.intent.content_hash.clone(),
        decision,
        receipt,
    };
    jobs.submit(credential(), settle, cancelled, wait)?
        .receive()?;
    Ok(ok_json(&PrinterCancelReceipt {
        job_id: job.job_id.clone(),
        outcome: match body.cancelled {
            true => PrinterCancelOutcome::Cancelled,
            false => PrinterCancelOutcome::NotCancelled,
        },
        filename: expected_filename.clone(),
        printed_seconds: None,
        affected_units: None,
        undoable: false,
        detail: None,
    }))
}

enum Started {
    Claimed(Box<ClaimedAttempt>),
    Answered(Response),
}

/// Checks the printer, then enqueues and claims this click's job. A resent
/// `request_id` answers from its stored job.
fn start(
    app: &App,
    presented: PresentedCredential,
    [printer_id, expected, request_id]: &[String; 3],
    cancelled: &std::sync::atomic::AtomicBool,
    wait: Duration,
) -> anyhow::Result<Started> {
    if let Err(refused) = app.cancels.check(printer_id) {
        return Ok(Started::Answered(refusal(&refused)));
    }
    let credential = || crate::jobs::job_credential(presented.clone());
    // The key binds the click to its printer and file, so a resent click
    // finds its job and a reused id with another file is its own cancel.
    let enqueue = UserOperation::Enqueue {
        key: format!(
            "printer-cancel:{}",
            hash(&format!("{printer_id}\n{expected}\n{request_id}"))
        ),
        payload_version: 1,
        payload: Payload::PrinterCancel {
            printer_id: printer_id.to_owned(),
            expected_filename: expected.to_owned(),
        },
    };
    let job = match app
        .jobs
        .submit(credential(), enqueue, cancelled, wait)?
        .receive()?
    {
        Outcome::Job(job, _) => job,
        _ => return Err(anyhow::anyhow!("Unexpected job outcome")),
    };
    if job.state != PersistentState::Queued {
        return Ok(Started::Answered(replay(
            app,
            credential(),
            &job,
            cancelled,
            wait,
        )?));
    }
    let hold = match app.worker.claim_printer_cancel(&job.job_id)? {
        Ok(claimed) => return Ok(Started::Claimed(Box::new(claimed))),
        Err(hold) => hold,
    };
    // Close this one unsent; a retry is a new click.
    let closed = app.jobs.submit(
        credential(),
        UserOperation::Cancel {
            job_id: job.job_id.clone(),
        },
        cancelled,
        wait,
    )?;
    match closed.receive()? {
        Outcome::Job(job, _) if job.state == PersistentState::Cancelled => {
            let (status, detail, code) = match hold {
                CancelHold::Unresolved => (
                    409,
                    UNKNOWN_DETAIL,
                    ProblemCode::CancelOutcomeUnknown.as_str(),
                ),
                CancelHold::InFlight => (409, IN_FLIGHT, ProblemCode::CancelInProgress.as_str()),
                CancelHold::Busy => (503, BUSY, ProblemCode::CancelBusy.as_str()),
            };
            Ok(Started::Answered(coded(self::status(status), detail, code)))
        }
        Outcome::Job(job, _) => Ok(Started::Answered(replay(
            app,
            credential(),
            &job,
            cancelled,
            wait,
        )?)),
        _ => Err(anyhow::anyhow!("Unexpected job outcome")),
    }
}

/// The stored answer for a resent `request_id`. A failed cancel the printer
/// received and refused answers `cancel_rejected`; one that sent nothing,
/// `cancel_not_sent`.
fn replay(
    app: &App,
    credential: pp_storage::jobs::Credential,
    job: &JobRecord,
    cancelled: &std::sync::atomic::AtomicBool,
    wait: Duration,
) -> anyhow::Result<Response> {
    let Payload::PrinterCancel {
        expected_filename, ..
    } = &job.payload
    else {
        return Ok(internal());
    };
    let receipt = |outcome| PrinterCancelReceipt {
        job_id: job.job_id.clone(),
        outcome,
        filename: expected_filename.clone(),
        printed_seconds: None,
        affected_units: None,
        undoable: false,
        detail: job.recovery.clone(),
    };
    let detail = job
        .recovery
        .as_deref()
        .unwrap_or("This cancel was not sent.");
    Ok(match job.state {
        PersistentState::Succeeded => ok_json(&receipt(PrinterCancelOutcome::Cancelled)),
        PersistentState::Failed if rejected(app, credential, &job.job_id, cancelled, wait)? => {
            coded(
                StatusCode::BAD_GATEWAY,
                detail,
                ProblemCode::CancelRejected.as_str(),
            )
        }
        PersistentState::Failed | PersistentState::Cancelled => coded(
            StatusCode::CONFLICT,
            detail,
            ProblemCode::CancelNotSent.as_str(),
        ),
        _ => ok_json(&receipt(PrinterCancelOutcome::Unknown)),
    })
}

/// Whether the job's history records the printer refusing its cancel.
fn rejected(
    app: &App,
    credential: pp_storage::jobs::Credential,
    job_id: &str,
    cancelled: &std::sync::atomic::AtomicBool,
    wait: Duration,
) -> anyhow::Result<bool> {
    let history = UserOperation::History {
        job_id: job_id.to_owned(),
        before_version: None,
        limit: 50,
    };
    match app
        .jobs
        .submit(credential, history, cancelled, wait)?
        .receive()?
    {
        Outcome::History(entries) => {
            Ok(entries.iter().any(|entry| entry.event == "effect_rejected"))
        }
        _ => Err(anyhow::anyhow!("Unexpected job outcome")),
    }
}

fn hash(text: &str) -> String {
    hex::encode(Sha256::digest(text))
}

/// Admits the effect, sends once and records what the printer answered.
async fn run(
    app: App,
    reader: PresentedCredential,
    claimed: Box<ClaimedAttempt>,
    printer_id: String,
    expected: String,
) -> Response {
    let ClaimedAttempt { job, mut lease, .. } = *claimed;
    let job_id = job.job_id.clone();
    let content_hash = hash(&expected);
    let intent = EffectIntent {
        operation: EffectOperation::PrinterCancel,
        basis_hash: hash(&format!("{job_id}\n{printer_id}\n{expected}")),
        content_hash: content_hash.clone(),
        target: printer_id.clone(),
    };
    let (worker, mut attempt) = (app.worker.clone(), lease.clone());
    let admitted = tokio::task::spawn_blocking(move || {
        let admitted = worker
            .authorize(&attempt)
            .and_then(|_| worker.update(&mut attempt, WorkerOperation::BeginEffect(intent)));
        if admitted.is_err() {
            let reason = NOT_ADMITTED.to_owned();
            let _ = worker.update(&mut attempt, WorkerOperation::FailWith(reason));
        }
        (attempt, admitted.map(drop))
    })
    .await;
    match admitted {
        Ok((attempt, Ok(()))) => lease = attempt,
        Ok((_, Err(error))) => return read_error(&error),
        Err(_) => return internal(),
    }
    let answer = app
        .cancels
        .cancel(printer_id.clone(), expected.clone())
        .await;
    let operations = match &answer {
        HostCancel::Cancelled { .. } => vec![
            WorkerOperation::ConfirmEffect(ResultArtifact {
                receipt_id: job_id.clone(),
                content_hash,
                target: printer_id.clone(),
            }),
            WorkerOperation::Finish(None),
        ],
        HostCancel::Refused(CancelRefusal::Rejected(detail)) => {
            vec![WorkerOperation::RejectEffect(detail.clone())]
        }
        HostCancel::Refused(refused) => vec![WorkerOperation::DenyEffect(problem(refused).2)],
        HostCancel::Unknown { detail, .. } => {
            vec![WorkerOperation::FailWith(format!(
                "{UNSENT_AGAIN} ({detail})"
            ))]
        }
    };
    let worker = app.worker.clone();
    let recorded = tokio::task::spawn_blocking(move || {
        operations
            .into_iter()
            .try_for_each(|operation| worker.update(&mut lease, operation).map(drop))
    })
    .await;
    if !matches!(recorded, Ok(Ok(()))) {
        // The printer answered but storage did not record it: the lease
        // expires into reconciliation, never a resend.
        log::warn!("printer cancel {job_id}: outcome not recorded");
    }
    let (outcome, filename, printed_seconds, detail) = match answer {
        HostCancel::Refused(refused) => return refusal(&refused),
        HostCancel::Cancelled {
            filename,
            printed_seconds: seconds,
        } => (PrinterCancelOutcome::Cancelled, filename, seconds, None),
        HostCancel::Unknown {
            filename,
            printed_seconds: seconds,
            detail,
        } => (
            PrinterCancelOutcome::Unknown,
            filename,
            seconds,
            Some(format!("{UNSENT_AGAIN} ({detail})")),
        ),
    };
    let affected_units = units(&app, reader, &printer_id, &filename).await;
    ok_json(&PrinterCancelReceipt {
        job_id,
        outcome,
        filename,
        printed_seconds,
        affected_units,
        undoable: false,
        detail,
    })
}

/// The Checkoff units still watching the cancelled print, or `None` when the
/// farm read fails: the cancel already happened, so it still answers.
async fn units(
    app: &App,
    reader: PresentedCredential,
    printer_id: &str,
    filename: &str,
) -> Option<Vec<CheckoffUnit>> {
    let (farm, printer, file) = (app.farm.clone(), printer_id.to_owned(), filename.to_owned());
    app.gate
        .read(reader, move |credential, cancelled, wait| {
            farm.read(credential, cancelled, wait)
                .map(|farm| farm.watching_units(&printer, &file))
        })
        .await
        .and_then(Result::ok)
}
