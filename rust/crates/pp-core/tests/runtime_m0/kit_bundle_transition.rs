use super::watcher_proof::{shut_down, signed_in};
use super::{desktop_cookie, launch, request, started};
use axum::http::StatusCode;
use pp_core::{CoreRuntime, CoreStatus};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Cursor},
    path::{Path, PathBuf},
    time::Duration,
};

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
    let (runtime, http) = Session::open(data, true, 1).await;
    let profile = http.create_plan("/api/v2/plans").await;
    http.assert_no_export_work(data).await;
    http.refuse_invalid_submissions(profile).await;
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
        assert_eq!(kit["profile"]["name"], NAME);
        assert_eq!(kit["parts"], json!([]));
        assert!(kit["sources"].is_array(), "{kit}");
        assert_eq!(&files_under(&data.join("exports")), published);
        (job_id, download, job, bytes)
    }

    async fn assert_no_export_work(&self, data: &Path) {
        let jobs = self.json("GET", "/api/v1/jobs", None).await;
        assert_eq!(jobs["jobs"], json!([]), "{jobs}");
        assert!(files_under(&data.join("exports")).is_empty());
    }
}
