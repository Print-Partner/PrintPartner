#![cfg(feature = "desktop_rebuild")]

use hmac::{Hmac, Mac};
use pp_services::notifications::{
    AutomationPurpose, DeliveryOutcome, DiscordSourceEvent, NetworkPolicy, NotificationEvent,
    NotificationTransport, OutboundNotificationRequest, REDACTED, TransportFailureKind,
    TransportResponse, ValidationError, build_discord_payload, build_home_assistant_payload,
    build_webhook_payload, deliver_once, redact_text, redact_url, sign_webhook_payload,
    validate_discord_webhook_url, validate_home_assistant_target, validate_secret,
    validate_webhook_url,
};
use serde_json::json;
use sha2::Sha256;
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

struct RecordingTransport {
    calls: Arc<AtomicUsize>,
    response: TransportResponse,
}

impl NotificationTransport for RecordingTransport {
    fn send(
        &self,
        _req: OutboundNotificationRequest,
    ) -> Pin<Box<dyn Future<Output = TransportResponse> + Send>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let resp = self.response.clone();
        Box::pin(async move { resp })
    }
}

#[test]
fn webhook_discord_and_home_assistant_validation_enforce_policy_and_credentials() {
    assert!(validate_webhook_url("https://hooks.example.com/events", false).is_ok());
    for u in [
        "http://127.0.0.1:8080/h",
        "http://[::1]:8080/h",
        "http://[::ffff:127.0.0.1]/h",
        "http://10.0.0.15/h",
        "http://172.16.0.4/h",
        "http://192.168.1.50:8123/h",
    ] {
        assert_eq!(
            validate_webhook_url(u, false),
            Err(ValidationError::PrivateTargetDenied)
        );
        assert!(validate_webhook_url(u, true).is_ok());
    }
    for bad in [
        "http://169.254.169.254/latest",
        "http://[fe80::1]/m",
        "http://[fd00:ec2::254]/m",
        "http://[2001:db8::1]/m",
        "http://0.0.0.0/h",
        "http://224.0.0.1/h",
        "http://240.0.0.1/h",
        "http://192.31.196.1/h",
    ] {
        assert_eq!(
            validate_webhook_url(bad, false),
            Err(ValidationError::ProhibitedAddress)
        );
        assert_eq!(
            validate_webhook_url(bad, true),
            Err(ValidationError::ProhibitedAddress)
        );
    }
    assert_eq!(
        validate_webhook_url("https://u:p@hooks.example.com/h", true),
        Err(ValidationError::HasCredentials)
    );
    assert_eq!(
        validate_webhook_url("ftp://hooks.example.com/h", true),
        Err(ValidationError::InvalidUrl("url"))
    );
    assert_eq!(validate_secret(Some("   ")).unwrap(), None);
    assert!(validate_secret(Some("whsec-valid")).unwrap().is_some());
    assert_eq!(
        validate_secret(Some("bad\nsecret")),
        Err(ValidationError::InvalidSecret)
    );

    assert!(
        validate_discord_webhook_url("https://discord.com/api/webhooks/123456/fake-token").is_ok()
    );
    for bad in [
        "http://discord.com/api/webhooks/1/t",
        "https://evil.invalid/api/webhooks/1/t",
        "https://discord.com/api/webhooks/abc/t",
        "https://discord.com/api/webhooks/1/t?w=1",
    ] {
        assert_eq!(
            validate_discord_webhook_url(bad),
            Err(ValidationError::InvalidDiscordWebhook)
        );
    }
    let ha =
        validate_home_assistant_target("http://homeassistant.local:8123/", "pp_notify_1").unwrap();
    assert_eq!(
        ha.webhook_url.as_str(),
        "http://homeassistant.local:8123/api/webhook/pp_notify_1"
    );
    assert_eq!(ha.purpose, AutomationPurpose::OutboundNotification);
    for (id, err) in [
        ("", ValidationError::Empty("webhook_id")),
        ("a/b", ValidationError::InvalidHomeAssistantWebhookId),
        ("id?x=1", ValidationError::InvalidHomeAssistantWebhookId),
    ] {
        assert_eq!(
            validate_home_assistant_target("http://homeassistant.local:8123", id).unwrap_err(),
            err
        );
    }
}

#[test]
fn hmac_signature_and_planted_secret_redaction_hold_across_payloads() {
    let secret = "whsec-planted-secret-42";
    let discord_url = "https://discord.com/api/webhooks/12345/planted-discord-token";
    let ha_id = "ha_planted_webhook_id";
    let body = br#"{"event":"job.done"}"#;
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(body);
    assert_eq!(
        sign_webhook_payload(body, secret).unwrap(),
        format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
    );
    assert_eq!(
        redact_url("https://alice:planted-pass@hooks.example.com/path?token=q"),
        "https://hooks.example.com/[REDACTED]"
    );
    assert_eq!(redact_url(discord_url), "https://discord.com/[REDACTED]");

    let secrets = [
        secret,
        discord_url,
        "planted-discord-token",
        ha_id,
        "planted-git-pat",
    ];
    let raw = json!({
        "job_id": 7,
        "secret": secret,
        "note": format!("calling {discord_url} {ha_id}"),
        "nested": { "authorization": format!("Bearer {secret}"), "webhook_url": discord_url }
    });
    let wh = serde_json::to_string(&build_webhook_payload(
        NotificationEvent::JobDone,
        &raw,
        &secrets,
    ))
    .unwrap();
    let ha = build_home_assistant_payload(NotificationEvent::PrintVerified, &raw, &secrets);
    assert_eq!(ha["channel"], "outbound_notification");
    assert_eq!(ha["printer_send"], false);
    let ha_s = serde_json::to_string(&ha).unwrap();
    let dc_fail = serde_json::to_string(&build_discord_payload(
        NotificationEvent::SourceSyncFailed,
        &DiscordSourceEvent {
            source_name: "Trident".into(),
            source_url: "https://u:planted-git-pat@github.com/o/r".into(),
            branch: "main".into(),
            commit_sha: None,
            previous_sha: None,
            stl_count: Some(12),
            error: Some(format!("POST {discord_url} failed with {secret}")),
        },
        &secrets,
    ))
    .unwrap();
    let dc_updated = build_discord_payload(
        NotificationEvent::SourceUpdated,
        &DiscordSourceEvent {
            source_name: "Trident".into(),
            source_url: "https://github.com/o/r".into(),
            branch: "main".into(),
            commit_sha: Some("abcdef1234567".into()),
            previous_sha: Some("1234567890abc".into()),
            stl_count: Some(12),
            error: None,
        },
        &secrets,
    );
    let dc_desc = dc_updated["embeds"][0]["description"].as_str().unwrap();
    assert!(dc_desc.contains("12 STLs"));
    assert!(dc_desc.contains("1234567…abcdef1"));
    for text in [
        &wh,
        &ha_s,
        &dc_fail,
        &redact_text(&format!("err {discord_url}"), &secrets),
    ] {
        for planted in secrets {
            assert!(!text.contains(planted), "leaked {planted}: {text}");
        }
        assert!(text.contains(REDACTED));
    }
}

#[tokio::test]
async fn deliver_once_classifies_outcomes_and_never_retries_ambiguous_failures() {
    let secret = "whsec-planted-delivery-secret";
    let mk_req = || OutboundNotificationRequest {
        url: "https://hooks.example.com/notify".into(),
        policy: NetworkPolicy::PublicOnly,
        headers: vec![],
        body: br#"{"event":"job.done"}"#.to_vec(),
        timeout_ms: 1000,
        max_redirects: 5,
        sensitive_values: vec![secret.into()],
    };
    for (resp, expected) in [
        (
            TransportResponse::Http {
                status: 204,
                body_excerpt: String::new(),
            },
            DeliveryOutcome::Delivered { status: 204 },
        ),
        (
            TransportResponse::Http {
                status: 410,
                body_excerpt: format!("gone {secret}"),
            },
            DeliveryOutcome::Refused {
                status: 410,
                permanent: true,
                detail: "Remote endpoint returned HTTP 410: gone [REDACTED]".into(),
            },
        ),
        (
            TransportResponse::Http {
                status: 503,
                body_excerpt: "busy".into(),
            },
            DeliveryOutcome::Refused {
                status: 503,
                permanent: false,
                detail: "Remote endpoint returned HTTP 503: busy".into(),
            },
        ),
        (
            TransportResponse::Failed {
                kind: TransportFailureKind::BeforeRequest,
                detail: format!("DNS {secret}"),
            },
            DeliveryOutcome::Unreachable {
                detail: "DNS [REDACTED]".into(),
            },
        ),
        (
            TransportResponse::Failed {
                kind: TransportFailureKind::AfterWrite,
                detail: format!("timeout {secret}"),
            },
            DeliveryOutcome::Ambiguous {
                detail: "timeout [REDACTED]".into(),
            },
        ),
    ] {
        let calls = Arc::new(AtomicUsize::new(0));
        let transport = RecordingTransport {
            calls: Arc::clone(&calls),
            response: resp,
        };
        assert_eq!(deliver_once(&transport, mk_req()).await, expected);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
