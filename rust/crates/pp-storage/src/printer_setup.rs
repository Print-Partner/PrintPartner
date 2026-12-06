//! Printer setup: adding, editing and removing integrations, and adding,
//! reading, editing and removing printers.
//!
//! Each kind lives in one `app_settings` document with one typed shape
//! ([`integrations`], [`printers`]). A write runs through the write seam: it
//! proves the credential, parses the whole stored document, changes it and
//! stores it, in one transaction. A read runs through the read seam. A
//! document that is not the typed shape refuses every operation and is left
//! as it is.
//!
//! A stored row may hold keys its typed shape does not name. They ride along
//! in [`Unread`]: no code reads them, no answer or log carries them, and an
//! edit stores them back as they were. The Node import does not write them.
//! It drops a key the typed shape has no place for and names the field in
//! its report (GRE-1523).
//!
//! Errors are [`PrinterSetupError`]. This module holds no status codes and no
//! response text; `pp-api` maps the variants.

pub(crate) mod integrations;
pub(crate) mod printers;

use crate::{
    SettingsClient, Shared, WriterFailure, WriterOwner,
    auth::{AuthPolicy, Secret},
    read_model::Credential,
    secret_store::{SecretStore, extract_url_credentials, integration_url_secret_key},
    tls_pins,
    write::{Installation, authorize},
};
use integrations::{Entry, Integration};
pub use integrations::{IntegrationPatch, IntegrationSummary, NewIntegration, ServiceKind};
pub use printers::{LoadedFilament, NewPrinter, Printer, PrinterPatch};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

const INTEGRATIONS_KEY: &str = crate::INTEGRATIONS_SETTING;
const SPOOLMAN_DEFAULT_KEY: &str = "default_spoolman_integration_id";
/// Rows of every kind count. One person's farm stays far below this.
pub const MAX_INTEGRATIONS: usize = 64;
pub const MAX_PRINTERS: usize = 64;

/// The keys of a stored row, or of an integration's `config`, that the typed
/// shape does not name, each with its stored value. They may hold a secret,
/// so there is no accessor and `Debug` prints only how many keys there are.
/// Serializing a stored row writes them back, which is how an edit keeps
/// them; an answer is built field by field and never from a serialized row.
#[derive(Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(transparent)]
pub struct Unread(Box<serde_json::Map<String, serde_json::Value>>);

impl fmt::Debug for Unread {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Unread({} keys)", self.0.len())
    }
}

/// A request field with a value this module refuses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Kind,
    Name,
    BaseUrl,
    Username,
    ApiKey,
    Password,
    Model,
    BedWidth,
    BedDepth,
    BedHeight,
    Margin,
    FilamentSlots,
    IntegrationId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Empty,
    TooLong,
    /// Not an absolute `http` or `https` URL with a host.
    NotHttpUrl,
    /// The URL carries a username or password.
    HasCredentials,
    /// A kind Rust keeps but cannot create.
    NotCreatable,
    /// The kind does not sign in with this field.
    NotUsedByKind,
    /// A stored secret an address change must send again, or clear.
    NotResent,
    /// A number outside what its field takes; `printers` has the ranges.
    OutOfRange,
    /// No stored Moonraker, PrusaLink or Bambu integration has that id.
    NotAPrinterHost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidField {
    pub field: Field,
    pub reason: Reason,
}

/// Why the stored document is not the typed shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocumentFault {
    NotAList,
    /// The entry has no `type` this code knows.
    UnknownKind,
    /// The entry does not match the shape of its kind, or has no id.
    WrongShape,
    DuplicateId,
}

/// One of the two stored documents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetupDocument {
    Integrations,
    Printers,
}

/// Where a stored document stops being the typed shape. It names the entry
/// and never holds a stored value, so it is safe to log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidDocument {
    pub document: SetupDocument,
    /// The entry's position in the list; `None` when the text is not a list.
    pub entry: Option<usize>,
    pub reason: DocumentFault,
}

#[derive(Debug, thiserror::Error)]
pub enum PrinterSetupError {
    /// The request has these invalid fields. Nothing was stored.
    #[error("{} request field(s) are invalid", .0.len())]
    Invalid(Vec<InvalidField>),
    #[error("no stored integration or printer has that id")]
    NotFound,
    #[error("the installation already has as many of these as it may hold")]
    LimitReached,
    /// The integration is a kind Rust keeps but cannot edit.
    #[error("the stored integration is a kind that cannot be edited")]
    NotEditable,
    #[error("the integration changed since it was read")]
    IntegrationChanged,
    /// A filament slot the edit would remove still holds filament.
    #[error("a filament slot the edit removes holds filament")]
    SlotHoldsFilament,
    /// Every operation is refused and the stored text is untouched.
    #[error("a stored printer setup document is not the typed shape")]
    StoredDocumentInvalid(InvalidDocument),
    #[error(transparent)]
    Writer(#[from] WriterFailure),
}

impl From<rusqlite::Error> for PrinterSetupError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Writer(error.into())
    }
}

#[derive(Clone)]
pub struct PrinterSetupClient {
    shared: Arc<Shared>,
    /// The read-only pool, for reads through the read seam.
    readers: SettingsClient,
    policy: AuthPolicy,
}

impl WriterOwner {
    pub fn printer_setup(&self, policy: AuthPolicy) -> anyhow::Result<PrinterSetupClient> {
        crate::auth::validate_policy(policy)?;
        Ok(PrinterSetupClient {
            shared: self.client.shared.clone(),
            readers: self.client(),
            policy,
        })
    }
}

impl PrinterSetupClient {
    /// Stores a new integration with its secrets in `SecretStore` and answers
    /// it without its secrets.
    pub fn create_integration(
        &self,
        credential: Credential,
        new: NewIntegration,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<IntegrationSummary, PrinterSetupError> {
        let policy = self.policy;
        let secret_store = Arc::clone(&self.shared.secret_store);
        let name = "printer_setup.create_integration";
        self.shared.write(name, cancelled, wait, move |tx, _| {
            let installation = authorize(tx, &credential, policy)?;
            let mut entries = load(tx, &installation)?;
            let id = hex::encode(rand::random::<[u8; 16]>());
            let mut row =
                Integration::new(new, id, now(tx)?).map_err(PrinterSetupError::Invalid)?;
            if entries.len() >= MAX_INTEGRATIONS {
                return Err(PrinterSetupError::LimitReached);
            }
            let summary = row.summary();
            let (_, api_slot, pw_slot) = row.url_and_secrets_mut();
            let (api_key, password) = (api_slot.take(), pw_slot.take());
            entries.push(Entry::Host(row));
            save(tx, &installation, &entries)?;
            for (field, secret) in [("api_key", api_key), ("password", password)] {
                if let Some(secret) = secret {
                    secret_store
                        .write_integration_secret(
                            installation.id(),
                            &summary.id,
                            field,
                            Some(secret.expose()),
                        )
                        .map_err(WriterFailure::Internal)?;
                }
            }
            Ok(summary)
        })?
    }

    /// Changes what `patch` sends on the integration with `id`, in one
    /// write, keeping credentials in `SecretStore` and answering without them.
    /// A kind Rust keeps but cannot create is [`PrinterSetupError::NotEditable`].
    pub fn update_integration(
        &self,
        credential: Credential,
        id: String,
        patch: IntegrationPatch,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<IntegrationSummary, PrinterSetupError> {
        let policy = self.policy;
        let secret_store = Arc::clone(&self.shared.secret_store);
        let name = "printer_setup.update_integration";
        self.shared.write(name, cancelled, wait, move |tx, _| {
            let installation = authorize(tx, &credential, policy)?;
            let mut entries = load(tx, &installation)?;
            let entry = entries.iter_mut().find(|entry| entry.id() == id);
            let Entry::Host(row) = entry.ok_or(PrinterSetupError::NotFound)? else {
                return Err(PrinterSetupError::NotEditable);
            };
            if let Some(expected) = &patch.expected_revision
                && expected != row.revision()
            {
                return Err(PrinterSetupError::IntegrationChanged);
            }
            let tenant = installation.id();
            let (in_k, in_p) = secret_store
                .integration_secret_presence(tenant, &id)
                .map_err(WriterFailure::Internal)?;
            let ks = patch.api_key.as_ref().map(Option::is_some);
            let ps = patch.password.as_ref().map(Option::is_some);
            let PatchResult(uc, up, ilk, ilp) = apply_host_patch(row, patch, in_k, in_p)?;
            let mut summary = row.summary();
            save(tx, &installation, &entries)?;
            let patches = [("api_key", ks, in_k, ilk), ("password", ps, in_p, ilp)];
            let (hk, hp) = sync_patch_secrets(&secret_store, tenant, &id, patches, uc, up)?;
            (summary.has_api_key, summary.has_password) = (hk, hp);
            Ok(summary)
        })?
    }

    /// Every stored integration, in stored order, without its secrets: a view
    /// says only whether an API key or password is set. Kinds Rust cannot
    /// create are listed too, so they can be deleted.
    pub fn list_integrations(
        &self,
        credential: Credential,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<Vec<IntegrationSummary>, PrinterSetupError> {
        let secret_store = Arc::clone(&self.shared.secret_store);
        let name = "printer_setup.list_integrations";
        self.readers.read(name, cancelled, wait, |tx| {
            let installation = authorize(tx, &credential, self.policy)?;
            load(tx, &installation)?
                .iter()
                .map(|entry| Ok(hydrate_entry(&secret_store, installation.id(), entry)?))
                .collect()
        })?
    }

    /// Removes the integration of any kind with `id`, together with its TLS
    /// pin, its `SecretStore` credentials, and a Spoolman default that names
    /// it, and answers what it removed. A printer that linked it keeps the id
    /// and reads as unlinked.
    pub fn delete_integration(
        &self,
        credential: Credential,
        id: String,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<IntegrationSummary, PrinterSetupError> {
        let policy = self.policy;
        let secret_store = Arc::clone(&self.shared.secret_store);
        let name = "printer_setup.delete_integration";
        self.shared.write(name, cancelled, wait, move |tx, _| {
            let installation = authorize(tx, &credential, policy)?;
            let mut entries = load(tx, &installation)?;
            let index = entries
                .iter()
                .position(|entry| entry.id() == id)
                .ok_or(PrinterSetupError::NotFound)?;
            let removed = hydrate_entry(&secret_store, installation.id(), &entries.remove(index))?;
            save(tx, &installation, &entries)?;
            // An older helper that answers `anyhow`: converted here, by name.
            tls_pins::execute(
                tx,
                tls_pins::Command::Reset {
                    integration: id.clone(),
                },
            )
            .map_err(WriterFailure::from)?;
            tx.execute(
                "UPDATE app_settings SET value='' WHERE tenant_id=?1 AND key=?2 AND value=?3",
                params![installation.id(), SPOOLMAN_DEFAULT_KEY, removed.id],
            )?;
            secret_store
                .delete_integration_secrets(installation.id(), &id)
                .map_err(WriterFailure::Internal)?;
            Ok(removed)
        })?
    }
}

struct PatchResult(bool, Option<String>, Option<Secret>, Option<Secret>);

fn apply_host_patch(
    row: &mut Integration,
    patch: IntegrationPatch,
    in_k: bool,
    in_p: bool,
) -> Result<PatchResult, PrinterSetupError> {
    let (u, ak, pw) = row.url_and_secrets_mut();
    let changed = patch.base_url.as_deref().is_some_and(|n| n != u.as_str());
    let (hk, hp) = (in_k || ak.is_some(), in_p || pw.is_some());
    let updated_at = row.next_update(time::OffsetDateTime::now_utc())?;
    row.apply(patch, updated_at, hk, hp)
        .map_err(PrinterSetupError::Invalid)?;
    let (u, ak, pw) = row.url_and_secrets_mut();
    let url_payload = extract_url_credentials(u, true).and_then(|(p, c)| {
        *u = c;
        p
    });
    Ok(PatchResult(changed, url_payload, ak.take(), pw.take()))
}

fn hydrate_entry(
    ss: &SecretStore,
    tenant: &str,
    entry: &Entry,
) -> Result<IntegrationSummary, WriterFailure> {
    let mut s = entry.summary();
    let (k, p) = ss
        .integration_secret_presence(tenant, &s.id)
        .map_err(WriterFailure::Internal)?;
    s.has_api_key |= k;
    s.has_password |= p;
    Ok(s)
}

fn sync_patch_secrets(
    store: &SecretStore,
    tenant: &str,
    id: &str,
    patches: [(&str, Option<bool>, bool, Option<Secret>); 2],
    base_url_changed: bool,
    url_payload: Option<String>,
) -> Result<(bool, bool), WriterFailure> {
    let mut flags = [false, false];
    for (idx, (field, patch_set, in_store, inline)) in patches.into_iter().enumerate() {
        let (has, write) = match (patch_set, inline) {
            (Some(true), Some(secret)) => (true, Some(Some(secret))),
            (Some(_), _) => (false, Some(None)),
            (None, Some(legacy)) if !in_store => (true, Some(Some(legacy))),
            (None, _) => (in_store, None),
        };
        if let Some(next) = write {
            let val = next.as_ref().map(Secret::expose);
            store
                .write_integration_secret(tenant, id, field, val)
                .map_err(WriterFailure::Internal)?;
        }
        flags[idx] = has;
    }
    let url_key = integration_url_secret_key(id, &["base_url"]);
    if base_url_changed {
        store
            .delete(tenant, &url_key)
            .map_err(WriterFailure::Internal)?;
    } else if let Some(payload) = url_payload
        && store
            .get(tenant, &url_key)
            .map_err(WriterFailure::Internal)?
            .is_none()
    {
        store
            .set(tenant, &url_key, &payload)
            .map_err(WriterFailure::Internal)?;
    }
    Ok((flags[0], flags[1]))
}

/// The whole stored integrations document.
fn load(
    tx: &Transaction<'_>,
    installation: &Installation,
) -> Result<Vec<Entry>, PrinterSetupError> {
    let Some(text) = stored(tx, installation, INTEGRATIONS_KEY)? else {
        return Ok(Vec::new());
    };
    integrations::parse(&text).map_err(invalid_document)
}

fn save(
    tx: &Transaction<'_>,
    installation: &Installation,
    entries: &[Entry],
) -> Result<(), PrinterSetupError> {
    store(tx, installation, INTEGRATIONS_KEY, entries)
}

/// A stored document's text. No row and an empty value are both no document.
fn stored(
    tx: &Transaction<'_>,
    installation: &Installation,
    key: &str,
) -> rusqlite::Result<Option<String>> {
    tx.query_row(
        "SELECT value FROM app_settings WHERE tenant_id=?1 AND key=?2 AND value<>''",
        params![installation.id(), key],
        |row| row.get(0),
    )
    .optional()
}

fn store(
    tx: &Transaction<'_>,
    installation: &Installation,
    key: &str,
    document: &(impl serde::Serialize + ?Sized),
) -> Result<(), PrinterSetupError> {
    let text =
        serde_json::to_string(document).map_err(|error| WriterFailure::Internal(error.into()))?;
    tx.execute(
        "INSERT INTO app_settings(tenant_id,key,value) VALUES(?1,?2,?3) ON CONFLICT(tenant_id,key) DO UPDATE SET value=excluded.value",
        params![installation.id(), key, text],
    )?;
    Ok(())
}

fn invalid_document(fault: InvalidDocument) -> PrinterSetupError {
    tracing::error!(document = ?fault.document, entry = ?fault.entry, reason = ?fault.reason, "stored printer setup document is invalid");
    PrinterSetupError::StoredDocumentInvalid(fault)
}

/// UTC now as SQLite writes it, with milliseconds.
fn now(tx: &Transaction<'_>) -> rusqlite::Result<String> {
    tx.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |row| {
        row.get(0)
    })
}

#[cfg(test)]
mod tests;
