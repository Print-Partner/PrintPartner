//! Release verification for Rust-only starts (`desktop_rebuild`).
//!
//! Verifies the embedded bundle identity, the selected frontend inventory, and
//! the shipped community manifests without requiring Node, the Node backend,
//! workspace packages, or `node_modules`.

use anyhow::{Context, Result, ensure};
pub use pp_gateway::{AssetSnapshot, MAX_REPLACEMENT_DOCUMENT_BYTES, REPLACEMENT_DOCUMENT};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::Read,
    path::{Component, Path, PathBuf},
    sync::Arc,
};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct Bundle {
    pub node: PathBuf,
    pub entry: PathBuf,
    pub web_root: PathBuf,
    pub runtime_version: String,
    pub commit: String,
}

impl Bundle {
    /// The shipped community manifests, staged under `web_root/dist/manifests`
    /// from canonical `manifests/` rather than `apps/server`.
    pub fn community_manifests_dir(&self) -> Option<PathBuf> {
        // ast-grep-ignore: no-writer-family-literal -- Shipped community manifests, read only; Rust never writes them.
        Some(self.web_root.join("dist").join("manifests"))
    }
}

#[derive(Deserialize)]
struct RustReleaseManifest {
    schema: u8,
    runtime_version: String,
    commit: String,
    frontend: BTreeMap<String, String>,
    #[serde(default)]
    replacement_frontend: BTreeMap<String, String>,
    #[serde(default)]
    community_manifests: BTreeMap<String, String>,
}

fn manifest() -> Result<RustReleaseManifest> {
    let release: RustReleaseManifest = serde_json::from_slice(include_bytes!(concat!(
        env!("OUT_DIR"),
        "/bundle-manifest.json"
    )))?;
    ensure!(release.schema == 1, "Unsupported release inventory");
    Ok(release)
}

fn measure(path: &Path) -> Result<String> {
    let mut file = File::open(path).context("Release artifact missing")?;
    let mut hasher = Sha256::new();
    let mut buffer = [0; 65536];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// The manifest's name for `path` under `root`: its components joined with
/// `/` on every platform.
fn inventory_key(path: &Path, root: &Path) -> Result<String> {
    Ok(path
        .strip_prefix(root)?
        .iter()
        .map(|part| part.to_string_lossy())
        .collect::<Vec<_>>()
        .join("/"))
}

fn verify_files(
    root: &Path,
    expected: &BTreeMap<String, String>,
    exact: bool,
    stop: &CancellationToken,
) -> Result<()> {
    let root = file_inventory_root(root, expected, exact, stop)?;

    let entries: Vec<_> = expected.iter().collect();
    let workers = std::thread::available_parallelism().map_or(1, |count| count.get().min(8));
    std::thread::scope(|scope| {
        let handles: Vec<_> = entries
            .chunks(entries.len().div_ceil(workers))
            .map(|chunk| scope.spawn(|| verify_chunk(&root, chunk, stop)))
            .collect();
        handles.into_iter().try_for_each(|handle| {
            handle
                .join()
                .map_err(|_| anyhow::anyhow!("Release verification worker panicked"))?
        })
    })
}

fn file_inventory_root(
    root: &Path,
    expected: &BTreeMap<String, String>,
    exact: bool,
    stop: &CancellationToken,
) -> Result<PathBuf> {
    let root = root.canonicalize().context("Release root missing")?;
    ensure!(
        !expected.is_empty(),
        "Release inventory empty; rebuild the desktop manifest with just ci --only web-assets"
    );
    if exact {
        let mut actual = BTreeSet::new();
        let mut pending = vec![root.clone()];
        while let Some(directory) = pending.pop() {
            ensure!(!stop.is_cancelled(), "Release verification cancelled");
            for entry in std::fs::read_dir(directory)? {
                let entry = entry?;
                ensure!(
                    !entry.file_type()?.is_symlink(),
                    "Release inventory contains a symlink"
                );
                if entry.file_type()?.is_dir() {
                    pending.push(entry.path());
                } else {
                    actual.insert(inventory_key(&entry.path(), &root)?);
                }
            }
        }
        ensure!(
            actual == expected.keys().cloned().collect(),
            "Release file inventory mismatch"
        );
    }

    Ok(root)
}

fn verify_chunk(
    root: &Path,
    entries: &[(&String, &String)],
    stop: &CancellationToken,
) -> Result<()> {
    for (relative, digest) in entries {
        ensure!(!stop.is_cancelled(), "Release verification cancelled");
        let path = root
            .join(relative)
            .canonicalize()
            .context("Release artifact missing")?;
        ensure!(path.starts_with(root), "Release artifact escaped root");
        ensure!(
            measure(&path)? == **digest,
            "Release artifact content mismatch"
        );
    }
    Ok(())
}

/// Ensure every inventory key is a normalized relative path that cannot escape its root.
fn ensure_relative_inventory_keys(entries: &BTreeMap<String, String>) -> Result<()> {
    for key in entries.keys() {
        ensure!(
            !key.is_empty()
                && Path::new(key)
                    .components()
                    .all(|part| matches!(part, Component::Normal(_))),
            "Release artifact escaped root"
        );
    }
    Ok(())
}

/// The release check for a Rust-only start, which runs no Node child. It checks
/// the embedded identity, the selected frontend (exact inventory) and the
/// community manifests Rust reads (exact inventory, when the release has any).
/// It does not measure the Node executable, the Node backend, the workspace
/// packages or `node_modules`, so they may be absent: the Docker image ships
/// none of them.
pub fn verify_rust_only_release(bundle: &Bundle, assets: &Path) -> Result<()> {
    verify_rust_only_with(&manifest()?, bundle, assets, &CancellationToken::new())
}

/// Read and verify the replacement inventory once; serving must use these bytes.
pub fn snapshot_rust_only_release(bundle: &Bundle, assets: &Path) -> Result<AssetSnapshot> {
    snapshot_rust_only_with(&manifest()?, bundle, assets, &CancellationToken::new())
}

/// Whether the embedded manifest measures a replacement UI: it does when
/// `web/apps/ui/dist` was built before the manifest was written.
pub fn release_measures_replacement() -> Result<bool> {
    Ok(!manifest()?.replacement_frontend.is_empty())
}

/// Verify the legacy frontend when no replacement bundle is installed.
pub fn verify_rust_only_legacy_release(bundle: &Bundle, assets: &Path) -> Result<()> {
    let release = manifest()?;
    verify_rust_only_frontend_with(
        &release,
        bundle,
        assets,
        &release.frontend,
        &CancellationToken::new(),
    )
}

fn snapshot_rust_only_with(
    release: &RustReleaseManifest,
    bundle: &Bundle,
    assets: &Path,
    stop: &CancellationToken,
) -> Result<AssetSnapshot> {
    verify_rust_identity(release, bundle)?;
    ensure!(
        !std::fs::symlink_metadata(assets)
            .context("Release root missing")?
            .is_symlink(),
        "Release inventory contains a symlink"
    );
    ensure_relative_inventory_keys(&release.replacement_frontend)?;
    let root = file_inventory_root(assets, &release.replacement_frontend, true, stop)?;
    ensure!(
        release
            .replacement_frontend
            .contains_key(REPLACEMENT_DOCUMENT),
        "Replacement UI has no index.html"
    );
    let mut files = BTreeMap::new();
    for (key, digest) in &release.replacement_frontend {
        ensure!(!stop.is_cancelled(), "Release verification cancelled");
        let path = root
            .join(key)
            .canonicalize()
            .context("Release artifact missing")?;
        ensure!(path.starts_with(&root), "Release artifact escaped root");
        let bytes = std::fs::read(path)?;
        // Checked before the digest, so even a measured document this large
        // refuses startup here, before recovery or the listener bind.
        ensure!(
            key != REPLACEMENT_DOCUMENT || bytes.len() <= MAX_REPLACEMENT_DOCUMENT_BYTES,
            "Replacement UI index.html exceeds 1 MiB"
        );
        ensure!(
            hex::encode(Sha256::digest(&bytes)) == *digest,
            "Release artifact content mismatch"
        );
        files.insert(key.clone(), Arc::<[u8]>::from(bytes));
    }
    verify_community_files(release, bundle, stop)?;
    Ok(Arc::new(files))
}

fn verify_rust_only_with(
    release: &RustReleaseManifest,
    bundle: &Bundle,
    assets: &Path,
    stop: &CancellationToken,
) -> Result<()> {
    snapshot_rust_only_with(release, bundle, assets, stop).map(|_| ())
}

fn verify_rust_only_frontend_with(
    release: &RustReleaseManifest,
    bundle: &Bundle,
    assets: &Path,
    frontend: &BTreeMap<String, String>,
    stop: &CancellationToken,
) -> Result<()> {
    verify_rust_identity(release, bundle)?;
    verify_files(assets, frontend, true, stop)?;
    verify_community_files(release, bundle, stop)
}

fn verify_rust_identity(release: &RustReleaseManifest, bundle: &Bundle) -> Result<()> {
    ensure!(
        release.runtime_version == bundle.runtime_version && release.commit == bundle.commit,
        "Requested release differs from embedded identity"
    );
    Ok(())
}

fn verify_community_files(
    release: &RustReleaseManifest,
    bundle: &Bundle,
    stop: &CancellationToken,
) -> Result<()> {
    let directory = bundle
        .community_manifests_dir()
        .context("Missing community manifests root")?;
    match std::fs::symlink_metadata(&directory) {
        Ok(metadata) => ensure!(
            !metadata.is_symlink(),
            "Release inventory contains a symlink"
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    if release.community_manifests.is_empty() {
        // Rust reads this directory when it exists, so an unmeasured one must be empty.
        ensure!(
            !directory.try_exists()? || std::fs::read_dir(&directory)?.next().is_none(),
            "Release file inventory mismatch"
        );
    } else {
        ensure_relative_inventory_keys(&release.community_manifests)?;
        verify_files(&directory, &release.community_manifests, true, stop)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn symlink_file(target: &Path, link: &Path) {
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    #[cfg(unix)]
    fn symlink_dir(target: &Path, link: &Path) {
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    #[cfg(windows)]
    fn symlink_file(target: &Path, link: &Path) {
        std::os::windows::fs::symlink_file(target.components().collect::<PathBuf>(), link).unwrap();
    }

    #[cfg(windows)]
    fn symlink_dir(target: &Path, link: &Path) {
        std::os::windows::fs::symlink_dir(target.components().collect::<PathBuf>(), link).unwrap();
    }

    fn rust_only_fixture() -> (PathBuf, Bundle, RustReleaseManifest) {
        let root = std::env::temp_dir().join(format!(
            "pp-rust-only-{}",
            hex::encode(rand::random::<[u8; 8]>())
        ));
        let assets = root.join("web/apps/ui/dist");
        let bundle = Bundle {
            node: root.join("absent/node"),
            entry: root.join("web/apps/server/dist/current/desktop.js"),
            web_root: root.join("web"),
            runtime_version: "1.0.0-web".into(),
            commit: "abc".into(),
        };
        let manifests = bundle.community_manifests_dir().unwrap();
        std::fs::create_dir_all(assets.join("assets")).unwrap();
        std::fs::create_dir_all(&manifests).unwrap();
        std::fs::write(assets.join("index.html"), b"<!doctype html>").unwrap();
        std::fs::write(assets.join("assets/app.js"), b"export {};").unwrap();
        std::fs::write(manifests.join("registry-index.yaml"), b"entries: []\n").unwrap();
        let mut release: RustReleaseManifest = serde_json::from_value(serde_json::json!({
            "schema": 1,
            "runtime_version": "1.0.0-web",
            "commit": "abc",
            "node_sha256": "0".repeat(64),
            "frontend": {"legacy.html": "0".repeat(64)},
            "replacement_frontend": {
                "index.html": measure(&assets.join("index.html")).unwrap(),
                "assets/app.js": measure(&assets.join("assets/app.js")).unwrap(),
            },
            "community_manifests": {},
            "contracts": {"index.js": "0".repeat(64)},
            "domain": {"index.js": "0".repeat(64)},
            "metadata": {"package.json": "0".repeat(64)},
            "dependencies": {
                "web_path": "web",
                "roots": ["web/node_modules"],
                "files": {"web/node_modules/x.js": "0".repeat(64)},
                "links": {}
            },
        }))
        .unwrap();
        release.community_manifests.insert(
            "registry-index.yaml".into(),
            measure(&manifests.join("registry-index.yaml")).unwrap(),
        );
        (root, bundle, release)
    }

    #[test]
    fn rust_only_serves_only_the_measured_replacement_inventory() {
        let (root, bundle, mut release) = rust_only_fixture();
        let assets = root.join("web/apps/ui/dist");
        let stop = CancellationToken::new();
        verify_rust_only_with(&release, &bundle, &assets, &stop).unwrap();
        // The legacy inventory cannot authorize replacement bytes.
        std::mem::swap(&mut release.frontend, &mut release.replacement_frontend);
        assert!(verify_rust_only_with(&release, &bundle, &assets, &stop).is_err());
        release.replacement_frontend.clear();
        let error = verify_rust_only_with(&release, &bundle, &assets, &stop).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Release inventory empty; rebuild the desktop manifest with just ci --only web-assets"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A measured document over the limit, or none at all, refuses the
    /// release check itself, so startup stops before recovery and bind.
    #[test]
    fn replacement_snapshot_bounds_a_measured_document() {
        let (root, bundle, mut release) = rust_only_fixture();
        let assets = root.join("web/apps/ui/dist");
        let stop = CancellationToken::new();
        let document = assets.join(REPLACEMENT_DOCUMENT);
        let mut html = std::fs::read(&document).unwrap();
        html.resize(MAX_REPLACEMENT_DOCUMENT_BYTES, b' ');
        std::fs::write(&document, &html).unwrap();
        release
            .replacement_frontend
            .insert(REPLACEMENT_DOCUMENT.into(), measure(&document).unwrap());
        let snapshot = snapshot_rust_only_with(&release, &bundle, &assets, &stop).unwrap();
        assert_eq!(
            snapshot[REPLACEMENT_DOCUMENT].len(),
            MAX_REPLACEMENT_DOCUMENT_BYTES
        );

        html.push(b' ');
        std::fs::write(&document, &html).unwrap();
        release
            .replacement_frontend
            .insert(REPLACEMENT_DOCUMENT.into(), measure(&document).unwrap());
        let error = snapshot_rust_only_with(&release, &bundle, &assets, &stop).unwrap_err();
        assert_eq!(error.to_string(), "Replacement UI index.html exceeds 1 MiB");

        std::fs::remove_file(&document).unwrap();
        release.replacement_frontend.remove(REPLACEMENT_DOCUMENT);
        let error = snapshot_rust_only_with(&release, &bundle, &assets, &stop).unwrap_err();
        assert_eq!(error.to_string(), "Replacement UI has no index.html");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn replacement_inventory_refuses_a_missing_file() {
        let (root, bundle, release) = rust_only_fixture();
        let assets = root.join("web/apps/ui/dist");
        std::fs::remove_file(assets.join("assets/app.js")).unwrap();
        let error = verify_rust_only_with(&release, &bundle, &assets, &CancellationToken::new())
            .unwrap_err();
        assert_eq!(error.to_string(), "Release file inventory mismatch");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn replacement_inventory_refuses_a_symlink_to_measured_bytes() {
        let (root, bundle, release) = rust_only_fixture();
        let assets = root.join("web/apps/ui/dist");
        let target = root.join("measured.js");
        std::fs::rename(assets.join("assets/app.js"), &target).unwrap();
        symlink_file(&target, &assets.join("assets/app.js"));
        let error = verify_rust_only_with(&release, &bundle, &assets, &CancellationToken::new())
            .unwrap_err();
        assert_eq!(error.to_string(), "Release inventory contains a symlink");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn replacement_inventory_refuses_an_escaping_path() {
        let (root, bundle, mut release) = rust_only_fixture();
        let assets = root.join("web/apps/ui/dist");
        release
            .replacement_frontend
            .insert("../outside.js".into(), "0".repeat(64));
        let error = verify_rust_only_with(&release, &bundle, &assets, &CancellationToken::new())
            .unwrap_err();
        assert_eq!(error.to_string(), "Release artifact escaped root");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn replacement_inventory_refuses_a_symlinked_root() {
        let (root, bundle, release) = rust_only_fixture();
        let assets = root.join("web/apps/ui/dist");
        let alias = root.join("linked-dist");
        for target in [&assets, &root.join("missing-dist")] {
            symlink_dir(target, &alias);
            let error = verify_rust_only_with(&release, &bundle, &alias, &CancellationToken::new())
                .unwrap_err();
            assert_eq!(error.to_string(), "Release inventory contains a symlink");
            std::fs::remove_dir_all(&alias).unwrap();
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rust_only_release_needs_no_node_files() {
        let (root, bundle, release) = rust_only_fixture();
        let assets = root.join("web/apps/ui/dist");
        let stop = CancellationToken::new();
        // No Node executable, backend code, workspace packages or node_modules exist.
        verify_rust_only_with(&release, &bundle, &assets, &stop).unwrap();
        let refusal = |bundle: &Bundle| {
            verify_rust_only_with(&release, bundle, &assets, &stop)
                .unwrap_err()
                .to_string()
        };

        let mut other = bundle.clone();
        other.commit = "def".into();
        assert_eq!(
            refusal(&other),
            "Requested release differs from embedded identity"
        );
        std::fs::write(assets.join("assets/app.js"), b"changed").unwrap();
        assert_eq!(refusal(&bundle), "Release artifact content mismatch");
        std::fs::write(assets.join("assets/app.js"), b"export {};").unwrap();
        std::fs::write(assets.join("extra.js"), b"unmeasured").unwrap();
        assert_eq!(refusal(&bundle), "Release file inventory mismatch");
        std::fs::remove_file(assets.join("extra.js")).unwrap();

        let manifests = bundle.community_manifests_dir().unwrap();
        std::fs::write(manifests.join("registry-index.yaml"), b"changed").unwrap();
        assert_eq!(refusal(&bundle), "Release artifact content mismatch");
        std::fs::remove_dir_all(&manifests).unwrap();
        assert_eq!(refusal(&bundle), "Release root missing");

        // A release with no community manifests accepts no directory or an
        // empty one, and refuses unmeasured files there.
        let mut bare = release;
        bare.community_manifests.clear();
        verify_rust_only_with(&bare, &bundle, &assets, &stop).unwrap();
        std::fs::create_dir_all(&manifests).unwrap();
        verify_rust_only_with(&bare, &bundle, &assets, &stop).unwrap();
        std::fs::write(manifests.join("planted.yaml"), b"entries: []\n").unwrap();
        let error = verify_rust_only_with(&bare, &bundle, &assets, &stop).unwrap_err();
        assert_eq!(error.to_string(), "Release file inventory mismatch");
        std::fs::remove_dir_all(&manifests).unwrap();

        let target = root.join("outside-manifests");
        std::fs::create_dir_all(&target).unwrap();
        symlink_dir(&target, &manifests);
        let error = verify_rust_only_with(&bare, &bundle, &assets, &stop).unwrap_err();
        assert_eq!(error.to_string(), "Release inventory contains a symlink");
        std::fs::remove_dir_all(&manifests).unwrap();

        bare.community_manifests
            .insert("../outside.yaml".into(), "0".repeat(64));
        let error = verify_rust_only_with(&bare, &bundle, &assets, &stop).unwrap_err();
        assert_eq!(error.to_string(), "Release artifact escaped root");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn verify_rust_only_legacy_frontend_checks_legacy_inventory_and_community_manifests() {
        let (root, bundle, mut release) = rust_only_fixture();
        let legacy = root.join("web/apps/web/dist");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("legacy.html"), b"<!doctype html>legacy").unwrap();
        release.frontend = BTreeMap::from([(
            "legacy.html".into(),
            measure(&legacy.join("legacy.html")).unwrap(),
        )]);

        let stop = CancellationToken::new();
        verify_rust_only_frontend_with(&release, &bundle, &legacy, &release.frontend, &stop)
            .unwrap();

        std::fs::write(legacy.join("legacy.html"), b"tampered").unwrap();
        let error =
            verify_rust_only_frontend_with(&release, &bundle, &legacy, &release.frontend, &stop)
                .unwrap_err();
        assert_eq!(error.to_string(), "Release artifact content mismatch");

        std::fs::write(legacy.join("legacy.html"), b"<!doctype html>legacy").unwrap();
        std::fs::write(legacy.join("extra.js"), b"unmeasured").unwrap();
        let error =
            verify_rust_only_frontend_with(&release, &bundle, &legacy, &release.frontend, &stop)
                .unwrap_err();
        assert_eq!(error.to_string(), "Release file inventory mismatch");

        std::fs::remove_file(legacy.join("extra.js")).unwrap();
        std::fs::remove_file(legacy.join("legacy.html")).unwrap();
        let error =
            verify_rust_only_frontend_with(&release, &bundle, &legacy, &release.frontend, &stop)
                .unwrap_err();
        assert_eq!(error.to_string(), "Release file inventory mismatch");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rust_only_verification_stops_when_cancelled() {
        let (root, bundle, mut release) = rust_only_fixture();
        let assets = root.join("web/apps/ui/dist");
        let legacy = root.join("web/apps/web/dist");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("legacy.html"), b"<!doctype html>legacy").unwrap();
        release.frontend = BTreeMap::from([(
            "legacy.html".into(),
            measure(&legacy.join("legacy.html")).unwrap(),
        )]);

        let stop = CancellationToken::new();
        stop.cancel();
        let snapshot_error =
            snapshot_rust_only_with(&release, &bundle, &assets, &stop).unwrap_err();
        assert_eq!(snapshot_error.to_string(), "Release verification cancelled");

        let legacy_error =
            verify_rust_only_frontend_with(&release, &bundle, &legacy, &release.frontend, &stop)
                .unwrap_err();
        assert_eq!(legacy_error.to_string(), "Release verification cancelled");
        std::fs::remove_dir_all(root).unwrap();
    }
}
