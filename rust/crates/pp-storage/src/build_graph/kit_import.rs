//! Atomic kit-bundle import transaction (`GRE-2081`, `GRE-425` slice 1).

use super::{BuildGraphClient, at_build_limit, manifest_options::duplicate_credential};
use crate::{
    WriterFailure, auth,
    catalog::{self, SourcePatch},
    manifest_options::KitManifest,
    manifest_text::DraftPart,
    plan_publication::{
        self, AuthenticatedPublicationContext, Outcome as PubOutcome, PublicationRequests,
        random_tokens,
    },
    read_model::{Credential, views::js_trim},
    required_units::{self, Outcome as ReconcileOutcome, ReconciliationCommand, model},
    working_drafts::{
        self, PreparedImportSnapshot,
        observation::{
            CommunitySlug, DraftReads, PreparationBudget, PreparationLimits, ReadFailure,
        },
        source_reads::{SourceFilesystemPolicy, SourceReads},
    },
    write::authorize,
};
use pp_domain::{
    PositiveId,
    build_identity::BuildName,
    features::{Feature, Toggles, resolve as resolve_features},
};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::HashSet,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

const MAX_SOURCE_REFS: usize = 1_000;
const MAX_IMPORT_RULES: usize = 10_000;
const MAX_LAYERS: usize = 1_024;
const MAX_PARTS: usize = 100_000;
const MAX_DESIRED_NAME_CHARS: usize = 4_000;
const MAX_ROLE_UTF16_LEN: usize = 200;
const MAX_QUANTITY_OVERRIDE: i64 = 10_000;
const PROFILE_NAME_DEDUP_ATTEMPTS: usize = 100;

/// Format identifier for persisted imported progress intent.
pub const PROGRESS_INTENT_FORMAT: &str = "kit-import-progress-intent-v1";

/// Setting key storing imported progress intent separately from physical Checkoff.
pub fn progress_intent_setting_key(profile_id: i64) -> String {
    format!("kit_import_progress_intent_{profile_id}")
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KitImportSourceRef {
    pub name: String,
    pub url: String,
    pub branch: String,
    pub tag: Option<String>,
    pub source_kind: String,
    pub source_type: String,
    pub role: String,
    pub category: String,
    pub import_rules: Vec<String>,
    pub manifest_community_slug: Option<String>,
    pub layer_type: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KitImportLayerProject {
    pub name: String,
    pub url: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KitImportLayer {
    pub layer_order: Option<i64>,
    pub layer_type: String,
    pub project: Option<KitImportLayerProject>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KitImportPart {
    pub match_key: String,
    pub relative_path: String,
    pub source_layer: Option<String>,
    pub included: Option<bool>,
    pub quantity_override: Option<Option<i64>>,
    pub role: Option<String>,
    pub filament_color_id: Option<String>,
    pub filament_custom_hex: Option<String>,
    pub spoolman_spool_id: Option<String>,
    pub print_units: Option<Vec<bool>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct KitImportRequest {
    pub desired_name: Option<String>,
    pub profile_name: Option<String>,
    pub order_number: Option<String>,
    pub source_refs: Vec<KitImportSourceRef>,
    pub layers: Vec<KitImportLayer>,
    pub kit_manifest: Option<KitManifest>,
    pub parts: Vec<KitImportPart>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KitUnmatchedSource {
    pub name: String,
    pub url: String,
    pub branch: String,
    pub tag: Option<String>,
    pub source_kind: String,
    pub role: String,
    pub category: String,
    pub import_rules: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manifest_community_slug: Option<String>,
    pub layer_type: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedPartProgressIntent {
    pub match_key: String,
    pub relative_path: String,
    pub source_layer: Option<String>,
    pub resolved_part_id: Option<i64>,
    pub printed_count: usize,
    pub print_units: Vec<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KitImportProgressIntent {
    pub format: String,
    pub applied_to_physical_checkoff: bool,
    pub parts: Vec<ImportedPartProgressIntent>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct KitImportResult {
    pub profile_id: i64,
    pub profile_name: String,
    pub parts_imported: usize,
    pub layers_imported: usize,
    pub published_revision_id: Option<i64>,
    pub accepted_plan_version: i64,
    pub warnings: Vec<String>,
    pub unmatched_sources: Vec<KitUnmatchedSource>,
    pub progress_intent: Option<KitImportProgressIntent>,
}

#[derive(Debug, thiserror::Error)]
pub enum KitImportError {
    #[error("The installation already has the maximum number of Builds")]
    BuildLimitReached,
    #[error("All candidate names for \"{desired}\" are already taken")]
    DuplicateNameExhausted { desired: String },
    #[error("Invalid profile name: {detail}")]
    InvalidProfileName { detail: String },
    #[error("Invalid kit manifest: {detail}")]
    InvalidKitManifest { detail: String },
    #[error("Invalid community manifest slug")]
    InvalidCommunityManifestSlug,
    #[error("Invalid kit bundle source ref: {detail}")]
    InvalidSourceRef { detail: String },
    #[error("Duplicate source attachment in kit layers: {source_name}")]
    DuplicateLayerSource { source_name: String },
    #[error("Invalid imported part: {detail}")]
    InvalidPart { detail: String },
    #[error("Kit bundle exceeds size or count limits: {detail}")]
    LimitExceeded { detail: String },
    #[error("Kit import preparation failed: {detail}")]
    ObservationFailed { detail: String },
    #[error(transparent)]
    Writer(#[from] WriterFailure),
}

impl From<rusqlite::Error> for KitImportError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Writer(e.into())
    }
}
fn obs_err(d: impl ToString) -> KitImportError {
    KitImportError::ObservationFailed {
        detail: d.to_string(),
    }
}
fn int_err(e: impl Into<anyhow::Error>) -> KitImportError {
    KitImportError::Writer(WriterFailure::Internal(e.into()))
}
fn non_empty(v: Option<&str>) -> Option<String> {
    v.map(js_trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

/// Parses a `kit_manifest` JSON value into a validated [`KitManifest`].
pub fn parse_kit_manifest(raw: &Value) -> Result<KitManifest, KitImportError> {
    let obj = raw
        .as_object()
        .ok_or_else(|| KitImportError::InvalidKitManifest {
            detail: "kit_manifest must be an object".into(),
        })?;
    let clean: Map<String, Value> = obj
        .iter()
        .filter(|(k, v)| !v.is_null() || matches!(k.as_str(), "name" | "base_source_id"))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let encoded = serde_json::to_string(&Value::Object(clean)).map_err(|e| {
        KitImportError::InvalidKitManifest {
            detail: e.to_string(),
        }
    })?;
    KitManifest::from_stored(&encoded).map_err(|d| KitImportError::InvalidKitManifest {
        detail: d.into_string(),
    })
}

impl BuildGraphClient {
    /// Atomically imports a pre-parsed kit bundle in one writer transaction.
    pub fn import_kit_bundle(
        &self,
        credential: Credential,
        request: KitImportRequest,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<KitImportResult, KitImportError> {
        let validated = validate_request(request)?;
        if cancelled.load(Ordering::Acquire) {
            return Err(KitImportError::Writer(WriterFailure::Cancelled));
        }
        let (policy, repos, limits) = (self.policy, self.repos.clone(), self.manifest_limits);
        let reads = self.manifest_reads.clone().unwrap_or_else(|| {
            let dir = self.repos.parent().unwrap_or(&self.repos);
            Arc::new(
                SourceReads::new(dir)
                    .with_filesystem_policy(SourceFilesystemPolicy::for_auth(&policy))
                    .with_readers(self.settings.clone()),
            )
        });
        let (cred, flag) = (
            duplicate_credential(&credential),
            Arc::new(AtomicBool::new(false)),
        );
        self.shared.write(
            "build_graph.import_kit_bundle",
            cancelled,
            wait,
            move |tx, _| {
                let tenant = authorize(tx, &cred, policy)?.id().to_owned();
                let pub_ctx = AuthenticatedPublicationContext::resolve(
                    tx,
                    duplicate_credential(&cred),
                    policy,
                )
                .map_err(WriterFailure::from)?;
                let (_, actor) =
                    auth::authority::queries::reconciliation_actor_ref(tx, &cred, policy)
                        .map_err(WriterFailure::from)?;
                import_in_tx(
                    &ImportTxCtx {
                        tx,
                        tenant: &tenant,
                        actor: &actor,
                        pub_ctx: &pub_ctx,
                        cred: &cred,
                        policy,
                        repos: &repos,
                        reads: reads.as_ref(),
                        limits,
                        cancelled: &flag,
                    },
                    &validated,
                )
            },
        )?
    }

    /// Reads persisted imported progress intent for `build` (`None` if none recorded).
    pub fn read_kit_import_progress_intent(
        &self,
        credential: Credential,
        build: PositiveId,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<Option<KitImportProgressIntent>, KitImportError> {
        let (policy, bid) = (
            self.policy,
            i64::try_from(build.get()).map_err(|_| obs_err("build id overflow"))?,
        );
        self.settings.read(
            "build_graph.kit_import_progress_intent",
            cancelled,
            wait,
            |tx| {
                let tenant = authorize(tx, &credential, policy)?.id().to_owned();
                if !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM build_profiles WHERE tenant_id=?1 AND id=?2)",
                    params![tenant, bid],
                    |r| r.get::<_, bool>(0),
                )? {
                    return Ok(None);
                }
                read_setting(tx, &tenant, &progress_intent_setting_key(bid))?
                    .map(|raw| serde_json::from_str(&raw).map_err(obs_err))
                    .transpose()
            },
        )?
    }
}

struct ValidatedInput {
    desired: String,
    order_no: Option<String>,
    req: KitImportRequest,
    counts: Vec<Option<usize>>,
}

fn validate_request(mut req: KitImportRequest) -> Result<ValidatedInput, KitImportError> {
    if req.source_refs.len() > MAX_SOURCE_REFS
        || req.layers.len() > MAX_LAYERS
        || req.parts.len() > MAX_PARTS
    {
        return Err(KitImportError::LimitExceeded {
            detail: "bundle exceeds item limit".into(),
        });
    }
    let raw = non_empty(req.desired_name.as_deref())
        .or_else(|| non_empty(req.profile_name.as_deref()))
        .unwrap_or_else(|| "Imported kit".into());
    if raw.chars().count() > MAX_DESIRED_NAME_CHARS {
        return Err(KitImportError::InvalidProfileName {
            detail: "profile name too long".into(),
        });
    }
    let desired = BuildName::parse(raw)
        .map_err(|d| KitImportError::InvalidProfileName { detail: d.into() })?
        .as_str()
        .to_owned();
    for sr in &req.source_refs {
        if sr.import_rules.len() > MAX_IMPORT_RULES {
            return Err(KitImportError::LimitExceeded {
                detail: "import_rules exceeds limit".into(),
            });
        }
        if let Some(slug) = non_empty(sr.manifest_community_slug.as_deref())
            && CommunitySlug::parse(&slug).is_none()
        {
            return Err(KitImportError::InvalidCommunityManifestSlug);
        }
    }
    let part_err = |d: &str| KitImportError::InvalidPart { detail: d.into() };
    let mut counts = Vec::with_capacity(req.parts.len());
    for p in &mut req.parts {
        p.match_key = js_trim(&p.match_key).to_owned();
        p.relative_path = non_empty(Some(&p.relative_path)).unwrap_or_else(|| p.match_key.clone());
        if p.match_key.is_empty() || p.relative_path.is_empty() {
            return Err(part_err("empty match_key/relative_path"));
        }
        if let Some(Some(q)) = p.quantity_override
            && !(1..=MAX_QUANTITY_OVERRIDE).contains(&q)
        {
            return Err(part_err("bad quantity_override"));
        }
        if let Some(r) = &p.role
            && (js_trim(r).is_empty() || r.encode_utf16().count() > MAX_ROLE_UTF16_LEN)
        {
            return Err(part_err("bad role"));
        }
        counts.push(match &p.print_units {
            Some(u) if u.len() > MAX_QUANTITY_OVERRIDE as usize => {
                return Err(part_err("print_units too long"));
            }
            Some(u) => Some(u.iter().take_while(|&&c| c).count()),
            None => None,
        });
    }
    let order_no = non_empty(req.order_number.as_deref());
    Ok(ValidatedInput {
        desired,
        order_no,
        req,
        counts,
    })
}

struct ImportTxCtx<'a> {
    tx: &'a Transaction<'a>,
    tenant: &'a str,
    actor: &'a str,
    pub_ctx: &'a AuthenticatedPublicationContext,
    cred: &'a Credential,
    policy: auth::AuthPolicy,
    repos: &'a Path,
    reads: &'a dyn DraftReads,
    limits: PreparationLimits,
    cancelled: &'a AtomicBool,
}

fn resolve_project_id(projects: &[(i64, String, String)], name: &str, url: &str) -> Option<i64> {
    let (name, url) = (js_trim(name), js_trim(url));
    projects
        .iter()
        .find(|p| !name.is_empty() && p.1 == name)
        .or_else(|| projects.iter().find(|p| !url.is_empty() && p.2 == url))
        .map(|p| p.0)
}

fn allocate_profile_name(
    tx: &Transaction<'_>,
    tenant: &str,
    desired: &str,
) -> Result<String, KitImportError> {
    for n in 0..PROFILE_NAME_DEDUP_ATTEMPTS {
        let cand = if n == 0 {
            desired.into()
        } else {
            format!("{desired} ({})", n + 1)
        };
        if !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM build_profiles WHERE tenant_id=?1 AND name=?2)",
            params![tenant, cand],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok(cand);
        }
    }
    Err(KitImportError::DuplicateNameExhausted {
        desired: desired.into(),
    })
}

fn apply_source_ref_match(
    tx: &Transaction<'_>,
    tenant: &str,
    pid: i64,
    sr: &KitImportSourceRef,
) -> Result<(), KitImportError> {
    if !sr.import_rules.is_empty() {
        catalog::save_import_rules(tx, tenant, pid, sr.import_rules.clone())
            .map_err(WriterFailure::from)?;
    }
    let patch = SourcePatch {
        branch: non_empty(Some(&sr.branch)),
        tag: non_empty(sr.tag.as_deref()).map(Some),
        source_kind: non_empty(Some(&sr.source_kind)),
        role: non_empty(Some(&sr.role)).filter(|r| r != "unassigned"),
        metadata: non_empty(Some(&sr.category))
            .filter(|c| c != "unassigned")
            .map(|c| Map::from_iter([("category".into(), json!(c))])),
        ..Default::default()
    };
    if patch.branch.is_some()
        || patch.tag.is_some()
        || patch.source_kind.is_some()
        || patch.role.is_some()
        || patch.metadata.is_some()
    {
        catalog::patch(tx, tenant, pid, patch).map_err(|e| match e.downcast_ref() {
            Some(catalog::CatalogFailure::Input(d)) => {
                KitImportError::InvalidSourceRef { detail: d.clone() }
            }
            _ => KitImportError::Writer(WriterFailure::from(e)),
        })?;
    }
    if let Some(slug) = non_empty(sr.manifest_community_slug.as_deref()) {
        tx.execute(
            "UPDATE projects SET manifest_community_slug=?1 WHERE tenant_id=?2 AND id=?3",
            params![slug, tenant, pid],
        )?;
    }
    Ok(())
}

fn map_anyhow_prep(e: anyhow::Error) -> KitImportError {
    match e.downcast_ref::<ReadFailure>() {
        Some(ReadFailure::Cancelled) => KitImportError::Writer(WriterFailure::Cancelled),
        Some(ReadFailure::LimitExceeded(_)) => KitImportError::LimitExceeded {
            detail: e.to_string(),
        },
        Some(_) => obs_err(e),
        None => KitImportError::Writer(WriterFailure::from(e)),
    }
}

fn import_in_tx(
    ctx: &ImportTxCtx<'_>,
    input: &ValidatedInput,
) -> Result<KitImportResult, KitImportError> {
    let req = &input.req;
    if at_build_limit(ctx.tx, ctx.tenant).map_err(WriterFailure::from)? {
        return Err(KitImportError::BuildLimitReached);
    }
    let profile_name = allocate_profile_name(ctx.tx, ctx.tenant, &input.desired)?;
    let now = auth::catalog_timestamp();
    ctx.tx.execute("INSERT INTO build_profiles(tenant_id,name,order_number,config_modified_at,last_used_at) VALUES(?1,?2,?3,?4,?4)", params![ctx.tenant, profile_name, input.order_no, now])?;
    let profile_id = ctx.tx.last_insert_rowid();

    let mut out = KitImportResult {
        profile_id,
        profile_name,
        parts_imported: 0,
        layers_imported: 0,
        published_revision_id: None,
        accepted_plan_version: 0,
        warnings: Vec::new(),
        unmatched_sources: Vec::new(),
        progress_intent: None,
    };

    let mut stmt = ctx
        .tx
        .prepare("SELECT id,name,url FROM projects WHERE tenant_id=?1 ORDER BY id")?;
    let projects: Vec<(i64, String, String)> = stmt
        .query_map([ctx.tenant], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    for sr in &req.source_refs {
        if let Some(pid) = resolve_project_id(&projects, &sr.name, &sr.url) {
            apply_source_ref_match(ctx.tx, ctx.tenant, pid, sr)?;
        } else {
            out.unmatched_sources.push(KitUnmatchedSource {
                name: sr.name.clone(),
                url: sr.url.clone(),
                branch: non_empty(Some(&sr.branch)).unwrap_or_else(|| "main".into()),
                tag: non_empty(sr.tag.as_deref()),
                source_kind: non_empty(Some(&sr.source_kind)).unwrap_or_else(|| "github".into()),
                role: non_empty(Some(&sr.role)).unwrap_or_else(|| "unassigned".into()),
                category: non_empty(Some(&sr.category)).unwrap_or_else(|| "unassigned".into()),
                import_rules: sr.import_rules.clone(),
                manifest_community_slug: non_empty(sr.manifest_community_slug.as_deref()),
                layer_type: non_empty(sr.layer_type.as_deref()).unwrap_or_else(|| "addon".into()),
            });
        }
    }
    if let Some(kit) = &req.kit_manifest {
        let mut buf = Vec::new();
        kit.write_json(&mut buf);
        upsert_setting(
            ctx.tx,
            ctx.tenant,
            &format!("kit_manifest_{profile_id}"),
            &String::from_utf8(buf).map_err(int_err)?,
        )?;
        super::mark_modified(ctx.tx, ctx.tenant, profile_id, &now).map_err(WriterFailure::from)?;
    }

    let mut attached = HashSet::new();
    for layer in &req.layers {
        let lt = non_empty(Some(&layer.layer_type)).unwrap_or_else(|| "addon".into());
        let order = layer.layer_order.unwrap_or(out.layers_imported as i64);
        let pid = match &layer.project {
            Some(pr) => {
                let Some(id) = resolve_project_id(&projects, &pr.name, &pr.url) else {
                    out.warnings.push(format!(
                        "Layer {lt}: no local repo \"{}\".",
                        non_empty(Some(&pr.name)).unwrap_or_else(|| js_trim(&pr.url).into())
                    ));
                    continue;
                };
                if !attached.insert(id) {
                    return Err(KitImportError::DuplicateLayerSource {
                        source_name: pr.name.clone(),
                    });
                }
                Some(id)
            }
            None => None,
        };
        ctx.tx.execute("INSERT INTO profile_layers(tenant_id,profile_id,layer_order,layer_type,project_id) VALUES(?1,?2,?3,?4,?5)", params![ctx.tenant, profile_id, order, lt, pid])?;
        out.layers_imported += 1;
    }

    if out.layers_imported > 0 {
        let plan_idx: Vec<usize> = req
            .parts
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                p.included.is_some() || p.quantity_override.is_some() || p.role.is_some()
            })
            .map(|(i, _)| i)
            .collect();
        let mut budget = PreparationBudget::new(ctx.cancelled, ctx.limits)
            .map_err(|e| map_anyhow_prep(e.into()))?;
        let prep = working_drafts::prepare_snapshot_in_tx(
            ctx.tx,
            ctx.tenant,
            profile_id,
            plan_idx.is_empty(),
            ctx.repos,
            ctx.reads,
            &mut budget,
        )
        .map_err(map_anyhow_prep)?;
        const PUB_FAIL: &str = "Accepted Plan publication failed; imported filament and progress intent were not applied.";
        if let Some(mut prepared) = prep {
            let plan_ok = if plan_idx.is_empty() {
                true
            } else if let Ok(res) = resolve_imported_parts(&prepared.parts, &req.parts, &plan_idx) {
                for &(si, di) in &res {
                    let (s, d) = (&req.parts[si], &mut prepared.parts[di]);
                    if let Some(inc) = s.included {
                        d["included"] = json!(inc);
                    }
                    if let Some(qo) = s.quantity_override {
                        d["quantityOverride"] = json!(qo);
                        d["quantityEffective"] =
                            qo.map_or_else(|| d["quantityInferred"].clone(), |q| json!(q));
                    }
                    if let Some(role) = &s.role {
                        d["roleOverride"] = json!(role);
                    }
                }
                true
            } else {
                out.warnings.push(PUB_FAIL.into());
                false
            };
            if plan_ok {
                let all_idx: Vec<usize> = (0..req.parts.len()).collect();
                let overlay = match resolve_imported_parts(&prepared.parts, &req.parts, &all_idx)
                    .and_then(|res| {
                        validate_and_overlay(
                            ctx,
                            profile_id,
                            &mut prepared.parts,
                            &req.parts,
                            &input.counts,
                            &res,
                        )
                        .map(|()| res)
                    }) {
                    Ok(res) => Some(res),
                    Err(reason) => {
                        let pfx = if plan_idx.is_empty() {
                            "Accepted Plan was published"
                        } else {
                            "Accepted Plan choices were applied"
                        };
                        out.warnings.push(format!("{pfx}, but imported filament and progress intent were not applied: {reason}."));
                        None
                    }
                };
                let (rev_id, ver, cnt) = publish_initial_kit_plan(ctx, profile_id, &prepared)?;
                out.published_revision_id = Some(rev_id);
                out.accepted_plan_version = ver;
                out.parts_imported = cnt;
                if let Some(res) = overlay {
                    let parts = persist_progress_intent(
                        ctx,
                        profile_id,
                        &prepared.parts,
                        &req.parts,
                        &input.counts,
                        &res,
                    )?;
                    out.progress_intent = parts;
                }
            }
        } else {
            out.warnings.push(PUB_FAIL.into());
        }
    }
    Ok(out)
}

fn upsert_setting(
    tx: &Transaction<'_>,
    tenant: &str,
    key: &str,
    value: &str,
) -> rusqlite::Result<()> {
    tx.execute("INSERT INTO app_settings(tenant_id,key,value) VALUES(?1,?2,?3) ON CONFLICT(tenant_id,key) DO UPDATE SET value=excluded.value", params![tenant, key, value]).map(|_| ())
}

fn read_setting(tx: &Transaction<'_>, tenant: &str, key: &str) -> rusqlite::Result<Option<String>> {
    tx.query_row(
        "SELECT value FROM app_settings WHERE tenant_id=?1 AND key=?2",
        params![tenant, key],
        |r| r.get(0),
    )
    .optional()
}

fn norm_path(v: &str) -> String {
    v.replace('\\', "/")
        .to_lowercase()
        .trim_matches('/')
        .to_owned()
}

fn resolve_imported_parts(
    targets: &[DraftPart],
    sources: &[KitImportPart],
    indices: &[usize],
) -> Result<Vec<(usize, usize)>, String> {
    let key_of = |t: &DraftPart| t["partKey"].as_str().unwrap_or_default().to_owned();
    let rel_of = |t: &DraftPart| norm_path(t["relativePath"].as_str().unwrap_or_default());
    let layer_of = |t: &DraftPart| t["sourceLayer"].as_str().unwrap_or_default().to_owned();
    let (mut claimed, mut resolved) = (HashSet::new(), Vec::with_capacity(indices.len()));
    for &si in indices {
        let s = &sources[si];
        let (path, layer, nk) = (
            norm_path(&s.relative_path),
            s.source_layer.as_deref().unwrap_or(""),
            norm_path(&s.match_key),
        );
        let km: Vec<usize> = (0..targets.len())
            .filter(|&i| key_of(&targets[i]) == s.match_key)
            .collect();
        let filt = |pred: &dyn Fn(&DraftPart) -> bool| -> Vec<usize> {
            let base = if km.is_empty() {
                (0..targets.len()).collect::<Vec<_>>()
            } else {
                km.clone()
            };
            base.into_iter().filter(|&i| pred(&targets[i])).collect()
        };
        let cands = [
            km.clone(),
            filt(&|t| layer_of(t) == layer && rel_of(t) == path),
            filt(&|t| rel_of(t) == path),
            filt(&|t| norm_path(&key_of(t)) == nk),
        ];
        let Some(&pos) = cands.iter().find(|m| m.len() == 1).and_then(|m| m.first()) else {
            let kind = if cands.iter().any(|m| m.len() > 1) {
                "ambiguous"
            } else {
                "missing"
            };
            return Err(format!("Imported Part target is {kind}: {}", s.match_key));
        };
        if !claimed.insert(pos) {
            return Err(format!(
                "Imported Part target is ambiguous: {}",
                s.match_key
            ));
        }
        resolved.push((si, pos));
    }
    Ok(resolved)
}

fn validate_and_overlay(
    ctx: &ImportTxCtx<'_>,
    profile_id: i64,
    targets: &mut [DraftPart],
    sources: &[KitImportPart],
    counts: &[Option<usize>],
    resolved: &[(usize, usize)],
) -> Result<(), String> {
    for &(si, di) in resolved {
        if let Some(cnt) = counts[si]
            && (cnt as i64) > targets[di]["quantityEffective"].as_i64().unwrap_or(1)
        {
            return Err(format!(
                "Printed count is invalid for {}",
                targets[di]["filename"]
                    .as_str()
                    .unwrap_or(&sources[si].match_key)
            ));
        }
    }
    let toggle = |k: &str| {
        read_setting(ctx.tx, ctx.tenant, k)
            .ok()
            .flatten()
            .map_or_else(
                || Some(Toggles::default()),
                |t| serde_json::from_str(&t).ok(),
            )
    };
    let spoolman = match (
        toggle("feature_toggles"),
        toggle(&format!("feature_toggles:plan:{profile_id}")),
    ) {
        (Some(u), Some(p)) => resolve_features(&u, Some(&p)).enabled(Feature::Spoolman),
        _ => false,
    };
    for &(si, di) in resolved {
        let (s, d) = (&sources[si], &mut targets[di]);
        let mut cid = s.filament_color_id.clone();
        let hex = cid
            .is_none()
            .then(|| s.filament_custom_hex.clone())
            .flatten();
        let mut sid = s.spoolman_spool_id.clone();
        if !spoolman {
            if cid
                .as_deref()
                .is_some_and(|i| js_trim(i).starts_with("spoolman:"))
            {
                cid = None;
            }
            sid = None;
        }
        d["filamentColorId"] = json!(cid);
        d["filamentCustomHex"] = json!(hex);
        d["spoolmanSpoolId"] = json!(sid);
    }
    Ok(())
}

fn publish_initial_kit_plan(
    ctx: &ImportTxCtx<'_>,
    profile_id: i64,
    prepared: &PreparedImportSnapshot,
) -> Result<(i64, i64, usize), KitImportError> {
    let digest = model::planning(
        &json!({ "baseRevisionId": Value::Null, "basePlanVersion": 0 }),
        &prepared.inputs,
        &prepared.parts,
    )
    .map_err(WriterFailure::from)?;
    let draft_row = working_drafts::insert_draft_in_tx(
        ctx.tx,
        ctx.tenant,
        ctx.actor,
        profile_id,
        &format!("kit-import-draft:{profile_id}"),
        prepared,
        &digest,
    )
    .map_err(WriterFailure::from)?;

    let build_id = PositiveId::new(u64::try_from(profile_id).map_err(|_| obs_err("bad build id"))?)
        .map_err(obs_err)?;
    let draft_id = PositiveId::new(u64::try_from(draft_row).map_err(|_| obs_err("bad draft id"))?)
        .map_err(obs_err)?;
    let rec_req =
        serde_json::from_value(json!({ "expected_snapshot_digest": digest, "decisions": [] }))
            .map_err(int_err)?;
    let rec_cmd = ReconciliationCommand::new(
        build_id,
        draft_id,
        rec_req,
        &format!("kit-import-reconcile:{profile_id}"),
        duplicate_credential(ctx.cred),
    )
    .map_err(WriterFailure::from)?;
    let mut check_cancel = || -> anyhow::Result<()> {
        if ctx.cancelled.load(Ordering::Acquire) {
            anyhow::bail!(WriterFailure::Cancelled);
        }
        Ok(())
    };
    let ReconcileOutcome::Ready { workspace } =
        required_units::reconcile::run(ctx.tx, &rec_cmd, ctx.policy, &mut check_cancel)
            .map_err(WriterFailure::from)?
    else {
        return Err(obs_err("Reconciliation not ready"));
    };

    let apply_req: pp_contracts::publication::ApplyRequest = serde_json::from_value(json!({
        "expected_snapshot_digest": workspace.draft.snapshot_digest,
        "expected_lifecycle_version": workspace.draft.lifecycle_version,
        "expected_base": { "revision_id": null, "plan_version": 0 },
    }))
    .map_err(int_err)?;
    let mut tokens = random_tokens();
    let outcome = plan_publication::publish_in_transaction(
        ctx.tx,
        ctx.pub_ctx,
        build_id,
        draft_id,
        PublicationRequests::new(&apply_req, &apply_req),
        &format!("kit-import-publish:{profile_id}"),
        &mut *tokens,
    )
    .map_err(WriterFailure::from)?;
    let (PubOutcome::Applied { receipt }
    | PubOutcome::Existing { receipt }
    | PubOutcome::AlreadyApplied { receipt }) = outcome
    else {
        return Err(obs_err(format!("publication refused: {outcome:?}")));
    };
    Ok((
        i64::try_from(receipt.revision_id().get()).map_err(int_err)?,
        i64::try_from(receipt.plan_version().get()).map_err(int_err)?,
        prepared.parts.len(),
    ))
}

fn persist_progress_intent(
    ctx: &ImportTxCtx<'_>,
    profile_id: i64,
    targets: &[DraftPart],
    sources: &[KitImportPart],
    counts: &[Option<usize>],
    resolved: &[(usize, usize)],
) -> Result<Option<KitImportProgressIntent>, KitImportError> {
    let mut parts = Vec::new();
    for &(si, di) in resolved {
        let Some(u) = &sources[si].print_units else {
            continue;
        };
        let t = &targets[di];
        let key = t["partKey"].as_str().unwrap_or_default().to_owned();
        let pid = ctx
            .tx
            .query_row(
                "SELECT id FROM parts WHERE tenant_id=?1 AND profile_id=?2 AND match_key=?3",
                params![ctx.tenant, profile_id, key],
                |r| r.get(0),
            )
            .optional()?;
        parts.push(ImportedPartProgressIntent {
            resolved_part_id: pid,
            match_key: key,
            relative_path: t["relativePath"].as_str().unwrap_or_default().to_owned(),
            source_layer: t["sourceLayer"].as_str().map(str::to_owned),
            printed_count: counts[si].unwrap_or(0),
            print_units: u.clone(),
        });
    }
    if parts.is_empty() {
        return Ok(None);
    }
    let intent = KitImportProgressIntent {
        format: PROGRESS_INTENT_FORMAT.into(),
        applied_to_physical_checkoff: false,
        parts,
    };
    let encoded = serde_json::to_string(&intent).map_err(int_err)?;
    upsert_setting(
        ctx.tx,
        ctx.tenant,
        &progress_intent_setting_key(profile_id),
        &encoded,
    )?;
    Ok(Some(intent))
}

#[cfg(test)]
mod tests;
