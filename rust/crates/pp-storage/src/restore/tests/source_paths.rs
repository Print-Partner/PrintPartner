//! GRE-2332: a Source's stored path follows its snapshot into the data
//! directory that is open, after a restore or a move.

use super::*;
use crate::restore::CONFIRMATION;

const OLD: &str = "/gone/print-partner/repos/1/revisions/r1";

/// Source 1 has a revision with files. Source 2's snapshot is missing, 3 was
/// never synced, and 4's revision names a folder of Source 1.
fn seed(installation: &Installation, root: &Path, old: &str) {
    let db = Connection::open(installation.database_path()).unwrap();
    for (id, revision, path) in [
        (1, Some("1/revisions/r1"), old),
        (2, Some("2/revisions/r1"), "/gone/two"),
        (3, None, "/gone/three"),
        (4, Some("1/revisions/r1"), "/gone/four"),
    ] {
        db.execute(
            "INSERT INTO projects(id,tenant_id,name,url,source_kind,local_path) VALUES(?1,'default','Kit '||?1,'','local',?2)",
            rusqlite::params![id, path],
        )
        .unwrap();
        if let Some(locator) = revision {
            db.execute(
                "INSERT INTO source_revisions(id,tenant_id,project_id,upstream_revision_key,manifest_digest,snapshot_locator,synced_at) VALUES(?1*10,'default',?1,'r1','d'||?1,?2,'2026-11-12T00:00:00.000Z')",
                rusqlite::params![id, locator],
            )
            .unwrap();
            db.execute(
                "UPDATE projects SET current_source_revision_id=?1*10 WHERE id=?1",
                [id],
            )
            .unwrap();
        }
    }
    let snapshot = root.join("repos/1/revisions/r1");
    std::fs::create_dir_all(&snapshot).unwrap();
    std::fs::write(snapshot.join("part.stl"), b"solid kit\n").unwrap();
}

fn stored_paths(root: &Path) -> Vec<String> {
    Connection::open(root.join(archive::DATABASE_FILE))
        .unwrap()
        .prepare("SELECT local_path FROM projects ORDER BY id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn expected(root: &Path) -> Vec<String> {
    let snapshot = root.canonicalize().unwrap().join("repos/1/revisions/r1");
    vec![
        snapshot.to_str().unwrap().into(),
        "/gone/two".into(),
        "/gone/three".into(),
        "/gone/four".into(),
    ]
}

/// `state` without the one table the recovery may write.
fn without_projects(root: &Path) -> BTreeMap<String, String> {
    let mut state = state(root);
    assert!(state.remove("table projects").is_some());
    state
}

#[test]
fn opening_a_moved_data_directory_points_sources_at_its_own_snapshots() {
    let (installation, root) = installation();
    let elsewhere = tempfile::tempdir().unwrap();
    std::fs::write(elsewhere.path().join("other.stl"), b"other").unwrap();
    // The old location still exists and holds different files.
    let old = elsewhere.path().to_str().unwrap();
    open(&root).unwrap().shutdown().unwrap();
    seed(&installation, &root, old);
    let before = without_projects(&root);

    open(&root).unwrap().shutdown().unwrap();
    assert_eq!(stored_paths(&root), expected(&root));
    assert_eq!(without_projects(&root), before);

    let settled = state(&root);
    open(&root).unwrap().shutdown().unwrap();
    assert_eq!(state(&root), settled, "a second open changes nothing");
}

#[test]
fn a_restore_into_another_data_directory_points_sources_at_the_restored_files() {
    let (from, from_root) = installation();
    seed(&from, &from_root, OLD);
    let owner = open(&from_root).unwrap();
    let kept = tempfile::NamedTempFile::new().unwrap();
    let export = owner.installation().unwrap().export_backup("test").unwrap();
    std::fs::copy(&export.path, kept.path()).unwrap();
    owner.shutdown().unwrap();
    let backed_up = without_projects(&from_root);
    drop(from);

    let (_to, to_root) = installation();
    let owner = open(&to_root).unwrap();
    let client = owner.installation().unwrap();
    let staged = stage(&client, kept.path()).unwrap();
    client.activate(&staged.restore_id, CONFIRMATION).unwrap();
    // Before any restart: activation reopens the database itself.
    assert_eq!(stored_paths(&to_root), expected(&to_root));
    assert_eq!(without_projects(&to_root), backed_up);
    owner.shutdown().unwrap();
    let settled = state(&to_root);
    open(&to_root).unwrap().shutdown().unwrap();
    assert_eq!(state(&to_root), settled, "a restart changes nothing");
}

#[test]
fn a_snapshot_linked_out_of_its_source_folder_is_not_adopted() {
    let (installation, root) = installation();
    seed(&installation, &root, OLD);
    let outside = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.join("repos/2/revisions")).unwrap();
    std::os::unix::fs::symlink(outside.path(), root.join("repos/2/revisions/r1")).unwrap();
    open(&root).unwrap().shutdown().unwrap();
    assert_eq!(stored_paths(&root), expected(&root));
}
