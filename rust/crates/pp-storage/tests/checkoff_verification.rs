#![cfg(feature = "desktop_rebuild")]
//! T-61-checkoff: physical-result verification and progress as one storage
//! transaction. Replays `fixtures/parity/printer-checkoff-verify/node.json`
//! through the public checkoff progress client on a copy of the same fixture,
//! then checks refusal, fault, restart and authentication behavior.
use pp_storage::{
    WriterOwner,
    auth::{AuthPolicy, FirstUserTenant, RegistrationPolicy, Secret, SessionTenantPolicy},
    checkoff_progress::{Request, Response},
    notifications::{NewWebhook, Settings},
    read_model::Credential,
};
use serde_json::{Value, json};

#[path = "common/checkoff_fixture.rs"]
mod checkoff_fixture;
#[path = "common/js_json.rs"]
mod js_json;
#[path = "common/json_rows.rs"]
mod json_rows;
#[path = "common/normalizer.rs"]
mod normalizer;
use checkoff_fixture::{Fixture, NODE};
use normalizer::Normalizer;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

const WAIT: Duration = Duration::from_secs(5);

fn node() -> Value {
    js_json::parse(NODE)
}

impl Fixture {
    fn rows(&self, normalizer: &mut Normalizer) -> Value {
        let mut rows = json_rows::query_rows(&self.sql(), node()["queries"].as_object().unwrap());
        for link in rows["links"].as_array_mut().unwrap() {
            link["value"] = js_json::parse(link["value"].as_str().unwrap());
        }
        normalizer.walk(rows)
    }
}

fn session() -> Credential {
    Credential::Session(Secret::new("required-unit-fixture-secret".into()))
}

fn apply(
    owner: &WriterOwner,
    credential: Credential,
    op: &str,
    body: &Value,
) -> anyhow::Result<Response> {
    let request = match op {
        "verify" => Request::Verify { body: body.clone() },
        "dismiss" => Request::Dismiss { body: body.clone() },
        other => panic!("Unknown Node step {other}"),
    };
    owner
        .checkoff_progress()
        .unwrap()
        .apply(credential, request, &AtomicBool::new(false), WAIT)
}

/// Replays every Node step, reopening the writer where Node restarted.
fn replay() -> (Fixture, Value, Vec<Value>) {
    let expected = node();
    let fixture = Fixture::new();
    let mut normalizer = Normalizer::default();
    let before = fixture.rows(&mut normalizer);
    let reopened_at = expected["reopenedAt"].as_u64().unwrap() as usize;
    let mut owner = fixture.open();
    let mut steps = Vec::new();
    for (index, step) in expected["steps"].as_array().unwrap().iter().enumerate() {
        if index == reopened_at {
            owner.shutdown().unwrap();
            owner = fixture.open();
        }
        let response = apply(
            &owner,
            session(),
            step["op"].as_str().unwrap(),
            &step["body"],
        )
        .unwrap();
        let receipt = normalizer.walk(serde_json::to_value(response).unwrap());
        let rows = fixture.rows(&mut normalizer);
        steps.push(json!({ "receipt": receipt, "rows": rows }));
    }
    owner.shutdown().unwrap();
    (fixture, before, steps)
}

fn first_success(steps: &[Value]) -> usize {
    steps
        .iter()
        .position(|s| s["receipt"]["status"] == 200)
        .unwrap()
}

fn progress(rows: &Value) -> Vec<(i64, i64, i64)> {
    rows["progress"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["part_id"].as_i64().unwrap(),
                r["unit_index"].as_i64().unwrap(),
                r["completed"].as_i64().unwrap(),
            )
        })
        .collect()
}

#[test]
fn ticket_t_61_checkoff_verify_and_dismiss_match_node_across_restart() {
    let expected = node();
    let (_fixture, before, observed) = replay();
    assert_eq!(before, expected["before"]);
    let steps = expected["steps"].as_array().unwrap();
    assert_eq!(observed.len(), steps.len());
    assert!(steps.len() >= 15);
    let burst = steps.len() - 1;
    for (index, step) in steps.iter().enumerate().take(burst) {
        assert_eq!(
            observed[index]["receipt"], step["receipt"],
            "step {index} receipt"
        );
        assert_eq!(observed[index]["rows"], step["rows"], "step {index} rows");
    }
    let statuses: Vec<u64> = steps
        .iter()
        .map(|s| s["receipt"]["status"].as_u64().unwrap())
        .collect();
    for status in [200, 400, 404, 409] {
        assert!(statuses.contains(&status), "Node corpus covers {status}");
    }
    assert!(
        steps
            .iter()
            .any(|s| s["op"] == "dismiss" && s["receipt"]["status"] == 200)
    );
    assert!(
        steps
            .iter()
            .any(|s| s["receipt"]["body"]["link"]["state"] == "verified")
    );
    assert!(
        steps
            .iter()
            .any(|s| s["body"].get("additional_decisions").is_some()
                && s["receipt"]["status"] == 200)
    );
    for step in &observed {
        assert_eq!(
            step["rows"]["units"], before["units"],
            "Required units never change"
        );
    }
}

#[test]
fn ticket_t_61_checkoff_refused_burst_writes_nothing_where_node_kept_half() {
    let expected = node();
    let (_fixture, _before, observed) = replay();
    let steps = expected["steps"].as_array().unwrap();
    let last = steps.len() - 1;
    assert_eq!(steps[last]["partialInNode"], true);
    assert_eq!(observed[last]["receipt"], steps[last]["receipt"]);
    assert_eq!(observed[last]["receipt"]["status"], 400);
    assert_eq!(
        observed[last]["rows"],
        observed[last - 1]["rows"],
        "Rust refusal writes nothing"
    );
    let node_before = progress(&steps[last - 1]["rows"]);
    let node_after = progress(&steps[last]["rows"]);
    let changed: Vec<_> = node_after
        .iter()
        .filter(|row| !node_before.contains(row))
        .collect();
    assert_eq!(
        changed,
        [&(2, 0, 1)],
        "Node committed Part 2 of the refused burst"
    );
    let mut rest = steps[last]["rows"].clone();
    rest["progress"] = steps[last - 1]["rows"]["progress"].clone();
    assert_eq!(
        rest, observed[last]["rows"],
        "progress is the only difference"
    );
}

#[test]
fn ticket_t_61_checkoff_duplicate_and_stale_file_results_count_once() {
    let (_fixture, _before, observed) = replay();
    let expected = node();
    let steps = expected["steps"].as_array().unwrap();
    let first = first_success(steps);
    assert_eq!(steps[first + 1]["body"], steps[first]["body"]);
    assert_eq!(
        observed[first + 1]["receipt"]["body"]["detail"],
        "All decisions must target pending units on this link"
    );
    assert_eq!(observed[first + 1]["rows"], observed[first]["rows"]);
    let stale = steps
        .iter()
        .position(|s| s["body"]["link_id"] == "link-stale-file")
        .unwrap();
    let receipt = &observed[stale]["receipt"]["body"];
    assert_eq!(
        receipt["units_confirmed"], 0,
        "the re-reported file confirms an already printed unit"
    );
    assert_eq!(
        receipt["outcomes"].as_array().unwrap().len(),
        1,
        "the outcome is still recorded"
    );
    assert_eq!(
        progress(&observed[stale]["rows"]),
        progress(&observed[first]["rows"])
    );
    let printed = progress(&observed[first]["rows"])
        .iter()
        .filter(|r| r.2 == 1)
        .count();
    assert_eq!(printed, 2);
}

#[test]
fn ticket_t_61_checkoff_monitor_states_and_other_tenants_never_mark() {
    let (_fixture, _before, observed) = replay();
    let expected = node();
    for (index, step) in expected["steps"].as_array().unwrap().iter().enumerate() {
        let id = match &step["body"]["link_id"] {
            Value::Array(items) => items
                .iter()
                .map(|item| item.as_str().expect("string link_id elements"))
                .collect::<Vec<_>>()
                .join(","),
            id => id.as_str().expect("string or array link_id").to_owned(),
        };
        let id = id.trim();
        if id == "link-watching" || id == "link-foreign" {
            assert_ne!(observed[index]["receipt"]["status"], 200, "{id}");
            assert_eq!(
                observed[index]["rows"],
                observed[index - 1]["rows"],
                "{id} writes nothing"
            );
        }
    }
    let fixture = Fixture::new();
    let mut normalizer = Normalizer::default();
    let before = fixture.rows(&mut normalizer);
    let owner = fixture.open();
    let body = json!({ "link_id": "link-verify", "decisions": [{ "part_id": 1, "unit_index": 1, "result": "confirmed" }] });
    let error = apply(
        &owner,
        Credential::Session(Secret::new("not-a-session".into())),
        "verify",
        &body,
    )
    .unwrap_err();
    assert!(!error.to_string().is_empty());
    owner.shutdown().unwrap();
    assert_eq!(
        fixture.rows(&mut Normalizer::default()),
        before,
        "an unauthenticated verify writes nothing"
    );
}

#[test]
fn ticket_t_61_checkoff_fault_after_first_write_leaves_no_partial_record() {
    let expected = node();
    let steps = expected["steps"].as_array().unwrap();
    let first = first_success(steps);
    let fixture = Fixture::new();
    let owner = fixture.open();
    for step in &steps[..first] {
        apply(
            &owner,
            session(),
            step["op"].as_str().unwrap(),
            &step["body"],
        )
        .unwrap();
    }
    let before = fixture.rows(&mut Normalizer::default());
    // The second outcome row fails after progress, the link, the job and the
    // first outcome were written inside the transaction.
    fixture
        .sql()
        .execute_batch(
            "CREATE TRIGGER injected_fault BEFORE INSERT ON print_job_parts WHEN NEW.part_id = 3
             BEGIN SELECT RAISE(ABORT, 'injected fault'); END;",
        )
        .unwrap();
    let failed = apply(&owner, session(), "verify", &steps[first]["body"]).unwrap();
    assert_eq!(
        serde_json::to_value(&failed).unwrap(),
        json!({ "status": 500, "body": { "detail": "Internal Server Error" } })
    );
    assert_eq!(
        fixture.rows(&mut Normalizer::default()),
        before,
        "no partial record"
    );
    owner.shutdown().unwrap();

    fixture
        .sql()
        .execute_batch("DROP TRIGGER injected_fault")
        .unwrap();
    let owner = fixture.open();
    let mut normalizer = Normalizer::default();
    let retried = apply(&owner, session(), "verify", &steps[first]["body"]).unwrap();
    assert_eq!(
        normalizer.walk(serde_json::to_value(retried).unwrap()),
        steps[first]["receipt"]
    );
    assert_eq!(
        fixture.rows(&mut normalizer),
        steps[first]["rows"],
        "the retry after restart matches Node"
    );
    owner.shutdown().unwrap();
}

const SPOOLMAN: &str = r#"[{"id":"sm-1","type":"spoolman","name":"Spoolman","config":{"base_url":"http://127.0.0.1:7912","enabled":true},"created_at":"2026-11-01T00:00:00.000Z","updated_at":"2026-11-01T00:00:00.000Z"}]"#;

/// Counts of the deduction and notification wakes since [`armed`].
struct Wakes(Arc<AtomicUsize>, Arc<AtomicUsize>);

impl Wakes {
    fn seen(&self) -> (usize, usize) {
        (self.0.load(Ordering::SeqCst), self.1.load(Ordering::SeqCst))
    }
}

fn put(fixture: &Fixture, key: &str, value: &str) {
    let sql = "REPLACE INTO app_settings (tenant_id, key, value) VALUES ('default', ?1, ?2)";
    fixture.sql().execute(sql, [key, value]).unwrap();
}

/// A print the host reported with no Build, as `printer.unattributed_prints` stores it.
fn print(id: &str, integration: &str, filename: &str, dismissed: bool) -> Value {
    let mut print = json!({
        "id": id, "integration_id": integration, "printer_id": "sim-1", "host_name": "Voron",
        "filename": filename, "completed_at": "2026-12-01T00:00:00.000Z", "gcode_objects": [],
    });
    if dismissed {
        print["dismissed"] = true.into();
        print["dismissed_at"] = "2026-12-01T00:00:00.000Z".into();
    }
    print
}

/// Spoolman Module on with Part 1 pinned to spool 7 and 40 g over the link's 4
/// units, webhook notifications on for both events, and four unattributed
/// prints. Wakes are counted from here.
fn armed(fixture: &Fixture, owner: &WriterOwner) -> Wakes {
    put(fixture, "feature_toggles", r#"{"spoolman":true}"#);
    put(fixture, "integrations", SPOOLMAN);
    fixture
        .sql()
        .execute_batch(
            "UPDATE parts SET spoolman_spool_id = 'spoolman:sm-1:spool:7' WHERE id = 1;
             INSERT INTO print_link_grams (tenant_id, link_id, grams, units, basis, updated_at)
             VALUES ('default', 'link-verify', 40, 4, 'estimated', '2026-11-12T00:00:00.000Z');",
        )
        .unwrap();
    let prints = json!([
        print("u-match", "sim-moonraker", "/gcodes/Plate-A.gcode", false),
        print("u-other-host", "other-host", "plate-a.gcode", false),
        print("u-other-file", "sim-moonraker", "plate-b.gcode", false),
        print("u-dismissed", "sim-moonraker", "plate-a.gcode", true),
    ]);
    put(fixture, "printer.unattributed_prints", &prints.to_string());
    let policy = AuthPolicy {
        registration: RegistrationPolicy::Open,
        session_tenant: SessionTenantPolicy::AccountTenant,
        first_user: FirstUserTenant::NewUser,
    };
    let (flag, cancel) = (AtomicBool::new(false), WAIT);
    let notifications = owner.notifications(policy).unwrap();
    let on = Settings {
        enabled: true,
        allow_private_targets: false,
    };
    notifications
        .set_settings(session(), on, &flag, cancel)
        .unwrap();
    let hook = NewWebhook {
        url: "https://hooks.example.com/verify".into(),
        events: vec!["print.verified".into(), "print.rejected".into()],
        secret: None,
    };
    notifications
        .create_webhook(session(), hook, &flag, cancel)
        .unwrap();
    let wakes = Wakes(Arc::default(), Arc::default());
    let (deductions, deliveries) = (wakes.0.clone(), wakes.1.clone());
    owner
        .spoolman_deductions(policy)
        .unwrap()
        .on_burst(Arc::new(move || {
            deductions.fetch_add(1, Ordering::SeqCst);
        }));
    notifications.on_enqueue(Arc::new(move || {
        deliveries.fetch_add(1, Ordering::SeqCst);
    }));
    wakes
}

/// `(state, reason, units, spool, grams)` of every deduction row, oldest first.
type Deduction = (String, Option<String>, i64, Option<i64>, Option<f64>);

fn deductions(fixture: &Fixture) -> Vec<Deduction> {
    let sql = fixture.sql();
    let mut rows = sql
        .prepare(
            "SELECT state, reason, units, spool_id, grams FROM spoolman_deductions ORDER BY id",
        )
        .unwrap();
    rows.query_map([], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

fn claimed_units(fixture: &Fixture) -> i64 {
    let sql = "SELECT COUNT(*) FROM spoolman_deduction_units";
    fixture.sql().query_row(sql, [], |r| r.get(0)).unwrap()
}

/// `(event_key, event_type, payload)` of every delivery, oldest first.
fn deliveries(fixture: &Fixture) -> Vec<(String, String, Value)> {
    let sql = fixture.sql();
    let mut rows = sql
        .prepare(
            "SELECT event_key, event_type, payload_json FROM notification_deliveries ORDER BY id",
        )
        .unwrap();
    rows.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .map(|(key, kind, payload)| (key, kind, serde_json::from_str(&payload).unwrap()))
        .collect()
}

/// The ids of unattributed prints a verify claimed, with the Build.
fn claimed_prints(fixture: &Fixture) -> Vec<(String, i64)> {
    let raw: String = fixture
        .sql()
        .query_row(
            "SELECT value FROM app_settings WHERE tenant_id='default' AND key='printer.unattributed_prints'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let all: Vec<Value> = serde_json::from_str(&raw).unwrap();
    all.iter()
        .filter(|p| p["claimed_at"].is_string())
        .map(|p| {
            (
                p["id"].as_str().unwrap().to_owned(),
                p["claimed_profile_id"].as_i64().unwrap(),
            )
        })
        .collect()
}

fn verify(owner: &WriterOwner, body: &Value) -> Response {
    apply(owner, session(), "verify", body).unwrap()
}

#[test]
fn ticket_t_61_checkoff_single_verify_records_intent_rows_and_claims_in_its_own_commit() {
    let steps = node()["steps"].clone();
    let body = |index: usize| steps[index]["body"].clone();
    let fixture = Fixture::new();
    let owner = fixture.open();
    let wakes = armed(&fixture, &owner);

    // A refused verify touches nothing and wakes nothing.
    assert_eq!(verify(&owner, &body(0)).status, 400);
    assert!(deductions(&fixture).is_empty() && deliveries(&fixture).is_empty());
    assert!(claimed_prints(&fixture).is_empty());
    assert_eq!(wakes.seen(), (0, 0));

    // Confirming (1,1) and rejecting (3,0): one pending deduction for the
    // confirmed unit's quarter of 40 g, one row per event, one claimed print.
    assert_eq!(verify(&owner, &body(1)).status, 200);
    let pending = ("pending".to_owned(), None, 1, Some(7), Some(10.0));
    assert_eq!(deductions(&fixture), std::slice::from_ref(&pending));
    assert_eq!(claimed_units(&fixture), 1);
    let base = json!({ "link_id": "link-verify", "profile_id": 1, "filename": "plate-a.gcode", "integration_id": "sim-moonraker" });
    let with = |key: &str, count: i64| {
        let mut payload = base.clone();
        payload[key] = count.into();
        payload
    };
    let expected = vec![
        (
            "print.verified:link-verify:2".to_owned(),
            "print.verified".to_owned(),
            with("units_confirmed", 1),
        ),
        (
            "print.rejected:link-verify:2".to_owned(),
            "print.rejected".to_owned(),
            with("units_rejected", 1),
        ),
    ];
    assert_eq!(deliveries(&fixture), expected);
    assert_eq!(
        claimed_prints(&fixture),
        [("u-match".to_owned(), 1)],
        "only the open print of this file on this host is claimed"
    );
    assert_eq!(wakes.seen(), (1, 1));

    // The same result again, and a stale host file for a printed unit, add
    // nothing: the repeat is refused and the stale file confirms no new unit.
    assert_eq!(verify(&owner, &body(2)).status, 400);
    assert_eq!(wakes.seen(), (1, 1));
    assert_eq!(verify(&owner, &body(3)).status, 200);
    assert_eq!(deductions(&fixture), std::slice::from_ref(&pending));
    assert_eq!(claimed_units(&fixture), 1);
    assert_eq!(deliveries(&fixture), expected, "no event for zero units");

    // The rest of the link adds one more deduction row and one more pair of events.
    assert_eq!(verify(&owner, &body(10)).status, 200);
    let rows = deductions(&fixture);
    assert_eq!(rows, [pending.clone(), pending]);
    assert_eq!(claimed_units(&fixture), 2);
    let keys: Vec<_> = deliveries(&fixture).into_iter().map(|d| d.0).collect();
    assert_eq!(
        keys,
        [
            "print.verified:link-verify:2",
            "print.rejected:link-verify:2",
            "print.verified:link-verify:5",
            "print.rejected:link-verify:5",
        ]
    );
    assert_eq!(wakes.seen(), (3, 3));
    owner.shutdown().unwrap();
}

#[test]
fn ticket_t_61_checkoff_single_verify_failure_in_a_side_write_rolls_the_whole_verify_back() {
    let first = node()["steps"][1]["body"].clone();
    let fixture = Fixture::new();
    let owner = fixture.open();
    let wakes = armed(&fixture, &owner);
    let before = fixture.rows(&mut Normalizer::default());
    fixture
        .sql()
        .execute_batch(
            "CREATE TRIGGER injected_fault BEFORE INSERT ON notification_deliveries
             BEGIN SELECT RAISE(ABORT, 'injected fault'); END;",
        )
        .unwrap();
    assert_eq!(verify(&owner, &first).status, 500);
    assert_eq!(fixture.rows(&mut Normalizer::default()), before);
    assert!(deductions(&fixture).is_empty() && deliveries(&fixture).is_empty());
    assert_eq!(claimed_units(&fixture), 0);
    assert!(claimed_prints(&fixture).is_empty());
    assert_eq!(wakes.seen(), (0, 0));

    fixture
        .sql()
        .execute_batch("DROP TRIGGER injected_fault")
        .unwrap();
    assert_eq!(verify(&owner, &first).status, 200);
    assert_eq!(
        (deductions(&fixture).len(), deliveries(&fixture).len()),
        (1, 2)
    );
    assert_eq!(wakes.seen(), (1, 1));
    owner.shutdown().unwrap();
}

#[test]
fn ticket_t_61_checkoff_single_verify_skips_as_a_burst_does_when_spoolman_is_not_ready() {
    let first = node()["steps"][1]["body"].clone();
    // Module off: no deduction row, no event, and the print is still claimed.
    let fixture = Fixture::new();
    let owner = fixture.open();
    put(
        &fixture,
        "printer.unattributed_prints",
        &json!([print("u1", "sim-moonraker", "plate-a.gcode", false)]).to_string(),
    );
    assert_eq!(verify(&owner, &first).status, 200);
    assert!(deductions(&fixture).is_empty() && deliveries(&fixture).is_empty());
    assert_eq!(claimed_prints(&fixture), [("u1".to_owned(), 1)]);
    owner.shutdown().unwrap();

    // Module on but the pinned Spoolman integration is gone: one skipped row.
    let fixture = Fixture::new();
    let owner = fixture.open();
    let _ = armed(&fixture, &owner);
    put(&fixture, "integrations", "[]");
    assert_eq!(verify(&owner, &first).status, 200);
    assert_eq!(
        deductions(&fixture),
        [(
            "skipped".to_owned(),
            Some("integration_missing".to_owned()),
            1,
            None,
            None
        )]
    );
    assert_eq!(claimed_units(&fixture), 0, "a skipped row claims no unit");
    owner.shutdown().unwrap();
}
