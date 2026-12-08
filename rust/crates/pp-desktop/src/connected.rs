//! Connected app (GRE-1676): the desktop app pointed at another install.
//!
//! It remembers that install's address and shows that install's screens. It
//! starts no core, resolves no data directory and holds no printers or offline
//! copy. The one file it writes is [`FILE`] in the OS configuration folder,
//! which holds the address and nothing else. While that file exists the app
//! never opens this computer's own install, whether or not the address answers.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tauri::Url;

/// The remembered-address file, inside the app's configuration folder.
pub const FILE: &str = "connected-app.json";
/// Launch argument that starts a Connected app on its address form, whether
/// or not an address is remembered.
pub const CONNECT_ARG: &str = "--connect";
/// Tray menu ids of a Connected app, in display order. It has no service,
/// log, data folder or backup items, and no Share on network switch.
pub const TRAY: [&str; 4] = ["show", "change", "disconnect", "quit"];

const VERSION: u32 = 1;
const FORM_PAGE: &str = "connect.html";
/// Host of the app's own pages on Windows, where wry maps `tauri://localhost`
/// onto `http://tauri.localhost`.
const WINDOWS_APP_HOST: &str = "tauri.localhost";
const SIGN_IN_PATH: &str = "/__desktop/bootstrap";
const PROBE: Duration = Duration::from_secs(3);

/// The origin of another install: scheme, host and port, nothing else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallAddress(Url);

impl InstallAddress {
    /// The origin without a trailing slash, as stored and shown.
    pub fn as_str(&self) -> String {
        self.0.origin().ascii_serialization()
    }

    /// The install's first page.
    pub fn url(&self) -> Url {
        self.0.clone()
    }

    /// Whether `url` is a page of this install. `blob:` and other schemes are not.
    pub fn admits(&self, url: &Url) -> bool {
        url.scheme() == self.0.scheme()
            && url.origin() == self.0.origin()
            && url.username().is_empty()
            && url.password().is_none()
    }

    /// Whether something accepts a TCP connection at the address within three
    /// seconds. It sends nothing, so it needs no credential.
    pub async fn reachable(&self) -> bool {
        let (Some(host), Some(port)) = (self.0.host_str(), self.0.port_or_known_default()) else {
            return false;
        };
        let connect = tokio::net::TcpStream::connect(format!("{host}:{port}"));
        tokio::time::timeout(PROBE, connect)
            .await
            .is_ok_and(|stream| stream.is_ok())
    }
}

/// What the address form received: the install, and the page to open first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub address: InstallAddress,
    /// The install's first page, or its single-use sign-in link when the user
    /// pasted one. Only [`Entry::address`] is ever stored.
    pub first: Url,
}

impl Entry {
    /// Reads an address such as `192.168.1.20:8080` or `http://192.168.1.20:8080`,
    /// or a sign-in link from `pp-server bootstrap-url`. Plain `http` is the
    /// default because a Docker install serves it. Sign-in details in the
    /// address (`user:pass@host`) are refused.
    pub fn parse(input: &str) -> Option<Self> {
        let input = input.trim();
        if input.is_empty() {
            return None;
        }
        let url = if input.contains("://") {
            Url::parse(input)
        } else {
            Url::parse(&format!("http://{input}"))
        }
        .ok()?;
        let host = url.host_str()?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
            || host.eq_ignore_ascii_case(WINDOWS_APP_HOST)
        {
            return None;
        }
        let mut origin = url.clone();
        origin.set_path("/");
        origin.set_query(None);
        origin.set_fragment(None);
        let sign_in = url.path() == SIGN_IN_PATH
            && url.query().is_some_and(|query| query.starts_with("token="));
        let first = if sign_in {
            let mut link = url;
            link.set_fragment(None);
            link
        } else {
            origin.clone()
        };
        Some(Self {
            address: InstallAddress(origin),
            first,
        })
    }
}

/// Which install the app shows at launch.
#[derive(Debug, PartialEq, Eq)]
pub enum Mode {
    /// Nothing is remembered: the app runs this computer's own install.
    OwnInstall,
    /// A Connected app. `None` means it has no usable address yet and shows
    /// the address form.
    Connected(Option<InstallAddress>),
}

#[derive(Serialize, Deserialize)]
struct Stored {
    version: u32,
    address: Option<String>,
}

/// The remembered address on disk.
#[derive(Clone, Debug)]
pub struct Remembered {
    path: PathBuf,
}

impl Remembered {
    pub fn in_config_dir(directory: &Path) -> Self {
        Self {
            path: directory.join(FILE),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// A missing file means this computer's own install. A file that cannot
    /// be read or understood still means a Connected app, with the address
    /// form: a damaged file never opens a local library instead.
    pub fn load(&self) -> Mode {
        match fs::read(&self.path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Mode::OwnInstall,
            Err(_) => Mode::Connected(None),
            Ok(bytes) => Mode::Connected(
                serde_json::from_slice::<Stored>(&bytes)
                    .ok()
                    .filter(|stored| stored.version == VERSION)
                    .and_then(|stored| stored.address)
                    .and_then(|address| Entry::parse(&address))
                    .map(|entry| entry.address),
            ),
        }
    }

    /// Remembers `address`, or with `None` that this is a Connected app that
    /// has no address yet.
    ///
    /// Each call writes its own temporary file and renames it over [`FILE`],
    /// so two windows saving at once cannot mix their bytes: the file always
    /// holds one writer's whole address, and the last rename wins. A failed
    /// save leaves the remembered address as it was.
    pub fn save(&self, address: Option<&InstallAddress>) -> Result<()> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let directory = self.path.parent().context("Configuration folder missing")?;
        fs::create_dir_all(directory).context("Create configuration folder")?;
        let bytes = serde_json::to_vec(&Stored {
            version: VERSION,
            address: address.map(InstallAddress::as_str),
        })?;
        // The process ID keeps two apps apart and the counter two saves in
        // one app. `create_new` refuses a name left behind by an earlier
        // process that had the same ID, and the next counter value is tried.
        let (temp, mut file) = loop {
            let temp = directory.join(format!(
                ".{FILE}.{}.{}.tmp",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::File::create_new(&temp) {
                Ok(file) => break (temp, file),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error).context("Write connected address"),
            }
        };
        let published = file
            .write_all(&bytes)
            .and_then(|()| file.sync_all())
            .context("Write connected address")
            .and_then(|()| {
                drop(file);
                fs::rename(&temp, &self.path).context("Publish connected address")
            });
        if published.is_err() {
            let _ = fs::remove_file(&temp);
        }
        published
    }

    /// Forgets the address, so the next launch runs this computer's own install.
    pub fn forget(&self) -> Result<()> {
        match fs::remove_file(&self.path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                Err(error).context("Remove connected address")
            }
            _ => Ok(()),
        }
    }
}

/// Why the address form is showing again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    Invalid,
    Unreachable,
    NotRemembered,
}

impl Problem {
    fn code(self) -> &'static str {
        match self {
            Self::Invalid => "invalid",
            Self::Unreachable => "unreachable",
            Self::NotRemembered => "not-remembered",
        }
    }
}

/// The address form as a full URL, with an optional problem and prefilled text.
pub fn form_url(problem: Option<Problem>, shown: Option<&str>) -> Result<Url> {
    let base = if cfg!(windows) {
        "http://tauri.localhost/"
    } else {
        "tauri://localhost/"
    };
    let mut url = Url::parse(base)?.join(FORM_PAGE)?;
    if problem.is_some() || shown.is_some() {
        let mut query = url.query_pairs_mut();
        if let Some(problem) = problem {
            query.append_pair("problem", problem.code());
        }
        if let Some(shown) = shown {
            query.append_pair("shown", shown);
        }
    }
    Ok(url)
}

/// [`form_url`] relative to the app's own pages, for the window's first page.
pub fn form_path(problem: Option<Problem>, shown: Option<&str>) -> String {
    match form_url(problem, shown) {
        Ok(url) => match url.query() {
            Some(query) => format!("{FORM_PAGE}?{query}"),
            None => FORM_PAGE.to_owned(),
        },
        Err(_) => FORM_PAGE.to_owned(),
    }
}

fn is_form(url: &Url) -> bool {
    let own_page = match url.scheme() {
        "tauri" => url.host_str() == Some("localhost"),
        "http" | "https" => url.host_str() == Some(WINDOWS_APP_HOST),
        _ => false,
    };
    own_page && url.path().trim_start_matches('/') == FORM_PAGE
}

/// What the window does with a navigation.
#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    Deny,
    /// The address form was submitted with this text. The navigation itself
    /// is refused; the shell checks the text and then navigates.
    Submit(String),
}

/// Keeps the window on one install, or on the address form while there is none.
#[derive(Debug)]
pub struct Gate {
    install: Mutex<Option<InstallAddress>>,
    /// Set while a pasted sign-in link loads; see [`Gate::finish_sign_in`].
    signing_in: AtomicBool,
}

impl Gate {
    pub fn new(install: Option<InstallAddress>) -> Self {
        Self {
            install: Mutex::new(install),
            signing_in: AtomicBool::new(false),
        }
    }

    /// The install the window is on, if any.
    pub fn install(&self) -> Option<InstallAddress> {
        self.install
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Pins the window to the entry's install. The caller then opens
    /// [`Entry::first`].
    pub fn connect(&self, entry: &Entry) {
        self.signing_in
            .store(entry.first != entry.address.url(), Ordering::Release);
        *self.install.lock().unwrap_or_else(|e| e.into_inner()) = Some(entry.address.clone());
    }

    /// Unpins the install, so only the address form loads.
    pub fn ask(&self) {
        self.signing_in.store(false, Ordering::Release);
        *self.install.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Call when a page finishes loading. A sign-in link answers with a
    /// session cookie and a redirect to the install's first page. The cookie
    /// is `SameSite=Strict` and the link was opened from the address form,
    /// another site, so the web view withholds the cookie on that redirect and
    /// the install refuses the page. When `loaded` is that landing page, this
    /// returns the first page to load once more, now from the install's own
    /// site. An expired link stays on its own page and is left alone.
    pub fn finish_sign_in(&self, loaded: &Url) -> Option<Url> {
        if !self.signing_in.swap(false, Ordering::AcqRel) {
            return None;
        }
        self.install()
            .map(|install| install.url())
            .filter(|first| first == loaded)
    }

    /// While an install is pinned, only its pages load, so its pages cannot
    /// reach the address form. Otherwise only the form loads, and a `GET`
    /// submit of its `address` field is handed to the shell.
    pub fn decide(&self, url: &Url) -> Verdict {
        if let Some(install) = self.install() {
            return if install.admits(url) {
                Verdict::Allow
            } else {
                Verdict::Deny
            };
        }
        if !is_form(url) {
            return Verdict::Deny;
        }
        match url.query_pairs().find(|(name, _)| name == "address") {
            Some((_, address)) => Verdict::Submit(address.into_owned()),
            None => Verdict::Allow,
        }
    }
}

/// The launch arguments for starting the app again in its other mode: the same
/// ones, without `--minimized` and `--connect`.
pub fn relaunch_args(args: impl IntoIterator<Item = String>) -> Vec<String> {
    args.into_iter()
        .filter(|argument| argument != crate::autostart::MINIMIZED_ARG && argument != CONNECT_ARG)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(text: &str) -> InstallAddress {
        Entry::parse(text).unwrap().address
    }

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    #[test]
    fn an_address_keeps_only_the_origin() {
        for (input, origin) in [
            ("192.168.1.20:8080", "http://192.168.1.20:8080"),
            (
                "  http://192.168.1.20:8080/builds?x=1#top ",
                "http://192.168.1.20:8080",
            ),
            ("https://print.example", "https://print.example"),
            ("HTTP://NAS.local:8080", "http://nas.local:8080"),
            ("[::1]:8080", "http://[::1]:8080"),
        ] {
            let entry = Entry::parse(input).unwrap();
            assert_eq!(entry.address.as_str(), origin, "{input}");
            assert_eq!(entry.first, entry.address.url(), "{input}");
        }
    }

    #[test]
    fn a_sign_in_link_opens_first_and_only_its_origin_is_kept() {
        let link = "http://192.168.1.20:8080/__desktop/bootstrap?token=abc#x";
        let entry = Entry::parse(link).unwrap();
        assert_eq!(entry.address.as_str(), "http://192.168.1.20:8080");
        assert_eq!(
            entry.first.as_str(),
            "http://192.168.1.20:8080/__desktop/bootstrap?token=abc"
        );
        assert!(!entry.address.as_str().contains("token"));
    }

    #[test]
    fn unusable_addresses_are_refused() {
        for input in [
            "",
            "   ",
            "http://",
            "ftp://192.168.1.20",
            "file:///etc/passwd",
            "tauri://localhost/connect.html",
            "javascript:alert(1)",
            "http://owner@192.168.1.20:8080",
            "http://owner:secret@192.168.1.20:8080",
            "http://tauri.localhost",
            "http://192.168.1.20:port",
        ] {
            assert!(Entry::parse(input).is_none(), "{input}");
        }
    }

    #[test]
    fn an_install_admits_only_its_own_pages() {
        let install = address("http://192.168.1.20:8080");
        assert!(install.admits(&url("http://192.168.1.20:8080/builds?x=1#a")));
        for other in [
            "http://192.168.1.20:8081/",
            "https://192.168.1.20:8080/",
            "http://192.168.1.21:8080/",
            "http://owner@192.168.1.20:8080/",
            "blob:http://192.168.1.20:8080/00000000-0000-4000-8000-000000000001",
            "tauri://localhost/connect.html",
            "about:blank",
        ] {
            assert!(!install.admits(&url(other)), "{other}");
        }
    }

    #[test]
    fn the_address_survives_a_restart_and_forgetting_it_returns_to_the_own_install() {
        let scratch = tempfile::tempdir().unwrap();
        let config = scratch.path().join("config");
        let store = Remembered::in_config_dir(&config);
        assert_eq!(store.load(), Mode::OwnInstall);
        assert!(!config.exists(), "reading creates nothing");

        store.save(None).unwrap();
        assert_eq!(store.load(), Mode::Connected(None));

        let install = address("http://192.168.1.20:8080/builds");
        store.save(Some(&install)).unwrap();
        let reopened = Remembered::in_config_dir(&config);
        assert_eq!(reopened.load(), Mode::Connected(Some(install)));
        assert_eq!(
            fs::read_to_string(reopened.path()).unwrap(),
            r#"{"version":1,"address":"http://192.168.1.20:8080"}"#
        );
        let names: Vec<_> = fs::read_dir(&config)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, [FILE], "the address file is the only file");

        reopened.forget().unwrap();
        reopened.forget().unwrap();
        assert_eq!(reopened.load(), Mode::OwnInstall);
    }

    /// Codex's probe on #2169: with one shared temporary file, a save could
    /// publish the other writer's bytes or fail after the other renamed it.
    #[test]
    fn simultaneous_saves_leave_one_writers_whole_address() {
        const WRITERS: usize = 8;
        let scratch = tempfile::tempdir().unwrap();
        let store = Remembered::in_config_dir(scratch.path());
        let addresses: Vec<InstallAddress> = (0..WRITERS)
            .map(|writer| address(&format!("http://192.168.1.{}:8080", writer + 1)))
            .collect();
        for round in 0..200 {
            let start = std::sync::Barrier::new(WRITERS);
            let saved: Vec<bool> = std::thread::scope(|scope| {
                let writers: Vec<_> = addresses
                    .iter()
                    .map(|address| {
                        scope.spawn(|| {
                            start.wait();
                            store.save(Some(address)).is_ok()
                        })
                    })
                    .collect();
                writers
                    .into_iter()
                    .map(|writer| writer.join().unwrap())
                    .collect()
            });
            // Windows may refuse a rename while another writer replaces the
            // same file. Such a save reports failure and publishes nothing.
            if cfg!(unix) {
                assert!(saved.iter().all(|saved| *saved), "round {round}: {saved:?}");
            }
            let Mode::Connected(Some(left)) = store.load() else {
                panic!("round {round}: no whole address left");
            };
            let writer = addresses.iter().position(|address| *address == left);
            assert!(
                writer.is_some_and(|writer| saved[writer]),
                "round {round}: {} is not from a save that succeeded",
                left.as_str()
            );
            assert_eq!(
                fs::read_to_string(store.path()).unwrap(),
                format!(r#"{{"version":1,"address":"{}"}}"#, left.as_str())
            );
            let files: Vec<_> = fs::read_dir(scratch.path())
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            assert_eq!(files, [FILE], "round {round}: temporary files left");
        }
    }

    #[test]
    fn a_damaged_address_file_never_selects_the_own_install() {
        let scratch = tempfile::tempdir().unwrap();
        let store = Remembered::in_config_dir(scratch.path());
        for damaged in [
            "",
            "not json",
            r#"{"version":2,"address":"http://192.168.1.20:8080"}"#,
            r#"{"version":1,"address":"ftp://192.168.1.20"}"#,
            r#"{"version":1,"address":"http://owner:secret@192.168.1.20:8080"}"#,
        ] {
            fs::write(store.path(), damaged).unwrap();
            assert_eq!(store.load(), Mode::Connected(None), "{damaged}");
        }
        fs::remove_file(store.path()).unwrap();
        fs::create_dir(store.path()).unwrap();
        assert_eq!(store.load(), Mode::Connected(None), "unreadable");
    }

    #[test]
    fn a_pinned_install_cannot_reach_the_address_form() {
        let install = address("http://192.168.1.20:8080");
        let gate = Gate::new(Some(install.clone()));
        assert_eq!(gate.decide(&install.url()), Verdict::Allow);
        assert_eq!(
            gate.decide(&url("http://192.168.1.20:8080/builds/7")),
            Verdict::Allow
        );
        for other in [
            "tauri://localhost/connect.html",
            "tauri://localhost/connect.html?address=http%3A%2F%2Fevil.example",
            "http://tauri.localhost/connect.html?address=evil.example",
            "http://127.0.0.1:8080/",
            "https://example.com/",
        ] {
            assert_eq!(gate.decide(&url(other)), Verdict::Deny, "{other}");
        }
    }

    #[test]
    fn without_an_install_only_the_address_form_loads() {
        let gate = Gate::new(None);
        for form in [
            "tauri://localhost/connect.html",
            "http://tauri.localhost/connect.html",
            "tauri://localhost/connect.html?problem=unreachable&shown=http%3A%2F%2F192.168.1.20%3A8080",
        ] {
            assert_eq!(gate.decide(&url(form)), Verdict::Allow, "{form}");
        }
        assert_eq!(
            gate.decide(&url(
                "tauri://localhost/connect.html?address=192.168.1.20%3A8080"
            )),
            Verdict::Submit("192.168.1.20:8080".to_owned())
        );
        for other in [
            "http://192.168.1.20:8080/",
            "tauri://localhost/index.html",
            "tauri://elsewhere/connect.html",
            "http://example.com/connect.html",
            "file:///connect.html",
            "about:blank",
        ] {
            assert_eq!(gate.decide(&url(other)), Verdict::Deny, "{other}");
        }
        let entry = Entry::parse("192.168.1.20:8080").unwrap();
        let install = entry.address.clone();
        gate.connect(&entry);
        assert_eq!(gate.decide(&install.url()), Verdict::Allow);
        gate.ask();
        assert_eq!(gate.decide(&install.url()), Verdict::Deny);
    }

    #[test]
    fn a_sign_in_link_reloads_the_first_page_once_after_its_redirect() {
        let link = "http://192.168.1.20:8080/__desktop/bootstrap?token=abc";
        let entry = Entry::parse(link).unwrap();
        let first = entry.address.url();
        let gate = Gate::new(None);

        gate.connect(&entry);
        assert_eq!(gate.decide(&entry.first), Verdict::Allow);
        assert_eq!(gate.finish_sign_in(&first), Some(first.clone()));
        assert_eq!(gate.finish_sign_in(&first), None, "only once");

        // An expired link stays on its own page: no reload, and no later one.
        gate.connect(&entry);
        assert_eq!(gate.finish_sign_in(&entry.first), None);
        assert_eq!(gate.finish_sign_in(&first), None);

        // A plain address has no sign-in step, and the form cancels a pending one.
        gate.connect(&Entry::parse("192.168.1.20:8080").unwrap());
        assert_eq!(gate.finish_sign_in(&first), None);
        gate.connect(&entry);
        gate.ask();
        assert_eq!(gate.finish_sign_in(&first), None);
    }

    #[test]
    fn the_form_url_carries_the_problem_and_the_typed_text() {
        assert_eq!(form_path(None, None), "connect.html");
        let path = form_path(Some(Problem::Unreachable), Some("http://192.168.1.20:8080"));
        assert_eq!(
            path,
            "connect.html?problem=unreachable&shown=http%3A%2F%2F192.168.1.20%3A8080"
        );
        let full = form_url(Some(Problem::Invalid), Some("a b")).unwrap();
        assert!(is_form(&full), "{full}");
        // A form URL never carries `address`, so loading it never submits.
        assert_eq!(Gate::new(None).decide(&full), Verdict::Allow);
        assert_eq!(
            [
                Problem::Invalid,
                Problem::Unreachable,
                Problem::NotRemembered
            ]
            .map(Problem::code),
            ["invalid", "unreachable", "not-remembered"]
        );
    }

    #[tokio::test]
    async fn a_stopped_install_is_unreachable_and_a_listening_one_is_reachable() {
        // The port stays bound throughout, so no other test can take it:
        // bound without listening refuses connections, as a stopped install does.
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let port = socket.local_addr().unwrap().port();
        let install = address(&format!("127.0.0.1:{port}"));
        assert!(!install.reachable().await);
        let _listener = socket.listen(1).unwrap();
        assert!(install.reachable().await);
    }

    #[test]
    fn the_tray_has_no_install_owning_items_and_no_share_switch() {
        assert_eq!(TRAY, ["show", "change", "disconnect", "quit"]);
        let own = crate::tray::menu_ids(crate::tray::MenuExtras {
            backup: true,
            open_at_login: true,
            share: true,
        });
        // Share on network belongs to an own install (GRE-1679), never here.
        for id in [
            "browser",
            "status",
            "logs",
            "log_folder",
            "recover",
            "data",
            "backup",
            "share",
            "share_status",
        ] {
            assert!(own.contains(&id) && !TRAY.contains(&id), "{id}");
        }
        assert!(TRAY.iter().all(|id| !id.contains("share")));
    }

    #[test]
    fn relaunching_drops_minimized_and_connect() {
        let args = ["--connect", "--data", "/tmp/x", "--minimized"].map(str::to_owned);
        assert_eq!(relaunch_args(args), ["--data", "/tmp/x"]);
    }
}
