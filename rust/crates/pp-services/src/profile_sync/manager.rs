//! Bounded per-root profile sync manager (GRE-437, TS `profile-sync-manager.ts`).
//!
//! One dispatcher thread owns every watch: one polling generation from
//! [`crate::directories`] per configured root, at most
//! [`MAX_ROOTS_PER_TENANT`] per tenant, a folder listed twice watched once.
//! It rereads the sink's roots at start, every `refresh_interval` and on
//! [`ProfileSyncManager::reload`]. A dropped root's generation is joined before
//! the next pass, and its late events are discarded. A new root is rescanned
//! on the dispatcher thread, so rescans and live events reach the sink in
//! order. Unreadable or malformed files arrive as `failures`; the root keeps
//! its watch.

use super::{ProfileSyncEvent, SyncedProfile, WatchRoot};
use crate::directories::{
    DirectoryEvent, DirectoryWatcherConfig, MAX_SETTLE_BUDGET, StopSignal, rescan,
    start_generation, stop_generation,
};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const MAX_ROOTS_PER_TENANT: usize = 16;
const TICK: Duration = Duration::from_millis(50);
const PASS_GAP: Duration = Duration::from_millis(15);

/// Configured roots per tenant.
pub type TenantRoots = Vec<(String, Vec<WatchRoot>)>;
type Batches = BTreeMap<String, SyncBatch>;
/// Watched `(tenant, root)` pairs.
pub type ActiveRoots = Vec<(String, WatchRoot)>;

/// A root rescanned in full: synced profiles stored under `dirs` whose source
/// path is not in `keep` no longer exist.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rescan {
    pub dirs: Vec<PathBuf>,
    pub keep: Vec<PathBuf>,
}

/// One tenant's changes from one poll pass, rescan or sync.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SyncBatch {
    pub upserts: Vec<(PathBuf, SyncedProfile, ProfileSyncEvent)>,
    pub removed: Vec<PathBuf>,
    pub rescans: Vec<Rescan>,
    pub failures: Vec<(PathBuf, String)>,
}

impl SyncBatch {
    fn add(&mut self, event: DirectoryEvent) {
        match event {
            DirectoryEvent::Upserted(_, path, record, event) => {
                self.upserts.push((path, *record, event));
            }
            DirectoryEvent::Removed(_, _, _, path) => self.removed.push(path),
            DirectoryEvent::ParseError(_, _, _, path, error) => self.failures.push((path, error)),
            DirectoryEvent::Reconfigured(..) => {}
        }
    }
}

/// Where the manager reads roots and delivers changes, on its own thread.
pub trait ProfileSyncSink: Send + 'static {
    /// The roots each tenant has now. `Err` keeps the current watches.
    fn roots(&mut self) -> Result<TenantRoots, String>;
    /// Stores one tenant's batch and broadcasts what it stored.
    fn apply(&mut self, tenant: &str, batch: SyncBatch);
}

#[derive(Clone, Copy, Debug)]
pub struct ManagerConfig {
    pub poll_interval: Duration,
    pub refresh_interval: Duration,
}

enum Control {
    Reload(mpsc::Sender<ActiveRoots>),
    SyncAll(mpsc::Sender<ActiveRoots>),
    Stop,
}

struct Watch {
    key: (String, WatchRoot),
    signal: StopSignal,
    worker: JoinHandle<()>,
}

/// Handle to the dispatcher. Dropping it stops every watch.
pub struct ProfileSyncManager {
    control: mpsc::Sender<Control>,
    dispatcher: Mutex<Option<JoinHandle<()>>>,
}

impl ProfileSyncManager {
    /// Starts the dispatcher; it reads and rescans the first roots.
    pub fn start(sink: impl ProfileSyncSink, config: ManagerConfig) -> std::io::Result<Self> {
        if config.poll_interval.is_zero() || config.poll_interval > MAX_SETTLE_BUDGET {
            return Err(std::io::Error::other("invalid poll interval"));
        }
        let (control, control_rx) = mpsc::channel();
        let dispatcher = Dispatcher {
            sink,
            config,
            watches: BTreeMap::new(),
            next_gid: 0,
            events: mpsc::channel(),
        };
        let handle = thread::Builder::new()
            .name("pp-profile-sync".into())
            .spawn(move || dispatcher.run(&control_rx))?;
        Ok(Self {
            control,
            dispatcher: Mutex::new(Some(handle)),
        })
    }

    /// Rereads the roots now; returns the watched pairs, empty once stopped.
    pub fn reload(&self) -> ActiveRoots {
        self.ask(Control::Reload)
    }

    /// Rescans every watched root; returns once the sink has the result.
    pub fn sync_all(&self) -> ActiveRoots {
        self.ask(Control::SyncAll)
    }

    /// Stops and joins every watch and the dispatcher. Idempotent.
    pub fn stop(&self) {
        let _ = self.control.send(Control::Stop);
        let handle = self.dispatcher.lock();
        if let Some(handle) = handle.unwrap_or_else(PoisonError::into_inner).take() {
            let _ = handle.join();
        }
    }

    fn ask(&self, make: fn(mpsc::Sender<ActiveRoots>) -> Control) -> ActiveRoots {
        let (reply, answer) = mpsc::channel();
        let _ = self.control.send(make(reply));
        answer.recv().unwrap_or_default()
    }
}

impl Drop for ProfileSyncManager {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Dispatcher<S> {
    sink: S,
    config: ManagerConfig,
    watches: BTreeMap<u64, Watch>,
    next_gid: u64,
    events: (mpsc::Sender<DirectoryEvent>, mpsc::Receiver<DirectoryEvent>),
}

impl<S: ProfileSyncSink> Dispatcher<S> {
    fn run(mut self, control: &mpsc::Receiver<Control>) {
        self.refresh();
        let mut refreshed = Instant::now();
        'serve: loop {
            while let Ok(message) = control.try_recv() {
                let reply = match message {
                    Control::Reload(reply) => {
                        self.refresh();
                        refreshed = Instant::now();
                        reply
                    }
                    Control::SyncAll(reply) => {
                        let mut batches = Batches::new();
                        for watch in self.watches.values() {
                            rescan_into(&mut batches, &watch.key);
                        }
                        self.deliver(batches);
                        reply
                    }
                    Control::Stop => break 'serve,
                };
                let _ = reply.send(self.watches.values().map(|w| w.key.clone()).collect());
            }
            if refreshed.elapsed() >= self.config.refresh_interval {
                self.refresh();
                refreshed = Instant::now();
            }
            if let Ok(first) = self.events.1.recv_timeout(TICK) {
                // A poll pass sends its events back to back; collect it whole
                // so a rename's removal and upsert share one batch.
                let rest = std::iter::from_fn(|| self.events.1.recv_timeout(PASS_GAP).ok());
                let mut batches = Batches::new();
                for event in std::iter::once(first).chain(rest) {
                    if let Some(watch) = self.watches.get(&event.generation()) {
                        batches.entry(watch.key.0.clone()).or_default().add(event);
                    }
                }
                self.deliver(batches);
            }
        }
        for (_, watch) in std::mem::take(&mut self.watches) {
            stop_generation(&watch.signal, watch.worker);
        }
    }

    fn deliver(&mut self, batches: Batches) {
        for (tenant, batch) in batches {
            if batch != SyncBatch::default() {
                self.sink.apply(&tenant, batch);
            }
        }
    }

    /// Stops watches for roots no longer configured, then starts and rescans
    /// new ones.
    fn refresh(&mut self) {
        let Ok(configured) = self.sink.roots() else {
            return;
        };
        let mut wanted: ActiveRoots = Vec::new();
        for (tenant, roots) in configured {
            for root in roots {
                let mine: Vec<_> = wanted.iter().filter(|(t, _)| *t == tenant).collect();
                if mine.len() < MAX_ROOTS_PER_TENANT
                    && mine.iter().all(|(_, r)| r.base_dir != root.base_dir)
                {
                    wanted.push((tenant.clone(), root));
                }
            }
        }
        let stale = self.watches.extract_if(.., |_, w| !wanted.contains(&w.key));
        for (_, watch) in stale.collect::<Vec<_>>() {
            stop_generation(&watch.signal, watch.worker);
        }
        let mut batches = Batches::new();
        for key in wanted {
            if self.watches.values().any(|w| w.key == key) {
                continue;
            }
            self.next_gid += 1;
            let config = DirectoryWatcherConfig {
                poll_interval: self.config.poll_interval,
                discovery_roots: None,
                emit_initial_scan: false,
            };
            let one = std::slice::from_ref(&key.1);
            if let Ok((signal, worker)) =
                start_generation(self.next_gid, one, &config, &self.events.0)
            {
                rescan_into(&mut batches, &key);
                self.watches.insert(
                    self.next_gid,
                    Watch {
                        key,
                        signal,
                        worker,
                    },
                );
            }
        }
        self.deliver(batches);
    }
}

fn rescan_into(batches: &mut Batches, (tenant, root): &(String, WatchRoot)) {
    let batch = batches.entry(tenant.clone()).or_default();
    let dirs = root.kind_dirs().map(|(_, d)| root.base_dir.join(d));
    let mut scan = Rescan {
        dirs: dirs.collect(),
        keep: Vec::new(),
    };
    for event in rescan(std::slice::from_ref(root)) {
        scan.keep.extend(event.path().map(PathBuf::from));
        batch.add(event);
    }
    batch.rescans.push(scan);
}
