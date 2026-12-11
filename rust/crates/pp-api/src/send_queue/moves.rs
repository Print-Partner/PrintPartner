//! Move, Bulk move and Reorder (GRE-1029). Storage checks the credential
//! before a bad body is answered, so a missing or wrong session is always
//! 401. Each call is one writer transaction that never dispatches.

use super::{App, internal, ok_json, present, refused, writes};
use crate::{accepted::failure, loopback::PresentedCredential};
use axum::{
    Extension,
    body::Bytes,
    extract::{Path, State},
    http::StatusCode,
    response::Response,
};
use pp_storage::{
    read_model::farm::QueuedSend,
    send_queue::writes::{
        Reply, Request,
        moves::{self, Place},
    },
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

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

/// Move and Reorder: the item as it now is and the queue version.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct QueueMoveReceipt {
    pub item: QueuedSend,
    pub version: u64,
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
}

fn parse<T: DeserializeOwned>(body: &[u8], shape: &'static str) -> Result<T, &'static str> {
    serde_json::from_slice(body).map_err(|_| shape)
}

/// Runs `request`, or for a bad body checks the credential and answers 400.
async fn run(
    app: &App,
    presented: PresentedCredential,
    request: Result<Request, &'static str>,
) -> Option<anyhow::Result<Result<Reply, &'static str>>> {
    writes(app, presented, move |writes, _| match request {
        Ok(request) => writes.apply(request).map(Ok),
        Err(detail) => writes.apply(Request::Admit).map(|_| Err(detail)),
    })
    .await
}

fn bad(detail: &'static str) -> Response {
    failure(StatusCode::BAD_REQUEST, detail)
}

fn item(item: &serde_json::Value) -> Option<QueuedSend> {
    QueuedSend::from_item(item)
}

/// One item's receipt; a skip is that item's refusal.
fn single(reply: Option<anyhow::Result<Result<Reply, &'static str>>>) -> Response {
    match reply {
        Some(Ok(Err(detail))) => bad(detail),
        Some(Ok(Ok(Reply::Moved {
            moved,
            skipped,
            version,
        }))) => match (skipped.first(), moved.first().and_then(item)) {
            (Some((_, code)), _) => match moves::refusal(code) {
                Reply::Refused {
                    status,
                    detail,
                    code,
                } => refused(status, detail, code),
                _ => internal(),
            },
            (None, Some(item)) => ok_json(&QueueMoveReceipt { item, version }),
            (None, None) => internal(),
        },
        Some(Ok(Ok(other))) => present(Some(Ok(other))),
        Some(Err(error)) => present(Some(Err(error))),
        None => internal(),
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
    let request = parse::<MoveSendRequest>(&body, MOVE_SHAPE).map(|body| Request::Move {
        ids: vec![id.trim().to_owned()],
        target_printer_id: body.target_printer_id.trim().to_owned(),
        expected_version: body.expected_version,
    });
    single(run(&app, presented, request).await)
}

pub(super) async fn move_items(
    State(app): State<App>,
    Extension(presented): Extension<PresentedCredential>,
    body: Bytes,
) -> Response {
    const SHAPE: &str = "Send {\"item_ids\": 1 to 200 item ids, \"target_printer_id\": a printer id, \"expected_version\": the queue version}";
    let request = parse::<BulkMoveSendRequest>(&body, SHAPE).and_then(|body| {
        let mut ids: Vec<String> = Vec::new();
        for id in body.item_ids.iter().map(|id| id.trim()) {
            if !ids.iter().any(|known| known == id) {
                ids.push(id.to_owned());
            }
        }
        let fits = (1..=MAX_ITEMS).contains(&ids.len()) && ids.iter().all(|id| !id.is_empty());
        fits.then(|| Request::Move {
            ids,
            target_printer_id: body.target_printer_id.trim().to_owned(),
            expected_version: body.expected_version,
        })
        .ok_or(SHAPE)
    });
    match run(&app, presented, request).await {
        Some(Ok(Err(detail))) => bad(detail),
        Some(Ok(Ok(Reply::Moved {
            moved,
            skipped,
            version,
        }))) => {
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
                }),
                None => internal(),
            }
        }
        Some(Ok(Ok(other))) => present(Some(Ok(other))),
        Some(Err(error)) => present(Some(Err(error))),
        None => internal(),
    }
}

pub(super) async fn reorder(
    State(app): State<App>,
    Extension(presented): Extension<PresentedCredential>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    const SHAPE: &str = "Send exactly one of {\"position\": an index}, {\"before_id\": an item id} or {\"to_top\": true}, with \"expected_version\": the queue version";
    let request = parse::<ReorderSendRequest>(&body, SHAPE).and_then(|body| {
        let place = match (body.position, body.before_id, body.to_top) {
            (Some(index), None, None) => Place::Index(index),
            (None, Some(before), None) => Place::Before(before.trim().to_owned()),
            (None, None, Some(true)) => Place::Top,
            _ => return Err(SHAPE),
        };
        Ok(Request::Reorder {
            id: id.trim().to_owned(),
            place,
            expected_version: body.expected_version,
        })
    });
    single(run(&app, presented, request).await)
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
    ];
    if let Some(fixtures) = document["fixtures"].as_array_mut() {
        fixtures.extend(cases);
    }
    Ok(())
}
