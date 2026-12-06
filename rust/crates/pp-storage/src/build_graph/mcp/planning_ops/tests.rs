use super::*;
use crate::{
    Limits, WriterOwner,
    auth::{AuthFailure, FirstUserTenant, Outcome, Request as AuthReq, Secret},
    build_graph::{
        BuildCommand, BuildOutcome,
        create_with_brief::tests::{Fixture as Created, IDLE, read_stored_brief, seeded_voron},
        mcp::{Request as McpRequest, decision_fingerprint},
    },
    write::test_support::{ACCOUNT_POLICY, WAIT, account_with_key, seed_setting},
};
use AddChecklistItemsError as ACE;
use ChecklistCategory as CC;
use DifferenceResolution as DR;
use ResolveDifferencesError as RDE;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

fn setup() -> (Created, PositiveId) {
    let c = Created::new();
    let b = seeded_voron(&c);
    (c, b)
}

fn bkey(b: PositiveId) -> String {
    format!("build_planning.v1.{}", b.get())
}

fn item(id: Option<&str>, title: &str, detail: Option<&str>, cat: CC) -> ChecklistItemInput {
    ChecklistItemInput {
        id: id.map(str::to_owned),
        title: title.into(),
        detail: detail.map(str::to_owned),
        category: cat,
        required: true,
        completed: false,
    }
}

fn res_in(g: &str, res: DR, rat: &str, cust: Option<&str>) -> ResolveDifferenceInput {
    ResolveDifferenceInput {
        group_id: g.into(),
        resolution: res,
        rationale: rat.into(),
        custom_resolution: cust.map(str::to_owned),
    }
}

fn do_res(
    c: &Created,
    b: PositiveId,
    inp: ResolveDifferenceInput,
) -> Result<ResolvedDifferences, RDE> {
    c.client
        .resolve_differences(c.session(), b, inp, &IDLE, WAIT)
}

fn do_add(
    c: &Created,
    b: PositiveId,
    items: Vec<ChecklistItemInput>,
) -> Result<AddedChecklistItems, ACE> {
    c.client
        .add_checklist_items(c.session(), b, items, &IDLE, WAIT)
}

fn seed_diff(c: &Created, b: PositiveId) -> Value {
    let mut brief = read_stored_brief(&c.owner, &bkey(b));
    brief["draft_id"] = json!(7);
    brief["updated_at"] = json!("2020-01-01T00:00:00.000Z");
    brief["differences"] = json!([
        {"id": "d1", "group_id": "group-brackets", "family": "brackets", "kind": "changed", "source_a": "Base", "source_b": "Overlay", "path_a": "brackets/mount.stl", "path_b": "brackets/mount.stl", "detail": "diff"},
        {"id": "d2", "group_id": "group-brackets", "family": "brackets", "kind": "added", "source_a": "Base", "source_b": "Overlay", "path_b": "brackets/spacer.stl", "detail": "added"}
    ]);
    seed_setting(&c.owner, &bkey(b), &brief.to_string());
    brief
}

fn data_dir(c: &Created) -> std::path::PathBuf {
    c.owner.lease.as_ref().unwrap().data_dir().to_path_buf()
}

fn dir_snap(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let (mut files, mut pending) = (BTreeMap::new(), vec![root.to_path_buf()]);
    while let Some(dir) = pending.pop() {
        for e in std::fs::read_dir(&dir).unwrap().map(Result::unwrap) {
            let p = e.path();
            if dir == root
                && e.file_name()
                    .to_string_lossy()
                    .starts_with("print-partner.db")
            {
                continue;
            }
            if e.file_type().unwrap().is_dir() {
                pending.push(p);
            } else if e.file_type().unwrap().is_file() {
                let rel = p.strip_prefix(root).unwrap().to_string_lossy().into_owned();
                files.insert(rel, std::fs::read(&p).unwrap());
            }
        }
    }
    files
}

fn mcp(c: &Created, build: i64, tool: &str, p: Value, act: Option<Value>) -> Value {
    let req = McpRequest::new(build, tool.into(), p, act);
    let out = c
        .client
        .execute(
            c.session(),
            BuildCommand::Mcp(req),
            Arc::new(AtomicBool::new(false)),
            WAIT,
        )
        .unwrap();
    let BuildOutcome::Mcp(v) = out else {
        panic!("expected MCP outcome")
    };
    v
}

fn add_decision(
    db: &Connection,
    tenant: &str,
    plan: i64,
    kind: &str,
    act: Option<&str>,
    p: Value,
    sum: &str,
) {
    db.execute(
        "INSERT INTO plan_decisions(tenant_id,profile_id,created_at,actor,kind,action_type,params_json,label,summary) \
         VALUES(?1,?2,'2026-11-01T00:00:00.000Z','user',?3,?4,?5,'L',?6)",
        params![tenant, plan, kind, act, p.to_string(), sum],
    ).unwrap();
}

fn second_account_key(owner: &WriterOwner) -> (String, Secret) {
    let auth = owner.auth(FirstUserTenant::NewUser);
    let submit = |r| {
        auth.submit(r, Default::default(), WAIT)
            .unwrap()
            .recv()
            .unwrap()
            .unwrap()
    };
    let Outcome::Session { user, token } = submit(AuthReq::Register {
        email: "other@example.com".into(),
        display_name: "Other".into(),
        password: Secret::new("correct-horse".into()),
    }) else {
        panic!("reg b")
    };
    let Outcome::KeyCreated { key, .. } = submit(AuthReq::CreateKey {
        session: Secret::new(token.expose().to_owned()),
    }) else {
        panic!("key b")
    };
    (user.tenant_id, key)
}

#[test]
fn resolve_differences_updates_resolutions_clears_draft_id_and_writes_no_disk_files() {
    let (c, b) = setup();
    let before = seed_diff(&c, b);
    let (data, files) = (data_dir(&c), dir_snap(&data_dir(&c)));

    c.client
        .check_resolve_differences(c.session(), b, " group-brackets ", " Prefer base ", WAIT)
        .unwrap();
    assert_eq!(read_stored_brief(&c.owner, &bkey(b)), before);

    let inp = res_in(" group-brackets ", DR::ChooseSourceA, " Prefer base ", None);
    let out = do_res(&c, b, inp).unwrap();
    assert_eq!(
        (out.group_id.as_str(), out.affected_entries),
        ("group-brackets", 2)
    );

    let after = read_stored_brief(&c.owner, &bkey(b));
    assert!(after.get("draft_id").is_none());
    assert_ne!(after["updated_at"], before["updated_at"]);
    assert!(!after.to_string().contains("null"));
    let res = &after["resolutions"]["group-brackets"];
    assert_eq!(
        (&res["resolution"], &res["rationale"]),
        (&json!("choose_source_a"), &json!("Prefer base"))
    );
    assert!(res["resolved_at"].as_str().is_some_and(|s| !s.is_empty()));
    assert_eq!(dir_snap(&data), files);
}

#[test]
fn resolve_differences_hydrates_synced_source_trees() {
    let (c, b) = setup();
    let data = data_dir(&c);
    let (base_dir, ov_dir) = (data.join("repos/10"), data.join("repos/11"));
    for (d, bytes) in [
        (&base_dir, b"base-stl".as_slice()),
        (&ov_dir, b"overlay-stl"),
    ] {
        std::fs::create_dir_all(d.join("gantry")).unwrap();
        std::fs::write(d.join("gantry/idler.stl"), bytes).unwrap();
    }
    c.database().execute(
        "INSERT INTO projects(id,tenant_id,name,url,source_type,branch,local_path,last_synced_at,last_commit_sha) \
         VALUES(10,'default','Base','','local','main',?1,'2026-11-01T00:00:00.000Z','rev-a'),\
               (11,'default','Overlay','','local','main',?2,'2026-11-01T00:00:00.000Z','rev-b')",
        params![base_dir.to_str().unwrap(), ov_dir.to_str().unwrap()],
    ).unwrap();

    let mut brief = read_stored_brief(&c.owner, &bkey(b));
    brief["evidence"] = json!([
        {"id": "ev-base", "url": "printpartner:source:10", "normalized_url": "printpartner:source:10", "kind": "canonical_design", "source_id": 10, "source_role": "structural_base"},
        {"id": "ev-overlay", "url": "printpartner:source:11", "normalized_url": "printpartner:source:11", "kind": "vendor_overlay", "source_id": 11, "source_role": "overlay"}
    ]);
    brief["draft_id"] = json!(9);
    seed_setting(&c.owner, &bkey(b), &brief.to_string());

    let files = dir_snap(&data);
    let g = "ev-base:ev-overlay:gantry";
    let out = do_res(
        &c,
        b,
        res_in(g, DR::Custom, "Custom", Some("Print 2mm spacer")),
    )
    .unwrap();
    assert_eq!(out.affected_entries, 1);
    let after = read_stored_brief(&c.owner, &bkey(b));
    assert!(after.get("draft_id").is_none());
    assert_eq!(
        after["resolutions"][g]["custom_resolution"],
        json!("Print 2mm spacer")
    );
    assert_eq!(dir_snap(&data), files);
}

#[test]
fn resolve_differences_refuses_invalid_inputs_and_preserves_state() {
    let (c, b) = setup();
    let before = seed_diff(&c, b);
    let long = "x".repeat(MAX_RATIONALE_CHARS + 1);
    let bad = Credential::Session(Secret::new("wrong-secret".into()));

    let chk = c
        .client
        .check_resolve_differences(c.session(), b, " ", "ok", WAIT);
    assert!(matches!(chk, Err(RDE::GroupOrRationaleRequired)));
    let cases = [
        (
            res_in("missing", DR::IncludeBoth, "Keep", None),
            RDE::DifferenceGroupNotFound(String::new()),
        ),
        (
            res_in("group-brackets", DR::ChooseSourceA, " ", None),
            RDE::InvalidResolutionOrRationale,
        ),
        (
            res_in("group-brackets", DR::Custom, "N", Some(" ")),
            RDE::CustomResolutionRequired,
        ),
        (
            res_in("group-brackets", DR::IncludeBoth, &long, None),
            RDE::InputTooLong,
        ),
    ];
    for (inp, want) in cases {
        let got = do_res(&c, b, inp).unwrap_err();
        assert_eq!(
            std::mem::discriminant(&got),
            std::mem::discriminant(&want),
            "{got:?}"
        );
    }
    let k_inp = res_in("group-brackets", DR::IncludeBoth, "K", None);
    let missing_plan = do_res(&c, PositiveId::new(9999).unwrap(), k_inp.clone());
    assert!(matches!(missing_plan, Err(RDE::PlanNotFound)));
    let unauth = c.client.resolve_differences(bad, b, k_inp, &IDLE, WAIT);
    assert!(matches!(
        unauth,
        Err(RDE::Writer(WriterFailure::Auth(
            AuthFailure::SessionRequired
        )))
    ));
    assert_eq!(read_stored_brief(&c.owner, &bkey(b)), before);
}

#[test]
fn add_checklist_items_appends_deduplicates_enforces_caps_and_preserves_draft() {
    let (c, b) = setup();
    let mut brief = read_stored_brief(&c.owner, &bkey(b));
    brief["draft_id"] = json!(42);
    brief["updated_at"] = json!("2020-01-01T00:00:00.000Z");
    seed_setting(&c.owner, &bkey(b), &brief.to_string());

    let (data, files) = (data_dir(&c), dir_snap(&data_dir(&c)));
    let mut w = item(
        Some("custom-wiring-1"),
        "Verify 24V polarity",
        Some("   "),
        CC::Wiring,
    );
    (w.required, w.completed) = (false, true);
    let batch = vec![
        item(
            None,
            " Test fit the panels ",
            Some(" Check 0.2mm "),
            CC::TestFit,
        ),
        w,
        item(Some("custom-wiring-1"), "Duplicate", None, CC::Safety),
    ];

    c.client
        .check_add_checklist_items(c.session(), b, &batch, WAIT)
        .unwrap();
    assert_eq!(read_stored_brief(&c.owner, &bkey(b)), brief);

    let first = do_add(&c, b, batch.clone()).unwrap();
    assert_eq!((first.total, first.added.len()), (2, 2));
    let (a0, a1) = (&first.added[0], &first.added[1]);
    assert!(a0.id.starts_with("check-"));
    assert_eq!(
        (a0.title.as_str(), a0.detail.as_deref()),
        ("Test fit the panels", Some("Check 0.2mm"))
    );
    assert_eq!(
        (
            a1.id.as_str(),
            a1.detail.as_deref(),
            a1.required,
            a1.completed
        ),
        ("custom-wiring-1", None, false, true)
    );

    let replay = do_add(&c, b, batch).unwrap();
    assert!(replay.added.is_empty() && replay.total == 2);

    let after = read_stored_brief(&c.owner, &bkey(b));
    assert_eq!(after["draft_id"], json!(42));
    assert_eq!(after["checklist_items"].as_array().unwrap().len(), 2);
    assert_eq!(dir_snap(&data), files);

    let mk = |i| {
        item(
            Some(&format!("id-{i}")),
            &format!("Item {i}"),
            None,
            CC::PrePrint,
        )
    };
    let too_many: Vec<_> = (0..=MAX_CHECKLIST_ITEMS_PER_REQUEST).map(mk).collect();
    let long_t = "x".repeat(MAX_CHECKLIST_TITLE_CHARS + 1);
    let long_d = "d".repeat(MAX_CHECKLIST_DETAIL_CHARS + 1);
    let bads = [
        (vec![], ACE::ItemsRequired),
        (vec![item(None, "  ", None, CC::Other)], ACE::TitleRequired),
        (
            vec![item(Some("  "), "Valid", None, CC::Other)],
            ACE::InvalidItem,
        ),
        (
            vec![item(None, &long_t, None, CC::Other)],
            ACE::ItemFieldTooLong,
        ),
        (
            vec![item(None, "Valid", Some(&long_d), CC::Other)],
            ACE::ItemFieldTooLong,
        ),
        (too_many, ACE::TooManyItems),
    ];
    for (bad, want) in bads {
        let got = do_add(&c, b, bad).unwrap_err();
        assert_eq!(
            std::mem::discriminant(&got),
            std::mem::discriminant(&want),
            "{got:?}"
        );
    }
    assert_eq!(read_stored_brief(&c.owner, &bkey(b)), after);

    // Total cap: replay of existing ID succeeds at cap, new item is refused.
    let mut cap_brief = after;
    cap_brief["checklist_items"] = Value::Array(
        (0..MAX_TOTAL_CHECKLIST_ITEMS)
            .map(|i| json!({"id": format!("existing-{i}"), "title": format!("E{i}"), "category": "other", "required": true, "completed": false}))
            .collect(),
    );
    seed_setting(&c.owner, &bkey(b), &cap_brief.to_string());
    let ok = vec![item(Some("existing-0"), "E0", None, CC::Other)];
    let replay = do_add(&c, b, ok).unwrap();
    assert!(replay.added.is_empty() && replay.total == MAX_TOTAL_CHECKLIST_ITEMS);
    let over = vec![item(Some("one-too-many"), "Overflow", None, CC::Safety)];
    assert!(matches!(do_add(&c, b, over), Err(ACE::TooManyItems)));
}

#[test]
fn mcp_command_dispatches_resolve_differences_and_checklist_with_decision_logging() {
    let (c, b) = setup();
    seed_diff(&c, b);
    let bid = b.get() as i64;
    let call = |t, p, a| mcp(&c, bid, t, p, a);
    let rd = "propose_resolve_build_differences";
    let ac = "propose_add_build_checklist_items";

    assert_eq!(
        call(rd, json!({"group_id": " ", "rationale": "ok"}), None)["error"],
        json!("group_id and rationale required")
    );
    assert_eq!(
        call(
            rd,
            json!({"group_id": "group-brackets", "rationale": "Base"}),
            None
        ),
        json!({})
    );
    assert_eq!(
        call(ac, json!({"items": []}), None)["error"],
        json!("items required")
    );
    assert_eq!(
        call(
            ac,
            json!({"items": [{"title": "Check", "category": "bogus"}]}),
            Some(json!({"type": ac, "params": {}}))
        ),
        json!({"ok": false, "detail": "Invalid checklist category"})
    );
    let res_p = json!({"group_id": "group-brackets", "resolution": "choose_source_a", "rationale": "Use base"});
    let res_a = Some(
        json!({"type": rd, "params": {"group_id": "group-brackets"}, "label": "R", "summary": "S"}),
    );
    assert_eq!(
        call(rd, res_p, res_a),
        json!({"ok": true, "result": {"group_id": "group-brackets", "affected_entries": 2}})
    );
    let add_a = Some(json!({"type": ac, "params": {"plan_id": bid}, "label": "C", "summary": "S"}));
    let add_ok = call(
        ac,
        json!({"items": [{"title": "Verify belt tension"}]}),
        add_a,
    );
    assert_eq!(
        (&add_ok["ok"], &add_ok["result"]["total"]),
        (&json!(true), &json!(1))
    );
    let a0 = &add_ok["result"]["added"][0];
    assert_eq!(
        (&a0["category"], &a0["required"], &a0["completed"]),
        (&json!("other"), &json!(true), &json!(false))
    );

    let count: i64 = c.database().query_row("SELECT count(*) FROM plan_decisions WHERE tenant_id='default' AND profile_id=?1 AND kind='applied_action'", [bid], |r| r.get(0)).unwrap();
    assert_eq!(count, 2);
}

#[test]
fn decision_fingerprint_matches_node_preferences_digest() {
    let fp = decision_fingerprint;
    let p1 = json!({"source_name": "Voron-Trident", "tag": "VTr2", "noise": 1});
    assert_eq!(
        fp(Some("set_base"), &p1),
        "set_base|source_name=Voron-Trident;tag=VTr2"
    );
    let p2 = json!({"workflow": "sync_then_recompute", "source_name": "Voron-Trident"});
    assert_eq!(
        fp(Some("apply_build_recipe"), &p2),
        "apply_build_recipe|source_name=Voron-Trident;workflow=sync_then_recompute"
    );
    let act = Some("update_kit_selections");
    let multi = fp(
        act,
        &json!({"selections": {"extras": ["skirts", "panels"]}}),
    );
    assert_eq!(
        multi,
        fp(
            act,
            &json!({"selections": {"extras": ["panels", "skirts"]}})
        )
    );
    assert_ne!(
        multi,
        fp(act, &json!({"selections": {"extras": "panels,skirts"}}))
    );
    assert_eq!(fp(Some(" "), &json!({"tag": "", "branch": null})), "?|");
}

#[test]
fn is_dismissed_fingerprint_respects_last_80_decisions_and_tenant_isolation() {
    let (root, owner) = crate::write::test_support::opened(Limits::default());
    let (ta, _sa, ka) = account_with_key(&owner);
    let (tb, kb) = second_account_key(&owner);
    let cred = |t: &str, k: &Secret| Credential::ApiKey {
        routed_tenant: t.into(),
        secret: Secret::new(k.expose().to_owned()),
    };
    let client = owner.build_graph_with_policy(ACCOUNT_POLICY).unwrap();

    let db = Connection::open(root.path().join("print-partner.db")).unwrap();
    db.execute("INSERT INTO app_settings(tenant_id,key,value) VALUES(?1,'feature_toggles','{\"orders\":true}'),(?2,'feature_toggles','{\"orders\":true}')", params![ta, tb]).unwrap();
    let nb = |n: &str| crate::build_graph::NewBuild::parse(n, "Build", None).unwrap();
    let ca = client
        .create_with_brief(cred(&ta, &ka), nb("Plan A"), &IDLE, WAIT)
        .unwrap();
    let cb = client
        .create_with_brief(cred(&tb, &kb), nb("Plan B"), &IDLE, WAIT)
        .unwrap();

    let raw: String = db
        .query_row(
            "SELECT value FROM app_settings WHERE tenant_id=?1 AND key=?2",
            params![ta, bkey(ca.id)],
            |r| r.get(0),
        )
        .unwrap();
    let mut brief_a: Value = serde_json::from_str(&raw).unwrap();
    brief_a["differences"] = json!([{"id": "d1", "group_id": "g1", "family": "parts", "kind": "changed", "source_a": "A", "source_b": "B", "path_a": "p.stl", "path_b": "p.stl", "detail": "diff"}]);
    brief_a["evidence"] = json!([{"id": "ev1", "url": "https://example.com", "normalized_url": "https://example.com", "kind": "canonical_design", "source_role": "structural_base"}]);
    db.execute(
        "UPDATE app_settings SET value=?1 WHERE tenant_id=?2 AND key=?3",
        params![brief_a.to_string(), ta, bkey(ca.id)],
    )
    .unwrap();

    let r_err = client.resolve_differences(
        cred(&tb, &kb),
        ca.id,
        res_in("g1", DR::IncludeBoth, "X", None),
        &IDLE,
        WAIT,
    );
    assert!(matches!(r_err, Err(RDE::PlanNotFound)));
    let a_err = client.add_checklist_items(
        cred(&tb, &kb),
        ca.id,
        vec![item(None, "X", None, CC::Other)],
        &IDLE,
        WAIT,
    );
    assert!(matches!(a_err, Err(ACE::PlanNotFound)));

    let plan_a = ca.id.get() as i64;
    let act = "update_kit_selections";
    let p_dism = json!({"selections": {"extras": ["panels", "skirts"]}});
    add_decision(&db, &ta, plan_a, "dismissed_action", Some(act), p_dism, "S");

    let probe = json!({"selections": {"extras": ["skirts", "panels"]}});
    let dism = |t: &str, k: &Secret, id: PositiveId, a: &str| {
        client
            .is_dismissed_fingerprint(cred(t, k), id, a, &probe, WAIT)
            .unwrap()
    };
    assert!(dism(&ta, &ka, ca.id, act));
    assert!(!dism(&ta, &ka, ca.id, "apply_stack_preset"));
    assert!(!dism(&tb, &kb, ca.id, act));
    assert!(!dism(&tb, &kb, cb.id, act));

    let note = |i| {
        add_decision(
            &db,
            &ta,
            plan_a,
            "user_note",
            None,
            json!({}),
            &format!("N{i}"),
        )
    };
    for i in 0..79 {
        note(i);
    }
    assert!(dism(&ta, &ka, ca.id, act));
    note(79);
    assert!(!dism(&ta, &ka, ca.id, act));
}

#[test]
fn add_addon_proposal_honors_generalized_dismissed_fingerprint() {
    let (c, b) = setup();
    let bid = b.get() as i64;
    let addon_dir = data_dir(&c).join("repos/20");
    std::fs::create_dir_all(&addon_dir).unwrap();
    let db = c.database();
    db.execute("INSERT INTO projects(id,tenant_id,name,url,source_type,branch,local_path,last_synced_at) VALUES(20,'default','Addon','','local','main',?1,'2026-11-01T00:00:00.000Z')", [addon_dir.to_str().unwrap()]).unwrap();
    let probe = || mcp(&c, bid, "add_addon", json!({"source_name": "Addon"}), None);
    let dism_add = |p| {
        add_decision(
            &db,
            "default",
            bid,
            "dismissed_action",
            Some("add_addon"),
            p,
            "S",
        )
    };

    dism_add(json!({"source_name": "Addon", "tag": "v1"}));
    assert_eq!(probe()["dismissed"], json!(false));

    dism_add(json!({"source_name": "Addon", "tag": "", "branch": null, "selections": {}}));
    assert_eq!(probe()["dismissed"], json!(true));
}
