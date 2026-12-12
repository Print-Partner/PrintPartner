//! `POST /printer-send-queue/reflow` (GRE-1015): preview moving queued items
//! off busy or offline printers onto idle printers with the same profile,
//! then apply that preview. Storage checks the credential before the body is
//! parsed, so a missing session is 401 before a bad body is 400.
//!
//! Both modes read printer states from the status watchers' cache and spool
//! weights from Spoolman, never from a printer. Preview writes only the kept
//! preview. Apply moves every planned item, or none when what it read no
//! longer gives the previewed plan, and returns an undo token. Neither
//! dispatches.

use super::{App, internal, ok_json, present, read_error, writes};
use crate::loopback::PresentedCredential;
use axum::{Extension, body::Bytes, extract::State, response::Response};
use pp_storage::{
    read_model::spools::{self, FleetSpoolList},
    send_queue::writes::{
        Reply, Request,
        reflow::{Facts, ReflowMove, ReflowSkip},
    },
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

const SHAPE: &str =
    "Send {\"mode\": \"preview\"} or {\"mode\": \"apply\", \"preview_id\": a preview's id}";

#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReflowRequest {
    // A struct variant, so an unknown key is refused here too.
    Preview {},
    Apply { preview_id: String },
}

/// Reflow's answer, tagged with the request's `mode`.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ReflowResult {
    /// The planned moves, the items that stay with why, and the id Apply
    /// takes. `queue_version` is the version the plan was made at.
    Preview {
        preview_id: String,
        queue_version: u64,
        moves: Vec<ReflowMove>,
        skipped: Vec<ReflowSkip>,
    },
    /// The moves made, the queue version after them, and the token Undo
    /// takes, null when the preview had no moves.
    Apply {
        moves: Vec<ReflowMove>,
        version: u64,
        #[cfg_attr(
            feature = "codegen",
            schemars(with = "pp_storage::build_graph::wire::RequiredNullable<String>")
        )]
        undo_token: Option<String>,
    },
}

pub(super) async fn reflow(
    State(app): State<App>,
    Extension(presented): Extension<PresentedCredential>,
    body: Bytes,
) -> Response {
    let parsed = writes(&app, presented.clone(), move |writes, _| {
        Ok(match writes.apply(Request::Admit)? {
            Reply::Items(_) => serde_json::from_slice::<ReflowRequest>(&body)
                .map_err(|_| super::moves::bad(SHAPE, None)),
            refusal => Err(refusal),
        })
    })
    .await;
    let mode = match parsed {
        Some(Ok(Ok(mode))) => mode,
        Some(Ok(Err(refusal))) => return present(Some(Ok(refusal))),
        Some(Err(error)) => return present(Some(Err(error))),
        None => return internal(),
    };
    let preview_id = match mode {
        ReflowRequest::Apply { preview_id } => Some(preview_id.trim().to_owned()),
        ReflowRequest::Preview {} => None,
    };
    let spool_grams = match grams(&app, presented.clone()).await {
        Ok(grams) => grams,
        Err(response) => return *response,
    };
    let reply = writes(&app, presented, move |writes, targets| {
        let credential = writes.presented.clone().into_credential();
        let ids = writes
            .client
            .reflow_printers(credential, writes.cancelled, writes.wait)?;
        let printers = ids.into_iter().map(|id| {
            let seen = targets.availability(&id);
            (id, seen)
        });
        let facts = Facts {
            printers: printers.collect(),
            spool_grams,
        };
        writes.apply(match preview_id {
            Some(preview_id) => Request::ReflowApply { preview_id, facts },
            None => Request::ReflowPreview { facts },
        })
    })
    .await;
    match reply {
        Some(Ok(Reply::Reflowed(reflow))) => match reflow.preview_id {
            Some(preview_id) => ok_json(&ReflowResult::Preview {
                preview_id,
                queue_version: reflow.version,
                moves: reflow.moves,
                skipped: reflow.skipped,
            }),
            None => ok_json(&ReflowResult::Apply {
                moves: reflow.moves,
                version: reflow.version,
                undo_token: reflow.undo_token,
            }),
        },
        other => present(other),
    }
}

/// Spoolman's remaining grams by the spool id a printer slot stores. A
/// spool with no entry has unknown weight.
async fn grams(
    app: &App,
    presented: PresentedCredential,
) -> Result<HashMap<String, f64>, Box<Response>> {
    let Some(inventory) = app.gate.stock() else {
        return Ok(HashMap::new());
    };
    let reads = app.reads.clone();
    let batch = app
        .gate
        .read(presented, move |credential, cancelled, wait| {
            reads.read_spools(credential, &cancelled, wait)
        })
        .await;
    let inputs = match batch {
        Some(Ok(batch)) => batch.spools,
        Some(Err(error)) => return Err(Box::new(read_error(&error))),
        None => return Err(Box::new(internal())),
    };
    let Some(inputs) = inputs else {
        return Ok(HashMap::new());
    };
    let mut inventories = HashMap::new();
    for integration in spools::integrations_to_read(&inputs) {
        let id = integration.id.clone();
        inventories.insert(id, inventory.read(integration).await);
    }
    Ok(match spools::fleet_spools(&inputs, &inventories) {
        FleetSpoolList::Ready { spools, .. } => spools
            .into_iter()
            .filter_map(|spool| Some((spool.spool_id, spool.remaining_grams? as f64)))
            .collect(),
        FleetSpoolList::ModuleOff { .. } => HashMap::new(),
    })
}

#[cfg(feature = "codegen")]
pub(super) fn client_document(document: &mut serde_json::Value) -> Result<(), serde_json::Error> {
    use pp_storage::send_queue::writes::reflow::SkipCode;
    use serde_json::{Value, json, to_value};
    let dtos = &mut document["dtos"];
    dtos["ReflowRequest"] = to_value(schemars::schema_for!(ReflowRequest))?;
    dtos["ReflowResult"] = to_value(schemars::schema_for!(ReflowResult))?;
    let request = |name: &str, value: Value| {
        let rust_accepts = serde_json::from_value::<ReflowRequest>(value.clone()).is_ok();
        json!({"dto": "ReflowRequest", "name": name, "value": value, "rust_accepts": rust_accepts})
    };
    let served = |name: &str, value: Value| json!({"dto": "ReflowResult", "name": name, "value": value, "rust_accepts": true});
    let moved = || ReflowMove {
        item_id: "Ünïcødé 🧵".into(),
        build_id: Some(9_007_199_254_740_991),
        filename: "層.gcode".into(),
        from_printer_id: "p-a".into(),
        to_printer_id: "p-b".into(),
        reason: "p-a is busy; p-b is idle with the same profile and nozzle size".into(),
    };
    let codes = [
        SkipCode::ProfileMismatch,
        SkipCode::NozzleMismatch,
        SkipCode::PrinterOffline,
        SkipCode::PrinterBusy,
        SkipCode::WrongFilament,
        SkipCode::SpoolTooLight,
    ];
    let skipped = codes
        .into_iter()
        .map(|reason_code| ReflowSkip {
            item_id: "q".into(),
            build_id: None,
            filename: "q.gcode".into(),
            reason_code,
            reason: "Why".into(),
        })
        .collect();
    let cases = [
        served(
            "preview-every-skip",
            to_value(ReflowResult::Preview {
                preview_id: "preview-1".into(),
                queue_version: 9_007_199_254_740_991,
                moves: vec![moved()],
                skipped,
            })?,
        ),
        served(
            "applied",
            to_value(ReflowResult::Apply {
                moves: vec![moved()],
                version: 1,
                undo_token: Some("token".into()),
            })?,
        ),
        served(
            "applied-empty",
            to_value(ReflowResult::Apply {
                moves: Vec::new(),
                version: 0,
                undo_token: None,
            })?,
        ),
        request("preview", json!({"mode": "preview"})),
        request("apply", json!({"mode": "apply", "preview_id": "preview-1"})),
        request("apply-id-missing", json!({"mode": "apply"})),
        request("unknown-mode", json!({"mode": "dispatch"})),
        request("unknown-key", json!({"mode": "preview", "force": true})),
        request(
            "apply-unknown-key",
            json!({"mode": "apply", "preview_id": "p", "force": true}),
        ),
    ];
    if let Some(fixtures) = document["fixtures"].as_array_mut() {
        fixtures.extend(cases);
    }
    Ok(())
}
