use super::create_build::{confirm, database, execute, json_call, pending};
use super::reads::{assert_needs_key, session};
use super::*;

const L: &str = "list_source_categories";
const P: &str = "preview_source_naming";
const S: &str = "propose_set_source_category";
const C: &str = "propose_create_source_category";
const R: &str = "propose_rename_source_category";
const D: &str = "propose_delete_source_category";
const N: &str = "propose_update_source_naming";
const A: &str = "propose_add_source";
const U: &str = "propose_update_source";
const G: &str = "set_source_git_ref";
const M: &str = "propose_source_mapping";
const TOOLS: [&str; 11] = [L, P, S, C, R, D, N, A, U, G, M];
const SEED: &str = "
INSERT INTO app_settings(tenant_id, key, value) VALUES
  ('default', 'source_categories', '[\"Printers\",\"Printers/Frame\",\"Mods\"]'),
  ('foreign', 'source_categories', '[\"ForeignOnly\"]');
INSERT INTO projects(id, tenant_id, name, url, source_kind, source_type, role, metadata_json) VALUES
  (101, 'default', 'Voron-Trident', 'https://github.com/example/trident', 'github', 'git', 'base', '{\"category\":\"Printers/Frame\",\"naming\":{\"use_defaults\":false,\"override\":{\"quantity\":{\"default\":3}}}}'),
  (102, 'default', 'StealthBurner', 'https://github.com/example/sb', 'github', 'git', 'addon', '{\"category\":\"Mods\"}'),
  (103, 'default', 'Unfiled-Kit', 'https://github.com/example/unfiled', 'github', 'git', 'unassigned', '{\"category\":\"\"}'),
  (104, 'foreign', 'Foreign-Kit', 'https://github.com/foreign/kit', 'github', 'git', 'base', '{\"category\":\"ForeignOnly\"}');
";

struct Ctx {
    s: McpServer,
    h: Vec<(String, String)>,
}
impl Ctx {
    async fn new() -> Self {
        let s = McpServer::seeded(SEED).await;
        let h = session(&s, &format!("Bearer {}", s.create_key().await.1)).await;
        Self { s, h }
    }
    fn db(&self) -> (String, Vec<(i64, Option<String>)>) {
        let c = database(&self.s);
        let q =
            "SELECT value FROM app_settings WHERE tenant_id='default' AND key='source_categories'";
        let cats = c.query_row(q, [], |r| r.get(0)).unwrap();
        let q2 = "SELECT id, metadata_json FROM projects WHERE tenant_id='default' ORDER BY id";
        let mut st = c.prepare(q2).unwrap();
        let rows: Result<Vec<_>, _> = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect();
        (cats, rows.unwrap())
    }
    async fn ok(&self, t: &str, a: Value) -> Value {
        let (v, err) = json_call(&self.s, &self.h, t, a).await;
        assert!(!err, "{t}: {v}");
        v
    }
    async fn err(&self, t: &str, a: Value, code: &str) {
        let (v, err) = json_call(&self.s, &self.h, t, a).await;
        assert!(err && v["code"] == code, "{t} expected {code}, got {v}");
    }
    async fn conf(&self, v: &Value) -> Value {
        let id = v["action"]["id"].as_str().unwrap();
        let (r, err) = confirm(&self.s, &self.h, id).await;
        assert!(!err, "confirm {id}: {r}");
        r
    }
    async fn cerr(&self, v: &Value, code: &str) {
        let id = v["action"]["id"].as_str().unwrap();
        let (r, err) = confirm(&self.s, &self.h, id).await;
        assert!(
            err && r["code"] == code,
            "confirm {id} expected {code}: {r}"
        );
    }
    async fn cat_src(&self, path: &str, count: u64) {
        let cats = self.ok(L, json!({})).await;
        let row = cats["categories"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["path"] == path)
            .unwrap();
        assert_eq!(row["sources"], count, "{path}: {row}");
    }
    async fn apply(&self, t: &str, a: Value) -> Value {
        let p = self.ok(t, a).await;
        assert_eq!(p["status"], "proposed", "{t}: {p}");
        self.conf(&p).await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn browser_applies_source_category_proposal() {
    let c = Ctx::new().await;
    let proposal = c.ok(C, json!({"name":"Fixtures"})).await;
    let id = proposal["action"]["id"].as_str().unwrap();
    let (status, result) =
        super::session_keys::ui(&c.s, axum::http::Method::POST, &format!("/{id}/apply")).await;
    assert_eq!((status, result), (200, json!("applied")));
    c.cat_src("Fixtures", 0).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn source_sync_enqueues_only_after_browser_apply() {
    let c = Ctx::new().await;
    let jobs = || {
        database(&c.s)
            .query_row(
                "SELECT count(*) FROM durable_jobs WHERE kind='sync'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
    };
    let proposal = c.ok("start_sync", json!({"source_id":101})).await;
    assert_eq!(proposal["status"], "proposed");
    assert_eq!(proposal["action"]["params"]["project_ids"], json!([101]));
    assert_eq!(jobs(), 0);
    let id = proposal["action"]["id"].as_str().unwrap();
    let (status, body) =
        super::session_keys::ui(&c.s, axum::http::Method::POST, &format!("/{id}/apply")).await;
    assert_eq!((status, body), (200, json!("applied")));
    assert_eq!(jobs(), 1);
    let (status, _) =
        super::session_keys::ui(&c.s, axum::http::Method::POST, &format!("/{id}/apply")).await;
    assert_eq!(status, 409);
    assert_eq!(jobs(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn source_category_tools_list_auth_read_and_preview() {
    let c = Ctx::new().await;
    for t in TOOLS {
        assert_needs_key(&c.s, t, json!({})).await;
    }
    let hdrs: Vec<_> = c.h.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let names = c.s.tool_names(&hdrs).await;
    assert!(TOOLS.iter().all(|t| names.iter().any(|n| n == t)));
    let req = json!({"jsonrpc":"2.0","id":2,"method":"tools/list"});
    let (st, body, _) = c.s.post("/api/v1/mcp", &hdrs, &req).await;
    let tools = rpc(&body)["result"]["tools"].as_array().unwrap().clone();
    let p_schema = &tools.iter().find(|t| t["name"] == P).unwrap()["inputSchema"];
    assert!(st == 200 && p_schema["required"] == json!(["paths"]));

    let before = c.db();
    let cats = c.ok(L, json!({})).await;
    let (r0, r1) = (&cats["categories"][0], &cats["categories"][1]);
    assert!(cats["separator"] == "/" && cats["uncategorized_sources"].as_u64().unwrap() >= 1);
    assert!(r0["path"] == "Printers" && r0["sources"] == 0);
    assert!(r0["sources_including_subcategories"] == 1 && r1["path"] == "Printers/Frame");
    assert!(r1["parent"] == "Printers" && r1["depth"] == 1 && r1["sources"] == 1);
    assert_eq!(cats["tree"][0]["children"][0]["path"], "Printers/Frame");

    let paths = json!(["parts/[a]_bracket_x4.stl", "parts/frame.stl"]);
    let gp = &c.ok(P, json!({"paths": paths})).await["results"];
    assert!(gp[0]["role"] == "accent" && gp[0]["quantity"] == 4 && gp[1]["quantity"] == 1);
    let sp = c.ok(P, json!({"source_id": 101, "paths": paths})).await;
    assert!(sp["results"][1]["quantity"] == 3 && sp["effective"]["quantity"]["default"] == 3);
    let fp = c.ok(P, json!({"source_id": 104, "paths": paths})).await;
    assert_eq!(fp["results"][1]["quantity"], 1);
    let ov = json!({"source_id":101,"paths":["parts/plate_qty5.stl"],"profile":{"quantity":{"regex":"_qty([0-9]+)\\.stl$","default":9}}});
    let op = c.ok(P, ov).await;
    assert!(op["results"][0]["quantity"] == 5 && op["effective"]["quantity"]["default"] == 9);
    let empty_p = c.ok(P, json!({"paths":[null,42]})).await;
    assert_eq!(empty_p["results"], json!([]));

    let bad_re = json!({"paths":["a.stl"],"profile":{"quantity":{"regex":"["}}});
    let bad_k = json!({"paths":["a.stl"],"profile":{"unknown":true}});
    for a in [json!({}), json!({"paths":[]}), bad_re, bad_k] {
        c.err(P, a, "invalid_input").await;
    }

    assert_eq!(c.db(), before);
    assert!(pending(&c.s, &c.h).await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn category_and_naming_proposals_stage_before_confirm_and_apply_atomically() {
    let c = Ctx::new().await;
    let before = c.db();
    let (ii, sn, cn) = ("invalid_input", "source_not_found", "category_not_found");
    for (t, a, code) in [
        (C, json!({"path":"printers/frame"}), "name_taken"),
        (C, json!({"path":"   "}), "blank_name"),
        (C, json!({"path":"a/b/c/d/e/f/g/h/i/j"}), ii),
        (S, json!({"source_id":104,"category":"Mods"}), sn),
        (
            S,
            json!({"source_name":"Voron Trident","category":"Missing"}),
            cn,
        ),
        (R, json!({"path":"Printers","new_name":"Bad/Name"}), ii),
        (
            R,
            json!({"path":"Printers","new_parent":"Printers/Frame"}),
            ii,
        ),
        (R, json!({"path":"Nope","new_name":"X"}), cn),
        (
            D,
            json!({"path":"Printers","reassign_to":"Printers/Frame"}),
            ii,
        ),
        (N, json!({"source_id":102}), ii),
        (N, json!({"source_id":104,"use_defaults":true}), sn),
    ] {
        c.err(t, a, code).await;
    }

    let cp = c.ok(C, json!({"parent":"Hotends","name":"HighFlow"})).await;
    let exp = [
        "Printers",
        "Printers/Frame",
        "Mods",
        "Hotends",
        "Hotends/HighFlow",
    ];
    assert!(cp["resulting_categories"] == json!(exp) && c.db() == before);
    assert_eq!(c.conf(&cp).await["result"]["path"], "Hotends/HighFlow");

    assert_eq!(
        c.ok(S, json!({"source_id":101,"category":"printers/frame"}))
            .await["status"],
        "unchanged"
    );
    let after_c = c.db();
    let sp = c
        .ok(
            S,
            json!({"source_name":"Voron Trident","category":"Hotends/HighFlow"}),
        )
        .await;
    assert_eq!(c.db(), after_c);
    let sr = c.conf(&sp).await;
    assert!(
        sr["result"]["category"] == "Hotends/HighFlow"
            && sr["result"]["source"]["naming_use_defaults"] == false
    );

    let clr = c.apply(S, json!({"source_id":101,"category":""})).await;
    assert!(clr["result"]["category"].is_null() && clr["result"]["source"]["category"].is_null());
    c.apply(S, json!({"source_id":101,"category":"Printers/Frame"}))
        .await;

    let ren = c
        .apply(R, json!({"path":"Printers","new_name":"Machines"}))
        .await;
    assert_eq!(
        ren["result"]["renamed"],
        json!({"Printers":"Machines","Printers/Frame":"Machines/Frame"})
    );
    c.cat_src("Machines/Frame", 1).await;

    let del = c
        .apply(D, json!({"path":"Machines","reassign_to":"Mods"}))
        .await;
    assert_eq!(del["result"]["deleted"], "Machines");
    c.cat_src("Mods", 2).await;

    let args = json!({"source_name":"StealthBurner","profile":{"quantity":{"default":6},"slug":{"strip_markers":false}}});
    let nr = c.apply(N, args).await;
    let nr_res = &nr["result"];
    assert!(nr_res["source_id"] == 102 && nr_res["naming"]["use_defaults"] == false);
    assert_eq!(nr_res["naming"]["effective"]["quantity"]["default"], 6);
    let pv = c
        .ok(P, json!({"source_id":102,"paths":["[a]_hood.stl"]}))
        .await;
    assert!(pv["results"][0]["quantity"] == 6 && pv["results"][0]["part_slug"] == "[a]_hood");
    let reset = c
        .apply(N, json!({"source_id":102,"use_defaults":true}))
        .await;
    assert_eq!(reset["result"]["naming"]["use_defaults"], true);

    let before_dis = c.db();
    let dp = c.ok(C, json!({"path":"ShouldNotExist"})).await;
    c.ok(
        "dismiss_proposed_action",
        json!({"action_id": dp["action"]["id"]}),
    )
    .await;
    c.cerr(&dp, "already_dismissed").await;
    assert_eq!(c.db(), before_dis);

    let sp2 = c.ok(S, json!({"source_id":103,"category":"Mods"})).await;
    execute(&c.s, "DELETE FROM projects WHERE id=103");
    c.cerr(&sp2, "source_not_found").await;
    assert_eq!(pending(&c.s, &c.h).await.len(), 1);
}

fn projects_snapshot(s: &McpServer) -> Vec<String> {
    let c = database(s);
    let mut st = c.prepare("SELECT json_object('id',id,'name',name,'url',url,'branch',branch,'tag',tag,'kind',source_kind,'type',source_type,'role',role,'meta',metadata_json) FROM projects WHERE tenant_id='default' ORDER BY id").unwrap();
    st.query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn source_add_update_git_ref_and_mapping_schemas_auth_and_validation() {
    let c = Ctx::new().await;
    execute(
        &c.s,
        "INSERT INTO build_profiles(id,tenant_id,name) VALUES (50,'default','S2a Default Build'),(51,'foreign','S2a Foreign Build');",
    );
    for t in [A, U, G, M] {
        assert_needs_key(&c.s, t, json!({})).await;
    }
    let hdrs: Vec<_> = c.h.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let (st, body, _) =
        c.s.post(
            "/api/v1/mcp",
            &hdrs,
            &json!({"jsonrpc":"2.0","id":3,"method":"tools/list"}),
        )
        .await;
    assert_eq!(st, 200, "{body}");
    let tools = rpc(&body)["result"]["tools"].as_array().unwrap().clone();
    let schema = |n: &str| tools.iter().find(|t| t["name"] == n).unwrap()["inputSchema"].clone();
    for (t, r) in [
        (A, vec!["name"]),
        (U, vec!["patch"]),
        (G, vec!["source_name"]),
        // GRE-476: the handler takes source_id in place of source_name.
        (M, vec!["category"]),
    ] {
        assert_eq!(schema(t)["required"], json!(r));
    }
    assert_eq!(
        schema(A)["properties"]["source_kind"]["enum"],
        json!(["github", "printables", "makerworld", "local"])
    );

    let before = projects_snapshot(&c.s);
    for case in concat!(
        r#"A|invalid_proposal_arguments|{};A|blank_name|{"name":"  "};A|invalid_proposal_arguments|{"name":"X","source_kind":"svn"};A|invalid_proposal_arguments|{"name":"X","source_kind":"local","local_path":"/tmp/x"};"#,
        r#"A|invalid_url|{"name":"X","source_kind":"printables"};A|invalid_url|{"name":"X","source_kind":"makerworld"};A|invalid_url|{"name":"X","url":"not a url"};A|invalid_url|{"name":"X","url":"javascript:alert(1)"};"#,
        r#"A|invalid_url|{"name":"X","url":"https://store.example.com/item"};A|invalid_url|{"name":"X","source_kind":"local","url":"https://store.example.com/item"};A|invalid_url|{"name":"X","source_kind":"printables","url":"https://makerworld.com/en/1"};A|invalid_url|{"name":"X","url":"https://github.com/onlyowner"};"#,
        r#"A|name_taken|{"name":"voron trident","url":"https://github.com/other/repo"};A|name_taken|{"name":"X","url":"git@github.com:Example/Trident.git"};A|invalid_plan_id|{"name":"X","plan_id":0};A|invalid_proposal_arguments|{"name":"X","plan_id":"50"};A|plan_not_found|{"name":"X","plan_id":51};"#,
        r#"U|source_not_found|{"source_id":104,"patch":{"role":"addon"}};U|invalid_proposal_arguments|{"source_id":101};U|invalid_input|{"source_id":101,"patch":{}};U|invalid_proposal_arguments|{"source_id":101,"patch":{"unknown":1}};U|invalid_proposal_arguments|{"source_id":101,"patch":{"local_path":"/tmp/x"}};"#,
        r#"U|blank_name|{"source_id":101,"patch":{"name":"  "}};U|name_taken|{"source_id":101,"patch":{"name":"stealthburner"}};U|invalid_url|{"source_id":101,"patch":{"url":"not-a-url"}};U|invalid_proposal_arguments|{"source_id":101,"patch":{"tag":123}};U|invalid_proposal_arguments|{"source_id":101,"patch":{"metadata":"bad"}};U|invalid_proposal_arguments|{"source_id":101,"patch":{"metadata_version":-1}};"#,
        r#"G|invalid_input|{"source_id":101};G|invalid_input|{"source_id":101,"tag":"  ","branch":""};G|source_not_found|{"source_name":"Foreign-Kit","tag":"v1"};G|invalid_plan_id|{"source_id":101,"tag":"v1","plan_id":0};G|plan_not_found|{"source_id":101,"tag":"v1","plan_id":51};"#,
        r#"M|invalid_proposal_arguments|{"source_id":102};M|invalid_input|{"source_id":102,"category":"///"};M|source_not_found|{"source_name":"Foreign-Kit","category":"Mods"};M|invalid_proposal_arguments|{"source_id":102,"category":"Mods","option_groups":"bad"};M|invalid_proposal_arguments|{"source_id":102,"category":"Mods","option_groups":{"g":["a","a"]}};M|invalid_plan_id|{"source_id":102,"category":"Mods","option_groups":{"g":"v"}};M|plan_not_found|{"source_id":102,"category":"Mods","plan_id":51}"#,
    ).split(';') {
        let mut p = case.splitn(3, '|');
        let tool = match p.next().unwrap() { "A" => A, "U" => U, "G" => G, _ => M };
        c.err(tool, serde_json::from_str(p.nth(1).unwrap()).unwrap(), case.split('|').nth(1).unwrap()).await;
    }

    assert_eq!(projects_snapshot(&c.s), before);
    assert!(pending(&c.s, &c.h).await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn source_add_update_git_ref_and_mapping_propose_confirm_idempotent_and_stale() {
    let c = Ctx::new().await;
    let src105 = c.s._directory.join("repos/105");
    std::fs::create_dir_all(&src105).unwrap();
    let yaml = "option_groups:\n  mount:\n    rule: pick_one\n    variants:\n      - id: afterburner\n        parts: [ab.stl]\n      - id: stealthburner\n        parts: [sb.stl]\n  extras:\n    rule: pick_any\n    max: 2\n    variants:\n      - id: led\n        parts: [led.stl]\n      - id: adxl\n        parts: [adxl.stl]\n";
    for (f, b) in [
        ("print-partner.manifest.yaml", yaml.as_bytes()),
        ("ab.stl", b"solid a\nendsolid a\n".as_slice()),
        ("sb.stl", b"solid s\nendsolid s\n".as_slice()),
    ] {
        std::fs::write(src105.join(f), b).unwrap();
    }
    let s105 = src105.to_string_lossy().replace('\'', "''");
    execute(
        &c.s,
        &format!(
            "INSERT INTO projects(id,tenant_id,name,url,source_kind,source_type,role,local_path,last_synced_at,metadata_json) VALUES (105,'default','Mount-Base','https://github.com/example/mount','github','git','base','{s105}','2026-11-01T00:00:00.000Z','{{\"category\":\"Printers\"}}'); INSERT INTO build_profiles(id,tenant_id,name) VALUES (50,'default','S2a SB Build'); INSERT INTO profile_layers(id,tenant_id,profile_id,layer_order,layer_type,project_id) VALUES (500,'default',50,0,'base',105); INSERT INTO app_settings(tenant_id,key,value) VALUES ('default','kit_manifest_50','{{\"exclude\":[\"keep.stl\"],\"selections\":{{\"mount\":\"afterburner\"}}}}');"
        ),
    );

    let snap = projects_snapshot(&c.s);
    let add_p = c.ok(A, json!({"name":"A4Tv2","url":"https://github.com/DW-Tas/A4Tv2/tree/release-2","source_kind":"github","tag":"v2.0","role":"base","plan_id":50})).await;
    assert_eq!(add_p["status"], "proposed");
    assert_eq!(add_p["action"]["plan_id"], 50);
    assert_eq!(projects_snapshot(&c.s), snap);
    let add_stale = c
        .ok(
            A,
            json!({"name":"a4t v2","url":"https://github.com/other/fork"}),
        )
        .await;
    let ar = &c.conf(&add_p).await["result"];
    let asrc = &ar["source"];
    assert!(ar["needs_sync"] == true && ar["source_name"] == "A4Tv2");
    assert!(
        asrc["url"] == "https://github.com/DW-Tas/A4Tv2"
            && asrc["branch"] == "release-2"
            && asrc["tag"] == "v2.0"
    );
    c.cerr(&add_p, "already_applied").await;
    c.cerr(&add_stale, "name_taken").await;
    let ls = &c
        .apply(A, json!({"name":"LocalUpload","source_kind":"local"}))
        .await["result"]["source"];
    assert!(ls["source_kind"] == "local" && ls["source_type"] == "local");

    let snap = projects_snapshot(&c.s);
    let upd_p = c.ok(U, json!({"source_name":"Unfiled-Kit","patch":{"name":"Filed-Kit","url":"https://github.com/example/filed","branch":"dev","tag":"v1.0","role":"addon","metadata":{"category":"Mods"}}})).await;
    assert_eq!(projects_snapshot(&c.s), snap);
    let ur = &c.conf(&upd_p).await["result"];
    let us = &ur["source"];
    assert!(ur["previous_source"]["name"] == "Unfiled-Kit" && us["name"] == "Filed-Kit");
    assert!(us["branch"] == "dev" && us["tag"] == "v1.0" && us["category"] == "Mods");
    assert!(
        c.apply(U, json!({"source_id":103,"patch":{"tag":null}}))
            .await["result"]["source"]["tag"]
            .is_null()
    );

    let snap = projects_snapshot(&c.s);
    let ref_p = c
        .ok(
            G,
            json!({"source_name":"Voron-Trident","branch":"main-v2","tag":"v2.4","plan_id":50}),
        )
        .await;
    assert_eq!(projects_snapshot(&c.s), snap);
    let rr = &c.conf(&ref_p).await["result"];
    let rs = &rr["source"];
    assert!(
        rr["needs_sync"] == true
            && rs["branch"] == "main-v2"
            && rs["tag"] == "v2.4"
            && rs["metadata"]["sync_required"] == true
    );
    let ts = &c
        .apply(G, json!({"source_name":"Voron-Trident","tag":"v2.5"}))
        .await["result"]["source"];
    assert!(ts["branch"] == "main-v2" && ts["tag"] == "v2.5");
    let bp = c
        .ok(G, json!({"source_name":"Voron-Trident","branch":"next"}))
        .await;
    assert!(
        bp["action"]["summary"]
            .as_str()
            .unwrap()
            .contains("Clear any existing tag.")
    );
    let applied = c.conf(&bp).await;
    assert_eq!(applied["result"]["source"]["branch"], "next");
    assert_eq!(applied["result"]["source"]["tag"], Value::Null);

    c.err(M, json!({"source_name":"StealthBurner","category":"Toolheads","plan_id":50,"option_groups":{"mount":"nonexistent"}}), "invalid_input").await;
    c.err(M, json!({"source_name":"StealthBurner","category":"Toolheads","plan_id":50,"option_groups":{"mount":[]}}), "invalid_input").await;
    let map_p = c.ok(M, json!({"source_name":"StealthBurner","category":"Toolheads","plan_id":50,"option_groups":{"mount":"stealthburner","extras":["led"]},"rationale":"Select StealthBurner with LED."})).await;
    let mr = &c.conf(&map_p).await["result"];
    assert!(
        map_p["action"]["summary"] == "Select StealthBurner with LED."
            && mr["source"]["category"] == "Toolheads"
            && mr["option_groups"] == json!({"mount":"stealthburner","extras":["led"]})
    );
    let kit_raw: String = database(&c.s)
        .query_row(
            "SELECT value FROM app_settings WHERE tenant_id='default' AND key='kit_manifest_50'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let kv: Value = serde_json::from_str(&kit_raw).unwrap();
    assert!(
        kv["exclude"] == json!(["keep.stl"])
            && kv["selections"] == json!({"mount":"stealthburner","extras":["led"]})
    );

    let stale_src = c.ok(G, json!({"source_name":"Filed-Kit","tag":"v9"})).await;
    execute(&c.s, "DELETE FROM projects WHERE id=103");
    c.cerr(&stale_src, "source_not_found").await;

    let stale_plan = c.ok(M, json!({"source_name":"StealthBurner","category":"Toolheads","plan_id":50,"option_groups":{"extras":[]}})).await;
    execute(&c.s, "DELETE FROM build_profiles WHERE id=50");
    c.cerr(&stale_plan, "plan_not_found").await;
}

/// GRE-480: one repository can back several named Sources when each pins a
/// different ref. A second Source at the same repository and ref is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn source_mutations_add_source_pins_one_repo_at_distinct_refs() {
    let c = Ctx::new().await;
    // Voron-Trident (101) pins example/trident at the default `main`.
    for (args, code) in [
        (
            json!({"name":"Trident-Main","url":"https://github.com/example/trident"}),
            "name_taken",
        ),
        (
            json!({"name":"Trident-Main","url":"https://github.com/Example/Trident.git","branch":" main "}),
            "name_taken",
        ),
        (
            json!({"name":"Trident-Main","url":"https://github.com/example/trident/tree/main"}),
            "name_taken",
        ),
        (
            json!({"name":"voron trident","url":"https://github.com/example/trident","tag":"v9"}),
            "name_taken",
        ),
    ] {
        let (v, err) = json_call(&c.s, &c.h, A, args.clone()).await;
        assert!(err && v["code"] == code, "{args}: {v}");
        assert!(v["hint"].as_str().unwrap().contains("tag or branch"), "{v}");
    }

    let tagged = c
        .apply(
            A,
            json!({"name":"Trident-v2","url":"git@github.com:Example/Trident.git","tag":"v2.0"}),
        )
        .await;
    let t = &tagged["result"]["source"];
    assert!(
        t["url"] == "https://github.com/Example/Trident" && t["tag"] == "v2.0",
        "{t}"
    );
    let branched = c
        .apply(A, json!({"name":"Trident-RevD","url":"https://github.com/example/trident","branch":"rev-d"}))
        .await;
    assert_eq!(branched["result"]["source"]["branch"], "rev-d");
    let tree = c
        .apply(
            A,
            json!({"name":"Trident-RevE","url":"https://github.com/example/trident/tree/rev-e"}),
        )
        .await;
    let e = &tree["result"]["source"];
    assert!(
        e["url"] == "https://github.com/example/trident" && e["branch"] == "rev-e",
        "{e}"
    );

    // Each pinned ref is now taken, whatever spelling names it.
    c.err(
        A,
        json!({"name":"Dup-Tag","url":"https://github.com/example/trident","tag":"v2.0"}),
        "name_taken",
    )
    .await;
    c.err(
        A,
        json!({"name":"Dup-Tree","url":"https://github.com/example/trident/tree/rev-d"}),
        "name_taken",
    )
    .await;
    c.err(
        A,
        json!({"name":"Dup-Branch","url":"https://github.com/example/trident","branch":"rev-e"}),
        "name_taken",
    )
    .await;

    // Two pending proposals race for the same repository and ref: the
    // second confirm is refused as stale and creates nothing.
    let first = c
        .ok(
            A,
            json!({"name":"Trident-v3","url":"https://github.com/example/trident","tag":"v3"}),
        )
        .await;
    let second = c
        .ok(
            A,
            json!({"name":"Trident-v3b","url":"https://github.com/example/trident/","tag":"v3"}),
        )
        .await;
    c.conf(&first).await;
    let before = projects_snapshot(&c.s);
    c.cerr(&second, "name_taken").await;
    assert_eq!(projects_snapshot(&c.s), before);
    let pinned: Vec<(String, String, Option<String>)> = {
        let db = database(&c.s);
        let mut st = db
            .prepare("SELECT name, branch, tag FROM projects WHERE tenant_id='default' AND lower(url) LIKE 'https://github.com/example/trident%' ORDER BY id")
            .unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    let names: Vec<_> = pinned.iter().map(|p| p.0.as_str()).collect();
    assert_eq!(
        names,
        [
            "Voron-Trident",
            "Trident-v2",
            "Trident-RevD",
            "Trident-RevE",
            "Trident-v3"
        ]
    );
}
