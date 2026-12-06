//! T-18 Pairing and Devices (GRE-350) routes on `auth_router`; see
//! `docs/pairing-and-devices.md`. Codes and session tokens never reach logs
//! or error bodies.

use super::{
    http::{App, invoke},
    wire::{self, Failure},
};
use axum::{
    Json,
    extract::{ConnectInfo, Path, State, rejection::JsonRejection},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use pp_storage::auth::{
    Outcome, Request, Secret,
    pairing::{CODE_TTL_SECONDS, DeviceMetadata, Redemption},
};
use serde_json::{Value, json};
use std::net::SocketAddr;

const UNEXPECTED: Failure = Failure(
    StatusCode::INTERNAL_SERVER_ERROR,
    "Authentication unavailable",
);
const DEVICE_NAME_CHARS: usize = 64;
const USER_AGENT_CHARS: usize = 256;

fn private(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn clipped(value: Option<&str>, limit: usize) -> Option<String> {
    let value: String = value?.trim().chars().take(limit).collect();
    (!value.is_empty()).then_some(value)
}

pub(super) async fn create(
    State(app): State<App>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let session = wire::session(&headers)?;
    let Outcome::PairingCode { code, expires_at } =
        invoke(&app.auth, Request::CreatePairingCode { session }).await?
    else {
        return Err(UNEXPECTED);
    };
    // The guard admits an unsafe request only with the exact expected Origin.
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .unwrap_or(app.config.origin.as_str());
    let qr_url = format!("{origin}/login#pairing-code={}", code.expose());
    Ok(private(
        (
            StatusCode::CREATED,
            Json(json!({
                "code": code.expose(),
                "qr_url": qr_url,
                "expires_at": expires_at,
                "ttl_seconds": CODE_TTL_SECONDS,
            })),
        )
            .into_response(),
    ))
}

pub(super) async fn redeem(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    input: Result<Json<Value>, JsonRejection>,
) -> Result<Response, Failure> {
    let Ok(Json(value)) = input else {
        return Err(Failure(StatusCode::BAD_REQUEST, "Invalid JSON body"));
    };
    let code = value["code"].as_str().unwrap_or("").trim().to_owned();
    if code.is_empty() {
        return Err(Failure(StatusCode::BAD_REQUEST, "Pairing code is required"));
    }
    let device = DeviceMetadata {
        device_name: clipped(value["device_name"].as_str(), DEVICE_NAME_CHARS),
        user_agent: clipped(
            headers
                .get(header::USER_AGENT)
                .and_then(|value| value.to_str().ok()),
            USER_AGENT_CHARS,
        ),
    };
    let outcome = invoke(
        &app.auth,
        Request::RedeemPairingCode {
            code: Secret::new(code),
            source: peer.ip().to_canonical().to_string(),
            device,
        },
    )
    .await?;
    match outcome {
        Outcome::Redeemed(Redemption::Paired {
            user,
            token,
            device,
        }) => {
            let mut response = wire::json_response(json!({
                "user": wire::public_user(user),
                "device": device,
            }));
            wire::set_cookie(
                &mut response,
                "pp_session",
                token.expose(),
                1209600,
                app.config.transport,
            );
            Ok(private(response))
        }
        Outcome::Redeemed(Redemption::RateLimited) => Err(Failure(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many pairing attempts; try again later",
        )),
        _ => Err(Failure(
            StatusCode::UNAUTHORIZED,
            "Invalid or expired pairing code",
        )),
    }
}

pub(super) async fn devices(
    State(app): State<App>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let Outcome::Devices(devices) = invoke(
        &app.auth,
        Request::ListDevices {
            session: wire::session(&headers)?,
        },
    )
    .await?
    else {
        return Err(UNEXPECTED);
    };
    Ok(private(wire::json_response(
        json!({"total": devices.len(), "devices": devices}),
    )))
}

pub(super) async fn revoke(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, Failure> {
    match invoke(
        &app.auth,
        Request::RevokeDevice {
            session: wire::session(&headers)?,
            device_id: id,
        },
    )
    .await?
    {
        Outcome::Changed(true) => Ok(wire::json_response(json!({"success": true}))),
        _ => Err(Failure(StatusCode::NOT_FOUND, "Device not found")),
    }
}
