//! Checked outbound HTTPS through `reqwest`, for the clients that are not
//! printer HTTP (GitHub reads, the filament provider).
//!
//! [`checked_client`] returns a builder that:
//! - resolves every connection's host through [`CheckedDns`], so the first
//!   request and each redirect hop connect only to addresses the [`Policy`]
//!   allows;
//! - uses rustls with the aws-lc-rs provider named here, never a process-wide
//!   default that another crate installed, and the platform's roots;
//! - verifies the certificate against the request URL's host, never the
//!   resolved address;
//! - ignores `HTTP_PROXY`, `HTTPS_PROXY` and `ALL_PROXY`, and never retries.
//!
//! reqwest does not call the resolver for an IP-literal host. Callers check a
//! literal host with [`Policy::allows`] before the first request and either
//! restrict redirects to that origin or check the literal host on every hop.

use crate::outbound::{Resolver, permitted};
use anyhow::Result;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use rustls::{ClientConfig, crypto::CryptoProvider, pki_types::CertificateDer};
use rustls_platform_verifier::Verifier;
use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
};

/// The most addresses one DNS answer may carry.
pub const MAX_ADDRESSES: usize = 32;

/// Which resolved addresses a client may connect to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    /// What [`permitted`] allows: LAN and loopback hosts, as a filament
    /// provider on the user's network can be.
    Lan,
    /// [`Policy::Lan`] without loopback, RFC 1918 private or unique-local
    /// addresses: a public service such as GitHub.
    Public,
}

impl Policy {
    pub fn allows(self, ip: IpAddr) -> bool {
        let ip = match ip {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
            v4 => v4,
        };
        permitted(ip)
            && match (self, ip) {
                (Policy::Lan, _) => true,
                (Policy::Public, IpAddr::V4(v4)) => !v4.is_loopback() && !v4.is_private(),
                (Policy::Public, IpAddr::V6(v6)) => {
                    !v6.is_loopback() && v6.segments()[0] & 0xfe00 != 0xfc00
                }
            }
    }
}

/// The DNS step of a checked client: one lookup per connection, refused with
/// `refusal` as the error text when the answer is empty, longer than
/// [`MAX_ADDRESSES`], or holds any address the policy refuses.
pub struct CheckedDns {
    resolver: Arc<dyn Resolver>,
    policy: Policy,
    refusal: &'static str,
}

impl CheckedDns {
    pub fn new(resolver: Arc<dyn Resolver>, policy: Policy, refusal: &'static str) -> Self {
        Self {
            resolver,
            policy,
            refusal,
        }
    }
}

impl Resolve for CheckedDns {
    fn resolve(&self, name: Name) -> Resolving {
        let answer = self.resolver.resolve(name.as_str().into());
        let (policy, refusal) = (self.policy, self.refusal);
        Box::pin(async move {
            let addresses = answer.await?;
            if addresses.is_empty()
                || addresses.len() > MAX_ADDRESSES
                || !addresses.iter().all(|ip| policy.allows(*ip))
            {
                return Err(refusal.into());
            }
            Ok(Box::new(addresses.into_iter().map(|ip| SocketAddr::new(ip, 0))) as Addrs)
        })
    }
}

/// The provider every checked client uses.
pub fn crypto_provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

/// The rustls setup behind [`checked_client`]: aws-lc-rs, TLS 1.2 and 1.3,
/// HTTP/1.1 over ALPN, and the platform verifier with `extra_roots` added.
pub fn tls_config(extra_roots: Vec<CertificateDer<'static>>) -> Result<ClientConfig> {
    tls_config_with_alpn(extra_roots, vec![b"http/1.1".to_vec()])
}

/// The rustls setup for SMTP (implicit TLS or `STARTTLS`): aws-lc-rs, TLS 1.2
/// and 1.3, the platform verifier with `extra_roots` added, and no HTTP ALPN.
pub fn smtp_tls_config(extra_roots: Vec<CertificateDer<'static>>) -> Result<ClientConfig> {
    tls_config_with_alpn(extra_roots, Vec::new())
}

fn tls_config_with_alpn(
    extra_roots: Vec<CertificateDer<'static>>,
    alpn_protocols: Vec<Vec<u8>>,
) -> Result<ClientConfig> {
    let prov = crypto_provider();
    let v: Arc<dyn rustls::client::danger::ServerCertVerifier> = if extra_roots.is_empty() {
        Arc::new(Verifier::new(prov.clone())?)
    } else {
        Arc::new(Verifier::new_with_extra_roots(extra_roots, prov.clone())?)
    };
    let mut cfg = ClientConfig::builder_with_provider(prov)
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(v)
        .with_no_client_auth();
    cfg.alpn_protocols = alpn_protocols;
    Ok(cfg)
}

/// Connects to `host:port` only after checking every literal or resolved IP
/// address against `policy`. Returns `refusal` before opening a socket when
/// the address or DNS answer is empty, exceeds [`MAX_ADDRESSES`], or holds
/// any disallowed address.
pub async fn connect_checked(
    resolver: &dyn Resolver,
    policy: Policy,
    host: &str,
    port: u16,
    refusal: &'static str,
) -> Result<tokio::net::TcpStream> {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let addrs: Vec<SocketAddr> = if let Ok(ip) = bare.parse::<IpAddr>() {
        anyhow::ensure!(policy.allows(ip), "{refusal}");
        vec![SocketAddr::new(ip, port)]
    } else {
        let ips = resolver.resolve(bare.to_owned()).await?;
        let ok = !ips.is_empty() && ips.len() <= MAX_ADDRESSES;
        anyhow::ensure!(ok && ips.iter().all(|p| policy.allows(*p)), "{refusal}");
        ips.into_iter()
            .map(|ip| SocketAddr::new(ip, port))
            .collect()
    };
    crate::outbound::connect_addresses(addrs, tokio::net::TcpStream::connect).await
}

/// A `reqwest` builder with checked DNS, the explicit TLS setup, no proxy and
/// no retries. Callers add their redirect policy and deadlines.
pub fn checked_client(dns: CheckedDns) -> Result<reqwest::ClientBuilder> {
    checked_client_trusting(dns, Vec::new())
}

/// Validates an outbound HTTP(S) URL against scheme, userinfo, and literal IP policy.
pub fn validate_outbound_url(url: &reqwest::Url, policy: Policy) -> Result<()> {
    anyhow::ensure!(
        matches!(url.scheme(), "http" | "https"),
        "Unsupported URL protocol"
    );
    anyhow::ensure!(
        url.username().is_empty() && url.password().is_none(),
        "Credentials in URL denied"
    );
    let host = url
        .host_str()
        .map(|host| host.trim_matches(['[', ']']))
        .filter(|host| !host.is_empty())
        .ok_or_else(|| anyhow::anyhow!("Missing URL host"))?;
    if let Ok(ip) = host.parse::<IpAddr>() {
        anyhow::ensure!(policy.allows(ip), "Prohibited target address");
    }
    Ok(())
}

/// [`checked_client`] that also trusts `extra_roots`, for a local TLS fixture.
pub fn checked_client_trusting(
    dns: CheckedDns,
    extra_roots: Vec<CertificateDer<'static>>,
) -> Result<reqwest::ClientBuilder> {
    Ok(reqwest::Client::builder()
        .no_proxy()
        .retry(reqwest::retry::never())
        .dns_resolver(Arc::new(dns))
        .tls_backend_preconfigured(tls_config(extra_roots)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outbound_url_check_enforces_scheme_credentials_and_ip_policy() {
        let public_ok = reqwest::Url::parse("https://discord.com/api/webhooks/1/tok").unwrap();
        assert!(validate_outbound_url(&public_ok, Policy::Public).is_ok());

        let lan_ok = reqwest::Url::parse("http://192.168.1.25:8123/api/webhook/wh").unwrap();
        assert!(validate_outbound_url(&lan_ok, Policy::Lan).is_ok());
        assert!(validate_outbound_url(&lan_ok, Policy::Public).is_err());

        for bad in [
            "ftp://example.com/hook",
            "https://user:pass@example.com/hook",
            "http://169.254.169.254/latest/meta-data",
            "http://[fd00:ec2::254]/latest/meta-data",
            "http://0.0.0.0:8080/hook",
            "http://224.0.0.1/hook",
        ] {
            let url = reqwest::Url::parse(bad).unwrap();
            assert!(validate_outbound_url(&url, Policy::Lan).is_err(), "{bad}");
            assert!(
                validate_outbound_url(&url, Policy::Public).is_err(),
                "{bad}"
            );
        }
    }
}
