//! The desktop releases a short-lived MCP credential only to this Linux login.
//! No credential, port or plugin registration is stored in the workshop.
use crate::{auth::Access, error::*, storage::Store, web::Host};
use axum::{Json, extract::State as App, http::HeaderMap};
use serde::Deserialize;
use serde_json::{Value, json};

pub(crate) struct Connection {
    owner: String,
    digest: String,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Connection {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(target_os = "linux")]
pub fn address() -> std::io::Result<std::os::unix::net::SocketAddr> {
    use std::os::linux::net::SocketAddrExt;
    let uid = rustix::process::geteuid().as_raw();
    std::os::unix::net::SocketAddr::from_abstract_name(format!("printpartner-codex-{uid}"))
}

#[cfg(target_os = "linux")]
pub fn same_user(socket: &tokio::net::UnixStream) -> bool {
    socket
        .peer_cred()
        .is_ok_and(|peer| peer.uid() == rustix::process::geteuid().as_raw())
}

#[cfg(target_os = "linux")]
fn start(host: &Host, owner: String) -> Result<Connection> {
    use tokio::io::AsyncWriteExt;
    let port = host
        .desktop
        .as_ref()
        .and_then(|desktop| desktop.codex_port)
        .ok_or_else(|| Error::Conflict("Open a local IPv4 workshop to connect Codex.".into()))?;
    let listener = std::os::unix::net::UnixListener::bind_addr(&address()?)
        .map_err(|_| Error::Conflict("Disconnect Codex in the other workshop first.".into()))?;
    listener.set_nonblocking(true)?;
    let listener = tokio::net::UnixListener::from_std(listener)?;
    let key = crate::auth::random_key();
    let digest = crate::storage::hash(key.as_bytes());
    let grant = format!("{port} {key}");
    let task = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            if same_user(&socket) {
                // The peer may have quit. A new connection gets its own copy.
                let _ = socket.write_all(grant.as_bytes()).await;
            }
        }
    });
    Ok(Connection {
        owner,
        digest,
        task,
    })
}

#[cfg(not(target_os = "linux"))]
fn start(_: &Host, _: String) -> Result<Connection> {
    Err(Error::Forbidden)
}

fn current<'a>(
    host: &'a Host,
    db: &Store,
) -> Result<std::sync::MutexGuard<'a, Option<Connection>>> {
    let desktop = host.desktop.as_ref().ok_or(Error::Forbidden)?;
    let mut link = desktop.codex.lock().map_err(|_| Error::Interrupted)?;
    if let Some(c) = link.as_ref()
        && (c.task.is_finished()
            || !db
                .devices()?
                .iter()
                .any(|d| d.id == c.owner && d.access == Access::Owner))
    {
        *link = None;
    }
    Ok(link)
}

pub(crate) fn authorized(host: &Host, db: &Store, key: &str) -> Result<bool> {
    if host.desktop.is_none() {
        return Ok(false);
    }
    Ok(current(host, db)?
        .as_ref()
        .is_some_and(|c| c.digest == crate::storage::hash(key.as_bytes())))
}

pub(crate) fn signed_out(host: &Host) -> Result<()> {
    if host.desktop.is_some() {
        let db = host.store()?;
        drop(current(host, &db)?);
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Choice {
    enabled: bool,
}

pub(crate) async fn status(App(host): App<Host>, h: HeaderMap) -> Result<Json<Value>> {
    host.owner(&h)?;
    let db = host.store()?;
    Ok(Json(json!({"enabled": current(&host, &db)?.is_some()})))
}

pub(crate) async fn change(
    App(host): App<Host>,
    h: HeaderMap,
    Json(choice): Json<Choice>,
) -> Result<Json<Value>> {
    let db = host.store()?;
    let owner = db.device(&h)?;
    if owner.access != Access::Owner {
        return Err(Error::Forbidden);
    }
    let mut link = current(&host, &db)?;
    if !choice.enabled {
        *link = None;
    } else if link.is_none() {
        *link = Some(start(&host, owner.id)?);
    }
    Ok(Json(json!({"enabled":link.is_some()})))
}
