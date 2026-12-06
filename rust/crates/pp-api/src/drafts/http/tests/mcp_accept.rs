//! MCP accepts a draft through the Plan tab's Accept preview and Accept
//! (GRE-1236): the proposal holds the previewed revision, confirm copies the
//! draft header once, and a stale proposal is refused and stays pending.
use super::*;
use crate::mcp::{McpHttpConfig, plan_accept::ConfirmGate, test_router};

/// A key-authenticated MCP session on its own loopback listener, served from
/// the draft server's writer.
pub(super) struct Mcp {
    origin: String,
    client: Client,
    headers: Vec<(&'static str, String)>,
    /// The listener's task; only the first session on a listener owns it.
    task: Option<tokio::task::JoinHandle<()>>,
}

impl Mcp {
    pub(super) async fn start(server: &ReadServer) -> Self {
        Self::configured(server, |config| config).await
    }

    async fn configured(
        server: &ReadServer,
        configure: impl FnOnce(McpHttpConfig) -> McpHttpConfig,
    ) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let (router, auth) = test_router(
            &server.owner,
            configure(McpHttpConfig::from_startup(&origin, "default", Some("1")).unwrap()),
            policy(),
        );
        let task = tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let created = tokio::task::spawn_blocking(move || {
            auth.submit(
                pp_storage::auth::Request::CreateKey {
                    session: pp_storage::auth::Secret::new("required-unit-fixture-secret".into()),
                },
                Arc::new(AtomicBool::new(false)),
                Duration::from_secs(2),
            )
            .unwrap()
            .recv()
            .unwrap()
            .unwrap()
        })
        .await
        .unwrap();
        let pp_storage::auth::Outcome::KeyCreated { key, .. } = created else {
            panic!("API key creation");
        };
        let mcp = Self {
            origin,
            client: Client::builder().no_proxy().build().unwrap(),
            headers: vec![("authorization", format!("Bearer {}", key.expose()))],
            task: Some(task),
        };
        mcp.session().await
    }

    /// Another MCP session on this listener with the same key.
    async fn another_session(&self) -> Self {
        Self {
            origin: self.origin.clone(),
            client: self.client.clone(),
            headers: self.headers[..1].to_vec(),
            task: None,
        }
        .session()
        .await
    }

    /// Initializes a session with this key and keeps its id.
    async fn session(mut self) -> Self {
        let initialize = json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{
            "protocolVersion":"2025-06-18","capabilities":{},
            "clientInfo":{"name":"gre-1236","version":"0.0.1"}}});
        let response = self.send(&initialize).await;
        let session = response.headers()["mcp-session-id"]
            .to_str()
            .unwrap()
            .to_owned();
        self.headers.push(("mcp-session-id", session));
        self.headers
            .push(("mcp-protocol-version", "2025-06-18".into()));
        let initialized = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
        assert_eq!(self.send(&initialized).await.status(), 202);
        self
    }

    async fn send(&self, body: &Value) -> reqwest::Response {
        let mut request = self
            .client
            .post(format!("{}/mcp", self.origin))
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(body.to_string());
        for (name, value) in &self.headers {
            request = request.header(*name, value);
        }
        request.send().await.unwrap()
    }

    /// Calls `name`; returns whether it is a tool error and its JSON text.
    pub(super) async fn call(&self, name: &str, arguments: Value) -> (bool, Value) {
        let body = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":name,"arguments":arguments}});
        let text = self.send(&body).await.text().await.unwrap();
        let data = text
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .map(str::trim)
            .find(|data| !data.is_empty())
            .unwrap_or(&text);
        let reply: Value = serde_json::from_str(data).unwrap();
        let result = &reply["result"];
        let content = result["content"][0]["text"].as_str().unwrap();
        (
            result["isError"] == true,
            serde_json::from_str(content).unwrap(),
        )
    }
}

impl Mcp {
    pub(super) async fn propose(&self) -> (bool, Value) {
        self.call(
            "propose_apply_plan_draft",
            json!({"plan_id": 1, "draft_id": 2}),
        )
        .await
    }

    pub(super) async fn confirm(&self, id: &str) -> (bool, Value) {
        self.call("confirm_apply", json!({"action_id": id})).await
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

/// Stores the Build planning brief: it selects `draft_id` and resolves
/// `differences` with `resolutions`.
pub(super) fn brief(server: &ReadServer, draft_id: i64, differences: Value, resolutions: Value) {
    let brief = json!({
        "version": 1, "build_id": 1, "special_request": "", "requirements": [],
        "evidence": [], "contributions": [], "differences": differences,
        "resolutions": resolutions, "role_filaments": [], "draft_id": draft_id,
        "draft_review_blockers": [], "created_at": "2026-11-07T12:00:00.000Z",
        "updated_at": "2026-11-07T12:00:00.000Z",
    });
    let sql = server.sql();
    sql.execute(
        "DELETE FROM app_settings WHERE tenant_id='default' AND key='build_planning.v1.1'",
        [],
    )
    .unwrap();
    sql.execute(
        "INSERT INTO app_settings (tenant_id,key,value) VALUES ('default','build_planning.v1.1',?1)",
        [brief.to_string()],
    )
    .unwrap();
}

/// A custom resolution, and a chosen side whose excluded printable path
/// names a Source the brief's evidence does not.
fn unresolved_choices() -> (Value, Value) {
    let difference = |id: &str, group: &str| {
        json!({"id": id, "group_id": group, "family": "f", "kind": "changed",
            "source_a": "Alpha", "source_b": "Beta", "path_a": "a/part.stl",
            "path_b": "b/part.STL", "detail": "d"})
    };
    let resolution = |resolution: &str| {
        json!({"resolution": resolution, "rationale": "r", "custom_resolution": null,
            "resolved_at": "2026-11-07T12:00:00.000Z"})
    };
    (
        json!([difference("d1", "g1"), difference("d2", "g2")]),
        json!({"g1": resolution("custom"), "g2": resolution("choose_source_a")}),
    )
}

const UNRESOLVED: &str = "Working Plan cannot apply source choices: g1: custom resolution requires explicit draft review; g2: resolved printable path is missing from the draft: Beta/b/part.STL";

/// A Build whose brief selects draft 2, with a header saved in the Plan tab.
/// `select` selects the draft's Required-unit reconciliation first.
async fn header_draft(select: bool) -> ReadServer {
    let setup = aligned_setup();
    let server = ReadServer::start_limited(8 * 1024 * 1024, &setup).await;
    if select {
        select_units(&server).await;
    }
    brief(&server, 2, json!([]), json!({}));
    server
        .sql()
        .execute(
            "INSERT INTO plan_draft_headers (draft_id,tenant_id,name,order_number,customer,due_date,header_version,updated_at) VALUES (2,'default','Renamed by MCP','PO-9','Acme','2026-12-01',1,'2026-11-07T12:00:00.000Z')",
            [],
        )
        .unwrap();
    server
}

async fn proposed_header() -> ReadServer {
    header_draft(true).await
}

async fn reviewed_request(server: &ReadServer) -> Value {
    let preview = server
        .request(Method::GET, "/api/v2/plans/1/drafts/2/accept-preview")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let mut revision = preview["revision"].clone();
    revision.as_object_mut().unwrap().remove("draft_id");
    revision
}

fn stage_reviewed(mcp: &Mcp, revision: Value) -> reqwest::RequestBuilder {
    mcp.client
        .post(format!("{}/api/v2/plans/1/drafts/2/propose", mcp.origin))
        .header("Origin", &mcp.origin)
        .header("Cookie", FIXTURE_COOKIE)
        .json(&revision)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_draft_staged_with_the_ui_session_can_be_confirmed_over_mcp() {
    let server = proposed_header().await;
    server
        .sql()
        .execute(
            "DELETE FROM app_settings WHERE tenant_id='default' AND key='build_planning.v1.1'",
            [],
        )
        .unwrap();
    let mcp = Mcp::start(&server).await;
    let revision = reviewed_request(&server).await;
    let mut stale = revision.clone();
    stale["expected_header_version"] = json!(0);
    let rejected = stage_reviewed(&mcp, stale).send().await.unwrap();
    assert_eq!(rejected.status(), 409);
    assert_eq!(
        rejected.json::<Value>().await.unwrap()["code"],
        "draft_changed"
    );
    let staged = stage_reviewed(&mcp, revision)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(staged["staged_by"], "UI");
    assert_ne!(build_name(&server), "Renamed by MCP");
    let (_, pending) = mcp.call("list_pending_actions", json!({})).await;
    assert_eq!(pending["actions"][0]["id"], staged["id"]);
    let (failed, confirmed) = mcp.confirm(staged["id"].as_str().unwrap()).await;
    assert!(!failed, "{confirmed}");
    assert_eq!(build_name(&server), "Renamed by MCP");
    assert_eq!(snapshot_headers(&server), 1);
    drop(mcp);
    server.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_draft_staged_before_a_newer_accept_does_not_report_success() {
    let server = proposed_header().await;
    let mcp = Mcp::start(&server).await;
    let stage = async || {
        stage_reviewed(&mcp, reviewed_request(&server).await)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };
    let older = stage().await;
    server
        .sql()
        .execute(
            "UPDATE plan_draft_headers SET name='Newer header', header_version=2 WHERE draft_id=2",
            [],
        )
        .unwrap();
    let newer = stage().await;
    let (failed, confirmed) = mcp.confirm(newer["id"].as_str().unwrap()).await;
    assert!(!failed, "{confirmed}");

    let id = older["id"].as_str().unwrap();
    let refused = mcp
        .client
        .post(format!("{}/api/v2/proposals/{id}/apply", mcp.origin))
        .header("Origin", &mcp.origin)
        .header("Cookie", FIXTURE_COOKIE)
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 409);
    assert_eq!(
        refused.json::<Value>().await.unwrap()["code"],
        "already_applied"
    );
    let (_, pending) = mcp.call("list_pending_actions", json!({})).await;
    assert_eq!(pending["actions"][0]["id"], id);
    assert_eq!(build_name(&server), "Newer header");
    assert_eq!(snapshot_headers(&server), 1);
    drop(mcp);
    server.close().await;
}

fn build_name(server: &ReadServer) -> String {
    server
        .sql()
        .query_row("SELECT name FROM build_profiles WHERE id=1", [], |row| {
            row.get(0)
        })
        .unwrap()
}

/// Exclude API-key usage metadata and proposal records, not the Plan writes
/// these tests are meant to catch.
fn plan_rows(server: &ReadServer) -> Vec<(String, Vec<String>)> {
    logical_database(&server.sql())
        .into_iter()
        .filter(|(table, _)| !matches!(table.as_str(), "app_settings" | "pending_actions"))
        .collect()
}

fn snapshot_headers(server: &ReadServer) -> i64 {
    server
        .sql()
        .query_row("SELECT count(*) FROM plan_snapshot_headers", [], |row| {
            row.get(0)
        })
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_plan_checkoff_refuses_a_proposal_from_the_previous_accepted_revision() {
    let server = proposed_header().await;
    std::fs::create_dir_all(server.directory.join("repos/1/revisions/fixture")).unwrap();
    let mcp = Mcp::start(&server).await;
    let (failed, before) = mcp.call("get_plan_checkoff", json!({"plan_id":1})).await;
    assert!(!failed, "{before}");
    let args = json!({
        "plan_id":1,
        "rows":[{"part_id":before["parts"][0]["part_id"],"printed_count":0}],
        "expected":before["accepted_basis"],
    });
    let (failed, checkoff) = mcp.call("propose_set_plan_progress", args.clone()).await;
    assert!(!failed, "{checkoff}");
    let (failed, accept) = mcp.propose().await;
    assert!(!failed, "{accept}");
    let (failed, receipt) = mcp.confirm(accept["action"]["id"].as_str().unwrap()).await;
    assert!(!failed, "{receipt}");

    let (failed, after) = mcp.call("get_plan_checkoff", json!({"plan_id":1})).await;
    assert!(!failed, "{after}");
    assert_ne!(before["accepted_basis"], after["accepted_basis"]);
    let (failed, refusal) = mcp.call("propose_set_plan_progress", args).await;
    assert!(failed, "{refusal}");
    let (failed, refusal) = mcp
        .confirm(checkoff["action"]["id"].as_str().unwrap())
        .await;
    assert!(failed, "{refusal}");
    assert_eq!(refusal["status"], 409);
    let (failed, unchanged) = mcp.call("get_plan_checkoff", json!({"plan_id":1})).await;
    assert!(!failed, "{unchanged}");
    assert_eq!(unchanged, after);
    drop(mcp);
    server.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_plan_history_reads_the_previous_revision_after_accept() {
    let server = proposed_header().await;
    std::fs::create_dir_all(server.directory.join("repos/1/revisions/fixture")).unwrap();
    let mcp = Mcp::start(&server).await;
    let query = json!({"plan_id":1,"query":"bracket"});
    let explicit = json!({"plan_id":1,"query":"bracket","revision_id":1});
    let (failed, before) = mcp.call("search_plan_parts", explicit.clone()).await;
    assert!(!failed, "{before}");
    assert_eq!(before["basis"]["revision_id"], 1);
    let (failed, proposal) = mcp.propose().await;
    assert!(!failed, "{proposal}");
    let (failed, receipt) = mcp
        .confirm(proposal["action"]["id"].as_str().unwrap())
        .await;
    assert!(!failed, "{receipt}");

    let (failed, head) = mcp.call("get_plan_snapshot", json!({"plan_id":1})).await;
    assert!(!failed, "{head}");
    assert_eq!(head["basis"]["revision_id"], 2);
    assert_eq!(head["revisions"].as_array().unwrap().len(), 2);
    assert!(head["draft"].is_null());
    let (failed, past) = mcp.call("search_plan_parts", explicit).await;
    assert!(!failed, "{past}");
    assert_eq!(past["basis"]["kind"], "historical");
    assert_eq!(past["basis"]["revision_id"], 1);
    assert_eq!(past["parts"], before["parts"]);
    let (failed, after) = mcp.call("search_plan_parts", query).await;
    assert!(!failed, "{after}");
    assert_eq!(after["basis"]["revision_id"], 2);
    assert_eq!(
        after["parts"][0]["part_key"],
        before["parts"][0]["part_key"]
    );
    assert_ne!(
        after["parts"][0]["revision_part_id"],
        before["parts"][0]["revision_part_id"]
    );
    assert_eq!(
        after["parts"][0]["required_unit_tokens"],
        before["parts"][0]["required_unit_tokens"]
    );
    drop(mcp);
    server.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gre_1236_mcp_accepts_the_previewed_revision_and_copies_the_header_once() {
    let server = proposed_header().await;
    let mcp = Mcp::start(&server).await;
    let accepted = build_name(&server);
    let (failed, proposed) = mcp.propose().await;
    assert!(!failed, "{proposed}");
    assert_eq!(proposed["status"], "proposed");
    let action = &proposed["action"];
    assert_eq!(action["params"]["revision"]["expected_header_version"], 1);
    assert!(action["params"]["revision"].get("draft_id").is_none());
    assert_eq!(proposed["preview"]["kind"], "changed");
    assert_eq!(
        proposed["preview"]["changes"]["header"][0],
        json!({"field":"name","old":accepted,"new":"Renamed by MCP"})
    );
    assert_eq!(build_name(&server), accepted, "a proposal writes nothing");

    let id = action["id"].as_str().unwrap();
    let (failed, confirmed) = mcp.confirm(id).await;
    assert!(!failed, "{confirmed}");
    assert_eq!(confirmed["ok"], true);
    let result = &confirmed["result"];
    assert_eq!(result["apply_result"]["kind"], "applied");
    assert_eq!(result["apply_result"]["receipt"]["revisionId"], 2);
    assert_eq!(result["apply_result"]["receipt"]["draftId"], 2);
    assert_eq!(
        result["planning_phase"],
        json!({"kind": "applied", "draft_id": 2, "revision_id": 2})
    );
    assert!(result["build_workflow"].is_object(), "{result}");
    assert_eq!(build_name(&server), "Renamed by MCP");
    assert_eq!(snapshot_headers(&server), 1);

    let (_, pending) = mcp.call("list_pending_actions", json!({})).await;
    assert_eq!(pending, json!({"actions": []}));
    let (failed, again) = mcp.confirm(id).await;
    assert!(failed, "{again}");
    assert_eq!(snapshot_headers(&server), 1);
    drop(mcp);
    server.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gre_1236_mcp_refuses_a_stale_proposal_and_keeps_it_pending() {
    let server = proposed_header().await;
    let mcp = Mcp::start(&server).await;
    let (_, proposed) = mcp.propose().await;
    let id = proposed["action"]["id"].as_str().unwrap().to_owned();
    server
        .sql()
        .execute(
            "UPDATE plan_draft_headers SET name='Saved after the proposal',header_version=2 WHERE draft_id=2",
            [],
        )
        .unwrap();
    let before = plan_rows(&server);
    let (failed, refused) = mcp.confirm(&id).await;
    assert!(failed, "{refused}");
    assert_eq!(refused["ok"], false);
    assert_eq!(refused["result"]["apply_result"]["kind"], "draft_changed");
    assert_eq!(plan_rows(&server), before);
    let (_, pending) = mcp.call("list_pending_actions", json!({})).await;
    assert_eq!(pending["actions"][0]["id"], id);
    drop(mcp);
    server.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gre_1236_mcp_proposes_nothing_when_accept_would_refuse() {
    let server = ReadServer::start(Some("true"), "default").await;
    let mcp = Mcp::start(&server).await;
    let (failed, no_brief) = mcp
        .call(
            "propose_apply_plan_draft",
            json!({"plan_id": 1, "draft_id": 99}),
        )
        .await;
    assert!(failed);
    assert_eq!(no_brief, json!({"error": "Build planning brief not found"}));
    brief(&server, 2, json!([]), json!({}));
    let (failed, missing) = mcp
        .call(
            "propose_apply_plan_draft",
            json!({"plan_id": 1, "draft_id": 99}),
        )
        .await;
    assert!(failed);
    assert_eq!(missing, json!({"error": "Selected Working Plan not found"}));
    let (failed, invalid) = mcp
        .call("propose_apply_plan_draft", json!({"plan_id": 1}))
        .await;
    assert!(failed);
    // GRE-476: the input schema refuses a missing draft_id before the handler.
    assert_eq!(invalid["code"], "invalid_proposal_arguments");
    assert_eq!(invalid["field_errors"][0]["path"], "draft_id");
    let (_, pending) = mcp.call("list_pending_actions", json!({})).await;
    assert_eq!(pending, json!({"actions": []}));
    drop(mcp);
    server.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gre_1236_mcp_proposes_nothing_while_production_would_refuse_accept() {
    let server = ReadServer::start_limited(8 * 1024 * 1024, &preview_setup()).await;
    changed_draft(&server).await;
    brief(&server, 2, json!([]), json!({}));
    let mcp = Mcp::start(&server).await;
    let before = plan_rows(&server);
    let (failed, refused) = mcp.propose().await;
    assert!(failed, "{refused}");
    assert_eq!(refused["error"], "Working Plan cannot be accepted");
    assert_eq!(
        refused["preview"]["changes"]["production"]["checkoff_link_count"],
        1
    );
    let (_, pending) = mcp.call("list_pending_actions", json!({})).await;
    assert_eq!(pending, json!({"actions": []}));
    assert_eq!(plan_rows(&server), before);
    drop(mcp);
    server.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gre_1236_mcp_refuses_a_draft_the_brief_does_not_select_or_unresolved_choices() {
    let server = proposed_header().await;
    let mcp = Mcp::start(&server).await;
    let before = plan_rows(&server);
    brief(&server, 3, json!([]), json!({}));
    let (failed, other) = mcp.propose().await;
    assert!(failed);
    assert_eq!(other, json!({"error": "Selected Working Plan not found"}));
    // Hydration drops the selection once the pinned Source revisions moved.
    brief(&server, 2, json!([]), json!({}));
    server
        .sql()
        .execute(
            "UPDATE app_settings SET value=json_set(value,'$.draft_source_revisions',json('{\"1\":\"moved\"}')) WHERE key='build_planning.v1.1'",
            [],
        )
        .unwrap();
    let (failed, moved) = mcp.propose().await;
    assert!(failed);
    assert_eq!(moved, json!({"error": "Selected Working Plan not found"}));
    let (differences, resolutions) = unresolved_choices();
    brief(&server, 2, differences.clone(), resolutions.clone());
    let (failed, unresolved) = mcp.propose().await;
    assert!(failed);
    assert_eq!(unresolved, json!({"error": UNRESOLVED}));
    let (_, pending) = mcp.call("list_pending_actions", json!({})).await;
    assert_eq!(pending, json!({"actions": []}));

    brief(&server, 2, json!([]), json!({}));
    let (failed, proposed) = mcp.propose().await;
    assert!(!failed, "{proposed}");
    let id = proposed["action"]["id"].as_str().unwrap().to_owned();
    brief(&server, 2, differences, resolutions);
    let (failed, refused) = mcp.confirm(&id).await;
    assert!(failed, "{refused}");
    assert_eq!(refused, json!({"ok": false, "detail": UNRESOLVED}));
    brief(&server, 3, json!([]), json!({}));
    let (failed, refused) = mcp.confirm(&id).await;
    assert!(failed, "{refused}");
    assert_eq!(
        refused,
        json!({"ok": false, "detail": "Selected Working Plan not found"})
    );
    let (_, pending) = mcp.call("list_pending_actions", json!({})).await;
    assert_eq!(pending["actions"][0]["id"], id);
    assert_eq!(plan_rows(&server), before);
    drop(mcp);
    server.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gre_1236_mcp_confirm_selects_the_automatic_reconciliation_propose_writes_nothing() {
    let server = header_draft(false).await;
    let mcp = Mcp::start(&server).await;
    let before = plan_rows(&server);
    let (failed, proposed) = mcp.propose().await;
    assert!(!failed, "{proposed}");
    assert_eq!(proposed["action"]["params"]["revision"], Value::Null);
    assert_eq!(proposed["reconciliation"]["reason"], "missing");
    assert_eq!(plan_rows(&server), before, "a proposal writes nothing");
    let id = proposed["action"]["id"].as_str().unwrap();
    let (failed, confirmed) = mcp.confirm(id).await;
    assert!(!failed, "{confirmed}");
    assert_eq!(confirmed["result"]["apply_result"]["kind"], "applied");
    assert_eq!(build_name(&server), "Renamed by MCP");
    drop(mcp);
    server.close().await;
}

/// GRE-1039: a key admits the call, but a write tool still only proposes.
/// Staging leaves the Plan alone. Another authenticated session can confirm
/// the proposal, but a second confirm cannot publish another revision.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ticket_t_16_mcp_an_authenticated_write_tool_writes_nothing_until_confirm_apply() {
    let server = proposed_header().await;
    let mcp = Mcp::start(&server).await;
    let other = mcp.another_session().await;
    assert_eq!(other.origin, mcp.origin);
    assert_eq!(other.headers[0], mcp.headers[0], "same key");
    assert_ne!(other.headers[1], mcp.headers[1], "another session id");
    let before = plan_rows(&server);
    let (failed, proposed) = mcp.propose().await;
    assert!(!failed, "{proposed}");
    assert_eq!(plan_rows(&server), before, "a proposal writes nothing");
    let id = proposed["action"]["id"].as_str().unwrap().to_owned();

    let (_, pending) = other.call("list_pending_actions", json!({})).await;
    assert_eq!(pending["actions"][0]["id"], id);
    let (failed, confirmed) = other.confirm(&id).await;
    assert!(!failed, "{confirmed}");
    let (failed, repeated) = mcp.confirm(&id).await;
    assert!(failed, "{repeated}");
    assert_eq!(repeated["code"], "already_applied");
    assert_eq!(build_name(&server), "Renamed by MCP");
    assert_eq!(snapshot_headers(&server), 1);
    drop((other, mcp));
    server.close().await;
}

/// GRE-1039: rmcp runs each call on its own task and only signals a
/// cancellation, so a `confirm_apply` that the client cancels while it runs,
/// and whose reply it stops reading, still finishes: Accept applies once and
/// the session serves the next call. A concurrent confirm sees the claim.
/// The gate holds before Accept and is released only after rmcp has
/// processed the cancel and fired the request's cancellation token.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ticket_t_16_mcp_a_cancelled_confirm_still_applies_once() {
    let server = proposed_header().await;
    let gate = ConfirmGate::closed();
    let mcp = Mcp::configured(&server, |config| config.with_confirm_gate(gate.clone())).await;
    let (_, proposed) = mcp.propose().await;
    let id = proposed["action"]["id"].as_str().unwrap().to_owned();
    let confirm = json!({"jsonrpc":"2.0","id":7,"method":"tools/call",
        "params":{"name":"confirm_apply","arguments":{"action_id":id}}});
    let reply = mcp.send(&confirm).await;
    assert_eq!(reply.status(), 200);
    tokio::time::timeout(Duration::from_secs(10), gate.entered.notified())
        .await
        .expect("the confirm reaches Accept");
    let other = mcp.another_session().await;
    let (failed, in_flight) = other.confirm(&id).await;
    assert!(failed, "{in_flight}");
    assert_eq!(in_flight["code"], "applying");
    let cancel = json!({"jsonrpc":"2.0","method":"notifications/cancelled",
        "params":{"requestId":7,"reason":"client cancelled"}});
    assert_eq!(mcp.send(&cancel).await.status(), 202);
    tokio::time::timeout(Duration::from_secs(10), gate.cancelled.notified())
        .await
        .expect("rmcp cancels the confirm's request token");
    drop(reply);
    assert_ne!(build_name(&server), "Renamed by MCP", "held before Accept");
    gate.release.add_permits(1);

    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let (failed, pending) = other.call("list_pending_actions", json!({})).await;
        assert!(!failed, "{pending}");
        if pending == json!({"actions": []}) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the cancelled confirm did not finish"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(build_name(&server), "Renamed by MCP");
    let (failed, again) = mcp.confirm(&id).await;
    assert!(failed, "{again}");
    assert_eq!(again["code"], "already_applied");
    assert_eq!(snapshot_headers(&server), 1);
    drop((other, mcp));
    server.close().await;
}
