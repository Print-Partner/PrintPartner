#![cfg(feature = "desktop_rebuild")]

use pp_services::notifications::digest::{
    DEFAULT_MAX_EMBEDS_PER_PAYLOAD, DEFAULT_MAX_ENTRIES_PER_EMBED, DEFAULT_MAX_PAYLOAD_BYTES,
    DEFAULT_WINDOW_SECONDS, DigestConfig, DigestError, DigestEvent, deliver_discord_digest,
    plan_discord_digest, sanitize_digest_text, validate_digest_config,
};
use pp_services::notifications::{
    DeliveryOutcome, DiscordSourceEvent, NetworkPolicy, NotificationEvent as NE,
    NotificationTransport, OutboundNotificationRequest, REDACTED, TransportFailureKind,
    TransportResponse, ValidationError,
};
use serde_json::Value;
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};

struct FakeTransport {
    reqs: Arc<Mutex<Vec<OutboundNotificationRequest>>>,
    resps: Arc<Mutex<Vec<TransportResponse>>>,
}

impl FakeTransport {
    fn new(mut resps: Vec<TransportResponse>) -> Self {
        resps.reverse();
        Self {
            reqs: Default::default(),
            resps: Arc::new(Mutex::new(resps)),
        }
    }
    fn recorded(&self) -> Vec<OutboundNotificationRequest> {
        self.reqs.lock().unwrap().clone()
    }
}

impl NotificationTransport for FakeTransport {
    fn send(
        &self,
        req: OutboundNotificationRequest,
    ) -> Pin<Box<dyn Future<Output = TransportResponse> + Send>> {
        self.reqs.lock().unwrap().push(req);
        let ok = TransportResponse::Http {
            status: 204,
            body_excerpt: String::new(),
        };
        let r = self.resps.lock().unwrap().pop().unwrap_or(ok);
        Box::pin(async move { r })
    }
}

const HOOK: &str = "https://discord.com/api/webhooks/123456789012345678/planted-fake-discord-token";

fn cfg(events: impl IntoIterator<Item = NE>) -> DigestConfig {
    DigestConfig {
        enabled: true,
        webhook_url: Some(HOOK.into()),
        allowed_events: events.into_iter().collect(),
        ..DigestConfig::default()
    }
}

fn ev(event: NE, ts: u64, title: &str, key: &str, sum: &str) -> DigestEvent {
    DigestEvent {
        event,
        occurred_at_secs: ts,
        key: (!key.is_empty()).then(|| key.into()),
        fingerprint: None,
        title: title.into(),
        summary: (!sum.is_empty()).then(|| sum.into()),
    }
}

#[tokio::test]
async fn disabled_by_default_sends_zero_deliveries() {
    let d = DigestConfig::default();
    assert!(!d.enabled && d.allowed_events.is_empty());
    assert!(!serde_json::from_str::<DigestConfig>("{}").unwrap().enabled);
    assert_eq!(d.window_seconds, DEFAULT_WINDOW_SECONDS);
    assert_eq!(d.max_entries_per_embed, DEFAULT_MAX_ENTRIES_PER_EMBED);
    assert_eq!(d.max_embeds_per_payload, DEFAULT_MAX_EMBEDS_PER_PAYLOAD);
    assert_eq!(d.max_payload_bytes, DEFAULT_MAX_PAYLOAD_BYTES);

    let t = FakeTransport::new(vec![]);
    let evs = [ev(NE::JobDone, 1_700_000_100, "Plate A", "", "")];
    let r = deliver_discord_digest(&t, &d, &evs).await.unwrap();
    assert!(!r.enabled && !r.plan.enabled);
    assert!(r.plan.batches.is_empty() && r.outcomes.is_empty() && t.recorded().is_empty());
}

#[tokio::test]
async fn opt_in_event_filtering_includes_only_allowlisted_events() {
    let c = cfg([NE::JobError, NE::SourceSynced]);
    let src = DiscordSourceEvent {
        source_name: "Trident".into(),
        source_url: "https://github.com/acme/trident".into(),
        branch: "main".into(),
        commit_sha: Some("abcdef1234567".into()),
        previous_sha: None,
        stl_count: Some(14),
        error: None,
    };
    let events = vec![
        ev(NE::JobDone, 3610, "IgnoredJob", "", ""),
        ev(NE::JobError, 3620, "IncludedErr", "job:99", "Heater fault"),
        ev(NE::PrintVerified, 3630, "IgnoredPrint", "", ""),
        DigestEvent::from_source_event(NE::SourceSynced, 3640, &src),
    ];
    let t = FakeTransport::new(vec![]);
    let r = deliver_discord_digest(&t, &c, &events).await.unwrap();
    assert_eq!(r.plan.total_input_events, 4);
    assert_eq!(r.plan.filtered_out_events, 2);
    assert_eq!(r.outcomes, vec![DeliveryOutcome::Delivered { status: 204 }]);
    let reqs = t.recorded();
    assert_eq!((reqs.len(), reqs[0].policy), (1, NetworkPolicy::PublicOnly));
    let body = std::str::from_utf8(&reqs[0].body).unwrap();
    assert!(body.contains("IncludedErr") && body.contains("Trident") && body.contains("14 STLs"));
    assert!(!body.contains("IgnoredJob") && !body.contains("IgnoredPrint"));

    let t2 = FakeTransport::new(vec![]);
    let r2 = deliver_discord_digest(&t2, &c, &[ev(NE::PlanExported, 3650, "Ig", "", "")])
        .await
        .unwrap();
    assert!(r2.plan.batches.is_empty() && t2.recorded().is_empty());
}

#[test]
fn deterministic_window_grouping_and_deduplication_respect_boundaries() {
    let mut c = cfg([NE::SourceSyncFailed, NE::JobDone]);
    c.window_seconds = 3600;
    c.max_embeds_per_payload = 10;

    let mut fp1 = ev(NE::JobDone, 200, "Plate 1", "", "first");
    fp1.fingerprint = Some("fp-1".into());
    let mut fp2 = ev(NE::JobDone, 300, "Plate 1b", "", "latest");
    fp2.fingerprint = Some("fp-1".into());

    let events = vec![
        ev(NE::SourceSyncFailed, 3599, "Voron", "s:v", "retry 2"),
        ev(NE::SourceSyncFailed, 120, "Voron", "s:v", "retry 1"),
        fp1,
        fp2,
        ev(NE::SourceSyncFailed, 3600, "Voron", "s:v", "next win"),
    ];
    let plan_a = plan_discord_digest(&c, &events).unwrap();
    let mut rev = events;
    rev.reverse();
    assert_eq!(plan_a, plan_discord_digest(&c, &rev).unwrap());
    assert_eq!((plan_a.collapsed_duplicates, plan_a.batches.len()), (2, 1));

    let embeds = plan_a.batches[0].payload["embeds"].as_array().unwrap();
    assert_eq!(embeds.len(), 2);
    let w0 = embeds[0]["description"].as_str().unwrap();
    let w1 = embeds[1]["description"].as_str().unwrap();
    assert!(
        w0.contains("(x2)")
            && w0.contains("retry 2")
            && w0.contains("Plate 1b")
            && w0.contains("latest")
    );
    assert!(!w0.contains("next win") && w1.contains("next win") && !w1.contains("(x2)"));
}

#[tokio::test]
async fn privacy_redacts_secrets_tokens_webhooks_paths_and_pii_and_enforces_bounds() {
    let custom = "pp-planted-custom-secret-999";
    let mut c = cfg([NE::SourceSyncFailed, NE::JobError]);
    c.sensitive_values = vec![custom.into()];
    c.window_seconds = 600;
    c.max_entries_per_embed = 3;
    c.max_embeds_per_payload = 2;
    c.max_payload_bytes = 900;

    let other = "https://discord.com/api/webhooks/987654321/other-webhook-secret-token";
    let s1 = format!(
        "Authorization: Bearer jwt.secret.token ghp_abcdefghijklmnopqrstuvwxyz1234 {HOOK} {other} /Users/alice/.ssh/id_ed25519 C:\\Users\\alice\\kit.3mf +1-555-867-5309 https://u:pass123@github.com/acme/repo"
    );
    let events = vec![
        ev(
            NE::SourceSyncFailed,
            610,
            &format!("Sync {custom}"),
            "k1",
            &s1,
        ),
        ev(
            NE::JobError,
            620,
            "Item 2",
            "k2",
            "file:///home/bob/a.stl secret=inline_val",
        ),
        ev(NE::JobError, 630, "Item 3", "k3", "Call (555) 234-5678"),
        ev(NE::JobError, 640, "Item 4", "k4", "Dropped"),
        ev(NE::JobError, 1210, "Win 2", "k5", "Second"),
        ev(NE::JobError, 1810, "Win 3", "k6", "Third batch"),
    ];
    let t = FakeTransport::new(vec![
        TransportResponse::Http {
            status: 204,
            body_excerpt: String::new(),
        },
        TransportResponse::Http {
            status: 403,
            body_excerpt: format!("bad {HOOK}"),
        },
    ]);
    let r = deliver_discord_digest(&t, &c, &events).await.unwrap();
    assert!(r.plan.batches.len() >= 2 && r.plan.truncated_entries >= 1);
    assert!(r.stopped_on_permanent_refusal && r.outcomes.len() == 2);
    assert_eq!(r.outcomes[0], DeliveryOutcome::Delivered { status: 204 });
    assert!(
        matches!(&r.outcomes[1], DeliveryOutcome::Refused { status: 403, permanent: true, detail } if !detail.contains(HOOK) && !detail.contains("planted-fake-discord-token") && detail.contains(REDACTED))
    );

    let reqs = t.recorded();
    assert_eq!(reqs.len(), 2);
    let forbidden = [
        custom,
        "planted-fake-discord-token",
        "other-webhook-secret-token",
        "987654321",
        "jwt.secret.token",
        "ghp_abcdefghijklmnopqrstuvwxyz1234",
        "/Users/alice",
        "/home/bob",
        "C:\\Users\\alice",
        "alice@example.com",
        "555-867-5309",
        "(555) 234-5678",
        "pass123",
        "inline_val",
    ];
    for (idx, (batch, req)) in r.plan.batches.iter().zip(reqs.iter()).enumerate() {
        assert!(batch.body.len() <= c.max_payload_bytes && req.body.len() <= c.max_payload_bytes);
        let embeds = serde_json::from_slice::<Value>(&req.body).unwrap()["embeds"]
            .as_array()
            .unwrap()
            .clone();
        assert!(!embeds.is_empty() && embeds.len() <= c.max_embeds_per_payload);
        let body = std::str::from_utf8(&req.body).unwrap();
        for tok in forbidden {
            assert!(!body.contains(tok), "leaked `{tok}` in `{body}`");
        }
        if idx == 0 {
            assert!(body.contains(REDACTED));
        }
    }
    let clean =
        "Branch main · 12 STLs · https://github.com/acme/voron/commit/abcdef1 at 2026-11-28";
    assert_eq!(sanitize_digest_text(clean, &[]), clean);
}

#[tokio::test]
async fn config_validation_and_ambiguous_transport_failures_are_typed() {
    let mut bad = cfg([NE::JobDone]);
    bad.webhook_url = None;
    let t = FakeTransport::new(vec![]);
    assert_eq!(
        deliver_discord_digest(&t, &bad, &[]).await.unwrap_err(),
        DigestError::MissingWebhookUrl
    );
    assert!(t.recorded().is_empty());

    bad.webhook_url = Some("http://127.0.0.1:8080/api/webhooks/1/tok".into());
    assert_eq!(
        validate_digest_config(&bad, true).unwrap_err(),
        DigestError::InvalidWebhookUrl(ValidationError::PrivateTargetDenied)
    );
    bad.webhook_url = Some(HOOK.into());
    bad.window_seconds = 0;
    assert_eq!(
        plan_discord_digest(&bad, &[]).unwrap_err(),
        DigestError::InvalidWindowSeconds(0)
    );
    bad.window_seconds = 3600;
    bad.max_payload_bytes = 128;
    assert_eq!(
        plan_discord_digest(&bad, &[]).unwrap_err(),
        DigestError::InvalidBounds("max_payload_bytes", 128)
    );

    let c = cfg([NE::JobDone]);
    let ambig = FakeTransport::new(vec![TransportResponse::Failed {
        kind: TransportFailureKind::AfterWrite,
        detail: format!("reset {HOOK}"),
    }]);
    let r = deliver_discord_digest(&ambig, &c, &[ev(NE::JobDone, 100, "Plate", "", "")])
        .await
        .unwrap();
    assert_eq!(ambig.recorded().len(), 1);
    assert_eq!(
        r.outcomes,
        vec![DeliveryOutcome::Ambiguous {
            detail: "reset [REDACTED]".into()
        }]
    );
}
