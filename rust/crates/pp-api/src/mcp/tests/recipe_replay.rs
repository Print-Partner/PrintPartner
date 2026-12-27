//! HTTP integration tests for `update_kit_selections`, `propose_exclude_replaced_parts`,
//! and `apply_build_recipe` (`GRE-2086`, `GRE-477` slice B2).

use super::create_build::{confirm, database, execute, json_call};
use super::reads::session;
use super::*;

const TOOLS: [&str; 3] = [
    "update_kit_selections",
    "propose_exclude_replaced_parts",
    "apply_build_recipe",
];

fn db_state(server: &McpServer) -> Vec<Vec<Vec<String>>> {
    pp_testkit::mcp_planning::state(&server._directory.join("print-partner.db")).unwrap()
}

async fn propose_ok(
    s: &McpServer,
    h: &[(String, String)],
    tool: &str,
    args: Value,
) -> (Value, String) {
    let (v, err) = json_call(s, h, tool, args).await;
    assert!(!err, "{tool}: {v}");
    let id = v["action"]["id"].as_str().unwrap().to_owned();
    (v, id)
}

fn seed_dismissed(server: &McpServer, plan: i64, action_type: &str, params: Value) {
    execute(
        server,
        &format!(
            "INSERT INTO plan_decisions(tenant_id,profile_id,created_at,actor,kind,action_type,params_json,label,summary) \
             VALUES ('default',{plan},'2026-11-11T10:00:00.000Z','user','dismissed_action','{action_type}','{p}','Dismissed','');",
            p = params.to_string().replace('\'', "''"),
        ),
    );
}

async fn setup_server() -> (McpServer, Vec<(String, String)>) {
    let server = McpServer::seeded("").await;
    let dd = server._directory.to_str().unwrap().to_owned();
    for id in [101, 102, 104, 105] {
        let dir = server._directory.join(format!("repos/{id}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("frame.stl"), b"solid f\nendsolid f\n").unwrap();
    }
    std::fs::write(
        server._directory.join("repos/101/print-partner.manifest.yaml"),
        "format: print-partner-manifest-v2\nversion: 2\nproject: PresetBase\noption_groups:\n  keep:\n    label: Keep\n    rule: pick_one\n    variants:\n      - id: yes\n        parts: [keep.stl]\n  toolhead:\n    label: Toolhead\n    rule: pick_one\n    variants:\n      - id: cw2\n        parts: [cw2.stl]\n      - id: stealthburner\n        parts: [sb.stl]\n  extras:\n    label: Extras\n    rule: pick_any\n    max: 1\n    variants:\n      - id: skirts\n        parts: [skirts.stl]\n      - id: panels\n        parts: [panels.stl]\n",
    )
    .unwrap();

    let (ts, sha) = (
        "2026-11-10T10:00:00.000Z",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    );
    execute(
        &server,
        &format!(
            "INSERT INTO projects(id,tenant_id,name,url,source_kind,source_type,branch,tag,local_path,last_synced_at,last_commit_sha) VALUES
               (101,'default','PresetBase','https://github.com/example/base','github','git','main','v1.2','{dd}/repos/101','{ts}','{sha}'),
               (102,'default','Addon-Mod','local://102','local','local','main',NULL,'{dd}/repos/102','{ts}','{sha}'),
               (103,'default','Unsynced-Addon','https://github.com/example/ua','github','git','main',NULL,NULL,NULL,NULL),
               (104,'default','AltBase','https://github.com/example/alt','github','git','main',NULL,'{dd}/repos/104','{ts}','{sha}'),
               (105,'foreign','Foreign-Src','local://105','local','local','main',NULL,'{dd}/repos/105','{ts}','{sha}');
             INSERT INTO build_profiles(tenant_id,id,name) VALUES
               ('default',3,'Source Recipe'),
               ('default',4,'Target Plan'),
               ('default',5,'Empty Target');
             INSERT INTO profile_layers(id,tenant_id,profile_id,layer_order,layer_type,project_id) VALUES
               (30,'default',3,0,'base',101),
               (31,'default',3,1,'addon',102),
               (32,'default',1,0,'base',101),
               (200,'foreign',2,0,'base',105);
             INSERT INTO app_settings(tenant_id,key,value) VALUES
               ('default','kit_manifest_1','{{\"selections\":{{\"toolhead\":\"cw2\",\"keep\":\"yes\"}},\"exclude\":[\"existing.stl\"]}}'),
               ('default','kit_manifest_3','{{\"selections\":{{\"toolhead\":\"stealthburner\"}}}}');",
        ),
    );
    let headers = session(&server, &format!("Bearer {}", server.create_key().await.1)).await;
    (server, headers)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recipe_replay_tools_listed_and_require_auth() {
    let (server, headers) = setup_server().await;
    let listed = server.tool_names(&super::reads::pairs(&headers)).await;
    for tool in TOOLS {
        assert!(listed.iter().any(|n| n == tool), "missing {tool}");
        assert_eq!(
            server.unkeyed_call_status(&headers, tool, json!({})).await,
            401
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn update_kit_selections_validates_groups_dismissal_and_merges() {
    let (server, headers) = setup_server().await;
    let before = db_state(&server);

    for (args, expected) in [
        (
            json!({"plan_id":1,"selections":null}),
            "plan_id and selections required",
        ),
        (
            json!({"plan_id":1,"selections":{" ":"x"}}),
            "group ids must not be empty",
        ),
        (
            json!({"plan_id":1,"selections":{"extras":["skirts","skirts"]}}),
            "duplicate variant ids",
        ),
        (
            json!({"plan_id":1,"selections":{"toolhead":[]}}),
            "at least one variant id",
        ),
        (
            json!({"plan_id":1,"selections":{"extras":["skirts","panels"]}}),
            "no more than 1 variant id",
        ),
    ] {
        let (res, err) = json_call(&server, &headers, "update_kit_selections", args).await;
        assert!(err, "{res}");
        assert!(res["error"].as_str().unwrap().contains(expected), "{res}");
    }
    assert_eq!(db_state(&server), before);

    seed_dismissed(
        &server,
        1,
        "update_kit_selections",
        json!({"selections":{"toolhead":"stealthburner"}}),
    );
    let (blk, err) = json_call(
        &server,
        &headers,
        "update_kit_selections",
        json!({"plan_id":1,"selections":{"toolhead":"stealthburner"}}),
    )
    .await;
    assert!(err && blk["error"] == "user_dismissed", "{blk}");

    let before_propose = db_state(&server);
    let (prop, id) = propose_ok(
        &server,
        &headers,
        "update_kit_selections",
        json!({"plan_id":1,"selections":{"extras":["skirts"]}}),
    )
    .await;
    assert_eq!(prop["status"], "proposed");
    assert_eq!(db_state(&server), before_propose);

    let (ok, err) = confirm(&server, &headers, &id).await;
    assert!(!err && ok["ok"] == true, "{ok}");
    assert_eq!(ok["result"]["selections"]["keep"], "yes");
    assert_eq!(ok["result"]["selections"]["toolhead"], "cw2");
    assert_eq!(ok["result"]["selections"]["extras"], json!(["skirts"]));

    let count: i64 = database(&server).query_row("SELECT count(*) FROM plan_decisions WHERE tenant_id='default' AND profile_id=1 AND kind='applied_action' AND action_type='update_kit_selections'", [], |r| r.get(0)).unwrap();
    assert_eq!(count, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn propose_exclude_replaced_parts_validates_dismissal_and_merges() {
    let (server, headers) = setup_server().await;
    let before = db_state(&server);

    let (bad, err) = json_call(
        &server,
        &headers,
        "propose_exclude_replaced_parts",
        json!({"plan_id":1,"excludes":["  "]}),
    )
    .await;
    assert!(err && bad["error"] == "excludes required", "{bad}");

    let (_, id) = propose_ok(&server, &headers, "propose_exclude_replaced_parts", json!({"plan_id":1,"excludes":[" existing.stl ","probe/a.stl","probe/a.stl"],"rationale":"Custom reason"})).await;
    assert_eq!(db_state(&server), before);

    let (ok, err) = confirm(&server, &headers, &id).await;
    assert!(!err && ok["ok"] == true, "{ok}");
    assert_eq!(
        ok["result"]["exclude"],
        json!(["existing.stl", "probe/a.stl"])
    );

    let decisions: i64 = database(&server).query_row("SELECT count(*) FROM plan_decisions WHERE tenant_id='default' AND profile_id=1 AND kind='applied_action' AND action_type='propose_exclude_replaced_parts'", [], |r| r.get(0)).unwrap();
    assert_eq!(decisions, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn apply_build_recipe_replays_handles_recompute_and_partial_failure() {
    let (server, headers) = setup_server().await;
    let before = db_state(&server);

    let (empty, err) = json_call(
        &server,
        &headers,
        "apply_build_recipe",
        json!({"plan_id":4,"source_plan_id":5}),
    )
    .await;
    assert!(
        err && empty["error"]
            .as_str()
            .unwrap()
            .contains("no replayable steps"),
        "{empty}"
    );
    let (miss, err) = json_call(
        &server,
        &headers,
        "apply_build_recipe",
        json!({"plan_id":4,"source_plan_id":999}),
    )
    .await;
    assert!(
        err && miss["error"] == "Source plan not found: 999",
        "{miss}"
    );
    assert_eq!(db_state(&server), before);

    let (prop, id) = propose_ok(
        &server,
        &headers,
        "apply_build_recipe",
        json!({"plan_id":4,"source_plan_id":3}),
    )
    .await;
    let steps = prop["action"]["params"]["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 3);
    assert_eq!(steps[0]["type"], "set_base");
    assert_eq!(steps[1]["type"], "add_addon");
    assert_eq!(steps[2]["type"], "update_kit_selections");
    assert_eq!(db_state(&server), before);

    let (ok, err) = confirm(&server, &headers, &id).await;
    assert!(!err && ok["ok"] == true, "{ok}");
    assert_eq!(ok["result"]["steps"].as_array().unwrap().len(), 3);
    assert_eq!(ok["result"]["needs_sync"], true);
    assert_eq!(ok["result"]["source_name"], "PresetBase");

    // Refuses start_recompute step cleanly without running anything.
    execute(
        &server,
        "INSERT INTO pending_actions(tenant_id,id,action_type,plan_id,label,summary,params_json,depends_on_json,staged_by,state,created_at,expires_at) \
         VALUES ('default','recomp-1','apply_build_recipe',5,'Replay','Replay','{\"steps\":[{\"type\":\"start_recompute\",\"params\":{}}]}','[]','test','pending','2026-11-30T00:00:00Z','9999-12-31T23:59:59Z');",
    );
    let (r_err, err) = confirm(&server, &headers, "recomp-1").await;
    assert!(
        err && r_err["ok"] == false
            && r_err["detail"]
                .as_str()
                .unwrap()
                .contains("rebuild the plan"),
        "{r_err}"
    );

    // Mid-recipe failure halts and reports completed_steps.
    execute(
        &server,
        "INSERT INTO pending_actions(tenant_id,id,action_type,plan_id,label,summary,params_json,depends_on_json,staged_by,state,created_at,expires_at) \
         VALUES ('default','fail-mid-1','apply_build_recipe',5,'Replay','Replay','{\"steps\":[{\"type\":\"set_base\",\"params\":{\"source_name\":\"PresetBase\"}},{\"type\":\"add_addon\",\"params\":{\"source_name\":\"Unsynced-Addon\"}}]}','[]','test','pending','2026-11-30T00:00:00Z','9999-12-31T23:59:59Z');",
    );
    let (mid, err) = confirm(&server, &headers, "fail-mid-1").await;
    assert!(
        err && mid["ok"] == false && mid["outcome_unknown"] == true,
        "{mid}"
    );
    assert_eq!(
        mid["result"]["completed_steps"].as_array().unwrap().len(),
        1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn browser_applies_recipe_with_base_change() {
    let (server, headers) = setup_server().await;
    let before = db_state(&server);
    let (_, id) = propose_ok(
        &server,
        &headers,
        "apply_build_recipe",
        json!({"plan_id":4, "source_plan_id":3}),
    )
    .await;
    let (status, body) =
        super::session_keys::ui(&server, axum::http::Method::POST, &format!("/{id}/apply")).await;
    assert_eq!((status, body), (200, json!("applied")));
    assert_ne!(db_state(&server), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recipe_replay_enforces_tenant_isolation_on_propose_and_confirm() {
    let (server, headers) = setup_server().await;
    let before = db_state(&server);

    for (tool, args) in [
        (
            "update_kit_selections",
            json!({"plan_id":2,"selections":{"toolhead":"cw2"}}),
        ),
        (
            "propose_exclude_replaced_parts",
            json!({"plan_id":2,"excludes":["a.stl"]}),
        ),
        (
            "apply_build_recipe",
            json!({"plan_id":2,"source_plan_id":3}),
        ),
        (
            "apply_build_recipe",
            json!({"plan_id":4,"source_plan_id":2}),
        ),
    ] {
        let (out, err) = json_call(&server, &headers, tool, args).await;
        assert!(err && out["code"] == "plan_not_found", "{tool}: {out}");
    }
    assert_eq!(db_state(&server), before);

    let (_, p1) = propose_ok(
        &server,
        &headers,
        "update_kit_selections",
        json!({"plan_id":4,"selections":{"toolhead":"cw2"}}),
    )
    .await;
    let (_, p2) = propose_ok(
        &server,
        &headers,
        "propose_exclude_replaced_parts",
        json!({"plan_id":4,"excludes":["a.stl"]}),
    )
    .await;
    let (_, p3) = propose_ok(
        &server,
        &headers,
        "apply_build_recipe",
        json!({"plan_id":4,"source_plan_id":3}),
    )
    .await;
    execute(
        &server,
        "UPDATE build_profiles SET tenant_id='foreign' WHERE id=4;",
    );
    for id in [&p1, &p2, &p3] {
        let (res, err) = confirm(&server, &headers, id).await;
        assert!(
            err && res["ok"] == false && res["code"] == "plan_not_found",
            "{res}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn preset_backed_apply_build_recipe_guards_concurrent_base_change() {
    let (server, headers) = setup_server().await;
    let cat = json!({
        "version": 1,
        "bases": { "voron2": { "label": "Voron 2", "source_name": "PresetBase" } },
        "addon_categories": { "toolhead": { "rule": "pick_one", "sources": [{ "name": "Addon-Mod" }] } },
        "stack_presets": {
            "v2": { "label": "V2", "base": "voron2", "base_tag": "v9.9", "addon_sources": ["Addon-Mod"] }
        }
    });
    execute(
        &server,
        &format!(
            "INSERT INTO kit_catalogs(tenant_id,revision,catalog_json,updated_at) VALUES ('default',1,'{}','2026-11-10T10:00:00.000Z');",
            cat.to_string().replace('\'', "''")
        ),
    );

    let (prop, recipe_id) = propose_ok(
        &server,
        &headers,
        "apply_build_recipe",
        json!({"plan_id": 5, "source_plan_id": 3}),
    )
    .await;
    let steps = prop["action"]["params"]["steps"].as_array().unwrap();
    assert_eq!(steps[0]["type"], "apply_stack_preset");
    assert_eq!(steps[0]["params"]["expected_base_project_id"], json!(null));

    execute(
        &server,
        "INSERT INTO profile_layers(tenant_id,profile_id,layer_order,layer_type,project_id) VALUES('default',5,0,'base',104);",
    );

    let (res, err) = confirm(&server, &headers, &recipe_id).await;
    assert!(
        err && res["ok"] == false && res["code"] == "base_changed",
        "{res}"
    );
    let layers: Vec<(String, i64)> = {
        let conn = database(&server);
        let mut st = conn
            .prepare("SELECT layer_type, project_id FROM profile_layers WHERE profile_id=5 ORDER BY layer_order")
            .unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    let tag_101: Option<String> = database(&server)
        .query_row("SELECT tag FROM projects WHERE id=101", [], |r| r.get(0))
        .unwrap();
    assert_eq!(layers, vec![("base".to_owned(), 104)]);
    assert_eq!(tag_101.as_deref(), Some("v1.2"));
}
