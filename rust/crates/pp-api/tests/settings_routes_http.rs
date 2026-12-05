//! GRE-1357: date format, build tracking and default Spoolman settings over
//! HTTP, replaying `fixtures/admin/settings-cases.json` and checking each reply
//! and the stored rows against `fixtures/admin/settings-oracle.json`, which
//! `web/apps/server/src/routes/admin-routes.oracle.test.ts` records from Node.
#![cfg(feature = "desktop_rebuild")]

use pp_api::{serving::Serving, settings::settings_router};
use pp_storage::{
    SettingSnapshot, WriterOwner,
    auth::{
        self, AuthPolicy, FirstUserTenant, RegistrationPolicy, Secret, SessionTenantPolicy,
        rebuild::AuthLifetimes,
    },
};
use reqwest::{Client, Method};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc, time::Duration};

#[path = "support/settings_server.rs"]
mod settings_server;
use settings_server::SettingsServer;

const COOKIE: (&str, &str) = ("cookie", "pp_session=read-fixture-secret");
const CASES: &str = include_str!("../../../../fixtures/admin/settings-cases.json");
const ORACLE: &str = include_str!("../../../../fixtures/admin/settings-oracle.json");
const PROBLEM: &str = "application/problem+json";
const WAIT: Duration = Duration::from_secs(5);

fn policy() -> AuthPolicy {
    AuthPolicy {
        registration: RegistrationPolicy::Open,
        session_tenant: SessionTenantPolicy::AccountTenant,
        first_user: FirstUserTenant::NewUser,
    }
}

struct Reply {
    status: u16,
    content_type: Option<String>,
    cache_control: Option<String>,
    body: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

struct Server {
    owner: WriterOwner,
    origin: String,
    client: Client,
    serving: Serving,
    keys: Value,
}

impl Server {
    async fn start(directory: &Path, flag: Option<&str>) -> Self {
        let SettingsServer {
            owner,
            listener,
            origin,
            config,
            reads,
            settings,
        } = SettingsServer::open(directory, flag).await;
        let router = settings_router(config, reads, settings);
        let cases: Value = serde_json::from_str(CASES).unwrap();
        Self {
            owner,
            origin,
            client: Client::builder().no_proxy().build().unwrap(),
            serving: Serving::start(listener, router),
            keys: cases["keys"].clone(),
        }
    }

    /// Sends `step` with `headers`, plus this listener's `Origin` unless the
    /// step is `cross_site`, as a browser would.
    async fn send(&self, step: &Value, headers: &[(&str, &str)]) -> Reply {
        let method = Method::from_bytes(step["method"].as_str().unwrap().as_bytes()).unwrap();
        let url = format!("{}{}", self.origin, step["path"].as_str().unwrap());
        let mut request = self.client.request(method, url);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        if step["cross_site"] != Value::Bool(true) {
            request = request.header("origin", &self.origin);
        }
        if let Some(body) = step["body"].as_str() {
            let content_type = step["content_type"].as_str().unwrap();
            request = request
                .header("content-type", content_type)
                .body(body.to_owned());
        }
        let response = request.send().await.unwrap();
        let header = |name: &str| Some(response.headers().get(name)?.to_str().ok()?.to_owned());
        Reply {
            status: response.status().as_u16(),
            content_type: header("content-type"),
            cache_control: header("cache-control"),
            body: response.bytes().await.unwrap().to_vec(),
        }
    }

    /// The three rows as Node's oracle records them: the stored text, or `null`.
    fn stored(&self) -> Value {
        let reader = self.owner.client().reader(WAIT).unwrap();
        let rows = self.keys.as_array().unwrap().iter().map(|key| {
            let key = key.as_str().unwrap();
            let value = match reader.snapshot("default", key).unwrap() {
                SettingSnapshot::Stored { value } => Value::String(value),
                SettingSnapshot::Missing => Value::Null,
            };
            (key.to_owned(), value)
        });
        Value::Object(rows.collect())
    }

    async fn stop(mut self) {
        self.serving.stop().await.unwrap();
        self.owner.shutdown().unwrap();
    }
}

fn fixture_database(directory: &Path) -> std::path::PathBuf {
    let database = directory.join("print-partner.db");
    std::fs::write(
        &database,
        include_bytes!("../../pp-storage/tests/fixtures/accepted-plan-node.db"),
    )
    .unwrap();
    database
}

/// A copy of the Node fixture database with the cases' `integrations` row,
/// served with the rebuild flag on.
async fn seeded() -> (tempfile::TempDir, Server) {
    let cases: Value = serde_json::from_str(CASES).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let database = fixture_database(directory.path());
    rusqlite::Connection::open(&database)
        .unwrap()
        .execute(
            "INSERT INTO app_settings(tenant_id,key,value) VALUES('default','integrations',?1)",
            [cases["integrations"].as_str().unwrap()],
        )
        .unwrap();
    let server = Server::start(directory.path(), Some("1")).await;
    (directory, server)
}

#[tokio::test(flavor = "multi_thread")]
async fn settings_routes_match_the_node_oracle_and_survive_restart() {
    let cases: Value = serde_json::from_str(CASES).unwrap();
    let oracle: Value = serde_json::from_str(ORACLE).unwrap();
    let (directory, server) = seeded().await;

    let steps = cases["steps"].as_array().unwrap();
    let replies = oracle["replies"].as_array().unwrap();
    assert_eq!(steps.len(), replies.len());
    let mut exact = 0;
    let mut intended_differences = 0;
    for (index, (step, node)) in steps.iter().zip(replies).enumerate() {
        let context = format!("step {index}: {step}");
        let reply = server.send(step, &[COOKIE]).await;
        // These four recorded Node TypeErrors are malformed requests in Rust.
        let malformed_body = matches!(index, 11 | 12 | 31 | 50);
        if malformed_body {
            assert_eq!(node["status"], 500, "{context}");
            assert_malformed(&reply);
            intended_differences += 1;
        } else {
            assert_eq!(json!(reply.status), node["status"], "{context}");
        }
        assert_eq!(
            reply.cache_control.as_deref(),
            Some("private, no-store"),
            "{context}"
        );
        assert_eq!(server.stored(), node["stored"], "{context}");
        let fastify_refusal = node["body"]["code"]
            .as_str()
            .is_some_and(|code| code.starts_with("FST_"));
        if reply.status == 200 {
            assert_eq!(json!(reply.content_type), node["content_type"], "{context}");
            assert_eq!(reply.json(), node["body"], "{context}");
            exact += 1;
            continue;
        }
        assert_eq!(reply.content_type.as_deref(), Some(PROBLEM), "{context}");
        // Rust answers its own problem text instead of Fastify's error code or
        // Node's TypeError; every other refusal keeps Node's `detail`.
        if reply.status < 500 && !fastify_refusal && !malformed_body {
            let body = pp_api::problem::without_envelope(reply.json());
            assert_eq!(body, node["body"], "{context}");
            exact += 1;
        }
    }
    assert_eq!(intended_differences, 4);
    assert_eq!(steps.len() - intended_differences, 48);
    assert_eq!(exact, 43, "replies matched exactly");
    let saved = server.stored();
    assert_eq!(saved, replies.last().unwrap()["stored"]);
    server.stop().await;

    let server = Server::start(directory.path(), Some("1")).await;
    assert_eq!(server.stored(), saved);
    let read_back = [
        ("/settings/date-format", json!({"format": "dmy_short"})),
        (
            "/settings/build-tracking",
            json!({"assembly_tracking": true}),
        ),
        (
            "/api/v1/settings/spoolman-default",
            json!({"integration_id": "sp1"}),
        ),
    ];
    for (path, body) in read_back {
        let reply = server
            .send(&json!({"method": "GET", "path": path}), &[COOKIE])
            .await;
        assert_eq!((reply.status, reply.json()), (200, body), "{path}");
    }
    server.stop().await;
}

fn assert_malformed(reply: &Reply) {
    assert_eq!(reply.status, 400);
    assert_eq!(reply.content_type.as_deref(), Some(PROBLEM));
    let body = reply.json();
    assert_eq!(body["status"], 400);
    assert_eq!(body["type"], "urn:print-partner:problem:malformed-request");
    assert_eq!(body["detail"], "Request is invalid");
}

#[tokio::test(flavor = "multi_thread")]
async fn settings_routes_refuse_null_and_absent_bodies_without_writing() {
    let (_directory, server) = seeded().await;
    let before = server.stored();
    for prefix in ["", "/api/v1"] {
        for setting in ["date-format", "build-tracking", "spoolman-default"] {
            let path = format!("{prefix}/settings/{setting}");
            for step in [
                json!({"method": "PUT", "path": path,
                       "content_type": "application/json", "body": "null"}),
                json!({"method": "PUT", "path": path}),
            ] {
                assert_malformed(&server.send(&step, &[COOKIE]).await);
                assert_eq!(server.stored(), before, "{step}");
            }
        }
    }
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn settings_routes_refuse_bad_credentials_and_cross_site_writes_without_writing() {
    let (_directory, server) = seeded().await;
    let before = server.stored();
    let paths = [
        "/settings/date-format",
        "/api/v1/settings/build-tracking",
        "/settings/spoolman-default",
    ];
    let wrong = [("cookie", "pp_session=not-a-session")];
    for path in paths {
        for headers in [&[][..], &wrong[..]] {
            for step in [
                json!({"method": "GET", "path": path}),
                json!({"method": "PUT", "path": path, "content_type": "application/json",
                       "body": r#"{"format":"iso","assembly_tracking":true,"integration_id":"sp1"}"#}),
            ] {
                let reply = server.send(&step, headers).await;
                assert_eq!(reply.status, 401, "{step} {headers:?}");
                assert_eq!(reply.content_type.as_deref(), Some(PROBLEM));
            }
        }
    }
    let write = json!({"method": "PUT", "path": "/settings/date-format", "cross_site": true,
                       "content_type": "application/json", "body": r#"{"format":"iso"}"#});
    assert_eq!(server.send(&write, &[COOKIE]).await.status, 403);
    assert_eq!(server.stored(), before);
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn settings_routes_stay_unmounted_without_the_rebuild_flag() {
    let (directory, server) = seeded().await;
    server.stop().await;
    let server = Server::start(directory.path(), None).await;
    let step = json!({"method": "GET", "path": "/settings/date-format"});
    assert_eq!(server.send(&step, &[COOKIE]).await.status, 404);
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn settings_routes_take_an_api_key_without_origin_and_answer_head() {
    let (_directory, server) = seeded().await;
    let auth = server
        .owner
        .rebuild_auth_with_policy(policy(), AuthLifetimes::default())
        .unwrap();
    let create = auth::Request::CreateKey {
        session: Secret::new("read-fixture-secret".into()),
    };
    let created = auth.submit(create, Arc::default(), WAIT).unwrap().recv();
    let Ok(Ok(auth::Outcome::KeyCreated { key, .. })) = created else {
        panic!("key expected");
    };
    let bearer = format!("Bearer {}", key.expose());
    let path = "/api/v1/settings/build-tracking";
    let put = json!({"method": "PUT", "path": path, "cross_site": true,
                     "content_type": "application/json", "body": r#"{"assembly_tracking":true}"#});
    let written = server.send(&put, &[("authorization", &bearer)]).await;
    assert_eq!(
        (written.status, written.json()),
        (200, json!({"assembly_tracking": true}))
    );
    assert_eq!(server.stored()["build_tracking_assembly"], json!("1"));
    let head = json!({"method": "HEAD", "path": path, "cross_site": true});
    let head = server.send(&head, &[("authorization", &bearer)]).await;
    assert_eq!(head.status, 200);
    assert!(head.body.is_empty());
    server.stop().await;
}

#[tokio::test]
async fn settings_support_bindings_and_documents_survive_restart() {
    let (directory, server) = seeded().await;
    let expected_bindings = assert_bindings_lifecycle(&server).await;
    server.stop().await;

    let server = Server::start(directory.path(), Some("1")).await;
    let reply = server
        .send(
            &json!({"method":"GET", "path":"/settings/printer-plan-bindings"}),
            &[COOKIE],
        )
        .await;
    let mut body = reply.json();
    normalize_stamps(&mut body["bindings"]);
    assert_eq!(body, expected_bindings);

    for path in [
        "/help/workflow",
        "/api/v1/help/workflow",
        "/settings/update-check",
        "/settings/printer-plan-bindings",
        "/api/v1/plans.json",
        "/api/v1/openapi.json/x",
        "/api/x.json",
    ] {
        let anonymous = server
            .send(&json!({"method":"GET", "path":path}), &[])
            .await;
        assert_eq!(anonymous.status, 401, "{path}");
    }
    for method in ["PUT", "DELETE"] {
        let path = if method == "PUT" {
            "/settings/printer-plan-bindings"
        } else {
            "/settings/printer-plan-bindings/second"
        };
        let step =
            json!({"method":method, "path":path, "body":"{}", "content_type":"application/json"});
        assert_eq!(server.send(&step, &[]).await.status, 401);
        let mut cross_site = step;
        cross_site["cross_site"] = json!(true);
        assert_eq!(server.send(&cross_site, &[COOKIE]).await.status, 403);
    }
    assert_support_reads(&server).await;
    server.stop().await;

    rusqlite::Connection::open(directory.path().join("print-partner.db"))
        .unwrap()
        .execute(
            "INSERT OR REPLACE INTO app_settings VALUES('default','external_access_mode','off')",
            [],
        )
        .unwrap();
    let server = Server::start(directory.path(), Some("1")).await;
    let help = server
        .send(
            &json!({"method":"GET", "path":"/api/v1/help/workflow"}),
            &[COOKIE],
        )
        .await;
    assert_eq!(
        String::from_utf8(help.body).unwrap(),
        include_str!("../src/settings_support/workflow-help.txt")
    );
    server.stop().await;
}

async fn assert_binding_step(
    server: &Server,
    request: Value,
    expected_body: Value,
    expected_stored: Value,
) {
    let reply = server.send(&request, &[COOKIE]).await;
    assert_eq!(reply.status, 200);
    let mut body = reply.json();
    if let Some(bindings) = body.get_mut("bindings") {
        normalize_stamps(bindings);
    }
    assert_eq!(body, expected_body);

    let reader = server.owner.client().reader(WAIT).unwrap();
    let mut stored = match reader.snapshot("default", "printer.plan_bindings").unwrap() {
        SettingSnapshot::Stored { value } => serde_json::from_str(&value).unwrap(),
        SettingSnapshot::Missing => Value::Null,
    };
    normalize_stamps(&mut stored);
    assert_eq!(stored, expected_stored);
}

fn binding_entry(integration_id: &str, profile_id: Option<i64>) -> Value {
    json!({
        "integration_id": integration_id,
        "profile_id": profile_id,
        "updated_at": "<timestamp>",
    })
}

fn binding_put(path: &str, content_type: &str, body: &str) -> Value {
    json!({
        "method": "PUT",
        "path": path,
        "content_type": content_type,
        "body": body,
    })
}

async fn assert_bindings_lifecycle(server: &Server) -> Value {
    let a12 = binding_entry("printer/a", Some(12));
    let a_null = binding_entry("printer/a", None);
    let second_14 = binding_entry("second", Some(14));
    let empty_null = binding_entry("", None);
    let third_null = binding_entry("third", None);
    let put = "/settings/printer-plan-bindings";
    let v1 = "/api/v1/settings/printer-plan-bindings";
    let steps = [
        (
            json!({"method":"GET", "path":put}),
            json!({"bindings":[]}),
            Value::Null,
        ),
        (
            binding_put(
                put,
                "application/json",
                r#"{"integration_id":" printer/a ","profile_id":12}"#,
            ),
            json!({"bindings":[a12]}),
            json!([a12]),
        ),
        (
            binding_put(
                v1,
                "application/json",
                r#"{"integration_id":"second","profile_id":"14"}"#,
            ),
            json!({"bindings":[a12, second_14]}),
            json!([a12, second_14]),
        ),
        (
            binding_put(
                put,
                "application/json",
                r#"{"integration_id":"printer/a","profile_id":null}"#,
            ),
            json!({"bindings":[a_null, second_14]}),
            json!([a_null, second_14]),
        ),
        (
            json!({"method":"GET", "path":v1}),
            json!({"bindings":[a_null, second_14]}),
            json!([a_null, second_14]),
        ),
        (
            json!({"method":"DELETE", "path":format!("{v1}/printer%2Fa")}),
            json!({"ok":true}),
            json!([second_14]),
        ),
        (
            json!({"method":"DELETE", "path":format!("{put}/missing")}),
            json!({"ok":true}),
            json!([second_14]),
        ),
        (
            binding_put(put, "application/json", "{}"),
            json!({"bindings":[second_14, empty_null]}),
            json!([second_14, empty_null]),
        ),
        (
            binding_put(
                put,
                "text/plain",
                r#"{"integration_id":"ignored","profile_id":4}"#,
            ),
            json!({"bindings":[second_14, empty_null]}),
            json!([second_14, empty_null]),
        ),
        // Non-string integration_id and bool/blank profile_id do not perform JS coercions.
        (
            binding_put(
                put,
                "application/json",
                r#"{"integration_id":123,"profile_id":true}"#,
            ),
            json!({"bindings":[second_14, empty_null]}),
            json!([second_14, empty_null]),
        ),
        (
            binding_put(
                put,
                "application/json",
                r#"{"integration_id":"third","profile_id":""}"#,
            ),
            json!({"bindings":[second_14, empty_null, third_null]}),
            json!([second_14, empty_null, third_null]),
        ),
    ];
    for (request, expected_body, expected_stored) in steps {
        assert_binding_step(server, request, expected_body, expected_stored).await;
    }
    json!({"bindings":[second_14, empty_null, third_null]})
}

async fn assert_support_reads(server: &Server) {
    let shapes: Value =
        serde_json::from_str(include_str!("../src/settings_support/openapi-shapes.json")).unwrap();
    let mut expected = shapes["metadata"].clone();
    expected["paths"] = json!({});
    for group in shapes["route_groups"].as_array().unwrap() {
        for path in group["paths"].as_array().unwrap() {
            expected["paths"][path.as_str().unwrap()] = group["shape"].clone();
        }
    }
    for path in ["/api/v1/openapi.json", "/api/v2/openapi.json"] {
        let reply = server
            .send(&json!({"method":"GET", "path":path}), &[])
            .await;
        assert_eq!(reply.status, 200);
        assert_document_shapes(&reply.json(), "");
        assert_eq!(reply.json(), expected);
    }
    let redirect = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
        .get(format!("{}/openapi.json", server.origin))
        .send()
        .await
        .unwrap();
    assert_eq!(redirect.status(), 302);
    assert_eq!(redirect.headers()["location"], "/api/v1/openapi.json");
    let desktop = server
        .send(
            &json!({"method":"GET", "path":"/settings/update-check?refresh=1"}),
            &[COOKIE],
        )
        .await;
    assert_eq!(desktop.json()["enabled"], false);
    assert!(desktop.json()["checked_at"].is_null());
    let help = server
        .send(&json!({"method":"GET", "path":"/help/workflow"}), &[COOKIE])
        .await;
    let expected_help = format!(
        "{}\n- **API.** OpenAPI is available at `/api/v1/openapi.json`. Self-hosted installations can require an API key.\n",
        include_str!("../src/settings_support/workflow-help.txt")
    );
    assert_eq!(String::from_utf8(help.body).unwrap(), expected_help);
}

fn normalize_stamps(value: &mut Value) {
    if let Some(items) = value.as_array_mut() {
        for item in items {
            if let Some(stamp) = item.get_mut("updated_at") {
                assert!(stamp.as_str().unwrap().ends_with('Z'));
                *stamp = json!("<timestamp>");
            }
        }
    }
}

fn assert_document_shapes(value: &Value, key: &str) {
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                assert_document_shapes(value, key);
            }
        }
        Value::Array(items) => {
            for value in items {
                assert_document_shapes(value, key);
            }
        }
        Value::String(text) => {
            // A parameter named token is a route shape, never a credential value.
            if key == "name" && text == "token" {
                return;
            }
            let lower = text.to_lowercase();
            for word in ["token", "secret", "password"] {
                assert!(!lower.contains(word), "{key}");
            }
            assert!(
                !text.starts_with('/')
                    && !text.starts_with("\\")
                    && !text.contains(":\\")
                    && !text.contains(":/")
            );
            assert!(!text.contains("://") && !text.contains("agent-fleet"));
        }
        _ => (),
    }
}

#[tokio::test]
async fn settings_support_runtime_flag_off_registers_no_public_or_private_routes() {
    let directory = tempfile::tempdir().unwrap();
    let server = Server::start(directory.path(), None).await;
    for path in [
        "/api/v1/openapi.json",
        "/api/v2/openapi.json",
        "/openapi.json",
        "/help/workflow",
        "/settings/printer-plan-bindings",
        "/settings/update-check",
    ] {
        assert_eq!(
            server
                .send(&json!({"method":"GET", "path":path}), &[])
                .await
                .status,
            404
        );
    }
    server.stop().await;
}

#[tokio::test]
async fn settings_support_corrupt_bindings_are_redacted_and_not_overwritten() {
    let directory = tempfile::tempdir().unwrap();
    let database = fixture_database(directory.path());
    let raw = "untrusted-private-state";
    rusqlite::Connection::open(&database)
        .unwrap()
        .execute(
            "INSERT INTO app_settings VALUES('default','printer.plan_bindings',?1)",
            [raw],
        )
        .unwrap();
    let server = Server::start(directory.path(), Some("1")).await;
    for method in ["GET", "PUT", "DELETE"] {
        let path = if method == "DELETE" {
            "/settings/printer-plan-bindings/a"
        } else {
            "/settings/printer-plan-bindings"
        };
        let reply = server
            .send(
                &json!({"method":method,"path":path,"body":"{}","content_type":"application/json"}),
                &[COOKIE],
            )
            .await;
        assert_eq!(reply.status, 500);
        assert!(!String::from_utf8(reply.body).unwrap().contains(raw));
    }
    assert_eq!(
        server
            .owner
            .client()
            .reader(WAIT)
            .unwrap()
            .snapshot("default", "printer.plan_bindings")
            .unwrap(),
        SettingSnapshot::Stored { value: raw.into() }
    );
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn secret_settings_match_node_bytes_redact_responses_and_restart() {
    let cases: Value = serde_json::from_str(include_str!(
        "../../../../fixtures/admin/secret-settings-cases.json"
    ))
    .unwrap();
    let oracle: Value = serde_json::from_str(include_str!(
        "../../../../fixtures/admin/secret-settings-oracle.json"
    ))
    .unwrap();
    let (directory, mut server) = seeded().await;
    server.keys = cases["keys"].clone();
    for (index, (step, node)) in cases["steps"]
        .as_array()
        .unwrap()
        .iter()
        .zip(oracle["replies"].as_array().unwrap())
        .enumerate()
    {
        let reply = server.send(step, &[COOKIE]).await;
        assert_eq!(
            reply.status,
            node["status"].as_u64().unwrap() as u16,
            "step {index}"
        );
        let mut expected = node["body"].clone();
        if expected["webhook_url"].is_string() {
            expected["webhook_url"] = json!("https://discord.com/[REDACTED]");
        }
        let actual = if reply.status >= 400 {
            pp_api::problem::without_envelope(reply.json())
        } else {
            reply.json()
        };
        assert_eq!(actual, expected, "step {index}");
        assert!(!String::from_utf8_lossy(&reply.body).contains("obviously-fake"));
        assert_secret_storage(&server, &node["stored"], &format!("step {index}"));
    }
    for (path, body) in [
        (
            "github-pat",
            json!({"token":"obviously-fake-persistent-pat"}),
        ),
        (
            "discord-notify",
            json!({"webhook_url":"https://discord.com/api/webhooks/123/obviously-fake-persistent-webhook"}),
        ),
    ] {
        let step = json!({"method":"PUT","path":format!("/settings/{path}"),"content_type":"application/json","body":body.to_string()});
        assert_eq!(server.send(&step, &[COOKIE]).await.status, 200);
    }
    let before = server.stored();
    assert_persistent_secrets(&server, &before);
    for prefix in ["", "/api/v1"] {
        for path in ["github-pat", "discord-notify"] {
            let step = json!({"method":"PUT","path":format!("{prefix}/settings/{path}"),"content_type":"application/json","body":"{}"});
            assert_eq!(server.send(&step, &[]).await.status, 401);
            let mut cross = step.clone();
            cross["cross_site"] = json!(true);
            assert_eq!(server.send(&cross, &[COOKIE]).await.status, 403);
        }
    }
    assert_eq!(server.stored(), before);
    server.stop().await;
    let mut server = Server::start(directory.path(), Some("true")).await;
    server.keys = cases["keys"].clone();
    assert_persistent_secrets(&server, &before);
    let step = json!({"method":"GET","path":"/api/v1/settings/discord-notify"});
    assert_eq!(
        server.send(&step, &[COOKIE]).await.json(),
        json!({"webhook_url":"https://discord.com/[REDACTED]","notify_on_update":false,"notify_on_sync":true,"auto_sync_updates":true})
    );
    let pat = json!({"method":"GET","path":"/settings/github-pat"});
    assert_eq!(
        server.send(&pat, &[COOKIE]).await.json(),
        json!({"configured":true,"masked":null})
    );
    server.stop().await;
    let server = Server::start(directory.path(), None).await;
    for path in ["github-pat", "discord-notify"] {
        let step = json!({"method":"GET","path":format!("/settings/{path}")});
        assert_eq!(server.send(&step, &[COOKIE]).await.status, 404);
    }
    server.stop().await;
}

fn assert_persistent_secrets(server: &Server, expected_stored: &Value) {
    assert_eq!(server.stored(), *expected_stored);
    assert_eq!(expected_stored["github_pat"], Value::Null);
    assert_eq!(expected_stored["discord_notify_webhook_url"], Value::Null);
    let secret_store = server.owner.secret_store();
    assert_eq!(
        secret_store
            .get("default", "github_pat")
            .unwrap()
            .as_deref(),
        Some("obviously-fake-persistent-pat")
    );
    assert_eq!(
        secret_store
            .get("default", "discord_notify_webhook_url")
            .unwrap()
            .as_deref(),
        Some("https://discord.com/api/webhooks/123/obviously-fake-persistent-webhook")
    );
}

fn assert_secret_storage(server: &Server, expected_stored: &Value, context: &str) {
    let stored = server.stored();
    let secret_store = server.owner.secret_store();
    for key in ["github_pat", "discord_notify_webhook_url"] {
        assert_eq!(stored[key], Value::Null, "{context}: sqlite {key}");
        let expected = expected_stored[key]
            .as_str()
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        assert_eq!(
            secret_store.get("default", key).unwrap(),
            expected,
            "{context}: secret_store {key}"
        );
    }
    for key in [
        "discord_notify_on_update",
        "discord_notify_on_sync",
        "discord_auto_sync_updates",
    ] {
        assert_eq!(stored[key], expected_stored[key], "{context}: {key}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn source_update_check_settings_match_node_share_discord_flag_and_restart() {
    let cases: Value = serde_json::from_str(include_str!(
        "../../../../fixtures/admin/source-update-check-cases.json"
    ))
    .unwrap();
    let oracle: Value = serde_json::from_str(include_str!(
        "../../../../fixtures/admin/source-update-check-oracle.json"
    ))
    .unwrap();
    let (directory, mut server) = seeded().await;
    server.keys = cases["keys"].clone();
    let steps = cases["steps"].as_array().unwrap();
    let replies = oracle["replies"].as_array().unwrap();
    assert_eq!(steps.len(), replies.len());
    for (index, (step, node)) in steps.iter().zip(replies).enumerate() {
        let reply = server.send(step, &[COOKIE]).await;
        assert_eq!(
            reply.status,
            node["status"].as_u64().unwrap() as u16,
            "step {index}"
        );
        let actual = if reply.status >= 400 {
            pp_api::problem::without_envelope(reply.json())
        } else {
            reply.json()
        };
        assert_eq!(actual, node["body"], "step {index}");
        assert_eq!(server.stored(), node["stored"], "step {index}");
    }

    let before_malformed = server.stored();
    for malformed in ["null", "{bad"] {
        let step = json!({
            "method": "PUT",
            "path": "/settings/source-update-check",
            "content_type": "application/json",
            "body": malformed,
        });
        assert_eq!(server.send(&step, &[COOKIE]).await.status, 400);
        assert_eq!(server.stored(), before_malformed);
    }

    let database = directory.path().join("print-partner.db");
    let conn = rusqlite::Connection::open(&database).unwrap();
    conn.execute(
        "INSERT INTO app_settings(tenant_id,key,value) VALUES('default','source_update_check_last_run_at',?1)
         ON CONFLICT(tenant_id,key) DO UPDATE SET value=excluded.value",
        ["2026-11-30T12:00:00.000Z"],
    )
    .unwrap();
    assert_eq!(
        server
            .send(
                &json!({"method":"GET","path":"/settings/source-update-check"}),
                &[COOKIE],
            )
            .await
            .json(),
        json!({"interval_hours":6,"auto_sync_updates":false,"last_checked_at":"2026-11-30T12:00:00.000Z"})
    );
    conn.execute(
        "INSERT INTO app_settings(tenant_id,key,value) VALUES('default','source_update_check_last_run_at','')
         ON CONFLICT(tenant_id,key) DO UPDATE SET value=excluded.value",
        [],
    )
    .unwrap();
    for invalid_hours in ["nope", "169", "-1", "1.5"] {
        conn.execute(
            "INSERT INTO app_settings(tenant_id,key,value) VALUES('default','source_update_check_hours',?1)
             ON CONFLICT(tenant_id,key) DO UPDATE SET value=excluded.value",
            [invalid_hours],
        )
        .unwrap();
        assert_eq!(
            server
                .send(
                    &json!({"method":"GET","path":"/settings/source-update-check"}),
                    &[COOKIE],
                )
                .await
                .json(),
            json!({"interval_hours":24,"auto_sync_updates":false,"last_checked_at":null})
        );
    }
    drop(conn);

    assert_eq!(
        server
            .send(
                &json!({
                    "method": "PUT",
                    "path": "/settings/source-update-check",
                    "content_type": "application/json",
                    "body": r#"{"interval_hours":48,"auto_sync_updates":true}"#,
                }),
                &[COOKIE],
            )
            .await
            .status,
        200
    );

    let before = server.stored();
    for prefix in ["", "/api/v1"] {
        let get_step =
            json!({"method":"GET","path":format!("{prefix}/settings/source-update-check")});
        assert_eq!(server.send(&get_step, &[]).await.status, 401);
        let put_step = json!({
            "method": "PUT",
            "path": format!("{prefix}/settings/source-update-check"),
            "content_type": "application/json",
            "body": r#"{"interval_hours":12}"#,
        });
        assert_eq!(server.send(&put_step, &[]).await.status, 401);
        let mut cross = put_step.clone();
        cross["cross_site"] = json!(true);
        assert_eq!(server.send(&cross, &[COOKIE]).await.status, 403);
    }
    assert_eq!(server.stored(), before);
    server.stop().await;

    let mut server = Server::start(directory.path(), Some("true")).await;
    server.keys = cases["keys"].clone();
    assert_eq!(server.stored(), before);
    assert_eq!(
        server
            .send(
                &json!({"method":"GET","path":"/api/v1/settings/source-update-check"}),
                &[COOKIE],
            )
            .await
            .json(),
        json!({"interval_hours":48,"auto_sync_updates":true,"last_checked_at":null})
    );
    server.stop().await;

    let server = Server::start(directory.path(), None).await;
    for prefix in ["", "/api/v1"] {
        assert_eq!(
            server
                .send(
                    &json!({"method":"GET","path":format!("{prefix}/settings/source-update-check")}),
                    &[COOKIE],
                )
                .await
                .status,
            404
        );
        assert_eq!(
            server
                .send(
                    &json!({
                        "method": "PUT",
                        "path": format!("{prefix}/settings/source-update-check"),
                        "content_type": "application/json",
                        "body": "{}",
                    }),
                    &[COOKIE],
                )
                .await
                .status,
            404
        );
    }
    server.stop().await;
}
