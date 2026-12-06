//! GRE-437 (`T-60-profile-sync`): the bounded per-root watcher manager.

use pp_services::directories::{PortableDirectorySettings, resolve_directories};
use pp_services::profile_sync::manager::{
    ManagerConfig, ProfileSyncManager, ProfileSyncSink, SyncBatch, TenantRoots,
};
use pp_services::profile_sync::{ProfileSlicer, WatchRoot};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PROC: &str = ".config/OrcaSlicer/user/default/process";
const BUDGET: Duration = Duration::from_secs(5);

#[derive(Clone, Default)]
struct Probe {
    roots: Arc<Mutex<TenantRoots>>,
    batches: Arc<Mutex<Vec<(String, SyncBatch)>>>,
}

impl ProfileSyncSink for Probe {
    fn roots(&mut self) -> Result<TenantRoots, String> {
        Ok(self.roots.lock().unwrap().clone())
    }
    fn apply(&mut self, tenant: &str, batch: SyncBatch) {
        self.batches.lock().unwrap().push((tenant.into(), batch));
    }
}

impl Probe {
    fn set(&self, roots: TenantRoots) {
        *self.roots.lock().unwrap() = roots;
    }
    fn take(&self) -> Vec<(String, SyncBatch)> {
        std::mem::take(&mut *self.batches.lock().unwrap())
    }
    /// Waits up to [`BUDGET`] for a batch matching `want`.
    fn wait(&self, want: impl Fn(&str, &SyncBatch) -> bool) {
        let start = Instant::now();
        while start.elapsed() < BUDGET {
            if self.take().iter().any(|(t, b)| want(t, b)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("no matching batch within {BUDGET:?}");
    }
}

fn orca(base: &Path) -> WatchRoot {
    let dir = Some(base.to_string_lossy().into());
    let settings = PortableDirectorySettings::default().with_slicer_dir(ProfileSlicer::Orca, dir);
    let mut roots = resolve_directories(&settings, None).unwrap().watch_roots;
    roots.remove(0)
}

fn save(base: &Path, file: &str, name: &str, layer: &str) -> PathBuf {
    let path = base.join(PROC).join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let body = format!(
        r#"{{"from":"User","name":"{name}","version":"2.3.2.60","layer_height":"{layer}"}}"#
    );
    fs::write(&path, body).unwrap();
    path
}

fn upserted(batch: &SyncBatch, name: &str) -> bool {
    batch.upserts.iter().any(|(_, _, e)| e.name == name)
}

fn start(probe: &Probe) -> ProfileSyncManager {
    let config = ManagerConfig {
        poll_interval: Duration::from_millis(50),
        refresh_interval: Duration::from_secs(3600),
    };
    ProfileSyncManager::start(probe.clone(), config).unwrap()
}

#[test]
fn ticket_t_60_profile_sync_detects_changes_and_tolerates_bad_profiles() {
    let tmp = tempfile::tempdir().unwrap();
    let (base, bad) = (tmp.path().join("orca"), tmp.path().join("bad"));
    let first = save(&base, "a.json", "A", "0.2");
    let broken = save(&bad, "broken.json", "Broken", "0.2");
    fs::write(&broken, "{ not json").unwrap();
    let probe = Probe::default();
    probe.set(vec![("default".into(), vec![orca(&base), orca(&bad)])]);
    let manager = start(&probe);
    probe.wait(|t, b| {
        t == "default" && upserted(b, "A") && b.failures.iter().any(|f| f.0 == broken)
    });

    save(&base, "b.json", "B", "0.2");
    probe.wait(|_, b| upserted(b, "B"));
    save(&base, "b.json", "B2", "0.28");
    probe.wait(|_, b| upserted(b, "B2"));
    let renamed = first.with_file_name("renamed.json");
    fs::rename(&first, &renamed).unwrap();
    // One pass carries both halves, so storage can keep the row's id.
    probe.wait(|_, b| b.removed.contains(&first) && b.upserts.iter().any(|(p, ..)| *p == renamed));
    fs::remove_file(&renamed).unwrap();
    probe.wait(|_, b| b.removed.contains(&renamed));

    // A vanished root keeps its watch and recovers; the other keeps working.
    fs::remove_dir_all(&bad).unwrap();
    probe.wait(|_, b| b.removed.contains(&broken));
    save(&bad, "back.json", "Back", "0.2");
    probe.wait(|_, b| upserted(b, "Back"));
    assert_eq!(manager.reload().len(), 2);
    manager.stop();
    assert!(manager.reload().is_empty());
}

#[test]
fn ticket_t_60_profile_sync_reconfigures_without_duplicate_or_stale_watchers() {
    let tmp = tempfile::tempdir().unwrap();
    let (old, new) = (tmp.path().join("old"), tmp.path().join("new"));
    save(&old, "o.json", "Old", "0.2");
    save(&new, "n.json", "New", "0.2");
    let probe = Probe::default();
    probe.set(vec![("default".into(), vec![orca(&old), orca(&old)])]);
    let manager = start(&probe);
    probe.wait(|_, b| upserted(b, "Old"));
    assert_eq!(manager.reload(), vec![("default".into(), orca(&old))]);

    let started = Instant::now();
    probe.set(vec![("default".into(), vec![orca(&new)])]);
    assert_eq!(manager.reload(), vec![("default".into(), orca(&new))]);
    probe.wait(|_, b| upserted(b, "New"));
    assert!(started.elapsed() <= BUDGET);

    save(&old, "late.json", "Late", "0.2");
    std::thread::sleep(Duration::from_millis(400));
    assert!(probe.take().iter().all(|(_, b)| !upserted(b, "Late")));

    assert_eq!(manager.sync_all().len(), 1);
    let synced = probe.take();
    assert_eq!(synced.len(), 1);
    let keep = &synced[0].1.rescans[0].keep;
    assert_eq!(*keep, vec![new.join(PROC).join("n.json")]);
    drop(manager);
}
