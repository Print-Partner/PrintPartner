//! Storage operations for MCP addon and Build brief proposals. Confirmation
//! rechecks the account and current data in the writer transaction.
use super::{BuildCommand, BuildGraphClient, BuildOutcome, build_exists, layers, mutation, wire};
use crate::{WriterFailure, auth, read_model};
use pp_domain::PositiveId;
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
mod brief_update;
pub mod planning_ops;

/// Storage or execution failure returned by [`BuildGraphClient::execute_mcp`]
/// outside a tool's proposal or confirmation refusal payload.
#[derive(Debug, thiserror::Error)]
pub enum McpError {
    #[error("build has too many layers")]
    TooManyLayers,
    #[error(transparent)]
    Writer(#[from] WriterFailure),
}

impl From<rusqlite::Error> for McpError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Writer(error.into())
    }
}

fn build_failure(error: anyhow::Error) -> McpError {
    match error.downcast_ref::<super::Failure>() {
        Some(super::Failure::Cancelled) => McpError::Writer(WriterFailure::Cancelled),
        Some(super::Failure::TooManyLayers) => McpError::TooManyLayers,
        _ => McpError::Writer(WriterFailure::from(error)),
    }
}
#[derive(Clone)]
pub struct Request {
    pub build: i64,
    pub tool: String,
    pub params: Value,
    pub apply: bool,
    pub action: Option<Value>,
    source_stamp: Option<Source>,
    source_allowed: bool,
    filesystem_policy: Option<crate::working_drafts::source_reads::SourceFilesystemPolicy>,
}
impl Request {
    pub fn new(build: i64, tool: String, params: Value, action: Option<Value>) -> Self {
        Self {
            build,
            tool,
            params,
            apply: action.is_some(),
            action,
            source_stamp: None,
            source_allowed: false,
            filesystem_policy: None,
        }
    }
    fn failure(&self, detail: &str) -> Value {
        if self.apply {
            json!({"ok":false,"detail":detail})
        } else {
            json!({"error":detail})
        }
    }
}
fn setting(tx: &Transaction<'_>, account: &str, key: &str) -> rusqlite::Result<Option<String>> {
    tx.query_row(
        "SELECT value FROM app_settings WHERE tenant_id=?1 AND key=?2",
        params![account, key],
        |r| r.get(0),
    )
    .optional()
}
fn save(tx: &Transaction<'_>, account: &str, key: &str, value: &Value) -> rusqlite::Result<()> {
    tx.execute("INSERT INTO app_settings(tenant_id,key,value) VALUES(?1,?2,?3) ON CONFLICT(tenant_id,key) DO UPDATE SET value=excluded.value", params![account,key,value.to_string()])?;
    Ok(())
}
fn execute(
    tx: &Transaction<'_>,
    account: &str,
    request: &Request,
    repos: &std::path::Path,
    cancelled: &AtomicBool,
) -> std::result::Result<Value, McpError> {
    let Request {
        build,
        params,
        apply,
        ..
    } = request;
    let failure = |detail: &str| request.failure(detail);
    if request.tool == "propose_update_build_brief" {
        return brief(tx, account, request);
    }
    if request.tool == "propose_resolve_build_differences" {
        return planning_ops::mcp_resolve_differences(tx, account, request, repos);
    }
    if request.tool == "propose_add_build_checklist_items" {
        return planning_ops::mcp_add_checklist_items(tx, account, request);
    }
    if !build_exists(tx, account, *build).map_err(WriterFailure::from)? {
        return Ok(failure(if *apply {
            "Plan not found"
        } else {
            "plan_id and source_name required"
        }));
    }
    let raw = params["source_name"].as_str().unwrap_or_default();
    let needle = crate::read_model::views::js_trim(raw);
    let sources = sources(tx, account)?;
    let found = lookup(&sources, raw, *apply);
    let Some(source) = found else {
        if *apply {
            return Ok(failure(&format!("Source not found: {needle}")));
        }
        return Ok(failure(&missing_source(&sources, needle)));
    };
    if request.source_stamp.as_ref() != Some(source) {
        return Ok(failure(if *apply {
            "Source changed during confirmation preparation; propose again"
        } else {
            "Source changed during proposal preparation; try again"
        }));
    }
    let synced = request.source_allowed && source.3.as_ref().is_some_and(|s| !s.is_empty());
    if !synced {
        return Ok(if *apply {
            failure(&format!("Source is not synced: {needle}"))
        } else {
            json!({"error":format!("Source \"{}\" exists but is not synced. Ask the user to sync it before adding as an addon.",source.1),"synced":false})
        });
    }
    if !apply {
        return proposed_addon(tx, account, *build, &source.1, cancelled);
    }
    confirm_addon(tx, account, request, source, repos, cancelled)
}
impl BuildGraphClient {
    fn prepare_addon_request(
        &self,
        credential: &read_model::Credential,
        request: &mut Request,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> std::result::Result<(), McpError> {
        let policy = self.policy;
        let build = request.build;
        let raw_name = request.params["source_name"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let apply = request.apply;
        let captured = self.settings.read(
            "build_graph.execute_mcp_addon_preflight",
            cancelled,
            wait,
            |tx| {
                let account = crate::write::authorize(tx, credential, policy)?;
                let tenant = account.id();
                if !build_exists(tx, tenant, build).map_err(WriterFailure::from)? {
                    return Ok::<_, McpError>(None);
                }
                let rows = sources(tx, tenant)?;
                Ok(lookup(&rows, &raw_name, apply).cloned())
            },
        )??;
        if let Some(source) = captured {
            let reads = crate::working_drafts::source_reads::SourceReads::new(
                self.repos.parent().unwrap_or(&self.repos),
            )
            .with_filesystem_policy(
                crate::working_drafts::source_reads::SourceFilesystemPolicy::for_auth(&self.policy),
            );
            request.source_allowed = reads.node_root(source.0, source.2.as_deref()).is_some();
            request.source_stamp = Some(source);
        }
        Ok(())
    }

    /// Runs an MCP Build planning proposal (`!request.apply`) on the reader pool
    /// or confirmation (`request.apply`) in a single writer transaction.
    pub fn execute_mcp(
        &self,
        credential: read_model::Credential,
        mut request: Request,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> std::result::Result<Value, McpError> {
        if cancelled.load(Ordering::Acquire) {
            return Err(McpError::Writer(WriterFailure::Cancelled));
        }
        if request.tool == "propose_resolve_build_differences" && request.apply {
            request.filesystem_policy = Some(
                crate::working_drafts::source_reads::SourceFilesystemPolicy::for_auth(&self.policy),
            );
        }
        if request.tool == "add_addon" {
            self.prepare_addon_request(&credential, &mut request, cancelled, wait)?;
        }
        let policy = self.policy;
        let repos = self.repos.clone();
        if !request.apply {
            return self
                .settings
                .read("build_graph.execute_mcp_read", cancelled, wait, |tx| {
                    let account = crate::write::authorize(tx, &credential, policy)?;
                    execute(tx, account.id(), &request, &repos, cancelled)
                })?;
        }
        self.shared.write(
            "build_graph.execute_mcp_write",
            cancelled,
            wait,
            move |tx, _| {
                let account = crate::write::authorize(tx, &credential, policy)?;
                let idle = AtomicBool::new(false);
                execute(tx, account.id(), &request, &repos, &idle)
            },
        )?
    }
    /// Local domain packs and kit catalog, read off the writer thread.
    /// Reads SQLite `kit_catalogs` first, falling back when no row exists.
    pub fn mcp_addon_documents(&self) -> Value {
        let cancel = AtomicBool::new(false);
        let stored_catalog = self
            .settings
            .read(
                "build_graph.mcp_addon_documents",
                &cancel,
                Duration::from_secs(5),
                |tx| {
                    let tenant = match crate::write::single_account(tx) {
                        Ok(installation) => installation.id().to_owned(),
                        Err(_) => "default".to_owned(),
                    };
                    crate::kit_catalog::read_catalog_json_for_tenant(tx, &tenant)
                },
            )
            .ok()
            .and_then(Result::ok)
            .flatten();
        crate::working_drafts::source_reads::mcp_documents_with_catalog(
            self.repos.parent().unwrap_or(&self.repos),
            stored_catalog,
        )
    }

    /// Whether `action_type` with `params` matches a `dismissed_action`
    /// decision in `build`'s latest 80 decisions for the caller's tenant.
    pub fn is_dismissed_fingerprint(
        &self,
        credential: read_model::Credential,
        build: PositiveId,
        action_type: &str,
        params: &Value,
        wait: Duration,
    ) -> std::result::Result<bool, crate::WriterFailure> {
        let policy = self.policy;
        let build_id = i64::try_from(build.get()).ok();
        let action_type = action_type.to_owned();
        let params = params.clone();
        self.settings.read(
            "build_graph.is_dismissed_fingerprint",
            &AtomicBool::new(false),
            wait,
            move |tx| {
                let installation = crate::write::authorize(tx, &credential, policy)?;
                let Some(build_id) = build_id else {
                    return Ok(false);
                };
                Ok(is_dismissed_fingerprint_tx(
                    tx,
                    installation.id(),
                    build_id,
                    &action_type,
                    &params,
                )?)
            },
        )?
    }
}
fn log(
    tx: &Transaction<'_>,
    account: &str,
    build: i64,
    action: Option<&Value>,
    result: &Value,
) -> rusqlite::Result<()> {
    let Some(action) = action else {
        return Ok(());
    };
    tx.execute("INSERT INTO plan_decisions(tenant_id,profile_id,created_at,actor,kind,action_type,params_json,label,summary,result_json) VALUES(?1,?2,?3,'assistant','applied_action',?4,?5,?6,?7,?8)",params![account,build,auth::catalog_timestamp(),action["type"].as_str(),action["params"].to_string(),action["label"].as_str().unwrap_or_default(),action["summary"].as_str().unwrap_or_default(),result.to_string()])?;
    Ok(())
}
fn brief(
    tx: &Transaction<'_>,
    account: &str,
    request: &Request,
) -> std::result::Result<Value, McpError> {
    let Request {
        build,
        params,
        apply,
        ..
    } = request;
    let failure = |detail: &str| request.failure(detail);
    // Node's proposal checks the account-scoped setting even when the
    // requested Build no longer exists. Confirm also checks Build ownership.
    if *apply && !build_exists(tx, account, *build).map_err(WriterFailure::from)? {
        return Ok(failure("Plan not found"));
    }
    let key = format!("build_planning.v1.{build}");
    let Some(raw) = setting(tx, account, &key)? else {
        return Ok(failure("Build planning brief not found"));
    };
    if let Err(error) = crate::read_model::planning::BuildPlanningBrief::parse(&raw, *build) {
        return Ok(failure(&error.to_string()));
    }
    if !apply {
        return Ok(json!({}));
    }
    let mut brief: Value =
        serde_json::from_str(&raw).map_err(|error| WriterFailure::Internal(error.into()))?;
    let result = match brief_update::update(&mut brief, params) {
        Ok(result) => result,
        Err(detail) => return Ok(failure(detail)),
    };
    brief["updated_at"] = json!(auth::catalog_timestamp());
    save(tx, account, &key, &brief)?;
    log(tx, account, *build, request.action.as_ref(), &result)?;
    Ok(json!({"ok":true,"result":result}))
}
fn confirm_addon(
    tx: &Transaction<'_>,
    account: &str,
    request: &Request,
    source: &Source,
    repos: &std::path::Path,
    cancelled: &AtomicBool,
) -> std::result::Result<Value, McpError> {
    let build = &request.build;
    let params = &request.params;
    let failure = |detail: &str| json!({"ok":false,"detail":detail});
    let Some(build) = u64::try_from(*build)
        .ok()
        .and_then(|id| PositiveId::new(id).ok())
    else {
        return Ok(failure("Plan not found"));
    };
    let Some(source_id) = u64::try_from(source.0)
        .ok()
        .and_then(|id| PositiveId::new(id).ok())
    else {
        return Ok(failure(&format!("Source not found: {}", source.1)));
    };
    let excludes = params["suggested_excludes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|v| {
            if let Some(s) = v.as_str() {
                s.to_owned()
            } else {
                v.to_string()
            }
        })
        .map(|s| crate::read_model::views::js_trim(&s).to_owned())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    let key = format!("kit_manifest_{build}", build = build.get());
    let mut kit = json!({});
    if !excludes.is_empty()
        && let Some(raw) = setting(tx, account, &key)?
    {
        if crate::manifest_options::KitManifest::from_stored(&raw).is_err() {
            return Ok(failure(
                "stored kit is malformed or exceeds supported limits",
            ));
        }
        kit = match serde_json::from_str(&raw) {
            Ok(value) => value,
            Err(_) => return Ok(failure("stored kit is malformed")),
        };
    }
    let outcome = mutation(
        tx,
        account,
        &BuildCommand::AttachAddon {
            build,
            source: source_id,
        },
        repos,
        cancelled,
    )
    .map_err(build_failure)?;
    if matches!(outcome, BuildOutcome::MissingSource) {
        return Ok(failure(&format!("Source not found: {}", source.1)));
    }
    let BuildOutcome::Layers { layers, .. } = outcome else {
        return Ok(failure(&format!(
            "Source \"{}\" is already attached to this build",
            source.1
        )));
    };
    let mut result = json!({"layers":layers.into_iter().map(wire::layer).collect::<Vec<_>>()});
    if !excludes.is_empty() {
        // Node merges with `new Set`: drop every repeat, stored or new, keeping first occurrences.
        let stored = kit["exclude"].as_array().cloned().unwrap_or_default();
        let mut merged = Vec::new();
        for s in stored
            .into_iter()
            .chain(excludes.into_iter().map(Value::from))
        {
            if !merged.contains(&s) {
                merged.push(s);
            }
        }
        kit["exclude"] = json!(merged);
        save(tx, account, &key, &kit)?;
        result["exclude"] = json!(merged);
    }
    log(
        tx,
        account,
        build.get() as i64,
        request.action.as_ref(),
        &result,
    )?;
    Ok(json!({"ok":true,"result":result}))
}
type Source = (i64, String, Option<String>, Option<String>);
fn sources(tx: &Transaction<'_>, account: &str) -> rusqlite::Result<Vec<Source>> {
    let mut statement = tx.prepare("SELECT id,name,local_path,last_synced_at FROM projects WHERE tenant_id=?1 ORDER BY name,id")?;
    let sources = statement
        .query_map([account], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(sources)
}
fn compact(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| {
            (!c.is_whitespace() || *c == '\u{85}') && *c != '_' && *c != '-' && *c != '\u{feff}'
        })
        .collect()
}
/// Finds the Source an MCP call names. A proposal returns the stored name and
/// confirmation sends it back, so `confirm` matches that name untrimmed and
/// nothing else: a legacy Source saved with surrounding whitespace confirms, and
/// a removed Source is never swapped for one with a similar name. A proposal
/// prefers the untrimmed name, then falls back to the trimmed, fuzzy match.
fn lookup<'a>(sources: &'a [Source], raw: &str, confirm: bool) -> Option<&'a Source> {
    let exact = sources.iter().find(|s| s.1 == raw);
    if confirm {
        return exact;
    }
    exact.or_else(|| find(sources, crate::read_model::views::js_trim(raw)))
}
fn find<'a>(sources: &'a [Source], needle: &str) -> Option<&'a Source> {
    let exact = sources.iter().find(|s| s.1 == needle);
    let norm = |s: &str| {
        s.to_lowercase()
            .split(|c: char| c.is_whitespace() || c == '_' || c == '-')
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    };
    exact
        .or_else(|| {
            sources
                .iter()
                .find(|s| s.1.to_lowercase() == needle.to_lowercase())
        })
        .or_else(|| sources.iter().find(|s| compact(&s.1) == compact(needle)))
        .or_else(|| {
            sources
                .iter()
                .filter(|s| {
                    norm(&s.1).contains(&norm(needle)) || norm(needle).contains(&norm(&s.1))
                })
                .reduce(|best, next| {
                    if next.1.encode_utf16().count() > best.1.encode_utf16().count() {
                        next
                    } else {
                        best
                    }
                })
        })
}
fn missing_source(sources: &[Source], needle: &str) -> String {
    let grams = |s: &str| {
        let units = compact(s).encode_utf16().collect::<Vec<_>>();
        units
            .windows(2)
            .map(|w| w.to_vec())
            .collect::<std::collections::HashSet<_>>()
    };
    let target = grams(needle);
    let mut suggestions = sources
        .iter()
        .map(|s| {
            let g = grams(&s.1);
            let score =
                2.0 * target.intersection(&g).count() as f64 / (target.len() + g.len()) as f64;
            (&s.1, score)
        })
        .filter(|(_, score)| *score >= 0.3)
        .collect::<Vec<_>>();
    suggestions.sort_by(|a, b| b.1.total_cmp(&a.1));
    let hint = if suggestions.is_empty() {
        String::new()
    } else {
        format!(
            " Did you mean: {}?",
            suggestions
                .iter()
                .take(5)
                .map(|(s, _)| format!("\"{s}\""))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    format!(
        "Source not found: \"{needle}\".{hint} Call list_sources and use an existing name — do not invent sources."
    )
}
const DISMISS_DECISION_WINDOW: i64 = 80;
const PATTERN_KEYS: [&str; 7] = [
    "source_name",
    "preset_id",
    "tag",
    "branch",
    "base_id",
    "layer_id",
    "workflow",
];

/// Canonical fingerprint for an assistant action (`action_type` + canonical
/// `PATTERN_KEYS` + sorted `selections`), matching `preferences-digest.ts`.
pub fn decision_fingerprint(action_type: Option<&str>, params: &Value) -> String {
    let kind = crate::read_model::views::js_trim(action_type.unwrap_or_default());
    let kind = if kind.is_empty() { "?" } else { kind };
    let mut parts = Vec::new();
    if let Some(obj) = params.as_object() {
        for key in PATTERN_KEYS {
            let Some(value) = obj.get(key) else {
                continue;
            };
            if value.is_null() || value.as_str() == Some("") {
                continue;
            }
            parts.push(format!(
                "{key}={}",
                crate::checkoff_progress::links::js_string(value)
            ));
        }
        if let Some(selections) = obj.get("selections").and_then(Value::as_object) {
            let mut sels: Vec<String> = selections
                .iter()
                .map(|(key, value)| {
                    let encoded = if let Some(items) = value.as_array() {
                        let mut sorted = items.clone();
                        sorted.sort_by(|left, right| {
                            crate::read_model::views::folder_compare(
                                &crate::checkoff_progress::links::js_string(left),
                                &crate::checkoff_progress::links::js_string(right),
                            )
                        });
                        serde_json::to_string(&sorted).unwrap_or_else(|_| "[]".into())
                    } else {
                        crate::checkoff_progress::links::js_string(value)
                    };
                    format!("{key}={encoded}")
                })
                .collect();
            sels.sort();
            if !sels.is_empty() {
                parts.push(format!("selections={{{}}}", sels.join(",")));
            }
        }
    }
    parts.sort();
    format!("{kind}|{}", parts.join(";"))
}

pub(crate) fn is_dismissed_fingerprint_tx(
    tx: &Transaction<'_>,
    tenant: &str,
    build: i64,
    action_type: &str,
    params: &Value,
) -> rusqlite::Result<bool> {
    if build <= 0 {
        return Ok(false);
    }
    let target = decision_fingerprint(Some(action_type), params);
    let mut stmt = tx.prepare(
        "SELECT action_type,params_json FROM plan_decisions \
         WHERE tenant_id=?1 AND profile_id=?2 AND kind='dismissed_action' \
         AND id IN (SELECT id FROM plan_decisions WHERE tenant_id=?1 AND profile_id=?2 \
         ORDER BY created_at DESC,id DESC LIMIT ?3)",
    )?;
    let rows = stmt.query_map(params![tenant, build, DISMISS_DECISION_WINDOW], |r| {
        Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (kind, raw) = row?;
        let parsed: Value = serde_json::from_str(&raw).unwrap_or_default();
        if decision_fingerprint(kind.as_deref(), &parsed) == target {
            return Ok(true);
        }
    }
    Ok(false)
}

fn proposed_addon(
    tx: &Transaction<'_>,
    account: &str,
    build: i64,
    name: &str,
    cancelled: &AtomicBool,
) -> std::result::Result<Value, McpError> {
    let dismissed = is_dismissed_fingerprint_tx(
        tx,
        account,
        build,
        "add_addon",
        &json!({ "source_name": name }),
    )?;
    let wire_layers = layers(tx, account, build, cancelled)
        .map_err(build_failure)?
        .into_iter()
        .map(wire::layer)
        .collect::<Vec<_>>();
    Ok(json!({"source_name":name,"layers":wire_layers,"dismissed":dismissed}))
}
#[test]
fn mcp_planning_fuzzy_source_ties_keep_first() {
    let rows = [(1, "Foo-A"), (2, "Foo-B")].map(|(id, s)| (id, s.into(), None, None));
    assert_eq!(find(&rows, "Foo").map(|row| &row.1), Some(&rows[0].1));
}
#[cfg(test)]
mod confirmation_tests {
    use super::*;
    #[test]
    fn mcp_source_workspace_uses_canonical_paths() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("repos/2");
        std::fs::create_dir_all(&workspace).unwrap();
        let canonical = std::fs::canonicalize(&workspace).unwrap();
        let data = std::fs::canonicalize(root.path()).unwrap();
        let reads = crate::working_drafts::source_reads::SourceReads::new(&data);
        let mixed = format!(
            "{}/repos/2",
            std::fs::canonicalize(root.path()).unwrap().display()
        );
        for path in [
            workspace.to_str().unwrap(),
            canonical.to_str().unwrap(),
            &mixed,
        ] {
            assert_eq!(
                reads.node_root(2, Some(path)),
                Some(canonical.clone()),
                "{path}"
            );
        }
        assert_eq!(reads.node_root(3, Some(workspace.to_str().unwrap())), None);
        assert_eq!(
            reads.node_root(2, Some(root.path().to_str().unwrap())),
            None
        );
    }
    #[cfg(unix)]
    #[test]
    fn mcp_source_workspace_requires_lexical_and_canonical_containment() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let data = std::fs::canonicalize(root.path()).unwrap().join("data");
        let workspace = data.join("repos/2");
        std::fs::create_dir_all(workspace.join("nested")).unwrap();
        let alias = root.path().join("data-alias");
        symlink(&data, &alias).unwrap();
        let shortcut = root.path().join("external-shortcut");
        symlink(&workspace, &shortcut).unwrap();
        let outside = root.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        symlink(&outside, workspace.join("escape")).unwrap();
        symlink(workspace.join("nested"), workspace.join("inside")).unwrap();
        symlink(&workspace, data.join("repos/3")).unwrap();
        for configured in [&data, &alias] {
            let reads = crate::working_drafts::source_reads::SourceReads::new(configured);
            for path in [
                workspace.clone(),
                workspace.join("nested"),
                workspace.join("inside"),
                configured.join("repos/2"),
            ] {
                assert_eq!(
                    reads.node_root(2, path.to_str()),
                    Some(std::fs::canonicalize(&path).unwrap()),
                    "{path:?}"
                );
            }
            for path in [
                &shortcut,
                &shortcut.join("nested"),
                &workspace.join("escape"),
            ] {
                assert_eq!(reads.node_root(2, path.to_str()), None, "{path:?}");
            }
            assert_eq!(reads.node_root(3, data.join("repos/3").to_str()), None);
        }
    }
    #[cfg(windows)]
    #[test]
    fn mcp_source_workspace_windows_case_alias_must_match_configuration() {
        use std::path::PathBuf;
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("repos/2");
        std::fs::create_dir_all(&workspace).unwrap();
        let upper = workspace.to_str().unwrap().to_uppercase();
        let data = std::fs::canonicalize(root.path()).unwrap();
        let upper_data = PathBuf::from(root.path().to_str().unwrap().to_uppercase());
        for (configured, allowed) in [(data.as_path(), false), (upper_data.as_path(), true)] {
            let reads = crate::working_drafts::source_reads::SourceReads::new(configured);
            assert_eq!(
                reads.node_root(2, Some(&upper)),
                allowed.then(|| std::fs::canonicalize(&workspace).unwrap())
            );
        }
    }
    fn fixture() -> (tempfile::TempDir, rusqlite::Connection) {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("print-partner.db");
        std::fs::write(
            &path,
            include_bytes!("../../tests/fixtures/required-units/unchanged.db"),
        )
        .unwrap();
        let db = rusqlite::Connection::open(path).unwrap();
        db.execute_batch(
            &pp_testkit::mcp_planning::SEED.replace("<data-dir>", root.path().to_str().unwrap()),
        )
        .unwrap();
        (root, db)
    }
    #[test]
    fn mcp_planning_confirmation_refusals_preserve_state() {
        for (changed, apply, detail) in [
            (
                true,
                true,
                "Source changed during confirmation preparation; propose again",
            ),
            (
                true,
                false,
                "Source changed during proposal preparation; try again",
            ),
            (false, true, "Source not found: Gone"),
        ] {
            let (root, mut db) = fixture();
            let path = root.path().join("print-partner.db");
            let before = pp_testkit::mcp_planning::state(&path).unwrap();
            let tx = db.transaction().unwrap();
            let mut request = Request::new(
                1,
                "add_addon".into(),
                json!({"source_name":"Addon","suggested_excludes":["x.stl"]}),
                apply.then(|| json!({})),
            );
            let result = if changed {
                request.source_stamp = sources(&tx, "default")
                    .unwrap()
                    .into_iter()
                    .find(|s| s.0 == 2);
                request.source_allowed = true;
                tx.execute(
                    "UPDATE projects SET last_synced_at='changed' WHERE id=2",
                    [],
                )
                .unwrap();
                execute(
                    &tx,
                    "default",
                    &request,
                    &root.path().join("repos"),
                    &AtomicBool::new(false),
                )
            } else {
                confirm_addon(
                    &tx,
                    "default",
                    &request,
                    &(999, "Gone".into(), None, None),
                    &root.path().join("repos"),
                    &AtomicBool::new(false),
                )
            }
            .unwrap();
            assert_eq!(
                result,
                if apply {
                    json!({"ok":false,"detail":detail})
                } else {
                    json!({"error":detail})
                }
            );
            tx.commit().unwrap();
            assert_eq!(before, pp_testkit::mcp_planning::state(&path).unwrap());
        }
    }
}
