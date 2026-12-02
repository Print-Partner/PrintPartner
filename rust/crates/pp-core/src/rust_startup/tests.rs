//! Rust-only startup order on disposable pp-testkit installations, including a
//! copied Node schema 34 database: the marker decision comes first, and a
//! refused directory sees none of release verification or source-sync admission.
//!
//! pp-core's tests build pp-storage with `test-unmarked-writer`, so
//! `WriterOwner::open` skips the marker decision here. These tests pass the
//! gate explicitly with `WriterOwner::open_with_gate`.

use super::{self as rust_startup, Admitted};
use pp_storage::{
    Limits, WriterOwner,
    ownership_marker::{MARKER_FILE, OwnershipRefusal, WriterGate},
};
use pp_testkit::{Fixture, Installation, MarkerState, Spec};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// pp-gateway's receipt name is private.
const SOURCE_SYNC_RECEIPT: &str = "source-sync-admission.json";

#[derive(Clone, Debug, PartialEq, Eq)]
enum Step {
    /// `open_writer` started: lease and marker decision.
    MarkerDecision,
    /// `open_writer` returned an open writer.
    Accepted,
    Verify,
}

/// What a step saw in the data directory when it ran.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Seen {
    step: Step,
    marker: bool,
    source_sync_receipt: bool,
}

type Trace = Arc<Mutex<Vec<Seen>>>;

fn observe(trace: &Trace, directory: &Path, step: Step) {
    trace.lock().unwrap().push(Seen {
        step,
        marker: directory.join(MARKER_FILE).exists(),
        source_sync_receipt: directory.join(SOURCE_SYNC_RECEIPT).exists(),
    });
}

fn snapshot(root: &Path) -> pp_testkit::Snapshot {
    pp_testkit::snapshot(root).unwrap()
}

/// Run `rust_startup::admit` with `gate` and a recording `verify` that
/// returns `verify_result`.
async fn admit(
    installation: &Installation,
    gate: WriterGate,
    trace: &Trace,
    verify_result: anyhow::Result<()>,
) -> anyhow::Result<Admitted<()>> {
    let directory = installation.path().to_owned();
    let (open_trace, open_directory) = (trace.clone(), directory.clone());
    let (verify_trace, verify_directory) = (trace.clone(), directory.clone());
    rust_startup::admit(
        directory,
        move |data_dir| {
            observe(&open_trace, &open_directory, Step::MarkerDecision);
            let (writer, _) = WriterOwner::open_with_gate(data_dir, Limits::default(), gate)?;
            observe(&open_trace, &open_directory, Step::Accepted);
            Ok(writer)
        },
        move || {
            observe(&verify_trace, &verify_directory, Step::Verify);
            verify_result
        },
    )
    .await
}

fn steps(trace: &Trace) -> Vec<Step> {
    trace
        .lock()
        .unwrap()
        .iter()
        .map(|seen| seen.step.clone())
        .collect()
}

fn reopen_and_close(installation: &Installation) {
    let (writer, _) =
        WriterOwner::open_with_gate(installation.path(), Limits::default(), WriterGate::SwitchOn)
            .expect("the lease was released after the failed startup");
    writer.shutdown().unwrap();
}

/// A directory with a valid marker and a copied Node schema 34 database.
fn marked_schema_34() -> Installation {
    Installation::create(Spec {
        node_database: true,
        marker: MarkerState::Valid,
        ..Spec::default()
    })
    .unwrap()
}

#[tokio::test]
async fn refused_directory_runs_no_startup_step_and_stays_byte_for_byte_unchanged() {
    let cases = [
        (Fixture::NodeSchema34, WriterGate::SwitchOn, "not empty"),
        (
            Fixture::MarkedCorrupt,
            WriterGate::SwitchOn,
            "invalid marker",
        ),
        (Fixture::Empty, WriterGate::SwitchOff, "switch off"),
    ];
    for (fixture, gate, kind) in cases {
        let installation = Installation::create(fixture).unwrap();
        let before = snapshot(installation.path());
        let trace = Trace::default();
        let error = match admit(&installation, gate, &trace, Ok(())).await {
            Ok(_) => panic!("{fixture:?}: admitted"),
            Err(error) => error,
        };
        let refusal = error
            .downcast_ref::<OwnershipRefusal>()
            .unwrap_or_else(|| panic!("{fixture:?}: not an ownership refusal: {error:#}"));
        match (kind, refusal) {
            ("not empty", OwnershipRefusal::NotEmptyUnmarked { .. })
            | ("invalid marker", OwnershipRefusal::Marker(_))
            | ("switch off", OwnershipRefusal::SwitchOff) => {}
            _ => panic!("{fixture:?}: expected {kind}, got {refusal:?}"),
        }
        assert_eq!(
            steps(&trace),
            [Step::MarkerDecision],
            "{fixture:?}: a step ran after the refusal"
        );
        assert_eq!(
            snapshot(installation.path()),
            before,
            "{fixture:?}: the refused directory changed"
        );
    }
}

#[tokio::test]
async fn empty_directory_gets_the_marker_before_any_startup_step() {
    let installation = Installation::create(Fixture::Empty).unwrap();
    let trace = Trace::default();
    let admitted = admit(&installation, WriterGate::SwitchOn, &trace, Ok(()))
        .await
        .unwrap();
    let seen = trace.lock().unwrap().clone();
    let at = |step: Step| seen.iter().find(|seen| seen.step == step).unwrap().clone();
    assert_eq!(
        steps(&trace),
        [Step::MarkerDecision, Step::Accepted, Step::Verify]
    );
    let before_decision = at(Step::MarkerDecision);
    assert!(!before_decision.marker && !before_decision.source_sync_receipt);
    // The decision wrote the marker; verification runs after it, and source-sync
    // admission has not run yet.
    let verify = at(Step::Verify);
    assert!(verify.marker, "verification ran before the marker decision");
    assert!(!verify.source_sync_receipt);
    assert!(installation.path().join(SOURCE_SYNC_RECEIPT).exists());
    admitted.writer.shutdown().unwrap();
}

#[tokio::test]
async fn accepted_schema_34_directory_runs_verify_and_admission_after_the_marker_decision() {
    let installation = marked_schema_34();
    let trace = Trace::default();
    let admitted = admit(&installation, WriterGate::SwitchOn, &trace, Ok(()))
        .await
        .unwrap();
    assert_eq!(
        steps(&trace),
        [Step::MarkerDecision, Step::Accepted, Step::Verify]
    );
    // Source-sync admission did not run before the marker decision or before
    // verification.
    for seen in trace.lock().unwrap().iter() {
        assert!(
            !seen.source_sync_receipt,
            "{seen:?}: source-sync admission ran early"
        );
    }
    // Afterwards source-sync admission wrote its receipt.
    let directory = installation.path();
    assert!(directory.join(SOURCE_SYNC_RECEIPT).exists());
    admitted.writer.shutdown().unwrap();
}

#[tokio::test]
async fn failed_verification_skips_admission_and_releases_the_lease() {
    let installation = marked_schema_34();
    let trace = Trace::default();
    let error = admit(
        &installation,
        WriterGate::SwitchOn,
        &trace,
        Err(anyhow::anyhow!("planted release mismatch")),
    )
    .await
    .err()
    .expect("verification failed");
    assert_eq!(error.to_string(), "planted release mismatch");
    assert_eq!(
        steps(&trace),
        [Step::MarkerDecision, Step::Accepted, Step::Verify]
    );
    let directory = installation.path();
    assert!(!directory.join(SOURCE_SYNC_RECEIPT).exists());
    assert!(directory.join(MARKER_FILE).exists());
    reopen_and_close(&installation);
}

#[tokio::test]
async fn refused_source_sync_admission_releases_the_lease() {
    let installation = marked_schema_34();
    std::fs::write(installation.path().join(SOURCE_SYNC_RECEIPT), b"{").unwrap();
    let trace = Trace::default();
    let error = admit(&installation, WriterGate::SwitchOn, &trace, Ok(()))
        .await
        .err()
        .expect("a corrupt source-sync receipt refuses startup");
    assert!(
        error
            .to_string()
            .contains("Source Sync ownership admission failed"),
        "{error:#}"
    );
    assert_eq!(
        steps(&trace),
        [Step::MarkerDecision, Step::Accepted, Step::Verify]
    );
    reopen_and_close(&installation);
}

/// A web root holding the legacy build, for `select_frontend`.
fn web_root() -> (tempfile::TempDir, pp_compat::Bundle, std::path::PathBuf) {
    let temporary = tempfile::tempdir().unwrap();
    let web_root = temporary.path().join("web");
    let legacy = web_root.join("apps/web/dist");
    std::fs::create_dir_all(&legacy).unwrap();
    let bundle = pp_compat::Bundle {
        node: temporary.path().join("node"),
        entry: web_root.join("apps/server/dist/current/desktop.js"),
        web_root,
        runtime_version: "0.0.0".into(),
        commit: "0".repeat(40),
    };
    (temporary, bundle, legacy)
}

fn select(bundle: &pp_compat::Bundle, legacy: &Path) -> Result<(PathBuf, bool), String> {
    rust_startup::select_frontend(bundle, legacy.to_owned()).map_err(|error| error.to_string())
}

#[test]
fn select_frontend_serves_an_installed_replacement_and_falls_back_when_absent() {
    let (_temporary, bundle, legacy) = web_root();
    assert_eq!(
        select(&bundle, &legacy),
        Ok((legacy.canonicalize().unwrap(), false))
    );
    // `apps/ui` without `dist` is still absence.
    let ui = bundle.web_root.join("apps/ui");
    std::fs::create_dir(&ui).unwrap();
    assert_eq!(
        select(&bundle, &legacy),
        Ok((legacy.canonicalize().unwrap(), false))
    );
    std::fs::create_dir(ui.join("dist")).unwrap();
    assert_eq!(
        select(&bundle, &legacy),
        Ok((ui.join("dist").canonicalize().unwrap(), true))
    );
}

/// A link at `apps/ui/dist` or `apps/ui`, dangling or not, refuses startup
/// instead of counting as absence or being followed.
#[cfg(unix)]
#[test]
fn select_frontend_refuses_a_linked_or_dangling_replacement_root() {
    use std::os::unix::fs::symlink;
    for linked in ["apps/ui/dist", "apps/ui"] {
        for target in ["missing", "built"] {
            let (temporary, bundle, legacy) = web_root();
            let built = temporary.path().join("built");
            std::fs::create_dir_all(built.join("dist")).unwrap();
            let link = bundle.web_root.join(linked);
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            let target = match (linked, target) {
                (_, "missing") => temporary.path().join("missing"),
                ("apps/ui/dist", _) => built.join("dist"),
                _ => built.clone(),
            };
            symlink(&target, &link).unwrap();
            assert_eq!(
                select(&bundle, &legacy),
                Err("Release inventory contains a symlink".to_owned()),
                "{linked} -> {}",
                target.display()
            );
        }
    }
}

/// `apps` is shared with the legacy build and is not checked: a linked `apps`
/// keeps the fallback it had, and the replacement under it is selected through
/// the link. Release verification then canonicalizes the root it measures.
#[cfg(unix)]
#[test]
fn select_frontend_resolves_a_linked_apps_directory() {
    let (temporary, bundle, _) = web_root();
    let apps = bundle.web_root.join("apps");
    let moved = temporary.path().join("moved-apps");
    std::fs::rename(&apps, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &apps).unwrap();
    let legacy = apps.join("web/dist");
    assert_eq!(
        select(&bundle, &legacy),
        Ok((moved.join("web/dist").canonicalize().unwrap(), false))
    );
    std::fs::create_dir_all(moved.join("ui/dist")).unwrap();
    assert_eq!(
        select(&bundle, &legacy),
        Ok((moved.join("ui/dist").canonicalize().unwrap(), true))
    );
}
