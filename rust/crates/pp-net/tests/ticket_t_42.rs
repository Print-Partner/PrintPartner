use axum::http::Request;
use pp_net::{
    inbound::{https_authority, https_origin, origin},
    lan_tls::*,
};
use rcgen::{
    BasicConstraints, CertificateParams, CustomExtension, ExtendedKeyUsagePurpose as Eku, IsCa,
    Issuer, KeyPair, KeyUsagePurpose as Ku, PKCS_ECDSA_P256_SHA256, SanType,
};
use rustls::{ClientConfig, HandshakeKind};
use std::{
    io::ErrorKind::InvalidInput,
    net::SocketAddr,
    sync::Arc,
    time::{Duration, SystemTime},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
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
fn is_c<T>(r: &Result<T, LanTlsError>) -> bool {
    matches!(r, Err(LanTlsError::InvalidCertificate(_)))
}
fn is_san(r: &VRes) -> bool {
    matches!(r, Err(LanTlsError::SanMismatch { .. }))
}
fn is_mis<T>(r: &Result<T, LanTlsError>) -> bool {
    matches!(r, Err(LanTlsError::KeyCertificateMismatch))
}
fn req(m: &str, p: &str, h: &str, o: Option<&str>) -> Request<()> {
    let b = Request::builder().method(m).uri(p).header("host", h);
    let b = if let Some(v) = o {
        b.header("origin", v)
    } else {
        b
    };
    b.body(()).unwrap()
}
fn ho(m: &str, h: &str, o: Option<&str>) -> anyhow::Result<(String, String)> {
    https_origin(&req(m, "/a", h, o), &["bench.local".into()])
}
fn to_pem(lbl: &str, der: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut b = String::new();
    for (i, c) in der.chunks(3).enumerate() {
        if i > 0 && i.is_multiple_of(16) {
            b.push('\n');
        }
        let v = (usize::from(c[0]) << 16)
            | (usize::from(*c.get(1).unwrap_or(&0)) << 8)
            | usize::from(*c.get(2).unwrap_or(&0));
        for (j, s) in [18, 12, 6, 0].into_iter().enumerate() {
            let ch = T[(v >> s) & 63];
            b.push(char::from(if j <= c.len() { ch } else { b'=' }));
        }
    }
    format!("-----BEGIN {lbl}-----\n{b}\n-----END {lbl}-----\n")
}
async fn drain(mut set: tokio::task::JoinSet<()>) {
    while let Some(r) = set.join_next().await {
        r.unwrap();
    }
}
fn finish_cert(
    p: CertificateParams,
    iss: Option<&Issuer<'_, KeyPair>>,
) -> (String, String, Issuer<'static, KeyPair>) {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let r = iss.map_or_else(|| p.self_signed(&key), |i| p.signed_by(&key, i));
    let kp = to_pem("PRIVATE KEY", key.serialized_der());
    (
        to_pem("CERTIFICATE", r.unwrap().der()),
        kp,
        Issuer::new(p, key),
    )
}
fn mk_p(ku: &[Ku], raw: Option<(u64, &[u8])>) -> CertificateParams {
    let mut p = CertificateParams::new(Vec::<String>::new()).unwrap();
    p.key_usages = ku.to_vec();
    if let Some((arc, d)) = raw {
        let e = CustomExtension::from_oid_content(&[2, 5, 29, arc], d.to_vec());
        p.custom_extensions.push(e);
    }
    p
}
fn sign_ca(
    iss: Option<&Issuer<'_, KeyPair>>,
    ku: &[Ku],
    raw_ku: Option<&[u8]>,
) -> (String, Issuer<'static, KeyPair>, String) {
    let mut p = mk_p(ku, raw_ku.map(|d| (15, d)));
    p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let (cp, kp, i) = finish_cert(p, iss);
    (cp, i, kp)
}
fn mk_leaf(
    iss: &Issuer<'_, KeyPair>,
    eku: Eku,
    ku: &[Ku],
    sans: Vec<SanType>,
    raw: Option<(u64, &[u8])>,
) -> (String, String) {
    let mut p = mk_p(ku, raw);
    (p.subject_alt_names, p.extended_key_usages) = (sans, vec![eku]);
    let (cp, kp, _) = finish_cert(p, Some(iss));
    (cp, kp)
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
    let dbg = format!("{:?} {:?}", l.key_pem, v);
    assert!(!dbg.contains("BEGIN PRIVATE KEY") && !dbg.contains(lk.lines().nth(1).unwrap()));
    let bad_a = "| |localhost|a.localhost|*.local|0.0.0.0|::|224.0.0.1|127.1|u@1.2.3.4";
    let bad_b = "127.0.0.1.|192.168.1.5.|0x7f000001|2130706433|[127.0.0.1]";
    for bad in bad_a.split('|').chain(bad_b.split('|')) {
        let r = LanAddress::parse(bad);
        assert!(matches!(r, Err(LanTlsError::InvalidSan(_))));
    }
    assert!(cfg[0].as_ip().is_some() && cfg[2].as_dns() == Some("bench.local"));
}

#[test]
fn ticket_t_42_validation_pem_bounds_and_chain_policy() {
    let (now, base) = (SystemTime::now(), addrs(&["127.0.0.1", "bench.local"]));
    let d = DEFAULT_CA_VALIDITY_DAYS;
    let (ca1, ca2) = (generate_ca(now, d).unwrap(), generate_ca(now, d).unwrap());
    let (ca1p, ca1k) = (&ca1.cert_pem, ca1.key_pem.expose());
    let (ca2p, ca2k) = (&ca2.cert_pem, ca2.key_pem.expose());
    let [l1, l2] = [0, 1].map(|_| issue_leaf(ca1p, ca1k, &base, now, 30).unwrap());
    let (c1, k1, k2) = (&l1.cert_pem, l1.key_pem.expose(), l2.key_pem.expose());
    let is_ca_g = |r: Result<_, LanTlsError>| matches!(r, Err(LanTlsError::CaGeneration(_)));
    assert!(is_ca_g(generate_ca(now, 0)) && is_ca_g(generate_ca(now, u32::MAX)));
    let r = issue_leaf(ca1p, ca1k, &base, now, MAX_VALIDITY_DAYS + 1);
    assert!(matches!(r, Err(LanTlsError::LeafGeneration(_))));
    assert!(is_mis(&issue_leaf(ca1p, ca2k, &base, now, 30)));
    assert!(is_c(&issue_leaf(c1, k1, &base, now, 30)));
    assert!(explicit_root_client_config(Some(c1)).is_err());
    let sca = generate_ca(now, 2).unwrap();
    let cl = issue_leaf(&sca.cert_pem, sca.key_pem.expose(), &base, now, 365).unwrap();
    let (clc, clk, sc_p) = (&cl.cert_pem, cl.key_pem.expose(), &sca.cert_pem);
    let at = |t| ca_v(clc, clk, Some(sc_p), &base, t);
    let info = at(now).unwrap().info().clone();
    let ts = |s: i64| SystemTime::UNIX_EPOCH + Duration::from_secs(s.cast_unsigned());
    let (nb, na) = (ts(info.not_before_unix), ts(info.not_after_unix));
    let s1 = Duration::from_secs(1);
    assert!(at(nb).is_ok() && at(na - s1).is_ok());
    let nyv = at(nb - s1);
    assert!(matches!(nyv, Err(LanTlsError::CertificateNotYetValid)));
    assert!(matches!(at(na), Err(LanTlsError::CertificateExpired)));
    let cv = |c: &str, k: &str, r: &str, a: &[LanAddress]| ca_v(c, k, Some(r), a, now);
    let end = "-----END CERTIFICATE-----";
    let sm = c1.replace(end, &format!("{end}\rtrailing\n{end}"));
    for (c, k, ca) in [
        (&*format!("{c1}\ntrail"), k1, ca1p.as_str()),
        (c1, &*format!("{k1}{k2}"), ca1p),
        (c1, k1, &*format!("{ca1p}{ca2p}")),
        (&*sm, k1, ca1p),
        (c1, &k1.replace('\n', "\r"), ca1p),
        (c1, &*format!("{k1}\r{k2}"), ca1p),
    ] {
        let r = cv(c, k, ca, &base);
        assert!(matches!(r, Err(LanTlsError::InvalidPem(_))));
    }
    let crlf = |s: &str| s.replace('\n', "\r\n");
    assert!(cv(&crlf(c1), &crlf(k1), &crlf(ca1p), &base).is_ok());
    assert!(is_mis(&cv(c1, k2, ca1p, &base)) && is_c(&cv(c1, k1, ca2p, &base)));
    assert!(is_c(&ca_v(c1, k1, None, &base, now)) && is_c(&byo_v(c1, k1, None, &base, now)));
    let bxa = addrs(&["127.0.0.1", "bench.local", "extra.local"]);
    let bx = issue_leaf(ca1p, ca1k, &bxa, now, 30).unwrap();
    let byo = byo_v(&bx.cert_pem, bx.key_pem.expose(), Some(ca1p), &base, now).unwrap();
    assert!(!byo.info().manual_trust_required && byo.info().ca_fingerprint_sha256.is_some());
    assert_eq!(byo.allowed_dns_names(), ["bench.local"]);
    let ca_ku = &[Ku::KeyCertSign, Ku::CrlSign];
    let ds = &[Ku::DigitalSignature];
    let (rp, r_iss, _) = sign_ca(None, ca_ku, None);
    let (ip, i_iss, _) = sign_ca(Some(&r_iss), ca_ku, None);
    let ip_san = || SanType::IpAddress("127.0.0.1".parse().unwrap());
    let d_san = SanType::DnsName("BENCH.LOCAL".try_into().unwrap());
    let sl = |i, ku, s| mk_leaf(i, Eku::ServerAuth, ku, s, None);
    let (sp, sk) = sl(&i_iss, ds, vec![ip_san(), d_san]);
    assert!(byo_v(&format!("{sp}{ip}"), &sk, Some(&rp), &base, now).is_ok());
    assert!(is_c(&byo_v(&sp, &sk, Some(&rp), &base, now)));
    let (ip1, bl) = (addrs(&["127.0.0.1"]), addrs(&["bench.local"]));
    for (cp, c_iss, kp) in [
        sign_ca(None, ds, None),
        sign_ca(None, &[], Some(&[3, 2, 2, 0x04, 5, 0])),
    ] {
        assert!(is_c(&issue_leaf(&cp, &kp, &ip1, now, 30)));
        assert!(explicit_root_client_config(Some(&cp)).is_err());
        let (lp, lk) = mk_leaf(&c_iss, Eku::ServerAuth, ds, vec![ip_san()], None);
        assert!(is_c(&cv(&lp, &lk, &cp, &ip1)));
    }
    let (nip, ni_iss, _) = sign_ca(Some(&r_iss), ds, None);
    let (nil_p, nil_k) = sl(&ni_iss, ds, vec![ip_san()]);
    let bad_ch = format!("{nil_p}{nip}");
    assert!(is_c(&byo_v(&bad_ch, &nil_k, Some(&rp), &ip1, now)));
    let m6 = addrs(&["[::ffff:192.168.1.5]"]);
    assert!(m6[0].as_ip().is_some_and(|ip| ip.is_ipv6()));
    let ml = issue_leaf(ca1p, ca1k, &m6, now, 30).unwrap();
    let (mlc, mlk, m4) = (&ml.cert_pem, ml.key_pem.expose(), addrs(&["192.168.1.5"]));
    assert!(cv(mlc, mlk, ca1p, &m6).is_ok() && is_san(&cv(mlc, mlk, ca1p, &m4)));
    let (cp, ck) = mk_leaf(&r_iss, Eku::ClientAuth, ds, vec![ip_san()], None);
    assert!(is_c(&cv(&cp, &ck, &rp, &ip1)));
    let (lkp, lkk) = sl(&r_iss, &[Ku::KeyEncipherment], vec![ip_san()]);
    assert!(is_c(&cv(&lkp, &lkk, &rp, &ip1)));
    let (nku_p, nku_k) = sl(&r_iss, &[], vec![ip_san()]);
    assert!(cv(&nku_p, &nku_k, &rp, &ip1).is_ok());
    let ip6 = SanType::IpAddress("::ffff:127.0.0.1".parse().unwrap());
    let ip4d = SanType::DnsName("127.0.0.1".try_into().unwrap());
    let hex_d = SanType::DnsName("0x7f000001".try_into().unwrap());
    let (mp, mk) = sl(&r_iss, ds, vec![ip6, ip4d, hex_d]);
    assert!(is_san(&cv(&mp, &mk, &rp, &ip1)));
    let mv = cv(&mp, &mk, &rp, &addrs(&["[::ffff:127.0.0.1]"])).unwrap();
    assert_eq!(mv.info().sans, vec!["::ffff:127.0.0.1"]);
    let td = [b"\x30\x0e\x82\x0c".as_slice(), b"bench.local."].concat();
    let (tp, tk) = mk_leaf(&r_iss, Eku::ServerAuth, ds, vec![], Some((17, &td)));
    assert!(is_san(&cv(&tp, &tk, &rp, &bl)));
    let raw_ip = [0x30, 5, 0x87, 3, 127, 0, 0];
    let (bp, bk) = mk_leaf(&r_iss, Eku::ServerAuth, ds, vec![], Some((17, &raw_ip)));
    assert!(is_c(&cv(&bp, &bk, &rp, &ip1)));
    for &(ku, raw) in &[
        (&[][..], &[3, 2, 7, 0x80, 5, 0][..]),
        (&[], &[3, 2, 7, 0x81]),
        (&[], &[3, 2, 8, 0x80]),
        (&[], &[3, 0x81, 2, 7, 0x80]),
        (&[], &[3, 1, 1]),
        (ds, &[3, 2, 7, 0x80]),
    ] {
        let (p, k) = mk_leaf(&r_iss, Eku::ServerAuth, ku, vec![ip_san()], Some((15, raw)));
        assert!(is_c(&cv(&p, &k, &rp, &ip1)));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ticket_t_42_tls_handshake_resumption_swap_and_concurrency() {
    let now = SystemTime::now();
    let ca = generate_ca(now, DEFAULT_CA_VALIDITY_DAYS).unwrap();
    let a1 = addrs(&["127.0.0.1", "bench.local"]);
    let a2 = addrs(&["[::ffff:127.0.0.1]", "bench.local", "tablet.local"]);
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
    let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel();
    let sh = handle.clone();
    let server = tokio::spawn(async move {
        let mut conns = tokio::task::JoinSet::new();
        while let Some(res) =
            tokio::select! { _ = &mut stop_rx => None, r = listener.accept() => Some(r) }
        {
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
        drain(conns).await;
    });
    let shared = explicit_root_client_config(Some(cap)).unwrap();
    let s1 = timed(TcpStream::connect(addr)).await.unwrap();
    let r1 = timed(connect_tls_explicit_root(s1, None, "127.0.0.1")).await;
    assert!(r1.is_err());
    let (l1p, l2p) = (&l1.fingerprint_sha256, &l2.fingerprint_sha256);
    for _ in 0..2 {
        assert_tls(addr, &shared, "bench.local", l1p, "bench.local").await;
    }
    let err_k = |n: &'static str| {
        let c = shared.clone();
        async move {
            let s = timed(TcpStream::connect(addr)).await.unwrap();
            let r = timed(connect_tls_with_config(s, c, n)).await;
            r.unwrap_err().kind()
        }
    };
    assert_ne!(err_k("wrong.local").await, InvalidInput);
    for bad in "[127.0.0.1]|[[::1]]|[::1|[]".split('|') {
        assert_eq!(err_k(bad).await, InvalidInput, "{bad}");
    }
    handle.swap(mk_v(&l2, &a2)).unwrap();
    for sni in "bench.local|tablet.local|[::ffff:127.0.0.1]|::ffff:127.0.0.1".split('|') {
        assert_tls(addr, &shared, sni, l2p, "bench.local,tablet.local").await;
    }
    assert_ne!(err_k("127.0.0.1").await, InvalidInput);
    use std::sync::atomic::{AtomicBool, Ordering};
    let done = Arc::new(AtomicBool::new(false));
    let (mut swappers, mut clients) = (tokio::task::JoinSet::new(), tokio::task::JoinSet::new());
    let b = Arc::new((cap.clone(), l1.clone(), l2.clone(), a1, a2));
    for _ in 0..2 {
        let (h, bun, d) = (handle.clone(), b.clone(), done.clone());
        swappers.spawn(async move {
            while !d.load(Ordering::Relaxed) {
                for (l, a) in [(&bun.1, &bun.3), (&bun.2, &bun.4)] {
                    h.swap(ca_v(&l.cert_pem, l.key_pem.expose(), Some(&bun.0), a, now).unwrap())
                        .unwrap();
                    tokio::task::yield_now().await;
                }
            }
        });
    }
    for _ in 0..8 {
        let (sc, fa, fb) = (shared.clone(), l1p.clone(), l2p.clone());
        clients.spawn(async move {
            let (fp, _, body) = read_pair(addr, sc, "bench.local").await;
            let got = (fp.as_deref(), &*body);
            assert!(
                got == (Some(&*fa), "bench.local")
                    || got == (Some(&*fb), "bench.local,tablet.local")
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
    assert!(ho("POST", m6h, Some(m6o)).unwrap() == (m6o.into(), m6h.into()));
    let g = "[2001:db8:0:0:1:0:0:1]:8443";
    for (h, exp) in [
        ("[::ffff:192.168.1.5]:443", "https://[::ffff:c0a8:105]"),
        (g, "https://[2001:db8::1:0:0:1]:8443"),
        ("[fd00:0:0:0:0:0:0:0]:8443", "https://[fd00::]:8443"),
    ] {
        assert_eq!(ho("GET", h, None).unwrap().0, exp);
    }
    assert!(origin(&req("POST", "/a", iph, Some("https://192.168.1.5:8443"))).is_err());
    assert!(https_origin(&req("GET", "http://bench.local:8443/a", bh, None), &bl).is_err());
    for (h, o) in [
        ("bench.local.", Some("https://bench.local")),
        (iph, Some("https://[::ffff:192.168.1.5]:8443")),
        (m6h, Some("https://192.168.1.5:8443")),
        ("[192.168.1.5]", Some("https://192.168.1.5")),
        ("192.168.1.5", Some("https://[192.168.1.5]")),
        (iph, Some("http://192.168.1.5:8443")),
        ("[[::1]]:8443", Some("https://[[::1]]:8443")),
        (bh, None),
    ] {
        assert!(ho("POST", h, o).is_err());
    }
    for h in "[127.0.0.1]|[[::1]]|::1|fd00::1|evil.local:8443".split('|') {
        assert!(ho("GET", h, None).is_err());
    }
    let lh = req("GET", "/a", "localhost:8443", None);
    assert!(https_origin(&lh, &["localhost".into()]).is_err());
    let bo = Some("https://bench.local:8443");
    for (m, o, h, v) in [
        ("GET", None, "upgrade", "websocket"),
        ("POST", bo, "forwarded", "for=192.0.2.1"),
        ("POST", bo, "x-forwarded-host", iph),
        ("POST", bo, "sec-fetch-site", "cross-site"),
    ] {
        let mut r = req(m, "/a", bh, o);
        r.headers_mut().insert(h, v.parse().unwrap());
        assert!(https_origin(&r, &bl).is_err(), "{h}");
    }
    let mcp = https_authority(&req("POST", "/mcp", bh, None), &bl);
    assert_eq!(mcp.unwrap().0, "https://bench.local:8443");
}

#[test]
fn ticket_t_42_pem_size_bound_and_canonicalization() {
    let (now, sans) = (SystemTime::now(), addrs(&["127.0.0.1"]));
    let ca = generate_ca(now, DEFAULT_CA_VALIDITY_DAYS).unwrap();
    let leaf = issue_leaf(
        &ca.cert_pem,
        ca.key_pem.expose(),
        &sans,
        now,
        DEFAULT_LEAF_VALIDITY_DAYS,
    )
    .unwrap();
    let pad = |s: &str| format!("{s}{}", " \n".repeat(MAX_PEM_BYTES));
    assert!(matches!(
        byo_v(
            &leaf.cert_pem,
            &pad(leaf.key_pem.expose()),
            Some(&ca.cert_pem),
            &sans,
            now
        ),
        Err(LanTlsError::InvalidPem(_))
    ));
    assert!(matches!(
        byo_v(
            &pad(&leaf.cert_pem),
            leaf.key_pem.expose(),
            Some(&ca.cert_pem),
            &sans,
            now
        ),
        Err(LanTlsError::InvalidPem(_))
    ));

    let wrap = |s: &str| format!("  \t\n{s}\n \t ");
    let val = byo_v(
        &wrap(&leaf.cert_pem),
        &wrap(leaf.key_pem.expose()),
        Some(&wrap(&ca.cert_pem)),
        &sans,
        now,
    )
    .unwrap();
    assert_eq!(val.canonical_cert_chain_pem(), leaf.cert_pem);
    assert_eq!(
        val.canonical_private_key_pem().expose(),
        leaf.key_pem.expose()
    );
    assert_eq!(val.canonical_ca_cert_pem(), Some(ca.cert_pem.as_str()));
    assert!(platform_root_client_config(Some(&ca.cert_pem)).is_ok());
    assert!(platform_root_client_config(None).is_ok());

    let (ca2_pem, ca2_iss, _) = sign_ca(None, &[Ku::KeyCertSign], None);
    let unwrap_pem = |pem: &str| -> String {
        let mut lines = pem.lines();
        let begin = lines.next().unwrap();
        let rest: Vec<_> = lines.collect();
        let (end, body) = rest.split_last().unwrap();
        format!("{begin}\n{}\n{end}\n", body.concat())
    };
    let mk_sized = |n: usize| -> (String, String) {
        let mut p = mk_p(&[Ku::DigitalSignature], None);
        p.custom_extensions.push(CustomExtension::from_oid_content(
            &[1, 3, 6, 1, 4, 1, 55555, 1],
            vec![0xaa; n],
        ));
        p.subject_alt_names = vec![SanType::IpAddress("127.0.0.1".parse().unwrap())];
        p.extended_key_usages = vec![Eku::ServerAuth];
        let (c, k, _) = finish_cert(p, Some(&ca2_iss));
        (c, k)
    };
    let (over_canon, over_key) = mk_sized(48_000);
    let over_unwrapped = unwrap_pem(&over_canon);
    assert!(over_unwrapped.len() <= MAX_PEM_BYTES && over_canon.len() > MAX_PEM_BYTES);
    assert!(matches!(
        byo_v(&over_unwrapped, &over_key, Some(&ca2_pem), &sans, now),
        Err(LanTlsError::InvalidPem("certificate chain"))
    ));

    let (ok_canon, ok_key) = mk_sized(47_600);
    let ok_unwrapped = unwrap_pem(&ok_canon);
    assert!(ok_canon.len() <= MAX_PEM_BYTES && ok_canon.len() > MAX_PEM_BYTES - 2048);
    let ok_val = byo_v(&ok_unwrapped, &ok_key, Some(&ca2_pem), &sans, now).unwrap();
    assert_eq!(ok_val.canonical_cert_chain_pem(), ok_canon);
    assert!(
        byo_v(
            ok_val.canonical_cert_chain_pem(),
            &ok_key,
            Some(&ca2_pem),
            &sans,
            now
        )
        .is_ok()
    );

    let seg = "a".repeat(60);
    let oversized_sans: Vec<_> = (0..260)
        .map(|i| LanAddress::parse(&format!("h{i:04}.{seg}.{seg}.{seg}.local")).unwrap())
        .collect();
    assert!(matches!(
        issue_leaf(&ca.cert_pem, ca.key_pem.expose(), &oversized_sans, now, 90),
        Err(LanTlsError::LeafGeneration(_))
    ));
    let ipv6_sans: Vec<_> = (0x1000u16..(0x1000 + 1600))
        .map(|i| LanAddress::parse(&format!("fd00:1111:2222:3333:4444:5555:6666:{i:04x}")).unwrap())
        .collect();
    let ipv6_leaf = issue_leaf(&ca.cert_pem, ca.key_pem.expose(), &ipv6_sans, now, 90).unwrap();
    assert!(ipv6_leaf.cert_pem.len() <= MAX_PEM_BYTES);
    assert!(
        validate_material(
            LanTlsMode::PerInstallCa,
            &ipv6_leaf.cert_pem,
            ipv6_leaf.key_pem.expose(),
            Some(&ca.cert_pem),
            &ipv6_sans,
            now
        )
        .is_ok()
    );
    let borderline_sans: Vec<_> = (0..245)
        .map(|i| LanAddress::parse(&format!("h{i:04}.{seg}.{seg}.{seg}.local")).unwrap())
        .collect();
    assert!(matches!(
        issue_leaf(&ca.cert_pem, ca.key_pem.expose(), &borderline_sans, now, 90),
        Err(LanTlsError::LeafGeneration(_))
    ));
}
