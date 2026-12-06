//! Lazy, non-backup credential storage outside SQLite ([ADR 0018]).
//!
//! Stores credentials at `<data-dir>/.pp-secrets/secrets.json` (`0700`/`0600`
//! on Unix, symlink refusal, atomic temp-file publish, zeroized memory, and
//! redacted `Debug`) with a [`SecretStoreBackend`] seam for OS keychains.
//! `.pp-secrets` is excluded from `archive::FULL_ROOTS` and `restore::journal`.

use anyhow::{Result, bail, ensure};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    fs::Metadata,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};
use url::Url;

pub const SECRETS_DIR: &str = ".pp-secrets";
pub const SECRETS_FILE: &str = "secrets.json";
pub const ENV_BACKEND: &str = "PP_SECRET_STORE";
pub const KEYCHAIN_SERVICE: &str = "com.poitee.printpartner";
pub const MIGRATED_SETTING_KEYS: [&str; 2] = ["github_pat", "discord_notify_webhook_url"];
pub const INTEGRATION_CANONICAL_SECRET_FIELDS: [&str; 4] =
    ["api_key", "password", "access_code", "token"];

const URL_KEYS: &str = "baseurl,url,endpoint,hosturl,webhook,ollamaurl,host";
const SECRET_KEYS: &str = "apikey,apikeys,password,passwords,passwd,accesscode,accesscodes,\
token,tokens,secret,secrets,webhooksecret,webhookurl,authorization,cookie,cookies,pat,\
privatekey,clientsecret,refreshtoken,bearer,credential,credentials";
const SECRET_WORDS: &str = "secret,secrets,token,password,passwd,authorization,\
cookie,cookies,pat,bearer,credential,credentials";

const SECRETS_FORMAT_VERSION: u32 = 1;
const MAX_SECRETS_BYTES: u64 = 1024 * 1024;
const SECRETS_TEMP_PREFIX: &str = ".secrets.json.tmp-";

fn zeroize_bytes(bytes: &mut [u8]) {
    bytes.fill(0);
    std::hint::black_box(bytes.as_ptr());
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// Zeroizing secret wrapper whose `Debug` output is always redacted.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SecretValue(String);

impl SecretValue {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Drop for SecretValue {
    fn drop(&mut self) {
        let mut bytes = std::mem::take(&mut self.0).into_bytes();
        zeroize_bytes(&mut bytes);
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretValue([REDACTED])")
    }
}

struct ZeroizingBytes(Vec<u8>);

impl Drop for ZeroizingBytes {
    fn drop(&mut self) {
        zeroize_bytes(&mut self.0);
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SecretStoreError {
    #[error("secret tenant and key must not be empty")]
    InvalidIdentifier,
    #[error("secret store directory or file must not be a symlink")]
    SymlinkRefused,
    #[error("secret store entry has an unexpected file type")]
    UnexpectedEntryType,
    #[error("secret store directory or file has group/world permissions")]
    UnsafePermissions,
    #[error("secret store file is corrupt or has an unsupported format")]
    CorruptStore,
    #[error("secret store file exceeds size limit")]
    TooLarge,
    #[error("OS keychain backend is unavailable on this runtime")]
    KeychainUnavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BackendKind {
    #[default]
    Auto,
    File,
    Keychain,
}

impl BackendKind {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Ok(Self::Auto),
            "file" => Ok(Self::File),
            "keychain" => Ok(Self::Keychain),
            _ => bail!("Unsupported {ENV_BACKEND} value"),
        }
    }

    pub fn from_env() -> Result<Self> {
        match std::env::var(ENV_BACKEND) {
            Ok(raw) => Self::parse(&raw),
            Err(std::env::VarError::NotPresent) => Ok(Self::Auto),
            Err(_) => bail!("Invalid UTF-8 in {ENV_BACKEND}"),
        }
    }
}

/// Storage adapter seam implemented by [`FileSecretStore`] and [`KeychainSecretStore`].
pub trait SecretStoreBackend: Send + Sync {
    fn kind(&self) -> BackendKind;
    fn get(&self, tenant: &str, key: &str) -> Result<Option<SecretValue>>;
    fn set(&self, tenant: &str, key: &str, value: &SecretValue) -> Result<()>;
    fn delete(&self, tenant: &str, key: &str) -> Result<bool>;
    fn list_keys_with_prefix(&self, _tenant: &str, _prefix: &str) -> Result<Vec<String>> {
        Ok(Vec::new())
    }
}

/// Platform keychain adapter seam used by [`KeychainSecretStore`].
pub trait KeychainProvider: Send + Sync {
    fn get(&self, service: &str, account: &str) -> Result<Option<SecretValue>>;
    fn set(&self, service: &str, account: &str, value: &SecretValue) -> Result<()>;
    fn delete(&self, service: &str, account: &str) -> Result<bool>;
}

struct UnavailableKeychainProvider;

impl KeychainProvider for UnavailableKeychainProvider {
    fn get(&self, _: &str, _: &str) -> Result<Option<SecretValue>> {
        Err(SecretStoreError::KeychainUnavailable.into())
    }
    fn set(&self, _: &str, _: &str, _: &SecretValue) -> Result<()> {
        Err(SecretStoreError::KeychainUnavailable.into())
    }
    fn delete(&self, _: &str, _: &str) -> Result<bool> {
        Err(SecretStoreError::KeychainUnavailable.into())
    }
}

/// OS keychain adapter scaffold keyed under [`KEYCHAIN_SERVICE`].
pub struct KeychainSecretStore {
    service: &'static str,
    provider: Box<dyn KeychainProvider>,
}

impl KeychainSecretStore {
    pub fn unavailable() -> Self {
        Self::with_provider(Box::new(UnavailableKeychainProvider))
    }

    pub fn with_provider(provider: Box<dyn KeychainProvider>) -> Self {
        Self {
            service: KEYCHAIN_SERVICE,
            provider,
        }
    }

    fn account(tenant: &str, key: &str) -> Result<String> {
        if tenant.contains('/') || key.contains('/') {
            return Err(SecretStoreError::InvalidIdentifier.into());
        }
        Ok(format!("secret-store/v1/{tenant}/{key}"))
    }
}

impl fmt::Debug for KeychainSecretStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeychainSecretStore")
            .field("service", &self.service)
            .finish_non_exhaustive()
    }
}

impl SecretStoreBackend for KeychainSecretStore {
    fn kind(&self) -> BackendKind {
        BackendKind::Keychain
    }
    fn get(&self, tenant: &str, key: &str) -> Result<Option<SecretValue>> {
        let acct = Self::account(tenant, key)?;
        Ok(self
            .provider
            .get(self.service, &acct)?
            .filter(|v| !v.is_empty()))
    }
    fn set(&self, tenant: &str, key: &str, value: &SecretValue) -> Result<()> {
        let acct = Self::account(tenant, key)?;
        self.provider.set(self.service, &acct, value)
    }
    fn delete(&self, tenant: &str, key: &str) -> Result<bool> {
        let acct = Self::account(tenant, key)?;
        self.provider.delete(self.service, &acct)
    }
}

struct InvalidEnvBackend(String);

impl SecretStoreBackend for InvalidEnvBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Auto
    }
    fn get(&self, _: &str, _: &str) -> Result<Option<SecretValue>> {
        bail!("{}", self.0)
    }
    fn set(&self, _: &str, _: &str, _: &SecretValue) -> Result<()> {
        bail!("{}", self.0)
    }
    fn delete(&self, _: &str, _: &str) -> Result<bool> {
        bail!("{}", self.0)
    }
    fn list_keys_with_prefix(&self, _: &str, _: &str) -> Result<Vec<String>> {
        bail!("{}", self.0)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SecretsDocument {
    version: u32,
    tenants: BTreeMap<String, BTreeMap<String, SecretValue>>,
}

impl Default for SecretsDocument {
    fn default() -> Self {
        Self {
            version: SECRETS_FORMAT_VERSION,
            tenants: BTreeMap::new(),
        }
    }
}

/// Atomic, non-backup file backend storing `<data-dir>/.pp-secrets/secrets.json`.
pub struct FileSecretStore {
    data_dir: PathBuf,
    dir_path: PathBuf,
    file_path: PathBuf,
}

impl FileSecretStore {
    pub fn new(data_dir: &Path) -> Self {
        let dir_path = data_dir.join(SECRETS_DIR);
        let file_path = dir_path.join(SECRETS_FILE);
        Self {
            data_dir: data_dir.to_owned(),
            dir_path,
            file_path,
        }
    }

    pub fn path(&self) -> &Path {
        &self.file_path
    }

    fn inspect_entry(path: &Path, expect_dir: bool) -> Result<bool> {
        let meta = match std::fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        if meta.file_type().is_symlink() {
            return Err(SecretStoreError::SymlinkRefused.into());
        }
        let ok_type = if expect_dir {
            meta.is_dir()
        } else {
            meta.is_file()
        };
        ensure!(ok_type, SecretStoreError::UnexpectedEntryType);
        check_unix_private_mode(&meta)?;
        Ok(true)
    }

    fn read_document(&self) -> Result<Option<SecretsDocument>> {
        let dir_ok = Self::inspect_entry(&self.dir_path, true)?;
        if !dir_ok || !Self::inspect_entry(&self.file_path, false)? {
            return Ok(None);
        }
        let file = match pp_os::open_read_nofollow(&self.file_path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                let meta = std::fs::symlink_metadata(&self.file_path);
                if meta.is_ok_and(|m| m.file_type().is_symlink()) {
                    return Err(SecretStoreError::SymlinkRefused.into());
                }
                return Err(e.into());
            }
        };
        let status = pp_os::status_of(&file)?;
        ensure!(status.is_file(), SecretStoreError::UnexpectedEntryType);
        check_unix_status_mode(&status)?;
        let mut bytes = ZeroizingBytes(Vec::new());
        file.take(MAX_SECRETS_BYTES + 1).read_to_end(&mut bytes.0)?;
        ensure!(
            bytes.0.len() as u64 <= MAX_SECRETS_BYTES,
            SecretStoreError::TooLarge
        );
        let doc: SecretsDocument =
            serde_json::from_slice(&bytes.0).map_err(|_| SecretStoreError::CorruptStore)?;
        ensure!(
            doc.version == SECRETS_FORMAT_VERSION,
            SecretStoreError::CorruptStore
        );
        Ok(Some(doc))
    }

    fn ensure_dir(&self) -> Result<()> {
        if !Self::inspect_entry(&self.dir_path, true)? {
            match pp_os::create_private_dir(&self.dir_path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.into()),
            }
            ensure!(
                Self::inspect_entry(&self.dir_path, true)?,
                SecretStoreError::UnexpectedEntryType
            );
            pp_os::sync_directory(&self.data_dir)?;
        }
        Ok(())
    }

    fn write_document(&self, doc: &SecretsDocument) -> Result<()> {
        self.ensure_dir()?;
        let _ = Self::inspect_entry(&self.file_path, false)?;
        let encoded = serde_json::to_vec(doc).map_err(|_| SecretStoreError::CorruptStore)?;
        let mut bytes = ZeroizingBytes(encoded);
        bytes.0.push(b'\n');

        let suffix = hex::encode(rand::random::<[u8; 8]>());
        let temp_path = self.dir_path.join(format!("{SECRETS_TEMP_PREFIX}{suffix}"));
        let write_result = (|| -> Result<()> {
            let mut file = pp_os::create_new_private_file(&temp_path)?;
            check_unix_status_mode(&pp_os::status_of(&file)?)?;
            file.write_all(&bytes.0)?;
            file.sync_all()?;
            drop(file);
            pp_os::publish_rename(&temp_path, &self.file_path)?;
            Ok(())
        })();
        if write_result.is_err() {
            let _ = std::fs::remove_file(&temp_path);
            return write_result;
        }
        pp_os::sync_directory(&self.dir_path)?;
        if let Ok(entries) = std::fs::read_dir(&self.dir_path) {
            for entry in entries.flatten() {
                if let Some(name) = entry
                    .file_name()
                    .to_str()
                    .filter(|n| n.starts_with(SECRETS_TEMP_PREFIX))
                {
                    let _ = std::fs::remove_file(self.dir_path.join(name));
                }
            }
        }
        Ok(())
    }
}

impl fmt::Debug for FileSecretStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FileSecretStore")
            .field("path", &self.file_path)
            .finish()
    }
}

impl SecretStoreBackend for FileSecretStore {
    fn kind(&self) -> BackendKind {
        BackendKind::File
    }
    fn get(&self, tenant: &str, key: &str) -> Result<Option<SecretValue>> {
        let Some(doc) = self.read_document()? else {
            return Ok(None);
        };
        Ok(doc
            .tenants
            .get(tenant)
            .and_then(|m| m.get(key))
            .filter(|v| !v.is_empty())
            .cloned())
    }
    fn set(&self, tenant: &str, key: &str, value: &SecretValue) -> Result<()> {
        let mut doc = self.read_document()?.unwrap_or_default();
        doc.tenants
            .entry(tenant.to_owned())
            .or_default()
            .insert(key.to_owned(), value.clone());
        self.write_document(&doc)
    }
    fn delete(&self, tenant: &str, key: &str) -> Result<bool> {
        let Some(mut doc) = self.read_document()? else {
            return Ok(false);
        };
        if doc
            .tenants
            .get_mut(tenant)
            .and_then(|m| m.remove(key))
            .is_none()
        {
            return Ok(false);
        }
        if doc.tenants.get(tenant).is_some_and(BTreeMap::is_empty) {
            doc.tenants.remove(tenant);
        }
        self.write_document(&doc)?;
        Ok(true)
    }
    fn list_keys_with_prefix(&self, tenant: &str, prefix: &str) -> Result<Vec<String>> {
        let Some(doc) = self.read_document()? else {
            return Ok(Vec::new());
        };
        Ok(doc
            .tenants
            .get(tenant)
            .map(|e| {
                e.keys()
                    .filter(|k| k.starts_with(prefix))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default())
    }
}

#[cfg(unix)]
fn check_unix_private_mode(meta: &Metadata) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    ensure!(
        (meta.mode() & 0o077) == 0,
        SecretStoreError::UnsafePermissions
    );
    Ok(())
}

#[cfg(not(unix))]
fn check_unix_private_mode(_meta: &Metadata) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn check_unix_status_mode(status: &pp_os::Status) -> Result<()> {
    let bad = status
        .posix_access()
        .is_some_and(|a| (a.mode() & 0o077) != 0);
    ensure!(!bad, SecretStoreError::UnsafePermissions);
    Ok(())
}

#[cfg(not(unix))]
fn check_unix_status_mode(_status: &pp_os::Status) -> Result<()> {
    Ok(())
}

/// Thread-safe handle to the installation's non-database secret store.
pub struct SecretStore {
    path: PathBuf,
    configured_kind: BackendKind,
    backend: Mutex<Box<dyn SecretStoreBackend>>,
}

impl fmt::Debug for SecretStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretStore")
            .field("path", &self.path)
            .field("configured_kind", &self.configured_kind)
            .finish_non_exhaustive()
    }
}

impl SecretStore {
    /// Lazily prepares a [`SecretStore`] rooted at `data_dir` using `PP_SECRET_STORE`.
    pub fn open(data_dir: &Path) -> Self {
        match BackendKind::from_env() {
            Ok(kind) => Self::open_with_kind(data_dir, kind),
            Err(error) => Self {
                path: data_dir.join(SECRETS_DIR).join(SECRETS_FILE),
                configured_kind: BackendKind::Auto,
                backend: Mutex::new(Box::new(InvalidEnvBackend(error.to_string()))),
            },
        }
    }

    pub fn open_with_kind(data_dir: &Path, kind: BackendKind) -> Self {
        let backend: Box<dyn SecretStoreBackend> = match kind {
            BackendKind::Auto | BackendKind::File => Box::new(FileSecretStore::new(data_dir)),
            BackendKind::Keychain => Box::new(KeychainSecretStore::unavailable()),
        };
        Self {
            path: data_dir.join(SECRETS_DIR).join(SECRETS_FILE),
            configured_kind: kind,
            backend: Mutex::new(backend),
        }
    }

    pub fn open_with_backend(data_dir: &Path, backend: Box<dyn SecretStoreBackend>) -> Self {
        Self {
            path: data_dir.join(SECRETS_DIR).join(SECRETS_FILE),
            configured_kind: backend.kind(),
            backend: Mutex::new(backend),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn active_backend_kind(&self) -> Result<BackendKind> {
        Ok(self.lock_backend()?.kind())
    }

    pub fn get(&self, tenant: &str, key: &str) -> Result<Option<String>> {
        validate_identifier(tenant, key)?;
        let val = self.lock_backend()?.get(tenant, key)?;
        Ok(val.filter(|v| !v.is_empty()).map(|v| v.expose().to_owned()))
    }

    /// Stores `value` for `(tenant, key)`; empty string deletes without creating `.pp-secrets`.
    pub fn set(&self, tenant: &str, key: &str, value: &str) -> Result<()> {
        validate_identifier(tenant, key)?;
        if value.is_empty() {
            self.delete(tenant, key)?;
            return Ok(());
        }
        let secret = SecretValue::new(value.to_owned());
        self.lock_backend()?.set(tenant, key, &secret)
    }

    pub fn delete(&self, tenant: &str, key: &str) -> Result<bool> {
        validate_identifier(tenant, key)?;
        self.lock_backend()?.delete(tenant, key)
    }

    pub fn contains(&self, tenant: &str, key: &str) -> Result<bool> {
        Ok(self.get(tenant, key)?.is_some())
    }

    pub(crate) fn integration_secret_presence(&self, t: &str, id: &str) -> Result<(bool, bool)> {
        Ok((
            self.read_integration_secret(t, id, "api_key")?.is_some(),
            self.read_integration_secret(t, id, "password")?.is_some(),
        ))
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
        val: Option<&str>,
    ) -> Result<()> {
        let canon = canonical_integration_field(f);
        let k = integration_secret_key(id, canon);
        if let Some(s) = val {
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

    fn lock_backend(&self) -> Result<std::sync::MutexGuard<'_, Box<dyn SecretStoreBackend>>> {
        self.backend
            .lock()
            .map_err(|_| anyhow::anyhow!("Secret store lock poisoned"))
    }
}

fn validate_identifier(tenant: &str, key: &str) -> Result<()> {
    let valid = !tenant.trim().is_empty()
        && !key.trim().is_empty()
        && !tenant.contains('\0')
        && !key.contains('\0');
    ensure!(valid, SecretStoreError::InvalidIdentifier);
    Ok(())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SecretMigrationReport {
    pub migrated: u64,
    pub retained_existing: u64,
    pub cleared_empty: u64,
}

struct MigrationPlan {
    pending: Vec<(String, String, String, SecretValue)>,
    integration_updates: Vec<(i64, String)>,
    has_app_settings: bool,
    has_settings: bool,
    has_webhooks: bool,
}

fn collect_migration_plan(tx: &Connection) -> Result<MigrationPlan> {
    let mut plan = MigrationPlan {
        pending: Vec::new(),
        integration_updates: Vec::new(),
        has_app_settings: table_exists(tx, "app_settings")?,
        has_settings: false,
        has_webhooks: false,
    };
    if plan.has_app_settings {
        let q = "SELECT tenant_id, key, value FROM app_settings WHERE key IN ('github_pat', 'discord_notify_webhook_url') ORDER BY tenant_id, key";
        for (tenant, key, raw) in query_triples::<String>(tx, q)? {
            plan.has_settings = true;
            plan.pending
                .push((tenant, key.clone(), key, SecretValue::new(raw)));
        }
        let q = "SELECT rowid, tenant_id, value FROM app_settings WHERE key = 'integrations' ORDER BY rowid";
        for (rowid, tenant, raw) in query_triples::<i64>(tx, q)? {
            if raw.trim().is_empty() {
                continue;
            }
            let mut parsed: Value = serde_json::from_str(&raw)
                .map_err(|_| anyhow::anyhow!("Corrupt integrations JSON"))?;
            ensure!(
                parsed.is_array() || parsed.is_object(),
                "Integrations must be JSON"
            );
            if extract_integrations_value(&tenant, &mut parsed, &mut plan.pending)? {
                let scrubbed = serde_json::to_string(&parsed)?;
                if scrubbed != raw {
                    plan.integration_updates.push((rowid, scrubbed));
                }
            }
        }
    }
    if table_exists(tx, "notification_webhooks")? {
        let q = "SELECT tenant_id, id, secret FROM notification_webhooks WHERE secret IS NOT NULL ORDER BY tenant_id, id";
        for (tenant, wh_id, secret) in query_triples::<String>(tx, q)? {
            plan.has_webhooks = true;
            let k = notification_webhook_secret_key(&wh_id);
            plan.pending.push((
                tenant,
                k,
                "notification_webhooks.secret".into(),
                SecretValue::new(secret),
            ));
        }
    }
    Ok(plan)
}

fn write_and_scrub_plan(
    tx: &Connection,
    secret_store: &SecretStore,
    plan: MigrationPlan,
) -> Result<(SecretMigrationReport, Vec<String>)> {
    let (mut report, mut labels_seen) = (SecretMigrationReport::default(), BTreeSet::new());
    for (tenant, key, label, value) in &plan.pending {
        labels_seen.insert(label.clone());
        if value.expose().trim().is_empty() {
            report.cleared_empty += 1;
            continue;
        }
        if secret_store.get(tenant, key)?.is_some() {
            report.retained_existing += 1;
            continue;
        }
        secret_store.set(tenant, key, value.expose())?;
        let read_back = secret_store.get(tenant, key)?;
        ensure!(
            read_back.as_deref() == Some(value.expose()),
            "Secret migration read-back failed for {label}"
        );
        report.migrated += 1;
    }
    if plan.has_app_settings && plan.has_settings {
        let q =
            "DELETE FROM app_settings WHERE key IN ('github_pat', 'discord_notify_webhook_url')";
        tx.execute(q, params![])?;
    }
    for (rowid, scrubbed) in plan.integration_updates {
        tx.execute(
            "UPDATE app_settings SET value = ?1 WHERE rowid = ?2",
            params![scrubbed, rowid],
        )?;
    }
    if plan.has_webhooks {
        tx.execute(
            "UPDATE notification_webhooks SET secret = NULL WHERE secret IS NOT NULL",
            params![],
        )?;
    }
    Ok((report, labels_seen.into_iter().collect()))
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
    if plan.pending.is_empty() && plan.integration_updates.is_empty() {
        tx.commit()?;
        return Ok(SecretMigrationReport::default());
    }
    let (report, keys) = write_and_scrub_plan(&tx, secret_store, plan)?;
    tx.commit()?;
    let (m, r, c) = (
        report.migrated,
        report.retained_existing,
        report.cleared_empty,
    );
    tracing::info!(
        migrated = m,
        retained_existing = r,
        cleared_empty = c,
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

pub(crate) fn canonical_integration_field(field: &str) -> &str {
    match field {
        "api_key" | "apiKey" => "api_key",
        "access_code" | "accessCode" => "access_code",
        _ => field,
    }
}

fn encode_key_segment(s: &str) -> String {
    s.replace('%', "%25")
        .replace('/', "%2F")
        .replace(':', "%3A")
        .replace('\0', "%00")
}

fn integration_scoped_key(id: &str, scope: &str, path: &[&str]) -> String {
    let segs: Vec<String> = path.iter().map(|p| encode_key_segment(p)).collect();
    let head = if scope.is_empty() { "" } else { ":" };
    format!(
        "integration:{}:{scope}{head}{}",
        encode_key_segment(id),
        segs.join(":")
    )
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
    let scheme = raw
        .trim_start()
        .split_once("://")
        .is_some_and(|(s, _)| csv_has("http,https,ws,wss,mqtt,mqtts", &s.to_ascii_lowercase()));
    if !url_k && !scheme {
        return None;
    }
    let Ok(mut parsed) = Url::parse(raw) else {
        return unparsed_url_secret(raw, scheme || (url_k && raw.contains("://")));
    };
    let user = (!parsed.username().is_empty()).then(|| parsed.username().to_owned());
    let pass = parsed.password().map(str::to_owned);
    let query = parsed.query().map(str::to_owned);
    if user.is_none()
        && pass.is_none()
        && !parsed
            .query_pairs()
            .any(|(k, _)| is_secret_key(&k, &Value::Null))
    {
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
        let id = obj
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let mut ctx = SecretExtractor {
            tenant,
            id: id.as_deref().unwrap_or(""),
            claimed: BTreeSet::new(),
            pending: Vec::new(),
            changed: false,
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

struct SecretExtractor<'a> {
    tenant: &'a str,
    id: &'a str,
    claimed: BTreeSet<String>,
    pending: Vec<(String, String, String, SecretValue)>,
    changed: bool,
}

impl SecretExtractor<'_> {
    fn walk_object(
        &mut self,
        map: &mut Map<String, Value>,
        path: &[&str],
        direct: bool,
    ) -> Result<()> {
        let mut keys: Vec<String> = map.keys().cloned().collect();
        keys.sort_by_key(|k| match k.as_str() {
            "api_key" => 0,
            "access_code" => 1,
            "apiKey" | "accessCode" => 3,
            _ => 2,
        });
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
                        self.pending.push((
                            self.tenant.into(),
                            k,
                            format!("integrations.url.{parent}"),
                            SecretValue::new(sec),
                        ));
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
            self.pending.push((
                self.tenant.into(),
                key,
                format!("integrations.{field}"),
                SecretValue::new(raw),
            ));
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_err<T: fmt::Debug>(res: Result<T>, pred: fn(&SecretStoreError) -> bool) {
        let err = res.unwrap_err();
        assert!(
            err.downcast_ref::<SecretStoreError>().is_some_and(pred),
            "{err:?}"
        );
    }

    #[test]
    fn open_is_lazy_and_empty_writes_create_nothing() {
        let dir = pp_testkit::private_temp_dir(None).unwrap();
        let store = SecretStore::open_with_kind(dir.path(), BackendKind::Auto);
        assert_eq!(store.path(), dir.path().join(".pp-secrets/secrets.json"));
        assert!(!dir.path().join(".pp-secrets").exists());
        assert_eq!(store.get("default", "github_pat").unwrap(), None);
        assert!(!store.contains("default", "github_pat").unwrap());
        assert!(!store.delete("default", "github_pat").unwrap());
        store.set("default", "github_pat", "").unwrap();
        assert!(!dir.path().join(".pp-secrets").exists());
    }

    #[test]
    fn set_get_delete_and_atomic_persistence_across_reopen() {
        let dir = pp_testkit::private_temp_dir(None).unwrap();
        let store = SecretStore::open_with_kind(dir.path(), BackendKind::File);
        let pat = "SYNTHETIC_UNIT_GITHUB_PAT_01";
        let hook = "https://discord.com/api/webhooks/1/SYNTHETIC_UNIT_HOOK";
        store.set("default", "github_pat", pat).unwrap();
        store
            .set("default", "discord_notify_webhook_url", hook)
            .unwrap();
        store
            .set("other", "github_pat", "OTHER_TENANT_PAT")
            .unwrap();
        assert!(store.contains("default", "github_pat").unwrap());

        let reopened = SecretStore::open_with_kind(dir.path(), BackendKind::File);
        assert_eq!(
            reopened.get("default", "github_pat").unwrap().as_deref(),
            Some(pat)
        );
        let got_hook = reopened
            .get("default", "discord_notify_webhook_url")
            .unwrap();
        assert_eq!(got_hook.as_deref(), Some(hook));
        assert_eq!(
            reopened.get("other", "github_pat").unwrap().as_deref(),
            Some("OTHER_TENANT_PAT")
        );

        reopened.set("default", "github_pat", "").unwrap();
        assert_eq!(reopened.get("default", "github_pat").unwrap(), None);
        assert!(!reopened.contains("default", "github_pat").unwrap());
        assert!(reopened.delete("other", "github_pat").unwrap());
        assert!(!reopened.delete("other", "github_pat").unwrap());
        let got_hook = reopened
            .get("default", "discord_notify_webhook_url")
            .unwrap();
        assert_eq!(got_hook.as_deref(), Some(hook));
    }

    #[cfg(unix)]
    #[test]
    fn unix_permissions_enforce_0700_dir_and_0600_file_and_refuse_loose_modes() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let dir = pp_testkit::private_temp_dir(None).unwrap();
        let store = SecretStore::open_with_kind(dir.path(), BackendKind::File);
        store
            .set("default", "github_pat", "PERM_CHECK_PAT")
            .unwrap();
        let sdir = dir.path().join(SECRETS_DIR);
        let dir_mode = std::fs::symlink_metadata(&sdir).unwrap().mode() & 0o777;
        let file_mode = std::fs::symlink_metadata(store.path()).unwrap().mode() & 0o777;
        assert_eq!((dir_mode, file_mode), (0o700, 0o600));

        let is_unsafe = |e: &SecretStoreError| matches!(e, SecretStoreError::UnsafePermissions);
        std::fs::set_permissions(store.path(), std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_err(store.get("default", "github_pat"), is_unsafe);
        std::fs::set_permissions(store.path(), std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::set_permissions(&sdir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_err(store.set("default", "github_pat", "NEXT"), is_unsafe);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_dir_and_symlink_file_are_refused() {
        use std::os::unix::fs::symlink;
        let is_symlink = |e: &SecretStoreError| matches!(e, SecretStoreError::SymlinkRefused);
        let dir = pp_testkit::private_temp_dir(None).unwrap();
        let decoy = dir.path().join("decoy");
        std::fs::create_dir(&decoy).unwrap();
        symlink(&decoy, dir.path().join(SECRETS_DIR)).unwrap();
        let store = SecretStore::open_with_kind(dir.path(), BackendKind::File);
        assert_err(store.get("default", "github_pat"), is_symlink);
        assert_err(store.set("default", "github_pat", "X"), is_symlink);
        assert_err(store.delete("default", "github_pat"), is_symlink);

        let dir2 = pp_testkit::private_temp_dir(None).unwrap();
        pp_os::create_private_dir(&dir2.path().join(SECRETS_DIR)).unwrap();
        let decoy_file = dir2.path().join("decoy.json");
        std::fs::write(&decoy_file, b"{\"version\":1,\"tenants\":{}}\n").unwrap();
        let store2 = SecretStore::open_with_kind(dir2.path(), BackendKind::File);
        symlink(&decoy_file, store2.path()).unwrap();
        assert_err(store2.get("default", "github_pat"), is_symlink);
    }

    #[test]
    fn corrupt_json_is_refused_without_leaking_contents() {
        let dir = pp_testkit::private_temp_dir(None).unwrap();
        let store = SecretStore::open_with_kind(dir.path(), BackendKind::File);
        store.set("default", "github_pat", "GOOD_VALUE").unwrap();
        let sentinel = "CORRUPT_SECRET_SENTINEL_NEVER_LOG";
        std::fs::write(store.path(), format!("{{\"broken\": \"{sentinel}\"")).unwrap();
        for err in [
            store.get("default", "github_pat").unwrap_err(),
            store.set("default", "github_pat", "X").unwrap_err(),
            store.delete("default", "github_pat").unwrap_err(),
        ] {
            assert!(matches!(
                err.downcast_ref(),
                Some(SecretStoreError::CorruptStore)
            ));
            assert!(!err.to_string().contains(sentinel) && !format!("{err:?}").contains(sentinel));
        }
    }

    #[test]
    fn debug_and_keychain_adapter_seam_redact_secrets() {
        struct MemoryKeychain(Mutex<BTreeMap<(String, String), SecretValue>>);
        impl KeychainProvider for MemoryKeychain {
            fn get(&self, s: &str, a: &str) -> Result<Option<SecretValue>> {
                Ok(self.0.lock().unwrap().get(&(s.into(), a.into())).cloned())
            }
            fn set(&self, s: &str, a: &str, v: &SecretValue) -> Result<()> {
                self.0
                    .lock()
                    .unwrap()
                    .insert((s.into(), a.into()), v.clone());
                Ok(())
            }
            fn delete(&self, s: &str, a: &str) -> Result<bool> {
                Ok(self
                    .0
                    .lock()
                    .unwrap()
                    .remove(&(s.into(), a.into()))
                    .is_some())
            }
        }
        let dir = pp_testkit::private_temp_dir(None).unwrap();
        let sentinel = "SENTINEL_DEBUG_SECRET_987654";
        assert!(!format!("{:?}", SecretValue::new(sentinel)).contains(sentinel));
        let kc = KeychainSecretStore::with_provider(Box::new(MemoryKeychain(Mutex::default())));
        let store = SecretStore::open_with_backend(dir.path(), Box::new(kc));
        assert_eq!(store.active_backend_kind().unwrap(), BackendKind::Keychain);
        store.set("default", "github_pat", sentinel).unwrap();
        assert!(!dir.path().join(SECRETS_DIR).exists());
        assert_eq!(
            store.get("default", "github_pat").unwrap().as_deref(),
            Some(sentinel)
        );
        assert!(!format!("{store:?}").contains(sentinel));
        store.set("default", "github_pat", "").unwrap();
        assert_eq!(store.get("default", "github_pat").unwrap(), None);
        assert_eq!(BackendKind::parse("auto").unwrap(), BackendKind::Auto);
        assert_eq!(BackendKind::parse("FILE").unwrap(), BackendKind::File);
        assert_eq!(
            BackendKind::parse("keychain").unwrap(),
            BackendKind::Keychain
        );
        assert!(BackendKind::parse("unknown").is_err());
        let unavail = SecretStore::open_with_kind(dir.path(), BackendKind::Keychain);
        assert_err(unavail.get("default", "github_pat"), |e| {
            matches!(e, SecretStoreError::KeychainUnavailable)
        });
    }
}
