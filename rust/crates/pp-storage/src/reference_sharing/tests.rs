use super::*;
use crate::{
    Limits,
    auth::{
        AuthPolicy, FirstUserTenant, Outcome, RegistrationPolicy, Request, Secret,
        SessionTenantPolicy,
    },
    write::test_support::{ACCOUNT_POLICY, WAIT, account_with_key, first_session, opened},
};
use std::os::unix::fs::PermissionsExt;
use tempfile::TempDir;

const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const KIT: &str = "https://github.com/org/kit";
type E = ReferenceSharingError;
type V = ReferenceShareValidationError;
type ErrPred = fn(&E) -> bool;

fn pid(id: i64) -> PositiveId {
    PositiveId::new(u64::try_from(id).unwrap()).unwrap()
}
fn cred(t: &str) -> Credential {
    Credential::Session(Secret::new(t.to_owned()))
}
fn wr<T: Send + 'static>(
    o: &WriterOwner,
    f: impl FnOnce(&Transaction<'_>) -> rusqlite::Result<T> + Send + 'static,
) -> T {
    o.client()
        .shared
        .write("t.w", &AtomicBool::new(false), WAIT, move |tx, _| f(tx))
        .unwrap()
        .unwrap()
}
fn reg(o: &WriterOwner, email: &str) -> (String, String) {
    let r = Request::Register {
        email: email.into(),
        display_name: "U".into(),
        password: Secret::new("correct-horse".into()),
    };
    let Outcome::Session { user, token } = o
        .auth(FirstUserTenant::NewUser)
        .submit(r, Default::default(), WAIT)
        .unwrap()
        .recv()
        .unwrap()
        .unwrap()
    else {
        panic!("s")
    };
    (user.tenant_id, token.expose().to_owned())
}
fn boot() -> (TempDir, WriterOwner, String, String, ReferenceSharingClient) {
    let (d, o) = opened(Limits::default());
    let (t, tok) = reg(&o, "a@example.com");
    let c = o.reference_sharing(ACCOUNT_POLICY).unwrap();
    (d, o, t, tok, c)
}
fn add_src(
    o: &WriterOwner,
    t: &str,
    n: &str,
    k: &str,
    u: &str,
    sha: Option<&str>,
    lp: Option<&str>,
) -> i64 {
    let (t, n, k, u, s, l) = (
        t.into(),
        n.into(),
        k.into(),
        u.into(),
        sha.map(str::to_owned),
        lp.map(str::to_owned),
    );
    wr(o, move |tx| {
        tx.execute("INSERT INTO projects(tenant_id, name, url, branch, tag, source_kind, last_commit_sha, imported_paths, local_path) VALUES(?1, ?2, ?3, 'main', 'v1', ?4, ?5, 'include:frames/*.stl', ?6)", params![String::clone(&t), String::clone(&n), String::clone(&u), String::clone(&k), s, l])?;
        Ok(tx.last_insert_rowid())
    })
}
fn snap(o: &WriterOwner, dir: &Path, t: &str, sid: i64, rev: &str, rel: &str) -> PathBuf {
    let (d, t, rc, loc) = (
        dir.join("repos")
            .join(sid.to_string())
            .join("revisions")
            .join("rev-1"),
        t.to_owned(),
        rev.to_owned(),
        format!("{sid}/revisions/rev-1"),
    );
    let f = d.join(rel);
    std::fs::create_dir_all(f.parent().unwrap()).unwrap();
    std::fs::write(&f, b"solid").unwrap();
    std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o000)).unwrap();
    wr(o, move |tx| {
        tx.execute("INSERT INTO source_revisions(tenant_id, project_id, upstream_revision_key, manifest_digest, snapshot_locator, synced_at) VALUES(?1, ?2, ?3, 'd1', ?4, '2026-11-29T00:00:00Z')", params![t, sid, rc, loc])?;
        tx.execute(
            "UPDATE projects SET current_source_revision_id = ?3 WHERE tenant_id = ?1 AND id = ?2",
            params![t, sid, tx.last_insert_rowid()],
        )
    });
    d
}
fn m_build(rows: &[(&str, bool, u32, &str)], sha: Option<&str>) -> ReferenceShareManifest {
    let parts: Vec<Value> = rows.iter().map(|&(p, inc, q, r)| json!({ "source": "source-1", "path": p, "quantity": q, "included": inc, "role": r, "color": "#112233" })).collect();
    serde_json::from_value(json!({ "kind": "build", "format": REFERENCE_SHARE_FORMAT, "version": REFERENCE_SHARE_VERSION, "title": "Shared Kit", "sources": [{ "key": "source-1", "name": "Base Kit", "location": { "kind": "publisher", "url": KIT }, "revision": { "branch": "main", "tag": null, "commit": sha }, "file_rules": [] }], "layers": [{ "source": "source-1", "role": "base" }], "selections": { "size": "large" }, "include": ["frames/*.stl"], "exclude": ["frames/unused.stl"], "replacements": { "old.stl": "new.stl" }, "parts": parts })).unwrap()
}

#[test]
fn export_build_and_collection_use_metadata_only_and_enforce_isolation() {
    let ((_d, o, ta, tok_a, cli), c) = (boot(), AtomicBool::new(false));
    let (_tb, tok_b, _) = account_with_key(&o);
    let git = |n, u| add_src(&o, &ta, n, "git", u, Some(SHA_A), None);
    let (s1, s2, _s3) = (
        git("Git", "https://github.com/org/repo"),
        add_src(
            &o,
            &ta,
            "Loc",
            "local",
            "/secret/cad",
            Some(SHA_B),
            Some("/secret/cad"),
        ),
        git("Skip", "https://github.com/org/other"),
    );
    let tc = ta.clone();
    let (bid, bad_bid) = wr(&o, move |tx| {
        let kit = json!({ "selections": { "v": ["a", "b"] }, "include": ["parts/body.stl"], "exclude": ["parts/skip.stl"], "replacements": { "old.stl": "parts/body.stl" } }).to_string();
        tx.execute("INSERT INTO build_profiles(tenant_id, name, config_modified_at, last_used_at) VALUES(?1, 'My Build', 't', 't')", [&tc])?;
        let bid = tx.last_insert_rowid();
        tx.execute("INSERT INTO profile_layers(tenant_id, profile_id, layer_order, layer_type, project_id) VALUES(?1, ?2, 0, 'base', ?3), (?1, ?2, 1, 'addon', ?4)", params![tc, bid, s1, s2])?;
        tx.execute(
            "INSERT INTO app_settings(tenant_id, key, value) VALUES(?1, ?2, ?3)",
            params![tc, format!("kit_manifest_{bid}"), kit],
        )?;
        tx.execute("INSERT INTO parts(tenant_id, profile_id, match_key, relative_path, filename, source_layer, status, quantity_auto, quantity_effective, included, role, filament_custom_hex, filament_color_id) VALUES(?1, ?2, 'parts/body.stl', 'parts/body.stl', 'body.stl', 'base:Git', 'base', 1, 3, 1, 'frame', '#abcdef', NULL), (?1, ?2, 'cap.stl', 'cap.stl', 'cap.stl', 'addon:Loc', 'addon', 1, 1, 1, 'trim', NULL, 'abs-matte::black-pantone-7c')", params![tc, bid])?;
        tx.execute("INSERT INTO build_profiles(tenant_id, name, config_modified_at, last_used_at) VALUES(?1, 'Bad', 't', 't')", [&tc])?;
        let bad = tx.last_insert_rowid();
        tx.execute("INSERT INTO parts(tenant_id, profile_id, match_key, relative_path, filename, source_layer, status, quantity_auto, quantity_effective, included, role) VALUES(?1, ?2, 'x.stl', 'x.stl', 'x.stl', 'base:Ghost', 'base', 1, 1, 1, 'r')", params![tc, bad])?;
        Ok((bid, bad))
    });
    let exp_b = |t: &str, id| cli.export_build(cred(t), pid(id), &c, WAIT);
    let exp_c = |t: &str, s: &[PositiveId]| cli.export_collection(cred(t), "P", s, &c, WAIT);
    let ReferenceShareManifest::Build(b) = exp_b(&tok_a, bid).unwrap().manifest else {
        panic!("b")
    };
    let rev1 = &b.sources[1].revision;
    assert!(
        b.title == "My Build"
            && b.sources.len() == 2
            && b.parts.len() == 2
            && b.sources[0].revision.commit.as_deref() == Some(SHA_A)
    );
    assert!(
        matches!(&b.sources[0].location, SourceLocation::Publisher { url } if url == "https://github.com/org/repo")
    );
    assert!(
        b.sources[1].location == SourceLocation::Manual
            && rev1.commit.is_none()
            && rev1.branch.is_none()
    );
    assert!(
        b.parts[0].color.as_deref() == Some("#abcdef")
            && b.parts[1]
                .color
                .as_deref()
                .is_some_and(|x| x.starts_with('#'))
    );
    assert!(
        exp_b(&tok_a, bad_bid).is_err_and(|e| matches!(e, E::UnexportableBuild { .. }))
            && exp_b(&tok_b, bid).is_err_and(|e| matches!(e, E::BuildNotFound))
    );
    assert_eq!(
        exp_c(&tok_a, &[pid(s1), pid(s2)])
            .unwrap()
            .manifest
            .sources()
            .len(),
        2
    );
    assert!(
        exp_c(&tok_a, &[pid(s1), pid(s1)])
            .is_err_and(|e| matches!(e, E::Invalid(V::DuplicateSourceSelection(_))))
    );
    assert!(exp_c(&tok_b, &[pid(s1)]).is_err_and(|e| matches!(e, E::SourceNotFound { .. })));
}

#[test]
fn inspect_dependencies_checks_snapshots_and_local_policy_without_reading_bytes() {
    let ((dir, o, t, tok, cli), c) = (boot(), AtomicBool::new(false));
    let s1 = add_src(&o, &t, "Base Kit", "git", KIT, Some(SHA_A), None);
    let d = snap(&o, dir.path(), &t, s1, SHA_A, "frames/main.stl");
    std::os::unix::fs::symlink(d.join("frames/main.stl"), d.join("frames/link.stl")).unwrap();
    let map = BTreeMap::from([("source-1".into(), pid(s1))]);
    let insp = |m| {
        cli.inspect_dependencies(cred(&tok), &m, &map, &c, WAIT)
            .unwrap()
    };
    let r = insp(m_build(
        &[
            ("frames/main.stl", true, 1, "p"),
            ("frames/link.stl", true, 1, "p"),
            ("frames/skip.stl", false, 1, "p"),
        ],
        Some(SHA_A),
    ));
    assert!(
        !r.printable
            && r.dependencies.len() == 2
            && r.dependencies[0].status == DependencyState::Ready
            && r.dependencies[1].status == DependencyState::FileRequired
    );
    assert!(
        insp(m_build(
            &[
                ("frames/main.stl", true, 1, "p"),
                ("frames/skip.stl", false, 1, "p")
            ],
            Some(SHA_A)
        ))
        .printable
    );
    let unv = insp(m_build(&[("frames/main.stl", true, 1, "p")], Some(SHA_B)));
    assert!(!unv.printable && unv.dependencies[0].status == DependencyState::RevisionUnverified);
    let _ = std::fs::set_permissions(
        d.join("frames/main.stl"),
        std::fs::Permissions::from_mode(0o644),
    );

    let ((_d2, o2), ld) = (opened(Limits::default()), TempDir::new().unwrap());
    std::fs::write(ld.path().join("part.stl"), b"solid").unwrap();
    let lp = ld.path().to_str().unwrap();
    let (tok_def, sl) = (
        first_session(&o2),
        add_src(&o2, "default", "Loc", "git", KIT, Some(SHA_A), Some(lp)),
    );
    let sa2 = add_src(&o, &t, "Loc", "git", KIT, Some(SHA_A), Some(lp));
    let ml = m_build(&[("part.stl", true, 1, "p")], Some(SHA_A));
    let lp_pol = AuthPolicy {
        first_user: FirstUserTenant::NewUser,
        registration: RegistrationPolicy::Open,
        session_tenant: SessionTenantPolicy::SingleAccountDefault,
    };
    let r_def = o2
        .reference_sharing(lp_pol)
        .unwrap()
        .inspect_dependencies(
            cred(&tok_def),
            &ml,
            &BTreeMap::from([("source-1".into(), pid(sl))]),
            &c,
            WAIT,
        )
        .unwrap();
    let r_acc = cli
        .inspect_dependencies(
            cred(&tok),
            &ml,
            &BTreeMap::from([("source-1".into(), pid(sa2))]),
            &c,
            WAIT,
        )
        .unwrap();
    assert!(r_def.printable && r_acc.dependencies[0].status == DependencyState::FileRequired);
}

#[test]
fn import_reference_share_creates_open_draft_is_idempotent_and_rolls_back_on_error() {
    let ((dir, o, ta, tok_a, cli), c) = (boot(), AtomicBool::new(false));
    let (_tb, tok_b, _) = account_with_key(&o);
    let s1 = add_src(&o, &ta, "Base Kit", "git", KIT, Some(SHA_A), None);
    let d = snap(&o, dir.path(), &ta, s1, SHA_A, "frames/main.stl");
    let tc = ta.clone();
    wr(&o, move |tx| {
        tx.execute("INSERT INTO build_profiles(tenant_id, name, config_modified_at, last_used_at) VALUES(?1, 'Shared Kit', 't', 't')", [&tc])?;
        tx.execute("INSERT INTO app_settings(tenant_id, key, value) VALUES(?1, 'printer.plan_bindings', '{\"b1\":99}')", [&tc])
    });
    let map = BTreeMap::from([("source-1".into(), pid(s1))]);
    let imp = |tok: &str, m: &ReferenceShareManifest| {
        cli.import_reference_share(cred(tok), m, &map, &c, WAIT)
    };
    let ok_m = m_build(&[("frames/main.stl", true, 2, "structural")], Some(SHA_A));
    assert!(imp(&tok_b, &ok_m).is_err_and(|e| matches!(e, E::MissingSource { .. })));
    let errs: [(&str, u32, &str, ErrPred); 4] = [
        ("frames/absent.stl", 1, SHA_A, |e| {
            matches!(e, E::FileRequired { .. })
        }),
        ("frames/main.stl", 1, SHA_B, |e| {
            matches!(e, E::RevisionUnverified { .. })
        }),
        ("frames/main.stl", 0, SHA_A, |e| {
            matches!(e, E::Invalid(V::InvalidPartChoice))
        }),
        ("frames/main.stl", 99, SHA_A, |e| {
            matches!(e, E::Invalid(V::DuplicateImportedPart(_, _)))
        }),
    ];
    for (p, q, sha, pred) in errs {
        let rows: Vec<_> = if q == 99 {
            vec![(p, true, 1, "p"), (p, true, 1, "p")]
        } else {
            vec![(p, true, q, "p")]
        };
        assert!(imp(&tok_a, &m_build(&rows, Some(sha))).is_err_and(|e| pred(&e)));
    }
    o.client()
        .read("t.c", &c, WAIT, |tx| {
            let a: i64 = tx.query_row(
                "SELECT count(*) FROM build_profiles WHERE tenant_id = ?1",
                [&ta],
                |r| r.get(0),
            )?;
            let b: i64 = tx.query_row(
                "SELECT count(*) FROM plan_drafts WHERE tenant_id = ?1",
                [&ta],
                |r| r.get(0),
            )?;
            assert_eq!((a, b), (1, 0));
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap()
        .unwrap();
    let res = imp(&tok_a, &ok_m).unwrap();
    assert!(
        res.created
            && res.printable
            && res.profile_name == "Shared Kit (2)"
            && !imp(&tok_a, &ok_m).unwrap().created
    );
    o.client().read("t.v", &c, WAIT, |tx| {
        let st: String = tx.query_row("SELECT state FROM plan_drafts WHERE tenant_id = ?1 AND profile_id = ?2", params![ta, res.profile_id], |r| r.get(0))?;
        let (qty, role): (i64, String) = tx.query_row("SELECT quantity_effective, role_override FROM plan_draft_parts p JOIN plan_drafts d ON d.id = p.draft_id WHERE d.profile_id = ?1", [res.profile_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let rules: String = tx.query_row("SELECT imported_paths FROM projects WHERE id = ?1", [s1], |r| r.get(0))?;
        let bind: String = tx.query_row("SELECT value FROM app_settings WHERE tenant_id = ?1 AND key = 'printer.plan_bindings'", [&ta], |r| r.get(0))?;
        assert!(st == "open" && qty == 2 && role == "structural" && rules == "include:frames/*.stl" && bind == "{\"b1\":99}");
        Ok::<_, rusqlite::Error>(())
    }).unwrap().unwrap();
    let _ = std::fs::set_permissions(
        d.join("frames/main.stl"),
        std::fs::Permissions::from_mode(0o644),
    );
}
