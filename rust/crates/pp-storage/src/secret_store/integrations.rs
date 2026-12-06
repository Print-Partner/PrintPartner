use super::{SecretStore, validate_identifier};
use anyhow::Result;
use serde_json::{Value, json};

pub const INTEGRATION_CANONICAL_SECRET_FIELDS: [&str; 4] =
    ["api_key", "password", "access_code", "token"];
pub(super) const URL_KEYS: &str = "baseurl,url,endpoint,hosturl,webhook,ollamaurl,host";

pub(crate) fn canonical_integration_field(f: &str) -> &str {
    match f {
        "api_key" | "apiKey" => "api_key",
        "access_code" | "accessCode" => "access_code",
        _ => f,
    }
}

pub(super) fn encode_key_segment(s: &str) -> String {
    let mut out = s.replace('%', "%25").replace('/', "%2F");
    out = out.replace(':', "%3A");
    out.replace('\0', "%00")
}

pub(super) fn integration_scoped_key(id: &str, scope: &str, path: &[&str]) -> String {
    let segs: Vec<String> = path.iter().map(|p| encode_key_segment(p)).collect();
    let head = if scope.is_empty() { "" } else { ":" };
    let eid = encode_key_segment(id);
    format!("integration:{eid}:{scope}{head}{}", segs.join(":"))
}

pub(crate) fn integration_secret_key(id: &str, field: &str) -> String {
    integration_scoped_key(id, "", &[field])
}

pub(crate) fn integration_url_secret_key(id: &str, path: &[&str]) -> String {
    integration_scoped_key(id, "url", path)
}

pub(crate) fn notification_webhook_secret_key(id: &str) -> String {
    format!("notification_webhook:{}:secret", encode_key_segment(id))
}

impl SecretStore {
    pub(crate) fn integration_secret_presence(&self, t: &str, id: &str) -> Result<(bool, bool)> {
        let k = self.read_integration_secret(t, id, "api_key")?.is_some();
        let p = self.read_integration_secret(t, id, "password")?.is_some();
        Ok((k, p))
    }

    pub(crate) fn read_integration_secret(
        &self,
        t: &str,
        id: &str,
        f: &str,
    ) -> Result<Option<String>> {
        let canon = canonical_integration_field(f);
        match self.get(t, &integration_secret_key(id, canon))? {
            Some(found) => Ok(Some(found)),
            None if canon != f => self.get(t, &integration_secret_key(id, f)),
            None => Ok(None),
        }
    }

    pub(crate) fn write_integration_secret(
        &self,
        t: &str,
        id: &str,
        f: &str,
        v: Option<&str>,
    ) -> Result<()> {
        let (canon, k) = (
            canonical_integration_field(f),
            integration_secret_key(id, canonical_integration_field(f)),
        );
        if let Some(s) = v {
            self.set(t, &k, s)?;
        } else {
            _ = self.delete(t, &k)?;
        }
        if canon != f {
            self.delete(t, &integration_secret_key(id, f))?;
        }
        Ok(())
    }

    pub(crate) fn delete_integration_secrets(&self, tenant: &str, id: &str) -> Result<()> {
        let prefix = format!("integration:{}:", encode_key_segment(id));
        validate_identifier(tenant, &prefix)?;
        let keys = self
            .lock_backend()?
            .list_keys_with_prefix(tenant, &prefix)?;
        for key in keys {
            self.delete(tenant, &key)?;
        }
        for f in INTEGRATION_CANONICAL_SECRET_FIELDS {
            self.delete(tenant, &integration_secret_key(id, f))?;
        }
        for u in URL_KEYS.split(',') {
            self.delete(tenant, &integration_url_secret_key(id, &[u]))?;
        }
        Ok(())
    }

    pub(crate) fn read_webhook_secret(
        &self,
        t: &str,
        id: &str,
        leg: Option<&str>,
    ) -> Result<Option<String>> {
        match self.get(t, &notification_webhook_secret_key(id))? {
            Some(found) => Ok(Some(found)),
            None => Ok(leg.filter(|v| !v.is_empty()).map(str::to_owned)),
        }
    }

    pub(crate) fn write_webhook_secret(&self, t: &str, id: &str, val: Option<&str>) -> Result<()> {
        let key = notification_webhook_secret_key(id);
        match val.filter(|s| !s.is_empty()) {
            Some(s) => self.set(t, &key, s),
            None => self.delete(t, &key).map(|_| ()),
        }
    }

    pub(crate) fn delete_webhook_secret(&self, tenant: &str, id: &str) -> Result<bool> {
        self.delete(tenant, &notification_webhook_secret_key(id))
    }

    pub(crate) fn hydrate_integrations_raw(
        &self,
        t: &str,
        raw: Option<&str>,
    ) -> Result<Option<String>> {
        let Some(text) = raw.filter(|s| !s.is_empty()) else {
            return Ok(raw.map(str::to_owned));
        };
        let Ok(mut val) = serde_json::from_str::<Value>(text) else {
            return Ok(Some(text.to_owned()));
        };
        if let Some(items) = val.as_array_mut() {
            for item in items {
                self.hydrate_row_obj(t, item)?;
            }
        }
        Ok(Some(val.to_string()))
    }

    pub(crate) fn hydrate_integration_item(
        &self,
        t: &str,
        id: &str,
        items: &mut Value,
    ) -> Result<()> {
        let Some(arr) = items.as_array_mut() else {
            return Ok(());
        };
        if let Some(item) = arr.iter_mut().find(|i| i["id"].as_str() == Some(id)) {
            self.hydrate_row_obj(t, item)?;
        }
        Ok(())
    }

    fn hydrate_row_obj(&self, t: &str, item: &mut Value) -> Result<()> {
        let Some(obj) = item.as_object_mut() else {
            return Ok(());
        };
        let id = obj
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let Some(id) = id.map(str::to_owned) else {
            return Ok(());
        };
        if !matches!(
            obj.get("config"),
            None | Some(Value::Null) | Some(Value::Object(_))
        ) {
            return Ok(());
        }
        for f in INTEGRATION_CANONICAL_SECRET_FIELDS {
            if let Some(sec) = self.read_integration_secret(t, &id, f)? {
                let cfg = obj.entry("config").or_insert_with(|| json!({}));
                if cfg.is_null() {
                    *cfg = json!({});
                }
                if let Some(m) = cfg.as_object_mut() {
                    if f == "api_key" {
                        m.remove("apiKey");
                    }
                    if f == "access_code" {
                        m.remove("accessCode");
                    }
                    m.insert(f.to_owned(), json!(sec));
                }
            }
        }
        Ok(())
    }
}
