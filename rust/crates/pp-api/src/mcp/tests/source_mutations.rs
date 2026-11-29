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
const TOOLS: [&str; 7] = [L, P, S, C, R, D, N];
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
