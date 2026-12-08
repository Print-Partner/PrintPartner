//! Share on network (GRE-1679): the own install's switch over the runtime LAN
//! listener. It is off until the user turns it on, and the choice is kept in
//! `share-on-network.json` in the data directory so the next start restores
//! it. Only the desktop launcher restores it; a server (Docker) start never
//! reads the file. Sign-in, pairing and admission stay as the listener
//! defines them: see docs/network-sharing.md#share-on-network-switch-gre-1679.
use crate::{preferences, state_file};
use anyhow::{Context, Result, ensure};
use pp_gateway::{
    LanError, LanListenerConfig, LanListenerControl, LanListenerStatus, LanSelfTestProbe,
};
use pp_storage::lease::StorageLease;
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, SocketAddr};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

const FILE: &str = "share-on-network.json";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u8,
    enabled: bool,
}

/// The saved choice. A missing file is off.
pub(crate) fn read(owner: &StorageLease) -> Result<bool> {
    let Some(snapshot) = state_file::read(owner, FILE)? else {
        return Ok(false);
    };
    let document: Document =
        serde_json::from_slice(&snapshot.bytes).context("Invalid share-on-network.json")?;
    ensure!(
        document.version == 1,
        "Unsupported share-on-network.json version"
    );
    Ok(document.enabled)
}

pub(crate) fn write(owner: &StorageLease, enabled: bool) -> Result<()> {
    let previous = state_file::read(owner, FILE)?;
    let bytes = serde_json::to_vec(&Document {
        version: 1,
        enabled,
    })?;
    state_file::publish(owner, FILE, &bytes, previous.as_ref())
}

/// Whether the LAN listener is serving. First-run status reads it, so the
/// app never says "loopback only" while it is shared.
pub(crate) type SharingFlag = Arc<AtomicBool>;

/// Where another device opens this install while sharing is on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shared {
    /// `http://<LAN address>:<port>`, or `None` when this computer has no
    /// network address to offer. Never loopback for a wildcard bind.
    pub url: Option<String>,
    pub port: u16,
    /// The port asked for first, when it was in use and another was bound.
    pub fallback_from: Option<u16>,
}

/// Why the switch did not change. The texts hold no path, address or secret.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShareFailure {
    /// Nobody could sign in or pair from the network yet; sharing stays off.
    NeedsSignIn,
    /// No port could be opened; sharing stays off.
    NoPort,
    /// The choice could not be saved. Sharing is off for this run.
    NotSaved,
    /// The runtime is stopping or could not check sign-in; sharing stays off.
    Unavailable,
}

impl From<LanError> for ShareFailure {
    fn from(error: LanError) -> Self {
        match error {
            LanError::AuthRequired => Self::NeedsSignIn,
            LanError::Bind(_) => Self::NoPort,
            LanError::AuthCheckUnavailable
            | LanError::Stopping
            | LanError::Reconfigure { .. }
            | LanError::Unavailable => Self::Unavailable,
        }
    }
}

/// The Share on network switch of a running own install.
#[derive(Clone)]
pub struct ShareOnNetwork {
    lan: LanListenerControl,
    preferences: preferences::Client,
    config: LanListenerConfig,
    on: SharingFlag,
    /// One change at a time, so two clicks cannot interleave.
    turn: Arc<tokio::sync::Mutex<()>>,
}

impl ShareOnNetwork {
    pub(crate) fn new(
        lan: LanListenerControl,
        preferences: preferences::Client,
        config: LanListenerConfig,
        on: SharingFlag,
    ) -> Self {
        Self {
            lan,
            preferences,
            config,
            on,
            turn: Arc::default(),
        }
    }

    /// The address being shared, or `None` while sharing is off.
    pub fn shared(&self) -> Option<Shared> {
        shared(self.lan.status())
    }

    /// Open the LAN listener, then save the choice. The listener refuses to
    /// open until a password, a live pairing code or a live paired device
    /// exists. If the choice cannot be saved the listener closes again.
    pub async fn turn_on(&self) -> Result<Shared, ShareFailure> {
        let _turn = self.turn.lock().await;
        let status = self.lan.enable(self.config).await?;
        if let Err(error) = self.preferences.set_sharing(true).await {
            tracing::error!(error = %format!("{error:#}"), "share_on_network_not_saved");
            let _ = self.lan.disable().await;
            self.on.store(false, Ordering::Release);
            return Err(ShareFailure::NotSaved);
        }
        self.on.store(true, Ordering::Release);
        shared(status).ok_or(ShareFailure::Unavailable)
    }

    /// Save the choice, then close the LAN listener and its connections. The
    /// listener closes even when the choice cannot be saved.
    pub async fn turn_off(&self) -> Result<(), ShareFailure> {
        let _turn = self.turn.lock().await;
        let saved = self.preferences.set_sharing(false).await;
        let closed = self.lan.disable().await;
        self.on.store(self.lan.status().enabled, Ordering::Release);
        if let Err(error) = saved {
            tracing::error!(error = %format!("{error:#}"), "share_on_network_not_saved");
            return Err(ShareFailure::NotSaved);
        }
        closed.map_err(ShareFailure::from)
    }

    /// Startup: reopen the listener when the saved choice is on. A choice
    /// that cannot be read, or a listener that cannot open, leaves sharing
    /// off for this run and the saved choice untouched.
    pub(crate) async fn restore(&self, saved: Result<bool>) {
        let _turn = self.turn.lock().await;
        match saved {
            Ok(false) => {}
            Ok(true) => match self.lan.enable(self.config).await {
                Ok(_) => self.on.store(true, Ordering::Release),
                Err(error) => tracing::warn!(%error, "share_on_network_not_restored"),
            },
            Err(error) => {
                tracing::warn!(error = %format!("{error:#}"), "share_on_network_unreadable");
            }
        }
    }
}

fn shared(status: LanListenerStatus) -> Option<Shared> {
    // The address the OS would send from; a UDP connect sends no packet.
    shared_at(status, |bind| pp_gateway::SystemLanProbe.route(bind))
}

/// `route` answers which local address reaches the network for a wildcard
/// bind. Loopback is never offered for one: it would not work on another
/// device.
fn shared_at(
    status: LanListenerStatus,
    route: impl FnOnce(IpAddr) -> std::io::Result<IpAddr>,
) -> Option<Shared> {
    let address = status.address.filter(|_| status.enabled)?;
    let ip = if address.ip().is_unspecified() {
        route(address.ip())
            .ok()
            .map(|ip| ip.to_canonical())
            .filter(|ip| !ip.is_loopback() && !ip.is_unspecified())
    } else {
        Some(address.ip())
    };
    Some(Shared {
        url: ip.map(|ip| format!("http://{}", SocketAddr::new(ip, address.port()))),
        port: address.port(),
        fallback_from: status.requested_port.filter(|_| status.fallback_used),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bound(address: &str, requested: u16) -> LanListenerStatus {
        let address: SocketAddr = address.parse().unwrap();
        LanListenerStatus {
            enabled: true,
            https: false,
            address: Some(address),
            requested_port: Some(requested),
            actual_port: Some(address.port()),
            fallback_used: requested != address.port(),
        }
    }

    #[test]
    fn ticket_gre_1679_shared_address_is_the_lan_address_never_loopback() {
        let unused = |_| -> std::io::Result<IpAddr> { panic!("an explicit bind needs no route") };
        assert_eq!(shared_at(LanListenerStatus::OFF, unused), None);
        // A wildcard bind is shown at the address the OS routes from.
        let lan = |_| Ok("192.0.2.20".parse().unwrap());
        assert_eq!(
            shared_at(bound("0.0.0.0:8080", 8080), lan),
            Some(Shared {
                url: Some("http://192.0.2.20:8080".into()),
                port: 8080,
                fallback_from: None,
            })
        );
        // After a port fallback it names the port that was bound.
        assert_eq!(
            shared_at(bound("0.0.0.0:8083", 8080), lan),
            Some(Shared {
                url: Some("http://192.0.2.20:8083".into()),
                port: 8083,
                fallback_from: Some(8080),
            })
        );
        let v6 = |_| Ok("2001:db8::20".parse().unwrap());
        let shared = shared_at(bound("[::]:8080", 8080), v6).unwrap();
        assert_eq!(shared.url.as_deref(), Some("http://[2001:db8::20]:8080"));
        // No route, or only loopback: the port is still reported, no address.
        let offline: [fn(IpAddr) -> std::io::Result<IpAddr>; 4] = [
            |_| Err(std::io::ErrorKind::NetworkUnreachable.into()),
            |_| Ok("127.0.0.1".parse().unwrap()),
            |_| Ok("::ffff:127.0.0.1".parse().unwrap()),
            |_| Ok("0.0.0.0".parse().unwrap()),
        ];
        for route in offline {
            let shared = shared_at(bound("0.0.0.0:8080", 8080), route).unwrap();
            assert_eq!((shared.url, shared.port), (None, 8080));
        }
        // An explicit bind is shown as bound.
        let shared = shared_at(bound("192.0.2.7:9000", 9000), unused).unwrap();
        assert_eq!(shared.url.as_deref(), Some("http://192.0.2.7:9000"));
    }
}
