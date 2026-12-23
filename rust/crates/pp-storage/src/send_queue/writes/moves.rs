//! Move, Bulk move and Reorder (GRE-1029). Each runs in the queue's one
//! writer transaction, writes only `printer_send_queue` rows, the queue
//! version and its undo record, and never dispatches: nothing here enqueues
//! a job or talks to a printer.
//!
//! A queue item is a file sliced for its printer, so it moves only to a
//! printer with the same profile: the same model (trimmed, any case), bed
//! width, depth and height, and slicer preset. An item whose printer is no
//! longer configured has no known profile and does not move.

use super::{Reply, item, undo};
use crate::{
    printer_setup::printers::{self, Printer},
    read_model::farm::iso_time,
    send_queue::version,
};
use anyhow::{Result, anyhow};
use rusqlite::{OptionalExtension, Transaction, params};
use std::{collections::HashMap, time::SystemTime};

/// Where Reorder puts the item among its printer's `queued` items.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// 0-based index among the printer's `queued` items, the item included.
    Index(u64),
    /// Just before this `queued` item of the same printer.
    Before(String),
    Top,
}

/// Skip and refusal codes.
pub const VERSION_CHANGED: &str = "version_changed";
pub const NOT_QUEUED: &str = "not_queued";
pub const PROFILE_MISMATCH: &str = "profile_mismatch";
pub const PRINTER_UNKNOWN: &str = "printer_unknown";
pub const NOT_FOUND_CODE: &str = "not_found";
pub const INVALID_POSITION: &str = "invalid_position";

pub(super) const STALE: Reply = Reply::Refused {
    status: 409,
    detail: "The send queue changed since you read it. Reread it and try again.",
    code: Some(VERSION_CHANGED),
};

/// What makes a sliced file fit a printer.
type Profile = (String, u32, u32, Option<u32>, Option<String>);

pub(super) fn profile(printer: &Printer) -> Profile {
    (
        printer.model.trim().to_lowercase(),
        printer.bed_width_mm,
        printer.bed_depth_mm,
        printer.bed_height_mm,
        printer.preset_id.clone(),
    )
}

fn stored_printers(tx: &Transaction<'_>, tenant: &str) -> Result<Vec<Printer>> {
    match crate::snapshot(tx, tenant, crate::FLEET_SETTING)? {
        crate::SettingSnapshot::Missing => Ok(Vec::new()),
        crate::SettingSnapshot::Stored { value } => {
            printers::parse(&value).map_err(|_| anyhow!("Stored printers are invalid"))
        }
    }
}

pub(super) fn fleet(tx: &Transaction<'_>, tenant: &str) -> Result<HashMap<String, Profile>> {
    let fleet = stored_printers(tx, tenant)?;
    Ok(fleet.iter().map(|p| (p.id.clone(), profile(p))).collect())
}

/// Each configured printer's name by id.
pub(super) fn printer_names(tx: &Transaction<'_>, tenant: &str) -> Result<HashMap<String, String>> {
    let fleet = stored_printers(tx, tenant)?;
    Ok(fleet.into_iter().map(|p| (p.id, p.name)).collect())
}

/// The item's state and printer.
pub(super) fn stored(
    tx: &Transaction<'_>,
    tenant: &str,
    id: &str,
) -> Result<Option<(String, String)>> {
    Ok(tx
        .query_row(
            "SELECT state,printer_id FROM printer_send_queue WHERE tenant_id=?1 AND id=?2",
            params![tenant, id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

pub(super) fn next_position(tx: &Transaction<'_>, tenant: &str) -> Result<i64> {
    Ok(tx.query_row(
        "SELECT coalesce(max(position),-1)+1 FROM printer_send_queue WHERE tenant_id=?1",
        [tenant],
        |row| row.get(0),
    )?)
}

/// Puts item `id` on `target` after the tenant's last item, with no host
/// name, and answers the row as it was, for Undo. Move and Reflow apply
/// both change a row only here.
pub(super) fn relocate(
    tx: &Transaction<'_>,
    tenant: &str,
    id: &str,
    target: &str,
) -> Result<undo::Prior> {
    let before = undo::prior(tx, tenant, id)?;
    tx.execute(
        "UPDATE printer_send_queue SET printer_id=?1,position=?2,host_name=NULL,updated_at=?3 WHERE tenant_id=?4 AND id=?5",
        params![target, next_position(tx, tenant)?, iso_time(SystemTime::now()), tenant, id],
    )?;
    Ok(before)
}

/// Moves each of `ids` that can move to `target`, after the tenant's last
/// item, in the order given; the rest are skipped with a code. The whole
/// call is refused when the queue is not at `expected` or `target` is not a
/// configured printer.
pub(super) fn move_items(
    tx: &Transaction<'_>,
    tenant: &str,
    ids: &[String],
    target: &str,
    expected: u64,
) -> Result<Reply> {
    if version(tx, tenant)? != expected {
        return Ok(STALE);
    }
    let fleet = fleet(tx, tenant)?;
    let Some(wanted) = fleet.get(target) else {
        return Ok(Reply::Refused {
            status: 404,
            detail: "Target printer not found",
            code: Some(PRINTER_UNKNOWN),
        });
    };
    let (mut moved, mut skipped, mut changed) = (Vec::new(), Vec::new(), Vec::new());
    for id in ids {
        let code = match stored(tx, tenant, id)? {
            None => Some(NOT_FOUND_CODE),
            Some((state, _)) if state != "queued" => Some(NOT_QUEUED),
            Some((_, printer)) if printer == target => None,
            Some((_, printer)) if fleet.get(&printer) != Some(wanted) => Some(PROFILE_MISMATCH),
            Some(_) => {
                changed.push(relocate(tx, tenant, id, target)?);
                None
            }
        };
        match code {
            Some(code) => skipped.push((id.clone(), code)),
            None => {
                moved.push(item(tx, tenant, id)?.ok_or_else(|| anyhow!("Moved item vanished"))?)
            }
        }
    }
    // An item already on `target` stays put, so the version moves only
    // when a row changed.
    let (version, undo_token) = if changed.is_empty() {
        (expected, None)
    } else {
        undo::changed(tx, tenant, undo::Action::Move, changed, Vec::new())?
    };
    Ok(Reply::Moved {
        moved,
        skipped,
        version,
        undo_token,
    })
}

/// Puts `id` at `place` among its printer's `queued` items. The printer's
/// `queued` items trade the positions they already hold, so no other item
/// moves and no printer changes.
pub(super) fn reorder(
    tx: &Transaction<'_>,
    tenant: &str,
    id: &str,
    place: &Place,
    expected: u64,
) -> Result<Reply> {
    if version(tx, tenant)? != expected {
        return Ok(STALE);
    }
    let printer = match stored(tx, tenant, id)? {
        None => return Ok(refusal(NOT_FOUND_CODE)),
        Some((state, _)) if state != "queued" => return Ok(refusal(NOT_QUEUED)),
        Some((_, printer)) => printer,
    };
    let order: Vec<(String, i64)> = tx
        .prepare("SELECT id,position FROM printer_send_queue WHERE tenant_id=?1 AND printer_id=?2 AND state='queued' ORDER BY position")?
        .query_map(params![tenant, printer], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut ids: Vec<&str> = order
        .iter()
        .map(|(other, _)| other.as_str())
        .filter(|other| *other != id)
        .collect();
    let index = match place {
        Place::Top => Some(0),
        Place::Index(index) => usize::try_from(*index)
            .ok()
            .filter(|index| *index <= ids.len()),
        Place::Before(before) => ids.iter().position(|other| other == before),
    };
    let Some(index) = index else {
        return Ok(Reply::Refused {
            status: 400,
            detail: "position must be an index in this printer's queue, or before_id one of its other queued items",
            code: Some(INVALID_POSITION),
        });
    };
    ids.insert(index, id);
    let unchanged = ids.iter().zip(&order).all(|(new, (old, _))| new == old);
    let (version, undo_token) = if unchanged {
        (expected, None)
    } else {
        let before = order
            .iter()
            .map(|(other, _)| undo::prior(tx, tenant, other))
            .collect::<Result<_>>()?;
        // Park the reordered rows past every position, then give each the
        // slot it takes, so the tenant's positions stay unique throughout.
        let park = next_position(tx, tenant)?;
        let now = iso_time(SystemTime::now());
        for (offset, (other, _)) in order.iter().enumerate() {
            tx.execute(
                "UPDATE printer_send_queue SET position=?1 WHERE tenant_id=?2 AND id=?3",
                params![park + offset as i64, tenant, other],
            )?;
        }
        for (other, (_, slot)) in ids.iter().zip(&order) {
            tx.execute(
                "UPDATE printer_send_queue SET position=?1,updated_at=CASE WHEN id=?4 THEN ?2 ELSE updated_at END WHERE tenant_id=?3 AND id=?5",
                params![slot, now, tenant, id, other],
            )?;
        }
        undo::changed(tx, tenant, undo::Action::Reorder(id), before, Vec::new())?
    };
    let moved = item(tx, tenant, id)?.ok_or_else(|| anyhow!("Reordered item vanished"))?;
    Ok(Reply::Moved {
        moved: vec![moved],
        skipped: Vec::new(),
        version,
        undo_token,
    })
}

/// A single Move's refusal for the code Bulk move skips an item with.
pub fn refusal(code: &'static str) -> Reply {
    let (status, detail) = match code {
        NOT_QUEUED => (
            409,
            "Only a queued item can move: this one was sent, is sending or ended",
        ),
        undo::NOT_REQUEUEABLE => (
            409,
            "Only a sent, failed or removed item can be queued again",
        ),
        undo::STAGED_FILE_MISSING => (
            409,
            "This item's sliced file is no longer on disk. Export it again.",
        ),
        undo::ALREADY_UNDONE => (409, "This change was already undone"),
        PROFILE_MISMATCH => (
            409,
            "This file was sliced for a printer with another profile. Slice it again for the target printer.",
        ),
        _ => (404, "Queue item not found"),
    };
    Reply::Refused {
        status,
        detail,
        code: Some(code),
    }
}
