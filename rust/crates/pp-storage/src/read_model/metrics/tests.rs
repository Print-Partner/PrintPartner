use super::*;
use crate::{
    Limits, WriterOwner,
    auth::{AuthPolicy, FirstUserTenant, RegistrationPolicy, Secret, SessionTenantPolicy},
    read_model::farm::{HostState, Observation, PrinterIntegration},
    write::test_support::{WAIT, first_session, opened},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const POLICY: AuthPolicy = AuthPolicy {
    registration: RegistrationPolicy::FirstAccountOnly,
    first_user: FirstUserTenant::NewUser,
    session_tenant: SessionTenantPolicy::SingleAccountDefault,
};
static IDLE: AtomicBool = AtomicBool::new(false);

fn with_connection(directory: &std::path::Path, run: impl FnOnce(&rusqlite::Connection)) {
    let database = directory.join(crate::archive::DATABASE_FILE);
    let connection = rusqlite::Connection::open(database).unwrap();
    connection.busy_timeout(WAIT).unwrap();
    run(&connection);
}

fn set_setting(connection: &rusqlite::Connection, tenant: &str, key: &str, value: &str) {
    connection
        .execute(
            "INSERT INTO app_settings(tenant_id, key, value) VALUES(?1, ?2, ?3) \
             ON CONFLICT(tenant_id, key) DO UPDATE SET value = excluded.value",
            params![tenant, key, value],
        )
        .unwrap();
}

fn empty_parts_digest() -> String {
    let hash = Sha256::digest(br#"{"format":"plan-revision-parts-v1","parts":[]}"#);
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

fn open_plan_fixture() -> (tempfile::TempDir, WriterOwner, Credential) {
    let dir = pp_testkit::private_temp_dir(None).unwrap();
    std::fs::create_dir_all(dir.path().join("repos/1/revisions/accepted")).unwrap();
    std::fs::write(
        dir.path().join(crate::archive::DATABASE_FILE),
        include_bytes!("../../../tests/fixtures/accepted-plan-node.db"),
    )
    .unwrap();
    let owner = WriterOwner::open(dir.path(), Limits::default()).unwrap().0;
    let cred = Credential::Session(Secret::new("read-fixture-secret".into()));
    (dir, owner, cred)
}

#[test]
fn print_job_metrics_group_by_printer_material_and_status() {
    let (directory, owner) = opened(Limits::default());
    let token = first_session(&owner);
    with_connection(directory.path(), |conn| {
        conn.execute(
            "INSERT INTO build_profiles(id, tenant_id, name) VALUES(1, 'default', 'Build A')",
            [],
        )
        .unwrap();
        let rows = [
            ("j1", "default", "p1", "PLA", "sent", Some(12.5)),
            ("j2", "default", "p1", "PLA", "sent", Some(7.5)),
            ("j3", "default", "p1", "PETG", "completed", Some(40.0)),
            ("j4", "default", "p2", "ABS", "failed", Some(5.0)),
            ("j5", "default", "p2", "ABS", "ignored", Some(10.0)),
            ("j6", "foreign", "p1", "PLA", "sent", Some(999.0)),
        ];
        for (id, tenant, printer, material, status, grams) in rows {
            conn.execute(
                "INSERT INTO print_jobs(id, tenant_id, profile_id, printer_id, material, status, filament_consumed_g, at) \
                 VALUES(?1, ?2, 1, ?3, ?4, ?5, ?6, '2026-11-12T08:00:00.000Z')",
                params![id, tenant, printer, material, status, grams],
            )
            .unwrap();
        }
    });

    let client = owner.accepted_reads_with_policy(POLICY).unwrap();
    let metrics = client
        .read_metrics(Credential::Session(Secret::new(token)), &IDLE, WAIT)
        .unwrap();
    assert_eq!(
        metrics.print_jobs.sent,
        vec![LabeledPlateCount {
            printer_id: "p1".into(),
            material: "PLA".into(),
            count: 2,
        }]
    );
    assert_eq!(
        metrics.print_jobs.completed,
        vec![LabeledPlateCount {
            printer_id: "p1".into(),
            material: "PETG".into(),
            count: 1,
        }]
    );
    assert_eq!(
        metrics.print_jobs.failed,
        vec![LabeledPlateCount {
            printer_id: "p2".into(),
            material: "ABS".into(),
            count: 1,
        }]
    );
    assert_eq!(metrics.print_jobs.filament_consumed_g, 75.0);
}

#[test]
fn plan_progress_metrics_cover_every_state_and_skip_archived() {
    let (directory, owner, cred) = open_plan_fixture();
    let empty_digest = empty_parts_digest();
    with_connection(directory.path(), |conn| {
        conn.execute(
            "UPDATE build_profiles SET name = ?1 WHERE id = 1",
            params!["A \"quote\" \\path\nnext"],
        )
        .unwrap();
        // Build 2: Empty
        conn.execute(
            "INSERT INTO build_profiles(id, tenant_id, name, archived_at) VALUES(2, 'default', 'Empty Plan', NULL)",
            [],
        )
        .unwrap();
        // Build 3: CompatibilityDirty (accepted_plan_version > 0, revision NULL)
        conn.execute(
            "INSERT INTO build_profiles(id, tenant_id, name, accepted_plan_version) VALUES(3, 'default', 'Dirty Plan', 1)",
            [],
        )
        .unwrap();
        // Build 4: Uninitialized (legacy revision with valid empty parts digest, no unit set)
        conn.execute(
            "INSERT INTO build_profiles(id, tenant_id, name) VALUES(4, 'default', 'Uninit Plan')",
            [],
        )
        .unwrap();
        // Build 5: Integrity (revision with invalid digest)
        conn.execute(
            "INSERT INTO build_profiles(id, tenant_id, name) VALUES(5, 'default', 'Integrity Plan')",
            [],
        )
        .unwrap();
        // Build 6: Archived (excluded from active plans)
        conn.execute(
            "INSERT INTO build_profiles(id, tenant_id, name, archived_at) VALUES(6, 'default', 'Archived Plan', '2026-11-01T00:00:00.000Z')",
            [],
        )
        .unwrap();

        for (rev_id, profile_id, digest) in [(10, 4, empty_digest.as_str()), (11, 5, "corrupt")] {
            conn.execute(
                "INSERT INTO plan_revisions(id, tenant_id, profile_id, revision_number, provenance_kind, digest_format, snapshot_digest, created_by, accepted_by, created_at, accepted_at) \
                 VALUES(?1, 'default', ?2, 1, 'legacy', 'plan-revision-parts-v1', ?3, 'u', 'u', '2026-11-01T00:00:00.000Z', '2026-11-01T00:00:00.000Z')",
                params![rev_id, profile_id, digest],
            )
            .unwrap();
            conn.execute(
                "UPDATE build_profiles SET accepted_plan_revision_id = ?1, accepted_plan_version = 1 WHERE id = ?2",
                params![rev_id, profile_id],
            )
            .unwrap();
        }
    });

    let client = owner.accepted_reads_with_policy(POLICY).unwrap();
    let first = client
        .read_metrics(
            Credential::Session(Secret::new("read-fixture-secret".into())),
            &IDLE,
            WAIT,
        )
        .unwrap();
    assert_eq!(
        first.plans,
        PlanProgressMetrics::Collected(vec![
            ActivePlanMetric {
                id: 1,
                name: "A \"quote\" \\path\nnext".into(),
                state: PlanMetricState::Ready { remaining_units: 1 },
            },
            ActivePlanMetric {
                id: 2,
                name: "Empty Plan".into(),
                state: PlanMetricState::Empty,
            },
            ActivePlanMetric {
                id: 3,
                name: "Dirty Plan".into(),
                state: PlanMetricState::CompatibilityDirty,
            },
            ActivePlanMetric {
                id: 4,
                name: "Uninit Plan".into(),
                state: PlanMetricState::Uninitialized,
            },
            ActivePlanMetric {
                id: 5,
                name: "Integrity Plan".into(),
                state: PlanMetricState::Integrity,
            },
        ])
    );

    // Completing part 2 brings Ready remaining_units down to 0.
    with_connection(directory.path(), |conn| {
        conn.execute(
            "UPDATE print_progress SET completed = 1 WHERE part_id = 2",
            [],
        )
        .unwrap();
    });
    let second = client.read_metrics(cred, &IDLE, WAIT).unwrap();
    let PlanProgressMetrics::Collected(plans) = second.plans else {
        panic!("expected collected plans");
    };
    assert_eq!(
        plans[0].state,
        PlanMetricState::Ready { remaining_units: 0 }
    );
    owner.shutdown().unwrap();
}

#[test]
fn plan_progress_reports_unavailable_without_failing_other_metrics() {
    let (directory, owner) = opened(Limits::default());
    let token = first_session(&owner);
    with_connection(directory.path(), |conn| {
        let tx = conn.unchecked_transaction().unwrap();
        for idx in 1..=(MAX_ACTIVE_PLANS + 1) {
            tx.execute(
                "INSERT INTO build_profiles(id, tenant_id, name) VALUES(?1, 'default', ?2)",
                params![idx as i64, format!("Plan {idx}")],
            )
            .unwrap();
        }
        tx.execute(
            "INSERT INTO print_jobs(id, tenant_id, profile_id, printer_id, material, status, filament_consumed_g, at) \
             VALUES('j1', 'default', 1, 'p1', 'PLA', 'sent', 15, '2026-11-12T08:00:00.000Z')",
            [],
        )
        .unwrap();
        tx.commit().unwrap();
    });

    let client = owner.accepted_reads_with_policy(POLICY).unwrap();
    let metrics = client
        .read_metrics(Credential::Session(Secret::new(token)), &IDLE, WAIT)
        .unwrap();
    assert_eq!(metrics.plans, PlanProgressMetrics::Unavailable);
    assert_eq!(metrics.print_jobs.sent.len(), 1);
    assert_eq!(metrics.print_jobs.filament_consumed_g, 15.0);
}

#[test]
fn farm_module_gate_isolates_plan_overrides_and_fails_closed_on_corrupt_settings() {
    let (directory, owner) = opened(Limits::default());
    let token = first_session(&owner);
    let client = owner.accepted_reads_with_policy(POLICY).unwrap();
    let session = || Credential::Session(Secret::new(token.clone()));

    with_connection(directory.path(), |conn| {
        conn.execute(
            "INSERT INTO build_profiles(id, tenant_id, name) VALUES(1, 'default', 'Metrics')",
            [],
        )
        .unwrap();
        set_setting(
            conn,
            "default",
            "feature_toggles:plan:1",
            r#"{"farm":true}"#,
        );
    });
    let off = client.read_metrics(session(), &IDLE, WAIT).unwrap();
    assert!(matches!(off.farm, FarmMetrics::Disabled));

    for bad in [
        "",
        "{",
        "[]",
        "null",
        r#"{"farm":null}"#,
        r#"{"farm":0}"#,
        r#"{"farm":"true"}"#,
        r#"{"farm":true,"orders":0}"#,
    ] {
        with_connection(directory.path(), |conn| {
            set_setting(conn, "default", "feature_toggles", bad);
        });
        let err = client.read_metrics(session(), &IDLE, WAIT);
        assert!(
            matches!(err, Err(MetricsError::InvalidFeatureToggles)),
            "expected InvalidFeatureToggles for {bad:?}"
        );
    }

    with_connection(directory.path(), |conn| {
        set_setting(
            conn,
            "default",
            "feature_toggles",
            r#"{"farm":true,"future":{"nested":[null]}}"#,
        );
        set_setting(
            conn,
            "default",
            "feature_toggles:plan:1",
            r#"{"farm":false}"#,
        );
        set_setting(conn, "other", "feature_toggles", "broken");
        let fleet = json!([
            {"id": "p-idle", "name": "Idle", "integration_id": "m1"},
            {"id": "p-complete", "name": "Complete", "integration_id": "m2"},
            {"id": "p-printing", "name": "Printing", "integration_id": "m3"},
            {"id": "p-paused", "name": "Paused", "integration_id": "m4"},
            {"id": "p-error", "name": "Error", "integration_id": "m5"},
            {"id": "p-offline", "name": "Offline", "integration_id": "m6"},
            {"id": "p-unknown", "name": "Unknown", "integration_id": "m7"},
            {"id": "p-unavail", "name": "Unavail", "integration_id": "m8"},
            {"id": "p-disabled", "name": "Disabled", "integration_id": "m9"},
            {"id": "p-no-host", "name": "NoHost"}
        ]);
        let integrations = Value::Array(
            (1..=9)
                .map(|idx| {
                    json!({
                        "id": format!("m{idx}"),
                        "type": "moonraker",
                        "config": {
                            "base_url": format!("http://p{idx}.invalid"),
                            "enabled": idx != 9
                        }
                    })
                })
                .collect(),
        );
        set_setting(conn, "default", "printer.fleet", &fleet.to_string());
        set_setting(conn, "default", "integrations", &integrations.to_string());
    });

    let on = client.read_metrics(session(), &IDLE, WAIT).unwrap();
    let FarmMetrics::Enabled(farm) = on.farm else {
        panic!("expected FarmMetrics::Enabled");
    };
    let seen = |state: HostState| Observation::Seen {
        state,
        progress_percent: None,
        filename: None,
        last_heard_at: None,
        remaining_seconds: None,
        state_since: None,
    };
    let counts =
        farm.host_counts(
            |integration: &PrinterIntegration| match integration.id.as_str() {
                "m1" => seen(HostState::Idle),
                "m2" => seen(HostState::Complete),
                "m3" => seen(HostState::Printing),
                "m4" => seen(HostState::Paused),
                "m5" => seen(HostState::Error),
                "m6" => seen(HostState::Offline),
                "m7" => seen(HostState::Unknown),
                "m8" => Observation::Unavailable,
                other => panic!("unexpected observation for {other}"),
            },
        );
    assert_eq!(counts, (2, 2));
}
