//! Receive Bambu LAN announcements only while a search is open.
//! Never follow a Location URL or pass the device serial to the browser.
use super::{BAMBU_PORT, Candidates, LIMIT, Source};
use socket2::{Domain, Protocol, Socket, Type};
use std::{
    collections::BTreeMap,
    io,
    net::{IpAddr, Ipv4Addr, SocketAddrV4},
};
use tokio::{
    net::UdpSocket,
    time::{Instant, timeout_at},
};

const DEVICE: &str = "urn:bambulab-com:device:3dprinter:1";
const MAX_PACKET: usize = 4096;

fn label(packet: &[u8], sender: Ipv4Addr) -> Option<&str> {
    if !sender.is_private() || packet.len() > MAX_PACKET {
        return None;
    }
    let mut lines = std::str::from_utf8(packet).ok()?.lines();
    if !lines.next()?.eq_ignore_ascii_case("NOTIFY * HTTP/1.1") {
        return None;
    }
    let (mut device, mut subtype, mut address, mut name, mut serial) =
        (None, None, None, None, None);
    for line in lines {
        if line.is_empty() {
            break;
        }
        let (key, value) = line.split_once(':')?;
        let field = match key.to_ascii_lowercase().as_str() {
            "nt" => &mut device,
            "nts" => &mut subtype,
            "location" => &mut address,
            "devname.bambu.com" => &mut name,
            "usn" => &mut serial,
            _ => continue,
        };
        if field.replace(value.trim()).is_some() {
            return None;
        }
    }
    if !device?.eq_ignore_ascii_case(DEVICE)
        || !subtype?.eq_ignore_ascii_case("ssdp:alive")
        || address?.parse::<Ipv4Addr>().ok()? != sender
    {
        return None;
    }
    Some(
        name.filter(|s| {
            !s.is_empty()
                && s.len() <= 96
                && !s.chars().any(char::is_control)
                && !serial.is_some_and(|id| !id.is_empty() && s.contains(id))
        })
        .unwrap_or("Bambu printer"),
    )
}

fn bind(port: u16, interfaces: &[Ipv4Addr]) -> io::Result<(UdpSocket, bool)> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    #[cfg(unix)]
    socket.set_reuse_address(true)?;
    #[cfg(target_os = "macos")]
    socket.set_reuse_port(true)?;
    socket.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port).into())?;
    socket.set_nonblocking(true)?;
    // Some firmware broadcasts, some uses multicast. A failed group join
    // still leaves the broadcast listener usable.
    let mut joined = false;
    for ip in interfaces {
        joined |= socket
            .join_multicast_v4(&Ipv4Addr::new(239, 255, 255, 250), ip)
            .is_ok();
    }
    Ok((UdpSocket::from_std(socket.into())?, joined))
}

#[derive(Default)]
struct Heard {
    printers: BTreeMap<Ipv4Addr, String>,
    warning: Option<&'static str>,
}

async fn listen(port: u16, interfaces: &[Ipv4Addr], end: Instant) -> Heard {
    let mut heard = Heard::default();
    let Ok((socket, joined)) = bind(port, interfaces) else {
        heard.warning = Some(if port == 1990 {
            "Bambu discovery could not listen on UDP 1990."
        } else {
            "Bambu discovery could not listen on UDP 2021."
        });
        return heard;
    };
    if !joined {
        heard.warning = Some("Bambu multicast is unavailable. Listening for broadcasts only.");
    }
    let mut packet = [0; MAX_PACKET + 1];
    for _ in 0..512 {
        let (n, source) = match timeout_at(end, socket.recv_from(&mut packet)).await {
            Err(_) => break,
            Ok(Err(_)) => {
                heard.warning = Some("Bambu announcements were interrupted.");
                break;
            }
            Ok(Ok(pair)) => pair,
        };
        if let IpAddr::V4(ip) = source.ip()
            && let Some(name) = label(&packet[..n], ip)
        {
            heard.printers.insert(ip, name.to_owned());
            if heard.printers.len() == LIMIT {
                break;
            }
        }
    }
    heard
}

pub(super) async fn announcements(end: Instant) -> (Candidates, Vec<&'static str>) {
    let interfaces = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|a| match a.ip() {
            IpAddr::V4(ip) if ip.is_private() => Some(ip),
            _ => None,
        })
        .collect::<Vec<_>>();
    let (first, second) = tokio::join!(
        listen(1990, &interfaces, end),
        listen(2021, &interfaces, end)
    );
    let mut found = Candidates::default();
    for (ip, name) in first.printers.into_iter().chain(second.printers) {
        found.add(ip, BAMBU_PORT, &name, Source::Ssdp);
    }
    let mut warnings = first
        .warning
        .into_iter()
        .chain(second.warning)
        .collect::<Vec<_>>();
    warnings.dedup();
    (found, warnings)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "NOTIFY * HTTP/1.1\r\nHost: 239.255.255.250:1990\r\nLocation: 192.168.4.29\r\nNT: urn:bambulab-com:device:3dprinter:1\r\nNTS: ssdp:alive\r\nUSN: UNIT-123\r\ndevname.BAMBU.com: Workshop Mini\r\n\r\n";

    #[test]
    fn accepts_only_live_bambu_notifications_from_the_advertised_private_address() {
        let sender = Ipv4Addr::new(192, 168, 4, 29);
        assert_eq!(label(GOOD.as_bytes(), sender), Some("Workshop Mini"));
        assert_eq!(
            label(GOOD.replace("\r\n", "\n").as_bytes(), sender),
            Some("Workshop Mini")
        );
        for (from, to) in [
            ("NOTIFY", "M-SEARCH"),
            ("ssdp:alive", "ssdp:byebye"),
            ("3dprinter", "scanner"),
            ("192.168.4.29", "192.168.4.11"),
            ("192.168.4.29", "http://192.168.4.29"),
            ("NTS:", "NTS: ssdp:alive\r\nNTS:"),
        ] {
            assert_eq!(label(GOOD.replace(from, to).as_bytes(), sender), None);
        }
        for ip in [Ipv4Addr::LOCALHOST, Ipv4Addr::new(203, 0, 113, 9)] {
            assert_eq!(
                label(GOOD.replace("192.168.4.29", &ip.to_string()).as_bytes(), ip),
                None
            );
        }
        assert_eq!(label(&[0xff], sender), None);
        assert_eq!(
            label(
                format!("{GOOD}{}", "a".repeat(MAX_PACKET)).as_bytes(),
                sender
            ),
            None
        );
        for name in ["", "UNIT-123", "Printer UNIT-123", "bad\u{0}name"] {
            assert_eq!(
                label(GOOD.replace("Workshop Mini", name).as_bytes(), sender),
                Some("Bambu printer")
            );
        }
    }
}
