use crate::{DesktopRebuild, diagnostics};
use anyhow::{Result, anyhow};
use axum::Router;
use pp_api::{
    accepted::{AcceptedHttpConfig, accepted_router},
    admin::{AdminHttpConfig, admin_router},
    auth::auth_router,
    builds::{BuildHttpConfig, build_router, kit_import_router, recipe_router},
    catalog::{CatalogHttpConfig, admit_catalog_routes_with_covers},
    checkoff::checkoff_router,
    drafts::{DraftHttpConfig, draft_router as api_draft_router},
    events::{StreamLimits, events_router},
    exports::{bambu_connect::bambu_connect_router, exports_router_with_slicer},
    file_assignments::file_assignments_router,
    first_run::{
        FirstRunDataState, FirstRunImportSummary, FirstRunPort, FirstRunReadError, FirstRunStatus,
        first_run_router,
    },
    history::history_router,
    integrations::integrations_router,
    jobs::{JobsHttpConfig, jobs_router_with_kit_wake},
    kit_catalog::kit_catalog_router,
    mcp::{McpClients, McpFarm, McpHttpConfig, product_proposal_routes},
    modules::modules_router,
    notifications::notifications_router,
    path_hints::path_hints_router,
    planning::planning_router,
    plates::plates_router,
    printers::printers_router,
    settings::settings_router,
    source_files::source_files_router,
    sources_github::github_router,
    workflow::workflow_router,
};
// Re-export so desktop_rebuild integration tests can build AuthRoutes without a
// non-optional pp-api [dev-dependencies] edge (gated boundary check).
pub use pp_api::auth::{AuthHttpConfig, CookieTransport, ProviderClient, ResetMailer};
use pp_gateway::printer_host::HostReads;
use pp_storage::{
    SettingsClient, WriterOwner,
    auth::{
        AuthPolicy, FirstUserTenant, RegistrationPolicy, SessionTenantPolicy,
        rebuild::AuthLifetimes, rebuild::RebuildAuthClient,
    },
    build_graph::BuildGraphClient,
    checkoff_progress::ProgressClient,
    features::FeatureClient,
    read_model::{ReadClient, build_workflow::PendingInputs},
    working_drafts::{
        WorkingDraftClient,
        observation::{DraftReads, PreparationLimits},
        source_reads::{SourceFilesystemPolicy, SourceReads},
    },
};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};

mod bambu_connect;
mod cover;

/// Whether an absolute path names an existing Bambu Connect staged print file.
pub fn is_bambu_connect_staged_file(data: &std::path::Path, path: &std::path::Path) -> bool {
    bambu_connect::is_staged_file(data, path)
}
mod slicer_inbox;
pub use slicer_inbox::LocalInbox;
mod web_discovery;

pub struct AuthRoutes {
    pub http: AuthHttpConfig,
    pub policy: AuthPolicy,
    pub lifetimes: AuthLifetimes,
    pub providers: ProviderClient,
    pub mail: ResetMailer,
}

/// Completed authenticated read surfaces the rebuild router may admit.
/// Job HTTP and WebSocket routes are `job_router` (GRE-821), not this set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebuildReadOwner {
    Auth,
    Builds,
    Catalog,
}

impl RebuildReadOwner {
    /// Admit a known read surface. Unknown names fail closed (`None`) before
    /// any client construction, route mount, or storage execution.
    pub fn admit(name: &str) -> Option<Self> {
        match name {
            "auth" => Some(Self::Auth),
            "builds" => Some(Self::Builds),
            "catalog" => Some(Self::Catalog),
            _ => None,
        }
    }
}

/// Completed draft mutation surfaces the rebuild router may admit.
/// Job HTTP and WebSocket routes are `job_router` (GRE-821), not this set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebuildDraftOwner {
    Drafts,
}

impl RebuildDraftOwner {
    /// Admit a known draft surface. Unknown names fail closed (`None`) before
    /// any client construction, route mount, or storage execution.
    pub fn admit(name: &str) -> Option<Self> {
        match name {
            "drafts" => Some(Self::Drafts),
            _ => None,
        }
    }
}

/// Opted-in rebuild HTTP storage clients. Constructed only when the stored
/// `DesktopRebuild` setting is on.
///
/// Catalog HTTP is not a precomposed client: `admit_catalog_routes` takes the
/// shared `WriterOwner` and builds a credentialed `SourceCatalogClient` per
/// request. `read_router` mounts catalog that way; this bundle does not hold a
/// LocalOwner catalog handle.
pub struct RebuildHttpClients {
    pub auth: RebuildAuthClient,
    pub drafts: WorkingDraftClient,
    pub builds: BuildGraphClient,
}

impl RebuildHttpClients {
    /// Drop owned client handles. Storage shutdown stays with `WriterOwner`.
    pub fn close(self) {}
}

/// Compose auth, draft, and Build clients without mounting. Draft recompute
/// and Build manifest options read Sources through `WriterOwner::source_reads`,
/// with Node's filesystem policy for `policy` and the community manifests in
/// `community_manifests` (the bundle's, from
/// `crate::VerifiedBundle::community_manifests_dir`; `None` reads them as missing).
/// Returns `None` before creating any client unless the stored setting is on.
/// Catalog admission uses `admit_catalog_routes(owner)` from `read_router`.
pub fn clients(
    rebuild: DesktopRebuild,
    owner: &WriterOwner,
    policy: AuthPolicy,
    lifetimes: AuthLifetimes,
    community_manifests: Option<&Path>,
) -> Result<Option<RebuildHttpClients>> {
    if !rebuild.enabled() {
        return Ok(None);
    }
    let reads: Arc<dyn DraftReads> = Arc::new(source_reads(owner, policy, community_manifests)?);
    Ok(Some(RebuildHttpClients {
        auth: owner.rebuild_auth_with_policy(policy, lifetimes)?,
        drafts: owner.working_drafts_with_observations(
            policy,
            reads.clone(),
            PreparationLimits::default(),
        )?,
        builds: owner.build_graph_with_observations(policy, reads, PreparationLimits::default())?,
    }))
}

/// The Source reader `clients` gives drafts and Builds.
fn source_reads(
    owner: &WriterOwner,
    policy: AuthPolicy,
    community_manifests: Option<&Path>,
) -> Result<SourceReads> {
    let reads = owner
        .source_reads()?
        .with_filesystem_policy(SourceFilesystemPolicy::for_auth(&policy));
    Ok(match community_manifests {
        Some(root) => reads.with_community_manifests(root),
        None => reads,
    })
}

/// Rust HTTP routes for the desktop rebuild, served by the rebuild auth client.
/// Returns `None` before creating any client unless the stored setting is on.
pub fn router(
    rebuild: DesktopRebuild,
    owner: &WriterOwner,
    auth: AuthRoutes,
) -> Result<Option<Router>> {
    if !rebuild.enabled() {
        return Ok(None);
    }
    let client = owner.rebuild_auth_with_policy(auth.policy, auth.lifetimes)?;
    Ok(Some(auth_router(
        auth.http,
        client,
        auth.providers,
        auth.mail,
    )))
}

/// The printer Checkoff routes and the print-file assignment routes, which
/// read print files off printers through the stored printer hosts.
fn checkoff_routes(
    config: AcceptedHttpConfig,
    client: ProgressClient,
    settings: SettingsClient,
) -> Result<Router> {
    let snapshots = settings.print_file_snapshots();
    let hosts = crate::printer_host::StoredPrinterHosts::new(
        settings,
        HostReads::new()?,
        crate::printer_host::home_assistant::CheckedHaTransport::new()?,
    );
    let files = file_assignments_router(config.clone(), client.clone(), snapshots, Arc::new(hosts));
    Ok(checkoff_router(config, client).merge(files))
}

/// Accepted Plan reads and the exports built from them, on one `ReadClient`.
fn accepted_routes(
    config: AcceptedHttpConfig,
    client: ReadClient,
    slicer: Option<Arc<dyn pp_services::native_slicers::Handoff>>,
) -> Result<Router> {
    let exports = exports_router_with_slicer(config.clone(), client.clone(), slicer);
    // Spoolman shortfalls read inventory through pp-net's checked connections.
    Ok(accepted_router(
        config.with_stock(Arc::new(crate::spoolman::SpoolmanInventory::new()?)),
        client,
    )
    .merge(exports))
}

/// Compose authenticated read routers (auth, Plan builds, catalog, Accepted
/// Plan Checkoff and Spoolman shortfalls, the HTML checklist export, managed Plates, Build history, Build
/// planning and decisions, Build workflow and task feed, legal documents, custom filaments,
/// GitHub branch and tag listings,
/// the domain event stream and key-only MCP) from one
/// `WriterOwner` when the stored rebuild setting is on. Aliases share that
/// owner. Returns `None` before creating clients or mounting when the setting
/// is off. Does not cut over production gateway ownership (GRE-593).
///
/// `origin` must match `auth.http`'s listener origin. `api_key_tenant` is the
/// configured API-key tenant for build and catalog admission.
pub fn read_router(
    rebuild: DesktopRebuild,
    owner: Arc<Mutex<WriterOwner>>,
    auth: AuthRoutes,
    origin: &str,
    api_key_tenant: &str,
    community_manifests: Option<&Path>,
) -> Result<Option<Router>> {
    read_router_with_updates(
        rebuild,
        owner,
        auth,
        origin,
        api_key_tenant,
        community_manifests,
        RuntimeInputs::detached(),
    )
}

/// What only the headless server turns on in the product routes.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ServerOptions {
    /// Settings may check for server updates.
    pub update_checks: bool,
    /// The routes serve an explicit `PP_LISTEN_ADDR` listener, so MCP takes its
    /// Host and Origin from the listener's validated authority.
    pub explicit_listener: bool,
}

/// MCP's config for the rebuild listener `origin`, or the explicit listener.
/// MCP's guard checks Host and Origin against the loopback listener, or
/// against the validated `NetworkAdmission` authority on the explicit
/// listener and the desktop LAN listener (GRE-375). rmcp's fixed loopback
/// allowlists are off in every runtime, so a LAN peer with a valid key is
/// answered too.
fn mcp_config(origin: &str, api_key_tenant: &str) -> Result<McpHttpConfig> {
    Ok(McpHttpConfig::from_startup(origin, api_key_tenant, Some("1"))?.explicit_listener(true))
}

/// What only a running runtime gives the product routes: the server
/// options, and the printer watchers' observations for MCP's
/// `get_farm_status`, bound once the gateway starts its watchers.
pub(crate) struct RuntimeInputs {
    pub(crate) server: ServerOptions,
    pub(crate) farm: Arc<dyn pp_api::farm::FarmObservations>,
    pub(crate) web_discovery: Option<Arc<dyn pp_api::mcp::web_discovery::Discovery>>,
    pub(crate) local_desktop: bool,
    pub(crate) kit_wake: Option<Arc<tokio::sync::Notify>>,
    pub(crate) source_uploads: Option<Arc<dyn pp_api::catalog::SourceUploads>>,
    pub(crate) http_metrics: pp_api::diagnostics::HttpMetrics,
    pub(crate) migrate_secrets: bool,
    /// Shared with `/ws/printers`, so a revoked session's socket closes at once.
    pub(crate) revocations: pp_api::printer_stream::SessionRevocations,
    /// Set while the desktop's Share on network listener serves (GRE-1679).
    pub(crate) sharing: crate::sharing::SharingFlag,
}

impl RuntimeInputs {
    /// A running runtime's inputs: the server options `selection` turns on,
    /// and the watchers' slot the gateway binds when it starts them.
    pub(crate) fn running(
        selection: crate::Selection,
        farm: &crate::printer_status::LateFarm,
    ) -> Result<Self> {
        let (update_checks, explicit_listener) =
            (selection.server_updates(), selection.listen().is_some());
        Ok(Self {
            server: ServerOptions {
                update_checks,
                explicit_listener,
            },
            farm: Arc::new(farm.clone()),
            web_discovery: web_discovery::WebDiscovery::from_env()?,
            local_desktop: !update_checks && !explicit_listener,
            kit_wake: None,
            source_uploads: None,
            http_metrics: pp_api::diagnostics::HttpMetrics::default(),
            migrate_secrets: true,
            revocations: Default::default(),
            sharing: Default::default(),
        })
    }

    pub(crate) fn with_sharing(mut self, sharing: crate::sharing::SharingFlag) -> Self {
        self.sharing = sharing;
        self
    }

    pub(crate) fn with_revocations(
        mut self,
        revocations: pp_api::printer_stream::SessionRevocations,
    ) -> Self {
        self.revocations = revocations;
        self
    }

    pub(crate) fn with_kit_wake(mut self, wake: Arc<tokio::sync::Notify>) -> Self {
        self.kit_wake = Some(wake);
        self
    }

    pub(crate) fn with_source_uploads(
        mut self,
        uploads: Arc<dyn pp_api::catalog::SourceUploads>,
    ) -> Self {
        self.source_uploads = Some(uploads);
        self
    }

    /// Default server options and no watchers: what tests and compositions
    /// without a gateway use.
    pub(crate) fn detached() -> Self {
        Self {
            server: ServerOptions::default(),
            farm: Arc::new(crate::printer_status::LateFarm::default()),
            web_discovery: None,
            local_desktop: false,
            kit_wake: None,
            source_uploads: None,
            http_metrics: pp_api::diagnostics::HttpMetrics::default(),
            migrate_secrets: false,
            revocations: Default::default(),
            sharing: Default::default(),
        }
    }
}

/// What MCP's farm tools read: the farm projection with the print activity
/// `get_print_stats` counts, the printer watchers' observations, the
/// Module settings, and the Spoolman inventory role filament checks.
fn mcp_farm(
    (reads, activity): (
        pp_storage::read_model::farm::FarmClient,
        pp_storage::print_activity::PrintActivityClient,
    ),
    observations: Arc<dyn pp_api::farm::FarmObservations>,
    modules: SettingsClient,
) -> Result<McpFarm> {
    Ok(McpFarm {
        reads,
        observations,
        modules,
        activity,
        inventory: Some(Arc::new(crate::spoolman::SpoolmanInventory::new()?)),
    })
}

struct LocalFirstRun {
    data_dir: std::path::PathBuf,
    explicit_listener: bool,
    sharing: crate::sharing::SharingFlag,
}

impl FirstRunPort for LocalFirstRun {
    fn status(&self) -> std::result::Result<FirstRunStatus, FirstRunReadError> {
        let summary = crate::first_run::read_import_summary(&self.data_dir)
            .map_err(|_| FirstRunReadError::Unavailable)?;
        let (data_state, import_summary) = match summary {
            None => (FirstRunDataState::Fresh, None),
            Some(s) => (
                FirstRunDataState::Imported,
                Some(FirstRunImportSummary {
                    complete: s.complete,
                    source_schema: s.source_schema,
                    schema: s.schema,
                    builds: s.builds,
                    sources: s.sources,
                    printers: s.printers,
                    unmatched_prints: s.unmatched_prints,
                    rebased_sources: s.rebased_sources,
                    sources_outside: s.sources_outside,
                    sources_missing: s.sources_missing,
                    verified_tables: s.verified_tables,
                    verified_rows: s.verified_rows,
                    files: s.files,
                    bytes: s.bytes,
                }),
            ),
        };
        Ok(FirstRunStatus {
            data_state,
            import_summary,
            sharing_off: !self.sharing.load(std::sync::atomic::Ordering::Acquire),
            explicit_listener: self.explicit_listener,
        })
    }
}

pub mod auth_network;

/// The admin routes: admin files, first-run status, the printer probe,
/// filaments and `/settings`, whose update checks run only when
/// `server.update_checks`.
fn admin_routes(
    config: AdminHttpConfig,
    reads: &pp_storage::read_model::ReadClient,
    files: pp_storage::admin::AdminFiles,
    (filament_client, app_settings): (
        pp_storage::filaments::FilamentClient,
        pp_storage::app_settings::AppSettingsClient,
    ),
    (server, sharing): (ServerOptions, crate::sharing::SharingFlag),
) -> Result<Router> {
    let data_dir = files.data_directory().into();
    let admin = admin_router(config.clone(), reads.clone(), files);
    let probe = crate::printer_host::probe::router(config.clone(), reads.clone())?;
    let filaments = filaments(config.clone(), reads, filament_client)?;
    let first_run = first_run_router(
        config.clone(),
        reads.clone(),
        Arc::new(LocalFirstRun {
            data_dir,
            explicit_listener: server.explicit_listener,
            sharing,
        }),
    );
    let mut config = config.with_server_update_checks(server.update_checks);
    if server.update_checks {
        config = config.with_update_client(auth_network::checked_update_client()?);
    }
    let settings = settings_routes(config, reads.clone(), app_settings)?;
    Ok(admin
        .merge(probe)
        .merge(filaments)
        .merge(first_run)
        .merge(settings))
}

/// The settings routes and the GitHub branch and tag listings, which read
/// the stored GitHub token through the same settings client.
fn settings_routes(
    config: AdminHttpConfig,
    reads: ReadClient,
    settings: pp_storage::app_settings::AppSettingsClient,
) -> Result<Router> {
    let github = crate::github::GithubTransport::new()?;
    let listings = github_router(config.clone(), reads.clone(), settings.clone(), github);
    Ok(settings_router(config, reads, settings).merge(listings))
}

/// The Settings screen's routes outside `/settings`: the Module switches,
/// the integration writes, the printer routes, the Spoolman deduction
/// list, and the outbound notification routes, from the same owner.
fn setup_routes(
    owner: &Mutex<WriterOwner>,
    policy: AuthPolicy,
    config: AcceptedHttpConfig,
    features: FeatureClient,
) -> Result<Router> {
    let guard = owner
        .lock()
        .map_err(|_| anyhow!("rebuild owner lock poisoned"))?;
    let setup = guard.printer_setup(policy)?;
    let integrations = integrations_router(config.clone(), setup.clone());
    let printers = printers_router(config.clone(), setup);
    let deductions = pp_api::spoolman_deductions::spoolman_deductions_router(
        config.clone(),
        guard.spoolman_deductions(policy)?,
        Arc::new(crate::spoolman::SpoolmanInventory::new()?),
    );
    let notifications = notifications_router(
        config.clone(),
        guard.notifications(policy)?,
        Arc::new(crate::notifications::CheckedNotificationTransport::new()?),
    );
    Ok(modules_router(config, features)
        .merge(integrations)
        .merge(printers)
        .merge(deductions)
        .merge(notifications))
}

/// Library's file list of a Source's current revision.
fn source_file_routes(
    owner: &Mutex<WriterOwner>,
    policy: AuthPolicy,
    config: AcceptedHttpConfig,
) -> Result<Router> {
    let guard = owner
        .lock()
        .map_err(|_| anyhow!("rebuild owner lock poisoned"))?;
    // A published revision keeps pp-source's snapshot manifest at its root;
    // it is not one of the owner's files.
    let client = guard
        .source_files(policy)?
        .skipping_at_root(pp_source::MANIFEST);
    Ok(source_files_router(config, client))
}

fn read_router_with_updates(
    rebuild: DesktopRebuild,
    owner: Arc<Mutex<WriterOwner>>,
    auth: AuthRoutes,
    origin: &str,
    api_key_tenant: &str,
    community_manifests: Option<&Path>,
    runtime: RuntimeInputs,
) -> Result<Option<Router>> {
    if !rebuild.enabled() {
        return Ok(None);
    }
    let policy = auth.policy;
    let (
        RebuildHttpClients {
            auth: auth_client,
            drafts: drafts_client,
            builds: builds_client,
        },
        accepted_client,
        history_client,
        planning_client,
        workflow_client,
        (admin_files, app_settings, features, filament_client),
        events_client,
        (checkoff_client, settings),
        plates_client,
        farm_clients,
        kit_catalog_client,
        path_hints_client,
    ) = {
        let guard = owner
            .lock()
            .map_err(|_| anyhow!("rebuild owner lock poisoned"))?;
        (
            clients(rebuild, &guard, policy, auth.lifetimes, community_manifests)?
                .ok_or_else(|| anyhow!("flag on constructs clients"))?,
            guard.accepted_reads_with_policy(policy)?,
            guard.build_history(policy)?,
            guard.build_planning(policy, source_reads(&guard, policy, None)?)?,
            // HTTP and MCP workflow reads pass `SpoolmanInventory` via
            // `with_stock` / `McpFarm.inventory` through `WorkflowClient::read_prepared`
            // and `finish_prepared`; `PendingInputs` stays here for standalone
            // unit callers of `WorkflowClient::read`.
            guard.build_workflow(policy, Arc::new(PendingInputs))?,
            (
                guard.admin_files()?,
                guard.app_settings_with_policy(policy)?,
                guard.features_with_policy(policy)?,
                guard.filaments_with_policy(policy)?,
            ),
            guard.domain_events_with_policy(policy)?,
            (guard.checkoff_progress_with_policy(policy)?, guard.client()),
            guard.accepted_plates(policy)?,
            (guard.farm_reads(policy)?, guard.print_activity(policy)?),
            guard.kit_catalog(policy)?,
            guard.path_hints(policy)?,
        )
    };
    let endpoint = (origin, api_key_tenant);
    let config = AcceptedHttpConfig::from_startup(origin, api_key_tenant, Some("1"))?;
    // Draft HTTP uses `draft_router` (GRE-820) from the same owner when composed
    // separately; MCP's Plan Accept uses this bundle's draft client (GRE-1236).
    let builds = build_router(
        BuildHttpConfig::from_startup(origin, api_key_tenant, Some("1"))?,
        builds_client.clone(),
    );
    let catalog = admit_catalog_routes_with_covers(
        CatalogHttpConfig::from_startup(origin, api_key_tenant, policy, Some("1"))?,
        Arc::clone(&owner),
        cover::CoverTransport::new()?,
    );
    let admin = admin_routes(
        AdminHttpConfig::from_startup(origin, api_key_tenant, Some("1"))?,
        &accepted_client,
        admin_files.clone(),
        (filament_client.clone(), app_settings),
        (runtime.server, Arc::clone(&runtime.sharing)),
    )?;
    let modules = setup_routes(&owner, policy, config.clone(), features)?;
    let handoff = if runtime.local_desktop {
        bambu_connect_router(
            config.clone(),
            accepted_client.clone(),
            Arc::new(bambu_connect::LocalFiles(
                admin_files.data_directory().into(),
            )),
        )
    } else {
        Router::new()
    };
    let slicer = runtime.local_desktop.then(|| {
        Arc::new(slicer_inbox::LocalInbox::new(
            admin_files.data_directory().into(),
        )) as Arc<dyn pp_services::native_slicers::Handoff>
    });
    let accepted = accepted_routes(config.clone(), accepted_client.clone(), slicer)?;
    let board = pp_api::builds::board::board_router(config.clone(), accepted_client.board());
    let planning = planning_router(config.clone(), planning_client.clone());
    let workflow = workflow_router(
        config
            .clone()
            .with_stock(Arc::new(crate::spoolman::SpoolmanInventory::new()?)),
        workflow_client.clone(),
    );
    let events = events_router(config.clone(), events_client, StreamLimits::default());
    let checkoff = checkoff_routes(config.clone(), checkoff_client.clone(), settings.clone())?;
    let plates = plates_router(config.clone(), plates_client).merge(source_file_routes(
        &owner,
        policy,
        config.clone(),
    )?);
    let kit_catalog = kit_catalog_router(config.clone(), kit_catalog_client);
    let path_hints = path_hints_router(config.clone(), path_hints_client);
    let recipe = recipe_router(config.clone(), accepted_client.clone());
    let kit_import = kit_import_router(config.clone(), builds_client.clone());
    let data = admin_files.data_directory();
    let review_observer = crate::review_observations::SnapshotReviewObserver::new(
        data.join("repos"),
        // ast-grep-ignore: no-writer-family-literal -- Observe existing thumbnails without writing them.
        Some(data.join("thumbs")),
    )?;
    let (sources_client, jobs_client, catalog_client) = {
        let guard = owner
            .lock()
            .map_err(|_| anyhow!("rebuild owner lock poisoned"))?;
        (
            guard.source_files(policy)?,
            guard.jobs(policy)?,
            guard.catalog_key_access(policy, api_key_tenant.into())?,
        )
    };
    let farm_observations = runtime.farm.clone();
    let http_metrics = runtime.http_metrics.clone();
    let proposal_clients = McpClients {
        builds: builds_client,
        workflow: workflow_client,
        drafts: drafts_client,
        planning: planning_client,
        progress: checkoff_client,
        sources: sources_client,
        catalog: catalog_client,
        accepted: accepted_client,
        filaments: filament_client,
        jobs: jobs_client,
        web_discovery: runtime.web_discovery,
        review_observer: Some(Arc::new(review_observer)),
        source_uploads: runtime.source_uploads,
        farm: mcp_farm(farm_clients, runtime.farm, settings)?,
    };
    Ok(Some(
        http_metrics.observe(
            auth_router(auth.http, auth_client.clone(), auth.providers, auth.mail)
                .merge(builds)
                .merge(catalog)
                .merge(accepted)
                .merge(handoff)
                .merge(board)
                .merge(history_router(config.clone(), history_client))
                .merge(planning)
                .merge(workflow)
                .merge(diagnostics::router(
                    &owner,
                    policy,
                    admin_files,
                    endpoint,
                    farm_observations,
                    http_metrics.clone(),
                )?)
                .merge(admin)
                .merge(modules)
                .merge(events)
                .merge(checkoff)
                .merge(plates)
                .merge(kit_catalog)
                .merge(path_hints)
                .merge(recipe)
                .merge(kit_import)
                .merge(product_proposal_routes(
                    config,
                    mcp_config(origin, api_key_tenant)?,
                    auth_client,
                    proposal_clients,
                )),
        ),
    ))
}

impl pp_api::mcp::McpReviewObserver for crate::review_observations::SnapshotReviewObserver {
    fn observe(
        &self,
        snapshot: &pp_storage::read_model::Snapshot,
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> Result<pp_storage::read_model::views::ReviewObservations> {
        self.review_observations(snapshot, cancelled)
    }
}

/// Compose completed draft read, write and Accept routers from one
/// `WriterOwner` when the stored rebuild setting is on. Root and `/api/v2`
/// aliases share that client's executor. Returns `None` before creating
/// clients or mounting when the setting is off. Does not cut over production
/// gateway ownership (GRE-593) and does not fall back to Node on Rust failure.
///
/// `origin` is the loopback listener origin. `api_key_tenant` is the configured
/// API-key tenant for draft admission.
pub fn draft_router(
    rebuild: DesktopRebuild,
    owner: &WriterOwner,
    policy: AuthPolicy,
    lifetimes: AuthLifetimes,
    origin: &str,
    api_key_tenant: &str,
    community_manifests: Option<&Path>,
) -> Result<Option<Router>> {
    if !rebuild.enabled() {
        return Ok(None);
    }
    let RebuildHttpClients {
        auth,
        drafts,
        builds: _,
    } = clients(rebuild, owner, policy, lifetimes, community_manifests)?
        .ok_or_else(|| anyhow!("flag on constructs clients"))?;
    Ok(Some(api_draft_router(
        DraftHttpConfig::from_startup(origin, api_key_tenant, Some("1"))?,
        drafts,
        auth,
    )))
}

/// Compose the completed jobs list, read-one, and `/ws/jobs/{id}` router when
/// the stored rebuild setting is on. The listener `origin` is the current
/// bind. A request for another host or origin is refused before subscribe.
/// Returns `None` before creating a jobs client when the setting is off.
/// Owner shutdown closes live sockets through the existing subscription
/// registry. Production gateway cutover stays with GRE-593, and the shutdown
/// drain algorithm stays with GRE-448.
pub fn job_router(
    rebuild: DesktopRebuild,
    owner: &WriterOwner,
    policy: AuthPolicy,
    origin: &str,
    api_key_tenant: &str,
) -> Result<Option<Router>> {
    job_router_with_kit_wake(rebuild, owner, policy, origin, api_key_tenant, None)
}

fn job_router_with_kit_wake(
    rebuild: DesktopRebuild,
    owner: &WriterOwner,
    policy: AuthPolicy,
    origin: &str,
    api_key_tenant: &str,
    kit_wake: Option<Arc<tokio::sync::Notify>>,
) -> Result<Option<Router>> {
    if !rebuild.enabled() {
        return Ok(None);
    }
    let client = owner.jobs(policy)?;
    Ok(Some(jobs_router_with_kit_wake(
        JobsHttpConfig::from_startup(origin, api_key_tenant, Some("1"))?,
        client,
        kit_wake,
    )))
}

/// The single-user auth policy the Rust-only runtime serves.
pub fn desktop_policy() -> AuthPolicy {
    AuthPolicy {
        registration: RegistrationPolicy::FirstAccountOnly,
        first_user: FirstUserTenant::NewUser,
        session_tenant: SessionTenantPolicy::SingleAccountDefault,
    }
}

/// Whole-installation backup create and download (GRE-1371), restore stage
/// and confirmed restore (GRE-1161). The router is empty unless `flag` is
/// exactly `1` or `true`.
pub(crate) fn installation_backup_router(
    owner: &Arc<Mutex<WriterOwner>>,
    origin: &str,
    flag: Option<&str>,
) -> Result<Router> {
    let reads = owner
        .lock()
        .map_err(|_| anyhow!("rebuild owner lock poisoned"))?
        .accepted_reads_with_policy(desktop_policy())?;
    Ok(pp_api::backup::backup_router(
        AdminHttpConfig::from_startup(origin, DESKTOP_TENANT, flag)?,
        Arc::clone(owner),
        reads,
    ))
}

/// The product routes a Rust-only runtime mounts in the gateway: the read
/// routers, the draft routers and the jobs router, all from one owner.
/// `community_manifests` is the bundle's
/// `crate::VerifiedBundle::community_manifests_dir`. Returns `None` before
/// creating any client unless the stored setting is on.
pub fn product_router(
    rebuild: DesktopRebuild,
    owner: Arc<Mutex<WriterOwner>>,
    origin: &str,
    community_manifests: Option<&Path>,
) -> Result<Option<Router>> {
    product_router_with_updates(
        rebuild,
        owner,
        origin,
        community_manifests,
        RuntimeInputs::detached(),
    )
}

pub(crate) fn product_router_with_updates(
    rebuild: DesktopRebuild,
    owner: Arc<Mutex<WriterOwner>>,
    origin: &str,
    community_manifests: Option<&Path>,
    runtime: RuntimeInputs,
) -> Result<Option<Router>> {
    if !rebuild.enabled() {
        return Ok(None);
    }
    let policy = desktop_policy();
    let lifetimes = AuthLifetimes::default();
    let settings = {
        let guard = owner
            .lock()
            .map_err(|_| anyhow!("rebuild owner lock poisoned"))?;
        if runtime.migrate_secrets {
            guard.migrate_stored_secrets()?;
        }
        guard.client()
    };
    let auth = AuthRoutes {
        http: AuthHttpConfig::new(origin, CookieTransport::LoopbackHttp, false, None, false)?
            .with_tenant_feature_toggles()
            .with_modules(settings, DESKTOP_TENANT)
            .with_revocation_notice({
                let revocations = runtime.revocations.clone();
                move || revocations.notify()
            }),
        policy,
        lifetimes,
        providers: ProviderClient::disabled(),
        mail: ResetMailer::disabled(),
    };
    let (drafts, jobs) = {
        let guard = owner
            .lock()
            .map_err(|_| anyhow!("rebuild owner lock poisoned"))?;
        (
            draft_router(
                rebuild,
                &guard,
                policy,
                lifetimes,
                origin,
                DESKTOP_TENANT,
                community_manifests,
            )?,
            job_router_with_kit_wake(
                rebuild,
                &guard,
                policy,
                origin,
                DESKTOP_TENANT,
                runtime.kit_wake.clone(),
            )?,
        )
    };
    let backups = installation_backup_router(&owner, origin, Some("1"))?;
    let http_metrics = runtime.http_metrics.clone();
    let reads = read_router_with_updates(
        rebuild,
        owner,
        auth,
        origin,
        DESKTOP_TENANT,
        community_manifests,
        runtime,
    )?;
    Ok(reads.zip(drafts).zip(jobs).map(|((reads, drafts), jobs)| {
        // The one product-wide fallback (GRE-1419). It sits outside every
        // family's gate, so an unmatched path answers 404 without taking an
        // admission permit or checking Origin or credentials. Setting it
        // here also replaces whichever gated default fallback the merges
        // above happened to keep.
        http_metrics.observe(
            reads
                .merge(drafts)
                .merge(jobs)
                .merge(backups)
                .fallback(|| async { axum::http::StatusCode::NOT_FOUND }),
        )
    }))
}

/// `POST /sources/{id}/upload-files` for the Rust-only runtime, over its one
/// Source upload service (GRE-428). Mounted beside [`product_router`], with
/// the catalog's guard and no fixed body limit.
pub(crate) fn upload_router(
    owner: Arc<Mutex<WriterOwner>>,
    origin: &str,
    uploads: Arc<dyn pp_api::catalog::SourceUploads>,
) -> Result<Router> {
    Ok(pp_api::catalog::admit_upload_routes(
        CatalogHttpConfig::from_startup(origin, DESKTOP_TENANT, desktop_policy(), Some("1"))?,
        owner,
        uploads,
    ))
}

/// API keys route to the default tenant under the single-account policy.
pub(crate) const DESKTOP_TENANT: &str = "default";

fn filaments(
    config: AdminHttpConfig,
    reads: &pp_storage::read_model::ReadClient,
    client: pp_storage::filaments::FilamentClient,
) -> Result<Router> {
    Ok(pp_api::filaments::filament_router(
        config,
        reads.clone(),
        client,
        Arc::new(crate::spoolman::SpoolmanInventory::new()?),
    ))
}

#[cfg(test)]
mod contract_samples;

#[cfg(test)]
mod tests {
    use super::contract_samples::{contract_routes, sample, sample_body};
    use super::*;
    use pp_storage::{Limits, auth::Secret, build_graph::BuildCommand, read_model::Credential};
    use serde_json::{Value, json};
    use std::{
        sync::{Arc, atomic::AtomicBool},
        time::Duration,
    };

    fn lifetimes() -> AuthLifetimes {
        AuthLifetimes::shorter(Duration::from_secs(3600), Some(Duration::from_secs(600))).unwrap()
    }

    fn routes(origin: &str) -> AuthRoutes {
        AuthRoutes {
            http: AuthHttpConfig::new(origin, CookieTransport::LoopbackHttp, false, None, false)
                .unwrap(),
            policy: desktop_policy(),
            lifetimes: lifetimes(),
            providers: ProviderClient::disabled(),
            mail: ResetMailer::disabled(),
        }
    }

    fn owner() -> (WriterOwner, std::path::PathBuf) {
        let directory = std::env::temp_dir().join(format!(
            "pp-rebuild-api-{}",
            hex::encode(rand::random::<[u8; 8]>())
        ));
        (
            WriterOwner::open(&directory, Limits::default()).unwrap().0,
            directory,
        )
    }

    /// The flag-on client bundle over `owner` with the desktop policy.
    fn enabled_clients(owner: &WriterOwner) -> RebuildHttpClients {
        clients(
            DesktopRebuild::from_value(Some("1")),
            owner,
            desktop_policy(),
            lifetimes(),
            None,
        )
        .unwrap()
        .expect("flag on constructs clients")
    }

    /// A fresh writer plus a loopback listener and its origin.
    async fn bound() -> (
        WriterOwner,
        std::path::PathBuf,
        tokio::net::TcpListener,
        String,
    ) {
        let (owner, directory) = owner();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        (owner, directory, listener, origin)
    }

    #[test]
    fn runtime_setting_off_registers_no_routes() {
        let (owner, directory) = owner();
        for value in [None, Some("0"), Some("false"), Some("TRUE")] {
            let rebuild = DesktopRebuild::from_value(value);
            assert!(
                router(rebuild, &owner, routes("http://127.0.0.1:9"))
                    .unwrap()
                    .is_none(),
                "{value:?}"
            );
        }
        owner.shutdown().unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    /// S0-02: with the feature on and `PP_DESKTOP_REBUILD` unset, no Rust
    /// product route answers. Every mount entry point returns no router.
    #[test]
    fn s0_02_switch_unset_mounts_no_rust_product_route() {
        let origin = "http://127.0.0.1:9";
        let rebuild = DesktopRebuild::from_value(None);
        assert!(!rebuild.enabled());
        let (owner, directory) = owner();
        assert!(router(rebuild, &owner, routes(origin)).unwrap().is_none());
        assert!(
            draft_router(
                rebuild,
                &owner,
                desktop_policy(),
                lifetimes(),
                origin,
                "default",
                None
            )
            .unwrap()
            .is_none()
        );
        assert!(
            job_router(rebuild, &owner, desktop_policy(), origin, "default")
                .unwrap()
                .is_none()
        );
        let owner = Arc::new(Mutex::new(owner));
        assert!(
            read_router(
                rebuild,
                Arc::clone(&owner),
                routes(origin),
                origin,
                "default",
                None
            )
            .unwrap()
            .is_none()
        );
        let owner = Arc::into_inner(owner).unwrap().into_inner().unwrap();
        owner.shutdown().unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn application_host_flag_off_constructs_no_rebuild_clients() {
        let (owner, directory) = owner();
        for value in [None, Some("0"), Some("false"), Some("TRUE")] {
            assert!(
                clients(
                    DesktopRebuild::from_value(value),
                    &owner,
                    desktop_policy(),
                    lifetimes(),
                    None,
                )
                .unwrap()
                .is_none(),
                "{value:?}"
            );
        }
        owner.shutdown().unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    /// GRE-1056: `clients` reads Sources with the community manifests root it
    /// was given and Node's filesystem policy for the auth policy.
    #[test]
    fn ticket_t_10_draftreads_clients_wire_manifests_and_filesystem_policy() {
        let (owner, directory) = owner();
        // ast-grep-ignore: no-writer-family-literal -- A test path for the read-only community manifests root.
        let manifests = directory.join("bundle/data/manifests");
        let reads = source_reads(&owner, desktop_policy(), Some(&manifests)).unwrap();
        assert_eq!(reads.community_manifests(), Some(manifests.as_path()));
        assert_eq!(
            reads.filesystem_policy(),
            SourceFilesystemPolicy::TrustedSingleUser
        );
        let multi_user = AuthPolicy {
            session_tenant: SessionTenantPolicy::AccountTenant,
            ..desktop_policy()
        };
        let reads = source_reads(&owner, multi_user, None).unwrap();
        assert_eq!(reads.community_manifests(), None);
        assert_eq!(reads.filesystem_policy(), SourceFilesystemPolicy::Isolated);
        owner.shutdown().unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    /// T-10-draftreads (GRE-1052): production draft clients read Sources, so
    /// recompute reaches authentication instead of refusing for missing reads.
    #[test]
    fn ticket_t_10_draftreads_production_clients_read_sources() {
        let (owner, directory) = owner();
        let bundle = enabled_clients(&owner);
        let refused = bundle
            .drafts
            .recompute(
                Credential::Session(Secret::new("not-a-session".into())),
                pp_storage::working_drafts::PositiveId::new(1).unwrap(),
                pp_storage::working_drafts::RecomputeRequest::new("draftreads", true).unwrap(),
                Arc::new(AtomicBool::new(false)),
                Duration::from_secs(2),
            )
            .unwrap_err()
            .to_string();
        assert!(
            refused.contains("Authentication required") || refused.contains("Invalid session"),
            "{refused}"
        );
        bundle.close();
        owner.shutdown().unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn application_host_closes_owned_clients() {
        let (owner, directory) = owner();
        let bundle = enabled_clients(&owner);
        // Policy-backed Build client refuses a missing session (not LocalOwner).
        let refused = bundle
            .builds
            .execute(
                Credential::Session(Secret::new("not-a-session".into())),
                BuildCommand::List,
                Arc::new(AtomicBool::new(false)),
                Duration::from_secs(2),
            )
            .unwrap_err();
        let message = refused.to_string();
        assert!(
            message.contains("Authentication required") || message.contains("Invalid session"),
            "{message}"
        );
        bundle.close();
        owner.shutdown().unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    /// Serves `router` on `listener`; `Serving::stop` returns once no connection
    /// holds the router, so the owner can then be taken back.
    fn serve(listener: tokio::net::TcpListener, router: axum::Router) -> pp_api::serving::Serving {
        pp_api::serving::Serving::start(listener, router)
    }

    /// Registers the first account and returns its session cookie.
    async fn session(client: &reqwest::Client, origin: &str, email: &str) -> String {
        let registered = client
            .post(format!("{origin}/auth/register"))
            .header("Origin", origin)
            .json(&json!({"email": email, "password": "password-1234"}))
            .send()
            .await
            .unwrap();
        assert_eq!(registered.status(), 200);
        let cookie = registered.headers()["set-cookie"].to_str().unwrap();
        cookie.split(';').next().unwrap().to_owned()
    }

    /// A second session for the account `session` registered.
    async fn sign_in(client: &reqwest::Client, origin: &str) -> String {
        let body = Some(sample("signIn"));
        let request = contract_request(client, origin, ("POST", "/auth/login"), &[], None, body);
        let signed_in = request.send().await.unwrap();
        assert_eq!(signed_in.status(), 200);
        let cookie = signed_in.headers()["set-cookie"].to_str().unwrap();
        cookie.split(';').next().unwrap().to_owned()
    }

    /// The single owner already exists, so a second register is refused by its
    /// handler, which still shows the route runs. The auth guard's own 403s (origin,
    /// host, loopback) carry other details and do not count.
    fn owner_exists(
        route: &pp_api::client_contract::ClientRoute,
        status: u16,
        body: &Value,
    ) -> bool {
        route.path == "/auth/register"
            && status == 403
            && body["detail"] == pp_storage::auth::AuthFailure::SingleAccountExists.to_string()
    }

    /// One request to the composed routers, with the route's required
    /// headers, an optional session cookie and an optional JSON body.
    fn contract_request(
        client: &reqwest::Client,
        origin: &str,
        (method, path): (&str, &str),
        headers: &[&str],
        cookie: Option<&str>,
        body: Option<Value>,
    ) -> reqwest::RequestBuilder {
        let mut request = client
            .request(method.parse().unwrap(), format!("{origin}{path}"))
            .header("Origin", origin);
        for header in headers {
            request = request.header(*header, "client-contract");
        }
        if let Some(cookie) = cookie {
            request = request.header("Cookie", cookie);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        request
    }

    /// Every `pp_api::client_contract::CLIENT_ROUTES` entry, which generates
    /// `web/packages/rust-client`, is registered on the composed routers with
    /// its stated method and authentication.
    struct NoObservations;

    impl pp_api::farm::FarmObservations for NoObservations {
        fn observe(
            &self,
            _: &pp_storage::read_model::farm::PrinterIntegration,
        ) -> pp_storage::read_model::farm::Observation {
            pp_storage::read_model::farm::Observation::Unavailable
        }
    }

    /// Send queue checks for the contract test. No sample reaches them: the
    /// sample ids name no queue item and Add gets no form.
    struct NoTargets;

    impl pp_api::send_queue::SendTargets for NoTargets {
        fn prepare(&self, _: &Value, _: bool) -> pp_api::send_queue::Prepared {
            unreachable!("no sample item is sendable")
        }
        fn host(&self, _: &str) -> Result<String, (axum::http::StatusCode, String)> {
            unreachable!("no sample form is read")
        }
        fn stage(&self, _: &str, _: &[u8]) -> std::io::Result<String> {
            unreachable!("no sample form is read")
        }
        fn dispatched(&self) {}
        fn discard(&self, _: &Value) {}
    }

    /// The farm read, the printer-host routes and the send queue writes, which
    /// the runtime mounts beside the status watchers; the TLS pin routes are
    /// among them. The send checks never observe or send.
    fn farm_and_host_routes(owner: &WriterOwner, origin: &str) -> Router {
        let (settings, policy) = (owner.client(), desktop_policy());
        let accepted = AcceptedHttpConfig::from_startup(origin, "default", Some("1")).unwrap();
        let farm = pp_api::farm::farm_router(
            accepted,
            owner.farm_reads(policy).unwrap(),
            Arc::new(NoObservations),
        );
        let reads = owner.accepted_reads_with_policy(policy).unwrap();
        let config = AdminHttpConfig::from_startup(origin, "default", Some("1")).unwrap();
        let hosts = crate::printer_host::StoredPrinterHosts::new(
            settings.clone(),
            HostReads::new().unwrap(),
            crate::printer_host::home_assistant::CheckedHaTransport::new().unwrap(),
        );
        let snapshots = settings.print_file_snapshots();
        let sends = pp_api::send_queue::send_queue_router(
            AcceptedHttpConfig::from_startup(origin, "default", Some("1")).unwrap(),
            owner.send_queue(policy).unwrap(),
            reads.clone(),
            Arc::new(NoTargets),
        );
        farm.merge(sends)
            .merge(pp_api::printer_host::printer_host_router(
                config,
                reads,
                Arc::new(hosts),
                snapshots,
            ))
    }

    /// Whether an anonymous request got the answer the route's stated auth predicts.
    fn answers_without_credential(
        route: &pp_api::client_contract::ClientRoute,
        status: u16,
        body: &Value,
    ) -> bool {
        match route.auth {
            pp_api::client_contract::ClientAuth::Credential => status == 401,
            pp_api::client_contract::ClientAuth::None => {
                status == 200
                    || owner_exists(route, status, body)
                    || invalid_reset(route, status, body)
                    || refused_pairing(route, status, body)
            }
        }
    }

    /// A 200, or a refusal only the route's own handler gives for the sample
    /// request.
    fn reached_handler(
        route: &pp_api::client_contract::ClientRoute,
        status: u16,
        body: &Value,
    ) -> bool {
        // A manual burst names an Accepted Plan basis no stored Build has.
        let stale = status == 409 && body["detail"] == "Accepted Plan changed; reload and retry";
        // A draft header save on a Build with no layers can prepare no draft.
        let no_layers = status == 422 && body["code"] == "no_layers";
        // Add to queue reads only a multipart form.
        let no_form =
            status == 415 && body["detail"] == "Send the print file as multipart/form-data";
        let bambu_disabled = route.name == "stageBambuConnect"
            && status == 403
            && body["detail"] == "Bambu Connect is disabled for this Build";
        // A Source ZIP upload answers 202 once the import is recorded. The
        // sample names no Source and sends no multipart body, so the handler
        // refuses before that: unknown Source, missing length, or not a form.
        let upload = route.name == "uploadSourceZip"
            && (status == 202
                || (status == 404 && body["detail"] == "Source not found")
                || (status == 411 && body["detail"] == "Content-Length is required")
                || (status == 400 && body["detail"] == "Expected a multipart/form-data body"));
        // POST /jobs/sync answers 202 with the job to follow.
        let sync_accepted =
            status == 202 && body["job_id"].as_str().is_some_and(|id| !id.is_empty());
        // The branch-list sample omits ?url=, so the handler answers before GitHub.
        let branch_list = status == 400 && body["detail"] == "url query parameter is required";
        // The STEP part-tree sample omits ?path=, so the handler answers before storage.
        let step_part_tree = route.name == "readStepPartTree"
            && status == 400
            && body["code"] == pp_api::source_files::code::PATH_REQUIRED;
        // The contract installation has no ownership marker, and the sample
        // restore names no stage.
        let restore = (route.name == "stageInstallationRestore"
            && ((status == 409 && body["detail"] == "Restore needs a Rust-owned installation")
                || (status == 411 && body["detail"] == "Content-Length is required")))
            || (route.name == "restoreInstallation"
                && status == 400
                && body["detail"] == "Restore confirmation does not match");
        // Duplicating the contract Build answers 201 with the new experiment.
        let duplicated = route.name == "duplicateBuild"
            && status == 201
            && body["parent_build_id"].as_i64().is_some();
        // Promoting the non-experiment contract Build answers 409 not_an_experiment.
        let promoted_non_experiment =
            route.name == "promoteBuild" && status == 409 && body["code"] == "not_an_experiment";
        let missing_refresh_draft =
            route.name == "refreshDraft" && status == 409 && body["code"] == "draft_changed";
        let missing_proposed_draft = route.name == "stageDraftProposal"
            && status == 409
            && body["detail"] == "Selected Working Plan not found";
        status == 200
            || duplicated
            || promoted_non_experiment
            || missing_refresh_draft
            || missing_proposed_draft
            || handler_not_found(status, body)
            || stale
            || no_layers
            || no_form
            || bambu_disabled
            || upload
            || sync_accepted
            || branch_list
            || step_part_tree
            || restore
            || owner_exists(route, status, body)
            || invalid_reset(route, status, body)
            || refused_pairing(route, status, body)
            || (route.name == "createPairingCode" && status == 201)
    }

    /// The sample pairing code is malformed, so redemption is refused.
    fn refused_pairing(
        route: &pp_api::client_contract::ClientRoute,
        status: u16,
        body: &Value,
    ) -> bool {
        route.name == "redeemPairingCode"
            && status == 401
            && body["detail"] == "Invalid or expired pairing code"
    }

    fn invalid_reset(
        route: &pp_api::client_contract::ClientRoute,
        status: u16,
        body: &Value,
    ) -> bool {
        route.name == "redeemPasswordReset" && status == 400 && body["code"] == "reset_link_invalid"
    }

    /// The sample bodies name no stored draft, snapshot, link, burst, History entry,
    /// print, proposal, queue item or Source to set as a Build's base, so those
    /// handlers answer their own 404 with a code or detail.
    fn handler_not_found(status: u16, body: &Value) -> bool {
        const CODES: [&str; 9] = [
            "integration_not_found",
            "printer_not_found",
            "draft_not_found",
            "snapshot_not_found",
            "farm_log_entry_not_found",
            "print_not_found",
            "source_not_found",
            "deduction_not_found",
            "stack_preset_not_found",
        ];
        const DETAILS: [&str; 9] = [
            "beds[0]: Checkoff link not found",
            "Device not found",
            "Project not found",
            "Checkoff burst not found",
            "History entry not found",
            "Unattributed print not found",
            "Job not found",
            "Queue item not found",
            "Proposal not found",
        ];
        status == 404
            && (CODES.iter().any(|code| body["code"] == *code)
                || DETAILS.iter().any(|detail| body["detail"] == *detail))
    }

    /// Upload checks for the contract test. The sample names no Source, so
    /// `upload` is not called; it still drains parts if a later sample does.
    struct NoUploads;

    impl pp_api::catalog::SourceUploads for NoUploads {
        fn check_space(
            &self,
            _: pp_storage::catalog::Credentials,
            _: u64,
        ) -> Result<(), pp_api::catalog::UploadFailure> {
            Ok(())
        }
        fn closing(&self) -> bool {
            false
        }
        fn upload(
            &self,
            _: pp_storage::catalog::Credentials,
            _: i64,
            _: pp_api::catalog::UploadKind,
            _: u64,
            files: pp_api::catalog::UploadParts,
        ) -> Result<String, pp_api::catalog::UploadFailure> {
            for part in files {
                part.map_err(|_| pp_api::catalog::UploadFailure::Failed)?;
            }
            Ok("job-contract".into())
        }
    }

    #[tokio::test]
    async fn client_routes_match_registrations() {
        let (owner, directory, listener, origin) = bound().await;
        let rebuild = DesktopRebuild::from_value(Some("1"));
        let (policy, lifetimes) = (desktop_policy(), lifetimes());
        let drafts = draft_router(rebuild, &owner, policy, lifetimes, &origin, "default", None);
        let jobs = job_router(rebuild, &owner, policy, &origin, "default");
        let owner = Arc::new(std::sync::Mutex::new(owner));
        let reads = read_router_with_updates(
            rebuild,
            Arc::clone(&owner),
            routes(&origin),
            &origin,
            "default",
            None,
            RuntimeInputs {
                local_desktop: true,
                ..RuntimeInputs::detached()
            },
        );
        let farm = farm_and_host_routes(&owner.lock().unwrap(), &origin);
        let uploads = upload_router(Arc::clone(&owner), &origin, Arc::new(NoUploads)).unwrap();
        let backups = installation_backup_router(&owner, &origin, Some("1")).unwrap();
        let mut server = serve(
            listener,
            reads
                .unwrap()
                .unwrap()
                .merge(drafts.unwrap().unwrap())
                .merge(jobs.unwrap().unwrap())
                .merge(farm)
                .merge(uploads)
                .merge(backups),
        );
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let send = |method: &str, path: &str, headers: &[&str], cookie: Option<&str>, body| {
            contract_request(&client, &origin, (method, path), headers, cookie, body).send()
        };
        let cookie = session(&client, &origin, "client@example.com").await;
        let created = send(
            "POST",
            "/api/v2/plans",
            &[],
            Some(&cookie),
            Some(json!({"name": "Client contract"})),
        );
        let created: Value = created.await.unwrap().json().await.unwrap();
        let build = created["id"]
            .as_i64()
            .expect("created Build id")
            .to_string();
        // An unregistered path answers 404 with no body; a registered one
        // answers from its handler.
        let unregistered = send(
            "GET",
            &format!("/api/v2/plans/{build}/nope"),
            &[],
            Some(&cookie),
            None,
        );
        let unregistered = unregistered.await.unwrap();
        assert_eq!(unregistered.status(), 404);
        assert_eq!(unregistered.text().await.unwrap(), "");
        // Sign-out revokes the session it is sent with, so it gets its own.
        let spare = sign_in(&client, &origin).await;
        for route in contract_routes() {
            let path = route
                .path
                .replace("{id}", &build)
                .replace("{draft_id}", "1")
                .replace("{snapshot_id}", "1")
                .replace("{module}", "orders");
            let body = sample_body(route);
            let anonymous = send(route.method, &path, route.headers, None, body.clone())
                .await
                .unwrap();
            let anonymous_status = anonymous.status().as_u16();
            let anonymous_body: Value = anonymous.json().await.unwrap_or(Value::Null);
            assert!(
                answers_without_credential(route, anonymous_status, &anonymous_body),
                "{} {path} without credentials: {anonymous_status} {anonymous_body}",
                route.method
            );
            let credential = if route.path == "/auth/logout" {
                &spare
            } else {
                &cookie
            };
            let response = send(route.method, &path, route.headers, Some(credential), body)
                .await
                .unwrap();
            let status = response.status().as_u16();
            let body: Value = response.json().await.unwrap_or(Value::Null);
            assert!(
                reached_handler(route, status, &body),
                "{} {path}: {status} {body}",
                route.method
            );
        }
        server.stop().await.unwrap();
        let owner = Arc::into_inner(owner).expect("routers dropped");
        owner.into_inner().unwrap().shutdown().unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn runtime_setting_on_serves_auth_through_the_rebuild_client() {
        let (owner, directory, listener, origin) = bound().await;
        let router = router(
            DesktopRebuild::from_value(Some("1")),
            &owner,
            routes(&origin),
        )
        .unwrap()
        .unwrap();
        let mut server = serve(listener, router);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        // `/auth/status` says only whether the owner account is still missing.
        let status = || async {
            let response = client
                .get(format!("{origin}/auth/status"))
                .header("Origin", &origin)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 200);
            response.json::<Value>().await.unwrap()
        };
        assert_eq!(status().await, json!({"setup_required": true}));
        let cookie = session(&client, &origin, "rebuild@example.com").await;
        assert_eq!(status().await, json!({"setup_required": false}));
        // A register the auth guard refuses (foreign Origin) is never read as the
        // handler's owner-exists answer; one that reaches the handler is.
        let register = pp_api::client_contract::CLIENT_ROUTES
            .iter()
            .find(|route| route.name == "registerOwner")
            .unwrap();
        for (sent_origin, handled) in [("http://other.invalid", false), (origin.as_str(), true)] {
            let refused = client
                .post(format!("{origin}/auth/register"))
                .header("Origin", sent_origin)
                .json(&sample("registerOwner"))
                .send()
                .await
                .unwrap();
            let refused_status = refused.status().as_u16();
            let body: Value = refused.json().await.unwrap_or(Value::Null);
            assert_eq!(refused_status, 403, "{sent_origin}: {body}");
            assert_eq!(
                owner_exists(register, refused_status, &body),
                handled,
                "{sent_origin}: {body}"
            );
        }
        let me: Value = client
            .get(format!("{origin}/auth/me"))
            .header("Origin", &origin)
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(me["user"]["email"], "rebuild@example.com");
        let key = client
            .post(format!("{origin}/settings/api-keys"))
            .header("Origin", &origin)
            .header("Cookie", &cookie)
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(key.status(), 201);
        let key: Value = key.json().await.unwrap();
        // Only the rebuild client's lifetimes give API keys an expiry.
        assert!(key["expiresAt"].is_string(), "{key}");
        // Signing out leaves the account, so setup stays done.
        let out = client
            .post(format!("{origin}/auth/logout"))
            .header("Origin", &origin)
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(out.status(), 200);
        assert_eq!(status().await, json!({"setup_required": false}));
        server.stop().await.unwrap();
        owner.shutdown().unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn product_router_with_updates_and_read_router_complete_without_deadlock() {
        let (owner, directory) = owner();
        let owner = Arc::new(Mutex::new(owner));
        let rebuild = DesktopRebuild::from_value(Some("1"));
        let origin = "http://127.0.0.1:9";
        let product = product_router_with_updates(
            rebuild,
            Arc::clone(&owner),
            origin,
            None,
            RuntimeInputs::detached(),
        )
        .unwrap();
        assert!(product.is_some());
        drop(product);
        let reads = read_router_with_updates(
            rebuild,
            Arc::clone(&owner),
            routes(origin),
            origin,
            DESKTOP_TENANT,
            None,
            RuntimeInputs::detached(),
        )
        .unwrap();
        assert!(reads.is_some());
        drop(reads);
        let owner = Arc::into_inner(owner).expect("routers dropped");
        owner.into_inner().unwrap().shutdown().unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn product_router_metrics_counts_requests_once_without_double_counting() {
        let (owner, directory, listener, origin) = bound().await;
        let owner = Arc::new(Mutex::new(owner));
        let router = product_router_with_updates(
            DesktopRebuild::from_value(Some("1")),
            Arc::clone(&owner),
            &origin,
            None,
            RuntimeInputs::detached(),
        )
        .unwrap()
        .unwrap();
        let mut server = serve(listener, router);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        let cookie = session(&client, &origin, "metrics@example.com").await;
        let status = client
            .get(format!("{origin}/auth/status"))
            .header("Origin", &origin)
            .send()
            .await
            .unwrap();
        assert_eq!(status.status(), 200);
        let plans = client
            .get(format!("{origin}/api/v2/plans"))
            .header("Origin", &origin)
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(plans.status(), 200);

        for path in ["/metrics", "/api/v1/metrics"] {
            let response = client
                .get(format!("{origin}{path}"))
                .header("Origin", &origin)
                .header("Cookie", &cookie)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 200, "{path}");
            let body = response.text().await.unwrap();
            assert!(body.contains("http_requests_total 3\n"), "{path}: {body}");
            assert!(body.contains("http_success_total 3\n"), "{path}: {body}");
            assert!(body.contains("http_errors_total 0\n"), "{path}: {body}");
            assert!(body.contains("http_error_rate 0.0000\n"), "{path}: {body}");
        }

        let missing = client
            .get(format!("{origin}/api/v2/does-not-exist"))
            .header("Origin", &origin)
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), 404);

        let after_error = client
            .get(format!("{origin}/metrics"))
            .header("Origin", &origin)
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(
            after_error.contains("http_requests_total 4\n"),
            "{after_error}"
        );
        assert!(
            after_error.contains("http_errors_total 1\n"),
            "{after_error}"
        );
        assert!(
            after_error.contains("http_error_rate 0.2500\n"),
            "{after_error}"
        );

        server.stop().await.unwrap();
        let owner = Arc::into_inner(owner).expect("server dropped");
        owner.into_inner().unwrap().shutdown().unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn ticket_t_35_first_run_http_returns_fresh_for_new_folder() {
        let (owner, directory, listener, origin) = bound().await;
        let owner = Arc::new(Mutex::new(owner));
        let router = product_router_with_updates(
            DesktopRebuild::from_value(Some("1")),
            Arc::clone(&owner),
            &origin,
            None,
            RuntimeInputs::detached(),
        )
        .unwrap()
        .unwrap();
        let mut server = serve(listener, router);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        let unauthenticated = client
            .get(format!("{origin}/api/v2/first-run"))
            .header("Origin", &origin)
            .send()
            .await
            .unwrap();
        assert_eq!(unauthenticated.status(), 401);

        let cookie = session(&client, &origin, "first-run-fresh@example.com").await;
        let response = client
            .get(format!("{origin}/api/v2/first-run"))
            .header("Origin", &origin)
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(
            response
                .headers()
                .get(reqwest::header::CACHE_CONTROL)
                .and_then(|value| value.to_str().ok()),
            Some("private, no-store")
        );
        let body: Value = response.json().await.unwrap();
        assert_eq!(
            body,
            json!({
                "data_state": "fresh",
                "import_summary": null,
                "sharing_off": true,
                "explicit_listener": false,
            })
        );

        server.stop().await.unwrap();
        let owner = Arc::into_inner(owner).expect("server dropped");
        owner.into_inner().unwrap().shutdown().unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn ticket_t_35_first_run_http_returns_imported_summary_with_explicit_listener() {
        let node = pp_testkit::Installation::create(pp_testkit::Fixture::NodeSchema34).unwrap();
        pp_testkit::node_installation::populate(node.path()).unwrap();
        rusqlite::Connection::open(node.database_path())
            .unwrap()
            .execute("DELETE FROM users", [])
            .unwrap();
        let parent = pp_testkit::Installation::create(pp_testkit::Fixture::Empty).unwrap();
        let destination = parent.path().join("imported");
        let attempt = crate::first_run::import_node(node.path(), &destination);
        let crate::first_run::AttemptResult::Imported(report) = attempt.result else {
            panic!("import failed: {}", attempt.result);
        };

        let owner = Arc::new(Mutex::new(
            WriterOwner::open(&destination, Limits::default())
                .unwrap()
                .0,
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let router = product_router_with_updates(
            DesktopRebuild::from_value(Some("1")),
            Arc::clone(&owner),
            &origin,
            None,
            RuntimeInputs {
                server: ServerOptions {
                    update_checks: false,
                    explicit_listener: true,
                },
                ..RuntimeInputs::detached()
            },
        )
        .unwrap()
        .unwrap();
        let mut server = serve(listener, router);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        let cookie = session(&client, &origin, "first-run-imported@example.com").await;
        let response = client
            .get(format!("{origin}/api/v2/first-run"))
            .header("Origin", &origin)
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(
            response
                .headers()
                .get(reqwest::header::CACHE_CONTROL)
                .and_then(|value| value.to_str().ok()),
            Some("private, no-store")
        );
        let body: Value = response.json().await.unwrap();
        assert_eq!(
            body,
            json!({
                "data_state": "imported",
                "import_summary": {
                    "complete": report.complete,
                    "source_schema": report.source_schema,
                    "schema": report.schema,
                    "builds": report.builds,
                    "sources": report.sources,
                    "printers": report.printers,
                    "unmatched_prints": report.unmatched_prints,
                    "rebased_sources": report.rebased_sources,
                    "sources_outside": report.sources_outside,
                    "sources_missing": report.sources_missing,
                    "verified_tables": report.verified_tables,
                    "verified_rows": report.verified_rows,
                    "files": report.files,
                    "bytes": report.bytes,
                },
                "sharing_off": true,
                "explicit_listener": true,
            })
        );

        server.stop().await.unwrap();
        let owner = Arc::into_inner(owner).expect("server dropped");
        owner.into_inner().unwrap().shutdown().unwrap();
    }

    #[tokio::test]
    async fn ticket_t_35_first_run_http_returns_500_for_corrupted_or_symlinked_report() {
        let (owner, directory, listener, origin) = bound().await;
        let owner = Arc::new(Mutex::new(owner));
        let router = product_router_with_updates(
            DesktopRebuild::from_value(Some("1")),
            Arc::clone(&owner),
            &origin,
            None,
            RuntimeInputs::detached(),
        )
        .unwrap()
        .unwrap();
        let mut server = serve(listener, router);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let cookie = session(&client, &origin, "first-run-corrupt@example.com").await;

        let report_path = directory.join(crate::node_import::REPORT_FILE);
        std::fs::write(&report_path, b"{not json").unwrap();
        let response = client
            .get(format!("{origin}/api/v2/first-run"))
            .header("Origin", &origin)
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 500);
        assert_eq!(
            response
                .headers()
                .get(reqwest::header::CACHE_CONTROL)
                .and_then(|value| value.to_str().ok()),
            Some("private, no-store")
        );
        let text = response.text().await.unwrap();
        assert!(!text.contains('/') && !text.contains('\\'), "{text}");
        let body: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(body["code"], "first_run_unavailable");
        assert_eq!(body["detail"], "Could not inspect first-run status");

        #[cfg(unix)]
        {
            std::fs::remove_file(&report_path).unwrap();
            let target_dir = pp_testkit::Installation::create(pp_testkit::Fixture::Empty).unwrap();
            let target = target_dir.path().join("real-report.json");
            std::fs::write(
                &target,
                json!({
                    "complete": true,
                    "source_schema": 34,
                    "schema": 51,
                    "builds": 1,
                    "sources": 1,
                    "printers": 0,
                    "unmatched_prints": 0,
                    "rebased_sources": 1,
                    "sources_outside": 0,
                    "sources_missing": 0,
                    "verified_tables": 1,
                    "verified_rows": 1,
                    "files": 1,
                    "bytes": 1,
                })
                .to_string(),
            )
            .unwrap();
            std::os::unix::fs::symlink(&target, &report_path).unwrap();
            let response = client
                .get(format!("{origin}/api/v2/first-run"))
                .header("Origin", &origin)
                .header("Cookie", &cookie)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 500);
            let text = response.text().await.unwrap();
            assert!(!text.contains('/') && !text.contains('\\'), "{text}");
            let body: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(body["code"], "first_run_unavailable");
        }

        server.stop().await.unwrap();
        let owner = Arc::into_inner(owner).expect("server dropped");
        owner.into_inner().unwrap().shutdown().unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn selection_launcher_keeps_update_checks_off_and_server_turns_them_on() {
        let farm = crate::printer_status::LateFarm::default();
        let launcher = RuntimeInputs::running(crate::Selection::Launcher, &farm).unwrap();
        assert!(!launcher.server.update_checks);
        assert!(!launcher.server.explicit_listener);
        assert!(launcher.local_desktop);
        for listen in [None, Some("0.0.0.0:4173".parse().unwrap())] {
            let server = RuntimeInputs::running(crate::Selection::Server(listen), &farm).unwrap();
            assert!(server.server.update_checks, "{listen:?}");
            assert_eq!(server.server.explicit_listener, listen.is_some());
            assert!(!server.local_desktop, "{listen:?}");
        }
    }

    /// The launcher's product routes answer update checks as off, with no
    /// outbound request, whatever the process environment says.
    #[tokio::test]
    async fn selection_launcher_product_router_answers_update_check_off() {
        let (owner, directory, listener, origin) = bound().await;
        let owner = Arc::new(Mutex::new(owner));
        let farm = crate::printer_status::LateFarm::default();
        let router = product_router_with_updates(
            DesktopRebuild::from_value(Some("1")),
            Arc::clone(&owner),
            &origin,
            None,
            RuntimeInputs::running(crate::Selection::Launcher, &farm).unwrap(),
        )
        .unwrap()
        .unwrap();
        let mut server = serve(listener, router);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let cookie = session(&client, &origin, "launcher-updates@example.com").await;
        for path in [
            "/settings/update-check?refresh=1",
            "/api/v1/settings/update-check?refresh=1",
        ] {
            let response = client
                .get(format!("{origin}{path}"))
                .header("Origin", &origin)
                .header("Cookie", &cookie)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 200, "{path}");
            let body: Value = response.json().await.unwrap();
            assert_eq!(body["enabled"], false, "{path}");
            assert!(body["checked_at"].is_null(), "{path}");
            assert!(body["latest_version"].is_null(), "{path}");
        }
        server.stop().await.unwrap();
        let owner = Arc::into_inner(owner).expect("server dropped");
        owner.into_inner().unwrap().shutdown().unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    /// GRE-1419: the composed product router has one fallback, outside every
    /// gate. Unmatched paths answer a bare 404 with no credential, without
    /// Origin on an unsafe method, or with a foreign Origin; registered
    /// routes keep their own credential, Origin and problem contracts.
    #[tokio::test]
    async fn product_router_fallback_answers_unmatched_paths_outside_every_gate() {
        let (owner, directory, listener, origin) = bound().await;
        let owner = Arc::new(Mutex::new(owner));
        let router = product_router_with_updates(
            DesktopRebuild::from_value(Some("1")),
            Arc::clone(&owner),
            &origin,
            None,
            RuntimeInputs::detached(),
        )
        .unwrap()
        .unwrap();
        let mut server = serve(listener, router);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let foreign = "http://attacker.example";
        let send = |method: reqwest::Method, path: &str, origin_header: Option<&str>| {
            let request = client.request(method, format!("{origin}{path}"));
            match origin_header {
                Some(value) => request.header("Origin", value),
                None => request,
            }
        };
        let unmatched = [
            (reqwest::Method::GET, "/no-such-route", None),
            (
                reqwest::Method::GET,
                "/api/v1/no-such-route",
                Some(origin.as_str()),
            ),
            (reqwest::Method::POST, "/settings/no-such-route", None),
            (
                reqwest::Method::POST,
                "/api/v2/no-such-route",
                Some(foreign),
            ),
            (
                reqwest::Method::DELETE,
                "/help/workflow/extra",
                Some(foreign),
            ),
            (
                reqwest::Method::PUT,
                "/api/v1/settings/update-check/extra",
                None,
            ),
        ];
        for (method, path, origin_header) in unmatched.clone() {
            let response = send(method.clone(), path, origin_header)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 404, "{method} {path}");
            assert!(
                response.headers().get("content-type").is_none(),
                "{method} {path}"
            );
            assert!(
                response.bytes().await.unwrap().is_empty(),
                "{method} {path}"
            );
        }

        let registered = [
            (
                reqwest::Method::GET,
                "/help/workflow",
                Some(origin.as_str()),
                401,
            ),
            (
                reqwest::Method::GET,
                "/settings/update-check",
                Some(origin.as_str()),
                401,
            ),
            (
                reqwest::Method::GET,
                "/settings/printer-plan-bindings",
                Some(foreign),
                403,
            ),
            (
                reqwest::Method::GET,
                "/filaments/custom",
                Some(origin.as_str()),
                401,
            ),
            (
                reqwest::Method::GET,
                "/api/v2/plans",
                Some(origin.as_str()),
                401,
            ),
        ];
        for (method, path, origin_header, expected) in registered {
            let response = send(method.clone(), path, origin_header)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), expected, "{method} {path}");
            assert_eq!(
                response.headers()["content-type"],
                "application/problem+json",
                "{method} {path}"
            );
        }

        let cookie = session(&client, &origin, "fallback@example.com").await;
        for (method, path, origin_header) in unmatched {
            let response = send(method.clone(), path, origin_header)
                .header("Cookie", &cookie)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 404, "{method} {path}");
        }
        for (method, path, origin_header, expected) in [
            (
                reqwest::Method::PUT,
                "/settings/printer-plan-bindings",
                None,
                403,
            ),
            (
                reqwest::Method::GET,
                "/help/workflow",
                Some(origin.as_str()),
                200,
            ),
            (
                reqwest::Method::GET,
                "/settings/update-check",
                Some(origin.as_str()),
                200,
            ),
        ] {
            let response = send(method.clone(), path, origin_header)
                .header("Cookie", &cookie)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), expected, "{method} {path}");
        }

        server.stop().await.unwrap();
        let owner = Arc::into_inner(owner).expect("server dropped");
        owner.into_inner().unwrap().shutdown().unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }
}
