//! Rust-only startup admission: the ownership marker decision runs first.
//!
//! [`admit`] opens the storage writer, which takes the directory lease and
//! applies the marker decision (`pp_storage::ownership_marker`) before any
//! schema write. Only an accepted directory reaches the release check
//! (`crate::rust_release::snapshot_rust_only_release`).
//! A refused directory does not reach it and stays as it was. A failure after
//! the marker decision shuts the writer down, which releases the lease; the
//! marker and schema stay, because Rust now owns the directory.

use anyhow::{Context, Result};
use pp_storage::WriterOwner;
use std::path::{Path, PathBuf};

mod backup_source;
#[cfg(test)]
mod tests;

pub(crate) use backup_source::backup_source;

/// An accepted directory after every startup step ran.
pub(crate) struct Admitted<V> {
    pub(crate) writer: WriterOwner,
    pub(crate) verified: V,
}

/// Run the Rust-only startup steps against `data_dir` in this order:
///
/// 1. `open_writer`: lease, marker decision, then schema. A refusal returns
///    here.
/// 2. `verify`: the release check.
///
/// `open_writer` and `verify` are parameters so tests can apply an explicit
/// marker gate and skip the measured release.
pub(crate) async fn admit<V: Send + 'static>(
    data_dir: PathBuf,
    open_writer: impl FnOnce(&Path) -> Result<WriterOwner> + Send + 'static,
    verify: impl FnOnce() -> Result<V> + Send + 'static,
) -> Result<Admitted<V>> {
    let writer = tokio::task::spawn_blocking(move || open_writer(&data_dir))
        .await
        .context("Storage open task failed")??;
    // Everything below runs only on a directory the marker decision accepted.
    match tokio::task::spawn_blocking(verify)
        .await
        .context("Release verification task failed")
        .and_then(|result| result)
    {
        Ok(verified) => Ok(Admitted { writer, verified }),
        Err(error) => {
            release(writer).await;
            Err(error)
        }
    }
}

/// Shut a writer down after a failed startup step. A failed shutdown keeps the
/// lease until process exit (`WriterOwner::shutdown`), so no other writer can
/// open the directory meanwhile.
async fn release(writer: WriterOwner) {
    match tokio::task::spawn_blocking(move || writer.shutdown()).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            tracing::warn!(error = %error, "rust_startup_writer_release_failed");
        }
        Err(error) => {
            tracing::warn!(error = %error, "rust_startup_writer_release_task_failed");
        }
    }
}

/// The replacement build's own path components below the bundle's web root.
const REPLACEMENT_COMPONENTS: [&str; 3] = ["apps", "ui", "dist"];
/// How many leading components (`apps`) belong to the install location.
const SHARED_COMPONENTS: usize = 1;

/// The replacement UI the release serves; it is the only UI, so it must be
/// installed. `apps/ui` and `apps/ui/dist` must each be a real directory: a
/// link at either, dangling or not, refuses startup. `apps` and the web root
/// with its ancestors are the install location the launcher resolved; they are
/// not checked here, and release verification canonicalizes through them.
pub(crate) fn replacement_assets(bundle: &crate::VerifiedBundle) -> Result<PathBuf> {
    let mut replacement = bundle.web_root.clone();
    for (index, component) in REPLACEMENT_COMPONENTS.into_iter().enumerate() {
        replacement.push(component);
        match std::fs::symlink_metadata(&replacement) {
            Ok(metadata) => anyhow::ensure!(
                index < SHARED_COMPONENTS || !metadata.is_symlink(),
                "Release inventory contains a symlink"
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                anyhow::bail!("Replacement UI bundle missing")
            }
            Err(error) => return Err(error.into()),
        }
    }
    replacement
        .canonicalize()
        .context("React assets unavailable")
}
