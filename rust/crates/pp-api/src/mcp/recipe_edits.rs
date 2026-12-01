//! Confirmation-gated Build recipe and planning edit MCP tools (`GRE-2085`, `GRE-477` slice B1).

use super::{
    ProductMcp,
    pending_actions::Decision,
    positive_id,
    source_mutations::{build_exec, catalog_refusal, fold_sep},
    write_result::{Code, Refusal, writer_failure},
};
use crate::loopback::PresentedCredential;
use pp_services::mcp_domain::{ProposedAction, ToolResult, interaction_graph::conflicts_for_stack};
use pp_storage::{
    auth::Secret,
    build_graph::{
        AppliedPresetDecision, ApplyStackPresetRequest, BuildCommand, BuildGraphClient,
        BuildOutcome, DecisionOutcome, PositiveId, ProfileLayer, StackPresetError,
        mcp::{
            Request as McpRequest, decision_fingerprint,
            planning_ops::MAX_CHECKLIST_ITEMS_PER_REQUEST,
        },
        resolve_stack_preset_id, stack_preset_base_ref, wire,
    },
    catalog::{
        Outcome as CatalogOutcome, Request as CatalogRequest, SourceCatalogClient, SourcePatch,
        SourceSummary,
    },
    kit_catalog::KitCatalog,
    pending_actions::StagedBy,
    read_model::views::js_trim,
};
use serde_json::{Map, Value, json};
use std::{collections::BTreeSet, sync::atomic::AtomicBool, time::Duration};

pub(super) const TOOLS: [&str; 5] = [
    "propose_resolve_build_differences",
    "propose_add_build_checklist_items",
    "apply_stack_preset",
    "set_base",
    "remove_layer",
];

const MAX_TEXT: usize = 512;
pub(super) const UNKNOWN_BUILD: &str =
    "The result of this action is unknown. Check the Build before proposing it again.";
const UNKNOWN_MIXED: &str =
    "The result is unknown. Check Sources and the Build before proposing again.";
const BASE_CHANGED_CONFIRM: &str = "The Build's base Source changed since this action was proposed. Reload the Build and propose again.";

pub(super) fn err_code(code: Code, msg: impl Into<String>) -> ToolResult {
    ToolResult::error(json!({ "error": msg.into(), "code": code.as_str() }))
}
pub(super) fn refusal_tool(r: Refusal) -> ToolResult {
    err_code(r.code, r.detail)
}
pub(super) fn confirm_err(code: Code, detail: impl Into<String>) -> Decision {
    Decision::confirmed(json!({ "ok": false, "code": code.as_str(), "detail": detail.into() }))
}
pub(super) fn to_decision(r: Refusal, unknown_msg: &str) -> Decision {
    if r.code == Code::OutcomeUnknown {
        Decision::unknown(unknown_msg)
    } else {
        Decision::confirmed(r.confirmation())
    }
}

pub(super) fn plan_ids(args: &Value, msg: &'static str) -> Result<(PositiveId, i64), ToolResult> {
    let Some(plan) = positive_id(args, "plan_id") else {
        return Err(err_code(Code::InvalidInput, msg));
    };
    let Ok(plan_id) = i64::try_from(plan.get()) else {
        return Err(err_code(Code::InvalidInput, msg));
    };
    Ok((plan, plan_id))
}

pub(super) fn describe(catalog: &mut Value) {
    let Some(tools) = catalog["tools"].as_array_mut() else {
        return;
    };
    if let Some(tool) = tools.iter_mut().find(|t| t["name"] == "set_base") {
        tool["inputSchema"]["properties"]["expected_base_project_id"] = json!({
            "type": ["integer", "null"],
            "minimum": 1,
            "maximum": 9_007_199_254_740_991u64,
            "description": "Optional base Source id expected by caller (null for none); defaults to current base when proposed."
        });
    }
}

pub(super) fn current_base_project_id(layers: &[ProfileLayer]) -> Option<PositiveId> {
    layers
        .iter()
        .find(|l| l.layer_type == "base")
        .and_then(|l| l.project_id)
        .and_then(|id| u64::try_from(id).ok())
        .and_then(|id| PositiveId::new(id).ok())
}

pub(super) fn parse_expected_base(raw: Option<&Value>) -> Result<Option<PositiveId>, &'static str> {
    const MAX_SAFE: f64 = 9_007_199_254_740_991.0;
    let id = match raw {
        None | Some(Value::Null) => return Ok(None),
        Some(v) => v.as_u64().or_else(|| {
            let f = v.as_f64()?;
            (f.fract() == 0.0 && (1.0..=MAX_SAFE).contains(&f)).then_some(f as u64)
        }),
    };
    id.and_then(|id| PositiveId::new(id).ok())
        .map(Some)
        .ok_or("expected_base_project_id must be null or a positive integer")
}

pub(super) fn opt_str(raw: Option<&Value>, type_err: &str) -> Result<Option<String>, String> {
    match raw {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            if s.len() > MAX_TEXT || s.chars().any(char::is_control) {
                return Err(format!(
                    "Text field exceeds {MAX_TEXT} bytes or has control chars."
                ));
            }
            let t = js_trim(s);
            Ok((!t.is_empty()).then(|| t.to_owned()))
        }
        Some(_) => Err(type_err.into()),
    }
}

fn is_synced(s: &SourceSummary) -> bool {
    s.local_path.as_deref().is_some_and(|v| !v.is_empty())
        && s.last_synced_at.as_deref().is_some_and(|v| !v.is_empty())
}

fn find_source<'a>(sources: &'a [SourceSummary], needle: &str) -> Option<&'a SourceSummary> {
    let t = js_trim(needle);
    if t.is_empty() {
        return None;
    }
    let (low, cmp, norm) = (t.to_lowercase(), fold_sep(t, false), fold_sep(t, true));
    sources
        .iter()
        .find(|s| s.name == t)
        .or_else(|| sources.iter().find(|s| s.name.to_lowercase() == low))
        .or_else(|| sources.iter().find(|s| fold_sep(&s.name, false) == cmp))
        .or_else(|| {
            sources
                .iter()
                .filter(|s| {
                    let sn = fold_sep(&s.name, true);
                    !sn.is_empty() && (norm.contains(&sn) || sn.contains(&norm))
                })
                .max_by_key(|s| s.name.len())
        })
}

fn sync_follow_up(plan_id: i64, project_ids: Vec<i64>, source_name: &str) -> Value {
    let ids: Vec<i64> = project_ids
        .into_iter()
        .filter(|id| *id > 0)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut params = Map::new();
    if !ids.is_empty() {
        params.insert("project_ids".into(), json!(ids));
    }
    if !source_name.is_empty() {
        params.insert("source_name".into(), json!(source_name));
    }
    let msg = format!("Sync {source_name}. Review plan #{plan_id} before rebuilding its parts.");
    ProposedAction::new(
        "start_sync",
        plan_id,
        format!("Sync {source_name}"),
        &msg,
        params,
    )
    .to_json()
}

pub(super) fn action_plan(action: &ProposedAction) -> Result<PositiveId, Decision> {
    u64::try_from(action.plan_id)
        .ok()
        .and_then(|id| PositiveId::new(id).ok())
        .ok_or_else(|| confirm_err(Code::PlanNotFound, "Plan not found"))
}

pub(super) fn log_decision(
    builds: &BuildGraphClient,
    p: &PresentedCredential,
    build: PositiveId,
    action: &ProposedAction,
    result: &Value,
    wait: Duration,
) {
    let body = json!({
        "kind": "applied_action",
        "actor": "assistant",
        "action_type": action.action_type,
        "params": action.params,
        "label": action.label,
        "summary": action.summary,
        "result": result,
    });
    let cmd = BuildCommand::AppendDecision {
        build,
        body: body.to_string().into_bytes(),
    };
    if !matches!(
        build_exec(builds, p, cmd, wait),
        Ok(BuildOutcome::Decision(DecisionOutcome::Created(_)))
    ) {
        log::warn!("MCP action {} applied; decision log failed", action.id);
    }
}

fn stack_preset_refusal(err: &StackPresetError) -> Decision {
    use StackPresetError::*;
    match err {
        Writer(f) => to_decision(writer_failure(f), UNKNOWN_BUILD),
        MissingBuild => confirm_err(Code::PlanNotFound, "Plan not found"),
        BaseChanged => confirm_err(Code::BaseChanged, BASE_CHANGED_CONFIRM),
        PresetIdRequired
        | UnknownStackPreset { .. }
        | UnknownCatalogBase { .. }
        | InvalidPresetSelections { .. } => confirm_err(Code::InvalidInput, err.to_string()),
        BaseSourceMissing { .. } => confirm_err(Code::SourceNotSynced, err.to_string()),
        DuplicateAttachment { .. } => confirm_err(Code::LayerConflict, err.to_string()),
        StaleObservation => confirm_err(Code::InputsChanged, err.to_string()),
        ObservationFailed { .. } => {
            confirm_err(Code::Unavailable, "Manifest source observation failed")
        }
        StoredCatalogInvalid => confirm_err(Code::Internal, "Stored kit catalog is unreadable"),
    }
}

struct SetBaseOp<'a> {
    builds: &'a BuildGraphClient,
    cat: &'a SourceCatalogClient,
    p: &'a PresentedCredential,
    build: PositiveId,
    action: &'a ProposedAction,
    source_name: &'a str,
    tag: Option<String>,
    branch: Option<String>,
    expected_base: Option<PositiveId>,
    wait: Duration,
}

fn apply_set_base_sync(op: SetBaseOp<'_>) -> Decision {
    let SetBaseOp {
        builds,
        cat,
        p,
        build,
        action,
        source_name,
        tag,
        branch,
        expected_base,
        wait,
    } = op;
    match build_exec(builds, p, BuildCommand::ListLayers { build }, wait) {
        Ok(BuildOutcome::Layers { layers, .. }) => {
            if current_base_project_id(&layers) != expected_base {
                return confirm_err(Code::BaseChanged, BASE_CHANGED_CONFIRM);
            }
        }
        Ok(BuildOutcome::MissingBuild) => return confirm_err(Code::PlanNotFound, "Plan not found"),
        Ok(_) => return confirm_err(Code::Internal, "Unexpected build storage response."),
        Err(r) => return Decision::confirmed(r.confirmation()),
    }
    let sources = match cat.execute(CatalogRequest::List {}) {
        Ok(CatalogOutcome::Sources(rows)) => rows,
        Ok(_) => return confirm_err(Code::Internal, "Unexpected catalog outcome."),
        Err(e) => return Decision::confirmed(catalog_refusal(e).confirmation()),
    };
    let Some(source) = find_source(&sources, source_name).cloned() else {
        return confirm_err(
            Code::SourceNotFound,
            format!("Source not found: {source_name}"),
        );
    };
    let ref_changed = tag.is_some() || branch.is_some();
    if !is_synced(&source) {
        let refreshed = if ref_changed {
            let patch = SourcePatch {
                branch,
                tag: tag.map(Some),
                ..Default::default()
            };
            match cat.execute(CatalogRequest::UpdateCatalogSource {
                id: source.id,
                patch,
            }) {
                Ok(CatalogOutcome::Source(Some(u))) => *u,
                Ok(CatalogOutcome::Source(None)) => {
                    return confirm_err(
                        Code::SourceNotFound,
                        format!("Source not found: {source_name}"),
                    );
                }
                Ok(_) => return confirm_err(Code::Internal, "Unexpected catalog outcome."),
                Err(e) => return to_decision(catalog_refusal(e), UNKNOWN_MIXED),
            }
        } else {
            source
        };
        let detail = if ref_changed {
            let r = refreshed
                .tag
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(&refreshed.branch);
            format!(
                "Source ref updated but “{source_name}” is not synced yet. Sync it (tag {r}), then Apply set_base again or set base manually."
            )
        } else {
            format!("Source is not synced: {source_name}")
        };
        return confirm_err(Code::SourceNotSynced, detail);
    }
    let Some(source_id) = u64::try_from(source.id)
        .ok()
        .and_then(|id| PositiveId::new(id).ok())
    else {
        return confirm_err(Code::InvalidInput, "Source id is invalid");
    };
    let cmd = BuildCommand::SetBase {
        build,
        source: source_id,
        expected_base,
    };
    let layers = match build_exec(builds, p, cmd, wait) {
        Ok(BuildOutcome::Layers { layers, .. }) => layers,
        Ok(BuildOutcome::MissingBuild) => return confirm_err(Code::PlanNotFound, "Plan not found"),
        Ok(BuildOutcome::MissingSource) => {
            return confirm_err(
                Code::SourceNotFound,
                format!("Source not found: {source_name}"),
            );
        }
        Ok(BuildOutcome::BaseChanged) => {
            return confirm_err(Code::BaseChanged, BASE_CHANGED_CONFIRM);
        }
        Ok(BuildOutcome::DuplicateAttachment { source_name }) => {
            return confirm_err(
                Code::LayerConflict,
                format!("Source \"{source_name}\" is already attached to this build"),
            );
        }
        Ok(_) => return confirm_err(Code::Internal, "Unexpected build storage response."),
        Err(r) => return to_decision(r, UNKNOWN_MIXED),
    };
    let refreshed = if ref_changed {
        let patch = SourcePatch {
            branch,
            tag: tag.map(Some),
            ..Default::default()
        };
        match cat.execute(CatalogRequest::UpdateCatalogSource {
            id: source.id,
            patch,
        }) {
            Ok(CatalogOutcome::Source(Some(u))) => *u,
            Ok(CatalogOutcome::Source(None)) => {
                return confirm_err(
                    Code::SourceNotFound,
                    format!("Source not found: {source_name}"),
                );
            }
            Ok(_) => return confirm_err(Code::Internal, "Unexpected catalog outcome."),
            Err(e) => return to_decision(catalog_refusal(e), UNKNOWN_MIXED),
        }
    } else {
        source
    };
    let wire_layers: Vec<_> = layers.into_iter().map(wire::layer).collect();
    let mut result = json!({
        "layers": wire_layers, "needs_sync": ref_changed,
        "source_name": refreshed.name, "tag": refreshed.tag, "branch": refreshed.branch,
    });
    if ref_changed {
        result["follow_up_action"] =
            sync_follow_up(action.plan_id, vec![refreshed.id], &refreshed.name);
    }
    log_decision(builds, p, build, action, &result, wait);
    Decision::confirmed(json!({ "ok": true, "result": result }))
}

impl ProductMcp {
    pub(super) async fn recipe_edit_tool(
        &self,
        name: &str,
        args: &Value,
        presented: PresentedCredential,
        staged_by: StagedBy,
    ) -> ToolResult {
        match name {
            "propose_resolve_build_differences" | "propose_add_build_checklist_items" => {
                self.propose_planning_mcp(name, args, presented, staged_by)
                    .await
            }
            "apply_stack_preset" => {
                self.propose_apply_stack_preset(args, presented, staged_by)
                    .await
            }
            "set_base" => self.propose_set_base(args, presented, staged_by).await,
            "remove_layer" => self.propose_remove_layer(args, presented, staged_by).await,
            _ => err_code(Code::InvalidInput, "Unknown recipe edit tool."),
        }
    }

    pub(super) async fn confirm_recipe_edit(
        &self,
        action: ProposedAction,
        presented: PresentedCredential,
    ) -> Decision {
        match action.action_type.as_str() {
            "propose_resolve_build_differences" | "propose_add_build_checklist_items" => {
                self.confirm_mcp_planning(action, presented).await
            }
            "apply_stack_preset" => self.confirm_apply_stack_preset(action, presented).await,
            "set_base" => self.confirm_set_base(action, presented).await,
            "remove_layer" => self.confirm_remove_layer(action, presented).await,
            _ => confirm_err(Code::InvalidInput, "Unknown recipe edit proposal."),
        }
    }

    pub(super) async fn exec_build(
        &self,
        p: &PresentedCredential,
        cmd: BuildCommand,
    ) -> Result<BuildOutcome, Refusal> {
        let (builds, p, wait) = (self.reads.builds.clone(), p.clone(), self.reads.wait);
        tokio::task::spawn_blocking(move || build_exec(&builds, &p, cmd, wait))
            .await
            .map_err(|_| Refusal::new(Code::Unavailable, "Build storage is unavailable."))?
    }

    pub(super) async fn ensure_plan_owned(
        &self,
        p: &PresentedCredential,
        build: PositiveId,
    ) -> Result<(), ToolResult> {
        match self.exec_build(p, BuildCommand::Read { build }).await {
            Ok(BuildOutcome::Read { .. }) => Ok(()),
            Ok(BuildOutcome::MissingBuild) => Err(err_code(Code::PlanNotFound, "Plan not found")),
            Ok(_) => Err(err_code(
                Code::Internal,
                "Unexpected build storage response.",
            )),
            Err(r) => Err(refusal_tool(r)),
        }
    }

    pub(super) async fn stage_checked(
        &self,
        p: PresentedCredential,
        by: StagedBy,
        plan: PositiveId,
        action: ProposedAction,
        extras: Option<Map<String, Value>>,
    ) -> ToolResult {
        let (builds, cred, act, params_val, wait) = (
            self.reads.builds.clone(),
            p.clone().into_credential(),
            action.action_type.clone(),
            Value::Object(action.params.clone()),
            self.reads.wait,
        );
        let dismissed = match tokio::task::spawn_blocking(move || {
            builds.is_dismissed_fingerprint(cred, plan, &act, &params_val, wait)
        })
        .await
        {
            Ok(Ok(d)) => d,
            Ok(Err(f)) => return refusal_tool(writer_failure(&f)),
            Err(_) => return err_code(Code::Unavailable, "Build decisions check failed."),
        };
        if dismissed {
            let params_val = Value::Object(action.params);
            return ToolResult::error(json!({
                "error": "user_dismissed",
                "detail": "User dismissed this action fingerprint on this plan. Ask before re-proposing the same change.",
                "fingerprint": decision_fingerprint(Some(&action.action_type), &params_val),
                "action_type": action.action_type,
            }));
        }
        let text = action.proposed_content();
        let body = if let Some(extras) = extras
            && let Ok(mut parsed) = serde_json::from_str::<Value>(&text)
            && let Some(obj) = parsed.as_object_mut()
        {
            obj.extend(extras);
            parsed.to_string()
        } else {
            text
        };
        self.stage_proposal(action, p, by, ToolResult::ok(body))
            .await
    }

    async fn propose_planning_mcp(
        &self,
        tool: &str,
        args: &Value,
        presented: PresentedCredential,
        staged_by: StagedBy,
    ) -> ToolResult {
        let (_, plan_id) = match plan_ids(args, "plan_id required") {
            Ok(ids) => ids,
            Err(e) => return e,
        };
        let req = McpRequest::new(plan_id, tool.to_owned(), args.clone(), None);
        match self.exec_build(&presented, BuildCommand::Mcp(req)).await {
            Ok(BuildOutcome::Mcp(v)) if v.get("error").is_some() => return ToolResult::error(v),
            Ok(BuildOutcome::Mcp(_)) => {}
            Ok(_) => return err_code(Code::Internal, "Unexpected build planning response."),
            Err(r) => return refusal_tool(r),
        }
        let action = if tool == "propose_add_build_checklist_items" {
            let items = args.get("items").cloned().unwrap_or_else(|| json!([]));
            if items
                .as_array()
                .is_some_and(|l| l.len() > MAX_CHECKLIST_ITEMS_PER_REQUEST)
            {
                return err_code(
                    Code::InvalidInput,
                    format!("Too many checklist items (max {MAX_CHECKLIST_ITEMS_PER_REQUEST})"),
                );
            }
            let params =
                Map::from_iter([("plan_id".into(), json!(plan_id)), ("items".into(), items)]);
            ProposedAction::new(
                tool,
                plan_id,
                "add Build checklist items".into(),
                "Persist the reviewed pre-print checklist.",
                params,
            )
        } else {
            ProposedAction::new(
                tool,
                plan_id,
                "resolve build differences".into(),
                "Apply the confirmed Build planning change.",
                args.as_object().cloned().unwrap_or_default(),
            )
        };
        let body = action.proposed_content();
        self.stage_proposal(action, presented, staged_by, ToolResult::ok(body))
            .await
    }

    async fn confirm_mcp_planning(
        &self,
        action: ProposedAction,
        presented: PresentedCredential,
    ) -> Decision {
        let req = McpRequest::new(
            action.plan_id,
            action.action_type.clone(),
            Value::Object(action.params.clone()),
            Some(action.to_json()),
        );
        match self.exec_build(&presented, BuildCommand::Mcp(req)).await {
            Ok(BuildOutcome::Mcp(val)) => Decision::confirmed(val),
            Ok(_) => confirm_err(Code::Internal, "Unexpected build planning response."),
            Err(r) => to_decision(r, UNKNOWN_BUILD),
        }
    }

    async fn propose_apply_stack_preset(
        &self,
        args: &Value,
        presented: PresentedCredential,
        staged_by: StagedBy,
    ) -> ToolResult {
        let (plan, plan_id) = match plan_ids(args, "plan_id and preset_id required") {
            Ok(ids) => ids,
            Err(e) => return e,
        };
        let raw_preset = match opt_str(args.get("preset_id"), "plan_id and preset_id required") {
            Ok(Some(v)) => v,
            Ok(None) => return err_code(Code::InvalidInput, "plan_id and preset_id required"),
            Err(m) => return err_code(Code::InvalidInput, m),
        };
        if let Err(err) = self.ensure_plan_owned(&presented, plan).await {
            return err;
        }
        let builds = self.reads.builds.clone();
        let Ok(docs) = tokio::task::spawn_blocking(move || builds.mcp_addon_documents()).await
        else {
            return err_code(Code::Unavailable, "Kit catalog is unavailable.");
        };
        let catalog: KitCatalog = docs
            .get("catalog")
            .filter(|v| !v.is_null())
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_else(KitCatalog::shipped_default);
        let Some(resolved) = resolve_stack_preset_id(&raw_preset, &catalog) else {
            let known: Vec<&str> = catalog
                .stack_presets
                .keys()
                .map(|k| k.as_str())
                .take(12)
                .collect();
            let list = if known.is_empty() {
                "(none)".into()
            } else {
                known.join(", ")
            };
            return err_code(
                Code::InvalidInput,
                format!("Unknown stack preset \"{raw_preset}\". Known ids: {list}"),
            );
        };
        let Some(preset) = catalog.stack_presets.get(resolved.as_str()) else {
            return err_code(
                Code::Internal,
                "Resolved stack preset missing from catalog.",
            );
        };
        let base_ref = stack_preset_base_ref(preset);
        let base_src = catalog
            .bases
            .get(&preset.base)
            .map(|b| b.source_name.as_str())
            .unwrap_or(preset.base.as_str());
        let layers: Vec<String> = std::iter::once(base_src)
            .chain(preset.addon_sources.iter().map(String::as_str))
            .map(str::to_owned)
            .filter(|s| !s.is_empty())
            .collect();
        let check = conflicts_for_stack(&layers, &docs);
        let mut params = Map::from_iter([("preset_id".into(), json!(resolved))]);
        if let Some(tag) = &base_ref.tag {
            params.insert("base_tag".into(), json!(tag));
        } else if let Some(branch) = &base_ref.branch {
            params.insert("base_branch".into(), json!(branch));
        }
        if !check.suggested_excludes.is_empty() {
            params.insert("suggested_excludes".into(), json!(check.suggested_excludes));
        }
        let ref_note = if let Some(t) = &base_ref.tag {
            format!(" Pins base source to tag {t} (Sync required after Apply).")
        } else if let Some(b) = &base_ref.branch {
            format!(" Pins base source to branch {b} (Sync required after Apply).")
        } else {
            String::new()
        };
        let warn_bits: Vec<&str> = check
            .warnings
            .iter()
            .filter(|w| w.severity == "warning")
            .map(|w| w.message.as_str())
            .take(4)
            .collect();
        let warn_note = if warn_bits.is_empty() {
            String::new()
        } else {
            format!(" Warnings: {}", warn_bits.join(" "))
        };
        let extras = Map::from_iter([
            ("warnings".into(), json!(check.warnings)),
            ("suggested_excludes".into(), json!(check.suggested_excludes)),
            ("conflicts".into(), json!(check.conflicts)),
        ]);
        let summary = format!(
            "Replace base/addons and kit selections from catalog preset {resolved}.{ref_note}{warn_note}"
        );
        let action = ProposedAction::new(
            "apply_stack_preset",
            plan_id,
            format!("Apply stack preset “{resolved}”"),
            &summary,
            params,
        );
        self.stage_checked(presented, staged_by, plan, action, Some(extras))
            .await
    }

    pub(super) async fn confirm_apply_stack_preset(
        &self,
        action: ProposedAction,
        presented: PresentedCredential,
    ) -> Decision {
        let build = match action_plan(&action) {
            Ok(id) => id,
            Err(d) => return d,
        };
        let Ok(Some(preset_id)) = opt_str(action.params.get("preset_id"), "") else {
            return confirm_err(Code::InvalidInput, "preset_id is required");
        };
        let mut req = ApplyStackPresetRequest::new(build, preset_id);
        if let Some(raw) = action.params.get("expected_base_project_id") {
            let expected = match parse_expected_base(Some(raw)) {
                Ok(v) => v,
                Err(msg) => return confirm_err(Code::InvalidInput, msg),
            };
            req.expected_base = Some(expected);
        }
        req.suggested_excludes = action
            .params
            .get("suggested_excludes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        req.decision = Some(AppliedPresetDecision::from_action(&action.to_json()));
        let (builds, accepted, wait, plan_i64) = (
            self.reads.builds.clone(),
            self.reads.accepted.clone(),
            self.reads.wait,
            action.plan_id,
        );
        match tokio::task::spawn_blocking(move || {
            let applied = builds.apply_stack_preset(
                presented.clone().into_credential(),
                req,
                &AtomicBool::new(false),
                wait,
            )?;
            let ids = if applied.needs_sync {
                accepted
                    .source_list(presented.into_credential(), &AtomicBool::new(false), wait)
                    .map(|(_, rows)| {
                        rows.into_iter()
                            .filter(|(s, _)| s.name == applied.base_source_name)
                            .map(|(s, _)| s.id)
                            .collect()
                    })
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            Ok::<_, StackPresetError>((applied, ids))
        })
        .await
        {
            Ok(Ok((applied, ids))) => {
                let mut result = applied.to_decision_result_json();
                if applied.needs_sync {
                    result["follow_up_action"] =
                        sync_follow_up(plan_i64, ids, &applied.base_source_name);
                }
                Decision::confirmed(json!({ "ok": true, "result": result }))
            }
            Ok(Err(err)) => stack_preset_refusal(&err),
            Err(_) => Decision::unknown(UNKNOWN_BUILD),
        }
    }

    pub(super) async fn plan_base(
        &self,
        presented: &PresentedCredential,
        build: PositiveId,
    ) -> Result<Option<PositiveId>, ToolResult> {
        match self
            .exec_build(presented, BuildCommand::ListLayers { build })
            .await
        {
            Ok(BuildOutcome::Layers { layers, .. }) => Ok(current_base_project_id(&layers)),
            Ok(BuildOutcome::MissingBuild) => Err(err_code(Code::PlanNotFound, "Plan not found")),
            Ok(_) => Err(err_code(
                Code::Internal,
                "Unexpected build storage response.",
            )),
            Err(r) => Err(refusal_tool(r)),
        }
    }

    async fn propose_set_base(
        &self,
        args: &Value,
        presented: PresentedCredential,
        staged_by: StagedBy,
    ) -> ToolResult {
        let (plan, plan_id) = match plan_ids(args, "plan_id and source_name required") {
            Ok(ids) => ids,
            Err(e) => return e,
        };
        let source_name = match opt_str(args.get("source_name"), "plan_id and source_name required")
        {
            Ok(Some(v)) => v,
            Ok(None) => return err_code(Code::InvalidInput, "plan_id and source_name required"),
            Err(m) => return err_code(Code::InvalidInput, m),
        };
        let tag = match opt_str(args.get("tag"), "tag must be a string.") {
            Ok(v) => v,
            Err(m) => return err_code(Code::InvalidInput, m),
        };
        let branch = match opt_str(args.get("branch"), "branch must be a string.") {
            Ok(v) => v,
            Err(m) => return err_code(Code::InvalidInput, m),
        };
        let current_base = match self.plan_base(&presented, plan).await {
            Ok(v) => v,
            Err(e) => return e,
        };
        let expected_base = match args.get("expected_base_project_id") {
            Some(raw) => match parse_expected_base(Some(raw)) {
                Ok(v) if v == current_base => v,
                Ok(_) => {
                    return err_code(
                        Code::BaseChanged,
                        "The Build's base Source does not match expected_base_project_id. Reload the Build and try again.",
                    );
                }
                Err(m) => return err_code(Code::InvalidInput, m),
            },
            None => current_base,
        };
        let sources = match self.read_sources(&presented).await {
            Ok((_, s)) => s,
            Err(err) => return err,
        };
        let Some(source) = find_source(&sources, &source_name) else {
            return err_code(
                Code::SourceNotFound,
                format!(
                    "Source not found: \"{source_name}\". Call list_sources and use an existing name — do not invent sources."
                ),
            );
        };
        let synced = is_synced(source);
        let needs_sync = tag
            .as_deref()
            .is_some_and(|t| t != source.tag.as_deref().unwrap_or(""))
            || branch
                .as_deref()
                .is_some_and(|b| b != source.branch.as_str());
        if !synced && !needs_sync {
            return ToolResult::error(json!({
                "error": format!("Source \"{}\" exists but is not synced. Ask the user to sync it before setting it as base.", source.name),
                "code": Code::SourceNotSynced.as_str(),
                "synced": false,
            }));
        }
        let mut params = Map::from_iter([
            ("source_name".into(), json!(source.name)),
            (
                "expected_base_project_id".into(),
                json!(expected_base.map(PositiveId::get)),
            ),
        ]);
        if let Some(t) = &tag {
            params.insert("tag".into(), json!(t));
        }
        if let Some(b) = &branch {
            params.insert("branch".into(), json!(b));
        }
        let ref_label = tag
            .as_deref()
            .map(|t| format!("@{t}"))
            .or_else(|| branch.as_deref().map(|b| format!("@{b}")))
            .unwrap_or_default();
        let tail = if needs_sync {
            " After Apply, Sync this Source, then review the Plan before rebuilding."
        } else {
            " May invalidate addon assumptions."
        };
        let summary = format!("Set the base layer to “{}”{ref_label}.{tail}", source.name);
        let action = ProposedAction::new(
            "set_base",
            plan_id,
            format!("Set base to {}{ref_label}", source.name),
            &summary,
            params,
        );
        self.stage_checked(presented, staged_by, plan, action, None)
            .await
    }

    pub(super) async fn confirm_set_base(
        &self,
        action: ProposedAction,
        presented: PresentedCredential,
    ) -> Decision {
        let build = match action_plan(&action) {
            Ok(id) => id,
            Err(d) => return d,
        };
        let PresentedCredential::ApiKey { ref secret, .. } = presented else {
            return confirm_err(Code::Unauthorized, "The API key was not accepted.");
        };
        let cat = self.reads.catalog.key(Secret::new(secret.clone()));
        let Ok(Some(source_name)) = opt_str(action.params.get("source_name"), "") else {
            return confirm_err(Code::InvalidInput, "source_name is required");
        };
        let tag = match opt_str(action.params.get("tag"), "tag must be a string.") {
            Ok(v) => v,
            Err(d) => return confirm_err(Code::InvalidInput, d),
        };
        let branch = match opt_str(action.params.get("branch"), "branch must be a string.") {
            Ok(v) => v,
            Err(d) => return confirm_err(Code::InvalidInput, d),
        };
        let expected_base = match parse_expected_base(action.params.get("expected_base_project_id"))
        {
            Ok(v) => v,
            Err(d) => return confirm_err(Code::InvalidInput, d),
        };
        let (builds, wait) = (self.reads.builds.clone(), self.reads.wait);
        tokio::task::spawn_blocking(move || {
            apply_set_base_sync(SetBaseOp {
                builds: &builds,
                cat: &cat,
                p: &presented,
                build,
                action: &action,
                source_name: &source_name,
                tag,
                branch,
                expected_base,
                wait,
            })
        })
        .await
        .unwrap_or_else(|_| Decision::unknown(UNKNOWN_MIXED))
    }

    async fn propose_remove_layer(
        &self,
        args: &Value,
        presented: PresentedCredential,
        staged_by: StagedBy,
    ) -> ToolResult {
        let (Ok((plan, plan_id)), Some(layer)) = (
            plan_ids(args, "plan_id and layer_id required"),
            positive_id(args, "layer_id"),
        ) else {
            return err_code(Code::InvalidInput, "plan_id and layer_id required");
        };
        if let Err(err) = self.ensure_plan_owned(&presented, plan).await {
            return err;
        }
        let lid = layer.get();
        let params = Map::from_iter([("layer_id".into(), json!(lid))]);
        let action = ProposedAction::new(
            "remove_layer",
            plan_id,
            format!("Remove layer #{lid}"),
            &format!("Remove profile layer id {lid} from plan {plan_id}."),
            params,
        );
        self.stage_checked(presented, staged_by, plan, action, None)
            .await
    }

    pub(super) async fn confirm_remove_layer(
        &self,
        action: ProposedAction,
        presented: PresentedCredential,
    ) -> Decision {
        let build = match action_plan(&action) {
            Ok(id) => id,
            Err(d) => return d,
        };
        let Some(layer) = positive_id(&Value::Object(action.params.clone()), "layer_id") else {
            return confirm_err(Code::InvalidInput, "layer_id required");
        };
        let (builds, wait) = (self.reads.builds.clone(), self.reads.wait);
        tokio::task::spawn_blocking(move || {
            match build_exec(
                &builds,
                &presented,
                BuildCommand::Detach { build, layer },
                wait,
            ) {
                Ok(BuildOutcome::Deleted) => {
                    let wire_layers: Vec<_> = match build_exec(
                        &builds,
                        &presented,
                        BuildCommand::ListLayers { build },
                        wait,
                    ) {
                        Ok(BuildOutcome::Layers { layers, .. }) => {
                            layers.into_iter().map(wire::layer).collect()
                        }
                        _ => {
                            log::warn!(
                                "layer {} detached; follow-up ListLayers failed",
                                layer.get()
                            );
                            Vec::new()
                        }
                    };
                    let result = json!({ "layers": wire_layers });
                    log_decision(&builds, &presented, build, &action, &result, wait);
                    Decision::confirmed(json!({ "ok": true, "result": result }))
                }
                Ok(BuildOutcome::MissingBuild) => confirm_err(Code::PlanNotFound, "Plan not found"),
                Ok(BuildOutcome::MissingLayer) => {
                    confirm_err(Code::InvalidInput, "Layer not on this plan")
                }
                Ok(_) => confirm_err(Code::Internal, "Unexpected build storage response."),
                Err(r) => to_decision(r, UNKNOWN_BUILD),
            }
        })
        .await
        .unwrap_or_else(|_| Decision::unknown(UNKNOWN_BUILD))
    }
}
