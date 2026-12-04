//! Windows private channel: a named pipe that the core creates as the first
//! instance, with a DACL that grants only the current user and
//! `PIPE_REJECT_REMOTE_CLIENTS`; the child dials in.

use pp_os::windows_security::{CurrentUser, PrivateDescriptor};
use std::{
    os::windows::io::AsRawHandle,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_BROKEN_PIPE, ERROR_NO_DATA, ERROR_PIPE_BUSY, ERROR_PIPE_NOT_CONNECTED, HANDLE,
    },
    Security::SECURITY_ATTRIBUTES,
    System::Pipes::PeekNamedPipe,
};

/// Environment names the child inherits from the core. Node needs
/// `SystemRoot` to start its networking and crypto.
pub(crate) const INHERITED_ENV: &[&str] = &[
    "PATH",
    "SystemRoot",
    "TEMP",
    "TMP",
    "USERPROFILE",
    "LOCALAPPDATA",
    "APPDATA",
    "TZ",
];

/// `--import` takes a URL on Windows: Node reads `C:\…` as a URL with the
/// scheme `c:` and refuses it.
pub(crate) fn import_specifier(path: &Path) -> std::io::Result<std::ffi::OsString> {
    url::Url::from_file_path(pp_os::display_path(path))
        .map(|url| url.as_str().into())
        .map_err(|()| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Preload path is not a file URL",
            )
        })
}

/// `\\.\pipe\printpartner-compat-<generation>`. The core always holds one
/// listening instance; each connect takes it and creates the next.
pub(crate) struct Channel {
    name: PathBuf,
    descriptor: Option<PrivateDescriptor>,
    listener: tokio::sync::Mutex<Option<NamedPipeServer>>,
}

pub(crate) type Stream = NamedPipeServer;

/// How long a request waits for the child's queued dial.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

fn create_instance(
    name: &Path,
    first: bool,
    descriptor: &PrivateDescriptor,
) -> std::io::Result<NamedPipeServer> {
    let mut attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.as_ptr(),
        bInheritHandle: 0,
    };
    unsafe {
        ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(
                name,
                (&mut attributes as *mut SECURITY_ATTRIBUTES).cast(),
            )
    }
}

/// Whether the client of a connected instance is still attached: peeking a
/// pipe whose client closed fails with a broken or disconnected pipe.
fn client_attached(server: &NamedPipeServer) -> std::io::Result<bool> {
    let mut available = 0;
    let peeked = unsafe {
        PeekNamedPipe(
            server.as_raw_handle() as HANDLE,
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            &mut available,
            std::ptr::null_mut(),
        )
    };
    if peeked != 0 {
        return Ok(true);
    }
    let error = std::io::Error::last_os_error();
    match error.raw_os_error().map(|code| code as u32) {
        Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA) => Ok(false),
        _ => Err(error),
    }
}

impl Channel {
    pub(crate) fn bind(_runtime_dir: &Path, generation: &str) -> std::io::Result<Self> {
        let name = PathBuf::from(format!(r"\\.\pipe\printpartner-compat-{generation}"));
        let descriptor = CurrentUser::query()?.private_descriptor(false)?;
        let listener = create_instance(&name, true, &descriptor)?;
        Ok(Self {
            name,
            descriptor: Some(descriptor),
            listener: tokio::sync::Mutex::new(Some(listener)),
        })
    }

    /// No pipe exists; every connect fails.
    pub(crate) fn unbound(name: PathBuf) -> Self {
        Self {
            name,
            descriptor: None,
            listener: tokio::sync::Mutex::new(None),
        }
    }

    /// The address the child receives as `socket_path` and dials.
    pub(crate) fn name(&self) -> &Path {
        &self.name
    }

    /// Take the connection the child dialed into the listening instance and
    /// create the next instance. A dial that closed before it was taken leaves
    /// the instance dead, and `ConnectNamedPipe`'s `ERROR_NO_DATA` reaches here
    /// as a success, so [`client_attached`] checks the client is still there; a
    /// dead instance is replaced and the wait goes on for the child's redial. A
    /// client that closes right after that check fails this one request. The
    /// child keeps a dial queued, so a wait past [`CONNECT_TIMEOUT`] means it
    /// stopped dialing and fails the request instead of holding it forever. If
    /// the next instance cannot be created, the connected one is still returned
    /// and later connects fail.
    pub(crate) async fn connect(&self) -> std::io::Result<Stream> {
        let mut listener = self.listener.lock().await;
        let Some(descriptor) = self.descriptor.as_ref() else {
            return Err(std::io::Error::from(std::io::ErrorKind::NotFound));
        };
        tokio::time::timeout(CONNECT_TIMEOUT, async {
            loop {
                let server = listener
                    .as_ref()
                    .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))?;
                if server.connect().await.is_ok() && client_attached(server)? {
                    return Ok::<(), std::io::Error>(());
                }
                listener.replace(create_instance(&self.name, false, descriptor)?);
            }
        })
        .await
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::TimedOut))??;
        let connected = match create_instance(&self.name, false, descriptor) {
            Ok(next) => listener.replace(next),
            Err(_) => listener.take(),
        };
        connected.ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))
    }

    pub(crate) async fn close(&self) -> std::io::Result<()> {
        self.listener.lock().await.take();
        Ok(())
    }
}

/// A test child's end of the channel. Like Node, it keeps one dial queued:
/// each accept opens the core's listening instance, waiting while the core
/// still holds the previous dial there.
pub(crate) struct FakeChild(PathBuf);

pub(crate) type FakeStream = NamedPipeClient;

pub(crate) fn fake_channel(dir: &Path) -> std::io::Result<(Channel, FakeChild)> {
    let channel = Channel::bind(dir, &hex::encode(rand::random::<[u8; 16]>()))?;
    let name = channel.name().to_path_buf();
    Ok((channel, FakeChild(name)))
}

impl FakeChild {
    pub(crate) async fn accept(&mut self) -> std::io::Result<FakeStream> {
        loop {
            match ClientOptions::new().open(&self.0) {
                Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                result => return result,
            }
        }
    }
}
