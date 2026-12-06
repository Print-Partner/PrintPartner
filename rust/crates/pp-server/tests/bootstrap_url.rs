//! `pp-server bootstrap-url` against a running Rust-only server: each URL signs
//! in once, an unused URL expires after 60 seconds, the wrong data directory
//! and a stopped server fail without writing anything, and no URL or token
//! reaches the server's stdout, stderr or status file. On an explicit
//! non-loopback listener the URL names that listener's address and port.
#![cfg(all(unix, feature = "desktop_rebuild"))]

#[path = "../../pp-storage/tests/common/process.rs"]
mod child_process;
#[path = "../../pp-core/tests/support/release.rs"]
mod release;
#[path = "support/rust_only.rs"]
mod rust_only;

use rust_only::{Server, server_binary};
use std::{
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::Path,
    process::Output,
    time::{Duration, Instant},
};

fn bootstrap_url(data: &Path) -> Output {
    child_process::command(server_binary())
        .args(["bootstrap-url", "--data"])
        .arg(data)
        .output()
        .unwrap()
}

fn fresh_url(data: &Path) -> String {
    let output = bootstrap_url(data);
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let url = String::from_utf8(output.stdout).unwrap();
    url.strip_suffix('\n').unwrap().to_owned()
}

/// The token in a bootstrap URL, which must point at `origin`.
fn token(url: &str, origin: &str) -> String {
    let prefix = format!("{origin}/__desktop/bootstrap?token=");
    let token = url.strip_prefix(&prefix).unwrap_or_else(|| panic!("{url}"));
    assert_eq!(token.len(), 64, "{url}");
    token.to_owned()
}

/// The whole response to a GET for `target` on `origin`, with the given extra
/// header lines.
fn get(origin: &str, target: &str, headers: &str) -> String {
    let authority = origin.strip_prefix("http://").unwrap();
    let mut stream = std::net::TcpStream::connect(authority).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(
        stream,
        "GET {target} HTTP/1.1\r\nHost: {authority}\r\n{headers}Connection: close\r\n\r\n"
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response
}

/// The `name=value` pair of the response's session cookie, if it set one.
fn session_cookie(response: &str) -> Option<String> {
    response.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("set-cookie")
            .then(|| value.trim().split(';').next().unwrap().to_owned())
    })
}

/// The status line of a GET for the bootstrap URL with `token`.
fn redeem(origin: &str, token: &str) -> String {
    redeem_for_cookie(origin, token).0
}

/// The status line of a GET for the bootstrap URL with `token`, and the
/// session cookie it set.
fn redeem_for_cookie(origin: &str, token: &str) -> (String, Option<String>) {
    let response = get(origin, &format!("/__desktop/bootstrap?token={token}"), "");
    let status = response.lines().next().unwrap_or_default().to_owned();
    let cookie = session_cookie(&response);
    if status.contains(" 303 ") {
        assert!(cookie.is_some(), "a redeemed URL sets the session cookie");
    }
    (status, cookie)
}

/// An IPv4 address of a local interface other than loopback, if any.
fn non_loopback_ipv4() -> Option<std::net::Ipv4Addr> {
    let mut list = std::ptr::null_mut();
    // SAFETY: getifaddrs writes a list head to `list`, freed below.
    if unsafe { libc::getifaddrs(&raw mut list) } != 0 {
        return None;
    }
    let mut found = None;
    let mut entry = list;
    while found.is_none() && !entry.is_null() {
        // SAFETY: `entry` is a node of the list getifaddrs returned, which
        // stays valid until freeifaddrs.
        let interface = unsafe { &*entry };
        let address = interface.ifa_addr;
        // SAFETY: an AF_INET `ifa_addr` points at a sockaddr_in.
        if !address.is_null() && i32::from(unsafe { (*address).sa_family }) == libc::AF_INET {
            let ip = std::net::Ipv4Addr::from(u32::from_be(unsafe {
                (*address.cast::<libc::sockaddr_in>()).sin_addr.s_addr
            }));
            found = (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip);
        }
        entry = interface.ifa_next;
    }
    // SAFETY: `list` came from getifaddrs and is freed once.
    unsafe { libc::freeifaddrs(list) };
    found
}

fn listing(directory: &Path) -> Vec<std::ffi::OsString> {
    let mut names: Vec<_> = std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    names
}

#[test]
fn bootstrap_url_signs_in_once_expires_and_never_reaches_server_output() {
    // Under /tmp: the socket path must fit in about 100 bytes, which macOS's
    // per-user temporary directory leaves no room for.
    // Mode 0700 whatever the umask, as pp-storage's scratch directories: the
    // client refuses a data directory other accounts can write.
    let root = tempfile::Builder::new()
        .prefix("ppb-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
        .unwrap();
    let root = root.path();
    let server = Server::start(root);
    let (data, status) = (server.data.clone(), server.status.clone());
    let origin = server.origin().to_owned();

    // Single use: the first GET signs in, the second is refused.
    let first = token(&fresh_url(&data), &origin);
    assert!(redeem(&origin, &first).contains(" 303 "));
    assert!(redeem(&origin, &first).contains(" 401 "));

    // Expiry: an unused URL works only within 60 seconds.
    let unused = token(&fresh_url(&data), &origin);
    let minted = Instant::now();
    assert_ne!(unused, first, "each request mints a new token");

    // The wrong directory, an empty one this account owns, fails and stays empty.
    let other = root.join("other");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&other)
        .unwrap();
    let output = bootstrap_url(&other);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        format!(
            "bootstrap-url: No pp-server is running on {}\n",
            other.display()
        )
    );
    assert!(listing(&other).is_empty());

    let recorded = std::fs::read_to_string(&status).unwrap();
    std::thread::sleep(Duration::from_secs(61).saturating_sub(minted.elapsed()));
    assert!(redeem(&origin, &unused).contains(" 401 "));

    let (exit, stdout, stderr) = server.stop();
    assert!(exit.success());
    for text in [&stdout, &stderr, &recorded] {
        for secret in [
            first.as_str(),
            unused.as_str(),
            "__desktop/bootstrap",
            "token=",
        ] {
            assert!(!text.contains(secret), "{secret:?} leaked into {text}");
        }
    }

    // A stopped server takes its socket with it, and the command fails.
    assert!(!data.join(".pp-server-bootstrap.sock").exists());
    let before = listing(&data);
    let output = bootstrap_url(&data);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("No pp-server is running"),
        "{output:?}"
    );
    assert_eq!(listing(&data), before);
}

/// GRE-1414: on an explicit listener bound to a real non-loopback address,
/// the socket-minted URL names that address and the bound port, signs in
/// once through that listener, and refuses a replay.
#[test]
fn bootstrap_url_on_a_non_loopback_listener_names_its_address_and_signs_in_once() {
    let Some(ip) = non_loopback_ipv4() else {
        panic!("this test needs a local non-loopback IPv4 address");
    };
    let root = tempfile::Builder::new()
        .prefix("ppb-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
        .unwrap();
    let server = Server::start_with_listener(root.path(), Some(&format!("{ip}:0")), None);
    let data = server.data.clone();
    let origin = server.origin().to_owned();
    let port = origin
        .strip_prefix(&format!("http://{ip}:"))
        .unwrap_or_else(|| panic!("{origin} names {ip}"));
    assert_ne!(port.parse::<u16>().unwrap(), 0, "{origin}");

    let url = fresh_url(&data);
    let without_token = url.split('?').next().unwrap();
    assert!(!url.contains("127.0.0.1"), "{without_token}");
    let token = token(&url, &origin);

    // Before sign-in the listener admits no one.
    let origin_header = format!("Origin: {origin}\r\n");
    let refused = get(&origin, "/__runtime", &origin_header);
    assert!(refused.starts_with("HTTP/1.1 401 "), "{refused}");

    let (status, cookie) = redeem_for_cookie(&origin, &token);
    assert!(status.contains(" 303 "), "{status}");
    let headers = format!("{origin_header}Cookie: {}\r\n", cookie.unwrap());
    for target in ["/__runtime", "/auth/status"] {
        let admitted = get(&origin, target, &headers);
        assert!(
            admitted.starts_with("HTTP/1.1 200 "),
            "{target}: {admitted}"
        );
    }

    // Replay: the same URL is refused and sets no session.
    let (status, cookie) = redeem_for_cookie(&origin, &token);
    assert!(status.contains(" 401 "), "{status}");
    assert_eq!(cookie, None);

    let (exit, stdout, stderr) = server.stop();
    assert!(exit.success());
    for text in [&stdout, &stderr] {
        for secret in [token.as_str(), "__desktop/bootstrap", "token="] {
            assert!(!text.contains(secret), "{secret:?} leaked into {text}");
        }
    }
}

#[test]
fn bootstrap_url_help_exits_zero() {
    let output = child_process::command(server_binary())
        .args(["bootstrap-url", "--help"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).starts_with("Usage: pp-server bootstrap-url"));
}

#[test]
fn bootstrap_url_refuses_a_directory_another_account_owns() {
    // SAFETY: geteuid has no preconditions and touches no memory.
    if unsafe { libc::geteuid() } == 0 {
        return; // root owns `/`; the unit tests cover a foreign owner.
    }
    let output = bootstrap_url(Path::new("/"));
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "bootstrap-url: / belongs to another account; run this as the account that runs pp-server\n"
    );
}
