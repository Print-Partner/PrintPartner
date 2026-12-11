use super::*;
use crate::read_model::farm::HostState;
use rusqlite::Connection;
use serde_json::json;

const SQL: &str = "
    CREATE TABLE build_profiles (tenant_id TEXT, id INTEGER, name TEXT);
    CREATE TABLE parts (tenant_id TEXT, id INTEGER, filename TEXT);
    CREATE TABLE print_link_grams (tenant_id TEXT, link_id TEXT, estimated_duration_seconds INTEGER);
    INSERT INTO build_profiles VALUES ('default', 3, 'Kit'), ('default', 7, 'Spares');
    INSERT INTO parts VALUES ('default', 5, 'five.stl'), ('default', 4, '');
    INSERT INTO print_link_grams VALUES ('default', 'l-watch', 3600), ('default', 'l-old', NULL);";

/// Printer `p-moon` printing `Plate.gcode` since 10:00 with three queue
/// items, `p-bed` with a finished print to verify, and `p-idle` unwatched.
fn farm() -> Farm {
    let list = |value: Value| value.as_array().cloned().unwrap();
    let units = json!([{"part_id": 1, "unit_index": 1}, {"part_id": 1, "unit_index": 0}]);
    let queue = list(json!([
        {"id": "q-done", "filename": "done.gcode", "artifact_path": "/a", "printer_id": "p-moon",
         "state": "done"},
        {"id": "q-2", "filename": "two.gcode", "artifact_path": "/a", "printer_id": "p-moon",
         "state": "queued", "profile_id": 7, "estimated_duration_seconds": 5400,
         "estimated_grams": 12.6, "filament_color_id": " custom-1 ",
         "checkoff_units": [{"part_id": 5, "unit_index": 1}, {"part_id": 5, "unit_index": 0},
                            {"part_id": 4, "unit_index": 0}]},
        {"id": "q-3", "filename": "three.gcode", "artifact_path": "/a", "printer_id": "p-moon",
         "state": "sending"},
        {"id": "q-idle", "filename": "idle.gcode", "artifact_path": "/a", "printer_id": "p-idle",
         "state": "queued"}
    ]));
    let mut farm = Farm::parse(
        list(json!([
            {"id": "p-moon", "name": "Micron", "integration_id": "moon"},
            {"id": "p-bed", "name": "Bed", "integration_id": "bed"},
            {"id": "p-idle", "name": "Idle"}
        ])),
        list(json!([
            {"id": "moon", "type": "moonraker", "config": {"base_url": "http://moon.test"}},
            {"id": "bed", "type": "moonraker", "config": {"base_url": "http://bed.test"}}
        ])),
        list(json!([
            {"id": "l-watch", "profile_id": 3, "printer_id": "p-moon", "integration_id": "moon",
             "filename": "Plate.gcode", "state": "watching", "units": units,
             "created_at": "2026-12-01T09:59:00.000Z", "started_at": "2026-12-01T10:00:00.000Z"},
            {"id": "l-old", "profile_id": 3, "printer_id": "p-bed", "integration_id": "bed",
             "filename": "old.gcode", "state": "awaiting_verify",
             "created_at": "2026-12-01T08:00:00.000Z", "completed_at": "2026-12-01T09:00:00.000Z"}
        ])),
        Vec::new(),
        queue.clone(),
    );
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(SQL).unwrap();
    let tx = db.transaction().unwrap();
    farm.schedule = Some(facts(&tx, "default", &farm, &queue).unwrap());
    farm
}

fn observe(remaining: Option<u64>) -> impl Fn(&PrinterIntegration) -> Observation {
    move |integration| {
        let (state, file) = match integration.id.as_str() {
            "moon" => (HostState::Printing, "Plate.gcode"),
            _ => (HostState::Idle, "old.gcode"),
        };
        Observation::Seen {
            state,
            progress_percent: Some(25),
            filename: Some(file.into()),
            last_heard_at: Some("2026-12-01T10:30:00.000Z".into()),
            remaining_seconds: remaining,
            state_since: Some("2026-12-01T10:00:00.000Z".into()),
        }
    }
}

fn blocks(view: &ScheduleView, printer: usize) -> Vec<Value> {
    let printer = serde_json::to_value(&view.printers[printer]).unwrap();
    printer["blocks"].as_array().unwrap().clone()
}

#[test]
fn gre_2227_each_printer_lists_its_print_or_bed_then_its_queue_in_order() {
    let view = farm().schedule(observe(None), "2026-12-01T10:30:00.000Z".into());
    let ids: Vec<_> = view
        .printers
        .iter()
        .map(|p| p.printer_id.as_str())
        .collect();
    assert_eq!(ids, ["p-moon", "p-bed", "p-idle"]);
    let moon = blocks(&view, 0);
    let active = json!({"id": "l-watch", "kind": "active", "ordinal": 0, "profile_id": 3,
        "build_name": "Kit", "filename": "Plate.gcode", "progress_percent": 25,
        "started_at": "2026-12-01T10:00:00.000Z", "estimated_end_at": "2026-12-01T11:00:00.000Z",
        "estimated_duration_seconds": 3600, "grams": null, "grams_basis": null,
        "filament_color_id": null, "filament_label": null, "color_hex": null,
        "parts": [{"part_id": 1, "filename": null, "unit_indices": [0, 1]}]});
    let queued = json!({"id": "q-2", "kind": "queued", "ordinal": 1, "profile_id": 7,
        "build_name": "Spares", "filename": "two.gcode", "progress_percent": null,
        "started_at": null, "estimated_end_at": null, "estimated_duration_seconds": 5400,
        "grams": 13, "grams_basis": "estimated", "filament_color_id": "custom-1",
        "filament_label": null, "color_hex": null,
        "parts": [{"part_id": 4, "filename": null, "unit_indices": [0]},
                  {"part_id": 5, "filename": "five.stl", "unit_indices": [0, 1]}]});
    assert_eq!(moon[..2], [active, queued]);
    // A sending item stays on the timeline with nothing recorded; a done one
    // leaves it.
    assert_eq!(
        (&moon[2]["id"], &moon[2]["ordinal"]),
        (&json!("q-3"), &json!(2))
    );
    assert_eq!(moon[2]["estimated_duration_seconds"], Value::Null);
    assert_eq!(moon.len(), 3);

    let bed = blocks(&view, 1);
    assert_eq!(bed.len(), 1);
    assert_eq!(
        (&bed[0]["id"], &bed[0]["kind"]),
        (&json!("l-old"), &json!("bed_to_clear"))
    );
    assert_eq!(
        (&bed[0]["started_at"], &bed[0]["estimated_end_at"]),
        (&Value::Null, &Value::Null)
    );
    let idle = blocks(&view, 2);
    assert_eq!((idle.len(), &idle[0]["id"]), (1, &json!("q-idle")));
}

#[test]
fn gre_2227_an_end_time_comes_only_from_recorded_times() {
    // The host's own time left wins over the slicer's time.
    let view = farm().schedule(observe(Some(600)), "now".into());
    assert_eq!(
        blocks(&view, 0)[0]["estimated_end_at"],
        "2026-12-01T10:40:00.000Z"
    );
    // Without the send's time, the host's time or facts, nothing is guessed.
    let mut bare = farm();
    bare.schedule = None;
    let view = bare.schedule(observe(None), "now".into());
    let active = &blocks(&view, 0)[0];
    assert_eq!(active["started_at"], "2026-12-01T10:00:00.000Z");
    assert_eq!(
        (
            &active["estimated_end_at"],
            &active["estimated_duration_seconds"],
            &active["build_name"]
        ),
        (&Value::Null, &Value::Null, &Value::Null)
    );
    assert_eq!(plus("2026-12-01T10:00:00.000Z", u64::MAX), None);
    assert_eq!(plus("not a time", 60), None);
}
