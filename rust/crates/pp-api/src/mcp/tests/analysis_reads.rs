use super::create_build::{execute, json_call};
use super::reads::{call, session};
use super::*;

const TOOLS: [&str; 5] = [
    "get_kit_catalog",
    "get_build_recipe",
    "list_example_builds",
    "audit_build_coverage",
    "detect_build_decisions",
];
const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const TS: &str = "2026-11-10T10:00:00.000Z";

struct Env {
    s: McpServer,
    h: Vec<(String, String)>,
}

impl Env {
    async fn ok(&self, t: &str, a: Value) -> Value {
        let (res, err) = json_call(&self.s, &self.h, t, a).await;
        assert!(!err, "{t}: {res}");
        res
    }
    async fn err(&self, t: &str, a: Value, code: &str) {
        let (res, err) = json_call(&self.s, &self.h, t, a.clone()).await;
        assert!(err && res["code"] == code, "{t} {a} -> {res}");
    }
    fn sql(&self, q: &str) {
        execute(&self.s, q);
    }
}

fn esc(v: Value) -> String {
    v.to_string().replace('\'', "''")
}

fn brief(id: i64, draft: Option<i64>, reqs: &[(&str, &str)]) -> Value {
    let rs: Vec<_> = reqs
        .iter()
        .map(|(k, v)| json!({"key": k, "value": v, "status": "unverified", "detail": null}))
        .collect();
    json!({
        "version": 1, "build_id": id, "special_request": "Build", "requirements": rs,
        "evidence": [], "contributions": [], "differences": [], "resolutions": {},
        "role_filaments": [], "draft_id": draft, "draft_review_blockers": [],
        "created_at": TS, "updated_at": TS
    })
}

fn sample_catalog() -> Value {
    let raw = r#"{"version":1,"bases":{"voron_2_4":{"label":"Voron 2.4","source_name":"Fixture Source","compatible_addons":["toolhead","probe"]}},"addon_categories":{"toolhead":{"rule":"pick_one","replaces_slot":"toolhead","sources":[{"name":"Synced-SB","variant_id":"sb","label":"StealthBurner"}]},"probe":{"rule":"pick_one","replaces_slot":"z_probe","sources":[{"name":"Probe-X","variant_id":"probe-x","label":"Probe-X"}]}},"stack_presets":{"v24_sb":{"label":"2.4 + SB","base":"voron_2_4","addon_sources":["Synced-SB"],"default_selections":{"probe":"tap","extras":["skirts","panels"]}}}}"#;
    serde_json::from_str(raw).unwrap()
}

async fn setup_env() -> Env {
    let s = McpServer::seeded("").await;
    let dd = s._directory.to_str().unwrap().to_owned();
    let r101 = s._directory.join("repos/101");
    let dirs = [
        "User_Mods/EMU_Lite",
        "User_Mods/TPU_Feet",
        "PCB (recommended options)/EBB36",
        "PCB (recommended options)/SLB",
        "3 Lane",
        "5 Lane",
    ];
    for dir in dirs {
        std::fs::create_dir_all(r101.join(dir)).unwrap();
        std::fs::write(r101.join(dir).join("part.stl"), b"solid p\nendsolid p\n").unwrap();
    }
    for dir in ["repos/103", "repos/104"] {
        std::fs::create_dir_all(s._directory.join(dir)).unwrap();
    }
    let readme = concat!(
        "# EMU Kit\nCompatible controllers: EBB36, EBB42, or Solo Lane Board (SLB).\n",
        "Supports single lane, dual lane, or multi-lane expandable setups.\n",
        "Printer: Voron 2.4\nReplaces: stock_spool_holder.stl\nRequires: Klicky-Probe\n",
    );
    std::fs::write(r101.join("README.md"), readme).unwrap();
    let outside = s._directory.join("outside-escape.stl");
    std::fs::write(&outside, b"solid escape\nendsolid escape\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, r101.join("3 Lane/escape.stl")).unwrap();

    let reqs = [
        ("frame", "bracket.stl"),
        ("excluded_req", "excluded.stl"),
        ("drive", "gear.stl"),
        ("display", "btt_hdmi"),
    ];
    let (b1, b2) = (
        brief(1, Some(2), &reqs),
        brief(2, None, &[("frame", "bracket.stl")]),
    );
    let km1 = json!({"selections": {"toolhead": "sb", "extras": ["skirts", "panels"]}, "include": ["custom/*.stl"], "exclude": ["stock_probe.stl"]});
    let km4 = json!({"selections": {"probe": "Probe-X"}});
    let rf4 = json!({"primary": {"filament_color_id": "pla-black"}, "accent": {"filament_custom_hex": "#ff4400"}});
    let fb = json!([{"rating": "up", "plan_id": 4}, {"rating": "down", "plan_id": 3}]);
    let sql = format!(
        "UPDATE projects SET branch='release-v2', tag='V2.4r2' WHERE id=1;
         INSERT INTO projects(id,tenant_id,name,url,source_kind,source_type,branch,tag,local_path,last_synced_at,last_commit_sha) VALUES
           (101,'default','Synced-SB','https://github.com/example/sb','github','git','main','v1.2','{dd}/repos/101','{TS}','{SHA}'),
           (102,'default','Unsynced-Mod','https://github.com/example/unsynced','github','git','main',NULL,NULL,NULL,NULL),
           (103,'default','Unpinned-Mod','local://103','local','local','main',NULL,'{dd}/repos/103','{TS}',NULL),
           (104,'foreign','Foreign-Src','local://104','local','local','main',NULL,'{dd}/repos/104','{TS}','{SHA}');
         INSERT INTO build_profiles(tenant_id,id,name) VALUES ('default',3,'Briefless Build'),('default',4,'Ranked Example'),('default',5,'Extra Five'),('default',6,'Extra Six'),('default',7,'Extra Seven'),('default',8,'Extra Eight');
         INSERT INTO profile_layers(tenant_id,profile_id,layer_order,layer_type,project_id) VALUES ('default',1,0,'base',1),('default',1,1,'addon',101),('default',4,0,'base',1),('default',4,1,'addon',101);
         INSERT INTO plan_decisions(id,tenant_id,profile_id,created_at,actor,kind,action_type,params_json,label,summary,rationale,result_json) VALUES
           (1,'default',1,'2026-11-01T10:00:00.000Z','user','user_note',NULL,'{{}}','Keep PLA','Use black ASA for structural parts',NULL,NULL),
           (2,'foreign',2,'2026-11-01T10:00:00.000Z','user','user_note',NULL,'{{}}','Secret','Foreign secret note',NULL,NULL);
         INSERT INTO app_settings(tenant_id,key,value) VALUES ('default','build_planning.v1.1','{}'),('foreign','build_planning.v1.2','{}'),('default','kit_manifest_1','{}'),('default','kit_manifest_4','{}'),('default','role_filaments_4','{}'),('default','assistant_feedback','{}');
         INSERT INTO kit_catalogs(tenant_id,revision,catalog_json,updated_at) VALUES ('default',1,'{}','{TS}');",
        esc(b1), esc(b2), esc(km1), esc(km4), esc(rf4), esc(fb), esc(sample_catalog()),
    );
    execute(&s, &sql);
    let bearer = format!("Bearer {}", s.create_key().await.1);
    let h = session(&s, &bearer).await;
    Env { s, h }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn analysis_read_tools_require_auth_and_write_nothing() {
    let e = setup_env().await;
    let listed = e.s.tool_names(&super::reads::pairs(&e.h)).await;
    for tool in TOOLS {
        assert!(listed.iter().any(|n| n == tool), "missing {tool}");
        assert_eq!(e.s.unkeyed_call_status(&e.h, tool, json!({})).await, 401);
    }
    let db = e.s._directory.join("print-partner.db");
    let before = pp_testkit::mcp_planning::state(&db).unwrap();
    e.ok("get_kit_catalog", json!({})).await;
    e.ok("get_build_recipe", json!({ "plan_id": 1 })).await;
    e.ok("audit_build_coverage", json!({ "plan_id": 1 })).await;
    e.ok(
        "detect_build_decisions",
        json!({"source_name": "Synced-SB"}),
    )
    .await;
    let ex_a = json!({"exclude_plan_id": 1});
    let (ex, err) = call(&e.s, &e.h, "list_example_builds", ex_a).await;
    assert!(
        !err && before == pp_testkit::mcp_planning::state(&db).unwrap(),
        "{ex}"
    );
    let dir = std::fs::read_dir(e.s._directory.join("repos/101/3 Lane")).unwrap();
    assert_eq!(dir.count(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kit_catalog_and_build_recipe_behavior() {
    let e = setup_env().await;
    let (kc, gb) = ("get_kit_catalog", "get_build_recipe");
    let cat = e.ok(kc, json!({})).await;
    let sum = cat["summary"].as_str().unwrap();
    assert_eq!(
        cat["catalog"]["bases"]["voron_2_4"]["source_name"],
        "Fixture Source"
    );
    assert!(sum.contains("## Kit catalog (summarized)") && sum.contains("probe=tap"));
    assert!(sum.contains("extras=skirts, panels"));

    let big_bases: serde_json::Map<String, Value> = (0..80).map(|i| {
        let lbl = format!("Long Label {i} {}", "x".repeat(80));
        let v = json!({"label": lbl, "source_name": format!("P-{i}"), "compatible_addons": ["toolhead"]});
        (format!("base_{i:03}"), v)
    }).collect();
    let cats = json!({"toolhead": {"rule": "pick_one", "sources": []}});
    let big =
        json!({"version": 1, "bases": big_bases, "addon_categories": cats, "stack_presets": {}});
    let q2 = format!(
        "UPDATE kit_catalogs SET catalog_json='{}', revision=2 WHERE tenant_id='default';",
        esc(big)
    );
    e.sql(&q2);
    let cap_sum = e.ok(kc, json!({})).await["summary"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        cap_sum.chars().count() <= 6000 && cap_sum.ends_with("…[truncated]"),
        "{cap_sum}"
    );

    let q3 = format!(
        "UPDATE kit_catalogs SET catalog_json='{}', revision=3 WHERE tenant_id='default';",
        esc(sample_catalog())
    );
    e.sql(&q3);
    let r = e.ok(gb, json!({ "plan_id": 1 })).await;
    let (b, a) = (&r["base"], &r["addons"][0]);
    assert!(r["plan_id"] == 1 && r["plan_name"] == "Fixture Build");
    assert!(r["stack_preset"] == "v24_sb" && r["decision_count"] == 1);
    assert!(b["source_name"] == "Fixture Source" && b["tag"] == "V2.4r2");
    assert!(b["branch"] == "release-v2" && r["kit_selections"]["toolhead"] == "sb");
    assert!(a["source_name"] == "Synced-SB" && a["tag"] == "v1.2");
    assert!(r["include"] == json!(["custom/*.stl"]) && r["exclude"] == json!(["stock_probe.stl"]));
    let md = r["markdown"].as_str().unwrap();
    assert!(md.contains("Fixture Source @ V2.4r2") && md.contains("Synced-SB @ v1.2"));
    assert!(md.contains("`v24_sb`") && md.contains("Keep PLA"));

    for (args, c) in [
        (json!({}), "invalid_plan_id"),
        (json!({ "plan_id": 0 }), "invalid_plan_id"),
        (json!({ "plan_id": 2 }), "plan_not_found"),
        (json!({ "plan_id": 9999 }), "plan_not_found"),
    ] {
        e.err(gb, args, c).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_example_builds_exclusions_caps_settings_and_tenant_isolation() {
    let e = setup_env().await;
    let (lc, ex1) = ("list_example_builds", json!({ "exclude_plan_id": 1 }));
    let (text, err) = call(&e.s, &e.h, lc, ex1.clone()).await;
    assert!(
        !err && text.contains("### Example plan #4: Ranked Example"),
        "{text}"
    );
    assert!(text.contains("inferred_stack_preset=v24_sb") && text.contains("primary=pla-black"));
    assert!(text.contains("kit_selections={probe=Probe-X}") && !text.contains("#1:"));
    assert!(!text.contains("#2:") && !text.contains("#3:"));
    assert_eq!(text.matches("### Example plan #").count(), 5);
    assert!(text.chars().count() <= 4500 && text.find("#4:").unwrap() < text.find("#5:").unwrap());

    e.sql("UPDATE build_profiles SET name = 'Long Plan ' || id || ' ' || hex(randomblob(450)) WHERE id >= 4;");
    let (capped, err) = call(&e.s, &e.h, lc, ex1.clone()).await;
    assert!(!err && capped.chars().count() <= 4500 && capped.ends_with("…[truncated]"));

    let intg = json!([{"id": "ai-1", "type": "ai_assistant", "config": {"enabled": true, "use_other_builds_as_examples": false}}]);
    let iq = format!(
        "INSERT INTO app_settings(tenant_id,key,value) VALUES('default','integrations','{}');",
        esc(intg)
    );
    e.sql(&iq);
    assert_eq!(e.ok(lc, json!({})).await["disabled"], true);

    e.sql("DELETE FROM app_settings WHERE tenant_id='default' AND key='integrations'; DELETE FROM build_profiles WHERE tenant_id='default' AND id <> 1;");
    assert_eq!(e.ok(lc, ex1).await["examples"], json!([]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audit_build_coverage_and_detect_build_decisions() {
    let e = setup_env().await;
    let (abc, dbd) = ("audit_build_coverage", "detect_build_decisions");
    let audit = e.ok(abc, json!({ "plan_id": 1 })).await;
    let cov = &audit["coverage"];
    assert!(audit["plan_id"] == 1 && audit["draft_id"] == 2);
    assert!(cov[0]["represented"] == true && cov[0]["part_ids"] == json!([4]));
    assert!(cov[1]["represented"] == false && cov[2]["represented"] == true);
    assert_eq!(cov[2]["part_ids"], json!([6]));
    assert_eq!(audit["uncovered"], json!(["excluded_req", "display"]));

    let miss = e.ok(abc, json!({ "plan_id": 1, "draft_id": 9999 })).await;
    assert_eq!(
        miss["uncovered"],
        json!(["frame", "excluded_req", "drive", "display"])
    );

    let src = |n: &str| json!({ "source_name": n });
    let bad_url = json!({ "url": "https://github.com/example/unsynced" });
    for (t, args, c) in [
        (abc, json!({ "plan_id": 2 }), "plan_not_found"),
        (abc, json!({ "plan_id": 3 }), "no_planning_brief"),
        (abc, json!({ "plan_id": 0 }), "invalid_plan_id"),
        (dbd, bad_url, "invalid_input"),
        (dbd, json!({}), "invalid_input"),
        (dbd, src("Missing-Src"), "source_not_found"),
        (dbd, src("Foreign-Src"), "source_not_found"),
        (dbd, json!({ "source_id": 104 }), "source_not_found"),
        (dbd, src("Unsynced-Mod"), "source_not_synced"),
        (dbd, src("Unpinned-Mod"), "source_not_synced"),
    ] {
        e.err(t, args, c).await;
    }

    let args = json!({ "source_name": "Synced-SB", "user_constraints": "5 lane kit with EBB36" });
    let dec = e.ok(dbd, args).await;
    let sug = &dec["suggested_selections"];
    assert!(dec["origin"] == "local_synced_stls" && dec["source_id"] == 101);
    assert!(dec["pinned_revision"] == SHA && dec["total_stls"] == 6);
    assert!(sug["electronics_board"] == "ebb36" && sug["lane_count"] == "5");
    let raw_decs = dec["decisions"].as_array().unwrap();
    let ids: Vec<_> = raw_decs.iter().filter_map(|d| d["id"].as_str()).collect();
    for k in [
        "electronics_board",
        "lane_count",
        "user_mods",
        "pcb_recommended_options",
    ] {
        assert!(ids.contains(&k), "missing {k} in {ids:?}");
    }
    let banner = dec["banner"].as_str().unwrap();
    assert!(banner.contains("UNTRUSTED") && dec["first_decision_id"].is_string());
}
