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
    crypto::aws_lc_rs::sign::any_supported_type,
    pki_types::{
        CertificateDer, DnsName, PrivateKeyDer, PrivatePkcs1KeyDer, PrivatePkcs8KeyDer,
        PrivateSec1KeyDer, ServerName, UnixTime,
    },
    server::{ClientHello, NoServerSessionStorage, ResolvesServerCert},
    sign::CertifiedKey,
};
use rustls_platform_verifier::Verifier as PlatformVerifier;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fmt, io,
    net::{IpAddr, Ipv6Addr},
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
use x509_parser::{certificate::X509Certificate, extensions::GeneralName};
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

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum LanAddressInner {
    Ip(IpAddr),
    Dns(String),
}

/// Validated LAN SAN target (canonical IP or normalized non-localhost DNS host).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LanAddress(LanAddressInner);

fn valid_lan_dns_name(lower: &str) -> bool {
    let last_is_num = lower.rsplit('.').next().is_some_and(|last| {
        last.bytes().all(|b| b.is_ascii_digit())
            || last
                .strip_prefix("0x")
                .is_some_and(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))
    });
    !lower.is_empty()
        && lower.len() <= 253
        && lower != "localhost"
        && !lower.ends_with(".localhost")
        && !lower.contains('*')
        && !last_is_num
        && lower.parse::<IpAddr>().is_err()
        && DnsName::try_from(lower).is_ok()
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
        let inner = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']'));
        if let Ok(ip) = inner.unwrap_or(trimmed).parse::<IpAddr>() {
            let check = ip.to_canonical();
            return ((inner.is_none() || ip.is_ipv6())
                && !check.is_unspecified()
                && !check.is_multicast())
            .then_some(Self(LanAddressInner::Ip(ip)))
            .ok_or_else(|| LanTlsError::InvalidSan(raw.to_owned()));
        }
        let dns = trimmed
            .strip_suffix('.')
            .unwrap_or(trimmed)
            .to_ascii_lowercase();
        valid_lan_dns_name(&dns)
            .then_some(Self(LanAddressInner::Dns(dns)))
            .ok_or_else(|| LanTlsError::InvalidSan(raw.to_owned()))
    }

    pub fn as_ip(&self) -> Option<IpAddr> {
        match &self.0 {
            LanAddressInner::Ip(ip) => Some(*ip),
            LanAddressInner::Dns(_) => None,
        }
    }

    pub fn as_dns(&self) -> Option<&str> {
        match &self.0 {
            LanAddressInner::Ip(_) => None,
            LanAddressInner::Dns(dns) => Some(dns),
        }
    }

    pub fn canonical_label(&self) -> String {
        match &self.0 {
            LanAddressInner::Ip(ip) => ip.to_string(),
            LanAddressInner::Dns(dns) => dns.clone(),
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
    Sha256::digest(der)
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

fn unix_timestamp(time: SystemTime) -> Result<i64, &'static str> {
    time.duration_since(UNIX_EPOCH)
        .map_err(|_| "system time before UNIX epoch")
        .and_then(|d| i64::try_from(d.as_secs()).map_err(|_| "system time overflow"))
}

fn encode_pem_zeroizing(label: &str, der: &[u8]) -> Zeroizing<String> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let b64_len = der.len().div_ceil(3) * 4;
    let cap = 32 + 2 * label.len() + b64_len + b64_len.div_ceil(64);
    let mut out = Zeroizing::new(String::with_capacity(cap));
    let _ = fmt::Write::write_fmt(&mut *out, format_args!("-----BEGIN {label}-----\n"));
    for (i, c) in der.chunks(3).enumerate() {
        if i > 0 && i.is_multiple_of(16) {
            out.push('\n');
        }
        let t = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for (sh, ok) in [(18, true), (12, true), (6, c.len() > 1), (0, c.len() > 2)] {
            let b = if ok {
                TABLE[(t >> sh) as usize & 63]
            } else {
                b'='
            };
            out.push(char::from(b));
        }
    }
    if b64_len > 0 {
        out.push('\n');
    }
    let _ = fmt::Write::write_fmt(&mut *out, format_args!("-----END {label}-----\n"));
    out
}

fn pack_generated(cert_der: &[u8], key: &KeyPair) -> GeneratedCert {
    let key_der = Zeroizing::new(key.serialize_der());
    GeneratedCert {
        cert_pem: (*encode_pem_zeroizing("CERTIFICATE", cert_der)).clone(),
        key_pem: PrivateKeyPem(encode_pem_zeroizing("PRIVATE KEY", &key_der)),
        fingerprint_sha256: fingerprint_sha256(cert_der),
    }
}

fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn decode_base64_zeroizing(
    lines: &[&str],
    kind: &'static str,
) -> Result<Zeroizing<Vec<u8>>, LanTlsError> {
    let err = || LanTlsError::InvalidPem(kind);
    let total: usize = lines.iter().map(|l| l.len()).sum();
    if total == 0 || !total.is_multiple_of(4) {
        return Err(err());
    }
    let mut out = Zeroizing::new(Vec::with_capacity((total / 4) * 3));
    let mut iter = lines.iter().flat_map(|l| l.as_bytes().iter().copied());
    let mut q = Zeroizing::new([0u8; 4]);
    let v = |b| b64_val(b).ok_or_else(err);
    for idx in 0..total / 4 {
        for slot in &mut *q {
            *slot = iter.next().ok_or_else(err)?;
        }
        let last = idx + 1 == total / 4;
        let (v0, v1) = (v(q[0])?, v(q[1])?);
        out.push((v0 << 2) | (v1 >> 4));
        match (q[2], q[3]) {
            (b'=', b'=') if last && (v1 & 0x0f) == 0 => {}
            (c2, b'=') if last && c2 != b'=' => {
                let v2 = v(c2)?;
                if (v2 & 0x03) != 0 {
                    return Err(err());
                }
                out.push((v1 << 4) | (v2 >> 2));
            }
            (c2, c3) if c2 != b'=' && c3 != b'=' => {
                let (v2, v3) = (v(c2)?, v(c3)?);
                out.extend([(v1 << 4) | (v2 >> 2), (v2 << 6) | v3]);
            }
            _ => return Err(err()),
        }
    }
    Ok(out)
}

type PemBlock<'a> = (&'a str, Zeroizing<Vec<u8>>);

/// Strict PEM parser/decoder: rejects bare `\r`, non-space/tab whitespace, trailing garbage,
/// and multiple/nested blocks, decoding base64 directly into `Zeroizing<Vec<u8>>`.
fn decode_strict_pem_blocks<'a>(
    pem: &'a str,
    allowed: &[&str],
    kind: &'static str,
) -> Result<Vec<PemBlock<'a>>, LanTlsError> {
    let err = || LanTlsError::InvalidPem(kind);
    let b = pem.as_bytes();
    if b.windows(2).any(|w| w[0] == b'\r' && w[1] != b'\n') || pem.ends_with('\r') {
        return Err(err());
    }
    let (mut blocks, mut active, mut body) = (Vec::new(), None, Vec::new());
    for raw in pem.split('\n') {
        let line = raw
            .strip_suffix('\r')
            .unwrap_or(raw)
            .trim_matches([' ', '\t']);
        if let Some(lbl) = active {
            let end = line
                .strip_prefix("-----END ")
                .and_then(|s| s.strip_suffix("-----"));
            if end == Some(lbl) {
                blocks.push((lbl, decode_base64_zeroizing(&body, kind)?));
                body.clear();
                active = None;
            } else if line.is_empty() || line.starts_with("-----") {
                return Err(err());
            } else {
                body.push(line);
            }
        } else if !line.is_empty() {
            let lbl = line
                .strip_prefix("-----BEGIN ")
                .and_then(|s| s.strip_suffix("-----"));
            active = Some(lbl.filter(|l| allowed.contains(l)).ok_or_else(err)?);
        }
    }
    if active.is_some() || blocks.is_empty() {
        return Err(err());
    }
    Ok(blocks)
}

enum ZeroizingKeyDer {
    Pkcs8(Zeroizing<Vec<u8>>),
    Pkcs1(Zeroizing<Vec<u8>>),
    Sec1(Zeroizing<Vec<u8>>),
}

impl ZeroizingKeyDer {
    fn as_der(&self) -> PrivateKeyDer<'_> {
        match self {
            Self::Pkcs8(v) => PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(v.as_slice())),
            Self::Pkcs1(v) => PrivateKeyDer::Pkcs1(PrivatePkcs1KeyDer::from(v.as_slice())),
            Self::Sec1(v) => PrivateKeyDer::Sec1(PrivateSec1KeyDer::from(v.as_slice())),
        }
    }
}

fn load_matched_certified_key(
    chain: Vec<CertificateDer<'static>>,
    key_der: &ZeroizingKeyDer,
    load_err: impl FnOnce(String) -> LanTlsError,
) -> Result<CertifiedKey, LanTlsError> {
    let signer = any_supported_type(&key_der.as_der()).map_err(|e| match e {
        rustls::Error::InconsistentKeys(_) => LanTlsError::KeyCertificateMismatch,
        other => load_err(other.to_string()),
    })?;
    let ck = CertifiedKey::new(chain, signer);
    ck.keys_match()
        .map_err(|_| LanTlsError::KeyCertificateMismatch)?;
    Ok(ck)
}

fn decode_certs(
    pem: &str,
    kind: &'static str,
) -> Result<Vec<CertificateDer<'static>>, LanTlsError> {
    Ok(decode_strict_pem_blocks(pem, &["CERTIFICATE"], kind)?
        .into_iter()
        .map(|(_, mut d)| CertificateDer::from(std::mem::take(&mut *d)))
        .collect())
}

fn parse_single_cert_pem(
    pem: &str,
    kind: &'static str,
) -> Result<CertificateDer<'static>, LanTlsError> {
    let mut cs = decode_certs(pem, kind)?;
    (cs.len() == 1)
        .then(|| cs.swap_remove(0))
        .ok_or(LanTlsError::InvalidPem(kind))
}

fn parse_single_private_key_pem(pem: &str) -> Result<ZeroizingKeyDer, LanTlsError> {
    let kinds = ["PRIVATE KEY", "RSA PRIVATE KEY", "EC PRIVATE KEY"];
    let mut blocks = decode_strict_pem_blocks(pem, &kinds, "private key")?;
    let err = || LanTlsError::InvalidPem("private key");
    match (blocks.len() == 1).then(|| blocks.swap_remove(0)) {
        Some(("PRIVATE KEY", der)) => Ok(ZeroizingKeyDer::Pkcs8(der)),
        Some(("RSA PRIVATE KEY", der)) => Ok(ZeroizingKeyDer::Pkcs1(der)),
        Some(("EC PRIVATE KEY", der)) => Ok(ZeroizingKeyDer::Sec1(der)),
        _ => Err(err()),
    }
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
        return Err(leaf_err("certificate validity out of range"));
    }
    let base = date_time_ymd(1970, 1, 1);
    let mut params = CertificateParams::new(Vec::<String>::new()).map_err(leaf_err)?;
    params.distinguished_name = rcgen::DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, cn);
    params.not_before = base + Duration::from_secs(nb.cast_unsigned());
    params.not_after = base + Duration::from_secs(na.cast_unsigned());
    Ok(params)
}

fn check_validity(nb: i64, na: i64, now: i64) -> Result<(), LanTlsError> {
    if now < nb {
        return Err(LanTlsError::CertificateNotYetValid);
    }
    (now < na)
        .then_some(())
        .ok_or(LanTlsError::CertificateExpired)
}

fn cert_err(msg: impl Into<String>) -> LanTlsError {
    LanTlsError::InvalidCertificate(msg.into())
}
fn ce<E: fmt::Display>(ctx: &'static str) -> impl FnOnce(E) -> LanTlsError {
    move |e| cert_err(format!("{ctx}: {e}"))
}
fn ca_err(e: impl fmt::Display) -> LanTlsError {
    LanTlsError::CaGeneration(e.to_string())
}
fn leaf_err(e: impl fmt::Display) -> LanTlsError {
    LanTlsError::LeafGeneration(e.to_string())
}

fn check_ku(c: &X509Certificate<'_>, ca: bool) -> Result<(), LanTlsError> {
    let (ok, err) = match c.key_usage() {
        Ok(Some(e)) if ca => (e.value.key_cert_sign(), "CA keyUsage forbids keyCertSign"),
        Ok(Some(e)) => (
            e.value.digital_signature(),
            "leaf keyUsage forbids digitalSignature",
        ),
        Ok(None) => return Ok(()),
        Err(_) => return Err(cert_err("invalid keyUsage extension")),
    };
    ok.then_some(()).ok_or_else(|| cert_err(err))
}

fn check_ca_cert(der: &CertificateDer<'_>, now: i64, sub: bool) -> Result<(i64, i64), LanTlsError> {
    let (d_err, c_err) = if sub {
        ("malformed intermediate DER", "intermediate missing CA flag")
    } else {
        ("malformed CA DER", "CA flag missing")
    };
    let (_, ca) = x509_parser::parse_x509_certificate(der).map_err(|_| cert_err(d_err))?;
    if !ca.is_ca() {
        return Err(cert_err(c_err));
    }
    check_ku(&ca, true)?;
    let v = ca.validity();
    let (nb, na) = (v.not_before.timestamp(), v.not_after.timestamp());
    check_validity(nb, na, now)?;
    Ok((nb, na))
}

pub fn generate_ca(now: SystemTime, validity_days: u32) -> Result<GeneratedCert, LanTlsError> {
    let (_, nb, na) = validity_window(now, validity_days).map_err(ca_err)?;
    // `rcgen::KeyPair` retains internal PKCS#8 bytes inside `rcgen 0.14.10`; `pp-net` copies use `Zeroizing`.
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(ca_err)?;
    let mut params = build_cert_params("Print Partner Local CA", nb, na).map_err(ca_err)?;
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let cert = params.self_signed(&key).map_err(ca_err)?;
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
    let (now_unix, req_nb, req_na) = validity_window(now, validity_days).map_err(leaf_err)?;
    let ca_cert = parse_single_cert_pem(ca_cert_pem, "CA certificate")?;
    let ca_key_der = parse_single_private_key_pem(ca_key_pem)?;
    let (ca_nb, ca_na) = check_ca_cert(&ca_cert, now_unix, false)?;
    load_matched_certified_key(vec![ca_cert.clone()], &ca_key_der, ca_err)?;
    let alg = &PKCS_ECDSA_P256_SHA256;
    let ca_key = KeyPair::from_der_and_sign_algo(&ca_key_der.as_der(), alg).map_err(ca_err)?;
    let issuer = Issuer::from_ca_cert_der(&ca_cert, ca_key).map_err(ca_err)?;

    let (leaf_nb, leaf_na) = (req_nb.max(ca_nb), req_na.min(ca_na));
    if leaf_nb >= leaf_na || now_unix >= leaf_na {
        return Err(LanTlsError::CertificateExpired);
    }
    let key = KeyPair::generate_for(alg).map_err(leaf_err)?;
    let mut params = build_cert_params(&deduped[0].canonical_label(), leaf_nb, leaf_na)?;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let to_san = |a: &LanAddress| match &a.0 {
        LanAddressInner::Ip(ip) => Ok(SanType::IpAddress(*ip)),
        LanAddressInner::Dns(d) => d
            .as_str()
            .try_into()
            .map(SanType::DnsName)
            .map_err(|e: rcgen::Error| LanTlsError::InvalidSan(e.to_string())),
    };
    params.subject_alt_names = deduped.iter().map(to_san).collect::<Result<_, _>>()?;
    let leaf = params.signed_by(&key, &issuer).map_err(leaf_err)?;
    Ok(pack_generated(leaf.der(), &key))
}

fn dedupe_addresses(addrs: &[LanAddress]) -> Result<Vec<LanAddress>, LanTlsError> {
    if addrs.is_empty() {
        return Err(LanTlsError::NoSanAddresses);
    }
    Ok(addrs
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect())
}

fn parse_x509_dns_san(raw: &str) -> Option<LanAddress> {
    if raw.ends_with('.') {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    valid_lan_dns_name(&lower).then_some(LanAddress(LanAddressInner::Dns(lower)))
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
            GeneralName::IPAddress(b) => {
                let ip = <[u8; 4]>::try_from(*b)
                    .map(IpAddr::from)
                    .or_else(|_| <[u8; 16]>::try_from(*b).map(IpAddr::from))
                    .map_err(|_| cert_err("malformed IP SAN length"))?;
                let canon = ip.to_canonical();
                if !canon.is_unspecified() && !canon.is_multicast() {
                    present.insert(LanAddress(LanAddressInner::Ip(ip)));
                }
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
    let chain = decode_certs(cert_chain_pem, "certificate chain")?;
    let (leaf_der, key_der) = (&chain[0], parse_single_private_key_pem(private_key_pem)?);
    let leaf_fp = fingerprint_sha256(leaf_der);
    let now_unix = unix_timestamp(now).map_err(cert_err)?;
    let (_, parsed) =
        x509_parser::parse_x509_certificate(leaf_der).map_err(|_| cert_err("malformed DER"))?;
    if parsed.is_ca() {
        return Err(cert_err("leaf certificate must not be a CA"));
    }
    check_ku(&parsed, false)?;
    let v = parsed.validity();
    let (nb, na) = (v.not_before.timestamp(), v.not_after.timestamp());
    check_validity(nb, na, now_unix)?;
    for inter in &chain[1..] {
        check_ca_cert(inter, now_unix, true)?;
    }

    let san_ext = parsed
        .subject_alternative_name()
        .map_err(|_| cert_err("invalid SAN extension"))?
        .ok_or_else(|| cert_err("missing SAN extension"))?;
    let present = collect_x509_sans(&san_ext.value.general_names)?;
    let missing: Vec<_> = required
        .iter()
        .filter(|a| !present.contains(a))
        .map(LanAddress::canonical_label)
        .collect();
    if !missing.is_empty() {
        return Err(LanTlsError::SanMismatch { missing });
    }

    if mode == LanTlsMode::PerInstallCa && ca_cert_pem.is_none() {
        return Err(cert_err("per-install CA mode requires a CA certificate"));
    }
    let cp = crypto_provider();
    let (verifier, ca_fp): (Arc<dyn ServerCertVerifier>, Option<String>) = match ca_cert_pem {
        Some(pem) => {
            let der = parse_single_cert_pem(pem, "CA certificate")?;
            check_ca_cert(&der, now_unix, false)?;
            let (mut roots, fp) = (RootCertStore::empty(), fingerprint_sha256(&der));
            roots.add(der).map_err(ce("invalid CA root"))?;
            let b = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), cp);
            (b.build().map_err(ce("CA verifier setup failed"))?, Some(fp))
        }
        None => (
            Arc::new(PlatformVerifier::new(cp).map_err(ce("platform verifier failed"))?),
            None,
        ),
    };
    let vnow = UnixTime::since_unix_epoch(Duration::from_secs(now_unix.max(0).cast_unsigned()));
    for addr in &required {
        let sname = match &addr.0 {
            LanAddressInner::Ip(ip) => ServerName::from(*ip),
            LanAddressInner::Dns(d) => ServerName::try_from(d.clone())
                .map_err(|e| LanTlsError::InvalidSan(e.to_string()))?,
        };
        verifier
            .verify_server_cert(leaf_der, &chain[1..], &sname, &[], vnow)
            .map_err(|e| cert_err(format!("trust verification failed for {addr}: {e}")))?;
    }

    let ck = load_matched_certified_key(chain, &key_der, ce("unsupported key/cert"))?;
    let dns: Vec<_> = required
        .iter()
        .filter_map(|a| a.as_dns().map(str::to_owned))
        .collect();
    let sans = present.iter().map(LanAddress::canonical_label).collect();
    Ok(ValidatedLanTls {
        certified_key: Arc::new(ck),
        info: LanTlsInfo {
            mode,
            ca_fingerprint_sha256: ca_fp,
            leaf_fingerprint_sha256: leaf_fp,
            sans,
            not_before_unix: nb,
            not_after_unix: na,
            manual_trust_required: mode == LanTlsMode::PerInstallCa,
        },
        allowed_dns_names: dns.into(),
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
    let mut cfg = ServerConfig::builder_with_provider(crypto_provider())
        .with_safe_default_protocol_versions()
        .map_err(|e| LanTlsError::TlsConfig(e.to_string()))?
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(FixedCertResolver(v.certified_key)));
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    cfg.session_storage = Arc::new(NoServerSessionStorage {});
    cfg.send_tls13_tickets = 0;
    Ok(Arc::new(LanTlsSnapshot {
        info: v.info,
        allowed_dns_names: v.allowed_dns_names,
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

fn bad_input(e: impl fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, e.to_string())
}

pub fn explicit_root_client_config(ca_pem: Option<&str>) -> io::Result<Arc<ClientConfig>> {
    let mut roots = RootCertStore::empty();
    if let Some(pem) = ca_pem {
        let cert = parse_single_cert_pem(pem, "CA certificate").map_err(bad_input)?;
        let now = unix_timestamp(SystemTime::now()).map_err(io::Error::other)?;
        check_ca_cert(&cert, now, false).map_err(bad_input)?;
        roots.add(cert).map_err(bad_input)?;
    }
    let cfg = ClientConfig::builder_with_provider(crypto_provider())
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(cfg))
}

fn parse_server_name(s: &str) -> io::Result<ServerName<'static>> {
    if let Some(inner) = s.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
        return inner
            .parse::<Ipv6Addr>()
            .map(|v6| ServerName::from(IpAddr::V6(v6)))
            .map_err(|_| bad_input("bad server name"));
    }
    ServerName::try_from(s.to_owned()).map_err(|_| bad_input("bad server name"))
}

pub async fn connect_tls_with_config(
    stream: TcpStream,
    config: Arc<ClientConfig>,
    server_name: &str,
) -> io::Result<(tokio_rustls::client::TlsStream<TcpStream>, Option<String>)> {
    let tls = TlsConnector::from(config)
        .connect(parse_server_name(server_name)?, stream)
        .await?;
    let certs = tls.get_ref().1.peer_certificates();
    let fp = certs.and_then(|c| c.first()).map(|c| fingerprint_sha256(c));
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
