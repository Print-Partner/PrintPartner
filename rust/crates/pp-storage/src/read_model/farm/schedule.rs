//! The Schedule timeline (GRE-2227): per printer, the print on it or the bed
//! to clear, then its queued sends in queue order. It joins the farm read
//! with the facts [`facts`] reads in the same transaction: Build names, Part
//! file names, each queue item's slicer time, grams and shared filament, and
//! each send's slicer time. Nothing is guessed: a time, start, end or weight
//! that was never recorded is `null`, and an end time is computed only from
//! a recorded start plus a recorded time, or the host's own time left.

use super::{
    CheckoffResult, CheckoffResultState, Farm, GramsBasis, LoadedFilament, Observation,
    PrinterIntegration, QueuedSend, SendState, instant, iso_time,
};
use crate::{
    printer_display_state::{BedClearState, PrinterExecutionState, PrinterStateView},
    read_model::views::{js_trim, part_catalog_color},
};
use anyhow::Result;
use rusqlite::{OptionalExtension, Transaction, params};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

/// The largest whole number a JSON reader holds exactly (`2^53 - 1`).
const MAX_SAFE: u64 = 9_007_199_254_740_991;

/// `GET /api/v2/schedule` body.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct ScheduleView {
    /// When the read was made, RFC 3339.
    pub generated_at: String,
    /// The configured printers, in stored order.
    pub printers: Vec<SchedulePrinter>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct SchedulePrinter {
    pub printer_id: String,
    pub printer_name: String,
    pub state: PrinterStateView,
    pub loaded_filaments: Vec<LoadedFilament>,
    /// `bed_to_clear` or `active` first, then `queued` in queue order.
    pub blocks: Vec<ScheduleBlock>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub enum ScheduleBlockKind {
    /// The print the host reports printing or paused.
    Active,
    /// A send waiting in the queue, or uploading.
    Queued,
    /// A finished print whose bed has not been confirmed clear.
    BedToClear,
}

/// One bar on a printer's timeline. Every field is present; an unrecorded
/// value is `null`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct ScheduleBlock {
    /// The Checkoff result or queue item ID; `active:{printer}` or
    /// `bed:{printer}` when no result names the print.
    pub id: String,
    pub kind: ScheduleBlockKind,
    /// The block's place on its printer's timeline, from 0.
    pub ordinal: u32,
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<i64>")
    )]
    pub profile_id: Option<i64>,
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<String>")
    )]
    pub build_name: Option<String>,
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<String>")
    )]
    pub filename: Option<String>,
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<u8>")
    )]
    pub progress_percent: Option<u8>,
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<String>")
    )]
    pub started_at: Option<String>,
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<String>")
    )]
    pub estimated_end_at: Option<String>,
    /// The slicer's print time in whole seconds.
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<u64>")
    )]
    pub estimated_duration_seconds: Option<u64>,
    /// Whole grams, rounded to the nearest gram.
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<u64>")
    )]
    pub grams: Option<u64>,
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<GramsBasis>")
    )]
    pub grams_basis: Option<GramsBasis>,
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<String>")
    )]
    pub filament_color_id: Option<String>,
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<String>")
    )]
    pub filament_label: Option<String>,
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<String>")
    )]
    pub color_hex: Option<String>,
    /// The Checkoff units the block prints, by Part ID.
    pub parts: Vec<SchedulePart>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct SchedulePart {
    pub part_id: i64,
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<String>")
    )]
    pub filename: Option<String>,
    pub unit_indices: Vec<u32>,
}

/// A queue item's recorded estimate and units.
#[derive(Debug, Clone, Default, PartialEq)]
struct QueueFacts {
    seconds: Option<u64>,
    grams: Option<f64>,
    filament: Option<String>,
    units: Vec<(i64, u32)>,
}

/// What the timeline reads beyond the farm read.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct ScheduleFacts {
    builds: HashMap<i64, String>,
    /// Each queued Part's file name and trimmed custom hex, when not empty.
    parts: HashMap<i64, (Option<String>, Option<String>)>,
    queue: HashMap<String, QueueFacts>,
    link_seconds: HashMap<String, u64>,
}

/// Reads the facts for `farm` and its raw `queue` items and Checkoff `links`
/// in the read's own transaction.
pub(super) fn facts(
    tx: &Transaction<'_>,
    tenant: &str,
    farm: &Farm,
    queue: &[Value],
    links: &[Value],
) -> Result<ScheduleFacts> {
    let mut facts = ScheduleFacts::default();
    // A send's time rides on its link, so a Cura or 0-unit send with no
    // `print_link_grams` row keeps it.
    for link in links {
        let seconds = link["estimated_duration_seconds"].as_u64();
        if let (Some(id), Some(seconds)) = (link["id"].as_str(), seconds)
            && (1..=MAX_SAFE).contains(&seconds)
        {
            facts.link_seconds.insert(id.to_owned(), seconds);
        }
    }
    for item in queue {
        let Some(id) = item["id"].as_str() else {
            continue;
        };
        let units = item["checkoff_units"].as_array().into_iter().flatten();
        let units = units.filter_map(|unit| {
            let index = u32::try_from(unit["unit_index"].as_u64()?).ok()?;
            Some((unit["part_id"].as_i64()?, index))
        });
        let text = item["filament_color_id"].as_str().map(js_trim);
        facts.queue.insert(
            id.to_owned(),
            QueueFacts {
                seconds: item["estimated_duration_seconds"]
                    .as_u64()
                    .filter(|seconds| (1..=MAX_SAFE).contains(seconds)),
                grams: item["estimated_grams"]
                    .as_f64()
                    .filter(|g| g.is_finite() && *g > 0.0),
                filament: text.filter(|id| !id.is_empty()).map(str::to_owned),
                units: units.collect(),
            },
        );
    }
    let mut build = tx.prepare("SELECT name FROM build_profiles WHERE tenant_id=?1 AND id=?2")?;
    let profiles = farm.results.iter().map(|result| result.profile_id);
    for id in profiles.chain(farm.queue.iter().filter_map(|item| item.profile_id)) {
        if !facts.builds.contains_key(&id)
            && let Some(name) = build
                .query_row(params![tenant, id], |row| row.get::<_, String>(0))
                .optional()?
        {
            facts.builds.insert(id, name);
        }
    }
    let mut part =
        tx.prepare("SELECT filename, filament_custom_hex FROM parts WHERE tenant_id=?1 AND id=?2")?;
    let queued_parts: Vec<i64> = facts
        .queue
        .values()
        .flat_map(|q| q.units.iter().map(|u| u.0))
        .collect();
    for id in queued_parts {
        let text = |text: Option<String>| text.filter(|t| !js_trim(t).is_empty());
        if !facts.parts.contains_key(&id)
            && let Some(row) = part
                .query_row(params![tenant, id], |row| {
                    let name: Option<String> = row.get(0)?;
                    let hex: Option<String> = row.get(1)?;
                    Ok((text(name), text(hex).map(|hex| js_trim(&hex).to_owned())))
                })
                .optional()?
        {
            facts.parts.insert(id, row);
        }
    }
    let mut seconds = tx.prepare(
        "SELECT estimated_duration_seconds FROM print_link_grams WHERE tenant_id=?1 AND link_id=?2",
    )?;
    for result in &farm.results {
        let found: Option<Option<i64>> = seconds
            .query_row(params![tenant, result.id], |row| row.get(0))
            .optional()?;
        let found = found.flatten().and_then(|s| u64::try_from(s).ok());
        if let Some(found) = found.filter(|s| (1..=MAX_SAFE).contains(s)) {
            facts.link_seconds.insert(result.id.clone(), found);
        }
    }
    Ok(facts)
}

impl Farm {
    /// The timeline of each configured printer, with `observe` answering for
    /// its integration as in [`Farm::printers`]. Without [`facts`] (a plain
    /// farm read) every Build name, Part name and estimate reads `null`.
    pub fn schedule(
        &self,
        observe: impl Fn(&PrinterIntegration) -> Observation,
        generated_at: String,
    ) -> ScheduleView {
        let empty = ScheduleFacts::default();
        let facts = self.schedule.as_ref().unwrap_or(&empty);
        let printers = self.printers(observe).printers.into_iter().map(|printer| {
            let mut blocks = Vec::new();
            let running = matches!(
                printer.state.execution(),
                PrinterExecutionState::Printing | PrinterExecutionState::Paused
            );
            if running || printer.active_filename.is_some() {
                let result = printer.result_id.as_ref().and_then(|id| self.result(id));
                let mut block = match result {
                    Some(result) => from_result(result, ScheduleBlockKind::Active, facts),
                    None => bare(format!("active:{}", printer.id), ScheduleBlockKind::Active),
                };
                block.filename = printer.active_filename.clone().or(block.filename);
                block.progress_percent = printer.progress_percent;
                block.started_at = printer.started_at.clone();
                block.estimated_end_at = printer
                    .remaining_seconds
                    .zip(printer.last_heard_at.as_deref())
                    .and_then(|(left, heard)| plus(heard, left))
                    .or_else(|| {
                        let started = block.started_at.as_deref()?;
                        plus(started, block.estimated_duration_seconds?)
                    });
                blocks.push(block);
            } else if printer.state.bed_clear() == BedClearState::NeedsClearing {
                blocks.push(match self.last_finished(&printer.id) {
                    Some(result) => from_result(result, ScheduleBlockKind::BedToClear, facts),
                    None => bare(format!("bed:{}", printer.id), ScheduleBlockKind::BedToClear),
                });
            }
            let queued = self.queue.iter().filter(|item| {
                item.printer_id == printer.id
                    && matches!(item.state, SendState::Queued | SendState::Sending)
            });
            blocks.extend(queued.map(|item| from_queue(item, facts)));
            for (ordinal, block) in blocks.iter_mut().enumerate() {
                block.ordinal = u32::try_from(ordinal).unwrap_or(u32::MAX);
            }
            SchedulePrinter {
                printer_id: printer.id,
                printer_name: printer.name,
                state: printer.state,
                loaded_filaments: printer.loaded_filaments,
                blocks,
            }
        });
        ScheduleView {
            generated_at,
            printers: printers.collect(),
        }
    }

    fn result(&self, id: &str) -> Option<&CheckoffResult> {
        self.results.iter().find(|result| result.id == id)
    }

    /// The printer's newest finished result that is not yet verified.
    fn last_finished(&self, printer: &str) -> Option<&CheckoffResult> {
        self.results
            .iter()
            .filter(|result| {
                result.printer_id == printer
                    && matches!(
                        result.state,
                        CheckoffResultState::AwaitingVerify | CheckoffResultState::HostFailed
                    )
            })
            .max_by_key(|result| {
                instant(result.completed_at.as_deref())
                    .or_else(|| instant(Some(&result.created_at)))
            })
    }
}

fn bare(id: String, kind: ScheduleBlockKind) -> ScheduleBlock {
    ScheduleBlock {
        id,
        kind,
        ordinal: 0,
        profile_id: None,
        build_name: None,
        filename: None,
        progress_percent: None,
        started_at: None,
        estimated_end_at: None,
        estimated_duration_seconds: None,
        grams: None,
        grams_basis: None,
        filament_color_id: None,
        filament_label: None,
        color_hex: None,
        parts: Vec::new(),
    }
}

fn from_result(
    result: &CheckoffResult,
    kind: ScheduleBlockKind,
    facts: &ScheduleFacts,
) -> ScheduleBlock {
    let mut parts: BTreeMap<i64, SchedulePart> = BTreeMap::new();
    for unit in &result.units {
        let part = parts.entry(unit.part_id).or_insert_with(|| SchedulePart {
            part_id: unit.part_id,
            filename: unit.part_filename.clone(),
            unit_indices: Vec::new(),
        });
        part.unit_indices.push(unit.unit_index);
    }
    ScheduleBlock {
        profile_id: Some(result.profile_id),
        build_name: facts.builds.get(&result.profile_id).cloned(),
        filename: Some(result.filename.clone()),
        started_at: result.started_at.clone(),
        estimated_duration_seconds: facts.link_seconds.get(&result.id).copied(),
        grams: result.grams.filter(|grams| *grams <= MAX_SAFE),
        grams_basis: result
            .grams_basis
            .filter(|_| result.grams <= Some(MAX_SAFE)),
        filament_color_id: result.filament_color_id.clone(),
        filament_label: result.filament_label.clone(),
        color_hex: result.color_hex.clone(),
        parts: sorted(parts),
        ..bare(result.id.clone(), kind)
    }
}

fn from_queue(item: &QueuedSend, facts: &ScheduleFacts) -> ScheduleBlock {
    let recorded = facts.queue.get(&item.id).cloned().unwrap_or_default();
    let mut parts: BTreeMap<i64, SchedulePart> = BTreeMap::new();
    for (part_id, index) in recorded.units {
        let part = parts.entry(part_id).or_insert_with(|| SchedulePart {
            part_id,
            filename: facts.parts.get(&part_id).and_then(|row| row.0.clone()),
            unit_indices: Vec::new(),
        });
        part.unit_indices.push(index);
    }
    let catalog = part_catalog_color(recorded.filament.as_deref());
    // As on a Checkoff result: a non-catalog filament keeps its Parts' shared custom hex.
    let mut hexes = parts
        .keys()
        .map(|id| facts.parts.get(id).and_then(|row| row.1.clone()));
    let custom = hexes.next().flatten().filter(|first| {
        recorded.filament.is_some() && hexes.all(|hex| hex.as_ref() == Some(first))
    });
    let grams = recorded
        .grams
        .map(|grams| (grams + 0.5).floor())
        .filter(|grams| *grams <= MAX_SAFE as f64)
        .map(|grams| grams as u64);
    ScheduleBlock {
        profile_id: item.profile_id,
        build_name: item
            .profile_id
            .and_then(|id| facts.builds.get(&id).cloned()),
        filename: Some(item.filename.clone()),
        estimated_duration_seconds: recorded.seconds,
        grams,
        grams_basis: grams.map(|_| GramsBasis::Estimated),
        filament_label: catalog.as_ref().map(|color| color.label()),
        color_hex: catalog.map(|color| color.hex.clone()).or(custom),
        filament_color_id: recorded.filament,
        parts: sorted(parts),
        ..bare(item.id.clone(), ScheduleBlockKind::Queued)
    }
}

fn sorted(parts: BTreeMap<i64, SchedulePart>) -> Vec<SchedulePart> {
    parts
        .into_values()
        .map(|mut part| {
            part.unit_indices.sort_unstable();
            part.unit_indices.dedup();
            part
        })
        .collect()
}

/// `at` plus `seconds`, as Node's `toISOString` writes it.
fn plus(at: &str, seconds: u64) -> Option<String> {
    let at =
        time::OffsetDateTime::parse(at, &time::format_description::well_known::Rfc3339).ok()?;
    let end = at.checked_add(time::Duration::seconds(i64::try_from(seconds).ok()?))?;
    Some(iso_time(end.into()))
}

#[cfg(test)]
mod tests;
