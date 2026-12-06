//! Fixed application settings, including PAT and Discord configuration, stored in
//! `app_settings` as Node's `routes/settings.ts` stores them (GRE-1357).
//!
//! Every command runs on the writer thread and resolves the caller's tenant
//! from its credential in the same transaction. Commands name only the supported
//! fixed keys and the binding list, so this client cannot access other settings.

use crate::{Envelope, SettingSnapshot, Shared, WriterOwner, auth, read_model::Credential};
use anyhow::{Result, anyhow};
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use serde_json::Value;
use std::{
    sync::{Arc, atomic::AtomicBool, mpsc},
    time::Duration,
};

/// Node's setting key for the integration list.
const INTEGRATIONS_KEY: &str = "integrations";

/// Bytes of free space an import must leave on the data volume.
pub const IMPORT_RESERVE_KEY: &str = "import.free_space_reserve_bytes";

/// Used when the setting is missing or not a whole number of bytes.
pub const DEFAULT_IMPORT_RESERVE_BYTES: u64 = 5 * 1024 * 1024 * 1024;

/// Node's setting key for the source update-check polling interval in hours.
pub const SOURCE_UPDATE_CHECK_HOURS_KEY: &str = "source_update_check_hours";

/// Node's setting key for the timestamp of the last source update check.
pub const SOURCE_UPDATE_CHECK_LAST_RUN_AT_KEY: &str = "source_update_check_last_run_at";

/// Node's setting key shared by Discord notifications and source update-check.
pub const DISCORD_AUTO_SYNC_UPDATES_KEY: &str = "discord_auto_sync_updates";

/// Used when `source_update_check_hours` is missing, blank, or invalid.
pub const DEFAULT_SOURCE_UPDATE_INTERVAL_HOURS: u16 = 24;

/// Maximum allowed source update-check interval in hours (`0` disables polling).
pub const MAX_SOURCE_UPDATE_INTERVAL_HOURS: u16 = 168;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceUpdateCheck {
    pub interval_hours: u16,
    pub auto_sync_updates: bool,
    pub last_checked_at: Option<String>,
}

/// Parses `source_update_check_hours` using Node's `readStoredSourceUpdateIntervalHours`
/// contract: blank or invalid values fall back to `24`; `0` or whole numbers `1..=168`
/// are kept.
pub fn source_update_interval_hours(stored: Option<&str>) -> u16 {
    let Some(text) = stored.map(str::trim).filter(|text| !text.is_empty()) else {
        return DEFAULT_SOURCE_UPDATE_INTERVAL_HOURS;
    };
    let Ok(parsed) = text.parse::<f64>() else {
        return DEFAULT_SOURCE_UPDATE_INTERVAL_HOURS;
    };
    (0..=MAX_SOURCE_UPDATE_INTERVAL_HOURS)
        .find(|&hours| f64::from(hours) == parsed)
        .unwrap_or(DEFAULT_SOURCE_UPDATE_INTERVAL_HOURS)
}

/// The reserve an import must leave free. `0` is a stored choice. Anything
/// that is not a `u64` in decimal, including a missing row, is 5 GiB.
pub fn import_reserve_bytes(stored: Option<&str>) -> u64 {
    match stored {
        Some(text) => match text.parse::<u64>() {
            Ok(bytes) => bytes,
            Err(_) => {
                tracing::warn!(
                    "Import free-space reserve setting is not a byte count; using 5 GiB"
                );
                DEFAULT_IMPORT_RESERVE_BYTES
            }
        },
        None => DEFAULT_IMPORT_RESERVE_BYTES,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    DateFormat,
    BuildTracking,
    SpoolmanDefault,
    ExternalAccess,
    GithubPat,
    DiscordNotify,
    ImportReserve,
    SourceUpdateCheck,
}

impl Key {
    fn name(self) -> &'static str {
        match self {
            Self::DateFormat => "date_format",
            Self::BuildTracking => "build_tracking_assembly",
            Self::SpoolmanDefault => "default_spoolman_integration_id",
            Self::ExternalAccess => "external_access_mode",
            Self::GithubPat => "github_pat",
            Self::DiscordNotify => "discord_notify_webhook_url",
            Self::ImportReserve => IMPORT_RESERVE_KEY,
            Self::SourceUpdateCheck => SOURCE_UPDATE_CHECK_HOURS_KEY,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum Write {
    /// A date format id the caller has checked against Node's presets.
    DateFormat(String),
    /// Stored as `"1"` or `"0"`.
    BuildTracking(bool),
    /// A trimmed id. An empty id clears the default; any other id must name
    /// a stored Spoolman integration.
    SpoolmanDefault(String),
    GithubPat(String),
    DiscordNotify([Option<String>; 4]),
    /// Whole bytes. `0` stores a reserve of nothing.
    ImportReserve(u64),
    SourceUpdateCheck {
        interval_hours: Option<u16>,
        auto_sync_updates: Option<bool>,
    },
}

#[derive(Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The stored value; `None` when the row is missing or empty, as Node's
    /// `getSetting` reads it.
    Value(Option<String>),
    Written,
    DiscordNotify([Option<String>; 4]),
    /// The Spoolman id names no integration, or one of another type.
    NotSpoolman,
    Json(Value),
    SourceUpdateCheck(SourceUpdateCheck),
}

// Secret-bearing commands and outcomes must never reveal their payload in
// errors. Only the PAT and the Discord webhook URL are redacted.
impl std::fmt::Debug for Write {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DateFormat(value) => f.debug_tuple("DateFormat").field(value).finish(),
            Self::BuildTracking(value) => f.debug_tuple("BuildTracking").field(value).finish(),
            Self::SpoolmanDefault(value) => f.debug_tuple("SpoolmanDefault").field(value).finish(),
            Self::GithubPat(_) => f.write_str("GithubPat([REDACTED])"),
            Self::DiscordNotify([_, flags @ ..]) => f
                .debug_tuple("DiscordNotify")
                .field(&"[REDACTED]")
                .field(flags)
                .finish(),
            Self::ImportReserve(value) => f.debug_tuple("ImportReserve").field(value).finish(),
            Self::SourceUpdateCheck {
                interval_hours,
                auto_sync_updates,
            } => f
                .debug_struct("SourceUpdateCheck")
                .field("interval_hours", interval_hours)
                .field("auto_sync_updates", auto_sync_updates)
                .finish(),
        }
    }
}
impl std::fmt::Debug for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // A `GithubPat` read answers `Value`, so every value is redacted.
            Self::Value(_) => f.write_str("Value([REDACTED])"),
            Self::Written => f.write_str("Written"),
            Self::DiscordNotify([_, flags @ ..]) => f
                .debug_tuple("DiscordNotify")
                .field(&"[REDACTED]")
                .field(flags)
                .finish(),
            Self::NotSpoolman => f.write_str("NotSpoolman"),
            Self::Json(value) => f.debug_tuple("Json").field(value).finish(),
            Self::SourceUpdateCheck(state) => {
                f.debug_tuple("SourceUpdateCheck").field(state).finish()
            }
        }
    }
}
const DISCORD_KEYS: [&str; 4] = [
    "discord_notify_webhook_url",
    "discord_notify_on_update",
    "discord_notify_on_sync",
    DISCORD_AUTO_SYNC_UPDATES_KEY,
];

fn discord(
    tx: &Transaction<'_>,
    secret_store: &crate::secret_store::SecretStore,
    tenant: &str,
) -> Result<Outcome> {
    let mut values = [None, None, None, None];
    values[0] = read_secret_or_legacy(tx, secret_store, tenant, DISCORD_KEYS[0])?;
    for (value, key) in values[1..].iter_mut().zip(&DISCORD_KEYS[1..]) {
        *value = read(tx, tenant, key)?;
    }
    Ok(Outcome::DiscordNotify(values))
}

fn read_secret_or_legacy(
    tx: &Transaction<'_>,
    secret_store: &crate::secret_store::SecretStore,
    tenant: &str,
    key: &str,
) -> Result<Option<String>> {
    if let Some(value) = secret_store.get(tenant, key)? {
        return Ok(Some(value));
    }
    read(tx, tenant, key)
}

fn write_secret(
    tx: &Transaction<'_>,
    secret_store: &crate::secret_store::SecretStore,
    tenant: &str,
    key: &str,
    value: &str,
) -> Result<()> {
    tx.execute(
        "DELETE FROM app_settings WHERE tenant_id=?1 AND key=?2",
        params![tenant, key],
    )?;
    secret_store.set(tenant, key, value)
}

#[derive(Clone)]
pub struct AppSettingsClient {
    shared: Arc<Shared>,
    policy: auth::AuthPolicy,
}

pub(super) struct Reply(mpsc::Sender<Result<Outcome>>);

impl Reply {
    pub(super) fn send(self, outcome: Result<Outcome>) {
        let _ = self.0.send(outcome);
    }
}

pub(super) struct Command {
    credential: Credential,
    policy: auth::AuthPolicy,
    request: Request,
}

/// One atomic read or mutation of Node's printer binding list.
#[derive(Clone, Debug)]
pub enum Bindings {
    Get,
    Put(Value),
    Delete(String),
}

enum Request {
    Read(Key),
    Write(Write),
    Bindings(Bindings),
}

impl WriterOwner {
    pub fn app_settings_with_policy(&self, policy: auth::AuthPolicy) -> Result<AppSettingsClient> {
        auth::validate_policy(policy)?;
        Ok(AppSettingsClient {
            shared: self.client.shared.clone(),
            policy,
        })
    }
}

impl AppSettingsClient {
    pub fn read(
        &self,
        credential: Credential,
        key: Key,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<Outcome> {
        self.submit(credential, Request::Read(key), cancelled, wait)
    }

    pub fn write(
        &self,
        credential: Credential,
        write: Write,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<Outcome> {
        self.submit(credential, Request::Write(write), cancelled, wait)
    }

    pub fn bindings(
        &self,
        credential: Credential,
        change: Bindings,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<Outcome> {
        self.submit(credential, Request::Bindings(change), cancelled, wait)
    }

    fn submit(
        &self,
        credential: Credential,
        request: Request,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<Outcome> {
        let (reply, receiver) = mpsc::channel();
        let command = Command {
            credential,
            policy: self.policy,
            request,
        };
        let envelope = Envelope::AppSettings {
            command,
            reply: Reply(reply),
        };
        self.shared.admit(envelope, cancelled, wait)?;
        receiver.recv().map_err(|_| anyhow!("Storage stopped"))?
    }
}

pub(super) fn execute(
    connection: &mut Connection,
    secret_store: &Arc<crate::secret_store::SecretStore>,
    command: Command,
    admission: crate::writer_admission::Deadline,
) -> Result<Outcome> {
    let tx = match command.request {
        Request::Write(_) | Request::Bindings(Bindings::Put(_) | Bindings::Delete(_)) => {
            crate::writer_admission::begin_immediate(connection, admission)?
        }
        Request::Read(_) | Request::Bindings(Bindings::Get) => {
            connection.transaction_with_behavior(TransactionBehavior::Deferred)?
        }
    };
    let tenant = crate::read_model::read_tenant(&tx, &command.credential, command.policy)?;
    let outcome = match command.request {
        Request::Read(Key::GithubPat) => Outcome::Value(read_secret_or_legacy(
            &tx,
            secret_store,
            &tenant,
            Key::GithubPat.name(),
        )?),
        Request::Read(Key::DiscordNotify) => discord(&tx, secret_store, &tenant)?,
        Request::Read(Key::SourceUpdateCheck) => read_source_update_check(&tx, &tenant)?,
        Request::Read(key) => Outcome::Value(read(&tx, &tenant, key.name())?),
        Request::Bindings(change) => bindings(&tx, &tenant, change)?,
        Request::Write(Write::GithubPat(token)) => {
            write_secret(&tx, secret_store, &tenant, Key::GithubPat.name(), &token)?;
            Outcome::Written
        }
        Request::Write(Write::DiscordNotify(values)) => {
            if let Some(url) = &values[0] {
                write_secret(&tx, secret_store, &tenant, DISCORD_KEYS[0], url)?;
            }
            for (value, key) in values[1..].iter().zip(&DISCORD_KEYS[1..]) {
                if let Some(value) = value {
                    store_named(&tx, &tenant, key, value)?;
                }
            }
            discord(&tx, secret_store, &tenant)?
        }
        Request::Write(Write::DateFormat(format)) => store(&tx, &tenant, Key::DateFormat, &format)?,
        Request::Write(Write::BuildTracking(on)) => {
            store(&tx, &tenant, Key::BuildTracking, if on { "1" } else { "0" })?
        }
        Request::Write(Write::SpoolmanDefault(id)) => {
            if id.is_empty() || is_spoolman(read(&tx, &tenant, INTEGRATIONS_KEY)?, &id) {
                store(&tx, &tenant, Key::SpoolmanDefault, &id)?
            } else {
                Outcome::NotSpoolman
            }
        }
        Request::Write(Write::ImportReserve(bytes)) => {
            store(&tx, &tenant, Key::ImportReserve, &bytes.to_string())?
        }
        Request::Write(Write::SourceUpdateCheck {
            interval_hours,
            auto_sync_updates,
        }) => write_source_update_check(&tx, &tenant, interval_hours, auto_sync_updates)?,
    };
    tx.commit()?;
    Ok(outcome)
}

fn read(tx: &Transaction<'_>, tenant: &str, key: &str) -> Result<Option<String>> {
    Ok(match crate::snapshot(tx, tenant, key)? {
        SettingSnapshot::Stored { value } if !value.is_empty() => Some(value),
        _ => None,
    })
}

fn store(tx: &Transaction<'_>, tenant: &str, key: Key, value: &str) -> Result<Outcome> {
    store_named(tx, tenant, key.name(), value)?;
    Ok(Outcome::Written)
}

fn store_named(tx: &Transaction<'_>, tenant: &str, key: &str, value: &str) -> Result<()> {
    tx.execute(
        "INSERT INTO app_settings(tenant_id,key,value) VALUES(?1,?2,?3) ON CONFLICT(tenant_id,key) DO UPDATE SET value=excluded.value",
        params![tenant, key, value],
    )?;
    Ok(())
}

fn read_source_update_check(tx: &Transaction<'_>, tenant: &str) -> Result<Outcome> {
    let interval_hours =
        source_update_interval_hours(read(tx, tenant, SOURCE_UPDATE_CHECK_HOURS_KEY)?.as_deref());
    let auto_sync_updates = read(tx, tenant, DISCORD_AUTO_SYNC_UPDATES_KEY)?
        .as_deref()
        .unwrap_or("1")
        != "0";
    let last_checked_at = read(tx, tenant, SOURCE_UPDATE_CHECK_LAST_RUN_AT_KEY)?;
    Ok(Outcome::SourceUpdateCheck(SourceUpdateCheck {
        interval_hours,
        auto_sync_updates,
        last_checked_at,
    }))
}

fn write_source_update_check(
    tx: &Transaction<'_>,
    tenant: &str,
    interval_hours: Option<u16>,
    auto_sync_updates: Option<bool>,
) -> Result<Outcome> {
    if let Some(hours) = interval_hours {
        store_named(
            tx,
            tenant,
            SOURCE_UPDATE_CHECK_HOURS_KEY,
            &hours.to_string(),
        )?;
    }
    if let Some(enabled) = auto_sync_updates {
        store_named(
            tx,
            tenant,
            DISCORD_AUTO_SYNC_UPDATES_KEY,
            if enabled { "1" } else { "0" },
        )?;
    }
    read_source_update_check(tx, tenant)
}

/// Node's `getIntegrationConfig(repo, id)?.type === "spoolman"`: the first
/// array element that is an object with string `id` equal to `id`. Only its
/// `type` is read. Text `serde_json` cannot parse (such as an unpaired UTF-16
/// surrogate escape) holds no integrations here, where `JSON.parse` would
/// accept it.
fn is_spoolman(integrations: Option<String>, id: &str) -> bool {
    let Some(Value::Array(items)) = integrations.and_then(|text| serde_json::from_str(&text).ok())
    else {
        return false;
    };
    items
        .iter()
        .find(|item| item.is_object() && item["id"].as_str() == Some(id))
        .is_some_and(|item| item["type"].as_str() == Some("spoolman"))
}

/// Atomically reads or updates `printer.plan_bindings` in `app_settings` after
/// verifying the caller's credential inside the same writer transaction.
fn bindings(tx: &Transaction<'_>, tenant: &str, change: Bindings) -> Result<Outcome> {
    const KEY: &str = "printer.plan_bindings";
    let raw = read(tx, tenant, KEY)?;
    let mut list: Value = raw
        .map(|s| serde_json::from_str(&s))
        .transpose()?
        .unwrap_or(serde_json::json!([]));
    if matches!(change, Bindings::Get) {
        return Ok(Outcome::Json(serde_json::json!({"bindings": list})));
    }
    let items = list
        .as_array_mut()
        .ok_or_else(|| anyhow!("Invalid stored bindings"))?;
    let deleting = matches!(change, Bindings::Delete(_));
    match change {
        Bindings::Put(body) => {
            let id = body
                .get("integration_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let number = binding_profile_id(&body["profile_id"]);
            let stamp = crate::auth::timestamp_at(time::OffsetDateTime::now_utc());
            let entry = serde_json::json!({"integration_id": id, "profile_id": number, "updated_at": stamp});
            // Refuse to overwrite a corrupted binding list.
            if items.iter().any(Value::is_null) {
                return Err(anyhow!("Invalid stored bindings"));
            }
            if let Some(index) = items
                .iter()
                .position(|b| b["integration_id"].as_str() == Some(id))
            {
                items[index] = entry;
            } else {
                items.push(entry);
            }
        }
        Bindings::Delete(id) => {
            if items.iter().any(Value::is_null) {
                return Err(anyhow!("Invalid stored bindings"));
            }
            items.retain(|b| b["integration_id"].as_str() != Some(id.as_str()));
        }
        Bindings::Get => unreachable!(),
    }
    let stored = serde_json::to_string(&list)?;
    store_named(tx, tenant, KEY, &stored)?;
    Ok(Outcome::Json(if deleting {
        serde_json::json!({"ok":true})
    } else {
        serde_json::json!({"bindings":list})
    }))
}

fn binding_profile_id(value: &Value) -> Value {
    match value {
        Value::Number(number) => normalize_profile_number(number),
        Value::String(text) => parse_profile_number(text),
        _ => Value::Null,
    }
}

fn normalize_profile_number(number: &serde_json::Number) -> Value {
    if number.is_i64() || number.is_u64() {
        return Value::Number(number.clone());
    }
    number.as_f64().map(number_from_f64).unwrap_or(Value::Null)
}

fn parse_profile_number(text: &str) -> Value {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Value::Null;
    }
    if let Ok(integer) = trimmed.parse::<i64>() {
        return Value::Number(integer.into());
    }
    trimmed
        .parse::<f64>()
        .ok()
        .map(number_from_f64)
        .unwrap_or(Value::Null)
}

fn number_from_f64(float: f64) -> Value {
    if !float.is_finite() {
        return Value::Null;
    }
    if float.fract() == 0.0 && float >= (i64::MIN as f64) && float < (i64::MAX as f64) {
        return Value::Number((float as i64).into());
    }
    serde_json::Number::from_f64(float)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::{
        DEFAULT_IMPORT_RESERVE_BYTES, DEFAULT_SOURCE_UPDATE_INTERVAL_HOURS, Outcome, Write,
        binding_profile_id, import_reserve_bytes, is_spoolman, source_update_interval_hours,
    };
    use serde_json::json;

    #[test]
    fn app_settings_debug_redacts_only_secret_payloads() {
        assert_eq!(format!("{:?}", Outcome::Written), "Written");
        assert_eq!(format!("{:?}", Outcome::NotSpoolman), "NotSpoolman");
        assert_eq!(
            format!("{:?}", Write::BuildTracking(true)),
            "BuildTracking(true)"
        );
        assert_eq!(format!("{:?}", Write::ImportReserve(7)), "ImportReserve(7)");
        let flags = Some("1".to_owned());
        for text in [
            format!("{:?}", Write::GithubPat("obviously-fake-pat".into())),
            format!(
                "{:?}",
                Write::DiscordNotify([
                    Some("obviously-fake-hook".into()),
                    flags.clone(),
                    None,
                    None
                ])
            ),
            format!("{:?}", Outcome::Value(Some("obviously-fake-pat".into()))),
            format!(
                "{:?}",
                Outcome::DiscordNotify([Some("obviously-fake-hook".into()), flags, None, None])
            ),
        ] {
            assert!(text.contains("[REDACTED]"), "{text}");
            assert!(!text.contains("obviously-fake"), "{text}");
        }
        assert_eq!(
            format!(
                "{:?}",
                Write::DiscordNotify([
                    Some("obviously-fake-hook".into()),
                    Some("1".into()),
                    None,
                    None
                ])
            ),
            r#"DiscordNotify("[REDACTED]", [Some("1"), None, None])"#
        );
    }

    #[test]
    fn spoolman_lookup_takes_the_first_row_with_a_string_id() {
        let stored = r#"[null,{"id":5,"type":"spoolman"},{"id":"a","type":"spoolman"},{"id":"a","type":"moonraker"},{"id":"m","type":"moonraker"}]"#;
        let text = Some(stored.to_owned());
        assert!(is_spoolman(text.clone(), "a"));
        assert!(!is_spoolman(text.clone(), "5"));
        assert!(!is_spoolman(text.clone(), "m"));
        assert!(!is_spoolman(text, "missing"));
        assert!(!is_spoolman(None, "a"));
        assert!(!is_spoolman(Some("not json".into()), "a"));
        assert!(!is_spoolman(Some(r#"{"id":"a"}"#.into()), "a"));
    }

    #[test]
    fn import_reserve_defaults_to_five_gib_unless_the_row_is_a_whole_number() {
        assert_eq!(import_reserve_bytes(None), DEFAULT_IMPORT_RESERVE_BYTES);
        assert_eq!(
            import_reserve_bytes(Some("nope")),
            DEFAULT_IMPORT_RESERVE_BYTES
        );
        assert_eq!(
            import_reserve_bytes(Some("-1")),
            DEFAULT_IMPORT_RESERVE_BYTES
        );
        assert_eq!(import_reserve_bytes(Some("0")), 0);
        assert_eq!(
            import_reserve_bytes(Some("5368709120")),
            5 * 1024 * 1024 * 1024
        );
    }

    #[test]
    fn source_update_interval_defaults_to_24_unless_valid_whole_hours() {
        assert_eq!(
            source_update_interval_hours(None),
            DEFAULT_SOURCE_UPDATE_INTERVAL_HOURS
        );
        for blank_or_invalid in [
            "", "   ", "-1", "169", "1.5", "0.000001", "nope", "Infinity",
        ] {
            assert_eq!(
                source_update_interval_hours(Some(blank_or_invalid)),
                DEFAULT_SOURCE_UPDATE_INTERVAL_HOURS,
                "stored={blank_or_invalid:?}"
            );
        }
        assert_eq!(source_update_interval_hours(Some("0")), 0);
        assert_eq!(source_update_interval_hours(Some("1")), 1);
        assert_eq!(source_update_interval_hours(Some("24")), 24);
        assert_eq!(source_update_interval_hours(Some(" 12.0 ")), 12);
        assert_eq!(source_update_interval_hours(Some("168")), 168);
    }

    #[test]
    fn binding_profile_id_accepts_numbers_and_numeric_strings_without_js_coercions() {
        assert_eq!(binding_profile_id(&json!(null)), json!(null));
        assert_eq!(binding_profile_id(&json!(12)), json!(12));
        assert_eq!(binding_profile_id(&json!(12.0)), json!(12));
        assert_eq!(binding_profile_id(&json!(12.5)), json!(12.5));
        assert_eq!(binding_profile_id(&json!("14")), json!(14));
        assert_eq!(binding_profile_id(&json!(" 14 ")), json!(14));
        assert_eq!(binding_profile_id(&json!("12.0")), json!(12));
        assert_eq!(binding_profile_id(&json!("12.5")), json!(12.5));
        for invalid in [
            json!(""),
            json!("   "),
            json!("not-a-number"),
            json!("Infinity"),
            json!("NaN"),
            json!(true),
            json!(false),
            json!([]),
            json!({ "id": 1 }),
        ] {
            assert_eq!(binding_profile_id(&invalid), json!(null), "input={invalid}");
        }
    }
}
