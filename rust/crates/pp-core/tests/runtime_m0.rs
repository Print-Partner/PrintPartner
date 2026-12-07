use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use hyper_util::rt::TokioIo;
use pp_core::CoreRuntime;
use std::path::{Path, PathBuf};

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

#[path = "support/process_tree.rs"]
mod process_tree;

#[path = "support/release.rs"]
mod release;
use release::{launch, launch_from_manifest};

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
