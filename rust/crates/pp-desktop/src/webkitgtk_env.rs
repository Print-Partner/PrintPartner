//! Linux WebKitGTK startup environment defaults (GRE-1112, GTK-01).
//!
//! WebKitGTK's DMABUF renderer fails or blanks on several Linux GPU driver and
//! compositor combinations. The Linux shell defaults `WEBKIT_DISABLE_DMABUF_RENDERER=1` before spawning worker
//! threads or initializing GTK/WebKitGTK, only when the user has not already
//! set that variable, and records a redacted log event when it does.

use std::ffi::OsStr;

/// Environment variable that disables WebKitGTK's DMABUF renderer.
pub const DMABUF_RENDERER_ENV: &str = "WEBKIT_DISABLE_DMABUF_RENDERER";

/// Value the shell sets when the user did not set [`DMABUF_RENDERER_ENV`].
pub const DMABUF_RENDERER_DISABLED_VALUE: &str = "1";

/// Outcome of the WebKitGTK startup environment check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebKitGtkEnvOutcome {
    /// Linux + variable unset: set `WEBKIT_DISABLE_DMABUF_RENDERER=1`.
    AppliedDefault,
    /// Linux + variable already present in the environment: left untouched.
    PreservedUserValue,
    /// Non-Linux platform: left untouched.
    SkippedNonLinux,
}

/// Pure decision rule for [`apply_for_startup`].
pub fn decide(is_linux: bool, existing: Option<&OsStr>) -> WebKitGtkEnvOutcome {
    if !is_linux {
        return WebKitGtkEnvOutcome::SkippedNonLinux;
    }
    if existing.is_some() {
        return WebKitGtkEnvOutcome::PreservedUserValue;
    }
    WebKitGtkEnvOutcome::AppliedDefault
}

/// Apply the Linux WebKitGTK DMABUF default when the user has not set
/// `WEBKIT_DISABLE_DMABUF_RENDERER`.
///
/// Logs a redacted tracing event only when the shell sets the variable; user-set
/// values are never logged or overwritten.
///
/// # Safety
/// Call only during single-threaded process startup, before spawning any threads
/// (including the Tokio runtime) and before initializing GTK or WebKitGTK.
pub unsafe fn apply_for_startup() -> WebKitGtkEnvOutcome {
    let existing = std::env::var_os(DMABUF_RENDERER_ENV);
    let outcome = decide(cfg!(target_os = "linux"), existing.as_deref());
    if outcome == WebKitGtkEnvOutcome::AppliedDefault {
        // SAFETY: the caller guarantees no other threads are running yet.
        unsafe {
            std::env::set_var(DMABUF_RENDERER_ENV, DMABUF_RENDERER_DISABLED_VALUE);
        }
        tracing::info!(
            env = DMABUF_RENDERER_ENV,
            value = DMABUF_RENDERER_DISABLED_VALUE,
            source = "shell_default",
            "webkitgtk_env_applied"
        );
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::path::Path;

    fn run_child(case: &str, dmabuf_env: Option<&OsStr>) {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command.args([
            "--ignored",
            "--exact",
            "webkitgtk_env::tests::webkitgtk_env_child_runner",
            "--nocapture",
            "--test-threads=1",
        ]);
        command.env_remove(DMABUF_RENDERER_ENV);
        command.env("PP_WEBKITGTK_ENV_CASE", case);
        if let Some(value) = dmabuf_env {
            command.env(DMABUF_RENDERER_ENV, value);
        }
        let output = command.output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stdout}\n{stderr}");
        assert!(stdout.contains("running 1 test\n"), "{stdout}");
        assert!(stdout.contains("1 passed; 0 failed"), "{stdout}");
    }

    fn read_core_log(data_dir: &Path) -> String {
        let path = data_dir.join("logs").join("core.log");
        std::fs::read_to_string(path).unwrap_or_default()
    }

    #[cfg(unix)]
    fn private_temp_dir() -> tempfile::TempDir {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }

    #[cfg(not(unix))]
    fn private_temp_dir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn webkitgtk_env_decision_table() {
        assert_eq!(decide(false, None), WebKitGtkEnvOutcome::SkippedNonLinux);
        assert_eq!(decide(true, None), WebKitGtkEnvOutcome::AppliedDefault);
        for existing in ["0", "1", "", "custom"] {
            assert_eq!(
                decide(true, Some(OsStr::new(existing))),
                WebKitGtkEnvOutcome::PreservedUserValue,
                "existing={existing:?}"
            );
        }
    }

    #[test]
    fn webkitgtk_env_sets_default_when_unset_and_logs_redacted() {
        run_child("unset", None);
    }

    #[test]
    fn webkitgtk_env_preserves_user_value_and_redacts_secrets() {
        for (case, value) in [
            ("user-zero", "0"),
            ("user-one", "1"),
            ("user-empty", ""),
            ("user-canary", "Bearer canary_secret_gtk01_value"),
        ] {
            run_child(case, Some(OsStr::new(value)));
        }
    }

    #[test]
    #[ignore = "runs in an isolated single-threaded subprocess with explicit environment"]
    fn webkitgtk_env_child_runner() {
        let case = std::env::var("PP_WEBKITGTK_ENV_CASE").unwrap();
        let core_log = pp_core::CoreLog::buffered();
        assert!(core_log.install());

        // SAFETY: this child test runs with --test-threads=1 before spawning threads.
        let outcome = unsafe { apply_for_startup() };

        let data = private_temp_dir();
        core_log.attach(data.path()).unwrap();
        let log_text = read_core_log(data.path());
        let env_after = std::env::var_os(DMABUF_RENDERER_ENV);
        let active = cfg!(target_os = "linux");

        match case.as_str() {
            "unset" if active => {
                assert_eq!(outcome, WebKitGtkEnvOutcome::AppliedDefault);
                assert_eq!(env_after, Some(OsString::from("1")));
                let rows: Vec<serde_json::Value> = log_text
                    .lines()
                    .filter(|line| !line.trim().is_empty())
                    .map(|line| serde_json::from_str(line).unwrap())
                    .collect();
                let applied = rows
                    .iter()
                    .find(|row| row["message"] == "webkitgtk_env_applied")
                    .expect("expected redacted webkitgtk_env_applied row in core.log");
                assert_eq!(applied["env"], DMABUF_RENDERER_ENV);
                assert_eq!(applied["value"], DMABUF_RENDERER_DISABLED_VALUE);
                assert_eq!(applied["source"], "shell_default");
                assert_eq!(applied["level"], 30);
            }
            "unset" => {
                assert_eq!(outcome, WebKitGtkEnvOutcome::SkippedNonLinux);
                assert_eq!(env_after, None);
                assert!(!log_text.contains("webkitgtk_env_applied"));
            }
            "user-zero" | "user-one" | "user-empty" | "user-canary" => {
                let expected_value = match case.as_str() {
                    "user-zero" => "0",
                    "user-one" => "1",
                    "user-empty" => "",
                    "user-canary" => "Bearer canary_secret_gtk01_value",
                    _ => unreachable!(),
                };
                let expected_outcome = if cfg!(target_os = "linux") {
                    WebKitGtkEnvOutcome::PreservedUserValue
                } else {
                    WebKitGtkEnvOutcome::SkippedNonLinux
                };
                assert_eq!(outcome, expected_outcome);
                assert_eq!(env_after, Some(OsString::from(expected_value)));
                assert!(!log_text.contains("webkitgtk_env_applied"));
                assert!(!log_text.contains("canary_secret_gtk01_value"));
            }
            other => panic!("unknown case: {other}"),
        }
    }
}
