//! Reflow preview and apply (GRE-1015).
use super::*;
use crate::{
    printer_setup::printers,
    send_queue::writes::reflow::{self, Availability, Facts, Queued, SkipCode},
};

fn printer(id: &str, depth: u32, nozzle: Option<f64>, slots: Value) -> Value {
    let mut printer = json!({"id": id, "name": id, "model": "MK4", "bed_width_mm": 250,
        "bed_depth_mm": depth, "bed_height_mm": 220, "margin_mm": 5, "max_filament_slots": 4,
        "loaded_filaments": slots, "preset_id": "mk4"});
    if let Some(nozzle) = nozzle {
        printer["nozzle_mm"] = json!(nozzle);
    }
    printer
}

fn red(spool: &str) -> Value {
    json!([{"slot": 1, "filament_color_id": "red", "label": "Red", "spool_id": spool}])
}

fn facts(printers: &[(&str, Availability)], spools: &[(&str, f64)]) -> Facts {
    Facts {
        printers: printers.iter().map(|(id, a)| ((*id).into(), *a)).collect(),
        spool_grams: spools.iter().map(|(id, g)| ((*id).into(), *g)).collect(),
    }
}

/// Plans one red 20 g item on busy `src` against `target`.
fn skip(target: Value, state: Option<Availability>, spools: &[(&str, f64)]) -> Option<SkipCode> {
    let fleet = json!([printer("src", 210, Some(0.4), red("s0")), target]);
    let fleet = printers::parse(&fleet.to_string()).unwrap();
    let item = Queued {
        id: "q1".into(),
        printer_id: "src".into(),
        filename: "q1.gcode".into(),
        build_id: Some(7),
        color: Some("red".into()),
        grams: Some(20.0),
    };
    let mut known = vec![("src", Availability::Busy)];
    known.extend(state.map(|state| ("dst", state)));
    let (moves, skipped) = reflow::plan(&fleet, &[item], &facts(&known, spools));
    assert_eq!(moves.len() + skipped.len(), 1);
    skipped.first().map(|skip| skip.reason_code)
}

#[test]
fn gre_1015_the_planner_names_why_an_item_cannot_move() {
    use Availability::{Busy, Idle};
    let idle = Some(Idle);
    let cases = [
        (printer("dst", 220, Some(0.4), red("s1")), idle, None),
        (printer("dst", 210, Some(0.6), red("s1")), idle, None),
        (printer("dst", 210, Some(0.4), red("s1")), None, None),
        (printer("dst", 210, None, red("s1")), Some(Busy), None),
        (printer("dst", 210, None, json!([])), idle, None),
        (printer("dst", 210, None, red("s1")), idle, Some(5.0)),
        (printer("dst", 210, None, red("s1")), idle, Some(50.0)),
        (printer("dst", 210, None, red("s1")), idle, None),
    ];
    let codes: Vec<_> = cases
        .into_iter()
        .map(|(target, state, grams)| {
            let spools: Vec<_> = grams.map(|g| ("s1", g)).into_iter().collect();
            skip(target, state, &spools)
        })
        .collect();
    assert_eq!(
        codes,
        [
            Some(SkipCode::ProfileMismatch),
            Some(SkipCode::NozzleMismatch),
            Some(SkipCode::PrinterOffline),
            Some(SkipCode::PrinterBusy),
            Some(SkipCode::WrongFilament),
            Some(SkipCode::SpoolTooLight),
            None,
            // An unknown spool weight is not too light.
            None,
        ]
    );
}

impl Harness {
    /// `p-a` and `p-b` share a profile and load red; `p-c` does not.
    fn reflow_fleet(&self) {
        let fleet = json!([
            printer("p-a", 210, None, red("s1")),
            printer("p-b", 210, None, red("s2")),
            printer("p-c", 220, None, red("s3")),
        ]);
        self.database()
            .execute(
                "INSERT OR REPLACE INTO app_settings(tenant_id,key,value) VALUES(?1,'printer.fleet',?2)",
                params![self.tenant, fleet.to_string()],
            )
            .unwrap();
    }

    fn preview(&self, busy: &str) -> reflow::Reflow {
        let states = [("p-a", Availability::Idle), ("p-b", Availability::Idle)];
        let mut facts = facts(&states, &[]);
        facts.printers.insert(busy.into(), Availability::Busy);
        match self.apply(Request::ReflowPreview { facts }) {
            Reply::Reflowed(reflow) => reflow,
            other => panic!("{other:?}"),
        }
    }

    fn reflow_apply(&self, id: &str) -> Reply {
        self.apply(Request::ReflowApply {
            preview_id: id.into(),
        })
    }

    fn previews(&self) -> Option<String> {
        self.database()
            .query_row(
                "SELECT value FROM app_settings WHERE key='printer.queue_reflow_previews'",
                [],
                |row| row.get(0),
            )
            .ok()
    }
}

#[test]
fn gre_1015_preview_changes_no_row_and_apply_then_undo_restores_the_queue() {
    let queue = Harness::open();
    queue.reflow_fleet();
    queue.seed(&[
        ("a1", "p-a", "queued", None),
        ("c1", "p-c", "queued", None),
        ("a2", "p-a", "queued", None),
        ("b1", "p-b", "queued", None),
        ("a0", "p-a", "done", None),
    ]);
    let before = queue.rows();
    let preview = queue.preview("p-a");
    assert_eq!(queue.rows(), before, "preview writes no queue row");
    assert_eq!((preview.version, queue.version()), (0, 0));
    let planned: Vec<_> = preview
        .moves
        .iter()
        .map(|m| (m.item_id.as_str(), m.to_printer_id.as_str()))
        .collect();
    assert_eq!(planned, [("a1", "p-b"), ("a2", "p-b")]);
    // c1's printer is offline and no other printer has its profile.
    let skipped: Vec<_> = preview
        .skipped
        .iter()
        .map(|s| (s.item_id.as_str(), s.reason_code))
        .collect();
    assert_eq!(skipped, [("c1", SkipCode::ProfileMismatch)]);

    // The preview outlives a restart; apply moves both and consumes it.
    let queue = queue.reopen();
    let id = preview.preview_id.unwrap();
    let Reply::Reflowed(applied) = queue.reflow_apply(&id) else {
        panic!()
    };
    assert_eq!((applied.version, applied.moves.len()), (1, 2));
    assert_eq!(queue.order("p-b"), ["b1", "a1", "a2"]);
    assert_eq!(code(&queue.reflow_apply(&id)), Some("not_found"));

    let Reply::Undone { version, .. } = queue.undo(&applied.undo_token.unwrap()) else {
        panic!()
    };
    assert_eq!(version, 2);
    assert_eq!(queue.rows(), before, "undo restores every row exactly");
    let jobs: i64 = queue
        .database()
        .query_row("SELECT count(*) FROM durable_jobs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(jobs, 0, "nothing dispatched");
}

#[test]
fn gre_1015_apply_refuses_a_changed_queue_and_changes_nothing() {
    let queue = Harness::open();
    queue.reflow_fleet();
    queue.seed(&[("a1", "p-a", "queued", None), ("a2", "p-a", "queued", None)]);
    let preview = queue.preview("p-a");
    queue.move_to(&["a2"], "p-b", 0);
    let before = (queue.rows(), queue.version(), queue.previews());
    let refused = queue.reflow_apply(preview.preview_id.as_deref().unwrap());
    assert_eq!(code(&refused), Some("queue_changed"));
    assert_eq!((queue.rows(), queue.version(), queue.previews()), before);
    assert_eq!(code(&queue.reflow_apply("nope")), Some("not_found"));

    // A printer's settings can change without the queue version: apply
    // checks the profile again.
    let preview = queue.preview("p-a");
    assert_eq!(preview.moves.len(), 1);
    let fleet = json!([
        printer("p-a", 210, None, red("s1")),
        printer("p-b", 220, None, red("s2")),
    ]);
    queue
        .database()
        .execute(
            "UPDATE app_settings SET value=?1 WHERE key='printer.fleet'",
            [fleet.to_string()],
        )
        .unwrap();
    let refused = queue.reflow_apply(preview.preview_id.as_deref().unwrap());
    assert_eq!(code(&refused), Some("queue_changed"));
    assert_eq!((queue.rows(), queue.version()), (before.0.clone(), 1));
    queue.reflow_fleet();

    // An empty plan applies without a version change or an undo token.
    let empty = queue.preview("p-c");
    let Reply::Reflowed(applied) = queue.reflow_apply(&empty.preview_id.unwrap()) else {
        panic!()
    };
    assert_eq!((applied.version, applied.undo_token), (1, None));
    assert_eq!(queue.version(), 1);
}

#[test]
fn gre_1015_previews_are_per_tenant_and_only_ten_are_kept() {
    let queue = Harness::open();
    queue.reflow_fleet();
    let ids: Vec<_> = (0..11)
        .map(|_| queue.preview("p-a").preview_id.unwrap())
        .collect();
    assert_eq!(code(&queue.reflow_apply(&ids[0])), Some("not_found"));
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
        },
    );
    assert_eq!(code(&elsewhere), Some("not_found"));
    assert!(matches!(queue.reflow_apply(&ids[10]), Reply::Reflowed(_)));
}
