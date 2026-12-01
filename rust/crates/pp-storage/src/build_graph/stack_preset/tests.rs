use super::*;
use crate::{
    Limits, WriterOwner,
    auth::{AuthPolicy, FirstUserTenant, RegistrationPolicy, Secret, SessionTenantPolicy},
    build_graph::{BuildCommand, BuildName, BuildOutcome},
    kit_catalog::{CatalogDocumentFormat, KitCatalog},
    read_model::Credential,
    working_drafts::{
        observation::{
            ArtifactRead, CheckoutManifestUse, DocumentRead, DraftReads, InventoryPath,
            OwnedCatalogReadRequest, OwnedCheckoutReadRequest, OwnedStlReadRequest,
            PreparationBudget, PreparationLimits, ReadFailure, ReadResult, StlInventory,
            StlRootRead,
        },
        source_reads::{SourceFilesystemPolicy, SourceReads},
    },
    write::test_support::{WAIT, first_session, opened},
};
use rusqlite::Connection;
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

const POLICY: AuthPolicy = AuthPolicy {
    registration: RegistrationPolicy::FirstAccountOnly,
    session_tenant: SessionTenantPolicy::SingleAccountDefault,
    first_user: FirstUserTenant::NewUser,
};

fn cred(token: &str) -> Credential {
    Credential::Session(Secret::new(token.to_owned()))
}

struct Fixture {
    dir: tempfile::TempDir,
    owner: WriterOwner,
    session: String,
    builds: BuildGraphClient,
    cancel: AtomicBool,
}

impl Fixture {
    fn open() -> Self {
        let (dir, owner) = opened(Limits::default());
        let session = first_session(&owner);
        let reads = Arc::new(
            SourceReads::new(dir.path())
                .with_filesystem_policy(SourceFilesystemPolicy::for_auth(&POLICY)),
        );
        let builds = owner
            .build_graph_with_observations(POLICY, reads, PreparationLimits::default())
            .unwrap();
        Self {
            dir,
            owner,
            session,
            builds,
            cancel: AtomicBool::new(false),
        }
    }
    fn db(&self) -> Connection {
        Connection::open(self.dir.path().join("print-partner.db")).unwrap()
    }
    fn exec(&self, cmd: BuildCommand) -> BuildOutcome {
        self.builds
            .execute(cred(&self.session), cmd, Arc::default(), WAIT)
            .unwrap()
    }
    fn add_source(&self, id: i64, name: &str, local_path: Option<&str>) {
        self.db().execute("INSERT INTO projects(id,tenant_id,name,url,source_kind,source_type,branch,local_path) VALUES(?1,'default',?2,?3,'github','github','main',?4)", params![id, name, format!("https://example.test/{name}.git"), local_path]).unwrap();
    }
    fn build(&self, name: &str, base: Option<i64>) -> PositiveId {
        let BuildOutcome::Created { profile, .. } = self.exec(BuildCommand::Create {
            name: BuildName::parse(name.into()).unwrap(),
            base_source: base.map(|id| PositiveId::new(id as u64).unwrap()),
        }) else {
            panic!()
        };
        PositiveId::new(profile.id as u64).unwrap()
    }
    fn catalog(&self, yaml: &str) {
        self.owner
            .kit_catalog(POLICY)
            .unwrap()
            .import_document(
                cred(&self.session),
                yaml,
                CatalogDocumentFormat::Yaml,
                None,
                &self.cancel,
                WAIT,
            )
            .unwrap();
    }
    fn apply_req(
        &self,
        req: ApplyStackPresetRequest,
    ) -> Result<ApplyStackPresetOutcome, StackPresetError> {
        self.builds
            .apply_stack_preset(cred(&self.session), req, &self.cancel, WAIT)
    }
    fn apply(
        &self,
        build: PositiveId,
        id: &str,
    ) -> Result<ApplyStackPresetOutcome, StackPresetError> {
        self.apply_req(ApplyStackPresetRequest::new(build, id))
    }
    fn layer_srcs(&self, build: PositiveId) -> Vec<Option<i64>> {
        let BuildOutcome::Layers { layers, .. } = self.exec(BuildCommand::ListLayers { build })
        else {
            panic!()
        };
        layers.into_iter().map(|l| l.project_id).collect()
    }
    fn src(&self, id: i64) -> (String, Option<String>, Option<String>) {
        self.db()
            .query_row(
                "SELECT branch,tag,metadata_json FROM projects WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap()
    }
}

#[test]
fn resolve_preset_id_and_base_ref_match_node_rules() {
    let cat: KitCatalog = serde_json::from_value(json!({
        "version": 1, "bases": { "ex": { "source_name": "Example-Printer" } },
        "stack_presets": {
            "example_kit_r2": { "label": "Example Kit R2", "base": "ex", "base_tag": "EX-R2", "base_branch": "main" },
            "example_stock": { "label": "Example Printer stock", "base": "ex", "base_branch": " develop " }
        }
    })).unwrap();
    for (raw, want) in [
        ("example_kit_r2", Some("example_kit_r2")),
        ("Example Kit R2", Some("example_kit_r2")),
        ("Example_Kit_R2", Some("example_kit_r2")),
        ("my_example_kit_r2_build", Some("example_kit_r2")),
        ("not_a_real_preset", None),
        ("some_other_vendor_r2", None),
        ("   ", None),
        ("---", None),
    ] {
        assert_eq!(resolve_stack_preset_id(raw, &cat).as_deref(), want, "{raw}");
    }
    assert_eq!(
        stack_preset_base_ref(&cat.stack_presets["example_kit_r2"]),
        BaseGitRef {
            tag: Some("EX-R2".into()),
            branch: None
        }
    );
    assert_eq!(
        stack_preset_base_ref(&cat.stack_presets["example_stock"]),
        BaseGitRef {
            tag: None,
            branch: Some("develop".into())
        }
    );
}

#[test]
fn applies_base_tag_and_branch_idempotently_preserving_kit_fields() {
    let f = Fixture::open();
    f.catalog(include_str!(
        "../../../../../../web/apps/server/src/test-fixtures/kit-workspace/kit-catalog.yaml"
    ));
    for (id, name) in [
        (1, "Example-Printer"),
        (2, "Example-Toolhead"),
        (3, "Example-Probe"),
    ] {
        f.add_source(id, name, None);
    }
    let build = f.build("Example R2", Some(1));
    f.db().execute_batch(&format!("INSERT INTO app_settings(tenant_id,key,value) VALUES('default','kit_manifest_{id}','{{\"include\":[\"frame.stl\"],\"exclude\":[\"old.stl\"]}}'); UPDATE build_profiles SET config_modified_at='before' WHERE id={id};", id = build.get())).unwrap();

    let first = f.apply(build, "Example Kit R2").unwrap();
    assert_eq!(
        (
            first.preset_id.as_str(),
            first.tag.as_deref(),
            first.needs_sync
        ),
        ("example_kit_r2", Some("EX-R2"), true)
    );
    assert_eq!(
        first
            .layers
            .iter()
            .map(|l| l.project_id)
            .collect::<Vec<_>>(),
        vec![Some(1), Some(2), Some(3)]
    );
    let (branch, tag, meta_raw) = f.src(1);
    assert_eq!((branch.as_str(), tag.as_deref()), ("main", Some("EX-R2")));
    let meta: Value = serde_json::from_str(meta_raw.as_deref().unwrap()).unwrap();
    assert_eq!(
        (&meta["sync_required"], &meta["remote_update_status"]),
        (&json!(true), &json!("unknown"))
    );
    let kit: Value = serde_json::from_str(
        &f.db()
            .query_row(
                "SELECT value FROM app_settings WHERE key=?1",
                [format!("kit_manifest_{}", build.get())],
                |r| r.get::<_, String>(0),
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        (&kit["include"], &kit["exclude"]),
        (&json!(["frame.stl"]), &json!(["old.stl"]))
    );
    assert!(!f.apply(build, "example_kit_r2").unwrap().needs_sync);
    assert!(!f.dir.path().join("kit-catalog.yaml").exists());

    f.catalog("version: 1\nbases:\n  p:\n    source_name: Example-Printer\nstack_presets:\n  dev:\n    base: p\n    base_branch: develop\n");
    let br = f.apply(build, "dev").unwrap();
    assert!(br.needs_sync && br.branch.as_deref() == Some("develop") && br.tag.is_none());
    assert_eq!((f.src(1).0.as_str(), f.src(1).1), ("develop", None));
    assert!(!f.apply(build, "dev").unwrap().needs_sync);
}

#[test]
fn replaces_pick_one_addons_and_logs_excludes_and_decisions() {
    let f = Fixture::open();
    f.catalog("version: 1\nbases:\n  p: { source_name: Base }\naddon_categories:\n  toolhead:\n    rule: pick_one\n    sources: [{ name: TH-A }, { name: TH-B }, { name: TH-C }]\n  leds:\n    rule: pick_any\n    sources: [{ name: LED-Bar }, { name: LED-Missing }]\nstack_presets:\n  upgrade:\n    base: p\n    addon_sources: [TH-B, LED-Missing]\n    default_selections: { extras: [\" skirts \", \" panels \"] }\n");
    for (id, name) in [
        (1, "Base"),
        (2, "TH-A"),
        (3, "TH-B"),
        (4, "TH-C"),
        (5, "LED-Bar"),
    ] {
        f.add_source(id, name, None);
    }
    let build = f.build("Upgrade", Some(1));
    f.db().execute_batch(&format!("INSERT INTO profile_layers(id,tenant_id,profile_id,layer_order,layer_type,project_id) VALUES(100,'default',{id},1,'addon',2),(101,'default',{id},2,'addon',4),(102,'default',{id},3,'addon',5); INSERT INTO app_settings(tenant_id,key,value) VALUES('default','kit_manifest_{id}','{{\"exclude\":[\"stock.stl\"]}}');", id = build.get())).unwrap();

    let mut req = ApplyStackPresetRequest::new(build, "upgrade");
    req.suggested_excludes = vec![" stock.stl ".into(), "".into(), " probe.stl ".into()];
    req.decision = Some(AppliedPresetDecision::from_action(
        &json!({ "type": "apply_stack_preset", "params": {"preset_id": "upgrade"}, "label": "Apply", "summary": "Applies upgrade" }),
    ));
    let res = f.apply_req(req).unwrap();
    assert_eq!(res.missing_sources, vec!["LED-Missing".to_owned()]);
    assert_eq!(
        res.exclude,
        Some(vec!["stock.stl".into(), "probe.stl".into()])
    );
    assert_eq!(
        res.selections.get("extras"),
        Some(&SelectionValue::Multiple(vec![
            "skirts".into(),
            "panels".into()
        ]))
    );
    assert_eq!(
        res.layers
            .iter()
            .map(|l| (l.id, l.layer_order, l.project_id))
            .collect::<Vec<_>>(),
        vec![(1, 0, Some(1)), (100, 1, Some(3)), (102, 3, Some(5))]
    );
    let (kind, logged): (String, String) = f
        .db()
        .query_row(
            "SELECT kind,result_json FROM plan_decisions WHERE profile_id=?1",
            [build.get() as i64],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(kind, "applied_action");
    assert_eq!(
        serde_json::from_str::<Value>(&logged).unwrap()["exclude"],
        json!(["stock.stl", "probe.stl"])
    );
}

#[test]
fn refuses_unknown_missing_base_and_over_limit_selections_with_zero_writes() {
    let f = Fixture::open();
    let repo_dir = f.dir.path().join("repos/2");
    std::fs::create_dir_all(&repo_dir).unwrap();
    std::fs::write(repo_dir.join("part.stl"), b"solid p\nendsolid p\n").unwrap();
    std::fs::write(repo_dir.join("print-partner.manifest.yaml"), "format: print-partner-manifest\nversion: 2\noption_groups:\n  extras:\n    rule: pick_n\n    max: 1\n    variants:\n      - { id: skirts, parts: [\"skirts/**\"] }\n      - { id: panels, parts: [\"panels/**\"] }\n  mode:\n    rule: pick_one\n    variants:\n      - { id: stock, parts: [\"part.stl\"] }\n").unwrap();

    f.add_source(1, "Original", None);
    f.add_source(2, "Bounded", Some(repo_dir.to_str().unwrap()));
    let build = f.build("Bounded", Some(1));
    f.db()
        .execute(
            "UPDATE build_profiles SET config_modified_at='frozen' WHERE id=?1",
            [build.get() as i64],
        )
        .unwrap();

    assert!(matches!(
        f.apply(build, "example_kit_r2").unwrap_err(),
        StackPresetError::UnknownStackPreset { .. }
    ));
    assert!(matches!(
        f.apply(build, "   ").unwrap_err(),
        StackPresetError::PresetIdRequired
    ));
    assert!(matches!(
        f.apply(PositiveId::new(999).unwrap(), "example_kit_r2")
            .unwrap_err(),
        StackPresetError::MissingBuild
    ));

    f.catalog("version: 1\nbases:\n  m: { source_name: Missing }\n  b: { source_name: Bounded }\nstack_presets:\n  no_base: { base: m, base_tag: v2 }\n  over_limit: { base: b, base_tag: future, default_selections: { extras: [skirts, panels] } }\n  empty_pick_one: { base: b, base_tag: future, default_selections: { mode: [] } }\n");
    assert!(
        matches!(f.apply(build, "no_base").unwrap_err(), StackPresetError::BaseSourceMissing { ref source_name } if source_name == "Missing")
    );
    assert_eq!(
        f.apply(build, "over_limit").unwrap_err().to_string(),
        "stack_presets.over_limit.default_selections.extras must contain no more than 1 variant id"
    );
    assert_eq!(
        f.apply(build, "empty_pick_one").unwrap_err().to_string(),
        "stack_presets.empty_pick_one.default_selections.mode must contain at least one variant id"
    );
    assert_eq!(f.layer_srcs(build), vec![Some(1)]);
    assert_eq!(f.src(2), ("main".into(), None, None));
}

#[test]
fn rolls_back_on_duplicate_attachment_and_stale_observation() {
    #[derive(Clone)]
    struct FlipReads(Arc<AtomicUsize>, bool);
    struct Inv(Vec<InventoryPath>);
    impl DraftReads for FlipReads {
        fn read_checkout_manifest(
            &self,
            _: &OwnedCheckoutReadRequest,
            _: CheckoutManifestUse,
            b: &mut PreparationBudget<'_>,
        ) -> ReadResult<DocumentRead> {
            let call = self.0.fetch_add(1, Ordering::SeqCst);
            let mut bytes = b"option_groups:\n  mode:\n    rule: pick_one\n    variants:\n      - id: stock\n        parts: [part.stl]\n".to_vec();
            if (self.1 && call % 2 == 1) || (!self.1 && call == 1) {
                bytes.extend_from_slice(b"# flipped\n");
            }
            b.document(bytes.len(), bytes.len())?;
            Ok(DocumentRead::Bytes(bytes))
        }
        fn resolve_stl_root(
            &self,
            _: &OwnedStlReadRequest,
            b: &mut PreparationBudget<'_>,
        ) -> ReadResult<Box<dyn StlRootRead>> {
            b.check()?;
            Ok(Box::new(self.clone()))
        }
        fn read_catalog_document(
            &self,
            _: &OwnedCatalogReadRequest,
            _: &mut PreparationBudget<'_>,
        ) -> ReadResult<DocumentRead> {
            Err(ReadFailure::Unavailable)
        }
    }
    impl StlRootRead for FlipReads {
        fn logical_resolved_path(&self) -> Option<&str> {
            Some("/checkout")
        }
        fn scan_stls(
            &mut self,
            b: &mut PreparationBudget<'_>,
        ) -> ReadResult<Box<dyn StlInventory>> {
            b.entry(1, 8)?;
            Ok(Box::new(Inv(vec![InventoryPath {
                physical_relative_path: "part.stl".into(),
                traversal_ordinal: 0,
            }])))
        }
    }
    impl StlInventory for Inv {
        fn entries(&self) -> &[InventoryPath] {
            &self.0
        }
        fn hash_tracked_winner(
            &mut self,
            _: usize,
            _: &mut PreparationBudget<'_>,
        ) -> ReadResult<ArtifactRead> {
            unreachable!()
        }
    }

    let f = Fixture::open();
    f.catalog("version: 1\nbases:\n  b: { source_name: Shared }\nstack_presets:\n  p: { base: b, base_tag: v9, default_selections: { mode: stock } }\n");
    f.add_source(1, "Original", None);
    f.add_source(2, "Shared", Some("/checkout"));
    let dup_build = f.build("Dup", Some(1));
    f.exec(BuildCommand::AttachAddon {
        build: dup_build,
        source: PositiveId::new(2).unwrap(),
    });
    assert!(matches!(
        f.apply(dup_build, "p").unwrap_err(),
        StackPresetError::DuplicateAttachment { .. }
    ));
    assert_eq!(f.src(2), ("main".into(), None, None));

    let clean_build = f.build("Clean", Some(1));
    let stale = f
        .owner
        .build_graph_with_observations(
            POLICY,
            Arc::new(FlipReads(Arc::default(), true)),
            PreparationLimits::default(),
        )
        .unwrap();
    assert!(matches!(
        stale
            .apply_stack_preset(
                cred(&f.session),
                ApplyStackPresetRequest::new(clean_build, "p"),
                &f.cancel,
                WAIT
            )
            .unwrap_err(),
        StackPresetError::StaleObservation
    ));
    assert_eq!(f.src(2).1, None);

    let retry = f
        .owner
        .build_graph_with_observations(
            POLICY,
            Arc::new(FlipReads(Arc::default(), false)),
            PreparationLimits::default(),
        )
        .unwrap();
    assert_eq!(
        retry
            .apply_stack_preset(
                cred(&f.session),
                ApplyStackPresetRequest::new(clean_build, "p"),
                &f.cancel,
                WAIT
            )
            .unwrap()
            .tag
            .as_deref(),
        Some("v9")
    );
}

#[test]
fn expected_base_mismatch_refuses_without_writing() {
    let f = Fixture::open();
    f.catalog("version: 1\nbases:\n  p: { source_name: PresetBase }\nstack_presets:\n  p: { base: p, base_tag: v2 }\n");
    f.add_source(1, "PresetBase", Some("PresetBase"));
    f.add_source(2, "OtherBase", Some("OtherBase"));
    let build = f.build("Guarded", Some(2));
    let mut req = ApplyStackPresetRequest::new(build, "p");
    req.expected_base = Some(None);
    assert!(matches!(
        f.apply_req(req),
        Err(StackPresetError::BaseChanged)
    ));
    assert_eq!(f.layer_srcs(build), vec![Some(2)]);
    assert_eq!(f.src(1), ("main".into(), None, None));
}
