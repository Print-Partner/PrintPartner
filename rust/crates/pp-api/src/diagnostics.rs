//! Authenticated diagnostics over a bounded, scrubbed snapshot of core.log,
//! plus in-memory HTTP instrumentation and domain Prometheus metrics (`/metrics`).
use crate::{
    accepted::failure,
    admin::{AdminHttpConfig, Gate, response},
    farm::FarmObservations,
    loopback::PresentedCredential,
    problem::{Problem, ProblemCode, ProblemType, ToProblem, refused},
};
use axum::{
    Extension, Json, Router,
    extract::{Query, Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::Response,
    routing::get,
};
use pp_storage::read_model::{
    ReadClient,
    metrics::{FarmMetrics, LabeledPlateCount, MetricsError, PlanMetricState, PlanProgressMetrics},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    fmt::Write as _,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const MAX_DURATION_SAMPLES: usize = 1000;

/// One scrubbed row and its stable cursor.
#[derive(Clone)]
pub struct LogRecord {
    pub file: String,
    /// Keeps this identity from being reused while a clear cursor exists.
    pub retained_file: Arc<dyn Send + Sync>,
    pub offset: u64,
    pub value: Value,
}
/// Implementations must apply the unchanged Scrubber before returning records.
pub trait LogRecords: Send + Sync {
    fn records(&self) -> std::io::Result<Vec<LogRecord>>;
}

#[derive(Clone, Copy)]
struct HttpObserved;

#[derive(Default)]
struct HttpCounters {
    requests_total: u64,
    errors_total: u64,
    success_total: u64,
    durations_ms: VecDeque<u64>,
}

struct HttpSnapshot {
    requests_total: u64,
    errors_total: u64,
    success_total: u64,
    error_rate: String,
    duration_sum: u64,
    duration_count: usize,
    p50: u64,
    p95: u64,
    p99: u64,
}

/// Process-local HTTP request counters and recent latency samples reported by
/// `/metrics`.
#[derive(Clone, Default)]
pub struct HttpMetrics(Arc<Mutex<HttpCounters>>);

impl HttpMetrics {
    /// Wraps `router` to record every request except scrapes of `/metrics` and
    /// `/api/v1/metrics`. Nested wrappers skip requests already marked on entry.
    pub fn observe(&self, router: Router) -> Router {
        router.layer(middleware::from_fn_with_state(self.clone(), record_http))
    }

    /// Records one completed HTTP response status and latency sample in
    /// milliseconds, keeping at most the newest 1,000 duration samples.
    pub fn record(&self, status: StatusCode, duration_ms: u64) {
        let Ok(mut counters) = self.0.lock() else {
            return;
        };
        counters.requests_total = counters.requests_total.saturating_add(1);
        if status.as_u16() >= 400 {
            counters.errors_total = counters.errors_total.saturating_add(1);
        } else {
            counters.success_total = counters.success_total.saturating_add(1);
        }
        if counters.durations_ms.len() >= MAX_DURATION_SAMPLES {
            counters.durations_ms.pop_front();
        }
        counters.durations_ms.push_back(duration_ms);
    }

    fn snapshot(&self) -> HttpSnapshot {
        let Ok(counters) = self.0.lock() else {
            return HttpSnapshot {
                requests_total: 0,
                errors_total: 0,
                success_total: 0,
                error_rate: "0".into(),
                duration_sum: 0,
                duration_count: 0,
                p50: 0,
                p95: 0,
                p99: 0,
            };
        };
        let mut sorted: Vec<u64> = counters.durations_ms.iter().copied().collect();
        sorted.sort_unstable();
        let duration_count = sorted.len();
        let duration_sum = sorted.iter().fold(0_u64, |acc, &ms| acc.saturating_add(ms));
        let p50 = sorted.get(duration_count / 2).copied().unwrap_or(0);
        let p95 = sorted
            .get((duration_count * 95) / 100)
            .copied()
            .unwrap_or(0);
        let p99 = sorted
            .get((duration_count * 99) / 100)
            .copied()
            .unwrap_or(0);
        let error_rate = if counters.requests_total > 0 {
            format!(
                "{:.4}",
                counters.errors_total as f64 / counters.requests_total as f64
            )
        } else {
            "0".into()
        };
        HttpSnapshot {
            requests_total: counters.requests_total,
            errors_total: counters.errors_total,
            success_total: counters.success_total,
            error_rate,
            duration_sum,
            duration_count,
            p50,
            p95,
            p99,
        }
    }
}

async fn record_http(
    State(metrics): State<HttpMetrics>,
    mut request: Request,
    next: Next,
) -> Response {
    if request.extensions().get::<HttpObserved>().is_some() {
        return next.run(request).await;
    }
    request.extensions_mut().insert(HttpObserved);
    let skip = matches!(request.uri().path(), "/metrics" | "/api/v1/metrics");
    let started = Instant::now();
    let response = next.run(request).await;
    if !skip {
        let ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        metrics.record(response.status(), ms);
    }
    response
}

impl ToProblem for MetricsError {
    fn to_problem(&self) -> Problem {
        match self {
            Self::InvalidFeatureToggles => Problem::new(
                ProblemType::Internal,
                500,
                "Stored feature toggles are invalid.",
            )
            .with_problem_code(ProblemCode::FeatureTogglesInvalid),
            Self::Reader(failure) => failure.to_problem(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Config {
    min_severity: Severity,
    max_logs: usize,
    enable_workflow_tracking: bool,
}
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Severity {
    Debug,
    Info,
    Warn,
    Error,
}
impl Severity {
    fn of(row: &Value) -> Self {
        match row["level"].as_u64().unwrap_or(30) {
            0..=20 => Self::Debug,
            21..=30 => Self::Info,
            31..=40 => Self::Warn,
            _ => Self::Error,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }
}
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Update {
    #[serde(default, deserialize_with = "present")]
    min_severity: Option<Severity>,
    #[serde(default, deserialize_with = "present")]
    enable_workflow_tracking: Option<bool>,
}
fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}
struct Cursor {
    offset: u64,
    _file: Arc<dyn Send + Sync>,
}
struct View {
    config: Config,
    cleared: HashMap<String, Cursor>,
}
#[derive(Clone)]
struct App {
    source: Arc<dyn LogRecords>,
    clear: Arc<tokio::sync::Mutex<()>>,
    view: Arc<Mutex<View>>,
    client: ReadClient,
    wait: Duration,
    observations: Arc<dyn FarmObservations>,
    http: HttpMetrics,
}

struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

pub fn diagnostics_router(
    config: AdminHttpConfig,
    client: ReadClient,
    source: Arc<dyn LogRecords>,
    observations: Arc<dyn FarmObservations>,
    http: HttpMetrics,
) -> Router {
    let Some((gate, wait)) = Gate::with_wait(config, client.clone()) else {
        return Router::new();
    };
    let app = App {
        source,
        clear: Arc::new(tokio::sync::Mutex::new(())),
        view: Arc::new(Mutex::new(View {
            config: Config {
                min_severity: Severity::Info,
                max_logs: 1000,
                enable_workflow_tracking: true,
            },
            cleared: HashMap::new(),
        })),
        client,
        wait,
        observations,
        http: http.clone(),
    };
    let routes = Router::new()
        .route(
            "/settings/logging/config",
            get(config_get).post(config_post),
        )
        .route("/settings/logging/logs", get(logs).delete(clear))
        .route("/settings/logging/stats", get(stats))
        .route("/metrics", get(metrics));
    http.observe(
        gate.guard(Router::new().merge(routes.clone()).nest("/api/v1", routes))
            .with_state(app),
    )
}
fn reply(value: Value) -> Response {
    response(
        StatusCode::OK,
        "application/json; charset=utf-8",
        value.to_string(),
    )
}
fn failed() -> Response {
    failure(StatusCode::INTERNAL_SERVER_ERROR, "Diagnostics unavailable")
}
async fn config_get(State(app): State<App>) -> Response {
    match app.view.lock() {
        Ok(view) => reply(json!(view.config)),
        Err(_) => failed(),
    }
}
async fn config_post(
    State(app): State<App>,
    update: Result<Json<Value>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Ok(Json(update)) = update else {
        return failure(StatusCode::BAD_REQUEST, "Request is invalid");
    };
    if !update.is_object() {
        return failure(StatusCode::BAD_REQUEST, "Request is invalid");
    }
    let Ok(update) = serde_json::from_value::<Update>(update) else {
        return failure(StatusCode::BAD_REQUEST, "Request is invalid");
    };
    let Ok(mut view) = app.view.lock() else {
        return failed();
    };
    if let Some(value) = update.min_severity {
        view.config.min_severity = value;
    }
    if let Some(value) = update.enable_workflow_tracking {
        view.config.enable_workflow_tracking = value;
    }
    reply(json!(view.config))
}
/// Clear retains per-file high-water offsets across renames and bounded reads.
async fn snapshot(app: &App, clear: bool) -> Result<Vec<Value>, ()> {
    // Concurrent clears must not publish older cutoffs after newer ones.
    let _clear = if clear {
        Some(app.clear.lock().await)
    } else {
        None
    };
    let source = app.source.clone();
    let rows = tokio::task::spawn_blocking(move || source.records())
        .await
        .map_err(|_| ())?
        .map_err(|_| ())?;
    let mut view = app.view.lock().map_err(|_| ())?;
    if clear {
        view.cleared.clear();
        for row in rows {
            view.cleared
                .entry(row.file)
                .and_modify(|n| n.offset = n.offset.max(row.offset))
                .or_insert(Cursor {
                    offset: row.offset,
                    _file: row.retained_file,
                });
        }
        return Ok(Vec::new());
    }
    let mut rows: Vec<_> = rows
        .into_iter()
        .filter(|row| row.offset > view.cleared.get(&row.file).map_or(0, |n| n.offset))
        .filter(|row| {
            view.config.enable_workflow_tracking
                && Severity::of(&row.value) >= view.config.min_severity
        })
        .map(project)
        .collect();
    let start = rows.len().saturating_sub(1000);
    rows.drain(..start);
    Ok(rows)
}
/// The existing settings UI consumes WorkflowLog. Non-HTTP events use an
/// empty method/URL and zero duration/status, with original fields in context.
fn project(row: LogRecord) -> Value {
    let value = row.value;
    let timestamp = value["time"]
        .as_i64()
        .and_then(|n| time::OffsetDateTime::from_unix_timestamp(n).ok())
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH)
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default();
    json!({"id":format!("{}:{}", row.file, row.offset), "timestamp":timestamp,
        "method":value["method"].as_str().unwrap_or(""), "url":value["url"].as_str().unwrap_or(""),
        "duration":value["duration"].as_f64().unwrap_or(0.0), "statusCode":value["statusCode"].as_u64().unwrap_or(0),
        "severity":Severity::of(&value).name(), "message":value["message"].as_str().unwrap_or(""), "context":value})
}

#[derive(Default, Deserialize)]
struct Filter {
    severity: Option<Severity>,
    method: Option<String>,
    limit: Option<usize>,
}
async fn logs(
    State(app): State<App>,
    query: Result<Query<Filter>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let Ok(Query(filter)) = query else {
        return failure(StatusCode::BAD_REQUEST, "Request is invalid");
    };
    let mut rows = match snapshot(&app, false).await {
        Ok(rows) => rows,
        Err(_) => return failed(),
    };
    rows.retain(|row| {
        filter
            .severity
            .is_none_or(|s| row["severity"].as_str() == Some(s.name()))
            && filter
                .method
                .as_ref()
                .is_none_or(|m| row["method"].as_str() == Some(m))
    });
    let start = rows
        .len()
        .saturating_sub(filter.limit.unwrap_or(100).min(1000));
    reply(json!(&rows[start..]))
}
async fn clear(State(app): State<App>) -> Response {
    match snapshot(&app, true).await {
        Ok(_) => reply(json!({"success": true})),
        Err(_) => failed(),
    }
}
fn summary(rows: &[Value]) -> Value {
    let mut severity = json!({"debug":0,"info":0,"warn":0,"error":0});
    let mut methods = serde_json::Map::new();
    let mut duration = 0.0;
    for row in rows {
        let key = row["severity"].as_str().unwrap_or("info");
        severity[key] = json!(severity[key].as_u64().unwrap_or(0) + 1);
        if let Some(method) = row["method"].as_str().filter(|s| !s.is_empty()) {
            let count = methods.entry(method).or_insert(json!(0));
            *count = json!(count.as_u64().unwrap_or(0) + 1);
        }
        duration += row["duration"].as_f64().unwrap_or(0.0);
    }
    json!({"totalLogs":rows.len(), "byMethod":methods,"bySeverity":severity,
        "avgDuration":if rows.is_empty() {0.0} else {duration / rows.len() as f64}, "errorCount":severity["error"]})
}
async fn stats(State(app): State<App>) -> Response {
    match snapshot(&app, false).await {
        Ok(rows) => reply(summary(&rows)),
        Err(_) => failed(),
    }
}
async fn metrics(
    State(app): State<App>,
    Extension(presented): Extension<PresentedCredential>,
) -> Response {
    let guard = CancelOnDrop(Arc::new(AtomicBool::new(false)));
    let cancelled = guard.0.clone();
    let client = app.client.clone();
    let wait = app.wait;
    let domain = tokio::task::spawn_blocking(move || {
        client.read_metrics(presented.into_credential(), &cancelled, wait)
    })
    .await;
    drop(guard);
    let domain = match domain {
        Ok(Ok(domain)) => domain,
        Ok(Err(error)) => return refused(&error),
        Err(_) => return failed(),
    };
    let rows = match snapshot(&app, false).await {
        Ok(rows) => rows,
        Err(_) => return failed(),
    };
    let summary = summary(&rows);
    if matches!(domain.plans, PlanProgressMetrics::Unavailable) {
        log::error!(
            target: "pp_api::diagnostics",
            "[metrics] Accepted Plan progress collection unavailable"
        );
    }
    let body = render_metrics(&app, &summary, domain);
    response(
        StatusCode::OK,
        "text/plain; version=0.0.4; charset=utf-8",
        body,
    )
}

fn render_metrics(
    app: &App,
    log_summary: &Value,
    domain: pp_storage::read_model::metrics::DomainMetrics,
) -> String {
    let http = app.http.snapshot();
    let mut body = String::new();
    let _ = writeln!(body, "# HELP http_requests_total Total HTTP requests");
    let _ = writeln!(body, "# TYPE http_requests_total counter");
    let _ = writeln!(body, "http_requests_total {}", http.requests_total);
    let _ = writeln!(body);

    let _ = writeln!(
        body,
        "# HELP http_request_duration_ms HTTP request duration in milliseconds"
    );
    let _ = writeln!(body, "# TYPE http_request_duration_ms summary");
    let _ = writeln!(body, "http_request_duration_ms_sum {}", http.duration_sum);
    let _ = writeln!(
        body,
        "http_request_duration_ms_count {}",
        http.duration_count
    );
    let _ = writeln!(
        body,
        "http_request_duration_ms{{quantile=\"0.5\"}} {}",
        http.p50
    );
    let _ = writeln!(
        body,
        "http_request_duration_ms{{quantile=\"0.95\"}} {}",
        http.p95
    );
    let _ = writeln!(
        body,
        "http_request_duration_ms{{quantile=\"0.99\"}} {}",
        http.p99
    );
    let _ = writeln!(body);

    let _ = writeln!(
        body,
        "# HELP http_errors_total Total HTTP errors (4xx, 5xx)"
    );
    let _ = writeln!(body, "# TYPE http_errors_total counter");
    let _ = writeln!(body, "http_errors_total {}", http.errors_total);
    let _ = writeln!(body);

    let _ = writeln!(
        body,
        "# HELP http_success_total Total successful HTTP requests (2xx, 3xx)"
    );
    let _ = writeln!(body, "# TYPE http_success_total counter");
    let _ = writeln!(body, "http_success_total {}", http.success_total);
    let _ = writeln!(body);

    let _ = writeln!(body, "# HELP http_error_rate Error rate (errors / total)");
    let _ = writeln!(body, "# TYPE http_error_rate gauge");
    let _ = writeln!(body, "http_error_rate {}", http.error_rate);
    let _ = writeln!(body);

    let _ = writeln!(
        body,
        "# HELP core_log_records Retained visible core log records"
    );
    let _ = writeln!(body, "# TYPE core_log_records gauge");
    for level in ["debug", "info", "warn", "error"] {
        let _ = writeln!(
            body,
            "core_log_records{{severity=\"{level}\"}} {}",
            log_summary["bySeverity"][level]
        );
    }
    let _ = writeln!(body);

    let _ = writeln!(body, "# HELP app_info Application build info");
    let _ = writeln!(body, "# TYPE app_info gauge");
    let _ = writeln!(
        body,
        "app_info{{version=\"{}\",runtime=\"rust\"}} 1",
        escape_label(env!("CARGO_PKG_VERSION"))
    );
    let _ = writeln!(body);

    write_plate_counter(
        &mut body,
        "plates_sent_total",
        "Total print plates sent to printers",
        &domain.print_jobs.sent,
    );
    write_plate_counter(
        &mut body,
        "plates_completed_total",
        "Total print plates completed successfully",
        &domain.print_jobs.completed,
    );
    write_plate_counter(
        &mut body,
        "plates_failed_total",
        "Total print plates that failed",
        &domain.print_jobs.failed,
    );

    let _ = writeln!(
        body,
        "# HELP filament_consumed_g Total filament consumed in grams (from recorded print jobs)"
    );
    let _ = writeln!(body, "# TYPE filament_consumed_g gauge");
    let _ = writeln!(
        body,
        "filament_consumed_g {}",
        domain.print_jobs.filament_consumed_g
    );
    let _ = writeln!(body);

    let _ = writeln!(
        body,
        "# HELP plan_progress_collection_available Whether accepted Plan progress was collected"
    );
    let _ = writeln!(body, "# TYPE plan_progress_collection_available gauge");
    match domain.plans {
        PlanProgressMetrics::Collected(plans) => {
            let _ = writeln!(body, "plan_progress_collection_available 1");
            let _ = writeln!(body);
            let _ = writeln!(
                body,
                "# HELP plan_progress_state Accepted Progress state per active plan"
            );
            let _ = writeln!(body, "# TYPE plan_progress_state gauge");
            for plan in &plans {
                let _ = writeln!(
                    body,
                    "plan_progress_state{{plan_id=\"{}\",plan_name=\"{}\",state=\"{}\"}} 1",
                    plan.id,
                    escape_label(&plan.name),
                    plan.state.as_str()
                );
            }
            let _ = writeln!(body);
            let _ = writeln!(
                body,
                "# HELP parts_remaining Remaining print units per active plan"
            );
            let _ = writeln!(body, "# TYPE parts_remaining gauge");
            for plan in &plans {
                if let PlanMetricState::Ready { remaining_units } = plan.state {
                    let _ = writeln!(
                        body,
                        "parts_remaining{{plan_id=\"{}\",plan_name=\"{}\"}} {}",
                        plan.id,
                        escape_label(&plan.name),
                        remaining_units
                    );
                }
            }
            let _ = writeln!(body);
        }
        PlanProgressMetrics::Unavailable => {
            let _ = writeln!(body, "plan_progress_collection_available 0");
            let _ = writeln!(body);
        }
    }

    match domain.farm {
        FarmMetrics::Disabled => {
            let _ = writeln!(body, "# FEATURE_DISABLED: Feature farm is disabled.");
            let _ = writeln!(body);
        }
        FarmMetrics::Enabled(farm) => {
            let (idle, printing) =
                farm.host_counts(|integration| app.observations.observe(integration));
            let _ = writeln!(
                body,
                "# HELP printers_idle Number of printers currently idle"
            );
            let _ = writeln!(body, "# TYPE printers_idle gauge");
            let _ = writeln!(body, "printers_idle {idle}");
            let _ = writeln!(body);
            let _ = writeln!(
                body,
                "# HELP printers_printing Number of printers currently printing or paused"
            );
            let _ = writeln!(body, "# TYPE printers_printing gauge");
            let _ = writeln!(body, "printers_printing {printing}");
            let _ = writeln!(body);
        }
        FarmMetrics::Unavailable => {}
    }

    body
}

fn write_plate_counter(body: &mut String, name: &str, help: &str, entries: &[LabeledPlateCount]) {
    let _ = writeln!(body, "# HELP {name} {help}");
    let _ = writeln!(body, "# TYPE {name} counter");
    if entries.is_empty() {
        let _ = writeln!(body, "{name} 0");
    } else {
        for entry in entries {
            let _ = writeln!(
                body,
                "{name}{{printer_id=\"{}\",material=\"{}\"}} {}",
                escape_label(&entry.printer_id),
                escape_label(&entry.material),
                entry.count
            );
        }
    }
    let _ = writeln!(body);
}

fn escape_label(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            other => out.push(other),
        }
    }
    out
}
