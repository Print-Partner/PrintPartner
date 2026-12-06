#![cfg(feature = "desktop_rebuild")]

#[path = "support/accepted_plate.rs"]
mod accepted_plate;
#[path = "support/loopback.rs"]
mod loopback;

use accepted_plate::{data_dir, initialize_fixture};
#[cfg(unix)]
use axum::body::to_bytes;
#[cfg(unix)]
use axum::http::{Request, header, request::Builder};
use axum::{Extension, Router, http::StatusCode};
use pp_api::accepted::AcceptedHttpConfig;
use pp_api::exports::{exports_router, exports_router_with_slicer};
use pp_api::{NetworkAdmission, plates::plates_router};
use pp_services::handoff::{
    DispatchSpec, HandoffError as HE, LocalHandoffStore, StageRequest, sha256_hex,
};
use pp_services::native_slicers::{
    Artifact, Delivery, Handoff, HandoffFailure as HF, Instance, NativeRoots, NativeSlicerReport,
    Picker, discover_all_macos,
};
use pp_storage::{Limits, WriterOwner, auth};
use serde_json::{Value, json};
#[cfg(unix)]
use std::io::{Cursor, Read};
use std::{fs, path::Path, path::PathBuf, sync::Arc};
#[cfg(unix)]
use zip::ZipArchive;

const COOKIE: &str = "pp_session=read-fixture-secret";
const HANDOFF: &str = "/api/v2/plans/1/exports/slicer-handoff";

struct Adapter {
    store: LocalHandoffStore,
    spec: DispatchSpec,
    roots: NativeRoots,
}

impl Handoff for Adapter {
    fn picker(&self) -> Picker {
        let orca = Instance {
            id: "orca".into(),
            name: "OrcaSlicer".into(),
            available: true,
        };
        Picker {
            instances: vec![orca],
            default_instance_id: Some("orca".into()),
        }
    }
    fn deliver(&self, inst: Option<&str>, a: Artifact) -> Result<Delivery, HF> {
        let id = match inst {
            None | Some("orca") => "orca",
            Some(_) => return Err(HF::UnknownInstance),
        };
        let sha = sha256_hex(&a.bytes);
        let req = StageRequest {
            instance_id: id,
            build_id: 1,
            plate_revision_id: a.plate_revision_id,
            plate_ordinal: a.plate_ordinal,
            expected_sha256: &sha,
            bytes: &a.bytes,
        };
        let out = self
            .store
            .stage_and_dispatch(&req, &self.spec, None)
            .map_err(|e| match e {
                HE::StagingConflict | HE::HashMismatch { .. } => HF::ArtifactConflict,
                _ => HF::Unavailable,
            })?;
        let name = out
            .record
            .staged_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        Ok(Delivery {
            instance_id: out.record.instance_id,
            filename: name.into(),
            already_delivered: out.already_delivered,
        })
    }
    fn discover_native(&self) -> NativeSlicerReport {
        discover_all_macos(&self.roots)
    }
}

fn mount(root: &Path, flag: &str, base: &Path, log: &Path) -> (WriterOwner, Router) {
    let apps = base.join("Applications");
    let contents = apps.join("OrcaSlicer.app/Contents");
    fs::create_dir_all(contents.join("MacOS")).expect("mkdir");
    let bin = if cfg!(windows) {
        "OrcaSlicer.exe"
    } else {
        "OrcaSlicer"
    };
    let exe = contents.join("MacOS").join(bin);
    let log_d = log.display();
    fs::write(
        &exe,
        format!("#!/bin/sh\nprintf '%s\\n' \"$1\" >> \"{log_d}\"\n"),
    )
    .expect("m");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o750)).expect("chmod");
    }
    let plist = "<plist version=\"1.0\"><dict><key>CFBundleExecutable</key><string>OrcaSlicer</string><key>CFBundleShortVersionString</key><string>2.3.1</string></dict></plist>";
    fs::write(contents.join("Info.plist"), plist).expect("plist");
    let store = LocalHandoffStore::open(base.join("handoff-root")).expect("open");
    let roots = NativeRoots {
        home_dir: base.join("home"),
        system_applications: apps.clone(),
    };
    let slicer: Arc<dyn Handoff> = Arc::new(Adapter {
        store,
        spec: DispatchSpec::new(exe, vec![apps]),
        roots,
    });
    let owner = WriterOwner::open(root, Limits::default())
        .expect("writer")
        .0;
    let cfg = AcceptedHttpConfig::from_startup(loopback::ORIGIN, "default", Some(flag)).expect("c");
    let pol = auth::AuthPolicy {
        registration: auth::RegistrationPolicy::Open,
        session_tenant: auth::SessionTenantPolicy::AccountTenant,
        first_user: auth::FirstUserTenant::NewUser,
    };
    let reads = owner.accepted_reads().expect("reads");
    let plates = plates_router(cfg.clone(), owner.accepted_plates(pol).expect("plates"));
    (
        owner,
        exports_router_with_slicer(cfg, reads, Some(slicer)).merge(plates),
    )
}

type Env = (
    tempfile::TempDir,
    tempfile::TempDir,
    WriterOwner,
    Router,
    PathBuf,
);

async fn setup() -> Env {
    let (stmp, dir) = (tempfile::tempdir().expect("tmp"), data_dir());
    let log = stmp.path().join("dispatches.log");
    let init = initialize_fixture(dir.path()).to_string();
    let (owner, router) = mount(dir.path(), "1", stmp.path(), &log);
    let init_p = "/api/v2/plans/1/plates/initialize";
    let (st, ready) = loopback::send(&router, "POST", init_p, Some(&init), Some(COOKIE)).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ready["plate_revision_id"], 2);
    (stmp, dir, owner, router, log)
}

async fn post_h(r: &Router, rev: u64, ord: u32, inst: &str) -> (StatusCode, Value) {
    let b = json!({ "plate_revision_id": rev, "plate_ordinal": ord, "instance_id": inst });
    loopback::send(r, "POST", HANDOFF, Some(&b.to_string()), Some(COOKIE)).await
}

#[cfg(unix)]
async fn err(r: &Router, q: (u64, u32, &str), st: u16, code: &str) {
    let (got, body) = post_h(r, q.0, q.1, q.2).await;
    assert_eq!(got.as_u16(), st);
    assert_eq!(body["code"], code);
}

#[cfg(unix)]
async fn nostore(r: &Router, req: Builder, body: Vec<u8>) -> Value {
    let resp = loopback::respond(r, req, body).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()[header::CACHE_CONTROL], "no-store");
    let bytes = to_bytes(resp.into_body(), 1 << 16).await.expect("bytes");
    serde_json::from_slice(&bytes).expect("json")
}

fn dispatches(log: &Path) -> Vec<PathBuf> {
    let raw = fs::read_to_string(log).unwrap_or_default();
    raw.lines()
        .filter(|l| !l.is_empty())
        .map(PathBuf::from)
        .collect()
}

#[cfg(unix)]
#[tokio::test]
async fn ticket_t_45_handoff_http_picker_discovery_and_verified_delivery_survive_restart() {
    let (stmp, dir, owner, router, log) = setup().await;
    for p in [
        "/api/v2/slicer-instances",
        "/api/v2/slicer-instances/discovery",
    ] {
        let b = nostore(&router, Request::get(p).header("cookie", COOKIE), vec![]).await;
        assert!(!b.to_string().contains("Contents/MacOS"));
    }

    let zurl = "/api/v2/plans/1/exports/managed-3mf?plate_revision_id=2";
    let zresp =
        loopback::respond(&router, Request::get(zurl).header("cookie", COOKIE), vec![]).await;
    assert_eq!(zresp.status(), StatusCode::OK);
    let zb = to_bytes(zresp.into_body(), 1 << 20).await.expect("zip");
    let mut za = ZipArchive::new(Cursor::new(zb)).expect("zip");
    let mut exp = Vec::new();
    za.by_name("plates/0001.3mf")
        .expect("p1")
        .read_to_end(&mut exp)
        .expect("read");
    let sha = sha256_hex(&exp);

    let pl = json!({ "plate_revision_id": 2, "plate_ordinal": 1, "instance_id": "orca" });
    let hr = Request::post(HANDOFF)
        .header("content-type", "application/json")
        .header("cookie", COOKIE);
    let body = nostore(&router, hr, pl.to_string().into_bytes()).await;
    assert_eq!(body["instance_id"], "orca");
    assert_eq!(body["already_delivered"], false);
    assert_eq!(body["filename"], format!("plate-1-{sha}.3mf"));

    let ds = dispatches(&log);
    assert_eq!(ds.len(), 1);
    assert_eq!(fs::read(&ds[0]).expect("staged"), exp);
    let sql = rusqlite::Connection::open(dir.path().join("print-partner.db")).expect("db");
    let cnt: i64 = sql
        .query_row("SELECT COUNT(*) FROM durable_jobs", [], |r| r.get(0))
        .expect("c");
    assert_eq!(cnt, 0);
    let exp_next = fs::read_dir(dir.path().join("exports"))
        .expect("exp")
        .next();
    assert!(exp_next.is_none());

    drop((sql, router));
    owner.shutdown().expect("shutdown");
    let (owner2, router2) = mount(dir.path(), "1", stmp.path(), &log);
    let (st, replay) = post_h(&router2, 2, 1, "orca").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(replay["already_delivered"], true);
    assert_eq!(dispatches(&log).len(), 1);
    let store = LocalHandoffStore::open(stmp.path().join("handoff-root")).expect("reopen");
    let recs = store.load_history_records().expect("h");
    assert_eq!(recs.len(), 1);
    assert_eq!(recs[0].sha256, sha);
    owner2.shutdown().expect("shutdown2");
}

#[tokio::test]
async fn ticket_t_45_handoff_http_refuses_legacy_aliases_auth_boundaries_and_dual_write() {
    let (stmp, dir, owner, router, log) = setup().await;
    let adm = NetworkAdmission {
        origin: loopback::ORIGIN.into(),
        host: "127.0.0.1:4100".into(),
    };
    let net = router.clone().layer(Extension(adm));
    let raw =
        json!({ "plate_revision_id": 2, "plate_ordinal": 1, "instance_id": "orca" }).to_string();

    let unauth = loopback::send(&router, "POST", HANDOFF, Some(&raw), None)
        .await
        .0;
    assert_eq!(unauth, StatusCode::UNAUTHORIZED);
    let hdr = [("authorization", "Bearer key")];
    let raw_b = raw.into_bytes();
    let (sk, bk) = loopback::send_with_headers(
        &router,
        "POST",
        HANDOFF,
        Some("application/json"),
        raw_b,
        None,
        &hdr,
    )
    .await;
    assert_eq!(sk, StatusCode::FORBIDDEN);
    assert_eq!(bk["detail"], "Desktop session required");
    let (sn, bn) = post_h(&net, 2, 1, "orca").await;
    assert_eq!(sn, StatusCode::FORBIDDEN);
    assert_eq!(bn["detail"], "Local desktop only");

    let leg = json!({ "profile_id": 1, "expected_plate_revision_id": 2 }).to_string();
    for p in [
        "/slicer-instances/orca/open-accepted-plates",
        "/api/v1/slicer-instances/orca/open-accepted-plates",
    ] {
        let s = loopback::send(&router, "POST", p, Some(&leg), Some(COOKIE))
            .await
            .0;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }
    for p in [
        "/slicer-handoff/exchange-status",
        "/api/v1/slicer-handoff/exchange-status",
    ] {
        let s = loopback::send(&router, "GET", p, None, Some(COOKIE))
            .await
            .0;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }

    let cfg1 = AcceptedHttpConfig::from_startup(loopback::ORIGIN, "default", Some("1")).expect("c");
    let no_sl = exports_router(cfg1, owner.accepted_reads().expect("reads"));
    assert_eq!(post_h(&no_sl, 2, 1, "orca").await.0, StatusCode::NOT_FOUND);
    owner.shutdown().expect("shutdown");

    let (owner_off, router_off) = mount(dir.path(), "0", stmp.path(), &log);
    let off_st = post_h(&router_off, 2, 1, "orca").await.0;
    assert_eq!(off_st, StatusCode::NOT_FOUND);
    assert!(dispatches(&log).is_empty());
    owner_off.shutdown().expect("shutdown off");
}

#[cfg(unix)]
#[tokio::test]
async fn ticket_t_45_handoff_http_refuses_stale_revision_tampered_artifact_and_changed_source() {
    let (_stmp, dir, owner, router, log) = setup().await;
    err(&router, (1, 1, "orca"), 409, "plate_revision_changed").await;
    assert_eq!(post_h(&router, 2, 9, "orca").await.0, StatusCode::NOT_FOUND);
    err(&router, (2, 1, "unknown"), 404, "slicer_instance_not_found").await;

    assert_eq!(post_h(&router, 2, 1, "orca").await.0, StatusCode::OK);
    let staged_file = dispatches(&log).pop().expect("staged path");
    fs::write(&staged_file, b"tampered").expect("tamper");
    err(&router, (2, 1, "orca"), 409, "slicer_artifact_conflict").await;
    assert_eq!(fs::read(&staged_file).expect("read"), b"tampered");

    let stl = dir.path().join("repos/1/revisions/accepted/included.stl");
    fs::write(&stl, b"mutated").expect("m");
    err(&router, (2, 1, "orca"), 409, "source_files_unavailable").await;
    assert_eq!(dispatches(&log).len(), 1);
    owner.shutdown().expect("shutdown");
}
