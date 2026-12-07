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
    pairing::{CODE_TTL_SECONDS, Device, DeviceMetadata, Redemption},
};
use serde::Serialize;
use serde_json::Value;
use std::net::SocketAddr;

#[cfg(feature = "codegen")]
type Nullable = pp_storage::build_graph::wire::RequiredNullable<String>;

/// The client contract's view of [`Device`]; every member is always sent.
#[cfg(feature = "codegen")]
#[derive(Serialize, serde::Deserialize, schemars::JsonSchema)]
#[schemars(rename = "Device")]
pub(crate) struct DeviceSchema {
    id: String,
    #[schemars(with = "Nullable")]
    device_name: Option<String>,
    #[schemars(with = "Nullable")]
    user_agent: Option<String>,
    provider: String,
    #[schemars(with = "Nullable")]
    created_at: Option<String>,
    #[schemars(with = "Nullable")]
    last_seen_at: Option<String>,
    #[schemars(with = "Nullable")]
    paired_at: Option<String>,
    expires_at: String,
    current: bool,
}

/// `POST /auth/pairing-codes` 201 body.
#[derive(Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub(crate) struct PairingCode {
    pub code: String,
    pub qr_url: String,
    pub expires_at: String,
    pub ttl_seconds: i64,
}

/// `POST /auth/pairing-codes/redeem` 200 body; the session is the
/// `pp_session` cookie.
#[derive(Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub(crate) struct PairedDevice {
    pub user: wire::PublicUser,
    #[cfg_attr(feature = "codegen", schemars(with = "DeviceSchema"))]
    pub device: Device,
}

/// `GET /settings/devices` 200 body.
#[derive(Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub(crate) struct DeviceList {
    pub total: usize,
    #[cfg_attr(feature = "codegen", schemars(with = "Vec<DeviceSchema>"))]
    pub devices: Vec<Device>,
}

/// `DELETE /settings/devices/{id}` 200 body.
#[derive(Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub(crate) struct DeviceRevoked {
    pub success: bool,
}

/// `POST /auth/pairing-codes/redeem` body, as the handler reads it. Only the
/// client contract uses this type.
#[cfg(feature = "codegen")]
#[derive(serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RedeemPairingCode {
    pub code: String,
    #[serde(default)]
    pub device_name: Option<String>,
}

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
    admission: Option<axum::Extension<crate::NetworkAdmission>>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let session = wire::session(&headers)?;
    let Outcome::PairingCode { code, expires_at } =
        invoke(&app.auth, Request::CreatePairingCode { session }).await?
    else {
        return Err(UNEXPECTED);
    };
    // The guard admits an unsafe request only with the expected Origin.
    let origin = admission
        .as_deref()
        .map(|value| value.origin.as_str())
        .or_else(|| {
            headers
                .get(header::ORIGIN)
                .and_then(|value| value.to_str().ok())
        })
        .unwrap_or(app.config.origin.as_str());
    let qr_url = format!("{origin}/login#pairing-code={}", code.expose());
    Ok(private(
        (
            StatusCode::CREATED,
            Json(PairingCode {
                code: code.expose().to_owned(),
                qr_url,
                expires_at,
                ttl_seconds: CODE_TTL_SECONDS,
            }),
        )
            .into_response(),
    ))
}

pub(super) async fn redeem(
    State(app): State<App>,
    admission: Option<axum::Extension<crate::NetworkAdmission>>,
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
            let mut response = Json(PairedDevice {
                user: wire::public_user(user),
                device: *device,
            })
            .into_response();
            wire::set_cookie(
                &mut response,
                "pp_session",
                token.expose(),
                1209600,
                super::http::cookie_transport(app.config.transport, admission.as_deref()),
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
    Ok(private(
        Json(DeviceList {
            total: devices.len(),
            devices,
        })
        .into_response(),
    ))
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
        Outcome::Changed(true) => {
            app.config.revoked();
            Ok(Json(DeviceRevoked { success: true }).into_response())
        }
        _ => Err(Failure(StatusCode::NOT_FOUND, "Device not found")),
    }
}
