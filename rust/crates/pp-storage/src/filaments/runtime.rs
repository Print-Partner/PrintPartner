//! Credentialed custom-filament mutations and catalog inputs on the writer.
use crate::{
    Envelope, SettingsClient, Shared, WriterFailure, WriterOwner, auth, read_model::Credential,
};
use anyhow::{Result, anyhow};
use pp_domain::{PositiveId, features::Feature};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    io::Write,
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool, mpsc},
    time::Duration,
};

// ast-grep-ignore: no-writer-family-literal -- Version 1 is the Rust-owned custom-filament format; Rust-only writer.
const STORE_FILE: &str = "custom_filaments.json";

#[derive(Clone)]
pub struct FilamentClient {
    shared: Arc<Shared>,
    reads: SettingsClient,
    policy: auth::AuthPolicy,
    directory: PathBuf,
}
pub enum Request {
    Add(Value),
    AddNamedColor(NamedColor),
    Delete(String),
    Catalog(std::collections::HashMap<String, String>),
}
pub enum Outcome {
    Added(Value),
    NamedColor {
        filament: Value,
        replay: bool,
    },
    Deleted,
    Catalog {
        custom: String,
        default_id: Option<String>,
        integration: Option<Value>,
        allowed: bool,
    },
    Refused(u16, &'static str, &'static str),
}

pub struct NamedColor {
    display_name: String,
    hex: String,
    product_line: String,
}

impl NamedColor {
    pub fn new(display_name: &str, hex: &str, product_line: &str) -> Option<Self> {
        let display_name = display_name.trim();
        let hex = hex.trim();
        let hex = hex.strip_prefix('#').unwrap_or(hex);
        if display_name.is_empty() || hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return None;
        }
        let product_line = product_line.trim();
        Some(Self {
            display_name: display_name.into(),
            hex: format!("#{}", hex.to_ascii_lowercase()),
            product_line: if product_line.is_empty() {
                "Custom"
            } else {
                product_line
            }
            .into(),
        })
    }

    fn matches(&self, entry: &Value) -> bool {
        entry["display_name"]
            .as_str()
            .is_some_and(|name| name.to_lowercase() == self.display_name.to_lowercase())
            && entry["hex"].as_str().is_some_and(|hex| {
                self.hex[1..].eq_ignore_ascii_case(hex.strip_prefix('#').unwrap_or(hex))
            })
            && entry["product_line"]
                .as_str()
                .is_some_and(|line| line.to_lowercase() == self.product_line.to_lowercase())
    }
}
pub(crate) struct Command {
    policy: auth::AuthPolicy,
    directory: PathBuf,
    credential: Credential,
    request: Request,
}
pub(crate) struct Reply(mpsc::Sender<Result<Outcome>>);
impl Reply {
    pub(super) fn send(self, result: Result<Outcome>) {
        let _ = self.0.send(result);
    }
}
impl WriterOwner {
    pub fn filaments_with_policy(&self, policy: auth::AuthPolicy) -> Result<FilamentClient> {
        auth::validate_policy(policy)?;
        Ok(FilamentClient {
            shared: self.client.shared.clone(),
            reads: self.client(),
            policy,
            directory: self
                .lease
                .as_ref()
                .ok_or_else(|| anyhow!("Storage owner is closed"))?
                .data_dir()
                .to_owned(),
        })
    }
}
impl FilamentClient {
    pub fn local_colors(
        &self,
        credential: Credential,
        wait: Duration,
    ) -> Result<String, WriterFailure> {
        self.reads.read(
            "filaments.local_colors",
            &AtomicBool::new(false),
            wait,
            |tx| {
                crate::write::authorize(tx, &credential, self.policy)?;
                // The installation catalog is published with an atomic rename.
                catalog_custom(&self.directory).map_err(WriterFailure::from)
            },
        )?
    }

    pub fn submit(
        &self,
        credential: Credential,
        request: Request,
        wait: Duration,
    ) -> Result<Outcome> {
        let (sender, receiver) = mpsc::channel();
        self.shared.admit(
            Envelope::from((
                Command {
                    policy: self.policy,
                    directory: self.directory.clone(),
                    credential,
                    request,
                },
                Reply(sender),
            )),
            &AtomicBool::new(false),
            wait,
        )?;
        receiver.recv().map_err(|_| anyhow!("Storage stopped"))?
    }
}
pub(super) fn execute(
    connection: &mut Connection,
    secret_store: &crate::secret_store::SecretStore,
    command: Command,
    deadline: crate::writer_admission::Deadline,
) -> Result<Outcome> {
    let tx = crate::writer_admission::begin_immediate(connection, deadline)?;
    if matches!(command.request, Request::AddNamedColor(_)) {
        crate::write::authorize(&tx, &command.credential, command.policy)?;
    } else {
        let tenant = crate::read_model::read_tenant(&tx, &command.credential, command.policy)?;
        if let Request::Catalog(query) = command.request {
            return catalog_inputs(&tx, secret_store, &tenant, &command.directory, query);
        }
    }
    let path = command.directory.join(STORE_FILE);
    let mut corrupt = None;
    let mut store = match std::fs::read(&path) {
        Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
            Ok(store) => store,
            Err(_) => match serde_json::from_str::<Box<serde_json::value::RawValue>>(
                &String::from_utf8_lossy(&bytes),
            ) {
                Err(_) => {
                    corrupt = Some(bytes.clone());
                    json!({"filaments":[]})
                }
                Ok(_) => {
                    return Ok(Outcome::Refused(
                        400,
                        "Custom filament store cannot be safely updated",
                        "",
                    ));
                }
            },
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => json!({"filaments":[]}),
        Err(error) => return Err(error.into()),
    };
    let entries = match store.get_mut("filaments").and_then(Value::as_array_mut) {
        Some(entries) => entries,
        None => return Ok(Outcome::Refused(400, "Invalid custom filament store", "")),
    };
    let outcome = match command.request {
        Request::Add(body) => {
            let name = js_string(&body["display_name"]).trim().to_owned();
            if name.is_empty() {
                return Ok(Outcome::Refused(400, "display_name is required", ""));
            }
            let hex = js_string(&body["hex"]);
            let hex = hex.trim().strip_prefix('#').unwrap_or(hex.trim());
            if hex.len() != 6 || !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
                return Ok(Outcome::Refused(400, "hex must be 6-digit RGB", ""));
            }
            let line = match &body["product_line"] {
                Value::Null => "",
                Value::String(s) => s.trim(),
                _ => {
                    return Ok(Outcome::Refused(
                        400,
                        "body.product_line?.trim is not a function",
                        "",
                    ));
                }
            };
            let entry = new_entry(
                &name,
                &format!("#{hex}"),
                if line.is_empty() { "Custom" } else { line },
            );
            entries.push(entry.clone());
            Outcome::Added(entry)
        }
        Request::AddNamedColor(color) => {
            let (filament, replay) = add_or_reuse(entries, color);
            let outcome = Outcome::NamedColor { filament, replay };
            if replay {
                return Ok(outcome);
            }
            outcome
        }
        Request::Delete(id) => {
            let before = entries.len();
            entries.retain(|entry| entry["id"].as_str() != Some(&id));
            if before == entries.len() {
                return Ok(Outcome::Refused(404, "Filament not found", ""));
            }
            store = json!({"filaments": entries});
            Outcome::Deleted
        }
        Request::Catalog(_) => unreachable!(),
    };
    if let Some(bytes) = corrupt {
        preserve_corrupt(&command.directory, &bytes, pp_os::sync_directory)?;
    }
    publish(
        &command.directory,
        &serde_json::to_vec_pretty(&store)?,
        || Ok(()),
    )?;
    tx.commit()?;
    Ok(outcome)
}

fn has_entry_id(entry: &Value) -> bool {
    entry["id"].as_str().is_some_and(|id| !id.trim().is_empty())
}

fn add_or_reuse(entries: &mut Vec<Value>, color: NamedColor) -> (Value, bool) {
    let matching = entries
        .iter_mut()
        .filter(|entry| color.matches(entry))
        .min_by_key(|entry| !has_entry_id(entry));
    match matching {
        Some(existing) if has_entry_id(existing) => (existing.clone(), true),
        Some(existing) => {
            existing["id"] = json!(new_id());
            (existing.clone(), false)
        }
        None => {
            let entry = new_entry(&color.display_name, &color.hex, &color.product_line);
            entries.push(entry.clone());
            (entry, false)
        }
    }
}

fn new_id() -> String {
    format!("custom-{}", hex::encode(rand::random::<[u8; 4]>()))
}

fn new_entry(name: &str, hex: &str, line: &str) -> Value {
    json!({
        "id": new_id(),
        "display_name": name, "product_line": line, "hex": hex, "combo_label": name
    })
}
fn catalog_inputs(
    tx: &rusqlite::Transaction<'_>,
    secret_store: &crate::secret_store::SecretStore,
    tenant: &str,
    directory: &std::path::Path,
    query: std::collections::HashMap<String, String>,
) -> Result<Outcome> {
    let plan = match query.get("profile_id") {
        None => None,
        Some(id) => match id
            .parse::<i64>()
            .ok()
            .filter(|n| *n > 0 && *n <= 9_007_199_254_740_991 && id == &n.to_string())
            .and_then(|n| PositiveId::new(n as u64).ok())
        {
            Some(id) => Some(id),
            None => {
                return Ok(Outcome::Refused(
                    400,
                    "profile_id must be a positive integer",
                    "INVALID_PROFILE_ID",
                ));
            }
        },
    };
    let view = match crate::features::resolve_for_tenant(tx, tenant, plan) {
        Ok(view) => view,
        Err(error) if error.to_string() == "Plan not found" => {
            return Ok(Outcome::Refused(
                404,
                "Profile not found",
                "PROFILE_NOT_FOUND",
            ));
        }
        Err(_) => {
            return Ok(Outcome::Refused(
                500,
                "Stored feature toggles are invalid.",
                "FEATURE_TOGGLES_INVALID",
            ));
        }
    };
    let allowed = view.effective().enabled(Feature::Spoolman);
    let setting = |key| -> Result<Option<String>> {
        Ok(match crate::snapshot(tx, tenant, key)? {
            crate::SettingSnapshot::Stored { value } if !value.is_empty() => Some(value),
            _ => None,
        })
    };
    let default_id = if allowed {
        setting("default_spoolman_integration_id")?
    } else {
        None
    };
    let selected = query
        .get("spoolman_integration_id")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| default_id.clone());
    let integration = if allowed {
        selected
            .map(|id| -> Result<Value> {
                let items: Value = setting("integrations")?
                    .and_then(|s| serde_json::from_str(&s).ok())
                    .unwrap_or(Value::Null);
                let mut found = items
                    .as_array()
                    .and_then(|items| items.iter().find(|item| item["id"].as_str() == Some(&id)))
                    .cloned()
                    .unwrap_or_else(|| json!({"id": id}));
                if let Some(api_key) =
                    secret_store.read_integration_secret(tenant, &id, "api_key")?
                    && let Some(obj) = found.as_object_mut()
                {
                    let config = obj.entry("config").or_insert_with(|| json!({}));
                    if !config.is_object() {
                        *config = json!({});
                    }
                    if let Some(cfg) = config.as_object_mut() {
                        cfg.insert("api_key".to_owned(), json!(api_key));
                    }
                }
                Ok(found)
            })
            .transpose()?
    } else {
        None
    };
    let custom = catalog_custom(directory)?;
    Ok(Outcome::Catalog {
        custom,
        default_id,
        integration,
        allowed,
    })
}
// Keep JSON strings as raw JSON: serde's String cannot hold lone UTF-16 surrogates.
fn catalog_custom(directory: &std::path::Path) -> Result<String> {
    use crate::source_scan::node_json::{Property, property};
    let crate::admin::CustomFilaments::Body(body) = crate::admin::custom_filaments(directory)
    else {
        return Err(anyhow!("Invalid custom filament store"));
    };
    let Property::Value(list) = property(&body, "filaments") else {
        return Err(anyhow!("Invalid custom filament store"));
    };
    let entries: Vec<Box<serde_json::value::RawValue>> = serde_json::from_str(&list)?;
    let mut colors = Vec::new();
    for entry in entries {
        let mut fields = Vec::new();
        for key in ["id", "display_name", "product_line", "hex", "combo_label"] {
            match property(entry.get(), key) {
                Property::Value(value) => fields.push(format!("\"{key}\":{value}")),
                Property::Missing => {}
                _ => return Err(anyhow!("Invalid custom filament entry")),
            }
        }
        fields.push("\"swatch_url\":\"\"".into());
        colors.push(format!("{{{}}}", fields.join(",")));
    }
    Ok(format!("[{}]", colors.join(",")))
}
fn js_string(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Object(_) => "[object Object]".into(),
        Value::Array(items) => items.iter().map(js_string).collect::<Vec<_>>().join(","),
        _ => value.to_string(),
    }
}
fn publish(
    directory: &std::path::Path,
    bytes: &[u8],
    mid_write: impl FnOnce() -> std::io::Result<()>,
) -> Result<()> {
    publish_to(
        directory,
        STORE_FILE,
        bytes,
        mid_write,
        pp_os::sync_directory,
    )
}
fn preserve_corrupt(
    directory: &std::path::Path,
    bytes: &[u8],
    sync_directory: impl FnOnce(&std::path::Path) -> std::io::Result<()>,
) -> Result<()> {
    let mut now = time::OffsetDateTime::now_utc();
    loop {
        let name = format!(
            "{STORE_FILE}.corrupt-{:04}{:02}{:02}T{:02}{:02}{:02}.{:09}Z",
            now.year(),
            u8::from(now.month()),
            now.day(),
            now.hour(),
            now.minute(),
            now.second(),
            now.nanosecond()
        );
        if !directory.join(&name).try_exists()? {
            return publish_to(directory, &name, bytes, || Ok(()), sync_directory);
        }
        now += time::Duration::nanoseconds(1);
    }
}
fn publish_to(
    directory: &std::path::Path,
    name: &str,
    bytes: &[u8],
    mid_write: impl FnOnce() -> std::io::Result<()>,
    sync_directory: impl FnOnce(&std::path::Path) -> std::io::Result<()>,
) -> Result<()> {
    let temporary = directory.join(format!(
        ".custom-filaments-{}",
        hex::encode(rand::random::<[u8; 8]>())
    ));
    let result = (|| -> Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        let half = bytes.len() / 2;
        file.write_all(&bytes[..half])?;
        mid_write()?;
        file.write_all(&bytes[half..])?;
        file.sync_all()?;
        pp_os::publish_rename(&temporary, &directory.join(name))?;
        if let Err(error) = sync_directory(directory) {
            // Preserve the corrupt copy durably before replacing the live store.
            if name != STORE_FILE {
                return Err(error.into());
            }
            eprintln!("Custom filament file published; directory sync failed: {error}");
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

pub(crate) fn cleanup_temporary_files(directory: &std::path::Path) {
    let cleanup = || -> std::io::Result<()> {
        let now = std::time::SystemTime::now();
        for entry in std::fs::read_dir(directory)? {
            let entry = entry?;
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(".custom-filaments-"))
                && entry.file_type()?.is_file()
                && now
                    .duration_since(entry.metadata()?.modified()?)
                    .unwrap_or_default()
                    > Duration::from_secs(3600)
            {
                std::fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    };
    if let Err(error) = cleanup() {
        eprintln!("Custom filament temporary-file cleanup failed: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn corrupt_copy_sync_failure_keeps_live_bytes() {
        let directory = pp_testkit::private_temp_dir(None).unwrap();
        let original = b"not json\xff";
        let store = directory.path().join(STORE_FILE);
        std::fs::write(&store, original).unwrap();
        assert!(
            preserve_corrupt(directory.path(), original, |_| {
                Err(std::io::Error::other("injected corrupt-copy sync failure"))
            })
            .is_err()
        );
        assert_eq!(std::fs::read(store).unwrap(), original);
    }
    #[test]
    fn published_file_succeeds_when_directory_sync_fails() {
        let directory = pp_testkit::private_temp_dir(None).unwrap();
        let bytes = br#"{"filaments":[{"id":"published"}]}"#;
        publish_to(
            directory.path(),
            STORE_FILE,
            bytes,
            || Ok(()),
            |_| Err(std::io::Error::other("injected directory sync failure")),
        )
        .unwrap();
        assert_eq!(
            std::fs::read(directory.path().join(STORE_FILE)).unwrap(),
            bytes
        );
    }
    #[test]
    fn writer_start_removes_only_stale_temporary_regular_files() {
        let directory = pp_testkit::private_temp_dir(None).unwrap();
        let old = directory.path().join(".custom-filaments-old");
        std::fs::write(&old, b"partial").unwrap();
        let copy = format!("{STORE_FILE}.corrupt-old");
        let kept = [".custom-filaments-recent", STORE_FILE, &copy];
        for name in kept {
            std::fs::write(directory.path().join(name), b"keep").unwrap();
        }
        for path in [
            &old,
            &directory.path().join(STORE_FILE),
            &directory.path().join(&copy),
        ] {
            std::fs::OpenOptions::new()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(std::time::SystemTime::now() - Duration::from_secs(7200))
                .unwrap();
        }
        let subdir = directory.path().join(".custom-filaments-directory");
        std::fs::create_dir(&subdir).unwrap();
        let owner = WriterOwner::open(directory.path(), crate::Limits::default())
            .unwrap()
            .0;
        assert!(!old.exists());
        assert!(subdir.is_dir());
        for name in kept {
            assert_eq!(std::fs::read(directory.path().join(name)).unwrap(), b"keep");
        }
        owner.shutdown().unwrap();
    }
    #[test]
    fn interrupted_publication_preserves_previous_file() {
        let directory = pp_testkit::private_temp_dir(None).unwrap();
        let old = br#"{"filaments":[{"id":"keep"}]}"#;
        publish(directory.path(), old, || Ok(())).unwrap();
        assert!(
            publish(directory.path(), br#"{"filaments":[]}"#, || Err(
                std::io::Error::other("injected crash mid-write")
            ))
            .is_err()
        );
        assert_eq!(
            std::fs::read(directory.path().join(STORE_FILE)).unwrap(),
            old
        );
        publish(directory.path(), br#"{"filaments":[]}"#, || Ok(())).unwrap();
        assert_eq!(
            crate::admin::custom_filaments(directory.path()),
            crate::admin::CustomFilaments::Body("{\"filaments\":[]}".into())
        );
    }
}

#[cfg(test)]
mod crash_tests {
    use super::*;
    #[test]
    #[ignore = "invoked with crash environment by check-filament-publication.py"]
    fn crash_child() {
        if let Some(directory) = std::env::var_os("PP_FILAMENT_CRASH_TEST") {
            publish(
                std::path::Path::new(&directory),
                b"{\"filaments\":[]}",
                || {
                    if std::env::var_os("PP_FILAMENT_CRASH").is_some() {
                        std::process::exit(73);
                    }
                    Ok(())
                },
            )
            .unwrap();
        }
    }
}
