use anyhow::{Context, Result, bail};
use pp_core::{CoreRuntime, DesktopLaunch, DesktopRebuild, IncompatibleSchema, VerifiedBundle};
use std::io::Write;

mod args;
#[cfg(unix)]
mod bootstrap;
mod health;
#[cfg(feature = "desktop_rebuild")]
mod import;
mod mcp_stdio;
#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as platform;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as platform;

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1).peekable();
    if args.peek().map(String::as_str) == Some("healthcheck") {
        args.next();
        return healthcheck(args);
    }
    if args.peek().map(String::as_str) == Some("bootstrap-url") {
        args.next();
        return bootstrap_url(args);
    }
    if args.peek().map(String::as_str) == Some("import") {
        args.next();
        return import(args);
    }
    if args.peek().map(String::as_str) == Some("mcp-stdio") {
        args.next();
        return mcp_stdio(args);
    }
    // The headless server's tracing events go to stderr, which a container
    // collects (provisional, GRE-1457). The subcommands above print only
    // their own output.
    pp_core::CoreLog::stderr().install();
    let result = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(serve(args.collect()));
    // An unsupported schema or unfinished import stays refused until someone
    // acts, so exit with a code a restart policy can tell apart from a crash.
    if let Err(ref error) = result {
        if let Some(refusal) = error
            .chain()
            .find_map(|cause| cause.downcast_ref::<IncompatibleSchema>())
        {
            eprintln!("{}", refusal.diagnostic());
            eprintln!("{refusal}");
            std::process::exit(INCOMPATIBLE_STORAGE_EXIT);
        }
        if let Some((reason, refusal)) = unfinished_import_refusal(error) {
            eprintln!("unfinished_import: reason={reason}");
            eprintln!("{refusal}");
            std::process::exit(INCOMPATIBLE_STORAGE_EXIT);
        }
    }
    result
}

/// `EX_CONFIG` from sysexits.h: the data folder needs a person to act.
const INCOMPATIBLE_STORAGE_EXIT: i32 = 78;

#[cfg(feature = "desktop_rebuild")]
fn unfinished_import_refusal(error: &anyhow::Error) -> Option<(&'static str, String)> {
    use pp_core::first_run::{StartRefusal, Unfinished};
    let refusal = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<StartRefusal>())?;
    let reason = match refusal.0 {
        Unfinished::StagePresent => "stage_present",
        Unfinished::Unmarked => "unmarked",
        Unfinished::IncompleteReport => "incomplete_report",
    };
    Some((reason, refusal.to_string()))
}

#[cfg(not(feature = "desktop_rebuild"))]
fn unfinished_import_refusal(_: &anyhow::Error) -> Option<(&'static str, String)> {
    None
}

/// `pp-server healthcheck`: exits 0 when the probe passes, 1 when it fails.
fn healthcheck(args: impl Iterator<Item = String>) -> Result<()> {
    let (probe, status_file, timeout) = match health::parse(args)? {
        health::Command::Help => {
            println!("{}", health::USAGE);
            return Ok(());
        }
        health::Command::Check {
            probe,
            status_file,
            timeout,
        } => (probe, status_file, timeout),
    };
    match health::check(probe, &status_file, timeout) {
        Ok(line) => {
            println!("{line}");
            Ok(())
        }
        Err(error) => {
            println!("unhealthy: {error}");
            std::process::exit(1);
        }
    }
}

fn listen_address() -> Result<Option<std::net::SocketAddr>> {
    std::env::var_os("PP_LISTEN_ADDR")
        .map(|value| -> Result<std::net::SocketAddr> {
            let address: std::net::SocketAddr = value
                .to_str()
                .context("PP_LISTEN_ADDR must be UTF-8")?
                .parse()
                .context("Invalid PP_LISTEN_ADDR: expected IP:port")?;
            let ip = address.ip().to_canonical();
            anyhow::ensure!(
                !ip.is_multicast() && (!ip.is_unspecified() || address.ip().is_unspecified()),
                "Invalid PP_LISTEN_ADDR: multicast and mapped unspecified addresses are unsupported"
            );
            Ok(address)
        })
        .transpose()
}

fn take_bootstrap_url(runtime: &mut CoreRuntime, server_origin: &str) -> Result<String> {
    let url = runtime.take_launch_target()?.into_url();
    bootstrap_url_for(&url, runtime.origin(), server_origin)
}

/// `url`, minted for the runtime's loopback `origin`, moved onto
/// `server_origin`, the address and port clients reach. The error names
/// neither URL, so a token never reaches the server's output.
fn bootstrap_url_for(url: &str, origin: &str, server_origin: &str) -> Result<String> {
    let path_and_query = url
        .strip_prefix(origin)
        .filter(|rest| rest.starts_with('/'))
        .context("Bootstrap URL does not match runtime origin")?;
    Ok(format!("{server_origin}{path_and_query}"))
}

fn server_origin(origin: &str, listen: Option<std::net::SocketAddr>) -> Result<String> {
    match listen {
        Some(address) if !address.ip().is_unspecified() => {
            let mut bound: std::net::SocketAddr = origin.trim_start_matches("http://").parse()?;
            bound.set_ip(address.ip());
            Ok(format!("http://{bound}"))
        }
        _ => Ok(origin.to_owned()),
    }
}

/// `pp-server bootstrap-url`: prints a fresh sign-in URL from the running server.
#[cfg(unix)]
fn bootstrap_url(args: impl Iterator<Item = String>) -> Result<()> {
    let data = match bootstrap::parse(args)? {
        bootstrap::Command::Help => {
            println!("{}", bootstrap::USAGE);
            return Ok(());
        }
        bootstrap::Command::Request { data } => data,
    };
    match bootstrap::request(&data) {
        Ok(url) => {
            println!("{url}");
            Ok(())
        }
        Err(error) => {
            eprintln!("bootstrap-url: {error:#}");
            std::process::exit(1);
        }
    }
}

#[cfg(windows)]
fn bootstrap_url(_: impl Iterator<Item = String>) -> Result<()> {
    bail!("pp-server bootstrap-url needs a Unix socket and is not available on Windows")
}

/// `pp-server import`: the one-time import of a Node installation.
#[cfg(feature = "desktop_rebuild")]
fn import(args: impl Iterator<Item = String>) -> Result<()> {
    import::run(args)
}

#[cfg(not(feature = "desktop_rebuild"))]
fn import(_: impl Iterator<Item = String>) -> Result<()> {
    bail!("pp-server import needs a build with the desktop_rebuild feature")
}

/// `pp-server mcp-stdio`: MCP on stdio, forwarded to the running core.
/// Stdout carries only MCP messages; a refusal goes to stderr with exit 1.
fn mcp_stdio(args: impl Iterator<Item = String>) -> Result<()> {
    let command = match mcp_stdio::parse(args) {
        Ok(command) => command,
        Err(error) => refuse_mcp_stdio(error),
    };
    match command {
        mcp_stdio::Command::Help => {
            println!("{}", mcp_stdio::USAGE);
            Ok(())
        }
        mcp_stdio::Command::Bridge { url } => {
            let key = match mcp_stdio::api_key(std::env::var_os(mcp_stdio::KEY_VARIABLE)) {
                Ok(key) => key,
                Err(error) => refuse_mcp_stdio(error),
            };
            let runtime = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => refuse_mcp_stdio(error.into()),
            };
            match runtime.block_on(mcp_stdio::run(url, key)) {
                Ok(()) => Ok(()),
                Err(error) => {
                    // Print first. A name lookup runs on the blocking pool, and
                    // dropping this runtime waits for that lookup, so stderr and
                    // the exit would miss the handshake deadline.
                    eprintln!("mcp-stdio: {error:#}");
                    runtime.shutdown_timeout(std::time::Duration::from_millis(0));
                    std::process::exit(1);
                }
            }
        }
    }
}

fn refuse_mcp_stdio(error: anyhow::Error) -> ! {
    eprintln!("mcp-stdio: {error:#}");
    std::process::exit(1);
}

async fn serve(args: Vec<String>) -> Result<()> {
    let args::Arguments {
        data,
        web,
        node,
        commit,
        credential_file,
        status_file,
    } = args::parse(args.into_iter())?;
    let listen = listen_address()?;
    let web = web.context("--web is required")?.canonicalize()?;
    let package: serde_json::Value =
        serde_json::from_slice(&std::fs::read(web.join("package.json"))?)?;
    let version = package["version"]
        .as_str()
        .context("Package version missing")?;
    // A Rust-only start runs no Node child and does not measure Node, so the
    // Docker image ships none and omits --node.
    let node = match node {
        Some(node) => node.canonicalize()?,
        None if DesktopRebuild::from_env().enabled() => std::path::PathBuf::new(),
        None => bail!("--node is required"),
    };
    let status = status_file.map(health::StatusFile::create).transpose()?;
    let bundle = VerifiedBundle {
        node,
        entry: web.join("apps/server/dist/current/desktop.js"),
        web_root: web.clone(),
        runtime_version: format!("{version}-web"),
        commit: commit.context("--commit is required")?,
    };
    let data = data.context("--data is required")?;
    let mut runtime = CoreRuntime::start_for_server(
        DesktopLaunch {
            data_dir: data.clone(),
            assets: web.join("apps/web/dist"),
            bundle,
        },
        listen,
    )
    .await?;
    let server_origin = server_origin(runtime.origin(), listen)?;
    if let Some(path) = credential_file {
        let url = take_bootstrap_url(&mut runtime, &server_origin)?;
        let child_pid: Option<u32> = None;
        let result = (|| -> Result<()> {
            let mut file = platform::create_private_file(&path)?;
            file.write_all(
                serde_json::json!({"bootstrap_url":url, "child_pid":child_pid, "runtime_dir":runtime.runtime_dir()})
                    .to_string()
                    .as_bytes(),
            )?;
            file.sync_all()?;
            Ok(())
        })();
        if let Err(error) = result {
            let receipt = runtime.shutdown().await;
            anyhow::ensure!(receipt.complete(), "Desktop shutdown incomplete");
            return Err(error);
        }
    }
    // `pp-server bootstrap-url` reaches a Rust-only runtime through this socket.
    #[cfg(unix)]
    let bootstrap = bootstrap::start(&runtime, &data, &server_origin);
    // Register signal streams before announcing the origin: a signal sent right after
    // the origin line is queued here instead of taking the default action.
    let stop_signal = platform::stop_signal()?;
    if let Some(Err(error)) = status
        .as_ref()
        .map(|status| status.publish(health::State::Ready, Some(&server_origin)))
    {
        #[cfg(unix)]
        drop(bootstrap);
        let receipt = runtime.shutdown().await;
        anyhow::ensure!(receipt.complete(), "Desktop shutdown incomplete");
        return Err(error);
    }
    tracing::info!(origin = %server_origin, "pp_server_ready");
    println!("{server_origin}");
    let shutdown_requested = runtime.shutdown_requested();
    tokio::select! {
        _ = stop_signal => {}
        _ = shutdown_requested => {}
    }
    #[cfg(unix)]
    drop(bootstrap);
    // Readiness fails from here on. A failed write still finishes the shutdown.
    if let Some(Err(error)) = status
        .as_ref()
        .map(|status| status.publish(health::State::Stopping, None))
    {
        eprintln!("{error:#}");
    }
    let receipt = runtime.shutdown().await;
    println!("{}", serde_json::to_string(&receipt)?);
    anyhow::ensure!(receipt.complete(), "Desktop shutdown incomplete");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bootstrap_url_moves_onto_the_server_origin() {
        let url = "http://127.0.0.1:8080/__desktop/bootstrap?token=t";
        assert_eq!(
            bootstrap_url_for(url, "http://127.0.0.1:8080", "http://192.0.2.20:8080").unwrap(),
            "http://192.0.2.20:8080/__desktop/bootstrap?token=t"
        );
        // A port that merely starts with the origin's port is another origin.
        for origin in ["http://127.0.0.1:80", "http://127.0.0.2:8080"] {
            let error = bootstrap_url_for(url, origin, "http://192.0.2.20:80").unwrap_err();
            assert!(!error.to_string().contains("token"), "{error}");
        }
    }
}
