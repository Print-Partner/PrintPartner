//! Node's PATCH /plans/{id} and POST /plans/{id}/archive through the Build
//! router (GRE-421 part 2).

use super::http::{
    App, Received, Refusal, SummaryContract, failure, missing_build, number_build_id, run,
    unreadable,
};
use axum::{
    extract::{Path, State},
    http::{Method, StatusCode},
    response::Response,
};
use pp_storage::build_graph::{ArchiveRefusal, BuildCommand, BuildPatch, SpecialRequest};
use serde::de::IgnoredAny;
use serde_json::Value;

/// Applies `patch` to the Build `id` names, or 404 when it names none.
async fn apply(
    app: App,
    received: Received,
    method: Method,
    id: &str,
    patch: BuildPatch,
) -> Response {
    let Some(build) = number_build_id(id) else {
        return missing_build(app, received.presented).await;
    };
    let legacy = received.contract == SummaryContract::LegacyV1;
    run(
        app,
        received.presented,
        method,
        received.path,
        received.contract,
        BuildCommand::Update {
            build,
            patch,
            legacy,
        },
    )
    .await
}

/// The client contract's body for `PATCH /api/v2/plans/{id}`: a rename. The
/// route trims the name, refuses a blank one with 400 "Profile name is
/// required" and another Build's name with 409 `duplicate_build_name`. It
/// also reads Node's `special_request`, `archived` and `touch_last_used`
/// fields, which the generated client does not send.
#[derive(Debug, serde::Deserialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RenameBuildRequest {
    pub name: String,
}

pub(super) async fn update(
    State(app): State<App>,
    Path(id): Path<String>,
    received: Received,
) -> Response {
    let fields = match serde_json::from_slice::<Value>(&received.bytes) {
        Ok(Value::Object(fields)) => fields,
        Ok(Value::Null) | Err(_) => return unreadable(),
        Ok(_) => Default::default(),
    };
    if fields.get("archived") == Some(&Value::Bool(false)) {
        return failure(
            StatusCode::BAD_REQUEST,
            "Cannot unarchive; duplicate the archived template instead",
        );
    }
    let patch = BuildPatch {
        name: fields
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_owned),
        special_request: fields.get("special_request").map(|value| match value {
            Value::Null => SpecialRequest::Clear,
            value if uncoercible(value) => SpecialRequest::Uncoercible,
            value => SpecialRequest::Text(crate::catalog::wire::js_string(value)),
        }),
        archive: fields.get("archived") == Some(&Value::Bool(true)),
        touch: fields.get("touch_last_used") == Some(&Value::Bool(true)),
    };
    apply(app, received, Method::PATCH, &id, patch).await
}

pub(super) async fn archive(
    State(app): State<App>,
    Path(id): Path<String>,
    received: Received,
) -> Response {
    if received.json && serde_json::from_slice::<IgnoredAny>(&received.bytes).is_err() {
        return unreadable();
    }
    let patch = BuildPatch {
        archive: true,
        ..BuildPatch::default()
    };
    apply(app, received, Method::POST, &id, patch).await
}

/// Whether JavaScript's `String(value)` throws: an object with its own
/// `toString` member, which JSON can only make non-callable, or an array
/// holding one.
fn uncoercible(value: &Value) -> bool {
    match value {
        Value::Object(fields) => fields.contains_key("toString"),
        Value::Array(items) => items.iter().any(uncoercible),
        _ => false,
    }
}

pub(super) fn archive_refused(refusal: ArchiveRefusal) -> Response {
    match refusal {
        ArchiveRefusal::Remaining => failure(
            StatusCode::BAD_REQUEST,
            "Archive only when print remaining is 0",
        ),
        ArchiveRefusal::CompatibilityDirty => Refusal::CompatibilityDirty.response(),
        ArchiveRefusal::Uninitialized => Refusal::Uninitialized.response(),
        ArchiveRefusal::Integrity => Refusal::Integrity.response(),
    }
}

/// The body of `POST /api/v2/plans/{id}/duplicate`: the experiment's name,
/// trimmed and checked as a Build name.
#[derive(Debug, serde::Deserialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct DuplicateBuildRequest {
    #[cfg_attr(feature = "codegen", schemars(with = "String"))]
    pub name: pp_storage::build_graph::BuildName,
}

/// Create a detached experiment; accepted choices become an editable draft.
pub(super) async fn duplicate(
    State(app): State<App>,
    Path(id): Path<String>,
    received: Received,
) -> Response {
    let Some(build) = number_build_id(&id) else {
        return missing_build(app, received.presented).await;
    };
    let Ok(body) = serde_json::from_slice::<DuplicateBuildRequest>(&received.bytes) else {
        return unreadable();
    };
    if received.contract == SummaryContract::LegacyV1 {
        return failure(StatusCode::CONFLICT, "Duplicate this Build through /api/v2");
    }
    run(
        app,
        received.presented,
        Method::POST,
        received.path,
        received.contract,
        BuildCommand::Duplicate {
            build,
            name: body.name,
        },
    )
    .await
}

pub(super) fn has_experiments(builds: Vec<pp_storage::build_graph::ExperimentBuild>) -> Response {
    crate::problem::build(
        crate::problem::problem(
            StatusCode::CONFLICT,
            "Build has experiments",
            Some("build_has_experiments"),
        ),
        serde_json::Map::from_iter([("builds".into(), serde_json::json!(builds))]),
    )
}

/// The body of `POST /api/v2/plans/{id}/promote`: optional replacement order
/// number and expected parent `accepted_plan_version`.
#[derive(Debug, Default, serde::Deserialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub struct PromoteBuildRequest {
    #[serde(default)]
    pub order_number: Option<String>,
    #[serde(default)]
    pub expected_parent_version: Option<i64>,
}

/// The 200 answer to promoting an experiment: the promoted Build and its
/// retired parent.
#[derive(Debug, serde::Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct PromoteBuildResponse {
    pub profile: pp_storage::build_graph::wire::ProfileSummary,
    pub parent: pp_storage::build_graph::wire::ProfileSummary,
}

/// Promote an experiment to hold order authority and retire its parent atomically.
pub(super) async fn promote(
    State(app): State<App>,
    Path(id): Path<String>,
    received: Received,
) -> Response {
    let Some(build) = number_build_id(&id) else {
        return missing_build(app, received.presented).await;
    };
    let body = if received.bytes.is_empty() && !received.json {
        PromoteBuildRequest::default()
    } else {
        let Ok(body) = serde_json::from_slice::<PromoteBuildRequest>(&received.bytes) else {
            return unreadable();
        };
        body
    };
    if received.contract == SummaryContract::LegacyV1 {
        return failure(StatusCode::CONFLICT, "Promote this Build through /api/v2");
    }
    run(
        app,
        received.presented,
        Method::POST,
        received.path,
        received.contract,
        BuildCommand::Promote {
            build,
            order_number: body.order_number,
            expected_parent_version: body.expected_parent_version,
        },
    )
    .await
}

pub(super) fn duplicate_order(
    order_number: &str,
    builds: Vec<pp_storage::order_authority::OrderHolder>,
) -> Response {
    crate::problem::build(
        crate::problem::problem(
            StatusCode::CONFLICT,
            "Order number is already held by another Build",
            Some(crate::problem::ProblemCode::DuplicateOrder.as_str()),
        ),
        serde_json::Map::from_iter([
            ("order_number".into(), serde_json::json!(order_number)),
            ("builds".into(), serde_json::json!(builds)),
        ]),
    )
}
