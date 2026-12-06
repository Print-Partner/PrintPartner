//! Outbound notification checked HTTP transport and worker (GRE-436).

use anyhow::{Result, bail};
use pp_api::notifications::NotificationSender;
use pp_net::{
    network::{CheckedDns, Policy, checked_client, validate_outbound_url},
    outbound::{Resolver, SystemResolver},
};
use pp_services::notifications::{
    DEFAULT_MAX_REDIRECTS, DEFAULT_TIMEOUT_MS, DeliveryOutcome, DiscordSourceEvent, NetworkPolicy,
    NotificationEvent, NotificationTransport, OutboundNotificationRequest, TransportFailureKind,
    TransportResponse, build_discord_payload, build_home_assistant_payload, build_webhook_payload,
    deliver_once, redact_json, sign_webhook_payload, validate_discord_webhook_url,
    validate_home_assistant_target, validate_webhook_url,
};
use pp_storage::{
    WriterOwner,
    auth::{AuthPolicy, SessionTenantPolicy},
    notifications::{ClaimedDelivery, ClaimedTarget, DeliveryEnd, NotificationsClient},
};
use reqwest::{
    Method, StatusCode, Url,
    header::{
        AUTHORIZATION, COOKIE, HeaderMap, HeaderName, HeaderValue, LOCATION, PROXY_AUTHORIZATION,
    },
};
use serde_json::Value;
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::Notify;

const RECHECK: Duration = Duration::from_secs(30);
const STORAGE_WAIT: Duration = Duration::from_secs(5);
const MAX_EXCERPT_BYTES: usize = 4096;

/// SSRF-checked outbound HTTP client for webhook, Discord, and Home Assistant deliveries.
#[derive(Clone)]
pub struct CheckedNotificationTransport {
    public_client: reqwest::Client,
    lan_client: reqwest::Client,
}

impl CheckedNotificationTransport {
    /// Constructs a checked notification transport backed by [`SystemResolver`].
    pub fn new() -> Result<Self> {
        Self::with_resolver(Arc::new(SystemResolver))
    }

    /// Constructs a checked notification transport with a custom DNS [`Resolver`].
    pub fn with_resolver(resolver: Arc<dyn Resolver>) -> Result<Self> {
        let mk = |p| -> Result<reqwest::Client> {
            Ok(checked_client(CheckedDns::new(
                Arc::clone(&resolver),
                p,
                "Prohibited notification target IP",
            ))?
            .redirect(reqwest::redirect::Policy::none())
            .build()?)
        };
        Ok(Self {
            public_client: mk(Policy::Public)?,
            lan_client: mk(Policy::Lan)?,
        })
    }
}

impl NotificationTransport for CheckedNotificationTransport {
    fn send(
        &self,
        request: OutboundNotificationRequest,
    ) -> Pin<Box<dyn Future<Output = TransportResponse> + Send>> {
        let this = self.clone();
        Box::pin(async move { this.send_checked(request).await })
    }
}

impl NotificationSender for CheckedNotificationTransport {
    fn deliver(
        &self,
        request: OutboundNotificationRequest,
    ) -> Pin<Box<dyn Future<Output = DeliveryOutcome> + Send>> {
        let this = self.clone();
        Box::pin(async move { deliver_once(&this, request).await })
    }
}

impl CheckedNotificationTransport {
    async fn send_checked(&self, request: OutboundNotificationRequest) -> TransportResponse {
        let (client, net_policy) = match request.policy {
            NetworkPolicy::PublicOnly => (&self.public_client, Policy::Public),
            NetworkPolicy::AllowPrivateLan => (&self.lan_client, Policy::Lan),
        };
        let Ok(mut current_url) = Url::parse(&request.url) else {
            return failed(
                TransportFailureKind::BeforeRequest,
                "Invalid notification URL",
            );
        };
        if validate_outbound_url(&current_url, net_policy).is_err() {
            return failed(
                TransportFailureKind::BeforeRequest,
                "Notification target blocked by outbound network policy",
            );
        }
        let initial_origin = current_url.origin();
        let timeout = Duration::from_millis(request.timeout_ms.max(100));
        let (mut method, mut include_body) = (Method::POST, true);

        for hop in 0..=request.max_redirects {
            let mut builder = apply_headers(
                client.request(method.clone(), current_url.clone()),
                &request.headers,
                current_url.origin() == initial_origin,
            );
            if include_body {
                builder = builder.body(request.body.clone());
            }
            let response = match tokio::time::timeout(timeout, builder.send()).await {
                Ok(Ok(r)) => r,
                Ok(Err(e)) => {
                    let kind = if hop == 0 && e.is_connect() {
                        TransportFailureKind::BeforeRequest
                    } else {
                        TransportFailureKind::AfterWrite
                    };
                    let msg = if e.is_timeout() {
                        "Notification request timed out"
                    } else if e.is_connect() {
                        "Could not reach notification target"
                    } else {
                        "Notification HTTP request failed"
                    };
                    return failed(kind, msg);
                }
                Err(_) => {
                    return failed(
                        TransportFailureKind::AfterWrite,
                        "Notification request timed out",
                    );
                }
            };
            let status = response.status();
            if matches!(
                status,
                StatusCode::MOVED_PERMANENTLY
                    | StatusCode::FOUND
                    | StatusCode::SEE_OTHER
                    | StatusCode::TEMPORARY_REDIRECT
                    | StatusCode::PERMANENT_REDIRECT
            ) {
                if hop == request.max_redirects {
                    return failed(TransportFailureKind::AfterWrite, "Too many redirects");
                }
                let Some(next_url) = resolve_redirect(&current_url, response.headers()) else {
                    return failed(
                        TransportFailureKind::AfterWrite,
                        "Redirect missing valid Location header",
                    );
                };
                if validate_outbound_url(&next_url, net_policy).is_err() {
                    return failed(
                        TransportFailureKind::BeforeRequest,
                        "Redirect target blocked by outbound network policy",
                    );
                }
                if matches!(
                    status,
                    StatusCode::MOVED_PERMANENTLY | StatusCode::FOUND | StatusCode::SEE_OTHER
                ) {
                    method = Method::GET;
                    include_body = false;
                }
                current_url = next_url;
                continue;
            }
            return match tokio::time::timeout(timeout, read_excerpt(response)).await {
                Ok(Ok(body_excerpt)) => TransportResponse::Http {
                    status: status.as_u16(),
                    body_excerpt,
                },
                Ok(Err(detail)) => TransportResponse::Failed {
                    kind: TransportFailureKind::AfterWrite,
                    detail,
                },
                Err(_) => failed(
                    TransportFailureKind::AfterWrite,
                    "Notification response timed out",
                ),
            };
        }
        failed(TransportFailureKind::AfterWrite, "Too many redirects")
    }
}

fn failed(kind: TransportFailureKind, detail: &str) -> TransportResponse {
    TransportResponse::Failed {
        kind,
        detail: detail.to_owned(),
    }
}

fn resolve_redirect(current: &Url, headers: &HeaderMap) -> Option<Url> {
    current.join(headers.get(LOCATION)?.to_str().ok()?).ok()
}

fn apply_headers(
    mut builder: reqwest::RequestBuilder,
    headers: &[(String, String)],
    same_origin: bool,
) -> reqwest::RequestBuilder {
    for (name, value) in headers {
        let Ok(hname) = HeaderName::from_bytes(name.as_bytes()) else {
            continue;
        };
        let sensitive = hname == AUTHORIZATION
            || hname == PROXY_AUTHORIZATION
            || hname == COOKIE
            || hname
                .as_str()
                .eq_ignore_ascii_case("x-printpartner-signature");
        if !same_origin && sensitive {
            continue;
        }
        if let Ok(hval) = HeaderValue::from_str(value) {
            builder = builder.header(hname, hval);
        }
    }
    builder
}

async fn read_excerpt(mut response: reqwest::Response) -> std::result::Result<String, String> {
    let mut buf = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "Notification response interrupted".to_owned())?
    {
        let take = chunk.len().min(MAX_EXCERPT_BYTES.saturating_sub(buf.len()));
        buf.extend_from_slice(&chunk[..take]);
        if buf.len() >= MAX_EXCERPT_BYTES {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Background worker that drains durable notification outbox deliveries once each.
pub struct NotificationWorker {
    client: NotificationsClient,
    transport: CheckedNotificationTransport,
    wake: Arc<Notify>,
}

enum Turn {
    Wait,
    Again,
}

impl NotificationWorker {
    /// Builds the notification delivery worker for the single-account runtime.
    pub fn new(
        owner: &WriterOwner,
        policy: AuthPolicy,
        transport: CheckedNotificationTransport,
    ) -> Result<Self> {
        if !matches!(
            policy.session_tenant,
            SessionTenantPolicy::SingleAccountDefault
        ) {
            bail!("Notifications send only for the single-account installation");
        }
        let client = owner.notifications(policy)?;
        let wake = Arc::new(Notify::new());
        let notify = Arc::clone(&wake);
        client.on_enqueue(Arc::new(move || notify.notify_one()));
        Ok(Self {
            client,
            transport,
            wake,
        })
    }

    /// Returns the [`Notify`] handle woken whenever new deliveries are enqueued.
    pub fn waker(&self) -> Arc<Notify> {
        Arc::clone(&self.wake)
    }

    /// Spawns the worker loop until `cancelled` is set.
    pub fn spawn(self, cancelled: Arc<AtomicBool>) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            while !cancelled.load(Ordering::Acquire) {
                match self.turn(&cancelled).await {
                    Ok(Turn::Wait) => {
                        if cancelled.load(Ordering::Acquire) {
                            break;
                        }
                        let _ = tokio::time::timeout(RECHECK, self.wake.notified()).await;
                    }
                    Ok(Turn::Again) => {}
                    Err(e) => {
                        tracing::warn!(error = %e, "notification delivery worker error");
                        tokio::time::sleep(Duration::from_millis(250)).await;
                    }
                }
            }
        })
    }

    /// Claims and delivers at most one pending outbox row, returning whether more work may remain.
    pub async fn run_next(&self) -> Result<bool> {
        Ok(matches!(
            self.turn(&Arc::new(AtomicBool::new(false))).await?,
            Turn::Again
        ))
    }

    async fn turn(&self, cancelled: &Arc<AtomicBool>) -> Result<Turn> {
        if cancelled.load(Ordering::Acquire) {
            return Ok(Turn::Wait);
        }
        let (client, flag) = (self.client.clone(), Arc::clone(cancelled));
        let Some(delivery) =
            tokio::task::spawn_blocking(move || client.claim_next_pending(&flag, STORAGE_WAIT))
                .await??
        else {
            return Ok(Turn::Wait);
        };
        let end = match prepare_request(&delivery) {
            Ok(req) => match deliver_once(&self.transport, req).await {
                DeliveryOutcome::Delivered { .. } => DeliveryEnd::Delivered,
                DeliveryOutcome::Refused { status, detail, .. } => DeliveryEnd::Failed {
                    status: Some(status),
                    error: detail,
                },
                DeliveryOutcome::Unreachable { detail } => DeliveryEnd::Failed {
                    status: None,
                    error: detail,
                },
                DeliveryOutcome::Ambiguous { detail } => DeliveryEnd::Unknown { error: detail },
            },
            Err(error) => DeliveryEnd::Failed {
                status: None,
                error,
            },
        };
        // Record the completed HTTP outcome even if shutdown was requested mid-flight.
        let (client, flag, id) = (
            self.client.clone(),
            Arc::new(AtomicBool::new(false)),
            delivery.id,
        );
        let _ = tokio::task::spawn_blocking(move || {
            client.finish_delivery(id, end, &flag, STORAGE_WAIT)
        })
        .await??;
        Ok(Turn::Again)
    }
}

fn prepare_request(
    delivery: &ClaimedDelivery,
) -> std::result::Result<OutboundNotificationRequest, String> {
    let event = NotificationEvent::parse(&delivery.event_type)
        .ok_or_else(|| "Unknown notification event type".to_owned())?;
    let mut payload: Value =
        serde_json::from_str(&delivery.payload_json).unwrap_or_else(|_| serde_json::json!({}));
    let net_policy = if delivery.allow_private_targets {
        NetworkPolicy::AllowPrivateLan
    } else {
        NetworkPolicy::PublicOnly
    };
    match &delivery.target {
        ClaimedTarget::Webhook { url, secret } => {
            let parsed = validate_webhook_url(url, delivery.allow_private_targets)
                .map_err(|_| "Webhook target rejected by network policy".to_owned())?;
            let mut sensitive = vec![url.clone()];
            if let Some(s) = secret {
                sensitive.push(s.expose().to_owned());
            }
            let refs: Vec<&str> = sensitive.iter().map(String::as_str).collect();
            let body = serde_json::to_vec(&build_webhook_payload(event, &payload, &refs))
                .map_err(|e| e.to_string())?;
            let mut headers = vec![
                ("Content-Type".into(), "application/json".into()),
                ("X-PrintPartner-Event".into(), event.as_str().into()),
                ("X-PrintPartner-Delivery".into(), delivery.event_key.clone()),
            ];
            if let Some(s) = secret {
                headers.push((
                    "X-PrintPartner-Signature".into(),
                    sign_webhook_payload(&body, s.expose()).map_err(|e| e.to_string())?,
                ));
            }
            Ok(OutboundNotificationRequest {
                url: parsed.to_string(),
                policy: net_policy,
                headers,
                body,
                timeout_ms: DEFAULT_TIMEOUT_MS,
                max_redirects: DEFAULT_MAX_REDIRECTS,
                sensitive_values: sensitive,
            })
        }
        ClaimedTarget::Discord { url } => {
            let parsed = validate_discord_webhook_url(url)
                .map_err(|_| "Discord webhook URL is invalid".to_owned())?;
            let refs = [url.as_str()];
            let body_val = if payload.get("embeds").is_some() {
                redact_json(&mut payload, &refs);
                payload
            } else {
                let s = |k: &str, d: &str| {
                    payload
                        .get(k)
                        .and_then(Value::as_str)
                        .filter(|v| !v.is_empty())
                        .unwrap_or(d)
                        .to_owned()
                };
                let o = |k: &str| {
                    payload
                        .get(k)
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned)
                };
                build_discord_payload(
                    event,
                    &DiscordSourceEvent {
                        source_name: s("source_name", "Print Partner"),
                        source_url: s("source_url", "https://printpartner.local"),
                        branch: s("branch", "main"),
                        commit_sha: o("commit_sha"),
                        previous_sha: o("previous_sha"),
                        stl_count: payload.get("stl_count").and_then(Value::as_u64),
                        error: o("error"),
                    },
                    &refs,
                )
            };
            let body = serde_json::to_vec(&body_val).map_err(|e| e.to_string())?;
            Ok(OutboundNotificationRequest {
                url: parsed.to_string(),
                policy: NetworkPolicy::PublicOnly,
                headers: vec![("Content-Type".into(), "application/json".into())],
                body,
                timeout_ms: DEFAULT_TIMEOUT_MS,
                max_redirects: 0,
                sensitive_values: vec![url.clone()],
            })
        }
        ClaimedTarget::HomeAssistant {
            base_url,
            webhook_id,
        } => {
            let target = validate_home_assistant_target(base_url, webhook_id)
                .map_err(|_| "Home Assistant webhook target is invalid".to_owned())?;
            let parsed =
                validate_webhook_url(target.webhook_url.as_str(), delivery.allow_private_targets)
                    .map_err(|_| "Home Assistant target blocked by network policy".to_owned())?;
            let sensitive = vec![target.webhook_url.to_string(), webhook_id.clone()];
            let refs: Vec<&str> = sensitive.iter().map(String::as_str).collect();
            let body = serde_json::to_vec(&build_home_assistant_payload(event, &payload, &refs))
                .map_err(|e| e.to_string())?;
            Ok(OutboundNotificationRequest {
                url: parsed.to_string(),
                policy: net_policy,
                headers: vec![("Content-Type".into(), "application/json".into())],
                body,
                timeout_ms: DEFAULT_TIMEOUT_MS,
                max_redirects: 0,
                sensitive_values: sensitive,
            })
        }
    }
}
