//! Writable SQLite path-hints storage (GRE-2072).
//! Schema step 55 installs `path_hints` behind `desktop_rebuild`; reads fall back lazily
//! to [`PathHints::shipped_default`] (`revision = 0`, `is_default = true`), and Rust never writes disk YAML.

use crate::{
    SettingsClient, Shared, WriterFailure, WriterOwner,
    auth::AuthPolicy,
    read_model::{Credential, views::js_trim},
    write::authorize,
};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Deserializer, Serialize};
use std::{
    sync::{Arc, OnceLock, atomic::AtomicBool},
    time::Duration,
};

pub(crate) const SCHEMA_STEP: u64 = 55;
pub const PATH_HINTS_VERSION: u32 = 1;
pub const MAX_PATH_HINTS_BYTES: usize = 512 * 1024;
pub const MAX_RULES: usize = 1024;

const SHIPPED_HINTS_YAML: &[u8] = include_bytes!(
    // ast-grep-ignore: no-writer-family-literal -- Read-only embedded shipped default path hints; no disk YAML writes.
    "../../../../web/apps/server/src/data/path-hints.yaml"
);

fn deserialize_optional_string<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PathHintRule {
    pub path: String,
    pub option_group: String,
    pub variant_id: String,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_string",
        skip_serializing_if = "Option::is_none"
    )]
    pub label: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PathHints {
    pub version: u32,
    pub rules: Vec<PathHintRule>,
}

impl Default for PathHints {
    fn default() -> Self {
        Self::empty()
    }
}

impl PathHints {
    pub fn empty() -> Self {
        Self {
            version: PATH_HINTS_VERSION,
            rules: Vec::new(),
        }
    }

    pub fn shipped_default() -> Self {
        static SHIPPED: OnceLock<PathHints> = OnceLock::new();
        SHIPPED
            .get_or_init(|| {
                std::str::from_utf8(SHIPPED_HINTS_YAML)
                    .ok()
                    .and_then(|s| parse_document(s, PathHintsDocumentFormat::Yaml).ok())
                    .unwrap_or_else(Self::empty)
            })
            .clone()
    }

    pub fn validate(&self) -> Result<(), PathHintsValidationError> {
        if self.version != PATH_HINTS_VERSION {
            return Err(PathHintsValidationError::InvalidVersion(self.version));
        }
        if self.rules.len() > MAX_RULES {
            return Err(PathHintsValidationError::TooManyRules { limit: MAX_RULES });
        }
        for rule in &self.rules {
            nonblank(&rule.path, "rules.path")?;
            nonblank(&rule.option_group, "rules.option_group")?;
            nonblank(&rule.variant_id, "rules.variant_id")?;
            if let Some(label) = &rule.label {
                nonblank(label, "rules.label")?;
            }
        }
        Ok(())
    }
}

fn nonblank(value: &str, field: &'static str) -> Result<(), PathHintsValidationError> {
    if js_trim(value).is_empty() {
        return Err(PathHintsValidationError::BlankField(field));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredPathHints {
    pub version: u32,
    pub revision: u64,
    pub is_default: bool,
    pub updated_at: Option<String>,
    pub hints: PathHints,
}

impl StoredPathHints {
    pub fn shipped_default() -> Self {
        Self::row(0, None, PathHints::shipped_default())
    }

    fn row(revision: u64, updated_at: Option<String>, hints: PathHints) -> Self {
        Self {
            version: hints.version,
            revision,
            is_default: revision == 0,
            updated_at,
            hints,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathHintsDocumentFormat {
    Json,
    Yaml,
    Auto,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PathHintsValidationError {
    #[error("path hints version must be {PATH_HINTS_VERSION}, got {0}")]
    InvalidVersion(u32),
    #[error("blank field in {0}")]
    BlankField(&'static str),
    #[error("too many path hint rules (limit {limit})")]
    TooManyRules { limit: usize },
    #[error("invalid path hints document: {0}")]
    Parse(String),
}

#[derive(Debug, thiserror::Error)]
pub enum PathHintsError {
    #[error("{0}")]
    Invalid(#[from] PathHintsValidationError),
    #[error("path hints changed (current revision {current_revision})")]
    Conflict { current_revision: u64 },
    #[error("path hints document exceeds {MAX_PATH_HINTS_BYTES} byte limit")]
    TooLarge,
    #[error("stored path hints document is unreadable")]
    StoredInvalid,
    #[error(transparent)]
    Writer(#[from] WriterFailure),
}

impl From<rusqlite::Error> for PathHintsError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Writer(error.into())
    }
}

#[derive(Clone)]
pub struct PathHintsClient {
    shared: Arc<Shared>,
    readers: SettingsClient,
    policy: AuthPolicy,
}

impl WriterOwner {
    #[cfg(feature = "desktop_rebuild")]
    pub fn path_hints(&self, policy: AuthPolicy) -> anyhow::Result<PathHintsClient> {
        crate::auth::validate_policy(policy)?;
        Ok(PathHintsClient {
            shared: self.client.shared.clone(),
            readers: self.client(),
            policy,
        })
    }
}

impl PathHintsClient {
    pub fn read(
        &self,
        credential: Credential,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<StoredPathHints, PathHintsError> {
        let policy = self.policy;
        self.readers
            .read("path_hints.read", cancelled, wait, move |tx| {
                let tenant = authorize(tx, &credential, policy)?.id().to_owned();
                Ok(read_row_opt(tx, &tenant)?.unwrap_or_else(StoredPathHints::shipped_default))
            })?
    }

    pub fn replace(
        &self,
        credential: Credential,
        hints: PathHints,
        expected_revision: Option<u64>,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<StoredPathHints, PathHintsError> {
        let json = validate_and_serialize(&hints)?;
        let policy = self.policy;
        self.shared
            .write("path_hints.replace", cancelled, wait, move |tx, _| {
                let tenant = authorize(tx, &credential, policy)?.id().to_owned();
                write_hints(tx, &tenant, hints, &json, expected_revision)
            })?
    }

    pub fn import_document(
        &self,
        credential: Credential,
        raw_text: &str,
        format: PathHintsDocumentFormat,
        expected_revision: Option<u64>,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<StoredPathHints, PathHintsError> {
        if raw_text.len() > MAX_PATH_HINTS_BYTES {
            return Err(PathHintsError::TooLarge);
        }
        let hints = parse_document(raw_text, format)?;
        self.replace(credential, hints, expected_revision, cancelled, wait)
    }

    pub fn reset_to_default(
        &self,
        credential: Credential,
        expected_revision: Option<u64>,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<StoredPathHints, PathHintsError> {
        let policy = self.policy;
        self.shared
            .write("path_hints.reset", cancelled, wait, move |tx, _| {
                let tenant = authorize(tx, &credential, policy)?.id().to_owned();
                verify_revision(tx, &tenant, expected_revision)?;
                tx.execute("DELETE FROM path_hints WHERE tenant_id = ?1", [tenant])?;
                Ok(StoredPathHints::shipped_default())
            })?
    }
}

pub(crate) fn validate_and_serialize(hints: &PathHints) -> Result<String, PathHintsError> {
    hints.validate()?;
    let json =
        serde_json::to_string(hints).map_err(|e| PathHintsValidationError::Parse(e.to_string()))?;
    if json.len() > MAX_PATH_HINTS_BYTES {
        return Err(PathHintsError::TooLarge);
    }
    Ok(json)
}

fn parse_document(
    raw_text: &str,
    format: PathHintsDocumentFormat,
) -> Result<PathHints, PathHintsValidationError> {
    let use_json = matches!(format, PathHintsDocumentFormat::Json)
        || (matches!(format, PathHintsDocumentFormat::Auto)
            && raw_text.trim_start().starts_with('{'));
    if use_json {
        let mut de = serde_json::Deserializer::from_str(raw_text);
        return serde_path_to_error::deserialize(&mut de)
            .map_err(|e| PathHintsValidationError::Parse(e.to_string()));
    }
    let value = crate::working_drafts::source_reads::parse_yaml_value(raw_text.as_bytes())
        .ok_or_else(|| PathHintsValidationError::Parse("invalid YAML document".to_owned()))?;
    if !value.is_object() {
        return Err(PathHintsValidationError::Parse(
            "path hints root must be an object".to_owned(),
        ));
    }
    serde_path_to_error::deserialize(value)
        .map_err(|e| PathHintsValidationError::Parse(e.to_string()))
}

fn parse_revision(rev: i64) -> Result<u64, PathHintsError> {
    u64::try_from(rev)
        .ok()
        .filter(|r| *r >= 1)
        .ok_or(PathHintsError::StoredInvalid)
}

fn verify_revision(
    tx: &Transaction<'_>,
    tenant: &str,
    expected: Option<u64>,
) -> Result<u64, PathHintsError> {
    let sql = "SELECT revision FROM path_hints WHERE tenant_id = ?1";
    let stored: Option<i64> = tx.query_row(sql, [tenant], |r| r.get(0)).optional()?;
    let current = stored.map_or(Ok(0), parse_revision)?;
    if let Some(exp) = expected
        && exp != current
    {
        return Err(PathHintsError::Conflict {
            current_revision: current,
        });
    }
    Ok(current)
}

fn write_hints(
    tx: &Transaction<'_>,
    tenant: &str,
    hints: PathHints,
    json: &str,
    expected: Option<u64>,
) -> Result<StoredPathHints, PathHintsError> {
    let next = verify_revision(tx, tenant, expected)?.saturating_add(1);
    let next_i64 = i64::try_from(next).map_err(|_| PathHintsError::StoredInvalid)?;
    let now: String = tx.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |r| {
        r.get(0)
    })?;
    let sql = "INSERT INTO path_hints (tenant_id, revision, rules_json, updated_at) VALUES (?1, ?2, ?3, ?4)
               ON CONFLICT(tenant_id) DO UPDATE SET revision = excluded.revision, rules_json = excluded.rules_json, updated_at = excluded.updated_at";
    tx.execute(sql, params![tenant, next_i64, json, now])?;
    Ok(StoredPathHints::row(next, Some(now), hints))
}

pub(crate) fn read_row_opt(
    tx: &Transaction<'_>,
    tenant: &str,
) -> Result<Option<StoredPathHints>, PathHintsError> {
    let sql = "SELECT revision, rules_json, updated_at FROM path_hints WHERE tenant_id = ?1";
    let row: Option<(i64, String, String)> = tx
        .query_row(sql, [tenant], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    let Some((rev, raw_json, updated_at)) = row else {
        return Ok(None);
    };
    let rev = parse_revision(rev)?;
    let hints: PathHints =
        serde_json::from_str(&raw_json).map_err(|_| PathHintsError::StoredInvalid)?;
    hints
        .validate()
        .map_err(|_| PathHintsError::StoredInvalid)?;
    Ok(Some(StoredPathHints::row(rev, Some(updated_at), hints)))
}

pub(crate) fn read_stored_rules_json(
    tx: &Transaction<'_>,
    tenant: &str,
) -> rusqlite::Result<Option<String>> {
    tx.query_row(
        "SELECT rules_json FROM path_hints WHERE tenant_id = ?1",
        [tenant],
        |row| row.get(0),
    )
    .optional()
}

#[cfg(test)]
mod tests;
