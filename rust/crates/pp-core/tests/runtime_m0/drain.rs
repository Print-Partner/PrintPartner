use super::{compat, launch, request, temporary};
use axum::http::StatusCode;
use fs2::FileExt;
use pp_compat::CompatExit;
use pp_core::{CoreRuntime, CoreStatus, MUTATION_DRAIN, ShutdownReceipt};
use pp_gateway::ownership::cutover::CUTOVER_FILE;
use serde_json::json;
use std::{fs, path::PathBuf, time::Duration};

#[path = "response_compression.rs"]
mod compression;

async fn isolated_case(name: &str, rebuild: bool) -> Option<PathBuf> {
    isolated_case_for(name, rebuild, Duration::from_secs(240)).await
}

async fn isolated_case_for(name: &str, rebuild: bool, limit: Duration) -> Option<PathBuf> {
    if std::env::var("PP_DRAIN_CASE").ok().as_deref() == Some(name) {
        return Some(PathBuf::from(std::env::var_os("PP_DRAIN_DATA").unwrap()));
    }
    let data = temporary("t3-runtime-drain");
    let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
    child
        .args(["--exact", &format!("drain::{name}"), "--nocapture"])
        .env("PP_DRAIN_CASE", name)
        .env("PP_DRAIN_DATA", &data)
        .env("PP_DESKTOP_REBUILD", if rebuild { "1" } else { "0" })
        .kill_on_drop(true);
    let output = tokio::time::timeout(limit, child.output())
        .await
        .unwrap_or_else(|_| panic!("isolated drain case exceeded {limit:?}"))
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    println!("{stdout}");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("1 passed"), "child ran no tests");
    if name.contains("timeout") {
        assert!(!data.join(CUTOVER_FILE).exists());
        let runtime = super::started(CoreRuntime::start(launch(data.clone())).await, &data);
        let receipt = runtime.shutdown().await;
        assert!(receipt.complete(), "{receipt:?}");
        println!(
            "{}",
            json!({"case": name, "restart_after_owner_exit": receipt})
        );
    }
    fs::remove_dir_all(data).unwrap();
    None
}

fn pid(runtime: &CoreRuntime) -> u32 {
    match *compat(runtime).borrow() {
        CoreStatus::Ready { pid, .. } => pid,
        ref state => panic!("expected ready child: {state:?}"),
    }
}

async fn bootstrap(runtime: &mut CoreRuntime) -> String {
    let url = runtime.take_launch_target().unwrap().into_url();
    let path = url.strip_prefix(runtime.origin()).unwrap();
    let (status, headers, _) = request(runtime.origin(), path, "GET", None, None, None, None).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    headers["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}

fn assert_clean(receipt: &ShutdownReceipt, child: u32) {
    assert!(receipt.complete(), "{receipt:?}");
    assert!(receipt.tracked_idle && receipt.gateway_idle);
    assert_eq!(receipt.compat_exit, Some(CompatExit::Graceful));
    assert!(pp_core::process_group_absent(child));
}

#[tokio::test]
async fn ticket_t_3_drain_runtime_cancels_rejects_and_restarts() {
    let Some(data) = isolated_case(
        "ticket_t_3_drain_runtime_cancels_rejects_and_restarts",
        false,
    )
    .await
    else {
        return;
    };
    let mut runtime = CoreRuntime::start(launch(data.clone())).await.unwrap();
    let child = pid(&runtime);
    let cookie = bootstrap(&mut runtime).await;
    let origin = runtime.origin().to_owned();
    let handle = runtime.handle();
    let work = handle.track_shutdown_work().unwrap();
    let cancelled = work.cancellation();
    let shutdown = tokio::spawn(runtime.shutdown());
    tokio::time::timeout(Duration::from_secs(2), cancelled.cancelled())
        .await
        .unwrap();
    assert!(handle.track_shutdown_work().is_err());
    let lock = fs::File::open(data.join("printpartner.lock")).unwrap();
    assert!(lock.try_lock_exclusive().is_err());
    assert_eq!(
        request(
            &origin,
            "/api/v1/plans",
            "POST",
            Some(&cookie),
            None,
            None,
            Some(json!({}))
        )
        .await
        .0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert!(!shutdown.is_finished());
    drop(work);
    let receipt = tokio::time::timeout(Duration::from_secs(15), shutdown)
        .await
        .unwrap()
        .unwrap();
    assert_clean(&receipt, child);
    lock.try_lock_exclusive().unwrap();
    FileExt::unlock(&lock).unwrap();
    println!(
        "{}",
        json!({"case": "cooperative", "shutdown": receipt, "old_child_absent": true})
    );
    let restarted = super::started(CoreRuntime::start(launch(data.clone())).await, &data);
    assert_ne!(pid(&restarted), child);
    assert!(CoreRuntime::start(launch(data)).await.is_err());
    let next_child = pid(&restarted);
    assert_clean(&restarted.shutdown().await, next_child);
}

async fn tracked_timeout(data: PathBuf) {
    let runtime = CoreRuntime::start(launch(data.clone())).await.unwrap();
    let child = pid(&runtime);
    let handle = runtime.handle();
    let work = handle.track_shutdown_work().unwrap();
    let started = tokio::time::Instant::now();
    let receipt = runtime.shutdown().await;
    let elapsed = started.elapsed();
    assert!(
        elapsed >= MUTATION_DRAIN && elapsed < Duration::from_secs(12),
        "{elapsed:?}"
    );
    assert_eq!(
        serde_json::to_value(&receipt).unwrap(),
        json!({
            "proof_class":"headless_unsigned", "tracked_idle":false, "gateway_idle":true,
            "compat_exit":"graceful", "compat_reaped":true, "gateway_stopped":true,
            "storage_released":false, "marker_removed":false, "runtime_removed":false,
            "errors":["tracked_drain_timed_out", "storage_ownership_retained"]
        })
    );
    assert!(!receipt.complete());
    assert!(pp_core::process_group_absent(child));
    assert!(handle.track_shutdown_work().is_err());
    assert!(work.cancellation().is_cancelled());
    assert!(!data.join(CUTOVER_FILE).exists());
    let lock = fs::File::open(data.join("printpartner.lock")).unwrap();
    assert!(lock.try_lock_exclusive().is_err());
    let error = CoreRuntime::start(launch(data.clone()))
        .await
        .err()
        .expect("timed-out task must retain ownership");
    assert!(
        error.to_string().contains("Closure was not proved"),
        "{error:#}"
    );
    drop(work);
    assert!(CoreRuntime::start(launch(data)).await.is_err());
    println!(
        "{}",
        json!({"case":"tracked_timeout", "shutdown":receipt, "elapsed_ms":elapsed.as_millis(), "restart_error":error.to_string(), "old_child_absent":true})
    );
}

#[tokio::test]
async fn ticket_t_3_drain_runtime_timeout_retains_storage_until_exit() {
    if let Some(data) = isolated_case(
        "ticket_t_3_drain_runtime_timeout_retains_storage_until_exit",
        false,
    )
    .await
    {
        tracked_timeout(data).await;
    }
}

#[tokio::test]
async fn ticket_t_3_drain_runtime_gateway_timeout_reports_incomplete() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let Some(data) = isolated_case(
        "ticket_t_3_drain_runtime_gateway_timeout_reports_incomplete",
        false,
    )
    .await
    else {
        return;
    };
    let mut runtime = CoreRuntime::start(launch(data.clone())).await.unwrap();
    let child = pid(&runtime);
    let cookie = bootstrap(&mut runtime).await;
    let origin = runtime.origin();
    let authority = origin.strip_prefix("http://").unwrap();
    let mut socket = tokio::net::TcpStream::connect(authority).await.unwrap();
    socket.write_all(format!(
        "POST /plans HTTP/1.1\r\nHost: {authority}\r\nOrigin: {origin}\r\nCookie: {cookie}\r\nContent-Type: application/json\r\nContent-Length: 100\r\nExpect: 100-continue\r\n\r\n"
    ).as_bytes()).await.unwrap();
    let mut response = Vec::new();
    tokio::time::timeout(Duration::from_secs(3), async {
        while !response.ends_with(b"\r\n\r\n") {
            response.push(socket.read_u8().await.unwrap());
        }
    })
    .await
    .unwrap();
    assert_eq!(response, b"HTTP/1.1 100 Continue\r\n\r\n");
    let started = tokio::time::Instant::now();
    let receipt = runtime.shutdown().await;
    let elapsed = started.elapsed();
    assert!(
        elapsed >= MUTATION_DRAIN && elapsed < Duration::from_secs(12),
        "{elapsed:?}"
    );
    assert_eq!(
        serde_json::to_value(&receipt).unwrap(),
        json!({
            "proof_class":"headless_unsigned", "tracked_idle":true, "gateway_idle":false,
            "compat_exit":"graceful", "compat_reaped":true, "gateway_stopped":true,
            "storage_released":true, "marker_removed":true, "runtime_removed":true,
            "errors":["gateway_drain_timed_out"]
        })
    );
    assert!(!receipt.complete());
    assert!(pp_core::process_group_absent(child));
    drop(socket);
    println!(
        "{}",
        json!({"case":"gateway_timeout", "shutdown":receipt, "elapsed_ms":elapsed.as_millis()})
    );
}

#[tokio::test]
async fn ticket_t_3_drain_runtime_shares_one_deadline() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let Some(data) = isolated_case("ticket_t_3_drain_runtime_shares_one_deadline", false).await
    else {
        return;
    };
    let mut runtime = CoreRuntime::start(launch(data.clone())).await.unwrap();
    let child = pid(&runtime);
    let cookie = bootstrap(&mut runtime).await;
    let handle = runtime.handle();
    let work = handle.track_shutdown_work().unwrap();
    let origin = runtime.origin().to_owned();
    let authority = origin.strip_prefix("http://").unwrap().to_owned();
    let mut socket = tokio::net::TcpStream::connect(&authority).await.unwrap();
    socket
        .write_all(
            format!(
                "POST /plans HTTP/1.1\r\nHost: {authority}\r\nOrigin: {origin}\r\nCookie: {cookie}\r\nContent-Type: application/json\r\nContent-Length: 100\r\nExpect: 100-continue\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut response = Vec::new();
    tokio::time::timeout(Duration::from_secs(3), async {
        while !response.ends_with(b"\r\n\r\n") {
            response.push(socket.read_u8().await.unwrap());
        }
    })
    .await
    .unwrap();
    assert_eq!(response, b"HTTP/1.1 100 Continue\r\n\r\n");
    let started = tokio::time::Instant::now();
    let receipt = runtime.shutdown().await;
    let elapsed = started.elapsed();
    assert!(
        elapsed >= MUTATION_DRAIN && elapsed < MUTATION_DRAIN + Duration::from_secs(4),
        "live Gateway and tracked work must share one five-second deadline, got {elapsed:?}"
    );
    assert_eq!(
        serde_json::to_value(&receipt).unwrap(),
        json!({
            "proof_class":"headless_unsigned", "tracked_idle":false, "gateway_idle":false,
            "compat_exit":"graceful", "compat_reaped":true, "gateway_stopped":true,
            "storage_released":false, "marker_removed":false, "runtime_removed":false,
            "errors":["tracked_drain_timed_out", "gateway_drain_timed_out", "storage_ownership_retained"]
        })
    );
    assert!(!receipt.complete());
    assert!(pp_core::process_group_absent(child));
    assert!(work.cancellation().is_cancelled());
    assert!(handle.track_shutdown_work().is_err());
    let lock = fs::File::open(data.join("printpartner.lock")).unwrap();
    assert!(lock.try_lock_exclusive().is_err());
    let error = CoreRuntime::start(launch(data.clone()))
        .await
        .err()
        .expect("timed-out drains must retain ownership");
    assert!(
        error.to_string().contains("Closure was not proved"),
        "{error:#}"
    );
    drop(work);
    drop(socket);
    assert!(CoreRuntime::start(launch(data)).await.is_err());
    println!(
        "{}",
        json!({"case":"shared_deadline", "shutdown":receipt, "elapsed_ms":elapsed.as_millis()})
    );
}

include!("repeated_upload.rs");
