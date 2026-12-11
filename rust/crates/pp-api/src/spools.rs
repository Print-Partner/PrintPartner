//! `GET /api/v2/spools`: Fleet Spools (GRE-2226). Storage proves the
//! credential and reads the Spoolman Module state, the Spoolman integrations
//! and the printers' stored slots in one transaction. Only then is each
//! enabled integration's inventory read, once, through the configured
//! [`crate::accepted::InventoryReader`]. With the Module off it answers 200
//! `module_off` and makes no outbound call. It only reads: nothing reserves,
//! deducts or assigns a spool.

use crate::accepted::{App, failure, internal, json_response};
use axum::{extract::State, http::StatusCode, response::Response};
use pp_storage::read_model::spools;
use std::collections::HashMap;

pub(crate) async fn list(State(app): State<App>, request: axum::extract::Request) -> Response {
    let Some(inventory) = app.gate.stock() else {
        return failure(StatusCode::NOT_FOUND, "Not Found");
    };
    let read = app
        .read(request, |client, credential, cancelled, wait| {
            client.read_spools(credential, cancelled, wait)
        })
        .await;
    let (mut batch, head) = match read {
        Ok(read) => read,
        Err(response) => return *response,
    };
    let Some(inputs) = batch.spools.take() else {
        return internal();
    };
    let mut inventories = HashMap::new();
    for integration in spools::integrations_to_read(&inputs) {
        let id = integration.id.clone();
        inventories.insert(id, inventory.read(integration).await);
    }
    match serde_json::to_value(spools::fleet_spools(&inputs, &inventories)) {
        Ok(body) => json_response(StatusCode::OK, &body, head),
        Err(_) => internal(),
    }
}
