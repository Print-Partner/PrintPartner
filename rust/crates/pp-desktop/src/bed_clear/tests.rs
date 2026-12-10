use super::*;
use std::sync::Arc;

/// Customer file names a library might hold; none may reach a notification.
const CUSTOMER_FILES: [&str; 6] = [
    "dragon_head_v3.stl",
    "Plate 2 - Left Arm.3mf",
    "benchy.gcode",
    "/home/owner/Models/secret-client/helmet.stl",
    "C:\\Users\\owner\\kits\\mando.3mf",
    "plate_7.bgcode",
];

/// Each (title, body) the fake notification service received.
type Calls = Mutex<Vec<(String, String)>>;

fn recorder(delivery: Delivery) -> (Arc<Calls>, Notifier) {
    let calls = Arc::new(Calls::default());
    let seen = calls.clone();
    let notifier: Notifier = Box::new(move |title, body| {
        seen.lock().unwrap().push((title.to_owned(), body));
        Box::pin(async move { delivery })
    });
    (calls, notifier)
}

fn opted_in(delivery: Delivery) -> (tempfile::TempDir, Arc<Calls>, BedClearNotifications) {
    let config = tempfile::tempdir().unwrap();
    let (calls, notifier) = recorder(delivery);
    let notifications = BedClearNotifications::new(config.path(), notifier);
    notifications.set_enabled(true).unwrap();
    (config, calls, notifications)
}

async fn raise(notifications: &BedClearNotifications, id: &str) -> Outcome {
    notifications.raise(&event(id, "X1C")).await
}

fn shown(notifications: &BedClearNotifications) -> (bool, bool) {
    let status = notifications.status();
    (status.enabled, status.available)
}

fn event(id: &str, printer: &str) -> BedClearEvent {
    BedClearEvent {
        event: id.to_owned(),
        printer: printer.to_owned(),
    }
}

#[test]
fn scrub_keeps_plain_printer_names_and_replaces_file_like_ones() {
    assert_eq!(scrub_printer("  X1C   Left\n"), "X1C Left");
    assert_eq!(scrub_printer("Prusa MK4"), "Prusa MK4");
    for file in CUSTOMER_FILES {
        assert_eq!(scrub_printer(file), GENERIC_PRINTER, "{file}");
    }
    for name in ["", "   ", "DRAGON.STL", "a/b", &"x".repeat(41)] {
        assert_eq!(scrub_printer(name), GENERIC_PRINTER, "{name:?}");
    }
}

#[tokio::test]
async fn customer_file_names_never_enter_a_notification_payload() {
    let (_config, calls, notifications) = opted_in(Delivery::Shown);
    for (at, file) in CUSTOMER_FILES.iter().enumerate() {
        // The file name in the printer slot, and beside a real printer name.
        for printer in [file.to_string(), format!("X1C {file}")] {
            let id = format!("result-{at}-{}", printer.len());
            assert_eq!(
                notifications.raise(&event(&id, &printer)).await,
                Outcome::Shown
            );
        }
    }
    let sent = calls.lock().unwrap();
    assert_eq!(sent.len(), CUSTOMER_FILES.len() * 2);
    for (title, body) in sent.iter() {
        assert_eq!(title, TITLE);
        assert_eq!(
            body,
            "A printer finished. Clear the bed, then confirm it in Today."
        );
        for file in CUSTOMER_FILES {
            let stem = file.rsplit(['/', '\\']).next().unwrap();
            assert!(!title.contains(stem) && !body.contains(stem), "{file}");
        }
    }
    // A payload cannot carry a file name in a field of its own.
    for payload in [
        serde_json::json!({ "event": "r1", "printer": "X1C", "file": "benchy.gcode" }),
        serde_json::json!({ "event": "r1", "printer": "X1C", "title": "dragon.stl" }),
    ] {
        assert!(serde_json::from_value::<BedClearEvent>(payload).is_err());
    }
}

#[tokio::test]
async fn notifications_are_off_until_the_owner_opts_in() {
    let config = tempfile::tempdir().unwrap();
    let load = || BedClearNotifications::new(config.path(), recorder(Delivery::Shown).1);
    let (calls, notifier) = recorder(Delivery::Shown);
    let notifications = BedClearNotifications::new(config.path(), notifier);
    assert_eq!(shown(&notifications), (false, true));
    assert_eq!(raise(&notifications, "r1").await, Outcome::Off);
    assert_eq!(calls.lock().unwrap().len(), 0);
    notifications.set_enabled(true).unwrap();
    assert!(load().status().enabled, "the choice is saved");
    std::fs::write(config.path().join(FILE), b"{ not json").unwrap();
    assert!(!load().status().enabled, "an unreadable choice means off");
}

#[tokio::test]
async fn each_bed_clear_event_raises_at_most_one_notification() {
    let (_config, calls, notifications) = opted_in(Delivery::Shown);
    let n = &notifications;
    let (a, b) = tokio::join!(raise(n, "result-41"), raise(n, "result-41"));
    let mut outcomes = [a, b];
    outcomes.sort_by_key(|outcome| *outcome == Outcome::Shown);
    assert_eq!(outcomes, [Outcome::Duplicate, Outcome::Shown]);
    assert_eq!(raise(n, "result-41").await, Outcome::Duplicate);
    assert_eq!(raise(n, "result-42").await, Outcome::Shown);
    assert_eq!(raise(n, "").await, Outcome::Refused);
    assert_eq!(raise(n, &"r".repeat(129)).await, Outcome::Refused);
    assert_eq!(calls.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn denied_or_missing_service_degrades_to_in_app_only_without_asking_again() {
    for delivery in [Delivery::Denied, Delivery::Unavailable] {
        let (_config, calls, notifications) = opted_in(delivery);
        assert_eq!(raise(&notifications, "r1").await, Outcome::Unavailable);
        assert_eq!(raise(&notifications, "r2").await, Outcome::Unavailable);
        assert_eq!(calls.lock().unwrap().len(), 1, "no retry: {delivery:?}");
        assert_eq!(shown(&notifications), (true, false));
        // Only the owner turning it on again gives the service another try.
        assert!(notifications.set_enabled(true).unwrap().available);
        assert_eq!(raise(&notifications, "r3").await, Outcome::Unavailable);
        assert_eq!(calls.lock().unwrap().len(), 2);
    }
}

#[tokio::test]
async fn a_missing_or_failing_notification_command_is_unavailable_not_a_crash() {
    let run = |program: std::path::PathBuf, arg: &str| {
        let mut command = tokio::process::Command::new(program);
        command.arg(arg);
        deliver(command, std::time::Duration::from_secs(10))
    };
    let test_binary = std::env::current_exe().unwrap();
    let missing = run("pp-desktop-no-such-notifier".into(), "x").await;
    assert_eq!(missing, Delivery::Unavailable);
    assert_eq!(
        run(test_binary.clone(), "--no-such-flag").await,
        Delivery::Unavailable
    );
    assert_eq!(run(test_binary, "--list").await, Delivery::Shown);
}
