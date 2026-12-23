//! Farm log (GRE-1126): the fleet-wide record of farm actions, newest first,
//! with the undo each one allows.
//!
//! Storage appends an entry to the `printer.farm_log` setting in the same
//! writer transaction as the action: a new Checkoff burst, and a successful
//! burst undo. An idempotent burst replay returns its stored receipt before
//! any write, so it appends nothing. Entries name their burst by undo token and
//! keep only counts and ids; the receipt in `printer.checkoff_bursts` stays
//! the one copy of what undo restores.
//!
//! The send queue's Move, Reorder, Requeue, Reflow and their undo (GRE-2239)
//! append the same way, from [`crate::send_queue`]'s undo record, which keeps
//! what undo restores.
//!
//! Sends are read from the send queue records (`crate::send_queue`), not copied.
//! A send is a printer command (dispatch or cancel), so it never offers undo,
//! and neither does an undo entry: there is no redo. A printer cancel
//! (GRE-2224) is read from its durable `printer-cancel` job once the cancel
//! is confirmed or its outcome unknown, and never offers undo either.

use super::{Body, Outcome, Response, burst};
use crate::read_model::farm::{Farm, SendState, printer_names, queue_list};
use anyhow::Result;
use rusqlite::Transaction;
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::path::Path;

pub(super) const KEY: &str = "printer.farm_log";
/// The newest entries kept; older ones are dropped as new ones append.
pub const MAX_ENTRIES: usize = 10_000;
pub const DEFAULT_PAGE: u16 = 50;
pub const MAX_PAGE: u16 = 200;
const BURST: &str = "checkoff_burst";
const UNDO: &str = "checkoff_burst_undo";
const SEND: &str = "send";
const CANCEL: &str = "printer_cancel";
const QUEUE_UNDO: &str = "queue_undo";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub enum FarmLogKind {
    CheckoffBurst,
    CheckoffBurstUndo,
    Send,
    PrinterCancel,
    QueueMove,
    QueueReorder,
    QueueRequeue,
    QueueReflow,
    QueueUndo,
}

impl FarmLogKind {
    /// The kind of an entry the log stores; sends and printer cancels are
    /// read from their own records.
    fn stored(kind: &str) -> Option<Self> {
        Some(match kind {
            BURST => Self::CheckoffBurst,
            UNDO => Self::CheckoffBurstUndo,
            "queue_move" => Self::QueueMove,
            "queue_reorder" => Self::QueueReorder,
            "queue_requeue" => Self::QueueRequeue,
            "queue_reflow" => Self::QueueReflow,
            QUEUE_UNDO => Self::QueueUndo,
            _ => return None,
        })
    }

    /// A queue change that [`crate::send_queue`] may undo.
    fn queue_change(self) -> bool {
        matches!(
            self,
            Self::QueueMove | Self::QueueReorder | Self::QueueRequeue | Self::QueueReflow
        )
    }
}

/// Why an entry offers no undo.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub enum FarmUndoReason {
    AlreadyUndone,
    /// The burst's receipt is older than the receipts storage keeps.
    ReceiptExpired,
    /// Something the burst wrote, or something that depends on it, changed.
    StateChanged,
    /// The send queue changed after this queue change.
    QueueChanged,
    /// A Build the burst touched is archived.
    Archived,
    /// Dispatch and cancel are printer commands.
    PrinterCommand,
    /// An undo cannot itself be undone or redone.
    UndoEntry,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct FarmLogUndo {
    pub undoable: bool,
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<FarmUndoReason>")
    )]
    pub reason: Option<FarmUndoReason>,
    /// The refusal text `POST /api/v2/farm-log/{id}/undo` would answer.
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<String>")
    )]
    pub detail: Option<String>,
}

impl FarmLogUndo {
    fn allowed() -> Self {
        Self {
            undoable: true,
            reason: None,
            detail: None,
        }
    }

    fn refused(reason: FarmUndoReason, detail: &str) -> Self {
        Self {
            undoable: false,
            reason: Some(reason),
            detail: Some(detail.to_owned()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct FarmLogEntry {
    /// `{kind}:{seq}` for logged actions, `send:{queue item id}` for sends,
    /// `printer_cancel:{job id}` for printer cancels.
    pub id: String,
    pub kind: FarmLogKind,
    pub at: String,
    pub summary: String,
    pub build_ids: Vec<i64>,
    pub printer_ids: Vec<String>,
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<u32>")
    )]
    pub units_confirmed: Option<u32>,
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<u32>")
    )]
    pub units_rejected: Option<u32>,
    /// For an undo, the entry it reversed, when still kept.
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<String>")
    )]
    pub undoes: Option<String>,
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<SendState>")
    )]
    pub send_state: Option<SendState>,
    /// For a send queue change, the token its own answer gave, so a client
    /// that holds that token can tell which change this is.
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<String>")
    )]
    pub undo_token: Option<String>,
    pub undo: FarmLogUndo,
}

/// `GET /api/v2/farm-log` body.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct FarmLogPage {
    pub entries: Vec<FarmLogEntry>,
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<String>")
    )]
    pub next_cursor: Option<String>,
}

/// A validated page request.
pub(super) struct Query {
    after: Option<(i128, String)>,
    limit: usize,
}

impl Query {
    /// `limit` is 1 to 200 (default 50); `cursor` is a page's `next_cursor`.
    pub(super) fn parse(
        cursor: Option<&str>,
        limit: Option<&str>,
    ) -> std::result::Result<Self, Response> {
        let limit = match limit {
            None => DEFAULT_PAGE,
            Some(raw) => raw
                .parse::<u16>()
                .ok()
                .filter(|limit| (1..=MAX_PAGE).contains(limit))
                .ok_or_else(|| Response::failure(400, "limit must be 1 to 200", None))?,
        };
        let after = cursor
            .map(|raw| decode(raw).ok_or_else(|| Response::failure(400, "cursor is invalid", None)))
            .transpose()?;
        Ok(Self {
            after,
            limit: usize::from(limit),
        })
    }
}

fn encode(key: &(i128, String)) -> String {
    hex::encode(format!("v1\n{}\n{}", key.0, key.1))
}

fn decode(raw: &str) -> Option<(i128, String)> {
    let text = String::from_utf8(hex::decode(raw).ok()?).ok()?;
    let mut parts = text.splitn(3, '\n');
    (parts.next()? == "v1").then_some(())?;
    let time = parts.next()?.parse().ok()?;
    Some((time, parts.next()?.to_owned()))
}

/// The id as it sorts within one time: a logged entry's sequence number is
/// zero-padded so `checkoff_burst:10` sorts after `checkoff_burst:9`.
fn tie_break(id: &str) -> String {
    match id.rsplit_once(':') {
        Some((kind, seq)) if FarmLogKind::stored(kind).is_some() => match seq.parse::<u64>() {
            Ok(seq) => format!("{kind}:{seq:020}"),
            Err(_) => id.to_owned(),
        },
        _ => id.to_owned(),
    }
}

/// Nanoseconds since the epoch, for ordering; an unparsable time sorts oldest.
fn sort_time(at: &str) -> i128 {
    time::OffsetDateTime::parse(at, &time::format_description::well_known::Rfc3339)
        .map_or(i128::MIN, time::OffsetDateTime::unix_timestamp_nanos)
}

/// The Builds and printers a burst receipt's response names.
fn touched(response: &Value) -> (Vec<i64>, Vec<String>) {
    let links: Vec<&Value> = response["beds"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|bed| &bed["link"])
        .collect();
    let mut builds: Vec<i64> = links
        .iter()
        .filter_map(|l| l["profile_id"].as_i64())
        .collect();
    let mut printers: Vec<String> = links
        .iter()
        .filter_map(|l| l["printer_id"].as_str().map(str::to_owned))
        .collect();
    builds.sort_unstable();
    builds.dedup();
    printers.sort();
    printers.dedup();
    (builds, printers)
}

fn append(tx: &Transaction<'_>, tenant: &str, mut entry: Map<String, Value>) -> Result<u64> {
    let mut entries = burst::load_list(tx, tenant, KEY)?;
    let seq = entries
        .last()
        .and_then(|last| last["seq"].as_u64())
        .unwrap_or(0)
        + 1;
    entry.insert("seq".into(), seq.into());
    entry.insert("at".into(), super::links::now().into());
    entries.push(Value::Object(entry));
    let start = entries.len().saturating_sub(MAX_ENTRIES);
    burst::save_list(tx, tenant, KEY, &entries[start..])?;
    Ok(seq)
}

/// Logs a new burst from its receipt response, in the burst's transaction.
pub(super) fn append_burst(tx: &Transaction<'_>, tenant: &str, response: &Value) -> Result<()> {
    let (builds, printers) = touched(response);
    let entry = json!({
        "kind": BURST,
        "undo_token": response["undo_token"],
        "build_ids": builds,
        "printer_ids": printers,
        "units_confirmed": response["units_confirmed"],
        "units_rejected": response["units_rejected"],
        "beds": response["beds"].as_array().map_or(0, Vec::len),
    });
    append(tx, tenant, entry.as_object().cloned().unwrap_or_default()).map(|_| ())
}

/// Logs a successful undo of the burst with `token`, in the undo's
/// transaction. Returns the new entry's id.
pub(super) fn append_undo(
    tx: &Transaction<'_>,
    tenant: &str,
    token: &str,
    response: &Value,
) -> Result<String> {
    let undoes = burst::load_list(tx, tenant, KEY)?
        .iter()
        .find(|e| e["kind"] == BURST && e["undo_token"] == token)
        .and_then(|e| e["seq"].as_u64())
        .map(|seq| format!("{BURST}:{seq}"));
    let (builds, printers) = touched(response);
    let entry = json!({
        "kind": UNDO,
        "undo_token": token,
        "undoes": undoes,
        "build_ids": builds,
        "printer_ids": printers,
    });
    let seq = append(tx, tenant, entry.as_object().cloned().unwrap_or_default())?;
    Ok(format!("{UNDO}:{seq}"))
}

/// A send queue change to log. `crate::send_queue` writes the words, because
/// the rows they name change or go away later.
pub(crate) struct QueueChange {
    pub kind: &'static str,
    pub summary: String,
    pub build_ids: Vec<i64>,
    pub printer_ids: Vec<String>,
}

/// Logs a queue change under its undo token, in the change's transaction.
pub(crate) fn append_queue(
    tx: &Transaction<'_>,
    tenant: &str,
    token: &str,
    change: &QueueChange,
) -> Result<()> {
    let entry = json!({
        "kind": change.kind,
        "undo_token": token,
        "summary": change.summary,
        "build_ids": change.build_ids,
        "printer_ids": change.printer_ids,
    });
    append(tx, tenant, entry.as_object().cloned().unwrap_or_default()).map(|_| ())
}

/// Logs the undo of the queue change with `token`, in the undo's
/// transaction. It names that change's Builds and printers while the log
/// still keeps it.
pub(crate) fn append_queue_undo(tx: &Transaction<'_>, tenant: &str, token: &str) -> Result<()> {
    let stored = burst::load_list(tx, tenant, KEY)?;
    let undone = stored.iter().find(|e| e["undo_token"] == token);
    let of = |key: &str| undone.map_or(Value::Null, |e| e[key].clone());
    let entry = json!({
        "kind": QUEUE_UNDO,
        "undo_token": token,
        "undoes": undone.and_then(entry_id),
        "summary": of("summary").as_str().map_or_else(
            || "Undid a queue change".to_owned(),
            |summary| format!("Undid: {summary}"),
        ),
        "build_ids": of("build_ids"),
        "printer_ids": of("printer_ids"),
    });
    append(tx, tenant, entry.as_object().cloned().unwrap_or_default()).map(|_| ())
}

/// The refusal an undo of the queue change with `token` gets, or `None` when
/// it would succeed. The log itself says what was undone, since the queue
/// keeps only its newest tokens; `current` is the one token it can undo now.
fn queue_blocked(
    stored: &[Value],
    token: &str,
    current: Option<&str>,
) -> Option<(FarmUndoReason, &'static str, &'static str)> {
    if stored
        .iter()
        .any(|e| e["kind"] == QUEUE_UNDO && e["undo_token"] == token)
    {
        return Some((
            FarmUndoReason::AlreadyUndone,
            "This change was already undone",
            crate::send_queue::writes::undo::ALREADY_UNDONE,
        ));
    }
    (current != Some(token)).then_some((
        FarmUndoReason::QueueChanged,
        "The send queue changed after this, so it can no longer be undone",
        crate::send_queue::writes::moves::VERSION_CHANGED,
    ))
}

/// A stored entry's id, `{kind}:{seq}`.
fn entry_id(entry: &Value) -> Option<String> {
    Some(format!(
        "{}:{}",
        entry["kind"].as_str()?,
        entry["seq"].as_u64()?
    ))
}

fn count(value: &Value) -> Option<u32> {
    value.as_u64().map(|n| u32::try_from(n).unwrap_or(u32::MAX))
}

fn logged(entry: &Value) -> Option<FarmLogEntry> {
    let id = entry_id(entry)?;
    let kind = FarmLogKind::stored(entry["kind"].as_str()?)?;
    let units_confirmed = count(&entry["units_confirmed"]);
    let units_rejected = count(&entry["units_rejected"]);
    let summary = match kind {
        FarmLogKind::CheckoffBurst => format!(
            "Checked off {} units and rejected {} on {} beds",
            units_confirmed.unwrap_or(0),
            units_rejected.unwrap_or(0),
            entry["beds"].as_u64().unwrap_or(0)
        ),
        FarmLogKind::CheckoffBurstUndo => "Undid a Checkoff burst".to_owned(),
        _ => entry["summary"].as_str()?.to_owned(),
    };
    Some(FarmLogEntry {
        id,
        kind,
        at: entry["at"].as_str()?.to_owned(),
        summary,
        build_ids: entry["build_ids"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_i64)
            .collect(),
        printer_ids: entry["printer_ids"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| p.as_str().map(str::to_owned))
            .collect(),
        units_confirmed,
        units_rejected,
        undoes: entry["undoes"].as_str().map(str::to_owned),
        send_state: None,
        undo_token: entry["undo_token"]
            .as_str()
            .filter(|_| kind.queue_change())
            .map(str::to_owned),
        undo: FarmLogUndo::refused(FarmUndoReason::UndoEntry, "An undo cannot be undone"),
    })
}

fn sends(tx: &Transaction<'_>, tenant: &str) -> Result<Vec<FarmLogEntry>> {
    let queue = queue_list(tx, tenant)?;
    let names = printer_names(tx, tenant)?;
    let text = |value: &Value, key: &str| {
        value[key]
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    };
    let hosts: std::collections::HashMap<String, String> = queue
        .iter()
        .filter_map(|raw| Some((text(raw, "id")?, text(raw, "host_name")?)))
        .collect();
    Ok(Farm::parse(vec![], vec![], vec![], vec![], queue)
        .send_queue()
        .items
        .into_iter()
        .filter_map(|item| {
            let file = &item.filename;
            let id = &item.printer_id;
            let printer = hosts.get(&item.id).or(names.get(id)).unwrap_or(id);
            let summary = match item.state {
                SendState::Queued => format!("Queued {file} for {printer}"),
                SendState::Sending => format!("Sending {file} to {printer}"),
                SendState::Done => format!("Sent {file} to {printer}"),
                SendState::Error => format!("Send of {file} to {printer} failed"),
                SendState::Cancelled => format!("Cancelled send of {file} to {printer}"),
            };
            Some(FarmLogEntry {
                id: format!("{SEND}:{}", item.id),
                kind: FarmLogKind::Send,
                at: item.created_at?,
                summary,
                build_ids: item.profile_id.into_iter().collect(),
                printer_ids: vec![item.printer_id],
                units_confirmed: None,
                units_rejected: None,
                undoes: None,
                send_state: Some(item.state),
                undo_token: None,
                undo: FarmLogUndo::refused(
                    FarmUndoReason::PrinterCommand,
                    "A printer command cannot be undone",
                ),
            })
        })
        .collect())
}

/// Printer cancels that were confirmed, have an unknown outcome, or were
/// reconciled from one. Refusals sent nothing, so they are not farm actions.
fn cancels(tx: &Transaction<'_>, tenant: &str) -> Result<Vec<FarmLogEntry>> {
    let mut query = tx.prepare(
        "SELECT state,document FROM durable_jobs j WHERE tenant=?1 AND kind='printer-cancel' AND (state IN ('succeeded','reconciliation_required') OR (state='failed' AND EXISTS (SELECT 1 FROM durable_job_reconciliations r WHERE r.job_id=j.id)))",
    )?;
    let rows = query.query_map([tenant], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut entries = Vec::new();
    for row in rows {
        let (state, document) = row?;
        let job = crate::jobs::decode(&document)?;
        let crate::jobs::Payload::PrinterCancel {
            printer_id,
            expected_filename: file,
        } = job.payload
        else {
            continue;
        };
        let summary = match state.as_str() {
            "succeeded" => format!("Cancelled {file} on {printer_id}"),
            "failed" => format!("Cancel of {file} on {printer_id} did not reach the print"),
            _ => format!("Cancel of {file} on {printer_id} has an unknown outcome"),
        };
        entries.push(FarmLogEntry {
            id: format!("{CANCEL}:{}", job.job_id),
            kind: FarmLogKind::PrinterCancel,
            at: crate::jobs::timestamp(job.created_at),
            summary,
            build_ids: vec![],
            printer_ids: vec![printer_id],
            units_confirmed: None,
            units_rejected: None,
            undoes: None,
            send_state: None,
            undo_token: None,
            undo: FarmLogUndo::refused(
                FarmUndoReason::PrinterCommand,
                "A printer command cannot be undone",
            ),
        });
    }
    Ok(entries)
}

/// The stored entry with this id.
fn find<'a>(stored: &'a [Value], id: &str) -> Option<&'a Value> {
    stored.iter().find(|e| entry_id(e).as_deref() == Some(id))
}

/// Whether the log still holds the entry with this id.
fn held(stored: &[Value], id: &str) -> bool {
    find(stored, id).is_some()
}

/// The undo token of the stored entry with this id.
fn token<'a>(stored: &'a [Value], id: &str) -> &'a str {
    find(stored, id)
        .and_then(|e| e["undo_token"].as_str())
        .unwrap_or_default()
}

/// One page, newest first. Only the page's entries are checked for undo.
pub(super) fn page(tx: &Transaction<'_>, tenant: &str, query: &Query, repos: &Path) -> Outcome {
    let stored = burst::load_list(tx, tenant, KEY)?;
    let mut entries: Vec<((i128, String), FarmLogEntry)> = stored
        .iter()
        .filter_map(logged)
        .chain(sends(tx, tenant)?)
        .chain(cancels(tx, tenant)?)
        .map(|entry| ((sort_time(&entry.at), tie_break(&entry.id)), entry))
        .collect();
    entries.sort_by(|a, b| b.0.cmp(&a.0));
    let after = entries
        .into_iter()
        .filter(|(key, _)| query.after.as_ref().is_none_or(|after| key < after));
    let mut page: Vec<((i128, String), FarmLogEntry)> = after.take(query.limit + 1).collect();
    let next_cursor = (page.len() > query.limit).then(|| {
        page.truncate(query.limit);
        page.last().map(|(key, _)| encode(key))
    });
    let receipts = burst::load_receipts(tx, tenant)?;
    let current = crate::send_queue::writes::undo::undoable(tx, tenant)?;
    let mut out = Vec::with_capacity(page.len());
    for (_, mut entry) in page {
        entry.undoes = entry.undoes.filter(|target| held(&stored, target));
        if entry.kind == FarmLogKind::CheckoffBurst {
            let token = token(&stored, &entry.id);
            entry.undo = match burst::undo_blocked(tx, tenant, &receipts, token, repos)? {
                None => FarmLogUndo::allowed(),
                Some(blocked) => blocked.into(),
            };
        } else if entry.kind.queue_change() {
            let token = token(&stored, &entry.id);
            entry.undo = match queue_blocked(&stored, token, current.as_deref()) {
                None => FarmLogUndo::allowed(),
                Some((reason, detail, _)) => FarmLogUndo::refused(reason, detail),
            };
        }
        out.push(entry);
    }
    Ok(Ok(Response::ok(Body::FarmLog(Box::new(FarmLogPage {
        entries: out,
        next_cursor: next_cursor.flatten(),
    })))))
}

impl From<burst::Blocked> for FarmLogUndo {
    fn from(blocked: burst::Blocked) -> Self {
        use burst::Blocked as B;
        let reason = match blocked {
            B::NotFound => FarmUndoReason::ReceiptExpired,
            B::Undone => FarmUndoReason::AlreadyUndone,
            B::Archived => FarmUndoReason::Archived,
            B::Changed(_) => FarmUndoReason::StateChanged,
        };
        Self::refused(reason, blocked.detail())
    }
}

/// `POST /api/v2/farm-log/{id}/undo`: undoes a logged burst through the
/// burst undo, or a logged queue change through the queue's, and answers the
/// appended undo entry.
pub(super) fn undo_entry(tx: &Transaction<'_>, tenant: &str, id: &str, repos: &Path) -> Outcome {
    let refuse = |status, detail| Ok(Ok(Response::failure(status, detail, None)));
    let missing = || {
        Ok(Ok(Response::failure(
            404,
            "Farm log entry not found",
            Some("farm_log_entry_not_found"),
        )))
    };
    if let Some(entries) = [(SEND, sends as fn(_, _) -> _), (CANCEL, cancels)]
        .into_iter()
        .find(|(kind, _)| id.starts_with(&format!("{kind}:")))
        .map(|(_, entries)| entries(tx, tenant))
    {
        if entries?.iter().any(|entry| entry.id == id) {
            return refuse(409, "A printer command cannot be undone");
        }
        return missing();
    }
    let stored = burst::load_list(tx, tenant, KEY)?;
    let entry = find(&stored, id);
    let (Some(kind), token) = (
        entry
            .and_then(|e| e["kind"].as_str())
            .and_then(FarmLogKind::stored),
        token(&stored, id),
    ) else {
        return missing();
    };
    let removed = match kind {
        FarmLogKind::CheckoffBurstUndo | FarmLogKind::QueueUndo => {
            return refuse(409, "An undo cannot be undone");
        }
        FarmLogKind::CheckoffBurst => match burst::undo_batch(tx, tenant, token, repos)? {
            Ok(Response { status: 200, .. }) => None,
            other => return Ok(other),
        },
        _ => {
            let current = crate::send_queue::writes::undo::undoable(tx, tenant)?;
            if let Some((_, detail, code)) = queue_blocked(&stored, token, current.as_deref()) {
                return Ok(Ok(Response::failure(409, detail, Some(code))));
            }
            Some(crate::send_queue::writes::undo::undo_change(
                tx, tenant, token,
            )?)
        }
    };
    let after = burst::load_list(tx, tenant, KEY)?;
    // The undo just appended the newest entry.
    match after.last().and_then(logged) {
        Some(mut entry) => {
            entry.undoes = entry.undoes.filter(|target| held(&after, target));
            let entry = Box::new(entry);
            Ok(Ok(Response::ok(match removed {
                None => Body::FarmLogEntry(entry),
                Some(removed) => Body::QueueUndone { entry, removed },
            })))
        }
        None => Ok(Err(super::Refusal::Internal)),
    }
}

#[cfg(test)]
mod tests;
