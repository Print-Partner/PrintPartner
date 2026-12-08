//! The runtime LAN listener (GRE-374). Desktop startup keeps it off. When the
//! user turns it on, it accepts connections on a second socket and hands them
//! to the same admission as the loopback listener, marked with [`LanRequest`]
//! so Host and Origin are checked as on an explicit network listener. Turning
//! it off closes only that socket and its connections. See
//! docs/network-sharing.md#runtime-lan-listener-toggle-and-port-fallback-gre-374.
//! It never binds until a [`LanAuthReady`] gate reports that a LAN peer could
//! sign in or pair (GRE-375); with no gate it stays off.
use super::GatewayState;
use super::lan_self_test::{LanSelfTestProbe, LanSelfTestReport, SystemLanProbe};
use pp_net::lan_tls::{LanTlsHandle, LanTlsInfo};
use serde::Serialize;
use std::{
    future::Future,
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    pin::Pin,
    sync::{Arc, Weak, atomic::Ordering},
    time::Duration,
};
use tokio::{net::TcpListener, task::JoinHandle};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

/// The port the LAN listener asks for first.
pub const DEFAULT_LAN_PORT: u16 = 8080;
/// Maximum simultaneous unauthenticated TLS handshakes on the LAN listener.
pub const DEFAULT_MAX_PENDING_TLS_HANDSHAKES: usize = 32;
/// How many ports after the preferred one are tried before the OS picks one.
pub const LAN_FALLBACK_SCAN_COUNT: u16 = 10;
const JOIN_BOUND: Duration = Duration::from_secs(1);
const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// Where the LAN listener binds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LanListenerConfig {
    pub bind_ip: IpAddr,
    /// `0` lets the OS choose a port and is never reported as a fallback.
    pub preferred_port: u16,
}

impl Default for LanListenerConfig {
    fn default() -> Self {
        Self {
            bind_ip: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            preferred_port: DEFAULT_LAN_PORT,
        }
    }
}

/// What `/__runtime` and the desktop report about the LAN listener.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct LanListenerStatus {
    pub enabled: bool,
    pub https: bool,
    pub address: Option<SocketAddr>,
    pub requested_port: Option<u16>,
    pub actual_port: Option<u16>,
    pub fallback_used: bool,
}

impl LanListenerStatus {
    /// The listener is off: no socket, no task.
    pub const OFF: Self = Self {
        enabled: false,
        https: false,
        address: None,
        requested_port: None,
        actual_port: None,
        fallback_used: false,
    };

    fn bound(config: LanListenerConfig, address: SocketAddr, https: bool) -> Self {
        Self {
            enabled: true,
            https,
            address: Some(address),
            requested_port: Some(config.preferred_port),
            actual_port: Some(address.port()),
            fallback_used: config.preferred_port != 0 && address.port() != config.preferred_port,
        }
    }
}

/// Request extension inserted on every request accepted over the LAN HTTPS
/// listener, carrying the configured DNS SANs admitted alongside literal IPs.
#[derive(Clone, Debug)]
pub struct LanHttps {
    allowed_dns_names: Arc<[String]>,
}

impl LanHttps {
    pub(super) fn new(allowed_dns_names: Arc<[String]>) -> Self {
        Self { allowed_dns_names }
    }

    pub fn allowed_dns_names(&self) -> &[String] {
        &self.allowed_dns_names
    }
}

/// A private IPv4 address (10/8, 172.16/12, 192.168/16): what a home network
/// hands out. Public, carrier-grade NAT, link-local and IPv6 addresses are
/// not treated as the home network.
pub fn home_address(ip: IpAddr) -> Option<Ipv4Addr> {
    match ip.to_canonical() {
        IpAddr::V4(ip) if ip.is_private() => Some(ip),
        _ => None,
    }
}

/// Whether a peer the LAN listener accepted is inside the home network: a
/// private IPv4 address, or this computer itself. A connection that a router
/// forwarded from the internet keeps its public source address and fails.
pub fn is_home_peer(peer: IpAddr) -> bool {
    peer.to_canonical().is_loopback() || home_address(peer).is_some()
}

/// Request extension the gateway inserts on every request the LAN listener
/// accepted. Composition layers read it to apply network admission; it is
/// never derived from anything the client sends.
#[derive(Clone, Copy, Debug, Default)]
pub struct LanRequest;

/// Why the LAN auth readiness check gave no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LanAuthCheckError {
    /// Storage was busy, stopping or failed.
    Unavailable,
}

/// Answers whether a LAN peer could authenticate right now: a configured
/// password, a live pairing code, or a live paired device session. The
/// gateway asks before each enable that would bind a socket. `pp-core`
/// implements it over storage, so the gateway never depends on `pp-storage`.
pub trait LanAuthReady: Send + Sync + 'static {
    fn ready(&self) -> Pin<Box<dyn Future<Output = Result<bool, LanAuthCheckError>> + Send>>;
}

/// Why the LAN listener could not be changed. The listener stays as it was.
#[derive(Debug)]
pub enum LanError {
    /// No readiness gate, or nobody could sign in or pair from the network yet.
    AuthRequired,
    /// The readiness check failed; the LAN listener stays off.
    AuthCheckUnavailable,
    /// The gateway is draining or stopped; the LAN listener stays off.
    Stopping,
    /// The listener already runs with another configuration. Disable it first.
    Reconfigure { current: LanListenerStatus },
    /// No port could be bound; the LAN listener stays off.
    Bind(io::Error),
    /// The gateway's runtime is gone.
    Unavailable,
}

impl std::fmt::Display for LanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AuthRequired => {
                f.write_str("LAN access needs a password, a pairing code or a paired device first")
            }
            Self::AuthCheckUnavailable => f.write_str("LAN auth readiness check unavailable"),
            Self::Stopping => f.write_str("Runtime is stopping"),
            Self::Reconfigure { .. } => f.write_str(
                "LAN listener already enabled with another configuration; disable it first",
            ),
            Self::Bind(error) => write!(f, "LAN listener bind failed: {error}"),
            Self::Unavailable => f.write_str("Gateway unavailable"),
        }
    }
}

impl std::error::Error for LanError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Bind(error) => Some(error),
            _ => None,
        }
    }
}

/// Bind the preferred port, then, while the port is taken
/// ([`lan_port_taken`]), each of the next [`LAN_FALLBACK_SCAN_COUNT`] ports
/// (stopping at `u16::MAX`), then an OS port. Any other error ends the
/// search. `bind` is the socket call, so tests can script each attempt.
pub fn bind_lan_using<L>(
    config: LanListenerConfig,
    mut bind: impl FnMut(SocketAddr) -> io::Result<L>,
) -> io::Result<L> {
    let at = |port| SocketAddr::new(config.bind_ip, port);
    let preferred = config.preferred_port;
    if preferred == 0 {
        return bind(at(0));
    }
    let candidates = std::iter::once(Some(preferred))
        .chain((1..=LAN_FALLBACK_SCAN_COUNT).map(|offset| preferred.checked_add(offset)))
        .map_while(|port| port);
    for port in candidates {
        match bind(at(port)) {
            Err(error) if lan_port_taken(&error, cfg!(windows)) => {}
            other => return other,
        }
    }
    bind(at(0))
}

/// Whether a bind error means another program holds or reserves the port,
/// so the next port is worth trying. `AddrInUse` everywhere. On Windows also
/// `PermissionDenied` (`WSAEACCES`): Windows answers that for a port inside a
/// range Hyper-V, WSL or Docker Desktop reserved (`netsh interface ipv4 show
/// excludedportrange protocol=tcp`), and for one another program holds with
/// `SO_EXCLUSIVEADDRUSE` (GRE-1680). Elsewhere it means a privileged port,
/// which the next port does not fix.
pub fn lan_port_taken(error: &io::Error, windows: bool) -> bool {
    match error.kind() {
        io::ErrorKind::AddrInUse => true,
        io::ErrorKind::PermissionDenied => windows,
        _ => false,
    }
}

struct RunningLan {
    config: LanListenerConfig,
    tls: Option<LanTlsHandle>,
    stop: CancellationToken,
    accept_task: JoinHandle<anyhow::Result<()>>,
    connections: TaskTracker,
}

impl RunningLan {
    /// Stop accepting, close this listener's connections, and drop its socket.
    async fn stop(self) {
        self.stop.cancel();
        self.connections.close();
        let mut accept = self.accept_task;
        if tokio::time::timeout(JOIN_BOUND, &mut accept).await.is_err() {
            accept.abort();
            let _ = accept.await;
        }
        if tokio::time::timeout(JOIN_BOUND, self.connections.wait())
            .await
            .is_err()
        {
            eprintln!("LAN connections did not close within {JOIN_BOUND:?}");
        }
    }
}

struct LanSnapshot {
    status: LanListenerStatus,
    tls: Option<LanTlsHandle>,
    generation: u64,
}

/// Owned by `GatewayState`. Enable and disable are serialized by `running`;
/// `status` and `tls_info` read from one atomic `snapshot`.
pub(super) struct LanManager {
    running: tokio::sync::Mutex<Option<RunningLan>>,
    snapshot: std::sync::Mutex<LanSnapshot>,
    closed: std::sync::atomic::AtomicBool,
    max_pending_tls: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    last_tls_permits: std::sync::Mutex<Option<Arc<tokio::sync::Semaphore>>>,
    /// `None` refuses every enable: the listener fails closed.
    auth: std::sync::Mutex<Option<Arc<dyn LanAuthReady>>>,
}

impl LanManager {
    pub(super) fn new() -> Self {
        Self {
            running: tokio::sync::Mutex::new(None),
            snapshot: std::sync::Mutex::new(LanSnapshot {
                status: LanListenerStatus::OFF,
                tls: None,
                generation: 0,
            }),
            closed: std::sync::atomic::AtomicBool::new(false),
            max_pending_tls: std::sync::atomic::AtomicUsize::new(
                DEFAULT_MAX_PENDING_TLS_HANDSHAKES,
            ),
            #[cfg(test)]
            last_tls_permits: std::sync::Mutex::new(None),
            auth: std::sync::Mutex::new(None),
        }
    }

    #[cfg(test)]
    pub(super) fn set_max_pending_tls_handshakes(&self, cap: usize) {
        self.max_pending_tls.store(cap.max(1), Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(super) fn last_tls_handshake_available_permits(&self) -> Option<usize> {
        self.last_tls_permits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|sem| sem.available_permits())
    }

    pub(super) fn set_auth_ready(&self, gate: Arc<dyn LanAuthReady>) {
        *self
            .auth
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(gate);
    }

    /// `Ok` only when the gate answers that a LAN peer can authenticate.
    async fn require_auth(&self) -> Result<(), LanError> {
        let gate = self
            .auth
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .ok_or(LanError::AuthRequired)?;
        match gate.ready().await {
            Ok(true) => Ok(()),
            Ok(false) => Err(LanError::AuthRequired),
            Err(LanAuthCheckError::Unavailable) => Err(LanError::AuthCheckUnavailable),
        }
    }

    pub(super) fn snapshot(&self) -> (LanListenerStatus, Option<LanTlsInfo>) {
        let guard = self
            .snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (guard.status, guard.tls.as_ref().map(LanTlsHandle::info))
    }

    pub(super) fn status(&self) -> LanListenerStatus {
        self.snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .status
    }

    pub(super) fn tls_info(&self) -> Option<LanTlsInfo> {
        self.snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .tls
            .as_ref()
            .map(LanTlsHandle::info)
    }

    fn snapshot_for_self_test(&self) -> (LanListenerStatus, Option<(String, u64)>, u64) {
        let guard = self
            .snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let tls = guard.tls.as_ref().map(|t| {
            let (info, rev) = t.info_with_revision();
            (info.leaf_fingerprint_sha256, rev)
        });
        (guard.status, tls, guard.generation)
    }

    fn set_snapshot(&self, status: LanListenerStatus, tls: Option<LanTlsHandle>) {
        let mut guard = self
            .snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let generation = guard.generation.wrapping_add(1);
        *guard = LanSnapshot {
            status,
            tls,
            generation,
        };
    }

    /// Refuse later enables and stop the listener. `Gateway::stop` calls this
    /// before it closes the loopback listener.
    pub(super) async fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.disable().await;
    }

    async fn disable(&self) {
        let mut running = self.running.lock().await;
        let lan = running.take();
        // Publish OFF and bump generation before freeing the socket.
        self.set_snapshot(LanListenerStatus::OFF, None);
        if let Some(lan) = lan {
            lan.stop().await;
        }
    }
}

fn same_tls(current: &Option<LanTlsHandle>, next: &Option<LanTlsHandle>) -> bool {
    match (current, next) {
        (None, None) => true,
        (Some(a), Some(b)) => a.same_handle(b),
        _ => false,
    }
}

async fn enable(
    state: Arc<GatewayState>,
    config: LanListenerConfig,
    tls: Option<LanTlsHandle>,
    bind: impl FnMut(SocketAddr) -> io::Result<std::net::TcpListener>,
) -> Result<LanListenerStatus, LanError> {
    let manager = &state.lan;
    let mut running = manager.running.lock().await;
    if manager.closed.load(Ordering::SeqCst) || state.stopping() {
        return Err(LanError::Stopping);
    }
    if let Some(current) = running.as_ref() {
        let status = manager.status();
        return if current.config == config && same_tls(&current.tls, &tls) {
            Ok(status)
        } else {
            Err(LanError::Reconfigure { current: status })
        };
    }
    let https = tls.is_some();
    // Fail closed before any socket exists.
    manager.require_auth().await?;
    let listener = bind_lan_using(config, bind)
        .and_then(|listener| {
            listener.set_nonblocking(true)?;
            TcpListener::from_std(listener)
        })
        .map_err(LanError::Bind)?;
    let address = listener.local_addr().map_err(LanError::Bind)?;
    let stop = CancellationToken::new();
    let connections = TaskTracker::new();
    let pending_tls = https.then(|| {
        let cap = manager.max_pending_tls.load(Ordering::Relaxed).max(1);
        Arc::new(tokio::sync::Semaphore::new(cap))
    });
    #[cfg(test)]
    {
        *manager
            .last_tls_permits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = pending_tls.clone();
    }
    let accept_task = {
        let (stop, connections, state, tls) = (
            stop.clone(),
            connections.clone(),
            Arc::downgrade(&state),
            tls.clone(),
        );
        tokio::spawn(accept(listener, state, stop, connections, tls, pending_tls))
    };
    let status = LanListenerStatus::bound(config, address, https);
    *running = Some(RunningLan {
        config,
        tls: tls.clone(),
        stop,
        accept_task,
        connections,
    });
    manager.set_snapshot(status, tls);
    eprintln!("LAN listener on {address}");
    Ok(status)
}

async fn accept(
    mut listener: TcpListener,
    state: Weak<GatewayState>,
    stop: CancellationToken,
    connections: TaskTracker,
    tls: Option<LanTlsHandle>,
    pending_tls: Option<Arc<tokio::sync::Semaphore>>,
) -> anyhow::Result<()> {
    loop {
        let (stream, peer) = tokio::select! {
            biased;
            _ = stop.cancelled() => break,
            next = axum::serve::Listener::accept(&mut listener) => next,
        };
        let Some(state) = state.upgrade() else { break };
        if let (Some(handle), Some(pending)) = (tls.as_ref(), pending_tls.as_ref()) {
            let Ok(permit) = Arc::clone(pending).try_acquire_owned() else {
                drop(stream);
                continue;
            };
            let acceptor = handle.acceptor();
            let dns = acceptor.allowed_dns_names();
            let stop_conn = stop.clone();
            let conns = connections.clone();
            connections.spawn(async move {
                let accepted = {
                    let _permit = permit;
                    tokio::select! {
                        biased;
                        _ = stop_conn.cancelled() => return,
                        res = tokio::time::timeout(TLS_HANDSHAKE_TIMEOUT, acceptor.accept(stream)) => res,
                    }
                };
                let Ok(Ok(tls_stream)) = accepted else {
                    return;
                };
                if stop_conn.is_cancelled() {
                    return;
                }
                super::serve_connection(
                    &conns,
                    state,
                    (tls_stream, peer),
                    stop_conn,
                    super::ConnectionKind::LanHttps(dns),
                );
            });
        } else {
            super::serve_connection(
                &connections,
                state,
                (stream, peer),
                stop.clone(),
                super::ConnectionKind::LanHttp,
            );
        }
    }
    Ok(())
}

/// Turns the LAN listener on and off while the gateway runs. Each call runs on
/// the gateway's own runtime, so a desktop shell may call it from any runtime.
#[derive(Clone)]
pub struct LanListenerControl {
    state: Weak<GatewayState>,
    runtime: tokio::runtime::Handle,
}

impl LanListenerControl {
    pub(super) fn new(state: &Arc<GatewayState>) -> Self {
        Self {
            state: Arc::downgrade(state),
            runtime: state.runtime.clone(),
        }
    }

    /// Bind and start the LAN listener. Enabling again with the same
    /// configuration returns the current status.
    pub async fn enable(&self, config: LanListenerConfig) -> Result<LanListenerStatus, LanError> {
        self.enable_using(config, std::net::TcpListener::bind).await
    }

    /// `enable` with a scripted socket call, for tests of the port fallback.
    pub async fn enable_using(
        &self,
        config: LanListenerConfig,
        bind: impl FnMut(SocketAddr) -> io::Result<std::net::TcpListener> + Send + 'static,
    ) -> Result<LanListenerStatus, LanError> {
        let state = self.state.upgrade().ok_or(LanError::Unavailable)?;
        self.runtime
            .spawn(enable(state, config, None, bind))
            .await
            .map_err(|_| LanError::Unavailable)?
    }

    /// Bind and start the LAN HTTPS listener with `tls`.
    pub async fn enable_https(
        &self,
        config: LanListenerConfig,
        tls: LanTlsHandle,
    ) -> Result<LanListenerStatus, LanError> {
        self.enable_https_using(config, tls, std::net::TcpListener::bind)
            .await
    }

    /// `enable_https` with a scripted socket call, for tests of the port fallback.
    pub async fn enable_https_using(
        &self,
        config: LanListenerConfig,
        tls: LanTlsHandle,
        bind: impl FnMut(SocketAddr) -> io::Result<std::net::TcpListener> + Send + 'static,
    ) -> Result<LanListenerStatus, LanError> {
        let state = self.state.upgrade().ok_or(LanError::Unavailable)?;
        self.runtime
            .spawn(enable(state, config, Some(tls), bind))
            .await
            .map_err(|_| LanError::Unavailable)?
    }

    /// Live TLS certificate fingerprints, SANs, and validity when HTTPS is active.
    pub fn tls_info(&self) -> Option<LanTlsInfo> {
        self.state.upgrade().and_then(|state| state.lan.tls_info())
    }

    /// Stop the LAN listener and its connections. The loopback listener,
    /// desktop sessions, printer watchers and runtime workers keep running.
    /// Disabling a listener that is off does nothing.
    pub async fn disable(&self) -> Result<(), LanError> {
        let Some(state) = self.state.upgrade() else {
            return Ok(());
        };
        self.runtime
            .spawn(async move { state.lan.disable().await })
            .await
            .map_err(|_| LanError::Unavailable)
    }

    pub fn status(&self) -> LanListenerStatus {
        self.state
            .upgrade()
            .map_or(LanListenerStatus::OFF, |state| state.lan.status())
    }

    /// Check that another device on the LAN could reach the listener, with
    /// the real network calls and optionally `hostname` (GRE-379).
    pub async fn self_test(&self, hostname: Option<&str>) -> LanSelfTestReport {
        self.run_self_test(SystemLanProbe, hostname, None, false)
            .await
    }

    /// `self_test` for an HTTPS LAN listener using optional explicit CA PEM.
    pub async fn self_test_https(
        &self,
        hostname: Option<&str>,
        ca_cert_pem: Option<&str>,
    ) -> LanSelfTestReport {
        self.run_self_test(SystemLanProbe, hostname, ca_cert_pem, true)
            .await
    }

    /// `self_test` with scripted network calls. Runs on the gateway's runtime
    /// against the listener's current status; a gone gateway fails at `Bind`.
    pub async fn self_test_with(
        &self,
        probe: impl LanSelfTestProbe,
        hostname: Option<&str>,
    ) -> LanSelfTestReport {
        self.run_self_test(probe, hostname, None, false).await
    }

    /// `self_test_with` passing an optional CA PEM for HTTPS reachability probes.
    pub async fn self_test_with_ca(
        &self,
        probe: impl LanSelfTestProbe,
        hostname: Option<&str>,
        ca_cert_pem: Option<&str>,
    ) -> LanSelfTestReport {
        self.run_self_test(probe, hostname, ca_cert_pem, true).await
    }

    async fn run_self_test(
        &self,
        probe: impl LanSelfTestProbe,
        hostname: Option<&str>,
        ca_cert_pem: Option<&str>,
        require_https: bool,
    ) -> LanSelfTestReport {
        async fn stale(s: LanListenerStatus, https: bool) -> LanSelfTestReport {
            super::lan_self_test::run(s, &SystemLanProbe, None, None, None, https).await
        }
        let weak = self.state.clone();
        let (h, ca) = (hostname.map(str::to_owned), ca_cert_pem.map(str::to_owned));
        let checked = self.runtime.spawn(async move {
            let Some((s0, tls0, g0)) = weak.upgrade().map(|s| s.lan.snapshot_for_self_test())
            else {
                return stale(LanListenerStatus::OFF, require_https).await;
            };
            let mut r = super::lan_self_test::run(
                s0,
                &probe,
                h.as_deref(),
                ca.as_deref(),
                tls0.as_ref().map(|(fp, _)| fp.as_str()),
                require_https,
            )
            .await;
            let (s1, tls1, g1) = weak
                .upgrade()
                .map_or((LanListenerStatus::OFF, None, g0.wrapping_add(1)), |s| {
                    s.lan.snapshot_for_self_test()
                });
            if g1 != g0 || s1 != s0 || tls1 != tls0 {
                if super::lan_self_test::bind_fails(s1, require_https) {
                    return stale(s1, require_https).await;
                }
                r.invalidate_changed(s1, s1 == s0);
            }
            r
        });
        match checked.await {
            Ok(r) => r,
            Err(_) => stale(LanListenerStatus::OFF, require_https).await,
        }
    }
}
