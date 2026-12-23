//! Storage-level RET-05 historical data formats readability fixture suite (GRE-2090 / GRE-1115).
//!
//! Provides storage-level RET-05 fixture evidence without a Node binary, Node runtime,
//! or `web/apps/server` tree (separate from real pre-deletion backup copies and full
//! shipped-runtime M4 checks):
//! - A pre-cutover Node data directory (database, Sources, Builds, Plans, Plates,
//!   Required units, Checkoff, send queue, board rows, API keys, `kit-catalog.yaml`,
//!   `path-hints.yaml`, `custom_filaments.json`, and all legacy backup roots) imports
//!   leaving the source byte-for-byte unchanged, opens under Rust-only `WriterOwner`
//!   and again after restart, preserves Builds/IDs/history/board projections, and
//!   never dispatches a printer send on either startup.
//! - Historical schemas 31 through 34 built from pinned `data/historical/schema-*.ts`
//!   import cleanly and open in Rust storage clients.
//! - Node format-1 and format-2 `full` backup archives (packed with explicit Node
//!   wire-format archive constants independent of the Rust reader) import cleanly and
//!   database-only archives are refused without leaving a Rust marker.
//! - Out-of-range schema versions (`< 31`, `> NODE_SCHEMA`, and `> RUST_SCHEMA`)
//!   are refused leaving the source byte-for-byte unchanged.

use base64::Engine;
use flate2::{Compression, write::GzEncoder};
use pp_storage::{
    Limits, WriterOwner,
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
use serde_json::{Value, json};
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

// Node wire-format archive layout declared independently of `pp_storage::archive`.
const NODE_BACKUP_METADATA: &str = "backup-metadata.json";
const NODE_DATABASE_FILE: &str = "print-partner.db";
const NODE_FORMAT_1_ROOTS: [&str; 5] = ["repos", "sources", "exports", "thumbs", "covers"];
const NODE_FORMAT_2_ROOTS: [&str; 11] = [
    "repos",
    "sources",
    "exports",
    "thumbs",
    "covers",
    "assistant-domain",
    "manifests",
    "custom_filaments.json",
    "kit-catalog.json",
    "kit-catalog.yaml",
    "path-hints.yaml",
];

const LEGACY_SOURCE_NOTE: (&str, &[u8]) =
    ("sources/legacy-note.txt", b"legacy source archive note\n");
const LEGACY_THUMB_FILE: (&str, &[u8]) = ("thumbs/part-thumb.png", b"synthetic-thumb-bytes");
const LEGACY_COVER_FILE: (&str, &[u8]) = ("covers/kit-cover.jpg", b"synthetic-cover-bytes");
const PRE_CUTOVER_REPO_FILES: [(&str, &[u8]); 3] = [
    ("manifest.yaml", b"parts: []\n"),
    ("included.stl", b"solid included\nendsolid\n"),
    ("excluded.stl", b"solid excluded\nendsolid\n"),
];
const PRE_CUTOVER_EXPORT_FILES: [(&str, &[u8]); 3] = [
    ("exports/part.3mf", b"synthetic-part.3mf"),
    ("exports/queued.3mf", b"synthetic-queued.3mf"),
    ("exports/done.3mf", b"synthetic-done.3mf"),
];
const HIST_REPO_PART_BYTES: &[u8] = b"solid h\nendsolid h\n";

#[derive(Debug, PartialEq, Eq)]
struct BoardPostRow {
    id: String,
    author_user_id: String,
    caption: String,
    title: String,
    cover_url: Option<String>,
    snapshot_json: String,
    created_at: String,
    hidden_at: Option<String>,
    hidden_by_user_id: Option<String>,
}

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
    let db_path = root.join(NODE_DATABASE_FILE);
    fs::write(&db_path, include_bytes!("fixtures/accepted-plate-node.db")).unwrap();

    let rev_dir = root.join("repos/1/revisions/accepted");
    fs::create_dir_all(&rev_dir).unwrap();
    fs::write(
        rev_dir.join(SNAPSHOT_FILE),
        snapshot_manifest_json("accepted"),
    )
    .unwrap();
    for (name, bytes) in PRE_CUTOVER_REPO_FILES {
        fs::write(rev_dir.join(name), bytes).unwrap();
    }

    let exports = root.join("exports");
    for (rel, bytes) in PRE_CUTOVER_EXPORT_FILES.into_iter().chain([
        LEGACY_SOURCE_NOTE,
        LEGACY_THUMB_FILE,
        LEGACY_COVER_FILE,
    ]) {
        let target = root.join(rel);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, bytes).unwrap();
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
             INSERT INTO board_posts (id, author_user_id, caption, title, cover_url, snapshot_json, created_at, hidden_at, hidden_by_user_id)
               VALUES
                 ('post-1', 'default', 'Ready for M4 cutover', 'Pre-cutover kit', 'https://synthetic.invalid/cover.jpg', '{\"version\":1}', '2026-10-05T21:00:00.000Z', NULL, NULL),
                 ('post-hidden', 'default', 'Archived note', 'Hidden kit', NULL, '{\"version\":1}', '2026-10-05T21:02:00.000Z', '2026-10-05T21:10:00.000Z', 'default');
             INSERT INTO board_comments (id, post_id, author_user_id, body, created_at)
               VALUES ('comment-1', 'post-1', 'default', 'Looks solid', '2026-10-05T21:05:00.000Z');",
        )
        .unwrap();
}

/// Builds a disposable pre-cutover Node schema-34 installation seeded from
/// `accepted-plate-node.db` plus fleet, integration, send queue, checkoff,
/// unmatched print, snapshots, decisions, print jobs, board rows, legacy API
/// keys, source snapshot files, all 5 legacy archive roots, kit catalog, path
/// hints, and custom filaments.
fn build_pre_cutover_directory() -> TempDir {
    let dir = private_temp_dir(None).unwrap();
    let root = dir.path();
    let (rev_dir, exports) = seed_pre_cutover_files(root);
    let connection = Connection::open(root.join(NODE_DATABASE_FILE)).unwrap();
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

fn read_history_tuples(
    owner: &WriterOwner,
) -> Vec<(EntryType, String, String, String, Option<bool>)> {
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
    page.entries
        .into_iter()
        .map(|e| (e.kind, e.link.id, e.at, e.summary, e.restorable))
        .collect()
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
    let entries = read_history_tuples(owner);
    let expected = vec![
        (
            EntryType::CheckoffBurst,
            "print-job-10".into(),
            "2026-10-05T20:00:00.000Z".into(),
            "Checked off 1 unit from part.3mf".into(),
            None,
        ),
        (
            EntryType::Send,
            "job3".into(),
            "2026-10-05T19:20:00.000Z".into(),
            "Sent done.3mf to Fixture Printer".into(),
            None,
        ),
        (
            EntryType::Send,
            "job2".into(),
            "2026-10-05T19:10:00.000Z".into(),
            "Send of queued.3mf to Fixture Printer failed".into(),
            None,
        ),
        (
            EntryType::Send,
            "job1".into(),
            "2026-10-05T19:00:00.000Z".into(),
            "Send of part.3mf to Fixture Printer failed".into(),
            None,
        ),
        (
            EntryType::Revision,
            "1".into(),
            "2026-10-02T21:06:51.938Z".into(),
            "Accepted revision 1".into(),
            None,
        ),
        (
            EntryType::Decision,
            "10".into(),
            "2026-10-02T20:05:00.000Z".into(),
            "Verified fit".into(),
            None,
        ),
        (
            EntryType::Snapshot,
            "10".into(),
            "2026-10-02T20:00:00.000Z".into(),
            "Snapshot before apply: Before cutover".into(),
            Some(true),
        ),
    ];
    assert_eq!(entries, expected);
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

fn expected_pre_cutover_board_posts() -> Vec<BoardPostRow> {
    vec![
        BoardPostRow {
            id: "post-1".into(),
            author_user_id: "default".into(),
            caption: "Ready for M4 cutover".into(),
            title: "Pre-cutover kit".into(),
            cover_url: Some("https://synthetic.invalid/cover.jpg".into()),
            snapshot_json: "{\"version\":1}".into(),
            created_at: "2026-10-05T21:00:00.000Z".into(),
            hidden_at: None,
            hidden_by_user_id: None,
        },
        BoardPostRow {
            id: "post-hidden".into(),
            author_user_id: "default".into(),
            caption: "Archived note".into(),
            title: "Hidden kit".into(),
            cover_url: None,
            snapshot_json: "{\"version\":1}".into(),
            created_at: "2026-10-05T21:02:00.000Z".into(),
            hidden_at: Some("2026-10-05T21:10:00.000Z".into()),
            hidden_by_user_id: Some("default".into()),
        },
    ]
}

fn assert_board_state(
    db: &Connection,
    expected_posts: &[BoardPostRow],
    expected_comment: (&str, &str, &str, &str, &str),
) {
    let posts: Vec<BoardPostRow> = db
        .prepare(
            "SELECT id, author_user_id, caption, title, cover_url, snapshot_json, created_at, hidden_at, hidden_by_user_id
             FROM board_posts ORDER BY id",
        )
        .unwrap()
        .query_map([], |r| {
            Ok(BoardPostRow {
                id: r.get(0)?,
                author_user_id: r.get(1)?,
                caption: r.get(2)?,
                title: r.get(3)?,
                cover_url: r.get(4)?,
                snapshot_json: r.get(5)?,
                created_at: r.get(6)?,
                hidden_at: r.get(7)?,
                hidden_by_user_id: r.get(8)?,
            })
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(posts, expected_posts);

    let comments: Vec<(String, String, String, String, String)> = db
        .prepare(
            "SELECT id, post_id, author_user_id, body, created_at FROM board_comments ORDER BY id",
        )
        .unwrap()
        .query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(comments.len(), 1);
    let comment = &comments[0];
    assert_eq!(
        (
            comment.0.as_str(),
            comment.1.as_str(),
            comment.2.as_str(),
            comment.3.as_str(),
            comment.4.as_str()
        ),
        expected_comment
    );

    let projected_raw: String = db
        .query_row(
            "SELECT value FROM app_settings WHERE tenant_id = 'default' AND key = 'board_imported_posts'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let projected: Value = serde_json::from_str(&projected_raw).unwrap();
    let obj = projected
        .as_object()
        .expect("board_imported_posts must be an object");
    let expected_visible: Vec<&BoardPostRow> = expected_posts
        .iter()
        .filter(|post| post.hidden_at.is_none())
        .collect();
    let mut actual_keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    actual_keys.sort_unstable();
    let mut expected_keys: Vec<&str> = expected_visible.iter().map(|p| p.id.as_str()).collect();
    expected_keys.sort_unstable();
    assert_eq!(actual_keys, expected_keys);
    for post in expected_visible {
        let entry = &obj[&post.id];
        assert_eq!(entry["caption"], post.caption);
        assert_eq!(entry["title"], post.title);
        assert_eq!(entry["created_at"], post.created_at);
    }
}

fn assert_legacy_root_files(dest: &Path) {
    for (rel, expected_bytes) in [LEGACY_SOURCE_NOTE, LEGACY_THUMB_FILE, LEGACY_COVER_FILE]
        .into_iter()
        .chain(PRE_CUTOVER_EXPORT_FILES)
    {
        assert_eq!(
            fs::read(dest.join(rel)).unwrap(),
            expected_bytes,
            "missing or mismatched legacy root file {rel}"
        );
    }
}

fn assert_repo_files(rev_dir: &Path, revision_key: &str, files: &[(&str, &[u8])]) {
    assert_eq!(
        fs::read(rev_dir.join(SNAPSHOT_FILE)).unwrap(),
        snapshot_manifest_json(revision_key).as_bytes(),
        "mismatched {SNAPSHOT_FILE} in {}",
        rev_dir.display()
    );
    for (name, expected_bytes) in files {
        assert_eq!(
            fs::read(rev_dir.join(name)).unwrap(),
            *expected_bytes,
            "missing or mismatched repo file {name} in {}",
            rev_dir.display()
        );
    }
}

fn assert_pre_cutover_db_invariants(
    dest: &Path,
    expect_rebased_local_path: bool,
    expect_rebased_artifacts: bool,
) {
    let db = Connection::open(dest.join(NODE_DATABASE_FILE)).unwrap();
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
    assert_board_state(
        &db,
        &expected_pre_cutover_board_posts(),
        (
            "comment-1",
            "post-1",
            "default",
            "Looks solid",
            "2026-10-05T21:05:00.000Z",
        ),
    );
    assert_legacy_root_files(dest);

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
        assert_repo_files(&rebased, "accepted", &PRE_CUTOVER_REPO_FILES);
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
    // Verify both initial startup and clean restart recovery preserve Builds,
    // immutable IDs, history, configs, board projections, and 0 printer uploads.
    for _pass in 0..2 {
        let (owner, _) = open_rust_marked(dest);
        assert_pre_cutover_build_and_plan(&owner);
        assert_pre_cutover_history(&owner);
        assert_pre_cutover_farm(&owner);
        assert_pre_cutover_configs(&owner, expect_custom_configs);
        owner.shutdown().unwrap();
        assert_pre_cutover_db_invariants(dest, expect_rebased_local_path, expect_rebased_artifacts);
    }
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
    writer(&root.join(NODE_DATABASE_FILE)).unwrap();

    let rev_dir = root.join("repos/1/revisions/hist-a");
    fs::create_dir_all(&rev_dir).unwrap();
    fs::write(
        rev_dir.join(SNAPSHOT_FILE),
        snapshot_manifest_json("hist-a"),
    )
    .unwrap();
    fs::write(rev_dir.join("part.stl"), HIST_REPO_PART_BYTES).unwrap();
    let export_path = root.join("exports/queued.gcode");
    fs::create_dir_all(export_path.parent().unwrap()).unwrap();
    fs::write(&export_path, b"G28\n").unwrap();
    write_custom_filaments_and_hints(root, false);

    let connection = Connection::open(root.join(NODE_DATABASE_FILE)).unwrap();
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

fn assert_historical_schema_open(dest: &Path, version: u64) {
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

    let expected_history = vec![
        (
            EntryType::Send,
            "hist-q1".into(),
            "2026-10-01T05:00:00.000Z".into(),
            "Send of queued.gcode to Historical Printer failed".into(),
            None,
        ),
        (
            EntryType::CheckoffBurst,
            "pj-1".into(),
            "2026-10-01T03:00:00.000Z".into(),
            "Checked off 1 unit from queued.gcode".into(),
            None,
        ),
        (
            EntryType::Decision,
            "1".into(),
            "2026-10-01T02:00:00.000Z".into(),
            "Kept".into(),
            None,
        ),
        (
            EntryType::Snapshot,
            "1".into(),
            "2026-10-01T01:00:00.000Z".into(),
            "Initial snapshot".into(),
            Some(false),
        ),
    ];
    assert_eq!(
        read_history_tuples(&owner),
        expected_history,
        "schema {version}"
    );

    let farm = owner
        .farm_reads(auth_policy)
        .unwrap()
        .read(api_credential(), Arc::new(AtomicBool::new(false)), WAIT)
        .unwrap();
    let queue = farm.send_queue().items;
    assert_eq!(queue.len(), 1);
    assert_eq!(
        (
            queue[0].id.as_str(),
            queue[0].state,
            queue[0].upload_job_id.is_some(),
            queue[0].error.as_deref()
        ),
        ("hist-q1", SendState::Error, false, Some(NOT_STARTED_ERROR))
    );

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
}

fn assert_historical_schema_db(dest: &Path, version: u64) {
    let imported_db = Connection::open(dest.join(NODE_DATABASE_FILE)).unwrap();
    assert_eq!(
        count_rows(
            &imported_db,
            "SELECT COUNT(*) FROM durable_jobs WHERE kind = 'printer-upload'"
        ),
        0
    );
    let queue_setting: Option<String> = imported_db
        .query_row(
            "SELECT value FROM app_settings WHERE key = 'printer.send_queue'",
            [],
            |r| r.get(0),
        )
        .optional()
        .unwrap();
    assert_eq!(queue_setting, None, "schema {version}");
    assert_eq!(count_rows(&imported_db, "SELECT COUNT(*) FROM sessions"), 0);
    let canonical_dest = dest.canonicalize().unwrap();
    let local_path: String = imported_db
        .query_row("SELECT local_path FROM projects WHERE id = 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(
        Path::new(&local_path).starts_with(canonical_dest.join("repos")),
        "schema {version}: {local_path}"
    );
    let artifact_path: String = imported_db
        .query_row(
            "SELECT artifact_path FROM printer_send_queue WHERE id = 'hist-q1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        Path::new(&artifact_path).starts_with(canonical_dest.join("exports")),
        "schema {version}: {artifact_path}"
    );
    assert_repo_files(
        Path::new(&local_path),
        "hist-a",
        &[("part.stl", HIST_REPO_PART_BYTES)],
    );
    assert_eq!(
        fs::read(dest.join("exports/queued.gcode")).unwrap(),
        b"G28\n"
    );
    if version == 34 {
        assert_board_state(
            &imported_db,
            &[BoardPostRow {
                id: "bp-34".into(),
                author_user_id: "default".into(),
                caption: "Schema 34 post".into(),
                title: "History".into(),
                cover_url: None,
                snapshot_json: "{}".into(),
                created_at: "2026-10-01T04:00:00.000Z".into(),
                hidden_at: None,
                hidden_by_user_id: None,
            }],
            (
                "bc-34",
                "bp-34",
                "default",
                "Preserved",
                "2026-10-01T04:05:00.000Z",
            ),
        );
    }
}

fn assert_historical_schema_imported(dest: &Path, version: u64) {
    // Verify both initial startup and clean restart recovery preserve Builds,
    // history, send queue, configs, rebased files, board rows, and 0 uploads.
    for _pass in 0..2 {
        assert_historical_schema_open(dest, version);
        assert_historical_schema_db(dest, version);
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
        (true, 1) => NODE_FORMAT_1_ROOTS.to_vec(),
        (true, _) => NODE_FORMAT_2_ROOTS.to_vec(),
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
        .append_data(&mut header, NODE_BACKUP_METADATA, &metadata_bytes[..])
        .unwrap();
    builder
        .append_path_with_name(folder.join(NODE_DATABASE_FILE), NODE_DATABASE_FILE)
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
