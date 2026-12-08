//! Share on network (GRE-1679): the own install's switch over the runtime LAN
//! listener. It is off until the owner turns it on, after agreeing that it is
//! plain HTTP on the home network ([`PlainHttpApproved`]). It binds only this
//! computer's private home-network address, never every interface, and the
//! choice is kept in `share-on-network.json` in the data directory so the
//! next start restores it. Only the macOS and Linux desktop launcher has the
//! switch; a server (Docker) start never reads the file. Sign-in, pairing and
//! admission stay as the listener defines them: see
//! docs/network-sharing.md#share-on-network-switch-gre-1679.
use crate::{preferences, state_file};
use anyhow::{Context, Result, ensure};
use pp_gateway::{
    DEFAULT_LAN_PORT, LanError, LanListenerConfig, LanListenerControl, LanListenerStatus,
    LanSelfTestProbe,
};
use pp_storage::lease::StorageLease;
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

const FILE: &str = "share-on-network.json";

/// The switch exists on these systems only; Windows is M7 (GRE-1680).
pub(crate) const HAS_SWITCH: bool = cfg!(any(target_os = "macos", target_os = "linux"));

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
    write_with(owner, enabled, |_| Ok(()))
}

/// `write` with a hook at each publication step, so tests can fail one.
pub(crate) fn write_with(
    owner: &StorageLease,
    enabled: bool,
    boundary: impl FnMut(state_file::Boundary) -> Result<()>,
) -> Result<()> {
    let previous = state_file::read(owner, FILE)?;
    let bytes = serde_json::to_vec(&Document {
        version: 1,
        enabled,
    })?;
    state_file::publish_with(owner, FILE, &bytes, previous.as_ref(), boundary)
}

/// A private IPv4 address (10/8, 172.16/12, 192.168/16): what a home network
/// hands out. Public, carrier-grade NAT, link-local and IPv6 addresses are
/// not treated as the home network.
fn home_address(ip: IpAddr) -> Option<Ipv4Addr> {
    match ip.to_canonical() {
        IpAddr::V4(ip) if ip.is_private() => Some(ip),
        _ => None,
    }
}

/// Whether a peer the LAN listener accepted is inside the home network: a
/// private IPv4 address, or this computer itself. A connection that a router
/// forwarded from the internet keeps its public source address and fails.
pub(crate) fn is_home_peer(peer: IpAddr) -> bool {
    peer.to_canonical().is_loopback() || home_address(peer).is_some()
}

/// Where the switch binds, given the address the OS routes from: that one
/// private address on [`DEFAULT_LAN_PORT`], or a refusal. Never a wildcard.
fn home_config(routed: std::io::Result<IpAddr>) -> Result<LanListenerConfig, ShareFailure> {
    let ip = routed
        .ok()
        .and_then(home_address)
        .ok_or(ShareFailure::NoHomeNetwork)?;
    Ok(LanListenerConfig {
        bind_ip: IpAddr::V4(ip),
        preferred_port: DEFAULT_LAN_PORT,
    })
}

/// Answers where to bind at the moment the switch turns on.
pub(crate) type Bind = Arc<dyn Fn() -> Result<LanListenerConfig, ShareFailure> + Send + Sync>;

/// The shipped answer: the address the OS would send from. The route lookup
/// connects a UDP socket and sends no packet.
pub(crate) fn home_bind() -> Bind {
    Arc::new(|| home_config(pp_gateway::SystemLanProbe.route(Ipv4Addr::UNSPECIFIED.into())))
}

/// Whether the LAN listener is serving. First-run status reads it, so the
/// app never says "loopback only" while it is shared.
pub(crate) type SharingFlag = Arc<AtomicBool>;

/// The owner's informed approval of an insecure LAN option, which
/// docs/architecture.md requires before one opens: they were told that
/// sharing is plain HTTP, without encryption, on the home network, and
/// agreed. Construct it only where that was shown and accepted.
#[derive(Clone, Copy, Debug)]
pub struct PlainHttpApproved;

/// Where another device opens this install while sharing is on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shared {
    /// `http://<home-network address>:<port>`: the one address bound.
    pub url: String,
    pub port: u16,
    /// The port asked for first, when it was in use and another was bound.
    pub fallback_from: Option<u16>,
}

/// Why the switch did not change. The texts hold no path, address or secret.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShareFailure {
    /// Nobody could sign in or pair from the network yet; sharing stays off.
    NeedsSignIn,
    /// This computer has no private home-network address; sharing stays off.
    NoHomeNetwork,
    /// No port could be opened; sharing stays off.
    NoPort,
    /// The choice could not be saved. Sharing is off now. What the next start
    /// does follows the file as it reads after the failure: `Some(true)`
    /// shares again, `Some(false)` does not, `None` could not be read back.
    NotSaved { shares_at_next_start: Option<bool> },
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
    bind: Bind,
    on: SharingFlag,
    /// The saved choice as last read or written; `None` when unreadable.
    saved: Arc<Mutex<Option<bool>>>,
    /// One change at a time, so two clicks cannot interleave.
    turn: Arc<tokio::sync::Mutex<()>>,
}

impl ShareOnNetwork {
    pub(crate) fn new(
        lan: LanListenerControl,
        preferences: preferences::Client,
        bind: Bind,
        on: SharingFlag,
    ) -> Self {
        Self {
            lan,
            preferences,
            bind,
            on,
            saved: Arc::default(),
            turn: Arc::default(),
        }
    }

    /// The address being shared, or `None` while sharing is off.
    pub fn shared(&self) -> Option<Shared> {
        shared(self.lan.status())
    }

    /// Whether the next start will share: the saved choice, which can differ
    /// from what is live after a failed save or a start with no home network.
    /// `None` when the saved choice could not be read.
    pub fn shares_at_next_start(&self) -> Option<bool> {
        *self.saved.lock().unwrap_or_else(|lock| lock.into_inner())
    }

    fn remember(&self, saved: Option<bool>) -> Option<bool> {
        *self.saved.lock().unwrap_or_else(|lock| lock.into_inner()) = saved;
        saved
    }

    /// Save the choice and return what the file holds afterwards. A failed
    /// save is read back, because it can fail before or after the new file
    /// was published.
    async fn save(&self, enabled: bool) -> Option<bool> {
        let saved = match self.preferences.set_sharing(enabled).await {
            Ok(()) => Some(enabled),
            Err(error) => {
                tracing::error!(error = %format!("{error:#}"), "share_on_network_not_saved");
                self.preferences.sharing().await.ok()
            }
        };
        self.remember(saved)
    }

    /// Open the LAN listener on this computer's home-network address, then
    /// save the choice. The listener refuses to open until a password, a live
    /// pairing code or a live paired device exists. Sharing stays on only if
    /// the saved choice reads on afterwards; otherwise the listener closes.
    pub async fn turn_on(&self, _approved: PlainHttpApproved) -> Result<Shared, ShareFailure> {
        let _turn = self.turn.lock().await;
        let status = match self.lan.status() {
            status if status.enabled => status,
            _ => self.lan.enable((self.bind)()?).await?,
        };
        let saved = self.save(true).await;
        if saved != Some(true) {
            let _ = self.lan.disable().await;
            self.on.store(self.lan.status().enabled, Ordering::Release);
            return Err(ShareFailure::NotSaved {
                shares_at_next_start: saved,
            });
        }
        self.on.store(true, Ordering::Release);
        shared(status).ok_or(ShareFailure::Unavailable)
    }

    /// Save the choice, then close the LAN listener and its connections. The
    /// listener closes even when the choice cannot be saved; the failure then
    /// says whether the next start would share again.
    pub async fn turn_off(&self) -> Result<(), ShareFailure> {
        let _turn = self.turn.lock().await;
        let saved = self.save(false).await;
        let closed = self.lan.disable().await;
        self.on.store(self.lan.status().enabled, Ordering::Release);
        if saved != Some(false) {
            return Err(ShareFailure::NotSaved {
                shares_at_next_start: saved,
            });
        }
        closed.map_err(ShareFailure::from)
    }

    /// Startup: reopen the listener when the saved choice is on. A choice
    /// that cannot be read, or a listener that cannot open, leaves sharing
    /// off for this run and the saved choice untouched.
    pub(crate) async fn restore(&self, saved: Result<bool>) {
        let _turn = self.turn.lock().await;
        match saved {
            Ok(saved) => {
                self.remember(Some(saved));
                if !saved {
                    return;
                }
                let opened = match (self.bind)() {
                    Ok(config) => self.lan.enable(config).await.map_err(ShareFailure::from),
                    Err(failure) => Err(failure),
                };
                match opened {
                    Ok(_) => self.on.store(true, Ordering::Release),
                    Err(failure) => tracing::warn!(?failure, "share_on_network_not_restored"),
                }
            }
            Err(error) => {
                self.remember(None);
                tracing::warn!(error = %format!("{error:#}"), "share_on_network_unreadable");
            }
        }
    }
}

/// The bound address. The switch never binds a wildcard, so a wildcard
/// listener is reported as not shared rather than guessed at.
fn shared(status: LanListenerStatus) -> Option<Shared> {
    let address = status
        .address
        .filter(|address| status.enabled && !address.ip().is_unspecified())?;
    Some(Shared {
        url: format!(
            "http://{}",
            SocketAddr::new(address.ip().to_canonical(), address.port())
        ),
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
    fn ticket_gre_1679_the_switch_binds_one_private_home_address_never_a_wildcard() {
        let config = |ip: &str| home_config(Ok(ip.parse().unwrap()));
        for home in "192.168.1.20 10.0.0.7 172.16.4.2 172.31.255.254".split(' ') {
            let bound = LanListenerConfig {
                bind_ip: home.parse().unwrap(),
                preferred_port: DEFAULT_LAN_PORT,
            };
            assert_eq!(config(home), Ok(bound), "{home}");
        }
        // Public, carrier-grade NAT, link-local, documentation, loopback,
        // unspecified and IPv6 addresses are not the home network.
        let others = "203.0.113.9 8.8.8.8 100.64.0.5 169.254.10.1 192.0.2.20 172.32.0.1 \
                      127.0.0.1 0.0.0.0 2001:db8::20 fd00::20 fe80::1 ::";
        for other in others.split(' ') {
            assert_eq!(config(other), Err(ShareFailure::NoHomeNetwork), "{other}");
        }
        let mapped = config("::ffff:192.168.1.20").unwrap().bind_ip;
        assert_eq!(mapped.to_string(), "192.168.1.20");
        let unreachable = std::io::ErrorKind::NetworkUnreachable.into();
        let refused = home_config(Err(unreachable));
        assert_eq!(refused, Err(ShareFailure::NoHomeNetwork));
    }

    #[test]
    fn ticket_gre_1679_only_home_network_peers_are_admitted() {
        for peer in "192.168.1.44 10.1.2.3 172.20.0.9 127.0.0.1 ::1 ::ffff:10.0.0.2".split(' ') {
            assert!(is_home_peer(peer.parse().unwrap()), "{peer}");
        }
        let outside =
            "203.0.113.9 8.8.8.8 100.64.0.5 169.254.1.1 2001:db8::1 fd00::1 ::ffff:8.8.8.8";
        for peer in outside.split(' ') {
            assert!(!is_home_peer(peer.parse().unwrap()), "{peer}");
        }
    }

    #[test]
    fn ticket_gre_1679_shared_address_is_the_bound_address() {
        assert_eq!(shared(LanListenerStatus::OFF), None);
        assert_eq!(
            shared(bound("192.168.1.20:8080", 8080)),
            Some(Shared {
                url: "http://192.168.1.20:8080".into(),
                port: 8080,
                fallback_from: None,
            })
        );
        // After a port fallback it names the port that was bound.
        assert_eq!(
            shared(bound("192.168.1.20:8083", 8080)),
            Some(Shared {
                url: "http://192.168.1.20:8083".into(),
                port: 8083,
                fallback_from: Some(8080),
            })
        );
        // A wildcard listener is not something this switch opened.
        assert_eq!(shared(bound("0.0.0.0:8080", 8080)), None);
        assert_eq!(shared(bound("[::]:8080", 8080)), None);
    }
}
