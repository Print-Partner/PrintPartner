//! Source category and naming preview/proposal MCP tools (GRE-2066).

use super::{
    ProductMcp,
    pending_actions::Decision,
    reads::as_int,
    write_result::{Code, Refusal, writer_failure},
};
use crate::loopback::PresentedCredential;
use pp_services::mcp_domain::{ProposedAction, ToolResult};
use pp_storage::{
    WriterFailure,
    auth::{AuthFailure, Secret},
    catalog::{
        CatalogFailure, NamingCommand, NamingOverride, NamingProfile, Outcome,
        Request as CatalogRequest, Role, RoleId, SourceCatalogClient, SourcePatch, SourceSummary,
    },
    pending_actions::StagedBy,
    read_model::views::js_trim,
};
use serde_json::{Map, Value, json};
use std::{collections::HashMap, sync::atomic::AtomicBool};

pub(super) const READ_TOOLS: [&str; 2] = ["list_source_categories", "preview_source_naming"];
pub(super) const PROPOSE_TOOLS: [&str; 5] = [
    "propose_set_source_category",
    "propose_create_source_category",
    "propose_rename_source_category",
    "propose_delete_source_category",
    "propose_update_source_naming",
];

const MAX_DEPTH: usize = 8;
const MAX_TEXT: usize = 512;
const MAX_CATS: usize = 500;
const MAX_PREVIEW_PATHS: usize = 200;
const MAX_PATH_BYTES: usize = 4096;
const UNKNOWN_MSG: &str =
    "The result is unknown. Check Sources and categories before proposing again.";

struct CatEdit {
    cats: Vec<String>,
    reps: HashMap<String, Option<String>>,
}
enum MoveResult {
    Unchanged(String),
    Changed(String, CatEdit),
}
enum CatStep {
    Propose(ProposedAction, Vec<String>),
    Unchanged(Value),
}
type CatErr = (Code, String);

fn fail(code: Code, msg: impl Into<String>) -> ToolResult {
    ToolResult::error(json!({ "error": msg.into(), "code": code.as_str() }))
}
fn fail_kv(code: Code, msg: impl Into<String>, k: &str, v: Value) -> ToolResult {
    let mut b = json!({ "error": msg.into(), "code": code.as_str() });
    b[k] = v;
    ToolResult::error(b)
}
fn ref_err(r: Refusal) -> ToolResult {
    fail(r.code, r.detail)
}
fn check_str(raw: &str, field: &str, max: usize) -> Result<(), ToolResult> {
    if raw.len() > max {
        let msg = format!("{field} exceeds {max} bytes.");
        return Err(fail(Code::InvalidInput, msg));
    }
    if raw.chars().any(char::is_control) {
        let msg = format!("{field} contains control characters.");
        return Err(fail(Code::InvalidInput, msg));
    }
    Ok(())
}
fn opt_str<'a>(args: &'a Value, key: &str) -> Result<Option<&'a str>, ToolResult> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => check_str(s, key, MAX_TEXT).map(|()| Some(s.as_str())),
        Some(_) => Err(fail(Code::InvalidInput, format!("{key} must be a string."))),
    }
}
fn req_cat_path(args: &Value) -> Result<&str, ToolResult> {
    opt_str(args, "path")?
        .filter(|p| !norm_cat(p).is_empty())
        .ok_or_else(|| fail(Code::InvalidInput, "path required"))
}
fn segs(path: &str) -> Vec<&str> {
    path.split('/')
        .map(js_trim)
        .filter(|s| !s.is_empty())
        .collect()
}
fn norm_cat(raw: &str) -> String {
    segs(raw).join("/")
}
fn parent_of(path: &str) -> Option<&str> {
    path.rsplit_once('/').map(|(p, _)| p)
}
fn leaf_of(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}
fn within(path: &str, anc: &str) -> bool {
    let (c, p) = (segs(path), segs(anc));
    !p.is_empty() && c.len() >= p.len() && p.iter().zip(&c).all(|(a, b)| a.eq_ignore_ascii_case(b))
}
fn under_count(sources: &[SourceSummary], path: &str) -> usize {
    sources
        .iter()
        .filter(|s| within(s.category.as_deref().unwrap_or(""), path))
        .count()
}
fn find_cat<'a>(cats: &'a [String], raw: &str) -> Option<&'a str> {
    let w = norm_cat(raw);
    (!w.is_empty())
        .then(|| {
            cats.iter()
                .find(|p| p.eq_ignore_ascii_case(&w))
                .map(String::as_str)
        })
        .flatten()
}
fn check_depth(path: &str) -> Result<(), CatErr> {
    if segs(path).len().saturating_sub(1) > MAX_DEPTH {
        let msg = format!("Category path exceeds {} segments.", MAX_DEPTH + 1);
        return Err((Code::InvalidInput, msg));
    }
    Ok(())
}
fn cat_unknown(raw: &str) -> CatErr {
    let d = norm_cat(raw);
    let shown = if d.is_empty() { raw } else { &d };
    (Code::CategoryNotFound, format!("Unknown category: {shown}"))
}
fn cat_tree(paths: &[String], parent: Option<&str>) -> Vec<Value> {
    let plow = parent.map(str::to_lowercase);
    paths.iter().filter(|p| parent_of(p).map(str::to_lowercase) == plow).map(|p| {
        json!({"path":p,"name":leaf_of(p),"depth":p.matches('/').count(),"parent":parent_of(p),"children":cat_tree(paths,Some(p))})
    }).collect()
}

fn summarize_cats(cats: &[String], sources: &[SourceSummary]) -> Value {
    let (mut direct, mut uncat) = (HashMap::<String, usize>::new(), 0usize);
    for s in sources {
        let p = norm_cat(s.category.as_deref().unwrap_or(""));
        if p.is_empty() {
            uncat += 1;
        } else {
            *direct.entry(p.to_lowercase()).or_default() += 1;
        }
    }
    let rows: Vec<Value> = cats.iter().map(|p| json!({
        "path":p,"name":leaf_of(p),"parent":parent_of(p),"depth":p.matches('/').count(),
        "sources":direct.get(&p.to_lowercase()).copied().unwrap_or(0),"sources_including_subcategories":under_count(sources,p),
    })).collect();
    json!({"separator":"/","note":"Categories nest as \"/\"-separated paths; a Source stores one full path.","categories":rows,"tree":cat_tree(cats,None),"uncategorized_sources":uncat})
}

fn add_cat(cats: &[String], raw: &str) -> Result<CatEdit, CatErr> {
    let path = norm_cat(raw);
    if path.is_empty() {
        return Err((Code::BlankName, "Category name is required".into()));
    }
    check_depth(&path)?;
    if find_cat(cats, &path).is_some() {
        return Err((Code::NameTaken, format!("Category already exists: {path}")));
    }
    let (s, mut next) = (segs(&path), cats.to_vec());
    for i in 1..=s.len() {
        let step = s[..i].join("/");
        if find_cat(&next, &step).is_some() {
            continue;
        }
        if next.len() >= MAX_CATS {
            return Err((
                Code::InvalidInput,
                format!("Library cannot exceed {MAX_CATS} categories."),
            ));
        }
        let at = parent_of(&step)
            .and_then(|par| next.iter().rposition(|e| within(e, par)).map(|k| k + 1))
            .unwrap_or(next.len());
        next.insert(at, step);
    }
    Ok(CatEdit {
        cats: next,
        reps: HashMap::new(),
    })
}

fn move_cat(
    cats: &[String],
    raw: &str,
    new_name: Option<&str>,
    new_parent: Option<&str>,
) -> Result<MoveResult, CatErr> {
    let path = find_cat(cats, raw)
        .map(str::to_owned)
        .ok_or_else(|| cat_unknown(raw))?;
    let name = match new_name.map(|r| (r, js_trim(r))) {
        None => leaf_of(&path).to_owned(),
        Some((_, "")) => return Err((Code::BlankName, "Category names cannot be empty".into())),
        Some((r, t)) if segs(t).len() > 1 || r.contains('/') => {
            let m = "new_name is a single name — use new_parent to move a category";
            return Err((Code::InvalidInput, m.into()));
        }
        Some((_, t)) => t.to_owned(),
    };
    let parent = match new_parent.map(norm_cat) {
        None => parent_of(&path).map(str::to_owned),
        Some(n) if n.is_empty() => None,
        Some(n) => {
            let msg = format!("Unknown parent category: {n}");
            Some(
                find_cat(cats, &n)
                    .ok_or((Code::CategoryNotFound, msg))?
                    .to_owned(),
            )
        }
    };
    let target = parent.map_or_else(|| name.clone(), |p| format!("{p}/{name}"));
    check_depth(&target)?;
    if target.eq_ignore_ascii_case(&path) {
        return Ok(MoveResult::Unchanged(path));
    }
    if within(&target, &path) {
        return Err((
            Code::InvalidInput,
            format!("Cannot move “{path}” inside itself"),
        ));
    }
    if find_cat(cats, &target).is_some() {
        return Err((
            Code::NameTaken,
            format!("Category already exists: {target}"),
        ));
    }
    let (plen, tsegs) = (segs(&path).len(), segs(&target));
    let (mut reps, mut next) = (HashMap::new(), Vec::with_capacity(cats.len()));
    for c in cats {
        if !within(c, &path) {
            next.push(c.clone());
            continue;
        }
        let moved: Vec<_> = tsegs
            .iter()
            .copied()
            .chain(segs(c).into_iter().skip(plen))
            .collect();
        let moved = moved.join("/");
        check_depth(&moved)?;
        reps.insert(c.clone(), Some(moved.clone()));
        next.push(moved);
    }
    Ok(MoveResult::Changed(path, CatEdit { cats: next, reps }))
}

fn delete_cat(
    cats: &[String],
    raw: &str,
    reassign: Option<&str>,
) -> Result<(String, CatEdit), CatErr> {
    let path = find_cat(cats, raw)
        .map(str::to_owned)
        .ok_or_else(|| cat_unknown(raw))?;
    let next: Vec<String> = cats.iter().filter(|c| !within(c, &path)).cloned().collect();
    if next.is_empty() {
        return Err((Code::InvalidInput, "Keep at least one category".into()));
    }
    let mut reps = HashMap::new();
    if let Some(w) = reassign.map(norm_cat).filter(|w| !w.is_empty()) {
        let target = find_cat(&next, &w).map(str::to_owned).ok_or_else(|| {
            let c = if find_cat(cats, &w).is_some() {
                Code::InvalidInput
            } else {
                Code::CategoryNotFound
            };
            (
                c,
                format!(
                    "Cannot reassign to a category that is being deleted or does not exist: {w}"
                ),
            )
        })?;
        reps.insert(path.clone(), Some(target));
    }
    Ok((path, CatEdit { cats: next, reps }))
}

fn fold_sep(value: &str, keep_space: bool) -> String {
    let (mut out, mut sp) = (String::new(), false);
    for ch in js_trim(value).to_lowercase().chars() {
        if ch.is_whitespace() || ch == '_' || ch == '-' {
            sp = keep_space && !out.is_empty();
        } else {
            if std::mem::take(&mut sp) {
                out.push(' ');
            }
            out.push(ch);
        }
    }
    out
}

fn resolve_src<'a>(
    sources: &'a [SourceSummary],
    args: &Value,
) -> Result<&'a SourceSummary, ToolResult> {
    let names = || json!(sources.iter().map(|s| &s.name).collect::<Vec<_>>());
    let miss = |m: String| fail_kv(Code::SourceNotFound, m, "available_source_names", names());
    if let Some(id) = as_int(args.get("source_id")) {
        return sources
            .iter()
            .find(|s| s.id == id)
            .ok_or_else(|| miss(format!("Source not found: {id}")));
    }
    let needle = opt_str(args, "source_name")?
        .map(js_trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| fail(Code::SourceNotFound, "source_id or source_name required"))?;
    let (low, cmp, norm) = (
        needle.to_lowercase(),
        fold_sep(needle, false),
        fold_sep(needle, true),
    );
    sources
        .iter()
        .find(|s| s.name == needle)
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
        .ok_or_else(|| miss(format!("Source not found: \"{needle}\".")))
}

fn merge_naming(
    mut base: NamingProfile,
    ov: NamingOverride,
) -> Result<NamingProfile, &'static str> {
    if let Some(roles) = ov.roles {
        if roles.is_empty() {
            return Err("Empty roles override");
        }
        let mut seen = Vec::new();
        for role in roles {
            if seen.contains(&role.id) {
                return Err("Duplicate role override");
            }
            seen.push(role.id);
            let idx = if let Some(i) = base.roles.iter().position(|r| r.id == role.id) {
                i
            } else {
                let lbl = match role.id {
                    RoleId::Primary => "primary",
                    RoleId::Accent => "accent",
                    RoleId::Clear => "clear",
                    RoleId::Opaque => "opaque",
                };
                base.roles.push(Role {
                    id: role.id,
                    label: lbl.into(),
                    markers: vec![],
                });
                base.roles.len() - 1
            };
            if let Some(l) = role.label {
                base.roles[idx].label = l;
            }
            if let Some(m) = role.markers {
                base.roles[idx].markers = m;
            }
        }
    }
    if let Some(q) = ov.quantity {
        base.quantity.regex = q.regex.unwrap_or(base.quantity.regex);
        base.quantity.default = q.default.unwrap_or(base.quantity.default);
    }
    if let Some(s) = ov.slug {
        base.slug.strip_markers = s.strip_markers.unwrap_or(base.slug.strip_markers);
        base.slug.strip_quantity = s.strip_quantity.unwrap_or(base.slug.strip_quantity);
    }
    if let Some(r) = ov.folder_rules {
        base.folder_rules = r;
    }
    if let Some(o) = ov.export_role_order {
        base.export_role_order = o;
    }
    Ok(base)
}

fn catalog_refusal(error: anyhow::Error) -> Refusal {
    let busy = || {
        Refusal::new(
            Code::Unavailable,
            "Storage is busy. Nothing was written; try again.",
        )
    };
    let unauth = || Refusal::new(Code::Unauthorized, "The API key was not accepted.");
    if let Some(f) = error.downcast_ref::<WriterFailure>() {
        return writer_failure(f);
    }
    if let Some(f) = error.downcast_ref::<AuthFailure>() {
        return match f {
            AuthFailure::QueueFull | AuthFailure::Stopped => busy(),
            AuthFailure::CommitUnknown => Refusal::new(Code::OutcomeUnknown, UNKNOWN_MSG),
            _ => unauth(),
        };
    }
    if let Some(f) = error.downcast_ref::<CatalogFailure>() {
        return match f {
            CatalogFailure::NotFound => Refusal::new(Code::SourceNotFound, "Source not found."),
            _ => Refusal::new(
                Code::InvalidInput,
                "The Source category or naming input is invalid.",
            ),
        };
    }
    match error.to_string().as_str() {
        "Authentication required" | "Invalid session" => unauth(),
        "Writer queue full"
        | "Storage stopped"
        | "Cancelled before admission"
        | "Writer admission poisoned"
        | "Writer stopped without catalog result" => busy(),
        "Source not found" => Refusal::new(Code::SourceNotFound, "Source not found."),
        _ => Refusal::new(Code::Internal, "Storage failed. Nothing was written."),
    }
}

fn parse_ov(v: &Value) -> Result<NamingOverride, ToolResult> {
    if !v.is_object() {
        return Err(fail(Code::InvalidInput, "profile must be an object."));
    }
    serde_json::from_value(v.clone())
        .map_err(|e| fail(Code::InvalidInput, format!("Invalid naming profile: {e}")))
}

fn run_data(client: &SourceCatalogClient, req: CatalogRequest) -> Result<Value, Refusal> {
    match client.execute(req).map_err(catalog_refusal)? {
        Outcome::Data(v) => Ok(v),
        _ => Err(Refusal::new(Code::Internal, "Unexpected catalog outcome.")),
    }
}

fn run_preview(
    client: &SourceCatalogClient,
    relative_path: String,
    pv: Option<&Value>,
) -> Result<Value, ToolResult> {
    let profile = pv.map(parse_ov).transpose()?;
    let outcome = client
        .execute(CatalogRequest::PreviewNaming {
            relative_path,
            profile,
        })
        .map_err(|e| {
            let detail = e.downcast_ref::<CatalogFailure>().map(ToString::to_string);
            let r = catalog_refusal(e);
            match detail {
                Some(msg) if r.code == Code::InvalidInput => fail(r.code, msg),
                _ => ref_err(r),
            }
        })?;
    let Outcome::Preview(p) = outcome else {
        return Err(fail(Code::Internal, "Unexpected naming preview outcome."));
    };
    serde_json::to_value(p).map_err(|_| fail(Code::Internal, "Preview serialization failed."))
}

fn global_naming(client: &SourceCatalogClient) -> Result<Value, ToolResult> {
    run_data(client, CatalogRequest::GetGlobalNaming {}).map_err(ref_err)
}

fn validate_merged_naming(client: &SourceCatalogClient, pv: &Value) -> Result<Value, ToolResult> {
    let global: NamingProfile = serde_json::from_value(global_naming(client)?)
        .map_err(|_| fail(Code::Internal, "Stored global naming profile is invalid."))?;
    let merged = merge_naming(global, parse_ov(pv)?).map_err(|m| fail(Code::InvalidInput, m))?;
    // Validate regex and field constraints through storage without mutating anything.
    run_preview(client, String::new(), Some(pv))?;
    serde_json::to_value(merged)
        .map_err(|_| fail(Code::Internal, "Naming profile serialization failed."))
}

fn resolve_preview_profile(
    client: &SourceCatalogClient,
    pv: Option<Value>,
    sid: Option<i64>,
) -> Result<(Value, Option<Value>), ToolResult> {
    if let Some(pj) = pv {
        return Ok((validate_merged_naming(client, &pj)?, Some(pj)));
    }
    let Some(id) = sid else {
        return Ok((global_naming(client)?, None));
    };
    match client.execute(CatalogRequest::GetNaming { id }) {
        Ok(Outcome::Data(n)) => Ok((
            n["effective"].clone(),
            (n["use_defaults"] == false).then(|| n["override"].clone()),
        )),
        Err(e) if matches!(e.downcast_ref(), Some(CatalogFailure::NotFound)) => {
            Ok((global_naming(client)?, None))
        }
        Err(e) => Err(ref_err(catalog_refusal(e))),
        Ok(_) => Err(fail(Code::Internal, "Unexpected naming lookup outcome.")),
    }
}

fn cats_rpc(client: &SourceCatalogClient, edit: Option<CatEdit>) -> Result<Vec<String>, Refusal> {
    let req = match edit {
        None => CatalogRequest::GetCategories {},
        Some(e) => CatalogRequest::SaveCategories {
            categories: e.cats,
            replacements: e.reps,
        },
    };
    serde_json::from_value(run_data(client, req)?)
        .map_err(|_| Refusal::new(Code::Internal, "Stored Source categories are invalid."))
}

fn cat_proposal(
    cats: &[String],
    sources: &[SourceSummary],
    name: &str,
    args: &Value,
) -> Result<CatStep, ToolResult> {
    let map_err = |(c, m): CatErr| fail_kv(c, m, "categories", json!(cats));
    let mut params = Map::new();
    let (label, summary, resulting) = match name {
        "propose_create_source_category" => {
            let (e, n, p) = (
                opt_str(args, "path")?,
                opt_str(args, "name")?,
                opt_str(args, "parent")?,
            );
            let combined = e
                .map(norm_cat)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| norm_cat(&format!("{}/{}", p.unwrap_or(""), n.unwrap_or(""))));
            if combined.is_empty() {
                return Err(fail(Code::BlankName, "path (or name) required"));
            }
            let edit = add_cat(cats, &combined).map_err(map_err)?;
            let sum = parent_of(&combined).map_or_else(
                || format!("Add “{combined}” as a top-level library category."),
                |pp| format!("Add “{}” as a subcategory of “{pp}”.", leaf_of(&combined)),
            );
            params.insert("path".into(), json!(combined));
            (format!("Add category {combined}"), sum, edit.cats)
        }
        "propose_rename_source_category" => {
            let (raw, nn, np) = (
                req_cat_path(args)?,
                opt_str(args, "new_name")?,
                opt_str(args, "new_parent")?,
            );
            let (from, edit) = match move_cat(cats, raw, nn, np).map_err(map_err)? {
                MoveResult::Unchanged(c) => {
                    return Ok(CatStep::Unchanged(
                        json!({"status":"unchanged","category":c}),
                    ));
                }
                MoveResult::Changed(from, e) => (from, e),
            };
            let to = edit
                .reps
                .get(&from)
                .and_then(|v| v.as_deref())
                .unwrap_or(&from);
            params.insert("path".into(), json!(from));
            if let Some(n) = nn {
                params.insert("new_name".into(), json!(n));
            }
            if let Some(p) = np {
                params.insert("new_parent".into(), json!(p));
            }
            let (n_paths, n_src) = (edit.reps.len(), under_count(sources, &from));
            let sum = format!(
                "Rename “{from}” to “{to}”, moving {n_paths} category path(s) and {n_src} Source(s)."
            );
            (format!("Rename category {from} → {to}"), sum, edit.cats)
        }
        _ => {
            let (raw, reassign) = (req_cat_path(args)?, opt_str(args, "reassign_to")?);
            let (path, edit) = delete_cat(cats, raw, reassign).map_err(map_err)?;
            let fallback =
                || parent_of(&path).map_or_else(|| "Uncategorised".into(), |p| format!("“{p}”"));
            let dest = edit
                .reps
                .get(&path)
                .and_then(|v| v.as_deref())
                .map_or_else(fallback, |t| format!("“{t}”"));
            params.insert("path".into(), json!(path));
            if let Some(t) = reassign {
                params.insert("reassign_to".into(), json!(t));
            }
            let n_src = under_count(sources, &path);
            let sum =
                format!("Delete “{path}” and its subcategories; {n_src} Source(s) move to {dest}.");
            (format!("Delete category {path}"), sum, edit.cats)
        }
    };
    Ok(CatStep::Propose(
        ProposedAction::new(name, 0, label, &summary, params),
        resulting,
    ))
}

impl ProductMcp {
    fn catalog_client(&self, p: &PresentedCredential) -> Result<SourceCatalogClient, ToolResult> {
        match p {
            PresentedCredential::ApiKey { secret, .. } => {
                Ok(self.reads.catalog.key(Secret::new(secret.clone())))
            }
            PresentedCredential::Session(_) => {
                Err(fail(Code::Unauthorized, "The API key was not accepted."))
            }
        }
    }

    async fn read_sources(
        &self,
        p: &PresentedCredential,
    ) -> Result<(Vec<String>, Vec<SourceSummary>), ToolResult> {
        let (acc, wait, cred) = (
            self.reads.accepted.clone(),
            self.reads.wait,
            p.clone().into_credential(),
        );
        let (cats, rows) = tokio::task::spawn_blocking(move || {
            acc.source_list(cred, &AtomicBool::new(false), wait)
                .map_err(|f| ref_err(writer_failure(&f)))
        })
        .await
        .map_err(|_| fail(Code::Internal, "Source list read failed."))??;
        Ok((cats, rows.into_iter().map(|(s, _)| s).collect()))
    }

    async fn resolve_read_src(
        &self,
        p: &PresentedCredential,
        args: &Value,
    ) -> Result<(Vec<String>, SourceSummary), ToolResult> {
        let (cats, sources) = self.read_sources(p).await?;
        Ok((cats, resolve_src(&sources, args)?.clone()))
    }

    async fn stage_action(
        &self,
        action: ProposedAction,
        resulting_cats: Option<Vec<String>>,
        p: PresentedCredential,
        by: StagedBy,
    ) -> ToolResult {
        let body = match resulting_cats {
            Some(rc) => json!({"status":"proposed","note":"Not applied yet — user must confirm via Apply in the UI.","action":action.to_json(),"resulting_categories":rc}).to_string(),
            None => action.proposed_content(),
        };
        self.stage_proposal(action, p, by, ToolResult::ok(body))
            .await
    }

    pub(super) async fn source_mutation_tool(
        &self,
        name: &str,
        args: &Value,
        p: PresentedCredential,
        by: StagedBy,
    ) -> ToolResult {
        let res = match name {
            "list_source_categories" => self
                .read_sources(&p)
                .await
                .map(|(c, s)| ToolResult::ok(summarize_cats(&c, &s).to_string())),
            "preview_source_naming" => self.preview_source_naming(args, &p).await,
            "propose_set_source_category" => self.propose_set_source_category(args, p, by).await,
            "propose_create_source_category"
            | "propose_rename_source_category"
            | "propose_delete_source_category" => {
                match self
                    .read_sources(&p)
                    .await
                    .and_then(|(c, s)| cat_proposal(&c, &s, name, args))
                {
                    Ok(CatStep::Propose(action, rc)) => {
                        Ok(self.stage_action(action, Some(rc), p, by).await)
                    }
                    Ok(CatStep::Unchanged(body)) => Ok(ToolResult::ok(body.to_string())),
                    Err(e) => Err(e),
                }
            }
            "propose_update_source_naming" => self.propose_update_source_naming(args, p, by).await,
            _ => Err(fail(Code::InvalidInput, "Unknown source tool.")),
        };
        res.unwrap_or_else(|e| e)
    }

    async fn preview_source_naming(
        &self,
        args: &Value,
        p: &PresentedCredential,
    ) -> Result<ToolResult, ToolResult> {
        let raw_paths = args
            .get("paths")
            .and_then(Value::as_array)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| fail(Code::InvalidInput, "paths required"))?;
        if raw_paths.len() > MAX_PREVIEW_PATHS {
            let msg = format!("paths exceeds maximum of {MAX_PREVIEW_PATHS} entries.");
            return Err(fail(Code::InvalidInput, msg));
        }
        let paths = raw_paths
            .iter()
            .filter_map(Value::as_str)
            .map(|s| check_str(s, "paths", MAX_PATH_BYTES).map(|()| s.to_owned()))
            .collect::<Result<Vec<_>, _>>()?;
        let pv = args
            .get("profile")
            .filter(|v| !v.is_null())
            .map(|v| parse_ov(v).map(|_| v.clone()))
            .transpose()?;
        let sid = as_int(args.get("source_id")).filter(|id| *id > 0);
        let client = self.catalog_client(p)?;
        let out = tokio::task::spawn_blocking(move || -> Result<Value, ToolResult> {
            let (effective, ov) = resolve_preview_profile(&client, pv, sid)?;
            let mut results = Vec::with_capacity(paths.len());
            for path in paths {
                let mut item = run_preview(&client, path.clone(), ov.as_ref())?;
                if let Some(m) = item.as_object_mut() {
                    m.insert("path".into(), Value::String(path));
                }
                results.push(item);
            }
            Ok(json!({ "results": results, "effective": effective }))
        })
        .await
        .map_err(|_| fail(Code::Internal, "Naming preview failed."))??;
        Ok(ToolResult::ok(out.to_string()))
    }

    async fn propose_set_source_category(
        &self,
        args: &Value,
        p: PresentedCredential,
        by: StagedBy,
    ) -> Result<ToolResult, ToolResult> {
        let raw_cat = args
            .get("category")
            .and_then(Value::as_str)
            .ok_or_else(|| fail(Code::InvalidInput, "category must be a string."))?;
        check_str(raw_cat, "category", MAX_TEXT)?;
        let wanted = norm_cat(raw_cat);
        if !wanted.is_empty() {
            check_depth(&wanted).map_err(|(c, m)| fail(c, m))?;
        }
        let (cats, src) = self.resolve_read_src(&p, args).await?;
        let category = if wanted.is_empty() {
            String::new()
        } else {
            find_cat(&cats, &wanted).map(str::to_owned).ok_or_else(|| {
                let msg = format!("Unknown library category: \"{raw_cat}\". Call list_source_categories, or create it with propose_create_source_category.");
                fail_kv(Code::CategoryNotFound, msg, "categories", json!(cats))
            })?
        };
        let cur = norm_cat(src.category.as_deref().unwrap_or(""));
        if cur.eq_ignore_ascii_case(&category) {
            let body = json!({"status":"unchanged","source":{"id":src.id,"name":src.name},"category":(!category.is_empty()).then_some(&category)});
            return Ok(ToolResult::ok(body.to_string()));
        }
        let sname = &src.name;
        let cur_lbl = if cur.is_empty() {
            "Uncategorised"
        } else {
            &cur
        };
        let (label, summary) = if category.is_empty() {
            (
                format!("Uncategorise {sname}"),
                format!("Clear the Library category on “{sname}” (currently {cur_lbl})."),
            )
        } else {
            (
                format!("File {sname} under {category}"),
                format!(
                    "Move Library Source “{sname}” from {cur_lbl} to “{category}”. Organizational only."
                ),
            )
        };
        let params = Map::from_iter([
            ("source_id".into(), json!(src.id)),
            ("source_name".into(), json!(src.name)),
            ("category".into(), json!(category)),
        ]);
        let act = ProposedAction::new("propose_set_source_category", 0, label, &summary, params);
        Ok(self.stage_action(act, None, p, by).await)
    }

    async fn propose_update_source_naming(
        &self,
        args: &Value,
        p: PresentedCredential,
        by: StagedBy,
    ) -> Result<ToolResult, ToolResult> {
        let (_, src) = self.resolve_read_src(&p, args).await?;
        let use_defaults = args.get("use_defaults") == Some(&Value::Bool(true));
        let merged = if use_defaults {
            None
        } else {
            let raw = args
                .get("profile")
                .filter(|v| v.is_object())
                .ok_or_else(|| fail(Code::InvalidInput, "use_defaults or profile required"))?;
            parse_ov(raw)?;
            let (client, pj) = (self.catalog_client(&p)?, raw.clone());
            Some(
                tokio::task::spawn_blocking(move || validate_merged_naming(&client, &pj))
                    .await
                    .map_err(|_| fail(Code::Internal, "Naming validation failed."))??,
            )
        };
        let mut params = Map::from_iter([
            ("source_id".into(), json!(src.id)),
            ("use_defaults".into(), json!(use_defaults)),
        ]);
        if let Some(prof) = merged {
            params.insert("profile".into(), prof);
        }
        let label = format!("update naming for {}", src.name);
        let act = ProposedAction::new(
            "propose_update_source_naming",
            0,
            label,
            "Apply the reviewed Source naming rules.",
            params,
        );
        Ok(self.stage_action(act, None, p, by).await)
    }

    pub(super) async fn confirm_source_mutation(
        &self,
        action: ProposedAction,
        p: PresentedCredential,
    ) -> Decision {
        let Ok(client) = self.catalog_client(&p) else {
            return Decision::confirmed(
                Refusal::new(Code::Unauthorized, "The API key was not accepted.").confirmation(),
            );
        };
        match tokio::task::spawn_blocking(move || apply_mutation(&client, &action)).await {
            Ok(Ok(result)) => Decision::confirmed(json!({ "ok": true, "result": result })),
            Ok(Err(r)) if r.code == Code::OutcomeUnknown => Decision::unknown(UNKNOWN_MSG),
            Ok(Err(r)) => Decision::confirmed(r.confirmation()),
            Err(_) => Decision::unknown(UNKNOWN_MSG),
        }
    }
}

fn cat_refusal(code: Code) -> Refusal {
    let msg = match code {
        Code::NameTaken => "That library category already exists.",
        Code::CategoryNotFound => "Unknown library category.",
        Code::BlankName => "Category name cannot be blank.",
        _ => "The category change is not valid for the current category tree.",
    };
    Refusal::new(code, msg)
}

fn apply_mutation(client: &SourceCatalogClient, action: &ProposedAction) -> Result<Value, Refusal> {
    let m = &action.params;
    let str_arg = |k: &str| m.get(k).and_then(Value::as_str);
    let inv = |msg: &'static str| Refusal::new(Code::InvalidProposal, msg);
    let req_path = || {
        str_arg("path")
            .filter(|p| !norm_cat(p).is_empty())
            .ok_or_else(|| inv("path is required."))
    };
    let req_sid = || {
        as_int(m.get("source_id"))
            .filter(|id| *id > 0)
            .ok_or_else(|| inv("source_id is required."))
    };
    match action.action_type.as_str() {
        "propose_set_source_category" => {
            let sid = req_sid()?;
            let wanted = norm_cat(str_arg("category").unwrap_or(""));
            let saved = if wanted.is_empty() {
                String::new()
            } else {
                find_cat(&cats_rpc(client, None)?, &wanted)
                    .map(str::to_owned)
                    .ok_or_else(|| {
                        Refusal::new(Code::CategoryNotFound, "Unknown library category.")
                    })?
            };
            let patch = SourcePatch {
                metadata: Some(Map::from_iter([("category".into(), json!(saved))])),
                ..Default::default()
            };
            let Outcome::Source(Some(src)) = client
                .execute(CatalogRequest::UpdateCatalogSource { id: sid, patch })
                .map_err(catalog_refusal)?
            else {
                return Err(Refusal::new(Code::SourceNotFound, "Source not found."));
            };
            Ok(json!({ "source": src, "category": (!saved.is_empty()).then_some(&saved) }))
        }
        "propose_create_source_category" => {
            let path = norm_cat(req_path()?);
            let edit = add_cat(&cats_rpc(client, None)?, &path).map_err(|(c, _)| cat_refusal(c))?;
            Ok(json!({ "path": path, "categories": cats_rpc(client, Some(edit))? }))
        }
        "propose_rename_source_category" => {
            let cur = cats_rpc(client, None)?;
            let (nn, np) = (str_arg("new_name"), str_arg("new_parent"));
            match move_cat(&cur, req_path()?, nn, np) {
                Ok(MoveResult::Unchanged(_)) => Ok(json!({ "renamed": {}, "categories": cur })),
                Ok(MoveResult::Changed(_, edit)) => {
                    let renamed = edit.reps.clone();
                    Ok(json!({ "renamed": renamed, "categories": cats_rpc(client, Some(edit))? }))
                }
                Err((c, _)) => Err(cat_refusal(c)),
            }
        }
        "propose_delete_source_category" => {
            let (deleted, edit) = delete_cat(
                &cats_rpc(client, None)?,
                req_path()?,
                str_arg("reassign_to"),
            )
            .map_err(|(c, _)| cat_refusal(c))?;
            Ok(json!({ "deleted": deleted, "categories": cats_rpc(client, Some(edit))? }))
        }
        "propose_update_source_naming" => {
            let sid = req_sid()?;
            let settings = if m.get("use_defaults") == Some(&Value::Bool(true)) {
                NamingCommand::UseDefaults
            } else {
                let raw = m
                    .get("profile")
                    .filter(|v| v.is_object())
                    .ok_or_else(|| inv("use_defaults or profile is required."))?;
                let profile = serde_json::from_value(raw.clone())
                    .map_err(|_| inv("Invalid naming profile proposal."))?;
                NamingCommand::Override { profile }
            };
            let naming = run_data(client, CatalogRequest::SaveNaming { id: sid, settings })?;
            Ok(json!({ "source_id": sid, "naming": naming }))
        }
        _ => Err(inv("Unknown Source mutation proposal.")),
    }
}
