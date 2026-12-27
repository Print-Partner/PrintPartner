//! Confirmation-gated MCP tools for kit selections, excludes, and build recipe replay
//! (`GRE-2086`, `GRE-477` slice B2).

use super::{
    ProductMcp, Reads,
    analysis_reads::build_recipe_sync,
    pending_actions::Decision,
    positive_id,
    recipe_edits::{
        UNKNOWN_BUILD, action_plan, confirm_err, err_code, log_decision, opt_str, plan_ids,
        refusal_tool, to_decision,
    },
    source_mutations::build_exec,
    write_result::Code,
};
use crate::loopback::PresentedCredential;
use pp_services::mcp_domain::{ProposedAction, ToolResult};
use pp_storage::{
    build_graph::{
        BuildCommand, BuildOutcome, ManifestOptionsCommand, ManifestOptionsOutcome, PositiveId,
        mcp::Request as McpRequest, resolve_stack_preset_id, stack_preset_base_ref,
    },
    kit_catalog::KitCatalog,
    manifest_options::ManifestInputDetail,
    pending_actions::StagedBy,
    read_model::views::js_trim,
};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

pub(super) const TOOLS: [&str; 3] = [
    "update_kit_selections",
    "propose_exclude_replaced_parts",
    "apply_build_recipe",
];

const MAX_ITEMS: usize = 500;
const MAX_STR_BYTES: usize = 512;
const MAX_RECIPE_MD_CHARS: usize = 1500;
const MAX_RECIPE_STEPS: usize = 100;

fn manifest_detail(detail: ManifestInputDetail) -> String {
    let bytes = detail.into_body().into_bytes();
    serde_json::from_slice::<Value>(&bytes)
        .ok()
        .and_then(|v| v.get("detail").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| "Kit option selection is invalid.".into())
}

fn manifest_propose_err(out: BuildOutcome) -> ToolResult {
    match out {
        BuildOutcome::MissingBuild
        | BuildOutcome::Manifest(ManifestOptionsOutcome::MissingBuild) => {
            err_code(Code::PlanNotFound, "Plan not found")
        }
        BuildOutcome::Manifest(ManifestOptionsOutcome::InvalidInput { detail }) => {
            err_code(Code::InvalidInput, manifest_detail(detail))
        }
        BuildOutcome::Manifest(ManifestOptionsOutcome::StaleObservation) => err_code(
            Code::InputsChanged,
            "Build inputs changed during manifest observation",
        ),
        BuildOutcome::Manifest(ManifestOptionsOutcome::ObservationFailed { .. }) => {
            err_code(Code::Unavailable, "Manifest source observation failed")
        }
        _ => err_code(Code::Internal, "Unexpected kit manifest response."),
    }
}

fn manifest_confirm_err(out: BuildOutcome) -> Decision {
    match out {
        BuildOutcome::MissingBuild
        | BuildOutcome::Manifest(ManifestOptionsOutcome::MissingBuild) => {
            confirm_err(Code::PlanNotFound, "Plan not found")
        }
        BuildOutcome::Manifest(ManifestOptionsOutcome::InvalidInput { detail }) => {
            confirm_err(Code::InvalidInput, manifest_detail(detail))
        }
        BuildOutcome::Manifest(ManifestOptionsOutcome::StaleObservation) => confirm_err(
            Code::InputsChanged,
            "Build inputs changed during manifest observation",
        ),
        BuildOutcome::Manifest(ManifestOptionsOutcome::ObservationFailed { .. }) => {
            confirm_err(Code::Unavailable, "Manifest source observation failed")
        }
        _ => confirm_err(Code::Internal, "Unexpected kit manifest response."),
    }
}

fn parse_variant_id(val: &Value, path: &str) -> Result<String, String> {
    let Some(raw) = val.as_str() else {
        return Err(format!("{path} must be a non-empty string"));
    };
    if raw.len() > MAX_STR_BYTES || raw.chars().any(char::is_control) {
        return Err(format!(
            "{path} exceeds limit or contains control characters"
        ));
    }
    let trimmed = js_trim(raw);
    if trimmed.is_empty() {
        return Err(format!("{path} must be a non-empty string"));
    }
    Ok(trimmed.to_owned())
}

fn parse_selections(raw: &Value, path: &str) -> Result<Map<String, Value>, String> {
    let Some(obj) = raw.as_object() else {
        return Err(format!("{path} must be an object"));
    };
    if obj.len() > MAX_ITEMS {
        return Err(format!("{path} has too many groups (max {MAX_ITEMS})"));
    }
    let mut out = Map::new();
    for (gid, val) in obj {
        if gid.len() > MAX_STR_BYTES || gid.chars().any(char::is_control) || js_trim(gid).is_empty()
        {
            return Err(format!("{path} group ids must not be empty"));
        }
        if let Some(arr) = val.as_array() {
            if arr.len() > MAX_ITEMS {
                return Err(format!("{path}.{gid} exceeds max {MAX_ITEMS} items"));
            }
            let mut ids = Vec::with_capacity(arr.len());
            let mut seen = BTreeSet::new();
            for (idx, item) in arr.iter().enumerate() {
                let id = parse_variant_id(item, &format!("{path}.{gid}[{idx}]"))?;
                if !seen.insert(id.clone()) {
                    return Err(format!(
                        "{path}.{gid} must not contain duplicate variant ids"
                    ));
                }
                ids.push(Value::String(id));
            }
            out.insert(gid.clone(), Value::Array(ids));
        } else {
            let id = parse_variant_id(val, &format!("{path}.{gid}"))?;
            out.insert(gid.clone(), Value::String(id));
        }
    }
    Ok(out)
}

fn validate_selections_against_groups(
    selections: &Map<String, Value>,
    groups: &Map<String, Value>,
    path: &str,
) -> Result<(), String> {
    for (gid, sel) in selections {
        let Some(group) = groups.get(gid).and_then(Value::as_object) else {
            continue;
        };
        let count = match sel {
            Value::Array(items) => items.len(),
            _ => 1,
        };
        let pick_one = group.get("rule").and_then(Value::as_str) == Some("pick_one");
        if pick_one && count == 0 {
            return Err(format!("{path}.{gid} must contain at least one variant id"));
        }
        let max = if pick_one {
            Some(group.get("max").and_then(Value::as_u64).unwrap_or(1).min(1))
        } else {
            group.get("max").and_then(Value::as_u64)
        };
        if let Some(m) = max
            && count as u64 > m
        {
            let unit = if m == 1 { "variant id" } else { "variant ids" };
            return Err(format!("{path}.{gid} must contain no more than {m} {unit}"));
        }
    }
    Ok(())
}

fn format_selection(val: &Value) -> String {
    match val {
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", "),
        Value::String(s) => s.clone(),
        _ => String::new(),
    }
}

fn parse_excludes(raw: Option<&Value>) -> Result<Vec<String>, &'static str> {
    let Some(arr) = raw.and_then(Value::as_array) else {
        return Err("excludes required");
    };
    if arr.len() > MAX_ITEMS {
        return Err("excludes exceeds max item limit");
    }
    let mut out = Vec::new();
    for item in arr {
        let Some(s) = item.as_str() else {
            return Err("excludes entries must be strings");
        };
        if s.len() > MAX_STR_BYTES || s.chars().any(char::is_control) {
            return Err("excludes entry exceeds length or control-character limit");
        }
        let trimmed = js_trim(s);
        if !trimmed.is_empty() {
            out.push(trimmed.to_owned());
        }
    }
    if out.is_empty() {
        return Err("excludes required");
    }
    Ok(out)
}

fn opt_str_val(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .map(js_trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn recipe_to_replay_steps(recipe: &Value, catalog: &KitCatalog) -> Vec<Value> {
    let plan_name = recipe["plan_name"].as_str().unwrap_or_default();
    let stack_preset = opt_str_val(recipe.get("stack_preset"));
    let base_name = opt_str_val(recipe.get("base").and_then(|b| b.get("source_name")));
    let base_tag = opt_str_val(recipe.get("base").and_then(|b| b.get("tag")));
    let base_branch = opt_str_val(recipe.get("base").and_then(|b| b.get("branch")));

    let mut steps = Vec::new();
    if let Some(preset_id) = &stack_preset {
        steps.push(json!({
            "type": "apply_stack_preset",
            "params": { "preset_id": preset_id },
            "label": format!("Apply stack preset {preset_id}"),
            "summary": format!("Replay preset {preset_id} from recipe for {plan_name}."),
        }));
    }
    if let Some(src) = base_name {
        let cat_ref = stack_preset
            .as_deref()
            .and_then(|p| resolve_stack_preset_id(p, catalog))
            .and_then(|id| catalog.stack_presets.get(id.as_str()))
            .map(stack_preset_base_ref)
            .unwrap_or_default();
        let tag = base_tag.or(cat_ref.tag);
        let branch = base_branch.or_else(|| if tag.is_none() { cat_ref.branch } else { None });
        if tag.is_some() || branch.is_some() || stack_preset.is_none() {
            let mut params = Map::from_iter([("source_name".into(), json!(src))]);
            let suffix = if let Some(t) = tag {
                params.insert("tag".into(), json!(t));
                format!(" @ {t}")
            } else if let Some(b) = branch {
                params.insert("branch".into(), json!(b));
                format!(" @ {b}")
            } else {
                String::new()
            };
            steps.push(json!({
                "type": "set_base",
                "params": params,
                "label": format!("Set base {src}"),
                "summary": format!("Set base to {src}{suffix}."),
            }));
        }
    }
    for addon in recipe["addons"].as_array().into_iter().flatten() {
        if let Some(src) = opt_str_val(addon.get("source_name")) {
            steps.push(json!({
                "type": "add_addon",
                "params": { "source_name": src },
                "label": format!("Add addon {src}"),
                "summary": format!("Add addon layer {src}."),
            }));
        }
    }
    if let Some(sels) = recipe.get("kit_selections").and_then(Value::as_object)
        && !sels.is_empty()
    {
        steps.push(json!({
            "type": "update_kit_selections",
            "params": { "selections": sels },
            "label": "Apply kit selections",
            "summary": format!("Merge {} kit selection(s).", sels.len()),
        }));
    }
    steps
}

impl ProductMcp {
    pub(super) async fn recipe_replay_tool(
        &self,
        name: &str,
        args: &Value,
        presented: PresentedCredential,
        staged_by: StagedBy,
    ) -> ToolResult {
        match name {
            "update_kit_selections" => {
                self.propose_kit_selections(args, presented, staged_by)
                    .await
            }
            "propose_exclude_replaced_parts" => {
                self.propose_exclude_parts(args, presented, staged_by).await
            }
            "apply_build_recipe" => self.propose_apply_recipe(args, presented, staged_by).await,
            _ => err_code(Code::InvalidInput, "Unknown recipe replay tool."),
        }
    }

    pub(super) async fn confirm_recipe_replay(
        &self,
        action: ProposedAction,
        presented: PresentedCredential,
    ) -> Decision {
        match action.action_type.as_str() {
            "update_kit_selections" => self.confirm_kit_selections(action, presented).await,
            "propose_exclude_replaced_parts" => self.confirm_exclude_parts(action, presented).await,
            "apply_build_recipe" => self.confirm_apply_recipe(action, presented).await,
            _ => confirm_err(Code::InvalidInput, "Unknown recipe replay proposal."),
        }
    }

    async fn mutate_kit(
        &self,
        action: &ProposedAction,
        presented: PresentedCredential,
        build: PositiveId,
        field: &'static str,
        mutate: impl FnOnce(&mut Value) -> Result<(), &'static str> + Send + 'static,
    ) -> Decision {
        let (builds, wait, action_clone) =
            (self.reads.builds.clone(), self.reads.wait, action.clone());
        let ok = tokio::task::spawn_blocking(move || {
            let kit = match build_exec(
                &builds,
                &presented,
                BuildCommand::Manifest(ManifestOptionsCommand::ReadKit { build }),
                wait,
            ) {
                Ok(BuildOutcome::Manifest(ManifestOptionsOutcome::Kit { kit, .. })) => kit,
                Ok(other) => return manifest_confirm_err(other),
                Err(r) => return to_decision(r, UNKNOWN_BUILD),
            };
            let mut raw = Vec::new();
            kit.write_json(&mut raw);
            let Ok(mut kv) = serde_json::from_slice::<Value>(&raw) else {
                return confirm_err(Code::Internal, "Stored kit manifest invalid.");
            };
            if let Err(detail) = mutate(&mut kv) {
                return confirm_err(Code::InvalidInput, detail);
            }
            let Ok(request) = serde_json::to_vec(&json!({ "kit": kv })) else {
                return confirm_err(Code::Internal, "Kit serialization failed.");
            };
            let saved = match build_exec(
                &builds,
                &presented,
                BuildCommand::Manifest(ManifestOptionsCommand::SaveKit {
                    build,
                    request,
                    expected: Some(kit),
                }),
                wait,
            ) {
                Ok(BuildOutcome::Manifest(ManifestOptionsOutcome::Saved { kit, .. })) => *kit,
                Ok(other) => return manifest_confirm_err(other),
                Err(r) => return to_decision(r, UNKNOWN_BUILD),
            };
            let mut saved_raw = Vec::new();
            saved.write_json(&mut saved_raw);
            let saved_val = serde_json::from_slice::<Value>(&saved_raw).unwrap_or_default();
            let result = json!({ field: saved_val[field] });
            log_decision(&builds, &presented, build, &action_clone, &result, wait);
            Decision::confirmed(json!({ "ok": true, "result": result }))
        })
        .await;
        ok.unwrap_or_else(|_| Decision::unknown(UNKNOWN_BUILD))
    }

    async fn propose_kit_selections(
        &self,
        args: &Value,
        presented: PresentedCredential,
        staged_by: StagedBy,
    ) -> ToolResult {
        let (plan, plan_id) = match plan_ids(args, "plan_id and selections required") {
            Ok(ids) => ids,
            Err(e) => return e,
        };
        let Some(sel_raw) = args.get("selections").filter(|v| !v.is_null()) else {
            return err_code(Code::InvalidInput, "plan_id and selections required");
        };
        let selections = match parse_selections(sel_raw, "selections") {
            Ok(s) => s,
            Err(msg) => return err_code(Code::InvalidInput, msg),
        };
        let builder = match self
            .exec_build(
                &presented,
                BuildCommand::Manifest(ManifestOptionsCommand::ReadBuilder { build: plan }),
            )
            .await
        {
            Ok(BuildOutcome::Manifest(ManifestOptionsOutcome::Builder(body))) => body,
            Ok(other) => return manifest_propose_err(other),
            Err(r) => return refusal_tool(r),
        };
        let Ok(parsed) = serde_json::from_slice::<Value>(&builder.into_bytes()) else {
            return err_code(Code::Internal, "Plan option groups could not be parsed.");
        };
        if let Some(groups) = parsed
            .get("merged_option_groups")
            .and_then(Value::as_object)
            && let Err(msg) = validate_selections_against_groups(&selections, groups, "selections")
        {
            return err_code(Code::InvalidInput, msg);
        }
        let desc: Vec<String> = selections
            .iter()
            .map(|(k, v)| format!("{k}={}", format_selection(v)))
            .collect();
        let params = Map::from_iter([("selections".into(), Value::Object(selections))]);
        let action = ProposedAction::new(
            "update_kit_selections",
            plan_id,
            "Update kit selections".into(),
            &format!("Merge kit selections: {}", desc.join(", ")),
            params,
        );
        self.stage_checked(presented, staged_by, plan, action, None)
            .await
    }

    pub(super) async fn confirm_kit_selections(
        &self,
        action: ProposedAction,
        presented: PresentedCredential,
    ) -> Decision {
        let build = match action_plan(&action) {
            Ok(id) => id,
            Err(d) => return d,
        };
        let Some(sel_raw) = action.params.get("selections").filter(|v| !v.is_null()) else {
            return confirm_err(Code::InvalidInput, "action.params.selections is required");
        };
        let selections = match parse_selections(sel_raw, "action.params.selections") {
            Ok(s) => s,
            Err(msg) => return confirm_err(Code::InvalidInput, msg),
        };
        let (builds, wait) = (self.reads.builds.clone(), self.reads.wait);
        let builder = match tokio::task::spawn_blocking(move || {
            build_exec(
                &builds,
                &presented,
                BuildCommand::Manifest(ManifestOptionsCommand::ReadBuilder { build }),
                wait,
            )
            .map(|o| (o, presented))
        })
        .await
        {
            Ok(Ok((BuildOutcome::Manifest(ManifestOptionsOutcome::Builder(body)), presented))) => {
                (body, presented)
            }
            Ok(Ok((other, _))) => return manifest_confirm_err(other),
            Ok(Err(r)) => return to_decision(r, UNKNOWN_BUILD),
            Err(_) => return Decision::unknown(UNKNOWN_BUILD),
        };
        if let Ok(parsed) = serde_json::from_slice::<Value>(&builder.0.into_bytes())
            && let Some(groups) = parsed
                .get("merged_option_groups")
                .and_then(Value::as_object)
            && let Err(msg) =
                validate_selections_against_groups(&selections, groups, "action.params.selections")
        {
            return confirm_err(Code::InvalidInput, msg);
        }
        self.mutate_kit(&action, builder.1, build, "selections", move |kv| {
            let Some(dest) = kv.get_mut("selections").and_then(Value::as_object_mut) else {
                return Err("Stored kit manifest invalid.");
            };
            for (gid, val) in selections {
                dest.insert(gid, val);
            }
            Ok(())
        })
        .await
    }

    async fn propose_exclude_parts(
        &self,
        args: &Value,
        presented: PresentedCredential,
        staged_by: StagedBy,
    ) -> ToolResult {
        let (plan, plan_id) = match plan_ids(args, "plan_id required") {
            Ok(ids) => ids,
            Err(e) => return e,
        };
        let excludes = match parse_excludes(args.get("excludes")) {
            Ok(e) => e,
            Err(msg) => return err_code(Code::InvalidInput, msg),
        };
        let rationale = match opt_str(args.get("rationale"), "rationale must be a string.") {
            Ok(r) => r,
            Err(msg) => return err_code(Code::InvalidInput, msg),
        };
        if let Err(refusal) = self.ensure_plan_owned(&presented, plan).await {
            return refusal_tool(refusal);
        }
        let preview: Vec<_> = excludes.iter().take(6).cloned().collect();
        let summary = rationale.unwrap_or_else(|| {
            format!(
                "Merge {} path/slug exclude(s) into kit manifest: {}.",
                excludes.len(),
                preview.join(", ")
            )
        });
        let params = Map::from_iter([("excludes".into(), json!(excludes))]);
        let action = ProposedAction::new(
            "propose_exclude_replaced_parts",
            plan_id,
            "Exclude replaced parts".into(),
            &summary,
            params,
        );
        self.stage_checked(presented, staged_by, plan, action, None)
            .await
    }

    pub(super) async fn confirm_exclude_parts(
        &self,
        action: ProposedAction,
        presented: PresentedCredential,
    ) -> Decision {
        let build = match action_plan(&action) {
            Ok(id) => id,
            Err(d) => return d,
        };
        let excludes = match parse_excludes(action.params.get("excludes")) {
            Ok(e) => e,
            Err(msg) => return confirm_err(Code::InvalidInput, msg),
        };
        self.mutate_kit(&action, presented, build, "exclude", move |kv| {
            let stored = kv["exclude"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned);
            let mut merged = Vec::new();
            let mut seen = BTreeSet::new();
            for item in stored.chain(excludes) {
                if seen.insert(item.clone()) {
                    merged.push(Value::String(item));
                }
            }
            kv["exclude"] = Value::Array(merged);
            Ok(())
        })
        .await
    }

    async fn propose_apply_recipe(
        &self,
        args: &Value,
        presented: PresentedCredential,
        staged_by: StagedBy,
    ) -> ToolResult {
        let (target_plan, target_id) = match plan_ids(args, "plan_id required") {
            Ok(ids) => ids,
            Err(e) => return e,
        };
        let (src_plan, src_id) = match args.get("source_plan_id") {
            None | Some(Value::Null) => (target_plan, target_id),
            Some(_) => match positive_id(args, "source_plan_id")
                .and_then(|p| i64::try_from(p.get()).ok().map(|id| (p, id)))
            {
                Some(pair) => pair,
                None => {
                    return err_code(
                        Code::InvalidInput,
                        "source_plan_id must be a positive integer",
                    );
                }
            },
        };
        let target_base = match self.plan_base(&presented, target_plan).await {
            Ok(v) => v,
            Err(err) => return err,
        };
        let reads: Reads = self.reads.clone();
        let cred = presented.clone();
        let fetched = tokio::task::spawn_blocking(move || {
            let recipe = build_recipe_sync(&reads, src_plan, cred)?;
            let docs = reads.builds.mcp_addon_documents();
            Ok::<_, super::write_result::Refusal>((recipe, docs))
        })
        .await;
        let (recipe, docs) = match fetched {
            Ok(Ok(pair)) => pair,
            Ok(Err(r)) if r.code == Code::PlanNotFound => {
                return err_code(
                    Code::PlanNotFound,
                    format!("Source plan not found: {src_id}"),
                );
            }
            Ok(Err(r)) => return refusal_tool(r),
            Err(_) => return err_code(Code::Unavailable, "Build recipe is unavailable."),
        };
        let catalog: KitCatalog = docs
            .get("catalog")
            .filter(|v| !v.is_null())
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_else(KitCatalog::shipped_default);
        let mut steps = recipe_to_replay_steps(&recipe, &catalog);
        if steps.is_empty() {
            return err_code(
                Code::InvalidInput,
                "Recipe has no replayable steps (empty layers/selections).",
            );
        }
        let has_preset = steps.iter().any(|s| s["type"] == "apply_stack_preset");
        let expected_key = if has_preset {
            "apply_stack_preset"
        } else {
            "set_base"
        };
        for s in &mut steps {
            if s["type"] == expected_key
                && let Some(p) = s.get_mut("params").and_then(Value::as_object_mut)
            {
                p.insert(
                    "expected_base_project_id".into(),
                    json!(target_base.map(PositiveId::get)),
                );
            }
        }
        let plan_name = recipe["plan_name"].as_str().unwrap_or_default();
        let md: String = recipe["markdown"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(MAX_RECIPE_MD_CHARS)
            .collect();
        let params = Map::from_iter([
            ("source_plan_id".into(), json!(src_id)),
            ("steps".into(), json!(steps)),
            ("recipe_markdown".into(), json!(md)),
        ]);
        let action = ProposedAction::new(
            "apply_build_recipe",
            target_id,
            format!("Replay recipe from #{src_id}"),
            &format!(
                "Apply {} step(s) from “{plan_name}” onto plan #{target_id}.",
                steps.len()
            ),
            params,
        );
        self.stage_checked(presented, staged_by, target_plan, action, None)
            .await
    }

    async fn run_recipe_step(
        &self,
        step: &Value,
        plan_id: i64,
        presented: PresentedCredential,
    ) -> Result<(String, Decision), &'static str> {
        let Some(stype) = step.get("type").and_then(Value::as_str) else {
            return Err("Recipe step missing type");
        };
        let sparams = step
            .get("params")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let slabel = step
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or(stype)
            .to_owned();
        let ssummary = step
            .get("summary")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let sub_action = ProposedAction::new(stype, plan_id, slabel, ssummary, sparams.clone());
        let decision = match stype {
            "apply_stack_preset" => self.confirm_apply_stack_preset(sub_action, presented).await,
            "set_base" => self.confirm_set_base(sub_action, presented).await,
            "add_addon" => {
                let req = McpRequest::new(
                    plan_id,
                    "add_addon".into(),
                    Value::Object(sparams),
                    Some(sub_action.to_json()),
                );
                match self.exec_mcp(&presented, req).await {
                    Ok(v) => Decision::confirmed(v),
                    Err(r) => to_decision(r, UNKNOWN_BUILD),
                }
            }
            "update_kit_selections" => self.confirm_kit_selections(sub_action, presented).await,
            "propose_exclude_replaced_parts" => {
                self.confirm_exclude_parts(sub_action, presented).await
            }
            "remove_layer" => self.confirm_remove_layer(sub_action, presented).await,
            _ => confirm_err(
                Code::InvalidInput,
                format!("Unsupported recipe step: {stype}"),
            ),
        };
        Ok((stype.to_owned(), decision))
    }

    async fn confirm_apply_recipe(
        &self,
        action: ProposedAction,
        presented: PresentedCredential,
    ) -> Decision {
        let build = match action_plan(&action) {
            Ok(id) => id,
            Err(d) => return d,
        };
        let Some(steps) = action.params.get("steps").and_then(Value::as_array) else {
            return confirm_err(Code::InvalidInput, "Recipe has no steps");
        };
        if steps.is_empty() {
            return confirm_err(Code::InvalidInput, "Recipe has no steps");
        }
        if steps.len() > MAX_RECIPE_STEPS {
            return confirm_err(Code::InvalidInput, "Recipe exceeds maximum step count");
        }
        if steps
            .iter()
            .any(|s| s.get("type").and_then(Value::as_str) == Some("start_recompute"))
        {
            return confirm_err(
                Code::InvalidInput,
                "Open the Plan page to review changes and rebuild the plan.",
            );
        }
        if let Err(refusal) = self.ensure_plan_owned(&presented, build).await {
            return to_decision(refusal, UNKNOWN_BUILD);
        }

        let mut completed = Vec::new();
        let mut needs_sync = false;
        let mut sync_source: Option<String> = None;
        let mut preset_base: Option<PositiveId> = None;
        for step in steps {
            let injected;
            let step_ref = if step["type"] == "set_base"
                && let Some(base_id) = preset_base
                && step["params"].get("expected_base_project_id").is_none()
            {
                let mut cloned = step.clone();
                if let Some(p) = cloned.get_mut("params").and_then(Value::as_object_mut) {
                    p.insert("expected_base_project_id".into(), json!(base_id.get()));
                }
                injected = cloned;
                &injected
            } else {
                step
            };
            let (stype, decision) = match self
                .run_recipe_step(step_ref, action.plan_id, presented.clone())
                .await
            {
                Ok(pair) => pair,
                Err(msg) => {
                    return Decision::confirmed(json!({
                        "ok": false,
                        "code": Code::InvalidInput.as_str(),
                        "detail": msg,
                        "outcome_unknown": !completed.is_empty(),
                        "result": { "completed_steps": completed },
                    }));
                }
            };
            let body = decision.body();
            if body["ok"] != true {
                let detail = body["detail"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("Recipe step failed: {stype}"));
                return Decision::confirmed(json!({
                    "ok": false,
                    "code": body["code"].as_str().unwrap_or("invalid_input"),
                    "detail": detail,
                    "outcome_unknown": decision.is_unknown() || !completed.is_empty(),
                    "result": { "completed_steps": completed },
                }));
            }
            let res = body.get("result").cloned().unwrap_or(Value::Null);
            if stype == "apply_stack_preset" {
                preset_base = res["layers"]
                    .as_array()
                    .and_then(|layers| layers.iter().find(|l| l["layer_type"] == "base"))
                    .and_then(|base| base["project_id"].as_u64())
                    .and_then(|id| PositiveId::new(id).ok());
            }
            if res["needs_sync"].as_bool().unwrap_or(false) {
                needs_sync = true;
                if let Some(src) = res["source_name"].as_str() {
                    sync_source = Some(src.to_owned());
                }
            }
            completed.push(json!({ "type": stype, "result": res }));
        }

        let result = json!({
            "steps": completed,
            "needs_sync": needs_sync,
            "source_name": sync_source,
            "workflow": action.params.get("workflow").cloned().unwrap_or(Value::Null),
        });
        let (builds, wait, action_clone, result_clone) = (
            self.reads.builds.clone(),
            self.reads.wait,
            action,
            result.clone(),
        );
        let _ = tokio::task::spawn_blocking(move || {
            log_decision(
                &builds,
                &presented,
                build,
                &action_clone,
                &result_clone,
                wait,
            );
        })
        .await;
        Decision::confirmed(json!({ "ok": true, "result": result }))
    }
}
