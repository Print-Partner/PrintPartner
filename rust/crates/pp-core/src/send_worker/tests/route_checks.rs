//! GRE-1267: the Send now and Send ready checks in the real [`QueueTargets`].
//! Its status port comes from a running gateway whose watchers poll loopback
//! Moonraker and PrusaLink simulators, so `wait_for_idle` reads what the
//! watchers really observed.
use super::*;
use pp_gateway::{Gateway, RustStatus, ServedUi, SignOut};
use pp_storage::Limits;
use pp_testkit::moonraker::{RecordedPrinter, RoutedPrinter};
use serde_json::json;

const WAIT: &str = "wait for Idle or force dispatch";
const MOONRAKER_PRINTING: &[u8] =
    br#"{"result":{"status":{"print_stats":{"state":"printing","filename":"a.gcode"}}}}"#;
const MOONRAKER_IDLE: &[u8] = br#"{"result":{"status":{"print_stats":{"state":"standby"}}}}"#;

/// Storage whose settings link one printer `p-{id}` to each host `id`.
struct Farm {
    root: tempfile::TempDir,
    owner: WriterOwner,
}

impl Farm {
    fn open(hosts: &[Value]) -> Self {
        let root = pp_testkit::private_temp_dir(None).unwrap();
        // The checks only read settings, so plain storage is enough.
        let owner = WriterOwner::open(root.path(), Limits::default()).unwrap().0;
        let printers: Vec<Value> = hosts
            .iter()
            .map(|host| json!({"id": format!("p-{}", host["id"].as_str().unwrap()), "integration_id": host["id"]}))
            .collect();
        let database = rusqlite::Connection::open(root.path().join("print-partner.db")).unwrap();
        for (key, value) in [
            ("feature_toggles", json!({"farm": true})),
            ("printer.fleet", json!(printers)),
            ("integrations", json!(hosts)),
        ] {
            database
                .execute(
                    "INSERT INTO app_settings(tenant_id,key,value) VALUES('default',?1,?2)",
                    rusqlite::params![key, value.to_string()],
                )
                .unwrap();
        }
        Self { root, owner }
    }

    fn exports(&self) -> PathBuf {
        self.root.path().join("exports")
    }
}

/// A gateway started over `farm`'s settings, and the queue checks built on
/// the status port it handed out.
async fn watched(farm: &Farm) -> (Gateway, Arc<QueueTargets>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hosts = Arc::new(crate::printer_status::StoredMoonrakerHosts::new(
        farm.owner.client(),
    ));
    let (_, ready) = tokio::sync::watch::channel(RustStatus::Ready);
    let (port, status) = std::sync::mpsc::channel();
    let gateway = Gateway::start_rust_only(
        listener,
        ServedUi::Replacement(std::sync::Arc::new(std::collections::BTreeMap::from([(
            "index.html".to_owned(),
            std::sync::Arc::from(&b"<!doctype html>"[..]),
        )]))),
        move |status: MoonrakerStatus| {
            port.send(status).unwrap();
            axum::Router::new()
        },
        ready,
        hosts,
        SignOut::EndsRuntime,
    )
    .unwrap();
    let targets = QueueTargets {
        settings: farm.owner.client(),
        exports: farm.exports(),
        status: status.recv().unwrap(),
        wake: Arc::new(Notify::new()),
    };
    (gateway, Arc::new(targets))
}

fn host(id: &str, kind: &str, config: Value) -> Value {
    json!({"id": id, "name": format!("{id} host"), "type": kind, "config": config})
}

/// A queue item for `printer` whose sliced file is staged inside
/// `printer-uploads`, as Add to queue leaves it.
fn staged_item(farm: &Farm, id: &str, printer: &str) -> Value {
    let path = farm
        .exports()
        .join("printer-uploads")
        .join(id)
        .join("a.gcode");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"G28\n").unwrap();
    item(printer, "a.gcode", &path)
}

fn item(printer: &str, filename: &str, path: &Path) -> Value {
    json!({"filename": filename, "artifact_path": path.to_string_lossy(), "printer_id": printer})
}

/// Send now (`idle` false) or Send ready (`idle` true), through the routes'
/// checks.
async fn prepare(targets: &Arc<QueueTargets>, item: &Value, idle: bool) -> Prepared {
    prepare_confirmed(targets, item, idle, None).await
}

/// The same, for a start the user confirmed on the host `confirmed`.
async fn prepare_confirmed(
    targets: &Arc<QueueTargets>,
    item: &Value,
    idle: bool,
    confirmed: Option<HostIdentity>,
) -> Prepared {
    let (targets, item) = (Arc::clone(targets), item.clone());
    tokio::task::spawn_blocking(move || targets.prepare(&item, idle, confirmed.as_ref()))
        .await
        .unwrap()
}

fn refused(status: StatusCode, detail: &str) -> Prepared {
    Prepared::Refused {
        status,
        detail: detail.to_owned(),
    }
}

/// Ready for host `id` of `farm`, as its settings store it.
fn ready(farm: &Farm, id: &str) -> Prepared {
    let host = printer_hosts::integration(&farm.owner.client(), READER_WAIT, id)
        .unwrap()
        .unwrap();
    Prepared::Ready {
        host_name: format!("{id} host"),
        host: host.identity(),
    }
}

/// Waits until the watchers have observed host `id` in `expected`.
async fn heard(targets: &QueueTargets, id: &str, expected: HostState) {
    tokio::time::timeout(Duration::from_secs(30), async {
        while !matches!(
            crate::printer_status::observed(&targets.status, id),
            Observation::Seen { state, .. } if state == expected
        ) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the watchers never saw {id} {expected:?}"))
}

/// Host types a printer may be linked to: both Read types, Bambu, the
/// unported types, and types no build of Print Partner knows.
const KINDS: [&str; 10] = [
    "moonraker",
    "prusalink",
    "bambu",
    "octoprint",
    "spoolman",
    "slicer_sidecar",
    "ai_assistant",
    "home_assistant",
    "resin-vat",
    "",
];

/// Whether [`crate::printer_host::host`] makes `kind` a Read host.
fn read_kind(kind: &str) -> bool {
    let integration = pp_storage::printer_hosts::StoredIntegration {
        id: "h".into(),
        kind: kind.into(),
        base_url: String::new(),
        api_key: None,
        username: String::new(),
        password: None,
        storage: None,
        enabled: true,
    };
    matches!(
        crate::printer_host::host(integration),
        Some(crate::printer_host::Host::Read(_))
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn gre_1267_send_checks_refuse_every_host_that_is_not_read() {
    let printer = RecordedPrinter::start(vec![(200, MOONRAKER_IDLE)]).unwrap();
    let hosts: Vec<Value> = (0..KINDS.len())
        .map(|n| {
            host(
                &format!("h{n}"),
                KINDS[n],
                json!({"base_url": printer.url()}),
            )
        })
        .collect();
    let farm = Farm::open(&hosts);
    let (gateway, targets) = watched(&farm).await;
    // The expected answer comes from the host classification, not a list of
    // types: a type that becomes Read must become sendable here too.
    let mut answers = [0, 0];
    for (n, kind) in KINDS.iter().enumerate() {
        let item = staged_item(&farm, &format!("q{n}"), &format!("p-h{n}"));
        let read = read_kind(kind);
        answers[usize::from(read)] += 1;
        let detail = format!("Upload is not supported for {kind}");
        for idle in [false, true] {
            let prepared = prepare(&targets, &item, idle).await;
            match (read, idle) {
                (true, false) => assert_eq!(prepared, ready(&farm, &format!("h{n}")), "{kind:?}"),
                // Send ready on a Read host waits on the watchers instead.
                (true, true) => assert!(
                    matches!(
                        &prepared,
                        Prepared::Ready { .. }
                            | Prepared::Refused {
                                status: StatusCode::CONFLICT,
                                ..
                            }
                    ),
                    "{kind:?}: {prepared:?}"
                ),
                (false, _) => assert_eq!(
                    prepared,
                    refused(StatusCode::BAD_REQUEST, &detail),
                    "{kind:?} idle={idle}"
                ),
            }
        }
    }
    assert!(answers[0] > 0 && answers[1] > 0, "{answers:?}");
    gateway.stop().await.unwrap();
    assert!(
        printer
            .request_lines()
            .iter()
            .all(|line| line.starts_with("GET ")),
        "the checks never send: {:?}",
        printer.request_lines()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn gre_1267_send_ready_waits_for_the_watchers_to_see_idle() {
    let printing = RecordedPrinter::start(vec![(200, MOONRAKER_PRINTING)]).unwrap();
    let idle = RecordedPrinter::start(vec![(200, MOONRAKER_IDLE)]).unwrap();
    let prusa_status = json!({"printer": {"state": "PRINTING"}}).to_string();
    let prusa = RoutedPrinter::start(vec![(
        "/api/v1/status".into(),
        200,
        prusa_status.into_bytes(),
    )])
    .unwrap();
    let farm = Farm::open(&[
        host("busy", "moonraker", json!({"base_url": printing.url()})),
        host("idle", "moonraker", json!({"base_url": idle.url()})),
        host(
            "mk4",
            "prusalink",
            json!({"base_url": prusa.url(), "username": "maker", "password": "not-a-real-secret"}),
        ),
        // The watchers hold an HTTPS host but never connect to it.
        host(
            "tls",
            "moonraker",
            json!({"base_url": "https://printer.invalid"}),
        ),
    ]);
    let (gateway, targets) = watched(&farm).await;
    for (id, state) in [
        ("busy", HostState::Printing),
        ("idle", HostState::Idle),
        ("mk4", HostState::Printing),
    ] {
        heard(&targets, id, state).await;
    }
    let printing_now = || {
        refused(
            StatusCode::CONFLICT,
            &format!("Printer is printing — {WAIT}"),
        )
    };
    let unavailable = || {
        refused(
            StatusCode::CONFLICT,
            &format!("Printer status is unavailable — {WAIT}"),
        )
    };
    for (id, expected) in [
        ("busy", printing_now()),
        ("mk4", printing_now()),
        ("idle", ready(&farm, "idle")),
        ("tls", unavailable()),
    ] {
        let item = staged_item(&farm, &format!("q-{id}"), &format!("p-{id}"));
        assert_eq!(prepare(&targets, &item, true).await, expected, "{id}");
        // Send now dispatches without waiting for Idle.
        assert_eq!(
            prepare(&targets, &item, false).await,
            ready(&farm, id),
            "{id}"
        );
        // GRE-2554: a start confirmed on another host is refused for that,
        // whatever the present host's status is.
        let shown = HostIdentity::new("moonraker", id, "http://127.0.0.1:1");
        for idle in [true, false] {
            assert_eq!(
                prepare_confirmed(&targets, &item, idle, Some(shown.clone())).await,
                Prepared::ConnectionChanged,
                "{id} {idle}"
            );
        }
        let Prepared::Ready { host, .. } = ready(&farm, id) else {
            unreachable!()
        };
        assert_eq!(
            prepare_confirmed(&targets, &item, true, Some(host)).await,
            expected,
            "{id}"
        );
    }

    // Once the watchers are gone nothing is observed, so even the idle
    // printer waits.
    gateway.stop().await.unwrap();
    let item = staged_item(&farm, "q-after", "p-idle");
    assert_eq!(prepare(&targets, &item, true).await, unavailable());
    for simulator in [&printing, &idle] {
        let lines = simulator.request_lines();
        assert!(
            lines.iter().all(|line| line.starts_with("GET ")),
            "{lines:?}"
        );
    }
    let lines = prusa.request_lines();
    assert!(
        lines.iter().all(|line| line.starts_with("GET ")),
        "{lines:?}"
    );
}

/// The watchers follow the settings about a second late. An idle reading from
/// a host's old address must not approve a send to its new one.
#[tokio::test(flavor = "multi_thread")]
async fn gre_2492_send_ready_never_uses_the_idle_reading_of_the_old_address() {
    let old = RecordedPrinter::start(vec![(200, MOONRAKER_IDLE)]).unwrap();
    let new = RecordedPrinter::start(vec![(200, MOONRAKER_PRINTING)]).unwrap();
    let farm = Farm::open(&[host("moon", "moonraker", json!({"base_url": old.url()}))]);
    let (gateway, targets) = watched(&farm).await;
    heard(&targets, "moon", HostState::Idle).await;
    let item = staged_item(&farm, "q1", "p-moon");
    assert_eq!(prepare(&targets, &item, true).await, ready(&farm, "moon"));
    assert_eq!(targets.availability("p-moon"), Availability::Idle);

    let moved = json!([host("moon", "moonraker", json!({"base_url": new.url()}))]);
    rusqlite::Connection::open(farm.root.path().join("print-partner.db"))
        .unwrap()
        .execute(
            "UPDATE app_settings SET value=?1 WHERE tenant_id='default' AND key='integrations'",
            [moved.to_string()],
        )
        .unwrap();
    let conflict =
        |status: &str| refused(StatusCode::CONFLICT, &format!("Printer {status} — {WAIT}"));
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        assert_ne!(targets.availability("p-moon"), Availability::Idle);
        let answer = prepare(&targets, &item, true).await;
        if answer == conflict("is printing") {
            break;
        }
        assert_eq!(answer, conflict("status is unavailable"));
        assert!(
            std::time::Instant::now() < deadline,
            "never read the new address"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Send now does not wait for Idle, and names the new address.
    assert_eq!(prepare(&targets, &item, false).await, ready(&farm, "moon"));
    gateway.stop().await.unwrap();
    for line in [old.request_lines(), new.request_lines()].concat() {
        assert!(line.starts_with("GET "), "the checks never send: {line}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn gre_1267_send_checks_take_only_a_sliced_file_staged_in_printer_uploads() {
    let printer = RecordedPrinter::start(vec![(200, MOONRAKER_IDLE)]).unwrap();
    let farm = Farm::open(&[host(
        "moon",
        "moonraker",
        json!({"base_url": printer.url()}),
    )]);
    let (gateway, targets) = watched(&farm).await;
    let invalid = refused(StatusCode::BAD_REQUEST, INVALID_ARTIFACT);

    let staged = staged_item(&farm, "q1", "p-moon");
    assert_eq!(
        prepare(&targets, &staged, false).await,
        ready(&farm, "moon")
    );
    let path = PathBuf::from(staged["artifact_path"].as_str().unwrap());

    // Under `exports` but outside `printer-uploads`, and outside `exports`.
    let loose = farm.exports().join("a.gcode");
    std::fs::write(&loose, b"G28\n").unwrap();
    let outside = farm.root.path().join("a.gcode");
    std::fs::write(&outside, b"G28\n").unwrap();
    for path in [&loose, &outside] {
        let item = item("p-moon", "a.gcode", path);
        assert_eq!(prepare(&targets, &item, false).await, invalid, "{path:?}");
    }
    // A link inside `printer-uploads` to a file outside `exports`.
    #[cfg(unix)]
    {
        let link = path.with_file_name("b.gcode");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let item = item("p-moon", "b.gcode", &link);
        assert_eq!(prepare(&targets, &item, false).await, invalid);
    }
    // A staged directory is not a file.
    let directory = item("p-moon", "a.gcode", path.parent().unwrap());
    assert_eq!(
        prepare(&targets, &directory, false).await,
        Prepared::Missing
    );
    // Only sliced files print.
    let unsliced = item("p-moon", "a.stl", &path);
    assert_eq!(
        prepare(&targets, &unsliced, false).await,
        refused(StatusCode::BAD_REQUEST, NOT_SLICED)
    );

    // Requeue copies the staged file into a directory of its own.
    let Restaged::Copied(copy) = targets.restage(&staged).unwrap() else {
        panic!("copy expected")
    };
    let copy = PathBuf::from(copy);
    assert_ne!(copy.parent(), path.parent());
    assert_eq!(std::fs::read(&copy).unwrap(), std::fs::read(&path).unwrap());
    // Over the send limit it copies nothing; a file deleted after the
    // checks is Missing, not an error.
    let large = path.with_file_name("large.gcode");
    std::fs::File::create(&large)
        .unwrap()
        .set_len(MAX_FILE_BYTES + 1)
        .unwrap();
    let staging = std::fs::read_dir(farm.exports().join("printer-uploads"))
        .unwrap()
        .count();
    assert_eq!(
        restage(&farm.exports(), &large).unwrap(),
        Restaged::Refused {
            status: StatusCode::BAD_REQUEST,
            detail: TOO_LARGE.into()
        }
    );
    std::fs::remove_file(&large).unwrap();
    assert_eq!(restage(&farm.exports(), &large).unwrap(), Restaged::Missing);
    let after = std::fs::read_dir(farm.exports().join("printer-uploads"))
        .unwrap()
        .count();
    assert_eq!(after, staging, "no directory left behind");

    // With no confirmed connection, a missing file takes precedence over
    // a missing printer. Requeue has nothing to copy.
    std::fs::remove_file(&path).unwrap();
    assert_eq!(targets.restage(&staged).unwrap(), Restaged::Missing);
    for idle in [false, true] {
        assert_eq!(prepare(&targets, &staged, idle).await, Prepared::Missing);
    }
    let elsewhere = item("p-gone", "a.gcode", &path);
    assert_eq!(
        prepare(&targets, &elsewhere, false).await,
        Prepared::Missing
    );
    gateway.stop().await.unwrap();
}

async fn check_missing_file(current: &str, confirmed: &str, expected: Prepared) {
    let farm = Farm::open(&[host("moon", "moonraker", json!({"base_url": current}))]);
    let (gateway, targets) = watched(&farm).await;
    let staged = staged_item(&farm, "q1", "p-moon");
    std::fs::remove_file(staged["artifact_path"].as_str().unwrap()).unwrap();
    let shown = HostIdentity::new("moonraker", "moon", confirmed);
    for idle in [false, true] {
        assert_eq!(
            prepare_confirmed(&targets, &staged, idle, Some(shown.clone())).await,
            expected,
            "wait_for_idle={idle}"
        );
    }
    gateway.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn gre_2586_changed_connection_precedes_a_missing_file() {
    let first = RecordedPrinter::start(vec![(200, MOONRAKER_IDLE)]).unwrap();
    let second = RecordedPrinter::start(vec![(200, MOONRAKER_IDLE)]).unwrap();
    check_missing_file(second.url(), first.url(), Prepared::ConnectionChanged).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn gre_2586_confirmed_connection_still_reports_a_missing_file() {
    let printer = RecordedPrinter::start(vec![(200, MOONRAKER_IDLE)]).unwrap();
    check_missing_file(printer.url(), printer.url(), Prepared::Missing).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn gre_1250_bambu_dispatch_check_refuses_before_artifact_read() {
    let (broker, _) = pp_testkit::bambu::idle_printer("synthetic-code", "FIXTURE01")
        .await
        .unwrap();
    let farm = Farm::open(&[host(
        "bambu",
        "bambu",
        json!({
            "host": "127.0.0.1",
            "port": broker.addr.port(),
            "serial": "FIXTURE01",
            "access_code": "synthetic-code",
        }),
    )]);
    let (gateway, targets) = watched(&farm).await;
    let missing = farm
        .exports()
        .join("printer-uploads")
        .join("missing")
        .join("plate.gcode");
    assert!(!missing.exists());
    let item = item("p-bambu", "plate.gcode", &missing);
    for idle in [false, true] {
        assert_eq!(
            prepare(&targets, &item, idle).await,
            refused(StatusCode::BAD_REQUEST, "Upload is not supported for bambu"),
            "idle={idle}"
        );
    }
    gateway.stop().await.unwrap();
    assert!(broker.log().is_empty(), "{:?}", broker.log());
}
