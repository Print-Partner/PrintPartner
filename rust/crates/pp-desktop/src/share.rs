//! The tray's Share on network switch (GRE-1679). The switch itself lives in
//! `pp-core`; this binds it to the two tray items and asks the owner before
//! anything is shared.
use pp_core::{PlainHttpApproved, ShareOnNetwork};
use pp_desktop::tray::{
    SHARE_CONSENT, SHARE_CONSENT_ACTION, SHARE_CONSENT_TITLE, share_failed_message, share_status,
    shared_message,
};
use tauri::{AppHandle, Manager};

pub(crate) const LABEL: &str = "Share on network";

/// A click on the switch. Turning off happens at once. Turning on first asks
/// whether to share over plain HTTP on the home network; nothing is bound and
/// nothing is saved unless the owner agrees.
pub(crate) fn toggle(app: &AppHandle, switch: ShareOnNetwork) {
    if switch.shared().is_some() {
        return change(app, switch, None);
    }
    // The check item ticked itself on the click; show what is true meanwhile.
    show(app, &switch, true);
    let app = app.clone();
    pp_desktop::platform::confirm(
        SHARE_CONSENT_TITLE,
        SHARE_CONSENT,
        SHARE_CONSENT_ACTION,
        move |agreed| {
            if agreed {
                let shown = app.clone();
                let _ = app.run_on_main_thread(move || {
                    change(&shown, switch, Some(PlainHttpApproved));
                });
            }
        },
    );
}

/// Flip the switch off the main thread. The item is disabled until the
/// change lands, then shows what is true: checked only while the listener
/// serves. Turning on, and any failure, ends in a dialog.
fn change(app: &AppHandle, switch: ShareOnNetwork, turn_on: Option<PlainHttpApproved>) {
    show(app, &switch, false);
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let result = match turn_on {
            Some(approved) => switch.turn_on(approved).await.map(Some),
            None => switch.turn_off().await.map(|()| None),
        };
        let shown = app.clone();
        let _ = app.run_on_main_thread(move || {
            show(&shown, &switch, true);
            let (title, text) = match result {
                Ok(Some(shared)) => shared_message(&shared),
                Ok(None) => return,
                Err(failure) => share_failed_message(failure),
            };
            pp_desktop::platform::message(title, &text, || {});
        });
    });
}

fn show(app: &AppHandle, switch: &ShareOnNetwork, enabled: bool) {
    if let Some(state) = app.try_state::<crate::TrayStatus>()
        && let Ok(items) = state.lock()
        && let Some(items) = items.as_ref()
    {
        let shared = switch.shared();
        let _ = items.share.set_checked(shared.is_some());
        let _ = items.share.set_enabled(enabled);
        let _ = items
            .share_status
            .set_text(share_status(shared.as_ref(), switch.shares_at_next_start()));
    }
}
