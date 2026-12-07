//! The LAN self-test and macOS firewall guidance (GRE-379). It checks, in
//! order, that the LAN listener is bound off loopback (`Bind`), that the host
//! has a routable non-loopback address for it (`Route`), that an optional
//! hostname resolves to that address (`Dns`), and that `GET /health` answers
//! `200` at `<lan address>:<actual port>` (`Reachability`). Loopback is never
//! evidence: a loopback bind, route, name or probe target fails its stage,
//! whatever `127.0.0.1` answers. See
//! docs/network-sharing.md#lan-self-test-and-macos-firewall-guidance-gre-379.
use super::lan::LanListenerStatus;
use serde::Serialize;
use std::{
    future::Future,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    pin::Pin,
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// How long the `Dns` and `Reachability` stages wait by default.
pub const LAN_SELF_TEST_TIMEOUT: Duration = Duration::from_secs(3);
/// The most response bytes read while looking for the status line.
const STATUS_LINE_LIMIT: usize = 1024;

/// The self-test stages, in the order they run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LanSelfTestStage {
    Bind,
    Route,
    Dns,
    Reachability,
}

/// What one stage found. A stage after a failure is `Skipped`, and so is
/// `Dns` when no hostname was given.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LanSelfTestStatus {
    Passed,
    Failed,
    Skipped,
}

/// Why a stage failed. Each variant names the addresses it saw; none carries
/// a credential.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LanSelfTestFailure {
    /// `Bind`: the LAN listener is off, or the gateway is gone.
    ListenerOff,
    /// `Bind`: the listener accepts only loopback connections.
    LoopbackBind { address: SocketAddr },
    /// `Bind`: HTTPS self-test requested while the listener runs plaintext HTTP.
    HttpsNotEnabled,
    /// `Route`: the OS found no route from a wildcard bind to a network.
    NoRoute { error: String },
    /// `Route`: the address is loopback, unspecified, multicast or broadcast.
    NotRoutable { address: IpAddr },
    /// `Route`: the only address is link-local (`169.254.0.0/16`, `fe80::/10`).
    LinkLocalOnly { address: IpAddr },
    /// `Dns`: the hostname did not resolve.
    DnsFailed { host: String, error: String },
    /// `Dns`: the hostname resolved to no address.
    DnsEmpty { host: String },
    /// `Dns`: the hostname resolved only to loopback addresses.
    DnsLoopbackOnly {
        host: String,
        addresses: Vec<IpAddr>,
    },
    /// `Dns`: the hostname resolved, but not to the LAN address.
    DnsMismatch {
        host: String,
        expected: IpAddr,
        addresses: Vec<IpAddr>,
    },
    /// `Reachability`: the target was loopback or unspecified; not probed.
    LoopbackTarget { target: SocketAddr },
    /// `Reachability`: no answer within the timeout.
    Timeout { target: SocketAddr },
    /// `Reachability`: the connection was refused.
    Refused { target: SocketAddr },
    /// `Reachability`: the connection was reset or closed before a response.
    Reset { target: SocketAddr },
    /// `Reachability`: `/health` answered with another status.
    HttpStatus { target: SocketAddr, status: u16 },
    /// `Reachability`: the answer was not an HTTP response.
    InvalidResponse { target: SocketAddr },
    /// `Reachability`: another socket error.
    Io { target: SocketAddr, error: String },
}

/// One stage's result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LanSelfTestStep {
    pub stage: LanSelfTestStage,
    pub status: LanSelfTestStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<LanSelfTestFailure>,
}

/// The overall answer: reachable from the LAN, or the first stage that failed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum LanSelfTestOutcome {
    Reachable {
        url: String,
    },
    Failed {
        stage: LanSelfTestStage,
        failure: LanSelfTestFailure,
    },
}

/// What a user does so another device reaches the listener. It names the
/// address and port the listener actually bound, never the preferred port or
/// loopback.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FirewallGuidance {
    pub platform: &'static str,
    pub lan_address: IpAddr,
    pub actual_port: u16,
    pub requested_port: Option<u16>,
    pub fallback_used: bool,
    pub url: String,
    pub steps: Vec<String>,
}

fn normalize_hostname(raw: &str) -> Option<String> {
    let normalized = raw.trim().trim_end_matches('.').to_ascii_lowercase();
    (!normalized.is_empty()).then_some(normalized)
}

fn format_https_authority(target: SocketAddr, server_name: Option<&str>) -> String {
    let host = server_name.and_then(normalize_hostname).map_or_else(
        || match target.ip() {
            IpAddr::V4(ip) => ip.to_string(),
            IpAddr::V6(ip) => format!("[{ip}]"),
        },
        |h| {
            if h.parse::<Ipv6Addr>().is_ok() {
                format!("[{h}]")
            } else {
                h
            }
        },
    );
    if target.port() == 443 {
        host
    } else {
        format!("{host}:{}", target.port())
    }
}

impl FirewallGuidance {
    fn macos(listener: LanListenerStatus, lan: SocketAddr, hostname: Option<&str>) -> Self {
        let url = if listener.https {
            format!("https://{}", format_https_authority(lan, hostname))
        } else {
            format!("http://{lan}")
        };
        let port = lan.port();
        let fallback = match listener.requested_port {
            Some(requested) if listener.fallback_used => {
                format!(" Port {requested} was in use, so Print Partner listens on port {port}.")
            }
            _ => String::new(),
        };
        let steps = vec![
            "Open System Settings -> Network -> Firewall. If the firewall is on, choose \
             Options…, find Print Partner, and set it to Allow incoming connections."
                .to_owned(),
            "Open System Settings -> Privacy & Security -> Local Network and turn on \
             Print Partner."
                .to_owned(),
            format!(
                "Join the other device to the same network as this Mac. Guest networks and \
                 routers with AP or client isolation stop devices from reaching each other, and \
                 a VPN on either device can route around the local network. Allow TCP port \
                 {port} if another firewall sits between them."
            ),
            format!("On the other device, open {url} and sign in or pair.{fallback}"),
            "Run the LAN self-test again after each change.".to_owned(),
        ];
        Self {
            platform: "macos",
            lan_address: lan.ip(),
            actual_port: port,
            requested_port: listener.requested_port,
            fallback_used: listener.fallback_used,
            url,
            steps,
        }
    }
}

/// The self-test's full answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LanSelfTestReport {
    pub outcome: LanSelfTestOutcome,
    /// One entry per stage, in order.
    pub steps: Vec<LanSelfTestStep>,
    pub listener: LanListenerStatus,
    /// The non-loopback address and actual port, once `Route` passed.
    pub lan_address: Option<SocketAddr>,
    /// Present once `Route` passed, whatever later stages found.
    pub guidance: Option<FirewallGuidance>,
}

impl LanSelfTestReport {
    pub fn is_reachable(&self) -> bool {
        matches!(self.outcome, LanSelfTestOutcome::Reachable { .. })
    }

    /// The stage that failed and why, or `None` when reachable.
    pub fn failure(&self) -> Option<(LanSelfTestStage, &LanSelfTestFailure)> {
        match &self.outcome {
            LanSelfTestOutcome::Failed { stage, failure } => Some((*stage, failure)),
            LanSelfTestOutcome::Reachable { .. } => None,
        }
    }

    /// The result of `stage`.
    pub fn step(&self, stage: LanSelfTestStage) -> Option<&LanSelfTestStep> {
        self.steps.iter().find(|step| step.stage == stage)
    }
}

/// A future a probe returns.
pub type LanProbeFuture<'a, T> = Pin<Box<dyn Future<Output = io::Result<T>> + Send + 'a>>;

/// The network calls the self-test makes, so tests can script each one.
/// [`SystemLanProbe`] makes the real ones. The self-test, not the probe,
/// refuses loopback: it never asks `get_health` for a loopback target.
pub trait LanSelfTestProbe: Send + Sync + 'static {
    /// The local address the OS would send from to reach a network, for a
    /// listener bound to the wildcard `bind_ip` (`0.0.0.0` or `::`).
    fn route(&self, bind_ip: IpAddr) -> io::Result<IpAddr>;
    /// Resolve `host` to addresses.
    fn resolve_host<'a>(&'a self, host: &'a str) -> LanProbeFuture<'a, Vec<IpAddr>>;
    /// `GET /health` at `target` with `Host: <target>`; the response status.
    fn get_health(&self, target: SocketAddr) -> LanProbeFuture<'_, u16>;
    /// HTTPS `GET /health` at `target`, verifying `server_name` (or `target.ip()`)
    /// against `ca_cert_pem` (or OS roots).
    fn get_health_https<'a>(
        &'a self,
        _target: SocketAddr,
        _server_name: Option<&'a str>,
        _ca_cert_pem: Option<&'a str>,
    ) -> LanProbeFuture<'a, u16> {
        Box::pin(async {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "probe does not support HTTPS health checks",
            ))
        })
    }
    /// How long `resolve_host` and `get_health` each may take.
    fn timeout(&self) -> Duration {
        LAN_SELF_TEST_TIMEOUT
    }
}

/// The real probe. `route` connects an unbound UDP socket toward a
/// documentation address (`192.0.2.1` or `2001:db8::1`) and reads the local
/// address the OS chose; a UDP connect sends no packet.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemLanProbe;

impl LanSelfTestProbe for SystemLanProbe {
    fn route(&self, bind_ip: IpAddr) -> io::Result<IpAddr> {
        let (local, remote): (IpAddr, IpAddr) = if bind_ip.is_ipv4() {
            (
                Ipv4Addr::UNSPECIFIED.into(),
                Ipv4Addr::new(192, 0, 2, 1).into(),
            )
        } else {
            (
                Ipv6Addr::UNSPECIFIED.into(),
                Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1).into(),
            )
        };
        let socket = std::net::UdpSocket::bind(SocketAddr::new(local, 0))?;
        socket.connect(SocketAddr::new(remote, 9))?;
        Ok(socket.local_addr()?.ip())
    }

    fn resolve_host<'a>(&'a self, host: &'a str) -> LanProbeFuture<'a, Vec<IpAddr>> {
        Box::pin(async move {
            let addresses = tokio::net::lookup_host((host, 0)).await?;
            Ok(addresses.map(|address| address.ip()).collect())
        })
    }

    fn get_health(&self, target: SocketAddr) -> LanProbeFuture<'_, u16> {
        Box::pin(async move {
            let mut stream = tokio::net::TcpStream::connect(target).await?;
            read_health_status(&mut stream, &target.to_string()).await
        })
    }

    fn get_health_https<'a>(
        &'a self,
        target: SocketAddr,
        server_name: Option<&'a str>,
        ca_cert_pem: Option<&'a str>,
    ) -> LanProbeFuture<'a, u16> {
        let ca = ca_cert_pem.map(str::to_owned);
        let sni = server_name
            .and_then(normalize_hostname)
            .unwrap_or_else(|| target.ip().to_string());
        let host_header = format_https_authority(target, Some(&sni));
        Box::pin(async move {
            let tcp = tokio::net::TcpStream::connect(target).await?;
            let (mut tls, _) = match ca.as_deref() {
                Some(pem) => {
                    pp_net::lan_tls::connect_tls_explicit_root(tcp, Some(pem), &sni).await?
                }
                None => pp_net::lan_tls::connect_tls_platform_root(tcp, &sni).await?,
            };
            read_health_status(&mut tls, &host_header).await
        })
    }
}

async fn read_health_status<S>(stream: &mut S, host_header: &str) -> io::Result<u16>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    if host_header.bytes().any(|b| matches!(b, b'\r' | b'\n')) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let request = format!(
        "GET /health HTTP/1.1\r\nHost: {host_header}\r\nAccept: application/json\r\n\
         Connection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await?;
    stream.flush().await?;
    let mut head = Vec::new();
    let mut chunk = [0; 256];
    while !head.windows(2).any(|pair| pair == b"\r\n") {
        if head.len() >= STATUS_LINE_LIMIT {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        head.extend_from_slice(&chunk[..read]);
    }
    status_code(&head).ok_or_else(|| io::ErrorKind::InvalidData.into())
}

/// The code from an `HTTP/1.x NNN ...` status line.
fn status_code(head: &[u8]) -> Option<u16> {
    let line = head.split(|byte| *byte == b'\r').next()?;
    let line = std::str::from_utf8(line).ok()?;
    let mut parts = line.split(' ');
    let version = parts.next()?;
    let code = parts.next()?;
    if !version.starts_with("HTTP/1.") || code.len() != 3 {
        return None;
    }
    code.parse().ok()
}

fn loopback_or_unspecified(ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    ip.is_loopback() || ip.is_unspecified()
}

/// `Ok` for an address another device on the LAN could connect to.
fn routable(ip: IpAddr) -> Result<IpAddr, LanSelfTestFailure> {
    let ip = ip.to_canonical();
    let broadcast = matches!(ip, IpAddr::V4(v4) if v4.is_broadcast());
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() || broadcast {
        return Err(LanSelfTestFailure::NotRoutable { address: ip });
    }
    let link_local = match ip {
        IpAddr::V4(v4) => v4.is_link_local(),
        IpAddr::V6(v6) => v6.segments()[0] & 0xffc0 == 0xfe80,
    };
    if link_local {
        return Err(LanSelfTestFailure::LinkLocalOnly { address: ip });
    }
    Ok(ip)
}

fn bind(
    listener: LanListenerStatus,
    require_https: bool,
) -> Result<SocketAddr, LanSelfTestFailure> {
    match listener.address {
        Some(address) if listener.enabled => {
            if require_https && !listener.https {
                Err(LanSelfTestFailure::HttpsNotEnabled)
            } else if address.ip().to_canonical().is_loopback() {
                Err(LanSelfTestFailure::LoopbackBind { address })
            } else {
                Ok(address)
            }
        }
        _ => Err(LanSelfTestFailure::ListenerOff),
    }
}

/// The non-loopback address and the actual bound port.
fn route(
    probe: &impl LanSelfTestProbe,
    bound: SocketAddr,
) -> Result<SocketAddr, LanSelfTestFailure> {
    let ip = if bound.ip().is_unspecified() {
        probe
            .route(bound.ip())
            .map_err(|error| LanSelfTestFailure::NoRoute {
                error: error.to_string(),
            })?
    } else {
        bound.ip()
    };
    Ok(SocketAddr::new(routable(ip)?, bound.port()))
}

async fn dns(
    probe: &impl LanSelfTestProbe,
    host: &str,
    lan: IpAddr,
) -> Result<(), LanSelfTestFailure> {
    let failed = |error: String| LanSelfTestFailure::DnsFailed {
        host: host.to_owned(),
        error,
    };
    let resolved = tokio::time::timeout(probe.timeout(), probe.resolve_host(host))
        .await
        .map_err(|_| failed("timed out".to_owned()))?
        .map_err(|error| failed(error.to_string()))?;
    let mut addresses: Vec<IpAddr> = resolved.into_iter().map(|ip| ip.to_canonical()).collect();
    addresses.dedup();
    if addresses.is_empty() {
        return Err(LanSelfTestFailure::DnsEmpty {
            host: host.to_owned(),
        });
    }
    if addresses.iter().all(|ip| loopback_or_unspecified(*ip)) {
        return Err(LanSelfTestFailure::DnsLoopbackOnly {
            host: host.to_owned(),
            addresses,
        });
    }
    if !addresses.contains(&lan) {
        return Err(LanSelfTestFailure::DnsMismatch {
            host: host.to_owned(),
            expected: lan,
            addresses,
        });
    }
    Ok(())
}

async fn reachability(
    probe: &impl LanSelfTestProbe,
    target: SocketAddr,
    https: bool,
    server_name: Option<&str>,
    ca_cert_pem: Option<&str>,
) -> Result<(), LanSelfTestFailure> {
    if loopback_or_unspecified(target.ip()) {
        return Err(LanSelfTestFailure::LoopbackTarget { target });
    }
    let fut = if https {
        probe.get_health_https(target, server_name, ca_cert_pem)
    } else {
        probe.get_health(target)
    };
    let answered = tokio::time::timeout(probe.timeout(), fut)
        .await
        .map_err(|_| LanSelfTestFailure::Timeout { target })?;
    match answered {
        Ok(200) => Ok(()),
        Ok(status) => Err(LanSelfTestFailure::HttpStatus { target, status }),
        Err(error) => Err(match error.kind() {
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => {
                LanSelfTestFailure::Timeout { target }
            }
            io::ErrorKind::ConnectionRefused => LanSelfTestFailure::Refused { target },
            io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::UnexpectedEof => LanSelfTestFailure::Reset { target },
            io::ErrorKind::InvalidData => LanSelfTestFailure::InvalidResponse { target },
            _ => LanSelfTestFailure::Io {
                target,
                error: error.to_string(),
            },
        }),
    }
}

/// Run every stage for `listener`, stopping at the first failure.
pub(super) async fn run(
    listener: LanListenerStatus,
    probe: &impl LanSelfTestProbe,
    hostname: Option<&str>,
    ca_cert_pem: Option<&str>,
    require_https: bool,
) -> LanSelfTestReport {
    use LanSelfTestStage::{Bind, Dns, Reachability, Route};
    let step = |stage| LanSelfTestStep {
        stage,
        status: LanSelfTestStatus::Skipped,
        failure: None,
    };
    let mut report = LanSelfTestReport {
        // Replaced below once the stages ran.
        outcome: LanSelfTestOutcome::Failed {
            stage: Bind,
            failure: LanSelfTestFailure::ListenerOff,
        },
        steps: [Bind, Route, Dns, Reachability].map(step).to_vec(),
        listener,
        lan_address: None,
        guidance: None,
    };
    let checked = async {
        let bound = report.record(Bind, bind(listener, require_https))?;
        let lan = report.record(Route, route(probe, bound))?;
        report.lan_address = Some(lan);
        report.guidance = Some(FirewallGuidance::macos(listener, lan, None));
        let mut verified_host: Option<String> = None;
        if let Some(host) = hostname.and_then(normalize_hostname) {
            let resolved = dns(probe, &host, lan.ip()).await;
            report.record(Dns, resolved)?;
            verified_host = Some(host);
            if listener.https {
                report.guidance = Some(FirewallGuidance::macos(
                    listener,
                    lan,
                    verified_host.as_deref(),
                ));
            }
        }
        let reached = reachability(
            probe,
            lan,
            listener.https,
            verified_host.as_deref(),
            ca_cert_pem,
        )
        .await;
        report.record(Reachability, reached)?;
        let url = if listener.https {
            format!(
                "https://{}",
                format_https_authority(lan, verified_host.as_deref())
            )
        } else {
            format!("http://{lan}")
        };
        Ok(url)
    }
    .await;
    report.outcome = match checked {
        Ok(url) => LanSelfTestOutcome::Reachable { url },
        Err((stage, failure)) => LanSelfTestOutcome::Failed { stage, failure },
    };
    report
}

impl LanSelfTestReport {
    /// Mark `stage` passed or failed; a failure carries its stage onward.
    fn record<T>(
        &mut self,
        stage: LanSelfTestStage,
        result: Result<T, LanSelfTestFailure>,
    ) -> Result<T, (LanSelfTestStage, LanSelfTestFailure)> {
        let failure = result.as_ref().err().cloned();
        if let Some(step) = self.steps.iter_mut().find(|step| step.stage == stage) {
            step.status = match failure {
                Some(_) => LanSelfTestStatus::Failed,
                None => LanSelfTestStatus::Passed,
            };
            step.failure = failure;
        }
        result.map_err(|failure| (stage, failure))
    }
}

#[cfg(test)]
mod tests {
    use super::read_health_status;
    use std::{
        io,
        pin::Pin,
        task::{Context, Poll},
    };
    use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

    #[derive(Default)]
    struct FlushGate {
        written: bool,
        flushed: bool,
        pos: usize,
    }
    impl AsyncRead for FlushGate {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            if !self.flushed {
                return Poll::Ready(Err(io::Error::new(io::ErrorKind::WouldBlock, "unflushed")));
            }
            let reply = b"HTTP/1.1 200 OK\r\n\r\n";
            let n = (reply.len() - self.pos).min(buf.remaining());
            buf.put_slice(&reply[self.pos..self.pos + n]);
            self.pos += n;
            Poll::Ready(Ok(()))
        }
    }
    impl AsyncWrite for FlushGate {
        fn poll_write(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            self.written = true;
            Poll::Ready(Ok(buf.len()))
        }
        fn poll_flush(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            self.flushed |= self.written;
            Poll::Ready(Ok(()))
        }
        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn read_health_status_flushes_buffered_request_before_reading() {
        let mut s = FlushGate::default();
        assert_eq!(
            read_health_status(&mut s, "bench.local:8443")
                .await
                .unwrap(),
            200
        );
    }
}
