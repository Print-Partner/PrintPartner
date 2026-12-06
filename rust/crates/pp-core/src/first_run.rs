//! First-run setup's one view of a data folder, and its one way to run the
//! Node import. Everything here reads, except [`import_node`], which writes
//! only through `node_import::import` into its destination. Nothing here
//! opens a source for writing, and nothing here empties or deletes a folder.

use crate::node_import::{self, Destination, ImportError, ImportReport, REPORT_FILE, STAGE};
use pp_storage::ownership_marker::{self, MarkerState};
use std::{fmt, io::Read, path::Path};

#[cfg(test)]
mod tests;

const DATABASE: &str = "print-partner.db";
const NODE_LEASE: &str = ".desktop-lease";
const MAX_REPORT_BYTES: u64 = 256 * 1024;

/// What a data folder holds, as the runtime and the import see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataFolder {
    /// Absent, or a folder the importer accepts as its destination.
    Empty,
    /// A valid ownership marker. `imported` is true when the folder holds a
    /// complete `import-report.json`.
    Installed { imported: bool },
    /// No marker, a database, no Node lease. It is a stopped Node
    /// installation, or an import that failed while moving its copy into
    /// place without writing a report. Nothing on disk tells the two apart.
    UnmarkedDatabase,
    /// No marker, a Node database and a lease: Node runs there or stopped
    /// without releasing it.
    NodeLeased,
    /// No marker and the import's stage or report, or a marked folder whose
    /// `import-report.json` is incomplete, malformed, oversized, or unreadable.
    Unfinished(Unfinished),
    /// Anything else, including a folder that could not be read. The writer
    /// accepts or refuses it with its own reason.
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unfinished {
    StagePresent,
    /// The import moved its copy into place and has not written the marker.
    Unmarked,
    /// Marked as Rust-owned, with an `import-report.json` that is incomplete,
    /// malformed, oversized, or unreadable.
    IncompleteReport,
}

fn read_report_bytes(path: &Path) -> Option<Vec<u8>> {
    let metadata = path.symlink_metadata().ok()?;
    if !metadata.is_file() {
        return None;
    }
    let file = pp_os::open_read_nofollow(path).ok()?;
    if !pp_os::status_of(&file).is_ok_and(|status| status.is_file()) {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_REPORT_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_REPORT_BYTES {
        return None;
    }
    Some(bytes)
}

fn report_is_complete(path: &Path) -> bool {
    let Some(bytes) = read_report_bytes(path) else {
        return false;
    };
    serde_json::from_slice::<serde_json::Value>(&bytes)
        .ok()
        .and_then(|value| value.get("complete").and_then(serde_json::Value::as_bool))
        == Some(true)
}

/// Path-free counts and schema versions read from `import-report.json`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
pub struct ImportSummary {
    pub complete: bool,
    pub source_schema: u64,
    pub schema: u64,
    pub builds: u64,
    pub sources: u64,
    pub printers: u64,
    pub unmatched_prints: u64,
    pub rebased_sources: u64,
    pub sources_outside: u64,
    pub sources_missing: u64,
    pub verified_tables: u64,
    pub verified_rows: u64,
    pub files: u64,
    pub bytes: u64,
}

/// Why [`read_import_summary`] could not read a completed import report.
/// Holds no path so HTTP error responses stay path-free.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportSummaryError {
    Unavailable,
}

impl fmt::Display for ImportSummaryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable => {
                f.write_str("Import summary is incomplete, malformed, or unreadable.")
            }
        }
    }
}

impl std::error::Error for ImportSummaryError {}

/// Reads the path-free summary from `folder/import-report.json` without
/// following a link at `import-report.json` or writing to `folder`.
/// Returns `Ok(None)` when no report file exists, and
/// `Err(ImportSummaryError::Unavailable)` when the report is non-regular,
/// unreadable, oversized, malformed, missing required fields, or incomplete.
pub fn read_import_summary(folder: &Path) -> Result<Option<ImportSummary>, ImportSummaryError> {
    let report = folder.join(REPORT_FILE);
    match report.symlink_metadata() {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Ok(metadata) if metadata.is_file() => {}
        _ => return Err(ImportSummaryError::Unavailable),
    }
    let bytes = read_report_bytes(&report).ok_or(ImportSummaryError::Unavailable)?;
    let summary: ImportSummary =
        serde_json::from_slice(&bytes).map_err(|_| ImportSummaryError::Unavailable)?;
    if !summary.complete {
        return Err(ImportSummaryError::Unavailable);
    }
    Ok(Some(summary))
}

/// Reads `folder` without writing and without creating it. Follows a link at
/// `folder` itself, as startup and the importer do, but not a link at its
/// marker or its top-level names. `Empty` is the importer's own rule.
pub fn survey(folder: &Path) -> DataFolder {
    match folder.metadata() {
        Ok(metadata) if metadata.is_dir() => {}
        // A dangling link is not absent: the importer cannot create a folder there.
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                && node_import::inspect_destination(folder) == Destination::Free =>
        {
            return DataFolder::Empty;
        }
        _ => return DataFolder::Other,
    }
    match ownership_marker::inspect(folder) {
        MarkerState::Valid(_) => {
            let report = folder.join(REPORT_FILE);
            match report.symlink_metadata() {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return DataFolder::Installed { imported: false };
                }
                Ok(metadata) if metadata.is_file() && report_is_complete(&report) => {
                    return DataFolder::Installed { imported: true };
                }
                _ => return DataFolder::Unfinished(Unfinished::IncompleteReport),
            }
        }
        MarkerState::Refused(_) => return DataFolder::Other,
        MarkerState::Absent => {}
    }
    let Ok(names) = std::fs::read_dir(folder).and_then(|entries| {
        entries
            .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
            .collect::<std::io::Result<Vec<_>>>()
    }) else {
        return DataFolder::Other;
    };
    let has = |wanted: &str| names.iter().any(|name| name == wanted);
    if has(STAGE) {
        DataFolder::Unfinished(Unfinished::StagePresent)
    } else if has(REPORT_FILE) {
        DataFolder::Unfinished(Unfinished::Unmarked)
    } else if has(DATABASE) && has(NODE_LEASE) {
        DataFolder::NodeLeased
    } else if has(DATABASE) {
        DataFolder::UnmarkedDatabase
    } else if node_import::inspect_destination(folder) == Destination::Free {
        DataFolder::Empty
    } else {
        DataFolder::Other
    }
}

impl fmt::Display for DataFolder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "absent or empty; import again into it or into another empty folder",
            Self::Installed { imported: true } => {
                "an imported installation, ready to start with --data"
            }
            Self::Installed { imported: false } => "a Rust installation, not an import destination",
            Self::UnmarkedDatabase => {
                "a database without an ownership marker: a Node installation, or an import \
                 that failed while moving its copy into place; not an import destination"
            }
            Self::NodeLeased => {
                "a Node installation that is running or did not shut down, not an import destination"
            }
            Self::Unfinished(Unfinished::IncompleteReport) => {
                "an incomplete Node import whose import report is incomplete, malformed, or \
                 unreadable; Rust-only startup refuses it; import again into a new, empty folder"
            }
            Self::Unfinished(_) => {
                "an import that did not finish or is still running; Rust-only startup refuses \
                 it; import again into a new, empty folder"
            }
            Self::Other => "not an import destination",
        })
    }
}

/// One import attempt and the state it left its destination in.
#[derive(Debug)]
pub struct Attempt {
    pub result: AttemptResult,
    pub destination: LeftBehind,
}

/// What an import attempt left at its destination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeftBehind {
    /// What [`survey`] reads there now.
    Surveyed(DataFolder),
    /// Empty before this attempt and an unmarked database after it: the
    /// importer failed after moving the database in. [`survey`] alone cannot
    /// tell this folder from a Node installation.
    PartialCopy,
}

impl fmt::Display for LeftBehind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Surveyed(folder) => write!(f, "{folder}"),
            Self::PartialCopy => f.write_str(
                "this import's partial copy, without an ownership marker; not an import \
                 destination; import again into a new, empty folder",
            ),
        }
    }
}

#[derive(Debug)]
pub enum AttemptResult {
    Imported(ImportReport),
    /// The source or destination was refused as it is.
    Refused(ImportError),
    /// Reading or writing failed partway. The source is unchanged.
    Failed(ImportError),
}

impl From<ImportError> for AttemptResult {
    fn from(error: ImportError) -> Self {
        match error {
            ImportError::Io { .. }
            | ImportError::Sqlite(_)
            | ImportError::CopyMismatch(_)
            | ImportError::Flush { .. } => Self::Failed(error),
            _ => Self::Refused(error),
        }
    }
}

impl fmt::Display for AttemptResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Imported(report) => write!(f, "{report}"),
            Self::Refused(error) => write!(f, "import refused: {error}"),
            Self::Failed(error) => write!(f, "import failed: {error}"),
        }
    }
}

/// Runs `node_import::import` once and says what it left at `destination`.
/// The importer keeps every refusal and limit it has. Synchronous and long
/// (minutes per 10 GB): call it off the async runtime.
pub fn import_node(source: &Path, destination: &Path) -> Attempt {
    attempt_with(destination, || node_import::import(source, destination))
}

fn attempt_with(
    destination: &Path,
    run: impl FnOnce() -> Result<ImportReport, ImportError>,
) -> Attempt {
    let before = survey(destination);
    let result = run().map_or_else(AttemptResult::from, AttemptResult::Imported);
    let destination = match (before, survey(destination)) {
        (DataFolder::Empty, DataFolder::UnmarkedDatabase) => LeftBehind::PartialCopy,
        (_, after) => LeftBehind::Surveyed(after),
    };
    Attempt {
        result,
        destination,
    }
}

/// Why startup did not open a data folder: it holds an import that did not
/// finish, is still running, or left an incomplete import report.
/// Holds no path, so a dialog can show it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StartRefusal(pub Unfinished);

impl fmt::Display for StartRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.0 {
            Unfinished::StagePresent | Unfinished::Unmarked => {
                "This data folder holds an import that did not finish or is still running. Print \
                 Partner does not open it, and the Node folder it came from is unchanged. Import again \
                 into a new, empty folder."
            }
            Unfinished::IncompleteReport => {
                "This data folder holds an incomplete Node import (its import report is incomplete, \
                 malformed, or unreadable). Print Partner does not open it, and the Node folder it came \
                 from is unchanged. Import again into a new, empty folder."
            }
        })
    }
}

impl std::error::Error for StartRefusal {}

/// Refuses a folder that holds the import's stage or its report, before
/// startup touches the folder. Only Rust-only startup (`desktop_rebuild` and
/// `PP_DESKTOP_REBUILD=1`) calls this; a Node-backed start does not. Every
/// other folder goes on to the writer's marker decision. An import that
/// failed while moving its copy into place is a
/// [`DataFolder::UnmarkedDatabase`] and goes on too: release builds refuse it
/// at the marker check, and builds with `test-unmarked-writer` open it, as
/// they open Node folders on purpose.
pub fn admit_folder(folder: &Path) -> Result<(), StartRefusal> {
    match survey(folder) {
        DataFolder::Unfinished(stage) => Err(StartRefusal(stage)),
        DataFolder::Empty
        | DataFolder::Installed { .. }
        | DataFolder::UnmarkedDatabase
        | DataFolder::NodeLeased
        | DataFolder::Other => Ok(()),
    }
}
