use crate::{
    command::{Event, Request},
    domain::*,
    error::*,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use std::{path::Path, sync::Arc};

pub type Blobs = Map<Vec<u8>>;
pub fn hash(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}
// Reading a live WAL via SQLite can create or repair shared memory even when
// the connection is read-only. Recover sidecars on a disposable copy first.
fn check_version(dir: &Path, path: &Path) -> Result<()> {
    use std::{fs, io::Read};
    let sidecars = ["next.sqlite3-wal", "next.sqlite3-journal"];
    let mut active = Vec::new();
    for name in sidecars {
        let p = dir.join(name);
        if p.try_exists()? && p.metadata()?.len() > 0 {
            active.push((p, name));
        }
    }
    let version = if !active.is_empty() {
        let tmp = tempfile::tempdir_in(dir)?;
        let db = tmp.path().join("next.sqlite3");
        fs::copy(path, &db)?;
        for (source, name) in active {
            fs::copy(source, tmp.path().join(name))?;
        }
        Connection::open(db)?.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))?
    } else if path.try_exists()? && path.metadata()?.len() > 0 {
        let mut header = [0; 64];
        fs::File::open(path)?.read_exact(&mut header)?;
        u32::from_be_bytes([header[60], header[61], header[62], header[63]])
    } else {
        return Ok(());
    };
    if version > crate::release::SCHEMA {
        return Err(Error::Schema);
    }
    Ok(())
}

pub struct Store {
    pub(crate) db: Connection,
    pub(crate) state: Arc<State>,
    pub(crate) secrets: crate::secrets::Secrets,
    _lock: std::fs::File,
}
impl Store {
    pub fn window_port(&self) -> Result<Option<u16>> {
        Ok(self.private("window_port")?.and_then(|v| v.parse().ok()))
    }
    pub fn remember_window_port(&self, port: u16) -> Result<()> {
        self.set_private("window_port", &port.to_string())
    }
    pub fn open(dir: &Path) -> Result<Self> {
        ensure(
            !dir.join("print-partner.db").try_exists()?
                && !dir.join(".desktop-lease").try_exists()?
                && !dir.join(".pp-rust-owned.json").try_exists()?,
            "Choose a separate directory. Use Import for an earlier workshop.",
        )?;
        std::fs::create_dir_all(dir)?;
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join("next.lock"))?;
        lock.try_lock().map_err(|_| {
            Error::Conflict("Another Print Partner process is using this directory.".into())
        })?;
        let path = dir.join("next.sqlite3");
        check_version(dir, &path)?;
        let db = Connection::open(path)?;
        let version: u32 = db.query_row("pragma user_version", [], |r| r.get(0))?;
        if version > crate::release::SCHEMA {
            return Err(Error::Schema);
        }
        ensure(
            db.query_row("PRAGMA quick_check(1)", [], |row| row.get::<_, String>(0))? == "ok",
            "The database failed its integrity check. Use a separate backup.",
        )?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON;
        BEGIN IMMEDIATE;
        CREATE TABLE IF NOT EXISTS journal(version INTEGER PRIMARY KEY,id TEXT UNIQUE NOT NULL,event BLOB NOT NULL,digest TEXT NOT NULL,receipt TEXT NOT NULL) STRICT;
        CREATE TABLE IF NOT EXISTS assets(hash TEXT PRIMARY KEY,body BLOB NOT NULL) STRICT;
        CREATE TABLE IF NOT EXISTS private(key TEXT PRIMARY KEY,value TEXT NOT NULL) STRICT;
        CREATE TABLE IF NOT EXISTS preview(id TEXT PRIMARY KEY,stl BLOB NOT NULL,glb BLOB NOT NULL) STRICT;
        CREATE TABLE IF NOT EXISTS outbox(id TEXT PRIMARY KEY,service TEXT NOT NULL,account TEXT NOT NULL,burst TEXT NOT NULL,details TEXT NOT NULL,status TEXT NOT NULL,at INTEGER NOT NULL) STRICT;
        CREATE INDEX IF NOT EXISTS outbox_pending ON outbox(status,at);
        UPDATE outbox SET status='unknown' WHERE status='sending';")?;
        db.execute(
            "INSERT OR IGNORE INTO private VALUES('library',?)",
            [uuid::Uuid::new_v4().to_string()],
        )?;
        let mut state = State::default();
        {
            let mut query =
                db.prepare("SELECT version,id,event,digest,receipt FROM journal ORDER BY version")?;
            let mut rows = query.query([])?;
            while let Some(row) = rows.next()? {
                let bytes: Vec<u8> = row.get(2)?;
                let e: Event = serde_json::from_slice(&bytes)?;
                ensure(
                    hash(&bytes) == row.get::<_, String>(3)?
                        && e.input.request == row.get::<_, String>(1)?,
                    "Damaged journal event. Open a known good backup in a new directory.",
                )?;
                state.apply(&e)?;
                ensure(
                    i64::try_from(state.version).ok() == Some(row.get::<_, i64>(0)?)
                        && serde_json::to_string(state.history.last().ok_or(Error::Interrupted)?)?
                            == row.get::<_, String>(4)?,
                    "Journal history is inconsistent. Keep the original directory for recovery.",
                )?;
            }
        }
        let missing: std::collections::BTreeSet<_> = state
            .sources
            .values()
            .flat_map(|s| &s.versions)
            .flat_map(|v| &v.files)
            .map(|f| (&f.hash, f.bytes))
            .chain(
                state
                    .farm
                    .queue
                    .jobs
                    .values()
                    .map(|j| (&j.file.hash, j.file.bytes)),
            )
            .collect();
        let mut find = db.prepare("SELECT body FROM assets WHERE hash=?")?;
        for (id, size) in missing {
            ensure(
                find.query_row([id], |r| {
                    let bytes = r.get_ref(0)?.as_blob()?;
                    Ok(bytes.len() as u64 == size && hash(bytes) == *id)
                })
                .optional()?
                    == Some(true),
                "A model is missing or incomplete. Restore a separate copy.",
            )?
        }
        drop(find);
        if version < crate::release::SCHEMA {
            db.pragma_update(None, "user_version", crate::release::SCHEMA)?;
        }
        db.execute_batch("COMMIT;")?;
        Ok(Self {
            db,
            state: Arc::new(state),
            _lock: lock,
            secrets: crate::secrets::Secrets::new(dir)?,
        })
    }
    pub fn read(&self) -> Arc<State> {
        self.state.clone()
    }
    pub fn file(&self, id: &str) -> Result<Vec<u8>> {
        let bytes: Vec<u8> = self
            .db
            .query_row("SELECT body FROM assets WHERE hash=?", [id], |row| {
                row.get(0)
            })
            .optional()?
            .ok_or_else(|| Error::Missing("File is unavailable.".into()))?;
        ensure(
            hash(&bytes) == id,
            "A saved file is damaged. Restore it from a known good copy.",
        )?;
        Ok(bytes)
    }
    pub fn commit(&mut self, input: Request, actor: &str, blobs: &Blobs) -> Result<History> {
        let e = Event {
            actor: actor.into(),
            at: chrono::Utc::now().timestamp_millis(),
            input,
        };
        self.store_event(e, blobs)
    }
    pub(crate) fn store_event(&mut self, e: Event, blobs: &Blobs) -> Result<History> {
        let routing = if matches!(
            &e.input.command,
            crate::command::Command::Farm {
                action: crate::farm::Action::Reflow { .. }
            }
        ) {
            Some(self.planning_stock()?.0)
        } else {
            None
        };
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id = &e.input.request;
        if let Some((raw, receipt)) = tx
            .query_row("SELECT event,receipt FROM journal WHERE id=?", [id], |r| {
                Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, String>(1)?))
            })
            .optional()?
        {
            let old: Event = serde_json::from_slice(&raw)?;
            ensure(
                old.actor == e.actor
                    && serde_json::to_vec(&old.input)? == serde_json::to_vec(&e.input)?,
                "A receipt was reused for another change.",
            )?;
            return Ok(serde_json::from_str(&receipt)?);
        }
        if let (
            Some(current),
            crate::command::Command::Farm {
                action: crate::farm::Action::Reflow { moves },
            },
        ) = (routing, &e.input.command)
            && !Arc::ptr_eq(&current, &self.state)
        {
            let valid = current.route_suggestions(Some(&self.state.suggestions()));
            ensure(
                moves.iter().all(|(job, target)| {
                    valid
                        .get(job)
                        .is_some_and(|s| s.printer.as_ref() == Some(target))
                }),
                "Refresh inventory and review the proposed moves.",
            )?;
        }
        // Admission rules can tighten without invalidating older journal receipts.
        if let crate::command::Command::Farm {
            action: crate::farm::Action::Requeue { job, .. },
        } = &e.input.command
        {
            let j = self.state.job(job)?;
            ensure(
                self.state.valid_units(&j.build, &j.units)? == j.plan,
                "This plan changed. Stage a new file.",
            )?;
        }
        let mut next = (*self.state).clone();
        next.apply(&e)?;
        {
            let files = e.input.command.files();
            for a in files {
                if let Some(bytes) = blobs.get(&a.hash) {
                    require(
                        a.bytes == bytes.len() as u64 && hash(bytes) == a.hash,
                        "The file changed before it could be saved.",
                    )?;
                    tx.execute(
                        "INSERT OR IGNORE INTO assets VALUES(?,?)",
                        params![a.hash, bytes],
                    )?;
                } else {
                    ensure(
                        tx.query_row("SELECT body FROM assets WHERE hash=?", [&a.hash], |row| {
                            let bytes = row.get_ref(0)?.as_blob()?;
                            Ok(bytes.len() as u64 == a.bytes && hash(bytes) == a.hash)
                        })
                        .optional()?
                            == Some(true),
                        "A source file is missing.",
                    )?;
                }
            }
        }
        let rec = next.history.last().ok_or(Error::Interrupted)?.clone();
        let bytes = serde_json::to_vec(&e)?;
        tx.execute(
            "INSERT INTO journal VALUES(?,?,?,?,?)",
            params![
                i64::try_from(next.version).map_err(|_| Error::Interrupted)?,
                id,
                bytes,
                hash(&bytes),
                serde_json::to_string(&rec)?
            ],
        )?;
        if e.actor == "assistant" {
            tx.execute(
                "INSERT INTO private VALUES(?,?)",
                params![
                    format!("decision/{id}"),
                    serde_json::json!({"applied":&rec}).to_string()
                ],
            )?;
            tx.execute(
                "DELETE FROM private WHERE key=?",
                [format!("proposal/{id}")],
            )?;
        }
        // Evidence and its local inbox entry change atomically, including after a lost reply.
        if next.farm.evidence.contains_key(id)
            && tx.execute(
                "DELETE FROM private WHERE key=?",
                [format!("print-review/{id}")],
            )? == 1
            && let crate::command::Command::Farm {
                action: crate::farm::Action::Finish { job, .. },
            } = &e.input.command
        {
            tx.execute(
                "INSERT INTO private VALUES(?,?)",
                params![format!("finished-run/{job}"), id],
            )?;
        }
        crate::services::record(&tx, &next, &e)?;
        tx.commit()?;
        self.state = Arc::new(next);
        Ok(rec)
    }
}
