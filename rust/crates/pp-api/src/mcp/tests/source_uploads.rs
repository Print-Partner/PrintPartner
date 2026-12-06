use super::create_build::{confirm, json_call, pending};
use super::reads::{call, session};
use super::*;
use crate::catalog::{SourceUploads, UploadFailure, UploadKind, UploadParts};
use base64::{Engine, engine::general_purpose::STANDARD};
use pp_storage::catalog::Credentials;
use std::collections::VecDeque;
use std::io::Read;
use std::path::Path;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

const TOOL: &str = "propose_import_source_files";
const SEED: &str = "
INSERT INTO projects(id, tenant_id, name, url, source_kind, source_type, role, metadata_json) VALUES
  (101, 'default', 'Voron-Trident', 'https://github.com/example/trident', 'github', 'git', 'base', '{}'),
  (102, 'foreign', 'Foreign-Kit', 'https://github.com/foreign/kit', 'github', 'git', 'base', '{}');
";

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordedUpload {
    source_id: i64,
    kind: UploadKind,
    declared_bytes: u64,
    parts: Vec<(String, Vec<u8>)>,
}

struct FakeUploads {
    closing: AtomicBool,
    calls: Mutex<Vec<RecordedUpload>>,
    outcomes: Mutex<VecDeque<Result<String, UploadFailure>>>,
}

impl FakeUploads {
    fn new(outcomes: Vec<Result<String, UploadFailure>>) -> Arc<Self> {
        Arc::new(Self {
            closing: AtomicBool::new(false),
            calls: Mutex::new(Vec::new()),
            outcomes: Mutex::new(outcomes.into()),
        })
    }

    fn calls(&self) -> Vec<RecordedUpload> {
        self.calls.lock().unwrap().clone()
    }
}

impl SourceUploads for FakeUploads {
    fn check_space(&self, _credential: Credentials, _bytes: u64) -> Result<(), UploadFailure> {
        Ok(())
    }

    fn closing(&self) -> bool {
        self.closing.load(Ordering::Relaxed)
    }

    fn upload(
        &self,
        _credential: Credentials,
        source_id: i64,
        kind: UploadKind,
        declared_bytes: u64,
        parts: UploadParts,
    ) -> Result<String, UploadFailure> {
        let mut collected = Vec::new();
        for item in parts {
            let (name, mut reader) = item.map_err(|_| UploadFailure::Failed)?;
            let mut bytes = Vec::new();
            reader
                .read_to_end(&mut bytes)
                .map_err(|_| UploadFailure::Failed)?;
            collected.push((name, bytes));
        }
        self.calls.lock().unwrap().push(RecordedUpload {
            source_id,
            kind,
            declared_bytes,
            parts: collected,
        });
        self.outcomes
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Ok("job-default".into()))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn propose_import_source_files_stages_and_confirms_files_and_zip_once() {
    let fake = FakeUploads::new(vec![Ok("job-files-1".into()), Ok("job-zip-2".into())]);
    let uploads: Arc<dyn SourceUploads> = fake.clone();
    let server = McpServer::seeded_with_uploads(SEED, Some(uploads)).await;
    let bearer = format!("Bearer {}", server.create_key().await.1);
    let headers = session(&server, &bearer).await;

    let stl_bytes = b"solid test\nendsolid test\n";
    let md_bytes = b"# README\n";
    let (proposal, is_err) = json_call(
        &server,
        &headers,
        TOOL,
        json!({
            "source_id": 101,
            "files": [
                { "path": "models\\part.stl", "content_base64": STANDARD.encode(stl_bytes) },
                { "path": "docs/README.md", "content_base64": STANDARD.encode(md_bytes) }
            ]
        }),
    )
    .await;
    assert!(!is_err, "{proposal}");
    assert_eq!(proposal["status"], "proposed");
    assert_eq!(proposal["action"]["type"], TOOL);
    assert_eq!(proposal["action"]["plan_id"], 0);
    assert!(
        fake.calls().is_empty(),
        "propose must not touch SourceUploads"
    );

    let action_id = proposal["action"]["id"].as_str().unwrap().to_owned();
    assert_eq!(pending(&server, &headers).await.len(), 1);

    let (applied, is_err) = confirm(&server, &headers, &action_id).await;
    assert!(!is_err, "{applied}");
    assert_eq!(applied["ok"], true);
    assert_eq!(applied["result"]["source_id"], 101);
    assert_eq!(applied["result"]["job_id"], "job-files-1");
    assert_eq!(applied["result"]["imported_files"], 2);
    assert_eq!(applied["result"]["kind"], "files");
    assert_eq!(applied["result"]["source"]["name"], "Voron-Trident");
    assert!(pending(&server, &headers).await.is_empty());

    let (replayed, replay_err) = confirm(&server, &headers, &action_id).await;
    assert!(replay_err || replayed["ok"] == false, "{replayed}");

    let zip_bytes = b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00";
    let (zip_proposal, is_err) = json_call(
        &server,
        &headers,
        TOOL,
        json!({
            "source_id": 101,
            "archive_base64": STANDARD.encode(zip_bytes),
        }),
    )
    .await;
    assert!(!is_err, "{zip_proposal}");
    let zip_id = zip_proposal["action"]["id"].as_str().unwrap();
    let (zip_applied, is_err) = confirm(&server, &headers, zip_id).await;
    assert!(!is_err, "{zip_applied}");
    assert_eq!(zip_applied["ok"], true);
    assert_eq!(zip_applied["result"]["job_id"], "job-zip-2");
    assert_eq!(zip_applied["result"]["kind"], "zip");
    assert_eq!(zip_applied["result"]["imported_files"], 1);

    assert_eq!(
        fake.calls(),
        vec![
            RecordedUpload {
                source_id: 101,
                kind: UploadKind::Files,
                declared_bytes: (stl_bytes.len() + md_bytes.len()) as u64,
                parts: vec![
                    ("models/part.stl".into(), stl_bytes.to_vec()),
                    ("docs/README.md".into(), md_bytes.to_vec()),
                ],
            },
            RecordedUpload {
                source_id: 101,
                kind: UploadKind::Zip,
                declared_bytes: zip_bytes.len() as u64,
                parts: vec![("upload.zip".into(), zip_bytes.to_vec())],
            },
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn propose_import_source_files_validates_inputs_and_maps_upload_failures() {
    let server_disabled = McpServer::seeded_with_uploads(SEED, None).await;
    let bearer_disabled = format!("Bearer {}", server_disabled.create_key().await.1);
    let headers_disabled = session(&server_disabled, &bearer_disabled).await;
    let (res, err) = json_call(
        &server_disabled,
        &headers_disabled,
        TOOL,
        json!({ "source_id": 101, "archive_base64": "AAAA" }),
    )
    .await;
    assert!(err && res["code"] == "unavailable", "{res}");

    let fake = FakeUploads::new(vec![
        Err(UploadFailure::InsufficientSpace),
        Err(UploadFailure::Busy),
        Err(UploadFailure::InvalidFile("Bad STL".into())),
        Ok("job-recovered".into()),
    ]);
    let server = McpServer::seeded_with_uploads(SEED, Some(fake.clone())).await;
    let bearer = format!("Bearer {}", server.create_key().await.1);
    let headers = session(&server, &bearer).await;

    let valid_b64 = STANDARD.encode(b"solid a\nendsolid a\n");
    let oversized_b64 = "A".repeat(89_478_492);
    for (args, expected_code) in [
        (
            json!({ "source_id": 999, "archive_base64": valid_b64 }),
            "source_not_found",
        ),
        (
            json!({ "source_id": 102, "archive_base64": valid_b64 }),
            "source_not_found",
        ),
        (
            json!({
                "source_id": 101,
                "archive_base64": valid_b64,
                "files": [{ "path": "a.stl", "content_base64": valid_b64 }]
            }),
            "invalid_input",
        ),
        (json!({ "source_id": 101 }), "invalid_input"),
        (
            json!({
                "source_id": 101,
                "files": [{ "path": "../escape.stl", "content_base64": valid_b64 }]
            }),
            "invalid_input",
        ),
        (
            json!({
                "source_id": 101,
                "files": [{ "path": "/etc/passwd", "content_base64": valid_b64 }]
            }),
            "invalid_input",
        ),
        (
            json!({
                "source_id": 101,
                "files": [{ "path": "a\\..\\b.stl", "content_base64": valid_b64 }]
            }),
            "invalid_input",
        ),
        (
            json!({
                "source_id": 101,
                "files": [
                    { "path": "dir/a.stl", "content_base64": valid_b64 },
                    { "path": "dir\\a.stl", "content_base64": valid_b64 }
                ]
            }),
            "invalid_input",
        ),
        (
            json!({ "source_id": 101, "archive_base64": "not!base64" }),
            "invalid_input",
        ),
        (
            json!({ "source_id": 101, "archive_base64": oversized_b64 }),
            "invalid_input",
        ),
    ] {
        let (resp, err) = json_call(&server, &headers, TOOL, args).await;
        assert!(err && resp["code"] == expected_code, "got {resp}");
    }
    assert!(pending(&server, &headers).await.is_empty());

    let (prop, err) = json_call(
        &server,
        &headers,
        TOOL,
        json!({ "source_id": 101, "archive_base64": valid_b64 }),
    )
    .await;
    assert!(!err, "{prop}");
    let action_id = prop["action"]["id"].as_str().unwrap();

    for (expected_code, expected_detail) in [
        (
            "unavailable",
            "Not enough free disk space for Source upload",
        ),
        (
            "unavailable",
            "Another Source import is already in progress",
        ),
        ("invalid_input", "Bad STL"),
    ] {
        let (res, is_err) = confirm(&server, &headers, action_id).await;
        assert!(is_err, "{res}");
        assert_eq!(res["ok"], false);
        assert_eq!(res["code"], expected_code);
        assert_eq!(res["detail"], expected_detail);
        assert_eq!(pending(&server, &headers).await.len(), 1);
    }

    fake.closing.store(true, Ordering::Relaxed);
    let (closing_res, is_err) = confirm(&server, &headers, action_id).await;
    assert!(
        is_err && closing_res["code"] == "unavailable",
        "{closing_res}"
    );
    fake.closing.store(false, Ordering::Relaxed);

    let (ok_res, is_err) = confirm(&server, &headers, action_id).await;
    assert!(!is_err && ok_res["ok"] == true, "{ok_res}");
    assert_eq!(ok_res["result"]["job_id"], "job-recovered");

    let (tools_raw, is_err) = call(&server, &headers, "nonexistent_tool_check", json!({})).await;
    assert!(is_err, "{tools_raw}");
}

#[test]
fn all_86_catalog_tools_are_wired_in_rust_mcp() {
    let catalog: Value = serde_json::from_str(include_str!(
        "../../../../pp-services/src/mcp_domain/catalog.json"
    ))
    .unwrap();
    let names: Vec<&str> = catalog["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(names.len(), 86);
    assert!(names.contains(&TOOL));

    let mcp_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/mcp");
    let mut sources =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/mcp.rs")).unwrap();
    for entry in std::fs::read_dir(&mcp_root).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            sources.push_str(&std::fs::read_to_string(path).unwrap());
        }
    }
    let missing: Vec<&str> = names
        .into_iter()
        .filter(|name| !sources.contains(&format!("\"{name}\"")))
        .collect();
    assert!(
        missing.is_empty(),
        "unported MCP catalog tools: {missing:?}"
    );
}
