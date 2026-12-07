use super::reads::{call, session};
use super::*;
use pp_testkit::mcp_planning::SEED;
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_planning_confirmation_preserves_failed_proposals_and_account_isolation() {
    let (server, headers) = keyed(SEED).await;
    let (text, error) = call(
        &server,
        &headers,
        "propose_update_build_brief",
        json!({"plan_id":1,"requirements":[{"key":"x","value":"y","status":"invalid"}]}),
    )
    .await;
    assert!(!error);
    let proposal: Value = serde_json::from_str(&text).unwrap();
    let id = proposal["action"]["id"].as_str().unwrap();
    let (text, error) = call(&server, &headers, "confirm_apply", json!({"action_id":id})).await;
    assert!(error);
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap(),
        json!({"ok":false,"detail":"Invalid requirement"})
    );
    let (pending, _) = call(&server, &headers, "list_pending_actions", json!({})).await;
    assert_eq!(
        serde_json::from_str::<Value>(&pending).unwrap()["actions"][0]["id"],
        id
    );
    for build in [2, 999999] {
        for (tool, message) in [
            ("add_addon", "plan_id and source_name required"),
            (
                "propose_update_build_brief",
                "Build planning brief not found",
            ),
        ] {
            assert_eq!(
                call(
                    &server,
                    &headers,
                    tool,
                    json!({"plan_id":build,"source_name":"Secret"})
                )
                .await,
                (json!({"error":message}).to_string(), true)
            );
        }
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_addon_refuses_an_isolated_source_outside_its_workspace() {
    let outside = tempfile::tempdir().unwrap();
    let seed = SEED.replace("<data-dir>/repos/2", outside.path().to_str().unwrap());
    let (server, headers) = keyed(&seed).await;
    let expected = json!({"error":"Source \"Addon\" exists but is not synced. Ask the user to sync it before adding as an addon.","synced":false});
    assert_eq!(
        call(
            &server,
            &headers,
            "add_addon",
            json!({"plan_id":1,"source_name":"Addon"})
        )
        .await,
        (expected.to_string(), true)
    );
}

async fn keyed(seed: &str) -> (McpServer, Vec<(String, String)>) {
    let instance = McpServer::seeded(seed).await;
    std::fs::create_dir_all(instance._directory.join("repos/2")).unwrap();
    let credential = format!("Bearer {}", instance.create_key().await.1);
    let headers = session(&instance, &credential).await;
    (instance, headers)
}

async fn propose(
    server: &McpServer,
    headers: &[(String, String)],
    tool: &str,
    args: Value,
) -> String {
    let before =
        pp_testkit::mcp_planning::state(&server._directory.join("print-partner.db")).unwrap();
    let (text, error) = call(server, headers, tool, args).await;
    assert!(!error, "{text}");
    assert_eq!(
        before,
        pp_testkit::mcp_planning::state(&server._directory.join("print-partner.db")).unwrap()
    );
    serde_json::from_str::<Value>(&text).unwrap()["action"]["id"]
        .as_str()
        .unwrap()
        .to_owned()
}
async fn assert_refused(server: &McpServer, headers: &[(String, String)], id: &str, detail: &str) {
    let database = server._directory.join("print-partner.db");
    let before = pp_testkit::mcp_planning::state(&database).unwrap();
    let (text, error) = call(server, headers, "confirm_apply", json!({"action_id":id})).await;
    assert!(error, "{text}");
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap(),
        json!({"ok":false,"detail":detail})
    );
    assert_eq!(before, pp_testkit::mcp_planning::state(&database).unwrap());
    let (pending, _) = call(server, headers, "list_pending_actions", json!({})).await;
    assert!(
        serde_json::from_str::<Value>(&pending).unwrap()["actions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["id"] == id)
    );
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_planning_addon_revalidates_build_and_source_at_confirmation() {
    let outside = tempfile::tempdir().unwrap();
    for (sql, detail) in [
        (
            "UPDATE projects SET last_synced_at=NULL WHERE id=2".to_owned(),
            "Source is not synced: Addon",
        ),
        (
            "DELETE FROM projects WHERE id=2".to_owned(),
            "Source not found: Addon",
        ),
        (
            format!(
                "UPDATE projects SET local_path='{}' WHERE id=2",
                outside.path().to_str().unwrap().replace('\'', "''")
            ),
            "Source is not synced: Addon",
        ),
        (
            "DELETE FROM build_profiles WHERE id=1".to_owned(),
            "Plan not found",
        ),
    ] {
        let (server, headers) = keyed(SEED).await;
        let database = server._directory.join("print-partner.db");
        pp_testkit::mcp_planning::save(
            &database,
            "kit_manifest_1",
            &json!({"exclude":["keep.stl"]}),
        )
        .unwrap();
        let id = propose(
            &server,
            &headers,
            "add_addon",
            json!({"plan_id":1,"source_name":"Addon","suggested_excludes":["new.stl"]}),
        )
        .await;
        pp_testkit::mcp_planning::edit(&database, &sql).unwrap();
        assert_refused(&server, &headers, &id, detail).await;
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_planning_brief_confirmation_validates_current_evidence_and_enums() {
    for case in ["valid", "removed", "slot", "enum", "finding"] {
        let (server, headers) = keyed(SEED).await;
        let database = server._directory.join("print-partner.db");
        let mut brief =
            pp_testkit::mcp_planning::setting(&database, "build_planning.v1.1").unwrap();
        brief["draft_id"] = json!(42);
        brief["evidence"] = json!([{"id":"e1","url":"https://example.test/source","normalized_url":"https://example.test/source","kind":"mod"}]);
        pp_testkit::mcp_planning::save(&database, "build_planning.v1.1", &brief).unwrap();
        let mut args = json!({"plan_id":1,"contributions":[{"id":"c1","evidence_id":"e1","slot":"toolhead","responsibility":"printable_parts","confidence":"high","evidence_text":"Confirmed source","path_scopes":["parts/"]}],"compatibility_findings":[{"id":"f1","subject":"Toolhead","detail":"Confirmed fit","status":"satisfied","evidence_ids":["e1"]}]});
        if case == "slot" {
            args["contributions"][0]["slot"] = json!("bad-slot");
        }
        if case == "enum" {
            args["contributions"][0]["responsibility"] = json!("unknown");
        }
        if case == "finding" {
            args["compatibility_findings"][0]["status"] = json!("unknown");
        }
        let id = propose(&server, &headers, "propose_update_build_brief", args).await;
        if case == "removed" {
            brief["evidence"] = json!([]);
            pp_testkit::mcp_planning::save(&database, "build_planning.v1.1", &brief).unwrap();
        }
        if case != "valid" {
            let detail = match case {
                "removed" | "slot" => "Source contribution identity, evidence, or slot is invalid",
                "enum" => "Source contribution responsibility is invalid",
                "finding" => "Invalid compatibility finding",
                _ => unreachable!(),
            };
            assert_refused(&server, &headers, &id, detail).await;
            continue;
        }
        let (text, error) = call(&server, &headers, "confirm_apply", json!({"action_id":id})).await;
        assert!(!error, "{text}");
        let saved = pp_testkit::mcp_planning::setting(&database, "build_planning.v1.1").unwrap();
        assert!(saved.get("draft_id").is_none());
        assert_eq!(saved["contributions"][0]["evidence_id"], "e1");
        assert_eq!(saved["compatibility_findings"][0]["status"], "satisfied");
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_planning_addon_uses_the_data_directory_catalog_slot() {
    let (server, headers) = keyed(SEED).await;
    let path = server._directory.join("kit-catalog.yaml");
    std::fs::write(&path, json!({"addon_categories":{"toolhead":{"rule":"pick_one","replaces_slot":"custom_head","sources":[{"name":"Addon"},{"name":"Base"}]}}}).to_string()).unwrap();
    for present in [true, false] {
        if !present {
            std::fs::remove_file(&path).unwrap();
        }
        let (text, error) = call(
            &server,
            &headers,
            "add_addon",
            json!({"plan_id":1,"source_name":"Addon"}),
        )
        .await;
        assert!(!error, "{text}");
        assert_eq!(
            serde_json::from_str::<Value>(&text).unwrap()["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|w| w["slot"] == "custom_head"),
            present
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_planning_confirmation_never_substitutes_a_similar_source() {
    for change in [
        "DELETE FROM projects WHERE id=2",
        "UPDATE projects SET name='Renamed' WHERE id=2",
    ] {
        let (server, headers) = keyed(SEED).await;
        let database = server._directory.join("print-partner.db");
        let peer = server._directory.join("repos/4");
        std::fs::create_dir_all(&peer).unwrap();
        pp_testkit::mcp_planning::edit(&database, &format!(
            "INSERT INTO projects(id,tenant_id,name,url,source_type,branch,local_path,last_synced_at) SELECT 4,tenant_id,'Addon Lite',url,source_type,branch,'{}',last_synced_at FROM projects WHERE id=2",
            peer.to_str().unwrap().replace('\'', "''")
        )).unwrap();
        let id = propose(
            &server,
            &headers,
            "add_addon",
            json!({"plan_id":1,"source_name":"Addon"}),
        )
        .await;
        pp_testkit::mcp_planning::edit(&database, change).unwrap();
        assert_refused(&server, &headers, &id, "Source not found: Addon").await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_planning_typed_writer_failures_preserve_error_codes_and_state() {
    let dir = crate::scratch::Scratch::new("pp-mcp-planning-err-");
    let database = dir.join("print-partner.db");
    std::fs::write(
        &database,
        include_bytes!("../../../../pp-storage/tests/fixtures/required-units/unchanged.db"),
    )
    .unwrap();
    let seed = SEED.replace("<data-dir>", &dir.to_string_lossy().replace('\'', "''"));
    rusqlite::Connection::open(&database)
        .unwrap()
        .execute_batch(&seed)
        .unwrap();
    let (owner, _) = pp_storage::WriterOwner::open(&dir, pp_storage::Limits::default()).unwrap();
    let before = pp_testkit::mcp_planning::state(&database).unwrap();
    let pol = policy();
    let bad_cred = PresentedCredential::ApiKey {
        tenant: "default".into(),
        secret: "wrong-key".into(),
    };
    let domain = crate::mcp::checkoff::CheckoffDomain {
        progress: owner.checkoff_progress().unwrap(),
        sources: owner.source_files(pol).unwrap(),
        accepted: owner.accepted_reads_with_policy(pol).unwrap(),
        builds: owner.build_graph_with_policy(pol).unwrap(),
        drafts: owner
            .working_drafts_with_observations(
                pol,
                Arc::new(owner.source_reads().unwrap()),
                Default::default(),
            )
            .unwrap(),
        farm: crate::mcp::McpFarm {
            reads: owner.farm_reads(pol).unwrap(),
            observations: Arc::new(crate::farm::Unwatched),
            modules: owner.client(),
            activity: owner.print_activity(pol).unwrap(),
            inventory: None,
        },
        wait: Duration::from_secs(2),
        caller: Some(bad_cred),
    };
    let args: serde_json::Map<String, Value> =
        serde_json::from_value(json!({"plan_id": 1, "source_name": "Addon"})).unwrap();
    let action = pp_services::mcp_domain::ProposedAction::new(
        "add_addon",
        1,
        "Add addon Addon".into(),
        "Add",
        serde_json::from_value(json!({"source_name": "Addon"})).unwrap(),
    );
    tokio::task::spawn_blocking(move || {
        let propose_err = domain.planning_propose("add_addon", &args).unwrap_err();
        assert_eq!(propose_err, "Build planning is unavailable");
        let auth_apply = domain.planning_apply(&action).unwrap();
        assert_eq!(auth_apply["ok"], false);
        assert_eq!(auth_apply["code"], "unauthorized");
        assert!(auth_apply.get("outcome_unknown").is_none());

        owner.shutdown().unwrap();
        let stopped_propose = domain.planning_propose("add_addon", &args).unwrap_err();
        assert_eq!(stopped_propose, "Build planning is unavailable");
        let stopped_apply = domain.planning_apply(&action).unwrap();
        assert_eq!(stopped_apply["ok"], false);
        assert_eq!(stopped_apply["code"], "unavailable");
        assert!(stopped_apply.get("outcome_unknown").is_none());
    })
    .await
    .unwrap();
    assert_eq!(before, pp_testkit::mcp_planning::state(&database).unwrap());
}
