//! [`StoredCancels`] against a loopback Moonraker simulator and a stored
//! Bambu row: the expected print is cancelled with one POST, a changed or
//! finished print is refused after the status read with no POST, and a
//! status-only printer is refused before any connection (GRE-1128).
use super::*;
use pp_storage::{Limits, WriterOwner};
use pp_testkit::moonraker::RoutedPrinter;
use serde_json::{Value, json};

const QUERY: &str = "/printer/objects/query?print_stats&virtual_sdcard";
const CANCEL: &str = "/printer/print/cancel";

fn status(state: &str, filename: &str) -> Vec<u8> {
    json!({"result": {"status": {
        "print_stats": {"state": state, "filename": filename, "print_duration": 125.6},
        "virtual_sdcard": {"progress": 0.4},
    }}})
    .to_string()
    .into_bytes()
}

/// Storage linking `p-moon` to the simulator at `url` and `p-bambu` to a
/// Bambu host, and the cancels over it.
fn stored(url: &str) -> (tempfile::TempDir, WriterOwner, StoredCancels) {
    let root = pp_testkit::private_temp_dir(None).unwrap();
    let owner = WriterOwner::open(root.path(), Limits::default()).unwrap().0;
    let database = rusqlite::Connection::open(root.path().join("print-partner.db")).unwrap();
    let settings: [(&str, Value); 2] = [
        (
            "printer.fleet",
            json!([{"id": "p-moon", "integration_id": "moon"},
                   {"id": "p-bambu", "integration_id": "bambu"},
                   {"id": "p-loose"}]),
        ),
        (
            "integrations",
            json!([{"id": "moon", "type": "moonraker", "config": {"base_url": url}},
                   {"id": "bambu", "type": "bambu", "config": {
                       "host": "127.0.0.1", "serial": "FIXTURE01", "access_code": "synthetic"}}]),
        ),
    ];
    for (key, value) in settings {
        database
            .execute(
                "INSERT INTO app_settings(tenant_id,key,value) VALUES('default',?1,?2)",
                rusqlite::params![key, value.to_string()],
            )
            .unwrap();
    }
    let cancels = StoredCancels {
        settings: owner.client(),
        sends: Arc::new(HostSends::new().unwrap()),
    };
    (root, owner, cancels)
}

fn posts(printer: &RoutedPrinter) -> Vec<String> {
    let lines = printer.request_lines().into_iter();
    lines.filter(|line| line.starts_with("POST")).collect()
}

async fn benchy(cancels: &StoredCancels) -> HostCancel {
    cancels.cancel("p-moon".into(), "benchy.gcode".into()).await
}

#[tokio::test]
async fn expected_print_is_cancelled_with_one_post() {
    let ok = br#"{"result":"ok"}"#.to_vec();
    let routes = vec![
        (QUERY.into(), 200, status("printing", "benchy.gcode")),
        (CANCEL.into(), 200, ok),
    ];
    let printer = RoutedPrinter::start(routes).unwrap();
    let (_root, _owner, cancels) = stored(printer.url());
    assert_eq!(cancels.check("p-moon"), Ok(()));
    let cancelled = HostCancel::Cancelled {
        filename: "benchy.gcode".into(),
        printed_seconds: Some(126),
    };
    assert_eq!(benchy(&cancels).await, cancelled);
    assert_eq!(posts(&printer), [format!("POST {CANCEL} HTTP/1.1")]);
}

#[tokio::test]
async fn changed_or_finished_print_sends_no_cancel() {
    let changed = CancelRefusal::ChangedJob {
        actual: Some("other.gcode".into()),
    };
    let idle = CancelRefusal::NotPrinting("idle".into());
    for (state, filename, refused) in [
        ("printing", "other.gcode", changed),
        ("standby", "benchy.gcode", idle),
    ] {
        let routes = vec![
            (QUERY.into(), 200, status(state, filename)),
            (CANCEL.into(), 200, b"{}".to_vec()),
        ];
        let printer = RoutedPrinter::start(routes).unwrap();
        let (_root, _owner, cancels) = stored(printer.url());
        assert_eq!(
            benchy(&cancels).await,
            HostCancel::Refused(refused),
            "{state}"
        );
        assert!(posts(&printer).is_empty(), "{state}");
    }
}

#[tokio::test]
async fn status_only_unlinked_and_offline_printers_send_nothing() {
    let printer = RoutedPrinter::start(vec![]).unwrap();
    let (_root, _owner, cancels) = stored(printer.url());
    assert_eq!(
        cancels.check("p-bambu"),
        Err(CancelRefusal::Unsupported(STATUS_ONLY.into()))
    );
    let bambu = cancels
        .cancel("p-bambu".into(), "benchy.gcode".into())
        .await;
    assert_eq!(
        bambu,
        HostCancel::Refused(CancelRefusal::Unsupported(STATUS_ONLY.into()))
    );
    assert_eq!(cancels.check("p-loose"), Err(CancelRefusal::NotLinked));
    assert_eq!(cancels.check("p-none"), Err(CancelRefusal::PrinterNotFound));
    assert!(printer.request_lines().is_empty());
    let url = printer.url().to_owned();
    drop(printer);
    let (_root, _owner, cancels) = stored(&url);
    let offline = benchy(&cancels).await;
    assert!(matches!(
        offline,
        HostCancel::Refused(CancelRefusal::Offline(_))
    ));
}
