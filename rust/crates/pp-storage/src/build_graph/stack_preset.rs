//! Atomic stack-preset application (`GRE-2069`).
//!
//! Reads SQLite `kit_catalogs` (falling back to shipped default), observes
//! projected option groups outside the writer lock, refuses invalid/over-limit
//! `default_selections` before any write, and commits source ref updates, layer
//! changes, `kit_manifest_<id>`, `config_modified_at`, and `plan_decisions`.

use super::manifest_options::duplicate_credential;
use super::{BuildGraphClient, ProfileLayer, credential_tenant, wire};
use crate::kit_catalog::{
    AddonRule, BaseEntry, KitCatalog, KitCatalogError, SelectionValue, StackPreset, read_row_opt,
};
use crate::manifest_options::{
    KitManifest,
    observation::{self, CapturedManifestGraph},
};
use crate::read_model::{Credential, views::js_trim};
use crate::working_drafts::observation::{PreparationBudget, ReadFailure};
use crate::write::authorize;
use crate::{WriterFailure, auth, catalog};
use pp_domain::PositiveId;
use rusqlite::{OptionalExtension, Transaction, params};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppliedPresetDecision {
    pub action_type: Option<String>,
    pub params: Value,
    pub label: String,
    pub summary: String,
}

impl AppliedPresetDecision {
    pub fn from_action(action: &Value) -> Self {
        let params = action.get("params").filter(|v| !v.is_null()).cloned();
        Self {
            action_type: action["type"].as_str().map(str::to_owned),
            params: params.unwrap_or_else(|| json!({})),
            label: action["label"].as_str().unwrap_or_default().to_owned(),
            summary: action["summary"].as_str().unwrap_or_default().to_owned(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ApplyStackPresetRequest {
    pub build: PositiveId,
    pub preset_id: String,
    pub suggested_excludes: Vec<String>,
    pub decision: Option<AppliedPresetDecision>,
    pub expected_base: Option<Option<PositiveId>>,
}

impl ApplyStackPresetRequest {
    pub fn new(build: PositiveId, preset_id: impl Into<String>) -> Self {
        Self {
            build,
            preset_id: preset_id.into(),
            suggested_excludes: Vec::new(),
            decision: None,
            expected_base: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct BaseGitRef {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplyStackPresetOutcome {
    pub profile_id: i64,
    pub preset_id: String,
    pub missing_sources: Vec<String>,
    pub layers: Vec<ProfileLayer>,
    pub selections: BTreeMap<String, SelectionValue>,
    pub exclude: Option<Vec<String>>,
    pub base_source_name: String,
    pub tag: Option<String>,
    pub branch: Option<String>,
    pub needs_sync: bool,
}

impl ApplyStackPresetOutcome {
    pub fn to_decision_result_json(&self) -> Value {
        let layers: Vec<_> = self.layers.iter().cloned().map(wire::layer).collect();
        let mut out = json!({
            "profile_id": self.profile_id, "preset_id": self.preset_id,
            "missing_sources": self.missing_sources, "layers": layers,
            "selections": self.selections, "base_source_name": self.base_source_name,
            "source_name": self.base_source_name, "tag": self.tag,
            "branch": self.branch, "needs_sync": self.needs_sync,
        });
        if let Some(exclude) = &self.exclude {
            out["exclude"] = json!(exclude);
        }
        out
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StackPresetError {
    #[error("preset_id is required")]
    PresetIdRequired,
    #[error("Unknown stack preset: {preset_id}")]
    UnknownStackPreset { preset_id: String },
    #[error("Unknown catalog base: {base}")]
    UnknownCatalogBase { base: String },
    #[error("Profile not found")]
    MissingBuild,
    #[error("The Build's base Source changed; reload and try again")]
    BaseChanged,
    #[error("Sync {source_name} on Sources before applying this preset.")]
    BaseSourceMissing { source_name: String },
    #[error("Source \"{source_name}\" is already attached to this build")]
    DuplicateAttachment { source_name: String },
    #[error("{detail}")]
    InvalidPresetSelections { detail: String },
    #[error("Build inputs changed during manifest observation")]
    StaleObservation,
    #[error("Manifest source observation failed: {detail}")]
    ObservationFailed { detail: String },
    #[error("stored kit catalog is unreadable")]
    StoredCatalogInvalid,
    #[error(transparent)]
    Writer(#[from] WriterFailure),
}

impl From<rusqlite::Error> for StackPresetError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Writer(error.into())
    }
}
impl From<anyhow::Error> for StackPresetError {
    fn from(error: anyhow::Error) -> Self {
        Self::Writer(
            error
                .downcast::<WriterFailure>()
                .unwrap_or_else(WriterFailure::Internal),
        )
    }
}
impl From<KitCatalogError> for StackPresetError {
    fn from(error: KitCatalogError) -> Self {
        match error {
            KitCatalogError::StoredInvalid => Self::StoredCatalogInvalid,
            KitCatalogError::Writer(failure) => Self::Writer(failure),
            other => Self::Writer(other.into_writer_failure()),
        }
    }
}

fn compact(value: &str) -> String {
    value
        .to_lowercase()
        .chars()
        .filter(|c| (!c.is_whitespace() || *c == '\u{85}') && !matches!(c, '_' | '-' | '\u{feff}'))
        .collect()
}

/// Resolve a loosely-typed preset id onto a catalog key (id or label match).
pub fn resolve_stack_preset_id(raw: &str, catalog: &KitCatalog) -> Option<String> {
    let needle = js_trim(raw);
    if needle.is_empty() {
        return None;
    }
    if catalog.stack_presets.contains_key(needle) {
        return Some(needle.to_owned());
    }
    let want = compact(needle);
    if want.is_empty() {
        return None;
    }
    for (id, preset) in &catalog.stack_presets {
        let cid = compact(id.as_str());
        let label_match = preset.label.as_deref().is_some_and(|l| {
            let cl = compact(l);
            cl == want || cl.contains(&want)
        });
        if cid == want || label_match || want.contains(&cid) {
            return Some(id.as_str().to_owned());
        }
    }
    None
}

/// Read optional base git ref from a catalog stack preset (`base_tag` wins over `base_branch`).
pub fn stack_preset_base_ref(preset: &StackPreset) -> BaseGitRef {
    let trim = |s: &Option<String>| {
        s.as_deref()
            .map(js_trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    if let Some(tag) = trim(&preset.base_tag) {
        return BaseGitRef {
            tag: Some(tag),
            branch: None,
        };
    }
    if let Some(branch) = trim(&preset.base_branch) {
        return BaseGitRef {
            tag: None,
            branch: Some(branch),
        };
    }
    BaseGitRef::default()
}

type SourceSnap = (
    i64,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<i64>,
);

#[derive(Clone, Debug, PartialEq)]
struct Captured {
    tenant: String,
    catalog_rev: u64,
    catalog: KitCatalog,
    resolved_id: String,
    actual_graph: CapturedManifestGraph,
    base_source: SourceSnap,
    addon_sources: Vec<(String, Option<SourceSnap>)>,
    projected_graph: CapturedManifestGraph,
}

impl Captured {
    fn basis_matches(&self, other: &Self) -> bool {
        self.tenant == other.tenant
            && self.catalog_rev == other.catalog_rev
            && self.resolved_id == other.resolved_id
            && self.actual_graph == other.actual_graph
            && self.base_source == other.base_source
            && self.addon_sources == other.addon_sources
    }

    fn preset_and_base(&self) -> Result<(&StackPreset, &BaseEntry), StackPresetError> {
        let preset = self
            .catalog
            .stack_presets
            .get(self.resolved_id.as_str())
            .ok_or_else(|| StackPresetError::UnknownStackPreset {
                preset_id: self.resolved_id.clone(),
            })?;
        let base_def = self.catalog.bases.get(&preset.base).ok_or_else(|| {
            StackPresetError::UnknownCatalogBase {
                base: preset.base.to_string(),
            }
        })?;
        Ok((preset, base_def))
    }
}

enum CommitOutcome {
    Applied(Box<ApplyStackPresetOutcome>),
    Stale,
}

impl BuildGraphClient {
    /// Atomically apply a catalog stack preset to `request.build`.
    pub fn apply_stack_preset(
        &self,
        credential: Credential,
        request: ApplyStackPresetRequest,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<ApplyStackPresetOutcome, StackPresetError> {
        let build = request.build.get() as i64;
        let policy = self.policy;
        for attempt in 0..=1 {
            if cancelled.load(Ordering::Acquire) {
                return Err(StackPresetError::Writer(WriterFailure::Cancelled));
            }
            let captured = self.settings.read(
                "build_graph.apply_stack_preset.prepare",
                cancelled,
                wait,
                |tx| {
                    let tenant = credential_tenant(tx, &credential, policy)?;
                    capture_context(
                        tx,
                        &tenant,
                        build,
                        &request.preset_id,
                        request.expected_base,
                        cancelled,
                    )
                },
            )??;

            let (preset, _) = captured.preset_and_base()?;
            let mut budget =
                PreparationBudget::new(cancelled, self.manifest_limits).map_err(map_read_err)?;
            let (first, second) = self
                .observe_manifest_pair(&captured.projected_graph, &mut budget)
                .map_err(map_read_err)?;
            if first.stamps != second.stamps {
                if attempt == 0 {
                    continue;
                }
                return Err(StackPresetError::StaleObservation);
            }

            let mut selection_kit = KitManifest::default();
            selection_kit.set_catalog_selections(&preset.default_selections);
            let prefix = format!("stack_presets.{}.default_selections.", captured.resolved_id);
            if let Err(detail) = observation::validate_known_selections_at(
                &selection_kit,
                &first.builder.merged_option_groups,
                &prefix,
            ) {
                return Err(StackPresetError::InvalidPresetSelections {
                    detail: detail.into_string(),
                });
            }

            let (write_cred, write_req, expected) = (
                duplicate_credential(&credential),
                request.clone(),
                captured.clone(),
            );
            let write_cancel = AtomicBool::new(false);
            let outcome = self.shared.write(
                "build_graph.apply_stack_preset",
                cancelled,
                wait,
                move |tx, _| {
                    let tenant = authorize(tx, &write_cred, policy)?.id().to_owned();
                    let current = capture_context(
                        tx,
                        &tenant,
                        build,
                        &write_req.preset_id,
                        write_req.expected_base,
                        &write_cancel,
                    )?;
                    if !expected.basis_matches(&current) {
                        return Ok(CommitOutcome::Stale);
                    }
                    apply_in_tx(tx, &current, &write_req, &write_cancel)
                        .map(|r| CommitOutcome::Applied(Box::new(r)))
                },
            )??;
            match outcome {
                CommitOutcome::Applied(result) => return Ok(*result),
                CommitOutcome::Stale if attempt == 0 => continue,
                CommitOutcome::Stale => return Err(StackPresetError::StaleObservation),
            }
        }
        Err(StackPresetError::StaleObservation)
    }
}

fn map_read_err(failure: ReadFailure) -> StackPresetError {
    match failure {
        ReadFailure::Cancelled => StackPresetError::Writer(WriterFailure::Cancelled),
        other => StackPresetError::ObservationFailed {
            detail: other.to_string(),
        },
    }
}

fn capture_context(
    tx: &Transaction<'_>,
    tenant: &str,
    build: i64,
    raw_preset_id: &str,
    expected_base: Option<Option<PositiveId>>,
    cancelled: &AtomicBool,
) -> Result<Captured, StackPresetError> {
    let trimmed = js_trim(raw_preset_id);
    if trimmed.is_empty() {
        return Err(StackPresetError::PresetIdRequired);
    }
    let actual_graph =
        observation::capture(tx, tenant, build)?.ok_or(StackPresetError::MissingBuild)?;
    let (catalog_rev, catalog) = read_row_opt(tx, tenant)?.map_or_else(
        || (0, KitCatalog::shipped_default()),
        |r| (r.revision, r.catalog),
    );
    let resolved_id = resolve_stack_preset_id(trimmed, &catalog).ok_or_else(|| {
        StackPresetError::UnknownStackPreset {
            preset_id: trimmed.to_owned(),
        }
    })?;
    let preset = &catalog.stack_presets[resolved_id.as_str()];
    let base_def =
        catalog
            .bases
            .get(&preset.base)
            .ok_or_else(|| StackPresetError::UnknownCatalogBase {
                base: preset.base.to_string(),
            })?;
    let base_source = source_by_name(tx, tenant, &base_def.source_name)?.ok_or_else(|| {
        StackPresetError::BaseSourceMissing {
            source_name: base_def.source_name.clone(),
        }
    })?;
    let addon_sources = preset
        .addon_sources
        .iter()
        .map(|name| Ok((name.clone(), source_by_name(tx, tenant, name)?)))
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let current_layers = super::layers(tx, tenant, build, cancelled)?;
    if let Some(expected) = expected_base {
        let actual = current_layers
            .iter()
            .find(|l| l.layer_type == "base")
            .and_then(|l| l.project_id);
        if actual != expected.map(|id| id.get() as i64) {
            return Err(StackPresetError::BaseChanged);
        }
    }
    let projected = projected_sources(&current_layers, base_source.0, &addon_sources, &catalog);
    let projected_graph = observation::capture_projected(tx, tenant, build, &projected)?
        .ok_or(StackPresetError::MissingBuild)?;
    Ok(Captured {
        tenant: tenant.to_owned(),
        catalog_rev,
        catalog,
        resolved_id,
        actual_graph,
        base_source,
        addon_sources,
        projected_graph,
    })
}

fn source_by_name(
    tx: &Transaction<'_>,
    tenant: &str,
    name: &str,
) -> rusqlite::Result<Option<SourceSnap>> {
    tx.query_row(
        "SELECT id,branch,tag,local_path,imported_paths,manifest_community_slug,current_source_revision_id FROM projects WHERE tenant_id=?1 AND name=?2",
        params![tenant, name],
        |r| {
            Ok((
                r.get(0)?,
                r.get::<_, Option<String>>(1)?.unwrap_or_else(|| "main".into()),
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        },
    )
    .optional()
}

fn pick_one_names<'a>(catalog: &'a KitCatalog, source_name: &str) -> Option<BTreeSet<&'a str>> {
    let cat = catalog
        .addon_categories
        .values()
        .find(|c| c.sources.iter().any(|s| s.name == source_name))?;
    (cat.rule == AddonRule::PickOne).then(|| cat.sources.iter().map(|s| s.name.as_str()).collect())
}

fn projected_sources(
    current_layers: &[ProfileLayer],
    base_id: i64,
    addon_sources: &[(String, Option<SourceSnap>)],
    catalog: &KitCatalog,
) -> Vec<(i64, bool)> {
    let mut addons: Vec<(i64, String)> = current_layers
        .iter()
        .filter(|l| l.layer_type != "base")
        .filter_map(|l| Some((l.project_id?, l.project_name.clone().unwrap_or_default())))
        .collect();
    for (name, snap) in addon_sources {
        let Some(snap) = snap else { continue };
        if let Some(names) = pick_one_names(catalog, name) {
            let idx = addons.iter().position(|(_, n)| names.contains(n.as_str()));
            addons.retain(|(_, n)| !names.contains(n.as_str()));
            let next = (snap.0, name.clone());
            match idx {
                Some(i) => addons.insert(i, next),
                None => addons.push(next),
            }
        } else if !addons.iter().any(|(id, _)| *id == snap.0) {
            addons.push((snap.0, name.clone()));
        }
    }
    std::iter::once((base_id, true))
        .chain(addons.into_iter().map(|(id, _)| (id, false)))
        .collect()
}

fn apply_in_tx(
    tx: &Transaction<'_>,
    ctx: &Captured,
    request: &ApplyStackPresetRequest,
    cancelled: &AtomicBool,
) -> Result<ApplyStackPresetOutcome, StackPresetError> {
    let (tenant, build) = (&ctx.tenant, request.build.get() as i64);
    let (preset, base_def) = ctx.preset_and_base()?;
    let base_id = ctx.base_source.0;
    let existing_base: Option<i64> = tx
        .query_row(
            "SELECT id FROM profile_layers WHERE tenant_id=?1 AND profile_id=?2 AND layer_type='base' ORDER BY id LIMIT 1",
            params![tenant, build],
            |r| r.get(0),
        )
        .optional()?;
    check_not_dup(
        tx,
        tenant,
        build,
        base_id,
        existing_base,
        &base_def.source_name,
    )?;

    let needs_sync = update_base_ref(tx, tenant, &ctx.base_source, preset)?;
    match existing_base {
        Some(id) => tx.execute("UPDATE profile_layers SET project_id=?1,layer_order=0 WHERE tenant_id=?2 AND profile_id=?3 AND id=?4", params![base_id, tenant, build, id])?,
        None => tx.execute("INSERT INTO profile_layers(tenant_id,profile_id,layer_order,layer_type,project_id) VALUES(?1,?2,0,'base',?3)", params![tenant, build, base_id])?,
    };

    let missing_sources = apply_addon_layers(tx, ctx, build, cancelled)?;
    let selections = normalize_selections(&preset.default_selections);
    let mut kit = super::manifest_options::read_kit(tx, tenant, build)?;
    kit.set_catalog_selections(&selections);
    let exclude = kit.merge_excludes(&request.suggested_excludes);
    let mut encoded = Vec::new();
    kit.write_json(&mut encoded);
    let encoded = String::from_utf8(encoded).map_err(|e| WriterFailure::Internal(e.into()))?;
    tx.execute(
        "INSERT INTO app_settings(tenant_id,key,value) VALUES(?1,?2,?3) ON CONFLICT(tenant_id,key) DO UPDATE SET value=excluded.value",
        params![tenant, format!("kit_manifest_{build}"), encoded],
    )?;
    super::mark_modified(tx, tenant, build, &auth::catalog_timestamp())?;

    let base_row =
        catalog::get(tx, tenant, base_id)?.ok_or_else(|| StackPresetError::BaseSourceMissing {
            source_name: base_def.source_name.clone(),
        })?;
    let outcome = ApplyStackPresetOutcome {
        profile_id: build,
        preset_id: ctx.resolved_id.clone(),
        missing_sources,
        layers: super::layers(tx, tenant, build, cancelled)?,
        selections,
        exclude,
        base_source_name: base_def.source_name.clone(),
        tag: base_row.tag,
        branch: Some(base_row.branch),
        needs_sync,
    };
    if let Some(decision) = &request.decision {
        let pjson = if decision.params.is_null() {
            "{}".into()
        } else {
            decision.params.to_string()
        };
        tx.execute(
            "INSERT INTO plan_decisions(tenant_id,profile_id,created_at,actor,kind,action_type,params_json,label,summary,result_json) VALUES(?1,?2,?3,'assistant','applied_action',?4,?5,?6,?7,?8)",
            params![tenant, build, auth::catalog_timestamp(), decision.action_type.as_deref(), pjson, decision.label, decision.summary, outcome.to_decision_result_json().to_string()],
        )?;
    }
    Ok(outcome)
}

fn check_not_dup(
    tx: &Transaction<'_>,
    tenant: &str,
    build: i64,
    project_id: i64,
    except: Option<i64>,
    name: &str,
) -> Result<(), StackPresetError> {
    if super::duplicate_source(tx, tenant, build, project_id, except)? {
        return Err(StackPresetError::DuplicateAttachment {
            source_name: name.to_owned(),
        });
    }
    Ok(())
}

fn update_base_ref(
    tx: &Transaction<'_>,
    tenant: &str,
    base: &SourceSnap,
    preset: &StackPreset,
) -> Result<bool, StackPresetError> {
    let git_ref = stack_preset_base_ref(preset);
    let patch = if let Some(tag) = git_ref.tag.filter(|t| base.2.as_deref().unwrap_or("") != t) {
        catalog::SourcePatch {
            tag: Some(Some(tag)),
            ..Default::default()
        }
    } else if let Some(branch) = git_ref.branch.filter(|b| base.1 != *b) {
        catalog::SourcePatch {
            branch: Some(branch),
            tag: Some(None),
            ..Default::default()
        }
    } else {
        return Ok(false);
    };
    catalog::patch(tx, tenant, base.0, patch)?;
    Ok(true)
}

fn apply_addon_layers(
    tx: &Transaction<'_>,
    ctx: &Captured,
    build: i64,
    cancelled: &AtomicBool,
) -> Result<Vec<String>, StackPresetError> {
    let tenant = &ctx.tenant;
    let mut layers = super::layers(tx, tenant, build, cancelled)?;
    let mut missing = Vec::new();
    for (name, snap) in &ctx.addon_sources {
        let Some(snap) = snap else {
            missing.push(name.clone());
            continue;
        };
        let pid = snap.0;
        if let Some(names) = pick_one_names(&ctx.catalog, name) {
            let existing = layers
                .iter()
                .filter(|l| l.layer_type != "base")
                .find(|l| l.project_id == Some(pid))
                .or_else(|| {
                    layers
                        .iter()
                        .filter(|l| l.layer_type != "base")
                        .find(|l| l.project_name.as_deref().is_some_and(|n| names.contains(n)))
                })
                .cloned();
            let keeper_id = match existing {
                Some(ex) => {
                    if ex.project_id != Some(pid) {
                        check_not_dup(tx, tenant, build, pid, Some(ex.id), name)?;
                        tx.execute("UPDATE profile_layers SET project_id=?1 WHERE tenant_id=?2 AND profile_id=?3 AND id=?4", params![pid, tenant, build, ex.id])?;
                    }
                    ex.id
                }
                None => {
                    check_not_dup(tx, tenant, build, pid, None, name)?;
                    insert_addon(tx, tenant, build, pid)?
                }
            };
            for layer in layers.iter().filter(|l| {
                l.layer_type != "base"
                    && l.id != keeper_id
                    && l.project_name.as_deref().is_some_and(|n| names.contains(n))
            }) {
                tx.execute(
                    "DELETE FROM profile_layers WHERE tenant_id=?1 AND profile_id=?2 AND id=?3",
                    params![tenant, build, layer.id],
                )?;
            }
            layers = super::layers(tx, tenant, build, cancelled)?;
        } else if !layers
            .iter()
            .any(|l| l.layer_type != "base" && l.project_id == Some(pid))
        {
            check_not_dup(tx, tenant, build, pid, None, name)?;
            insert_addon(tx, tenant, build, pid)?;
            layers = super::layers(tx, tenant, build, cancelled)?;
        }
    }
    Ok(missing)
}

fn insert_addon(
    tx: &Transaction<'_>,
    tenant: &str,
    build: i64,
    project_id: i64,
) -> rusqlite::Result<i64> {
    let next: i64 = tx.query_row("SELECT coalesce(max(layer_order),-1)+1 FROM profile_layers WHERE tenant_id=?1 AND profile_id=?2", params![tenant, build], |r| r.get(0))?;
    tx.execute("INSERT INTO profile_layers(tenant_id,profile_id,layer_order,layer_type,project_id) VALUES(?1,?2,?3,'addon',?4)", params![tenant, build, next, project_id])?;
    Ok(tx.last_insert_rowid())
}

fn normalize_selections(
    selections: &BTreeMap<String, SelectionValue>,
) -> BTreeMap<String, SelectionValue> {
    selections
        .iter()
        .map(|(k, v)| {
            let norm = match v {
                SelectionValue::Single(s) => SelectionValue::Single(js_trim(s).to_owned()),
                SelectionValue::Multiple(vs) => {
                    SelectionValue::Multiple(vs.iter().map(|s| js_trim(s).to_owned()).collect())
                }
            };
            (k.clone(), norm)
        })
        .collect()
}

#[cfg(test)]
mod tests;
