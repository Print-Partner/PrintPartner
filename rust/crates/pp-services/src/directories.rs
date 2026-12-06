//! Native slicer profile directory mapping, validation, and atomic watcher
//! reconfiguration (`GRE-458` / `T-46-directories`, stdlib-only and gate-free).

use crate::discovery::{Discovery, DiscoveryRoots, SlicerKind};
use crate::profile_sync::{
    ProfileKind, ProfileSlicer, ProfileSyncEvent, SyncedProfile, WatchRoot, read_profile,
};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime};
use std::{fmt, fs, io};

pub const MAX_PATH_BYTES: usize = 4096;
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(200);
pub const MAX_SETTLE_BUDGET: Duration = Duration::from_secs(5);
pub const MAX_PROFILE_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_SCAN_DEPTH: usize = 2;
const ORCA_SUBS: [&str; 3] = [
    "user/default/machine",
    "user/default/process",
    "user/default/filament",
];
const PRUSA_SUBS: [&str; 3] = ["printer", "print", "filament"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathSettingKey {
    SlicerOrcaDir,
    SlicerBambuDir,
    SlicerPrusaDir,
    ExchangeDir,
    DockerSocket,
    ComposeFile,
    InstanceWatchPath,
}

impl PathSettingKey {
    pub fn env_name(self) -> &'static str {
        match self {
            Self::SlicerOrcaDir => "SLICER_ORCA_DIR",
            Self::SlicerBambuDir => "SLICER_BAMBU_DIR",
            Self::SlicerPrusaDir => "SLICER_PRUSA_DIR",
            Self::ExchangeDir => "PP_EXCHANGE_DIR",
            Self::DockerSocket => "DOCKER_SOCKET",
            Self::ComposeFile => "PP_COMPOSE_FILE",
            Self::InstanceWatchPath => "WATCH_PATH",
        }
    }

    fn for_slicer(slicer: ProfileSlicer) -> Self {
        match slicer {
            ProfileSlicer::Orca => Self::SlicerOrcaDir,
            ProfileSlicer::Bambu => Self::SlicerBambuDir,
            ProfileSlicer::Prusa => Self::SlicerPrusaDir,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathValidationFailure {
    Empty,
    TooLong,
    ControlCharacter,
    NotAbsolute,
    ParentTraversal,
    SymlinkEscape,
}

impl fmt::Display for PathValidationFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "path must not be empty",
            Self::TooLong => "path exceeds maximum length",
            Self::ControlCharacter => "path contains a control character",
            Self::NotAbsolute => "path must be absolute",
            Self::ParentTraversal => "path must not contain '..'",
            Self::SymlinkEscape => "path must not escape via symbolic link",
        })
    }
}

#[derive(Debug)]
pub enum DirectoriesError {
    InvalidPath {
        key: PathSettingKey,
        reason: PathValidationFailure,
    },
    InvalidPollInterval,
    WatcherStopped,
    WatcherSpawnFailed(io::Error),
    Io {
        path: PathBuf,
        source: io::Error,
    },
}

impl fmt::Display for DirectoriesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPath { key, reason } => write!(f, "invalid {}: {reason}", key.env_name()),
            Self::InvalidPollInterval => f.write_str("invalid poll interval"),
            Self::WatcherStopped => f.write_str("profile directory watcher stopped"),
            Self::WatcherSpawnFailed(err) => write!(f, "watcher spawn failed: {err}"),
            Self::Io { path, source } => write!(f, "I/O error at {}: {source}", path.display()),
        }
    }
}

impl std::error::Error for DirectoriesError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::WatcherSpawnFailed(err) => Some(err),
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

fn bad(key: PathSettingKey, reason: PathValidationFailure) -> DirectoriesError {
    DirectoriesError::InvalidPath { key, reason }
}

fn io_err(path: &Path, source: io::Error) -> DirectoriesError {
    DirectoriesError::Io {
        path: path.to_path_buf(),
        source,
    }
}

fn lstat(path: &Path) -> Result<Option<fs::Metadata>, DirectoriesError> {
    match fs::symlink_metadata(path) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_err(path, e)),
    }
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
}

fn check_within(key: PathSettingKey, target: &Path, root: &Path) -> Result<(), DirectoriesError> {
    let esc = bad(key, PathValidationFailure::SymlinkEscape);
    let canon = fs::canonicalize(target).map_err(|_| esc)?;
    if !canon.starts_with(root) {
        return Err(bad(key, PathValidationFailure::SymlinkEscape));
    }
    Ok(())
}

/// Validates a configured path setting without coercing unsafe values.
pub fn validate_configured_path(
    key: PathSettingKey,
    raw: &str,
) -> Result<PathBuf, DirectoriesError> {
    use PathValidationFailure as F;
    let err = |r| Err(bad(key, r));
    if raw.trim().is_empty() {
        return err(F::Empty);
    }
    if raw.len() > MAX_PATH_BYTES {
        return err(F::TooLong);
    }
    if raw.chars().any(char::is_control) {
        return err(F::ControlCharacter);
    }
    let path = Path::new(raw);
    if !path.is_absolute() {
        return err(F::NotAbsolute);
    }
    if path.components().any(|c| c == Component::ParentDir) {
        return err(F::ParentTraversal);
    }
    if lstat(path)?.is_some_and(|m| m.file_type().is_symlink()) {
        return err(F::SymlinkEscape);
    }
    let mut cur = path.parent();
    while let Some(anc) = cur {
        if lstat(anc)?.is_some_and(|m| m.file_type().is_symlink())
            && let Some(parent) = anc.parent()
        {
            let pcanon = fs::canonicalize(parent).map_err(|e| io_err(parent, e))?;
            check_within(key, anc, &pcanon)?;
        }
        cur = anc.parent();
    }
    Ok(path.to_path_buf())
}

fn walk_safe_subdir(
    key: PathSettingKey,
    base: &Path,
    rel: &str,
) -> Result<Option<PathBuf>, DirectoriesError> {
    if !safe_dir(key, base)? {
        return Ok(None);
    }
    let canon_base = fs::canonicalize(base).map_err(|e| io_err(base, e))?;
    let mut cur = base.to_path_buf();
    for comp in Path::new(rel).components() {
        cur.push(comp);
        if lstat(&cur)?.is_none() {
            return Ok(None);
        }
        if !safe_dir(key, &cur)? {
            return Ok(None);
        }
        check_within(key, &cur, &canon_base)?;
    }
    Ok(Some(cur))
}

/// Configured slicer directory overrides alongside preserved portable settings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PortableDirectorySettings {
    pub slicer_orca_dir: Option<String>,
    pub slicer_bambu_dir: Option<String>,
    pub slicer_prusa_dir: Option<String>,
    pub exchange_dir: Option<String>,
    pub docker_socket: Option<String>,
    pub compose_file: Option<String>,
    pub extra_portable: BTreeMap<String, String>,
}

impl PortableDirectorySettings {
    pub fn with_slicer_dir(mut self, slicer: ProfileSlicer, dir: Option<String>) -> Self {
        match slicer {
            ProfileSlicer::Orca => self.slicer_orca_dir = dir,
            ProfileSlicer::Bambu => self.slicer_bambu_dir = dir,
            ProfileSlicer::Prusa => self.slicer_prusa_dir = dir,
        }
        self
    }

    pub fn slicer_dir(&self, slicer: ProfileSlicer) -> Option<&str> {
        match slicer {
            ProfileSlicer::Orca => self.slicer_orca_dir.as_deref(),
            ProfileSlicer::Bambu => self.slicer_bambu_dir.as_deref(),
            ProfileSlicer::Prusa => self.slicer_prusa_dir.as_deref(),
        }
    }

    pub fn from_env_pairs(
        pairs: impl IntoIterator<Item = (impl AsRef<str>, impl Into<String>)>,
    ) -> Self {
        let mut out = Self::default();
        for (k, v) in pairs {
            let val = v.into();
            match k.as_ref() {
                "SLICER_ORCA_DIR" => out.slicer_orca_dir = Some(val),
                "SLICER_BAMBU_DIR" => out.slicer_bambu_dir = Some(val),
                "SLICER_PRUSA_DIR" => out.slicer_prusa_dir = Some(val),
                "PP_EXCHANGE_DIR" => out.exchange_dir = Some(val),
                "DOCKER_SOCKET" => out.docker_socket = Some(val),
                "PP_COMPOSE_FILE" => out.compose_file = Some(val),
                other => {
                    out.extra_portable.insert(other.to_owned(), val);
                }
            }
        }
        out
    }

    pub fn validate(&self) -> Result<(), DirectoriesError> {
        use PathSettingKey as K;
        for (key, value) in [
            (K::SlicerOrcaDir, &self.slicer_orca_dir),
            (K::SlicerBambuDir, &self.slicer_bambu_dir),
            (K::SlicerPrusaDir, &self.slicer_prusa_dir),
            (K::ExchangeDir, &self.exchange_dir),
            (K::DockerSocket, &self.docker_socket),
            (K::ComposeFile, &self.compose_file),
        ] {
            if let Some(raw) = value {
                validate_configured_path(key, raw)?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlicerInstanceDirectory {
    pub enabled: bool,
    pub dialect: String,
    pub watch_path: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirectorySource {
    ExplicitOverride,
    NativeDiscovery,
    SlicerInstance,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedSlicerDirectory {
    pub slicer: ProfileSlicer,
    pub env_var: &'static str,
    pub dir: PathBuf,
    pub source: DirectorySource,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedDirectories {
    pub settings: PortableDirectorySettings,
    pub slicers: Vec<ResolvedSlicerDirectory>,
    pub watch_roots: Vec<WatchRoot>,
}

impl ResolvedDirectories {
    pub fn enabled(&self) -> bool {
        !self.watch_roots.is_empty()
    }

    pub fn env_pairs(&self) -> Vec<(&'static str, String)> {
        let mut out = Vec::new();
        for e in &self.slicers {
            if !out.iter().any(|(n, _)| *n == e.env_var) {
                out.push((e.env_var, e.dir.to_string_lossy().into_owned()));
            }
        }
        out
    }

    pub fn slicer_dir(&self, slicer: ProfileSlicer) -> Option<&Path> {
        self.slicers
            .iter()
            .find(|e| e.slicer == slicer)
            .map(|e| e.dir.as_path())
    }

    fn push_checked(
        &mut self,
        slicer: ProfileSlicer,
        key: PathSettingKey,
        base_dir: PathBuf,
        with_prefix: bool,
        source: DirectorySource,
    ) -> Result<(), DirectoriesError> {
        let dirs = watch_dirs_for(slicer, with_prefix.then_some(&base_dir));
        for (_, rel) in &dirs {
            let _ = walk_safe_subdir(key, &base_dir, rel)?;
        }
        let env_var = PathSettingKey::for_slicer(slicer).env_name();
        self.slicers.push(ResolvedSlicerDirectory {
            slicer,
            env_var,
            dir: base_dir.clone(),
            source,
        });
        self.watch_roots.push(WatchRoot {
            kind: slicer,
            base_dir,
            dirs,
        });
        Ok(())
    }
}

fn watch_dirs_for(slicer: ProfileSlicer, base: Option<&Path>) -> Vec<(ProfileKind, String)> {
    let (app, subs) = match slicer {
        ProfileSlicer::Orca => ("OrcaSlicer", ORCA_SUBS),
        ProfileSlicer::Bambu => ("BambuStudio", ORCA_SUBS),
        ProfileSlicer::Prusa => ("PrusaSlicer", PRUSA_SUBS),
    };
    let prefix = base.map_or_else(String::new, |b| {
        let (dot, mac) = (
            format!(".config/{app}"),
            format!("Library/Application Support/{app}"),
        );
        let direct = b.file_name() == Some(OsStr::new(app))
            || (slicer == ProfileSlicer::Prusa
                && subs.into_iter().any(|s| is_real_dir(&b.join(s))))
            || (slicer != ProfileSlicer::Prusa && is_real_dir(&b.join("user")));
        if is_real_dir(&b.join(&dot)) {
            dot
        } else if is_real_dir(&b.join(&mac)) {
            mac
        } else if direct {
            String::new()
        } else {
            dot
        }
    });
    [
        ProfileKind::Printer,
        ProfileKind::Process,
        ProfileKind::Filament,
    ]
    .into_iter()
    .zip(subs)
    .map(|(k, s)| {
        let rel = if prefix.is_empty() {
            s.into()
        } else {
            format!("{prefix}/{s}")
        };
        (k, rel)
    })
    .collect()
}

fn safe_dir(key: PathSettingKey, path: &Path) -> Result<bool, DirectoriesError> {
    let Some(m) = lstat(path)? else {
        return Ok(false);
    };
    if m.file_type().is_symlink() {
        return Err(bad(key, PathValidationFailure::SymlinkEscape));
    }
    Ok(m.is_dir())
}

fn discover_app_dir(
    slicer: ProfileSlicer,
    roots: &DiscoveryRoots,
) -> Result<Option<PathBuf>, DirectoriesError> {
    let key = PathSettingKey::for_slicer(slicer);
    let kind = match slicer {
        ProfileSlicer::Orca => SlicerKind::Orca,
        ProfileSlicer::Bambu => SlicerKind::Bambu,
        ProfileSlicer::Prusa => {
            for cand in [
                roots.config_root.join("PrusaSlicer"),
                roots.home_dir.join(".config/PrusaSlicer"),
            ] {
                if safe_dir(key, &cand)? {
                    return Ok(Some(cand));
                }
            }
            return Ok(None);
        }
    };
    match crate::discovery::discover(kind, roots).map_err(|e| io_err(&roots.config_root, e))? {
        Discovery::Present(s) => {
            if !safe_dir(key, &s.app_dir)? {
                return Err(bad(key, PathValidationFailure::SymlinkEscape));
            }
            Ok(Some(s.app_dir))
        }
        Discovery::Absent | Discovery::Unsupported => Ok(None),
    }
}

/// Resolves explicit `SLICER_*_DIR` overrides with optional `DiscoveryRoots`
/// fallback while validating paths and preserving portable settings intact.
pub fn resolve_directories(
    settings: &PortableDirectorySettings,
    discovery: Option<&DiscoveryRoots>,
) -> Result<ResolvedDirectories, DirectoriesError> {
    settings.validate()?;
    let mut resolved = ResolvedDirectories {
        settings: settings.clone(),
        slicers: Vec::new(),
        watch_roots: Vec::new(),
    };
    for slicer in [
        ProfileSlicer::Orca,
        ProfileSlicer::Prusa,
        ProfileSlicer::Bambu,
    ] {
        let key = PathSettingKey::for_slicer(slicer);
        if let Some(raw) = settings.slicer_dir(slicer) {
            let base = validate_configured_path(key, raw)?;
            resolved.push_checked(slicer, key, base, true, DirectorySource::ExplicitOverride)?;
        } else if let Some(roots) = discovery
            && let Some(base) = discover_app_dir(slicer, roots)?
        {
            resolved.push_checked(slicer, key, base, false, DirectorySource::NativeDiscovery)?;
        }
    }
    Ok(resolved)
}

/// Resolves watch roots from registered slicer instances (matching legacy
/// `buildProfileSyncSettingsFromInstances`) while preserving portable settings.
pub fn resolve_from_instances(
    instances: &[SlicerInstanceDirectory],
    settings: &PortableDirectorySettings,
) -> Result<ResolvedDirectories, DirectoriesError> {
    settings.validate()?;
    let mut resolved = ResolvedDirectories {
        settings: settings.clone(),
        slicers: Vec::new(),
        watch_roots: Vec::new(),
    };
    for inst in instances {
        if !inst.enabled || inst.watch_path.trim().is_empty() {
            continue;
        }
        let Some(slicer) = (match inst.dialect.as_str() {
            "orca_json" => Some(ProfileSlicer::Orca),
            "bambu_json" => Some(ProfileSlicer::Bambu),
            "prusa_ini" => Some(ProfileSlicer::Prusa),
            _ => None,
        }) else {
            continue;
        };
        let key = PathSettingKey::InstanceWatchPath;
        let base = validate_configured_path(key, &inst.watch_path)?;
        resolved.push_checked(slicer, key, base, true, DirectorySource::SlicerInstance)?;
    }
    Ok(resolved)
}

#[derive(Clone, Debug)]
pub struct DirectoryWatcherConfig {
    pub poll_interval: Duration,
    pub discovery_roots: Option<DiscoveryRoots>,
    pub emit_initial_scan: bool,
}

impl Default for DirectoryWatcherConfig {
    fn default() -> Self {
        Self {
            poll_interval: DEFAULT_POLL_INTERVAL,
            discovery_roots: None,
            emit_initial_scan: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum DirectoryEvent {
    Upserted(u64, PathBuf, Box<SyncedProfile>, ProfileSyncEvent),
    Removed(u64, ProfileSlicer, ProfileKind, PathBuf),
    ParseError(u64, ProfileSlicer, ProfileKind, PathBuf, String),
    Reconfigured(u64, Box<ResolvedDirectories>),
}

impl DirectoryEvent {
    pub fn generation(&self) -> u64 {
        match self {
            Self::Upserted(g, ..)
            | Self::Removed(g, ..)
            | Self::ParseError(g, ..)
            | Self::Reconfigured(g, ..) => *g,
        }
    }

    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Upserted(_, p, ..)
            | Self::Removed(_, _, _, p)
            | Self::ParseError(_, _, _, p, _) => Some(p),
            Self::Reconfigured(..) => None,
        }
    }
}

type SnapshotKey = (u64, Option<SystemTime>, Vec<u8>, bool);
type SnapshotMap = BTreeMap<PathBuf, (ProfileSlicer, ProfileKind, SnapshotKey)>;
pub(crate) type StopSignal = Arc<(Mutex<bool>, Condvar)>;

struct WatcherState {
    generation: u64,
    stopped: bool,
    config: DirectoryWatcherConfig,
    resolved: ResolvedDirectories,
    stop_signal: StopSignal,
    worker: Option<JoinHandle<()>>,
}

/// Polling watcher for mapped slicer profile directories with atomic,
/// generation-tagged reconfiguration.
pub struct ProfileDirectoryWatcher {
    state: Mutex<WatcherState>,
    events_tx: mpsc::Sender<DirectoryEvent>,
    events_rx: Mutex<mpsc::Receiver<DirectoryEvent>>,
}

impl ProfileDirectoryWatcher {
    pub fn start(
        settings: PortableDirectorySettings,
        config: DirectoryWatcherConfig,
    ) -> Result<Self, DirectoriesError> {
        if config.poll_interval.is_zero() || config.poll_interval > MAX_SETTLE_BUDGET {
            return Err(DirectoriesError::InvalidPollInterval);
        }
        let resolved = resolve_directories(&settings, config.discovery_roots.as_ref())?;
        let (events_tx, events_rx) = mpsc::channel();
        let (stop_signal, worker) =
            start_generation(1, &resolved.watch_roots, &config, &events_tx)?;
        Ok(Self {
            state: Mutex::new(WatcherState {
                generation: 1,
                stopped: false,
                config,
                resolved,
                stop_signal,
                worker: Some(worker),
            }),
            events_tx,
            events_rx: Mutex::new(events_rx),
        })
    }

    pub fn settings(&self) -> PortableDirectorySettings {
        lock_unpoison(&self.state).resolved.settings.clone()
    }

    pub fn generation(&self) -> u64 {
        lock_unpoison(&self.state).generation
    }

    pub fn is_running(&self) -> bool {
        let s = lock_unpoison(&self.state);
        !s.stopped && s.worker.is_some()
    }

    pub fn reconfigure(
        &self,
        next: PortableDirectorySettings,
    ) -> Result<ResolvedDirectories, DirectoriesError> {
        let mut state = lock_unpoison(&self.state);
        if state.stopped {
            return Err(DirectoriesError::WatcherStopped);
        }
        let resolved = resolve_directories(&next, state.config.discovery_roots.as_ref())?;
        stop_and_join(&mut state);
        {
            let rx = lock_unpoison(&self.events_rx);
            while rx.try_recv().is_ok() {}
        }
        state.generation += 1;
        let gid = state.generation;
        let _ = self.events_tx.send(DirectoryEvent::Reconfigured(
            gid,
            Box::new(resolved.clone()),
        ));
        let (stop, worker) =
            start_generation(gid, &resolved.watch_roots, &state.config, &self.events_tx)?;
        state.resolved = resolved.clone();
        state.stop_signal = stop;
        state.worker = Some(worker);
        Ok(resolved)
    }

    pub fn stop(&self) {
        let mut state = lock_unpoison(&self.state);
        if !state.stopped {
            state.stopped = true;
            stop_and_join(&mut state);
        }
    }

    pub fn recv_event_timeout(&self, timeout: Duration) -> Option<DirectoryEvent> {
        lock_unpoison(&self.events_rx).recv_timeout(timeout).ok()
    }

    pub fn drain_events(&self) -> Vec<DirectoryEvent> {
        let rx = lock_unpoison(&self.events_rx);
        std::iter::from_fn(|| rx.try_recv().ok()).collect()
    }
}

impl Drop for ProfileDirectoryWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

fn stop_and_join(state: &mut WatcherState) {
    if let Some(handle) = state.worker.take() {
        stop_generation(&state.stop_signal, handle);
    }
}

/// Stops one polling generation and waits for its thread.
pub(crate) fn stop_generation(signal: &StopSignal, worker: JoinHandle<()>) {
    *lock_unpoison(&signal.0) = true;
    signal.1.notify_all();
    let _ = worker.join();
}

/// Every profile under `roots` now, as the events a first scan emits
/// (generation 0).
pub(crate) fn rescan(roots: &[WatchRoot]) -> Vec<DirectoryEvent> {
    let (tx, rx) = mpsc::channel();
    diff_and_emit(0, roots, &SnapshotMap::new(), &scan_snapshot(roots), &tx);
    drop(tx);
    rx.into_iter().collect()
}

fn wait_poll(stop: &StopSignal, poll: Duration) -> bool {
    let guard = lock_unpoison(&stop.0);
    *guard
        || *match stop.1.wait_timeout_while(guard, poll, |s| !*s) {
            Ok((g, _)) => g,
            Err(poisoned) => poisoned.into_inner().0,
        }
}

pub(crate) fn start_generation(
    gid: u64,
    roots: &[WatchRoot],
    cfg: &DirectoryWatcherConfig,
    tx: &mpsc::Sender<DirectoryEvent>,
) -> Result<(StopSignal, JoinHandle<()>), DirectoriesError> {
    let mut prev = scan_snapshot(roots);
    if cfg.emit_initial_scan {
        diff_and_emit(gid, roots, &SnapshotMap::new(), &prev, tx);
    }
    let signal = Arc::new((Mutex::new(false), Condvar::new()));
    let roots = roots.to_vec();
    let stop = Arc::clone(&signal);
    let sender = tx.clone();
    let poll = cfg.poll_interval;
    let worker = thread::Builder::new()
        .name(format!("pp-profile-dir-watch-{gid}"))
        .spawn(move || {
            while !wait_poll(&stop, poll) {
                let curr = scan_snapshot(&roots);
                diff_and_emit(gid, &roots, &prev, &curr, &sender);
                prev = curr;
            }
        })
        .map_err(DirectoriesError::WatcherSpawnFailed)?;
    Ok((signal, worker))
}

fn scan_snapshot(roots: &[WatchRoot]) -> SnapshotMap {
    let mut out = SnapshotMap::new();
    for root in roots {
        if !is_real_dir(&root.base_dir) {
            continue;
        }
        let Ok(canon) = fs::canonicalize(&root.base_dir) else {
            continue;
        };
        let key = PathSettingKey::for_slicer(root.kind);
        for &(kind, ref rel) in &root.dirs {
            if !rel.is_empty()
                && let Ok(Some(dir)) = walk_safe_subdir(key, &root.base_dir, rel)
            {
                collect_entries(root.kind, kind, &canon, &dir, MAX_SCAN_DEPTH, &mut out);
            }
        }
    }
    out
}

fn fingerprint(path: &Path, meta: &fs::Metadata) -> Option<SnapshotKey> {
    let len = meta.len();
    let (bytes, oversized) = if len > MAX_PROFILE_FILE_BYTES {
        (Vec::new(), true)
    } else {
        match fs::read(path) {
            Ok(b) if b.len() as u64 > MAX_PROFILE_FILE_BYTES => (Vec::new(), true),
            Ok(b) => (b, false),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return None,
            Err(_) => (Vec::new(), false),
        }
    };
    Some((len, meta.modified().ok(), bytes, oversized))
}

fn collect_entries(
    slicer: ProfileSlicer,
    kind: ProfileKind,
    canon: &Path,
    dir: &Path,
    depth: usize,
    out: &mut SnapshotMap,
) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut paths: Vec<PathBuf> = rd.filter_map(Result::ok).map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if depth > 1 && fs::canonicalize(&path).is_ok_and(|c| c.starts_with(canon)) {
                collect_entries(slicer, kind, canon, &path, depth - 1, out);
            }
            continue;
        }
        let ext_ok = path
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|e| e.eq_ignore_ascii_case("json") || e.eq_ignore_ascii_case("ini"));
        if meta.is_file()
            && ext_ok
            && let Some(fp) = fingerprint(&path, &meta)
        {
            out.insert(path, (slicer, kind, fp));
        }
    }
}

fn diff_and_emit(
    gid: u64,
    roots: &[WatchRoot],
    prev: &SnapshotMap,
    curr: &SnapshotMap,
    tx: &mpsc::Sender<DirectoryEvent>,
) {
    for (path, (slicer, kind, _)) in prev {
        if !curr.contains_key(path) {
            let _ = tx.send(DirectoryEvent::Removed(gid, *slicer, *kind, path.clone()));
        }
    }
    for (path, (slicer, kind, fp)) in curr {
        if prev.get(path).is_some_and(|old| &old.2 == fp) {
            continue;
        }
        let outcome: Option<Result<DirectoryEvent, String>> = if fp.3 {
            Some(Err(format!(
                "profile file exceeds {MAX_PROFILE_FILE_BYTES} bytes"
            )))
        } else {
            read_profile(roots, path).map(|res| match res {
                Ok((rec, event)) => Ok(DirectoryEvent::Upserted(
                    gid,
                    path.clone(),
                    Box::new(rec),
                    event,
                )),
                Err(err) => Err(err.to_string()),
            })
        };
        if let Some(res) = outcome {
            let ev = res.unwrap_or_else(|msg| {
                DirectoryEvent::ParseError(gid, *slicer, *kind, path.clone(), msg)
            });
            let _ = tx.send(ev);
        }
    }
}

fn lock_unpoison<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
