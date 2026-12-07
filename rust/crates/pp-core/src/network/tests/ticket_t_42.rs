//! Integration tests for GRE-378 core `LanTlsManager`, secret persistence,
//! HTTPS cookies/sessions, hot-swap certificate renewal, and BYO certs.

use super::super::lan_tls::{LanTlsManager, LanTlsStoreError};
use super::tests::shutdown;
use super::ticket_t_39_tests::{LAN, account, desktop, owner_session, send};
use axum::http::StatusCode;
use pp_gateway::lan_tls::{
    DEFAULT_CA_VALIDITY_DAYS as CA_DAYS, DEFAULT_LEAF_VALIDITY_DAYS as LEAF_DAYS, GeneratedCert,
    LanAddress, LanTlsError, LanTlsMode, generate_ca, issue_leaf,
};
use serde_json::{Value, json};
use std::{net::*, time::*};

const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const KEYS: [&str; 7] = [
    "lan_tls_ca_cert_pem",
    "lan_tls_ca_key_pem",
    "lan_tls_leaf_cert_pem",
    "lan_tls_leaf_key_pem",
    "lan_tls_byo_cert_pem",
    "lan_tls_byo_key_pem",
    "lan_tls_byo_ca_cert_pem",
];

fn addr(raw: &str) -> LanAddress {
    LanAddress::parse(raw).unwrap()
}

fn client(ca: Option<&str>, resolve: Option<(&str, SocketAddr)>) -> reqwest::Client {
    let mut b = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5));
    if let Some(pem) = ca {
        b = b.tls_certs_only([reqwest::Certificate::from_pem(pem.as_bytes()).unwrap()]);
    }
    if let Some((host, target)) = resolve {
        b = b.resolve(host, target);
    }
    b.build().unwrap()
}

struct Peer {
    c: reqwest::Client,
    url: String,
    orig: String,
}
impl Peer {
    async fn post(&self, p: &str, ck: Option<&str>, b: Option<Value>) -> reqwest::Response {
        let mut r = self
            .c
            .post(format!("{}{p}", self.url))
            .header("origin", &self.orig);
        if let Some(ck) = ck {
            r = r.header("cookie", ck);
        }
        if let Some(body) = b {
            r = r.json(&body);
        }
        r.send().await.unwrap()
    }
    async fn get(&self, p: &str, ck: &str) -> StatusCode {
        self.c
            .get(format!("{}{p}", self.url))
            .header("cookie", ck)
            .send()
            .await
            .unwrap()
            .status()
    }
}

fn byo_err(
    mgr: &LanTlsManager,
    c: &GeneratedCert,
    k: &GeneratedCert,
    ca: Option<&str>,
    t: &[LanAddress],
) -> LanTlsStoreError {
    mgr.configure_byo(&c.cert_pem, k.key_pem.expose(), ca, t)
        .err()
        .unwrap()
}

async fn get_ok(ca: Option<&str>, res: Option<(&str, SocketAddr)>, url: &str) -> bool {
    client(ca, res)
        .get(format!("{url}/health"))
        .send()
        .await
        .is_ok_and(|r| r.status() == StatusCode::OK)
}

async fn nas_ok(ca: Option<&str>, port: u16, sock: SocketAddr) -> bool {
    get_ok(
        ca,
        Some(("nas.local", sock)),
        &format!("https://nas.local:{port}"),
    )
    .await
}

fn cookie(res: &reqwest::Response) -> &str {
    res.headers()[reqwest::header::SET_COOKIE].to_str().unwrap()
}

#[tokio::test]
async fn ticket_t_42_per_install_ca_secret_store_https_auth_pairing_and_hot_swap() {
    let (mut gw, owner, root) = desktop().await;
    let local = gw.origin().to_owned();
    let (desktop_ck, owner_local) = owner_session(&mut gw).await;
    let secrets = owner.lock().unwrap().secret_store();
    let mgr = LanTlsManager::new(secrets.clone());

    let handle = mgr.ensure_per_install_ca(&[addr("127.0.0.1")]).unwrap();
    let init = handle.info();
    assert!(init.mode == LanTlsMode::PerInstallCa && init.manual_trust_required);
    assert!(init.ca_fingerprint_sha256.is_some() && init.sans == vec!["127.0.0.1"]);
    let ca_pem = mgr.ca_certificate_pem().unwrap().unwrap();
    assert!(ca_pem.contains("BEGIN CERTIFICATE") && !ca_pem.contains("PRIVATE KEY"));
    {
        let settings = owner.lock().unwrap().client();
        let reader = settings.reader(Duration::from_secs(2)).unwrap();
        for k in KEYS {
            assert_eq!(reader.get_setting("default", k, None).unwrap(), None, "{k}");
        }
    }
    let json = std::fs::read_to_string(root.path().join("data/.pp-secrets/secrets.json")).unwrap();
    for k in &KEYS[..4] {
        assert!(json.contains(k), "{k}");
    }

    let mgr2 = LanTlsManager::new(secrets);
    let r_info = mgr2
        .ensure_per_install_ca(&[addr("127.0.0.1")])
        .unwrap()
        .info();
    assert_eq!(r_info.ca_fingerprint_sha256, init.ca_fingerprint_sha256);
    assert_eq!(r_info.leaf_fingerprint_sha256, init.leaf_fingerprint_sha256);

    let st = gw.lan_control().enable_https(LAN, handle).await.unwrap();
    let port = st.actual_port.unwrap();
    let lan_ip = format!("https://127.0.0.1:{port}");
    let creds = Some(json!({"email": "owner@example.com", "password": "password-1234"}));

    let lb = send(
        &local,
        "POST",
        "/auth/login",
        Some(&desktop_ck),
        creds.clone(),
    )
    .await;
    assert!(lb.status() == StatusCode::OK && !cookie(&lb).contains("; Secure"));
    assert!(!get_ok(None, None, &lan_ip).await);

    let bad = Peer {
        c: client(Some(&ca_pem), None),
        url: lan_ip.clone(),
        orig: "http://127.0.0.1".into(),
    };
    assert_eq!(
        bad.post("/auth/login", None, creds.clone()).await.status(),
        StatusCode::FORBIDDEN
    );
    let ip_p = Peer {
        c: client(Some(&ca_pem), None),
        url: lan_ip.clone(),
        orig: lan_ip,
    };
    let lan_login = ip_p.post("/auth/login", None, creds).await;
    assert!(lan_login.status() == StatusCode::OK && cookie(&lan_login).contains("; Secure"));
    let owner_lan = account(&lan_login);

    let renewed = mgr
        .renew_leaf(&[addr("127.0.0.1"), addr("bench.local")])
        .unwrap();
    assert_eq!(renewed.ca_fingerprint_sha256, init.ca_fingerprint_sha256);
    assert_ne!(
        renewed.leaf_fingerprint_sha256,
        init.leaf_fingerprint_sha256
    );
    assert_eq!(gw.lan_control().tls_info().as_ref(), Some(&renewed));

    let sock = SocketAddr::new(LOOPBACK, port);
    let url = format!("https://bench.local:{port}");
    let orig = format!("https://BENCH.LOCAL:{port}");
    let p = Peer {
        c: client(Some(&ca_pem), Some(("bench.local", sock))),
        url: url.clone(),
        orig,
    };
    let created = p.post("/auth/pairing-codes", Some(&owner_lan), None).await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let cj: Value = created.json().await.unwrap();
    assert!(
        cj["qr_url"]
            .as_str()
            .unwrap()
            .starts_with(&format!("{url}/login#pairing-code="))
    );

    let body = Some(json!({"code": cj["code"], "device_name": "Tablet"}));
    let redeemed = p.post("/auth/pairing-codes/redeem", None, body).await;
    assert!(redeemed.status() == StatusCode::OK && cookie(&redeemed).contains("; Secure"));
    let dev = account(&redeemed);
    assert_eq!(p.get("/auth/me", &dev).await, StatusCode::OK);
    let other_u = format!("https://other.local:{port}");
    assert!(!get_ok(Some(&ca_pem), Some(("other.local", sock)), &other_u).await);

    let out = p.post("/auth/logout", Some(&owner_lan), None).await;
    assert!(out.status() == StatusCode::OK && cookie(&out).contains("; Secure"));
    assert_eq!(
        send(&local, "GET", "/auth/me", Some(&owner_local), None)
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(p.get("/auth/me", &dev).await, StatusCode::OK);
    shutdown(gw, owner).await;
}

#[tokio::test]
async fn ticket_t_42_byo_certs_validate_persist_and_keep_active_on_error() {
    use LanTlsError::*;
    use LanTlsStoreError::{Store, Tls};
    let (mut gw, owner, root) = desktop().await;
    let _ = owner_session(&mut gw).await;
    let secrets = owner.lock().unwrap().secret_store();
    let mgr = LanTlsManager::new(secrets.clone());
    let init = mgr.ensure_per_install_ca(&[addr("127.0.0.1")]).unwrap();
    let (init_info, init_ca) = (init.info(), mgr.ca_certificate_pem().unwrap().unwrap());
    let st = gw.lan_control().enable_https(LAN, init).await.unwrap();
    let (port, sock) = (
        st.actual_port.unwrap(),
        SocketAddr::new(LOOPBACK, st.actual_port.unwrap()),
    );

    let (now, target) = (SystemTime::now(), [addr("127.0.0.1"), addr("nas.local")]);
    let byo_ca = generate_ca(now, CA_DAYS).unwrap();
    let mk = |ca: &GeneratedCert, s: &[LanAddress], at, d| {
        issue_leaf(&ca.cert_pem, ca.key_pem.expose(), s, at, d).unwrap()
    };
    let (valid, other) = (
        mk(&byo_ca, &target, now, LEAF_DAYS),
        mk(&byo_ca, &target, now, LEAF_DAYS),
    );
    let bad_san = mk(&byo_ca, &[addr("other.local")], now, LEAF_DAYS);
    let past = now - Duration::from_secs(60 * 86_400);
    let past_ca = generate_ca(past, 365).unwrap();
    let expired = mk(&past_ca, &target, past, 7);

    let bc = Some(byo_ca.cert_pem.as_str());
    assert!(matches!(
        byo_err(&mgr, &bad_san, &bad_san, bc, &target),
        Tls(SanMismatch { .. })
    ));
    assert!(matches!(
        byo_err(&mgr, &valid, &other, bc, &target),
        Tls(KeyCertificateMismatch)
    ));
    assert!(matches!(
        byo_err(&mgr, &expired, &expired, Some(&past_ca.cert_pem), &target),
        Tls(CertificateExpired)
    ));
    assert!(matches!(
        byo_err(&mgr, &valid, &valid, None, &target),
        Tls(InvalidCertificate(_))
    ));

    let sf = root.path().join("data/.pp-secrets/secrets.json");
    let bak = root.path().join("data/.pp-secrets/secrets.json.bak");
    std::fs::rename(&sf, &bak).unwrap();
    std::fs::create_dir_all(sf.join("blocker")).unwrap();
    assert!(matches!(
        byo_err(&mgr, &valid, &valid, bc, &target),
        Store(_)
    ));
    std::fs::remove_dir_all(&sf).unwrap();
    std::fs::rename(&bak, &sf).unwrap();
    assert_eq!(mgr.status().as_ref(), Some(&init_info));
    assert!(get_ok(Some(&init_ca), None, &format!("https://127.0.0.1:{port}")).await);

    let swapped = mgr
        .configure_byo(&valid.cert_pem, valid.key_pem.expose(), bc, &target)
        .unwrap();
    let info = swapped.info();
    assert!(info.mode == LanTlsMode::BringYourOwn && !info.manual_trust_required);
    assert_eq!(gw.lan_control().tls_info().as_ref(), Some(&info));
    assert!(!nas_ok(Some(&init_ca), port, sock).await && nas_ok(bc, port, sock).await);
    assert_eq!(
        LanTlsManager::new(secrets)
            .load_byo(&target)
            .unwrap()
            .info(),
        info
    );
    shutdown(gw, owner).await;
}
