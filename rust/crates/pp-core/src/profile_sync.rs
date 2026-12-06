//! Rust-only profile sync (GRE-437): the `pp-services` watcher manager, the
//! `pp-storage` profile writes and the `/ws/profile-sync` hub, composed once.
//! Roots and rules: `docs/gre-437-profile-sync.md`.

use crate::rebuild_api::{DESKTOP_TENANT, desktop_policy};
use anyhow::{Context, Result};
use axum::Router;
use pp_api::{
    accepted::AcceptedHttpConfig,
    profile_sync::{ProfileSyncHub, profile_sync_router},
};
use pp_services::directories::{
    DEFAULT_POLL_INTERVAL, PortableDirectorySettings, SlicerInstanceDirectory, resolve_directories,
    resolve_from_instances,
};
use pp_services::profile_sync::manager::{
    ManagerConfig, ProfileSyncManager, ProfileSyncSink, SyncBatch, TenantRoots,
};
use pp_services::profile_sync::{ProfileSlicer, SyncedProfile, WatchRoot};
use pp_storage::profiles::{
    FilamentImportInput, ImportProvenance, JsInteger, JsText, PrinterImportInput,
    ProcessImportInput, ProfileImport, ProfilesClient, RawFilamentSource, RootRescan, SlicerKind,
    SyncChanges,
};
use std::{sync::atomic::AtomicBool, time::Duration};

const WAIT: Duration = Duration::from_secs(5);
const SLICERS: [ProfileSlicer; 3] = [
    ProfileSlicer::Orca,
    ProfileSlicer::Prusa,
    ProfileSlicer::Bambu,
];

/// The running manager and the hub its sink publishes to.
pub(crate) struct ProfileSync {
    manager: ProfileSyncManager,
    hub: ProfileSyncHub,
}

impl ProfileSync {
    /// Starts watching and returns the `/profile-library` and
    /// `/ws/profile-sync` routes.
    pub(crate) fn start(owner: &pp_storage::WriterOwner, origin: &str) -> Result<(Self, Router)> {
        let lease = owner.lease().context("Storage lease unavailable")?;
        let dirs = crate::DesktopSettings::read(lease)?;
        let client = owner.profiles(desktop_policy())?;
        let hub = ProfileSyncHub::new(pp_api::printer_stream::HEARTBEAT);
        let fallback = SLICERS
            .into_iter()
            .filter_map(|s| Some((s, fallback_dir(&dirs, s)?)));
        let sink = Sink {
            client: client.clone(),
            hub: hub.clone(),
            fallback: fallback.collect(),
        };
        let config = ManagerConfig {
            poll_interval: DEFAULT_POLL_INTERVAL,
            refresh_interval: Duration::from_secs(2),
        };
        let manager = ProfileSyncManager::start(sink, config)
            .context("Profile sync manager did not start")?;
        let http = AcceptedHttpConfig::from_startup(origin, DESKTOP_TENANT, Some("1"))?;
        let routes = profile_sync_router(http, client, hub.clone());
        Ok((Self { manager, hub }, routes))
    }

    /// Closes the stream, then stops and joins every watcher.
    pub(crate) async fn stop(self) {
        self.hub.stop().await;
        let manager = self.manager;
        let _ = tokio::task::spawn_blocking(move || manager.stop()).await;
    }
}

/// The desktop setting, else `SLICER_*_DIR`, else the compose mount.
fn fallback_dir(dirs: &crate::DesktopSettings, slicer: ProfileSlicer) -> Option<String> {
    let (stored, env, mount) = match slicer {
        ProfileSlicer::Orca => (&dirs.slicer_orca_dir, "SLICER_ORCA_DIR", "orca"),
        ProfileSlicer::Prusa => (&dirs.slicer_prusa_dir, "SLICER_PRUSA_DIR", "prusa"),
        ProfileSlicer::Bambu => (&dirs.slicer_bambu_dir, "SLICER_BAMBU_DIR", "bambu"),
    };
    let mount = format!("/slicer-profiles/{mount}");
    stored
        .clone()
        .or_else(|| std::env::var(env).ok().filter(|v| !v.trim().is_empty()))
        .or_else(|| (cfg!(unix) && std::path::Path::new(&mount).is_dir()).then_some(mount))
}

struct Sink {
    client: ProfilesClient,
    hub: ProfileSyncHub,
    fallback: Vec<(ProfileSlicer, String)>,
}

impl ProfileSyncSink for Sink {
    fn roots(&mut self) -> Result<TenantRoots, String> {
        let scope = self.client.sync_scope(&AtomicBool::new(false), WAIT);
        let scope = scope.map_err(|error| error.to_string())?;
        let none = PortableDirectorySettings::default();
        let mut resolved = Vec::new();
        if scope.instances.is_empty() {
            for (slicer, dir) in &self.fallback {
                let one = none.clone().with_slicer_dir(*slicer, Some(dir.clone()));
                resolved.push((dir.clone(), resolve_directories(&one, None)));
            }
        }
        for row in scope.instances {
            let path = row.watch_path.clone();
            let (enabled, dialect, watch_path) = (row.enabled, row.dialect, row.watch_path);
            let one = SlicerInstanceDirectory {
                enabled,
                dialect,
                watch_path,
            };
            resolved.push((path, resolve_from_instances(&[one], &none)));
        }
        let mut roots: Vec<WatchRoot> = Vec::new();
        for (path, result) in resolved {
            match result {
                Ok(found) => roots.extend(found.watch_roots),
                Err(error) => tracing::warn!(path, %error, "Profile sync root refused"),
            }
        }
        Ok(vec![(scope.tenant, roots)])
    }

    fn apply(&mut self, tenant: &str, batch: SyncBatch) {
        for (path, error) in &batch.failures {
            tracing::warn!(path = %path.display(), %error, "Profile sync skipped a file");
        }
        let mut events = Vec::new();
        let mut changes = SyncChanges::default();
        for (path, record, event) in batch.upserts {
            match import(record) {
                Some(profile) => {
                    changes.upserts.push(profile);
                    events.push(event);
                }
                None => tracing::warn!(path = %path.display(), "Profile sync skipped a file"),
            }
        }
        let lossy = |p: std::path::PathBuf| p.to_string_lossy().into_owned();
        changes.removed = batch.removed.into_iter().map(lossy).collect();
        changes.rescans = batch
            .rescans
            .into_iter()
            .map(|r| RootRescan {
                dirs: r.dirs.into_iter().map(lossy).collect(),
                keep: r.keep.into_iter().map(lossy).collect(),
            })
            .collect();
        match self
            .client
            .apply_sync(changes, &AtomicBool::new(false), WAIT)
        {
            Ok(stored) => {
                for (event, stored) in events.iter().zip(stored) {
                    if stored {
                        self.hub.publish(tenant, event);
                    }
                }
            }
            Err(error) => tracing::warn!(%error, "Profile sync could not store changes"),
        }
    }
}

/// Maps a parsed record to the storage input. `None` when a number is not
/// a finite integer or the record has no name or path.
fn import(record: SyncedProfile) -> Option<ProfileImport> {
    let t = JsText::from_string;
    let ts = |v: Option<String>| v.map(JsText::from_string);
    let int = |v: Option<f64>| v.map(JsInteger::new).transpose();
    let slicer = |s| match s {
        ProfileSlicer::Orca => SlicerKind::Orca,
        ProfileSlicer::Prusa => SlicerKind::Prusa,
        ProfileSlicer::Bambu => SlicerKind::Bambu,
    };
    let pv = |name, version, resolved: String, source: String| ImportProvenance {
        name: t(name),
        slicer_version: ts(version),
        resolved_flat_config: t(resolved),
        source_path: t(source),
    };
    match record {
        SyncedProfile::Printer(p) => ProfileImport::printer(PrinterImportInput {
            provenance: pv(
                p.name,
                p.slicer_version,
                p.resolved_flat_config,
                p.source_path,
            ),
            slicer_format: slicer(p.slicer_format),
            nozzle_diameter_mm: ts(p.nozzle_diameter_mm),
            extruder_count: int(p.extruder_count).ok()?,
            raw_json: ts(p.raw_json),
        }),
        SyncedProfile::Process(p) => ProfileImport::process(ProcessImportInput {
            provenance: pv(
                p.name,
                p.slicer_version,
                p.resolved_flat_config,
                p.source_path,
            ),
            slicer_format: slicer(p.slicer_format),
            compatible_printers: ts(p.compatible_printers),
        }),
        SyncedProfile::Filament(f) => ProfileImport::filament(FilamentImportInput {
            provenance: pv(
                f.name,
                f.slicer_version,
                f.resolved_flat_config,
                f.source_path,
            ),
            material_type: t(f.material_type),
            nozzle_temp_c: int(f.nozzle_temp_c).ok()?,
            bed_temp_c: int(f.bed_temp_c).ok()?,
            fan_pct: int(f.fan_pct).ok()?,
            extrusion_multiplier: ts(f.extrusion_multiplier),
            pressure_advance: ts(f.pressure_advance),
            retraction: ts(f.retraction),
            raw: match (f.raw_json, f.raw_ini) {
                (Some(json), _) => RawFilamentSource::Json(t(json)),
                (None, ini) => RawFilamentSource::Ini(t(ini.unwrap_or_default())),
            },
        }),
    }
    .ok()
}
