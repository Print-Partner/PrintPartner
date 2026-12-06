#![cfg(feature = "desktop_rebuild")]
use pp_api::{
    admin::AdminHttpConfig,
    diagnostics::{HttpMetrics, LogRecord, LogRecords, diagnostics_router},
    farm::{FarmObservations, Unwatched},
    serving::Serving,
};
use pp_storage::{
    Limits, WriterOwner,
    read_model::farm::{HostState, Observation, PrinterIntegration},
};
use rusqlite::params;
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Default)]
struct Records(Mutex<Option<Vec<LogRecord>>>);
impl LogRecords for Records {
    fn records(&self) -> std::io::Result<Vec<LogRecord>> {
        self.0
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| std::io::Error::other("unreadable"))
    }
}

struct FakeObservations {
    calls: AtomicUsize,
}

impl FakeObservations {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
        }
    }
}

impl FarmObservations for FakeObservations {
    fn observe(&self, integration: &PrinterIntegration) -> Observation {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let seen = |state| Observation::Seen {
            state,
            progress_percent: None,
            filename: None,
            last_heard_at: None,
            state_since: None,
        };
        match integration.id.as_str() {
            "m-idle" => seen(HostState::Idle),
            "m-complete" => seen(HostState::Complete),
            "m-printing" => seen(HostState::Printing),
            "m-paused" => seen(HostState::Paused),
            "m-offline" => seen(HostState::Offline),
            _ => Observation::Unavailable,
        }
    }
}

fn record(offset: u64, value: Value) -> LogRecord {
    LogRecord {
        file: "fixture".into(),
        retained_file: Arc::new(()),
        offset,
        value,
    }
}

fn fixture_dir() -> (tempfile::TempDir, WriterOwner) {
    let directory = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(directory.path().join("repos/1/revisions/accepted")).unwrap();
    std::fs::write(
        directory.path().join("print-partner.db"),
        include_bytes!("../../pp-storage/tests/fixtures/accepted-plan-node.db"),
    )
    .unwrap();
    let owner = WriterOwner::open(directory.path(), Limits::default())
        .unwrap()
        .0;
    (directory, owner)
}

fn with_db(directory: &std::path::Path, run: impl FnOnce(&rusqlite::Connection)) {
    let connection = rusqlite::Connection::open(directory.join("print-partner.db")).unwrap();
    connection
        .busy_timeout(std::time::Duration::from_secs(2))
        .unwrap();
    run(&connection);
}

fn set_setting(connection: &rusqlite::Connection, tenant: &str, key: &str, value: &str) {
    connection
        .execute(
            "INSERT INTO app_settings(tenant_id, key, value) VALUES(?1, ?2, ?3) \
             ON CONFLICT(tenant_id, key) DO UPDATE SET value = excluded.value",
            params![tenant, key, value],
        )
        .unwrap();
}

async fn body(request: reqwest::RequestBuilder) -> Value {
    request.send().await.unwrap().json().await.unwrap()
}
async fn check(request: reqwest::RequestBuilder, expected: u16) {
    assert_eq!(request.send().await.unwrap().status(), expected);
}
async fn assert_reads(
    send: &impl Fn(reqwest::Method, &str) -> reqwest::RequestBuilder,
    client: &reqwest::Client,
    origin: &str,
) {
    for prefix in ["", "/api/v1"] {
        for path in [
            "/settings/logging/config",
            "/settings/logging/logs",
            "/settings/logging/stats",
            "/metrics",
        ] {
            let path = format!("{prefix}{path}");
            check(client.get(format!("{origin}{path}")), 401).await;
            let reply = send(reqwest::Method::GET, &path).send().await.unwrap();
            assert_eq!(reply.status(), 200);
            assert_eq!(reply.headers()["cache-control"], "private, no-store");
        }
    }
    let metrics = send(reqwest::Method::GET, "/api/v1/metrics")
        .send()
        .await
        .unwrap();
    assert!(
        metrics.headers()["content-type"]
            .to_str()
            .unwrap()
            .contains("version=0.0.4")
    );
    let metrics = metrics.text().await.unwrap();
    assert!(metrics.contains("core_log_records{severity=\"error\"} 1"));
    assert!(metrics.contains("app_info{"));
    assert!(!metrics.contains("read-fixture-secret"));
    let stats: Value = body(send(reqwest::Method::GET, "/settings/logging/stats")).await;
    assert_eq!(stats["totalLogs"], 2);
    assert_eq!(stats["avgDuration"], 15.0);
    assert_eq!(stats["errorCount"], 1);
    let filtered: Value = body(send(
        reqwest::Method::GET,
        "/settings/logging/logs?severity=error&method=POST&limit=1",
    ))
    .await;
    assert_eq!(filtered.as_array().unwrap().len(), 1);
}
async fn assert_config(send: &impl Fn(reqwest::Method, &str) -> reqwest::RequestBuilder) {
    let updated = body(
        send(reqwest::Method::POST, "/settings/logging/config")
            .json(&json!({"minSeverity":"error", "enableWorkflowTracking":false})),
    )
    .await;
    assert_eq!(updated["minSeverity"], "error");
    assert_eq!(
        body(send(
            reqwest::Method::GET,
            "/api/v1/settings/logging/config"
        ))
        .await,
        updated
    );
    assert_eq!(
        body(send(reqwest::Method::GET, "/settings/logging/logs")).await,
        json!([])
    );
    check(
        send(reqwest::Method::POST, "/api/v1/settings/logging/config")
            .json(&json!({"minSeverity":"info", "enableWorkflowTracking":true})),
        200,
    )
    .await;
    for body in [
        json!(["info", true]),
        json!(null),
        json!([]),
        json!({"minSeverity":"trace"}),
        json!({"maxLogs":1}),
        json!({"minSeverity":null}),
        json!({"enableWorkflowTracking":null}),
        json!({"enableWorkflowTracking":1}),
    ] {
        check(
            send(reqwest::Method::POST, "/settings/logging/config").json(&body),
            400,
        )
        .await;
    }
}
#[tokio::test]
async fn diagnostics_auth_aliases_clear_and_restart() {
    let (_directory, owner) = fixture_dir();
    let source = Arc::new(Records(Mutex::new(Some(vec![
        record(
            1,
            json!({"time":1,"level":30,"message":"one","method":"GET","duration":10}),
        ),
        record(
            2,
            json!({"time":2,"level":50,"message":"two","method":"POST","duration":20}),
        ),
    ]))));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let router = |flag| {
        diagnostics_router(
            AdminHttpConfig::from_startup(&origin, "default", flag).unwrap(),
            owner.accepted_reads().unwrap(),
            source.clone(),
            Arc::new(Unwatched),
            HttpMetrics::default(),
        )
    };
    let mut serving = Serving::start(listener, router(Some("1")));
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let send = |method, path: &str| {
        client
            .request(method, format!("{origin}{path}"))
            .header("origin", &origin)
            .header("cookie", "pp_session=read-fixture-secret")
    };
    assert_reads(&send, &client, &origin).await;
    assert_config(&send).await;
    check(
        client
            .delete(format!("{origin}/settings/logging/logs"))
            .header("cookie", "pp_session=read-fixture-secret"),
        403,
    )
    .await;
    let retained = Arc::downgrade(&source.0.lock().unwrap().as_ref().unwrap()[0].retained_file);
    check(send(reqwest::Method::DELETE, "/settings/logging/logs"), 200).await;
    let empty: Value = body(send(reqwest::Method::GET, "/api/v1/settings/logging/logs")).await;
    assert_eq!(empty, json!([]));
    source
        .0
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .push(record(3, json!({"time":3,"level":40,"message":"new"})));
    let new: Value = body(send(reqwest::Method::GET, "/settings/logging/logs")).await;
    assert_eq!(new.as_array().unwrap().len(), 1);
    *source.0.lock().unwrap() = None;
    assert!(retained.upgrade().is_some());
    check(send(reqwest::Method::GET, "/metrics"), 500).await;
    serving.stop().await.unwrap();
    assert!(retained.upgrade().is_none());
    *source.0.lock().unwrap() = Some(vec![record(
        3,
        json!({"time":3,"level":40,"message":"retained"}),
    )]);
    let listener = tokio::net::TcpListener::bind(origin.strip_prefix("http://").unwrap())
        .await
        .unwrap();
    serving = Serving::start(listener, router(Some("1")));
    let restarted: Value = body(send(reqwest::Method::GET, "/settings/logging/logs")).await;
    assert_eq!(restarted.as_array().unwrap().len(), 1);
    serving.stop().await.unwrap();
    let listener = tokio::net::TcpListener::bind(origin.strip_prefix("http://").unwrap())
        .await
        .unwrap();
    serving = Serving::start(listener, router(Some("0")));
    check(send(reqwest::Method::GET, "/metrics"), 404).await;
    serving.stop().await.unwrap();
    owner.shutdown().unwrap();
}

#[tokio::test]
async fn diagnostics_http_counters_durations_and_metrics_self_exclusion() {
    let (_directory, owner) = fixture_dir();
    let source = Arc::new(Records(Mutex::new(Some(Vec::new()))));
    let http = HttpMetrics::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let router = diagnostics_router(
        AdminHttpConfig::from_startup(&origin, "default", Some("1")).unwrap(),
        owner.accepted_reads().unwrap(),
        source.clone(),
        Arc::new(Unwatched),
        http.clone(),
    );
    let mut serving = Serving::start(listener, router);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let send = |method, path: &str| {
        client
            .request(method, format!("{origin}{path}"))
            .header("origin", &origin)
            .header("cookie", "pp_session=read-fixture-secret")
    };

    check(send(reqwest::Method::GET, "/settings/logging/stats"), 200).await;
    check(
        send(reqwest::Method::POST, "/settings/logging/config").json(&json!({"maxLogs": 1})),
        400,
    )
    .await;
    check(client.get(format!("{origin}/settings/logging/logs")), 401).await;
    check(
        client
            .delete(format!("{origin}/settings/logging/logs"))
            .header("cookie", "pp_session=read-fixture-secret"),
        403,
    )
    .await;

    let first = send(reqwest::Method::GET, "/metrics")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(first.contains("http_requests_total 4\n"), "{first}");
    assert!(first.contains("http_success_total 1\n"), "{first}");
    assert!(first.contains("http_errors_total 3\n"), "{first}");
    assert!(first.contains("http_error_rate 0.7500\n"), "{first}");
    assert!(
        first.contains("http_request_duration_ms_count 4\n"),
        "{first}"
    );

    // Scraping /metrics and /api/v1/metrics (even unauthenticated 401) must not count.
    check(client.get(format!("{origin}/metrics")), 401).await;
    let second = send(reqwest::Method::GET, "/api/v1/metrics")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(second.contains("http_requests_total 4\n"), "{second}");
    assert!(
        second.contains("http_request_duration_ms_count 4\n"),
        "{second}"
    );
    serving.stop().await.unwrap();

    // Deterministic quantiles and 1,000-sample cap on a fresh HttpMetrics.
    let bounded = HttpMetrics::default();
    for ms in 1_u64..=1200 {
        bounded.record(reqwest::StatusCode::OK, ms);
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let router = diagnostics_router(
        AdminHttpConfig::from_startup(&origin, "default", Some("1")).unwrap(),
        owner.accepted_reads().unwrap(),
        source,
        Arc::new(Unwatched),
        bounded,
    );
    let mut serving = Serving::start(listener, router);
    let metrics = client
        .get(format!("{origin}/metrics"))
        .header("origin", &origin)
        .header("cookie", "pp_session=read-fixture-secret")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(metrics.contains("http_requests_total 1200\n"), "{metrics}");
    assert!(metrics.contains("http_error_rate 0.0000\n"), "{metrics}");
    assert!(
        metrics.contains("http_request_duration_ms_sum 700500\n"),
        "{metrics}"
    );
    assert!(
        metrics.contains("http_request_duration_ms_count 1000\n"),
        "{metrics}"
    );
    assert!(
        metrics.contains("http_request_duration_ms{quantile=\"0.5\"} 701\n"),
        "{metrics}"
    );
    assert!(
        metrics.contains("http_request_duration_ms{quantile=\"0.95\"} 1151\n"),
        "{metrics}"
    );
    assert!(
        metrics.contains("http_request_duration_ms{quantile=\"0.99\"} 1191\n"),
        "{metrics}"
    );
    serving.stop().await.unwrap();
    owner.shutdown().unwrap();
}

#[tokio::test]
async fn diagnostics_domain_print_jobs_plan_progress_and_escaping() {
    let (directory, owner) = fixture_dir();
    let source = Arc::new(Records(Mutex::new(Some(Vec::new()))));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let router = diagnostics_router(
        AdminHttpConfig::from_startup(&origin, "default", Some("1")).unwrap(),
        owner.accepted_reads().unwrap(),
        source,
        Arc::new(Unwatched),
        HttpMetrics::default(),
    );
    let mut serving = Serving::start(listener, router);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let scrape = || async {
        let resp = client
            .get(format!("{origin}/metrics"))
            .header("origin", &origin)
            .header("cookie", "pp_session=read-fixture-secret")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        resp.text().await.unwrap()
    };

    // Empty print_jobs emits 0 defaults; fixture Build 1 is ready with 1 unit remaining.
    let initial = scrape().await;
    assert!(initial.contains("plates_sent_total 0\n"), "{initial}");
    assert!(initial.contains("plates_completed_total 0\n"), "{initial}");
    assert!(initial.contains("plates_failed_total 0\n"), "{initial}");
    assert!(initial.contains("filament_consumed_g 0\n"), "{initial}");
    assert!(
        initial.contains("plan_progress_collection_available 1\n"),
        "{initial}"
    );
    assert!(
        initial.contains(
            "plan_progress_state{plan_id=\"1\",plan_name=\"Tracked operational Build\",state=\"ready\"} 1\n"
        ),
        "{initial}"
    );
    assert!(
        initial
            .contains("parts_remaining{plan_id=\"1\",plan_name=\"Tracked operational Build\"} 1\n"),
        "{initial}"
    );

    with_db(directory.path(), |conn| {
        conn.execute(
            "UPDATE build_profiles SET name = ?1 WHERE id = 1",
            params!["A \"quote\" \\path\nnext"],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO build_profiles(id, tenant_id, name, archived_at) VALUES(2, 'default', 'Empty', NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO build_profiles(id, tenant_id, name, accepted_plan_version) VALUES(3, 'default', 'Dirty', 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO build_profiles(id, tenant_id, name) VALUES(4, 'default', 'Uninit')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO build_profiles(id, tenant_id, name) VALUES(5, 'default', 'Broken')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO build_profiles(id, tenant_id, name, archived_at) VALUES(6, 'default', 'Archived', '2026-11-01T00:00:00.000Z')",
            [],
        )
        .unwrap();
        // SHA256 of {"format":"plan-revision-parts-v1","parts":[]}
        let empty_digest = "f05f7793f1fa883b76b5999d31b520ada0ec8404c90b15487492906e14798523";
        for (rev_id, profile_id, digest) in [(10, 4, empty_digest), (11, 5, "leak_digest_code")] {
            conn.execute(
                "INSERT INTO plan_revisions(id, tenant_id, profile_id, revision_number, provenance_kind, digest_format, snapshot_digest, created_by, accepted_by, created_at, accepted_at) \
                 VALUES(?1, 'default', ?2, 1, 'legacy', 'plan-revision-parts-v1', ?3, 'u', 'u', '2026-11-01T00:00:00.000Z', '2026-11-01T00:00:00.000Z')",
                params![rev_id, profile_id, digest],
            )
            .unwrap();
            conn.execute(
                "UPDATE build_profiles SET accepted_plan_revision_id = ?1, accepted_plan_version = 1 WHERE id = ?2",
                params![rev_id, profile_id],
            )
            .unwrap();
        }
        let jobs = [
            ("j1", "default", "p\"1", "PLA\\+\n", "sent", Some(12.5)),
            ("j2", "default", "p\"1", "PLA\\+\n", "sent", Some(7.5)),
            ("j3", "default", "p2", "PETG", "completed", Some(25.0)),
            ("j4", "default", "p3", "ABS", "failed", Some(5.0)),
            ("j5", "foreign", "p2", "PETG", "completed", Some(500.0)),
        ];
        for (id, tenant, printer, material, status, grams) in jobs {
            conn.execute(
                "INSERT INTO print_jobs(id, tenant_id, profile_id, printer_id, material, status, filament_consumed_g, at) \
                 VALUES(?1, ?2, 1, ?3, ?4, ?5, ?6, '2026-11-12T08:00:00.000Z')",
                params![id, tenant, printer, material, status, grams],
            )
            .unwrap();
        }
    });

    let populated = scrape().await;
    assert!(
        populated.contains("plates_sent_total{printer_id=\"p\\\"1\",material=\"PLA\\\\+\\n\"} 2\n"),
        "{populated}"
    );
    assert!(
        populated.contains("plates_completed_total{printer_id=\"p2\",material=\"PETG\"} 1\n"),
        "{populated}"
    );
    assert!(
        populated.contains("plates_failed_total{printer_id=\"p3\",material=\"ABS\"} 1\n"),
        "{populated}"
    );
    assert!(
        populated.contains("filament_consumed_g 50\n"),
        "{populated}"
    );
    let escaped_name = r#"plan_name="A \"quote\" \\path\nnext""#;
    assert!(
        populated.contains(&format!(
            "plan_progress_state{{plan_id=\"1\",{escaped_name},state=\"ready\"}} 1\n"
        )),
        "{populated}"
    );
    assert!(
        populated
            .contains("plan_progress_state{plan_id=\"2\",plan_name=\"Empty\",state=\"empty\"} 1\n"),
        "{populated}"
    );
    assert!(
        populated.contains(
            "plan_progress_state{plan_id=\"3\",plan_name=\"Dirty\",state=\"compatibility_dirty\"} 1\n"
        ),
        "{populated}"
    );
    assert!(
        populated.contains(
            "plan_progress_state{plan_id=\"4\",plan_name=\"Uninit\",state=\"uninitialized\"} 1\n"
        ),
        "{populated}"
    );
    assert!(
        populated.contains(
            "plan_progress_state{plan_id=\"5\",plan_name=\"Broken\",state=\"integrity\"} 1\n"
        ),
        "{populated}"
    );
    assert!(
        populated.contains(&format!(
            "parts_remaining{{plan_id=\"1\",{escaped_name}}} 1\n"
        )),
        "{populated}"
    );
    assert!(!populated.contains("Archived"), "{populated}");
    assert!(!populated.contains("leak_digest_code"), "{populated}");
    assert!(!populated.contains("revision_digest"), "{populated}");
    assert!(!populated.contains("read-fixture-secret"), "{populated}");

    with_db(directory.path(), |conn| {
        conn.execute(
            "UPDATE print_progress SET completed = 1 WHERE part_id = 2",
            [],
        )
        .unwrap();
    });
    let zero_remaining = scrape().await;
    assert!(
        zero_remaining.contains(&format!(
            "parts_remaining{{plan_id=\"1\",{escaped_name}}} 0\n"
        )),
        "{zero_remaining}"
    );

    // Exceeding active plan bound reports plan_progress_collection_available 0
    // while keeping print_jobs and HTTP metrics intact.
    with_db(directory.path(), |conn| {
        let tx = conn.unchecked_transaction().unwrap();
        for idx in 100..1200 {
            tx.execute(
                "INSERT INTO build_profiles(id, tenant_id, name) VALUES(?1, 'default', ?2)",
                params![idx, format!("Overflow {idx}")],
            )
            .unwrap();
        }
        tx.commit().unwrap();
    });
    let unavailable = scrape().await;
    assert!(
        unavailable.contains("plan_progress_collection_available 0\n"),
        "{unavailable}"
    );
    assert!(
        !unavailable.contains("plan_progress_state{"),
        "{unavailable}"
    );
    assert!(!unavailable.contains("parts_remaining{"), "{unavailable}");
    assert!(
        unavailable.contains("plates_completed_total{printer_id=\"p2\",material=\"PETG\"} 1\n"),
        "{unavailable}"
    );

    serving.stop().await.unwrap();
    owner.shutdown().unwrap();
}

#[tokio::test]
async fn diagnostics_farm_feature_gate_and_watcher_counts() {
    let (directory, owner) = fixture_dir();
    let observations = Arc::new(FakeObservations::new());
    let source = Arc::new(Records(Mutex::new(Some(Vec::new()))));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let router = diagnostics_router(
        AdminHttpConfig::from_startup(&origin, "default", Some("1")).unwrap(),
        owner.accepted_reads().unwrap(),
        source,
        observations.clone(),
        HttpMetrics::default(),
    );
    let mut serving = Serving::start(listener, router);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let get_metrics = |path: &str| {
        client
            .get(format!("{origin}{path}"))
            .header("origin", &origin)
            .header("cookie", "pp_session=read-fixture-secret")
            .send()
    };

    with_db(directory.path(), |conn| {
        let fleet = json!([
            {"id": "p1", "name": "Idle", "integration_id": "m-idle"},
            {"id": "p2", "name": "Complete", "integration_id": "m-complete"},
            {"id": "p3", "name": "Printing", "integration_id": "m-printing"},
            {"id": "p4", "name": "Paused", "integration_id": "m-paused"},
            {"id": "p5", "name": "Offline", "integration_id": "m-offline"},
            {"id": "p6", "name": "Unavail", "integration_id": "m-unavail"}
        ]);
        let integrations = json!([
            {"id": "m-idle", "type": "moonraker", "config": {"base_url": "http://1.invalid"}},
            {"id": "m-complete", "type": "moonraker", "config": {"base_url": "http://2.invalid"}},
            {"id": "m-printing", "type": "moonraker", "config": {"base_url": "http://3.invalid"}},
            {"id": "m-paused", "type": "moonraker", "config": {"base_url": "http://4.invalid"}},
            {"id": "m-offline", "type": "moonraker", "config": {"base_url": "http://5.invalid"}},
            {"id": "m-unavail", "type": "moonraker", "config": {"base_url": "http://6.invalid"}}
        ]);
        set_setting(conn, "default", "printer.fleet", &fleet.to_string());
        set_setting(conn, "default", "integrations", &integrations.to_string());
        // Plan override must not enable global farm metrics when tenant Farm is off.
        set_setting(
            conn,
            "default",
            "feature_toggles:plan:1",
            r#"{"farm":true}"#,
        );
    });

    let off = get_metrics("/metrics").await.unwrap();
    assert_eq!(off.status(), 200);
    let off_text = off.text().await.unwrap();
    assert!(
        off_text.contains("# FEATURE_DISABLED: Feature farm is disabled."),
        "{off_text}"
    );
    assert!(!off_text.contains("printers_idle"), "{off_text}");
    assert!(!off_text.contains("printers_printing"), "{off_text}");
    assert_eq!(observations.calls.load(Ordering::SeqCst), 0);

    // Malformed toggles fail closed with 500 problem JSON on both /metrics and /api/v1/metrics.
    with_db(directory.path(), |conn| {
        set_setting(conn, "default", "feature_toggles", "{broken");
    });
    for path in ["/metrics", "/api/v1/metrics"] {
        let invalid = get_metrics(path).await.unwrap();
        assert_eq!(invalid.status(), 500, "{path}");
        assert_eq!(
            invalid.headers()["content-type"],
            "application/problem+json"
        );
        let body: Value = invalid.json().await.unwrap();
        assert_eq!(
            body,
            json!({
                "type": "urn:print-partner:problem:internal",
                "title": "Internal Error",
                "status": 500,
                "detail": "Stored feature toggles are invalid.",
                "code": "FEATURE_TOGGLES_INVALID"
            })
        );
    }
    assert_eq!(observations.calls.load(Ordering::SeqCst), 0);

    // Enabling tenant Farm counts observed idle/printing hosts and ignores Plan override=false.
    with_db(directory.path(), |conn| {
        set_setting(conn, "default", "feature_toggles", r#"{"farm":true}"#);
        set_setting(
            conn,
            "default",
            "feature_toggles:plan:1",
            r#"{"farm":false}"#,
        );
    });
    let on = get_metrics("/metrics").await.unwrap();
    assert_eq!(on.status(), 200);
    let on_text = on.text().await.unwrap();
    assert!(!on_text.contains("FEATURE_DISABLED"), "{on_text}");
    assert!(on_text.contains("printers_idle 2\n"), "{on_text}");
    assert!(on_text.contains("printers_printing 2\n"), "{on_text}");
    assert!(!on_text.contains("read-fixture-secret"), "{on_text}");
    assert_eq!(observations.calls.load(Ordering::SeqCst), 6);

    serving.stop().await.unwrap();
    owner.shutdown().unwrap();
}
