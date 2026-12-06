//! Gate-free proof tests for `GRE-431` / `GRE-2169` (`T-59-watcher`).

use pp_services::sync::RemoteUpdateStatus;
use pp_services::watcher::*;
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll, Waker},
};
use tokio::{sync::Notify, sync::oneshot, task::JoinHandle};

#[derive(Clone, Debug, Default)]
struct Tenant {
    settings: WatcherSettings,
    sources: Vec<WatchedSource>,
    remote: HashMap<i64, Result<RemoteUpdateStatus, String>>,
    sync_res: HashMap<i64, Result<SyncOutcome, String>>,
    fail_list: Option<String>,
    checks: Vec<(i64, RemoteUpdateStatus, u64, bool)>,
    events: Vec<(WatcherEvent, bool, bool)>,
}

struct Gate(oneshot::Sender<()>, Arc<Notify>);

#[derive(Default)]
struct State {
    now_ms: u64,
    tenants: Vec<String>,
    map: BTreeMap<String, Tenant>,
    sleeps: Vec<u64>,
    startup_order: Vec<String>,
    startup_gate: Option<Gate>,
    remote_gate: Option<Gate>,
    sync_gate: Option<Gate>,
    script: VecDeque<(u64, Option<CancelReason>, bool)>,
}

struct MockPort {
    state: Arc<Mutex<State>>,
    control: WatcherControl,
    active: AtomicUsize,
    peak: AtomicUsize,
    plans: AtomicUsize,
    prints: AtomicUsize,
}

impl MockPort {
    fn from_state(state: Arc<Mutex<State>>) -> (Arc<Self>, SourceWatcherCoordinator<Self>) {
        let port = Arc::new(Self {
            state,
            control: WatcherControl::new(),
            active: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            plans: AtomicUsize::new(0),
            prints: AtomicUsize::new(0),
        });
        let c = SourceWatcherCoordinator::with_control(Arc::clone(&port), port.control.clone());
        (port, c)
    }
    fn setup() -> (Arc<Self>, SourceWatcherCoordinator<Self>) {
        Self::from_state(Arc::default())
    }
    fn s(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }
    fn tenants(&self, ids: &[&str]) {
        self.s().tenants = ids.iter().map(|s| (*s).into()).collect();
    }
    fn with(&self, t: &str, f: impl FnOnce(&mut Tenant)) {
        f(self.s().map.entry(t.into()).or_default());
    }
    fn seed(&self, t: &str, hrs: u16, auto: bool, srcs: Vec<WatchedSource>) {
        self.with(t, |w| {
            w.settings.interval_hours = hrs;
            w.settings.auto_sync_updates = auto;
            w.sources.extend(srcs);
        });
    }
    fn discord(&self, t: &str, on_sync: bool, on_upd: bool) {
        self.with(t, |w| {
            let s = &mut w.settings;
            s.discord_webhook_configured = true;
            s.discord_notify_on_sync = on_sync;
            s.discord_notify_on_update = on_upd;
        });
    }
    fn tenant(&self, t: &str) -> Tenant {
        self.s().map.get(t).cloned().unwrap_or_default()
    }
    fn sha(&self, t: &str, i: usize) -> Option<String> {
        self.tenant(t).sources[i].last_commit_sha.clone()
    }
    fn checks(&self, t: &str) -> usize {
        self.tenant(t).checks.len()
    }
    fn gate(
        &self,
        pick: impl FnOnce(&mut State) -> &mut Option<Gate>,
    ) -> (oneshot::Receiver<()>, Arc<Notify>) {
        let ((tx, rx), rel) = (oneshot::channel(), Arc::new(Notify::new()));
        *pick(&mut self.s()) = Some(Gate(tx, Arc::clone(&rel)));
        (rx, rel)
    }
    async fn wait(
        &self,
        pick: impl FnOnce(&mut State) -> &mut Option<Gate>,
        c: Option<&PhaseCancellation>,
    ) -> Result<(), CancelReason> {
        let Some(Gate(tx, rel)) = pick(&mut self.s()).take() else {
            return Ok(());
        };
        let _ = tx.send(());
        match c {
            Some(t) => {
                tokio::select! { biased; r = t.cancelled() => Err(r), () = rel.notified() => Ok(()) }
            }
            None => {
                rel.notified().await;
                Ok(())
            }
        }
    }
}

impl WatcherPort for MockPort {
    fn now_ms(&self) -> u64 {
        self.s().now_ms
    }
    async fn list_tenant_ids(&self) -> WatcherResult<Vec<String>> {
        Ok(self.s().tenants.clone())
    }
    async fn read_settings(&self, tid: &str) -> WatcherResult<WatcherSettings> {
        Ok(self.tenant(tid).settings)
    }
    async fn list_sources(&self, tid: &str) -> WatcherResult<Vec<WatchedSource>> {
        let cur = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(cur, Ordering::SeqCst);
        let _ = self.wait(|s| &mut s.startup_gate, None).await;
        let t = self.tenant(tid);
        self.active.fetch_sub(1, Ordering::SeqCst);
        if let Some(err) = t.fail_list {
            return Err(WatcherError::Failed(err));
        }
        if t.sources.iter().any(|s| s.last_synced_at.is_none()) {
            self.s().startup_order.push(tid.into());
        }
        Ok(t.sources)
    }
    async fn check_remote_status(
        &self,
        tid: &str,
        src: &WatchedSource,
        c: &PhaseCancellation,
    ) -> WatcherResult<RemoteUpdateStatus> {
        c.check()?;
        self.wait(|s| &mut s.remote_gate, Some(c))
            .await
            .map_err(WatcherError::Cancelled)?;
        match self.tenant(tid).remote.get(&src.id) {
            Some(Ok(s)) => Ok(*s),
            Some(Err(e)) => Err(WatcherError::Failed(e.clone())),
            None => Ok(RemoteUpdateStatus::UpToDate),
        }
    }
    async fn record_source_check(
        &self,
        tid: &str,
        id: i64,
        st: RemoteUpdateStatus,
        ms: u64,
        emit: bool,
    ) -> WatcherResult<()> {
        let lbl = match st {
            RemoteUpdateStatus::UpToDate => "up_to_date",
            RemoteUpdateStatus::UpdatesAvailable => "updates_available",
            RemoteUpdateStatus::Unknown => "unknown",
        };
        self.with(tid, |t| {
            t.checks.push((id, st, ms, emit));
            if let Some(s) = t.sources.iter_mut().find(|s| s.id == id) {
                s.update_status = Some(lbl.into());
            }
        });
        Ok(())
    }
    async fn record_last_check_at(&self, _: &str, _: u64) -> WatcherResult<()> {
        Ok(())
    }
    async fn sync_source(
        &self,
        tid: &str,
        src: &WatchedSource,
        c: &PhaseCancellation,
    ) -> WatcherResult<SyncOutcome> {
        c.check()?;
        self.wait(|s| &mut s.sync_gate, Some(c))
            .await
            .map_err(WatcherError::Cancelled)?;
        c.check()?;
        let ok = Ok(SyncOutcome {
            commit_sha: Some(format!("sha-{}", src.id)),
            previous_sha: src.last_commit_sha.clone(),
            stl_count: 4,
        });
        let done = self
            .tenant(tid)
            .sync_res
            .get(&src.id)
            .cloned()
            .unwrap_or(ok)
            .map_err(WatcherError::Failed)?;
        let ts = self.now_ms();
        self.with(tid, |t| {
            if let Some(s) = t.sources.iter_mut().find(|s| s.id == src.id) {
                s.last_synced_at = Some(format!("t:{ts}"));
                s.last_commit_sha = done.commit_sha.clone();
                s.update_status = Some("up_to_date".into());
            }
        });
        Ok(done)
    }
    async fn notify(
        &self,
        tid: &str,
        cfg: &WatcherSettings,
        ev: WatcherEvent,
    ) -> WatcherResult<()> {
        let ch = notification_channels(cfg, &ev);
        self.with(tid, |t| t.events.push((ev, ch.discord, ch.webhooks)));
        Ok(())
    }
    async fn sleep_ms(&self, ms: u64, c: &PhaseCancellation) -> bool {
        if c.is_cancelled() {
            return false;
        }
        let step = {
            let mut s = self.s();
            s.sleeps.push(ms);
            s.script.pop_front()
        };
        let (delta, cancel, stop) = step.unwrap_or((ms, None, false));
        self.s().now_ms += delta;
        if let Some(r) = cancel {
            self.control.cancel_active(r);
        }
        if stop {
            self.control.shutdown();
            return false;
        }
        !c.is_cancelled()
    }
    fn warn(&self, _: &str) {}
}

fn gh(id: i64, name: &str, synced: bool) -> WatchedSource {
    WatchedSource {
        id,
        name: name.into(),
        url: format!("https://github.com/maker/{name}"),
        branch: "main".into(),
        tag: None,
        source_kind: "github".into(),
        source_type: "git".into(),
        local_path: Some(format!("/repos/{id}")),
        last_synced_at: synced.then(|| "2026-11-01T00:00:00Z".into()),
        last_commit_sha: synced.then(|| format!("old-sha-{id}")),
        update_status: synced.then(|| "up_to_date".into()),
    }
}

fn spawn(
    c: &SourceWatcherCoordinator<MockPort>,
    p: CoordinatorPhase,
) -> JoinHandle<PhaseRunOutcome> {
    let c = c.clone();
    tokio::spawn(async move {
        if p == CoordinatorPhase::Startup {
            c.run_startup().await
        } else {
            c.run_scheduled_checks().await
        }
    })
}

async fn cancel_gate(
    c: &SourceWatcherCoordinator<MockPort>,
    p: &MockPort,
    pick: impl FnOnce(&mut State) -> &mut Option<Gate>,
    phase: CoordinatorPhase,
    r: CancelReason,
) {
    let (rx, _rel) = p.gate(pick);
    let h = spawn(c, phase);
    rx.await.unwrap();
    c.cancel_active(r);
    assert_eq!(h.await.unwrap(), PhaseRunOutcome::Cancelled(r));
}

#[test]
fn ticket_t_59_watcher_parses_intervals_candidates_and_notification_policies() {
    for r in [None, Some(""), Some("-1"), Some("169")] {
        assert_eq!(parse_interval_hours(r), 24);
    }
    assert_eq!(parse_interval_hours(Some("1.5")), 24);
    assert_eq!(parse_interval_hours(Some("x")), 24);
    assert_eq!(parse_interval_hours(Some("0")), 0);
    assert_eq!(parse_interval_hours(Some(" 12.0 ")), 12);
    assert_eq!(parse_interval_hours(Some("168")), 168);

    let mut s = gh(1, "kit", false);
    assert!(s.is_startup_sync_candidate() && s.is_git_source());
    s.source_kind = "git".into();
    assert!(s.is_startup_sync_candidate());
    assert!(!gh(2, "done", true).is_startup_sync_candidate());
    (s.source_kind, s.source_type) = ("local".into(), "local".into());
    assert!(!s.is_startup_sync_candidate() && !s.is_git_source());
    s = gh(3, "u", false);
    s.url = "file:///tmp/kit".into();
    assert!(!s.is_startup_sync_candidate());

    let mut cfg = WatcherSettings {
        discord_webhook_configured: true,
        ..Default::default()
    };
    let ev = |kind| WatcherEvent {
        kind,
        source_id: 1,
        source_name: "K".into(),
        source_url: "u".into(),
        branch: "main".into(),
    };
    let k = WatcherEventKind::SourceSynced {
        commit_sha: None,
        stl_count: 3,
    };
    let synced = ev(k);
    assert!(!notification_channels(&cfg, &synced).discord);
    cfg.discord_notify_on_sync = true;
    assert!(notification_channels(&cfg, &synced).discord);
    let avail = ev(WatcherEventKind::SourceUpdateAvailable { commit_sha: None });
    assert!(notification_channels(&cfg, &avail).discord);
    cfg.discord_notify_on_update = false;
    let ch = notification_channels(&cfg, &avail);
    assert_eq!(
        ch,
        NotificationChannels {
            discord: false,
            webhooks: true
        }
    );
}

#[tokio::test]
async fn ticket_t_59_watcher_concurrency_coalescing_and_startup_sync() {
    let (p, c) = MockPort::setup();
    p.tenants(&["tenant-b", "tenant-a", "tenant-b"]);
    p.seed(
        "tenant-a",
        1,
        false,
        vec![gh(1, "a", false), gh(10, "k", true)],
    );
    p.with("tenant-a", |t| {
        t.remote
            .insert(10, Ok(RemoteUpdateStatus::UpdatesAvailable));
    });
    p.seed("tenant-b", 24, false, vec![gh(2, "b", false)]);

    assert_eq!(c.run_startup().await, PhaseRunOutcome::Completed);
    assert_eq!(p.s().startup_order, vec!["tenant-b", "tenant-a"]);
    assert_eq!(p.peak.load(Ordering::SeqCst), 1);
    assert_eq!(p.s().sleeps.len(), 2);
    assert_eq!(p.sha("tenant-a", 0).as_deref(), Some("sha-1"));
    assert_eq!(p.sha("tenant-b", 0).as_deref(), Some("sha-2"));

    assert_eq!(c.run_scheduled_checks().await, PhaseRunOutcome::Completed);
    p.s().now_ms += HOUR_MS;
    p.with("tenant-a", |t| t.sources.push(gh(11, "extra", false)));
    let (rx, rel) = p.gate(|s| &mut s.startup_gate);
    let h0 = spawn(&c, CoordinatorPhase::Startup);
    rx.await.unwrap();
    let h1 = spawn(&c, CoordinatorPhase::Startup);
    let h2 = spawn(&c, CoordinatorPhase::Scheduled);
    let h3 = spawn(&c, CoordinatorPhase::Scheduled);
    tokio::task::yield_now().await;
    assert_eq!(c.snapshot().active_phase, Some(CoordinatorPhase::Startup));
    assert_eq!(
        c.snapshot().queued_phases,
        vec![CoordinatorPhase::Scheduled]
    );
    rel.notify_waiters();
    for h in [h0, h1, h2, h3] {
        assert_eq!(h.await.unwrap(), PhaseRunOutcome::Completed);
    }
    let snap = c.snapshot();
    assert_eq!(snap.startup_runs, 2);
    assert_eq!(snap.scheduled_runs, 2);
    assert_eq!(p.checks("tenant-a"), 3);
}

#[tokio::test]
async fn ticket_t_59_watcher_tracks_intervals_reschedules_pruning_and_notifications() {
    let (p, c) = MockPort::setup();
    p.tenants(&["hourly", "disabled", "daily", "notify-only"]);
    p.seed("hourly", 1, true, vec![gh(1, "h", true)]);
    p.discord("hourly", true, true);
    p.with("hourly", |t| {
        t.remote.insert(1, Ok(RemoteUpdateStatus::UpdatesAvailable));
    });
    p.seed("disabled", 0, true, vec![gh(2, "d", true)]);
    p.seed("daily", 24, false, vec![gh(3, "y", true)]);
    p.seed("notify-only", 1, false, vec![gh(4, "n", true)]);
    p.discord("notify-only", false, false);
    p.with("notify-only", |t| {
        t.remote.insert(4, Ok(RemoteUpdateStatus::UpdatesAvailable));
    });

    c.run_scheduled_checks().await;
    assert_eq!(
        c.snapshot().tenant_schedules["disabled"].next_check_at_ms,
        None
    );

    p.s().now_ms = HOUR_MS;
    c.run_scheduled_checks().await;
    assert_eq!(p.checks("hourly"), 1);
    assert_eq!(p.checks("disabled") + p.checks("daily"), 0);
    let on = p.tenant("hourly");
    assert!(on.checks[0].3 && on.sources[0].last_commit_sha.as_deref() == Some("sha-1"));
    assert!(on.events[0].1 && on.events[0].2);
    assert!(matches!(
        on.events[0].0.kind,
        WatcherEventKind::SourceUpdated { stl_count: 4, .. }
    ));
    let off = p.tenant("notify-only");
    assert_eq!(off.sources[0].last_commit_sha.as_deref(), Some("old-sha-4"));
    assert!(!off.events[0].1 && off.events[0].2);
    assert!(matches!(
        off.events[0].0.kind,
        WatcherEventKind::SourceUpdateAvailable { .. }
    ));

    p.with("hourly", |t| {
        t.settings.interval_hours = 6;
        t.remote.insert(1, Ok(RemoteUpdateStatus::UpToDate));
    });
    p.tenants(&["hourly", "disabled"]);
    p.s().now_ms = 2 * HOUR_MS;
    c.run_scheduled_checks().await;
    let snap = c.snapshot();
    assert_eq!(
        snap.tenant_schedules["hourly"].next_check_at_ms,
        Some(8 * HOUR_MS)
    );
    assert!(!snap.tenant_schedules.contains_key("daily") && p.checks("hourly") == 1);
    p.s().now_ms = 8 * HOUR_MS;
    c.run_scheduled_checks().await;
    assert_eq!(p.checks("hourly"), 2);
}

#[tokio::test]
async fn ticket_t_59_watcher_handles_outages_cancellations_and_shutdown_cleanly() {
    let (p, c) = MockPort::setup();
    p.tenants(&["failing", "healthy"]);
    p.with("failing", |t| {
        t.settings.interval_hours = 1;
        t.fail_list = Some("timeout".into());
    });
    p.seed(
        "healthy",
        1,
        true,
        vec![gh(10, "ok", true), gh(11, "err", true)],
    );
    p.with("healthy", |t| {
        t.remote
            .insert(10, Ok(RemoteUpdateStatus::UpdatesAvailable));
        t.remote.insert(11, Err("rate limited".into()));
    });

    c.run_scheduled_checks().await;
    p.s().now_ms = HOUR_MS;
    assert_eq!(c.run_scheduled_checks().await, PhaseRunOutcome::Completed);
    assert_eq!(p.sha("healthy", 0).as_deref(), Some("sha-10"));
    assert_eq!(p.tenant("healthy").checks[1].1, RemoteUpdateStatus::Unknown);
    assert_eq!(c.snapshot().failed_tenant_phases, 1);

    p.with("failing", |t| {
        t.fail_list = None;
        t.sources.push(gh(20, "slow", false));
    });
    let (rx, _rel) = p.gate(|s| &mut s.sync_gate);
    let slow = spawn(&c, CoordinatorPhase::Startup);
    rx.await.unwrap();
    let queued = spawn(&c, CoordinatorPhase::Scheduled);
    tokio::task::yield_now().await;
    c.cancel_active(CancelReason::ConfigChanged);
    let cancelled = PhaseRunOutcome::Cancelled(CancelReason::ConfigChanged);
    assert_eq!(slow.await.unwrap(), cancelled);
    assert_eq!(queued.await.unwrap(), PhaseRunOutcome::Completed);

    p.s().now_ms = 10 * HOUR_MS;
    let s_sch = CoordinatorPhase::Scheduled;
    let s_st = CoordinatorPhase::Startup;
    cancel_gate(
        &c,
        &p,
        |s| &mut s.remote_gate,
        s_sch,
        CancelReason::NetworkOutage,
    )
    .await;
    cancel_gate(&c, &p, |s| &mut s.sync_gate, s_st, CancelReason::Shutdown).await;
    assert_eq!(
        c.run_scheduled_checks().await,
        PhaseRunOutcome::Cancelled(CancelReason::Shutdown)
    );
    assert!(c.snapshot().is_shutdown);
}

#[tokio::test]
async fn ticket_t_59_watcher_run_loop_restart_survival_and_safety_invariants() {
    let (p, first) = MockPort::setup();
    p.tenants(&["default"]);
    p.seed(
        "default",
        1,
        true,
        vec![gh(1, "a", false), gh(2, "b", true), gh(3, "c", false)],
    );
    p.with("default", |t| {
        t.sync_res.insert(3, Err("transient outage".into()));
        t.remote.insert(2, Ok(RemoteUpdateStatus::UpdatesAvailable));
    });
    let cfg = Some(CancelReason::ConfigChanged);
    p.s().script = VecDeque::from([
        (STARTUP_SYNC_WAIT_MS, cfg, false),
        (STARTUP_SYNC_DELAY_MS, None, false),
        (STARTUP_SYNC_DELAY_MS, None, false),
        (SCHEDULE_POLL_MS, None, false),
        (HOUR_MS, None, false),
        (SCHEDULE_POLL_MS, None, true),
    ]);

    first.run_loop().await;
    assert_eq!(p.sha("default", 0).as_deref(), Some("sha-1"));
    assert_eq!(p.sha("default", 1).as_deref(), Some("sha-2"));
    assert!(p.tenant("default").sources[2].last_synced_at.is_none());
    assert!(first.snapshot().is_shutdown);

    p.with("default", |t| {
        t.sync_res.remove(&3);
    });
    let (p2, second) = MockPort::from_state(Arc::clone(&p.state));
    second.run_startup().await;
    assert_eq!(p2.sha("default", 2).as_deref(), Some("sha-3"));
    assert_eq!(
        p.plans.load(Ordering::SeqCst) + p.prints.load(Ordering::SeqCst),
        0
    );
}

#[test]
fn ticket_t_59_watcher_dropped_runner_never_strands_coalesced_waiter() {
    let (p, c) = MockPort::setup();
    p.tenants(&["default"]);
    p.seed("default", 1, false, vec![gh(1, "kit", false)]);
    let (mut rx, rel) = p.gate(|s| &mut s.startup_gate);

    let mut cx = Context::from_waker(Waker::noop());
    let mut first = Box::pin(c.run_startup());
    assert!(matches!(first.as_mut().poll(&mut cx), Poll::Pending) && rx.try_recv().is_ok());
    let mut dup = Box::pin(c.run_startup());
    assert!(matches!(dup.as_mut().poll(&mut cx), Poll::Pending));
    let mut sched = Box::pin(c.run_scheduled_checks());
    assert!(matches!(sched.as_mut().poll(&mut cx), Poll::Pending));

    drop(first);
    rel.notify_waiters();
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let res = rt.block_on(async { tokio::join!(dup, sched) });
    assert_eq!(
        res,
        (PhaseRunOutcome::Completed, PhaseRunOutcome::Completed)
    );
    assert_eq!(p.sha("default", 0).as_deref(), Some("sha-1"));
    assert!(c.snapshot().tenant_schedules.contains_key("default"));
}
