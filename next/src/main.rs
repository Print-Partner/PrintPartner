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
    #[arg(long)]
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
    #[arg(long,requires="desktop",conflicts_with_all=["share","public_origin","password_file","restore","slicer","cad"])]
    connect: Option<String>,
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
        vec![
            "google-chrome".into(),
            "chromium".into(),
            "chromium-browser".into(),
            "msedge.exe".into(),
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
    if let Some(remote) = opts.connect {
        let url = Url::parse(&remote)?;
        let loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
        if !(url.scheme() == "https" || url.scheme() == "http" && loopback)
            || remote.trim_end_matches('/') != url.origin().ascii_serialization()
        {
            return Err("Choose one HTTPS origin or a loopback HTTP origin.".into());
        }
        let profile = dir.join("connected").join(printpartner_next::storage::hash(
            url.origin().ascii_serialization().as_bytes(),
        ));
        fs::create_dir_all(&profile)?;
        let mut window = browser(&profile, &url, opts.browser)?;
        if !window.wait()?.success() {
            return Err("The connected window stopped unexpectedly.".into());
        }
        return Ok(());
    }
    let mut db = Store::open(&dir)?;
    if let Some(transfer) = transfer {
        let report =
            transfer.commit(&mut db, opts.confirm_import.as_deref().unwrap_or_default())?;
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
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
            "Restored {} builds and {} files. Start Print Partner to sign in.",
            report.builds, report.files
        );
        return Ok(());
    }
    if !opts.listen.ip().is_loopback() && !(opts.share && opts.public_origin.is_some()) {
        return Err("A network bind requires --share and --public-origin.".into());
    }
    let tcp = tokio::net::TcpListener::bind(opts.listen).await?;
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
    if let Some(prefix) = opts.cad {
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
    if let Some(path) = opts.slicer {
        host.native = Some(std::sync::Arc::new(
            printpartner_next::slicing::Native::open(&path, &dir)?,
        ));
    }
    let source_state = host.store()?.read();
    host.folders = printpartner_next::folders::Folders::open(&opts.watch, &dir, &source_state)?;
    drop(source_state);
    tokio::spawn(printpartner_next::folders::Folders::monitor(host.clone()));
    tokio::spawn(printpartner_next::sources::worker(host.clone()));
    tokio::spawn(printpartner_next::sources::monitor(host.clone()));
    tokio::spawn(printpartner_next::services::worker(host.clone()));
    tokio::spawn(printpartner_next::devices::poll(host.clone()));
    let window = if opts.desktop {
        let url = Url::from_file_path(&link).map_err(|_| "Choose an absolute path.")?;
        let mut child = browser(&dir, &url, opts.browser)?;
        Some(tokio::task::spawn_blocking(move || child.wait()))
    } else {
        None
    };
    println!("Print Partner {origin}");
    if setup.is_some() {
        println!("First run. Open {} to set a password.", link.display())
    }
    axum::serve(tcp, router(host))
        .with_graceful_shutdown(async move {
            if let Some(task) = window {
                if !matches!(task.await,Ok(Ok(status)) if status.success()) {
                    eprintln!("The desktop window closed unexpectedly.")
                }
            } else {
                let _ = tokio::signal::ctrl_c().await;
            }
        })
        .await?;
    Ok(())
}
#[tokio::main]
async fn main() {
    if let Err(e) = run(Options::parse()).await {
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
