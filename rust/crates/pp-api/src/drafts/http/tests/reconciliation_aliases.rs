//! T-61 (required units) route aliases (GRE-1178).
//! `PUT /plans/{id}/drafts/{draft_id}/reconciliation` and its `/api/v2` alias
//! switch together: with `PP_DESKTOP_REBUILD` off `draft_router` mounts
//! neither, and with it on both reach the one Rust writer. A key committed
//! through one alias replays through the other without a second row, and
//! another tenant's session writes nothing through either.
use super::*;
use axum::{body::to_bytes, http::Request};
use pp_storage::{
    Limits, WriterOwner,
    auth::{AuthPolicy, FirstUserTenant, RegistrationPolicy, SessionTenantPolicy},
};
use rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::path::Path;
use tower::ServiceExt;

const ORIGIN: &str = "http://127.0.0.1:4100";
const HOST: &str = "127.0.0.1:4100";
const FIXTURE: &[u8] =
    include_bytes!("../../../../../pp-storage/tests/fixtures/required-units/unchanged.db");
/// The fixture's open draft 2 of Build 1, before any selection.
const DIGEST: &str = "ae11e670337e3e5eab736b29b4e294edbea8b564661cf15972625783f8930ee3";
const OWNER: &str = "pp_session=required-unit-fixture-secret";
const OTHER: &str = "pp_session=other-tenant-secret";
const ROOT: &str = "/plans/1/drafts/2/reconciliation";
const V2: &str = "/api/v2/plans/1/drafts/2/reconciliation";

fn policy() -> AuthPolicy {
    AuthPolicy {
        registration: RegistrationPolicy::Open,
        session_tenant: SessionTenantPolicy::AccountTenant,
        first_user: FirstUserTenant::NewUser,
    }
}

/// The fixture with a second account, whose session is its own tenant.
fn database(directory: &Path) {
    std::fs::write(directory.join("print-partner.db"), FIXTURE).unwrap();
    Connection::open(directory.join("print-partner.db"))
        .unwrap()
        .execute_batch(&format!(
            "INSERT INTO users (id,email,display_name,is_admin,created_at) VALUES ('other','other@example.test','Other',0,'2026-12-01T12:00:00.000Z');
             INSERT INTO sessions (id,user_id,expires_at) VALUES ('{}','other','2099-01-01T00:00:00.000Z');",
            hex::encode(Sha256::digest("other-tenant-secret"))
        ))
        .unwrap();
}

fn router(owner: &WriterOwner, flag: Option<&str>) -> Router {
    crate::drafts::draft_router(
        crate::drafts::DraftHttpConfig::from_startup(ORIGIN, "default", flag).unwrap(),
        owner
            .working_drafts_with_observations(
                policy(),
                Arc::new(owner.source_reads().unwrap()),
                Default::default(),
            )
            .unwrap(),
        owner
            .rebuild_auth_with_policy(policy(), Default::default())
            .unwrap(),
    )
}

async fn send_loopback(
    router: &Router,
    path: &str,
    key: Option<&str>,
    digest: &str,
    cookie: &str,
) -> (u16, Value) {
    let body = json!({"expected_snapshot_digest": digest, "decisions": []}).to_string();
    let mut request = Request::builder()
        .method("PUT")
        .uri(path)
        .header("host", HOST)
        .header("origin", ORIGIN)
        .header("content-type", "application/json")
        .header("cookie", cookie);
    if let Some(key) = key {
        request = request.header("idempotency-key", key);
    }
    let mut request = request.body(Body::from(body)).unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 50_000))));
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), 1 << 22).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// Every row the reconciliation route can write, in a stable order.
fn written(directory: &Path) -> Vec<String> {
    let sql = Connection::open(directory.join("print-partner.db")).unwrap();
    [
        "SELECT id,tenant_id,state,lifecycle_version,digest_format,snapshot_digest,current_required_unit_reconciliation_id FROM plan_drafts ORDER BY id",
        "SELECT id,tenant_id,draft_id,actor_id,idempotency_key,payload_digest,result_kind,reconciliation_digest FROM plan_draft_required_unit_reconciliations ORDER BY id",
        "SELECT reconciliation_id,target_draft_part_id,unit_index,kind,required_unit_token FROM plan_draft_required_unit_assignments ORDER BY 1,2,3",
        "SELECT reconciliation_id,target_draft_part_id,kind FROM plan_draft_required_unit_decisions ORDER BY 1,2",
        "SELECT seq,tenant,event_type,aggregate_id,payload_json FROM domain_events ORDER BY seq",
    ]
    .iter()
    .flat_map(|query| {
        let mut statement = sql.prepare(query).unwrap();
        let columns = statement.column_count();
        statement
            .query_map([], |row| {
                (0..columns)
                    .map(|i| Ok(format!("{:?}", row.get_ref(i)?)))
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map(|row| format!("{query}: {}", row.join("|")))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<String>>>()
            .unwrap()
    })
    .collect()
}

/// The selected reconciliation's ID and its assignment tokens.
fn selection(directory: &Path) -> (i64, Vec<Option<String>>) {
    let sql = Connection::open(directory.join("print-partner.db")).unwrap();
    let id: i64 = sql
        .query_row(
            "SELECT current_required_unit_reconciliation_id FROM plan_drafts WHERE id=2",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let tokens = sql
        .prepare("SELECT required_unit_token FROM plan_draft_required_unit_assignments WHERE reconciliation_id=? ORDER BY target_draft_part_id,unit_index")
        .unwrap()
        .query_map([id], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    (id, tokens)
}

#[tokio::test]
async fn ticket_t_61_reconciliation_aliases_are_unmounted_while_the_flag_is_off() {
    for flag in [None, Some("0"), Some("false")] {
        let directory = tempfile::tempdir().unwrap();
        database(directory.path());
        let owner = WriterOwner::open(directory.path(), Limits::default())
            .unwrap()
            .0;
        let router = router(&owner, flag);
        let before = written(directory.path());
        for path in [ROOT, V2] {
            let (status, _) = send_loopback(&router, path, Some("flag-off"), DIGEST, OWNER).await;
            assert_eq!(status, 404, "{flag:?} {path} is mounted");
        }
        assert_eq!(written(directory.path()), before, "{flag:?} wrote rows");
        drop(router);
        owner.shutdown().unwrap();
    }
}

#[tokio::test]
async fn ticket_t_61_reconciliation_aliases_share_one_writer_while_the_flag_is_on() {
    for flag in ["1", "true"] {
        let directory = tempfile::tempdir().unwrap();
        let dir = directory.path();
        database(dir);
        let owner = WriterOwner::open(dir, Limits::default()).unwrap().0;
        let router = router(&owner, Some(flag));
        let untouched = written(dir);

        // Both aliases are mounted and refuse a request without a key.
        for path in [ROOT, V2] {
            let (status, _) = send_loopback(&router, path, None, DIGEST, OWNER).await;
            assert!(
                (400..500).contains(&status) && status != 404,
                "{flag} {path}: {status}"
            );
        }
        assert_eq!(written(dir), untouched);

        // Another tenant's session is refused on both aliases and writes nothing.
        for path in [ROOT, V2] {
            let (status, _) = send_loopback(&router, path, Some("shared"), DIGEST, OTHER).await;
            assert_eq!(
                status, 404,
                "{flag} {path} let another tenant reach Build 1"
            );
        }
        assert_eq!(written(dir), untouched);

        // Committed through the root alias, replayed through /api/v2.
        let (status, first) = send_loopback(&router, ROOT, Some("shared"), DIGEST, OWNER).await;
        assert_eq!(status, 200, "{first}");
        assert_eq!(
            first["reconciliation"],
            json!({"kind":"ready","reused_units":6,"new_units":0,"surplus_units":0})
        );
        let committed = (written(dir), selection(dir));
        assert_eq!(committed.1.1.len(), 6);
        assert!(committed.1.1.iter().all(Option::is_some));
        assert_eq!(
            send_loopback(&router, V2, Some("shared"), DIGEST, OWNER).await,
            (200, first.clone())
        );
        assert_eq!((written(dir), selection(dir)), committed);

        // Committed through /api/v2, replayed through the root alias.
        let digest = first["draft"]["snapshot_digest"].as_str().unwrap();
        let (status, second) = send_loopback(&router, V2, Some("reverse"), digest, OWNER).await;
        assert_eq!(status, 200, "{second}");
        assert_ne!(selection(dir).0, committed.1.0);
        assert_eq!(
            selection(dir).1,
            committed.1.1,
            "a reselection changed tokens"
        );
        let reversed = (written(dir), selection(dir));
        assert_eq!(
            send_loopback(&router, ROOT, Some("reverse"), digest, OWNER).await,
            (200, second)
        );
        assert_eq!((written(dir), selection(dir)), reversed);

        // The other tenant's own key of the same name reaches nothing either.
        for path in [ROOT, V2] {
            assert_eq!(
                send_loopback(&router, path, Some("reverse"), digest, OTHER)
                    .await
                    .0,
                404
            );
        }
        assert_eq!(written(dir), reversed.0);

        // One row per key: no alias wrote a second copy.
        let sql = Connection::open(dir.join("print-partner.db")).unwrap();
        let keys: Vec<(String, i64)> = sql
            .prepare("SELECT idempotency_key,COUNT(*) FROM plan_draft_required_unit_reconciliations GROUP BY tenant_id,actor_id,idempotency_key ORDER BY 1")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            keys,
            [
                ("baseline".into(), 1),
                ("reverse".into(), 1),
                ("shared".into(), 1)
            ]
        );
        drop(router);
        owner.shutdown().unwrap();
    }
}
