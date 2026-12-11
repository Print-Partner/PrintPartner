//! Move, Bulk move and Reorder (GRE-1029), Requeue and Undo (GRE-2234).
//! Storage checks the credential before a bad body is answered, so a missing
//! or wrong session is always 401. None of them dispatches.

use super::{App, Refusal, Restaged, SendTargets, Writes, internal, ok_json, present, writes};
use crate::loopback::PresentedCredential;
use axum::{
    Extension,
    body::Bytes,
    extract::{Path, State},
    response::Response,
};
use pp_storage::{
    read_model::farm::{QueuedSend, SendQueue},
    send_queue::writes::{
        Reply, Request, may_have_written,
        moves::{self, Place},
    },
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::HashSet;

/// Bulk move takes at most this many items.
const MAX_ITEMS: usize = 200;

/// Move's body.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct MoveSendRequest {
    pub target_printer_id: String,
    pub expected_version: u64,
}

/// Bulk move's body.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BulkMoveSendRequest {
    pub item_ids: Vec<String>,
    pub target_printer_id: String,
    pub expected_version: u64,
}

/// Reorder's body: exactly one of `position`, `before_id` or
/// `to_top: true`.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ReorderSendRequest {
    /// 0-based index among the printer's queued items, this one included.
    pub position: Option<u64>,
    /// Another queued item of the same printer to go just before.
    pub before_id: Option<String>,
    pub to_top: Option<bool>,
    pub expected_version: u64,
}

/// Requeue's body; the item's own printer when `target_printer_id` is
/// absent.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RequeueSendRequest {
    pub target_printer_id: Option<String>,
    pub expected_version: u64,
}

/// Undo's body.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct UndoQueueRequest {
    pub undo_token: String,
}

/// Move, Reorder and Requeue: the item as it now is (Requeue's new item),
/// the queue version, and the token Undo takes, null when nothing changed.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct QueueMoveReceipt {
    pub item: QueuedSend,
    pub version: u64,
    pub undo_token: Option<String>,
}

/// Why Bulk move left an item where it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    NotFound,
    NotQueued,
    ProfileMismatch,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct SkippedSend {
    pub id: String,
    pub reason: SkipReason,
}

/// Bulk move: the items that moved, in request order, those skipped, and
/// the queue version.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct BulkMoveReceipt {
    pub moved: Vec<QueuedSend>,
    pub skipped: Vec<SkippedSend>,
    pub version: u64,
    pub undo_token: Option<String>,
}

/// A request body Storage refuses before it runs: 400, with `code` when the
/// JSON parsed but asked for something impossible.
pub(super) fn bad(detail: &'static str, code: Option<&'static str>) -> Reply {
    Reply::Refused {
        status: 400,
        detail,
        code,
    }
}

fn parse<T: DeserializeOwned>(body: &[u8], shape: &'static str) -> Result<T, Reply> {
    serde_json::from_slice(body).map_err(|_| bad(shape, None))
}

/// Checks the credential, then runs `act`, so a missing or wrong session is
/// 401 before any body is read further.
async fn run(
    app: &App,
    presented: PresentedCredential,
    act: impl FnOnce(&Writes, &dyn SendTargets) -> anyhow::Result<Reply> + Send + 'static,
) -> Option<anyhow::Result<Reply>> {
    writes(app, presented, move |writes, targets| {
        match writes.apply(Request::Admit)? {
            Reply::Items(_) => act(writes, targets),
            refusal => Ok(refusal),
        }
    })
    .await
}

/// Applies the request `build` makes from the body, or its refusal.
fn apply(
    build: impl FnOnce() -> Result<Request, Reply> + Send + 'static,
) -> impl FnOnce(&Writes, &dyn SendTargets) -> anyhow::Result<Reply> + Send + 'static {
    move |writes, _| match build() {
        Ok(request) => writes.apply(request),
        Err(refusal) => Ok(refusal),
    }
}

fn item(item: &serde_json::Value) -> Option<QueuedSend> {
    QueuedSend::from_item(item)
}

/// One item's receipt; a skip is that item's refusal.
fn single(reply: Option<anyhow::Result<Reply>>) -> Response {
    match reply {
        Some(Ok(Reply::Moved {
            moved,
            skipped,
            version,
            undo_token,
        })) => match (skipped.first(), moved.first().and_then(item)) {
            (Some((_, code)), _) => present(Some(Ok(moves::refusal(code)))),
            (None, Some(item)) => ok_json(&QueueMoveReceipt {
                item,
                version,
                undo_token,
            }),
            (None, None) => internal(),
        },
        other => present(other),
    }
}

const MOVE_SHAPE: &str =
    "Send {\"target_printer_id\": a printer id, \"expected_version\": the queue version}";

pub(super) async fn move_item(
    State(app): State<App>,
    Extension(presented): Extension<PresentedCredential>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let build = move || {
        parse::<MoveSendRequest>(&body, MOVE_SHAPE).map(|body| Request::Move {
            ids: vec![id.trim().to_owned()],
            target_printer_id: body.target_printer_id.trim().to_owned(),
            expected_version: body.expected_version,
        })
    };
    single(run(&app, presented, apply(build)).await)
}

pub(super) async fn move_items(
    State(app): State<App>,
    Extension(presented): Extension<PresentedCredential>,
    body: Bytes,
) -> Response {
    const SHAPE: &str = "Send {\"item_ids\": 1 to 200 item ids, \"target_printer_id\": a printer id, \"expected_version\": the queue version}";
    let build = move || {
        let body = parse::<BulkMoveSendRequest>(&body, SHAPE)?;
        let (mut ids, mut seen) = (Vec::new(), HashSet::new());
        for id in body.item_ids.iter().map(|id| id.trim()) {
            if id.is_empty() {
                return Err(bad(SHAPE, None));
            }
            if seen.insert(id) {
                if ids.len() == MAX_ITEMS {
                    return Err(bad(SHAPE, None));
                }
                ids.push(id.to_owned());
            }
        }
        if ids.is_empty() {
            return Err(bad(SHAPE, None));
        }
        Ok(Request::Move {
            ids,
            target_printer_id: body.target_printer_id.trim().to_owned(),
            expected_version: body.expected_version,
        })
    };
    match run(&app, presented, apply(build)).await {
        Some(Ok(Reply::Moved {
            moved,
            skipped,
            version,
            undo_token,
        })) => {
            let moved: Option<Vec<QueuedSend>> = moved.iter().map(item).collect();
            let skipped = skipped.into_iter().map(|(id, code)| SkippedSend {
                id,
                reason: match code {
                    moves::NOT_QUEUED => SkipReason::NotQueued,
                    moves::PROFILE_MISMATCH => SkipReason::ProfileMismatch,
                    _ => SkipReason::NotFound,
                },
            });
            match moved {
                Some(moved) => ok_json(&BulkMoveReceipt {
                    moved,
                    skipped: skipped.collect(),
                    version,
                    undo_token,
                }),
                None => internal(),
            }
        }
        other => present(other),
    }
}

pub(super) async fn reorder(
    State(app): State<App>,
    Extension(presented): Extension<PresentedCredential>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    const SHAPE: &str = "Send exactly one of {\"position\": an index}, {\"before_id\": an item id} or {\"to_top\": true}, with \"expected_version\": the queue version";
    let build = move || {
        let body = parse::<ReorderSendRequest>(&body, SHAPE)?;
        let place = match (body.position, body.before_id, body.to_top) {
            (Some(index), None, None) => Place::Index(index),
            (None, Some(before), None) => Place::Before(before.trim().to_owned()),
            (None, None, Some(true)) => Place::Top,
            _ => return Err(bad(SHAPE, Some(moves::INVALID_POSITION))),
        };
        Ok(Request::Reorder {
            id: id.trim().to_owned(),
            place,
            expected_version: body.expected_version,
        })
    };
    single(run(&app, presented, apply(build)).await)
}

pub(super) async fn requeue(
    State(app): State<App>,
    Extension(presented): Extension<PresentedCredential>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    const SHAPE: &str = "Send {\"expected_version\": the queue version}, with \"target_printer_id\" for another printer";
    let act = move |writes: &Writes, targets: &dyn SendTargets| {
        let body = match parse::<RequeueSendRequest>(&body, SHAPE) {
            Ok(body) => body,
            Err(refusal) => return Ok(refusal),
        };
        let (id, target) = (
            id.trim().to_owned(),
            body.target_printer_id.map(|id| id.trim().to_owned()),
        );
        // Storage refuses first, so a refused requeue copies nothing. The new
        // item gets its own copy of the file, so removing either item never
        // deletes the other's.
        let item = match writes.apply(Request::RequeueCheck {
            id: id.clone(),
            target_printer_id: target.clone(),
            expected_version: body.expected_version,
        })? {
            Reply::Item(item) => item,
            refusal => return Ok(refusal),
        };
        let staged = match targets.restage(&item)? {
            Restaged::Copied(path) => Some(path),
            Restaged::Missing => None,
            Restaged::Refused { status, detail } => return Err(Refusal(status, detail).into()),
        };
        let reply = writes.apply(Request::Requeue {
            id,
            target_printer_id: target,
            staged: staged.clone(),
            expected_version: body.expected_version,
        });
        let written = match &reply {
            Ok(reply) => matches!(reply, Reply::Moved { .. }),
            Err(error) => may_have_written(error),
        };
        if let Some(path) = staged.filter(|_| !written) {
            targets.discard(&serde_json::json!({ "artifact_path": path }));
        }
        reply
    };
    single(run(&app, presented, act).await)
}

pub(super) async fn undo(
    State(app): State<App>,
    Extension(presented): Extension<PresentedCredential>,
    body: Bytes,
) -> Response {
    const SHAPE: &str = "Send {\"undo_token\": the token a move, reorder or requeue returned}";
    let act = move |writes: &Writes, targets: &dyn SendTargets| {
        let body = match parse::<UndoQueueRequest>(&body, SHAPE) {
            Ok(body) => body,
            Err(refusal) => return Ok(refusal),
        };
        let reply = writes.apply(Request::Undo {
            token: body.undo_token.trim().to_owned(),
        })?;
        if let Reply::Undone { removed, .. } = &reply {
            removed.iter().for_each(|item| targets.discard(item));
        }
        Ok(reply)
    };
    match run(&app, presented, act).await {
        Some(Ok(Reply::Undone { queue, version, .. })) => {
            match queue.iter().map(item).collect::<Option<Vec<_>>>() {
                Some(items) => ok_json(&SendQueue { items, version }),
                None => internal(),
            }
        }
        other => present(other),
    }
}

/// Adds the move DTO schemas and fixtures to the generator input; `queued`
/// is a sample queued item.
#[cfg(feature = "codegen")]
pub(super) fn client_document(
    document: &mut serde_json::Value,
    queued: QueuedSend,
) -> Result<(), serde_json::Error> {
    use serde_json::{Value, json, to_value};
    let dtos = &mut document["dtos"];
    dtos["MoveSendRequest"] = to_value(schemars::schema_for!(MoveSendRequest))?;
    dtos["BulkMoveSendRequest"] = to_value(schemars::schema_for!(BulkMoveSendRequest))?;
    dtos["ReorderSendRequest"] = to_value(schemars::schema_for!(ReorderSendRequest))?;
    dtos["QueueMoveReceipt"] = to_value(schemars::schema_for!(QueueMoveReceipt))?;
    dtos["BulkMoveReceipt"] = to_value(schemars::schema_for!(BulkMoveReceipt))?;
    dtos["RequeueSendRequest"] = to_value(schemars::schema_for!(RequeueSendRequest))?;
    dtos["UndoQueueRequest"] = to_value(schemars::schema_for!(UndoQueueRequest))?;
    let served = |dto: &str, name: &str, value: Value| json!({"dto": dto, "name": name, "value": value, "rust_accepts": true});
    fn request<T: DeserializeOwned>(dto: &str, name: &str, value: Value) -> Value {
        let rust_accepts = serde_json::from_value::<T>(value.clone()).is_ok();
        json!({"dto": dto, "name": name, "value": value, "rust_accepts": rust_accepts})
    }
    let max = 9_007_199_254_740_991_u64;
    let skipped = |id: &str, reason| SkippedSend {
        id: id.into(),
        reason,
    };
    let cases = [
        served(
            "QueueMoveReceipt",
            "moved",
            to_value(QueueMoveReceipt {
                item: queued.clone(),
                version: max,
                undo_token: Some("Ünïcødé 🧵".into()),
            })?,
        ),
        served(
            "BulkMoveReceipt",
            "every-skip",
            to_value(BulkMoveReceipt {
                moved: vec![queued],
                skipped: vec![
                    skipped("a", SkipReason::NotFound),
                    skipped("b", SkipReason::NotQueued),
                    skipped("Ünïcødé 🧵", SkipReason::ProfileMismatch),
                ],
                version: 1,
                undo_token: None,
            })?,
        ),
        request::<MoveSendRequest>(
            "MoveSendRequest",
            "move",
            json!({"target_printer_id": "p-b", "expected_version": max}),
        ),
        request::<MoveSendRequest>(
            "MoveSendRequest",
            "unknown-key",
            json!({"target_printer_id": "p-b", "expected_version": 0, "force": true}),
        ),
        request::<MoveSendRequest>(
            "MoveSendRequest",
            "negative-version",
            json!({"target_printer_id": "p-b", "expected_version": -1}),
        ),
        request::<BulkMoveSendRequest>(
            "BulkMoveSendRequest",
            "bulk",
            json!({"item_ids": ["a", "b"], "target_printer_id": "p-b", "expected_version": 0}),
        ),
        request::<BulkMoveSendRequest>(
            "BulkMoveSendRequest",
            "ids-missing",
            json!({"target_printer_id": "p-b", "expected_version": 0}),
        ),
        request::<ReorderSendRequest>(
            "ReorderSendRequest",
            "position",
            json!({"position": 2, "expected_version": 0}),
        ),
        request::<ReorderSendRequest>(
            "ReorderSendRequest",
            "before",
            json!({"before_id": "a", "expected_version": 0}),
        ),
        request::<ReorderSendRequest>(
            "ReorderSendRequest",
            "top",
            json!({"to_top": true, "expected_version": 0}),
        ),
        request::<ReorderSendRequest>(
            "ReorderSendRequest",
            "version-missing",
            json!({"to_top": true}),
        ),
        request::<RequeueSendRequest>(
            "RequeueSendRequest",
            "own-printer",
            json!({"expected_version": max}),
        ),
        request::<RequeueSendRequest>(
            "RequeueSendRequest",
            "target",
            json!({"target_printer_id": "p-b", "expected_version": 0}),
        ),
        request::<RequeueSendRequest>(
            "RequeueSendRequest",
            "unknown-key",
            json!({"expected_version": 0, "force": true}),
        ),
        request::<UndoQueueRequest>(
            "UndoQueueRequest",
            "undo",
            json!({"undo_token": "Ünïcødé 🧵"}),
        ),
        request::<UndoQueueRequest>("UndoQueueRequest", "token-missing", json!({})),
    ];
    if let Some(fixtures) = document["fixtures"].as_array_mut() {
        fixtures.extend(cases);
    }
    Ok(())
}
