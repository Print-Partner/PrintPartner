//! `GET /api/v2/plans/{id}/recipe` (`GRE-2083`, `GRE-433`).
//!
//! Captures the saved editable kit recipe via [`ReadClient::editable_kit_recipe`]
//! without touching open drafts or Checkoff progress.

use crate::{
    accepted::{AcceptedHttpConfig, Gate, internal, ok_json, read_error},
    client_contract::{ClientRoute, route},
    kit_catalog::{SelectionValueWire, prob},
    loopback::PresentedCredential,
    problem::{self, Problem, ProblemCode, ProblemType, ToProblem},
};
use axum::{
    Extension, Router,
    extract::{Path, State},
    response::Response,
    routing::get,
};
#[cfg(feature = "codegen")]
use pp_storage::build_graph::wire::RequiredNullable;
use pp_storage::{
    build_graph::kit_recipe::{
        EditableKitRecipeCapture, KitLayer, KitPart, KitRecipeFailure, KitSource,
    },
    manifest_options::KitManifest,
    read_model::ReadClient,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const ROUTE_RECIPE: &str = "/api/v2/plans/{id}/recipe";

pub const CLIENT_ROUTES: [ClientRoute; 1] = [route(
    "readBuildRecipe",
    "GET",
    ROUTE_RECIPE,
    None,
    "EditableKitRecipeResponse",
)];

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct KitRecipeLayerView {
    pub order: i64,
    pub kind: String,
    #[cfg_attr(feature = "codegen", schemars(with = "RequiredNullable<usize>"))]
    pub source_index: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct KitRecipeSourceView {
    pub name: String,
    pub url: String,
    pub branch: String,
    #[cfg_attr(feature = "codegen", schemars(with = "RequiredNullable<String>"))]
    pub tag: Option<String>,
    pub kind: String,
    pub source_type: String,
    pub role: String,
    #[cfg_attr(feature = "codegen", schemars(with = "RequiredNullable<String>"))]
    pub category: Option<String>,
    pub import_rules: Vec<String>,
    #[cfg_attr(feature = "codegen", schemars(with = "RequiredNullable<String>"))]
    pub manifest_community_slug: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct KitRecipeManifestView {
    #[cfg_attr(feature = "codegen", schemars(with = "RequiredNullable<String>"))]
    pub name: Option<String>,
    pub layers: Vec<String>,
    #[cfg_attr(feature = "codegen", schemars(with = "RequiredNullable<String>"))]
    pub base_source_id: Option<String>,
    pub addon_source_ids: Vec<String>,
    pub selections: BTreeMap<String, SelectionValueWire>,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub replacements: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct KitRecipePartManifestView {
    #[cfg_attr(feature = "codegen", schemars(with = "RequiredNullable<String>"))]
    pub requirement: Option<String>,
    #[cfg_attr(feature = "codegen", schemars(with = "RequiredNullable<String>"))]
    pub option_group_id: Option<String>,
    #[cfg_attr(feature = "codegen", schemars(with = "RequiredNullable<String>"))]
    pub manifest_source: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct KitRecipePartView {
    pub match_key: String,
    pub relative_path: String,
    pub filename: String,
    pub source_layer: String,
    pub status: String,
    pub role: String,
    #[cfg_attr(feature = "codegen", schemars(with = "RequiredNullable<String>"))]
    pub filament_color_id: Option<String>,
    #[cfg_attr(feature = "codegen", schemars(with = "RequiredNullable<String>"))]
    pub filament_custom_hex: Option<String>,
    pub quantity_inferred: i64,
    #[cfg_attr(feature = "codegen", schemars(with = "RequiredNullable<i64>"))]
    pub quantity_override: Option<i64>,
    pub quantity_effective: i64,
    pub included: bool,
    pub notes: String,
    #[cfg_attr(feature = "codegen", schemars(with = "RequiredNullable<bool>"))]
    pub geometry_same: Option<bool>,
    pub manifest: KitRecipePartManifestView,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct EditableKitRecipeResponse {
    pub profile_id: i64,
    pub name: String,
    #[cfg_attr(feature = "codegen", schemars(with = "RequiredNullable<String>"))]
    pub order_number: Option<String>,
    pub layers: Vec<KitRecipeLayerView>,
    pub sources: Vec<KitRecipeSourceView>,
    pub manifest: KitRecipeManifestView,
    pub parts: Vec<KitRecipePartView>,
}

impl From<KitLayer> for KitRecipeLayerView {
    fn from(layer: KitLayer) -> Self {
        Self {
            order: layer.order,
            kind: layer.kind,
            source_index: layer.source_index,
        }
    }
}

impl From<KitSource> for KitRecipeSourceView {
    fn from(source: KitSource) -> Self {
        Self {
            name: source.name,
            url: source.url,
            branch: source.branch,
            tag: source.tag,
            kind: source.kind,
            source_type: source.source_type,
            role: source.role,
            category: source.category,
            import_rules: source.import_rules,
            manifest_community_slug: source.manifest_community_slug,
        }
    }
}

impl From<KitPart> for KitRecipePartView {
    fn from(part: KitPart) -> Self {
        Self {
            match_key: part.match_key,
            relative_path: part.relative_path,
            filename: part.filename,
            source_layer: part.source_layer,
            status: part.status,
            role: part.role,
            filament_color_id: part.filament_color_id,
            filament_custom_hex: part.filament_custom_hex,
            quantity_inferred: part.quantity_inferred,
            quantity_override: part.quantity_override,
            quantity_effective: part.quantity_effective,
            included: part.included,
            notes: part.notes,
            geometry_same: part.geometry_same,
            manifest: KitRecipePartManifestView {
                requirement: part
                    .manifest
                    .requirement
                    .map(|v| String::from_utf16_lossy(v.0.units())),
                option_group_id: part
                    .manifest
                    .option_group_id
                    .map(|v| String::from_utf16_lossy(v.0.units())),
                manifest_source: part.manifest.manifest_source,
            },
        }
    }
}

fn manifest_view(manifest: &KitManifest) -> Result<KitRecipeManifestView, KitRecipeFailure> {
    let mut raw = Vec::new();
    manifest.write_json(&mut raw);
    serde_json::from_slice(&raw).map_err(|_| KitRecipeFailure::Integrity {
        code: "kit_manifest_encoding".into(),
    })
}

impl EditableKitRecipeResponse {
    fn try_from_capture(
        profile_id: i64,
        capture: EditableKitRecipeCapture,
    ) -> Result<Self, KitRecipeFailure> {
        let manifest = manifest_view(&capture.recipe.manifest)?;
        Ok(Self {
            profile_id,
            name: capture.recipe.name,
            order_number: capture.recipe.order_number,
            layers: capture
                .recipe
                .layers
                .into_iter()
                .map(KitRecipeLayerView::from)
                .collect(),
            sources: capture
                .recipe
                .sources
                .into_iter()
                .map(KitRecipeSourceView::from)
                .collect(),
            manifest,
            parts: capture
                .parts
                .into_iter()
                .map(KitRecipePartView::from)
                .collect(),
        })
    }
}

impl ToProblem for KitRecipeFailure {
    #[rustfmt::skip]
    fn to_problem(&self) -> Problem {
        use ProblemCode::*;
        use ProblemType::*;
        match self {
            Self::MissingPlan => prob(NotFound, 404, "Profile not found", BuildNotFound),
            Self::TooManyParts => prob(Validation, 422, "Kit recipe exceeds the part limit", KitRecipeTooManyParts),
            Self::TooManyLayers => prob(Validation, 422, "Kit recipe exceeds the layer limit", KitRecipeTooManyLayers),
            Self::CompatibilityDirty => prob(Conflict, 409, "Accepted Plan requires compatibility repair", KitRecipeUnavailable),
            Self::Uninitialized => prob(Conflict, 409, "Accepted Plan operational state is not initialized", KitRecipeUnavailable),
            Self::Integrity { .. } => prob(Internal, 500, "Accepted Plan data is inconsistent", KitRecipeUnreadable),
            Self::Storage(failure) => failure.to_problem(),
        }
    }
}

#[derive(Clone)]
struct App {
    gate: Gate,
    client: ReadClient,
}

/// Mounts `GET /api/v2/plans/{id}/recipe` when `PP_DESKTOP_REBUILD` was `1` or `true`.
pub fn recipe_router(config: AcceptedHttpConfig, client: ReadClient) -> Router {
    let Some(gate) = Gate::open(config) else {
        return Router::new();
    };
    let routes = Router::new().route(ROUTE_RECIPE, get(read));
    gate.guard(routes).with_state(App { gate, client })
}

async fn read(
    State(app): State<App>,
    Path(id): Path<String>,
    Extension(p): Extension<PresentedCredential>,
) -> Response {
    let client = app.client.clone();
    let Some(plan) = super::http::parse_build_id(&id) else {
        return match app
            .gate
            .blocking(move |c, w| client.read(p.into_credential(), &[], &c, w))
            .await
        {
            Ok(Ok(_)) => problem::refused(&KitRecipeFailure::MissingPlan),
            Ok(Err(err)) => read_error(&err),
            Err(_) => internal(),
        };
    };
    let profile_id = plan.get() as i64;
    match app
        .gate
        .blocking(move |c, w| client.editable_kit_recipe(p.into_credential(), plan, &c, w))
        .await
    {
        Ok(Ok(capture)) => match EditableKitRecipeResponse::try_from_capture(profile_id, capture) {
            Ok(resp) => ok_json(&resp),
            Err(err) => problem::refused(&err),
        },
        Ok(Err(err)) => problem::refused(&err),
        Err(_) => internal(),
    }
}

#[cfg(feature = "codegen")]
pub fn client_document(document: &mut serde_json::Value) -> Result<(), serde_json::Error> {
    use crate::client_contract::codegen::served;
    use serde_json::to_value;

    document["dtos"]["EditableKitRecipeResponse"] =
        to_value(schemars::schema_for!(EditableKitRecipeResponse))?;
    if let Some(routes) = document["routes"].as_array_mut() {
        for r in CLIENT_ROUTES {
            routes.push(to_value(r)?);
        }
    }
    let empty = EditableKitRecipeResponse {
        profile_id: 1,
        name: "Empty Kit".into(),
        order_number: None,
        layers: vec![],
        sources: vec![],
        manifest: KitRecipeManifestView {
            name: None,
            layers: vec![],
            base_source_id: None,
            addon_source_ids: vec![],
            selections: BTreeMap::new(),
            include: vec![],
            exclude: vec![],
            replacements: BTreeMap::new(),
        },
        parts: vec![],
    };
    let populated = EditableKitRecipeResponse {
        profile_id: 2,
        name: "Voron Build".into(),
        order_number: Some("ORD-42".into()),
        layers: vec![KitRecipeLayerView {
            order: 0,
            kind: "base".into(),
            source_index: Some(0),
        }],
        sources: vec![KitRecipeSourceView {
            name: "Example-Printer".into(),
            url: "https://github.com/example/printer.git".into(),
            branch: "main".into(),
            tag: Some("v1.0".into()),
            kind: "github".into(),
            source_type: "github".into(),
            role: "base".into(),
            category: Some("Printer kits".into()),
            import_rules: vec!["STLs/**".into()],
            manifest_community_slug: Some("example-printer".into()),
        }],
        manifest: KitRecipeManifestView {
            name: Some("Voron".into()),
            layers: vec!["Example-Printer".into()],
            base_source_id: Some("example".into()),
            addon_source_ids: vec![],
            selections: BTreeMap::from([(
                "toolhead".into(),
                SelectionValueWire::Single("stealth".into()),
            )]),
            include: vec!["frame.stl".into()],
            exclude: vec!["probe.stl".into()],
            replacements: BTreeMap::from([("old.stl".into(), "new.stl".into())]),
        },
        parts: vec![KitRecipePartView {
            match_key: "frame.stl".into(),
            relative_path: "STLs/frame.stl".into(),
            filename: "frame.stl".into(),
            source_layer: "base:Example-Printer".into(),
            status: "base".into(),
            role: "primary".into(),
            filament_color_id: Some("black".into()),
            filament_custom_hex: None,
            quantity_inferred: 1,
            quantity_override: Some(2),
            quantity_effective: 2,
            included: true,
            notes: String::new(),
            geometry_same: Some(true),
            manifest: KitRecipePartManifestView {
                requirement: Some("required".into()),
                option_group_id: Some("toolhead".into()),
                manifest_source: Some("repo".into()),
            },
        }],
    };
    let mut fx = vec![
        served("EditableKitRecipeResponse", "empty", empty)?,
        served("EditableKitRecipeResponse", "populated", populated)?,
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
    use crate::kit_catalog::tests::{ORIGIN, OWNER, add_foreign_session, check_problem_case, multi_user_policy, send};
    use axum::{body::Body, extract::ConnectInfo, http::{Request, StatusCode}};
    use pp_storage::{
        Limits, WriterFailure, WriterOwner,
        auth::{AuthFailure, AuthPolicy, FirstUserTenant, RegistrationPolicy, SessionTenantPolicy},
    };
    use pp_testkit::Installation;
    use rusqlite::Connection;
    use serde_json::json;
    use std::net::SocketAddr;
    use tower::ServiceExt;

    const OTHER: &str = "pp_session=recipe-foreign";

    fn mount(data: &Installation, policy: AuthPolicy, flag: Option<&str>) -> (WriterOwner, Router) {
        let (owner, _) = WriterOwner::open(data.path(), Limits::default()).unwrap();
        let config = AcceptedHttpConfig::from_startup(ORIGIN, "default", flag).unwrap();
        let router = recipe_router(config, owner.accepted_reads_with_policy(policy).unwrap());
        (owner, router)
    }

    #[tokio::test]
    async fn recipe_to_problem_covers_every_variant_and_canary() {
        let cases: [(KitRecipeFailure, u16, ProblemType, Option<&str>); 8] = [
            (KitRecipeFailure::MissingPlan, 404, ProblemType::NotFound, Some("build_not_found")),
            (KitRecipeFailure::TooManyParts, 422, ProblemType::Validation, Some("kit_recipe_too_many_parts")),
            (KitRecipeFailure::TooManyLayers, 422, ProblemType::Validation, Some("kit_recipe_too_many_layers")),
            (KitRecipeFailure::CompatibilityDirty, 409, ProblemType::Conflict, Some("kit_recipe_unavailable")),
            (KitRecipeFailure::Uninitialized, 409, ProblemType::Conflict, Some("kit_recipe_unavailable")),
            (KitRecipeFailure::Integrity { code: "canary-7f3a".into() }, 500, ProblemType::Internal, Some("kit_recipe_unreadable")),
            (KitRecipeFailure::Storage(WriterFailure::Auth(AuthFailure::SessionRequired)), 401, ProblemType::Unauthenticated, None),
            (KitRecipeFailure::Storage(WriterFailure::Internal(anyhow::anyhow!("SELECT * FROM parts /tmp/canary-7f3a"))), 500, ProblemType::Internal, None),
        ];
        for (e, status, kind, code) in cases {
            let body = check_problem_case(problem::refused(&e), status, kind, code, "canary-7f3a").await;
            assert!(!body.to_string().contains("SELECT"));
        }
    }

    #[tokio::test]
    async fn recipe_route_flag_auth_and_tenant_isolation() {
        let data = Installation::with_authenticated_fixture().unwrap();
        add_foreign_session(&data, "recipe-foreign");
        let (owner_off, off) = mount(&data, multi_user_policy(), None);
        assert_eq!(send(&off, "GET", "/api/v2/plans/1/recipe", None, Some(OWNER)).await.0, 404);
        drop(off);
        owner_off.shutdown().unwrap();

        let (owner, app) = mount(&data, multi_user_policy(), Some("1"));
        for cred in [None, Some("pp_session=bogus")] {
            for path in ["/api/v2/plans/1/recipe", "/api/v2/plans/0/recipe", "/api/v2/plans/abc/recipe"] {
                assert_eq!(send(&app, "GET", path, None, cred).await.0, 401);
            }
        }

        let (st, foreign) = send(&app, "GET", "/api/v2/plans/1/recipe", None, Some(OTHER)).await;
        assert_eq!((st.as_u16(), foreign["code"].as_str()), (404, Some("build_not_found")));

        for bad in ["0", "abc", "999999"] {
            let (st, missing) = send(&app, "GET", &format!("/api/v2/plans/{bad}/recipe"), None, Some(OWNER)).await;
            assert_eq!((st.as_u16(), missing["code"].as_str()), (404, Some("build_not_found")));
        }

        drop(app);
        owner.shutdown().unwrap();
    }

    #[tokio::test]
    async fn recipe_route_reads_populated_editable_kit_recipe_and_head() {
        let data = Installation::with_authenticated_fixture().unwrap();
        Connection::open(data.database_path()).unwrap().execute_batch(
            "INSERT INTO build_profiles(id, tenant_id, name, order_number) VALUES (9001, 'default', 'Populated Kit', 'ORD-77');
             INSERT INTO projects(id, tenant_id, name, url, source_kind, source_type, branch, tag, role, imported_paths, metadata_json, manifest_community_slug)
             VALUES (9100, 'default', 'Base-Kit', 'https://github.com/org/base.git', 'github', 'github', 'main', 'v2.1', 'base', '[\"STLs/**\"]', '{\"category\":\"Printers\"}', 'base-kit'),
                    (9101, 'default', 'Local-Addon', 'file:///tmp/secret/local', 'local', 'local', 'main', NULL, 'addon', NULL, NULL, NULL);
             INSERT INTO profile_layers(profile_id, tenant_id, layer_order, layer_type, project_id)
             VALUES (9001, 'default', 0, 'base', 9100), (9001, 'default', 1, 'addon', 9101);
             INSERT INTO app_settings(tenant_id, key, value) VALUES ('default', 'kit_manifest_9001', '{\"name\":\"Custom Kit\",\"selections\":{\"toolhead\":\"stealth\",\"extras\":[\"skirts\"]},\"include\":[\"frame.stl\"],\"exclude\":[\"probe.stl\"],\"replacements\":{\"a.stl\":\"b.stl\"}}');
             INSERT INTO parts(id, tenant_id, profile_id, match_key, relative_path, filename, source_layer, status, role, filament_color_id, filament_custom_hex, quantity_auto, quantity_override, quantity_effective, included, notes, geometry_same, requirement, option_group_id, manifest_source)
             VALUES (9010, 'default', 9001, 'frame.stl', 'STLs/frame.stl', 'frame.stl', 'base:Base-Kit', 'base', 'primary', 'black', NULL, 1, 2, 2, 1, 'front', 1, 'required', 'toolhead', 'repo');",
        ).unwrap();
        let policy = AuthPolicy { registration: RegistrationPolicy::FirstAccountOnly, session_tenant: SessionTenantPolicy::SingleAccountDefault, first_user: FirstUserTenant::NewUser };
        let (owner, app) = mount(&data, policy, Some("1"));
        let (st, body) = send(&app, "GET", "/api/v2/plans/9001/recipe", None, Some(OWNER)).await;
        assert_eq!((st, &body["profile_id"], &body["order_number"]), (StatusCode::OK, &json!(9001), &json!("ORD-77")));
        assert_eq!(body["layers"].as_array().map(Vec::len), Some(2));
        assert_eq!((&body["sources"][0]["url"], &body["sources"][0]["category"]), (&json!("https://github.com/org/base.git"), &json!("Printers")));
        assert_eq!((&body["sources"][1]["url"], &body["sources"][1]["category"]), (&json!(""), &json!("Mods")));
        assert_eq!((&body["manifest"]["name"], &body["manifest"]["selections"]["toolhead"], &body["manifest"]["selections"]["extras"]), (&json!("Custom Kit"), &json!("stealth"), &json!(["skirts"])));
        assert_eq!((&body["parts"][0]["match_key"], &body["parts"][0]["quantity_effective"], &body["parts"][0]["manifest"]["option_group_id"]), (&json!("frame.stl"), &json!(2), &json!("toolhead")));

        let mut head = Request::builder().method("HEAD").uri("/api/v2/plans/9001/recipe").header("host", "127.0.0.1:4100").header("origin", ORIGIN).header("cookie", OWNER).body(Body::empty()).unwrap();
        head.extensions_mut().insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 50_000))));
        let resp = app.clone().oneshot(head).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(axum::body::to_bytes(resp.into_body(), 1024).await.unwrap().is_empty());

        drop(app);
        owner.shutdown().unwrap();
    }
}
