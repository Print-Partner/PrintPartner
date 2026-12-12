//! The typed `printer.fleet` settings document, one row per printer in
//! stored order, and the four printer operations.
//!
//! The shape uses the field names Farm, Accept, Checkoff and the host lookup
//! already read. It has no version field, like [`super::integrations`]: it
//! changes only through a numbered schema step. Every named field is typed
//! strictly. A key the shape does not name is kept in [`Unread`] and never
//! read; a loaded-filament row takes no such key. The import drops both
//! before it writes, and names the field.
//!
//! Lengths are whole millimetres, as integers. A fractional value is not this
//! shape, and Node accepted one. The import rounds width, depth and height
//! down and the margin up, and lists each such change, before this reader
//! sees the document. A fractional length stored here is still refused.
//!
//! New values are checked in [`apply`] against what Accept can use: a bed
//! size is 1 to [`MAX_BED_MM`]; the margin is less than half the bed's width
//! and depth; a printer has 1 to [`MAX_FILAMENT_SLOTS`] filament slots; a new
//! link names a stored integration that reaches a printer. Values already
//! stored are not checked again, so a row that predates a check can still be
//! edited. The one exception is the stored margin, which is compared with a
//! bed size the edit changes.
//!
//! `device_id`, `preset_id` and `preferred_slicer` are stored and kept; no
//! operation here sets them. An edit sets `nozzle_um` (GRE-1015); a new
//! printer has none. [`PrinterSetupClient::set_loaded_filaments`]
//! replaces `loaded_filaments` (GRE-2226). Lowering the slot count drops the
//! empty `loaded_filaments` entries above it.

use super::{
    DocumentFault, Field, InvalidDocument, InvalidField, MAX_PRINTERS, PrinterSetupClient,
    PrinterSetupError, Reason, ServiceKind, SetupDocument, Unread, integrations::MAX_NAME_BYTES,
};
use crate::{
    read_model::Credential,
    write::{Installation, authorize},
};
use rusqlite::Transaction;
use serde::{Deserialize, Serialize};
use std::{sync::atomic::AtomicBool, time::Duration};

const FLEET_KEY: &str = crate::FLEET_SETTING;
pub const MAX_BED_MM: u32 = 10_000;
pub const MAX_FILAMENT_SLOTS: u8 = 4;
/// The nozzle diameters an edit may store, in micrometres: 0.1 to 2 mm.
pub const NOZZLE_UM: std::ops::RangeInclusive<u32> = 100..=2000;

/// One stored printer. `bed_width_mm`, `bed_depth_mm`, `bed_height_mm` and
/// `margin_mm` are whole millimetres.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Printer {
    pub id: String,
    pub name: String,
    pub model: String,
    pub bed_width_mm: u32,
    pub bed_depth_mm: u32,
    /// `None` only in a row that came from an installation without one;
    /// Accept cannot place on such a printer.
    pub bed_height_mm: Option<u32>,
    pub margin_mm: u32,
    pub max_filament_slots: u8,
    pub loaded_filaments: Vec<LoadedFilament>,
    /// The Moonraker, PrusaLink or Bambu integration that reaches the printer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_slicer: Option<String>,
    /// The fitted nozzle's diameter in micrometres: 400 is 0.4 mm. `None`
    /// until an edit sets it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nozzle_um: Option<u32>,
    /// Stored keys this shape does not name. Empty for a printer Rust made.
    #[serde(flatten)]
    pub unread: Unread,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LoadedFilament {
    pub slot: u8,
    pub filament_color_id: Option<String>,
    pub label: String,
    /// The Spoolman spool in the slot, `spoolman:{integration}:spool:{id}`
    /// (GRE-2226). Absent in every row written before it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spool_id: Option<String>,
}

impl LoadedFilament {
    /// An empty slot.
    pub fn empty(slot: u8) -> Self {
        Self {
            slot,
            filament_color_id: None,
            label: String::new(),
            spool_id: None,
        }
    }

    /// Whether the slot holds nothing: no filament, label or spool.
    pub fn is_empty(&self) -> bool {
        self.filament_color_id.is_none() && self.label.is_empty() && self.spool_id.is_none()
    }
}

/// Bytes a stored filament ID or spool reference may hold.
pub const MAX_FILAMENT_ID_BYTES: usize = 200;

/// Checks `slots` against a printer with `max` slots and answers one row per
/// slot, 1 to `max`, in order: a slot the request leaves out is empty. Text
/// is trimmed; a blank filament ID or spool reads as none.
fn loaded_slots(
    max: u8,
    slots: Vec<LoadedFilament>,
) -> Result<Vec<LoadedFilament>, PrinterSetupError> {
    let mut invalid = Vec::new();
    // Each refusal is reported once, however many slots share it.
    let mut fail = |reason| {
        let one = InvalidField {
            field: Field::Slots,
            reason,
        };
        if !invalid.contains(&one) {
            invalid.push(one);
        }
    };
    let mut rows: Vec<LoadedFilament> = (1..=max).map(LoadedFilament::empty).collect();
    let mut seen = Vec::new();
    let mut spools = Vec::new();
    let present =
        |text: Option<String>| text.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty());
    for one in slots {
        if !(1..=max).contains(&one.slot) {
            fail(Reason::OutOfRange);
            continue;
        }
        if seen.contains(&one.slot) {
            fail(Reason::Repeated);
        }
        seen.push(one.slot);
        let color = present(one.filament_color_id);
        let spool = present(one.spool_id);
        let label = one.label.trim().to_owned();
        if label.len() > MAX_NAME_BYTES
            || [&color, &spool].iter().any(|text| {
                text.as_ref()
                    .is_some_and(|t| t.len() > MAX_FILAMENT_ID_BYTES)
            })
        {
            fail(Reason::TooLong);
        }
        if let Some(spool) = &spool {
            if crate::read_model::stock::spoolman_ref(spool, ":spool:").is_none() {
                fail(Reason::NotASpool);
            } else if spools.contains(spool) {
                fail(Reason::Repeated);
            }
            spools.push(spool.clone());
        }
        rows[usize::from(one.slot - 1)] = LoadedFilament {
            slot: one.slot,
            filament_color_id: color,
            label,
            spool_id: spool,
        };
    }
    if invalid.is_empty() {
        Ok(rows)
    } else {
        Err(PrinterSetupError::Invalid(invalid))
    }
}

/// A new printer, before validation. Lengths are whole millimetres.
#[derive(Debug)]
pub struct NewPrinter {
    pub name: String,
    pub model: String,
    pub bed_width_mm: u32,
    pub bed_depth_mm: u32,
    pub bed_height_mm: u32,
    pub margin_mm: u32,
    pub max_filament_slots: u8,
    pub integration_id: Option<String>,
}

/// The fields to change. `None` keeps the stored value; `integration_id:
/// Some(None)` unlinks the printer.
#[derive(Debug, Default)]
pub struct PrinterPatch {
    pub name: Option<String>,
    pub model: Option<String>,
    pub integration_id: Option<Option<String>>,
    pub max_filament_slots: Option<u8>,
    pub margin_mm: Option<u32>,
    pub bed_width_mm: Option<u32>,
    pub bed_depth_mm: Option<u32>,
    pub bed_height_mm: Option<u32>,
    pub nozzle_um: Option<u32>,
}

/// The stored document, or which entry is not the typed shape and why.
pub(crate) fn parse(text: &str) -> Result<Vec<Printer>, InvalidDocument> {
    let fault = |entry, reason| InvalidDocument {
        document: SetupDocument::Printers,
        entry,
        reason,
    };
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(text).map_err(|_| fault(None, DocumentFault::NotAList))?;
    let mut printers: Vec<Printer> = Vec::with_capacity(rows.len());
    for (index, row) in rows.into_iter().enumerate() {
        let printer = serde_json::from_value::<Printer>(row)
            .ok()
            .filter(|printer| !printer.id.is_empty())
            .ok_or_else(|| fault(Some(index), DocumentFault::WrongShape))?;
        if printers.iter().any(|known| known.id == printer.id) {
            return Err(fault(Some(index), DocumentFault::DuplicateId));
        }
        printers.push(printer);
    }
    Ok(printers)
}

fn load(
    tx: &Transaction<'_>,
    installation: &Installation,
) -> Result<Vec<Printer>, PrinterSetupError> {
    match super::stored(tx, installation, FLEET_KEY)? {
        Some(text) => parse(&text).map_err(super::invalid_document),
        None => Ok(Vec::new()),
    }
}

/// A name or model without surrounding whitespace, checked.
fn text(field: Field, value: &str, fail: &mut impl FnMut(Field, Reason)) -> String {
    let value = value.trim();
    if value.is_empty() {
        fail(field, Reason::Empty);
    } else if value.len() > MAX_NAME_BYTES {
        fail(field, Reason::TooLong);
    }
    value.to_owned()
}

/// Whether `id` names a stored integration that reaches a printer.
fn reaches_a_printer(
    tx: &Transaction<'_>,
    installation: &Installation,
    id: &str,
) -> Result<bool, PrinterSetupError> {
    let hosts = [
        ServiceKind::Moonraker,
        ServiceKind::Prusalink,
        ServiceKind::Bambu,
    ];
    let integrations = super::load(tx, installation)?;
    Ok(integrations
        .iter()
        .any(|entry| entry.id() == id && hosts.contains(&entry.summary().kind)))
}

/// Applies `patch` to `row` and checks each value it sets. Create and edit
/// both go through here, so the rules live in one place. Every invalid field
/// is reported together; a slot that holds filament is reported only when the
/// values themselves are valid.
fn apply(
    tx: &Transaction<'_>,
    installation: &Installation,
    row: &mut Printer,
    patch: PrinterPatch,
) -> Result<(), PrinterSetupError> {
    let mut invalid = Vec::new();
    let mut fail = |field, reason| invalid.push(InvalidField { field, reason });
    if let Some(name) = patch.name {
        row.name = text(Field::Name, &name, &mut fail);
    }
    if let Some(model) = patch.model {
        row.model = text(Field::Model, &model, &mut fail);
    }
    let bed = |mm: u32| (1..=MAX_BED_MM).contains(&mm);
    let resized = patch.bed_width_mm.is_some() || patch.bed_depth_mm.is_some();
    let sizes = [
        (Field::BedWidth, patch.bed_width_mm),
        (Field::BedDepth, patch.bed_depth_mm),
        (Field::BedHeight, patch.bed_height_mm),
    ];
    let mut sized = true;
    for (field, _) in sizes.iter().filter(|(_, mm)| mm.is_some_and(|mm| !bed(mm))) {
        fail(*field, Reason::OutOfRange);
        sized = false;
    }
    row.bed_width_mm = patch.bed_width_mm.unwrap_or(row.bed_width_mm);
    row.bed_depth_mm = patch.bed_depth_mm.unwrap_or(row.bed_depth_mm);
    row.bed_height_mm = patch.bed_height_mm.or(row.bed_height_mm);
    // A new margin is checked against the bed, and so is the stored margin
    // when the bed changes. A bed that is itself refused is not compared.
    row.margin_mm = patch.margin_mm.unwrap_or(row.margin_mm);
    if sized && (patch.margin_mm.is_some() || resized) {
        // The test Accept applies: twice the margin must leave some bed.
        let doubled = u64::from(row.margin_mm) * 2;
        if doubled >= u64::from(row.bed_width_mm.min(row.bed_depth_mm)) {
            fail(Field::Margin, Reason::OutOfRange);
        }
    }
    if let Some(nozzle) = patch.nozzle_um {
        if !NOZZLE_UM.contains(&nozzle) {
            fail(Field::Nozzle, Reason::OutOfRange);
        }
        row.nozzle_um = Some(nozzle);
    }
    let mut slot_in_use = false;
    match patch.max_filament_slots {
        Some(slots) if !(1..=MAX_FILAMENT_SLOTS).contains(&slots) => {
            fail(Field::FilamentSlots, Reason::OutOfRange);
        }
        Some(slots) => {
            let removed = |filament: &LoadedFilament| filament.slot > slots;
            slot_in_use = row
                .loaded_filaments
                .iter()
                .any(|one| removed(one) && !one.is_empty());
            row.loaded_filaments.retain(|filament| !removed(filament));
            row.max_filament_slots = slots;
        }
        None => {}
    }
    // A link is checked only when it changes, so a printer whose integration
    // was deleted can still be edited without unlinking it first.
    if let Some(link) = patch
        .integration_id
        .filter(|link| *link != row.integration_id)
    {
        if let Some(id) = link.as_deref()
            && !reaches_a_printer(tx, installation, id)?
        {
            fail(Field::IntegrationId, Reason::NotAPrinterHost);
        }
        row.integration_id = link;
    }
    if !invalid.is_empty() {
        return Err(PrinterSetupError::Invalid(invalid));
    }
    if slot_in_use {
        return Err(PrinterSetupError::SlotHoldsFilament);
    }
    Ok(())
}

impl PrinterSetupClient {
    /// One write to the stored printers: it proves the credential, loads the
    /// document, runs `change` and stores the document when `change` answers.
    fn change_printers(
        &self,
        name: &'static str,
        (credential, cancelled, wait): (Credential, &AtomicBool, Duration),
        change: impl FnOnce(
            &Transaction<'_>,
            &Installation,
            &mut Vec<Printer>,
        ) -> Result<Printer, PrinterSetupError>
        + Send
        + 'static,
    ) -> Result<Printer, PrinterSetupError> {
        let policy = self.policy;
        self.shared.write(name, cancelled, wait, move |tx, _| {
            let installation = authorize(tx, &credential, policy)?;
            let mut printers = load(tx, &installation)?;
            let answer = change(tx, &installation, &mut printers)?;
            super::store(tx, &installation, FLEET_KEY, &printers)?;
            Ok(answer)
        })?
    }

    /// Stores a new printer and answers it.
    pub fn create_printer(
        &self,
        credential: Credential,
        new: NewPrinter,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<Printer, PrinterSetupError> {
        let caller = (credential, cancelled, wait);
        let name = "printer_setup.create_printer";
        self.change_printers(name, caller, move |tx, installation, printers| {
            let mut row = Printer {
                id: hex::encode(rand::random::<[u8; 16]>()),
                name: String::new(),
                model: String::new(),
                bed_width_mm: 0,
                bed_depth_mm: 0,
                bed_height_mm: None,
                margin_mm: 0,
                max_filament_slots: 1,
                loaded_filaments: Vec::new(),
                integration_id: None,
                device_id: None,
                preset_id: None,
                preferred_slicer: None,
                nozzle_um: None,
                unread: Unread::default(),
            };
            let values = PrinterPatch {
                name: Some(new.name),
                model: Some(new.model),
                bed_width_mm: Some(new.bed_width_mm),
                bed_depth_mm: Some(new.bed_depth_mm),
                bed_height_mm: Some(new.bed_height_mm),
                margin_mm: Some(new.margin_mm),
                max_filament_slots: Some(new.max_filament_slots),
                integration_id: Some(new.integration_id),
                nozzle_um: None,
            };
            apply(tx, installation, &mut row, values)?;
            if printers.len() >= MAX_PRINTERS {
                return Err(PrinterSetupError::LimitReached);
            }
            printers.push(row.clone());
            Ok(row)
        })
    }

    /// Changes the fields `patch` sets and answers the stored printer.
    pub fn update_printer(
        &self,
        credential: Credential,
        id: String,
        patch: PrinterPatch,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<Printer, PrinterSetupError> {
        let caller = (credential, cancelled, wait);
        let name = "printer_setup.update_printer";
        self.change_printers(name, caller, move |tx, installation, printers| {
            let row = printers.iter_mut().find(|printer| printer.id == id);
            let row = row.ok_or(PrinterSetupError::NotFound)?;
            apply(tx, installation, row, patch)?;
            Ok(row.clone())
        })
    }

    /// Replaces the printer's loaded filament with `slots` and answers the
    /// stored printer. A slot `slots` leaves out is stored empty.
    pub fn set_loaded_filaments(
        &self,
        credential: Credential,
        id: String,
        slots: Vec<LoadedFilament>,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<Printer, PrinterSetupError> {
        let caller = (credential, cancelled, wait);
        let name = "printer_setup.set_loaded_filaments";
        self.change_printers(name, caller, move |_, _, printers| {
            let row = printers.iter_mut().find(|printer| printer.id == id);
            let row = row.ok_or(PrinterSetupError::NotFound)?;
            row.loaded_filaments = loaded_slots(row.max_filament_slots, slots)?;
            Ok(row.clone())
        })
    }

    /// Removes the printer with `id` and answers it. Its integration stays.
    pub fn delete_printer(
        &self,
        credential: Credential,
        id: String,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<Printer, PrinterSetupError> {
        let caller = (credential, cancelled, wait);
        let name = "printer_setup.delete_printer";
        self.change_printers(name, caller, move |_, _, printers| {
            let index = printers.iter().position(|printer| printer.id == id);
            Ok(printers.remove(index.ok_or(PrinterSetupError::NotFound)?))
        })
    }

    /// The stored printer with `id`.
    pub fn read_printer(
        &self,
        credential: Credential,
        id: &str,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<Printer, PrinterSetupError> {
        let name = "printer_setup.read_printer";
        self.readers.read(name, cancelled, wait, |tx| {
            let installation = authorize(tx, &credential, self.policy)?;
            let printers = load(tx, &installation)?;
            let found = printers.into_iter().find(|printer| printer.id == id);
            found.ok_or(PrinterSetupError::NotFound)
        })?
    }
}
