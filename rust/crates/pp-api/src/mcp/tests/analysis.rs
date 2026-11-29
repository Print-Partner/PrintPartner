use super::create_build::{execute, json_call};
use super::reads::session;
use super::*;

const TOOLS: [&str; 5] = [
    "get_interaction_graph",
    "check_stack_compatibility",
    "analyze_build_request",
    "list_build_differences",
    "suggest_source_contributions",
];

fn diff_item(id: &str, group: &str) -> Value {
    json!({
        "id": id,
        "group_id": group,
        "family": group,
        "kind": "changed",
        "source_a": "Base",
        "source_b": "Overlay",
        "path_a": format!("{group}/a.stl"),
        "path_b": format!("{group}/b.stl"),
        "detail": format!("Diff {id}"),
    })
}

async fn setup_server() -> (McpServer, Vec<(String, String)>) {
    let brief_1 = json!({
        "version": 1,
        "build_id": 1,
        "special_request": "Build Voron 2.4",
        "requirements": [],
        "evidence": [
            {
                "id": "ev-synced",
                "url": "printpartner:source:101",
                "normalized_url": "printpartner:source:101",
                "kind": "model_source",
                "input_kind": "upload",
                "source_id": 101,
                "source_role": "addon"
            },
            {
                "id": "ev-unsynced",
                "url": "printpartner:source:102",
                "normalized_url": "printpartner:source:102",
                "kind": "model_source",
                "input_kind": "upload",
                "source_id": 102,
                "source_role": "addon"
            },
            {
                "id": "ev-unpinned",
                "url": "printpartner:source:103",
                "normalized_url": "printpartner:source:103",
                "kind": "model_source",
                "input_kind": "upload",
                "source_id": 103,
                "source_role": "addon"
            },
            {
                "id": "ev-loose",
                "url": "https://www.printables.com/model/123",
                "normalized_url": "https://www.printables.com/model/123",
                "kind": "model_source",
                "input_kind": "model_page",
                "upload_required": true
            },
            {
                "id": "ev-foreign-src",
                "url": "printpartner:source:104",
                "normalized_url": "printpartner:source:104",
                "kind": "model_source",
                "input_kind": "upload",
                "source_id": 104,
                "source_role": "addon"
            }
        ],
        "contributions": [],
        "differences": [
            diff_item("d-c1", "c"),
            diff_item("d-a1", "a"),
            diff_item("d-b1", "b"),
            diff_item("d-a2", "a")
        ],
        "resolutions": {
            "b": {
                "resolution": "choose_source_a",
                "rationale": "Keep base",
                "custom_resolution": null,
                "resolved_at": "2026-11-10T10:00:00.000Z"
            }
        },
        "role_filaments": [],
        "draft_id": null,
        "draft_review_blockers": [],
        "created_at": "2026-11-10T10:00:00.000Z",
        "updated_at": "2026-11-10T10:00:00.000Z"
    });
    let brief_foreign = json!({
        "version": 1,
        "build_id": 2,
        "special_request": "Foreign build",
        "requirements": [],
        "evidence": [{
            "id": "ev-foreign",
            "url": "printpartner:source:104",
            "normalized_url": "printpartner:source:104",
            "kind": "model_source",
            "source_id": 104
        }],
        "contributions": [],
        "differences": [diff_item("d-f1", "secret")],
        "resolutions": {},
        "role_filaments": [],
        "draft_id": null,
        "draft_review_blockers": [],
        "created_at": "2026-11-10T10:00:00.000Z",
        "updated_at": "2026-11-10T10:00:00.000Z"
    });
    let catalog = json!({
        "version": 1,
        "bases": {},
        "addon_categories": {
            "toolhead": {
                "rule": "pick_one",
                "replaces_slot": "toolhead",
                "sources": [
                    { "name": "StealthBurner", "variant_id": "sb", "label": "StealthBurner" }
                ]
            },
            "probe": {
                "rule": "pick_one",
                "replaces_slot": "z_probe",
                "sources": [
                    { "name": "Probe-X", "variant_id": "probe-x", "label": "Probe-X" }
                ]
            },
            "accent": {
                "rule": "pick_any",
                "sources": [{ "name": "Accent" }]
            }
        },
        "stack_presets": {}
    });

    let server = McpServer::seeded("").await;
    let dd = server._directory.to_str().unwrap().to_owned();
    let src_101 = server._directory.join("repos/101");
    let src_103 = server._directory.join("repos/103");
    let src_104 = server._directory.join("repos/104");
    std::fs::create_dir_all(src_101.join("stealthburner")).unwrap();
    std::fs::create_dir_all(src_101.join("parts")).unwrap();
    std::fs::create_dir_all(&src_103).unwrap();
    std::fs::create_dir_all(&src_104).unwrap();
    std::fs::write(
        src_101.join("stealthburner/main_body.stl"),
        b"solid sb\nendsolid sb\n",
    )
    .unwrap();
    std::fs::write(
        src_101.join("parts/bracket.3mf"),
        b"not-actually-parsed-3mf",
    )
    .unwrap();
    std::fs::write(src_101.join("README.md"), b"ignored readme").unwrap();

    let outside = server._directory.join("outside-escape.stl");
    std::fs::write(&outside, b"solid escape\nendsolid escape\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, src_101.join("parts/escape.stl")).unwrap();

    let domain = server._directory.join("assistant-domain");
    std::fs::create_dir_all(domain.join("sources/Toolhead-A")).unwrap();
    std::fs::create_dir_all(domain.join("sources/Toolhead-B")).unwrap();
    std::fs::create_dir_all(domain.join("_global")).unwrap();
    std::fs::write(
        domain.join("sources/Toolhead-A/compatibility.yaml"),
        serde_json::to_string(&json!({
            "source_name": "Toolhead-A",
            "kind": "toolhead",
            "attaches_to_bases": ["Voron-2.4"],
            "conflicts_with": ["Toolhead-B"],
            "not_for": ["Fixture", "Fixture Source"],
            "replaces_slots": ["toolhead"],
            "replaces_parts": [{
                "from_slug_or_path": "stock/hotend_mount.stl",
                "to_slug_or_path": "a/mount.stl"
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        domain.join("sources/Toolhead-B/compatibility.yaml"),
        serde_json::to_string(&json!({
            "source_name": "Toolhead-B",
            "kind": "toolhead",
            "replaces_slots": ["toolhead"]
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        domain.join("_global/merge_conflicts.yaml"),
        serde_json::to_string(&json!({
            "conflicts": [{
                "slug_or_path": "frame/skirt.stl",
                "sources": ["Fixture", "Toolhead-A"],
                "resolution": "Prefer the Toolhead-A copy."
            }]
        }))
        .unwrap(),
    )
    .unwrap();

    let ts = "2026-11-10T10:00:00.000Z";
    let sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    execute(
        &server,
        &format!(
            "INSERT INTO projects(id,tenant_id,name,url,source_kind,source_type,local_path,last_synced_at,last_commit_sha) VALUES
               (101,'default','Synced-SB','local://101','local','local','{dd}/repos/101','{ts}','{sha}'),
               (102,'default','Unsynced-Mod','https://github.com/example/unsynced','github','git',NULL,NULL,NULL),
               (103,'default','Unpinned-Mod','local://103','local','local','{dd}/repos/103','{ts}',NULL),
               (104,'foreign','Foreign-Src','local://104','local','local','{dd}/repos/104','{ts}','{sha}'),
               (105,'default','Toolhead-B','local://105','local','local',NULL,'{ts}','{sha}');
             INSERT INTO build_profiles(tenant_id,id,name) VALUES
               ('default',3,'Briefless Build'),
               ('default',4,'Layered Build');
             INSERT INTO profile_layers(tenant_id,profile_id,layer_order,layer_type,project_id) VALUES
               ('default',4,0,'base',1),
               ('default',4,1,'addon',105);
             INSERT INTO app_settings(tenant_id,key,value) VALUES
               ('default','build_planning.v1.1','{}'),
               ('foreign','build_planning.v1.2','{}');
             INSERT INTO kit_catalogs(tenant_id,revision,catalog_json,updated_at) VALUES
               ('default',1,'{}','{ts}');",
            brief_1.to_string().replace('\'', "''"),
            brief_foreign.to_string().replace('\'', "''"),
            catalog.to_string().replace('\'', "''"),
        ),
    );
    let bearer = format!("Bearer {}", server.create_key().await.1);
    let headers = session(&server, &bearer).await;
    (server, headers)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn analysis_tools_listed_require_auth_and_write_nothing() {
    let (server, headers) = setup_server().await;
    let r = super::reads::pairs(&headers);
    let listed = server.tool_names(&r).await;
    for tool in TOOLS {
        assert!(listed.iter().any(|name| name == tool), "missing {tool}");
        assert_eq!(
            server.unkeyed_call_status(&headers, tool, json!({})).await,
            401,
            "{tool} must require API key"
        );
    }

    let database = server._directory.join("print-partner.db");
    let before = pp_testkit::mcp_planning::state(&database).unwrap();

    // Call every tool in happy path and confirm zero DB writes.
    let (g, err) = json_call(
        &server,
        &headers,
        "get_interaction_graph",
        json!({ "source_name": "Toolhead-A" }),
    )
    .await;
    assert!(!err, "{g}");
    let (s, err) = json_call(
        &server,
        &headers,
        "check_stack_compatibility",
        json!({ "plan_id": 4, "adding": "Toolhead-A" }),
    )
    .await;
    assert!(!err, "{s}");
    let (a, err) = json_call(
        &server,
        &headers,
        "analyze_build_request",
        json!({ "request": "Build a Voron 2.4 350mm", "urls": ["https://github.com/example/voron"] }),
    )
    .await;
    assert!(!err, "{a}");
    let (d, err) = json_call(
        &server,
        &headers,
        "list_build_differences",
        json!({ "plan_id": 1 }),
    )
    .await;
    assert!(!err, "{d}");
    let (c, err) = json_call(
        &server,
        &headers,
        "suggest_source_contributions",
        json!({ "plan_id": 1, "evidence_id": "ev-synced" }),
    )
    .await;
    assert!(!err, "{c}");

    assert_eq!(
        before,
        pp_testkit::mcp_planning::state(&database).unwrap(),
        "analysis tools must write nothing to SQLite"
    );
    assert!(
        !server
            ._directory
            .join("repos/101/README.md")
            .metadata()
            .unwrap()
            .permissions()
            .readonly()
            && std::fs::read_dir(server._directory.join("repos/101/parts"))
                .unwrap()
                .count()
                == 2
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interaction_graph_and_stack_compatibility() {
    let (server, headers) = setup_server().await;

    // Blank / non-string source_name refused.
    for args in [
        json!({}),
        json!({ "source_name": "  " }),
        json!({ "source_name": 7 }),
    ] {
        let (res, err) = json_call(&server, &headers, "get_interaction_graph", args).await;
        assert!(err);
        assert_eq!(res["code"], "invalid_input");
    }

    // Unknown source refused with hint.
    let (missing, err) = json_call(
        &server,
        &headers,
        "get_interaction_graph",
        json!({ "source_name": "Accent" }),
    )
    .await;
    assert!(err);
    assert_eq!(missing["code"], "not_found");
    assert!(missing["hint"].is_string());

    // Case-insensitive domain pack lookup.
    let (graph, err) = json_call(
        &server,
        &headers,
        "get_interaction_graph",
        json!({ "source_name": " toolhead-a " }),
    )
    .await;
    assert!(!err, "{graph}");
    assert_eq!(graph["source_name"], "Toolhead-A");
    assert_eq!(graph["replaces_slots"], json!(["toolhead"]));
    assert_eq!(graph["merge_conflict_ids"], json!(["frame/skirt.stl"]));

    // Catalog pick_one lookup.
    let (probe, err) = json_call(
        &server,
        &headers,
        "get_interaction_graph",
        json!({ "source_name": "Probe-X" }),
    )
    .await;
    assert!(!err, "{probe}");
    assert_eq!(probe["catalog_category"], "probe");
    assert_eq!(probe["catalog_slot"], "z_probe");
    assert_eq!(probe["replaces_slots"], json!(["z_probe"]));

    // Stack compatibility with adding + suggested_excludes + plan_id layers.
    let (stack, err) = json_call(
        &server,
        &headers,
        "check_stack_compatibility",
        json!({ "plan_id": 4, "adding": " Toolhead-A " }),
    )
    .await;
    assert!(!err, "{stack}");
    assert_eq!(stack["plan_id"], 4);
    assert_eq!(stack["adding"], "Toolhead-A");
    assert_eq!(
        stack["layers"],
        json!(["Fixture Source", "Toolhead-B", "Toolhead-A"])
    );
    assert_eq!(stack["suggested_excludes"], json!(["hotend_mount.stl"]));
    assert!(
        stack["conflicts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["reason"] == "conflicts_with")
    );
    assert!(
        stack["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "compat_not_for")
    );

    // Explicit layers without plan_id.
    let (explicit, err) = json_call(
        &server,
        &headers,
        "check_stack_compatibility",
        json!({ "layers": [" Fixture ", "Toolhead-A", "Toolhead-B", "", 7] }),
    )
    .await;
    assert!(!err, "{explicit}");
    assert_eq!(explicit["plan_id"], Value::Null);
    assert_eq!(
        explicit["layers"],
        json!(["Fixture", "Toolhead-A", "Toolhead-B", "7"])
    );
    assert_eq!(explicit["suggested_excludes"], json!(["hotend_mount.stl"]));
    assert_eq!(
        explicit["slots_occupied"],
        json!({ "toolhead": ["Toolhead-A", "Toolhead-B"] })
    );

    // Foreign or missing plan_id refused with tenant isolation.
    for (args, code) in [
        (json!({ "plan_id": 2 }), "plan_not_found"),
        (
            json!({ "plan_id": 2, "layers": ["Toolhead-A"] }),
            "plan_not_found",
        ),
        (json!({ "plan_id": 999999 }), "plan_not_found"),
        (json!({ "plan_id": 0 }), "invalid_plan_id"),
        (json!({ "plan_id": "4" }), "invalid_plan_id"),
    ] {
        let (res, err) = json_call(&server, &headers, "check_stack_compatibility", args).await;
        assert!(err, "{res}");
        assert_eq!(res["code"], code);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn analyze_build_request_and_differences_pagination() {
    let (server, headers) = setup_server().await;

    // Blank request & invalid URL refusals.
    let (blank, err) = json_call(
        &server,
        &headers,
        "analyze_build_request",
        json!({ "request": "   ", "urls": [] }),
    )
    .await;
    assert!(err);
    assert_eq!(blank["code"], "blank_request");

    let (bad_url, err) = json_call(
        &server,
        &headers,
        "analyze_build_request",
        json!({ "request": "Build a Voron", "urls": ["ftp://example.com/a.stl"] }),
    )
    .await;
    assert!(err);
    assert_eq!(bad_url["code"], "invalid_url");

    // Valid request + mixed URLs + catalog functional slot vocabulary.
    let (analyzed, err) = json_call(
        &server,
        &headers,
        "analyze_build_request",
        json!({
            "request": "Build a Voron 2.4 350mm with toolhead StealthBurner and https://github.com/vorondesign/Voron-2 canonical base",
            "urls": [
                "https://github.com/vorondesign/Voron-2",
                "https://www.printables.com/model/12345"
            ]
        }),
    )
    .await;
    assert!(!err, "{analyzed}");
    assert_eq!(analyzed["build_scoped_slots_allowed"], true);
    let vocab: Vec<&str> = analyzed["functional_slot_vocabulary"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(vocab.contains(&"toolhead"));
    assert!(vocab.contains(&"probe"));
    assert_eq!(analyzed["evidence"].as_array().unwrap().len(), 2);
    assert_eq!(analyzed["evidence"][0]["source_role"], "structural_base");
    assert_eq!(analyzed["evidence"][1]["input_kind"], "model_page");

    // list_build_differences: pagination & bounds & tenant scoping.
    let (page1, err) = json_call(
        &server,
        &headers,
        "list_build_differences",
        json!({ "plan_id": 1, "limit": 1 }),
    )
    .await;
    assert!(!err, "{page1}");
    assert_eq!(page1["total_groups"], 3);
    assert_eq!(page1["total_items"], 4);
    assert_eq!(page1["next_cursor"], "1");
    assert_eq!(page1["groups"].as_array().unwrap().len(), 1);
    assert_eq!(page1["groups"][0]["group_id"], "a");
    assert_eq!(page1["groups"][0]["resolution"], Value::Null);
    assert_eq!(page1["groups"][0]["items"].as_array().unwrap().len(), 2);

    let (page2, err) = json_call(
        &server,
        &headers,
        "list_build_differences",
        json!({ "plan_id": 1, "cursor": "1", "limit": 1 }),
    )
    .await;
    assert!(!err, "{page2}");
    assert_eq!(page2["next_cursor"], "2");
    assert_eq!(page2["groups"][0]["group_id"], "b");
    assert_eq!(
        page2["groups"][0]["resolution"]["resolution"],
        "choose_source_a"
    );

    let (page3, err) = json_call(
        &server,
        &headers,
        "list_build_differences",
        json!({ "plan_id": 1, "cursor": "2", "limit": 1 }),
    )
    .await;
    assert!(!err, "{page3}");
    assert_eq!(page3["next_cursor"], Value::Null);
    assert_eq!(page3["groups"][0]["group_id"], "c");

    // Non-numeric cursor defaults to 0, limit 0 clamps to 1, out-of-bounds cursor yields empty page.
    let (clamped_low, err) = json_call(
        &server,
        &headers,
        "list_build_differences",
        json!({ "plan_id": 1, "cursor": "nope", "limit": 0 }),
    )
    .await;
    assert!(!err, "{clamped_low}");
    assert_eq!(clamped_low, page1);

    let (clamped_high, err) = json_call(
        &server,
        &headers,
        "list_build_differences",
        json!({ "plan_id": 1, "limit": 500 }),
    )
    .await;
    assert!(!err, "{clamped_high}");
    assert_eq!(clamped_high["next_cursor"], Value::Null);
    assert_eq!(clamped_high["groups"].as_array().unwrap().len(), 3);

    let (past_end, err) = json_call(
        &server,
        &headers,
        "list_build_differences",
        json!({ "plan_id": 1, "cursor": "99" }),
    )
    .await;
    assert!(!err, "{past_end}");
    assert_eq!(past_end["groups"], json!([]));
    assert_eq!(past_end["next_cursor"], Value::Null);
    assert_eq!(past_end["total_groups"], 3);

    // Missing, briefless, foreign, and invalid plan_id refusals.
    for (args, code) in [
        (json!({ "plan_id": 2 }), "plan_not_found"),
        (json!({ "plan_id": 999 }), "plan_not_found"),
        (json!({ "plan_id": 3 }), "no_planning_brief"),
        (json!({ "plan_id": 0 }), "invalid_plan_id"),
        (json!({ "plan_id": "1" }), "invalid_plan_id"),
    ] {
        let (res, err) = json_call(&server, &headers, "list_build_differences", args).await;
        assert!(err, "{res}");
        assert_eq!(res["code"], code);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn suggest_source_contributions_enforces_sync_tenant_and_symlinks() {
    let (server, headers) = setup_server().await;

    // Missing / briefless / foreign / invalid plan_id.
    for (args, code) in [
        (
            json!({ "plan_id": 2, "evidence_id": "ev-foreign" }),
            "plan_not_found",
        ),
        (
            json!({ "plan_id": 3, "evidence_id": "ev-synced" }),
            "no_planning_brief",
        ),
        (
            json!({ "plan_id": 0, "evidence_id": "ev-synced" }),
            "invalid_plan_id",
        ),
    ] {
        let (res, err) = json_call(&server, &headers, "suggest_source_contributions", args).await;
        assert!(err, "{res}");
        assert_eq!(res["code"], code);
    }

    // Missing or non-source evidence.
    for args in [
        json!({ "plan_id": 1 }),
        json!({ "plan_id": 1, "evidence_id": "absent" }),
        json!({ "plan_id": 1, "evidence_id": "ev-loose" }),
        json!({ "plan_id": 1, "source_id": 999999 }),
    ] {
        let (res, err) = json_call(&server, &headers, "suggest_source_contributions", args).await;
        assert!(err, "{res}");
        assert_eq!(res["code"], "evidence_not_found");
    }

    // Foreign source attached to brief refused via tenant-scoped lookup.
    let (foreign_src, err) = json_call(
        &server,
        &headers,
        "suggest_source_contributions",
        json!({ "plan_id": 1, "evidence_id": "ev-foreign-src" }),
    )
    .await;
    assert!(err, "{foreign_src}");
    assert_eq!(foreign_src["code"], "source_not_found");

    // Unsynced and unpinned Sources refused.
    for selector in [
        json!({ "plan_id": 1, "evidence_id": "ev-unsynced" }),
        json!({ "plan_id": 1, "source_id": 102 }),
        json!({ "plan_id": 1, "evidence_id": "ev-unpinned" }),
    ] {
        let (res, err) =
            json_call(&server, &headers, "suggest_source_contributions", selector).await;
        assert!(err, "{res}");
        assert_eq!(res["code"], "source_not_synced");
    }

    // Synced & pinned Source returns catalog-matched + folder suggestions, skipping symlinks & README.
    let (by_ev, err) = json_call(
        &server,
        &headers,
        "suggest_source_contributions",
        json!({ "plan_id": 1, "evidence_id": "ev-synced", "source_id": 102 }),
    )
    .await;
    assert!(!err, "{by_ev}");
    assert_eq!(by_ev["source"]["id"], 101);
    assert_eq!(by_ev["source"]["name"], "Synced-SB");
    assert_eq!(
        by_ev["source"]["pinned_revision"],
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
    );
    let suggestions = by_ev["suggestions"].as_array().unwrap();
    assert_eq!(suggestions.len(), 2, "{by_ev}");
    assert_eq!(suggestions[0]["slot"], "general_parts");
    assert_eq!(suggestions[0]["path_scopes"], json!(["parts/**"]));
    assert_eq!(suggestions[1]["slot"], "toolhead");
    assert_eq!(suggestions[1]["confidence"], "high");
    assert_eq!(suggestions[1]["path_scopes"], json!(["stealthburner/**"]));

    // Lookup by source_id without evidence_id returns identical result.
    let (by_src, err) = json_call(
        &server,
        &headers,
        "suggest_source_contributions",
        json!({ "plan_id": 1, "source_id": 101 }),
    )
    .await;
    assert!(!err, "{by_src}");
    assert_eq!(by_src, by_ev);
}
