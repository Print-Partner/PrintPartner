use super::*;
use crate::{
    Limits, WriterOwner,
    auth::{AuthPolicy, FirstUserTenant, RegistrationPolicy, Secret, SessionTenantPolicy},
    build_graph::{BuildCommand, BuildName, BuildOutcome},
    read_model::Credential,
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
fn is_conflict(r: Result<StoredKitCatalog, KitCatalogError>, rev: u64) -> bool {
    matches!(r, Err(KitCatalogError::Conflict { current_revision }) if current_revision == rev)
}
fn sample() -> KitCatalog {
    serde_json::from_value(serde_json::json!({
        "version": 1,
        "bases": { "example_printer": { "label": "Example Printer", "source_name": "Example-Printer", "printer_family": "corexy", "default_addons": ["Example-Toolhead"], "compatible_addons": ["toolhead"] } },
        "addon_categories": { "toolhead": { "label": "Toolhead", "rule": "pick_one", "replaces_slot": "toolhead", "sources": [{ "name": "Example-Toolhead", "variant_id": "example_toolhead", "compatible_bases": ["example_printer"] }] } },
        "stack_presets": { "example_kit": { "label": "Example Kit", "base": "example_printer", "base_tag": "v1.0", "addon_sources": ["Example-Toolhead"], "default_selections": { "toolhead": "example_toolhead", "extras": ["skirt", "panel"] } } }
    })).unwrap()
}

#[test]
fn lazy_shipped_default_and_crud_with_cas_and_zero_disk_writes() {
    let (dir, owner) = opened(Limits::default());
    let (s, kc, c) = (
        first_session(&owner),
        owner.kit_catalog(POLICY).unwrap(),
        AtomicBool::new(false),
    );
    let rep = |cat, rev| kc.replace(cred(&s), cat, rev, &c, WAIT);
    let imp = |doc, fmt, rev| kc.import_document(cred(&s), doc, fmt, rev, &c, WAIT);
    let rst = |rev| kc.reset_to_default(cred(&s), rev, &c, WAIT);

    let initial = kc.read(cred(&s), &c, WAIT).unwrap();
    assert!(initial.is_default && initial.revision == 0 && initial.updated_at.is_none());
    assert_eq!(initial.catalog.addon_categories.len(), 10);
    assert!(is_conflict(rep(sample(), Some(1)), 0));
    let s1 = rep(sample(), Some(0)).unwrap();
    assert!(
        !s1.is_default && s1.revision == 1 && s1.updated_at.is_some() && s1.catalog == sample()
    );
    assert!(is_conflict(rep(KitCatalog::empty(), Some(0)), 1));
    let yaml = include_str!("../../tests/fixtures/kit-workspace/kit-catalog.yaml");
    let s2 = imp(yaml, CatalogDocumentFormat::Yaml, Some(1)).unwrap();
    assert!(s2.revision == 2 && s2.catalog.stack_presets.contains_key("example_kit_r2"));
    let json = serde_json::to_string(&sample()).unwrap();
    let s3 = imp(&json, CatalogDocumentFormat::Json, None).unwrap();
    assert!(s3.revision == 3 && kc.read(cred(&s), &c, WAIT).unwrap() == s3);
    assert!(is_conflict(rst(Some(2)), 3));
    assert_eq!(rst(Some(3)).unwrap(), initial);
    assert_eq!(kc.read(cred(&s), &c, WAIT).unwrap(), initial);
    for rel in [
        "kit-catalog.yaml",
        "kit-catalog.json",
        "manifests/kit-catalog.yaml",
        "manifests/kit-catalog.json",
    ] {
        assert!(!dir.path().join(rel).exists(), "unexpected disk file {rel}");
    }
}

#[test]
fn validation_caps_ids_and_cross_references() {
    for bad in ["", ".", "..", "has space", "bad/slash", &"a".repeat(65)] {
        assert!(CatalogId::parse(bad).is_err());
    }
    for good in ["a", "voron_2.4", "tool-head_1", &"a".repeat(64)] {
        assert!(CatalogId::parse(good).is_ok());
    }
    for (doc, want) in [
        (r#"{"version":2}"#, "version must be 1, got 2"),
        (
            r#"{"version":1,"stack_presets":{"p":{"base":"missing"}}}"#,
            "unknown base",
        ),
        (
            r#"{"version":1,"bases":{"b":{"source_name":"B","compatible_addons":["missing"]}}}"#,
            "unknown addon category",
        ),
        (
            r#"{"version":1,"addon_categories":{"c":{"sources":[{"name":"S","compatible_bases":["missing"]}]}}}"#,
            "unknown base",
        ),
        (
            r#"{"version":1,"bases":{"b":{"source_name":"B"}},"stack_presets":{"p":{"base":"b","default_selections":{"g":["x"," x "]}}}}"#,
            "duplicate selection",
        ),
        (
            r#"{"version":1,"bases":{"b":{"source_name":"  "}}}"#,
            "blank field in bases.source_name",
        ),
    ] {
        let err = serde_json::from_str::<KitCatalog>(doc)
            .unwrap()
            .validate()
            .unwrap_err()
            .to_string();
        assert!(err.contains(want), "{doc}: {err}");
    }
    let mut over = sample();
    let base: BaseEntry = serde_json::from_str(r#"{"source_name":"B"}"#).unwrap();
    for i in 0..=MAX_BASES {
        over.bases
            .insert(CatalogId::parse(&format!("b_{i}")).unwrap(), base.clone());
    }
    assert!(matches!(
        over.validate(),
        Err(KitCatalogValidationError::TooMany { kind: "bases", .. })
    ));
    let (_dir, owner) = opened(Limits::default());
    let (s, kc) = (first_session(&owner), owner.kit_catalog(POLICY).unwrap());
    let huge = format!(
        r#"{{"version":1,"bases":{{"b":{{"source_name":"{}"}}}}}}"#,
        "x".repeat(MAX_CATALOG_BYTES)
    );
    assert!(matches!(
        kc.import_document(
            cred(&s),
            &huge,
            CatalogDocumentFormat::Json,
            None,
            &AtomicBool::new(false),
            WAIT
        ),
        Err(KitCatalogError::TooLarge)
    ));
}

#[test]
fn schema_54_migration_rollback_and_side_schema_validation() {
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
        "DROP TABLE IF EXISTS pairing_attempts; DROP TABLE IF EXISTS pairing_codes; DROP TABLE IF EXISTS path_hints; DROP TABLE kit_catalogs; ALTER TABLE build_experiments DROP COLUMN promoted_at; ALTER TABLE printer_send_queue DROP COLUMN estimated_duration_seconds; ALTER TABLE printer_send_queue DROP COLUMN estimated_grams; ALTER TABLE printer_send_queue DROP COLUMN filament_color_id; ALTER TABLE print_link_grams DROP COLUMN estimated_duration_seconds; UPDATE app_settings SET value='53' WHERE tenant_id='default' AND key='schema_version';
         CREATE TRIGGER reject_schema54 BEFORE UPDATE OF value ON app_settings WHEN NEW.tenant_id='default' AND NEW.key='schema_version' AND NEW.value='54'
         BEGIN SELECT RAISE(ABORT, 'schema54 stamp rejected'); END;",
    );
    assert!(open_err().contains("schema54 stamp rejected"));
    assert!(dir.path().join("backups/pre-schema54.db").is_file());
    exec("DROP TRIGGER reject_schema54");
    let (owner, ready) = WriterOwner::open(dir.path(), Limits::default()).unwrap();
    assert_eq!(
        (ready.version, ready.previous_version),
        (crate::schema::CURRENT_VERSION, 53)
    );
    drop(owner);
    let conn = Connection::open(&db).unwrap();
    let bad_array = "INSERT INTO kit_catalogs VALUES ('default', 1, '[]', '2026-01-01T00:00:00Z')";
    let bad_rev = "INSERT INTO kit_catalogs VALUES ('default', 0, '{}', '2026-01-01T00:00:00Z')";
    assert!(conn.execute(bad_array, []).is_err() && conn.execute(bad_rev, []).is_err());
    drop(conn);
    exec("DROP TABLE kit_catalogs");
    assert!(open_err().contains("Kit catalog schema mismatch"));
}

#[test]
fn plan_history_and_mcp_addon_documents_prefer_sqlite_over_disk_yaml() {
    let (dir, owner) = opened(Limits::default());
    let (s, builds) = (
        first_session(&owner),
        owner.build_graph_with_policy(POLICY).unwrap(),
    );
    let c = AtomicBool::new(false);
    for (sub, body) in [
        ("repos/1/base.stl", b"solid b\nendsolid b\n"),
        ("repos/2/addon.stl", b"solid a\nendsolid a\n"),
    ] {
        let path = dir.path().join(sub);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    let cmd = BuildCommand::Create {
        name: BuildName::parse("Preset Test".into()).unwrap(),
        base_source: None,
    };
    let BuildOutcome::Created { profile, .. } = builds
        .execute(cred(&s), cmd, Arc::new(AtomicBool::new(false)), WAIT)
        .unwrap()
    else {
        panic!()
    };
    let build_id = PositiveId::new(profile.id as u64).unwrap();
    drop(builds);
    owner.shutdown().unwrap();

    Connection::open(dir.path().join("print-partner.db")).unwrap().execute_batch(&format!(
        "INSERT INTO projects (id, tenant_id, name, url, source_type, local_path, last_synced_at) VALUES
         (1, 'default', 'Example-Printer', 'https://example.invalid/base', 'github', '{}/repos/1', '2026-01-01T00:00:00Z'),
         (2, 'default', 'Example-Toolhead', 'https://example.invalid/addon', 'github', '{}/repos/2', '2026-01-01T00:00:00Z');
         INSERT INTO profile_layers (tenant_id, profile_id, layer_order, layer_type, project_id) VALUES ('default', {id}, 0, 'base', 1), ('default', {id}, 1, 'addon', 2);",
        dir.path().display(), dir.path().display(), id = build_id.get(),
    )).unwrap();

    let (owner, _) = WriterOwner::open(dir.path(), Limits::default()).unwrap();
    let kc = owner.kit_catalog(POLICY).unwrap();
    let reads = owner.accepted_reads_with_policy(POLICY).unwrap();
    let builds = owner.build_graph_with_policy(POLICY).unwrap();
    let preset = || {
        reads
            .plan_history(cred(&s), build_id, None, &c, WAIT)
            .unwrap()
            .0
            .unwrap()
            .inferred_stack_preset
    };
    assert_eq!(preset(), None);
    assert_eq!(
        builds.mcp_addon_documents()["catalog"]["bases"],
        serde_json::json!({})
    );

    std::fs::write(dir.path().join("kit-catalog.yaml"), "version: 1\nbases:\n  disk:\n    source_name: Example-Printer\nstack_presets:\n  disk_p:\n    base: disk\n    addon_sources: [Example-Toolhead]\n").unwrap();
    kc.replace(cred(&s), sample(), Some(0), &c, WAIT).unwrap();
    assert_eq!(preset().as_deref(), Some("example_kit"));
    let docs = builds.mcp_addon_documents();
    assert!(docs["catalog"]["bases"]["example_printer"].is_object());
    assert_eq!(
        docs["catalog"]["addon_categories"]["toolhead"]["replaces_slot"],
        "toolhead"
    );
}

#[test]
fn shipped_default_validates_non_empty_categories() {
    let catalog = KitCatalog::shipped_default();
    catalog.validate().unwrap();
    assert!(!catalog.addon_categories.is_empty());
}

#[test]
fn reference_catalog_imports_with_printer_families_and_v24_presets() {
    let shipped = KitCatalog::shipped_default();
    assert!(shipped.bases.is_empty() && shipped.stack_presets.is_empty());
    let yaml = include_str!("../../../../../docs/kit-catalog.yaml");
    let parsed = parse_document(yaml, CatalogDocumentFormat::Yaml).unwrap();
    parsed.validate().unwrap();
    assert_eq!(parsed.bases.len(), 16);
    for (id, base) in &parsed.bases {
        let family = base.printer_family.as_deref().map(str::trim);
        assert!(
            family.is_some_and(|f| !f.is_empty()),
            "{id} has no printer_family"
        );
    }
    let family = |id: &str| parsed.bases[id].printer_family.as_deref();
    assert_eq!(family("ldo_voron_2.4"), family("voron_2.4"));
    assert_eq!(family("ldo_voron_trident"), Some("voron_trident"));
    assert_eq!(family("west3d_micron"), Some("micron"));

    let (_dir, owner) = opened(Limits::default());
    let (s, kc, builds) = (
        first_session(&owner),
        owner.kit_catalog(POLICY).unwrap(),
        owner.build_graph_with_policy(POLICY).unwrap(),
    );
    let c = AtomicBool::new(false);
    let before = builds.mcp_addon_documents();
    assert_eq!(before["catalog"]["bases"], serde_json::json!({}));
    assert_eq!(before["catalog"]["stack_presets"], serde_json::json!({}));
    let stored = kc
        .import_document(
            cred(&s),
            yaml,
            CatalogDocumentFormat::Yaml,
            Some(0),
            &c,
            WAIT,
        )
        .unwrap();
    assert!(stored.revision == 1 && !stored.is_default && stored.catalog == parsed);
    let docs = builds.mcp_addon_documents();
    for preset in ["voron_2.4_stock_sb_tap", "ldo_2.4_sb_tap"] {
        assert!(
            docs["catalog"]["stack_presets"][preset].is_object(),
            "{preset}"
        );
    }
    assert_eq!(
        docs["catalog"]["stack_presets"].as_object().unwrap().len(),
        2
    );
    assert_eq!(
        docs["catalog"]["bases"]["ldo_voron_trident"]["printer_family"],
        "voron_trident"
    );
    assert_eq!(
        docs["default_catalog"]["bases"],
        serde_json::json!({}),
        "the shipped default stays taxonomy-only"
    );
}

mod preset_overrides;
