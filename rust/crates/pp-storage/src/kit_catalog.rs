//! Writable SQLite kit catalog storage (GRE-2065).
//! Schema step 54 installs `kit_catalogs` behind `desktop_rebuild`; reads fall back lazily
//! to [`KitCatalog::shipped_default`] (`revision = 0`, `is_default = true`), and Rust never writes disk YAML.

use crate::{
    SettingsClient, Shared, WriterFailure, WriterOwner,
    auth::AuthPolicy,
    read_model::{Credential, views::js_trim},
    write::authorize,
};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Deserializer, Serialize, de::Error as _};
use serde_json::Value;
use std::{
    borrow::Borrow,
    collections::{BTreeMap, BTreeSet},
    fmt,
    sync::{Arc, OnceLock, atomic::AtomicBool},
    time::Duration,
};

pub(crate) const SCHEMA_STEP: u64 = 54;
pub const CATALOG_VERSION: u32 = 1;
pub const MAX_CATALOG_BYTES: usize = 512 * 1024;
pub const MAX_BASES: usize = 256;
pub const MAX_CATEGORIES: usize = 128;
pub const MAX_SOURCES_PER_CATEGORY: usize = 256;
pub const MAX_PRESETS: usize = 256;
pub const MAX_ID_LEN: usize = 64;

const SHIPPED_CATALOG_YAML: &[u8] = include_bytes!(
    // ast-grep-ignore: no-writer-family-literal -- Read-only embedded shipped default catalog; no disk YAML writes.
    "../../../../web/apps/server/src/data/kit-catalog.yaml"
);

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct CatalogId(String);

impl CatalogId {
    pub fn parse(raw: &str) -> Result<Self, KitCatalogValidationError> {
        let valid = raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
        if raw.is_empty() || raw.len() > MAX_ID_LEN || matches!(raw, "." | "..") || !valid {
            return Err(KitCatalogValidationError::InvalidId { id: raw.to_owned() });
        }
        Ok(Self(raw.to_owned()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CatalogId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl Borrow<str> for CatalogId {
    fn borrow(&self) -> &str {
        &self.0
    }
}
impl<'de> Deserialize<'de> for CatalogId {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Self::parse(&String::deserialize(d)?).map_err(D::Error::custom)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AddonRule {
    #[default]
    PickOne,
    PickAny,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SelectionValue {
    Single(String),
    Multiple(Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaseEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub source_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub printer_family: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub default_addons: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub compatible_addons: Vec<CatalogId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddonSourceEntry {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub compatible_bases: Vec<CatalogId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddonCategory {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default)]
    pub rule: AddonRule,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces_slot: Option<String>,
    #[serde(default)]
    pub sources: Vec<AddonSourceEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StackPreset {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub base: CatalogId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addon_sources: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub default_selections: BTreeMap<String, SelectionValue>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KitCatalog {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub bases: BTreeMap<CatalogId, BaseEntry>,
    #[serde(default)]
    pub addon_categories: BTreeMap<CatalogId, AddonCategory>,
    #[serde(default)]
    pub stack_presets: BTreeMap<CatalogId, StackPreset>,
}

const fn default_version() -> u32 {
    CATALOG_VERSION
}
impl Default for KitCatalog {
    fn default() -> Self {
        Self::empty()
    }
}

impl KitCatalog {
    pub fn empty() -> Self {
        Self {
            version: CATALOG_VERSION,
            bases: BTreeMap::new(),
            addon_categories: BTreeMap::new(),
            stack_presets: BTreeMap::new(),
        }
    }

    pub fn shipped_default() -> Self {
        static SHIPPED: OnceLock<KitCatalog> = OnceLock::new();
        SHIPPED
            .get_or_init(|| {
                std::str::from_utf8(SHIPPED_CATALOG_YAML)
                    .ok()
                    .and_then(|s| parse_document(s, CatalogDocumentFormat::Yaml).ok())
                    .unwrap_or_else(Self::empty)
            })
            .clone()
    }

    pub fn validate(&self) -> Result<(), KitCatalogValidationError> {
        if self.version != CATALOG_VERSION {
            return Err(KitCatalogValidationError::InvalidVersion(self.version));
        }
        check_cap(self.bases.len(), MAX_BASES, "bases")?;
        check_cap(
            self.addon_categories.len(),
            MAX_CATEGORIES,
            "addon_categories",
        )?;
        check_cap(self.stack_presets.len(), MAX_PRESETS, "stack_presets")?;
        for (base_id, base) in &self.bases {
            nonblank(&base.source_name, "bases.source_name")?;
            base.default_addons
                .iter()
                .try_for_each(|a| nonblank(a, "bases.default_addons"))?;
            if let Some(cat) = base
                .compatible_addons
                .iter()
                .find(|c| !self.addon_categories.contains_key(*c))
            {
                return Err(KitCatalogValidationError::UnknownCategory {
                    base: base_id.to_string(),
                    category: cat.to_string(),
                });
            }
        }
        for (cat_id, cat) in &self.addon_categories {
            check_cap(
                cat.sources.len(),
                MAX_SOURCES_PER_CATEGORY,
                "addon_categories.sources",
            )?;
            if let Some(slot) = &cat.replaces_slot {
                nonblank(slot, "addon_categories.replaces_slot")?;
            }
            for src in &cat.sources {
                nonblank(&src.name, "addon_categories.sources.name")?;
                if let Some(b) = src
                    .compatible_bases
                    .iter()
                    .find(|b| !self.bases.contains_key(*b))
                {
                    return Err(KitCatalogValidationError::UnknownCompatibleBase {
                        category: cat_id.to_string(),
                        addon_source: src.name.clone(),
                        base: b.to_string(),
                    });
                }
            }
        }
        for (pid, preset) in &self.stack_presets {
            if !self.bases.contains_key(&preset.base) {
                return Err(KitCatalogValidationError::UnknownBase {
                    preset: pid.to_string(),
                    base: preset.base.to_string(),
                });
            }
            preset
                .addon_sources
                .iter()
                .try_for_each(|a| nonblank(a, "stack_presets.addon_sources"))?;
            for (group, sel) in &preset.default_selections {
                nonblank(group, "stack_presets.default_selections")?;
                validate_selection(pid.as_str(), group, sel)?;
            }
        }
        Ok(())
    }
}

fn check_cap(
    len: usize,
    limit: usize,
    kind: &'static str,
) -> Result<(), KitCatalogValidationError> {
    if len > limit {
        return Err(KitCatalogValidationError::TooMany { kind, limit });
    }
    Ok(())
}

fn nonblank(value: &str, field: &'static str) -> Result<(), KitCatalogValidationError> {
    if js_trim(value).is_empty() {
        return Err(KitCatalogValidationError::BlankField(field));
    }
    Ok(())
}

fn validate_selection(
    preset: &str,
    group: &str,
    sel: &SelectionValue,
) -> Result<(), KitCatalogValidationError> {
    match sel {
        SelectionValue::Single(v) => nonblank(v, "stack_presets.default_selections"),
        SelectionValue::Multiple(vals) => {
            let mut seen = BTreeSet::new();
            for v in vals {
                nonblank(v, "stack_presets.default_selections")?;
                if !seen.insert(js_trim(v)) {
                    return Err(KitCatalogValidationError::DuplicateSelection {
                        preset: preset.to_owned(),
                        group: group.to_owned(),
                    });
                }
            }
            Ok(())
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredKitCatalog {
    pub version: u32,
    pub revision: u64,
    pub is_default: bool,
    pub updated_at: Option<String>,
    pub catalog: KitCatalog,
}

impl StoredKitCatalog {
    pub fn shipped_default() -> Self {
        Self::row(0, None, KitCatalog::shipped_default())
    }
    fn row(revision: u64, updated_at: Option<String>, catalog: KitCatalog) -> Self {
        Self {
            version: catalog.version,
            revision,
            is_default: revision == 0,
            updated_at,
            catalog,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogDocumentFormat {
    Json,
    Yaml,
    Auto,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum KitCatalogValidationError {
    #[error("kit catalog version must be {CATALOG_VERSION}, got {0}")]
    InvalidVersion(u32),
    #[error("invalid catalog id {id:?}")]
    InvalidId { id: String },
    #[error("blank field in {0}")]
    BlankField(&'static str),
    #[error("too many {kind} (limit {limit})")]
    TooMany { kind: &'static str, limit: usize },
    #[error("duplicate selection value in preset {preset:?} group {group:?}")]
    DuplicateSelection { preset: String, group: String },
    #[error("stack preset {preset:?} references unknown base {base:?}")]
    UnknownBase { preset: String, base: String },
    #[error("base {base:?} references unknown addon category {category:?}")]
    UnknownCategory { base: String, category: String },
    #[error("addon source {addon_source:?} in {category:?} references unknown base {base:?}")]
    UnknownCompatibleBase {
        category: String,
        addon_source: String,
        base: String,
    },
    #[error("invalid kit catalog document: {0}")]
    Parse(String),
}

#[derive(Debug, thiserror::Error)]
pub enum KitCatalogError {
    #[error("{0}")]
    Invalid(#[from] KitCatalogValidationError),
    #[error("kit catalog changed (current revision {current_revision})")]
    Conflict { current_revision: u64 },
    #[error("kit catalog exceeds {MAX_CATALOG_BYTES} byte limit")]
    TooLarge,
    #[error("stored kit catalog is unreadable")]
    StoredInvalid,
    #[error(transparent)]
    Writer(#[from] WriterFailure),
}

impl From<rusqlite::Error> for KitCatalogError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Writer(error.into())
    }
}
impl KitCatalogError {
    pub(crate) fn into_writer_failure(self) -> WriterFailure {
        match self {
            Self::Writer(failure) => failure,
            other => WriterFailure::Internal(anyhow::Error::new(other)),
        }
    }
}

#[derive(Clone)]
pub struct KitCatalogClient {
    shared: Arc<Shared>,
    readers: SettingsClient,
    policy: AuthPolicy,
}

impl WriterOwner {
    #[cfg(feature = "desktop_rebuild")]
    pub fn kit_catalog(&self, policy: AuthPolicy) -> anyhow::Result<KitCatalogClient> {
        crate::auth::validate_policy(policy)?;
        Ok(KitCatalogClient {
            shared: self.client.shared.clone(),
            readers: self.client(),
            policy,
        })
    }
}

impl KitCatalogClient {
    pub fn read(
        &self,
        credential: Credential,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<StoredKitCatalog, KitCatalogError> {
        let policy = self.policy;
        self.readers
            .read("kit_catalog.read", cancelled, wait, move |tx| {
                let tenant = authorize(tx, &credential, policy)?.id().to_owned();
                Ok(read_row_opt(tx, &tenant)?.unwrap_or_else(StoredKitCatalog::shipped_default))
            })?
    }

    pub fn replace(
        &self,
        credential: Credential,
        catalog: KitCatalog,
        expected_revision: Option<u64>,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<StoredKitCatalog, KitCatalogError> {
        let json = validate_and_serialize(&catalog)?;
        let policy = self.policy;
        self.shared
            .write("kit_catalog.replace", cancelled, wait, move |tx, _| {
                let tenant = authorize(tx, &credential, policy)?.id().to_owned();
                write_catalog(tx, &tenant, catalog, &json, expected_revision)
            })?
    }

    pub fn import_document(
        &self,
        credential: Credential,
        raw_text: &str,
        format: CatalogDocumentFormat,
        expected_revision: Option<u64>,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<StoredKitCatalog, KitCatalogError> {
        if raw_text.len() > MAX_CATALOG_BYTES {
            return Err(KitCatalogError::TooLarge);
        }
        let catalog = parse_document(raw_text, format)?;
        self.replace(credential, catalog, expected_revision, cancelled, wait)
    }

    pub fn reset_to_default(
        &self,
        credential: Credential,
        expected_revision: Option<u64>,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<StoredKitCatalog, KitCatalogError> {
        let policy = self.policy;
        self.shared
            .write("kit_catalog.reset", cancelled, wait, move |tx, _| {
                let tenant = authorize(tx, &credential, policy)?.id().to_owned();
                verify_revision(tx, &tenant, expected_revision)?;
                tx.execute("DELETE FROM kit_catalogs WHERE tenant_id = ?1", [tenant])?;
                Ok(StoredKitCatalog::shipped_default())
            })?
    }
}

pub(crate) fn validate_and_serialize(catalog: &KitCatalog) -> Result<String, KitCatalogError> {
    catalog.validate()?;
    let json = serde_json::to_string(catalog)
        .map_err(|e| KitCatalogValidationError::Parse(e.to_string()))?;
    if json.len() > MAX_CATALOG_BYTES {
        return Err(KitCatalogError::TooLarge);
    }
    Ok(json)
}

fn parse_document(
    raw_text: &str,
    format: CatalogDocumentFormat,
) -> Result<KitCatalog, KitCatalogValidationError> {
    let use_json = matches!(format, CatalogDocumentFormat::Json)
        || (matches!(format, CatalogDocumentFormat::Auto)
            && raw_text.trim_start().starts_with('{'));
    if use_json {
        let mut de = serde_json::Deserializer::from_str(raw_text);
        return serde_path_to_error::deserialize(&mut de)
            .map_err(|e| KitCatalogValidationError::Parse(e.to_string()));
    }
    let value = crate::working_drafts::source_reads::parse_yaml_value(raw_text.as_bytes())
        .ok_or_else(|| KitCatalogValidationError::Parse("invalid YAML document".to_owned()))?;
    if !value.is_object() {
        return Err(KitCatalogValidationError::Parse(
            "kit catalog root must be an object".to_owned(),
        ));
    }
    serde_path_to_error::deserialize(value)
        .map_err(|e| KitCatalogValidationError::Parse(e.to_string()))
}

fn parse_revision(rev: i64) -> Result<u64, KitCatalogError> {
    u64::try_from(rev)
        .ok()
        .filter(|r| *r >= 1)
        .ok_or(KitCatalogError::StoredInvalid)
}

fn verify_revision(
    tx: &Transaction<'_>,
    tenant: &str,
    expected: Option<u64>,
) -> Result<u64, KitCatalogError> {
    let sql = "SELECT revision FROM kit_catalogs WHERE tenant_id = ?1";
    let stored: Option<i64> = tx.query_row(sql, [tenant], |r| r.get(0)).optional()?;
    let current = stored.map_or(Ok(0), parse_revision)?;
    if let Some(exp) = expected
        && exp != current
    {
        return Err(KitCatalogError::Conflict {
            current_revision: current,
        });
    }
    Ok(current)
}

fn write_catalog(
    tx: &Transaction<'_>,
    tenant: &str,
    catalog: KitCatalog,
    json: &str,
    expected: Option<u64>,
) -> Result<StoredKitCatalog, KitCatalogError> {
    let next = verify_revision(tx, tenant, expected)?.saturating_add(1);
    let next_i64 = i64::try_from(next).map_err(|_| KitCatalogError::StoredInvalid)?;
    let now: String = tx.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |r| {
        r.get(0)
    })?;
    let sql = "INSERT INTO kit_catalogs (tenant_id, revision, catalog_json, updated_at) VALUES (?1, ?2, ?3, ?4)
               ON CONFLICT(tenant_id) DO UPDATE SET revision = excluded.revision, catalog_json = excluded.catalog_json, updated_at = excluded.updated_at";
    tx.execute(sql, params![tenant, next_i64, json, now])?;
    Ok(StoredKitCatalog::row(next, Some(now), catalog))
}

pub(crate) fn read_row_opt(
    tx: &Transaction<'_>,
    tenant: &str,
) -> Result<Option<StoredKitCatalog>, KitCatalogError> {
    let sql = "SELECT revision, catalog_json, updated_at FROM kit_catalogs WHERE tenant_id = ?1";
    let row: Option<(i64, String, String)> = tx
        .query_row(sql, [tenant], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    let Some((rev, raw_json, updated_at)) = row else {
        return Ok(None);
    };
    let rev = parse_revision(rev)?;
    let cat: KitCatalog =
        serde_json::from_str(&raw_json).map_err(|_| KitCatalogError::StoredInvalid)?;
    cat.validate().map_err(|_| KitCatalogError::StoredInvalid)?;
    Ok(Some(StoredKitCatalog::row(rev, Some(updated_at), cat)))
}

pub(crate) fn read_catalog_or_default(
    tx: &Transaction<'_>,
    tenant: &str,
) -> Result<KitCatalog, KitCatalogError> {
    Ok(read_row_opt(tx, tenant)?.map_or_else(KitCatalog::shipped_default, |s| s.catalog))
}

pub(crate) fn read_catalog_json_for_tenant(
    tx: &Transaction<'_>,
    tenant: &str,
) -> Result<Option<Value>, KitCatalogError> {
    read_row_opt(tx, tenant)?
        .map(|s| serde_json::to_value(s.catalog).map_err(|_| KitCatalogError::StoredInvalid))
        .transpose()
}

pub(crate) fn infer_stack_preset(
    catalog: &KitCatalog,
    base_source: &str,
    addons: &[&str],
) -> Option<String> {
    let (base_id, _) = catalog
        .bases
        .iter()
        .find(|(_, b)| b.source_name == base_source)?;
    let (mut best, mut best_score) = (None, 0i64);
    for (id, p) in catalog
        .stack_presets
        .iter()
        .filter(|(_, p)| p.base == *base_id)
    {
        let hits = p
            .addon_sources
            .iter()
            .filter(|n| addons.contains(&n.as_str()))
            .count() as i64;
        let extra = addons
            .iter()
            .filter(|a| !p.addon_sources.iter().any(|n| n == *a))
            .count() as i64;
        let score = 3 * hits - p.addon_sources.len() as i64 - extra;
        if score > best_score {
            (best, best_score) = (Some(id.as_str().to_owned()), score);
        }
    }
    best
}

#[cfg(test)]
mod tests;
