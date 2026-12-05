//! GRE-406 (`T-17-credentials`): gate-free HTTP-boundary credential lifecycle,
//! legacy Node `scrypt` -> Argon2id rehash and restart survival, reset-token
//! CAS and session revocation, hostile hash cost bounds, OAuth state/origin/
//! identity branches, and single-writer/CSRF guard proofs against `auth_router`
//! backed by `WriterOwner`.

use axum::{
    Router,
    body::Body,
    extract::ConnectInfo,
    http::{HeaderMap, HeaderName, HeaderValue, Request as HttpRequest},
    middleware::{self, Next},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use pp_api::{
    NetworkAdmission,
    auth::{
        AuthHttpConfig, CookieTransport, OAuthCredentials, ProviderClient, ResetMailer, auth_router,
    },
};
use pp_storage::{
    Limits, Setting, SettingCommand, WriterOwner,
    auth::{
        AuthClient, AuthPolicy, FirstUserTenant, Outcome, Provider, RegistrationPolicy,
        Request as AuthRequest, Secret, SessionTenantPolicy,
    },
};
use reqwest::{Client, Method, Response, Url};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    net::SocketAddr,
    path::Path,
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};
use tokio::{sync::Barrier, task::JoinSet};
use tower::ServiceExt;

#[path = "../../pp-storage/tests/common/scratch.rs"]
mod scratch;
use scratch::Scratch;

const NODE_SCRYPT_HASH: &str = include_str!("../../pp-storage/tests/node-scrypt.txt");
const NODE_SCRYPT_PASSWORD: &str = "legacy-🖨️-password";

#[derive(Clone, Copy)]
struct Options {
    registration: RegistrationPolicy,
    first_user: FirstUserTenant,
    session_tenant: SessionTenantPolicy,
    multi_user: bool,
    dev_reset_exposure: bool,
    public_origin: Option<&'static str>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            registration: RegistrationPolicy::Open,
            first_user: FirstUserTenant::NewUser,
            session_tenant: SessionTenantPolicy::AccountTenant,
            multi_user: false,
            dev_reset_exposure: false,
            public_origin: None,
        }
    }
}

struct Server {
    origin: String,
    host: String,
    client: Client,
    owner: WriterOwner,
    auth: AuthClient,
    options: Options,
    task: tokio::task::JoinHandle<()>,
    shutdown: tokio::sync::oneshot::Sender<()>,
    /// Last field: removed only after `owner` drops, even on panic.
    directory: Scratch,
}

impl Server {
    async fn start(options: Options, providers: ProviderClient) -> Self {
        let directory = Scratch::new("pp-t17-creds-");
        let owner = WriterOwner::open(&directory, Limits::default()).unwrap().0;
        Self::from_owner(owner, directory, options, providers).await
    }

    async fn from_owner(
        owner: WriterOwner,
        directory: Scratch,
        options: Options,
        providers: ProviderClient,
    ) -> Self {
        let auth = owner
            .auth_with_policy(AuthPolicy {
                registration: options.registration,
                first_user: options.first_user,
                session_tenant: options.session_tenant,
            })
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let origin = format!("http://{address}");
        let host = address.to_string();
        let router = auth_router(
            AuthHttpConfig::new(
                &origin,
                CookieTransport::LoopbackHttp,
                options.multi_user,
                options.public_origin,
                options.dev_reset_exposure,
            )
            .unwrap(),
            auth.clone(),
            providers,
            ResetMailer::disabled(),
        );
        let (shutdown, rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(async {
                let _ = rx.await;
            })
            .await
            .unwrap();
        });
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap();
        Self {
            origin,
            host,
            client,
            owner,
            auth,
            options,
            task,
            shutdown,
            directory,
        }
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        cookie: Option<&str>,
    ) -> Response {
        let mut request = self
            .client
            .request(method, format!("{}{path}", self.origin))
            .header("Origin", &self.origin);
        if let Some(body) = body {
            request = request.json(&body);
        }
        if let Some(cookie) = cookie {
            request = request.header("Cookie", cookie);
        }
        request.send().await.unwrap()
    }

    async fn register_with(&self, email: &str, password: &str, display_name: &str) -> Response {
        self.send(
            Method::POST,
            "/auth/register",
            Some(json!({
                "email": email,
                "password": password,
                "display_name": display_name,
                "tenant_id": "forged-tenant",
                "is_admin": false,
            })),
            None,
        )
        .await
    }

    async fn login(&self, email: &str, password: &str) -> Response {
        self.send(
            Method::POST,
            "/auth/login",
            Some(json!({"email": email, "password": password})),
            None,
        )
        .await
    }

    async fn stop(self) -> Scratch {
        self.shutdown.send(()).unwrap();
        self.task.await.unwrap();
        self.owner.shutdown().unwrap();
        self.directory
    }

    async fn restart(self, providers: ProviderClient) -> Self {
        let options = self.options;
        let directory = self.stop().await;
        let owner = WriterOwner::open(&directory, Limits::default()).unwrap().0;
        Self::from_owner(owner, directory, options, providers).await
    }

    async fn close(self) {
        drop(self.stop().await);
    }
}

fn empty_providers() -> ProviderClient {
    ProviderClient::new(None, None).unwrap()
}

fn configured_providers() -> ProviderClient {
    let creds = |id: &str| {
        OAuthCredentials::new(id.to_owned(), Secret::new("fixture-oauth-secret".into())).unwrap()
    };
    ProviderClient::new(
        Some(creds("t17-github-client")),
        Some(creds("t17-discord-client")),
    )
    .unwrap()
}

fn session_cookie(response: &Response) -> String {
    let set_cookie = response
        .headers()
        .get("set-cookie")
        .expect("missing set-cookie")
        .to_str()
        .unwrap();
    let pair = pp_testkit::session_cookie(set_cookie);
    assert!(
        pair.starts_with("pp_session="),
        "unexpected cookie {set_cookie}"
    );
    pair
}

fn session_token(cookie: &str) -> &str {
    cookie.strip_prefix("pp_session=").unwrap()
}

fn set_cookie_header(response: &Response) -> &str {
    response.headers()["set-cookie"].to_str().unwrap()
}

async fn json_body(response: Response) -> (u16, Value) {
    let status = response.status().as_u16();
    let value: Value = response.json().await.unwrap();
    (status, pp_api::problem::without_envelope(value))
}

fn sha256_hex(raw: &str) -> String {
    hex::encode(Sha256::digest(raw.as_bytes()))
}

fn db_open(dir: &Path) -> Connection {
    let db = Connection::open(dir.join("print-partner.db")).unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    db
}

fn db_count(dir: &Path, table: &str) -> i64 {
    db_open(dir)
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap()
}

fn db_password_hash(dir: &Path, email: &str) -> String {
    db_open(dir)
        .query_row(
            "SELECT password_hash FROM users WHERE email=?1",
            [email],
            |row| row.get(0),
        )
        .unwrap()
}

fn db_set_password_hash(dir: &Path, email: &str, hash: &str) {
    let updated = db_open(dir)
        .execute(
            "UPDATE users SET password_hash=?1 WHERE email=?2",
            params![hash, email],
        )
        .unwrap();
    assert_eq!(updated, 1, "expected user row for {email}");
}

async fn submit_auth(auth: &AuthClient, request: AuthRequest) -> anyhow::Result<Outcome> {
    let auth = auth.clone();
    tokio::task::spawn_blocking(move || {
        auth.submit(
            request,
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(5),
        )?
        .recv()
        .unwrap()
    })
    .await
    .unwrap()
}

async fn oneshot_hit(
    router: &Router,
    peer: &str,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, HeaderMap, Value) {
    let mut request = HttpRequest::builder()
        .method(method)
        .uri(path)
        .body(Body::from(body.to_owned()))
        .unwrap();
    for (name, value) in headers {
        request.headers_mut().append(
            HeaderName::from_bytes(name.as_bytes()).unwrap(),
            HeaderValue::from_str(value).unwrap(),
        );
    }
    request
        .extensions_mut()
        .insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let json = serde_json::from_slice::<Value>(&bytes)
        .map(pp_api::problem::without_envelope)
        .unwrap_or(Value::Null);
    (status, headers, json)
}

#[tokio::test]
async fn ticket_t_17_credentials_full_lifecycle_and_restart_persistence() {
    let options = Options {
        registration: RegistrationPolicy::FirstAccountOnly,
        first_user: FirstUserTenant::NewUser,
        session_tenant: SessionTenantPolicy::SingleAccountDefault,
        ..Options::default()
    };
    let server = Server::start(options, empty_providers()).await;

    let (st, status_body) =
        json_body(server.send(Method::GET, "/auth/status", None, None).await).await;
    assert_eq!(st, 200);
    assert_eq!(status_body["setup_required"], true);
    assert!(status_body.get("recovery_email_available").is_none());

    let (st, me_unauth) = json_body(server.send(Method::GET, "/auth/me", None, None).await).await;
    assert_eq!(st, 401);
    assert_eq!(me_unauth["detail"], "Not authenticated");

    let (st, health_before) =
        json_body(server.send(Method::GET, "/health", None, None).await).await;
    assert_eq!(st, 200);
    assert_eq!(health_before["ok"], true);
    assert_eq!(health_before["authentication_required"], true);
    assert_eq!(health_before["authenticated"], false);
    assert_eq!(health_before["single_user_setup_required"], true);
    assert_eq!(health_before["registration_open"], true);

    for (email, pass) in [
        ("missing-at", "valid-password-1"),
        ("owner@example.com", "short"),
        ("owner@example.com", &"x".repeat(4097)),
    ] {
        let resp = server.register_with(email, pass, "Owner").await;
        assert_eq!(resp.status(), 400);
    }

    let reg = server
        .register_with("  OWNER@Example.COM  ", "initial-pass-1234", "\u{feff}  ")
        .await;
    assert_eq!(reg.status(), 200);
    let reg_set_cookie = set_cookie_header(&reg).to_owned();
    assert!(reg_set_cookie.contains("HttpOnly"));
    assert!(reg_set_cookie.contains("SameSite=Lax"));
    assert!(reg_set_cookie.contains("Path=/"));
    assert!(reg_set_cookie.contains("Max-Age=1209600"));
    assert!(!reg_set_cookie.contains("Secure"));
    let cookie1 = session_cookie(&reg);
    let (_, reg_body) = json_body(reg).await;
    let owner_id = reg_body["user"]["user_id"].as_str().unwrap().to_owned();
    assert_eq!(owner_id.len(), 36);
    assert_ne!(owner_id, "default");
    assert_eq!(reg_body["user"]["email"], "owner@example.com");
    assert_eq!(reg_body["user"]["login"], "owner@example.com");
    assert_eq!(reg_body["user"]["display_name"], "owner");
    assert_eq!(reg_body["user"]["provider"], "email");
    assert_eq!(reg_body["user"]["is_admin"], true);
    assert_eq!(reg_body["user"]["hasPassword"], true);
    assert!(reg_body["user"].get("tenant_id").is_none());
    assert!(reg_body["user"].get("password_hash").is_none());
    assert!(reg_body["user"].get("hash").is_none());

    let (_, after_status) =
        json_body(server.send(Method::GET, "/auth/status", None, None).await).await;
    assert_eq!(after_status["setup_required"], false);

    // In FirstAccountOnly mode, registration_allowed runs before duplicate-email checks -> 403.
    for dup_email in ["owner@example.com", "second@example.com"] {
        assert_eq!(
            server
                .register_with(dup_email, "initial-pass-1234", "Dup")
                .await
                .status(),
            403
        );
    }

    let (st, me_body) = json_body(
        server
            .send(Method::GET, "/auth/me", None, Some(&cookie1))
            .await,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(me_body["user"]["user_id"], owner_id);
    assert_eq!(me_body["multi_user"], false);

    let (st, health_auth) = json_body(
        server
            .send(Method::GET, "/health", None, Some(&cookie1))
            .await,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(health_auth["authenticated"], true);
    assert_eq!(health_auth["single_user_setup_required"], false);
    assert_eq!(health_auth["registration_open"], false);

    // Second login creates an independent session; logout revokes only cookie1.
    let login2 = server.login("owner@example.com", "initial-pass-1234").await;
    assert_eq!(login2.status(), 200);
    let cookie2 = session_cookie(&login2);
    assert_ne!(cookie1, cookie2);

    let logout = server
        .send(
            Method::POST,
            "/auth/logout",
            Some(json!({})),
            Some(&cookie1),
        )
        .await;
    assert_eq!(logout.status(), 200);
    let logout_cookie = set_cookie_header(&logout).to_owned();
    assert!(logout_cookie.starts_with("pp_session=;"));
    assert!(logout_cookie.contains("Max-Age=0"));
    assert_eq!(json_body(logout).await.1, json!({"ok": true}));
    assert_eq!(
        server
            .send(Method::GET, "/auth/me", None, Some(&cookie1))
            .await
            .status(),
        401
    );
    assert_eq!(
        server
            .send(Method::GET, "/auth/me", None, Some(&cookie2))
            .await
            .status(),
        200
    );

    // Change password: auth checked before body, wrong current -> 401, valid rotates session.
    assert_eq!(
        server
            .send(Method::POST, "/auth/change-password", Some(json!({})), None)
            .await
            .status(),
        401
    );
    let (st, wrong_cur) = json_body(
        server
            .send(
                Method::POST,
                "/auth/change-password",
                Some(json!({
                    "current_password": "wrong-password",
                    "new_password": "rotated-pass-5678",
                })),
                Some(&cookie2),
            )
            .await,
    )
    .await;
    assert_eq!(st, 401);
    assert_eq!(wrong_cur["code"], "current_password_rejected");
    assert_eq!(
        server
            .send(
                Method::POST,
                "/auth/change-password",
                Some(json!({
                    "current_password": "initial-pass-1234",
                    "new_password": "short",
                })),
                Some(&cookie2),
            )
            .await
            .status(),
        400
    );

    let changed = server
        .send(
            Method::POST,
            "/auth/change-password",
            Some(json!({
                "current_password": "initial-pass-1234",
                "new_password": "rotated-pass-5678",
            })),
            Some(&cookie2),
        )
        .await;
    assert_eq!(changed.status(), 200);
    let cookie_rotated = session_cookie(&changed);
    assert_ne!(cookie_rotated, cookie2);
    assert_eq!(json_body(changed).await.1, json!({"ok": true}));
    assert_eq!(
        server
            .send(Method::GET, "/auth/me", None, Some(&cookie2))
            .await
            .status(),
        401
    );
    assert_eq!(
        server
            .send(Method::GET, "/auth/me", None, Some(&cookie_rotated))
            .await
            .status(),
        200
    );
    assert_eq!(
        server
            .login("owner@example.com", "initial-pass-1234")
            .await
            .status(),
        401
    );

    // API key create -> list -> regenerate -> revoke under the rotated session.
    let key_resp = server
        .send(
            Method::POST,
            "/settings/api-keys",
            Some(json!({})),
            Some(&cookie_rotated),
        )
        .await;
    assert_eq!(key_resp.status(), 201);
    let (_, key_json) = json_body(key_resp).await;
    let key_id = key_json["id"].as_str().unwrap().to_owned();
    let raw_key = key_json["key"].as_str().unwrap().to_owned();
    assert!(raw_key.starts_with("ppk_"));
    let (st, regen_json) = json_body(
        server
            .send(
                Method::POST,
                &format!("/settings/api-keys/{key_id}/regenerate"),
                Some(json!({})),
                Some(&cookie_rotated),
            )
            .await,
    )
    .await;
    assert_eq!(st, 201);
    let regen_id = regen_json["id"].as_str().unwrap().to_owned();
    assert_ne!(regen_id, key_id);
    assert_eq!(
        server
            .send(
                Method::DELETE,
                &format!("/settings/api-keys/{regen_id}"),
                None,
                Some(&cookie_rotated),
            )
            .await
            .status(),
        200
    );

    // Full WriterOwner shutdown, inspect SQLite at rest, then reopen and verify persistence.
    let dir = server.stop().await;
    let stored_hash = db_password_hash(&dir, "owner@example.com");
    assert!(stored_hash.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"));
    assert!(!stored_hash.contains("rotated-pass-5678"));
    let stored_sessions: Vec<String> = db_open(&dir)
        .prepare("SELECT id FROM sessions")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        stored_sessions,
        vec![sha256_hex(session_token(&cookie_rotated))]
    );
    assert_ne!(stored_sessions[0], session_token(&cookie_rotated));

    let owner = WriterOwner::open(&dir, Limits::default()).unwrap().0;
    let server = Server::from_owner(owner, dir, options, empty_providers()).await;
    assert_eq!(
        server
            .send(Method::GET, "/auth/me", None, Some(&cookie1))
            .await
            .status(),
        401
    );
    assert_eq!(
        server
            .send(Method::GET, "/auth/me", None, Some(&cookie2))
            .await
            .status(),
        401
    );
    assert_eq!(
        server
            .send(Method::GET, "/auth/me", None, Some(&cookie_rotated))
            .await
            .status(),
        200
    );
    assert_eq!(
        server
            .login("owner@example.com", "initial-pass-1234")
            .await
            .status(),
        401
    );
    let login_after = server.login("owner@example.com", "rotated-pass-5678").await;
    assert_eq!(login_after.status(), 200);
    let cookie_after = session_cookie(&login_after);

    let (st, key_list) = json_body(
        server
            .send(Method::GET, "/settings/api-keys", None, Some(&cookie_after))
            .await,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(key_list["total"], 2);
    assert!(!key_list.to_string().contains(&raw_key));
    assert!(!key_list.to_string().contains("keyHash"));

    assert_eq!(
        server
            .send(
                Method::POST,
                "/auth/logout",
                Some(json!({})),
                Some(&cookie_after),
            )
            .await
            .status(),
        200
    );
    assert_eq!(
        server
            .send(Method::GET, "/auth/me", None, Some(&cookie_after))
            .await
            .status(),
        401
    );

    let server = server.restart(empty_providers()).await;
    assert_eq!(
        server
            .send(Method::GET, "/auth/me", None, Some(&cookie_after))
            .await
            .status(),
        401
    );

    // Secure CookieTransport emits `; Secure` on session cookies.
    let secure_router = auth_router(
        AuthHttpConfig::new(
            "https://127.0.0.1:8443",
            CookieTransport::Secure,
            false,
            None,
            false,
        )
        .unwrap(),
        server.auth.clone(),
        empty_providers(),
        ResetMailer::disabled(),
    );
    let (st, headers, _) = oneshot_hit(
        &secure_router,
        "127.0.0.1:41000",
        "POST",
        "/auth/login",
        &[
            ("host", "127.0.0.1:8443"),
            ("origin", "https://127.0.0.1:8443"),
            ("content-type", "application/json"),
        ],
        r#"{"email":"owner@example.com","password":"rotated-pass-5678"}"#,
    )
    .await;
    assert_eq!(st, 200);
    assert!(
        headers["set-cookie"]
            .to_str()
            .unwrap()
            .contains("; HttpOnly; SameSite=Lax; Secure")
    );

    server.close().await;
}

#[tokio::test]
async fn ticket_t_17_credentials_legacy_scrypt_rehash_and_restart() {
    let options = Options {
        registration: RegistrationPolicy::Open,
        first_user: FirstUserTenant::NewUser,
        session_tenant: SessionTenantPolicy::AccountTenant,
        multi_user: true,
        ..Options::default()
    };
    let server = Server::start(options, empty_providers()).await;
    assert_eq!(
        server
            .register_with("legacy-single@example.com", "temporary-1234", "Legacy One")
            .await
            .status(),
        200
    );
    assert_eq!(
        server
            .register_with("legacy-race@example.com", "temporary-1234", "Legacy Race")
            .await
            .status(),
        200
    );
    let dir = server.stop().await;

    let legacy_scrypt = NODE_SCRYPT_HASH.trim();
    assert!(legacy_scrypt.starts_with("scrypt:16384:8:1:"));
    db_set_password_hash(&dir, "legacy-single@example.com", legacy_scrypt);
    db_set_password_hash(&dir, "legacy-race@example.com", legacy_scrypt);
    db_open(&dir).execute("DELETE FROM sessions", []).unwrap();

    // Reopen pure-Rust WriterOwner + auth_router (no Node writer present).
    let owner = WriterOwner::open(&dir, Limits::default()).unwrap().0;
    let server = Server::from_owner(owner, dir, options, empty_providers()).await;

    // Wrong password returns 401 and leaves Node scrypt hash untouched.
    let (st, bad) = json_body(
        server
            .login("legacy-single@example.com", "wrong-password")
            .await,
    )
    .await;
    assert_eq!(st, 401);
    assert_eq!(bad["detail"], "Invalid email or password");
    assert_eq!(
        db_password_hash(&server.directory, "legacy-single@example.com"),
        legacy_scrypt
    );
    assert_eq!(db_count(&server.directory, "sessions"), 0);

    // Valid password returns 200 and transparently upgrades SQLite row to $argon2id$.
    let ok_login = server
        .login("  Legacy-Single@Example.COM  ", NODE_SCRYPT_PASSWORD)
        .await;
    assert_eq!(ok_login.status(), 200);
    let single_cookie = session_cookie(&ok_login);
    let (_, login_body) = json_body(ok_login).await;
    assert_eq!(login_body["user"]["provider"], "email");
    assert_eq!(login_body["user"]["hasPassword"], true);

    let upgraded_hash = db_password_hash(&server.directory, "legacy-single@example.com");
    assert!(
        upgraded_hash.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"),
        "expected argon2id upgrade, got {upgraded_hash}"
    );
    assert!(!upgraded_hash.starts_with("scrypt:"));

    // Concurrent scrypt logins both succeed and upgrade without losing either session.
    let (race_a, race_b) = tokio::join!(
        server.login("legacy-race@example.com", NODE_SCRYPT_PASSWORD),
        server.login("legacy-race@example.com", NODE_SCRYPT_PASSWORD)
    );
    assert_eq!(race_a.status(), 200);
    assert_eq!(race_b.status(), 200);
    let race_cookie_a = session_cookie(&race_a);
    let race_cookie_b = session_cookie(&race_b);
    assert_ne!(race_cookie_a, race_cookie_b);
    assert!(
        db_password_hash(&server.directory, "legacy-race@example.com")
            .starts_with("$argon2id$v=19$m=19456,t=2,p=1$")
    );

    // Full WriterOwner shutdown & reopen: login and sessions survive on Argon2id alone.
    let server = server.restart(empty_providers()).await;
    assert_eq!(
        db_password_hash(&server.directory, "legacy-single@example.com"),
        upgraded_hash
    );
    for cookie in [&single_cookie, &race_cookie_a, &race_cookie_b] {
        assert_eq!(
            server
                .send(Method::GET, "/auth/me", None, Some(cookie))
                .await
                .status(),
            200
        );
    }
    let post_restart = server
        .login("legacy-single@example.com", NODE_SCRYPT_PASSWORD)
        .await;
    assert_eq!(post_restart.status(), 200);
    assert_eq!(
        server
            .login("legacy-single@example.com", "wrong-password")
            .await
            .status(),
        401
    );
    assert_eq!(
        db_password_hash(&server.directory, "legacy-single@example.com"),
        upgraded_hash
    );

    server.close().await;
}

#[tokio::test]
async fn ticket_t_17_credentials_reset_token_cas_and_session_revocation() {
    // Part A: production non-enumeration (dev_reset_exposure = false).
    let non_enum = Server::start(
        Options {
            registration: RegistrationPolicy::Open,
            dev_reset_exposure: false,
            public_origin: Some("https://canonical.example"),
            ..Options::default()
        },
        empty_providers(),
    )
    .await;
    assert_eq!(
        non_enum
            .register_with("known@example.com", "password-1234", "Known")
            .await
            .status(),
        200
    );
    let (st_known, known_body) = json_body(
        non_enum
            .send(
                Method::POST,
                "/auth/forgot-password",
                Some(json!({"email": "known@example.com"})),
                None,
            )
            .await,
    )
    .await;
    let (st_unknown, unknown_body) = json_body(
        non_enum
            .send(
                Method::POST,
                "/auth/forgot-password",
                Some(json!({"email": "unknown@example.com"})),
                None,
            )
            .await,
    )
    .await;
    assert_eq!((st_known, st_unknown), (200, 200));
    assert_eq!(known_body, unknown_body);
    assert!(known_body.get("dev_reset_url").is_none());
    non_enum.close().await;

    // Part B: token replacement, CAS concurrency, and session revocation across restart.
    let options = Options {
        registration: RegistrationPolicy::Open,
        dev_reset_exposure: true,
        ..Options::default()
    };
    let server = Server::start(options, empty_providers()).await;
    let reg = server
        .register_with(
            "reset-owner@example.com",
            "before-reset-1234",
            "Reset Owner",
        )
        .await;
    assert_eq!(reg.status(), 200);
    let sess_reg = session_cookie(&reg);
    let sess_a = session_cookie(
        &server
            .login("reset-owner@example.com", "before-reset-1234")
            .await,
    );
    let sess_b = session_cookie(
        &server
            .login("reset-owner@example.com", "before-reset-1234")
            .await,
    );
    for cookie in [&sess_reg, &sess_a, &sess_b] {
        assert_eq!(
            server
                .send(Method::GET, "/auth/me", None, Some(cookie))
                .await
                .status(),
            200
        );
    }

    let extract_token = |body: &Value| -> String {
        let url = Url::parse(body["dev_reset_url"].as_str().unwrap()).unwrap();
        url.query_pairs()
            .find(|(k, _)| k == "token")
            .unwrap()
            .1
            .into_owned()
    };

    let (st1, forgot1) = json_body(
        server
            .send(
                Method::POST,
                "/auth/forgot-password",
                Some(json!({"email": "  RESET-OWNER@Example.COM  "})),
                None,
            )
            .await,
    )
    .await;
    assert_eq!(st1, 200);
    let token1 = extract_token(&forgot1);

    // Second request supersedes token1 and stores only sha256(token2) in SQLite.
    let (st2, forgot2) = json_body(
        server
            .send(
                Method::POST,
                "/auth/forgot-password",
                Some(json!({"email": "reset-owner@example.com"})),
                None,
            )
            .await,
    )
    .await;
    assert_eq!(st2, 200);
    let token2 = extract_token(&forgot2);
    assert_ne!(token1, token2);
    assert_eq!(db_count(&server.directory, "password_reset_tokens"), 1);
    let stored_token_id: String = db_open(&server.directory)
        .query_row("SELECT id FROM password_reset_tokens", [], |row| row.get(0))
        .unwrap();
    assert_eq!(stored_token_id, sha256_hex(&token2));
    assert_ne!(stored_token_id, token2);

    // Superseded token1 is rejected; too-short password on token2 does not burn token2.
    assert_eq!(
        server
            .send(
                Method::POST,
                "/auth/reset-password",
                Some(json!({"token": token1, "password": "candidate-pass-1"})),
                None,
            )
            .await
            .status(),
        400
    );
    assert_eq!(
        server
            .send(
                Method::POST,
                "/auth/reset-password",
                Some(json!({"token": token2, "password": "short"})),
                None,
            )
            .await
            .status(),
        400
    );
    assert_eq!(db_count(&server.directory, "password_reset_tokens"), 1);

    // 4 concurrent reset submissions with the same token: strictly 1 wins (200), 3 fail (400).
    let barrier = Arc::new(Barrier::new(4));
    let mut set = JoinSet::new();
    for idx in 0..4usize {
        let client = server.client.clone();
        let origin = server.origin.clone();
        let token = token2.clone();
        let gate = barrier.clone();
        let password = format!("winner-candidate-{idx}");
        set.spawn(async move {
            gate.wait().await;
            let resp = client
                .post(format!("{origin}/auth/reset-password"))
                .header("Origin", &origin)
                .json(&json!({"token": token, "password": password}))
                .send()
                .await
                .unwrap();
            let status = resp.status().as_u16();
            let cookie = (status == 200).then(|| session_cookie(&resp));
            let (_, body) = json_body(resp).await;
            (idx, status, cookie, body, password)
        });
    }
    let mut winners = Vec::new();
    let mut losers = Vec::new();
    while let Some(res) = set.join_next().await {
        let outcome = res.unwrap();
        if outcome.1 == 200 {
            winners.push(outcome);
        } else {
            losers.push(outcome);
        }
    }
    assert_eq!(winners.len(), 1, "exactly one concurrent reset must win");
    assert_eq!(losers.len(), 3, "duplicates must be rejected");
    for (_, status, _, body, _) in &losers {
        assert_eq!(*status, 400);
        assert_eq!(body["detail"], "Invalid or expired reset link");
    }
    let (_, _, winner_cookie, winner_body, winning_password) = winners.pop().unwrap();
    let winner_cookie = winner_cookie.unwrap();
    assert_eq!(winner_body["ok"], true);
    assert_eq!(winner_body["user"]["email"], "reset-owner@example.com");
    assert_eq!(db_count(&server.directory, "password_reset_tokens"), 0);

    // All prior sessions fail immediately; winner session works.
    for old in [&sess_reg, &sess_a, &sess_b] {
        assert_eq!(
            server
                .send(Method::GET, "/auth/me", None, Some(old))
                .await
                .status(),
            401
        );
    }
    assert_eq!(
        server
            .send(Method::GET, "/auth/me", None, Some(&winner_cookie))
            .await
            .status(),
        200
    );

    // Restart and confirm revocations, winning password, and session survival.
    let server = server.restart(empty_providers()).await;
    for old in [&sess_reg, &sess_a, &sess_b] {
        assert_eq!(
            server
                .send(Method::GET, "/auth/me", None, Some(old))
                .await
                .status(),
            401
        );
    }
    assert_eq!(
        server
            .send(Method::GET, "/auth/me", None, Some(&winner_cookie))
            .await
            .status(),
        200
    );
    assert_eq!(
        server
            .login("reset-owner@example.com", "before-reset-1234")
            .await
            .status(),
        401
    );
    for (_, _, _, _, loser_password) in &losers {
        assert_eq!(
            server
                .login("reset-owner@example.com", loser_password)
                .await
                .status(),
            401
        );
    }
    assert_eq!(
        server
            .login("reset-owner@example.com", &winning_password)
            .await
            .status(),
        200
    );

    // Expired reset token is refused cleanly without touching existing password or session.
    let (_, exp_forgot) = json_body(
        server
            .send(
                Method::POST,
                "/auth/forgot-password",
                Some(json!({"email": "reset-owner@example.com"})),
                None,
            )
            .await,
    )
    .await;
    let exp_token = extract_token(&exp_forgot);
    let dir = server.stop().await;
    db_open(&dir)
        .execute(
            "UPDATE password_reset_tokens SET expires_at='2000-01-01T00:00:00.000Z'",
            [],
        )
        .unwrap();
    let owner = WriterOwner::open(&dir, Limits::default()).unwrap().0;
    let server = Server::from_owner(owner, dir, options, empty_providers()).await;
    let (st_exp, exp_body) = json_body(
        server
            .send(
                Method::POST,
                "/auth/reset-password",
                Some(json!({"token": exp_token, "password": "must-not-succeed"})),
                None,
            )
            .await,
    )
    .await;
    assert_eq!(st_exp, 400);
    assert_eq!(exp_body["detail"], "Invalid or expired reset link");
    assert_eq!(
        server
            .send(Method::GET, "/auth/me", None, Some(&winner_cookie))
            .await
            .status(),
        200
    );
    assert_eq!(
        server
            .login("reset-owner@example.com", &winning_password)
            .await
            .status(),
        200
    );

    server.close().await;
}

#[tokio::test]
async fn ticket_t_17_credentials_hostile_hash_costs_over_http() {
    let options = Options {
        registration: RegistrationPolicy::Open,
        ..Options::default()
    };
    let server = Server::start(options, empty_providers()).await;
    assert_eq!(
        server
            .register_with("healthy@example.com", "healthy-pass-123", "Healthy")
            .await
            .status(),
        200
    );
    let change_reg = server
        .register_with("change-hostile@example.com", "healthy-pass-123", "Change")
        .await;
    assert_eq!(change_reg.status(), 200);
    let change_cookie = session_cookie(&change_reg);

    let scrypt = NODE_SCRYPT_HASH.trim();
    let argon2 = "$argon2id$v=19$m=19456,t=2,p=1$AAAAAAAAAAAAAAAAAAAAAA$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    let oversized_scrypt = format!("scrypt:16384:8:1:AAAA:{}", "A".repeat(600));
    let hostile_hashes: Vec<(String, String)> = [
        scrypt.replacen(":16384:", ":1073741824:", 1),
        scrypt.replacen(":8:", ":4294967295:", 1),
        scrypt.replacen(":1:", ":999999999:", 1),
        "scrypt:16384:8:1:AAAA:AAAA".to_owned(),
        argon2.replace("m=19456", "m=4294967295"),
        argon2.replace("t=2", "t=999999999"),
        argon2.replace("p=1", "p=65535"),
        argon2.replace("$argon2id$", "$argon2i$"),
        argon2.replace(",p=1$", ",p=1,keyid=AA$"),
        "not-a-password-hash".to_owned(),
        oversized_scrypt,
    ]
    .into_iter()
    .enumerate()
    .map(|(i, hash)| (format!("hostile{i}@example.com"), hash))
    .collect();

    for (email, _) in &hostile_hashes {
        assert_eq!(
            server
                .register_with(email, "healthy-pass-123", "Hostile")
                .await
                .status(),
            200
        );
    }

    let dir = server.stop().await;
    let change_hostile_hash = argon2.replace("m=19456", "m=4294967295");
    db_set_password_hash(&dir, "change-hostile@example.com", &change_hostile_hash);
    for (email, hash) in &hostile_hashes {
        db_set_password_hash(&dir, email, hash);
    }
    db_open(&dir)
        .execute("DELETE FROM sessions WHERE user_id IN (SELECT id FROM users WHERE email != 'change-hostile@example.com')", [])
        .unwrap();

    let owner = WriterOwner::open(&dir, Limits::default()).unwrap().0;
    let server = Server::from_owner(owner, dir, options, empty_providers()).await;

    let started = Instant::now();
    for (email, _) in &hostile_hashes {
        let resp = server.login(email, NODE_SCRYPT_PASSWORD).await;
        assert!(resp.headers().get("set-cookie").is_none());
        let (st, body) = json_body(resp).await;
        assert_eq!(st, 401, "expected 401 for {email}");
        assert_eq!(body["detail"], "Invalid email or password");
    }
    let (st_change, change_body) = json_body(
        server
            .send(
                Method::POST,
                "/auth/change-password",
                Some(json!({
                    "current_password": "healthy-pass-123",
                    "new_password": "new-password-1234",
                })),
                Some(&change_cookie),
            )
            .await,
    )
    .await;
    assert_eq!(st_change, 401);
    assert_eq!(change_body["detail"], "Current password is incorrect");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "hostile hashes must reject before invoking KDFs"
    );

    // Oversized password input (> 4096 bytes) fails cleanly at validation without KDF.
    let huge = "a".repeat(4097);
    assert_eq!(
        server.login("healthy@example.com", &huge).await.status(),
        400
    );
    assert_eq!(
        server
            .register_with("huge@example.com", &huge, "Huge")
            .await
            .status(),
        400
    );

    // Healthy control user logs in cleanly afterwards (pool not wedged or panicked).
    assert_eq!(
        server
            .login("healthy@example.com", "healthy-pass-123")
            .await
            .status(),
        200
    );

    let dir = server.stop().await;
    assert_eq!(
        db_password_hash(&dir, "change-hostile@example.com"),
        change_hostile_hash
    );
    for (email, expected_hash) in &hostile_hashes {
        assert_eq!(&db_password_hash(&dir, email), expected_hash);
    }
}

#[tokio::test]
async fn ticket_t_17_credentials_oauth_state_origin_and_identity_branches() {
    // Part A: Unconfigured OAuth providers fail closed cleanly without Node.
    let unconfigured = Server::start(Options::default(), empty_providers()).await;
    let (_, health_off) =
        json_body(unconfigured.send(Method::GET, "/health", None, None).await).await;
    assert_eq!(health_off["github_oauth_configured"], false);
    assert_eq!(health_off["discord_oauth_configured"], false);
    assert_eq!(health_off["capabilities"], json!([]));
    for path in ["/auth/github", "/auth/discord", "/auth/callback"] {
        let (st, body) = json_body(unconfigured.send(Method::GET, path, None, None).await).await;
        assert_eq!(st, 501, "expected 501 for {path}");
        assert_eq!(body["detail"], "OAuth not configured");
    }
    assert_eq!(
        unconfigured
            .send(Method::GET, "/auth/discord/callback", None, None)
            .await
            .status(),
        404
    );
    unconfigured.close().await;

    // Part B: Configured providers enforce authorize PKCE/params, state/cookie binding, and origin rules.
    let options = Options {
        registration: RegistrationPolicy::Open,
        dev_reset_exposure: true,
        ..Options::default()
    };
    let server = Server::start(options, configured_providers()).await;
    let (_, health_on) = json_body(server.send(Method::GET, "/health", None, None).await).await;
    assert_eq!(health_on["github_oauth_configured"], true);
    assert_eq!(health_on["discord_oauth_configured"], true);
    assert_eq!(
        health_on["capabilities"],
        json!(["github_oauth", "discord_oauth"])
    );

    let mut seen_tokens = HashSet::new();
    let assert_base64url_32 = |value: &str, seen: &mut HashSet<String>| {
        let decoded = URL_SAFE_NO_PAD.decode(value).unwrap();
        assert_eq!(value.len(), 43);
        assert_eq!(decoded.len(), 32);
        assert_eq!(URL_SAFE_NO_PAD.encode(decoded), value);
        assert!(seen.insert(value.to_owned()));
    };

    let gh_start = server.send(Method::GET, "/auth/github", None, None).await;
    assert_eq!(gh_start.status(), 302);
    let gh_location = Url::parse(gh_start.headers()["location"].to_str().unwrap()).unwrap();
    assert_eq!(gh_location.host_str(), Some("github.com"));
    let gh_params: BTreeMap<String, String> = gh_location.query_pairs().into_owned().collect();
    assert_eq!(gh_params["client_id"], "t17-github-client");
    assert_eq!(
        gh_params["redirect_uri"],
        format!("{}/auth/callback", server.origin)
    );
    assert_eq!(gh_params["scope"], "read:user user:email");
    assert_eq!(gh_params["code_challenge_method"], "S256");
    assert_base64url_32(&gh_params["state"], &mut seen_tokens);
    assert_base64url_32(&gh_params["code_challenge"], &mut seen_tokens);
    let gh_cookie = set_cookie_header(&gh_start).to_owned();
    assert!(gh_cookie.contains("HttpOnly") && gh_cookie.contains("SameSite=Lax"));
    let gh_browser = pp_testkit::session_cookie(&gh_cookie);
    let gh_browser_val = gh_browser.strip_prefix("oauth_state=").unwrap();
    assert_base64url_32(gh_browser_val, &mut seen_tokens);
    assert_ne!(gh_browser_val, gh_params["state"]);

    let dc_start = server.send(Method::GET, "/auth/discord", None, None).await;
    assert_eq!(dc_start.status(), 302);
    let dc_location = Url::parse(dc_start.headers()["location"].to_str().unwrap()).unwrap();
    assert_eq!(dc_location.host_str(), Some("discord.com"));
    let dc_params: BTreeMap<String, String> = dc_location.query_pairs().into_owned().collect();
    assert_eq!(dc_params["client_id"], "t17-discord-client");
    assert_eq!(
        dc_params["redirect_uri"],
        format!("{}/auth/discord/callback", server.origin)
    );
    assert_eq!(dc_params["response_type"], "code");
    assert_eq!(dc_params["scope"], "identify email");
    assert!(!dc_params.contains_key("code_challenge"));
    assert_base64url_32(&dc_params["state"], &mut seen_tokens);
    let dc_browser = pp_testkit::session_cookie(set_cookie_header(&dc_start));
    assert_ne!(
        dc_browser.strip_prefix("oauth_state=").unwrap(),
        dc_params["state"]
    );

    // Start endpoints reject cross-site / bad origin / forwarded headers; callbacks allow cross-site GET only.
    for path in ["/auth/github", "/auth/discord"] {
        assert_eq!(
            server
                .client
                .get(format!("{}{path}", server.origin))
                .header("Sec-Fetch-Site", "cross-site")
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
    }
    for path in ["/auth/callback", "/auth/discord/callback"] {
        // Cross-site browser return is allowed by guard and reaches state validation (400).
        let (st, body) = json_body(
            server
                .client
                .get(format!("{}{path}", server.origin))
                .header("Sec-Fetch-Site", "cross-site")
                .send()
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, 400);
        assert_eq!(body["detail"], "Invalid OAuth state");

        // Spoofed Host, foreign Origin, or Forwarded headers remain 403 on callbacks.
        for (h, v) in [
            ("Host", "evil.example"),
            ("Origin", "https://github.com"),
            ("Forwarded", "host=evil.example"),
            ("X-Forwarded-Host", "evil.example"),
        ] {
            assert_eq!(
                server
                    .client
                    .get(format!("{}{path}?code=x&state=y", server.origin))
                    .header(h, v)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                403
            );
        }
    }

    // Invalid state/code/cookie/cross-provider callback combinations fail 400 before network exchange.
    let gh_state = &gh_params["state"];
    let dc_state = &dc_params["state"];
    let oversized_code = "c".repeat(4097);
    let bad_callbacks = [
        (
            format!("/auth/callback?state={gh_state}"),
            Some(gh_browser.as_str()),
        ),
        (
            format!("/auth/callback?code=&state={gh_state}"),
            Some(gh_browser.as_str()),
        ),
        (
            format!("/auth/callback?code={oversized_code}&state={gh_state}"),
            Some(gh_browser.as_str()),
        ),
        (
            "/auth/callback?code=allow".to_owned(),
            Some(gh_browser.as_str()),
        ),
        (format!("/auth/callback?code=allow&state={gh_state}"), None),
        (
            "/auth/callback?code=allow&state=tampered-state".to_owned(),
            Some(gh_browser.as_str()),
        ),
        (
            format!("/auth/callback?code=allow&state={gh_state}"),
            Some("oauth_state=tampered-cookie"),
        ),
        // Cross-provider flow swap must fail cleanly.
        (
            format!("/auth/discord/callback?code=allow&state={gh_state}"),
            Some(gh_browser.as_str()),
        ),
        (
            format!("/auth/callback?code=allow&state={dc_state}"),
            Some(dc_browser.as_str()),
        ),
    ];
    for (path_and_query, cookie_hdr) in bad_callbacks {
        let mut req = server
            .client
            .get(format!("{}{path_and_query}", server.origin))
            .header("Sec-Fetch-Site", "cross-site");
        if let Some(cookie_hdr) = cookie_hdr {
            req = req.header("Cookie", cookie_hdr);
        }
        let resp = req.send().await.unwrap();
        assert!(resp.headers().get("set-cookie").is_none());
        let (st, body) = json_body(resp).await;
        assert_eq!(st, 400, "expected 400 on {path_and_query}");
        assert_eq!(body["detail"], "Invalid OAuth state");
    }
    assert_eq!(db_count(&server.directory, "users"), 0);
    assert_eq!(db_count(&server.directory, "sessions"), 0);
    assert_eq!(db_count(&server.directory, "auth_identities"), 0);

    // Part C: OAuth-only user HTTP branches & linked identity resolution via /auth/me.
    let Outcome::Session {
        user: oauth_user,
        token: oauth_token,
    } = submit_auth(
        &server.auth,
        AuthRequest::OAuthLogin {
            provider: Provider::Github,
            provider_user_id: "gh-only-406".into(),
            email: Some("oauth-only@example.com".into()),
            display_name: "GitHub User".into(),
        },
    )
    .await
    .unwrap()
    else {
        panic!("expected oauth session");
    };
    let oauth_cookie = format!("pp_session={}", oauth_token.expose());
    let (st, me_oauth) = json_body(
        server
            .send(Method::GET, "/auth/me", None, Some(&oauth_cookie))
            .await,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(me_oauth["user"]["provider"], "github");
    assert_eq!(me_oauth["user"]["hasPassword"], false);

    assert_eq!(
        server
            .login("oauth-only@example.com", "any-password")
            .await
            .status(),
        401
    );
    let (st, oauth_change) = json_body(
        server
            .send(
                Method::POST,
                "/auth/change-password",
                Some(json!({
                    "current_password": "irrelevant",
                    "new_password": "password-1234",
                })),
                Some(&oauth_cookie),
            )
            .await,
    )
    .await;
    assert_eq!(st, 400);
    assert_eq!(
        oauth_change["detail"],
        "This account uses OAuth sign-in only"
    );

    // Password reset on an OAuth-only account sets a password while keeping its linked identity.
    let (_, forgot_oauth) = json_body(
        server
            .send(
                Method::POST,
                "/auth/forgot-password",
                Some(json!({"email": "oauth-only@example.com"})),
                None,
            )
            .await,
    )
    .await;
    let reset_url = Url::parse(forgot_oauth["dev_reset_url"].as_str().unwrap()).unwrap();
    let reset_tok = reset_url
        .query_pairs()
        .find(|(k, _)| k == "token")
        .unwrap()
        .1
        .into_owned();
    let reset_resp = server
        .send(
            Method::POST,
            "/auth/reset-password",
            Some(json!({"token": reset_tok, "password": "oauth-added-pass"})),
            None,
        )
        .await;
    assert_eq!(reset_resp.status(), 200);
    let reset_cookie = session_cookie(&reset_resp);
    assert_eq!(
        server
            .send(Method::GET, "/auth/me", None, Some(&oauth_cookie))
            .await
            .status(),
        401
    );
    let (_, me_after_reset) = json_body(
        server
            .send(Method::GET, "/auth/me", None, Some(&reset_cookie))
            .await,
    )
    .await;
    assert_eq!(me_after_reset["user"]["user_id"], oauth_user.user_id);
    assert_eq!(me_after_reset["user"]["provider"], "email");
    assert_eq!(me_after_reset["user"]["hasPassword"], true);
    assert_eq!(
        server
            .login("oauth-only@example.com", "oauth-added-pass")
            .await
            .status(),
        200
    );

    // Linked password + Discord account preserves hasPassword=true and reports provider=discord.
    let linked_reg = server
        .register_with("linked@example.com", "linked-pass-1234", "Linked")
        .await;
    assert_eq!(linked_reg.status(), 200);
    let linked_cookie = session_cookie(&linked_reg);
    submit_auth(
        &server.auth,
        AuthRequest::LinkIdentity {
            session: Secret::new(session_token(&linked_cookie).to_owned()),
            provider: Provider::Discord,
            provider_user_id: "dc-linked-406".into(),
        },
    )
    .await
    .unwrap();
    let Outcome::Session {
        token: dc_login_tok,
        ..
    } = submit_auth(
        &server.auth,
        AuthRequest::OAuthLogin {
            provider: Provider::Discord,
            provider_user_id: "dc-linked-406".into(),
            email: Some("different@example.com".into()),
            display_name: "Ignored".into(),
        },
    )
    .await
    .unwrap()
    else {
        panic!("expected discord session");
    };
    let (_, me_linked) = json_body(
        server
            .send(
                Method::GET,
                "/auth/me",
                None,
                Some(&format!("pp_session={}", dc_login_tok.expose())),
            )
            .await,
    )
    .await;
    assert_eq!(me_linked["user"]["provider"], "discord");
    assert_eq!(me_linked["user"]["hasPassword"], true);

    server.close().await;
}

#[tokio::test]
async fn ticket_t_17_credentials_single_writer_guards_and_root_routing() {
    let options = Options {
        registration: RegistrationPolicy::Open,
        dev_reset_exposure: true,
        ..Options::default()
    };
    let server = Server::start(options, empty_providers()).await;
    let reg = server
        .register_with("guards@example.com", "guards-pass-1234", "Guards")
        .await;
    assert_eq!(reg.status(), 200);
    let cookie = session_cookie(&reg);
    let (_, reg_body) = json_body(reg).await;
    let tenant = reg_body["user"]["user_id"].as_str().unwrap().to_owned();

    let key_resp = server
        .send(
            Method::POST,
            "/settings/api-keys",
            Some(json!({})),
            Some(&cookie),
        )
        .await;
    assert_eq!(key_resp.status(), 201);
    let key_id = json_body(key_resp).await.1["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // In Open registration mode, duplicate email returns 409 Conflict.
    let (st_dup, dup_body) = json_body(
        server
            .register_with("guards@example.com", "guards-pass-1234", "Dup")
            .await,
    )
    .await;
    assert_eq!(st_dup, 409);
    assert_eq!(dup_body["detail"], "Email already registered");

    // Auth and API-key endpoints are root-only (`/`), matching Node; `/api/v1` and `/api/v2` stay 404.
    for (method, path) in [
        (Method::GET, "/api/v1/auth/status"),
        (Method::GET, "/api/v1/auth/me"),
        (Method::GET, "/api/v2/auth/me"),
        (Method::POST, "/api/v1/auth/register"),
        (Method::POST, "/api/v1/auth/login"),
        (Method::POST, "/api/v1/auth/logout"),
        (Method::POST, "/api/v1/auth/forgot-password"),
        (Method::POST, "/api/v1/auth/reset-password"),
        (Method::POST, "/api/v1/auth/change-password"),
        (Method::GET, "/api/v1/settings/api-keys"),
        (Method::POST, "/api/v1/settings/api-keys"),
        (
            Method::DELETE,
            &format!("/api/v1/settings/api-keys/{key_id}"),
        ),
        (
            Method::POST,
            &format!("/api/v1/settings/api-keys/{key_id}/regenerate"),
        ),
    ] {
        let body = (method != Method::GET && method != Method::DELETE).then(|| json!({}));
        assert_eq!(
            server
                .send(method.clone(), path, body, Some(&cookie))
                .await
                .status(),
            404,
            "expected unmounted 404 for {method} {path}"
        );
    }

    // Origin, Host, Forwarded, and Sec-Fetch-Site CSRF guards across credential & key routes.
    let users_before = db_count(&server.directory, "users");
    let sessions_before = db_count(&server.directory, "sessions");
    let resets_before = db_count(&server.directory, "password_reset_tokens");

    let guarded_router = auth_router(
        AuthHttpConfig::new(
            &server.origin,
            CookieTransport::LoopbackHttp,
            false,
            None,
            true,
        )
        .unwrap(),
        server.auth.clone(),
        empty_providers(),
        ResetMailer::disabled(),
    );

    let unsafe_routes = [
        (
            "POST",
            "/auth/register",
            r#"{"email":"forged@example.com","password":"password-1234"}"#,
        ),
        (
            "POST",
            "/auth/login",
            r#"{"email":"guards@example.com","password":"guards-pass-1234"}"#,
        ),
        (
            "POST",
            "/auth/change-password",
            r#"{"current_password":"guards-pass-1234","new_password":"other-pass-1234"}"#,
        ),
        ("POST", "/auth/logout", "{}"),
        (
            "POST",
            "/auth/forgot-password",
            r#"{"email":"guards@example.com"}"#,
        ),
        (
            "POST",
            "/auth/reset-password",
            r#"{"token":"forged","password":"other-pass-1234"}"#,
        ),
        ("POST", "/settings/api-keys", "{}"),
    ];
    let key_regen = format!("/settings/api-keys/{key_id}/regenerate");
    let key_del = format!("/settings/api-keys/{key_id}");

    for (method, path, body) in unsafe_routes.into_iter().chain([
        ("POST", key_regen.as_str(), "{}"),
        ("DELETE", key_del.as_str(), ""),
    ]) {
        // Missing Origin on unsafe methods -> 403.
        let (st, _, _) = oneshot_hit(
            &guarded_router,
            "127.0.0.1:42000",
            method,
            path,
            &[
                ("host", &server.host),
                ("cookie", &cookie),
                ("content-type", "application/json"),
            ],
            body,
        )
        .await;
        assert_eq!(st, 403, "missing Origin must fail on {method} {path}");

        // Bad Origin / Host / Forwarded / Sec-Fetch-Site -> 403.
        for bad_headers in [
            vec![
                ("host", server.host.as_str()),
                ("origin", "http://evil.example"),
                ("cookie", cookie.as_str()),
                ("content-type", "application/json"),
            ],
            vec![
                ("host", server.host.as_str()),
                ("origin", "null"),
                ("cookie", cookie.as_str()),
                ("content-type", "application/json"),
            ],
            vec![
                ("host", server.host.as_str()),
                ("origin", server.origin.as_str()),
                ("origin", server.origin.as_str()),
                ("cookie", cookie.as_str()),
                ("content-type", "application/json"),
            ],
            vec![
                ("host", "evil.example"),
                ("origin", server.origin.as_str()),
                ("cookie", cookie.as_str()),
                ("content-type", "application/json"),
            ],
            vec![
                ("host", server.host.as_str()),
                ("origin", server.origin.as_str()),
                ("forwarded", "host=evil.example"),
                ("cookie", cookie.as_str()),
                ("content-type", "application/json"),
            ],
            vec![
                ("host", server.host.as_str()),
                ("origin", server.origin.as_str()),
                ("x-forwarded-for", "203.0.113.10"),
                ("cookie", cookie.as_str()),
                ("content-type", "application/json"),
            ],
            vec![
                ("host", server.host.as_str()),
                ("origin", server.origin.as_str()),
                ("sec-fetch-site", "cross-site"),
                ("cookie", cookie.as_str()),
                ("content-type", "application/json"),
            ],
        ] {
            let (st, _, _) = oneshot_hit(
                &guarded_router,
                "127.0.0.1:42000",
                method,
                path,
                &bad_headers,
                body,
            )
            .await;
            assert_eq!(st, 403, "CSRF guard failed on {method} {path}");
        }
    }

    // Non-loopback ConnectInfo without NetworkAdmission -> 403; with NetworkAdmission -> enforces admitted origin.
    let (st, _, body) = oneshot_hit(
        &guarded_router,
        "192.0.2.10:42000",
        "GET",
        "/auth/me",
        &[
            ("host", &server.host),
            ("origin", &server.origin),
            ("cookie", &cookie),
        ],
        "",
    )
    .await;
    assert_eq!(st, 403);
    assert_eq!(body["detail"], "Loopback transport required");

    let lan_router = guarded_router.clone().layer(middleware::from_fn(
        |mut req: HttpRequest<Body>, next: Next| async move {
            req.extensions_mut().insert(NetworkAdmission {
                origin: "http://192.0.2.20:8080".into(),
                host: "192.0.2.20:8080".into(),
            });
            next.run(req).await
        },
    ));
    let (st_lan_ok, _, _) = oneshot_hit(
        &lan_router,
        "192.0.2.10:42000",
        "GET",
        "/auth/me",
        &[
            ("host", "192.0.2.20:8080"),
            ("origin", "http://192.0.2.20:8080"),
            ("cookie", &cookie),
        ],
        "",
    )
    .await;
    assert_eq!(st_lan_ok, 200);
    let (st_lan_bad, _, _) = oneshot_hit(
        &lan_router,
        "192.0.2.10:42000",
        "GET",
        "/auth/me",
        &[
            ("host", &server.host),
            ("origin", &server.origin),
            ("cookie", &cookie),
        ],
        "",
    )
    .await;
    assert_eq!(st_lan_bad, 403);

    // Body limit (> 16384 bytes) on auth_router -> 400 Invalid JSON body (JsonRejection).
    // Foreign Origin on an oversized body still returns 403 before buffering the body.
    let oversized_body = format!(
        r#"{{"email":"guards@example.com","password":"{}"}}"#,
        "p".repeat(17000)
    );
    let (st_big, _, big_body) = oneshot_hit(
        &guarded_router,
        "127.0.0.1:42000",
        "POST",
        "/auth/login",
        &[
            ("host", &server.host),
            ("origin", &server.origin),
            ("content-type", "application/json"),
        ],
        &oversized_body,
    )
    .await;
    assert_eq!(st_big, 400);
    assert_eq!(big_body["detail"], "Invalid JSON body");
    let (st_big_csrf, _, _) = oneshot_hit(
        &guarded_router,
        "127.0.0.1:42000",
        "POST",
        "/auth/login",
        &[
            ("host", &server.host),
            ("origin", "http://evil.example"),
            ("content-type", "application/json"),
        ],
        &oversized_body,
    )
    .await;
    assert_eq!(st_big_csrf, 403);

    // URI length limit (> 16384 bytes) -> 414 Request target too long.
    let oversized_uri = format!("/auth/status?pad={}", "x".repeat(16400));
    let (st_uri, _, uri_body) = oneshot_hit(
        &guarded_router,
        "127.0.0.1:42000",
        "GET",
        &oversized_uri,
        &[("host", &server.host)],
        "",
    )
    .await;
    assert_eq!(st_uri, 414);
    assert_eq!(uri_body["detail"], "Request target too long");

    // Rejected requests wrote zero rows.
    assert_eq!(db_count(&server.directory, "users"), users_before);
    assert_eq!(db_count(&server.directory, "sessions"), sessions_before);
    assert_eq!(
        db_count(&server.directory, "password_reset_tokens"),
        resets_before
    );

    // Single-writer lock & table ownership: second WriterOwner and generic Settings write both refuse.
    let second_open = WriterOwner::open(&server.directory, Limits::default());
    assert!(format!("{:#}", second_open.err().unwrap()).contains("Data directory already owned"));
    let setting_err = server
        .owner
        .client()
        .submit(
            SettingCommand::Set(Setting {
                tenant,
                key: "api_keys_v1".into(),
                value: "[]".into(),
            }),
            &AtomicBool::new(false),
            Duration::from_secs(5),
        )
        .unwrap_err();
    assert_eq!(
        setting_err.to_string(),
        "Setting api_keys_v1 is owned by auth and changes only through auth requests"
    );

    // Per-router rate limits: 20/min for credential mutations, 10/min for API key creation.
    let rate_router = auth_router(
        AuthHttpConfig::new(
            &server.origin,
            CookieTransport::LoopbackHttp,
            false,
            None,
            true,
        )
        .unwrap(),
        server.auth.clone(),
        empty_providers(),
        ResetMailer::disabled(),
    );
    for attempt in 1..=21 {
        let (st, _, _) = oneshot_hit(
            &rate_router,
            "127.0.0.1:42001",
            "POST",
            "/auth/login",
            &[
                ("host", &server.host),
                ("origin", &server.origin),
                ("content-type", "application/json"),
            ],
            "{}",
        )
        .await;
        assert_eq!(st, if attempt <= 20 { 400 } else { 429 });
    }
    for attempt in 1..=11 {
        let (st, _, _) = oneshot_hit(
            &rate_router,
            "127.0.0.1:42001",
            "POST",
            "/settings/api-keys",
            &[
                ("host", &server.host),
                ("origin", &server.origin),
                ("cookie", &cookie),
                ("content-type", "application/json"),
            ],
            "{}",
        )
        .await;
        assert_eq!(st, if attempt <= 10 { 201 } else { 429 });
    }

    // Shutting down the single WriterOwner leaves auth_router returning 503 with zero fallback.
    let Server {
        origin,
        host: _,
        client,
        owner,
        auth: _,
        options,
        task,
        shutdown,
        directory,
    } = server;
    owner.shutdown().unwrap();

    for (method, path, body) in [
        (Method::GET, "/health", None),
        (Method::GET, "/auth/status", None),
        (Method::GET, "/auth/me", None),
        (
            Method::POST,
            "/auth/login",
            Some(json!({"email":"guards@example.com","password":"guards-pass-1234"})),
        ),
        (
            Method::POST,
            "/auth/register",
            Some(json!({"email":"after@example.com","password":"guards-pass-1234"})),
        ),
        (Method::POST, "/auth/logout", Some(json!({}))),
        (
            Method::POST,
            "/auth/forgot-password",
            Some(json!({"email":"guards@example.com"})),
        ),
        (
            Method::POST,
            "/auth/reset-password",
            Some(json!({"token":"tok","password":"guards-pass-1234"})),
        ),
        (
            Method::POST,
            "/auth/change-password",
            Some(json!({"current_password":"a","new_password":"b"})),
        ),
        (Method::GET, "/settings/api-keys", None),
        (Method::POST, "/settings/api-keys", Some(json!({}))),
    ] {
        let mut req = client
            .request(method.clone(), format!("{origin}{path}"))
            .header("Origin", &origin)
            .header("Cookie", &cookie);
        if let Some(body) = body {
            req = req.json(&body);
        }
        let resp = req.send().await.unwrap();
        let (st, err) = json_body(resp).await;
        assert_eq!(
            st, 503,
            "expected 503 after writer shutdown for {method} {path}"
        );
        assert_eq!(err["detail"], "Authentication temporarily unavailable");
    }

    shutdown.send(()).unwrap();
    task.await.unwrap();

    // Reopening a fresh WriterOwner resumes the single writer cleanly.
    let reopened = WriterOwner::open(&directory, Limits::default()).unwrap().0;
    let server = Server::from_owner(reopened, directory, options, empty_providers()).await;
    assert_eq!(
        server
            .send(Method::GET, "/auth/me", None, Some(&cookie))
            .await
            .status(),
        200
    );
    assert_eq!(
        server
            .login("guards@example.com", "guards-pass-1234")
            .await
            .status(),
        200
    );
    server.close().await;
}
