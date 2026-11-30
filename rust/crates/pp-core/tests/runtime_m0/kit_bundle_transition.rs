use super::watcher_proof::{shut_down, signed_in};
use super::{desktop_cookie, launch, request, started};
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use hyper_util::rt::TokioIo;
use pp_core::{CoreRuntime, CoreStatus};
use pp_services::kit::MAX_KIT_JSON_BYTES;
use pp_storage::{Limits, WriterOwner};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Cursor, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

const ALIASES: [&str; 2] = ["/jobs/export-kit-bundle", "/api/v1/jobs/export-kit-bundle"];
const NAME: &str = "Disposable Kit Bundle";
const WAIT: Duration = Duration::from_secs(15);

#[tokio::test]
async fn kit_bundle_aliases_and_worker_run_in_both_launchers() {
    let data = tempfile::tempdir().unwrap();
    for (case, gate) in [("node", "0"), ("rust", "1")] {
        let directory = data.path().join(case);
        fs::create_dir(&directory).unwrap();
        let output = tokio::time::timeout(
            Duration::from_secs(180),
            tokio::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--ignored",
                    "--exact",
                    "kit_bundle_transition::kit_bundle_boundary_in_child",
                    "--nocapture",
                ])
                .env("PP_KIT_PROOF_DATA", &directory)
                .env("PP_DESKTOP_REBUILD", gate)
                .kill_on_drop(true)
                .output(),
        )
        .await
        .unwrap_or_else(|_| panic!("{case} kit-bundle proof timed out"))
        .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{case}: {stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(stdout.contains("1 passed"), "{case}: child ran no tests");
    }
}

#[tokio::test]
#[ignore = "run by the compatibility proof for both launcher modes"]
async fn kit_bundle_boundary_in_child() {
    let data = PathBuf::from(std::env::var_os("PP_KIT_PROOF_DATA").unwrap());
    if std::env::var("PP_DESKTOP_REBUILD").as_deref() == Ok("1") {
        prove_rust_publication(&data).await;
    } else {
        prove_node_publication(&data).await;
    }
    assert!(
        !data
            .join(pp_gateway::ownership::cutover::CUTOVER_FILE)
            .exists()
    );
}

async fn prove_node_publication(data: &Path) {
    let (runtime, http) = Session::open(data, false, 1).await;
    let profile = http.create_plan("/plans").await;
    assert!(files_under(&data.join("exports")).is_empty());
    let mut published = BTreeSet::new();
    let mut receipts = Vec::new();

    for (route, with_progress) in ALIASES.into_iter().zip([false, true]) {
        let body = submission(profile, with_progress);
        let response = http.json("POST", route, Some(body)).await;
        let job_id = response["job_id"].as_str().unwrap();
        let job = http.terminal_job(job_id).await;
        assert_eq!(job["job_id"], job_id);
        assert_eq!(job["kind"], "export-kit-bundle");
        assert_eq!(job["status"], "done", "{job}");
        assert_eq!(job["result"]["profile_id"], profile);

        let result = &job["result"];
        let path = PathBuf::from(result["path"].as_str().unwrap());
        let canonical = path.canonicalize().unwrap();
        assert!(canonical.starts_with(data.join("exports").canonicalize().unwrap()));
        published.insert(path);
        let download = result["download_url"].as_str().unwrap();
        assert!(download.starts_with("/exports/"), "{download}");
        assert!(download.ends_with(".print-partner-kit.zip"), "{download}");
        let bytes = http.bundle(download).await;
        assert_eq!(fs::read(&canonical).unwrap(), bytes);

        let kit = read_kit_archive(&bytes);
        assert_eq!(kit["format"], "print-partner-kit");
        assert_eq!(kit["version"], 3);
        assert_eq!(kit["profile"]["name"], NAME);
        assert_eq!(kit["parts"], json!([]));
        assert!(kit["sources"].is_array(), "{kit}");
        assert_eq!(files_under(&data.join("exports")), published);
        receipts.push((job_id.to_owned(), download.to_owned(), bytes));
    }
    assert_ne!(receipts[0].0, receipts[1].0);
    shut_down(runtime).await;

    let (runtime, http) = Session::open(data, false, 2).await;
    for (id, download, expected) in receipts {
        assert_eq!(
            http.call("GET", &format!("/jobs/{id}"), None).await.0,
            StatusCode::NOT_FOUND,
            "the old Node process's in-memory job must not be replayed"
        );
        assert_eq!(http.bundle(&download).await, expected);
    }
    shut_down(runtime).await;
    assert_eq!(files_under(&data.join("exports")), published);
}

async fn prove_rust_publication(data: &Path) {
    seed_local_base_source(data);
    let (runtime, http) = Session::open(data, true, 1).await;
    let profile = http.create_plan("/api/v2/plans").await;
    http.assert_no_export_work(data).await;
    http.refuse_invalid_submissions(profile).await;
    http.refuse_invalid_imports().await;
    http.assert_no_export_work(data).await;

    let mut published = BTreeSet::new();
    let mut receipts = Vec::new();
    for (route, with_progress) in ALIASES.into_iter().zip([false, true]) {
        receipts.push(
            http.submit_and_verify_rust_export(data, route, profile, with_progress, &mut published)
                .await,
        );
    }
    assert_ne!(receipts[0].0, receipts[1].0);
    let listed_ids: BTreeSet<String> = http.json("GET", "/api/v1/jobs", None).await["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|job| job["job_id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        listed_ids,
        receipts
            .iter()
            .map(|(id, _, _, _)| id.clone())
            .collect::<BTreeSet<_>>()
    );

    let (reimported_editable, reimported_accepted, roundtrip_receipts) = http
        .prove_export_import_roundtrip(data, &mut published)
        .await;
    receipts.extend(roundtrip_receipts);
    shut_down(runtime).await;

    let (runtime, http) = Session::open(data, true, 2).await;
    for (id, download, expected_snapshot, expected_bytes) in &receipts {
        assert_eq!(
            &http.json("GET", &format!("/jobs/{id}"), None).await,
            expected_snapshot
        );
        assert_eq!(
            &http.json("GET", &format!("/api/v1/jobs/{id}"), None).await,
            expected_snapshot
        );
        assert_eq!(http.bundle(download).await, *expected_bytes);
        assert_eq!(
            http.bundle(&format!("/api/v1{download}")).await,
            *expected_bytes
        );
        let (status, headers, _) = http.call("GET", download, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["x-content-type-options"], "nosniff");
        let (status, _, _) = http
            .call_with_cookie("GET", download, &http.desktop, None)
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let plans = http.json("GET", "/api/v2/plans", None).await;
    let plan_rows = plans["profiles"].as_array().unwrap();
    assert!(
        plan_rows
            .iter()
            .any(|p| p["id"] == reimported_editable && p["name"] == "Roundtrip Editable"),
        "{plans}"
    );
    assert!(
        plan_rows
            .iter()
            .any(|p| p["id"] == reimported_accepted && p["name"] == "Roundtrip Accepted"),
        "{plans}"
    );
    let post_restart = http
        .submit_and_verify_rust_export(
            data,
            "/api/v1/jobs/export-kit-bundle",
            profile,
            false,
            &mut published,
        )
        .await;
    assert!(!receipts.iter().any(|(id, _, _, _)| *id == post_restart.0));
    shut_down(runtime).await;
    assert_eq!(files_under(&data.join("exports")), published);
}

fn submission(profile: i64, include_print_progress: bool) -> Value {
    json!({"profile_id": profile, "include_print_progress": include_print_progress})
}

fn files_under(root: &Path) -> BTreeSet<PathBuf> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return BTreeSet::new(),
        Err(error) => panic!("{}: {error}", root.display()),
    };
    let mut files = BTreeSet::new();
    for entry in entries {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            files.extend(files_under(&entry.path()));
        } else {
            files.insert(entry.path());
        }
    }
    files
}

fn read_kit_archive(bytes: &[u8]) -> Value {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    assert_eq!(archive.len(), 1);
    serde_json::from_reader(archive.by_name("kit.json").unwrap()).unwrap()
}

struct Session {
    origin: String,
    desktop: String,
    cookie: String,
}

impl Session {
    async fn open(data: &Path, rust: bool, boot: u32) -> (CoreRuntime, Self) {
        let mut input = launch(data.to_owned());
        if rust {
            input.bundle.node = data.join("no-node-executable");
        }
        let mut runtime = started(CoreRuntime::start_for_launcher(input).await, data);
        assert_eq!(runtime.rust_only(), rust);
        let origin = runtime.origin().to_owned();
        let desktop = desktop_cookie(&mut runtime).await;
        let cookie = if rust {
            assert!(runtime.handle().compat_status().is_none());
            signed_in(&origin, &desktop, boot).await
        } else {
            let compat = runtime.handle().compat_status().unwrap();
            assert!(matches!(*compat.borrow(), CoreStatus::Ready { .. }));
            desktop.clone()
        };
        let http = Self {
            origin,
            desktop,
            cookie,
        };
        if rust {
            let state = http.json("GET", "/__runtime", None).await;
            assert_eq!(state["compat"], json!({"state": "not_used"}));
        }
        (runtime, http)
    }

    async fn call_with_cookie(
        &self,
        method: &str,
        path: &str,
        cookie: &str,
        body: Option<Value>,
    ) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
        tokio::time::timeout(
            WAIT,
            request(&self.origin, path, method, Some(cookie), None, None, body),
        )
        .await
        .unwrap_or_else(|_| panic!("{method} {path} timed out"))
    }

    async fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
        self.call_with_cookie(method, path, &self.cookie, body)
            .await
    }

    async fn json(&self, method: &str, path: &str, body: Option<Value>) -> Value {
        let (status, _, bytes) = self.call(method, path, body).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "{method} {path}: {}",
            String::from_utf8_lossy(&bytes)
        );
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn create_plan(&self, route: &str) -> i64 {
        let created = self.json("POST", route, Some(json!({"name": NAME}))).await;
        assert_eq!(created["name"], NAME);
        created["id"].as_i64().unwrap()
    }

    async fn terminal_job(&self, id: &str) -> Value {
        let path = format!("/api/v1/jobs/{id}");
        tokio::time::timeout(WAIT, async {
            loop {
                let job = self.json("GET", &path, None).await;
                match job["status"].as_str().unwrap() {
                    "done" | "error" | "cancelled" => return job,
                    "pending" | "running" => {}
                    other => panic!("unexpected Node job status {other}: {job}"),
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("Node kit export {id} never finished"))
    }

    async fn bundle(&self, download: &str) -> Vec<u8> {
        let (status, headers, bytes) = self.call("GET", download, None).await;
        assert_eq!(status, StatusCode::OK, "{download}");
        assert_eq!(headers["content-type"], "application/zip");
        bytes
    }

    async fn refuse_invalid_submissions(&self, profile: i64) {
        for path in ALIASES {
            let (status, _, _) = self
                .call_with_cookie(
                    "POST",
                    path,
                    &self.desktop,
                    Some(submission(profile, false)),
                )
                .await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");

            for bad in [
                json!({}),
                json!({"profile_id": 0}),
                json!({"profile_id": profile, "include_print_progress": "yes"}),
            ] {
                let (status, _, bytes) = self.call("POST", path, Some(bad)).await;
                assert_eq!(
                    status,
                    StatusCode::BAD_REQUEST,
                    "{path}: {}",
                    String::from_utf8_lossy(&bytes)
                );
            }

            let (status, _, bytes) = self
                .call("POST", path, Some(submission(9_000_001, false)))
                .await;
            assert_eq!(
                status,
                StatusCode::NOT_FOUND,
                "{path}: {}",
                String::from_utf8_lossy(&bytes)
            );
            let problem: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(problem["code"], "build_not_found", "{problem}");
        }
        for (bad_download, expected) in [
            (
                "/exports/kit-bundles/missing.print-partner-kit.zip",
                StatusCode::NOT_FOUND,
            ),
            (
                "/api/v1/exports/kit-bundles/missing.print-partner-kit.zip",
                StatusCode::NOT_FOUND,
            ),
            (
                "/exports/kit-bundles/..%2F..%2Fetc%2Fpasswd",
                StatusCode::BAD_REQUEST,
            ),
        ] {
            let (status, _, _) = self.call("GET", bad_download, None).await;
            assert_eq!(status, expected, "{bad_download}");
        }
    }

    async fn submit_and_verify_rust_export(
        &self,
        data: &Path,
        route: &str,
        profile: i64,
        with_progress: bool,
        published: &mut BTreeSet<PathBuf>,
    ) -> (String, String, Value, Vec<u8>) {
        self.submit_and_verify_rust_export_for(
            data,
            route,
            profile,
            with_progress,
            (NAME, 0),
            published,
        )
        .await
    }

    async fn submit_and_verify_rust_export_for(
        &self,
        data: &Path,
        route: &str,
        profile: i64,
        with_progress: bool,
        (expected_name, expected_parts): (&str, usize),
        published: &mut BTreeSet<PathBuf>,
    ) -> (String, String, Value, Vec<u8>) {
        let body = submission(profile, with_progress);
        let response = self.json("POST", route, Some(body)).await;
        let job_id = response["job_id"].as_str().unwrap().to_owned();
        let job = self.terminal_job(&job_id).await;
        assert_eq!(
            self.json("GET", &format!("/jobs/{job_id}"), None).await,
            job
        );
        assert_eq!(job["job_id"], job_id);
        assert_eq!(job["kind"], "export-kit-bundle");
        assert_eq!(job["status"], "done", "{job}");

        let result = &job["result"];
        assert_eq!(result["profile_id"], profile);
        let rel_path = result["path"].as_str().unwrap();
        assert_eq!(
            rel_path,
            format!("exports/kit-bundles/{job_id}.print-partner-kit.zip")
        );
        let disk_path = data.join(rel_path);
        let canonical = disk_path.canonicalize().unwrap();
        assert!(canonical.starts_with(data.join("exports").canonicalize().unwrap()));
        published.insert(disk_path);

        let download = result["download_url"].as_str().unwrap().to_owned();
        assert_eq!(
            download,
            format!("/exports/kit-bundles/{job_id}.print-partner-kit.zip")
        );
        let bytes = self.bundle(&download).await;
        assert_eq!(fs::read(&canonical).unwrap(), bytes);
        assert_eq!(self.bundle(&format!("/api/v1{download}")).await, bytes);

        let (head_status, head_headers, head_body) = self.call("HEAD", &download, None).await;
        assert_eq!(head_status, StatusCode::OK, "{download}");
        assert!(head_body.is_empty());
        assert_eq!(head_headers["content-type"], "application/zip");
        assert_eq!(head_headers["x-content-type-options"], "nosniff");
        assert_eq!(head_headers["cache-control"], "no-store");
        assert_eq!(
            head_headers["content-length"],
            bytes.len().to_string().as_str()
        );

        let (unauth, _, _) = self
            .call_with_cookie("GET", &download, &self.desktop, None)
            .await;
        assert_eq!(unauth, StatusCode::UNAUTHORIZED, "{download}");

        let kit = read_kit_archive(&bytes);
        assert_eq!(kit["format"], "print-partner-kit");
        assert_eq!(kit["version"], 3);
        assert_eq!(kit["profile"]["name"], expected_name);
        assert_eq!(
            kit["parts"].as_array().map(Vec::len),
            Some(expected_parts),
            "{kit}"
        );
        assert!(kit["sources"].is_array(), "{kit}");
        assert_eq!(&files_under(&data.join("exports")), published);
        (job_id, download, job, bytes)
    }

    async fn assert_no_export_work(&self, data: &Path) {
        let jobs = self.json("GET", "/api/v1/jobs", None).await;
        assert_eq!(jobs["jobs"], json!([]), "{jobs}");
        assert!(files_under(&data.join("exports")).is_empty());
    }

    async fn upload_import_with_cookie(
        &self,
        path: &str,
        cookie: &str,
        field_name: &str,
        content: &[u8],
        new_name: Option<&str>,
    ) -> (StatusCode, Vec<u8>) {
        let boundary = "----pp-runtime-kit-import";
        let mut payload = Vec::new();
        if let Some(name) = new_name {
            payload.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"new_name\"\r\n\r\n{name}\r\n"
                )
                .as_bytes(),
            );
        }
        payload.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{field_name}\"; filename=\"bundle.print-partner-kit.zip\"\r\nContent-Type: application/zip\r\n\r\n"
            )
            .as_bytes(),
        );
        payload.extend_from_slice(content);
        payload.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

        let authority = self.origin.strip_prefix("http://").unwrap();
        let socket = tokio::net::TcpStream::connect(authority).await.unwrap();
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(socket))
            .await
            .unwrap();
        tokio::spawn(async move {
            let _ = connection.await;
        });
        let req = Request::builder()
            .uri(path)
            .method("POST")
            .header("host", authority)
            .header("origin", &self.origin)
            .header("cookie", cookie)
            .header(
                "content-type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(Body::from(payload))
            .unwrap();
        let resp = tokio::time::timeout(WAIT, sender.send_request(req))
            .await
            .unwrap()
            .unwrap();
        let (head, body) = resp.into_parts();
        let bytes = body.collect().await.unwrap().to_bytes().to_vec();
        (head.status, bytes)
    }

    async fn refuse_invalid_imports(&self) {
        let valid = stored_kit_zip(&seed_bundle());
        let (unauth, _) = self
            .upload_import_with_cookie("/imports/kit-bundle", &self.desktop, "file", &valid, None)
            .await;
        assert_eq!(unauth, StatusCode::UNAUTHORIZED);

        for path in ["/imports/kit-bundle", "/api/v1/imports/kit-bundle"] {
            let (wrong_field, _) = self
                .upload_import_with_cookie(path, &self.cookie, "unexpected", b"not a kit", None)
                .await;
            assert_eq!(wrong_field, StatusCode::BAD_REQUEST, "{path}");

            let (oversized, _) = self
                .upload_import_with_cookie(
                    path,
                    &self.cookie,
                    "file",
                    &oversized_declared_kit_zip(),
                    None,
                )
                .await;
            assert_eq!(oversized, StatusCode::PAYLOAD_TOO_LARGE, "{path}");

            let mut bad_slug = seed_bundle();
            bad_slug["sources"][0]["manifest_community_slug"] = json!("../etc/passwd");
            let (bad_req, _) = self
                .upload_import_with_cookie(
                    path,
                    &self.cookie,
                    "file",
                    &stored_kit_zip(&bad_slug),
                    None,
                )
                .await;
            assert_eq!(bad_req, StatusCode::BAD_REQUEST, "{path}");
        }
    }

    async fn prove_export_import_roundtrip(
        &self,
        data: &Path,
        published: &mut BTreeSet<PathBuf>,
    ) -> (i64, i64, Vec<(String, String, Value, Vec<u8>)>) {
        let seed_archive = stored_kit_zip(&seed_bundle());
        let (st, bytes) = self
            .upload_import_with_cookie(
                "/imports/kit-bundle",
                &self.cookie,
                "file",
                &seed_archive,
                Some("Roundtrip Seed"),
            )
            .await;
        assert_eq!(st, StatusCode::OK, "{}", String::from_utf8_lossy(&bytes));
        let seed_resp: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(seed_resp["layers_imported"], 1);
        assert_eq!(seed_resp["parts_imported"], 2);
        assert!(
            seed_resp["published_revision_id"].is_number(),
            "{seed_resp}"
        );
        let seed_id = seed_resp["profile_id"].as_i64().unwrap();

        // Mark one physical Checkoff unit printed on seed_id before re-exporting.
        let units = self
            .json(
                "GET",
                &format!("/api/v2/plans/{seed_id}/checkoff/units"),
                None,
            )
            .await;
        let token = units["parts"][0]["units"][0]["token"]
            .as_str()
            .unwrap()
            .to_owned();
        let burst = self
            .json(
                "POST",
                &format!("/api/v2/plans/{seed_id}/checkoff/bursts"),
                Some(json!({
                    "idempotency_key": "kit-roundtrip-burst-1",
                    "expected": units["basis"],
                    "units": [{ "token": token, "printed": true }]
                })),
            )
            .await;
        assert_eq!(burst["printed_added"], 1, "{burst}");

        let ed_export = self
            .submit_and_verify_rust_export_for(
                data,
                "/jobs/export-kit-bundle",
                seed_id,
                false,
                ("Roundtrip Seed", 2),
                published,
            )
            .await;
        let acc_export = self
            .submit_and_verify_rust_export_for(
                data,
                "/api/v1/jobs/export-kit-bundle",
                seed_id,
                true,
                ("Roundtrip Seed", 2),
                published,
            )
            .await;

        let (ed_st, ed_bytes) = self
            .upload_import_with_cookie(
                "/imports/kit-bundle",
                &self.cookie,
                "file",
                &ed_export.3,
                Some("Roundtrip Editable"),
            )
            .await;
        assert_eq!(
            ed_st,
            StatusCode::OK,
            "{}",
            String::from_utf8_lossy(&ed_bytes)
        );
        let ed_import: Value = serde_json::from_slice(&ed_bytes).unwrap();
        assert_eq!(ed_import["profile_name"], "Roundtrip Editable");
        assert_eq!(ed_import["layers_imported"], 1);
        assert_eq!(ed_import["parts_imported"], 2);
        assert!(ed_import["progress_intent"].is_null());
        let ed_id = ed_import["profile_id"].as_i64().unwrap();

        let (acc_st, acc_bytes) = self
            .upload_import_with_cookie(
                "/api/v1/imports/kit-bundle",
                &self.cookie,
                "file",
                &acc_export.3,
                Some("Roundtrip Accepted"),
            )
            .await;
        assert_eq!(
            acc_st,
            StatusCode::OK,
            "{}",
            String::from_utf8_lossy(&acc_bytes)
        );
        let acc_import: Value = serde_json::from_slice(&acc_bytes).unwrap();
        assert_eq!(acc_import["profile_name"], "Roundtrip Accepted");
        assert_eq!(acc_import["layers_imported"], 1);
        assert_eq!(acc_import["parts_imported"], 2);
        assert_eq!(
            acc_import["progress_intent"]["applied_to_physical_checkoff"],
            false
        );
        let intent_parts = acc_import["progress_intent"]["parts"].as_array().unwrap();
        assert!(
            intent_parts.iter().any(|p| p["printed_count"] == 1),
            "{acc_import}"
        );
        let acc_id = acc_import["profile_id"].as_i64().unwrap();

        // Imported progress intent never mutates physical Checkoff on the new Plan.
        let imported_checkoff = self
            .json("GET", &format!("/api/v2/plans/{acc_id}/checkoff"), None)
            .await;
        assert!(
            imported_checkoff["summary"]
                .as_str()
                .unwrap()
                .contains("0/"),
            "{imported_checkoff}"
        );

        (ed_id, acc_id, vec![ed_export, acc_export])
    }
}

fn seed_local_base_source(data: &Path) {
    let data = pp_storage::lease::prepare_directory(data).unwrap();
    let (writer, _) =
        WriterOwner::open_with_job_feature_admission(&data, Limits::default()).unwrap();
    writer.shutdown().unwrap();

    let repo_root = data.join("repos").join("1");
    fs::create_dir_all(repo_root.join("stls")).unwrap();
    fs::write(
        repo_root.join("stls/frame.stl"),
        b"solid frame\nendsolid frame\n",
    )
    .unwrap();
    fs::write(
        repo_root.join("stls/trim_x2.stl"),
        b"solid trim\nendsolid trim\n",
    )
    .unwrap();

    let db = rusqlite::Connection::open(data.join("print-partner.db")).unwrap();
    db.execute(
        "INSERT INTO projects(id,tenant_id,name,url,source_kind,source_type,branch,local_path) VALUES(1,'default','Disposable Base','https://github.com/org/disposable-base.git','github','git','main',?1)",
        [pp_os::display_path(&repo_root).to_string_lossy().into_owned()],
    )
    .unwrap();
}

fn seed_bundle() -> Value {
    json!({
        "format": "print-partner-kit",
        "version": 3,
        "exported_at": "2026-11-30T00:00:00.000Z",
        "profile": { "name": "Seed Kit", "order_number": "ORD-RT" },
        "sources": [{
            "name": "Disposable Base",
            "url": "https://github.com/org/disposable-base.git",
            "branch": "main",
            "source_kind": "github",
            "role": "base",
            "category": "Printer kits",
            "import_rules": ["stls/**"]
        }],
        "layers": [{
            "layer_order": 0,
            "layer_type": "base",
            "project": {
                "name": "Disposable Base",
                "url": "https://github.com/org/disposable-base.git"
            }
        }],
        "kit_manifest": { "name": "Seed Kit", "selections": {} },
        "parts": [
            { "match_key": "stls/frame.stl", "relative_path": "stls/frame.stl", "source_layer": "base:Disposable Base", "included": true },
            { "match_key": "stls/trim_x2.stl", "relative_path": "stls/trim_x2.stl", "source_layer": "base:Disposable Base", "included": true }
        ]
    })
}

fn stored_kit_zip(bundle: &Value) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    writer.start_file("kit.json", opts).unwrap();
    writer
        .write_all(serde_json::to_string(bundle).unwrap().as_bytes())
        .unwrap();
    writer.finish().unwrap().into_inner()
}

fn oversized_declared_kit_zip() -> Vec<u8> {
    let mut archive = stored_kit_zip(&json!({
        "format": "print-partner-kit",
        "version": 3,
        "layers": [],
        "parts": []
    }));
    let local = archive
        .windows(4)
        .position(|w| w == [0x50, 0x4b, 0x03, 0x04])
        .unwrap();
    let central = archive
        .windows(4)
        .rposition(|w| w == [0x50, 0x4b, 0x01, 0x02])
        .unwrap();
    let bogus = (MAX_KIT_JSON_BYTES as u32 + 1).to_le_bytes();
    archive[local + 22..local + 26].copy_from_slice(&bogus);
    archive[central + 24..central + 28].copy_from_slice(&bogus);
    archive
}
