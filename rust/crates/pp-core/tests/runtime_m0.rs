use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use hyper_util::rt::TokioIo;
use pp_core::{CoreRuntime, CoreStatus};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

#[path = "runtime_m0/launcher_start.rs"]
mod launcher_start;

#[cfg(feature = "desktop_rebuild")]
#[path = "runtime_m0/watcher_proof.rs"]
mod watcher_proof;

#[cfg(feature = "desktop_rebuild")]
#[path = "runtime_m0/rust_only_drain.rs"]
mod rust_only_drain;

#[cfg(feature = "desktop_rebuild")]
#[path = "runtime_m0/farm_reads.rs"]
mod farm_reads;

#[cfg(feature = "desktop_rebuild")]
#[path = "runtime_m0/send_queue.rs"]
mod send_queue;

#[cfg(feature = "desktop_rebuild")]
#[path = "runtime_m0/source_sync_transition.rs"]
mod source_sync_transition;

#[cfg(feature = "desktop_rebuild")]
#[path = "runtime_m0/plate_export_transition.rs"]
mod plate_export_transition;

#[cfg(feature = "desktop_rebuild")]
#[path = "runtime_m0/kit_bundle_transition.rs"]
mod kit_bundle_transition;

#[cfg(feature = "desktop_rebuild")]
#[path = "runtime_m0/printer_stream.rs"]
mod printer_stream;

#[cfg(feature = "desktop_rebuild")]
#[path = "runtime_m0/checkoff_reconcile.rs"]
mod checkoff_reconcile;

#[cfg(feature = "desktop_rebuild")]
#[path = "runtime_m0/printer_host.rs"]
mod printer_host;

#[cfg(feature = "desktop_rebuild")]
#[path = "runtime_m0/bambu_pin.rs"]
mod bambu_pin;

#[cfg(feature = "desktop_rebuild")]
#[path = "runtime_m0/bambu_handoff_transition.rs"]
mod bambu_handoff_transition;

#[cfg(feature = "desktop_rebuild")]
#[path = "runtime_m0/integration_setup.rs"]
mod integration_setup;

#[cfg(feature = "desktop_rebuild")]
#[path = "runtime_m0/mcp_gateway.rs"]
mod mcp_gateway;

#[cfg(feature = "desktop_rebuild")]
#[path = "support/mcp_gateway.rs"]
mod mcp_gateway_support;

#[path = "support/process.rs"]
mod process;

#[path = "support/process_tree.rs"]
mod process_tree;

#[path = "support/release.rs"]
mod release;
use release::{launch, launch_from_manifest};

/// The Node child's status channel of a Node-backed runtime.
fn compat(runtime: &CoreRuntime) -> tokio::sync::watch::Receiver<CoreStatus> {
    runtime.handle().compat_status().unwrap()
}

async fn request(
    origin: &str,
    path: &str,
    method: &str,
    cookie: Option<&str>,
    host: Option<&str>,
    foreign: Option<&str>,
    body: Option<serde_json::Value>,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let authority = origin.strip_prefix("http://").unwrap();
    let socket = tokio::net::TcpStream::connect(authority).await.unwrap();
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(socket))
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let mut builder = Request::builder()
        .uri(path)
        .method(method)
        .header("host", host.unwrap_or(authority))
        .header("origin", foreign.unwrap_or(origin));
    if let Some(cookie) = cookie {
        builder = builder.header("cookie", cookie);
    }
    let body = if let Some(body) = body {
        builder = builder.header("content-type", "application/json");
        Body::from(body.to_string())
    } else {
        Body::empty()
    };
    let response = sender
        .send_request(builder.body(body).unwrap())
        .await
        .unwrap();
    let (head, body) = response.into_parts();
    let bytes = body.collect().await.unwrap().to_bytes().to_vec();
    (head.status, head.headers, bytes)
}

/// Windows has no POSIX modes, and pp-storage does not inspect ACLs yet (ADR
/// 0015), so a data directory and an ancestor that Everyone may change are
/// admitted. Counterpart of the Unix storage-lease permission refusals in pp-storage; it pins this
/// behaviour so changing it is deliberate.
#[cfg(windows)]
#[test]
fn ticket_t_12_windows_admission_reads_no_posix_modes() {
    let parent = temporary("acl-ancestor");
    let data = parent.join("data");
    pp_os::create_private_dir_all(&data).unwrap();
    for path in [&parent, &data] {
        let granted = std::process::Command::new("icacls")
            .arg(path)
            .args(["/grant", "*S-1-1-0:(OI)(CI)(M)"])
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(granted.success(), "icacls failed: {granted}");
        assert_eq!(pp_os::status_follow(path).unwrap().posix_access(), None);
    }
    drop(pp_storage::lease::StorageLease::acquire(&data).unwrap());
    std::fs::remove_dir_all(&parent).unwrap();
}

/// Redeem the launch bootstrap the way the desktop window does, following no
/// redirect, and return the desktop session cookie.
async fn desktop_cookie(runtime: &mut CoreRuntime) -> String {
    let browser = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let redeemed = browser
        .get(runtime.take_launch_target().unwrap().into_url())
        .send()
        .await
        .unwrap();
    assert_eq!(redeemed.status(), 303);
    let desktop = redeemed.headers()["set-cookie"].to_str().unwrap();
    desktop.split(';').next().unwrap().to_owned()
}

/// The started runtime, or a panic that carries the redacted recent logs, so
/// a hosted failure shows why the child never became ready.
fn started<E: std::fmt::Display>(result: Result<CoreRuntime, E>, data: &Path) -> CoreRuntime {
    result.unwrap_or_else(|error| {
        panic!(
            "runtime start failed: {error:#}\n{}",
            pp_core::recent_logs(data).unwrap_or_else(|error| error.to_string())
        )
    })
}

fn temporary(case: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "pp-{case}-{}",
        hex::encode(rand::random::<[u8; 8]>())
    ))
}

fn copy_directory(source: &std::path::Path, target: &std::path::Path) {
    std::fs::create_dir_all(target).unwrap();
    for entry in std::fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let destination = target.join(entry.file_name());
        if entry.path().is_dir() {
            copy_directory(&entry.path(), &destination);
        } else {
            std::fs::copy(entry.path(), destination).unwrap();
        }
    }
}

// Run as a subprocess so SIGKILL ends the actual Rust owner, not the test runner.
#[tokio::test]
async fn core_process_fixture() {
    let Some(data) = std::env::var_os("PP_CORE_DEATH_FIXTURE") else {
        return;
    };
    let runtime = CoreRuntime::start(launch(data.into())).await.unwrap();
    let state = compat(&runtime).borrow().clone();
    let CoreStatus::Ready { pid, .. } = state else {
        panic!("not ready")
    };
    println!(
        "PP_CORE_READY {}",
        serde_json::json!({"pid":pid,"runtime_dir":runtime.runtime_dir()})
    );
    use std::io::Write;
    std::io::stdout().flush().unwrap();
    std::future::pending::<()>().await;
}

fn pid_has_exited(pid: u32) -> bool {
    !pp_core::process_alive(pid) || matches!(linux_proc_state(pid), Some('Z' | 'X'))
}

fn peer_is_running(peer: &mut std::process::Child) -> bool {
    let state = linux_proc_state(peer.id());
    let unreaped = peer.try_wait().unwrap().is_none();
    unreaped && state.is_none_or(|state| state != 'Z' && state != 'X')
}

fn linux_proc_state(pid: u32) -> Option<char> {
    #[cfg(target_os = "linux")]
    {
        let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let close = text.rfind(')')?;
        text[close + 1..].split_whitespace().next()?.chars().next()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

#[cfg(target_os = "linux")]
fn canonical_node(node: &Path) -> PathBuf {
    let candidate = if node.is_absolute() || node.components().count() > 1 {
        node.to_path_buf()
    } else if let Some(paths) = std::env::var_os("PATH") {
        std::env::split_paths(&paths)
            .map(|directory| directory.join(node))
            .find(|path| path.is_file())
            .unwrap_or_else(|| node.to_path_buf())
    } else {
        node.to_path_buf()
    };
    std::fs::canonicalize(&candidate).unwrap_or(candidate)
}

#[test]
fn core_death_terminates_stopped_node_and_allows_recovery() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    let data = temporary("core-death-live-child");
    let mut core = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "core_process_fixture", "--nocapture"])
        .env("PP_CORE_DEATH_FIXTURE", &data)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut child_pid = None;
    let mut group_peer = None;
    let mut runtime_dir = None;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let output = BufReader::new(core.stdout.take().unwrap());
        let line = output
            .lines()
            .map(Result::unwrap)
            .find(|line| line.contains("PP_CORE_READY "))
            .unwrap();
        let ready: serde_json::Value =
            serde_json::from_str(line.split_once("PP_CORE_READY ").unwrap().1).unwrap();
        let pid = ready["pid"].as_u64().unwrap() as u32;
        child_pid = Some(pid);
        runtime_dir = Some(PathBuf::from(ready["runtime_dir"].as_str().unwrap()));
        // The peer only keeps the group from being orphaned. POSIX would
        // SIGHUP a stopped orphan group. Windows has no process groups; the
        // core's Job Object holds Node.
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            group_peer = Some(
                Command::new("sleep")
                    .arg("600")
                    .process_group(pid as i32)
                    .spawn()
                    .unwrap(),
            );
        }
        // Freeze the child with its DB open to deterministically hold the shutdown window.
        process::stop(pid);
        // waitpid cannot observe this non-child on macOS; ps works on both
        // hosts. NtSuspendProcess has suspended every thread when it returns.
        #[cfg(unix)]
        {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            loop {
                let state = Command::new("ps")
                    .args(["-o", "stat=", "-p", &pid.to_string()])
                    .output()
                    .unwrap();
                if String::from_utf8_lossy(&state.stdout).contains('T') {
                    break;
                }
                assert!(std::time::Instant::now() < deadline, "child did not stop");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        core.kill().unwrap();
        core.wait().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !pid_has_exited(pid) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            pid_has_exited(pid),
            "stopped Node outlived the force-killed owner"
        );
        while group_peer.as_mut().is_some_and(peer_is_running)
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !group_peer.as_mut().is_some_and(peer_is_running),
            "Node group member outlived its owner"
        );
        let caller = tokio::runtime::Runtime::new().unwrap();
        let runtime = started(
            caller.block_on(CoreRuntime::start(launch(data.clone()))),
            &data,
        );
        let state = compat(&runtime).borrow().clone();
        let CoreStatus::Ready { pid: new_pid, .. } = state else {
            panic!("not ready")
        };
        assert_ne!(new_pid, pid);
        #[cfg(target_os = "linux")]
        {
            let node = canonical_node(&launch(data.clone()).bundle.node);
            let exe = std::fs::read_link(format!("/proc/{new_pid}/exe")).unwrap();
            assert_eq!(
                std::fs::canonicalize(&exe).unwrap_or(exe),
                node,
                "recovered child must be the staged node binary"
            );
        }
        #[cfg(not(target_os = "linux"))]
        {
            #[cfg(unix)]
            let comm = Command::new("ps")
                .args(["-o", "comm=", "-p", &new_pid.to_string()])
                .output()
                .unwrap();
            #[cfg(windows)]
            let comm = Command::new("tasklist")
                .args(["/NH", "/FO", "CSV", "/FI", &format!("PID eq {new_pid}")])
                .output()
                .unwrap();
            let comm = String::from_utf8_lossy(&comm.stdout);
            assert!(
                comm.to_ascii_lowercase().contains("node"),
                "recovered child must be node, saw {comm}"
            );
        }
        assert!(caller.block_on(runtime.shutdown()).complete());
        assert!(
            !group_peer.as_mut().is_some_and(peer_is_running),
            "old Node group member survived recovery"
        );
    }));
    let _ = core.kill();
    let _ = core.wait();
    if let Some(pid) = child_pid {
        #[cfg(unix)]
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
        #[cfg(windows)]
        process::kill(pid);
    }
    if let Some(mut peer) = group_peer {
        let _ = peer.kill();
        let _ = peer.wait();
    }
    if let Some(path) = runtime_dir {
        let _ = std::fs::remove_dir_all(path);
    }
    let _ = std::fs::remove_dir_all(data);
    if let Err(error) = result {
        std::panic::resume_unwind(error);
    }
}

#[tokio::test]
async fn ticket_t_4_real_gateway_hidden_status_and_config_cancellation() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let printer_url = format!("http://{}", listener.local_addr().unwrap());
    let mode = Arc::new(AtomicUsize::new(0));
    let served_mode = mode.clone();

    let simulator = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut bytes = [0; 4096];
            let count = stream.read(&mut bytes).await.unwrap();
            let request = String::from_utf8_lossy(&bytes[..count]);
            assert!(request.starts_with("GET /printer/objects/query?"));
            assert!(request.contains("x-api-key: recorded-test-key"));
            seen.fetch_add(1, Ordering::SeqCst);
            let fixture: &[u8] = match served_mode.load(Ordering::SeqCst) {
                1 => include_bytes!("../../../../fixtures/drivers/moonraker/moonraker-error.json"),
                2 => {
                    include_bytes!("../../../../fixtures/drivers/moonraker/moonraker-offline.json")
                }
                _ => {
                    include_bytes!("../../../../fixtures/drivers/moonraker/moonraker-success.json")
                }
            };
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
                fixture.len()
            );
            stream.write_all(header.as_bytes()).await.unwrap();
            stream.write_all(fixture).await.unwrap();
        }
    });
    let data =
        std::env::temp_dir().join(format!("pp-t4-{}", hex::encode(rand::random::<[u8; 8]>())));
    let mut runtime = CoreRuntime::start(launch(data.clone())).await.unwrap();
    let origin = runtime.origin().to_owned();
    let target = runtime.take_launch_target().unwrap().into_url();
    let bootstrap = request(
        &origin,
        target.strip_prefix(&origin).unwrap(),
        "GET",
        None,
        None,
        None,
        None,
    )
    .await;
    assert_eq!(bootstrap.0, StatusCode::SEE_OTHER);
    let cookie = bootstrap.1["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let created = request(&origin,"/api/v1/integrations","POST",Some(cookie),None,None,Some(serde_json::json!({"name":"Isolated simulator","type":"moonraker","config":{"base_url":printer_url,"api_key":"recorded-test-key"}}))).await;
    assert_eq!(
        created.0,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&created.2)
    );
    let item: serde_json::Value = serde_json::from_slice(&created.2).unwrap();
    let id = item["id"].as_str().unwrap();
    assert_eq!(item["config"]["api_key"], "****");
    // No browser/window/request traffic drives the polling loop.
    tokio::time::sleep(Duration::from_millis(2300)).await;
    assert!(calls.load(Ordering::SeqCst) >= 2);
    let count = calls.load(Ordering::SeqCst);
    for alias in ["/api/v1/integrations/"] {
        let response = request(
            &origin,
            &format!("{alias}{id}/status"),
            "GET",
            Some(cookie),
            None,
            None,
            None,
        )
        .await;
        assert_eq!(response.0, StatusCode::OK);
        assert_eq!(response.1["cache-control"], "no-store");
        let body: serde_json::Value = serde_json::from_slice(&response.2).unwrap();
        assert_eq!(body["state"], "printing");
        assert_eq!(body["filename"], "bracket.gcode");
        assert!(!String::from_utf8_lossy(&response.2).contains("recorded-test-key"));
    }
    let head = request(
        &origin,
        &format!("/api/v1/integrations/{id}/status"),
        "HEAD",
        Some(cookie),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(head.0, StatusCode::OK);
    assert_eq!(head.1["cache-control"], "no-store");
    assert!(head.2.is_empty());
    assert!(
        head.1["content-length"]
            .to_str()
            .unwrap()
            .parse::<usize>()
            .unwrap()
            > 0
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        count,
        "Reads must not make another outbound request"
    );
    // A stalled compatibility snapshot must not stall an already-cached read.
    let pid = match compat(&runtime).borrow().clone() {
        CoreStatus::Ready { pid, .. } => pid,
        _ => panic!("backend not ready"),
    };
    process::stop(pid);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let cached_while_node_stopped = tokio::time::timeout(
        Duration::from_millis(300),
        request(
            &origin,
            &format!("/api/v1/integrations/{id}/status"),
            "GET",
            Some(cookie),
            None,
            None,
            None,
        ),
    )
    .await;
    assert!(process::resume(pid));
    assert_eq!(
        cached_while_node_stopped
            .expect("cached read blocked on Node")
            .0,
        StatusCode::OK
    );
    for (fixture_mode, expected) in [(1, "error"), (2, "offline")] {
        mode.store(fixture_mode, Ordering::SeqCst);
        tokio::time::timeout(Duration::from_secs(6), async {
            loop {
                let response = request(
                    &origin,
                    &format!("/api/v1/integrations/{id}/status"),
                    "GET",
                    Some(cookie),
                    None,
                    None,
                    None,
                )
                .await;
                if serde_json::from_slice::<serde_json::Value>(&response.2).unwrap()["state"]
                    == expected
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        })
        .await
        .unwrap();
    }
    mode.store(0, Ordering::SeqCst);
    let control = runtime.handle();
    tokio::time::timeout(Duration::from_millis(300), control.suspend_monitoring())
        .await
        .unwrap();
    let asleep = calls.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(2200)).await;
    assert_eq!(calls.load(Ordering::SeqCst), asleep);
    control.resume_monitoring();
    tokio::time::timeout(Duration::from_secs(2), async {
        while calls.load(Ordering::SeqCst) == asleep {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        request(
            &origin,
            "/__desktop/moonraker-hosts",
            "GET",
            Some(cookie),
            None,
            None,
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(
            &origin,
            &format!("/api/v1/integrations/{id}/status"),
            "GET",
            None,
            None,
            None,
            None
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        request(
            &origin,
            &format!("/api/v1/integrations/{id}"),
            "PATCH",
            Some(cookie),
            None,
            None,
            Some(serde_json::json!({"config":{"enabled":false}}))
        )
        .await
        .0,
        StatusCode::OK
    );
    let count = calls.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(2200)).await;
    assert_eq!(calls.load(Ordering::SeqCst), count);
    let response = request(
        &origin,
        &format!("/api/v1/integrations/{id}/status"),
        "GET",
        Some(cookie),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&response.2).unwrap()["state"],
        "offline"
    );
    assert_eq!(
        request(
            &origin,
            &format!("/api/v1/integrations/{id}"),
            "DELETE",
            Some(cookie),
            None,
            None,
            None
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        request(
            &origin,
            &format!("/api/v1/integrations/{id}/status"),
            "GET",
            Some(cookie),
            None,
            None,
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    let receipt = runtime.shutdown().await;
    assert!(receipt.complete(), "{receipt:?}");
    assert_eq!(calls.load(Ordering::SeqCst), count);
    simulator.abort();
    std::fs::remove_dir_all(data).unwrap();
    println!(
        "ticket_t_4 gateway: hidden polling, existing v1 alias, no request-driven polls, secret isolation, suspend/resume, disable/removal/shutdown passed"
    );
}

#[tokio::test]
async fn gre_335_shared_status_route_keeps_node_path_for_other_printers() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    // Records connections; `reply` is None for a socket that only reads (TLS peer).
    async fn fake(reply: Option<&'static [u8]>) -> (String, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let (calls, tls) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (seen, handshakes) = (calls.clone(), tls.clone());
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut bytes = [0; 4096];
                let count = stream.read(&mut bytes).await.unwrap_or(0);
                seen.fetch_add(1, Ordering::SeqCst);
                if count > 0 && bytes[0] == 0x16 {
                    handshakes.fetch_add(1, Ordering::SeqCst);
                }
                if let Some(reply) = reply {
                    let _ = stream.write_all(reply).await;
                }
            }
        });
        (address, calls, tls)
    }
    async fn get(
        origin: &str,
        cookie: &str,
        id: &str,
    ) -> (StatusCode, serde_json::Value, Duration) {
        let started = std::time::Instant::now();
        let response = request(
            origin,
            &format!("/api/v1/integrations/{id}/status"),
            "GET",
            Some(cookie),
            None,
            None,
            None,
        )
        .await;
        let body = serde_json::from_slice(&response.2).unwrap_or(serde_json::Value::Null);
        (response.0, body, started.elapsed())
    }
    let success = include_bytes!("../../../../fixtures/drivers/moonraker/moonraker-success.json");
    let moonraker_reply: &'static [u8] = Box::leak(
        [
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
                success.len()
            )
            .as_bytes(),
            success,
        ]
        .concat()
        .into_boxed_slice(),
    );
    let (moonraker, moonraker_calls, _) = fake(Some(moonraker_reply)).await;
    let (prusa, prusa_calls, _) = fake(Some(
        b"HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\n\r\n",
    ))
    .await;
    let (tls, tls_calls, tls_handshakes) = fake(None).await;

    let data = std::env::temp_dir().join(format!(
        "pp-gre335-{}",
        hex::encode(rand::random::<[u8; 8]>())
    ));
    let mut runtime = CoreRuntime::start(launch(data.clone())).await.unwrap();
    let origin = runtime.origin().to_owned();
    let target = runtime.take_launch_target().unwrap().into_url();
    let bootstrap = request(
        &origin,
        target.strip_prefix(&origin).unwrap(),
        "GET",
        None,
        None,
        None,
        None,
    )
    .await;
    let cookie = bootstrap.1["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let create = |name: &str, kind: &str, config: serde_json::Value| {
        let (origin, cookie) = (origin.clone(), cookie.clone());
        let body = serde_json::json!({"name": name, "type": kind, "config": config});
        async move {
            let created = request(
                &origin,
                "/api/v1/integrations",
                "POST",
                Some(&cookie),
                None,
                None,
                Some(body),
            )
            .await;
            assert_eq!(
                created.0,
                StatusCode::CREATED,
                "{}",
                String::from_utf8_lossy(&created.2)
            );
            serde_json::from_slice::<serde_json::Value>(&created.2).unwrap()["id"]
                .as_str()
                .unwrap()
                .to_owned()
        }
    };
    let moonraker_id = create(
        "Moonraker",
        "moonraker",
        serde_json::json!({"base_url": format!("http://{moonraker}"), "api_key": "k"}),
    )
    .await;
    let prusa_id = create(
        "PrusaLink",
        "prusalink",
        serde_json::json!({"base_url": format!("http://{prusa}"), "api_key": "k"}),
    )
    .await;
    let tls_id = create(
        "TLS Moonraker",
        "moonraker",
        serde_json::json!({"base_url": format!("https://{tls}"), "api_key": "k"}),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while get(&origin, &cookie, &moonraker_id).await.1["state"] != "printing" {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("Rust watcher serves the plain-HTTP Moonraker host");

    // (1) Healthy snapshot: a non-Moonraker id forwards straight to Node.
    let (status, body, elapsed) = get(&origin, &cookie, &prusa_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        prusa_calls.load(Ordering::SeqCst) >= 1,
        "Node queried PrusaLink"
    );
    println!(
        "gre_335 trace: healthy snapshot, prusalink status={status} via Node in {elapsed:?} body={body}"
    );

    // HTTPS Moonraker stays on Node's on-demand path until GRE-359; Rust never polls it.
    assert_eq!(tls_calls.load(Ordering::SeqCst), 0);
    let (status, body, elapsed) = get(&origin, &cookie, &tls_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        tls_handshakes.load(Ordering::SeqCst) >= 1,
        "Node attempted TLS"
    );
    println!(
        "gre_335 trace: https moonraker status={status} via Node fallback in {elapsed:?} body={body}"
    );

    // A Node stall past the 2 s snapshot deadline keeps Moonraker pollers alive.
    let pid = match compat(&runtime).borrow().clone() {
        CoreStatus::Ready { pid, .. } => pid,
        _ => panic!("backend not ready"),
    };
    process::stop(pid);
    let before = moonraker_calls.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(3500)).await;
    let during = moonraker_calls.load(Ordering::SeqCst);
    let (status, body, _) = get(&origin, &cookie, &moonraker_id).await;
    assert!(process::resume(pid));
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["state"], "printing");
    assert!(
        during > before,
        "pollers kept running through the snapshot timeout"
    );
    println!(
        "gre_335 trace: node stalled 3.5s, moonraker polls {before}->{during}, cached state={}",
        body["state"]
    );

    // An oversized Moonraker row fails only its own id closed; other printers keep routing.
    let oversized_id = create(
        "Oversized",
        "moonraker",
        serde_json::json!({"base_url": format!("http://{}", "a".repeat(5000)), "enabled": true}),
    )
    .await;
    let (status, _, _) = get(&origin, &cookie, &oversized_id).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let (status, body, _) = get(&origin, &cookie, &prusa_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body, _) = get(&origin, &cookie, &moonraker_id).await;
    assert_eq!(
        (status, &body["state"]),
        (StatusCode::OK, &serde_json::json!("printing"))
    );
    println!("gre_335 trace: oversized row=503, prusalink and moonraker unaffected");

    // (2) Over-cap snapshot (above 128 Moonraker hosts): no new pollers, grace for old ones.
    for index in 0..125 {
        create(
            &format!("Disabled {index}"),
            "moonraker",
            serde_json::json!({"base_url": "http://127.0.0.1:9", "enabled": false}),
        )
        .await;
    }
    let (overflow, overflow_calls, _) = fake(Some(moonraker_reply)).await;
    let newest = create(
        "129th enabled HTTP host",
        "moonraker",
        serde_json::json!({"base_url": format!("http://{overflow}"), "enabled": true}),
    )
    .await;
    let calls = prusa_calls.load(Ordering::SeqCst);
    let (status, body, elapsed) = get(&origin, &cookie, &prusa_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(prusa_calls.load(Ordering::SeqCst) > calls);
    assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
    // The 129th host is not proven non-Moonraker, so it must not fall back to Node.
    let (status, body, _) = get(&origin, &cookie, &newest).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(overflow_calls.load(Ordering::SeqCst), 0);
    let (status, body, _) = get(&origin, &cookie, &moonraker_id).await;
    assert_eq!(
        (status, &body["state"]),
        (StatusCode::OK, &serde_json::json!("printing"))
    );
    println!(
        "gre_335 trace: failing snapshot, prusalink status={status} via Node in {elapsed:?}; moonraker still cached"
    );
    // Past the grace period plain-HTTP Moonraker fails closed; other printers and the
    // HTTPS Moonraker host still reach Node.
    tokio::time::sleep(Duration::from_secs(11)).await;
    let (status, _, _) = get(&origin, &cookie, &moonraker_id).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let (status, body, elapsed) = get(&origin, &cookie, &prusa_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let handshakes = tls_handshakes.load(Ordering::SeqCst);
    let (tls_status, tls_body, tls_elapsed) = get(&origin, &cookie, &tls_id).await;
    assert_eq!(tls_status, StatusCode::OK, "{tls_body}");
    assert!(
        tls_handshakes.load(Ordering::SeqCst) > handshakes,
        "Node attempted TLS after grace"
    );
    println!(
        "gre_335 trace: after grace, moonraker=503, prusalink status={status} via Node in {elapsed:?}, https moonraker status={tls_status} via Node in {tls_elapsed:?}"
    );

    let (status, body, _) = get(&origin, &cookie, &newest).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(
        overflow_calls.load(Ordering::SeqCst),
        0,
        "no Node fallback or new poller, even after grace"
    );
    println!("gre_335 trace: 129th enabled HTTP host=503, outbound calls=0 before and after grace");

    let receipt = runtime.shutdown().await;
    assert!(receipt.complete(), "{receipt:?}");
    std::fs::remove_dir_all(data).unwrap();
}

#[tokio::test]
async fn ticket_t_5_staged_release_reuses_the_persisted_desktop_identity() {
    let data =
        std::env::temp_dir().join(format!("pp-t-5-{}", hex::encode(rand::random::<[u8; 8]>())));
    let selected = launch(data.clone());
    let expected_version = selected.bundle.runtime_version.clone();
    let mut runtime = CoreRuntime::start(selected).await.unwrap();
    let origin = runtime.origin().to_owned();
    let target = runtime.take_launch_target().unwrap().into_url();
    let (status, headers, _) = request(
        &origin,
        target.strip_prefix(&origin).unwrap(),
        "GET",
        None,
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let cookie = headers
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let (status, _, body) =
        request(&origin, "/health", "GET", Some(cookie), None, None, None).await;
    assert_eq!(status, StatusCode::OK);
    let health: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(health["ok"], true);
    assert_eq!(health["version"], expected_version);
    let persisted = std::fs::read(data.join("desktop.toml")).unwrap();
    assert!(runtime.shutdown().await.complete());
    let reopened = started(CoreRuntime::start(launch(data.clone())).await, &data);
    assert_eq!(reopened.origin(), origin);
    assert_eq!(std::fs::read(data.join("desktop.toml")).unwrap(), persisted);
    assert!(reopened.shutdown().await.complete());
    assert!(!data.join(".desktop-owner.json").exists());
    assert!(!data.join(".desktop-lease").exists());
    std::fs::remove_dir_all(data).unwrap();
}

#[test]
fn identity_manifest_selects_staged_paths_and_current_version() {
    let root = temporary("identity-manifest");
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let manifest = root.join("bundle-manifest.json");
    for (identity, node, web) in [
        ("release.json", "bin/node", "web"),
        (
            "Resources/desktop-runtime/release.json",
            "MacOS/printpartner-node",
            "Resources/desktop-runtime/web",
        ),
    ] {
        let identity = root.join(identity);
        std::fs::create_dir_all(identity.parent().unwrap()).unwrap();
        std::fs::write(
            &manifest,
            serde_json::json!({"dependencies": {"web_path": web}}).to_string(),
        )
        .unwrap();
        std::fs::write(
            &identity,
            serde_json::json!({
                "node": node,
                "web": web,
                "runtime_version": "4.2.1-web",
                "commit": "f00471f13d2f0e69631d3130e594b9244f93e01d"
            })
            .to_string(),
        )
        .unwrap();
        let selected = launch_from_manifest(root.join("data"), &manifest);
        assert_eq!(selected.bundle.node, root.join(node));
        assert_eq!(selected.bundle.web_root, root.join(web));
        assert_eq!(selected.assets, root.join(web).join("apps/web/dist"));
        assert_eq!(
            selected.bundle.entry,
            root.join(web).join("apps/server/dist/current/desktop.js")
        );
        assert_eq!(selected.bundle.runtime_version, "4.2.1-web");
        assert_eq!(
            selected.bundle.commit,
            "f00471f13d2f0e69631d3130e594b9244f93e01d"
        );
        std::fs::write(&identity, b"invalid json").unwrap();
        assert!(
            std::panic::catch_unwind(|| launch_from_manifest(root.join("data"), &manifest))
                .is_err()
        );
        std::fs::remove_file(identity).unwrap();
        assert!(
            std::panic::catch_unwind(|| launch_from_manifest(root.join("data"), &manifest))
                .is_err()
        );
    }
    std::fs::write(
        &manifest,
        serde_json::json!({
            "dependencies": {"web_path": "."},
            "runtime_version": "4.2.1-web",
            "commit": "f00471f13d2f0e69631d3130e594b9244f93e01d"
        })
        .to_string(),
    )
    .unwrap();
    let selected = launch_from_manifest(root.join("data"), &manifest);
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../web")
        .canonicalize()
        .unwrap();
    assert_eq!(selected.bundle.web_root, source);
    assert_eq!(selected.bundle.runtime_version, "4.2.1-web");
    std::fs::write(&manifest, b"invalid json").unwrap();
    assert!(
        std::panic::catch_unwind(|| launch_from_manifest(root.join("data"), &manifest)).is_err()
    );
    std::fs::remove_file(&manifest).unwrap();
    assert!(
        std::panic::catch_unwind(|| launch_from_manifest(root.join("data"), &manifest)).is_err()
    );
    std::fs::remove_dir_all(root).unwrap();
}
