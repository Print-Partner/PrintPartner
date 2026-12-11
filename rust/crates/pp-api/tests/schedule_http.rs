//! GRE-2227 through the mounted farm routes: `GET /api/v2/schedule` refuses an
//! unsigned request and answers a signed-in one from SQLite alone.
use axum::http::StatusCode;
use checkoff_http::{Fixture, send};
use pp_api::farm::{Unwatched, farm_router};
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

    let (status, _) = send(&router, "GET", "/api/v2/schedule", "", false).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = send(&router, "GET", "/api/v2/schedule", "", true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["generated_at"]
            .as_str()
            .is_some_and(|at| at.ends_with('Z')),
        "{body}"
    );
    let printers = body["printers"].as_array().unwrap();
    for printer in printers {
        for (ordinal, block) in printer["blocks"].as_array().unwrap().iter().enumerate() {
            assert_eq!(block["ordinal"], ordinal as u64, "{block}");
        }
    }
}
