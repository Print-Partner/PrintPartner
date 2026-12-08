//! GRE-1679: the Share on network switch on the desktop's own install, over
//! the composition `start_rust_resources` builds. Every listener here binds
//! `127.0.0.1` with an OS port; a `127.0.0.1` peer on the LAN socket is a LAN
//! peer and earns nothing from its address.

use super::tests::shutdown;
use super::ticket_t_39_tests::{LAN, desktop_sharing, owner_session, send, sign_in};
use crate::preferences::{Client, Command};
use crate::sharing::{ShareFailure, ShareOnNetwork, SharingFlag};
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
    commands: tokio::task::JoinHandle<()>,
}

/// The core owner's command loop: each command runs under the storage lease.
fn serve(
    mut commands: tokio::sync::mpsc::Receiver<Command>,
    owner: Arc<Mutex<WriterOwner>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(command) = commands.recv().await {
            let writer = owner.lock().unwrap();
            command.execute(writer.lease().unwrap());
        }
    })
}

impl Install {
    async fn start() -> Self {
        let flag = SharingFlag::default();
        let (gateway, owner, root) = desktop_sharing(Arc::clone(&flag)).await;
        let (client, commands) = Client::channel();
        let switch = ShareOnNetwork::new(gateway.lan_control(), client, LAN, Arc::clone(&flag));
        let commands = serve(commands, Arc::clone(&owner));
        Self {
            gateway,
            owner,
            root,
            flag,
            switch,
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
            LAN,
            Arc::clone(&self.flag),
        );
        (switch, serve(commands, Arc::clone(&self.owner)))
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
    assert!(!install.gateway.lan_control().status().enabled);
    assert!(!install.flag.load(Ordering::Acquire));

    // Nobody could sign in or pair yet, so the switch refuses and saves nothing.
    assert_eq!(
        install.switch.turn_on().await,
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

    let shared = install.switch.turn_on().await.unwrap();
    let url = shared.url.clone().unwrap();
    assert_eq!(url, format!("http://127.0.0.1:{}", shared.port));
    assert_ne!(url, local, "the LAN listener is a second socket");
    assert_eq!(shared.fallback_from, None);
    assert_eq!(install.switch.shared(), Some(shared.clone()));
    assert_eq!(
        install.saved(),
        Some(json!({"version": 1, "enabled": true}))
    );
    // Turning on again changes nothing.
    assert_eq!(install.switch.turn_on().await.unwrap(), shared);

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
    install.switch.turn_on().await.unwrap();
    // Quit: the listener goes with the runtime, the saved choice stays.
    install.gateway.lan_control().disable().await.unwrap();
    install.flag.store(false, Ordering::Release);

    let (next, commands) = install.next_start();
    next.restore(install.read_saved()).await;
    let shared = next
        .shared()
        .expect("the saved choice reopens the listener");
    assert!(install.flag.load(Ordering::Acquire));
    let peer = sign_in(shared.url.as_deref().unwrap()).await;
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
