//! GRE-481: the empty shipped catalog leaves a Build alone, and the reference
//! `docs/kit-catalog.yaml` preset `ldo_2.4_sb_tap` attaches its layers and
//! selections without touching the user's Part overrides or kit manifest
//! include/exclude lists, through re-apply and recompute.

use crate::{
    Limits, WriterOwner,
    auth::{self, Secret},
    build_graph::{ApplyStackPresetOutcome, ApplyStackPresetRequest, BuildGraphClient},
    kit_catalog::{CatalogDocumentFormat, KitCatalog, SelectionValue},
    read_model::Credential,
    working_drafts::{
        PositiveId, RecomputeOutcome, RecomputeRequest,
        observation::{
            ArtifactRead, CheckoutManifestUse, DocumentRead, DraftReads, InventoryPath,
            OwnedCatalogReadRequest, OwnedCheckoutReadRequest, OwnedStlReadRequest,
            PreparationBudget, PreparationLimits, ReadResult, StlInventory, StlRootRead,
        },
    },
};
use rusqlite::Connection;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

const WAIT: Duration = Duration::from_secs(60);
const REFERENCE_CATALOG: &str = include_str!("../../../../../../docs/kit-catalog.yaml");
/// The Node fixture's accepted role override and the snapshot digest it implies
/// (`accepted-overrides-survive-recompute` in `working-draft-recompute-node.jsonl`).
const ROLE_OVERRIDE: &str = "DROP TRIGGER trg_plan_revision_parts_immutable_update; DROP TRIGGER trg_plan_revisions_immutable_update; UPDATE plan_revision_parts SET role_override='accent',filament_color_id='color-7',filament_custom_hex='#ff8800',spoolman_spool_id='42',notes='curated by hand' WHERE id=1; UPDATE plan_revisions SET snapshot_digest='962e1c1f53ada097c6cbfdd39dbffaa417812c1c0db5127244bec3f299df6cf5' WHERE id=1; UPDATE parts SET role='accent',filament_color_id='color-7',filament_custom_hex='#ff8800',spoolman_spool_id='42',notes='curated by hand' WHERE id=1; UPDATE build_profiles SET accepted_plan_revision_id=1 WHERE id=1";

fn session() -> Credential {
    Credential::Session(Secret::new("required-unit-fixture-secret".into()))
}
fn policy() -> auth::AuthPolicy {
    auth::AuthPolicy {
        registration: auth::RegistrationPolicy::Open,
        session_tenant: auth::SessionTenantPolicy::AccountTenant,
        first_user: auth::FirstUserTenant::NewUser,
    }
}
fn build() -> PositiveId {
    PositiveId::new(1).unwrap()
}

/// Serves fixed STL names per Source id: the base keeps the fixture's Parts and
/// each preset addon brings one Part of its own.
struct Reads;
struct Root(Vec<String>);
struct Inventory(Vec<InventoryPath>);
fn files(source: i64) -> Vec<String> {
    let names: &[&str] = match source {
        1 => &["bracket.stl", "excluded.stl", "gear.stl"],
        2 => &["sb_body.stl"],
        3 => &["tap_front.stl"],
        _ => &[],
    };
    names.iter().map(|n| (*n).to_owned()).collect()
}
impl DraftReads for Reads {
    fn resolve_stl_root(
        &self,
        request: &OwnedStlReadRequest,
        budget: &mut PreparationBudget<'_>,
    ) -> ReadResult<Box<dyn StlRootRead>> {
        budget.check()?;
        Ok(Box::new(Root(files(request.source_id()))))
    }
    fn read_checkout_manifest(
        &self,
        _: &OwnedCheckoutReadRequest,
        _: CheckoutManifestUse,
        budget: &mut PreparationBudget<'_>,
    ) -> ReadResult<DocumentRead> {
        budget.check()?;
        Ok(DocumentRead::Missing)
    }
    fn read_catalog_document(
        &self,
        _: &OwnedCatalogReadRequest,
        budget: &mut PreparationBudget<'_>,
    ) -> ReadResult<DocumentRead> {
        budget.check()?;
        Ok(DocumentRead::Missing)
    }
}
impl StlRootRead for Root {
    fn logical_resolved_path(&self) -> Option<&str> {
        Some("/logical/root")
    }
    fn scan_stls(
        &mut self,
        budget: &mut PreparationBudget<'_>,
    ) -> ReadResult<Box<dyn StlInventory>> {
        budget.check()?;
        let mut entries = Vec::new();
        for (traversal_ordinal, path) in self.0.iter().enumerate() {
            budget.entry(0, path.len())?;
            entries.push(InventoryPath {
                physical_relative_path: path.clone(),
                traversal_ordinal,
            });
        }
        Ok(Box::new(Inventory(entries)))
    }
}
impl StlInventory for Inventory {
    fn entries(&self) -> &[InventoryPath] {
        &self.0
    }
    fn hash_tracked_winner(
        &mut self,
        index: usize,
        budget: &mut PreparationBudget<'_>,
    ) -> ReadResult<ArtifactRead> {
        let bytes = self.0[index].physical_relative_path.as_bytes();
        budget.artifact(bytes.len() as u64, bytes.len())?;
        Ok(ArtifactRead {
            byte_count: bytes.len() as u64,
            byte_sha256: hex::encode(Sha256::digest(bytes)),
        })
    }
}

struct Fixture {
    path: PathBuf,
    owner: Option<WriterOwner>,
    cancel: AtomicBool,
}
impl Fixture {
    /// The Node recompute fixture: Build 1 has an accepted Plan whose Parts
    /// carry quantity overrides (`bracket.stl` 3, `gear.stl` 2) and an
    /// exclusion (`excluded.stl`), plus the accepted `accent` role override.
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "pp-kit-preset-overrides-{}",
            hex::encode(rand::random::<[u8; 16]>())
        ));
        pp_os::create_private_dir_all(&path.join("repos/1/revisions/fixture")).unwrap();
        std::fs::write(
            path.join("print-partner.db"),
            include_bytes!("../../../tests/fixtures/required-units/unchanged.db"),
        )
        .unwrap();
        for file in files(1) {
            std::fs::write(path.join("repos/1/revisions/fixture").join(&file), &file).unwrap();
        }
        let fixture = Self {
            path,
            owner: None,
            cancel: AtomicBool::new(false),
        };
        fixture.sql().execute_batch(ROLE_OVERRIDE).unwrap();
        fixture
    }
    fn sql(&self) -> Connection {
        Connection::open(self.path.join("print-partner.db")).unwrap()
    }
    fn open(&mut self) -> &WriterOwner {
        self.owner
            .insert(WriterOwner::open(&self.path, Limits::default()).unwrap().0)
    }
    fn owner(&self) -> &WriterOwner {
        self.owner.as_ref().unwrap()
    }
    fn builds(&self) -> BuildGraphClient {
        self.owner()
            .build_graph_with_observations(policy(), Arc::new(Reads), PreparationLimits::default())
            .unwrap()
    }
    fn inferred_preset(&self) -> Option<String> {
        self.owner()
            .accepted_reads_with_policy(policy())
            .unwrap()
            .plan_history(session(), build(), None, &self.cancel, WAIT)
            .unwrap()
            .0
            .unwrap()
            .inferred_stack_preset
    }
    fn apply(&self) -> ApplyStackPresetOutcome {
        self.builds()
            .apply_stack_preset(
                session(),
                ApplyStackPresetRequest::new(build(), "ldo_2.4_sb_tap"),
                &self.cancel,
                WAIT,
            )
            .unwrap()
    }
    /// Recomputes Build 1 with the kit manifest applied and returns the new draft id.
    fn recompute(&self, key: &str) -> i64 {
        let outcome = self
            .owner()
            .working_drafts_with_observations(
                policy(),
                Arc::new(Reads),
                PreparationLimits::default(),
            )
            .unwrap()
            .recompute(
                session(),
                build(),
                RecomputeRequest::new(key, true).unwrap(),
                Arc::new(AtomicBool::new(false)),
                WAIT,
            )
            .unwrap();
        let RecomputeOutcome::Created { .. } = &outcome else {
            panic!("recompute did not create a draft: {outcome:?}");
        };
        let body: Value = serde_json::from_slice(&outcome.into_json_body().into_bytes()).unwrap();
        body["draft"]["id"].as_i64().unwrap()
    }
    /// `(part_key, role_override, quantity_override, included)` for a draft's Parts.
    fn draft_parts(&self, draft: i64) -> Vec<(String, Option<String>, Option<i64>, bool)> {
        let sql = self.sql();
        let mut stmt = sql.prepare("SELECT part_key,role_override,quantity_override,included FROM plan_draft_parts WHERE draft_id=?1 ORDER BY part_key").unwrap();
        stmt.query_map([draft], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
    }
    fn kit_manifest(&self) -> Value {
        let raw: String = self
            .sql()
            .query_row(
                "SELECT value FROM app_settings WHERE tenant_id='default' AND key='kit_manifest_1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&raw).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(owner) = self.owner.take() {
            let _ = owner.shutdown();
        }
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn row(
    key: &str,
    role: Option<&str>,
    qty: Option<i64>,
    included: bool,
) -> (String, Option<String>, Option<i64>, bool) {
    (key.into(), role.map(str::to_owned), qty, included)
}

fn user_overrides() -> Vec<(String, Option<String>, Option<i64>, bool)> {
    vec![
        row("bracket.stl", Some("accent"), Some(3), true),
        row("excluded.stl", None, Some(1), false),
        row("gear.stl", None, Some(2), true),
    ]
}

#[test]
fn reference_preset_keeps_part_and_manifest_overrides_through_reapply_and_recompute() {
    let mut f = Fixture::new();
    f.open();

    // (a) Against the empty shipped default, the Build works unchanged.
    let shipped = KitCatalog::shipped_default();
    assert!(shipped.bases.is_empty() && shipped.stack_presets.is_empty());
    let catalogs = f.owner().kit_catalog(policy()).unwrap();
    assert!(
        catalogs
            .read(session(), &f.cancel, WAIT)
            .unwrap()
            .is_default
    );
    assert_eq!(f.inferred_preset(), None);
    let plain = f.recompute("no-preset");
    let mut expected = user_overrides();
    assert_eq!(f.draft_parts(plain), expected);

    // (b) Import the reference catalog and apply `ldo_2.4_sb_tap`.
    let owner = f.owner.take().unwrap();
    owner.shutdown().unwrap();
    f.sql().execute_batch("UPDATE projects SET name='LDOVoron2' WHERE id=1; INSERT INTO projects(id,tenant_id,name,url,source_kind,source_type,branch,local_path) VALUES (2,'default','Voron-Stealthburner','https://example.test/sb.git','github','github','main','/nonexistent/sb'),(3,'default','Voron-Tap','https://example.test/tap.git','github','github','main','/nonexistent/tap');").unwrap();
    f.open();
    let catalogs = f.owner().kit_catalog(policy()).unwrap();
    catalogs
        .import_document(
            session(),
            REFERENCE_CATALOG,
            CatalogDocumentFormat::Yaml,
            Some(0),
            &f.cancel,
            WAIT,
        )
        .unwrap();
    let applied = f.apply();
    let layer_names: Vec<_> = applied
        .layers
        .iter()
        .map(|l| (l.layer_type.as_str(), l.project_name.as_deref()))
        .collect();
    assert_eq!(
        layer_names,
        [
            ("base", Some("LDOVoron2")),
            ("addon", Some("Voron-Stealthburner")),
            ("addon", Some("Voron-Tap")),
        ]
    );
    assert!(applied.missing_sources.is_empty());
    assert_eq!(
        applied.selections.get("toolhead"),
        Some(&SelectionValue::Single("stealthburner".into()))
    );
    assert_eq!(
        applied.selections.get("probe"),
        Some(&SelectionValue::Single("voron_tap".into()))
    );
    assert_eq!(f.inferred_preset().as_deref(), Some("ldo_2.4_sb_tap"));

    // (c) Custom include/exclude overrides survive re-apply and recompute.
    let mut kit = f.kit_manifest();
    assert_eq!(
        kit["selections"],
        json!({"probe": "voron_tap", "toolhead": "stealthburner"})
    );
    kit["include"] = json!(["custom_include.stl"]);
    kit["exclude"] = json!(["custom_exclude.stl"]);
    f.sql()
        .execute(
            "UPDATE app_settings SET value=?1 WHERE tenant_id='default' AND key='kit_manifest_1'",
            [kit.to_string()],
        )
        .unwrap();
    let again = f.apply();
    assert_eq!(again.layers.len(), 3);
    // No suggested excludes were sent, so the stored lists are untouched.
    assert_eq!(again.exclude, None);
    assert_eq!(f.kit_manifest(), kit);

    let draft = f.recompute("after-preset");
    assert_eq!(f.kit_manifest(), kit);
    expected.push(row("sb_body.stl", None, None, true));
    expected.push(row("tap_front.stl", None, None, true));
    expected.sort();
    assert_eq!(f.draft_parts(draft), expected);
}
