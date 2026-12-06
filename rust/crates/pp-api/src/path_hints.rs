//! Writable SQLite path-hints HTTP routes (`GRE-2083`, `GRE-433`).
//!
//! Serves `GET /api/v2/path-hints`, `PUT /api/v2/path-hints`,
//! `POST /api/v2/path-hints/import`, and `POST /api/v2/path-hints/reset`.
//! All mutations persist only in SQLite (`pp_storage::path_hints`); Rust never
//! writes `path-hints.yaml` or `path-hints.json` on disk.

use crate::{
    accepted::{AcceptedHttpConfig, Gate, internal, ok_json},
    client_contract::{ClientRoute, route},
    kit_catalog::{invalid_body, prob},
    loopback::PresentedCredential,
    problem::{self, Problem, ProblemCode, ProblemType, ToProblem},
};
use axum::{
    Extension, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, header},
    response::Response,
    routing::{get, post},
};
#[cfg(feature = "codegen")]
use pp_storage::build_graph::wire::RequiredNullable;
use pp_storage::path_hints::{
    MAX_PATH_HINTS_BYTES, PathHintRule, PathHints, PathHintsClient, PathHintsDocumentFormat,
    PathHintsError, StoredPathHints,
};
use serde::{Deserialize, Serialize};

// ast-grep-ignore: no-writer-family-literal -- HTTP route path for SQLite-backed path hints (no disk YAML writes).
const ROUTE_HINTS: &str = "/api/v2/path-hints";
// ast-grep-ignore: no-writer-family-literal -- HTTP route path for SQLite-backed path hints import (no disk YAML writes).
const ROUTE_IMPORT: &str = "/api/v2/path-hints/import";
// ast-grep-ignore: no-writer-family-literal -- HTTP route path for SQLite-backed path hints reset (no disk YAML writes).
const ROUTE_RESET: &str = "/api/v2/path-hints/reset";

/// Allow a `MAX_PATH_HINTS_BYTES` (512 KiB) document plus JSON request framing to
/// reach `PathHintsClient` so oversize documents answer `path_hints_too_large` (413).
const BODY_LIMIT: usize = 1024 * 1024;

#[rustfmt::skip]
pub const CLIENT_ROUTES: [ClientRoute; 4] = [
    route("readPathHints", "GET", ROUTE_HINTS, None, "PathHintsState"),
    route("replacePathHints", "PUT", ROUTE_HINTS, Some("ReplacePathHintsRequest"), "PathHintsState"),
    route("importPathHints", "POST", ROUTE_IMPORT, Some("ImportPathHintsRequest"), "PathHintsState"),
    route("resetPathHints", "POST", ROUTE_RESET, Some("ResetPathHintsRequest"), "PathHintsState"),
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct PathHintRuleView {
    pub path: String,
    pub option_group: String,
    pub variant_id: String,
    #[cfg_attr(feature = "codegen", schemars(with = "RequiredNullable<String>"))]
    pub label: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct PathHintsView {
    pub version: u32,
    pub rules: Vec<PathHintRuleView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct PathHintsState {
    pub version: u32,
    pub revision: u64,
    pub is_default: bool,
    #[cfg_attr(feature = "codegen", schemars(with = "RequiredNullable<String>"))]
    pub updated_at: Option<String>,
    pub hints: PathHintsView,
}

impl From<PathHintRule> for PathHintRuleView {
    fn from(r: PathHintRule) -> Self {
        Self {
            path: r.path,
            option_group: r.option_group,
            variant_id: r.variant_id,
            label: r.label,
        }
    }
}

impl From<PathHints> for PathHintsView {
    fn from(h: PathHints) -> Self {
        Self {
            version: h.version,
            rules: h.rules.into_iter().map(PathHintRuleView::from).collect(),
        }
    }
}

impl From<StoredPathHints> for PathHintsState {
    fn from(s: StoredPathHints) -> Self {
        Self {
            version: s.version,
            revision: s.revision,
            is_default: s.is_default,
            updated_at: s.updated_at,
            hints: s.hints.into(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct PathHintRuleInput {
    pub path: String,
    pub option_group: String,
    pub variant_id: String,
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct PathHintsInput {
    pub version: u32,
    pub rules: Vec<PathHintRuleInput>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct ReplacePathHintsRequest {
    pub hints: PathHintsInput,
    #[serde(default)]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub enum PathHintsImportFormat {
    Json,
    Yaml,
    #[default]
    Auto,
}

#[rustfmt::skip]
impl From<PathHintsImportFormat> for PathHintsDocumentFormat {
    fn from(v: PathHintsImportFormat) -> Self {
        match v { PathHintsImportFormat::Json => Self::Json, PathHintsImportFormat::Yaml => Self::Yaml, PathHintsImportFormat::Auto => Self::Auto }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct ImportPathHintsRequest {
    pub document: String,
    #[serde(default)]
    pub format: Option<PathHintsImportFormat>,
    #[serde(default)]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct ResetPathHintsRequest {
    #[serde(default)]
    pub expected_revision: Option<u64>,
}

impl From<PathHintRuleInput> for PathHintRule {
    fn from(r: PathHintRuleInput) -> Self {
        Self {
            path: r.path,
            option_group: r.option_group,
            variant_id: r.variant_id,
            label: r.label,
        }
    }
}

impl From<PathHintsInput> for PathHints {
    fn from(h: PathHintsInput) -> Self {
        Self {
            version: h.version,
            rules: h.rules.into_iter().map(PathHintRule::from).collect(),
        }
    }
}

impl ToProblem for PathHintsError {
    #[rustfmt::skip]
    fn to_problem(&self) -> Problem {
        use ProblemCode::*;
        use ProblemType::*;
        match self {
            Self::Invalid(e) => prob(Validation, 400, &e.to_string(), InvalidPathHints),
            Self::Conflict { current_revision: r } => prob(Conflict, 409, &format!("Path hints changed (current revision {r})"), PathHintsChanged),
            Self::TooLarge => prob(MalformedRequest, 413, &format!("Path hints document exceeds {MAX_PATH_HINTS_BYTES} byte limit"), PathHintsTooLarge),
            Self::StoredInvalid => prob(Internal, 500, "Stored path hints document is unreadable", PathHintsUnreadable),
            Self::Writer(f) => f.to_problem(),
        }
    }
}

fn refuse_path_hints_error(err: &PathHintsError) -> Response {
    let mut extensions = serde_json::Map::new();
    if let PathHintsError::Conflict { current_revision } = err {
        extensions.insert(
            "current_revision".into(),
            serde_json::json!(current_revision),
        );
    }
    problem::build(err.to_problem(), extensions)
}

#[derive(Clone)]
struct App {
    gate: Gate,
    client: PathHintsClient,
}

/// Mounts `/api/v2/path-hints`, `/api/v2/path-hints/import`, and
/// `/api/v2/path-hints/reset` when `PP_DESKTOP_REBUILD` was `1` or `true`.
pub fn path_hints_router(config: AcceptedHttpConfig, client: PathHintsClient) -> Router {
    let Some(gate) = Gate::open(config) else {
        return Router::new();
    };
    let routes = Router::new()
        .route(ROUTE_HINTS, get(read).put(replace))
        .route(ROUTE_IMPORT, post(import))
        .route(ROUTE_RESET, post(reset))
        .layer(DefaultBodyLimit::max(BODY_LIMIT));
    gate.guard(routes).with_state(App { gate, client })
}

async fn run_op(
    app: &App,
    op: impl FnOnce(
        PathHintsClient,
        std::sync::Arc<std::sync::atomic::AtomicBool>,
        std::time::Duration,
    ) -> Result<StoredPathHints, PathHintsError>
    + Send
    + 'static,
) -> Response {
    let client = app.client.clone();
    match app.gate.blocking(move |c, w| op(client, c, w)).await {
        Ok(Ok(stored)) => ok_json(&PathHintsState::from(stored)),
        Ok(Err(err)) => refuse_path_hints_error(&err),
        Err(_) => internal(),
    }
}

async fn refuse_after_auth(
    app: &App,
    presented: PresentedCredential,
    refusal: Response,
) -> Response {
    let client = app.client.clone();
    match app
        .gate
        .blocking(move |c, w| client.read(presented.into_credential(), &c, w))
        .await
    {
        Ok(Ok(_)) => refusal,
        Ok(Err(err)) => refuse_path_hints_error(&err),
        Err(_) => internal(),
    }
}

async fn parse_or_refuse<T: serde::de::DeserializeOwned>(
    app: &App,
    p: &PresentedCredential,
    body: &[u8],
) -> Result<T, Box<Response>> {
    match problem::parse_body::<T>(body) {
        Ok(req) => Ok(req),
        Err(errs) => Err(Box::new(
            refuse_after_auth(
                app,
                p.clone(),
                invalid_body(ProblemCode::InvalidPathHints, body, errs),
            )
            .await,
        )),
    }
}

async fn read(State(app): State<App>, Extension(p): Extension<PresentedCredential>) -> Response {
    run_op(&app, move |client, c, w| {
        client.read(p.into_credential(), &c, w)
    })
    .await
}

async fn replace(
    State(app): State<App>,
    Extension(p): Extension<PresentedCredential>,
    body: Bytes,
) -> Response {
    let req = match parse_or_refuse::<ReplacePathHintsRequest>(&app, &p, &body).await {
        Ok(r) => r,
        Err(resp) => return *resp,
    };
    let hints = PathHints::from(req.hints);
    run_op(&app, move |client, c, w| {
        client.replace(p.into_credential(), hints, req.expected_revision, &c, w)
    })
    .await
}

async fn import(
    State(app): State<App>,
    Extension(p): Extension<PresentedCredential>,
    body: Bytes,
) -> Response {
    let req = match parse_or_refuse::<ImportPathHintsRequest>(&app, &p, &body).await {
        Ok(r) => r,
        Err(resp) => return *resp,
    };
    run_op(&app, move |client, c, w| {
        client.import_document(
            p.into_credential(),
            &req.document,
            req.format.unwrap_or_default().into(),
            req.expected_revision,
            &c,
            w,
        )
    })
    .await
}

async fn reset(
    State(app): State<App>,
    Extension(p): Extension<PresentedCredential>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let is_json = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"));
    let req = if body.is_empty() && !is_json {
        ResetPathHintsRequest::default()
    } else {
        match parse_or_refuse::<ResetPathHintsRequest>(&app, &p, &body).await {
            Ok(r) => r,
            Err(resp) => return *resp,
        }
    };
    run_op(&app, move |client, c, w| {
        client.reset_to_default(p.into_credential(), req.expected_revision, &c, w)
    })
    .await
}

#[cfg(feature = "codegen")]
pub fn client_document(document: &mut serde_json::Value) -> Result<(), serde_json::Error> {
    use crate::client_contract::codegen::{request, served};
    use serde_json::{json, to_value};

    let dtos = &mut document["dtos"];
    dtos["PathHintsState"] = to_value(schemars::schema_for!(PathHintsState))?;
    dtos["ReplacePathHintsRequest"] = to_value(schemars::schema_for!(ReplacePathHintsRequest))?;
    dtos["ImportPathHintsRequest"] = to_value(schemars::schema_for!(ImportPathHintsRequest))?;
    dtos["ResetPathHintsRequest"] = to_value(schemars::schema_for!(ResetPathHintsRequest))?;
    if let Some(routes) = document["routes"].as_array_mut() {
        for r in CLIENT_ROUTES {
            routes.push(to_value(r)?);
        }
    }
    let st = |revision, is_default, ts: Option<&str>, rules| {
        PathHintsState::from(StoredPathHints {
            version: 1,
            revision,
            is_default,
            updated_at: ts.map(str::to_owned),
            hints: PathHints { version: 1, rules },
        })
    };
    let populated = vec![PathHintRule {
        path: "**/electronics/**".into(),
        option_group: "controller".into(),
        variant_id: "stock".into(),
        label: Some("Electronics".into()),
    }];
    let empty_hints = json!({"version": 1, "rules": []});
    let (rh, ih, zh) = (
        "ReplacePathHintsRequest",
        "ImportPathHintsRequest",
        "ResetPathHintsRequest",
    );
    let mut fx = vec![
        served("PathHintsState", "default", st(0, true, None, Vec::new()))?,
        served(
            "PathHintsState",
            "populated",
            st(2, false, Some("2026-11-29T00:00:00.000Z"), populated),
        )?,
        request::<ReplacePathHintsRequest>(rh, "empty", json!({"hints": empty_hints})),
        request::<ReplacePathHintsRequest>(
            rh,
            "extra-field",
            json!({"hints": empty_hints, "extra": true}),
        ),
        request::<ImportPathHintsRequest>(
            ih,
            "yaml",
            json!({"document": "version: 1\nrules: []\n"}),
        ),
        request::<ImportPathHintsRequest>(
            ih,
            "extra-field",
            json!({"document": "version: 1\nrules: []\n", "extra": true}),
        ),
        request::<ResetPathHintsRequest>(zh, "empty", json!({})),
        request::<ResetPathHintsRequest>(zh, "extra-field", json!({"extra": true})),
    ];
    if let Some(all) = document["fixtures"].as_array_mut() {
        all.append(&mut fx);
    }
    Ok(())
}

#[rustfmt::skip]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::kit_catalog::tests::{ORIGIN, OWNER, add_foreign_session, check_problem_case, err, multi_user_policy, send};
    use axum::http::StatusCode;
    use pp_storage::{
        Limits, WriterFailure, WriterOwner,
        auth::{AuthFailure, AuthPolicy, FirstUserTenant, RegistrationPolicy, SessionTenantPolicy},
        path_hints::PathHintsValidationError,
    };
    use pp_testkit::Installation;
    use serde_json::{Value, json};

    const OTHER: &str = "pp_session=path-hints-foreign";

    fn must<T, E: std::fmt::Display>(res: Result<T, E>, ctx: &str) -> T {
        match res {
            Ok(v) => v,
            Err(e) => panic!("{ctx}: {e}"),
        }
    }

    async fn owner_call(app: &Router, m: &str, p: &str, b: Option<&str>) -> (StatusCode, Value) {
        send(app, m, p, b, Some(OWNER)).await
    }

    fn mount(data: &Installation, policy: AuthPolicy, flag: Option<&str>) -> (WriterOwner, Router) {
        let (owner, _) = must(WriterOwner::open(data.path(), Limits::default()), "open writer");
        let config = must(AcceptedHttpConfig::from_startup(ORIGIN, "default", flag), "config");
        let client = must(owner.path_hints(policy), "path_hints client");
        (owner, path_hints_router(config, client))
    }

    fn assert_no_disk_path_hints(root: &std::path::Path) {
        for rel in [
            // ast-grep-ignore: no-writer-family-literal -- Asserts zero disk YAML/JSON files are written.
            "path-hints.yaml",
            // ast-grep-ignore: no-writer-family-literal -- Asserts zero disk YAML/JSON files are written.
            "path-hints.json",
            // ast-grep-ignore: no-writer-family-literal -- Asserts zero disk YAML/JSON files are written.
            "manifests/path-hints.yaml",
            // ast-grep-ignore: no-writer-family-literal -- Asserts zero disk YAML/JSON files are written.
            "manifests/path-hints.json",
        ] {
            assert!(!root.join(rel).exists(), "unexpected disk file {rel}");
        }
    }

    #[tokio::test]
    async fn path_hints_to_problem_covers_every_variant_and_canary() {
        let cases: [(PathHintsError, u16, ProblemType, Option<&str>); 6] = [
            (PathHintsError::Invalid(PathHintsValidationError::InvalidVersion(2)), 400, ProblemType::Validation, Some("invalid_path_hints")),
            (PathHintsError::Conflict { current_revision: 3 }, 409, ProblemType::Conflict, Some("path_hints_changed")),
            (PathHintsError::TooLarge, 413, ProblemType::MalformedRequest, Some("path_hints_too_large")),
            (PathHintsError::StoredInvalid, 500, ProblemType::Internal, Some("path_hints_unreadable")),
            (PathHintsError::Writer(WriterFailure::Auth(AuthFailure::SessionRequired)), 401, ProblemType::Unauthenticated, None),
            // ast-grep-ignore: no-writer-family-literal -- Synthetic canary SQL/path string verifying zero error leaks.
            (PathHintsError::Writer(WriterFailure::Internal(anyhow::anyhow!("SELECT * FROM path_hints /tmp/path-hints/canary-7f3a"))), 500, ProblemType::Internal, None),
        ];
        for (e, status, kind, code) in cases {
            let body = check_problem_case(refuse_path_hints_error(&e), status, kind, code, "canary-7f3a").await;
            assert!(!body.to_string().contains("SELECT"));
            if let PathHintsError::Conflict { current_revision } = e {
                assert_eq!(body["current_revision"], json!(current_revision));
            }
        }
    }

    #[tokio::test]
    async fn path_hints_auth_flag_and_tenant_isolation() {
        let data = must(Installation::with_authenticated_fixture(), "fixture");
        add_foreign_session(&data, "path-hints-foreign");
        let (owner_off, off) = mount(&data, multi_user_policy(), None);
        assert_eq!(owner_call(&off, "GET", ROUTE_HINTS, None).await.0, 404);
        drop(off);
        must(owner_off.shutdown(), "shutdown off");

        let (owner, app) = mount(&data, multi_user_policy(), Some("1"));
        for cred in [None, Some("pp_session=bogus")] {
            for (m, p, b) in [
                ("GET", ROUTE_HINTS, None),
                ("PUT", ROUTE_HINTS, Some("{}")),
                ("POST", ROUTE_IMPORT, Some("{}")),
                ("POST", ROUTE_RESET, Some("{}")),
            ] {
                assert_eq!(send(&app, m, p, b, cred).await.0, 401);
            }
        }

        let put = r#"{"hints":{"version":1,"rules":[{"path":"**/custom/**","option_group":"toolhead","variant_id":"dragon","label":"Dragon"}]},"expected_revision":0}"#;
        let (st, owner_put) = owner_call(&app, "PUT", ROUTE_HINTS, Some(put)).await;
        assert_eq!((st, &owner_put["revision"], &owner_put["is_default"]), (StatusCode::OK, &json!(1), &json!(false)));

        let (st_o, other_get) = send(&app, "GET", ROUTE_HINTS, None, Some(OTHER)).await;
        assert_eq!((st_o, &other_get["revision"], &other_get["is_default"]), (StatusCode::OK, &json!(0), &json!(true)));
        assert_eq!(other_get["hints"]["rules"].as_array().map(Vec::len), Some(3));

        assert_eq!(send(&app, "POST", ROUTE_RESET, Some("{}"), Some(OTHER)).await.0, 200);
        let (_, owner_get) = owner_call(&app, "GET", ROUTE_HINTS, None).await;
        assert_eq!(owner_get["revision"], 1);
        assert_eq!(owner_get["hints"]["rules"][0]["variant_id"], "dragon");
        drop(app);
        must(owner.shutdown(), "shutdown");
    }

    #[tokio::test]
    async fn path_hints_crud_cas_validation_oversize_and_zero_disk_writes() {
        let data = must(Installation::with_authenticated_fixture(), "fixture");
        let policy = AuthPolicy { registration: RegistrationPolicy::FirstAccountOnly, session_tenant: SessionTenantPolicy::SingleAccountDefault, first_user: FirstUserTenant::NewUser };
        let (owner, app) = mount(&data, policy, Some("1"));

        let (st, initial) = owner_call(&app, "GET", ROUTE_HINTS, None).await;
        assert_eq!((st, &initial["version"], &initial["revision"], &initial["is_default"], &initial["updated_at"]), (StatusCode::OK, &json!(1), &json!(0), &json!(true), &Value::Null));
        assert_eq!(initial["hints"]["rules"].as_array().map(Vec::len), Some(3));

        let sample_put = r#"{"hints":{"version":1,"rules":[{"path":"**/extruder/**","option_group":"extruder","variant_id":"orbiter"}]},"expected_revision":1}"#;
        let conf = err(&app, "PUT", ROUTE_HINTS, sample_put, 409, "path_hints_changed").await;
        assert_eq!(conf["current_revision"], 0);

        let valid_put = sample_put.replace("\"expected_revision\":1", "\"expected_revision\":0");
        let (st, rev1) = owner_call(&app, "PUT", ROUTE_HINTS, Some(&valid_put)).await;
        assert_eq!((st, &rev1["revision"], &rev1["is_default"]), (StatusCode::OK, &json!(1), &json!(false)));
        assert!(rev1["updated_at"].is_string());
        assert_eq!(rev1["hints"]["rules"][0]["label"], Value::Null);

        let yaml_import = r#"{"document":"version: 1\nrules:\n  - path: \"**/skirts/**\"\n    option_group: extras\n    variant_id: skirts\n    label: Skirts\n","format":"yaml","expected_revision":1}"#;
        let (st, rev2) = owner_call(&app, "POST", ROUTE_IMPORT, Some(yaml_import)).await;
        assert_eq!((st.as_u16(), rev2["revision"].as_u64()), (200, Some(2)));
        assert_eq!(rev2["hints"]["rules"][0]["label"], "Skirts");

        let huge = json!({"document": format!("version: 1\nrules:\n  - path: \"{}\"\n    option_group: g\n    variant_id: v\n", "x".repeat(MAX_PATH_HINTS_BYTES)), "format": "yaml"}).to_string();
        let bad_cases = [
            ("PUT", ROUTE_HINTS, r#"{"hints":{"version":1,"rules":[]},"unknown":1}"#, 400, "invalid_path_hints"),
            ("PUT", ROUTE_HINTS, r#"{"hints":{"version":2,"rules":[]}}"#, 400, "invalid_path_hints"),
            ("PUT", ROUTE_HINTS, r#"{"hints":{"version":1,"rules":[{"path":" ","option_group":"g","variant_id":"v"}]}}"#, 400, "invalid_path_hints"),
            ("PUT", ROUTE_HINTS, "not-json", 400, "invalid_path_hints"),
            ("POST", ROUTE_IMPORT, r#"{"document":"not: [valid: yaml","format":"yaml"}"#, 400, "invalid_path_hints"),
            ("POST", ROUTE_IMPORT, huge.as_str(), 413, "path_hints_too_large"),
        ];
        for (m, p, b, st, code) in bad_cases {
            err(&app, m, p, b, st, code).await;
        }
        let r = err(&app, "POST", ROUTE_RESET, r#"{"expected_revision":1}"#, 409, "path_hints_changed").await;
        assert_eq!(r["current_revision"], 2);

        for body in [Some(r#"{"expected_revision":2}"#), None] {
            let (st, resp) = owner_call(&app, "POST", ROUTE_RESET, body).await;
            assert_eq!((st.as_u16(), &resp), (200, &initial));
        }

        assert_no_disk_path_hints(data.path());
        drop(app);
        must(owner.shutdown(), "shutdown");
    }
}
