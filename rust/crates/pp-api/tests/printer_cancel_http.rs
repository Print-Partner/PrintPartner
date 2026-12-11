//! GRE-1128 through the mounted route `POST /api/v2/printers/{id}/cancel`
//! on a disposable copy of a real SQLite fixture. The printer side is a
//! fake that records each cancel it was asked to send; `pp-core`'s tests run
//! the same route against a loopback Moonraker simulator.
use axum::{Router, http::StatusCode};
use loopback::ORIGIN;
use pp_api::{
    accepted::AcceptedHttpConfig,
    printer_cancel::{
        CancelAnswer, CancelRefusal, HostCancel, PrinterCancels, printer_cancel_router,
    },
};
use pp_storage::{
    Limits, WriterOwner,
    auth::{AuthPolicy, FirstUserTenant, RegistrationPolicy, SessionTenantPolicy},
    jobs::{
        CANCEL_NOT_SENT, Credential, JobKind, Outcome, Payload, UserOperation, WorkerAdmission,
    },
};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, Mutex, atomic::AtomicBool},
    time::Duration,
};

#[path = "support/loopback.rs"]
mod loopback;

const DATABASE: &[u8] =
    include_bytes!("../../pp-storage/tests/fixtures/required-units/unchanged.db");
const POLICY: AuthPolicy = AuthPolicy {
    registration: RegistrationPolicy::FirstAccountOnly,
    first_user: FirstUserTenant::NewUser,
    session_tenant: SessionTenantPolicy::SingleAccountDefault,
};
const COOKIE: &str = "pp_session=required-unit-fixture-secret";
const PATH: &str = "/api/v2/printers/p-moon/cancel";
/// A send link still watching `benchy.gcode` on `p-moon`.
const LINKS: &str = r#"[{"id":"link-1","profile_id":1,"printer_id":"p-moon","integration_id":"moon","filename":"benchy.gcode","state":"watching","units":[{"part_id":4,"unit_index":0},{"part_id":4,"unit_index":1}],"created_at":"2026-12-01T00:00:00.000Z"}]"#;

fn admission() -> WorkerAdmission {
    WorkerAdmission {
        kinds: vec![(JobKind::PrinterCancel, 2)],
        total: 2,
        per_resource: 1,
        lease_seconds: 120,
    }
}

/// Answers `check` from `refuse` and each cancel from `answers`, in order.
/// With `hold`, a cancel records its call and then never answers.
#[derive(Default)]
struct Printer {
    refuse: Option<CancelRefusal>,
    answers: Mutex<VecDeque<HostCancel>>,
    sent: Mutex<Vec<(String, String)>>,
    hold: bool,
}

impl PrinterCancels for Printer {
    fn check(&self, _: &str) -> Result<(), CancelRefusal> {
        self.refuse.clone().map_or(Ok(()), Err)
    }

    fn cancel(&self, printer_id: String, expected: String) -> CancelAnswer {
        self.sent.lock().unwrap().push((printer_id, expected));
        if self.hold {
            return Box::pin(std::future::pending());
        }
        let answer = self.answers.lock().unwrap().pop_front().unwrap();
        Box::pin(async move { answer })
    }
}

struct Farm {
    root: PathBuf,
    owner: WriterOwner,
    router: Router,
    printer: Arc<Printer>,
}

impl Farm {
    fn create(printer: Printer) -> Self {
        let root = tempfile::tempdir().unwrap().keep();
        std::fs::write(root.join("print-partner.db"), DATABASE).unwrap();
        let farm = Self::reopen(root, printer);
        farm.sql()
            .execute(
                "INSERT OR REPLACE INTO app_settings(tenant_id,key,value) VALUES('default','printer.checkoff_links',?1)",
                [LINKS],
            )
            .unwrap();
        farm
    }

    /// Opens storage at `root`, which runs restart recovery, and mounts the route.
    fn reopen(root: PathBuf, printer: Printer) -> Self {
        let owner = WriterOwner::open(&root, Limits::default()).unwrap().0;
        let printer = Arc::new(printer);
        let router = printer_cancel_router(
            AcceptedHttpConfig::new(ORIGIN, "default").unwrap(),
            owner.jobs(POLICY).unwrap(),
            owner.job_worker_with_policy(POLICY, admission()).unwrap(),
            owner.farm_reads(POLICY).unwrap(),
            Arc::clone(&printer) as Arc<dyn PrinterCancels>,
        );
        Self {
            root,
            owner,
            router,
            printer,
        }
    }

    fn sql(&self) -> rusqlite::Connection {
        let sql = rusqlite::Connection::open(self.root.join("print-partner.db")).unwrap();
        sql.busy_timeout(Duration::from_secs(5)).unwrap();
        sql
    }

    async fn cancel(&self, request_id: &str, expected: &str) -> (StatusCode, Value) {
        let body = json!({"expected_filename": expected, "request_id": request_id});
        self.post(&body, Some(COOKIE), None).await
    }

    async fn post(
        &self,
        body: &Value,
        cookie: Option<&str>,
        auth: Option<&str>,
    ) -> (StatusCode, Value) {
        let (json, body) = (Some("application/json"), body.to_string().into_bytes());
        let headers: Vec<_> = auth
            .map(|auth| ("authorization", auth))
            .into_iter()
            .collect();
        loopback::send_with_headers(&self.router, "POST", PATH, json, body, cookie, &headers).await
    }

    /// The status and the outcome, or problem code, of one click on benchy.
    async fn answer(&self, request_id: &str) -> (u16, Value) {
        let (status, body) = self.cancel(request_id, "benchy.gcode").await;
        let key = if status.is_success() {
            "outcome"
        } else {
            "code"
        };
        (status.as_u16(), body[key].clone())
    }

    fn sent(&self) -> usize {
        self.printer.sent.lock().unwrap().len()
    }

    /// Each printer-cancel job's state, recovery text and effects as stored.
    fn jobs(&self) -> Vec<(String, Option<String>, Value)> {
        let sql = self.sql();
        let mut query = sql
            .prepare("SELECT state,document FROM durable_jobs WHERE kind='printer-cancel' ORDER BY rowid")
            .unwrap();
        let rows = query.query_map([], |row| {
            let document: Value = serde_json::from_str(&row.get::<_, String>(1)?).unwrap();
            let recovery = document["recovery"].as_str().map(str::to_owned);
            Ok((row.get(0)?, recovery, document["effects"].clone()))
        });
        rows.unwrap().collect::<Result<_, _>>().unwrap()
    }

    /// Enqueues and claims a cancel for `printer` outside the route, as one
    /// still running or stopped mid-flight leaves it.
    fn claim_direct(&self, printer: &str) {
        let secret = pp_storage::auth::Secret::new("required-unit-fixture-secret".into());
        let payload = Payload::PrinterCancel {
            printer_id: printer.into(),
            expected_filename: "benchy.gcode".into(),
        };
        let key = format!("printer-cancel:direct-{printer}");
        let enqueue = UserOperation::Enqueue {
            key,
            payload_version: 1,
            payload,
        };
        let jobs = self.owner.jobs(POLICY).unwrap();
        let (cancelled, wait) = (AtomicBool::new(false), Duration::from_secs(5));
        let pending = jobs.submit(Credential::Session(secret), enqueue, &cancelled, wait);
        let Outcome::Job(job, _) = pending.unwrap().receive().unwrap() else {
            unreachable!()
        };
        let worker = self.owner.job_worker_with_policy(POLICY, admission());
        let claim = worker.unwrap().claim_printer_cancel(&job.job_id).unwrap();
        assert!(claim.is_ok());
    }

    fn links(&self) -> String {
        self.sql()
            .query_row(
                "SELECT value FROM app_settings WHERE tenant_id='default' AND key='printer.checkoff_links'",
                [],
                |row| row.get(0),
            )
            .unwrap()
    }
}

fn answers(answers: Vec<HostCancel>) -> Printer {
    Printer {
        answers: Mutex::new(answers.into()),
        ..Printer::default()
    }
}

#[tokio::test]
async fn confirmed_cancel_records_effect_and_answers_time_and_units() {
    let farm = Farm::create(answers(vec![HostCancel::Cancelled {
        filename: "benchy.gcode".into(),
        printed_seconds: Some(126),
    }]));
    let links = farm.links();
    let (status, body) = farm.cancel("click-1", " benchy.gcode ").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let units = json!([{"part_id": 4, "unit_index": 0, "part_filename": null},
                       {"part_id": 4, "unit_index": 1, "part_filename": null}]);
    let answer = (
        &body["outcome"],
        &body["printed_seconds"],
        &body["undoable"],
        &body["affected_units"],
    );
    assert_eq!(
        answer,
        (&json!("cancelled"), &json!(126), &json!(false), &units)
    );
    let sent = farm.printer.sent.lock().unwrap().clone();
    assert_eq!(sent, [("p-moon".to_owned(), "benchy.gcode".to_owned())]);
    let [(state, _, effects)] = farm.jobs().try_into().unwrap();
    let intent = json!({"operation": "printer_cancel", "target": "p-moon"});
    assert_eq!(state, "succeeded");
    assert_eq!(effects[0]["intent"]["operation"], intent["operation"]);
    assert_eq!(
        (&effects[0]["intent"]["target"], &effects[0]["confirmed"]),
        (&intent["target"], &json!(true))
    );
    // Checkoff links, which bed-clear state reads, stay as they were.
    assert_eq!(farm.links(), links);
    // The same click again answers from the stored job and sends nothing.
    let (_, replay) = farm.cancel("click-1", "benchy.gcode").await;
    assert_eq!(
        (&replay["outcome"], &replay["job_id"]),
        (&json!("cancelled"), &body["job_id"])
    );
    assert_eq!(farm.sent(), 1);
}

#[tokio::test]
async fn refusals_deny_the_effect_and_answer_their_code() {
    let changed = CancelRefusal::ChangedJob {
        actual: Some("other.gcode".into()),
    };
    let idle = CancelRefusal::NotPrinting("idle".into());
    let offline = CancelRefusal::Offline("connection refused".into());
    let rejected = CancelRefusal::Rejected("Moonraker rejected cancel (HTTP 400)".into());
    let cases = [
        (changed, 409, "cancel_job_changed"),
        (idle, 409, "printer_not_printing"),
        (offline, 503, "printer_offline"),
        (rejected, 502, "cancel_rejected"),
    ];
    for (refusal, status, code) in cases {
        let farm = Farm::create(answers(vec![HostCancel::Refused(refusal.clone())]));
        assert_eq!(farm.answer("click").await, (status, json!(code)));
        let [(state, _, effects)] = farm.jobs().try_into().unwrap();
        assert_eq!(state, "failed", "{refusal:?}");
        assert_eq!(effects[0]["confirmed"], false);
        assert_eq!(farm.sent(), 1);
    }
}

/// Every unproven credential is 401 before the body or the printer is read;
/// a proven one then meets a bad body or an unusable printer. None stores a job.
#[tokio::test]
async fn unproven_credentials_and_unusable_printers_store_and_send_nothing() {
    let unsupported = CancelRefusal::Unsupported("status-only".into());
    let cases = [
        (None, 400, None),
        (
            Some(CancelRefusal::PrinterNotFound),
            404,
            Some("printer_not_found"),
        ),
        (
            Some(CancelRefusal::NotLinked),
            409,
            Some("printer_not_linked"),
        ),
        (Some(unsupported), 409, Some("cancel_unsupported")),
    ];
    let unproven = [
        (None, None),
        (Some("pp_session=revoked"), None),
        (None, Some("Bearer ppk_bad")),
    ];
    let valid = json!({"expected_filename": "benchy.gcode", "request_id": "c"});
    let invalid = json!({"x": 1});
    for (refuse, status, code) in cases {
        let farm = Farm::create(Printer {
            refuse: refuse.clone(),
            ..Printer::default()
        });
        for ((cookie, auth), body) in unproven.iter().flat_map(|c| [(c, &valid), (c, &invalid)]) {
            let answered = farm.post(body, *cookie, *auth).await.0;
            assert_eq!(
                answered,
                StatusCode::UNAUTHORIZED,
                "{refuse:?} {cookie:?} {auth:?}"
            );
        }
        let bodies = match refuse {
            Some(_) => vec![valid.clone()],
            None => vec![
                json!({"expected_filename": " ", "request_id": "c"}),
                json!({"expected_filename": "a.gcode", "request_id": ""}),
                json!({"expected_filename": "a.gcode", "request_id": "c", "force": true}),
            ],
        };
        for body in bodies {
            let (answered, body) = farm.post(&body, Some(COOKIE), None).await;
            assert_eq!(
                (answered.as_u16(), body["code"].as_str()),
                (status, code),
                "{body}"
            );
        }
        assert!(farm.jobs().is_empty());
        assert_eq!(farm.sent(), 0);
    }
}

#[tokio::test]
async fn unknown_outcome_awaits_reconciliation_across_restart_and_is_never_resent() {
    let farm = Farm::create(answers(vec![HostCancel::Unknown {
        filename: "benchy.gcode".into(),
        printed_seconds: Some(30),
        detail: "reply lost".into(),
    }]));
    let (_, body) = farm.cancel("click-1", "benchy.gcode").await;
    assert_eq!(
        (&body["outcome"], &body["printed_seconds"]),
        (&json!("unknown"), &json!(30))
    );
    let unknown = (409, json!("cancel_outcome_unknown"));
    assert_eq!(farm.answer("click-2").await, unknown);
    assert_eq!(farm.sent(), 1);
    let root = farm.root.clone();
    drop(farm);
    let farm = Farm::reopen(root, Printer::default());
    let mut states: Vec<_> = farm.jobs().into_iter().map(|(state, ..)| state).collect();
    states.sort();
    assert_eq!(states, ["cancelled", "reconciliation_required"]);
    assert_eq!(farm.answer("click-3").await, unknown);
    // The first click resent after the restart still answers unknown.
    assert_eq!(farm.answer("click-1").await, (200, json!("unknown")));
    assert_eq!(farm.sent(), 0);
}

#[tokio::test]
async fn interrupted_cancel_after_effect_admission_reconciles_after_restart() {
    let farm = Farm::create(Printer {
        hold: true,
        ..Printer::default()
    });
    let router = farm.router.clone();
    let body = json!({"expected_filename": "benchy.gcode", "request_id": "click"}).to_string();
    let request = tokio::spawn(async move {
        loopback::send(&router, "POST", PATH, Some(&body), Some(COOKIE)).await
    });
    while farm.sent() == 0 {
        tokio::task::yield_now().await;
    }
    // A second click while it runs is not an unknown outcome.
    assert_eq!(
        farm.answer("click-2").await,
        (409, json!("cancel_in_progress"))
    );
    request.abort();
    let _ = request.await;
    // The held click, then the second click closed unsent.
    let [(held, _, effects), (second, ..)] = farm.jobs().try_into().unwrap();
    assert_eq!(
        (held.as_str(), second.as_str()),
        ("effect_admitted", "cancelled")
    );
    assert_eq!(effects[0]["intent"]["operation"], "printer_cancel");
    let root = farm.root.clone();
    drop(farm);
    let farm = Farm::reopen(root, Printer::default());
    let [(held, recovery, _), (second, ..)] = farm.jobs().try_into().unwrap();
    assert_eq!(
        (held.as_str(), second.as_str()),
        ("reconciliation_required", "cancelled")
    );
    assert!(recovery.unwrap().contains("never resent automatically"));
    assert_eq!(
        farm.answer("click-3").await,
        (409, json!("cancel_outcome_unknown"))
    );
    assert_eq!(farm.sent(), 0);
}

#[tokio::test]
async fn cancel_interrupted_before_its_effect_fails_unsent_after_restart() {
    let farm = Farm::create(Printer::default());
    farm.claim_direct("p-moon");
    let root = farm.root.clone();
    drop(farm);
    let farm = Farm::reopen(
        root,
        answers(vec![HostCancel::Cancelled {
            filename: "benchy.gcode".into(),
            printed_seconds: None,
        }]),
    );
    let [(state, recovery, effects)] = farm.jobs().try_into().unwrap();
    assert_eq!(state, "failed");
    assert_eq!(recovery.as_deref(), Some(CANCEL_NOT_SENT));
    assert_eq!(effects, json!([]));
    assert_eq!(farm.sent(), 0);
    // It holds nothing: the user's next click is sent once.
    assert_eq!(farm.answer("click-2").await, (200, json!("cancelled")));
    assert_eq!(farm.sent(), 1);
}

#[tokio::test]
async fn full_worker_admission_is_retryable_not_an_unknown_outcome() {
    // Cancels running on two other printers fill admission.
    let farm = Farm::create(Printer::default());
    farm.claim_direct("p-a");
    farm.claim_direct("p-b");
    assert_eq!(farm.answer("click").await, (503, json!("cancel_busy")));
    assert_eq!(farm.sent(), 0);
}
