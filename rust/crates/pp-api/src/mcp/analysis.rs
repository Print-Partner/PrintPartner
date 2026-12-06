//! Read-only MCP build analysis, interaction graph, stack compatibility,
//! difference listing, and source contribution suggestion tools
//! (GRE-2078: GRE-1975 slice 2a + GRE-1968 suggest_source_contributions).

use super::{
    ProductMcp, positive_id,
    reads::as_int,
    write_result::{Code, Refusal, read_failure, writer_failure},
};
use crate::loopback::PresentedCredential;
use pp_services::{
    build_analysis::{self, BuildRequestAnalysis},
    mcp_domain::{
        ToolResult,
        interaction_graph::{self, InteractionWarning, StackConflict},
    },
};
use pp_storage::{
    build_graph::PositiveId,
    read_model::{
        history::sources::{SourceLookupOutcome, SourceSelector, walk_source_tree},
        planning::{self, BuildDifference, BuildPlanning, DifferenceGroupResolution},
        views::js_trim,
    },
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, atomic::AtomicBool},
};

pub(super) const TOOLS: [&str; 5] = [
    "get_interaction_graph",
    "check_stack_compatibility",
    "analyze_build_request",
    "list_build_differences",
    "suggest_source_contributions",
];

const INVALID_PLAN_ID: Refusal = Refusal::new(
    Code::InvalidPlanId,
    "plan_id must be a positive whole number.",
);
const PLAN_NOT_FOUND: Refusal = Refusal::new(Code::PlanNotFound, "No Build has this plan_id.");
const NO_BRIEF: Refusal = Refusal::new(
    Code::NoPlanningBrief,
    "This Build has no planning brief. Builds created with propose_create_build have one.",
);
const INTERNAL: Refusal = Refusal::new(Code::Internal, "Storage failed. Nothing was written.");

const CONTRIBUTION_NOTE: &str = "Suggestions are not saved. Review path scopes and evidence, then use propose_update_build_brief and confirm_apply.";
const CONTRIBUTION_INSTRUCTION: &str = "Reuse a functional slot when its responsibility fits. Otherwise propose a snake_case Build-scoped slot with path scope, evidence, and confidence.";
const UPLOAD_WORKFLOW: &str = "Create a local/model-library Source, upload files with POST /sources/:id/upload-files or an archive with POST /sources/:id/upload-zip, then attach the returned Source id with propose_import_build_inputs.";

#[derive(Serialize)]
struct StackCompatibilityResponse {
    plan_id: Option<u64>,
    layers: Vec<String>,
    warnings: Vec<InteractionWarning>,
    suggested_excludes: Vec<String>,
    conflicts: Vec<StackConflict>,
    slots_occupied: BTreeMap<String, Vec<String>>,
}

#[derive(Serialize)]
struct StackCompatibilityAddingResponse {
    plan_id: Option<u64>,
    adding: String,
    layers: Vec<String>,
    warnings: Vec<InteractionWarning>,
    suggested_excludes: Vec<String>,
    conflicts: Vec<StackConflict>,
    slots_occupied: BTreeMap<String, Vec<String>>,
}

#[derive(Serialize)]
struct SupportedInputs {
    links: [&'static str; 4],
    uploads: [&'static str; 4],
    upload_workflow: &'static str,
}

#[derive(Serialize)]
struct AnalyzeBuildRequestResponse {
    #[serde(flatten)]
    analysis: BuildRequestAnalysis,
    functional_slot_vocabulary: Vec<String>,
    build_scoped_slots_allowed: bool,
    supported_inputs: SupportedInputs,
    contribution_instruction: &'static str,
}

#[derive(Serialize)]
struct DifferenceGroup<'a> {
    group_id: &'a str,
    resolution: Option<&'a DifferenceGroupResolution>,
    items: Vec<&'a BuildDifference>,
}

#[derive(Serialize)]
struct DifferencePage<'a> {
    groups: Vec<DifferenceGroup<'a>>,
    next_cursor: Option<String>,
    total_groups: usize,
    total_items: usize,
}

fn fail(code: Code, msg: impl Into<String>) -> ToolResult {
    ToolResult::error(json!({ "error": msg.into(), "code": code.as_str() }))
}

fn refused(refusal: Refusal) -> ToolResult {
    ToolResult {
        text: refusal.proposal(),
        is_error: true,
    }
}

fn ok_json(value: &impl Serialize) -> ToolResult {
    match serde_json::to_string(value) {
        Ok(text) => ToolResult::ok(text),
        Err(_) => refused(INTERNAL),
    }
}

fn catalog_slot_keys(catalog: &Value) -> Vec<String> {
    catalog["addon_categories"]
        .as_object()
        .map(|cats| cats.keys().cloned().collect())
        .unwrap_or_default()
}

const MIXED_FAMILY_WARNING: &str = "compat_mixed_family";
const MIXED_FAMILY_CONFLICT: &str = "mixed_printer_family";

/// Whether two source pairs name the same layers in either order, ignoring case.
fn same_pair(a: &str, b: &str, c: &str, d: &str) -> bool {
    let eq = |x: &str, y: &str| x.to_lowercase() == y.to_lowercase();
    (eq(a, c) && eq(b, d)) || (eq(a, d) && eq(b, c))
}

fn same_sources(x: &Option<Vec<String>>, y: &Option<Vec<String>>) -> bool {
    match (x.as_deref(), y.as_deref()) {
        (Some([a, b]), Some([c, d])) => same_pair(a, b, c, d),
        _ => false,
    }
}

fn layer_name(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(js_trim(text).to_owned()),
        Value::Number(num) => Some(num.to_string()),
        Value::Bool(flag) => Some(flag.to_string()),
        _ => None,
    }
    .filter(|text| !text.is_empty())
}

impl ProductMcp {
    pub(super) async fn analysis_tool(
        &self,
        name: &str,
        args: &Value,
        presented: PresentedCredential,
    ) -> ToolResult {
        let res = match name {
            "get_interaction_graph" => self.get_interaction_graph(args).await,
            "check_stack_compatibility" => self.check_stack_compatibility(args, presented).await,
            "analyze_build_request" => self.analyze_build_request_tool(args).await,
            "list_build_differences" => self.list_build_differences(args, presented).await,
            "suggest_source_contributions" => {
                self.suggest_source_contributions_tool(args, presented)
                    .await
            }
            _ => Err(fail(Code::InvalidInput, "Unknown analysis tool")),
        };
        res.unwrap_or_else(|err| err)
    }

    async fn get_interaction_graph(&self, args: &Value) -> Result<ToolResult, ToolResult> {
        let source_name = args
            .get("source_name")
            .and_then(Value::as_str)
            .map(js_trim)
            .unwrap_or_default()
            .to_owned();
        if source_name.is_empty() {
            return Err(fail(Code::InvalidInput, "source_name required"));
        }
        let builds = self.reads.builds.clone();
        let needle = source_name.clone();
        let explained = tokio::task::spawn_blocking(move || {
            let docs = builds.mcp_addon_documents();
            interaction_graph::explain_source(&needle, &docs)
        })
        .await
        .map_err(|_| refused(INTERNAL))?;
        match explained {
            Some(body) => Ok(ok_json(&body)),
            None => Err(ToolResult::error(json!({
                "error": format!("No interaction data for \"{source_name}\""),
                "hint": "Use an exact catalog/domain source_name.",
                "code": Code::NotFound.as_str(),
            }))),
        }
    }

    async fn check_stack_compatibility(
        &self,
        args: &Value,
        presented: PresentedCredential,
    ) -> Result<ToolResult, ToolResult> {
        let requested_plan = match args.get("plan_id") {
            None | Some(Value::Null) => None,
            Some(_) => Some(positive_id(args, "plan_id").ok_or_else(|| refused(INVALID_PLAN_ID))?),
        };
        let explicit_layers = match args.get("layers") {
            None | Some(Value::Null) => None,
            Some(Value::Array(items)) => {
                Some(items.iter().filter_map(layer_name).collect::<Vec<_>>())
            }
            Some(_) => {
                return Err(fail(
                    Code::InvalidInput,
                    "layers must be an array of source names.",
                ));
            }
        };
        let adding = match args.get("adding") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(text)) => js_trim(text).to_owned(),
            Some(_) => return Err(fail(Code::InvalidInput, "adding must be a string.")),
        };

        let mut layers = explicit_layers.clone().unwrap_or_default();
        if let Some(build) = requested_plan {
            let accepted = self.reads.accepted.clone();
            let wait = self.reads.wait;
            let cred = presented.into_credential();
            let history = tokio::task::spawn_blocking(move || {
                accepted.plan_history(cred, build, None, &AtomicBool::new(false), wait)
            })
            .await
            .map_err(|_| refused(INTERNAL))?
            .map_err(|err| refused(writer_failure(&err)))?;
            let Some(history) = history.0 else {
                return Err(refused(PLAN_NOT_FOUND));
            };
            if explicit_layers.is_none() {
                layers = history
                    .layers
                    .into_iter()
                    .filter_map(|layer| layer.project_name)
                    .map(|name| js_trim(&name).to_owned())
                    .filter(|name| !name.is_empty())
                    .collect();
            }
        }
        let plan_id = requested_plan.map(PositiveId::get);
        let builds = self.reads.builds.clone();
        let docs = tokio::task::spawn_blocking(move || builds.mcp_addon_documents())
            .await
            .map_err(|_| refused(INTERNAL))?;

        if !adding.is_empty() {
            let check = interaction_graph::replacements_when_adding(&adding, &layers, &docs);
            let combined: Vec<String> = layers
                .into_iter()
                .chain(std::iter::once(adding.clone()))
                .collect();
            let full = interaction_graph::conflicts_for_stack(&combined, &docs);
            let mut warnings = check.warnings;
            for warning in full.warnings {
                let duplicate = match warning.code {
                    "compat_conflict" => warnings
                        .iter()
                        .any(|existing| existing.message == warning.message),
                    MIXED_FAMILY_WARNING => warnings.iter().any(|existing| {
                        existing.code == MIXED_FAMILY_WARNING
                            && same_sources(&existing.sources, &warning.sources)
                    }),
                    _ => false,
                };
                if !duplicate {
                    warnings.push(warning);
                }
            }
            let mut suggested_excludes = check.suggested_excludes;
            for exclude in full.suggested_excludes {
                if !suggested_excludes.contains(&exclude) {
                    suggested_excludes.push(exclude);
                }
            }
            let mut conflicts = check.conflicts;
            for conflict in full.conflicts {
                let duplicate = conflict.reason == MIXED_FAMILY_CONFLICT
                    && conflicts.iter().any(|existing| {
                        existing.reason == MIXED_FAMILY_CONFLICT
                            && same_pair(&existing.a, &existing.b, &conflict.a, &conflict.b)
                    });
                if !duplicate {
                    conflicts.push(conflict);
                }
            }
            Ok(ok_json(&StackCompatibilityAddingResponse {
                plan_id,
                adding,
                layers: full.layers,
                warnings,
                suggested_excludes,
                conflicts,
                slots_occupied: full.slots_occupied,
            }))
        } else {
            let result = interaction_graph::conflicts_for_stack(&layers, &docs);
            Ok(ok_json(&StackCompatibilityResponse {
                plan_id,
                layers: result.layers,
                warnings: result.warnings,
                suggested_excludes: result.suggested_excludes,
                conflicts: result.conflicts,
                slots_occupied: result.slots_occupied,
            }))
        }
    }

    async fn analyze_build_request_tool(&self, args: &Value) -> Result<ToolResult, ToolResult> {
        let request = args
            .get("request")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if js_trim(&request).is_empty() {
            return Err(fail(Code::BlankRequest, "request required"));
        }
        let urls = match args.get("urls") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(items)) => items
                .iter()
                .map(|item| {
                    item.as_str().map(str::to_owned).ok_or_else(|| {
                        fail(
                            Code::InvalidUrl,
                            "urls must be a list of http or https URLs.",
                        )
                    })
                })
                .collect::<Result<Vec<_>, _>>()?,
            Some(_) => {
                return Err(fail(
                    Code::InvalidUrl,
                    "urls must be a list of http or https URLs.",
                ));
            }
        };
        let builds = self.reads.builds.clone();
        let functional_slot_vocabulary = tokio::task::spawn_blocking(move || {
            let docs = builds.mcp_addon_documents();
            catalog_slot_keys(&docs["catalog"])
        })
        .await
        .map_err(|_| refused(INTERNAL))?;
        let analysis =
            build_analysis::analyze_build_request(&request, &urls, &functional_slot_vocabulary)
                .map_err(|err| fail(Code::InvalidUrl, err.to_string()))?;
        Ok(ok_json(&AnalyzeBuildRequestResponse {
            analysis,
            functional_slot_vocabulary,
            build_scoped_slots_allowed: true,
            supported_inputs: SupportedInputs {
                links: [
                    "public Git repositories",
                    "Printables",
                    "MakerWorld",
                    "public web pages",
                ],
                uploads: [".zip", ".stl", ".3mf", "supporting project files"],
                upload_workflow: UPLOAD_WORKFLOW,
            },
            contribution_instruction: CONTRIBUTION_INSTRUCTION,
        }))
    }

    async fn list_build_differences(
        &self,
        args: &Value,
        presented: PresentedCredential,
    ) -> Result<ToolResult, ToolResult> {
        let build = positive_id(args, "plan_id").ok_or_else(|| refused(INVALID_PLAN_ID))?;
        let offset = args
            .get("cursor")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            .map(|s| s.parse::<usize>().unwrap_or(usize::MAX))
            .unwrap_or(0);
        let limit = as_int(args.get("limit")).unwrap_or(25).clamp(1, 100) as usize;
        let planning = self
            .read_planning_brief(build, presented)
            .await
            .map_err(refused)?
            .ok_or_else(|| refused(NO_BRIEF))?;
        let ids: Vec<&str> = planning
            .brief
            .differences
            .iter()
            .map(|item| item.group_id.as_str())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let start = offset.min(ids.len());
        let end = start.saturating_add(limit).min(ids.len());
        let groups = ids[start..end]
            .iter()
            .map(|&group_id| DifferenceGroup {
                group_id,
                resolution: planning.brief.resolutions.get(group_id),
                items: planning
                    .brief
                    .differences
                    .iter()
                    .filter(|item| item.group_id == group_id)
                    .collect(),
            })
            .collect();
        let next_cursor = (end < ids.len()).then(|| end.to_string());
        Ok(ok_json(&DifferencePage {
            groups,
            next_cursor,
            total_groups: ids.len(),
            total_items: planning.brief.differences.len(),
        }))
    }

    async fn suggest_source_contributions_tool(
        &self,
        args: &Value,
        presented: PresentedCredential,
    ) -> Result<ToolResult, ToolResult> {
        let build = positive_id(args, "plan_id").ok_or_else(|| refused(INVALID_PLAN_ID))?;
        let planning = self
            .read_planning_brief(build, presented.clone())
            .await
            .map_err(refused)?
            .ok_or_else(|| refused(NO_BRIEF))?;
        let evidence_id = args
            .get("evidence_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let source_id = as_int(args.get("source_id")).filter(|id| *id > 0);
        let evidence = planning
            .brief
            .evidence
            .iter()
            .find(|item| {
                if let Some(id) = evidence_id {
                    item.id == id
                } else {
                    source_id.is_some_and(|sid| item.source_id == Some(sid))
                }
            })
            .filter(|item| item.source_id.is_some());
        let Some(evidence) = evidence else {
            return Err(fail(
                Code::EvidenceNotFound,
                "Attached Source evidence not found",
            ));
        };
        let Some(attached_source_id) = evidence.source_id else {
            return Err(fail(
                Code::EvidenceNotFound,
                "Attached Source evidence not found",
            ));
        };

        let accepted = self.reads.accepted.clone();
        let builds = self.reads.builds.clone();
        let wait = self.reads.wait;
        let cred = presented.into_credential();
        let evidence_id = evidence.id.clone();
        let body = tokio::task::spawn_blocking(move || {
            let lookup = accepted
                .source_lookup(
                    cred,
                    SourceSelector::Id(attached_source_id),
                    &AtomicBool::new(false),
                    wait,
                )
                .map_err(|err| refused(writer_failure(&err)))?;
            let SourceLookupOutcome::Found(data) = lookup else {
                return Err(fail(Code::SourceNotFound, "Source not found"));
            };
            let synced = data
                .summary
                .last_synced_at
                .as_deref()
                .is_some_and(|s| !s.is_empty());
            let pinned_revision = data
                .summary
                .last_commit_sha
                .as_deref()
                .filter(|s| !s.is_empty());
            let (Some(root), Some(pinned_revision)) = (
                data.resolved_root.as_deref().filter(|_| synced),
                pinned_revision,
            ) else {
                return Err(fail(
                    Code::SourceNotSynced,
                    "Source must be synchronized and pinned first",
                ));
            };
            let walked = walk_source_tree(root, false, false)
                .map_err(|_| fail(Code::Unavailable, "Source directory is unavailable"))?;
            let printable_paths: Vec<String> = walked
                .into_iter()
                .filter(|(_, _, art, _, _)| matches!(art, Some((_, true))))
                .map(|(path, ..)| path)
                .collect();
            let docs = builds.mcp_addon_documents();
            let catalog = &docs["catalog"];
            let known_slots = catalog_slot_keys(catalog);
            let slot_aliases = build_analysis::catalog_slot_aliases(catalog);
            let suggestions = build_analysis::suggest_source_contributions(
                &evidence_id,
                &data.summary.name,
                &printable_paths,
                &known_slots,
                &slot_aliases,
            );
            Ok(json!({
                "source": {
                    "id": data.summary.id,
                    "name": data.summary.name,
                    "pinned_revision": pinned_revision,
                },
                "suggestions": suggestions,
                "note": CONTRIBUTION_NOTE,
            }))
        })
        .await
        .map_err(|_| refused(INTERNAL))??;
        Ok(ToolResult::ok(body.to_string()))
    }

    async fn read_planning_brief(
        &self,
        build: PositiveId,
        presented: PresentedCredential,
    ) -> Result<Option<BuildPlanning>, Refusal> {
        let client = self.reads.planning.clone();
        let wait = self.reads.wait;
        let read = tokio::task::spawn_blocking(move || {
            client.read(
                presented.into_credential(),
                planning::Request {
                    build: Some(build),
                    query: planning::Query::BuildPlanning {
                        draft_id_valid: true,
                    },
                },
                Arc::new(AtomicBool::new(false)),
                wait,
            )
        })
        .await;
        match read.map_err(|_| INTERNAL)?.map_err(read_failure)? {
            planning::Outcome::BuildPlanning(response) => Ok(response.planning),
            planning::Outcome::MissingBuild => Err(PLAN_NOT_FOUND),
            _ => Err(INTERNAL),
        }
    }
}
