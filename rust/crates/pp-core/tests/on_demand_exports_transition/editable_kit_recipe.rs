use pp_core::{
    DesktopRebuild,
    production::{
        kit_bundle::KitBundleWorker,
        kit_recipe::{encode_accepted, project},
    },
};
use pp_services::kit::{build_editable_kit_bundle, kit_bundle_zip, kit_json_text, stringify};
use pp_storage::{
    Limits, WriterFailure, WriterOwner,
    auth::{
        AuthPolicy, FirstUserTenant, Outcome, RegistrationPolicy, Request, Secret,
        SessionTenantPolicy,
    },
    build_graph::{PositiveId, kit_recipe::KitRecipeFailure},
    jobs::{
        CompletedResult, Credential as JobCredential, Outcome as JobOutcome, Payload, UserOperation,
    },
    manifest_text::{JsText, OptionGroupId},
    ownership_marker::WriterGate,
    read_model::Credential,
};
use pp_testkit::{Fixture, Installation};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Cursor, Read},
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

const WAIT: Duration = Duration::from_secs(5);

fn open(installation: &Installation) -> WriterOwner {
    WriterOwner::open_with_gate(installation.path(), Limits::default(), WriterGate::SwitchOn)
        .unwrap()
        .0
}

fn register(owner: &WriterOwner, email: &str) -> (String, Secret) {
    let outcome = owner
        .auth(FirstUserTenant::NewUser)
        .submit(
            Request::Register {
                email: email.into(),
                display_name: "Kit fixture".into(),
                password: Secret::new("disposable-passphrase".into()),
            },
            Arc::new(AtomicBool::new(false)),
            WAIT,
        )
        .unwrap()
        .recv()
        .unwrap()
        .unwrap();
    let Outcome::Session { user, token } = outcome else {
        panic!("session expected");
    };
    (user.tenant_id, token)
}

const EXPORTED_AT: &str = "2026-10-30T01:02:03.004Z";

fn seed_accepted(db: &Connection, tenant: &str, golden_parts: &[Value]) {
    db.execute(
        "INSERT INTO build_profiles(id,tenant_id,name) VALUES (1,?1,'Fixture Kit'),(2,?1,'Empty Kit'),(3,?1,'Dirty')",
        [tenant],
    )
    .unwrap();
    db.execute(
        "UPDATE build_profiles SET accepted_plan_version=1 WHERE id=3",
        [],
    )
    .unwrap();
    let revision_parts: Vec<_> = golden_parts.iter().map(|p| json!({
        "part_key": p["match_key"], "relative_path": p["relative_path"], "filename": p["filename"],
        "source_layer": p["source_layer"], "status": p["status"], "role_inferred": p["role"],
        "role_override": null, "filament_color_id": p["filament_color_id"],
        "filament_custom_hex": p["filament_custom_hex"], "spoolman_spool_id": null,
        "quantity_inferred": 1, "quantity_override": p["quantity_override"],
        "quantity_effective": p["quantity_effective"], "included": p["included"],
        "notes": p["notes"], "github_blob_url": "file:///private/accepted-model.stl",
        "geometry_same": p["geometry_same"], "requirement": p["requirement"],
        "option_group_id": p["option_group_id"], "manifest_source": p["manifest_source"],
        "artifact_digest": null
    })).collect();
    let mut canonical: Vec<_> = revision_parts.iter().map(Value::to_string).collect();
    canonical.sort();
    let digest = format!(
        "{:x}",
        Sha256::digest(format!(
            r#"{{"format":"plan-revision-parts-v1","parts":[{}]}}"#,
            canonical.join(",")
        ))
    );
    db.execute(
        "INSERT INTO plan_revisions(id,tenant_id,profile_id,revision_number,provenance_kind,
          digest_format,snapshot_digest,created_by,accepted_by,created_at,accepted_at)
         VALUES (7,?1,1,1,'legacy','plan-revision-parts-v1',?2,'fixture','fixture',?3,?3)",
        params![tenant, digest, EXPORTED_AT],
    )
    .unwrap();
    let mut mapping = Vec::new();
    for (i, p) in revision_parts.iter().enumerate() {
        let projection = 2 - i;
        let revision_part = i + 1;
        db.execute(
            "INSERT INTO parts(id,tenant_id,profile_id,match_key,relative_path,filename,source_layer,
                 status,role,filament_color_id,filament_custom_hex,quantity_auto,quantity_override,
                 quantity_effective,included,notes,github_blob_url,geometry_same,requirement,option_group_id,manifest_source)
             SELECT ?1,?2,1,json_extract(?3,'$.part_key'),json_extract(?3,'$.relative_path'),json_extract(?3,'$.filename'),
                 json_extract(?3,'$.source_layer'),json_extract(?3,'$.status'),json_extract(?3,'$.role_inferred'),
                 json_extract(?3,'$.filament_color_id'),json_extract(?3,'$.filament_custom_hex'),
                 1,json_extract(?3,'$.quantity_override'),json_extract(?3,'$.quantity_effective'),
                 json_extract(?3,'$.included'),json_extract(?3,'$.notes'),json_extract(?3,'$.github_blob_url'),
                 json_extract(?3,'$.geometry_same'),json_extract(?3,'$.requirement'),
                 json_extract(?3,'$.option_group_id'),json_extract(?3,'$.manifest_source')",
            params![projection as i64, tenant, p.to_string()],
        ).unwrap();
        db.execute(
            "INSERT INTO plan_revision_parts(id,tenant_id,revision_id,projection_part_id,part_key,relative_path,
                 filename,source_layer,status,role_inferred,filament_color_id,filament_custom_hex,
                 quantity_inferred,quantity_override,quantity_effective,included,notes,github_blob_url,
                 geometry_same,requirement,option_group_id,manifest_source)
             SELECT ?1,tenant_id,7,id,match_key,relative_path,filename,source_layer,status,role,
                 filament_color_id,filament_custom_hex,quantity_auto,quantity_override,quantity_effective,
                 included,notes,github_blob_url,geometry_same,requirement,option_group_id,manifest_source
             FROM parts WHERE id=?2",
            params![revision_part as i64, projection as i64],
        ).unwrap();
        let units = golden_parts[i]["print_units"].as_array().unwrap();
        for index in (0..units.len()).rev() {
            let token = format!("ppu_{:032x}", revision_part * 10 + index);
            let name = format!("fixture__{token}");
            db.execute(
                "INSERT INTO required_units VALUES (?1,?2,1,7,?3,?4)",
                params![token, tenant, name, EXPORTED_AT],
            )
            .unwrap();
            db.execute(
                "INSERT INTO plan_revision_required_units VALUES (?1,7,?2,?3,?4)",
                params![tenant, revision_part as i64, index as i64, token],
            )
            .unwrap();
            if units[index] == true {
                db.execute(
                    "INSERT INTO print_progress(tenant_id,part_id,unit_index,completed) VALUES (?1,?2,?3,1)",
                    params![tenant, projection as i64, index as i64],
                ).unwrap();
            }
            mapping.push(json!({"revision_part_id": revision_part, "unit_index": index, "token": token, "object_name": name}));
        }
    }
    mapping.sort_by_key(|row| (row["revision_part_id"].as_i64(), row["unit_index"].as_i64()));
    let digest = format!("{:x}", Sha256::digest(json!({
        "format": "required-unit-map-v1", "revision_id": 7, "expected_unit_count": mapping.len(), "rows": mapping
    }).to_string()));
    db.execute(
        "INSERT INTO plan_revision_required_unit_sets VALUES (7,?1,1,'required-unit-map-v1',?2,?3,?4)",
        params![tenant, mapping.len() as i64, digest, EXPORTED_AT],
    ).unwrap();
    db.execute(
        "UPDATE build_profiles SET accepted_plan_version=1,accepted_plan_revision_id=7 WHERE id=1",
        [],
    )
    .unwrap();
}

#[test]
fn captures_accepted_kit_progress_in_revision_and_required_unit_order() {
    let golden: Value = serde_json::from_str(include_str!(
        "../../../../../fixtures/parity/kit-bundle/kit-bundle.json"
    ))
    .unwrap();
    let expected = |id| {
        let case = golden["accepted_builds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|case| case["id"] == id)
            .unwrap();
        let mut expected: Value = serde_json::from_str(case["kit_json"].as_str().unwrap()).unwrap();
        let name = if id == "no_accepted_basis" {
            "Empty Kit"
        } else {
            "Fixture Kit"
        };
        expected["profile"] = json!({"name":name, "order_number":null});
        expected["layers"] = json!([]);
        expected["sources"] = json!([]);
        expected["kit_manifest"] = json!({
            "name": null, "layers": [], "base_source_id": null, "addon_source_ids": [],
            "selections": {}, "include": [], "exclude": [], "replacements": {},
            "choice_tree": [], "category_links": []
        });
        expected
    };
    let mut accepted = expected("accepted_basis");
    let parts = accepted["parts"].as_array_mut().unwrap();
    // The encoder golden has synthetic quantities the accepted graph cannot store.
    for part in &mut *parts {
        part["quantity_auto"] = json!(1);
    }
    let installation = Installation::create(Fixture::Empty).unwrap();
    let owner = open(&installation);
    let (tenant, token) = register(&owner, "accepted-kit@example.test");
    let (_, other_token) = register(&owner, "other-kit@example.test");
    let db = Connection::open(installation.database_path()).unwrap();
    seed_accepted(&db, &tenant, parts);
    drop(db);
    let running = AtomicBool::new(false);
    let credential = || Credential::Session(Secret::new(token.expose().to_owned()));
    let read = |owner: &WriterOwner, plan, credential| {
        owner.accepted_reads().unwrap().accepted_kit_recipe(
            credential,
            PositiveId::new(plan).unwrap(),
            &running,
            WAIT,
        )
    };
    assert!(matches!(
        read(&owner, 1, Credential::Session(other_token)),
        Err(KitRecipeFailure::MissingPlan)
    ));
    assert!(matches!(
        read(
            &owner,
            1,
            Credential::Session(Secret::new("not-a-session".into()))
        ),
        Err(KitRecipeFailure::Storage(WriterFailure::Auth(_)))
    ));
    assert!(matches!(
        read(&owner, 3, credential()),
        Err(KitRecipeFailure::CompatibilityDirty)
    ));
    let empty = read(&owner, 2, credential()).unwrap();
    assert!(empty.basis.is_none());
    assert_eq!(
        kit_json_text(&encode_accepted(empty, EXPORTED_AT).unwrap()),
        stringify(&expected("no_accepted_basis"), true)
    );
    let capture = read(&owner, 1, credential()).unwrap();
    let basis = capture.basis.as_ref().unwrap();
    assert_eq!((basis.plan_version, basis.revision_id), (1, 7));
    let data = encode_accepted(capture, EXPORTED_AT).unwrap();
    let bytes = stringify(&accepted, true);
    assert_eq!(kit_json_text(&data), bytes);
    let mut archive = zip::ZipArchive::new(Cursor::new(kit_bundle_zip(&data).unwrap())).unwrap();
    assert_eq!(archive.len(), 1);
    let mut member = String::new();
    archive
        .by_name("kit.json")
        .unwrap()
        .read_to_string(&mut member)
        .unwrap();
    assert_eq!(member, bytes);
    owner.shutdown().unwrap();
    let reopened = open(&installation);
    assert_eq!(
        kit_json_text(
            &encode_accepted(read(&reopened, 1, credential()).unwrap(), EXPORTED_AT).unwrap()
        ),
        bytes
    );
    let db = Connection::open(installation.database_path()).unwrap();
    db.execute("UPDATE print_progress SET unit_index=0 WHERE part_id=2", [])
        .unwrap();
    drop(db);
    let updated = encode_accepted(read(&reopened, 1, credential()).unwrap(), EXPORTED_AT).unwrap();
    let updated: Value = serde_json::from_str(kit_json_text(&updated)).unwrap();
    assert_eq!(
        updated["parts"][0]["print_units"],
        json!([true, false, false])
    );

    let mut capture = read(&reopened, 1, credential()).unwrap();
    let part = &mut capture.basis.as_mut().unwrap().parts[0].part;
    part.manifest.option_group_id = Some(OptionGroupId(JsText::from_units(vec![0xdfff])));
    let updated = encode_accepted(capture, EXPORTED_AT).unwrap();
    let mut member = String::new();
    zip::ZipArchive::new(Cursor::new(kit_bundle_zip(&updated).unwrap()))
        .unwrap()
        .by_name("kit.json")
        .unwrap()
        .read_to_string(&mut member)
        .unwrap();
    assert!(member.contains(r#""option_group_id": "\udfff","#));
    reopened.shutdown().unwrap();
    assert_eq!(
        std::fs::read_dir(installation.path().join("exports"))
            .unwrap()
            .count(),
        0
    );
}

fn seed(db: &Connection, owner: &str, other: &str) {
    db.execute(
        "INSERT INTO build_profiles(id,tenant_id,name,order_number)
         VALUES (1,?1,'Fixture Kit','ORDER-7'),(2,?2,'Other Kit',NULL),(3,?1,'Empty Kit',NULL)",
        params![owner, other],
    )
    .unwrap();
    db.execute(
        "INSERT INTO projects(id,tenant_id,name,url,local_path,role,metadata_json,imported_paths)
         VALUES (1,?1,'Frame','https://example.invalid/frame','/private/model-store','base',NULL,'[\"STLs/\"]'),
                (2,?1,'Local','file:///private/kit.zip','/private/extracted','addon','{\"category\":null}',NULL),
                (3,?2,'Other','https://example.invalid/other',NULL,'addon',NULL,NULL)",
        params![owner, other],
    )
    .unwrap();
    db.execute(
        "UPDATE projects SET branch='release',tag='v1',manifest_community_slug='fixture-frame' WHERE id=1",
        [],
    )
    .unwrap();
    db.execute(
        "INSERT INTO profile_layers(tenant_id,profile_id,layer_order,layer_type,project_id)
         VALUES (?1,1,40,'addon',3),(?1,1,10,'base',1),(?1,1,20,'addon',2),
                (?1,1,30,'addon',1),(?1,1,50,'addon',NULL),(?2,1,0,'base',3)",
        params![owner, other],
    )
    .unwrap();
    db.execute(
        "INSERT INTO parts(tenant_id,profile_id,match_key,relative_path,filename,source_layer,
                           role,status,quantity_auto,quantity_override,quantity_effective,
                           included,notes,geometry_same,filament_color_id,filament_custom_hex,
                           requirement,option_group_id,manifest_source,github_blob_url)
         VALUES (?1,1,'base:z','STLs/z.stl','z.stl','base','accent','matched',2,4,4,
                 0,'Saved edit',1,'blue','#123456',?3,'options','community','file:///private/z.stl'),
                (?1,1,'addon:a','a.stl','a.stl','addon','primary','new',1,NULL,1,
                 1,'',NULL,NULL,NULL,NULL,NULL,NULL,NULL),
                (?2,1,'foreign','other.stl','other.stl','base','primary','new',1,NULL,1,
                 1,'',NULL,NULL,NULL,NULL,NULL,NULL,NULL)",
        params![owner, other, "necessary"],
    )
    .unwrap();
    db.execute(
        "INSERT INTO app_settings(tenant_id,key,value) VALUES (?1,'kit_manifest_1',?2)",
        params![
            owner,
            r#"{"name":"Fixture manifest","selections":{"group":"variant"}}"#
        ],
    )
    .unwrap();
}

#[test]
fn captures_only_saved_owned_recipe_and_remains_stable_after_reopen() {
    let installation = Installation::create(Fixture::Empty).unwrap();
    let owner = open(&installation);
    let (tenant, token) = register(&owner, "kit-owner@example.test");
    let (other_tenant, other_token) = register(&owner, "kit-other@example.test");
    let db = Connection::open(installation.database_path()).unwrap();
    seed(&db, &tenant, &other_tenant);
    drop(db);

    let client = owner.accepted_reads().unwrap();
    let running = AtomicBool::new(false);
    let cancelled = AtomicBool::new(true);
    let plan = PositiveId::new(1).unwrap();
    let credential = || Credential::Session(Secret::new(token.expose().to_owned()));
    let read = |build, credential, cancelled| {
        client.editable_kit_recipe(credential, PositiveId::new(build).unwrap(), cancelled, WAIT)
    };
    let recipe = read(1, credential(), &running).unwrap();
    assert!(matches!(
        read(2, credential(), &running),
        Err(KitRecipeFailure::MissingPlan)
    ));
    assert!(matches!(
        read(1, Credential::Session(other_token), &running),
        Err(KitRecipeFailure::MissingPlan)
    ));
    assert!(matches!(
        read(
            1,
            Credential::Session(Secret::new("not-a-session".into())),
            &running
        ),
        Err(KitRecipeFailure::Storage(WriterFailure::Auth(_)))
    ));
    assert!(matches!(
        read(1, credential(), &cancelled),
        Err(KitRecipeFailure::Storage(WriterFailure::Cancelled))
    ));
    let empty = read(3, credential(), &running).unwrap();
    assert!(
        empty.recipe.layers.is_empty() && empty.recipe.sources.is_empty() && empty.parts.is_empty()
    );
    assert_eq!(empty.recipe.manifest, Default::default());
    assert_eq!(
        std::fs::read_dir(installation.path().join("exports"))
            .unwrap()
            .count(),
        0
    );

    owner.shutdown().unwrap();
    let reopened = open(&installation);
    let reopened_recipe = reopened
        .accepted_reads()
        .unwrap()
        .editable_kit_recipe(credential(), plan, &running, WAIT)
        .unwrap();
    assert_eq!(reopened_recipe, recipe);
    let encode = |recipe| {
        build_editable_kit_bundle(&project(recipe).unwrap(), "2026-11-01T12:00:00.000Z").unwrap()
    };
    let data = encode(reopened_recipe);
    assert_eq!(kit_json_text(&data), kit_json_text(&encode(recipe)));
    let bundle: Value = serde_json::from_str(kit_json_text(&data)).unwrap();
    assert_eq!(
        bundle["profile"],
        json!({"name":"Fixture Kit","order_number":"ORDER-7"})
    );
    let frame = json!({"name":"Frame","url":"https://example.invalid/frame","branch":"release",
        "tag":"v1","source_kind":"github","source_type":"git","role":"base","category":"Printer kits",
        "import_rules":["STLs/"],"manifest_community_slug":"fixture-frame"});
    let local = json!({"name":"Local","url":"","branch":"main","source_kind":"github",
        "source_type":"git","role":"addon","category":"unassigned","import_rules":[]});
    assert_eq!(bundle["sources"], json!([frame, local]));
    assert_eq!(
        bundle["layers"],
        json!([
            {"layer_order":10,"layer_type":"base","project":frame},
            {"layer_order":20,"layer_type":"addon","project":local},
            {"layer_order":30,"layer_type":"addon","project":frame},
            {"layer_order":40,"layer_type":"addon","project":null},
            {"layer_order":50,"layer_type":"addon","project":null},
        ])
    );
    assert_eq!(bundle["parts"].as_array().unwrap().len(), 2);
    assert_eq!(bundle["parts"][0]["filename"], "a.stl");
    assert_eq!(
        bundle["parts"][1],
        json!({
            "match_key":"base:z","relative_path":"STLs/z.stl","filename":"z.stl","source_layer":"base",
            "status":"matched","role":"accent","filament_color_id":"blue","filament_custom_hex":"#123456",
            "quantity_auto":2,"quantity_override":4,"quantity_effective":4,"included":false,
            "notes":"Saved edit","geometry_same":true,"requirement":"necessary","option_group_id":"options",
            "manifest_source":"community",
        })
    );
    assert_eq!(bundle["kit_manifest"]["name"], "Fixture manifest");
    assert_eq!(
        bundle["kit_manifest"]["selections"],
        json!({"group":"variant"})
    );
    let mut archive = zip::ZipArchive::new(Cursor::new(kit_bundle_zip(&data).unwrap())).unwrap();
    assert_eq!(archive.len(), 1);
    let mut document = String::new();
    archive
        .by_name("kit.json")
        .unwrap()
        .read_to_string(&mut document)
        .unwrap();
    assert_eq!(document, kit_json_text(&data));
    assert!(!document.contains("/private/"));

    let db = Connection::open(installation.database_path()).unwrap();
    db.execute(
        "UPDATE parts SET requirement=?1 WHERE tenant_id=?2 AND filename='z.stl'",
        params![
            JsText::from_units(vec![0xd800]).sqlite_value().unwrap(),
            tenant
        ],
    )
    .unwrap();
    let non_scalar = reopened
        .accepted_reads()
        .unwrap()
        .editable_kit_recipe(credential(), plan, &running, WAIT)
        .unwrap();
    assert_eq!(
        non_scalar.parts[1]
            .manifest
            .requirement
            .as_ref()
            .unwrap()
            .units(),
        [0xd800]
    );
    assert!(kit_json_text(&encode(non_scalar)).contains(r#""requirement": "\ud800","#));
    reopened.shutdown().unwrap();
}

#[test]
fn durable_kit_job_publishes_both_modes_and_recovers_uncommitted_files() {
    let installation = Installation::create(Fixture::Empty).unwrap();
    let owner = open(&installation);
    let (tenant, token) = register(&owner, "durable-kit@example.test");
    let (_, outsider) = register(&owner, "durable-kit-outsider@example.test");
    let golden: Value = serde_json::from_str(include_str!(
        "../../../../../fixtures/parity/kit-bundle/kit-bundle.json"
    ))
    .unwrap();
    let mut document: Value =
        serde_json::from_str(golden["accepted_builds"][0]["kit_json"].as_str().unwrap()).unwrap();
    let parts = document["parts"].as_array_mut().unwrap();
    for part in &mut *parts {
        part["quantity_auto"] = json!(1);
    }
    let db = Connection::open(installation.database_path()).unwrap();
    seed_accepted(&db, &tenant, parts);
    drop(db);
    let policy = AuthPolicy {
        registration: RegistrationPolicy::Open,
        session_tenant: SessionTenantPolicy::AccountTenant,
        first_user: FirstUserTenant::NewUser,
    };
    let running = AtomicBool::new(false);
    let gate = DesktopRebuild::from_value(Some("1"));
    assert!(
        KitBundleWorker::new(DesktopRebuild::default(), &owner, policy)
            .unwrap()
            .is_none()
    );
    let worker = KitBundleWorker::new(gate, &owner, policy).unwrap().unwrap();
    let credential = || JobCredential::Session(Secret::new(token.expose().to_owned()));
    let enqueue = |owner: &WriterOwner, key: &str, profile_id, include_print_progress| {
        let JobOutcome::Job(job, _) = owner
            .jobs(policy)
            .unwrap()
            .submit(
                credential(),
                UserOperation::Enqueue {
                    key: key.into(),
                    payload_version: 1,
                    payload: Payload::ExportKitBundle {
                        profile_id,
                        include_print_progress,
                    },
                },
                &running,
                WAIT,
            )
            .unwrap()
            .receive()
            .unwrap()
        else {
            panic!("expected durable job")
        };
        job.job_id
    };
    let accepted = enqueue(&owner, "accepted", 1, true);
    let attempt = worker.claim(&running, WAIT).unwrap().unwrap();
    assert_eq!(attempt.job.job_id, accepted);
    let accepted_result = worker.run(attempt, &running, WAIT).unwrap();
    assert_eq!(accepted_result.plan_version, Some(1));
    assert_eq!(accepted_result.revision_id, Some(7));
    assert_eq!(
        accepted_result.download_url,
        Some(format!(
            "/exports/kit-bundles/{accepted}.print-partner-kit.zip"
        ))
    );
    let published = installation.path().join(&accepted_result.path);
    let before = fs::read(&published).unwrap();
    let read_member = |bytes| {
        let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
        assert_eq!(zip.len(), 1);
        let mut member = String::new();
        zip.by_name("kit.json")
            .unwrap()
            .read_to_string(&mut member)
            .unwrap();
        member
    };
    let read_kit = |bytes| serde_json::from_str::<Value>(&read_member(bytes)).unwrap();
    assert_eq!(read_kit(before.clone())["parts"], document["parts"]);

    let editable = enqueue(&owner, "editable", 1, false);
    let interrupted = worker.claim(&running, WAIT).unwrap().unwrap();
    assert_eq!(interrupted.job.job_id, editable);
    let exports = published.parent().unwrap();
    let pending = exports.join(format!(".{editable}.pending"));
    let orphan = exports.join(format!("{editable}.print-partner-kit.zip"));
    fs::write(&pending, b"partial write").unwrap();
    fs::write(&orphan, b"renamed before SQLite commit").unwrap();
    owner.shutdown().unwrap();

    let owner = open(&installation);
    assert!(!pending.exists() && !orphan.exists());
    assert_eq!(fs::read(&published).unwrap(), before);
    let jobs = owner.jobs(policy).unwrap();
    let snapshot = jobs
        .read_public(credential(), accepted.clone(), &running, WAIT)
        .unwrap();
    let Some(CompletedResult::KitBundle(result)) = snapshot.result else {
        panic!("expected persisted typed kit result");
    };
    assert_eq!(result.path, accepted_result.path);
    assert_eq!(result.download_url, accepted_result.download_url);
    assert!(
        jobs.read_public(JobCredential::Session(outsider), accepted, &running, WAIT)
            .is_err()
    );
    let worker = KitBundleWorker::new(gate, &owner, policy).unwrap().unwrap();
    let run = |job: &str| {
        let attempt = worker.claim(&running, WAIT).unwrap().unwrap();
        assert_eq!(attempt.job.job_id, job);
        worker.run(attempt, &running, WAIT)
    };
    let result = run(&editable).unwrap();
    assert!(result.plan_version.is_none() && result.revision_id.is_none());
    let editable_kit = read_kit(fs::read(installation.path().join(result.path)).unwrap());
    let editable_parts = editable_kit["parts"].as_array().unwrap();
    assert!(!editable_parts.is_empty());
    assert!(
        editable_parts
            .iter()
            .all(|part| part.get("print_units").is_none())
    );

    let empty = enqueue(&owner, "no-accepted-basis", 2, true);
    let result = run(&empty).unwrap();
    assert!(result.plan_version.is_none() && result.revision_id.is_none());
    assert_eq!(
        read_kit(fs::read(installation.path().join(result.path)).unwrap())["parts"],
        json!([])
    );

    let failed = enqueue(&owner, "publication-failure", 1, false);
    let blocked = exports.join(format!("{failed}.print-partner-kit.zip"));
    fs::write(&blocked, b"existing file").unwrap();
    assert!(run(&failed).is_err());
    assert_eq!(fs::read(&blocked).unwrap(), b"existing file");
    assert!(!exports.join(format!(".{failed}.pending")).exists());
    fs::remove_file(blocked).unwrap();
    let snapshot = jobs
        .read_public(credential(), failed, &running, WAIT)
        .unwrap();
    assert_eq!(snapshot.status, "error");
    assert!(snapshot.result.is_none());

    let db = Connection::open(installation.database_path()).unwrap();
    db.execute(
        "INSERT INTO app_settings(tenant_id,key,value) VALUES (?1,'kit_manifest_1',?2)",
        params![tenant, r#"{"name":"\ud800","choice_tree":[{"\udfff":["\ud800","\ud83d\ude80","\\ud800","{,\":}"]}]}"#],
    )
    .unwrap();
    drop(db);
    let node_manifest_fragment = r#"    "choice_tree": [
      {
        "\udfff": [
          "\ud800",
          "🚀",
          "\\ud800",
          "{,\":}"
        ]
      }
    ],"#;
    for mode in [true, false] {
        if !mode {
            let db = Connection::open(installation.database_path()).unwrap();
            db.execute(
                "UPDATE parts SET requirement=?1 WHERE tenant_id=?2",
                params![
                    JsText::from_units(vec![0xd800]).sqlite_value().unwrap(),
                    tenant,
                ],
            )
            .unwrap();
        }
        let job = enqueue(
            &owner,
            if mode {
                "accepted-utf16"
            } else {
                "editable-utf16"
            },
            1,
            mode,
        );
        let result = run(&job).unwrap();
        let member = read_member(fs::read(installation.path().join(result.path)).unwrap());
        assert!(member.contains(r#""name": "\ud800","#), "{member}");
        assert!(member.contains(node_manifest_fragment), "{member}");
        assert_eq!(member.contains(r#""requirement": "\ud800","#), !mode);
        assert_eq!(member.contains(r#""print_units":"#), mode);
        assert!(!member.contains('\u{fffd}'));
        assert_eq!(
            jobs.read_public(credential(), job, &running, WAIT)
                .unwrap()
                .status,
            "done"
        );
    }
    assert_eq!(fs::read_dir(exports).unwrap().count(), 5);
    assert!(worker.claim(&running, WAIT).unwrap().is_none());
    owner.shutdown().unwrap();
}
