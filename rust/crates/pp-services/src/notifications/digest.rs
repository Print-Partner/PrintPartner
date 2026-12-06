//! Opt-in Discord digest adapter over [`super::NotificationEvent`] (GRE-1959 / GRE-2068).
//!
//! Disabled by default (`DigestConfig::default().enabled == false`). Groups allowlisted
//! events into deterministic UTC time windows, deduplicates repeated entries inside each
//! window, redacts secrets, webhook URLs, local paths, and PII, and packs bounded webhook
//! payloads for delivery through [`super::NotificationTransport`].

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    sync::OnceLock,
};
use url::Url;

use super::{
    DEFAULT_MAX_REDIRECTS, DEFAULT_TIMEOUT_MS, DeliveryOutcome, DiscordSourceEvent, NetworkPolicy,
    NotificationEvent, NotificationTransport, OutboundNotificationRequest, REDACTED,
    ValidationError, deliver_once, redact_text, validate_discord_webhook_url,
};

pub const DEFAULT_WINDOW_SECONDS: u64 = 3600;
pub const MAX_WINDOW_SECONDS: u64 = 7 * 24 * 3600;
pub const DEFAULT_MAX_ENTRIES_PER_EMBED: usize = 15;
pub const MAX_ENTRIES_PER_EMBED: usize = 25;
pub const DEFAULT_MAX_EMBEDS_PER_PAYLOAD: usize = 4;
pub const DISCORD_MAX_EMBEDS_PER_PAYLOAD: usize = 10;
pub const MIN_PAYLOAD_BYTES: usize = 512;
pub const DEFAULT_MAX_PAYLOAD_BYTES: usize = 5800;
pub const MAX_PAYLOAD_BYTES: usize = 60_000;
pub const DISCORD_MAX_TITLE_CHARS: usize = 256;
pub const DISCORD_MAX_DESCRIPTION_CHARS: usize = 4096;
pub const MAX_ENTRY_TEXT_CHARS: usize = 200;

/// Typed errors returned by the Discord digest planner and delivery adapter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DigestError {
    MissingWebhookUrl,
    InvalidWebhookUrl(ValidationError),
    InvalidWindowSeconds(u64),
    InvalidBounds(&'static str, usize),
    SerializationFailed(String),
    PayloadBudgetExceeded {
        min_required: usize,
        max_allowed: usize,
    },
}

impl fmt::Display for DigestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingWebhookUrl => f.write_str("webhook_url is required when enabled"),
            Self::InvalidWebhookUrl(e) => write!(f, "Invalid webhook URL: {e}"),
            Self::InvalidWindowSeconds(v) => {
                write!(f, "window_seconds ({v}) must be 1..={MAX_WINDOW_SECONDS}")
            }
            Self::InvalidBounds(field, v) => write!(f, "{field} ({v}) is out of bounds"),
            Self::SerializationFailed(e) => write!(f, "Serialization failed: {e}"),
            Self::PayloadBudgetExceeded {
                min_required,
                max_allowed,
            } => write!(f, "Embed needs {min_required} bytes (max {max_allowed})"),
        }
    }
}

impl std::error::Error for DigestError {}

/// Opt-in configuration for Discord digest batching and delivery.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DigestConfig {
    pub enabled: bool,
    pub webhook_url: Option<String>,
    pub allowed_events: BTreeSet<NotificationEvent>,
    pub window_seconds: u64,
    pub max_entries_per_embed: usize,
    pub max_embeds_per_payload: usize,
    pub max_payload_bytes: usize,
    pub sensitive_values: Vec<String>,
}

impl Default for DigestConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            webhook_url: None,
            allowed_events: BTreeSet::new(),
            window_seconds: DEFAULT_WINDOW_SECONDS,
            max_entries_per_embed: DEFAULT_MAX_ENTRIES_PER_EMBED,
            max_embeds_per_payload: DEFAULT_MAX_EMBEDS_PER_PAYLOAD,
            max_payload_bytes: DEFAULT_MAX_PAYLOAD_BYTES,
            sensitive_values: Vec::new(),
        }
    }
}

impl DigestConfig {
    /// Collects caller secrets plus the configured webhook URL and token.
    pub fn effective_sensitive_values(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .sensitive_values
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        if let Some(url) = self
            .webhook_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            out.push(url.to_owned());
            if let Ok(parsed) = Url::parse(url)
                && let Some(rest) = parsed.path().strip_prefix("/api/webhooks/")
                && let Some((_, tok)) = rest.strip_suffix('/').unwrap_or(rest).split_once('/')
                && !tok.trim().is_empty()
            {
                out.push(tok.trim().to_owned());
            }
        }
        out
    }
}

/// Validates digest bounds and, when `require_webhook` is set, the Discord webhook URL.
pub fn validate_digest_config(
    config: &DigestConfig,
    require_webhook: bool,
) -> Result<Option<Url>, DigestError> {
    if config.window_seconds == 0 || config.window_seconds > MAX_WINDOW_SECONDS {
        return Err(DigestError::InvalidWindowSeconds(config.window_seconds));
    }
    let bounds = [
        (
            "max_entries_per_embed",
            config.max_entries_per_embed,
            1..=MAX_ENTRIES_PER_EMBED,
        ),
        (
            "max_embeds_per_payload",
            config.max_embeds_per_payload,
            1..=DISCORD_MAX_EMBEDS_PER_PAYLOAD,
        ),
        (
            "max_payload_bytes",
            config.max_payload_bytes,
            MIN_PAYLOAD_BYTES..=MAX_PAYLOAD_BYTES,
        ),
    ];
    if let Some((field, value, _)) = bounds.into_iter().find(|(_, v, r)| !r.contains(v)) {
        return Err(DigestError::InvalidBounds(field, value));
    }
    if !require_webhook {
        return Ok(None);
    }
    let raw = config
        .webhook_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(DigestError::MissingWebhookUrl)?;
    validate_discord_webhook_url(raw)
        .map(Some)
        .map_err(DigestError::InvalidWebhookUrl)
}

/// Notification event input fed into the Discord digest adapter.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigestEvent {
    pub event: NotificationEvent,
    pub occurred_at_secs: u64,
    pub key: Option<String>,
    pub fingerprint: Option<String>,
    pub title: String,
    pub summary: Option<String>,
}

impl DigestEvent {
    /// Converts a [`DiscordSourceEvent`] into a [`DigestEvent`] keyed by source name.
    pub fn from_source_event(
        event: NotificationEvent,
        occurred_at_secs: u64,
        data: &DiscordSourceEvent,
    ) -> Self {
        let trim = |s: &str| (!s.trim().is_empty()).then(|| s.trim().to_owned());
        let parts: Vec<String> = [
            trim(&data.branch).map(|b| format!("branch `{b}`")),
            data.stl_count.map(|c| format!("{c} STLs")),
            data.commit_sha
                .as_deref()
                .and_then(trim)
                .map(|s| s.chars().take(7).collect()),
            data.error.as_deref().and_then(trim),
        ]
        .into_iter()
        .flatten()
        .collect();
        Self {
            event,
            occurred_at_secs,
            key: Some(format!("source:{}", data.source_name.trim())),
            fingerprint: None,
            title: data.source_name.trim().to_owned(),
            summary: (!parts.is_empty()).then(|| parts.join(" · ")),
        }
    }
}

struct DigestEntry {
    event: NotificationEvent,
    title: String,
    summary: Option<String>,
    count: usize,
    last_seen_secs: u64,
}

/// One bounded Discord webhook POST payload ready for delivery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DigestBatch {
    pub window_start_secs: u64,
    pub window_end_secs: u64,
    pub embed_count: usize,
    pub included_entries: usize,
    pub collapsed_duplicates: usize,
    pub truncated_entries: usize,
    pub payload: Value,
    pub body: Vec<u8>,
}

/// Pure planning result produced by [`plan_discord_digest`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DigestPlan {
    pub enabled: bool,
    pub total_input_events: usize,
    pub filtered_out_events: usize,
    pub collapsed_duplicates: usize,
    pub truncated_entries: usize,
    pub batches: Vec<DigestBatch>,
}

/// Result of executing a digest delivery run over [`NotificationTransport`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DigestDeliveryReport {
    pub enabled: bool,
    pub plan: DigestPlan,
    pub outcomes: Vec<DeliveryOutcome>,
    pub stopped_on_permanent_refusal: bool,
}

/// Plans bounded, redacted, deduplicated Discord webhook batches without network I/O.
pub fn plan_discord_digest(
    config: &DigestConfig,
    events: &[DigestEvent],
) -> Result<DigestPlan, DigestError> {
    if !config.enabled {
        return Ok(DigestPlan {
            enabled: false,
            total_input_events: events.len(),
            filtered_out_events: events.len(),
            collapsed_duplicates: 0,
            truncated_entries: 0,
            batches: Vec::new(),
        });
    }
    validate_digest_config(config, false)?;

    let owned_secrets = config.effective_sensitive_values();
    let secret_refs: Vec<&str> = owned_secrets.iter().map(String::as_str).collect();
    let (mut filtered_out_events, mut collapsed_duplicates) = (0usize, 0usize);
    let mut windows: BTreeMap<u64, BTreeMap<(NotificationEvent, String), DigestEntry>> =
        BTreeMap::new();

    for raw in events {
        if !config.allowed_events.contains(&raw.event) {
            filtered_out_events += 1;
            continue;
        }
        let window_start = (raw.occurred_at_secs / config.window_seconds) * config.window_seconds;
        let clean_title = truncate_chars(
            &sanitize_digest_text(&raw.title, &secret_refs),
            MAX_ENTRY_TEXT_CHARS,
        );
        let clean_summary = raw
            .summary
            .as_deref()
            .map(|s| {
                truncate_chars(
                    sanitize_digest_text(s, &secret_refs).trim(),
                    MAX_ENTRY_TEXT_CHARS,
                )
            })
            .filter(|s| !s.is_empty());
        let dedup_key = raw
            .fingerprint
            .as_deref()
            .or(raw.key.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| sanitize_digest_text(s, &secret_refs))
            .unwrap_or_else(|| {
                clean_summary
                    .as_deref()
                    .map_or_else(|| clean_title.clone(), |s| format!("{clean_title}\0{s}"))
            });
        let bucket = windows.entry(window_start).or_default();
        if let Some(existing) = bucket.get_mut(&(raw.event, dedup_key.clone())) {
            existing.count += 1;
            if raw.occurred_at_secs >= existing.last_seen_secs {
                existing.last_seen_secs = raw.occurred_at_secs;
                if !clean_title.is_empty() {
                    existing.title = clean_title;
                }
                existing.summary = clean_summary;
            }
            collapsed_duplicates += 1;
        } else {
            let title = if clean_title.is_empty() {
                raw.event.as_str().to_owned()
            } else {
                clean_title
            };
            bucket.insert(
                (raw.event, dedup_key),
                DigestEntry {
                    event: raw.event,
                    title,
                    summary: clean_summary,
                    count: 1,
                    last_seen_secs: raw.occurred_at_secs,
                },
            );
        }
    }

    let mut rendered = Vec::with_capacity(windows.len());
    let mut truncated_entries = 0usize;
    for (window_start, map) in windows {
        let entries: Vec<DigestEntry> = map.into_values().collect();
        let (embed, inc, col, trunc) = build_window_embed(window_start, config, &entries)?;
        truncated_entries += trunc;
        rendered.push((window_start, embed, inc, col, trunc));
    }

    Ok(DigestPlan {
        enabled: true,
        total_input_events: events.len(),
        filtered_out_events,
        collapsed_duplicates,
        truncated_entries,
        batches: pack_batches(rendered, config)?,
    })
}

/// Plans and delivers the Discord digest through `transport`.
///
/// When `config.enabled` is `false`, returns immediately with zero transport calls.
pub async fn deliver_discord_digest(
    transport: &dyn NotificationTransport,
    config: &DigestConfig,
    events: &[DigestEvent],
) -> Result<DigestDeliveryReport, DigestError> {
    if !config.enabled {
        return Ok(DigestDeliveryReport {
            enabled: false,
            plan: plan_discord_digest(config, events)?,
            outcomes: Vec::new(),
            stopped_on_permanent_refusal: false,
        });
    }
    let validated_url =
        validate_digest_config(config, true)?.ok_or(DigestError::MissingWebhookUrl)?;
    let plan = plan_discord_digest(config, events)?;
    let sensitive_values = config.effective_sensitive_values();
    let mut outcomes = Vec::with_capacity(plan.batches.len());
    let mut stopped_on_permanent_refusal = false;
    for batch in &plan.batches {
        let req = OutboundNotificationRequest {
            url: validated_url.as_str().to_owned(),
            policy: NetworkPolicy::PublicOnly,
            headers: vec![("Content-Type".to_owned(), "application/json".to_owned())],
            body: batch.body.clone(),
            timeout_ms: DEFAULT_TIMEOUT_MS,
            max_redirects: DEFAULT_MAX_REDIRECTS,
            sensitive_values: sensitive_values.clone(),
        };
        let outcome = deliver_once(transport, req).await;
        let permanent = matches!(
            outcome,
            DeliveryOutcome::Refused {
                permanent: true,
                ..
            }
        );
        outcomes.push(outcome);
        if permanent {
            stopped_on_permanent_refusal = true;
            break;
        }
    }
    Ok(DigestDeliveryReport {
        enabled: true,
        plan,
        outcomes,
        stopped_on_permanent_refusal,
    })
}

fn build_window_embed(
    window_start_secs: u64,
    config: &DigestConfig,
    entries: &[DigestEntry],
) -> Result<(Value, usize, usize, usize), DigestError> {
    let window_end_secs = window_start_secs.saturating_add(config.window_seconds);
    let total_entries = entries.len();
    let mut take = total_entries.min(config.max_entries_per_embed);
    let collapsed: usize = entries.iter().map(|e| e.count.saturating_sub(1)).sum();
    let color = if entries.iter().any(|e| {
        matches!(
            e.event,
            NotificationEvent::JobError
                | NotificationEvent::SourceSyncFailed
                | NotificationEvent::PrintRejected
        )
    }) {
        0xed4245
    } else if entries
        .iter()
        .any(|e| e.event == NotificationEvent::SourceUpdateAvailable)
    {
        0xfee75c
    } else {
        0x5865f2
    };
    let title = truncate_chars(
        &format!(
            "📋 Print Partner Digest · {}–{}",
            format_utc_timestamp(window_start_secs),
            format_utc_timestamp(window_end_secs)
        ),
        DISCORD_MAX_TITLE_CHARS,
    );
    let mk_embed = |desc: &str, inc: usize| {
        let footer = if collapsed > 0 {
            format!(
                "Window {}s · {inc} entries · {collapsed} duplicates collapsed",
                config.window_seconds
            )
        } else {
            format!("Window {}s · {inc} entries", config.window_seconds)
        };
        json!({ "color": color, "author": { "name": "Print Partner" }, "title": title, "description": desc, "footer": { "text": footer } })
    };

    loop {
        let truncated = total_entries.saturating_sub(take);
        let desc = format_window_description(&entries[..take], truncated);
        let embed = mk_embed(&desc, take);
        if serialize_embeds(std::slice::from_ref(&embed))?.len() <= config.max_payload_bytes
            && desc.chars().count() <= DISCORD_MAX_DESCRIPTION_CHARS
        {
            return Ok((embed, take, collapsed, truncated));
        }
        if take > 1 {
            take -= 1;
            continue;
        }
        let wrapper_bytes = serialize_embeds(&[mk_embed("", take)])?.len();
        if wrapper_bytes >= config.max_payload_bytes {
            return Err(DigestError::PayloadBudgetExceeded {
                min_required: wrapper_bytes,
                max_allowed: config.max_payload_bytes,
            });
        }
        let mut budget = (config.max_payload_bytes - wrapper_bytes)
            .min(DISCORD_MAX_DESCRIPTION_CHARS)
            .saturating_sub(8);
        while budget > 0 {
            let embed = mk_embed(&truncate_chars(&desc, budget), take);
            if serialize_embeds(std::slice::from_ref(&embed))?.len() <= config.max_payload_bytes {
                return Ok((embed, take, collapsed, truncated));
            }
            budget /= 2;
        }
        return Err(DigestError::PayloadBudgetExceeded {
            min_required: wrapper_bytes,
            max_allowed: config.max_payload_bytes,
        });
    }
}

fn format_window_description(entries: &[DigestEntry], truncated: usize) -> String {
    let mut lines: Vec<String> = entries
        .iter()
        .map(|e| {
            let emoji = match e.event {
                NotificationEvent::JobDone | NotificationEvent::SourceSynced => "✅",
                NotificationEvent::JobError | NotificationEvent::SourceSyncFailed => "❌",
                NotificationEvent::SourceUpdated => "🔄",
                NotificationEvent::SourceUpdateAvailable => "⬆️",
                NotificationEvent::PrintVerified => "🟢",
                NotificationEvent::PrintRejected => "🛑",
                NotificationEvent::PlanExported => "📦",
            };
            let count_tag = if e.count > 1 {
                format!(" (x{})", e.count)
            } else {
                String::new()
            };
            let detail = e
                .summary
                .as_deref()
                .filter(|s| !s.is_empty())
                .map_or(String::new(), |s| format!(": {s}"));
            format!(
                "- {emoji} **{}** [{}]{count_tag}{detail}",
                e.title,
                e.event.as_str()
            )
        })
        .collect();
    if truncated > 0 {
        lines.push(format!("_…and {truncated} more_"));
    }
    lines.join("\n")
}

fn pack_batches(
    windows: Vec<(u64, Value, usize, usize, usize)>,
    config: &DigestConfig,
) -> Result<Vec<DigestBatch>, DigestError> {
    let mut batches = Vec::new();
    let mut embeds: Vec<Value> = Vec::new();
    let (mut start_secs, mut end_secs, mut included, mut collapsed, mut truncated) =
        (0, 0, 0, 0, 0);

    for (w_start, embed, w_inc, w_col, w_trunc) in windows {
        if !embeds.is_empty()
            && (embeds.len() + 1 > config.max_embeds_per_payload || {
                let mut candidate = embeds.clone();
                candidate.push(embed.clone());
                serialize_embeds(&candidate)?.len() > config.max_payload_bytes
            })
        {
            let body = serialize_embeds(&embeds)?;
            let embed_count = embeds.len();
            batches.push(DigestBatch {
                window_start_secs: start_secs,
                window_end_secs: end_secs,
                embed_count,
                included_entries: included,
                collapsed_duplicates: collapsed,
                truncated_entries: truncated,
                payload: json!({ "embeds": std::mem::take(&mut embeds) }),
                body,
            });
            (included, collapsed, truncated) = (0, 0, 0);
        }
        if embeds.is_empty() {
            start_secs = w_start;
        }
        end_secs = w_start.saturating_add(config.window_seconds);
        included += w_inc;
        collapsed += w_col;
        truncated += w_trunc;
        embeds.push(embed);
    }
    if !embeds.is_empty() {
        let body = serialize_embeds(&embeds)?;
        let embed_count = embeds.len();
        batches.push(DigestBatch {
            window_start_secs: start_secs,
            window_end_secs: end_secs,
            embed_count,
            included_entries: included,
            collapsed_duplicates: collapsed,
            truncated_entries: truncated,
            payload: json!({ "embeds": embeds }),
            body,
        });
    }
    Ok(batches)
}

fn serialize_embeds(embeds: &[Value]) -> Result<Vec<u8>, DigestError> {
    serde_json::to_vec(&json!({ "embeds": embeds }))
        .map_err(|e| DigestError::SerializationFailed(e.to_string()))
}

/// Sanitizes digest text by stripping control characters and redacting explicit
/// secrets, bearer/API tokens, webhook URLs, local file paths, and PII.
pub fn sanitize_digest_text(input: &str, secrets: &[&str]) -> String {
    let normalized: String = input
        .chars()
        .filter_map(|c| {
            if matches!(c, '\r' | '\n' | '\t') {
                Some(' ')
            } else {
                (!c.is_control()).then_some(c)
            }
        })
        .collect();
    let mut out = redact_text(&normalized, secrets);

    static WEBHOOK_URL_RE: OnceLock<Option<regress::Regex>> = OnceLock::new();
    if let Some(re) = WEBHOOK_URL_RE.get_or_init(|| regress::Regex::with_flags(r#"(https?://(?:[^/\s"'<>()\[\]]+@)?([^/:\s"'<>()\[\]]+)(?::\d+)?)/api/webhooks?/[^\s"'<>()\[\]]+"#, "i").ok()).as_ref() {
        out = replace_matches(&out, re, 0, |m, text| {
            let scheme_end = text[m.range()].find("://").unwrap_or(5);
            format!("{}://{}/{REDACTED}", text[m.range()][..scheme_end].to_ascii_lowercase(), m.group(2).map_or("", |r| &text[r]))
        });
    }

    static SCRUB_RULES: OnceLock<Vec<(regress::Regex, usize)>> = OnceLock::new();
    let rules = SCRUB_RULES.get_or_init(|| {
        [
            (r#"file://[^\s"'<>()\[\]]+"#, "i", 0usize),
            (r#"\b(?:bearer|basic)\s+([^\s"',;()\[\]<>]+)"#, "i", 1),
            (r"\b(?:github_pat_|gh[pousr]_|whsec[-_]|xox[bp]-|sk-ant-|sk-proj-)[A-Za-z0-9._-]{6,}", "", 0),
            (r#"(?:^|[\s,&({\[;])(?:[A-Za-z0-9_]*_)?(?:authorization|webhook_url|credential|password|api_key|apikey|passwd|secret|cookie|token|auth|pat)\s*[:=]\s*["']?(?!bearer\s|basic\s)([^\s"'&;,()\[\]<>]+)"#, "i", 1),
            (r#"(?:^|[\s(\["'=:,<])((?:[A-Za-z]:[/\\]|\\\\|~/|/(?:Users|home|root|tmp|var|etc|opt|mnt|media|srv|Volumes|private|Applications|Library|System|usr|bin|sbin|proc|dev|run)/)[^\s"')\];<>,]*)"#, "", 1),
            (r#"(?:^|[\s(\["'<:,=])([A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,})"#, "", 1),
            (r"(?:^|[^\w.-])(\+\d[\d\s().-]{7,18}\d|\(\d{3}\)\s*\d{3}[-.\s]\d{4}|\d{3}(?:[-.]\d{3}[-.]|[-.]\d{2}[-.])\d{4})(?=[^\w.-]|$)", "", 1),
        ]
        .into_iter()
        .filter_map(|(pat, flags, group)| regress::Regex::with_flags(pat, flags).ok().map(|re| (re, group)))
        .collect()
    });
    for (re, group) in rules {
        out = replace_matches(&out, re, *group, |_, _| REDACTED.to_owned());
    }
    out
}

fn replace_matches(
    input: &str,
    re: &regress::Regex,
    group_idx: usize,
    mut make_repl: impl FnMut(&regress::Match, &str) -> String,
) -> String {
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;
    for m in re.find_iter(input) {
        let Some(range) = (if group_idx == 0 {
            Some(m.range())
        } else {
            m.group(group_idx)
        }) else {
            continue;
        };
        if range.start < cursor || input[range.clone()].starts_with(REDACTED) {
            continue;
        }
        out.push_str(&input[cursor..range.start]);
        out.push_str(&make_repl(&m, input));
        cursor = range.end;
    }
    out.push_str(&input[cursor..]);
    out
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if input.chars().count() <= max_chars {
        return input.to_owned();
    }
    let mut out: String = input.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn format_utc_timestamp(secs: u64) -> String {
    let (days, rem) = ((secs / 86_400) as i64, secs % 86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = (yoe as i64) + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60
    )
}
