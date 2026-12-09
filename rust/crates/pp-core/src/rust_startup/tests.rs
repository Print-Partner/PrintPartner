//! Rust-only startup order on disposable pp-testkit installations, including a
//! copied Node schema 34 database: the marker decision comes first, and a
//! refused directory does not reach release verification.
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
}

type Trace = Arc<Mutex<Vec<Seen>>>;

fn observe(trace: &Trace, directory: &Path, step: Step) {
    trace.lock().unwrap().push(Seen {
        step,
        marker: directory.join(MARKER_FILE).exists(),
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
    assert!(!before_decision.marker);
    // The decision wrote the marker; verification runs after it.
    let verify = at(Step::Verify);
    assert!(verify.marker, "verification ran before the marker decision");
    admitted.writer.shutdown().unwrap();
}

#[tokio::test]
async fn accepted_schema_34_directory_runs_verify_after_the_marker_decision() {
    let installation = marked_schema_34();
    let trace = Trace::default();
    let admitted = admit(&installation, WriterGate::SwitchOn, &trace, Ok(()))
        .await
        .unwrap();
    let seen = trace.lock().unwrap().clone();
    assert_eq!(
        steps(&trace),
        [Step::MarkerDecision, Step::Accepted, Step::Verify]
    );
    let verify = seen.iter().find(|seen| seen.step == Step::Verify).unwrap();
    assert!(verify.marker, "verification ran before the marker decision");
    admitted.writer.shutdown().unwrap();
}

#[tokio::test]
async fn failed_verification_releases_the_lease() {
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
    assert!(directory.join(MARKER_FILE).exists());
    reopen_and_close(&installation);
}

/// A web root with an empty `apps` directory, for `replacement_assets`.
fn web_root() -> (tempfile::TempDir, crate::VerifiedBundle) {
    let temporary = tempfile::tempdir().unwrap();
    let web_root = temporary.path().join("web");
    std::fs::create_dir_all(web_root.join("apps")).unwrap();
    let bundle = crate::VerifiedBundle {
        web_root,
        runtime_version: "0.0.0".into(),
        commit: "0".repeat(40),
    };
    (temporary, bundle)
}

fn select(bundle: &crate::VerifiedBundle) -> Result<PathBuf, String> {
    rust_startup::replacement_assets(bundle).map_err(|error| error.to_string())
}

/// The replacement UI is the only UI: without it the release does not start.
#[test]
fn replacement_assets_requires_an_installed_replacement() {
    let (_temporary, bundle) = web_root();
    let missing = Err("Replacement UI bundle missing".to_owned());
    assert_eq!(select(&bundle), missing);
    // `apps/ui` without `dist` is still missing.
    let ui = bundle.web_root.join("apps/ui");
    std::fs::create_dir(&ui).unwrap();
    assert_eq!(select(&bundle), missing);
    std::fs::create_dir(ui.join("dist")).unwrap();
    assert_eq!(select(&bundle), Ok(ui.join("dist").canonicalize().unwrap()));
}

/// A link at `apps/ui/dist` or `apps/ui`, dangling or not, refuses startup
/// instead of being followed.
#[cfg(unix)]
#[test]
fn replacement_assets_refuses_a_linked_or_dangling_replacement_root() {
    use std::os::unix::fs::symlink;
    for linked in ["apps/ui/dist", "apps/ui"] {
        for target in ["missing", "built"] {
            let (temporary, bundle) = web_root();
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
                select(&bundle),
                Err("Release inventory contains a symlink".to_owned()),
                "{linked} -> {}",
                target.display()
            );
        }
    }
}

/// `apps` belongs to the install location and is not checked: the replacement
/// under a linked `apps` is selected through the link. Release verification
/// then canonicalizes the root it measures.
#[cfg(unix)]
#[test]
fn replacement_assets_resolves_a_linked_apps_directory() {
    let (temporary, bundle) = web_root();
    let apps = bundle.web_root.join("apps");
    let moved = temporary.path().join("moved-apps");
    std::fs::rename(&apps, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &apps).unwrap();
    std::fs::create_dir_all(moved.join("ui/dist")).unwrap();
    assert_eq!(
        select(&bundle),
        Ok(moved.join("ui/dist").canonicalize().unwrap())
    );
}
