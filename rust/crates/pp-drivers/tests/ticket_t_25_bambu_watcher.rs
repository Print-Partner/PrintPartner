//! GRE-1176: the status watchers keep one long-lived MQTT session per
//! enabled, pinned Bambu host, under the same lifecycle as the Moonraker and
//! PrusaLink pollers. Simulated broker only; the broker log shows every packet
//! the watcher sent.
use pp_drivers::{
    bambu::{
        CERTIFICATE_CHANGED, Config, Driver, Fingerprint, PUSHALL_SPACING, Session,
        status_from_print,
    },
    moonraker::{Host, HostKind, PrinterHostState, PrinterObservations, Transition, Watchers},
};
use pp_net::outbound::{HttpGuard, Resolution, Resolver, SystemResolver};
use pp_testkit::bambu::{Broker, Identity, Reply, Script};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::broadcast;

const CODE: &str = "synthetic-code";
const SERIAL: &str = "FIXTURE01";
const PUSHALL: &str =
    r#"PUBLISH device/FIXTURE01/request {"pushing":{"sequence_id":"0","command":"pushall"}}"#;

fn printing() -> Vec<u8> {
    std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fixtures/drivers/bambu/pushall-printing.json"
    ))
    .unwrap()
}

fn watchers() -> Watchers {
    let guard = HttpGuard::new(Arc::new(SystemResolver), Duration::from_secs(2), 1 << 20).unwrap();
    Watchers::with_guard(guard, Duration::from_millis(20)).without_node_fallback()
}

fn bambu(id: &str, broker: &Broker, pin: Result<Fingerprint, String>, enabled: bool) -> Host {
    let config = json!({"host": "127.0.0.1", "port": broker.addr.port(), "serial": SERIAL, "access_code": CODE});
    Host {
        id: id.into(),
        base_url: "127.0.0.1".into(),
        api_key: None,
        enabled,
        kind: HostKind::Bambu {
            config: Config::from_stored(&config),
            pin,
        },
    }
}

/// A broker that answers pushall with the recorded printing report, then
/// `after`.
async fn printer(after: Vec<Reply>) -> (Broker, Identity) {
    let identity = Identity::generate().unwrap();
    let mut script = Script::reporting(CODE, SERIAL, &printing());
    script.replies.extend(after);
    (
        Broker::start(identity.clone(), script).await.unwrap(),
        identity,
    )
}

fn change(print: Value) -> Reply {
    Reply::Publish {
        topic: format!("device/{SERIAL}/report"),
        payload: json!({ "print": print }).to_string().into_bytes(),
    }
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting until {what}"));
}

fn count(broker: &Broker, line: &str) -> usize {
    broker.log().iter().filter(|seen| *seen == line).count()
}

/// The watcher sent only what a status read needs.
fn status_only(broker: &Broker) {
    for line in broker.log() {
        assert!(
            [
                "TCP",
                "TLS",
                "CONNECT bblp access code",
                "SUBSCRIBE device/FIXTURE01/report",
                PUSHALL,
                "PINGREQ"
            ]
            .contains(&line.as_str()),
            "the printer saw {line}"
        );
    }
}

/// Watches `broker`'s printer as `x1c`, pinned to `identity`, with its
/// transitions subscribed before the first report.
async fn watching(
    watchers: &mut Watchers,
    broker: &Broker,
    identity: &Identity,
) -> (PrinterObservations, broadcast::Receiver<Transition>) {
    let observations = watchers.observations();
    let changes = observations.transitions();
    watchers
        .replace(vec![bambu("x1c", broker, Ok(identity.fingerprint), true)])
        .await
        .unwrap();
    (observations, changes)
}

fn full_report() -> Value {
    serde_json::from_slice::<Value>(&printing()).unwrap()["print"].clone()
}

#[tokio::test]
async fn ticket_t_25_bambu_watcher_merges_changes_into_the_full_report() {
    let (broker, identity) = printer(vec![change(json!({"mc_percent": 77}))]).await;
    let mut watchers = watchers();
    let observations = watchers.observations();
    watchers
        .replace(vec![bambu("x1c", &broker, Ok(identity.fingerprint), true)])
        .await
        .unwrap();

    let full = status_from_print(&full_report());
    assert_eq!(full.state, PrinterHostState::Printing);
    until("the change is merged", || {
        observations
            .latest("x1c")
            .is_some_and(|status| status.progress == Some(77.0))
    })
    .await;
    let merged = observations.latest("x1c").unwrap();
    assert_eq!(
        (merged.state, &merged.filename, merged.message.as_deref()),
        (
            PrinterHostState::Printing,
            &full.filename,
            full.message.as_deref()
        ),
        "a change keeps every field it does not carry"
    );
    assert!(observations.last_heard("x1c").is_some());

    watchers.stop().await;
    assert!(observations.latest("x1c").is_none());
    assert_eq!(count(&broker, PUSHALL), 1);
    status_only(&broker);
}

#[tokio::test]
async fn ticket_t_25_bambu_watcher_never_pins_and_never_trusts_a_changed_certificate() {
    let (broker, _) = printer(Vec::new()).await;
    let (quiet, identity) = printer(Vec::new()).await;
    let other = Identity::generate().unwrap();
    let mut watchers = watchers();
    let observations = watchers.observations();
    let unpinned = "Certificate not pinned yet. Run Test connection in Settings.";
    watchers
        .replace(vec![
            bambu("unpinned", &quiet, Err(unpinned.into()), true),
            bambu("changed", &broker, Ok(other.fingerprint), true),
            bambu("off", &quiet, Ok(identity.fingerprint), false),
        ])
        .await
        .unwrap();

    let message = |id: &str| observations.latest(id).and_then(|status| status.message);
    assert_eq!(message("unpinned").as_deref(), Some(unpinned));
    assert_eq!(message("off").as_deref(), Some("Integration disabled"));
    until("the changed certificate is refused", || {
        message("changed").as_deref() == Some(CERTIFICATE_CHANGED)
    })
    .await;
    watchers.stop().await;

    assert!(
        quiet.log().is_empty(),
        "the unpinned and disabled hosts never connected: {:?}",
        quiet.log()
    );
    let log = broker.log();
    assert!(
        log.iter()
            .all(|line| line == "TCP" || line == "TLS refused"),
        "the changed certificate's TLS handshake failed before CONNECT: {log:?}"
    );
}

#[tokio::test]
async fn ticket_t_25_bambu_reconnect_awaits_a_fresh_report_without_a_second_pushall() {
    let (broker, identity) = printer(vec![Reply::Close]).await;
    let guard = HttpGuard::new(Arc::new(SystemResolver), Duration::from_secs(2), 1 << 20).unwrap();
    // A slower cadence keeps the reconnect well after the offline report.
    let mut watchers =
        Watchers::with_guard(guard, Duration::from_millis(300)).without_node_fallback();
    let (observations, mut changes) = watching(&mut watchers, &broker, &identity).await;

    // Printing, offline when the printer closes the session, then awaiting a
    // fresh report once the watcher reconnects: the held one may be stale.
    let mut states = Vec::new();
    let mut heard = None;
    until("the reconnected session awaits a fresh report", || {
        while let Ok(change) = changes.try_recv() {
            if change.status.state == PrinterHostState::Offline {
                heard = observations.last_heard("x1c");
            }
            states.push(change.status.state);
        }
        states.ends_with(&[
            PrinterHostState::Printing,
            PrinterHostState::Offline,
            PrinterHostState::Unknown,
        ])
    })
    .await;
    let awaiting = observations.latest("x1c").unwrap();
    assert_eq!(awaiting.message.as_deref(), Some("Awaiting status"));
    assert!(heard.is_some());
    assert_eq!(
        observations.last_heard("x1c"),
        heard,
        "awaiting a report is not hearing from the printer"
    );
    assert_eq!(count(&broker, "CONNECT bblp access code"), 2);
    assert_eq!(
        count(&broker, PUSHALL),
        1,
        "pushall is sent at most every five minutes"
    );
    watchers.stop().await;
    status_only(&broker);
}

/// Resolves every name to this computer, but panics on its second call.
#[derive(Default)]
struct PanicsOnce(AtomicUsize);

impl Resolver for PanicsOnce {
    fn resolve(&self, _: String) -> Resolution {
        let call = self.0.fetch_add(1, Ordering::SeqCst) + 1;
        assert_ne!(call, 2, "injected resolver panic");
        Box::pin(async { Ok(vec![[127, 0, 0, 1].into()]) })
    }
}

#[tokio::test]
async fn gre_2537_a_bambu_read_that_panics_keeps_the_pushall_spacing() {
    let (broker, identity) = printer(vec![Reply::Close]).await;
    let resolver = Arc::new(PanicsOnce::default());
    let guard = HttpGuard::new(resolver.clone(), Duration::from_secs(2), 1 << 20).unwrap();
    let mut watchers =
        Watchers::with_guard(guard, Duration::from_millis(20)).without_node_fallback();
    let mut host = bambu("x1c", &broker, Ok(identity.fingerprint), true);
    let config = json!({"host": "printer.test", "port": broker.addr.port(), "serial": SERIAL, "access_code": CODE});
    host.kind = HostKind::Bambu {
        config: Config::from_stored(&config),
        pin: Ok(identity.fingerprint),
    };
    watchers.replace(vec![host.clone()]).await.unwrap();
    until("the read panics", || resolver.0.load(Ordering::SeqCst) >= 2).await;
    // The gateway reads the settings again every second.
    for _ in 0..3 {
        watchers.replace(vec![host.clone()]).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    until("the next session subscribes", || {
        count(&broker, "SUBSCRIBE device/FIXTURE01/report") >= 2
    })
    .await;
    // A pushall would follow the subscription at once.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(count(&broker, PUSHALL), 1);
    watchers.stop().await;
    status_only(&broker);
}

/// A session can end in a panic, which skips whatever its end would have done. A request can
/// also go out later than it was due, and the next one is due five minutes after it was sent.
#[tokio::test]
async fn gre_2537_a_pushall_sent_late_counts_however_its_session_ends() {
    let (broker, identity) = printer(vec![]).await;
    let guard = HttpGuard::new(Arc::new(SystemResolver), Duration::from_secs(2), 1 << 20).unwrap();
    let config = json!({"host": "127.0.0.1", "port": broker.addr.port(), "serial": SERIAL, "access_code": CODE});
    let driver = Arc::new(Driver::new(guard, Config::from_stored(&config).unwrap()));
    let session = Arc::new(tokio::sync::Mutex::new(Session::default()));
    let awaiting = Arc::new(AtomicUsize::new(0));
    // Panics on the first report, just after the pushall that asked for it.
    let panics = || {
        let (driver, session, awaiting) = (driver.clone(), session.clone(), awaiting.clone());
        tokio::spawn(async move {
            let mut session = session.lock().await;
            driver
                .watch(identity.fingerprint, &mut session, |_, heard| {
                    assert!(!heard, "injected report panic");
                    awaiting.fetch_add(1, Ordering::SeqCst);
                })
                .await;
        })
    };
    let skip = async |time| {
        tokio::time::pause();
        tokio::time::advance(time).await;
        tokio::time::resume();
    };
    let started = tokio::time::Instant::now();
    assert!(panics().await.unwrap_err().is_panic());
    assert_eq!(count(&broker, PUSHALL), 1);
    skip(PUSHALL_SPACING - Duration::from_secs(10)).await;
    let second = panics();
    until("the second session awaits its report", || {
        awaiting.load(Ordering::SeqCst) == 2
    })
    .await;
    assert!(
        started.elapsed() < PUSHALL_SPACING,
        "the second pushall must still be waiting"
    );
    // About 15 seconds past the time it was due.
    skip(Duration::from_secs(25)).await;
    assert!(second.await.unwrap_err().is_panic());
    assert_eq!(count(&broker, PUSHALL), 2);
    skip(PUSHALL_SPACING - Duration::from_secs(8)).await;
    let third = panics();
    until("the third session awaits its report", || {
        awaiting.load(Ordering::SeqCst) == 3
    })
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    third.abort();
    assert_eq!(count(&broker, PUSHALL), 2);
}

/// A change report carries `gcode_state` when the state changes, but little
/// else. Only the answer to the session's own pushall is a base: a change
/// before it, in the first session or after a reconnect inside the pushall
/// spacing, is never published or counted as heard.
#[tokio::test]
async fn ticket_t_25_bambu_a_change_only_report_is_never_the_base() {
    let identity = Identity::generate().unwrap();
    let finish = json!({"print": {"gcode_state": "FINISH"}})
        .to_string()
        .into_bytes();
    let mut script = Script::reporting(CODE, SERIAL, &printing());
    // Before SUBACK on every connection.
    script.retained = Some(finish.clone());
    script.replies.push(Reply::Close);
    let broker = Broker::start(identity.clone(), script.clone())
        .await
        .unwrap();
    // After SUBACK too, from the reconnect on, when no pushall goes out.
    script.after_suback = vec![finish];
    let guard = HttpGuard::new(Arc::new(SystemResolver), Duration::from_secs(2), 1 << 20).unwrap();
    let mut watchers =
        Watchers::with_guard(guard, Duration::from_millis(300)).without_node_fallback();
    let (observations, mut changes) = watching(&mut watchers, &broker, &identity).await;

    let mut seen = Vec::new();
    let mut heard = None;
    until("the reconnected session awaits the pushall answer", || {
        while let Ok(change) = changes.try_recv() {
            if change.status.state == PrinterHostState::Offline {
                heard = observations.last_heard("x1c");
                broker.script(script.clone());
            }
            seen.push(change.status);
        }
        let states: Vec<_> = seen.iter().map(|status| status.state.clone()).collect();
        states.ends_with(&[
            PrinterHostState::Printing,
            PrinterHostState::Offline,
            PrinterHostState::Unknown,
        ])
    })
    .await;
    // The reconnected session got the change before and after SUBACK and
    // sent no pushall; it keeps awaiting instead of showing a bare FINISH.
    tokio::time::sleep(Duration::from_millis(500)).await;
    while let Ok(change) = changes.try_recv() {
        seen.push(change.status);
    }
    let published: Vec<_> = seen
        .iter()
        .filter(|status| {
            !matches!(
                status.state,
                PrinterHostState::Unknown | PrinterHostState::Offline
            )
        })
        .collect();
    assert_eq!(published.len(), 1, "{seen:?}");
    assert_eq!(
        published[0].message.as_deref(),
        Some("Printing frame_x.3mf"),
        "the base is the pushall answer, not the earlier FINISH"
    );
    assert_eq!(
        observations.latest("x1c").unwrap().message.as_deref(),
        Some("Awaiting status")
    );
    assert_eq!(
        observations.last_heard("x1c"),
        heard,
        "a change report before the base is not hearing from the printer"
    );
    assert_eq!(count(&broker, PUSHALL), 1);
    assert_eq!(count(&broker, "CONNECT bblp access code"), 2);
    watchers.stop().await;
    status_only(&broker);
}

#[tokio::test]
async fn ticket_t_25_bambu_suspend_ends_the_session_and_resume_starts_one() {
    let (broker, identity) = printer(Vec::new()).await;
    let mut watchers = watchers();
    let observations: PrinterObservations = watchers.observations();
    let hosts = vec![bambu("x1c", &broker, Ok(identity.fingerprint), true)];
    for _ in 0..5 {
        watchers.replace(hosts.clone()).await.unwrap();
    }
    until("the printer reports", || {
        observations.last_heard("x1c").is_some()
    })
    .await;
    assert_eq!(
        count(&broker, "TCP"),
        1,
        "a repeated snapshot keeps the session"
    );

    // Suspend is an empty snapshot; resume is the hosts again.
    watchers.replace(Vec::new()).await.unwrap();
    assert!(observations.latest("x1c").is_none());
    let suspended = broker.log().len();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        broker.log().len(),
        suspended,
        "a suspended watcher stays silent"
    );

    watchers.replace(hosts).await.unwrap();
    until("the resumed watcher reports", || {
        observations
            .latest("x1c")
            .is_some_and(|status| status.state == PrinterHostState::Printing)
    })
    .await;
    assert_eq!(count(&broker, "TCP"), 2);
    watchers.stop().await;
    status_only(&broker);
}

#[tokio::test]
async fn ticket_t_25_bambu_session_outlives_its_keep_alive_on_pings() {
    let (broker, identity) = printer(Vec::new()).await;
    let mut watchers = watchers();
    let (observations, mut changes) = watching(&mut watchers, &broker, &identity).await;
    until("the printer reports", || {
        observations.last_heard("x1c").is_some()
    })
    .await;

    // Past the 30 s keep alive, the 15 s PINGREQs keep one session open.
    tokio::time::sleep(Duration::from_secs(35)).await;
    let mut states = Vec::new();
    while let Ok(change) = changes.try_recv() {
        states.push(change.status.state);
    }
    assert!(!states.contains(&PrinterHostState::Offline), "{states:?}");
    assert_eq!(count(&broker, "TCP"), 1);
    assert_eq!(count(&broker, "PINGREQ"), 2);
    watchers.stop().await;
    status_only(&broker);
}
