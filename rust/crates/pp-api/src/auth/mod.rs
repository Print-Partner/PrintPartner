#[cfg(feature = "codegen")]
pub(crate) mod contract;
mod http;
mod mail;
mod pairing;
mod provider;
mod wire;
pub use http::{AuthBackend, AuthHttpConfig, CookieTransport, auth_router};
pub use mail::{Delivery, ResetMailer, SmtpConfig, SmtpConnector, SmtpSecurity, SmtpTlsConfig};
#[cfg(feature = "codegen")]
pub(crate) use pairing::{DeviceList, DeviceRevoked, PairedDevice, PairingCode, RedeemPairingCode};
pub use provider::{OAuthCredentials, ProviderClient};
#[cfg(feature = "codegen")]
pub(crate) use wire::{
    AuthStatus, CurrentUser, Health, RedeemPasswordReset, RegisterRequest, RequestPasswordReset,
    ResetRequested, SignInRequest, SignedIn, SignedOut,
};
#[cfg(all(test, feature = "desktop_rebuild"))]
pub(crate) use {provider::network, wire::Failure};

#[doc(hidden)]
pub fn loopback_tls_config_for_tests(
    extra_roots: Vec<tokio_rustls::rustls::pki_types::CertificateDer<'static>>,
) -> anyhow::Result<SmtpTlsConfig> {
    use tokio_rustls::rustls::{ClientConfig, RootCertStore, crypto::aws_lc_rs};
    let mut roots = RootCertStore::empty();
    for cert in extra_roots {
        roots.add(cert)?;
    }
    let prov = std::sync::Arc::new(aws_lc_rs::default_provider());
    Ok(ClientConfig::builder_with_provider(prov)
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth())
}

#[doc(hidden)]
pub fn loopback_http_client_for_tests(
    extra_roots: Vec<tokio_rustls::rustls::pki_types::CertificateDer<'static>>,
    dns: Option<std::sync::Arc<dyn reqwest::dns::Resolve>>,
) -> anyhow::Result<reqwest::Client> {
    let b = reqwest::Client::builder()
        .tls_backend_preconfigured(loopback_tls_config_for_tests(extra_roots)?)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .no_proxy()
        .timeout(std::time::Duration::from_secs(15))
        .connect_timeout(std::time::Duration::from_secs(5));
    let b = dns.into_iter().fold(b, |b, d| b.dns_resolver(d));
    Ok(b.build()?)
}

#[doc(hidden)]
pub struct LoopbackSmtpConnector(pub std::sync::Arc<SmtpTlsConfig>);

impl LoopbackSmtpConnector {
    pub fn empty_roots() -> anyhow::Result<Self> {
        let cfg = loopback_tls_config_for_tests(Vec::new())?;
        Ok(Self(std::sync::Arc::new(cfg)))
    }
}

impl SmtpConnector for LoopbackSmtpConnector {
    fn connect<'a>(&'a self, host: &'a str, port: u16) -> mail::ConnectFuture<'a> {
        Box::pin(async move { Ok(tokio::net::TcpStream::connect((host, port)).await?) })
    }
    fn tls_config(&self) -> std::sync::Arc<SmtpTlsConfig> {
        std::sync::Arc::clone(&self.0)
    }
}

#[cfg(test)]
pub(super) fn loopback_acceptor() -> (tokio_rustls::TlsAcceptor, Vec<u8>) {
    use tokio_rustls::rustls::{ServerConfig, crypto::aws_lc_rs, pki_types::PrivateKeyDer};
    let cert = include_bytes!("../../tests/fixtures/loopback-cert.der").to_vec();
    let key = include_bytes!("../../tests/fixtures/loopback-key.der").to_vec();
    let prov = std::sync::Arc::new(aws_lc_rs::default_provider());
    let b = ServerConfig::builder_with_provider(prov);
    let b = b.with_safe_default_protocol_versions().unwrap();
    let b = b.with_no_client_auth();
    let cfg = b.with_single_cert(vec![cert.clone().into()], PrivateKeyDer::Pkcs8(key.into()));
    let acc = tokio_rustls::TlsAcceptor::from(std::sync::Arc::new(cfg.unwrap()));
    (acc, cert)
}

#[cfg(test)]
pub(super) async fn run_crippled_tls_child(test: &str, env: &str) {
    let mut cmd = tokio::process::Command::new(std::env::current_exe().unwrap());
    let st = cmd.args(["--exact", test]).env(env, "1").status().await;
    assert!(st.unwrap().success());
}

#[cfg(test)]
pub(super) fn install_crippled_tls() {
    let mut p = tokio_rustls::rustls::crypto::aws_lc_rs::default_provider();
    p.cipher_suites.clear();
    let _ = p.install_default();
}

/// The provider and mail suites run on the pooled client by default and on
/// the rebuild client with `desktop_rebuild`, so each CI configuration covers one.
#[cfg(test)]
fn test_backend(
    owner: &pp_storage::WriterOwner,
    policy: pp_storage::auth::AuthPolicy,
) -> AuthBackend {
    #[cfg(feature = "desktop_rebuild")]
    let client = owner.rebuild_auth_with_policy(policy, Default::default());
    #[cfg(not(feature = "desktop_rebuild"))]
    let client = owner.auth_with_policy(policy);
    client.unwrap().into()
}
