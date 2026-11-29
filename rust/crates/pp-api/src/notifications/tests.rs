use super::*;
use axum::{
    body::{Body, to_bytes},
    http::{Method, Request},
};
use pp_services::notifications::TransportFailureKind;
use pp_storage::{
    Limits, WriterOwner,
    auth::{AuthPolicy, FirstUserTenant, RegistrationPolicy, SessionTenantPolicy},
    notifications::DeliveryEnd,
};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::sync::Mutex;
use tower::ServiceExt;

const ORIGIN: &str = "http://127.0.0.1:4173";
const HOST: &str = "127.0.0.1:4173";
const COOKIE: &str = "pp_session=read-fixture-secret";
const WAIT: std::time::Duration = std::time::Duration::from_secs(5);

struct MockSender {
    outcome: Mutex<DeliveryOutcome>,
    calls: Mutex<usize>,
}
impl MockSender {
    fn new(outcome: DeliveryOutcome) -> Self {
        Self {
            outcome: Mutex::new(outcome),
            calls: Mutex::new(0),
        }
    }
}
impl NotificationSender for MockSender {
    fn deliver(
        &self,
        _req: OutboundNotificationRequest,
    ) -> Pin<Box<dyn Future<Output = DeliveryOutcome> + Send>> {
        *self.calls.lock().unwrap() += 1;
        let out = self.outcome.lock().unwrap().clone();
        Box::pin(async move { out })
    }
}

fn policy() -> AuthPolicy {
    AuthPolicy {
        registration: RegistrationPolicy::FirstAccountOnly,
        session_tenant: SessionTenantPolicy::SingleAccountDefault,
        first_user: FirstUserTenant::NewUser,
    }
}

fn open_app(
    flag: Option<&str>,
    sender: Arc<dyn NotificationSender>,
) -> (tempfile::TempDir, WriterOwner, NotificationsClient, Router) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("print-partner.db"),
        include_bytes!("../../../pp-storage/tests/fixtures/accepted-plan-node.db"),
    )
    .unwrap();
    let (owner, _) = WriterOwner::open(dir.path(), Limits::default()).unwrap();
    let client = owner.notifications(policy()).unwrap();
    let config = AcceptedHttpConfig::from_startup(ORIGIN, "default", flag).unwrap();
    let router = notifications_router(config, client.clone(), sender);
    (dir, owner, client, router)
}

async fn send(
    router: &Router,
    method: Method,
    path: &str,
    body: Option<Value>,
    auth: bool,
) -> (u16, Value) {
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from((
            [127, 0, 0, 1],
            40000,
        ))))
        .header("host", HOST)
        .header("origin", ORIGIN);
    if auth {
        b = b.header("cookie", COOKIE);
    }
    let bytes = if let Some(j) = body {
        b = b.header("content-type", "application/json");
        serde_json::to_vec(&j).unwrap()
    } else {
        Vec::new()
    };
    let resp = router
        .clone()
        .oneshot(b.body(Body::from(bytes)).unwrap())
        .await
        .unwrap();
    let status = resp.status().as_u16();
    let raw = to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    let parsed = if raw.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&raw)
            .unwrap_or_else(|_| json!({"raw": String::from_utf8_lossy(&raw).into_owned()}))
    };
    (status, parsed)
}

#[tokio::test]
async fn flag_off_unauth_and_webhook_crud_redaction() {
    let sender = Arc::new(MockSender::new(DeliveryOutcome::Delivered { status: 204 }));
    let (_d0, _o0, _c0, off) = open_app(None, sender.clone());
    assert_eq!(
        send(
            &off,
            Method::GET,
            "/api/v2/notifications/settings",
            None,
            true
        )
        .await
        .0,
        404
    );

    let (_d, _o, _c, router) = open_app(Some("1"), sender);
    assert_eq!(
        send(
            &router,
            Method::GET,
            "/api/v2/notifications/settings",
            None,
            false
        )
        .await
        .0,
        401
    );
    let (st, s) = send(
        &router,
        Method::GET,
        "/api/v2/notifications/settings",
        None,
        true,
    )
    .await;
    assert_eq!(
        (st, s),
        (
            200,
            json!({"enabled": false, "allow_private_targets": false})
        )
    );

    let (bad1, b1) = send(
        &router,
        Method::POST,
        "/api/v2/notifications/webhooks",
        Some(
            json!({"url":"http://127.0.0.1:8080/h","events":["job.done"],"secret":"whsec-planted"}),
        ),
        true,
    )
    .await;
    assert_eq!(bad1, 400);
    assert!(!b1.to_string().contains("whsec-planted"));
    assert_eq!(
        send(
            &router,
            Method::POST,
            "/webhooks",
            Some(json!({"url":"https://u:p@example.com/h","events":["job.done"]})),
            true
        )
        .await
        .0,
        400
    );
    assert_eq!(
        send(
            &router,
            Method::POST,
            "/api/v1/webhooks",
            Some(json!({"url":"https://hooks.example.com/h","events":["bogus"]})),
            true
        )
        .await
        .0,
        400
    );
    let (bad_sec_st, bad_sec_body) = send(
        &router,
        Method::POST,
        "/api/v2/notifications/webhooks",
        Some(json!({"url":"https://hooks.example.com/h","events":["job.done"],"secret":"bad\nsecret-planted"})),
        true,
    )
    .await;
    assert_eq!(bad_sec_st, 400);
    assert!(!bad_sec_body.to_string().contains("secret-planted"));

    let (c_st, c_body) = send(&router, Method::POST, "/api/v2/notifications/webhooks", Some(json!({"url":"https://hooks.example.com/n?t=planted-q","events":["job.done"],"secret":"whsec-planted-api"})), true).await;
    assert_eq!(c_st, 201);
    assert_eq!(
        c_body["webhook"]["url"],
        "https://hooks.example.com/[REDACTED]"
    );
    assert_eq!(c_body["webhook"]["has_secret"], true);
    assert!(!c_body.to_string().contains("whsec-planted-api"));
    assert!(!c_body.to_string().contains("planted-q"));
    let id = c_body["webhook"]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        send(&router, Method::GET, "/webhooks", None, true).await.1["webhooks"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        send(
            &router,
            Method::DELETE,
            &format!("/api/v1/webhooks/{id}"),
            None,
            true
        )
        .await
        .0,
        200
    );
    assert_eq!(
        send(
            &router,
            Method::GET,
            "/api/v2/notifications/webhooks",
            None,
            true
        )
        .await
        .1["webhooks"],
        json!([])
    );
}

#[tokio::test]
async fn discord_test_opt_in_redaction_and_delivery_reconcile() {
    let sender = Arc::new(MockSender::new(DeliveryOutcome::Delivered { status: 204 }));
    let (dir, owner, client, router) = open_app(Some("1"), sender.clone());
    assert_eq!(
        send(
            &router,
            Method::POST,
            "/settings/discord-notify/test",
            None,
            true
        )
        .await
        .0,
        409
    );
    assert_eq!(*sender.calls.lock().unwrap(), 0);

    assert_eq!(
        send(
            &router,
            Method::PUT,
            "/api/v2/notifications/settings",
            Some(json!({"enabled": true, "allow_private_targets": false})),
            true
        )
        .await
        .0,
        200
    );
    let cred = || {
        pp_storage::read_model::Credential::Session(pp_storage::auth::Secret::new(
            "read-fixture-secret".into(),
        ))
    };
    let cancel = std::sync::atomic::AtomicBool::new(false);
    client
        .create_webhook(
            cred(),
            NewWebhook {
                url: "https://hooks.example.com/e".into(),
                events: vec!["job.done".into()],
                secret: None,
            },
            &cancel,
            WAIT,
        )
        .unwrap();
    client
        .enqueue_event(
            cred(),
            "evt-api-1".into(),
            "job.done".into(),
            "{}".into(),
            &cancel,
            WAIT,
        )
        .unwrap();
    let claimed = client.claim_next_pending(&cancel, WAIT).unwrap().unwrap();
    client
        .finish_delivery(
            claimed.id,
            DeliveryEnd::Unknown {
                error: "timed out".into(),
            },
            &cancel,
            WAIT,
        )
        .unwrap();

    assert_eq!(
        send(
            &router,
            Method::GET,
            "/api/v2/notifications/deliveries?state=unknown",
            None,
            true
        )
        .await
        .1["deliveries"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let (r_st, r_b) = send(
        &router,
        Method::POST,
        &format!("/api/v2/notifications/deliveries/{}/reconcile", claimed.id),
        Some(json!({"answer":"mark_delivered"})),
        true,
    )
    .await;
    assert_eq!(
        (r_st, &r_b["delivery"]["state"]),
        (200, &json!("delivered"))
    );
    assert_eq!(
        send(
            &router,
            Method::POST,
            "/api/v2/notifications/deliveries/bad/reconcile",
            Some(json!({"answer":"retry"})),
            true
        )
        .await
        .0,
        404
    );
    drop(client);
    drop(owner);

    let discord_url = "https://discord.com/api/webhooks/998877/planted-discord-secret-token";
    Connection::open(dir.path().join("print-partner.db")).unwrap()
        .execute("INSERT OR REPLACE INTO app_settings(tenant_id,key,value) VALUES('default','discord_notify_webhook_url',?1)", [discord_url]).unwrap();
    let (owner2, _) = WriterOwner::open(dir.path(), Limits::default()).unwrap();
    let router2 = notifications_router(
        AcceptedHttpConfig::from_startup(ORIGIN, "default", Some("1")).unwrap(),
        owner2.notifications(policy()).unwrap(),
        sender.clone(),
    );

    let (ok_st, ok_b) = send(
        &router2,
        Method::POST,
        "/settings/discord-notify/test",
        None,
        true,
    )
    .await;
    assert_eq!(
        (ok_st, &ok_b["ok"], &ok_b["url"]),
        (200, &json!(true), &json!("https://discord.com/[REDACTED]"))
    );
    *sender.outcome.lock().unwrap() = pp_services::notifications::classify_transport_failure(
        TransportFailureKind::AfterWrite,
        &format!("timeout {discord_url}"),
        &[discord_url],
    );
    let (err_st, err_b) = send(
        &router2,
        Method::POST,
        "/api/v2/notifications/discord/test",
        None,
        true,
    )
    .await;
    assert_eq!(err_st, 502);
    assert!(!err_b.to_string().contains("planted-discord-secret-token"));
}

#[test]
fn storage_errors_map_to_expected_problem_codes() {
    let cases = [
        (
            NotificationStorageError::WebhookNotFound,
            404,
            code::WEBHOOK_NOT_FOUND,
        ),
        (
            NotificationStorageError::WebhookLimitReached,
            409,
            code::WEBHOOK_LIMIT,
        ),
        (
            NotificationStorageError::DeliveryNotFound,
            404,
            code::DELIVERY_NOT_FOUND,
        ),
        (
            NotificationStorageError::DeliveryStateConflict,
            409,
            code::DELIVERY_STATE,
        ),
        (
            NotificationStorageError::InvalidInput("bad"),
            400,
            code::INVALID_NOTIFICATION,
        ),
        (
            NotificationStorageError::StoredRowInvalid {
                id: "secret-row-id".into(),
            },
            500,
            code::NOTIFICATION_UNREADABLE,
        ),
    ];
    for (err, status, expected_code) in cases {
        let p = err.to_problem();
        assert_eq!(p.status, status);
        assert_eq!(p.code.as_deref(), Some(expected_code));
        assert!(!p.detail.as_deref().unwrap_or("").contains("secret-row-id"));
    }
}
