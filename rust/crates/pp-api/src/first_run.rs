//! Authenticated first-run view route (`GET /api/v2/first-run`).
use crate::admin::{AdminHttpConfig, Gate};
use axum::{Router, extract::State, http::StatusCode, response::Response, routing::get};
use pp_storage::read_model::ReadClient;
use serde::{Deserialize, Serialize};
use std::{fmt, sync::Arc};

/// Whether this installation starts fresh or from a completed Node import.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum FirstRunDataState {
    /// No completed Node import report is present.
    Fresh,
    /// A completed Node import report (`import-report.json`) is present.
    Imported,
}

/// Path-free counts and schema versions from a completed Node import report.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct FirstRunImportSummary {
    pub complete: bool,
    pub source_schema: u64,
    pub schema: u64,
    pub builds: u64,
    pub sources: u64,
    pub printers: u64,
    pub unmatched_prints: u64,
    pub rebased_sources: u64,
    pub sources_outside: u64,
    pub sources_missing: u64,
    pub verified_tables: u64,
    pub verified_rows: u64,
    pub files: u64,
    pub bytes: u64,
}

/// Read-only status of first-run setup and listener exposure.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct FirstRunStatus {
    pub data_state: FirstRunDataState,
    pub import_summary: Option<FirstRunImportSummary>,
    pub sharing_off: bool,
    pub explicit_listener: bool,
}

/// Failure inspecting first-run state. Holds no path so error replies never leak one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FirstRunReadError {
    Unavailable,
}

impl fmt::Display for FirstRunReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable => f.write_str("Could not inspect first-run status"),
        }
    }
}

impl std::error::Error for FirstRunReadError {}

/// Port reading the current installation's first-run state.
pub trait FirstRunPort: Send + Sync + 'static {
    fn status(&self) -> Result<FirstRunStatus, FirstRunReadError>;
}

/// Mounts `GET /api/v2/first-run` behind the admin gate when
/// `PP_DESKTOP_REBUILD` was `1` or `true`.
pub fn first_run_router(
    config: AdminHttpConfig,
    client: ReadClient,
    port: Arc<dyn FirstRunPort>,
) -> Router {
    let Some(gate) = Gate::new(config, client) else {
        return Router::new();
    };
    gate.guard(Router::new().route("/api/v2/first-run", get(read)))
        .with_state(port)
}

async fn read(State(port): State<Arc<dyn FirstRunPort>>) -> Response {
    let status = match tokio::task::spawn_blocking(move || port.status()).await {
        Ok(Ok(status)) => status,
        Ok(Err(FirstRunReadError::Unavailable)) | Err(_) => return unavailable(),
    };
    match serde_json::to_string(&status) {
        Ok(body) => crate::admin::response(StatusCode::OK, "application/json; charset=utf-8", body),
        Err(_) => unavailable(),
    }
}

fn unavailable() -> Response {
    crate::problem::coded(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Could not inspect first-run status",
        "first_run_unavailable",
    )
}

/// Metadata for generation and the core mounted-route contract test.
pub const CLIENT_ROUTE: crate::client_contract::ClientRoute = crate::client_contract::ClientRoute {
    name: "readFirstRun",
    method: "GET",
    path: "/api/v2/first-run",
    auth: crate::client_contract::ClientAuth::Credential,
    request: None,
    response: "FirstRunStatus",
    text_params: &[],
    headers: &[],
};

/// Registers [`FirstRunStatus`], [`CLIENT_ROUTE`], and Rust-serialized fixtures.
#[cfg(feature = "codegen")]
pub fn client_document(document: &mut serde_json::Value) -> Result<(), serde_json::Error> {
    use crate::client_contract::codegen::served;

    let mut schema = schemars::schema_for!(FirstRunStatus);
    // Responses always serialize import_summary, including its null value.
    if let Some(object) = schema.schema.object.as_mut() {
        object.required.insert("import_summary".into());
    }
    document["dtos"]["FirstRunStatus"] = serde_json::to_value(schema)?;
    if let Some(routes) = document["routes"].as_array_mut() {
        routes.push(serde_json::to_value(CLIENT_ROUTE)?);
    }
    let fresh = FirstRunStatus {
        data_state: FirstRunDataState::Fresh,
        import_summary: None,
        sharing_off: true,
        explicit_listener: false,
    };
    let imported = FirstRunStatus {
        data_state: FirstRunDataState::Imported,
        import_summary: Some(FirstRunImportSummary {
            complete: true,
            source_schema: 34,
            schema: 51,
            builds: 3,
            sources: 2,
            printers: 2,
            unmatched_prints: 2,
            rebased_sources: 2,
            sources_outside: 0,
            sources_missing: 0,
            verified_tables: 18,
            verified_rows: 42,
            files: 12,
            bytes: 4096,
        }),
        sharing_off: true,
        explicit_listener: true,
    };
    let mut fixtures = vec![
        served("FirstRunStatus", "fresh", fresh)?,
        served("FirstRunStatus", "imported", imported)?,
    ];
    if let Some(all) = document["fixtures"].as_array_mut() {
        all.append(&mut fixtures);
    }
    Ok(())
}
