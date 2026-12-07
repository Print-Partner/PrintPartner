//! Snapshot of SQLite table rows and file digests under a data directory.

use rusqlite::{OpenFlags, types::ValueRef};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, io,
    path::{Path, PathBuf, StripPrefixError},
    time::Duration,
};

/// Why capturing a [`StateGraph`] failed.
#[derive(Debug)]
pub enum StateGraphError {
    Io(io::Error),
    Sqlite(rusqlite::Error),
    StripPrefix(StripPrefixError),
    NonUtf8Path(PathBuf),
}

impl fmt::Display for StateGraphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => error.fmt(f),
            Self::Sqlite(error) => error.fmt(f),
            Self::StripPrefix(error) => error.fmt(f),
            Self::NonUtf8Path(path) => write!(f, "non-UTF-8 path: {}", path.display()),
        }
    }
}

impl std::error::Error for StateGraphError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Sqlite(error) => Some(error),
            Self::StripPrefix(error) => Some(error),
            Self::NonUtf8Path(_) => None,
        }
    }
}

impl From<io::Error> for StateGraphError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<rusqlite::Error> for StateGraphError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

impl From<StripPrefixError> for StateGraphError {
    fn from(error: StripPrefixError) -> Self {
        Self::StripPrefix(error)
    }
}

/// Every row of every table in each SQLite database under a data directory,
/// plus the SHA-256 of every other file. Rows are JSON arrays in column order
/// (blobs, and text that is not valid UTF-8, hex-encoded),
/// sorted, so equal graphs compare equal regardless of physical row order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateGraph {
    tables: BTreeMap<String, Vec<String>>,
    files: BTreeMap<String, String>,
}

impl StateGraph {
    /// Captures every SQLite table's rows and every non-sidecar file's SHA-256
    /// digest under `root`.
    pub fn capture(root: &Path) -> Result<Self, StateGraphError> {
        let mut graph = Self {
            tables: BTreeMap::new(),
            files: BTreeMap::new(),
        };
        let mut pending = vec![root.to_path_buf()];
        while let Some(directory) = pending.pop() {
            for entry in std::fs::read_dir(&directory)? {
                let entry = entry?;
                let path = entry.path();
                let name = path
                    .strip_prefix(root)?
                    .to_str()
                    .ok_or_else(|| StateGraphError::NonUtf8Path(path.clone()))?
                    .replace('\\', "/");
                if entry.file_type()?.is_dir() {
                    pending.push(path);
                } else if name.ends_with(".db") {
                    graph.read_database(&name, &path)?;
                } else if !["-wal", "-shm", "-journal"]
                    .iter()
                    .any(|suffix| name.ends_with(&format!(".db{suffix}")))
                {
                    let digest = Sha256::digest(std::fs::read(&path)?);
                    graph.files.insert(name, hex::encode(digest));
                }
            }
        }
        Ok(graph)
    }

    fn read_database(&mut self, name: &str, path: &Path) -> Result<(), StateGraphError> {
        let db = rusqlite::Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.busy_timeout(Duration::from_secs(5))?;
        let tables = db
            .prepare(
                "SELECT name FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
            )?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for table in tables {
            let mut statement =
                db.prepare(&format!("SELECT * FROM \"{}\"", table.replace('"', "\"\"")))?;
            let width = statement.column_count();
            let mut rows = statement
                .query_map([], |row| {
                    (0..width)
                        .map(|index| {
                            Ok(match row.get_ref(index)? {
                                ValueRef::Null => Value::Null,
                                ValueRef::Integer(value) => json!(value),
                                ValueRef::Real(value) => json!(value),
                                ValueRef::Text(value) => match std::str::from_utf8(value) {
                                    Ok(text) => json!(text),
                                    Err(_) => json!({ "text": hex::encode(value) }),
                                },
                                ValueRef::Blob(value) => json!({ "blob": hex::encode(value) }),
                            })
                        })
                        .collect::<rusqlite::Result<Vec<_>>>()
                        .map(|cells| Value::Array(cells).to_string())
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows.sort();
            self.tables.insert(format!("{name}/{table}"), rows);
        }
        Ok(())
    }

    /// Rows in `table`, named `<database file>/<table>`; `None` if it is absent.
    pub fn rows(&self, table: &str) -> Option<usize> {
        self.tables.get(table).map(Vec::len)
    }

    /// Names of the tables and files that differ between `self` and `after`,
    /// sorted; a table or file that exists on only one side is included.
    pub fn changed(&self, after: &Self) -> Vec<String> {
        fn differing<V: PartialEq>(
            before: &BTreeMap<String, V>,
            after: &BTreeMap<String, V>,
        ) -> BTreeSet<String> {
            before
                .keys()
                .chain(after.keys())
                .filter(|key| before.get(*key) != after.get(*key))
                .cloned()
                .collect()
        }
        let mut changed = differing(&self.tables, &after.tables);
        changed.extend(differing(&self.files, &after.files));
        changed.into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::private_temp_dir;
    use rusqlite::Connection;

    #[test]
    fn capture_and_changed_detect_sqlite_and_file_mutations_while_ignoring_sidecars() {
        let dir = private_temp_dir(None).unwrap();
        let root = dir.path();
        let db = Connection::open(root.join("print-partner.db")).unwrap();
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE t(a INTEGER, b TEXT, c BLOB);
             INSERT INTO t VALUES (1, 'x', x'00ff'), (2, NULL, NULL);",
        )
        .unwrap();
        std::fs::create_dir(root.join("nested")).unwrap();
        std::fs::write(root.join("nested/file.txt"), "one").unwrap();

        let initial = StateGraph::capture(root).unwrap();
        assert_eq!(initial.rows("print-partner.db/t"), Some(2));
        assert_eq!(initial.rows("print-partner.db/missing"), None);
        assert_eq!(StateGraph::capture(root).unwrap(), initial);
        assert!(initial.changed(&initial).is_empty());

        db.execute("UPDATE t SET b = 'y' WHERE a = 1", []).unwrap();
        let updated = StateGraph::capture(root).unwrap();
        assert_eq!(initial.changed(&updated), ["print-partner.db/t"]);

        db.execute("UPDATE t SET b = CAST(x'ff' AS TEXT) WHERE a = 1", [])
            .unwrap();
        let invalid_ff = StateGraph::capture(root).unwrap();
        db.execute("UPDATE t SET b = CAST(x'fe' AS TEXT) WHERE a = 1", [])
            .unwrap();
        assert_eq!(
            invalid_ff.changed(&StateGraph::capture(root).unwrap()),
            ["print-partner.db/t"]
        );

        std::fs::write(root.join("nested/file.txt"), "two").unwrap();
        std::fs::write(root.join("added.json"), "{}").unwrap();
        let other = Connection::open(root.join("nested/other.db")).unwrap();
        other.execute_batch("CREATE TABLE u(v INTEGER);").unwrap();
        drop(other);

        let changed = StateGraph::capture(root).unwrap();
        assert_eq!(
            updated.changed(&changed),
            [
                "added.json",
                "nested/file.txt",
                "nested/other.db/u",
                "print-partner.db/t",
            ]
        );
    }

    #[test]
    fn capture_returns_typed_error_for_missing_directory() {
        let dir = private_temp_dir(None).unwrap();
        let missing = dir.path().join("does-not-exist");
        let err = StateGraph::capture(&missing).unwrap_err();
        assert!(matches!(err, StateGraphError::Io(_)));
        assert!(!err.to_string().is_empty());
    }
}
