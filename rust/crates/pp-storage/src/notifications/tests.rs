use super::*;
use crate::{
    Limits, WriterOwner,
    auth::{AuthPolicy, FirstUserTenant, RegistrationPolicy, Secret, SessionTenantPolicy},
    read_model::Credential,
    write::test_support::{WAIT, first_session, opened},
};
use rusqlite::Connection;
use std::sync::atomic::AtomicBool;

const DESKTOP_POLICY: AuthPolicy = AuthPolicy {
    registration: RegistrationPolicy::FirstAccountOnly,
    session_tenant: SessionTenantPolicy::SingleAccountDefault,
    first_user: FirstUserTenant::NewUser,
};

fn cred(session: &str) -> Credential {
    Credential::Session(Secret::new(session.to_owned()))
}
fn client(owner: &WriterOwner) -> NotificationsClient {
    owner.notifications(DESKTOP_POLICY).unwrap()
}

#[test]
fn defaults_off_single_persistence_and_target_filtering() {
    let (dir, owner) = opened(Limits::default());
    let s = first_session(&owner);
    let n = client(&owner);
    let c = AtomicBool::new(false);

    assert_eq!(
        n.settings(cred(&s), &c, WAIT).unwrap(),
        Settings {
            enabled: false,
            allow_private_targets: false
        }
    );
    let wh = n
        .create_webhook(
            cred(&s),
            NewWebhook {
                url: "https://hooks.example.com/done".into(),
                events: vec!["job.done".into()],
                secret: Some(Secret::new("whsec-1".into())),
            },
            &c,
            WAIT,
        )
        .unwrap();
    assert_eq!(
        n.enqueue_event(
            cred(&s),
            "evt-off".into(),
            "job.done".into(),
            "{}".into(),
            &c,
            WAIT
        )
        .unwrap(),
        EnqueueResult::Disabled
    );
    assert!(
        n.list_deliveries(cred(&s), None, &c, WAIT)
            .unwrap()
            .is_empty()
    );

    n.set_settings(
        cred(&s),
        Settings {
            enabled: true,
            allow_private_targets: false,
        },
        &c,
        WAIT,
    )
    .unwrap();
    n.create_webhook(
        cred(&s),
        NewWebhook {
            url: "https://hooks.example.com/err".into(),
            events: vec!["job.error".into()],
            secret: None,
        },
        &c,
        WAIT,
    )
    .unwrap();
    owner.shutdown().unwrap();

    Connection::open(dir.path().join("print-partner.db")).unwrap().execute_batch(
        "INSERT INTO app_settings(tenant_id,key,value) VALUES ('default','discord_notify_webhook_url','https://discord.com/api/webhooks/12/tok'),('default','discord_notify_on_sync','1');",
    ).unwrap();
    let (owner, _) = WriterOwner::open(dir.path(), Limits::default()).unwrap();
    let n = client(&owner);
    assert_eq!(
        n.enqueue_event(
            cred(&s),
            "evt-1".into(),
            "job.done".into(),
            "{}".into(),
            &c,
            WAIT
        )
        .unwrap(),
        EnqueueResult::Enqueued { created: 1 }
    );
    assert_eq!(
        n.enqueue_event(
            cred(&s),
            "evt-1".into(),
            "job.done".into(),
            "{}".into(),
            &c,
            WAIT
        )
        .unwrap(),
        EnqueueResult::Enqueued { created: 0 }
    );
    assert_eq!(
        n.enqueue_event(
            cred(&s),
            "evt-2".into(),
            "source.synced".into(),
            "{}".into(),
            &c,
            WAIT
        )
        .unwrap(),
        EnqueueResult::Enqueued { created: 1 }
    );

    let rows = n.list_deliveries(cred(&s), None, &c, WAIT).unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().any(|d| d.event_key == "evt-1"
        && d.target_kind == TargetKind::Webhook
        && d.target_id == wh.id));
    assert!(
        rows.iter()
            .any(|d| d.event_key == "evt-2" && d.target_kind == TargetKind::Discord)
    );
}

#[test]
fn webhook_crud_redacts_secrets_and_delete_works() {
    let (_dir, owner) = opened(Limits::default());
    let (s, n, c) = (
        first_session(&owner),
        client(&owner),
        AtomicBool::new(false),
    );
    let created = n
        .create_webhook(
            cred(&s),
            NewWebhook {
                url: "https://alice:planted-pass@hooks.example.com/h?tok=planted-q".into(),
                events: vec!["job.done".into()],
                secret: Some(Secret::new("whsec-planted-hmac".into())),
            },
            &c,
            WAIT,
        )
        .unwrap();
    assert_eq!(created.url, "https://hooks.example.com/h");
    assert!(created.has_secret);
    let dbg = format!("{created:?}");
    for leaked in ["planted-pass", "planted-q", "whsec-planted-hmac"] {
        assert!(!dbg.contains(leaked));
    }
    assert_eq!(
        n.list_webhooks(cred(&s), &c, WAIT).unwrap(),
        vec![created.clone()]
    );
    n.delete_webhook(cred(&s), created.id.clone(), &c, WAIT)
        .unwrap();
    assert!(matches!(
        n.delete_webhook(cred(&s), created.id, &c, WAIT),
        Err(NotificationStorageError::WebhookNotFound)
    ));
}

#[test]
fn restart_marks_sending_unknown_reconcile_and_ha_target() {
    let (dir, owner) = opened(Limits::default());
    owner.shutdown().unwrap();
    Connection::open(dir.path().join("print-partner.db")).unwrap().execute(
        "INSERT INTO app_settings(tenant_id,key,value) VALUES('default', ?1, ?2)",
        rusqlite::params![INTEGRATIONS_KEY, r#"[{"id":"ha-1","type":"home_assistant","enabled":true,"config":{"base_url":"http://homeassistant.local:8123","webhook_id":"pp_hook_1"}}]"#],
    ).unwrap();

    let (owner, _) = WriterOwner::open(dir.path(), Limits::default()).unwrap();
    let (s, n, c) = (
        first_session(&owner),
        client(&owner),
        AtomicBool::new(false),
    );
    n.set_settings(
        cred(&s),
        Settings {
            enabled: true,
            allow_private_targets: true,
        },
        &c,
        WAIT,
    )
    .unwrap();
    n.enqueue_event(
        cred(&s),
        "evt-ha".into(),
        "job.done".into(),
        "{}".into(),
        &c,
        WAIT,
    )
    .unwrap();
    let claimed = n.claim_next_pending(&c, WAIT).unwrap().unwrap();
    assert!(
        matches!(claimed.target, ClaimedTarget::HomeAssistant { ref webhook_id, .. } if webhook_id == "pp_hook_1")
    );
    owner.shutdown().unwrap();

    let (reopened, _) = WriterOwner::open(dir.path(), Limits::default()).unwrap();
    let n2 = client(&reopened);
    assert!(
        n2.claim_next_pending(&c, WAIT).unwrap().is_none(),
        "interrupted row must not auto-retry"
    );
    let rows = n2
        .list_deliveries(cred(&s), Some(DeliveryState::Unknown), &c, WAIT)
        .unwrap();
    assert_eq!(
        (rows.len(), rows[0].attempts, rows[0].last_error.as_deref()),
        (1, 1, Some("interrupted"))
    );

    let retried = n2
        .reconcile(cred(&s), rows[0].id, ReconcileAnswer::Retry, &c, WAIT)
        .unwrap();
    assert_eq!(retried.state, DeliveryState::Pending);
    let again = n2.claim_next_pending(&c, WAIT).unwrap().unwrap();
    assert!(
        n2.finish_delivery(again.id, DeliveryEnd::Delivered, &c, WAIT)
            .unwrap()
    );
    assert!(matches!(
        n2.reconcile(cred(&s), retried.id, ReconcileAnswer::Retry, &c, WAIT),
        Err(NotificationStorageError::DeliveryStateConflict)
    ));
}

#[test]
fn invalid_payload_deleted_target_skip_and_settings_ownership() {
    let (_dir, owner) = opened(Limits::default());
    let (s, n, c) = (
        first_session(&owner),
        client(&owner),
        AtomicBool::new(false),
    );
    n.set_settings(
        cred(&s),
        Settings {
            enabled: true,
            allow_private_targets: false,
        },
        &c,
        WAIT,
    )
    .unwrap();

    assert!(matches!(
        n.enqueue_event(
            cred(&s),
            "evt-bad".into(),
            "job.done".into(),
            "{not-json".into(),
            &c,
            WAIT,
        ),
        Err(NotificationStorageError::InvalidInput(_))
    ));

    for key in crate::NOTIFICATION_SETTINGS {
        let err = owner
            .client()
            .submit(
                crate::SettingCommand::Set(crate::Setting {
                    tenant: "default".into(),
                    key: key.into(),
                    value: "1".into(),
                }),
                &c,
                WAIT,
            )
            .unwrap_err();
        assert!(err.to_string().contains("owned by notifications"));
    }

    let gone = n
        .create_webhook(
            cred(&s),
            NewWebhook {
                url: "https://hooks.example.com/gone".into(),
                events: vec!["job.done".into()],
                secret: None,
            },
            &c,
            WAIT,
        )
        .unwrap();
    let _active = n
        .create_webhook(
            cred(&s),
            NewWebhook {
                url: "https://hooks.example.com/active".into(),
                events: vec!["job.error".into()],
                secret: None,
            },
            &c,
            WAIT,
        )
        .unwrap();
    n.enqueue_event(
        cred(&s),
        "evt-gone".into(),
        "job.done".into(),
        "{}".into(),
        &c,
        WAIT,
    )
    .unwrap();
    n.delete_webhook(cred(&s), gone.id.clone(), &c, WAIT)
        .unwrap();
    n.enqueue_event(
        cred(&s),
        "evt-active".into(),
        "job.error".into(),
        "{}".into(),
        &c,
        WAIT,
    )
    .unwrap();

    let claimed = n.claim_next_pending(&c, WAIT).unwrap().unwrap();
    assert!(matches!(
        claimed.target,
        ClaimedTarget::Webhook { ref url, .. } if url == "https://hooks.example.com/active"
    ));
    let failed = n
        .list_deliveries(cred(&s), Some(DeliveryState::Failed), &c, WAIT)
        .unwrap();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].target_id, gone.id);
    assert!(
        n.finish_delivery(claimed.id, DeliveryEnd::Delivered, &c, WAIT)
            .unwrap()
    );
}
