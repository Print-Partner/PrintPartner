//! The shipped binary stops on the platform's stop signal and finishes its
//! shutdown: SIGTERM on Unix, Ctrl+Break on Windows.

#[path = "../../pp-storage/tests/common/process.rs"]
mod child_process;
#[path = "../../pp-core/tests/support/release.rs"]
mod release;
#[path = "../../pp-storage/tests/common/scratch.rs"]
mod scratch;
#[path = "support/stop.rs"]
mod stop;

use std::{
    io::{BufRead, BufReader, Read},
    path::PathBuf,
    process::{Child, Stdio},
    time::{Duration, Instant},
};
use stop::{own_process_group, send_stop_signal};

fn server_binary() -> PathBuf {
    if std::env::var_os("NEXTEST_BIN_EXE_pp-server").is_some() {
        child_process::bin_exe("pp-server")
    } else {
        env!("CARGO_BIN_EXE_pp-server").into()
    }
}

/// Ends the test: kills the child so it cannot outlive a failure.
fn fail(child: &mut Child, message: &str) -> ! {
    let _ = child.kill();
    let _ = child.wait();
    panic!("{message}");
}

#[test]
fn stop_signal_finishes_the_shutdown_and_releases_storage() {
    let root = scratch::Scratch::new("pp-stop-signal-");
    let bundle = release::launch(root.join("data")).bundle;
    let mut command = child_process::command(server_binary());
    command
        // Rust-only start with no Node child.
        .env_remove("PP_LISTEN_ADDR")
        .env("PP_DESKTOP_REBUILD", "1")
        .args(["--data".as_ref(), root.join("data").as_os_str()])
        .args(["--web".as_ref(), bundle.web_root.as_os_str()])
        .args(["--commit", &bundle.commit])
        .stdout(Stdio::piped());
    own_process_group(&mut command);
    let mut child = command.spawn().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut origin = String::new();
        let _ = stdout.read_line(&mut origin);
        if sender.send(origin).is_err() {
            return;
        }
        let mut rest = String::new();
        let _ = stdout.read_to_string(&mut rest);
        let _ = sender.send(rest);
    });
    // Startup includes release verification and gateway bind.
    let Ok(origin) = receiver.recv_timeout(Duration::from_secs(60)) else {
        fail(&mut child, "pp-server printed no origin within 60 s");
    };
    if !origin.starts_with("http://") {
        fail(&mut child, &format!("unexpected first line: {origin:?}"));
    }
    // Rust-only starts serve `pp-server bootstrap-url` on Unix (GRE-1293).
    #[cfg(unix)]
    if !root.join("data/.pp-server-bootstrap.sock").exists() {
        fail(
            &mut child,
            "a Rust-only start did not open the sign-in socket",
        );
    }
    send_stop_signal(&child);
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            fail(
                &mut child,
                "pp-server did not stop within 30 s of the stop signal",
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let rest = receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("pp-server stdout closes within 5 s of its exit");
    assert!(status.success(), "{rest}");
    #[cfg(unix)]
    assert!(
        !root.join("data/.pp-server-bootstrap.sock").exists(),
        "shutdown left the sign-in socket behind"
    );
    let receipt: serde_json::Value = serde_json::from_str(rest.trim()).unwrap();
    assert_eq!(receipt["compat_reaped"], true, "{receipt}");
    assert_eq!(receipt["storage_released"], true, "{receipt}");
    assert_eq!(receipt["errors"], serde_json::json!([]), "{receipt}");
}
