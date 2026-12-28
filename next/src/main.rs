mod connected;
mod window;
use clap::Parser;
use printpartner_next::{
    storage::Store,
    web::{Host, router},
};
use reqwest::Url;
use std::{
    fs,
    io::Write,
    net::SocketAddr,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Parser)]
#[command(
    version,
    about = "Print Partner • local kit planning, production and assembly"
)]
struct Options {
    /// Print package identity and supported workshop schemas, then exit
    #[arg(long)]
    identity: bool,
    /// Independent workshop directory, never the previous application's directory
    #[arg(long, env = "PP_NEXT_DATA")]
    data: Option<PathBuf>,
    #[arg(long, env = "PP_NEXT_LISTEN", default_value = "127.0.0.1:0")]
    listen: SocketAddr,
    /// Allow a non-loopback bind. Set the one browser origin as well.
    #[arg(long)]
    share: bool,
    /// Browser URL at the trusted proxy or Docker's published loopback port
    #[arg(long, env = "PP_NEXT_ORIGIN")]
    public_origin: Option<String>,
    /// Only used to initialize an empty workshop
    #[arg(long, env = "PP_NEXT_PASSWORD_FILE")]
    password_file: Option<PathBuf>,
    /// Restore a full .ppnext archive in an empty workshop, then exit
    #[arg(long)]
    restore: Option<PathBuf>,
    /// Inspect a stopped prior workshop or full .tar.gz without writing
    #[arg(long,conflicts_with_all=["restore","connect","desktop"])]
    import_legacy: Option<PathBuf>,
    /// Commit this exact inspection digest into a new --data directory
    #[arg(long,requires_all=["import_legacy","data"])]
    confirm_import: Option<String>,
    /// Optional absolute desktop slicer executable for opening a reviewed 3MF
    #[arg(long, requires = "desktop", conflicts_with = "share")]
    slicer: Option<PathBuf>,
    /// Enable isolated STEP mesh previews with this Open CASCADE prefix (Linux)
    #[arg(long, env = "PP_NEXT_CAD")]
    cad: Option<PathBuf>,
    /// Watch source-id=/absolute/folder for changes. Publication requires owner review.
    #[arg(long,conflicts_with_all=["connect","import_legacy","restore"])]
    watch: Vec<String>,
    /// Launch a dedicated Chromium window alongside the local host
    #[arg(long)]
    desktop: bool,
    /// Start in the tray if available and background monitoring was enabled
    #[arg(long, requires="desktop",conflicts_with_all=["connect","choose"])]
    login_launch: bool,
    #[arg(long,requires="desktop",conflicts_with_all=["share","public_origin","password_file","restore","slicer","cad"])]
    connect: Option<String>,
    /// Open the address chooser for a connected desktop
    #[arg(long,requires="desktop",conflicts_with_all=["local","connect"])]
    choose: bool,
    /// Use a local workshop instead of the saved connected desktop
    #[arg(long, requires = "desktop", conflicts_with = "connect")]
    local: bool,
    /// PEM certificate chain and key for optional desktop LAN sharing
    #[arg(long,requires_all=["desktop","lan_key"],conflicts_with="connect")]
    lan_cert: Option<PathBuf>,
    #[arg(long, requires = "lan_cert")]
    lan_key: Option<PathBuf>,
    /// Browser executable for the dedicated window
    #[arg(long, env = "PP_NEXT_BROWSER", requires = "desktop")]
    browser: Option<PathBuf>,
}
type Done<T> = Result<T, Box<dyn std::error::Error>>;
fn page(dir: &Path, origin: &str, token: Option<&str>) -> Done<PathBuf> {
    let target = dir.join("Open.html");
    let tmp = dir.join(format!("{}.tmp", uuid::Uuid::new_v4()));
    let mut opts = fs::OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&tmp)?;
    let url = origin.to_owned() + "/" + &token.map(|k| format!("#setup={k}")).unwrap_or_default();
    writeln!(
        file,
        r#"<!doctype html><meta charset="utf-8"><meta name="referrer" content="no-referrer"><title>Open Print Partner</title><meta http-equiv="refresh" content="0; url={url}"><a href="{url}">Open Print Partner</a>"#
    )?;
    file.sync_all()?;
    fs::rename(tmp, &target)?;
    Ok(target)
}
fn browser(dir: &Path, url: &Url, path: Option<PathBuf>) -> Done<std::process::Child> {
    let paths = path.map(|p| vec![p]).unwrap_or_else(|| {
        #[cfg(windows)]
        {
            let mut paths = vec![];
            for env in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
                if let Some(dir) = std::env::var_os(env) {
                    let root = PathBuf::from(dir);
                    paths.push(root.join("Microsoft/Edge/Application/msedge.exe"));
                    paths.push(root.join("Google/Chrome/Application/chrome.exe"));
                }
            }
            paths
        }
        #[cfg(not(windows))]
        vec![
            "google-chrome".into(),
            "chromium".into(),
            "chromium-browser".into(),
            "/Applications/Chromium.app/Contents/MacOS/Chromium".into(),
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge".into(),
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".into(),
        ]
    });
    for program in paths {
        let result = Command::new(program)
            .arg(format!("--user-data-dir={}", dir.join("window").display()))
            .args([
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-background-mode",
            ])
            .arg(format!("--app={url}"))
            .spawn();
        match result {
            Ok(child) => return Ok(child),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Err("Set --browser to your Chromium executable or run without --desktop.".into())
}
async fn run(opts: Options) -> Done<()> {
    if opts.identity {
        println!("{}", printpartner_next::release::identity());
        return Ok(());
    }
    let transfer = if let Some(ref source) = opts.import_legacy {
        let transfer = printpartner_next::legacy::Transfer::inspect_file(source)?;
        let Some(ref digest) = opts.confirm_import else {
            println!("{}", serde_json::to_string_pretty(&transfer.report)?);
            return Ok(());
        };
        if *digest != transfer.report.digest {
            return Err("The copy changed. Inspect it again.".into());
        }
        let target =
            std::path::absolute(opts.data.as_ref().ok_or("Choose a new --data directory.")?)?;
        if target.try_exists()? && target.read_dir()?.next().is_some() {
            return Err("Import needs a new or empty --data directory.".into());
        }
        let parent = target
            .ancestors()
            .find(|p| p.exists())
            .ok_or("Missing import destination.")?;
        if target
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
            || parent.canonicalize()?.starts_with(source.canonicalize()?)
        {
            return Err("Choose a directory outside the supplied copy.".into());
        }
        Some(transfer)
    } else {
        None
    };
    let base = match opts.data {
        Some(dir) => dir,
        None => PathBuf::from(
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .ok_or("Set --data to a private directory.")?,
        )
        .join(".printpartner-next"),
    };
    let mut d = fs::DirBuilder::new();
    d.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        d.mode(0o700);
    }
    d.create(&base)?;
    let dir = base.canonicalize()?;
    let _desktop_lock = if opts.desktop {
        let Some(lock) = window::acquire(&dir)? else {
            println!("Print Partner is already open in this profile.");
            return Ok(());
        };
        Some(lock)
    } else {
        None
    };
    if opts.desktop
        && connected::launch(
            &dir,
            opts.connect.as_deref(),
            opts.local,
            opts.choose,
            opts.browser.clone(),
        )
        .await?
    {
        return Ok(());
    }
    if let Some(transfer) = transfer {
        let stage = tempfile::tempdir_in(&dir)?;
        let mut db = Store::open(stage.path())?;
        let report =
            transfer.commit(&mut db, opts.confirm_import.as_deref().unwrap_or_default())?;
        drop(db);
        let database = stage.path().join("next.sqlite3");
        if stage.path().join("next.sqlite3-wal").try_exists()? {
            return Err("Unable to checkpoint the imported workshop.".into());
        }
        fs::hard_link(database, dir.join("next.sqlite3"))?;
        #[cfg(unix)]
        fs::File::open(&dir)?.sync_all()?;
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    let mut db = Store::open(&dir)?;
    if opts.desktop {
        db.desktop_secrets()?;
    }
    if let Some(file) = opts.restore {
        if fs::metadata(&file)?.len() > 1024 * 1024 * 1024 {
            return Err("Choose a backup up to 1 GiB.".into());
        }
        let data = fs::read(file)?;
        let report = db.preflight(&data)?;
        db.restore(&data, &report.digest)?;
        println!(
            "Restored {} build{} and {} file{}. Start Print Partner to sign in.",
            report.builds,
            if report.builds == 1 { "" } else { "s" },
            report.files,
            if report.files == 1 { "" } else { "s" }
        );
        return Ok(());
    }
    if !opts.listen.ip().is_loopback() && !(opts.share && opts.public_origin.is_some()) {
        return Err("A network bind requires --share and --public-origin.".into());
    }
    let remember = opts.desktop && opts.listen.port() == 0 && opts.listen.ip().is_loopback();
    let prior = if remember { db.window_port()? } else { None };
    let tcp = if let Some(port) = prior {
        match tokio::net::TcpListener::bind((opts.listen.ip(), port)).await {
            Ok(tcp) => tcp,
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                tokio::net::TcpListener::bind(opts.listen).await?
            }
            Err(e) => return Err(e.into()),
        }
    } else {
        tokio::net::TcpListener::bind(opts.listen).await?
    };
    if remember {
        db.remember_window_port(tcp.local_addr()?.port())?;
    }
    let public = opts
        .public_origin
        .unwrap_or(format!("http://{}", tcp.local_addr()?));
    let url = Url::parse(&public)?;
    let origin = url.origin().ascii_serialization();
    let local = url.host_str().is_some_and(|s| {
        s.parse::<std::net::Ipv4Addr>()
            .is_ok_and(|a| a.is_loopback())
    }) || matches!(url.host_str(), Some("localhost" | "[::1]"));
    if origin != public.trim_end_matches('/')
        || !matches!(url.scheme(), "http" | "https")
        || (!local && (!opts.share || url.scheme() != "https"))
    {
        return Err("Choose a single loopback origin or use --share with an HTTPS origin.".into());
    }
    let pwd = opts.password_file.map(fs::read_to_string).transpose()?;
    let setup = db.start_login(pwd.as_deref().map(str::trim_end))?;
    let link = page(&dir, &origin, setup.as_deref())?;
    let mut host = Host::new(db, origin.clone());
    if let Some(prefix) = &opts.cad {
        let root = prefix.canonicalize()?;
        if !root.join("bin/DRAWEXE").is_file()
            || !Path::new("/usr/bin/bwrap").is_file()
            || !Path::new("/usr/bin/prlimit").is_file()
        {
            return Err(
                "STEP previews require a trusted Open CASCADE prefix, Bubblewrap and prlimit."
                    .into(),
            );
        }
        host.cad = Some(root)
    }
    if let Some(path) = &opts.slicer {
        host.native = Some(std::sync::Arc::new(
            printpartner_next::slicing::Native::open(path, &dir)?,
        ));
    }
    if opts.desktop {
        if !local || opts.share || !opts.listen.ip().is_loopback() {
            return Err("Use the desktop Sharing controls for a LAN listener.".into());
        }
        let tls = opts.lan_cert.as_deref().zip(opts.lan_key.as_deref());
        let mut settings = printpartner_next::sharing::Desktop::new(tls)?;
        settings.root = dir.clone();
        for (flag, value) in [
            ("--cad", &opts.cad),
            ("--slicer", &opts.slicer),
            ("--browser", &opts.browser),
            ("--lan-cert", &opts.lan_cert),
            ("--lan-key", &opts.lan_key),
        ] {
            if let Some(path) = value {
                settings.launch_args.push(flag.into());
                settings.launch_args.push(path.clone());
            }
        }
        for value in &opts.watch {
            settings.launch_args.push("--watch".into());
            settings.launch_args.push(value.into());
        }
        settings.background_preference(&host)?;
        let desktop = std::sync::Arc::new(settings);
        host.desktop = Some(desktop.clone());
        if let Err(e) = desktop.resume(&host).await {
            eprintln!("Network sharing is off. {e}")
        }
    }
    let source_state = host.store()?.read();
    host.folders = printpartner_next::folders::Folders::open(&opts.watch, &dir, &source_state)?;
    drop(source_state);
    tokio::spawn(printpartner_next::folders::Folders::monitor(host.clone()));
    tokio::spawn(printpartner_next::sources::worker(host.clone()));
    tokio::spawn(printpartner_next::sources::monitor(host.clone()));
    tokio::spawn(printpartner_next::services::worker(host.clone()));
    tokio::spawn(printpartner_next::devices::poll(host.clone()));
    let window = if let Some(desktop) = host.desktop.clone() {
        let url = Url::from_file_path(&link).map_err(|_| "Choose an absolute path.")?;
        let hidden = opts.login_launch
            && setup.is_none()
            && desktop
                .background
                .load(std::sync::atomic::Ordering::Relaxed);
        let child = if hidden {
            None
        } else {
            Some(browser(&dir, &url, opts.browser.clone())?)
        };
        Some(tokio::spawn(window::manage(
            desktop,
            url,
            opts.browser,
            child,
        )))
    } else {
        None
    };
    println!("Print Partner {origin}");
    if setup.is_some() {
        println!("First run. Open {} to set a password.", link.display())
    }
    let controls = host.desktop.clone();
    let (closed, done) = tokio::sync::oneshot::channel();
    let service = axum::serve(tcp, router(host)).with_graceful_shutdown(async move {
        if let Some(task) = window {
            if task.await.is_err() {
                eprintln!("The desktop window closed unexpectedly.")
            }
        } else {
            let _ = tokio::signal::ctrl_c().await;
        }
        if let Some(desktop) = controls {
            desktop.shutdown().await
        }
        let _ = closed.send(());
    });
    // Event streams in other browsers can remain open indefinitely.
    let serving = std::future::IntoFuture::into_future(service);
    tokio::pin!(serving);
    tokio::select! {
        result=&mut serving=>result?,
        _=done=>if let Ok(result)=tokio::time::timeout(std::time::Duration::from_secs(2),serving).await{result?;}
    }
    Ok(())
}
#[tokio::main]
async fn main() {
    let opts = Options::parse();
    #[cfg(target_os = "macos")]
    let opts = if std::env::args_os().len() == 1
        && std::env::current_exe()
            .ok()
            .and_then(|p| p.file_name().map(|s| s == "Print Partner"))
            .unwrap_or(false)
    {
        Options {
            desktop: true,
            ..opts
        }
    } else {
        opts
    };
    if let Err(e) = run(opts).await {
        eprintln!("Print Partner could not start. {e}");
        std::process::exit(
            if matches!(
                e.downcast_ref::<printpartner_next::error::Error>(),
                Some(printpartner_next::error::Error::Schema)
            ) {
                78
            } else {
                1
            },
        );
    }
}
