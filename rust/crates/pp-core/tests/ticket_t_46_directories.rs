//! GRE-458 (`T-46-directories`): `DesktopSettings` round-trip, restart
//! survival, portable settings preservation, and watcher reconfiguration.

use pp_core::{DesktopSetting, DesktopSettings};
use pp_services::directories::{
    DirectoriesError, DirectoryEvent, DirectoryWatcherConfig, PathSettingKey,
    PathValidationFailure, PortableDirectorySettings, ProfileDirectoryWatcher, resolve_directories,
};
use pp_services::profile_sync::ProfileSlicer;
use pp_storage::lease::{StorageLease, prepare_directory};
use std::fs;
use std::path::Path;

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

#[test]
fn ticket_t_46_directories_desktop_settings_roundtrip_restart_and_reconfigure() {
    let temp = pp_testkit::private_temp_dir(None).unwrap();
    let r = temp.path();
    let data = prepare_directory(&r.join("data")).unwrap();
    let (orca_a, orca_b, bambu) = (r.join("orca-a"), r.join("orca-b"), r.join("bambu"));
    let (ex, sock, comp) = (r.join("ex"), r.join("docker.sock"), r.join("c.yml"));

    let lease = StorageLease::acquire(&data).unwrap();
    for setting in [
        DesktopSetting::ExchangeDir(Some(s(&ex))),
        DesktopSetting::DockerSocket(Some(s(&sock))),
        DesktopSetting::ComposeFile(Some(s(&comp))),
        DesktopSetting::SlicerBambuDir(Some(s(&bambu))),
        DesktopSetting::SlicerOrcaDir(Some(s(&orca_a))),
    ] {
        DesktopSettings::update(&lease, setting).unwrap();
    }
    let mut expected = DesktopSettings::read(&lease).unwrap();
    let initial_cfg = PortableDirectorySettings::from_env_pairs(expected.env());
    let resolved = resolve_directories(&initial_cfg, None).unwrap();
    assert_eq!(
        resolved.slicer_dir(ProfileSlicer::Orca),
        Some(orca_a.as_path())
    );
    assert_eq!(
        resolved.slicer_dir(ProfileSlicer::Bambu),
        Some(bambu.as_path())
    );
    assert_eq!(resolved.settings, initial_cfg);

    let w = ProfileDirectoryWatcher::start(
        initial_cfg,
        DirectoryWatcherConfig {
            emit_initial_scan: false,
            ..Default::default()
        },
    )
    .unwrap();
    DesktopSettings::update(&lease, DesktopSetting::SlicerOrcaDir(Some(s(&orca_b)))).unwrap();
    drop(lease);

    let reopened = StorageLease::acquire(&data).unwrap();
    let reloaded = DesktopSettings::read(&reopened).unwrap();
    expected.slicer_orca_dir = Some(s(&orca_b));
    assert_eq!(reloaded, expected);

    let next_cfg = PortableDirectorySettings::from_env_pairs(reloaded.env());
    let reconf = w.reconfigure(next_cfg.clone()).unwrap();
    assert_eq!(w.generation(), 2);
    assert_eq!(
        reconf.slicer_dir(ProfileSlicer::Orca),
        Some(orca_b.as_path())
    );
    assert_eq!(
        reconf.slicer_dir(ProfileSlicer::Bambu),
        Some(bambu.as_path())
    );
    assert_eq!(reconf.settings, next_cfg);
    assert!(
        w.drain_events()
            .iter()
            .any(|ev| matches!(ev, DirectoryEvent::Reconfigured(2, _)))
    );
    w.stop();
}

#[test]
fn ticket_t_46_directories_desktop_settings_invalid_slicer_path_rejected_without_corrupting_file() {
    let temp = pp_testkit::private_temp_dir(None).unwrap();
    let r = temp.path();
    let data = prepare_directory(&r.join("data")).unwrap();
    let file = data.join("desktop-settings.json");
    let lease = StorageLease::acquire(&data).unwrap();
    let saved = DesktopSettings::update(
        &lease,
        DesktopSetting::SlicerOrcaDir(Some(s(&r.join("orca")))),
    )
    .unwrap();
    let bytes = fs::read(&file).unwrap();
    for bad in ["", "relative/orca", "/tmp/../escape", "/tmp/bad\nline"] {
        assert!(
            DesktopSettings::update(&lease, DesktopSetting::SlicerOrcaDir(Some(bad.into())))
                .is_err()
        );
        assert_eq!(
            (
                fs::read(&file).unwrap(),
                DesktopSettings::read(&lease).unwrap()
            ),
            (bytes.clone(), saved.clone())
        );
    }

    #[cfg(unix)]
    {
        let out = r.join("outside");
        fs::create_dir_all(&out).unwrap();
        let link = r.join("orca-link");
        std::os::unix::fs::symlink(&out, &link).unwrap();
        let stored =
            DesktopSettings::update(&lease, DesktopSetting::SlicerOrcaDir(Some(s(&link)))).unwrap();
        let before = fs::read(&file).unwrap();
        let err = resolve_directories(
            &PortableDirectorySettings::from_env_pairs(stored.env()),
            None,
        );
        assert!(matches!(
            err,
            Err(DirectoriesError::InvalidPath {
                key: PathSettingKey::SlicerOrcaDir,
                reason: PathValidationFailure::SymlinkEscape
            })
        ));
        assert_eq!(fs::read(&file).unwrap(), before);
    }
}
