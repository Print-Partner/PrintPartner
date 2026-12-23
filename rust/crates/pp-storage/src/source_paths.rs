//! Keeps `projects.local_path` on this data directory's own snapshots.
//!
//! The column holds an absolute path, so a restore into another folder, or
//! moving the data directory, leaves it naming the old location.

use crate::working_drafts::source_reads::revision_root;
use anyhow::Result;
use rusqlite::{Connection, TransactionBehavior, params};
use std::path::Path;

/// Sets each Source's stored path to its current revision's snapshot under
/// `data_dir`, the path sync and import store. A Source with no revision, or
/// whose snapshot is missing here, keeps what it stored.
pub(crate) fn recover(connection: &mut Connection, data_dir: &Path) -> Result<()> {
    let repos = data_dir.join("repos");
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let sources = tx
        .prepare(
            "SELECT p.id, p.local_path, r.snapshot_locator FROM projects p \
             JOIN source_revisions r ON r.id = p.current_source_revision_id \
             AND r.project_id = p.id AND r.tenant_id = p.tenant_id",
        )?
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (source, stored, locator) in sources {
        if revision_root(&repos, source, &locator).is_none() {
            continue;
        }
        let path = pp_os::display_path(&repos.join(&locator));
        let path = path.to_string_lossy();
        if stored.as_deref() != Some(&*path) {
            tx.execute(
                "UPDATE projects SET local_path=?1 WHERE id=?2",
                params![path, source],
            )?;
        }
    }
    tx.commit()?;
    Ok(())
}
