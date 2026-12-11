//! GRE-2227 through the mounted farm routes: `GET /api/v2/schedule` refuses an
//! unsigned request and answers a signed-in one from SQLite alone.
use axum::http::StatusCode;
use checkoff_http::{Fixture, loopback, send};
use pp_api::farm::{Unwatched, farm_router};
use serde_json::json;
use std::sync::Arc;

#[path = "support/checkoff_http.rs"]
mod checkoff_http;
#[path = "../../pp-storage/tests/common/js_json.rs"]
mod js_json;

#[tokio::test]
async fn gre_2227_the_schedule_needs_a_session_and_lists_each_printer() {
    use pp_storage::auth::{AuthPolicy, FirstUserTenant, RegistrationPolicy, SessionTenantPolicy};
    let fixture = Fixture::new();
    let policy = AuthPolicy {
        registration: RegistrationPolicy::Open,
        session_tenant: SessionTenantPolicy::AccountTenant,
        first_user: FirstUserTenant::NewUser,
    };
    let (_owner, router) = fixture.open_with(|config, owner| {
        farm_router(
            config,
            owner.farm_reads(policy).unwrap(),
            Arc::new(Unwatched),
        )
    });

    for cookie in [None, Some("pp_session=not-a-session")] {
        let (status, _) = loopback::send(&router, "GET", "/api/v2/schedule", None, cookie).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{cookie:?}");
    }

    fixture
        .sql()
        .execute_batch(
            r#"INSERT INTO app_settings(tenant_id,key,value) VALUES('default','printer.fleet','[{"id":"p-1","name":"Mini"}]')
                 ON CONFLICT(tenant_id,key) DO UPDATE SET value=excluded.value;
               INSERT INTO printer_send_queue(tenant_id,position,id,filename,artifact_path,printer_id,match,wait_for_idle,start,state,created_at,updated_at,estimated_duration_seconds,estimated_grams)
                 VALUES('default',0,'q-1','gear.gcode','/a','p-1','pinned',1,0,'queued','2026-12-01T00:00:00.000Z','2026-12-01T00:00:00.000Z',5400,12.4);"#,
        )
        .unwrap();
    let (status, body) = send(&router, "GET", "/api/v2/schedule", "", true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["generated_at"]
            .as_str()
            .is_some_and(|at| at.ends_with('Z')),
        "{body}"
    );
    let printer = &body["printers"][0];
    assert_eq!(printer["printer_id"], "p-1", "{body}");
    let block = &printer["blocks"][0];
    let got = json!([block["id"], block["kind"], block["ordinal"], block["grams"]]);
    assert_eq!(got, json!(["q-1", "queued", 0, 12]), "{body}");
    assert_eq!(block["estimated_duration_seconds"], 5400, "{body}");
}
