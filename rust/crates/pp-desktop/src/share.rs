//! The tray's Share on network switch (GRE-1679). The switch itself lives in
//! `pp-core`; this binds it to the two tray items.
use pp_core::{ShareOnNetwork, Shared};
use pp_desktop::tray::{share_failed_message, share_status, shared_message};
use tauri::{AppHandle, Manager};

pub(crate) const LABEL: &str = "Share on network";

/// Flip the switch off the main thread. The item is disabled until the
/// change lands, then shows what is true: checked only while the listener
/// serves. Turning on, and any failure, ends in a dialog.
pub(crate) fn toggle(app: &AppHandle, switch: ShareOnNetwork) {
    let turning_on = switch.shared().is_none();
    show(app, switch.shared().as_ref(), false);
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let result = if turning_on {
            switch.turn_on().await.map(Some)
        } else {
            switch.turn_off().await.map(|()| None)
        };
        let now = switch.shared();
        let shown = app.clone();
        let _ = app.run_on_main_thread(move || {
            show(&shown, now.as_ref(), true);
            let (title, text) = match result {
                Ok(Some(shared)) => shared_message(&shared),
                Ok(None) => return,
                Err(failure) => share_failed_message(failure),
            };
            pp_desktop::platform::message(title, &text, || {});
        });
    });
}

fn show(app: &AppHandle, shared: Option<&Shared>, enabled: bool) {
    if let Some(state) = app.try_state::<crate::TrayStatus>()
        && let Ok(items) = state.lock()
        && let Some(items) = items.as_ref()
    {
        let _ = items.share.set_checked(shared.is_some());
        let _ = items.share.set_enabled(enabled);
        let _ = items.share_status.set_text(share_status(shared));
    }
}
