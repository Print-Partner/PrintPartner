//! Writable SQLite kit catalog HTTP routes (`GRE-2079`, `GRE-1963`).
//!
//! Serves `GET /api/v2/kit-catalog`, `PUT /api/v2/kit-catalog`,
//! `POST /api/v2/kit-catalog/import`, and `POST /api/v2/kit-catalog/reset`.
//! All mutations persist only in SQLite (`pp_storage::kit_catalog`); Rust never
//! writes `kit-catalog.yaml` or `kit-catalog.json` on disk.

use crate::{
    accepted::{AcceptedHttpConfig, Gate, internal, ok_json},
    client_contract::{ClientRoute, route},
    loopback::PresentedCredential,
    problem::{self, FieldError, Problem, ProblemCode, ProblemType, ToProblem},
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
use pp_storage::kit_catalog::{
    AddonCategory, AddonRule, AddonSourceEntry, BaseEntry, CatalogDocumentFormat, CatalogId,
    KitCatalog, KitCatalogClient, KitCatalogError, KitCatalogValidationError, MAX_CATALOG_BYTES,
    SelectionValue, StackPreset, StoredKitCatalog,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

// ast-grep-ignore: no-writer-family-literal -- HTTP route path for SQLite-backed kit catalog (no disk YAML writes).
const ROUTE_CATALOG: &str = "/api/v2/kit-catalog";
// ast-grep-ignore: no-writer-family-literal -- HTTP route path for SQLite-backed kit catalog import (no disk YAML writes).
const ROUTE_IMPORT: &str = "/api/v2/kit-catalog/import";
// ast-grep-ignore: no-writer-family-literal -- HTTP route path for SQLite-backed kit catalog reset (no disk YAML writes).
const ROUTE_RESET: &str = "/api/v2/kit-catalog/reset";

/// Allow a `MAX_CATALOG_BYTES` (512 KiB) document plus JSON request framing to
/// reach `KitCatalogClient` so oversize documents answer `kit_catalog_too_large` (413).
const BODY_LIMIT: usize = 1024 * 1024;

#[rustfmt::skip]
pub const CLIENT_ROUTES: [ClientRoute; 4] = [
    route("readKitCatalog", "GET", ROUTE_CATALOG, None, "KitCatalogState"),
    route("replaceKitCatalog", "PUT", ROUTE_CATALOG, Some("ReplaceKitCatalogRequest"), "KitCatalogState"),
    route("importKitCatalog", "POST", ROUTE_IMPORT, Some("ImportKitCatalogRequest"), "KitCatalogState"),
    route("resetKitCatalog", "POST", ROUTE_RESET, Some("ResetKitCatalogRequest"), "KitCatalogState"),
];

macro_rules! map_enum {
    ($a:ident <=> $b:ident { $($v:ident $(($x:ident))?),+ }) => {
        impl From<$a> for $b {
            fn from(v: $a) -> Self { match v { $($a::$v $(($x))? => $b::$v $(($x))?),+ } }
        }
        impl From<$b> for $a {
            fn from(v: $b) -> Self { match v { $($b::$v $(($x))? => $a::$v $(($x))?),+ } }
        }
    };
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub enum AddonRuleWire {
    #[default]
    PickOne,
    PickAny,
}
map_enum!(AddonRule <=> AddonRuleWire { PickOne, PickAny });

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub enum SelectionValueWire {
    Single(String),
    Multiple(Vec<String>),
}
map_enum!(SelectionValue <=> SelectionValueWire { Single(s), Multiple(m) });

macro_rules! dual_dto {
    (
        $view:ident / $input:ident {
            req: [ $($rf:ident : $rt:ty),* $(,)? ],
            opt_str: [ $($of:ident),* $(,)? ],
            coll: [ $($cf:ident : $ct:ty),* $(,)? ] $(,)?
        }
    ) => {
        #[derive(Clone, Debug, PartialEq, Eq, Serialize)]
        #[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
        pub struct $view {
            $(pub $rf: $rt,)*
            $(#[cfg_attr(feature = "codegen", schemars(with = "RequiredNullable<String>"))] pub $of: Option<String>,)*
            $(pub $cf: $ct,)*
        }

        #[derive(Clone, Debug, Deserialize)]
        #[serde(deny_unknown_fields)]
        #[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
        pub struct $input {
            $(pub $rf: $rt,)*
            $(#[serde(default)] pub $of: Option<String>,)*
            $(#[serde(default)] pub $cf: $ct,)*
        }
    };
}

dual_dto!(BaseEntryView / BaseEntryInput {
    req: [source_name: String],
    opt_str: [label, printer_family],
    coll: [default_addons: Vec<String>, compatible_addons: Vec<String>],
});

dual_dto!(AddonSourceEntryView / AddonSourceEntryInput {
    req: [name: String],
    opt_str: [variant_id, label],
    coll: [compatible_bases: Vec<String>],
});

dual_dto!(StackPresetView / StackPresetInput {
    req: [base: String],
    opt_str: [label, base_tag, base_branch],
    coll: [addon_sources: Vec<String>, default_selections: BTreeMap<String, SelectionValueWire>],
});

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct AddonCategoryView {
    #[cfg_attr(feature = "codegen", schemars(with = "RequiredNullable<String>"))]
    pub label: Option<String>,
    pub rule: AddonRuleWire,
    #[cfg_attr(feature = "codegen", schemars(with = "RequiredNullable<String>"))]
    pub replaces_slot: Option<String>,
    pub sources: Vec<AddonSourceEntryView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct KitCatalogView {
    pub version: u32,
    pub bases: BTreeMap<String, BaseEntryView>,
    pub addon_categories: BTreeMap<String, AddonCategoryView>,
    pub stack_presets: BTreeMap<String, StackPresetView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct KitCatalogState {
    pub version: u32,
    pub revision: u64,
    pub is_default: bool,
    #[cfg_attr(feature = "codegen", schemars(with = "RequiredNullable<String>"))]
    pub updated_at: Option<String>,
    pub catalog: KitCatalogView,
}

fn id_strings(xs: Vec<CatalogId>) -> Vec<String> {
    xs.into_iter().map(|i| i.as_str().to_owned()).collect()
}

fn map_views<V, W>(src: BTreeMap<CatalogId, V>, f: impl Fn(V) -> W) -> BTreeMap<String, W> {
    src.into_iter()
        .map(|(k, v)| (k.as_str().to_owned(), f(v)))
        .collect()
}

fn base_view(b: BaseEntry) -> BaseEntryView {
    BaseEntryView {
        label: b.label,
        source_name: b.source_name,
        printer_family: b.printer_family,
        default_addons: b.default_addons,
        compatible_addons: id_strings(b.compatible_addons),
    }
}

#[rustfmt::skip]
impl From<KitCatalog> for KitCatalogView {
    fn from(c: KitCatalog) -> Self {
        Self {
            version: c.version,
            bases: map_views(c.bases, base_view),
            addon_categories: map_views(c.addon_categories, |cat| AddonCategoryView {
                label: cat.label, rule: cat.rule.into(), replaces_slot: cat.replaces_slot,
                sources: cat.sources.into_iter().map(|s| AddonSourceEntryView {
                    name: s.name, variant_id: s.variant_id, label: s.label, compatible_bases: id_strings(s.compatible_bases),
                }).collect(),
            }),
            stack_presets: map_views(c.stack_presets, |p| StackPresetView {
                label: p.label, base: p.base.as_str().to_owned(), base_tag: p.base_tag, base_branch: p.base_branch,
                addon_sources: p.addon_sources,
                default_selections: p.default_selections.into_iter().map(|(g, s)| (g, s.into())).collect(),
            }),
        }
    }
}

impl From<StoredKitCatalog> for KitCatalogState {
    fn from(s: StoredKitCatalog) -> Self {
        Self {
            version: s.version,
            revision: s.revision,
            is_default: s.is_default,
            updated_at: s.updated_at,
            catalog: s.catalog.into(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct AddonCategoryInput {
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub rule: Option<AddonRuleWire>,
    #[serde(default)]
    pub replaces_slot: Option<String>,
    #[serde(default)]
    pub sources: Vec<AddonSourceEntryInput>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct KitCatalogInput {
    pub version: u32,
    pub bases: BTreeMap<String, BaseEntryInput>,
    pub addon_categories: BTreeMap<String, AddonCategoryInput>,
    pub stack_presets: BTreeMap<String, StackPresetInput>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct ReplaceKitCatalogRequest {
    pub catalog: KitCatalogInput,
    #[serde(default)]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub enum CatalogImportFormat {
    Json,
    Yaml,
    #[default]
    Auto,
}

#[rustfmt::skip]
impl From<CatalogImportFormat> for CatalogDocumentFormat {
    fn from(v: CatalogImportFormat) -> Self {
        match v { CatalogImportFormat::Json => Self::Json, CatalogImportFormat::Yaml => Self::Yaml, CatalogImportFormat::Auto => Self::Auto }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct ImportKitCatalogRequest {
    pub document: String,
    #[serde(default)]
    pub format: Option<CatalogImportFormat>,
    #[serde(default)]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct ResetKitCatalogRequest {
    #[serde(default)]
    pub expected_revision: Option<u64>,
}

fn parse_ids(raw: Vec<String>) -> Result<Vec<CatalogId>, KitCatalogValidationError> {
    raw.into_iter().map(|s| CatalogId::parse(&s)).collect()
}

fn try_map_entries<I, O>(
    src: BTreeMap<String, I>,
    f: impl Fn(I) -> Result<O, KitCatalogValidationError>,
) -> Result<BTreeMap<CatalogId, O>, KitCatalogValidationError> {
    src.into_iter()
        .map(|(id, v)| Ok((CatalogId::parse(&id)?, f(v)?)))
        .collect()
}

fn try_cat(c: AddonCategoryInput) -> Result<AddonCategory, KitCatalogValidationError> {
    let sources = c
        .sources
        .into_iter()
        .map(|s| {
            Ok(AddonSourceEntry {
                name: s.name,
                variant_id: s.variant_id,
                label: s.label,
                compatible_bases: parse_ids(s.compatible_bases)?,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(AddonCategory {
        label: c.label,
        rule: c.rule.unwrap_or_default().into(),
        replaces_slot: c.replaces_slot,
        sources,
    })
}

impl TryFrom<KitCatalogInput> for KitCatalog {
    type Error = KitCatalogValidationError;

    fn try_from(input: KitCatalogInput) -> Result<Self, Self::Error> {
        Ok(Self {
            version: input.version,
            bases: try_map_entries(input.bases, |b| {
                Ok(BaseEntry {
                    label: b.label,
                    source_name: b.source_name,
                    printer_family: b.printer_family,
                    default_addons: b.default_addons,
                    compatible_addons: parse_ids(b.compatible_addons)?,
                })
            })?,
            addon_categories: try_map_entries(input.addon_categories, try_cat)?,
            stack_presets: try_map_entries(input.stack_presets, |p| {
                Ok(StackPreset {
                    label: p.label,
                    base: CatalogId::parse(&p.base)?,
                    base_tag: p.base_tag,
                    base_branch: p.base_branch,
                    addon_sources: p.addon_sources,
                    default_selections: p
                        .default_selections
                        .into_iter()
                        .map(|(g, s)| (g, s.into()))
                        .collect(),
                })
            })?,
        })
    }
}

pub(crate) fn prob(kind: ProblemType, status: u16, detail: &str, code: ProblemCode) -> Problem {
    Problem::new(kind, status, detail).with_problem_code(code)
}

impl ToProblem for KitCatalogError {
    #[rustfmt::skip]
    fn to_problem(&self) -> Problem {
        use ProblemCode::*;
        use ProblemType::*;
        match self {
            Self::Invalid(e) => prob(Validation, 400, &e.to_string(), InvalidKitCatalog),
            Self::Conflict { current_revision: r } => prob(Conflict, 409, &format!("Kit catalog changed (current revision {r})"), KitCatalogChanged),
            Self::TooLarge => prob(MalformedRequest, 413, &format!("Kit catalog exceeds {MAX_CATALOG_BYTES} byte limit"), KitCatalogTooLarge),
            Self::StoredInvalid => prob(Internal, 500, "Stored kit catalog is unreadable", KitCatalogUnreadable),
            Self::Writer(f) => f.to_problem(),
        }
    }
}

fn refuse_catalog_error(err: &KitCatalogError) -> Response {
    let mut extensions = serde_json::Map::new();
    if let KitCatalogError::Conflict { current_revision } = err {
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
    client: KitCatalogClient,
}

/// Mounts `/api/v2/kit-catalog`, `/api/v2/kit-catalog/import`, and
/// `/api/v2/kit-catalog/reset` when `PP_DESKTOP_REBUILD` was `1` or `true`.
pub fn kit_catalog_router(config: AcceptedHttpConfig, client: KitCatalogClient) -> Router {
    let Some(gate) = Gate::open(config) else {
        return Router::new();
    };
    let routes = Router::new()
        .route(ROUTE_CATALOG, get(read).put(replace))
        .route(ROUTE_IMPORT, post(import))
        .route(ROUTE_RESET, post(reset))
        .layer(DefaultBodyLimit::max(BODY_LIMIT));
    gate.guard(routes).with_state(App { gate, client })
}

async fn run_op(
    app: &App,
    op: impl FnOnce(
        KitCatalogClient,
        std::sync::Arc<std::sync::atomic::AtomicBool>,
        std::time::Duration,
    ) -> Result<StoredKitCatalog, KitCatalogError>
    + Send
    + 'static,
) -> Response {
    let client = app.client.clone();
    match app.gate.blocking(move |c, w| op(client, c, w)).await {
        Ok(Ok(stored)) => ok_json(&KitCatalogState::from(stored)),
        Ok(Err(err)) => refuse_catalog_error(&err),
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
        Ok(Err(err)) => refuse_catalog_error(&err),
        Err(_) => internal(),
    }
}

async fn read(State(app): State<App>, Extension(p): Extension<PresentedCredential>) -> Response {
    run_op(&app, move |client, c, w| {
        client.read(p.into_credential(), &c, w)
    })
    .await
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
                invalid_body(ProblemCode::InvalidKitCatalog, body, errs),
            )
            .await,
        )),
    }
}

async fn replace(
    State(app): State<App>,
    Extension(p): Extension<PresentedCredential>,
    body: Bytes,
) -> Response {
    let req = match parse_or_refuse::<ReplaceKitCatalogRequest>(&app, &p, &body).await {
        Ok(r) => r,
        Err(resp) => return *resp,
    };
    let catalog = match KitCatalog::try_from(req.catalog) {
        Ok(c) => c,
        Err(e) => {
            return refuse_after_auth(&app, p, refuse_catalog_error(&KitCatalogError::Invalid(e)))
                .await;
        }
    };
    run_op(&app, move |client, c, w| {
        client.replace(p.into_credential(), catalog, req.expected_revision, &c, w)
    })
    .await
}

async fn import(
    State(app): State<App>,
    Extension(p): Extension<PresentedCredential>,
    body: Bytes,
) -> Response {
    let req = match parse_or_refuse::<ImportKitCatalogRequest>(&app, &p, &body).await {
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
        ResetKitCatalogRequest::default()
    } else {
        match parse_or_refuse::<ResetKitCatalogRequest>(&app, &p, &body).await {
            Ok(r) => r,
            Err(resp) => return *resp,
        }
    };
    run_op(&app, move |client, c, w| {
        client.reset_to_default(p.into_credential(), req.expected_revision, &c, w)
    })
    .await
}

pub(crate) fn invalid_body(code: ProblemCode, body: &[u8], errors: Vec<FieldError>) -> Response {
    let kind = if problem::is_json_object(body) || !errors.is_empty() {
        ProblemType::Validation
    } else {
        ProblemType::MalformedRequest
    };
    problem::build(
        Problem::new(kind, 400, "Request is invalid")
            .with_problem_code(code)
            .with_errors(errors),
        serde_json::Map::new(),
    )
}

#[cfg(feature = "codegen")]
pub fn client_document(document: &mut serde_json::Value) -> Result<(), serde_json::Error> {
    use crate::client_contract::codegen::{request, served};
    use serde_json::{json, to_value};

    let dtos = &mut document["dtos"];
    dtos["KitCatalogState"] = to_value(schemars::schema_for!(KitCatalogState))?;
    dtos["ReplaceKitCatalogRequest"] = to_value(schemars::schema_for!(ReplaceKitCatalogRequest))?;
    dtos["ImportKitCatalogRequest"] = to_value(schemars::schema_for!(ImportKitCatalogRequest))?;
    dtos["ResetKitCatalogRequest"] = to_value(schemars::schema_for!(ResetKitCatalogRequest))?;
    if let Some(routes) = document["routes"].as_array_mut() {
        for r in CLIENT_ROUTES {
            routes.push(to_value(r)?);
        }
    }
    let pop_in: KitCatalogInput = serde_json::from_value(json!({
        "version": 1,
        "bases": {"example_printer": {"label": "Example Printer", "source_name": "Example-Printer", "printer_family": "corexy", "default_addons": ["Example-Toolhead"], "compatible_addons": ["toolhead"]}},
        "addon_categories": {"toolhead": {"label": "Toolhead", "rule": "pick_one", "replaces_slot": "toolhead", "sources": [{"name": "Example-Toolhead", "variant_id": "example_toolhead", "label": "Example Toolhead", "compatible_bases": ["example_printer"]}]}},
        "stack_presets": {"example_kit": {"label": "Example Kit", "base": "example_printer", "base_tag": "v1.0", "base_branch": null, "addon_sources": ["Example-Toolhead"], "default_selections": {"toolhead": "stealth", "extras": ["skirts"]}}}
    }))?;
    let st = |revision, is_default, ts: Option<&str>, catalog| {
        KitCatalogState::from(StoredKitCatalog {
            version: 1,
            revision,
            is_default,
            updated_at: ts.map(str::to_owned),
            catalog,
        })
    };
    let cat0 = json!({"version": 1, "bases": {}, "addon_categories": {}, "stack_presets": {}});
    let pop = KitCatalog::try_from(pop_in).map_err(serde::ser::Error::custom)?;
    let (rk, ik, zk) = (
        "ReplaceKitCatalogRequest",
        "ImportKitCatalogRequest",
        "ResetKitCatalogRequest",
    );
    let mut fx = vec![
        served(
            "KitCatalogState",
            "default",
            st(0, true, None, KitCatalog::empty()),
        )?,
        served(
            "KitCatalogState",
            "populated",
            st(2, false, Some("2026-11-29T00:00:00.000Z"), pop),
        )?,
        request::<ReplaceKitCatalogRequest>(rk, "empty", json!({"catalog": cat0})),
        request::<ReplaceKitCatalogRequest>(
            rk,
            "extra-field",
            json!({"catalog": cat0, "extra": true}),
        ),
        request::<ImportKitCatalogRequest>(ik, "yaml", json!({"document": "version: 1\n"})),
        request::<ImportKitCatalogRequest>(
            ik,
            "extra-field",
            json!({"document": "version: 1\n", "extra": true}),
        ),
        request::<ResetKitCatalogRequest>(zk, "empty", json!({})),
        request::<ResetKitCatalogRequest>(zk, "extra-field", json!({"extra": true})),
    ];
    if let Some(all) = document["fixtures"].as_array_mut() {
        all.append(&mut fx);
    }
    Ok(())
}

#[rustfmt::skip]
#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::problem::PROBLEM_CONTENT_TYPE;
    use axum::{body::{Body, to_bytes}, extract::ConnectInfo, http::{Request, StatusCode}};
    use pp_storage::{Limits, WriterFailure, WriterOwner, auth::{AuthFailure, AuthPolicy, FirstUserTenant, RegistrationPolicy, SessionTenantPolicy}};
    use pp_testkit::Installation;
    use rusqlite::Connection;
    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};
    use std::net::SocketAddr;
    use tower::ServiceExt;

    pub(crate) const ORIGIN: &str = "http://127.0.0.1:4100";
    pub(crate) const OWNER: &str = "pp_session=required-unit-fixture-secret";
    const OTHER: &str = "pp_session=kit-catalog-foreign";

    pub(crate) async fn send(router: &Router, method: &str, path: &str, body: Option<&str>, cookie: Option<&str>) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(path).header("host", "127.0.0.1:4100").header("origin", ORIGIN);
        if body.is_some() { req = req.header("content-type", "application/json"); }
        if let Some(c) = cookie { req = req.header("cookie", c); }
        let mut req = req.body(Body::from(body.unwrap_or_default().as_bytes().to_vec())).unwrap();
        req.extensions_mut().insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 50_000))));
        let resp = router.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), 1 << 22).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    pub(crate) fn add_foreign_session(data: &Installation, secret: &str) {
        let db = Connection::open(data.database_path()).unwrap();
        db.execute_batch("INSERT INTO users (id, display_name, created_at) VALUES ('foreign', 'Other', '2025-01-01T00:00:00.000Z');").unwrap();
        db.execute("INSERT INTO sessions (id, user_id, expires_at) VALUES (?1, 'foreign', '2099-01-01T00:00:00.000Z')", [hex::encode(Sha256::digest(secret.as_bytes()))]).unwrap();
    }

    pub(crate) fn multi_user_policy() -> AuthPolicy {
        AuthPolicy { registration: RegistrationPolicy::Open, session_tenant: SessionTenantPolicy::AccountTenant, first_user: FirstUserTenant::NewUser }
    }

    pub(crate) async fn err(app: &Router, m: &str, p: &str, b: &str, st: u16, code: &str) -> Value {
        let (s, v) = send(app, m, p, Some(b), Some(OWNER)).await;
        assert_eq!((s.as_u16(), v["code"].as_str()), (st, Some(code)), "{v:?}");
        v
    }

    async fn owner_call(app: &Router, m: &str, p: &str, b: Option<&str>) -> (StatusCode, Value) {
        send(app, m, p, b, Some(OWNER)).await
    }

    pub(crate) async fn check_problem_case(resp: Response, status: u16, kind: ProblemType, code: Option<&str>, canary: &str) -> Value {
        assert_eq!(resp.status().as_u16(), status);
        assert_eq!(resp.headers()[header::CONTENT_TYPE], PROBLEM_CONTENT_TYPE);
        let bytes = to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains(canary));
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        let p: crate::problem::Problem = serde_json::from_value(body.clone()).unwrap();
        assert_eq!((p.problem_type, p.code.as_deref()), (kind, code));
        body
    }

    pub(crate) fn assert_no_disk_catalog(root: &std::path::Path) {
        for rel in [
            // ast-grep-ignore: no-writer-family-literal -- Asserts zero disk YAML/JSON files are written.
            "kit-catalog.yaml",
            // ast-grep-ignore: no-writer-family-literal -- Asserts zero disk YAML/JSON files are written.
            "kit-catalog.json",
            // ast-grep-ignore: no-writer-family-literal -- Asserts zero disk YAML/JSON files are written.
            "manifests/kit-catalog.yaml",
            // ast-grep-ignore: no-writer-family-literal -- Asserts zero disk YAML/JSON files are written.
            "manifests/kit-catalog.json",
        ] {
            assert!(!root.join(rel).exists(), "unexpected disk file {rel}");
        }
    }

    fn mount(data: &Installation, policy: AuthPolicy, flag: Option<&str>) -> (WriterOwner, Router) {
        let (owner, _) = WriterOwner::open(data.path(), Limits::default()).unwrap();
        let config = AcceptedHttpConfig::from_startup(ORIGIN, "default", flag).unwrap();
        let router = kit_catalog_router(config, owner.kit_catalog(policy).unwrap());
        (owner, router)
    }

    #[tokio::test]
    async fn kit_catalog_to_problem_covers_every_variant_and_canary() {
        let cases: [(KitCatalogError, u16, ProblemType, Option<&str>); 6] = [
            (KitCatalogError::Invalid(KitCatalogValidationError::InvalidVersion(2)), 400, ProblemType::Validation, Some("invalid_kit_catalog")),
            (KitCatalogError::Conflict { current_revision: 3 }, 409, ProblemType::Conflict, Some("kit_catalog_changed")),
            (KitCatalogError::TooLarge, 413, ProblemType::MalformedRequest, Some("kit_catalog_too_large")),
            (KitCatalogError::StoredInvalid, 500, ProblemType::Internal, Some("kit_catalog_unreadable")),
            (KitCatalogError::Writer(WriterFailure::Auth(AuthFailure::SessionRequired)), 401, ProblemType::Unauthenticated, None),
            (KitCatalogError::Writer(WriterFailure::Internal(anyhow::anyhow!("SELECT * FROM kit_catalogs /tmp/canary-7f3a"))), 500, ProblemType::Internal, None),
        ];
        for (e, status, kind, code) in cases {
            let body = check_problem_case(refuse_catalog_error(&e), status, kind, code, "canary-7f3a").await;
            assert!(!body.to_string().contains("SELECT"));
            if let KitCatalogError::Conflict { current_revision } = e {
                assert_eq!(body["current_revision"], json!(current_revision));
            }
        }
    }

    #[tokio::test]
    async fn kit_catalog_auth_flag_and_tenant_isolation() {
        let data = Installation::with_authenticated_fixture().unwrap();
        add_foreign_session(&data, "kit-catalog-foreign");
        let (owner_off, off) = mount(&data, multi_user_policy(), None);
        assert_eq!(owner_call(&off, "GET", ROUTE_CATALOG, None).await.0, 404);
        drop(off);
        owner_off.shutdown().unwrap();

        let (owner, app) = mount(&data, multi_user_policy(), Some("1"));
        for cred in [None, Some("pp_session=bogus")] {
            for (m, p, b) in [("GET", ROUTE_CATALOG, None), ("PUT", ROUTE_CATALOG, Some("{}")), ("POST", ROUTE_IMPORT, Some("{}")), ("POST", ROUTE_RESET, Some("{}"))] {
                assert_eq!(send(&app, m, p, b, cred).await.0, 401);
            }
        }

        let put = r#"{"catalog":{"version":1,"bases":{"owner_b":{"source_name":"Owner-Base"}},"addon_categories":{},"stack_presets":{}},"expected_revision":0}"#;
        let (st, owner_put) = owner_call(&app, "PUT", ROUTE_CATALOG, Some(put)).await;
        assert_eq!((st, &owner_put["revision"], &owner_put["is_default"]), (StatusCode::OK, &json!(1), &json!(false)));

        let (st_o, other_get) = send(&app, "GET", ROUTE_CATALOG, None, Some(OTHER)).await;
        assert_eq!((st_o, &other_get["revision"], &other_get["is_default"]), (StatusCode::OK, &json!(0), &json!(true)));
        assert!(other_get["catalog"]["bases"].as_object().unwrap().is_empty());

        assert_eq!(send(&app, "POST", ROUTE_RESET, Some("{}"), Some(OTHER)).await.0, 200);
        let (_, owner_get) = owner_call(&app, "GET", ROUTE_CATALOG, None).await;
        assert_eq!(owner_get["revision"], 1);
        assert!(owner_get["catalog"]["bases"]["owner_b"].is_object());
        drop(app);
        owner.shutdown().unwrap();
    }

    #[tokio::test]
    async fn kit_catalog_crud_cas_validation_oversize_and_zero_disk_writes() {
        let data = Installation::with_authenticated_fixture().unwrap();
        let policy = AuthPolicy { registration: RegistrationPolicy::FirstAccountOnly, session_tenant: SessionTenantPolicy::SingleAccountDefault, first_user: FirstUserTenant::NewUser };
        let (owner, app) = mount(&data, policy, Some("1"));

        let (st, initial) = owner_call(&app, "GET", ROUTE_CATALOG, None).await;
        assert_eq!((st, &initial["version"], &initial["revision"], &initial["is_default"], &initial["updated_at"]), (StatusCode::OK, &json!(1), &json!(0), &json!(true), &Value::Null));
        assert_eq!(initial["catalog"]["addon_categories"].as_object().unwrap().len(), 10);

        let sample_put = r#"{"catalog":{"version":1,"bases":{"b1":{"source_name":"Printer-Base","compatible_addons":["toolhead"]}},"addon_categories":{"toolhead":{"rule":"pick_one","sources":[{"name":"TH-1","compatible_bases":["b1"]}]}},"stack_presets":{"p1":{"base":"b1","addon_sources":["TH-1"],"default_selections":{"toolhead":"th1"}}}},"expected_revision":1}"#;
        let conf = err(&app, "PUT", ROUTE_CATALOG, sample_put, 409, "kit_catalog_changed").await;
        assert_eq!(conf["current_revision"], 0);

        let valid_put = sample_put.replace("\"expected_revision\":1", "\"expected_revision\":0");
        let (st, rev1) = owner_call(&app, "PUT", ROUTE_CATALOG, Some(&valid_put)).await;
        assert_eq!((st, &rev1["revision"], &rev1["is_default"]), (StatusCode::OK, &json!(1), &json!(false)));
        assert!(rev1["updated_at"].is_string());

        let yaml_import = r#"{"document":"version: 1\nbases:\n  ex:\n    source_name: Example-Printer\nstack_presets:\n  ex_preset:\n    base: ex\n","format":"yaml","expected_revision":1}"#;
        let (st, rev2) = owner_call(&app, "POST", ROUTE_IMPORT, Some(yaml_import)).await;
        assert_eq!((st.as_u16(), rev2["revision"].as_u64()), (200, Some(2)));
        assert!(rev2["catalog"]["stack_presets"]["ex_preset"].is_object());

        let huge = json!({"document": format!("version: 1\nbases:\n  b:\n    source_name: {}", "x".repeat(MAX_CATALOG_BYTES)), "format": "yaml"}).to_string();
        let bad_cases = [
            ("PUT", ROUTE_CATALOG, r#"{"catalog":{"version":1,"bases":{},"addon_categories":{},"stack_presets":{}},"unknown":1}"#, 400, "invalid_kit_catalog"),
            ("PUT", ROUTE_CATALOG, r#"{"catalog":{"version":1,"bases":{"bad/id":{"source_name":"S"}},"addon_categories":{},"stack_presets":{}}}"#, 400, "invalid_kit_catalog"),
            ("PUT", ROUTE_CATALOG, r#"{"catalog":{"version":1,"bases":{},"addon_categories":{},"stack_presets":{"p":{"base":"missing"}}}}"#, 400, "invalid_kit_catalog"),
            ("PUT", ROUTE_CATALOG, "not-json", 400, "invalid_kit_catalog"),
            ("POST", ROUTE_IMPORT, r#"{"document":"not: [valid: yaml","format":"yaml"}"#, 400, "invalid_kit_catalog"),
            ("POST", ROUTE_IMPORT, huge.as_str(), 413, "kit_catalog_too_large"),
        ];
        for (m, p, b, st, code) in bad_cases {
            err(&app, m, p, b, st, code).await;
        }
        let r = err(&app, "POST", ROUTE_RESET, r#"{"expected_revision":1}"#, 409, "kit_catalog_changed").await;
        assert_eq!(r["current_revision"], 2);

        for body in [Some(r#"{"expected_revision":2}"#), None] {
            let (st, resp) = owner_call(&app, "POST", ROUTE_RESET, body).await;
            assert_eq!((st.as_u16(), &resp), (200, &initial));
        }

        assert_no_disk_catalog(data.path());
        drop(app);
        owner.shutdown().unwrap();
    }
}
