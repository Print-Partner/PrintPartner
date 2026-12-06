//! Home Assistant reads (GRE-435) over a checked-DNS client that allows LAN
//! addresses, checks every redirect hop, sends the token only to the
//! configured origin and never retries. Errors carry no token, webhook id or URL.

use pp_api::printer_status::StatusLookup;
use pp_net::{
    network::{CheckedDns, Policy, checked_client, validate_outbound_url},
    outbound::{Resolver, SystemResolver},
};
use pp_services::home_assistant::{
    HaFailure, HaFuture, HaReply, HaRequest, HaStatus, HomeAssistantConfig, HomeAssistantTransport,
};
use pp_storage::{SettingsClient, printer_hosts};
use reqwest::{
    Url,
    header::{CONTENT_TYPE, LOCATION},
};
use std::{sync::Arc, time::Duration};

/// Reader wait for the integration row, as the other printer-host reads use.
const READER_WAIT: Duration = super::READER_WAIT;

/// Checked outbound client for Home Assistant. Never follows redirects
/// itself; [`HomeAssistantTransport::request`] does, up to the request's limit.
#[derive(Clone)]
pub(crate) struct CheckedHaTransport {
    client: reqwest::Client,
}

impl CheckedHaTransport {
    pub(crate) fn new() -> anyhow::Result<Self> {
        Self::with_resolver(Arc::new(SystemResolver))
    }

    pub(crate) fn with_resolver(resolver: Arc<dyn Resolver>) -> anyhow::Result<Self> {
        let dns = CheckedDns::new(resolver, Policy::Lan, "Prohibited Home Assistant address");
        let client = checked_client(dns)?
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self { client })
    }

    async fn exchange(&self, request: &HaRequest) -> HaReply {
        use HaFailure::{BeforeRequest as Before, Uncertain};
        let failed = |kind, detail: &str| {
            let detail = detail.to_owned();
            HaReply::Failed { kind, detail }
        };
        let allowed = |url: &Url| validate_outbound_url(url, Policy::Lan).is_ok();
        let mut url = match Url::parse(&request.url) {
            Ok(url) if allowed(&url) => url,
            _ => return failed(Before, "Home Assistant address is not allowed"),
        };
        let origin = url.origin();
        for hop in 0..=request.max_redirects {
            let mut builder = match &request.post {
                Some((content_type, body)) => self
                    .client
                    .post(url.clone())
                    .header(CONTENT_TYPE, content_type)
                    .body(body.clone()),
                None => self.client.get(url.clone()),
            };
            if let Some(token) = request.bearer.as_deref().filter(|_| url.origin() == origin) {
                builder = builder.bearer_auth(token);
            }
            let response = match builder.send().await {
                Ok(response) => response,
                Err(e) if e.is_connect() && hop == 0 => {
                    return failed(Before, "Could not reach Home Assistant");
                }
                Err(_) => return failed(Uncertain, "Home Assistant request failed"),
            };
            let status = response.status().as_u16();
            let location = response.headers().get(LOCATION);
            let location = location.and_then(|value| value.to_str().ok());
            if request.max_redirects > 0
                && (300..400).contains(&status)
                && let Some(location) = location
            {
                if hop == request.max_redirects {
                    break;
                }
                url = match url.join(location) {
                    Ok(next) if allowed(&next) => next,
                    _ => return failed(Before, "Home Assistant redirect target is not allowed"),
                };
                continue;
            }
            return match capped(response, request.max_body).await {
                Ok(body) => HaReply::Http { status, body },
                Err(()) => failed(Uncertain, "Home Assistant response was interrupted"),
            };
        }
        failed(Uncertain, "Too many Home Assistant redirects")
    }
}

/// The body when it fits in `max` bytes, `Ok(None)` when it does not.
async fn capped(mut response: reqwest::Response, max: usize) -> Result<Option<Vec<u8>>, ()> {
    if response.content_length().is_some_and(|n| n > max as u64) {
        return Ok(None);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| ())? {
        if body.len() + chunk.len() > max {
            return Ok(None);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Some(body))
}

impl HomeAssistantTransport for CheckedHaTransport {
    /// One bounded exchange: the whole redirect chain and body read share
    /// the request's deadline. A deadline that passes is an uncertain outcome.
    fn request(&self, request: HaRequest) -> HaFuture<'_> {
        Box::pin(async move {
            let deadline = Duration::from_millis(request.timeout_ms);
            tokio::time::timeout(deadline, self.exchange(&request))
                .await
                .unwrap_or_else(|_| HaReply::Failed {
                    kind: HaFailure::Uncertain,
                    detail: "Home Assistant request timed out".to_owned(),
                })
        })
    }
}

/// What storage holds for a Home Assistant integration id.
pub(crate) enum Stored {
    Found(printer_hosts::HomeAssistantIntegration),
    Missing,
    /// A row of another type.
    OtherType,
    Busy,
}

pub(crate) async fn stored(settings: &SettingsClient, wait: Duration, id: String) -> Stored {
    let client = settings.clone();
    let read =
        tokio::task::spawn_blocking(move || printer_hosts::home_assistant(&client, wait, &id))
            .await;
    match read {
        Ok(Ok(Some(row))) if row.kind == "home_assistant" => Stored::Found(row),
        Ok(Ok(Some(_))) => Stored::OtherType,
        Ok(Ok(None)) => Stored::Missing,
        Ok(Err(_)) | Err(_) => Stored::Busy,
    }
}

/// The status route's answer for an id no watcher takes: a Home Assistant
/// row's status, read now as Node's `IntegrationStore.getStatus` does, or
/// `NotWatched`.
pub(crate) async fn lookup(
    settings: &SettingsClient,
    transport: &CheckedHaTransport,
    id: String,
) -> StatusLookup {
    match stored(settings, READER_WAIT, id).await {
        Stored::Found(row) => {
            let config = HomeAssistantConfig::from_value(&row.config);
            let status = if row.enabled {
                pp_services::home_assistant::get_status(transport, &config).await
            } else {
                HaStatus::offline("Integration disabled")
            };
            serde_json::to_value(status).map_or(StatusLookup::Unavailable, StatusLookup::Status)
        }
        Stored::Missing | Stored::OtherType => StatusLookup::NotWatched,
        Stored::Busy => StatusLookup::Unavailable,
    }
}
