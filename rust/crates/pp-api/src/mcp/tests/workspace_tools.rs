//! Behavioral tests for GRE-2061 read-only MCP tools:
//! `analyze_stl_mesh`, `check_hardware_interfaces`, `get_job_status`, and
//! `get_workflow_help`.

use super::reads::{assert_needs_key, call, pairs, session, tool};
use super::*;
use pp_storage::jobs::{
    Credential as JobCredential, Outcome as JobOutcome, Payload, UserOperation,
};

const SOURCE_SEED: &str = r#"
INSERT INTO projects (id, tenant_id, name, url, source_kind) VALUES
  (10, 'default', 'Mesh Kit', '', 'local'),
  (11, 'default', 'Unsynced Kit', '', 'local'),
  (12, 'foreign', 'Foreign Kit', '', 'local');
INSERT INTO source_revisions
  (id, tenant_id, project_id, upstream_revision_key, manifest_digest, snapshot_locator, synced_at)
VALUES
  (100, 'default', 10, 'r1', 'd1', '10/revisions/r1', '2026-11-12T00:00:00.000Z'),
  (101, 'foreign', 12, 'r1', 'd2', '12/revisions/r1', '2026-11-12T00:00:00.000Z');
UPDATE projects SET current_source_revision_id = 100 WHERE id = 10;
UPDATE projects SET current_source_revision_id = 101 WHERE id = 12;
"#;

fn closed_tetrahedron_ascii() -> String {
    let faces = [
        [[0, 0, 0], [2, 0, 0], [0, 3, 0]],
        [[0, 0, 0], [0, 0, 4], [2, 0, 0]],
        [[0, 0, 0], [0, 3, 0], [0, 0, 4]],
        [[2, 0, 0], [0, 0, 4], [0, 3, 0]],
    ];
    let body = faces
        .into_iter()
        .map(|face| {
            let vertices = face
                .into_iter()
                .map(|[x, y, z]| format!("vertex {x} {y} {z}"))
                .collect::<Vec<_>>()
                .join("\n");
            format!("facet normal 0 0 0\nouter loop\n{vertices}\nendloop\nendfacet")
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!("solid tetrahedron\n{body}\nendsolid tetrahedron\n")
}

fn binary_single_triangle(coords: [f32; 9]) -> Vec<u8> {
    let mut bytes = vec![0u8; 134];
    bytes[80..84].copy_from_slice(&1u32.to_le_bytes());
    for (idx, value) in coords.into_iter().enumerate() {
        let start = 96 + idx * 4;
        bytes[start..start + 4].copy_from_slice(&value.to_le_bytes());
    }
    bytes
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn analyze_stl_mesh_inspects_bounded_source_geometry_and_blocks_escapes() {
    let server = McpServer::seeded(SOURCE_SEED).await;
    let (_, key) = server.create_key().await;
    let headers = session(&server, &format!("Bearer {key}")).await;

    let rev_root = server._directory.join("repos/10/revisions/r1");
    let foreign_root = server._directory.join("repos/12/revisions/r1");
    let outside_dir = server._directory.join("outside");
    std::fs::create_dir_all(&rev_root).unwrap();
    std::fs::create_dir_all(&foreign_root).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();

    let ascii = closed_tetrahedron_ascii();
    std::fs::write(rev_root.join("closed.stl"), &ascii).unwrap();
    std::fs::write(
        rev_root.join("open.stl"),
        binary_single_triangle([0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 3.0, 4.0]),
    )
    .unwrap();
    std::fs::write(
        rev_root.join("flat.stl"),
        binary_single_triangle([0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 3.0, 0.0]),
    )
    .unwrap();
    std::fs::write(rev_root.join("invalid.stl"), b"not an STL").unwrap();
    std::fs::write(foreign_root.join("secret.stl"), &ascii).unwrap();
    std::fs::write(outside_dir.join("outside.stl"), &ascii).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(outside_dir.join("outside.stl"), rev_root.join("escape.stl"))
            .unwrap();
        std::os::unix::fs::symlink(&outside_dir, rev_root.join("escape-dir")).unwrap();
    }

    assert_needs_key(
        &server,
        "analyze_stl_mesh",
        json!({ "source_id": 10, "path": "closed.stl" }),
    )
    .await;

    for missing in [json!({}), json!({ "source_id": 10, "path": " \n " })] {
        let (body, is_error) = tool(&server, &headers, "analyze_stl_mesh", missing).await;
        assert!(is_error);
        assert_eq!(body, json!({ "error": "path required" }));
    }

    // Without a valid positive source_id, arbitrary paths are never probed.
    for no_source in [
        json!({ "path": "closed.stl" }),
        json!({ "source_id": "invalid", "path": "closed.stl" }),
        json!({ "source_id": 0, "path": "closed.stl" }),
        json!({ "path": outside_dir.join("outside.stl").to_string_lossy() }),
    ] {
        let (body, is_error) = tool(&server, &headers, "analyze_stl_mesh", no_source).await;
        assert!(is_error);
        assert_eq!(body, json!({ "error": "STL path not found" }));
    }

    // Missing, unsynchronized, or foreign-tenant Sources refuse without leaking content.
    for id in [11, 12, 999_999] {
        let (body, is_error) = tool(
            &server,
            &headers,
            "analyze_stl_mesh",
            json!({ "source_id": id, "path": "secret.stl" }),
        )
        .await;
        assert!(is_error, "{id}: {body}");
        assert_eq!(body, json!({ "error": "Source is not synchronized" }));
    }

    // Closed ASCII mesh (including numeric string source_id and whitespace-padded path).
    let (closed, is_error) = tool(
        &server,
        &headers,
        "analyze_stl_mesh",
        json!({ "source_id": "10", "path": " closed.stl\n" }),
    )
    .await;
    assert!(!is_error, "{closed}");
    assert_eq!(
        closed,
        json!({
            "path": "closed.stl",
            "valid": true,
            "triangles": 4,
            "vertices": 12,
            "bounds_mm": {
                "minX": 0.0, "minY": 0.0, "minZ": 0.0,
                "maxX": 2.0, "maxY": 3.0, "maxZ": 4.0,
                "widthMm": 2.0, "depthMm": 3.0, "heightMm": 4.0,
            },
            "dimensions_um": { "widthUm": 2000, "depthUm": 3000, "heightUm": 4000 },
            "shells_estimate": 1,
            "watertight": true,
            "boundary_edges": 0,
        })
    );

    // Open binary mesh.
    let (open, is_error) = tool(
        &server,
        &headers,
        "analyze_stl_mesh",
        json!({ "source_id": 10, "path": "open.stl" }),
    )
    .await;
    assert!(!is_error, "{open}");
    assert_eq!(open["triangles"], 1);
    assert_eq!(open["vertices"], 3);
    assert_eq!(open["watertight"], false);
    assert_eq!(open["shells_estimate"], Value::Null);
    assert_eq!(open["boundary_edges"], 3);

    // Zero-height flat mesh still succeeds with dimensions_um: null.
    let (flat, is_error) = tool(
        &server,
        &headers,
        "analyze_stl_mesh",
        json!({ "source_id": 10, "path": "flat.stl" }),
    )
    .await;
    assert!(!is_error, "{flat}");
    assert_eq!(flat["valid"], true);
    assert_eq!(flat["dimensions_um"], Value::Null);

    // Unparseable STL returns valid: false.
    let (invalid, is_error) = tool(
        &server,
        &headers,
        "analyze_stl_mesh",
        json!({ "source_id": 10, "path": "invalid.stl" }),
    )
    .await;
    assert!(is_error);
    assert_eq!(
        invalid,
        json!({
            "path": "invalid.stl",
            "valid": false,
            "error": "STL mesh could not be parsed",
        })
    );

    // Path traversal, missing files, and symlinks are refused.
    for blocked in [
        "missing.stl",
        "../outside/outside.stl",
        "/etc/passwd.stl",
        "escape.stl",
        "escape-dir/outside.stl",
    ] {
        let (body, is_error) = tool(
            &server,
            &headers,
            "analyze_stl_mesh",
            json!({ "source_id": 10, "path": blocked }),
        )
        .await;
        assert!(is_error, "{blocked}: {body}");
        assert_eq!(body, json!({ "error": "STL path not found" }), "{blocked}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn check_hardware_interfaces_compares_declared_interfaces_passively() {
    let server = McpServer::seeded("").await;
    let (_, key) = server.create_key().await;
    let headers = session(&server, &format!("Bearer {key}")).await;

    assert_needs_key(
        &server,
        "check_hardware_interfaces",
        json!({ "interfaces": [] }),
    )
    .await;

    for invalid in [
        json!({}),
        json!({ "interfaces": null }),
        json!({ "interfaces": "bad" }),
        json!({ "interfaces": {} }),
    ] {
        let (body, is_error) = tool(&server, &headers, "check_hardware_interfaces", invalid).await;
        assert!(is_error);
        assert_eq!(body, json!({ "error": "interfaces required" }));
    }

    let (filtered, is_error) = tool(
        &server,
        &headers,
        "check_hardware_interfaces",
        json!({ "interfaces": [null, 42, "str", []] }),
    )
    .await;
    assert!(!is_error);
    assert_eq!(
        filtered,
        json!({ "interfaces": [], "compatible": true, "conflicts": [] })
    );

    // Numeric equivalence (24 vs 24.0) and object key order do not raise false conflicts.
    let (matching, is_error) = tool(
        &server,
        &headers,
        "check_hardware_interfaces",
        json!({
            "interfaces": [
                { "name": "Motor", "voltage": 24, "envelope": { "x": 40, "y": 40 } },
                { "name": "Driver", "voltage": 24.0, "envelope": { "y": 40, "x": 40 } },
            ]
        }),
    )
    .await;
    assert!(!is_error, "{matching}");
    assert_eq!(matching["compatible"], true);
    assert_eq!(matching["conflicts"], json!([]));

    // Null/missing names fall back to interface_0 / interface_1; conflicts report review_required.
    let (conflicting, is_error) = tool(
        &server,
        &headers,
        "check_hardware_interfaces",
        json!({
            "interfaces": [
                { "voltage": 0, "connector": "JST" },
                { "name": null, "voltage": 12, "connector": "XT60" },
                { "name": "Third", "voltage": 24 },
            ]
        }),
    )
    .await;
    assert!(!is_error, "{conflicting}");
    assert_eq!(conflicting["compatible"], false);
    assert_eq!(
        conflicting["conflicts"],
        json!([
            {
                "field": "connector",
                "left": "interface_0",
                "right": "interface_1",
                "left_value": "JST",
                "right_value": "XT60",
                "status": "review_required",
            },
            {
                "field": "voltage",
                "left": "interface_0",
                "right": "interface_1",
                "left_value": 0,
                "right_value": 12,
                "status": "review_required",
            },
            {
                "field": "voltage",
                "left": "interface_0",
                "right": "Third",
                "left_value": 0,
                "right_value": 24,
                "status": "review_required",
            },
            {
                "field": "voltage",
                "left": "interface_1",
                "right": "Third",
                "left_value": 12,
                "right_value": 24,
                "status": "review_required",
            },
        ])
    );

    let too_many: Vec<Value> = (0..501)
        .map(|i| json!({ "name": format!("n{i}") }))
        .collect();
    let (bounded, is_error) = tool(
        &server,
        &headers,
        "check_hardware_interfaces",
        json!({ "interfaces": too_many }),
    )
    .await;
    assert!(is_error);
    assert!(bounded["error"].as_str().unwrap().contains("500"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_job_status_reads_and_filters_only_callers_tenant_jobs() {
    let server = McpServer::seeded("").await;
    let (_, key) = server.create_key().await;
    let headers = session(&server, &format!("Bearer {key}")).await;

    let jobs_client = server.owner.jobs(policy()).unwrap();
    let cred = || JobCredential::Session(Secret::new(FIXTURE_SESSION.into()));
    let enqueue = |client: pp_storage::jobs::AtomicJobClient, key: &str, profile_id: u64| {
        let credential = cred();
        let key = key.to_owned();
        tokio::task::spawn_blocking(move || {
            let outcome = client
                .submit(
                    credential,
                    UserOperation::Enqueue {
                        key,
                        payload_version: 1,
                        payload: Payload::ExportChecklistHtml { profile_id },
                    },
                    &AtomicBool::new(false),
                    Duration::from_secs(2),
                )
                .unwrap()
                .receive()
                .unwrap();
            match outcome {
                JobOutcome::Job(job, _) => job.job_id,
                _ => panic!("unexpected outcome"),
            }
        })
    };

    let first = enqueue(jobs_client.clone(), "k-1", 1).await.unwrap();
    let second = enqueue(jobs_client.clone(), "k-2", 1).await.unwrap();
    let cancel_client = jobs_client.clone();
    let cancel_id = second.clone();
    let cancel_cred = cred();
    tokio::task::spawn_blocking(move || {
        cancel_client
            .submit(
                cancel_cred,
                UserOperation::Cancel { job_id: cancel_id },
                &AtomicBool::new(false),
                Duration::from_secs(2),
            )
            .unwrap()
            .receive()
            .unwrap();
    })
    .await
    .unwrap();

    // Seed a foreign-tenant durable job using an existing job's valid JSON document.
    let db = rusqlite::Connection::open(server._directory.join("print-partner.db")).unwrap();
    let doc: String = db
        .query_row(
            "SELECT document FROM durable_jobs WHERE id = ?1",
            [&first],
            |row| row.get(0),
        )
        .unwrap();
    let mut foreign_doc: Value = serde_json::from_str(&doc).unwrap();
    foreign_doc["job_id"] = json!("foreign-job-1");
    foreign_doc["tenant"] = json!("foreign");
    db.execute(
        "INSERT INTO durable_jobs \
         (id, tenant, kind, state, resource, version, generation, lease_until, created, updated, document) \
         VALUES ('foreign-job-1', 'foreign', 'export-stl-pack', 'queued', 'profile:1', 1, 1, NULL, 1700000000, 1700000000, ?1)",
        [foreign_doc.to_string()],
    )
    .unwrap();
    drop(db);

    assert_needs_key(&server, "get_job_status", json!({ "job_id": first })).await;

    // Single lookup omits updated_at and trims job_id.
    let (single, is_error) = tool(
        &server,
        &headers,
        "get_job_status",
        json!({ "job_id": format!(" {first} "), "status": "cancelled" }),
    )
    .await;
    assert!(!is_error, "{single}");
    assert_eq!(single["job"]["job_id"], first);
    assert_eq!(single["job"]["status"], "pending");
    assert!(single["job"].get("updated_at").is_none());

    // Foreign or missing jobs are refused as Job not found.
    for hidden in ["missing-job", "foreign-job-1"] {
        let (body, is_error) = tool(
            &server,
            &headers,
            "get_job_status",
            json!({ "job_id": hidden }),
        )
        .await;
        assert!(is_error);
        assert_eq!(body, json!({ "error": "Job not found" }));
    }

    // List returns only default tenant jobs and includes updated_at.
    let (listed, is_error) = tool(&server, &headers, "get_job_status", json!({})).await;
    assert!(!is_error, "{listed}");
    let rows = listed["jobs"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row["job_id"] != "foreign-job-1"));
    assert!(rows.iter().all(|row| row.get("updated_at").is_some()));

    // Filter by status, profile_id (number or string), and since.
    let (cancelled, is_error) = tool(
        &server,
        &headers,
        "get_job_status",
        json!({ "status": "cancelled", "profile_id": "1" }),
    )
    .await;
    assert!(!is_error);
    let cancelled_rows = cancelled["jobs"].as_array().unwrap();
    assert_eq!(cancelled_rows.len(), 1);
    assert_eq!(cancelled_rows[0]["job_id"], second);

    let (future_since, is_error) = tool(
        &server,
        &headers,
        "get_job_status",
        json!({ "since": "2099-01-01" }),
    )
    .await;
    assert!(!is_error);
    assert_eq!(future_since, json!({ "jobs": [] }));

    let (unknown_status, is_error) = tool(
        &server,
        &headers,
        "get_job_status",
        json!({ "status": "unknown" }),
    )
    .await;
    assert!(!is_error);
    assert_eq!(unknown_status, json!({ "jobs": [] }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_workflow_help_describes_draft_accept_checkoff_and_explicit_send() {
    let server = McpServer::seeded("").await;
    let (_, key) = server.create_key().await;
    let headers = session(&server, &format!("Bearer {key}")).await;

    assert_needs_key(&server, "get_workflow_help", json!({})).await;

    let list = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" });
    let (status, body, _) = server.post("/api/v1/mcp", &pairs(&headers), &list).await;
    assert_eq!(status, 200);
    let tools = rpc(&body)["result"]["tools"].as_array().unwrap().clone();
    let help_spec = tools
        .iter()
        .find(|entry| entry["name"] == "get_workflow_help")
        .unwrap();
    let desc = help_spec["description"].as_str().unwrap();
    assert!(desc.contains("Draft/Accept"), "{desc}");
    assert!(desc.contains("Checkoff"), "{desc}");
    assert!(desc.contains("Send"), "{desc}");

    let (help, is_error) = call(&server, &headers, "get_workflow_help", json!({})).await;
    assert!(!is_error, "{help}");
    assert!(help.contains("draft"), "{help}");
    assert!(help.contains("accept the draft"), "{help}");
    assert!(help.contains("Checkoff"), "{help}");
    assert!(
        help.contains("never marks units complete without review"),
        "{help}"
    );
    assert!(help.contains("Upload only"), "{help}");
    assert!(help.contains("Upload and start print"), "{help}");
    assert!(help.contains("It printed"), "{help}");
    assert!(!help.contains("Changes save automatically"), "{help}");
    assert!(!help.contains("no separate acceptance"), "{help}");
}
