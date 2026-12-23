use super::*;
use crate::{
    printer_setup::printers,
    read_model::spools::LiveSpool,
    send_queue::writes::reflow::{self, Availability, Facts, Queued, SkipCode},
};
use Availability::{Busy, Idle};

fn printer(id: &str, depth: u32, nozzle_um: Option<u32>, slots: Value) -> Value {
    let mut printer = json!({"id": id, "name": id, "model": "MK4", "bed_width_mm": 250,
        "bed_depth_mm": depth, "bed_height_mm": 220, "margin_mm": 5, "max_filament_slots": 4,
        "loaded_filaments": slots, "preset_id": "mk4"});
    if let Some(nozzle) = nozzle_um {
        printer["nozzle_um"] = json!(nozzle);
    }
    printer
}

fn red(spool: &str) -> Value {
    json!([{"slot": 1, "filament_color_id": "red", "label": "Red", "spool_id": spool}])
}

fn facts(printers: &[(&str, Availability)], spools: &[(&str, f64)]) -> Facts {
    Facts {
        printers: printers.iter().map(|(id, a)| ((*id).into(), *a)).collect(),
        spools: spools
            .iter()
            .map(|(id, grams)| ((*id).into(), live("spoolman:sm:filament:1", *grams)))
            .collect(),
    }
}

fn live(filament: &str, grams: f64) -> LiveSpool {
    LiveSpool {
        filament_id: filament.into(),
        remaining_grams: Some(grams),
    }
}

fn flow(fleet: Value, items: &[(&str, &str)], facts: &Facts) -> Vec<(String, String)> {
    let fleet = printers::parse(&fleet.to_string()).unwrap();
    let item = |(id, printer): &(&str, &str)| Queued {
        id: (*id).into(),
        printer_id: (*printer).into(),
        filename: format!("{id}.gcode"),
        build_id: Some(7),
        color: Some("red".into()),
        grams: Some(20.0),
        sending: false,
    };
    let items: Vec<_> = items.iter().map(item).collect();
    let (moves, skipped) = reflow::plan(&fleet, &items, facts);
    let code = |code: SkipCode| serde_json::to_string(&code).unwrap().replace('"', "");
    let moves = moves.into_iter().map(|m| (m.to_printer_id, m.reason));
    let skipped = skipped.into_iter().map(|s| (code(s.reason_code), s.reason));
    moves.chain(skipped).collect()
}

fn one(target: Value, state: Option<Availability>, grams: Option<f64>) -> (String, String) {
    let source = printer("src", 210, Some(400), red("s0"));
    let mut known = vec![("src", Busy)];
    known.extend(state.map(|state| ("dst", state)));
    let spools: Vec<_> = grams.map(|g| ("s1", g)).into_iter().collect();
    let facts = facts(&known, &spools);
    let mut planned = flow(json!([source, target]), &[("q1", "src")], &facts);
    assert_eq!(planned.len(), 1);
    planned.remove(0)
}

#[test]
fn gre_1015_the_planner_names_why_an_item_cannot_move() {
    let dst = |depth, nozzle, slots| printer("dst", depth, nozzle, slots);
    let (idle, n4) = (Some(Idle), Some(400));
    let skipped = [
        ("profile_mismatch", dst(220, n4, red("s1")), idle, None),
        (
            "nozzle_mismatch",
            dst(210, Some(600), red("s1")),
            idle,
            None,
        ),
        ("printer_offline", dst(210, n4, red("s1")), None, None),
        ("printer_busy", dst(210, n4, red("s1")), Some(Busy), None),
        ("wrong_filament", dst(210, n4, json!([])), idle, None),
        ("spool_too_light", dst(210, n4, red("s1")), idle, Some(5.0)),
    ];
    for (expected, target, state, grams) in skipped {
        assert_eq!(one(target, state, grams).0, expected);
    }
    let moved = |nozzle, grams| one(dst(210, nozzle, red("s1")), idle, grams);
    let verified = [
        (
            n4,
            Some(50.0),
            "profile and nozzle size; its filament is loaded with enough left",
        ),
        (
            n4,
            None,
            "profile and nozzle size; its filament is loaded; the spool's weight is not known",
        ),
        (
            None,
            Some(50.0),
            "profile (a nozzle size is not recorded); its filament is loaded with enough left",
        ),
    ];
    for (nozzle, grams, expected) in verified {
        let expected = format!("src is busy; dst is idle with the same {expected}");
        assert_eq!(moved(nozzle, grams), ("dst".into(), expected));
    }

    let source = printer("src", 210, None, red("s0"));
    let others = [
        printer("off", 210, None, red("s1")),
        printer("run", 210, None, red("s2")),
    ];
    let states = facts(&[("run", Busy)], &[]);
    let fleet = json!([source, others[0], others[1]]);
    let planned = flow(fleet, &[("q1", "src"), ("q2", "gone")], &states);
    let expected = [
        (
            "printer_busy",
            "No printer can take this file: 1 offline, 1 busy",
        ),
        (
            "profile_mismatch",
            "Its printer is no longer configured, so its profile is not known",
        ),
    ];
    assert_eq!(
        planned,
        expected.map(|(code, reason)| (code.into(), reason.into()))
    );
}

#[test]
fn gre_1015_a_spool_is_spent_once_across_earlier_and_planned_items() {
    let fleet = |last: &str| {
        let ids = [("src", "s0"), ("p-b", "s2"), ("p-d", last)];
        Value::from(
            ids.map(|(id, spool)| printer(id, 210, None, red(spool)))
                .to_vec(),
        )
    };
    let states = [("src", Busy), ("p-b", Idle), ("p-d", Idle)];
    let targets = |last: &str, items: &[(&str, &str)], grams: &[(&str, f64)]| -> Vec<String> {
        let planned = flow(fleet(last), items, &facts(&states, grams));
        planned.into_iter().map(|(target, _)| target).collect()
    };
    let moving = [("a1", "src"), ("a2", "src"), ("a3", "src"), ("a4", "src")];
    let planned = targets("s4", &moving, &[("s2", 30.0), ("s4", 50.0)]);
    assert_eq!(planned, ["p-b", "p-d", "p-d", "spool_too_light"]);
    let planned = targets("s2", &moving[..2], &[("s2", 30.0)]);
    assert_eq!(planned, ["p-b", "spool_too_light"], "both slots name s2");
    let queued = [("b1", "p-b"), ("a1", "src")];
    let planned = targets("s4", &queued, &[("s2", 30.0), ("s4", 5.0)]);
    assert_eq!(planned, ["spool_too_light"], "b1 stays and uses s2");
}

#[test]
fn gre_1015_an_item_that_cannot_move_keeps_its_grams_from_earlier_moves() {
    let fleet = json!([
        printer("src", 210, Some(400), red("s0")),
        printer("wide", 210, Some(600), red("s1")),
        printer("idle", 210, Some(400), red("s1")),
    ]);
    let states = [("src", Busy), ("wide", Busy), ("idle", Idle)];
    // w1 fits no other nozzle, so it prints on "wide" from s1, which "idle" shares.
    let codes = |items: &[(&str, &str)], grams| -> Vec<String> {
        let planned = flow(fleet.clone(), items, &facts(&states, &[("s1", grams)]));
        planned.into_iter().map(|(code, _)| code).collect()
    };
    let (a1, w1) = (("a1", "src"), ("w1", "wide"));
    assert_eq!(
        codes(&[a1, w1], 30.0),
        ["spool_too_light", "nozzle_mismatch"]
    );
    assert_eq!(
        codes(&[w1, a1], 30.0),
        ["nozzle_mismatch", "spool_too_light"]
    );
    assert_eq!(codes(&[a1, w1], 40.0), ["idle", "nozzle_mismatch"]);
}

#[test]
fn gre_1015_spoolman_decides_which_filament_a_spool_is() {
    let (needed, other) = ("spoolman:sm:filament:3", "spoolman:sm:filament:4");
    let plan = |slot: Option<&str>, spool: Option<&str>| {
        let slots = json!([{"slot": 1, "filament_color_id": slot, "label": "", "spool_id": "s1"}]);
        let fleet = json!([
            printer("src", 210, None, json!([])),
            printer("dst", 210, None, slots)
        ]);
        let mut facts = facts(&[("src", Busy), ("dst", Idle)], &[]);
        facts
            .spools
            .extend(spool.map(|filament| ("s1".into(), live(filament, 20.5))));
        let item = Queued {
            id: "q1".into(),
            printer_id: "src".into(),
            filename: "q1.gcode".into(),
            build_id: None,
            color: Some(needed.into()),
            grams: Some(20.5),
            sending: false,
        };
        let fleet = printers::parse(&fleet.to_string()).unwrap();
        let (_, skipped) = reflow::plan(&fleet, &[item], &facts);
        skipped.first().map(|skip| skip.reason_code)
    };
    let wrong = Some(SkipCode::WrongFilament);
    assert_eq!(plan(None, Some(needed)), None, "the slot names no filament");
    assert_eq!(plan(Some(other), Some(needed)), None, "the slot is stale");
    assert_eq!(plan(Some(needed), Some(other)), wrong, "the spool changed");
    assert_eq!(plan(Some(needed), None), None, "Spoolman is not read");
    assert_eq!(plan(None, None), wrong);
}

impl Harness {
    fn reflow_fleet(&self, last: &str) {
        let slot = json!([{"slot": 1, "filament_color_id": last, "label": last, "spool_id": "s4"}]);
        let fleet = json!([
            printer("p-a", 210, None, red("s1")),
            printer("p-b", 210, None, red("s2")),
            printer("p-c", 220, None, red("s3")),
            printer("p-d", 210, None, slot),
        ]);
        self.database()
            .execute(
                "INSERT OR REPLACE INTO app_settings(tenant_id,key,value) VALUES(?1,'printer.fleet',?2)",
                params![self.tenant, fleet.to_string()],
            )
            .unwrap();
    }

    fn fill(&self) {
        let fill = "UPDATE printer_send_queue SET host_name='host-'||id,profile_id=7,start=1,estimated_duration_seconds=90,estimated_grams=20,filament_color_id='red'";
        self.database().execute(fill, []).unwrap();
    }

    fn everything(&self) -> (Value, u64, Vec<Option<String>>) {
        let database = self.database();
        let text = |sql: &str| database.query_row(sql, [], |row| row.get::<_, String>(0));
        let columns =
            text("SELECT group_concat(name) FROM pragma_table_info('printer_send_queue')");
        let columns = columns.unwrap();
        assert_eq!(columns.split(',').count(), 20);
        let rows = text(&format!(
            "SELECT json_group_array(json_array({columns})) FROM (SELECT * FROM printer_send_queue ORDER BY position)"
        ));
        let setting = |key| text(&format!("SELECT value FROM app_settings WHERE key='{key}'")).ok();
        let kept = ["printer.queue_undo", "printer.queue_reflow_previews"].map(setting);
        (
            serde_json::from_str(&rows.unwrap()).unwrap(),
            self.version(),
            kept.into(),
        )
    }

    fn facts(&self, busy: &[&str]) -> Facts {
        let state = |id| if busy.contains(&id) { Busy } else { Idle };
        facts(&["p-a", "p-b", "p-d"].map(|id| (id, state(id))), &[])
    }

    fn preview(&self, busy: &[&str]) -> reflow::Reflow {
        let facts = self.facts(busy);
        match self.apply(Request::ReflowPreview { facts }) {
            Reply::Reflowed(reflow) => reflow,
            other => panic!("{other:?}"),
        }
    }

    fn try_reflow(&self, id: &str, busy: &[&str]) -> anyhow::Result<Reply> {
        let (preview_id, facts) = (id.into(), self.facts(busy));
        let credential = Credential::Session(Secret::new(self.token.clone()));
        let request = Request::ReflowApply { preview_id, facts };
        let (idle, wait) = (AtomicBool::new(false), Duration::from_secs(5));
        self.client.apply(credential, request, &idle, wait)
    }

    fn reflow_apply(&self, id: &str, busy: &[&str]) -> Reply {
        self.try_reflow(id, busy).unwrap()
    }
}

#[test]
fn gre_1015_preview_changes_no_row_and_apply_then_undo_restores_the_queue() {
    let queue = Harness::open();
    queue.reflow_fleet("red");
    queue.seed(&[
        ("a1", "p-a", "queued", None),
        ("c1", "p-c", "queued", None),
        ("a2", "p-a", "queued", None),
        ("b1", "p-b", "queued", None),
        ("a0", "p-a", "done", None),
    ]);
    queue.fill();
    let listed = queue.client.reflow_printers(
        Credential::Session(Secret::new(queue.token.clone())),
        &AtomicBool::new(false),
        Duration::from_secs(5),
    );
    assert_eq!(listed.unwrap(), ["p-a", "p-b", "p-c", "p-d"]);
    let before = queue.everything();
    let preview = queue.preview(&["p-a"]);
    let previewed = queue.everything();
    assert_eq!(
        (&previewed.0, previewed.1, &previewed.2[0]),
        (&before.0, 0, &None)
    );
    let planned: Vec<_> = preview
        .moves
        .iter()
        .map(|m| (m.item_id.as_str(), m.to_printer_id.as_str()))
        .collect();
    assert_eq!(planned, [("a1", "p-d"), ("a2", "p-b")]);
    let skipped: Vec<_> = preview
        .skipped
        .iter()
        .map(|s| (s.item_id.as_str(), s.reason_code))
        .collect();
    assert_eq!(skipped, [("c1", SkipCode::ProfileMismatch)]);

    let queue = queue.reopen();
    let id = preview.preview_id.unwrap();
    let Reply::Reflowed(applied) = queue.reflow_apply(&id, &["p-a"]) else {
        panic!()
    };
    assert_eq!((applied.version, applied.moves.len()), (1, 2));
    assert_eq!(
        (queue.order("p-b"), queue.order("p-d")),
        (vec!["b1".to_owned(), "a2".into()], vec!["a1".to_owned()])
    );
    assert_eq!(code(&queue.reflow_apply(&id, &["p-a"])), Some("not_found"));

    let Reply::Undone { version, .. } = queue.undo(&applied.undo_token.unwrap()) else {
        panic!()
    };
    assert_eq!(
        (queue.everything().0, version),
        (before.0, 2),
        "one undo restores every row"
    );
    let jobs: i64 = queue
        .database()
        .query_row("SELECT count(*) FROM durable_jobs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(jobs, 0, "nothing dispatched");
}

#[test]
fn gre_1015_apply_refuses_a_stale_plan_and_changes_nothing() {
    let queue = Harness::open();
    queue.reflow_fleet("red");
    queue.seed(&[("a1", "p-a", "queued", None), ("a2", "p-a", "queued", None)]);
    queue.fill();
    let plan = || queue.preview(&["p-a"]).preview_id.unwrap();
    let refused = |id: &str, busy: &[&str], why: &str| {
        let before = queue.everything();
        assert_eq!(
            code(&queue.reflow_apply(id, busy)),
            Some("queue_changed"),
            "{why}"
        );
        assert_eq!(queue.everything(), before, "{why}");
    };
    assert_eq!(
        code(&queue.reflow_apply("nope", &["p-a"])),
        Some("not_found")
    );

    let id = plan();
    refused(&id, &["p-a", "p-d"], "the second target started printing");
    queue.reflow_fleet("blue");
    refused(&id, &["p-a"], "the second target's slot now holds blue");
    queue.reflow_fleet("red");
    let renamed = "UPDATE app_settings SET value=replace(value,'\"name\":\"p-c\"','\"name\":\"Spare\"') WHERE key='printer.fleet'";
    queue.database().execute(renamed, []).unwrap();
    refused(&id, &["p-a"], "a printer was edited");
    queue.reflow_fleet("red");

    let trigger = "CREATE TRIGGER fail_a2 BEFORE UPDATE ON printer_send_queue WHEN NEW.id='a2' AND NEW.printer_id<>OLD.printer_id BEGIN SELECT RAISE(ABORT,'a2 cannot move'); END";
    queue.database().execute(trigger, []).unwrap();
    let before = queue.everything();
    let failed = queue.try_reflow(&id, &["p-a"]);
    assert!(failed.is_err(), "{failed:?}");
    assert_eq!(queue.everything(), before, "a1's move is rolled back");
    queue
        .database()
        .execute("DROP TRIGGER fail_a2", [])
        .unwrap();

    queue.move_to(&["a2"], "p-b", 0);
    refused(&id, &["p-a"], "the queue version moved");

    let empty = queue.preview(&[]).preview_id.unwrap();
    let Reply::Reflowed(applied) = queue.reflow_apply(&empty, &[]) else {
        panic!()
    };
    assert_eq!(
        (applied.version, applied.undo_token, queue.version()),
        (1, None, 1)
    );
}

#[test]
fn gre_1015_previews_are_per_tenant_and_only_ten_are_kept() {
    let queue = Harness::open();
    queue.reflow_fleet("red");
    let ids: Vec<_> = (0..11)
        .map(|_| queue.preview(&["p-a"]).preview_id.unwrap())
        .collect();
    assert_eq!(
        code(&queue.reflow_apply(&ids[0], &["p-a"])),
        Some("not_found")
    );
    let AuthOutcome::Session { token: other, .. } = queue.auth(AuthRequest::Register {
        email: "other@example.com".into(),
        display_name: "Other".into(),
        password: Secret::new("ordinary-password".into()),
    }) else {
        panic!("session expected")
    };
    let elsewhere = queue.apply_as(
        other.expose(),
        Request::ReflowApply {
            preview_id: ids[10].clone(),
            facts: queue.facts(&["p-a"]),
        },
    );
    assert_eq!(code(&elsewhere), Some("not_found"));
    assert!(matches!(
        queue.reflow_apply(&ids[10], &["p-a"]),
        Reply::Reflowed(_)
    ));
}
