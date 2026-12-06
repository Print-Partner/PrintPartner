//! Read-only MCP kit catalog, build recipe, example builds, coverage audit,
//! and build decision detection tools (GRE-2082: GRE-1975 slice 2b + GRE-1963).

use super::reads::as_int;
use super::write_result::{Code, Refusal, read_failure, writer_failure};
use super::{ProductMcp, Reads, positive_id};
use crate::loopback::PresentedCredential;
use pp_services::build_analysis::{
    self, AuditPart,
    BuildDecisionKind::{self, Config, OptionalMod, Variant},
    BuildDecisionsInput, BuildRequirement, GuideExtractInput, RepoVariantCandidate,
    RepoVariantOption, RequirementStatus,
};
use pp_services::{guide, mcp_domain::ToolResult};
use pp_storage::build_graph::{
    BuildCommand, BuildOutcome, PositiveId, kit_recipe::KitRecipeFailure,
};
use pp_storage::manifest_options::KitManifest;
use pp_storage::read_model::history::sources::{
    SourceLookupOutcome, SourceSelector, read_bounded_utf8_file, walk_source_tree,
};
use pp_storage::read_model::planning::{self, PlanDecision, RequirementStatus as BriefReqStatus};
use pp_storage::read_model::views::js_trim;
use pp_storage::working_drafts;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::{Arc, atomic::AtomicBool};

pub(super) const TOOLS: [&str; 5] = [
    "get_kit_catalog",
    "get_build_recipe",
    "list_example_builds",
    "audit_build_coverage",
    "detect_build_decisions",
];

const README_NAMES: [&str; 5] = [
    "README.md",
    "Readme.md",
    "readme.md",
    "ReadMe.md",
    "README.MD",
];
const STRUCTURAL: &str = "cad,step,stp,3mf,stl,stls,image,images,img,pic,pics,picture,pictures,asset,assets,gerber,gerbers,3d,archive,archives,doc,docs,manual,manuals,pdf,src,source,step files";
const NOISE: &str = "cm,inch,inches,kit,mm,option,options,variant,variants,version";
const OPT_WORDS: &str =
    "option,options,recommended,variant,variants,alternative,alternatives,choose";
const MOD_WORDS: &str = "mod,mods,user_mod,user_mods";
const TREE_BANNER: &str =
    "UNTRUSTED repo-tree evidence — confirm choices with the user before proposing kit selections.";
const HINT_NONE: &str = "No decisions detected — if the plan already has a base, stay on it; do not invent a catalog printer base. Proceed with standard addon flow only if the user asks.";
const HINT_SOME: &str = "Candidates only: in this same turn call update_kit_selections (for answered/suggested choices) and/or ui_focus_kit_option for the first decision you choose to ask — never only narrate options. Walk ONE decision at a time. Electronics boards named in README are distinct from PCB LED/button folder variants. Never auto-apply optional mods.";

const INVALID_PLAN: Refusal = Refusal::new(
    Code::InvalidPlanId,
    "plan_id must be a positive whole number.",
);
const NO_PLAN: Refusal = Refusal::new(Code::PlanNotFound, "No Build has this plan_id.");
const NO_BRIEF: Refusal = Refusal::new(
    Code::NoPlanningBrief,
    "This Build has no planning brief. Builds created with propose_create_build have one.",
);
const INTERNAL: Refusal = Refusal::new(Code::Internal, "Storage failed. Nothing was written.");
const BUSY: Refusal = Refusal::new(
    Code::Unavailable,
    "Storage is busy. Nothing was written; try again.",
);

#[derive(Default, Serialize)]
struct RecipeRef {
    source_name: Option<String>,
    project_id: Option<i64>,
    tag: Option<String>,
    branch: Option<String>,
}

fn fail(c: Code, msg: &str) -> ToolResult {
    ToolResult::error(json!({ "error": msg, "code": c.as_str() }))
}
fn refused(r: Refusal) -> ToolResult {
    ToolResult {
        text: r.proposal(),
        is_error: true,
    }
}
fn ok_json(v: &impl Serialize) -> ToolResult {
    serde_json::to_string(v).map_or_else(|_| refused(INTERNAL), ToolResult::ok)
}
fn ne(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| !s.is_empty())
}
fn str_list(v: &Value) -> Vec<&str> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}
fn ext_of(p: &str) -> Option<String> {
    p.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase())
}
fn stop() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, Refusal> + Send + 'static,
) -> Result<T, ToolResult> {
    let joined = tokio::task::spawn_blocking(f).await;
    joined.map_err(|_| refused(INTERNAL))?.map_err(refused)
}

fn cap_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let head: String = text.chars().take(max.saturating_sub(20)).collect();
    format!("{head}\n…[truncated]")
}

fn fmt_sel(val: &Value) -> String {
    let mut seen = Vec::new();
    match val {
        Value::String(s) => seen.push(s.as_str()),
        Value::Array(xs) => {
            for s in xs.iter().filter_map(Value::as_str) {
                if !seen.contains(&s) {
                    seen.push(s);
                }
            }
        }
        _ => {}
    }
    seen.join(", ")
}

fn kit_json(kit: &KitManifest) -> Result<Value, Refusal> {
    let mut bytes = Vec::new();
    kit.write_json(&mut bytes);
    serde_json::from_slice(&bytes).map_err(|_| INTERNAL)
}

fn join_or(items: &[&str], fallback: &str) -> String {
    if items.is_empty() {
        fallback.into()
    } else {
        items.join(", ")
    }
}

fn summarize_kit_catalog(cat: &Value) -> String {
    let mut out = String::from("## Kit catalog (summarized)\n### Bases\n");
    for (id, b) in cat["bases"].as_object().into_iter().flatten() {
        let a = join_or(&str_list(&b["compatible_addons"]), "—");
        let lbl = b["label"].as_str().unwrap_or(id);
        let src = b["source_name"].as_str().unwrap_or("?");
        let _ = writeln!(out, "- {id}: {lbl} (source: {src}; addons: {a})");
    }
    out.push_str("### Addon categories\n");
    for (id, c) in cat["addon_categories"].as_object().into_iter().flatten() {
        let rule = ne(&c["rule"]).map_or(String::new(), |r| format!(" [{r}]"));
        let srcs = c["sources"].as_array().into_iter().flatten();
        let names: Vec<_> = srcs.filter_map(|s| ne(&s["name"])).collect();
        let _ = writeln!(out, "- {id}{rule}: {}", join_or(&names, "—"));
    }
    out.push_str("### Stack presets\n");
    for (id, p) in cat["stack_presets"].as_object().into_iter().flatten() {
        let obj = p["default_selections"].as_object().into_iter().flatten();
        let sels: Vec<_> = obj.map(|(k, v)| format!("{k}={}", fmt_sel(v))).collect();
        let tail = if sels.is_empty() {
            String::new()
        } else {
            format!("; selections={{{}}}", sels.join(", "))
        };
        let base = p["base"].as_str().unwrap_or("?");
        let addons = str_list(&p["addon_sources"]).join(", ");
        let _ = writeln!(out, "- {id}: base={base}; addons=[{addons}]{tail}");
    }
    cap_chars(out.trim_end(), 6_000)
}

fn infer_stack_preset(cat: &Value, base_src: Option<&str>, addons: &[&str]) -> Option<String> {
    let bases = cat["bases"].as_object()?;
    let (base_id, _) = bases
        .iter()
        .find(|(_, b)| b["source_name"].as_str() == base_src)?;
    let set: HashSet<&str> = addons.iter().copied().collect();
    let mut best: Option<(&str, i64)> = None;
    for (id, p) in cat["stack_presets"].as_object()?.iter() {
        if p["base"].as_str() != Some(base_id.as_str()) {
            continue;
        }
        let wanted = str_list(&p["addon_sources"]);
        let hits = wanted.iter().filter(|n| set.contains(*n)).count() as i64;
        let extra = addons.iter().filter(|n| !wanted.contains(n)).count() as i64;
        let score = hits * 2 - (wanted.len() as i64 - hits) - extra;
        if best.is_none_or(|(_, s)| score > s) {
            best = Some((id.as_str(), score));
        }
    }
    best.and_then(|(id, s)| (s > 0).then(|| id.to_owned()))
}

fn fmt_ref(r: &RecipeRef) -> String {
    let name = r.source_name.as_deref().unwrap_or("");
    let tag = r.tag.as_deref().filter(|s| !s.is_empty());
    let br = r.branch.as_deref().filter(|s| !s.is_empty());
    tag.or(br)
        .map_or_else(|| name.to_owned(), |v| format!("{name} @ {v}"))
}

fn recipe_md(
    plan_id: u64,
    name: &str,
    base: &RecipeRef,
    addons: &[RecipeRef],
    preset: Option<&str>,
    sels: &Value,
    decs: &[PlanDecision],
) -> String {
    let mut out = format!("# Build recipe — {name} (#{plan_id})\n\n## Base\n");
    let has_base = base.source_name.as_deref().is_some_and(|s| !s.is_empty());
    let b = has_base.then(|| fmt_ref(base));
    let _ = writeln!(out, "- {}\n\n## Addons", b.as_deref().unwrap_or("(none)"));
    if addons.is_empty() {
        out.push_str("- (none)\n");
    }
    for a in addons {
        let _ = writeln!(out, "- {}", fmt_ref(a));
    }
    if let Some(p) = preset {
        let _ = writeln!(out, "\n## Stack preset\n- `{p}`");
    }
    out.push_str("\n## Kit selections\n");
    if let Some(obj) = sels.as_object().filter(|m| !m.is_empty()) {
        for (k, v) in obj {
            let _ = writeln!(out, "- {k}: {}", fmt_sel(v));
        }
    } else {
        out.push_str("- (none)\n");
    }
    let _ = writeln!(out, "\n## Decisions ({})", decs.len());
    if decs.is_empty() {
        out.push_str("- (none yet)\n");
    }
    for d in &decs[decs.len().saturating_sub(12)..] {
        let act = d.action_type.as_deref().unwrap_or("note");
        let lbl = if d.label.is_empty() { act } else { &d.label };
        let sum: String = d.summary.chars().take(120).collect();
        let sep = if sum.is_empty() { "" } else { ": " };
        let _ = writeln!(out, "- [{}] {lbl}{sep}{sum}", d.kind);
    }
    out.trim_end().to_owned()
}

fn examples_enabled(val: Option<Value>) -> bool {
    let Some(Value::Array(items)) = val else {
        return true;
    };
    for item in items {
        let on = item["config"]["enabled"].as_bool() != Some(false);
        if item["type"].as_str() == Some("ai_assistant") && on {
            let c = &item["config"];
            let k = c.get("use_other_builds_as_examples");
            let v = k.or_else(|| c.get("useOtherBuildsAsExamples"));
            return v.and_then(Value::as_bool).unwrap_or(true);
        }
    }
    true
}

fn feedback_scores(val: Option<Value>) -> HashMap<i64, i64> {
    let mut scores = HashMap::new();
    let Some(Value::Array(entries)) = val else {
        return scores;
    };
    for e in entries {
        let d = match e["rating"].as_str() {
            Some("up") => 2,
            Some("down") => -2,
            _ => continue,
        };
        if let Some(id) = e["plan_id"].as_i64() {
            *scores.entry(id).or_insert(0) += d;
        }
    }
    scores
}

fn format_role_filaments(val: Option<Value>) -> Option<String> {
    let obj = val?;
    let mut entries = Vec::new();
    for (r, row) in obj.as_object()?.iter().take(8) {
        let c = ne(&row["filament_color_id"]).or_else(|| ne(&row["filament_custom_hex"]));
        entries.push(format!("{r}={}", c.unwrap_or("unset")));
    }
    (!entries.is_empty()).then(|| format!("role_filaments={{{}}}", entries.join(", ")))
}

fn audit_parts_from_draft(draft: working_drafts::DraftDocument) -> Vec<AuditPart> {
    let Ok(val) = serde_json::from_slice::<Value>(&draft.into_json_body().into_bytes()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for p in val["parts"].as_array().into_iter().flatten() {
        let (id, f, rp) = (
            p["id"].as_i64(),
            p["filename"].as_str(),
            p["relativePath"].as_str(),
        );
        if let (Some(id), Some(f), Some(rp)) = (id, f, rp) {
            let requirement = p["requirement"].as_str().map(str::to_owned);
            let included = p["included"].as_bool().unwrap_or(false);
            out.push(AuditPart {
                id,
                filename: f.to_owned(),
                relative_path: rp.to_owned(),
                requirement,
                included,
            });
        }
    }
    out
}

fn has_word(t: &str, csv: &str) -> bool {
    t.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .any(|w| !w.is_empty() && csv.split(',').any(|k| k == w.to_ascii_lowercase()))
}
fn is_opt_dir(n: &str) -> bool {
    let l = n.to_ascii_lowercase();
    let base = matches!(
        l.as_str(),
        "optional" | "(optional)" | "(optional" | "optional)"
    );
    let pfx = l
        .strip_prefix("optional")
        .is_some_and(|r| r.starts_with(['_', '-', ' ', '\t']));
    base || l.contains("(option)") || l.contains("(options)") || pfx
}
fn is_dep(t: &str) -> bool {
    let l = t.to_ascii_lowercase();
    l.contains("deprecated") || l.contains("obsolete") || l.contains("legacy")
}

#[derive(Default)]
struct DirNode {
    path: String,
    name: String,
    d_stls: usize,
    d_files: usize,
    stls: usize,
    files: usize,
    kids: BTreeSet<String>,
}

fn opt(n: &DirNode, deprecated: bool, direct: bool) -> RepoVariantOption {
    let s = build_analysis::slugify_tree_path(if n.name.is_empty() { &n.path } else { &n.name });
    let id = if direct { "default".into() } else { s };
    let label = if direct {
        format!("Default ({})", n.name)
    } else {
        n.name.clone()
    };
    let (stl_count, file_count) = if direct {
        (n.d_stls, n.d_files)
    } else {
        (n.stls, n.files)
    };
    RepoVariantOption {
        id,
        label,
        path: n.path.clone(),
        stl_count,
        file_count,
        deprecated,
    }
}

fn variant_tokens(name: &str) -> HashSet<String> {
    let mut set = HashSet::new();
    for w in name
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
    {
        let (b, mut i) = (w.as_bytes(), 0);
        while i < b.len() {
            let dig = b[i].is_ascii_digit();
            let j = (i + 1..b.len())
                .find(|&k| b[k].is_ascii_digit() != dig)
                .unwrap_or(b.len());
            let t = &w[i..j];
            if !dig && !NOISE.split(',').any(|n| n == t) {
                set.insert(
                    t.strip_suffix('s')
                        .filter(|_| t.len() > 3)
                        .unwrap_or(t)
                        .to_owned(),
                );
            }
            i = j;
        }
    }
    set
}

fn numeric_skel(name: &str) -> Option<String> {
    if !name.bytes().any(|b| b.is_ascii_digit()) {
        return None;
    }
    let (mut out, mut in_d) = (String::with_capacity(name.len()), false);
    for ch in name.to_ascii_lowercase().chars() {
        if ch.is_ascii_digit() {
            if !in_d {
                out.push('#');
            }
            in_d = true;
        } else {
            in_d = false;
            out.push(ch);
        }
    }
    Some(out.trim().to_owned())
}

fn index_dirs(paths: &[String]) -> BTreeMap<String, DirNode> {
    let mut dirs = BTreeMap::from([(String::new(), DirNode::default())]);
    for raw in paths {
        let norm = raw.replace('\\', "/");
        let path = norm
            .strip_prefix("./")
            .unwrap_or(&norm)
            .trim_start_matches('/');
        if path.is_empty() {
            continue;
        }
        let stl = usize::from(matches!(ext_of(path).as_deref(), Some("stl" | "3mf")));
        if let Some(r) = dirs.get_mut("") {
            r.files += 1;
            r.stls += stl;
        }
        let mut p = String::new();
        for (idx, _) in path.match_indices('/') {
            let dp = path[..idx].to_owned();
            if let Some(parent) = dirs.get_mut(&p) {
                parent.kids.insert(dp.clone());
            }
            let name = dp.rsplit('/').next().unwrap_or(&dp).to_owned();
            let n = dirs.entry(dp.clone()).or_insert_with(|| DirNode {
                path: dp.clone(),
                name,
                ..Default::default()
            });
            n.files += 1;
            n.stls += stl;
            p = dp;
        }
        if let Some(leaf) = dirs.get_mut(&p) {
            leaf.d_files += 1;
            leaf.d_stls += stl;
        }
    }
    dirs
}

fn non_struct<'a>(dirs: &'a BTreeMap<String, DirNode>, n: &DirNode) -> Vec<&'a DirNode> {
    let mut out = Vec::new();
    for c in n.kids.iter().filter_map(|p| dirs.get(p)) {
        if c.files > 0
            && !STRUCTURAL
                .split(',')
                .any(|s| s == c.name.to_ascii_lowercase())
        {
            out.push(c);
        }
    }
    out
}

fn detect_variant_folder_candidates(paths: &[String]) -> Vec<RepoVariantCandidate> {
    let dirs = index_dirs(paths);
    let mut cands = (Vec::new(), HashSet::new());
    let push = |c: &mut (Vec<RepoVariantCandidate>, HashSet<String>),
                kind: BuildDecisionKind,
                d: &str,
                k: &str,
                mut o: Vec<RepoVariantOption>,
                r,
                sug: Option<&str>| {
        let gid = build_analysis::slugify_tree_path(k);
        if c.0.len() >= 12 || o.is_empty() || c.0.iter().any(|x| x.group_id == gid) {
            return;
        }
        o.truncate(16);
        c.1.extend(o.iter().map(|x| x.path.clone()));
        c.0.push(RepoVariantCandidate {
            group_id: gid,
            dir: d.into(),
            kind,
            options: o,
            reason: r,
            suggested_option: sug.map(str::to_owned),
        });
    };
    let map_opts = |ks: Vec<&DirNode>, dep| ks.into_iter().map(|c| opt(c, dep, false)).collect();
    for (dp, info) in &dirs {
        let p = &info.path;
        let skip = dp.is_empty() || cands.1.contains(dp) || (is_dep(p) && !is_dep(&info.name));
        if skip || p.to_ascii_lowercase().contains("archive") {
            continue;
        }
        let lo = info.name.to_ascii_lowercase();
        let mod_s = matches!(
            lo.as_str(),
            "user-mod" | "user-mods" | "user mod" | "user mods"
        );
        if has_word(&info.name, MOD_WORDS) || mod_s {
            let o = map_opts(non_struct(&dirs, info), false);
            let r = format!(
                "Mods container folder \"{p}\" — each subfolder is an optional community mod."
            );
            push(&mut cands, OptionalMod, p, p, o, r, None);
        } else if has_word(&info.name, OPT_WORDS) && !is_opt_dir(&info.name) {
            let (dep, kids) = (is_dep(&info.name), non_struct(&dirs, info));
            let pa = dirs.get(p.rsplit_once('/').map_or("", |x| x.0));
            if kids.len() >= 2 {
                let def = pa
                    .filter(|x| dep && x.d_stls > 0)
                    .map(|x| opt(x, false, true));
                let mut o: Vec<_> = def.into_iter().collect();
                o.extend(map_opts(kids, dep));
                let sug =
                    (dep && o.first().is_some_and(|x| x.id == "default")).then_some("default");
                let r = if dep {
                    let pp = pa.map_or("", |x| x.path.as_str());
                    format!(
                        "Folder \"{p}\" holds deprecated alternatives — default files in \"{pp}\" are usually preferred."
                    )
                } else {
                    format!("Folder \"{p}\" groups sibling choices — pick one.")
                };
                push(&mut cands, Variant, p, p, o, r, sug);
            } else if info.d_stls > 0 {
                let o = vec![opt(info, false, false)];
                let r = format!("Folder \"{p}\" contains optional alternative parts.");
                push(&mut cands, OptionalMod, p, p, o, r, None);
            }
        } else if is_opt_dir(&info.name) && info.stls > 0 {
            let o = vec![opt(info, false, false)];
            let r = format!("Folder \"{p}\" is marked optional — include only if wanted.");
            push(&mut cands, OptionalMod, p, p, o, r, None);
        } else if has_word(&info.name, "version")
            && info.stls > 0
            && let Some(pa) = dirs.get(p.rsplit_once('/').map_or("", |x| x.0))
            && pa.d_stls > 0
        {
            let r = format!(
                "\"{}\" is an alternative version of the default \"{}\" parts.",
                info.name, pa.path
            );
            let o = vec![opt(pa, false, true), opt(info, false, false)];
            let (pp, sug) = (&pa.path, Some("default"));
            push(&mut cands, Variant, pp, pp, o, r, sug);
        }
    }
    for info in dirs.values() {
        if cands.0.len() >= 12 {
            break;
        }
        let kids: Vec<_> = non_struct(&dirs, info)
            .into_iter()
            .filter(|c| !cands.1.contains(&c.path) && c.stls > 0)
            .collect();
        let mut by_skel: BTreeMap<String, Vec<&DirNode>> = BTreeMap::new();
        for c in &kids {
            if let Some(sk) = numeric_skel(&c.name) {
                by_skel.entry(sk).or_default().push(*c);
            }
        }
        for (skel, sibs) in by_skel.into_iter().filter(|(_, v)| v.len() >= 2) {
            let mut shared = variant_tokens(&sibs[0].name);
            for sib in &sibs[1..] {
                shared.retain(|k| variant_tokens(&sib.name).contains(k));
            }
            let opts = if shared.len() < 2 {
                sibs.clone()
            } else {
                kids.iter()
                    .copied()
                    .filter(|c| shared.iter().all(|k| variant_tokens(&c.name).contains(k)))
                    .collect()
            };
            let (lbl, root) = if info.path.is_empty() {
                ("/", "root")
            } else {
                (info.path.as_str(), info.path.as_str())
            };
            let txt = if opts.len() == sibs.len() {
                "differ only by a number — looks like a size/count choice"
            } else {
                "describe the same part family — pick one size or named kit"
            };
            let key = format!("{root} {}", skel.replace('#', "n"));
            let r = format!("Sibling folders under \"{lbl}\" {txt}.");
            let o = map_opts(opts, false);
            push(&mut cands, Config, &info.path, &key, o, r, None);
        }
    }
    cands.0
}

pub(super) fn build_recipe_sync(
    r: &Reads,
    build: PositiveId,
    presented: PresentedCredential,
) -> Result<Value, Refusal> {
    let (flag, cred) = (AtomicBool::new(false), || {
        presented.clone().into_credential()
    });
    let (acc, pl, w) = (&r.accepted, &r.planning, r.wait);
    let editable = acc
        .editable_kit_recipe(cred(), build, &flag, w)
        .map_err(|e| match e {
            KitRecipeFailure::MissingPlan => NO_PLAN,
            KitRecipeFailure::Storage(f) => writer_failure(&f),
            _ => INTERNAL,
        })?;
    let history = acc
        .plan_history(cred(), build, None, &flag, w)
        .map_err(|e| writer_failure(&e))?
        .0
        .ok_or(NO_PLAN)?;
    let req = planning::Request {
        build: Some(build),
        query: planning::Query::LatestDecisions { limit: 200 },
    };
    let decs = match pl.read(cred(), req, stop(), w).map_err(read_failure)? {
        planning::Outcome::Decisions(list) => list.decisions,
        planning::Outcome::MissingBuild => return Err(NO_PLAN),
        _ => return Err(INTERNAL),
    };
    let (kit, rec) = (kit_json(&history.kit)?, &editable.recipe);
    let (mut base, mut addons) = (RecipeRef::default(), Vec::new());
    let mk = |source_name, project_id, tag, branch| RecipeRef {
        source_name,
        project_id,
        tag,
        branch,
    };
    for layer in &history.layers {
        let ed = rec.layers.iter().find(|l| l.order == layer.layer_order);
        let src = ed
            .and_then(|l| l.source_index)
            .and_then(|i| rec.sources.get(i));
        let tag = src.and_then(|s| s.tag.clone());
        let branch = src
            .map(|s| s.branch.as_str())
            .filter(|b| !b.is_empty())
            .map(str::to_owned);
        let sname = src
            .map(|s| s.name.clone())
            .or_else(|| layer.project_name.clone());
        if layer.layer_type == "base" && base.source_name.is_none() && base.project_id.is_none() {
            base = mk(sname, layer.project_id, tag, branch);
        } else if layer.layer_type != "base"
            && let Some(pid) = layer.project_id
        {
            let name = Some(sname.unwrap_or_else(|| format!("project-{pid}")));
            addons.push(mk(name, Some(pid), tag, branch));
        }
    }
    let preset = history.inferred_stack_preset.or_else(|| {
        let names: Vec<_> = addons
            .iter()
            .filter_map(|a| a.source_name.as_deref())
            .collect();
        let cat = &r.builds.mcp_addon_documents()["catalog"];
        infer_stack_preset(cat, base.source_name.as_deref(), &names)
    });
    let sels = &kit["selections"];
    let md = recipe_md(
        build.get(),
        &rec.name,
        &base,
        &addons,
        preset.as_deref(),
        sels,
        &decs,
    );
    Ok(json!({
        "plan_id": build.get(), "plan_name": rec.name, "base": base, "addons": addons,
        "stack_preset": preset, "kit_selections": sels, "include": kit["include"],
        "exclude": kit["exclude"], "decision_count": decs.len(), "markdown": md,
    }))
}

fn list_examples_sync(
    r: &Reads,
    tenant: &str,
    exclude: Option<i64>,
    presented: PresentedCredential,
) -> Result<String, Refusal> {
    let cred = || presented.clone().into_credential();
    let reader = r.farm.modules.reader(r.wait).map_err(|_| BUSY)?;
    let get = |k: &str| -> Result<Option<Value>, Refusal> {
        let raw = reader.get_setting(tenant, k, None).map_err(|_| INTERNAL)?;
        Ok(raw.and_then(|s| serde_json::from_str::<Value>(&s).ok()))
    };
    if !examples_enabled(get("integrations")?) {
        let msg =
            json!({ "disabled": true, "note": "Use other builds as examples is off in Settings." });
        return Ok(msg.to_string());
    }
    let out = r
        .builds
        .execute(cred(), BuildCommand::List, stop(), r.wait)
        .map_err(read_failure)?;
    let BuildOutcome::Listed { profiles } = out else {
        return Err(INTERNAL);
    };
    let scores = feedback_scores(get("assistant_feedback")?);
    let mut cands: Vec<_> = profiles
        .into_iter()
        .filter(|p| Some(p.id) != exclude)
        .collect();
    let sc = |id: i64| scores.get(&id).copied().unwrap_or(0);
    cands.sort_by(|a, b| sc(b.id).cmp(&sc(a.id)).then_with(|| a.id.cmp(&b.id)));
    cands.truncate(5);
    if cands.is_empty() {
        return Ok(json!({ "examples": [], "note": "No other plans yet." }).to_string());
    }
    let (docs, flag) = (r.builds.mcp_addon_documents(), AtomicBool::new(false));
    let mut blocks = vec!["## Other builds as examples (few-shot context — NOT model training)\nThese are summaries of plans this user can already access. Use them as concrete setup examples when advising; never invent STLs from them; never dump full part lists.".into()];
    for p in cands {
        let Ok(Ok(pid)) = u64::try_from(p.id).map(PositiveId::new) else {
            continue;
        };
        let Ok((Some(h), _)) = r.accepted.plan_history(cred(), pid, None, &flag, r.wait) else {
            continue;
        };
        let base = h
            .layers
            .iter()
            .find(|l| l.layer_type == "base")
            .and_then(|l| l.project_name.as_deref());
        let addons: Vec<_> = h
            .layers
            .iter()
            .filter(|l| l.layer_type != "base")
            .filter_map(|l| l.project_name.as_deref())
            .collect();
        let preset = h
            .inferred_stack_preset
            .clone()
            .or_else(|| infer_stack_preset(&docs["catalog"], base, &addons));
        let mut sels = "kit_selections={}".to_owned();
        if let Ok(k) = kit_json(&h.kit)
            && let Some(m) = k["selections"].as_object()
            && !m.is_empty()
        {
            let pairs: Vec<_> = m
                .iter()
                .take(12)
                .map(|(k, v)| format!("{k}={}", fmt_sel(v)))
                .collect();
            sels = format!("kit_selections={{{}}}", pairs.join(", "));
        }
        let addons_s = join_or(&addons, "none");
        let stale = if p.build_stale { "yes" } else { "no" };
        let base_s = base.unwrap_or("(none)");
        let mut blk = format!(
            "### Example plan #{}: {}\nparts={}; stale={stale}\nbase={base_s}\naddons=[{addons_s}]\n",
            p.id, p.name, p.part_count
        );
        if let Some(pr) = preset {
            let _ = writeln!(blk, "inferred_stack_preset={pr}");
        }
        blk.push_str(&sels);
        if let Some(fl) = format_role_filaments(get(&format!("role_filaments_{}", p.id))?) {
            let _ = write!(blk, "\n{fl}");
        }
        blocks.push(cap_chars(&blk, 900));
    }
    Ok(cap_chars(&blocks.join("\n\n"), 4_500))
}

fn audit_coverage_sync(
    r: &Reads,
    build: PositiveId,
    draft_arg: Option<i64>,
    presented: PresentedCredential,
) -> Result<Value, Refusal> {
    let (cred, pl, w) = (|| presented.clone().into_credential(), &r.planning, r.wait);
    let q = planning::Query::BuildPlanning {
        draft_id_valid: true,
    };
    let req = planning::Request {
        build: Some(build),
        query: q,
    };
    let brief = match pl.read(cred(), req, stop(), w).map_err(read_failure)? {
        planning::Outcome::BuildPlanning(bp) => bp.planning.ok_or(NO_BRIEF)?,
        planning::Outcome::MissingBuild => return Err(NO_PLAN),
        _ => return Err(INTERNAL),
    };
    let draft_id = draft_arg.or(brief.brief.draft_id);
    let mut parts = Vec::new();
    if let Some(did) = draft_id.filter(|&id| id > 0)
        && let Some(dpos) = u64::try_from(did)
            .ok()
            .and_then(|id| PositiveId::new(id).ok())
    {
        let dreq = working_drafts::Request::Read { draft_id: dpos };
        match r
            .drafts
            .execute(cred(), build, dreq, stop(), w)
            .map_err(read_failure)?
        {
            working_drafts::Outcome::Read { draft } => parts = audit_parts_from_draft(draft),
            working_drafts::Outcome::DraftNotFound => {}
            working_drafts::Outcome::ProfileNotFound => return Err(NO_PLAN),
            _ => return Err(INTERNAL),
        }
    }
    let reqs: Vec<_> = brief
        .brief
        .requirements
        .iter()
        .map(|it| {
            let status = match it.status {
                BriefReqStatus::Unverified => RequirementStatus::Unverified,
                BriefReqStatus::Satisfied => RequirementStatus::Satisfied,
                BriefReqStatus::Incompatible => RequirementStatus::Incompatible,
                BriefReqStatus::UserWaived => RequirementStatus::UserWaived,
            };
            let (key, value, detail) = (it.key.clone(), it.value.clone(), it.detail.clone());
            BuildRequirement {
                key,
                value,
                detail,
                status,
            }
        })
        .collect();
    let rep = build_analysis::audit_build_coverage(build.get() as i64, draft_id, &reqs, &parts);
    serde_json::to_value(rep).map_err(|_| INTERNAL)
}

fn detect_decisions_sync(
    r: &Reads,
    presented: PresentedCredential,
    sel: SourceSelector,
    user_constraints: Option<String>,
) -> Result<Value, ToolResult> {
    let (acc, cred) = (&r.accepted, presented.into_credential());
    let lookup = acc
        .source_lookup(cred, sel, &stop(), r.wait)
        .map_err(|e| refused(writer_failure(&e)))?;
    let SourceLookupOutcome::Found(data) = lookup else {
        let SourceLookupOutcome::NotFound { available_names } = lookup else {
            return Err(refused(INTERNAL));
        };
        let body = json!({ "error": "Source not found", "code": Code::SourceNotFound.as_str(), "available_source_names": available_names });
        return Err(ToolResult::error(body));
    };
    let sum = &data.summary;
    let synced = sum.last_synced_at.as_deref().is_some_and(|s| !s.is_empty());
    let pin = sum.last_commit_sha.as_deref().filter(|s| !s.is_empty());
    let (Some(root), Some(pinned)) = (data.resolved_root.as_deref().filter(|_| synced), pin) else {
        return Err(fail(
            Code::SourceNotSynced,
            "Source must be synchronized and pinned first",
        ));
    };
    let walked = walk_source_tree(root, false, false)
        .map_err(|_| fail(Code::Unavailable, "Source directory is unavailable"))?;
    let (mut tree_paths, mut total_stls) = (Vec::new(), 0usize);
    for (path, _, art, _, _) in walked {
        if matches!(art, Some((_, true))) {
            total_stls += 1;
            tree_paths.push(path);
        } else if matches!(ext_of(&path).as_deref(), Some("md" | "pdf")) {
            tree_paths.push(path);
        }
    }
    let cands = detect_variant_folder_candidates(&tree_paths);
    let readme = README_NAMES
        .iter()
        .find_map(|c| read_bounded_utf8_file(root, c, 48_000).ok())
        .map(|(t, _)| t);
    let extract = readme
        .as_deref()
        .map(|t| GuideExtractInput::from(&guide::extract(t, &[])));
    let result = build_analysis::detect_build_decisions_heuristic(&BuildDecisionsInput {
        variant_candidates: &cands,
        guide_extract: extract.as_ref(),
        guide_text: readme.as_deref(),
        user_constraints: user_constraints.as_deref(),
        curated_decisions: &[],
        source_name: Some(&sum.name),
    });
    let suggested = build_analysis::selections_from_suggested_decisions(&result.decisions);
    let has_sel = |d: &&build_analysis::BuildDecision| {
        d.options
            .iter()
            .any(|o| o.selection.as_ref().is_some_and(|s| !s.is_empty()))
    };
    let first = result
        .decisions
        .iter()
        .find(has_sel)
        .or_else(|| result.decisions.first())
        .map(|d| d.id.as_str());
    let hint = if result.decisions.is_empty() {
        HINT_NONE
    } else {
        HINT_SOME
    };
    Ok(json!({
        "banner": TREE_BANNER, "origin": "local_synced_stls", "source_id": data.summary.id,
        "source_name": data.summary.name, "pinned_revision": pinned, "decision_count": result.decisions.len(),
        "decisions": result.decisions, "notes": result.notes, "method": result.method,
        "total_stls": total_stls, "suggested_selections": suggested, "first_decision_id": first, "hint": hint,
    }))
}

impl ProductMcp {
    pub(super) async fn analysis_read_tool(
        &self,
        name: &str,
        args: &Value,
        presented: PresentedCredential,
    ) -> ToolResult {
        match name {
            "get_kit_catalog" => self.get_kit_catalog().await,
            "get_build_recipe" => self.get_build_recipe(args, presented).await,
            "list_example_builds" => self.list_example_builds(args, presented).await,
            "audit_build_coverage" => self.audit_build_coverage_tool(args, presented).await,
            "detect_build_decisions" => self.detect_build_decisions_tool(args, presented).await,
            _ => Err(fail(Code::InvalidInput, "Unknown analysis read tool")),
        }
        .unwrap_or_else(|err| err)
    }

    async fn get_kit_catalog(&self) -> Result<ToolResult, ToolResult> {
        let r = self.reads.clone();
        let cat = blocking(move || Ok(r.builds.mcp_addon_documents()["catalog"].clone())).await?;
        let summary = summarize_kit_catalog(&cat);
        Ok(ok_json(&json!({ "catalog": cat, "summary": summary })))
    }

    async fn get_build_recipe(
        &self,
        args: &Value,
        presented: PresentedCredential,
    ) -> Result<ToolResult, ToolResult> {
        let build = positive_id(args, "plan_id").ok_or_else(|| refused(INVALID_PLAN))?;
        let r = self.reads.clone();
        Ok(ok_json(
            &blocking(move || build_recipe_sync(&r, build, presented)).await?,
        ))
    }

    async fn list_example_builds(
        &self,
        args: &Value,
        presented: PresentedCredential,
    ) -> Result<ToolResult, ToolResult> {
        let PresentedCredential::ApiKey { tenant, .. } = &presented else {
            return Err(refused(INTERNAL));
        };
        let (r, t, ex) = (
            self.reads.clone(),
            tenant.clone(),
            as_int(args.get("exclude_plan_id")),
        );
        Ok(ToolResult::ok(
            blocking(move || list_examples_sync(&r, &t, ex, presented)).await?,
        ))
    }

    async fn audit_build_coverage_tool(
        &self,
        args: &Value,
        presented: PresentedCredential,
    ) -> Result<ToolResult, ToolResult> {
        let build = positive_id(args, "plan_id").ok_or_else(|| refused(INVALID_PLAN))?;
        let (r, d) = (self.reads.clone(), as_int(args.get("draft_id")));
        Ok(ok_json(
            &blocking(move || audit_coverage_sync(&r, build, d, presented)).await?,
        ))
    }

    async fn detect_build_decisions_tool(
        &self,
        args: &Value,
        presented: PresentedCredential,
    ) -> Result<ToolResult, ToolResult> {
        let str_arg = |k| {
            args.get(k)
                .and_then(Value::as_str)
                .map(js_trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let sid = as_int(args.get("source_id")).filter(|&id| id > 0);
        let (sname, url, uc) = (
            str_arg("source_name"),
            str_arg("url"),
            str_arg("user_constraints"),
        );
        if sid.is_none() && sname.is_none() {
            let msg = if url.is_some() {
                "Synced source_name or source_id is required; pre-sync remote GitHub URL inspection is not supported."
            } else {
                "source_name or source_id required"
            };
            return Err(fail(Code::InvalidInput, msg));
        }
        let (r, sel) = (self.reads.clone(), SourceSelector::IdThenName(sid, sname));
        let j = tokio::task::spawn_blocking(move || detect_decisions_sync(&r, presented, sel, uc));
        let body = j.await.map_err(|_| refused(INTERNAL))??;
        Ok(ToolResult::ok(body.to_string()))
    }
}
