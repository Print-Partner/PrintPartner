use super::*;
use crate::send_queue::writes::moves::Place;

impl Harness {
    /// Printers `p-a` and `p-b` share a profile (model case and spaces aside);
    /// `p-c` has a deeper bed.
    fn fleet(&self) {
        let printer = |id: &str, model: &str, depth: u32| {
            json!({"id": id, "name": id, "model": model, "bed_width_mm": 250, "bed_depth_mm": depth,
                   "bed_height_mm": 220, "margin_mm": 5, "max_filament_slots": 1,
                   "loaded_filaments": [], "preset_id": "mk4-0.4"})
        };
        let fleet = json!([
            printer("p-a", "MK4", 210),
            printer("p-b", " mk4", 210),
            printer("p-c", "MK4", 220)
        ]);
        self.database()
            .execute(
                "INSERT INTO app_settings(tenant_id,key,value) VALUES(?1,'printer.fleet',?2)",
                params![self.tenant, fleet.to_string()],
            )
            .unwrap();
    }

    /// Every item as `[id, position, printer, state, host_name, updated_at]`.
    fn rows(&self) -> Value {
        let text: String = self
            .database()
            .query_row(
                "SELECT json_group_array(json_array(id,position,printer_id,state,host_name,updated_at)) FROM (SELECT * FROM printer_send_queue ORDER BY position)",
                [],
                |row| row.get(0),
            )
            .unwrap();
        serde_json::from_str(&text).unwrap()
    }

    fn version(&self) -> u64 {
        crate::send_queue::version(&self.database(), &self.tenant).unwrap()
    }

    fn move_to(&self, ids: &[&str], target: &str, expected: u64) -> Reply {
        self.apply(Request::Move {
            ids: ids.iter().map(|id| (*id).to_owned()).collect(),
            target_printer_id: target.into(),
            expected_version: expected,
        })
    }

    fn order(&self, printer: &str) -> Vec<String> {
        let rows = self.rows();
        let rows = rows.as_array().unwrap().iter();
        let mine = rows.filter(|row| row[2] == printer && row[3] == "queued");
        mine.map(|row| row[0].as_str().unwrap().to_owned())
            .collect()
    }
}

fn code(reply: &Reply) -> Option<&'static str> {
    match reply {
        Reply::Refused { code, .. } => *code,
        _ => None,
    }
}

#[test]
fn gre_1029_a_move_needs_the_same_profile_and_the_current_version() {
    let queue = Harness::open();
    queue.fleet();
    queue.seed(&[
        ("q1", "p-a", "queued", None),
        ("q2", "p-a", "queued", None),
        ("q3", "p-b", "queued", None),
    ]);
    assert_eq!(queue.version(), 0);
    let before = queue.rows();
    // A different profile, a stale version and an unknown printer change nothing.
    let refused = [
        (queue.move_to(&["q1"], "p-c", 0), None),
        (queue.move_to(&["q1"], "p-b", 7), Some("version_changed")),
        (queue.move_to(&["q1"], "p-x", 0), Some("printer_unknown")),
    ];
    let Reply::Moved {
        moved,
        skipped,
        version,
        ..
    } = &refused[0].0
    else {
        panic!("{:?}", refused[0].0)
    };
    assert_eq!(
        (moved.len(), skipped.as_slice(), *version),
        (0, &[("q1".into(), "profile_mismatch")][..], 0)
    );
    assert_eq!(
        [code(&refused[1].0), code(&refused[2].0)],
        [refused[1].1, refused[2].1]
    );
    assert_eq!(queue.rows(), before, "byte-identical after every refusal");

    let Reply::Moved {
        moved,
        skipped,
        version,
        ..
    } = queue.move_to(&["q1"], "p-b", 0)
    else {
        panic!()
    };
    assert_eq!(
        (moved[0]["printer_id"].clone(), skipped, version),
        (json!("p-b"), vec![], 1)
    );
    assert_eq!(queue.order("p-b"), ["q3", "q1"], "a moved item goes last");
    assert_eq!(queue.order("p-a"), ["q2"]);
    assert_eq!(
        code(&queue.move_to(&["q2"], "p-b", 0)),
        Some("version_changed")
    );
    // No route dispatches: no durable job exists.
    let jobs: i64 = queue
        .database()
        .query_row("SELECT count(*) FROM durable_jobs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(jobs, 0);
}

#[test]
fn gre_1029_bulk_move_moves_what_it_can_and_says_why_for_the_rest() {
    let queue = Harness::open();
    queue.fleet();
    queue.seed(&[
        ("q1", "p-a", "queued", None),
        ("gone", "p-a", "done", None),
        ("q2", "p-c", "queued", None),
        ("q3", "p-a", "queued", None),
    ]);
    let Reply::Moved {
        moved,
        skipped,
        version,
        ..
    } = queue.move_to(&["q3", "gone", "q2", "nope", "q1"], "p-b", 0)
    else {
        panic!()
    };
    let ids: Vec<_> = moved.iter().map(|item| item["id"].clone()).collect();
    assert_eq!(ids, [json!("q3"), json!("q1")]);
    let expected = [
        ("gone", "not_queued"),
        ("q2", "profile_mismatch"),
        ("nope", "not_found"),
    ];
    assert_eq!(skipped, expected.map(|(id, code)| (id.to_owned(), code)));
    assert_eq!((version, queue.version()), (1, 1));
    assert_eq!(queue.order("p-b"), ["q3", "q1"]);
}

#[test]
fn gre_1029_reorder_trades_places_within_one_printer_and_survives_a_restart() {
    let queue = Harness::open();
    queue.fleet();
    queue.seed(&[
        ("a1", "p-a", "queued", None),
        ("b1", "p-b", "queued", None),
        ("a2", "p-a", "queued", None),
        ("a3", "p-a", "queued", None),
        ("a0", "p-a", "error", None),
    ]);
    let reorder = |queue: &Harness, id: &str, place: Place, expected| {
        queue.apply(Request::Reorder {
            id: id.into(),
            place,
            expected_version: expected,
        })
    };
    let Reply::Moved { moved, version, .. } = reorder(&queue, "a3", Place::Top, 0) else {
        panic!()
    };
    assert_eq!((moved[0]["printer_id"].clone(), version), (json!("p-a"), 1));
    assert_eq!(queue.order("p-a"), ["a3", "a1", "a2"]);
    reorder(&queue, "a3", Place::Before("a2".into()), 1);
    assert_eq!(queue.order("p-a"), ["a1", "a3", "a2"]);
    reorder(&queue, "a1", Place::Index(2), 2);
    let queue = queue.reopen();
    assert_eq!(queue.order("p-a"), ["a3", "a2", "a1"]);
    assert_eq!(queue.order("p-b"), ["b1"]);
    // The other printer's and the ended item's positions never change.
    let rows = queue.rows();
    let held: Vec<_> = rows
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r[0] == "b1" || r[0] == "a0")
        .map(|r| r[1].clone())
        .collect();
    assert_eq!(held, [json!(1), json!(4)]);
    let before = queue.rows();
    for (id, place) in [
        ("a1", Place::Index(3)),
        ("a1", Place::Before("b1".into())),
        ("a1", Place::Before("a1".into())),
    ] {
        assert_eq!(
            code(&reorder(&queue, id, place, 3)),
            Some("invalid_position")
        );
    }
    assert_eq!(
        code(&reorder(&queue, "a0", Place::Top, 3)),
        Some("not_queued")
    );
    assert_eq!(
        code(&reorder(&queue, "a1", Place::Top, 2)),
        Some("version_changed")
    );
    assert_eq!(queue.rows(), before);
    // Placing an item where it already is changes nothing, the version included.
    let Reply::Moved { version, .. } = reorder(&queue, "a1", Place::Index(2), 3) else {
        panic!()
    };
    assert_eq!((version, queue.rows()), (3, before));
}

#[test]
fn gre_1029_every_queue_change_raises_the_version() {
    let queue = Harness::open();
    queue.seed(&[("q1", "p-a", "queued", None), ("q2", "p-a", "queued", None)]);
    queue.apply(Request::Remove { id: "q1".into() });
    assert_eq!(queue.version(), 1);
    queue.dispatch("q2");
    assert_eq!(queue.version(), 2);
    // A refusal or a read leaves it.
    queue.apply(Request::Remove { id: "q1".into() });
    queue.apply(Request::Get { id: "q2".into() });
    assert!(
        queue.reopen().version() > 2,
        "restart interrupts the send, a change"
    );
}

#[test]
fn gre_1029_a_call_that_changes_no_row_keeps_the_version() {
    let queue = Harness::open();
    queue.fleet();
    queue.seed(&[
        ("q1", "p-a", "queued", None),
        ("q2", "p-gone", "queued", None),
    ]);
    let before = queue.rows();
    // Already on the target: listed as moved, no row or version changes.
    for ids in [&["q1"][..], &["q1", "q1"]] {
        let Reply::Moved { moved, version, .. } = queue.move_to(ids, "p-a", 0) else {
            panic!()
        };
        assert_eq!((moved.len(), version), (ids.len(), 0));
    }
    // An item whose printer left the fleet has no profile to match.
    let Reply::Moved { skipped, .. } = queue.move_to(&["q2"], "p-a", 0) else {
        panic!()
    };
    assert_eq!(skipped, [("q2".to_owned(), "profile_mismatch")]);
    let missing = queue.apply(Request::Reorder {
        id: "nope".into(),
        place: Place::Top,
        expected_version: 0,
    });
    assert!(matches!(
        missing,
        Reply::Refused {
            status: 404,
            code: Some("not_found"),
            ..
        }
    ));
    let mut database = queue.database();
    let tx = database.transaction().unwrap();
    let units = [json!({"id": "nope", "checkoff_units": null})];
    crate::send_queue::write_units(&tx, &queue.tenant, &units).unwrap();
    tx.commit().unwrap();
    // A restart with nothing to adopt or interrupt changes nothing either.
    let queue = queue.reopen();
    assert_eq!((queue.version(), queue.rows()), (0, before));
}

#[test]
fn gre_1029_the_version_stops_at_the_largest_exact_json_integer() {
    let queue = Harness::open();
    let database = queue.database();
    let max = crate::send_queue::MAX_VERSION;
    let set = |value: u64| {
        let sql = "INSERT OR REPLACE INTO app_settings(tenant_id,key,value) VALUES(?1,'printer.queue_version',?2)";
        database
            .execute(sql, params![queue.tenant, value.to_string()])
            .unwrap();
    };
    set(max - 1);
    assert_eq!(
        crate::send_queue::bump(&database, &queue.tenant).unwrap(),
        max
    );
    assert!(crate::send_queue::bump(&database, &queue.tenant).is_err());
    set(max + 1);
    assert!(crate::send_queue::version(&database, &queue.tenant).is_err());
}

fn moved(reply: Reply) -> (Vec<Value>, u64, Option<String>) {
    match reply {
        Reply::Moved {
            moved,
            version,
            undo_token,
            ..
        } => (moved, version, undo_token),
        other => panic!("{other:?}"),
    }
}

impl Harness {
    fn requeue(&self, id: &str, target: Option<&str>, staged: Option<&str>, at: u64) -> Reply {
        self.apply(Request::Requeue {
            id: id.into(),
            target_printer_id: target.map(Into::into),
            staged: staged.map(Into::into),
            expected_version: at,
        })
    }

    fn undo(&self, token: &str) -> Reply {
        self.apply(Request::Undo {
            token: token.into(),
        })
    }
}

#[test]
fn gre_2234_requeue_copies_an_ended_item_and_undo_deletes_the_copy() {
    let queue = Harness::open();
    queue.fleet();
    queue.seed(&[
        ("d1", "p-a", "done", None),
        ("q1", "p-a", "queued", None),
        ("d2", "p-gone", "cancelled", None),
    ]);
    let before = queue.rows();
    let refusals = [
        (queue.requeue("q1", None, Some("/s"), 0), "not_requeueable"),
        (queue.requeue("nope", None, Some("/s"), 0), "not_found"),
        (queue.requeue("d1", None, Some("/s"), 4), "version_changed"),
        (
            queue.requeue("d1", Some("p-c"), Some("/s"), 0),
            "profile_mismatch",
        ),
        (
            queue.requeue("d1", Some("p-x"), Some("/s"), 0),
            "printer_unknown",
        ),
        (queue.requeue("d2", None, Some("/s"), 0), "profile_mismatch"),
        (queue.requeue("d1", None, None, 0), "staged_file_missing"),
    ];
    for (reply, expected) in refusals {
        assert_eq!(code(&reply), Some(expected), "{reply:?}");
    }
    assert_eq!((queue.rows(), queue.version()), (before.clone(), 0));

    let (added, version, token) = moved(queue.requeue("d1", Some("p-b"), Some("/new/d1.gcode"), 0));
    let new = added[0]["id"].as_str().unwrap();
    assert_ne!(new, "d1");
    assert_eq!(
        (
            &added[0]["state"],
            &added[0]["printer_id"],
            &added[0]["filename"],
            version
        ),
        (&json!("queued"), &json!("p-b"), &json!("d1.gcode"), 1)
    );
    let copied: (String, String, i64) = queue
        .database()
        .query_row(
            "SELECT artifact_path,checkoff_units,position FROM printer_send_queue WHERE id=?1",
            [new],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    let units = r#"[{"part_id":4,"unit_index":1}]"#.to_owned();
    assert_eq!(copied, ("/new/d1.gcode".into(), units, 3));
    let token = token.unwrap();
    // The token survives a restart.
    let queue = queue.reopen();
    let Reply::Undone {
        removed, version, ..
    } = queue.undo(&token)
    else {
        panic!()
    };
    assert_eq!((removed[0]["id"].as_str(), version), (Some(new), 2));
    assert_eq!(queue.rows(), before);
    assert_eq!(code(&queue.undo(&token)), Some("already_undone"));
    let unknown = queue.undo("nope");
    assert!(matches!(
        unknown,
        Reply::Refused {
            status: 404,
            code: Some("not_found"),
            ..
        }
    ));
    assert_eq!(queue.version(), 2);
}

#[test]
fn gre_2234_undo_restores_moves_and_reorders_only_while_nothing_changed_since() {
    let queue = Harness::open();
    queue.fleet();
    queue.seed(&[
        ("q1", "p-a", "queued", None),
        ("q2", "p-a", "queued", None),
        ("q3", "p-b", "queued", None),
    ]);
    let before = queue.rows();
    let (_, _, first) = moved(queue.move_to(&["q1", "q2", "q3"], "p-b", 0));
    let moved_rows = queue.rows();
    let (_, _, second) = moved(queue.apply(Request::Reorder {
        id: "q2".into(),
        place: Place::Top,
        expected_version: 1,
    }));
    let (first, second) = (first.unwrap(), second.unwrap());
    assert_eq!(code(&queue.undo(&first)), Some("version_changed"));
    let Reply::Undone { version, .. } = queue.undo(&second) else {
        panic!()
    };
    assert_eq!((version, queue.rows()), (3, moved_rows));
    // The reorder's undo was itself a change, so the move stays.
    assert_eq!(code(&queue.undo(&first)), Some("version_changed"));
    let (_, _, third) = moved(queue.move_to(&["q1", "q2"], "p-a", 3));
    assert!(matches!(
        queue.undo(&third.unwrap()),
        Reply::Undone { version: 5, .. }
    ));
    assert_ne!(
        queue.rows(),
        before,
        "q3 stays where the first move left it"
    );
    // A version that is not a whole number is a storage error, not 0.
    queue
        .database()
        .execute(
            "UPDATE app_settings SET value='x' WHERE key='printer.queue_version'",
            [],
        )
        .unwrap();
    assert!(crate::send_queue::version(&queue.database(), &queue.tenant).is_err());
}

#[test]
fn gre_2238_requeue_at_the_history_cap_keeps_every_row_and_undo_restores_them() {
    let queue = Harness::open();
    queue.fleet();
    // 50 ended rows, the source the oldest: a trim would delete it first.
    let ids: Vec<String> = (0..50).map(|n| format!("d{n}")).collect();
    let items: Vec<_> = ids
        .iter()
        .map(|id| (id.as_str(), "p-a", "done", None))
        .collect();
    queue.seed(&items);
    let before = queue.rows();
    let (added, _, token) = moved(queue.requeue("d0", None, Some("/new/d0.gcode"), 0));
    let rows = queue.rows();
    assert_eq!(rows.as_array().unwrap().len(), 51);
    assert_eq!(rows[0], before[0], "the original stays as it was");
    assert_eq!(rows[50][0], added[0]["id"]);
    assert!(matches!(queue.undo(&token.unwrap()), Reply::Undone { .. }));
    assert_eq!(queue.rows(), before, "all 50 rows, none trimmed");
}

#[test]
fn gre_2238_undo_tokens_are_per_tenant_and_the_oldest_of_21_is_forgotten() {
    let queue = Harness::open();
    queue.fleet();
    queue.seed(&[("q1", "p-a", "queued", None)]);
    let tokens: Vec<String> = (0..21)
        .map(|n| {
            let target = if n % 2 == 0 { "p-b" } else { "p-a" };
            moved(queue.move_to(&["q1"], target, n)).2.unwrap()
        })
        .collect();
    assert_eq!(code(&queue.undo(&tokens[0])), Some("not_found"));
    assert_eq!(code(&queue.undo(&tokens[1])), Some("version_changed"));
    let AuthOutcome::Session { token: other, .. } = queue.auth(AuthRequest::Register {
        email: "other@example.com".into(),
        display_name: "Other".into(),
        password: Secret::new("ordinary-password".into()),
    }) else {
        panic!("session expected")
    };
    let undo = |token: &str| Request::Undo {
        token: token.into(),
    };
    let elsewhere = queue.apply_as(other.expose(), undo(&tokens[20]));
    assert_eq!(code(&elsewhere), Some("not_found"));
    assert!(matches!(
        queue.apply(undo(&tokens[20])),
        Reply::Undone { version: 22, .. }
    ));
}

mod reflow;
