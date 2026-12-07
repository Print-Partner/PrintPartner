//! Admission for an explicitly enabled IP-address HTTP listener.
use anyhow::{Result, ensure};
use axum::http::{Method, Request};
use std::net::IpAddr;

/// Validate the browser-visible HTTPS authority and require `https://{Host}`
/// `Origin` on unsafe methods and upgrades. Configured `allowed_dns_names` are
/// admitted alongside literal IPs.
pub fn https_origin<B>(
    request: &Request<B>,
    allowed_dns_names: &[String],
) -> Result<(String, String)> {
    let validated = https_authority(request, allowed_dns_names)?;
    require_origin_for_mutation(request)?;
    Ok(validated)
}

/// `https_origin` without its Origin-required rule, for MCP over LAN HTTPS.
pub fn https_authority<B>(
    request: &Request<B>,
    allowed_dns_names: &[String],
) -> Result<(String, String)> {
    validate_authority(request, "https", Some(allowed_dns_names))
}

/// Validate the browser-visible authority, including a published Docker port.
/// DNS names and forwarded authority are outside this listener's contract.
/// An unsafe request or an upgrade must carry the matching Origin.
pub fn origin<B>(request: &Request<B>) -> Result<(String, String)> {
    let validated = authority(request)?;
    require_origin_for_mutation(request)?;
    Ok(validated)
}

fn require_origin_for_mutation<B>(request: &Request<B>) -> Result<()> {
    let reading = matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    );
    ensure!(
        (reading && !request.headers().contains_key("upgrade"))
            || request.headers().contains_key("origin"),
        "Origin required"
    );
    Ok(())
}

/// `origin` without its Origin-required rule, for MCP: MCP clients are not
/// browsers and send no Origin, so the MCP key guard decides whether an unsafe
/// request without one may continue. A presented Origin must still match.
pub fn authority<B>(request: &Request<B>) -> Result<(String, String)> {
    validate_authority(request, "http", None)
}

fn whatwg_ipv6(v6: std::net::Ipv6Addr) -> String {
    use std::fmt::Write as _;
    let segs = v6.segments();
    let (mut best_start, mut best_len, mut i) = (None, 1usize, 0usize);
    while i < 8 {
        if segs[i] == 0 {
            let start = i;
            while i < 8 && segs[i] == 0 {
                i += 1;
            }
            if i - start > best_len {
                (best_start, best_len) = (Some(start), i - start);
            }
        } else {
            i += 1;
        }
    }
    let (mut out, mut ignore0) = (String::from("["), false);
    for (idx, &seg) in segs.iter().enumerate() {
        if ignore0 && seg == 0 {
            continue;
        }
        ignore0 = false;
        if best_start == Some(idx) {
            out.push_str(if idx == 0 { "::" } else { ":" });
            ignore0 = true;
            continue;
        }
        let _ = write!(out, "{seg:x}{}", if idx == 7 { "" } else { ":" });
    }
    out.push(']');
    out
}

fn parsed_host_tuple(
    raw: &str,
    auth: &axum::http::uri::Authority,
    allowed_dns: Option<&[String]>,
    default_port: u16,
) -> Result<(String, u16)> {
    ensure!(!raw.contains('@'), "Invalid Host");
    let raw_host = auth.host();
    let bracketed = raw_host.starts_with('[') && raw_host.ends_with(']');
    let ip_text = if bracketed {
        &raw_host[1..raw_host.len() - 1]
    } else {
        raw_host
    };
    if let Ok(ip) = ip_text.parse::<IpAddr>() {
        ensure!(bracketed == ip.is_ipv6(), "Invalid Host");
        let check = ip.to_canonical();
        ensure!(
            !check.is_unspecified() && !check.is_multicast(),
            "Invalid Host"
        );
        ensure!(
            raw == raw_host || raw.parse::<std::net::SocketAddr>().is_ok(),
            "Invalid port"
        );
        let canon_ip = match ip {
            IpAddr::V4(v4) => v4.to_string(),
            IpAddr::V6(v6) => whatwg_ipv6(v6),
        };
        return Ok((canon_ip, auth.port_u16().unwrap_or(default_port)));
    }
    let Some(allowed) = allowed_dns else {
        anyhow::bail!("Invalid Host");
    };
    let dns = raw_host.strip_suffix('.').unwrap_or(raw_host);
    ensure!(
        !dns.is_empty()
            && !dns.eq_ignore_ascii_case("localhost")
            && !dns.to_ascii_lowercase().ends_with(".localhost")
            && allowed.iter().any(|item| item.eq_ignore_ascii_case(dns)),
        "Invalid Host"
    );
    ensure!(
        raw == raw_host
            || auth
                .port_u16()
                .is_some_and(|p| raw == format!("{raw_host}:{p}")),
        "Invalid port"
    );
    Ok((
        raw_host.to_ascii_lowercase(),
        auth.port_u16().unwrap_or(default_port),
    ))
}

fn validate_authority<B>(
    request: &Request<B>,
    scheme: &str,
    allowed_dns: Option<&[String]>,
) -> Result<(String, String)> {
    let hdrs = request.headers();
    ensure!(hdrs.get_all("host").iter().count() == 1, "Invalid Host");
    let host = hdrs["host"].to_str()?;
    let auth: axum::http::uri::Authority = host.parse()?;
    let https = scheme == "https";
    let expected_tuple = parsed_host_tuple(host, &auth, allowed_dns, if https { 443 } else { 80 })?;
    if let Some(uri_auth) = request.uri().authority() {
        ensure!(
            request
                .uri()
                .scheme_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(scheme)),
            "Invalid scheme"
        );
        if https {
            let uri_tuple = parsed_host_tuple(uri_auth.as_str(), uri_auth, allowed_dns, 443)?;
            ensure!(uri_tuple == expected_tuple, "Invalid authority");
        } else {
            ensure!(uri_auth.as_str() == host, "Invalid authority");
        }
    } else {
        ensure!(request.uri().scheme().is_none(), "Invalid scheme");
    }
    ensure!(
        !hdrs
            .keys()
            .any(|k| k == "forwarded" || k.as_str().starts_with("x-forwarded-")),
        "Forwarded authority is unsupported"
    );
    ensure!(hdrs.get_all("origin").iter().count() <= 1, "Invalid Origin");
    let origin = if https {
        let (canon_host, port) = expected_tuple;
        let canonical = if port == 443 {
            format!("https://{canon_host}")
        } else {
            format!("https://{canon_host}:{port}")
        };
        if let Some(presented) = hdrs.get("origin") {
            let raw = presented.to_str()?;
            let rest = raw
                .strip_prefix("https://")
                .ok_or_else(|| anyhow::anyhow!("Invalid Origin"))?;
            ensure!(
                !rest.is_empty()
                    && !rest.contains(['/', '?', '#'])
                    && !rest.chars().any(char::is_whitespace),
                "Invalid Origin"
            );
            let orig_auth: axum::http::uri::Authority = rest.parse()?;
            ensure!(
                parsed_host_tuple(rest, &orig_auth, allowed_dns, 443)? == (canon_host, port),
                "Invalid Origin"
            );
        }
        canonical
    } else {
        let origin = format!("{scheme}://{host}");
        ensure!(
            hdrs.get("origin")
                .is_none_or(|v| v.as_bytes() == origin.as_bytes()),
            "Invalid Origin"
        );
        origin
    };
    ensure!(
        !hdrs
            .get_all("sec-fetch-site")
            .iter()
            .any(|v| v == "cross-site"),
        "Cross-site request"
    );
    Ok((origin, host.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(method: &str, host: &str, origin: Option<&str>) -> Request<()> {
        let mut builder = Request::builder()
            .method(method)
            .uri("/api/v1/plans")
            .header("host", host);
        if let Some(origin) = origin {
            builder = builder.header("origin", origin);
        }
        builder.body(()).unwrap()
    }

    /// `request` with one more header appended, possibly a second of its name.
    fn with_header(mut req: Request<()>, name: &str, value: &str) -> Request<()> {
        req.headers_mut().append(
            axum::http::header::HeaderName::from_bytes(name.as_bytes()).unwrap(),
            value.parse().unwrap(),
        );
        req
    }

    #[test]
    fn published_ports_and_ipv6_are_validated_against_the_browser_authority() {
        for host in [
            "127.0.0.1:18080",
            "192.168.1.5:8080",
            "[::1]:18080",
            "[fd00::1]:8080",
        ] {
            let expected = format!("http://{host}");
            assert_eq!(
                origin(&request("POST", host, Some(&expected))).unwrap(),
                (expected, host.to_owned())
            );
            assert!(origin(&request("GET", host, None)).is_ok());
        }
    }

    #[test]
    fn invalid_authority_and_cross_site_requests_are_refused() {
        for host in [
            "localhost:8080",
            "attacker.example",
            "user@127.0.0.1:8080",
            "0.0.0.0:8080",
            "[::]:8080",
            "[::ffff:0.0.0.0]:8080",
            "[::ffff:224.0.0.1]:8080",
            "127.0.0.1:99999",
            "127.0.0.1:",
            "127.0.0.1:+8080",
        ] {
            assert!(origin(&request("GET", host, None)).is_err(), "{host}");
        }
        let host = "127.0.0.1:18080";
        assert!(origin(&request("POST", host, None)).is_err());
        assert!(origin(&request("POST", host, Some("http://127.0.0.1:8080"))).is_err());
        for (name, value) in [
            ("host", host),
            ("origin", "http://127.0.0.1:18080"),
            ("forwarded", "for=127.0.0.1"),
            ("x-forwarded-host", host),
            ("sec-fetch-site", "cross-site"),
        ] {
            let req = request("POST", host, Some("http://127.0.0.1:18080"));
            assert!(origin(&with_header(req, name, value)).is_err(), "{name}");
        }
        let mut req = request("GET", host, None);
        req.headers_mut()
            .insert("upgrade", "websocket".parse().unwrap());
        assert!(origin(&req).is_err());
        req.headers_mut().remove("upgrade");
        *req.uri_mut() = "http://192.168.1.5:8080/api/v1/plans".parse().unwrap();
        assert!(origin(&req).is_err());
    }

    #[test]
    fn authority_drops_only_the_origin_required_rule() {
        let host = "192.168.1.5:8080";
        let expected = (format!("http://{host}"), host.to_owned());
        assert!(origin(&request("POST", host, None)).is_err());
        assert_eq!(authority(&request("POST", host, None)).unwrap(), expected);
        assert_eq!(
            authority(&request("POST", host, Some("http://192.168.1.5:8080"))).unwrap(),
            expected
        );
        assert!(authority(&request("POST", host, Some("http://192.168.1.6:8080"))).is_err());
        assert!(authority(&request("POST", "attacker.example:8080", None)).is_err());
        for (name, value) in [
            ("host", host),
            ("forwarded", "for=127.0.0.1"),
            ("x-forwarded-host", host),
            ("sec-fetch-site", "cross-site"),
        ] {
            let req = with_header(request("POST", host, None), name, value);
            assert!(authority(&req).is_err(), "{name}");
        }
    }
}
