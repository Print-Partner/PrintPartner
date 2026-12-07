//! Lazy, non-backup credential storage outside SQLite ([ADR 0018]).
//!
//! Stores credentials at `<data-dir>/.pp-secrets/secrets.json` (`0700`/`0600`
//! on Unix, symlink refusal, atomic temp-file publish, zeroized memory, and
//! redacted `Debug`) with a [`SecretStoreBackend`] seam for OS keychains.
//! `.pp-secrets` is excluded from `archive::FULL_ROOTS` and `restore::journal`.

mod integrations;
mod migration;

use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fmt,
    fs::Metadata,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};

pub(crate) use integrations::integration_url_secret_key;
pub(crate) use migration::{extract_url_credentials, migrate_from_sqlite};

pub const SECRETS_DIR: &str = ".pp-secrets";
pub const SECRETS_FILE: &str = "secrets.json";
pub const ENV_BACKEND: &str = "PP_SECRET_STORE";
pub const KEYCHAIN_SERVICE: &str = "com.poitee.printpartner";
pub const MIGRATED_SETTING_KEYS: [&str; 2] = ["github_pat", "discord_notify_webhook_url"];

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
        let encoded = serde_json::to_vec(doc).map_err(|_| SecretStoreError::CorruptStore)?;
        let mut bytes = ZeroizingBytes(encoded);
        bytes.0.push(b'\n');
        ensure!(
            bytes.0.len() as u64 <= MAX_SECRETS_BYTES,
            SecretStoreError::TooLarge
        );
        self.ensure_dir()?;
        let _ = Self::inspect_entry(&self.file_path, false)?;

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

    /// Reads `(tenant, key)` as a zeroizing [`SecretValue`].
    pub fn get_secret(&self, tenant: &str, key: &str) -> Result<Option<SecretValue>> {
        validate_identifier(tenant, key)?;
        Ok(self
            .lock_backend()?
            .get(tenant, key)?
            .filter(|v| !v.is_empty()))
    }

    /// Stores a [`SecretValue`] for `(tenant, key)`; empty values delete without creating `.pp-secrets`.
    pub fn set_secret(&self, tenant: &str, key: &str, value: &SecretValue) -> Result<()> {
        validate_identifier(tenant, key)?;
        if value.is_empty() {
            self.delete(tenant, key)?;
            return Ok(());
        }
        self.lock_backend()?.set(tenant, key, value)
    }

    /// Atomically reads, transforms, and conditionally persists `(tenant, key)` under the store lock.
    pub fn update_secret<T, E>(
        &self,
        tenant: &str,
        key: &str,
        update: impl FnOnce(Option<SecretValue>) -> std::result::Result<(Option<SecretValue>, T), E>,
    ) -> Result<std::result::Result<T, E>> {
        validate_identifier(tenant, key)?;
        let backend = self.lock_backend()?;
        let current = backend.get(tenant, key)?.filter(|v| !v.is_empty());
        match update(current) {
            Ok((Some(next), out)) => {
                if next.is_empty() {
                    backend.delete(tenant, key)?;
                } else {
                    backend.set(tenant, key, &next)?;
                }
                Ok(Ok(out))
            }
            Ok((None, out)) => Ok(Ok(out)),
            Err(err) => Ok(Err(err)),
        }
    }

    pub(super) fn lock_backend(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, Box<dyn SecretStoreBackend>>> {
        self.backend
            .lock()
            .map_err(|_| anyhow::anyhow!("Secret store lock poisoned"))
    }
}

pub(super) fn validate_identifier(tenant: &str, key: &str) -> Result<()> {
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

    #[test]
    fn oversized_write_is_rejected_without_corrupting_existing_secrets() {
        let dir = pp_testkit::private_temp_dir(None).unwrap();
        let store = SecretStore::open_with_kind(dir.path(), BackendKind::File);
        store.set("default", "github_pat", "KEEP_ME").unwrap();
        let huge = "x".repeat(MAX_SECRETS_BYTES as usize + 1);
        assert_err(store.set("default", "huge", &huge), |e| {
            matches!(e, SecretStoreError::TooLarge)
        });
        assert_eq!(
            store.get("default", "github_pat").unwrap().as_deref(),
            Some("KEEP_ME")
        );
        let reopened = SecretStore::open_with_kind(dir.path(), BackendKind::File);
        assert_eq!(
            reopened.get("default", "github_pat").unwrap().as_deref(),
            Some("KEEP_ME")
        );
    }
}
