use super::*;
use crate::{
    Limits, WriterOwner,
    auth::{
        AuthPolicy, FirstUserTenant, Outcome as AuthOutcome, RegistrationPolicy,
        Request as AuthRequest, Secret, SessionTenantPolicy,
    },
    jobs::{
        ClaimedAttempt, EffectIntent, EffectOperation, JobKind, ResultArtifact, ServerWorkerClient,
        WorkerAdmission, WorkerOperation,
    },
    send_queue::{INTERRUPTED_ERROR, NOT_STARTED_ERROR, UNKNOWN_OUTCOME_ERROR},
};
use serde_json::json;
use std::path::PathBuf;

const POLICY: AuthPolicy = AuthPolicy {
    registration: RegistrationPolicy::Open,
    session_tenant: SessionTenantPolicy::AccountTenant,
    first_user: FirstUserTenant::NewUser,
};

struct Harness {
    root: PathBuf,
    owner: WriterOwner,
    client: SendQueueClient,
    token: String,
    tenant: String,
}

impl Harness {
    fn open() -> Self {
        let root = std::env::temp_dir().join(format!(
            "pp-send-queue-{}",
            hex::encode(rand::random::<[u8; 16]>())
        ));
        let (owner, _) = WriterOwner::open(&root, Limits::default()).unwrap();
        let AuthOutcome::Session { user, token } = owner
            .auth_with_policy(POLICY)
            .unwrap()
            .submit(
                AuthRequest::Register {
                    email: "queue@example.com".into(),
                    display_name: "Queue".into(),
                    password: Secret::new("ordinary-password".into()),
                },
                Arc::new(AtomicBool::new(false)),
                Duration::from_secs(5),
            )
            .unwrap()
            .recv()
            .unwrap()
            .unwrap()
        else {
            panic!("session expected")
        };
        let client = owner.send_queue(POLICY).unwrap();
        Self {
            root,
            owner,
            client,
            token: token.expose().into(),
            tenant: user.tenant_id,
        }
    }

    fn reopen(self) -> Self {
        let Self {
            root,
            owner,
            token,
            tenant,
            ..
        } = self;
        owner.shutdown().unwrap();
        let (owner, _) = WriterOwner::open(&root, Limits::default()).unwrap();
        let client = owner.send_queue(POLICY).unwrap();
        Self {
            root,
            owner,
            client,
            token,
            tenant,
        }
    }

    fn apply(&self, request: Request) -> Reply {
        self.apply_as(&self.token, request)
    }

    fn apply_as(&self, token: &str, request: Request) -> Reply {
        self.client
            .apply(
                Credential::Session(Secret::new(token.into())),
                request,
                &AtomicBool::new(false),
                Duration::from_secs(5),
            )
            .unwrap()
    }

    fn auth(&self, request: AuthRequest) -> AuthOutcome {
        self.owner
            .auth_with_policy(POLICY)
            .unwrap()
            .submit(
                request,
                Arc::new(AtomicBool::new(false)),
                Duration::from_secs(5),
            )
            .unwrap()
            .recv()
            .unwrap()
            .unwrap()
    }

    /// A second session for the same user.
    fn login(&self) -> String {
        let AuthOutcome::Session { token, .. } = self.auth(AuthRequest::Login {
            email: "queue@example.com".into(),
            password: Secret::new("ordinary-password".into()),
        }) else {
            panic!("session expected")
        };
        token.expose().into()
    }

    fn database(&self) -> Connection {
        Connection::open(self.root.join("print-partner.db")).unwrap()
    }

    /// Stores items `(id, printer, state, upload_job_id)` in this order.
    fn seed(&self, items: &[(&str, &str, &str, Option<&str>)]) {
        let connection = self.database();
        connection
            .execute(
                "INSERT OR REPLACE INTO app_settings(tenant_id,key,value) VALUES(?1,'feature_toggles','{\"farm\":true}')",
                [&self.tenant],
            )
            .unwrap();
        for (position, (id, printer, state, job)) in items.iter().enumerate() {
            connection
                .execute(
                    "INSERT INTO printer_send_queue(tenant_id,position,id,filename,artifact_path,printer_id,profile_id,match,wait_for_idle,start,state,checkoff_units,upload_job_id,error,host_name,created_at,updated_at)
                     VALUES(?1,?2,?3,?4,?5,?6,NULL,'pinned',1,0,?7,'[{\"part_id\":4,\"unit_index\":1}]',?8,NULL,NULL,'2026-11-05T01:00:00.000Z','2026-11-05T01:00:00.000Z')",
                    params![
                        self.tenant,
                        position as i64,
                        id,
                        format!("{id}.gcode"),
                        format!("/data/exports/printer-uploads/{id}/{id}.gcode"),
                        printer,
                        state,
                        job,
                    ],
                )
                .unwrap();
        }
    }

    fn item(&self, id: &str) -> (String, Option<String>, Option<String>) {
        self.database()
            .query_row(
                "SELECT state,error,upload_job_id FROM printer_send_queue WHERE tenant_id=?1 AND id=?2",
                params![self.tenant, id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap()
    }

    fn job(&self, id: &str) -> (String, Value) {
        let (state, document): (String, String) = self
            .database()
            .query_row(
                "SELECT state,document FROM durable_jobs WHERE id=?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        (state, serde_json::from_str(&document).unwrap())
    }

    fn worker(&self) -> ServerWorkerClient {
        self.owner
            .job_worker_with_policy(
                POLICY,
                WorkerAdmission {
                    kinds: vec![(JobKind::PrinterUpload, 3)],
                    total: 3,
                    per_resource: 1,
                    lease_seconds: 60,
                },
            )
            .unwrap()
    }

    /// Send now for the item on the printer it is stored on.
    fn claim(&self, id: &str) -> Request {
        let printer = self.database().query_row(
            "SELECT printer_id FROM printer_send_queue WHERE tenant_id=?1 AND id=?2",
            params![self.tenant, id],
            |row| row.get(0),
        );
        Request::Dispatch {
            id: id.into(),
            printer_id: printer.optional().unwrap().unwrap_or_default(),
            host_name: "Micron".into(),
            host: checked_host(),
        }
    }

    fn send(&self, id: &str) -> Reply {
        self.apply(self.claim(id))
    }

    /// Dispatches the item and leaves its upload with an unknown outcome.
    fn unknown_outcome(&self, worker: &ServerWorkerClient, id: &str, printer: &str) -> String {
        let job = self.dispatch(id);
        let mut attempt = claim(worker);
        worker
            .update(
                &mut attempt.lease,
                WorkerOperation::BeginEffect(intent(printer)),
            )
            .unwrap();
        worker
            .update(&mut attempt.lease, WorkerOperation::Fail)
            .unwrap();
        job
    }

    fn dispatch(&self, id: &str) -> String {
        match self.send(id) {
            Reply::Dispatched { job_id, .. } => job_id,
            other => panic!("dispatch refused: {other:?}"),
        }
    }
}

/// The host each test's Send now was checked against.
fn checked_host() -> HostIdentity {
    HostIdentity::new("moonraker", "moon", "http://127.0.0.1:1")
}

fn refused(status: u16, detail: &'static str) -> Reply {
    Reply::Refused {
        status,
        detail,
        code: None,
    }
}

fn intent(printer: &str) -> EffectIntent {
    EffectIntent {
        operation: EffectOperation::PrinterUpload,
        basis_hash: "a".repeat(64),
        content_hash: "b".repeat(64),
        target: printer.into(),
    }
}

fn claim(worker: &ServerWorkerClient) -> ClaimedAttempt {
    worker.claim().unwrap().expect("a printer upload to claim")
}

#[test]
fn gre_2491_a_claim_for_another_printer_is_refused_and_writes_nothing() {
    let queue = Harness::open();
    queue.seed(&[("q1", "p-moon", "queued", None)]);
    let claim = queue.claim("q1");
    queue
        .database()
        .execute("UPDATE printer_send_queue SET printer_id='p-prusa'", [])
        .unwrap();
    assert_eq!(
        queue.apply(claim),
        refused(409, "Item changed concurrently")
    );
    assert_eq!(queue.item("q1"), ("queued".into(), None, None));
    let jobs: i64 = queue
        .database()
        .query_row("SELECT count(*) FROM durable_jobs", [], |row| row.get(0))
        .unwrap();
    assert_eq!(jobs, 0);
    assert!(matches!(queue.send("q1"), Reply::Dispatched { .. }));
}

#[test]
fn ticket_t_26_dispatch_claims_an_item_and_enqueues_its_upload_in_one_transaction() {
    let queue = Harness::open();
    queue.seed(&[
        ("q1", "p-moon", "queued", None),
        ("q2", "p-moon", "queued", None),
        ("q3", "p-prusa", "done", Some("job-node")),
    ]);
    let Reply::Dispatched { item, job_id } = queue.send("q1") else {
        panic!("dispatch refused")
    };
    assert_eq!(item["state"], "sending");
    assert_eq!(item["upload_job_id"], json!(job_id));
    assert_eq!(item["host_name"], "Micron");
    assert!(item.get("error").is_none());
    let (state, document) = queue.job(&job_id);
    assert_eq!(state, "queued");
    assert_eq!(
        document["payload"],
        json!({"kind": "printer-upload", "payload": {"printer_id": "p-moon", "artifact_path": "/data/exports/printer-uploads/q1/q1.gcode",
               "filename": "q1.gcode", "start": false, "profile_id": null, "host_name": "Micron",
               "checkoff_units": [{"part_id": 4, "unit_index": 1, "object_name": null}], "unlabeled_names": [], "checked_host": checked_host()}})
    );
    assert_eq!(queue.send("q2"), refused(409, "Item changed concurrently"));
    assert_eq!(queue.item("q2"), ("queued".into(), None, None));
    for (id, reply) in [
        ("q3", refused(409, "Item is not dispatchable")),
        ("q1", refused(409, "Item is not dispatchable")),
        ("nope", refused(404, "Queue item not found")),
    ] {
        assert_eq!(queue.send(id), reply);
    }
    let jobs: i64 = queue
        .database()
        .query_row("SELECT COUNT(*) FROM durable_jobs", [], |row| row.get(0))
        .unwrap();
    assert_eq!(jobs, 1);
}

#[test]
fn ticket_t_26_upload_outcomes_settle_the_item_in_the_job_transaction() {
    let queue = Harness::open();
    queue.seed(&[
        ("done", "p-a", "queued", None),
        ("failed", "p-b", "queued", None),
        ("unknown", "p-c", "queued", None),
    ]);
    let worker = queue.worker();

    let job = queue.dispatch("done");
    let mut attempt = claim(&worker);
    assert_eq!(attempt.lease.job_id(), job);
    worker
        .update(
            &mut attempt.lease,
            WorkerOperation::BeginEffect(intent("p-a")),
        )
        .unwrap();
    worker
        .update(
            &mut attempt.lease,
            WorkerOperation::ConfirmEffect(ResultArtifact {
                receipt_id: "upload-1".into(),
                content_hash: "b".repeat(64),
                target: "p-a".into(),
            }),
        )
        .unwrap();
    assert_eq!(queue.item("done").0, "sending");
    worker
        .update(&mut attempt.lease, WorkerOperation::Finish(None))
        .unwrap();
    assert_eq!(queue.item("done"), ("done".into(), None, Some(job)));

    let job = queue.dispatch("failed");
    let mut attempt = claim(&worker);
    worker
        .update(&mut attempt.lease, WorkerOperation::Fail)
        .unwrap();
    assert_eq!(
        queue.item("failed"),
        ("error".into(), Some("Upload failed".into()), Some(job))
    );

    let job = queue.unknown_outcome(&worker, "unknown", "p-c");
    assert_eq!(queue.job(&job).0, "reconciliation_required");
    assert_eq!(
        queue.item("unknown"),
        (
            "error".into(),
            Some(UNKNOWN_OUTCOME_ERROR.into()),
            Some(job)
        )
    );
}

#[test]
fn ticket_t_26_send_now_refuses_an_unknown_outcome_until_the_user_reconciles() {
    let queue = Harness::open();
    queue.seed(&[("q1", "p-a", "queued", None), ("q2", "p-a", "queued", None)]);
    let worker = queue.worker();
    let first = queue.unknown_outcome(&worker, "q1", "p-a");
    // Send now never resends it, the printer stays reserved for every other
    // item, and nothing claims a send on its own.
    assert_eq!(queue.send("q1"), OUTCOME_UNKNOWN);
    assert_eq!(
        queue.apply(Request::Missing { id: "q1".into() }),
        OUTCOME_UNKNOWN
    );
    assert_eq!(
        queue.send("q2"),
        refused(409, "Another send to this printer is still unresolved")
    );
    assert!(worker.claim().unwrap().is_none());

    // An answer about another send of the item, or none, changes nothing.
    for job_id in [Some("job-earlier".into()), None] {
        assert_eq!(
            queue.apply(Request::Reconcile {
                id: "q1".into(),
                job_id,
                printed: true,
            }),
            Reply::Refused {
                status: 409,
                detail: "This answer is for an earlier send of this item",
                code: Some("send_changed"),
            }
        );
    }
    assert_eq!(queue.job(&first).0, "reconciliation_required");
    let Reply::Item(item) = queue.apply(Request::Reconcile {
        id: "q1".into(),
        job_id: Some(first.clone()),
        printed: false,
    }) else {
        panic!("reconcile refused")
    };
    assert_eq!(item["state"], "error");
    assert_eq!(item["error"], NOT_PRINTED);
    let (state, document) = queue.job(&first);
    assert_eq!(state, "failed");
    assert_eq!(
        document["recovery"],
        "You reconciled this send: it did not print"
    );
    let decision: String = queue
        .database()
        .query_row(
            "SELECT decision FROM durable_job_reconciliations WHERE job_id=?1",
            [&first],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(decision, "UserDidNotPrint");
    // The answer alone sends nothing; a new Send now does.
    assert!(worker.claim().unwrap().is_none());
    let second = queue.dispatch("q1");
    assert_ne!(first, second);
    assert_eq!(claim(&worker).lease.job_id(), second);
}

#[test]
fn ticket_t_26_it_printed_finishes_the_item_and_node_interrupted_sends_reconcile_too() {
    let queue = Harness::open();
    queue.seed(&[
        ("q3", "p-b", "queued", None),
        ("node", "p-c", "error", Some("job-node")),
        ("after", "p-c", "queued", None),
    ]);
    queue
        .database()
        .execute(
            "UPDATE printer_send_queue SET error=?1 WHERE id='node'",
            [INTERRUPTED_ERROR],
        )
        .unwrap();
    let worker = queue.worker();
    let printed = queue.unknown_outcome(&worker, "q3", "p-b");
    let Reply::Item(item) = queue.apply(Request::Reconcile {
        id: "q3".into(),
        job_id: Some(printed.clone()),
        printed: true,
    }) else {
        panic!("reconcile refused")
    };
    assert_eq!(
        (item["state"].clone(), item.get("error")),
        (json!("done"), None)
    );
    // No receipt proves the upload, so the job fails with the user's answer
    // stated and only the item is done.
    let (state, document) = queue.job(&printed);
    assert_eq!(state, "failed");
    assert!(document["result"].is_null());
    assert_eq!(
        document["recovery"],
        "You reconciled this send: it printed. The printer never confirmed the upload, so this job keeps no result."
    );
    assert!(!jobs_reserve(&queue, "p-b"));
    assert_eq!(
        queue.apply(Request::Reconcile {
            id: "q3".into(),
            job_id: Some(printed.clone()),
            printed: false,
        }),
        refused(409, "This item has no send with an unknown printer outcome")
    );

    assert_eq!(queue.send("node"), OUTCOME_UNKNOWN);
    // Node's interrupted send holds its printer for every other item too.
    assert_eq!(
        queue.send("after"),
        refused(409, "Another send to this printer is still unresolved")
    );
    assert!(matches!(
        queue.apply(Request::Reconcile {
            id: "node".into(),
            job_id: Some("job-node".into()),
            printed: false,
        }),
        Reply::Item(_)
    ));
    assert!(matches!(queue.send("node"), Reply::Dispatched { .. }));
}

/// Dispatches the item under a second session that is revoked after the
/// upload is admitted, so the printer's receipt is kept only as observed.
fn observed_upload(
    queue: &Harness,
    worker: &ServerWorkerClient,
    id: &str,
    printer: &str,
) -> String {
    let session = queue.login();
    let Reply::Dispatched { job_id, .. } = queue.apply_as(&session, queue.claim(id)) else {
        panic!("dispatch refused")
    };
    let mut attempt = claim(worker);
    worker
        .update(
            &mut attempt.lease,
            WorkerOperation::BeginEffect(intent(printer)),
        )
        .unwrap();
    queue.auth(AuthRequest::Logout {
        token: Secret::new(session),
    });
    assert!(
        worker
            .update(
                &mut attempt.lease,
                WorkerOperation::ConfirmEffect(receipt(printer))
            )
            .is_err()
    );
    let (state, document) = queue.job(&job_id);
    assert_eq!(state, "reconciliation_required");
    assert_eq!(document["effects"][0]["receipt"]["receipt_id"], "upload-1");
    assert_eq!(document["effects"][0]["confirmed"], false);
    job_id
}

fn receipt(printer: &str) -> ResultArtifact {
    ResultArtifact {
        receipt_id: "upload-1".into(),
        content_hash: "b".repeat(64),
        target: printer.into(),
    }
}

#[test]
fn ticket_t_26_reconcile_and_remove_resolve_a_receipt_kept_after_a_refused_authority() {
    let queue = Harness::open();
    queue.seed(&[
        ("printed", "p-a", "queued", None),
        ("removed", "p-b", "queued", None),
    ]);
    let worker = queue.worker();

    let printed = observed_upload(&queue, &worker, "printed", "p-a");
    assert_eq!(queue.send("printed"), OUTCOME_UNKNOWN);
    assert!(matches!(
        queue.apply(Request::Reconcile {
            id: "printed".into(),
            job_id: Some(printed.clone()),
            printed: true,
        }),
        Reply::Item(_)
    ));
    let (state, document) = queue.job(&printed);
    assert_eq!(state, "succeeded");
    assert_eq!(document["effects"][0]["confirmed"], true);
    assert_eq!(document["result"]["receipt_id"], "upload-1");
    assert_eq!(queue.item("printed").0, "done");
    let kept: String = queue
        .database()
        .query_row(
            "SELECT receipt FROM durable_job_reconciliations WHERE job_id=?1",
            [&printed],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&kept).unwrap()["receipt_id"],
        "upload-1"
    );

    let removed = observed_upload(&queue, &worker, "removed", "p-b");
    assert!(matches!(
        queue.apply(Request::Remove {
            id: "removed".into()
        }),
        Reply::Item(_)
    ));
    let (state, document) = queue.job(&removed);
    assert_eq!(state, "failed");
    assert!(document["effects"][0]["receipt"].is_null());
    let (decision, kept): (String, String) = queue
        .database()
        .query_row(
            "SELECT decision,receipt FROM durable_job_reconciliations WHERE job_id=?1",
            [&removed],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(decision, "UserRemoved");
    assert_eq!(
        serde_json::from_str::<Value>(&kept).unwrap()["receipt_id"],
        "upload-1"
    );
    assert!(!jobs_reserve(&queue, "p-b"));
}

fn jobs_reserve(queue: &Harness, printer: &str) -> bool {
    let reserved: i64 = queue
        .database()
        .query_row(
            "SELECT COUNT(*) FROM durable_jobs WHERE resource=?1 AND state IN ('queued','running','effect_admitted','reconciliation_required')",
            [format!("printer:{printer}")],
            |row| row.get(0),
        )
        .unwrap();
    reserved > 0
}

#[test]
fn ticket_t_26_a_generic_job_reconciliation_finishes_the_item_it_sent() {
    let queue = Harness::open();
    queue.seed(&[("q1", "p-a", "queued", None)]);
    let worker = queue.worker();
    let job = queue.unknown_outcome(&worker, "q1", "p-a");
    let (_, document) = queue.job(&job);
    let outcome = queue
        .owner
        .jobs(POLICY)
        .unwrap()
        .submit(
            jobs::Credential::Session(Secret::new(queue.token.clone())),
            UserOperation::Reconcile {
                job_id: job.clone(),
                expected_version: document["state_version"].as_i64().unwrap(),
                expected_generation: document["generation"].as_i64().unwrap(),
                effect_hash: "b".repeat(64),
                decision: jobs::Decision::ConfirmSucceeded,
                receipt: Some(receipt("p-a")),
            },
            &AtomicBool::new(false),
            Duration::from_secs(5),
        )
        .unwrap()
        .receive()
        .unwrap();
    assert!(matches!(outcome, jobs::Outcome::Job(..)));
    assert_eq!(queue.job(&job).0, "succeeded");
    assert_eq!(queue.item("q1"), ("done".into(), None, Some(job)));
    assert_eq!(queue.send("q1"), refused(409, "Item is not dispatchable"));
}

#[test]
fn ticket_t_26_remove_cancels_only_waiting_items_and_releases_an_unresolved_upload() {
    let queue = Harness::open();
    queue.seed(&[
        ("waiting", "p-a", "queued", None),
        ("busy", "p-b", "queued", None),
        ("unknown", "p-c", "queued", None),
    ]);
    let worker = queue.worker();
    let Reply::Item(item) = queue.apply(Request::Remove {
        id: "waiting".into(),
    }) else {
        panic!("remove refused")
    };
    assert_eq!(item["state"], "cancelled");

    queue.dispatch("busy");
    assert_eq!(
        queue.apply(Request::Remove { id: "busy".into() }),
        refused(409, "Item not cancellable")
    );
    assert_eq!(
        queue.apply(Request::Remove { id: "nope".into() }),
        refused(404, "Queue item not found")
    );
    let mut attempt = claim(&worker);
    worker
        .update(&mut attempt.lease, WorkerOperation::Fail)
        .unwrap();

    let job = queue.unknown_outcome(&worker, "unknown", "p-c");
    assert!(matches!(
        queue.apply(Request::Remove {
            id: "unknown".into()
        }),
        Reply::Item(_)
    ));
    assert_eq!(
        queue.item("unknown"),
        ("cancelled".into(), None, Some(job.clone()))
    );
    let (state, document) = queue.job(&job);
    assert_eq!(state, "failed");
    assert_eq!(document["recovery"], REMOVED);
}

#[test]
fn ticket_t_26_restart_interrupts_a_dispatched_item_and_never_starts_its_upload() {
    let queue = Harness::open();
    queue.seed(&[
        ("waiting", "p-a", "queued", None),
        ("running", "p-b", "queued", None),
        ("admitted", "p-c", "queued", None),
    ]);
    let worker = queue.worker();
    let running = queue.dispatch("running");
    let _running_attempt = claim(&worker);
    let admitted = queue.dispatch("admitted");
    let mut attempt = claim(&worker);
    worker
        .update(
            &mut attempt.lease,
            WorkerOperation::BeginEffect(intent("p-c")),
        )
        .unwrap();
    let waiting = queue.dispatch("waiting");
    drop(worker);

    let queue = queue.reopen();
    for (id, job, job_state, error) in [
        ("waiting", &waiting, "failed", NOT_STARTED_ERROR),
        ("running", &running, "failed", NOT_STARTED_ERROR),
        (
            "admitted",
            &admitted,
            "reconciliation_required",
            INTERRUPTED_ERROR,
        ),
    ] {
        assert_eq!(
            queue.item(id),
            ("error".into(), Some(error.into()), Some(job.clone())),
            "{id}"
        );
        assert_eq!(queue.job(job).0, job_state, "{id}");
    }
    assert!(queue.worker().claim().unwrap().is_none());
}

#[test]
fn ticket_t_26_a_lease_lost_while_running_is_an_unknown_outcome_not_a_restart() {
    let queue = Harness::open();
    queue.seed(&[("admitted", "p-c", "queued", None)]);
    let worker = queue.worker();
    let job = queue.dispatch("admitted");
    let mut attempt = claim(&worker);
    worker
        .update(
            &mut attempt.lease,
            WorkerOperation::BeginEffect(intent("p-c")),
        )
        .unwrap();
    queue
        .database()
        .execute("UPDATE durable_jobs SET lease_until=1 WHERE id=?1", [&job])
        .unwrap();
    // The next claim recovers the expired attempt in this same process.
    assert!(worker.claim().unwrap().is_none());
    assert_eq!(queue.job(&job).0, "reconciliation_required");
    assert_eq!(
        queue.item("admitted"),
        (
            "error".into(),
            Some(UNKNOWN_OUTCOME_ERROR.into()),
            Some(job)
        )
    );
    assert_eq!(queue.send("admitted"), OUTCOME_UNKNOWN);
}

#[test]
fn ticket_t_26_a_lease_lost_before_the_upload_began_never_sends_on_its_own() {
    let queue = Harness::open();
    queue.seed(&[("stalled", "p-c", "queued", None)]);
    let worker = queue.worker();
    let job = queue.dispatch("stalled");
    claim(&worker);
    queue
        .database()
        .execute("UPDATE durable_jobs SET lease_until=1 WHERE id=?1", [&job])
        .unwrap();
    // Recovery fails the attempt instead of queueing it for a later claim.
    assert!(worker.claim().unwrap().is_none());
    assert_eq!(queue.job(&job).0, "failed");
    assert_eq!(
        queue.item("stalled"),
        (
            "error".into(),
            Some(crate::send_queue::NOT_ADMITTED_ERROR.into()),
            Some(job)
        )
    );
    assert!(worker.claim().unwrap().is_none(), "nothing runs on its own");
    assert!(matches!(queue.send("stalled"), Reply::Dispatched { .. }));
}

#[test]
fn ticket_t_26_reads_and_missing_files_follow_node() {
    let queue = Harness::open();
    queue.seed(&[
        ("a", "p-a", "queued", None),
        ("b", "p-b", "error", Some("job-node")),
        ("c", "p-a", "queued", None),
        ("d", "p-a", "done", None),
    ]);
    let ids = |reply: Reply| match reply {
        Reply::Items(items) => items
            .iter()
            .map(|item| item["id"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>(),
        other => panic!("{other:?}"),
    };
    assert_eq!(
        ids(queue.apply(Request::Ready { printer_id: None })),
        ["a", "c"]
    );
    assert_eq!(
        ids(queue.apply(Request::Ready {
            printer_id: Some("p-b".into())
        })),
        Vec::<String>::new()
    );
    let Reply::Item(item) = queue.apply(Request::Get { id: "b".into() }) else {
        panic!("get refused")
    };
    assert_eq!(item["upload_job_id"], "job-node");
    let Reply::Item(item) = queue.apply(Request::Missing { id: "c".into() }) else {
        panic!("missing refused")
    };
    assert_eq!(
        (item["state"].clone(), item["error"].clone()),
        (json!("error"), json!(MISSING_ARTIFACT))
    );
    assert_eq!(
        queue.apply(Request::Missing { id: "d".into() }),
        refused(409, "Item is not dispatchable")
    );
    // A send Node started has no Rust job to release.
    queue.dispatch("b");
}

#[test]
fn ticket_t_26_a_queue_left_in_the_legacy_setting_cannot_change() {
    let queue = Harness::open();
    queue
        .database()
        .execute(
            "INSERT INTO app_settings(tenant_id,key,value) VALUES(?1,'printer.send_queue','not json')",
            [&queue.tenant],
        )
        .unwrap();
    for request in [
        Request::Get { id: "a".into() },
        Request::Ready { printer_id: None },
        queue.claim("a"),
        Request::Remove { id: "a".into() },
        Request::Missing { id: "a".into() },
        Request::Reconcile {
            id: "a".into(),
            job_id: None,
            printed: true,
        },
    ] {
        assert_eq!(queue.apply(request), LEGACY);
    }
}

#[test]
fn ticket_t_26_writes_keep_nodes_fifty_item_terminal_history() {
    let ids = |prefix: &str, count: usize| -> Vec<String> {
        (0..count).map(|i| format!("{prefix}{i}")).collect()
    };
    let stored = |queue: &Harness| -> Vec<(String, String)> {
        let connection = queue.database();
        let mut statement = connection
            .prepare("SELECT id,state FROM printer_send_queue WHERE tenant_id=?1 ORDER BY position")
            .unwrap();
        statement
            .query_map([&queue.tenant], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    // Node's "keeps newest terminal history within remaining capacity" and
    // "never drops active items even when over MAX_ITEMS": seed, remove the
    // first item, and compare every row that stays, in order.
    let rows =
        |prefix: &str, range: std::ops::Range<usize>, state: &str| -> Vec<(String, String)> {
            range
                .map(|i| (format!("{prefix}{i}"), state.to_owned()))
                .collect()
        };
    for (queued, done, expected) in [
        (1, 60, rows("t", 10..60, "done")),
        (55, 10, rows("q", 1..55, "queued")),
    ] {
        let queue = Harness::open();
        let (queued, done) = (ids("q", queued), ids("t", done));
        let mut items: Vec<_> = queued
            .iter()
            .map(|id| (id.as_str(), "p-a", "queued", None))
            .collect();
        items.extend(done.iter().map(|id| (id.as_str(), "p-b", "done", None)));
        queue.seed(&items);
        let seeded = stored(&queue);
        queue.apply(Request::Check { id: "q0".into() });
        assert_eq!(stored(&queue), seeded, "a Check never trims");
        assert!(matches!(
            queue.apply(Request::Remove { id: "q0".into() }),
            Reply::Item(_)
        ));
        assert_eq!(stored(&queue), expected);
    }
}

#[test]
fn ticket_t_26_dispatch_accepts_object_names_node_bounds_in_utf16_units() {
    let queue = Harness::open();
    queue.seed(&[("wide", "p-a", "queued", None)]);
    let name = "零".repeat(100);
    queue
        .database()
        .execute(
            "UPDATE printer_send_queue SET checkoff_units=?1 WHERE id='wide'",
            [json!([{"part_id": 4, "unit_index": 1, "object_name": name}]).to_string()],
        )
        .unwrap();
    let job = queue.dispatch("wide");
    let (_, document) = queue.job(&job);
    assert!(
        document.to_string().contains(&name),
        "the name is kept whole"
    );
}

mod moves;
mod upload_only;

/// Add with `link_checkoff` for `gcode` against Build 7's `parts`, then
/// Send now: the units Add stored and the printer-upload job's units.
fn link_add_dispatch(
    queue: &Harness,
    printer: &str,
    parts: &[pp_domain::sliced_objects::RemainingPart],
    gcode: &str,
) -> (crate::send_queue::units::SendUnits, Value) {
    let linked = crate::send_queue::units::link_parts(7, None, parts, gcode.as_bytes());
    let form: Vec<(String, String)> = [
        ("printer_id", printer),
        ("profile_id", "7"),
        ("link_checkoff", "true"),
        ("checkoff_binding", linked.binding.as_str()),
    ]
    .iter()
    .map(|(k, v)| ((*k).into(), (*v).into()))
    .collect();
    let mut item = NewItem::parse(&form, Some(Some("plate.gcode"))).unwrap();
    item.link(&linked).unwrap();
    let Reply::Item(added) = queue.apply(Request::Add {
        item,
        artifact_path: "/data/exports/printer-uploads/a/plate.gcode".into(),
        host_name: "Micron".into(),
    }) else {
        panic!("Add refused")
    };
    let job = queue.dispatch(added["id"].as_str().unwrap());
    let (state, document) = queue.job(&job);
    assert_eq!(state, "queued");
    (
        linked,
        document["payload"]["payload"]["checkoff_units"].clone(),
    )
}

fn bracket_units(
    count: u32,
    name: impl Fn(u32) -> String,
) -> Vec<pp_domain::sliced_objects::RemainingPart> {
    vec![pp_domain::sliced_objects::RemainingPart {
        part_id: 11,
        filename: "bracket.stl".into(),
        units: (0..count)
            .map(|index| pp_domain::sliced_objects::RemainingUnit {
                index,
                object_name: name(index),
            })
            .collect(),
    }]
}

#[test]
fn gre_1896_linked_units_reach_a_valid_printer_upload_job() {
    let queue = Harness::open();
    queue.seed(&[]);
    queue
        .database()
        .execute(
            "INSERT INTO build_profiles(id,tenant_id,name) VALUES(7,?1,'Linked')",
            [&queue.tenant],
        )
        .unwrap();
    // 300 Required-unit names: at 100 characters they fit one send; at 199
    // they would pass 64 KiB, so the send links none and still dispatches.
    for (length, linked_count) in [(100, 300), (199, 0)] {
        let name = |index: u32| format!("{}{index:03}", "b".repeat(length - 3));
        let gcode: String = (0..300)
            .map(|i| format!("EXCLUDE_OBJECT_DEFINE NAME={}\n", name(i)))
            .collect();
        let printer = format!("p-{length}");
        let (linked, job_units) =
            link_add_dispatch(&queue, &printer, &bracket_units(300, name), &gcode);
        assert_eq!(linked.count, linked_count, "{length}");
        assert_eq!(
            job_units.as_array().unwrap().len(),
            linked_count,
            "{length}"
        );
        if linked_count == 0 {
            assert_eq!(
                linked.file,
                crate::send_queue::units::FileRead::TooManyUnits
            );
        }
    }
    // A control character in a label is dropped from the stored name, which
    // the job would refuse.
    let (linked, job_units) = link_add_dispatch(
        &queue,
        "p-tab",
        &bracket_units(1, |_| String::new()),
        ";MESH:bracket\t.stl\n",
    );
    assert_eq!(linked.count, 1);
    assert_eq!(
        job_units,
        json!([{"part_id": 11, "unit_index": 0, "object_name": "bracket.stl"}])
    );
}

#[test]
fn gre_1896_add_rechecks_linked_units_inside_its_write() {
    let queue = Harness::open();
    queue.seed(&[]);
    let sql = queue.database();
    sql.execute(
        "INSERT INTO build_profiles(id,tenant_id,name) VALUES(7,?1,'Linked')",
        [&queue.tenant],
    )
    .unwrap();
    let parts = bracket_units(2, |_| String::new());
    let linked = crate::send_queue::units::link_parts(7, None, &parts, b";MESH:bracket.stl\n");
    let form: Vec<(String, String)> = [
        ("printer_id", "p1"),
        ("profile_id", "7"),
        ("link_checkoff", "true"),
        ("checkoff_binding", linked.binding.as_str()),
    ]
    .iter()
    .map(|(k, v)| ((*k).into(), (*v).into()))
    .collect();
    let mut item = NewItem::parse(&form, Some(Some("plate.gcode"))).unwrap();
    item.link(&linked).unwrap();
    // bracket.stl unit 1 is checked off after the route read the units.
    sql.execute(
        "INSERT INTO parts(id,tenant_id,profile_id,match_key) VALUES(11,?1,7,'bracket.stl')",
        [&queue.tenant],
    )
    .unwrap();
    sql.execute(
        "INSERT INTO print_progress(tenant_id,part_id,unit_index,completed) VALUES(?1,11,0,1)",
        [&queue.tenant],
    )
    .unwrap();
    let before: i64 = sql
        .query_row("SELECT count(*) FROM printer_send_queue", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(
        queue.apply(Request::Add {
            item,
            artifact_path: "/data/exports/printer-uploads/a/plate.gcode".into(),
            host_name: "Micron".into(),
        }),
        Reply::Refused {
            status: 409,
            detail: UNITS_CHANGED,
            code: Some("send_units_changed"),
        }
    );
    let after: i64 = sql
        .query_row("SELECT count(*) FROM printer_send_queue", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(after, before);
}

/// GRE-2227: Add keeps the slicer's time and grams read from the staged file
/// and the filament every linked unit's Part names; a file that states
/// neither, or units whose Parts differ, records nothing.
#[test]
fn gre_2227_add_records_the_slicer_estimate_and_shared_filament() {
    let queue = Harness::open();
    queue.seed(&[]);
    queue
        .database()
        .execute_batch(&format!(
            "INSERT INTO build_profiles(id,tenant_id,name) VALUES(7,'{0}','Linked');
             INSERT INTO parts(id,tenant_id,profile_id,match_key,filament_color_id)
               VALUES(4,'{0}',7,'a.stl',' pla-black '),(11,'{0}',7,'b.stl','pla-red');",
            queue.tenant
        ))
        .unwrap();
    let add = |units: &str, file: &[u8]| {
        let form: Vec<(String, String)> = [
            ("printer_id", "p-moon"),
            ("profile_id", "7"),
            ("checkoff_units", units),
        ]
        .iter()
        .map(|(k, v)| ((*k).into(), (*v).into()))
        .collect();
        let mut item = NewItem::parse(&form, Some(Some("plate.gcode"))).unwrap();
        item.read_estimate(file);
        let reply = queue.apply(Request::Add {
            item,
            artifact_path: "/data/exports/printer-uploads/a/plate.gcode".into(),
            host_name: "Micron".into(),
        });
        let Reply::Item(added) = reply else {
            panic!("Add refused: {reply:?}")
        };
        let keys = [
            "estimated_duration_seconds",
            "estimated_grams",
            "filament_color_id",
        ];
        keys.map(|key| added[key].clone())
    };
    let timed = b"; filament used [g] = 12.5\n; estimated printing time (normal mode) = 1h 30m\n";
    let one = r#"[{"part_id": 4, "unit_index": 0}, {"part_id": 4, "unit_index": 1}]"#;
    assert_eq!(
        add(one, timed),
        [json!(5400), json!(12.5), json!("pla-black")]
    );
    let mixed = r#"[{"part_id": 4, "unit_index": 0}, {"part_id": 11, "unit_index": 0}]"#;
    assert_eq!(
        add(mixed, b"G28\n"),
        [Value::Null, Value::Null, Value::Null]
    );
}
