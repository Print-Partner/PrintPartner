//! GRE-481: over HTTP MCP, a fresh tenant's `get_kit_catalog` holds only the
//! slot taxonomy; after importing the reference `docs/kit-catalog.yaml` it
//! lists that catalog's bases and presets, and `check_stack_compatibility`
//! warns `compat_mixed_family` once per pair of mixed printer families.
use super::mcp_rpc;
use pp_api::{
    mcp::{McpClients, McpFarm, McpHttpConfig, mcp_router},
    serving::Serving,
};
use pp_storage::{
    Limits, WriterOwner,
    auth::{self, Secret},
    kit_catalog::CatalogDocumentFormat,
    read_model::{Credential, build_workflow::PendingInputs},
};
use reqwest::{Client, Method};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

const SECRET: &str = "required-unit-fixture-secret";
const DATABASE: &[u8] =
    include_bytes!("../../../pp-storage/tests/fixtures/required-units/unchanged.db");
const REFERENCE_CATALOG: &str = include_str!("../../../../../docs/kit-catalog.yaml");
/// Build 1 shaped like a real mixed Build: an LDO Voron 2.4 base with an LDO
/// Voron Trident layered on it.
const MIXED_BUILD: &str = "UPDATE projects SET name='LDOVoron2' WHERE id=1;
    INSERT INTO projects(id,tenant_id,name,url,source_kind,source_type,branch) VALUES (2,'default','LDOVoronTrident','https://example.test/trident.git','github','github','main');
    INSERT INTO profile_layers(tenant_id,profile_id,layer_order,layer_type,project_id) VALUES ('default',1,1,'addon',2);";

struct Served {
    path: PathBuf,
    origin: String,
    client: Client,
    bearer: String,
    serving: Serving,
    owner: WriterOwner,
}

impl Served {
    async fn start() -> Self {
        let path = tempfile::tempdir().unwrap().keep();
        std::fs::write(path.join("print-partner.db"), DATABASE).unwrap();
        rusqlite::Connection::open(path.join("print-partner.db"))
            .unwrap()
            .execute_batch(MIXED_BUILD)
            .unwrap();
        let owner = WriterOwner::open(&path, Limits::default()).unwrap().0;
        let policy = mcp_rpc::policy();
        let (listener, origin) = mcp_rpc::listen().await;
        let auth = owner
            .rebuild_auth_with_policy(policy, Default::default())
            .unwrap();
        let reads = || Arc::new(owner.source_reads().unwrap());
        let router = mcp_router(
            McpHttpConfig::new(&origin, "default").unwrap(),
            auth.clone(),
            McpClients {
                sources: owner.source_files(policy).unwrap(),
                catalog: owner.catalog_key_access(policy, "default".into()).unwrap(),
                catalog_sessions: owner.catalog_access(policy).unwrap(),
                builds: owner
                    .build_graph_with_observations(policy, reads(), Default::default())
                    .unwrap(),
                workflow: owner
                    .build_workflow(policy, Arc::new(PendingInputs))
                    .unwrap(),
                drafts: owner
                    .working_drafts_with_observations(policy, reads(), Default::default())
                    .unwrap(),
                planning: owner
                    .build_planning(policy, owner.source_reads().unwrap())
                    .unwrap(),
                progress: owner.checkoff_progress().unwrap(),
                accepted: owner.accepted_reads_with_policy(policy).unwrap(),
                filaments: owner.filaments_with_policy(policy).unwrap(),
                jobs: owner.jobs(policy).unwrap(),
                web_discovery: None,
                review_observer: None,
                source_uploads: None,
                farm: McpFarm {
                    reads: owner.farm_reads(policy).unwrap(),
                    observations: Arc::new(pp_api::farm::Unwatched),
                    modules: owner.client(),
                    activity: owner.print_activity(policy).unwrap(),
                    inventory: None,
                },
            },
        );
        let created = tokio::task::spawn_blocking(move || {
            auth.submit(
                auth::Request::CreateKey {
                    session: Secret::new(SECRET.into()),
                },
                Arc::new(AtomicBool::new(false)),
                Duration::from_secs(2),
            )
            .unwrap()
            .recv()
            .unwrap()
            .unwrap()
        })
        .await
        .unwrap();
        let auth::Outcome::KeyCreated { key, .. } = created else {
            panic!("API key creation");
        };
        Self {
            path,
            origin,
            client: Client::builder().no_proxy().build().unwrap(),
            bearer: format!("Bearer {}", key.expose()),
            serving: Serving::start(listener, router),
            owner,
        }
    }

    async fn stop(mut self) {
        self.serving.stop().await.unwrap();
        self.owner.shutdown().unwrap();
        let _ = std::fs::remove_dir_all(&self.path);
    }

    fn import_reference_catalog(&self) {
        self.owner
            .kit_catalog(mcp_rpc::policy())
            .unwrap()
            .import_document(
                Credential::Session(Secret::new(SECRET.into())),
                REFERENCE_CATALOG,
                CatalogDocumentFormat::Yaml,
                Some(0),
                &AtomicBool::new(false),
                Duration::from_secs(5),
            )
            .unwrap();
    }

    async fn post(&self, headers: &[(&str, &str)], body: &Value) -> (u16, String, Option<String>) {
        let mut request = self
            .client
            .request(Method::POST, format!("{}/api/v1/mcp", self.origin))
            .header("authorization", &self.bearer)
            .header("origin", &self.origin)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(body.to_string());
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        mcp_rpc::send(request).await
    }

    async fn session(&self) -> String {
        let initialize = json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "gre-481", "version": "0.0.1" },
            },
        });
        let (status, body, session) = self.post(&[], &initialize).await;
        assert_eq!(status, 200, "{body}");
        let session = session.unwrap();
        let notified = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        let (status, body, _) = self.post(&headers(&session), &notified).await;
        assert_eq!(status, 202, "{body}");
        session
    }

    /// The tool's JSON result; panics on a tool error.
    async fn call(&self, session: &str, name: &str, arguments: Value) -> Value {
        let call = json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call",
            "params": { "name": name, "arguments": arguments } });
        let (status, body, _) = self.post(&headers(session), &call).await;
        assert_eq!(status, 200, "{body}");
        let rpc = mcp_rpc::rpc(&body);
        let text = rpc["result"]["content"][0]["text"].as_str().unwrap();
        assert_ne!(rpc["result"]["isError"], true, "{name}: {text}");
        serde_json::from_str(text).unwrap()
    }
}

fn headers(session: &str) -> [(&str, &str); 2] {
    [
        ("mcp-session-id", session),
        ("mcp-protocol-version", "2025-06-18"),
    ]
}

fn mixed_warnings(result: &Value) -> Vec<&Value> {
    result["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|w| w["code"] == "compat_mixed_family")
        .collect()
}

fn mixed_conflicts(result: &Value) -> Vec<&Value> {
    result["conflicts"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["reason"] == "mixed_printer_family")
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reference_catalog_drives_mixed_family_warnings_over_mcp() {
    let served = Served::start().await;
    let session = served.session().await;

    // (a) A fresh tenant sees the slot taxonomy only.
    let fresh = served.call(&session, "get_kit_catalog", json!({})).await;
    assert_eq!(fresh["catalog"]["bases"], json!({}));
    assert_eq!(fresh["catalog"]["stack_presets"], json!({}));
    assert!(fresh["catalog"]["addon_categories"]["toolhead"].is_object());
    let quiet = served
        .call(
            &session,
            "check_stack_compatibility",
            json!({ "plan_id": 1 }),
        )
        .await;
    assert_eq!(quiet["layers"], json!(["LDOVoron2", "LDOVoronTrident"]));
    assert!(mixed_warnings(&quiet).is_empty());

    // (b) The imported reference catalog lists its bases and presets.
    served.import_reference_catalog();
    let imported = served.call(&session, "get_kit_catalog", json!({})).await;
    let summary = imported["summary"].as_str().unwrap();
    for base in ["ldo_voron_2.4", "ldo_voron_trident", "voron_0"] {
        assert!(imported["catalog"]["bases"][base].is_object(), "{base}");
        assert!(
            summary.contains(&format!("- {base}: ")),
            "{base}: {summary}"
        );
    }
    for preset in ["voron_2.4_stock_sb_tap", "ldo_2.4_sb_tap"] {
        assert!(
            imported["catalog"]["stack_presets"][preset].is_object(),
            "{preset}"
        );
        assert!(
            summary.contains(&format!("- {preset}: base=")),
            "{preset}: {summary}"
        );
    }

    // (c) Plan 1 mixes the 2.4 and Trident families.
    let plan = served
        .call(
            &session,
            "check_stack_compatibility",
            json!({ "plan_id": 1 }),
        )
        .await;
    let warns = mixed_warnings(&plan);
    assert_eq!(warns.len(), 1, "{plan}");
    assert_eq!(
        warns[0]["message"],
        r#""LDOVoron2" (printer family "voron_2.4") and "LDOVoronTrident" (printer family "voron_trident") mix different printer families."#
    );
    assert_eq!(warns[0]["sources"], json!(["LDOVoron2", "LDOVoronTrident"]));
    assert_eq!(mixed_conflicts(&plan).len(), 1);

    // Adding the Trident again reports the pair once.
    let adding = served
        .call(
            &session,
            "check_stack_compatibility",
            json!({ "plan_id": 1, "adding": "LDOVoronTrident" }),
        )
        .await;
    assert_eq!(adding["adding"], "LDOVoronTrident");
    assert_eq!(mixed_warnings(&adding).len(), 1, "{adding}");
    assert_eq!(
        mixed_conflicts(&adding),
        [&json!({ "a": "LDOVoron2", "b": "LDOVoronTrident", "reason": "mixed_printer_family" })]
    );

    // Adding the Trident onto a clean single-base stack also deduplicates to one warning/conflict.
    let adding_new = served
        .call(
            &session,
            "check_stack_compatibility",
            json!({ "layers": ["LDOVoron2"], "adding": "LDOVoronTrident" }),
        )
        .await;
    assert_eq!(mixed_warnings(&adding_new).len(), 1, "{adding_new}");
    assert_eq!(
        mixed_conflicts(&adding_new),
        [&json!({ "a": "LDOVoron2", "b": "LDOVoronTrident", "reason": "mixed_printer_family" })]
    );

    // An addon made for another family warns against the base.
    let pancake = served
        .call(
            &session,
            "check_stack_compatibility",
            json!({ "layers": ["LDOVoron2", "voron_0_pancake_board"] }),
        )
        .await;
    let warns = mixed_warnings(&pancake);
    assert_eq!(warns.len(), 1, "{pancake}");
    assert_eq!(
        warns[0]["message"],
        r#""voron_0_pancake_board" only targets printer family "voron_0" (plan has "LDOVoron2" in "voron_2.4")."#
    );

    // One family: the LDO and stock 2.4 bases with their default addons.
    let same = served
        .call(
            &session,
            "check_stack_compatibility",
            json!({ "layers": ["LDOVoron2", "Voron-2", "Voron-Stealthburner", "Voron-Tap"] }),
        )
        .await;
    assert!(mixed_warnings(&same).is_empty(), "{same}");
    assert!(mixed_conflicts(&same).is_empty(), "{same}");

    served.stop().await;
}
