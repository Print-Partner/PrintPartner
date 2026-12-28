//! An explicit, credential-free check of one address. Never poll a saved
//! connection, fetch job details, or update the Farm status cache here.
use super::{Driver, Host, Lookup, client, limited, local_url};
use crate::error::{Error, Result, ensure};
use axum::{
    Json,
    extract::{Path, State as App},
    http::HeaderMap,
};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;
use tokio::time::timeout;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Address {
    endpoint: String,
}

// The review screen accepts typed addresses as well as discovery results.
// Canonicalize with the same rules as configure, without contacting the device.
pub async fn review_address(
    App(host): App<Host>,
    h: HeaderMap,
    Json(q): Json<Address>,
) -> Result<Json<Address>> {
    host.owner(&h)?;
    super::enabled(&*host.store()?)?;
    Ok(Json(Address {
        endpoint: local_url(&q.endpoint)?.origin().ascii_serialization(),
    }))
}

#[derive(Serialize)]
pub struct Check {
    endpoint: String,
    driver: Driver,
    #[serde(flatten)]
    outcome: Outcome,
}

#[derive(Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
enum Outcome {
    Status {
        state: String,
        version: Option<String>,
        nozzle_mm: Option<f64>,
    },
    LoginRequired,
    Unreachable,
    Mismatch,
    Unavailable,
}

fn label(raw: &Value) -> Option<String> {
    let value = raw.as_str()?.trim();
    (!value.is_empty() && value.len() <= 96 && !value.chars().any(char::is_control))
        .then(|| value.to_owned())
}

fn diameter(raw: &Value) -> Option<f64> {
    raw.as_f64()
        .or_else(|| raw.as_str()?.parse().ok())
        .filter(|v| (0.05..=5.0).contains(v))
}

async fn metadata(http: &Client, endpoint: &str, path: &str) -> Option<Value> {
    // Older firmware may support status alone. Never delay a valid status
    // indefinitely or mistake missing metadata for an offline device.
    timeout(Duration::from_millis(1200), async {
        let reply = http.get(format!("{endpoint}{path}")).send().await.ok()?;
        let body = limited(reply, 128 * 1024).await.ok()?;
        serde_json::from_slice(&body).ok()
    })
    .await
    .ok()
    .flatten()
}

async fn check(http: &Client, endpoint: &str, driver: Driver) -> Result<Outcome> {
    let path = match driver {
        Driver::PrusaLink => "/api/v1/status",
        Driver::Moonraker => "/printer/objects/query?print_stats&configfile=settings",
        _ => {
            return Err(Error::Invalid(
                "Choose PrusaLink or Moonraker to check an address.".into(),
            ));
        }
    };
    let Ok(reply) = http.get(format!("{endpoint}{path}")).send().await else {
        return Ok(Outcome::Unreachable);
    };
    match reply.status().as_u16() {
        401 | 403 => return Ok(Outcome::LoginRequired),
        404 => return Ok(Outcome::Mismatch),
        200 => {}
        _ => return Ok(Outcome::Unavailable),
    }
    let body = match limited(reply, 2 * 1024 * 1024).await {
        Ok(body) => body,
        Err(Error::Provider(e)) if e.is_timeout() => return Ok(Outcome::Unreachable),
        Err(_) => return Ok(Outcome::Unavailable),
    };
    let Ok(data) = serde_json::from_slice::<Value>(&body) else {
        return Ok(Outcome::Mismatch);
    };
    let (state, version, nozzle_mm) = if driver == Driver::Moonraker {
        let status = &data["result"]["status"];
        let Some(state) = label(&status["print_stats"]["state"]) else {
            return Ok(Outcome::Mismatch);
        };
        let version = metadata(http, endpoint, "/printer/info")
            .await
            .and_then(|v| label(&v["result"]["software_version"]));
        let nozzle = diameter(&status["configfile"]["settings"]["extruder"]["nozzle_diameter"]);
        (state, version, nozzle)
    } else {
        let Some(state) = label(&data["printer"]["state"]) else {
            return Ok(Outcome::Mismatch);
        };
        let (version, info) = tokio::join!(
            metadata(http, endpoint, "/api/version"),
            metadata(http, endpoint, "/api/v1/info")
        );
        let version = version.and_then(|v| label(&v["firmware"]).or_else(|| label(&v["api"])));
        let nozzle = info.and_then(|v| diameter(&v["nozzle_diameter"]));
        (state, version, nozzle)
    };
    Ok(Outcome::Status {
        state,
        version,
        nozzle_mm,
    })
}

pub async fn identify(
    App(host): App<Host>,
    h: HeaderMap,
    Path(target): Path<Lookup>,
    Json(q): Json<Address>,
) -> Result<Json<Check>> {
    let driver = target.driver(&*host.store()?, &h)?;
    let endpoint = local_url(&q.endpoint)?.origin().ascii_serialization();
    let http = client(4)?;
    let outcome = timeout(Duration::from_secs(6), check(&http, &endpoint, driver))
        .await
        .unwrap_or(Ok(Outcome::Unreachable))?;
    ensure(
        target.driver(&*host.store()?, &h)? == driver,
        "The printer changed. Reopen its connection.",
    )?;
    Ok(Json(Check {
        endpoint,
        driver,
        outcome,
    }))
}
