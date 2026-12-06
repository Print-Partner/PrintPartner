#![cfg(feature = "desktop_rebuild")]
//! GRE-1169: manual-complete of a print on a hand-tracked printer through the
//! mounted Rust route, on a disposable copy of a real SQLite fixture.
//! GRE-1210: single-link `POST /printer-checkoff/verify` and `/dismiss` on `/`,
//! `/api/v1` and `/api/v2`, with the same gate and no Node fallback.
use axum::http::StatusCode;
use checkoff_http::{Fixture, post};
use serde_json::{Value, json};

#[path = "support/checkoff_http.rs"]
mod checkoff_http;
#[path = "../../pp-storage/tests/common/js_json.rs"]
mod js_json;

impl Fixture {
    fn printed(&self) -> i64 {
        self.sql()
            .query_row(
                "SELECT COUNT(*) FROM print_progress WHERE completed=1",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn links(&self) -> Value {
        let raw: String = self
            .sql()
            .query_row(
                "SELECT value FROM app_settings WHERE tenant_id='default' AND key='printer.checkoff_links'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        js_json::parse(&raw)
    }

    fn link(&self, id: &str) -> Value {
        self.links()
            .as_array()
            .unwrap()
            .iter()
            .find(|link| link["id"] == id)
            .cloned()
            .unwrap()
    }

    fn rows(&self, table: &str) -> i64 {
        let sql = format!("SELECT COUNT(*) FROM {table}");
        self.sql().query_row(&sql, [], |r| r.get(0)).unwrap()
    }

    /// Copies the `host_failed` link under `ids`, one per route alias.
    fn add_host_failed(&self, ids: &[&str]) {
        let mut links = self.links();
        let failed = self.link("link-host-failed");
        for id in ids {
            let mut copy = failed.clone();
            copy["id"] = (*id).into();
            links.as_array_mut().unwrap().push(copy);
        }
        self.sql()
            .execute(
                "UPDATE app_settings SET value=?1 WHERE tenant_id='default' AND key='printer.checkoff_links'",
                [links.to_string()],
            )
            .unwrap();
    }

    /// Adds a watching link for a hand-tracked printer and one for a printer
    /// a host monitors.
    fn add_watching(&self) {
        let mut links = self.links();
        for (id, integration) in [
            ("link-manual", "manual:shelf"),
            ("link-hosted", "sim-moonraker"),
        ] {
            links.as_array_mut().unwrap().push(json!({
                "id": id, "profile_id": 1, "integration_id": integration, "printer_id": "shelf",
                "host_name": "Shelf", "filename": format!("{id}.gcode"), "state": "watching",
                "created_at": "2020-01-01T00:00:00.000Z", "units": [{ "part_id": 2, "unit_index": 0 }],
            }));
        }
        self.sql()
            .execute(
                "UPDATE app_settings SET value=?1 WHERE tenant_id='default' AND key='printer.checkoff_links'",
                [links.to_string()],
            )
            .unwrap();
    }
}

#[tokio::test]
async fn checkoff_single_http_manual_complete_only_for_hand_tracked_prints() {
    let fixture = Fixture::new();
    fixture.add_watching();
    let printed = fixture.printed();
    let (owner, router) = fixture.open("true");
    let complete = |id: &str| format!("/printer-checkoff/{id}/manual-complete");

    let (status, missing) = post(&router, &complete("no-such-link"), "", true).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
    assert_eq!(missing["detail"], "Tracked print not found");
    let (status, hosted) = post(&router, &complete("link-hosted"), "", true).await;
    assert_eq!(status, StatusCode::CONFLICT, "{hosted}");
    assert_eq!(
        hosted["detail"],
        "This print is monitored by its printer host"
    );
    assert_eq!(fixture.link("link-hosted")["state"], "watching");

    let (status, done) = post(
        &router,
        &format!("/api/v2{}", complete("link-manual")),
        "",
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{done}");
    let link = &done["link"];
    assert_eq!(link["state"], "awaiting_verify");
    assert_eq!(link["host_outcome"], "success");
    assert_eq!(link["last_progress"], 100);
    assert_eq!(link["saw_active"], true);
    assert!(link["completed_at"].is_string());
    assert_eq!(&fixture.link("link-manual"), link);
    assert_eq!(
        fixture.printed(),
        printed,
        "manual complete checks nothing off"
    );

    let (status, twice) = post(
        &router,
        &format!("/api/v1{}", complete("link-manual")),
        "",
        true,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{twice}");
    assert_eq!(
        twice["detail"],
        "Tracked print is no longer waiting to finish"
    );
    owner.shutdown().unwrap();
}

#[tokio::test]
async fn checkoff_single_http_routes_are_absent_without_the_flag() {
    let fixture = Fixture::new();
    let (owner, router) = fixture.open("0");
    let (status, _) = post(
        &router,
        "/printer-checkoff/link-verify/manual-complete",
        "",
        true,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    owner.shutdown().unwrap();
}

const ALIASES: [&str; 3] = ["", "/api/v1", "/api/v2"];

#[tokio::test]
async fn checkoff_single_http_dismiss_turns_only_host_failed_links_into_dismissed() {
    let fixture = Fixture::new();
    fixture.add_host_failed(&["failed-v1", "failed-v2"]);
    let (owner, router) = fixture.open("true");
    for alias in ALIASES {
        let path = format!("{alias}/printer-checkoff/dismiss");
        let (status, _) = post(&router, &path, r#"{"link_id":"link-host-failed"}"#, false).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path} needs a session");
        let (status, body) = post(&router, &path, "{}", true).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["detail"], "link_id is required");
        let (status, body) = post(&router, &path, r#"{"link_id":"missing"}"#, true).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        let (status, body) = post(&router, &path, r#"{"link_id":"link-watching"}"#, true).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["detail"], "Link is not host_failed");
    }
    assert_eq!(fixture.link("link-host-failed")["state"], "host_failed");
    for (alias, id) in ALIASES
        .iter()
        .zip(["link-host-failed", "failed-v1", "failed-v2"])
    {
        let path = format!("{alias}/printer-checkoff/dismiss");
        let (status, body) =
            post(&router, &path, &json!({ "link_id": id }).to_string(), true).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["link"]["state"], "dismissed");
        assert_eq!(&fixture.link(id), &body["link"]);
        let (status, again) =
            post(&router, &path, &json!({ "link_id": id }).to_string(), true).await;
        assert_eq!(status, StatusCode::CONFLICT, "{again}");
    }
    owner.shutdown().unwrap();
}

#[tokio::test]
async fn checkoff_single_http_verify_marks_units_and_refuses_bad_requests_on_every_alias() {
    let fixture = Fixture::new();
    let printed = fixture.printed();
    let (owner, router) = fixture.open("true");
    let first = json!({ "link_id": "link-verify", "decisions": [
        { "part_id": 1, "unit_index": 1, "result": "confirmed" },
        { "part_id": 3, "unit_index": 0, "result": "rejected", "reason": "warping" },
    ]});
    for alias in ALIASES {
        let path = format!("{alias}/printer-checkoff/verify");
        let (status, _) = post(&router, &path, &first.to_string(), false).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path} needs a session");
        let (status, body) = post(&router, &path, "[]", true).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let (status, body) = post(&router, &path, r#"{"decisions":[]}"#, true).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["detail"], "link_id is required");
        let missing = json!({ "link_id": "missing", "decisions": first["decisions"] });
        let (status, body) = post(&router, &path, &missing.to_string(), true).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        let watching = json!({ "link_id": "link-watching", "decisions": first["decisions"] });
        let (status, body) = post(&router, &path, &watching.to_string(), true).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["detail"], "Link is not awaiting verify");
        let skipped = json!({ "link_id": "link-verify", "decisions": [
            { "part_id": 1, "unit_index": 2, "result": "confirmed" },
        ]});
        let (status, body) = post(&router, &path, &skipped.to_string(), true).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
    assert_eq!(fixture.printed(), printed, "every refusal writes nothing");
    assert_eq!(fixture.link("link-verify")["state"], "awaiting_verify");

    // A partial verify keeps the link open; the repeat is refused.
    let (status, body) = post(
        &router,
        "/api/v2/printer-checkoff/verify",
        &first.to_string(),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (&body["units_confirmed"], &body["units_rejected"]),
        (&json!(1), &json!(1))
    );
    assert_eq!(body["link"]["state"], "awaiting_verify");
    assert_eq!(body["outcomes"].as_array().unwrap().len(), 2);
    assert_eq!(fixture.printed(), printed + 1);
    let (status, body) = post(
        &router,
        "/printer-checkoff/verify",
        &first.to_string(),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        body["detail"],
        "All decisions must target pending units on this link"
    );
    assert_eq!(
        fixture.printed(),
        printed + 1,
        "a repeat counts nothing twice"
    );

    // A stale host file for an already printed unit confirms nothing new.
    let stale = json!({ "link_id": "link-stale-file", "decisions": [
        { "part_id": 1, "unit_index": 1, "result": "confirmed" },
    ]});
    let (status, body) = post(
        &router,
        "/api/v1/printer-checkoff/verify",
        &stale.to_string(),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["units_confirmed"], 0);
    assert_eq!(body["link"]["state"], "verified");
    assert_eq!(fixture.printed(), printed + 1);
    owner.shutdown().unwrap();
}

#[tokio::test]
async fn checkoff_single_http_verify_and_dismiss_are_absent_without_the_flag() {
    let fixture = Fixture::new();
    let (owner, router) = fixture.open("0");
    let before = (fixture.printed(), fixture.rows("spoolman_deductions"));
    for alias in ALIASES {
        for route in ["verify", "dismiss"] {
            let path = format!("{alias}/printer-checkoff/{route}");
            let (status, _) = post(&router, &path, r#"{"link_id":"link-verify"}"#, true).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        }
    }
    assert_eq!(
        before,
        (fixture.printed(), fixture.rows("spoolman_deductions"))
    );
    owner.shutdown().unwrap();
}
