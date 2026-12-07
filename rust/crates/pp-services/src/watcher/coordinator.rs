//! Bounded-concurrency source-watcher coordinator (`GRE-431`).

use super::*;
use crate::sync::{RemoteUpdateStatus, update_event_due};
use std::{
    collections::{HashMap, VecDeque},
    future::poll_fn,
    sync::{Arc, Mutex},
    task::{Poll, Waker},
};

#[derive(Default)]
struct QueueState {
    running: bool,
    cycle: u64,
    active_phase: Option<CoordinatorPhase>,
    queued: VecDeque<CoordinatorPhase>,
    waiters: Vec<Waker>,
    outcomes: HashMap<(u64, CoordinatorPhase), PhaseRunOutcome>,
    startup_runs: u64,
    scheduled_runs: u64,
    failed_tenant_phases: u64,
    tenant_schedules: HashMap<String, TenantSchedule>,
}

struct RunnerGuard<'a> {
    queue: &'a Mutex<QueueState>,
    cycle: u64,
}

impl Drop for RunnerGuard<'_> {
    fn drop(&mut self) {
        let waiters = {
            let mut s = lock(self.queue);
            if s.cycle == self.cycle {
                s.running = false;
                s.active_phase = None;
            }
            std::mem::take(&mut s.waiters)
        };
        wake_all(waiters);
    }
}

pub struct SourceWatcherCoordinator<P> {
    port: Arc<P>,
    control: WatcherControl,
    queue: Arc<Mutex<QueueState>>,
}

impl<P> Clone for SourceWatcherCoordinator<P> {
    fn clone(&self) -> Self {
        Self {
            port: Arc::clone(&self.port),
            control: self.control.clone(),
            queue: Arc::clone(&self.queue),
        }
    }
}

impl<P: WatcherPort> SourceWatcherCoordinator<P> {
    pub fn new(port: P) -> Self {
        Self::with_control(Arc::new(port), WatcherControl::new())
    }

    pub fn with_control(port: Arc<P>, control: WatcherControl) -> Self {
        Self {
            port,
            control,
            queue: Arc::default(),
        }
    }

    pub fn cancel_active(&self, reason: CancelReason) {
        self.control.cancel_active(reason);
    }

    pub fn snapshot(&self) -> CoordinatorSnapshot {
        let s = lock(&self.queue);
        CoordinatorSnapshot {
            active_phase: s.active_phase,
            queued_phases: s.queued.iter().copied().collect(),
            startup_runs: s.startup_runs,
            scheduled_runs: s.scheduled_runs,
            failed_tenant_phases: s.failed_tenant_phases,
            is_shutdown: self.control.is_shutdown(),
            tenant_schedules: s.tenant_schedules.clone(),
        }
    }

    pub fn shutdown(&self) {
        self.control.shutdown();
        let waiters = {
            let mut s = lock(&self.queue);
            s.queued.clear();
            std::mem::take(&mut s.waiters)
        };
        wake_all(waiters);
    }

    pub async fn run_startup(&self) -> PhaseRunOutcome {
        self.enqueue_phase(CoordinatorPhase::Startup).await
    }

    pub async fn run_scheduled_checks(&self) -> PhaseRunOutcome {
        self.enqueue_phase(CoordinatorPhase::Scheduled).await
    }

    pub async fn run_loop(&self) {
        let stop = self.control.shutdown_cancellation();
        if !self.port.sleep_ms(STARTUP_SYNC_WAIT_MS, &stop).await || self.control.is_shutdown() {
            return;
        }
        let _ = self.run_startup().await;
        while self.port.sleep_ms(SCHEDULE_POLL_MS, &stop).await && !self.control.is_shutdown() {
            let _ = self.run_scheduled_checks().await;
        }
    }

    async fn enqueue_phase(&self, phase: CoordinatorPhase) -> PhaseRunOutcome {
        loop {
            if self.control.is_shutdown() {
                return PhaseRunOutcome::Cancelled(CancelReason::Shutdown);
            }
            let role = {
                let mut s = lock(&self.queue);
                if s.active_phase != Some(phase) && !s.queued.contains(&phase) {
                    let cur = s.cycle;
                    s.outcomes.remove(&(cur, phase));
                    s.queued.push_back(phase);
                }
                if s.running {
                    Ok(s.cycle)
                } else {
                    s.running = true;
                    s.cycle += 1;
                    Err(s.cycle)
                }
            };
            let target = match role {
                Err(cycle) => return self.drain_queued_phases(cycle, phase).await,
                Ok(target) => target,
            };
            let done = poll_fn(|cx| {
                if self.control.is_shutdown() {
                    return Poll::Ready(Some(PhaseRunOutcome::Cancelled(CancelReason::Shutdown)));
                }
                let mut s = lock(&self.queue);
                if let Some(&res) = s.outcomes.get(&(target, phase)) {
                    return Poll::Ready(Some(res));
                }
                if !s.running || s.cycle > target {
                    return Poll::Ready(None);
                }
                s.waiters.push(cx.waker().clone());
                Poll::Pending
            })
            .await;
            if let Some(res) = done {
                return res;
            }
        }
    }

    async fn drain_queued_phases(&self, cycle: u64, caller: CoordinatorPhase) -> PhaseRunOutcome {
        let queue = &self.queue;
        let _guard = RunnerGuard { queue, cycle };
        let mut out = None;
        loop {
            let next = {
                let mut s = lock(queue);
                if self.control.is_shutdown() {
                    s.queued.clear();
                    return out.unwrap_or(PhaseRunOutcome::Cancelled(CancelReason::Shutdown));
                }
                s.active_phase = s.queued.pop_front();
                s.active_phase
            };
            let Some(phase) = next else {
                return out.unwrap_or(PhaseRunOutcome::Completed);
            };
            let c = self.control.phase_cancellation();
            let reason = self.execute_phase(phase, &c).await;
            let outcome = reason.map_or(PhaseRunOutcome::Completed, PhaseRunOutcome::Cancelled);
            if phase == caller {
                out = Some(outcome);
            }
            let shut = reason == Some(CancelReason::Shutdown);
            let waiters = {
                let mut s = lock(queue);
                s.outcomes.retain(|&(c, _), _| c + 32 > cycle);
                s.outcomes.insert((cycle, phase), outcome);
                if shut {
                    s.queued.clear();
                }
                std::mem::take(&mut s.waiters)
            };
            wake_all(waiters);
        }
    }

    async fn execute_phase(
        &self,
        p: CoordinatorPhase,
        c: &PhaseCancellation,
    ) -> Option<CancelReason> {
        {
            let mut s = lock(&self.queue);
            match p {
                CoordinatorPhase::Startup => s.startup_runs += 1,
                CoordinatorPhase::Scheduled => s.scheduled_runs += 1,
            }
        }
        if let Some(r) = c.reason() {
            return Some(r);
        }
        let now = self.port.now_ms();
        let tenants = match self.port.list_tenant_ids().await {
            Ok(ids) => distinct_tenant_ids(ids),
            Err(WatcherError::Cancelled(r)) => return Some(r),
            Err(e) => {
                self.port
                    .warn(&format!("[source-watcher] List tenants failed: {e}"));
                return None;
            }
        };
        for tid in &tenants {
            if let Some(r) = self.run_tenant_phase(p, tid, now, c).await {
                return Some(r);
            }
        }
        if p == CoordinatorPhase::Scheduled {
            lock(&self.queue)
                .tenant_schedules
                .retain(|id, _| tenants.contains(id));
        }
        c.reason()
    }

    async fn run_tenant_phase(
        &self,
        p: CoordinatorPhase,
        tid: &str,
        now: u64,
        c: &PhaseCancellation,
    ) -> Option<CancelReason> {
        let res = match p {
            CoordinatorPhase::Startup => self.sync_unsynced_for_tenant(tid, c).await,
            CoordinatorPhase::Scheduled => self.run_scheduled_for_tenant(tid, now, c).await,
        };
        let Err(err) = res else { return None };
        if let WatcherError::Cancelled(r) = err {
            return Some(r);
        }
        lock(&self.queue).failed_tenant_phases += 1;
        let msg = format!("[source-watcher] {} failed for {tid}: {err}", p.label());
        self.port.warn(&msg);
        None
    }

    async fn run_scheduled_for_tenant(
        &self,
        tid: &str,
        now: u64,
        c: &PhaseCancellation,
    ) -> WatcherResult<()> {
        c.check()?;
        let cfg = self.port.read_settings(tid).await?;
        let cur = lock(&self.queue).tenant_schedules.get(tid).copied();
        if let Some(s) = cur.filter(|s| s.interval_hours == cfg.interval_hours) {
            if s.next_check_at_ms.is_none_or(|at| now < at) {
                return Ok(());
            }
        } else {
            let next = TenantSchedule::for_interval(cfg.interval_hours, now);
            lock(&self.queue).tenant_schedules.insert(tid.into(), next);
            return Ok(());
        }
        let res = self.run_periodic_update_check(tid, &cfg, c).await;
        if c.reason() == Some(CancelReason::Shutdown) {
            return Err(WatcherError::Cancelled(CancelReason::Shutdown));
        }
        let hours = self.settings_or(tid, Some(&cfg)).await?.interval_hours;
        let next = TenantSchedule::for_interval(hours, self.port.now_ms());
        lock(&self.queue).tenant_schedules.insert(tid.into(), next);
        res
    }

    async fn settings_or(
        &self,
        tid: &str,
        fb: Option<&WatcherSettings>,
    ) -> WatcherResult<WatcherSettings> {
        match self.port.read_settings(tid).await {
            Ok(v) => Ok(v),
            Err(e) if e.is_cancellation() => Err(e),
            Err(e) => fb.cloned().ok_or(e),
        }
    }

    async fn sync_unsynced_for_tenant(
        &self,
        tid: &str,
        c: &PhaseCancellation,
    ) -> WatcherResult<()> {
        c.check()?;
        let srcs = self.port.list_sources(tid).await?;
        for src in srcs
            .into_iter()
            .filter(WatchedSource::is_startup_sync_candidate)
        {
            c.check()?;
            self.run_source_sync(tid, src, false, None, c).await?;
            if !self.port.sleep_ms(STARTUP_SYNC_DELAY_MS, c).await {
                return Err(WatcherError::Cancelled(
                    c.reason().unwrap_or(CancelReason::Shutdown),
                ));
            }
        }
        Ok(())
    }

    async fn run_periodic_update_check(
        &self,
        tid: &str,
        cfg: &WatcherSettings,
        c: &PhaseCancellation,
    ) -> WatcherResult<()> {
        for src in self.collect_remote_updates(tid, c).await? {
            let cur = self.settings_or(tid, Some(cfg)).await?;
            c.check()?;
            if cur.interval_hours == 0 {
                continue;
            }
            if cur.auto_sync_updates {
                self.run_source_sync(tid, src, true, Some(&cur), c).await?;
            } else {
                let res = self
                    .port
                    .notify(tid, &cur, src.into_update_available())
                    .await;
                self.warn_opt("Update notify failed", res)?;
            }
        }
        Ok(())
    }

    async fn collect_remote_updates(
        &self,
        tid: &str,
        c: &PhaseCancellation,
    ) -> WatcherResult<Vec<WatchedSource>> {
        c.check()?;
        let p = &*self.port;
        let mut updates = Vec::new();
        let srcs = p.list_sources(tid).await?;
        for src in srcs.into_iter().filter(WatchedSource::is_git_source) {
            c.check()?;
            let res = p.check_remote_status(tid, &src, c).await;
            let ctx = format!("Remote check failed for {}", src.name);
            let st = self
                .warn_opt(&ctx, res)?
                .unwrap_or(RemoteUpdateStatus::Unknown);
            let emit = update_event_due(src.update_status.as_deref(), st);
            let rec = p
                .record_source_check(tid, src.id, st, p.now_ms(), emit)
                .await;
            let rctx = format!("Check record failed for {}", src.name);
            if self.warn_opt(&rctx, rec)?.is_some() && st == RemoteUpdateStatus::UpdatesAvailable {
                updates.push(src);
            }
        }
        let rec = p.record_last_check_at(tid, p.now_ms()).await;
        Ok(self
            .warn_opt("Update check failed", rec)?
            .map_or_else(Vec::new, |()| updates))
    }

    async fn run_source_sync(
        &self,
        tid: &str,
        src: WatchedSource,
        is_update: bool,
        fb: Option<&WatcherSettings>,
        c: &PhaseCancellation,
    ) -> WatcherResult<()> {
        let ctx = if is_update {
            "Auto-sync"
        } else {
            "Startup sync"
        };
        let kind = match self.port.sync_source(tid, &src, c).await {
            Ok(o) => o.into_event_kind(is_update, src.last_commit_sha.as_deref()),
            Err(e) if e.is_cancellation() => return Err(e),
            Err(e) => {
                let msg = format!("[source-watcher] {ctx} failed for {}: {e}", src.name);
                self.port.warn(&msg);
                WatcherEventKind::SourceSyncFailed {
                    error: e.to_string(),
                }
            }
        };
        let cfg = self.settings_or(tid, fb).await?;
        let nres = self.port.notify(tid, &cfg, src.into_event(kind)).await;
        self.warn_opt(&format!("{ctx} notify failed"), nres)?;
        Ok(())
    }

    fn warn_opt<T>(&self, label: &str, res: WatcherResult<T>) -> WatcherResult<Option<T>> {
        match res {
            Ok(v) => Ok(Some(v)),
            Err(e) if e.is_cancellation() => Err(e),
            Err(e) => {
                self.port.warn(&format!("[source-watcher] {label}: {e}"));
                Ok(None)
            }
        }
    }
}
