//! Planning brief difference resolution and durable checklist operations
//! (GRE-2077 / GRE-477 slice A), behind MCP `propose_resolve_build_differences`
//! and `propose_add_build_checklist_items`.
//!
//! Both operations authorize the caller inside the transaction, validate
//! Build ownership in `build_profiles`, load and validate
//! `app_settings["build_planning.v1.<build>"]` through
//! `crate::read_model::planning`, and persist changes atomically with zero
//! disk writes.

use super::super::{
    BuildGraphClient, build_exists,
    create_with_brief::{BriefError, brief_key, save, store_changed_brief, stored_brief},
};
use super::{Request, log};
use crate::{
    WriterFailure, auth,
    read_model::{
        Credential,
        planning::{
            BuildChecklistItem, BuildPlanningBrief, ChecklistCategory, DifferenceGroupResolution,
            DifferenceResolution, PlanningSource, hydrate,
        },
        views::js_trim,
    },
    working_drafts::source_reads::{SourceFilesystemPolicy, SourceReads},
    write::authorize,
};
use pp_domain::PositiveId;
use rusqlite::Transaction;
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::atomic::AtomicBool,
    time::Duration,
};

pub const MAX_RATIONALE_CHARS: usize = 4_000;
pub const MAX_CUSTOM_RESOLUTION_CHARS: usize = 4_000;
pub const MAX_CHECKLIST_ITEMS_PER_REQUEST: usize = 50;
pub const MAX_TOTAL_CHECKLIST_ITEMS: usize = 200;
pub const MAX_CHECKLIST_ID_CHARS: usize = 128;
pub const MAX_CHECKLIST_TITLE_CHARS: usize = 240;
pub const MAX_CHECKLIST_DETAIL_CHARS: usize = 2_000;

/// One request to resolve a reviewed difference group on a Build planning brief.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolveDifferenceInput {
    pub group_id: String,
    pub resolution: DifferenceResolution,
    pub rationale: String,
    pub custom_resolution: Option<String>,
}

/// Result of resolving one difference group on a Build planning brief.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ResolvedDifferences {
    pub group_id: String,
    pub affected_entries: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum ResolveDifferencesError {
    #[error("Plan not found")]
    PlanNotFound,
    #[error("Build planning brief not found")]
    NoBrief,
    #[error("the stored planning brief is invalid")]
    BriefInvalid,
    #[error("group_id and rationale required")]
    GroupOrRationaleRequired,
    #[error("Valid resolution and rationale required")]
    InvalidResolutionOrRationale,
    #[error("custom_resolution required")]
    CustomResolutionRequired,
    #[error("Difference group not found")]
    DifferenceGroupNotFound(String),
    #[error("rationale or custom_resolution exceeds length limit")]
    InputTooLong,
    #[error(transparent)]
    Writer(#[from] WriterFailure),
}

/// One checklist item to append to a Build planning brief.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChecklistItemInput {
    pub id: Option<String>,
    pub title: String,
    pub detail: Option<String>,
    pub category: ChecklistCategory,
    pub required: bool,
    pub completed: bool,
}

/// Result of appending deduplicated durable checklist items to a brief.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AddedChecklistItems {
    pub added: Vec<BuildChecklistItem>,
    pub total: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum AddChecklistItemsError {
    #[error("Plan not found")]
    PlanNotFound,
    #[error("Build planning brief not found")]
    NoBrief,
    #[error("the stored planning brief is invalid")]
    BriefInvalid,
    #[error("items required")]
    ItemsRequired,
    #[error("Invalid checklist item")]
    InvalidItem,
    #[error("Checklist item title is required")]
    TitleRequired,
    #[error("Invalid checklist category")]
    InvalidCategory,
    #[error("Checklist item exceeds field length limit")]
    ItemFieldTooLong,
    #[error("Too many checklist items")]
    TooManyItems,
    #[error(transparent)]
    Writer(#[from] WriterFailure),
}

trait OwnedBriefErr: BriefError + From<WriterFailure> {
    fn plan_missing() -> Self;
}

macro_rules! brief_writer_error {
    ($err:ident) => {
        impl From<rusqlite::Error> for $err {
            fn from(error: rusqlite::Error) -> Self {
                Self::Writer(error.into())
            }
        }
        impl BriefError for $err {
            fn no_brief() -> Self {
                Self::NoBrief
            }
            fn invalid() -> Self {
                Self::BriefInvalid
            }
        }
        impl OwnedBriefErr for $err {
            fn plan_missing() -> Self {
                Self::PlanNotFound
            }
        }
    };
}

brief_writer_error!(ResolveDifferencesError);
brief_writer_error!(AddChecklistItemsError);

impl BuildGraphClient {
    fn read_op<T, E: From<WriterFailure>>(
        &self,
        op: &'static str,
        cred: Credential,
        wait: Duration,
        f: impl FnOnce(&Transaction<'_>, &str) -> Result<T, E>,
    ) -> Result<T, E> {
        let policy = self.policy;
        self.settings
            .read(op, &AtomicBool::new(false), wait, move |tx| {
                let tenant = authorize(tx, &cred, policy)?;
                f(tx, tenant.id())
            })?
    }

    fn write_op<T: Send + 'static, E: From<WriterFailure> + Send + 'static>(
        &self,
        op: &'static str,
        cred: Credential,
        cancelled: &AtomicBool,
        wait: Duration,
        f: impl FnOnce(&Transaction<'_>, &str) -> Result<T, E> + Send + 'static,
    ) -> Result<T, E> {
        let policy = self.policy;
        self.shared.write(op, cancelled, wait, move |tx, _| {
            let tenant = authorize(tx, &cred, policy)?;
            f(tx, tenant.id())
        })?
    }

    /// Proves the credential, checks Build ownership and brief presence, and
    /// validates `group_id` and `rationale` in a read transaction. Writes nothing.
    pub fn check_resolve_differences(
        &self,
        credential: Credential,
        build: PositiveId,
        group_id: &str,
        rationale: &str,
        wait: Duration,
    ) -> Result<(), ResolveDifferencesError> {
        self.read_op(
            "build_graph.check_resolve_differences",
            credential,
            wait,
            |tx, t| {
                owned_brief::<ResolveDifferencesError>(tx, t, build)?;
                if js_trim(group_id).is_empty() || js_trim(rationale).is_empty() {
                    return Err(ResolveDifferencesError::GroupOrRationaleRequired);
                }
                if js_trim(rationale).chars().count() > MAX_RATIONALE_CHARS {
                    return Err(ResolveDifferencesError::InputTooLong);
                }
                Ok(())
            },
        )
    }

    /// Resolves one reviewed difference group on `build`'s brief, clears
    /// `brief.draft_id`, and persists the updated brief in one transaction.
    pub fn resolve_differences(
        &self,
        credential: Credential,
        build: PositiveId,
        input: ResolveDifferenceInput,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<ResolvedDifferences, ResolveDifferencesError> {
        let (fs, repos) = (
            SourceFilesystemPolicy::for_auth(&self.policy),
            self.repos.clone(),
        );
        self.write_op(
            "build_graph.resolve_differences",
            credential,
            cancelled,
            wait,
            move |tx, t| resolve_differences_tx(tx, t, build, &repos, fs, input),
        )
    }

    /// Proves the credential, checks Build ownership and brief presence, and
    /// validates `items` in a read transaction. Writes nothing.
    pub fn check_add_checklist_items(
        &self,
        credential: Credential,
        build: PositiveId,
        items: &[ChecklistItemInput],
        wait: Duration,
    ) -> Result<(), AddChecklistItemsError> {
        self.read_op(
            "build_graph.check_add_checklist_items",
            credential,
            wait,
            |tx, t| {
                let brief = owned_brief::<AddChecklistItemsError>(tx, t, build)?;
                let validated = validate_checklist_items(items)?;
                let existing = brief.checklist_items.unwrap_or_default();
                let new_count = collect_new_items(&existing, validated).len();
                if existing.len() + new_count > MAX_TOTAL_CHECKLIST_ITEMS {
                    return Err(AddChecklistItemsError::TooManyItems);
                }
                Ok(())
            },
        )
    }

    /// Validates `items` and appends deduplicated durable checklist items into
    /// `build`'s brief in one transaction.
    pub fn add_checklist_items(
        &self,
        credential: Credential,
        build: PositiveId,
        items: Vec<ChecklistItemInput>,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<AddedChecklistItems, AddChecklistItemsError> {
        self.write_op(
            "build_graph.add_checklist_items",
            credential,
            cancelled,
            wait,
            move |tx, t| add_checklist_items_tx(tx, t, build, &items),
        )
    }
}

fn owned_brief<E: OwnedBriefErr>(
    tx: &Transaction<'_>,
    tenant: &str,
    build: PositiveId,
) -> Result<BuildPlanningBrief, E> {
    let Some(id) = i64::try_from(build.get()).ok() else {
        return Err(E::plan_missing());
    };
    if !build_exists(tx, tenant, id).map_err(WriterFailure::from)? {
        return Err(E::plan_missing());
    }
    stored_brief::<E>(tx, tenant, build)
}

fn trimmed_opt<E>(raw: Option<&str>, max: usize, too_long: E) -> Result<Option<String>, E> {
    let Some(trimmed) = raw.map(js_trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if trimmed.chars().count() > max {
        return Err(too_long);
    }
    Ok(Some(trimmed.to_owned()))
}

fn hydrate_brief_for_tx(
    tx: &Transaction<'_>,
    tenant: &str,
    brief: BuildPlanningBrief,
    repos: &Path,
    fs_policy: SourceFilesystemPolicy,
) -> Result<BuildPlanningBrief, ResolveDifferencesError> {
    let mut statement = tx.prepare(
        "SELECT id,name,local_path,last_synced_at,last_commit_sha FROM projects WHERE tenant_id=?1",
    )?;
    let rows = statement
        .query_map([tenant], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let reads = SourceReads::new(repos.parent().unwrap_or(repos)).with_filesystem_policy(fs_policy);
    let sources: HashMap<i64, PlanningSource> = rows
        .into_iter()
        .map(|(id, name, local_path, synced_at, sha)| {
            (
                id,
                PlanningSource::resolve(&reads, id, name, local_path.as_deref(), (synced_at, sha)),
            )
        })
        .collect();
    hydrate(brief, &sources).map_err(|e| ResolveDifferencesError::Writer(WriterFailure::from(e)))
}

fn resolve_differences_tx(
    tx: &Transaction<'_>,
    tenant: &str,
    build: PositiveId,
    repos: &Path,
    fs_policy: SourceFilesystemPolicy,
    input: ResolveDifferenceInput,
) -> Result<ResolvedDifferences, ResolveDifferencesError> {
    let stored = owned_brief::<ResolveDifferencesError>(tx, tenant, build)?;
    let mut brief = hydrate_brief_for_tx(tx, tenant, stored, repos, fs_policy)?;

    let group_id = js_trim(&input.group_id).to_owned();
    if group_id.is_empty()
        || !brief
            .differences
            .iter()
            .any(|item| item.group_id == group_id)
    {
        return Err(ResolveDifferencesError::DifferenceGroupNotFound(group_id));
    }
    let rationale = trimmed_opt(
        Some(&input.rationale),
        MAX_RATIONALE_CHARS,
        ResolveDifferencesError::InputTooLong,
    )?
    .ok_or(ResolveDifferencesError::InvalidResolutionOrRationale)?;
    let custom_resolution = trimmed_opt(
        input.custom_resolution.as_deref(),
        MAX_CUSTOM_RESOLUTION_CHARS,
        ResolveDifferencesError::InputTooLong,
    )?;
    if input.resolution == DifferenceResolution::Custom && custom_resolution.is_none() {
        return Err(ResolveDifferencesError::CustomResolutionRequired);
    }

    let affected_entries = brief
        .differences
        .iter()
        .filter(|item| item.group_id == group_id)
        .count();
    brief.resolutions.insert(
        group_id.clone(),
        DifferenceGroupResolution {
            resolution: input.resolution,
            rationale,
            custom_resolution,
            resolved_at: auth::catalog_timestamp(),
        },
    );
    store_changed_brief(tx, tenant, build, brief)?;
    Ok(ResolvedDifferences {
        group_id,
        affected_entries,
    })
}

fn default_checklist_id(title: &str, index: usize) -> String {
    let digest = hex::encode(Sha256::digest(format!("{title}\0{index}").as_bytes()));
    format!("check-{}", &digest[..16])
}

fn validate_checklist_items(
    items: &[ChecklistItemInput],
) -> Result<Vec<BuildChecklistItem>, AddChecklistItemsError> {
    if items.is_empty() {
        return Err(AddChecklistItemsError::ItemsRequired);
    }
    if items.len() > MAX_CHECKLIST_ITEMS_PER_REQUEST {
        return Err(AddChecklistItemsError::TooManyItems);
    }
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let trim_f = |s, m| trimmed_opt(s, m, AddChecklistItemsError::ItemFieldTooLong);
            let title = trim_f(Some(&item.title), MAX_CHECKLIST_TITLE_CHARS)?
                .ok_or(AddChecklistItemsError::TitleRequired)?;
            let detail = trim_f(item.detail.as_deref(), MAX_CHECKLIST_DETAIL_CHARS)?;
            let id = match &item.id {
                Some(raw) => trim_f(Some(raw), MAX_CHECKLIST_ID_CHARS)?
                    .ok_or(AddChecklistItemsError::InvalidItem)?,
                None => default_checklist_id(&title, index),
            };
            Ok(BuildChecklistItem {
                id,
                title,
                detail,
                category: item.category,
                required: item.required,
                completed: item.completed,
            })
        })
        .collect()
}

fn collect_new_items(
    existing: &[BuildChecklistItem],
    candidate: Vec<BuildChecklistItem>,
) -> Vec<BuildChecklistItem> {
    let mut seen: HashSet<String> = existing.iter().map(|i| i.id.clone()).collect();
    candidate
        .into_iter()
        .filter(|i| seen.insert(i.id.clone()))
        .collect()
}

fn add_checklist_items_tx(
    tx: &Transaction<'_>,
    tenant: &str,
    build: PositiveId,
    items: &[ChecklistItemInput],
) -> Result<AddedChecklistItems, AddChecklistItemsError> {
    let mut brief = owned_brief::<AddChecklistItemsError>(tx, tenant, build)?;
    let validated = validate_checklist_items(items)?;

    let mut existing = brief.checklist_items.unwrap_or_default();
    let added = collect_new_items(&existing, validated);
    if existing.len() + added.len() > MAX_TOTAL_CHECKLIST_ITEMS {
        return Err(AddChecklistItemsError::TooManyItems);
    }
    existing.extend(added.iter().cloned());
    let total = existing.len();
    brief.checklist_items = Some(existing);
    brief.updated_at = auth::catalog_timestamp();
    let text = brief.stored_text().map_err(WriterFailure::from)?;
    save(tx, tenant, &brief_key(build), &text)?;
    Ok(AddedChecklistItems { added, total })
}

fn positive_build_id(raw: i64) -> Option<PositiveId> {
    u64::try_from(raw)
        .ok()
        .and_then(|id| PositiveId::new(id).ok())
}

fn parse_checklist_inputs(raw_items: &[Value]) -> Result<Vec<ChecklistItemInput>, &'static str> {
    if raw_items.is_empty() {
        return Err("Build planning brief and items required");
    }
    let str_opt = |row: &serde_json::Map<String, Value>, k: &str| match row.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err("Invalid checklist item"),
    };
    let bool_or = |row: &serde_json::Map<String, Value>, k: &str, d: bool| match row.get(k) {
        None | Some(Value::Null) => Ok(d),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err("Invalid checklist item"),
    };
    raw_items
        .iter()
        .map(|value| {
            let row = value.as_object().ok_or("Invalid checklist item")?;
            let title = str_opt(row, "title")?.unwrap_or_default();
            let category = match row.get("category") {
                None | Some(Value::Null) => ChecklistCategory::Other,
                Some(Value::String(s)) => {
                    ChecklistCategory::from_wire(js_trim(s)).ok_or("Invalid checklist category")?
                }
                Some(_) => return Err("Invalid checklist category"),
            };
            Ok(ChecklistItemInput {
                id: str_opt(row, "id")?,
                title,
                detail: str_opt(row, "detail")?,
                category,
                required: bool_or(row, "required", true)?,
                completed: bool_or(row, "completed", false)?,
            })
        })
        .collect()
}

fn mcp_brief_check(tx: &Transaction<'_>, account: &str, request: &Request) -> Option<Value> {
    let ok = positive_build_id(request.build)
        .and_then(|b| stored_brief::<ResolveDifferencesError>(tx, account, b).ok())
        .is_some();
    (!ok).then(|| request.failure("Build planning brief not found"))
}

fn mcp_finish(
    tx: &Transaction<'_>,
    account: &str,
    request: &Request,
    result: Value,
) -> rusqlite::Result<Value> {
    log(tx, account, request.build, request.action.as_ref(), &result)?;
    Ok(json!({ "ok": true, "result": result }))
}

pub(super) fn mcp_resolve_differences(
    tx: &Transaction<'_>,
    account: &str,
    request: &Request,
    repos: &Path,
) -> Result<Value, super::McpError> {
    let str_param = |k: &str| request.params.get(k).and_then(Value::as_str);
    if !request.apply {
        if let Some(err) = mcp_brief_check(tx, account, request) {
            return Ok(err);
        }
        let (gid, rat) = (
            js_trim(str_param("group_id").unwrap_or_default()),
            js_trim(str_param("rationale").unwrap_or_default()),
        );
        if gid.is_empty() || rat.is_empty() {
            return Ok(request.failure("group_id and rationale required"));
        }
        if rat.chars().count() > MAX_RATIONALE_CHARS {
            return Ok(request.failure("rationale or custom_resolution exceeds length limit"));
        }
        return Ok(json!({}));
    }

    let Some(build) = positive_build_id(request.build) else {
        return Ok(request.failure("Plan not found"));
    };
    let Some(resolution) = str_param("resolution").and_then(DifferenceResolution::from_wire) else {
        return Ok(request.failure("Valid resolution and rationale required"));
    };
    let input = ResolveDifferenceInput {
        group_id: str_param("group_id").unwrap_or_default().to_owned(),
        resolution,
        rationale: str_param("rationale").unwrap_or_default().to_owned(),
        custom_resolution: str_param("custom_resolution").map(str::to_owned),
    };
    let fs_policy = request
        .filesystem_policy
        .unwrap_or(SourceFilesystemPolicy::Isolated);
    match resolve_differences_tx(tx, account, build, repos, fs_policy, input) {
        Ok(resolved) => {
            let value =
                serde_json::to_value(resolved).map_err(|e| WriterFailure::Internal(e.into()))?;
            Ok(mcp_finish(tx, account, request, value)?)
        }
        Err(ResolveDifferencesError::Writer(failure)) => Err(super::McpError::Writer(failure)),
        Err(error) => Ok(request.failure(&error.to_string())),
    }
}

pub(super) fn mcp_add_checklist_items(
    tx: &Transaction<'_>,
    account: &str,
    request: &Request,
) -> Result<Value, super::McpError> {
    let items = request.params.get("items").and_then(Value::as_array);
    if !request.apply {
        if let Some(err) = mcp_brief_check(tx, account, request) {
            return Ok(err);
        }
        if !items.is_some_and(|list| !list.is_empty()) {
            return Ok(request.failure("items required"));
        }
        return Ok(json!({}));
    }

    let Some(build) = positive_build_id(request.build) else {
        return Ok(request.failure("Plan not found"));
    };
    let Some(raw_items) = items else {
        return Ok(request.failure("Build planning brief and items required"));
    };
    let inputs = match parse_checklist_inputs(raw_items) {
        Ok(inputs) => inputs,
        Err(detail) => return Ok(request.failure(detail)),
    };
    match add_checklist_items_tx(tx, account, build, &inputs) {
        Ok(added) => {
            let value =
                serde_json::to_value(added).map_err(|e| WriterFailure::Internal(e.into()))?;
            Ok(mcp_finish(tx, account, request, value)?)
        }
        Err(AddChecklistItemsError::Writer(failure)) => Err(super::McpError::Writer(failure)),
        Err(error) => Ok(request.failure(&error.to_string())),
    }
}

#[cfg(test)]
mod tests;
