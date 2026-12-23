//! Reflow (GRE-1015): plan moves of queued items off printers that are busy
//! or offline onto idle printers with the same profile, then apply a plan.
//! Preview writes only its plan, under [`PREVIEWS_KEY`]; the queue and its
//! version stay as they were. Apply plans again from the facts the route
//! read for it and moves every planned item only when that plan is the
//! previewed one, in the queue's one writer transaction, with one undo.
//! Neither dispatches or contacts a printer: printer states and spool
//! weights come from the route, which reads them from the status watchers
//! and Spoolman.

use super::{
    Reply,
    moves::{self, NOT_FOUND_CODE, profile},
    undo::{self, load, store},
};
use crate::{
    printer_setup::printers::{self, LoadedFilament, Printer},
    read_model::{
        Credential,
        spools::{LiveSpool, spool_ref},
        stock::{spoolman_filament, spoolman_ref},
    },
    send_queue::version,
};
use anyhow::{Result, anyhow};
use rusqlite::Transaction;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    sync::atomic::AtomicBool,
    time::Duration,
};

/// The tenant's latest reflow previews, newest last, as JSON.
pub const PREVIEWS_KEY: &str = "printer.queue_reflow_previews";
pub const QUEUE_CHANGED: &str = "queue_changed";
const KEPT: usize = 10;

/// What the status watchers last saw of a printer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Availability {
    Idle,
    Busy,
    /// No status: not linked, not watched, or not answering.
    Offline,
}

/// What the route read for a preview or an apply: each printer's state, and
/// the spools Spoolman listed. A missing entry is unknown.
#[derive(Debug, Default)]
pub struct Facts {
    pub printers: HashMap<String, Availability>,
    pub spools: HashMap<String, LiveSpool>,
}

/// Why a queued item has no printer to move to, in the order each printer
/// is checked. An item's code is the latest check any printer reached; its
/// text counts the printers each check stopped.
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
    fn phrase(self) -> &'static str {
        match self {
            Self::ProfileMismatch => "with another profile",
            Self::NozzleMismatch => "with another nozzle size",
            Self::PrinterOffline => "offline",
            Self::PrinterBusy => "busy",
            Self::WrongFilament => "without its filament loaded",
            Self::SpoolTooLight => "with too little of its filament left",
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
    /// The stored printers the plan was made from, as [`fleet`] digests them.
    printers: String,
    moves: Vec<ReflowMove>,
}

pub(super) struct Queued {
    pub(super) id: String,
    pub(super) printer_id: String,
    pub(super) filename: String,
    pub(super) build_id: Option<i64>,
    pub(super) color: Option<String>,
    pub(super) grams: Option<f64>,
    /// `sending`, so it stays where it is and still uses its spool.
    pub(super) sending: bool,
}

fn state(facts: &Facts, printer: &str) -> Availability {
    facts
        .printers
        .get(printer)
        .copied()
        .unwrap_or(Availability::Offline)
}

/// The key `live_spools` lists a slot's spool under. A slot may store its
/// number another way, such as `07`.
fn spool_key(id: &str) -> String {
    spoolman_ref(id, ":spool:").map_or_else(|| id.to_owned(), |(host, n)| spool_ref(host, n))
}

/// Whether `slot` holds the filament `color`. A Spoolman filament is checked
/// against the one Spoolman says its spool is, when it listed the spool; the
/// slot's own filament may be missing or out of date.
fn holds(slot: &LoadedFilament, color: &str, spools: &HashMap<String, LiveSpool>) -> bool {
    let live = slot.spool_id.as_deref().map(spool_key);
    let live = live.and_then(|key| spools.get(&key));
    let stored = slot.filament_color_id.as_deref();
    let Some(wanted) = spoolman_filament(color) else {
        return stored == Some(color);
    };
    let loaded = live.map(|spool| spool.filament_id.as_str()).or(stored);
    loaded.and_then(spoolman_filament) == Some(wanted)
}

/// Weights are added and compared in whole micrograms, so 30.4 g holds
/// 10.1 g and 20.3 g exactly. A weight past `u64` becomes `u64::MAX`, which
/// no weighed spool holds: [`plan`] caps each spool below it.
fn micrograms(grams: f64) -> u64 {
    (grams * 1e6).round() as u64
}

/// What an item keeps of each spool, by spool key.
#[derive(Default)]
struct Hold {
    spent: Vec<(String, u64)>,
    /// The item stays, and its spools hold less than it needs.
    short: bool,
}

/// A plan in progress. `left` is each known spool's weight after every
/// hold, so a spool two slots name is spent once.
struct Planner<'a> {
    fleet: &'a [Printer],
    facts: &'a Facts,
    left: HashMap<String, u64>,
    load: HashMap<String, usize>,
}

impl<'a> Planner<'a> {
    fn source(&self, item: &Queued) -> Option<&'a Printer> {
        self.fleet.iter().find(|p| p.id == item.printer_id)
    }

    fn take(&mut self, key: &str, weight: u64) -> (String, u64) {
        if let Some(left) = self.left.get_mut(key) {
            *left -= weight;
        }
        (key.to_owned(), weight)
    }

    fn release(&mut self, hold: &Hold) {
        for (key, weight) in &hold.spent {
            *self.left.entry(key.clone()).or_default() += weight;
        }
    }

    /// Takes `item`'s weight from one spool of its filament on `printer` and
    /// says what was checked.
    fn reserve(
        &mut self,
        printer: &Printer,
        item: &Queued,
    ) -> Result<(Hold, &'static str), SkipCode> {
        let Some(color) = &item.color else {
            let unchecked = "no single filament is recorded for the file, so its filament and weight were not checked";
            return Ok((Hold::default(), unchecked));
        };
        let spools = self.spools(printer, color);
        if spools.is_empty() {
            return Err(SkipCode::WrongFilament);
        }
        let Some(needed) = item.grams.map(micrograms) else {
            let checked = "its filament is loaded; the file's weight is not known";
            return Ok((Hold::default(), checked));
        };
        let enough = spools
            .iter()
            .flatten()
            .find(|key| self.left[*key] >= needed);
        if let Some(key) = enough {
            let spent = vec![self.take(key, needed)];
            let hold = Hold {
                spent,
                short: false,
            };
            return Ok((hold, "its filament is loaded with enough left"));
        }
        if spools.contains(&None) {
            let checked = "its filament is loaded; the spool's weight is not known";
            return Ok((Hold::default(), checked));
        }
        Err(SkipCode::SpoolTooLight)
    }

    /// The spool in each slot of `printer` that holds `color`; `None` for a
    /// spool of unknown weight.
    fn spools(&self, printer: &Printer, color: &str) -> Vec<Option<String>> {
        let known = |slot: &LoadedFilament| {
            let key = slot.spool_id.as_deref().map(spool_key);
            key.filter(|key| self.left.contains_key(key))
        };
        let slots = printer.loaded_filaments.iter();
        slots
            .filter(|slot| holds(slot, color, &self.facts.spools))
            .map(known)
            .collect()
    }

    /// What `item` keeps while it stays: its weight from one spool, or all
    /// that is left of its spools when none has enough.
    fn stay(&mut self, item: &Queued) -> Hold {
        let weight = item.grams.map(micrograms);
        let (Some(printer), Some(color), Some(needed)) = (self.source(item), &item.color, weight)
        else {
            return Hold::default();
        };
        let spools: Vec<String> = self.spools(printer, color).into_iter().flatten().collect();
        if let Some(key) = spools.iter().find(|key| self.left[*key] >= needed) {
            let spent = vec![self.take(key, needed)];
            return Hold {
                spent,
                short: false,
            };
        }
        let rest = |key: &String| self.take(key, self.left[key]);
        Hold {
            short: !spools.is_empty(),
            spent: spools.iter().map(rest).collect(),
        }
    }

    fn fits(
        &mut self,
        item: &Queued,
        from: &Printer,
        to: &Printer,
    ) -> Result<(Hold, String), SkipCode> {
        if profile(from) != profile(to) {
            return Err(SkipCode::ProfileMismatch);
        }
        let same = match (from.nozzle_um, to.nozzle_um) {
            (Some(sliced), Some(fitted)) if sliced != fitted => {
                return Err(SkipCode::NozzleMismatch);
            }
            (Some(_), Some(_)) => "profile and nozzle size",
            _ => "profile (a nozzle size is not recorded)",
        };
        match state(self.facts, &to.id) {
            Availability::Offline => return Err(SkipCode::PrinterOffline),
            Availability::Busy => return Err(SkipCode::PrinterBusy),
            Availability::Idle => {}
        }
        let (hold, spool) = self.reserve(to, item)?;
        let verified = format!("{} is idle with the same {same}; {spool}", to.name);
        Ok((hold, verified))
    }

    /// Finds `item` a printer, fewest items first. Changes nothing when no
    /// printer can take it.
    fn place(&mut self, item: &Queued) -> Result<(Hold, ReflowMove), ReflowSkip> {
        let others = self.fleet.iter().filter(|p| p.id != item.printer_id);
        let mut candidates: Vec<&Printer> = others.collect();
        candidates.sort_by_key(|p| (self.load.get(&p.id).copied().unwrap_or(0), &p.id));
        let mut failed: BTreeMap<SkipCode, usize> = BTreeMap::new();
        let Some(from) = self.source(item) else {
            return Err(skip(item, false, &failed));
        };
        for to in candidates {
            match self.fits(item, from, to) {
                Ok((hold, verified)) => {
                    *self.load.entry(to.id.clone()).or_default() += 1;
                    return Ok((hold, self.planned(item, from, to, &verified)));
                }
                Err(code) => *failed.entry(code).or_default() += 1,
            }
        }
        Err(skip(item, true, &failed))
    }

    fn planned(&self, item: &Queued, from: &Printer, to: &Printer, verified: &str) -> ReflowMove {
        let why = match state(self.facts, &item.printer_id) {
            Availability::Busy => "busy",
            _ => "offline",
        };
        ReflowMove {
            item_id: item.id.clone(),
            build_id: item.build_id,
            filename: item.filename.clone(),
            from_printer_id: item.printer_id.clone(),
            to_printer_id: to.id.clone(),
            reason: format!("{} is {why}; {verified}", from.name),
        }
    }

    /// Gives the grams item `except` let go to the staying items that are
    /// short of them, in queue order, and answers what those held before.
    fn fill_short(
        &mut self,
        items: &[Queued],
        held: &mut [Hold],
        except: usize,
    ) -> Vec<(usize, Hold)> {
        if held[except].spent.iter().all(|(_, weight)| *weight == 0) {
            return Vec::new();
        }
        let short = |(index, hold): &(usize, &mut Hold)| hold.short && *index != except;
        let before: Vec<(usize, Hold)> = held
            .iter_mut()
            .enumerate()
            .filter(short)
            .map(|(index, hold)| (index, std::mem::take(hold)))
            .collect();
        for (_, hold) in &before {
            self.release(hold);
        }
        for (index, _) in &before {
            held[*index] = self.stay(&items[*index]);
        }
        before
    }

    /// Undoes a [`Self::fill_short`].
    fn unfill(&mut self, held: &mut [Hold], before: Vec<(usize, Hold)>) {
        for (index, _) in &before {
            self.release(&held[*index]);
        }
        for (index, hold) in before {
            self.retake(&hold);
            held[index] = hold;
        }
    }

    fn retake(&mut self, hold: &Hold) {
        for (key, weight) in &hold.spent {
            self.take(key, *weight);
        }
    }
}

/// The moves, and the items no printer can take. Every item holds its weight
/// where it is until it moves, and what it lets go fills the items short of
/// it before the item may take any back. So a spool an item moves onto has
/// enough for every item on it. A move can free grams, so the passes repeat
/// until one moves nothing. An item keeps the spool it holds, so where one
/// printer has a filament in several slots, planning again after an apply can
/// find a move this plan did not.
pub(super) fn plan(
    fleet: &[Printer],
    items: &[Queued],
    facts: &Facts,
) -> (Vec<ReflowMove>, Vec<ReflowSkip>) {
    let weighed = |(key, spool): (&String, &LiveSpool)| {
        let left = micrograms(spool.remaining_grams?).min(u64::MAX - 1);
        Some((key.clone(), left))
    };
    let mut planner = Planner {
        fleet,
        facts,
        left: facts.spools.iter().filter_map(weighed).collect(),
        load: HashMap::new(),
    };
    for item in items {
        *planner.load.entry(item.printer_id.clone()).or_default() += 1;
    }
    let mut held: Vec<Hold> = items.iter().map(|item| planner.stay(item)).collect();
    let mut moves = BTreeMap::new();
    loop {
        let (before, mut skipped) = (moves.len(), Vec::new());
        for (index, item) in items.iter().enumerate() {
            let idle = state(facts, &item.printer_id) == Availability::Idle;
            let settled = item.sending || (idle && planner.source(item).is_some());
            if settled || moves.contains_key(&index) {
                continue;
            }
            planner.release(&held[index]);
            let filled = planner.fill_short(items, &mut held, index);
            match planner.place(item) {
                Ok((hold, planned)) => {
                    held[index] = hold;
                    moves.insert(index, planned);
                }
                Err(skip) => {
                    planner.unfill(&mut held, filled);
                    planner.retake(&held[index]);
                    skipped.push(skip);
                }
            }
        }
        if moves.len() == before {
            return (moves.into_values().collect(), skipped);
        }
    }
}

/// Why `item` stays, from how many printers each check stopped.
fn skip(item: &Queued, configured: bool, failed: &BTreeMap<SkipCode, usize>) -> ReflowSkip {
    let reason = if !configured {
        "Its printer is no longer configured, so its profile is not known".into()
    } else if failed.is_empty() {
        "No other printer is configured".into()
    } else {
        let counts: Vec<_> = failed
            .iter()
            .map(|(code, count)| format!("{count} {}", code.phrase()))
            .collect();
        format!("No printer can take this file: {}", counts.join(", "))
    };
    let last = failed.keys().next_back().copied();
    ReflowSkip {
        item_id: item.id.clone(),
        build_id: item.build_id,
        filename: item.filename.clone(),
        reason_code: last.unwrap_or(SkipCode::ProfileMismatch),
        reason,
    }
}

/// The stored printers, and the SHA-256 of their setting as stored.
fn fleet(tx: &Transaction<'_>, tenant: &str) -> Result<(Vec<Printer>, String)> {
    let value = match crate::snapshot(tx, tenant, crate::FLEET_SETTING)? {
        crate::SettingSnapshot::Missing => return Ok((Vec::new(), String::new())),
        crate::SettingSnapshot::Stored { value } => value,
    };
    let fleet = printers::parse(&value).map_err(|_| anyhow!("Stored printers are invalid"))?;
    Ok((fleet, hex::encode(Sha256::digest(value))))
}

impl super::SendQueueClient {
    /// The ids of the caller's configured printers, whose states the route
    /// reads for [`Facts`]. Runs on the reader pool.
    pub fn reflow_printers(
        &self,
        credential: Credential,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<Vec<String>> {
        let name = "send_queue.reflow_printers";
        self.readers.read(name, cancelled, wait, |tx| {
            let installation = crate::write::authorize(tx, &credential, self.policy)?;
            let (fleet, _) = fleet(tx, installation.id())?;
            Ok(fleet.into_iter().map(|printer| printer.id).collect())
        })?
    }
}

fn items(tx: &Transaction<'_>, tenant: &str) -> Result<Vec<Queued>> {
    let items = tx
        .prepare("SELECT id,printer_id,filename,profile_id,filament_color_id,estimated_grams,state='sending' FROM printer_send_queue WHERE tenant_id=?1 AND state IN ('queued','sending') ORDER BY position")?
        .query_map([tenant], |row| {
            Ok(Queued {
                id: row.get(0)?,
                printer_id: row.get(1)?,
                filename: row.get(2)?,
                build_id: row.get(3)?,
                color: row.get(4)?,
                grams: row.get(5)?,
                sending: row.get(6)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(items)
}

pub(super) fn preview(tx: &Transaction<'_>, tenant: &str, facts: &Facts) -> Result<Reply> {
    let version = version(tx, tenant)?;
    let (fleet, printers) = fleet(tx, tenant)?;
    let (moves, skipped) = plan(&fleet, &items(tx, tenant)?, facts);
    let preview_id = crate::checkoff_progress::links::uuid();
    let mut kept: Vec<Stored> = load(tx, tenant, PREVIEWS_KEY)?;
    kept.push(Stored {
        preview_id: preview_id.clone(),
        version,
        printers,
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

pub(super) fn apply(tx: &Transaction<'_>, tenant: &str, id: &str, facts: &Facts) -> Result<Reply> {
    let mut kept: Vec<Stored> = load(tx, tenant, PREVIEWS_KEY)?;
    let Some(index) = kept.iter().position(|stored| stored.preview_id == id) else {
        return Ok(Reply::Refused {
            status: 404,
            detail: "Reflow preview not found",
            code: Some(NOT_FOUND_CODE),
        });
    };
    let preview = kept.remove(index);
    let (fleet, printers) = fleet(tx, tenant)?;
    let (current, _) = plan(&fleet, &items(tx, tenant)?, facts);
    let same = version(tx, tenant)? == preview.version && printers == preview.printers;
    if !same || current != preview.moves {
        return Ok(Reply::Refused {
            status: 409,
            detail: "The send queue or its printers changed since the preview. Preview the reflow again.",
            code: Some(QUEUE_CHANGED),
        });
    }
    let before = preview
        .moves
        .iter()
        .map(|planned| moves::relocate(tx, tenant, &planned.item_id, &planned.to_printer_id))
        .collect::<Result<Vec<_>>>()?;
    store(tx, tenant, PREVIEWS_KEY, &kept)?;
    let (version, undo_token) = if before.is_empty() {
        (preview.version, None)
    } else {
        undo::changed(tx, tenant, undo::Action::Reflow, before, Vec::new())?
    };
    Ok(Reply::Reflowed(Reflow {
        preview_id: None,
        version,
        moves: preview.moves,
        skipped: Vec::new(),
        undo_token,
    }))
}
