use axum::http::Request;
use pp_net::{
    inbound::{https_authority, https_origin},
    lan_tls::{
        DEFAULT_CA_VALIDITY_DAYS, DEFAULT_LEAF_VALIDITY_DAYS, LanAddress, LanTlsError,
        LanTlsHandle, LanTlsMode, connect_tls_explicit_root, generate_ca, issue_leaf,
        validate_material,
    },
};
use std::time::{Duration, SystemTime};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

fn addrs(items: &[&str]) -> Vec<LanAddress> {
    items
        .iter()
        .map(|s| LanAddress::parse(s).unwrap())
        .collect()
}

fn req(method: &str, path: &str, host: &str, origin: Option<&str>) -> Request<()> {
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header("host", host);
    if let Some(origin) = origin {
        b = b.header("origin", origin);
    }
    b.body(()).unwrap()
}

#[test]
fn ticket_t_42_ca_and_leaf_generation_fingerprint_and_redaction() {
    let now = SystemTime::now();
    let ca = generate_ca(now, DEFAULT_CA_VALIDITY_DAYS).unwrap();
    let configured = addrs(&["127.0.0.1", "::1", "bench.local"]);
    let leaf = issue_leaf(
        &ca.cert_pem,
        ca.key_pem.expose(),
        &configured,
        now,
        DEFAULT_LEAF_VALIDITY_DAYS,
    )
    .unwrap();

    let validated = validate_material(
        LanTlsMode::PerInstallCa,
        &leaf.cert_pem,
        leaf.key_pem.expose(),
        Some(&ca.cert_pem),
        &configured,
        now,
    )
    .unwrap();
    let info = validated.info();
    assert_eq!(info.mode, LanTlsMode::PerInstallCa);
    assert!(info.manual_trust_required);
    assert_eq!(
        info.ca_fingerprint_sha256.as_deref(),
        Some(ca.fingerprint_sha256.as_str())
    );
    assert_eq!(info.leaf_fingerprint_sha256, leaf.fingerprint_sha256);
    assert_eq!(info.sans, vec!["127.0.0.1", "::1", "bench.local"]);
    assert_eq!(validated.allowed_dns_names(), &["bench.local"]);

    let key_line = leaf.key_pem.expose().lines().nth(1).unwrap();
    let redacted_dbg = format!("{:?} {:?}", leaf.key_pem, validated);
    assert!(!redacted_dbg.contains("BEGIN PRIVATE KEY"));
    assert!(!redacted_dbg.contains(key_line));

    for bad in [
        "",
        "   ",
        "localhost",
        "printer.localhost",
        "*.local",
        "0.0.0.0",
        "::",
        "224.0.0.1",
        "user@192.168.1.5",
        "bench .local",
    ] {
        assert!(
            matches!(LanAddress::parse(bad), Err(LanTlsError::InvalidSan(_))),
            "{bad}"
        );
    }
}

#[test]
fn ticket_t_42_validation_rejects_bad_pem_mismatch_expiry_san_and_wrong_ca() {
    let now = SystemTime::now();
    let base = addrs(&["127.0.0.1", "bench.local"]);
    let ca1 = generate_ca(now, DEFAULT_CA_VALIDITY_DAYS).unwrap();
    let ca2 = generate_ca(now, DEFAULT_CA_VALIDITY_DAYS).unwrap();
    let leaf1 = issue_leaf(&ca1.cert_pem, ca1.key_pem.expose(), &base, now, 30).unwrap();
    let leaf2 = issue_leaf(&ca1.cert_pem, ca1.key_pem.expose(), &base, now, 30).unwrap();

    assert!(matches!(
        validate_material(
            LanTlsMode::PerInstallCa,
            "not pem",
            leaf1.key_pem.expose(),
            Some(&ca1.cert_pem),
            &base,
            now
        ),
        Err(LanTlsError::InvalidPem(_))
    ));
    assert!(matches!(
        validate_material(
            LanTlsMode::PerInstallCa,
            &leaf1.cert_pem,
            "not pem",
            Some(&ca1.cert_pem),
            &base,
            now
        ),
        Err(LanTlsError::InvalidPem(_))
    ));
    assert!(matches!(
        validate_material(
            LanTlsMode::PerInstallCa,
            &leaf1.cert_pem,
            leaf2.key_pem.expose(),
            Some(&ca1.cert_pem),
            &base,
            now
        ),
        Err(LanTlsError::KeyCertificateMismatch)
    ));

    let past = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let old_ca = generate_ca(past, 3650).unwrap();
    let old_leaf = issue_leaf(&old_ca.cert_pem, old_ca.key_pem.expose(), &base, past, 1).unwrap();
    assert!(matches!(
        validate_material(
            LanTlsMode::PerInstallCa,
            &old_leaf.cert_pem,
            old_leaf.key_pem.expose(),
            Some(&old_ca.cert_pem),
            &base,
            past + Duration::from_secs(5 * 86_400)
        ),
        Err(LanTlsError::CertificateExpired)
    ));

    let future_leaf = issue_leaf(
        &ca1.cert_pem,
        ca1.key_pem.expose(),
        &base,
        now + Duration::from_secs(86_400),
        10,
    )
    .unwrap();
    assert!(matches!(
        validate_material(
            LanTlsMode::PerInstallCa,
            &future_leaf.cert_pem,
            future_leaf.key_pem.expose(),
            Some(&ca1.cert_pem),
            &base,
            now
        ),
        Err(LanTlsError::CertificateNotYetValid)
    ));

    let ip_only = issue_leaf(
        &ca1.cert_pem,
        ca1.key_pem.expose(),
        &addrs(&["127.0.0.1"]),
        now,
        30,
    )
    .unwrap();
    assert!(matches!(
        validate_material(LanTlsMode::PerInstallCa, &ip_only.cert_pem, ip_only.key_pem.expose(), Some(&ca1.cert_pem), &base, now),
        Err(LanTlsError::SanMismatch { missing }) if missing == vec!["bench.local".to_owned()]
    ));

    assert!(matches!(
        validate_material(
            LanTlsMode::PerInstallCa,
            &leaf1.cert_pem,
            leaf1.key_pem.expose(),
            Some(&leaf1.cert_pem),
            &base,
            now
        ),
        Err(LanTlsError::InvalidCertificate(_))
    ));
    assert!(matches!(
        validate_material(
            LanTlsMode::PerInstallCa,
            &leaf1.cert_pem,
            leaf1.key_pem.expose(),
            Some(&ca2.cert_pem),
            &base,
            now
        ),
        Err(LanTlsError::InvalidCertificate(_))
    ));

    let with_extra = addrs(&["127.0.0.1", "bench.local", "extra.local"]);
    let byo_leaf = issue_leaf(&ca1.cert_pem, ca1.key_pem.expose(), &with_extra, now, 30).unwrap();
    let byo = validate_material(
        LanTlsMode::BringYourOwn,
        &byo_leaf.cert_pem,
        byo_leaf.key_pem.expose(),
        None,
        &base,
        now,
    )
    .unwrap();
    assert!(!byo.info().manual_trust_required);
    assert_eq!(byo.info().ca_fingerprint_sha256, None);
    assert_eq!(byo.allowed_dns_names(), &["bench.local"]);
    assert!(
        https_origin(
            &req("GET", "/", "extra.local:8443", None),
            byo.allowed_dns_names()
        )
        .is_err()
    );
    assert!(
        https_origin(
            &req("GET", "/", "bench.local:8443", None),
            byo.allowed_dns_names()
        )
        .is_ok()
    );
}

#[tokio::test]
async fn ticket_t_42_tls_handshake_explicit_trust_untrusted_refusal_and_live_swap() {
    let now = SystemTime::now();
    let ca = generate_ca(now, DEFAULT_CA_VALIDITY_DAYS).unwrap();
    let initial = addrs(&["127.0.0.1", "bench.local"]);
    let leaf1 = issue_leaf(&ca.cert_pem, ca.key_pem.expose(), &initial, now, 30).unwrap();
    let v1 = validate_material(
        LanTlsMode::PerInstallCa,
        &leaf1.cert_pem,
        leaf1.key_pem.expose(),
        Some(&ca.cert_pem),
        &initial,
        now,
    )
    .unwrap();
    let v1_other = validate_material(
        LanTlsMode::PerInstallCa,
        &leaf1.cert_pem,
        leaf1.key_pem.expose(),
        Some(&ca.cert_pem),
        &initial,
        now,
    )
    .unwrap();

    let handle = LanTlsHandle::new(v1).unwrap();
    let other = LanTlsHandle::new(v1_other).unwrap();
    assert!(handle.same_handle(&handle.clone()));
    assert!(!handle.same_handle(&other));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = handle.clone();
    let server = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = server_handle.acceptor();
            tokio::spawn(async move {
                if let Ok(mut tls) = acceptor.accept(stream).await {
                    let _ = tls.write_all(b"ok").await;
                    let _ = tls.shutdown().await;
                }
            });
        }
    });

    assert!(
        connect_tls_explicit_root(TcpStream::connect(addr).await.unwrap(), None, "127.0.0.1")
            .await
            .is_err()
    );

    let (mut client, fp1) = connect_tls_explicit_root(
        TcpStream::connect(addr).await.unwrap(),
        Some(&ca.cert_pem),
        "127.0.0.1",
    )
    .await
    .unwrap();
    assert_eq!(fp1.as_deref(), Some(leaf1.fingerprint_sha256.as_str()));
    let mut buf = Vec::new();
    client.read_to_end(&mut buf).await.unwrap();
    assert_eq!(buf, b"ok");

    assert!(
        connect_tls_explicit_root(
            TcpStream::connect(addr).await.unwrap(),
            Some(&ca.cert_pem),
            "wrong.local"
        )
        .await
        .is_err()
    );

    let expanded = addrs(&["127.0.0.1", "bench.local", "tablet.local"]);
    let leaf2 = issue_leaf(&ca.cert_pem, ca.key_pem.expose(), &expanded, now, 30).unwrap();
    let v2 = validate_material(
        LanTlsMode::PerInstallCa,
        &leaf2.cert_pem,
        leaf2.key_pem.expose(),
        Some(&ca.cert_pem),
        &expanded,
        now,
    )
    .unwrap();
    handle.swap(v2);
    assert_eq!(
        handle.allowed_dns_names().as_ref(),
        &["bench.local", "tablet.local"]
    );

    let (mut client2, fp2) = connect_tls_explicit_root(
        TcpStream::connect(addr).await.unwrap(),
        Some(&ca.cert_pem),
        "tablet.local",
    )
    .await
    .unwrap();
    assert_eq!(fp2.as_deref(), Some(leaf2.fingerprint_sha256.as_str()));
    assert_ne!(fp2, fp1);
    buf.clear();
    client2.read_to_end(&mut buf).await.unwrap();
    assert_eq!(buf, b"ok");

    server.abort();
}

#[test]
fn ticket_t_42_https_inbound_guard_matrix() {
    let allowed = vec!["bench.local".to_owned()];
    for host in [
        "192.168.1.5:8443",
        "[fd00::1]:8443",
        "bench.local:8443",
        "bench.local.:8443",
    ] {
        let ok_origin = format!("https://{host}");
        assert_eq!(
            https_origin(
                &req("POST", "/api/v1/plans", host, Some(&ok_origin)),
                &allowed
            )
            .unwrap(),
            (ok_origin, host.to_owned())
        );
        assert!(https_origin(&req("GET", "/api/v1/plans", host, None), &allowed).is_ok());
    }
    assert!(
        https_origin(
            &req(
                "POST",
                "/api/v1/plans",
                "192.168.1.5:8443",
                Some("http://192.168.1.5:8443")
            ),
            &allowed
        )
        .is_err()
    );
    assert!(
        https_origin(
            &req("GET", "/api/v1/plans", "evil.local:8443", None),
            &allowed
        )
        .is_err()
    );
    assert!(
        https_origin(
            &req("GET", "/api/v1/plans", "localhost:8443", None),
            &["localhost".to_owned()]
        )
        .is_err()
    );
    assert!(
        https_origin(
            &req("POST", "/api/v1/plans", "bench.local:8443", None),
            &allowed
        )
        .is_err()
    );

    let mut ws = req("GET", "/ws/printers", "bench.local:8443", None);
    ws.headers_mut()
        .insert("upgrade", "websocket".parse().unwrap());
    assert!(https_origin(&ws, &allowed).is_err());

    for (hdr, val) in [
        ("forwarded", "for=192.0.2.1"),
        ("x-forwarded-host", "192.168.1.5:8443"),
        ("sec-fetch-site", "cross-site"),
    ] {
        let mut r = req(
            "POST",
            "/api/v1/plans",
            "bench.local:8443",
            Some("https://bench.local:8443"),
        );
        r.headers_mut().insert(hdr, val.parse().unwrap());
        assert!(https_origin(&r, &allowed).is_err(), "{hdr}");
    }

    assert_eq!(
        https_authority(&req("POST", "/mcp", "bench.local:8443", None), &allowed).unwrap(),
        (
            "https://bench.local:8443".to_owned(),
            "bench.local:8443".to_owned()
        )
    );
}
