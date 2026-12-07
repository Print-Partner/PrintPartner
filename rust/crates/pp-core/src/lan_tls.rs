//! Credential-store-backed Optional LAN HTTPS manager (`GRE-378`).
//! Private keys stay exclusively in `SecretStore`; OS trust roots are untouched.

use pp_gateway::lan_tls::{
    DEFAULT_CA_VALIDITY_DAYS, DEFAULT_LEAF_VALIDITY_DAYS, GeneratedCert, LanAddress, LanTlsError,
    LanTlsHandle, LanTlsInfo, LanTlsMode, ValidatedLanTls, generate_ca, issue_leaf,
    validate_material,
};
use pp_storage::secret_store::{SecretStore, SecretValue};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    error::Error,
    fmt,
    sync::{Arc, Mutex, PoisonError},
    time::SystemTime,
};

const TENANT: &str = "default";
const BUNDLE_VERSION: u32 = 1;
const KEY_PER_INSTALL_BUNDLE: &str = "lan_tls_per_install_bundle";
const KEY_BYO_BUNDLE: &str = "lan_tls_byo_bundle";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PerInstallBundle {
    version: u32,
    ca_cert_pem: String,
    ca_key_pem: SecretValue,
    leaf_cert_pem: String,
    leaf_key_pem: SecretValue,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ByoBundle {
    version: u32,
    cert_chain_pem: String,
    private_key_pem: SecretValue,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ca_cert_pem: Option<String>,
}

/// Failure loading, validating, or persisting LAN HTTPS material.
#[derive(Debug)]
pub enum LanTlsStoreError {
    Tls(LanTlsError),
    Store(String),
}

impl fmt::Display for LanTlsStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tls(error) => error.fmt(f),
            Self::Store(message) => write!(f, "secret store failed: {message}"),
        }
    }
}

impl Error for LanTlsStoreError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Tls(error) => Some(error),
            Self::Store(_) => None,
        }
    }
}

impl From<LanTlsError> for LanTlsStoreError {
    fn from(error: LanTlsError) -> Self {
        Self::Tls(error)
    }
}

fn store_err(error: impl fmt::Display) -> LanTlsStoreError {
    LanTlsStoreError::Store(error.to_string())
}

fn encode_bundle<T: Serialize>(bundle: &T) -> Result<SecretValue, LanTlsStoreError> {
    serde_json::to_string(bundle)
        .map(SecretValue::new)
        .map_err(|_| store_err("failed to serialize TLS bundle"))
}

fn decode_bundle<T: DeserializeOwned>(
    raw: &SecretValue,
    version_of: impl FnOnce(&T) -> u32,
) -> Result<T, LanTlsStoreError> {
    let bundle: T = serde_json::from_str(raw.expose())
        .map_err(|_| store_err("invalid TLS bundle in secret store"))?;
    if version_of(&bundle) != BUNDLE_VERSION {
        return Err(store_err("unsupported TLS bundle version in secret store"));
    }
    Ok(bundle)
}

/// Manages per-install CA and BYO TLS certificates backed by `SecretStore` and
/// hot-swaps the active [`LanTlsHandle`] without breaking active sessions.
#[derive(Clone)]
pub struct LanTlsManager {
    secrets: Arc<SecretStore>,
    active: Arc<Mutex<Option<LanTlsHandle>>>,
}

impl LanTlsManager {
    pub fn new(secrets: Arc<SecretStore>) -> Self {
        Self {
            secrets,
            active: Arc::new(Mutex::new(None)),
        }
    }

    fn lock_active(&self) -> std::sync::MutexGuard<'_, Option<LanTlsHandle>> {
        self.active.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn swap_active(
        active: &mut Option<LanTlsHandle>,
        validated: ValidatedLanTls,
    ) -> Result<LanTlsHandle, LanTlsStoreError> {
        if let Some(handle) = active.as_ref() {
            handle.swap(validated)?;
            Ok(handle.clone())
        } else {
            let handle = LanTlsHandle::new(validated)?;
            *active = Some(handle.clone());
            Ok(handle)
        }
    }

    fn issue_and_validate(
        ca_cert: &str,
        ca_key: &str,
        addrs: &[LanAddress],
        now: SystemTime,
    ) -> Result<(GeneratedCert, ValidatedLanTls), LanTlsStoreError> {
        let leaf = issue_leaf(ca_cert, ca_key, addrs, now, DEFAULT_LEAF_VALIDITY_DAYS)?;
        let val = validate_material(
            LanTlsMode::PerInstallCa,
            &leaf.cert_pem,
            leaf.key_pem.expose(),
            Some(ca_cert),
            addrs,
            now,
        )?;
        Ok((leaf, val))
    }

    fn pack_per_install(
        ca_cert_pem: String,
        ca_key_pem: SecretValue,
        leaf: GeneratedCert,
    ) -> Result<SecretValue, LanTlsStoreError> {
        encode_bundle(&PerInstallBundle {
            version: BUNDLE_VERSION,
            ca_cert_pem,
            ca_key_pem,
            leaf_cert_pem: leaf.cert_pem,
            leaf_key_pem: SecretValue::new(leaf.key_pem.expose().to_owned()),
        })
    }

    /// Ensure a per-install CA and valid leaf exist for `addresses`.
    pub fn ensure_per_install_ca(
        &self,
        addresses: &[LanAddress],
    ) -> Result<LanTlsHandle, LanTlsStoreError> {
        if addresses.is_empty() {
            return Err(LanTlsError::NoSanAddresses.into());
        }
        let now = SystemTime::now();
        let mut active = self.lock_active();
        let val = self
            .secrets
            .update_secret(TENANT, KEY_PER_INSTALL_BUNDLE, |current| match current {
                Some(raw) => {
                    let b: PerInstallBundle = decode_bundle(&raw, |b| b.version)?;
                    if let Ok(val) = validate_material(
                        LanTlsMode::PerInstallCa,
                        &b.leaf_cert_pem,
                        b.leaf_key_pem.expose(),
                        Some(&b.ca_cert_pem),
                        addresses,
                        now,
                    ) {
                        return Ok((None, val));
                    }
                    let (leaf, val) =
                        Self::issue_and_validate(&b.ca_cert_pem, b.ca_key_pem.expose(), addresses, now)?;
                    let next = Self::pack_per_install(b.ca_cert_pem, b.ca_key_pem, leaf)?;
                    Ok((Some(next), val))
                }
                None => {
                    let ca = generate_ca(now, DEFAULT_CA_VALIDITY_DAYS)?;
                    let ca_key = SecretValue::new(ca.key_pem.expose().to_owned());
                    let (leaf, val) =
                        Self::issue_and_validate(&ca.cert_pem, ca_key.expose(), addresses, now)?;
                    let next = Self::pack_per_install(ca.cert_pem, ca_key, leaf)?;
                    Ok((Some(next), val))
                }
            })
            .map_err(store_err)??;
        Self::swap_active(&mut active, val)
    }

    /// Issue a fresh leaf certificate for `addresses` and hot-swap the active listener.
    pub fn renew_leaf(&self, addresses: &[LanAddress]) -> Result<LanTlsInfo, LanTlsStoreError> {
        if addresses.is_empty() {
            return Err(LanTlsError::NoSanAddresses.into());
        }
        let mut active = self.lock_active();
        let val = self
            .secrets
            .update_secret(TENANT, KEY_PER_INSTALL_BUNDLE, |current| {
                let raw = current
                    .ok_or_else(|| store_err("per-install CA has not been generated yet"))?;
                let b: PerInstallBundle = decode_bundle(&raw, |b| b.version)?;
                let (leaf, val) = Self::issue_and_validate(
                    &b.ca_cert_pem,
                    b.ca_key_pem.expose(),
                    addresses,
                    SystemTime::now(),
                )?;
                let next = Self::pack_per_install(b.ca_cert_pem, b.ca_key_pem, leaf)?;
                Ok((Some(next), val))
            })
            .map_err(store_err)??;
        Self::swap_active(&mut active, val).map(|h| h.info())
    }

    /// Validate and store explicitly configured bring-your-own certificate material.
    pub fn configure_byo(
        &self,
        cert_chain_pem: &str,
        private_key_pem: &str,
        ca_cert_pem: Option<&str>,
        addresses: &[LanAddress],
    ) -> Result<LanTlsHandle, LanTlsStoreError> {
        let mut active = self.lock_active();
        let val = validate_material(
            LanTlsMode::BringYourOwn,
            cert_chain_pem,
            private_key_pem,
            ca_cert_pem,
            addresses,
            SystemTime::now(),
        )?;
        let encoded = encode_bundle(&ByoBundle {
            version: BUNDLE_VERSION,
            cert_chain_pem: val.canonical_cert_chain_pem().to_owned(),
            private_key_pem: SecretValue::new(val.canonical_private_key_pem().expose().to_owned()),
            ca_cert_pem: val.canonical_ca_cert_pem().map(str::to_owned),
        })?;
        self.secrets
            .set_secret(TENANT, KEY_BYO_BUNDLE, &encoded)
            .map_err(store_err)?;
        Self::swap_active(&mut active, val)
    }

    /// Load previously configured bring-your-own certificate material from `SecretStore`.
    pub fn load_byo(&self, addresses: &[LanAddress]) -> Result<LanTlsHandle, LanTlsStoreError> {
        let mut active = self.lock_active();
        let raw = self
            .secrets
            .get_secret(TENANT, KEY_BYO_BUNDLE)
            .map_err(store_err)?
            .ok_or_else(|| store_err("bring-your-own certificate is not configured"))?;
        let bundle: ByoBundle = decode_bundle(&raw, |b| b.version)?;
        let val = validate_material(
            LanTlsMode::BringYourOwn,
            &bundle.cert_chain_pem,
            bundle.private_key_pem.expose(),
            bundle.ca_cert_pem.as_deref(),
            addresses,
            SystemTime::now(),
        )?;
        Self::swap_active(&mut active, val)
    }

    /// Stored per-install CA certificate PEM for manual device trust export.
    pub fn ca_certificate_pem(&self) -> Result<Option<String>, LanTlsStoreError> {
        let _active = self.lock_active();
        let Some(raw) = self
            .secrets
            .get_secret(TENANT, KEY_PER_INSTALL_BUNDLE)
            .map_err(store_err)?
        else {
            return Ok(None);
        };
        let bundle: PerInstallBundle = decode_bundle(&raw, |b| b.version)?;
        Ok(Some(bundle.ca_cert_pem))
    }

    /// Active TLS certificate metadata, if LAN HTTPS has been prepared.
    pub fn status(&self) -> Option<LanTlsInfo> {
        self.lock_active().as_ref().map(LanTlsHandle::info)
    }

    /// Active hot-swappable TLS handle, if LAN HTTPS has been prepared.
    pub fn handle(&self) -> Option<LanTlsHandle> {
        self.lock_active().clone()
    }
}
