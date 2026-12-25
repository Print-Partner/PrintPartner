//! Source category, naming, and Source catalog mutation MCP tools (GRE-2066, GRE-2074).

use super::{
    ProductMcp,
    pending_actions::Decision,
    positive_id,
    reads::as_int,
    write_result::{Code, Refusal, writer_failure},
};
use crate::loopback::PresentedCredential;
use pp_services::mcp_domain::{ProposedAction, ToolResult};
use pp_storage::{
    WriterFailure,
    auth::{AuthFailure, Secret},
    build_graph::{
        BuildCommand, BuildGraphClient, BuildOutcome, Failure as BuildFailure,
        ManifestOptionsCommand, ManifestOptionsOutcome, PositiveId,
    },
    catalog::{
        CatalogFailure, CreateSource, NamingCommand, NamingOverride, NamingProfile, Outcome,
        Request as CatalogRequest, Role, RoleId, SourceCatalogClient, SourcePatch, SourceSummary,
    },
    pending_actions::StagedBy,
    read_model::views::js_trim,
};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, atomic::AtomicBool},
};

pub(super) const READ_TOOLS: [&str; 2] = ["list_source_categories", "preview_source_naming"];
pub(super) const PROPOSE_TOOLS: [&str; 10] = [
    "propose_set_source_category",
    "propose_create_source_category",
    "propose_rename_source_category",
    "propose_delete_source_category",
    "propose_update_source_naming",
    "propose_add_source",
    "propose_update_source",
    "set_source_git_ref",
    "propose_source_mapping",
    "start_sync",
];

const MAX_DEPTH: usize = 8;
const MAX_TEXT: usize = 512;
const MAX_CATS: usize = 500;
const MAX_PREVIEW_PATHS: usize = 200;
const MAX_PATH_BYTES: usize = 4096;
const MAX_OPTION_VARIANTS: usize = 200;
const MAX_METADATA_BYTES: usize = 64 * 1024;
const MAX_SAFE_INT: i64 = 9_007_199_254_740_991;
const SOURCE_KINDS: [&str; 4] = ["github", "printables", "makerworld", "local"];
const PATCH_FIELDS: [&str; 9] = [
    "name",
    "url",
    "branch",
    "tag",
    "source_kind",
    "source_type",
    "role",
    "metadata",
    "metadata_version",
];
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

pub(super) fn fail(code: Code, msg: impl Into<String>) -> ToolResult {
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
fn opt_str_max<'a>(args: &'a Value, key: &str, max: usize) -> Result<Option<&'a str>, ToolResult> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => check_str(s, key, max).map(|()| Some(s.as_str())),
        Some(_) => Err(fail(Code::InvalidInput, format!("{key} must be a string."))),
    }
}
fn opt_str<'a>(args: &'a Value, key: &str) -> Result<Option<&'a str>, ToolResult> {
    opt_str_max(args, key, MAX_TEXT)
}
fn opt_trimmed(args: &Value, key: &str, max: usize) -> Result<Option<String>, ToolResult> {
    Ok(opt_str_max(args, key, max)?
        .map(js_trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned))
}
fn req_cat_path(args: &Value) -> Result<&str, ToolResult> {
    opt_str(args, "path")?
        .filter(|p| !norm_cat(p).is_empty())
        .ok_or_else(|| fail(Code::InvalidInput, "path required"))
}

fn is_gh_seg(s: &str) -> bool {
    !s.is_empty()
        && !matches!(s, "." | "..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}
fn strip_git_ext(s: &str) -> &str {
    s.len()
        .checked_sub(4)
        .filter(|&n| s[n..].eq_ignore_ascii_case(".git"))
        .map_or(s, |n| &s[..n])
}
fn parse_gh_ssh(raw: &str) -> Option<(&str, &str)> {
    let rest = raw
        .get(..15)
        .filter(|p| p.eq_ignore_ascii_case("git@github.com:"))
        .map(|_| &raw[15..])?;
    let (owner, tail) = rest.split_once('/')?;
    let repo = (!tail.contains('/')).then(|| strip_git_ext(tail))?;
    (is_gh_seg(owner) && is_gh_seg(repo)).then_some((owner, repo))
}
fn host_matches(h: &str, d: &str) -> bool {
    h == d || h.ends_with(&format!(".{d}"))
}
fn is_gh_host(h: &str) -> bool {
    h == "github.com" || h == "www.github.com"
}
fn gh_owner_repo(p: &reqwest::Url) -> Option<(&str, &str)> {
    let mut s = p.path_segments()?.filter(|x| !x.is_empty());
    Some((s.next()?, strip_git_ext(s.next()?)))
}
fn validate_source_url(
    raw: &str,
    strict: Option<&str>,
) -> Result<(), (Code, String, Option<&'static str>)> {
    let e = |m: String| (Code::InvalidUrl, m, None);
    let h = |m: String, hint: &'static str| (Code::InvalidUrl, m, Some(hint));
    if raw
        .get(..15)
        .is_some_and(|p| p.eq_ignore_ascii_case("git@github.com:"))
    {
        if matches!(strict, None | Some("github" | "git")) && parse_gh_ssh(raw).is_some() {
            return Ok(());
        }
        return Err(e(format!("Invalid GitHub SSH url: {raw}")));
    }
    let parsed = reqwest::Url::parse(raw).map_err(|_| h(format!("Invalid url: {raw}"), "Pass a GitHub / Printables / Makerworld URL, or use ingest_guide_url for product/docs pages."))?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(e(format!(
            "url must be http/https without credentials: {raw}"
        )));
    }
    let host = parsed.host_str().unwrap_or_default().to_lowercase();
    if host.is_empty() {
        return Err(e(format!("Invalid url: {raw}")));
    }
    let gh = is_gh_host(&host);
    if gh && !gh_owner_repo(&parsed).is_some_and(|(o, r)| is_gh_seg(o) && is_gh_seg(r)) {
        return Err(e(format!("Invalid GitHub owner/repo in url: {raw}")));
    }
    let known = |d: &str| host_matches(&host, d);
    match strict {
        Some("github") if !gh => Err(h(
            format!("Not a GitHub source URL (host={host})."),
            "Call ingest_guide_url for kit constraints, then detect_build_decisions on the plan's base.",
        )),
        Some(k @ ("printables" | "makerworld")) if !known(&format!("{k}.com")) => {
            Err(e(format!("url host {host} does not match source_kind={k}")))
        }
        Some("local") if !gh && !known("printables.com") && !known("makerworld.com") => Err(h(
            "Storefront/product URLs cannot be local sources.".into(),
            "Use ingest_guide_url for kit product pages.",
        )),
        _ => Ok(()),
    }
}
fn url_tool_err((c, m, h): (Code, String, Option<&'static str>)) -> ToolResult {
    match h {
        Some(hint) => fail_kv(c, m, "hint", json!(hint)),
        None => fail(c, m),
    }
}
fn source_repo_key(raw: &str) -> Option<String> {
    let t = js_trim(raw);
    if t.is_empty() {
        return None;
    }
    if let Some((o, r)) = parse_gh_ssh(t) {
        return Some(format!("github.com/{o}/{r}").to_lowercase());
    }
    if let Ok(p) = reqwest::Url::parse(t)
        && matches!(p.scheme(), "http" | "https")
        && p.host_str().is_some_and(|h| is_gh_host(&h.to_lowercase()))
        && let Some((o, r)) = gh_owner_repo(&p)
    {
        return Some(format!("github.com/{o}/{r}").to_lowercase());
    }
    Some(
        pp_services::build_url::repo_key(t)
            .map(|k| k.to_lowercase())
            .unwrap_or_else(|| t.trim_end_matches('/').to_lowercase()),
    )
}
/// The repository a Source names and, for GitHub, the ref it syncs. Two
/// Sources may share a repository when they pin different refs (GRE-480).
struct GitPin {
    repo: String,
    git_ref: Option<String>,
}
impl GitPin {
    fn of(url: &str, branch: Option<&str>, tag: Option<&str>) -> Option<Self> {
        Some(Self {
            repo: source_repo_key(url)?,
            git_ref: effective_git_ref(url, branch, tag),
        })
    }
}
/// The ref `plan_github_sync` reads: a non-blank tag wins, then the branch
/// (or a `/tree/<ref>` URL), then `main`. `None` for a non-GitHub URL.
fn effective_git_ref(url: &str, branch: Option<&str>, tag: Option<&str>) -> Option<String> {
    pp_services::sync::parse_github_url(url)?;
    let tag = tag.map(js_trim).filter(|t| !t.is_empty());
    tag.map(str::to_owned)
        .or_else(|| pp_services::sync::github_ref_name(url, branch).filter(|r| !r.is_empty()))
}
fn existing_source_for<'a>(
    sources: &'a [SourceSummary],
    name: Option<&str>,
    pin: Option<&GitPin>,
    exclude: Option<i64>,
) -> Option<&'a SourceSummary> {
    let wn = name
        .filter(|n| !js_trim(n).is_empty())
        .map(|n| fold_sep(n, false));
    sources.iter().find(|s| {
        Some(s.id) != exclude
            && (wn.as_ref().is_some_and(|w| fold_sep(&s.name, false) == *w)
                || pin.is_some_and(|w| {
                    GitPin::of(&s.url, Some(&s.branch), s.tag.as_deref())
                        .is_some_and(|x| x.repo == w.repo && x.git_ref == w.git_ref)
                }))
    })
}
fn new_source_pin(src: &CreateSource) -> Option<GitPin> {
    GitPin::of(
        src.url.as_deref()?,
        src.branch.as_deref(),
        src.tag.as_deref(),
    )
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
    pp_storage::catalog::fold_source_separators(value, keep_space)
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

const BUSY_MSG: &str = "Storage is busy. Nothing was written; try again.";
fn common_refusal(error: &anyhow::Error) -> Option<Refusal> {
    if let Some(f) = error.downcast_ref::<WriterFailure>() {
        return Some(writer_failure(f));
    }
    error.downcast_ref::<AuthFailure>().map(|f| match f {
        AuthFailure::QueueFull | AuthFailure::Stopped => Refusal::new(Code::Unavailable, BUSY_MSG),
        AuthFailure::CommitUnknown => Refusal::new(Code::OutcomeUnknown, UNKNOWN_MSG),
        _ => Refusal::new(Code::Unauthorized, "The API key was not accepted."),
    })
}
pub(super) fn catalog_refusal(error: anyhow::Error) -> Refusal {
    if let Some(r) = common_refusal(&error) {
        return r;
    }
    let r = Refusal::new;
    if let Some(f) = error.downcast_ref::<CatalogFailure>() {
        return match f {
            CatalogFailure::NotFound => r(Code::SourceNotFound, "Source not found."),
            CatalogFailure::DuplicateName(_) => {
                r(Code::NameTaken, "A Source with that name already exists.")
            }
            CatalogFailure::Referenced => r(
                Code::InvalidInput,
                "Source historical name is referenced and cannot be changed.",
            ),
            CatalogFailure::Conflict => r(
                Code::InputsChanged,
                "Source metadata changed; propose again from the current version.",
            ),
            CatalogFailure::InvalidStoredNaming => {
                r(Code::Internal, "Stored Source naming settings are invalid.")
            }
            _ => r(Code::InvalidInput, "The Source input is invalid."),
        };
    }
    match error.to_string().as_str() {
        "Authentication required" | "Invalid session" => {
            r(Code::Unauthorized, "The API key was not accepted.")
        }
        "Writer queue full"
        | "Storage stopped"
        | "Cancelled before admission"
        | "Writer admission poisoned"
        | "Writer stopped without catalog result" => r(Code::Unavailable, BUSY_MSG),
        "Source not found" => r(Code::SourceNotFound, "Source not found."),
        _ => super::write_result::read_failure(error),
    }
}
fn build_refusal(error: anyhow::Error) -> Refusal {
    if let Some(r) = common_refusal(&error) {
        return r;
    }
    match error.downcast_ref::<BuildFailure>() {
        Some(BuildFailure::QueueFull | BuildFailure::Stopped | BuildFailure::Cancelled) => {
            Refusal::new(Code::Unavailable, BUSY_MSG)
        }
        Some(BuildFailure::OutcomeUnknown) => Refusal::new(Code::OutcomeUnknown, UNKNOWN_MSG),
        Some(_) => Refusal::new(Code::Unavailable, "Build storage is unavailable."),
        None => super::write_result::read_failure(error),
    }
}
fn inv_t(m: impl Into<String>) -> ToolResult {
    fail(Code::InvalidInput, m)
}
fn inv_p(m: impl Into<String>) -> (Code, String) {
    (Code::InvalidInput, m.into())
}
fn parse_opt_plan_id(args: &Value) -> Result<Option<PositiveId>, ToolResult> {
    match args.get("plan_id") {
        None | Some(Value::Null) => Ok(None),
        Some(_) => positive_id(args, "plan_id")
            .map(Some)
            .ok_or_else(|| fail(Code::InvalidPlanId, "plan_id must be a positive integer.")),
    }
}
fn check_opt_s(raw: &str, what: &str) -> Result<String, (Code, String)> {
    let t = js_trim(raw);
    if raw.len() > MAX_TEXT || raw.chars().any(char::is_control) || t.is_empty() {
        return Err(inv_p(format!("{what} is invalid or empty.")));
    }
    Ok(t.to_owned())
}
fn parse_option_groups(raw: Option<&Value>) -> Result<Map<String, Value>, (Code, String)> {
    let Some(val) = raw.filter(|v| !v.is_null()) else {
        return Ok(Map::new());
    };
    let obj = val
        .as_object()
        .ok_or_else(|| inv_p("option_groups must be an object."))?;
    let mut out = Map::new();
    for (rg, entry) in obj {
        let g = check_opt_s(rg, "option_groups key")?;
        let clean = match entry {
            Value::String(s) => json!(check_opt_s(s, "variant")?),
            Value::Array(xs) if xs.len() <= MAX_OPTION_VARIANTS => {
                let (mut seen, mut ids) = (BTreeSet::new(), Vec::with_capacity(xs.len()));
                for x in xs {
                    let v = check_opt_s(
                        x.as_str().ok_or_else(|| inv_p("variant must be string."))?,
                        "variant",
                    )?;
                    if !seen.insert(v.clone()) {
                        return Err(inv_p("Duplicate variant id."));
                    }
                    ids.push(v);
                }
                json!(ids)
            }
            Value::Array(_) => return Err(inv_p("Too many option_groups variants.")),
            _ => return Err(inv_p("option_groups entry must be string or string array.")),
        };
        out.insert(g, clean);
    }
    Ok(out)
}
fn validate_option_groups_body(
    body: &[u8],
    groups: &Map<String, Value>,
) -> Result<(), (Code, String)> {
    if groups.is_empty() {
        return Ok(());
    }
    let parsed: Value = serde_json::from_slice(body)
        .map_err(|_| (Code::Internal, "Plan option groups unreadable.".into()))?;
    let bg = parsed
        .get("option_groups")
        .and_then(Value::as_object)
        .ok_or_else(|| inv_p("No option_groups."))?;
    for (gid, sel) in groups {
        let g = bg
            .get(gid)
            .ok_or_else(|| inv_p(format!("Unknown group: {gid}")))?;
        let picked: Vec<&str> = match sel {
            Value::String(s) => vec![s],
            Value::Array(xs) => xs.iter().filter_map(Value::as_str).collect(),
            _ => vec![],
        };
        let rule = g.get("rule").and_then(Value::as_str).unwrap_or("");
        if rule == "pick_one" && picked.is_empty() {
            return Err(inv_p(format!("{gid} empty.")));
        }
        let max = g.get("max").and_then(Value::as_u64);
        let lim = if rule == "pick_one" {
            Some(max.map_or(1, |m| m.min(1)))
        } else {
            max
        };
        if lim.is_some_and(|m| (picked.len() as u64) > m) {
            return Err(inv_p("Too many variants."));
        }
        let vars = g
            .get("variants")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        if let Some(b) = picked.into_iter().find(|v| {
            !vars
                .iter()
                .any(|x| x.get("id").and_then(Value::as_str) == Some(*v))
        }) {
            return Err(inv_p(format!("Unknown variant: {b}")));
        }
    }
    Ok(())
}
fn parse_add_input(args: &Value) -> Result<CreateSource, ToolResult> {
    if args.get("local_path").is_some_and(|v| !v.is_null()) {
        return Err(inv_t("local_path not supported via MCP."));
    }
    let name = opt_trimmed(args, "name", MAX_TEXT)?
        .ok_or_else(|| fail(Code::BlankName, "name required"))?;
    let kind = opt_trimmed(args, "source_kind", MAX_TEXT)?
        .map(|k| k.to_lowercase())
        .unwrap_or_else(|| "github".into());
    if !SOURCE_KINDS.contains(&kind.as_str()) {
        return Err(inv_t("Invalid source_kind."));
    }
    let url = opt_trimmed(args, "url", MAX_PATH_BYTES)?;
    if matches!(kind.as_str(), "printables" | "makerworld") && url.is_none() {
        return Err(fail(
            Code::InvalidUrl,
            format!("url required for source_kind={kind}"),
        ));
    }
    if let Some(u) = url.as_deref() {
        validate_source_url(u, Some(&kind)).map_err(url_tool_err)?;
    }
    Ok(CreateSource {
        name,
        url,
        branch: opt_trimmed(args, "branch", MAX_TEXT)?,
        tag: opt_trimmed(args, "tag", MAX_TEXT)?,
        source_kind: Some(kind),
        source_type: None,
        role: opt_trimmed(args, "role", MAX_TEXT)?,
        metadata: None,
    })
}
type MappingInput = (String, Map<String, Value>, Option<PositiveId>);
fn parse_mapping_input(args: &Value) -> Result<MappingInput, ToolResult> {
    let cat = norm_cat(opt_str(args, "category")?.ok_or_else(|| inv_t("category required"))?);
    if cat.is_empty() {
        return Err(inv_t("category required"));
    }
    check_depth(&cat).map_err(|(c, m)| fail(c, m))?;
    let og = parse_option_groups(args.get("option_groups")).map_err(|(c, m)| fail(c, m))?;
    let plan = parse_opt_plan_id(args)?;
    if !og.is_empty() && plan.is_none() {
        return Err(fail(Code::InvalidPlanId, "plan_id required."));
    }
    Ok((cat, og, plan))
}

fn parse_patch(raw: &Value) -> Result<(Map<String, Value>, SourcePatch), ToolResult> {
    let obj = raw
        .as_object()
        .ok_or_else(|| inv_t("patch must be an object."))?;
    if obj.get("local_path").is_some_and(|v| !v.is_null()) {
        return Err(inv_t("local_path is not supported via MCP."));
    }
    let mut clean = Map::new();
    for key in PATCH_FIELDS {
        let Some(val) = obj.get(key) else { continue };
        let trim_s = |max: usize| -> Result<&str, ToolResult> {
            let s = val
                .as_str()
                .ok_or_else(|| inv_t(format!("{key} must be a string.")))?;
            check_str(s, key, max)?;
            Ok(js_trim(s))
        };
        let mapped = match key {
            "tag" if val.is_null() => Value::Null,
            "tag" => match trim_s(MAX_TEXT)? {
                "" => Value::Null,
                t => json!(t),
            },
            _ if val.is_null() && key != "name" => continue,
            "url" => {
                let t = trim_s(MAX_PATH_BYTES)?;
                if !t.is_empty() {
                    validate_source_url(t, None).map_err(url_tool_err)?;
                }
                json!(t)
            }
            "metadata" => {
                let m = val
                    .as_object()
                    .ok_or_else(|| inv_t("metadata must be an object."))?;
                if serde_json::to_vec(m).map_or(true, |b| b.len() > MAX_METADATA_BYTES) {
                    return Err(inv_t("metadata exceeds size limit."));
                }
                Value::Object(m.clone())
            }
            "metadata_version" => json!(
                val.as_i64()
                    .filter(|n| (0..=MAX_SAFE_INT).contains(n))
                    .ok_or_else(|| inv_t("metadata_version must be non-negative int."))?
            ),
            _ => {
                let t = trim_s(MAX_TEXT)?;
                if t.is_empty() {
                    return Err(fail(
                        if key == "name" {
                            Code::BlankName
                        } else {
                            Code::InvalidInput
                        },
                        format!("{key} cannot be blank."),
                    ));
                }
                json!(if key == "source_kind" {
                    t.to_lowercase()
                } else {
                    t.to_owned()
                })
            }
        };
        clean.insert(key.into(), mapped);
    }
    if clean.is_empty() {
        return Err(inv_t("patch has no supported fields."));
    }
    let patch =
        serde_json::from_value(Value::Object(clean.clone())).map_err(|e| inv_t(e.to_string()))?;
    Ok((clean, patch))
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

    pub(super) async fn read_sources(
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

    pub(super) async fn stage_action(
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
            "propose_add_source" => self.propose_add_source(args, p, by).await,
            "propose_update_source" => self.propose_update_source(args, p, by).await,
            "set_source_git_ref" => self.propose_set_source_git_ref(args, p, by).await,
            "start_sync" => self.propose_sync(args, p, by).await,
            "propose_source_mapping" => self.propose_source_mapping(args, p, by).await,
            _ => Err(fail(Code::InvalidInput, "Unknown source tool.")),
        };
        res.unwrap_or_else(|e| e)
    }

    async fn propose_sync(
        &self,
        args: &Value,
        p: PresentedCredential,
        by: StagedBy,
    ) -> Result<ToolResult, ToolResult> {
        let plan = parse_opt_plan_id(args)?;
        if let Some(build) = plan {
            self.check_plan(&p, build, None).await?;
        }
        let (_, sources) = self.read_sources(&p).await?;
        let ids: BTreeSet<u64> = if args.get("project_ids").is_some() {
            crate::jobs::source_ids(args)
                .map_err(inv_t)?
                .into_iter()
                .collect()
        } else {
            BTreeSet::from([resolve_src(&sources, args)?.id as u64])
        };
        let names: Vec<_> = sources
            .iter()
            .filter(|source| ids.contains(&(source.id as u64)))
            .map(|source| source.name.as_str())
            .collect();
        if names.len() != ids.len() {
            return Err(fail(
                Code::SourceNotFound,
                "One or more Sources were not found.",
            ));
        }
        let description = if names.len() <= 4 {
            names.join(", ")
        } else {
            format!("{} Sources", names.len())
        };
        let action = ProposedAction::new(
            "start_sync",
            plan.map_or(0, |build| build.get() as i64),
            format!("Sync {description}"),
            &format!("Start a Source sync for {description}."),
            Map::from_iter([
                ("project_ids".into(), json!(ids)),
                ("source_names".into(), json!(names)),
            ]),
        );
        Ok(self.stage_action(action, None, p, by).await)
    }

    async fn confirm_sync(&self, action: ProposedAction, p: PresentedCredential) -> Decision {
        use pp_storage::jobs::{JobFailure, Outcome};
        let ids = match crate::jobs::source_ids(&Value::Object(action.params)) {
            Ok(ids) => ids,
            Err(detail) => {
                return Decision::confirmed(
                    Refusal::new(Code::InvalidInput, detail).confirmation(),
                );
            }
        };
        let client = self.reads.jobs.clone();
        let wait = self.reads.wait;
        let key = format!("mcp:source-sync:{}", action.id);
        match tokio::task::spawn_blocking(move || {
            crate::jobs::enqueue_source_sync(
                &client,
                crate::jobs::job_credential(p),
                key,
                ids,
                wait,
            )
        })
        .await
        {
            Ok(Ok(Outcome::Job(job, _))) => {
                Decision::confirmed(json!({"ok": true, "result": {"job_id": job.job_id}}))
            }
            Ok(Err(error)) if !matches!(error.downcast_ref(), Some(JobFailure::CommitUnknown)) => {
                super::recipe_edits::to_decision(writer_failure(&error.into()), UNKNOWN_MSG)
            }
            _ => Decision::unknown(UNKNOWN_MSG),
        }
    }

    async fn check_plan(
        &self,
        p: &PresentedCredential,
        build: PositiveId,
        og: Option<Map<String, Value>>,
    ) -> Result<(), ToolResult> {
        let (builds, wait, cred) = (self.reads.builds.clone(), self.reads.wait, p.clone());
        tokio::task::spawn_blocking(move || -> Result<(), ToolResult> {
            let stop = AtomicBool::new(false);
            match og {
                None => {
                    if matches!(
                        build_exec(&builds, &cred, BuildCommand::Read { build }, wait)
                            .map_err(ref_err)?,
                        BuildOutcome::MissingBuild
                    ) {
                        return Err(fail(Code::PlanNotFound, "No Build has this Plan ID."));
                    }
                }
                Some(g) => match builds
                    .plan_option_groups(cred.into_credential(), build, &stop, wait)
                    .map_err(|e| ref_err(writer_failure(&e)))?
                {
                    ManifestOptionsOutcome::Builder(body) => {
                        validate_option_groups_body(&body.into_bytes(), &g)
                            .map_err(|(c, m)| fail(c, m))?
                    }
                    other => {
                        manifest_outcome(BuildOutcome::Manifest(other)).map_err(ref_err)?;
                    }
                },
            }
            Ok(())
        })
        .await
        .map_err(|_| fail(Code::Internal, "Plan check failed."))?
    }

    async fn propose_add_source(
        &self,
        args: &Value,
        p: PresentedCredential,
        by: StagedBy,
    ) -> Result<ToolResult, ToolResult> {
        let src = parse_add_input(args)?;
        let (rationale, plan) = (
            opt_trimmed(args, "rationale", MAX_TEXT)?,
            parse_opt_plan_id(args)?,
        );
        let (_, sources) = self.read_sources(&p).await?;
        if let Some(ex) = existing_source_for(
            &sources,
            Some(&src.name),
            new_source_pin(&src).as_ref(),
            None,
        ) {
            return Err(fail_kv(
                Code::NameTaken,
                format!("Source already exists: {}", ex.name),
                "hint",
                json!(
                    "Use set_base / add_addon / set_source_git_ref instead, or pass a distinct name with a different tag or branch to pin a separate copy of the repository."
                ),
            ));
        }
        if let Some(b) = plan {
            self.check_plan(&p, b, None).await?;
        }
        let kind = src.source_kind.as_deref().unwrap_or("github");
        let summary = rationale.unwrap_or_else(|| {
            let f = src
                .url
                .as_deref()
                .map_or_else(String::new, |u| format!(" from {u}"));
            let a = src
                .tag
                .as_deref()
                .or(src.branch.as_deref())
                .map_or_else(String::new, |r| format!(" @{r}"));
            format!(
                "Create {kind} source \"{}\"{f}{a}. Sync after Apply.",
                src.name
            )
        });
        let mut params: Map<String, Value> = serde_json::from_value(json!(src)).unwrap_or_default();
        params.retain(|_, v| !v.is_null());
        let act = ProposedAction::new(
            "propose_add_source",
            plan.map_or(0, |b| b.get() as i64),
            format!("Add source {}", src.name),
            &summary,
            params,
        );
        Ok(self.stage_action(act, None, p, by).await)
    }

    async fn propose_update_source(
        &self,
        args: &Value,
        p: PresentedCredential,
        by: StagedBy,
    ) -> Result<ToolResult, ToolResult> {
        let (clean, parsed) =
            parse_patch(args.get("patch").ok_or_else(|| inv_t("patch required"))?)?;
        let (_, sources) = self.read_sources(&p).await?;
        let src = resolve_src(&sources, args)?.clone();
        if let Some(nn) = parsed.name.as_deref()
            && let Some(c) = existing_source_for(&sources, Some(nn), None, Some(src.id))
        {
            return Err(fail(
                Code::NameTaken,
                format!("Source already exists: {}", c.name),
            ));
        }
        let params = Map::from_iter([
            ("source_id".into(), json!(src.id)),
            ("patch".into(), Value::Object(clean)),
        ]);
        let act = ProposedAction::new(
            "propose_update_source",
            0,
            format!("update Source {}", src.name),
            "Apply the reviewed Source metadata change.",
            params,
        );
        Ok(self.stage_action(act, None, p, by).await)
    }

    async fn propose_set_source_git_ref(
        &self,
        args: &Value,
        p: PresentedCredential,
        by: StagedBy,
    ) -> Result<ToolResult, ToolResult> {
        let (tag, branch) = (
            opt_trimmed(args, "tag", MAX_TEXT)?,
            opt_trimmed(args, "branch", MAX_TEXT)?,
        );
        if tag.is_none() && branch.is_none() {
            return Err(inv_t("tag or branch required"));
        }
        let plan = parse_opt_plan_id(args)?;
        let (_, src) = self.resolve_read_src(&p, args).await?;
        if let Some(b) = plan {
            self.check_plan(&p, b, None).await?;
        }
        let mut params = Map::from_iter([
            ("source_id".into(), json!(src.id)),
            ("source_name".into(), json!(src.name)),
        ]);
        let bits: Vec<_> = [("tag", tag), ("branch", branch)]
            .into_iter()
            .filter_map(|(k, v)| {
                v.map(|s| {
                    params.insert(k.into(), json!(s));
                    format!("{k}={s}")
                })
            })
            .collect();
        let rb = bits.join(", ");
        let tag_change = if !params.contains_key("tag") {
            params.insert("tag".into(), Value::Null);
            " Clear any existing tag."
        } else {
            ""
        };
        let sum = format!(
            "Update Git ref on \"{}\" ({rb}).{tag_change} Sync the source after Apply so files match.",
            src.name
        );
        let act = ProposedAction::new(
            "set_source_git_ref",
            plan.map_or(0, |b| b.get() as i64),
            format!("Set {} -> {rb}", src.name),
            &sum,
            params,
        );
        Ok(self.stage_action(act, None, p, by).await)
    }

    async fn propose_source_mapping(
        &self,
        args: &Value,
        p: PresentedCredential,
        by: StagedBy,
    ) -> Result<ToolResult, ToolResult> {
        let (cat, og, plan) = parse_mapping_input(args)?;
        let rationale = opt_trimmed(args, "rationale", MAX_TEXT)?;
        let (_, src) = self.resolve_read_src(&p, args).await?;
        if let Some(b) = plan {
            self.check_plan(&p, b, (!og.is_empty()).then(|| og.clone()))
                .await?;
        }
        let sum = rationale.unwrap_or_else(|| {
            if og.is_empty() {
                format!("Set Library category to \"{cat}\".")
            } else {
                format!(
                    "Set Library category to \"{cat}\" and propose kit selections ({}).",
                    og.keys().cloned().collect::<Vec<_>>().join(", ")
                )
            }
        });
        let params = Map::from_iter([
            ("source_id".into(), json!(src.id)),
            ("source_name".into(), json!(src.name)),
            ("category".into(), json!(cat)),
            ("option_groups".into(), Value::Object(og)),
            (
                "plan_id".into(),
                plan.map_or(Value::Null, |b| json!(b.get())),
            ),
        ]);
        let act = ProposedAction::new(
            "propose_source_mapping",
            plan.map_or(0, |b| b.get() as i64),
            format!("Map {} -> {cat}", src.name),
            &sum,
            params,
        );
        Ok(self.stage_action(act, None, p, by).await)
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
        if action.action_type == "start_sync" {
            return self.confirm_sync(action, p).await;
        }
        let client = match &p {
            PresentedCredential::Session(secret) => self
                .reads
                .catalog_sessions
                .session(Secret::new(secret.clone())),
            PresentedCredential::ApiKey { secret, .. } => {
                self.reads.catalog.key(Secret::new(secret.clone()))
            }
        };
        let (builds, wait) = (self.reads.builds.clone(), self.reads.wait);
        match tokio::task::spawn_blocking(move || {
            apply_mutation(&client, &builds, &p, wait, &action)
        })
        .await
        {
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

fn catalog_sources(c: &SourceCatalogClient) -> Result<Vec<SourceSummary>, Refusal> {
    match c
        .execute(CatalogRequest::List {})
        .map_err(catalog_refusal)?
    {
        Outcome::Sources(l) => Ok(l),
        _ => Err(Refusal::new(Code::Internal, "Unexpected catalog outcome.")),
    }
}
fn catalog_src(c: &SourceCatalogClient, req: CatalogRequest) -> Result<SourceSummary, Refusal> {
    match c.execute(req).map_err(catalog_refusal)? {
        Outcome::Source(Some(s)) => Ok(*s),
        Outcome::Source(None) => Err(Refusal::new(Code::SourceNotFound, "Source not found.")),
        _ => Err(Refusal::new(Code::Internal, "Unexpected catalog outcome.")),
    }
}
pub(super) fn build_exec(
    b: &BuildGraphClient,
    p: &PresentedCredential,
    cmd: BuildCommand,
    w: std::time::Duration,
) -> Result<BuildOutcome, Refusal> {
    b.execute(
        p.clone().into_credential(),
        cmd,
        Arc::new(AtomicBool::new(false)),
        w,
    )
    .map_err(build_refusal)
}
fn manifest_outcome(
    out: BuildOutcome,
) -> Result<Option<pp_storage::manifest_options::KitManifest>, Refusal> {
    use ManifestOptionsOutcome as M;
    let r = Refusal::new;
    match out {
        BuildOutcome::Manifest(M::Kit { kit, .. }) => Ok(Some(*kit)),
        BuildOutcome::Manifest(M::Saved { .. }) => Ok(None),
        BuildOutcome::MissingBuild | BuildOutcome::Manifest(M::MissingBuild) => {
            Err(r(Code::PlanNotFound, "No Build has this Plan ID."))
        }
        BuildOutcome::Manifest(M::StaleObservation) => {
            Err(r(Code::StalePlan, "Plan inputs changed; try again."))
        }
        BuildOutcome::Manifest(M::InvalidInput { .. }) => {
            Err(r(Code::InvalidInput, "Kit option selection is invalid."))
        }
        BuildOutcome::Manifest(M::ObservationFailed { .. }) => {
            Err(r(Code::Unavailable, "Manifest observation failed."))
        }
        _ => Err(r(Code::Internal, "Unexpected kit manifest outcome.")),
    }
}
fn save_kit_selections(
    b: &BuildGraphClient,
    p: &PresentedCredential,
    build: PositiveId,
    og: &Map<String, Value>,
    w: std::time::Duration,
) -> Result<(), Refusal> {
    let man = |cmd| manifest_outcome(build_exec(b, p, BuildCommand::Manifest(cmd), w)?);
    let kit = man(ManifestOptionsCommand::ReadKit { build })?
        .ok_or_else(|| Refusal::new(Code::Internal, "Stored kit manifest unreadable."))?;
    let mut raw = Vec::new();
    kit.write_json(&mut raw);
    let mut kv: Value = serde_json::from_slice(&raw)
        .map_err(|_| Refusal::new(Code::Internal, "Stored kit manifest invalid."))?;
    let sel = kv
        .as_object_mut()
        .and_then(|o| o.get_mut("selections"))
        .and_then(Value::as_object_mut)
        .ok_or_else(|| Refusal::new(Code::Internal, "Stored kit manifest invalid."))?;
    for (gid, v) in og {
        sel.insert(gid.clone(), v.clone());
    }
    let request = serde_json::to_vec(&json!({ "kit": kv }))
        .map_err(|_| Refusal::new(Code::Internal, "Kit serialization failed."))?;
    man(ManifestOptionsCommand::SaveKit {
        build,
        request,
        expected: Some(Box::new(kit)),
    })?;
    Ok(())
}

fn apply_mutation(
    client: &SourceCatalogClient,
    builds: &BuildGraphClient,
    p: &PresentedCredential,
    wait: std::time::Duration,
    action: &ProposedAction,
) -> Result<Value, Refusal> {
    let m = &action.params;
    let str_arg = |k: &str| m.get(k).and_then(Value::as_str);
    let opt_param = |k: &str| {
        str_arg(k)
            .map(js_trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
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
            let src = catalog_src(
                client,
                CatalogRequest::UpdateCatalogSource { id: sid, patch },
            )?;
            Ok(json!({ "source": src, "category": (!saved.is_empty()).then_some(&saved) }))
        }
        "propose_create_source_category" => {
            let path = norm_cat(req_path()?);
            let edit = add_cat(&cats_rpc(client, None)?, &path).map_err(|(c, _)| cat_refusal(c))?;
            Ok(json!({ "path": path, "categories": cats_rpc(client, Some(edit))? }))
        }
        "propose_rename_source_category" => {
            let cur = cats_rpc(client, None)?;
            match move_cat(
                &cur,
                req_path()?,
                str_arg("new_name"),
                str_arg("new_parent"),
            ) {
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
                NamingCommand::Override {
                    profile: serde_json::from_value(raw.clone())
                        .map_err(|_| inv("Invalid naming profile proposal."))?,
                }
            };
            Ok(
                json!({ "source_id": sid, "naming": run_data(client, CatalogRequest::SaveNaming { id: sid, settings })? }),
            )
        }
        "propose_add_source" => {
            let src = parse_add_input(&Value::Object(m.clone()))
                .map_err(|_| inv("Invalid source proposal."))?;
            if existing_source_for(
                &catalog_sources(client)?,
                Some(&src.name),
                new_source_pin(&src).as_ref(),
                None,
            )
            .is_some()
            {
                return Err(Refusal::new(
                    Code::NameTaken,
                    "A Source with that name, or that repository at that ref, already exists.",
                ));
            }
            let created = catalog_src(client, CatalogRequest::CreateCatalogSource { source: src })?;
            let ns = created.source_kind != "local" || created.last_synced_at.is_none();
            Ok(
                json!({ "source": created, "needs_sync": ns, "source_name": created.name, "follow_up_hint": "After Sync, use propose_source_mapping / set_base or add_addon / set_source_git_ref as needed." }),
            )
        }
        "propose_update_source" => {
            let sid = req_sid()?;
            let (_, patch) = parse_patch(m.get("patch").ok_or_else(|| inv("patch is required."))?)
                .map_err(|_| inv("The Source patch proposal is invalid."))?;
            let prev = catalog_src(client, CatalogRequest::Get { id: sid })?;
            if let Some(nn) = patch.name.as_deref()
                && existing_source_for(&catalog_sources(client)?, Some(nn), None, Some(sid))
                    .is_some()
            {
                return Err(Refusal::new(
                    Code::NameTaken,
                    "A Source with that name already exists.",
                ));
            }
            Ok(
                json!({ "source": catalog_src(client, CatalogRequest::UpdateCatalogSource { id: sid, patch })?, "previous_source": prev }),
            )
        }
        "set_source_git_ref" => {
            let (sid, tag, branch) = (req_sid()?, opt_param("tag"), opt_param("branch"));
            if tag.is_none() && branch.is_none() {
                return Err(inv("tag or branch is required."));
            }
            let patch = SourcePatch {
                branch,
                tag: tag
                    .map(Some)
                    .or_else(|| (m.get("tag") == Some(&Value::Null)).then_some(None)),
                ..Default::default()
            };
            let updated = catalog_src(
                client,
                CatalogRequest::UpdateCatalogSource { id: sid, patch },
            )?;
            let sn = updated.name.clone();
            Ok(
                json!({ "source": updated, "needs_sync": true, "source_name": sn, "message": format!("Ref updated. Sync \"{sn}\" before using STLs from this release.") }),
            )
        }
        "propose_source_mapping" => {
            let sid = req_sid()?;
            let mut av = Value::Object(m.clone());
            if action.plan_id > 0 && matches!(m.get("plan_id"), None | Some(Value::Null)) {
                av["plan_id"] = json!(action.plan_id);
            }
            let (cat, og, plan) =
                parse_mapping_input(&av).map_err(|_| inv("Source mapping proposal is invalid."))?;
            let _ = catalog_src(client, CatalogRequest::Get { id: sid })?;
            if let Some(build) = plan {
                if og.is_empty()
                    && matches!(
                        build_exec(builds, p, BuildCommand::Read { build }, wait)?,
                        BuildOutcome::MissingBuild
                    )
                {
                    return Err(Refusal::new(
                        Code::PlanNotFound,
                        "No Build has this Plan ID.",
                    ));
                } else if !og.is_empty() {
                    save_kit_selections(builds, p, build, &og, wait)?;
                }
            }
            let patch = SourcePatch {
                metadata: Some(Map::from_iter([("category".into(), json!(cat))])),
                ..Default::default()
            };
            let source = catalog_src(
                client,
                CatalogRequest::UpdateCatalogSource { id: sid, patch },
            )
            .map_err(|refusal| {
                if plan.is_some() && !og.is_empty() {
                    Refusal::new(
                        Code::OutcomeUnknown,
                        "Kit choices were saved. Review the Source category before trying again.",
                    )
                } else {
                    refusal
                }
            })?;
            Ok(json!({ "source": source, "option_groups": og }))
        }
        _ => Err(inv("Unknown Source mutation proposal.")),
    }
}

#[cfg(test)]
mod refusal_tests {
    use super::*;

    #[test]
    fn busy_sqlite_errors_map_to_retryable_unavailable() {
        let busy = || {
            anyhow::Error::new(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                Some("Writer transaction admission deadline expired".into()),
            ))
        };
        for r in [build_refusal(busy()), catalog_refusal(busy())] {
            assert_eq!(r.code, Code::Unavailable);
            assert_eq!(r.detail, BUSY_MSG);
        }
    }
}
