//! `POST /api/v2/plans/{id}/apply-stack-preset` (`GRE-2079`, `GRE-1963`).
//!
//! Reads the tenant's SQLite `kit_catalogs` row (falling back to the shipped
//! default), validates projected option groups, and atomically applies the
//! preset via [`BuildGraphClient::apply_stack_preset`].

use super::http::{App, Received, parse_build_id, refuse_after_auth, run_blocking, unreadable};
use crate::{
    accepted::ok_json,
    client_contract::{ClientRoute, route},
    kit_catalog::{SelectionValueWire, invalid_body, prob},
    problem::{self, Problem, ProblemCode, ProblemType, ToProblem},
};
use axum::{
    extract::{Path, State},
    response::Response,
};
#[cfg(feature = "codegen")]
use pp_storage::build_graph::wire::RequiredNullable;
use pp_storage::{
    WriterFailure,
    auth::AuthFailure,
    build_graph::{
        ApplyStackPresetOutcome, ApplyStackPresetRequest, StackPresetError,
        variants::json_body_refused,
        wire::{ProfileLayer, layer},
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, json};
use std::collections::BTreeMap;

pub const CLIENT_ROUTES: [ClientRoute; 1] = [route(
    "applyStackPreset",
    "POST",
    "/api/v2/plans/{id}/apply-stack-preset",
    Some("ApplyStackPresetRequest"),
    "ApplyStackPresetResponse",
)];

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct ApplyStackPresetBody {
    pub preset_id: String,
    #[serde(default)]
    pub suggested_excludes: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct ApplyStackPresetResponse {
    pub profile_id: i64,
    pub preset_id: String,
    pub missing_sources: Vec<String>,
    pub layers: Vec<ProfileLayer>,
    pub selections: BTreeMap<String, SelectionValueWire>,
    #[cfg_attr(feature = "codegen", schemars(with = "RequiredNullable<Vec<String>>"))]
    pub exclude: Option<Vec<String>>,
    pub base_source_name: String,
    #[cfg_attr(feature = "codegen", schemars(with = "RequiredNullable<String>"))]
    pub tag: Option<String>,
    #[cfg_attr(feature = "codegen", schemars(with = "RequiredNullable<String>"))]
    pub branch: Option<String>,
    pub needs_sync: bool,
}

impl From<ApplyStackPresetOutcome> for ApplyStackPresetResponse {
    fn from(o: ApplyStackPresetOutcome) -> Self {
        Self {
            profile_id: o.profile_id,
            preset_id: o.preset_id,
            missing_sources: o.missing_sources,
            layers: o.layers.into_iter().map(layer).collect(),
            selections: o
                .selections
                .into_iter()
                .map(|(k, v)| (k, v.into()))
                .collect(),
            exclude: o.exclude,
            base_source_name: o.base_source_name,
            tag: o.tag,
            branch: o.branch,
            needs_sync: o.needs_sync,
        }
    }
}

impl ToProblem for StackPresetError {
    #[rustfmt::skip]
    fn to_problem(&self) -> Problem {
        use ProblemCode::*;
        use ProblemType::*;
        match self {
            Self::PresetIdRequired => prob(Validation, 400, "preset_id is required", InvalidStackPreset),
            Self::UnknownStackPreset { preset_id: p } => prob(NotFound, 404, &format!("Unknown stack preset: {p}"), StackPresetNotFound),
            Self::UnknownCatalogBase { base } => prob(Validation, 400, &format!("Unknown catalog base: {base}"), InvalidStackPreset),
            Self::MissingBuild => prob(NotFound, 404, "Profile not found", BuildNotFound),
            Self::BaseChanged => prob(Conflict, 409, "The Build's base Source changed; reload and try again", ProblemCode::BaseChanged),
            Self::BaseSourceMissing { source_name: s } => prob(Conflict, 409, &format!("Sync {s} on Sources before applying this preset."), StackPresetBaseSourceMissing),
            Self::DuplicateAttachment { source_name: s } => prob(Conflict, 409, &format!("Source \"{s}\" is already attached to this build"), StackPresetDuplicateAttachment),
            Self::InvalidPresetSelections { detail } => prob(Validation, 400, detail, InvalidStackPreset),
            Self::StaleObservation => prob(Conflict, 409, "Build inputs changed during manifest observation", StaleObservation),
            Self::ObservationFailed { .. } => prob(Unavailable, 503, "Manifest source observation failed", SourceObservationFailed),
            Self::StoredCatalogInvalid => prob(Internal, 500, "Stored kit catalog is unreadable", KitCatalogUnreadable),
            Self::Writer(WriterFailure::Internal(inner)) => internal_writer_problem(inner),
            Self::Writer(failure) => failure.to_problem(),
        }
    }
}

fn internal_writer_problem(inner: &anyhow::Error) -> Problem {
    if let Some(auth) = inner.downcast_ref::<AuthFailure>() {
        return match auth {
            AuthFailure::SessionRequired
            | AuthFailure::InvalidCredentials
            | AuthFailure::CredentialChanged => {
                WriterFailure::Auth(AuthFailure::SessionRequired).to_problem()
            }
            AuthFailure::OwnerMappingRequired => {
                WriterFailure::Auth(AuthFailure::OwnerMappingRequired).to_problem()
            }
            AuthFailure::QueueFull => WriterFailure::QueueFull.to_problem(),
            AuthFailure::CommitUnknown => {
                WriterFailure::Auth(AuthFailure::CommitUnknown).to_problem()
            }
            AuthFailure::Stopped | AuthFailure::Storage => WriterFailure::Stopped.to_problem(),
            _ => Problem::new(ProblemType::Internal, 500, "Internal Server Error"),
        };
    }
    if inner.to_string() == "Authentication required" {
        return WriterFailure::Auth(AuthFailure::SessionRequired).to_problem();
    }
    Problem::new(ProblemType::Internal, 500, "Internal Server Error")
}

fn is_failure_name(detail: &str) -> bool {
    detail.len() <= 64
        && detail
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '(' | ')'))
}

fn refuse_stack_preset(err: &StackPresetError) -> Response {
    let mut extensions = Map::new();
    if let StackPresetError::ObservationFailed { detail } = err
        && is_failure_name(detail)
    {
        extensions.insert("reason".into(), json!(detail));
    }
    problem::build(err.to_problem(), extensions)
}

pub(super) async fn apply(
    State(app): State<App>,
    Path(id): Path<String>,
    received: Received,
) -> Response {
    let code = ProblemCode::InvalidStackPreset;
    if received.json && (received.bytes.is_empty() || json_body_refused(&received.bytes)) {
        return refuse_after_auth(app, received.presented, unreadable()).await;
    }
    let parsed = if received.text {
        Err(Vec::new())
    } else {
        problem::parse_body::<ApplyStackPresetBody>(&received.bytes)
    };
    let body = match parsed {
        Ok(body) => body,
        Err(errs) => {
            return refuse_after_auth(
                app,
                received.presented,
                invalid_body(code, &received.bytes, errs),
            )
            .await;
        }
    };
    let Some(build) = parse_build_id(&id) else {
        return refuse_after_auth(
            app,
            received.presented,
            refuse_stack_preset(&StackPresetError::MissingBuild),
        )
        .await;
    };
    let mut req = ApplyStackPresetRequest::new(build, body.preset_id);
    req.suggested_excludes = body.suggested_excludes;
    match run_blocking(&app, move |client, cancelled, wait| {
        client.apply_stack_preset(received.presented.into_credential(), req, &cancelled, wait)
    })
    .await
    {
        Ok(Ok(outcome)) => ok_json(&ApplyStackPresetResponse::from(outcome)),
        Ok(Err(err)) => refuse_stack_preset(&err),
        Err(resp) => *resp,
    }
}

#[cfg(feature = "codegen")]
pub fn client_document(document: &mut serde_json::Value) -> Result<(), serde_json::Error> {
    use crate::client_contract::codegen::{request, served};
    use pp_storage::build_graph::wire::ProfileLayer;
    use serde_json::{json, to_value};

    document["dtos"]["ApplyStackPresetRequest"] =
        to_value(schemars::schema_for!(ApplyStackPresetBody))?;
    document["dtos"]["ApplyStackPresetResponse"] =
        to_value(schemars::schema_for!(ApplyStackPresetResponse))?;
    if let Some(routes) = document["routes"].as_array_mut() {
        for route in CLIENT_ROUTES {
            routes.push(to_value(route)?);
        }
    }
    let response = ApplyStackPresetResponse {
        profile_id: 1,
        preset_id: "example_kit".into(),
        missing_sources: vec![],
        layers: vec![ProfileLayer {
            id: 1,
            layer_order: 0,
            layer_type: "base".into(),
            project_id: Some(1),
            project_name: Some("Example-Printer".into()),
        }],
        selections: BTreeMap::from([(
            "toolhead".into(),
            SelectionValueWire::Single("stealth".into()),
        )]),
        exclude: Some(vec!["probe.stl".into()]),
        base_source_name: "Example-Printer".into(),
        tag: Some("v1.0".into()),
        branch: Some("main".into()),
        needs_sync: false,
    };
    let empty_excludes = ApplyStackPresetResponse {
        exclude: None,
        tag: None,
        branch: None,
        ..response.clone()
    };
    let r = "ApplyStackPresetRequest";
    let mut fixtures = vec![
        served("ApplyStackPresetResponse", "applied", response)?,
        served("ApplyStackPresetResponse", "nulls", empty_excludes)?,
        request::<ApplyStackPresetBody>(r, "minimal", json!({"preset_id": "example_kit"})),
        request::<ApplyStackPresetBody>(r, "missing-preset-id", json!({})),
        request::<ApplyStackPresetBody>(
            r,
            "extra-field",
            json!({"preset_id": "example_kit", "force": true}),
        ),
    ];
    if let Some(all) = document["fixtures"].as_array_mut() {
        all.append(&mut fixtures);
    }
    Ok(())
}

#[rustfmt::skip]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        builds::{BuildHttpConfig, build_router},
        kit_catalog::tests::{ORIGIN, OWNER, add_foreign_session, assert_no_disk_catalog, check_problem_case, err, multi_user_policy, send},
    };
    use axum::{Router, body::to_bytes};
    use pp_storage::{
        Limits, WriterOwner,
        auth::{FirstUserTenant, RegistrationPolicy, SessionTenantPolicy},
        kit_catalog::{CatalogDocumentFormat, KitCatalogClient},
        read_model::Credential,
        working_drafts::{observation::{DraftReads, PreparationLimits}, source_reads::{SourceFilesystemPolicy, SourceReads}},
    };
    use pp_testkit::Installation;
    use rusqlite::{Connection, params};
    use serde_json::{Value, json};
    use std::{sync::{Arc, atomic::AtomicBool}, time::Duration};

    const OTHER: &str = "pp_session=stack-preset-foreign";

    fn mount(data: &Installation, policy: pp_storage::auth::AuthPolicy) -> (WriterOwner, KitCatalogClient, Router) {
        let (owner, _) = WriterOwner::open(data.path(), Limits::default()).unwrap();
        let reads: Arc<dyn DraftReads> = Arc::new(
            SourceReads::new(data.path()).with_filesystem_policy(SourceFilesystemPolicy::for_auth(&policy)),
        );
        let builds = owner.build_graph_with_observations(policy, reads, PreparationLimits::default()).unwrap();
        let kc = owner.kit_catalog(policy).unwrap();
        let router = build_router(BuildHttpConfig::from_startup(ORIGIN, "default", Some("1")).unwrap(), builds);
        (owner, kc, router)
    }

    #[tokio::test]
    async fn stack_preset_to_problem_covers_every_variant_and_canary() {
        let cases: [(StackPresetError, u16, ProblemType, Option<&str>); 12] = [
            (StackPresetError::PresetIdRequired, 400, ProblemType::Validation, Some("invalid_stack_preset")),
            (StackPresetError::UnknownStackPreset { preset_id: "missing".into() }, 404, ProblemType::NotFound, Some("stack_preset_not_found")),
            (StackPresetError::UnknownCatalogBase { base: "missing_base".into() }, 400, ProblemType::Validation, Some("invalid_stack_preset")),
            (StackPresetError::MissingBuild, 404, ProblemType::NotFound, Some("build_not_found")),
            (StackPresetError::BaseChanged, 409, ProblemType::Conflict, Some("base_changed")),
            (StackPresetError::BaseSourceMissing { source_name: "Printer-Base".into() }, 409, ProblemType::Conflict, Some("stack_preset_base_source_missing")),
            (StackPresetError::DuplicateAttachment { source_name: "Toolhead".into() }, 409, ProblemType::Conflict, Some("stack_preset_duplicate_attachment")),
            (StackPresetError::InvalidPresetSelections { detail: "selection invalid".into() }, 400, ProblemType::Validation, Some("invalid_stack_preset")),
            (StackPresetError::StaleObservation, 409, ProblemType::Conflict, Some("stale_observation")),
            (StackPresetError::ObservationFailed { detail: "Io(NotFound) /home/canary-7f3a".into() }, 503, ProblemType::Unavailable, Some("source_observation_failed")),
            (StackPresetError::StoredCatalogInvalid, 500, ProblemType::Internal, Some("kit_catalog_unreadable")),
            (StackPresetError::Writer(WriterFailure::Auth(AuthFailure::SessionRequired)), 401, ProblemType::Unauthenticated, None),
        ];
        for (e, status, kind, code) in cases {
            let body = check_problem_case(refuse_stack_preset(&e), status, kind, code, "canary-7f3a").await;
            assert!(body.get("reason").is_none());
        }
        let named = refuse_stack_preset(&StackPresetError::ObservationFailed { detail: "Io(NotFound)".into() });
        let bytes = to_bytes(named.into_body(), 1 << 20).await.unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap()["reason"], "Io(NotFound)");
    }

    #[tokio::test]
    async fn stack_preset_route_auth_and_tenant_isolation() {
        let data = Installation::with_authenticated_fixture().unwrap();
        add_foreign_session(&data, "stack-preset-foreign");
        let (owner, _kc, app) = mount(&data, multi_user_policy());
        let url = "/api/v2/plans/1/apply-stack-preset";
        for cred in [None, Some("pp_session=bogus")] {
            for body in [r#"{"preset_id":"good_preset"}"#, "not-json"] {
                assert_eq!(send(&app, "POST", url, Some(body), cred).await.0, 401);
            }
        }
        let (st, f) = send(&app, "POST", url, Some(r#"{"preset_id":"good_preset"}"#), Some(OTHER)).await;
        assert_eq!((st.as_u16(), f["code"].as_str()), (404, Some("build_not_found")));
        drop(app);
        drop(_kc);
        owner.shutdown().unwrap();
    }

    #[tokio::test]
    async fn stack_preset_route_applies_and_enforces_errors() {
        let data = Installation::with_authenticated_fixture().unwrap();
        let repo_base = data.path().join("repos/base");
        std::fs::create_dir_all(&repo_base).unwrap();
        std::fs::write(repo_base.join("part.stl"), b"solid p\nendsolid p\n").unwrap();
        std::fs::write(
            repo_base.join("print-partner.manifest.yaml"),
            "format: print-partner-manifest\nversion: 2\noption_groups:\n  extras:\n    rule: pick_n\n    max: 1\n    variants:\n      - { id: skirts, parts: [\"skirts/**\"] }\n      - { id: panels, parts: [\"panels/**\"] }\n  toolhead:\n    rule: pick_one\n    variants:\n      - { id: stealth, parts: [\"part.stl\"] }\n",
        ).unwrap();
        Connection::open(data.database_path()).unwrap().execute(
            "INSERT INTO projects(id, tenant_id, name, url, source_kind, source_type, branch, local_path)
             VALUES (100, 'default', 'Example-Printer', 'https://example.invalid/base.git', 'github', 'github', 'main', ?1),
                    (101, 'default', 'Example-Toolhead', 'https://example.invalid/th.git', 'github', 'github', 'main', NULL)",
            params![repo_base.to_str().unwrap()],
        ).unwrap();

        let policy = pp_storage::auth::AuthPolicy { registration: RegistrationPolicy::FirstAccountOnly, session_tenant: SessionTenantPolicy::SingleAccountDefault, first_user: FirstUserTenant::NewUser };
        let (owner, kc, app) = mount(&data, policy);
        let url = "/api/v2/plans/1/apply-stack-preset";
        let catalog_yaml = "version: 1\nbases:\n  ex: { source_name: Example-Printer }\n  missing_src: { source_name: Missing-Printer }\naddon_categories:\n  toolhead: { rule: pick_one, sources: [{ name: Example-Toolhead }] }\nstack_presets:\n  good_preset: { label: Good Preset, base: ex, base_tag: v2.0, addon_sources: [Example-Toolhead], default_selections: { toolhead: stealth } }\n  bad_selections: { base: ex, default_selections: { extras: [skirts, panels] } }\n  no_base: { base: missing_src }\n";
        kc.import_document(
            Credential::Session(pp_storage::auth::Secret::new("required-unit-fixture-secret".into())),
            catalog_yaml, CatalogDocumentFormat::Yaml, None, &AtomicBool::new(false), Duration::from_secs(5),
        ).unwrap();

        let p = |n: &str| format!("/api/v2/plans/{n}/apply-stack-preset");
        let bad_cases = [
            (p("999999"), "good_preset", 404, "build_not_found"),
            (p("0"), "good_preset", 404, "build_not_found"),
            (p("abc"), "good_preset", 404, "build_not_found"),
            (url.into(), "no_such_preset", 404, "stack_preset_not_found"),
            (url.into(), "   ", 400, "invalid_stack_preset"),
            (url.into(), "bad_selections", 400, "invalid_stack_preset"),
            (url.into(), "no_base", 409, "stack_preset_base_source_missing"),
        ];
        for (path, pid, status, code) in bad_cases {
            err(&app, "POST", &path, &json!({"preset_id": pid}).to_string(), status, code).await;
        }

        let body = r#"{"preset_id":"Good Preset","suggested_excludes":["probe.stl"]}"#;
        let (st, ok) = send(&app, "POST", url, Some(body), Some(OWNER)).await;
        assert_eq!(st, 200);
        assert_eq!((&ok["profile_id"], &ok["preset_id"], &ok["tag"], &ok["needs_sync"]), (&json!(1), &json!("good_preset"), &json!("v2.0"), &json!(true)));
        assert_eq!((&ok["selections"], &ok["exclude"]), (&json!({"toolhead": "stealth"}), &json!(["probe.stl"])));
        let ids: Vec<_> = ok["layers"].as_array().unwrap().iter().map(|l| l["project_id"].as_i64()).collect();
        assert_eq!(ids, vec![Some(100), Some(101)]);

        assert_no_disk_catalog(data.path());
        drop(app);
        owner.shutdown().unwrap();
    }
}
