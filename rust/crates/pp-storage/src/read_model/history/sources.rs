//! Authenticated, read-only Source discovery, file access, and provenance views.

use super::super::{Credential, ReadClient};
use crate::catalog::{self, SourceSummary};
use crate::working_drafts::source_reads::{SourceFilesystemPolicy, revision_root};
use crate::{WriterFailure, source_files::MAX_FILES};
use rusqlite::{OptionalExtension, Row, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{ErrorKind, Read},
    path::{Component, Path, PathBuf},
    sync::atomic::AtomicBool,
    time::Duration,
};

pub type SourceList = (Vec<String>, Vec<(SourceSummary, Option<PathBuf>)>);
pub enum SourceSelector {
    Id(i64),
    Name(String),
    IdThenName(Option<i64>, Option<String>),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SafeReadError {
    InvalidPath,
    NotFound,
    NotAFile,
    Binary,
    Unavailable,
}
pub struct SourceLookupData {
    pub summary: SourceSummary,
    pub resolved_root: Option<PathBuf>,
    pub workspace_root: PathBuf,
    pub import_rules: Vec<String>,
    pub naming: Value,
    pub revisions: Vec<Value>,
    pub docs: Vec<Value>,
    pub notes: Vec<Value>,
}
pub enum SourceLookupOutcome {
    Found(Box<SourceLookupData>),
    NotFound { available_names: Vec<String> },
}
pub enum RevisionCompareOutcome {
    Missing,
    SnapshotsUnavailable,
    Ready(Box<(i64, String, Value, Value, PathBuf, PathBuf)>),
}

const REV_SQL: &str = "SELECT id,project_id,upstream_revision_key,manifest_digest,snapshot_locator,synced_at,completeness FROM source_revisions WHERE tenant_id=?1 AND project_id=?2";
const SNAPSHOT_MANIFEST: &str = ".printpartner-source-snapshot.json";
pub const HASH_FILE_MAX_BYTES: u64 = 256 * 1024 * 1024;
pub const HASH_TOTAL_MAX_BYTES: u64 = 512 * 1024 * 1024;

pub fn classify_artifact(path: &str) -> Option<(&'static str, bool)> {
    Some(
        match path.rsplit_once('.')?.1.to_ascii_lowercase().as_str() {
            "stl" => ("stl", true),
            "3mf" => ("3mf", true),
            "step" | "stp" => ("step", false),
            "obj" => ("obj", false),
            "zip" => ("zip", false),
            _ => return None,
        },
    )
}

pub type WalkedSourceFile = (
    String,
    u64,
    Option<(&'static str, bool)>,
    Option<String>,
    &'static str,
);

impl ReadClient {
    pub fn source_list(
        &self,
        cred: Credential,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<SourceList, WriterFailure> {
        let (policy, repos) = (self.policy, &self.repos);
        self.storage
            .read("source_discovery.list", cancelled, wait, |tx| {
                let tenant = crate::write::authorize(tx, &cred, policy)?.id().to_owned();
                let cats = catalog::categories::load(tx, &tenant).map_err(WriterFailure::from)?;
                let fp = SourceFilesystemPolicy::for_auth(&policy);
                let mut out = Vec::new();
                for mut s in catalog::list(tx, &tenant).map_err(WriterFailure::from)? {
                    let r = attach_root(tx, &tenant, repos, fp, &mut s)?;
                    out.push((s, r));
                }
                Ok((cats, out))
            })?
    }

    pub fn source_lookup(
        &self,
        cred: Credential,
        sel: SourceSelector,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<SourceLookupOutcome, WriterFailure> {
        let (policy, repos) = (self.policy, &self.repos);
        self.storage.read("source_discovery.lookup", cancelled, wait, |tx| {
            let tenant = crate::write::authorize(tx, &cred, policy)?.id().to_owned();
            let all = catalog::list(tx, &tenant).map_err(WriterFailure::from)?;
            let Some(mut summary) = pick_source(&all, &sel).cloned() else {
                return Ok(SourceLookupOutcome::NotFound { available_names: all.into_iter().map(|s| s.name).collect() });
            };
            let sid = summary.id;
            let resolved_root = attach_root(tx, &tenant, repos, SourceFilesystemPolicy::for_auth(&policy), &mut summary)?;
            let raw_rules: Option<String> = tx.query_row("SELECT imported_paths FROM projects WHERE tenant_id=?1 AND id=?2", params![tenant, sid], |r| r.get(0)).map_err(WriterFailure::from)?;
            Ok(SourceLookupOutcome::Found(Box::new(SourceLookupData {
                summary, resolved_root, workspace_root: repos.join(sid.to_string()), import_rules: catalog::rules(raw_rules).0,
                naming: catalog::naming::get(tx, &tenant, sid).map_err(WriterFailure::from)?,
                revisions: q_rows(tx, &format!("{REV_SQL} ORDER BY synced_at DESC,id DESC"), &tenant, sid, rev_json)?,
                docs: q_rows(tx, "SELECT id,path,kind,size_bytes,extract_status,page_count FROM source_docs WHERE tenant_id=?1 AND project_id=?2 ORDER BY path ASC", &tenant, sid, doc_json)?,
                notes: q_rows(tx, "SELECT id,project_id,profile_id,title,body_markdown,author_user_id,created_at,updated_at FROM source_notes WHERE tenant_id=?1 AND project_id=?2 ORDER BY updated_at ASC", &tenant, sid, note_json)?,
            })))
        })?
    }

    pub fn source_revisions_for_compare(
        &self,
        cred: Credential,
        sid: i64,
        ra: i64,
        rb: i64,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<RevisionCompareOutcome, WriterFailure> {
        let (policy, repos) = (self.policy, &self.repos);
        self.storage
            .read("source_discovery.compare", cancelled, wait, |tx| {
                let tenant = crate::write::authorize(tx, &cred, policy)?.id().to_owned();
                let Some(src) = catalog::get(tx, &tenant, sid).map_err(WriterFailure::from)? else {
                    return Ok(RevisionCompareOutcome::Missing);
                };
                let sql = format!("{REV_SQL} AND id=?3");
                let load = |id: i64| {
                    tx.query_row(&sql, params![tenant, sid, id], |r| {
                        Ok((rev_json(r)?, r.get::<_, String>(4)?))
                    })
                    .optional()
                    .map_err(WriterFailure::from)
                };
                let (Some((va, la)), Some((vb, lb))) = (load(ra)?, load(rb)?) else {
                    return Ok(RevisionCompareOutcome::Missing);
                };
                let (Some(a), Some(b)) = (
                    revision_root(repos, sid, &la),
                    revision_root(repos, sid, &lb),
                ) else {
                    return Ok(RevisionCompareOutcome::SnapshotsUnavailable);
                };
                Ok(RevisionCompareOutcome::Ready(Box::new((
                    sid, src.name, va, vb, a, b,
                ))))
            })?
    }
}

/// The folder a Source's files are read from: its current revision's snapshot,
/// as the Library reads it, or the stored path of a Source with no revision.
fn attach_root(
    tx: &rusqlite::Transaction<'_>,
    tenant: &str,
    repos: &Path,
    fp: SourceFilesystemPolicy,
    s: &mut SourceSummary,
) -> Result<Option<PathBuf>, WriterFailure> {
    let root = match s.current_source_revision_id {
        Some(revision) => tx
            .query_row(
                "SELECT snapshot_locator FROM source_revisions WHERE tenant_id=?1 AND project_id=?2 AND id=?3",
                params![tenant, s.id, revision],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(WriterFailure::from)?
            .and_then(|locator| revision_root(repos, s.id, &locator)),
        None => resolve_root(repos, fp, s.id, s.local_path.as_deref()),
    };
    if fp == SourceFilesystemPolicy::Isolated {
        s.local_path = None;
    }
    Ok(root)
}
fn rev_json(r: &Row<'_>) -> rusqlite::Result<Value> {
    Ok(
        json!({ "id": r.get::<_, i64>(0)?, "source_id": r.get::<_, i64>(1)?, "upstream_revision_key": r.get::<_, String>(2)?, "manifest_digest": r.get::<_, String>(3)?, "snapshot_locator": r.get::<_, String>(4)?, "synced_at": r.get::<_, String>(5)?, "completeness": r.get::<_, String>(6)? }),
    )
}
fn doc_json(r: &Row<'_>) -> rusqlite::Result<Value> {
    let p: String = r.get(1)?;
    let b = p.rsplit('/').next().unwrap_or(&p);
    let t = if b.eq_ignore_ascii_case("readme.md") {
        "README"
    } else {
        b
    };
    Ok(
        json!({ "id": r.get::<_, i64>(0)?, "path": p, "kind": r.get::<_, String>(2)?, "title": t, "size_bytes": r.get::<_, i64>(3)?, "extract_status": r.get::<_, String>(4)?, "page_count": r.get::<_, Option<i64>>(5)? }),
    )
}
fn note_json(r: &Row<'_>) -> rusqlite::Result<Value> {
    Ok(
        json!({ "id": r.get::<_, i64>(0)?, "project_id": r.get::<_, i64>(1)?, "profile_id": r.get::<_, Option<i64>>(2)?, "title": r.get::<_, String>(3)?, "body_markdown": r.get::<_, String>(4)?, "author_user_id": r.get::<_, Option<String>>(5)?, "created_at": r.get::<_, String>(6)?, "updated_at": r.get::<_, String>(7)? }),
    )
}
fn q_rows(
    tx: &rusqlite::Transaction<'_>,
    sql: &str,
    t: &str,
    sid: i64,
    f: fn(&Row<'_>) -> rusqlite::Result<Value>,
) -> Result<Vec<Value>, WriterFailure> {
    tx.prepare(sql)
        .map_err(WriterFailure::from)?
        .query_map(params![t, sid], f)
        .map_err(WriterFailure::from)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(WriterFailure::from)
}

fn resolve_root(
    repos: &Path,
    fp: SourceFilesystemPolicy,
    sid: i64,
    stored: Option<&str>,
) -> Option<PathBuf> {
    let p = Path::new(stored.map(str::trim).filter(|s| !s.is_empty())?);
    if !p.is_absolute() || p.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }
    let can = fs::canonicalize(p).ok().filter(|c| c.is_dir())?;
    if fp == SourceFilesystemPolicy::TrustedSingleUser {
        return Some(can);
    }
    let ws = repos.join(sid.to_string());
    let (m, ws_can) = (fs::symlink_metadata(&ws).ok()?, fs::canonicalize(&ws).ok()?);
    (!m.file_type().is_symlink() && m.is_dir() && can.starts_with(&ws_can)).then_some(can)
}

fn pick_source<'a>(
    sources: &'a [SourceSummary],
    sel: &SourceSelector,
) -> Option<&'a SourceSummary> {
    let by_name = |needle: &str| {
        let t = needle.trim();
        if t.is_empty() {
            return None;
        }
        let low = t.to_lowercase();
        sources
            .iter()
            .find(|s| s.name == t)
            .or_else(|| sources.iter().find(|s| s.name.to_lowercase() == low))
    };
    match sel {
        SourceSelector::Id(id) => sources.iter().find(|s| s.id == *id),
        SourceSelector::Name(n) => by_name(n),
        SourceSelector::IdThenName(id, n) => id
            .filter(|i| *i > 0)
            .and_then(|i| sources.iter().find(|s| s.id == i))
            .or_else(|| n.as_deref().and_then(by_name)),
    }
}

pub fn validate_relative_path(raw: &str) -> Option<Vec<&str>> {
    let p = raw.trim();
    if p.is_empty() || p.len() > 4096 || p.contains(['\0', '\\', ':']) || p.starts_with('/') {
        return None;
    }
    let segs: Vec<&str> = p.split('/').collect();
    (segs.len() <= 64 && !segs.iter().any(|s| s.is_empty() || *s == "." || *s == ".."))
        .then_some(segs)
}

fn sha256_bounded_io(file: &mut File, max: u64) -> std::io::Result<Option<(u64, String)>> {
    let (mut h, mut buf, mut tot) = (Sha256::new(), [0u8; 64 * 1024], 0u64);
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(Some((tot, hex::encode(h.finalize()))));
        }
        tot = tot.saturating_add(n as u64);
        if tot > max {
            return Ok(None);
        }
        h.update(&buf[..n]);
    }
}

fn hash_entry(
    file: &mut File,
    len: u64,
    tot: &mut u64,
    max_f: u64,
    max_t: u64,
    strict: bool,
) -> Result<(Option<String>, &'static str), SafeReadError> {
    let fail = |st| {
        if strict {
            Err(SafeReadError::Unavailable)
        } else {
            Ok((None, st))
        }
    };
    if len > max_f {
        return fail("omitted_file_too_large");
    }
    if tot.saturating_add(len) > max_t {
        return fail("omitted_budget_exceeded");
    }
    let cap = max_f.min(max_t.saturating_sub(*tot));
    match sha256_bounded_io(file, cap) {
        Ok(Some((sz, d))) => {
            *tot = tot.saturating_add(sz);
            Ok((Some(d), "hashed"))
        }
        Ok(None) => fail(if cap < max_f {
            "omitted_budget_exceeded"
        } else {
            "omitted_file_too_large"
        }),
        Err(_) => fail("omitted_unreadable"),
    }
}

pub fn walk_source_tree(
    root: &Path,
    hash_all: bool,
    hash_art: bool,
) -> Result<Vec<WalkedSourceFile>, SafeReadError> {
    walk_source_tree_with_limits(
        root,
        hash_all,
        hash_art,
        HASH_FILE_MAX_BYTES,
        HASH_TOTAL_MAX_BYTES,
    )
}

pub fn walk_source_tree_with_limits(
    root: &Path,
    hash_all: bool,
    hash_art: bool,
    max_f: u64,
    max_t: u64,
) -> Result<Vec<WalkedSourceFile>, SafeReadError> {
    let dir = pp_os::Dir::open(root).map_err(|_| SafeReadError::Unavailable)?;
    let (mut pending, mut out, mut tot) = (vec![(dir, String::new())], Vec::new(), 0u64);
    while let Some((cur, pfx)) = pending.pop() {
        let Ok(entries) = cur.entries() else { continue };
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|os_name| os_name.to_str().map(str::to_owned))
            .collect();
        names.sort();
        let mut subdirs = Vec::new();
        for name in names {
            if matches!(name.as_str(), ".git" | "node_modules" | ".docs-text")
                || (pfx.is_empty() && name == SNAPSHOT_MANIFEST)
                || (!hash_all && matches!(name.as_str(), "derived" | "revisions"))
            {
                continue;
            }
            let Ok(st) = cur.status_nofollow(&name) else {
                continue;
            };
            let rel = format!("{pfx}{name}");
            if st.is_dir() {
                if let Ok(c) = cur.open_dir_nofollow(&name) {
                    subdirs.push((c, format!("{rel}/")));
                }
                continue;
            }
            if !st.is_file() || out.len() >= MAX_FILES {
                continue;
            }
            let Ok(mut f) = cur.open_read_nofollow(&name) else {
                continue;
            };
            let Ok(meta) = f.metadata() else { continue };
            if !pp_os::status_of(&f).is_ok_and(|s| s.is_file()) {
                if hash_all {
                    return Err(SafeReadError::InvalidPath);
                }
                continue;
            }
            let art = classify_artifact(&rel);
            let (sha, st_hash) = if hash_all || (hash_art && art.is_some()) {
                hash_entry(&mut f, meta.len(), &mut tot, max_f, max_t, hash_all)?
            } else {
                (None, "not_requested")
            };
            out.push((rel, meta.len(), art, sha, st_hash));
        }
        pending.extend(subdirs.into_iter().rev());
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn open_rel_nofollow(root: &Path, rel: &str) -> Result<File, SafeReadError> {
    let segs = validate_relative_path(rel).ok_or(SafeReadError::InvalidPath)?;
    let croot = fs::canonicalize(root).map_err(|_| SafeReadError::Unavailable)?;
    let mut dir = pp_os::Dir::open(&croot).map_err(|_| SafeReadError::Unavailable)?;
    let (parents, last) = segs.split_at(segs.len() - 1);
    for seg in parents {
        let st = dir.status_nofollow(seg).map_err(|e| {
            if e.kind() == ErrorKind::NotFound {
                SafeReadError::NotFound
            } else {
                SafeReadError::Unavailable
            }
        })?;
        if !st.is_dir() {
            return Err(if st.is_file() {
                SafeReadError::NotFound
            } else {
                SafeReadError::InvalidPath
            });
        }
        dir = dir
            .open_dir_nofollow(seg)
            .map_err(|_| SafeReadError::InvalidPath)?;
    }
    let st = dir.status_nofollow(last[0]).map_err(|e| {
        if e.kind() == ErrorKind::NotFound {
            SafeReadError::NotFound
        } else {
            SafeReadError::Unavailable
        }
    })?;
    if st.is_dir() {
        return Err(SafeReadError::NotAFile);
    }
    let f = st
        .is_file()
        .then(|| dir.open_read_nofollow(last[0]).ok())
        .flatten()
        .ok_or(SafeReadError::InvalidPath)?;
    let ok = pp_os::status_of(&f).is_ok_and(|s| s.is_file())
        && fs::canonicalize(croot.join(rel.trim())).is_ok_and(|cf| cf.starts_with(&croot));
    if ok {
        Ok(f)
    } else {
        Err(SafeReadError::InvalidPath)
    }
}

pub fn read_bounded_utf8_file(
    root: &Path,
    rel: &str,
    max: usize,
) -> Result<(String, bool), SafeReadError> {
    let mut buf = Vec::new();
    open_rel_nofollow(root, rel)?
        .take((max as u64).saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|_| SafeReadError::Unavailable)?;
    let trunc = buf.len() > max;
    if trunc {
        buf.truncate(max);
    }
    if buf[..buf.len().min(8192)].contains(&0) {
        return Err(SafeReadError::Binary);
    }
    if trunc
        && let Err(e) = std::str::from_utf8(&buf)
        && e.error_len().is_none()
        && buf.len() - e.valid_up_to() <= 3
    {
        buf.truncate(e.valid_up_to());
    }
    String::from_utf8(buf)
        .map(|t| (t, trunc))
        .map_err(|_| SafeReadError::Binary)
}

fn read_dir_file(dir: &pp_os::Dir, name: &str) -> Option<Vec<u8>> {
    let f = dir.open_read_nofollow(name).ok()?;
    let mut b = Vec::new();
    (pp_os::status_of(&f).is_ok_and(|s| s.is_file())
        && f.take(2 * 1024 * 1024).read_to_end(&mut b).is_ok())
    .then_some(b)
}

pub fn read_cached_pdf_text(
    ws: &Path,
    root: &Path,
    digest: Option<&str>,
    rel: &str,
) -> Option<(String, Vec<String>)> {
    let mut f = open_rel_nofollow(root, rel).ok()?;
    let h24 = &sha256_bounded_io(&mut f, 64 * 1024 * 1024)
        .ok()
        .flatten()?
        .1[..24];
    let mut dirs = vec![ws.join(".docs-text"), root.join(".docs-text")];
    if let Some(d) = digest.map(str::trim).filter(|s| !s.is_empty()) {
        dirs.insert(0, ws.join("derived").join(d).join("pdf-text"));
    }
    for cr in dirs {
        let Ok(m) = fs::symlink_metadata(&cr) else {
            continue;
        };
        let Some(dir) = (!m.file_type().is_symlink() && m.is_dir())
            .then(|| pp_os::Dir::open(&cr).ok())
            .flatten()
        else {
            continue;
        };
        let Some(text) =
            read_dir_file(&dir, &format!("{h24}.txt")).and_then(|b| String::from_utf8(b).ok())
        else {
            continue;
        };
        let mut chunks: Vec<String> = read_dir_file(&dir, &format!("{h24}.chunks.json"))
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .and_then(|v| {
                v.as_array().cloned().or_else(|| {
                    (v["version"].as_i64() == Some(1))
                        .then(|| v["chunks"].as_array().cloned())
                        .flatten()
                })
            })
            .map(|a| {
                a.iter()
                    .filter_map(|c| c["text"].as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        if chunks.is_empty() {
            chunks.push(text.clone());
        }
        return Some((text, chunks));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn budget_exceeded_marks_remaining_artifacts_without_dropping_paths() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.stl"), b"12345").unwrap();
        std::fs::write(dir.path().join("b.zip"), b"123456").unwrap();
        let w = walk_source_tree_with_limits(dir.path(), false, true, 100, 8).unwrap();
        assert_eq!((w.len(), w[0].4, w[0].3.is_some()), (2, "hashed", true));
        assert_eq!(
            (w[1].2, w[1].4, w[1].3.as_deref()),
            (Some(("zip", false)), "omitted_budget_exceeded", None)
        );
        assert_eq!(
            walk_source_tree_with_limits(dir.path(), true, false, 100, 8),
            Err(SafeReadError::Unavailable)
        );
    }
}
