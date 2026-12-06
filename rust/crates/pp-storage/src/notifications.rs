//! Durable outbound notification webhooks and delivery outbox (GRE-436).
//!
//! Schema step 53 (compiled only with `desktop_rebuild`) installs
//! `notification_webhooks` and `notification_deliveries`. Outbound
//! notifications are opt-in and off by default (`notifications.enabled` and
//! `notifications.allow_private_targets` in `app_settings`, owned by
//! [`NotificationsClient`]). Delivery targets also include the configured
//! Discord webhook settings (`discord_notify_webhook_url`,
//! `discord_notify_on_update`, `discord_notify_on_sync`) and enabled
//! `home_assistant` entries in `integrations`.
//!
//! [`NotificationsClient::enqueue_event`] persists at most one `pending` row
//! per `(tenant_id, event_key, target_kind, target_id)` and wakes any listener
//! registered with [`NotificationsClient::on_enqueue`].
//! [`NotificationsClient::claim_next_pending`] commits `state='sending'` before
//! any HTTP request runs; [`NotificationsClient::finish_delivery`] updates a
//! row only while it is `sending`. Opening the database calls
//! [`interrupt_sending`], which moves every `sending` row left by a crash to
//! `state='unknown'` (`last_error='interrupted'`) so restarts never auto-retry
//! ambiguous deliveries. Only [`NotificationsClient::reconcile`] returns
//! `unknown` or `failed` rows to `pending`, or settles them as `dismissed` or
//! `delivered`.
//!
//! User-facing methods check the caller's credential with [`authorize`];
//! delivery worker methods (`claim_next_pending`, `finish_delivery`) act as the
//! single-account runtime installation via [`runtime_installation`]. Errors use
//! [`NotificationStorageError`] and carry no HTTP status text or transport
//! shapes; `pp-api` maps its variants to problem responses.

use crate::{
    SettingsClient, Shared, WriterFailure, WriterOwner,
    auth::{AuthPolicy, Secret},
    printer_setup::integrations::shown_url,
    read_model::Credential,
    secret_store::SecretStore,
    write::{authorize, runtime_installation},
};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use serde::Deserialize;
use serde_json::value::RawValue;
use std::{
    fmt,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

pub(crate) const SCHEMA_STEP: u64 = 53;
pub const MAX_WEBHOOKS: usize = 64;
pub const LIST_LIMIT: usize = 100;

const ENABLED_KEY: &str = "notifications.enabled";
const ALLOW_PRIVATE_KEY: &str = "notifications.allow_private_targets";
const DISCORD_URL_KEY: &str = "discord_notify_webhook_url";
const DISCORD_ON_UPDATE_KEY: &str = "discord_notify_on_update";
const DISCORD_ON_SYNC_KEY: &str = "discord_notify_on_sync";
const INTEGRATIONS_KEY: &str = crate::INTEGRATIONS_SETTING;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub enabled: bool,
    pub allow_private_targets: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetKind {
    Webhook,
    Discord,
    HomeAssistant,
}
impl TargetKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Webhook => "webhook",
            Self::Discord => "discord",
            Self::HomeAssistant => "home_assistant",
        }
    }
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "webhook" => Some(Self::Webhook),
            "discord" => Some(Self::Discord),
            "home_assistant" => Some(Self::HomeAssistant),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliveryState {
    Pending,
    Sending,
    Delivered,
    Failed,
    Unknown,
    Dismissed,
}
impl DeliveryState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Sending => "sending",
            Self::Delivered => "delivered",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
            Self::Dismissed => "dismissed",
        }
    }
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "pending" => Some(Self::Pending),
            "sending" => Some(Self::Sending),
            "delivered" => Some(Self::Delivered),
            "failed" => Some(Self::Failed),
            "unknown" => Some(Self::Unknown),
            "dismissed" => Some(Self::Dismissed),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReconcileAnswer {
    Retry,
    Dismiss,
    MarkDelivered,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebhookSummary {
    pub id: String,
    pub url: String,
    pub events: Vec<String>,
    pub has_secret: bool,
    pub enabled: bool,
    pub created_at: String,
    pub updated_at: String,
}

pub struct NewWebhook {
    pub url: String,
    pub events: Vec<String>,
    pub secret: Option<Secret>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveryRecord {
    pub id: i64,
    pub event_key: String,
    pub event_type: String,
    pub target_kind: TargetKind,
    pub target_id: String,
    pub state: DeliveryState,
    pub attempts: i64,
    pub last_status: Option<i64>,
    pub last_error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnqueueResult {
    Disabled,
    Enqueued { created: usize },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeliveryEnd {
    Delivered,
    Failed { status: Option<u16>, error: String },
    Unknown { error: String },
}

pub enum ClaimedTarget {
    Webhook {
        url: String,
        secret: Option<Secret>,
    },
    Discord {
        url: String,
    },
    HomeAssistant {
        base_url: String,
        webhook_id: String,
    },
}

pub struct ClaimedDelivery {
    pub id: i64,
    pub event_key: String,
    pub event_type: String,
    pub payload_json: String,
    pub target: ClaimedTarget,
    pub allow_private_targets: bool,
}
impl fmt::Debug for ClaimedDelivery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClaimedDelivery")
            .field("id", &self.id)
            .field("event_key", &self.event_key)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum NotificationStorageError {
    #[error("notification webhook not found")]
    WebhookNotFound,
    #[error("notification webhook limit reached")]
    WebhookLimitReached,
    #[error("notification delivery not found")]
    DeliveryNotFound,
    #[error("delivery state does not allow that reconciliation")]
    DeliveryStateConflict,
    #[error("invalid notification configuration: {0}")]
    InvalidInput(&'static str),
    #[error("stored notification row {id} is unreadable")]
    StoredRowInvalid { id: String },
    #[error(transparent)]
    Writer(#[from] WriterFailure),
}
impl From<rusqlite::Error> for NotificationStorageError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Writer(e.into())
    }
}

#[derive(Clone)]
pub struct NotificationsClient {
    shared: Arc<Shared>,
    readers: SettingsClient,
    secret_store: Arc<crate::secret_store::SecretStore>,
    policy: AuthPolicy,
}

impl WriterOwner {
    pub fn notifications(&self, policy: AuthPolicy) -> anyhow::Result<NotificationsClient> {
        crate::auth::validate_policy(policy)?;
        Ok(NotificationsClient {
            shared: self.client.shared.clone(),
            readers: self.client(),
            secret_store: self.client.shared.secret_store.clone(),
            policy,
        })
    }
}

pub(crate) fn interrupt_sending(connection: &mut Connection) -> anyhow::Result<()> {
    let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let stamp = now(&tx)?;
    tx.execute("UPDATE notification_deliveries SET state='unknown', last_error='interrupted', last_status=NULL, updated_at=?1 WHERE state='sending'", [stamp])?;
    tx.commit()?;
    Ok(())
}

impl NotificationsClient {
    pub fn on_enqueue(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.shared.set_notification_wake(wake);
    }

    pub fn settings(
        &self,
        cred: Credential,
        c: &AtomicBool,
        w: Duration,
    ) -> Result<Settings, NotificationStorageError> {
        let policy = self.policy;
        self.readers
            .read("notifications.settings", c, w, move |tx| {
                read_settings(tx, authorize(tx, &cred, policy)?.id())
            })?
    }

    pub fn set_settings(
        &self,
        cred: Credential,
        next: Settings,
        c: &AtomicBool,
        w: Duration,
    ) -> Result<Settings, NotificationStorageError> {
        let policy = self.policy;
        let saved = self
            .shared
            .write("notifications.set_settings", c, w, move |tx, _| {
                let tenant = authorize(tx, &cred, policy)?.id().to_owned();
                write_bool(tx, &tenant, ENABLED_KEY, next.enabled)?;
                write_bool(tx, &tenant, ALLOW_PRIVATE_KEY, next.allow_private_targets)?;
                Ok(next)
            })?;
        if saved.as_ref().is_ok_and(|s| s.enabled) {
            self.shared.notify_notification_wake();
        }
        saved
    }

    pub fn list_webhooks(
        &self,
        cred: Credential,
        c: &AtomicBool,
        w: Duration,
    ) -> Result<Vec<WebhookSummary>, NotificationStorageError> {
        let policy = self.policy;
        let ss = Arc::clone(&self.secret_store);
        self.readers
            .read("notifications.list_webhooks", c, w, move |tx| {
                load_webhooks(tx, &ss, authorize(tx, &cred, policy)?.id())
            })?
    }

    pub fn create_webhook(
        &self,
        cred: Credential,
        new: NewWebhook,
        c: &AtomicBool,
        w: Duration,
    ) -> Result<WebhookSummary, NotificationStorageError> {
        let policy = self.policy;
        let ss = Arc::clone(&self.secret_store);
        self.shared
            .write("notifications.create_webhook", c, w, move |tx, _| {
                insert_webhook(tx, &ss, authorize(tx, &cred, policy)?.id(), new)
            })?
    }

    pub fn delete_webhook(
        &self,
        cred: Credential,
        id: String,
        c: &AtomicBool,
        w: Duration,
    ) -> Result<(), NotificationStorageError> {
        let policy = self.policy;
        let ss = Arc::clone(&self.secret_store);
        self.shared
            .write("notifications.delete_webhook", c, w, move |tx, _| {
                let tenant = authorize(tx, &cred, policy)?.id().to_owned();
                if tx.execute(
                    "DELETE FROM notification_webhooks WHERE tenant_id=?1 AND id=?2",
                    params![tenant, id],
                )? == 0
                {
                    return Err(NotificationStorageError::WebhookNotFound);
                }
                ss.delete_webhook_secret(&tenant, &id)
                    .map_err(WriterFailure::from)?;
                Ok(())
            })?
    }

    pub fn discord_webhook_url(
        &self,
        cred: Credential,
        c: &AtomicBool,
        w: Duration,
    ) -> Result<Option<String>, NotificationStorageError> {
        let policy = self.policy;
        let secret_store = self.secret_store.clone();
        self.readers
            .read("notifications.discord_url", c, w, move |tx| {
                read_discord_url(tx, &secret_store, authorize(tx, &cred, policy)?.id())
            })?
    }

    /// Records one event's delivery intents across matching enabled targets.
    pub fn enqueue_event(
        &self,
        cred: Credential,
        event_key: String,
        event_type: String,
        payload_json: String,
        c: &AtomicBool,
        w: Duration,
    ) -> Result<EnqueueResult, NotificationStorageError> {
        if event_key.trim().is_empty() || event_type.trim().is_empty() {
            return Err(NotificationStorageError::InvalidInput(
                "event_key and event_type must not be empty",
            ));
        }
        if serde_json::from_str::<serde::de::IgnoredAny>(&payload_json).is_err() {
            return Err(NotificationStorageError::InvalidInput(
                "payload_json must be valid JSON",
            ));
        }
        let policy = self.policy;
        let ss = self.secret_store.clone();
        let res = self
            .shared
            .write("notifications.enqueue_event", c, w, move |tx, _| {
                let t = authorize(tx, &cred, policy)?.id().to_owned();
                enqueue_in_tx(tx, &ss, &t, &event_key, &event_type, &payload_json)
            })?;
        if matches!(res, Ok(EnqueueResult::Enqueued { created }) if created > 0) {
            self.shared.notify_notification_wake();
        }
        res
    }

    pub fn list_deliveries(
        &self,
        cred: Credential,
        state_filter: Option<DeliveryState>,
        c: &AtomicBool,
        w: Duration,
    ) -> Result<Vec<DeliveryRecord>, NotificationStorageError> {
        let policy = self.policy;
        self.readers.read("notifications.list_deliveries", c, w, move |tx| {
            let tenant = authorize(tx, &cred, policy)?.id().to_owned();
            let mut stmt = tx.prepare("SELECT id,event_key,event_type,target_kind,target_id,state,attempts,last_status,last_error,created_at,updated_at FROM notification_deliveries WHERE tenant_id=?1 AND (?2 IS NULL OR state=?2) ORDER BY id DESC LIMIT ?3")?;
            let mut rows = stmt.query(params![tenant, state_filter.map(DeliveryState::as_str), LIST_LIMIT as i64])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? { out.push(delivery_from_row(row)?); }
            Ok(out)
        })?
    }

    pub fn reconcile(
        &self,
        cred: Credential,
        id: i64,
        answer: ReconcileAnswer,
        c: &AtomicBool,
        w: Duration,
    ) -> Result<DeliveryRecord, NotificationStorageError> {
        let policy = self.policy;
        let updated = self
            .shared
            .write("notifications.reconcile", c, w, move |tx, _| {
                let tenant = authorize(tx, &cred, policy)?.id().to_owned();
                reconcile_delivery(tx, &tenant, id, answer)
            })?;
        if answer == ReconcileAnswer::Retry && updated.is_ok() {
            self.shared.notify_notification_wake();
        }
        updated
    }

    pub fn claim_next_pending(
        &self,
        c: &AtomicBool,
        w: Duration,
    ) -> Result<Option<ClaimedDelivery>, NotificationStorageError> {
        let policy = self.policy;
        let secret_store = self.secret_store.clone();
        self.shared
            .write("notifications.claim_next", c, w, move |tx, _| {
                claim_next_for_tenant(tx, &secret_store, runtime_installation(tx, policy)?.id())
            })?
    }

    pub fn finish_delivery(
        &self,
        id: i64,
        end: DeliveryEnd,
        c: &AtomicBool,
        w: Duration,
    ) -> Result<bool, NotificationStorageError> {
        let policy = self.policy;
        self.shared
            .write("notifications.finish_delivery", c, w, move |tx, _| {
                settle_sending(tx, runtime_installation(tx, policy)?.id(), id, end)
            })?
    }
}

fn read_settings(tx: &Transaction<'_>, tenant: &str) -> Result<Settings, NotificationStorageError> {
    Ok(Settings {
        enabled: read_setting(tx, tenant, ENABLED_KEY)?.as_deref() == Some("1"),
        allow_private_targets: read_setting(tx, tenant, ALLOW_PRIVATE_KEY)?.as_deref() == Some("1"),
    })
}

fn write_bool(tx: &Transaction<'_>, tenant: &str, key: &str, val: bool) -> rusqlite::Result<()> {
    tx.execute("INSERT INTO app_settings(tenant_id,key,value) VALUES(?1,?2,?3) ON CONFLICT(tenant_id,key) DO UPDATE SET value=excluded.value",
        params![tenant, key, if val { "1" } else { "0" }])?;
    Ok(())
}

fn read_setting(tx: &Transaction<'_>, tenant: &str, key: &str) -> rusqlite::Result<Option<String>> {
    Ok(tx
        .query_row(
            "SELECT value FROM app_settings WHERE tenant_id=?1 AND key=?2",
            params![tenant, key],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .filter(|v| !v.is_empty()))
}

fn read_discord_url(
    tx: &Transaction<'_>,
    ss: &SecretStore,
    tenant: &str,
) -> Result<Option<String>, NotificationStorageError> {
    if let Some(url) = ss
        .get(tenant, DISCORD_URL_KEY)
        .map_err(WriterFailure::from)?
    {
        return Ok(Some(url));
    }
    Ok(read_setting(tx, tenant, DISCORD_URL_KEY)?)
}

fn load_webhooks(
    tx: &Transaction<'_>,
    ss: &SecretStore,
    tenant: &str,
) -> Result<Vec<WebhookSummary>, NotificationStorageError> {
    let mut stmt = tx.prepare("SELECT id,url,events_json,secret,enabled,created_at,updated_at FROM notification_webhooks WHERE tenant_id=?1 ORDER BY created_at ASC,id ASC")?;
    let mut rows = stmt.query([tenant])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get("id")?;
        let raw_url: String = row.get("url")?;
        let events: Vec<String> = serde_json::from_str(&row.get::<_, String>("events_json")?)
            .map_err(|_| NotificationStorageError::StoredRowInvalid { id: id.clone() })?;
        let leg: Option<String> = row.get("secret")?;
        let resolved = ss
            .read_webhook_secret(tenant, &id, leg.as_deref())
            .map_err(WriterFailure::from)?;
        out.push(WebhookSummary {
            id,
            url: shown_url(&raw_url).unwrap_or_else(|| "[REDACTED]".to_owned()),
            events,
            has_secret: resolved.as_deref().is_some_and(|s| !s.is_empty()),
            enabled: row.get::<_, i64>("enabled")? != 0,
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
        });
    }
    Ok(out)
}

fn insert_webhook(
    tx: &Transaction<'_>,
    ss: &SecretStore,
    tenant: &str,
    new: NewWebhook,
) -> Result<WebhookSummary, NotificationStorageError> {
    let count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM notification_webhooks WHERE tenant_id=?1",
        [tenant],
        |r| r.get(0),
    )?;
    if count >= MAX_WEBHOOKS as i64 {
        return Err(NotificationStorageError::WebhookLimitReached);
    }
    let url = new.url.trim().to_owned();
    if url.is_empty() {
        return Err(NotificationStorageError::InvalidInput("url is required"));
    }
    let events = if new.events.is_empty() {
        vec!["job.done".into(), "job.error".into()]
    } else {
        new.events
    };
    let events_json = serde_json::to_string(&events)
        .map_err(|e| WriterFailure::Internal(anyhow::Error::from(e)))?;
    let id = format!("wh-{}", hex::encode(rand::random::<[u8; 6]>()));
    let stamp = now(tx)?;
    let secret = new
        .secret
        .as_ref()
        .map(|s| s.expose().trim().to_owned())
        .filter(|s| !s.is_empty());
    tx.execute("INSERT INTO notification_webhooks(id,tenant_id,url,events_json,secret,enabled,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,1,?6,?6)",
        params![id, tenant, url, events_json, None::<&str>, stamp])?;
    if let Some(s) = secret.as_deref() {
        ss.write_webhook_secret(tenant, &id, Some(s))
            .map_err(WriterFailure::from)?;
    }
    Ok(WebhookSummary {
        id,
        url: shown_url(&url).unwrap_or_else(|| "[REDACTED]".to_owned()),
        events,
        has_secret: secret.is_some(),
        enabled: true,
        created_at: stamp.clone(),
        updated_at: stamp,
    })
}

/// Records one event's delivery intents inside the caller's transaction, with
/// no network I/O. `enqueue_event` and a Checkoff verify both call it; the
/// caller wakes the notification worker after its commit.
pub(crate) fn enqueue_in_tx(
    tx: &Transaction<'_>,
    secret_store: &crate::secret_store::SecretStore,
    tenant: &str,
    event_key: &str,
    event_type: &str,
    payload_json: &str,
) -> Result<EnqueueResult, NotificationStorageError> {
    if !read_settings(tx, tenant)?.enabled {
        return Ok(EnqueueResult::Disabled);
    }
    let stamp = now(tx)?;
    let mut created = 0usize;
    for (kind, target_id) in matching_targets(tx, secret_store, tenant, event_type)? {
        created += tx.execute(
            "INSERT OR IGNORE INTO notification_deliveries(tenant_id,event_key,event_type,target_kind,target_id,payload_json,state,attempts,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?6,'pending',0,?7,?7)",
            params![tenant, event_key, event_type, kind.as_str(), target_id, payload_json, stamp],
        )?;
    }
    Ok(EnqueueResult::Enqueued { created })
}

fn matching_targets(
    tx: &Transaction<'_>,
    secret_store: &crate::secret_store::SecretStore,
    tenant: &str,
    event_type: &str,
) -> Result<Vec<(TargetKind, String)>, NotificationStorageError> {
    let mut targets = Vec::new();
    let mut stmt = tx.prepare(
        "SELECT id,events_json,enabled FROM notification_webhooks WHERE tenant_id=?1 ORDER BY created_at ASC,id ASC",
    )?;
    let mut rows = stmt.query([tenant])?;
    while let Some(row) = rows.next()? {
        if row.get::<_, i64>("enabled")? == 0 {
            continue;
        }
        let id: String = row.get("id")?;
        let events: Vec<String> = serde_json::from_str(&row.get::<_, String>("events_json")?)
            .map_err(|_| NotificationStorageError::StoredRowInvalid { id: id.clone() })?;
        if events.iter().any(|e| e == event_type) {
            targets.push((TargetKind::Webhook, id));
        }
    }
    if discord_matches(tx, secret_store, tenant, event_type)? {
        targets.push((TargetKind::Discord, "default".to_owned()));
    }
    for (id, _) in ha_integrations(tx, tenant)? {
        targets.push((TargetKind::HomeAssistant, id));
    }
    Ok(targets)
}

fn discord_matches(
    tx: &Transaction<'_>,
    secret_store: &crate::secret_store::SecretStore,
    tenant: &str,
    event_type: &str,
) -> Result<bool, NotificationStorageError> {
    if read_discord_url(tx, secret_store, tenant)?.is_none() {
        return Ok(false);
    }
    let on_update = read_setting(tx, tenant, DISCORD_ON_UPDATE_KEY)?.as_deref() != Some("0");
    let on_sync = read_setting(tx, tenant, DISCORD_ON_SYNC_KEY)?.as_deref() == Some("1");
    Ok(match event_type {
        "source.updated" | "source.update_available" => on_update,
        "source.synced" | "source.sync_failed" => on_sync,
        _ => false,
    })
}

#[derive(Deserialize)]
struct StoredIntegrationHead {
    #[serde(rename = "type")]
    kind: Option<String>,
}

#[derive(Deserialize)]
struct StoredHomeAssistant {
    id: String,
    #[serde(default)]
    enabled: Option<bool>,
    config: StoredHomeAssistantConfig,
}

#[derive(Deserialize)]
struct StoredHomeAssistantConfig {
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(alias = "baseUrl")]
    base_url: String,
    #[serde(alias = "webhookId")]
    webhook_id: String,
}

fn ha_integrations(
    tx: &Transaction<'_>,
    tenant: &str,
) -> Result<Vec<(String, ClaimedTarget)>, NotificationStorageError> {
    let Some(raw) = read_setting(tx, tenant, INTEGRATIONS_KEY)? else {
        return Ok(Vec::new());
    };
    let Ok(items) = serde_json::from_str::<Vec<Box<RawValue>>>(&raw) else {
        return Ok(Vec::new());
    };
    Ok(items
        .into_iter()
        .filter_map(|item| {
            let head = serde_json::from_str::<StoredIntegrationHead>(item.get()).ok()?;
            if head.kind.as_deref() != Some("home_assistant") {
                return None;
            }
            let row = serde_json::from_str::<StoredHomeAssistant>(item.get()).ok()?;
            if row.enabled == Some(false) || row.config.enabled == Some(false) {
                return None;
            }
            let base_url = row.config.base_url.trim().to_owned();
            let webhook_id = row.config.webhook_id.trim().to_owned();
            (!row.id.is_empty() && !base_url.is_empty() && !webhook_id.is_empty()).then_some((
                row.id,
                ClaimedTarget::HomeAssistant {
                    base_url,
                    webhook_id,
                },
            ))
        })
        .collect())
}

fn claim_next_for_tenant(
    tx: &Transaction<'_>,
    secret_store: &crate::secret_store::SecretStore,
    tenant: &str,
) -> Result<Option<ClaimedDelivery>, NotificationStorageError> {
    let settings = read_settings(tx, tenant)?;
    if !settings.enabled {
        return Ok(None);
    }
    loop {
        let row: Option<(i64, String, String, String, String, String)> = tx
            .query_row(
                "SELECT id,event_key,event_type,target_kind,target_id,payload_json FROM notification_deliveries WHERE tenant_id=?1 AND state='pending' ORDER BY id ASC LIMIT 1",
                [tenant],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .optional()?;
        let Some((id, event_key, event_type, kind_raw, target_id, payload_json)) = row else {
            return Ok(None);
        };
        let kind = TargetKind::parse(&kind_raw)
            .ok_or_else(|| NotificationStorageError::StoredRowInvalid { id: id.to_string() })?;
        let stamp = now(tx)?;
        let Some(target) = resolve_target(tx, secret_store, tenant, kind, &target_id)? else {
            tx.execute(
                "UPDATE notification_deliveries SET state='failed', last_error='Target configuration missing or disabled', updated_at=?1 WHERE tenant_id=?2 AND id=?3 AND state='pending'",
                params![stamp, tenant, id],
            )?;
            continue;
        };
        tx.execute(
            "UPDATE notification_deliveries SET state='sending', attempts=attempts+1, last_error=NULL, last_status=NULL, updated_at=?1 WHERE tenant_id=?2 AND id=?3 AND state='pending'",
            params![stamp, tenant, id],
        )?;
        return Ok(Some(ClaimedDelivery {
            id,
            event_key,
            event_type,
            payload_json,
            target,
            allow_private_targets: settings.allow_private_targets,
        }));
    }
}

fn resolve_target(
    tx: &Transaction<'_>,
    ss: &SecretStore,
    tenant: &str,
    kind: TargetKind,
    target_id: &str,
) -> Result<Option<ClaimedTarget>, NotificationStorageError> {
    match kind {
        TargetKind::Webhook => {
            let row: Option<(String, Option<String>, i64)> = tx.query_row(
                "SELECT url,secret,enabled FROM notification_webhooks WHERE tenant_id=?1 AND id=?2", params![tenant, target_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            ).optional()?;
            match row {
                Some((url, leg, enabled)) if enabled != 0 => {
                    let resolved = ss
                        .read_webhook_secret(tenant, target_id, leg.as_deref())
                        .map_err(WriterFailure::from)?;
                    Ok(Some(ClaimedTarget::Webhook {
                        url,
                        secret: resolved.filter(|s| !s.is_empty()).map(Secret::new),
                    }))
                }
                _ => Ok(None),
            }
        }
        TargetKind::Discord => {
            Ok(read_discord_url(tx, ss, tenant)?.map(|url| ClaimedTarget::Discord { url }))
        }
        TargetKind::HomeAssistant => Ok(ha_integrations(tx, tenant)?
            .into_iter()
            .find(|(id, _)| id == target_id)
            .map(|(_, t)| t)),
    }
}

fn settle_sending(
    tx: &Transaction<'_>,
    tenant: &str,
    id: i64,
    end: DeliveryEnd,
) -> Result<bool, NotificationStorageError> {
    let (state, status, error): (&str, Option<i64>, Option<String>) = match end {
        DeliveryEnd::Delivered => ("delivered", None, None),
        DeliveryEnd::Failed { status, error } => (
            "failed",
            status.map(i64::from),
            Some(error.chars().take(512).collect()),
        ),
        DeliveryEnd::Unknown { error } => {
            ("unknown", None, Some(error.chars().take(512).collect()))
        }
    };
    let stamp = now(tx)?;
    Ok(tx.execute("UPDATE notification_deliveries SET state=?1, last_status=?2, last_error=?3, updated_at=?4 WHERE tenant_id=?5 AND id=?6 AND state='sending'",
        params![state, status, error, stamp, tenant, id])? > 0)
}

fn reconcile_delivery(
    tx: &Transaction<'_>,
    tenant: &str,
    id: i64,
    answer: ReconcileAnswer,
) -> Result<DeliveryRecord, NotificationStorageError> {
    let current =
        load_delivery(tx, tenant, id)?.ok_or(NotificationStorageError::DeliveryNotFound)?;
    let (next_state, clear_err) = match (current.state, answer) {
        (DeliveryState::Unknown | DeliveryState::Failed, ReconcileAnswer::Retry) => {
            (DeliveryState::Pending, true)
        }
        (DeliveryState::Unknown | DeliveryState::Failed, ReconcileAnswer::Dismiss) => {
            (DeliveryState::Dismissed, false)
        }
        (DeliveryState::Unknown, ReconcileAnswer::MarkDelivered) => {
            (DeliveryState::Delivered, true)
        }
        _ => return Err(NotificationStorageError::DeliveryStateConflict),
    };
    let stamp = now(tx)?;
    if clear_err {
        tx.execute("UPDATE notification_deliveries SET state=?1, last_error=NULL, last_status=NULL, updated_at=?2 WHERE tenant_id=?3 AND id=?4",
            params![next_state.as_str(), stamp, tenant, id])?;
    } else {
        tx.execute("UPDATE notification_deliveries SET state=?1, updated_at=?2 WHERE tenant_id=?3 AND id=?4",
            params![next_state.as_str(), stamp, tenant, id])?;
    }
    load_delivery(tx, tenant, id)?.ok_or(NotificationStorageError::DeliveryNotFound)
}

fn load_delivery(
    tx: &Transaction<'_>,
    tenant: &str,
    id: i64,
) -> Result<Option<DeliveryRecord>, NotificationStorageError> {
    tx.query_row("SELECT id,event_key,event_type,target_kind,target_id,state,attempts,last_status,last_error,created_at,updated_at FROM notification_deliveries WHERE tenant_id=?1 AND id=?2",
        params![tenant, id], |row| Ok(delivery_from_row(row))).optional()?.transpose()
}

fn delivery_from_row(row: &Row<'_>) -> Result<DeliveryRecord, NotificationStorageError> {
    let id: i64 = row.get("id")?;
    let invalid = || NotificationStorageError::StoredRowInvalid { id: id.to_string() };
    Ok(DeliveryRecord {
        id,
        event_key: row.get("event_key")?,
        event_type: row.get("event_type")?,
        target_kind: TargetKind::parse(&row.get::<_, String>("target_kind")?)
            .ok_or_else(invalid)?,
        target_id: row.get("target_id")?,
        state: DeliveryState::parse(&row.get::<_, String>("state")?).ok_or_else(invalid)?,
        attempts: row.get("attempts")?,
        last_status: row.get("last_status")?,
        last_error: row.get("last_error")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

fn now(tx: &Transaction<'_>) -> rusqlite::Result<String> {
    tx.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |r| {
        r.get(0)
    })
}

#[cfg(test)]
mod tests;
