//! SQLite owner for references-only sharing export, dependency inspection,
//! and atomic Build import (`GRE-2080`).

use crate::{
    SettingsClient, Shared, WriterFailure, WriterOwner,
    auth::{self, AuthPolicy},
    catalog::naming::{merge_override, parse_global, project, uses_defaults},
    manifest_text::{DraftPart, PartManifestMetadata},
    read_model::{
        Credential,
        views::{js_trim, part_catalog_color},
    },
    required_units::model::{PART_FIELDS, planning},
    working_drafts::source_reads::{SourceFilesystemPolicy, revision_root},
    write::authorize,
};
use pp_domain::PositiveId;
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::{Component, Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

pub const REFERENCE_SHARE_FORMAT: &str = "printpartner-reference-share";
pub const REFERENCE_SHARE_VERSION: u32 = 1;
pub const MAX_REFERENCE_SHARE_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_TEXT_CHARS: usize = 2_000;
pub const MAX_SOURCES: usize = 1_000;
pub const MAX_LAYERS: usize = 1_000;
pub const MAX_FILE_RULES: usize = 10_000;
pub const MAX_SELECTION_ITEMS: usize = 1_000;
pub const MAX_PARTS: usize = 100_000;
pub const MAX_PART_QUANTITY: u32 = 1_000_000;
pub const MAX_PLAN_DRAFT_PART_QUANTITY: u32 = 10_000;
const MAX_PART_ROLE_CHARS: usize = 200;
const IMPORT_ACTOR: &str = "system:reference-share";
pub const PUBLISHER_HOSTS: &[&str] = &[
    "github.com",
    "gitlab.com",
    "codeberg.org",
    "printables.com",
    "www.printables.com",
    "makerworld.com",
    "www.makerworld.com",
    "thangs.com",
    "www.thangs.com",
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum ReferenceShareManifest {
    #[serde(rename = "collection")]
    Collection(CollectionManifest),
    #[serde(rename = "build")]
    Build(BuildManifest),
}
pub type ReferenceShareMapping = BTreeMap<String, PositiveId>;
impl ReferenceShareManifest {
    pub fn sources(&self) -> &[ReferenceSource] {
        match self {
            Self::Collection(m) => &m.sources,
            Self::Build(m) => &m.sources,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollectionManifest {
    pub format: String,
    pub version: u32,
    pub title: String,
    pub sources: Vec<ReferenceSource>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuildManifest {
    pub format: String,
    pub version: u32,
    pub title: String,
    pub sources: Vec<ReferenceSource>,
    pub layers: Vec<ReferenceLayer>,
    pub selections: BTreeMap<String, SelectionValue>,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub replacements: BTreeMap<String, String>,
    pub parts: Vec<ReferencePart>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReferenceSource {
    pub key: String,
    pub name: String,
    pub location: SourceLocation,
    pub revision: SourceRevision,
    pub file_rules: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SourceLocation {
    Publisher { url: String },
    Manual,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceRevision {
    pub branch: Option<String>,
    pub tag: Option<String>,
    pub commit: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReferenceLayer {
    pub source: String,
    pub role: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SelectionValue {
    Single(String),
    Multiple(Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReferencePart {
    pub source: String,
    pub path: String,
    pub quantity: u32,
    pub included: bool,
    pub role: String,
    pub color: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReferenceShareExport {
    pub manifest: ReferenceShareManifest,
    pub warnings: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DependencyState {
    #[serde(rename = "Ready")]
    Ready,
    #[serde(rename = "Revision unverified")]
    RevisionUnverified,
    #[serde(rename = "File required")]
    FileRequired,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReferenceDependency {
    pub source_key: String,
    pub path: String,
    pub status: DependencyState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DependencyInspection {
    pub dependencies: Vec<ReferenceDependency>,
    pub printable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportReferenceShareResult {
    pub profile_id: i64,
    pub profile_name: String,
    pub created: bool,
    pub printable: bool,
    pub dependencies: Vec<ReferenceDependency>,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ReferenceShareValidationError {
    #[error("invalid manifest: {0}")]
    InvalidManifest(&'static str),
    #[error("{0} must be a safe relative path")]
    UnsafeRelativePath(&'static str),
    #[error("invalid source mapping: {0}")]
    InvalidMapping(&'static str),
    #[error("each Library Source can be selected once (duplicate {0})")]
    DuplicateSourceSelection(i64),
    #[error("only a Build manifest can be imported as a Build")]
    UnsupportedKindForImport,
    #[error("reference part quantity or role cannot be used in a Plan")]
    InvalidPartChoice,
    #[error("reference part is duplicated on Source {0}: {1}")]
    DuplicateImportedPart(i64, String),
}

#[derive(Debug, thiserror::Error)]
pub enum ReferenceSharingError {
    #[error("{0}")]
    Invalid(#[from] ReferenceShareValidationError),
    #[error("reference manifest exceeds the {limit} byte limit ({bytes} bytes)")]
    TooLarge { bytes: usize, limit: usize },
    #[error("Build not found")]
    BuildNotFound,
    #[error("Library Source {source_id} not found")]
    SourceNotFound { source_id: i64 },
    #[error("Build cannot be represented safely as a reference manifest: {reason}")]
    UnexportableBuild { reason: &'static str },
    #[error("Build limit reached")]
    BuildLimitReached,
    #[error("Build name is not available")]
    NameUnavailable,
    #[error("Mapped Source {source_id} for {source_key} is missing")]
    MissingSource {
        source_key: String,
        source_id: i64,
        dependencies: Vec<ReferenceDependency>,
    },
    #[error("Missing files cannot be imported as a printable Build")]
    FileRequired {
        dependencies: Vec<ReferenceDependency>,
    },
    #[error("Unverified Source revisions cannot be imported as a printable Build")]
    RevisionUnverified {
        dependencies: Vec<ReferenceDependency>,
    },
    #[error(transparent)]
    Writer(#[from] WriterFailure),
}

impl From<rusqlite::Error> for ReferenceSharingError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Writer(error.into())
    }
}

/// Authenticated SQLite client for references-only sharing operations.
#[derive(Clone)]
pub struct ReferenceSharingClient {
    shared: Arc<Shared>,
    readers: SettingsClient,
    policy: AuthPolicy,
    repos: PathBuf,
}

impl WriterOwner {
    /// Open a [`ReferenceSharingClient`] bound to `policy` and this owner's `repos` directory.
    pub fn reference_sharing(&self, policy: AuthPolicy) -> anyhow::Result<ReferenceSharingClient> {
        auth::validate_policy(policy)?;
        let d = self
            .lease
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Storage owner is closed"))?;
        Ok(ReferenceSharingClient {
            shared: self.client.shared.clone(),
            readers: self.client(),
            policy,
            repos: d.data_dir().join("repos"),
        })
    }
}

type R<T> = Result<T, ReferenceSharingError>;
type VErr = ReferenceShareValidationError;
type E = ReferenceSharingError;

impl ReferenceSharingClient {
    fn rd<T>(
        &self,
        op: &'static str,
        c: Credential,
        x: &AtomicBool,
        w: Duration,
        f: impl FnOnce(&Transaction<'_>, &str) -> R<T>,
    ) -> R<T> {
        let p = self.policy;
        self.readers
            .read(op, x, w, move |tx| f(tx, authorize(tx, &c, p)?.id()))?
    }
    fn prep(
        &self,
        m: &ReferenceShareManifest,
        mp: &ReferenceShareMapping,
    ) -> R<(
        AuthPolicy,
        PathBuf,
        ReferenceShareManifest,
        ReferenceShareMapping,
    )> {
        validate_manifest(m)?;
        validate_mapping(m, mp)?;
        Ok((self.policy, self.repos.clone(), m.clone(), mp.clone()))
    }

    /// Export a tenant-owned Build as a validated references-only manifest using SQLite metadata only.
    pub fn export_build(
        &self,
        c: Credential,
        build: PositiveId,
        x: &AtomicBool,
        w: Duration,
    ) -> R<ReferenceShareExport> {
        let id = i64::try_from(build.get()).map_err(|_| E::BuildNotFound)?;
        self.rd("reference_sharing.export_build", c, x, w, |tx, t| {
            export_build_in_tx(tx, t, id)
        })
    }

    /// Export selected tenant-owned Library Sources as a validated collection manifest using SQLite metadata only.
    pub fn export_collection(
        &self,
        c: Credential,
        title: &str,
        source_ids: &[PositiveId],
        x: &AtomicBool,
        w: Duration,
    ) -> R<ReferenceShareExport> {
        let title = js_trim(title).to_owned();
        chk(!title.is_empty() && utf16_ok(&title), "title")?;
        chk(
            !source_ids.is_empty() && source_ids.len() <= MAX_SOURCES,
            "source_ids",
        )?;
        let (mut seen, mut ids) = (
            HashSet::with_capacity(source_ids.len()),
            Vec::with_capacity(source_ids.len()),
        );
        for &sid in source_ids {
            let raw = i64::try_from(sid.get()).map_err(|_| E::SourceNotFound {
                source_id: i64::MAX,
            })?;
            if !seen.insert(raw) {
                return Err(VErr::DuplicateSourceSelection(raw).into());
            }
            ids.push(raw);
        }
        self.rd(
            "reference_sharing.export_collection",
            c,
            x,
            w,
            move |tx, t| export_collection_in_tx(tx, t, title, &ids),
        )
    }

    /// Inspect manifest dependencies against mapped tenant Sources via [`pp_os::Dir`] filename walks only.
    pub fn inspect_dependencies(
        &self,
        c: Credential,
        manifest: &ReferenceShareManifest,
        mapping: &ReferenceShareMapping,
        x: &AtomicBool,
        w: Duration,
    ) -> R<DependencyInspection> {
        let (p, r, m, mp) = self.prep(manifest, mapping)?;
        self.rd(
            "reference_sharing.inspect_dependencies",
            c,
            x,
            w,
            move |tx, t| Ok(inspect_in_tx(tx, t, &r, p, &m, &mp)?.0),
        )
    }

    /// Atomically import a verified Build manifest into a recipient-owned Build and open Working Plan draft.
    pub fn import_reference_share(
        &self,
        c: Credential,
        manifest: &ReferenceShareManifest,
        mapping: &ReferenceShareMapping,
        x: &AtomicBool,
        w: Duration,
    ) -> R<ImportReferenceShareResult> {
        let (p, r, m, mp) = self.prep(manifest, mapping)?;
        let ReferenceShareManifest::Build(build) = &m else {
            return Err(VErr::UnsupportedKindForImport.into());
        };
        validate_import_parts(build, &mp)?;
        let rcpt = import_receipt_key(&m, &mp)?;
        self.shared
            .write("reference_sharing.import", x, w, move |tx, _| {
                let tenant = authorize(tx, &c, p)?.id().to_owned();
                import_in_tx(tx, &tenant, &r, p, &m, &mp, &rcpt)
            })?
    }
}

fn utf16_ok(v: &str) -> bool {
    v.encode_utf16().count() <= MAX_TEXT_CHARS
}
fn as_i64(id: PositiveId) -> i64 {
    i64::try_from(id.get()).unwrap_or(i64::MAX)
}
fn is_sha(v: &str) -> bool {
    (40..=64).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_hexdigit())
}
fn is_src_key(v: &str) -> bool {
    utf16_ok(v)
        && v.strip_prefix("source-").is_some_and(|s| {
            let mut b = s.bytes();
            matches!(b.next(), Some(b'1'..=b'9')) && b.all(|c| c.is_ascii_digit())
        })
}
fn rel_one(f: &'static str, v: &str) -> Result<(), VErr> {
    if is_valid_relative_path(v) {
        Ok(())
    } else {
        Err(VErr::UnsafeRelativePath(f))
    }
}
fn rel_all(f: &'static str, vs: &[String]) -> Result<(), VErr> {
    vs.iter().try_for_each(|v| rel_one(f, v))
}

pub fn is_share_publisher_url(value: &str) -> bool {
    let Some(rest) = value
        .get(..8)
        .filter(|s| s.eq_ignore_ascii_case("https://"))
        .map(|_| &value[8..])
    else {
        return false;
    };
    let (host, path) = rest
        .split_once('/')
        .map_or((rest, None), |(h, p)| (h, Some(p)));
    !host.is_empty()
        && host.is_ascii()
        && PUBLISHER_HOSTS.iter().any(|a| host.eq_ignore_ascii_case(a))
        && path.is_none_or(|p| {
            !p.chars().any(|c| {
                matches!(c, '?' | '#' | '\u{feff}') || c.is_whitespace() || u32::from(c) < 32
            })
        })
}

pub fn is_valid_relative_path(value: &str) -> bool {
    let b = value.as_bytes();
    !value.is_empty()
        && utf16_ok(value)
        && !value.starts_with(['/', '\\'])
        && !value.contains('\\')
        && !(b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
        && !value.chars().any(|c| u32::from(c) < 32)
        && !value.split('/').any(|s| s == "..")
}

fn chk(ok: bool, err: &'static str) -> Result<(), VErr> {
    if ok {
        Ok(())
    } else {
        Err(VErr::InvalidManifest(err))
    }
}

pub fn validate_manifest(m: &ReferenceShareManifest) -> Result<(), ReferenceShareValidationError> {
    let (fmt, ver, title, sources) = match m {
        ReferenceShareManifest::Collection(c) => (&c.format, c.version, &c.title, &c.sources),
        ReferenceShareManifest::Build(b) => (&b.format, b.version, &b.title, &b.sources),
    };
    chk(
        fmt == REFERENCE_SHARE_FORMAT && ver == REFERENCE_SHARE_VERSION,
        "format",
    )?;
    chk(!title.trim().is_empty() && utf16_ok(title), "title")?;
    chk(sources.len() <= MAX_SOURCES, "sources")?;
    let mut keys = HashSet::with_capacity(sources.len());
    for s in sources {
        let loc_ok = match &s.location {
            SourceLocation::Publisher { url } => {
                !url.trim().is_empty() && is_share_publisher_url(url) && utf16_ok(url)
            }
            SourceLocation::Manual => true,
        };
        let rev_ok = s.revision.branch.as_deref().is_none_or(utf16_ok)
            && s.revision.tag.as_deref().is_none_or(utf16_ok)
            && s.revision.commit.as_deref().is_none_or(is_sha);
        chk(
            is_src_key(&s.key)
                && keys.insert(s.key.as_str())
                && utf16_ok(&s.name)
                && loc_ok
                && rev_ok
                && s.file_rules.len() <= MAX_FILE_RULES,
            "source",
        )?;
        rel_all("source.file_rules", &s.file_rules)?;
    }
    let ReferenceShareManifest::Build(b) = m else {
        return Ok(());
    };
    chk(
        b.layers.len() <= MAX_LAYERS
            && b.layers.iter().all(|l| {
                is_src_key(&l.source) && keys.contains(l.source.as_str()) && utf16_ok(&l.role)
            }),
        "layers",
    )?;
    for (k, v) in &b.selections {
        let v_ok = match v {
            SelectionValue::Single(s) => utf16_ok(s),
            SelectionValue::Multiple(xs) => {
                xs.len() <= MAX_SELECTION_ITEMS && xs.iter().all(|i| utf16_ok(i))
            }
        };
        chk(utf16_ok(k) && v_ok, "selections")?;
    }
    for (f, ps) in [("include", &b.include), ("exclude", &b.exclude)] {
        chk(ps.len() <= MAX_FILE_RULES, f)?;
        rel_all(f, ps)?;
    }
    for (k, v) in &b.replacements {
        rel_one("replacements.key", k)?;
        rel_one("replacements.value", v)?;
    }
    chk(b.parts.len() <= MAX_PARTS, "parts")?;
    let hex = |c: &str| {
        c.strip_prefix('#')
            .is_some_and(|h| h.len() == 6 && h.bytes().all(|x| x.is_ascii_hexdigit()))
    };
    for p in &b.parts {
        chk(
            is_src_key(&p.source)
                && keys.contains(p.source.as_str())
                && p.quantity <= MAX_PART_QUANTITY
                && utf16_ok(&p.role)
                && p.color.as_deref().is_none_or(hex),
            "part",
        )?;
        rel_one("part.path", &p.path)?;
    }
    Ok(())
}

pub fn reference_share_warnings(manifest: &ReferenceShareManifest) -> Vec<String> {
    let mut w = vec![
        "No model files are included. Recipients must obtain files from the original publishers.".to_owned(),
        "Review names, relative paths, options, and source visibility before sharing. Private repositories may still have publisher URLs.".to_owned(),
    ];
    for s in manifest.sources() {
        match &s.location {
            SourceLocation::Manual => w.push(format!("{}: original files must be located manually; no shareable publisher URL is included.", s.name)),
            SourceLocation::Publisher { .. } if s.revision.commit.is_none() => w.push(format!("{}: no immutable commit is recorded; the recipient must verify the revision.", s.name)),
            SourceLocation::Publisher { .. } => {}
        }
    }
    w
}

fn validate_mapping(
    manifest: &ReferenceShareManifest,
    mapping: &ReferenceShareMapping,
) -> Result<(), VErr> {
    let keys: HashSet<&str> = manifest.sources().iter().map(|s| s.key.as_str()).collect();
    let mut targets = HashSet::with_capacity(mapping.len());
    for (k, pid) in mapping {
        if !keys.contains(k.as_str()) {
            return Err(VErr::InvalidMapping("unknown source key"));
        }
        if !targets.insert(pid.get()) {
            return Err(VErr::InvalidMapping("duplicate target Library Source"));
        }
    }
    Ok(())
}

fn validate_import_parts(
    build: &BuildManifest,
    mapping: &ReferenceShareMapping,
) -> Result<(), VErr> {
    let mut seen: HashMap<i64, HashSet<&str>> = HashMap::new();
    for p in build.parts.iter().filter(|p| p.included) {
        let role = js_trim(&p.role);
        if !(1..=MAX_PLAN_DRAFT_PART_QUANTITY).contains(&p.quantity)
            || role.is_empty()
            || role.chars().count() > MAX_PART_ROLE_CHARS
        {
            return Err(VErr::InvalidPartChoice);
        }
        if let Some(pid) = mapping.get(&p.source).copied().map(as_i64)
            && !seen.entry(pid).or_default().insert(p.path.as_str())
        {
            return Err(VErr::DuplicateImportedPart(pid, p.path.clone()));
        }
    }
    Ok(())
}

fn q_opt<T: rusqlite::types::FromSql>(
    tx: &Transaction<'_>,
    sql: &str,
    p: impl rusqlite::Params,
) -> rusqlite::Result<Option<T>> {
    tx.query_row(sql, p, |r| r.get(0)).optional()
}

fn read_source_reference(
    tx: &Transaction<'_>,
    t: &str,
    id: i64,
    key: String,
) -> Result<Option<ReferenceSource>, rusqlite::Error> {
    const SQL: &str = "SELECT name, url, branch, tag, source_kind, last_commit_sha, imported_paths FROM projects WHERE tenant_id = ?1 AND id = ?2";
    tx.query_row(SQL, params![t, id], |r| {
        let (url, kind): (String, String) = (r.get(1)?, r.get(4)?);
        let ok = kind != "local" && is_share_publisher_url(&url);
        let sha: Option<String> = r.get(5)?;
        let revision = SourceRevision {
            branch: ok.then(|| r.get(2)).transpose()?,
            tag: if ok { r.get(3)? } else { None },
            commit: sha.filter(|s| ok && is_sha(s)),
        };
        let location = if ok {
            SourceLocation::Publisher { url }
        } else {
            SourceLocation::Manual
        };
        Ok(ReferenceSource {
            key,
            name: r.get(0)?,
            location,
            revision,
            file_rules: crate::catalog::rules(r.get(6)?).0,
        })
    })
    .optional()
}

fn finalize_export(
    m: ReferenceShareManifest,
) -> Result<ReferenceShareExport, ReferenceSharingError> {
    validate_manifest(&m)?;
    let bytes = serde_json::to_string_pretty(&m)
        .map_err(|e| WriterFailure::Internal(anyhow::Error::new(e)))?
        .len()
        + 1;
    if bytes > MAX_REFERENCE_SHARE_BYTES {
        return Err(ReferenceSharingError::TooLarge {
            bytes,
            limit: MAX_REFERENCE_SHARE_BYTES,
        });
    }
    Ok(ReferenceShareExport {
        warnings: reference_share_warnings(&m),
        manifest: m,
    })
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct StoredKitFields {
    selections: BTreeMap<String, SelectionValue>,
    include: Vec<String>,
    exclude: Vec<String>,
    replacements: BTreeMap<String, String>,
}

fn export_build_in_tx(tx: &Transaction<'_>, t: &str, build_id: i64) -> R<ReferenceShareExport> {
    let unexp = |reason| E::UnexportableBuild { reason };
    let title: String = q_opt(
        tx,
        "SELECT name FROM build_profiles WHERE tenant_id = ?1 AND id = ?2",
        params![t, build_id],
    )?
    .ok_or(E::BuildNotFound)?;
    let (mut sources, mut by_proj, mut lkeys, mut layers) =
        (Vec::new(), HashMap::new(), HashMap::new(), Vec::new());
    let mut l_stmt = tx.prepare("SELECT layer_type, project_id FROM profile_layers WHERE tenant_id = ?1 AND profile_id = ?2 ORDER BY layer_order, id LIMIT 1001")?;
    let mut l_rows = l_stmt.query(params![t, build_id])?;
    let mut l_count = 0usize;
    while let Some(r) = l_rows.next()? {
        l_count += 1;
        chk(l_count <= MAX_LAYERS, "layers")?;
        let (lt, Some(pid)): (String, Option<i64>) = (r.get(0)?, r.get(1)?) else {
            continue;
        };
        let (key, name) = if let Some(pair) = by_proj.get(&pid) {
            Clone::clone(pair)
        } else {
            chk(sources.len() < MAX_SOURCES, "sources")?;
            let key = format!("source-{}", sources.len() + 1);
            let src = read_source_reference(tx, t, pid, key.clone())?
                .ok_or_else(|| unexp("a Build Source is unavailable"))?;
            let pair = (key, src.name.clone());
            by_proj.insert(pid, pair.clone());
            sources.push(src);
            pair
        };
        lkeys.insert(format!("{lt}:{name}"), key.clone());
        layers.push(ReferenceLayer {
            source: key,
            role: lt,
        });
    }
    let raw_kit: Option<String> = q_opt(
        tx,
        "SELECT value FROM app_settings WHERE tenant_id = ?1 AND key = ?2",
        params![t, format!("kit_manifest_{build_id}")],
    )?;
    let kit: StoredKitFields = raw_kit
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let mut p_stmt = tx.prepare("SELECT relative_path, source_layer, quantity_effective, included, role, filament_color_id, filament_custom_hex FROM parts WHERE tenant_id = ?1 AND profile_id = ?2 ORDER BY filename, id LIMIT 100001")?;
    let mut p_rows = p_stmt.query(params![t, build_id])?;
    let mut parts = Vec::new();
    while let Some(r) = p_rows.next()? {
        chk(parts.len() < MAX_PARTS, "parts")?;
        let sl: String = r.get(1)?;
        let source = lkeys
            .get(&sl)
            .ok_or_else(|| unexp("a part has an unresolved Source"))?;
        let qty = u32::try_from(r.get::<_, i64>(2)?)
            .ok()
            .filter(|&q| q <= MAX_PART_QUANTITY)
            .ok_or_else(|| unexp("a part quantity is out of range"))?;
        let (cid, hex): (Option<String>, Option<String>) = (r.get(5)?, r.get(6)?);
        let color = hex
            .filter(|h| !h.is_empty())
            .or_else(|| part_catalog_color(cid.as_deref()).map(|c| c.hex.clone()));
        parts.push(ReferencePart {
            source: source.clone(),
            path: r.get(0)?,
            quantity: qty,
            included: r.get(3)?,
            role: r.get(4)?,
            color,
        });
    }
    let m = BuildManifest {
        format: REFERENCE_SHARE_FORMAT.into(),
        version: REFERENCE_SHARE_VERSION,
        title,
        sources,
        layers,
        selections: kit.selections,
        include: kit.include,
        exclude: kit.exclude,
        replacements: kit.replacements,
        parts,
    };
    finalize_export(ReferenceShareManifest::Build(m)).map_err(|e| match e {
        E::Invalid(_) => unexp("Build metadata failed reference-share safety validation"),
        other => other,
    })
}

fn export_collection_in_tx(
    tx: &Transaction<'_>,
    t: &str,
    title: String,
    source_ids: &[i64],
) -> Result<ReferenceShareExport, ReferenceSharingError> {
    let mut sources = Vec::with_capacity(source_ids.len());
    for &source_id in source_ids {
        let key = format!("source-{}", sources.len() + 1);
        let src = read_source_reference(tx, t, source_id, key)?
            .ok_or(ReferenceSharingError::SourceNotFound { source_id })?;
        sources.push(src);
    }
    finalize_export(ReferenceShareManifest::Collection(CollectionManifest {
        format: REFERENCE_SHARE_FORMAT.into(),
        version: REFERENCE_SHARE_VERSION,
        title,
        sources,
    }))
}

type Probe = (Option<String>, BTreeSet<String>);
type Report = (DependencyInspection, Option<(String, i64)>);

fn resolve_local_root(
    repos: &Path,
    fp: SourceFilesystemPolicy,
    id: i64,
    s: Option<&str>,
) -> Option<PathBuf> {
    let p = Path::new(s.map(js_trim).filter(|s| !s.is_empty())?);
    if !p.is_absolute()
        || p.components()
            .any(|c| matches!(c, Component::CurDir | Component::ParentDir))
    {
        return None;
    }
    let can = std::fs::canonicalize(p).ok().filter(|c| c.is_dir())?;
    if fp == SourceFilesystemPolicy::TrustedSingleUser {
        return Some(can);
    }
    let ws = repos.join(id.to_string());
    let (m, w) = (
        std::fs::symlink_metadata(&ws).ok()?,
        std::fs::canonicalize(&ws).ok()?,
    );
    (!m.file_type().is_symlink() && m.is_dir() && can.starts_with(&w)).then_some(can)
}

/// Walk snapshot/checkout filenames using [`pp_os::Dir`] metadata only (zero model-byte reads).
fn walk_snapshot_filenames(root: &Path) -> Option<BTreeSet<String>> {
    let (mut pending, mut files) = (
        vec![(pp_os::Dir::open(root).ok()?, String::new())],
        BTreeSet::new(),
    );
    while let Some((cur, pfx)) = pending.pop() {
        let Ok(es) = cur.entries() else { continue };
        let mut names: Vec<String> = es
            .flatten()
            .filter_map(|n| n.to_str().map(str::to_owned))
            .collect();
        names.sort();
        let mut subdirs = Vec::new();
        for n in names {
            let skip = pfx.is_empty()
                && matches!(
                    n.as_str(),
                    ".printpartner-source-snapshot.json" | "derived" | "revisions"
                );
            if skip || matches!(n.as_str(), ".git" | "node_modules" | ".docs-text") {
                continue;
            }
            let Ok(st) = cur.status_nofollow(&n) else {
                continue;
            };
            let rel = format!("{pfx}{n}");
            if st.is_dir() {
                if let Ok(s) = cur.open_dir_nofollow(&n) {
                    subdirs.push((s, format!("{rel}/")));
                }
            } else if st.is_file() {
                files.insert(rel);
                if files.len() >= crate::source_files::MAX_FILES {
                    return Some(files);
                }
            }
        }
        pending.extend(subdirs.into_iter().rev());
    }
    Some(files)
}

fn inspect_in_tx(
    tx: &Transaction<'_>,
    t: &str,
    repos: &Path,
    pol: AuthPolicy,
    m: &ReferenceShareManifest,
    mp: &ReferenceShareMapping,
) -> Result<Report, rusqlite::Error> {
    let ReferenceShareManifest::Build(b) = m else {
        return Ok((
            DependencyInspection {
                dependencies: Vec::new(),
                printable: false,
            },
            None,
        ));
    };
    let fp = SourceFilesystemPolicy::for_auth(&pol);
    let commits: HashMap<&str, Option<&str>> = b
        .sources
        .iter()
        .map(|s| (s.key.as_str(), s.revision.commit.as_deref()))
        .collect();
    let (mut cached, mut missing) = (HashMap::<i64, Option<Probe>>::new(), None);
    let mut stmt = tx.prepare("SELECT p.local_path, p.last_commit_sha, r.snapshot_locator, r.upstream_revision_key FROM projects p LEFT JOIN source_revisions r ON r.id = p.current_source_revision_id AND r.project_id = p.id AND r.tenant_id = p.tenant_id WHERE p.tenant_id = ?1 AND p.id = ?2")?;
    for (k, &proj) in mp {
        let pid = as_i64(proj);
        if cached.contains_key(&pid) {
            continue;
        }
        let probe = stmt
            .query_row(params![t, pid], |r| {
                let lp: Option<String> = r.get(0)?;
                let sha: Option<String> = r.get(1)?;
                let loc: Option<String> = r.get(2)?;
                let uk: Option<String> = r.get(3)?;
                let root = loc.map_or_else(
                    || resolve_local_root(repos, fp, pid, lp.as_deref()),
                    |l| revision_root(repos, pid, &l),
                );
                let commit = sha
                    .filter(|s| !s.is_empty())
                    .or_else(|| uk.filter(|s| !s.is_empty()));
                Ok((
                    commit,
                    root.as_deref()
                        .and_then(walk_snapshot_filenames)
                        .unwrap_or_default(),
                ))
            })
            .optional()?;
        if probe.is_none() && missing.is_none() {
            missing = Some((k.clone(), pid));
        }
        cached.insert(pid, probe);
    }
    let (mut seen, mut dependencies) = (HashSet::new(), Vec::new());
    for pt in b
        .parts
        .iter()
        .filter(|p| p.included && seen.insert((p.source.as_str(), p.path.as_str())))
    {
        let status = match mp
            .get(&pt.source)
            .copied()
            .and_then(|id| cached.get(&as_i64(id)))
            .and_then(Option::as_ref)
        {
            Some((cm, fs)) if fs.contains(&pt.path) => match (
                commits.get(pt.source.as_str()).copied().flatten(),
                cm.as_deref(),
            ) {
                (Some(exp), Some(act)) if exp.eq_ignore_ascii_case(act) => DependencyState::Ready,
                _ => DependencyState::RevisionUnverified,
            },
            _ => DependencyState::FileRequired,
        };
        dependencies.push(ReferenceDependency {
            source_key: pt.source.clone(),
            path: pt.path.clone(),
            status,
        });
    }
    let printable = !dependencies.is_empty()
        && dependencies
            .iter()
            .all(|e| e.status == DependencyState::Ready);
    Ok((
        DependencyInspection {
            dependencies,
            printable,
        },
        missing,
    ))
}

fn import_receipt_key(m: &ReferenceShareManifest, mp: &ReferenceShareMapping) -> R<String> {
    let entries: Vec<(&str, u64)> = mp.iter().map(|(k, v)| (k.as_str(), v.get())).collect();
    let bytes = serde_json::to_vec(&json!({ "manifest": m, "mapping": entries }))
        .map_err(|e| WriterFailure::Internal(anyhow::Error::new(e)))?;
    Ok(format!(
        "reference-share.import.{}",
        hex::encode(Sha256::digest(&bytes))
    ))
}

fn available_build_name(tx: &Transaction<'_>, t: &str, title: &str) -> R<String> {
    let base = match js_trim(title) {
        "" => "Imported Build",
        s => s,
    };
    let mut stmt = tx.prepare("SELECT name FROM build_profiles WHERE tenant_id = ?1")?;
    let existing: HashSet<String> = stmt
        .query_map([t], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    if !existing.contains(base) {
        return Ok(base.to_owned());
    }
    (2..=100)
        .map(|i| format!("{base} ({i})"))
        .find(|c| !existing.contains(c))
        .ok_or(E::NameUnavailable)
}

fn source_naming_digest(tx: &Transaction<'_>, t: &str, mj: Option<&str>) -> R<Value> {
    let raw = q_opt(
        tx,
        "SELECT value FROM app_settings WHERE tenant_id = ?1 AND key = 'stl_naming_defaults'",
        [t],
    )?;
    let (global, md) = (
        parse_global(raw),
        mj.and_then(|s| serde_json::from_str::<Map<String, Value>>(s).ok())
            .unwrap_or_default(),
    );
    let ov = md
        .get("naming")
        .and_then(|n| n.get("override"))
        .filter(|v| !v.is_null())
        .cloned()
        .unwrap_or_else(|| json!({}));
    let res = if uses_defaults(&md) {
        project(md, global)
    } else {
        merge_override(ov, global)
    }
    .map_err(WriterFailure::from)?;
    Ok(res["effective_digest"].clone())
}

const UPSERT_SETTING_SQL: &str = "INSERT INTO app_settings(tenant_id, key, value) VALUES(?1, ?2, ?3) ON CONFLICT(tenant_id, key) DO UPDATE SET value = excluded.value";
const INSERT_DRAFT_SQL: &str = "INSERT INTO plan_drafts (tenant_id, profile_id, base_revision_id, base_plan_version, state, digest_format, snapshot_digest, created_by, idempotency_key, created_at, rebased_from_draft_id, rebased_from_lifecycle_version, rebased_from_snapshot_digest) VALUES (?1, ?2, NULL, 0, 'open', 'plan-draft-v1', ?3, ?4, ?5, ?6, NULL, NULL, NULL)";
const INSERT_INPUT_SQL: &str = "INSERT INTO plan_draft_inputs (tenant_id, draft_id, source_id, source_layer, layer_order, tracking_kind, source_revision_id, manifest_digest, effective_naming_digest) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)";
const INSERT_PART_SQL: &str = "INSERT INTO plan_draft_parts (tenant_id, draft_id, base_revision_part_id, part_key, relative_path, filename, source_layer, status, role_inferred, role_override, filament_color_id, filament_custom_hex, spoolman_spool_id, quantity_inferred, quantity_override, quantity_effective, included, notes, github_blob_url, geometry_same, requirement, option_group_id, manifest_source, artifact_digest) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24)";

fn import_in_tx(
    tx: &Transaction<'_>,
    t: &str,
    repos: &Path,
    pol: AuthPolicy,
    m: &ReferenceShareManifest,
    mp: &ReferenceShareMapping,
    rcpt: &str,
) -> R<ImportReferenceShareResult> {
    let ReferenceShareManifest::Build(build) = m else {
        return Err(VErr::UnsupportedKindForImport.into());
    };
    let (insp, missing) = inspect_in_tx(tx, t, repos, pol, m, mp)?;
    let deps = insp.dependencies;
    if let Some((source_key, source_id)) = missing {
        return Err(E::MissingSource {
            source_key,
            source_id,
            dependencies: deps,
        });
    }
    if !insp.printable {
        let missing_file = deps.is_empty()
            || deps
                .iter()
                .any(|d| d.status == DependencyState::FileRequired);
        return Err(if missing_file {
            E::FileRequired { dependencies: deps }
        } else {
            E::RevisionUnverified { dependencies: deps }
        });
    }
    const EX_SQL: &str = "SELECT b.id, b.name FROM app_settings a JOIN build_profiles b ON b.tenant_id = a.tenant_id AND b.id = CAST(trim(a.value) AS INTEGER) WHERE a.tenant_id = ?1 AND a.key = ?2 AND trim(a.value) GLOB '[1-9]*'";
    if let Some((profile_id, profile_name)) = tx
        .query_row(EX_SQL, params![t, rcpt], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?
    {
        return Ok(ImportReferenceShareResult {
            profile_id,
            profile_name,
            created: false,
            printable: true,
            dependencies: deps,
        });
    }
    let cnt: i64 = tx.query_row(
        "SELECT count(*) FROM build_profiles WHERE tenant_id = ?1",
        [t],
        |r| r.get(0),
    )?;
    if cnt >= i64::try_from(crate::build_graph::MAX_BUILDS).unwrap_or(i64::MAX) {
        return Err(E::BuildLimitReached);
    }

    let (mut ids, mut seen) = (Vec::new(), HashSet::new());
    for k in build
        .layers
        .iter()
        .map(|l| &l.source)
        .chain(build.parts.iter().filter(|p| p.included).map(|p| &p.source))
    {
        if let Some(id) = mp.get(k).copied().map(as_i64)
            && seen.insert(id)
        {
            ids.push(id);
        }
    }
    if ids.is_empty() {
        return Err(E::FileRequired { dependencies: deps });
    }

    let (profile_name, now) = (
        available_build_name(tx, t, &build.title)?,
        auth::catalog_timestamp(),
    );
    tx.execute("INSERT INTO build_profiles(tenant_id, name, config_modified_at, last_used_at) VALUES(?1, ?2, ?3, ?3)", params![t, profile_name, now])?;
    let pid = tx.last_insert_rowid();

    let (mut by_proj, mut rows) = (
        HashMap::with_capacity(ids.len()),
        Vec::with_capacity(ids.len()),
    );
    let mut p_q = tx.prepare("SELECT p.name, p.current_source_revision_id, r.manifest_digest, p.metadata_json FROM projects p LEFT JOIN source_revisions r ON r.id = p.current_source_revision_id AND r.project_id = p.id AND r.tenant_id = p.tenant_id WHERE p.tenant_id = ?1 AND p.id = ?2")?;
    let mut pl_ins = tx.prepare("INSERT INTO profile_layers(tenant_id, profile_id, layer_order, layer_type, project_id) VALUES(?1, ?2, ?3, ?4, ?5)")?;
    for (idx, &proj_id) in ids.iter().enumerate() {
        let (lt, lo) = (
            if idx == 0 { "base" } else { "addon" },
            i64::try_from(idx).unwrap_or(i64::MAX),
        );
        pl_ins.execute(params![t, pid, lo, lt, proj_id])?;
        let name: String = p_q.query_row(params![t, proj_id], |r| r.get(0))?;
        let (rid, md, mj): (Option<i64>, Option<String>, Option<String>) = p_q
            .query_row(params![t, proj_id], |r| {
                Ok((r.get(1)?, r.get(2)?, r.get(3)?))
            })?;
        let (sl, nd) = (
            format!("{lt}:{name}"),
            source_naming_digest(tx, t, mj.as_deref())?,
        );
        let nd_s = nd.as_str().unwrap_or_default().to_owned();
        let (tk, sr, dg) = rid.zip(md).map_or(("untracked", None, None), |(r, d)| {
            ("revision", Some(r), Some(d))
        });
        rows.push((proj_id, sl.clone(), lo, tk, sr, dg, nd_s));
        by_proj.insert(proj_id, (sl, lt));
    }
    let inputs: Vec<Value> = rows.iter().map(|r| json!({ "sourceId": r.0, "sourceLayer": r.1, "layerOrder": r.2, "trackingKind": r.3, "sourceRevisionId": r.4, "manifestDigest": r.5, "effectiveNamingDigest": r.6 })).collect();
    let kit_v = json!({ "name": build.title, "layers": [], "base_source_id": Value::Null, "addon_source_ids": [], "selections": &build.selections, "include": &build.include, "exclude": &build.exclude, "replacements": &build.replacements, "choice_tree": [], "category_links": [] }).to_string();
    tx.execute(
        UPSERT_SETTING_SQL,
        params![t, format!("kit_manifest_{pid}"), kit_v],
    )?;

    let parts: Vec<DraftPart> = build.parts.iter().filter(|p| p.included).filter_map(|p| {
        let (sl, st) = by_proj.get(&mp.get(&p.source).copied().map(as_i64)?)?;
        let pk = p.path.replace('\\', "/").to_lowercase().trim_matches('/').to_owned();
        let f = p.path.rsplit('/').next().unwrap_or(&p.path);
        let v = json!({ "baseRevisionPartId": Value::Null, "partKey": pk, "relativePath": p.path, "filename": f, "sourceLayer": sl, "status": st, "roleInferred": "primary", "roleOverride": js_trim(&p.role), "filamentColorId": Value::Null, "filamentCustomHex": p.color, "spoolmanSpoolId": Value::Null, "quantityInferred": 1, "quantityOverride": p.quantity, "quantityEffective": p.quantity, "included": true, "notes": "", "githubBlobUrl": Value::Null, "geometrySame": Value::Null, "artifactDigest": Value::Null });
        Some(DraftPart::new(v, PartManifestMetadata::default()))
    }).collect();

    let hdr = json!({ "baseRevisionId": Value::Null, "basePlanVersion": 0 });
    let digest = planning(&hdr, &inputs, &parts).map_err(WriterFailure::from)?;
    tx.execute(
        INSERT_DRAFT_SQL,
        params![t, pid, digest, IMPORT_ACTOR, rcpt, now],
    )?;
    let did = tx.last_insert_rowid();
    crate::domain_events::draft_changed(tx, t, pid, did).map_err(WriterFailure::from)?;

    let mut ins_in = tx.prepare(INSERT_INPUT_SQL)?;
    for r in &rows {
        ins_in.execute(params![t, did, r.0, r.1, r.2, r.3, r.4, r.5, r.6])?;
    }
    let fields = [vec!["baseRevisionPartId"], PART_FIELDS.to_vec()].concat();
    let mut ins_pt = tx.prepare(INSERT_PART_SQL)?;
    for part in &parts {
        let fvals = part.sql_fields(&fields).map_err(WriterFailure::from)?;
        let mut v: Vec<rusqlite::types::Value> = Vec::with_capacity(fvals.len() + 2);
        v.extend([t.to_owned().into(), did.into()]);
        v.extend(fvals.into_iter().map(|(_, x)| x));
        ins_pt.execute(rusqlite::params_from_iter(v))?;
    }
    tx.execute(UPSERT_SETTING_SQL, params![t, rcpt, pid.to_string()])?;
    Ok(ImportReferenceShareResult {
        profile_id: pid,
        profile_name,
        created: true,
        printable: true,
        dependencies: deps,
    })
}

#[cfg(test)]
mod tests;
