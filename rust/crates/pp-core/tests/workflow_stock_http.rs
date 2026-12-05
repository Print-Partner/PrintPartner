//! Workflow and task feed Spoolman shortfalls over the full mounted
//! `read_router` (HTTP `/api/v2/plans/{id}/workflow`, `/api/v2/tasks`, and
//! MCP `get_build_workflow`). Inventory comes from a loopback Spoolman
//! stand-in serving `fixtures/integrations/spoolman`; no test contacts a real
//! Spoolman. Storage is a disposable copy of `accepted-plan-node.db`.
#![cfg(feature = "desktop_rebuild")]

use axum::{
    extract::{Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use pp_core::DesktopRebuild;
use pp_core::rebuild_api::{
    AuthHttpConfig, AuthRoutes, CookieTransport, ProviderClient, ResetMailer, read_router,
};
use pp_storage::{
    Limits, WriterOwner,
    auth::{
        AuthPolicy, FirstUserTenant, RegistrationPolicy, Secret, SessionTenantPolicy,
        rebuild::AuthLifetimes,
    },
};
use reqwest::Client;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

#[path = "../../pp-storage/tests/common/scratch.rs"]
mod scratch;

const SESSION: &str = "read-fixture-secret";
const FILAMENTS: &str = include_str!("../../../../fixtures/integrations/spoolman/filaments.json");
const SUFFICIENT: &str =
    include_str!("../../../../fixtures/integrations/spoolman/spools-sufficient.json");
const SHORT: &str = include_str!("../../../../fixtures/integrations/spoolman/spools-short.json");
/// Included Part (ID 2, one remaining unit) uses filament 2 of `local`, with
/// one checked-off unit under send `link-a`.
const SETUP: &str = "
    UPDATE parts SET filament_color_id=' spoolman:local:filament:2 ' WHERE id=2;
    INSERT INTO app_settings(tenant_id,key,value)
      VALUES('default','feature_toggles','{\"spoolman\":true}');
    INSERT INTO print_jobs(id,tenant_id,profile_id,at,status,filament_consumed_g,link_id)
      VALUES('job-1','default',1,'2026-10-03T00:00:00.000Z','sent',NULL,'link-a');
    INSERT INTO print_job_parts(id,tenant_id,job_id,at,profile_id,part_id,result,link_id)
      VALUES('job-1-0','default','job-1','2026-10-03T00:00:00.000Z',1,2,'confirmed','link-a');";
/// Measured 42 g for `link-a`'s one unit. Installed after `WriterOwner::open`
/// installs `print_link_grams`.
const GRAMS: &str = "INSERT INTO print_link_grams(tenant_id,link_id,grams,units,basis,updated_at)
    VALUES('default','link-a',42,1,'measured','2026-10-03T01:00:00.000Z');";

struct Stub {
    spools: &'static str,
    fail: bool,
    requests: AtomicUsize,
    log: Mutex<Vec<(String, String)>>,
}

impl Stub {
    fn new(spools: &'static str) -> Self {
        Self {
            spools,
            fail: false,
            requests: AtomicUsize::new(0),
            log: Mutex::new(Vec::new()),
        }
    }
}

async fn spoolman(State(stub): State<Arc<Stub>>, request: Request) -> Response {
    stub.requests.fetch_add(1, Ordering::SeqCst);
    let path = request.uri().path().to_owned();
    stub.log
        .lock()
        .unwrap()
        .push((request.method().to_string(), path.clone()));
    let body = match (stub.fail, request.method().as_str(), path.as_str()) {
        (true, ..) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        (_, "GET", "/api/v1/filament") => FILAMENTS,
        (_, "GET", "/api/v1/spool") => stub.spools,
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    ([(header::CONTENT_TYPE, "application/json")], body).into_response()
}

fn policy() -> AuthPolicy {
    AuthPolicy {
        registration: RegistrationPolicy::Open,
        first_user: FirstUserTenant::NewUser,
        session_tenant: SessionTenantPolicy::AccountTenant,
    }
}

fn auth_routes(origin: &str) -> AuthRoutes {
    AuthRoutes {
        http: AuthHttpConfig::new(origin, CookieTransport::LoopbackHttp, false, None, false)
            .unwrap(),
        policy: policy(),
        lifetimes: AuthLifetimes::shorter(
            Duration::from_secs(3600),
            Some(Duration::from_secs(600)),
        )
        .unwrap(),
        providers: ProviderClient::new(None, None).unwrap(),
        mail: ResetMailer::disabled(),
    }
}

struct Harness {
    owner: Option<Arc<Mutex<WriterOwner>>>,
    origin: String,
    bearer: String,
    client: Client,
    serving: Option<pp_api::serving::Serving>,
    stub_task: tokio::task::JoinHandle<()>,
    stub: Arc<Stub>,
    // Dropped last so storage closes before the directory is removed.
    directory: scratch::Scratch,
}

impl Harness {
    async fn new(spools: &'static str, fail: bool, sql: &str) -> Self {
        let mut stub_state = Stub::new(spools);
        stub_state.fail = fail;
        let stub = Arc::new(stub_state);
        let stub_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let stub_origin = format!("http://{}", stub_listener.local_addr().unwrap());
        let stub_service = axum::Router::new()
            .fallback(spoolman)
            .with_state(Arc::clone(&stub))
            .into_make_service_with_connect_info::<std::net::SocketAddr>();
        let stub_task =
            tokio::spawn(async move { axum::serve(stub_listener, stub_service).await.unwrap() });

        let directory = scratch::Scratch::new("pp-workflow-stock-");
        std::fs::create_dir_all(directory.join("repos/1/revisions/accepted")).unwrap();
        let database = directory.join("print-partner.db");
        std::fs::write(
            &database,
            include_bytes!("../../pp-storage/tests/fixtures/accepted-plan-node.db"),
        )
        .unwrap();
        let db = rusqlite::Connection::open(&database).unwrap();
        db.execute_batch(SETUP).unwrap();
        let integrations = json!([{"id": "local", "type": "spoolman", "name": "Workshop",
            "config": {"base_url": stub_origin, "api_key": "disposable-key"}}]);
        db.execute(
            "INSERT INTO app_settings(tenant_id,key,value) VALUES('default','integrations',?1)",
            [integrations.to_string()],
        )
        .unwrap();
        drop(db);

        let owner = Arc::new(Mutex::new(
            WriterOwner::open(&directory, Limits::default()).unwrap().0,
        ));
        let db = rusqlite::Connection::open(&database).unwrap();
        db.execute_batch(GRAMS).unwrap();
        db.execute_batch(sql).unwrap();
        drop(db);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let routes = auth_routes(&origin);
        let lifetimes = routes.lifetimes;
        let router = read_router(
            DesktopRebuild::from_value(Some("1")),
            Arc::clone(&owner),
            routes,
            &origin,
            "default",
            None,
        )
        .unwrap()
        .expect("flag on mounts read routers");
        let serving = pp_api::serving::Serving::start(listener, router);

        let auth = owner
            .lock()
            .unwrap()
            .rebuild_auth_with_policy(policy(), lifetimes)
            .unwrap();
        let key = tokio::task::spawn_blocking(move || -> anyhow::Result<String> {
            let outcome = auth
                .submit(
                    pp_storage::auth::Request::CreateKey {
                        session: Secret::new(SESSION.into()),
                    },
                    Arc::new(AtomicBool::new(false)),
                    Duration::from_secs(2),
                )?
                .recv()??;
            let pp_storage::auth::Outcome::KeyCreated { key, .. } = outcome else {
                panic!("API key creation");
            };
            Ok(key.expose().to_owned())
        })
        .await
        .unwrap()
        .unwrap();

        Self {
            owner: Some(owner),
            origin,
            bearer: format!("Bearer {key}"),
            client: Client::builder().no_proxy().build().unwrap(),
            serving: Some(serving),
            stub_task,
            stub,
            directory,
        }
    }

    async fn get(&self, path: &str) -> (u16, Value) {
        let cookie = format!("pp_session={SESSION}");
        let response = self
            .client
            .get(format!("{}{path}", self.origin))
            .header("Origin", &self.origin)
            .header("Cookie", cookie)
            .send()
            .await
            .unwrap();
        let status = response.status().as_u16();
        let body = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
        (status, pp_api::problem::without_envelope(body))
    }

    async fn workflow(&self, id: i64) -> Value {
        let (status, body) = self.get(&format!("/api/v2/plans/{id}/workflow")).await;
        assert_eq!(status, 200, "{body}");
        body
    }

    async fn tasks(&self) -> Value {
        let (status, body) = self.get("/api/v2/tasks").await;
        assert_eq!(status, 200, "{body}");
        body
    }

    async fn mcp_workflow(&self, plan_id: i64) -> Value {
        let post = |body: Value, session: Option<String>| {
            let mut request = self
                .client
                .post(format!("{}/mcp", self.origin))
                .header("Origin", &self.origin)
                .header("Authorization", &self.bearer)
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .body(body.to_string());
            if let Some(session) = session {
                request = request.header("mcp-session-id", session);
            }
            request.send()
        };
        let response = post(
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": "2025-06-18", "capabilities": {},
                "clientInfo": {"name": "gre-1164", "version": "0.0.1"}}}),
            None,
        )
        .await
        .unwrap();
        assert_eq!(response.status(), 200);
        let session = response.headers()["mcp-session-id"]
            .to_str()
            .unwrap()
            .to_owned();
        response.text().await.unwrap();
        let initialized = post(
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            Some(session.clone()),
        )
        .await
        .unwrap();
        assert!(initialized.status().is_success());
        initialized.text().await.unwrap();
        let body = post(
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
                "name": "get_build_workflow", "arguments": {"plan_id": plan_id}}}),
            Some(session.clone()),
        )
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
        let data = body
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .map(str::trim)
            .find(|data| !data.is_empty())
            .unwrap_or(&body);
        let rpc: Value = serde_json::from_str(data).unwrap();
        self.client
            .delete(format!("{}/mcp", self.origin))
            .header("Origin", &self.origin)
            .header("Authorization", &self.bearer)
            .header("mcp-session-id", session)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let result = &rpc["result"];
        assert_ne!(result["isError"], true, "{rpc}");
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    }

    fn requests(&self) -> usize {
        self.stub.requests.load(Ordering::SeqCst)
    }

    fn request_log(&self) -> Vec<(String, String)> {
        self.stub.log.lock().unwrap().clone()
    }

    async fn stop(mut self) {
        if let Some(mut serving) = self.serving.take() {
            serving.stop().await.unwrap();
        }
        self.stub_task.abort();
        if let Some(owner) = self.owner.take() {
            Arc::try_unwrap(owner)
                .unwrap_or_else(|_| panic!("router still holds storage"))
                .into_inner()
                .unwrap()
                .shutdown()
                .unwrap();
        }
        drop(self.directory);
    }
}

fn task_for(feed: &Value, plan_id: i64) -> &Value {
    feed["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|task| task["plan_id"] == plan_id)
        .unwrap_or_else(|| panic!("missing task for plan {plan_id}: {feed}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn short_stock_reports_shortfall_across_workflow_tasks_and_mcp() {
    let harness = Harness::new(SHORT, false, "").await;
    let workflow = harness.workflow(1).await;
    let feed = harness.tasks().await;
    let mcp = harness.mcp_workflow(1).await;

    assert_eq!(workflow["stock"], json!({"kind": "ready", "shortfalls": 1}));
    assert_eq!(workflow["next_action"]["kind"], "resolve_stock_shortfall");
    assert_eq!(mcp, workflow);

    let task = task_for(&feed, 1);
    assert_eq!(task["attention"], true);
    assert_eq!(task["next_action"], workflow["next_action"]);
    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sufficient_stock_reports_zero_shortfalls_and_keeps_next_action() {
    let harness = Harness::new(SUFFICIENT, false, "").await;
    let workflow = harness.workflow(1).await;
    let feed = harness.tasks().await;
    let mcp = harness.mcp_workflow(1).await;

    assert_eq!(workflow["stock"], json!({"kind": "ready", "shortfalls": 0}));
    assert_ne!(workflow["next_action"]["kind"], "resolve_stock_shortfall");
    assert_eq!(mcp, workflow);
    assert_eq!(task_for(&feed, 1)["next_action"], workflow["next_action"]);
    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unrecorded_grams_stay_not_ready_and_skip_spoolman_requests() {
    let harness = Harness::new(SUFFICIENT, false, "DELETE FROM print_link_grams;").await;
    let workflow = harness.workflow(1).await;
    let feed = harness.tasks().await;
    let mcp = harness.mcp_workflow(1).await;

    assert_eq!(workflow["stock"], json!({"kind": "not_ready"}));
    assert_ne!(workflow["next_action"]["kind"], "resolve_stock_shortfall");
    assert_eq!(mcp, workflow);
    assert_eq!(task_for(&feed, 1)["next_action"], workflow["next_action"]);
    assert_eq!(harness.requests(), 0);
    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unreachable_spoolman_stays_not_ready_never_zero_or_shortfall() {
    let harness = Harness::new(SUFFICIENT, true, "").await;
    let workflow = harness.workflow(1).await;
    let feed = harness.tasks().await;
    let mcp = harness.mcp_workflow(1).await;

    assert_eq!(workflow["stock"], json!({"kind": "not_ready"}));
    assert_ne!(workflow["next_action"]["kind"], "resolve_stock_shortfall");
    assert_eq!(mcp, workflow);
    assert_eq!(task_for(&feed, 1)["next_action"], workflow["next_action"]);
    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn module_off_stays_not_ready_and_skips_spoolman_requests() {
    let harness = Harness::new(
        SUFFICIENT,
        false,
        "UPDATE app_settings SET value='{\"spoolman\":false}' WHERE key='feature_toggles';",
    )
    .await;
    let workflow = harness.workflow(1).await;
    let feed = harness.tasks().await;
    let mcp = harness.mcp_workflow(1).await;

    assert_eq!(workflow["stock"], json!({"kind": "not_ready"}));
    assert_ne!(workflow["next_action"]["kind"], "resolve_stock_shortfall");
    assert_eq!(mcp, workflow);
    assert_eq!(task_for(&feed, 1)["next_action"], workflow["next_action"]);
    assert_eq!(harness.requests(), 0);
    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tasks_feed_queries_shared_integration_once_across_multiple_builds() {
    let tok_excluded = "ppu_00000000000000000000000000000003";
    let tok_included = "ppu_00000000000000000000000000000004";
    let obj_excluded = format!("excluded__{tok_excluded}");
    let obj_included = format!("included__{tok_included}");
    let canonical = format!(
        "{{\"format\":\"required-unit-map-v1\",\"revision_id\":2,\"expected_unit_count\":2,\"rows\":[{{\"revision_part_id\":3,\"unit_index\":0,\"token\":\"{tok_excluded}\",\"object_name\":\"{obj_excluded}\"}},{{\"revision_part_id\":4,\"unit_index\":0,\"token\":\"{tok_included}\",\"object_name\":\"{obj_included}\"}}]}}"
    );
    let mapping_digest = hex::encode(Sha256::digest(canonical.as_bytes()));
    let second_build = format!(
        "INSERT INTO build_profiles(id,tenant_id,name,order_number,special_request,config_modified_at,last_recomputed_at,archived_at,last_used_at,accepted_plan_revision_id,accepted_plan_version)
           SELECT 2,tenant_id,'Second Tracked Build',order_number,special_request,config_modified_at,last_recomputed_at,archived_at,last_used_at,NULL,0 FROM build_profiles WHERE id=1;
         INSERT INTO parts(id,tenant_id,profile_id,match_key,relative_path,filename,source_layer,status,role,filament_color_id,filament_custom_hex,quantity_auto,quantity_override,quantity_effective,included,notes,github_blob_url,geometry_same,requirement,option_group_id,manifest_source,spoolman_spool_id)
           SELECT id+2,tenant_id,2,match_key,relative_path,filename,source_layer,status,role,filament_color_id,filament_custom_hex,quantity_auto,quantity_override,quantity_effective,included,notes,github_blob_url,geometry_same,requirement,option_group_id,manifest_source,spoolman_spool_id FROM parts WHERE profile_id=1;
         INSERT INTO plan_revision_input_sets(id,tenant_id,profile_id,input_set_digest,expected_input_count,recorded_at,published_at,format_version)
           SELECT 2,tenant_id,2,input_set_digest,expected_input_count,recorded_at,published_at,format_version FROM plan_revision_input_sets WHERE id=1;
         INSERT INTO plan_revision_inputs(id,tenant_id,input_set_id,source_id,source_layer,layer_order,tracking_kind,source_revision_id,manifest_digest,effective_naming_digest)
           SELECT 2,tenant_id,2,source_id,source_layer,layer_order,tracking_kind,source_revision_id,manifest_digest,effective_naming_digest FROM plan_revision_inputs WHERE input_set_id=1;
         INSERT INTO plan_accepted_input_sets(tenant_id,profile_id,input_set_id,accepted_at)
           SELECT tenant_id,2,2,accepted_at FROM plan_accepted_input_sets WHERE profile_id=1;
         INSERT INTO plan_revisions(id,tenant_id,profile_id,revision_number,parent_revision_id,input_set_id,provenance_kind,digest_format,snapshot_digest,created_by,accepted_by,created_at,accepted_at)
           SELECT 2,tenant_id,2,revision_number,parent_revision_id,2,provenance_kind,digest_format,snapshot_digest,created_by,accepted_by,created_at,accepted_at FROM plan_revisions WHERE id=1;
         UPDATE build_profiles SET accepted_plan_revision_id=2,accepted_plan_version=1 WHERE id=2;
         INSERT INTO plan_revision_parts(id,tenant_id,revision_id,projection_part_id,part_key,relative_path,filename,source_layer,status,role_inferred,role_override,filament_color_id,filament_custom_hex,spoolman_spool_id,quantity_inferred,quantity_override,quantity_effective,included,notes,github_blob_url,geometry_same,requirement,option_group_id,manifest_source,artifact_digest)
           SELECT id+2,tenant_id,2,projection_part_id+2,part_key,relative_path,filename,source_layer,status,role_inferred,role_override,filament_color_id,filament_custom_hex,spoolman_spool_id,quantity_inferred,quantity_override,quantity_effective,included,notes,github_blob_url,geometry_same,requirement,option_group_id,manifest_source,artifact_digest FROM plan_revision_parts WHERE revision_id=1;
         INSERT INTO profile_layers(id,tenant_id,profile_id,layer_order,layer_type,project_id)
           SELECT 2,tenant_id,2,layer_order,layer_type,project_id FROM profile_layers WHERE profile_id=1;
         INSERT INTO required_units(token,tenant_id,profile_id,created_in_revision_id,object_name,created_at)
           VALUES('{tok_excluded}','default',2,2,'{obj_excluded}','2026-10-02T21:06:51.938Z'),
                 ('{tok_included}','default',2,2,'{obj_included}','2026-10-02T21:06:51.938Z');
         INSERT INTO plan_revision_required_units(tenant_id,revision_id,revision_part_id,unit_index,required_unit_token)
           VALUES('default',2,3,0,'{tok_excluded}'),
                 ('default',2,4,0,'{tok_included}');
         INSERT INTO plan_revision_required_unit_sets(revision_id,tenant_id,profile_id,format,expected_unit_count,mapping_digest,created_at)
           VALUES(2,'default',2,'required-unit-map-v1',2,'{mapping_digest}','2026-10-02T21:06:51.938Z');
         INSERT INTO print_progress(id,tenant_id,part_id,unit_index,completed,assembled)
           VALUES(3,'default',3,0,0,0),
                 (4,'default',4,0,0,0);
         INSERT INTO print_jobs(id,tenant_id,profile_id,at,status,filament_consumed_g,link_id)
           VALUES('job-2','default',2,'2026-10-03T00:00:00.000Z','sent',NULL,'link-b');
         INSERT INTO print_job_parts(id,tenant_id,job_id,at,profile_id,part_id,result,link_id)
           VALUES('job-2-0','default','job-2','2026-10-03T00:00:00.000Z',2,4,'confirmed','link-b');
         INSERT INTO print_link_grams(tenant_id,link_id,grams,units,basis,updated_at)
           VALUES('default','link-b',42,1,'measured','2026-10-03T01:00:00.000Z');"
    );
    let harness = Harness::new(SHORT, false, &second_build).await;
    std::fs::create_dir_all(harness.directory.join("repos/2/revisions/accepted")).unwrap();

    let feed = harness.tasks().await;
    assert_eq!(feed["tasks"].as_array().unwrap().len(), 2, "{feed}");
    for id in [1, 2] {
        let task = task_for(&feed, id);
        assert_eq!(task["attention"], true, "{task}");
        assert_eq!(
            task["next_action"]["kind"], "resolve_stock_shortfall",
            "{task}"
        );
    }
    assert_eq!(
        harness.request_log(),
        vec![
            ("GET".into(), "/api/v1/filament".into()),
            ("GET".into(), "/api/v1/spool".into()),
        ]
    );
    harness.stop().await;
}
