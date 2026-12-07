use super::{
    SecretMigrationReport, SecretStore, SecretValue,
    integrations::{
        URL_KEYS, canonical_integration_field, integration_scoped_key, integration_secret_key,
        integration_url_secret_key, notification_webhook_secret_key,
    },
};
use anyhow::{Result, ensure};
use rusqlite::{Connection, params};
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use url::Url;

const SECRET_KEYS: &str = "apikey,apikeys,password,passwords,passwd,accesscode,accesscodes,\
token,tokens,secret,secrets,webhooksecret,webhookurl,authorization,cookie,cookies,pat,\
privatekey,clientsecret,refreshtoken,bearer,credential,credentials";
const SECRET_WORDS: &str = "secret,secrets,token,password,passwd,authorization,\
cookie,cookies,pat,bearer,credential,credentials";

struct MigrationPlan {
    pending: Vec<(String, String, String, SecretValue)>,
    updates: Vec<(i64, String)>,
    flags: [bool; 3], // [has_app_settings, has_settings, has_webhooks]
}

fn collect_migration_plan(tx: &Connection) -> Result<MigrationPlan> {
    let has_app = table_exists(tx, "app_settings")?;
    let mut plan = MigrationPlan {
        pending: Vec::new(),
        updates: Vec::new(),
        flags: [has_app, false, false],
    };
    if has_app {
        let q1 = "SELECT tenant_id, key, value FROM app_settings \
                  WHERE key IN ('github_pat', 'discord_notify_webhook_url') ORDER BY tenant_id, key";
        for (t, k, raw) in query_triples::<String>(tx, q1)? {
            plan.flags[1] = true;
            plan.pending.push((t, k.clone(), k, SecretValue::new(raw)));
        }
        let q2 = "SELECT rowid, tenant_id, value FROM app_settings WHERE key = 'integrations' ORDER BY rowid";
        for (rowid, t, raw) in query_triples::<i64>(tx, q2)? {
            if raw.trim().is_empty() {
                continue;
            }
            let err = |_| anyhow::anyhow!("Corrupt integrations JSON");
            let mut v: Value = serde_json::from_str(&raw).map_err(err)?;
            ensure!(v.is_array() || v.is_object(), "Integrations must be JSON");
            if extract_integrations_value(&t, &mut v, &mut plan.pending)? {
                let s = serde_json::to_string(&v)?;
                if s != raw {
                    plan.updates.push((rowid, s));
                }
            }
        }
    }
    if table_exists(tx, "notification_webhooks")? {
        let q3 = "SELECT tenant_id, id, secret FROM notification_webhooks WHERE secret IS NOT NULL ORDER BY tenant_id, id";
        for (t, id, sec) in query_triples::<String>(tx, q3)? {
            plan.flags[2] = true;
            let k = notification_webhook_secret_key(&id);
            let sv = SecretValue::new(sec);
            plan.pending
                .push((t, k, "notification_webhooks.secret".into(), sv));
        }
    }
    Ok(plan)
}

fn write_and_scrub_plan(
    tx: &Connection,
    store: &SecretStore,
    plan: MigrationPlan,
) -> Result<(SecretMigrationReport, Vec<String>)> {
    let (mut report, mut labels) = (SecretMigrationReport::default(), BTreeSet::new());
    for (t, key, lbl, val) in &plan.pending {
        labels.insert(lbl.clone());
        if val.expose().trim().is_empty() {
            report.cleared_empty += 1;
            continue;
        }
        if store.get(t, key)?.is_some() {
            report.retained_existing += 1;
            continue;
        }
        store.set(t, key, val.expose())?;
        let ok = store.get(t, key)?.as_deref() == Some(val.expose());
        ensure!(ok, "Secret migration read-back failed for {lbl}");
        report.migrated += 1;
    }
    if plan.flags[0] && plan.flags[1] {
        let q =
            "DELETE FROM app_settings WHERE key IN ('github_pat', 'discord_notify_webhook_url')";
        tx.execute(q, params![])?;
    }
    let u = "UPDATE app_settings SET value = ?1 WHERE rowid = ?2";
    for (rowid, s) in plan.updates {
        tx.execute(u, params![s, rowid])?;
    }
    if plan.flags[2] {
        let q = "UPDATE notification_webhooks SET secret = NULL WHERE secret IS NOT NULL";
        tx.execute(q, params![])?;
    }
    Ok((report, labels.into_iter().collect()))
}

/// Migrates `github_pat`, `discord_notify_webhook_url`, `integrations`
/// credentials/URL credentials, and `notification_webhooks.secret` out of
/// SQLite into `secret_store` inside one immediate writer transaction.
pub(crate) fn migrate_from_sqlite(
    connection: &mut Connection,
    secret_store: &SecretStore,
    admission: crate::writer_admission::Deadline,
) -> Result<SecretMigrationReport> {
    let tx = crate::writer_admission::begin_immediate(connection, admission)?;
    let plan = collect_migration_plan(&tx)?;
    if plan.pending.is_empty() && plan.updates.is_empty() {
        tx.commit()?;
        return Ok(SecretMigrationReport::default());
    }
    let (report, keys) = write_and_scrub_plan(&tx, secret_store, plan)?;
    tx.commit()?;
    tracing::info!(
        migrated = report.migrated,
        retained_existing = report.retained_existing,
        cleared_empty = report.cleared_empty,
        ?keys,
        "Migrated credentials out of SQLite into SecretStore"
    );
    Ok(report)
}

fn query_triples<A: rusqlite::types::FromSql>(
    tx: &Connection,
    sql: &str,
) -> Result<Vec<(A, String, String)>> {
    let mut stmt = tx.prepare(sql)?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    rows.collect::<std::result::Result<Vec<_>, _>>()
        .map_err(Into::into)
}

fn table_exists(conn: &Connection, name: &str) -> Result<bool> {
    let q = "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)";
    Ok(conn.query_row(q, [name], |r| r.get(0))?)
}

fn to_snake_ascii(key: &str) -> String {
    let (mut snake, mut prev) = (String::with_capacity(key.len() + 4), false);
    for ch in key.chars() {
        if ch.is_ascii_uppercase() && prev {
            snake.push('_');
        }
        prev = ch.is_ascii_lowercase() || ch.is_ascii_digit();
        snake.push(if ch == '-' {
            '_'
        } else {
            ch.to_ascii_lowercase()
        });
    }
    snake
}

fn csv_has(csv: &str, needle: &str) -> bool {
    csv.split(',').any(|w| w == needle)
}

fn is_secret_key(key: &str, value: &Value) -> bool {
    let snake = to_snake_ascii(key);
    let norm = snake.replace('_', "");
    // Home Assistant webhook IDs are routing identifiers required by HA notifications.
    let budget = matches!(snake.as_str(), "max_tokens" | "daily_token_budget");
    if norm == "webhookid" || (budget && !value.is_string()) {
        return false;
    }
    let sfx = "_secret,_token,_password,_api_key,_access_code,_webhook";
    csv_has(SECRET_KEYS, &norm)
        || sfx.split(',').any(|s| snake.contains(s))
        || snake.split('_').any(|w| csv_has(SECRET_WORDS, w))
}

fn unparsed_url_secret(raw: &str, eligible: bool) -> Option<(Option<String>, String)> {
    let cred = ["@", "password=", "api_key=", "token=", "access_code="]
        .iter()
        .any(|k| raw.contains(k));
    (eligible && cred).then(|| {
        let p = (!raw.trim().is_empty()).then(|| serde_json::json!({ "raw": raw }).to_string());
        (p, String::new())
    })
}

pub(crate) fn extract_url_credentials(raw: &str, url_k: bool) -> Option<(Option<String>, String)> {
    let s = raw.trim_start().split_once("://");
    let scheme =
        s.is_some_and(|(p, _)| csv_has("http,https,ws,wss,mqtt,mqtts", &p.to_ascii_lowercase()));
    if !url_k && !scheme {
        return None;
    }
    let Ok(mut parsed) = Url::parse(raw) else {
        return unparsed_url_secret(raw, scheme || (url_k && raw.contains("://")));
    };
    let user = (!parsed.username().is_empty()).then(|| parsed.username().to_owned());
    let pass = parsed.password().map(str::to_owned);
    let query = parsed.query().map(str::to_owned);
    let sec_q = parsed
        .query_pairs()
        .any(|(k, _)| is_secret_key(&k, &Value::Null));
    if user.is_none() && pass.is_none() && !sec_q {
        return None;
    }
    let mut obj = Map::new();
    for (k, v) in [("username", user), ("password", pass), ("query", query)] {
        if let Some(val) = v {
            obj.insert(k.to_owned(), Value::String(val));
        }
    }
    let _ = (parsed.set_username(""), parsed.set_password(None));
    parsed.set_query(None);
    parsed.set_fragment(None);
    Some((serde_json::to_string(&obj).ok(), parsed.into()))
}

fn extract_integrations_value(
    tenant: &str,
    root: &mut Value,
    pending: &mut Vec<(String, String, String, SecretValue)>,
) -> Result<bool> {
    let items: Vec<&mut Map<String, Value>> = match root {
        Value::Array(v) => v.iter_mut().filter_map(Value::as_object_mut).collect(),
        Value::Object(m) => match m.get_mut("integrations") {
            Some(Value::Array(v)) => v.iter_mut().filter_map(Value::as_object_mut).collect(),
            _ => vec![m],
        },
        _ => Vec::new(),
    };
    let mut changed = false;
    for obj in items {
        let id_s = obj.get("id").and_then(Value::as_str).map(str::trim);
        let id = id_s.filter(|s| !s.is_empty()).map(str::to_owned);
        let mut ctx = SecretExtractor {
            tenant,
            id: id.as_deref().unwrap_or(""),
            ..Default::default()
        };
        if let Some(cfg) = obj.get_mut("config") {
            ctx.walk(cfg, &[], true)?;
        }
        for key in obj.keys().cloned().collect::<Vec<_>>() {
            if !csv_has("config,id,type,name,created_at,updated_at,revision", &key)
                && let Some(mut c) = obj.remove(&key)
                && !ctx.entry(&key, &mut c, &[&key], true)?
            {
                obj.insert(key, c);
            }
        }
        ensure!(
            ctx.pending.is_empty() || id.is_some(),
            "Integration row missing id"
        );
        pending.extend(ctx.pending);
        changed |= ctx.changed;
    }
    Ok(changed)
}

#[derive(Default)]
struct SecretExtractor<'a> {
    tenant: &'a str,
    id: &'a str,
    claimed: BTreeSet<String>,
    pending: Vec<(String, String, String, SecretValue)>,
    changed: bool,
}

impl<'a> SecretExtractor<'a> {
    fn push(&mut self, key: String, label: String, val: String) {
        self.pending
            .push((self.tenant.into(), key, label, SecretValue::new(val)));
    }

    fn walk_object(
        &mut self,
        map: &mut Map<String, Value>,
        path: &[&str],
        direct: bool,
    ) -> Result<()> {
        let mut keys: Vec<String> = map.keys().cloned().collect();
        keys.sort_by_key(|k| matches!(k.as_str(), "apiKey" | "accessCode"));
        let mut cleaned = Map::with_capacity(keys.len());
        for key in keys {
            if let Some(mut child) = map.remove(&key) {
                let mut next = path.to_vec();
                next.push(&key);
                if !self.entry(&key, &mut child, &next, direct)? {
                    cleaned.insert(key, child);
                }
            }
        }
        *map = cleaned;
        Ok(())
    }

    fn walk(&mut self, value: &mut Value, path: &[&str], direct: bool) -> Result<()> {
        match value {
            Value::Object(map) => self.walk_object(map, path, direct)?,
            Value::Array(items) => {
                for (i, item) in items.iter_mut().enumerate() {
                    let s = i.to_string();
                    let mut next = path.to_vec();
                    next.push(&s);
                    self.walk(item, &next, false)?;
                }
            }
            Value::String(text) => {
                let parent = path.last().copied().unwrap_or("");
                let is_url = csv_has(URL_KEYS, &to_snake_ascii(parent).replace('_', ""));
                if let Some((payload, clean)) = extract_url_credentials(text, is_url) {
                    self.changed = true;
                    *text = clean;
                    if let Some(sec) = payload {
                        let k = integration_url_secret_key(self.id, path);
                        self.push(k, format!("integrations.url.{parent}"), sec);
                    }
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
        Ok(())
    }

    fn entry(&mut self, k: &str, v: &mut Value, path: &[&str], direct: bool) -> Result<bool> {
        if !is_secret_key(k, v) {
            self.walk(v, path, false)?;
            return Ok(false);
        }
        self.changed = true;
        if matches!(v, Value::Object(_) | Value::Array(_)) {
            self.walk(v, path, false)?;
        } else if !v.is_null() {
            let raw = v
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| v.to_string());
            let canon = canonical_integration_field(k);
            let field = if direct && (canon == k || !self.claimed.contains(canon)) {
                if !raw.trim().is_empty() {
                    self.claimed.insert(canon.to_owned());
                }
                canon
            } else {
                k
            };
            let key = if direct {
                integration_secret_key(self.id, field)
            } else {
                integration_scoped_key(self.id, "path", path)
            };
            self.push(key, format!("integrations.{field}"), raw);
        }
        Ok(true)
    }
}
