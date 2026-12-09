//! GRE-379 (`T-43`): the LAN self-test fails at `Bind` for an off or
//! loopback-only listener, at `Route` without a routable non-loopback address,
//! at `Dns` for a failed, loopback-only or mismatched name, and at
//! `Reachability` for a timeout, refusal, reset or non-200 `/health`, even
//! while `127.0.0.1:<port>/health` answers `200`. Its macOS firewall guidance
//! names the actual address and fallback port and carries no secret.
//!
//! A wildcard bind is the only way past `Bind`, so these tests bind `0.0.0.0`
//! with an OS port for the life of one test. The auth gate admits only the
//! test router, which serves `/health` and nothing with data.
use pp_gateway::{
    Gateway, HostReadError, LanAuthCheckError, LanAuthReady, LanListenerConfig, LanListenerStatus,
    LanProbeFuture, LanSelfTestFailure, LanSelfTestOutcome, LanSelfTestProbe, LanSelfTestReport,
    LanSelfTestStage, LanSelfTestStatus, MoonrakerHost, MoonrakerHosts, RustStatus, ServedUi,
    SignOut, SystemLanProbe,
};
use std::{
    future::Future,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::io::AsyncWriteExt;

const LAN_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10));
const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const WILDCARD: IpAddr = IpAddr::V4(Ipv4Addr::UNSPECIFIED);

struct NoHosts;
impl MoonrakerHosts for NoHosts {
    fn read(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<MoonrakerHost>, HostReadError>> + Send>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

struct AlwaysReady;
impl LanAuthReady for AlwaysReady {
    fn ready(&self) -> Pin<Box<dyn Future<Output = Result<bool, LanAuthCheckError>> + Send>> {
        Box::pin(async { Ok(true) })
    }
}

async fn gateway() -> (Gateway, tempfile::TempDir) {
    let ui = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (_status, receiver) = tokio::sync::watch::channel(RustStatus::Ready);
    let gateway = Gateway::start_rust_only(
        listener,
        ServedUi::Replacement(Arc::new(std::collections::BTreeMap::from([(
            "index.html".to_owned(),
            Arc::from(&b"<!doctype html>"[..]),
        )]))),
        |_| {
            axum::Router::new().route(
                "/health",
                axum::routing::get(|| async { axum::Json(serde_json::json!({"ok": true})) }),
            )
        },
        receiver,
        Arc::new(NoHosts),
        SignOut::EndsRuntime,
    )
    .unwrap();
    gateway.set_lan_auth_ready(Arc::new(AlwaysReady));
    (gateway, ui)
}

fn config(bind_ip: IpAddr, preferred_port: u16) -> LanListenerConfig {
    LanListenerConfig {
        bind_ip,
        preferred_port,
    }
}

/// `GET 127.0.0.1:<port>/health` answers `200`: the loopback path works.
async fn localhost_healthy(status: LanListenerStatus) {
    let port = status.actual_port.unwrap();
    let local = SocketAddr::new(LOOPBACK, port);
    assert_eq!(SystemLanProbe.get_health(local).await.unwrap(), 200);
}

#[derive(Clone)]
enum Health {
    /// Send the real request to this address instead. It stands in for the
    /// network path from the LAN address to this host.
    Forward(SocketAddr),
    Fail(io::ErrorKind),
    Hang,
}

/// Scripted network calls. Records every `get_health` target.
struct Scripted {
    route: Result<IpAddr, io::ErrorKind>,
    names: Option<Result<Vec<IpAddr>, io::ErrorKind>>,
    health: Health,
    timeout: Duration,
    asked: Arc<Mutex<Vec<SocketAddr>>>,
}

impl Scripted {
    fn new(route: Result<IpAddr, io::ErrorKind>, health: Health) -> Self {
        Self {
            route,
            names: None,
            health,
            timeout: Duration::from_secs(5),
            asked: Arc::default(),
        }
    }

    fn names(mut self, names: Result<Vec<IpAddr>, io::ErrorKind>) -> Self {
        self.names = Some(names);
        self
    }

    fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

impl LanSelfTestProbe for Scripted {
    fn route(&self, bind_ip: IpAddr) -> io::Result<IpAddr> {
        assert!(bind_ip.is_unspecified(), "{bind_ip}");
        self.route.map_err(io::Error::from)
    }

    fn resolve_host<'a>(&'a self, host: &'a str) -> LanProbeFuture<'a, Vec<IpAddr>> {
        Box::pin(async move {
            match &self.names {
                Some(names) => names.clone().map_err(io::Error::from),
                None => SystemLanProbe.resolve_host(host).await,
            }
        })
    }

    fn get_health(&self, target: SocketAddr) -> LanProbeFuture<'_, u16> {
        self.asked.lock().unwrap().push(target);
        let health = self.health.clone();
        Box::pin(async move {
            match health {
                Health::Forward(to) => SystemLanProbe.get_health(to).await,
                Health::Fail(kind) => Err(kind.into()),
                Health::Hang => std::future::pending().await,
            }
        })
    }

    fn timeout(&self) -> Duration {
        self.timeout
    }
}

fn failed_at(report: &LanSelfTestReport, stage: LanSelfTestStage) -> &LanSelfTestFailure {
    assert!(!report.is_reachable(), "{report:?}");
    let (failed, failure) = report.failure().unwrap();
    assert_eq!(failed, stage, "{report:?}");
    let order = [
        LanSelfTestStage::Bind,
        LanSelfTestStage::Route,
        LanSelfTestStage::Dns,
        LanSelfTestStage::Reachability,
    ];
    let stages: Vec<_> = report.steps.iter().map(|step| step.stage).collect();
    assert_eq!(stages, order);
    let at = order.iter().position(|each| *each == stage).unwrap();
    for later in &order[at + 1..] {
        let step = report.step(*later).unwrap();
        assert_eq!(step.status, LanSelfTestStatus::Skipped, "{later:?}");
    }
    assert_eq!(report.step(stage).unwrap().failure.as_ref(), Some(failure));
    failure
}

#[tokio::test]
async fn ticket_t_43_bind_fails_for_off_and_loopback_only_listeners() {
    let (gateway, _ui) = gateway().await;
    let lan = gateway.lan_control();
    let probe = || Scripted::new(Ok(LAN_IP), Health::Forward(SocketAddr::new(LOOPBACK, 9)));

    let off = probe();
    let asked = off.asked.clone();
    let report = lan.self_test_with(off, None).await;
    assert_eq!(
        failed_at(&report, LanSelfTestStage::Bind),
        &LanSelfTestFailure::ListenerOff
    );
    assert!(report.guidance.is_none() && report.lan_address.is_none());

    // Loopback answers 200, but a loopback bind is never LAN evidence.
    let status = lan.enable(config(LOOPBACK, 0)).await.unwrap();
    localhost_healthy(status).await;
    let loopback = probe();
    let asked_loopback = loopback.asked.clone();
    let report = lan.self_test_with(loopback, Some("localhost")).await;
    assert_eq!(
        failed_at(&report, LanSelfTestStage::Bind),
        &LanSelfTestFailure::LoopbackBind {
            address: status.address.unwrap()
        }
    );
    assert!(report.guidance.is_none());
    assert!(asked.lock().unwrap().is_empty() && asked_loopback.lock().unwrap().is_empty());
    lan.disable().await.unwrap();

    // A gateway that stopped reports the listener off.
    gateway.stop().await.unwrap();
    let report = lan.self_test_with(probe(), None).await;
    assert_eq!(
        failed_at(&report, LanSelfTestStage::Bind),
        &LanSelfTestFailure::ListenerOff
    );
}

#[tokio::test]
async fn ticket_t_43_route_fails_without_a_routable_non_loopback_address() {
    let (gateway, _ui) = gateway().await;
    let lan = gateway.lan_control();
    let status = lan.enable(config(WILDCARD, 0)).await.unwrap();
    localhost_healthy(status).await;
    let local = SocketAddr::new(LOOPBACK, status.actual_port.unwrap());
    let unreachable = io::ErrorKind::NetworkUnreachable;
    let error = io::Error::from(unreachable).to_string();
    let link_local_v6 = IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1));
    let mapped_loopback = IpAddr::V6(Ipv4Addr::LOCALHOST.to_ipv6_mapped());
    let multicast = IpAddr::V4(Ipv4Addr::new(224, 0, 0, 1));
    let link_local = IpAddr::V4(Ipv4Addr::new(169, 254, 3, 4));
    use LanSelfTestFailure::{LinkLocalOnly, NoRoute, NotRoutable};
    for (route, expected) in [
        (Err(unreachable), NoRoute { error }),
        (Ok(LOOPBACK), NotRoutable { address: LOOPBACK }),
        (Ok(mapped_loopback), NotRoutable { address: LOOPBACK }),
        (Ok(WILDCARD), NotRoutable { address: WILDCARD }),
        (Ok(multicast), NotRoutable { address: multicast }),
        (
            Ok(link_local),
            LinkLocalOnly {
                address: link_local,
            },
        ),
        (
            Ok(link_local_v6),
            LinkLocalOnly {
                address: link_local_v6,
            },
        ),
    ] {
        let probe = Scripted::new(route, Health::Forward(local));
        let asked = probe.asked.clone();
        let report = lan.self_test_with(probe, None).await;
        assert_eq!(failed_at(&report, LanSelfTestStage::Route), &expected);
        assert!(report.guidance.is_none() && report.lan_address.is_none());
        assert!(asked.lock().unwrap().is_empty(), "{expected:?}");
    }
    gateway.stop().await.unwrap();
}

#[tokio::test]
async fn ticket_t_43_dns_fails_for_failed_loopback_only_and_mismatched_names() {
    let (gateway, _ui) = gateway().await;
    let lan = gateway.lan_control();
    let status = lan.enable(config(WILDCARD, 0)).await.unwrap();
    localhost_healthy(status).await;
    let port = status.actual_port.unwrap();
    let local = SocketAddr::new(LOOPBACK, port);
    let v6 = IpAddr::V6(Ipv6Addr::LOCALHOST);
    let other = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 99));
    let host = "print-partner.local".to_owned();
    let error = io::Error::from(io::ErrorKind::NotFound).to_string();
    let (both, expected) = (vec![LOOPBACK, v6], LAN_IP);
    use LanSelfTestFailure::{DnsEmpty, DnsFailed, DnsLoopbackOnly, DnsMismatch};
    for (names, expected) in [
        (
            Err(io::ErrorKind::NotFound),
            DnsFailed {
                host: host.clone(),
                error,
            },
        ),
        (Ok(vec![]), DnsEmpty { host: host.clone() }),
        (
            Ok(both.clone()),
            DnsLoopbackOnly {
                host: host.clone(),
                addresses: both,
            },
        ),
        (
            Ok(vec![other]),
            DnsMismatch {
                host: host.clone(),
                expected,
                addresses: vec![other],
            },
        ),
    ] {
        let probe = Scripted::new(Ok(LAN_IP), Health::Forward(local)).names(names);
        let asked = probe.asked.clone();
        let report = lan.self_test_with(probe, Some(&host)).await;
        assert_eq!(failed_at(&report, LanSelfTestStage::Dns), &expected);
        assert_eq!(report.lan_address, Some(SocketAddr::new(LAN_IP, port)));
        assert!(asked.lock().unwrap().is_empty(), "{expected:?}");
    }

    // The real resolver: `localhost` is loopback, never LAN evidence.
    let probe = Scripted::new(Ok(LAN_IP), Health::Forward(local));
    let report = lan.self_test_with(probe, Some("localhost")).await;
    let failure = failed_at(&report, LanSelfTestStage::Dns);
    assert!(matches!(failure, DnsLoopbackOnly { .. }), "{report:?}");

    // A name that includes the LAN address passes; so does no name.
    let named = Scripted::new(Ok(LAN_IP), Health::Forward(local)).names(Ok(vec![LOOPBACK, LAN_IP]));
    let report = lan.self_test_with(named, Some(&host)).await;
    assert!(report.is_reachable(), "{report:?}");
    let dns = |report: &LanSelfTestReport| report.step(LanSelfTestStage::Dns).unwrap().status;
    assert_eq!(dns(&report), LanSelfTestStatus::Passed);
    let unnamed = Scripted::new(Ok(LAN_IP), Health::Forward(local));
    let report = lan.self_test_with(unnamed, Some("  ")).await;
    assert!(report.is_reachable(), "{report:?}");
    assert_eq!(dns(&report), LanSelfTestStatus::Skipped);
    gateway.stop().await.unwrap();
}

/// A socket that answers each connection with `response` and closes it.
async fn answering(response: &'static [u8]) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let _ = socket.write_all(response).await;
        }
    });
    address
}

#[tokio::test]
async fn ticket_t_43_reachability_reports_timeout_refused_reset_and_non_200() {
    let (gateway, _ui) = gateway().await;
    let lan = gateway.lan_control();
    let status = lan.enable(config(WILDCARD, 0)).await.unwrap();
    localhost_healthy(status).await;
    let target = SocketAddr::new(LAN_IP, status.actual_port.unwrap());

    // Each real socket answers like a LAN path that fails.
    let closed = {
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        socket.local_addr().unwrap()
    };
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let unavailable = answering(b"HTTP/1.1 503 Service Unavailable\r\n\r\n").await;
    let garbage = answering(b"SSH-2.0-not-http\r\n").await;
    let hung_up = answering(b"").await;
    let silent_at = silent.local_addr().unwrap();
    let reset = io::ErrorKind::ConnectionReset;
    use Health::{Fail, Forward, Hang};
    use LanSelfTestFailure::{HttpStatus, InvalidResponse, Refused, Reset, Timeout};
    for (health, expected) in [
        (Forward(closed), Refused { target }),
        (Forward(silent_at), Timeout { target }),
        (Hang, Timeout { target }),
        (
            Forward(unavailable),
            HttpStatus {
                target,
                status: 503,
            },
        ),
        (Forward(hung_up), Reset { target }),
        (Fail(reset), Reset { target }),
        (Forward(garbage), InvalidResponse { target }),
    ] {
        let probe = Scripted::new(Ok(LAN_IP), health).timeout(Duration::from_millis(500));
        let asked = probe.asked.clone();
        let report = lan.self_test_with(probe, None).await;
        assert_eq!(
            failed_at(&report, LanSelfTestStage::Reachability),
            &expected
        );
        // Only the LAN address was probed; never loopback.
        assert_eq!(*asked.lock().unwrap(), vec![target], "{expected:?}");
        assert_eq!(
            report.guidance.as_ref().unwrap().url,
            format!("http://{target}")
        );
    }
    drop(silent);
    gateway.stop().await.unwrap();
}

#[tokio::test]
async fn ticket_t_43_healthy_lan_probe_is_reachable_at_the_actual_address() {
    let (gateway, _ui) = gateway().await;
    let lan = gateway.lan_control();
    let status = lan.enable(config(WILDCARD, 0)).await.unwrap();
    let port = status.actual_port.unwrap();
    let target = SocketAddr::new(LAN_IP, port);
    let probe = Scripted::new(Ok(LAN_IP), Health::Forward(SocketAddr::new(LOOPBACK, port)));
    let asked = probe.asked.clone();
    let report = lan.self_test_with(probe, None).await;
    assert_eq!(
        report.outcome,
        LanSelfTestOutcome::Reachable {
            url: format!("http://{target}")
        }
    );
    assert_eq!(*asked.lock().unwrap(), vec![target]);
    assert_eq!(report.lan_address, Some(target));
    for (stage, expected) in [
        (LanSelfTestStage::Bind, LanSelfTestStatus::Passed),
        (LanSelfTestStage::Route, LanSelfTestStatus::Passed),
        (LanSelfTestStage::Dns, LanSelfTestStatus::Skipped),
        (LanSelfTestStage::Reachability, LanSelfTestStatus::Passed),
    ] {
        assert_eq!(report.step(stage).unwrap().status, expected, "{stage:?}");
    }
    let json = serde_json::to_value(&report).unwrap();
    assert_eq!(json["outcome"]["status"], "reachable");
    assert_eq!(json["steps"][3]["stage"], "reachability");
    gateway.stop().await.unwrap();
}

#[tokio::test]
async fn ticket_t_43_firewall_guidance_names_the_actual_fallback_port_without_secrets() {
    let (mut gateway, _ui) = gateway().await;
    let launch = gateway.take_launch_target().unwrap().into_url();
    let token = launch.rsplit('=').next().unwrap().to_owned();
    let lan = gateway.lan_control();
    // Hold the preferred port so the listener falls back.
    let taken = std::net::TcpListener::bind((WILDCARD, 0)).unwrap();
    let preferred = taken.local_addr().unwrap().port();
    let status = lan.enable(config(WILDCARD, preferred)).await.unwrap();
    assert!(status.fallback_used, "{status:?}");
    let port = status.actual_port.unwrap();
    assert_ne!(port, preferred);
    localhost_healthy(status).await;

    let closed = {
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        socket.local_addr().unwrap()
    };
    let probe = Scripted::new(Ok(LAN_IP), Health::Forward(closed));
    let report = lan.self_test_with(probe, None).await;
    let target = SocketAddr::new(LAN_IP, port);
    assert_eq!(
        failed_at(&report, LanSelfTestStage::Reachability),
        &LanSelfTestFailure::Refused { target }
    );
    let guidance = report.guidance.as_ref().unwrap();
    assert_eq!(guidance.platform, "macos");
    assert_eq!(guidance.lan_address, LAN_IP);
    assert_eq!(guidance.actual_port, port);
    assert_eq!(guidance.requested_port, Some(preferred));
    assert!(guidance.fallback_used);
    assert_eq!(guidance.url, format!("http://{target}"));
    let steps = guidance.steps.join("\n");
    for expected in [
        "System Settings -> Network -> Firewall",
        "Options…",
        "Allow incoming connections",
        "Print Partner",
        "System Settings -> Privacy & Security -> Local Network",
        "same network",
        "AP or client isolation",
        "On the other device, open",
        &format!("TCP port {port}"),
        &format!("open http://{target} "),
        &format!("Port {preferred} was in use, so Print Partner listens on port {port}."),
    ] {
        assert!(steps.contains(expected), "{expected}: {steps}");
    }

    let json = serde_json::to_string(&report).unwrap();
    assert!(!json.contains(&format!("{LAN_IP}:{preferred}")), "{json}");
    assert!(
        !json.contains("127.0.0.1") && !json.contains("localhost"),
        "{json}"
    );
    assert!(!json.contains(&token), "{json}");
    let lower = json.to_lowercase();
    for secret in [
        "token",
        "cookie",
        "pp_session",
        "password",
        "secret",
        "api_key",
    ] {
        assert!(!lower.contains(secret), "{secret}: {json}");
    }
    drop(taken);
    gateway.stop().await.unwrap();
}
