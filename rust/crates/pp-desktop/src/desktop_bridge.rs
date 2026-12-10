//! The page bridge for the native command menu and bed-clear notifications
//! (GRE-2207): one capability, one frozen `window` object, and the check that
//! every command call comes from the main webview at the core's origin.
use crate::AllowedOrigin;
use tauri::{Url, ipc::CapabilityBuilder};

/// The commands this bridge exposes, as `build.rs` names them.
#[rustfmt::skip]
pub const COMMANDS: [&str; 3] = ["sync_native_menu", "notify_bed_clear", "bed_clear_notifications"];

/// The DOM event the page listens for when a native menu item is chosen.
pub const MENU_EVENT: &str = "print-partner:native-command";

pub(crate) const DENIED: &str = "Desktop action is unavailable for this page";

pub struct DesktopBridge {
    origin: AllowedOrigin,
}

impl DesktopBridge {
    pub fn new(origin: AllowedOrigin) -> Self {
        Self { origin }
    }
    pub fn capability(&self) -> CapabilityBuilder {
        COMMANDS.iter().fold(
            CapabilityBuilder::new("main-desktop-bridge")
                .local(false)
                .webview("main")
                .remote(format!("{}*", self.origin.0)),
            |capability, command| {
                capability.permission(format!("allow-{}", command.replace('_', "-")))
            },
        )
    }

    pub fn initialization_script(&self) -> String {
        let origin =
            serde_json::Value::String(self.origin.0.origin().ascii_serialization()).to_string();
        format!(
            r#"(() => {{
  if (window !== window.top || location.origin !== {origin}) return;
  const invoke = (command, args) => window.__TAURI_INTERNALS__.invoke(command, args);
  Object.defineProperty(window, '__PRINT_PARTNER_NATIVE_DESKTOP__', {{
    value: Object.freeze({{
      syncMenu: (menu) => invoke('sync_native_menu', {{ menu }}),
      notifyBedClear: (event) => invoke('notify_bed_clear', {{ event }}),
      bedClearNotifications: () => invoke('bed_clear_notifications', {{ enabled: null }}),
      setBedClearNotifications: (enabled) => invoke('bed_clear_notifications', {{ enabled }}),
    }}),
    writable: false, configurable: false
  }});
}})();"#
        )
    }

    /// Ok only for the main window's main webview showing the core's origin.
    pub(crate) fn authorize(
        &self,
        window: &str,
        webview: &str,
        current: &Url,
    ) -> Result<(), &'static str> {
        if window == "main" && webview == "main" && self.origin.admits(current) {
            Ok(())
        } else {
            Err(DENIED)
        }
    }

    pub(crate) fn authorize_webview(&self, webview: &tauri::Webview) -> Result<(), String> {
        let current = webview.url().map_err(|_| DENIED.to_owned())?;
        self.authorize(webview.window().label(), webview.label(), &current)
            .map_err(str::to_owned)
    }

    /// The script that hands a chosen menu command to the page. The id is
    /// JSON-encoded, so it is data, never code.
    pub fn dispatch_script(command: &str) -> String {
        let detail = serde_json::Value::String(command.to_owned()).to_string();
        format!("window.dispatchEvent(new CustomEvent('{MENU_EVENT}', {{ detail: {detail} }}));")
    }
}

#[cfg(test)]
pub(crate) fn verify_authority(context: &mut tauri::Context<tauri::Wry>) {
    use tauri::ipc::{Origin, RuntimeAuthority};
    let remote = |url: &str| Origin::Remote {
        url: Url::parse(url).unwrap(),
    };
    let granted = |authority: &RuntimeAuthority, command: &str, webview: &str, origin: &Origin| {
        authority
            .resolve_access(command, "main", webview, origin)
            .is_some()
    };
    let bridge = DesktopBridge::new(AllowedOrigin::parse("http://127.0.0.1:46687").unwrap());
    let allowed = remote("http://127.0.0.1:46687/today");
    let authority = context.runtime_authority_mut();
    for command in COMMANDS {
        assert!(!granted(authority, command, "main", &allowed), "{command}");
    }
    authority.add_capability(bridge.capability()).unwrap();
    for command in COMMANDS {
        assert!(granted(authority, command, "main", &allowed), "{command}");
        assert!(!granted(authority, command, "other", &allowed));
        for origin in [
            Origin::Local,
            remote("http://127.0.0.1:46688/"),
            remote("https://example.com/"),
        ] {
            assert!(!granted(authority, command, "main", &origin), "{command}");
        }
    }
    for command in ["open_sponsor", "open_bambu_connect", "plugin:shell|execute"] {
        assert!(!granted(authority, command, "main", &allowed), "{command}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridge_admits_only_the_main_webview_at_the_core_origin() {
        let bridge = DesktopBridge::new(AllowedOrigin::parse("http://127.0.0.1:46687").unwrap());
        let denied = |window, webview, url: &str| {
            bridge
                .authorize(window, webview, &Url::parse(url).unwrap())
                .is_err()
        };
        const TODAY: &str = "http://127.0.0.1:46687/today";
        assert!(!denied("main", "main", TODAY));
        assert!(denied("other", "main", TODAY) && denied("main", "other", TODAY));
        for url in [
            "http://127.0.0.1:46688/",
            "http://localhost:46687/",
            "http://owner@127.0.0.1:46687/",
            "https://example.com/",
            "about:blank",
        ] {
            assert!(denied("main", "main", url), "{url}");
        }
    }

    #[test]
    fn dispatch_script_carries_the_id_as_a_json_string() {
        let script = DesktopBridge::dispatch_script("go'); alert(1); ('");
        assert_eq!(
            script,
            "window.dispatchEvent(new CustomEvent('print-partner:native-command', \
             { detail: \"go'); alert(1); ('\" }));"
        );
    }
}
