use axum::http::Request;
use pp_net::{
    inbound::{https_authority, https_origin, origin},
    lan_tls::{
        DEFAULT_CA_VALIDITY_DAYS, DEFAULT_LEAF_VALIDITY_DAYS, GeneratedCert, LanAddress,
        LanTlsError, LanTlsHandle, LanTlsMode, MAX_VALIDITY_DAYS, ValidatedLanTls,
        connect_tls_explicit_root, connect_tls_with_config, explicit_root_client_config,
        generate_ca, issue_leaf, validate_material,
    },
};
use rcgen::{
    BasicConstraints, CertificateParams, CustomExtension, ExtendedKeyUsagePurpose as Eku, IsCa,
    Issuer, KeyPair, KeyUsagePurpose as Ku, PKCS_ECDSA_P256_SHA256, SanType,
};
use rustls::{ClientConfig, HandshakeKind, pki_types::CertificateDer};
use std::{
    net::SocketAddr,
    sync::Arc,
    time::{Duration, SystemTime},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    time::timeout,
};

const WAIT: Duration = Duration::from_secs(5);
type VRes = Result<ValidatedLanTls, LanTlsError>;

fn addrs(s: &[&str]) -> Vec<LanAddress> {
    s.iter().map(|v| LanAddress::parse(v).unwrap()).collect()
}
fn ca_v(c: &str, k: &str, ca: Option<&str>, r: &[LanAddress], t: SystemTime) -> VRes {
    validate_material(LanTlsMode::PerInstallCa, c, k, ca, r, t)
}
fn byo_v(c: &str, k: &str, ca: Option<&str>, r: &[LanAddress], t: SystemTime) -> VRes {
    validate_material(LanTlsMode::BringYourOwn, c, k, ca, r, t)
}
fn is_bad_cert<T>(r: &Result<T, LanTlsError>) -> bool {
    matches!(r, Err(LanTlsError::InvalidCertificate(_)))
}
fn is_bad_san(r: &VRes) -> bool {
    matches!(r, Err(LanTlsError::SanMismatch { .. }))
}
fn req(m: &str, p: &str, h: &str, o: Option<&str>) -> Request<()> {
    let mut b = Request::builder().method(m).uri(p).header("host", h);
    if let Some(o) = o {
        b = b.header("origin", o);
    }
    b.body(()).unwrap()
}
fn ho(m: &str, h: &str, o: Option<&str>) -> anyhow::Result<(String, String)> {
    https_origin(&req(m, "/a", h, o), &["bench.local".into()])
}
fn to_pem(lbl: &str, der: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut b = String::new();
    for (i, c) in der.chunks(3).enumerate() {
        if i > 0 && i % 16 == 0 {
            b.push('\n');
        }
        let v = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        let ch = |sh, ok| {
            if ok {
                T[(v >> sh) as usize & 63] as char
            } else {
                '='
            }
        };
        b.extend([
            ch(18, true),
            ch(12, true),
            ch(6, c.len() > 1),
            ch(0, c.len() > 2),
        ]);
    }
    format!("-----BEGIN {lbl}-----\n{b}\n-----END {lbl}-----\n")
}
fn sign_ca(iss: Option<&Issuer<'_, KeyPair>>) -> (String, CertificateDer<'static>, KeyPair) {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let mut p = CertificateParams::new(Vec::<String>::new()).unwrap();
    p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    p.key_usages = vec![Ku::KeyCertSign, Ku::CrlSign];
    let cert = iss
        .map_or_else(|| p.self_signed(&key), |i| p.signed_by(&key, i))
        .unwrap();
    (to_pem("CERTIFICATE", cert.der()), cert.der().clone(), key)
}
fn sign_leaf(
    iss: &Issuer<'_, KeyPair>,
    eku: Eku,
    sans: Vec<SanType>,
    raw: Option<Vec<u8>>,
) -> (String, String) {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let mut p = CertificateParams::new(Vec::<String>::new()).unwrap();
    (p.subject_alt_names, p.extended_key_usages, p.key_usages) =
        (sans, vec![eku], vec![Ku::DigitalSignature]);
    if let Some(d) = raw {
        p.custom_extensions
            .push(CustomExtension::from_oid_content(&[2, 5, 29, 17], d));
    }
    let cert = p.signed_by(&key, iss).unwrap();
    (
        to_pem("CERTIFICATE", cert.der()),
        to_pem("PRIVATE KEY", &key.serialize_der()),
    )
}
async fn timed<F: std::future::Future>(f: F) -> F::Output {
    timeout(WAIT, f).await.unwrap()
}
async fn read_pair(
    addr: SocketAddr,
    cfg: Arc<ClientConfig>,
    sni: &str,
) -> (Option<String>, Option<HandshakeKind>, String) {
    let s = timed(TcpStream::connect(addr)).await.unwrap();
    let (mut c, fp) = timed(connect_tls_with_config(s, cfg, sni)).await.unwrap();
    let (kind, mut buf) = (c.get_ref().1.handshake_kind(), Vec::new());
    timed(c.read_to_end(&mut buf)).await.unwrap();
    (fp, kind, String::from_utf8(buf).unwrap())
}

#[test]
fn ticket_t_42_ca_and_leaf_generation_fingerprint_and_redaction() {
    let now = SystemTime::now();
    let ca = generate_ca(now, DEFAULT_CA_VALIDITY_DAYS).unwrap();
    let cfg = addrs(&["127.0.0.1", "::1", "bench.local"]);
    let leaf = issue_leaf(
        &ca.cert_pem,
        ca.key_pem.expose(),
        &cfg,
        now,
        DEFAULT_LEAF_VALIDITY_DAYS,
    )
    .unwrap();
    let v = ca_v(
        &leaf.cert_pem,
        leaf.key_pem.expose(),
        Some(&ca.cert_pem),
        &cfg,
        now,
    )
    .unwrap();
    let i = v.info();
    assert!((i.mode, i.manual_trust_required) == (LanTlsMode::PerInstallCa, true));
    assert!(i.ca_fingerprint_sha256.as_deref() == Some(ca.fingerprint_sha256.as_str()));
    assert_eq!(i.leaf_fingerprint_sha256, leaf.fingerprint_sha256);
    assert_eq!(i.sans, ["127.0.0.1", "::1", "bench.local"]);
    assert_eq!(v.allowed_dns_names(), ["bench.local"]);
    let line = leaf.key_pem.expose().lines().nth(1).unwrap();
    let dbg = format!("{:?} {:?}", leaf.key_pem, v);
    assert!(!dbg.contains("BEGIN PRIVATE KEY") && !dbg.contains(line));
    let bad = [
        "",
        " ",
        "localhost",
        "a.localhost",
        "*.local",
        "0.0.0.0",
        "::",
        "224.0.0.1",
        "u@1.2.3.4",
    ];
    for s in bad {
        assert!(
            matches!(LanAddress::parse(s), Err(LanTlsError::InvalidSan(_))),
            "{s}"
        );
    }
}

#[test]
fn ticket_t_42_validation_pem_bounds_and_chain_policy() {
    let now = SystemTime::now();
    let base = addrs(&["127.0.0.1", "bench.local"]);
    let (ca1, ca2) = (
        generate_ca(now, DEFAULT_CA_VALIDITY_DAYS).unwrap(),
        generate_ca(now, DEFAULT_CA_VALIDITY_DAYS).unwrap(),
    );
    let (ca1p, ca1k, ca2p, ca2k) = (
        &ca1.cert_pem,
        ca1.key_pem.expose(),
        &ca2.cert_pem,
        ca2.key_pem.expose(),
    );
    let (l1, l2) = (
        issue_leaf(ca1p, ca1k, &base, now, 30).unwrap(),
        issue_leaf(ca1p, ca1k, &base, now, 30).unwrap(),
    );
    let (c1, k1, k2) = (&l1.cert_pem, l1.key_pem.expose(), l2.key_pem.expose());

    assert!(matches!(
        generate_ca(now, 0),
        Err(LanTlsError::CaGeneration(_))
    ));
    assert!(matches!(
        generate_ca(now, u32::MAX),
        Err(LanTlsError::CaGeneration(_))
    ));
    let r = issue_leaf(ca1p, ca1k, &base, now, MAX_VALIDITY_DAYS + 1);
    assert!(matches!(r, Err(LanTlsError::LeafGeneration(_))));
    let r = issue_leaf(ca1p, ca2k, &base, now, 30);
    assert!(matches!(r, Err(LanTlsError::KeyCertificateMismatch)));
    assert!(is_bad_cert(&issue_leaf(c1, k1, &base, now, 30)));

    let sca = generate_ca(now, 2).unwrap();
    let cl = issue_leaf(&sca.cert_pem, sca.key_pem.expose(), &base, now, 365).unwrap();
    let (clc, clk, scap) = (
        &cl.cert_pem,
        cl.key_pem.expose(),
        Some(sca.cert_pem.as_str()),
    );
    let info = ca_v(clc, clk, scap, &base, now).unwrap().info().clone();
    let nb = SystemTime::UNIX_EPOCH + Duration::from_secs(info.not_before_unix.cast_unsigned());
    let na = SystemTime::UNIX_EPOCH + Duration::from_secs(info.not_after_unix.cast_unsigned());
    let s1 = Duration::from_secs(1);
    assert!(
        ca_v(clc, clk, scap, &base, nb).is_ok() && ca_v(clc, clk, scap, &base, na - s1).is_ok()
    );
    let r = ca_v(clc, clk, scap, &base, nb - s1);
    assert!(matches!(r, Err(LanTlsError::CertificateNotYetValid)));
    assert!(matches!(
        ca_v(clc, clk, scap, &base, na),
        Err(LanTlsError::CertificateExpired)
    ));

    let (garb, dup_k, dup_ca) = (
        format!("{c1}\ntrailing\n"),
        format!("{k1}{k2}"),
        format!("{ca1p}{ca2p}"),
    );
    for (c, k, ca) in [
        (garb.as_str(), k1, ca1p.as_str()),
        (c1.as_str(), dup_k.as_str(), ca1p.as_str()),
        (c1.as_str(), k1, dup_ca.as_str()),
    ] {
        assert!(matches!(
            ca_v(c, k, Some(ca), &base, now),
            Err(LanTlsError::InvalidPem(_))
        ));
    }
    let r = ca_v(c1, k2, Some(ca1p), &base, now);
    assert!(matches!(r, Err(LanTlsError::KeyCertificateMismatch)));
    assert!(
        is_bad_cert(&ca_v(c1, k1, Some(ca2p), &base, now))
            && is_bad_cert(&ca_v(c1, k1, None, &base, now))
    );
    assert!(is_bad_cert(&byo_v(c1, k1, None, &base, now)));
    let bx_a = addrs(&["127.0.0.1", "bench.local", "extra.local"]);
    let bx = issue_leaf(ca1p, ca1k, &bx_a, now, 30).unwrap();
    let byo = byo_v(&bx.cert_pem, bx.key_pem.expose(), Some(ca1p), &base, now).unwrap();
    assert!(!byo.info().manual_trust_required && byo.info().ca_fingerprint_sha256.is_some());
    assert_eq!(byo.allowed_dns_names(), ["bench.local"]);

    let (rp, rc, rk) = sign_ca(None);
    let r_iss = Issuer::from_ca_cert_der(&rc, rk).unwrap();
    let (ip, ic, ik) = sign_ca(Some(&r_iss));
    let i_iss = Issuer::from_ca_cert_der(&ic, ik).unwrap();
    let ip_san = || SanType::IpAddress("127.0.0.1".parse().unwrap());
    let d_san = SanType::DnsName("BENCH.LOCAL".try_into().unwrap());
    let (sp, sk) = sign_leaf(&i_iss, Eku::ServerAuth, vec![ip_san(), d_san], None);
    assert!(byo_v(&format!("{sp}{ip}"), &sk, Some(&rp), &base, now).is_ok());
    assert!(is_bad_cert(&byo_v(&sp, &sk, Some(&rp), &base, now)));

    let (ip1, bl) = (addrs(&["127.0.0.1"]), addrs(&["bench.local"]));
    let (cp, ck) = sign_leaf(&r_iss, Eku::ClientAuth, vec![ip_san()], None);
    assert!(is_bad_cert(&ca_v(&cp, &ck, Some(&rp), &ip1, now)));
    let ip6 = SanType::IpAddress("::ffff:127.0.0.1".parse().unwrap());
    let ip4d = SanType::DnsName("127.0.0.1".try_into().unwrap());
    let (mp, mk) = sign_leaf(&r_iss, Eku::ServerAuth, vec![ip6, ip4d], None);
    assert!(is_bad_san(&ca_v(&mp, &mk, Some(&rp), &ip1, now)));
    let mut td = vec![0x30, 14, 0x82, 12];
    td.extend_from_slice(b"bench.local.");
    let (tp, tk) = sign_leaf(&r_iss, Eku::ServerAuth, vec![], Some(td));
    assert!(is_bad_san(&ca_v(&tp, &tk, Some(&rp), &bl, now)));
    let raw_ip = vec![0x30, 5, 0x87, 3, 127, 0, 0];
    let (bp, bk) = sign_leaf(&r_iss, Eku::ServerAuth, vec![], Some(raw_ip));
    assert!(is_bad_cert(&ca_v(&bp, &bk, Some(&rp), &ip1, now)));
}

#[tokio::test]
async fn ticket_t_42_tls_handshake_resumption_swap_and_concurrency() {
    let now = SystemTime::now();
    let ca = generate_ca(now, DEFAULT_CA_VALIDITY_DAYS).unwrap();
    let (a1, a2) = (
        addrs(&["127.0.0.1", "bench.local"]),
        addrs(&["127.0.0.1", "bench.local", "tablet.local"]),
    );
    let cap = &ca.cert_pem;
    let l1 = issue_leaf(cap, ca.key_pem.expose(), &a1, now, 30).unwrap();
    let l2 = issue_leaf(cap, ca.key_pem.expose(), &a2, now, 30).unwrap();
    let mk_v = |l: &GeneratedCert, a: &[LanAddress]| {
        ca_v(&l.cert_pem, l.key_pem.expose(), Some(cap), a, now).unwrap()
    };
    let handle = LanTlsHandle::new(mk_v(&l1, &a1)).unwrap();
    assert!(handle.same_handle(&handle.clone()));
    assert!(!handle.same_handle(&LanTlsHandle::new(mk_v(&l1, &a1)).unwrap()));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop_tx, mut stop_rx) = oneshot::channel();
    let sh = handle.clone();
    let server = tokio::spawn(async move {
        let mut conns = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                res = listener.accept() => {
                    let Ok((s, _)) = res else { break };
                    let acc = sh.acceptor();
                    conns.spawn(async move {
                        let msg = acc.allowed_dns_names().join(",");
                        if let Ok(Ok(mut tls)) = timeout(WAIT, acc.accept(s)).await {
                            let _ = timeout(WAIT, tls.write_all(msg.as_bytes())).await;
                            let _ = timeout(WAIT, tls.shutdown()).await;
                        }
                    });
                }
            }
        }
        while conns.join_next().await.is_some() {}
    });

    let s = timed(TcpStream::connect(addr)).await.unwrap();
    assert!(
        timed(connect_tls_explicit_root(s, None, "127.0.0.1"))
            .await
            .is_err()
    );
    let shared = explicit_root_client_config(Some(cap)).unwrap();
    let (fp1, k1, m1) = read_pair(addr, shared.clone(), "127.0.0.1").await;
    assert!(fp1.as_deref() == Some(&l1.fingerprint_sha256));
    assert_eq!(
        (k1, m1.as_str()),
        (Some(HandshakeKind::Full), "bench.local")
    );
    let s = timed(TcpStream::connect(addr)).await.unwrap();
    assert!(
        timed(connect_tls_with_config(s, shared.clone(), "wrong.local"))
            .await
            .is_err()
    );

    handle.swap(mk_v(&l2, &a2)).unwrap();
    let (fp2, k2, m2) = read_pair(addr, shared.clone(), "tablet.local").await;
    assert!(fp2.as_deref() == Some(&l2.fingerprint_sha256));
    assert_eq!(
        (k2, m2.as_str()),
        (Some(HandshakeKind::Full), "bench.local,tablet.local")
    );

    let mut set = tokio::task::JoinSet::new();
    let b = Arc::new((cap.clone(), l1.clone(), l2.clone(), a1, a2));
    for _ in 0..2 {
        let (h, bun) = (handle.clone(), b.clone());
        set.spawn(async move {
            for r in 0..16 {
                let (l, a) = if r % 2 == 0 {
                    (&bun.1, &bun.3)
                } else {
                    (&bun.2, &bun.4)
                };
                let v = ca_v(&l.cert_pem, l.key_pem.expose(), Some(&bun.0), a, now).unwrap();
                h.swap(v).unwrap();
            }
        });
    }
    for _ in 0..8 {
        let sc = shared.clone();
        let (fa, fb) = (l1.fingerprint_sha256.clone(), l2.fingerprint_sha256.clone());
        set.spawn(async move {
            let (fp, _, body) = read_pair(addr, sc, "bench.local").await;
            let f = fp.as_deref();
            let ok = (f == Some(fa.as_str()) && body == "bench.local")
                || (f == Some(fb.as_str()) && body == "bench.local,tablet.local");
            assert!(ok);
        });
    }
    while let Some(r) = set.join_next().await {
        r.unwrap();
    }
    let _ = stop_tx.send(());
    server.await.unwrap();
}

#[test]
fn ticket_t_42_https_inbound_guard_matrix() {
    let bl = ["bench.local".into()];
    for host in [
        "192.168.1.5:8443",
        "[fd00::1]:8443",
        "bench.local:8443",
        "bench.local.:8443",
    ] {
        let ok = format!("https://{host}");
        assert_eq!(
            ho("POST", host, Some(&ok)).unwrap(),
            (ok.clone(), host.to_owned())
        );
        assert!(ho("GET", host, None).is_ok());
    }
    let def = ho("POST", "Bench.Local:443", Some("https://bench.local")).unwrap();
    assert_eq!(def.0, "https://bench.local");
    assert!(ho("POST", "bench.local.", Some("https://bench.local")).is_err());
    let bad_ip = req(
        "POST",
        "/a",
        "192.168.1.5:8443",
        Some("https://192.168.1.5:8443"),
    );
    assert!(origin(&bad_ip).is_err());
    let mut abs = req("GET", "http://bench.local:8443/a", "bench.local:8443", None);
    *abs.uri_mut() = "http://bench.local:8443/a".parse().unwrap();
    assert!(https_origin(&abs, &bl).is_err());
    for (m, h, o) in [
        ("POST", "192.168.1.5:8443", Some("http://192.168.1.5:8443")),
        ("GET", "evil.local:8443", None),
        ("POST", "bench.local:8443", None),
    ] {
        assert!(ho(m, h, o).is_err());
    }
    assert!(
        https_origin(
            &req("GET", "/a", "localhost:8443", None),
            &["localhost".into()]
        )
        .is_err()
    );
    let mut ws = req("GET", "/ws/printers", "bench.local:8443", None);
    ws.headers_mut()
        .insert("upgrade", "websocket".parse().unwrap());
    assert!(https_origin(&ws, &bl).is_err());
    for (h, v) in [
        ("forwarded", "for=192.0.2.1"),
        ("x-forwarded-host", "192.168.1.5:8443"),
        ("sec-fetch-site", "cross-site"),
    ] {
        let mut r = req(
            "POST",
            "/a",
            "bench.local:8443",
            Some("https://bench.local:8443"),
        );
        r.headers_mut().insert(h, v.parse().unwrap());
        assert!(https_origin(&r, &bl).is_err(), "{h}");
    }
    let mcp = req("POST", "/mcp", "bench.local:8443", None);
    assert_eq!(
        https_authority(&mcp, &bl).unwrap().0,
        "https://bench.local:8443"
    );
}
