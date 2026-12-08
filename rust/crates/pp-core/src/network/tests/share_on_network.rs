//! GRE-1679: the Share on network switch on the desktop's own install, over
//! the composition `start_rust_resources` builds. Every listener here binds
//! `127.0.0.1` with an OS port; a `127.0.0.1` peer on the LAN socket is a LAN
//! peer and earns nothing from its address. The switch's bind answer is
//! injected, so no test reads this machine's routes.

use super::tests::shutdown;
use super::ticket_t_39_tests::{LAN, desktop_sharing, owner_session, send, sign_in};
use crate::preferences::{Client, Command};
use crate::sharing::{Bind, PlainHttpApproved, ShareFailure, ShareOnNetwork, SharingFlag};
use crate::state_file::Boundary;
use axum::http::StatusCode;
use pp_gateway::Gateway;
use pp_storage::WriterOwner;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, atomic::Ordering};

const FILE: &str = "data/share-on-network.json";

struct Install {
    gateway: Gateway,
    owner: Arc<Mutex<WriterOwner>>,
    root: tempfile::TempDir,
    flag: SharingFlag,
    switch: ShareOnNetwork,
    /// The publication step at which the next saves fail.
    fail: FailAt,
    commands: tokio::task::JoinHandle<()>,
}

type FailAt = Arc<Mutex<Option<Boundary>>>;

/// The home network of these tests: loopback with an OS port.
fn home() -> Bind {
    Arc::new(|| Ok(LAN))
}

/// The core owner's command loop: each command runs under the storage lease.
/// While `fail` names a publication step, saving the choice fails there.
fn serve(
    mut commands: tokio::sync::mpsc::Receiver<Command>,
    owner: Arc<Mutex<WriterOwner>>,
    fail: FailAt,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(command) = commands.recv().await {
            let writer = owner.lock().unwrap();
            let lease = writer.lease().unwrap();
            match (command, *fail.lock().unwrap()) {
                (Command::SetSharing(enabled, reply), Some(at)) => {
                    let failed = crate::sharing::write_with(lease, enabled, |step| {
                        anyhow::ensure!(step != at, "injected save failure");
                        Ok(())
                    });
                    let _ = reply.send(failed);
                }
                (command, _) => command.execute(lease),
            }
        }
    })
}

impl Install {
    async fn start() -> Self {
        let flag = SharingFlag::default();
        let (gateway, owner, root) = desktop_sharing(Arc::clone(&flag)).await;
        let (client, commands) = Client::channel();
        let switch = ShareOnNetwork::new(gateway.lan_control(), client, home(), Arc::clone(&flag));
        let fail = FailAt::default();
        let commands = serve(commands, Arc::clone(&owner), Arc::clone(&fail));
        Self {
            gateway,
            owner,
            root,
            flag,
            switch,
            fail,
            commands,
        }
    }

    fn saved(&self) -> Option<Value> {
        let bytes = std::fs::read(self.root.path().join(FILE)).ok()?;
        Some(serde_json::from_slice(&bytes).unwrap())
    }

    fn read_saved(&self) -> anyhow::Result<bool> {
        crate::sharing::read(self.owner.lock().unwrap().lease().unwrap())
    }

    /// A second switch over the same data directory, as the next start makes.
    fn next_start(&self) -> (ShareOnNetwork, tokio::task::JoinHandle<()>) {
        let (client, commands) = Client::channel();
        let switch = ShareOnNetwork::new(
            self.gateway.lan_control(),
            client,
            home(),
            Arc::clone(&self.flag),
        );
        let commands = serve(commands, Arc::clone(&self.owner), Arc::clone(&self.fail));
        (switch, commands)
    }

    async fn first_run(&self, base: &str, cookie: &str) -> Value {
        let response = send(base, "GET", "/api/v2/first-run", Some(cookie), None).await;
        assert_eq!(response.status(), StatusCode::OK);
        response.json().await.unwrap()
    }

    async fn stop(self) {
        drop(self.switch);
        self.commands.await.unwrap();
        shutdown(self.gateway, self.owner).await;
    }
}

async fn refused(address: std::net::SocketAddr) -> bool {
    tokio::net::TcpStream::connect(address).await.is_err()
}

#[tokio::test]
async fn ticket_gre_1679_sharing_is_off_on_a_fresh_install_and_needs_a_way_to_sign_in() {
    let mut install = Install::start().await;
    // A fresh install: nothing saved, no LAN socket, and restoring opens none.
    assert_eq!(install.saved(), None);
    assert!(!install.read_saved().unwrap());
    install.switch.restore(install.read_saved()).await;
    assert_eq!(install.switch.shared(), None);
    assert_eq!(install.switch.shares_at_next_start(), Some(false));
    assert!(!install.gateway.lan_control().status().enabled);
    assert!(!install.flag.load(Ordering::Acquire));

    // Nobody could sign in or pair yet, so the switch refuses and saves nothing.
    assert_eq!(
        install.switch.turn_on(PlainHttpApproved).await,
        Err(ShareFailure::NeedsSignIn)
    );
    assert_eq!(install.switch.shared(), None);
    assert_eq!(install.saved(), None);
    assert!(!install.flag.load(Ordering::Acquire));

    // Turning off what is off is fine and records the choice.
    install.switch.turn_off().await.unwrap();
    assert_eq!(
        install.saved(),
        Some(json!({"version": 1, "enabled": false}))
    );

    let (_, owner) = owner_session(&mut install.gateway).await;
    let local = install.gateway.origin().to_owned();
    let status = install.first_run(&local, &owner).await;
    assert_eq!(status["sharing_off"], true);
    assert_eq!(status["explicit_listener"], false);
    install.stop().await;
}

#[tokio::test]
async fn ticket_gre_1679_sharing_on_admits_a_signed_in_lan_peer_to_the_same_library() {
    let mut install = Install::start().await;
    let (_, owner) = owner_session(&mut install.gateway).await;
    let local = install.gateway.origin().to_owned();

    let shared = install.switch.turn_on(PlainHttpApproved).await.unwrap();
    let url = shared.url.clone();
    assert_eq!(url, format!("http://127.0.0.1:{}", shared.port));
    assert_ne!(url, local, "the LAN listener is a second socket");
    assert_eq!(shared.fallback_from, None);
    assert_eq!(install.switch.shared(), Some(shared.clone()));
    assert_eq!(
        install.saved(),
        Some(json!({"version": 1, "enabled": true}))
    );
    // Turning on again changes nothing.
    assert_eq!(
        install.switch.turn_on(PlainHttpApproved).await.unwrap(),
        shared
    );

    // Without a session the LAN peer gets the sign-in page and nothing else.
    let plans = send(&url, "GET", "/api/v1/plans", None, None).await;
    assert_eq!(plans.status(), StatusCode::UNAUTHORIZED);
    let runtime = send(&url, "GET", "/__runtime", None, None).await;
    assert_eq!(runtime.status(), StatusCode::UNAUTHORIZED);
    // MCP has no address exemption: no key, no answer, on either socket.
    for base in [&url, &local] {
        let mcp = send(base, "POST", "/mcp", None, Some(json!({}))).await;
        assert_eq!(mcp.status(), StatusCode::UNAUTHORIZED, "{base}");
    }
    // A request naming another site's Origin is refused before any route.
    let foreign = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("{url}/auth/login"))
        .header("origin", "http://attacker.example")
        .json(&json!({"email": "owner@example.com", "password": "password-1234"}))
        .send()
        .await
        .unwrap();
    assert_eq!(foreign.status(), StatusCode::FORBIDDEN);

    // Signed in over LAN, the peer reads the library the desktop reads.
    let peer = sign_in(&url).await;
    let over_lan = send(&url, "GET", "/api/v1/plans", Some(&peer), None).await;
    assert_eq!(over_lan.status(), StatusCode::OK);
    let on_desktop = send(&local, "GET", "/api/v1/plans", Some(&owner), None).await;
    assert_eq!(
        over_lan.json::<Value>().await.unwrap(),
        on_desktop.json::<Value>().await.unwrap()
    );
    assert_eq!(install.first_run(&url, &peer).await["sharing_off"], false);
    assert_eq!(
        install.first_run(&local, &owner).await["sharing_off"],
        false
    );

    // Off closes the LAN socket; the desktop's own listener keeps serving.
    let address = install.gateway.lan_control().status().address.unwrap();
    install.switch.turn_off().await.unwrap();
    assert_eq!(install.switch.shared(), None);
    assert!(refused(address).await);
    assert_eq!(
        install.saved(),
        Some(json!({"version": 1, "enabled": false}))
    );
    let status = install.first_run(&local, &owner).await;
    assert_eq!(status["sharing_off"], true);
    install.stop().await;
}

#[tokio::test]
async fn ticket_gre_1679_the_next_start_restores_the_saved_choice_and_survives_a_bad_file() {
    let mut install = Install::start().await;
    owner_session(&mut install.gateway).await;
    install.switch.turn_on(PlainHttpApproved).await.unwrap();
    // Quit: the listener goes with the runtime, the saved choice stays.
    install.gateway.lan_control().disable().await.unwrap();
    install.flag.store(false, Ordering::Release);

    let (next, commands) = install.next_start();
    next.restore(install.read_saved()).await;
    let shared = next
        .shared()
        .expect("the saved choice reopens the listener");
    assert!(install.flag.load(Ordering::Acquire));
    let peer = sign_in(&shared.url).await;
    assert!(peer.starts_with("pp_session="));

    next.turn_off().await.unwrap();
    next.restore(install.read_saved()).await;
    assert_eq!(next.shared(), None, "a saved off stays off");

    // A file this version cannot read leaves sharing off and is not rewritten
    // by startup.
    let file = install.root.path().join(FILE);
    for bad in [
        r#"{"version":2,"enabled":true}"#,
        r#"{"version":1,"enabled":true,"bind":"0.0.0.0"}"#,
        "not json",
    ] {
        std::fs::write(&file, bad).unwrap();
        assert!(install.read_saved().is_err(), "{bad}");
        next.restore(install.read_saved()).await;
        assert_eq!(next.shared(), None, "{bad}");
        assert_eq!(next.shares_at_next_start(), None, "{bad}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), bad);
    }
    drop(next);
    commands.await.unwrap();
    install.stop().await;
}

#[test]
fn ticket_gre_1679_failures_map_to_fixed_reasons() {
    use pp_gateway::{LanError, LanListenerStatus};
    let bind = LanError::Bind(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
    for (error, failure) in [
        (LanError::AuthRequired, ShareFailure::NeedsSignIn),
        (bind, ShareFailure::NoPort),
        (LanError::AuthCheckUnavailable, ShareFailure::Unavailable),
        (LanError::Stopping, ShareFailure::Unavailable),
        (LanError::Unavailable, ShareFailure::Unavailable),
        (
            LanError::Reconfigure {
                current: LanListenerStatus::OFF,
            },
            ShareFailure::Unavailable,
        ),
    ] {
        assert_eq!(ShareFailure::from(error), failure);
    }
}

/// Codex on #2173, finding 1: the switch must not open a wildcard listener.
/// It binds the one address the bind answer names, and with no home-network
/// address it binds nothing and saves nothing.
#[tokio::test]
async fn ticket_gre_1679_the_switch_binds_only_the_home_address_or_nothing() {
    let mut install = Install::start().await;
    owner_session(&mut install.gateway).await;

    let (client, commands) = Client::channel();
    let nowhere = ShareOnNetwork::new(
        install.gateway.lan_control(),
        client,
        Arc::new(|| Err(ShareFailure::NoHomeNetwork)),
        Arc::clone(&install.flag),
    );
    let commands = serve(commands, Arc::clone(&install.owner), FailAt::default());
    nowhere.restore(install.read_saved()).await;
    let refused = nowhere.turn_on(PlainHttpApproved).await;
    assert_eq!(refused, Err(ShareFailure::NoHomeNetwork));
    assert_eq!(install.state(&nowhere), (false, None, Some(false)));

    // A saved "on" with no home network at startup stays closed, and the
    // saved choice is kept for a start that has one.
    install.switch.turn_on(PlainHttpApproved).await.unwrap();
    install.gateway.lan_control().disable().await.unwrap();
    install.flag.store(false, Ordering::Release);
    nowhere.restore(install.read_saved()).await;
    assert_eq!(install.state(&nowhere), (false, Some(true), Some(true)));
    drop(nowhere);
    commands.await.unwrap();

    // With a home address, the listener is that address and no other.
    let shared = install.switch.turn_on(PlainHttpApproved).await.unwrap();
    let bound = install.gateway.lan_control().status().address.unwrap();
    assert_eq!(bound.ip(), LAN.bind_ip);
    assert!(!bound.ip().is_unspecified());
    assert_eq!(shared.url, format!("http://{bound}"));
    install.stop().await;
}

/// Codex on #2173, finding 1: a request the LAN listener accepted is served
/// only to a peer inside the home network. The peer is the TCP address the
/// gateway recorded; a header cannot change it.
#[tokio::test]
async fn ticket_gre_1679_lan_requests_from_outside_the_home_network_are_refused() {
    use axum::extract::ConnectInfo;
    use tower::ServiceExt as _;
    let routes = super::for_desktop_lan(
        axum::Router::new().route("/api/v1/plans", axum::routing::get(|| async { "served" })),
    );
    let ask = |peer: Option<&str>, lan: bool, forwarded: Option<&str>| {
        let mut request = axum::http::Request::builder()
            .uri("/api/v1/plans")
            .header("host", "192.168.1.20:8080");
        if let Some(forwarded) = forwarded {
            request = request
                .header("x-forwarded-for", forwarded)
                .header("forwarded", format!("for={forwarded}"));
        }
        if let Some(peer) = peer {
            request = request.extension(ConnectInfo(peer.parse::<std::net::SocketAddr>().unwrap()));
        }
        if lan {
            request = request.extension(pp_gateway::LanRequest);
        }
        let routes = routes.clone();
        async move {
            routes
                .oneshot(request.body(axum::body::Body::empty()).unwrap())
                .await
                .unwrap()
                .status()
        }
    };
    for home in "192.168.1.44:50000 10.0.0.9:50000 172.16.5.5:50000 127.0.0.1:50000".split(' ') {
        assert_eq!(ask(Some(home), true, None).await, StatusCode::OK, "{home}");
    }
    let outside =
        "203.0.113.9:50000 8.8.8.8:443 100.64.0.5:50000 169.254.7.7:50000 [2001:db8::9]:50000";
    for peer in outside.split(' ') {
        let refused = ask(Some(peer), true, None).await;
        assert_eq!(refused, StatusCode::FORBIDDEN, "{peer}");
        // A home address in a forwarding header changes nothing.
        let spoofed = ask(Some(peer), true, Some("192.168.1.44")).await;
        assert_eq!(spoofed, StatusCode::FORBIDDEN, "{peer} spoofed");
    }
    // A LAN request with no recorded peer fails closed.
    assert_eq!(ask(None, true, None).await, StatusCode::FORBIDDEN);
    // The loopback listener's requests carry no LAN marker and are unchanged.
    assert_eq!(
        ask(Some("127.0.0.1:50000"), false, None).await,
        StatusCode::OK
    );
}

/// What a failed save reports, given what the file holds afterwards.
fn not_saved(shares_at_next_start: Option<bool>) -> Result<(), ShareFailure> {
    Err(ShareFailure::NotSaved {
        shares_at_next_start,
    })
}

impl Install {
    fn fail_at(&self, step: Option<Boundary>) {
        *self.fail.lock().unwrap() = step;
    }

    /// (serving now, what the file holds, what the switch says of the next
    /// start). The first-run flag and `shared()` must agree with the socket.
    fn state(&self, switch: &ShareOnNetwork) -> (bool, Option<bool>, Option<bool>) {
        let live = self.gateway.lan_control().status().enabled;
        assert_eq!(switch.shared().is_some(), live);
        assert_eq!(self.flag.load(Ordering::Acquire), live);
        let file = self.saved().map(|file| file["enabled"] == true);
        (live, file, switch.shares_at_next_start())
    }
}

/// Codex on #2173, finding 2: saving On can fail before the new file is
/// published or after it. The switch reads the file back, so what is live
/// and what it reports for the next start both follow the file.
#[tokio::test]
async fn ticket_gre_1679_a_failed_save_of_on_follows_what_the_file_holds() {
    let mut install = Install::start().await;
    owner_session(&mut install.gateway).await;
    let switch = install.switch.clone();
    let turn_on = || async { switch.turn_on(PlainHttpApproved).await.map(drop) };

    // First save ever, failing before publication: nothing was written, so
    // the listener closes and the next start does not share.
    for before in [Boundary::Write, Boundary::FileSync] {
        install.fail_at(Some(before));
        assert_eq!(turn_on().await, not_saved(Some(false)));
        assert_eq!(install.state(&switch), (false, None, Some(false)));
    }
    // Failing after publication (the first file is linked into place, then
    // the directory sync): the file reads on, so sharing stays on.
    for after in [Boundary::HardLink, Boundary::DirectorySync] {
        std::fs::remove_file(install.root.path().join(FILE)).ok();
        install.fail_at(Some(after));
        assert_eq!(turn_on().await, Ok(()));
        assert_eq!(install.state(&switch), (true, Some(true), Some(true)));
        install.fail_at(None);
        switch.turn_off().await.unwrap();
    }
    // Replacing a saved "off", failing before the rename: the file still
    // reads off, so the listener closes.
    for before in [Boundary::FileSync, Boundary::Recheck, Boundary::Rename] {
        install.fail_at(Some(before));
        assert_eq!(turn_on().await, not_saved(Some(false)));
        assert_eq!(install.state(&switch), (false, Some(false), Some(false)));
    }
    // No failure leaves a temporary file behind.
    let left = std::fs::read_dir(install.root.path().join("data"))
        .unwrap()
        .filter(|entry| {
            let name = entry.as_ref().unwrap().file_name();
            name.to_string_lossy().contains(".new")
        })
        .count();
    assert_eq!(left, 0);
    drop(switch);
    install.stop().await;
}

/// Codex on #2173, finding 2: saving Off always closes the listener. If the
/// file still reads on, the failure says the next start will share again,
/// and a restart does exactly that.
#[tokio::test]
async fn ticket_gre_1679_a_failed_save_of_off_closes_now_and_names_the_next_start() {
    let mut install = Install::start().await;
    owner_session(&mut install.gateway).await;
    let lan = install.gateway.lan_control();

    // Before publication: the saved "on" is untouched.
    for before in [Boundary::FileSync, Boundary::Recheck, Boundary::Rename] {
        install.fail_at(None);
        install.switch.turn_on(PlainHttpApproved).await.unwrap();
        let address = lan.status().address.unwrap();
        install.fail_at(Some(before));
        assert_eq!(install.switch.turn_off().await, not_saved(Some(true)));
        let off_now_on_next_start = (false, Some(true), Some(true));
        assert_eq!(install.state(&install.switch), off_now_on_next_start);
        assert!(refused(address).await);
    }
    // What the failure said is what the next start does.
    let (next, commands) = install.next_start();
    next.restore(install.read_saved()).await;
    assert_eq!(install.state(&next), (true, Some(true), Some(true)));

    // After publication: the file reads off, so this is a plain success and
    // the next start stays off.
    install.fail_at(Some(Boundary::DirectorySync));
    assert_eq!(next.turn_off().await, Ok(()));
    assert_eq!(install.state(&next), (false, Some(false), Some(false)));
    next.restore(install.read_saved()).await;
    assert_eq!(next.shared(), None);

    // A failed save over a file that cannot be read back: off now, next
    // start unknown.
    install.fail_at(None);
    next.turn_on(PlainHttpApproved).await.unwrap();
    std::fs::write(install.root.path().join(FILE), "not json").unwrap();
    install.fail_at(Some(Boundary::FileSync));
    assert_eq!(next.turn_off().await, not_saved(None));
    assert!(!lan.status().enabled);
    assert_eq!(next.shares_at_next_start(), None);
    drop(next);
    commands.await.unwrap();
    install.stop().await;
}
