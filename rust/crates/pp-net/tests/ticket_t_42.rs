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
use rustls::{ClientConfig, HandshakeKind};
use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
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
fn is_pem<T>(r: &Result<T, LanTlsError>) -> bool {
    matches!(r, Err(LanTlsError::InvalidPem(_)))
}
fn is_mismatch<T>(r: &Result<T, LanTlsError>) -> bool {
    matches!(r, Err(LanTlsError::KeyCertificateMismatch))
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
        if i > 0 && i.is_multiple_of(16) {
            b.push('\n');
        }
        let v = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        let e = |ok, sh| char::from(if ok { T[(v >> sh) as usize & 63] } else { b'=' });
        b.extend([
            e(true, 18),
            e(true, 12),
            e(c.len() > 1, 6),
            e(c.len() > 2, 0),
        ]);
    }
    format!("-----BEGIN {lbl}-----\n{b}\n-----END {lbl}-----\n")
}
async fn drain(mut set: tokio::task::JoinSet<()>) {
    while let Some(r) = set.join_next().await {
        r.unwrap();
    }
}
fn sign_ca(
    iss: Option<&Issuer<'_, KeyPair>>,
    ku: &[Ku],
) -> (String, Issuer<'static, KeyPair>, String) {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let mut p = CertificateParams::new(Vec::<String>::new()).unwrap();
    p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    p.key_usages = ku.to_vec();
    let cert = iss
        .map_or_else(|| p.self_signed(&key), |i| p.signed_by(&key, i))
        .unwrap();
    let key_pem = to_pem("PRIVATE KEY", &key.serialize_der());
    (
        to_pem("CERTIFICATE", cert.der()),
        Issuer::new(p, key),
        key_pem,
    )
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
async fn assert_tls(addr: SocketAddr, cfg: &Arc<ClientConfig>, sni: &str, fp: &str, msg: &str) {
    let (got_fp, kind, body) = read_pair(addr, Arc::clone(cfg), sni).await;
    assert!(got_fp.as_deref() == Some(fp) && kind == Some(HandshakeKind::Full) && body == msg);
}

#[test]
fn ticket_t_42_ca_and_leaf_generation_fingerprint_and_redaction() {
    let now = SystemTime::now();
    let ca = generate_ca(now, DEFAULT_CA_VALIDITY_DAYS).unwrap();
    let cfg = addrs(&["127.0.0.1", "::1", "bench.local"]);
    let d = DEFAULT_LEAF_VALIDITY_DAYS;
    let l = issue_leaf(&ca.cert_pem, ca.key_pem.expose(), &cfg, now, d).unwrap();
    let (lc, lk) = (&l.cert_pem, l.key_pem.expose());
    let v = ca_v(lc, lk, Some(&ca.cert_pem), &cfg, now).unwrap();
    let i = v.info();
    assert!((i.mode, i.manual_trust_required) == (LanTlsMode::PerInstallCa, true));
    assert!(i.ca_fingerprint_sha256.as_deref() == Some(ca.fingerprint_sha256.as_str()));
    assert_eq!(i.leaf_fingerprint_sha256, l.fingerprint_sha256);
    assert_eq!(i.sans, ["127.0.0.1", "::1", "bench.local"]);
    assert_eq!(v.allowed_dns_names(), ["bench.local"]);
    let line = lk.lines().nth(1).unwrap();
    let dbg = format!("{:?} {:?}", l.key_pem, v);
    assert!(!dbg.contains("BEGIN PRIVATE KEY") && !dbg.contains(line));
    let a = "| |localhost|a.localhost|*.local|0.0.0.0|::|224.0.0.1|127.1|u@1.2.3.4";
    let b = "127.0.0.1.|192.168.1.5.|0x7f000001|2130706433|[127.0.0.1]";
    let inv_san = |s| matches!(LanAddress::parse(s), Err(LanTlsError::InvalidSan(_)));
    for s in a.split('|').chain(b.split('|')) {
        assert!(inv_san(s), "{s}");
    }
    assert!(cfg[0].as_ip().is_some() && cfg[2].as_dns() == Some("bench.local"));
}

#[test]
fn ticket_t_42_validation_pem_bounds_and_chain_policy() {
    let now = SystemTime::now();
    let base = addrs(&["127.0.0.1", "bench.local"]);
    let d = DEFAULT_CA_VALIDITY_DAYS;
    let ca1 = generate_ca(now, d).unwrap();
    let ca2 = generate_ca(now, d).unwrap();
    let (ca1p, ca1k) = (&ca1.cert_pem, ca1.key_pem.expose());
    let (ca2p, ca2k) = (&ca2.cert_pem, ca2.key_pem.expose());
    let l1 = issue_leaf(ca1p, ca1k, &base, now, 30).unwrap();
    let l2 = issue_leaf(ca1p, ca1k, &base, now, 30).unwrap();
    let (c1, k1, k2) = (&l1.cert_pem, l1.key_pem.expose(), l2.key_pem.expose());

    let e0 = generate_ca(now, 0);
    let em = generate_ca(now, u32::MAX);
    assert!(matches!(e0, Err(LanTlsError::CaGeneration(_))));
    assert!(matches!(em, Err(LanTlsError::CaGeneration(_))));
    let r = issue_leaf(ca1p, ca1k, &base, now, MAX_VALIDITY_DAYS + 1);
    assert!(matches!(r, Err(LanTlsError::LeafGeneration(_))));
    assert!(is_mismatch(&issue_leaf(ca1p, ca2k, &base, now, 30)));
    assert!(is_bad_cert(&issue_leaf(c1, k1, &base, now, 30)));

    let sca = generate_ca(now, 2).unwrap();
    let cl = issue_leaf(&sca.cert_pem, sca.key_pem.expose(), &base, now, 365).unwrap();
    let (clc, clk, scap) = (
        &cl.cert_pem,
        cl.key_pem.expose(),
        Some(sca.cert_pem.as_str()),
    );
    let cv = |t| ca_v(clc, clk, scap, &base, t);
    let info = cv(now).unwrap().info().clone();
    let nb = SystemTime::UNIX_EPOCH + Duration::from_secs(info.not_before_unix.cast_unsigned());
    let na = SystemTime::UNIX_EPOCH + Duration::from_secs(info.not_after_unix.cast_unsigned());
    let s1 = Duration::from_secs(1);
    assert!(cv(nb).is_ok() && cv(na - s1).is_ok());
    let nyv = cv(nb - s1);
    assert!(matches!(nyv, Err(LanTlsError::CertificateNotYetValid)));
    assert!(matches!(cv(na), Err(LanTlsError::CertificateExpired)));

    let (g, dk, dca) = (
        format!("{c1}\ntrail"),
        format!("{k1}{k2}"),
        format!("{ca1p}{ca2p}"),
    );
    let end = "-----END CERTIFICATE-----";
    let sm = c1.replace(end, &format!("{end}\rtrailing\n{end}"));
    let (bk, crk, cs, cas) = (
        k1.replace('\n', "\r"),
        format!("{k1}\r{k2}"),
        &**c1,
        &**ca1p,
    );
    let chk = |c, k, ca| assert!(is_pem(&ca_v(c, k, Some(ca), &base, now)));
    for t in [
        (&*g, k1, cas),
        (cs, &*dk, cas),
        (cs, k1, &*dca),
        (&*sm, k1, cas),
    ] {
        chk(t.0, t.1, t.2);
    }
    chk(cs, &bk, cas);
    chk(cs, &crk, cas);
    let crlf = |s: &str| s.replace('\n', "\r\n");
    assert!(ca_v(&crlf(c1), &crlf(k1), Some(&crlf(ca1p)), &base, now).is_ok());
    assert!(is_mismatch(&ca_v(c1, k2, Some(ca1p), &base, now)));
    assert!(is_bad_cert(&ca_v(c1, k1, Some(ca2p), &base, now)));
    assert!(is_bad_cert(&ca_v(c1, k1, None, &base, now)));
    assert!(is_bad_cert(&byo_v(c1, k1, None, &base, now)));
    let bx_a = addrs(&["127.0.0.1", "bench.local", "extra.local"]);
    let bx = issue_leaf(ca1p, ca1k, &bx_a, now, 30).unwrap();
    let byo = byo_v(&bx.cert_pem, bx.key_pem.expose(), Some(ca1p), &base, now).unwrap();
    assert!(!byo.info().manual_trust_required && byo.info().ca_fingerprint_sha256.is_some());
    assert_eq!(byo.allowed_dns_names(), ["bench.local"]);

    let (ca_ku, bad_ku) = (&[Ku::KeyCertSign, Ku::CrlSign], &[Ku::DigitalSignature]);
    let (rp, r_iss, _) = sign_ca(None, ca_ku);
    let (ip, i_iss, _) = sign_ca(Some(&r_iss), ca_ku);
    let ip_san = || SanType::IpAddress("127.0.0.1".parse().unwrap());
    let d_san = SanType::DnsName("BENCH.LOCAL".try_into().unwrap());
    let (sp, sk) = sign_leaf(&i_iss, Eku::ServerAuth, vec![ip_san(), d_san], None);
    assert!(byo_v(&format!("{sp}{ip}"), &sk, Some(&rp), &base, now).is_ok());
    assert!(is_bad_cert(&byo_v(&sp, &sk, Some(&rp), &base, now)));

    let (ip1, bl) = (addrs(&["127.0.0.1"]), addrs(&["bench.local"]));
    let (nkp, nk_iss, npem) = sign_ca(None, bad_ku);
    assert!(is_bad_cert(&issue_leaf(&nkp, &npem, &ip1, now, 30)));
    assert!(explicit_root_client_config(Some(&nkp)).is_err());
    assert!(explicit_root_client_config(Some(c1)).is_err());
    let (nkl_p, nkl_k) = sign_leaf(&nk_iss, Eku::ServerAuth, vec![ip_san()], None);
    assert!(is_bad_cert(&ca_v(&nkl_p, &nkl_k, Some(&nkp), &ip1, now)));
    let (nip, ni_iss, _) = sign_ca(Some(&r_iss), bad_ku);
    let (nil_p, nil_k) = sign_leaf(&ni_iss, Eku::ServerAuth, vec![ip_san()], None);
    let bad_ch = format!("{nil_p}{nip}");
    assert!(is_bad_cert(&byo_v(&bad_ch, &nil_k, Some(&rp), &ip1, now)));
    let m6 = addrs(&["[::ffff:192.168.1.5]"]);
    assert!(m6[0].as_ip().is_some_and(|ip| ip.is_ipv6()));
    let ml = issue_leaf(ca1p, ca1k, &m6, now, 30).unwrap();
    let (mlc, mlk, m4) = (&ml.cert_pem, ml.key_pem.expose(), addrs(&["192.168.1.5"]));
    assert!(ca_v(mlc, mlk, Some(ca1p), &m6, now).is_ok());
    assert!(is_bad_san(&ca_v(mlc, mlk, Some(ca1p), &m4, now)));
    let (cp, ck) = sign_leaf(&r_iss, Eku::ClientAuth, vec![ip_san()], None);
    assert!(is_bad_cert(&ca_v(&cp, &ck, Some(&rp), &ip1, now)));
    let ip6 = SanType::IpAddress("::ffff:127.0.0.1".parse().unwrap());
    let ip4d = SanType::DnsName("127.0.0.1".try_into().unwrap());
    let hex_d = SanType::DnsName("0x7f000001".try_into().unwrap());
    let (mp, mk) = sign_leaf(&r_iss, Eku::ServerAuth, vec![ip6, ip4d, hex_d], None);
    assert!(is_bad_san(&ca_v(&mp, &mk, Some(&rp), &ip1, now)));
    let mv = ca_v(&mp, &mk, Some(&rp), &addrs(&["[::ffff:127.0.0.1]"]), now).unwrap();
    assert_eq!(mv.info().sans, vec!["::ffff:127.0.0.1"]);
    let mut td = vec![0x30, 14, 0x82, 12];
    td.extend_from_slice(b"bench.local.");
    let (tp, tk) = sign_leaf(&r_iss, Eku::ServerAuth, vec![], Some(td));
    assert!(is_bad_san(&ca_v(&tp, &tk, Some(&rp), &bl, now)));
    let raw_ip = vec![0x30, 5, 0x87, 3, 127, 0, 0];
    let (bp, bk) = sign_leaf(&r_iss, Eku::ServerAuth, vec![], Some(raw_ip));
    assert!(is_bad_cert(&ca_v(&bp, &bk, Some(&rp), &ip1, now)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ticket_t_42_tls_handshake_resumption_swap_and_concurrency() {
    let now = SystemTime::now();
    let ca = generate_ca(now, DEFAULT_CA_VALIDITY_DAYS).unwrap();
    let (a1, a2) = (
        addrs(&["127.0.0.1", "bench.local"]),
        addrs(&[
            "127.0.0.1",
            "[::ffff:127.0.0.1]",
            "bench.local",
            "tablet.local",
        ]),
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
        drain(conns).await;
    });

    let s1 = timed(TcpStream::connect(addr)).await.unwrap();
    let shared = explicit_root_client_config(Some(cap)).unwrap();
    let e1 = timed(connect_tls_explicit_root(s1, None, "127.0.0.1")).await;
    assert!(e1.is_err());
    let (l1p, l2p) = (&l1.fingerprint_sha256, &l2.fingerprint_sha256);
    for _ in 0..2 {
        assert_tls(addr, &shared, "bench.local", l1p, "bench.local").await;
    }
    for bad in ["wrong.local", "[127.0.0.1]", "[[::1]]"] {
        let s = timed(TcpStream::connect(addr)).await.unwrap();
        assert!(
            timed(connect_tls_with_config(s, shared.clone(), bad))
                .await
                .is_err()
        );
    }

    handle.swap(mk_v(&l2, &a2)).unwrap();
    for sni in [
        "bench.local",
        "tablet.local",
        "[::ffff:127.0.0.1]",
        "::ffff:127.0.0.1",
    ] {
        assert_tls(addr, &shared, sni, l2p, "bench.local,tablet.local").await;
    }

    let done = Arc::new(AtomicBool::new(false));
    let (mut swappers, mut clients) = (tokio::task::JoinSet::new(), tokio::task::JoinSet::new());
    let b = Arc::new((cap.clone(), l1.clone(), l2.clone(), a1, a2));
    for _ in 0..2 {
        let (h, bun, d) = (handle.clone(), b.clone(), done.clone());
        swappers.spawn(async move {
            while !d.load(Ordering::Relaxed) {
                for (l, a) in [(&bun.1, &bun.3), (&bun.2, &bun.4)] {
                    let v = ca_v(&l.cert_pem, l.key_pem.expose(), Some(&bun.0), a, now).unwrap();
                    h.swap(v).unwrap();
                    tokio::task::yield_now().await;
                }
            }
        });
    }
    for _ in 0..8 {
        let sc = shared.clone();
        let (fa, fb) = (l1.fingerprint_sha256.clone(), l2.fingerprint_sha256.clone());
        clients.spawn(async move {
            let (fp, _, body) = read_pair(addr, sc, "bench.local").await;
            let f = fp.as_deref();
            assert!(
                (f == Some(fa.as_str()) && body == "bench.local")
                    || (f == Some(fb.as_str()) && body == "bench.local,tablet.local")
            );
        });
    }
    drain(clients).await;
    done.store(true, Ordering::Relaxed);
    drain(swappers).await;
    let _ = stop_tx.send(());
    server.await.unwrap();
}

#[test]
fn ticket_t_42_https_inbound_guard_matrix() {
    let bl = ["bench.local".into()];
    let (bh, iph) = ("bench.local:8443", "192.168.1.5:8443");
    let m6h = "[::ffff:192.168.1.5]:8443";
    for host in [iph, "[::1]:8443", "[fd00::1]:8443", bh, "bench.local.:8443"] {
        let ok = format!("https://{host}");
        let (o, h) = ho("POST", host, Some(&ok)).unwrap();
        assert!(o == ok && h == host && ho("GET", host, None).is_ok());
    }
    let def = ho("POST", "Bench.Local:443", Some("https://bench.local"));
    assert_eq!(def.unwrap().0, "https://bench.local");
    let m6o = "https://[::ffff:c0a8:105]:8443";
    assert_eq!(
        ho("POST", m6h, Some(m6o)).unwrap(),
        (m6o.into(), m6h.into())
    );
    assert_eq!(
        ho("GET", "[::ffff:192.168.1.5]:443", None).unwrap().0,
        "https://[::ffff:c0a8:105]"
    );
    assert_eq!(
        ho("GET", "[2001:db8:0:0:1:0:0:1]:8443", None).unwrap().0,
        "https://[2001:db8::1:0:0:1]:8443"
    );
    assert_eq!(
        ho("GET", "[fd00:0:0:0:0:0:0:0]:8443", None).unwrap().0,
        "https://[fd00::]:8443"
    );
    assert!(origin(&req("POST", "/a", iph, Some("https://192.168.1.5:8443"))).is_err());
    let mut abs = req("GET", "http://bench.local:8443/a", bh, None);
    *abs.uri_mut() = "http://bench.local:8443/a".parse().unwrap();
    assert!(https_origin(&abs, &bl).is_err());
    for (m, h, o) in [
        ("POST", "bench.local.", Some("https://bench.local")),
        ("POST", iph, Some("https://[::ffff:192.168.1.5]:8443")),
        ("POST", m6h, Some("https://192.168.1.5:8443")),
        ("POST", "[192.168.1.5]", Some("https://192.168.1.5")),
        ("POST", "192.168.1.5", Some("https://[192.168.1.5]")),
        ("GET", "[127.0.0.1]", None),
        ("GET", "[[::1]]", None),
        ("POST", "[[::1]]:8443", Some("https://[[::1]]:8443")),
        ("GET", "::1", None),
        ("GET", "fd00::1", None),
        ("POST", iph, Some("http://192.168.1.5:8443")),
        ("GET", "evil.local:8443", None),
        ("POST", bh, None),
    ] {
        assert!(ho(m, h, o).is_err());
    }
    let lh = req("GET", "/a", "localhost:8443", None);
    assert!(https_origin(&lh, &["localhost".into()]).is_err());
    let with_hdr = |m, o, k: &'static str, v: &str| {
        let mut r = req(m, "/a", bh, o);
        r.headers_mut().insert(k, v.parse().unwrap());
        assert!(https_origin(&r, &bl).is_err(), "{k}");
    };
    with_hdr("GET", None, "upgrade", "websocket");
    for (h, v) in [
        ("forwarded", "for=192.0.2.1"),
        ("x-forwarded-host", iph),
        ("sec-fetch-site", "cross-site"),
    ] {
        with_hdr("POST", Some("https://bench.local:8443"), h, v);
    }
    let mcp = https_authority(&req("POST", "/mcp", bh, None), &bl);
    assert_eq!(mcp.unwrap().0, "https://bench.local:8443");
}
