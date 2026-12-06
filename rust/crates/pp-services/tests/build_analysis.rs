#![cfg(feature = "desktop_rebuild")]

use pp_services::build_analysis::*;
use pp_services::guide;
use pp_services::mcp_domain::addon;
use pp_services::mcp_domain::interaction_graph::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

fn sha24(xs: &[&str]) -> String {
    hex::encode(Sha256::digest(xs.join("\0").as_bytes()))[..24].into()
}
fn strs(xs: &[&str]) -> Vec<String> {
    xs.iter().map(|s| (*s).to_owned()).collect()
}
fn has_req(reqs: &[BuildRequirement], k: &str, v: &str) -> bool {
    reqs.iter().any(|x| x.key == k && x.value == v)
}
macro_rules! rq {
    ($k:expr; $v:expr) => {
        BuildRequirement {
            key: $k.into(),
            value: $v.into(),
            status: RequirementStatus::Unverified,
            detail: None,
        }
    };
}
macro_rules! pt {
    ($id:expr; $f:expr, $p:expr, $r:expr, $i:expr) => {
        AuditPart {
            id: $id,
            filename: $f.into(),
            relative_path: $p.into(),
            requirement: $r,
            included: $i,
        }
    };
}
macro_rules! eqs { ($($a:expr => $b:expr),* $(,)?) => { $(assert_eq!($a, $b);)* }; }
macro_rules! ok { ($($e:expr),* $(,)?) => { $(assert!($e);)* }; }

#[test]
fn analyze_build_request_extracts_requirements_slots_and_roles() {
    let urls = strs(&[
        "https://github.com/VoronDesign/Voron-2",
        "https://github.com/FORMBOT/Voron-2.4",
        "https://www.printables.com/model/123-caliburn-remix#comments",
        "https://example.com/docs/wiring/",
    ]);
    let txt = "Build a Voron 2.4r2 350mm using the official Voron repository as the structural base and the Formbot repository as the vendor-kit overlay. Use Stealthburner, EBB36 over USB with a USB umbilical. Primary color is Forest Green and accent color is KB3D Bright Orange.";
    let res = analyze_build_request(txt, &urls, &strs(&["probe", "toolhead"])).expect("ok");
    let ev = &res.evidence;
    let sl = analyze_build_request(
        "Build an Example Printer with probe Example-Probe and toolhead Example-Toolhead.",
        &[],
        &strs(&["probe", "toolhead"]),
    )
    .expect("ok");
    eqs! {
        ev[0].kind => EvidenceKind::CanonicalDesign, ev[0].source_role => Some(SourceRole::StructuralBase),
        ev[0].sync_status => Some(SyncStatus::Pending), ev[0].id.len() => 20,
        ev[1].kind => EvidenceKind::VendorOverlay, ev[1].source_role => Some(SourceRole::Overlay),
        ev[2].kind => EvidenceKind::ModelSource, ev[2].input_kind => Some(EvidenceInputKind::ModelPage),
        ev[2].upload_required => Some(true), ev[2].normalized_url => "https://www.printables.com/model/123-caliburn-remix",
        ev[3].kind => EvidenceKind::InformationalEvidence
    }
    ok! {
        [("project", "Voron 2.4r2 350mm"), ("revision", "r2"), ("size", "350"), ("transport", "USB"), ("umbilical", "USB"), ("color_primary", "Forest Green"), ("color_accent", "KB3D Bright Orange")].iter().all(|(k, v)| has_req(&res.requirements, k, v)),
        has_req(&sl.requirements, "probe", "Example-Probe"), has_req(&sl.requirements, "toolhead", "Example-Toolhead"),
        analyze_build_request("Print", &strs(&["ftp://example.com/a.stl"]), &[]).is_err()
    }
}

#[test]
fn suggest_contributions_and_coverage_audit_match_node_contract() {
    let p1 = strs(&[
        "models/flywheel_cage/cage_left.stl",
        "models/flywheel_cage/cage_right.stl",
        "models/magazine_system/magwell.stl",
    ]);
    let p2 = strs(&[
        "STLs\\Stealthburner\\Rapido_UHF\\front.stl",
        "STLs/Stealthburner/Rapido_UHF/rear.stl",
    ]);
    let (k1, k2) = (
        strs(&["toolhead", "extruder", "probe"]),
        strs(&["toolhead", "hotend", "extruder"]),
    );
    let cat = json!({"addon_categories":{"hotend":{"sources":[{"name":"Rapido UHF","variant_id":"rapido_uhf","label":"Rapido"}]}}});
    let empty = BTreeMap::new();
    let out = suggest_source_contributions("nerf-mod", "Caliburn", &p1, &k1, &empty);
    let al = suggest_source_contributions(
        "printer-mod",
        "Toolhead",
        &p2,
        &k2,
        &catalog_slot_aliases(&cat),
    );
    let root = suggest_source_contributions("r", "S", &strs(&["widget.stl"]), &k2, &empty);
    let reqs = [
        rq! {"toolhead"; "Stealthburner"},
        rq! {"size"; "350"},
        rq! {"probe"; "Beacon"},
    ];
    let parts = [
        pt! {101; "Stealthburner body.stl", "STLs/Toolhead/Stealthburner body.stl", Some("toolhead".into()), true},
        pt! {102; "Beacon mount.stl", "STLs/Probe/Beacon mount.stl", None, false},
        pt! {103; "id clip.stl", "STLs/Misc/id clip.stl", None, true},
    ];
    let audit = audit_build_coverage(7, Some(12), &reqs, &parts);
    eqs! {
        out.len() => 2, out[0].slot => "flywheel_cage", out[0].confidence => ContributionConfidence::Medium,
        out[0].responsibility => ContributionResponsibility::PrintableParts, out[0].status => ContributionStatus::Proposed,
        out[0].id => sha24(&["nerf-mod", "flywheel_cage", "models/flywheel_cage/**"]),
        suggest_source_contributions("m", "T", &p2, &k2, &empty)[0].slot => "stealthburner",
        al[0].slot => "hotend", al[0].confidence => ContributionConfidence::High,
        al[0].id => sha24(&["printer-mod", "hotend", "STLs/Stealthburner/Rapido_UHF/**"]),
        root[0].slot => "general_parts", root[0].confidence => ContributionConfidence::Low, root[0].path_scopes => ["widget.stl"],
        audit.plan_id => 7, audit.draft_id => Some(12), audit.uncovered => ["size", "probe"], audit.coverage[0].part_ids => [101]
    }
    ok! { out[0].evidence_text.contains("2 printable files"), out[1].evidence_text.contains("1 printable file "), audit.coverage[0].represented, !audit.coverage[1].represented, !audit.coverage[2].represented }
}

#[test]
fn interaction_graph_explains_sources_adds_and_stack_conflicts() {
    let docs: Value = serde_json::from_str(r#"{"catalog":{"addon_categories":{"probe":{"rule":"pick_one","replaces_slot":"probe","sources":[{"name":"Example-Probe"},{"name":"Example-Alt-Probe"}]}}},"sources":[{"schema":"print-partner/compat@1","source_name":"Example-Probe","kind":"addon_probe","attaches_to":[{"base":"Example-Printer"}],"conflicts":["Example-Alt-Probe"],"replaces":["nozzle_probe.stl"]},{"source_name":"Example-Alt-Probe","kind":"addon_probe","attaches_to_bases":["Example-Printer"]},{"source_name":"Example-Vendor-Kit","kind":"addon_vendor_supplement","attaches_to":[{"base":"Example-Printer"}],"not_for":["Other-Printer"],"replaces":["power_inlet.stl","skirts/skirt_front.stl"]}],"merge_conflicts":{"conflicts":[{"slug_or_path":"power_inlet.stl","sources":["Example-Printer","Example-Vendor-Kit"],"resolution":"Prefer the vendor copy."},{"id":"probe_slot","sources":[],"resolution":"Pick one Z probe."}]}}"#).expect("docs");
    let probe = explain_source("example-probe", &docs).expect("probe");
    let layers = strs(&[
        "Example-Printer",
        "Example-Probe",
        "Example-Alt-Probe",
        "Klicky-Probe",
        "Voron-Tap",
    ]);
    let stack = conflicts_for_stack(&layers, &docs);
    let add_layers = strs(&["Example-Printer", "Other-Printer"]);
    let add = replacements_when_adding("Example-Vendor-Kit", &add_layers, &docs);
    eqs! {
        probe.source_name => "Example-Probe", probe.attaches_to_bases => ["Example-Printer"],
        probe.conflicts_with => ["Example-Alt-Probe"], probe.replaces_slots => ["probe"],
        probe.catalog_category.as_deref() => Some("probe"), probe.catalog_slot.as_deref() => Some("probe"),
        explain_source("Example-Vendor-Kit", &docs).expect("v").merge_conflict_ids => ["power_inlet.stl"],
        stack.slots_occupied.get("probe") => Some(&strs(&["Example-Probe", "Example-Alt-Probe"])),
        stack.suggested_excludes => ["nozzle_probe.stl"], add.suggested_excludes => ["power_inlet.stl", "skirt_front.stl"],
        addon::check("Example-Vendor-Kit", &add_layers, &docs) => serde_json::to_value(&add).expect("json")
    }
    ok! {
        explain_source("Missing-Source", &docs).is_none(),
        stack.conflicts.iter().any(|c| c.reason == "conflicts_with"), stack.conflicts.iter().any(|c| c.reason == "slot:probe"),
        stack.warnings.iter().any(|w| w.conflict_id.as_deref() == Some("probe_slot")),
        add.warnings.iter().any(|w| w.code == "compat_not_for"), add.warnings.iter().any(|w| w.conflict_id.as_deref() == Some("power_inlet.stl"))
    }
}

#[test]
fn detect_build_decisions_heuristic_combines_guide_curated_variants_and_constraints() {
    let readme = "# Example Kit\nOff-the-shelf electronics (EBB42 with EBB36 also compatible). Custom Solo Lane Boards (SLB).\nSupports single lane, dual lane, or multi-lane expandable setups.\nPrinter: Example-Printer\nReplaces: stock_spool_holder.stl\nRequires: Klicky-Probe\n";
    let g_in = GuideExtractInput::from(&guide::extract(readme, &[]));
    let curated = parse_curated_decisions_value(&serde_json::from_str::<Value>(r#"[{"id":"electronics_board","kind":"config","label":"YAML fallback","options":[{"id":"fallback"}]},{"id":"frame_kit","kind":"config","label":"Which frame kit?","options":[{"id":"ldo","label":"LDO","selection":{"frame":"ldo"}},{"id":"formbot"}]}]"#).expect("curated"));
    let variants: Vec<RepoVariantCandidate> = serde_json::from_str(r#"[{"group_id":"pcb_recommended_options","dir":"PCB (recommended options)","kind":"variant","reason":"Detected","options":[{"id":"hatch","label":"hatch","path":"PCB/hatch","stl_count":0,"file_count":2},{"id":"led","label":"led","path":"PCB/led","stl_count":3,"file_count":4}]},{"group_id":"user_mods","dir":"User_Mods","kind":"optional_mod","reason":"Mods","options":[{"id":"emu_lite","label":"EMU_Lite","path":"User_Mods/EMU_Lite","stl_count":1,"file_count":2},{"id":"tpu_feet","label":"TPU_feet","stl_count":1,"path":"User_Mods/TPU_feet","file_count":1}]}]"#).expect("variants");
    let res = detect_build_decisions_heuristic(&BuildDecisionsInput {
        variant_candidates: &variants,
        guide_extract: Some(&g_in),
        guide_text: Some(readme),
        user_constraints: Some("5 Lane kit with EBB36s"),
        curated_decisions: &curated,
        source_name: Some("Example-Kit"),
    });
    let find = |id: &str| res.decisions.iter().find(|d| d.id == id).expect(id);
    let elec = find("electronics_board");
    let mods = find("user_mods");
    let sel = selections_from_suggested_decisions(&res.decisions);
    let g_txt = "Compatible controllers: SHT36 and BTT_EBB42 on the toolhead PCB. Also mentions MMB near the electronics board. Supports single lane or multi-lane setups.";
    let gb = config_decisions_from_guide_text(g_txt);
    let ids: Vec<_> = gb
        .iter()
        .find(|d| d.id == "electronics_board")
        .expect("board")
        .options
        .iter()
        .map(|o| o.id.as_str())
        .collect();
    let empty = detect_build_decisions_heuristic(&BuildDecisionsInput::default());
    let multi: Vec<BuildDecision> = serde_json::from_value(json!([{"id": "extras", "label": "Extras", "kind": "optional_mod", "evidence": "Curated", "suggested_selection": "bundle", "options": [{"id": "bundle", "label": "Skirts", "selection": {"extras": ["skirts", "panels"]}}]}])).expect("multi");
    eqs! {
        res.method => "heuristic", elec.suggested_selection.as_deref() => Some("ebb36"),
        find("lane_count").suggested_selection.as_deref() => Some("5"),
        mods.suggested_selection.as_deref() => Some("none"), mods.options[0].id => "none",
        mods.options[1].selection.as_ref().and_then(|m| m.get("user_mods_emu_lite")) => Some(&json!("include")),
        sel.get("electronics_board") => Some(&json!("ebb36")), sel.get("lane_count") => Some(&json!("5")), sel.get("user_mods_emu_lite") => None,
        selections_from_suggested_decisions(&multi).get("extras") => Some(&json!(["skirts", "panels"])),
        slugify_tree_path("User_Mods/EMU_Lite") => "user_mods_emu_lite"
    }
    ok! {
        elec.options.iter().any(|o| o.id == "slb"), res.decisions.iter().any(|d| d.id == "frame_kit"),
        res.notes.iter().any(|n| n.contains("stock_spool_holder.stl")), res.notes.iter().any(|n| n.contains("Klicky-Probe")),
        ["sht36", "bttebb42", "mmb"].iter().all(|k| ids.contains(k)),
        empty.decisions.is_empty(), empty.notes[0].contains("No decision points detected")
    }
}

fn family_docs() -> Value {
    json!({
        "catalog": {
            "bases": {
                "printer_a": { "source_name": "Printer-A", "printer_family": "family_a" },
                "printer_a_kit": { "source_name": "Printer-A-Kit", "printer_family": " FAMILY_A " },
                "printer_b": { "source_name": "Printer-B", "printer_family": "family_b" },
                "printer_c": { "source_name": "Printer-C", "printer_family": "family_c" },
                "bare": { "source_name": "Bare-Printer" },
                "blank": { "source_name": "Blank-Printer", "printer_family": "  " }
            },
            "addon_categories": {
                "controller": { "rule": "pick_one", "sources": [
                    { "name": "B-Board", "compatible_bases": ["printer_b"] },
                    { "name": "Partial-Board", "compatible_bases": ["printer_b", "bare"] },
                    { "name": "Ghost-Board", "compatible_bases": ["printer_b", "missing"] }
                ] },
                "probe": { "rule": "pick_one", "sources": [
                    { "name": "Multi-Probe", "compatible_bases": ["printer_a", "printer_b"] },
                    { "name": "Open-Probe" }
                ] }
            }
        },
        "sources": [
            { "source_name": "C-Mount", "attaches_to_bases": ["Printer-C"] },
            { "source_name": "Loose-Mount", "attaches_to_bases": ["Printer-C", "Unknown-Printer"] }
        ]
    })
}

fn mixed(ws: &[InteractionWarning]) -> Vec<&InteractionWarning> {
    ws.iter()
        .filter(|w| w.code == "compat_mixed_family")
        .collect()
}

fn mixed_conflicts(cf: &[StackConflict]) -> Vec<(&str, &str)> {
    cf.iter()
        .filter(|c| c.reason == "mixed_printer_family")
        .map(|c| (c.a.as_str(), c.b.as_str()))
        .collect()
}

#[test]
fn mixed_family_bases_warn_once_in_stack_and_when_adding() {
    let docs = family_docs();
    let stack = conflicts_for_stack(&strs(&["Printer-A", "Printer-B", "printer-b"]), &docs);
    let warns = mixed(&stack.warnings);
    eqs! {
        warns.len() => 1,
        warns[0].message => r#""Printer-A" (printer family "family_a") and "Printer-B" (printer family "family_b") mix different printer families."#,
        warns[0].sources.as_deref() => Some(&strs(&["Printer-A", "Printer-B"])[..]),
        warns[0].severity => "warning",
        mixed_conflicts(&stack.conflicts) => [("Printer-A", "Printer-B")]
    }
    // `Printer-B` has no interaction data, yet adding it still warns.
    ok! { explain_source("Printer-B", &docs).is_none() }
    let add = replacements_when_adding(" Printer-B ", &strs(&["Printer-A"]), &docs);
    eqs! {
        mixed(&add.warnings).len() => 1,
        mixed_conflicts(&add.conflicts) => [("Printer-A", "Printer-B")],
        addon::check("Printer-B", &strs(&["Printer-A"]), &docs) => serde_json::to_value(replacements_when_adding("Printer-B", &strs(&["Printer-A"]), &docs)).expect("json")
    }
    // Adding only reports pairs that include the added layer.
    let only = replacements_when_adding("Printer-A-Kit", &strs(&["Printer-B", "Printer-C"]), &docs);
    eqs! { mixed_conflicts(&only.conflicts) => [("Printer-B", "Printer-A-Kit"), ("Printer-C", "Printer-A-Kit")] }
    // Same family (trimmed, case-insensitive) and bases without a family never warn.
    for layers in [
        strs(&["Printer-A", "Printer-A-Kit", "Multi-Probe"]),
        strs(&["Printer-A", "Bare-Printer", "Blank-Printer"]),
        strs(&["printer_a", "Printer-A"]),
    ] {
        let res = conflicts_for_stack(&layers, &docs);
        ok! { mixed(&res.warnings).is_empty(), mixed_conflicts(&res.conflicts).is_empty() }
    }
}

#[test]
fn mixed_family_addons_warn_only_when_every_target_is_known() {
    let docs = family_docs();
    let stack = conflicts_for_stack(&strs(&["Printer-A", "B-Board", "C-Mount"]), &docs);
    let msgs: Vec<_> = mixed(&stack.warnings)
        .iter()
        .map(|w| w.message.as_str())
        .collect();
    eqs! {
        msgs => [
            r#""B-Board" only targets printer family "family_b" (plan has "Printer-A" in "family_a")."#,
            r#""C-Mount" only targets printer family "family_c" (plan has "Printer-A" in "family_a")."#,
        ],
        mixed_conflicts(&stack.conflicts) => [("B-Board", "Printer-A"), ("C-Mount", "Printer-A")]
    }
    // Base added onto an addon that targets another family.
    let add = replacements_when_adding("Printer-A", &strs(&["B-Board"]), &docs);
    eqs! { mixed_conflicts(&add.conflicts) => [("B-Board", "Printer-A")] }
    // Addon added onto a base of another family.
    let add = replacements_when_adding("C-Mount", &strs(&["Printer-B"]), &docs);
    eqs! { mixed_conflicts(&add.conflicts) => [("C-Mount", "Printer-B")] }
    // Multi-family, empty, partial, and unknown targets never warn.
    for addon in [
        "Multi-Probe",
        "Open-Probe",
        "Partial-Board",
        "Ghost-Board",
        "Loose-Mount",
    ] {
        let res = conflicts_for_stack(&strs(&["Printer-A", addon]), &docs);
        ok! { mixed(&res.warnings).is_empty(), mixed_conflicts(&res.conflicts).is_empty() }
        let add = replacements_when_adding(addon, &strs(&["Printer-A"]), &docs);
        ok! { mixed(&add.warnings).is_empty(), mixed_conflicts(&add.conflicts).is_empty() }
    }
    // A catalog without families stays silent.
    let bare = json!({"catalog":{"bases":{"x":{"source_name":"X"},"y":{"source_name":"Y"}}}});
    ok! { mixed(&conflicts_for_stack(&strs(&["X", "Y"]), &bare).warnings).is_empty() }
}
