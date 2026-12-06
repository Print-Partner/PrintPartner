use pp_core::{MUTATION_DRAIN, ShutdownGate};
use std::{
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Waker},
    time::{Duration, Instant as WallInstant},
};
use tokio::time::{Instant, advance};

#[tokio::test(start_paused = true)]
async fn tracked_work_keeps_wait_idle_pending_until_all_work_completes() {
    let gate = ShutdownGate::new();
    let first = gate.track().unwrap();
    let last = gate.track().unwrap();
    gate.reject_new();

    let started = Instant::now();
    let wait = gate.wait_idle(Duration::from_secs(5));
    tokio::pin!(wait);
    let mut cx = Context::from_waker(Waker::noop());
    assert!(wait.as_mut().poll(&mut cx).is_pending());

    advance(Duration::from_secs(1)).await;
    drop(first);
    assert!(wait.as_mut().poll(&mut cx).is_pending());

    advance(Duration::from_secs(1)).await;
    assert!(wait.as_mut().poll(&mut cx).is_pending());
    drop(last);
    assert!(wait.await, "the last completed work must release the drain");
    assert_eq!(started.elapsed(), Duration::from_secs(2));
}

#[tokio::test(start_paused = true)]
async fn tracked_work_keeps_wait_idle_pending_until_the_deadline() {
    let gate = ShutdownGate::new();
    let work = gate.track().unwrap();
    gate.reject_new();

    let started = Instant::now();
    let wait = gate.wait_idle(Duration::from_secs(5));
    tokio::pin!(wait);
    let mut cx = Context::from_waker(Waker::noop());
    assert!(wait.as_mut().poll(&mut cx).is_pending());

    advance(Duration::from_secs(4)).await;
    assert!(wait.as_mut().poll(&mut cx).is_pending());

    advance(Duration::from_secs(1)).await;
    assert!(!wait.await, "tracked work must time out at the deadline");
    assert_eq!(started.elapsed(), Duration::from_secs(5));

    drop(work);
    assert!(gate.wait_idle(Duration::ZERO).await);
}

#[test]
fn mutation_drain_deadline_is_five_seconds() {
    assert_eq!(MUTATION_DRAIN, Duration::from_secs(5));
}

#[tokio::test]
async fn ticket_t_3_drain_rejects_new_work_and_does_not_resend() {
    let gate = ShutdownGate::new();
    let work = gate.track().unwrap();
    let resent = Arc::new(AtomicUsize::new(0));
    let cancel = work.cancellation();
    assert!(!cancel.is_cancelled());
    let task_cancel = cancel.clone();
    let resent_task = resent.clone();
    let handle = tokio::spawn(async move {
        tokio::select! {
            _ = task_cancel.cancelled() => drop(work),
            _ = tokio::time::sleep(Duration::from_secs(30)) => {
                resent_task.fetch_add(1, Ordering::SeqCst);
                drop(work);
            }
        }
    });
    gate.reject_new();
    assert!(cancel.is_cancelled());
    assert!(gate.track().is_err());
    let started = WallInstant::now();
    assert!(gate.wait_idle(Duration::from_secs(5)).await);
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(resent.load(Ordering::SeqCst), 0);
    handle.await.unwrap();
}

#[tokio::test]
async fn ticket_t_3_drain_waits_out_blocking_work_before_close() {
    let gate = ShutdownGate::new();
    let work = gate.track().unwrap();
    gate.reject_new();
    let started = WallInstant::now();
    assert!(!gate.wait_idle(Duration::from_millis(80)).await);
    let elapsed = started.elapsed();
    assert!(elapsed >= Duration::from_millis(80));
    assert!(elapsed < Duration::from_millis(500));
    drop(work);
    assert!(gate.wait_idle(Duration::from_millis(50)).await);
}
