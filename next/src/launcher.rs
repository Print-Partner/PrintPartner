//! Local desktop capabilities are removed before the shared router is built.
use crate::{
    auth::{Access, now, random_key},
    error::*,
    sharing::Desktop,
    storage::hash,
    web::Host,
};
use axum::{Json, extract::State as App, http::HeaderMap};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::Ordering,
};

fn controls<'a>(host: &'a Host, h: &HeaderMap) -> Result<&'a Desktop> {
    host.owner(h)?;
    host.desktop.as_deref().ok_or(Error::Forbidden)
}
fn startup_path() -> Result<PathBuf> {
    let home = |name| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .ok_or_else(|| Error::Conflict("No user configuration folder is available.".into()))
    };
    #[cfg(target_os = "linux")]
    return Ok(home("XDG_CONFIG_HOME")
        .or_else(|_| home("HOME").map(|h| h.join(".config")))?
        .join("autostart/com.poitee.printpartner.next.desktop"));
    #[cfg(target_os = "macos")]
    return Ok(home("HOME")?.join("Library/LaunchAgents/com.poitee.printpartner.next.plist"));
    #[cfg(windows)]
    return Ok(
        home("APPDATA")?.join("Microsoft/Windows/Start Menu/Programs/Startup/PrintPartnerNext.cmd")
    );
}
fn startup_data(exe: &Path, dir: &Path, extra: &[std::path::PathBuf]) -> Result<String> {
    let safe = |path: &Path| {
        path.to_str().filter(|s|!s.contains(['\r','\n','"','`','$','%','!'])).map(str::to_owned).ok_or_else(||Error::Invalid("Move the application and workshop to plain paths before enabling launch at login.".into()))
    };
    let (binary, data) = (safe(exe)?, safe(dir)?);
    let config = extra.iter().map(|p| safe(p)).collect::<Result<Vec<_>>>()?;
    #[cfg(not(target_os = "macos"))]
    let args = config
        .iter()
        .map(|s| format!(" \"{s}\""))
        .collect::<String>();
    #[cfg(target_os = "linux")]
    return Ok(format!(
        "[Desktop Entry]\nType=Application\nName=Print Partner Next\nExec=\"{binary}\" --desktop --login-launch --data \"{data}\"{args}\nTerminal=false\n"
    ));
    #[cfg(windows)]
    return Ok(format!(
        "@rem com.poitee.printpartner.next\r\n@start \"\" \"{binary}\" --desktop --login-launch --data \"{data}\"{args}\r\n"
    ));
    #[cfg(target_os = "macos")]
    {
        let esc = |s: String| {
            s.replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        };
        let args = config
            .into_iter()
            .map(|s| format!("<string>{}</string>", esc(s)))
            .collect::<String>();
        Ok(format!(
            "<plist version=\"1.0\"><dict><key>Label</key><string>com.poitee.printpartner.next</string><key>ProgramArguments</key><array><string>{}</string><string>--desktop</string><string>--login-launch</string><string>--data</string><string>{}</string>{args}</array><key>RunAtLoad</key><true/></dict></plist>",
            esc(binary),
            esc(data)
        ))
    }
}
fn registration(
    path: &Path,
    dir: &Path,
    extra: &[std::path::PathBuf],
    enabled: bool,
) -> Result<()> {
    let content = startup_data(&std::env::current_exe()?, dir, extra)?;
    if path.try_exists()? {
        let same = fs::read_to_string(path)? == content;
        if !enabled && !same {
            return Ok(());
        }
        ensure(
            same,
            "A different installation owns this login entry. Manage it in system settings.",
        )?;
        if !enabled {
            fs::remove_file(path)?
        }
    } else if enabled {
        let parent = path.parent().ok_or(Error::Interrupted)?;
        fs::create_dir_all(parent)?;
        let mut entry = tempfile::NamedTempFile::new_in(parent)?;
        entry.write_all(content.as_bytes())?;
        entry.as_file().sync_all()?;
        entry
            .persist_noclobber(path)
            .map_err(|e| Error::File(e.error))?;
    }
    Ok(())
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    login: bool,
    background: bool,
}
pub async fn info(App(host): App<Host>, h: HeaderMap) -> Result<Json<Value>> {
    let d = controls(&host, &h)?;
    let file = startup_path()?;
    let registered = file.try_exists()?
        && fs::read_to_string(file)?
            == startup_data(&std::env::current_exe()?, &d.root, &d.launch_args)?;
    Ok(Json(
        json!({"login":registered,"background":d.background.load(Ordering::Relaxed),"tray":d.tray.load(Ordering::Relaxed)}),
    ))
}
pub async fn update(
    App(host): App<Host>,
    h: HeaderMap,
    Json(s): Json<Settings>,
) -> Result<Json<Value>> {
    let d = controls(&host, &h)?;
    ensure(
        !s.background || d.tray.load(Ordering::Relaxed),
        "No system tray is connected.",
    )?;
    registration(&startup_path()?, &d.root, &d.launch_args, s.login)?;
    host.store()?.set_private(
        "desktop_background",
        if s.background { "on" } else { "off" },
    )?;
    d.background.store(s.background, Ordering::Relaxed);
    Ok(Json(json!({"saved":true})))
}
impl Desktop {
    pub fn background_preference(&self, host: &Host) -> Result<()> {
        self.background.store(
            host.store()?.private("desktop_background")?.as_deref() == Some("on"),
            Ordering::Relaxed,
        );
        Ok(())
    }
}
fn ticket(host: &Host, h: &HeaderMap) -> Result<String> {
    controls(host, h)?;
    let code = random_key();
    host.store()?.set_private(
        "browser_open",
        &serde_json::to_string(&(hash(code.as_bytes()), now() + 45))?,
    )?;
    Ok(code)
}
pub(crate) fn redeem(host: &Host, code: &str) -> Result<String> {
    if host.desktop.is_none() {
        return Err(Error::Forbidden);
    }
    let store = host.store()?;
    let (digest, until): (String, i64) =
        serde_json::from_str(&store.private("browser_open")?.ok_or(Error::Unauthorized)?)?;
    if until <= now() || digest != hash(code.as_bytes()) {
        return Err(Error::Unauthorized);
    }
    store
        .db
        .execute("DELETE FROM private WHERE key='browser_open'", [])?;
    store.issue("Desktop browser", Access::Owner)
}
pub fn reveal(path: &Path) -> Result<()> {
    #[cfg(target_os = "linux")]
    let mut cmd = {
        let mut c = Command::new("gio");
        c.arg("open");
        c
    };
    #[cfg(target_os = "macos")]
    let mut cmd = Command::new("/usr/bin/open");
    #[cfg(windows)]
    let mut cmd = Command::new("explorer.exe");
    let mut child = cmd.arg(path).spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}
pub async fn open(App(host): App<Host>, h: HeaderMap) -> Result<Json<Value>> {
    let d = controls(&host, &h)?;
    let mut file = tempfile::Builder::new()
        .prefix("browser-")
        .suffix(".html")
        .tempfile_in(&d.root)?;
    let code = ticket(&host, &h)?;
    writeln!(
        file,
        r#"<!doctype html><meta name="referrer" content="no-referrer"><meta http-equiv="refresh" content="0; url={}/#open={}"><title>Print Partner</title>"#,
        host.origin, code
    )?;
    file.as_file().sync_all()?;
    reveal(file.path())?;
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(45)).await;
        drop(file)
    });
    Ok(Json(json!({"opened":true})))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tickets_are_once_only_and_do_not_work_on_a_shared_router() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::Store::open(dir.path()).unwrap();
        let key = db.issue("Desktop", Access::Owner).unwrap();
        let mut host = Host::new(db, "http://127.0.0.1:1".into());
        host.desktop = Some(Desktop::new(None).unwrap().into());
        let mut headers = HeaderMap::new();
        headers.insert("cookie", format!("pp_next={key}").parse().unwrap());
        let t = ticket(&host, &headers).unwrap();
        let mut shared = host.clone();
        shared.desktop = None;
        assert!(redeem(&shared, &t).is_err());
        assert!(redeem(&host, &t).is_ok());
        assert!(redeem(&host, &t).is_err());
        let entry = dir.path().join("login");
        registration(&entry, dir.path(), &[], true).unwrap();
        assert!(fs::read_to_string(&entry).unwrap().contains("--desktop"));
        let other = dir.path().join("other");
        registration(&entry, &other, &[], false).unwrap();
        assert!(registration(&entry, &other, &[], true).is_err());
        assert!(entry.exists());
        registration(&entry, dir.path(), &[], false).unwrap();
        assert!(!entry.exists());
    }
}
