//! T-61 (required units) property tests (GRE-1178). `Cargo.toml` builds them
//! only with `desktop_rebuild`.
//! `required_unit_histories.rs` replays 24 seeded Node histories. These tests
//! generate histories from seeds instead: quantity, inclusion and reorder
//! edits, Source revisions that keep, change, rename, duplicate, remove and
//! add Parts, refused requests, and Accept cycles that mint Required units.
//! Every step goes through the public working-draft, reconciliation and
//! publication clients. Up to two tenants share one database and get the same
//! steps in lockstep. After every step the tests check that:
//! - a Part matched to its predecessor keeps that predecessor's tokens in
//!   unit order, and no selection reuses a token twice or takes one from
//!   another predecessor;
//! - Accept keeps each reused token at its unit index and mints fresh,
//!   distinct `ppu_[0-9a-f]{32}` tokens for the rest, and no unit is deleted;
//! - refused requests write nothing, and a replayed key returns the committed
//!   result without new rows;
//! - history rows never change;
//! - two tenants with identical Parts select the same shape of units, never
//!   share a token, and cannot read, edit or reconcile each other's drafts.
//!
//! A failure prints its seed and history. `PP_PROPERTY_CASES` raises the
//! number of histories per test.
use pp_storage::{
    Limits, WriterOwner,
    auth::{self, Secret},
    manifest_text::{DraftPart, PartManifestMetadata, compare_json_bytes, digest_json_bytes},
    plan_publication::{Outcome as AcceptOutcome, PublicationCommand},
    read_model::Credential,
    required_units::ReconciliationCommand,
    working_drafts::{self, PositiveId},
};
use rand::{Rng, SeedableRng, rngs::StdRng, seq::SliceRandom};
use rusqlite::{Connection, OptionalExtension, params, types::ValueRef};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::PathBuf,
    sync::{Arc, LazyLock, atomic::AtomicBool},
    time::Duration,
};

const FIXTURE: &[u8] = include_bytes!("fixtures/required-units/unchanged.db");
/// The fixture tenant's session and its draft 2 digest, which checks [`planning`].
const FIXTURE_SECRET: &str = "required-unit-fixture-secret";
const FIXTURE_DIGEST: &str = "ae11e670337e3e5eab736b29b4e294edbea8b564661cf15972625783f8930ee3";
const WAIT: Duration = Duration::from_secs(5);
const NOW: &str = "2026-12-01T12:00:00.000Z";
const LAYERS: [&str; 2] = ["base:Kit Source", "addon:Kit Extras"];
/// `baseRevisionPartId` and `model::PART_FIELDS`: what the planning digest
/// keeps of a draft Part.
const DIGEST_FIELDS: &str = "baseRevisionPartId,partKey,relativePath,filename,sourceLayer,status,\
    roleInferred,roleOverride,filamentColorId,filamentCustomHex,spoolmanSpoolId,quantityInferred,\
    quantityOverride,quantityEffective,included,notes,githubBlobUrl,geometrySame,requirement,\
    optionGroupId,manifestSource,artifactDigest";
/// Tables whose rows are history: once written they never change. The last
/// three, with the draft tables, are what a refused request must not touch.
const HISTORY: [&str; 9] = [
    "plan_revisions",
    "plan_revision_parts",
    "plan_revision_inputs",
    "plan_revision_required_unit_sets",
    "plan_revision_required_units",
    "required_units",
    "plan_draft_required_unit_reconciliations",
    "plan_draft_required_unit_decisions",
    "plan_draft_required_unit_assignments",
];

fn id(value: i64) -> PositiveId {
    PositiveId::new(value as u64).unwrap()
}

fn int(value: &Value) -> i64 {
    value.as_i64().unwrap()
}

fn text(value: &Value) -> String {
    value.as_str().unwrap().into()
}

fn policy() -> auth::AuthPolicy {
    auth::AuthPolicy {
        registration: auth::RegistrationPolicy::Open,
        session_tenant: auth::SessionTenantPolicy::AccountTenant,
        first_user: auth::FirstUserTenant::NewUser,
    }
}

fn session(secret: &str) -> Credential {
    Credential::Session(Secret::new(secret.into()))
}

fn is_token(value: &str) -> bool {
    value.len() == 36
        && value.starts_with("ppu_")
        && value[4..]
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Rows of `query` as objects keyed by camel-cased column name.
fn rows(sql: &Connection, query: &str, args: &[&dyn rusqlite::ToSql]) -> Vec<Map<String, Value>> {
    let mut statement = sql.prepare(query).unwrap();
    let names: Vec<String> = statement
        .column_names()
        .map(|c| {
            let mut words = c.split('_');
            let first = words.next().unwrap().to_owned();
            words.fold(first, |out, w| out + &w[..1].to_uppercase() + &w[1..])
        })
        .collect();
    statement
        .query_map(args, |row| {
            let mut out = Map::new();
            for (i, name) in names.iter().enumerate() {
                let value = match row.get_ref(i)? {
                    ValueRef::Null => Value::Null,
                    ValueRef::Integer(n) => json!(n),
                    ValueRef::Text(t) => json!(std::str::from_utf8(t).unwrap()),
                    other => panic!("unexpected {other:?}"),
                };
                out.insert(name.clone(), value);
            }
            Ok(out)
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

/// The draft's planning digest, computed as `model::planning` computes it:
/// the snapshot digest a freshly prepared `plan-draft-v1` draft stores.
fn planning(sql: &Connection, draft: i64) -> String {
    let query = "SELECT base_revision_id,base_plan_version FROM plan_drafts WHERE id=?";
    let header = &rows(sql, query, &[&draft])[0];
    let query = "SELECT source_id,source_layer,layer_order,tracking_kind,source_revision_id,manifest_digest,effective_naming_digest FROM plan_draft_inputs WHERE draft_id=? ORDER BY layer_order,source_id";
    let inputs: Vec<_> = rows(sql, query, &[&draft]);
    let fields: Vec<&str> = DIGEST_FIELDS.split(',').map(str::trim).collect();
    let query = "SELECT * FROM plan_draft_parts WHERE draft_id=?";
    let mut parts: Vec<Vec<u8>> = rows(sql, query, &[&draft])
        .into_iter()
        .map(|mut part| {
            for field in ["requirement", "optionGroupId", "manifestSource"] {
                assert!(part.remove(field).unwrap().is_null());
            }
            for field in ["included", "geometrySame"] {
                if let Some(n) = part[field].as_i64() {
                    part.insert(field.into(), json!(n == 1));
                }
            }
            DraftPart::new(Value::Object(part), PartManifestMetadata::default())
                .json_fields(&fields, false)
        })
        .collect();
    parts.sort_by(|a, b| compare_json_bytes(a, b).unwrap());
    let mut bytes = format!(
        "{{\"format\":\"plan-draft-v1\",\"base_revision_id\":{},\"base_plan_version\":{},\"inputs\":{},\"parts\":[",
        header["baseRevisionId"],
        header["basePlanVersion"],
        serde_json::to_string(&inputs).unwrap()
    )
    .into_bytes();
    bytes.extend_from_slice(&parts.join(&b","[..]));
    bytes.extend_from_slice(b"]}");
    digest_json_bytes(&bytes)
}

/// One Part as the generated Source describes it. Every tenant gets the same.
#[derive(Clone, Debug)]
struct Spec {
    layer: usize,
    key: String,
    artifact: u32,
    inferred: i64,
    overridden: Option<i64>,
    included: bool,
}

#[derive(Clone, Debug)]
enum Change {
    Keep,
    Quantity(i64),
    Artifact,
    Rename,
    Remove,
}

#[derive(Clone, Debug)]
enum Step {
    Quantity(usize, Option<i64>),
    Included(usize, bool),
    /// Prepares the draft again with Parts in this order; `true` swaps layers.
    Reorder(Vec<usize>, bool),
    /// A new Source revision: one change per Part, then added Parts that are
    /// new (`None`) or copy an existing Part's artifact under a new name.
    Source(Vec<Change>, Vec<(usize, i64, Option<usize>)>),
    Accept,
    Stale,
    InvalidDecision(bool),
    ForeignCredential,
    Replay,
}

struct Db {
    path: PathBuf,
    sql: Connection,
}

impl Db {
    fn with(database: &[u8]) -> Self {
        let name = format!(
            "pp-required-unit-properties-{}",
            hex::encode(rand::random::<[u8; 16]>())
        );
        let path = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        std::fs::write(path.join("print-partner.db"), database).unwrap();
        let sql = Connection::open(path.join("print-partner.db")).unwrap();
        Self { path, sql }
    }

    /// The fixture after the writer's schema upgrade, which runs once per
    /// test binary rather than once per history.
    fn new() -> Self {
        static UPGRADED: LazyLock<Vec<u8>> = LazyLock::new(|| {
            let db = Db::with(FIXTURE);
            let owner = WriterOwner::open(&db.path, Limits::default()).unwrap().0;
            owner.shutdown().unwrap();
            let copy = db.path.join("upgraded.db");
            db.sql
                .execute("VACUUM INTO ?", [copy.to_str().unwrap()])
                .unwrap();
            std::fs::read(copy).unwrap()
        });
        Db::with(&UPGRADED)
    }

    /// The tenant's rows of `table`, each as one string.
    fn table(&self, table: &str, tenant: &str) -> BTreeSet<String> {
        let column = if table == "domain_events" {
            "tenant"
        } else {
            "tenant_id"
        };
        let query = format!("SELECT * FROM {table} WHERE {column}=?");
        let mut statement = self.sql.prepare(&query).unwrap();
        let columns = statement.column_count();
        statement
            .query_map([tenant], |row| {
                (0..columns)
                    .map(|i| Ok(format!("{:?}", row.get_ref(i)?)))
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map(|v| v.join("|"))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn history(&self, tenant: &str) -> Vec<BTreeSet<String>> {
        HISTORY.iter().map(|t| self.table(t, tenant)).collect()
    }

    /// The rows a refused request must leave alone.
    fn selection(&self, tenant: &str) -> Vec<BTreeSet<String>> {
        let drafts = ["plan_drafts", "plan_draft_parts", "domain_events"];
        drafts
            .iter()
            .chain(&HISTORY[6..])
            .map(|t| self.table(t, tenant))
            .collect()
    }

    fn tokens(&self) -> BTreeSet<String> {
        let query = "SELECT token FROM required_units";
        rows(&self.sql, query, &[])
            .iter()
            .map(|r| text(&r["token"]))
            .collect()
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// One tenant's Build and its current draft.
struct Tenant {
    name: String,
    secret: String,
    profile: i64,
    draft: i64,
    /// The draft Part ID of each [`Spec`], in spec order.
    parts: Vec<i64>,
    digest: String,
    lifecycle: i64,
    keys: usize,
    /// The last committed reconciliation: key, request and outcome.
    last: Option<(String, Value, Value)>,
}

impl Tenant {
    /// A new account, so a new tenant, with one Build on two Sources.
    fn create(db: &Db, name: &str) -> Self {
        let secret = format!("{name}-session-secret");
        db.sql
            .execute_batch(&format!(
                "BEGIN IMMEDIATE;
                 INSERT INTO users (id,email,display_name,is_admin,created_at) VALUES ('{name}','{name}@example.test','{name}',0,'{NOW}');
                 INSERT INTO sessions (id,user_id,expires_at) VALUES ('{}','{name}','2099-01-01T00:00:00.000Z');
                 INSERT INTO build_profiles (tenant_id,name,last_used_at) VALUES ('{name}','Kit Build','{NOW}');",
                hex::encode(Sha256::digest(&secret))
            ))
            .unwrap();
        let profile = db.sql.last_insert_rowid();
        for (order, layer) in LAYERS.iter().enumerate() {
            let (kind, source) = layer.split_once(':').unwrap();
            db.sql
                .execute_batch(&format!(
                    "INSERT INTO projects (tenant_id,name,url) VALUES ('{name}','{source}','https://example.test/kit');
                     INSERT INTO profile_layers (tenant_id,profile_id,layer_order,layer_type,project_id) VALUES ('{name}',{profile},{order},'{kind}',last_insert_rowid());"
                ))
                .unwrap();
        }
        db.sql.execute_batch("COMMIT").unwrap();
        let tenant = Self {
            name: name.into(),
            secret,
            profile,
            draft: 0,
            parts: Vec::new(),
            digest: String::new(),
            lifecycle: 0,
            keys: 0,
            last: None,
        };
        tenant.publish_sources(db, 0);
        tenant
    }

    /// Pins a new revision of every Source, as a Source sync would.
    fn publish_sources(&self, db: &Db, generation: usize) {
        db.sql
            .execute_batch(&format!(
                "INSERT INTO source_revisions (tenant_id,project_id,upstream_revision_key,manifest_digest,snapshot_locator,synced_at)
                 SELECT tenant_id,id,'r{generation}',printf('%064x',{generation}*1000+id),id||'/r{generation}','{NOW}' FROM projects WHERE tenant_id='{0}';
                 UPDATE projects SET current_source_revision_id=(SELECT MAX(id) FROM source_revisions r WHERE r.project_id=projects.id) WHERE tenant_id='{0}';",
                self.name
            ))
            .unwrap();
    }

    /// Prepares a new open draft of `specs` on the accepted revision and
    /// abandons the previous one, as a recompute would.
    fn prepare(&mut self, db: &Db, specs: &[Spec]) {
        let sql = &db.sql;
        sql.execute_batch("BEGIN IMMEDIATE").unwrap();
        sql.execute(
            "UPDATE plan_drafts SET state='abandoned',lifecycle_version=lifecycle_version+1 WHERE profile_id=? AND state='open'",
            [self.profile],
        )
        .unwrap();
        self.keys += 1;
        sql.execute(
            "INSERT INTO plan_drafts (tenant_id,profile_id,base_revision_id,base_plan_version,state,digest_format,snapshot_digest,created_by,idempotency_key,created_at)
             SELECT tenant_id,id,accepted_plan_revision_id,accepted_plan_version,'open','plan-draft-v1','',tenant_id,?,? FROM build_profiles WHERE id=?",
            params![format!("prepare-{}", self.keys), NOW, self.profile],
        )
        .unwrap();
        self.draft = sql.last_insert_rowid();
        sql.execute(
            "INSERT INTO plan_draft_inputs (tenant_id,draft_id,source_id,source_layer,layer_order,tracking_kind,source_revision_id,manifest_digest,effective_naming_digest)
             SELECT p.tenant_id,?,p.id,l.layer_type||':'||p.name,l.layer_order,'revision',r.id,r.manifest_digest,? FROM projects p JOIN profile_layers l ON l.project_id=p.id JOIN source_revisions r ON r.id=p.current_source_revision_id WHERE l.profile_id=?",
            params![self.draft, "c".repeat(64), self.profile],
        )
        .unwrap();
        self.parts.clear();
        for spec in specs {
            let layer = LAYERS[spec.layer];
            let predecessor: Option<i64> = sql
                .query_row(
                    "SELECT p.id FROM plan_revision_parts p JOIN plan_drafts d ON d.base_revision_id=p.revision_id WHERE d.id=? AND p.source_layer=? AND p.part_key=?",
                    params![self.draft, layer, spec.key],
                    |r| r.get(0),
                )
                .optional()
                .unwrap();
            let status = if predecessor.is_some() {
                "base"
            } else {
                "added"
            };
            sql.execute(
                "INSERT INTO plan_draft_parts (tenant_id,draft_id,base_revision_part_id,part_key,relative_path,filename,source_layer,status,quantity_inferred,quantity_override,quantity_effective,included,artifact_digest) VALUES (?1,?2,?3,?4,?4,?4,?5,?6,?7,?8,?9,?10,?11)",
                params![
                    self.name,
                    self.draft,
                    predecessor,
                    spec.key,
                    layer,
                    status,
                    spec.inferred,
                    spec.overridden,
                    spec.overridden.unwrap_or(spec.inferred),
                    spec.included,
                    format!("{:064x}", spec.artifact)
                ],
            )
            .unwrap();
            self.parts.push(sql.last_insert_rowid());
        }
        self.digest = planning(sql, self.draft);
        let update = "UPDATE plan_drafts SET snapshot_digest=? WHERE id=?";
        sql.execute(update, params![self.digest, self.draft])
            .unwrap();
        sql.execute_batch("COMMIT").unwrap();
        (self.lifecycle, self.last) = (0, None);
    }

    fn reconcile(
        &self,
        owner: &WriterOwner,
        secret: &str,
        key: &str,
        request: &Value,
    ) -> anyhow::Result<Value> {
        let request = serde_json::from_value(request.clone())?;
        let command = ReconciliationCommand::new(
            id(self.profile),
            id(self.draft),
            request,
            key,
            session(secret),
        )?;
        let client = owner.required_units_with_policy(policy())?;
        let outcome = client.reconcile(command, Arc::new(AtomicBool::new(false)), WAIT)?;
        Ok(serde_json::to_value(outcome)?)
    }

    fn edit(&self, owner: &WriterOwner, secret: &str, decision: Value) -> Value {
        let request = json!({"expected_snapshot_digest": self.digest, "decisions": [decision]});
        let client = owner.working_drafts_with_policy(policy()).unwrap();
        let request = serde_json::from_value(request).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let outcome = client.edit(
            session(secret),
            id(self.profile),
            id(self.draft),
            request,
            cancel,
            WAIT,
        );
        serde_json::to_value(outcome.unwrap()).unwrap()
    }

    fn read(&self, owner: &WriterOwner, secret: &str) -> working_drafts::Outcome {
        let client = owner.working_drafts_with_policy(policy()).unwrap();
        let request = working_drafts::Request::Workspace {
            draft_id: id(self.draft),
        };
        let cancel = Arc::new(AtomicBool::new(false));
        client
            .execute(session(secret), id(self.profile), request, cancel, WAIT)
            .unwrap()
    }

    fn adopt(&mut self, outcome: &Value) {
        let draft = &outcome["workspace"]["draft"];
        (self.digest, self.lifecycle) = (
            text(&draft["snapshot_digest"]),
            int(&draft["lifecycle_version"]),
        );
    }

    /// Selects the draft's Required units, answering each conflict with the
    /// decision `choice` picks for that Part.
    fn resolve(&mut self, owner: &WriterOwner, choice: &[bool]) {
        let mut decisions: BTreeMap<i64, Value> = BTreeMap::new();
        for _ in 0..8 {
            self.keys += 1;
            let key = format!("select-{}", self.keys);
            let sent: Vec<_> = decisions.values().collect();
            let request = json!({"expected_snapshot_digest": self.digest, "decisions": sent});
            let outcome = self.reconcile(owner, &self.secret, &key, &request).unwrap();
            assert_eq!(outcome["kind"], "ready", "{outcome}");
            self.adopt(&outcome);
            self.last = Some((key, request, outcome.clone()));
            let reconciliation = &outcome["workspace"]["reconciliation"];
            if reconciliation["kind"] == "ready" {
                return;
            }
            let replace = |target: i64| json!({"kind": "replace", "target_draft_part_id": target});
            for conflict in reconciliation["conflicts"].as_array().unwrap() {
                let target = int(&conflict["target_draft_part_id"]);
                let index = self.parts.iter().position(|p| *p == target).unwrap();
                let pick = choice[index % choice.len()];
                let predecessor = &conflict["predecessor_revision_part_id"];
                let decision = match conflict["kind"].as_str().unwrap() {
                    "unsafe_predecessor" if pick => json!({
                        "kind": "accept_prior_completion",
                        "target_draft_part_id": target,
                        "predecessor_revision_part_id": predecessor,
                    }),
                    "ambiguous_exact_match" if pick => {
                        let claimed: Vec<_> = decisions
                            .values()
                            .map(|d| &d["predecessor_revision_part_id"])
                            .collect();
                        let candidates =
                            conflict["candidate_revision_part_ids"].as_array().unwrap();
                        match candidates.iter().find(|c| !claimed.contains(c)) {
                            Some(c) => json!({
                                "kind": "select_exact_predecessor",
                                "target_draft_part_id": target,
                                "predecessor_revision_part_id": c,
                            }),
                            None => replace(target),
                        }
                    }
                    // A selection claimed a predecessor another Part keeps:
                    // that selection becomes a replacement instead.
                    "predecessor_claimed" => {
                        let claimant = decisions
                            .iter()
                            .find(|(_, d)| d["predecessor_revision_part_id"] == *predecessor)
                            .map_or(target, |(t, _)| *t);
                        decisions.insert(claimant, replace(claimant));
                        continue;
                    }
                    _ => replace(target),
                };
                decisions.insert(target, decision);
            }
        }
        panic!("{} conflicts did not resolve", self.name)
    }

    fn accept(&mut self, db: &Db, owner: &WriterOwner) {
        self.keys += 1;
        let query = "SELECT base_revision_id,base_plan_version FROM plan_drafts WHERE id=?";
        let base = &rows(&db.sql, query, &[&self.draft])[0];
        let request = json!({
            "expected_snapshot_digest": self.digest,
            "expected_lifecycle_version": self.lifecycle,
            "expected_base": {"revision_id": base["baseRevisionId"], "plan_version": base["basePlanVersion"]},
        });
        let request = serde_json::from_value(request).unwrap();
        let key = format!("accept-{}", self.keys);
        let command = PublicationCommand::new(
            id(self.profile),
            id(self.draft),
            request,
            key,
            session(&self.secret),
        );
        let client = owner.publication_with_policy(policy()).unwrap();
        let outcome = client
            .apply(command.unwrap(), &AtomicBool::new(false), WAIT)
            .unwrap();
        assert!(
            matches!(outcome, AcceptOutcome::Applied { .. }),
            "{} Accept: {outcome:?}",
            self.name
        );
    }
}

/// Each draft Part's selected units by `(layer, key)`: how it was matched and,
/// per unit index, the reused token or `None` for a unit Accept will mint.
type Selection = BTreeMap<(String, String), (Mode, Vec<Option<String>>)>;

#[derive(Clone, Debug, PartialEq)]
enum Mode {
    /// Matched to this predecessor without a decision.
    Matched(String),
    /// Matched to this predecessor by `select_exact_predecessor`.
    Selected(String),
    /// Replaced, or accepted as a prior completion.
    Decided(String),
    New,
}

/// Checks the draft's selected reconciliation against its base revision.
fn check_selection(db: &Db, t: &Tenant) -> Selection {
    let sql = &db.sql;
    let query = "SELECT d.base_revision_id,r.id,r.result_kind FROM plan_drafts d JOIN plan_draft_required_unit_reconciliations r ON r.id=d.current_required_unit_reconciliation_id WHERE d.id=?";
    let draft = &rows(sql, query, &[&t.draft])[0];
    assert_eq!(draft["resultKind"], "ready", "{} selection", t.name);
    let (base, rid) = (
        draft["baseRevisionId"].as_i64().unwrap_or(0),
        int(&draft["id"]),
    );
    // Each predecessor's layer, key, artifact and tokens in unit order.
    let mut predecessors: HashMap<i64, (String, String, Value, Vec<String>)> = HashMap::new();
    let query = "SELECT id,source_layer,part_key,artifact_digest FROM plan_revision_parts WHERE revision_id=?";
    for p in rows(sql, query, &[&base]) {
        let entry = (
            text(&p["sourceLayer"]),
            text(&p["partKey"]),
            p["artifactDigest"].clone(),
            Vec::new(),
        );
        predecessors.insert(int(&p["id"]), entry);
    }
    let query = "SELECT m.revision_part_id,m.required_unit_token,u.tenant_id,u.profile_id FROM plan_revision_required_units m JOIN required_units u ON u.token=m.required_unit_token WHERE m.revision_id=? ORDER BY m.revision_part_id,m.unit_index";
    for unit in rows(sql, query, &[&base]) {
        assert_eq!(
            (text(&unit["tenantId"]), int(&unit["profileId"])),
            (t.name.clone(), t.profile)
        );
        let part = predecessors.get_mut(&int(&unit["revisionPartId"])).unwrap();
        part.3.push(text(&unit["requiredUnitToken"]));
    }
    let query = "SELECT target_draft_part_id,kind,predecessor_revision_part_id FROM plan_draft_required_unit_decisions WHERE reconciliation_id=?";
    let decisions: HashMap<i64, (String, Option<i64>)> = rows(sql, query, &[&rid])
        .iter()
        .map(|d| {
            (
                int(&d["targetDraftPartId"]),
                (text(&d["kind"]), d["predecessorRevisionPartId"].as_i64()),
            )
        })
        .collect();
    let mut assignments: HashMap<i64, Vec<Option<String>>> = HashMap::new();
    let query = "SELECT target_draft_part_id,unit_index,kind,required_unit_token FROM plan_draft_required_unit_assignments WHERE reconciliation_id=? ORDER BY target_draft_part_id,unit_index";
    for a in rows(sql, query, &[&rid]) {
        let units = assignments.entry(int(&a["targetDraftPartId"])).or_default();
        let token = a["requiredUnitToken"].as_str().map(str::to_owned);
        assert_eq!(
            (int(&a["unitIndex"]), a["kind"] == "reuse"),
            (units.len() as i64, token.is_some())
        );
        units.push(token);
    }
    let name = |p: i64| predecessors[&p].1.clone();
    let mut used = BTreeSet::new();
    let mut out = Selection::new();
    let query = "SELECT id,base_revision_part_id,source_layer,part_key,artifact_digest,quantity_effective FROM plan_draft_parts WHERE draft_id=?";
    for part in rows(sql, query, &[&t.draft]) {
        let part_id = int(&part["id"]);
        let layer = text(&part["sourceLayer"]);
        let units = assignments.remove(&part_id).unwrap_or_default();
        assert_eq!(units.len() as i64, int(&part["quantityEffective"]));
        let exact: Vec<i64> = predecessors
            .iter()
            .filter(|(_, p)| p.0 == layer && p.2 == part["artifactDigest"])
            .map(|(id, _)| *id)
            .collect();
        let (mode, from) = match (decisions.get(&part_id), part["baseRevisionPartId"].as_i64()) {
            (Some((kind, Some(p))), _) if kind == "select_exact_predecessor" => {
                assert!(exact.contains(p));
                (Mode::Selected(name(*p)), Some(*p))
            }
            (Some((kind, _)), _) => (Mode::Decided(kind.clone()), None),
            (None, Some(p)) => {
                assert!(
                    exact.contains(&p),
                    "{} Part {part_id} needed a decision",
                    t.name
                );
                (Mode::Matched(name(p)), Some(p))
            }
            (None, None) if exact.len() == 1 => (Mode::Matched(name(exact[0])), Some(exact[0])),
            (None, None) => (Mode::New, None),
        };
        let reused: Vec<&String> = units.iter().flatten().collect();
        for token in &reused {
            assert!(
                is_token(token) && used.insert((*token).clone()),
                "{token} reused twice"
            );
        }
        match from {
            // A surviving Part keeps its predecessor's units in unit order
            // and mints only the units it gained.
            Some(p) => {
                let tokens = &predecessors[&p].3;
                let kept = tokens.len().min(units.len());
                assert_eq!(
                    reused.len(),
                    kept,
                    "{} Part {part_id} dropped units",
                    t.name
                );
                assert!(units[..kept].iter().all(Option::is_some));
                let mut order = tokens.iter();
                assert!(
                    reused.iter().all(|r| order.any(|t| t == *r)),
                    "{} Part {part_id} units",
                    t.name
                );
            }
            // Without progress, a replacement or accepted completion reuses
            // nothing, and a new Part has nothing to reuse.
            None => assert!(
                reused.is_empty(),
                "{} Part {part_id} reused {reused:?}",
                t.name
            ),
        }
        out.insert((layer, text(&part["partKey"])), (mode, units));
    }
    assert!(assignments.is_empty(), "assignments for missing Parts");
    out
}

/// Checks the revision Accept just published against the selection it
/// consumed. `before` holds every token that existed before Accept.
fn check_accept(db: &Db, t: &Tenant, selection: &Selection, before: &BTreeSet<String>) {
    let mut published: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    let query = "SELECT p.source_layer,p.part_key,m.required_unit_token FROM build_profiles b JOIN plan_revision_required_units m ON m.revision_id=b.accepted_plan_revision_id JOIN plan_revision_parts p ON p.id=m.revision_part_id WHERE b.id=? ORDER BY p.id,m.unit_index";
    for unit in rows(&db.sql, query, &[&t.profile]) {
        let key = (text(&unit["sourceLayer"]), text(&unit["partKey"]));
        published
            .entry(key)
            .or_default()
            .push(text(&unit["requiredUnitToken"]));
    }
    assert!(
        published.keys().eq(selection.keys()),
        "{} published other Parts",
        t.name
    );
    let mut minted = BTreeSet::new();
    for (key, (_, units)) in selection {
        assert_eq!(published[key].len(), units.len());
        for (token, unit) in published[key].iter().zip(units) {
            match unit {
                Some(reused) => assert_eq!(token, reused, "{} {key:?} lost a unit", t.name),
                None => assert!(
                    is_token(token) && !before.contains(token) && minted.insert(token),
                    "{} minted {token} twice",
                    t.name
                ),
            }
        }
    }
}

/// The selection without its tokens, so two tenants' selections compare.
fn shape(selection: &Selection) -> Vec<(&(String, String), &Mode, Vec<bool>)> {
    let units = |u: &Vec<Option<String>>| u.iter().map(Option::is_some).collect();
    selection
        .iter()
        .map(|(key, (mode, u))| (key, mode, units(u)))
        .collect()
}

/// One generated history: the shared Part specs and each tenant's state.
struct World<'h> {
    db: &'h Db,
    owner: &'h WriterOwner,
    tenants: Vec<Tenant>,
    specs: Vec<Spec>,
    choice: Vec<bool>,
    next: u32,
    steps: usize,
}

impl World<'_> {
    fn new<'h>(
        db: &'h Db,
        owner: &'h WriterOwner,
        names: &[String],
        parts: &[(usize, i64, bool)],
        choice: Vec<bool>,
    ) -> World<'h> {
        let tenants = names.iter().map(|name| Tenant::create(db, name)).collect();
        let mut world = World {
            db,
            owner,
            tenants,
            specs: Vec::new(),
            choice,
            next: 0,
            steps: 0,
        };
        world.specs = parts
            .iter()
            .map(|p| world.spec(p.0, p.1, p.2, None))
            .collect();
        world.prepare();
        // The first Accept mints every unit; the history starts there.
        world.apply(&Step::Accept);
        world
    }

    fn fresh(&mut self) -> u32 {
        self.next += 1;
        self.next
    }

    fn spec(&mut self, layer: usize, inferred: i64, included: bool, artifact: Option<u32>) -> Spec {
        let key = format!("part-{}.stl", self.fresh());
        let artifact = artifact.unwrap_or_else(|| self.fresh());
        Spec {
            layer: layer % 2,
            key,
            artifact,
            inferred,
            overridden: None,
            included,
        }
    }

    /// Prepares and selects a fresh draft for every tenant.
    fn prepare(&mut self) {
        for t in &mut self.tenants {
            t.prepare(self.db, &self.specs);
            t.resolve(self.owner, &self.choice);
        }
    }

    fn selections(&self) -> Vec<Selection> {
        self.tenants
            .iter()
            .map(|t| check_selection(self.db, t))
            .collect()
    }

    /// Sends a request every tenant must refuse without writing a row.
    fn refused(&self, request: impl Fn(&Tenant)) {
        for t in &self.tenants {
            let before = self.db.selection(&t.name);
            request(t);
            assert_eq!(
                self.db.selection(&t.name),
                before,
                "{} step {} wrote rows",
                t.name,
                self.steps
            );
        }
    }

    fn edit(&mut self, index: usize, mut decision: Value) {
        for t in &mut self.tenants {
            decision["draft_part_ids"] = json!([t.parts[index]]);
            let outcome = t.edit(self.owner, &t.secret, decision.clone());
            assert_eq!(outcome["kind"], "ready", "{outcome}");
            t.adopt(&outcome);
            t.last = None;
            if outcome["workspace"]["reconciliation"]["kind"] != "ready" {
                t.resolve(self.owner, &self.choice);
            }
        }
    }

    fn source(&mut self, changes: &[Change], added: &[(usize, i64, Option<usize>)]) {
        let old = std::mem::take(&mut self.specs);
        for (index, spec) in old.iter().enumerate() {
            let mut spec = spec.clone();
            match &changes[index % changes.len()] {
                Change::Keep => {}
                Change::Quantity(q) => (spec.inferred, spec.overridden) = (*q, None),
                Change::Artifact => spec.artifact = self.fresh(),
                Change::Rename => spec.key = format!("part-{}.stl", self.fresh()),
                Change::Remove => continue,
            }
            self.specs.push(spec);
        }
        for (layer, quantity, copy) in added {
            let spec = self.spec(
                *layer,
                *quantity,
                true,
                copy.map(|c| old[c % old.len()].artifact),
            );
            self.specs.push(spec);
        }
        if self.specs.is_empty() {
            self.specs.push(old[0].clone());
        }
        for t in &self.tenants {
            t.publish_sources(self.db, self.steps);
        }
        self.prepare();
    }

    fn apply(&mut self, step: &Step) {
        self.steps += 1;
        let history: Vec<_> = self
            .tenants
            .iter()
            .map(|t| self.db.history(&t.name))
            .collect();
        let before = self.selections();
        let len = self.specs.len();
        match step {
            Step::Quantity(i, value) => {
                self.specs[i % len].overridden = *value;
                self.edit(
                    i % len,
                    json!({"kind": "set_quantity_override", "value": value}),
                );
            }
            Step::Included(i, value) => {
                self.specs[i % len].included = *value;
                self.edit(i % len, json!({"kind": "set_included", "value": value}));
            }
            Step::Reorder(order, swap) => {
                self.specs = order
                    .iter()
                    .filter(|i| **i < len)
                    .map(|i| self.specs[*i].clone())
                    .collect();
                for t in self.tenants.iter().filter(|_| *swap) {
                    let swap =
                        "UPDATE profile_layers SET layer_order=1-layer_order WHERE profile_id=?";
                    self.db.sql.execute(swap, [t.profile]).unwrap();
                }
                self.prepare();
            }
            Step::Source(changes, added) => self.source(changes, added),
            Step::Accept => {
                let existing = self.db.tokens();
                for t in &mut self.tenants {
                    t.accept(self.db, self.owner);
                }
                for (t, selection) in self.tenants.iter().zip(&before) {
                    check_accept(self.db, t, selection, &existing);
                }
                assert!(
                    existing.is_subset(&self.db.tokens()),
                    "Accept deleted a unit"
                );
                self.prepare();
            }
            Step::Stale => self.refused(|t| {
                let request = json!({"expected_snapshot_digest": "0".repeat(64), "decisions": []});
                let outcome = t
                    .reconcile(self.owner, &t.secret, "stale", &request)
                    .unwrap();
                assert_eq!(outcome["kind"], "draft_changed");
            }),
            Step::InvalidDecision(duplicate) => self.refused(|t| {
                let target = if *duplicate { t.parts[0] } else { 999_999_999 };
                let replace = json!({"kind": "replace", "target_draft_part_id": target});
                let decisions = vec![replace; 1 + usize::from(*duplicate)];
                let request = json!({"expected_snapshot_digest": t.digest, "decisions": decisions});
                assert!(
                    t.reconcile(self.owner, &t.secret, "invalid", &request)
                        .is_err()
                );
            }),
            Step::ForeignCredential => {
                let all = || {
                    self.tenants
                        .iter()
                        .map(|t| self.db.selection(&t.name))
                        .collect::<Vec<_>>()
                };
                let before = all();
                for (index, t) in self.tenants.iter().enumerate() {
                    let other = match self.tenants.len() {
                        2 => self.tenants[1 - index].secret.as_str(),
                        _ => FIXTURE_SECRET,
                    };
                    let request = json!({"expected_snapshot_digest": t.digest, "decisions": []});
                    let key = t.last.as_ref().map_or("foreign", |l| l.0.as_str());
                    let outcome = t.reconcile(self.owner, other, key, &request).unwrap();
                    assert_eq!(outcome, json!({"kind": "profile_not_found"}));
                    let decision = json!({"kind": "set_included", "draft_part_ids": [t.parts[0]], "value": false});
                    assert_eq!(
                        t.edit(self.owner, other, decision),
                        json!({"kind": "profile_not_found"})
                    );
                    let read = t.read(self.owner, other);
                    assert!(matches!(read, working_drafts::Outcome::ProfileNotFound));
                }
                assert_eq!(all(), before, "a foreign credential wrote rows");
            }
            Step::Replay => self.refused(|t| {
                let Some((key, request, outcome)) = &t.last else {
                    return;
                };
                let replayed = t.reconcile(self.owner, &t.secret, key, request).unwrap();
                assert_eq!(&replayed, outcome, "{} replay", t.name);
                let mut changed = request.clone();
                changed["expected_snapshot_digest"] = json!("1".repeat(64));
                let conflict = t.reconcile(self.owner, &t.secret, key, &changed).unwrap();
                assert_eq!(conflict, json!({"kind": "idempotency_conflict"}));
            }),
        }
        for (t, history) in self.tenants.iter().zip(history) {
            let now = self.db.history(&t.name);
            for (table, (old, new)) in HISTORY.iter().zip(history.iter().zip(&now)) {
                assert!(
                    old.is_subset(new),
                    "{} step {} changed {table}",
                    t.name,
                    self.steps
                );
            }
        }
        let after = self.selections();
        // A Part matched to the same predecessor with the same quantity keeps
        // the same units, whatever else changed. Accept moves the base.
        for (old, new) in before
            .iter()
            .zip(&after)
            .filter(|_| !matches!(step, Step::Accept))
        {
            for (key, (mode, units)) in new {
                if let (Mode::Matched(p), Some((Mode::Matched(q), prior))) = (mode, old.get(key))
                    && p == q
                    && units.len() == prior.len()
                {
                    assert_eq!(units, prior, "{key:?} changed units at step {}", self.steps);
                }
            }
        }
        if let [a, b] = &after[..] {
            assert_eq!(
                shape(a),
                shape(b),
                "tenants diverged at step {}",
                self.steps
            );
            let tokens = |s: &Selection| {
                s.values()
                    .flat_map(|u| u.1.iter().flatten().cloned())
                    .collect::<BTreeSet<_>>()
            };
            assert!(tokens(a).is_disjoint(&tokens(b)), "tenants share a unit");
        }
    }
}

/// Generates a history from a seed.
struct Gen(StdRng);

impl Gen {
    fn parts(&mut self) -> Vec<(usize, i64, bool)> {
        let r = &mut self.0;
        let count = r.random_range(1..=5);
        let part = |r: &mut StdRng| {
            (
                r.random_range(0..2),
                r.random_range(1..=4),
                r.random_bool(0.8),
            )
        };
        (0..count).map(|_| part(r)).collect()
    }

    fn choice(&mut self) -> Vec<bool> {
        let count = self.0.random_range(1..4);
        (0..count).map(|_| self.0.random_bool(0.5)).collect()
    }

    fn edit(&mut self) -> Step {
        let r = &mut self.0;
        match r.random_range(0..8) {
            0..3 => {
                let value = r.random_bool(0.75).then(|| r.random_range(1..=5));
                Step::Quantity(r.random_range(0..12), value)
            }
            3..5 => Step::Included(r.random_range(0..12), r.random_bool(0.5)),
            5..7 => {
                let mut order: Vec<usize> = (0..12).collect();
                order.shuffle(r);
                Step::Reorder(order, r.random_bool(0.5))
            }
            _ => Step::Accept,
        }
    }

    fn refusal(&mut self) -> Step {
        match self.0.random_range(0..4) {
            0 => Step::Stale,
            1 => Step::InvalidDecision(self.0.random_bool(0.5)),
            2 => Step::ForeignCredential,
            _ => Step::Replay,
        }
    }

    fn source(&mut self) -> Step {
        let r = &mut self.0;
        let change = |r: &mut StdRng| match r.random_range(0..11) {
            0..3 => Change::Keep,
            3..5 => Change::Quantity(r.random_range(1..=5)),
            5..7 => Change::Artifact,
            7..9 => Change::Rename,
            _ => Change::Remove,
        };
        let changes = (0..r.random_range(1..6)).map(|_| change(r)).collect();
        let add = |r: &mut StdRng| {
            let copy = r.random_bool(0.5).then(|| r.random_range(0..12));
            (r.random_range(0..2), r.random_range(1..=4), copy)
        };
        let added = (0..r.random_range(0..3)).map(|_| add(r)).collect();
        Step::Source(changes, added)
    }

    /// `weights` are the odds of an edit, Source, Accept and refusal step.
    fn steps(&mut self, max: usize, weights: [u32; 4]) -> Vec<Step> {
        let count = self.0.random_range(1..=max);
        (0..count)
            .map(|_| {
                let mut pick = self.0.random_range(0..weights.iter().sum::<u32>());
                let kind = weights
                    .iter()
                    .take_while(|w| pick.checked_sub(**w).map(|p| pick = p).is_some())
                    .count();
                match kind {
                    0 => self.edit(),
                    1 => self.source(),
                    2 => Step::Accept,
                    _ => self.refusal(),
                }
            })
            .collect()
    }
}

/// Runs `cases` generated histories, each on its own `tenants` tenants in one
/// shared database, and returns how many decisions of each kind they sent.
fn check(
    name: &str,
    cases: u64,
    tenants: usize,
    max_steps: usize,
    weights: [u32; 4],
) -> BTreeMap<String, i64> {
    let cases = std::env::var("PP_PROPERTY_CASES")
        .ok()
        .and_then(|c| c.parse().ok())
        .unwrap_or(cases);
    let db = Db::new();
    assert_eq!(planning(&db.sql, 2), FIXTURE_DIGEST, "test planning digest");
    let fixture = (db.selection("default"), db.history("default"));
    let owner = WriterOwner::open(&db.path, Limits::default()).unwrap().0;
    let (mut steps_run, before) = (0, db.tokens().len());
    for case in 0..cases {
        let seed = u64::from_le_bytes(
            Sha256::digest(format!("{name}:{case}"))[..8]
                .try_into()
                .unwrap(),
        );
        let mut g = Gen(StdRng::seed_from_u64(seed));
        let (parts, choice, steps) = (g.parts(), g.choice(), g.steps(max_steps, weights));
        let names: Vec<String> = ["a", "b"][..tenants]
            .iter()
            .map(|t| format!("{name}-{case}-{t}"))
            .collect();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut world = World::new(&db, &owner, &names, &parts, choice.clone());
            steps.iter().for_each(|step| world.apply(step));
        }));
        if let Err(panic) = result {
            eprintln!(
                "{name} case {case} seed {seed:#x}: parts {parts:?} choice {choice:?} steps {steps:#?}"
            );
            std::panic::resume_unwind(panic);
        }
        steps_run += steps.len();
    }
    owner.shutdown().unwrap();
    // The fixture's own tenant shared the database and never changed.
    assert_eq!((db.selection("default"), db.history("default")), fixture);
    let query = "SELECT kind,COUNT(*) AS n FROM plan_draft_required_unit_decisions WHERE tenant_id LIKE ? GROUP BY kind";
    let decided: BTreeMap<String, i64> = rows(&db.sql, query, &[&format!("{name}-%")])
        .iter()
        .map(|r| (text(&r["kind"]), int(&r["n"])))
        .collect();
    let minted = db.tokens().len() - before;
    eprintln!(
        "{name}: {cases} histories, {steps_run} steps, {minted} units minted, decisions {decided:?}"
    );
    decided
}

/// Quantity, inclusion and reorder edits, refusals and Accept cycles on one
/// tenant's working drafts.
#[test]
fn ticket_t_61_quantity_inclusion_and_reorder_histories_keep_surviving_units() {
    check("edits", 12, 1, 10, [6, 0, 1, 2]);
}

/// Source revisions that keep, change, rename, duplicate, remove and add
/// Parts, with every conflict answered by an explicit decision.
#[test]
fn ticket_t_61_source_change_histories_keep_surviving_units() {
    let decided = check("sources", 12, 1, 8, [1, 3, 2, 1]);
    for kind in [
        "replace",
        "accept_prior_completion",
        "select_exact_predecessor",
    ] {
        assert!(
            decided.contains_key(kind),
            "no {kind} decision in {decided:?}"
        );
    }
}

/// Two tenants with identical Parts in one database get every kind of step
/// in lockstep.
#[test]
fn ticket_t_61_tenants_keep_separate_required_unit_identities() {
    check("tenants", 8, 2, 8, [2, 2, 1, 2]);
}
