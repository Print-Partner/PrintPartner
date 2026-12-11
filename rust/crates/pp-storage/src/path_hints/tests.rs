use super::*;
use crate::{
    Limits, WriterOwner,
    auth::{AuthPolicy, FirstUserTenant, RegistrationPolicy, Secret, SessionTenantPolicy},
    build_graph::{BuildCommand, BuildName, BuildOutcome},
    manifest_options::observation::{self, observe},
    read_model::Credential,
    working_drafts::observation::{
        CatalogPurpose, DocumentRead, DraftReads, OwnedCatalogReadRequest, PreparationBudget,
        PreparationLimits,
    },
    write::test_support::{WAIT, first_session, opened},
};
use pp_domain::PositiveId;
use rusqlite::Connection;
use std::sync::atomic::AtomicBool;

const POLICY: AuthPolicy = AuthPolicy {
    registration: RegistrationPolicy::FirstAccountOnly,
    session_tenant: SessionTenantPolicy::SingleAccountDefault,
    first_user: FirstUserTenant::NewUser,
};
fn cred(s: &str) -> Credential {
    Credential::Session(Secret::new(s.to_owned()))
}
fn is_conflict(r: Result<StoredPathHints, PathHintsError>, rev: u64) -> bool {
    matches!(r, Err(PathHintsError::Conflict { current_revision }) if current_revision == rev)
}
fn sample() -> PathHints {
    serde_json::from_value(serde_json::json!({
        "version": 1,
        "rules": [{ "path": "**/rail_mount.stl", "option_group": "rail_mounts", "variant_id": "printed_mount", "label": "Printed Mount" }]
    })).unwrap()
}

#[test]
fn lazy_shipped_default_and_crud_with_cas_and_zero_disk_writes() {
    let (dir, owner) = opened(Limits::default());
    let (s, ph, c) = (
        first_session(&owner),
        owner.path_hints(POLICY).unwrap(),
        AtomicBool::new(false),
    );
    let rep = |hints, rev| ph.replace(cred(&s), hints, rev, &c, WAIT);
    let imp = |doc, fmt, rev| ph.import_document(cred(&s), doc, fmt, rev, &c, WAIT);
    let rst = |rev| ph.reset_to_default(cred(&s), rev, &c, WAIT);

    let initial = ph.read(cred(&s), &c, WAIT).unwrap();
    assert!(initial.is_default && initial.revision == 0 && initial.updated_at.is_none());
    assert_eq!((initial.hints.version, initial.hints.rules.len()), (1, 3));
    assert_eq!(initial.hints.rules[0].option_group, "controller");

    assert!(is_conflict(rep(sample(), Some(1)), 0));
    let s1 = rep(sample(), Some(0)).unwrap();
    assert!(!s1.is_default && s1.revision == 1 && s1.updated_at.is_some() && s1.hints == sample());
    assert!(is_conflict(rep(PathHints::empty(), Some(0)), 1));

    let yaml = "version: 1\nrules:\n  - path: \"**/stealth/**\"\n    option_group: toolhead\n    variant_id: stealthburner\n";
    let s2 = imp(yaml, PathHintsDocumentFormat::Yaml, Some(1)).unwrap();
    assert!(s2.revision == 2 && s2.hints.rules.len() == 1 && s2.hints.rules[0].label.is_none());
    let json = serde_json::to_string(&sample()).unwrap();
    let s3 = imp(&json, PathHintsDocumentFormat::Auto, None).unwrap();
    assert!(s3.revision == 3 && ph.read(cred(&s), &c, WAIT).unwrap() == s3);
    assert!(is_conflict(rst(Some(2)), 3));
    assert_eq!(rst(Some(3)).unwrap(), initial);
    assert_eq!(ph.read(cred(&s), &c, WAIT).unwrap(), initial);
    assert!(!dir.path().join("path-hints.yaml").exists());
}

#[test]
fn validation_rejects_bad_versions_unknown_fields_blank_fields_and_oversized_docs() {
    let (dir, owner) = opened(Limits::default());
    let (s, ph, c) = (
        first_session(&owner),
        owner.path_hints(POLICY).unwrap(),
        AtomicBool::new(false),
    );
    let j = PathHintsDocumentFormat::Json;
    let y = PathHintsDocumentFormat::Yaml;
    for (doc, fmt, want) in [
        (r#"{"version":2,"rules":[]}"#, j, "version must be 1, got 2"),
        (r#"{"version":1}"#, j, "missing field `rules`"),
        (
            r#"{"version":1,"rules":[],"extra":true}"#,
            j,
            "unknown field `extra`",
        ),
        (
            "version: 1\nrules:\n  - path: a.stl\n    option_group: g\n    variant_id: v\n    confidence: high\n",
            y,
            "unknown field `confidence`",
        ),
        (
            "version: 1\nrules:\n  - path: \"  \"\n    option_group: g\n    variant_id: v\n",
            y,
            "blank field in rules.path",
        ),
        (
            "version: 1\nrules:\n  - path: a.stl\n    option_group: \"\"\n    variant_id: v\n",
            y,
            "blank field in rules.option_group",
        ),
        (
            "version: 1\nrules:\n  - path: a.stl\n    option_group: g\n    variant_id: \" \"\n",
            y,
            "blank field in rules.variant_id",
        ),
        (
            "version: 1\nrules:\n  - path: a.stl\n    option_group: g\n    variant_id: v\n    label: \"\"\n",
            y,
            "blank field in rules.label",
        ),
        (
            r#"{"version":1,"rules":[{"path":"a.stl","option_group":"g","variant_id":"v","label":null}]}"#,
            j,
            "invalid type: null",
        ),
        ("[]", y, "path hints root must be an object"),
    ] {
        let err = ph
            .import_document(cred(&s), doc, fmt, None, &c, WAIT)
            .unwrap_err()
            .to_string();
        assert!(err.contains(want), "{doc}: got {err}");
    }
    let mut over = PathHints::empty();
    for i in 0..=MAX_RULES {
        over.rules.push(PathHintRule {
            path: format!("parts/{i}.stl"),
            option_group: "g".into(),
            variant_id: format!("v_{i}"),
            label: None,
        });
    }
    assert!(matches!(
        over.validate(),
        Err(PathHintsValidationError::TooManyRules { .. })
    ));
    let huge = format!(
        r#"{{"version":1,"rules":[{{"path":"{}","option_group":"g","variant_id":"v"}}]}}"#,
        "x".repeat(MAX_PATH_HINTS_BYTES)
    );
    assert!(matches!(
        ph.import_document(cred(&s), &huge, j, None, &c, WAIT),
        Err(PathHintsError::TooLarge)
    ));
    assert!(!dir.path().join("path-hints.yaml").exists());
}

#[test]
fn schema_55_migration_rollback_and_side_schema_validation() {
    let (dir, owner) = opened(Limits::default());
    owner.shutdown().unwrap();
    let db = dir.path().join("print-partner.db");
    let exec = |q: &str| Connection::open(&db).unwrap().execute_batch(q).unwrap();
    let open_err = || {
        format!(
            "{:#}",
            WriterOwner::open(dir.path(), Limits::default())
                .err()
                .unwrap()
        )
    };
    exec(
        "DROP TABLE pairing_attempts; DROP TABLE pairing_codes; DROP TABLE path_hints; ALTER TABLE build_experiments DROP COLUMN promoted_at; ALTER TABLE printer_send_queue DROP COLUMN estimated_duration_seconds; ALTER TABLE printer_send_queue DROP COLUMN estimated_grams; ALTER TABLE printer_send_queue DROP COLUMN filament_color_id; ALTER TABLE print_link_grams DROP COLUMN estimated_duration_seconds; UPDATE app_settings SET value='54' WHERE tenant_id='default' AND key='schema_version';
         CREATE TRIGGER reject_schema55 BEFORE UPDATE OF value ON app_settings WHEN NEW.tenant_id='default' AND NEW.key='schema_version' AND NEW.value='55'
         BEGIN SELECT RAISE(ABORT, 'schema55 stamp rejected'); END;",
    );
    assert!(open_err().contains("schema55 stamp rejected"));
    assert!(dir.path().join("backups/pre-schema55.db").is_file());
    exec("DROP TRIGGER reject_schema55");
    let (owner, ready) = WriterOwner::open(dir.path(), Limits::default()).unwrap();
    assert_eq!(
        (ready.version, ready.previous_version),
        (crate::schema::CURRENT_VERSION, 54)
    );
    drop(owner);
    let conn = Connection::open(&db).unwrap();
    let bad_array = "INSERT INTO path_hints VALUES ('default', 1, '[]', '2026-01-01T00:00:00Z')";
    let bad_rev = "INSERT INTO path_hints VALUES ('default', 0, '{}', '2026-01-01T00:00:00Z')";
    assert!(conn.execute(bad_array, []).is_err() && conn.execute(bad_rev, []).is_err());
    drop(conn);
    exec("DROP TABLE path_hints");
    assert!(open_err().contains("Path hints schema mismatch"));
}

#[test]
fn source_reads_and_observation_prefer_sqlite_over_disk_yaml_and_fall_back_to_shipped() {
    let (dir, owner) = opened(Limits::default());
    let (s, builds) = (
        first_session(&owner),
        owner.build_graph_with_policy(POLICY).unwrap(),
    );
    let c = AtomicBool::new(false);
    for rel in [
        "repos/1/STLs/electronics/board.stl",
        "repos/1/STLs/custom/part.stl",
    ] {
        let p = dir.path().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b"solid p\nendsolid p\n").unwrap();
    }
    let BuildOutcome::Created { profile, .. } = builds
        .execute(
            cred(&s),
            BuildCommand::Create {
                name: BuildName::parse("Path Hints Test".into()).unwrap(),
                base_source: None,
            },
            Arc::new(AtomicBool::new(false)),
            WAIT,
        )
        .unwrap()
    else {
        panic!()
    };
    let build_id = PositiveId::new(profile.id as u64).unwrap();
    drop(builds);
    owner.shutdown().unwrap();
    Connection::open(dir.path().join("print-partner.db")).unwrap().execute_batch(&format!(
        "INSERT INTO projects (id, tenant_id, name, url, source_type, local_path, last_synced_at) VALUES (1, 'default', 'Example-Printer', 'https://example.invalid/base', 'github', '{}/repos/1', '2026-01-01T00:00:00Z');
         INSERT INTO profile_layers (tenant_id, profile_id, layer_order, layer_type, project_id) VALUES ('default', {}, 0, 'base', 1);",
        dir.path().display(), build_id.get()
    )).unwrap();

    let (owner, _) = WriterOwner::open(dir.path(), Limits::default()).unwrap();
    let (ph, reads) = (
        owner.path_hints(POLICY).unwrap(),
        owner.source_reads().unwrap(),
    );
    let mut budget = PreparationBudget::new(&c, PreparationLimits::default()).unwrap();
    let req = |purpose| OwnedCatalogReadRequest {
        tenant: Some("default".into()),
        purpose,
    };
    let DocumentRead::Bytes(shipped) = reads
        .read_catalog_document(&req(CatalogPurpose::ShippedHintsFirst), &mut budget)
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(shipped, SHIPPED_HINTS_YAML);

    std::fs::write(dir.path().join("path-hints.yaml"), "version: 1\nrules:\n  - path: \"**/custom/**\"\n    option_group: disk_only\n    variant_id: disk_v\n").unwrap();
    let sqlite_hints = PathHints {
        version: 1,
        rules: vec![PathHintRule {
            path: "**/custom/**".into(),
            option_group: "sqlite_group".into(),
            variant_id: "sqlite_v".into(),
            label: Some("SQLite Variant".into()),
        }],
    };
    ph.replace(cred(&s), sqlite_hints, Some(0), &c, WAIT)
        .unwrap();
    let DocumentRead::Bytes(from_reads) = reads
        .read_catalog_document(&req(CatalogPurpose::ShippedHintsFirst), &mut budget)
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(
        serde_json::from_slice::<PathHints>(&from_reads)
            .unwrap()
            .rules[0]
            .option_group,
        "sqlite_group"
    );
    assert!(matches!(
        reads
            .read_catalog_document(&req(CatalogPurpose::CustomHints), &mut budget)
            .unwrap(),
        DocumentRead::Missing
    ));

    let mut checkout = owner.client().reader(WAIT).unwrap();
    let tx = checkout.connection.as_mut().unwrap().transaction().unwrap();
    let captured = observation::capture(&tx, "default", build_id.get() as i64)
        .unwrap()
        .unwrap();
    drop(tx);
    drop(checkout);
    let observed = observe(&captured, Some(&reads), &mut budget).unwrap();
    let names: Vec<_> = observed
        .builder
        .merged_option_groups
        .iter()
        .filter_map(|(k, _)| k.0.as_scalar())
        .collect();
    assert!(
        names.contains(&"sqlite_group".to_owned())
            && !names.contains(&"disk_only".to_owned())
            && !names.contains(&"controller".to_owned())
    );
}

#[test]
fn shipped_default_validates_non_empty_rules() {
    let hints = PathHints::shipped_default();
    hints.validate().unwrap();
    assert!(!hints.rules.is_empty());
}
