use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{Method, Request, StatusCode, header},
};
use pp_api::{
    admin::AdminHttpConfig,
    first_run::{
        FirstRunDataState, FirstRunImportSummary, FirstRunPort, FirstRunReadError, FirstRunStatus,
        first_run_router,
    },
};
use pp_storage::{Limits, WriterOwner};
use pp_testkit::Installation;
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
use tower::ServiceExt;

#[path = "support/auth_policy.rs"]
mod auth_policy;
#[path = "support/loopback.rs"]
mod loopback;

const COOKIE: &str = "pp_session=required-unit-fixture-secret";
const PATH: &str = "/api/v2/first-run";

struct FakePort {
    calls: AtomicUsize,
    outcome: Mutex<Result<FirstRunStatus, FirstRunReadError>>,
}

impl FakePort {
    fn returning(outcome: Result<FirstRunStatus, FirstRunReadError>) -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            outcome: Mutex::new(outcome),
        })
    }
}

impl FirstRunPort for FakePort {
    fn status(&self) -> Result<FirstRunStatus, FirstRunReadError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.outcome
            .lock()
            .expect("fake first-run port lock poisoned")
            .clone()
    }
}

fn fixture() -> (Installation, WriterOwner) {
    let data = Installation::with_authenticated_fixture().unwrap();
    let owner = WriterOwner::open(data.path(), Limits::default()).unwrap().0;
    (data, owner)
}

fn router(owner: &WriterOwner, port: Arc<dyn FirstRunPort>, flag: Option<&str>) -> axum::Router {
    first_run_router(
        AdminHttpConfig::from_startup(loopback::ORIGIN, "default", flag).unwrap(),
        owner
            .accepted_reads_with_policy(auth_policy::policy())
            .unwrap(),
        port,
    )
}

fn fresh_status() -> FirstRunStatus {
    FirstRunStatus {
        data_state: FirstRunDataState::Fresh,
        import_summary: None,
        sharing_off: true,
        explicit_listener: false,
    }
}

fn imported_status() -> FirstRunStatus {
    FirstRunStatus {
        data_state: FirstRunDataState::Imported,
        import_summary: Some(FirstRunImportSummary {
            complete: true,
            source_schema: 34,
            schema: 51,
            builds: 3,
            sources: 2,
            printers: 2,
            unmatched_prints: 2,
            rebased_sources: 2,
            sources_outside: 0,
            sources_missing: 0,
            verified_tables: 18,
            verified_rows: 42,
            files: 12,
            bytes: 4096,
        }),
        sharing_off: true,
        explicit_listener: true,
    }
}

#[tokio::test]
async fn ticket_t_35_first_run_route_returns_404_when_rebuild_flag_is_off() {
    let (_data, owner) = fixture();
    let port = FakePort::returning(Ok(fresh_status()));
    for flag in [None, Some("0"), Some("false"), Some("TRUE")] {
        let app = router(&owner, port.clone(), flag);
        let (status, _) = loopback::send(&app, "GET", PATH, None, Some(COOKIE)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "flag {flag:?}");
    }
    assert_eq!(port.calls.load(Ordering::SeqCst), 0);
    owner.shutdown().unwrap();
}

#[tokio::test]
async fn ticket_t_35_first_run_route_requires_valid_credentials_and_origin() {
    let (_data, owner) = fixture();
    let port = FakePort::returning(Ok(fresh_status()));
    let app = router(&owner, port.clone(), Some("1"));

    for cookie in [None, Some("pp_session=bogus-secret")] {
        let (status, body) = loopback::send(&app, "GET", PATH, None, cookie).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "cookie {cookie:?}");
        assert_eq!(
            pp_api::problem::without_envelope(body)["detail"],
            "Authentication required"
        );
    }

    let mut bad_origin = Request::builder()
        .method(Method::GET)
        .uri(PATH)
        .header("host", "127.0.0.1:4100")
        .header("origin", "http://other.invalid")
        .header("cookie", COOKIE)
        .body(Body::empty())
        .unwrap();
    bad_origin
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 50_000))));
    let response = app.clone().oneshot(bad_origin).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(port.calls.load(Ordering::SeqCst), 0);

    drop(app);
    owner.shutdown().unwrap();
}

#[tokio::test]
async fn ticket_t_35_first_run_route_returns_fresh_and_imported_with_no_store() {
    let (_data, owner) = fixture();
    let port = FakePort::returning(Ok(fresh_status()));
    let app = router(&owner, port.clone(), Some("1"));

    let request = Request::builder()
        .method(Method::GET)
        .uri(PATH)
        .header("cookie", COOKIE);
    let response = loopback::respond(&app, request, Vec::new()).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("private, no-store")
    );
    assert_eq!(
        response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/json; charset=utf-8")
    );
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 16)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        body,
        json!({
            "data_state": "fresh",
            "import_summary": null,
            "sharing_off": true,
            "explicit_listener": false,
        })
    );
    assert!(body.as_object().unwrap().contains_key("import_summary"));

    *port.outcome.lock().unwrap() = Ok(imported_status());
    let imported_req = Request::builder()
        .method(Method::GET)
        .uri(PATH)
        .header("cookie", COOKIE);
    let response = loopback::respond(&app, imported_req, Vec::new()).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("private, no-store")
    );
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 16)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        body,
        json!({
            "data_state": "imported",
            "import_summary": {
                "complete": true,
                "source_schema": 34,
                "schema": 51,
                "builds": 3,
                "sources": 2,
                "printers": 2,
                "unmatched_prints": 2,
                "rebased_sources": 2,
                "sources_outside": 0,
                "sources_missing": 0,
                "verified_tables": 18,
                "verified_rows": 42,
                "files": 12,
                "bytes": 4096,
            },
            "sharing_off": true,
            "explicit_listener": true,
        })
    );
    assert_eq!(port.calls.load(Ordering::SeqCst), 2);

    drop(app);
    owner.shutdown().unwrap();
}

#[tokio::test]
async fn ticket_t_35_first_run_route_unavailable_returns_500_without_path_leak() {
    let (_data, owner) = fixture();
    let port = FakePort::returning(Err(FirstRunReadError::Unavailable));
    let app = router(&owner, port.clone(), Some("1"));

    let request = Request::builder()
        .method(Method::GET)
        .uri(PATH)
        .header("cookie", COOKIE);
    let response = loopback::respond(&app, request, Vec::new()).await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        response
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("private, no-store")
    );
    assert_eq!(
        response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/problem+json")
    );
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 16)
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&bytes);
    assert!(!text.contains('/') && !text.contains('\\'), "{text}");
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["code"], "first_run_unavailable");
    assert_eq!(body["detail"], "Could not inspect first-run status");
    assert_eq!(port.calls.load(Ordering::SeqCst), 1);

    drop(app);
    owner.shutdown().unwrap();
}
