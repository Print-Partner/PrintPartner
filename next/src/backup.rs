use crate::{
    command::Event,
    domain::*,
    error::*,
    files::{ENTRY_LIMIT, FILE_LIMIT, inspect, start_entry, unpack},
    storage::{Blobs, Store, hash},
};
use rusqlite::{TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::io::{Cursor, Read, Seek, Write};
use zip::ZipWriter;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    format: String,
    library: Id,
    complete: bool,
    count: u64,
    journal: String,
    files: Map<u64>,
}
#[derive(Serialize, Debug)]
pub struct Overview {
    pub library: Id,
    pub digest: String,
    pub complete: bool,
    pub events: u64,
    pub builds: usize,
    pub files: usize,
    pub bytes: u64,
    pub missing: Vec<Id>,
}
pub(crate) enum Append<'a> {
    Restore(&'a str),
    Sync,
    Inspection { key: &'a str, digest: &'a str },
}
pub(crate) struct Package {
    pub events: Vec<Event>,
    pub blobs: Blobs,
    pub overview: Overview,
}
const ARCHIVE_LIMIT: u64 = 1024 * 1024 * 1024;

fn backup_fits(entries: usize, total: u64, largest: u64) -> Result<()> {
    require(
        entries <= ENTRY_LIMIT && total <= ARCHIVE_LIMIT && largest <= FILE_LIMIT,
        "This transfer exceeds the restore limits. Keep the workshop directory and try a smaller transfer.",
    )
}
impl Store {
    pub fn export_backup(&self, complete: bool) -> Result<Vec<u8>> {
        let mut bytes = Cursor::new(Vec::new());
        self.write_backup(complete, &mut bytes)?;
        Ok(bytes.into_inner())
    }

    pub fn write_backup(&self, complete: bool, output: &mut (impl Write + Seek)) -> Result<()> {
        let log = serde_json::to_vec(&self.events()?)?;
        let manifest = Manifest {
            library: self.library_id()?,
            format: "PrintPartner-Next-1".into(),
            complete,
            count: self.state.version,
            journal: hash(&log),
            files: self.assets()?,
        };
        let metadata = serde_json::to_vec(&manifest)?;
        let sizes = [log.len() as u64, metadata.len() as u64]
            .into_iter()
            .chain(manifest.files.values().copied().filter(|_| complete));
        backup_fits(
            sizes.clone().count(),
            sizes.clone().sum(),
            sizes.max().unwrap_or_default(),
        )?;

        let mut archive = ZipWriter::new(output);
        start_entry(&mut archive, "events.json")?;
        archive.write_all(&log)?;
        start_entry(&mut archive, "library.json")?;
        archive.write_all(&metadata)?;
        if complete {
            // Read each SQLite BLOB incrementally. A slow download must not keep
            // the entire model library or a database handle in the HTTP body.
            let mut lookup = self.db.prepare("SELECT rowid FROM assets WHERE hash=?")?;
            let mut buffer = [0u8; 65536];
            for (digest, expected) in manifest.files {
                let row = lookup.query_row([&digest], |r| r.get(0))?;
                let mut blob = self
                    .db
                    .blob_open(rusqlite::MAIN_DB, "assets", "body", row, true)?;
                start_entry(&mut archive, &format!("models/{digest}"))?;
                let mut hash = Sha256::new();
                let mut total = 0u64;
                loop {
                    let n = blob.read(&mut buffer)?;
                    if n == 0 {
                        break;
                    }
                    total += n as u64;
                    hash.update(&buffer[..n]);
                    archive.write_all(&buffer[..n])?;
                }
                ensure(
                    total == expected && hex::encode(hash.finalize()) == digest,
                    "A saved file is damaged. Restore it from a known good copy.",
                )?;
            }
        }
        let writer = archive.finish()?;
        require(
            writer.stream_position()? <= ARCHIVE_LIMIT,
            "The compressed backup is too large to restore.",
        )
    }
    pub fn events(&self) -> Result<Vec<Event>> {
        let mut query = self
            .db
            .prepare("SELECT event,digest FROM journal ORDER BY version")?;
        let mut rows = query.query([])?;
        let mut out = vec![];
        while let Some(r) = rows.next()? {
            let bytes: Vec<u8> = r.get(0)?;
            ensure(
                hash(&bytes) == r.get::<_, String>(1)?,
                "A stored event is damaged.",
            )?;
            out.push(serde_json::from_slice(&bytes)?)
        }
        Ok(out)
    }
    fn assets(&self) -> Result<Map<u64>> {
        let mut stmt = self
            .db
            .prepare("SELECT hash,length(body) FROM assets ORDER BY hash")?;
        let list = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, u64::from(r.get::<_, u32>(1)?)))
        })?;
        Ok(list.collect::<rusqlite::Result<_>>()?)
    }
    pub(crate) fn package(&self, raw: &[u8]) -> Result<Package> {
        require(
            raw.len() as u64 <= ARCHIVE_LIMIT,
            "The backup exceeds 1 GiB.",
        )?;
        let mut data = unpack(raw, ARCHIVE_LIMIT)?;
        let invalid = || Error::Invalid("Choose an intact Print Partner Next backup.".into());
        let meta: Manifest =
            serde_json::from_slice(&data.remove("library.json").ok_or_else(invalid)?)?;
        let log = data.remove("events.json").ok_or_else(invalid)?;
        require(
            meta.format == "PrintPartner-Next-1" && meta.journal == hash(&log),
            "The backup format or journal checksum is invalid.",
        )?;
        let events: Vec<Event> = serde_json::from_slice(&log)?;
        require(events.len() as u64 == meta.count, "Journal count mismatch.")?;
        let mut state = State::default();
        let mut ids = BTreeSet::new();
        let mut refs = Map::new();
        for e in &events {
            require(
                ids.insert(&e.input.request),
                "Duplicate receipt in archive.",
            )?;
            state.apply(e)?;
            {
                let files = e.input.command.files();
                for a in files {
                    refs.insert(a.hash.clone(), a.bytes);
                }
            }
        }
        require(refs == meta.files, "The file list and library disagree.")?;
        let mut blobs = Map::new();
        let mut missing = vec![];
        let local = self.assets()?;
        let mut bytes = 0u64;
        for (id, size) in &meta.files {
            let value = if meta.complete {
                data.remove(&format!("models/{id}")).ok_or_else(invalid)?
            } else if local.contains_key(id) {
                self.file(id)?
            } else {
                missing.push(id.clone());
                continue;
            };
            require(
                *size == value.len() as u64 && hash(&value) == *id,
                "A file is damaged or incomplete.",
            )?;
            bytes += size;
            blobs.insert(id.clone(), value);
        }
        require(data.is_empty(), "Unexpected files in archive.")?;
        for source in state.sources.values() {
            for file in source.versions.iter().flat_map(|v| &v.files) {
                if let Some(b) = blobs.get(&file.hash) {
                    require(
                        inspect(&file.path, b)? == *file,
                        "File metadata does not match the saved geometry.",
                    )?
                }
            }
        }
        for j in state.farm.queue.jobs.values() {
            if let Some(b) = blobs.get(&j.file.hash) {
                require(
                    inspect(&j.file.path, b)? == j.file,
                    "The archived job metadata does not match its toolpath.",
                )?;
            }
        }
        require(
            uuid::Uuid::parse_str(&meta.library).is_ok(),
            "The archive is missing its library identity.",
        )?;
        let overview = Overview {
            library: meta.library,
            digest: hash(raw),
            complete: meta.complete,
            events: meta.count,
            builds: state.builds.len(),
            files: meta.files.len(),
            bytes,
            missing,
        };
        Ok(Package {
            events,
            blobs,
            overview,
        })
    }
    pub fn preflight(&self, raw: &[u8]) -> Result<Overview> {
        Ok(self.package(raw)?.overview)
    }
    pub fn restore(&mut self, raw: &[u8], digest: &str) -> Result<Overview> {
        ensure(
            self.state.version == 0,
            "Open an empty data directory to restore. Existing records will stay intact.",
        )?;
        let pack = self.package(raw)?;
        require(
            pack.overview.digest == digest
                && pack.overview.complete
                && pack.overview.missing.is_empty(),
            "Confirm the same full archive you inspected.",
        )?;
        self.append_all(
            &pack.events,
            &pack.blobs,
            Append::Restore(&pack.overview.library),
        )?;
        Ok(pack.overview)
    }
    pub fn library_id(&self) -> Result<String> {
        self.private("library")?.ok_or(Error::Interrupted)
    }
    pub(crate) fn append_all(
        &mut self,
        events: &[Event],
        blobs: &Blobs,
        mode: Append<'_>,
    ) -> Result<()> {
        let mut state = (*self.state).clone();
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for e in events {
            state.apply(e)?;
            let bytes = serde_json::to_vec(e)?;
            if matches!(mode, Append::Inspection { .. }) {
                crate::services::record(&tx, &state, e)?
            }
            let rec = state.history.last().ok_or(Error::Interrupted)?;
            tx.execute(
                "INSERT INTO journal VALUES(?,?,?,?,?)",
                params![
                    i64::try_from(state.version).map_err(|_| Error::Interrupted)?,
                    rec.id,
                    bytes,
                    hash(&bytes),
                    serde_json::to_string(rec)?
                ],
            )?;
            {
                let files = e.input.command.files();
                for a in files {
                    if let Some(data) = blobs.get(&a.hash) {
                        tx.execute(
                            "INSERT OR IGNORE INTO assets VALUES(?,?)",
                            params![a.hash, data],
                        )?;
                    } else {
                        ensure(
                            tx.query_row(
                                "SELECT EXISTS(SELECT 1 FROM assets WHERE hash=?)",
                                [&a.hash],
                                |r| r.get(0),
                            )?,
                            "Missing geometry.",
                        )?
                    }
                }
            }
        }
        match mode {
            Append::Restore(value) => {
                tx.execute("UPDATE private SET value=? WHERE key='library'", [value])?;
            }
            Append::Inspection { key, digest } => {
                tx.execute("INSERT INTO private VALUES(?,?)", params![key, digest])?;
            }
            Append::Sync => {
                if events
                    .iter()
                    .any(|e| matches!(e.input.command, crate::command::Command::Inventory { .. }))
                {
                    tx.execute("DELETE FROM private WHERE key='spool-reading'", [])?;
                }
            }
        }
        tx.commit()?;
        self.state = std::sync::Arc::new(state);
        Ok(())
    }
}

#[test]
fn inventory_from_another_host_requires_a_local_read() {
    use crate::command::{Command, Request};
    let dir = tempfile::tempdir().unwrap();
    let mut db = Store::open(dir.path()).unwrap();
    let account = "a".repeat(64);
    let id = format!("sm-{account}-12");
    let reading = |base: u64, grams| Request {
        request: format!("read-{base}"),
        base,
        command: Command::Inventory {
            provider: account.clone(),
            spools: vec![crate::stock::Spool {
                provider: account.clone(),
                remote: "12".into(),
                label: "Copper".into(),
                material: "ABS".into(),
                color: "#ef5926".into(),
                grams: Some(grams),
            }],
        },
    };
    db.commit(reading(0, 93.), "owner", &Blobs::new()).unwrap();
    assert_eq!(
        db.planning_stock().unwrap().0.stock.spools[&id].grams,
        Some(93.)
    );
    db.append_all(
        &[Event {
            input: reading(1, 86.),
            actor: "owner".into(),
            at: chrono::Utc::now().timestamp_millis(),
        }],
        &Blobs::new(),
        Append::Sync,
    )
    .unwrap();
    assert_eq!(db.read().stock.spools[&id].grams, Some(86.));
    assert_eq!(db.planning_stock().unwrap().0.stock.spools[&id].grams, None);
}

#[test]
fn transfer_limits_include_metadata_and_the_journal() {
    assert!(backup_fits(ENTRY_LIMIT, ARCHIVE_LIMIT, FILE_LIMIT).is_ok());
    assert!(backup_fits(ENTRY_LIMIT + 1, 8, 1).is_err());
    assert!(backup_fits(6, ARCHIVE_LIMIT + 1, FILE_LIMIT).is_err());
    assert!(backup_fits(2, FILE_LIMIT + 2, FILE_LIMIT + 1).is_err());
}
