//! End-to-end GRE-413 (`T-34-rebase`) proof suite for `pp-storage::import`.
//!
//! Covers both folder imports and `.tar.gz` archive imports:
//! - Path rebasing for `projects.local_path` (current revision, revisionless
//!   `repos/...` with `/` or Windows `\`, and `Decision::Outside` kept intact)
//!   and `printer.send_queue` -> `printer_send_queue.artifact_path`.
//! - 1-for-1 graph, immutable ID, `tenant_id`, `print_progress`, `plan_revisions`
//!   digest, and file SHA-256 preservation, plus `import-report.json` and
//!   `.pp-rust-owned.json` publication with an untouched source.
//! - Security & integrity refusals before `.pp-rust-owned.json` is written:
//!   missing revisions, traversal and drive-relative (`C:\...` and `C:...`)
//!   locators, colliding sources, symlinks inside `repos/`, foreign/traversal
//!   archive entries, send-queue paths escaping the installation, and
//!   non-`default` tenants.

use super::*;
use crate::{
    Limits, WriterOwner,
    ownership_marker::{self, MarkerState, WriterGate},
    send_queue::{INTERRUPTED_ERROR, NOT_STARTED_ERROR},
};
use flate2::{Compression, write::GzEncoder};
use pp_testkit::{Snapshot, private_temp_dir, snapshot};
use rusqlite::{OptionalExtension, Row};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs};
use tar::{Builder, EntryType, Header};

const ACCEPTED_PLATE_DB: &[u8] = include_bytes!("../../../tests/fixtures/accepted-plate-node.db");
const SNAPSHOT_FILE: &str = ".printpartner-source-snapshot.json";
const OUTSIDE_SOURCE_PATH: &str = "/external/user-picked/kit-outside";
const OUTSIDE_QUEUE_PATH: &str = "/external/exports/done.3mf";
const EXPECTED_PLAN_DIGEST: &str =
    "bac2028fe05e303f3c0ff3b2af25b0ebc978bad83e7644320c381e9febadc876";

type RevisionPartRow = (i64, String, i64, Option<i64>, String, Option<String>);
type PlateRevisionRow = (i64, String, i64, i64, String, String, String);

struct RawTarEntry<'a> {
    raw_name: &'a [u8],
    kind: EntryType,
    payload: &'a [u8],
    link_target: Option<&'a str>,
}

struct UnsafeArchiveCase<'a> {
    label: &'a str,
    entry: RawTarEntry<'a>,
    expected_msg: &'a str,
}

#[derive(Debug, PartialEq, Eq)]
struct GraphSnapshot {
    projects: Vec<(i64, String, String, Option<i64>)>,
    source_revisions: Vec<(i64, String, i64, String, String, String)>,
    build_profiles: Vec<(i64, String, String, Option<i64>, i64)>,
    plan_revisions: Vec<(i64, String, i64, i64, String, String)>,
    parts: Vec<(i64, String, i64, String, i64, i64)>,
    required_units: Vec<(String, String, i64, i64, String)>,
    plan_revision_parts: Vec<RevisionPartRow>,
    plan_revision_required_units: Vec<(String, i64, i64, i64, String)>,
    accepted_plate_heads: Vec<(String, i64, i64)>,
    accepted_plate_revisions: Vec<PlateRevisionRow>,
    accepted_plates: Vec<(String, i64, String, i64, String)>,
    accepted_plate_units: Vec<(String, i64, String, String, i64, i64)>,
    print_progress: Vec<(i64, String, i64, i64, i64, i64)>,
}

fn sha256_bytes(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn tree_hashes(root: &Path, subdirs: &[&str]) -> BTreeMap<PathBuf, String> {
    let mut hashes = BTreeMap::new();
    for dir in subdirs {
        let start = root.join(dir);
        if !start.exists() {
            continue;
        }
        let mut pending = vec![start];
        while let Some(current) = pending.pop() {
            for entry in fs::read_dir(&current).unwrap() {
                let path = entry.unwrap().path();
                let meta = path.symlink_metadata().unwrap();
                if meta.is_dir() {
                    pending.push(path);
                } else if meta.is_file() {
                    let rel = path.strip_prefix(root).unwrap().to_path_buf();
                    hashes.insert(rel, sha256_bytes(&fs::read(&path).unwrap()));
                }
            }
        }
    }
    hashes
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

fn seed_repo_and_root_files(root: &Path) {
    let rev_dir = root.join("repos/1/revisions/accepted");
    fs::create_dir_all(rev_dir.join("nested")).unwrap();
    fs::write(
        rev_dir.join(SNAPSHOT_FILE),
        snapshot_manifest_json("accepted"),
    )
    .unwrap();
    fs::write(rev_dir.join("manifest.yaml"), b"parts: []\n").unwrap();
    fs::write(rev_dir.join("included.stl"), b"solid inc\nendsolid inc\n").unwrap();
    fs::write(rev_dir.join("excluded.stl"), b"solid exc\nendsolid exc\n").unwrap();
    fs::write(rev_dir.join("nested/sub.stl"), b"solid sub\nendsolid sub\n").unwrap();

    let backslash_dir = root.join("repos/2/backslash/kit");
    fs::create_dir_all(backslash_dir.join("extra")).unwrap();
    fs::write(
        backslash_dir.join("body.stl"),
        b"solid body\nendsolid body\n",
    )
    .unwrap();
    fs::write(
        backslash_dir.join("extra/wing.stl"),
        b"solid wing\nendsolid wing\n",
    )
    .unwrap();

    fs::create_dir_all(root.join("sources/notes")).unwrap();
    fs::write(root.join("sources/readme.txt"), b"source root note\n").unwrap();
    fs::write(
        root.join("sources/notes/info.json"),
        b"{\"kind\":\"note\"}\n",
    )
    .unwrap();

    fs::create_dir_all(root.join("exports/sub")).unwrap();
    fs::write(root.join("exports/part.3mf"), b"synthetic-3mf-part-1").unwrap();
    fs::write(
        root.join("exports/sub/queued.3mf"),
        b"synthetic-3mf-queued-2",
    )
    .unwrap();
}

fn seed_node_installation() -> Installation {
    let install = Installation::create(Fixture::Empty).unwrap();
    let root = install.path();
    fs::write(install.database_path(), ACCEPTED_PLATE_DB).unwrap();
    seed_repo_and_root_files(root);

    let conn = Connection::open(install.database_path()).unwrap();
    let backslash_local_path = format!(r"{}\repos\2\backslash\kit", root.display());
    conn.execute(
        "UPDATE projects SET local_path = ?1 WHERE id = 1",
        [r"C:\legacy\repos\stale-source-1"],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO projects (id, tenant_id, name, url, local_path, current_source_revision_id)
         VALUES (2, 'default', 'Revisionless Backslash Source', 'https://example.test/s2', ?1, NULL),
                (3, 'default', 'Outside Source', 'https://example.test/s3', ?2, NULL)",
        (&backslash_local_path, OUTSIDE_SOURCE_PATH),
    )
    .unwrap();

    put_setting(
        &conn,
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
        &conn,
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
    let queue_path_backslash = format!(r"{}\exports\sub\queued.3mf", root.display());
    put_setting(
        &conn,
        "printer.send_queue",
        &json!([
            {
                "id": "job1",
                "filename": "part.3mf",
                "artifact_path": root.join("exports/part.3mf"),
                "printer_id": "fixture",
                "profile_id": 1,
                "state": "sending",
                "checkoff_units": [{
                    "part_id": 2,
                    "unit_index": 0,
                    "object_name": "included__ppu_574c8d5f92624f029e21705a8ebb8a1b"
                }],
                "created_at": "2026-10-05T19:00:00.000Z",
                "updated_at": "2026-10-05T19:00:00.000Z"
            },
            {
                "id": "job2",
                "filename": "queued.3mf",
                "artifact_path": queue_path_backslash,
                "printer_id": "fixture",
                "profile_id": "1",
                "state": "queued",
                "created_at": "2026-10-05T19:10:00.000Z",
                "updated_at": "2026-10-05T19:10:00.000Z"
            },
            {
                "id": "job3",
                "filename": "done.3mf",
                "artifact_path": OUTSIDE_QUEUE_PATH,
                "printer_id": "fixture",
                "profile_id": 1,
                "state": "done",
                "created_at": "2026-10-05T19:20:00.000Z",
                "updated_at": "2026-10-05T19:25:00.000Z"
            }
        ])
        .to_string(),
    );
    install
}

fn query_all<T>(conn: &Connection, sql: &str, map: fn(&Row<'_>) -> rusqlite::Result<T>) -> Vec<T> {
    conn.prepare(sql)
        .unwrap()
        .query_map([], map)
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
}

fn read_graph_snapshot(db_path: &Path) -> GraphSnapshot {
    let conn = Connection::open(db_path).unwrap();
    GraphSnapshot {
        projects: query_all(
            &conn,
            "SELECT id, tenant_id, name, current_source_revision_id FROM projects ORDER BY id",
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        ),
        source_revisions: query_all(
            &conn,
            "SELECT id, tenant_id, project_id, upstream_revision_key, manifest_digest, snapshot_locator
             FROM source_revisions ORDER BY id",
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        ),
        build_profiles: query_all(
            &conn,
            "SELECT id, tenant_id, name, accepted_plan_revision_id, accepted_plan_version
             FROM build_profiles ORDER BY id",
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        ),
        plan_revisions: query_all(
            &conn,
            "SELECT id, tenant_id, profile_id, revision_number, digest_format, snapshot_digest
             FROM plan_revisions ORDER BY id",
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        ),
        parts: query_all(
            &conn,
            "SELECT id, tenant_id, profile_id, match_key, included, quantity_effective
             FROM parts ORDER BY id",
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        ),
        required_units: query_all(
            &conn,
            "SELECT token, tenant_id, profile_id, created_in_revision_id, object_name
             FROM required_units ORDER BY token",
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        ),
        plan_revision_parts: query_all(
            &conn,
            "SELECT id, tenant_id, revision_id, projection_part_id, part_key, artifact_digest
             FROM plan_revision_parts ORDER BY id",
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        ),
        plan_revision_required_units: query_all(
            &conn,
            "SELECT tenant_id, revision_id, revision_part_id, unit_index, required_unit_token
             FROM plan_revision_required_units ORDER BY revision_part_id, unit_index",
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        ),
        accepted_plate_heads: query_all(
            &conn,
            "SELECT tenant_id, profile_id, current_revision_id
             FROM accepted_plate_heads ORDER BY profile_id",
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ),
        accepted_plate_revisions: query_all(
            &conn,
            "SELECT id, tenant_id, profile_id, plan_revision_id, plan_revision_digest,
                    required_unit_mapping_digest, layout_digest
             FROM accepted_plate_revisions ORDER BY id",
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        ),
        accepted_plates: query_all(
            &conn,
            "SELECT tenant_id, revision_id, plate_id, ordinal, printer_id
             FROM accepted_plates ORDER BY revision_id, ordinal",
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        ),
        accepted_plate_units: query_all(
            &conn,
            "SELECT tenant_id, revision_id, plate_id, required_unit_token, x_um, y_um
             FROM accepted_plate_units ORDER BY revision_id, required_unit_token",
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        ),
        print_progress: query_all(
            &conn,
            "SELECT id, tenant_id, part_id, unit_index, completed, assembled
             FROM print_progress ORDER BY id",
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        ),
    }
}

fn write_archive_from(folder: &Path, archive_path: &Path, extra_entries: &[RawTarEntry<'_>]) {
    let roots: Vec<&str> = archive::FULL_ROOTS.iter().map(|(root, _)| *root).collect();
    let metadata = serde_json::to_vec(&json!({
        "version": "2",
        "createdAt": "2026-11-08T00:00:00.000Z",
        "appVersion": "synthetic",
        "formatVersion": 2,
        "scope": {
            "kind": "full",
            "includedRoots": roots,
        }
    }))
    .unwrap();
    let file = fs::File::create(archive_path).unwrap();
    let gzip = GzEncoder::new(file, Compression::default());
    let mut builder = Builder::new(gzip);
    let mut header = Header::new_gnu();
    header.set_size(metadata.len() as u64);
    header.set_mode(0o644);
    builder
        .append_data(&mut header, archive::METADATA_FILE, &metadata[..])
        .unwrap();
    builder
        .append_path_with_name(folder.join(archive::DATABASE_FILE), archive::DATABASE_FILE)
        .unwrap();
    for root in &roots {
        let path = folder.join(root);
        if path.is_dir() {
            builder.append_dir_all(root, path).unwrap();
        } else if path.is_file() {
            builder.append_path_with_name(path, root).unwrap();
        }
    }
    for entry in extra_entries {
        let mut h = Header::new_old();
        h.set_size(entry.payload.len() as u64);
        if let Some(target) = entry.link_target {
            h.set_link_name(target).unwrap();
        }
        h.set_entry_type(entry.kind);
        h.as_old_mut().name[..entry.raw_name.len()].copy_from_slice(entry.raw_name);
        h.set_mode(0o644);
        h.set_cksum();
        builder.append(&h, entry.payload).unwrap();
    }
    builder.into_inner().unwrap().finish().unwrap();
}

fn assert_preserved_artifacts(
    dest: &Path,
    expected_graph: &GraphSnapshot,
    expected_hashes: &BTreeMap<PathBuf, String>,
    report: &ImportReport,
) {
    assert!(dest.join(REPORT_FILE).is_file());
    let report_json: Value =
        serde_json::from_slice(&fs::read(dest.join(REPORT_FILE)).unwrap()).unwrap();
    assert_eq!(report_json["rebased_sources"], report.rebased_sources);
    assert_eq!(report_json["sources_outside"], report.sources_outside);
    assert!(matches!(
        ownership_marker::inspect(dest),
        MarkerState::Valid(_)
    ));

    let dest_db = dest.join(archive::DATABASE_FILE);
    assert_eq!(read_graph_snapshot(&dest_db), *expected_graph);
    assert!(
        expected_graph
            .projects
            .iter()
            .all(|(_, tenant, _, _)| tenant == "default")
    );
    assert!(
        expected_graph
            .plan_revisions
            .iter()
            .all(|(_, tenant, _, _, _, digest)| tenant == "default"
                && digest == EXPECTED_PLAN_DIGEST)
    );
    assert!(
        expected_graph
            .print_progress
            .iter()
            .all(|(_, tenant, _, _, _, _)| tenant == "default")
    );

    let actual_hashes = tree_hashes(dest, &["repos", "sources", "exports"]);
    assert_eq!(actual_hashes, *expected_hashes);

    let conn = Connection::open(&dest_db).unwrap();
    let queue_setting: Option<String> = conn
        .query_row(
            "SELECT value FROM app_settings WHERE key = 'printer.send_queue'",
            [],
            |r| r.get(0),
        )
        .optional()
        .unwrap();
    assert_eq!(queue_setting, None);

    let (owner, ready) =
        WriterOwner::open_with_gate(dest, Limits::default(), WriterGate::SwitchOn).unwrap();
    assert_eq!(ready.version, versions::RUST_SCHEMA);
    owner.shutdown().unwrap();
}

fn assert_refusal_clean(source_dir: &Path, before_snapshot: &Snapshot, dest: &Path) {
    assert_eq!(snapshot(source_dir).unwrap(), *before_snapshot);
    assert_eq!(ownership_marker::inspect(dest), MarkerState::Absent);
    assert!(!dest.join(REPORT_FILE).exists());
    assert!(!dest.join(".pp-import").exists());
    assert!(!dest.join(archive::DATABASE_FILE).exists());
}

fn assert_archive_refusal_clean(archive_path: &Path, archive_bytes: &[u8], dest: &Path) {
    assert_eq!(fs::read(archive_path).unwrap(), archive_bytes);
    assert_eq!(ownership_marker::inspect(dest), MarkerState::Absent);
    assert!(!dest.join(REPORT_FILE).exists());
    assert!(!dest.join(".pp-import").exists());
}

fn source_local_paths(db_path: &Path) -> BTreeMap<i64, Option<String>> {
    query_all(
        &Connection::open(db_path).unwrap(),
        "SELECT id, local_path FROM projects ORDER BY id",
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .into_iter()
    .collect()
}

type QueueTuple = (String, String, String, Option<String>, Option<String>);

fn send_queue_rows(db_path: &Path) -> Vec<QueueTuple> {
    query_all(
        &Connection::open(db_path).unwrap(),
        "SELECT id, state, artifact_path, checkoff_units, error
         FROM printer_send_queue WHERE tenant_id = 'default' ORDER BY position",
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )
}

#[test]
fn ticket_t_34_rebase_folder_import_rebases_paths_queue_graph_and_hashes() {
    let source = seed_node_installation();
    let before = snapshot(source.path()).unwrap();
    let expected_graph = read_graph_snapshot(&source.database_path());
    let expected_hashes = tree_hashes(source.path(), &["repos", "sources", "exports"]);

    let dest_parent = private_temp_dir(None).unwrap();
    let dest = dest_parent.path().join("rust-folder");

    let dry = dry_run(source.path(), Some(&dest)).unwrap();
    assert_eq!(dry.source_paths.rebased, 2);
    assert_eq!(dry.source_paths.outside, 1);
    assert_eq!(dry.source_paths.missing, 0);
    assert_eq!(dry.source_paths.missing_revisions, 0);
    assert_eq!(dry.source_paths.bad_locators, 0);
    assert_eq!(snapshot(source.path()).unwrap(), before);
    assert!(!dest.exists());

    let report = import(source.path(), &dest).unwrap();
    assert_eq!(report.rebased_sources, 2);
    assert_eq!(report.sources_outside, 1);
    assert_eq!(report.sources_missing, 0);
    assert!(!report.complete);
    assert_eq!(snapshot(source.path()).unwrap(), before);

    assert_preserved_artifacts(&dest, &expected_graph, &expected_hashes, &report);

    let canonical_dest = dest.canonicalize().unwrap();
    let dest_db = dest.join(archive::DATABASE_FILE);
    let paths = source_local_paths(&dest_db);
    assert_eq!(
        paths[&1].as_deref(),
        Some(
            canonical_dest
                .join("repos/1/revisions/accepted")
                .to_string_lossy()
                .as_ref()
        )
    );
    assert_eq!(
        paths[&2].as_deref(),
        Some(
            canonical_dest
                .join("repos/2/backslash/kit")
                .to_string_lossy()
                .as_ref()
        )
    );
    assert_eq!(paths[&3].as_deref(), Some(OUTSIDE_SOURCE_PATH));

    let queue = send_queue_rows(&dest_db);
    assert_eq!(
        queue,
        vec![
            (
                "job1".into(),
                "error".into(),
                canonical_dest
                    .join("exports/part.3mf")
                    .to_string_lossy()
                    .into_owned(),
                Some(
                    r#"[{"part_id":2,"unit_index":0,"object_name":"included__ppu_574c8d5f92624f029e21705a8ebb8a1b"}]"#
                        .into()
                ),
                Some(INTERRUPTED_ERROR.into()),
            ),
            (
                "job2".into(),
                "error".into(),
                canonical_dest
                    .join("exports/sub/queued.3mf")
                    .to_string_lossy()
                    .into_owned(),
                None,
                Some(NOT_STARTED_ERROR.into()),
            ),
            (
                "job3".into(),
                "done".into(),
                OUTSIDE_QUEUE_PATH.into(),
                None,
                None,
            ),
        ]
    );
}

#[test]
fn ticket_t_34_rebase_archive_import_rebases_revision_paths_preserves_graph_and_hashes() {
    let source = seed_node_installation();
    let expected_graph = read_graph_snapshot(&source.database_path());
    let expected_hashes = tree_hashes(source.path(), &["repos", "sources", "exports"]);
    let original_paths = source_local_paths(&source.database_path());

    let archive_dir = private_temp_dir(None).unwrap();
    let archive_path = archive_dir.path().join("full-v2.tar.gz");
    write_archive_from(source.path(), &archive_path, &[]);
    let archive_bytes = fs::read(&archive_path).unwrap();

    let dest_parent = private_temp_dir(None).unwrap();
    let dest = dest_parent.path().join("rust-archive");

    let dry = dry_run(&archive_path, Some(&dest)).unwrap();
    assert_eq!(dry.source_paths.rebased, 1);
    assert_eq!(dry.source_paths.outside, 2);
    assert_eq!(dry.source_paths.missing_revisions, 0);
    assert_eq!(dry.source_paths.bad_locators, 0);
    assert_eq!(fs::read(&archive_path).unwrap(), archive_bytes);

    let report = import(&archive_path, &dest).unwrap();
    assert_eq!(report.rebased_sources, 1);
    assert_eq!(report.sources_outside, 2);
    assert_eq!(report.sources_missing, 0);
    assert_eq!(fs::read(&archive_path).unwrap(), archive_bytes);

    assert_preserved_artifacts(&dest, &expected_graph, &expected_hashes, &report);

    let canonical_dest = dest.canonicalize().unwrap();
    let dest_db = dest.join(archive::DATABASE_FILE);
    let paths = source_local_paths(&dest_db);
    assert_eq!(
        paths[&1].as_deref(),
        Some(
            canonical_dest
                .join("repos/1/revisions/accepted")
                .to_string_lossy()
                .as_ref()
        )
    );
    // Without a folder root, revisionless Sources stay unchanged as Decision::Outside.
    assert_eq!(paths[&2], original_paths[&2]);
    assert_eq!(paths[&3].as_deref(), Some(OUTSIDE_SOURCE_PATH));

    let queue = send_queue_rows(&dest_db);
    assert_eq!(queue.len(), 3);
    assert_eq!(queue[0].1, "error");
    assert_eq!(queue[0].4.as_deref(), Some(INTERRUPTED_ERROR));
    assert_eq!(queue[1].1, "error");
    assert_eq!(queue[1].4.as_deref(), Some(NOT_STARTED_ERROR));
    assert_eq!(queue[2].1, "done");
    assert_eq!(queue[2].2, OUTSIDE_QUEUE_PATH);
}

#[test]
fn ticket_t_34_rebase_refuses_missing_revision_across_folder_and_archive() {
    let temp = private_temp_dir(None).unwrap();
    for (index, locator, write_file) in [
        (0usize, "1/revisions/missing-folder", false),
        (1usize, "1/file-not-dir", true),
    ] {
        let source = seed_node_installation();
        if write_file {
            fs::write(source.path().join("repos/1/file-not-dir"), b"not a dir").unwrap();
        }
        Connection::open(source.database_path())
            .unwrap()
            .execute(
                "UPDATE source_revisions SET snapshot_locator = ?1 WHERE id = 1",
                [locator],
            )
            .unwrap();

        let before = snapshot(source.path()).unwrap();
        let folder_dest = temp.path().join(format!("folder-{index}"));
        let dry_folder = dry_run(source.path(), Some(&folder_dest)).unwrap();
        assert_eq!(dry_folder.source_paths.missing_revisions, 1);
        let err = import(source.path(), &folder_dest).unwrap_err();
        assert!(matches!(err, ImportError::MissingRevision(1)), "{err:?}");
        assert_refusal_clean(source.path(), &before, &folder_dest);

        let archive_path = temp.path().join(format!("missing-{index}.tar.gz"));
        write_archive_from(source.path(), &archive_path, &[]);
        let archive_bytes = fs::read(&archive_path).unwrap();
        let archive_dest = temp.path().join(format!("archive-{index}"));
        let dry_archive = dry_run(&archive_path, Some(&archive_dest)).unwrap();
        assert_eq!(dry_archive.source_paths.missing_revisions, 1);
        let err = import(&archive_path, &archive_dest).unwrap_err();
        assert!(matches!(err, ImportError::MissingRevision(1)), "{err:?}");
        assert_archive_refusal_clean(&archive_path, &archive_bytes, &archive_dest);
    }
}

fn assert_bad_locators_refused(cases: &[(&str, bool)]) {
    let temp = private_temp_dir(None).unwrap();
    let source = seed_node_installation();
    for (index, &(locator, create_dir)) in cases.iter().enumerate() {
        if create_dir {
            fs::create_dir_all(source.path().join("repos").join(locator)).unwrap();
        }
        Connection::open(source.database_path())
            .unwrap()
            .execute(
                "UPDATE source_revisions SET snapshot_locator = ?1 WHERE id = 1",
                [locator],
            )
            .unwrap();

        let before = snapshot(source.path()).unwrap();
        let folder_dest = temp.path().join(format!("folder-{index}"));
        let dry_folder = dry_run(source.path(), Some(&folder_dest)).unwrap();
        assert_eq!(dry_folder.source_paths.bad_locators, 1, "{locator}");
        let err = import(source.path(), &folder_dest).unwrap_err();
        assert!(
            matches!(err, ImportError::SourcePath(1)),
            "{locator}: {err:?}"
        );
        assert_refusal_clean(source.path(), &before, &folder_dest);

        let archive_path = temp.path().join(format!("bad-loc-{index}.tar.gz"));
        write_archive_from(source.path(), &archive_path, &[]);
        let archive_bytes = fs::read(&archive_path).unwrap();
        let archive_dest = temp.path().join(format!("archive-{index}"));
        let dry_archive = dry_run(&archive_path, Some(&archive_dest)).unwrap();
        assert_eq!(dry_archive.source_paths.bad_locators, 1, "{locator}");
        let err = import(&archive_path, &archive_dest).unwrap_err();
        assert!(
            matches!(err, ImportError::SourcePath(1)),
            "{locator}: {err:?}"
        );
        assert_archive_refusal_clean(&archive_path, &archive_bytes, &archive_dest);
    }
}

#[test]
fn ticket_t_34_rebase_refuses_traversal_locators() {
    assert_bad_locators_refused(&[
        ("../escape", false),
        ("1/../../escape", false),
        (r"..\..\escape", false),
    ]);
}

#[test]
fn ticket_t_34_rebase_refuses_drive_relative_locators() {
    assert_bad_locators_refused(&[
        (r"C:\escape", false),
        ("D:/repos/escape", false),
        // Slashless Windows drive-relative locator must refuse with SourcePath even
        // when a matching directory name exists under `repos/` on POSIX.
        ("C:escape", false),
        ("C:escape", true),
    ]);
}

#[test]
fn ticket_t_34_rebase_refuses_colliding_sources() {
    let temp = private_temp_dir(None).unwrap();

    // Revision 1 collides with revisionless Source 2 pointing into the same folder.
    let folder_mix = seed_node_installation();
    let rev1_path = folder_mix.path().join("repos/1/revisions/accepted");
    Connection::open(folder_mix.database_path())
        .unwrap()
        .execute(
            "UPDATE projects SET local_path = ?1 WHERE id = 2",
            [rev1_path.to_string_lossy().as_ref()],
        )
        .unwrap();
    let before = snapshot(folder_mix.path()).unwrap();
    let dest_mix = temp.path().join("mix");
    let err = import(folder_mix.path(), &dest_mix).unwrap_err();
    assert!(matches!(err, ImportError::SourcesShare(1, 2)), "{err:?}");
    assert_refusal_clean(folder_mix.path(), &before, &dest_mix);

    // Two revisionless Sources pointing at the same repo directory.
    let folder_revless = seed_node_installation();
    let shared = folder_revless.path().join("repos/2/backslash/kit");
    Connection::open(folder_revless.database_path())
        .unwrap()
        .execute(
            "UPDATE projects SET local_path = ?1 WHERE id = 3",
            [shared.to_string_lossy().as_ref()],
        )
        .unwrap();
    let before = snapshot(folder_revless.path()).unwrap();
    let dest_revless = temp.path().join("revless");
    let err = import(folder_revless.path(), &dest_revless).unwrap_err();
    assert!(matches!(err, ImportError::SourcesShare(2, 3)), "{err:?}");
    assert_refusal_clean(folder_revless.path(), &before, &dest_revless);

    // Two Sources with revisions pointing at the same snapshot_locator inside an archive.
    let archive_src = seed_node_installation();
    Connection::open(archive_src.database_path())
        .unwrap()
        .execute_batch(
            "INSERT INTO source_revisions (id, tenant_id, project_id, upstream_revision_key, manifest_digest, snapshot_locator, synced_at)
               VALUES (2, 'default', 2, 'dup', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', '1/revisions/accepted', '2026-10-02T00:00:00.000Z');
             UPDATE projects SET current_source_revision_id = 2 WHERE id = 2;",
        )
        .unwrap();
    let archive_path = temp.path().join("collide.tar.gz");
    write_archive_from(archive_src.path(), &archive_path, &[]);
    let archive_bytes = fs::read(&archive_path).unwrap();
    let dest_archive = temp.path().join("archive-collide");
    let err = import(&archive_path, &dest_archive).unwrap_err();
    assert!(matches!(err, ImportError::SourcesShare(1, 2)), "{err:?}");
    assert_archive_refusal_clean(&archive_path, &archive_bytes, &dest_archive);
}

#[cfg(unix)]
#[test]
fn ticket_t_34_rebase_refuses_symlinks_inside_repos() {
    let temp = private_temp_dir(None).unwrap();
    let outside_file = temp.path().join("outside-target.stl");
    fs::write(&outside_file, b"solid external\nendsolid external\n").unwrap();

    let source = seed_node_installation();
    let symlink_path = source
        .path()
        .join("repos/1/revisions/accepted/escape-link.stl");
    std::os::unix::fs::symlink(&outside_file, &symlink_path).unwrap();
    let before = snapshot(source.path()).unwrap();

    let dry = dry_run(source.path(), None).unwrap();
    assert_eq!(
        dry.unsupported,
        vec![Unsupported {
            root: "repos",
            kind: EntryKind::Link,
            entries: 1,
        }]
    );
    let folder_dest = temp.path().join("symlink-folder-dest");
    let err = import(source.path(), &folder_dest).unwrap_err();
    assert!(
        matches!(&err, ImportError::NotRegular(found) if *found == dry.unsupported),
        "{err:?}"
    );
    assert_refusal_clean(source.path(), &before, &folder_dest);

    // Inner defense-in-depth check: even if a directory symlink reached staging,
    // `verify::rebase_sources` refuses the resolved escape with `SourceEscapes`.
    let stage_repos = temp.path().join("stage/repos");
    fs::create_dir_all(&stage_repos).unwrap();
    let outside_dir = temp.path().join("outside-dir");
    fs::create_dir_all(&outside_dir).unwrap();
    std::os::unix::fs::symlink(&outside_dir, stage_repos.join("escaped-rev")).unwrap();
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE projects (id INTEGER PRIMARY KEY, local_path TEXT, current_source_revision_id INTEGER);
         CREATE TABLE source_revisions (id INTEGER PRIMARY KEY, snapshot_locator TEXT);
         INSERT INTO source_revisions VALUES (1, 'escaped-rev');
         INSERT INTO projects VALUES (1, '/ignored', 1);",
    )
    .unwrap();
    let escape_err =
        verify::rebase_sources(&db, None, &stage_repos, &temp.path().join("dest/repos"))
            .unwrap_err();
    assert!(
        matches!(escape_err, ImportError::SourceEscapes(1)),
        "{escape_err:?}"
    );
}

#[test]
fn ticket_t_34_rebase_refuses_unsafe_archive_entries() {
    let temp = private_temp_dir(None).unwrap();
    let clean_source = seed_node_installation();
    let cases = [
        UnsafeArchiveCase {
            label: "foreign-root",
            entry: RawTarEntry {
                raw_name: b"evil/payload.stl",
                kind: EntryType::Regular,
                payload: b"payload",
                link_target: None,
            },
            expected_msg: "Unexpected backup entry: evil/payload.stl",
        },
        UnsafeArchiveCase {
            label: "traversal-top",
            entry: RawTarEntry {
                raw_name: b"../escape",
                kind: EntryType::Regular,
                payload: b"payload",
                link_target: None,
            },
            expected_msg: "Unsafe backup entry path",
        },
        UnsafeArchiveCase {
            label: "traversal-nested",
            entry: RawTarEntry {
                raw_name: b"repos/../../escape",
                kind: EntryType::Regular,
                payload: b"payload",
                link_target: None,
            },
            expected_msg: "Unsafe backup entry path",
        },
        UnsafeArchiveCase {
            label: "traversal-backslash",
            entry: RawTarEntry {
                raw_name: b"repos\\..\\escape",
                kind: EntryType::Regular,
                payload: b"payload",
                link_target: None,
            },
            expected_msg: "Unsafe backup entry path",
        },
        UnsafeArchiveCase {
            label: "archive-symlink",
            entry: RawTarEntry {
                raw_name: b"repos/1/evil-link",
                kind: EntryType::Symlink,
                payload: b"",
                link_target: Some("/etc/passwd"),
            },
            expected_msg: "Unsupported backup entry type",
        },
    ];
    for case in cases {
        let archive_path = temp.path().join(format!("{}.tar.gz", case.label));
        write_archive_from(clean_source.path(), &archive_path, &[case.entry]);
        let archive_bytes = fs::read(&archive_path).unwrap();
        let dest = temp.path().join(format!("dest-{}", case.label));
        let err = import(&archive_path, &dest).unwrap_err();
        let ImportError::InvalidArchive(detail) = &err else {
            panic!("{}: expected InvalidArchive, got {err:?}", case.label);
        };
        assert!(
            detail.contains(case.expected_msg),
            "{}: {detail}",
            case.label
        );
        assert_archive_refusal_clean(&archive_path, &archive_bytes, &dest);
    }
}

#[test]
fn ticket_t_34_rebase_send_queue_escape_and_external_paths() {
    let temp = private_temp_dir(None).unwrap();
    let cases = [
        "exports/../escape.3mf",
        "exports/sub/../../escape.3mf",
        "exports/../repos/cross-root.3mf",
        "exports/C:drive-relative.3mf",
    ];
    for (index, rel_escape) in cases.into_iter().enumerate() {
        let source = seed_node_installation();
        let escaping = source.path().join(rel_escape);
        let conn = Connection::open(source.database_path()).unwrap();
        put_setting(
            &conn,
            "printer.send_queue",
            &json!([{
                "id": "escape-job",
                "filename": "escape.3mf",
                "artifact_path": escaping,
                "printer_id": "fixture",
                "profile_id": 1,
                "state": "sending",
                "created_at": "2026-10-05T19:00:00.000Z",
                "updated_at": "2026-10-05T19:00:00.000Z"
            }])
            .to_string(),
        );
        drop(conn);

        let before = snapshot(source.path()).unwrap();
        let dry = dry_run(source.path(), None).unwrap();
        assert!(
            dry.settings
                .faults
                .iter()
                .any(|f| f.name.contains("artifact_path leaves the installation")),
            "{rel_escape}: {dry}"
        );
        let dest = temp.path().join(format!("escape-{index}"));
        let err = import(source.path(), &dest).unwrap_err();
        assert!(
            matches!(
                &err,
                ImportError::Settings(faults)
                    if faults.iter().any(|f| f.name.contains("artifact_path leaves the installation"))
            ),
            "{rel_escape}: {err:?}"
        );
        assert_refusal_clean(source.path(), &before, &dest);
    }

    // External artifact_path outside `<source>` is kept byte-for-byte (not rewritten or refused).
    let ext_source = seed_node_installation();
    let conn = Connection::open(ext_source.database_path()).unwrap();
    put_setting(
        &conn,
        "printer.send_queue",
        &json!([{
            "id": "outside-job",
            "filename": "done.3mf",
            "artifact_path": OUTSIDE_QUEUE_PATH,
            "printer_id": "fixture",
            "profile_id": 1,
            "state": "done",
            "created_at": "2026-10-05T19:20:00.000Z",
            "updated_at": "2026-10-05T19:25:00.000Z"
        }])
        .to_string(),
    );
    drop(conn);
    let ext_dest = temp.path().join("external-kept");
    import(ext_source.path(), &ext_dest).unwrap();
    assert_eq!(
        send_queue_rows(&ext_dest.join(archive::DATABASE_FILE)),
        vec![(
            "outside-job".into(),
            "done".into(),
            OUTSIDE_QUEUE_PATH.into(),
            None,
            None,
        )]
    );
}

#[test]
fn ticket_t_34_rebase_refuses_non_default_tenant_rows() {
    let temp = private_temp_dir(None).unwrap();

    // Case 1: Single non-default tenant across print_progress (while Builds/Sources are default).
    let non_default_progress = seed_node_installation();
    Connection::open(non_default_progress.database_path())
        .unwrap()
        .execute("UPDATE print_progress SET tenant_id = 'tenant-alpha'", [])
        .unwrap();
    let before = snapshot(non_default_progress.path()).unwrap();
    let dest1 = temp.path().join("folder-non-default");
    let err = import(non_default_progress.path(), &dest1).unwrap_err();
    assert!(
        matches!(&err, ImportError::Installation { value, rows: 2 } if value == "tenant-alpha"),
        "{err:?}"
    );
    assert_refusal_clean(non_default_progress.path(), &before, &dest1);

    let archive1 = temp.path().join("non-default.tar.gz");
    write_archive_from(non_default_progress.path(), &archive1, &[]);
    let bytes1 = fs::read(&archive1).unwrap();
    let dest1_arch = temp.path().join("archive-non-default");
    let err = import(&archive1, &dest1_arch).unwrap_err();
    assert!(
        matches!(&err, ImportError::Installation { value, rows: 2 } if value == "tenant-alpha"),
        "{err:?}"
    );
    assert_archive_refusal_clean(&archive1, &bytes1, &dest1_arch);

    // Case 2: Split tenants in projects (default + tenant-beta).
    let split_projects = seed_node_installation();
    Connection::open(split_projects.database_path())
        .unwrap()
        .execute(
            "UPDATE projects SET tenant_id = 'tenant-beta' WHERE id = 3",
            [],
        )
        .unwrap();
    let before_split = snapshot(split_projects.path()).unwrap();
    let dest2 = temp.path().join("folder-split");
    let err = import(split_projects.path(), &dest2).unwrap_err();
    assert!(
        matches!(&err, ImportError::SplitTenants(tenants) if tenants == &["default", "tenant-beta"]),
        "{err:?}"
    );
    assert_refusal_clean(split_projects.path(), &before_split, &dest2);

    let archive2 = temp.path().join("split.tar.gz");
    write_archive_from(split_projects.path(), &archive2, &[]);
    let bytes2 = fs::read(&archive2).unwrap();
    let dest2_arch = temp.path().join("archive-split");
    let err = import(&archive2, &dest2_arch).unwrap_err();
    assert!(
        matches!(&err, ImportError::SplitTenants(tenants) if tenants == &["default", "tenant-beta"]),
        "{err:?}"
    );
    assert_archive_refusal_clean(&archive2, &bytes2, &dest2_arch);
}
