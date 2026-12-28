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
    initial: std::process::Child,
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
    let mut child = Some(initial);
    let mut hidden = false;
    let mut clock = tokio::time::interval(Duration::from_millis(400));
    let signal = root.join("activate-window");
    loop {
        let action = tokio::select! {
            _=tokio::signal::ctrl_c()=>"quit",
            Some(event)=events.recv()=>event,
            _=clock.tick()=>{
                if let Some(process)=child.as_mut(){
                    match process.try_wait(){
                        Ok(None)=>{},
                        Ok(Some(exit))=>{
                            if !exit.success(){eprintln!("Desktop window stopped unexpectedly.")}
                            child=None;
                            if !controller.tray.load(Ordering::Relaxed)||(!hidden&&!controller.background.load(Ordering::Relaxed)){break}
                        }
                        Err(e)=>{eprintln!("Window unavailable. {e}");break}
                    }
                }
                if signal.is_file()&&fs::remove_file(&signal).is_ok(){"show"}else{continue}
            }
        };
        if action == "quit" {
            controller.window.send_replace("quit".into());
            break;
        }
        if action == "data" {
            if reveal(root).is_err() {
                eprintln!("Could not open the data folder.")
            }
            continue;
        }
        hidden = action == "hide";
        if child.is_none() {
            if hidden {
                continue;
            }
            match browser(root, &url, program.clone()) {
                Ok(p) => child = Some(p),
                Err(e) => {
                    eprintln!("Cannot reopen the window. {e}");
                    continue;
                }
            }
            for _ in 0..50 {
                if controller.window.receiver_count() > 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(80)).await
            }
        }
        controller.window.send_replace(action.to_string());
    }
    drop(tx);
}
