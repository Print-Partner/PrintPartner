/// Shipped Ambrosia / fallback filament catalog embedded into `pp-storage`.
pub const BUNDLED_FILAMENT_CATALOG_JSON: &str = include_str!("../data/filament-catalog.json");

pub mod production;

pub mod admin;
pub mod app_settings;
pub mod filaments;
pub mod import;

pub mod archive;
mod auth_scheduler;
use auth_scheduler::*;
pub mod accepted_artifacts;
pub mod auth;
mod backup_retention;
pub mod build_graph;
pub mod catalog;
pub mod checkoff_progress;
mod dir_vfs;
pub mod domain_events;
pub mod features;
pub mod jobs;
pub mod kit_catalog;
pub mod lease;
pub mod manifest_options;
pub mod manifest_text;
pub mod native_secrets;
pub mod notifications;
pub mod order_authority;
pub mod ownership_marker;
pub mod path_hints;
pub mod pending_actions;
pub mod plan_publication;
pub mod plates;
pub mod source_notes;
pub use pp_domain::printer_display_state;
pub use pp_domain::slicer_grams;
mod error_macros;
pub mod print_activity;
pub mod print_grams;
pub mod printer_hosts;
pub mod printer_setup;
pub mod profiles;
mod read;
pub mod read_model;
pub mod reference_sharing;
pub mod required_units;
pub mod restore;
mod storage_control;
use storage_control::execute as control;
mod schema;
pub mod secret_store;
pub mod send_queue;
pub mod source_files;
mod source_paths;
pub mod source_scan;
pub mod source_sync;
pub mod spoolman_deductions;
pub mod sqlite_uri;
pub mod tls_pins;
pub mod uploads;
pub mod versions;
pub mod working_drafts;
mod write;
mod writer_admission;
pub use writer_admission::WriterFailure;

pub use build_graph::stack_preset::{
    AppliedPresetDecision, ApplyStackPresetOutcome, ApplyStackPresetRequest, BaseGitRef,
    StackPresetError, resolve_stack_preset_id, stack_preset_base_ref,
};

use restore::recover as recover_restore;

use anyhow::{Context, Result, anyhow, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
pub use schema::{InsufficientSpace, SchemaReady};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use writer_admission::AdmissionError;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum SettingSnapshot {
    Missing,
    Stored { value: String },
}
#[derive(Clone, Debug)]
pub struct Setting {
    pub tenant: String,
    pub key: String,
    pub value: String,
}
#[derive(Clone, Debug)]
pub enum SettingCommand {
    Set(Setting),
    CompareAndSet {
        setting: Setting,
        expected: SettingSnapshot,
    },
}
#[derive(Clone, Copy)]
pub struct Limits {
    pub queued_writes: usize,
    pub readers: usize,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            queued_writes: 32,
            readers: 4,
        }
    }
}
pub type WriteReply = mpsc::Receiver<Result<bool>>;
const READER_DRAIN: Duration = Duration::from_secs(5);
enum Work {
    Setting(SettingCommand),
    Backup(PathBuf),
    Archive(Box<archive::Job>),
    TlsPin(tls_pins::Command),
}
/// One queued `Shared::write`. It opens its own transaction and sends its
/// own typed reply, so a storage family needs no envelope of its own.
type WriteJob = Box<dyn FnOnce(&mut Connection, writer_admission::Deadline) + Send>;
impl From<WriteJob> for Envelope {
    fn from(job: WriteJob) -> Self {
        Self::Write(job)
    }
}
enum WriterControl {
    PageCount,
    AdmitDiskQuota(u32),
}
enum Envelope {
    WorkingDraft {
        command: working_drafts::Command,
        reply: mpsc::Sender<Result<working_drafts::Outcome>>,
    },
    WorkingDraftWrite {
        command: working_drafts::Write,
    },
    BuildGraph {
        command: build_graph::Command,
        reply: build_graph::Reply,
    },
    NativeSecrets {
        command: native_secrets::Command,
        reply: native_secrets::Reply,
    },
    Features {
        command: features::Command,
        reply: mpsc::Sender<Result<features::Reply>>,
    },
    Filaments(filaments::Message),
    AppSettings {
        command: app_settings::Command,
        reply: app_settings::Reply,
    },
    Publication {
        command: plan_publication::Command,
        reply: mpsc::Sender<Result<plan_publication::Outcome>>,
    },
    RequiredUnits {
        command: required_units::Command,
        reply: mpsc::Sender<Result<required_units::Outcome>>,
    },
    Uploads {
        command: uploads::Command,
        reply: mpsc::Sender<Result<uploads::UploadsOutcome>>,
    },
    Checkoff {
        command: checkoff_progress::Command,
        reply: mpsc::Sender<Result<checkoff_progress::Response>>,
    },
    Plates {
        command: plates::Command,
        reply: mpsc::Sender<Result<plates::Response>>,
    },
    Workflow {
        command: read_model::build_workflow::Command,
        reply: mpsc::Sender<Result<read_model::build_workflow::Read>>,
    },
    SendQueue {
        command: send_queue::writes::Command,
        reply: mpsc::Sender<Result<send_queue::writes::Reply>>,
    },
    PrintGrams {
        command: print_grams::Command,
        reply: mpsc::Sender<Result<Option<print_grams::Measurement>>>,
    },
    Farm {
        command: read_model::farm::Command,
        reply: mpsc::Sender<Result<read_model::farm::Farm>>,
    },
    History {
        command: read_model::history::Command,
        reply: mpsc::Sender<Result<read_model::history::Outcome>>,
    },
    DomainEvents {
        command: domain_events::Command,
        reply: mpsc::Sender<Result<domain_events::Read>>,
    },
    Planning {
        command: read_model::planning::Command,
        reply: mpsc::Sender<Result<read_model::planning::Facts>>,
    },
    Read {
        command: read_model::Command,
        reply: mpsc::Sender<Result<read_model::Batch>>,
    },
    Catalog {
        command: catalog::Command,
        reply: mpsc::Sender<Result<catalog::Reply>>,
    },
    CatalogRequest {
        command: catalog::Command,
        reply: mpsc::Sender<Result<catalog::Outcome>>,
    },
    Jobs {
        command: jobs::Command,
        reply: mpsc::Sender<Result<jobs::Outcome>>,
    },
    Setting {
        work: Work,
        reply: mpsc::Sender<Result<bool>>,
    },
    Write(WriteJob),
    Auth {
        command: auth::Command,
        policy: auth::AuthPolicy,
        reply: mpsc::Sender<Result<auth::Reply>>,
    },
    Control(storage_control::Command),
}
fn stop_poisoned_queue(
    error: std::sync::PoisonError<std::sync::MutexGuard<'_, Queue>>,
) -> std::sync::MutexGuard<'_, Queue> {
    let mut queue = error.into_inner();
    queue.closed = true;
    queue.pending.clear();
    for work in queue.auth_ready.drain(..) {
        auth::rebuild::finish_stopped(work);
    }
    queue
}

struct Queue {
    auth_ready: VecDeque<auth::rebuild::WriterWork>,
    next: QueueClass,
    closed: bool,
    restoring: bool,
    pending: VecDeque<Envelope>,
}
struct Shared {
    queue: Mutex<Queue>,
    changed: Condvar,
    capacity: usize,
    job_admission: Mutex<Option<Arc<jobs::WorkerAdmission>>>,
    orphaned_source_leases: Mutex<Vec<u64>>,
    job_subscriptions: jobs::JobSubscriptions,
    import_epoch: std::sync::atomic::AtomicU64,
    import_quota: Mutex<Option<u64>>,
    domain_events: domain_events::Feed,
    /// Print-file snapshots and the restore activity, one per open database.
    restoration: restore::activation::Context,
    /// Called on the writer thread after a verify burst commits. It must not
    /// use storage: the writer is still in this turn.
    deduction_wake: DeductionWake,
    notification_wake: DeductionWake,
    secret_store: Arc<secret_store::SecretStore>,
}
type DeductionWake = Mutex<Option<Arc<dyn Fn() + Send + Sync>>>;
#[derive(Clone)]
pub struct SettingsClient {
    shared: Arc<Shared>,
    readers: Arc<ReaderPool>,
}
struct WriterState {
    catalog: catalog::State,
    tokens: Box<dyn plan_publication::RequiredUnitTokenAllocator>,
}
impl WriterState {
    fn new(directory: &Path, secret_store: Arc<secret_store::SecretStore>) -> Self {
        Self {
            catalog: catalog::State::with_secret_store(directory.to_owned(), secret_store),
            tokens: plan_publication::random_tokens(),
        }
    }
}

struct ReaderState {
    closed: bool,
    idle: Vec<Connection>,
    active: usize,
}
struct ReaderPool {
    state: Mutex<ReaderState>,
    changed: Condvar,
}
pub struct ReaderCheckout {
    connection: Option<Connection>,
    pool: Arc<ReaderPool>,
}
/// Why no reader was checked out. Converting it into `anyhow::Error` gives
/// the messages `reader` has always reported.
enum ReaderFailure {
    Stopped,
    /// Every reader stayed checked out for the caller's whole wait.
    Full,
    Poisoned,
    /// The connection could not be made read-only.
    Unusable(anyhow::Error),
}
impl From<ReaderFailure> for anyhow::Error {
    fn from(failure: ReaderFailure) -> Self {
        match failure {
            ReaderFailure::Stopped => anyhow!("Storage stopped"),
            ReaderFailure::Full => anyhow!("Reader pool full"),
            ReaderFailure::Poisoned => anyhow!("Reader pool poisoned"),
            ReaderFailure::Unusable(error) => error,
        }
    }
}
/// The settings documents whose typed shape `printer_setup` owns. Only its
/// writes change them: [`SettingsClient::submit`] refuses both keys, so a
/// generic write cannot store a document the typed shape then refuses.
pub(crate) const PRINTER_SETUP_SETTINGS: [&str; 2] = [INTEGRATIONS_SETTING, FLEET_SETTING];
pub(crate) const INTEGRATIONS_SETTING: &str = "integrations";
pub(crate) const FLEET_SETTING: &str = "printer.fleet";
/// Settings owned by [`notifications::NotificationsClient`].
pub(crate) const NOTIFICATION_SETTINGS: [&str; 2] = [
    "notifications.enabled",
    "notifications.allow_private_targets",
];

pub struct WriterOwner {
    client: SettingsClient,
    join: Option<JoinHandle<()>>,
    lease: Option<lease::StorageLease>,
    restore: Arc<restore::Activity>,
    /// How long shutdown waits, in total, for reader checkouts and restore
    /// work after it closes admission.
    drain: Duration,
}

fn snapshot(connection: &Connection, tenant: &str, key: &str) -> Result<SettingSnapshot> {
    let value: Option<String> = connection
        .query_row(
            "SELECT value FROM app_settings WHERE tenant_id=?1 AND key=?2",
            params![tenant, key],
            |r| r.get(0),
        )
        .optional()?;
    Ok(match value {
        None => SettingSnapshot::Missing,
        Some(value) => SettingSnapshot::Stored { value },
    })
}
fn writer_control(connection: &Connection, control: WriterControl) -> Result<u32> {
    match control {
        WriterControl::PageCount => {
            let pages: i64 = connection.query_row("PRAGMA page_count", [], |row| row.get(0))?;
            u32::try_from(pages).map_err(|_| anyhow!("Database page count exceeds u32"))
        }
        WriterControl::AdmitDiskQuota(max_pages) => {
            // SQLite clamps max_page_count: a value below the current page
            // count becomes that count, and a value above 0xfffffffe becomes
            // 0xfffffffe. Reject both before the PRAGMA so a refusal leaves
            // the previous limit unchanged.
            const SQLITE_MAX_PAGE_COUNT: u32 = 0xffff_fffe;
            ensure!(max_pages > 0, "Disk quota must be positive");
            ensure!(
                max_pages <= SQLITE_MAX_PAGE_COUNT,
                "Disk quota {max_pages} exceeds the SQLite page limit"
            );
            let pages: i64 = connection.query_row("PRAGMA page_count", [], |row| row.get(0))?;
            ensure!(
                i64::from(max_pages) >= pages,
                "Disk quota {max_pages} is below the current database size"
            );
            connection.pragma_update(None, "max_page_count", i64::from(max_pages))?;
            let applied: i64 =
                connection.query_row("PRAGMA max_page_count", [], |row| row.get(0))?;
            ensure!(
                applied == i64::from(max_pages),
                "Disk quota {max_pages} is below the current database size"
            );
            Ok(max_pages)
        }
    }
}
fn execute(
    connection: &mut Connection,
    work: Work,
    admission: writer_admission::Deadline,
) -> Result<bool> {
    let command = match work {
        Work::Setting(command) => command,
        Work::Backup(path) => {
            schema::backup(connection, &path, false)?;
            return Ok(true);
        }
        Work::Archive(job) => {
            // Holding the write lock freezes every SQLite writer, in this
            // process or another, until the last root entry is written.
            let tx = writer_admission::begin_immediate(connection, admission)?;
            archive::write(&tx, &job)?;
            tx.rollback()?;
            return Ok(true);
        }
        Work::TlsPin(command) => {
            let tx = writer_admission::begin_immediate(connection, admission)?;
            let changed = tls_pins::execute(&tx, command)?;
            tx.commit()?;
            return Ok(changed);
        }
    };
    #[cfg(test)]
    tests::observe_setting(|attempts| attempts.executions += 1);
    let tx = writer_admission::begin_immediate(connection, admission)?;
    let setting = match command {
        SettingCommand::Set(setting) => setting,
        SettingCommand::CompareAndSet { setting, expected } => {
            if snapshot(&tx, &setting.tenant, &setting.key)? != expected {
                #[cfg(test)]
                tests::observe_setting(|attempts| attempts.commits += 1);
                tx.commit()?;
                return Ok(false);
            }
            setting
        }
    };
    #[cfg(test)]
    tests::observe_setting(|attempts| attempts.inserts += 1);
    tx.execute("INSERT INTO app_settings(tenant_id,key,value) VALUES(?1,?2,?3) ON CONFLICT(tenant_id,key) DO UPDATE SET value=excluded.value",params![setting.tenant,setting.key,setting.value])?;
    #[cfg(test)]
    tests::observe_setting(|attempts| attempts.commits += 1);
    tx.commit()?;
    Ok(true)
}
impl Shared {
    /// Registers the callback a committed verify burst runs. One worker.
    pub(crate) fn set_deduction_wake(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        *self
            .deduction_wake
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(wake);
    }

    /// Runs the registered callback. A committed verify burst calls it on the
    /// writer thread. Reconcile calls it after its write commits, from the
    /// caller's thread. The callback must not use storage.
    pub(crate) fn notify_deduction_wake(&self) {
        let wake = self
            .deduction_wake
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(wake) = wake {
            wake();
        }
    }

    pub(crate) fn set_notification_wake(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        *self
            .notification_wake
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(wake);
    }

    pub(crate) fn notify_notification_wake(&self) {
        let wake = self
            .notification_wake
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(wake) = wake {
            wake();
        }
    }

    /// Waits up to `wait` for room in the writer queue, then queues `envelope`.
    fn admit(
        &self,
        envelope: Envelope,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<(), AdmissionError> {
        let deadline = Instant::now() + wait;
        let mut queue = self.queue.lock().map_err(|_| AdmissionError::Poisoned)?;
        loop {
            if queue.closed || queue.restoring {
                return Err(AdmissionError::Stopped);
            }
            if cancelled.load(Ordering::Acquire) {
                return Err(AdmissionError::Cancelled);
            }
            if queue.pending.len() < self.capacity {
                queue.pending.push_back(envelope);
                self.changed.notify_all();
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(AdmissionError::QueueFull);
            }
            queue = self
                .changed
                .wait_timeout(queue, Duration::from_millis(5))
                .map_err(|_| AdmissionError::Poisoned)?
                .0;
        }
    }
}
impl SettingsClient {
    pub(crate) fn secret_store(&self) -> &secret_store::SecretStore {
        &self.shared.secret_store
    }

    pub(crate) fn shared_secret_store(&self) -> Arc<secret_store::SecretStore> {
        Arc::clone(&self.shared.secret_store)
    }

    pub(crate) fn enqueue_auth(&self, work: auth::rebuild::WriterWork) {
        let mut queue = self.shared.queue.lock().unwrap_or_else(stop_poisoned_queue);
        if queue.closed || queue.restoring {
            self.shared.changed.notify_all();
            drop(queue);
            auth::rebuild::finish_stopped(work);
            return;
        }
        queue.auth_ready.push_back(work);
        self.shared.changed.notify_all();
    }

    fn enqueue(&self, work: Work, cancelled: &AtomicBool, wait: Duration) -> Result<WriteReply> {
        let (reply, receiver) = mpsc::channel();
        self.shared
            .admit(Envelope::Setting { work, reply }, cancelled, wait)?;
        Ok(receiver)
    }
    pub fn submit(
        &self,
        command: SettingCommand,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<WriteReply> {
        let (SettingCommand::Set(setting) | SettingCommand::CompareAndSet { setting, .. }) =
            &command;
        ensure!(
            !auth::OWNED_SETTINGS.contains(&setting.key.as_str()),
            "Setting {} is owned by auth and changes only through auth requests",
            setting.key
        );
        ensure!(
            !PRINTER_SETUP_SETTINGS.contains(&setting.key.as_str()),
            "Setting {} is owned by printer setup and changes only through printer setup requests",
            setting.key
        );
        ensure!(
            !NOTIFICATION_SETTINGS.contains(&setting.key.as_str()),
            "Setting {} is owned by notifications and changes only through notifications requests",
            setting.key
        );
        self.enqueue(Work::Setting(command), cancelled, wait)
    }
    /// The print-file snapshot store the files/content route captures into
    /// and the assignment route redeems from.
    pub fn print_file_snapshots(&self) -> Arc<checkoff_progress::print_file::SnapshotStore> {
        Arc::clone(&self.shared.restoration.snapshots)
    }
    pub fn reader(&self, wait: Duration) -> Result<ReaderCheckout> {
        Ok(self.checkout(wait)?)
    }
    /// [`SettingsClient::reader`] with the refusal typed.
    fn checkout(&self, wait: Duration) -> Result<ReaderCheckout, ReaderFailure> {
        let deadline = Instant::now() + wait;
        let poisoned = |_| ReaderFailure::Poisoned;
        let mut state = self.readers.state.lock().map_err(poisoned)?;
        loop {
            if state.closed {
                return Err(ReaderFailure::Stopped);
            }
            if let Some(connection) = state.idle.pop() {
                if let Err(error) = schema::configure(&connection, true) {
                    state.idle.push(connection);
                    return Err(ReaderFailure::Unusable(error));
                }
                state.active += 1;
                return Ok(ReaderCheckout {
                    connection: Some(connection),
                    pool: self.readers.clone(),
                });
            }
            if Instant::now() >= deadline {
                return Err(ReaderFailure::Full);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            let waited = self.readers.changed.wait_timeout(state, left);
            state = waited.map_err(|_| ReaderFailure::Poisoned)?.0;
        }
    }
}
impl ReaderCheckout {
    pub(crate) fn connection(&self) -> &Connection {
        self.connection.as_ref().expect("checked out connection")
    }
    pub fn snapshot(&self, tenant: &str, key: &str) -> Result<SettingSnapshot> {
        snapshot(self.connection(), tenant, key)
    }
    pub fn get_setting(
        &self,
        tenant: &str,
        key: &str,
        default: Option<&str>,
    ) -> Result<Option<String>> {
        Ok(match self.snapshot(tenant, key)? {
            SettingSnapshot::Stored { value } if !value.is_empty() => Some(value),
            _ => default.map(str::to_owned),
        })
    }
}
impl Drop for ReaderCheckout {
    fn drop(&mut self) {
        let connection = self.connection.take().expect("checked out connection");
        let mut state = self.pool.state.lock().expect("Reader pool poisoned");
        if state.closed {
            drop(connection);
        } else {
            state.idle.push(connection);
        }
        state.active -= 1;
        self.pool.changed.notify_all();
    }
}
impl WriterOwner {
    /// The owned data directory's `repos` directory, where accepted Source
    /// snapshots live.
    pub(crate) fn repos_dir(&self) -> Result<PathBuf> {
        Ok(self
            .lease
            .as_ref()
            .ok_or_else(|| anyhow!("Storage owner is closed"))?
            .data_dir()
            .join("repos"))
    }

    /// Applies the ownership marker decision
    /// ([`ownership_marker`]) before any schema write.
    pub fn open(directory: &Path, limits: Limits) -> Result<(Self, SchemaReady)> {
        Self::open_with_effect_policy(
            directory,
            limits,
            jobs::EffectAdmissionPolicy::Legacy,
            ownership_marker::WriterGate::for_build(),
        )
    }

    /// [`WriterOwner::open`] with an explicit gate, for tests of the marker
    /// decision. Absent from release builds.
    #[cfg(any(test, feature = "test-unmarked-writer"))]
    pub fn open_with_gate(
        directory: &Path,
        limits: Limits,
        gate: ownership_marker::WriterGate,
    ) -> Result<(Self, SchemaReady)> {
        Self::open_with_effect_policy(directory, limits, jobs::EffectAdmissionPolicy::Legacy, gate)
    }

    /// Enforces feature choices for new Spoolman deductions on every worker.
    /// Call this constructor again on reopen to retain admission enforcement.
    pub fn open_with_job_feature_admission(
        directory: &Path,
        limits: Limits,
    ) -> Result<(Self, SchemaReady)> {
        Self::open_with_effect_policy(
            directory,
            limits,
            jobs::EffectAdmissionPolicy::EnforceFeatures,
            ownership_marker::WriterGate::for_build(),
        )
    }

    fn open_with_effect_policy(
        directory: &Path,
        limits: Limits,
        effect_policy: jobs::EffectAdmissionPolicy,
        gate: ownership_marker::WriterGate,
    ) -> Result<(Self, SchemaReady)> {
        let now = time::OffsetDateTime::now_utc();
        let timestamp = format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
            now.year(),
            u8::from(now.month()),
            now.day(),
            now.hour(),
            now.minute(),
            now.second(),
            now.millisecond()
        );
        Self::open_at_with_effect_policy(directory, limits, &timestamp, effect_policy, gate)
    }

    pub fn open_at(
        directory: &Path,
        limits: Limits,
        seed_timestamp: &str,
    ) -> Result<(Self, SchemaReady)> {
        Self::open_at_with_effect_policy(
            directory,
            limits,
            seed_timestamp,
            jobs::EffectAdmissionPolicy::Legacy,
            ownership_marker::WriterGate::for_build(),
        )
    }

    fn open_at_with_effect_policy(
        directory: &Path,
        limits: Limits,
        seed_timestamp: &str,
        effect_policy: jobs::EffectAdmissionPolicy,
        gate: ownership_marker::WriterGate,
    ) -> Result<(Self, SchemaReady)> {
        ensure!(
            limits.queued_writes > 0 && limits.readers > 0,
            "Storage limits must be positive"
        );
        let locked = lease::admit_directory(directory)?.lock()?;
        if let Err(error) = ownership_marker::admit_writer(&locked, gate) {
            locked.abandon();
            return Err(error);
        }
        if let Err(error) = locked.preflight() {
            locked.abandon();
            return Err(error);
        }
        let lease = lease::StorageLease::acquire_locked(locked)?;
        let path = lease.data_dir().join("print-partner.db");
        let version = match lease.preflight() {
            Ok(version) => version,
            Err(error) => {
                lease.abandon();
                return Err(error);
            }
        };
        // Admit the live schema before recovery can remove or replay copies.
        let version = match recover_restore(lease.data_dir()).and_then(|replayed| {
            if replayed {
                lease.preflight()
            } else {
                Ok(version)
            }
        }) {
            Ok(version) => version,
            Err(error) => {
                lease.abandon();
                return Err(error);
            }
        };
        // Preserve one literal per line so the covers suppression applies only to that literal.
        #[rustfmt::skip]
        let directories = [
            "repos",
            "sources",
            "exports",
            // ast-grep-ignore: no-writer-family-literal -- Creates the empty directory, not thumbnail files; Node renders accepted thumbnails.
            "thumbs",
            // ast-grep-ignore: no-writer-family-literal -- Creates the empty directory, not cover files; see GRE-675.
            "covers",
        ];
        for name in directories {
            pp_os::create_private_dir_all(&lease.data_dir().join(name))
                .with_context(|| format!("WriterOwner::open: create storage directory {name}"))?;
        }
        let (mut connection, ready) = schema::initialize(&path, version, seed_timestamp)?;
        filaments::cleanup_temporary_files(lease.data_dir());
        jobs::recover(&mut connection)?;
        {
            jobs::kit_bundle::recover(&connection, lease.data_dir())?;
            send_queue::recover(&mut connection)?;
            source_paths::recover(&mut connection, lease.data_dir())?;
        }
        let event_feed = domain_events::Feed::open(&connection)?;
        let mut idle = Vec::new();
        for _ in 0..limits.readers {
            let reader = Connection::open_with_flags(
                &path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            schema::configure(&reader, true)?;
            idle.push(reader);
        }
        let readers = Arc::new(ReaderPool {
            state: Mutex::new(ReaderState {
                closed: false,
                idle,
                active: 0,
            }),
            changed: Condvar::new(),
        });
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue {
                auth_ready: VecDeque::new(),
                next: QueueClass::Normal,
                closed: false,
                restoring: false,
                pending: VecDeque::new(),
            }),
            changed: Condvar::new(),
            capacity: limits.queued_writes,
            domain_events: event_feed,
            restoration: restore::activation::Context {
                activity: Arc::default(),
                snapshots: Arc::default(),
                readers: readers.clone(),
                directory: lease.data_dir().to_owned(),
                seed: seed_timestamp.to_owned(),
            },
            deduction_wake: Default::default(),
            notification_wake: Default::default(),
            job_admission: Mutex::new(None),
            orphaned_source_leases: Mutex::new(Vec::new()),
            job_subscriptions: jobs::JobSubscriptions::new(),
            import_epoch: std::sync::atomic::AtomicU64::new(0),
            import_quota: Mutex::new(None),
            secret_store: Arc::new(secret_store::SecretStore::open(lease.data_dir())),
        });
        let worker = shared.clone();
        let mut state = WriterState::new(lease.data_dir(), Arc::clone(&shared.secret_store));
        let join = thread::spawn(move || {
            loop {
                let scheduled = {
                    let mut queue = worker.queue.lock().unwrap_or_else(stop_poisoned_queue);
                    loop {
                        if let Some(scheduled) = schedule(&mut queue, Instant::now()) {
                            worker.changed.notify_all();
                            break Some((scheduled, writer_admission::Deadline::at_dequeue()));
                        }
                        if queue.closed && queue.pending.is_empty() && queue.auth_ready.is_empty() {
                            break None;
                        }
                        if let Some(retry) = queue
                            .auth_ready
                            .iter()
                            .filter_map(|work| work.retry_at())
                            .min()
                        {
                            let wait = retry.saturating_duration_since(Instant::now());
                            queue = worker
                                .changed
                                .wait_timeout(queue, wait)
                                .map(|(queue, _)| queue)
                                .unwrap_or_else(|error| {
                                    stop_poisoned_queue(std::sync::PoisonError::new(
                                        error.into_inner().0,
                                    ))
                                });
                        } else {
                            queue = worker
                                .changed
                                .wait(queue)
                                .unwrap_or_else(stop_poisoned_queue);
                        }
                    }
                };
                let Some((scheduled, admission)) = scheduled else {
                    break;
                };
                let envelope = match scheduled {
                    Scheduled::Normal(envelope) => envelope,
                    Scheduled::Auth(work) => {
                        if let Some(retry) =
                            auth::rebuild::advance(&mut connection, work, admission)
                        {
                            let mut queue = worker.queue.lock().unwrap_or_else(stop_poisoned_queue);
                            queue.auth_ready.push_back(retry);
                            worker.changed.notify_all();
                        }
                        worker.domain_events.after_write(&connection, true);
                        continue;
                    }
                };
                state.catalog.reap(std::mem::take(
                    &mut *worker
                        .orphaned_source_leases
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                ));
                let authority_changed = matches!(envelope, Envelope::Auth { .. });
                match envelope {
                    Envelope::NativeSecrets { command, reply } => {
                        let _ = reply.send(native_secrets::execute(
                            &mut connection,
                            &worker,
                            command,
                            admission,
                        ));
                    }
                    Envelope::Features { command, reply } => {
                        let _ = reply.send(features::execute(&mut connection, command, admission));
                    }
                    Envelope::Filaments(message) => filaments::dispatch(
                        &mut connection,
                        &worker.secret_store,
                        message,
                        admission,
                    ),
                    Envelope::AppSettings { command, reply } => {
                        reply.send(app_settings::execute(
                            &mut connection,
                            &worker.secret_store,
                            command,
                            admission,
                        ));
                    }
                    Envelope::BuildGraph { command, reply } => {
                        reply.send(build_graph::execute(&mut connection, command, admission));
                    }
                    Envelope::Publication { command, reply } => {
                        let _ = reply.send(plan_publication::execute(
                            &mut connection,
                            command,
                            state.tokens.as_mut(),
                            admission,
                        ));
                    }
                    Envelope::RequiredUnits { command, reply } => {
                        let _ = reply.send(required_units::execute(
                            &mut connection,
                            command,
                            admission,
                        ));
                    }
                    Envelope::Uploads { command, reply } => {
                        let _ = reply.send(uploads::run(
                            &mut connection,
                            &state.catalog,
                            command,
                            admission,
                            &worker,
                        ));
                    }
                    Envelope::Checkoff { command, reply } => {
                        let (batch, single) =
                            (command.is_verify_batch(), command.is_single_verify());
                        let response = checkoff_progress::execute(
                            &mut connection,
                            command,
                            admission,
                            &worker.secret_store,
                        );
                        let committed = response
                            .as_ref()
                            .is_ok_and(|response| response.status == 200);
                        // Wake before the reply. The callback must not use
                        // storage. A caller that waits for this reply has
                        // already seen the wake.
                        if committed && (batch || single) {
                            worker.notify_deduction_wake();
                        }
                        if committed && single {
                            worker.notify_notification_wake();
                        }
                        let _ = reply.send(response);
                    }
                    Envelope::Plates { command, reply } => {
                        let _ = reply.send(plates::execute(&mut connection, command, admission));
                    }
                    Envelope::WorkingDraft { command, reply } => {
                        let _ = reply.send(working_drafts::execute(&mut connection, command));
                    }
                    Envelope::WorkingDraftWrite { command } => {
                        working_drafts::write(
                            &mut connection,
                            command,
                            admission,
                            state.tokens.as_mut(),
                        );
                    }
                    Envelope::Workflow { command, reply } => {
                        let _ = reply.send(read_model::build_workflow::execute(
                            &mut connection,
                            &worker.secret_store,
                            command,
                        ));
                    }
                    Envelope::Farm { command, reply } => {
                        let _ = reply.send(read_model::farm::execute(&mut connection, command));
                    }
                    Envelope::SendQueue { command, reply } => {
                        let _ = reply.send(send_queue::writes::execute(
                            &mut connection,
                            command,
                            admission,
                            &worker.job_subscriptions,
                        ));
                    }
                    Envelope::PrintGrams { command, reply } => {
                        let _ =
                            reply.send(print_grams::execute(&mut connection, command, admission));
                    }
                    Envelope::History { command, reply } => {
                        let _ = reply.send(read_model::history::execute(&mut connection, command));
                    }
                    Envelope::DomainEvents { command, reply } => {
                        let _ = reply.send(domain_events::execute(
                            &mut connection,
                            &worker.domain_events,
                            command,
                        ));
                    }
                    Envelope::Planning { command, reply } => {
                        let _ = reply.send(read_model::planning::execute(&mut connection, command));
                    }
                    Envelope::Read { command, reply } => {
                        let _ = reply.send(read_model::execute(
                            &mut connection,
                            &worker.secret_store,
                            command,
                        ));
                    }
                    Envelope::Catalog { command, reply } => {
                        let _ = reply.send(catalog::execute(
                            &mut connection,
                            &mut state.catalog,
                            command,
                            admission,
                        ));
                    }
                    Envelope::CatalogRequest { command, reply } => {
                        let result = catalog::execute(
                            &mut connection,
                            &mut state.catalog,
                            command,
                            admission,
                        )
                        .and_then(|r| match r {
                            catalog::Reply::Outcome(o) => Ok(o),
                            _ => Err(anyhow!("Unexpected catalog reply")),
                        });
                        let _ = reply.send(result);
                    }
                    Envelope::Jobs { command, reply } => {
                        // A cancel can settle an import's reservation.
                        let cancels = matches!(
                            &command,
                            jobs::Command::User {
                                operation: jobs::UserOperation::Cancel { .. },
                                ..
                            }
                        );
                        let result = jobs::execute(
                            &mut connection,
                            command,
                            effect_policy,
                            admission,
                            &worker.job_subscriptions,
                            &mut state.catalog,
                        );
                        if cancels && result.is_ok() {
                            worker.import_epoch.fetch_add(1, Ordering::AcqRel);
                        }
                        let _ = reply.send(result);
                    }
                    Envelope::Setting { work, reply } => {
                        let _ = reply.send(execute(&mut connection, work, admission));
                    }
                    Envelope::Write(job) => job(&mut connection, admission),
                    Envelope::Auth {
                        command,
                        policy,
                        reply,
                    } => {
                        let result = jobs::authority_change(
                            &mut connection,
                            &worker.job_subscriptions,
                            |connection| auth::execute(connection, command, policy, admission),
                        );
                        let _ = reply.send(result);
                    }
                    Envelope::Control(command) => {
                        control(&mut connection, &worker, &mut state, command)
                    }
                }
                worker
                    .domain_events
                    .after_write(&connection, authority_changed);
            }
            drop(connection);
            worker.domain_events.wake();
        });
        Ok((
            Self {
                restore: shared.restoration.activity.clone(),
                client: SettingsClient { shared, readers },
                join: Some(join),
                lease: Some(lease),
                drain: READER_DRAIN,
            },
            ready,
        ))
    }
    pub fn client(&self) -> SettingsClient {
        self.client.clone()
    }

    pub fn secret_store(&self) -> Arc<secret_store::SecretStore> {
        self.client.shared.secret_store.clone()
    }

    /// Migrates legacy plaintext `github_pat` and `discord_notify_webhook_url`
    /// rows out of SQLite `app_settings` into [`secret_store::SecretStore`].
    pub fn migrate_stored_secrets(&self) -> Result<secret_store::SecretMigrationReport> {
        let secret_store = self.client.shared.secret_store.clone();
        let (reply, receiver) = mpsc::channel();
        let job: WriteJob = Box::new(move |connection, admission| {
            let _ = reply.send(secret_store::migrate_from_sqlite(
                connection,
                &secret_store,
                admission,
            ));
        });
        self.client.shared.admit(
            Envelope::Write(job),
            &AtomicBool::new(false),
            Duration::from_secs(5),
        )?;
        receiver
            .recv()
            .map_err(|_| anyhow!("Writer stopped without secret migration result"))?
    }

    pub fn database_pages(&self) -> Result<u32> {
        self.writer_control(WriterControl::PageCount)
    }

    pub fn admit_disk_quota(&self, max_pages: u32) -> Result<u32> {
        self.writer_control(WriterControl::AdmitDiskQuota(max_pages))
    }

    fn writer_control(&self, control: WriterControl) -> Result<u32> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let receiver = {
            let mut queue = self
                .client
                .shared
                .queue
                .lock()
                .map_err(|_| anyhow!("Writer admission poisoned"))?;
            loop {
                ensure!(!queue.closed && !queue.restoring, "Storage stopped");
                if queue.pending.len() < self.client.shared.capacity {
                    let (reply, receiver) = mpsc::channel();
                    queue
                        .pending
                        .push_back(storage_control::queued(control, reply));
                    self.client.shared.changed.notify_all();
                    break receiver;
                }
                ensure!(Instant::now() < deadline, "Writer queue full");
                queue = self
                    .client
                    .shared
                    .changed
                    .wait_timeout(queue, Duration::from_millis(5))
                    .map_err(|_| anyhow!("Writer admission poisoned"))?
                    .0;
            }
        };
        receiver
            .recv()
            .map_err(|_| anyhow!("Writer stopped without disk quota result"))?
    }
    fn checked_destination(&self, destination: &Path) -> Result<(PathBuf, PathBuf)> {
        let lease = self
            .lease
            .as_ref()
            .ok_or_else(|| anyhow!("Storage stopped"))?;
        let parent = destination
            .parent()
            .ok_or_else(|| anyhow!("Backup parent missing"))?
            .canonicalize()?;
        let name = destination
            .file_name()
            .ok_or_else(|| anyhow!("Backup file name missing"))?;
        let managed_runtime = match lease.runtime_dir().canonicalize() {
            Ok(runtime) => parent.starts_with(runtime),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(error.into()),
        };
        ensure!(
            !parent.starts_with(lease.data_dir()) && !managed_runtime,
            "Backup destination is inside managed storage"
        );
        let destination = parent.join(name);
        ensure!(
            destination
                .symlink_metadata()
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound),
            "Backup destination must be a new file"
        );
        Ok((destination, lease.data_dir().to_owned()))
    }
    fn run_backup(&self, work: Work) -> Result<()> {
        let reply = self
            .client
            .enqueue(work, &AtomicBool::new(false), Duration::from_secs(5))?;
        reply
            .recv()
            .map_err(|_| anyhow!("Writer stopped without backup result"))??;
        Ok(())
    }
    pub fn backup(&self, destination: &Path) -> Result<()> {
        let (destination, _) = self.checked_destination(destination)?;
        self.run_backup(Work::Backup(destination))
    }
    /// Writes a validated app backup archive (Node's format 2) outside
    /// managed storage. The database snapshot and every included root are
    /// read while the writer holds the SQLite write lock.
    pub fn create_archive(
        &self,
        destination: &Path,
        request: archive::Request,
    ) -> Result<archive::Metadata> {
        let (destination, data_dir) = self.checked_destination(destination)?;
        let metadata = archive::Metadata::new(&request.app_version, request.scope);
        self.run_backup(Work::Archive(Box::new(archive::Job {
            destination,
            data_dir,
            metadata: metadata.clone(),
            request,
            free_space: archive::free_space,
        })))?;
        Ok(metadata)
    }
    fn close(&mut self) -> Result<()> {
        if self.join.is_none() && self.lease.is_none() {
            return Ok(());
        }
        self.client.shared.job_subscriptions.stop_owner();
        // Close restore, writer and reader admission before waiting on any
        // of them, then wait for all of them against one deadline. Restore
        // work runs in `.pp-restore`, which the next owner clears.
        self.restore.refuse_new();
        {
            let mut queue = self
                .client
                .shared
                .queue
                .lock()
                .map_err(|_| anyhow!("Writer admission poisoned"))?;
            queue.closed = true;
            self.client.shared.changed.notify_all();
        }
        {
            let mut readers = self
                .client
                .readers
                .state
                .lock()
                .map_err(|_| anyhow!("Reader pool poisoned"))?;
            readers.closed = true;
            readers.idle.clear();
            self.client.readers.changed.notify_all();
        }
        let deadline = Instant::now() + self.drain;
        #[cfg(all(test, unix))]
        if let Some(lease) = &self.lease {
            restore::admission_closed(lease.data_dir(), deadline);
        }
        let remaining_readers = {
            let mut readers = self
                .client
                .readers
                .state
                .lock()
                .map_err(|_| anyhow!("Reader pool poisoned"))?;
            while readers.active > 0 && Instant::now() < deadline {
                readers = self
                    .client
                    .readers
                    .changed
                    .wait_timeout(readers, deadline.saturating_duration_since(Instant::now()))
                    .map_err(|_| anyhow!("Reader pool poisoned"))?
                    .0;
            }
            readers.active
        };
        let restore_active = self.restore.wait_until(deadline);
        if let Some(join) = self.join.take() {
            join.join().map_err(|_| anyhow!("Writer join failed"))?;
        }
        ensure!(
            remaining_readers == 0,
            "Reader checkouts still active after {}s: {remaining_readers}; ownership retained until process exit",
            self.drain.as_secs()
        );
        ensure!(
            restore_active == 0,
            "Restore work still active after {}s: {restore_active}; ownership retained until process exit",
            self.drain.as_secs()
        );
        if let Some(lease) = self.lease.take() {
            let released = lease.release();
            ensure!(
                released.marker_removed && released.runtime_removed && released.lock_released,
                "Storage cleanup failed; ownership retained until explicit retry or process exit"
            );
        }
        Ok(())
    }
    /// The directory lease this owner holds until shutdown, for a Rust-only
    /// runtime's desktop state files next to the database.
    pub fn lease(&self) -> Option<&lease::StorageLease> {
        self.lease.as_ref()
    }
    /// Shortens the shutdown drain so tests need no real 5 s waits.
    #[cfg(all(test, unix))]
    pub(crate) fn set_drain(&mut self, drain: Duration) {
        self.drain = drain;
    }
    pub fn shutdown(mut self) -> Result<()> {
        let result = self.close();
        if result.is_err()
            && let Some(lease) = self.lease.take()
        {
            lease.retain_until_process_exit();
        }
        result
    }
}
impl Drop for WriterOwner {
    fn drop(&mut self) {
        if self.close().is_err()
            && let Some(lease) = self.lease.take()
        {
            lease.retain_until_process_exit();
        }
    }
}

#[cfg(test)]
mod tests;
