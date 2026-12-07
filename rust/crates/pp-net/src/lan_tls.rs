//! Optional LAN HTTPS certificates, validation, and dynamic TLS acceptor (GRE-378).
//! OS trust roots are never modified automatically; per-install CAs expose SHA-256
//! fingerprints and PEM bytes for explicit user trust.

use crate::network::crypto_provider;
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose, PKCS_ECDSA_P256_SHA256, SanType, date_time_ymd,
};
use rustls::{
    ClientConfig, RootCertStore, ServerConfig,
    client::{WebPkiServerVerifier, danger::ServerCertVerifier},
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime, pem::PemObject},
    server::{ClientHello, ResolvesServerCert},
    sign::CertifiedKey,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fmt, io,
    net::IpAddr,
    pin::Pin,
    sync::{Arc, PoisonError, RwLock},
    task::{Context, Poll},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::{TlsAcceptor, TlsConnector};
use x509_parser::extensions::GeneralName;

pub const DEFAULT_CA_VALIDITY_DAYS: u32 = 3650;
pub const DEFAULT_LEAF_VALIDITY_DAYS: u32 = 90;
const CLOCK_SKEW_SECS: u64 = 300;
const DAY_SECS: u64 = 86_400;

/// Typed errors for LAN TLS generation, validation, and setup (never includes private keys).
#[derive(Debug, thiserror::Error)]
pub enum LanTlsError {
    #[error("at least one configured LAN IP or DNS address is required for certificate SANs")]
    NoSanAddresses,
    #[error("invalid LAN SAN address {0:?}")]
    InvalidSan(String),
    #[error("invalid PEM input: {0}")]
    InvalidPem(&'static str),
    #[error("invalid X.509 certificate: {0}")]
    InvalidCertificate(String),
    #[error("private key does not match the leaf certificate public key")]
    KeyCertificateMismatch,
    #[error("certificate is expired")]
    CertificateExpired,
    #[error("certificate is not valid yet")]
    CertificateNotYetValid,
    #[error("certificate SANs do not cover configured addresses: {missing:?}")]
    SanMismatch { missing: Vec<String> },
    #[error("CA generation failed: {0}")]
    CaGeneration(String),
    #[error("leaf certificate generation failed: {0}")]
    LeafGeneration(String),
    #[error("TLS configuration failed: {0}")]
    TlsConfig(String),
}

/// Validated LAN SAN target (canonical IP or normalized non-localhost DNS host).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LanAddress {
    Ip(IpAddr),
    Dns(String),
}

impl LanAddress {
    pub fn parse(raw: &str) -> Result<Self, LanTlsError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.contains('@') || trimmed.chars().any(char::is_whitespace) {
            return Err(LanTlsError::InvalidSan(raw.to_owned()));
        }
        let unbracketed = trimmed
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(trimmed);
        if let Ok(ip) = unbracketed.parse::<IpAddr>() {
            let ip = ip.to_canonical();
            return (!ip.is_unspecified() && !ip.is_multicast())
                .then_some(Self::Ip(ip))
                .ok_or_else(|| LanTlsError::InvalidSan(raw.to_owned()));
        }
        let dns = trimmed
            .strip_suffix('.')
            .unwrap_or(trimmed)
            .to_ascii_lowercase();
        let valid = !dns.is_empty()
            && dns.len() <= 253
            && dns != "localhost"
            && !dns.ends_with(".localhost")
            && !dns.contains('*')
            && dns.split('.').all(|l| {
                !l.is_empty()
                    && l.len() <= 63
                    && !l.starts_with('-')
                    && !l.ends_with('-')
                    && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            });
        valid
            .then_some(Self::Dns(dns))
            .ok_or_else(|| LanTlsError::InvalidSan(raw.to_owned()))
    }

    pub fn canonical_label(&self) -> String {
        match self {
            Self::Ip(ip) => ip.to_string(),
            Self::Dns(dns) => dns.clone(),
        }
    }
}

impl fmt::Display for LanAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical_label())
    }
}

/// Zeroizing private key PEM wrapper with permanently redacted `Debug` output.
#[derive(Clone, PartialEq, Eq)]
pub struct PrivateKeyPem(String);

impl PrivateKeyPem {
    pub fn new(pem: String) -> Self {
        Self(pem)
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl Drop for PrivateKeyPem {
    fn drop(&mut self) {
        let mut bytes = std::mem::take(&mut self.0).into_bytes();
        bytes.fill(0);
        std::hint::black_box(bytes.as_ptr());
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }
}

impl fmt::Debug for PrivateKeyPem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PrivateKeyPem([REDACTED])")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LanTlsMode {
    PerInstallCa,
    BringYourOwn,
}

/// Public, non-secret TLS metadata exposed to the user and `/__runtime`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LanTlsInfo {
    pub mode: LanTlsMode,
    pub ca_fingerprint_sha256: Option<String>,
    pub leaf_fingerprint_sha256: String,
    pub sans: Vec<String>,
    pub not_before_unix: i64,
    pub not_after_unix: i64,
    pub manual_trust_required: bool,
}

#[derive(Clone, Debug)]
pub struct GeneratedCert {
    pub cert_pem: String,
    pub key_pem: PrivateKeyPem,
    pub fingerprint_sha256: String,
}

pub struct ValidatedLanTls {
    certified_key: Arc<CertifiedKey>,
    info: LanTlsInfo,
    allowed_dns_names: Arc<[String]>,
}

impl fmt::Debug for ValidatedLanTls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ValidatedLanTls")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

impl ValidatedLanTls {
    pub fn info(&self) -> &LanTlsInfo {
        &self.info
    }
    pub fn allowed_dns_names(&self) -> &[String] {
        &self.allowed_dns_names
    }
}

/// Uppercase colon-separated SHA-256 fingerprint of DER bytes.
pub fn fingerprint_sha256(der: &[u8]) -> String {
    use fmt::Write as _;
    let digest = Sha256::digest(der);
    let mut out = String::with_capacity(digest.len() * 3 - 1);
    for (idx, byte) in digest.iter().enumerate() {
        if idx > 0 {
            out.push(':');
        }
        let _ = write!(out, "{byte:02X}");
    }
    out
}

fn unix_timestamp(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
        Err(e) => -i64::try_from(e.duration().as_secs()).unwrap_or(i64::MAX),
    }
}

fn encode_pem(label: &str, der: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut b64 = String::with_capacity(der.len().div_ceil(3) * 4);
    for chunk in der.chunks(3) {
        let t = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        b64.push(TABLE[((t >> 18) & 0x3f) as usize] as char);
        b64.push(TABLE[((t >> 12) & 0x3f) as usize] as char);
        b64.push(if chunk.len() > 1 {
            TABLE[((t >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        b64.push(if chunk.len() > 2 {
            TABLE[(t & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    let mut out = format!("-----BEGIN {label}-----\n");
    for line in b64.as_bytes().chunks(64) {
        if let Ok(text) = std::str::from_utf8(line) {
            out.push_str(text);
            out.push('\n');
        }
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

fn cert_params(cn: &str, now: SystemTime, days: u32) -> Result<CertificateParams, rcgen::Error> {
    let now_unix = unix_timestamp(now);
    let offset = |secs: i64| {
        let base = date_time_ymd(1970, 1, 1);
        if secs >= 0 {
            base + Duration::from_secs(secs.cast_unsigned())
        } else {
            base - Duration::from_secs(secs.unsigned_abs())
        }
    };
    let mut params = CertificateParams::new(Vec::<String>::new())?;
    params.distinguished_name = rcgen::DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, cn);
    params.not_before = offset(now_unix.saturating_sub(CLOCK_SKEW_SECS as i64));
    params.not_after = offset(now_unix.saturating_add((u64::from(days.max(1)) * DAY_SECS) as i64));
    Ok(params)
}

pub fn generate_ca(now: SystemTime, validity_days: u32) -> Result<GeneratedCert, LanTlsError> {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
        .map_err(|e| LanTlsError::CaGeneration(e.to_string()))?;
    let mut params = cert_params("Print Partner Local CA", now, validity_days)
        .map_err(|e| LanTlsError::CaGeneration(e.to_string()))?;
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let cert = params
        .self_signed(&key)
        .map_err(|e| LanTlsError::CaGeneration(e.to_string()))?;
    Ok(GeneratedCert {
        cert_pem: encode_pem("CERTIFICATE", cert.der()),
        key_pem: PrivateKeyPem::new(encode_pem("PRIVATE KEY", &key.serialize_der())),
        fingerprint_sha256: fingerprint_sha256(cert.der()),
    })
}

pub fn issue_leaf(
    ca_cert_pem: &str,
    ca_key_pem: &str,
    addresses: &[LanAddress],
    now: SystemTime,
    validity_days: u32,
) -> Result<GeneratedCert, LanTlsError> {
    let deduped = dedupe_addresses(addresses)?;
    let ca_cert = CertificateDer::from_pem_slice(ca_cert_pem.as_bytes())
        .map_err(|_| LanTlsError::InvalidPem("CA certificate"))?;
    let ca_key_der = PrivateKeyDer::from_pem_slice(ca_key_pem.as_bytes())
        .map_err(|_| LanTlsError::InvalidPem("CA private key"))?;
    let ca_key = KeyPair::from_der_and_sign_algo(&ca_key_der, &PKCS_ECDSA_P256_SHA256)
        .map_err(|e| LanTlsError::CaGeneration(e.to_string()))?;
    let issuer = Issuer::from_ca_cert_der(&ca_cert, ca_key)
        .map_err(|e| LanTlsError::CaGeneration(e.to_string()))?;
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
        .map_err(|e| LanTlsError::LeafGeneration(e.to_string()))?;
    let mut params = cert_params(&deduped[0].canonical_label(), now, validity_days)
        .map_err(|e| LanTlsError::LeafGeneration(e.to_string()))?;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    params.subject_alt_names = deduped
        .iter()
        .map(|a| match a {
            LanAddress::Ip(ip) => Ok(SanType::IpAddress(*ip)),
            LanAddress::Dns(dns) => dns
                .as_str()
                .try_into()
                .map(SanType::DnsName)
                .map_err(|e: rcgen::Error| LanTlsError::InvalidSan(e.to_string())),
        })
        .collect::<Result<Vec<_>, _>>()?;
    let leaf = params
        .signed_by(&key, &issuer)
        .map_err(|e| LanTlsError::LeafGeneration(e.to_string()))?;
    Ok(GeneratedCert {
        cert_pem: encode_pem("CERTIFICATE", leaf.der()),
        key_pem: PrivateKeyPem::new(encode_pem("PRIVATE KEY", &key.serialize_der())),
        fingerprint_sha256: fingerprint_sha256(leaf.der()),
    })
}

fn dedupe_addresses(addresses: &[LanAddress]) -> Result<Vec<LanAddress>, LanTlsError> {
    if addresses.is_empty() {
        return Err(LanTlsError::NoSanAddresses);
    }
    Ok(addresses
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect())
}

fn check_validity(not_before: i64, not_after: i64, now_unix: i64) -> Result<(), LanTlsError> {
    if now_unix < not_before {
        Err(LanTlsError::CertificateNotYetValid)
    } else if now_unix >= not_after {
        Err(LanTlsError::CertificateExpired)
    } else {
        Ok(())
    }
}

/// Validate chain, key match, validity window at `now`, SANs, and optional CA certificate.
pub fn validate_material(
    mode: LanTlsMode,
    cert_chain_pem: &str,
    private_key_pem: &str,
    ca_cert_pem: Option<&str>,
    required_addresses: &[LanAddress],
    now: SystemTime,
) -> Result<ValidatedLanTls, LanTlsError> {
    let required = dedupe_addresses(required_addresses)?;
    let chain = CertificateDer::pem_slice_iter(cert_chain_pem.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| LanTlsError::InvalidPem("certificate chain"))?;
    let leaf_der = chain
        .first()
        .ok_or(LanTlsError::InvalidPem("empty certificate chain"))?;
    let leaf_fingerprint_sha256 = fingerprint_sha256(leaf_der);
    let key = PrivateKeyDer::from_pem_slice(private_key_pem.as_bytes())
        .map_err(|_| LanTlsError::InvalidPem("private key"))?;
    let (_, parsed) = x509_parser::parse_x509_certificate(leaf_der)
        .map_err(|_| LanTlsError::InvalidCertificate("malformed DER".to_owned()))?;
    let now_unix = unix_timestamp(now);
    let (not_before_unix, not_after_unix) = (
        parsed.validity().not_before.timestamp(),
        parsed.validity().not_after.timestamp(),
    );
    check_validity(not_before_unix, not_after_unix, now_unix)?;

    let san_ext = parsed
        .subject_alternative_name()
        .map_err(|_| LanTlsError::InvalidCertificate("invalid SAN extension".to_owned()))?
        .ok_or_else(|| LanTlsError::InvalidCertificate("missing SAN extension".to_owned()))?;
    let mut present_sans = BTreeSet::new();
    for entry in &san_ext.value.general_names {
        let addr = match entry {
            GeneralName::DNSName(name) => LanAddress::parse(name).ok(),
            GeneralName::IPAddress(b) if b.len() == 4 => <[u8; 4]>::try_from(*b)
                .ok()
                .map(IpAddr::from)
                .and_then(|ip| LanAddress::parse(&ip.to_canonical().to_string()).ok()),
            GeneralName::IPAddress(b) if b.len() == 16 => <[u8; 16]>::try_from(*b)
                .ok()
                .map(IpAddr::from)
                .and_then(|ip| LanAddress::parse(&ip.to_canonical().to_string()).ok()),
            _ => None,
        };
        if let Some(a) = addr {
            present_sans.insert(a);
        }
    }
    let missing: Vec<String> = required
        .iter()
        .filter(|a| !present_sans.contains(a))
        .map(LanAddress::canonical_label)
        .collect();
    if !missing.is_empty() {
        return Err(LanTlsError::SanMismatch { missing });
    }

    let ca_fingerprint_sha256 = ca_cert_pem
        .map(|pem| {
            let der = CertificateDer::from_pem_slice(pem.as_bytes())
                .map_err(|_| LanTlsError::InvalidPem("CA certificate"))?;
            let (_, ca) = x509_parser::parse_x509_certificate(&der)
                .map_err(|_| LanTlsError::InvalidCertificate("malformed CA DER".to_owned()))?;
            check_validity(
                ca.validity().not_before.timestamp(),
                ca.validity().not_after.timestamp(),
                now_unix,
            )?;
            if !ca.is_ca() {
                return Err(LanTlsError::InvalidCertificate(
                    "CA flag missing".to_owned(),
                ));
            }
            let mut roots = RootCertStore::empty();
            roots
                .add(der.clone())
                .map_err(|e| LanTlsError::InvalidCertificate(format!("invalid CA root: {e}")))?;
            let verifier =
                WebPkiServerVerifier::builder_with_provider(Arc::new(roots), crypto_provider())
                    .build()
                    .map_err(|e| {
                        LanTlsError::InvalidCertificate(format!("CA verifier setup failed: {e}"))
                    })?;
            let server_name = match &required[0] {
                LanAddress::Ip(ip) => ServerName::from(*ip),
                LanAddress::Dns(dns) => ServerName::try_from(dns.clone())
                    .map_err(|e| LanTlsError::InvalidSan(e.to_string()))?,
            };
            let verify_now =
                UnixTime::since_unix_epoch(now.duration_since(UNIX_EPOCH).unwrap_or_default());
            verifier
                .verify_server_cert(leaf_der, &chain[1..], &server_name, &[], verify_now)
                .map_err(|e| {
                    LanTlsError::InvalidCertificate(format!("CA chain verification failed: {e}"))
                })?;
            Ok::<_, LanTlsError>(fingerprint_sha256(&der))
        })
        .transpose()?;

    let certified_key =
        CertifiedKey::from_der(chain, key, &crypto_provider()).map_err(|e| match e {
            rustls::Error::InconsistentKeys(_) => LanTlsError::KeyCertificateMismatch,
            other => LanTlsError::InvalidCertificate(format!("unsupported key/cert: {other}")),
        })?;
    certified_key
        .keys_match()
        .map_err(|_| LanTlsError::KeyCertificateMismatch)?;

    let allowed_dns_names = required
        .iter()
        .filter_map(|a| match a {
            LanAddress::Dns(d) => Some(d.clone()),
            LanAddress::Ip(_) => None,
        })
        .collect::<Vec<_>>()
        .into();
    Ok(ValidatedLanTls {
        certified_key: Arc::new(certified_key),
        info: LanTlsInfo {
            mode,
            ca_fingerprint_sha256,
            leaf_fingerprint_sha256,
            sans: present_sans
                .iter()
                .map(LanAddress::canonical_label)
                .collect(),
            not_before_unix,
            not_after_unix,
            manual_trust_required: mode == LanTlsMode::PerInstallCa,
        },
        allowed_dns_names,
    })
}

#[derive(Debug)]
struct DynamicCertResolver(RwLock<Arc<CertifiedKey>>);
impl ResolvesServerCert for DynamicCertResolver {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(Arc::clone(
            &self.0.read().unwrap_or_else(PoisonError::into_inner),
        ))
    }
}

/// Hot-swappable TLS acceptor state for the LAN HTTPS listener.
#[derive(Clone)]
pub struct LanTlsHandle {
    resolver: Arc<DynamicCertResolver>,
    info: Arc<RwLock<LanTlsInfo>>,
    allowed_dns: Arc<RwLock<Arc<[String]>>>,
    server_config: Arc<ServerConfig>,
}

impl LanTlsHandle {
    pub fn new(validated: ValidatedLanTls) -> Result<Self, LanTlsError> {
        let resolver = Arc::new(DynamicCertResolver(RwLock::new(validated.certified_key)));
        let mut config = ServerConfig::builder_with_provider(crypto_provider())
            .with_safe_default_protocol_versions()
            .map_err(|e| LanTlsError::TlsConfig(e.to_string()))?
            .with_no_client_auth()
            .with_cert_resolver(Arc::clone(&resolver) as Arc<dyn ResolvesServerCert>);
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Self {
            resolver,
            info: Arc::new(RwLock::new(validated.info)),
            allowed_dns: Arc::new(RwLock::new(validated.allowed_dns_names)),
            server_config: Arc::new(config),
        })
    }

    pub fn swap(&self, validated: ValidatedLanTls) {
        *self
            .resolver
            .0
            .write()
            .unwrap_or_else(PoisonError::into_inner) = validated.certified_key;
        *self.info.write().unwrap_or_else(PoisonError::into_inner) = validated.info;
        *self
            .allowed_dns
            .write()
            .unwrap_or_else(PoisonError::into_inner) = validated.allowed_dns_names;
    }

    pub fn same_handle(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.server_config, &other.server_config)
    }
    pub fn info(&self) -> LanTlsInfo {
        self.info
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
    pub fn allowed_dns_names(&self) -> Arc<[String]> {
        Arc::clone(
            &self
                .allowed_dns
                .read()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }
    pub fn acceptor(&self) -> LanTlsAcceptor {
        LanTlsAcceptor(TlsAcceptor::from(Arc::clone(&self.server_config)))
    }
}

#[derive(Clone)]
pub struct LanTlsAcceptor(TlsAcceptor);
impl LanTlsAcceptor {
    pub async fn accept(&self, stream: TcpStream) -> io::Result<LanTlsStream> {
        self.0.accept(stream).await.map(LanTlsStream)
    }
}

pub struct LanTlsStream(tokio_rustls::server::TlsStream<TcpStream>);
impl AsyncRead for LanTlsStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}
impl AsyncWrite for LanTlsStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

/// Connect an explicit-root TLS client stream (`ca_cert_pem = None` trusts nothing) and return its peer leaf SHA-256 fingerprint.
pub async fn connect_tls_explicit_root(
    stream: TcpStream,
    ca_cert_pem: Option<&str>,
    server_name: &str,
) -> io::Result<(tokio_rustls::client::TlsStream<TcpStream>, Option<String>)> {
    let mut roots = RootCertStore::empty();
    if let Some(pem) = ca_cert_pem {
        let cert = CertificateDer::from_pem_slice(pem.as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "bad CA PEM"))?;
        roots
            .add(cert)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    }
    let config = ClientConfig::builder_with_provider(crypto_provider())
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let name = ServerName::try_from(server_name.to_owned())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "bad server name"))?;
    let tls = TlsConnector::from(Arc::new(config))
        .connect(name, stream)
        .await?;
    let fp = tls
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|c| c.first())
        .map(|c| fingerprint_sha256(c));
    Ok((tls, fp))
}
