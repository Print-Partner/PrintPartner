//! T-29: tray status text, colour and badge.
use pp_core::BackupFailure;
use pp_core::{CoreStatus, RuntimeStatus, RustStatus};
use pp_desktop::tray::{
    BACKUP, MenuExtras, Tone, backup_message, badge, menu_ids, runtime_status, status,
};
use std::path::PathBuf;

fn every_status() -> Vec<CoreStatus> {
    vec![
        CoreStatus::Starting,
        CoreStatus::Ready {
            generation: "g1".into(),
            pid: 42,
        },
        CoreStatus::Backoff { attempt: 1 },
        CoreStatus::Guarded,
        CoreStatus::Stopping,
        CoreStatus::Stopped,
        CoreStatus::Failed,
    ]
}

#[test]
fn ticket_t_29_tray_status_maps_every_core_state_to_text_and_color() {
    let rows: Vec<_> = every_status().iter().map(status).collect();
    assert_eq!(
        rows,
        [
            ("Service starting", Tone::Busy),
            ("Service ready", Tone::Ready),
            ("Service reconnecting", Tone::Busy),
            ("Service stopped after repeated failures", Tone::Failed),
            ("Service stopping", Tone::Busy),
            ("Service stopped", Tone::Stopped),
            ("Service failed", Tone::Failed),
        ]
    );
    let colors: std::collections::HashSet<_> =
        [Tone::Ready, Tone::Busy, Tone::Stopped, Tone::Failed]
            .map(Tone::rgba)
            .into_iter()
            .collect();
    assert_eq!(colors.len(), 4, "each tone has its own color");
}

#[test]
fn tray_runtime_status_keeps_node_labels_and_maps_rust_states() {
    for state in every_status() {
        assert_eq!(
            runtime_status(&RuntimeStatus::Node(state.clone())),
            status(&state)
        );
    }
    let rows: Vec<_> = [
        RustStatus::Starting,
        RustStatus::Ready,
        RustStatus::Stopping,
        RustStatus::Stopped,
    ]
    .map(|state| runtime_status(&RuntimeStatus::Rust(state)))
    .into();
    assert_eq!(
        rows,
        [
            ("Service starting", Tone::Busy),
            ("Service ready", Tone::Ready),
            ("Service stopping", Tone::Busy),
            ("Service stopped", Tone::Stopped),
        ]
    );
}

#[test]
fn ticket_t_29_tray_badge_paints_only_the_bottom_right_dot() {
    let (w, h) = (32u32, 32u32);
    let base = vec![9u8; (w * h * 4) as usize];
    let out = badge(&base, w, h, Tone::Failed);
    assert_eq!(out.len(), base.len());
    let px = |x: u32, y: u32| &out[((y * w + x) * 4) as usize..][..4];
    assert_eq!(px(w - 9, h - 9), Tone::Failed.rgba(), "dot center");
    assert_eq!(px(0, 0), [9; 4], "top-left untouched");
    assert_eq!(px(w / 2 - 1, h / 2 - 1), [9; 4], "center untouched");
    for y in 0..h {
        for x in 0..w {
            if y < h / 2 || x < w / 2 {
                assert_eq!(px(x, y), [9; 4], "outside bottom-right quarter at {x},{y}");
            }
        }
    }
    let ready = badge(&base, w, h, Tone::Ready);
    assert_ne!(ready, out, "tones render differently");
}

#[test]
fn ticket_t_29_tray_badge_leaves_a_mismatched_buffer_unchanged() {
    let base = vec![1u8; 10];
    assert_eq!(badge(&base, 32, 32, Tone::Ready), base);
    assert_eq!(badge(&base, u32::MAX, u32::MAX, Tone::Ready), base);
}

#[test]
fn ticket_t_29_tray_badge_handles_tiny_icons_without_panicking() {
    for side in 0..=4u32 {
        let base = vec![9u8; (side * side * 4) as usize];
        assert_eq!(badge(&base, side, side, Tone::Failed).len(), base.len());
    }
    let out = badge(&[9u8; 16], 2, 2, Tone::Failed);
    assert_eq!(
        &out[..4],
        Tone::Failed.rgba(),
        "a 2px icon still shows the dot"
    );
}

#[test]
fn ticket_t_29_tray_menu_offers_status_logs_restart_data_and_quit_by_default() {
    assert_eq!(
        menu_ids(MenuExtras::default()),
        [
            "show",
            "browser",
            "status",
            "logs",
            "log_folder",
            "recover",
            "data",
            "connect",
            "quit"
        ]
    );
}

#[test]
fn ticket_t_29_tray_menu_puts_backup_between_open_data_folder_and_quit() {
    let extras = |open_at_login| MenuExtras {
        backup: true,
        open_at_login,
        share: false,
    };
    let ids = menu_ids(extras(false));
    assert_eq!(&ids[ids.len() - 4..], ["data", BACKUP, "connect", "quit"]);
    let both = menu_ids(extras(true));
    assert_eq!(
        &both[both.len() - 4..],
        ["backup", "connect", "open_at_login", "quit"]
    );
    assert_eq!(both.len(), 11);
}

#[test]
fn ticket_t_29_tray_backup_reports_the_saved_path_or_a_fixed_failure() {
    let path = PathBuf::from("/home/user/Downloads/print-partner-backup.tar.gz");
    let saved = backup_message(&Ok(path));
    let expected = "Saved /home/user/Downloads/print-partner-backup.tar.gz";
    assert_eq!(saved, ("Backup saved", expected.to_owned()));

    let rows: Vec<_> = [
        BackupFailure::NoSpace,
        BackupFailure::RestoreRunning,
        BackupFailure::Stopping,
        BackupFailure::Failed,
    ]
    .map(|failure| backup_message(&Err(failure)))
    .into();
    let failed = |reason: &str| ("Backup failed", format!("{reason} No backup was saved."));
    assert_eq!(
        rows,
        [
            failed("Not enough free space on the data folder's drive."),
            failed("A restore is running. Try again after it."),
            failed("Print Partner is shutting down."),
            failed("It could not be made or saved in Downloads."),
        ]
    );
}

#[test]
fn ticket_gre_1679_share_switch_and_its_status_sit_between_backup_and_connect() {
    use pp_desktop::tray::{SHARE, SHARE_STATUS};
    let defaults = menu_ids(MenuExtras::default());
    assert!(!defaults.contains(&SHARE) && !defaults.contains(&SHARE_STATUS));
    let ids = menu_ids(MenuExtras {
        backup: true,
        open_at_login: false,
        share: true,
    });
    assert_eq!(
        &ids[ids.len() - 6..],
        ["data", BACKUP, SHARE, SHARE_STATUS, "connect", "quit"]
    );
    let without: Vec<_> = menu_ids(MenuExtras {
        share: true,
        ..Default::default()
    })
    .into_iter()
    .filter(|id| ![SHARE, SHARE_STATUS].contains(id))
    .collect();
    assert_eq!(without, defaults, "the default order is unchanged");
}

#[test]
fn ticket_gre_1679_share_texts_name_the_lan_address_and_fixed_reasons() {
    use pp_core::{ShareFailure, Shared};
    use pp_desktop::tray::{share_failed_message, share_status, shared_message};
    assert_eq!(share_status(None, Some(false)), "Not shared on the network");
    let shared = Shared {
        url: "http://192.168.1.20:8080".into(),
        port: 8080,
        fallback_from: None,
    };
    assert_eq!(
        share_status(Some(&shared), Some(true)),
        "Shared at http://192.168.1.20:8080"
    );
    let (title, text) = shared_message(&shared);
    assert_eq!(title, "Share on network is on");
    assert!(text.starts_with(
        "On another device on your home network, open http://192.168.1.20:8080 and sign in, or pair"
    ));
    assert!(text.contains("plain HTTP, not encrypted"), "{text}");
    assert!(!text.contains("was in use"), "{text}");

    let moved = Shared {
        url: "http://192.168.1.20:8083".into(),
        port: 8083,
        fallback_from: Some(8080),
    };
    let (_, text) = shared_message(&moved);
    assert!(text.contains("Port 8080 was in use, so Print Partner chose 8083."));

    for failure in [
        ShareFailure::NeedsSignIn,
        ShareFailure::NoHomeNetwork,
        ShareFailure::NoPort,
        ShareFailure::Unavailable,
    ] {
        let (title, text) = share_failed_message(failure);
        assert_eq!(title, "Share on network did not change");
        assert!(!text.is_empty() && !text.contains('/') && !text.contains('\\'));
    }
    let (_, text) = share_failed_message(ShareFailure::NeedsSignIn);
    assert!(text.contains("password") && text.contains("pairing code"));
    let (_, text) = share_failed_message(ShareFailure::NoHomeNetwork);
    assert!(text.contains("192.168.x.x") && text.contains("private home network"));
}

/// Codex on #2173: nothing is shared before the owner is told it is plain
/// HTTP and where it listens.
#[test]
fn ticket_gre_1679_the_consent_question_names_plain_http_and_the_home_network() {
    use pp_desktop::tray::{SHARE_CONSENT, SHARE_CONSENT_ACTION, SHARE_CONSENT_TITLE};
    assert_eq!(SHARE_CONSENT_TITLE, "Share on your home network?");
    assert_eq!(SHARE_CONSENT_ACTION, "Share over plain HTTP");
    for said in [
        "plain HTTP",
        "Nothing is encrypted",
        "password",
        "never on public Wi-Fi",
        "listens only on the home-network address",
        "refuses devices from outside the home network",
        "shares again each time it starts",
    ] {
        assert!(SHARE_CONSENT.contains(said), "{said}");
    }
    assert!(!SHARE_CONSENT.contains("  "), "one line, single spaces");
}

/// Codex on #2173: after a failed save the tray says what is live and what
/// the next start does, and the two can differ.
#[test]
fn ticket_gre_1679_a_failed_save_names_the_live_state_and_the_next_start() {
    use pp_core::ShareFailure;
    use pp_desktop::tray::{share_failed_message, share_status};
    let message = |shares_at_next_start| {
        let (title, text) = share_failed_message(ShareFailure::NotSaved {
            shares_at_next_start,
        });
        assert_eq!(title, "Share on network was not saved");
        assert!(text.contains("Sharing is off now"), "{text}");
        assert!(!text.contains('/') && !text.contains('\\'));
        text
    };
    assert!(message(Some(false)).ends_with("and stays off at the next start."));
    let still_on = message(Some(true));
    assert!(still_on.contains("the saved choice is still on"));
    assert!(still_on.contains("will share again the next time it starts"));
    assert!(still_on.contains("turn Share on network on and then off again"));
    let unconfirmed = message(None);
    assert!(unconfirmed.contains("did not confirm the saved choice"));
    assert!(unconfirmed.contains("could share again at the next start"));
    assert!(unconfirmed.contains("turn Share on network on and then off again"));

    assert_eq!(
        share_status(None, Some(true)),
        "Not shared now; shares again at next start"
    );
    assert_eq!(
        share_status(None, None),
        "Not shared now; next start not confirmed"
    );
}

/// GRE-1680: a Windows message box shows OK and Cancel, not the action's
/// name, so its text says what OK does.
#[test]
fn ticket_gre_1680_the_windows_consent_text_says_what_ok_does() {
    use pp_desktop::tray::{SHARE_CONSENT, SHARE_CONSENT_ACTION, ok_cancel_text};
    let text = ok_cancel_text(SHARE_CONSENT, SHARE_CONSENT_ACTION);
    assert!(text.starts_with(SHARE_CONSENT), "{text}");
    assert!(
        text.ends_with("\n\nChoose OK to share over plain HTTP. Cancel changes nothing."),
        "{text}"
    );
    assert_eq!(
        ok_cancel_text("Go?", ""),
        "Go?\n\nChoose OK to . Cancel changes nothing."
    );
}

/// GRE-1680: on Windows the dialog after sharing turns on names the Windows
/// Security prompt and the Private network setting; elsewhere it keeps the
/// general firewall line.
#[test]
fn ticket_gre_1680_the_shared_dialog_names_this_systems_firewall_step() {
    use pp_core::Shared;
    use pp_desktop::tray::{firewall_hint, shared_message};
    let windows = firewall_hint(true);
    for said in [
        "If Windows Security asks, allow Print Partner on private networks.",
        "set this network to Private in Settings > Network & internet",
        "Windows Defender Firewall",
    ] {
        assert!(windows.contains(said), "{said}");
    }
    assert_eq!(
        firewall_hint(false),
        "If the page does not open, allow Print Partner through this computer's firewall."
    );
    let (_, text) = shared_message(&Shared {
        url: "http://192.168.1.20:8080".into(),
        port: 8080,
        fallback_from: None,
    });
    assert!(text.contains(firewall_hint(cfg!(windows))), "{text}");
    assert!(!text.contains("  "), "{text}");
}
