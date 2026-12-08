//! GRE-1679: which runtime has the Share on network switch, on a real start.
//! The desktop launcher on macOS, Linux and Windows (GRE-1680) has it and
//! starts with it off; the standalone server (the Docker install) has none
//! and never reads the saved choice. No test
//! here opens a network socket: with nobody able to sign in, the LAN listener
//! refuses before it binds.
#![cfg(feature = "desktop_rebuild")]

#[path = "support/desktop_http.rs"]
mod desktop_http;
#[path = "support/release.rs"]
mod release;

use pp_core::{CoreRuntime, PlainHttpApproved, ShareFailure};
use reqwest::{StatusCode, header};
use serde_json::Value;
use std::{path::Path, time::Duration};

const WAIT: Duration = Duration::from_secs(15);
const FILE: &str = "share-on-network.json";
/// The systems whose launcher has the switch: macOS and Linux (GRE-1679)
/// and Windows (GRE-1680).
const HAS_SWITCH: bool = cfg!(any(
    target_os = "macos",
    target_os = "linux",
    target_os = "windows"
));

#[tokio::test]
async fn ticket_gre_1679_only_the_desktop_own_install_has_the_share_switch() {
    let data = tempfile::tempdir().unwrap();
    let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
    child
        .args(["--ignored", "--exact", "share_switch_in_child"])
        .env("PP_SHARE_SWITCH_DATA", data.path().join("data"))
        .env("PP_DESKTOP_REBUILD", "1")
        .kill_on_drop(true);
    let result = tokio::time::timeout(Duration::from_secs(120), child.output())
        .await
        .expect("share switch proof timed out")
        .unwrap();
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert!(
        result.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(
        stdout.contains("1 passed"),
        "the child did not run: {stdout}"
    );
}

enum Start {
    Desktop,
    Server,
}

async fn start(data: &Path, mode: Start) -> CoreRuntime {
    let mut input = release::launch(data.to_owned());
    input.bundle.node = data.join("not-a-node-executable");
    let runtime = match mode {
        Start::Desktop => CoreRuntime::start_for_launcher(input).await,
        Start::Server => CoreRuntime::start_for_server(input, None).await,
    }
    .expect("start on a disposable data directory without Node");
    assert!(runtime.rust_only());
    runtime
}

/// `GET /__runtime` through the window's own session.
async fn runtime_report(runtime: &mut CoreRuntime) -> Value {
    let (client, cookie) = desktop_http::connect(runtime, WAIT).await;
    let response = client
        .get(format!("{}/__runtime", runtime.origin()))
        .header(header::ORIGIN, runtime.origin())
        .header(header::COOKIE, cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    response.json().await.unwrap()
}

async fn stop(runtime: CoreRuntime) {
    let outcome = tokio::time::timeout(WAIT, runtime.shutdown())
        .await
        .expect("runtime did not stop");
    assert!(outcome.complete(), "{outcome:?}");
}

#[tokio::test]
#[ignore = "runs as a subprocess with the Rust launcher gate enabled"]
async fn share_switch_in_child() {
    let data = std::path::PathBuf::from(std::env::var_os("PP_SHARE_SWITCH_DATA").unwrap());

    // A fresh own install: the switch exists, is off, and nothing is saved.
    let mut desktop = start(&data, Start::Desktop).await;
    let switch = desktop.handle().share_on_network();
    assert_eq!(switch.is_some(), HAS_SWITCH, "macOS, Linux and Windows");
    let Some(switch) = switch else {
        // A system without the switch: nothing to turn on, and a saved "on"
        // opens nothing.
        stop(desktop).await;
        std::fs::write(data.join(FILE), br#"{"version":1,"enabled":true}"#).unwrap();
        let mut desktop = start(&data, Start::Desktop).await;
        assert!(desktop.handle().share_on_network().is_none());
        assert!(!desktop.lan_control().status().enabled);
        assert!(runtime_report(&mut desktop).await.get("lan").is_none());
        stop(desktop).await;
        return;
    };
    assert_eq!(switch.shared(), None);
    assert_eq!(switch.shares_at_next_start(), Some(false));
    assert!(!desktop.lan_control().status().enabled);
    assert!(!data.join(FILE).exists());
    assert!(runtime_report(&mut desktop).await.get("lan").is_none());
    // No account exists yet, so nothing on the network could sign in: the
    // switch refuses before any socket is bound and saves nothing. A machine
    // with no home-network address is refused for that reason first.
    let refused = switch.turn_on(PlainHttpApproved).await;
    assert!(
        matches!(
            refused,
            Err(ShareFailure::NeedsSignIn | ShareFailure::NoHomeNetwork)
        ),
        "{refused:?}"
    );
    assert_eq!(switch.shared(), None);
    assert!(!data.join(FILE).exists());
    drop(switch);
    stop(desktop).await;

    // A saved "on" does not open the listener while nobody could sign in,
    // and startup leaves the saved choice as it found it.
    let saved = br#"{"version":1,"enabled":true}"#;
    std::fs::write(data.join(FILE), saved).unwrap();
    let mut desktop = start(&data, Start::Desktop).await;
    let switch = desktop.handle().share_on_network().unwrap();
    assert_eq!(switch.shared(), None);
    assert_eq!(switch.shares_at_next_start(), Some(true));
    drop(switch);
    assert!(runtime_report(&mut desktop).await.get("lan").is_none());
    stop(desktop).await;
    assert_eq!(std::fs::read(data.join(FILE)).unwrap(), saved);

    // The standalone server on the same data: no switch, and the saved
    // choice opens nothing.
    let mut server = start(&data, Start::Server).await;
    assert!(server.handle().share_on_network().is_none());
    assert!(!server.lan_control().status().enabled);
    assert!(runtime_report(&mut server).await.get("lan").is_none());
    stop(server).await;
    assert_eq!(std::fs::read(data.join(FILE)).unwrap(), saved);
}
