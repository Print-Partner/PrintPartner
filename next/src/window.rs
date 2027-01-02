use super::{Done, browser};
use printpartner_next::{launcher::reveal, sharing::Desktop};
use reqwest::Url;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tokio::sync::mpsc;

pub fn acquire(dir: &Path) -> Done<Option<fs::File>> {
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .read(true)
        .open(dir.join("desktop.lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(fs::TryLockError::WouldBlock) => {
            signal_file(dir)?;
            Ok(None)
        }
        Err(e) => Err(e.into()),
    }
}
fn signal_file(dir: &Path) -> Done<()> {
    let f = tempfile::NamedTempFile::new_in(dir)?;
    f.persist(dir.join("activate-window"))?;
    Ok(())
}
#[cfg(target_os = "linux")]
struct Tray {
    tx: mpsc::UnboundedSender<&'static str>,
}
#[cfg(target_os = "linux")]
impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "com.poitee.printpartner.next".into()
    }
    fn title(&self) -> String {
        "Print Partner Next".into()
    }
    fn icon_name(&self) -> String {
        "printer".into()
    }
    fn activate(&mut self, _: i32, _: i32) {
        let _ = self.tx.send("show");
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::StandardItem;
        [
            ("Show Print Partner", "show"),
            ("Hide to tray", "hide"),
            ("Open in browser", "browser"),
            ("Share on network…", "sharing"),
            ("Launch options…", "startup"),
            ("Open data folder", "data"),
            ("Quit Print Partner", "quit"),
        ]
        .into_iter()
        .map(|(label, action)| {
            StandardItem {
                label: label.to_string(),
                activate: Box::new(move |t: &mut Self| {
                    let _ = t.tx.send(action);
                }),
                ..Default::default()
            }
            .into()
        })
        .collect()
    }
}

pub async fn manage(
    controller: Arc<Desktop>,
    url: Url,
    program: Option<PathBuf>,
    initial: Option<std::process::Child>,
) {
    let root = &controller.root;
    let (tx, mut events) = mpsc::unbounded_channel::<&'static str>();
    #[cfg(target_os = "linux")]
    let _tray = {
        use ksni::TrayMethods;
        let tray = Tray { tx: tx.clone() }.spawn().await;
        controller.tray.store(tray.is_ok(), Ordering::Relaxed);
        tray.ok()
    };
    let mut child = initial;
    if child.is_none() && !controller.tray.load(Ordering::Relaxed) {
        match browser(root, &url, program.clone()) {
            Ok(p) => child = Some(p),
            Err(e) => {
                eprintln!("Cannot open the desktop window. {e}");
                return;
            }
        }
    }
    let mut clock = tokio::time::interval(Duration::from_millis(400));
    let signal = root.join("activate-window");
    let mut pending_panel = None;
    loop {
        let action = tokio::select! {
            _=tokio::signal::ctrl_c()=>"stop",
            Some(event)=events.recv()=>event,
            _=clock.tick()=>{
                if let Some(process)=child.as_mut(){
                    match process.try_wait(){
                        Ok(None)=>{},
                        Ok(Some(exit))=>{
                            if !exit.success(){eprintln!("Desktop window stopped unexpectedly.")}
                            child=None;
                            pending_panel=None;
                            if !controller.tray.load(Ordering::Relaxed)||!controller.background.load(Ordering::Relaxed){break}
                        }
                        Err(e)=>{eprintln!("Window unavailable. {e}");break}
                    }
                }
                if signal.is_file() && fs::remove_file(&signal).is_ok() {
                    "show"
                } else if let Some(panel) = pending_panel && controller.window.receiver_count() > 0 {
                    panel
                } else {
                    continue
                }
            }
        };
        pending_panel = None;
        if matches!(action, "quit" | "stop" | "hide") {
            if child.is_some() && action != "stop" && controller.window.receiver_count() > 0 {
                let mut answer = controller.window.subscribe();
                controller
                    .window
                    .send_replace(format!("close-{}", uuid::Uuid::new_v4()));
                let allowed = tokio::time::timeout(Duration::from_secs(3), async {
                    answer
                        .wait_for(|s| matches!(s.as_str(), "approved" | "blocked"))
                        .await
                        .is_ok_and(|v| v.as_str() == "approved")
                })
                .await
                .unwrap_or(false);
                if !allowed {
                    controller.window.send_replace("expired".into());
                    continue;
                }
            }
            if let Some(mut process) = child.take() {
                // Chromium does not let scripts close a navigated app window.
                // Close only this instance after the editor has acknowledged.
                #[cfg(target_os = "linux")]
                if process.try_wait().is_ok_and(|v| v.is_none())
                    && let Some(pid) = rustix::process::Pid::from_raw(process.id() as i32)
                    && rustix::process::kill_process(pid, rustix::process::Signal::TERM).is_ok()
                {
                    for _ in 0..30 {
                        if process.try_wait().ok().flatten().is_some() {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(70)).await;
                    }
                }
                if process.try_wait().ok().flatten().is_none()
                    && let Err(e) = process.kill()
                {
                    eprintln!("Could not close desktop window. {e}");
                }
                if let Err(e) = process.wait() {
                    eprintln!("Could not reap desktop window. {e}");
                }
            }
            if action == "hide" {
                continue;
            }
            break;
        }
        if action == "data" {
            if reveal(root).is_err() {
                eprintln!("Could not open the data folder.")
            }
            continue;
        }
        if child.is_none() {
            match browser(root, &url, program.clone()) {
                Ok(p) => child = Some(p),
                Err(e) => {
                    eprintln!("Cannot reopen the window. {e}");
                    continue;
                }
            }
            if action == "browser" {
                for _ in 0..50 {
                    if controller.window.receiver_count() > 0 {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(80)).await
                }
            }
        }
        // Only an owner can subscribe. Keep a settings page through sign-in,
        // never a one-use browser link or a close request.
        if controller.window.send(action.to_string()).is_err()
            && matches!(action, "startup" | "sharing")
        {
            pending_panel = Some(action);
        }
    }
    drop(tx);
}
