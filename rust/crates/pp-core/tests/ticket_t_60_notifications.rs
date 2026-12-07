#![cfg(feature = "desktop_rebuild")]

use axum::{
    Router,
    body::Bytes,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::any,
};
use pp_core::{
    DesktopRebuild,
    notifications::{CheckedNotificationTransport, NotificationWorker},
    rebuild_api::{desktop_policy, product_router},
};
use pp_net::outbound::{Resolution, Resolver};
use pp_services::notifications::{
    DeliveryOutcome, NetworkPolicy, OutboundNotificationRequest, deliver_once, sign_webhook_payload,
};
use pp_storage::{
    Limits, WriterOwner,
    auth::Secret,
    notifications::{DeliveryState, EnqueueResult, NewWebhook, ReconcileAnswer, Settings},
    read_model::Credential,
};
use rusqlite::Connection;
use serde_json::Value;
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex, atomic::AtomicBool},
    time::Duration,
};
use tokio::net::TcpListener;

const WAIT: Duration = Duration::from_secs(5);

#[derive(Clone)]
struct Captured {
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

struct FixedResolver(Vec<IpAddr>);

impl Resolver for FixedResolver {
    fn resolve(&self, _: String) -> Resolution {
        let a = self.0.clone();
        Box::pin(async move { Ok(a) })
    }
}

fn cred() -> Credential {
    Credential::Session(Secret::new("read-fixture-secret".into()))
}

fn open_fixture() -> (tempfile::TempDir, WriterOwner) {
    let dir = pp_testkit::private_temp_dir(None).unwrap();
    std::fs::write(
        dir.path().join("print-partner.db"),
        include_bytes!("../../pp-storage/tests/fixtures/accepted-plan-node.db"),
    )
    .unwrap();
    let (owner, _) = WriterOwner::open(dir.path(), Limits::default()).unwrap();
    (dir, owner)
}

async fn spawn_receiver() -> (SocketAddr, Arc<Mutex<Vec<Captured>>>) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let log_ref = Arc::clone(&log);
    let app = Router::new().fallback(any(move |uri: axum::http::Uri, h: HeaderMap, b: Bytes| {
        let log = Arc::clone(&log_ref);
        async move {
            let headers = h
                .iter()
                .filter_map(|(k, v)| {
                    Some((k.as_str().to_ascii_lowercase(), v.to_str().ok()?.into()))
                })
                .collect();
            log.lock().unwrap().push(Captured {
                path: uri.path().into(),
                headers,
                body: b.to_vec(),
            });
            StatusCode::NO_CONTENT
        }
    }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, log)
}

#[tokio::test]
async fn simulated_webhook_delivery_persists_once_signs_hmac_and_redacts() {
    let (_dir, owner) = open_fixture();
    let (client, cancel, secret) = (
        owner.notifications(desktop_policy()).unwrap(),
        AtomicBool::new(false),
        "whsec-e2e-planted-123",
    );
    let (addr, captured) = spawn_receiver().await;
    client
        .set_settings(
            cred(),
            Settings {
                enabled: true,
                allow_private_targets: true,
            },
            &cancel,
            WAIT,
        )
        .unwrap();
    client
        .create_webhook(
            cred(),
            NewWebhook {
                url: format!("http://{addr}/hooks/pp?t=planted-q"),
                events: vec!["job.done".into()],
                secret: Some(Secret::new(secret.into())),
            },
            &cancel,
            WAIT,
        )
        .unwrap();
    assert_eq!(
        client
            .enqueue_event(
                cred(),
                "evt-1".into(),
                "job.done".into(),
                format!(r#"{{"leaked":"{secret}"}}"#),
                &cancel,
                WAIT
            )
            .unwrap(),
        EnqueueResult::Enqueued { created: 1 }
    );
    assert_eq!(
        client
            .enqueue_event(
                cred(),
                "evt-1".into(),
                "job.done".into(),
                "{}".into(),
                &cancel,
                WAIT
            )
            .unwrap(),
        EnqueueResult::Enqueued { created: 0 }
    );

    let worker = NotificationWorker::new(
        &owner,
        desktop_policy(),
        CheckedNotificationTransport::new().unwrap(),
    )
    .unwrap();
    assert!(worker.run_next().await.unwrap());
    assert!(!worker.run_next().await.unwrap());
    let reqs = captured.lock().unwrap().clone();
    assert_eq!((reqs.len(), reqs[0].path.as_str()), (1, "/hooks/pp"));
    let sig = reqs[0]
        .headers
        .iter()
        .find(|(k, _)| k == "x-printpartner-signature")
        .unwrap()
        .1
        .as_str();
    assert_eq!(sig, sign_webhook_payload(&reqs[0].body, secret).unwrap());
    let body_txt = String::from_utf8(reqs[0].body.clone()).unwrap();
    assert!(!body_txt.contains(secret) && !body_txt.contains("planted-q"));
    assert_eq!(
        client
            .list_deliveries(cred(), Some(DeliveryState::Delivered), &cancel, WAIT)
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn per_hop_redirects_strip_cross_origin_auth_and_block_ssrf_and_dns() {
    let (target_addr, target_log) = spawn_receiver().await;
    let redir_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let redir_a = redir_l.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(
            redir_l,
            Router::new().fallback(any(move || async move {
                (
                    StatusCode::TEMPORARY_REDIRECT,
                    [("location", format!("http://{target_addr}/hop2"))],
                )
                    .into_response()
            })),
        )
        .await;
    });

    let transport = CheckedNotificationTransport::new().unwrap();
    let out = deliver_once(
        &transport,
        OutboundNotificationRequest {
            url: format!("http://{redir_a}/hop1"),
            policy: NetworkPolicy::AllowPrivateLan,
            headers: vec![
                ("Authorization".into(), "Bearer sec".into()),
                ("X-PrintPartner-Signature".into(), "sha256=ab".into()),
                ("X-Trace".into(), "ok".into()),
            ],
            body: b"{}".to_vec(),
            timeout_ms: 2000,
            max_redirects: 3,
            sensitive_values: vec!["sec".into()],
        },
    )
    .await;
    assert_eq!(out, DeliveryOutcome::Delivered { status: 204 });
    let cap = target_log.lock().unwrap().clone();
    assert!(
        !cap[0]
            .headers
            .iter()
            .any(|(k, _)| k == "authorization" || k == "x-printpartner-signature")
    );
    assert!(
        cap[0]
            .headers
            .iter()
            .any(|(k, v)| k == "x-trace" && v == "ok")
    );

    let ssrf_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ssrf_a = ssrf_l.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(
            ssrf_l,
            Router::new().fallback(any(|| async {
                (
                    StatusCode::FOUND,
                    [("location", "http://169.254.169.254/latest")],
                )
                    .into_response()
            })),
        )
        .await;
    });
    assert!(matches!(
        deliver_once(
            &transport,
            OutboundNotificationRequest {
                url: format!("http://{ssrf_a}/s"),
                policy: NetworkPolicy::AllowPrivateLan,
                headers: vec![],
                body: vec![],
                timeout_ms: 2000,
                max_redirects: 3,
                sensitive_values: vec![]
            }
        )
        .await,
        DeliveryOutcome::Unreachable { .. }
    ));

    let dns_blocked =
        CheckedNotificationTransport::with_resolver(Arc::new(FixedResolver(vec![IpAddr::V4(
            Ipv4Addr::new(10, 0, 0, 8),
        )])))
        .unwrap();
    assert!(matches!(
        deliver_once(
            &dns_blocked,
            OutboundNotificationRequest {
                url: "http://rebind.invalid/h".into(),
                policy: NetworkPolicy::PublicOnly,
                headers: vec![],
                body: vec![],
                timeout_ms: 2000,
                max_redirects: 3,
                sensitive_values: vec![]
            }
        )
        .await,
        DeliveryOutcome::Unreachable { .. }
    ));
}

#[tokio::test]
async fn timeout_restart_no_retry_and_home_assistant_printer_separation() {
    let hang_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hang_a = hang_l.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(
            hang_l,
            Router::new().fallback(any(|| async {
                tokio::time::sleep(Duration::from_millis(600)).await;
                StatusCode::NO_CONTENT
            })),
        )
        .await;
    });
    let transport = CheckedNotificationTransport::new().unwrap();
    assert!(matches!(
        deliver_once(
            &transport,
            OutboundNotificationRequest {
                url: format!("http://{hang_a}/slow"),
                policy: NetworkPolicy::AllowPrivateLan,
                headers: vec![],
                body: b"{}".to_vec(),
                timeout_ms: 150,
                max_redirects: 0,
                sensitive_values: vec![]
            }
        )
        .await,
        DeliveryOutcome::Ambiguous { .. }
    ));

    let (dir, owner) = open_fixture();
    let (client, cancel) = (
        owner.notifications(desktop_policy()).unwrap(),
        AtomicBool::new(false),
    );
    client
        .set_settings(
            cred(),
            Settings {
                enabled: true,
                allow_private_targets: true,
            },
            &cancel,
            WAIT,
        )
        .unwrap();
    client
        .create_webhook(
            cred(),
            NewWebhook {
                url: format!("http://{hang_a}/slow"),
                events: vec!["job.error".into()],
                secret: None,
            },
            &cancel,
            WAIT,
        )
        .unwrap();
    client
        .enqueue_event(
            cred(),
            "evt-crash".into(),
            "job.error".into(),
            "{}".into(),
            &cancel,
            WAIT,
        )
        .unwrap();
    let claimed = client.claim_next_pending(&cancel, WAIT).unwrap().unwrap();
    owner.shutdown().unwrap();

    let (reopened, _) = WriterOwner::open(dir.path(), Limits::default()).unwrap();
    let client2 = reopened.notifications(desktop_policy()).unwrap();
    let worker = NotificationWorker::new(&reopened, desktop_policy(), transport).unwrap();
    assert!(!worker.run_next().await.unwrap());
    let unk = client2
        .list_deliveries(cred(), Some(DeliveryState::Unknown), &cancel, WAIT)
        .unwrap();
    assert_eq!(
        (unk.len(), unk[0].id, unk[0].last_error.as_deref()),
        (1, claimed.id, Some("interrupted"))
    );
    client2
        .reconcile(cred(), claimed.id, ReconcileAnswer::Dismiss, &cancel, WAIT)
        .unwrap();
    reopened.shutdown().unwrap();

    let (dir_ha, owner_ha) = open_fixture();
    owner_ha.shutdown().unwrap();
    let (ha_addr, ha_log) = spawn_receiver().await;
    let hook_id = "ha_planted_webhook_id";
    Connection::open(dir_ha.path().join("print-partner.db")).unwrap().execute(
        "INSERT OR REPLACE INTO app_settings(tenant_id,key,value) VALUES('default','integrations',?1)",
        [serde_json::json!([{"id":"ha-1","type":"home_assistant","enabled":true,"config":{"base_url":format!("http://{ha_addr}"),"webhook_id":hook_id}}]).to_string()],
    ).unwrap();
    let (owner_ha, _) = WriterOwner::open(dir_ha.path(), Limits::default()).unwrap();
    let client_ha = owner_ha.notifications(desktop_policy()).unwrap();
    client_ha
        .set_settings(
            cred(),
            Settings {
                enabled: true,
                allow_private_targets: true,
            },
            &cancel,
            WAIT,
        )
        .unwrap();
    client_ha
        .enqueue_event(
            cred(),
            "evt-ha".into(),
            "print.verified".into(),
            format!(r#"{{"hook":"{hook_id}"}}"#),
            &cancel,
            WAIT,
        )
        .unwrap();
    assert!(
        NotificationWorker::new(
            &owner_ha,
            desktop_policy(),
            CheckedNotificationTransport::new().unwrap()
        )
        .unwrap()
        .run_next()
        .await
        .unwrap()
    );
    let cap = ha_log.lock().unwrap().clone();
    let body: Value = serde_json::from_slice(&cap[0].body).unwrap();
    assert_eq!(
        (
            cap[0].path.as_str(),
            &body["channel"],
            &body["printer_send"]
        ),
        (
            format!("/api/webhook/{hook_id}").as_str(),
            &serde_json::json!("outbound_notification"),
            &serde_json::json!(false)
        )
    );
    assert!(!String::from_utf8_lossy(&cap[0].body).contains(hook_id));
    owner_ha.shutdown().unwrap();
    let sends: i64 = Connection::open(dir_ha.path().join("print-partner.db"))
        .unwrap()
        .query_row("SELECT COUNT(*) FROM printer_send_queue", [], |r| r.get(0))
        .unwrap();
    assert_eq!(sends, 0);
}

#[tokio::test]
async fn product_router_mounts_notification_routes() {
    let dir = pp_testkit::private_temp_dir(None).unwrap();
    let (owner, _) = WriterOwner::open(dir.path(), Limits::default()).unwrap();
    let owner = Arc::new(Mutex::new(owner));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let router = product_router(
        DesktopRebuild::from_value(Some("1")),
        Arc::clone(&owner),
        &origin,
        None,
    )
    .unwrap()
    .unwrap();
    let mut server = pp_api::serving::Serving::start(listener, router);
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    let unauth = http
        .get(format!("{origin}/api/v2/notifications/settings"))
        .header("Origin", &origin)
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    let registered = http
        .post(format!("{origin}/auth/register"))
        .header("Origin", &origin)
        .json(&serde_json::json!({"email": "notify@example.com", "password": "password-1234"}))
        .send()
        .await
        .unwrap();
    assert_eq!(registered.status(), StatusCode::OK);
    let cookie = registered.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    let settings = http
        .get(format!("{origin}/api/v2/notifications/settings"))
        .header("Origin", &origin)
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(settings.status(), StatusCode::OK);
    let body: Value = settings.json().await.unwrap();
    assert_eq!(
        body,
        serde_json::json!({"enabled": false, "allow_private_targets": false})
    );

    server.stop().await.unwrap();
    let owner = Arc::into_inner(owner).unwrap().into_inner().unwrap();
    owner.shutdown().unwrap();
}
