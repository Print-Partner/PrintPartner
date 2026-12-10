//! Opt-in OS notifications when a bed is ready to clear (GRE-2207).
//!
//! Off until the owner turns them on. Each event id raises at most one
//! notification. The text is fixed words plus a scrubbed printer name, so no
//! file, plate or part name can reach the OS notification service. When that
//! service refuses or is missing, notifications stop for this session and the
//! page keeps showing the bed in Today; nothing asks again.
use crate::desktop_bridge::DesktopBridge;
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Mutex,
};

/// The saved choice, beside the Connected address in the config folder.
pub const FILE: &str = "bed-clear-notifications.json";
pub const TITLE: &str = "Bed ready to clear";
/// The name used when the printer's own name cannot be shown safely.
pub const GENERIC_PRINTER: &str = "A printer";
const MAX_PRINTER: usize = 40;
const MAX_EVENT: usize = 128;
/// Event ids remembered for deduplication; the oldest is forgotten first.
const REMEMBERED: usize = 512;
/// Extensions of files a library holds or a printer is sent. A printer name
/// that ends with one, or holds a path separator, is replaced.
const FILE_EXTENSIONS: [&str; 12] = [
    ".stl", ".3mf", ".gcode", ".bgcode", ".gco", ".obj", ".step", ".stp", ".zip", ".amf", ".ply",
    ".scad",
];

/// What the page reports: an opaque event id (the print result id) and the
/// printer's name. Any other field is refused, so a file name has no way in.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BedClearEvent {
    pub event: String,
    pub printer: String,
}

/// The printer name as a notification may show it: one trimmed line of at
/// most 40 characters, or [`GENERIC_PRINTER`] when it is empty or looks like a
/// file name or path.
pub fn scrub_printer(name: &str) -> String {
    let line: String = name
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower = line.to_lowercase();
    let looks_like_file = line.contains(['/', '\\'])
        || FILE_EXTENSIONS
            .iter()
            .any(|extension| lower.contains(extension));
    if line.is_empty() || looks_like_file || line.chars().count() > MAX_PRINTER {
        GENERIC_PRINTER.to_owned()
    } else {
        line
    }
}

/// The notification's title and body. The only caller text is the scrubbed
/// printer name.
pub fn notice_text(printer: &str) -> (&'static str, String) {
    (
        TITLE,
        format!(
            "{} finished. Clear the bed, then confirm it in Today.",
            scrub_printer(printer)
        ),
    )
}

/// What the OS notification service did with one notification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    Shown,
    /// The owner or the OS refused notifications for this app.
    Denied,
    /// No notification service answered on this computer.
    Unavailable,
}

/// The page's answer for one event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Shown,
    Off,
    Duplicate,
    Unavailable,
    /// The event id was empty or too long.
    Refused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Status {
    pub enabled: bool,
    /// False once the notification service refused or was missing this session.
    pub available: bool,
}

pub type Pending = Pin<Box<dyn Future<Output = Delivery> + Send>>;
pub type Notifier = Box<dyn Fn(&'static str, String) -> Pending + Send + Sync>;

struct State {
    enabled: bool,
    available: bool,
    /// Event ids already raised, oldest first.
    seen: VecDeque<String>,
}

pub struct BedClearNotifications {
    file: PathBuf,
    notify: Notifier,
    state: Mutex<State>,
}

#[derive(Deserialize, Serialize)]
struct Stored {
    enabled: bool,
}

impl BedClearNotifications {
    /// Reads the saved choice. A missing or unreadable file means off.
    pub fn new(config_dir: &Path, notify: Notifier) -> Self {
        let file = config_dir.join(FILE);
        let enabled = std::fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Stored>(&bytes).ok())
            .is_some_and(|stored| stored.enabled);
        Self {
            file,
            notify,
            state: Mutex::new(State {
                enabled,
                available: true,
                seen: VecDeque::new(),
            }),
        }
    }

    pub fn status(&self) -> Status {
        let (enabled, available) = self
            .state
            .lock()
            .map_or((false, false), |state| (state.enabled, state.available));
        Status { enabled, available }
    }

    /// Saves the owner's choice, then applies it. Turning it on again gives
    /// the notification service one more try; nothing else retries it.
    pub fn set_enabled(&self, enabled: bool) -> anyhow::Result<Status> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("Notification state unavailable"))?;
        save(&self.file, enabled)?;
        state.enabled = enabled;
        if enabled {
            state.available = true;
        }
        drop(state);
        Ok(self.status())
    }

    /// Raises one notification for a new event, when the owner opted in and
    /// the service still answers.
    pub async fn raise(&self, event: &BedClearEvent) -> Outcome {
        if event.event.is_empty() || event.event.len() > MAX_EVENT {
            return Outcome::Refused;
        }
        {
            let Ok(mut state) = self.state.lock() else {
                return Outcome::Unavailable;
            };
            if !state.enabled {
                return Outcome::Off;
            }
            if !state.available {
                return Outcome::Unavailable;
            }
            if state.seen.contains(&event.event) {
                return Outcome::Duplicate;
            }
            if state.seen.len() == REMEMBERED {
                state.seen.pop_front();
            }
            state.seen.push_back(event.event.clone());
        }
        let (title, body) = notice_text(&event.printer);
        let delivery = (self.notify)(title, body).await;
        if delivery == Delivery::Shown {
            return Outcome::Shown;
        }
        tracing::warn!(?delivery, "bed_clear_notifications_unavailable");
        if let Ok(mut state) = self.state.lock() {
            state.available = false;
        }
        Outcome::Unavailable
    }
}

fn save(file: &Path, enabled: bool) -> anyhow::Result<()> {
    use anyhow::Context;
    let directory = file.parent().context("Configuration folder missing")?;
    std::fs::create_dir_all(directory).context("Create configuration folder")?;
    let temp = directory.join(format!(".{FILE}.{}.tmp", std::process::id()));
    let written = std::fs::write(&temp, serde_json::to_vec(&Stored { enabled })?)
        .and_then(|()| std::fs::rename(&temp, file));
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written.context("Save notification choice")
}

/// The notification program and its arguments before the title and body,
/// which always go as argv, never into script source. Windows has none that
/// works without an installed app identity, so it stays in-app only.
#[rustfmt::skip]
const PROGRAM: Option<(&str, &[&str])> = if cfg!(target_os = "linux") {
    Some(("notify-send", &["--app-name=Print Partner", "--"]))
} else if cfg!(target_os = "macos") {
    Some(("/usr/bin/osascript", &["-e", "on run argv", "-e",
        "display notification (item 2 of argv) with title (item 1 of argv)", "-e", "end run"]))
} else {
    None
};

/// Runs the platform's notification program; none means unavailable.
pub fn system_notifier() -> Notifier {
    Box::new(|title, body| {
        Box::pin(async move {
            let Some((program, args)) = PROGRAM else {
                return Delivery::Unavailable;
            };
            let mut command = tokio::process::Command::new(program);
            command.args(args).args([title, body.as_str()]);
            deliver(command, std::time::Duration::from_secs(5)).await
        })
    })
}

async fn deliver(mut command: tokio::process::Command, timeout: std::time::Duration) -> Delivery {
    use std::process::Stdio;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = match pp_core::spawn_child(command.kill_on_drop(true)) {
        Ok(child) => child,
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            return Delivery::Denied;
        }
        Err(_) => return Delivery::Unavailable,
    };
    match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(status)) if status.success() => Delivery::Shown,
        Ok(_) => Delivery::Unavailable,
        Err(_) => {
            let _ = child.kill().await;
            Delivery::Unavailable
        }
    }
}

#[tauri::command]
pub async fn notify_bed_clear(
    webview: tauri::Webview,
    bridge: tauri::State<'_, DesktopBridge>,
    notifications: tauri::State<'_, BedClearNotifications>,
    event: BedClearEvent,
) -> Result<Outcome, String> {
    bridge.authorize_webview(&webview)?;
    Ok(notifications.raise(&event).await)
}

/// Reads the owner's choice, or with `enabled` saves a new one.
#[tauri::command]
pub async fn bed_clear_notifications(
    webview: tauri::Webview,
    bridge: tauri::State<'_, DesktopBridge>,
    notifications: tauri::State<'_, BedClearNotifications>,
    enabled: Option<bool>,
) -> Result<Status, String> {
    bridge.authorize_webview(&webview)?;
    let Some(enabled) = enabled else {
        return Ok(notifications.status());
    };
    notifications.set_enabled(enabled).map_err(|error| {
        tracing::error!("bed_clear_choice_not_saved: {error:#}");
        "The choice could not be saved".to_owned()
    })
}

#[cfg(test)]
#[path = "bed_clear/tests.rs"]
mod tests;
