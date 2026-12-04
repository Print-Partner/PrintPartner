#![cfg(test)]

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use tokio_util::sync::CancellationToken;

use super::platform::test_support;

/// Exits 0 when stdin closes.
const STAY: &str = "process.stdin.on('end', () => process.exit(0)); process.stdin.resume(); console.log('stay-ready');";

/// `script` after [`test_support::SERVE`], so it can call `serve(server, path)`.
fn served(script: &str) -> &'static str {
    Box::leak(format!("{}{script}", test_support::SERVE).into_boxed_str())
}

struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "pp-t2-{label}-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(root.join("data")).unwrap();
        std::fs::create_dir_all(root.join("runtime")).unwrap();
        Self { root }
    }

    fn pidfile(&self) -> PathBuf {
        self.root.join("pids")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Ok(text) = std::fs::read_to_string(self.pidfile()) {
            for pid in text.lines().filter_map(|line| line.parse().ok()) {
                super::drain::reap_process_group(pid);
            }
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn wall_fuse(limit: Duration) -> CancellationToken {
    let token = CancellationToken::new();
    let cancel = token.clone();
    std::thread::spawn(move || {
        std::thread::sleep(limit);
        cancel.cancel();
    });
    token
}

fn recorded_pids(path: &Path) -> Vec<u32> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.parse().ok())
        .collect()
}

fn live_pids(path: &Path) -> Vec<u32> {
    recorded_pids(path)
        .into_iter()
        .filter(|pid| super::drain::process_alive(*pid))
        .collect()
}

fn ignore_child(_: &Path, _: u32) -> anyhow::Result<()> {
    Ok(())
}

fn bundle(scratch: &Scratch) -> super::Bundle {
    super::Bundle {
        node: scratch.root.join("node"),
        entry: scratch.root.join("desktop.js"),
        web_root: scratch.root.join("web"),
        runtime_version: "ticket-t-2-unreleased".into(),
        commit: "ticket-t-2-unreleased".into(),
    }
}

fn release_spec(scratch: &Scratch) -> super::SpawnSpec {
    let storage_lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(scratch.root.join("lease"))
        .unwrap();
    super::SpawnSpec {
        account_pin: super::DesktopAccountPin::Disabled,
        bundle: super::release::MeasuredBundle::unchecked(bundle(scratch)),
        data_dir: scratch.root.join("data"),
        runtime_dir: scratch.root.join("runtime"),
        setup_padding: String::new(),
        storage_lock,
        port: 0,
        gateway_rate_limit: false,
        settings: Vec::new(),
        before_setup: Box::new(ignore_child),
    }
}

fn shell_spec(scratch: &Scratch) -> super::ShellSpec {
    super::ShellSpec {
        script: STAY,
        bundle: bundle(scratch),
        data_dir: scratch.root.join("data"),
        runtime_dir: scratch.root.join("runtime"),
        pidfile: scratch.pidfile(),
        setup_padding: "test".into(),
        port: 0,
    }
}

async fn wait_status(
    status: &mut tokio::sync::watch::Receiver<super::Status>,
    ready: impl Fn(&super::Status) -> bool,
) {
    let fuse = wall_fuse(Duration::from_secs(8));
    loop {
        if ready(&status.borrow()) {
            return;
        }
        tokio::select! {
            biased;
            _ = fuse.cancelled() => panic!("status stayed {:?} for 8s wall time", *status.borrow()),
            changed = status.changed() => {
                changed.unwrap_or_else(|_| panic!("supervisor ended at {:?}", *status.borrow()));
            }
        }
    }
}

async fn wait_live(path: &Path, expected_records: usize) {
    let fuse = wall_fuse(Duration::from_secs(8));
    loop {
        let recorded = recorded_pids(path);
        let live = live_pids(path);
        if recorded.len() >= expected_records && live.len() == 1 {
            return;
        }
        tokio::select! {
            biased;
            _ = fuse.cancelled() => panic!(
                "expected {expected_records} spawns and 1 live child, recorded={recorded:?} live={live:?}"
            ),
            _ = tokio::task::yield_now() => {}
        }
    }
}

async fn shutdown(supervisor: super::Supervisor) -> super::CompatExit {
    let fuse = wall_fuse(Duration::from_secs(8));
    tokio::select! {
        biased;
        _ = fuse.cancelled() => panic!("shutdown exceeded 8s wall time"),
        result = supervisor.shutdown() => result.expect("supervisor shutdown"),
    }
}

#[tokio::test]
async fn ticket_t_3_drain_supervisor_shutdown_reports_graceful_exit() {
    let scratch = Scratch::new("graceful");
    let supervisor =
        super::Supervisor::launch_shell(shell_spec(&scratch), super::SupervisorConfig::default())
            .unwrap();
    wait_live(&scratch.pidfile(), 1).await;
    pump_until(|| {
        diagnostic_rows(&scratch)
            .iter()
            .any(|row| row["event"] == "compat_output")
    })
    .await;
    assert_eq!(shutdown(supervisor).await, super::CompatExit::Graceful);
    assert!(live_pids(&scratch.pidfile()).is_empty());
}

const READY: &str = r#"const http=require("node:http"); const input=require("node:readline").createInterface({input:process.stdin}); input.on("close",()=>process.exit(0)); input.once("line",line=>{const setup=JSON.parse(line); serve(http.createServer((req,res)=>{res.setHeader("Content-Type","application/json"); res.end(JSON.stringify({ok:true,version:"ticket-t-2-unreleased",release:{commit:"ticket-t-2-unreleased"}}));}), setup.socket_path);});"#;

#[tokio::test]
async fn ticket_t_3_drain_supervisor_crash_after_disarm_is_not_graceful() {
    let scratch = Scratch::new("disarmed-crash");
    let supervisor = super::Supervisor::launch_shell(
        super::ShellSpec {
            script: served(READY),
            ..shell_spec(&scratch)
        },
        super::SupervisorConfig::default(),
    )
    .unwrap();
    let mut status = supervisor.handle.status.clone();
    wait_status(&mut status, |state| {
        matches!(state, super::Status::Ready { .. })
    })
    .await;
    let pid = match *status.borrow() {
        super::Status::Ready { pid, .. } => pid,
        _ => unreachable!(),
    };
    supervisor.disarm_restarts();
    test_support::kill_child(pid);
    wait_status(&mut status, |state| matches!(state, super::Status::Stopped)).await;
    assert!(!supervisor.stop.is_cancelled());
    assert!(live_pids(&scratch.pidfile()).is_empty());
    assert_eq!(recorded_pids(&scratch.pidfile()), vec![pid]);
    assert_eq!(shutdown(supervisor).await, super::CompatExit::Interrupted);
}

#[tokio::test]
async fn ticket_t_3_drain_supervisor_recovered_crash_can_shutdown_gracefully() {
    let scratch = Scratch::new("recovered-crash");
    let supervisor = super::Supervisor::launch_shell(
        super::ShellSpec {
            script: served(READY),
            ..shell_spec(&scratch)
        },
        super::SupervisorConfig::default(),
    )
    .unwrap();
    let mut status = supervisor.handle.status.clone();
    wait_status(&mut status, |state| {
        matches!(state, super::Status::Ready { .. })
    })
    .await;
    let first = recorded_pids(&scratch.pidfile())[0];
    test_support::kill_child(first);
    wait_status(
        &mut status,
        |state| matches!(state, super::Status::Ready { pid, .. } if *pid != first),
    )
    .await;
    supervisor.disarm_restarts();
    assert_eq!(shutdown(supervisor).await, super::CompatExit::Graceful);
    assert_eq!(recorded_pids(&scratch.pidfile()).len(), 2);
    assert!(live_pids(&scratch.pidfile()).is_empty());
}

#[tokio::test]
async fn ticket_t_3_drain_supervisor_shutdown_reports_forced_exit() {
    let scratch = Scratch::new("forced");
    let spec = super::ShellSpec {
        script: "process.on('SIGTERM', () => {}); console.log('term-trap-ready'); setInterval(() => {}, 1e9)",
        ..shell_spec(&scratch)
    };
    let supervisor =
        super::Supervisor::launch_shell(spec, super::SupervisorConfig::default()).unwrap();
    wait_live(&scratch.pidfile(), 1).await;
    pump_until(|| {
        diagnostic_rows(&scratch)
            .iter()
            .any(|row| row["event"] == "compat_output")
    })
    .await;
    let started = std::time::Instant::now();
    assert_eq!(
        supervisor.shutdown().await.unwrap(),
        super::CompatExit::Forced
    );
    assert!(started.elapsed() >= super::drain::SIGTERM_GRACE);
    assert!(live_pids(&scratch.pidfile()).is_empty());
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn ticket_t_2_shutdown_cancels_pending_restart() {
    let scratch = Scratch::new("shutdown");
    let wall = std::time::Instant::now();
    let supervisor = super::Supervisor::start_with_config(
        release_spec(&scratch),
        super::SupervisorConfig::default(),
    )
    .unwrap();
    let mut status = supervisor.handle.status.clone();
    wait_status(&mut status, |state| {
        matches!(state, super::Status::Backoff { .. })
    })
    .await;
    let mark = tokio::time::Instant::now();
    supervisor.disarm_restarts();
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        mark.elapsed(),
        Duration::ZERO,
        "pending restart timer kept running after controlled shutdown"
    );
    assert!(
        matches!(*supervisor.handle.status.borrow(), super::Status::Stopped),
        "controlled shutdown left the restart timer running: {:?}",
        *supervisor.handle.status.borrow()
    );
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(
        matches!(*supervisor.handle.status.borrow(), super::Status::Stopped),
        "restart timer fired during the drain window: {:?}",
        *supervisor.handle.status.borrow()
    );
    shutdown(supervisor).await;
    assert!(wall.elapsed() < Duration::from_secs(8));
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn ticket_t_2_repeated_start_stop_no_duplicate_child() {
    let scratch = Scratch::new("restart");
    let wall = std::time::Instant::now();
    let startup_ack_count = || {
        diagnostic_rows(&scratch)
            .iter()
            .filter(|row| row["event"] == "compat_output")
            .count()
    };
    tokio::time::resume();
    for nth in 1..=3 {
        let supervisor = super::Supervisor::launch_shell(
            super::ShellSpec {
                script: "let started = false; const input = require('node:readline').createInterface({ input: process.stdin }); input.once('line', () => { started = true; console.log('started'); }); input.on('close', () => process.exit(started ? 0 : 1));",
                ..shell_spec(&scratch)
            },
            super::SupervisorConfig::default(),
        )
        .unwrap();
        wait_live(&scratch.pidfile(), nth).await;
        pump_until(|| startup_ack_count() == nth).await;
        assert_eq!(startup_ack_count(), nth);
        assert_eq!(
            live_pids(&scratch.pidfile()).len(),
            1,
            "start left more than one child alive"
        );
        shutdown(supervisor).await;
        assert!(
            live_pids(&scratch.pidfile()).is_empty(),
            "stop left a child alive: {:?}",
            live_pids(&scratch.pidfile())
        );
    }
    assert_eq!(
        recorded_pids(&scratch.pidfile()).len(),
        3,
        "repeated start/stop spawned a duplicate child: {:?}",
        recorded_pids(&scratch.pidfile())
    );
    assert_eq!(startup_ack_count(), 3);
    let rows = diagnostic_rows(&scratch);
    assert_eq!(
        rows.iter()
            .filter(|row| row["event"] == "compat_reaped")
            .count(),
        3
    );
    assert_eq!(
        rows.iter()
            .filter(|row| row["event"] == "compat_failure")
            .count(),
        0
    );
    assert!(wall.elapsed() < Duration::from_secs(8));
}

// Unix only until GRE-1203: on Windows the startup probe waits up to 2 s for
// the child's dial, and the child's pipe stdio blocks paused-clock auto-advance.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn ticket_t_3_drain_readiness_timeout_no_leaked_task() {
    let scratch = Scratch::new("ready");
    let wall = std::time::Instant::now();
    let supervisor =
        super::Supervisor::launch_shell(shell_spec(&scratch), super::SupervisorConfig::default())
            .unwrap();
    let mut status = supervisor.handle.status.clone();
    let fuse = wall_fuse(Duration::from_secs(8));
    let mut resumed = false;
    loop {
        let state = status.borrow().clone();
        if matches!(state, super::Status::Stopping) && !resumed {
            // The readiness budget is virtual. Reaping the child is real.
            tokio::time::resume();
            resumed = true;
        }
        if matches!(state, super::Status::Backoff { .. }) {
            break;
        }
        tokio::select! {
            biased;
            _ = fuse.cancelled() => panic!("readiness timeout did not settle from {state:?}"),
            changed = status.changed() => {
                changed.unwrap_or_else(|_| panic!("supervisor ended at {:?}", *status.borrow()));
            }
        }
    }
    assert_eq!(
        recorded_pids(&scratch.pidfile()).len(),
        1,
        "readiness timeout spawned more than one child: {:?}",
        recorded_pids(&scratch.pidfile())
    );
    assert!(
        live_pids(&scratch.pidfile()).is_empty(),
        "readiness timeout left the child alive: {:?}",
        live_pids(&scratch.pidfile())
    );
    if resumed {
        tokio::time::pause();
    }
    let mark = tokio::time::Instant::now();
    supervisor.disarm_restarts();
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        mark.elapsed(),
        Duration::ZERO,
        "readiness timeout left the restart timer running"
    );
    assert_eq!(
        recorded_pids(&scratch.pidfile()).len(),
        1,
        "restart timer survived readiness timeout: {:?}",
        recorded_pids(&scratch.pidfile())
    );
    assert!(
        live_pids(&scratch.pidfile()).is_empty(),
        "restart timer leaked a child: {:?}",
        live_pids(&scratch.pidfile())
    );
    assert!(
        matches!(*supervisor.handle.status.borrow(), super::Status::Stopped),
        "restart task still running after readiness timeout: {:?}",
        *supervisor.handle.status.borrow()
    );
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(recorded_pids(&scratch.pidfile()).len(), 1);
    assert!(
        matches!(*supervisor.handle.status.borrow(), super::Status::Stopped),
        "restart timer fired during the drain window"
    );
    assert_eq!(shutdown(supervisor).await, super::CompatExit::Interrupted);
    assert!(live_pids(&scratch.pidfile()).is_empty());
    assert!(wall.elapsed() < Duration::from_secs(8));
    let rows = diagnostic_rows(&scratch);
    let failure = rows
        .iter()
        .find(|row| row["event"] == "compat_failure")
        .unwrap();
    assert_eq!(failure["reason"], "readiness_timeout");
    assert!(failure["termination"].is_null());
}

fn diagnostic_rows(scratch: &Scratch) -> Vec<serde_json::Value> {
    let mut rows = Vec::new();
    for index in (0..=6).rev() {
        let name = if index == 0 {
            "desktop.jsonl".to_owned()
        } else {
            format!("desktop.{index}.jsonl")
        };
        let text = match std::fs::read_to_string(scratch.root.join("data/logs").join(name)) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => panic!("failed to read diagnostic log: {error}"),
        };
        rows.extend(
            text.lines()
                .map(|row| serde_json::from_str::<serde_json::Value>(row).unwrap()),
        );
    }
    rows
}

#[test]
fn ticket_t_2_diagnostic_rows_include_rotated_raw_records_chronologically() {
    let scratch = Scratch::new("rotated-diagnostics");
    let directory = scratch.root.join("data/logs");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("desktop.6.jsonl"),
        "{\"time\":1,\"event\":\"compat_starting\",\"unknown_private_field\":\"must_remain_visible\"}\n",
    )
    .unwrap();
    std::fs::write(
        directory.join("desktop.1.jsonl"),
        "{\"time\":2,\"event\":\"compat_ready\"}\n{\"time\":3,\"event\":\"compat_failure\"}\n",
    )
    .unwrap();
    std::fs::write(
        directory.join("desktop.jsonl"),
        "{\"time\":4,\"event\":\"compat_crash_guard\"}\n",
    )
    .unwrap();

    assert_eq!(
        diagnostic_rows(&scratch),
        vec![
            serde_json::json!({"time":1,"event":"compat_starting","unknown_private_field":"must_remain_visible"}),
            serde_json::json!({"time":2,"event":"compat_ready"}),
            serde_json::json!({"time":3,"event":"compat_failure"}),
            serde_json::json!({"time":4,"event":"compat_crash_guard"}),
        ]
    );
}

#[tokio::test]
async fn ticket_t_2_crash_diagnostics_preserve_exit_without_backend_secrets() {
    let scratch = Scratch::new("crash-facts");
    let mut spec = shell_spec(&scratch);
    spec.script = r#"require("node:readline").createInterface({ input: process.stdin }).once("line", () => { require("node:fs").writeSync(1, '{"level":50,"event":"desktop_start_failed","message":"SECRET_TOKEN_PRIVATE_PATH"}\n'); process.exit(7); });"#;
    let supervisor =
        super::Supervisor::launch_shell(spec, super::SupervisorConfig::default()).unwrap();
    let mut status = supervisor.handle.status.clone();
    wait_status(&mut status, |state| {
        matches!(state, super::Status::Backoff { .. })
    })
    .await;
    supervisor.disarm_restarts();
    shutdown(supervisor).await;
    assert!(live_pids(&scratch.pidfile()).is_empty());
    let rows = diagnostic_rows(&scratch);
    let failure = rows
        .iter()
        .find(|row| row["event"] == "compat_failure")
        .unwrap();
    assert_eq!(failure["reason"], "child_exit");
    assert_eq!(
        failure["termination"],
        serde_json::json!({"kind":"exit_code","value":7})
    );
    assert!(rows.iter().any(|row| row["event"] == "compat_start_failed"));
    assert!(
        !serde_json::to_string(&rows)
            .unwrap()
            .contains("SECRET_TOKEN_PRIVATE_PATH")
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn ticket_t_3_drain_never_started_child_is_graceful() {
    let scratch = Scratch::new("spawn-facts");
    let supervisor = super::Supervisor::start_with_config(
        release_spec(&scratch),
        super::SupervisorConfig::default(),
    )
    .unwrap();
    let mut status = supervisor.handle.status.clone();
    wait_status(&mut status, |state| {
        matches!(state, super::Status::Backoff { .. })
    })
    .await;
    supervisor.disarm_restarts();
    assert_eq!(shutdown(supervisor).await, super::CompatExit::Graceful);
    let rows = diagnostic_rows(&scratch);
    let failure = rows
        .iter()
        .find(|row| row["event"] == "compat_failure")
        .unwrap();
    assert_eq!(failure["reason"], "spawn_failed");
    assert!(failure["termination"].is_null());
    assert!(
        !serde_json::to_string(&rows)
            .unwrap()
            .contains(scratch.root.to_str().unwrap())
    );
}

#[tokio::test]
async fn ticket_t_2_crash_signal_is_distinct_from_parent_cleanup() {
    let scratch = Scratch::new("signal-facts");
    let mut spec = shell_spec(&scratch);
    spec.script = "require('node:readline').createInterface({ input: process.stdin }).once('line', () => process.kill(process.pid, 'SIGTERM'));";
    let supervisor =
        super::Supervisor::launch_shell(spec, super::SupervisorConfig::default()).unwrap();
    let mut status = supervisor.handle.status.clone();
    wait_status(&mut status, |state| {
        matches!(state, super::Status::Backoff { .. })
    })
    .await;
    supervisor.disarm_restarts();
    shutdown(supervisor).await;
    let rows = diagnostic_rows(&scratch);
    let failure = rows
        .iter()
        .find(|row| row["event"] == "compat_failure")
        .unwrap();
    assert_eq!(failure["reason"], "child_exit");
    assert_eq!(failure["termination"], test_support::self_terminated());
    assert!(live_pids(&scratch.pidfile()).is_empty());
}

async fn health_failure_shutdown(disarm_while_ready: bool) {
    let scratch = Scratch::new("health-facts");
    let mut spec = shell_spec(&scratch);
    spec.script = served(
        r#"const http=require("node:http"); const input=require("node:readline").createInterface({input:process.stdin}); input.on("close",()=>process.exit(0)); input.once("line",line=>{const setup=JSON.parse(line); let checks=0; serve(http.createServer((req,res)=>{checks++; res.setHeader("Content-Type","application/json"); res.end(JSON.stringify({ok:checks===1,version:"ticket-t-2-unreleased",release:{commit:"ticket-t-2-unreleased"}}));}), setup.socket_path);});"#,
    );
    let supervisor =
        super::Supervisor::launch_shell(spec, super::SupervisorConfig::default()).unwrap();
    let mut status = supervisor.handle.status.clone();
    wait_status(&mut status, |state| {
        matches!(state, super::Status::Ready { .. })
    })
    .await;
    if disarm_while_ready {
        supervisor.disarm_restarts();
    }
    tokio::time::timeout(Duration::from_secs(35), async {
        while !matches!(
            *status.borrow(),
            super::Status::Stopped | super::Status::Backoff { .. }
        ) {
            status.changed().await.unwrap();
        }
    })
    .await
    .expect("three real ten-second liveness checks");
    supervisor.disarm_restarts();
    assert!(!supervisor.stop.is_cancelled());
    assert_eq!(shutdown(supervisor).await, super::CompatExit::Interrupted);
    let rows = diagnostic_rows(&scratch);
    assert!(rows.iter().any(|row| row["event"] == "compat_reaped"));
    if !disarm_while_ready {
        let failures: Vec<_> = rows
            .iter()
            .filter(|row| row["event"] == "compat_failure")
            .collect();
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0]["reason"], "health_lost");
        assert!(failures[0]["termination"].is_null());
    }
    assert_eq!(recorded_pids(&scratch.pidfile()).len(), 1);
    assert!(live_pids(&scratch.pidfile()).is_empty());
}

#[tokio::test]
async fn ticket_t_3_drain_health_failure_after_disarm_is_interrupted() {
    health_failure_shutdown(true).await;
}

#[tokio::test]
async fn ticket_t_2_three_health_failures_record_cause_without_cleanup_exit() {
    health_failure_shutdown(false).await;
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn ticket_t_2_guard_logs_five_failure_facts_then_stops_restarts() {
    let scratch = Scratch::new("guard-facts");
    let supervisor = super::Supervisor::start_with_config(
        release_spec(&scratch),
        super::SupervisorConfig::default(),
    )
    .unwrap();
    let mut status = supervisor.handle.status.clone();
    wait_status(&mut status, |state| matches!(state, super::Status::Guarded)).await;
    let rows = diagnostic_rows(&scratch);
    assert_eq!(
        rows.iter()
            .filter(|row| row["event"] == "compat_failure")
            .count(),
        5
    );
    assert_eq!(
        rows.iter()
            .filter(|row| row["event"] == "compat_crash_guard")
            .count(),
        1
    );
    supervisor.disarm_restarts();
    shutdown(supervisor).await;
    let rows = diagnostic_rows(&scratch);
    assert_eq!(
        rows.iter()
            .filter(|row| row["event"] == "compat_starting")
            .count(),
        5
    );
}

// Unix only until GRE-1203, with the paused-time crash tests that use it.
#[cfg(unix)]
fn crash_guard_spec(scratch: &Scratch) -> super::ShellSpec {
    let mut spec = shell_spec(scratch);
    spec.script = r#"let setup = null; const input = require("node:readline").createInterface({ input: process.stdin }); input.once("line", (line) => { setup = JSON.parse(line); if (!require("node:fs").existsSync(setup.data_dir + "/hold")) process.exit(7); }); input.on("close", () => process.exit(setup === null ? 1 : 0));"#;
    spec
}

// Unix only until GRE-1203, with the paused-time crash tests that use it.
#[cfg(unix)]
fn shell_exited(pid: u32) -> bool {
    if super::drain::process_group_absent(pid) {
        return true;
    }
    test_support::exited_unreaped(pid)
}

// Unix only until GRE-1203, with the paused-time crash tests that use it.
#[cfg(unix)]
async fn wait_shell_crash(
    supervisor: &super::Supervisor,
    scratch: &Scratch,
    expected: usize,
    guarded: bool,
) {
    let fuse = wall_fuse(Duration::from_secs(8));
    let policy_started = tokio::time::Instant::now();
    let mut startup_ticks = 0;
    let mut cleanup_ticks = 0;
    let mut next_tick = std::time::Instant::now();
    let trace_started = std::time::Instant::now();
    let trace = std::env::var_os("PP_GRE671_TRACE").is_some();
    let mut previous = String::new();
    loop {
        let state = supervisor.handle.status.borrow().clone();
        let pids = recorded_pids(&scratch.pidfile());
        if trace {
            let pid = pids.get(expected - 1).copied();
            let observation = format!(
                "state={state:?} pid={pid:?} exited={} probes={} startup_ticks={startup_ticks} cleanup_ticks={cleanup_ticks}",
                pid.is_some_and(shell_exited),
                *supervisor.health_probes_completed.borrow(),
            );
            if observation != previous {
                eprintln!(
                    "GRE671 crash={expected} wall={:?} policy={:?} {observation}",
                    trace_started.elapsed(),
                    policy_started.elapsed(),
                );
                previous = observation;
            }
        }
        if pids.len() == expected
            && if guarded {
                matches!(state, super::Status::Guarded)
            } else {
                matches!(state, super::Status::Backoff { .. })
            }
        {
            break;
        }
        assert!(
            !fuse.is_cancelled(),
            "crash {expected} stalled at {state:?}"
        );
        let pid = pids.get(expected - 1).copied();
        if std::time::Instant::now() >= next_tick {
            let tick = match state {
                super::Status::Starting if startup_ticks < 8 && pid.is_some_and(shell_exited) => {
                    startup_ticks += 1;
                    Some(Duration::from_millis(250))
                }
                super::Status::Stopping
                    if cleanup_ticks < 2 && pid.is_some_and(super::drain::process_group_absent) =>
                {
                    cleanup_ticks += 1;
                    Some(Duration::from_millis(10))
                }
                _ => None,
            };
            if let Some(tick) = tick {
                if trace {
                    eprintln!(
                        "GRE671 crash={expected} wall={:?} advance={tick:?}",
                        trace_started.elapsed()
                    );
                }
                tokio::time::advance(tick).await;
                next_tick = std::time::Instant::now() + Duration::from_secs(1);
            }
        }
        tokio::task::yield_now().await;
    }
    assert!(policy_started.elapsed() <= Duration::from_millis(2020));
    assert_eq!(recorded_pids(&scratch.pidfile()).len(), expected);
    assert!(live_pids(&scratch.pidfile()).is_empty());
    let rows = diagnostic_rows(scratch);
    let failures: Vec<_> = rows
        .iter()
        .filter(|row| row["event"] == "compat_failure")
        .collect();
    assert_eq!(failures.len(), expected);
    for failure in failures {
        assert_eq!(failure["reason"], "child_exit");
        assert_eq!(
            failure["termination"],
            serde_json::json!({"kind":"exit_code","value":7})
        );
    }
    assert_eq!(
        rows.iter()
            .filter(|row| row["event"] == "compat_reaped")
            .count(),
        expected
    );
}

// Unix only until GRE-1203, with the paused-time crash tests that use it.
#[cfg(unix)]
async fn advance_crash_backoff(supervisor: &super::Supervisor) {
    let attempt = match *supervisor.handle.status.borrow() {
        super::Status::Backoff { attempt } => attempt,
        ref state => panic!("expected pending restart, got {state:?}"),
    };
    tokio::time::advance(super::backoff(attempt)).await;
}

// Unix only until GRE-1203, with the paused-time crash tests that use it.
#[cfg(unix)]
async fn shutdown_guard_shell(supervisor: super::Supervisor, scratch: &Scratch) {
    let pid = *recorded_pids(&scratch.pidfile()).last().unwrap();
    let stopping = supervisor.shutdown();
    tokio::pin!(stopping);
    let fuse = wall_fuse(Duration::from_secs(8));
    let mut cleanup_tick = false;
    loop {
        tokio::select! {
            biased;
            _ = fuse.cancelled() => panic!("shell shutdown stalled"),
            result = &mut stopping => { result.unwrap(); return; }
            _ = tokio::task::yield_now() => {}
        }
        if !cleanup_tick && super::drain::process_group_absent(pid) {
            tokio::time::advance(Duration::from_millis(10)).await;
            cleanup_tick = true;
        }
    }
}

// Unix only until GRE-1203: on Windows the startup probe waits up to 2 s for
// the child's dial, and the child's pipe stdio blocks paused-clock auto-advance.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn ticket_t_2_duplicate_recovery_cannot_bypass_next_crash_guard() {
    let scratch = Scratch::new("duplicate-recovery");
    let supervisor = super::Supervisor::launch_shell(
        crash_guard_spec(&scratch),
        super::SupervisorConfig::default(),
    )
    .unwrap();
    for count in 1..=5 {
        wait_shell_crash(&supervisor, &scratch, count, count == 5).await;
        if count < 5 {
            advance_crash_backoff(&supervisor).await;
        }
    }
    let handle = supervisor.handle.clone();
    handle.recover().await.unwrap();
    // No yield between requests: both callers observe the same guarded state.
    assert!(
        handle.recover().await.is_err(),
        "duplicate restart accepted"
    );
    for count in 6..=10 {
        wait_shell_crash(&supervisor, &scratch, count, count == 10).await;
        if count < 10 {
            advance_crash_backoff(&supervisor).await;
        }
    }
    tokio::time::advance(Duration::from_secs(300)).await;
    pump_for(Duration::from_millis(20)).await;
    assert!(matches!(*handle.status.borrow(), super::Status::Guarded));
    assert_eq!(recorded_pids(&scratch.pidfile()).len(), 10);
    assert!(live_pids(&scratch.pidfile()).is_empty());
    assert_eq!(shutdown(supervisor).await, super::CompatExit::Interrupted);
    tokio::time::advance(Duration::from_secs(300)).await;
    pump_for(Duration::from_millis(20)).await;
    assert_eq!(recorded_pids(&scratch.pidfile()).len(), 10);
    assert!(
        recorded_pids(&scratch.pidfile())
            .into_iter()
            .all(super::drain::process_group_absent)
    );
}

// Unix only until GRE-1203: on Windows the startup probe waits up to 2 s for
// the child's dial, and the child's pipe stdio blocks paused-clock auto-advance.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn ticket_t_2_five_shell_crashes_guard_until_explicit_recovery() {
    let scratch = Scratch::new("guard-runtime");
    let supervisor = super::Supervisor::launch_shell(
        crash_guard_spec(&scratch),
        super::SupervisorConfig::default(),
    )
    .unwrap();
    let started = tokio::time::Instant::now();
    for count in 1..=5 {
        wait_shell_crash(&supervisor, &scratch, count, count == 5).await;
        if count == 4 {
            tokio::time::advance(Duration::from_secs(100)).await;
        } else if count < 5 {
            advance_crash_backoff(&supervisor).await;
        }
    }
    assert!(started.elapsed() >= Duration::from_secs(100));
    assert!(started.elapsed() < Duration::from_secs(120));
    tokio::time::advance(Duration::from_secs(300)).await;
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert!(matches!(
        *supervisor.handle.status.borrow(),
        super::Status::Guarded
    ));
    assert_eq!(recorded_pids(&scratch.pidfile()).len(), 5);
    assert!(live_pids(&scratch.pidfile()).is_empty());

    std::fs::write(scratch.root.join("data/hold"), "").unwrap();
    let handle = supervisor.handle.clone();
    handle.recover().await.unwrap();
    wait_live(&scratch.pidfile(), 6).await;
    assert_eq!(recorded_pids(&scratch.pidfile()).len(), 6);
    let recovered = *recorded_pids(&scratch.pidfile()).last().unwrap();
    assert_eq!(live_pids(&scratch.pidfile()), vec![recovered]);
    assert!(handle.recover().await.is_err());
    tokio::time::advance(Duration::from_secs(1)).await;
    assert_eq!(recorded_pids(&scratch.pidfile()).len(), 6);
    assert_eq!(live_pids(&scratch.pidfile()), vec![recovered]);
    shutdown_guard_shell(supervisor, &scratch).await;
    tokio::time::advance(Duration::from_secs(300)).await;
    assert!(matches!(*handle.status.borrow(), super::Status::Stopped));
    assert_eq!(recorded_pids(&scratch.pidfile()).len(), 6);
    assert!(live_pids(&scratch.pidfile()).is_empty());
    assert_eq!(
        diagnostic_rows(&scratch)
            .iter()
            .filter(|row| row["event"] == "compat_reaped")
            .count(),
        6
    );
}

// Unix only until GRE-1203: on Windows the startup probe waits up to 2 s for
// the child's dial, and the child's pipe stdio blocks paused-clock auto-advance.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn ticket_t_2_shell_crashes_expire_outside_default_guard_window() {
    let scratch = Scratch::new("guard-expiry");
    let supervisor = super::Supervisor::launch_shell(
        crash_guard_spec(&scratch),
        super::SupervisorConfig::default(),
    )
    .unwrap();
    for count in 1..=4 {
        wait_shell_crash(&supervisor, &scratch, count, false).await;
        if count < 4 {
            advance_crash_backoff(&supervisor).await;
        }
    }
    tokio::time::advance(Duration::from_secs(121)).await;
    let recent = tokio::time::Instant::now();
    for count in 5..=9 {
        wait_shell_crash(&supervisor, &scratch, count, count == 9).await;
        if count < 9 {
            advance_crash_backoff(&supervisor).await;
        }
    }
    assert!(recent.elapsed() < Duration::from_secs(120));
    assert_eq!(
        diagnostic_rows(&scratch)
            .iter()
            .filter(|row| row["event"] == "compat_crash_guard")
            .count(),
        1
    );
    shutdown_guard_shell(supervisor, &scratch).await;
    assert!(live_pids(&scratch.pidfile()).is_empty());
}

// Unix only until GRE-1203: the health fixture plays the child on a Unix
// listener. Its Windows dial loop and Windows counterparts come with GRE-1203.
#[cfg(unix)]
struct HealthFixture {
    completed: tokio::sync::watch::Receiver<usize>,
    health: std::sync::Arc<std::sync::Mutex<serde_json::Value>>,
    probes: std::sync::Arc<std::sync::Mutex<Vec<tokio::time::Instant>>>,
    task: tokio::task::JoinHandle<()>,
}

#[cfg(unix)]
impl HealthFixture {
    async fn attach(scratch: &Scratch, completed: tokio::sync::watch::Receiver<usize>) -> Self {
        let setup_file = scratch.root.join("data/setup");
        pump_until(|| setup_file.exists()).await;
        let setup: serde_json::Value =
            serde_json::from_slice(&std::fs::read(setup_file).unwrap()).unwrap();
        let key = hex::decode(setup["key"].as_str().unwrap()).unwrap();
        let generation = setup["generation"].as_str().unwrap().to_owned();
        let listener =
            tokio::net::UnixListener::bind(setup["socket_path"].as_str().unwrap()).unwrap();
        let health = std::sync::Arc::new(std::sync::Mutex::new(serde_json::json!({
            "ok": false,
            "version": "ticket-t-2-unreleased",
            "release": {"commit": "ticket-t-2-unreleased"}
        })));
        let probes = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let response = health.clone();
        let received = probes.clone();
        let task = tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let response = response.clone();
                let received = received.clone();
                let key = key.clone();
                let generation = generation.clone();
                // Each health request owns a fresh IPC connection. Finish it before
                // accepting another so fixture tasks cannot survive teardown.
                hyper::server::conn::http1::Builder::new()
                    .serve_connection(
                        hyper_util::rt::TokioIo::new(stream),
                        hyper::service::service_fn(move |request| {
                            assert_eq!(request.method(), "GET");
                            assert_eq!(request.uri(), "/health");
                            use hmac::Mac;
                            let principal = request.headers()["x-pp-principal"].to_str().unwrap();
                            let signature = request.headers()["x-pp-signature"].to_str().unwrap();
                            let lowercase_hex = |text: &str| {
                                text.bytes()
                                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
                            };
                            assert!(!principal.is_empty() && principal.len() <= 4096);
                            assert!(lowercase_hex(principal));
                            assert_eq!(signature.len(), 64);
                            assert!(lowercase_hex(signature));
                            let signature = hex::decode(signature).unwrap();
                            let mut verifier =
                                super::Hmac::<super::Sha256>::new_from_slice(&key).unwrap();
                            verifier.update(principal.as_bytes());
                            verifier
                                .verify_slice(&signature)
                                .expect("authenticated health request");
                            let assertion: serde_json::Value =
                                serde_json::from_slice(&hex::decode(principal).unwrap()).unwrap();
                            assert_eq!(assertion.as_object().unwrap().len(), 7);
                            assert_eq!(assertion["version"], 1);
                            assert_eq!(assertion["tenant"], "default");
                            assert_eq!(assertion["actor"], "desktop-owner");
                            let issued_at = assertion["issued_at"].as_u64().unwrap();
                            let now = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap()
                                .as_millis() as i128;
                            let age = now - i128::from(issued_at);
                            assert!((-1000..=30_000).contains(&age), "principal age {age} ms");
                            assert_eq!(assertion["generation"], generation);
                            assert_eq!(assertion["method"], "GET");
                            assert_eq!(assertion["target"], "/health");
                            received.lock().unwrap().push(tokio::time::Instant::now());
                            let body = response.lock().unwrap().to_string();
                            async move {
                                Ok::<_, std::convert::Infallible>(axum::http::Response::new(
                                    axum::body::Body::from(body),
                                ))
                            }
                        }),
                    )
                    .await
                    .ok();
            }
        });
        Self {
            completed,
            health,
            probes,
            task,
        }
    }

    fn count(&self) -> usize {
        self.probes.lock().unwrap().len()
    }

    async fn tick(&self, duration: Duration, expected: usize) {
        tokio::time::advance(duration).await;
        // Completion is published by the supervisor after consuming the body.
        // On this current-thread runtime it registers its next timer before the
        // yielding test can observe the notification. The first missing-socket
        // probe is counted by the supervisor but not received by the fixture.
        pump_until(|| *self.completed.borrow() == expected + 1).await;
        assert_eq!(self.count(), expected);
    }
}

#[cfg(unix)]
impl Drop for HealthFixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn pump_until(predicate: impl Fn() -> bool) {
    let wall = std::time::Instant::now();
    while !predicate() {
        assert!(
            wall.elapsed() < Duration::from_secs(8),
            "IPC fixture stalled"
        );
        tokio::task::yield_now().await;
    }
}

// Unix only until GRE-1203, with the paused-time crash tests that use it.
#[cfg(unix)]
async fn pump_for(duration: Duration) {
    let wall = std::time::Instant::now();
    while wall.elapsed() < duration {
        tokio::task::yield_now().await;
    }
}

#[cfg(unix)]
async fn health_supervisor(scratch: &Scratch) -> (super::Supervisor, HealthFixture) {
    let mut spec = shell_spec(scratch);
    spec.script = r#"const fs = require("node:fs"); let setup = null; const input = require("node:readline").createInterface({ input: process.stdin }); input.once("line", (line) => { setup = JSON.parse(line); fs.writeFileSync(setup.data_dir + "/setup.tmp", line); fs.renameSync(setup.data_dir + "/setup.tmp", setup.data_dir + "/setup"); }); input.on("close", () => process.exit(setup === null ? 1 : 0));"#;
    let supervisor =
        super::Supervisor::launch_shell(spec, super::SupervisorConfig::default()).unwrap();
    pump_until(|| *supervisor.health_probes_completed.borrow() == 1).await;
    let fixture = HealthFixture::attach(scratch, supervisor.health_probes_completed.clone()).await;
    fixture.tick(Duration::from_millis(250), 1).await;
    (supervisor, fixture)
}

// Unix only until GRE-1203: the health fixture listens on a Unix socket.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn ticket_t_2_health_cadence_requires_ok_and_bundled_release() {
    let scratch = Scratch::new("health-cadence");
    let (supervisor, fixture) = health_supervisor(&scratch).await;
    assert!(supervisor.handle.endpoint().is_none());
    for health in [
        serde_json::json!({"ok":true,"version":"wrong","release":{"commit":"ticket-t-2-unreleased"}}),
        serde_json::json!({"ok":true,"version":"ticket-t-2-unreleased","release":{"commit":"wrong"}}),
    ] {
        *fixture.health.lock().unwrap() = health;
        let count = fixture.count();
        tokio::time::advance(Duration::from_millis(249)).await;
        pump_for(Duration::from_millis(20)).await;
        assert_eq!(fixture.count(), count, "startup polled before 250 ms");
        fixture.tick(Duration::from_millis(1), count + 1).await;
        assert!(matches!(
            *supervisor.handle.status.borrow(),
            super::Status::Starting
        ));
        assert!(
            supervisor.handle.endpoint().is_none(),
            "mismatch published an endpoint"
        );
    }
    *fixture.health.lock().unwrap() = serde_json::json!({
        "ok":true,"version":"ticket-t-2-unreleased","release":{"commit":"ticket-t-2-unreleased"}
    });
    fixture.tick(Duration::from_millis(250), 4).await;
    pump_until(|| {
        matches!(
            *supervisor.handle.status.borrow(),
            super::Status::Ready { .. }
        )
    })
    .await;
    assert!(supervisor.handle.endpoint().is_some());
    for expected in 5..=6 {
        tokio::time::advance(Duration::from_millis(9999)).await;
        pump_for(Duration::from_millis(20)).await;
        assert_eq!(fixture.count(), expected - 1, "liveness polled before 10 s");
        fixture.tick(Duration::from_millis(1), expected).await;
        assert!(matches!(
            *supervisor.handle.status.borrow(),
            super::Status::Ready { .. }
        ));
    }
    let times = fixture.probes.lock().unwrap().clone();
    let gaps: Vec<_> = times.windows(2).map(|pair| pair[1] - pair[0]).collect();
    assert_eq!(
        gaps,
        vec![
            Duration::from_millis(250),
            Duration::from_millis(250),
            Duration::from_millis(250),
            Duration::from_secs(10),
            Duration::from_secs(10)
        ]
    );
    tokio::time::resume();
    assert_eq!(shutdown(supervisor).await, super::CompatExit::Graceful);
    assert_eq!(recorded_pids(&scratch.pidfile()).len(), 1);
    assert!(live_pids(&scratch.pidfile()).is_empty());
}

// Unix only until GRE-1203: the health fixture listens on a Unix socket.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn ticket_t_2_unhealthy_startup_stops_polling_at_thirty_seconds() {
    let scratch = Scratch::new("health-budget");
    let started = tokio::time::Instant::now();
    let (supervisor, fixture) = health_supervisor(&scratch).await;
    while started.elapsed() < Duration::from_millis(29750) {
        fixture
            .tick(Duration::from_millis(250), fixture.count() + 1)
            .await;
        assert!(supervisor.handle.endpoint().is_none());
        assert!(matches!(
            *supervisor.handle.status.borrow(),
            super::Status::Starting
        ));
    }
    assert_eq!(started.elapsed(), Duration::from_millis(29750));
    tokio::time::advance(Duration::from_millis(249)).await;
    pump_for(Duration::from_millis(20)).await;
    assert!(matches!(
        *supervisor.handle.status.borrow(),
        super::Status::Starting
    ));
    tokio::time::advance(Duration::from_millis(1)).await;
    pump_until(|| matches!(*supervisor.handle.status.borrow(), super::Status::Stopping)).await;
    assert_eq!(started.elapsed(), Duration::from_secs(30));
    let times = fixture.probes.lock().unwrap().clone();
    let first = times[0] - started;
    assert_eq!(first, Duration::from_millis(250));
    assert_eq!(times.len(), 119);
    assert_eq!(
        *times.last().unwrap() - started,
        Duration::from_millis(29750)
    );
    assert!(
        times
            .windows(2)
            .all(|pair| pair[1] - pair[0] == Duration::from_millis(250))
    );
    tokio::time::resume();
    let mut status = supervisor.handle.status.clone();
    wait_status(&mut status, |state| {
        matches!(state, super::Status::Backoff { .. })
    })
    .await;
    supervisor.disarm_restarts();
    shutdown(supervisor).await;
    assert!(live_pids(&scratch.pidfile()).is_empty());
    assert_eq!(recorded_pids(&scratch.pidfile()).len(), 1);
    assert!(
        diagnostic_rows(&scratch)
            .iter()
            .any(|row| row["reason"] == "readiness_timeout")
    );
}
