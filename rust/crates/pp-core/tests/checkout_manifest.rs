//! Run the real build script in small, dependency-free workspaces with a shared target.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    time::{Duration, SystemTime},
};

const MANIFEST: &str = "rust/bundle-manifest.json";
const STAGED: &str = "rust/staged.json";

fn checkout(root: &Path, name: &str) -> PathBuf {
    let dir = root.join(name);
    let package = dir.join("rust/crates/pp-core");
    fs::create_dir_all(package.join("src")).unwrap();
    fs::write(
        dir.join("rust/Cargo.toml"),
        "[workspace]\nmembers = [\"crates/pp-core\"]\nresolver = \"3\"\n",
    )
    .unwrap();
    fs::write(
        package.join("Cargo.toml"),
        "[package]\nname = \"pp-core\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(package.join("build.rs"), include_bytes!("../build.rs")).unwrap();
    fs::write(
        package.join("src/lib.rs"),
        r#"pub const RELEASE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/bundle-manifest.json"));"#,
    ).unwrap();

    let web = dir.join("web");
    fs::create_dir_all(web.join("apps/ui/dist")).unwrap();
    fs::write(web.join("package.json"), r#"{"version":"1.0.0"}"#).unwrap();
    fs::write(web.join("apps/ui/dist/index.html"), name).unwrap();
    let result = Command::new(if cfg!(windows) { "python" } else { "python3" })
        .args(["-B", "../../scripts/build-desktop-manifest.py", "--web"])
        .arg(web)
        .arg("--output")
        .arg(dir.join(MANIFEST))
        .arg("--commit")
        .arg(name.repeat(40))
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    dir
}

fn check(dir: &Path, staged: Option<&Path>) -> Output {
    let shared = dir.parent().unwrap();
    let mut command = Command::new(env!("CARGO"));
    command
        .current_dir(shared)
        .env("CARGO_HOME", shared.join("cargo-home"))
        .env("CARGO_TARGET_DIR", shared.join("target"))
        .env("CARGO_BUILD_BUILD_DIR", shared.join("target"))
        .env("RUSTC_WRAPPER", "")
        .env("RUSTC_WORKSPACE_WRAPPER", "")
        .env_remove("PP_DESKTOP_RELEASE_MANIFEST")
        .args([
            "check",
            "-vv",
            "--color",
            "never",
            "--offline",
            "-p",
            "pp-core",
            "--message-format=json",
            "--manifest-path",
        ])
        .arg(dir.join("rust/Cargo.toml"));
    if let Some(path) = staged {
        command.env("PP_DESKTOP_RELEASE_MANIFEST", path);
    }
    command.output().unwrap()
}

fn copied(dir: &Path, staged: Option<&Path>) -> PathBuf {
    let result = check(dir, staged);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    // Cargo -vv prints build script directives alongside the JSON messages.
    let stdout = std::str::from_utf8(&result.stdout).unwrap();
    let message = stdout
        .lines()
        .filter(|line| line.starts_with('{'))
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .find(|message| message["reason"] == "build-script-executed")
        .unwrap();
    let out = PathBuf::from(message["out_dir"].as_str().unwrap());
    let input = staged.unwrap_or(Path::new("../../bundle-manifest.json"));
    let expected = dir.join("rust/crates/pp-core").join(input);
    let (_, watch) = stdout
        .lines()
        .find_map(|line| line.split_once("cargo:rerun-if-changed="))
        .expect("Cargo must run the build script and watch the selected manifest");
    let watch = Path::new(watch);
    assert!(watch.is_absolute() && watch.ends_with(input), "{watch:?}");
    assert_eq!(
        watch.canonicalize().unwrap(),
        expected.canonicalize().unwrap()
    );
    assert_eq!(
        fs::read(out.join("bundle-manifest.json")).unwrap(),
        fs::read(expected).unwrap()
    );
    out
}

fn refused(dir: &Path, staged: Option<&Path>) {
    let result = check(dir, staged);
    let diagnostic = String::from_utf8_lossy(&result.stderr);
    assert!(!result.status.success());
    assert!(
        diagnostic.contains("Generate the measured desktop manifest before building Rust"),
        "{diagnostic}"
    );
}

fn set_modified(file: &Path, time: SystemTime) {
    fs::File::options()
        .write(true)
        .open(file)
        .unwrap()
        .set_modified(time)
        .unwrap();
}

#[test]
fn shared_target_tracks_older_checkouts_and_manifest_overrides() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("rust-toolchain.toml"),
        include_bytes!("../../../../rust-toolchain.toml"),
    )
    .unwrap();
    let first = checkout(root.path(), "a");
    let second = checkout(root.path(), "b");
    fs::copy(second.join(MANIFEST), first.join(STAGED)).unwrap();
    fs::copy(first.join(MANIFEST), second.join(STAGED)).unwrap();
    // Both sets of inputs predate the first build, even on coarse filesystems.
    for (dir, time) in [(&first, 1_000_000_000), (&second, 1_100_000_000)] {
        for name in [MANIFEST, STAGED] {
            set_modified(
                &dir.join(name),
                SystemTime::UNIX_EPOCH + Duration::from_secs(time),
            );
        }
    }
    let out = copied(&first, None);
    assert_eq!(copied(&second, None), out);
    assert_eq!(copied(&first, None), out);
    fs::remove_file(second.join(MANIFEST)).unwrap();
    refused(&second, None);

    let relative = Some(Path::new("../../staged.json"));
    assert_eq!(copied(&first, relative), out);
    assert_eq!(copied(&second, relative), out);
    assert_eq!(copied(&first, relative), out);
    let absolute = second.join(STAGED);
    assert_eq!(copied(&first, Some(&absolute)), out);
    fs::copy(first.join(STAGED), &absolute).unwrap();
    set_modified(&absolute, SystemTime::now() + Duration::from_secs(2));
    assert_eq!(copied(&first, Some(&absolute)), out);
    fs::remove_file(&absolute).unwrap();
    refused(&first, Some(&absolute));
}
