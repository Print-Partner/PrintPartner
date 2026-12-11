//! Expected-job printer cancel (GRE-1128): `POST /api/v2/printers/{id}/cancel`
//! runs one durable `printer-cancel` job that sends at most once through
//! [`PrinterCancels`]. See `docs/printer-cancel.md`.

use crate::{
    accepted::{AcceptedHttpConfig, Gate, failure, internal, ok_json, read_error},
    loopback::PresentedCredential,
    problem::coded,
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
        AtomicJobClient, ClaimedAttempt, EffectIntent, EffectOperation, JobRecord, Outcome,
        Payload, PersistentState, ResultArtifact, ServerWorkerClient, UserOperation,
        WorkerOperation,
    },
    read_model::farm::{CheckoffUnit, FarmClient},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{future::Future, pin::Pin, sync::Arc, time::Duration};

const NOT_ADMITTED: &str = "Print Partner could not record the cancel, so nothing was sent.";
const UNKNOWN_DETAIL: &str = "An earlier cancel for this printer has an unknown outcome. Check the printer, then reconcile it. Nothing was sent.";

/// `POST /api/v2/printers/{id}/cancel` body.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PrinterCancelRequest {
    /// The print file the user saw printing. The printer must still report it.
    pub expected_filename: String,
    /// One id per user click, 1 to 64 visible ASCII characters. Resending it
    /// for the same printer and file answers the first outcome and never
    /// sends a second cancel.
    pub request_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub enum PrinterCancelOutcome {
    /// The printer accepted the cancel.
    Cancelled,
    /// The cancel may have reached the printer. It is never resent; check the
    /// printer and reconcile.
    Unknown,
}

/// `POST /api/v2/printers/{id}/cancel` answer.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct PrinterCancelReceipt {
    /// The durable `printer-cancel` job that records the intent and effect.
    pub job_id: String,
    pub outcome: PrinterCancelOutcome,
    pub filename: String,
    /// Seconds the printer reported printing, when it reported them. A
    /// resent request answers null.
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_storage::build_graph::wire::RequiredNullable<u64>")
    )]
    pub printed_seconds: Option<u64>,
    /// The Checkoff units still watching this print, unchanged by the cancel;
    /// null when they could not be read.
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

/// The printer side. `pp-core` implements it over the fleet settings and the
/// gateway's Moonraker and PrusaLink drivers.
pub trait PrinterCancels: Send + Sync + 'static {
    /// Whether `printer_id` can take a cancel at all. Reads settings only;
    /// called on a blocking thread.
    fn check(&self, printer_id: &str) -> Result<(), CancelRefusal>;
    /// Sends the cancel at most once, only while the printer still prints
    /// `expected_filename`.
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
    gate.guard(Router::new().route("/api/v2/printers/{id}/cancel", post(cancel)))
        .with_state(App {
            gate,
            jobs,
            worker,
            farm,
            cancels,
        })
}

/// The status, code and detail a refusal answers; the detail is also the
/// failed job's stored reason.
fn problem(refusal: &CancelRefusal) -> (StatusCode, &'static str, String) {
    const NOT_SENT: &str = "Nothing was sent.";
    let conflict = StatusCode::CONFLICT;
    match refusal {
        CancelRefusal::PrinterNotFound => (
            StatusCode::NOT_FOUND,
            "printer_not_found",
            "Fleet printer not found".into(),
        ),
        CancelRefusal::NotLinked => (
            conflict,
            "printer_not_linked",
            "Printer is not linked to a host".into(),
        ),
        CancelRefusal::Unsupported(detail) => (conflict, "cancel_unsupported", detail.clone()),
        CancelRefusal::ChangedJob { actual } => (
            conflict,
            "cancel_job_changed",
            match actual {
                Some(actual) => format!("The printer is now printing {actual}. {NOT_SENT}"),
                None => format!("The printer reports no print file. {NOT_SENT}"),
            },
        ),
        CancelRefusal::NotPrinting(state) => (
            conflict,
            "printer_not_printing",
            format!("The printer is {state}, not printing. {NOT_SENT}"),
        ),
        CancelRefusal::Offline(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            "printer_offline",
            format!("The printer could not be reached. {NOT_SENT}"),
        ),
        CancelRefusal::Rejected(detail) => {
            (StatusCode::BAD_GATEWAY, "cancel_rejected", detail.clone())
        }
    }
}

fn refusal(refusal: &CancelRefusal) -> Response {
    let (status, code, detail) = problem(refusal);
    coded(status, &detail, code)
}

fn text(value: &str, max: usize) -> Option<&str> {
    let value = value.trim();
    (!value.is_empty() && value.len() <= max && !value.chars().any(char::is_control))
        .then_some(value)
}

async fn cancel(
    State(app): State<App>,
    Extension(presented): Extension<PresentedCredential>,
    Path(printer_id): Path<String>,
    body: Result<Json<PrinterCancelRequest>, JsonRejection>,
) -> Response {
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
    let reader = presented.clone();
    let started = {
        let app = app.clone();
        let (printer, expected) = (printer_id.clone(), expected.clone());
        app.gate
            .clone()
            .blocking(move |cancelled, wait| {
                start(
                    &app,
                    presented,
                    &printer,
                    &expected,
                    &request_id,
                    &cancelled,
                    wait,
                )
            })
            .await
    };
    let claimed = match started {
        Ok(Ok(Started::Claimed(claimed))) => claimed,
        Ok(Ok(Started::Answered(response))) => return response,
        Ok(Err(error)) => return read_error(&error),
        Err(_) => return internal(),
    };
    run(app, reader, claimed, printer_id, expected).await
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
    printer_id: &str,
    expected: &str,
    request_id: &str,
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
        return Ok(Started::Answered(replay(&job)));
    }
    if let Some(claimed) = app.worker.claim_printer_cancel(&job.job_id)? {
        return Ok(Started::Claimed(Box::new(claimed)));
    }
    // Another cancel for this printer holds it: close this one unsent.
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
            Ok(Started::Answered(coded(
                StatusCode::CONFLICT,
                UNKNOWN_DETAIL,
                "cancel_outcome_unknown",
            )))
        }
        Outcome::Job(job, _) => Ok(Started::Answered(replay(&job))),
        _ => Err(anyhow::anyhow!("Unexpected job outcome")),
    }
}

/// The stored answer for a resent `request_id`.
fn replay(job: &JobRecord) -> Response {
    let Payload::PrinterCancel {
        expected_filename, ..
    } = &job.payload
    else {
        return internal();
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
    match job.state {
        PersistentState::Succeeded => ok_json(&receipt(PrinterCancelOutcome::Cancelled)),
        PersistentState::Failed | PersistentState::Cancelled => coded(
            StatusCode::CONFLICT,
            job.recovery
                .as_deref()
                .unwrap_or("This cancel was not sent."),
            "cancel_not_sent",
        ),
        _ => ok_json(&receipt(PrinterCancelOutcome::Unknown)),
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
        let admitted = match worker.authorize(&attempt) {
            Ok(_) => worker.update(&mut attempt, WorkerOperation::BeginEffect(intent)),
            Err(error) => Err(error),
        };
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
        HostCancel::Refused(refused) => vec![WorkerOperation::DenyEffect(problem(refused).2)],
        HostCancel::Unknown { .. } => vec![WorkerOperation::Fail],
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
        } => {
            let detail = format!(
                "The cancel may have reached the printer and is never resent. Check the printer. ({detail})"
            );
            (
                PrinterCancelOutcome::Unknown,
                filename,
                seconds,
                Some(detail),
            )
        }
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
