#[cfg(feature = "desktop_rebuild")]
mod diagnostics;
#[cfg(feature = "desktop_rebuild")]
pub mod production;

use anyhow::{Context, Result};
use pp_gateway::LaunchTarget;
use serde::Serialize;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
mod backup;
mod desktop_settings;
mod drain;
mod logs;
#[cfg(feature = "desktop_rebuild")]
mod network;
mod origin;
pub mod perf_launch;
pub mod perf_seed;
mod preferences;
mod rebuild;
pub mod redact;
pub mod rust_release;
#[cfg(feature = "desktop_rebuild")]
mod rust_startup;
mod sharing;
mod state_file;

pub use backup::{BackupFailure, OfflineBackup};
pub use desktop_settings::{DesktopSetting, DesktopSettings};
pub use origin::OriginChange;
pub use preferences::{BrowserPreference, BrowserPreferences, PrinterPollInterval, Theme};
pub use sharing::{PlainHttpApproved, ShareFailure, ShareOnNetwork, Shared};

#[cfg(feature = "desktop_rebuild")]
pub mod layout;

#[cfg(feature = "desktop_rebuild")]
mod checkoff_reconcile;
#[cfg(feature = "desktop_rebuild")]
pub mod first_run;
#[cfg(feature = "desktop_rebuild")]
pub mod github;
#[cfg(feature = "desktop_rebuild")]
mod measured_grams;
#[cfg(feature = "desktop_rebuild")]
mod printer_host;
#[cfg(feature = "desktop_rebuild")]
pub mod printer_status;

#[cfg(feature = "desktop_rebuild")]
pub mod profile_interpreter;

#[cfg(feature = "desktop_rebuild")]
mod profile_sync;

#[cfg(feature = "desktop_rebuild")]
pub mod review_observations;

#[cfg(feature = "desktop_rebuild")]
pub mod rebuild_api;

#[cfg(feature = "desktop_rebuild")]
pub mod deduction_worker;

#[cfg(feature = "desktop_rebuild")]
pub mod send_worker;

#[cfg(feature = "desktop_rebuild")]
mod sync_worker;

#[cfg(feature = "desktop_rebuild")]
pub mod notifications;

#[cfg(feature = "desktop_rebuild")]
pub mod source_acquisition;

#[cfg(feature = "desktop_rebuild")]
pub mod source_uploads;

#[cfg(feature = "desktop_rebuild")]
pub mod spoolman;

#[cfg(feature = "desktop_rebuild")]
pub mod uploads;

#[cfg(test)]
mod origin_tests;

#[cfg(test)]
mod tests;

pub use rebuild::DesktopRebuild;

pub use drain::{ShutdownGate, TrackedShutdownWork};
pub use pp_gateway::MUTATION_DRAIN;

pub struct DesktopLaunch {
    pub data_dir: PathBuf,
    pub bundle: VerifiedBundle,
    pub assets: PathBuf,
}

static SPAWN_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Serializes child process creation across desktop browser/reveal helpers.
pub fn spawn_child(
    command: &mut tokio::process::Command,
) -> std::io::Result<tokio::process::Child> {
    let _spawning = SPAWN_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    command.spawn()
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CoreStatus {
    Starting,
    Ready { generation: String, pid: u32 },
    Backoff { attempt: usize },
    Guarded,
    Stopping,
    Stopped,
    Failed,
}

/// The shared scrub policy for log files, the Logs view and opt-in Sentry.
pub use logs::{CoreLog, log_folder, recent_diagnostics, recent_logs};
pub use pp_gateway::LaunchTarget as DesktopLaunchTarget;
pub use pp_gateway::RustStatus;
/// The one-time import of a Node installation: its dry run and inventory.
#[cfg(feature = "desktop_rebuild")]
pub use pp_storage::import as node_import;
/// The terminal refusal for a stored schema this runtime does not open, and
/// the schema range each runtime opens.
pub use pp_storage::versions::{IncompatibleSchema, NODE_SCHEMA, OLDEST_UPGRADABLE, RUST_SCHEMA};
pub use rust_release::Bundle as VerifiedBundle;

/// What [`CoreHandle::subscribe`] reports: the supervised Node child's status,
/// or, for a Rust-only runtime, the Rust backend's own status.
#[derive(Clone, Debug)]
pub enum RuntimeStatus {
    Node(CoreStatus),
    Rust(RustStatus),
}

/// A live status channel. The Node variant is the compatibility supervisor's
/// own channel, unchanged. The Rust variant stays open while any
/// [`CoreHandle`] exists, so it outlives the runtime's shutdown.
#[derive(Clone)]
pub enum StatusReceiver {
    Node(tokio::sync::watch::Receiver<CoreStatus>),
    Rust(tokio::sync::watch::Receiver<RustStatus>),
}

impl StatusReceiver {
    pub fn current(&self) -> RuntimeStatus {
        match self {
            Self::Node(receiver) => RuntimeStatus::Node(receiver.borrow().clone()),
            Self::Rust(receiver) => RuntimeStatus::Rust(*receiver.borrow()),
        }
    }

    pub fn borrow_and_update(&mut self) -> RuntimeStatus {
        match self {
            Self::Node(receiver) => RuntimeStatus::Node(receiver.borrow_and_update().clone()),
            Self::Rust(receiver) => RuntimeStatus::Rust(*receiver.borrow_and_update()),
        }
    }

    pub async fn changed(&mut self) -> Result<(), tokio::sync::watch::error::RecvError> {
        match self {
            Self::Node(receiver) => receiver.changed().await,
            Self::Rust(receiver) => receiver.changed().await,
        }
    }
}

#[derive(Clone)]
pub struct CoreHandle {
    /// Holding the sender here keeps the channel open for as long as the
    /// desktop holds a handle.
    rust_status: Arc<tokio::sync::watch::Sender<RustStatus>>,
    monitoring: pp_gateway::MonitoringControl,
    bootstrap: pp_gateway::BootstrapMinter,
    gate: ShutdownGate,
    preferences: preferences::Client,
    backup: Option<Arc<dyn backup::Export>>,
    sharing: Option<ShareOnNetwork>,
}
impl CoreHandle {
    /// The Share on network switch of an own install on macOS or Linux.
    /// `None` on Windows (M7), and on a server (Docker) start, which is
    /// always on the network and has no such switch.
    pub fn share_on_network(&self) -> Option<ShareOnNetwork> {
        self.sharing.clone()
    }

    pub async fn browser_preferences(&self) -> Result<BrowserPreferences> {
        self.preferences.read().await
    }

    pub async fn set_browser_preference(
        &self,
        field: BrowserPreference,
    ) -> Result<BrowserPreferences> {
        self.preferences.update(field).await
    }

    /// Desktop settings apply the next time Print Partner starts.
    pub async fn desktop_settings(&self) -> Result<DesktopSettings> {
        self.preferences.read_desktop().await
    }

    pub async fn set_desktop_setting(&self, field: DesktopSetting) -> Result<DesktopSettings> {
        self.preferences.update_desktop(field).await
    }

    /// Power adapters can cancel/join status sockets before acknowledging sleep.
    /// Hide-to-tray deliberately leaves monitoring running.
    pub async fn suspend_monitoring(&self) {
        self.monitoring.suspend().await;
    }
    pub fn resume_monitoring(&self) {
        self.monitoring.resume();
    }

    /// A fresh single-use 60-second bootstrap URL for the default browser.
    /// Fails once the runtime starts stopping.
    pub fn browser_launch_target(&self) -> Result<DesktopLaunchTarget> {
        self.bootstrap.mint()
    }

    /// The runtime's live Rust status.
    pub fn subscribe(&self) -> StatusReceiver {
        StatusReceiver::Rust(self.rust_status.subscribe())
    }

    pub async fn recover_compat(&self) -> Result<()> {
        anyhow::bail!("Node compatibility supervisor has been retired")
    }

    pub fn track_shutdown_work(&self) -> Result<TrackedShutdownWork, &'static str> {
        self.gate.track()
    }

    /// The tray's Back up now: `None` unless the Rust writer owns the data.
    pub fn offline_backup(&self) -> Option<OfflineBackup> {
        let export = self.backup.clone()?;
        Some(OfflineBackup::new(export, self.gate.clone()))
    }
}

pub struct CoreRuntime {
    desktop_rebuild: DesktopRebuild,
    rust_only: bool,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    completion: Option<tokio::sync::oneshot::Receiver<ShutdownReceipt>>,
    worker: Option<std::thread::JoinHandle<()>>,
    origin: String,
    runtime_dir: PathBuf,
    origin_change: Option<OriginChange>,
    handle: CoreHandle,
    launch: Option<LaunchTarget>,
    shutdown_requested: pp_gateway::ShutdownRequested,
    lan: pp_gateway::LanListenerControl,
}
#[cfg(feature = "desktop_rebuild")]
struct Resources {
    origin_change: Option<OriginChange>,
    gateway: pp_gateway::Gateway,
    gate: ShutdownGate,
    writer: Arc<std::sync::Mutex<pp_storage::WriterOwner>>,
    status: Arc<tokio::sync::watch::Sender<RustStatus>>,
    workers: [(
        Arc<std::sync::atomic::AtomicBool>,
        Arc<tokio::sync::Notify>,
        tokio::task::JoinHandle<()>,
    ); 5],
    imports: Arc<source_acquisition::SourceAcquisitions>,
    profile_sync: profile_sync::ProfileSync,
    backup: Arc<dyn backup::Export>,
    sharing: sharing::SharingFlag,
}

/// Which runtimes a start may choose between.
#[derive(Clone, Copy)]
enum Selection {
    /// The shipped launchers: Rust only with both rebuild gates on. Update
    /// checks stay off and never read the update-check environment, the
    /// runtime binds no explicit listener, and the local-desktop routes
    /// (Bambu Connect handoff, slicer inbox) are mounted.
    Launcher,
    /// The standalone `pp-server`, selected only by
    /// [`CoreRuntime::start_for_server`]: the launcher gates, plus
    /// `/settings/update-check` turned on. Its process environment then
    /// configures the check: `PRINT_PARTNER_UPDATE_CHECK=0` turns it off,
    /// `GITHUB_REPO`, `PRINT_PARTNER_LATEST_VERSION` and
    /// `PRINT_PARTNER_UPDATE_CHECK_CACHE_HOURS` shape it. `Some` is the
    /// explicit `PP_LISTEN_ADDR` listener; `None` keeps the loopback one.
    /// Either way the server mounts no local-desktop routes, and sign-out
    /// keeps it serving.
    Server(Option<std::net::SocketAddr>),
}

impl Selection {
    /// The explicit listener; only the standalone server has one.
    fn listen(self) -> Option<std::net::SocketAddr> {
        match self {
            Self::Launcher => None,
            Self::Server(listen) => listen,
        }
    }

    /// Only the standalone server checks for updates.
    fn server_updates(self) -> bool {
        matches!(self, Self::Server(_))
    }
}

#[derive(Serialize, Debug)]
pub struct ShutdownReceipt {
    pub proof_class: &'static str,
    pub tracked_idle: bool,
    pub gateway_idle: bool,
    pub compat_reaped: bool,
    pub storage_released: bool,
    pub gateway_stopped: bool,
    /// Removal of the standalone Node compatibility reservation.
    pub marker_removed: bool,
    pub runtime_removed: bool,
    pub errors: Vec<&'static str>,
}

impl ShutdownReceipt {
    fn failed(category: &'static str) -> Self {
        Self {
            proof_class: "headless_unsigned",
            tracked_idle: false,
            gateway_idle: false,
            compat_reaped: false,
            storage_released: false,
            gateway_stopped: false,
            marker_removed: false,
            runtime_removed: false,
            errors: vec![category],
        }
    }
    pub fn complete(&self) -> bool {
        self.tracked_idle
            && self.gateway_idle
            && self.compat_reaped
            && self.storage_released
            && self.gateway_stopped
            && self.errors.is_empty()
    }
}

/// Start without a Node child: the Rust writer owns the data directory and the
/// gateway answers admitted requests from the `pp-api` routers. A stopped
/// import that holds the import's stage or report is refused before anything
/// touches the folder (`first_run::admit_folder`). The marker decision runs
/// next; release verification runs only on an accepted directory
/// (`rust_startup::admit`).
/// Only [`Selection::Server`], the headless `pp-server`, checks for server
/// updates and keeps serving after sign-out. The desktop launcher does
/// neither.
#[cfg(feature = "desktop_rebuild")]
async fn start_rust_resources(
    input: DesktopLaunch,
    desktop_rebuild: DesktopRebuild,
    selection: Selection,
) -> Result<Resources> {
    let (listen, server_updates) = (selection.listen(), selection.server_updates());
    fn prepare_data_dir(data_dir: &Path) -> Result<PathBuf> {
        let data_dir = pp_storage::lease::prepare_directory(data_dir)?;
        if let Some(released) =
            pp_storage::lease::StorageLease::retry_failed_release_if_present(&data_dir)?
        {
            anyhow::ensure!(
                released.marker_removed
                    && released.runtime_removed
                    && released.lock_released
                    && !released.ownership_retained,
                "Storage cleanup still incomplete; ownership retained"
            );
        }
        Ok(data_dir)
    }

    first_run::admit_folder(&input.data_dir)?;
    let (assets, replacement_present) = rust_startup::select_frontend(&input.bundle, input.assets)?;
    let data_dir = prepare_data_dir(&input.data_dir)?;
    let verified_assets = assets.clone();
    let bundle = input.bundle;
    let rust_startup::Admitted {
        writer,
        verified: (bundle, snapshot),
    } = rust_startup::admit(
        data_dir,
        |data_dir| {
            pp_storage::WriterOwner::open_with_job_feature_admission(
                data_dir,
                pp_storage::Limits::default(),
            )
            .map(|(writer, _)| writer)
        },
        // Rust-only mode runs no Node child, so only what Rust serves or reads is
        // measured: the frontend and the community manifests.
        move || {
            let snapshot = if replacement_present {
                Some(rust_release::snapshot_rust_only_release(
                    &bundle,
                    &verified_assets,
                )?)
            } else {
                rust_release::verify_rust_only_legacy_release(&bundle, &verified_assets)?;
                None
            };
            Ok((bundle, snapshot))
        },
    )
    .await?;
    if !replacement_present {
        eprintln!("Replacement UI bundle absent");
    }
    let community_manifests = bundle.community_manifests_dir();
    let (listener, origin_change, origin) = network::bind(listen, writer.lease()).await?;
    let hosts = Arc::new(printer_status::StoredMoonrakerHosts::new(writer.client()));
    let send_worker = send_worker::SendWorker::new(
        &writer,
        rebuild_api::desktop_policy(),
        pp_gateway::printer_host::HostSends::new()?,
    )?;
    let deduction_worker = deduction_worker::DeductionWorker::new(
        &writer,
        rebuild_api::desktop_policy(),
        spoolman::SpoolmanInventory::new()?,
    )?;
    let sync_worker = sync_worker::SyncWorker::new(
        &writer,
        rebuild_api::desktop_policy(),
        github::GithubTransport::new()?,
    )?;
    let notification_worker = notifications::NotificationWorker::new(
        &writer,
        rebuild_api::desktop_policy(),
        notifications::CheckedNotificationTransport::new()?,
    )?;
    let kit_bundle_worker = production::kit_bundle::KitBundleWorker::new(
        desktop_rebuild,
        &writer,
        rebuild_api::desktop_policy(),
    )?
    .context("Rust kit bundle worker needs the rebuild setting")?;
    let revocations = pp_api::printer_stream::SessionRevocations::default();
    let status_routes = printer_status::StatusRoutes::new(&writer, &origin, send_worker.waker())?
        .with_revocations(revocations.clone());
    let lan_auth = network::StoredLanAuthReady::new(&writer)?;
    let sharing = sharing::SharingFlag::default();
    let (profile_sync, profile_routes) = profile_sync::ProfileSync::start(&writer, &origin)?;
    let backup = rust_startup::backup_source(&writer)?;
    let writer = Arc::new(std::sync::Mutex::new(writer));
    let (imports, upload_service, uploads) = start_imports(&writer, &origin).await?;
    // MCP is composed before the gateway starts the watchers; it reads them
    // through this slot, bound when the gateway hands out its status port.
    let farm = printer_status::LateFarm::default();
    let product = rebuild_api::product_router_with_updates(
        desktop_rebuild,
        Arc::clone(&writer),
        &origin,
        community_manifests.as_deref(),
        rebuild_api::RuntimeInputs::running(selection, &farm)?
            .with_kit_wake(kit_bundle_worker.waker())
            .with_source_uploads(upload_service)
            .with_revocations(revocations)
            .with_sharing(Arc::clone(&sharing)),
    )?
    .context("Rust product routes need the rebuild setting")?
    .merge(uploads)
    .merge(profile_routes);
    let (status, receiver) = tokio::sync::watch::channel(RustStatus::Starting);
    let product = move |status: pp_gateway::MoonrakerStatus| {
        farm.bind(status.clone());
        network::for_listener(product.merge(status_routes.mount(status)), listen)
    };
    let served = match snapshot {
        Some(files) => pp_gateway::ServedUi::Replacement(files),
        None => pp_gateway::ServedUi::Legacy(assets),
    };
    let sign_out = if server_updates {
        pp_gateway::SignOut::KeepsServing
    } else {
        pp_gateway::SignOut::EndsRuntime
    };
    let mode = pp_gateway::RustOnlyMode {
        network: listen.is_some(),
        sign_out,
    };
    let gateway = pp_gateway::Gateway::start_rust_only_with_network(
        listener, mode, served, product, receiver, hosts,
    )?;
    // The LAN listener binds only once someone could sign in or pair.
    gateway.set_lan_auth_ready(Arc::new(lan_auth));
    // The writer opened above and the gateway is serving.
    status.send_replace(RustStatus::Ready);
    let stop_sends = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sends = (
        Arc::clone(&stop_sends),
        send_worker.waker(),
        send_worker.spawn(stop_sends),
    );
    let stop_syncs = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let syncs = (
        Arc::clone(&stop_syncs),
        sync_worker.waker(),
        sync_worker.spawn(stop_syncs),
    );
    let stop_deductions = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let deductions = (
        Arc::clone(&stop_deductions),
        deduction_worker.waker(),
        deduction_worker.spawn(stop_deductions),
    );
    let stop_notifications = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let notification_handle = (
        Arc::clone(&stop_notifications),
        notification_worker.waker(),
        notification_worker.spawn(stop_notifications),
    );
    let stop_kit_bundles = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let kit_bundles = (
        Arc::clone(&stop_kit_bundles),
        kit_bundle_worker.waker(),
        kit_bundle_worker.spawn(stop_kit_bundles),
    );
    Ok(Resources {
        origin_change,
        gateway,
        gate: ShutdownGate::new(),
        writer,
        status: Arc::new(status),
        workers: [sends, syncs, deductions, notification_handle, kit_bundles],
        imports,
        profile_sync,
        backup,
        sharing,
    })
}

/// Constructs the runtime's one [`source_acquisition::SourceAcquisitions`]
/// and runs its recovery before anything is served: half-written captures
/// are discarded, retained captures settle, and imports a stopped process
/// left resume. A capture that still needs repair keeps uploads closed
/// (503) but does not stop the server.
#[cfg(feature = "desktop_rebuild")]
async fn start_imports(
    writer: &Arc<std::sync::Mutex<pp_storage::WriterOwner>>,
    origin: &str,
) -> Result<(
    Arc<source_acquisition::SourceAcquisitions>,
    Arc<dyn pp_api::catalog::SourceUploads>,
    axum::Router,
)> {
    let (imports, data_dir, settings) = {
        let owner = writer
            .lock()
            .map_err(|_| anyhow::anyhow!("Storage owner lock poisoned"))?;
        let imports = source_acquisition::SourceAcquisitions::new(
            &owner,
            rebuild_api::desktop_policy(),
            source_uploads::IMPORT_QUOTA,
            source_uploads::IMPORT_SLOTS,
        )?;
        let settings = owner.app_settings_with_policy(rebuild_api::desktop_policy())?;
        let lease = owner.lease().context("Storage lease unavailable")?;
        (Arc::new(imports), lease.data_dir().to_owned(), settings)
    };
    let recovering = Arc::clone(&imports);
    let recovered = tokio::task::spawn_blocking(move || {
        let recovered = recovering.recover_before_accepting();
        (recovered, recovering.resume_imports())
    })
    .await?;
    if let (Err(error), _) | (_, Err(error)) = recovered {
        tracing::warn!(error = %format!("{error:#}"), "Source import recovery incomplete");
    }
    let uploads: Arc<dyn pp_api::catalog::SourceUploads> = Arc::new(
        source_uploads::SourceUploadService::new(Arc::clone(&imports), data_dir, settings),
    );
    let router = rebuild_api::upload_router(Arc::clone(writer), origin, Arc::clone(&uploads))?;
    Ok((imports, uploads, router))
}

impl CoreRuntime {
    /// The start desktop launchers use. With the `desktop_rebuild` feature
    /// compiled in and `PP_DESKTOP_REBUILD` exact `1` or `true`, the Rust
    /// writer owns the data directory and the gateway serves the `pp-api`
    /// routers. Fails closed otherwise.
    pub async fn start_for_launcher(input: DesktopLaunch) -> Result<Self> {
        Self::start_selected(input, Selection::Launcher).await
    }

    /// Standalone server startup; only this owner allows environment update checks.
    /// `listen` selects an explicit listener; desktop startup never uses one.
    pub async fn start_for_server(
        input: DesktopLaunch,
        listen: Option<std::net::SocketAddr>,
    ) -> Result<Self> {
        Self::start_selected(input, Selection::Server(listen)).await
    }

    async fn start_selected(input: DesktopLaunch, selection: Selection) -> Result<Self> {
        let desktop_rebuild = DesktopRebuild::from_env();
        anyhow::ensure!(
            desktop_rebuild.enabled(),
            "Node compatibility runtime has been retired; build with `desktop_rebuild` and set `PP_DESKTOP_REBUILD=1`"
        );
        #[cfg(not(feature = "desktop_rebuild"))]
        {
            let _ = (input, selection.listen(), selection.server_updates());
            unreachable!("DesktopRebuild::enabled requires the desktop_rebuild feature")
        }
        #[cfg(feature = "desktop_rebuild")]
        {
            fn with_lease<R>(
                writer: &Arc<std::sync::Mutex<pp_storage::WriterOwner>>,
                use_lease: impl FnOnce(&pp_storage::lease::StorageLease) -> R,
            ) -> Option<R> {
                writer
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .lease()
                    .map(use_lease)
            }

            let (started, startup) = tokio::sync::oneshot::channel();
            let (stop, mut stopped) = tokio::sync::oneshot::channel();
            let (completed, completion) = tokio::sync::oneshot::channel();
            let worker = std::thread::Builder::new()
                .name("pp-core-owner".into())
                .spawn(move || {
                    let runtime = match tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    {
                        Ok(runtime) => runtime,
                        Err(error) => {
                            let _ = started.send(Err(anyhow::Error::from(error)));
                            return;
                        }
                    };
                    runtime.block_on(async move {
                        let mut resources =
                            match start_rust_resources(input, desktop_rebuild, selection).await {
                                Ok(resources) => resources,
                                Err(error) => {
                                    let _ = started.send(Err(error));
                                    return;
                                }
                            };
                        let requested_by_gateway = resources.gateway.shutdown_requested();
                        let requested_by_adapter = requested_by_gateway.clone();
                        let (preferences, mut commands) = preferences::Client::channel();
                        let runtime_dir =
                            with_lease(&resources.writer, |lease| lease.runtime_dir().to_owned());
                        // Only the desktop's own install has the switch, and
                        // only on macOS and Linux (Windows is M7).
                        let sharing = match selection {
                            Selection::Launcher if sharing::HAS_SWITCH => {
                                Some(sharing::ShareOnNetwork::new(
                                    resources.gateway.lan_control(),
                                    preferences.clone(),
                                    sharing::home_bind(),
                                    Arc::clone(&resources.sharing),
                                ))
                            }
                            Selection::Launcher | Selection::Server(_) => None,
                        };
                        if let Some(sharing) = &sharing {
                            let saved = with_lease(&resources.writer, sharing::read)
                                .unwrap_or_else(|| {
                                    Err(anyhow::anyhow!("Storage lease unavailable"))
                                });
                            sharing.restore(saved).await;
                        }
                        let public = resources.gateway.take_launch_target().and_then(|launch| {
                            let runtime_dir = runtime_dir.context("Storage lease unavailable")?;
                            Ok((
                                resources.gateway.origin().to_owned(),
                                CoreHandle {
                                    rust_status: Arc::clone(&resources.status),
                                    monitoring: resources.gateway.monitoring_control(),
                                    bootstrap: resources.gateway.bootstrap_minter(),
                                    gate: resources.gate.clone(),
                                    preferences,
                                    backup: Some(Arc::clone(&resources.backup)),
                                    sharing,
                                },
                                launch,
                                requested_by_adapter,
                                resources.origin_change.clone(),
                                runtime_dir,
                                resources.gateway.lan_control(),
                            ))
                        });
                        if started.send(public).is_ok() {
                            let gateway_stopped = requested_by_gateway.wait();
                            tokio::pin!(gateway_stopped);
                            loop {
                                tokio::select! {
                                    biased;
                                    received = &mut stopped => { let _ = received; break; },
                                    _ = &mut gateway_stopped => {
                                        stopped.close();
                                        break;
                                    },
                                    command = commands.recv() => match command {
                                        Some(command) => {
                                            with_lease(&resources.writer, |lease| {
                                                command.execute(lease)
                                            });
                                        }
                                        None => break,
                                    }
                                }
                            }
                        }
                        preferences::settle(&mut commands, |command| {
                            with_lease(&resources.writer, |lease| command.execute(lease));
                        })
                        .await;
                        let status = Arc::clone(&resources.status);
                        status.send_replace(RustStatus::Stopping);
                        let receipt = stop_rust(resources).await;
                        status.send_replace(RustStatus::Stopped);
                        let _ = completed.send(receipt);
                    });
                })
                .context("Core owner thread unavailable")?;
            let (origin, handle, launch, shutdown_requested, origin_change, runtime_dir, lan) =
                startup.await.context("Core owner startup failed")??;
            Ok(Self {
                desktop_rebuild,
                rust_only: true,
                stop: Some(stop),
                completion: Some(completion),
                worker: Some(worker),
                origin,
                runtime_dir,
                origin_change,
                handle,
                launch: Some(launch),
                shutdown_requested,
                lan,
            })
        }
    }
    pub fn desktop_rebuild(&self) -> DesktopRebuild {
        self.desktop_rebuild
    }

    /// True when no Node child runs and Rust owns the data directory.
    pub fn rust_only(&self) -> bool {
        self.rust_only
    }

    pub fn origin_change(&self) -> Option<&OriginChange> {
        self.origin_change.as_ref()
    }

    pub fn runtime_dir(&self) -> &Path {
        &self.runtime_dir
    }
    pub fn origin(&self) -> &str {
        &self.origin
    }
    pub fn handle(&self) -> CoreHandle {
        self.handle.clone()
    }
    pub fn take_launch_target(&mut self) -> Result<LaunchTarget> {
        self.launch
            .take()
            .context("Launch target already transferred")
    }
    /// The runtime LAN listener. Desktop startup leaves it off; enabling and
    /// disabling it never touches the loopback listener, sessions or workers.
    pub fn lan_control(&self) -> pp_gateway::LanListenerControl {
        self.lan.clone()
    }
    pub fn shutdown_requested(&self) -> impl std::future::Future<Output = ()> + Send + 'static {
        let requested = self.shutdown_requested.clone();
        async move { requested.wait().await }
    }
    pub async fn shutdown(mut self) -> ShutdownReceipt {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        self.finish_shutdown().await
    }

    async fn finish_shutdown(&mut self) -> ShutdownReceipt {
        let mut receipt = match self.completion.take().expect("Completion consumed").await {
            Ok(receipt) => receipt,
            Err(_) => ShutdownReceipt::failed("core_owner_failed"),
        };
        if let Some(worker) = self.worker.take()
            && !matches!(
                tokio::task::spawn_blocking(move || worker.join()).await,
                Ok(Ok(()))
            )
        {
            receipt.errors.push("core_owner_join_failed");
        }
        receipt
    }
}

/// No child to reap, so `compat_reaped` holds trivially. Storage is released
/// by shutting the writer down once the gateway has dropped its routes.
#[cfg(feature = "desktop_rebuild")]
async fn stop_rust(resources: Resources) -> ShutdownReceipt {
    let Resources {
        gateway,
        gate,
        writer,
        workers,
        imports,
        profile_sync,
        ..
    } = resources;
    // Profile sockets close and every profile watcher joins before the drain.
    profile_sync.stop().await;
    // No new upload, sync, deduction, notification or kit-bundle job starts
    // from here; one in flight may finish below.
    let mut handles = Vec::with_capacity(5);
    for (stop, wake, handle) in workers {
        stop.store(true, std::sync::atomic::Ordering::Release);
        wake.notify_one();
        handles.push(handle);
    }
    // Source uploads close and their workers stop, within the same bound as
    // the gateway drain; an upload still streaming is discarded, and an
    // admitted import resumes at the next start.
    let imports = tokio::task::spawn_blocking(move || imports.shutdown(MUTATION_DRAIN));
    let ((tracked_idle, gateway_idle), imports) = tokio::join!(
        drain::reject_and_wait(
            MUTATION_DRAIN,
            &gate,
            || gateway.begin_drain(),
            |bound| gateway.wait_idle(bound),
            || {},
        ),
        imports
    );
    let imports_idle = imports.is_ok_and(|drain| drain.is_ok_and(|drain| drain.idle));
    gateway.finish_drain();
    let gateway_stopped = gateway.stop().await.is_ok();
    // An upload in flight finishes; one still running at the bound is
    // dropped, and startup recovery marks it for reconciliation.
    for handle in handles {
        let abort = handle.abort_handle();
        if tokio::time::timeout(MUTATION_DRAIN, handle).await.is_err() {
            abort.abort();
        }
    }
    let mut receipt = ShutdownReceipt {
        proof_class: "headless_unsigned",
        tracked_idle,
        gateway_idle,
        compat_reaped: true,
        storage_released: false,
        gateway_stopped,
        marker_removed: false,
        runtime_removed: false,
        errors: Vec::new(),
    };
    if !tracked_idle {
        receipt.errors.push("tracked_drain_timed_out");
    }
    if !gateway_idle {
        receipt.errors.push("gateway_drain_timed_out");
    }
    if !imports_idle {
        tracing::warn!("Source import workers still running; storage stays owned until exit");
        receipt.errors.push("source_imports_not_drained");
    }
    if !gateway_stopped {
        receipt.errors.push("gateway_join_failed");
    }
    if !tracked_idle || !imports_idle {
        // Tracked work or an import worker may still write storage: keep the
        // lock until process exit.
        std::mem::forget(writer);
        receipt.errors.push("storage_ownership_retained");
        return receipt;
    }
    let released = match Arc::try_unwrap(writer) {
        Ok(writer) => tokio::task::spawn_blocking(move || {
            writer
                .into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .shutdown()
                .is_ok()
        })
        .await
        .unwrap_or(false),
        Err(_) => {
            receipt.errors.push("storage_owner_shared");
            false
        }
    };
    if !released {
        receipt.errors.push("storage_ownership_retained");
    }
    // `WriterOwner::shutdown` succeeds only after the lease removed its
    // marker and runtime directory and unlocked.
    receipt.storage_released = released;
    receipt.marker_removed = released;
    receipt.runtime_removed = released;
    receipt
}

impl Drop for CoreRuntime {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}
