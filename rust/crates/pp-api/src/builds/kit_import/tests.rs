use super::*;
use crate::auth::{AuthHttpConfig, CookieTransport, ProviderClient, ResetMailer, auth_router};
use pp_services::kit::MAX_KIT_JSON_BYTES;
use pp_storage::{
    Limits, WriterOwner,
    auth::{AuthPolicy, FirstUserTenant, RegistrationPolicy, SessionTenantPolicy},
    build_graph::PositiveId,
    working_drafts::{
        observation::PreparationLimits,
        source_reads::{SourceFilesystemPolicy, SourceReads},
    },
};
use reqwest::Client;
use serde_json::{Value, json};
use std::{
    fs,
    io::{Cursor, Write},
    sync::{Arc, Mutex, atomic::AtomicBool},
    time::Duration,
};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

fn policy() -> AuthPolicy {
    AuthPolicy {
        registration: RegistrationPolicy::Open,
        first_user: FirstUserTenant::NewUser,
        session_tenant: SessionTenantPolicy::AccountTenant,
    }
}

async fn bind() -> tokio::net::TcpListener {
    tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap()
}

struct Fixture {
    dir: tempfile::TempDir,
    owner: Arc<Mutex<WriterOwner>>,
    builds: BuildGraphClient,
    server: crate::serving::Serving,
    origin: String,
    client: Client,
    tenant_a: String,
    cookie_a: String,
    cookie_b: String,
    api_key_a: String,
}

impl Fixture {
    async fn open(flag: Option<&str>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (owner_raw, _) = WriterOwner::open(dir.path(), Limits::default()).unwrap();
        let owner = Arc::new(Mutex::new(owner_raw));
        let chosen = policy();
        let client = Client::builder().no_proxy().build().unwrap();

        let bound = bind().await;
        let boot_origin = format!("http://{}", bound.local_addr().unwrap());
        let auth = owner.lock().unwrap().auth_with_policy(chosen).unwrap();
        let mut bootstrap = crate::serving::Serving::start(
            bound,
            auth_router(
                AuthHttpConfig::new(
                    &boot_origin,
                    CookieTransport::LoopbackHttp,
                    false,
                    None,
                    false,
                )
                .unwrap(),
                auth,
                ProviderClient::new(None, None).unwrap(),
                ResetMailer::disabled(),
            ),
        );
        let (cookie_a, tenant_a) = register(&client, &boot_origin, "imp-a@example.test").await;
        let api_key_a = create_api_key(&client, &boot_origin, &cookie_a).await;
        let (cookie_b, _) = register(&client, &boot_origin, "imp-b@example.test").await;
        bootstrap.stop().await.unwrap();

        let reads = Arc::new(
            SourceReads::new(dir.path())
                .with_filesystem_policy(SourceFilesystemPolicy::for_auth(&chosen)),
        );
        let builds = owner
            .lock()
            .unwrap()
            .build_graph_with_observations(chosen, reads, PreparationLimits::default())
            .unwrap();

        let bound = bind().await;
        let origin = format!("http://{}", bound.local_addr().unwrap());
        let config = AcceptedHttpConfig::from_startup(&origin, &tenant_a, flag).unwrap();
        let server =
            crate::serving::Serving::start(bound, kit_import_router(config, builds.clone()));
        Self {
            dir,
            owner,
            builds,
            server,
            origin,
            client,
            tenant_a,
            cookie_a,
            cookie_b,
            api_key_a,
        }
    }

    fn seed_source(&self, id: i64, tenant: &str, name: &str, files: &[(&str, &[u8])]) {
        let root = self.dir.path().join("repos").join(id.to_string());
        for (rel, bytes) in files {
            let p = root.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, bytes).unwrap();
        }
        let db = rusqlite::Connection::open(self.dir.path().join("print-partner.db")).unwrap();
        db.execute(
            "INSERT INTO projects(id,tenant_id,name,url,source_kind,source_type,branch,local_path) VALUES(?1,?2,?3,?4,'github','git','main',?5)",
            rusqlite::params![
                id,
                tenant,
                name,
                format!("https://github.com/org/source-{id}.git"),
                root.to_string_lossy().into_owned(),
            ],
        )
        .unwrap();
    }

    async fn upload(
        &self,
        path: &str,
        auth: Option<(&str, &str)>,
        field_name: &str,
        filename: &str,
        content: Vec<u8>,
        new_name: Option<&str>,
    ) -> reqwest::Response {
        let (content_type, payload) = multipart_payload(field_name, filename, &content, new_name);
        let mut req = self
            .client
            .post(format!("{}{path}", self.origin))
            .header("Origin", &self.origin)
            .header("Content-Type", content_type)
            .body(payload);
        if let Some((name, value)) = auth {
            req = req.header(name, value);
        }
        req.send().await.unwrap()
    }

    fn db(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.dir.path().join("print-partner.db")).unwrap()
    }

    async fn stop(mut self) {
        self.server.stop().await.unwrap();
        drop(self.builds);
        let owner =
            Arc::try_unwrap(self.owner).unwrap_or_else(|_| panic!("router still holds storage"));
        owner.into_inner().unwrap().shutdown().unwrap();
    }
}

async fn register(client: &Client, origin: &str, email: &str) -> (String, String) {
    let res = client
        .post(format!("{origin}/auth/register"))
        .header("Origin", origin)
        .json(&json!({"email": email, "password": "password-1234"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{email}");
    let cookie = res.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let body: Value = crate::problem::without_envelope(res.json().await.unwrap());
    let tenant = body["user"]["user_id"].as_str().unwrap().to_owned();
    (cookie, tenant)
}

async fn create_api_key(client: &Client, origin: &str, cookie: &str) -> String {
    let res = client
        .post(format!("{origin}/settings/api-keys"))
        .header("Origin", origin)
        .header("Cookie", cookie)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 201);
    crate::problem::without_envelope(res.json().await.unwrap())["key"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn multipart_payload(
    field_name: &str,
    filename: &str,
    content: &[u8],
    new_name: Option<&str>,
) -> (String, Vec<u8>) {
    let boundary = "----pp-kit-import-boundary";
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
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{field_name}\"; filename=\"{filename}\"\r\nContent-Type: application/zip\r\n\r\n"
        )
        .as_bytes(),
    );
    payload.extend_from_slice(content);
    payload.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), payload)
}

fn stored_zip(entry_name: &str, bytes: &[u8]) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    writer.start_file(entry_name, opts).unwrap();
    writer.write_all(bytes).unwrap();
    writer.finish().unwrap().into_inner()
}

fn kit_zip(bundle: &Value) -> Vec<u8> {
    stored_zip(
        "kit.json",
        serde_json::to_string(bundle).unwrap().as_bytes(),
    )
}

fn find_bytes(haystack: &[u8], needle: &[u8], from_end: bool) -> usize {
    if from_end {
        haystack
            .windows(needle.len())
            .rposition(|w| w == needle)
            .unwrap()
    } else {
        haystack
            .windows(needle.len())
            .position(|w| w == needle)
            .unwrap()
    }
}

fn oversized_declared_archive() -> Vec<u8> {
    let mut archive = kit_zip(&json!({
        "format": "print-partner-kit",
        "version": 3,
        "layers": [],
        "parts": [],
    }));
    let local = find_bytes(&archive, &[0x50, 0x4b, 0x03, 0x04], false);
    let central = find_bytes(&archive, &[0x50, 0x4b, 0x01, 0x02], true);
    let bogus = (MAX_KIT_JSON_BYTES as u32 + 1).to_le_bytes();
    archive[local + 22..local + 26].copy_from_slice(&bogus);
    archive[central + 24..central + 28].copy_from_slice(&bogus);
    archive
}

fn valid_bundle(slug: Option<&str>, include_progress: bool) -> Value {
    let mut trim = json!({
        "match_key": "stls/trim_x2.stl",
        "relative_path": "stls/trim_x2.stl",
        "source_layer": "base:Base",
        "included": false,
        "quantity_override": 3,
        "role": "accent",
        "filament_custom_hex": "#ff5500"
    });
    if include_progress {
        trim["print_units"] = json!([true, true, false]);
    }
    let mut frame = json!({
        "match_key": "stls/frame.stl",
        "relative_path": "stls/frame.stl",
        "source_layer": "base:Base",
        "filament_color_id": "esun-black"
    });
    if include_progress {
        frame["print_units"] = json!([false]);
    }
    let mut src = json!({
        "name": "Base",
        "url": "https://github.com/org/source-1.git",
        "branch": "main",
        "source_kind": "github",
        "role": "base",
        "category": "Printer kits",
        "import_rules": ["stls/**"]
    });
    if let Some(s) = slug {
        src["manifest_community_slug"] = json!(s);
    }
    json!({
        "format": "print-partner-kit",
        "version": 3,
        "exported_at": "2026-11-30T00:00:00.000Z",
        "profile": { "name": "Original Kit", "order_number": "ORD-1" },
        "sources": [src],
        "layers": [{
            "layer_order": 0,
            "layer_type": "base",
            "project": { "name": "Base", "url": "https://github.com/org/source-1.git" }
        }],
        "kit_manifest": { "name": "Original Kit", "selections": { "hotend": ["dragon"] } },
        "parts": [trim, frame]
    })
}

#[tokio::test]
async fn absent_when_rebuild_flag_is_off() {
    let fx = Fixture::open(None).await;
    for path in [ROUTE_KIT_IMPORT, ROUTE_KIT_IMPORT_V1] {
        let res = fx
            .upload(
                path,
                Some(("Cookie", &fx.cookie_a)),
                "file",
                "k.print-partner-kit.zip",
                kit_zip(&valid_bundle(None, false)),
                None,
            )
            .await;
        assert_eq!(res.status(), 404, "{path}");
    }
    fx.stop().await;
}

#[tokio::test]
async fn validation_auth_and_error_mappings() {
    let fx = Fixture::open(Some("1")).await;
    for path in [ROUTE_KIT_IMPORT, ROUTE_KIT_IMPORT_V1] {
        let unauth = fx
            .upload(
                path,
                None,
                "file",
                "k.print-partner-kit.zip",
                kit_zip(&valid_bundle(None, false)),
                None,
            )
            .await;
        assert_eq!(unauth.status(), 401, "{path}");

        let non_mp = fx
            .client
            .post(format!("{}{path}", fx.origin))
            .header("Origin", &fx.origin)
            .header("Cookie", &fx.cookie_a)
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(non_mp.status(), 415, "{path}");

        let wrong_field = fx
            .upload(
                path,
                Some(("Cookie", &fx.cookie_a)),
                "unexpected",
                "hostile.print-partner-kit.zip",
                b"not a kit".to_vec(),
                None,
            )
            .await;
        assert_eq!(wrong_field.status(), 400, "{path}");
        let body: Value = wrong_field.json().await.unwrap();
        assert_eq!(body["detail"], "Kit bundle file required");

        let oversized = fx
            .upload(
                path,
                Some(("Cookie", &fx.cookie_a)),
                "file",
                "oversized.print-partner-kit.zip",
                oversized_declared_archive(),
                None,
            )
            .await;
        assert_eq!(oversized.status(), 413, "{path}");
        let body: Value = oversized.json().await.unwrap();
        assert_eq!(body["detail"], KIT_JSON_TOO_LARGE_DETAIL);

        let bad_slug = fx
            .upload(
                path,
                Some(("Cookie", &fx.cookie_a)),
                "file",
                "badslug.print-partner-kit.zip",
                kit_zip(&valid_bundle(Some("../etc/passwd"), false)),
                None,
            )
            .await;
        assert_eq!(bad_slug.status(), 400, "{path}");
        let body: Value = bad_slug.json().await.unwrap();
        assert_eq!(body["detail"], INVALID_COMMUNITY_MANIFEST_SLUG_DETAIL);

        for mut bad_part in [
            json!({"match_key": "a.stl", "included": "yes"}),
            json!({"match_key": "a.stl", "quantity_override": 0}),
            json!({"match_key": "a.stl", "role": 42}),
        ] {
            let mut doc = valid_bundle(None, false);
            doc["parts"] = json!([bad_part.take()]);
            let resp = fx
                .upload(
                    path,
                    Some(("Cookie", &fx.cookie_a)),
                    "file",
                    "badpart.print-partner-kit.zip",
                    kit_zip(&doc),
                    None,
                )
                .await;
            assert_eq!(resp.status(), 400, "{path}");
        }
    }
    fx.stop().await;
}

#[tokio::test]
async fn editable_and_accepted_imports_via_both_aliases_and_tenant_isolation() {
    let fx = Fixture::open(Some("1")).await;
    fx.seed_source(
        1,
        &fx.tenant_a,
        "Base",
        &[
            ("stls/frame.stl", b"solid frame\nendsolid frame\n"),
            ("stls/trim_x2.stl", b"solid trim\nendsolid trim\n"),
        ],
    );

    let ed = fx
        .upload(
            ROUTE_KIT_IMPORT,
            Some(("Cookie", &fx.cookie_a)),
            "file",
            "editable.print-partner-kit.zip",
            kit_zip(&valid_bundle(Some("voron-stealthburner"), false)),
            Some("Editable Override"),
        )
        .await;
    assert_eq!(ed.status(), 200);
    assert_eq!(ed.headers()["cache-control"], "no-store");
    let ed_body: Value = ed.json().await.unwrap();
    assert_eq!(ed_body["profile_name"], "Editable Override");
    assert_eq!(ed_body["layers_imported"], 1);
    assert_eq!(ed_body["parts_imported"], 2);
    assert_eq!(ed_body["warnings"], json!([]));
    assert!(ed_body["progress_intent"].is_null());

    let acc = fx
        .upload(
            ROUTE_KIT_IMPORT_V1,
            Some(("Authorization", &format!("Bearer {}", fx.api_key_a))),
            "file",
            "accepted.print-partner-kit.zip",
            kit_zip(&valid_bundle(None, true)),
            Some("Accepted Intent"),
        )
        .await;
    assert_eq!(acc.status(), 200);
    let acc_body: Value = acc.json().await.unwrap();
    assert_eq!(acc_body["profile_name"], "Accepted Intent");
    assert_eq!(acc_body["layers_imported"], 1);
    assert_eq!(acc_body["parts_imported"], 2);
    assert_eq!(
        acc_body["progress_intent"]["applied_to_physical_checkoff"],
        false
    );
    let intent_parts = acc_body["progress_intent"]["parts"].as_array().unwrap();
    let trim_intent = intent_parts
        .iter()
        .find(|p| p["match_key"] == "stls/trim_x2.stl")
        .unwrap();
    assert_eq!(trim_intent["printed_count"], 2);

    // Physical Checkoff remains 0 on both imported Plans.
    let ed_id = ed_body["profile_id"].as_i64().unwrap();
    let acc_id = acc_body["profile_id"].as_i64().unwrap();
    let checkoff_sum: i64 = fx
        .db()
        .query_row(
            "SELECT COALESCE(SUM(pp.completed + pp.assembled), 0) FROM print_progress pp JOIN parts r ON r.id=pp.part_id WHERE r.profile_id IN (?1, ?2)",
            [ed_id, acc_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(checkoff_sum, 0);

    // Tenant B does not match tenant A's Source row (`unmatched_sources` populated).
    let b_resp = fx
        .upload(
            ROUTE_KIT_IMPORT,
            Some(("Cookie", &fx.cookie_b)),
            "file",
            "tenant-b.print-partner-kit.zip",
            kit_zip(&valid_bundle(None, false)),
            None,
        )
        .await;
    assert_eq!(b_resp.status(), 200);
    let b_body: Value = b_resp.json().await.unwrap();
    assert_eq!(b_body["layers_imported"], 0);
    assert_eq!(b_body["parts_imported"], 0);
    assert_eq!(
        b_body["unmatched_sources"].as_array().map(Vec::len),
        Some(1)
    );

    // Confirm tenant B cannot read tenant A's imported progress intent via storage key.
    let cred_b = pp_storage::read_model::Credential::Session(pp_storage::auth::Secret::new(
        fx.cookie_b.strip_prefix("pp_session=").unwrap().to_owned(),
    ));
    assert_eq!(
        fx.builds
            .read_kit_import_progress_intent(
                cred_b,
                PositiveId::new(acc_id as u64).unwrap(),
                &AtomicBool::new(false),
                Duration::from_secs(2),
            )
            .unwrap(),
        None
    );

    fx.stop().await;
}
