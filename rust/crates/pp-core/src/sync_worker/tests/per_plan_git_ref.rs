//! GRE-480 (PP-T13): two Plans pin one GitHub repository at different refs
//! or named variants, and both sync. Sources sync through the real
//! [`SyncWorker`] against the local GitHub stand-in; each Plan's draft is
//! prepared from its Source's current revision.
use super::*;
use pp_storage::{
    auth::Secret,
    read_model::Credential,
    working_drafts::{
        PositiveId, RecomputeOutcome, RecomputeRequest, WorkingDraftClient,
        observation::PreparationLimits,
    },
};

const MANIFEST: &str = "option_groups:\n  bracket:\n    rule: pick_one\n    variants:\n      - id: std\n        parts: [bracket_std.stl]\n      - id: heavy\n        parts: [bracket_heavy.stl]\n";

fn main_kit() -> Vec<(String, Vec<u8>)> {
    vec![
        ("frame_v1.stl".into(), b"solid frame v1\n".to_vec()),
        ("bracket_std.stl".into(), b"solid std\n".to_vec()),
        ("bracket_heavy.stl".into(), b"solid heavy\n".to_vec()),
        ("print-partner.manifest.yaml".into(), MANIFEST.into()),
    ]
}

fn tag_kit(extra: bool) -> Vec<(String, Vec<u8>)> {
    let mut files = vec![
        ("frame_v2.stl".into(), b"solid frame v2\n".to_vec()),
        (
            "print-partner.manifest.yaml".into(),
            b"name: kit-v2\n".to_vec(),
        ),
    ];
    if extra {
        files.push(("frame_v2_brace.stl".into(), b"solid brace\n".to_vec()));
    }
    files
}

async fn pinned(app: &App, name: &str, tag: Option<&str>) -> i64 {
    let (status, created) = app
        .exchange(
            Method::POST,
            "/api/v1/sources",
            Some(&json!({
                "name": name,
                "url": "https://github.com/maker/kit",
                "branch": "main",
                "tag": tag,
                "source_kind": "github"
            })),
        )
        .await;
    assert_eq!(status, 200, "{created}");
    created["id"].as_i64().unwrap()
}

fn revision_file(root: &std::path::Path, id: i64, commit: &str, name: &str) -> Option<Vec<u8>> {
    std::fs::read(
        root.join("repos")
            .join(id.to_string())
            .join("revisions")
            .join(format!("{commit}.snapshot-v2"))
            .join(name),
    )
    .ok()
}

/// Each draft Part's path and whether it is included, sorted by path.
fn recompute(
    drafts: &WorkingDraftClient,
    token: &str,
    plan: u64,
    key: &str,
) -> Vec<(String, bool)> {
    let outcome = drafts
        .recompute(
            Credential::Session(Secret::new(token.into())),
            PositiveId::new(plan).unwrap(),
            RecomputeRequest::new(key, true).unwrap(),
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(30),
        )
        .unwrap();
    let RecomputeOutcome::Created { draft } = outcome else {
        panic!("Plan {plan} did not get a draft: {outcome:?}");
    };
    let body: Value = serde_json::from_slice(&draft.into_json_body().into_bytes()).unwrap();
    let mut parts: Vec<_> = body["parts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|part| {
            (
                part["relativePath"].as_str().unwrap().to_owned(),
                part["included"] == true,
            )
        })
        .collect();
    parts.sort();
    parts
}

fn owned(parts: &[(&str, bool)]) -> Vec<(String, bool)> {
    parts.iter().map(|(p, i)| ((*p).to_owned(), *i)).collect()
}

#[tokio::test]
async fn per_plan_git_ref_two_plans_pin_one_repo_at_different_refs_and_variants() {
    let main = sha("pp-t13-main");
    let tagged = sha("pp-t13-v1");
    let world = Arc::new(Mutex::new(World {
        branch_sha: main.clone(),
        tag_sha: tagged.clone(),
        files: HashMap::from([(main.clone(), main_kit()), (tagged.clone(), tag_kit(false))]),
        hits: 0,
        raw_paths: Vec::new(),
        gone: false,
        truncated: false,
        fail_download: false,
        hold: None,
        waiting: Arc::new(AtomicBool::new(false)),
    }));
    let address = stand_in(Arc::clone(&world)).await;
    let transport = crate::github::GithubTransport::stand_in(
        reqwest::Url::parse(&format!("http://{address}/")).unwrap(),
        reqwest::Url::parse(&format!("http://{address}/raw/")).unwrap(),
        Duration::from_secs(5),
    );
    let directory = pp_testkit::private_temp_dir(None).unwrap();
    let root = directory.path();
    let (live, cookie) = live(root, transport, None).await;
    let app = &live.app;

    // Two named Sources pin the same repository: one at `main`, one at tag `v1`.
    let kit_main = pinned(app, "Kit-Main", None).await;
    let kit_tag = pinned(app, "Kit-v1", Some("v1")).await;
    sync_again(app, &live.worker, kit_main).await;
    sync_again(app, &live.worker, kit_tag).await;
    let (a, b) = (
        source_of(app, kit_main).await,
        source_of(app, kit_tag).await,
    );
    assert_eq!(a["last_commit_sha"], main);
    assert_eq!(b["last_commit_sha"], tagged);
    let a_revision = a["current_source_revision_id"].as_i64().unwrap();
    let b_revision = b["current_source_revision_id"].as_i64().unwrap();
    assert_ne!(a_revision, b_revision);
    assert_eq!(revisions(root, kit_main), [format!("{main}.snapshot-v2")]);
    assert_eq!(revisions(root, kit_tag), [format!("{tagged}.snapshot-v2")]);
    assert!(revision_file(root, kit_main, &main, "frame_v1.stl").is_some());
    assert!(revision_file(root, kit_main, &main, "frame_v2.stl").is_none());
    assert!(revision_file(root, kit_tag, &tagged, "frame_v2.stl").is_some());
    assert!(revision_file(root, kit_tag, &tagged, "frame_v1.stl").is_none());

    // Plan 1: Kit-Main with variant `std`. Plan 2: Kit-v1. Plan 3: Kit-Main
    // with variant `heavy`.
    let db = rusqlite::Connection::open(root.join("print-partner.db")).unwrap();
    let tenant: String = db
        .query_row(
            "SELECT tenant_id FROM projects WHERE id=?1",
            [kit_main],
            |r| r.get(0),
        )
        .unwrap();
    db.execute_batch(&format!(
        "INSERT INTO build_profiles(id,tenant_id,name) VALUES (1,'{tenant}','Plan 1'),(2,'{tenant}','Plan 2'),(3,'{tenant}','Plan 3');
         INSERT INTO profile_layers(tenant_id,profile_id,layer_order,layer_type,project_id) VALUES ('{tenant}',1,0,'base',{kit_main}),('{tenant}',2,0,'base',{kit_tag}),('{tenant}',3,0,'base',{kit_main});
         INSERT INTO app_settings(tenant_id,key,value) VALUES ('{tenant}','kit_manifest_1','{{\"selections\":{{\"bracket\":\"std\"}}}}'),('{tenant}','kit_manifest_3','{{\"selections\":{{\"bracket\":\"heavy\"}}}}');"
    ))
    .unwrap();
    let drafts = {
        let owner = live.owner.lock().unwrap();
        let reads = Arc::new(owner.source_reads().unwrap());
        owner
            .working_drafts_with_observations(policy(), reads, PreparationLimits::default())
            .unwrap()
    };
    let token = cookie.split_once('=').unwrap().1.to_owned();

    let std_parts = owned(&[
        ("bracket_heavy.stl", false),
        ("bracket_std.stl", true),
        ("frame_v1.stl", true),
    ]);
    let heavy_parts = owned(&[
        ("bracket_heavy.stl", true),
        ("bracket_std.stl", false),
        ("frame_v1.stl", true),
    ]);
    assert_eq!(recompute(&drafts, &token, 1, "plan-1"), std_parts);
    assert_eq!(
        recompute(&drafts, &token, 2, "plan-2"),
        owned(&[("frame_v2.stl", true)])
    );
    assert_eq!(recompute(&drafts, &token, 3, "plan-3"), heavy_parts);

    // A new commit on tag `v1` moves only Kit-v1.
    let moved = sha("pp-t13-v1-moved");
    {
        let mut world = world.lock().unwrap();
        world.tag_sha = moved.clone();
        world.files.insert(moved.clone(), tag_kit(true));
    }
    sync_again(app, &live.worker, kit_tag).await;
    let (a, b) = (
        source_of(app, kit_main).await,
        source_of(app, kit_tag).await,
    );
    assert_eq!(b["last_commit_sha"], moved);
    assert_ne!(
        b["current_source_revision_id"].as_i64().unwrap(),
        b_revision
    );
    assert_eq!(a["last_commit_sha"], main);
    assert_eq!(
        a["current_source_revision_id"].as_i64().unwrap(),
        a_revision
    );
    assert_eq!(revisions(root, kit_main), [format!("{main}.snapshot-v2")]);
    assert_eq!(
        revision_file(root, kit_main, &main, "frame_v1.stl").unwrap(),
        b"solid frame v1\n"
    );
    assert_eq!(recompute(&drafts, &token, 1, "plan-1-again"), std_parts);
    assert_eq!(
        recompute(&drafts, &token, 2, "plan-2-again"),
        owned(&[("frame_v2.stl", true), ("frame_v2_brace.stl", true)])
    );
    assert_eq!(recompute(&drafts, &token, 3, "plan-3-again"), heavy_parts);

    drop(drafts);
    let Live {
        mut app, worker, ..
    } = live;
    app.serving.stop().await.unwrap();
    drop(worker);
}
