//! HTTP integration tests for the five recipe-edit and planning MCP tools (`GRE-2085`).

use super::create_build::{confirm, database, execute, json_call, pending};
use super::proposal_validation::INVALID_ARGUMENTS;
use super::reads::session;
use super::*;

const TOOLS: [&str; 5] = [
    "propose_resolve_build_differences",
    "propose_add_build_checklist_items",
    "apply_stack_preset",
    "set_base",
    "remove_layer",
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
    let dom = server._directory.join("assistant-domain");
    std::fs::create_dir_all(dom.join("sources/Toolhead-A")).unwrap();
    std::fs::write(
        dom.join("sources/Toolhead-A/compatibility.yaml"),
        r#"{"source_name":"Toolhead-A","kind":"toolhead","replaces_parts":[{"from_slug_or_path":"stock/extruder.stl","to_slug_or_path":"cw2.stl"}],"not_for":["Fixture"]}"#,
    ).unwrap();
    std::fs::create_dir_all(dom.join("_global")).unwrap();
    std::fs::write(
        dom.join("_global/merge_conflicts.yaml"),
        r#"{"conflicts":[{"slug_or_path":"belt/clamp.stl","sources":["PresetBase","Toolhead-A"],"resolution":"Prefer Toolhead-A belt clamp."}]}"#,
    ).unwrap();

    let b1 = json!({
        "version": 1, "build_id": 1, "special_request": "Voron build",
        "requirements": [], "evidence": [], "contributions": [],
        "differences": [
            {"id":"d1","group_id":"group-brackets","family":"brackets","kind":"changed","source_a":"Base","source_b":"Addon","path_a":"a.stl","path_b":"a.stl","detail":"diff"},
            {"id":"d2","group_id":"group-brackets","family":"brackets","kind":"added","source_a":"Base","source_b":"Addon","path_b":"b.stl","detail":"add"}
        ],
        "resolutions": {}, "role_filaments": [], "draft_id": 7, "draft_review_blockers": [],
        "created_at": "2026-11-10T10:00:00.000Z", "updated_at": "2026-11-10T10:00:00.000Z"
    });
    let b2 = json!({
        "version": 1, "build_id": 2, "special_request": "Foreign",
        "requirements": [], "evidence": [], "contributions": [], "differences": [],
        "resolutions": {}, "role_filaments": [], "draft_id": null, "draft_review_blockers": [],
        "created_at": "2026-11-10T10:00:00.000Z", "updated_at": "2026-11-10T10:00:00.000Z"
    });
    let cat = json!({
        "version": 1,
        "bases": { "voron2": { "label": "Voron 2", "source_name": "PresetBase" } },
        "addon_categories": { "toolheads": { "rule": "pick_one", "sources": [{ "name": "Toolhead-A" }] } },
        "stack_presets": {
            "synced-preset": { "label": "Synced Preset", "base": "voron2", "addon_sources": ["Toolhead-A"] },
            "upgrade": { "label": "Upgrade Kit", "base": "voron2", "base_tag": "v2.1", "addon_sources": ["Toolhead-A"] }
        }
    });
    let (ts, sha) = (
        "2026-11-10T10:00:00.000Z",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    );
    execute(&server, &format!(
        "INSERT INTO projects(id,tenant_id,name,url,source_kind,source_type,branch,tag,local_path,last_synced_at,last_commit_sha) VALUES
           (101,'default','PresetBase','https://github.com/example/base','github','git','main',NULL,'{dd}/repos/101','{ts}','{sha}'),
           (102,'default','Toolhead-A','local://102','local','local','main',NULL,'{dd}/repos/102','{ts}','{sha}'),
           (103,'default','Unsynced-Mod','https://github.com/example/unsynced','github','git','main',NULL,NULL,NULL,NULL),
           (104,'default','Synced-Base','https://github.com/example/sb','github','git','main',NULL,'{dd}/repos/104','{ts}','{sha}'),
           (105,'foreign','Foreign-Src','local://105','local','local','main',NULL,'{dd}/repos/105','{ts}','{sha}');
         INSERT INTO build_profiles(tenant_id,id,name) VALUES ('default',3,'Briefless'),('default',4,'Secondary'),('default',5,'Layered');
         INSERT INTO profile_layers(id,tenant_id,profile_id,layer_order,layer_type,project_id) VALUES (50,'default',5,0,'base',1),(51,'default',5,1,'addon',102),(200,'foreign',2,0,'base',105);
         INSERT INTO app_settings(tenant_id,key,value) VALUES ('default','build_planning.v1.1','{b1}'),('foreign','build_planning.v1.2','{b2}');
         INSERT INTO kit_catalogs(tenant_id,revision,catalog_json,updated_at) VALUES ('default',1,'{cat}','{ts}');",
        b1 = b1.to_string().replace('\'', "''"),
        b2 = b2.to_string().replace('\'', "''"),
        cat = cat.to_string().replace('\'', "''"),
    ));
    let headers = session(&server, &format!("Bearer {}", server.create_key().await.1)).await;
    (server, headers)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recipe_edits_tools_listed_and_require_auth() {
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
async fn resolve_differences_and_checklist_propose_validate_and_confirm() {
    let (server, headers) = setup_server().await;
    let before = db_state(&server);
    // GRE-476: the input schema refuses these before the handler runs.
    for (tool, args) in [
        ("propose_resolve_build_differences", json!({})),
        (
            "propose_add_build_checklist_items",
            json!({"plan_id":1,"items":[{"title":"Gantry","category":"bogus"}]}),
        ),
    ] {
        let (res, err) = json_call(&server, &headers, tool, args).await;
        assert!(err && res["code"] == INVALID_ARGUMENTS, "{tool}: {res}");
    }
    for (tool, args, msg) in [
        (
            "propose_resolve_build_differences",
            json!({"plan_id":3,"group_id":"g","resolution":"choose_source_a","rationale":"ok"}),
            "Build planning brief not found",
        ),
        (
            "propose_resolve_build_differences",
            json!({"plan_id":1,"group_id":" ","resolution":"choose_source_a","rationale":"ok"}),
            "group_id and rationale required",
        ),
        (
            "propose_add_build_checklist_items",
            json!({"plan_id":1,"items":[]}),
            "items required",
        ),
    ] {
        let (res, err) = json_call(&server, &headers, tool, args).await;
        assert!(err && res["error"] == msg, "{tool}: {res}");
    }
    let (_, res_id) = propose_ok(&server, &headers, "propose_resolve_build_differences", json!({"plan_id":1,"group_id":"group-brackets","resolution":"choose_source_a","rationale":"Keep base"})).await;
    let (_, chk_id) = propose_ok(&server, &headers, "propose_add_build_checklist_items", json!({"plan_id":1,"items":[{"id":"chk-belt","title":"Verify belt","category":"test_fit"},{"id":"chk-belt","title":"Duplicate belt","category":"safety"}]})).await;
    assert_eq!(pending(&server, &headers).await.len(), 2);
    assert_eq!(db_state(&server), before);

    let (res, err) = confirm(&server, &headers, &res_id).await;
    assert!(
        !err && res["ok"] == true && res["result"]["affected_entries"] == 2,
        "{res}"
    );
    let (chk, err) = confirm(&server, &headers, &chk_id).await;
    assert!(
        !err && chk["ok"] == true && chk["result"]["total"] == 1,
        "{chk}"
    );

    let count: i64 = database(&server).query_row("SELECT count(*) FROM plan_decisions WHERE tenant_id='default' AND profile_id=1 AND kind='applied_action'", [], |r| r.get(0)).unwrap();
    assert_eq!(count, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn apply_stack_preset_proposes_respects_dismissal_and_applies() {
    let (server, headers) = setup_server().await;
    let before = db_state(&server);

    let (bad, err) = json_call(
        &server,
        &headers,
        "apply_stack_preset",
        json!({"plan_id":1,"preset_id":"missing"}),
    )
    .await;
    assert!(err && bad["error"].as_str().unwrap().contains("synced-preset"));
    let (prop, action_id) = propose_ok(
        &server,
        &headers,
        "apply_stack_preset",
        json!({"plan_id":1,"preset_id":"synced-preset"}),
    )
    .await;
    assert_eq!(prop["suggested_excludes"], json!(["extruder.stl"]));
    assert!(!prop["warnings"].as_array().unwrap().is_empty());
    assert_eq!(db_state(&server), before);

    let (dis, err) = json_call(
        &server,
        &headers,
        "dismiss_proposed_action",
        json!({"action_id":action_id}),
    )
    .await;
    assert!(!err && dis["ok"] == true);
    assert!(pending(&server, &headers).await.is_empty());

    seed_dismissed(
        &server,
        1,
        "apply_stack_preset",
        json!({"preset_id":"synced-preset"}),
    );
    let (blk, err) = json_call(
        &server,
        &headers,
        "apply_stack_preset",
        json!({"plan_id":1,"preset_id":"synced-preset"}),
    )
    .await;
    assert!(err && blk["error"] == "user_dismissed");

    let (_, other_id) = propose_ok(
        &server,
        &headers,
        "apply_stack_preset",
        json!({"plan_id":4,"preset_id":"synced-preset"}),
    )
    .await;
    let (ok, err) = confirm(&server, &headers, &other_id).await;
    assert!(
        !err && ok["ok"] == true
            && ok["result"]["needs_sync"] == false
            && ok["result"]["exclude"] == json!(["extruder.stl"])
    );
    assert!(ok["result"].get("follow_up_action").is_none());

    let (tp, tag_id) = propose_ok(
        &server,
        &headers,
        "apply_stack_preset",
        json!({"plan_id":4,"preset_id":"upgrade"}),
    )
    .await;
    assert_eq!(tp["action"]["params"]["base_tag"], "v2.1");
    let (tok, err) = confirm(&server, &headers, &tag_id).await;
    assert!(
        !err && tok["result"]["needs_sync"] == true
            && tok["result"]["follow_up_action"]["type"] == "start_sync"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_base_and_remove_layer_propose_dismiss_and_apply() {
    let (server, headers) = setup_server().await;
    let before = db_state(&server);

    let (u, err) = json_call(
        &server,
        &headers,
        "set_base",
        json!({"plan_id":5,"source_name":"Unsynced-Mod"}),
    )
    .await;
    assert!(err && u["code"] == "source_not_synced" && u["synced"] == false);

    let (_, ref_id) = propose_ok(
        &server,
        &headers,
        "set_base",
        json!({"plan_id":5,"source_name":"Unsynced-Mod","tag":"v1.0"}),
    )
    .await;
    assert_eq!(db_state(&server), before);
    let (ro, err) = confirm(&server, &headers, &ref_id).await;
    assert!(err && ro["ok"] == false && ro["code"] == "source_not_synced");
    let tag: Option<String> = database(&server)
        .query_row("SELECT tag FROM projects WHERE id=103", [], |r| r.get(0))
        .unwrap();
    assert_eq!(tag.as_deref(), Some("v1.0"));

    seed_dismissed(
        &server,
        5,
        "set_base",
        json!({"source_name":"Synced-Base","tag":"dismissed"}),
    );
    let (sb_blk, err) = json_call(
        &server,
        &headers,
        "set_base",
        json!({"plan_id":5,"source_name":"Synced-Base","tag":"dismissed"}),
    )
    .await;
    assert!(err && sb_blk["error"] == "user_dismissed");

    let (sb, sb_id) = propose_ok(
        &server,
        &headers,
        "set_base",
        json!({"plan_id":5,"source_name":"synced_base","tag":"v2.0"}),
    )
    .await;
    assert_eq!(sb["action"]["params"]["source_name"], "Synced-Base");
    let (so, err) = confirm(&server, &headers, &sb_id).await;
    assert!(
        !err && so["ok"] == true
            && so["result"]["needs_sync"] == true
            && so["result"]["follow_up_action"]["type"] == "start_sync"
    );
    let follow_up = &so["result"]["follow_up_action"];
    assert!(follow_up.get("id").is_none());
    assert_eq!(follow_up["params"]["plan_id"], 5);

    let (_, rm2) = propose_ok(
        &server,
        &headers,
        "remove_layer",
        json!({"plan_id":5,"layer_id":51}),
    )
    .await;
    seed_dismissed(&server, 5, "remove_layer", json!({"layer_id":51}));
    let (blk, err) = json_call(
        &server,
        &headers,
        "remove_layer",
        json!({"plan_id":5,"layer_id":51}),
    )
    .await;
    assert!(err && blk["error"] == "user_dismissed");
    let (rm_ok, err) = confirm(&server, &headers, &rm2).await;
    assert!(
        !err && rm_ok["ok"] == true && rm_ok["result"]["layers"].as_array().unwrap().len() == 1
    );

    let (_, miss_id) = propose_ok(
        &server,
        &headers,
        "remove_layer",
        json!({"plan_id":5,"layer_id":9999}),
    )
    .await;
    let (mo, err) = confirm(&server, &headers, &miss_id).await;
    assert!(err && mo["detail"] == "Layer not on this plan");

    let decisions: i64 = database(&server).query_row("SELECT count(*) FROM plan_decisions WHERE tenant_id='default' AND profile_id=5 AND kind='applied_action'", [], |r| r.get(0)).unwrap();
    assert_eq!(decisions, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recipe_edits_enforce_tenant_isolation_on_propose_and_confirm() {
    let (server, headers) = setup_server().await;
    let before = db_state(&server);
    for (tool, args, code) in [
        (
            "propose_resolve_build_differences",
            json!({"plan_id":2,"group_id":"g","resolution":"choose_source_a","rationale":"x"}),
            None,
        ),
        (
            "propose_add_build_checklist_items",
            json!({"plan_id":2,"items":[{"title":"F"}]}),
            None,
        ),
        (
            "apply_stack_preset",
            json!({"plan_id":2,"preset_id":"synced-preset"}),
            Some("plan_not_found"),
        ),
        (
            "set_base",
            json!({"plan_id":2,"source_name":"Synced-Base"}),
            Some("plan_not_found"),
        ),
        (
            "set_base",
            json!({"plan_id":1,"source_name":"Foreign-Src"}),
            Some("source_not_found"),
        ),
        (
            "remove_layer",
            json!({"plan_id":2,"layer_id":200}),
            Some("plan_not_found"),
        ),
    ] {
        let (out, err) = json_call(&server, &headers, tool, args).await;
        assert!(err, "{tool}: {out}");
        if let Some(c) = code {
            assert_eq!(out["code"], c, "{tool}: {out}");
        }
    }
    assert_eq!(db_state(&server), before);

    let (_, p1) = propose_ok(
        &server,
        &headers,
        "set_base",
        json!({"plan_id":4,"source_name":"Synced-Base","tag":"v9.9"}),
    )
    .await;
    let (_, p2) = propose_ok(
        &server,
        &headers,
        "remove_layer",
        json!({"plan_id":4,"layer_id":200}),
    )
    .await;
    execute(
        &server,
        "UPDATE build_profiles SET tenant_id='foreign' WHERE id=4;",
    );
    for aid in [&p1, &p2] {
        let (res, err) = confirm(&server, &headers, aid).await;
        assert!(
            err && res["ok"] == false && res["code"] == "plan_not_found",
            "{res}"
        );
    }
    let untouched: Option<String> = database(&server)
        .query_row("SELECT tag FROM projects WHERE id=104", [], |r| r.get(0))
        .unwrap();
    assert_eq!(untouched, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn browser_applies_set_base_proposal() {
    let (server, headers) = setup_server().await;
    let (_, id) = propose_ok(
        &server,
        &headers,
        "set_base",
        json!({"plan_id":5, "source_name":"Synced-Base", "tag":"v2.0"}),
    )
    .await;
    let (status, body) =
        super::session_keys::ui(&server, axum::http::Method::POST, &format!("/{id}/apply")).await;
    assert_eq!((status, body), (200, json!("applied")));
    let tag: String = database(&server)
        .query_row(
            "SELECT tag FROM projects WHERE name='Synced-Base' AND tenant_id='default'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(tag, "v2.0");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_base_guards_against_concurrent_base_changes() {
    let (s, h) = setup_server().await;
    let pairs = super::reads::pairs(&h);
    let list_req = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" });
    let (st, list_body, _) = s.post("/mcp", &pairs, &list_req).await;
    assert_eq!(st, 200, "{list_body}");
    let listed = super::rpc(&list_body);
    let tools = listed["result"]["tools"].as_array().unwrap();
    let tool = tools.iter().find(|t| t["name"] == "set_base").unwrap();
    let props = &tool["inputSchema"]["properties"];
    assert_eq!(
        (
            props.get("expected_base_project_id").is_some(),
            props["expected_base_project_id"]["maximum"].as_u64()
        ),
        (true, Some(9_007_199_254_740_991u64))
    );

    let before = db_state(&s);
    let k = "expected_base_project_id";
    let a0 = json!({"plan_id": 3, "source_name": "PresetBase", "tag": "v1.0", k: 101});
    let (mismatch, err) = json_call(&s, &h, "set_base", a0).await;
    assert!(err && mismatch["code"] == "base_changed", "{mismatch}");
    assert_eq!(db_state(&s), before);

    let aa = json!({"plan_id": 3, "source_name": "PresetBase", "tag": "v1.0"});
    let ab = json!({"plan_id": 3, "source_name": "Synced-Base", "tag": "v3.0"});
    let h2 = session(&s, &h[0].1).await;
    let (pa, id_a) = propose_ok(&s, &h, "set_base", aa).await;
    let (pb, id_b) = propose_ok(&s, &h2, "set_base", ab).await;
    assert_eq!(
        (&pa["action"]["params"][k], &pb["action"]["params"][k]),
        (&json!(null), &json!(null))
    );

    let ((res_a, err_a), (res_b, err_b)) =
        tokio::join!(confirm(&s, &h, &id_a), confirm(&s, &h2, &id_b));
    let (win_id, win_name, win_tag, lose_id, lose_name, lose_res, lose_err) = if !err_a {
        assert!(res_a["ok"] == true, "{res_a}");
        (
            101i64,
            "PresetBase",
            "v1.0",
            104i64,
            "Synced-Base",
            res_b,
            err_b,
        )
    } else {
        assert!(!err_b && res_b["ok"] == true, "a={res_a} b={res_b}");
        (
            104i64,
            "Synced-Base",
            "v3.0",
            101i64,
            "PresetBase",
            res_a,
            err_a,
        )
    };
    assert!(
        lose_err && lose_res["ok"] == false && lose_res["code"] == "base_changed",
        "{lose_res}"
    );
    let base_id = || -> i64 {
        let q = "SELECT project_id FROM profile_layers WHERE tenant_id='default' AND profile_id=3 AND layer_type='base'";
        database(&s).query_row(q, [], |r| r.get(0)).unwrap()
    };
    let tag_of = |id: i64| -> Option<String> {
        let q = "SELECT tag FROM projects WHERE id=?1";
        database(&s).query_row(q, [id], |r| r.get(0)).unwrap()
    };
    assert_eq!(
        (base_id(), tag_of(win_id).as_deref(), tag_of(lose_id)),
        (win_id, Some(win_tag), None),
        "loser {lose_name} must not write Source tag after winning {win_name}"
    );

    let (pu, id_u) = propose_ok(
        &s,
        &h,
        "set_base",
        json!({"plan_id": 3, "source_name": "Unsynced-Mod", "tag": "v9.9"}),
    )
    .await;
    assert_eq!(pu["action"]["params"][k], win_id);

    let ac = json!({"plan_id": 3, "source_name": lose_name, "tag": "v2.0", k: win_id});
    let (pc, id_c) = propose_ok(&s, &h, "set_base", ac).await;
    assert_eq!(pc["action"]["params"][k], win_id);
    let (ok_c, err_c) = confirm(&s, &h, &id_c).await;
    assert!(!err_c && ok_c["ok"] == true, "{ok_c}");
    assert_eq!(
        (base_id(), tag_of(lose_id).as_deref()),
        (lose_id, Some("v2.0"))
    );

    let (stale_u, err_u) = confirm(&s, &h, &id_u).await;
    assert!(
        err_u && stale_u["ok"] == false && stale_u["code"] == "base_changed",
        "{stale_u}"
    );
    assert_eq!((base_id(), tag_of(103)), (lose_id, None));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn apply_stack_preset_guards_against_base_change_before_confirm() {
    let (s, h) = setup_server().await;
    let k = "expected_base_project_id";
    let before = db_state(&s);

    // Explicit stale expected_base_project_id fails at propose with zero staged actions.
    let (bad, err) = json_call(
        &s,
        &h,
        "apply_stack_preset",
        json!({"plan_id": 3, "preset_id": "synced-preset", k: 101}),
    )
    .await;
    assert!(err && bad["code"] == "base_changed", "{bad}");
    assert!(pending(&s, &h).await.is_empty());
    assert_eq!(db_state(&s), before);

    // Standalone proposal on bare Build 3 captures expected_base_project_id: null.
    let (prop, preset_id) = propose_ok(
        &s,
        &h,
        "apply_stack_preset",
        json!({"plan_id": 3, "preset_id": "upgrade"}),
    )
    .await;
    assert_eq!(prop["action"]["params"][k], Value::Null);

    // Another write sets Build 3's base before the preset proposal is confirmed.
    let (_, base_action_id) = propose_ok(
        &s,
        &h,
        "set_base",
        json!({"plan_id": 3, "source_name": "Synced-Base", "tag": "v3.0"}),
    )
    .await;
    let (base_ok, base_err) = confirm(&s, &h, &base_action_id).await;
    assert!(!base_err && base_ok["ok"] == true, "{base_ok}");
    let after_base = db_state(&s);

    // Confirming the stale standalone preset must fail with base_changed and write nothing.
    let (stale, stale_err) = confirm(&s, &h, &preset_id).await;
    assert!(
        stale_err && stale["ok"] == false && stale["code"] == "base_changed",
        "{stale}"
    );
    assert_eq!(db_state(&s), after_base);

    // Standalone proposal on Build 3 with base 104 captures expected_base_project_id: 104.
    let (prop2, preset_id2) = propose_ok(
        &s,
        &h,
        "apply_stack_preset",
        json!({"plan_id": 3, "preset_id": "synced-preset"}),
    )
    .await;
    assert_eq!(prop2["action"]["params"][k], 104);

    // Changing Build 3's base from 104 to 101 before confirming rejects the preset cleanly.
    let (_, move_id) = propose_ok(
        &s,
        &h,
        "set_base",
        json!({"plan_id": 3, "source_name": "PresetBase", "tag": "v1.0"}),
    )
    .await;
    let (move_ok, move_err) = confirm(&s, &h, &move_id).await;
    assert!(!move_err && move_ok["ok"] == true, "{move_ok}");
    let after_move = db_state(&s);

    let (stale2, stale_err2) = confirm(&s, &h, &preset_id2).await;
    assert!(
        stale_err2 && stale2["ok"] == false && stale2["code"] == "base_changed",
        "{stale2}"
    );
    assert_eq!(db_state(&s), after_move);
}
