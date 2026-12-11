//! Reflow (GRE-1015): plan moves of queued items off printers that are busy
//! or offline onto idle printers with the same profile, then apply a plan.
//! Preview writes only its plan, under [`PREVIEWS_KEY`]; the queue and its
//! version stay as they were. Apply moves every planned item or none, in
//! the queue's one writer transaction, and records one undo. Neither
//! dispatches or contacts a printer: printer states and spool weights come
//! from the route, which reads them from the status watchers and Spoolman.

use super::{
    Reply, Request,
    moves::{self, NOT_FOUND_CODE, profile},
    undo::{self, load, store},
};
use crate::{
    printer_setup::printers::{self, Printer},
    read_model::farm::iso_time,
    send_queue::version,
};
use anyhow::{Result, anyhow};
use rusqlite::{Transaction, params};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, time::SystemTime};

/// The tenant's latest reflow previews, newest last, as JSON.
pub const PREVIEWS_KEY: &str = "printer.queue_reflow_previews";
pub const QUEUE_CHANGED: &str = "queue_changed";
/// Previews kept per tenant; an older one is `not_found`.
const KEPT: usize = 10;

/// What the status watchers last saw of a printer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Availability {
    Idle,
    Busy,
    /// No status: not linked, not watched, or not answering.
    Offline,
}

/// What the route read for a preview: each printer's state, and Spoolman's
/// remaining grams for the spools it knows. A missing entry is unknown.
#[derive(Debug, Default)]
pub struct Facts {
    pub printers: HashMap<String, Availability>,
    pub spool_grams: HashMap<String, f64>,
}

/// Why a queued item has no printer to move to, in the order each printer
/// is checked. The reason an item gets is the latest check any printer
/// reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SkipCode {
    ProfileMismatch,
    NozzleMismatch,
    PrinterOffline,
    PrinterBusy,
    WrongFilament,
    SpoolTooLight,
}

impl SkipCode {
    fn text(self) -> &'static str {
        match self {
            Self::ProfileMismatch => "No other printer has the profile this file was sliced for",
            Self::NozzleMismatch => "The printers with this profile have another nozzle size",
            Self::PrinterOffline => "Every printer that fits this file is offline",
            Self::PrinterBusy => "Every printer that fits this file is busy",
            Self::WrongFilament => "No printer that fits this file has its filament loaded",
            Self::SpoolTooLight => "Every loaded spool of its filament has too little left",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct ReflowMove {
    pub item_id: String,
    /// The item's Build (`profile_id`); queue items record no Plate.
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<i64>")
    )]
    pub build_id: Option<i64>,
    pub filename: String,
    pub from_printer_id: String,
    pub to_printer_id: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct ReflowSkip {
    pub item_id: String,
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<i64>")
    )]
    pub build_id: Option<i64>,
    pub filename: String,
    pub reason_code: SkipCode,
    pub reason: String,
}

/// A preview (with its id and skips) or an applied plan (with its undo
/// token, when it moved anything).
#[derive(Debug, PartialEq)]
pub struct Reflow {
    pub preview_id: Option<String>,
    pub version: u64,
    pub moves: Vec<ReflowMove>,
    pub skipped: Vec<ReflowSkip>,
    pub undo_token: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Stored {
    preview_id: String,
    version: u64,
    moves: Vec<ReflowMove>,
}

/// A `queued` item as the planner reads it.
pub(super) struct Queued {
    pub(super) id: String,
    pub(super) printer_id: String,
    pub(super) filename: String,
    pub(super) build_id: Option<i64>,
    pub(super) color: Option<String>,
    pub(super) grams: Option<f64>,
}

fn state(facts: &Facts, printer: &str) -> Availability {
    facts
        .printers
        .get(printer)
        .copied()
        .unwrap_or(Availability::Offline)
}

/// Whether a file sliced for `from` prints on `to`: the same profile, and
/// the same nozzle when both printers store one.
fn compatible(from: &Printer, to: &Printer) -> Result<(), SkipCode> {
    if profile(from) != profile(to) {
        return Err(SkipCode::ProfileMismatch);
    }
    match (from.nozzle_mm(), to.nozzle_mm()) {
        (Some(sliced), Some(target)) if (sliced - target).abs() > 1e-6 => {
            Err(SkipCode::NozzleMismatch)
        }
        _ => Ok(()),
    }
}

/// Whether `item` from `from` may go to `to`, or the first check it fails.
fn fits(
    item: &Queued,
    from: Option<&Printer>,
    to: &Printer,
    facts: &Facts,
) -> Result<(), SkipCode> {
    compatible(from.ok_or(SkipCode::ProfileMismatch)?, to)?;
    match state(facts, &to.id) {
        Availability::Offline => return Err(SkipCode::PrinterOffline),
        Availability::Busy => return Err(SkipCode::PrinterBusy),
        Availability::Idle => {}
    }
    let Some(color) = &item.color else {
        return Ok(());
    };
    let slots: Vec<_> = to
        .loaded_filaments
        .iter()
        .filter(|slot| slot.filament_color_id.as_ref() == Some(color))
        .collect();
    if slots.is_empty() {
        return Err(SkipCode::WrongFilament);
    }
    // Too light only when Spoolman reported every such spool short; an
    // unknown weight is never guessed.
    let short = |slot: &&printers::LoadedFilament| {
        let left = slot
            .spool_id
            .as_ref()
            .and_then(|id| facts.spool_grams.get(id));
        matches!((left, item.grams), (Some(left), Some(needed)) if *left < needed)
    };
    if slots.iter().all(short) {
        return Err(SkipCode::SpoolTooLight);
    }
    Ok(())
}

/// The plan for `items` in queue order. An item on an idle printer stays.
/// Each other item goes to the printer that fits it with the fewest queued
/// items so far, ties by printer id, so the same inputs give the same plan.
pub(super) fn plan(
    fleet: &[Printer],
    items: &[Queued],
    facts: &Facts,
) -> (Vec<ReflowMove>, Vec<ReflowSkip>) {
    let printers: HashMap<&str, &Printer> = fleet.iter().map(|p| (p.id.as_str(), p)).collect();
    let mut load: HashMap<&str, usize> = HashMap::new();
    for item in items {
        *load.entry(item.printer_id.as_str()).or_default() += 1;
    }
    let (mut planned, mut skipped) = (Vec::new(), Vec::new());
    for item in items {
        let from = printers.get(item.printer_id.as_str()).copied();
        let source = state(facts, &item.printer_id);
        if from.is_some() && source == Availability::Idle {
            continue;
        }
        let mut candidates: Vec<&Printer> =
            fleet.iter().filter(|p| p.id != item.printer_id).collect();
        candidates.sort_by_key(|p| (load.get(p.id.as_str()).copied().unwrap_or(0), p.id.clone()));
        let mut furthest = SkipCode::ProfileMismatch;
        let mut chosen = None;
        for to in candidates {
            match fits(item, from, to, facts) {
                Ok(()) => {
                    chosen = Some(to);
                    break;
                }
                Err(code) => furthest = furthest.max(code),
            }
        }
        let Some(to) = chosen else {
            skipped.push(ReflowSkip {
                item_id: item.id.clone(),
                build_id: item.build_id,
                filename: item.filename.clone(),
                reason_code: furthest,
                reason: furthest.text().into(),
            });
            continue;
        };
        *load.entry(to.id.as_str()).or_default() += 1;
        let why = if source == Availability::Busy {
            "busy"
        } else {
            "offline"
        };
        planned.push(ReflowMove {
            item_id: item.id.clone(),
            build_id: item.build_id,
            filename: item.filename.clone(),
            from_printer_id: item.printer_id.clone(),
            to_printer_id: to.id.clone(),
            reason: format!(
                "{} is {why}; {} is idle with the same profile and filament",
                item.printer_id, to.id
            ),
        });
    }
    (planned, skipped)
}

/// Runs Reflow's fleet read, preview or apply.
pub(super) fn run(tx: &Transaction<'_>, tenant: &str, request: Request) -> Result<Reply> {
    match request {
        Request::ReflowFleet => printer_ids(tx, tenant),
        Request::ReflowPreview { facts } => preview(tx, tenant, &facts),
        Request::ReflowApply { preview_id } => apply(tx, tenant, &preview_id),
        _ => Err(anyhow!("Not a reflow request")),
    }
}

fn fleet(tx: &Transaction<'_>, tenant: &str) -> Result<Vec<Printer>> {
    match crate::snapshot(tx, tenant, crate::FLEET_SETTING)? {
        crate::SettingSnapshot::Missing => Ok(Vec::new()),
        crate::SettingSnapshot::Stored { value } => {
            printers::parse(&value).map_err(|_| anyhow!("Stored printers are invalid"))
        }
    }
}

/// The ids of the tenant's configured printers, whose states the route reads.
fn printer_ids(tx: &Transaction<'_>, tenant: &str) -> Result<Reply> {
    let ids = fleet(tx, tenant)?
        .into_iter()
        .map(|p| p.id.into())
        .collect();
    Ok(Reply::Items(ids))
}

/// Plans and stores a preview. Writes nothing in the queue.
fn preview(tx: &Transaction<'_>, tenant: &str, facts: &Facts) -> Result<Reply> {
    let items = tx
        .prepare("SELECT id,printer_id,filename,profile_id,filament_color_id,estimated_grams FROM printer_send_queue WHERE tenant_id=?1 AND state='queued' ORDER BY position")?
        .query_map([tenant], |row| {
            Ok(Queued {
                id: row.get(0)?,
                printer_id: row.get(1)?,
                filename: row.get(2)?,
                build_id: row.get(3)?,
                color: row.get(4)?,
                grams: row.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let version = version(tx, tenant)?;
    let (moves, skipped) = plan(&fleet(tx, tenant)?, &items, facts);
    let preview_id = crate::checkoff_progress::links::uuid();
    let mut kept: Vec<Stored> = load(tx, tenant, PREVIEWS_KEY)?;
    kept.push(Stored {
        preview_id: preview_id.clone(),
        version,
        moves: moves.clone(),
    });
    let excess = kept.len().saturating_sub(KEPT);
    store(tx, tenant, PREVIEWS_KEY, &kept[excess..])?;
    Ok(Reply::Reflowed(Reflow {
        preview_id: Some(preview_id),
        version,
        moves,
        skipped,
        undo_token: None,
    }))
}

/// Moves every item of preview `id`, or refuses and changes nothing.
fn apply(tx: &Transaction<'_>, tenant: &str, id: &str) -> Result<Reply> {
    let changed = Reply::Refused {
        status: 409,
        detail: "The send queue changed since the preview. Preview the reflow again.",
        code: Some(QUEUE_CHANGED),
    };
    let mut kept: Vec<Stored> = load(tx, tenant, PREVIEWS_KEY)?;
    let Some(index) = kept.iter().position(|stored| stored.preview_id == id) else {
        return Ok(Reply::Refused {
            status: 404,
            detail: "Reflow preview not found",
            code: Some(NOT_FOUND_CODE),
        });
    };
    let preview = kept.remove(index);
    if version(tx, tenant)? != preview.version {
        return Ok(changed);
    }
    let fleet = fleet(tx, tenant)?;
    let printer = |id: &str| fleet.iter().find(|p| p.id == id);
    let now = iso_time(SystemTime::now());
    let mut before = Vec::new();
    for planned in &preview.moves {
        let still = matches!(moves::stored(tx, tenant, &planned.item_id)?,
            Some((state, printer)) if state == "queued" && printer == planned.from_printer_id);
        let fits = match (
            printer(&planned.from_printer_id),
            printer(&planned.to_printer_id),
        ) {
            (Some(from), Some(to)) => compatible(from, to).is_ok(),
            _ => false,
        };
        if !still || !fits {
            return Ok(changed);
        }
        before.push(undo::prior(tx, tenant, &planned.item_id)?);
        tx.execute(
            "UPDATE printer_send_queue SET printer_id=?1,position=?2,host_name=NULL,updated_at=?3 WHERE tenant_id=?4 AND id=?5",
            params![planned.to_printer_id, moves::next_position(tx, tenant)?, now, tenant, planned.item_id],
        )?;
    }
    store(tx, tenant, PREVIEWS_KEY, &kept)?;
    let (version, undo_token) = if before.is_empty() {
        (preview.version, None)
    } else {
        undo::changed(tx, tenant, before, Vec::new())?
    };
    Ok(Reply::Reflowed(Reflow {
        preview_id: None,
        version,
        moves: preview.moves,
        skipped: Vec::new(),
        undo_token,
    }))
}
