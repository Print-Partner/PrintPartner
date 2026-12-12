//! `POST /api/v2/printers` and `GET`, `PATCH` and `DELETE
//! /api/v2/printers/{id}`: the replacement Settings screen adds, reads, edits
//! and removes a printer. `PUT /api/v2/printers/{id}/loaded-filaments` sets
//! what each filament slot holds (GRE-2226). `GET /api/v2/printers`, the Farm list with
//! live state, stays in [`crate::farm`].
//!
//! Storage owns the rules and answers `PrinterSetupError`. The mapping to a
//! status code and a problem body is [`crate::integrations::refused`], shared
//! with the integration routes; this module only supplies its own wording.

use crate::accepted::AcceptedHttpConfig;
use crate::integrations::{App, Wording, answer, mounted, sent, unreadable};
use crate::loopback::PresentedCredential;
use crate::problem::{self, ProblemCode};
use axum::{
    Extension, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State},
    response::Response,
    routing::{get, post, put},
};
use pp_storage::{
    printer_setup::{
        LoadedFilament, NewPrinter, Printer, PrinterPatch, PrinterSetupClient, PrinterSetupError,
    },
    read_model::Credential,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{sync::atomic::AtomicBool, time::Duration};

const BODY_LIMIT: usize = 16 * 1024;
const WORDING: Wording = Wording {
    invalid: ProblemCode::InvalidPrinter,
    not_found: ("Printer not found", ProblemCode::PrinterNotFound),
    limit: (
        "The printer limit is reached. Delete one first.",
        ProblemCode::PrinterLimit,
    ),
};

/// `POST /api/v2/printers` body. Lengths are whole millimetres: a fractional
/// value is refused as a validation error that names the field.
#[derive(Deserialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct CreatePrinterRequest {
    pub name: String,
    pub model: String,
    pub bed_width_mm: u32,
    pub bed_depth_mm: u32,
    pub bed_height_mm: u32,
    /// The strip along each bed edge that stays empty. Defaults to 4.
    pub margin_mm: Option<u32>,
    /// 1 to 4. Defaults to 1.
    pub max_filament_slots: Option<u8>,
    /// A stored Moonraker, PrusaLink or Bambu integration.
    pub integration_id: Option<String>,
}

/// `PATCH /api/v2/printers/{id}` body. A field that is absent or null keeps
/// its stored value, except `integration_id`: there null unlinks the printer
/// and only an absent field keeps the link.
#[derive(Deserialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct UpdatePrinterRequest {
    pub name: Option<String>,
    pub model: Option<String>,
    pub bed_width_mm: Option<u32>,
    pub bed_depth_mm: Option<u32>,
    pub bed_height_mm: Option<u32>,
    pub margin_mm: Option<u32>,
    pub max_filament_slots: Option<u8>,
    #[serde(default, deserialize_with = "sent")]
    pub integration_id: Option<Option<String>>,
    /// The fitted nozzle's diameter in micrometres, 100 to 2000: 400 is
    /// 0.4 mm. Reflow compares it (GRE-1015); no answer shows it yet.
    pub nozzle_um: Option<u32>,
}

/// A stored printer's configuration. Lengths are whole millimetres. Its live
/// state is in the Farm list.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct PrinterConfig {
    pub id: String,
    pub name: String,
    pub model: String,
    pub bed_width_mm: u32,
    pub bed_depth_mm: u32,
    /// Null only for a printer that came from an installation without one.
    pub bed_height_mm: Option<u32>,
    pub margin_mm: u32,
    pub max_filament_slots: u8,
    pub integration_id: Option<String>,
}

impl From<Printer> for PrinterConfig {
    fn from(printer: Printer) -> Self {
        Self {
            id: printer.id,
            name: printer.name,
            model: printer.model,
            bed_width_mm: printer.bed_width_mm,
            bed_depth_mm: printer.bed_depth_mm,
            bed_height_mm: printer.bed_height_mm,
            margin_mm: printer.margin_mm,
            max_filament_slots: printer.max_filament_slots,
            integration_id: printer.integration_id,
        }
    }
}

/// `PUT /api/v2/printers/{id}/loaded-filaments` body: the whole set. A slot
/// left out is stored empty.
#[derive(Deserialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SetLoadedFilamentsRequest {
    pub slots: Vec<SlotFilamentRequest>,
}

/// One slot's filament. Text is trimmed; a blank ID reads as none.
#[derive(Deserialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SlotFilamentRequest {
    /// 1 to the printer's `max_filament_slots`.
    pub slot: u8,
    /// A catalog colour or `spoolman:{integration}:filament:{id}`.
    pub filament_color_id: Option<String>,
    /// Display text. Defaults to empty.
    pub label: Option<String>,
    /// `spoolman:{integration}:spool:{id}`, as `GET /api/v2/spools` names it.
    pub spool_id: Option<String>,
}

/// The printer's slots after the write, one per slot in order.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct PrinterLoadedFilaments {
    pub printer_id: String,
    pub loaded_filaments: Vec<SlotFilament>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct SlotFilament {
    pub slot: u8,
    /// Always sent, null included (the client contract marks it required).
    pub filament_color_id: Option<String>,
    pub label: String,
    /// Always sent, null included.
    pub spool_id: Option<String>,
}

impl From<Printer> for PrinterLoadedFilaments {
    fn from(printer: Printer) -> Self {
        Self {
            printer_id: printer.id,
            loaded_filaments: printer
                .loaded_filaments
                .into_iter()
                .map(|one| SlotFilament {
                    slot: one.slot,
                    filament_color_id: one.filament_color_id,
                    label: one.label,
                    spool_id: one.spool_id,
                })
                .collect(),
        }
    }
}

/// Mounted and guarded like the integration routes.
pub fn printers_router(config: AcceptedHttpConfig, setup: PrinterSetupClient) -> Router {
    let routes = Router::new()
        .route("/api/v2/printers", post(create))
        .route(
            "/api/v2/printers/{id}",
            get(read).patch(update).delete(remove),
        )
        .route("/api/v2/printers/{id}/loaded-filaments", put(set_loaded))
        .layer(DefaultBodyLimit::max(BODY_LIMIT));
    mounted(config, setup, routes)
}

fn parsed<T: DeserializeOwned>(body: &[u8]) -> Result<T, Box<Response>> {
    problem::parse_body(body).map_err(|errors| Box::new(unreadable(body, errors, &WORDING)))
}

async fn create(
    State(app): State<App>,
    Extension(presented): Extension<PresentedCredential>,
    body: Bytes,
) -> Response {
    let request: CreatePrinterRequest = match parsed(&body) {
        Ok(request) => request,
        Err(refusal) => return *refusal,
    };
    let new = NewPrinter {
        name: request.name,
        model: request.model,
        bed_width_mm: request.bed_width_mm,
        bed_depth_mm: request.bed_depth_mm,
        bed_height_mm: request.bed_height_mm,
        margin_mm: request.margin_mm.unwrap_or(4),
        max_filament_slots: request.max_filament_slots.unwrap_or(1),
        integration_id: request.integration_id,
    };
    answer(&app, &WORDING, move |setup, cancelled, wait| {
        let created = setup.create_printer(presented.into_credential(), new, &cancelled, wait);
        created.map(PrinterConfig::from)
    })
    .await
}

async fn update(
    State(app): State<App>,
    Extension(presented): Extension<PresentedCredential>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let request: UpdatePrinterRequest = match parsed(&body) {
        Ok(request) => request,
        Err(refusal) => return *refusal,
    };
    let patch = PrinterPatch {
        name: request.name,
        model: request.model,
        bed_width_mm: request.bed_width_mm,
        bed_depth_mm: request.bed_depth_mm,
        bed_height_mm: request.bed_height_mm,
        margin_mm: request.margin_mm,
        max_filament_slots: request.max_filament_slots,
        integration_id: request.integration_id,
        nozzle_um: request.nozzle_um,
    };
    answer(&app, &WORDING, move |setup, cancelled, wait| {
        let credential = presented.into_credential();
        let updated = setup.update_printer(credential, id, patch, &cancelled, wait);
        updated.map(PrinterConfig::from)
    })
    .await
}

async fn set_loaded(
    State(app): State<App>,
    Extension(presented): Extension<PresentedCredential>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let request: SetLoadedFilamentsRequest = match parsed(&body) {
        Ok(request) => request,
        // The credential is proven before a malformed body is answered, so
        // a refused credential always reads 401, never a body error.
        Err(refusal) => {
            let proven = answer(&app, &WORDING, move |setup, cancelled, wait| {
                let credential = presented.into_credential();
                setup.read_printer(credential, &id, &cancelled, wait)?;
                Ok(())
            })
            .await;
            return if proven.status().is_success() {
                *refusal
            } else {
                proven
            };
        }
    };
    let slots = request
        .slots
        .into_iter()
        .map(|one| LoadedFilament {
            slot: one.slot,
            filament_color_id: one.filament_color_id,
            label: one.label.unwrap_or_default(),
            spool_id: one.spool_id,
        })
        .collect();
    answer(&app, &WORDING, move |setup, cancelled, wait| {
        let credential = presented.into_credential();
        let set = setup.set_loaded_filaments(credential, id, slots, &cancelled, wait);
        set.map(PrinterLoadedFilaments::from)
    })
    .await
}

/// Read and delete differ only in the storage call.
type ById = fn(&PrinterSetupClient, Credential, String, &AtomicBool, Duration) -> Stored;
type Stored = Result<Printer, PrinterSetupError>;

async fn one(app: App, presented: PresentedCredential, id: String, operation: ById) -> Response {
    answer(&app, &WORDING, move |setup, cancelled, wait| {
        let stored = operation(&setup, presented.into_credential(), id, &cancelled, wait);
        stored.map(PrinterConfig::from)
    })
    .await
}

async fn read(
    State(app): State<App>,
    Extension(presented): Extension<PresentedCredential>,
    Path(id): Path<String>,
) -> Response {
    let read: ById = |setup, credential, id, cancelled, wait| {
        setup.read_printer(credential, &id, cancelled, wait)
    };
    one(app, presented, id, read).await
}

async fn remove(
    State(app): State<App>,
    Extension(presented): Extension<PresentedCredential>,
    Path(id): Path<String>,
) -> Response {
    one(app, presented, id, PrinterSetupClient::delete_printer).await
}

#[cfg(test)]
mod tests;
