//! Printer-plan bindings, update checks, workflow help, and the static OpenAPI document.
use crate::{
    accepted::failure,
    admin::{AdminHttpConfig, Gate, response},
    loopback::PresentedCredential,
    settings::{field, settled},
};
use axum::{
    Extension, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::get,
};
use pp_storage::{
    app_settings::{AppSettingsClient, Bindings, Key, Outcome},
    read_model::ReadClient,
};
use serde_json::{Value, json};
use std::{
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

#[derive(Clone)]
struct App {
    settings: AppSettingsClient,
    wait: Duration,
    updates: Arc<crate::update_check::UpdateCheck>,
}

pub fn support_router(
    config: AdminHttpConfig,
    reads: ReadClient,
    settings: AppSettingsClient,
) -> Router {
    let updates = crate::update_check::UpdateCheck::from_startup(
        config.server_updates,
        config.update_client.clone(),
    );
    let Some((gate, wait)) = Gate::with_wait(config, reads) else {
        return Router::new();
    };
    gated_routes(gate, wait, settings, Arc::new(updates))
}

/// The support routes behind `gate`. Unmatched paths are not routed here:
/// the product-wide `404` fallback lives on `pp-core`'s composed product
/// router, outside this gate's admission, Origin and credential checks.
fn gated_routes(
    gate: Gate,
    wait: Duration,
    settings: AppSettingsClient,
    updates: Arc<crate::update_check::UpdateCheck>,
) -> Router {
    let routes = Router::new()
        .route("/settings/printer-plan-bindings", get(list).put(put))
        .route(
            "/settings/printer-plan-bindings/{id}",
            axum::routing::delete(delete),
        )
        .route("/help/workflow", get(help));
    // Node exempts OpenAPI from both API-key and session authentication.
    let public = Router::new()
        .route(
            "/openapi.json",
            get(|| async {
                Response::builder()
                    .status(StatusCode::FOUND)
                    .header("location", "/api/v1/openapi.json")
                    .header("cache-control", "private, no-store")
                    .body(axum::body::Body::empty())
                    .unwrap_or_else(|_| internal())
            }),
        )
        .route("/api/v1/openapi.json", get(document))
        .route("/api/v2/openapi.json", get(document));
    let update_routes = Router::new().route("/settings/update-check", get(update));
    let update_routes = gate.clone().authentication_only().guard(
        Router::new()
            .merge(update_routes.clone())
            .nest("/api/v1", update_routes),
    );
    gate.guard(
        Router::new()
            .merge(routes.clone())
            .nest("/api/v1", routes)
            .layer(DefaultBodyLimit::max(1024 * 1024)),
    )
    .merge(update_routes)
    .with_state(App {
        settings,
        wait,
        updates,
    })
    .merge(public)
}

const OPENAPI_SHAPES: &str = include_str!("settings_support/openapi-shapes.json");
const WORKFLOW_HELP: &str = include_str!("settings_support/workflow-help.txt");
const WORKFLOW_HELP_API_TIP: &str = "\n- **API.** OpenAPI is available at `/api/v1/openapi.json`. Self-hosted installations can require an API key.\n";

fn document_shape() -> Option<Value> {
    let fixture: Value = serde_json::from_str(OPENAPI_SHAPES).ok()?;
    let mut document = fixture["metadata"].clone();
    let mut paths = serde_json::Map::new();
    for group in fixture["route_groups"].as_array()? {
        for path in group["paths"].as_array()? {
            paths.insert(path.as_str()?.into(), group["shape"].clone());
        }
    }
    document["paths"] = Value::Object(paths);
    Some(document)
}
async fn document() -> Response {
    document_shape().map(ok).unwrap_or_else(internal)
}
async fn help(
    State(app): State<App>,
    Extension(credential): Extension<PresentedCredential>,
) -> Response {
    let outcome = tokio::task::spawn_blocking(move || {
        app.settings.read(
            credential.into_credential(),
            Key::ExternalAccess,
            &AtomicBool::new(false),
            app.wait,
        )
    })
    .await;
    match settled(outcome) {
        Ok(Outcome::Value(mode)) => {
            let text = if mode.as_deref() == Some("off") {
                WORKFLOW_HELP.to_owned()
            } else {
                format!("{WORKFLOW_HELP}{WORKFLOW_HELP_API_TIP}")
            };
            response(StatusCode::OK, "text/plain; charset=utf-8", text)
        }
        Err(error) => *error,
        _ => internal(),
    }
}
async fn update(
    State(app): State<App>,
    axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    ok(app
        .updates
        .check(query.get("refresh").is_some_and(|v| v == "1"))
        .await)
}
async fn list(
    State(app): State<App>,
    Extension(credential): Extension<PresentedCredential>,
) -> Response {
    change(app, credential, Bindings::Get).await
}
async fn put(
    State(app): State<App>,
    Extension(credential): Extension<PresentedCredential>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    // Reuse the existing settings media-type and malformed-body contract.
    if let Err(error) = field(&headers, &body, "integration_id") {
        return *error;
    }
    let is_json = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"));
    let body = if is_json {
        serde_json::from_slice(&body).unwrap_or_else(|_| json!({}))
    } else {
        json!({})
    };
    change(app, credential, Bindings::Put(body)).await
}
async fn delete(
    State(app): State<App>,
    Extension(credential): Extension<PresentedCredential>,
    Path(id): Path<String>,
) -> Response {
    change(app, credential, Bindings::Delete(id)).await
}
async fn change(app: App, credential: PresentedCredential, change: Bindings) -> Response {
    let outcome = tokio::task::spawn_blocking(move || {
        app.settings.bindings(
            credential.into_credential(),
            change,
            &AtomicBool::new(false),
            app.wait,
        )
    })
    .await;
    match settled(outcome) {
        Ok(Outcome::Json(body)) => ok(body),
        Err(error) => *error,
        _ => internal(),
    }
}
fn ok(body: Value) -> Response {
    response(
        StatusCode::OK,
        "application/json; charset=utf-8",
        body.to_string(),
    )
}
fn internal() -> Response {
    failure(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error")
}

#[cfg(test)]
mod tests;
