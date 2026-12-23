//! Shared by the printer Checkoff HTTP tests: a disposable copy of a real
//! SQLite fixture with the synthetic links of the verify parity fixture, the
//! mounted Checkoff router, and loopback requests to it.
use axum::{Router, http::StatusCode};
use loopback::ORIGIN;
use pp_api::{accepted::AcceptedHttpConfig, checkoff::checkoff_router};
use pp_storage::{Limits, WriterOwner};
use serde_json::Value;
use std::path::PathBuf;

#[path = "loopback.rs"]
pub mod loopback;
const NODE: &str = include_str!("../../../../../fixtures/parity/printer-checkoff-verify/node.json");
const DATABASE: &[u8] =
    include_bytes!("../../../pp-storage/tests/fixtures/required-units/unchanged.db");

const SESSION: &str = "pp_session=required-unit-fixture-secret";

pub struct Fixture(pub PathBuf);

impl Fixture {
    pub fn new() -> Self {
        // Some #[path] copies only use the fixture; keep the router helpers live without #[allow].
        let _ = (Self::open, post, send);
        let path = tempfile::tempdir().unwrap().keep();
        std::fs::create_dir_all(path.join("repos/1/revisions/fixture")).unwrap();
        std::fs::write(path.join("print-partner.db"), DATABASE).unwrap();
        let fixture = Self(path);
        let sql = fixture.sql();
        for statement in crate::js_json::parse(NODE)["setup"].as_array().unwrap() {
            sql.execute_batch(statement.as_str().unwrap()).unwrap();
        }
        fixture
    }

    pub fn sql(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.0.join("print-partner.db")).unwrap()
    }

    pub fn open(&self) -> (WriterOwner, Router) {
        self.open_with(|config, owner| {
            checkoff_router(
                config,
                owner.checkoff_progress().unwrap(),
                std::sync::Arc::new(|_| {}),
            )
        })
    }

    /// Opens the writer and mounts `router` with the loopback config.
    pub fn open_with(
        &self,
        router: impl FnOnce(AcceptedHttpConfig, &WriterOwner) -> Router,
    ) -> (WriterOwner, Router) {
        // Some #[path] copies only call open_with() or post(); keep the other
        // helpers live without #[allow].
        let _: fn(&Self) -> (WriterOwner, Router) = Self::open;
        let _ = post_as;
        let owner = WriterOwner::open(&self.0, Limits::default()).unwrap().0;
        let config = AcceptedHttpConfig::new(ORIGIN, "default").unwrap();
        let router = router(config, &owner);
        (owner, router)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub async fn post(router: &Router, path: &str, body: &str, cookie: bool) -> (StatusCode, Value) {
    send(router, "POST", path, body, cookie).await
}

pub async fn send(
    router: &Router,
    method: &str,
    path: &str,
    body: &str,
    cookie: bool,
) -> (StatusCode, Value) {
    let cookie = cookie.then_some(SESSION);
    loopback::send(router, method, path, Some(body), cookie).await
}

/// A signed-in POST of `body` as `content_type`.
pub async fn post_as(
    router: &Router,
    path: &str,
    content_type: &str,
    body: Vec<u8>,
) -> (StatusCode, Value) {
    loopback::send_as(
        router,
        "POST",
        path,
        Some(content_type),
        body,
        Some(SESSION),
    )
    .await
}
