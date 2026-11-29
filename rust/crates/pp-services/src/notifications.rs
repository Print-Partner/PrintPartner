//! Outbound notification policy, validation, signing, redaction and outcome
//! classification (GRE-436). Off by default; Home Assistant outbound targets
//! carry `AutomationPurpose::OutboundNotification` with no printer `Send` role.

pub mod digest;

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::Sha256;
use std::{fmt, future::Future, net::IpAddr, pin::Pin};
use url::Url;

pub const MAX_URL_BYTES: usize = 2048;
pub const MAX_WEBHOOK_ID_BYTES: usize = 256;
pub const MAX_SECRET_BYTES: usize = 4096;
pub const DEFAULT_TIMEOUT_MS: u64 = 10_000;
pub const DEFAULT_MAX_REDIRECTS: usize = 5;
pub const REDACTED: &str = "[REDACTED]";

const DISCORD_HOSTS: [&str; 6] = [
    "discord.com",
    "discordapp.com",
    "ptb.discord.com",
    "canary.discord.com",
    "ptb.discordapp.com",
    "canary.discordapp.com",
];

const SENSITIVE_FIELDS: [&str; 12] = [
    "secret",
    "token",
    "password",
    "api_key",
    "apikey",
    "authorization",
    "webhook_url",
    "webhook_id",
    "pat",
    "cookie",
    "signature",
    "credential",
];

const SPECIAL_IPV4: &[([u8; 4], u32)] = &[
    ([0, 0, 0, 0], 8),
    ([100, 64, 0, 0], 10),
    ([169, 254, 0, 0], 16),
    ([192, 0, 0, 0], 24),
    ([192, 0, 2, 0], 24),
    ([192, 31, 196, 0], 24),
    ([192, 52, 193, 0], 24),
    ([192, 88, 99, 0], 24),
    ([192, 175, 48, 0], 24),
    ([198, 18, 0, 0], 15),
    ([198, 51, 100, 0], 24),
    ([203, 0, 113, 0], 24),
    ([224, 0, 0, 0], 3),
];

const SPECIAL_IPV6: &[([u16; 8], u32)] = &[
    ([0x2001, 0, 0, 0, 0, 0, 0, 0], 23),
    ([0x2001, 0x0db8, 0, 0, 0, 0, 0, 0], 32),
    ([0x2002, 0, 0, 0, 0, 0, 0, 0], 16),
    ([0x2620, 0x004f, 0x8000, 0, 0, 0, 0, 0], 48),
    ([0x3fff, 0, 0, 0, 0, 0, 0, 0], 20),
];

/// Supported outbound notification event identifiers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum NotificationEvent {
    #[serde(rename = "job.done")]
    JobDone,
    #[serde(rename = "job.error")]
    JobError,
    #[serde(rename = "source.synced")]
    SourceSynced,
    #[serde(rename = "source.updated")]
    SourceUpdated,
    #[serde(rename = "source.sync_failed")]
    SourceSyncFailed,
    #[serde(rename = "source.update_available")]
    SourceUpdateAvailable,
    #[serde(rename = "print.verified")]
    PrintVerified,
    #[serde(rename = "print.rejected")]
    PrintRejected,
    #[serde(rename = "plan.exported")]
    PlanExported,
}

impl NotificationEvent {
    pub const ALL: [Self; 9] = [
        Self::JobDone,
        Self::JobError,
        Self::SourceSynced,
        Self::SourceUpdated,
        Self::SourceSyncFailed,
        Self::SourceUpdateAvailable,
        Self::PrintVerified,
        Self::PrintRejected,
        Self::PlanExported,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::JobDone => "job.done",
            Self::JobError => "job.error",
            Self::SourceSynced => "source.synced",
            Self::SourceUpdated => "source.updated",
            Self::SourceSyncFailed => "source.sync_failed",
            Self::SourceUpdateAvailable => "source.update_available",
            Self::PrintVerified => "print.verified",
            Self::PrintRejected => "print.rejected",
            Self::PlanExported => "plan.exported",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|e| e.as_str() == raw)
    }

    pub fn default_events() -> Vec<Self> {
        vec![Self::JobDone, Self::JobError]
    }
}

/// Network policy applied to an outbound notification target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetworkPolicy {
    PublicOnly,
    AllowPrivateLan,
}

/// Purpose tag distinguishing outbound notification automation from printer sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutomationPurpose {
    OutboundNotification,
}

/// Opaque secret string whose `Debug` output always prints `[REDACTED]`.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

/// Validation failure for notification target URLs, secrets, and webhook IDs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ValidationError {
    Empty(&'static str),
    TooLong(&'static str),
    InvalidUrl(&'static str),
    InvalidSecret,
    HasCredentials,
    PrivateTargetDenied,
    ProhibitedAddress,
    InvalidDiscordWebhook,
    InvalidHomeAssistantWebhookId,
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty(field) => write!(f, "{field} must not be empty"),
            Self::TooLong(field) => write!(f, "{field} is too long"),
            Self::InvalidUrl(field) => write!(f, "{field} must be an http or https URL"),
            Self::InvalidSecret => f.write_str("secret must not contain control characters"),
            Self::HasCredentials => f.write_str("URL must not contain a username or password"),
            Self::PrivateTargetDenied => {
                f.write_str("URL points to a private or loopback host while LAN targets are off")
            }
            Self::ProhibitedAddress => f.write_str("URL points to a prohibited address"),
            Self::InvalidDiscordWebhook => f.write_str(
                "Webhook URL must look like https://discord.com/api/webhooks/<id>/<token>",
            ),
            Self::InvalidHomeAssistantWebhookId => {
                f.write_str("Home Assistant webhook_id is invalid")
            }
        }
    }
}

impl std::error::Error for ValidationError {}

/// Failure constructing an HMAC-SHA256 webhook signature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SigningError;

impl fmt::Display for SigningError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Invalid webhook signing key")
    }
}

impl std::error::Error for SigningError {}

/// Returns `true` when `ip` is forbidden under the given LAN permission setting.
pub fn is_prohibited_ip(ip: IpAddr, allow_private: bool) -> bool {
    match ip {
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_prohibited_ip(IpAddr::V4(v4), allow_private);
            }
            let metadata = std::net::Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254);
            let first = v6.segments()[0];
            if v6 == metadata {
                return true;
            }
            if v6.is_loopback() || (first & 0xfe00 == 0xfc00) {
                return !allow_private;
            }
            let address = u128::from(v6);
            first & 0xe000 != 0x2000
                || SPECIAL_IPV6.iter().any(|(base, prefix)| {
                    let mask = u128::MAX << (128 - *prefix);
                    address & mask == u128::from(std::net::Ipv6Addr::from(*base))
                })
        }
        IpAddr::V4(v4) => {
            if v4.is_private() || v4.is_loopback() {
                return !allow_private;
            }
            let address = u32::from(v4);
            SPECIAL_IPV4.iter().any(|(base, prefix)| {
                let mask = u32::MAX << (32 - *prefix);
                address & mask == u32::from_be_bytes(*base)
            })
        }
    }
}

/// Validates a generic HTTP(S) webhook URL against syntax, credential, and IP policy.
pub fn validate_webhook_url(raw: &str, allow_private: bool) -> Result<Url, ValidationError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ValidationError::Empty("url"));
    }
    if trimmed.len() > MAX_URL_BYTES {
        return Err(ValidationError::TooLong("url"));
    }
    if trimmed.contains(|c: char| c.is_whitespace() || c.is_control()) {
        return Err(ValidationError::InvalidUrl("url"));
    }
    let parsed = Url::parse(trimmed).map_err(|_| ValidationError::InvalidUrl("url"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(ValidationError::InvalidUrl("url"));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(ValidationError::HasCredentials);
    }
    let host = parsed
        .host_str()
        .map(|h| h.trim_matches(['[', ']']))
        .filter(|h| !h.is_empty())
        .ok_or(ValidationError::InvalidUrl("url"))?;
    if let Ok(ip) = host.parse::<IpAddr>()
        && is_prohibited_ip(ip, allow_private)
    {
        return Err(if is_prohibited_ip(ip, true) {
            ValidationError::ProhibitedAddress
        } else {
            ValidationError::PrivateTargetDenied
        });
    }
    Ok(parsed)
}

/// Validates a public HTTPS Discord webhook URL (`https://<discord-host>/api/webhooks/<id>/<token>`).
pub fn validate_discord_webhook_url(raw: &str) -> Result<Url, ValidationError> {
    let parsed = validate_webhook_url(raw.trim(), false)?;
    let host = parsed
        .host_str()
        .ok_or(ValidationError::InvalidDiscordWebhook)?;
    if parsed.scheme() != "https"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || !DISCORD_HOSTS.contains(&host)
    {
        return Err(ValidationError::InvalidDiscordWebhook);
    }
    let rest = parsed
        .path()
        .strip_prefix("/api/webhooks/")
        .ok_or(ValidationError::InvalidDiscordWebhook)?;
    let (id, tok) = rest
        .strip_suffix('/')
        .unwrap_or(rest)
        .split_once('/')
        .ok_or(ValidationError::InvalidDiscordWebhook)?;
    if id.is_empty()
        || !id.bytes().all(|b| b.is_ascii_digit())
        || tok.trim().is_empty()
        || tok.contains(['/', '?', '#', '\\'])
        || tok.contains(REDACTED)
        || tok.chars().any(char::is_control)
    {
        return Err(ValidationError::InvalidDiscordWebhook);
    }
    Ok(parsed)
}

/// Trims and validates an optional webhook signing secret.
pub fn validate_secret(raw: Option<&str>) -> Result<Option<Secret>, ValidationError> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if trimmed.len() > MAX_SECRET_BYTES {
        return Err(ValidationError::TooLong("secret"));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(ValidationError::InvalidSecret);
    }
    Ok(Some(Secret::new(trimmed)))
}

/// Validated Home Assistant webhook destination tagged for outbound notifications only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HomeAssistantTarget {
    pub webhook_url: Url,
    pub purpose: AutomationPurpose,
}

/// Validates a Home Assistant base URL and `webhook_id`, allowing LAN targets.
pub fn validate_home_assistant_target(
    base_url: &str,
    webhook_id: &str,
) -> Result<HomeAssistantTarget, ValidationError> {
    let mut webhook_url = validate_webhook_url(base_url, true)?;
    let id = webhook_id.trim();
    if id.is_empty() {
        return Err(ValidationError::Empty("webhook_id"));
    }
    if id.len() > MAX_WEBHOOK_ID_BYTES {
        return Err(ValidationError::TooLong("webhook_id"));
    }
    if id.contains(['/', '\\', '?', '#']) || id.chars().any(char::is_control) {
        return Err(ValidationError::InvalidHomeAssistantWebhookId);
    }
    webhook_url
        .path_segments_mut()
        .map_err(|_| ValidationError::InvalidUrl("base_url"))?
        .pop_if_empty()
        .extend(["api", "webhook", id]);
    Ok(HomeAssistantTarget {
        webhook_url,
        purpose: AutomationPurpose::OutboundNotification,
    })
}

/// Computes `sha256=<hex>` over `body` with `secret` using HMAC-SHA256.
pub fn sign_webhook_payload(body: &[u8], secret: &str) -> Result<String, SigningError> {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).map_err(|_| SigningError)?;
    mac.update(body);
    Ok(format!(
        "sha256={}",
        hex::encode(mac.finalize().into_bytes())
    ))
}

/// Redacts credentials, path, query, and fragment from a URL, leaving scheme and host[:port].
pub fn redact_url(raw: &str) -> String {
    Url::parse(raw.trim())
        .ok()
        .and_then(|u| {
            let h = u.host_str()?;
            matches!(u.scheme(), "http" | "https").then(|| match u.port() {
                Some(p) => format!("{}://{h}:{p}/{REDACTED}", u.scheme()),
                None => format!("{}://{h}/{REDACTED}", u.scheme()),
            })
        })
        .unwrap_or_else(|| REDACTED.to_owned())
}

/// Scrubs explicit `secrets`, URL userinfo, and webhook tokens from arbitrary text.
pub fn redact_text(input: &str, secrets: &[&str]) -> String {
    let mut ordered: Vec<&str> = secrets
        .iter()
        .copied()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    ordered.sort_by_key(|s| std::cmp::Reverse(s.len()));
    let mut out = ordered.into_iter().fold(input.to_owned(), |acc, s| {
        if acc.contains(s) {
            acc.replace(s, REDACTED)
        } else {
            acc
        }
    });
    out = scrub_userinfo(&out);
    out = scrub_hook_path(&out, "/api/webhooks/", true);
    scrub_hook_path(&out, "/api/webhook/", false)
}

fn scrub_userinfo(input: &str) -> String {
    let (mut text, mut cursor) = (input.to_owned(), 0);
    while let Some(rel) = text[cursor..].find("://") {
        let start = cursor + rel + 3;
        let end = text[start..]
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '/' | '?' | '#' | '"' | '\'' | '<' | '>')
            })
            .unwrap_or(text.len() - start);
        if let Some(at) = text[start..start + end].rfind('@') {
            text.replace_range(start..start + at, REDACTED);
            cursor = start + REDACTED.len() + 1;
        } else {
            cursor = start;
        }
    }
    text
}

fn scrub_hook_path(input: &str, marker: &str, has_id: bool) -> String {
    let (mut text, mut cursor) = (input.to_owned(), 0);
    while let Some(rel) = text[cursor..].find(marker) {
        let mut start = cursor + rel + marker.len();
        if has_id {
            let Some((id, _)) = text[start..].split_once('/') else {
                cursor = start;
                continue;
            };
            if id.is_empty() {
                cursor = start;
                continue;
            }
            start += id.len() + 1;
        }
        let end = text[start..]
            .find(|c: char| c.is_whitespace() || matches!(c, '?' | '#' | '"' | '\'' | '<' | '>'))
            .unwrap_or(text.len() - start);
        if end > 0 && !text[start..start + end].starts_with(REDACTED) {
            text.replace_range(start..start + end, REDACTED);
            cursor = start + REDACTED.len();
        } else {
            cursor = start + end;
        }
    }
    text
}

/// Recursively redacts sensitive field values and embedded secret strings in JSON.
pub fn redact_json(value: &mut Value, secrets: &[&str]) {
    match value {
        Value::String(text) => *text = redact_text(text, secrets),
        Value::Array(items) => items.iter_mut().for_each(|v| redact_json(v, secrets)),
        Value::Object(fields) => {
            for (k, v) in fields.iter_mut() {
                let lower = k.to_ascii_lowercase();
                if SENSITIVE_FIELDS
                    .iter()
                    .any(|n| lower == *n || lower.ends_with(&format!("_{n}")))
                    && !v.is_null()
                {
                    *v = Value::String(REDACTED.to_owned());
                } else {
                    redact_json(v, secrets);
                }
            }
        }
        _ => {}
    }
}

/// Builds a redacted JSON payload for generic outbound webhooks.
pub fn build_webhook_payload(event: NotificationEvent, payload: &Value, secrets: &[&str]) -> Value {
    let mut map = match payload {
        Value::Object(m) => m.clone(),
        _ => Map::new(),
    };
    map.insert("event".into(), Value::String(event.as_str().into()));
    let mut value = Value::Object(map);
    redact_json(&mut value, secrets);
    value
}

/// Builds a redacted Home Assistant payload marked with `printer_send: false`.
pub fn build_home_assistant_payload(
    event: NotificationEvent,
    payload: &Value,
    secrets: &[&str],
) -> Value {
    let mut sanitized = payload.clone();
    redact_json(&mut sanitized, secrets);
    json!({
        "event": event.as_str(),
        "source": "print_partner",
        "channel": "outbound_notification",
        "printer_send": false,
        "data": sanitized,
    })
}

/// Source-sync event metadata used to format Discord webhook embeds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscordSourceEvent {
    pub source_name: String,
    pub source_url: String,
    pub branch: String,
    pub commit_sha: Option<String>,
    pub previous_sha: Option<String>,
    pub stl_count: Option<u64>,
    pub error: Option<String>,
}

fn short_sha(sha: &str) -> String {
    sha.chars().take(7).collect()
}

fn format_commit_ref(source_url: &str, sha: &str, label: String) -> String {
    if source_url.is_empty() {
        label
    } else {
        format!("[{label}]({source_url}/commit/{sha})")
    }
}

/// Builds a redacted Discord embed payload for a notification event.
pub fn build_discord_payload(
    event: NotificationEvent,
    data: &DiscordSourceEvent,
    secrets: &[&str],
) -> Value {
    let (color, emoji, title) = match event {
        NotificationEvent::SourceSynced => (0x57f287, "✅", format!("{} synced", data.source_name)),
        NotificationEvent::SourceUpdated => {
            (0x57f287, "🔄", format!("{} updated", data.source_name))
        }
        NotificationEvent::SourceSyncFailed => {
            (0xed4245, "❌", format!("{} sync failed", data.source_name))
        }
        NotificationEvent::SourceUpdateAvailable => (
            0xfee75c,
            "⬆️",
            format!("Update available: {}", data.source_name),
        ),
        _ => (0x5865f2, "🔔", format!("Print Partner: {}", event.as_str())),
    };
    let clean_url = redact_text(data.source_url.trim(), secrets);
    let desc = match event {
        NotificationEvent::SourceSyncFailed => match data.error.as_deref() {
            Some(err) if !err.trim().is_empty() => {
                format!("**Error:** {}", redact_text(err, secrets))
            }
            _ => "Sync failed — check logs for details.".into(),
        },
        NotificationEvent::SourceSynced => {
            let mut parts = vec![format!("Branch `{}`", data.branch)];
            if let Some(count) = data.stl_count {
                parts.push(format!("{count} STLs"));
            }
            if let Some(sha) = data.commit_sha.as_deref().filter(|s| !s.is_empty()) {
                parts.push(format_commit_ref(&clean_url, sha, short_sha(sha)));
            }
            parts.join(" · ")
        }
        NotificationEvent::SourceUpdated => {
            let mut parts = vec![format!("Branch `{}`", data.branch)];
            if let Some(count) = data.stl_count {
                parts.push(format!("{count} STLs"));
            }
            if let Some(sha) = data.commit_sha.as_deref().filter(|s| !s.is_empty()) {
                let short = short_sha(sha);
                if let Some(prev) = data
                    .previous_sha
                    .as_deref()
                    .filter(|p| !p.is_empty() && *p != sha)
                {
                    let prev_short = short_sha(prev);
                    if clean_url.is_empty() {
                        parts.push(format!("{prev_short}…{short}"));
                    } else {
                        parts.push(format!(
                            "[{prev_short}…{short}]({clean_url}/compare/{prev}...{sha})"
                        ));
                    }
                } else {
                    parts.push(format_commit_ref(&clean_url, sha, short));
                }
            }
            parts.join(" · ")
        }
        NotificationEvent::SourceUpdateAvailable => {
            let mut parts = vec![format!("Branch `{}`", data.branch)];
            if let Some(sha) = data.commit_sha.as_deref().filter(|s| !s.is_empty()) {
                parts.push(format!(
                    "Remote: {}",
                    format_commit_ref(&clean_url, sha, short_sha(sha))
                ));
            }
            parts.join(" · ")
        }
        _ => format!("Branch `{}`", data.branch),
    };
    let mut embed = json!({
        "color": color,
        "author": { "name": "Print Partner" },
        "title": redact_text(&format!("{emoji} {title}"), secrets),
        "description": redact_text(&desc, secrets),
    });
    if !clean_url.is_empty() {
        embed["url"] = Value::String(clean_url);
    }
    json!({ "embeds": [embed] })
}

/// Phase at which a transport attempt failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransportFailureKind {
    BeforeRequest,
    AfterWrite,
}

/// Normalized result of a single outbound notification delivery attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeliveryOutcome {
    Delivered {
        status: u16,
    },
    Refused {
        status: u16,
        permanent: bool,
        detail: String,
    },
    Unreachable {
        detail: String,
    },
    Ambiguous {
        detail: String,
    },
}

/// Classifies an HTTP response status and redacted body excerpt into a [`DeliveryOutcome`].
pub fn classify_http_status(status: u16, body_excerpt: &str, secrets: &[&str]) -> DeliveryOutcome {
    if (200..300).contains(&status) {
        return DeliveryOutcome::Delivered { status };
    }
    let trimmed: String = redact_text(body_excerpt, secrets)
        .chars()
        .take(200)
        .collect();
    let detail = if trimmed.is_empty() {
        format!("Remote endpoint returned HTTP {status}")
    } else {
        format!("Remote endpoint returned HTTP {status}: {trimmed}")
    };
    DeliveryOutcome::Refused {
        status,
        permanent: matches!(status, 400 | 401 | 403 | 404 | 410 | 422),
        detail,
    }
}

/// Classifies a transport error into [`DeliveryOutcome::Unreachable`] or [`DeliveryOutcome::Ambiguous`].
pub fn classify_transport_failure(
    kind: TransportFailureKind,
    detail: &str,
    secrets: &[&str],
) -> DeliveryOutcome {
    let detail = redact_text(detail, secrets);
    match kind {
        TransportFailureKind::BeforeRequest => DeliveryOutcome::Unreachable { detail },
        TransportFailureKind::AfterWrite => DeliveryOutcome::Ambiguous { detail },
    }
}

/// Fully prepared outbound HTTP notification request.
#[derive(Clone)]
pub struct OutboundNotificationRequest {
    pub url: String,
    pub policy: NetworkPolicy,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub timeout_ms: u64,
    pub max_redirects: usize,
    pub sensitive_values: Vec<String>,
}

impl fmt::Debug for OutboundNotificationRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OutboundNotificationRequest")
            .field("url", &redact_url(&self.url))
            .field("policy", &self.policy)
            .finish()
    }
}

/// Raw outcome returned by a [`NotificationTransport`] implementation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransportResponse {
    Http {
        status: u16,
        body_excerpt: String,
    },
    Failed {
        kind: TransportFailureKind,
        detail: String,
    },
}

/// Outbound HTTP sender abstraction for notifications.
pub trait NotificationTransport: Send + Sync {
    fn send(
        &self,
        request: OutboundNotificationRequest,
    ) -> Pin<Box<dyn Future<Output = TransportResponse> + Send>>;
}

/// Executes one delivery attempt without retries and classifies the outcome.
pub async fn deliver_once(
    transport: &dyn NotificationTransport,
    request: OutboundNotificationRequest,
) -> DeliveryOutcome {
    let secrets = request.sensitive_values.clone();
    let refs: Vec<&str> = secrets.iter().map(String::as_str).collect();
    match transport.send(request).await {
        TransportResponse::Http {
            status,
            body_excerpt,
        } => classify_http_status(status, &body_excerpt, &refs),
        TransportResponse::Failed { kind, detail } => {
            classify_transport_failure(kind, &detail, &refs)
        }
    }
}
