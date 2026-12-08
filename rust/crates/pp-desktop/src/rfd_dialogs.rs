//! Dialogs through rfd, for macOS and Windows.

/// A modal information dialog.
pub fn notice(text: &str) {
    rfd::MessageDialog::new()
        .set_title("Print Partner")
        .set_description(text)
        .set_level(rfd::MessageLevel::Info)
        .show();
}

/// A modal error dialog.
pub fn startup_error(title: &str, description: &str) {
    rfd::MessageDialog::new()
        .set_title(title)
        .set_description(description)
        .set_level(rfd::MessageLevel::Error)
        .show();
}

/// A text dialog; `closed` runs when it closes.
pub fn message(title: &str, text: &str, closed: impl Fn() + Send + 'static) {
    let dialog = rfd::AsyncMessageDialog::new()
        .set_title(title)
        .set_description(text);
    tauri::async_runtime::spawn(async move {
        dialog.show().await;
        closed();
    });
}

/// A warning with Cancel and one named action. `answered` gets whether the
/// action was chosen; closing the dialog cancels. macOS only: without
/// rfd's `common-controls-v6` feature, Windows shows OK and Cancel with OK
/// the default, so `windows::confirm` replaces this there.
#[cfg(target_os = "macos")]
pub fn confirm(
    title: &str,
    text: &str,
    action: &str,
    answered: impl FnOnce(bool) + Send + 'static,
) {
    let action = action.to_owned();
    let dialog = rfd::AsyncMessageDialog::new()
        .set_title(title)
        .set_description(text)
        .set_level(rfd::MessageLevel::Warning)
        .set_buttons(rfd::MessageButtons::OkCancelCustom(
            action.clone(),
            "Cancel".to_owned(),
        ));
    tauri::async_runtime::spawn(async move {
        let chosen = match dialog.show().await {
            rfd::MessageDialogResult::Ok => true,
            rfd::MessageDialogResult::Custom(label) => label == action,
            _ => false,
        };
        answered(chosen);
    });
}
