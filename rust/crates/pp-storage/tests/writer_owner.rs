//! T-7.
//! Unix only: tests set `0o700` directory permissions via `DirBuilderExt` and spawn Unix child processes.
#![cfg(unix)]

use pp_storage::{Limits, Setting, SettingCommand, SettingSnapshot, WriterOwner};
use std::os::unix::fs::DirBuilderExt;
use std::{
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

#[path = "common/process.rs"]
mod child_process;

struct StopProcess(Option<Child>);

impl Drop for StopProcess {
    fn drop(&mut self) {
        if let Some(child) = self.0.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

// macOS clocks tick in microseconds, so parallel tests can read the same time.
fn temp_dir(name: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let serial = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "pp-t7-{name}-{}-{nanos}-{serial}",
        std::process::id()
    ));
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&path)
        .unwrap();
    path
}

fn read_ready<R: BufRead + Send + 'static>(mut stdout: R) -> (String, R) {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut line = String::new();
        let result = stdout.read_line(&mut line);
        let _ = tx.send((result.map(|_| ()), line, stdout));
    });
    let (result, line, stdout) = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("storage-fixture ready timed out");
    result.expect("storage-fixture stdout");
    assert!(!line.is_empty(), "storage-fixture exited before ready");
    (line, stdout)
}

fn snapshot(dir: &Path, tenant: &str, key: &str) -> SettingSnapshot {
    let (owner, _) = WriterOwner::open(dir, Limits::default()).unwrap();
    let read = owner.client().reader(Duration::ZERO).unwrap();
    let value = read.snapshot(tenant, key).unwrap();
    drop(read);
    owner.shutdown().unwrap();
    value
}

#[test]
fn ticket_t_7_writer_reopens_after_clean_process_exit() {
    let dir = temp_dir("clean");
    let bin = child_process::bin_exe("storage-fixture");
    let mut child = child_process::command(bin)
        .args([
            "settings",
            dir.to_str().unwrap(),
            "2026-10-02T00:00:00.000Z",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut process = StopProcess(Some(child));
    let (ready, _) = read_ready(BufReader::new(stdout));
    assert!(ready.contains("\"version\""), "{ready}");
    let status = process.0.as_mut().unwrap().wait().unwrap();
    assert!(status.success(), "{status}");
    process.0.take();
    assert_eq!(
        snapshot(&dir, "tenant-a", "discord_notify_on_update"),
        SettingSnapshot::Stored { value: "1".into() }
    );
    assert_eq!(
        snapshot(&dir, "tenant-b", "discord_notify_on_update"),
        SettingSnapshot::Stored { value: "0".into() }
    );
    assert_eq!(
        snapshot(&dir, "tenant-a", "discord_notify_on_sync"),
        SettingSnapshot::Stored { value: "1".into() }
    );
    let _ = std::fs::remove_file(dir.with_extension("backup.db"));
    std::fs::remove_dir_all(&dir).unwrap();
}

struct Contender {
    process: StopProcess,
    stdout: BufReader<std::process::ChildStdout>,
}

fn lock_from_another_process(dir: &Path) -> Contender {
    let mut child = child_process::command(child_process::bin_exe("storage-fixture"))
        .args(["contend", dir.to_str().unwrap()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let (locked, stdout) = read_ready(stdout);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&locked).unwrap(),
        serde_json::json!({"event": "locked"})
    );
    Contender {
        process: StopProcess(Some(child)),
        stdout,
    }
}

fn transfer_setting(key: &str, value: &str) -> SettingCommand {
    SettingCommand::Set(Setting {
        tenant: "tenant-a".into(),
        key: key.into(),
        value: value.into(),
    })
}

fn submit(owner: &WriterOwner, command: SettingCommand) -> pp_storage::WriteReply {
    owner
        .client()
        .submit(
            command,
            &std::sync::atomic::AtomicBool::new(false),
            Duration::from_secs(5),
        )
        .unwrap()
}

fn read_setting(owner: &WriterOwner, key: &str) -> SettingSnapshot {
    let read = owner.client().reader(Duration::ZERO).unwrap();
    read.snapshot("tenant-a", key).unwrap()
}

#[test]
fn ticket_t_7_writer_waits_for_another_process_and_never_interleaves() {
    let dir = temp_dir("contend-commit");
    let (owner, _) = WriterOwner::open(&dir, Limits::default()).unwrap();
    let mut contender = lock_from_another_process(&dir);
    assert_eq!(
        read_setting(&owner, "transfer-debit"),
        SettingSnapshot::Missing
    );

    let reply = submit(
        &owner,
        SettingCommand::CompareAndSet {
            setting: Setting {
                tenant: "tenant-a".into(),
                key: "transfer-debit".into(),
                value: "rust".into(),
            },
            expected: SettingSnapshot::Missing,
        },
    );
    assert!(
        matches!(
            reply.recv_timeout(Duration::from_millis(500)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ),
        "writer ran inside another process's transaction"
    );

    let process = contender.process.0.as_mut().unwrap();
    writeln!(process.stdin.as_mut().unwrap(), "commit").unwrap();
    let (committed, _) = read_ready(contender.stdout);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&committed).unwrap(),
        serde_json::json!({"event": "committed"})
    );
    assert!(process.wait().unwrap().success());
    contender.process.0.take();

    // The compare runs after the whole foreign transaction, so it sees the debit.
    assert!(!reply.recv_timeout(Duration::from_secs(5)).unwrap().unwrap());
    let one = SettingSnapshot::Stored { value: "1".into() };
    assert_eq!(read_setting(&owner, "transfer-debit"), one);
    assert_eq!(read_setting(&owner, "transfer-credit"), one);
    eprintln!("foreign commit completed, waiting CAS returned false, both transfer rows present");
    owner.shutdown().unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn ticket_t_7_writer_bounds_busy_and_rolls_back_a_killed_process() {
    assert_busy_timeout_and_killed_transaction_rollback(Duration::ZERO);
}

#[test]
fn ticket_t_7_writer_busy_timeout_survives_a_delayed_reply_collector() {
    assert_busy_timeout_and_killed_transaction_rollback(Duration::from_millis(10_200));
}

fn assert_write_lock_released(dir: &Path, bound: Duration) {
    let connection = rusqlite::Connection::open(dir.join("print-partner.db")).unwrap();
    connection.busy_timeout(Duration::ZERO).unwrap();
    let started = std::time::Instant::now();
    let released = loop {
        match connection.execute_batch("BEGIN IMMEDIATE") {
            Ok(()) => break started.elapsed(),
            Err(rusqlite::Error::SqliteFailure(code, _))
                if code.code == rusqlite::ErrorCode::DatabaseBusy =>
            {
                let waited = started.elapsed();
                assert!(
                    waited < bound,
                    "killed transaction kept the write lock for {waited:?}"
                );
                thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("{error:#}"),
        }
    };
    connection.execute_batch("ROLLBACK").unwrap();
    assert!(
        released < bound,
        "killed transaction kept the write lock for {released:?}"
    );
    eprintln!("killed transaction released the write lock after {released:?}");
}

fn assert_busy_timeout_and_killed_transaction_rollback(collect_after: Duration) {
    let dir = temp_dir("contend-kill");
    let (owner, _) = WriterOwner::open(&dir, Limits::default()).unwrap();
    let mut contender = lock_from_another_process(&dir);

    let started = std::time::Instant::now();
    let reply = submit(&owner, transfer_setting("rust-write", "blocked"));
    thread::sleep(collect_after);
    let busy = reply
        .recv_timeout(
            (started + Duration::from_secs(15))
                .saturating_duration_since(std::time::Instant::now()),
        )
        .expect("busy write did not reply within the caller's 15-second deadline")
        .unwrap_err();
    let waited = started.elapsed();
    eprintln!("monotonic admission busy refusal delivered after {waited:?}");
    assert!(
        matches!(
            busy.downcast_ref::<rusqlite::Error>(),
            Some(rusqlite::Error::SqliteFailure(code, _))
                if code.code == rusqlite::ErrorCode::DatabaseBusy
        ),
        "{busy:#}"
    );
    assert_eq!(read_setting(&owner, "rust-write"), SettingSnapshot::Missing);

    let process = contender.process.0.as_mut().unwrap();
    process.kill().unwrap();
    assert!(!process.wait().unwrap().success());
    contender.process.0.take();

    assert_eq!(read_setting(&owner, "rust-write"), SettingSnapshot::Missing);

    // The 2s bar is lock release. The later submit's synchronous=FULL commit
    // stays inside the caller's 5s wait and is not part of this measurement.
    assert_write_lock_released(&dir, Duration::from_secs(2));
    assert!(
        submit(&owner, transfer_setting("rust-write", "after-kill"))
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap()
    );
    assert_eq!(
        read_setting(&owner, "transfer-debit"),
        SettingSnapshot::Missing
    );
    assert_eq!(
        read_setting(&owner, "transfer-credit"),
        SettingSnapshot::Missing
    );
    assert_eq!(
        read_setting(&owner, "rust-write"),
        SettingSnapshot::Stored {
            value: "after-kill".into()
        }
    );
    owner.shutdown().unwrap();
    assert_eq!(
        snapshot(&dir, "tenant-a", "transfer-debit"),
        SettingSnapshot::Missing
    );
    assert_eq!(
        snapshot(&dir, "tenant-a", "transfer-credit"),
        SettingSnapshot::Missing
    );
    assert_eq!(
        snapshot(&dir, "tenant-a", "rust-write"),
        SettingSnapshot::Stored {
            value: "after-kill".into()
        }
    );
    let (owner, _) = WriterOwner::open(&dir, Limits::default()).unwrap();
    assert_eq!(
        read_setting(&owner, "transfer-debit"),
        SettingSnapshot::Missing
    );
    assert_eq!(
        read_setting(&owner, "transfer-credit"),
        SettingSnapshot::Missing
    );
    assert_eq!(
        read_setting(&owner, "rust-write"),
        SettingSnapshot::Stored {
            value: "after-kill".into()
        }
    );
    owner.shutdown().unwrap();
    eprintln!(
        "foreign holder killed and reaped, next command committed, both abandoned rows absent, after-kill value persisted through owner reopen"
    );
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(
        waited >= Duration::from_millis(4500),
        "admission and reply collection took {waited:?}, before the configured 5s timeout"
    );
    if collect_after.is_zero() {
        assert!(
            waited < Duration::from_secs(10),
            "admission and reply delivery took {waited:?}, outside the 10s host watchdog"
        );
    }
}
