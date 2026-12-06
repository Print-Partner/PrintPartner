//! Native slicer discovery and managed Plate handoff, separate from profile-file discovery.

use crate::discovery::SlicerKind;
use serde::Serialize;
use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Default, Serialize)]
pub struct Picker {
    pub instances: Vec<Instance>,
    pub default_instance_id: Option<String>,
}

#[derive(Serialize)]
pub struct Instance {
    pub id: String,
    pub name: String,
    pub available: bool,
}

/// A standalone 3MF generated from one verified managed Plate snapshot.
pub struct Artifact {
    pub plate_revision_id: i64,
    pub plate_ordinal: u32,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandoffFailure {
    UnknownInstance,
    NoDefault,
    Unavailable,
    ArtifactConflict,
}

#[derive(Debug, Serialize)]
pub struct Delivery {
    pub instance_id: String,
    pub filename: String,
    pub already_delivered: bool,
}

/// Delivers one immutable artifact to the chosen instance. Replays
/// must not hand the same artifact off again.
pub trait Handoff: Send + Sync {
    fn picker(&self) -> Picker;
    fn deliver(
        &self,
        instance_id: Option<&str>,
        artifact: Artifact,
    ) -> Result<Delivery, HandoffFailure>;
    fn discover_native(&self) -> NativeSlicerReport {
        NativeSlicerReport::unsupported()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NativeSlicerReport {
    pub slicers: Vec<NativeSlicerEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NativeSlicerEntry {
    pub kind: &'static str,
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_dir: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<&'static str>,
}

const NATIVE_SLICER_KINDS: [(&str, SlicerKind); 2] =
    [("orca", SlicerKind::Orca), ("bambu", SlicerKind::Bambu)];

impl NativeSlicerReport {
    /// Reports all allowlisted native slicers as explicitly unsupported.
    pub fn unsupported() -> Self {
        Self {
            slicers: NATIVE_SLICER_KINDS
                .into_iter()
                .map(|(kind, _)| {
                    NativeSlicerEntry::from_discovery(kind, NativeDiscovery::Unsupported)
                })
                .collect(),
        }
    }
}

impl NativeSlicerEntry {
    /// Maps a [`NativeDiscovery`] result to its serialized API representation
    /// without exposing raw executable paths or bundle filesystem paths.
    pub fn from_discovery(kind: &'static str, result: NativeDiscovery) -> Self {
        match result {
            NativeDiscovery::Installed(slicer) => Self {
                kind,
                state: "installed",
                version: Some(slicer.version),
                config_dir: slicer.config_dir.map(|p| p.display().to_string()),
                problem: None,
            },
            NativeDiscovery::Absent => Self {
                kind,
                state: "absent",
                version: None,
                config_dir: None,
                problem: None,
            },
            NativeDiscovery::Unsupported => Self {
                kind,
                state: "unsupported",
                version: None,
                config_dir: None,
                problem: None,
            },
            NativeDiscovery::InvalidBundle { reason, .. } => Self {
                kind,
                state: "invalid_bundle",
                version: None,
                config_dir: None,
                problem: Some(match reason {
                    BundleProblem::Metadata => "metadata",
                    BundleProblem::Executable => "executable",
                    BundleProblem::Version => "version",
                }),
            },
        }
    }
}

fn discovery_entry(kind: &'static str, result: io::Result<NativeDiscovery>) -> NativeSlicerEntry {
    match result {
        Ok(discovery) => NativeSlicerEntry::from_discovery(kind, discovery),
        Err(_) => NativeSlicerEntry::from_discovery(
            kind,
            NativeDiscovery::InvalidBundle {
                path: PathBuf::new(),
                reason: BundleProblem::Metadata,
            },
        ),
    }
}

/// Discovers allowlisted native slicers (`orca`, `bambu`) on the current platform
/// without executing binaries.
pub fn discover_all_native(roots: &NativeRoots) -> NativeSlicerReport {
    NativeSlicerReport {
        slicers: NATIVE_SLICER_KINDS
            .into_iter()
            .map(|(kind, _)| discovery_entry(kind, discover_native_kind(kind, roots)))
            .collect(),
    }
}

/// Discovers allowlisted native slicers (`orca`, `bambu`) using the portable
/// macOS layout reader without executing binaries.
pub fn discover_all_macos(roots: &NativeRoots) -> NativeSlicerReport {
    NativeSlicerReport {
        slicers: NATIVE_SLICER_KINDS
            .into_iter()
            .map(|(kind_name, kind)| discovery_entry(kind_name, discover_macos(kind, roots)))
            .collect(),
    }
}

#[derive(Clone, Debug)]
pub struct NativeRoots {
    pub home_dir: PathBuf,
    pub system_applications: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeSlicer {
    pub kind: SlicerKind,
    pub executable: PathBuf,
    pub version: String,
    pub config_dir: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NativeDiscovery {
    Installed(NativeSlicer),
    Absent,
    Unsupported,
    InvalidBundle {
        path: PathBuf,
        reason: BundleProblem,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BundleProblem {
    Metadata,
    Executable,
    Version,
}

#[cfg(target_os = "macos")]
impl NativeRoots {
    pub fn for_home(home_dir: PathBuf) -> Self {
        Self {
            home_dir,
            system_applications: PathBuf::from("/Applications"),
        }
    }
}

/// Discovers only the current platform. The caller owns home-directory resolution.
pub fn discover_native_kind(kind: &str, roots: &NativeRoots) -> io::Result<NativeDiscovery> {
    let Some(kind) = SlicerKind::from_kind(kind) else {
        return Ok(NativeDiscovery::Unsupported);
    };
    #[cfg(target_os = "macos")]
    {
        discover_macos(kind, roots)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (kind, roots);
        Ok(NativeDiscovery::Unsupported)
    }
}

/// Portable macOS layout reader for fixtures. Reads bundle metadata without launching apps.
/// Searches system Applications before user Applications and returns the first usable bundle.
pub fn discover_macos(kind: SlicerKind, roots: &NativeRoots) -> io::Result<NativeDiscovery> {
    let names: &[&str] = match kind {
        SlicerKind::Orca => &["OrcaSlicer.app"],
        SlicerKind::Bambu => &["BambuStudio.app", "Bambu Studio.app"],
    };
    let mut result = NativeDiscovery::Absent;
    for applications in [
        &roots.system_applications,
        &roots.home_dir.join("Applications"),
    ] {
        for name in names {
            let bundle = applications.join(name);
            let Some(metadata) = metadata_if_present(&bundle)? else {
                continue;
            };
            let invalid = |reason| NativeDiscovery::InvalidBundle {
                path: bundle.clone(),
                reason,
            };
            if !metadata.is_dir() {
                result = invalid(BundleProblem::Metadata);
                continue;
            }
            let executable = bundle.join("Contents/MacOS").join(kind.app_dir());
            let Some(binary) = metadata_if_present(&executable)? else {
                result = invalid(BundleProblem::Executable);
                continue;
            };
            if !binary.is_file() || !is_executable(&binary) {
                result = invalid(BundleProblem::Executable);
                continue;
            }
            let canonical_bundle = fs::canonicalize(&bundle)?;
            if !canonical_bundle.starts_with(fs::canonicalize(applications)?)
                || !fs::canonicalize(&executable)?.starts_with(&canonical_bundle)
            {
                result = invalid(BundleProblem::Executable);
                continue;
            }
            let Ok(metadata_path) = fs::canonicalize(bundle.join("Contents/Info.plist")) else {
                result = invalid(BundleProblem::Metadata);
                continue;
            };
            if !metadata_path.starts_with(&canonical_bundle) || !metadata_path.is_file() {
                result = invalid(BundleProblem::Metadata);
                continue;
            }
            let Ok(metadata) = plist::Value::from_file(metadata_path) else {
                result = invalid(BundleProblem::Metadata);
                continue;
            };
            let Some(metadata) = metadata.as_dictionary() else {
                result = invalid(BundleProblem::Metadata);
                continue;
            };
            if metadata
                .get("CFBundleExecutable")
                .and_then(plist::Value::as_string)
                != Some(kind.app_dir())
            {
                result = invalid(BundleProblem::Executable);
                continue;
            }
            let Some(version) = metadata
                .get("CFBundleShortVersionString")
                .and_then(plist::Value::as_string)
                .filter(|s| !s.trim().is_empty())
            else {
                result = invalid(BundleProblem::Version);
                continue;
            };
            let config = roots
                .home_dir
                .join("Library/Application Support")
                .join(kind.app_dir());
            let config_dir = metadata_if_present(&config)?
                .filter(fs::Metadata::is_dir)
                .map(|_| config);
            return Ok(NativeDiscovery::Installed(NativeSlicer {
                kind,
                executable,
                version: version.to_owned(),
                config_dir,
            }));
        }
    }
    Ok(result)
}

fn metadata_if_present(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
fn is_executable(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_metadata: &fs::Metadata) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct DefaultDiscoveryHandoff;

    impl Handoff for DefaultDiscoveryHandoff {
        fn picker(&self) -> Picker {
            Picker::default()
        }

        fn deliver(
            &self,
            _instance_id: Option<&str>,
            _artifact: Artifact,
        ) -> Result<Delivery, HandoffFailure> {
            Err(HandoffFailure::Unavailable)
        }
    }

    fn write_bundle(root: &Path, name: &str, executable: &str, version: &str) {
        let contents = root.join(name).join("Contents");
        fs::create_dir_all(contents.join("MacOS")).unwrap();
        let binary = contents.join("MacOS").join(executable);
        fs::write(&binary, b"fixture, never executed").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::write(
            contents.join("Info.plist"),
            format!(
                "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>CFBundleExecutable</key><string>{executable}</string><key>CFBundleShortVersionString</key><string>{version}</string></dict></plist>"
            ),
        )
        .unwrap();
    }

    #[test]
    fn ticket_t_44_discovery_entry_serialization_omits_optional_and_executable_paths() {
        let installed = NativeSlicerEntry::from_discovery(
            "orca",
            NativeDiscovery::Installed(NativeSlicer {
                kind: SlicerKind::Orca,
                executable: PathBuf::from("/Applications/OrcaSlicer.app/Contents/MacOS/OrcaSlicer"),
                version: "2.3.1".into(),
                config_dir: Some(PathBuf::from(
                    "/Users/test/Library/Application Support/OrcaSlicer",
                )),
            }),
        );
        let installed_json = serde_json::to_value(&installed).unwrap();
        assert_eq!(
            installed_json,
            json!({
                "kind": "orca",
                "state": "installed",
                "version": "2.3.1",
                "config_dir": "/Users/test/Library/Application Support/OrcaSlicer",
            })
        );
        assert!(!installed_json.to_string().contains("Contents/MacOS"));

        let no_config = NativeSlicerEntry::from_discovery(
            "bambu",
            NativeDiscovery::Installed(NativeSlicer {
                kind: SlicerKind::Bambu,
                executable: PathBuf::from(
                    "/Applications/BambuStudio.app/Contents/MacOS/BambuStudio",
                ),
                version: "2.1.0".into(),
                config_dir: None,
            }),
        );
        assert_eq!(
            serde_json::to_value(&no_config).unwrap(),
            json!({
                "kind": "bambu",
                "state": "installed",
                "version": "2.1.0",
            })
        );

        assert_eq!(
            serde_json::to_value(NativeSlicerEntry::from_discovery(
                "orca",
                NativeDiscovery::Absent
            ))
            .unwrap(),
            json!({"kind": "orca", "state": "absent"})
        );
        assert_eq!(
            serde_json::to_value(NativeSlicerEntry::from_discovery(
                "bambu",
                NativeDiscovery::Unsupported
            ))
            .unwrap(),
            json!({"kind": "bambu", "state": "unsupported"})
        );

        for (reason, label) in [
            (BundleProblem::Metadata, "metadata"),
            (BundleProblem::Executable, "executable"),
            (BundleProblem::Version, "version"),
        ] {
            let entry = NativeSlicerEntry::from_discovery(
                "orca",
                NativeDiscovery::InvalidBundle {
                    path: PathBuf::from("/secret/OrcaSlicer.app"),
                    reason,
                },
            );
            let encoded = serde_json::to_value(&entry).unwrap();
            assert_eq!(
                encoded,
                json!({
                    "kind": "orca",
                    "state": "invalid_bundle",
                    "problem": label,
                })
            );
            assert!(!encoded.to_string().contains("/secret/"));
        }
    }

    #[test]
    fn ticket_t_44_discovery_reports_macos_and_native_platform_results() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let apps = temp.path().join("Applications");
        let roots = NativeRoots {
            home_dir: home.clone(),
            system_applications: apps.clone(),
        };
        write_bundle(&apps, "OrcaSlicer.app", "OrcaSlicer", "2.3.1");
        let orca_config = home.join("Library/Application Support/OrcaSlicer");
        fs::create_dir_all(&orca_config).unwrap();
        write_bundle(&apps, "BambuStudio.app", "wrong-binary", "2.2.0");

        let report = discover_all_macos(&roots);
        assert_eq!(
            serde_json::to_value(&report).unwrap(),
            json!({
                "slicers": [
                    {
                        "kind": "orca",
                        "state": "installed",
                        "version": "2.3.1",
                        "config_dir": orca_config.display().to_string(),
                    },
                    {
                        "kind": "bambu",
                        "state": "invalid_bundle",
                        "problem": "executable",
                    }
                ]
            })
        );

        let default_report = DefaultDiscoveryHandoff.discover_native();
        assert_eq!(
            serde_json::to_value(&default_report).unwrap(),
            json!({
                "slicers": [
                    {"kind": "orca", "state": "unsupported"},
                    {"kind": "bambu", "state": "unsupported"},
                ]
            })
        );

        let native = discover_all_native(&roots);
        #[cfg(not(target_os = "macos"))]
        assert_eq!(native, default_report);
        #[cfg(target_os = "macos")]
        assert_eq!(native, report);
    }
}
