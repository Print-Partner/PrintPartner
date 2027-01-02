//! Secondary desktop listener. The shared router has no desktop privileges.
use crate::{
    error::*,
    web::{Host, router},
};
use axum::{Json, Router, extract::State as App, http::HeaderMap};
use hyper_util::{
    rt::{TokioExecutor, TokioIo},
    server::conn::auto::Builder,
    service::TowerToHyperService,
};
use mdns_sd::{IfKind, ServiceDaemon, ServiceInfo};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::Path,
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::TcpListener,
    sync::{Mutex, oneshot},
    task::{JoinHandle, JoinSet},
};
use tokio_rustls::{TlsAcceptor, rustls::ServerConfig};

pub struct Desktop {
    pub codex_port: Option<u16>,
    pub(crate) codex: std::sync::Mutex<Option<crate::codex::Connection>>,
    listener: Mutex<Option<Active>>,
    tls: Option<TlsAcceptor>,
    local_trust: Vec<reqwest::Certificate>,
    pub window: tokio::sync::watch::Sender<String>,
    pub root: std::path::PathBuf,
    pub launch_args: Vec<std::path::PathBuf>,
    pub background: std::sync::atomic::AtomicBool,
    pub tray: std::sync::atomic::AtomicBool,
}
struct Active {
    config: Choice,
    origin: String,
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
    advertisement: Option<(ServiceDaemon, String)>,
}
#[derive(Default, Deserialize, Serialize, PartialEq, Clone)]
#[serde(deny_unknown_fields, default)]
pub struct Choice {
    enabled: bool,
    address: Option<Ipv4Addr>,
    port: u16,
    advertise: bool,
    plain_http_approved: bool,
    https: bool,
}
fn interfaces() -> Result<Vec<Ipv4Addr>> {
    let mut ips = if_addrs::get_if_addrs()?
        .into_iter()
        .filter_map(|i| match i.ip() {
            IpAddr::V4(ip) if ip.is_private() => Some(ip),
            _ => None,
        })
        .collect::<Vec<_>>();
    ips.sort();
    ips.dedup();
    Ok(ips)
}
fn pem(path: &Path) -> Result<Vec<u8>> {
    require(
        path.is_file() && fs::metadata(path)?.len() <= 65536,
        "Use a PEM file of at most 64 KiB.",
    )?;
    let bytes = fs::read(path)?;
    require(bytes.len() <= 65536, "Certificate file too long.")?;
    Ok(bytes)
}
impl Desktop {
    pub fn new(tls: Option<(&Path, &Path)>) -> Result<Self> {
        let mut local_trust = Vec::new();
        let tls = if let Some((cert, key)) = tls {
            let chain = rustls_pemfile::certs(&mut pem(cert)?.as_slice())
                .collect::<std::io::Result<Vec<_>>>()?;
            for item in &chain {
                local_trust.push(reqwest::Certificate::from_der(item.as_ref())?);
            }
            let key = rustls_pemfile::private_key(&mut pem(key)?.as_slice())?
                .ok_or_else(|| Error::Invalid("Missing TLS private key.".into()))?;
            let server = ServerConfig::builder_with_provider(
                tokio_rustls::rustls::crypto::aws_lc_rs::default_provider().into(),
            )
            .with_safe_default_protocol_versions()
            .map_err(|_| Error::Interrupted)?
            .with_no_client_auth()
            .with_single_cert(chain, key)
            .map_err(|_| {
                Error::Invalid("Check the TLS certificate chain and matching key.".into())
            })?;
            Some(TlsAcceptor::from(Arc::new(server)))
        } else {
            None
        };
        Ok(Self {
            codex_port: None,
            codex: Default::default(),
            local_trust,
            tls,
            root: Default::default(),
            launch_args: vec![],
            background: Default::default(),
            listener: Mutex::new(None),
            tray: Default::default(),
            window: tokio::sync::watch::channel(String::new()).0,
        })
    }
    fn self_check_client(&self) -> Result<reqwest::Client> {
        Ok(reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(5))
            .tls_certs_merge(self.local_trust.clone())
            .build()?)
    }
    async fn set(&self, host: &Host, config: Choice) -> Result<()> {
        let mut guard = self.listener.lock().await;
        let value = serde_json::to_string(&config)?;
        if !config.enabled {
            let saved = host
                .store()
                .and_then(|s| s.set_private("desktop_share", &value));
            if let Some(active) = guard.take() {
                active.close().await
            }
            return saved.map_err(|_|Error::Conflict("Sharing stopped. Its saved choice could not be changed. It may resume after restart.".into()));
        }
        if guard.as_ref().is_some_and(|a| a.task.is_finished())
            && let Some(old) = guard.take()
        {
            old.close().await;
        }
        if let Some(active) = guard.as_ref() {
            return ensure(
                active.config == config,
                "Stop the current listener before changing it.",
            );
        }
        ensure(
            host.store()?.private("password")?.is_some(),
            "Set a password first.",
        )?;
        let address = config
            .address
            .ok_or_else(|| Error::Invalid("Choose a private address.".into()))?;
        require(
            address.is_private() && interfaces()?.contains(&address),
            "Choose a private IPv4 address on this computer.",
        )?;
        require(
            config.https == self.tls.is_some() && (config.https || config.plain_http_approved),
            "Review transport and confirm plain HTTP explicitly.",
        )?;
        let active = listen(host.clone(), config, address, self.tls.clone()).await?;
        let saved = host
            .store()
            .and_then(|s| s.set_private("desktop_share", &value));
        if let Err(e) = saved {
            active.close().await;
            return Err(e);
        }
        *guard = Some(active);
        Ok(())
    }
    pub async fn resume(&self, host: &Host) -> Result<()> {
        let choice = host.store()?.private("desktop_share")?;
        if let Some(s) = choice {
            let c: Choice = serde_json::from_str(&s)?;
            if c.enabled {
                self.set(host, c).await?
            }
        }
        Ok(())
    }
    pub async fn shutdown(&self) {
        if let Some(a) = self.listener.lock().await.take() {
            a.close().await
        }
    }
    async fn address(&self) -> Option<String> {
        self.listener
            .lock()
            .await
            .as_ref()
            .filter(|a| !a.task.is_finished())
            .map(|a| a.origin.clone())
    }
}

async fn bind(ip: Ipv4Addr, port: u16) -> Result<TcpListener> {
    for p in (port..=port.saturating_add(10)).chain([0]) {
        match TcpListener::bind((ip, p)).await {
            Ok(s) => return Ok(s),
            Err(e)
                if p != 0
                    && (e.kind() == std::io::ErrorKind::AddrInUse
                        || (cfg!(windows) && e.kind() == std::io::ErrorKind::PermissionDenied)) =>
            {
                continue;
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err(Error::Interrupted)
}
fn mdns_error() -> Error {
    Error::Conflict(
        "Local discovery is unavailable. Check multicast permissions or leave advertising off."
            .into(),
    )
}
fn advertise(address: SocketAddr, secure: bool) -> Result<(ServiceDaemon, String)> {
    let service = ServiceInfo::new(
        if secure {
            "_https._tcp.local."
        } else {
            "_http._tcp.local."
        },
        "Print Partner",
        "printpartner-next.local.",
        address.ip(),
        address.port(),
        &[("path", "/")][..],
    )
    .map_err(|_| mdns_error())?;
    let name = service.get_fullname().to_string();
    let d = ServiceDaemon::new().map_err(|_| mdns_error())?;
    d.disable_interface(IfKind::All)
        .and_then(|_| d.enable_interface(address.ip()))
        .and_then(|_| d.register(service))
        .map_err(|_| mdns_error())?;
    Ok((d, name))
}
impl Active {
    async fn close(self) {
        let _ = self.stop.send(());
        let _ = self.task.await;
        if let Some((daemon, name)) = self.advertisement {
            if let Ok(done) = daemon.unregister(&name) {
                let _ = tokio::time::timeout(Duration::from_secs(2), done.recv_async()).await;
            }
            let _ = daemon.shutdown();
        }
    }
}

async fn serve<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static>(
    stream: T,
    app: Router,
) {
    let service = TowerToHyperService::new(app);
    let _ = Builder::new(TokioExecutor::new())
        .serve_connection(TokioIo::new(stream), service)
        .await;
}
fn permitted(peer: IpAddr, local: Ipv4Addr) -> bool {
    matches!(peer,IpAddr::V4(ip) if ip==local || ip.is_private())
}
async fn listen(
    mut host: Host,
    config: Choice,
    ip: Ipv4Addr,
    tls: Option<TlsAcceptor>,
) -> Result<Active> {
    let socket = bind(ip, config.port).await?;
    let addr = socket.local_addr()?;
    let advertisement = if config.advertise {
        Some(advertise(addr, tls.is_some())?)
    } else {
        None
    };
    let scheme = if tls.is_some() { "https" } else { "http" };
    let origin = reqwest::Url::parse(&format!("{scheme}://{addr}"))
        .map_err(|_| Error::Interrupted)?
        .origin()
        .ascii_serialization();
    if config.advertise {
        host.alias = Some(
            reqwest::Url::parse(&format!(
                "{scheme}://printpartner-next.local:{}",
                addr.port()
            ))
            .map_err(|_| Error::Interrupted)?
            .origin()
            .ascii_serialization(),
        );
    }
    host.origin = origin.clone();
    host.desktop = None;
    host.native = None;
    host.profiles = crate::profiles::Library::shared();
    let app = router(host);
    let (stop, mut shutdown) = oneshot::channel();
    let task = tokio::spawn(async move {
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                biased;
                _=&mut shutdown=>break,
                Some(_)=connections.join_next(),if !connections.is_empty()=>{},
                accepted=socket.accept()=>{
                    let Ok((stream,peer))=accepted else{tokio::time::sleep(std::time::Duration::from_millis(200)).await;continue};
                    if !permitted(peer.ip(),ip)||connections.len()>=64 {continue}
                    let app=app.clone();let tls=tls.clone();
                    connections.spawn(async move{
                        if let Some(tls)=tls{
                            if let Ok(Ok(stream))=tokio::time::timeout(Duration::from_secs(5),tls.accept(stream)).await{serve(stream,app).await}
                        }else{serve(stream,app).await}
                    });
                }
            }
        }
        drop(socket);
        connections.shutdown().await;
    });
    Ok(Active {
        origin,
        config,
        stop,
        task,
        advertisement,
    })
}
fn desktop<'a>(host: &'a Host, h: &HeaderMap) -> Result<&'a Desktop> {
    host.owner(h)?;
    host.desktop.as_deref().ok_or(Error::Forbidden)
}
pub async fn status(App(host): App<Host>, h: HeaderMap) -> Result<Json<Value>> {
    let controller = desktop(&host, &h)?;
    let g = controller.listener.lock().await;
    let active = g.as_ref().filter(|a| !a.task.is_finished());
    Ok(Json(
        json!({"addresses":interfaces()?,"origin":active.map(|a|&a.origin),"config":active.map(|a|&a.config),"tls":controller.tls.is_some(),"tray":controller.tray.load(std::sync::atomic::Ordering::Relaxed)}),
    ))
}
pub async fn change(
    App(host): App<Host>,
    h: HeaderMap,
    Json(choice): Json<Choice>,
) -> Result<Json<Value>> {
    desktop(&host, &h)?.set(&host, choice).await?;
    status(App(host), h).await
}
pub async fn check(App(host): App<Host>, h: HeaderMap) -> Result<Json<Value>> {
    let ctrl = desktop(&host, &h)?;
    let origin = ctrl
        .address()
        .await
        .ok_or_else(|| Error::Conflict("Sharing is off.".into()))?;
    let result = ctrl
        .self_check_client()?
        .get(format!("{origin}/health"))
        .send()
        .await?;
    let data = crate::sources::limited(result, 1024).await?;
    ensure(
        data == b"Print Partner ready" && ctrl.address().await.as_ref() == Some(&origin),
        "The listener changed or did not answer correctly.",
    )?;
    Ok(Json(json!({"origin":origin,"local_check":true})))
}
pub async fn pairing_origin(host: &Host) -> String {
    if let Some(d) = &host.desktop
        && let Some(origin) = d.address().await
    {
        return origin;
    }
    host.origin.clone()
}
pub fn qr(address: &str) -> Result<String> {
    let code = qrcode::QrCode::new(address.as_bytes())
        .map_err(|_| Error::Invalid("Address too long for a pairing link.".into()))?;
    Ok(code
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(180, 180)
        .build())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{auth::Access, storage::Store};
    use tokio::time::timeout;
    #[tokio::test]
    async fn fallback_shares_one_authority_without_privileges_and_stops_live_streams() {
        let root = tempfile::tempdir().unwrap();
        let db = Store::open(root.path()).unwrap();
        let host = Host::new(db, "http://127.0.0.1:1".into());
        let desktop = Desktop::new(None).unwrap();
        let config = Choice {
            enabled: true,
            plain_http_approved: true,
            ..Default::default()
        };
        assert!(desktop.set(&host, config.clone()).await.is_err());
        assert!(desktop.address().await.is_none());
        let id = host
            .store()
            .unwrap()
            .issue("Browser", Access::Owner)
            .unwrap();
        let local = Ipv4Addr::LOCALHOST;
        assert!(!permitted("203.0.113.12".parse().unwrap(), local));
        assert!(permitted("192.168.42.6".parse().unwrap(), local));
        let busy = TcpListener::bind((local, 0)).await.unwrap();
        let port = busy.local_addr().unwrap().port();
        let server = listen(host.clone(), Choice { port, ..config }, local, None)
            .await
            .unwrap();
        let origin = &server.origin;
        assert_ne!(*origin, format!("http://{local}:{port}"));
        let c = crate::sources::client(4).unwrap();
        let get = |path: &str| {
            c.get(format!("{origin}/api/{path}"))
                .header("cookie", format!("pp_next={id}"))
        };
        assert_eq!(
            c.get(format!("{origin}/api/state"))
                .send()
                .await
                .unwrap()
                .status(),
            401
        );
        assert_eq!(get("sharing").send().await.unwrap().status(), 403);
        assert_eq!(
            get("state")
                .header("origin", "http://example.invalid")
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        let mut stream = get("changes").send().await.unwrap();
        assert_eq!(stream.status(), 200);
        assert!(stream.chunk().await.unwrap().is_some());
        let addr = server.origin.clone();
        server.close().await;
        assert!(!matches!(
            timeout(Duration::from_secs(1), stream.chunk()).await,
            Ok(Ok(Some(_))) | Err(_)
        ));
        assert!(c.get(format!("{addr}/health")).send().await.is_err());
        assert_eq!(host.store().unwrap().devices().unwrap().len(), 1)
    }
    #[tokio::test]
    async fn only_trusted_clients_accept_the_test_certificate() {
        let root = tempfile::tempdir().unwrap();
        let db = Store::open(root.path()).unwrap();
        let host = Host::new(db, "http://127.0.0.1:1".into());
        let issued = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
        let cert = root.path().join("cert.pem");
        let key = root.path().join("key.pem");
        fs::write(&cert, issued.cert.pem()).unwrap();
        fs::write(&key, issued.signing_key.serialize_pem()).unwrap();
        let d = Desktop::new(Some((&cert, &key))).unwrap();
        let service = listen(
            host,
            Choice {
                enabled: true,
                https: true,
                ..Default::default()
            },
            Ipv4Addr::LOCALHOST,
            d.tls.clone(),
        )
        .await
        .unwrap();
        let url = format!("{}/health", service.origin);
        assert!(
            crate::sources::client(2)
                .unwrap()
                .get(&url)
                .send()
                .await
                .is_err()
        );
        let c = d.self_check_client().unwrap();
        assert_eq!(
            c.get(url).send().await.unwrap().text().await.unwrap(),
            "Print Partner ready"
        );
        service.close().await;
    }
}
