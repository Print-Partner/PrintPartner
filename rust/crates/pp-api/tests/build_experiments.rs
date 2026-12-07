#![cfg(feature = "desktop_rebuild")]
use pp_api::builds::{BuildHttpConfig, build_router};
use pp_storage::{Limits, WriterOwner};
use pp_testkit::{Installation, build_experiments as fixtures};
use rusqlite::Connection;
use serde_json::{Value, json};
#[path = "support/loopback.rs"]
mod loopback;

#[path = "support/auth_policy.rs"]
mod auth_policy;
use auth_policy::policy;

fn open() -> (Installation, WriterOwner, axum::Router) {
    let data = Installation::with_authenticated_fixture().unwrap();
    let owner = WriterOwner::open(data.path(), Limits::default()).unwrap().0;
    let router = router(&owner, Some("true"));
    (data, owner, router)
}

fn router(owner: &WriterOwner, flag: Option<&str>) -> axum::Router {
    build_router(
        BuildHttpConfig::from_startup(loopback::ORIGIN, "default", flag).unwrap(),
        owner.build_graph_with_policy(policy()).unwrap(),
    )
    .merge(pp_api::drafts::draft_router(
        pp_api::drafts::DraftHttpConfig::from_startup(loopback::ORIGIN, "default", flag).unwrap(),
        owner
            .working_drafts_with_observations(
                policy(),
                std::sync::Arc::new(owner.source_reads().unwrap()),
                Default::default(),
            )
            .unwrap(),
        owner
            .rebuild_auth_with_policy(policy(), Default::default())
            .unwrap(),
    ))
}

async fn send(router: &axum::Router, method: &str, path: &str, body: Option<&str>) -> (u16, Value) {
    let (status, body) = loopback::send(
        router,
        method,
        path,
        body,
        Some("pp_session=required-unit-fixture-secret"),
    )
    .await;
    (status.as_u16(), pp_api::problem::without_envelope(body))
}

fn bytes(data: &Installation) -> Vec<(String, Vec<u8>)> {
    ["print-partner.db", "print-partner.db-wal"]
        .into_iter()
        .map(|name| {
            (
                name.to_owned(),
                std::fs::read(data.path().join(name)).unwrap_or_default(),
            )
        })
        .collect()
}

#[tokio::test]
async fn duplicate_is_detached_and_parent_delete_writes_no_database_bytes() {
    let (data, owner, app) = open();
    let db = Connection::open(data.database_path()).unwrap();
    let baseline = fixtures::prepare_parent(&db).unwrap();
    let copied = send(
        &app,
        "POST",
        "/api/v2/plans/1/duplicate",
        Some(r#"{"name":"Alternative"}"#),
    )
    .await;
    assert_eq!(copied.0, 201, "{copied:?}");
    let build = copied.1["build_id"].as_i64().unwrap();
    let draft = copied.1["draft_id"].as_i64().unwrap();
    assert_eq!(copied.1["parent_build_id"], 1);
    fixtures::assert_detached(&db, build, draft, &baseline).unwrap();
    let before = bytes(&data);
    let refused = send(&app, "DELETE", "/api/v2/plans/1", None).await;
    assert_eq!(refused.0, 409);
    assert_eq!(refused.1["code"], "build_has_experiments");
    assert_eq!(
        refused.1["builds"],
        json!([{"build_id":build,"name":"Alternative"}])
    );
    assert_eq!(
        bytes(&data),
        before,
        "refusal preserves database and WAL bytes"
    );
    drop(app);
    drop(db);
    verify_restart_and_delete(&data, owner, build).await;
}

async fn verify_restart_and_delete(data: &Installation, owner: WriterOwner, build: i64) {
    owner.shutdown().unwrap();
    let owner = WriterOwner::open(data.path(), Limits::default()).unwrap().0;
    let db = Connection::open(data.database_path()).unwrap();
    fixtures::assert_restricted_and_archive(&db, build).unwrap();
    let app = router(&owner, Some("true"));
    assert_eq!(fixtures::manifest_count(&db, build).unwrap(), 1);
    assert_eq!(send(&app, "DELETE", "/plans/1", None).await.0, 409);
    assert_eq!(
        send(&app, "DELETE", &format!("/plans/{build}"), None)
            .await
            .0,
        204
    );
    assert_eq!(fixtures::manifest_count(&db, build).unwrap(), 0);
    assert_eq!(fixtures::manifest_count(&db, 1).unwrap(), 1);
    assert_eq!(send(&app, "DELETE", "/plans/1", None).await.0, 204);
    assert_eq!(fixtures::manifest_count(&db, 1).unwrap(), 0);
    drop(app);
    drop(db);
    owner.shutdown().unwrap();
}

#[tokio::test]
async fn duplicate_refuses_invalid_names_missing_builds_and_flag_off_without_writes() {
    let (data, owner, app) = open();
    let before = bytes(&data);
    for (path, body, status) in [
        ("/plans/1/duplicate", r#"{"name":""}"#, 400),
        (
            "/plans/1/duplicate",
            r#"{"name":"Legacy","clear_checkoff":true}"#,
            400,
        ),
        ("/plans/999/duplicate", r#"{"name":"Missing"}"#, 404),
        ("/api/v1/plans/1/duplicate", r#"{"name":"Legacy"}"#, 409),
        (
            "/plans/1/duplicate",
            r#"{"name":"X","parent_build_id":999}"#,
            400,
        ),
    ] {
        assert_eq!(
            send(&app, "POST", path, Some(body)).await.0,
            status,
            "{path}"
        );
    }
    let off = router(&owner, None);
    assert_eq!(
        send(
            &off,
            "POST",
            "/plans/1/duplicate",
            Some(r#"{"name":"Off"}"#)
        )
        .await
        .0,
        404
    );
    let unauth = loopback::send(
        &app,
        "POST",
        "/plans/1/duplicate",
        Some(r#"{"name":"No auth"}"#),
        None,
    )
    .await;
    assert_eq!(unauth.0.as_u16(), 401);
    assert_eq!(bytes(&data), before);
    drop(off);
    drop(app);
    owner.shutdown().unwrap();
}

#[tokio::test]
async fn experiment_accept_preview_refuses_order_authority_before_writing() {
    let (data, owner, app) = open();
    let db = Connection::open(data.database_path()).unwrap();
    fixtures::prepare_order_claim(&db).unwrap();
    let before = bytes(&data);
    let answer = send(&app, "GET", "/plans/1/drafts/2/accept-preview", None).await;
    assert_eq!(answer.0, 409, "{answer:?}");
    assert_eq!(answer.1["code"], "experiment_order_requires_promotion");
    assert_eq!(bytes(&data), before);
    drop(app);
    drop(db);
    owner.shutdown().unwrap();
}

#[tokio::test]
async fn duplicate_rolls_back_build_and_ancestry_when_draft_insert_fails() {
    let (data, owner, app) = open();
    let db = Connection::open(data.database_path()).unwrap();
    fixtures::prepare_parent(&db).unwrap();
    db.execute_batch("CREATE TRIGGER fail_experiment_draft BEFORE INSERT ON plan_drafts WHEN NEW.created_by='system:experiment' BEGIN SELECT RAISE(ABORT,'injected draft failure'); END;").unwrap();
    let before = bytes(&data);
    let answer = send(
        &app,
        "POST",
        "/plans/1/duplicate",
        Some(r#"{"name":"Failed copy"}"#),
    )
    .await;
    assert_eq!(answer.0, 500, "{answer:?}");
    assert_eq!(bytes(&data), before);
    assert_eq!(
        db.query_row::<i64, _, _>("SELECT count(*) FROM build_experiments", [], |r| r.get(0))
            .unwrap(),
        0
    );
    drop(app);
    drop(db);
    owner.shutdown().unwrap();
}

#[tokio::test]
async fn duplicate_refuses_a_taken_name_without_writes() {
    let (data, owner, app) = open();
    let body = Some(r#"{"name":"Taken"}"#);
    assert_eq!(send(&app, "POST", "/plans/1/duplicate", body).await.0, 201);
    let before = bytes(&data);
    let refused = send(&app, "POST", "/plans/1/duplicate", body).await;
    assert_eq!(refused.0, 409);
    assert_eq!(refused.1["code"], "duplicate_build_name");
    assert_eq!(bytes(&data), before);
    drop(app);
    owner.shutdown().unwrap();
}

#[tokio::test]
async fn duplicate_without_an_accepted_revision_has_no_draft() {
    let (data, owner, app) = open();
    let db = Connection::open(data.database_path()).unwrap();
    fixtures::unaccepted_parent(&db).unwrap();
    let copied = send(
        &app,
        "POST",
        "/plans/99/duplicate",
        Some(r#"{"name":"Empty experiment"}"#),
    )
    .await;
    assert_eq!(copied.0, 201, "{copied:?}");
    assert_eq!(copied.1["parent_build_id"], 99);
    assert!(copied.1["draft_id"].is_null());
    drop(db);
    drop(app);
    owner.shutdown().unwrap();
}

#[tokio::test]
async fn experiment_accept_refuses_an_order_and_accepts_without_one() {
    for order in [Some("PO-9"), None] {
        let (data, owner, app) = open();
        let db = Connection::open(data.database_path()).unwrap();
        fixtures::prepare_order_claim(&db).unwrap();
        fixtures::set_experiment_order(&db, order).unwrap();
        let workspace = send(&app, "GET", "/plans/1/drafts/2", None).await;
        assert_eq!(workspace.0, 200);
        let draft = &workspace.1["draft"];
        let body = json!({"expected_snapshot_digest": draft["snapshot_digest"],
            "expected_lifecycle_version": draft["lifecycle_version"],
            "expected_base": draft["base"], "expected_header_version":1,
            "remap_checkoff_links":false});
        let before = bytes(&data);
        let (status, answer) = loopback::send_with_headers(
            &app,
            "POST",
            "/api/v2/plans/1/drafts/2/apply",
            Some("application/json"),
            serde_json::to_vec(&body).unwrap(),
            Some("pp_session=required-unit-fixture-secret"),
            &[("idempotency-key", "experiment-accept")],
        )
        .await;
        let answer = pp_api::problem::without_envelope(answer);
        if order.is_some() {
            assert_eq!(status.as_u16(), 409, "{answer:?}");
            assert_eq!(answer["code"], "experiment_order_requires_promotion");
            assert_eq!(bytes(&data), before);
        } else {
            assert_eq!(status.as_u16(), 200, "{answer:?}");
            assert_eq!(answer["draft_id"], 2);
            assert_eq!(answer["plan_version"], 2);
            fixtures::assert_experiment_accepted(&db, answer["revision_id"].as_i64().unwrap())
                .unwrap();
        }
        drop(db);
        drop(app);
        owner.shutdown().unwrap();
    }
}

#[tokio::test]
async fn promote_transfers_order_retires_parent_and_unblocks_accept() {
    let (data, owner, app) = open();
    let db = Connection::open(data.database_path()).unwrap();
    fixtures::prepare_parent(&db).unwrap();
    db.execute(
        "UPDATE build_profiles SET order_number='ORD-100' WHERE id=1",
        [],
    )
    .unwrap();
    let copied = send(
        &app,
        "POST",
        "/api/v2/plans/1/duplicate",
        Some(r#"{"name":"Promoted Child"}"#),
    )
    .await;
    assert_eq!(copied.0, 201, "{copied:?}");
    let child = copied.1["build_id"].as_i64().unwrap();
    let draft = copied.1["draft_id"].as_i64().unwrap();

    // Save draft header proposing ORD-100 on the unpromoted experiment.
    let (h_status, h_body) = loopback::send_with_headers(
        &app,
        "PUT",
        &format!("/api/v2/plans/{child}/drafts/header"),
        Some("application/json"),
        serde_json::to_vec(&json!({
            "expected_base": {"revision_id": null, "plan_version": 0},
            "expected_draft": {
                "draft_id": draft,
                "state": "open",
                "lifecycle_version": 0,
                "snapshot_digest": send(&app, "GET", &format!("/plans/{child}/drafts/{draft}"), None).await.1["draft"]["snapshot_digest"],
                "base": {"revision_id": null, "plan_version": 0}
            },
            "expected_header_version": null,
            "header": {"name": "Promoted Child", "order_number": "ORD-100", "customer": null, "due_date": null}
        }))
        .unwrap(),
        Some("pp_session=required-unit-fixture-secret"),
        &[("idempotency-key", "promote-header-save")],
    )
    .await;
    assert_eq!(h_status.as_u16(), 200, "{h_body}");

    // Before promotion, Accept preview is blocked by experiment_order_requires_promotion.
    let preview_blocked = send(
        &app,
        "GET",
        &format!("/api/v2/plans/{child}/drafts/{draft}/accept-preview"),
        None,
    )
    .await;
    assert_eq!(preview_blocked.0, 409, "{preview_blocked:?}");
    assert_eq!(
        preview_blocked.1["code"],
        "experiment_order_requires_promotion"
    );

    // Empty POST body promotes and inherits parent's order number atomically.
    let promoted = send(
        &app,
        "POST",
        &format!("/api/v2/plans/{child}/promote"),
        None,
    )
    .await;
    assert_eq!(promoted.0, 200, "{promoted:?}");
    assert_eq!(promoted.1["profile"]["id"], child);
    assert_eq!(promoted.1["profile"]["order_number"], "ORD-100");
    assert!(promoted.1["profile"]["archived_at"].is_null());
    assert_eq!(promoted.1["parent"]["id"], 1);
    assert!(promoted.1["parent"]["order_number"].is_null());
    assert!(promoted.1["parent"]["archived_at"].is_string());

    // Parent row and build_experiments lineage link remain intact with promoted_at set.
    let (parent_id, promoted_at): (i64, Option<String>) = db
        .query_row(
            "SELECT parent_build_id, promoted_at FROM build_experiments WHERE build_id=?1",
            [child],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(parent_id, 1);
    assert!(promoted_at.is_some());

    // Re-promoting is refused cleanly.
    let again = send(
        &app,
        "POST",
        &format!("/api/v2/plans/{child}/promote"),
        Some("{}"),
    )
    .await;
    assert_eq!(again.0, 409, "{again:?}");
    assert_eq!(again.1["code"], "experiment_already_promoted");

    // Accept preview and Accept now succeed on the promoted experiment.
    let workspace = send(&app, "GET", &format!("/plans/{child}/drafts/{draft}"), None).await;
    assert_eq!(workspace.0, 200);
    let d = &workspace.1["draft"];
    let accept_body = json!({
        "expected_snapshot_digest": d["snapshot_digest"],
        "expected_lifecycle_version": d["lifecycle_version"],
        "expected_base": d["base"],
        "expected_header_version": 1,
        "remap_checkoff_links": false
    });
    let (status, applied) = loopback::send_with_headers(
        &app,
        "POST",
        &format!("/api/v2/plans/{child}/drafts/{draft}/apply"),
        Some("application/json"),
        serde_json::to_vec(&accept_body).unwrap(),
        Some("pp_session=required-unit-fixture-secret"),
        &[("idempotency-key", "promoted-accept")],
    )
    .await;
    assert_eq!(status.as_u16(), 200, "{applied}");
    let final_order: Option<String> = db
        .query_row(
            "SELECT order_number FROM build_profiles WHERE id=?1",
            [child],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(final_order.as_deref(), Some("ORD-100"));

    drop(db);
    drop(app);
    owner.shutdown().unwrap();
}

#[tokio::test]
async fn promote_supports_override_blocks_unpromoted_sibling_and_guards_refusals() {
    let (data, owner, app) = open();
    let db = Connection::open(data.database_path()).unwrap();
    fixtures::prepare_parent(&db).unwrap();
    db.execute(
        "UPDATE build_profiles SET order_number='ORD-100' WHERE id=1",
        [],
    )
    .unwrap();
    let child_a = send(
        &app,
        "POST",
        "/api/v2/plans/1/duplicate",
        Some(r#"{"name":"Sibling A"}"#),
    )
    .await
    .1["build_id"]
        .as_i64()
        .unwrap();
    let child_b_res = send(
        &app,
        "POST",
        "/api/v2/plans/1/duplicate",
        Some(r#"{"name":"Sibling B"}"#),
    )
    .await;
    let child_b = child_b_res.1["build_id"].as_i64().unwrap();
    let draft_b = child_b_res.1["draft_id"].as_i64().unwrap();

    // Third active Build holding ORD-300.
    db.execute(
        "INSERT INTO build_profiles(tenant_id,name,order_number) VALUES('default','Third','ORD-300')",
        [],
    )
    .unwrap();
    let third_id = db.last_insert_rowid();

    let before = bytes(&data);
    // Refusals that write nothing:
    assert_eq!(
        send(&app, "POST", "/api/v1/plans/1/promote", Some("{}"))
            .await
            .0,
        409
    );
    assert_eq!(
        send(&app, "POST", "/api/v2/plans/1/promote", Some("{}"))
            .await
            .1["code"],
        "not_an_experiment"
    );
    assert_eq!(
        send(&app, "POST", "/api/v2/plans/999/promote", Some("{}"))
            .await
            .0,
        404
    );
    assert_eq!(
        send(
            &app,
            "POST",
            &format!("/api/v2/plans/{child_a}/promote"),
            Some(r#"{"order_number":"   "}"#),
        )
        .await
        .0,
        400
    );
    assert_eq!(
        send(
            &app,
            "POST",
            &format!("/api/v2/plans/{child_a}/promote"),
            Some(r#"{"expected_parent_version":99}"#),
        )
        .await
        .1["code"],
        "stale_parent_authority"
    );
    let conflict = send(
        &app,
        "POST",
        &format!("/api/v2/plans/{child_a}/promote"),
        Some(r#"{"order_number":"ord-300"}"#),
    )
    .await;
    assert_eq!(conflict.0, 409, "{conflict:?}");
    assert_eq!(conflict.1["code"], "duplicate_order");
    assert_eq!(conflict.1["builds"][0]["profile_id"], third_id);

    let off = router(&owner, None);
    assert_eq!(
        send(
            &off,
            "POST",
            &format!("/plans/{child_a}/promote"),
            Some("{}")
        )
        .await
        .0,
        404
    );
    drop(off);
    assert_eq!(
        loopback::send(
            &app,
            "POST",
            &format!("/api/v2/plans/{child_a}/promote"),
            Some("{}"),
            None,
        )
        .await
        .0
        .as_u16(),
        401
    );
    assert_eq!(bytes(&data), before);

    // Promote sibling A with explicit override ORD-200.
    let promoted = send(
        &app,
        "POST",
        &format!("/api/v2/plans/{child_a}/promote"),
        Some(r#"{"order_number":"ORD-200","expected_parent_version":1}"#),
    )
    .await;
    assert_eq!(promoted.0, 200, "{promoted:?}");
    assert_eq!(promoted.1["profile"]["order_number"], "ORD-200");
    assert!(promoted.1["parent"]["order_number"].is_null());
    assert!(promoted.1["parent"]["archived_at"].is_string());

    // Unpromoted sibling B cannot promote once parent is archived.
    let sib_promote = send(
        &app,
        "POST",
        &format!("/api/v2/plans/{child_b}/promote"),
        Some("{}"),
    )
    .await;
    assert_eq!(sib_promote.0, 409, "{sib_promote:?}");
    assert_eq!(sib_promote.1["code"], "parent_already_archived");

    // Unpromoted sibling B still cannot accept an order number.
    let snap_b = send(
        &app,
        "GET",
        &format!("/plans/{child_b}/drafts/{draft_b}"),
        None,
    )
    .await
    .1["draft"]["snapshot_digest"]
        .clone();
    let _ = loopback::send_with_headers(
        &app,
        "PUT",
        &format!("/api/v2/plans/{child_b}/drafts/header"),
        Some("application/json"),
        serde_json::to_vec(&json!({
            "expected_base": {"revision_id": null, "plan_version": 0},
            "expected_draft": {
                "draft_id": draft_b,
                "state": "open",
                "lifecycle_version": 0,
                "snapshot_digest": snap_b,
                "base": {"revision_id": null, "plan_version": 0}
            },
            "expected_header_version": null,
            "header": {"name": "Sibling B", "order_number": "ORD-400", "customer": null, "due_date": null}
        }))
        .unwrap(),
        Some("pp_session=required-unit-fixture-secret"),
        &[("idempotency-key", "sib-b-header")],
    )
    .await;
    let sib_preview = send(
        &app,
        "GET",
        &format!("/api/v2/plans/{child_b}/drafts/{draft_b}/accept-preview"),
        None,
    )
    .await;
    assert_eq!(sib_preview.0, 409, "{sib_preview:?}");
    assert_eq!(sib_preview.1["code"], "experiment_order_requires_promotion");

    drop(db);
    drop(app);
    owner.shutdown().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn promote_two_sibling_experiments_concurrently_allows_at_most_one() {
    let (data, owner, app) = open();
    let db = Connection::open(data.database_path()).unwrap();
    fixtures::prepare_parent(&db).unwrap();
    db.execute(
        "UPDATE build_profiles SET order_number='ORD-100' WHERE id=1",
        [],
    )
    .unwrap();
    let child_a = send(
        &app,
        "POST",
        "/api/v2/plans/1/duplicate",
        Some(r#"{"name":"Race A"}"#),
    )
    .await
    .1["build_id"]
        .as_i64()
        .unwrap();
    let child_b = send(
        &app,
        "POST",
        "/api/v2/plans/1/duplicate",
        Some(r#"{"name":"Race B"}"#),
    )
    .await
    .1["build_id"]
        .as_i64()
        .unwrap();

    let path_a = format!("/api/v2/plans/{child_a}/promote");
    let path_b = format!("/api/v2/plans/{child_b}/promote");
    let (res_a, res_b) = tokio::join!(
        send(&app, "POST", &path_a, Some("{}")),
        send(&app, "POST", &path_b, Some("{}")),
    );
    let statuses = [res_a.0, res_b.0];
    assert!(
        statuses == [200, 409] || statuses == [409, 200],
        "expected one 200 and one 409, got {res_a:?} vs {res_b:?}"
    );
    let holders: i64 = db
        .query_row(
            "SELECT count(*) FROM build_profiles WHERE order_number='ORD-100' AND archived_at IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(holders, 1);
    let promoted_count: i64 = db
        .query_row(
            "SELECT count(*) FROM build_experiments WHERE promoted_at IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(promoted_count, 1);

    drop(db);
    drop(app);
    owner.shutdown().unwrap();
}

#[tokio::test]
async fn promote_rolls_back_parent_retire_and_order_when_experiment_update_fails() {
    let (data, owner, app) = open();
    let db = Connection::open(data.database_path()).unwrap();
    fixtures::prepare_parent(&db).unwrap();
    db.execute(
        "UPDATE build_profiles SET order_number='ORD-100' WHERE id=1",
        [],
    )
    .unwrap();
    let child = send(
        &app,
        "POST",
        "/api/v2/plans/1/duplicate",
        Some(r#"{"name":"Rollback Child"}"#),
    )
    .await
    .1["build_id"]
        .as_i64()
        .unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_promote_stamp BEFORE UPDATE OF promoted_at ON build_experiments
         BEGIN SELECT RAISE(ABORT, 'injected promote failure'); END;",
    )
    .unwrap();
    let before = bytes(&data);
    let answer = send(
        &app,
        "POST",
        &format!("/api/v2/plans/{child}/promote"),
        Some("{}"),
    )
    .await;
    assert_eq!(answer.0, 500, "{answer:?}");
    assert_eq!(bytes(&data), before);
    let parent: (Option<String>, Option<String>) = db
        .query_row(
            "SELECT order_number, archived_at FROM build_profiles WHERE id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(parent, (Some("ORD-100".into()), None));
    let child_row: (Option<String>, Option<String>) = db
        .query_row(
            "SELECT order_number, archived_at FROM build_profiles WHERE id=?1",
            [child],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(child_row, (None, None));
    let promoted_at: Option<String> = db
        .query_row(
            "SELECT promoted_at FROM build_experiments WHERE build_id=?1",
            [child],
            |r| r.get(0),
        )
        .unwrap();
    assert!(promoted_at.is_none());

    drop(db);
    drop(app);
    owner.shutdown().unwrap();
}

async fn dup(app: &axum::Router, id: i64, name: &str) -> (i64, Option<i64>) {
    let body = json!({"name": name}).to_string();
    let r = send(
        app,
        "POST",
        &format!("/api/v2/plans/{id}/duplicate"),
        Some(&body),
    )
    .await;
    assert_eq!(r.0, 201, "{r:?}");
    (r.1["build_id"].as_i64().unwrap(), r.1["draft_id"].as_i64())
}

async fn prom(app: &axum::Router, id: &str, body: &str) -> (u16, Value) {
    send(
        app,
        "POST",
        &format!("/api/v2/plans/{id}/promote"),
        Some(body),
    )
    .await
}

async fn save_hdr(
    app: &axum::Router,
    build: i64,
    key: &str,
    base: Value,
    draft: Option<&Value>,
    order: &str,
) -> (u16, Value) {
    let de = draft.map(|d| json!({"draft_id": d["draft_id"], "state": d["state"], "lifecycle_version": d["lifecycle_version"], "snapshot_digest": d["snapshot_digest"], "base": d["base"]}));
    let payload = json!({"expected_base": base, "expected_draft": de, "expected_header_version": null, "header": {"name": format!("H-{build}"), "order_number": order, "customer": null, "due_date": null}});
    let path = format!("/api/v2/plans/{build}/drafts/header");
    let hdrs = [("idempotency-key", key)];
    let (st, res) = loopback::send_with_headers(
        app,
        "PUT",
        &path,
        Some("application/json"),
        serde_json::to_vec(&payload).unwrap(),
        Some("pp_session=required-unit-fixture-secret"),
        &hdrs,
    )
    .await;
    (st.as_u16(), pp_api::problem::without_envelope(res))
}

async fn accept_draft(
    app: &axum::Router,
    build: i64,
    draft: i64,
    key: &str,
    hdr: Option<u32>,
) -> (u16, Value) {
    let d = send(app, "GET", &format!("/plans/{build}/drafts/{draft}"), None)
        .await
        .1["draft"]
        .clone();
    let payload = json!({"expected_snapshot_digest": d["snapshot_digest"], "expected_lifecycle_version": d["lifecycle_version"], "expected_base": d["base"], "expected_header_version": hdr, "remap_checkoff_links": false});
    let path = format!("/api/v2/plans/{build}/drafts/{draft}/apply");
    let hdrs = [("idempotency-key", key)];
    let (st, res) = loopback::send_with_headers(
        app,
        "POST",
        &path,
        Some("application/json"),
        serde_json::to_vec(&payload).unwrap(),
        Some("pp_session=required-unit-fixture-secret"),
        &hdrs,
    )
    .await;
    (st.as_u16(), pp_api::problem::without_envelope(res))
}

#[tokio::test]
async fn promote_covers_parent_draft_checkoff_accepted_child_and_no_draft_child() {
    let data = Installation::with_authenticated_fixture().unwrap();
    std::fs::create_dir_all(data.path().join("repos/1/revisions/fixture")).unwrap();
    let owner = WriterOwner::open(data.path(), Limits::default()).unwrap().0;
    let app = router(&owner, Some("true"));
    let db = Connection::open(data.database_path()).unwrap();
    fixtures::prepare_parent(&db).unwrap();
    db.execute(
        "UPDATE build_profiles SET order_number='ORD-100' WHERE id=1",
        [],
    )
    .unwrap();

    // Parent has remaining Checkoff units (direct archive 400) and open draft 2 proposing an order.
    assert_eq!(
        send(&app, "POST", "/api/v2/plans/1/archive", Some("{}"))
            .await
            .0,
        400
    );
    let pd = send(&app, "GET", "/api/v2/plans/1/drafts/2", None).await.1["draft"].clone();
    assert_eq!(
        save_hdr(&app, 1, "p-open", pd["base"].clone(), Some(&pd), "ORD-P")
            .await
            .0,
        200
    );

    // Child 1 accepts a plan (no order) BEFORE promotion, promotes with override, then accepts ORD-201.
    let (child, draft) = dup(&app, 1, "AccChild").await;
    let first = accept_draft(&app, child, draft.unwrap(), "c1-acc1", None).await;
    assert_eq!(first.0, 200, "{first:?}");
    let rev1 = first.1["revision_id"].as_i64().unwrap();

    let p = send(
        &app,
        "POST",
        &format!("/plans/{child}/promote"),
        Some(r#"{"order_number":"ORD-200"}"#),
    )
    .await;
    assert_eq!(p.0, 200, "{p:?}");
    assert_eq!(p.1["profile"]["order_number"], "ORD-200");
    assert!(p.1["parent"]["order_number"].is_null() && p.1["parent"]["archived_at"].is_string());
    assert!(
        p.1["parent"]["accepted_progress"]["remaining_units"]
            .as_i64()
            .unwrap()
            > 0
    );
    let prev = send(&app, "GET", "/api/v2/plans/1/drafts/2/accept-preview", None).await;
    assert_eq!(prev.0, 409);
    assert_eq!(prev.1["code"], "build_archived");

    let base1 = json!({"revision_id": rev1, "plan_version": 1});
    let h2 = save_hdr(&app, child, "c1-h2", base1, None, "ORD-201").await;
    assert_eq!(h2.0, 200, "{h2:?}");
    let draft2 = h2.1["receipt"]["draft_id"].as_i64().unwrap();
    let second = accept_draft(&app, child, draft2, "c1-acc2", Some(1)).await;
    assert_eq!(second.0, 200, "{second:?}");
    assert_eq!(second.1["plan_version"], 2);

    // Child with NO draft (from unaccepted parent) promotes cleanly with 4096-char order.
    let uid = send(
        &app,
        "POST",
        "/api/v2/plans",
        Some(r#"{"name":"Unacc","base_project_id":1}"#),
    )
    .await
    .1["id"]
        .as_i64()
        .unwrap();
    let (nd_id, nd_draft) = dup(&app, uid, "NoDraft").await;
    assert!(nd_draft.is_none());
    let max_order = "a".repeat(4096);
    let pe = prom(
        &app,
        &nd_id.to_string(),
        &json!({"order_number": max_order}).to_string(),
    )
    .await;
    assert_eq!(pe.0, 200, "{pe:?}");
    assert_eq!(pe.1["profile"]["order_number"], max_order);
    drop(db);
    drop(app);
    owner.shutdown().unwrap();
}

#[tokio::test]
async fn promote_order_normalization_schema_56_upgrade_and_input_validation_edges() {
    let (data, owner, app) = open();
    let db = Connection::open(data.database_path()).unwrap();
    fixtures::prepare_parent(&db).unwrap(); // Parent 1 holds "PO-7"
    db.execute("INSERT INTO build_profiles(tenant_id,name,order_number,archived_at) VALUES('default','ArchDup',' po-7 ','2026-01-01T00:00:00Z')", []).unwrap();
    db.execute("INSERT INTO build_profiles(tenant_id,name,order_number) VALUES('default','Active8','PO  8')", []).unwrap();
    let eight_id = db.last_insert_rowid();
    let (child, draft) = dup(&app, 1, "Pre57").await;
    let draft = draft.unwrap();
    let d = send(&app, "GET", &format!("/plans/{child}/drafts/{draft}"), None)
        .await
        .1["draft"]
        .clone();
    assert_eq!(
        save_hdr(
            &app,
            child,
            "pre57-h",
            json!({"revision_id": null, "plan_version": 0}),
            Some(&d),
            "PO-7"
        )
        .await
        .0,
        200
    );
    drop(app);
    drop(db);
    owner.shutdown().unwrap();

    // Rewind Schema 57 -> 56 with existing build_experiments row intact, then reopen to upgrade.
    let db = Connection::open(data.database_path()).unwrap();
    db.execute_batch("ALTER TABLE build_experiments DROP COLUMN promoted_at; UPDATE app_settings SET value='56' WHERE tenant_id='default' AND key='schema_version';").unwrap();
    drop(db);
    let (owner, ready) = WriterOwner::open(data.path(), Limits::default()).unwrap();
    assert_eq!((ready.version, ready.previous_version), (57, 56));
    let db = Connection::open(data.database_path()).unwrap();
    let pre: Option<String> = db
        .query_row(
            "SELECT promoted_at FROM build_experiments WHERE build_id=?1",
            [child],
            |r| r.get(0),
        )
        .unwrap();
    assert!(pre.is_none());

    let app = router(&owner, Some("true"));
    let blocked = send(
        &app,
        "GET",
        &format!("/api/v2/plans/{child}/drafts/{draft}/accept-preview"),
        None,
    )
    .await;
    assert_eq!(blocked.0, 409);
    assert_eq!(blocked.1["code"], "experiment_order_requires_promotion");

    let cid = child.to_string();
    let p_path = format!("/api/v2/plans/{child}/promote");
    for bytes in [b"{bad".as_slice(), b"".as_slice()] {
        let res = loopback::send_as(
            &app,
            "POST",
            &p_path,
            Some("application/json"),
            bytes.to_vec(),
            Some("pp_session=required-unit-fixture-secret"),
        )
        .await;
        assert_eq!(res.0.as_u16(), 400);
    }
    for body in [
        r#"{"order_number":"ORD-1","force":true}"#.to_owned(),
        r#"{"order_number":123}"#.to_owned(),
        r#"{"expected_parent_version":"1"}"#.to_owned(),
        json!({"order_number": "\t\u{feff}\u{2028}\u{3000}"}).to_string(),
        json!({"order_number": "a".repeat(4097)}).to_string(),
    ] {
        assert_eq!(prom(&app, &cid, &body).await.0, 400, "{body}");
    }
    for bad_id in ["0", "-1", "abc"] {
        assert_eq!(prom(&app, bad_id, "{}").await.0, 404);
    }
    let off = router(&owner, Some("0"));
    assert_eq!(prom(&off, &cid, "{}").await.0, 404);
    drop(off);

    let c8 = prom(&app, &cid, r#"{"order_number":" po\t8 "}"#).await;
    assert_eq!(c8.0, 409);
    assert_eq!(c8.1["builds"][0]["profile_id"], eight_id);
    db.execute("INSERT INTO build_profiles(tenant_id,name,order_number) VALUES('default','ActDup',' po-7 ')", []).unwrap();
    let dup_id = db.last_insert_rowid();
    for body in ["{}", r#"{"order_number":"po-7"}"#] {
        let res = prom(&app, &cid, body).await;
        assert_eq!(res.0, 409);
        assert_eq!(res.1["builds"][0]["profile_id"], dup_id);
    }
    db.execute(
        "UPDATE build_profiles SET archived_at='2026-01-02T00:00:00Z' WHERE id=?1",
        [dup_id],
    )
    .unwrap();
    let ok = prom(
        &app,
        &cid,
        &json!({"order_number": "\u{feff} po-7 \u{3000}"}).to_string(),
    )
    .await;
    assert_eq!(ok.0, 200, "{ok:?}");
    assert_eq!(ok.1["profile"]["order_number"], "po-7");
    assert_eq!(
        accept_draft(&app, child, draft, "pre57-accept", Some(1))
            .await
            .0,
        200
    );
    drop(db);
    drop(app);
    owner.shutdown().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn promote_and_delete_parent_or_self_race_stress_preserves_invariants() {
    let (data, owner, app) = open();
    let db = Connection::open(data.database_path()).unwrap();
    fixtures::prepare_parent(&db).unwrap();
    for i in 0..8 {
        let body = json!({"name": format!("SP-{i}")}).to_string();
        let pid = send(&app, "POST", "/api/v2/plans", Some(&body)).await.1["id"]
            .as_i64()
            .unwrap();
        let order = format!("STRESS-{i}");
        db.execute(
            "UPDATE build_profiles SET order_number=?1 WHERE id=?2",
            rusqlite::params![order, pid],
        )
        .unwrap();
        let (ca, _) = dup(&app, pid, &format!("SA-{i}")).await;
        let (cb, _) = dup(&app, pid, &format!("SB-{i}")).await;
        let (cas, cbs, dp) = (
            ca.to_string(),
            cb.to_string(),
            format!("/api/v2/plans/{pid}"),
        );
        let (r1, r2, r3, rd) = tokio::join!(
            prom(&app, &cas, "{}"),
            prom(&app, &cas, "{}"),
            prom(&app, &cbs, "{}"),
            send(&app, "DELETE", &dp, None)
        );
        assert_eq!(rd.0, 409);
        assert_eq!(rd.1["code"], "build_has_experiments");
        let st = [r1.0, r2.0, r3.0];
        assert_eq!(st.iter().filter(|&&s| s == 200).count(), 1, "{st:?}");
        assert_eq!(st.iter().filter(|&&s| s == 409).count(), 2, "{st:?}");
        let active: i64 = db
            .query_row(
                "SELECT count(*) FROM build_profiles WHERE order_number=?1 AND archived_at IS NULL",
                [&order],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(active, 1);
    }
    drop(db);
    drop(app);
    owner.shutdown().unwrap();
}
