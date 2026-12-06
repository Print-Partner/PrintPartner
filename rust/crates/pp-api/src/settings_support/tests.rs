//! GRE-1419: the update-check fetch holds no admission permit, and unmatched
//! paths never reach the settings gate.
//!
//! A test route behind a clone of the same `Gate` shares its 64-slot
//! admission semaphore, so the test can fill every slot with requests it
//! holds open, and a loopback fake stands in for the GitHub release API.
use super::*;
use crate::update_check::UpdateCheck;
use axum::{
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{Method, Request},
};
use pp_storage::{
    Limits, WriterOwner,
    auth::{AuthPolicy, FirstUserTenant, RegistrationPolicy, SessionTenantPolicy},
};
use tokio::sync::{Semaphore, mpsc};
use tower::ServiceExt;

const ORIGIN: &str = "http://127.0.0.1:4173";
const HOST: &str = "127.0.0.1:4173";
const FOREIGN: &str = "http://attacker.example";
const COOKIE: &str = "pp_session=read-fixture-secret";
const PERMITS: usize = 64;
const PATIENCE: Duration = Duration::from_secs(10);

/// Status, `content-type` and body.
type Reply = (u16, Option<String>, Vec<u8>);

/// Signals each arrival, then waits until the test adds a permit to `release`.
#[derive(Clone)]
struct Hold {
    entered: mpsc::UnboundedSender<()>,
    release: Arc<Semaphore>,
}

impl Hold {
    fn new() -> (Self, mpsc::UnboundedReceiver<()>) {
        let (entered, arrivals) = mpsc::unbounded_channel();
        let release = Arc::new(Semaphore::new(0));
        (Self { entered, release }, arrivals)
    }

    async fn wait(&self) {
        self.entered.send(()).unwrap();
        let _released = self.release.acquire().await.unwrap();
    }

    fn release_all(&self) {
        self.release.add_permits(Semaphore::MAX_PERMITS / 2);
    }
}

struct Fixture {
    _directory: tempfile::TempDir,
    owner: WriterOwner,
    gate: Gate,
    wait: Duration,
    settings: AppSettingsClient,
}

impl Fixture {
    fn open() -> Self {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(
            directory.path().join("print-partner.db"),
            include_bytes!("../../../pp-storage/tests/fixtures/accepted-plan-node.db"),
        )
        .unwrap();
        let (owner, _) = WriterOwner::open(directory.path(), Limits::default()).unwrap();
        let policy = AuthPolicy {
            registration: RegistrationPolicy::Open,
            session_tenant: SessionTenantPolicy::AccountTenant,
            first_user: FirstUserTenant::NewUser,
        };
        let settings = owner.app_settings_with_policy(policy).unwrap();
        let mut config = AdminHttpConfig::from_startup(ORIGIN, "default", Some("1")).unwrap();
        config.wait = Duration::from_secs(5);
        let (gate, wait) = Gate::with_wait(config, owner.accepted_reads().unwrap()).unwrap();
        Self {
            _directory: directory,
            owner,
            gate,
            wait,
            settings,
        }
    }

    /// The support routes, a `/test/hold` route behind the same gate, and the
    /// one product-wide fallback as `pp-core`'s product router sets it. The
    /// support routes merge into a router that already has that fallback, so
    /// a fallback of their own would panic here.
    fn product(&self, updates: UpdateCheck, hold: &Hold) -> Router {
        let hold = hold.clone();
        let held = self.gate.clone().guard(Router::new().route(
            "/test/hold",
            get(move || {
                let hold = hold.clone();
                async move {
                    hold.wait().await;
                    StatusCode::OK
                }
            }),
        ));
        Router::new()
            .fallback(|| async { StatusCode::NOT_FOUND })
            .merge(gated_routes(
                self.gate.clone(),
                self.wait,
                self.settings.clone(),
                Arc::new(updates),
            ))
            .merge(held)
    }

    fn stop(self) {
        self.owner.shutdown().unwrap();
    }
}

/// `origin` `None` omits the header; `cookie` false sends no credential.
async fn send(
    router: &Router,
    method: Method,
    path: &str,
    origin: Option<&str>,
    cookie: bool,
) -> Reply {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .extension(ConnectInfo(std::net::SocketAddr::from((
            [127, 0, 0, 1],
            40000,
        ))))
        .header("host", HOST);
    if let Some(origin) = origin {
        request = request.header("origin", origin);
    }
    if cookie {
        request = request.header("cookie", COOKIE);
    }
    let response = tokio::time::timeout(
        PATIENCE,
        router.clone().oneshot(request.body(Body::empty()).unwrap()),
    )
    .await
    .expect("request answered")
    .unwrap();
    let status = response.status().as_u16();
    let content_type = response
        .headers()
        .get("content-type")
        .map(|value| value.to_str().unwrap().to_owned());
    let body = to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap()
        .to_vec();
    (status, content_type, body)
}

/// Starts `/test/hold` requests one at a time until all 64 admission slots
/// are held, each admitted before the next starts.
async fn fill_admission(
    router: &Router,
    arrivals: &mut mpsc::UnboundedReceiver<()>,
) -> Vec<tokio::task::JoinHandle<Reply>> {
    let mut held = Vec::with_capacity(PERMITS);
    for _ in 0..PERMITS {
        let router = router.clone();
        held.push(tokio::spawn(async move {
            send(&router, Method::GET, "/test/hold", Some(ORIGIN), true).await
        }));
        tokio::time::timeout(PATIENCE, arrivals.recv())
            .await
            .expect("held request admitted")
            .unwrap();
    }
    held
}

async fn assert_released(held: Vec<tokio::task::JoinHandle<Reply>>) {
    for request in held {
        assert_eq!(request.await.unwrap().0, 200);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn settings_support_update_check_fetch_holds_no_admission_permit() {
    let fixture = Fixture::open();
    let (upstream, mut fetches) = Hold::new();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/release", listener.local_addr().unwrap());
    let release = upstream.clone();
    let mut fake = crate::serving::Serving::start(
        listener,
        Router::new().route(
            "/release",
            get(move || {
                let release = release.clone();
                async move {
                    release.wait().await;
                    axum::Json(json!({"tag_name": "v99.0.0"}))
                }
            }),
        ),
    );
    let (hold, mut arrivals) = Hold::new();
    let router = fixture.product(UpdateCheck::fake(endpoint), &hold);

    let check = {
        let router = router.clone();
        tokio::spawn(async move {
            send(
                &router,
                Method::GET,
                "/settings/update-check?refresh=1",
                Some(ORIGIN),
                true,
            )
            .await
        })
    };
    tokio::time::timeout(PATIENCE, fetches.recv())
        .await
        .expect("update check reached the fake")
        .unwrap();

    // With the fetch in flight, all 64 slots are still free to take.
    let held = fill_admission(&router, &mut arrivals).await;
    let (status, content_type, _) =
        send(&router, Method::GET, "/test/hold", Some(ORIGIN), true).await;
    assert_eq!(status, 503, "the 65th request finds every slot held");
    assert_eq!(content_type.as_deref(), Some("application/problem+json"));
    assert_eq!(
        send(&router, Method::GET, "/help/workflow", Some(ORIGIN), true)
            .await
            .0,
        503
    );

    upstream.release_all();
    let (status, _, body) = check.await.unwrap();
    assert_eq!(status, 200);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["enabled"], true);
    assert_eq!(body["latest_version"], "v99.0.0");
    hold.release_all();
    assert_released(held).await;
    fake.stop().await.unwrap();
    fixture.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn settings_support_unmatched_paths_skip_the_full_gate_and_origin_check() {
    let fixture = Fixture::open();
    let (hold, mut arrivals) = Hold::new();
    let router = fixture.product(UpdateCheck::fake("http://127.0.0.1:9/".into()), &hold);
    let held = fill_admission(&router, &mut arrivals).await;

    for (method, path, origin) in [
        (Method::GET, "/no-such-route", None),
        (Method::GET, "/api/v1/no-such-route", Some(ORIGIN)),
        (Method::POST, "/settings/no-such-route", None),
        (Method::POST, "/api/v1/help/no-such-route", Some(FOREIGN)),
        (
            Method::DELETE,
            "/settings/printer-plan-bindings/1/extra",
            Some(FOREIGN),
        ),
        (Method::PUT, "/settings/update-check/extra", None),
    ] {
        let (status, content_type, body) = send(&router, method.clone(), path, origin, false).await;
        assert_eq!(status, 404, "{method} {path}");
        assert_eq!(content_type, None, "{method} {path}");
        assert!(body.is_empty(), "{method} {path}");
    }
    // Registered routes still meet the full gate first.
    for path in ["/help/workflow", "/api/v1/settings/printer-plan-bindings"] {
        assert_eq!(
            send(&router, Method::GET, path, Some(ORIGIN), true).await.0,
            503,
            "{path}"
        );
    }

    hold.release_all();
    assert_released(held).await;
    // With slots free again, registered routes keep their Origin and
    // credential contracts.
    for (method, path, origin, cookie, expected) in [
        (Method::GET, "/help/workflow", Some(ORIGIN), false, 401),
        (
            Method::GET,
            "/settings/update-check",
            Some(ORIGIN),
            false,
            401,
        ),
        (
            Method::GET,
            "/settings/update-check",
            Some(FOREIGN),
            true,
            403,
        ),
        (
            Method::PUT,
            "/settings/printer-plan-bindings",
            Some(FOREIGN),
            true,
            403,
        ),
        (
            Method::DELETE,
            "/api/v1/settings/printer-plan-bindings/1",
            None,
            true,
            403,
        ),
        (Method::GET, "/help/workflow", Some(ORIGIN), true, 200),
    ] {
        let (status, content_type, _) = send(&router, method.clone(), path, origin, cookie).await;
        assert_eq!(status, expected, "{method} {path}");
        if expected != 200 {
            assert_eq!(
                content_type.as_deref(),
                Some("application/problem+json"),
                "{method} {path}"
            );
        }
    }
    fixture.stop();
}
