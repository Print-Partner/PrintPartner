//! GRE-374 (`T-38`): the runtime LAN listener starts off, toggles without
//! touching the loopback listener or its sessions, falls back to the next
//! ports and then an OS port when the preferred one is taken, stays off when
//! no port binds, and closes with `Gateway::stop`.
use axum::{
    body::Body,
    http::{HeaderMap, Request, StatusCode},
};
use http_body_util::BodyExt;
use hyper_util::rt::TokioIo;
use pp_gateway::{
    Gateway, HostReadError, LAN_FALLBACK_SCAN_COUNT, LanAuthCheckError, LanAuthReady, LanError,
    LanListenerConfig, LanListenerStatus, MoonrakerHost, MoonrakerHosts, RustStatus, ServedUi,
    SignOut, bind_lan_using, lan_port_taken,
};
use std::{
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

/// No printers; counts each watcher snapshot read.
#[derive(Default)]
struct NoHosts(AtomicUsize);
impl MoonrakerHosts for NoHosts {
    fn read(
        &self,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Vec<MoonrakerHost>, HostReadError>> + Send>,
    > {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// A LAN auth gate that always reports a way to sign in, so these tests
/// exercise the toggle; GRE-375's `ticket_t_39` covers the gate itself.
struct AlwaysReady;
impl LanAuthReady for AlwaysReady {
    fn ready(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool, LanAuthCheckError>> + Send>>
    {
        Box::pin(async { Ok(true) })
    }
}

async fn gateway() -> Gateway {
    gateway_with(Arc::default()).await
}

async fn gateway_with(hosts: Arc<NoHosts>) -> Gateway {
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
                "/api/v1/echo",
                axum::routing::any(|| async { axum::Json(serde_json::json!({"ok": true})) }),
            )
        },
        receiver,
        hosts,
        SignOut::EndsRuntime,
    )
    .unwrap();
    gateway.set_lan_auth_ready(Arc::new(AlwaysReady));
    gateway
}

/// One request on a fresh connection to `address`, with `Host` set to it.
async fn exchange(
    address: &str,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
) -> io::Result<(StatusCode, HeaderMap, Vec<u8>)> {
    let socket = tokio::net::TcpStream::connect(address).await?;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(socket))
        .await
        .unwrap();
    let connection = tokio::spawn(connection);
    let mut request = Request::builder()
        .method(method)
        .uri(target)
        .header("host", address)
        .header("connection", "close");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = sender
        .send_request(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let (head, body) = response.into_parts();
    let body = body.collect().await.unwrap().to_bytes().to_vec();
    drop(sender);
    connection.await.unwrap().unwrap();
    Ok((head.status, head.headers, body))
}

/// Redeem the launch target on loopback and return the desktop cookie.
async fn desktop_cookie(gateway: &mut Gateway) -> String {
    let url = gateway.take_launch_target().unwrap().into_url();
    let origin = gateway.origin().to_owned();
    let address = origin.strip_prefix("http://").unwrap();
    let target = url.strip_prefix(&origin).unwrap();
    let (status, headers, _) = exchange(address, "GET", target, &[]).await.unwrap();
    assert_eq!(status, StatusCode::SEE_OTHER);
    let cookie = headers["set-cookie"].to_str().unwrap();
    cookie.split(';').next().unwrap().to_owned()
}

async fn runtime(address: &str, cookie: &str) -> io::Result<(StatusCode, serde_json::Value)> {
    let (status, _, body) = exchange(address, "GET", "/__runtime", &[("cookie", cookie)]).await?;
    Ok((status, serde_json::from_slice(&body).unwrap_or_default()))
}

fn local(gateway: &Gateway) -> String {
    gateway.origin().strip_prefix("http://").unwrap().to_owned()
}

fn loopback(port: u16) -> LanListenerConfig {
    LanListenerConfig {
        bind_ip: LOOPBACK,
        preferred_port: port,
    }
}

fn in_use() -> io::Error {
    io::Error::from(io::ErrorKind::AddrInUse)
}

/// A scripted socket call: ports in `busy` (and the OS port when
/// `ephemeral_busy`) answer `AddrInUse`; any other port binds a real loopback
/// OS port. Records every port asked for.
fn scripted(
    busy: Vec<u16>,
    ephemeral: io::Result<()>,
) -> (
    Arc<Mutex<Vec<u16>>>,
    impl FnMut(SocketAddr) -> io::Result<std::net::TcpListener> + Send + 'static,
) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = asked.clone();
    let mut ephemeral = Some(ephemeral);
    let bind = move |address: SocketAddr| {
        assert_eq!(address.ip(), LOOPBACK);
        log.lock().unwrap().push(address.port());
        if busy.contains(&address.port()) {
            return Err(in_use());
        }
        if address.port() == 0 {
            ephemeral.take().unwrap_or(Ok(()))?;
        }
        std::net::TcpListener::bind((LOOPBACK, 0))
    };
    (asked, bind)
}

#[tokio::test]
async fn ticket_t_38_lan_listener_starts_off() {
    let mut gateway = gateway().await;
    let lan = gateway.lan_control();
    assert_eq!(lan.status(), LanListenerStatus::OFF);
    assert_eq!(LanListenerConfig::default().preferred_port, 8080);
    assert!(LanListenerConfig::default().bind_ip.is_unspecified());
    let cookie = desktop_cookie(&mut gateway).await;
    let (status, body) = runtime(&local(&gateway), &cookie).await.unwrap();
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["rust"]["state"], "ready");
    assert!(body.get("lan").is_none(), "{body}");
    // Disabling a listener that never started does nothing.
    lan.disable().await.unwrap();
    assert_eq!(lan.status(), LanListenerStatus::OFF);
    gateway.stop().await.unwrap();
}

#[tokio::test]
async fn ticket_t_38_toggle_keeps_loopback_sessions_and_watchers() {
    let hosts = Arc::<NoHosts>::default();
    let mut gateway = gateway_with(hosts.clone()).await;
    let cookie = desktop_cookie(&mut gateway).await;
    let lan = gateway.lan_control();
    let shutdown = gateway.shutdown_requested();
    for _ in 0..3 {
        let enabled = lan.enable(loopback(0)).await.unwrap();
        assert!(enabled.enabled && !enabled.fallback_used, "{enabled:?}");
        assert_eq!(enabled.requested_port, Some(0));
        let address = enabled.address.unwrap();
        assert_eq!(enabled.actual_port, Some(address.port()));
        assert_eq!(lan.status(), enabled);
        let remote = address.to_string();

        // The LAN socket answers through the same admission, and /__runtime
        // reports it.
        let (status, body) = runtime(&remote, &cookie).await.unwrap();
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["lan"]["enabled"], true);
        assert_eq!(body["lan"]["address"], remote);
        assert_eq!(body["lan"]["actual_port"], address.port());
        assert_eq!(body["lan"]["fallback_used"], false);
        // The LAN listener checks its own Host and Origin.
        let foreign = [
            ("cookie", cookie.as_str()),
            ("origin", "http://192.0.2.9:1"),
        ];
        let (status, _, _) = exchange(&remote, "POST", "/api/v1/echo", &foreign)
            .await
            .unwrap();
        assert_eq!(status, StatusCode::FORBIDDEN);
        let same = format!("http://{remote}");
        let admitted = [("cookie", cookie.as_str()), ("origin", same.as_str())];
        let (status, _, _) = exchange(&remote, "POST", "/api/v1/echo", &admitted)
            .await
            .unwrap();
        assert_eq!(status, StatusCode::OK);
        // A session is still required on the LAN socket.
        let (status, _, _) = exchange(&remote, "GET", "/__runtime", &[]).await.unwrap();
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        lan.disable().await.unwrap();
        lan.disable().await.unwrap();
        assert_eq!(lan.status(), LanListenerStatus::OFF);
        assert!(
            tokio::net::TcpStream::connect(address).await.is_err(),
            "LAN socket closed"
        );
        // Loopback, its desktop session and the watchers keep running.
        let (status, body) = runtime(&local(&gateway), &cookie).await.unwrap();
        assert_eq!(status, StatusCode::OK);
        assert!(body.get("lan").is_none(), "{body}");
        let reads = hosts.0.load(Ordering::SeqCst);
        tokio::time::timeout(Duration::from_secs(5), async {
            while hosts.0.load(Ordering::SeqCst) <= reads {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("printer watchers keep polling");
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(50), shutdown.wait())
            .await
            .is_err(),
        "toggling never asks the runtime to stop"
    );
    gateway.stop().await.unwrap();
}

#[tokio::test]
async fn ticket_t_38_enable_is_idempotent_and_refuses_reconfiguration() {
    let gateway = gateway().await;
    let lan = gateway.lan_control();
    let first = lan.enable(loopback(0)).await.unwrap();
    assert_eq!(lan.enable(loopback(0)).await.unwrap(), first);
    let other = LanListenerConfig {
        bind_ip: IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2)),
        preferred_port: 0,
    };
    match lan.enable(other).await {
        Err(LanError::Reconfigure { current }) => assert_eq!(current, first),
        other => panic!("expected Reconfigure, got {other:?}"),
    }
    assert_eq!(lan.status(), first);
    tokio::net::TcpStream::connect(first.address.unwrap())
        .await
        .expect("listener kept");
    gateway.stop().await.unwrap();
}

#[tokio::test]
async fn ticket_t_38_real_port_collision_falls_back() {
    let gateway = gateway().await;
    let held = std::net::TcpListener::bind((LOOPBACK, 0)).unwrap();
    let taken = held.local_addr().unwrap().port();
    let status = gateway.lan_control().enable(loopback(taken)).await.unwrap();
    assert!(status.enabled && status.fallback_used, "{status:?}");
    assert_eq!(status.requested_port, Some(taken));
    assert_ne!(status.actual_port, Some(taken));
    gateway.stop().await.unwrap();
}

#[tokio::test]
async fn ticket_t_38_single_collision_uses_next_port() {
    let gateway = gateway().await;
    let (asked, bind) = scripted(vec![40000], Ok(()));
    let status = gateway
        .lan_control()
        .enable_using(loopback(40000), bind)
        .await
        .unwrap();
    assert_eq!(*asked.lock().unwrap(), [40000, 40001]);
    assert!(status.enabled && status.fallback_used);
    assert_eq!(status.requested_port, Some(40000));
    gateway.stop().await.unwrap();
}

#[tokio::test]
async fn ticket_t_38_full_scan_collision_uses_os_port() {
    let gateway = gateway().await;
    let busy: Vec<u16> = (40000..=40000 + LAN_FALLBACK_SCAN_COUNT).collect();
    let (asked, bind) = scripted(busy.clone(), Ok(()));
    let status = gateway
        .lan_control()
        .enable_using(loopback(40000), bind)
        .await
        .unwrap();
    let mut expected = busy;
    expected.push(0);
    assert_eq!(*asked.lock().unwrap(), expected);
    assert!(status.enabled && status.fallback_used);
    gateway.stop().await.unwrap();
}

#[test]
fn ticket_t_38_scan_stops_at_the_last_port() {
    let mut asked = Vec::new();
    let result = bind_lan_using(loopback(65530), |address| {
        asked.push(address.port());
        Err::<(), _>(in_use())
    });
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::AddrInUse);
    assert_eq!(asked, [65530, 65531, 65532, 65533, 65534, 65535, 0]);
    // Port 0 asks the OS directly and is not a fallback.
    let mut asked = Vec::new();
    bind_lan_using(loopback(0), |address| {
        asked.push(address.port());
        Ok(())
    })
    .unwrap();
    assert_eq!(asked, [0]);
}

/// GRE-1680: Windows answers `WSAEACCES` (`PermissionDenied`) for a port in
/// a range Hyper-V, WSL or Docker Desktop reserved, so there it moves on to
/// the next port like `AddrInUse`. Elsewhere it ends the search.
#[test]
fn ticket_gre_1680_a_reserved_port_on_windows_moves_to_the_next_port() {
    let denied = io::Error::from(io::ErrorKind::PermissionDenied);
    assert!(lan_port_taken(&in_use(), false) && lan_port_taken(&in_use(), true));
    assert!(lan_port_taken(&denied, true) && !lan_port_taken(&denied, false));
    let unavailable = io::Error::from(io::ErrorKind::AddrNotAvailable);
    assert!(!lan_port_taken(&unavailable, true) && !lan_port_taken(&unavailable, false));

    let mut asked = Vec::new();
    let result = bind_lan_using(loopback(8080), |address| {
        asked.push(address.port());
        match address.port() {
            8080 => Err(io::Error::from(io::ErrorKind::PermissionDenied)),
            _ => Ok(address.port()),
        }
    });
    if cfg!(windows) {
        assert_eq!(result.unwrap(), 8081);
        assert_eq!(asked, [8080, 8081]);
    } else {
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(asked, [8080]);
    }
}

#[tokio::test]
async fn ticket_t_38_bind_failures_leave_lan_off() {
    let gateway = gateway().await;
    let lan = gateway.lan_control();
    // An error that is not a taken port ends the search at once.
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = asked.clone();
    let denied = lan
        .enable_using(loopback(40000), move |address| {
            log.lock().unwrap().push(address.port());
            Err(io::Error::from(io::ErrorKind::AddrNotAvailable))
        })
        .await;
    assert!(
        matches!(denied, Err(LanError::Bind(ref error)) if error.kind() == io::ErrorKind::AddrNotAvailable)
    );
    assert_eq!(*asked.lock().unwrap(), [40000]);
    assert_eq!(lan.status(), LanListenerStatus::OFF);
    // Every port, the OS port included, is taken.
    let busy: Vec<u16> = (40000..=40000 + LAN_FALLBACK_SCAN_COUNT).collect();
    let (_, bind) = scripted(busy, Err(in_use()));
    let exhausted = lan.enable_using(loopback(40000), bind).await;
    assert!(
        matches!(exhausted, Err(LanError::Bind(ref error)) if error.kind() == io::ErrorKind::AddrInUse)
    );
    assert_eq!(lan.status(), LanListenerStatus::OFF);
    // The loopback listener is untouched, and a later enable still works.
    tokio::net::TcpStream::connect(local(&gateway))
        .await
        .expect("loopback still serves");
    assert!(lan.enable(loopback(0)).await.unwrap().enabled);
    gateway.stop().await.unwrap();
}

#[tokio::test]
async fn ticket_t_38_stop_closes_an_enabled_lan_listener() {
    let mut gateway = gateway().await;
    let cookie = desktop_cookie(&mut gateway).await;
    let lan = gateway.lan_control();
    let address = lan.enable(loopback(0)).await.unwrap().address.unwrap();
    // An idle keep-alive connection on the LAN socket does not hold up stop.
    let idle = tokio::net::TcpStream::connect(address).await.unwrap();
    let (status, _) = runtime(&address.to_string(), &cookie).await.unwrap();
    assert_eq!(status, StatusCode::OK);
    gateway.drain().await;
    gateway.stop().await.unwrap();
    drop(idle);
    assert_eq!(lan.status(), LanListenerStatus::OFF);
    assert!(tokio::net::TcpStream::connect(address).await.is_err());
    assert!(matches!(
        lan.enable(loopback(0)).await,
        Err(LanError::Unavailable | LanError::Stopping)
    ));
}

#[tokio::test]
async fn ticket_t_38_enable_refused_while_draining() {
    let gateway = gateway().await;
    gateway.begin_drain();
    let lan = gateway.lan_control();
    assert!(matches!(
        lan.enable(loopback(0)).await,
        Err(LanError::Stopping)
    ));
    assert_eq!(lan.status(), LanListenerStatus::OFF);
    gateway.finish_drain();
    gateway.stop().await.unwrap();
}
