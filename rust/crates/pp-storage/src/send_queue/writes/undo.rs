//! Requeue and Undo (GRE-2234). Every Move, Bulk move, Reorder and Requeue
//! that changes a row records what it changed under an undo token in the
//! tenant's [`UNDO_KEY`] setting, in the same transaction. Undo puts those
//! rows back only while the queue is still at the version the action
//! produced, so it never overwrites a later change. Nothing here dispatches.

use super::{
    Reply, Request, item,
    moves::{self, NOT_FOUND_CODE, PRINTER_UNKNOWN, PROFILE_MISMATCH, STALE, refusal},
};
use crate::{
    read_model::farm::iso_time,
    send_queue::{bump, rows, version},
};
use anyhow::{Result, anyhow};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use std::time::SystemTime;

/// The tenant's recent undo tokens, newest last, as JSON.
pub const UNDO_KEY: &str = "printer.queue_undo";
pub const NOT_REQUEUEABLE: &str = "not_requeueable";
pub const STAGED_FILE_MISSING: &str = "staged_file_missing";
pub const ALREADY_UNDONE: &str = "already_undone";
/// Tokens kept, so an older token is still told apart from an unknown one.
const KEPT: usize = 20;

/// A changed row as it was before the action.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Prior {
    id: String,
    printer_id: String,
    position: i64,
    host_name: Option<String>,
    updated_at: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct Entry {
    token: String,
    /// The queue version the action produced.
    version: u64,
    spent: bool,
    /// Only the newest entry keeps its rows: any later change raised the
    /// version, so an older entry can never be undone.
    rows: Vec<Prior>,
    /// Rows the action inserted, which Undo deletes.
    added: Vec<String>,
}

pub(super) fn prior(tx: &Transaction<'_>, tenant: &str, id: &str) -> Result<Prior> {
    Ok(tx.query_row(
        "SELECT id,printer_id,position,host_name,updated_at FROM printer_send_queue WHERE tenant_id=?1 AND id=?2",
        params![tenant, id],
        |row| {
            Ok(Prior {
                id: row.get(0)?,
                printer_id: row.get(1)?,
                position: row.get(2)?,
                host_name: row.get(3)?,
                updated_at: row.get(4)?,
            })
        },
    )?)
}

/// The JSON list stored under `key`; empty when unset.
pub(super) fn load<T: serde::de::DeserializeOwned>(
    tx: &Transaction<'_>,
    tenant: &str,
    key: &str,
) -> Result<Vec<T>> {
    let stored: Option<String> = tx
        .query_row(
            "SELECT value FROM app_settings WHERE tenant_id=?1 AND key=?2",
            params![tenant, key],
            |row| row.get(0),
        )
        .optional()?;
    Ok(match stored {
        Some(text) => serde_json::from_str(&text)?,
        None => Vec::new(),
    })
}

pub(super) fn store<T: Serialize>(
    tx: &Transaction<'_>,
    tenant: &str,
    key: &str,
    list: &[T],
) -> Result<()> {
    let values = params![tenant, key, serde_json::to_string(list)?];
    if tx.execute(
        "UPDATE app_settings SET value=?3 WHERE tenant_id=?1 AND key=?2",
        values,
    )? == 0
    {
        tx.execute(
            "INSERT INTO app_settings(tenant_id,key,value) VALUES(?1,?2,?3)",
            values,
        )?;
    }
    Ok(())
}

/// Raises the version for an action that changed `rows` and inserted
/// `added`, and records them under a new token: the version and the token.
pub(super) fn changed(
    tx: &Transaction<'_>,
    tenant: &str,
    rows: Vec<Prior>,
    added: Vec<String>,
) -> Result<(u64, Option<String>)> {
    let version = bump(tx, tenant)?;
    let mut log: Vec<Entry> = load(tx, tenant, UNDO_KEY)?;
    for older in &mut log {
        older.rows.clear();
        older.added.clear();
    }
    let token = crate::checkoff_progress::links::uuid();
    log.push(Entry {
        token: token.clone(),
        version,
        spent: false,
        rows,
        added,
    });
    let excess = log.len().saturating_sub(KEPT);
    store(tx, tenant, UNDO_KEY, &log[excess..])?;
    Ok((version, Some(token)))
}

/// Runs Requeue, its check, or Undo.
pub(super) fn apply(tx: &Transaction<'_>, tenant: &str, request: Request) -> Result<Reply> {
    match request {
        Request::Requeue {
            id,
            target_printer_id,
            staged,
            expected_version,
        } => requeue(
            tx,
            tenant,
            &id,
            target_printer_id.as_deref(),
            staged.as_deref(),
            expected_version,
        ),
        Request::RequeueCheck {
            id,
            target_printer_id,
            expected_version,
        } => Ok(
            match requeueable(
                tx,
                tenant,
                &id,
                target_printer_id.as_deref(),
                expected_version,
            )? {
                Ok(_) => item(tx, tenant, &id)?.map_or(refusal(NOT_FOUND_CODE), Reply::Item),
                Err(refusal) => refusal,
            },
        ),
        Request::Undo { token } => undo(tx, tenant, &token),
        _ => Err(anyhow!("Not a requeue or undo request")),
    }
}

/// Requeue's checks before the route copies the file: the version, the
/// item, its state and the target's profile. The target printer, or the
/// refusal.
fn requeueable(
    tx: &Transaction<'_>,
    tenant: &str,
    id: &str,
    target: Option<&str>,
    expected: u64,
) -> Result<Result<String, Reply>> {
    if version(tx, tenant)? != expected {
        return Ok(Err(STALE));
    }
    let Some((state, printer)) = moves::stored(tx, tenant, id)? else {
        return Ok(Err(refusal(NOT_FOUND_CODE)));
    };
    if !matches!(state.as_str(), "done" | "error" | "cancelled") {
        return Ok(Err(refusal(NOT_REQUEUEABLE)));
    }
    let fleet = moves::fleet(tx, tenant)?;
    let target = target.unwrap_or(&printer);
    let Some(wanted) = fleet.get(target) else {
        return Ok(Err(refusal(if target == printer {
            PROFILE_MISMATCH
        } else {
            PRINTER_UNKNOWN
        })));
    };
    if fleet.get(&printer) != Some(wanted) {
        return Ok(Err(refusal(PROFILE_MISMATCH)));
    }
    Ok(Ok(target.to_owned()))
}

/// Requeue: a new `queued` copy of a `done`, `error` or `cancelled` item at
/// the end of the queue, for `target` or the item's own printer. `staged` is
/// the copy of its staged file the route made, `None` when the file is gone.
///
/// Requeue never trims history: a trimmed row could not come back on Undo,
/// and the original must stay. The next other queue change trims, and that
/// change also ends this action's undo.
fn requeue(
    tx: &Transaction<'_>,
    tenant: &str,
    id: &str,
    target: Option<&str>,
    staged: Option<&str>,
    expected: u64,
) -> Result<Reply> {
    let target = match requeueable(tx, tenant, id, target, expected)? {
        Ok(target) => target,
        Err(refusal) => return Ok(refusal),
    };
    let Some(staged) = staged else {
        return Ok(refusal(STAGED_FILE_MISSING));
    };
    // Every column is copied but those a new queued item sets itself, so
    // units, schedule estimates and later columns all carry over.
    let set = [
        "tenant_id",
        "id",
        "position",
        "artifact_path",
        "printer_id",
        "state",
        "upload_job_id",
        "error",
        "host_name",
        "created_at",
        "updated_at",
    ];
    let copied: Vec<String> = tx
        .prepare("SELECT name FROM pragma_table_info('printer_send_queue')")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?
        .into_iter()
        .filter(|column| !set.contains(&column.as_str()))
        .map(|column| format!("\"{}\"", column.replace('"', "\"\"")))
        .collect();
    let copied = copied.join(",");
    let new = crate::checkoff_progress::links::uuid();
    tx.execute(
        &format!(
            "INSERT INTO printer_send_queue({},{copied})
             SELECT tenant_id,?3,(SELECT max(position)+1 FROM printer_send_queue WHERE tenant_id=?1),?4,?5,'queued',NULL,NULL,NULL,?6,?6,{copied}
               FROM printer_send_queue WHERE tenant_id=?1 AND id=?2",
            set.join(",")
        ),
        params![tenant, id, new, staged, target, iso_time(SystemTime::now())],
    )?;
    let (version, undo_token) = changed(tx, tenant, Vec::new(), vec![new.clone()])?;
    let item = item(tx, tenant, &new)?.ok_or_else(|| anyhow!("Requeued item vanished"))?;
    Ok(Reply::Moved {
        moved: vec![item],
        skipped: Vec::new(),
        version,
        undo_token,
    })
}

/// Puts back what the action behind `token` changed, when nothing changed
/// the queue since. `removed` in the reply are the items it deleted, whose
/// staged files the route discards.
fn undo(tx: &Transaction<'_>, tenant: &str, token: &str) -> Result<Reply> {
    let mut log: Vec<Entry> = load(tx, tenant, UNDO_KEY)?;
    let Some(entry) = log.iter_mut().find(|entry| entry.token == token) else {
        return Ok(Reply::Refused {
            status: 404,
            detail: "Undo token not found",
            code: Some(NOT_FOUND_CODE),
        });
    };
    if entry.spent {
        return Ok(refusal(ALREADY_UNDONE));
    }
    if version(tx, tenant)? != entry.version {
        return Ok(STALE);
    }
    let mut removed = Vec::new();
    for id in &entry.added {
        removed.extend(item(tx, tenant, id)?);
        tx.execute(
            "DELETE FROM printer_send_queue WHERE tenant_id=?1 AND id=?2",
            params![tenant, id],
        )?;
    }
    // Park the rows past every position first, so the restored positions
    // never meet the unique index.
    let park = moves::next_position(tx, tenant)?;
    for (offset, row) in entry.rows.iter().enumerate() {
        tx.execute(
            "UPDATE printer_send_queue SET position=?1 WHERE tenant_id=?2 AND id=?3",
            params![park + offset as i64, tenant, row.id],
        )?;
    }
    for row in &entry.rows {
        tx.execute(
            "UPDATE printer_send_queue SET printer_id=?1,position=?2,host_name=?3,updated_at=?4 WHERE tenant_id=?5 AND id=?6",
            params![row.printer_id, row.position, row.host_name, row.updated_at, tenant, row.id],
        )?;
    }
    entry.spent = true;
    store(tx, tenant, UNDO_KEY, &log)?;
    let version = bump(tx, tenant)?;
    let mut queue = rows(tx, tenant)?.unwrap_or_default();
    crate::send_queue::mark_outcomes(Some(tx), tenant, &mut queue)?;
    Ok(Reply::Undone {
        queue,
        removed,
        version,
    })
}
