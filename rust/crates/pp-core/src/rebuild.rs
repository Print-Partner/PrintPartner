/// Whether this build compiled the Rust product runtime. GRE-2204 retired the
/// `PP_DESKTOP_REBUILD` runtime switch: a `desktop_rebuild` build always runs it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DesktopRebuild(bool);

impl DesktopRebuild {
    /// The setting for this build: on, because `desktop_rebuild` is compiled
    /// in. No environment variable is read.
    #[cfg(feature = "desktop_rebuild")]
    pub fn from_build() -> Self {
        Self(true)
    }

    /// The setting for this build: off, because `desktop_rebuild` is not
    /// compiled in.
    #[cfg(not(feature = "desktop_rebuild"))]
    pub fn from_build() -> Self {
        Self(false)
    }

    pub fn enabled(self) -> bool {
        self.0
    }

    /// Test-only off/on setting. Only exactly `1` or `true` turn it on, and only
    /// when compiled with `desktop_rebuild`. Production code uses
    /// [`DesktopRebuild::from_build`].
    pub fn from_value(value: Option<&str>) -> Self {
        Self(cfg!(feature = "desktop_rebuild") && matches!(value, Some("1" | "true")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_setting_ignores_the_retired_environment_switch() {
        for value in [None, Some("0"), Some("false"), Some("1"), Some("invalid")] {
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command.args([
                "--ignored",
                "--exact",
                "rebuild::tests::read_build_setting_in_child",
            ]);
            command.env_remove("PP_DESKTOP_REBUILD");
            if let Some(value) = value {
                command.env("PP_DESKTOP_REBUILD", value);
            }
            let output = command.output().unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
            assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        }
    }

    #[test]
    #[ignore = "runs in an isolated subprocess with explicit environment"]
    fn read_build_setting_in_child() {
        assert_eq!(
            DesktopRebuild::from_build(),
            DesktopRebuild::from_value(Some("1"))
        );
    }

    #[test]
    fn test_values_other_than_one_or_true_are_off() {
        assert!(!DesktopRebuild::default().enabled());
        for value in [
            None,
            Some(""),
            Some("0"),
            Some("false"),
            Some("TRUE"),
            Some("yes"),
        ] {
            assert!(!DesktopRebuild::from_value(value).enabled(), "{value:?}");
        }
        for value in ["1", "true"] {
            assert_eq!(
                DesktopRebuild::from_value(Some(value)),
                DesktopRebuild::from_build()
            );
        }
    }
}
