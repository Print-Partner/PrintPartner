//! Home Assistant printer proxy (GRE-435), ported from Node's
//! `integrations/adapters/home-assistant.ts`. The network is behind
//! [`HomeAssistantTransport`], which `pp-core` implements with checked DNS.
//! Nothing is retried; the webhook upload never starts a print.

use serde::Serialize;
use serde_json::Value;
use std::{future::Future, pin::Pin};

/// Largest `/api/` or `/api/states/...` reply read.
pub const MAX_METADATA_RESPONSE_BYTES: usize = 1024 * 1024;
/// Largest webhook error reply read.
pub const MAX_ERROR_RESPONSE_BYTES: usize = 64 * 1024;
/// Redirect hops a metadata read follows.
pub const MAX_REDIRECTS: usize = 5;
pub const TEST_TIMEOUT_MS: u64 = 8_000;
pub const STATUS_TIMEOUT_MS: u64 = 10_000;
pub const UPLOAD_TIMEOUT_MS: u64 = 60_000;

/// A Home Assistant integration's config. Deliberately not `Debug`: it
/// holds the token and the webhook id.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct HomeAssistantConfig {
    pub base_url: Option<String>,
    pub token: Option<String>,
    pub entity_id: Option<String>,
    pub webhook_id: Option<String>,
}

impl HomeAssistantConfig {
    /// Reads a stored `config` object as Node does: `base_url ?? baseUrl`,
    /// `token ?? api_key`, `entity_id ?? entityId`, and `webhook_id`. Only
    /// string values count.
    pub fn from_value(config: &Value) -> Self {
        let field = |names: &[&str]| {
            names
                .iter()
                .find_map(|name| config.get(*name).filter(|value| !value.is_null()))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        Self {
            base_url: field(&["base_url", "baseUrl"]),
            token: field(&["token", "api_key"]),
            entity_id: field(&["entity_id", "entityId"]),
            webhook_id: field(&["webhook_id"]),
        }
    }

    fn base(&self) -> Option<String> {
        normalize_base_url(self.base_url.as_deref()?)
    }

    /// The bearer token, or `None` when blank or Node's `****` redaction.
    pub fn bearer(&self) -> Option<&str> {
        let token = self.token.as_deref()?.trim();
        (!token.is_empty() && token != "****").then_some(token)
    }

    fn entity(&self) -> Option<&str> {
        let id = self.entity_id.as_deref()?.trim();
        (!id.is_empty()).then_some(id)
    }
}

/// Trims and strips trailing slashes; `None` when blank.
pub fn normalize_base_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.trim_end_matches('/').to_owned())
}

/// Node's upload name: `/` and `\` become `_`, trimmed, `print.gcode` when empty.
pub fn sanitize_filename(raw: &str) -> String {
    let name = raw.replace(['/', '\\'], "_");
    let name = Some(name.trim()).filter(|name| !name.is_empty());
    name.unwrap_or("print.gcode").to_owned()
}

/// JavaScript's `encodeURIComponent`.
pub fn encode_component(raw: &str) -> String {
    let keep = |b: &u8| b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(b);
    let encode = |b: u8| (keep(&b)).then(|| char::from(b).to_string());
    raw.bytes()
        .map(|b| encode(b).unwrap_or_else(|| format!("%{b:02X}")))
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HostState {
    Printing,
    Paused,
    Complete,
    Error,
    Idle,
    Offline,
    Unknown,
}

/// Node's `mapHaState`.
pub fn map_ha_state(raw: Option<&str>) -> HostState {
    match raw.unwrap_or_default().trim().to_lowercase().as_str() {
        "printing" => HostState::Printing,
        "paused" => HostState::Paused,
        "complete" | "done" | "finished" => HostState::Complete,
        "error" | "failure" => HostState::Error,
        "idle" | "standby" | "ready" => HostState::Idle,
        "unavailable" | "unknown" | "" => HostState::Offline,
        _ => HostState::Unknown,
    }
}

/// Node's `PrinterHostStatus` as this adapter fills it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct HaStatus {
    pub state: HostState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    pub message: String,
}

impl HaStatus {
    pub fn offline(message: impl Into<String>) -> Self {
        Self {
            state: HostState::Offline,
            progress: None,
            filename: None,
            message: message.into(),
        }
    }
}

/// Parses a `GET /api/states/{entity_id}` body as Node's `queryEntityStatus`.
pub fn parse_entity_status(body: &Value) -> HaStatus {
    let raw = body.get("state").and_then(Value::as_str);
    let state = map_ha_state(raw);
    let attrs = body.get("attributes").filter(|a| a.is_object());
    let attr = |name: &str| attrs.and_then(|a| a.get(name));
    let progress = match attr("progress") {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => parse_float(s),
        _ => None,
    }
    .filter(|p| p.is_finite())
    // JavaScript's `Math.round` for values in `0..=100`.
    .map(|p| (p.clamp(0.0, 100.0) + 0.5).floor() as u8);
    let filename = attr("filename")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned);
    let message = match (state, &filename) {
        (HostState::Printing, Some(name)) => format!("Printing {name}"),
        (HostState::Complete, Some(name)) => format!("Complete · {name}"),
        (HostState::Complete, None) => "Complete".to_owned(),
        (HostState::Idle, _) => "Idle".to_owned(),
        (HostState::Offline, _) => raw.unwrap_or("Offline").to_owned(),
        _ => raw.unwrap_or_default().to_owned(),
    };
    HaStatus {
        state,
        progress: progress.filter(|_| matches!(state, HostState::Printing | HostState::Paused)),
        filename,
        message,
    }
}

/// JavaScript's `parseFloat`: the longest leading decimal prefix after
/// leading whitespace. `Infinity` is left out: it is never a progress.
fn parse_float(raw: &str) -> Option<f64> {
    let text = raw.trim_start();
    let numeric = |c: char| c.is_ascii_digit() || "+-.eE".contains(c);
    let end = text.find(|c| !numeric(c)).unwrap_or(text.len());
    let prefix = |at| text[..at].parse::<f64>().ok();
    (1..=end).rev().find_map(prefix)
}

/// One outbound request. `bearer` is sent only to the original origin.
#[derive(Clone)]
pub struct HaRequest {
    pub url: String,
    pub bearer: Option<String>,
    /// A multipart POST body and its content type; `None` for a GET.
    pub post: Option<(String, Vec<u8>)>,
    pub timeout_ms: u64,
    /// Redirect hops to follow; POSTs follow none.
    pub max_redirects: usize,
    /// Largest body read; a longer one is reported as `body: None`.
    pub max_body: usize,
}

/// Whether the request may have reached Home Assistant when it failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HaFailure {
    /// Nothing was sent: bad URL, refused address, or connection refused.
    BeforeRequest,
    /// The request may have been delivered: timeout or a dropped connection.
    Uncertain,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HaReply {
    Http { status: u16, body: Option<Vec<u8>> },
    Failed { kind: HaFailure, detail: String },
}

pub type HaFuture<'a> = Pin<Box<dyn Future<Output = HaReply> + Send + 'a>>;

/// Sends one request and never retries it.
pub trait HomeAssistantTransport: Send + Sync {
    fn request(&self, request: HaRequest) -> HaFuture<'_>;
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TestResult {
    pub ok: bool,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub status: HostState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct UploadResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started: Option<bool>,
    pub message: String,
}

impl UploadResult {
    fn failed(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            remote_path: None,
            started: None,
            message: message.into(),
        }
    }
}

fn get(url: String, config: &HomeAssistantConfig, timeout_ms: u64) -> HaRequest {
    HaRequest {
        url,
        bearer: config.bearer().map(str::to_owned),
        post: None,
        timeout_ms,
        max_redirects: MAX_REDIRECTS,
        max_body: MAX_METADATA_RESPONSE_BYTES,
    }
}

/// A 2xx body as JSON, or the error message Node's bounded reader throws.
fn json_body(body: Option<Vec<u8>>) -> Result<Value, String> {
    let body = body.ok_or("Home Assistant response is too large")?;
    serde_json::from_slice(&body).map_err(|_| "Home Assistant returned invalid JSON".to_owned())
}

fn ok(status: u16) -> bool {
    (200..300).contains(&status)
}

/// Node's `testConnection`.
pub async fn test_connection(
    transport: &dyn HomeAssistantTransport,
    config: &HomeAssistantConfig,
) -> TestResult {
    let fail = |message: String| TestResult { ok: false, message };
    let Some(base) = config.base() else {
        return fail("base_url is required".into());
    };
    if config.bearer().is_none() {
        return fail("token (Long-Lived Access Token) is required".into());
    }
    let request = get(format!("{base}/api/"), config, TEST_TIMEOUT_MS);
    let body = match transport.request(request).await {
        HaReply::Failed { detail, .. } => return fail(detail),
        HaReply::Http { status: 401, .. } => {
            return fail("Unauthorized — check your Long-Lived Access Token".into());
        }
        HaReply::Http { status, .. } if !ok(status) => {
            return fail(format!("Home Assistant returned HTTP {status}"));
        }
        HaReply::Http { body, .. } => match json_body(body) {
            Ok(body) => body,
            Err(message) => return fail(message),
        },
    };
    let version = body.get("version").and_then(Value::as_str);
    let version = version.filter(|v| !v.is_empty());
    let version = version.map(|v| format!(" (HA {v})")).unwrap_or_default();
    let connected = |message: String| TestResult { ok: true, message };
    let Some(eid) = config.entity() else {
        return connected(format!("Connected{version}"));
    };
    let url = format!("{base}/api/states/{}", encode_component(eid));
    match transport.request(get(url, config, TEST_TIMEOUT_MS)).await {
        HaReply::Failed { .. } => {
            connected(format!("Connected{version} (entity '{eid}' unreachable)"))
        }
        HaReply::Http { status: 404, .. } => {
            fail(format!("Connected but entity '{eid}' was not found"))
        }
        HaReply::Http { status, .. } if !ok(status) => connected(format!(
            "Connected{version} (entity check returned HTTP {status})"
        )),
        HaReply::Http { body, .. } => match json_body(body) {
            Ok(body) => {
                let state = body.get("state").and_then(Value::as_str);
                let state = state.unwrap_or("unknown");
                connected(format!("Connected{version} · {eid}: {state}"))
            }
            Err(message) => fail(message),
        },
    }
}

/// Node's `getStatus`: failures become an offline status.
pub async fn get_status(
    transport: &dyn HomeAssistantTransport,
    config: &HomeAssistantConfig,
) -> HaStatus {
    let Some(base) = config.base() else {
        return HaStatus::offline("base_url is required");
    };
    let Some(eid) = config.entity() else {
        return HaStatus::offline("entity_id is required");
    };
    if config.bearer().is_none() {
        return HaStatus::offline("token is required");
    }
    let url = format!("{base}/api/states/{}", encode_component(eid));
    match transport.request(get(url, config, STATUS_TIMEOUT_MS)).await {
        HaReply::Failed { detail, .. } => HaStatus::offline(detail),
        HaReply::Http { status: 404, .. } => {
            HaStatus::offline(format!("Entity '{eid}' not found in Home Assistant"))
        }
        HaReply::Http { status, .. } if !ok(status) => {
            HaStatus::offline(format!("Home Assistant returned HTTP {status}"))
        }
        HaReply::Http { body, .. } => match json_body(body) {
            Ok(body) => parse_entity_status(&body),
            Err(message) => HaStatus::offline(message),
        },
    }
}

/// Node's `listDevices`: the configured entity, or nothing.
pub async fn list_devices(
    transport: &dyn HomeAssistantTransport,
    config: &HomeAssistantConfig,
) -> Vec<Device> {
    if config.base().is_none() || config.bearer().is_none() {
        return Vec::new();
    }
    let Some(eid) = config.entity() else {
        return Vec::new();
    };
    let status = get_status(transport, config).await;
    vec![Device {
        id: eid.to_owned(),
        name: format!("Home Assistant · {eid}"),
        kind: "home_assistant",
        status: status.state,
    }]
}

/// A `multipart/form-data` body with a `file` part and a `filename` field.
pub fn multipart(boundary: &str, filename: &str, bytes: &[u8]) -> (String, Vec<u8>) {
    let quoted = filename.replace('"', "%22");
    let quoted = quoted.replace('\r', "%0D").replace('\n', "%0A");
    let disposition = "Content-Disposition: form-data; name=";
    let head = format!(
        "--{boundary}\r\n{disposition}\"file\"; filename=\"{quoted}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
    );
    let tail = format!(
        "\r\n--{boundary}\r\n{disposition}\"filename\"\r\n\r\n{quoted}\r\n--{boundary}--\r\n"
    );
    let body = [head.as_bytes(), bytes, tail.as_bytes()].concat();
    (format!("multipart/form-data; boundary={boundary}"), body)
}

/// Node's `uploadFile`: POSTs the file to `/api/webhook/{webhook_id}` with
/// no `Authorization` header, follows no redirect, never starts a print and
/// never retries.
pub async fn upload_file(
    transport: &dyn HomeAssistantTransport,
    config: &HomeAssistantConfig,
    bytes: &[u8],
    filename: &str,
) -> UploadResult {
    let Some(base) = config.base() else {
        return UploadResult::failed("base_url is required");
    };
    let webhook = config.webhook_id.as_deref().map(str::trim).unwrap_or("");
    if webhook.is_empty() {
        return UploadResult::failed(
            "webhook_id is required for file uploads to Home Assistant. \
             Create a webhook automation in HA and set webhook_id.",
        );
    }
    let name = sanitize_filename(filename);
    let boundary = format!("----PrintPartnerHA{:032x}", rand::random::<u128>());
    let request = HaRequest {
        url: format!("{base}/api/webhook/{}", encode_component(webhook)),
        bearer: None,
        post: Some(multipart(&boundary, &name, bytes)),
        timeout_ms: UPLOAD_TIMEOUT_MS,
        max_redirects: 0,
        max_body: MAX_ERROR_RESPONSE_BYTES,
    };
    match transport.request(request).await {
        HaReply::Failed {
            kind: HaFailure::Uncertain,
            detail,
        } => UploadResult::failed(format!(
            "{detail}; Home Assistant may have received {name}. Check the automation before sending again."
        )),
        HaReply::Failed { detail, .. } => UploadResult::failed(detail),
        HaReply::Http { status, body } if !ok(status) => {
            let text = String::from_utf8_lossy(&body.unwrap_or_default()).into_owned();
            let text: String = text.chars().take(200).collect();
            let text = Some(text).filter(|t| !t.is_empty());
            let text = text.map(|t| format!(": {t}")).unwrap_or_default();
            UploadResult::failed(format!("HA webhook returned HTTP {status}{text}"))
        }
        HaReply::Http { .. } => UploadResult {
            ok: true,
            message: format!("Sent {name} to Home Assistant webhook"),
            remote_path: Some(name),
            started: Some(false),
        },
    }
}
