#![cfg(feature = "desktop_rebuild")]

#[path = "support/loopback.rs"]
mod loopback;

use axum::{Extension, Router, http::StatusCode};
use pp_api::{
    NetworkAdmission,
    accepted::AcceptedHttpConfig,
    exports::{exports_router, exports_router_with_slicer},
};
use pp_services::native_slicers::{
    Artifact, Delivery, Handoff, HandoffFailure, Instance, NativeRoots, NativeSlicerReport, Picker,
    discover_all_macos,
};
use pp_storage::{Limits, WriterOwner};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

const DISCOVERY: &str = "/api/v2/slicer-instances/discovery";
const PICKER: &str = "/api/v2/slicer-instances";
const COOKIE: &str = "pp_session=read-fixture-secret";

struct DefaultDiscoveryHandoff;

impl Handoff for DefaultDiscoveryHandoff {
    fn picker(&self) -> Picker {
        Picker {
            instances: vec![Instance {
                id: "orca".into(),
                name: "OrcaSlicer".into(),
                available: true,
            }],
            default_instance_id: Some("orca".into()),
        }
    }

    fn deliver(
        &self,
        _instance_id: Option<&str>,
        _artifact: Artifact,
    ) -> Result<Delivery, HandoffFailure> {
        Err(HandoffFailure::Unavailable)
    }
}

struct FixtureDiscoveryHandoff {
    roots: NativeRoots,
    calls: AtomicUsize,
}

impl FixtureDiscoveryHandoff {
    fn new(roots: NativeRoots) -> Self {
        Self {
            roots,
            calls: AtomicUsize::new(0),
        }
    }
}

impl Handoff for FixtureDiscoveryHandoff {
    fn picker(&self) -> Picker {
        Picker {
            instances: vec![Instance {
                id: "orca".into(),
                name: "OrcaSlicer".into(),
                available: true,
            }],
            default_instance_id: Some("orca".into()),
        }
    }

    fn deliver(
        &self,
        _instance_id: Option<&str>,
        _artifact: Artifact,
    ) -> Result<Delivery, HandoffFailure> {
        Err(HandoffFailure::Unavailable)
    }

    fn discover_native(&self) -> NativeSlicerReport {
        self.calls.fetch_add(1, Ordering::SeqCst);
        discover_all_macos(&self.roots)
    }
}

fn open_fixture() -> (tempfile::TempDir, WriterOwner) {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("print-partner.db"),
        include_bytes!("../../pp-storage/tests/fixtures/accepted-plate-node.db"),
    )
    .unwrap();
    let owner = WriterOwner::open(dir.path(), Limits::default()).unwrap().0;
    (dir, owner)
}

fn mount_router(
    owner: &WriterOwner,
    flag: Option<&str>,
    slicer: Option<Arc<dyn Handoff>>,
) -> Router {
    let config = AcceptedHttpConfig::from_startup(loopback::ORIGIN, "default", flag).unwrap();
    exports_router_with_slicer(config, owner.accepted_reads().unwrap(), slicer)
}

fn write_bundle(root: &Path, name: &str, executable: &str, version: &str) {
    let contents = root.join(name).join("Contents");
    fs::create_dir_all(contents.join("MacOS")).unwrap();
    let binary = contents.join("MacOS").join(executable);
    fs::write(&binary, b"fixture, never executed").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
    }
    fs::write(
        contents.join("Info.plist"),
        format!(
            "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>CFBundleExecutable</key><string>{executable}</string><key>CFBundleShortVersionString</key><string>{version}</string></dict></plist>"
        ),
    )
    .unwrap();
}

async fn get_with_headers(
    router: &Router,
    path: &str,
    cookie: Option<&str>,
    headers: &[(&str, &str)],
) -> (StatusCode, Option<String>, Value) {
    let mut builder = axum::http::Request::builder().method("GET").uri(path);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    if let Some(cookie) = cookie {
        builder = builder.header("cookie", cookie);
    }
    let response = loopback::respond(router, builder, Vec::new()).await;
    let status = response.status();
    let cache_control = response
        .headers()
        .get(axum::http::header::CACHE_CONTROL)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, cache_control, body)
}

#[tokio::test]
async fn ticket_t_44_discovery_refuses_unauthenticated_api_key_and_network_admission() {
    let (_data, owner) = open_fixture();
    let fixture_dir = tempfile::tempdir().unwrap();
    let roots = NativeRoots {
        home_dir: fixture_dir.path().join("home"),
        system_applications: fixture_dir.path().join("Applications"),
    };
    let adapter = Arc::new(FixtureDiscoveryHandoff::new(roots));
    let router = mount_router(&owner, Some("1"), Some(adapter.clone()));
    let network = router.clone().layer(Extension(NetworkAdmission {
        origin: loopback::ORIGIN.into(),
        host: "127.0.0.1:4100".into(),
    }));
    let without_slicer = exports_router(
        AcceptedHttpConfig::from_startup(loopback::ORIGIN, "default", Some("1")).unwrap(),
        owner.accepted_reads().unwrap(),
    );
    let disabled = mount_router(&owner, None, Some(adapter.clone()));

    let (status, _) = loopback::send(&router, "GET", DISCOVERY, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _) =
        loopback::send(&router, "GET", DISCOVERY, None, Some("pp_session=invalid")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = loopback::send_with_headers(
        &router,
        "GET",
        DISCOVERY,
        None,
        Vec::new(),
        None,
        &[("authorization", "Bearer api-key-secret")],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["detail"], "Desktop session required");

    let (status, body) = loopback::send_with_headers(
        &router,
        "GET",
        DISCOVERY,
        None,
        Vec::new(),
        None,
        &[("x-print-partner-api-key", "api-key-secret")],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["detail"], "Desktop session required");

    let (status, body) = loopback::send(&network, "GET", DISCOVERY, None, Some(COOKIE)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["detail"], "Local desktop only");

    assert_eq!(
        loopback::send(&without_slicer, "GET", DISCOVERY, None, Some(COOKIE))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        loopback::send(&disabled, "GET", DISCOVERY, None, Some(COOKIE))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(adapter.calls.load(Ordering::SeqCst), 0);
    owner.shutdown().unwrap();
}

#[tokio::test]
async fn ticket_t_44_discovery_returns_installed_absent_and_no_store_preserving_picker() {
    let (_data, owner) = open_fixture();
    let fixture_dir = tempfile::tempdir().unwrap();
    let home = fixture_dir.path().join("home");
    let apps = fixture_dir.path().join("Applications");
    let roots = NativeRoots {
        home_dir: home.clone(),
        system_applications: apps.clone(),
    };
    write_bundle(&apps, "OrcaSlicer.app", "OrcaSlicer", "2.3.1");
    let orca_config = home.join("Library/Application Support/OrcaSlicer");
    fs::create_dir_all(&orca_config).unwrap();

    let adapter = Arc::new(FixtureDiscoveryHandoff::new(roots));
    let router = mount_router(&owner, Some("1"), Some(adapter));

    let (status, cache_control, body) =
        get_with_headers(&router, DISCOVERY, Some(COOKIE), &[]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(cache_control.as_deref(), Some("no-store"));
    assert_eq!(
        body,
        json!({
            "slicers": [
                {
                    "kind": "orca",
                    "state": "installed",
                    "version": "2.3.1",
                    "config_dir": orca_config.display().to_string(),
                },
                {
                    "kind": "bambu",
                    "state": "absent",
                }
            ]
        })
    );
    assert!(!body.to_string().contains("Contents/MacOS"));

    // Picker route stays unchanged.
    let (picker_status, picker_cache, picker_body) =
        get_with_headers(&router, PICKER, Some(COOKIE), &[]).await;
    assert_eq!(picker_status, StatusCode::OK);
    assert_eq!(picker_cache.as_deref(), Some("no-store"));
    assert_eq!(
        picker_body,
        json!({
            "instances": [{"id": "orca", "name": "OrcaSlicer", "available": true}],
            "default_instance_id": "orca",
        })
    );
    owner.shutdown().unwrap();
}

#[tokio::test]
async fn ticket_t_44_discovery_reports_invalid_bundle_problems_and_default_unsupported() {
    let (_data, owner) = open_fixture();
    let fixture_dir = tempfile::tempdir().unwrap();
    let home = fixture_dir.path().join("home");
    let apps = fixture_dir.path().join("Applications");
    let roots = NativeRoots {
        home_dir: home.clone(),
        system_applications: apps.clone(),
    };
    write_bundle(
        &home.join("Applications"),
        "Bambu Studio.app",
        "BambuStudio",
        "2.2.0",
    );
    let router = mount_router(
        &owner,
        Some("1"),
        Some(Arc::new(FixtureDiscoveryHandoff::new(roots))),
    );

    for (setup, problem) in [
        (
            Box::new(|app: &Path| {
                write_bundle(&apps, "OrcaSlicer.app", "OrcaSlicer", "2.3.1");
                fs::write(app.join("Contents/Info.plist"), b"not a plist").unwrap();
            }) as Box<dyn FnOnce(&Path)>,
            "metadata",
        ),
        (
            Box::new(|_app: &Path| {
                write_bundle(&apps, "OrcaSlicer.app", "unexpected", "2.3.1");
            }),
            "executable",
        ),
        (
            Box::new(|_app: &Path| {
                write_bundle(&apps, "OrcaSlicer.app", "OrcaSlicer", "   ");
            }),
            "version",
        ),
    ] {
        setup(&apps.join("OrcaSlicer.app"));
        let (status, cache_control, body) =
            get_with_headers(&router, DISCOVERY, Some(COOKIE), &[]).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(cache_control.as_deref(), Some("no-store"));
        assert_eq!(
            body,
            json!({
                "slicers": [
                    {
                        "kind": "orca",
                        "state": "invalid_bundle",
                        "problem": problem,
                    },
                    {
                        "kind": "bambu",
                        "state": "installed",
                        "version": "2.2.0",
                    }
                ]
            })
        );
    }

    // Default `Handoff::discover_native` reports explicit `unsupported`.
    let default_router = mount_router(&owner, Some("1"), Some(Arc::new(DefaultDiscoveryHandoff)));
    let (status, cache_control, body) =
        get_with_headers(&default_router, DISCOVERY, Some(COOKIE), &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cache_control.as_deref(), Some("no-store"));
    assert_eq!(
        body,
        json!({
            "slicers": [
                {"kind": "orca", "state": "unsupported"},
                {"kind": "bambu", "state": "unsupported"},
            ]
        })
    );
    owner.shutdown().unwrap();
}
