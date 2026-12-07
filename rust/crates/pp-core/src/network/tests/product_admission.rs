//! GRE-1414 (T-15-guards): the composed product router checks credentials,
//! Host and Origin itself, without the gateway's outer admission in front of
//! it. A non-loopback transport peer is served only with the explicit
//! listener's `NetworkAdmission` marker, and then only for the admitted
//! authority with a valid session.

use crate::rebuild_api::{RuntimeInputs, ServerOptions, product_router_with_updates};
use axum::{
    Extension, Router,
    body::Body,
    extract::ConnectInfo,
    http::{Request, StatusCode},
};
use pp_api::NetworkAdmission;
use pp_storage::{Limits, WriterOwner};
use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
};
use tower::ServiceExt;

const LOOPBACK_HOST: &str = "127.0.0.1:41601";
const LOOPBACK_ORIGIN: &str = "http://127.0.0.1:41601";
const LAN_HOST: &str = "192.0.2.20:8080";
const LAN_ORIGIN: &str = "http://192.0.2.20:8080";
const LAN_PEER: &str = "192.0.2.10:40000";
const FOREIGN_HOST: &str = "attacker.example";
const FOREIGN_ORIGIN: &str = "http://attacker.example";

/// One request to `router` from `peer`. `origin` and `cookie` are optional.
async fn send(
    router: &Router,
    peer: &str,
    (method, path, host): (&str, &str, &str),
    origin: Option<&str>,
    cookie: Option<&str>,
) -> (StatusCode, Option<String>) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("host", host)
        .header("content-type", "application/json")
        .extension(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
    if let Some(origin) = origin {
        request = request.header("origin", origin);
    }
    if let Some(cookie) = cookie {
        request = request.header("cookie", cookie);
    }
    let body = if method == "POST" { "{}" } else { "" };
    let response = router
        .clone()
        .oneshot(request.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let cookie = response
        .headers()
        .get("set-cookie")
        .map(|value| pp_testkit::session_cookie(value.to_str().unwrap()));
    (response.status(), cookie)
}

/// Product reads from three families: auth, plans and settings.
const READS: [&str; 3] = ["/auth/me", "/api/v2/plans", "/settings/update-check"];

#[tokio::test]
async fn ticket_t_15_guards_product_router_admits_a_lan_peer_only_with_network_admission() {
    let root = pp_testkit::private_temp_dir(None).unwrap();
    let owner = Arc::new(Mutex::new(
        WriterOwner::open(&root.path().join("data"), Limits::default())
            .unwrap()
            .0,
    ));
    let routes = product_router_with_updates(
        crate::DesktopRebuild::from_value(Some("1")),
        owner.clone(),
        LOOPBACK_ORIGIN,
        None,
        RuntimeInputs {
            server: ServerOptions {
                explicit_listener: true,
                ..Default::default()
            },
            ..RuntimeInputs::detached()
        },
    )
    .unwrap()
    .unwrap();

    // The owner registers from loopback, where no marker is needed.
    let register = Request::builder()
        .method("POST")
        .uri("/auth/register")
        .header("host", LOOPBACK_HOST)
        .header("origin", LOOPBACK_ORIGIN)
        .header("content-type", "application/json")
        .extension(ConnectInfo(
            "127.0.0.1:40000".parse::<SocketAddr>().unwrap(),
        ))
        .body(Body::from(
            serde_json::json!({"email": "owner@example.com", "password": "password-1234"})
                .to_string(),
        ))
        .unwrap();
    let registered = routes.clone().oneshot(register).await.unwrap();
    assert_eq!(registered.status(), StatusCode::OK);
    let session = pp_testkit::session_cookie(registered.headers()["set-cookie"].to_str().unwrap());
    let session = Some(session.as_str());

    // Without the marker a LAN peer gets nothing, whatever authority and
    // credential it presents.
    for (host, origin) in [(LAN_HOST, LAN_ORIGIN), (LOOPBACK_HOST, LOOPBACK_ORIGIN)] {
        for path in READS {
            let (status, _) = send(
                &routes,
                LAN_PEER,
                ("GET", path, host),
                Some(origin),
                session,
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "unmarked {host} {path}");
        }
        let (status, created) = send(
            &routes,
            LAN_PEER,
            ("POST", "/settings/api-keys", host),
            Some(origin),
            session,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "unmarked {host} key");
        assert!(created.is_none());
    }

    // With the marker, the product's own guards still decide.
    let admitted = routes.clone().layer(Extension(NetworkAdmission {
        origin: LAN_ORIGIN.into(),
        host: LAN_HOST.into(),
    }));
    for path in READS {
        let lan = ("GET", path, LAN_HOST);
        let (status, _) = send(&admitted, LAN_PEER, lan, Some(LAN_ORIGIN), session).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        let (status, _) = send(&admitted, LAN_PEER, lan, Some(LAN_ORIGIN), None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path} without a session");
        // The admitted authority replaces the loopback one, so the
        // listener's own loopback Host and Origin no longer match.
        for host in [LOOPBACK_HOST, FOREIGN_HOST] {
            let (status, _) = send(
                &admitted,
                LAN_PEER,
                ("GET", path, host),
                Some(LAN_ORIGIN),
                session,
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{path} Host {host}");
        }
        for origin in [LOOPBACK_ORIGIN, FOREIGN_ORIGIN] {
            let (status, _) = send(&admitted, LAN_PEER, lan, Some(origin), session).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{path} Origin {origin}");
        }
    }

    // An unsafe request needs the admitted Origin, not merely a session.
    let create = ("POST", "/settings/api-keys", LAN_HOST);
    for origin in [None, Some(LOOPBACK_ORIGIN), Some(FOREIGN_ORIGIN)] {
        let (status, _) = send(&admitted, LAN_PEER, create, origin, session).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "key with Origin {origin:?}");
    }
    let (status, _) = send(&admitted, LAN_PEER, create, Some(LAN_ORIGIN), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "key without a session");
    let (status, _) = send(&admitted, LAN_PEER, create, Some(LAN_ORIGIN), session).await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "key with the admitted authority"
    );

    drop((routes, admitted));
    Arc::into_inner(owner)
        .expect("routes dropped")
        .into_inner()
        .unwrap()
        .shutdown()
        .unwrap();
}
