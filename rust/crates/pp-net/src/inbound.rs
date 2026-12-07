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

fn validate_authority<B>(
    request: &Request<B>,
    scheme: &str,
    allowed_dns_names: Option<&[String]>,
) -> Result<(String, String)> {
    let headers = request.headers();
    ensure!(headers.get_all("host").iter().count() == 1, "Invalid Host");
    let host = headers["host"].to_str()?;
    ensure!(!host.contains('@'), "Invalid Host");
    let authority: axum::http::uri::Authority = host.parse()?;
    let raw_host = authority.host();
    if let Ok(ip) = raw_host.trim_matches(['[', ']']).parse::<IpAddr>() {
        let ip = ip.to_canonical();
        ensure!(!ip.is_unspecified() && !ip.is_multicast(), "Invalid Host");
        ensure!(
            host == raw_host || host.parse::<std::net::SocketAddr>().is_ok(),
            "Invalid port"
        );
    } else if let Some(allowed) = allowed_dns_names {
        let dns = raw_host.strip_suffix('.').unwrap_or(raw_host);
        ensure!(
            !dns.is_empty()
                && !dns.eq_ignore_ascii_case("localhost")
                && !dns.to_ascii_lowercase().ends_with(".localhost")
                && allowed.iter().any(|item| item.eq_ignore_ascii_case(dns)),
            "Invalid Host"
        );
        ensure!(
            host == raw_host
                || authority
                    .port_u16()
                    .is_some_and(|port| host == format!("{raw_host}:{port}")),
            "Invalid port"
        );
    } else {
        anyhow::bail!("Invalid Host");
    }
    ensure!(
        request
            .uri()
            .authority()
            .is_none_or(|value| value.as_str() == host),
        "Invalid authority"
    );
    ensure!(
        !headers
            .keys()
            .any(|key| key == "forwarded" || key.as_str().starts_with("x-forwarded-")),
        "Forwarded authority is unsupported"
    );
    let origin = format!("{scheme}://{host}");
    let presented = headers.get("origin");
    ensure!(
        headers.get_all("origin").iter().count() <= 1
            && presented.is_none_or(|value| value.as_bytes() == origin.as_bytes()),
        "Invalid Origin"
    );
    ensure!(
        !headers
            .get_all("sec-fetch-site")
            .iter()
            .any(|value| value == "cross-site"),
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

    #[test]
    fn https_origin_and_authority_enforce_scheme_and_allowed_dns_sans() {
        let allowed = vec!["bench.local".to_owned()];
        assert_eq!(
            https_origin(
                &request("POST", "192.168.1.5:8443", Some("https://192.168.1.5:8443")),
                &allowed
            )
            .unwrap(),
            (
                "https://192.168.1.5:8443".to_owned(),
                "192.168.1.5:8443".to_owned()
            )
        );
        assert_eq!(
            https_origin(
                &request("POST", "bench.local:8443", Some("https://bench.local:8443")),
                &allowed
            )
            .unwrap(),
            (
                "https://bench.local:8443".to_owned(),
                "bench.local:8443".to_owned()
            )
        );
        // Reject HTTP origin on HTTPS listener and HTTPS origin on HTTP listener.
        assert!(
            https_origin(
                &request("POST", "192.168.1.5:8443", Some("http://192.168.1.5:8443")),
                &allowed
            )
            .is_err()
        );
        assert!(
            origin(&request(
                "POST",
                "192.168.1.5:8443",
                Some("https://192.168.1.5:8443")
            ))
            .is_err()
        );
        // Reject unconfigured DNS SANs and localhost even if listed.
        assert!(https_origin(&request("GET", "other.local:8443", None), &allowed).is_err());
        assert!(
            https_origin(
                &request("GET", "localhost:8443", None),
                &["localhost".to_owned()]
            )
            .is_err()
        );
        assert!(https_origin(&request("POST", "bench.local:8443", None), &allowed).is_err());
        assert!(https_authority(&request("POST", "bench.local:8443", None), &allowed).is_ok());
    }
}
