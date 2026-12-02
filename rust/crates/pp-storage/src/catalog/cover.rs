//! Source cover lookup and symlink-safe `<data>/covers` cache (GRE-2057).
//!
//! [`SourceCoversClient::lookup`] checks the caller's [`Credential`] with
//! `write::authorize` inside one read-pool transaction, returning the Source's
//! metadata and resolved snapshot root or [`SourceCoverError::NotFound`].
//!
//! [`SourceCoversClient::read_cached`] and [`SourceCoversClient::write_cached`]
//! manage `<data>/covers/source_<id>.img` and `source_<id>.meta.json`, keyed by
//! [`cover_cache_key`] (`sha256(url|last_synced_at|metadata_json)[..16]`). Directory
//! traversal uses [`pp_os::Dir`] without following symbolic links, and writes
//! replace targets through synced temporary files.
//!
//! Candidate selection and media-type sniffing live in `pp_services::catalog`;
//! HTTP routes and outbound fetching are wired separately in Slice 2.

use crate::{
    SettingsClient, WriterFailure, WriterOwner,
    auth::{self, AuthPolicy},
    read_model::Credential,
    working_drafts::source_reads::{SourceFilesystemPolicy, SourceReads, revision_root},
    write::authorize,
};
use anyhow::Result;
use pp_os::Dir;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::Duration,
};

pub const FORMAT_VERSION: u32 = 1;
pub const MAX_COVER_BYTES: usize = 3_000_000;
const MAX_META_BYTES: usize = 64 * 1024;

// ast-grep-ignore: no-writer-family-literal -- Rust-only cover cache writer behind desktop_rebuild (live format archived in docs/history/reviewed-operation-resources.md).
const COVERS_DIR: &str = "covers";

#[derive(Debug, thiserror::Error)]
pub enum SourceCoverError {
    #[error("Source not found")]
    NotFound,
    #[error(transparent)]
    Writer(#[from] WriterFailure),
}

impl From<rusqlite::Error> for SourceCoverError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Writer(error.into())
    }
}

#[derive(Clone, Debug)]
pub struct CoverSource {
    pub id: i64,
    pub url: String,
    pub source_kind: Option<String>,
    pub source_type: Option<String>,
    pub local_path: Option<PathBuf>,
    pub last_synced_at: Option<String>,
    pub metadata_json: Option<String>,
    pub cache_key: String,
}

struct CoverRow {
    id: i64,
    url: String,
    source_kind: Option<String>,
    source_type: Option<String>,
    local_path: Option<String>,
    last_synced_at: Option<String>,
    metadata_json: Option<String>,
    locator: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
struct CoverCacheMeta {
    cache_key: String,
    resolved_from: String,
    source_id: i64,
}

#[derive(Clone)]
pub struct SourceCoversClient {
    readers: SettingsClient,
    policy: AuthPolicy,
    repos: PathBuf,
    data: PathBuf,
}

impl WriterOwner {
    pub fn source_covers(&self, policy: AuthPolicy) -> Result<SourceCoversClient> {
        auth::validate_policy(policy)?;
        let lease = self
            .lease
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Storage owner is closed"))?;
        Ok(SourceCoversClient {
            readers: self.client(),
            policy,
            repos: lease.data_dir().join("repos"),
            data: lease.data_dir().to_path_buf(),
        })
    }
}

impl SourceCoversClient {
    pub fn lookup(
        &self,
        credential: Credential,
        source_id: i64,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> std::result::Result<CoverSource, SourceCoverError> {
        let policy = self.policy;
        let row = self.readers.read(
            "source_covers.lookup",
            cancelled,
            wait,
            move |tx| -> std::result::Result<CoverRow, SourceCoverError> {
                let installation = authorize(tx, &credential, policy)?;
                tx.query_row(
                    "SELECT p.id, p.url, p.source_kind, p.source_type, p.local_path, p.last_synced_at, p.metadata_json, r.snapshot_locator \
                     FROM projects p LEFT JOIN source_revisions r ON r.id = p.current_source_revision_id AND r.project_id = p.id AND r.tenant_id = p.tenant_id \
                     WHERE p.tenant_id = ?1 AND p.id = ?2",
                    rusqlite::params![installation.id(), source_id],
                    |row| {
                        Ok(CoverRow {
                            id: row.get(0)?,
                            url: row.get(1)?,
                            source_kind: row.get(2)?,
                            source_type: row.get(3)?,
                            local_path: row.get(4)?,
                            last_synced_at: row.get(5)?,
                            metadata_json: row.get(6)?,
                            locator: row.get(7)?,
                        })
                    },
                )
                .optional()?
                .ok_or(SourceCoverError::NotFound)
            },
        )??;
        let resolved_local = row
            .locator
            .as_deref()
            .and_then(|l| revision_root(&self.repos, row.id, l))
            .or_else(|| {
                SourceReads::new(&self.data)
                    .with_filesystem_policy(SourceFilesystemPolicy::for_auth(&self.policy))
                    .node_root(row.id, row.local_path.as_deref())
            });
        let cache_key = cover_cache_key(
            &row.url,
            row.last_synced_at.as_deref(),
            row.metadata_json.as_deref(),
        );
        Ok(CoverSource {
            id: row.id,
            url: row.url,
            source_kind: row.source_kind,
            source_type: row.source_type,
            local_path: resolved_local,
            last_synced_at: row.last_synced_at,
            metadata_json: row.metadata_json,
            cache_key,
        })
    }

    pub fn read_cached(&self, source_id: i64, expected_cache_key: &str) -> Option<Vec<u8>> {
        let folder = open_covers_dir(&self.data, false).ok()?;
        let meta_bytes = read_bounded(
            &folder,
            &format!("source_{source_id}.meta.json"),
            MAX_META_BYTES,
        )
        .ok()?;
        let meta: CoverCacheMeta = serde_json::from_slice(&meta_bytes).ok()?;
        if meta.cache_key != expected_cache_key {
            return None;
        }
        let image =
            read_bounded(&folder, &format!("source_{source_id}.img"), MAX_COVER_BYTES).ok()?;
        (!image.is_empty()).then_some(image)
    }

    pub fn write_cached(
        &self,
        source_id: i64,
        cache_key: &str,
        resolved_from: &str,
        image_bytes: &[u8],
    ) -> io::Result<()> {
        if image_bytes.is_empty() || image_bytes.len() > MAX_COVER_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Cover image size is out of bounds",
            ));
        }
        let folder = open_covers_dir(&self.data, true)?;
        let meta = CoverCacheMeta {
            cache_key: cache_key.to_owned(),
            resolved_from: resolved_from.to_owned(),
            source_id,
        };
        let meta_bytes =
            serde_json::to_vec(&meta).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        write_atomic(&folder, &format!("source_{source_id}.img"), image_bytes)?;
        write_atomic(
            &folder,
            &format!("source_{source_id}.meta.json"),
            &meta_bytes,
        )
    }
}

pub fn cover_cache_key(
    url: &str,
    last_synced_at: Option<&str>,
    metadata_json: Option<&str>,
) -> String {
    let payload = format!(
        "{url}|{}|{}",
        last_synced_at.unwrap_or(""),
        metadata_json.unwrap_or("")
    );
    hex::encode(Sha256::digest(payload.as_bytes()))[..16].to_owned()
}

fn open_covers_dir(data: &Path, create: bool) -> io::Result<Dir> {
    let root = Dir::open(data)?;
    match root.open_dir_nofollow(COVERS_DIR) {
        Ok(dir) => Ok(dir),
        Err(error) if create && error.kind() == io::ErrorKind::NotFound => {
            if let Err(err) = root.create_dir(COVERS_DIR)
                && err.kind() != io::ErrorKind::AlreadyExists
            {
                return Err(err);
            } else {
                let _ = root.sync();
            }
            root.open_dir_nofollow(COVERS_DIR)
        }
        Err(error) => Err(error),
    }
}

fn read_bounded(folder: &Dir, name: &str, max_bytes: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    folder
        .open_read_nofollow(name)?
        .take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Cached cover artifact exceeds size limit",
        ));
    }
    Ok(bytes)
}

fn write_atomic(folder: &Dir, name: &str, bytes: &[u8]) -> io::Result<()> {
    let tmp = format!(".{:016x}.tmp", rand::random::<u64>());
    let res = folder
        .create_new_nofollow(&tmp)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        })
        .and_then(|()| folder.rename_replace(&tmp, name))
        .and_then(|()| folder.sync());
    if res.is_err() {
        let _ = folder.remove_file(&tmp);
    }
    res
}
