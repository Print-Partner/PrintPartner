//! The native Commands menu (GRE-2207): the command palette of the screen the
//! page shows, sent by the page on each change, rebuilt here, and handed back
//! to the page when an item is chosen.
use crate::desktop_bridge::DesktopBridge;
use serde::Deserialize;
use std::sync::Mutex;
use tauri::Manager;

/// Menu item ids carry this prefix so they never meet a tray id.
pub const PREFIX: &str = "palette:";
/// The id of the disabled line that names the current screen.
pub const SCREEN_LINE: &str = "palette-screen";
const MAX_COMMANDS: usize = 64;
const MAX_TEXT: usize = 80;

/// What the page sends: its screen and that screen's palette commands, in
/// palette order. Unknown fields are refused.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MenuSync {
    pub screen: String,
    pub commands: Vec<MenuCommand>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MenuCommand {
    pub id: String,
    pub label: String,
    /// The palette's "Go to" for the screen already shown.
    #[serde(default)]
    pub current: bool,
}

/// One native menu line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub label: String,
    pub enabled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    TooMany,
    BadId,
    BadText,
    DuplicateId,
}

fn plain_text(text: &str) -> bool {
    !text.trim().is_empty()
        && text.chars().count() <= MAX_TEXT
        && !text.chars().any(char::is_control)
}

impl MenuSync {
    /// Checks the page's list: ids are short lowercase words, labels plain
    /// one-line text, and nothing repeats.
    pub fn admit(self) -> Result<Self, Refused> {
        if self.commands.len() > MAX_COMMANDS {
            return Err(Refused::TooMany);
        }
        if !plain_text(&self.screen) {
            return Err(Refused::BadText);
        }
        let mut ids = std::collections::HashSet::new();
        for command in &self.commands {
            if command.id.is_empty()
                || command.id.len() > MAX_TEXT
                || !command
                    .id
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            {
                return Err(Refused::BadId);
            }
            if !plain_text(&command.label) {
                return Err(Refused::BadText);
            }
            if !ids.insert(command.id.as_str()) {
                return Err(Refused::DuplicateId);
            }
        }
        Ok(self)
    }

    /// The Commands submenu: the screen line, then one item per command. The
    /// current screen's own Go to item is shown but cannot be chosen.
    pub fn entries(&self) -> Vec<Entry> {
        std::iter::once(Entry {
            id: SCREEN_LINE.to_owned(),
            label: format!("Screen: {}", self.screen.trim()),
            enabled: false,
        })
        .chain(self.commands.iter().map(|command| Entry {
            id: format!("{PREFIX}{}", command.id),
            label: command.label.trim().to_owned(),
            enabled: !command.current,
        }))
        .collect()
    }

    /// The palette id behind a chosen menu id, if this menu offers it now.
    pub fn chosen(&self, menu_id: &str) -> Option<&str> {
        let id = menu_id.strip_prefix(PREFIX)?;
        self.commands
            .iter()
            .find(|command| command.id == id && !command.current)
            .map(|command| command.id.as_str())
    }
}

/// The menu last shown. The page owns the list; this only remembers it so a
/// chosen id is checked against what is on screen.
#[derive(Default)]
pub struct CommandMenu(Mutex<Option<MenuSync>>);

impl CommandMenu {
    /// Stores the list and returns whether it differs from the shown one.
    pub fn replace(&self, menu: MenuSync) -> bool {
        let Ok(mut shown) = self.0.lock() else {
            return false;
        };
        shown.replace(menu.clone()).as_ref() != Some(&menu)
    }

    pub fn chosen(&self, menu_id: &str) -> Option<String> {
        self.0
            .lock()
            .ok()?
            .as_ref()?
            .chosen(menu_id)
            .map(str::to_owned)
    }
}

fn build_menu(
    app: &tauri::AppHandle,
    entries: &[Entry],
) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    use tauri::menu::{Menu, MenuItem, PredefinedMenuItem, Submenu};
    let commands = Submenu::with_id(app, "palette-menu", "Commands", true)?;
    for (at, entry) in entries.iter().enumerate() {
        let item = MenuItem::with_id(app, &entry.id, &entry.label, entry.enabled, None::<&str>)?;
        commands.append(&item)?;
        if at == 0 {
            commands.append(&PredefinedMenuItem::separator(app)?)?;
        }
    }
    // macOS keeps its standard app and Edit menus, so copy and paste still work.
    let menu = if cfg!(target_os = "macos") {
        Menu::default(app)?
    } else {
        Menu::new(app)?
    };
    menu.append(&commands)?;
    Ok(menu)
}

#[tauri::command]
pub async fn sync_native_menu(
    webview: tauri::Webview,
    bridge: tauri::State<'_, DesktopBridge>,
    shown: tauri::State<'_, CommandMenu>,
    menu: MenuSync,
) -> Result<(), String> {
    bridge.authorize_webview(&webview)?;
    let menu = menu
        .admit()
        .map_err(|_| "The command list was not accepted".to_owned())?;
    let entries = menu.entries();
    if !shown.replace(menu) {
        return Ok(());
    }
    let app = webview.app_handle().clone();
    let window = webview.window();
    webview
        .run_on_main_thread(move || match build_menu(&app, &entries) {
            Ok(menu) => {
                let _ = window.set_menu(menu);
            }
            Err(error) => tracing::warn!("native_menu_failed: {error}"),
        })
        .map_err(|_| "The menu could not be updated".to_owned())
}

/// Hands a chosen Commands item to the page, if it is one the page offered.
pub fn dispatch(app: &tauri::AppHandle, menu_id: &str) {
    let command = app
        .try_state::<CommandMenu>()
        .and_then(|shown| shown.chosen(menu_id));
    let window = app.get_webview_window("main");
    let (Some(command), Some(window), Some(bridge)) =
        (command, window, app.try_state::<DesktopBridge>())
    else {
        return;
    };
    if window
        .url()
        .is_ok_and(|url| bridge.authorize("main", "main", &url).is_ok())
    {
        let _ = window.eval(DesktopBridge::dispatch_script(&command));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sync(json: serde_json::Value) -> Result<MenuSync, Refused> {
        serde_json::from_value::<MenuSync>(json).unwrap().admit()
    }

    fn palette(screen: &str, current: &str) -> MenuSync {
        sync(serde_json::json!({
            "screen": screen,
            "commands": [
                { "id": "today", "label": "Go to Today", "current": current == "today" },
                { "id": "builds", "label": "Go to Builds", "current": current == "builds" },
                { "id": "shortcuts", "label": "Show keyboard shortcuts and help" },
            ],
        }))
        .unwrap()
    }

    #[test]
    fn menu_mirrors_the_screen_palette_and_follows_screen_changes() {
        let today = palette("Today", "today");
        let lines = |menu: &MenuSync| -> Vec<String> {
            let line = |e: Entry| format!("{} {} {}", e.id, e.enabled, e.label);
            menu.entries().into_iter().map(line).collect()
        };
        assert_eq!(
            lines(&today),
            [
                "palette-screen false Screen: Today",
                "palette:today false Go to Today",
                "palette:builds true Go to Builds",
                "palette:shortcuts true Show keyboard shortcuts and help",
            ]
        );
        let shown = CommandMenu::default();
        assert!(shown.replace(today.clone()));
        assert!(
            !shown.replace(today),
            "the same screen does not rebuild the menu"
        );
        assert_eq!(shown.chosen("palette:builds").as_deref(), Some("builds"));
        assert_eq!(
            shown.chosen("palette:today"),
            None,
            "the current screen is not offered"
        );

        let builds = palette("Builds", "builds");
        assert_eq!(
            lines(&builds)[..3],
            [
                "palette-screen false Screen: Builds",
                "palette:today true Go to Today",
                "palette:builds false Go to Builds"
            ]
        );
        assert!(shown.replace(builds));
        assert_eq!(shown.chosen("palette:today").as_deref(), Some("today"));
        assert_eq!(shown.chosen("palette:builds"), None);
    }

    #[test]
    fn chosen_ids_must_be_on_the_shown_menu() {
        let shown = CommandMenu::default();
        assert_eq!(shown.chosen("palette:today"), None, "nothing synced yet");
        shown.replace(palette("Today", "today"));
        for id in ["builds", "palette:library", "show", "quit", "palette:"] {
            assert_eq!(shown.chosen(id), None, "{id}");
        }
    }

    #[test]
    fn page_lists_that_break_the_menu_contract_are_refused() {
        let item = |id: &str, label: &str| serde_json::json!({ "id": id, "label": label });
        let many: Vec<_> = (0..65).map(|n| item(&format!("c{n}"), "C")).collect();
        let long = "x".repeat(81);
        for (commands, refused) in [
            (vec![item("Go Today", "Go")], Refused::BadId),
            (vec![item("", "Go")], Refused::BadId),
            (vec![item("today", "  ")], Refused::BadText),
            (vec![item("today", "Go\nto")], Refused::BadText),
            (vec![item("today", &long)], Refused::BadText),
            (
                vec![item("today", "A"), item("today", "B")],
                Refused::DuplicateId,
            ),
            (many, Refused::TooMany),
        ] {
            let menu = serde_json::json!({ "screen": "Today", "commands": commands });
            assert_eq!(sync(menu).unwrap_err(), refused);
        }
        let extra = serde_json::json!({ "screen": "Today", "commands": [], "run": "alert(1)" });
        assert!(serde_json::from_value::<MenuSync>(extra).is_err());
    }
}
