//! Per-IP WebSocket cap (GRE-376). A network peer, on the runtime LAN
//! listener or an explicit `PP_LISTEN_ADDR` listener, may hold at most
//! [`DEFAULT_MAX_WS_PER_IP`] upgraded sockets at once; the next upgrade gets
//! `429` before it reaches the product routes. The key is the TCP peer address
//! the gateway accepted (`ConnectInfo`), never a header. Desktop loopback
//! upgrades are counted for `/__runtime` but never refused: the loopback peer
//! is the desktop itself.
//!
//! A permit lives as long as the upgraded socket: `handle` puts it on the
//! `101` response, and `serve_connection` moves it into the connection's
//! [`TrackedStream`], which hyper hands to the upgrade handler. The permit
//! drops when that handler drops the socket. A response other than `101`
//! drops the permit at once.
use std::{
    collections::HashMap,
    future::Future,
    io,
    net::IpAddr,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::{Context, Poll},
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_util::{
    sync::{CancellationToken, WaitForCancellationFutureOwned},
    task::task_tracker::TaskTrackerToken,
};

/// How many upgraded WebSockets one network peer address may hold at once.
pub const DEFAULT_MAX_WS_PER_IP: usize = 8;

struct Counts {
    cap: usize,
    /// Capped permits by canonical peer address. Zero entries are removed.
    per_ip: HashMap<IpAddr, usize>,
    /// Every live permit, capped or not, for `/__runtime`.
    total: usize,
}

#[derive(Clone)]
pub(crate) struct WsLimiter(Arc<Mutex<Counts>>);

impl WsLimiter {
    pub(crate) fn new() -> Self {
        Self(Arc::new(Mutex::new(Counts {
            cap: DEFAULT_MAX_WS_PER_IP,
            per_ip: HashMap::new(),
            total: 0,
        })))
    }

    fn counts(&self) -> MutexGuard<'_, Counts> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lower the cap. Raising it above [`DEFAULT_MAX_WS_PER_IP`] or setting
    /// zero is refused, so the production default is the ceiling.
    pub(crate) fn set_cap(&self, cap: usize) -> anyhow::Result<()> {
        anyhow::ensure!(
            (1..=DEFAULT_MAX_WS_PER_IP).contains(&cap),
            "WebSocket cap must be between 1 and {DEFAULT_MAX_WS_PER_IP}"
        );
        self.counts().cap = cap;
        Ok(())
    }

    /// A permit for one upgrade. With `capped`, `None` once `peer` holds the
    /// cap; an uncapped permit is only counted.
    pub(crate) fn acquire(&self, peer: IpAddr, capped: bool) -> Option<WsPermit> {
        let mut counts = self.counts();
        let ip = if capped {
            let ip = peer.to_canonical();
            let held = counts.per_ip.get(&ip).copied().unwrap_or(0);
            if held >= counts.cap {
                return None;
            }
            counts.per_ip.insert(ip, held + 1);
            Some(ip)
        } else {
            None
        };
        counts.total += 1;
        Some(WsPermit {
            limiter: self.clone(),
            ip,
        })
    }

    /// Live permits: upgraded sockets plus upgrades still being answered.
    pub(crate) fn active(&self) -> usize {
        self.counts().total
    }
}

/// One upgraded WebSocket's place under the cap. Dropping it frees the place.
pub(crate) struct WsPermit {
    limiter: WsLimiter,
    ip: Option<IpAddr>,
}

impl Drop for WsPermit {
    fn drop(&mut self) {
        let mut counts = self.limiter.counts();
        counts.total = counts.total.saturating_sub(1);
        if let Some(ip) = self.ip
            && let Some(held) = counts.per_ip.get_mut(&ip)
        {
            *held = held.saturating_sub(1);
            if *held == 0 {
                counts.per_ip.remove(&ip);
            }
        }
    }
}

/// The permit on a `101` response, until the transport takes it. In-process
/// callers of `Gateway::respond` own the transport, so the permit lives as
/// long as they keep the response.
#[derive(Clone)]
pub(crate) struct UpgradePermit {
    _held: Arc<WsPermit>,
}

impl UpgradePermit {
    pub(crate) fn new(permit: WsPermit) -> Self {
        Self {
            _held: Arc::new(permit),
        }
    }
}

/// Where a connection's transport keeps the permit of its upgrade.
#[derive(Clone, Default)]
pub(crate) struct PermitSlot(Arc<Mutex<(bool, Option<UpgradePermit>)>>);

impl PermitSlot {
    pub(crate) fn store(&self, permit: UpgradePermit) {
        let mut cell = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if !cell.0 {
            cell.1 = Some(permit);
        }
    }

    fn close_and_take(&self) -> Option<UpgradePermit> {
        let mut cell = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        cell.0 = true;
        cell.1.take()
    }
}

struct TrackedState<T> {
    inner: Option<T>,
    tracked: Option<TaskTrackerToken>,
}

fn detach_shared<T>(shared: &Mutex<TrackedState<T>>, slot: &PermitSlot) {
    let detached = {
        let mut state = shared.lock().unwrap_or_else(PoisonError::into_inner);
        if state.inner.is_none() && state.tracked.is_none() {
            return;
        }
        (
            state.inner.take(),
            slot.close_and_take(),
            state.tracked.take(),
        )
    };
    drop(detached);
}

/// Connection transport carrying the upgrade permit, listener cancellation,
/// and tracker token; listener cancellation detaches them even while blocked.
pub(crate) struct TrackedStream<T> {
    shared: Arc<Mutex<TrackedState<T>>>,
    slot: PermitSlot,
    cancelled: CancellationToken,
    read_cancel: Option<Pin<Box<WaitForCancellationFutureOwned>>>,
    write_cancel: Option<Pin<Box<WaitForCancellationFutureOwned>>>,
    _close_watcher: Option<tokio::sync::oneshot::Sender<()>>,
}

impl<T: Send + 'static> TrackedStream<T> {
    pub(crate) fn new(
        inner: T,
        slot: PermitSlot,
        cancelled: CancellationToken,
        tracked: TaskTrackerToken,
    ) -> Self {
        let cancelled_now = cancelled.is_cancelled();
        let shared = Arc::new(Mutex::new(if cancelled_now {
            drop((inner, slot.close_and_take(), tracked));
            TrackedState {
                inner: None,
                tracked: None,
            }
        } else {
            TrackedState {
                inner: Some(inner),
                tracked: Some(tracked),
            }
        }));
        let _close_watcher = (!cancelled_now).then(|| {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let (ws, wl, wc) = (Arc::clone(&shared), slot.clone(), cancelled.clone());
            tokio::spawn(async move {
                tokio::select! {
                    biased;
                    _ = wc.cancelled() => detach_shared(&ws, &wl),
                    _ = rx => {}
                }
            });
            tx
        });
        Self {
            shared,
            slot,
            cancelled,
            read_cancel: None,
            write_cancel: None,
            _close_watcher,
        }
    }
}

fn aborted() -> io::Error {
    io::Error::new(io::ErrorKind::ConnectionAborted, "listener stopped")
}

fn poll_cancel(
    cancelled: &CancellationToken,
    slot: &mut Option<Pin<Box<WaitForCancellationFutureOwned>>>,
    cx: &mut Context<'_>,
) -> bool {
    if cancelled.is_cancelled() {
        *slot = None;
        return true;
    }
    let fut = slot.get_or_insert_with(|| Box::pin(cancelled.clone().cancelled_owned()));
    if fut.as_mut().poll(cx).is_ready() {
        *slot = None;
        return true;
    }
    false
}

impl<T> Drop for TrackedStream<T> {
    fn drop(&mut self) {
        let _ = self._close_watcher.take();
        // The service may outlive the transport; free the socket, permit, and tracker now.
        detach_shared(&self.shared, &self.slot);
    }
}

fn poll_io<T: Send + 'static, R>(
    shared: &Arc<Mutex<TrackedState<T>>>,
    slot: &PermitSlot,
    cancelled: &CancellationToken,
    cancel_slot: &mut Option<Pin<Box<WaitForCancellationFutureOwned>>>,
    cx: &mut Context<'_>,
    op: impl FnOnce(&mut T, &mut Context<'_>) -> Poll<io::Result<R>>,
) -> Poll<io::Result<R>> {
    if cancelled.is_cancelled() {
        detach_shared(shared, slot);
        return Poll::Ready(Err(aborted()));
    }
    let poll = {
        let mut state = shared.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(inner) = state.inner.as_mut() else {
            return Poll::Ready(Err(aborted()));
        };
        op(inner, cx)
    };
    match poll {
        Poll::Pending if poll_cancel(cancelled, cancel_slot, cx) => {
            detach_shared(shared, slot);
            Poll::Ready(Err(aborted()))
        }
        other => other,
    }
}

impl<T: AsyncRead + Unpin + Send + 'static> AsyncRead for TrackedStream<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = &mut *self;
        poll_io(
            &this.shared,
            &this.slot,
            &this.cancelled,
            &mut this.read_cancel,
            cx,
            |s, cx| Pin::new(s).poll_read(cx, buf),
        )
    }
}

impl<T: AsyncWrite + Unpin + Send + 'static> AsyncWrite for TrackedStream<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = &mut *self;
        poll_io(
            &this.shared,
            &this.slot,
            &this.cancelled,
            &mut this.write_cancel,
            cx,
            |s, cx| Pin::new(s).poll_write(cx, buf),
        )
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        poll_io(
            &this.shared,
            &this.slot,
            &this.cancelled,
            &mut this.write_cancel,
            cx,
            |s, cx| Pin::new(s).poll_flush(cx),
        )
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        poll_io(
            &this.shared,
            &this.slot,
            &this.cancelled,
            &mut this.write_cancel,
            cx,
            |s, cx| Pin::new(s).poll_shutdown(cx),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticket_t_40_cap_is_per_canonical_ip_and_loopback_is_only_counted() {
        let limiter = WsLimiter::new();
        limiter.set_cap(2).unwrap();
        assert!(limiter.set_cap(0).is_err());
        assert!(limiter.set_cap(DEFAULT_MAX_WS_PER_IP + 1).is_err());
        let a: IpAddr = "192.168.1.20".parse().unwrap();
        let mapped: IpAddr = "::ffff:192.168.1.20".parse().unwrap();
        let b: IpAddr = "192.168.1.21".parse().unwrap();
        let first = limiter.acquire(a, true).unwrap();
        let second = limiter.acquire(mapped, true).unwrap();
        assert!(
            limiter.acquire(a, true).is_none(),
            "IPv4-mapped shares a's budget"
        );
        let other = limiter.acquire(b, true).unwrap();
        let desktop: Vec<_> = (0..DEFAULT_MAX_WS_PER_IP + 1)
            .map(|_| limiter.acquire(a, false).unwrap())
            .collect();
        assert_eq!(limiter.active(), 3 + desktop.len());
        assert!(
            limiter.acquire(a, true).is_none(),
            "uncapped permits do not free capped ones"
        );
        drop(first);
        let again = limiter.acquire(a, true).unwrap();
        drop((second, other, desktop, again));
        assert_eq!(limiter.active(), 0);
        assert!(limiter.counts().per_ip.is_empty());
    }

    #[tokio::test]
    async fn ticket_t_40_tracked_stream_frees_its_permit_when_dropped() {
        use tokio::io::AsyncReadExt;
        let limiter = WsLimiter::new();
        let slot = PermitSlot::default();
        let tracker = tokio_util::task::TaskTracker::new();
        let cancel = CancellationToken::new();
        let (near, mut far) = tokio::io::duplex(64);
        let mut stream = TrackedStream::new(near, slot.clone(), cancel.clone(), tracker.token());
        let permit = limiter.acquire("10.0.0.2".parse().unwrap(), true).unwrap();
        slot.store(UpgradePermit::new(permit));
        assert_eq!(limiter.active(), 1);
        cancel.cancel();
        tracker.close();
        tracker.wait().await;
        assert_eq!(
            limiter.active(),
            0,
            "cancellation drops permit even before polling"
        );
        assert_eq!(far.read(&mut [0u8; 8]).await.unwrap(), 0);
        let err = stream.read(&mut [0u8; 8]).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::ConnectionAborted);
        drop(stream);
    }
}
