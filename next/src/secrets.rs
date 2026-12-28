use crate::{
    error::*,
    storage::{Store, hash},
};
#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub(crate) struct Secrets {
    path: PathBuf,
    desktop: bool,
}
impl Secrets {
    pub(crate) fn new(base: &Path) -> Result<Self> {
        let path = base.canonicalize()?.join("secrets");
        Ok(Self {
            path,
            desktop: false,
        })
    }
    fn directory(&self) -> Result<&Path> {
        let p = &self.path;
        let dir = &mut fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            dir.mode(0o700);
        }
        if !p.try_exists()? {
            dir.create(p)?
        }
        let meta = p.symlink_metadata()?;
        ensure(
            meta.is_dir() && p.canonicalize()? == *p,
            "Provide a private secrets directory.",
        )?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ensure(
                meta.permissions().mode() & 0o077 == 0,
                "Only the owner may access the secrets directory.",
            )?;
        }
        Ok(p)
    }
}

#[cfg(target_os = "linux")]
fn keychain_error() -> Error {
    Error::Conflict(
        "Unlock the desktop Secret Service and install secret-tool to use this connection.".into(),
    )
}
#[cfg(target_os = "linux")]
fn keychain(operation: &str, id: &str) -> Command {
    let mut cmd = Command::new("/usr/bin/secret-tool");
    cmd.arg(operation);
    if operation == "store" {
        cmd.arg("--label=Print Partner connection");
    }
    cmd.args(["application", "com.poitee.printpartner.next", "account", id])
        .stderr(Stdio::null());
    cmd
}
#[cfg(any(target_os = "macos", windows))]
fn vault_error() -> Error {
    Error::Conflict(
        "Unlock the system credential store and try saving this connection again.".into(),
    )
}
#[cfg(any(target_os = "macos", windows))]
fn native(id: &str) -> Result<keyring::Entry> {
    keyring::Entry::new("com.poitee.printpartner.next", id).map_err(|_| vault_error())
}
impl Store {
    pub fn desktop_secrets(&mut self) -> Result<()> {
        require(
            cfg!(any(target_os = "linux", target_os = "macos", windows)),
            "Desktop credentials require a supported operating system.",
        )?;
        self.secrets.desktop = true;
        Ok(())
    }
    fn connection_marker(&self, name: &str) -> Result<(String, Option<String>)> {
        let digest = hash(name.as_bytes());
        let kind = if self.secrets.desktop {
            "desktop"
        } else {
            "file"
        };
        let key = format!("connection/{kind}/{digest}");
        let mark = match self.private(&key)? {
            Some(m) => Some(m),
            None => self
                .private(&format!("connection/{digest}"))?
                .filter(|m| m.starts_with(&format!("{kind}/"))),
        };
        Ok((key, mark))
    }
    pub(crate) fn local_secret(&self, name: &str) -> Result<Option<String>> {
        let Some(marker) = self.connection_marker(name)?.1 else {
            return Ok(None);
        };
        let (kind, id) = marker.split_once('/').ok_or(Error::Interrupted)?;
        Uuid::parse_str(id).map_err(|_| Error::Interrupted)?;
        if kind == "desktop" {
            ensure(
                self.secrets.desktop,
                "Open desktop connections with the desktop host.",
            )?;
            #[cfg(any(target_os = "macos", windows))]
            return Ok(Some(native(id)?.get_password().map_err(|_| vault_error())?));
            #[cfg(target_os = "linux")]
            {
                let out = keychain("lookup", id)
                    .output()
                    .map_err(|_| keychain_error())?;
                ensure(
                    out.status.success(),
                    "Unable to read this connection from the desktop Secret Service.",
                )?;
                return Ok(Some(
                    String::from_utf8(out.stdout).map_err(|_| keychain_error())?,
                ));
            }
        }
        ensure(
            kind == "file" && !self.secrets.desktop,
            "Reconfigure this connection on the current host.",
        )?;
        let path = self.secrets.directory()?.join(id);
        let meta = path.symlink_metadata()?;
        ensure(
            meta.is_file() && meta.len() <= 1024 * 1024,
            "Unexpected connection file.",
        )?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ensure(
                meta.permissions().mode() & 0o077 == 0,
                "Only the owner may read the connection file.",
            )?;
        }
        Ok(Some(fs::read_to_string(path)?))
    }
    pub(crate) fn set_local_secret(&self, name: &str, value: &str) -> Result<()> {
        require(value.len() <= 1024 * 1024, "Connection details too long.")?;
        let (marker, current) = self.connection_marker(name)?;
        let kind = if self.secrets.desktop {
            "desktop"
        } else {
            "file"
        };
        let id = match current {
            Some(old) => {
                let id = old.strip_prefix(&format!("{kind}/")).ok_or_else(|| {
                    Error::Conflict("Set this connection from the original host.".into())
                })?;
                Uuid::parse_str(id).map_err(|_| Error::Interrupted)?
            }
            None => Uuid::new_v4(),
        }
        .to_string();
        if self.secrets.desktop {
            #[cfg(any(target_os = "macos", windows))]
            native(&id)?
                .set_password(value)
                .map_err(|_| vault_error())?;
            #[cfg(target_os = "linux")]
            {
                let mut child = keychain("store", &id)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .spawn()
                    .map_err(|_| keychain_error())?;
                let wrote = child
                    .stdin
                    .take()
                    .ok_or_else(keychain_error)?
                    .write_all(value.as_bytes());
                if !child.wait()?.success() || wrote.is_err() {
                    return Err(keychain_error());
                }
            }
        } else {
            let root = self.secrets.directory()?;
            let tmp = root.join(Uuid::new_v4().to_string());
            let mut opts = fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut f = opts.open(&tmp)?;
            f.write_all(value.as_bytes())?;
            f.sync_all()?;
            fs::rename(tmp, root.join(&id))?;
            #[cfg(unix)]
            fs::File::open(root)?.sync_all()?;
        }
        self.set_private(&marker, &format!("{kind}/{id}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hosts_only_resolve_their_own_connections() {
        let d = tempfile::tempdir().unwrap();
        let mut s = Store::open(d.path()).unwrap();
        s.set_local_secret("farm", "fixture").unwrap();
        s.set_private(
            &format!("connection/{}", hash(b"other")),
            &format!("desktop/{}", Uuid::new_v4()),
        )
        .unwrap();
        assert_eq!(s.local_secret("other").unwrap(), None);
        s.set_local_secret("other", "isolated").unwrap();
        assert_eq!(
            s.local_secret("other").unwrap().as_deref(),
            Some("isolated")
        );
        s.desktop_secrets().unwrap();
        assert!(s.local_secret("farm").unwrap().is_none());
        assert!(
            s.connection_marker("other")
                .unwrap()
                .1
                .unwrap()
                .starts_with("desktop/")
        );
    }
    #[test]
    fn connections_survive_restart_but_never_follow_a_restore() {
        let d = tempfile::tempdir().unwrap();
        let secret = crate::auth::random_key();
        let s = Store::open(d.path()).unwrap();
        s.set_local_secret("slicer", &secret).unwrap();
        let bytes = s.export_backup(true).unwrap();
        for data in ["next.sqlite3", "next.sqlite3-wal"]
            .map(|name| fs::read(d.path().join(name)).unwrap())
            .into_iter()
            .chain(crate::files::unpack(&bytes, 100000).unwrap().into_values())
        {
            assert!(!data.windows(secret.len()).any(|v| v == secret.as_bytes()))
        }
        drop(s);
        let s = Store::open(d.path()).unwrap();
        assert!(s.local_secret("slicer").unwrap().as_deref() == Some(&secret));
        let fresh = tempfile::tempdir().unwrap();
        let mut copy = Store::open(fresh.path()).unwrap();
        let check = copy.preflight(&bytes).unwrap();
        copy.restore(&bytes, &check.digest).unwrap();
        assert!(copy.local_secret("slicer").unwrap().is_none());
    }
}
