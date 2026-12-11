use super::*;
use crate::read_model::stock::{InventoryFilament, InventorySpool};
use serde_json::json;

fn integration(id: &str, enabled: bool) -> SpoolmanIntegration {
    SpoolmanIntegration {
        id: id.into(),
        base_url: "http://spool.test".into(),
        api_key: None,
        enabled,
    }
}

#[test]
fn gre_2226_slots_list_each_stored_spool_in_printer_order() {
    let fleet = [
        json!({"id": "p1", "name": "Voron", "max_filament_slots": 2, "loaded_filaments": [
            {"slot": 1, "filament_color_id": null, "label": "", "spool_id": "spoolman:sm:spool:7"},
            {"slot": 2, "filament_color_id": null, "label": ""}]}),
        json!({"id": "p2", "name": "MK4", "loaded_filaments": [
            {"slot": 1, "filament_color_id": null, "label": "", "spool_id": " "}]}),
    ];
    assert_eq!(
        crate::read_model::farm::spool_slots(&fleet),
        [("p1".into(), "Voron".into(), 1, "spoolman:sm:spool:7".into())]
    );
}

#[test]
fn gre_2226_spools_join_inventory_and_slots_without_guessing() {
    let inputs = SpoolInputs::On {
        integrations: vec![
            integration("sm", true),
            integration("off", false),
            integration("down", true),
        ],
        slots: vec![LoadedSlot {
            printer_id: "p1".into(),
            printer_name: "Voron".into(),
            slot: 2,
            spool_id: "spoolman:sm:spool:7".into(),
        }],
    };
    let inventory = Inventory {
        filaments: HashMap::from([(
            3,
            InventoryFilament {
                label: "Acme PLA · Night".into(),
                hex: Some("#112233".into()),
                material: Some("PLA".into()),
                name: Some("Night".into()),
                vendor: Some("Acme".into()),
            },
        )]),
        spools: vec![
            InventorySpool {
                id: 9,
                filament_id: 4,
                remaining_g: None,
                ..Default::default()
            },
            InventorySpool {
                id: 7,
                filament_id: 3,
                remaining_g: Some(812.9),
                initial_g: Some(1000.0),
                location: Some("Shelf A".into()),
                lot_nr: Some("L1".into()),
                comment: Some("dry".into()),
                last_used: Some("2026-12-01T10:00:00Z".into()),
            },
        ],
    };
    let inventories = HashMap::from([
        ("sm".to_owned(), Some(inventory)),
        ("down".to_owned(), None),
    ]);
    assert_eq!(
        integrations_to_read(&inputs)
            .iter()
            .map(|integration| integration.id.as_str())
            .collect::<Vec<_>>(),
        ["sm", "down"],
        "a disabled integration is never read"
    );
    let body = serde_json::to_value(fleet_spools(&inputs, &inventories)).unwrap();
    assert_eq!(
        body,
        json!({"kind": "ready",
        "integrations": [{"id": "sm", "status": "read"}, {"id": "off", "status": "disabled"},
                         {"id": "down", "status": "unreachable"}],
        "spools": [
            {"spool_id": "spoolman:sm:spool:7", "integration_id": "sm",
             "filament_id": "spoolman:sm:filament:3", "name": "Night", "vendor": "Acme",
             "material": "PLA", "color_hex": "#112233", "remaining_grams": 812,
             "initial_grams": 1000, "location": "Shelf A", "lot_nr": "L1", "comment": "dry",
             "last_used": "2026-12-01T10:00:00Z",
             "loaded_on": [{"printer_id": "p1", "printer_name": "Voron", "slot": 2}]},
            {"spool_id": "spoolman:sm:spool:9", "integration_id": "sm",
             "filament_id": "spoolman:sm:filament:4", "name": null, "vendor": null,
             "material": null, "color_hex": null, "remaining_grams": null,
             "initial_grams": null, "location": null, "lot_nr": null, "comment": null,
             "last_used": null, "loaded_on": []}
        ]})
    );
    assert_eq!(
        serde_json::to_value(fleet_spools(
            &SpoolInputs::Off(ModuleOffReason::DefaultOff),
            &HashMap::new()
        ))
        .unwrap(),
        json!({"kind": "module_off", "module": "spoolman", "reason": "default_off"})
    );
}

#[test]
fn gre_2226_grams_round_down_and_never_guess() {
    assert_eq!(grams(None), None);
    assert_eq!(grams(Some(500.9)), Some(500));
    assert_eq!(
        grams(Some(-3.5)),
        Some(0),
        "an overdrawn spool reads as empty"
    );
    assert_eq!(grams(Some(MAX_SAFE_GRAMS)), Some(9_007_199_254_740_991));
    for unknown in [
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        MAX_SAFE_GRAMS * 2.0,
    ] {
        assert_eq!(grams(Some(unknown)), None, "{unknown}");
    }
}
