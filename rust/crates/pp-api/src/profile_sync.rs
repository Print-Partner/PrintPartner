//! Slicer profile library and live profile-sync stream (GRE-437).
//!
//! `GET /profile-library` and `/api/v1/profile-library` answer
//! `{ "profiles": [...] }` in Node's shape. `GET /ws/profile-sync` sends TS
//! `ProfileSyncResult` JSON per stored change to that installation's sockets.
//! Admission is `accepted::Gate`, then a storage read of the credential. Each
//! heartbeat pings and rereads the credential (revoked: 1008); a client
//! [`RETAINED`] frames behind or stalled past the heartbeat gets 1013.

use crate::{
    accepted::{AcceptedHttpConfig, Gate, internal, ok_json},
    loopback::PresentedCredential,
    problem::writer_failure,
};
use axum::{
    Extension, Router,
    extract::{
        State,
        ws::{CloseFrame, Message, Utf8Bytes, WebSocket, WebSocketUpgrade},
    },
    response::Response,
    routing::get,
};
use pp_storage::{WriterFailure, profiles::ProfilesClient, read_model::Credential};
use serde_json::json;
use std::{
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};
use tokio::sync::{RwLock, broadcast, watch};

/// Frames buffered for a socket before it is closed as stalled.
pub const RETAINED: usize = 256;

/// The live feed `pp-core`'s profile-sync sink publishes to.
#[derive(Clone)]
pub struct ProfileSyncHub {
    live: broadcast::Sender<(Arc<str>, Utf8Bytes)>,
    heartbeat: Duration,
    stopped: watch::Sender<bool>,
    sockets: Arc<RwLock<()>>,
}

impl ProfileSyncHub {
    pub fn new(heartbeat: Duration) -> Self {
        Self {
            live: broadcast::channel(RETAINED).0,
            heartbeat,
            stopped: watch::channel(false).0,
            sockets: Arc::default(),
        }
    }

    /// Sends one stored change to the installation's sockets.
    pub fn publish(&self, tenant: &str, event: &impl serde::Serialize) {
        if let Ok(text) = serde_json::to_string(event) {
            let _ = self.live.send((tenant.into(), Utf8Bytes::from(text)));
        }
    }

    /// Closes every socket with 1001 and refuses new ones; returns once each
    /// socket's task has finished.
    pub async fn stop(&self) {
        self.stopped.send_replace(true);
        drop(self.sockets.write().await);
    }
}

#[derive(Clone)]
struct App {
    gate: Gate,
    client: ProfilesClient,
    hub: ProfileSyncHub,
}

/// Mounts the library and the stream when `PP_DESKTOP_REBUILD` was exactly
/// `1` or `true`; otherwise nothing.
pub fn profile_sync_router(
    config: AcceptedHttpConfig,
    client: ProfilesClient,
    hub: ProfileSyncHub,
) -> Router {
    let Some(gate) = Gate::open(config) else {
        return Router::new();
    };
    let routes = Router::new()
        .route("/profile-library", get(library))
        .route("/api/v1/profile-library", get(library))
        .route("/ws/profile-sync", get(connect));
    gate.guard(routes).with_state(App { gate, client, hub })
}

async fn library(
    State(app): State<App>,
    Extension(presented): Extension<PresentedCredential>,
) -> Response {
    match read(&app, presented, ProfilesClient::library).await {
        Ok(profiles) => ok_json(&json!({ "profiles": profiles })),
        Err(refused) => *refused,
    }
}

type Read<T> = fn(&ProfilesClient, Credential, &AtomicBool, Duration) -> Result<T, WriterFailure>;

/// One storage read with the request's credential; `Err` is the answer.
async fn read<T: Send + 'static>(
    app: &App,
    presented: PresentedCredential,
    read: Read<T>,
) -> Result<T, Box<Response>> {
    let client = app.client.clone();
    let credential = presented.into_credential();
    match app
        .gate
        .blocking(move |c, w| read(&client, credential, &c, w))
        .await
    {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(failure)) => Err(Box::new(writer_failure(&failure))),
        Err(_) => Err(Box::new(internal())),
    }
}

async fn connect(
    State(app): State<App>,
    Extension(presented): Extension<PresentedCredential>,
    ws: WebSocketUpgrade,
) -> Response {
    let tenant = match read(&app, presented.clone(), ProfilesClient::installation).await {
        Ok(tenant) => tenant,
        Err(refused) => return *refused,
    };
    if *app.hub.stopped.borrow() {
        return crate::accepted::failure(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "Profile sync stream is not running",
        );
    }
    let live = app.hub.live.subscribe();
    ws.on_upgrade(move |socket| run(socket, app, presented, tenant, live))
}

async fn run(
    mut socket: WebSocket,
    app: App,
    presented: PresentedCredential,
    tenant: String,
    mut live: broadcast::Receiver<(Arc<str>, Utf8Bytes)>,
) {
    let _socket = app.hub.sockets.clone().read_owned().await;
    let mut stopped = app.hub.stopped.subscribe();
    let period = app.hub.heartbeat;
    let mut beat = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
    loop {
        if *stopped.borrow_and_update() {
            return close(&mut socket, 1001, "Profile sync stopped").await;
        }
        let message = tokio::select! {
            _ = stopped.changed() => continue,
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                Some(Ok(_)) => continue,
            },
            frame = live.recv() => match frame {
                Ok((owner, text)) if *owner == *tenant => Message::Text(text),
                Ok(_) => continue,
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    return close(&mut socket, 1013, "Profile sync fell behind; reconnect").await;
                }
                Err(broadcast::error::RecvError::Closed) => {
                    return close(&mut socket, 1001, "Profile sync stopped").await;
                }
            },
            _ = beat.tick() => {
                match read(&app, presented.clone(), ProfilesClient::installation).await {
                    Ok(current) if current == tenant => Message::Ping(Default::default()),
                    Err(refused) if refused.status().is_server_error() => {
                        return close(&mut socket, 1013, "Profile sync busy; reconnect").await;
                    }
                    _ => return close(&mut socket, 1008, "Authentication required").await,
                }
            }
        };
        match tokio::time::timeout(period, socket.send(message)).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => return,
            Err(_) => return close(&mut socket, 1013, "Profile sync client stalled").await,
        }
    }
}

/// Sends a close frame, giving up after one second.
async fn close(socket: &mut WebSocket, code: u16, reason: &'static str) {
    let reason = Utf8Bytes::from_static(reason);
    let frame = Message::Close(Some(CloseFrame { code, reason }));
    let _ = tokio::time::timeout(Duration::from_secs(1), socket.send(frame)).await;
}
