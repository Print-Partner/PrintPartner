use printpartner_next::{command::*, domain::*, error::*, storage::*};
use serde_json::{Value, json};
use tempfile::TempDir;

fn request(s: &Store, id: &str, v: Value) -> Request {
    Request {
        base: s.read().version,
        request: id.into(),
        command: serde_json::from_value(v).unwrap(),
    }
}
fn change(s: &mut Store, id: &str, v: Value) -> Result<History> {
    s.commit(request(s, id, v), "maker", &Blobs::new())
}
fn do_it(s: &mut Store, id: &str, v: Value) {
    change(s, id, v).unwrap();
}
fn check(op: Value) -> Value {
    json!({"op":"check","build":"clips","change":op})
}
fn start() -> (TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Store::open(dir.path()).unwrap();
    let mut data = Blobs::new();
    let bytes=b"solid t\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 4 0 0\nvertex 0 4 1\nendloop\nendfacet\nendsolid t\n";
    let digest = hash(bytes);
    data.insert(digest.clone(), bytes.to_vec());
    let source = json!({"op":"publish","name":"Clips","source":null,"category":"test","repository":"","pin":"","reference":"v1","files":[{"path":"clip.stl","bytes":bytes.len(),"kind":"stl","hash":digest,"dimensions":[4,4,1]}]});
    s.commit(request(&s, "base", source), "maker", &data)
        .unwrap();
    do_it(
        &mut s,
        "clips",
        json!({"op":"create","plan":{"name":"Example","layers":[{"role":"base","source":"base","version":"base"}],"parts":[{"key":"p","name":"Clip","slot":"clip","path":"clip.stl","source":"base","hash":digest,"quantity":4,"color":"#fefefe","material":"PLA","grams":30.0}]}}),
    );
    do_it(&mut s, "first", json!({"op":"accept","build":"clips"}));
    (dir, s)
}
fn batches(s: &mut Store) {
    do_it(
        s,
        "a",
        check(json!({"kind":"batch","name":"A","ids":["first.u1","first.u2","first.u3"]})),
    );
    do_it(
        s,
        "b",
        check(json!({"kind":"batch","name":"B","ids":["first.u4"]})),
    );
}
#[test]
fn split_then_inspect_out_of_order_restart_undo() {
    let (dir, mut s) = start();
    batches(&mut s);
    do_it(
        &mut s,
        "small",
        check(json!({"kind":"inspect","batch":"b","good":["first.u4"],"retry":[]})),
    );
    let msg = request(
        &s,
        "two",
        check(json!({"kind":"inspect","batch":"a","good":["first.u1","first.u2"],"retry":[]})),
    );
    let result = s.commit(msg.clone(), "maker", &Blobs::new()).unwrap();
    assert_eq!(s.read().builds["clips"].summary(), (3, 4));
    assert!(Store::open(dir.path()).is_err());
    drop(s);
    let mut s = Store::open(dir.path()).unwrap();
    assert_eq!(
        result.at,
        s.commit(msg.clone(), "maker", &Blobs::new()).unwrap().at
    );
    let mut old = msg.clone();
    old.request = "other".into();
    assert!(matches!(
        s.commit(old, "maker", &Blobs::new()),
        Err(Error::Conflict(_))
    ));
    assert!(
        change(
            &mut s,
            "two",
            check(json!({"kind":"fit","ids":["first.u1"]}))
        )
        .is_err()
    );
    do_it(&mut s, "back", check(json!({"kind":"undo","burst":"two"})));
    drop(s);
    let s = Store::open(dir.path()).unwrap();
    let state = s.read();
    let b = &state.builds["clips"];
    assert_eq!(b.summary(), (1, 4));
    assert_eq!(b.piece("first.u4").unwrap().mark, Mark::Verified);
    assert_eq!(
        b.revisions[0].ids,
        ["first.u1", "first.u2", "first.u3", "first.u4"]
    );
}
#[test]
fn unknown_batch_credit_moves_once_and_undo_reconciles() {
    let (dir, mut s) = start();
    batches(&mut s);
    do_it(
        &mut s,
        "c",
        check(json!({"kind":"outside","part":"p","count":1})),
    );
    let mut groups = s.read().builds["clips"].batches.clone();
    groups.reverse();
    do_it(
        &mut s,
        "order",
        check(json!({"kind":"arrange","batches":groups})),
    );
    drop(s);
    let mut s = Store::open(dir.path()).unwrap();
    assert!(s.read().builds["clips"].pieces[0].pending);
    do_it(
        &mut s,
        "pick",
        check(json!({"kind":"attribute","unit":"first.u1","batch":"b"})),
    );
    let state = s.read();
    let b = &state.builds["clips"];
    assert_eq!(b.summary(), (1, 4));
    assert_eq!(b.batches[0].ids, ["first.u1"]);
    assert_eq!(b.batches[1].ids, ["first.u4", "first.u2", "first.u3"]);
    do_it(&mut s, "back", check(json!({"kind":"undo","burst":"c"})));
    assert_eq!(s.read().builds["clips"].summary(), (0, 4));
}
#[test]
fn changed_plan_cannot_retire_fitted_or_unconfirmed_copies() {
    let (_dir, mut s) = start();
    do_it(
        &mut s,
        "all",
        check(json!({"kind":"outside","part":"p","count":4})),
    );
    do_it(
        &mut s,
        "fit",
        check(json!({"kind":"fit","ids":["first.u4"]})),
    );
    let mut p = s.read().builds["clips"].accepted().unwrap().clone();
    p.parts[0].quantity = 1;
    do_it(
        &mut s,
        "reduce",
        json!({"op":"draft","build":"clips","plan":p}),
    );
    assert!(change(&mut s, "accept", json!({"op":"accept","build":"clips"})).is_err());
    let before = s.read();
    let diff = before.preview("clips", &p, &Map::new(), "accept").unwrap();
    assert_eq!(diff.affected, ["first.u1", "first.u2", "first.u3"]);
    do_it(
        &mut s,
        "accept",
        json!({"op":"accept","build":"clips","ack":diff.affected}),
    );
    let state = s.read();
    let b = &state.builds["clips"];
    assert_eq!(b.summary(), (1, 1));
    assert_eq!(b.pieces[0].id, "first.u4");
    assert_eq!(b.pieces[0].mark, Mark::Fitted);
    assert_eq!(b.revisions.len(), 2);
    assert_eq!(b.revisions[0].plan.parts[0].quantity, 4);
}
#[test]
fn quick_editor_never_publishes_unrelated_changes_or_duplicates() {
    let (_dir, mut s) = start();
    let header = json!({"op":"header","build":"clips","name":"First order","order":{"number":"0012","customer":"Example","due":"2027-01-10","request":"Blue"}});
    assert!(change(&mut s, "ed", header.clone()).is_err());
    do_it(
        &mut s,
        "orders",
        json!({"op":"settings","settings":{"orders":true}}),
    );
    do_it(&mut s, "ed", header.clone());
    assert_eq!(s.read().builds["clips"].accepted().unwrap().name, "Example");
    assert!(change(&mut s, "again", header.clone()).is_err());
    do_it(&mut s, "commit", json!({"op":"accept","build":"clips"}));
    do_it(
        &mut s,
        "copy",
        json!({"op":"duplicate","build":"clips","name":"No customer"}),
    );
    let mut duplicate = s.read().builds["copy"].working().unwrap().clone();
    assert_eq!(duplicate.order, Order::default());
    duplicate.order.number = " 0012 ".into();
    do_it(
        &mut s,
        "overwrite",
        json!({"op":"draft","build":"copy","plan":duplicate}),
    );
    assert!(change(&mut s, "no", json!({"op":"accept","build":"copy"})).is_err());
    assert_eq!(s.read().builds["copy"].revisions.len(), 0);
    do_it(
        &mut s,
        "off",
        json!({"op":"settings","settings":{"orders":false}}),
    );
    do_it(
        &mut s,
        "rename",
        json!({"op":"header","build":"clips","name":"Renamed"}),
    );
    assert_eq!(
        s.read().builds["clips"].working().unwrap().order.number,
        "0012"
    );
}

#[test]
fn same_color_two_materials_and_pinned_shortfall() {
    let (_dir, mut s) = start();
    for (name, grams, mat) in [
        ("red", 40., "PLA"),
        ("blue", 100., "PLA"),
        ("green", 200., "ABS"),
    ] {
        do_it(
            &mut s,
            name,
            json!({"op":"stock","change":{"kind":"spool","spool":{"label":name,"grams":grams,"color":"#fefefe","material":mat}}}),
        );
    }
    let mut p = s.read().builds["clips"].accepted().unwrap().clone();
    p.parts[0].spool = Some("red".into());
    do_it(&mut s, "d", json!({"op":"draft","build":"clips","plan":p}));
    do_it(&mut s, "next", json!({"op":"accept","build":"clips"}));
    let state = s.read();
    let b = &state.builds["clips"];
    let e = state.estimate(b.accepted().unwrap(), &b.pieces);
    let n = &e.pinned["red"];
    assert_eq!(
        (n.grams, n.stock, n.total, n.short),
        (120., Some(40.), Some(140.), Some(80.))
    );
    p.parts[0].grams = None;
    let unknown = state.estimate(&p, &b.pieces);
    assert_eq!(unknown.pinned["red"].short, None);
    assert_eq!(unknown.unknown_weights, 4);
    let consumption = json!({"op":"stock","change":{"kind":"consume","spool":"red","grams":10.,"receipt":"side-1"}});
    do_it(&mut s, "used", consumption.clone());
    assert!(change(&mut s, "repeat", consumption).is_err());
    assert_eq!(s.read().stock.spools["red"].grams, Some(30.));
}
#[test]
fn physical_and_reserved_stock_are_separate() {
    let (dir, mut s) = start();
    do_it(
        &mut s,
        "bolt",
        json!({"op":"stock","change":{"kind":"hardware","item":{"name":"Bolt","specification":"M3","unit":"ea","on_hand":10}}}),
    );
    let mut p = s.read().builds["clips"].accepted().unwrap().clone();
    p.hardware.insert(
        "bolt".into(),
        Requirement {
            required: 10,
            expected: 6,
        },
    );
    do_it(&mut s, "d", json!({"op":"draft","build":"clips","plan":p}));
    do_it(&mut s, "next", json!({"op":"accept","build":"clips"}));
    do_it(
        &mut s,
        "other",
        json!({"op":"duplicate","build":"clips","name":"Other"}),
    );
    do_it(&mut s, "other-v", json!({"op":"accept","build":"other"}));
    let change_stock = |mode: &str, amount: u32, build: &str| json!({"op":"stock","change":{"kind":"adjust","item":"bolt","mode":mode,"amount":amount,"build":build}});
    for (k, n) in [("kit", 4), ("reserve", 6), ("order", 2)] {
        do_it(&mut s, k, change_stock(k, n, "clips"));
    }
    assert!(change(&mut s, "race", change_stock("reserve", 5, "other")).is_err());
    assert_eq!(s.read().reserved("bolt"), 6);
    do_it(&mut s, "free", change_stock("release", 3, "clips"));
    do_it(&mut s, "use", change_stock("use_shared", 2, "clips"));
    do_it(&mut s, "install", change_stock("install", 2, "clips"));
    do_it(
        &mut s,
        "arc",
        json!({"op":"archive","builds":["clips"],"archived":true}),
    );
    drop(s);
    let mut s = Store::open(dir.path()).unwrap();
    let state = s.read();
    let v = &state.builds["clips"].supply["bolt"];
    assert_eq!(
        (
            v.reserved,
            v.used_shared,
            v.installed,
            v.received,
            v.ordered
        ),
        (1, 2, 2, 4, 2)
    );
    assert_eq!(
        (state.stock.items["bolt"].on_hand, state.reserved("bolt")),
        (8, 1)
    );
    do_it(&mut s, "return", change_stock("release", 1, "clips"));
    assert_eq!(
        (
            s.read().stock.items["bolt"].on_hand,
            s.read().reserved("bolt")
        ),
        (8, 0)
    );
}
#[test]
fn presets_are_selective_independent_and_private() {
    let (dir, mut s) = start();
    do_it(
        &mut s,
        "orders",
        json!({"op":"settings","settings":{"orders":true}}),
    );
    let mut p = s.read().builds["clips"].accepted().unwrap().clone();
    p.order.customer = "Private".into();
    p.brief = "Private request".into();
    p.size = "300".into();
    do_it(&mut s, "d", json!({"op":"draft","build":"clips","plan":p}));
    for (k, color, material) in [
        ("neither", false, false),
        ("both", true, true),
        ("color", true, false),
        ("material", false, true),
    ] {
        do_it(
            &mut s,
            k,
            json!({"op":"save_preset","build":"clips","name":k,"includes":{"size":true,"choices":true,"colors":color,"materials":material}}),
        );
        let saved = &s.read().presets[k];
        assert!(!serde_json::to_string(saved).unwrap().contains("Private"));
        let mut target = p.clone();
        target.parts[0].material = "PETG".into();
        target.parts[0].color = "#eeeeee".into();
        target.parts[0].quantity = 2;
        let result = s.read().use_preset(k, target).unwrap();
        assert_eq!(
            result.parts[0].color,
            if color { "#fefefe" } else { "#eeeeee" }
        );
        assert_eq!(
            result.parts[0].material,
            if material { "PLA" } else { "PETG" }
        );
        assert_eq!(result.parts[0].quantity, 2);
    }
    do_it(
        &mut s,
        "edit",
        json!({"op":"save_preset","build":"clips","preset":"color","name":"Edited","includes":{"quantities":true}}),
    );
    drop(s);
    let s = Store::open(dir.path()).unwrap();
    assert_eq!(s.read().presets["color"].name, "Edited");
    assert_eq!(s.read().presets["both"].plan.parts[0].color, "#fefefe");
}

#[test]
fn backup_reopens_away_from_the_original_store_and_refuses_damage() {
    use printpartner_next::files::{SOURCE_LIMIT, archive, unpack};
    let (dir, mut original) = start();
    batches(&mut original);
    do_it(
        &mut original,
        "mixed",
        check(
            json!({"kind":"inspect","batch":"a","good":["first.u2","first.u3"],"retry":["first.u1"]}),
        ),
    );
    let full = original.export_backup(true).unwrap();
    let lean = original.export_backup(false).unwrap();
    let old = original.read();
    let expected = serde_json::to_value(&*old).unwrap();
    let digest = old.sources["base"].versions[0].files[0].hash.clone();
    let mesh = original.file(&digest).unwrap();
    assert!(original.restore(&full, &hash(&full)).is_err());
    drop(original);
    drop(dir);
    let dest = tempfile::tempdir().unwrap();
    let mut store = Store::open(dest.path()).unwrap();
    let report = store.preflight(&full).unwrap();
    assert_eq!(
        (report.events, report.builds, report.files, report.bytes),
        (6, 1, 1, mesh.len() as u64)
    );
    assert_eq!(
        store.preflight(&lean).unwrap().missing,
        std::slice::from_ref(&digest)
    );
    let mut bad = unpack(&full, SOURCE_LIMIT).unwrap();
    let loc = format!("models/{digest}");
    let mut bytes = bad.remove(&loc).unwrap();
    assert!(store.preflight(&archive(bad.clone()).unwrap()).is_err());
    bytes[0] ^= 1;
    bad.insert(loc, bytes);
    assert!(store.preflight(&archive(bad).unwrap()).is_err());
    assert!(store.restore(&full, "another").is_err());
    assert_eq!(store.read().version, 0);
    store.restore(&full, &report.digest).unwrap();
    drop(store);
    let actual = Store::open(dest.path()).unwrap();
    assert_eq!(serde_json::to_value(&*actual.read()).unwrap(), expected);
    assert_eq!(actual.file(&digest).unwrap(), mesh);
    assert!(actual.preflight(&lean).unwrap().missing.is_empty());
}

#[test]
fn source_folder_and_zip_preserve_binary_and_ascii_meshes() {
    use printpartner_next::files::*;
    let mut binary = vec![0u8; 84];
    binary[80] = 1;
    binary.extend([0; 12]);
    for v in [0f32, 0., 0., 4., 0., 1., 0., 4., 0.] {
        binary.extend(v.to_le_bytes())
    }
    binary.extend([0; 2]);
    let mut parts = Blobs::new();
    parts.insert("frame/corner.stl".into(), binary.clone());
    let (a, m) = catalog(unpack(&archive(parts).unwrap(), SOURCE_LIMIT).unwrap()).unwrap();
    assert_eq!(a[0].dimensions, Some([4., 4., 1.]));
    assert_eq!(m[&a[0].hash], binary);
    assert!(path_ok("../x").is_err());
    binary.pop();
    assert!(inspect("bad.stl", &binary).is_err());
}

#[test]
fn kit_layout_has_no_credit_or_reservations_and_keeps_expected_separate() {
    let (_dir, mut s) = start();
    batches(&mut s);
    do_it(
        &mut s,
        "step",
        json!({"op":"steps","build":"clips","steps":[{"id":"rails","name":"Rails","parts":["p"]}]}),
    );
    do_it(
        &mut s,
        "ok",
        check(json!({"kind":"inspect","batch":"b","good":["first.u4"],"retry":[]})),
    );
    do_it(
        &mut s,
        "bolt",
        json!({"op":"stock","change":{"kind":"hardware","item":{"name":"M3","specification":"12","unit":"pcs","on_hand":10}}}),
    );
    let mut p = s.read().builds["clips"].accepted().unwrap().clone();
    p.hardware.insert(
        "bolt".into(),
        Requirement {
            required: 10,
            expected: 6,
        },
    );
    do_it(&mut s, "a1", json!({"op":"draft","build":"clips","plan":p}));
    do_it(&mut s, "a2", json!({"op":"accept","build":"clips"}));
    do_it(
        &mut s,
        "hold",
        json!({"op":"stock","change":{"kind":"adjust","item":"bolt","mode":"reserve","amount":3,"build":"clips"}}),
    );
    do_it(
        &mut s,
        "template",
        json!({"op":"save_preset","build":"clips","name":"Repeated kit","includes":{"quantities":true,"choices":true,"batches":true,"steps":true,"hardware":true}}),
    );
    for k in ["one", "two"] {
        do_it(
            &mut s,
            k,
            json!({"op":"create","plan":{"name":k},"preset":"template"}),
        );
        do_it(
            &mut s,
            &format!("accept_{k}"),
            json!({"op":"accept","build":k}),
        );
        let st = s.read();
        let b = &st.builds[k];
        assert_eq!(b.steps[0].parts, ["p"]);
        assert_eq!(b.batches[0].ids.len(), 3);
        assert_eq!(b.batches[1].ids, [format!("accept_{k}.u4")]);
        assert_eq!(b.summary(), (0, 4));
        assert!(b.supply.is_empty());
        assert_eq!(
            b.accepted().unwrap().hardware["bolt"],
            Requirement {
                required: 10,
                expected: 0
            }
        );
    }
    assert_eq!(s.read().reserved("bolt"), 3)
}

#[test]
fn plate_placement_is_atomic_and_all_exports_agree() {
    use printpartner_next::{
        exports::*,
        files::{catalog, unpack},
    };
    let (dir, mut s) = start();
    let layout = |v: Value| json!({"op":"layout","build":"clips","change":v});
    let arrange = json!({"kind":"arrange","bed":{"name":"Desk","width":22,"depth":13,"margin":2}});
    do_it(&mut s, "lay", layout(arrange.clone()));
    let prod = &s.read().builds["clips"].production;
    assert_eq!(prod.plates.len(), 2);
    let plate = &prod.plates[0];
    let move_to = |x| {
        layout(
            json!({"kind":"position","plate":plate.id,"item":{"unit":"first.u1","x":x,"y":3.0,"angle":90,"pinned":true}}),
        )
    };
    assert!(change(&mut s, "touch", move_to(5.)).is_err());
    assert!(change(&mut s, "offbed", move_to(-1.)).is_err());
    assert_eq!(s.read().builds["clips"].production.plates, prod.plates);
    do_it(&mut s, "pin", move_to(2.));
    do_it(&mut s, "again", layout(arrange));
    let packed = &s.read().builds["clips"].production.plates;
    let anchor = packed[0]
        .items
        .iter()
        .find(|a| a.unit == "first.u1")
        .unwrap();
    assert!(anchor.pinned);
    assert_eq!((anchor.x, anchor.y, anchor.angle), (2., 3., 90));
    let options = Options {
        version: s.read().version,
        plate: Some(plate.id.clone()),
        ..Options::default()
    };
    let blobs = collect(&s, "clips", &options, "plates").unwrap();
    let output = |s: &Store, kind| {
        generate(&s.read().builds["clips"], &options, kind, &blobs)
            .unwrap()
            .bytes
    };
    let raw = output(&s, "plate");
    let bundle = unpack(&output(&s, "plates"), 1_000_000).unwrap();
    assert_eq!(bundle["plates/0001.3mf"], raw);
    let archive = unpack(&raw, 1_000_000).unwrap();
    assert_eq!(output(&s, "plate-model"), archive["3D/3dmodel.model"]);
    let xml = std::str::from_utf8(&archive["3D/3dmodel.model"]).unwrap();
    let doc = roxmltree::Document::parse(xml).unwrap();
    let object = doc
        .descendants()
        .find(|node| {
            node.has_tag_name("object") && node.attribute("partnumber") == Some("first.u1")
        })
        .unwrap();
    let mut minimum = [f64::MAX; 3];
    for point in object.descendants().filter(|n| n.has_tag_name("vertex")) {
        for (i, axis) in ["x", "y", "z"].iter().enumerate() {
            minimum[i] = minimum[i].min(point.attribute(*axis).unwrap().parse().unwrap())
        }
    }
    assert_eq!(minimum, [2., 3., 0.]);
    let (models, _) = catalog(Blobs::from([("example.3mf".into(), raw.clone())])).unwrap();
    assert_eq!(
        models.iter().filter(|f| f.kind == "stl").count(),
        packed[0].items.len()
    );
    assert_eq!(
        String::from_utf8(output(&s, "csv"))
            .unwrap()
            .lines()
            .count(),
        5
    );
    let excel = unpack(&output(&s, "xlsx"), 1_000_000).unwrap();
    let sheet = roxmltree::Document::parse(
        std::str::from_utf8(&excel["xl/worksheets/sheet1.xml"]).unwrap(),
    )
    .unwrap();
    assert_eq!(
        sheet
            .descendants()
            .filter(|n| n.tag_name().name() == "row")
            .count(),
        5
    );
    let pack = unpack(&output(&s, "stl"), 1_000_000).unwrap();
    assert_eq!(pack.len(), 5);
    assert_eq!(pack["manifest.json"], output(&s, "manifest"));
    let manifest: Value = serde_json::from_slice(&pack["manifest.json"]).unwrap();
    let units = manifest["units"].as_array().unwrap();
    assert_eq!(units.len(), 4);
    for (i, row) in units.iter().enumerate() {
        let expected_id = format!("first.u{}", i + 1);
        assert_eq!(row["unit"], expected_id);
        let path = row["path"].as_str().unwrap();
        assert!(path.ends_with(&format!("__{expected_id}.stl")));
        assert_eq!(pack[path], blobs[row["sha256"].as_str().unwrap()]);
    }
    let html = String::from_utf8(output(&s, "checklist")).unwrap();
    assert_eq!(html.matches("type=\"checkbox\"").count(), 4);
    assert!(html.contains("data:image/png;base64,"));
    drop(s);
    let mut s = Store::open(dir.path()).unwrap();
    assert_eq!(output(&s, "plate"), raw);
    do_it(
        &mut s,
        "restore",
        layout(json!({"kind":"restore","revision":"lay"})),
    );
    assert_eq!(s.read().builds["clips"].production.plates, prod.plates);
    do_it(
        &mut s,
        "check",
        check(
            json!({"kind":"inspect","good":["first.u1","first.u3","first.u4"],"retry":["first.u2"]}),
        ),
    );
    let selection = Options {
        version: s.read().version,
        remaining: true,
        ..Options::default()
    };
    let package = generate(&s.read().builds["clips"], &selection, "stl", &blobs).unwrap();
    let files = unpack(&package.bytes, 1_000_000).unwrap();
    assert_eq!(files.len(), 2);
    assert!(files.keys().any(|k| k.ends_with("__first.u2.stl")));
    assert_eq!(s.read().builds["clips"].summary(), (3, 4))
}
#[test]
fn reviewed_bom_does_not_create_receipts_or_duplicate_stock() {
    use printpartner_next::stock::read_bom;
    let (_dir, mut s) = start();
    let input = b"Item,Size,Qty\nM3,10mm,10\nM3,12mm,8\n";
    let lines = read_bom(input).unwrap();
    for id in ["load1", "load2"] {
        do_it(
            &mut s,
            id,
            json!({"op":"bom","build":"clips","lines":lines}),
        )
    }
    assert_eq!(s.read().stock.items.len(), 2);
    do_it(&mut s, "accept_bom", json!({"op":"accept","build":"clips"}));
    do_it(
        &mut s,
        "receipt",
        json!({"op":"stock","change":{"kind":"adjust","build":"clips","item":"load1.i1","mode":"kit","amount":4}}),
    );
    let lines = read_bom(b"Item,Size,Qty\nM3,10mm,14\n").unwrap();
    do_it(
        &mut s,
        "update",
        json!({"op":"bom","build":"clips","lines":lines}),
    );
    let st = s.read();
    let b = &st.builds["clips"];
    assert_eq!(b.supply["load1.i1"].received, 4);
    assert_eq!(st.stock.items["load1.i1"].on_hand, 0);
    assert_eq!(b.working().unwrap().hardware["load1.i1"].required, 14);
    assert_eq!(b.working().unwrap().hardware["load1.i2"].required, 8)
}

#[tokio::test]
async fn assistant_rename_respects_settings_and_restores_after_restart() {
    use printpartner_next::{
        auth::Access,
        web::{Host, router},
    };
    let (_dir, s) = start();
    let api_key = s.issue("test", Access::Assistant).unwrap();
    let owner = s.issue("owner", Access::Owner).unwrap();
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", tcp.local_addr().unwrap());
    let host = Host::new(s, url.clone());
    let server = router(host.clone());
    let service = tokio::spawn(async move { axum::serve(tcp, server).await.unwrap() });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let rpc = |name: &str, args: Value| {
        client.post(format!("{url}/mcp")).json(&json!({"jsonrpc":"2.0","method":"tools/call","params":{"name":name,"arguments":args},"id":1}))
    };
    for r in [
        rpc("list_plans", json!({})),
        rpc("list_plans", json!({})).bearer_auth(&owner),
    ] {
        assert_eq!(r.send().await.unwrap().status(), 401)
    }
    let call = |name: &str, args: Value| {
        let req = rpc(name, args).bearer_auth(&api_key);
        async move {
            let raw = req.send().await.unwrap().json::<Value>().await.unwrap();
            assert_eq!(raw["result"]["isError"], false);
            raw["result"]["structuredContent"]["result"].clone()
        }
    };
    let list = call("list_plans", json!({})).await;
    assert!(list[0].get("order_ref").is_none());
    let proposed = call(
        "propose_rename_plan",
        json!({"build":"clips","name":"New name"}),
    )
    .await;
    let id = &proposed["request"]["request"];
    assert_eq!(host.store().unwrap().read().version, 3);
    let args = json!({"proposal":id,"confirm":true});
    let result = call("confirm_apply", args.clone()).await;
    assert_eq!(result, call("confirm_apply", args).await);
    {
        let mut db = host.store().unwrap();
        assert_eq!(
            db.read().builds["clips"].accepted().unwrap().name,
            "Example"
        );
        assert_eq!(
            db.read().builds["clips"].working().unwrap().name,
            "New name"
        );
        do_it(&mut db, "accepted", json!({"op":"accept","build":"clips"}));
        do_it(
            &mut db,
            "orders",
            json!({"op":"settings","settings":{"orders":true}}),
        );
        do_it(
            &mut db,
            "header",
            json!({"op":"header","build":"clips","name":"New name","order":{"customer":"Test","number":"00023","request":"Other"}}),
        );
        do_it(&mut db, "orderok", json!({"op":"accept","build":"clips"}));
    }
    let row = &call("list_plans", json!({})).await[0];
    assert_eq!(row["order_ref"], "00023");
    assert_eq!(row["customer"], "Test");
    assert_eq!(row["name"], "New name");
    assert!(row["created_at"].is_i64());
    service.abort();
    let _ = service.await;
    drop(host);
    let reopened = Store::open(_dir.path()).unwrap();
    assert_eq!(
        reopened.read().builds["clips"]
            .accepted()
            .unwrap()
            .order
            .number,
        "00023"
    )
}

#[test]
fn offline_exchange_preserves_history_handles_drafts_and_rejects_unrelated_data() {
    use printpartner_next::sync::{Choices, Difference};
    fn choose(r: &Difference, take: bool) -> Choices {
        Choices {
            base: r.base,
            digest: r.digest.clone(),
            take: r
                .incoming
                .iter()
                .map(|v| (v["id"].as_str().unwrap().to_owned(), take))
                .collect(),
        }
    }
    let (_a, mut a) = start();
    do_it(
        &mut a,
        "two",
        json!({"op":"duplicate","build":"clips","name":"Catches"}),
    );
    let initial = a.export_backup(true).unwrap();
    let other = tempfile::tempdir().unwrap();
    let mut b = Store::open(other.path()).unwrap();
    b.restore(&initial, &hash(&initial)).unwrap();
    do_it(
        &mut a,
        "left",
        json!({"op":"note","build":"clips","text":"printed at home"}),
    );
    do_it(
        &mut b,
        "right",
        json!({"op":"note","build":"two","text":"door hardware"}),
    );
    let aa = a.export_backup(false).unwrap();
    let bb = b.export_backup(false).unwrap();
    for (s, raw) in [(&mut a, &bb), (&mut b, &aa)] {
        let preview = s.sync(raw, None).unwrap();
        assert_eq!(preview.common, 4);
        assert_eq!(preview.incoming.len(), 1);
        assert_eq!(preview.incoming[0]["conflict"], false);
        let input = choose(&preview, true);
        s.sync(raw, Some(&input)).unwrap();
        assert_eq!(s.sync(raw, Some(&input)).unwrap().applied, 0);
        let st = s.read();
        assert_eq!(st.version, 6);
        assert_eq!(st.builds["clips"].notes[0].body, "printed at home");
        assert_eq!(st.builds["two"].notes[0].body, "door hardware");
    }
    let mut p = a.read().builds["clips"].accepted().unwrap().clone();
    p.name = "Left".into();
    do_it(
        &mut a,
        "drafta",
        json!({"op":"draft","build":"clips","plan":p}),
    );
    p.name = "Right".into();
    do_it(
        &mut b,
        "draftb",
        json!({"op":"draft","build":"clips","plan":p}),
    );
    let incoming = b.export_backup(false).unwrap();
    let review = a.sync(&incoming, None).unwrap();
    assert_eq!(review.incoming[0]["conflict"], true);
    assert_eq!(review.incoming[0]["local"][0]["plan"]["name"], "Left");
    assert_eq!(review.incoming[0]["command"]["plan"]["name"], "Right");
    let old = choose(&review, false);
    do_it(
        &mut a,
        "third",
        json!({"op":"note","build":"two","text":"out of date"}),
    );
    assert!(a.sync(&incoming, Some(&old)).is_err());
    let confirm = choose(&a.sync(&incoming, None).unwrap(), false);
    assert_eq!(a.sync(&incoming, Some(&confirm)).unwrap().kept, 1);
    assert_eq!(a.read().builds["clips"].working().unwrap().name, "Left");
    let return_copy = a.export_backup(false).unwrap();
    let review = b.sync(&return_copy, None).unwrap();
    b.sync(&return_copy, Some(&choose(&review, true))).unwrap();
    drop(b);
    let mut b = Store::open(other.path()).unwrap();
    assert_eq!(b.read().builds["clips"].working().unwrap().name, "Left");
    assert_eq!(b.read().builds["two"].notes.len(), 2);
    assert!(b.sync(&return_copy, None).unwrap().incoming.is_empty());
    assert!(
        a.sync(&b.export_backup(false).unwrap(), None)
            .unwrap()
            .incoming
            .is_empty()
    );
    let (_c, mut unrelated) = start();
    assert!(unrelated.sync(&return_copy, None).is_err());
    assert_eq!(unrelated.read().version, 3)
}

#[test]
fn portable_kit_rebuilds_quantities_and_step_order_without_private_fields() {
    use printpartner_next::{
        exports::*,
        files::{catalog, unpack},
        kit,
    };
    let (_dir, mut s) = start();
    do_it(
        &mut s,
        "steps",
        json!({"op":"steps","build":"clips","steps":[{"id":"base","name":"Start","parts":["p"]},{"id":"review","name":"Finish","after":["base"]}]}),
    );
    do_it(
        &mut s,
        "secret",
        json!({"op":"note","build":"clips","text":"Private work note"}),
    );
    do_it(
        &mut s,
        "done",
        check(json!({"kind":"inspect","good":["first.u1"],"retry":[]})),
    );
    let options = Options {
        version: s.read().version,
        remaining: true,
        ..Options::default()
    };
    let saved = collect(&s, "clips", &options, "kit").unwrap();
    let zip = generate(&s.read().builds["clips"], &options, "kit", &saved).unwrap();
    let data = unpack(&zip.bytes, 100000).unwrap();
    let (files, _) = catalog(data.clone()).unwrap();
    assert_eq!(files.len(), 2);
    let path = files.iter().find(|f| f.kind == "stl").unwrap().path.clone();
    let m = std::str::from_utf8(&data["kit.json"]).unwrap();
    for excluded in ["Private", "first.u", "Example", "order", "verified"] {
        assert!(!m.contains(excluded))
    }
    let p = Plan {
        parts: vec![Part {
            source: "new".into(),
            key: "fresh".into(),
            path,
            ..Part::default()
        }],
        ..Plan::default()
    };
    let restored = kit::read("new", &p, m.as_bytes()).unwrap();
    let a = &restored.plan.parts[0];
    assert_eq!(
        (
            a.quantity,
            a.name.as_str(),
            a.color.as_str(),
            a.material.as_str()
        ),
        (3, "Clip", "#fefefe", "PLA")
    );
    assert_eq!(restored.steps[0].parts, ["fresh"]);
    assert_eq!(restored.steps[1].after, ["new.s1"]);
}
#[test]
fn imported_knowledge_needs_every_original_document() {
    use printpartner_next::files::{catalog, document, inspect};
    let text = b"Assembly\n\nBolt M3";
    let index = json!({"source":"manual","version":"rev2","files":[{"path":"documents/a.md","sha256":hash(text)}]});
    let mut input = Blobs::from([("knowledge.pp".into(), serde_json::to_vec(&index).unwrap())]);
    assert!(catalog(input.clone()).is_err());
    input.insert("documents/a.md".into(), b"other".to_vec());
    assert!(catalog(input.clone()).is_err());
    input.insert("documents/a.md".into(), text.to_vec());
    let (files, data) = catalog(input).unwrap();
    let item = files.iter().find(|v| v.kind == "document").unwrap();
    assert_eq!(
        document(item, &data[&item.hash]).unwrap(),
        "Assembly\n\nBolt M3"
    );
    assert!(document(&inspect("manual.pdf", b"broken").unwrap(), b"broken").is_err());
}
#[test]
fn layout_retires_on_material_or_orientation_change_even_when_credits_survive() {
    let (_dir, mut s) = start();
    do_it(
        &mut s,
        "arrange",
        json!({"op":"layout","build":"clips","change":{"kind":"arrange","bed":{"name":"Bed","width":100,"depth":100,"margin":5}}}),
    );
    let old = s.read();
    let b = &old.builds["clips"];
    let mut p = b.accepted().unwrap().clone();
    p.parts[0].orientation = 90;
    p.parts[0].material = "ASA".into();
    let diff = old.preview("clips", &p, &Map::new(), "preview").unwrap();
    assert_eq!(diff.plates, [b.production.plates[0].id.clone()]);
    do_it(
        &mut s,
        "rotate",
        json!({"op":"draft","build":"clips","plan":p}),
    );
    do_it(&mut s, "accept", json!({"op":"accept","build":"clips"}));
    assert!(s.read().builds["clips"].production.plates.is_empty());
    assert_eq!(s.read().builds["clips"].pieces, b.pieces);
}

#[test]
fn daily_action_priority_follows_the_build_through_completion() {
    use NextStep::*;
    let (_dir, mut s) = start();
    assert_eq!(Build::default().next_step(true), Review);
    assert_eq!(s.read().builds["clips"].next_step(true), Choose(4));
    batches(&mut s);
    let mut b = (*s.read().builds["clips"]).clone();
    b.add_tasks("last", &["Bag clips".into()]).unwrap();
    b.pieces[0].mark = Mark::Verified;
    assert_eq!(b.next_step(true), Check(3));
    b.pieces[1].pending = true;
    assert_eq!(b.next_step(true), Assign(1));
    b.pieces[2].mark = Mark::Retry;
    assert_eq!(b.next_step(true), Reprint(1));
    b.revisions[0].plan.pending.push("Color".into());
    b.revisions[0].plan.order.hold = true;
    assert_eq!(b.next_step(false), Decisions(1));
    assert_eq!(b.next_step(true), Hold);
    b.draft = Some(b.revisions[0].plan.clone());
    assert_eq!(b.next_step(true), Review);
    b.archived = true;
    assert_eq!(b.next_step(true), Archived);

    let mut finished = (*s.read().builds["clips"]).clone();
    finished.add_tasks("final", &["Bag clips".into()]).unwrap();
    for unit in &mut finished.pieces {
        unit.mark = Mark::Verified;
    }
    assert_eq!(finished.next_step(true), Fit(4));
    for unit in &mut finished.pieces {
        unit.mark = Mark::Fitted;
    }
    assert_eq!(finished.next_step(true), Checklist(1));
    finished.checklist[0].done = true;
    assert_eq!(finished.next_step(true), Complete);
}

#[test]
fn queue_cannot_offer_the_same_remaining_grams_twice() {
    let (dir, mut s) = start();
    let mut plan = s.read().builds["clips"].accepted().unwrap().clone();
    plan.parts[0].grams = None;
    do_it(
        &mut s,
        "unsized",
        json!({"op":"draft","build":"clips","plan":plan}),
    );
    do_it(&mut s, "resaved", json!({"op":"accept","build":"clips"}));
    do_it(
        &mut s,
        "white",
        json!({"op":"stock","change":{"kind":"spool","spool":{"label":"White","material":"PLA","color":"#fefefe","grams":40}}}),
    );
    for printer in ["near", "far"] {
        do_it(
            &mut s,
            printer,
            json!({"op":"farm","action":{"kind":"printer","printer":{"name":printer,"model":"test","driver":"manual","nozzle":0.4,"width":250,"height":250,"depth":250,"slots":{"1":"white"}}}}),
        )
    }
    let bytes = b"; synthetic job";
    let file = printpartner_next::files::inspect("sample.gcode", bytes).unwrap();
    for (job, unit) in [("a", "first.u1"), ("b", "first.u2")] {
        let input = request(
            &s,
            job,
            json!({"op":"farm","action":{"kind":"stage","build":"clips","printer":"near","file":file,"units":[unit],"grams":30,"minutes":10,"start":false}}),
        );
        let mut blobs = Blobs::new();
        if job == "a" {
            blobs.insert(file.hash.clone(), bytes.to_vec());
        }
        s.commit(input, "maker", &blobs).unwrap();
    }
    drop(s);
    let s = Store::open(dir.path()).unwrap();
    let next = s.read().suggestions();
    assert_eq!(next["a"].reason, "Keep compatible printer");
    assert_eq!(
        next["b"].reason,
        "Spool too light · 10.0 g left in schedule, 30.0 g needed"
    );
    assert_eq!(next["b"].printer, None);
    assert_eq!(s.read().stock.spools["white"].grams, Some(40.));
}

#[test]
fn brief_decisions_track_matching_parts_and_never_become_kit_progress() {
    let (_dir, mut s) = start();
    let original = s.read();
    let mut p = serde_json::to_value(original.builds["clips"].accepted().unwrap()).unwrap();
    p["requirements"] = json!([
     {"name":"Choose a mount","group":"Frame","slots":["Clip","adapter"],"rule":{"kind":"pick_one"}},
     {"name":"Enough clips","group":"Frame","slots":["clip"],"rule":{"kind":"copies","count":6}},
     {"name":"Connection","group":"Fit","slots":["clip","bracket"],"rule":{"kind":"pick_any"}},
     {"name":"Pair","group":"Match","slots":["clip","bracket"],"rule":{"kind":"pick_n","count":2}}
    ]);
    let draft = |p: &Value| json!({"op":"draft","build":"clips","plan":p});
    let accept = json!({"op":"accept","build":"clips"});
    do_it(&mut s, "needs", draft(&p));
    let audit = |s: &Store| s.read().builds["clips"].working().unwrap().audit().unwrap();
    let report = audit(&s);
    assert_eq!(
        report.iter().map(|r| r.unresolved()).collect::<Vec<_>>(),
        [false, true, false, true]
    );
    assert_eq!((report[1].actual, report[1].target), (4, 6));
    assert!(change(&mut s, "too-soon", accept.clone()).is_err());
    for (id, name) in [("decision1", "Enough clips"), ("decision2", "Pair")] {
        do_it(
            &mut s,
            id,
            json!({"op":"resolve_need","build":"clips","name":name,"reason":"Use existing hardware"}),
        );
    }
    assert!(audit(&s).iter().all(|r| !r.unresolved()));
    do_it(&mut s, "reviewed", accept.clone());
    let mut revised = serde_json::to_value(s.read().builds["clips"].accepted().unwrap()).unwrap();
    revised["parts"][0]["quantity"] = json!(5);
    do_it(&mut s, "changed", draft(&revised));
    assert!(audit(&s)[1].unresolved());
    assert!(change(&mut s, "recheck", accept).is_err());
    let mut bad = revised.clone();
    bad["requirements"][0]["slots"] = json!(["clip", "CLIP"]);
    assert!(change(&mut s, "duplicate-slot", draft(&bad)).is_err());
    let tasks = request(
        &s,
        "wiring",
        json!({"op":"add_tasks","build":"clips","items":["Test fit","Check wire length"]}),
    );
    s.commit(tasks.clone(), "maker", &Blobs::new()).unwrap();
    s.commit(tasks, "maker", &Blobs::new()).unwrap();
    do_it(
        &mut s,
        "fitted-check",
        json!({"op":"set_task","build":"clips","task":"wiring.task0","done":true}),
    );
    assert_eq!(s.read().builds["clips"].checklist.len(), 2);
    assert!(s.read().builds["clips"].checklist[0].done);
    assert_eq!(
        s.read().builds["clips"].pieces,
        original.builds["clips"].pieces
    );
    do_it(
        &mut s,
        "another",
        json!({"op":"duplicate","build":"clips","name":"New kit"}),
    );
    let state = s.read();
    let b = &state.builds["another"];
    assert!(b.working().unwrap().requirements.is_empty() && b.checklist.is_empty());
}

#[test]
fn refuse_a_newer_crashed_writer_without_recovering_its_original_sidecars() {
    use std::fs;
    let dir = tempfile::tempdir().unwrap();
    let db = rusqlite::Connection::open(dir.path().join("next.sqlite3")).unwrap();
    db.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; PRAGMA user_version=999;",
    )
    .unwrap();
    let copied = tempfile::tempdir().unwrap();
    let files = ["next.sqlite3", "next.sqlite3-wal"];
    for name in files {
        fs::copy(dir.path().join(name), copied.path().join(name)).unwrap();
    }
    assert!(matches!(Store::open(copied.path()), Err(Error::Schema)));
    assert!(!copied.path().join("next.sqlite3-shm").exists());
    for name in files {
        assert_eq!(
            fs::read(dir.path().join(name)).unwrap(),
            fs::read(copied.path().join(name)).unwrap()
        );
    }
}
#[test]
fn mesh_ignores_collapsed_facets_only_when_printable_geometry_remains() {
    let facet = "facet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 4 0 0\nvertex 8 0 0\nendloop\nendfacet\n";
    let empty = format!("solid test\n{facet}endsolid test\n");
    assert!(printpartner_next::files::Mesh::stl(empty.as_bytes()).is_err());
    let raw = format!(
        "solid test\n{facet}{}endsolid test\n",
        facet.replace("8 0 0", "0 4 1")
    );
    let parsed = printpartner_next::files::Mesh::stl(raw.as_bytes()).unwrap();
    assert_eq!(parsed.dimensions(), [4., 4., 1.]);
    assert_eq!(parsed.triangles.len(), 1);
}

#[test]
fn restored_filename_exceptions_still_select_only_remaining_copies() {
    use printpartner_next::{
        exports::{Options, collect, generate},
        files::unpack,
    };
    let (_source, mut original) = start();
    let definition = json!({"name":"Bench","rules":[{"suffix":"IP","group":"Fine"},{"suffix":"lip","group":"Draft"}],"exceptions":{"p":"Fine"}});
    do_it(
        &mut original,
        "save",
        json!({"op":"filename_groups","build":"clips","definition":definition}),
    );
    do_it(
        &mut original,
        "inspect",
        check(
            json!({"kind":"inspect","good":["first.u1","first.u3","first.u4"],"retry":["first.u2"]}),
        ),
    );
    let bytes = original.export_backup(true).unwrap();
    let target = tempfile::tempdir().unwrap();
    let mut restored = Store::open(target.path()).unwrap();
    restored.restore(&bytes, &hash(&bytes)).unwrap();
    let state = restored.read();
    let build = state.build("clips").unwrap();
    let groups = serde_json::to_value(&build.filename_groups).unwrap();
    assert_eq!(groups, definition);
    let opt: Options = serde_json::from_value(json!({"version":state.version,"remaining":true,
        "filename":{"definition":groups,"order":"group_first","group":"Fine"}}))
    .unwrap();
    let files = collect(&restored, "clips", &opt, "stl").unwrap();
    let package = generate(build, &opt, "stl", &files).unwrap();
    let contents = unpack(&package.bytes, 1_000_000).unwrap();
    let manifest: Value = serde_json::from_slice(&contents["manifest.json"]).unwrap();
    let rows = manifest["units"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["unit"], "first.u2");
    let path = rows[0]["path"].as_str().unwrap();
    assert!(path.starts_with("Fine/") && path.ends_with("__first.u2.stl"));
    assert_eq!(
        hash(&contents[path]),
        build.accepted().unwrap().parts[0].hash
    );
    assert_eq!(build.summary(), (3, 4));
    for wrong in [
        json!({"name":"Bad","rules":[{"suffix":"ip","group":"../other"}],"exceptions":{}}),
        json!({"name":"Bad","rules":[{"suffix":"ip","group":"Fine"}],"exceptions":{"other":"Fine"}}),
    ] {
        assert!(
            change(
                &mut restored,
                "reject",
                json!({"op":"filename_groups","build":"clips","definition":wrong})
            )
            .is_err()
        );
    }
    do_it(
        &mut restored,
        "clear",
        json!({"op":"filename_groups","build":"clips","definition":null}),
    );
    assert!(restored.read().builds["clips"].filename_groups.is_none());
    assert!(collect(&restored, "clips", &opt, "stl").is_err());
}
