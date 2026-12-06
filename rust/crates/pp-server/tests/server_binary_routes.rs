//! The shipped `pp-server` binary with both rebuild gates on serves the Rust
//! product routes without a Node child.

#[path = "../../pp-storage/tests/common/process.rs"]
mod child_process;
#[path = "../../pp-core/tests/support/process_tree.rs"]
mod process_tree;
#[path = "../../pp-core/tests/support/release.rs"]
mod release;
#[path = "support/stop.rs"]
mod stop;

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    path::Path,
    process::Stdio,
    time::{Duration, Instant},
};

/// One HTTP/1.1 exchange; returns the raw response.
fn exchange(origin: &str, method: &str, path: &str, cookie: &str, body: &str) -> String {
    exchange_with(origin, method, path, cookie, body, "")
}

/// `exchange` with extra header lines, each ending in `\r\n`.
fn exchange_with(
    origin: &str,
    method: &str,
    path: &str,
    cookie: &str,
    body: &str,
    headers: &str,
) -> String {
    let host = origin.trim_start_matches("http://");
    let mut stream = TcpStream::connect(host).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\nCookie: {cookie}\r\n{headers}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response
}

fn cookie(response: &str) -> String {
    response
        .lines()
        .find_map(|line| line.strip_prefix("set-cookie: "))
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}

/// Asserts the live process tree under `pp-server`: no child process in
/// Rust-only mode.
fn check_children(server: u32) {
    let children = process_tree::descendants(server);
    assert_eq!(children, [], "Rust-only pp-server started a process");
}

fn run(value: &str, root: &Path) {
    let bundle = release::launch(root.join("data")).bundle;
    let credentials = root.join("credentials.json");
    let mut command = child_process::command(child_process::bin_exe("pp-server"));
    stop::own_process_group(&mut command);
    let mut child = command
        .env_remove("PP_LISTEN_ADDR")
        .args(["--data".as_ref(), root.join("data").as_os_str()])
        .args(["--web".as_ref(), bundle.web_root.as_os_str()])
        .args(["--commit", &bundle.commit])
        .args(["--test-credential-file".as_ref(), credentials.as_os_str()])
        .env("PP_DESKTOP_REBUILD", value)
        // A pinned latest version answers the update check with no outbound
        // request; the repository shows the server read its environment.
        .env_remove("PRINT_PARTNER_UPDATE_CHECK")
        .env("GITHUB_REPO", "example/update-fake")
        .env("PRINT_PARTNER_LATEST_VERSION", "v999.0.0")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut origin = String::new();
    stdout.read_line(&mut origin).unwrap();
    let origin = origin.trim().to_owned();
    let receipt: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&credentials).unwrap()).unwrap();
    assert!(receipt["child_pid"].is_null(), "{receipt}");
    check_children(child.id());
    let bootstrap = receipt["bootstrap_url"].as_str().unwrap();
    let response = exchange(
        &origin,
        "GET",
        bootstrap.strip_prefix(&origin).unwrap(),
        "",
        "",
    );
    assert!(response.starts_with("HTTP/1.1 303"), "{response}");
    let desktop = cookie(&response);
    let cookies = rust_routes(&origin, &desktop);
    let checked = std::panic::catch_unwind(|| update_checks_on(&origin, &cookies));
    if let Err(panic) = checked {
        let _ = child.kill();
        let _ = child.wait();
        std::panic::resume_unwind(panic);
    }
    check_children(child.id());

    // With Rust routes, logout revokes the Rust session and the headless
    // server keeps serving until its stop signal (GRE-1453), then prints its
    // shutdown receipt.
    let response = exchange(&origin, "POST", "/auth/logout", &cookies, "");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains("set-cookie: pp_session=;"), "{response}");
    // Logout no longer ends the child, so a failed check must.
    let checked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        signed_out_keeps_serving(&origin, &desktop, &cookies, &mut child)
    }));
    if let Err(panic) = checked {
        let _ = child.kill();
        let _ = child.wait();
        std::panic::resume_unwind(panic);
    }
    stop::send_stop_signal(&child);
    let mut rest = String::new();
    stdout.read_to_string(&mut rest).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < deadline, "pp-server did not stop");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success(), "{rest}");
    let receipt: serde_json::Value = serde_json::from_str(rest.trim()).unwrap();
    assert_eq!(receipt["storage_released"], true, "{receipt}");
    assert_eq!(receipt["errors"], serde_json::json!([]), "{receipt}");
}

/// After logout the headless server still runs: health reports signed out,
/// the sign-in page loads, the old Rust session authorizes nothing, and
/// signing in again works without a restart.
fn signed_out_keeps_serving(
    origin: &str,
    desktop: &str,
    signed_out: &str,
    child: &mut std::process::Child,
) {
    let running = |child: &mut std::process::Child| child.try_wait().unwrap().is_none();
    assert!(running(child), "pp-server stopped on logout");
    let response = exchange(origin, "GET", "/health", desktop, "");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains(r#""authenticated":false"#), "{response}");
    let response = exchange_with(
        origin,
        "GET",
        "/login",
        desktop,
        "",
        "Accept: text/html\r\n",
    );
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains("content-type: text/html"), "{response}");
    for path in ["/auth/me", "/api/v1/plans"] {
        let response = exchange(origin, "GET", path, signed_out, "");
        assert!(response.starts_with("HTTP/1.1 401"), "{path}: {response}");
    }
    let response = exchange(
        origin,
        "POST",
        "/auth/login",
        desktop,
        r#"{"email":"server@example.test","password":"password-1234"}"#,
    );
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let again = format!("{desktop}; {}", cookie(&response));
    let response = exchange(origin, "GET", "/api/v1/plans", &again, "");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(running(child), "pp-server stopped after signing in again");
}

/// `pp-server` turns update checks on and configures them from its
/// environment (GRE-1419); the desktop launcher keeps them off.
fn update_checks_on(origin: &str, cookies: &str) {
    for path in [
        "/settings/update-check?refresh=1",
        "/api/v1/settings/update-check",
    ] {
        let response = exchange(origin, "GET", path, cookies, "");
        assert!(response.starts_with("HTTP/1.1 200"), "{path}: {response}");
        let (_, body) = response.split_once("\r\n\r\n").unwrap();
        let body: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(body["enabled"], true, "{path}: {body}");
        assert_eq!(body["latest_version"], "v999.0.0", "{path}: {body}");
        assert_eq!(body["update_available"], true, "{path}: {body}");
        assert_eq!(
            body["release_url"], "https://github.com/example/update-fake/releases",
            "{path}: {body}"
        );
        assert!(body["checked_at"].is_string(), "{path}: {body}");
    }
}

/// Desktop admission alone is not a session; Rust auth answers until a user
/// registers.
fn rust_routes(origin: &str, desktop: &str) -> String {
    // The UI turns on its rebuild behavior only when health advertises this.
    let response = exchange(origin, "GET", "/health", desktop, "");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(
        response.contains(r#""tenant_feature_toggles""#),
        "{response}"
    );
    let response = exchange(origin, "GET", "/api/v1/plans", desktop, "");
    assert!(response.starts_with("HTTP/1.1 401"), "{response}");
    assert!(response.contains("Authentication required"), "{response}");
    let response = exchange(
        origin,
        "POST",
        "/auth/register",
        desktop,
        r#"{"email":"server@example.test","password":"password-1234"}"#,
    );
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let both = format!("{desktop}; {}", cookie(&response));
    let response = exchange(origin, "GET", "/api/v1/plans", &both, "");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains(r#""profiles":[]"#), "{response}");
    // Paths no Rust route serves get a Rust 404.
    for (method, path) in [
        ("GET", "/api/v1/printers"),
        ("POST", "/api/v1/integrations"),
    ] {
        let response = exchange(origin, method, path, &both, "{}");
        assert!(
            response.starts_with("HTTP/1.1 404"),
            "{method} {path}: {response}"
        );
    }
    both
}

#[test]
fn slice0_mount_server_binary_serves_rust_routes() {
    assert!(
        pp_core::DesktopRebuild::from_value(Some("1")).enabled(),
        "pp-server must be built with desktop_rebuild"
    );
    for value in ["1", "true"] {
        // The root used to be `pp-slice0-server-<value>-<pid>` under the temp
        // directory, created recursively and then chmodded, so a directory
        // already at that name was reused, re-moded, and deleted. Put one
        // there and check the test leaves it alone.
        let old_name =
            std::env::temp_dir().join(format!("pp-slice0-server-{value}-{}", std::process::id()));
        let planted = std::fs::create_dir(&old_name).is_ok();
        if planted {
            set_mode(&old_name, 0o755);
            let keep = old_name.join("keep");
            std::fs::write(&keep, b"x").unwrap();
            // `fs::write` is masked. umask 0400 leaves mode 0266, which the
            // owner cannot read back. chmod is not masked.
            set_mode(&keep, 0o644);
        }
        // Storage refuses a data directory other accounts can write to, so
        // the root is a new, empty 0o700 directory under any umask.
        let root = pp_testkit::private_temp_dir(None).unwrap();
        assert_ne!(root.path(), old_name);
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
        assert_mode(root.path(), 0o700);
        run(value, root.path());
        root.close().unwrap();
        if planted {
            assert_mode(&old_name, 0o755);
            assert_eq!(std::fs::read(old_name.join("keep")).unwrap(), b"x");
            std::fs::remove_dir_all(&old_name).unwrap();
        }
    }
}

fn set_mode(path: &Path, mode: u32) {
    #[cfg(unix)]
    std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(mode)).unwrap();
    #[cfg(not(unix))]
    let _ = (path, mode);
}

fn assert_mode(path: &Path, mode: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let actual = std::fs::symlink_metadata(path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(actual, mode, "{}", path.display());
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
}
