//! T-18 Pairing and Devices (GRE-2171) over HTTP: pairing codes, redemption
//! limits, the device list, and revocation that ends a live event stream.

use super::*;
use crate::auth::{AuthHttpConfig, CookieTransport, ProviderClient, ResetMailer, auth_router};
use pp_storage::auth::{AuthPolicy, FirstUserTenant, RegistrationPolicy, SessionTenantPolicy};
use reqwest::{Method, header::SET_COOKIE};
use serde_json::Value;
use std::sync::Mutex;

struct Logs(Mutex<Vec<String>>);
static LOGS: Logs = Logs(Mutex::new(Vec::new()));
impl log::Log for Logs {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }
    fn log(&self, record: &log::Record<'_>) {
        self.0
            .lock()
            .unwrap()
            .push(format!("{} {}", record.target(), record.args()));
    }
    fn flush(&self) {}
}

struct Server {
    _dir: tempfile::TempDir,
    owner: Option<WriterOwner>,
    origin: String,
    http: reqwest::Client,
    task: tokio::task::JoinHandle<()>,
}

impl Server {
    async fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let owner = WriterOwner::open(dir.path(), Limits::default()).unwrap().0;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let policy = AuthPolicy {
            registration: RegistrationPolicy::Open,
            session_tenant: SessionTenantPolicy::AccountTenant,
            first_user: FirstUserTenant::ClaimDefault,
        };
        let auth = owner
            .rebuild_auth_with_policy(policy, Default::default())
            .unwrap();
        let config =
            AuthHttpConfig::new(&origin, CookieTransport::LoopbackHttp, false, None, false)
                .unwrap();
        let events = App::open(
            AcceptedHttpConfig::from_startup(&origin, "default", Some("1")).unwrap(),
            owner.domain_events().unwrap(),
            StreamLimits {
                heartbeat: Duration::from_secs(60),
                ..StreamLimits::default()
            },
        )
        .unwrap();
        let app = auth_router(
            config,
            auth,
            ProviderClient::new(None, None).unwrap(),
            ResetMailer::disabled(),
        )
        .merge(router(events));
        let task = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await
            .unwrap();
        });
        Self {
            _dir: dir,
            owner: Some(owner),
            origin,
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            task,
        }
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        session: Option<&str>,
        body: Option<Value>,
    ) -> (u16, String, Option<String>) {
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.origin))
            .header("Origin", &self.origin)
            .header("User-Agent", "PairingTest/1.0");
        if let Some(session) = session {
            request = request.header("Cookie", format!("pp_session={session}"));
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.unwrap();
        let cookie = response
            .headers()
            .get_all(SET_COOKIE)
            .iter()
            .find_map(|value| {
                let value = value.to_str().ok()?.strip_prefix("pp_session=")?;
                Some(value.split(';').next()?.to_owned())
            });
        let status = response.status().as_u16();
        (status, response.text().await.unwrap(), cookie)
    }

    async fn status(&self, method: Method, path: &str, session: Option<&str>) -> u16 {
        self.call(method, path, session, None).await.0
    }

    async fn register(&self, email: &str) -> String {
        let body = json!({"email": email, "password": "ordinary-password"});
        let (status, _, cookie) = self
            .call(Method::POST, "/auth/register", None, Some(body))
            .await;
        assert_eq!(status, 200);
        cookie.unwrap()
    }

    async fn code(&self, session: &str) -> String {
        let (status, body, _) = self
            .call(Method::POST, "/auth/pairing-codes", Some(session), None)
            .await;
        assert_eq!(status, 201, "{body}");
        let body: Value = serde_json::from_str(&body).unwrap();
        let code = body["code"].as_str().unwrap().to_owned();
        assert_eq!(
            body["qr_url"],
            format!("{}/login#pairing-code={code}", self.origin)
        );
        assert_eq!(body["ttl_seconds"], 300);
        code
    }

    async fn redeem(&self, code: &str) -> (u16, String, Option<String>) {
        let body = json!({"code": code, "device_name": "  Shop tablet  "});
        self.call(Method::POST, "/auth/pairing-codes/redeem", None, Some(body))
            .await
    }

    async fn events(&self, session: &str) -> Frames {
        let response = self
            .http
            .get(format!("{}/api/v1/events", self.origin))
            .header("Origin", &self.origin)
            .header("Cookie", format!("pp_session={session}"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let mut frames = Frames {
            response,
            buffer: String::new(),
        };
        assert_eq!(frames.next().await.unwrap().event, "ready");
        frames
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
        if let Some(owner) = self.owner.take() {
            let _ = owner.shutdown();
        }
    }
}

#[tokio::test]
async fn ticket_t_18_pairing_redeem_list_and_revoke_close_the_revoked_stream_only() {
    let _ = log::set_logger(&LOGS);
    log::set_max_level(log::LevelFilter::Trace);
    let server = Server::start().await;
    let desktop = server.register("owner@example.com").await;
    let code = server.code(&desktop).await;
    assert!(code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit()));

    let (status, body, cookie) = server.redeem(&code).await;
    assert_eq!(status, 200, "{body}");
    let tablet = cookie.unwrap();
    assert!(!body.contains(&tablet) && !body.contains(&code));
    let paired: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(paired["device"]["device_name"], "Shop tablet");
    assert_eq!(paired["device"]["user_agent"], "PairingTest/1.0");
    assert_eq!(paired["user"]["user_id"], "default");
    let tablet_id = paired["device"]["id"].as_str().unwrap().to_owned();

    // Replay of the consumed code.
    let (status, body, cookie) = server.redeem(&code).await;
    assert_eq!((status, cookie), (401, None));
    assert!(body.contains("Invalid or expired pairing code") && !body.contains(&code));

    let (status, body, _) = server
        .call(Method::GET, "/settings/devices", Some(&desktop), None)
        .await;
    assert_eq!(status, 200);
    let listed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(listed["total"], 2);
    let digest = |token: &str| hex::encode(Sha256::digest(token));
    for secret in [
        &desktop,
        &tablet,
        &digest(&desktop),
        &digest(&tablet),
        &code,
    ] {
        assert!(!body.contains(secret.as_str()));
    }
    let current: Vec<_> = listed["devices"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|device| device["current"] == true)
        .collect();
    assert_eq!(current.len(), 1);
    assert_ne!(current[0]["id"], tablet_id);

    let mut tablet_stream = server.events(&tablet).await;
    let mut desktop_stream = server.events(&desktop).await;
    let path = format!("/settings/devices/{tablet_id}");
    // Another account can neither see nor revoke the device.
    let stranger = server.register("stranger@example.com").await;
    assert_eq!(
        server.status(Method::DELETE, &path, Some(&stranger)).await,
        404
    );
    let revoked_at = Instant::now();
    assert_eq!(
        server.status(Method::DELETE, &path, Some(&desktop)).await,
        200
    );
    // The heartbeat is 60 s, so only the revocation wake can end it.
    assert!(tablet_stream.next().await.is_none(), "revoked stream ends");
    assert!(revoked_at.elapsed() < Duration::from_secs(5));
    assert!(
        tokio::time::timeout(Duration::from_millis(300), desktop_stream.next())
            .await
            .is_err(),
        "the other session's stream stays open"
    );
    let me = Some(tablet.as_str());
    assert_eq!(server.status(Method::GET, "/auth/me", me).await, 401);
    assert_eq!(
        server.status(Method::GET, "/settings/devices", me).await,
        401
    );
    let me = Some(desktop.as_str());
    assert_eq!(server.status(Method::GET, "/auth/me", me).await, 200);
    assert_eq!(server.status(Method::DELETE, &path, me).await, 404);

    let logs = LOGS.0.lock().unwrap().join("\n");
    for secret in [
        &desktop,
        &tablet,
        &digest(&desktop),
        &digest(&tablet),
        &code,
    ] {
        assert!(!logs.contains(secret.as_str()), "a secret reached the log");
    }
}

#[tokio::test]
async fn ticket_t_18_redeem_is_rate_limited_and_guarded() {
    let server = Server::start().await;
    let desktop = server.register("limits@example.com").await;
    // Creating a code needs a session; versioned aliases stay unmounted.
    assert_eq!(
        server
            .status(Method::POST, "/auth/pairing-codes", None)
            .await,
        401
    );
    for path in ["/api/v1/auth/pairing-codes", "/api/v1/settings/devices"] {
        assert_eq!(server.status(Method::GET, path, Some(&desktop)).await, 404);
    }
    // A cross-origin redeem is refused before storage sees it.
    let refused = server
        .http
        .post(format!("{}/auth/pairing-codes/redeem", server.origin))
        .header("Origin", "http://evil.example")
        .json(&json!({"code": "123456"}))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 403);

    let code = server.code(&desktop).await;
    let wrong = format!("{:06}", (code.parse::<u32>().unwrap() + 1) % 1_000_000);
    for _ in 0..5 {
        assert_eq!(server.redeem(&wrong).await.0, 401);
    }
    let (status, body, cookie) = server.redeem(&code).await;
    assert_eq!((status, cookie), (429, None));
    assert!(!body.contains(&code));
}
