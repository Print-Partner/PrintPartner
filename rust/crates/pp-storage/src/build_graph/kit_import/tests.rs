use super::*;
use crate::{
    Limits, WriterOwner,
    auth::{
        AuthPolicy, FirstUserTenant, Outcome, RegistrationPolicy, Request, Secret,
        SessionTenantPolicy,
    },
    read_model::{AcceptedRead, Credential, Snapshot},
    working_drafts::{
        observation::PreparationLimits,
        source_reads::{SourceFilesystemPolicy, SourceReads},
    },
    write::test_support::{WAIT, first_session, opened},
};
use rusqlite::{Connection, ToSql};
use serde_json::json;
use std::{
    collections::BTreeSet,
    fs,
    sync::{Arc, atomic::AtomicBool},
};

const SINGLE: AuthPolicy = AuthPolicy {
    registration: RegistrationPolicy::FirstAccountOnly,
    session_tenant: SessionTenantPolicy::SingleAccountDefault,
    first_user: FirstUserTenant::NewUser,
};
const MULTI: AuthPolicy = AuthPolicy {
    registration: RegistrationPolicy::Open,
    session_tenant: SessionTenantPolicy::AccountTenant,
    first_user: FirstUserTenant::NewUser,
};

fn cred(t: &str) -> Credential {
    Credential::Session(Secret::new(t.to_owned()))
}
fn layer(order: i64, lt: &str, name: &str) -> KitImportLayer {
    KitImportLayer {
        layer_order: Some(order),
        layer_type: lt.into(),
        project: Some(KitImportLayerProject {
            name: name.into(),
            url: String::new(),
        }),
    }
}
fn part(key: &str) -> KitImportPart {
    KitImportPart {
        match_key: key.into(),
        relative_path: key.into(),
        ..Default::default()
    }
}
fn sref(name: &str, url: &str, branch: &str, rules: &[&str]) -> KitImportSourceRef {
    KitImportSourceRef {
        name: name.into(),
        url: url.into(),
        branch: branch.into(),
        import_rules: rules.iter().map(|s| (*s).into()).collect(),
        ..Default::default()
    }
}
fn req(name: &str) -> KitImportRequest {
    KitImportRequest {
        desired_name: Some(name.into()),
        ..Default::default()
    }
}

struct Fx {
    dir: tempfile::TempDir,
    owner: WriterOwner,
    session: String,
    builds: BuildGraphClient,
    policy: AuthPolicy,
    cancel: AtomicBool,
}
impl Fx {
    fn open(policy: AuthPolicy) -> Self {
        let (dir, owner) = opened(Limits::default());
        let session = first_session(&owner);
        let reads = Arc::new(
            SourceReads::new(dir.path())
                .with_filesystem_policy(SourceFilesystemPolicy::for_auth(&policy)),
        );
        let builds = owner
            .build_graph_with_observations(policy, reads, PreparationLimits::default())
            .unwrap();
        Self {
            dir,
            owner,
            session,
            builds,
            policy,
            cancel: AtomicBool::new(false),
        }
    }
    fn db(&self) -> Connection {
        Connection::open(self.dir.path().join("print-partner.db")).unwrap()
    }
    fn q1<T: rusqlite::types::FromSql>(&self, sql: &str, p: &[&dyn ToSql]) -> T {
        self.db().query_row(sql, p, |r| r.get(0)).unwrap()
    }
    fn reg(&self, email: &str) -> (String, String) {
        let r = Request::Register {
            email: email.into(),
            display_name: "U2".into(),
            password: Secret::new("VeryStrongPassword123!".into()),
        };
        let rx = self
            .owner
            .auth_with_policy(self.policy)
            .unwrap()
            .submit(r, Arc::new(AtomicBool::new(false)), WAIT)
            .unwrap();
        let Outcome::Session { user, token } = rx.recv().unwrap().unwrap() else {
            panic!("session")
        };
        (user.tenant_id, token.expose().to_owned())
    }
    fn add(&self, id: i64, tenant: &str, name: &str, files: &[(&str, &[u8])]) {
        let root = self.dir.path().join("repos").join(id.to_string());
        for (rel, bytes) in files {
            let p = root.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, bytes).unwrap();
        }
        self.db().execute("INSERT INTO projects(id,tenant_id,name,url,source_kind,source_type,branch,local_path) VALUES(?1,?2,?3,?4,'github','git','main',?5)", params![id, tenant, name, format!("https://ex.test/{id}.git"), pp_os::display_path(&root).to_string_lossy().into_owned()]).unwrap();
    }
    fn run(&self, tok: &str, r: KitImportRequest) -> Result<KitImportResult, KitImportError> {
        self.builds
            .import_kit_bundle(cred(tok), r, &self.cancel, WAIT)
    }
    fn ok(&self, name: &str, src: &str, parts: Vec<KitImportPart>) -> KitImportResult {
        self.run(
            &self.session,
            KitImportRequest {
                layers: vec![layer(0, "base", src)],
                parts,
                ..req(name)
            },
        )
        .unwrap()
    }
    fn snap(&self, id: i64) -> Snapshot {
        let rc = self.owner.accepted_reads_with_policy(self.policy).unwrap();
        let AcceptedRead::Ready { snapshot } = rc
            .read(cred(&self.session), &[id], &self.cancel, WAIT)
            .unwrap()
            .builds
            .into_iter()
            .next()
            .unwrap()
            .accepted
        else {
            panic!("ready")
        };
        *snapshot
    }
    fn intent(&self, id: i64) -> Option<KitImportProgressIntent> {
        let pid = PositiveId::new(id as u64).unwrap();
        self.builds
            .read_kit_import_progress_intent(cred(&self.session), pid, &self.cancel, WAIT)
            .unwrap()
    }
    fn disk(&self) -> BTreeSet<String> {
        let (mut out, mut st) = (BTreeSet::new(), vec![self.dir.path().to_path_buf()]);
        while let Some(d) = st.pop() {
            for e in fs::read_dir(d).into_iter().flatten().flatten() {
                let p = e.path();
                let r = p
                    .strip_prefix(self.dir.path())
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                if !r.starts_with("print-partner.db") && !r.starts_with(".pp-lock") {
                    out.insert(r);
                    if p.is_dir() {
                        st.push(p);
                    }
                }
            }
        }
        out
    }
}

#[test]
fn editable_and_accepted_import_with_manifest_progress_and_spoolman() {
    let f = Fx::open(SINGLE);
    f.add(
        1,
        "default",
        "Base",
        &[
            ("STLs/frame.stl", b"solid f\n"),
            ("STLs/trim_x2.stl", b"solid t\n"),
        ],
    );
    let km = Some(parse_kit_manifest(&json!({ "name": "Voron", "base_source_id": "1", "selections": { "hotend": ["dragon"] } })).unwrap());
    let d0 = f.disk();
    let t_in = KitImportPart {
        included: Some(false),
        quantity_override: Some(Some(3)),
        role: Some("accent".into()),
        filament_custom_hex: Some("#ff5500".into()),
        ..part("stls/trim_x2.stl")
    };
    let f_in = KitImportPart {
        filament_color_id: Some("esun-black".into()),
        ..part("stls/frame.stl")
    };
    let res = f
        .run(
            &f.session,
            KitImportRequest {
                layers: vec![layer(0, "base", "Base")],
                kit_manifest: km,
                parts: vec![t_in, f_in],
                ..req("  Voron Kit  ")
            },
        )
        .unwrap();
    assert!(
        res.profile_name == "Voron Kit"
            && res.layers_imported == 1
            && res.parts_imported == 2
            && res.accepted_plan_version == 1
    );
    assert!(
        res.published_revision_id.is_some()
            && res.warnings.is_empty()
            && res.progress_intent.is_none()
            && f.disk() == d0
    );
    assert!(
        f.q1::<String>(
            "SELECT value FROM app_settings WHERE tenant_id='default' AND key=?1",
            &[&format!("kit_manifest_{}", res.profile_id)]
        )
        .contains("dragon")
    );
    let s = f.snap(res.profile_id);
    let (t, fr) = (
        s.parts
            .iter()
            .find(|p| p.filename == "trim_x2.stl")
            .unwrap(),
        s.parts.iter().find(|p| p.filename == "frame.stl").unwrap(),
    );
    assert!(
        !t.included
            && t.quantity_effective == 3
            && t.effective_role == "accent"
            && t.filament_custom_hex.as_deref() == Some("#ff5500")
    );
    assert!(fr.included && fr.filament_color_id.as_deref() == Some("esun-black"));

    let dis = f.ok(
        "NoSpool",
        "Base",
        vec![KitImportPart {
            filament_color_id: Some("spoolman:42".into()),
            spoolman_spool_id: Some("42".into()),
            ..part("stls/trim_x2.stl")
        }],
    );
    let ds = f.snap(dis.profile_id);
    let dp = ds
        .parts
        .iter()
        .find(|p| p.filename == "trim_x2.stl")
        .unwrap();
    assert!(dp.filament_color_id.is_none() && dp.spoolman_spool_id.is_none());

    f.db()
        .execute(
            "INSERT INTO app_settings(tenant_id,key,value) VALUES('default','feature_toggles',?1)",
            [json!({ "spoolman": true }).to_string()],
        )
        .unwrap();
    let p_a = KitImportPart {
        filament_color_id: Some("spoolman:9".into()),
        spoolman_spool_id: Some("9".into()),
        print_units: Some(vec![true, true, false]),
        ..part("stls/trim_x2.stl")
    };
    let acc = f.ok(
        "Accepted",
        "Base",
        vec![
            p_a,
            KitImportPart {
                print_units: Some(vec![false]),
                ..part("stls/frame.stl")
            },
        ],
    );
    let intent = acc.progress_intent.as_ref().expect("intent");
    assert!(
        !intent.applied_to_physical_checkoff
            && intent.format == PROGRESS_INTENT_FORMAT
            && intent.parts.len() == 2
    );
    let a = intent
        .parts
        .iter()
        .find(|p| p.match_key == "stls/trim_x2.stl")
        .unwrap();
    assert!(
        a.printed_count == 2
            && a.print_units == vec![true, true, false]
            && a.resolved_part_id.is_some()
    );
    assert_eq!(f.intent(acc.profile_id).as_ref(), Some(intent));
    assert_eq!(
        f.snap(acc.profile_id)
            .parts
            .iter()
            .find(|p| p.filename == "trim_x2.stl")
            .unwrap()
            .spoolman_spool_id
            .as_deref(),
        Some("9")
    );
    assert_eq!(f.q1::<i64>("SELECT COALESCE(SUM(pp.completed + pp.assembled), 0) FROM print_progress pp JOIN parts r ON r.id=pp.part_id WHERE r.profile_id IN (?1,?2)", &[&res.profile_id, &acc.profile_id]), 0);
}

#[test]
fn name_dedup_limit_and_exhaustion() {
    let f = Fx::open(SINGLE);
    let names: Vec<String> = (0..3)
        .map(|_| f.run(&f.session, req("Dup")).unwrap().profile_name)
        .collect();
    assert_eq!(names, ["Dup", "Dup (2)", "Dup (3)"]);
    let mem = Connection::open_in_memory().unwrap();
    mem.execute_batch("CREATE TABLE build_profiles(id INTEGER PRIMARY KEY, tenant_id TEXT NOT NULL, name TEXT NOT NULL);").unwrap();
    for n in 0..PROFILE_NAME_DEDUP_ATTEMPTS {
        mem.execute(
            "INSERT INTO build_profiles(tenant_id,name) VALUES('default',?1)",
            [if n == 0 {
                "Full".into()
            } else {
                format!("Full ({})", n + 1)
            }],
        )
        .unwrap();
    }
    assert!(
        matches!(allocate_profile_name(&mem.unchecked_transaction().unwrap(), "default", "Full"), Err(KitImportError::DuplicateNameExhausted { desired }) if desired == "Full")
    );
    for i in 3..super::super::MAX_BUILDS {
        f.db()
            .execute(
                "INSERT INTO build_profiles(tenant_id,name) VALUES('default',?1)",
                [format!("P-{i}")],
            )
            .unwrap();
    }
    assert!(matches!(
        f.run(&f.session, req("Over")),
        Err(KitImportError::BuildLimitReached)
    ));
}

#[test]
fn source_matching_unmatched_and_warnings() {
    let f = Fx::open(SINGLE);
    f.add(10, "default", "Exact", &[("a.stl", b"solid a\n")]);
    f.add(11, "default", "Alias", &[("b.stl", b"solid b\n")]);
    f.add(12, "default", "Empty", &[("README.md", b"hi")]);

    let mut sr_ex = sref("Exact", "https://ign.test/a.git", "dev", &["a.stl"]);
    sr_ex.tag = Some("v2".into());
    sr_ex.source_kind = "github".into();
    sr_ex.role = "accent".into();
    sr_ex.category = "armor".into();
    sr_ex.manifest_community_slug = Some("valid-slug".into());
    let sr_u = sref("Remote", "https://ex.test/11.git", "rel", &[]);
    let bad = KitImportPart {
        filament_custom_hex: Some("#112233".into()),
        print_units: Some(vec![true, true]),
        ..part("a.stl")
    };
    let r = KitImportRequest {
        source_refs: vec![
            sr_ex,
            sr_u,
            sref("Missing", "https://miss.test/c.git", "", &[]),
        ],
        layers: vec![layer(0, "base", "Exact"), layer(1, "addon", "Missing")],
        parts: vec![bad],
        ..req("Sources")
    };
    let res = f.run(&f.session, r).unwrap();
    assert_eq!((res.layers_imported, res.unmatched_sources.len()), (1, 1));
    let w = res.warnings.join("|");
    assert!(
        w.contains("no local repo \"Missing\"") && w.contains("Printed count is invalid for a.stl")
    );
    assert!(res.progress_intent.is_none() && res.published_revision_id.is_some());
    assert!(
        f.snap(res.profile_id).parts[0]
            .filament_custom_hex
            .is_none()
    );
    let p10: String = f.q1("SELECT branch||'|'||tag||'|'||imported_paths||'|'||manifest_community_slug||'|'||metadata_json FROM projects WHERE id=10", &[]);
    assert!(p10.starts_with("dev|v2|[\"a.stl\"]|valid-slug|") && p10.contains("armor"));
    assert_eq!(
        f.q1::<String>("SELECT branch FROM projects WHERE id=11", &[]),
        "rel"
    );
    let empty = f.ok("Empty", "Empty", vec![]);
    assert!(
        empty.published_revision_id.is_none()
            && empty.warnings[0].contains("Accepted Plan publication failed")
    );
}

#[test]
fn atomic_rollback_on_failure() {
    let f = Fx::open(SINGLE);
    f.add(1, "default", "One", &[("a.stl", b"solid a\n")]);
    let d0 = f.disk();
    let km = Some(parse_kit_manifest(&json!({ "name": "Roll" })).unwrap());
    let r = KitImportRequest {
        source_refs: vec![sref("One", "", "mutated", &["a.stl"])],
        layers: vec![layer(0, "base", "One"), layer(1, "addon", "One")],
        kit_manifest: km,
        ..req("Roll")
    };
    assert!(matches!(
        f.run(&f.session, r),
        Err(KitImportError::DuplicateLayerSource { .. })
    ));
    let rows: i64 = f.q1::<i64>("SELECT count(*) FROM build_profiles", &[])
        + f.q1::<i64>("SELECT count(*) FROM profile_layers", &[])
        + f.q1::<i64>(
            "SELECT count(*) FROM app_settings WHERE key LIKE 'kit_manifest_%'",
            &[],
        );
    assert!(
        rows == 0
            && f.q1::<String>("SELECT branch FROM projects WHERE id=1", &[]) == "main"
            && f.disk() == d0
    );
}

#[test]
fn tenant_isolation_across_sources_and_intent() {
    let f = Fx::open(MULTI);
    let (tb, tok_b) = f.reg("tenantb@example.com");
    f.add(1, &tb, "Shared", &[("b.stl", b"solid b\n")]);
    let ra = KitImportRequest {
        source_refs: vec![sref("Shared", "https://ex.test/1.git", "hijack", &[])],
        layers: vec![layer(0, "base", "Shared")],
        ..req("SharedBuild")
    };
    let res_a = f.run(&f.session, ra).unwrap();
    assert!(
        res_a.layers_imported == 0
            && res_a.unmatched_sources.len() == 1
            && f.q1::<String>("SELECT branch FROM projects WHERE id=1", &[]) == "main"
    );
    let rb = KitImportRequest {
        layers: vec![layer(0, "base", "Shared")],
        parts: vec![KitImportPart {
            print_units: Some(vec![true]),
            ..part("b.stl")
        }],
        ..req("SharedBuild")
    };
    let res_b = f.run(&tok_b, rb).unwrap();
    assert!(
        res_b.profile_name == "SharedBuild"
            && res_b.parts_imported == 1
            && res_b.progress_intent.is_some()
            && f.intent(res_b.profile_id).is_none()
    );
}
