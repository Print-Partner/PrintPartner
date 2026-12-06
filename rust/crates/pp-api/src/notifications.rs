//! Outbound notification settings, webhook CRUD, delivery reconciliation,
//! and Discord test routes (GRE-436). Opt-in and off by default.

use crate::accepted::{AcceptedHttpConfig, Gate, internal, ok_json};
use crate::loopback::PresentedCredential;
use crate::problem::{self, FieldError, Problem, ProblemCode, ProblemType, ToProblem};
use axum::{
    Extension, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::StatusCode,
    response::Response,
    routing::{delete, get, post},
};
use pp_services::notifications::{
    DEFAULT_TIMEOUT_MS, DeliveryOutcome, DiscordSourceEvent, NetworkPolicy, NotificationEvent,
    OutboundNotificationRequest, ValidationError, build_discord_payload, redact_text, redact_url,
    validate_discord_webhook_url, validate_secret, validate_webhook_url,
};
use pp_storage::{
    auth::Secret,
    notifications::{
        DeliveryRecord, DeliveryState, NewWebhook, NotificationStorageError, NotificationsClient,
        ReconcileAnswer, Settings, WebhookSummary,
    },
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

const BODY_LIMIT: usize = 16 * 1024;

/// Outbound HTTP delivery hook supplied by the runtime composition layer.
pub trait NotificationSender: Send + Sync {
    fn deliver(
        &self,
        request: OutboundNotificationRequest,
    ) -> Pin<Box<dyn Future<Output = DeliveryOutcome> + Send>>;
}

/// Wire `code` values returned in problem documents for notification routes.
pub mod code {
    use crate::problem::ProblemCode;
    pub const INVALID_NOTIFICATION: &str = ProblemCode::InvalidNotification.as_str();
    pub const WEBHOOK_NOT_FOUND: &str = ProblemCode::NotificationWebhookNotFound.as_str();
    pub const WEBHOOK_LIMIT: &str = ProblemCode::NotificationWebhookLimit.as_str();
    pub const DELIVERY_NOT_FOUND: &str = ProblemCode::NotificationDeliveryNotFound.as_str();
    pub const DELIVERY_STATE: &str = ProblemCode::NotificationDeliveryState.as_str();
    pub const NOTIFICATION_UNREADABLE: &str = ProblemCode::NotificationUnreadable.as_str();
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct NotificationSettingsBody {
    pub enabled: bool,
    #[serde(default)]
    pub allow_private_targets: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateWebhookRequest {
    pub url: String,
    #[serde(default)]
    pub events: Vec<String>,
    #[serde(default)]
    pub secret: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReconcileDeliveryRequest {
    pub answer: String,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct WebhookView {
    pub id: String,
    pub url: String,
    pub events: Vec<String>,
    pub has_secret: bool,
    pub enabled: bool,
    pub created_at: String,
    pub updated_at: String,
}

impl From<WebhookSummary> for WebhookView {
    fn from(s: WebhookSummary) -> Self {
        Self {
            id: s.id,
            url: redact_url(&s.url),
            events: s.events,
            has_secret: s.has_secret,
            enabled: s.enabled,
            created_at: s.created_at,
            updated_at: s.updated_at,
        }
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct DeliveryView {
    pub id: i64,
    pub event_key: String,
    pub event_type: String,
    pub target_kind: &'static str,
    pub target_id: String,
    pub state: &'static str,
    pub attempts: i64,
    pub last_status: Option<i64>,
    pub last_error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl From<DeliveryRecord> for DeliveryView {
    fn from(r: DeliveryRecord) -> Self {
        Self {
            id: r.id,
            event_key: r.event_key,
            event_type: r.event_type,
            target_kind: r.target_kind.as_str(),
            target_id: r.target_id,
            state: r.state.as_str(),
            attempts: r.attempts,
            last_status: r.last_status,
            last_error: r.last_error,
            created_at: r.created_at,
            updated_at: r.updated_at,
        }
    }
}

#[derive(Clone)]
struct App {
    gate: Gate,
    client: NotificationsClient,
    sender: Arc<dyn NotificationSender>,
}

/// Mounts outbound notification settings, webhook, delivery, and Discord test routes.
pub fn notifications_router(
    config: AcceptedHttpConfig,
    client: NotificationsClient,
    sender: Arc<dyn NotificationSender>,
) -> Router {
    let Some(gate) = Gate::open(config) else {
        return Router::new();
    };
    let routes = Router::new()
        .route(
            "/api/v2/notifications/settings",
            get(get_settings).put(put_settings),
        )
        .route(
            "/api/v2/notifications/webhooks",
            get(list_webhooks).post(create_webhook),
        )
        .route("/webhooks", get(list_webhooks).post(create_webhook))
        .route("/api/v1/webhooks", get(list_webhooks).post(create_webhook))
        .route(
            "/api/v2/notifications/webhooks/{id}",
            delete(remove_webhook),
        )
        .route("/webhooks/{id}", delete(remove_webhook))
        .route("/api/v1/webhooks/{id}", delete(remove_webhook))
        .route("/api/v2/notifications/deliveries", get(list_deliveries))
        .route(
            "/api/v2/notifications/deliveries/{id}/reconcile",
            post(reconcile_delivery),
        )
        .route("/api/v2/notifications/discord/test", post(test_discord))
        .route("/settings/discord-notify/test", post(test_discord))
        .route("/api/v1/settings/discord-notify/test", post(test_discord))
        .layer(DefaultBodyLimit::max(BODY_LIMIT));
    gate.guard(routes).with_state(App {
        gate,
        client,
        sender,
    })
}

async fn blocking_json<V: Serialize + Send + 'static>(
    app: &App,
    status: StatusCode,
    op: impl FnOnce(
        NotificationsClient,
        Arc<AtomicBool>,
        Duration,
    ) -> Result<V, NotificationStorageError>
    + Send
    + 'static,
) -> Response {
    let client = app.client.clone();
    match app.gate.blocking(move |c, w| op(client, c, w)).await {
        Ok(Ok(val)) => {
            let mut r = ok_json(&val);
            *r.status_mut() = status;
            r
        }
        Ok(Err(err)) => problem::refused(&err),
        Err(_) => internal(),
    }
}

async fn get_settings(
    State(app): State<App>,
    Extension(p): Extension<PresentedCredential>,
) -> Response {
    blocking_json(&app, StatusCode::OK, move |client, c, w| {
        let s = client.settings(p.into_credential(), &c, w)?;
        Ok(NotificationSettingsBody {
            enabled: s.enabled,
            allow_private_targets: s.allow_private_targets,
        })
    })
    .await
}

async fn put_settings(
    State(app): State<App>,
    Extension(p): Extension<PresentedCredential>,
    body: Bytes,
) -> Response {
    let req = match problem::parse_body::<NotificationSettingsBody>(&body) {
        Ok(req) => req,
        Err(errs) => return invalid_body(&body, errs),
    };
    blocking_json(&app, StatusCode::OK, move |client, c, w| {
        let s = client.set_settings(
            p.into_credential(),
            Settings {
                enabled: req.enabled,
                allow_private_targets: req.allow_private_targets,
            },
            &c,
            w,
        )?;
        Ok(NotificationSettingsBody {
            enabled: s.enabled,
            allow_private_targets: s.allow_private_targets,
        })
    })
    .await
}

async fn list_webhooks(
    State(app): State<App>,
    Extension(p): Extension<PresentedCredential>,
) -> Response {
    blocking_json(&app, StatusCode::OK, move |client, c, w| {
        let rows: Vec<WebhookView> = client
            .list_webhooks(p.into_credential(), &c, w)?
            .into_iter()
            .map(WebhookView::from)
            .collect();
        Ok(serde_json::json!({ "webhooks": rows }))
    })
    .await
}

async fn create_webhook(
    State(app): State<App>,
    Extension(p): Extension<PresentedCredential>,
    body: Bytes,
) -> Response {
    let req = match problem::parse_body::<CreateWebhookRequest>(&body) {
        Ok(req) => req,
        Err(errs) => return invalid_body(&body, errs),
    };
    let (read_cred, write_cred) = (p.clone().into_credential(), p.into_credential());
    let client = app.client.clone();
    let settings = match app
        .gate
        .blocking(move |c, w| client.settings(read_cred, &c, w))
        .await
    {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => return problem::refused(&e),
        Err(_) => return internal(),
    };
    let validated = match validate_new_webhook(&req, settings.allow_private_targets) {
        Ok(v) => v,
        Err(resp) => return *resp,
    };
    blocking_json(&app, StatusCode::CREATED, move |client, c, w| {
        let created = client.create_webhook(write_cred, validated, &c, w)?;
        Ok(serde_json::json!({ "webhook": WebhookView::from(created) }))
    })
    .await
}

async fn remove_webhook(
    State(app): State<App>,
    Extension(p): Extension<PresentedCredential>,
    Path(id): Path<String>,
) -> Response {
    if id.trim().is_empty() || id.len() > 128 {
        return problem::coded(
            StatusCode::BAD_REQUEST,
            "Webhook id is invalid",
            code::INVALID_NOTIFICATION,
        );
    }
    blocking_json(&app, StatusCode::OK, move |client, c, w| {
        client.delete_webhook(p.into_credential(), id, &c, w)?;
        Ok(serde_json::json!({ "deleted": true }))
    })
    .await
}

async fn list_deliveries(
    State(app): State<App>,
    Extension(p): Extension<PresentedCredential>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let filter = match parse_state_filter(&q) {
        Ok(f) => f,
        Err(r) => return *r,
    };
    blocking_json(&app, StatusCode::OK, move |client, c, w| {
        let rows: Vec<DeliveryView> = client
            .list_deliveries(p.into_credential(), filter, &c, w)?
            .into_iter()
            .map(DeliveryView::from)
            .collect();
        Ok(serde_json::json!({ "deliveries": rows }))
    })
    .await
}

async fn reconcile_delivery(
    State(app): State<App>,
    Extension(p): Extension<PresentedCredential>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let Ok(delivery_id) = id.parse::<i64>() else {
        return problem::coded(
            StatusCode::NOT_FOUND,
            "Notification delivery not found",
            code::DELIVERY_NOT_FOUND,
        );
    };
    let req = match problem::parse_body::<ReconcileDeliveryRequest>(&body) {
        Ok(req) => req,
        Err(errs) => return invalid_body(&body, errs),
    };
    let answer = match req.answer.as_str() {
        "retry" => ReconcileAnswer::Retry,
        "dismiss" => ReconcileAnswer::Dismiss,
        "mark_delivered" => ReconcileAnswer::MarkDelivered,
        _ => {
            return *validation_problem(vec![FieldError::new(
                "/answer",
                "must be retry, dismiss or mark_delivered",
            )]);
        }
    };
    blocking_json(&app, StatusCode::OK, move |client, c, w| {
        let row = client.reconcile(p.into_credential(), delivery_id, answer, &c, w)?;
        Ok(serde_json::json!({ "delivery": DeliveryView::from(row) }))
    })
    .await
}

async fn test_discord(
    State(app): State<App>,
    Extension(p): Extension<PresentedCredential>,
) -> Response {
    let (cred_s, cred_u) = (p.clone().into_credential(), p.into_credential());
    let client = app.client.clone();
    let (settings, raw_url) = match app
        .gate
        .blocking(move |c, w| {
            Ok::<_, NotificationStorageError>((
                client.settings(cred_s, &c, w)?,
                client.discord_webhook_url(cred_u, &c, w)?,
            ))
        })
        .await
    {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => return problem::refused(&e),
        Err(_) => return internal(),
    };
    if !settings.enabled {
        return problem::coded(
            StatusCode::CONFLICT,
            "Outbound notifications are disabled",
            code::INVALID_NOTIFICATION,
        );
    }
    let Some(raw_url) = raw_url.filter(|u| !u.trim().is_empty()) else {
        return problem::coded(
            StatusCode::BAD_REQUEST,
            "Discord webhook URL is not configured",
            code::INVALID_NOTIFICATION,
        );
    };
    let Ok(parsed) = validate_discord_webhook_url(&raw_url) else {
        return problem::coded(
            StatusCode::BAD_REQUEST,
            "Stored Discord webhook URL is invalid",
            code::INVALID_NOTIFICATION,
        );
    };
    let payload = build_discord_payload(
        NotificationEvent::SourceSynced,
        &DiscordSourceEvent {
            source_name: "Print Partner Test".into(),
            source_url: "https://printpartner.local".into(),
            branch: "main".into(),
            commit_sha: None,
            previous_sha: None,
            stl_count: None,
            error: None,
        },
        &[raw_url.as_str()],
    );
    let Ok(body) = serde_json::to_vec(&payload) else {
        return internal();
    };
    match app
        .sender
        .deliver(OutboundNotificationRequest {
            url: parsed.to_string(),
            policy: NetworkPolicy::PublicOnly,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body,
            timeout_ms: DEFAULT_TIMEOUT_MS,
            max_redirects: 0,
            sensitive_values: vec![raw_url.clone()],
        })
        .await
    {
        DeliveryOutcome::Delivered { status } => ok_json(
            &serde_json::json!({ "ok": true, "url": redact_url(&raw_url), "status": status }),
        ),
        DeliveryOutcome::Refused { detail, .. }
        | DeliveryOutcome::Unreachable { detail }
        | DeliveryOutcome::Ambiguous { detail } => {
            let safe = redact_text(&detail, &[raw_url.as_str()]);
            problem::build(
                Problem::new(ProblemType::Upstream, 502, &safe)
                    .with_problem_code(ProblemCode::InvalidNotification),
                serde_json::Map::new(),
            )
        }
    }
}

fn validate_new_webhook(
    req: &CreateWebhookRequest,
    allow_private: bool,
) -> Result<NewWebhook, Box<Response>> {
    let mut errors = Vec::new();
    let url = validate_webhook_url(&req.url, allow_private)
        .map_err(|e| errors.push(FieldError::new("/url", validation_detail(&e))))
        .ok();
    let secret = validate_secret(req.secret.as_deref())
        .map_err(|e| errors.push(FieldError::new("/secret", validation_detail(&e))))
        .ok()
        .flatten()
        .map(|s| Secret::new(s.expose().to_owned()));
    let events = if req.events.is_empty() {
        NotificationEvent::default_events()
            .into_iter()
            .map(|e| e.as_str().to_owned())
            .collect()
    } else {
        let mut out = Vec::with_capacity(req.events.len());
        for raw in &req.events {
            match NotificationEvent::parse(raw) {
                Some(ev) => {
                    let s = ev.as_str().to_owned();
                    if !out.contains(&s) {
                        out.push(s);
                    }
                }
                None => {
                    errors.push(FieldError::new("/events", "contains an unknown event type"));
                    break;
                }
            }
        }
        out
    };
    if !errors.is_empty() {
        return Err(validation_problem(errors));
    }
    Ok(NewWebhook {
        url: url.ok_or_else(|| Box::new(internal()))?.to_string(),
        events,
        secret,
    })
}

fn validation_detail(error: &ValidationError) -> &'static str {
    match error {
        ValidationError::Empty(_) => "must not be empty",
        ValidationError::TooLong(_) => "is too long",
        ValidationError::InvalidUrl(_) => "must be an http or https URL",
        ValidationError::InvalidSecret => "must not contain control characters",
        ValidationError::HasCredentials => "must not contain a username or password",
        ValidationError::PrivateTargetDenied | ValidationError::ProhibitedAddress => {
            "target address is not allowed by network policy"
        }
        ValidationError::InvalidDiscordWebhook => {
            "must match https://discord.com/api/webhooks/<id>/<token>"
        }
        ValidationError::InvalidHomeAssistantWebhookId => {
            "must be a single safe webhook identifier"
        }
    }
}

fn parse_state_filter(
    query: &HashMap<String, String>,
) -> Result<Option<DeliveryState>, Box<Response>> {
    if query.keys().any(|k| k != "state") {
        return Err(Box::new(problem::coded(
            StatusCode::BAD_REQUEST,
            "Only state query filter is supported",
            code::INVALID_NOTIFICATION,
        )));
    }
    match query.get("state") {
        Some(raw) => DeliveryState::parse(raw).map(Some).ok_or_else(|| {
            Box::new(problem::coded(
                StatusCode::BAD_REQUEST,
                "state must be pending, sending, delivered, failed, unknown or dismissed",
                code::INVALID_NOTIFICATION,
            ))
        }),
        None => Ok(None),
    }
}

fn invalid_body(body: &[u8], errors: Vec<FieldError>) -> Response {
    let kind = if problem::is_json_object(body) || !errors.is_empty() {
        ProblemType::Validation
    } else {
        ProblemType::MalformedRequest
    };
    problem::build(
        Problem::new(kind, 400, "Request is invalid")
            .with_problem_code(ProblemCode::InvalidNotification)
            .with_errors(errors),
        serde_json::Map::new(),
    )
}

fn validation_problem(errors: Vec<FieldError>) -> Box<Response> {
    Box::new(problem::build(
        Problem::new(ProblemType::Validation, 400, "Request is invalid")
            .with_problem_code(ProblemCode::InvalidNotification)
            .with_errors(errors),
        serde_json::Map::new(),
    ))
}

impl ToProblem for NotificationStorageError {
    fn to_problem(&self) -> Problem {
        match self {
            Self::WebhookNotFound => {
                Problem::new(ProblemType::NotFound, 404, "Notification webhook not found")
                    .with_problem_code(ProblemCode::NotificationWebhookNotFound)
            }
            Self::WebhookLimitReached => Problem::new(
                ProblemType::Conflict,
                409,
                "Notification webhook limit reached",
            )
            .with_problem_code(ProblemCode::NotificationWebhookLimit),
            Self::DeliveryNotFound => Problem::new(
                ProblemType::NotFound,
                404,
                "Notification delivery not found",
            )
            .with_problem_code(ProblemCode::NotificationDeliveryNotFound),
            Self::DeliveryStateConflict => Problem::new(
                ProblemType::Conflict,
                409,
                "Delivery state does not allow that reconciliation",
            )
            .with_problem_code(ProblemCode::NotificationDeliveryState),
            Self::InvalidInput(detail) => Problem::new(ProblemType::Validation, 400, detail)
                .with_problem_code(ProblemCode::InvalidNotification),
            Self::StoredRowInvalid { .. } => Problem::new(
                ProblemType::Internal,
                500,
                "Stored notification data is unreadable",
            )
            .with_problem_code(ProblemCode::NotificationUnreadable),
            Self::Writer(failure) => failure.to_problem(),
        }
    }
}

#[cfg(test)]
mod tests;
