//! Pure source-watcher scheduling, bounded-concurrency coordination, and
//! lifecycle state machine (`GRE-431` / `T-59-watcher`).

mod coordinator;

pub use coordinator::SourceWatcherCoordinator;

use crate::sync::RemoteUpdateStatus;
use std::{
    collections::{HashMap, HashSet},
    fmt,
    future::{Future, poll_fn},
    sync::{Arc, Mutex, MutexGuard},
    task::{Poll, Waker},
};

pub const DEFAULT_SOURCE_UPDATE_INTERVAL_HOURS: u16 = 24;
pub const MAX_SOURCE_UPDATE_INTERVAL_HOURS: u16 = 168;
pub const STARTUP_SYNC_WAIT_MS: u64 = 5_000;
pub const STARTUP_SYNC_DELAY_MS: u64 = 2_000;
pub const SCHEDULE_POLL_MS: u64 = 60_000;
pub const HOUR_MS: u64 = 3_600_000;
pub type WatcherResult<T> = Result<T, WatcherError>;

pub fn parse_interval_hours(stored: Option<&str>) -> u16 {
    stored
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .and_then(|t| t.parse::<f64>().ok())
        .and_then(|v| (0..=MAX_SOURCE_UPDATE_INTERVAL_HOURS).find(|&h| f64::from(h) == v))
        .unwrap_or(DEFAULT_SOURCE_UPDATE_INTERVAL_HOURS)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CancelReason {
    ConfigChanged,
    NetworkOutage,
    Shutdown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CoordinatorPhase {
    Startup,
    Scheduled,
}

impl CoordinatorPhase {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Startup => "startup sync",
            Self::Scheduled => "periodic check",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhaseRunOutcome {
    Completed,
    Cancelled(CancelReason),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TenantSchedule {
    pub interval_hours: u16,
    pub next_check_at_ms: Option<u64>,
}

impl TenantSchedule {
    pub(crate) fn for_interval(hours: u16, now_ms: u64) -> Self {
        Self {
            interval_hours: hours,
            next_check_at_ms: (hours > 0)
                .then(|| now_ms.saturating_add(u64::from(hours) * HOUR_MS)),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CoordinatorSnapshot {
    pub active_phase: Option<CoordinatorPhase>,
    pub queued_phases: Vec<CoordinatorPhase>,
    pub startup_runs: u64,
    pub scheduled_runs: u64,
    pub failed_tenant_phases: u64,
    pub is_shutdown: bool,
    pub tenant_schedules: HashMap<String, TenantSchedule>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatcherSettings {
    pub interval_hours: u16,
    pub auto_sync_updates: bool,
    pub discord_webhook_configured: bool,
    pub discord_notify_on_update: bool,
    pub discord_notify_on_sync: bool,
}

impl Default for WatcherSettings {
    fn default() -> Self {
        Self {
            interval_hours: DEFAULT_SOURCE_UPDATE_INTERVAL_HOURS,
            auto_sync_updates: true,
            discord_webhook_configured: false,
            discord_notify_on_update: true,
            discord_notify_on_sync: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchedSource {
    pub id: i64,
    pub name: String,
    pub url: String,
    pub branch: String,
    pub tag: Option<String>,
    pub source_kind: String,
    pub source_type: String,
    pub local_path: Option<String>,
    pub last_synced_at: Option<String>,
    pub last_commit_sha: Option<String>,
    pub update_status: Option<String>,
}

impl WatchedSource {
    fn is_remote_git(&self) -> bool {
        let kind = self.source_kind.to_ascii_lowercase();
        let stype = self.source_type.trim();
        (kind == "github" || kind == "git")
            && (stype.is_empty() || stype != "local")
            && !self.url.starts_with("file://")
    }

    pub fn is_git_source(&self) -> bool {
        self.local_path.as_deref().is_some_and(|p| !p.is_empty()) && self.is_remote_git()
    }

    pub fn is_startup_sync_candidate(&self) -> bool {
        !self
            .last_synced_at
            .as_deref()
            .is_some_and(|at| !at.trim().is_empty())
            && self.is_remote_git()
    }

    pub fn effective_branch(&self) -> &str {
        let b = self.branch.trim();
        if b.is_empty() { "main" } else { b }
    }

    pub(crate) fn into_event(self, kind: WatcherEventKind) -> WatcherEvent {
        let branch = self.effective_branch().to_owned();
        WatcherEvent {
            kind,
            source_id: self.id,
            source_name: self.name,
            source_url: self.url,
            branch,
        }
    }

    pub(crate) fn into_update_available(self) -> WatcherEvent {
        let sha = self.last_commit_sha.clone();
        self.into_event(WatcherEventKind::SourceUpdateAvailable { commit_sha: sha })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncOutcome {
    pub commit_sha: Option<String>,
    pub previous_sha: Option<String>,
    pub stl_count: u64,
}

impl SyncOutcome {
    pub(crate) fn into_event_kind(
        self,
        is_update: bool,
        last_sha: Option<&str>,
    ) -> WatcherEventKind {
        if is_update {
            WatcherEventKind::SourceUpdated {
                previous_sha: self.previous_sha.or_else(|| last_sha.map(str::to_owned)),
                commit_sha: self.commit_sha,
                stl_count: self.stl_count,
            }
        } else {
            WatcherEventKind::SourceSynced {
                commit_sha: self.commit_sha,
                stl_count: self.stl_count,
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatcherEventKind {
    SourceSynced {
        commit_sha: Option<String>,
        stl_count: u64,
    },
    SourceUpdated {
        previous_sha: Option<String>,
        commit_sha: Option<String>,
        stl_count: u64,
    },
    SourceSyncFailed {
        error: String,
    },
    SourceUpdateAvailable {
        commit_sha: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatcherEvent {
    pub kind: WatcherEventKind,
    pub source_id: i64,
    pub source_name: String,
    pub source_url: String,
    pub branch: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotificationChannels {
    pub discord: bool,
    pub webhooks: bool,
}

pub fn notification_channels(
    settings: &WatcherSettings,
    event: &WatcherEvent,
) -> NotificationChannels {
    let is_sync = matches!(
        event.kind,
        WatcherEventKind::SourceSynced { .. } | WatcherEventKind::SourceSyncFailed { .. }
    );
    let discord = settings.discord_webhook_configured
        && if is_sync {
            settings.discord_notify_on_sync
        } else {
            settings.discord_notify_on_update
        };
    NotificationChannels {
        discord,
        webhooks: true,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatcherError {
    Cancelled(CancelReason),
    Failed(String),
}

impl WatcherError {
    pub fn is_cancellation(&self) -> bool {
        matches!(self, Self::Cancelled(_))
    }
}

impl fmt::Display for WatcherError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled(r) => write!(f, "Watcher cancelled ({r:?})"),
            Self::Failed(d) => f.write_str(d),
        }
    }
}

impl std::error::Error for WatcherError {}

#[derive(Default)]
struct ControlState {
    shut_down: bool,
    generation: u64,
    last_reason: Option<CancelReason>,
    waiters: Vec<Waker>,
}

#[derive(Clone, Default)]
pub struct WatcherControl {
    state: Arc<Mutex<ControlState>>,
}

impl WatcherControl {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn shutdown(&self) {
        self.cancel_active(CancelReason::Shutdown);
    }

    pub fn is_shutdown(&self) -> bool {
        lock(&self.state).shut_down
    }

    pub fn phase_cancellation(&self) -> PhaseCancellation {
        let g = lock(&self.state).generation;
        PhaseCancellation {
            state: Arc::clone(&self.state),
            observed: Some(g),
        }
    }

    pub fn shutdown_cancellation(&self) -> PhaseCancellation {
        PhaseCancellation {
            state: Arc::clone(&self.state),
            observed: None,
        }
    }

    pub fn cancel_active(&self, reason: CancelReason) {
        let shut = reason == CancelReason::Shutdown;
        let waiters = {
            let mut s = lock(&self.state);
            if s.shut_down && !shut {
                return;
            }
            s.shut_down |= shut;
            s.generation += 1;
            s.last_reason = Some(reason);
            std::mem::take(&mut s.waiters)
        };
        wake_all(waiters);
    }
}

#[derive(Clone)]
pub struct PhaseCancellation {
    state: Arc<Mutex<ControlState>>,
    observed: Option<u64>,
}

impl PhaseCancellation {
    fn from_state(s: &ControlState, observed: Option<u64>) -> Option<CancelReason> {
        if s.shut_down {
            Some(CancelReason::Shutdown)
        } else if observed.is_some_and(|g| g != s.generation) {
            Some(s.last_reason.unwrap_or(CancelReason::ConfigChanged))
        } else {
            None
        }
    }

    pub fn reason(&self) -> Option<CancelReason> {
        Self::from_state(&lock(&self.state), self.observed)
    }

    pub fn is_cancelled(&self) -> bool {
        self.reason().is_some()
    }

    pub fn check(&self) -> WatcherResult<()> {
        self.reason()
            .map_or(Ok(()), |r| Err(WatcherError::Cancelled(r)))
    }

    pub async fn cancelled(&self) -> CancelReason {
        poll_fn(|cx| {
            let mut s = lock(&self.state);
            match Self::from_state(&s, self.observed) {
                Some(r) => Poll::Ready(r),
                None => {
                    s.waiters.push(cx.waker().clone());
                    Poll::Pending
                }
            }
        })
        .await
    }
}

pub fn distinct_tenant_ids(tenant_ids: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::with_capacity(tenant_ids.len());
    tenant_ids
        .into_iter()
        .filter(|id| seen.insert(id.clone()))
        .collect()
}

pub trait WatcherPort: Send + Sync {
    fn now_ms(&self) -> u64;
    fn list_tenant_ids(&self) -> impl Future<Output = WatcherResult<Vec<String>>> + Send;
    fn read_settings(
        &self,
        tid: &str,
    ) -> impl Future<Output = WatcherResult<WatcherSettings>> + Send;
    fn list_sources(
        &self,
        tid: &str,
    ) -> impl Future<Output = WatcherResult<Vec<WatchedSource>>> + Send;
    fn check_remote_status(
        &self,
        tid: &str,
        src: &WatchedSource,
        c: &PhaseCancellation,
    ) -> impl Future<Output = WatcherResult<RemoteUpdateStatus>> + Send;
    fn record_source_check(
        &self,
        tid: &str,
        id: i64,
        status: RemoteUpdateStatus,
        ms: u64,
        emit: bool,
    ) -> impl Future<Output = WatcherResult<()>> + Send;
    fn record_last_check_at(
        &self,
        tid: &str,
        ms: u64,
    ) -> impl Future<Output = WatcherResult<()>> + Send;
    fn sync_source(
        &self,
        tid: &str,
        src: &WatchedSource,
        c: &PhaseCancellation,
    ) -> impl Future<Output = WatcherResult<SyncOutcome>> + Send;
    fn notify(
        &self,
        tid: &str,
        cfg: &WatcherSettings,
        ev: WatcherEvent,
    ) -> impl Future<Output = WatcherResult<()>> + Send;
    fn sleep_ms(&self, ms: u64, c: &PhaseCancellation) -> impl Future<Output = bool> + Send;
    fn warn(&self, msg: &str);
}

pub(crate) fn wake_all(waiters: Vec<Waker>) {
    for w in waiters {
        w.wake();
    }
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
