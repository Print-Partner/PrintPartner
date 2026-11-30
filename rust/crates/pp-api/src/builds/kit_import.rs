//! Kit bundle multipart upload routes (`POST /imports/kit-bundle` and
//! `POST /api/v1/imports/kit-bundle`, `GRE-425` slice 2).
//!
//! Validates uploads with [`pp_services::kit`], executes one atomic transaction via
//! [`BuildGraphClient::import_kit_bundle`], and serves RFC 9457 problems via [`ToProblem`].

use crate::{
    accepted::{AcceptedHttpConfig, Gate, internal, ok_json},
    loopback::PresentedCredential,
    multipart_form::{self, Limits},
    problem::{self, Problem, ProblemType, ToProblem},
};
use axum::{
    Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderValue, header},
    response::Response,
    routing::post,
};
use pp_services::kit::{
    KIT_JSON_TOO_LARGE_DETAIL, KitBundleError as ServiceKitBundleError,
    source_refs::{
        INVALID_COMMUNITY_MANIFEST_SLUG_DETAIL, SourceRefError, collect_kit_bundle_source_refs,
    },
};
use pp_storage::{
    build_graph::{
        BuildGraphClient,
        kit_import::{
            KitImportError, KitImportLayer, KitImportLayerProject, KitImportPart, KitImportRequest,
            KitImportSourceRef, parse_kit_manifest,
        },
    },
    read_model::views::js_trim,
};
use serde_json::Value;
use std::sync::Arc;

pub const ROUTE_KIT_IMPORT: &str = "/imports/kit-bundle";
pub const ROUTE_KIT_IMPORT_V1: &str = "/api/v1/imports/kit-bundle";
pub const MAX_KIT_BUNDLE_UPLOAD_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_MULTIPART_FIELD_BYTES: usize = 64 * 1024;
pub const KIT_BUNDLE_UPLOAD_TOO_LARGE_DETAIL: &str = "Kit bundle exceeds the 64 MiB upload limit";

const MAX_SAFE_INT: i64 = 9_007_199_254_740_991;
const MAX_ROLE_UTF16_LEN: usize = 200;

const KIT_IMPORT_FORM: Limits = Limits {
    fields: 1,
    field_bytes: MAX_MULTIPART_FIELD_BYTES,
    file_bytes: MAX_KIT_BUNDLE_UPLOAD_BYTES,
    file_names: &["file"],
    second_file: "Only one kit bundle file may be uploaded",
    too_large: KIT_BUNDLE_UPLOAD_TOO_LARGE_DETAIL,
    unreadable: "Invalid multipart upload",
};

#[derive(Clone)]
struct App {
    gate: Gate,
    builds: BuildGraphClient,
    uploads: Arc<tokio::sync::Semaphore>,
}

/// Mounts `POST /imports/kit-bundle` and `POST /api/v1/imports/kit-bundle`
/// when `PP_DESKTOP_REBUILD` was `1` or `true`; otherwise nothing.
pub fn kit_import_router(config: AcceptedHttpConfig, builds: BuildGraphClient) -> Router {
    let Some(gate) = Gate::open(config) else {
        return Router::new();
    };
    let routes = Router::new()
        .route(ROUTE_KIT_IMPORT, post(import_kit_bundle))
        .route(ROUTE_KIT_IMPORT_V1, post(import_kit_bundle))
        .layer(DefaultBodyLimit::max(
            MAX_KIT_BUNDLE_UPLOAD_BYTES + 256 * 1024,
        ));
    gate.guard(routes).with_state(App {
        gate,
        builds,
        uploads: Arc::new(tokio::sync::Semaphore::new(2)),
    })
}

async fn import_kit_bundle(State(app): State<App>, request: Request) -> Response {
    let Some(presented) = request.extensions().get::<PresentedCredential>().cloned() else {
        return problem::response(
            axum::http::StatusCode::UNAUTHORIZED,
            "Authentication required",
        );
    };
    let Ok(_permit) = app.uploads.clone().try_acquire_owned() else {
        return problem::overloaded("Too many kit bundle imports");
    };
    let form = match multipart_form::read(request, &KIT_IMPORT_FORM).await {
        Ok(form) => form,
        Err(response) => return *response,
    };
    if form.truncated.iter().any(|name| name == "new_name") {
        return problem::refused(&KitImportHttpError::InvalidField(
            "new_name exceeds size limit",
        ));
    }
    let desired_name = form
        .field("new_name")
        .map(js_trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned);
    let Some((filename, bytes)) = form.file else {
        return problem::refused(&KitImportHttpError::FileRequired);
    };
    let import_request = match build_import_request(&bytes, filename.as_deref(), desired_name) {
        Ok(req) => req,
        Err(error) => return problem::refused(&error),
    };
    let credential = presented.into_credential();
    let builds = app.builds.clone();
    match app
        .gate
        .blocking(move |cancelled, wait| {
            builds.import_kit_bundle(credential, import_request, &cancelled, wait)
        })
        .await
    {
        Ok(Ok(result)) => {
            let mut response = ok_json(&result);
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response
        }
        Ok(Err(error)) => {
            if let KitImportError::ObservationFailed { ref detail } = error {
                log::warn!("Kit bundle import observation failed: {detail}");
            }
            problem::refused(&KitImportHttpError::Storage(error))
        }
        Err(_) => internal(),
    }
}

#[derive(Debug)]
pub(crate) enum KitImportHttpError {
    FileRequired,
    InvalidField(&'static str),
    KitJsonTooLarge,
    NotKit,
    UnsupportedVersion,
    MissingKitJson,
    InvalidArchive,
    InvalidJson,
    InvalidCommunityManifestSlug,
    MalformedSourceRefs,
    InvalidPart,
    Storage(KitImportError),
}

impl From<ServiceKitBundleError> for KitImportHttpError {
    fn from(error: ServiceKitBundleError) -> Self {
        match error {
            ServiceKitBundleError::TooLarge => Self::KitJsonTooLarge,
            ServiceKitBundleError::NotKit | ServiceKitBundleError::NullDocument => Self::NotKit,
            ServiceKitBundleError::UnsupportedVersion => Self::UnsupportedVersion,
            ServiceKitBundleError::MissingKitJson => Self::MissingKitJson,
            ServiceKitBundleError::Zip(_) => Self::InvalidArchive,
            ServiceKitBundleError::Json(_) => Self::InvalidJson,
        }
    }
}

impl From<SourceRefError> for KitImportHttpError {
    fn from(error: SourceRefError) -> Self {
        match error {
            SourceRefError::InvalidCommunityManifestSlug => Self::InvalidCommunityManifestSlug,
            SourceRefError::Malformed(_) => Self::MalformedSourceRefs,
        }
    }
}

impl From<KitImportError> for KitImportHttpError {
    fn from(error: KitImportError) -> Self {
        Self::Storage(error)
    }
}

impl ToProblem for KitImportHttpError {
    fn to_problem(&self) -> Problem {
        match self {
            Self::FileRequired => {
                Problem::new(ProblemType::Validation, 400, "Kit bundle file required")
            }
            Self::InvalidField(detail) => Problem::new(ProblemType::Validation, 400, detail),
            Self::KitJsonTooLarge => Problem::new(
                ProblemType::MalformedRequest,
                413,
                KIT_JSON_TOO_LARGE_DETAIL,
            ),
            Self::NotKit => {
                Problem::new(ProblemType::Validation, 400, "Not a Print Partner kit file")
            }
            Self::UnsupportedVersion => {
                Problem::new(ProblemType::Validation, 400, "Unsupported kit version")
            }
            Self::MissingKitJson => Problem::new(
                ProblemType::Validation,
                400,
                "Missing kit.json in kit archive",
            ),
            Self::InvalidArchive => {
                Problem::new(ProblemType::Validation, 400, "Invalid kit bundle archive")
            }
            Self::InvalidJson => {
                Problem::new(ProblemType::Validation, 400, "Invalid kit bundle JSON")
            }
            Self::InvalidCommunityManifestSlug => Problem::new(
                ProblemType::Validation,
                400,
                INVALID_COMMUNITY_MANIFEST_SLUG_DETAIL,
            ),
            Self::MalformedSourceRefs => Problem::new(
                ProblemType::Validation,
                400,
                "Kit bundle source references are malformed",
            ),
            Self::InvalidPart => Problem::new(
                ProblemType::Validation,
                400,
                "Invalid imported part in kit bundle",
            ),
            Self::Storage(error) => match error {
                KitImportError::BuildLimitReached => Problem::new(
                    ProblemType::Conflict,
                    409,
                    "The installation already has the maximum number of Builds",
                ),
                KitImportError::DuplicateNameExhausted { .. } => Problem::new(
                    ProblemType::Conflict,
                    409,
                    "All candidate names for this Build are already taken",
                ),
                KitImportError::InvalidProfileName { .. } => {
                    Problem::new(ProblemType::Validation, 400, "Invalid Build name")
                }
                KitImportError::InvalidKitManifest { .. } => {
                    Problem::new(ProblemType::Validation, 400, "Invalid kit manifest")
                }
                KitImportError::InvalidCommunityManifestSlug => Problem::new(
                    ProblemType::Validation,
                    400,
                    INVALID_COMMUNITY_MANIFEST_SLUG_DETAIL,
                ),
                KitImportError::InvalidSourceRef { .. } => Problem::new(
                    ProblemType::Validation,
                    400,
                    "Invalid kit bundle source reference",
                ),
                KitImportError::DuplicateLayerSource { .. } => Problem::new(
                    ProblemType::Conflict,
                    409,
                    "Duplicate source attachment in kit layers",
                ),
                KitImportError::InvalidPart { .. } => Problem::new(
                    ProblemType::Validation,
                    400,
                    "Invalid imported part in kit bundle",
                ),
                KitImportError::LimitExceeded { .. } => Problem::new(
                    ProblemType::MalformedRequest,
                    413,
                    "Kit bundle exceeds size or count limits",
                ),
                KitImportError::ObservationFailed { .. } => Problem::new(
                    ProblemType::Validation,
                    422,
                    "Kit bundle import could not observe source files",
                ),
                KitImportError::Writer(writer) => writer.to_problem(),
            },
        }
    }
}

pub(crate) fn build_import_request(
    bytes: &[u8],
    filename: Option<&str>,
    desired_name: Option<String>,
) -> Result<KitImportRequest, KitImportHttpError> {
    let data = pp_services::kit::parse_kit_bundle(bytes, filename)?;
    let source_refs = collect_kit_bundle_source_refs(&data)?
        .into_iter()
        .map(|s| KitImportSourceRef {
            name: s.name,
            url: s.url,
            branch: s.branch,
            tag: s.tag,
            source_kind: s.source_kind,
            source_type: s.source_type,
            role: s.role,
            category: s.category,
            import_rules: s.import_rules,
            manifest_community_slug: s.manifest_community_slug,
            layer_type: s.layer_type,
        })
        .collect();

    let (profile_name, order_number) = match data.get("profile").and_then(Value::as_object) {
        Some(profile) => (
            scalar_text_opt(profile.get("name")),
            profile
                .get("order_number")
                .and_then(Value::as_str)
                .map(str::to_owned),
        ),
        None => (None, None),
    };

    let kit_manifest = match data.get("kit_manifest") {
        Some(raw) if raw.is_object() => Some(parse_kit_manifest(raw)?),
        _ => None,
    };

    let layers = data
        .get("layers")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_object)
                .map(|layer| {
                    let layer_order = layer.get("layer_order").and_then(json_i64);
                    let layer_type = match layer.get("layer_type") {
                        None | Some(Value::Null) => "addon".to_owned(),
                        Some(v) => scalar_text(v).unwrap_or_else(|| "addon".to_owned()),
                    };
                    let project = layer.get("project").and_then(Value::as_object).map(|proj| {
                        KitImportLayerProject {
                            name: scalar_text_opt(proj.get("name")).unwrap_or_default(),
                            url: scalar_text_opt(proj.get("url")).unwrap_or_default(),
                        }
                    });
                    KitImportLayer {
                        layer_order,
                        layer_type,
                        project,
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    let parts = match data.get("parts").and_then(Value::as_array) {
        Some(items) => items
            .iter()
            .filter_map(Value::as_object)
            .map(parse_import_part)
            .collect::<Result<Vec<_>, _>>()?,
        None => Vec::new(),
    };

    Ok(KitImportRequest {
        desired_name,
        profile_name,
        order_number,
        source_refs,
        layers,
        kit_manifest,
        parts,
    })
}

fn parse_import_part(
    part: &serde_json::Map<String, Value>,
) -> Result<KitImportPart, KitImportHttpError> {
    let match_key = part
        .get("match_key")
        .and_then(Value::as_str)
        .map(js_trim)
        .filter(|s| !s.is_empty())
        .ok_or(KitImportHttpError::InvalidPart)?
        .to_owned();
    let relative_path = match part.get("relative_path").and_then(Value::as_str) {
        Some(raw) => {
            let trimmed = js_trim(raw);
            if trimmed.is_empty() {
                return Err(KitImportHttpError::InvalidPart);
            }
            trimmed.to_owned()
        }
        None => match_key.clone(),
    };
    let included = match part.get("included") {
        Some(val) => Some(val.as_bool().ok_or(KitImportHttpError::InvalidPart)?),
        None => None,
    };
    let quantity_override = match part.get("quantity_override") {
        Some(Value::Null) => Some(None),
        Some(val) => Some(Some(
            safe_integer(val).ok_or(KitImportHttpError::InvalidPart)?,
        )),
        None => None,
    };
    let role = match part.get("role") {
        Some(val) => {
            let raw = val.as_str().ok_or(KitImportHttpError::InvalidPart)?;
            if js_trim(raw).is_empty() || raw.encode_utf16().count() > MAX_ROLE_UTF16_LEN {
                return Err(KitImportHttpError::InvalidPart);
            }
            Some(raw.to_owned())
        }
        None => None,
    };
    let opt_str = |key: &str| {
        part.get(key)
            .and_then(Value::as_str)
            .map(js_trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let print_units = match part.get("print_units") {
        Some(Value::Array(arr)) => Some(arr.iter().map(js_truthy).collect()),
        _ => None,
    };
    Ok(KitImportPart {
        match_key,
        relative_path,
        source_layer: part
            .get("source_layer")
            .and_then(Value::as_str)
            .map(str::to_owned),
        included,
        quantity_override,
        role,
        filament_color_id: opt_str("filament_color_id"),
        filament_custom_hex: opt_str("filament_custom_hex"),
        spoolman_spool_id: opt_str("spoolman_spool_id"),
        print_units,
    })
}

fn scalar_text_opt(value: Option<&Value>) -> Option<String> {
    value.and_then(scalar_text)
}

fn scalar_text(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(s) => {
            let t = js_trim(s);
            (!t.is_empty()).then(|| t.to_owned())
        }
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        Value::Array(_) | Value::Object(_) => None,
    }
}

fn safe_integer(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .filter(|n| n.abs() <= MAX_SAFE_INT)
        .or_else(|| {
            value
                .as_f64()
                .filter(|f| f.is_finite() && f.fract() == 0.0 && f.abs() <= MAX_SAFE_INT as f64)
                .map(|f| f as i64)
        })
}

fn json_i64(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| {
        value
            .as_f64()
            .filter(|f| f.is_finite() && f.fract() == 0.0 && f.abs() <= i64::MAX as f64)
            .map(|f| f as i64)
    })
}

fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|v| v != 0.0 && !v.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

#[cfg(test)]
#[path = "kit_import/tests.rs"]
mod tests;
