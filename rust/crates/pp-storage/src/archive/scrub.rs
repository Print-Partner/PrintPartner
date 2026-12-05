//! Scrubs plaintext credentials, tokens, webhooks, and sessions from a temporary
//! backup database snapshot before it is tarred (ADR 0018, GRE-2165).

use anyhow::{Context, Result, anyhow, ensure};
use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior, params};
use serde_json::{Map, Value};
use std::path::Path;
use url::Url;

const SCRUBBED_TABLES: [&str; 4] = [
    "notification_webhooks",
    "sessions",
    "password_reset_tokens",
    "plan_shares",
];

const SECRET_NORMALIZED_KEYS: &[&str] = &[
    "apikey",
    "apikeys",
    "password",
    "passwords",
    "passwd",
    "accesscode",
    "accesscodes",
    "token",
    "tokens",
    "secret",
    "secrets",
    "webhooksecret",
    "webhookurl",
    "webhookid",
    "authorization",
    "cookie",
    "cookies",
    "pat",
    "privatekey",
    "clientsecret",
    "refreshtoken",
    "bearer",
    "credential",
    "credentials",
];

const SECRET_SNAKE_SUBSTRINGS: &[&str] = &[
    "_secret",
    "_token",
    "_password",
    "_api_key",
    "_access_code",
    "_webhook",
];

const SECRET_SNAKE_WORDS: &[&str] = &[
    "secret",
    "secrets",
    "token",
    "password",
    "passwd",
    "authorization",
    "cookie",
    "cookies",
    "pat",
    "bearer",
    "credential",
    "credentials",
];

const URL_NORMALIZED_KEYS: &[&str] = &[
    "baseurl",
    "url",
    "endpoint",
    "hosturl",
    "webhook",
    "ollamaurl",
];

const URL_SCHEMES: [&str; 6] = [
    "http://", "https://", "ws://", "wss://", "mqtt://", "mqtts://",
];

/// Scrubs all plaintext secrets, credentialed URL parts, and ephemeral auth/share
/// tables from a temporary backup copy `snapshot` without touching the live DB.
pub(super) fn scrub_snapshot(snapshot: &Path) -> Result<()> {
    let mut conn = Connection::open_with_flags(snapshot, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .context("Open backup snapshot for secret scrubbing")?;
    conn.pragma_update(None, "secure_delete", "ON")
        .context("Enable secure_delete on backup snapshot")?;
    let secure_delete: i64 = conn
        .query_row("PRAGMA secure_delete", [], |row| row.get(0))
        .context("Read secure_delete pragma on backup snapshot")?;
    ensure!(
        secure_delete == 1,
        "Failed to enable secure_delete on backup snapshot"
    );
    conn.pragma_update(None, "journal_mode", "DELETE")
        .context("Set DELETE journal mode on backup snapshot")?;

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .context("Start transaction on backup snapshot")?;
    scrub_app_settings(&tx)?;
    for table in SCRUBBED_TABLES {
        if table_exists(&tx, table)? {
            tx.execute(&format!("DELETE FROM {table}"), [])
                .with_context(|| format!("Clear secret table {table} in backup snapshot"))?;
        }
    }
    tx.commit()
        .context("Commit scrubbed backup snapshot transaction")?;

    conn.pragma_update(None, "journal_mode", "DELETE")
        .context("Finalize DELETE journal mode on backup snapshot")?;
    compact_snapshot(conn, snapshot)
}

fn compact_snapshot(conn: Connection, snapshot: &Path) -> Result<()> {
    let parent = snapshot
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let compacted = parent.join(format!(
        ".scrub-vacuum-{}.db",
        hex::encode(rand::random::<[u8; 8]>())
    ));
    let compacted_str = compacted
        .to_str()
        .ok_or_else(|| anyhow!("Snapshot compaction path is not valid UTF-8"))?;
    let vacuum_result = conn
        .execute("VACUUM INTO ?1", [compacted_str])
        .context("Compact scrubbed backup snapshot");
    let close_result = conn
        .close()
        .map_err(|(_, error)| error)
        .context("Close backup snapshot after compaction");
    if let Err(error) = vacuum_result {
        let _ = std::fs::remove_file(&compacted);
        return Err(error);
    }
    if let Err(error) = close_result {
        let _ = std::fs::remove_file(&compacted);
        return Err(error);
    }
    if let Err(error) = pp_os::publish_rename(&compacted, snapshot) {
        let _ = std::fs::remove_file(&compacted);
        return Err(error).context("Replace backup snapshot with compacted copy");
    }
    Ok(())
}

fn table_exists(conn: &Connection, name: &str) -> Result<bool> {
    let exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            [name],
            |row| row.get(0),
        )
        .with_context(|| format!("Check existence of table {name}"))?;
    Ok(exists)
}

fn scrub_app_settings(tx: &Transaction<'_>) -> Result<()> {
    if !table_exists(tx, "app_settings")? {
        return Ok(());
    }
    tx.execute(
        "DELETE FROM app_settings WHERE key IN ('github_pat', 'discord_notify_webhook_url', 'integration_webhooks_v1', 'api_keys_v1')",
        [],
    )
    .context("Delete secret settings from backup snapshot")?;

    let rows: Vec<(i64, String)> = {
        let mut stmt = tx
            .prepare("SELECT rowid, value FROM app_settings WHERE key = 'integrations' ORDER BY rowid ASC")
            .context("Query integrations settings in backup snapshot")?;
        let mut mapped = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        let mut collected = Vec::new();
        while let Some(row) = mapped.next().transpose()? {
            collected.push(row);
        }
        collected
    };

    for (rowid, raw) in rows {
        if raw.is_empty() {
            continue;
        }
        let mut value: Value = serde_json::from_str(&raw)
            .map_err(|_| anyhow!("Corrupt integrations JSON in backup snapshot"))?;
        ensure!(
            value.is_array() || value.is_object(),
            "Integrations setting in backup snapshot must be a JSON array or object"
        );
        sanitize_json_value(&mut value, None);
        let scrubbed =
            serde_json::to_string(&value).context("Serialize scrubbed integrations JSON")?;
        if scrubbed != raw {
            tx.execute(
                "UPDATE app_settings SET value = ?1 WHERE rowid = ?2",
                params![scrubbed, rowid],
            )
            .context("Update scrubbed integrations JSON in backup snapshot")?;
        }
    }
    Ok(())
}

fn to_snake_ascii(key: &str) -> String {
    let mut snake = String::with_capacity(key.len() + 4);
    let mut prev_lower_or_digit = false;
    for ch in key.chars() {
        if ch.is_ascii_uppercase() && prev_lower_or_digit {
            snake.push('_');
        }
        prev_lower_or_digit = ch.is_ascii_lowercase() || ch.is_ascii_digit();
        snake.push(if ch == '-' {
            '_'
        } else {
            ch.to_ascii_lowercase()
        });
    }
    snake
}

fn normalize_key(key: &str) -> String {
    key.chars()
        .filter(|&ch| ch != '_' && ch != '-')
        .map(|ch| ch.to_ascii_lowercase())
        .collect()
}

fn is_secret_key(key: &str, value: &Value) -> bool {
    let snake = to_snake_ascii(key);
    // Numeric AI-assistant quota knobs are not secrets unless stored as strings.
    if matches!(snake.as_str(), "max_tokens" | "daily_token_budget") && !value.is_string() {
        return false;
    }
    let normalized = normalize_key(key);
    if SECRET_NORMALIZED_KEYS.contains(&normalized.as_str()) {
        return true;
    }
    if SECRET_SNAKE_SUBSTRINGS
        .iter()
        .any(|needle| snake.contains(needle))
    {
        return true;
    }
    snake
        .split('_')
        .any(|word| SECRET_SNAKE_WORDS.contains(&word))
}

fn is_url_key(key: &str) -> bool {
    let normalized = normalize_key(key);
    URL_NORMALIZED_KEYS.contains(&normalized.as_str())
}

fn starts_with_url_scheme(value: &str) -> bool {
    let trimmed = value.trim_start();
    URL_SCHEMES.iter().any(|scheme| {
        trimmed
            .get(..scheme.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(scheme))
    })
}

fn sanitize_url_string(raw: &str, url_key: bool) -> String {
    let has_scheme = starts_with_url_scheme(raw);
    if !url_key && !has_scheme {
        return raw.to_owned();
    }
    match Url::parse(raw) {
        Ok(mut parsed) => {
            let plain = parsed.username().is_empty()
                && parsed.password().is_none()
                && parsed.query().is_none()
                && parsed.fragment().is_none()
                && !raw.contains(['@', '?', '#']);
            if plain {
                return raw.to_owned();
            }
            let _ = parsed.set_username("");
            let _ = parsed.set_password(None);
            parsed.set_query(None);
            parsed.set_fragment(None);
            parsed.into()
        }
        Err(_) => {
            if has_scheme || raw.contains("://") || raw.contains(['@', '?', '#']) {
                String::new()
            } else {
                raw.to_owned()
            }
        }
    }
}

fn sanitize_json_value(value: &mut Value, parent_key: Option<&str>) {
    match value {
        Value::Object(map) => {
            let taken = std::mem::take(map);
            let mut cleaned = Map::with_capacity(taken.len());
            for (key, mut child) in taken {
                if is_secret_key(&key, &child) {
                    continue;
                }
                sanitize_json_value(&mut child, Some(&key));
                cleaned.insert(key, child);
            }
            *map = cleaned;
        }
        Value::Array(items) => {
            for item in items {
                sanitize_json_value(item, None);
            }
        }
        Value::String(text) => {
            let url_key = parent_key.is_some_and(is_url_key);
            let sanitized = sanitize_url_string(text, url_key);
            if sanitized != *text {
                *text = sanitized;
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::scrub_snapshot;
    use rusqlite::Connection;
    use serde_json::{Value, json};
    use std::os::unix::fs::PermissionsExt;

    fn scratch_dir() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("pp-scrub-unit")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
            .unwrap()
    }

    #[test]
    fn minimal_app_settings_only_db_scrubs_without_extra_tables() {
        let dir = scratch_dir();
        let snapshot = dir.path().join("minimal.db");
        {
            let conn = Connection::open(&snapshot).unwrap();
            conn.execute_batch(
                "CREATE TABLE app_settings(tenant_id TEXT, key TEXT, value TEXT);
                 INSERT INTO app_settings VALUES
                   ('default', 'github_pat', 'MIN_SENTINEL_PAT'),
                   ('default', 'discord_notify_webhook_url', 'https://discord.com/api/webhooks/1/MIN_SENTINEL_DISCORD'),
                   ('default', 'integration_webhooks_v1', '[{\"secret\":\"MIN_SENTINEL_WH\"}]'),
                   ('default', 'api_keys_v1', '[{\"id\":\"k1\",\"keyHash\":\"MIN_SENTINEL_API_KEY\"}]'),
                   ('default', 'integrations', '[{\"id\":\"m1\",\"type\":\"moonraker\",\"name\":\"Moon\",\"config\":{\"base_url\":\"http://u:MIN_SENTINEL_UPW@moon.invalid:7125/p?api_key=MIN_SENTINEL_UQ#f\",\"api_key\":\"MIN_SENTINEL_MKEY\",\"enabled\":true}}]'),
                   ('default', 'date_format', 'iso');",
            )
            .unwrap();
        }

        scrub_snapshot(&snapshot).unwrap();

        let raw_bytes = std::fs::read(&snapshot).unwrap();
        for sentinel in [
            b"MIN_SENTINEL_PAT".as_slice(),
            b"MIN_SENTINEL_DISCORD",
            b"MIN_SENTINEL_WH",
            b"MIN_SENTINEL_API_KEY",
            b"MIN_SENTINEL_UPW",
            b"MIN_SENTINEL_UQ",
            b"MIN_SENTINEL_MKEY",
        ] {
            assert!(
                !raw_bytes.windows(sentinel.len()).any(|w| w == sentinel),
                "sentinel leaked in raw bytes: {}",
                String::from_utf8_lossy(sentinel)
            );
        }

        let conn = Connection::open(&snapshot).unwrap();
        let integrity: String = conn
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .unwrap();
        assert_eq!(integrity, "ok");
        let journal: String = conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        assert_eq!(journal, "delete");
        let freelist: i64 = conn
            .query_row("PRAGMA freelist_count", [], |row| row.get(0))
            .unwrap();
        assert_eq!(freelist, 0);

        let date_format: String = conn
            .query_row(
                "SELECT value FROM app_settings WHERE tenant_id='default' AND key='date_format'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(date_format, "iso");

        let integrations: String = conn
            .query_row(
                "SELECT value FROM app_settings WHERE tenant_id='default' AND key='integrations'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let parsed: Value = serde_json::from_str(&integrations).unwrap();
        assert_eq!(
            parsed,
            json!([{
                "id": "m1",
                "type": "moonraker",
                "name": "Moon",
                "config": {
                    "base_url": "http://moon.invalid:7125/p",
                    "enabled": true
                }
            }])
        );
    }

    #[test]
    fn key_and_url_sanitization_preserves_non_secrets_and_strips_all_secret_variants() {
        let dir = scratch_dir();
        let snapshot = dir.path().join("edges.db");
        let input = json!([{
            "id": "edge-1",
            "type": "ai_assistant",
            "name": "Edge",
            "file_path": "kept/file/path",
            "config": {
                "base_url": "http://moon.invalid:7125",
                "baseUrl": "https://user:EDGE_SECRET_1@host.invalid:8443/v1?token=EDGE_SECRET_2#EDGE_SECRET_3",
                "url": "http://user:EDGE_SECRET_4@bad host/?k=1",
                "endpoint": "not a url",
                "host_url": "ws://u:EDGE_SECRET_5@ws.invalid:9000/s?a=1",
                "hostUrl": "wss://u:EDGE_SECRET_6@wss.invalid:9443/s#frag",
                "webhook": "mqtt://u:EDGE_SECRET_7@mqtt.invalid:1883/t?q=1",
                "host": "mqtts://u:EDGE_SECRET_8@mqtts.invalid:8883/dev",
                "apiKey": "EDGE_SECRET_9",
                "API_KEY": "EDGE_SECRET_10",
                "search_api_key": "EDGE_SECRET_11",
                "searchApiKey": "EDGE_SECRET_12",
                "x-api-key": "EDGE_SECRET_13",
                "lanAccessCode": "EDGE_SECRET_14",
                "github_pat": "EDGE_SECRET_15",
                "max_tokens": 4096,
                "daily_token_budget": 100_000,
                "username": "maker",
                "storage": "usb",
                "entity_id": "sensor.p1",
                "serial": "01P00A000000001"
            }
        }]);
        {
            let conn = Connection::open(&snapshot).unwrap();
            conn.execute_batch("CREATE TABLE app_settings(tenant_id TEXT, key TEXT, value TEXT);")
                .unwrap();
            conn.execute(
                "INSERT INTO app_settings VALUES('default', 'integrations', ?1)",
                [input.to_string()],
            )
            .unwrap();
        }

        scrub_snapshot(&snapshot).unwrap();

        let conn = Connection::open(&snapshot).unwrap();
        let scrubbed: String = conn
            .query_row(
                "SELECT value FROM app_settings WHERE key='integrations'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        for idx in 1..=15 {
            let needle = format!("EDGE_SECRET_{idx}");
            assert!(!scrubbed.contains(&needle), "{needle} in {scrubbed}");
        }
        let parsed: Value = serde_json::from_str(&scrubbed).unwrap();
        assert_eq!(
            parsed,
            json!([{
                "id": "edge-1",
                "type": "ai_assistant",
                "name": "Edge",
                "file_path": "kept/file/path",
                "config": {
                    "base_url": "http://moon.invalid:7125",
                    "baseUrl": "https://host.invalid:8443/v1",
                    "url": "",
                    "endpoint": "not a url",
                    "host_url": "ws://ws.invalid:9000/s",
                    "hostUrl": "wss://wss.invalid:9443/s",
                    "webhook": "mqtt://mqtt.invalid:1883/t",
                    "host": "mqtts://mqtts.invalid:8883/dev",
                    "max_tokens": 4096,
                    "daily_token_budget": 100_000,
                    "username": "maker",
                    "storage": "usb",
                    "entity_id": "sensor.p1",
                    "serial": "01P00A000000001"
                }
            }])
        );
    }
}
