//! RET-05 historical data formats readability fixture suite (GRE-2090 / GRE-1115).
//!
//! Proves without a Node binary, Node runtime, or `web/apps/server` tree that:
//! - A pre-cutover Node data directory (database, Sources, Builds, Plans, Plates,
//!   Required units, Checkoff, send queue, board rows, API keys, `kit-catalog.yaml`,
//!   `path-hints.yaml`, and `custom_filaments.json`) imports leaving the source
//!   byte-for-byte unchanged, opens under Rust-only `WriterOwner` + restart,
//!   preserves Builds/IDs/history, and never dispatches a printer send.
//! - Historical schemas 31 through 34 built from pinned `data/historical/schema-*.ts`
//!   import cleanly and open in Rust storage clients.
//! - Node format-1 and format-2 `full` backup archives import cleanly and database-only
//!   archives are refused without leaving a Rust marker.
//! - Out-of-range schema versions (`< 31`, `> NODE_SCHEMA`, and `> RUST_SCHEMA`)
//!   are refused leaving the source byte-for-byte unchanged.

use base64::Engine;
use flate2::{Compression, write::GzEncoder};
use pp_storage::{
    Limits, WriterOwner, archive,
    auth::{AuthPolicy, FirstUserTenant, RegistrationPolicy, Secret, SessionTenantPolicy},
    build_graph::{BuildCommand, BuildOutcome, PositiveId},
    import::{ImportError, import},
    ownership_marker::{self, MarkerState, WriterGate},
    read_model::{
        AcceptedRead, Credential,
        farm::{CheckoffResultState, Observation, SendState},
        history::{EntryType, Outcome as HistoryOutcome, Request as HistoryRequest},
    },
    send_queue::{INTERRUPTED_ERROR, NOT_STARTED_ERROR},
    versions::{IncompatibleSchema, NODE_SCHEMA, OLDEST_UPGRADABLE, RUST_SCHEMA},
};
use pp_testkit::{Fixture, Installation, node_schema, private_temp_dir, snapshot};
use rusqlite::{Connection, OptionalExtension};
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};
use tar::{Builder, Header};
use tempfile::TempDir;

const WAIT: Duration = Duration::from_secs(5);
const RAW_API_KEY: &str = "pp_live_ret05_synthetic_key_0123456789";
const SNAPSHOT_FILE: &str = ".printpartner-source-snapshot.json";
const PLAN_DIGEST: &str = "bac2028fe05e303f3c0ff3b2af25b0ebc978bad83e7644320c381e9febadc876";
const TOKEN_INCLUDED: &str = "ppu_574c8d5f92624f029e21705a8ebb8a1b";
const TOKEN_EXCLUDED: &str = "ppu_827108f7baf3a2f3461d20c24e85822e";

fn policy() -> AuthPolicy {
    AuthPolicy {
        registration: RegistrationPolicy::Open,
        session_tenant: SessionTenantPolicy::AccountTenant,
        first_user: FirstUserTenant::NewUser,
    }
}

fn api_credential() -> Credential {
    Credential::ApiKey {
        routed_tenant: "default".into(),
        secret: Secret::new(RAW_API_KEY.into()),
    }
}

fn legacy_api_keys_json() -> String {
    let legacy = base64::engine::general_purpose::STANDARD.encode(RAW_API_KEY);
    json!([{
        "id": "key_ret05_synthetic",
        "keyHash": legacy,
        "createdAt": "2026-10-02T00:00:00.000Z",
        "lastUsedAt": null,
        "expiresAt": null,
        "isActive": true,
    }])
    .to_string()
}

fn snapshot_manifest_json(revision_key: &str) -> String {
    json!({
        "version": 1,
        "upstreamRevisionKey": revision_key,
        "manifestDigest": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "selection": {
            "maxStlFiles": 0,
            "maxDocumentationBytes": 0,
            "omittedFiles": []
        },
        "files": []
    })
    .to_string()
}

fn put_setting(connection: &Connection, key: &str, value: &str) {
    connection
        .execute(
            "INSERT INTO app_settings (tenant_id, key, value) VALUES ('default', ?1, ?2)
             ON CONFLICT(tenant_id, key) DO UPDATE SET value = excluded.value",
            (key, value),
        )
        .unwrap();
}

fn write_custom_filaments_and_hints(root: &Path, include_kit_catalog: bool) {
    fs::write(
        root.join("custom_filaments.json"),
        r##"{"filaments":[{"id":"custom-bench-red","display_name":"Bench Red","product_line":"Custom","hex":"#cc3322"}]}"##,
    )
    .unwrap();
    fs::write(
        root.join("path-hints.yaml"),
        "version: 1\nrules:\n  - path: \"**/rail_mount.stl\"\n    option_group: rail_mounts\n    variant_id: printed_mount\n    label: Printed Mount\n",
    )
    .unwrap();
    if include_kit_catalog {
        fs::create_dir_all(root.join("manifests")).unwrap();
        fs::write(
            root.join("manifests/kit-catalog.yaml"),
            include_str!("fixtures/kit-workspace/kit-catalog.yaml"),
        )
        .unwrap();
    }
}

fn open_rust_marked(dest: &Path) -> (WriterOwner, u64) {
    assert!(
        matches!(ownership_marker::inspect(dest), MarkerState::Valid(_)),
        "expected valid Rust ownership marker in {}",
        dest.display()
    );
    let (owner, ready) =
        WriterOwner::open_with_gate(dest, Limits::default(), WriterGate::SwitchOn).unwrap();
    assert_eq!(ready.version, RUST_SCHEMA);
    (owner, ready.version)
}

fn count_rows(connection: &Connection, sql: &str) -> i64 {
    connection.query_row(sql, [], |row| row.get(0)).unwrap()
}

fn seed_pre_cutover_files(root: &Path) -> (PathBuf, PathBuf) {
    let db_path = root.join(archive::DATABASE_FILE);
    fs::write(&db_path, include_bytes!("fixtures/accepted-plate-node.db")).unwrap();

    let rev_dir = root.join("repos/1/revisions/accepted");
    fs::create_dir_all(&rev_dir).unwrap();
    fs::write(
        rev_dir.join(SNAPSHOT_FILE),
        snapshot_manifest_json("accepted"),
    )
    .unwrap();
    fs::write(rev_dir.join("manifest.yaml"), "parts: []\n").unwrap();
    fs::write(rev_dir.join("included.stl"), b"solid included\nendsolid\n").unwrap();
    fs::write(rev_dir.join("excluded.stl"), b"solid excluded\nendsolid\n").unwrap();

    let exports = root.join("exports");
    fs::create_dir_all(&exports).unwrap();
    for file in ["part.3mf", "queued.3mf", "done.3mf"] {
        fs::write(exports.join(file), format!("synthetic-{file}")).unwrap();
    }
    write_custom_filaments_and_hints(root, true);
    (rev_dir, exports)
}

fn seed_pre_cutover_settings(connection: &Connection, exports: &Path) {
    put_setting(
        connection,
        "printer.fleet",
        &json!([{
            "id": "fixture",
            "name": "Fixture Printer",
            "integration_id": "fixture",
            "bed_width_mm": "250"
        }])
        .to_string(),
    );
    put_setting(
        connection,
        "integrations",
        &json!([{
            "id": "fixture",
            "type": "moonraker",
            "name": "Fixture Moonraker",
            "config": {
                "base_url": "http://printer.invalid:7125",
                "enabled": true,
                "api_key": "synthetic-moonraker-key"
            },
            "created_at": "2026-10-02T00:00:00.000Z",
            "updated_at": "2026-10-02T00:00:00.000Z"
        }])
        .to_string(),
    );
    put_setting(
        connection,
        "printer.send_queue",
        &json!([
            {
                "id": "job1",
                "filename": "part.3mf",
                "artifact_path": exports.join("part.3mf"),
                "printer_id": "fixture",
                "profile_id": 1,
                "state": "sending",
                "created_at": "2026-10-05T19:00:00.000Z",
                "updated_at": "2026-10-05T19:00:00.000Z"
            },
            {
                "id": "job2",
                "filename": "queued.3mf",
                "artifact_path": exports.join("queued.3mf"),
                "printer_id": "fixture",
                "profile_id": "1",
                "state": "queued",
                "created_at": "2026-10-05T19:10:00.000Z",
                "updated_at": "2026-10-05T19:10:00.000Z"
            },
            {
                "id": "job3",
                "filename": "done.3mf",
                "artifact_path": exports.join("done.3mf"),
                "printer_id": "fixture",
                "profile_id": 1,
                "state": "done",
                "created_at": "2026-10-05T19:20:00.000Z",
                "updated_at": "2026-10-05T19:25:00.000Z"
            }
        ])
        .to_string(),
    );
    put_setting(
        connection,
        "printer.unattributed_prints",
        &json!([{
            "id": "u1",
            "integration_id": "fixture",
            "printer_id": "fixture",
            "filename": "unmatched.gcode",
            "completed_at": "2026-10-03T12:00:00.000Z"
        }])
        .to_string(),
    );
    put_setting(connection, "api_keys_v1", &legacy_api_keys_json());
}

fn seed_pre_cutover_history_and_board(connection: &Connection) {
    connection
        .execute_batch(
            "INSERT INTO plan_snapshots (id, tenant_id, profile_id, name, created_at, source, payload_json)
               VALUES (10, 'default', 1, 'Before cutover', '2026-10-02T20:00:00.000Z', 'pre_apply', '{\"accepted_plan_revision_id\":1}');
             INSERT INTO plan_decisions (id, tenant_id, profile_id, created_at, actor, kind, params_json, label, summary, result_json)
               VALUES (10, 'default', 1, '2026-10-02T20:05:00.000Z', 'assistant', 'choice', '{}', 'Keep base', 'Verified fit', '{}');
             INSERT INTO print_jobs (id, tenant_id, profile_id, filename, at, link_id)
               VALUES ('print-job-10', 'default', 1, 'part.3mf', '2026-10-05T20:00:00.000Z', 'link1');
             INSERT INTO print_job_parts (id, tenant_id, job_id, at, profile_id, part_id, unit_index, result)
               VALUES ('print-part-10', 'default', 'print-job-10', '2026-10-05T20:00:00.000Z', 1, 2, 0, 'confirmed');
             INSERT INTO board_posts (id, author_user_id, caption, title, cover_url, snapshot_json, created_at)
               VALUES ('post-1', 'default', 'Ready for M4 cutover', 'Pre-cutover kit', NULL, '{\"version\":1}', '2026-10-05T21:00:00.000Z');
             INSERT INTO board_comments (id, post_id, author_user_id, body, created_at)
               VALUES ('comment-1', 'post-1', 'default', 'Looks solid', '2026-10-05T21:05:00.000Z');",
        )
        .unwrap();
}

/// Builds a disposable pre-cutover Node schema-34 installation seeded from
/// `accepted-plate-node.db` plus fleet, integration, send queue, checkoff,
/// unmatched print, snapshots, decisions, print jobs, board rows, legacy API
/// keys, source snapshot files, exports, kit catalog, path hints, and custom filaments.
fn build_pre_cutover_directory() -> TempDir {
    let dir = private_temp_dir(None).unwrap();
    let root = dir.path();
    let (rev_dir, exports) = seed_pre_cutover_files(root);
    let connection = Connection::open(root.join(archive::DATABASE_FILE)).unwrap();
    connection
        .execute(
            "UPDATE projects SET local_path = ?1 WHERE id = 1",
            [rev_dir.to_string_lossy().as_ref()],
        )
        .unwrap();
    seed_pre_cutover_settings(&connection, &exports);
    seed_pre_cutover_history_and_board(&connection);
    dir
}

fn assert_pre_cutover_build_and_plan(owner: &WriterOwner) {
    let auth_policy = policy();
    let cancelled = AtomicBool::new(false);

    let build_out = owner
        .build_graph_with_policy(auth_policy)
        .unwrap()
        .execute(
            api_credential(),
            BuildCommand::Read {
                build: PositiveId::new(1).unwrap(),
            },
            Arc::new(AtomicBool::new(false)),
            WAIT,
        )
        .unwrap();
    let BuildOutcome::Read { profile } = build_out else {
        panic!("expected BuildOutcome::Read");
    };
    assert_eq!(profile.id, 1);
    assert_eq!(profile.name, "Tracked operational Build");

    let batch = owner
        .accepted_reads_with_policy(auth_policy)
        .unwrap()
        .read_checkoff_units(api_credential(), 1, &cancelled, WAIT)
        .unwrap();
    assert_eq!(batch.builds.len(), 1);
    let AcceptedRead::Ready { snapshot } = &batch.builds[0].accepted else {
        panic!(
            "expected AcceptedRead::Ready, got {:?}",
            batch.builds[0].accepted
        );
    };
    assert_eq!(snapshot.profile.id, 1);
    assert_eq!(snapshot.revision_id, 1);
    assert_eq!(snapshot.revision_digest, PLAN_DIGEST);
    let tokens: Vec<&str> = snapshot
        .parts
        .iter()
        .flat_map(|part| part.units.iter().map(|unit| unit.token.as_str()))
        .collect();
    assert!(tokens.contains(&TOKEN_INCLUDED), "{tokens:?}");
    assert!(tokens.contains(&TOKEN_EXCLUDED), "{tokens:?}");
    let (plate_rev, placed) = batch.plates.as_ref().expect("head plates must be present");
    assert_eq!(*plate_rev, 1);
    assert_eq!(
        placed.get(TOKEN_INCLUDED),
        Some(&("fixture-plate".into(), 1, "Fixture Printer".into()))
    );
}

fn assert_pre_cutover_history(owner: &WriterOwner) {
    let HistoryOutcome::Page(page) = owner
        .build_history(policy())
        .unwrap()
        .read(
            api_credential(),
            HistoryRequest {
                build: Some(PositiveId::new(1).unwrap()),
                cursor: None,
                limit: 50,
            },
            Arc::new(AtomicBool::new(false)),
            WAIT,
        )
        .unwrap()
    else {
        panic!("expected HistoryOutcome::Page");
    };
    assert_eq!(page.plan_id, 1);
    let kinds: Vec<EntryType> = page.entries.iter().map(|e| e.kind).collect();
    for expected in [
        EntryType::Revision,
        EntryType::Snapshot,
        EntryType::Decision,
        EntryType::CheckoffBurst,
        EntryType::Send,
    ] {
        assert!(
            kinds.contains(&expected),
            "missing {expected:?} in {kinds:?}"
        );
    }
    let snapshot_entry = page
        .entries
        .iter()
        .find(|entry| entry.kind == EntryType::Snapshot)
        .unwrap();
    assert_eq!(snapshot_entry.restorable, Some(true));
}

fn assert_pre_cutover_farm(owner: &WriterOwner) {
    let farm = owner
        .farm_reads(policy())
        .unwrap()
        .read(api_credential(), Arc::new(AtomicBool::new(false)), WAIT)
        .unwrap();
    let printers = farm.printers(|_| Observation::NotWatched).printers;
    assert_eq!(printers.len(), 1);
    assert_eq!(
        (printers[0].id.as_str(), printers[0].name.as_str()),
        ("fixture", "Fixture Printer")
    );

    let results = farm.checkoff().results;
    assert_eq!(results.len(), 1);
    assert_eq!(
        (results[0].id.as_str(), results[0].state),
        ("link1", CheckoffResultState::AwaitingVerify)
    );

    let unmatched = farm.unmatched().prints;
    assert_eq!(unmatched.len(), 1);
    assert_eq!(unmatched[0].id, "u1");

    let queue = farm.send_queue().items;
    let summary: Vec<(&str, SendState, bool, bool, Option<&str>)> = queue
        .iter()
        .map(|item| {
            (
                item.id.as_str(),
                item.state,
                item.outcome_unknown,
                item.upload_job_id.is_some(),
                item.error.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            (
                "job1",
                SendState::Error,
                true,
                false,
                Some(INTERRUPTED_ERROR)
            ),
            (
                "job2",
                SendState::Error,
                false,
                false,
                Some(NOT_STARTED_ERROR)
            ),
            ("job3", SendState::Done, false, false, None),
        ]
    );
}

fn assert_pre_cutover_configs(owner: &WriterOwner, expect_custom_configs: bool) {
    let auth_policy = policy();
    let cancelled = AtomicBool::new(false);

    let catalog = owner
        .kit_catalog(auth_policy)
        .unwrap()
        .read(api_credential(), &cancelled, WAIT)
        .unwrap();
    let hints = owner
        .path_hints(auth_policy)
        .unwrap()
        .read(api_credential(), &cancelled, WAIT)
        .unwrap();
    let colors = owner
        .filaments_with_policy(auth_policy)
        .unwrap()
        .local_colors(api_credential(), WAIT)
        .unwrap();
    if expect_custom_configs {
        assert!(!catalog.is_default);
        assert!(catalog.catalog.bases.contains_key("example_printer"));
        assert!(!hints.is_default);
        assert_eq!(hints.hints.rules.len(), 1);
        assert_eq!(hints.hints.rules[0].option_group, "rail_mounts");
        assert!(colors.contains("Bench Red"), "{colors}");
        assert!(colors.contains("#cc3322"), "{colors}");
    } else {
        assert!(catalog.is_default);
        assert!(hints.is_default);
        assert_eq!(colors, "[]");
    }
}

fn assert_pre_cutover_db_invariants(
    dest: &Path,
    expect_rebased_local_path: bool,
    expect_rebased_artifacts: bool,
) {
    let db = Connection::open(dest.join(archive::DATABASE_FILE)).unwrap();
    assert_eq!(
        count_rows(
            &db,
            "SELECT COUNT(*) FROM durable_jobs WHERE kind = 'printer-upload'"
        ),
        0
    );
    let queue_setting: Option<String> = db
        .query_row(
            "SELECT value FROM app_settings WHERE key = 'printer.send_queue'",
            [],
            |r| r.get(0),
        )
        .optional()
        .unwrap();
    assert_eq!(queue_setting, None);
    assert_eq!(count_rows(&db, "SELECT COUNT(*) FROM sessions"), 0);
    assert_eq!(count_rows(&db, "SELECT COUNT(*) FROM board_posts"), 1);
    assert_eq!(count_rows(&db, "SELECT COUNT(*) FROM board_comments"), 1);

    let canonical_dest = dest.canonicalize().unwrap();
    if expect_rebased_local_path {
        let local_path: String = db
            .query_row("SELECT local_path FROM projects WHERE id = 1", [], |r| {
                r.get(0)
            })
            .unwrap();
        let rebased = PathBuf::from(&local_path);
        assert!(
            rebased.starts_with(canonical_dest.join("repos")),
            "{local_path}"
        );
        assert!(rebased.join("included.stl").is_file(), "{local_path}");
        assert!(rebased.join(SNAPSHOT_FILE).is_file(), "{local_path}");
    }
    if expect_rebased_artifacts {
        let artifact_paths: Vec<String> = db
            .prepare("SELECT artifact_path FROM printer_send_queue ORDER BY position")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(artifact_paths.len(), 3);
        for artifact in artifact_paths {
            assert!(
                Path::new(&artifact).starts_with(canonical_dest.join("exports")),
                "{artifact}"
            );
        }
    }
}

fn assert_pre_cutover_rust_open(
    dest: &Path,
    expect_rebased_local_path: bool,
    expect_rebased_artifacts: bool,
    expect_custom_configs: bool,
) {
    let (owner, _) = open_rust_marked(dest);
    assert_pre_cutover_build_and_plan(&owner);
    assert_pre_cutover_history(&owner);
    assert_pre_cutover_farm(&owner);
    assert_pre_cutover_configs(&owner, expect_custom_configs);
    owner.shutdown().unwrap();

    assert_pre_cutover_db_invariants(dest, expect_rebased_local_path, expect_rebased_artifacts);

    // Restart recovery reopens cleanly at RUST_SCHEMA with zero pending uploads.
    let (reopened, _) = open_rust_marked(dest);
    reopened.shutdown().unwrap();
}

#[test]
fn ret05_pre_cutover_directory_opens_in_rust_only_install_without_sending() {
    let source = build_pre_cutover_directory();
    let before = snapshot(source.path()).unwrap();

    let dest_parent = private_temp_dir(None).unwrap();
    let dest = dest_parent.path().join("rust-install");
    let report = import(source.path(), &dest).unwrap();

    assert_eq!(
        snapshot(source.path()).unwrap(),
        before,
        "import must leave pre-cutover source directory byte-for-byte unchanged"
    );
    assert!(report.complete, "{report}");
    assert_eq!(report.source_schema, 34);
    assert_eq!(report.schema, RUST_SCHEMA);

    assert_pre_cutover_rust_open(&dest, true, true, true);
}

fn seed_historical_schema_dir(version: u64, writer: fn(&Path) -> std::io::Result<()>) -> TempDir {
    let source = private_temp_dir(None).unwrap();
    let root = source.path();
    writer(&root.join(archive::DATABASE_FILE)).unwrap();

    let rev_dir = root.join("repos/1/revisions/hist-a");
    fs::create_dir_all(&rev_dir).unwrap();
    fs::write(
        rev_dir.join(SNAPSHOT_FILE),
        snapshot_manifest_json("hist-a"),
    )
    .unwrap();
    fs::write(rev_dir.join("part.stl"), b"solid h\nendsolid h\n").unwrap();
    let export_path = root.join("exports/queued.gcode");
    fs::create_dir_all(export_path.parent().unwrap()).unwrap();
    fs::write(&export_path, b"G28\n").unwrap();
    write_custom_filaments_and_hints(root, false);

    let connection = Connection::open(root.join(archive::DATABASE_FILE)).unwrap();
    connection
        .execute(
            "INSERT INTO users (id, email, display_name, is_admin, created_at)
               VALUES ('default', 'hist@example.test', 'Hist', 1, '2026-10-01T00:00:00.000Z')",
            [],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO sessions (id, user_id, expires_at) VALUES ('stale-sess', 'default', '2099-01-01T00:00:00.000Z')",
            [],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO projects (name, url, local_path) VALUES ('Hist Source', 'https://synthetic.invalid/hist', ?1)",
            [rev_dir.to_string_lossy().as_ref()],
        )
        .unwrap();
    if version >= 33 {
        connection
            .execute_batch(
                "INSERT INTO source_revisions (id, project_id, upstream_revision_key, manifest_digest, snapshot_locator, synced_at)
                   VALUES (1, 1, 'hist-a', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', '1/revisions/hist-a', '2026-10-01T00:00:00.000Z');
                 UPDATE projects SET current_source_revision_id = 1 WHERE id = 1;",
            )
            .unwrap();
    }
    connection
        .execute(
            "INSERT INTO build_profiles (id, name) VALUES (1, ?1)",
            [format!("Historical Schema {version} Build")],
        )
        .unwrap();
    connection
        .execute_batch(
            "INSERT INTO plan_snapshots (id, profile_id, name, created_at, source, payload_json)
               VALUES (1, 1, 'Initial snapshot', '2026-10-01T01:00:00.000Z', 'user', '{\"parts\":[]}');
             INSERT INTO plan_decisions (id, profile_id, created_at, actor, kind, params_json, label, summary, result_json)
               VALUES (1, 1, '2026-10-01T02:00:00.000Z', 'assistant', 'choice', '{}', 'Historical choice', 'Kept', '{}');
             INSERT INTO print_jobs (id, profile_id, filename, at)
               VALUES ('pj-1', 1, 'queued.gcode', '2026-10-01T03:00:00.000Z');
             INSERT INTO print_job_parts (id, job_id, at, profile_id, part_id, unit_index, result)
               VALUES ('pjp-1', 'pj-1', '2026-10-01T03:00:00.000Z', 1, 1, 0, 'confirmed');",
        )
        .unwrap();
    if version == 34 {
        connection
            .execute_batch(
                "INSERT INTO board_posts (id, author_user_id, caption, title, cover_url, snapshot_json, created_at)
                   VALUES ('bp-34', 'default', 'Schema 34 post', 'History', NULL, '{}', '2026-10-01T04:00:00.000Z');
                 INSERT INTO board_comments (id, post_id, author_user_id, body, created_at)
                   VALUES ('bc-34', 'bp-34', 'default', 'Preserved', '2026-10-01T04:05:00.000Z');",
            )
            .unwrap();
    }
    put_setting(
        &connection,
        "printer.fleet",
        r#"[{"id":"hist-printer","name":"Historical Printer","bed_width_mm":"220"}]"#,
    );
    put_setting(
        &connection,
        "printer.send_queue",
        &json!([{
            "id": "hist-q1",
            "filename": "queued.gcode",
            "artifact_path": export_path,
            "printer_id": "hist-printer",
            "profile_id": 1,
            "state": "queued",
            "created_at": "2026-10-01T05:00:00.000Z"
        }])
        .to_string(),
    );
    put_setting(&connection, "api_keys_v1", &legacy_api_keys_json());
    source
}

fn assert_historical_schema_imported(dest: &Path, version: u64) {
    let (owner, _) = open_rust_marked(dest);
    let auth_policy = policy();
    let cancelled = AtomicBool::new(false);

    let BuildOutcome::Read { profile } = owner
        .build_graph_with_policy(auth_policy)
        .unwrap()
        .execute(
            api_credential(),
            BuildCommand::Read {
                build: PositiveId::new(1).unwrap(),
            },
            Arc::new(AtomicBool::new(false)),
            WAIT,
        )
        .unwrap()
    else {
        panic!("schema {version}: missing Build");
    };
    assert_eq!(profile.name, format!("Historical Schema {version} Build"));

    let HistoryOutcome::Page(page) = owner
        .build_history(auth_policy)
        .unwrap()
        .read(
            api_credential(),
            HistoryRequest {
                build: Some(PositiveId::new(1).unwrap()),
                cursor: None,
                limit: 50,
            },
            Arc::new(AtomicBool::new(false)),
            WAIT,
        )
        .unwrap()
    else {
        panic!("schema {version}: expected history page");
    };
    let kinds: Vec<EntryType> = page.entries.iter().map(|e| e.kind).collect();
    for expected in [
        EntryType::Snapshot,
        EntryType::Decision,
        EntryType::CheckoffBurst,
        EntryType::Send,
    ] {
        assert!(kinds.contains(&expected), "schema {version}: {kinds:?}");
    }

    let farm = owner
        .farm_reads(auth_policy)
        .unwrap()
        .read(api_credential(), Arc::new(AtomicBool::new(false)), WAIT)
        .unwrap();
    let queue = farm.send_queue().items;
    assert_eq!(queue.len(), 1);
    assert_eq!(queue[0].id, "hist-q1");
    assert_eq!(queue[0].state, SendState::Error);
    assert_eq!(queue[0].upload_job_id, None);
    assert_eq!(queue[0].error.as_deref(), Some(NOT_STARTED_ERROR));

    let hints = owner
        .path_hints(auth_policy)
        .unwrap()
        .read(api_credential(), &cancelled, WAIT)
        .unwrap();
    assert!(!hints.is_default);
    let colors = owner
        .filaments_with_policy(auth_policy)
        .unwrap()
        .local_colors(api_credential(), WAIT)
        .unwrap();
    assert!(colors.contains("Bench Red"), "schema {version}: {colors}");

    owner.shutdown().unwrap();

    let imported_db = Connection::open(dest.join(archive::DATABASE_FILE)).unwrap();
    assert_eq!(
        count_rows(
            &imported_db,
            "SELECT COUNT(*) FROM durable_jobs WHERE kind = 'printer-upload'"
        ),
        0
    );
    assert_eq!(count_rows(&imported_db, "SELECT COUNT(*) FROM sessions"), 0);
    let local_path: String = imported_db
        .query_row("SELECT local_path FROM projects WHERE id = 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(
        Path::new(&local_path).starts_with(dest.canonicalize().unwrap().join("repos")),
        "schema {version}: {local_path}"
    );
    if version == 34 {
        assert_eq!(
            count_rows(&imported_db, "SELECT COUNT(*) FROM board_posts"),
            1
        );
        assert_eq!(
            count_rows(&imported_db, "SELECT COUNT(*) FROM board_comments"),
            1
        );
    }
}

#[test]
fn ret05_historical_schemas_31_through_34_import_and_open_in_rust() {
    type SchemaBuilder = fn(&Path) -> std::io::Result<()>;
    let builders: [(u64, SchemaBuilder); 4] = [
        (31, node_schema::write_schema_31_database),
        (32, node_schema::write_schema_32_database),
        (33, node_schema::write_schema_33_database),
        (34, node_schema::write_schema_34_database),
    ];

    for (version, writer) in builders {
        let source = seed_historical_schema_dir(version, writer);
        let before = snapshot(source.path()).unwrap();
        let dest_parent = private_temp_dir(None).unwrap();
        let dest = dest_parent.path().join(format!("rust-schema-{version}"));
        let report = import(source.path(), &dest).unwrap();

        assert_eq!(snapshot(source.path()).unwrap(), before, "schema {version}");
        assert!(report.complete, "schema {version}: {report}");
        assert_eq!(report.source_schema, version);
        assert_eq!(report.schema, RUST_SCHEMA);

        assert_historical_schema_imported(&dest, version);
    }
}

fn write_backup_archive(
    folder: &Path,
    archive_path: &Path,
    format: u64,
    scope: Option<&str>,
    pack_roots: bool,
) {
    let roots: Vec<&str> = match (pack_roots, format) {
        (false, _) => Vec::new(),
        (true, 1) => archive::LEGACY_ROOTS.to_vec(),
        (true, _) => archive::FULL_ROOTS.iter().map(|(root, _)| *root).collect(),
    };
    let mut metadata = json!({
        "version": format.to_string(),
        "createdAt": "2026-11-08T00:00:00.000Z",
        "appVersion": "synthetic",
        "formatVersion": format,
    });
    if let Some(scope) = scope {
        metadata["scope"] = json!({
            "kind": scope,
            "includedRoots": roots,
        });
    }
    let metadata_bytes = serde_json::to_vec(&metadata).unwrap();
    let out = fs::File::create(archive_path).unwrap();
    let gzip = GzEncoder::new(out, Compression::default());
    let mut builder = Builder::new(gzip);
    let mut header = Header::new_gnu();
    header.set_size(metadata_bytes.len() as u64);
    header.set_mode(0o644);
    builder
        .append_data(&mut header, archive::METADATA_FILE, &metadata_bytes[..])
        .unwrap();
    builder
        .append_path_with_name(folder.join(archive::DATABASE_FILE), archive::DATABASE_FILE)
        .unwrap();
    for root in roots {
        let path = folder.join(root);
        if path.is_dir() {
            builder.append_dir_all(root, path).unwrap();
        } else if path.is_file() {
            builder.append_path_with_name(path, root).unwrap();
        }
    }
    builder.into_inner().unwrap().finish().unwrap();
}

#[test]
fn ret05_format_1_and_format_2_backup_archives_import_and_open_in_rust() {
    let source = build_pre_cutover_directory();
    let archives = private_temp_dir(None).unwrap();

    // Format 2 full archive preserves every root, including kit catalog, path hints, and filaments.
    let format2 = archives.path().join("full-v2.tar.gz");
    write_backup_archive(source.path(), &format2, 2, Some("full"), true);
    let dest2_parent = private_temp_dir(None).unwrap();
    let dest2 = dest2_parent.path().join("rust-v2");
    let report2 = import(&format2, &dest2).unwrap();
    assert!(report2.complete, "{report2}");
    assert_eq!(report2.source_schema, 34);
    assert_eq!(report2.schema, RUST_SCHEMA);
    assert!(dest2.join("exports/part.3mf").is_file());
    // Archives pack the Source's stored absolute path (`exports/...` under `source` has no folder root
    // in archive mode, so `place_artifacts` counts the send artifact paths as external rather than rebasing
    // while `projects` has `current_source_revision_id` and rebases via `snapshot_locator`).
    assert_pre_cutover_rust_open(&dest2, true, false, true);

    // Format 1 legacy archive imports all core data & 5 legacy roots and falls back to shipped defaults
    // for format-2 roots (`kit-catalog`, `path-hints`, `custom_filaments.json`).
    let format1 = archives.path().join("legacy-v1.tar.gz");
    write_backup_archive(source.path(), &format1, 1, None, true);
    let dest1_parent = private_temp_dir(None).unwrap();
    let dest1 = dest1_parent.path().join("rust-v1");
    let report1 = import(&format1, &dest1).unwrap();
    assert!(report1.complete, "{report1}");
    assert_eq!(report1.source_schema, 34);
    assert_eq!(report1.schema, RUST_SCHEMA);
    assert!(dest1.join("exports/part.3mf").is_file());
    assert_pre_cutover_rust_open(&dest1, true, false, false);

    // Database-only format-1 and format-2 archives must be refused without creating a Rust marker.
    for (name, format, scope) in [
        ("db-only-v1.tar.gz", 1, None),
        ("db-only-v2.tar.gz", 2, Some("database-only")),
    ] {
        let path = archives.path().join(name);
        write_backup_archive(source.path(), &path, format, scope, false);
        let rejected_dest = archives.path().join(format!("out-{format}"));
        let err = import(&path, &rejected_dest).unwrap_err();
        assert!(
            matches!(err, ImportError::DatabaseOnlyArchive(_)),
            "{name}: expected DatabaseOnlyArchive, got {err:?}"
        );
        assert!(
            matches!(
                ownership_marker::inspect(&rejected_dest),
                MarkerState::Absent
            ),
            "{name} left a marker behind"
        );
    }
}

#[test]
fn ret05_out_of_range_schemas_are_refused_unchanged() {
    for found in [OLDEST_UPGRADABLE - 1, NODE_SCHEMA + 1, RUST_SCHEMA + 1] {
        let source = Installation::create(Fixture::NodeSchema34).unwrap();
        node_schema::restamp_schema_version(&source.database_path(), found).unwrap();
        let before = snapshot(source.path()).unwrap();

        let dest_parent = private_temp_dir(None).unwrap();
        let dest = dest_parent.path().join(format!("rejected-{found}"));
        let err = import(source.path(), &dest).unwrap_err();

        let ImportError::Schema(refusal) = err else {
            panic!("schema {found}: expected ImportError::Schema, got {err:?}");
        };
        assert_eq!(
            refusal,
            IncompatibleSchema {
                found,
                oldest: OLDEST_UPGRADABLE,
                newest: NODE_SCHEMA,
            }
        );
        assert_eq!(
            snapshot(source.path()).unwrap(),
            before,
            "schema {found} refusal modified source"
        );
        assert!(matches!(
            ownership_marker::inspect(&dest),
            MarkerState::Absent
        ));
    }
}
