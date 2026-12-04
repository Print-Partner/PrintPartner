//! Unix private channel: a Unix socket the child listens on.

use std::path::{Path, PathBuf};

/// Environment names the child inherits from the core.
pub(crate) const INHERITED_ENV: &[&str] = &["PATH", "HOME", "TMPDIR", "LANG", "LC_ALL", "TZ"];

/// `--import` takes an absolute Unix path.
pub(crate) fn import_specifier(path: &Path) -> std::io::Result<std::ffi::OsString> {
    Ok(path.into())
}

/// `<runtime_dir>/<generation>.sock`. The child binds it and makes it 0600
/// inside the private runtime directory.
pub(crate) struct Channel {
    path: PathBuf,
}

pub(crate) type Stream = tokio::net::UnixStream;

impl Channel {
    pub(crate) fn bind(runtime_dir: &Path, generation: &str) -> std::io::Result<Self> {
        Ok(Self::unbound(
            runtime_dir.join(format!("{}.sock", &generation[..12])),
        ))
    }

    pub(crate) fn unbound(path: PathBuf) -> Self {
        Self { path }
    }

    /// The address the child receives as `socket_path`.
    pub(crate) fn name(&self) -> &Path {
        &self.path
    }

    pub(crate) async fn connect(&self) -> std::io::Result<Stream> {
        Stream::connect(&self.path).await
    }

    pub(crate) async fn close(&self) -> std::io::Result<()> {
        match tokio::fs::remove_file(&self.path).await {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }
}

/// A test child's end of the channel: it binds `<dir>/node.sock` and accepts
/// the connections the core dials, as Node does.
pub(crate) struct FakeChild(tokio::net::UnixListener);

pub(crate) type FakeStream = Stream;

pub(crate) fn fake_channel(dir: &Path) -> std::io::Result<(Channel, FakeChild)> {
    let path = dir.join("node.sock");
    let listener = tokio::net::UnixListener::bind(&path)?;
    Ok((Channel::unbound(path), FakeChild(listener)))
}

impl FakeChild {
    pub(crate) async fn accept(&mut self) -> std::io::Result<FakeStream> {
        Ok(self.0.accept().await?.0)
    }
}
