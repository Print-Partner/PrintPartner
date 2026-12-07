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
    server::{ClientHello, NoServerSessionStorage, ResolvesServerCert},
    sign::CertifiedKey,
};
use rustls_platform_verifier::Verifier as PlatformVerifier;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fmt, io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    pin::Pin,
    sync::{Arc, PoisonError, RwLock},
    task::{Context, Poll},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use x509_parser::extensions::GeneralName;
use zeroize::Zeroizing;

pub const DEFAULT_CA_VALIDITY_DAYS: u32 = 3650;
pub const DEFAULT_LEAF_VALIDITY_DAYS: u32 = 90;
pub const MAX_VALIDITY_DAYS: u32 = 36_500;
const CLOCK_SKEW_SECS: i64 = 300;
const DAY_SECS: i64 = 86_400;
// 9999-12-31T23:59:59Z; keeps `date_time_ymd(1970, 1, 1) + Duration` inside `time`'s range.
const MAX_CERT_UNIX: i64 = 253_402_300_799;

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

fn valid_lan_dns_name(lower: &str) -> bool {
    !lower.is_empty()
        && lower.len() <= 253
        && lower != "localhost"
        && !lower.ends_with(".localhost")
        && !lower.contains('*')
        && lower.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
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
        valid_lan_dns_name(&dns)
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
pub struct PrivateKeyPem(Zeroizing<String>);
impl PrivateKeyPem {
    pub fn new(pem: String) -> Self {
        Self(Zeroizing::new(pem))
    }
    pub fn expose(&self) -> &str {
        &self.0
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

fn unix_timestamp(time: SystemTime) -> Result<i64, &'static str> {
    time.duration_since(UNIX_EPOCH)
        .map_err(|_| "system time before UNIX epoch")
        .and_then(|d| i64::try_from(d.as_secs()).map_err(|_| "system time overflow"))
}

fn encode_pem_zeroizing(label: &str, der: &[u8]) -> Zeroizing<String> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut b64 = Zeroizing::new(String::with_capacity(der.len().div_ceil(3) * 4));
    for c in der.chunks(3) {
        let t = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        b64.push(TABLE[((t >> 18) & 0x3f) as usize] as char);
        b64.push(TABLE[((t >> 12) & 0x3f) as usize] as char);
        b64.push(if c.len() > 1 {
            TABLE[((t >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        b64.push(if c.len() > 2 {
            TABLE[(t & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    let mut out = Zeroizing::new(format!("-----BEGIN {label}-----\n"));
    for line in b64.as_bytes().chunks(64) {
        if let Ok(text) = std::str::from_utf8(line) {
            out.push_str(text);
            out.push('\n');
        }
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

fn pack_generated(cert_der: &[u8], key: &KeyPair) -> GeneratedCert {
    let key_der = Zeroizing::new(key.serialize_der());
    let key_pem = encode_pem_zeroizing("PRIVATE KEY", &key_der);
    GeneratedCert {
        cert_pem: (*encode_pem_zeroizing("CERTIFICATE", cert_der)).clone(),
        key_pem: PrivateKeyPem(key_pem),
        fingerprint_sha256: fingerprint_sha256(cert_der),
    }
}

/// Strict PEM splitter: only ASCII whitespace may appear outside allowed `-----BEGIN <LABEL>-----`
/// / `-----END <LABEL>-----` blocks; trailing garbage, surrounding plain text, and truncated or
/// nested blocks are rejected. Slices point directly into `pem` so secrets are never copied.
fn split_strict_pem_blocks<'a>(
    pem: &'a str,
    allowed: &[&str],
    kind: &'static str,
) -> Result<Vec<&'a str>, LanTlsError> {
    let (mut blocks, mut cur) = (Vec::new(), 0usize);
    let trim_ws = |s: &'a str| s.trim_matches(|c: char| c.is_ascii_whitespace());
    while cur < pem.len() {
        let end = pem[cur..].find('\n').map_or(pem.len(), |i| cur + i + 1);
        let trimmed = trim_ws(&pem[cur..end]);
        if trimmed.is_empty() {
            cur = end;
            continue;
        }
        let lbl = trimmed
            .strip_prefix("-----BEGIN ")
            .and_then(|s| s.strip_suffix("-----"))
            .filter(|l| allowed.contains(l))
            .ok_or(LanTlsError::InvalidPem(kind))?;
        let start = pem[cur..end].find("-----BEGIN ").map_or(cur, |o| cur + o);
        cur = end;
        let mut closed = false;
        while cur < pem.len() {
            let next_end = pem[cur..].find('\n').map_or(pem.len(), |i| cur + i + 1);
            let inner = trim_ws(&pem[cur..next_end]);
            if let Some(elbl) = inner
                .strip_prefix("-----END ")
                .and_then(|s| s.strip_suffix("-----"))
            {
                if elbl != lbl {
                    return Err(LanTlsError::InvalidPem(kind));
                }
                let m_end = pem[cur..next_end]
                    .find("-----END ")
                    .map_or(next_end, |o| cur + o + 14 + lbl.len());
                blocks.push(&pem[start..m_end]);
                cur = next_end;
                closed = true;
                break;
            }
            if inner.starts_with("-----BEGIN ") {
                return Err(LanTlsError::InvalidPem(kind));
            }
            cur = next_end;
        }
        if !closed {
            return Err(LanTlsError::InvalidPem(kind));
        }
    }
    if blocks.is_empty() {
        return Err(LanTlsError::InvalidPem(kind));
    }
    Ok(blocks)
}

fn parse_cert_chain_pem(pem: &str) -> Result<Vec<CertificateDer<'static>>, LanTlsError> {
    let blocks = split_strict_pem_blocks(pem, &["CERTIFICATE"], "certificate chain")?;
    let mut certs = Vec::with_capacity(blocks.len());
    for b in blocks {
        let der = CertificateDer::from_pem_slice(b.as_bytes())
            .map_err(|_| LanTlsError::InvalidPem("certificate chain"))?;
        certs.push(der);
    }
    Ok(certs)
}

fn parse_single_cert_pem(
    pem: &str,
    kind: &'static str,
) -> Result<CertificateDer<'static>, LanTlsError> {
    let blocks = split_strict_pem_blocks(pem, &["CERTIFICATE"], kind)?;
    if blocks.len() != 1 {
        return Err(LanTlsError::InvalidPem(kind));
    }
    CertificateDer::from_pem_slice(blocks[0].as_bytes()).map_err(|_| LanTlsError::InvalidPem(kind))
}

fn parse_single_private_key_pem(pem: &str) -> Result<PrivateKeyDer<'static>, LanTlsError> {
    let blocks = split_strict_pem_blocks(
        pem,
        &["PRIVATE KEY", "RSA PRIVATE KEY", "EC PRIVATE KEY"],
        "private key",
    )?;
    if blocks.len() != 1 {
        return Err(LanTlsError::InvalidPem("private key"));
    }
    PrivateKeyDer::from_pem_slice(blocks[0].as_bytes())
        .map_err(|_| LanTlsError::InvalidPem("private key"))
}

fn validity_window(now: SystemTime, days: u32) -> Result<(i64, i64, i64), &'static str> {
    if days == 0 || days > MAX_VALIDITY_DAYS {
        return Err("validity_days must be between 1 and 36500");
    }
    let now_unix = unix_timestamp(now)?;
    let nb = now_unix.saturating_sub(CLOCK_SKEW_SECS);
    let na = now_unix
        .checked_add(i64::from(days) * DAY_SECS)
        .ok_or("validity overflow")?;
    if nb < 0 || na > MAX_CERT_UNIX {
        return Err("certificate validity outside 1970..=9999");
    }
    Ok((now_unix, nb, na))
}

fn build_cert_params(cn: &str, nb: i64, na: i64) -> Result<CertificateParams, LanTlsError> {
    if !(0..=MAX_CERT_UNIX).contains(&nb) || !(0..=MAX_CERT_UNIX).contains(&na) || nb >= na {
        return Err(LanTlsError::LeafGeneration(
            "certificate validity out of range".to_owned(),
        ));
    }
    let base = date_time_ymd(1970, 1, 1);
    let mut params = CertificateParams::new(Vec::<String>::new())
        .map_err(|e| LanTlsError::LeafGeneration(e.to_string()))?;
    params.distinguished_name = rcgen::DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, cn);
    params.not_before = base + Duration::from_secs(nb.cast_unsigned());
    params.not_after = base + Duration::from_secs(na.cast_unsigned());
    Ok(params)
}

fn check_validity(nb: i64, na: i64, now_unix: i64) -> Result<(), LanTlsError> {
    if now_unix < nb {
        Err(LanTlsError::CertificateNotYetValid)
    } else if now_unix >= na {
        Err(LanTlsError::CertificateExpired)
    } else {
        Ok(())
    }
}

fn cert_err(msg: impl Into<String>) -> LanTlsError {
    LanTlsError::InvalidCertificate(msg.into())
}

fn check_ca_cert(
    der: &CertificateDer<'_>,
    now: i64,
    d_err: &str,
    c_err: &str,
) -> Result<(i64, i64), LanTlsError> {
    let (_, ca) = x509_parser::parse_x509_certificate(der).map_err(|_| cert_err(d_err))?;
    if !ca.is_ca() {
        return Err(cert_err(c_err));
    }
    let (nb, na) = (
        ca.validity().not_before.timestamp(),
        ca.validity().not_after.timestamp(),
    );
    check_validity(nb, na, now)?;
    Ok((nb, na))
}

pub fn generate_ca(now: SystemTime, validity_days: u32) -> Result<GeneratedCert, LanTlsError> {
    let (_, nb, na) =
        validity_window(now, validity_days).map_err(|e| LanTlsError::CaGeneration(e.to_owned()))?;
    // `rcgen::KeyPair` retains internal PKCS#8 bytes inside `rcgen 0.14.10`; `pp-net` copies use `Zeroizing`.
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
        .map_err(|e| LanTlsError::CaGeneration(e.to_string()))?;
    let mut params = build_cert_params("Print Partner Local CA", nb, na)
        .map_err(|e| LanTlsError::CaGeneration(e.to_string()))?;
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let cert = params
        .self_signed(&key)
        .map_err(|e| LanTlsError::CaGeneration(e.to_string()))?;
    Ok(pack_generated(cert.der(), &key))
}

pub fn issue_leaf(
    ca_cert_pem: &str,
    ca_key_pem: &str,
    addresses: &[LanAddress],
    now: SystemTime,
    validity_days: u32,
) -> Result<GeneratedCert, LanTlsError> {
    let deduped = dedupe_addresses(addresses)?;
    let (now_unix, req_nb, req_na) = validity_window(now, validity_days)
        .map_err(|e| LanTlsError::LeafGeneration(e.to_owned()))?;
    let ca_cert = parse_single_cert_pem(ca_cert_pem, "CA certificate")?;
    let ca_key_der = parse_single_private_key_pem(ca_key_pem)?;
    let (ca_nb, ca_na) = check_ca_cert(&ca_cert, now_unix, "malformed CA DER", "CA flag missing")?;
    let ca_check = CertifiedKey::from_der(
        vec![ca_cert.clone()],
        ca_key_der.clone_key(),
        &crypto_provider(),
    )
    .map_err(|e| match e {
        rustls::Error::InconsistentKeys(_) => LanTlsError::KeyCertificateMismatch,
        other => LanTlsError::CaGeneration(other.to_string()),
    })?;
    ca_check
        .keys_match()
        .map_err(|_| LanTlsError::KeyCertificateMismatch)?;
    let ca_key = KeyPair::from_der_and_sign_algo(&ca_key_der, &PKCS_ECDSA_P256_SHA256)
        .map_err(|e| LanTlsError::CaGeneration(e.to_string()))?;
    let issuer = Issuer::from_ca_cert_der(&ca_cert, ca_key)
        .map_err(|e| LanTlsError::CaGeneration(e.to_string()))?;

    let (leaf_nb, leaf_na) = (req_nb.max(ca_nb), req_na.min(ca_na));
    if leaf_nb >= leaf_na || now_unix >= leaf_na {
        return Err(LanTlsError::CertificateExpired);
    }
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
        .map_err(|e| LanTlsError::LeafGeneration(e.to_string()))?;
    let mut params = build_cert_params(&deduped[0].canonical_label(), leaf_nb, leaf_na)?;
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
    Ok(pack_generated(leaf.der(), &key))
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

fn parse_x509_dns_san(raw: &str) -> Option<LanAddress> {
    if raw.ends_with('.') || raw.trim_matches(['[', ']']).parse::<IpAddr>().is_ok() {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    valid_lan_dns_name(&lower).then_some(LanAddress::Dns(lower))
}

fn collect_x509_sans(names: &[GeneralName<'_>]) -> Result<BTreeSet<LanAddress>, LanTlsError> {
    let mut present = BTreeSet::new();
    for entry in names {
        match entry {
            GeneralName::DNSName(n) => {
                if let Some(a) = parse_x509_dns_san(n) {
                    present.insert(a);
                }
            }
            GeneralName::IPAddress(b) if b.len() == 4 => {
                if let Ok(a) = <[u8; 4]>::try_from(*b) {
                    let ip = Ipv4Addr::from(a);
                    if !ip.is_unspecified() && !ip.is_multicast() {
                        present.insert(LanAddress::Ip(IpAddr::V4(ip)));
                    }
                }
            }
            GeneralName::IPAddress(b) if b.len() == 16 => {
                if let Ok(a) = <[u8; 16]>::try_from(*b) {
                    let ip = Ipv6Addr::from(a);
                    let bad_map = ip
                        .to_ipv4_mapped()
                        .is_some_and(|v| v.is_unspecified() || v.is_multicast());
                    if !ip.is_unspecified() && !ip.is_multicast() && !bad_map {
                        present.insert(LanAddress::Ip(IpAddr::V6(ip)));
                    }
                }
            }
            GeneralName::IPAddress(_) => {
                return Err(LanTlsError::InvalidCertificate(
                    "malformed IP SAN length".to_owned(),
                ));
            }
            _ => {}
        }
    }
    Ok(present)
}

pub fn validate_material(
    mode: LanTlsMode,
    cert_chain_pem: &str,
    private_key_pem: &str,
    ca_cert_pem: Option<&str>,
    required_addresses: &[LanAddress],
    now: SystemTime,
) -> Result<ValidatedLanTls, LanTlsError> {
    let required = dedupe_addresses(required_addresses)?;
    let chain = parse_cert_chain_pem(cert_chain_pem)?;
    let (leaf_der, key) = (&chain[0], parse_single_private_key_pem(private_key_pem)?);
    let leaf_fingerprint_sha256 = fingerprint_sha256(leaf_der);
    let now_unix = unix_timestamp(now).map_err(cert_err)?;
    let (_, parsed) =
        x509_parser::parse_x509_certificate(leaf_der).map_err(|_| cert_err("malformed DER"))?;
    if parsed.is_ca() {
        return Err(cert_err("leaf certificate must not be a CA"));
    }
    let (not_before_unix, not_after_unix) = (
        parsed.validity().not_before.timestamp(),
        parsed.validity().not_after.timestamp(),
    );
    check_validity(not_before_unix, not_after_unix, now_unix)?;
    for inter in &chain[1..] {
        check_ca_cert(
            inter,
            now_unix,
            "malformed intermediate DER",
            "intermediate missing CA flag",
        )?;
    }

    let san_ext = parsed
        .subject_alternative_name()
        .map_err(|_| cert_err("invalid SAN extension"))?
        .ok_or_else(|| cert_err("missing SAN extension"))?;
    let present_sans = collect_x509_sans(&san_ext.value.general_names)?;
    let missing: Vec<String> = required
        .iter()
        .filter(|a| !present_sans.contains(a))
        .map(LanAddress::canonical_label)
        .collect();
    if !missing.is_empty() {
        return Err(LanTlsError::SanMismatch { missing });
    }

    if mode == LanTlsMode::PerInstallCa && ca_cert_pem.is_none() {
        return Err(cert_err("per-install CA mode requires a CA certificate"));
    }
    let (verifier, ca_fingerprint_sha256): (Arc<dyn ServerCertVerifier>, Option<String>) =
        match ca_cert_pem {
            Some(pem) => {
                let der = parse_single_cert_pem(pem, "CA certificate")?;
                check_ca_cert(&der, now_unix, "malformed CA DER", "CA flag missing")?;
                let mut roots = RootCertStore::empty();
                roots
                    .add(der.clone())
                    .map_err(|e| cert_err(format!("invalid CA root: {e}")))?;
                let builder =
                    WebPkiServerVerifier::builder_with_provider(Arc::new(roots), crypto_provider());
                let v = builder
                    .build()
                    .map_err(|e| cert_err(format!("CA verifier setup failed: {e}")))?;
                (v, Some(fingerprint_sha256(&der)))
            }
            None => {
                let v = PlatformVerifier::new(crypto_provider())
                    .map_err(|e| cert_err(format!("platform verifier failed: {e}")))?;
                (Arc::new(v), None)
            }
        };
    let verify_now =
        UnixTime::since_unix_epoch(Duration::from_secs(now_unix.max(0).cast_unsigned()));
    for addr in &required {
        let sname = match addr {
            LanAddress::Ip(ip) => ServerName::from(*ip),
            LanAddress::Dns(d) => ServerName::try_from(d.clone())
                .map_err(|e| LanTlsError::InvalidSan(e.to_string()))?,
        };
        verifier
            .verify_server_cert(leaf_der, &chain[1..], &sname, &[], verify_now)
            .map_err(|e| cert_err(format!("trust verification failed for {addr}: {e}")))?;
    }

    let certified_key =
        CertifiedKey::from_der(chain, key, &crypto_provider()).map_err(|e| match e {
            rustls::Error::InconsistentKeys(_) => LanTlsError::KeyCertificateMismatch,
            other => cert_err(format!("unsupported key/cert: {other}")),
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
struct FixedCertResolver(Arc<CertifiedKey>);
impl ResolvesServerCert for FixedCertResolver {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(Arc::clone(&self.0))
    }
}

struct LanTlsSnapshot {
    info: LanTlsInfo,
    allowed_dns_names: Arc<[String]>,
    server_config: Arc<ServerConfig>,
}

fn build_snapshot(v: ValidatedLanTls) -> Result<Arc<LanTlsSnapshot>, LanTlsError> {
    let prov = crypto_provider();
    let vers = ServerConfig::builder_with_provider(prov)
        .with_safe_default_protocol_versions()
        .map_err(|e| LanTlsError::TlsConfig(e.to_string()))?;
    let mut cfg = vers
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(FixedCertResolver(v.certified_key)));
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    cfg.session_storage = Arc::new(NoServerSessionStorage {});
    cfg.send_tls13_tickets = 0;
    let (info, dns) = (v.info, v.allowed_dns_names);
    Ok(Arc::new(LanTlsSnapshot {
        info,
        allowed_dns_names: dns,
        server_config: Arc::new(cfg),
    }))
}

/// Hot-swappable TLS acceptor state for the LAN HTTPS listener.
#[derive(Clone)]
pub struct LanTlsHandle {
    state: Arc<RwLock<Arc<LanTlsSnapshot>>>,
}

impl LanTlsHandle {
    pub fn new(validated: ValidatedLanTls) -> Result<Self, LanTlsError> {
        Ok(Self {
            state: Arc::new(RwLock::new(build_snapshot(validated)?)),
        })
    }
    pub fn swap(&self, validated: ValidatedLanTls) -> Result<(), LanTlsError> {
        let snapshot = build_snapshot(validated)?;
        *self.state.write().unwrap_or_else(PoisonError::into_inner) = snapshot;
        Ok(())
    }
    fn snap(&self) -> Arc<LanTlsSnapshot> {
        Arc::clone(&self.state.read().unwrap_or_else(PoisonError::into_inner))
    }
    pub fn same_handle(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.state, &other.state)
    }
    pub fn info(&self) -> LanTlsInfo {
        self.snap().info.clone()
    }
    pub fn allowed_dns_names(&self) -> Arc<[String]> {
        Arc::clone(&self.snap().allowed_dns_names)
    }
    pub fn acceptor(&self) -> LanTlsAcceptor {
        let s = self.snap();
        LanTlsAcceptor {
            acceptor: TlsAcceptor::from(Arc::clone(&s.server_config)),
            allowed_dns_names: Arc::clone(&s.allowed_dns_names),
        }
    }
}

#[derive(Clone)]
pub struct LanTlsAcceptor {
    acceptor: TlsAcceptor,
    allowed_dns_names: Arc<[String]>,
}
impl LanTlsAcceptor {
    pub fn allowed_dns_names(&self) -> Arc<[String]> {
        Arc::clone(&self.allowed_dns_names)
    }
    pub async fn accept(&self, stream: TcpStream) -> io::Result<LanTlsStream> {
        self.acceptor.accept(stream).await.map(LanTlsStream)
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

pub fn explicit_root_client_config(ca_pem: Option<&str>) -> io::Result<Arc<ClientConfig>> {
    let mut roots = RootCertStore::empty();
    if let Some(pem) = ca_pem {
        let cert = parse_single_cert_pem(pem, "CA certificate")
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        roots
            .add(cert)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    }
    let prov = crypto_provider();
    let cfg = ClientConfig::builder_with_provider(prov)
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(cfg))
}

pub async fn connect_tls_with_config(
    stream: TcpStream,
    config: Arc<ClientConfig>,
    server_name: &str,
) -> io::Result<(tokio_rustls::client::TlsStream<TcpStream>, Option<String>)> {
    let sn = ServerName::try_from(server_name.to_owned())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "bad server name"))?;
    let tls = TlsConnector::from(config).connect(sn, stream).await?;
    let fp = tls
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|c| c.first())
        .map(|c| fingerprint_sha256(c));
    Ok((tls, fp))
}

pub async fn connect_tls_explicit_root(
    stream: TcpStream,
    ca_pem: Option<&str>,
    server_name: &str,
) -> io::Result<(tokio_rustls::client::TlsStream<TcpStream>, Option<String>)> {
    let cfg = explicit_root_client_config(ca_pem)?;
    connect_tls_with_config(stream, cfg, server_name).await
}
