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

#[derive(Clone, Debug, PartialEq, Eq)]
struct ParsedHost {
    lookup: String,
    authority_host: String,
    sni: String,
}

/// Validate an HTTPS hostname via `LanAddress::parse` and preserve trailing-dot semantics.
fn parse_https_hostname(raw: &str) -> Result<Option<ParsedHost>, String> {
    let t = raw.trim();
    if t.is_empty() {
        return Ok(None);
    }
    let Ok(addr) = pp_net::lan_tls::LanAddress::parse(t) else {
        return Err(t.to_owned());
    };
    let sni = addr.canonical_label();
    if let Some(ip) = addr.as_ip() {
        let authority_host = match ip {
            IpAddr::V4(v4) => v4.to_string(),
            IpAddr::V6(v6) => format!("[{v6}]"),
        };
        return Ok(Some(ParsedHost {
            lookup: sni.clone(),
            authority_host,
            sni,
        }));
    }
    let host = if t.ends_with('.') {
        format!("{sni}.")
    } else {
        sni.clone()
    };
    Ok(Some(ParsedHost {
        lookup: host.clone(),
        authority_host: host,
        sni,
    }))
}

fn format_https_authority(target: SocketAddr, authority_host: Option<&str>) -> String {
    let host = match authority_host {
        Some(h) => h.to_owned(),
        None => match target.ip() {
            IpAddr::V4(ip) => ip.to_string(),
            IpAddr::V6(ip) => format!("[{ip}]"),
        },
    };
    if target.port() == 443 {
        host
    } else {
        format!("{host}:{}", target.port())
    }
}

impl FirewallGuidance {
    fn macos(listener: LanListenerStatus, lan: SocketAddr, authority_host: Option<&str>) -> Self {
        let url = if listener.https {
            format!("https://{}", format_https_authority(lan, authority_host))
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
    /// HTTPS `GET /health` at `target`, verifying `server_name` (or `target.ip()`),
    /// `ca_cert_pem` (or OS roots), and optional `expected_leaf_sha256` before sending HTTP.
    fn get_health_https<'a>(
        &'a self,
        _target: SocketAddr,
        _server_name: Option<&'a str>,
        _ca_cert_pem: Option<&'a str>,
        _expected_leaf_sha256: Option<&'a str>,
    ) -> LanProbeFuture<'a, (u16, Option<String>)> {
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
        expected_leaf_sha256: Option<&'a str>,
    ) -> LanProbeFuture<'a, (u16, Option<String>)> {
        let ca = ca_cert_pem.map(str::to_owned);
        let expected_leaf = expected_leaf_sha256.map(str::to_owned);
        let parsed = match server_name.map(parse_https_hostname) {
            Some(Err(_)) => {
                return Box::pin(async {
                    Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid name"))
                });
            }
            Some(Ok(opt)) => opt,
            None => None,
        };
        let (sni, authority_host) = match parsed {
            Some(p) => (p.sni, Some(p.authority_host)),
            None => (target.ip().to_string(), None),
        };
        let host_header = format_https_authority(target, authority_host.as_deref());
        Box::pin(async move {
            let tcp = tokio::net::TcpStream::connect(target).await?;
            let map_tls = |err: io::Error| {
                if err.kind() == io::ErrorKind::InvalidData {
                    io::Error::other(err)
                } else {
                    err
                }
            };
            let (mut tls, peer_fp) = match ca.as_deref() {
                Some(pem) => pp_net::lan_tls::connect_tls_explicit_root(tcp, Some(pem), &sni)
                    .await
                    .map_err(map_tls)?,
                None => pp_net::lan_tls::connect_tls_platform_root(tcp, &sni)
                    .await
                    .map_err(map_tls)?,
            };
            if expected_leaf
                .as_deref()
                .is_some_and(|want| peer_fp.as_deref() != Some(want))
            {
                return Err(io::Error::other(
                    "TLS peer certificate does not match active listener",
                ));
            }
            Ok((read_health_status(&mut tls, &host_header).await?, peer_fp))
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

pub(super) fn bind_fails(listener: LanListenerStatus, require_https: bool) -> bool {
    bind(listener, require_https).is_err()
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

async fn with_optional_timeout<F: Future>(dur: Duration, fut: F) -> Result<F::Output, ()> {
    if tokio::time::Instant::now().checked_add(dur).is_some() {
        tokio::time::timeout(dur, fut).await.map_err(|_| ())
    } else {
        Ok(fut.await)
    }
}

async fn dns(
    probe: &impl LanSelfTestProbe,
    host: &str,
    lan: IpAddr,
) -> Result<Vec<IpAddr>, LanSelfTestFailure> {
    let failed = |error: String| LanSelfTestFailure::DnsFailed {
        host: host.to_owned(),
        error,
    };
    let resolved = with_optional_timeout(probe.timeout(), probe.resolve_host(host))
        .await
        .map_err(|()| failed("timed out".to_owned()))?
        .map_err(|error| failed(error.to_string()))?;
    let mut addresses = Vec::new();
    for ip in resolved {
        let ip = ip.to_canonical();
        if !addresses.contains(&ip) {
            addresses.push(ip);
        }
    }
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
    Ok(addresses)
}

async fn reachability(
    probe: &impl LanSelfTestProbe,
    targets: &[SocketAddr],
    https: bool,
    server_name: Option<&str>,
    ca_cert_pem: Option<&str>,
    expected_leaf_sha256: Option<&str>,
) -> Result<(), LanSelfTestFailure> {
    use LanSelfTestFailure as F;
    if let Some(&target) = targets.iter().find(|t| loopback_or_unspecified(t.ip())) {
        return Err(F::LoopbackTarget { target });
    }
    let deadline = tokio::time::Instant::now().checked_add(probe.timeout());
    for (idx, &target) in targets.iter().enumerate() {
        let answered = if let Some(dl) = deadline {
            let left = dl.saturating_duration_since(tokio::time::Instant::now());
            if idx > 0 && left.is_zero() {
                return Err(F::Timeout { target });
            }
            if https {
                tokio::time::timeout(
                    left,
                    probe.get_health_https(target, server_name, ca_cert_pem, expected_leaf_sha256),
                )
                .await
            } else {
                tokio::time::timeout(left, probe.get_health(target))
                    .await
                    .map(|r| r.map(|s| (s, None)))
            }
            .map_err(|_| F::Timeout { target })?
        } else if https {
            probe
                .get_health_https(target, server_name, ca_cert_pem, expected_leaf_sha256)
                .await
        } else {
            probe.get_health(target).await.map(|s| (s, None))
        };
        match answered {
            Ok((200, fp))
                if https && expected_leaf_sha256.is_some_and(|w| fp.as_deref() != Some(w)) =>
            {
                return Err(F::Io {
                    target,
                    error: "TLS peer certificate does not match active listener".into(),
                });
            }
            Ok((200, _)) => {}
            Ok((status, _)) => return Err(F::HttpStatus { target, status }),
            Err(error) => {
                return Err(match error.kind() {
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => F::Timeout { target },
                    io::ErrorKind::ConnectionRefused => F::Refused { target },
                    io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionAborted
                    | io::ErrorKind::BrokenPipe
                    | io::ErrorKind::UnexpectedEof => F::Reset { target },
                    io::ErrorKind::InvalidData => F::InvalidResponse { target },
                    _ => F::Io {
                        target,
                        error: error.to_string(),
                    },
                });
            }
        }
    }
    Ok(())
}

/// Run every stage for `listener`, stopping at the first failure.
pub(super) async fn run(
    listener: LanListenerStatus,
    probe: &impl LanSelfTestProbe,
    hostname: Option<&str>,
    ca_cert_pem: Option<&str>,
    expected_leaf_sha256: Option<&str>,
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
        let mut verified_host: Option<ParsedHost> = None;
        let mut targets = vec![lan];
        if listener.https {
            match hostname.map(parse_https_hostname) {
                None | Some(Ok(None)) => {}
                Some(Err(host)) => {
                    let err = LanSelfTestFailure::DnsFailed {
                        host,
                        error: "invalid hostname".into(),
                    };
                    report.record(Dns, Err::<(), _>(err))?;
                }
                Some(Ok(Some(parsed))) => {
                    let ips = report.record(Dns, dns(probe, &parsed.lookup, lan.ip()).await)?;
                    verified_host = Some(parsed);
                    targets = ips
                        .into_iter()
                        .map(|ip| SocketAddr::new(ip, lan.port()))
                        .collect();
                }
            }
        } else if let Some(host) = hostname.map(str::trim).filter(|host| !host.is_empty()) {
            let _ = report.record(Dns, dns(probe, host, lan.ip()).await)?;
        }
        let reached = reachability(
            probe,
            &targets,
            listener.https,
            verified_host.as_ref().map(|h| h.lookup.as_str()),
            ca_cert_pem,
            expected_leaf_sha256,
        )
        .await;
        report.record(Reachability, reached)?;
        if let Some(host) = verified_host.as_ref().filter(|_| listener.https) {
            report.guidance = Some(FirewallGuidance::macos(
                listener,
                lan,
                Some(host.authority_host.as_str()),
            ));
        }
        let url = if listener.https {
            format!(
                "https://{}",
                format_https_authority(
                    lan,
                    verified_host.as_ref().map(|h| h.authority_host.as_str())
                )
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
    pub(super) fn invalidate_changed(&mut self, listener: LanListenerStatus, same_endpoint: bool) {
        self.listener = listener;
        let target = if same_endpoint {
            self.guidance = self
                .lan_address
                .map(|lan| FirewallGuidance::macos(listener, lan, None));
            self.lan_address
        } else {
            self.lan_address = None;
            self.guidance = None;
            None
        }
        .unwrap_or_else(|| SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0));
        let err = || "LAN listener changed during self-test".to_owned();
        let failed_stage = self
            .steps
            .iter()
            .find(|s| s.status == LanSelfTestStatus::Failed)
            .map(|s| s.stage);
        let (stage, failure) = match failed_stage {
            Some(LanSelfTestStage::Bind | LanSelfTestStage::Route) => {
                for s in &mut self.steps {
                    if s.stage == LanSelfTestStage::Bind {
                        s.status = LanSelfTestStatus::Passed;
                        s.failure = None;
                    } else if matches!(
                        s.stage,
                        LanSelfTestStage::Dns | LanSelfTestStage::Reachability
                    ) {
                        s.status = LanSelfTestStatus::Skipped;
                        s.failure = None;
                    }
                }
                (
                    LanSelfTestStage::Route,
                    LanSelfTestFailure::NoRoute { error: err() },
                )
            }
            Some(LanSelfTestStage::Dns) => {
                let host = self
                    .steps
                    .iter()
                    .find(|s| s.stage == LanSelfTestStage::Dns)
                    .and_then(|s| s.failure.as_ref())
                    .and_then(|f| match f {
                        LanSelfTestFailure::DnsFailed { host, .. }
                        | LanSelfTestFailure::DnsEmpty { host }
                        | LanSelfTestFailure::DnsLoopbackOnly { host, .. }
                        | LanSelfTestFailure::DnsMismatch { host, .. } => Some(host.clone()),
                        _ => None,
                    })
                    .unwrap_or_default();
                if let Some(r) = self
                    .steps
                    .iter_mut()
                    .find(|s| s.stage == LanSelfTestStage::Reachability)
                {
                    r.status = LanSelfTestStatus::Skipped;
                    r.failure = None;
                }
                (
                    LanSelfTestStage::Dns,
                    LanSelfTestFailure::DnsFailed { host, error: err() },
                )
            }
            Some(LanSelfTestStage::Reachability) | None => (
                LanSelfTestStage::Reachability,
                LanSelfTestFailure::Io {
                    target,
                    error: err(),
                },
            ),
        };
        let _ = self.record::<()>(stage, Err(failure.clone()));
        self.outcome = LanSelfTestOutcome::Failed { stage, failure };
    }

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
    use super::*;

    fn test_listener(https: bool, port: u16) -> LanListenerStatus {
        LanListenerStatus {
            enabled: true,
            https,
            address: Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port)),
            requested_port: Some(port),
            actual_port: Some(port),
            fallback_used: false,
        }
    }

    #[tokio::test]
    async fn read_health_status_flushes_buffered_request_before_reading() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt, BufWriter, duplex};
        let (a, mut b) = duplex(256);
        tokio::spawn(async move {
            let mut req = [0u8; 64];
            if b.read(&mut req).await.unwrap_or(0) > 0 {
                let _ = b.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await;
            }
        });
        let got = tokio::time::timeout(
            Duration::from_secs(1),
            read_health_status(&mut BufWriter::new(a), "bench.local:8443"),
        )
        .await;
        assert_eq!(got.unwrap().unwrap(), 200);
    }

    #[test]
    fn parse_hostname_and_format_https_authority_handle_ipv6_default_port_and_reject_bad_hosts() {
        assert_eq!(parse_https_hostname("  "), Ok(None));
        assert_eq!(
            parse_https_hostname("Bench.Local."),
            Ok(Some(ParsedHost {
                lookup: "bench.local.".into(),
                authority_host: "bench.local.".into(),
                sni: "bench.local".into(),
            }))
        );
        assert_eq!(
            parse_https_hostname("Bench.Local"),
            Ok(Some(ParsedHost {
                lookup: "bench.local".into(),
                authority_host: "bench.local".into(),
                sni: "bench.local".into(),
            }))
        );
        assert_eq!(
            parse_https_hostname("[2001:db8::55]"),
            Ok(Some(ParsedHost {
                lookup: "2001:db8::55".into(),
                authority_host: "[2001:db8::55]".into(),
                sni: "2001:db8::55".into(),
            }))
        );
        for bad in [
            ".",
            "..",
            "bad..local",
            "-bad.local",
            "*.local",
            "localhost",
            "0xc000020a",
            "bench.local:8443",
            "bench.local\r\nX: 1",
            "evil/path",
            "user@bench.local",
            "[2001:db8::55",
            "2001:db8::55.",
            "192.0.2.55.",
            "[2001:db8::55].",
            "0.0.0.0",
        ] {
            assert!(parse_https_hostname(bad).is_err(), "{bad:?}");
        }
        let v6_443 = SocketAddr::new(IpAddr::V6("2001:db8::55".parse().unwrap()), 443);
        let v6_8443 = SocketAddr::new(IpAddr::V6("2001:db8::55".parse().unwrap()), 8443);
        assert_eq!(
            format_https_authority(v6_443, Some("bench.local")),
            "bench.local"
        );
        assert_eq!(
            format_https_authority(v6_443, Some("bench.local.")),
            "bench.local."
        );
        assert_eq!(
            format_https_authority(v6_8443, Some("bench.local")),
            "bench.local:8443"
        );
        assert_eq!(
            format_https_authority(v6_443, Some("[2001:db8::55]")),
            "[2001:db8::55]"
        );
        assert_eq!(format_https_authority(v6_8443, None), "[2001:db8::55]:8443");
    }

    #[tokio::test]
    async fn http_self_test_keeps_trimmed_resolver_input_like_hex_ipv4() {
        struct HttpProbe(std::sync::Mutex<Vec<String>>);
        impl LanSelfTestProbe for HttpProbe {
            fn route(&self, _: IpAddr) -> io::Result<IpAddr> {
                Ok(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)))
            }
            fn resolve_host<'a>(&'a self, host: &'a str) -> LanProbeFuture<'a, Vec<IpAddr>> {
                self.0.lock().unwrap().push(host.to_owned());
                Box::pin(async { Ok(vec![IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10))]) })
            }
            fn get_health(&self, _: SocketAddr) -> LanProbeFuture<'_, u16> {
                Box::pin(async { Ok(200) })
            }
        }
        let status = test_listener(false, 8080);
        let probe = HttpProbe(std::sync::Mutex::default());
        let report = super::run(status, &probe, Some("  0xc000020a  "), None, None, false).await;
        assert_eq!(probe.0.lock().unwrap().as_slice(), ["0xc000020a"]);
        assert_eq!(
            report.outcome,
            LanSelfTestOutcome::Reachable {
                url: "http://192.0.2.10:8080".into()
            }
        );
    }

    #[tokio::test]
    async fn invalidate_changed_preserves_single_failed_stage_for_route_and_dns() {
        struct FailProbe {
            route_err: bool,
        }
        impl LanSelfTestProbe for FailProbe {
            fn route(&self, _: IpAddr) -> io::Result<IpAddr> {
                if self.route_err {
                    Err(io::Error::from(io::ErrorKind::NetworkUnreachable))
                } else {
                    Ok(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)))
                }
            }
            fn resolve_host<'a>(&'a self, _: &'a str) -> LanProbeFuture<'a, Vec<IpAddr>> {
                Box::pin(async { Err(io::Error::from(io::ErrorKind::NotFound)) })
            }
            fn get_health(&self, _: SocketAddr) -> LanProbeFuture<'_, u16> {
                Box::pin(async { Ok(200) })
            }
        }
        let (s0, switched) = (test_listener(true, 8443), test_listener(true, 8444));
        for (route_err, want_stage) in [
            (true, LanSelfTestStage::Route),
            (false, LanSelfTestStage::Dns),
        ] {
            let mut rep = super::run(
                s0,
                &FailProbe { route_err },
                Some("bench.local"),
                None,
                None,
                true,
            )
            .await;
            rep.invalidate_changed(switched, false);
            let failed: Vec<_> = rep
                .steps
                .iter()
                .filter(|s| s.status == LanSelfTestStatus::Failed)
                .map(|s| s.stage)
                .collect();
            assert_eq!(failed, [want_stage]);
            assert!(rep.lan_address.is_none() && rep.guidance.is_none());
            assert_eq!(
                rep.step(LanSelfTestStage::Reachability).unwrap().status,
                LanSelfTestStatus::Skipped
            );
        }
    }

    #[tokio::test]
    async fn oversized_probe_timeout_does_not_panic_or_misreport_listener_off() {
        struct MaxTimeoutProbe;
        impl LanSelfTestProbe for MaxTimeoutProbe {
            fn route(&self, _: IpAddr) -> io::Result<IpAddr> {
                Ok(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)))
            }
            fn resolve_host<'a>(&'a self, _: &'a str) -> LanProbeFuture<'a, Vec<IpAddr>> {
                Box::pin(async { Ok(vec![IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10))]) })
            }
            fn get_health(&self, _: SocketAddr) -> LanProbeFuture<'_, u16> {
                Box::pin(async { Ok(200) })
            }
            fn get_health_https<'a>(
                &'a self,
                _: SocketAddr,
                _: Option<&'a str>,
                _: Option<&'a str>,
                _: Option<&'a str>,
            ) -> LanProbeFuture<'a, (u16, Option<String>)> {
                Box::pin(async { Ok((200, Some("AA".into()))) })
            }
            fn timeout(&self) -> Duration {
                Duration::MAX
            }
        }
        let status = test_listener(true, 8443);
        let report = super::run(
            status,
            &MaxTimeoutProbe,
            Some("bench.local"),
            None,
            Some("AA"),
            true,
        )
        .await;
        assert_eq!(
            report.outcome,
            LanSelfTestOutcome::Reachable {
                url: "https://bench.local:8443".into()
            }
        );
    }

    #[tokio::test]
    async fn zero_timeout_polls_immediately_ready_http_probe() {
        struct ZeroTimeoutProbe {
            ready: bool,
        }
        impl LanSelfTestProbe for ZeroTimeoutProbe {
            fn route(&self, _: IpAddr) -> io::Result<IpAddr> {
                Ok(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)))
            }
            fn resolve_host<'a>(&'a self, _: &'a str) -> LanProbeFuture<'a, Vec<IpAddr>> {
                Box::pin(async { Ok(Vec::new()) })
            }
            fn get_health(&self, _: SocketAddr) -> LanProbeFuture<'_, u16> {
                if self.ready {
                    Box::pin(async { Ok(200) })
                } else {
                    Box::pin(std::future::pending())
                }
            }
            fn timeout(&self) -> Duration {
                Duration::ZERO
            }
        }
        let (lan, status) = (
            IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)),
            test_listener(false, 8080),
        );
        let ok = super::run(
            status,
            &ZeroTimeoutProbe { ready: true },
            None,
            None,
            None,
            false,
        )
        .await;
        assert_eq!(
            ok.outcome,
            LanSelfTestOutcome::Reachable {
                url: "http://192.0.2.10:8080".into()
            }
        );
        let timed = super::run(
            status,
            &ZeroTimeoutProbe { ready: false },
            None,
            None,
            None,
            false,
        )
        .await;
        assert_eq!(
            timed.failure(),
            Some((
                LanSelfTestStage::Reachability,
                &LanSelfTestFailure::Timeout {
                    target: SocketAddr::new(lan, 8080)
                }
            ))
        );
    }
}
