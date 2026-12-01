//! GRE-1007 / GRE-1801: STEP part trees, read once per file hash and answered
//! from the cache under `thumbs/sources/step`.
use super::*;
use pp_domain::step_assembly::{PartNode, TreeLimits};
use sha2::Digest;
use std::time::Instant;

const NESTED: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../fixtures/step/nested-assembly.step"
));

const HEADER: &str = "ISO-10303-21;\nHEADER;\nFILE_DESCRIPTION((''),'2;1');\nFILE_NAME('t','',(''),(''),'','','');\nFILE_SCHEMA(('AUTOMOTIVE_DESIGN'));\nENDSEC;\n";

impl Fixture {
    fn step(&self, path: &str) -> Result<StepConversion, SourceFilesError> {
        let session = Credential::Session(Secret::new(self.token.clone()));
        self.client.step_conversion(session, 1, path, &IDLE, WAIT)
    }

    /// Opens `path` until the worker finishes with it.
    fn settled(&self, path: &str) -> StepConversion {
        let started = Instant::now();
        loop {
            match self.step(path).unwrap() {
                StepConversion::Queued | StepConversion::Converting => {
                    assert!(started.elapsed() < WAIT, "{path} never settled");
                    std::thread::sleep(Duration::from_millis(5));
                }
                settled => return settled,
            }
        }
    }

    fn step_cache(&self) -> Vec<String> {
        let folder = self.directory.path().join("thumbs/sources/step");
        let Ok(entries) = fs::read_dir(folder) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

/// Polls `ready` until it holds.
fn wait_for(mut ready: impl FnMut() -> bool) {
    let started = Instant::now();
    while !ready() {
        assert!(started.elapsed() < WAIT, "never ready");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A STEP file whose tree is a chain `levels` deep.
fn chain(levels: usize) -> Vec<u8> {
    let mut text = format!("{HEADER}DATA;\n");
    for level in 0..levels {
        let n = 10 * level + 10;
        text += &format!(
            "#{n}=PRODUCT('L{level}','Level {level}','',(#2));\n#{}=PRODUCT_DEFINITION_FORMATION('','',#{n});\n#{}=PRODUCT_DEFINITION('design','',#{},#3);\n",
            n + 1,
            n + 2,
            n + 1
        );
        if level > 0 {
            let (parent, child) = (n - 8, n + 2);
            text += &format!(
                "#{}=NEXT_ASSEMBLY_USAGE_OCCURRENCE('U{level}','','',#{parent},#{child},$);\n",
                100_000 + level
            );
        }
    }
    (text + "ENDSEC;\nEND-ISO-10303-21;\n").into_bytes()
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(sha2::Sha256::digest(bytes))
}

fn depth(node: &PartNode) -> usize {
    1 + node.children.iter().map(depth).max().unwrap_or(0)
}

fn done(conversion: StepConversion) -> (String, pp_domain::step_assembly::PartTree) {
    match conversion {
        StepConversion::Done { sha256, tree } => (sha256, tree),
        other => panic!("not done: {other:?}"),
    }
}

#[test]
fn the_same_bytes_are_converted_once_and_later_opens_load_from_the_cache() {
    let fixture = Fixture::new();
    fixture.snapshot(
        "1/revisions/r1",
        &[("cad/printer.step", NESTED), ("copy/Printer.STP", NESTED)],
    );
    fixture.sql(FIRST);

    // The first open only queues the file.
    assert_eq!(
        fixture.step("cad/printer.step").unwrap(),
        StepConversion::Queued
    );
    let (hash, tree) = done(fixture.settled("cad/printer.step"));
    assert_eq!(hash, sha256(NESTED));
    assert_eq!(tree.roots.len(), 1);
    assert_eq!(tree.roots[0].name, "Printer");
    assert_eq!(depth(&tree.roots[0]), 6);
    assert_eq!(fixture.client.step_files_converted(), 1);
    let name = format!("{hash}-v{PART_TREE_FORMAT}.json");
    assert_eq!(fixture.step_cache(), std::slice::from_ref(&name));

    // The cached file is the nested tree.
    let cached: serde_json::Value = serde_json::from_slice(
        &fs::read(
            fixture
                .directory
                .path()
                .join("thumbs/sources/step")
                .join(&name),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(cached["format"], 1);
    assert_eq!(cached["sha256"], hash.as_str());
    let nozzle = &cached["roots"][0]["children"][0]["children"][0]["children"][0]["children"][0]["children"]
        [0];
    assert_eq!(nozzle["name"], "D\u{fc}se 0.4");

    // Opening again, and opening a copy at another path, reads no STEP.
    assert_eq!(done(fixture.step("cad/printer.step").unwrap()).1, tree);
    assert_eq!(done(fixture.settled("copy/Printer.STP")).1, tree);
    assert_eq!(fixture.client.step_files_converted(), 1);

    // After a restart (a new client on the same data folder) the first open
    // is queued, then answered from the cache without a conversion.
    let restarted = fixture.owner.source_files(POLICY).unwrap();
    let fixture = Fixture {
        client: restarted.skipping_at_root(WRITER_ENTRY),
        ..fixture
    };
    assert_eq!(done(fixture.settled("cad/printer.step")).1, tree);
    assert_eq!(fixture.client.step_files_converted(), 0);
    assert_eq!(fixture.step_cache(), [name]);
}

#[test]
fn files_that_fail_contract_or_product_structure_keep_their_failure_and_cache_nothing() {
    let fixture = Fixture::new();
    let points =
        format!("{HEADER}DATA;\n#1=CARTESIAN_POINT('',(0.,0.,0.));\nENDSEC;\nEND-ISO-10303-21;\n");
    let truncated = format!("{HEADER}DATA;\n#10=PRODUCT('P','Part','',(#2));");
    let bad_grammar = format!("{HEADER}DATA;\n#10=PRODUCT(;\nENDSEC;\nEND-ISO-10303-21;\n");
    let cycle = format!(
        "{HEADER}DATA;\n\
         #10=PRODUCT('C','Cycle','',(#2));\n\
         #11=PRODUCT_DEFINITION_FORMATION('','',#10);\n\
         #12=PRODUCT_DEFINITION('design','',#11,#3);\n\
         #13=NEXT_ASSEMBLY_USAGE_OCCURRENCE('U','','',#12,#12,$);\n\
         ENDSEC;\nEND-ISO-10303-21;\n"
    );
    fixture.snapshot(
        "1/revisions/r1",
        &[
            ("not-step.step", b"solid cube\nendsolid\n"),
            ("points.stp", points.as_bytes()),
            ("truncated.step", truncated.as_bytes()),
            ("bad.step", bad_grammar.as_bytes()),
            ("cycle.step", cycle.as_bytes()),
        ],
    );
    fixture.sql(FIRST);
    assert_eq!(
        fixture.settled("not-step.step"),
        StepConversion::Failed(StepFailure::NotStep)
    );
    assert_eq!(
        fixture.settled("points.stp"),
        StepConversion::Failed(StepFailure::NoProducts)
    );
    assert_eq!(
        fixture.settled("truncated.step"),
        StepConversion::Failed(StepFailure::Malformed)
    );
    assert_eq!(
        fixture.settled("bad.step"),
        StepConversion::Failed(StepFailure::Malformed)
    );
    assert_eq!(
        fixture.settled("cycle.step"),
        StepConversion::Failed(StepFailure::Cycle)
    );
    // Failures are kept until the next runtime: later opens do not requeue.
    assert_eq!(
        fixture.step("not-step.step").unwrap(),
        StepConversion::Failed(StepFailure::NotStep)
    );
    assert_eq!(
        fixture.step("truncated.step").unwrap(),
        StepConversion::Failed(StepFailure::Malformed)
    );
    assert!(fixture.step_cache().is_empty());
    assert_eq!(fixture.client.step_files_converted(), 0);
}

#[test]
fn only_a_real_step_file_of_the_current_revision_is_opened() {
    let fixture = Fixture::new();
    let not_found = |result| matches!(result, Err(SourceFilesError::FileNotFound));
    assert!(not_found(fixture.step("part.step")), "no revision yet");
    let root = fixture.snapshot(
        "1/revisions/r1",
        &[
            ("part.step", NESTED),
            ("part.stl", b"solid"),
            ("dir.step/x", b""),
        ],
    );
    fixture.sql(FIRST);
    assert!(not_found(fixture.step("missing.step")));
    assert!(not_found(fixture.step("part.stl")), "not a STEP extension");
    assert!(not_found(fixture.step("dir.step")), "a folder");
    assert!(not_found(fixture.step("../r1/part.step")));
    assert!(not_found(fixture.step("/part.step")));
    assert!(not_found(
        fixture.step(&format!("{WRITER_ENTRY}/part.step"))
    ));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(root.join("part.step"), root.join("link.step")).unwrap();
        assert!(not_found(fixture.step("link.step")), "a link");
    }
    let session = Credential::Session(Secret::new(fixture.token.clone()));
    assert!(matches!(
        fixture
            .client
            .step_conversion(session, 2, "part.step", &IDLE, WAIT),
        Err(SourceFilesError::NotFound)
    ));
    assert!(fixture.step_cache().is_empty());
}

#[test]
fn a_deleted_or_damaged_cache_file_is_repaired_once_even_concurrently() {
    let fixture = Fixture::new();
    fixture.snapshot("1/revisions/r1", &[("printer.step", NESTED)]);
    fixture.sql(FIRST);
    let (hash, tree) = done(fixture.settled("printer.step"));
    let cached = fixture
        .directory
        .path()
        .join("thumbs/sources/step")
        .join(format!("{hash}-v{PART_TREE_FORMAT}.json"));
    fs::write(&cached, b"{\"format\":1").unwrap();

    // Gate publish briefly so concurrent opens overlap while the cache is missing/damaged.
    let release = fixture.client.hold_step_publish();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
    std::thread::scope(|scope| {
        for _ in 0..8 {
            let barrier = std::sync::Arc::clone(&barrier);
            let client = fixture.client.clone();
            let token = fixture.token.clone();
            scope.spawn(move || {
                barrier.wait();
                let session = Credential::Session(Secret::new(token));
                client
                    .step_conversion(session, 1, "printer.step", &IDLE, WAIT)
                    .unwrap()
            });
        }
    });
    drop(release);
    wait_for(|| fixture.client.step_jobs_idle());

    assert_eq!(done(fixture.step("printer.step").unwrap()).1, tree);
    assert_eq!(fixture.client.step_files_converted(), 2);
    assert_eq!(fixture.client.step_enqueued_count(), 2);
}

#[test]
fn a_thumbnail_prune_keeps_the_step_cache() {
    let fixture = Fixture::new();
    fixture.snapshot(
        "1/revisions/r1",
        &[
            ("printer.step", NESTED),
            ("part.stl", &one_triangle_binary()),
        ],
    );
    fixture.sql(FIRST);
    done(fixture.settled("printer.step"));
    fixture.plant("99/stale-v1.png");
    // The revision's first thumbnail makes its folder and prunes.
    fixture.thumbnail("part.stl").unwrap();
    assert!(!fixture.revision_folders().contains(&"99".to_owned()));
    assert_eq!(fixture.step_cache().len(), 1);
}

/// Sol round 1 on 95b2896: a worker still converting when its owner shut
/// down published after the next owner took the lease, so the same hash was
/// converted and published twice. Now a publish needs a reader checkout,
/// which a closed owner refuses.
#[test]
fn a_worker_publishes_nothing_after_its_owner_shuts_down() {
    let fixture = Fixture::new();
    fixture.snapshot("1/revisions/r1", &[("printer.step", NESTED)]);
    fixture.sql(FIRST);
    let release = fixture.client.hold_step_publish();
    assert_eq!(
        fixture.step("printer.step").unwrap(),
        StepConversion::Queued
    );
    wait_for(|| fixture.step("printer.step").unwrap() == StepConversion::Converting);

    let Fixture {
        directory,
        owner,
        client: stopped,
        token,
    } = fixture;
    owner.shutdown().unwrap();
    // The next runtime takes the data folder while the old worker holds a
    // finished tree, then the old worker tries to publish it.
    let (next, _) = WriterOwner::open(directory.path(), Limits::default()).unwrap();
    drop(release);
    wait_for(|| stopped.step_jobs_idle());
    let fixture = Fixture {
        client: next
            .source_files(POLICY)
            .unwrap()
            .skipping_at_root(WRITER_ENTRY),
        owner: next,
        directory,
        token,
    };
    assert!(
        fixture.step_cache().is_empty(),
        "{:?}",
        fixture.step_cache()
    );

    done(fixture.settled("printer.step"));
    assert_eq!(fixture.client.step_files_converted(), 1);
    assert_eq!(fixture.step_cache().len(), 1);
}

/// Sol round 1 on 95b2896: trees of 63 to 65 levels were accepted but too
/// deep for the cache reader, so every open converted them again. Every tree
/// within the cap now reads back from the cache; one level more fails once.
#[test]
fn a_tree_at_the_level_cap_round_trips_and_a_deeper_one_fails_once() {
    let fixture = Fixture::new();
    let max_levels = TreeLimits::default().max_levels;
    let (cap, over, old_bound) = (chain(max_levels), chain(max_levels + 1), chain(64));
    fixture.snapshot(
        "1/revisions/r1",
        &[
            ("cap.step", &cap),
            ("over.step", &over),
            ("old.step", &old_bound),
        ],
    );
    fixture.sql(FIRST);

    let (_, tree) = done(fixture.settled("cap.step"));
    assert_eq!(depth(&tree.roots[0]), max_levels);
    let too_large = StepConversion::Failed(StepFailure::TooLarge);
    assert_eq!(fixture.settled("over.step"), too_large);
    assert_eq!(fixture.settled("old.step"), too_large);
    assert_eq!(fixture.step("old.step").unwrap(), too_large);
    assert_eq!(fixture.client.step_files_converted(), 1);
    assert_eq!(fixture.step_cache().len(), 1);

    let restarted = fixture.owner.source_files(POLICY).unwrap();
    let fixture = Fixture {
        client: restarted.skipping_at_root(WRITER_ENTRY),
        ..fixture
    };
    assert_eq!(done(fixture.settled("cap.step")).1, tree);
    assert_eq!(fixture.client.step_files_converted(), 0);
}
