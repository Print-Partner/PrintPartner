//! Discovery suggests numeric addresses. No HTTP or printer connection is opened here.
use super::{Driver, Host, Lookup, Map, get};
use crate::error::{Error, Result, ensure, require};
use axum::{
    Json,
    extract::{Path, State as App},
    http::HeaderMap,
};
use hickory_resolver::{
    TokioResolver,
    config::{NameServerConfig, ResolveHosts, ResolverConfig},
    net::{NetError, runtime::TokioRuntimeProvider},
    proto::rr::RData,
    system_conf,
};
use mdns_sd::{IfKind, ServiceDaemon, ServiceEvent};
use serde::{Deserialize, Serialize};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddrV4},
    str::FromStr,
    time::Duration,
};
use tokio::time::{Instant, timeout_at};

const LIMIT: usize = 24;
// Prusa-Firmware-Buddy, src/common/config.h, LAN_HOSTNAME_DEF.
const PRUSA_NAMES: &[&str] = &[
    "prusa-core-one",
    "prusa-core-one-l",
    "prusa-xl",
    "prusa-mk4",
    "prusa-mk3-5",
    "prusa-mini",
    "prusa-ix",
];

#[derive(Clone, Copy, Debug)]
pub struct PrinterDns(SocketAddrV4);

impl std::fmt::Display for PrinterDns {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl FromStr for PrinterDns {
    type Err = &'static str;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        let address = value
            .parse::<SocketAddrV4>()
            .or_else(|_| {
                value
                    .parse::<Ipv4Addr>()
                    .map(|ip| SocketAddrV4::new(ip, 53))
            })
            .ok()
            .filter(|a| (a.ip().is_private() || a.ip().is_loopback()) && a.port() != 0);
        address
            .map(Self)
            .ok_or("Choose a private IPv4 or loopback DNS server with an optional port.")
    }
}

fn resolver(server: Option<PrinterDns>) -> Option<TokioResolver> {
    let servers = if let Some(PrinterDns(address)) = server {
        let mut ns = NameServerConfig::udp_and_tcp(IpAddr::V4(*address.ip()));
        for connection in &mut ns.connections {
            connection.port = address.port();
        }
        vec![ns]
    } else {
        let (config, _) = system_conf::read_system_conf().ok()?;
        // systemd-resolved's stub may decline single-label names even when the
        // DHCP resolver knows them. Use its configured upstreams in that case.
        #[cfg(target_os = "linux")]
        let config = if config
            .name_servers()
            .iter()
            .any(|ns| ns.ip == Ipv4Addr::new(127, 0, 0, 53))
        {
            let data = std::fs::read("/run/systemd/resolve/resolv.conf").ok()?;
            system_conf::parse_resolv_conf(data).ok()?.0
        } else {
            config
        };
        config
            .name_servers()
            .iter()
            .filter(|ns| match ns.ip {
                IpAddr::V4(ip) => ip.is_private() || ip.is_loopback(),
                IpAddr::V6(ip) => ip.is_unique_local() || ip.is_loopback(),
            })
            .take(3)
            .cloned()
            .collect()
    };
    if servers.is_empty() {
        return None;
    }
    let mut builder = TokioResolver::builder_with_config(
        ResolverConfig::from_name_servers(servers),
        TokioRuntimeProvider::default(),
    );
    let opts = builder.options_mut();
    opts.use_hosts_file = ResolveHosts::Never;
    opts.timeout = Duration::from_millis(1500);
    opts.attempts = 1;
    builder.build().ok()
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Search {
    hostname: String,
}

struct Query<'a> {
    mdns: Option<&'static str>,
    names: Vec<&'a str>,
    port: u16,
}
impl<'a> Query<'a> {
    fn new(driver: Driver, name: &'a str) -> Result<Self> {
        let (mdns, names, port) = match driver {
            Driver::PrusaLink => (Some("_prusalink._tcp.local."), PRUSA_NAMES, 80),
            Driver::Moonraker => (Some("_moonraker._tcp.local."), &[][..], 7125),
            Driver::Bambu if !name.is_empty() => (None, &[][..], 8883),
            Driver::Bambu => return Err(Error::Invalid("Enter a local printer hostname.".into())),
            _ => {
                return Err(Error::Invalid(
                    "Use a saved printer address for this driver.".into(),
                ));
            }
        };
        if name.is_empty() {
            return Ok(Self {
                mdns,
                names: names.to_vec(),
                port,
            });
        }
        require(
            name.len() <= 63
                && !name.starts_with('-')
                && !name.ends_with('-')
                && name.bytes().any(|b| b.is_ascii_alphabetic())
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
            "Use a short local hostname without a domain, address or port.",
        )?;
        Ok(Self {
            mdns: None,
            names: vec![name],
            port,
        })
    }
}

#[derive(Serialize)]
struct Candidate {
    endpoint: String,
    label: String,
    dns: bool,
    dns_name: Option<String>,
    mdns: bool,
    known: Option<String>,
}

#[derive(Default)]
struct Candidates(Map<Candidate>);

impl Candidates {
    fn announcement(&mut self, kind: &str, info: &mdns_sd::ResolvedService) {
        let label = info
            .get_fullname()
            .trim_end_matches(kind)
            .trim_end_matches('.');
        for ip in info.get_addresses_v4() {
            self.add(ip, info.get_port(), label, false);
        }
    }

    fn add(&mut self, ip: Ipv4Addr, port: u16, name: &str, dns: bool) {
        if !ip.is_private() || port == 0 {
            return;
        }
        let endpoint = match port {
            80 => format!("http://{ip}"),
            8883 if dns => format!("https://{ip}:8883"),
            _ => format!("http://{ip}:{port}"),
        };
        if let Some(row) = self.0.get_mut(&endpoint) {
            if dns {
                // A service label may differ from its factory DNS name. With
                // conflicting names there is no reliable model suggestion.
                if !row.dns {
                    row.dns_name = Some(name.to_owned());
                } else if row.dns_name.as_deref() != Some(name) {
                    row.dns_name = None;
                }
                row.dns = true;
            } else {
                row.mdns = true;
            }
        } else if self.0.len() < LIMIT {
            let label = name.chars().filter(|c| !c.is_control()).take(96).collect();
            self.0.insert(
                endpoint.clone(),
                Candidate {
                    endpoint,
                    label,
                    dns,
                    dns_name: dns.then(|| name.to_owned()),
                    mdns: !dns,
                    known: None,
                },
            );
        }
    }
}

// Dropping a ServiceDaemon handle alone leaves its worker and sockets alive.
struct MdnsListener(ServiceDaemon);

impl Drop for MdnsListener {
    fn drop(&mut self) {
        let _ = self.0.shutdown();
    }
}

async fn announcements(kind: &'static str, end: Instant) -> Result<Candidates> {
    let problem = || Error::Conflict("Printer announcements unavailable.".into());
    let listener = MdnsListener(ServiceDaemon::new().map_err(|_| problem())?);
    let daemon = &listener.0;
    daemon
        .disable_interface(IfKind::All)
        .map_err(|_| problem())?;
    let interfaces: Vec<_> = if_addrs::get_if_addrs()?
        .into_iter()
        .map(|a| a.ip())
        .filter(|ip| matches!(ip, IpAddr::V4(v) if v.is_private()))
        .collect();
    daemon.enable_interface(interfaces).map_err(|_| problem())?;
    let events = daemon.browse(kind).map_err(|_| problem())?;
    let mut found = Candidates::default();
    for _ in 0..256 {
        match timeout_at(end, events.recv_async()).await {
            Err(_) => break,
            Ok(Err(_)) => return Err(problem()),
            Ok(Ok(ServiceEvent::ServiceResolved(info))) => {
                found.announcement(kind, &info);
            }
            _ => {}
        }
        if found.0.len() == LIMIT {
            break;
        }
    }
    Ok(found)
}

#[derive(Default)]
struct DnsMatches {
    records: Vec<(String, Ipv4Addr)>,
    warning: Option<&'static str>,
}

async fn local_dns(server: Option<PrinterDns>, names: Vec<&str>, end: Instant) -> DnsMatches {
    let mut found = DnsMatches::default();
    if names.is_empty() {
        return found;
    }
    let setup = tokio::task::spawn_blocking(move || resolver(server));
    let Ok(Ok(Some(dns))) = timeout_at(end, setup).await else {
        found.warning = Some("Local DNS is unavailable.");
        return found;
    };
    let mut lookups = tokio::task::JoinSet::new();
    for label in names {
        let name = label.to_string();
        let dns = dns.clone();
        lookups.spawn(async move {
            // An absolute, single-label query never expands the domain search list.
            let reply = dns.ipv4_lookup(format!("{name}.")).await;
            (name, reply)
        });
    }
    while !lookups.is_empty() {
        match timeout_at(end, lookups.join_next()).await {
            Ok(Some(Ok((name, Ok(reply))))) => {
                for record in reply.answers().iter().take(LIMIT) {
                    if let RData::A(a) = &record.data {
                        found.records.push((name.clone(), a.0));
                    }
                }
            }
            Ok(Some(Ok((_, Err(e))))) if e.is_no_records_found() => {}
            Ok(Some(Ok((_, Err(NetError::Timeout))))) => {
                found.warning = Some("Some DNS lookups timed out.");
            }
            Ok(_) => found.warning = Some("Some DNS lookups failed."),
            Err(_) => {
                found.warning = Some("Some DNS lookups timed out.");
                break;
            }
        }
    }
    found.records.sort_unstable();
    found
}

#[derive(Serialize)]
pub struct Results {
    driver: Driver,
    candidates: Vec<Candidate>,
    warnings: Vec<&'static str>,
}

pub async fn nearby(
    App(host): App<Host>,
    h: HeaderMap,
    Path(target): Path<Lookup>,
    Json(search): Json<Search>,
) -> Result<Json<Results>> {
    let driver = target.driver(&*host.store()?, &h)?;
    let name = search.hostname.trim().to_ascii_lowercase();
    let query = Query::new(driver, &name)?;
    let end = Instant::now() + Duration::from_secs(4);
    let (found, dns) = tokio::join!(
        async {
            match query.mdns {
                Some(kind) => announcements(kind, end).await,
                None => Ok(Candidates::default()),
            }
        },
        local_dns(host.printer_dns, query.names, end)
    );
    let mut warnings: Vec<_> = dns.warning.into_iter().collect();
    let mut found = found.unwrap_or_else(|_| {
        warnings.push("Printer announcements are unavailable.");
        Candidates::default()
    });
    for (label, ip) in dns.records {
        found.add(ip, query.port, &label, true);
    }
    let db = host.store()?;
    ensure(
        target.driver(&db, &h)? == driver,
        "The printer changed. Reopen its connection.",
    )?;
    let state = db.read();
    if !found.0.is_empty() {
        let mut unavailable = false;
        for (k, p) in &state.farm.printers {
            let Ok(connection) = get(&db, k) else {
                unavailable = true;
                continue;
            };
            if let Some(c) = found.0.get_mut(&connection.endpoint) {
                c.known = Some(p.name.clone());
            }
        }
        if unavailable {
            warnings.push("Some saved addresses could not be checked.");
        }
    }
    Ok(Json(Results {
        driver,
        candidates: found.0.into_values().collect(),
        warnings,
    }))
}

#[cfg(test)]
mod tests;
