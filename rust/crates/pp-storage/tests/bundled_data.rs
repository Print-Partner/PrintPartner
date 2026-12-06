//! Verifies static runtime data embedded directly in `pp-storage`.

#[test]
fn bundled_filament_catalog_parses_non_empty_colors() {
    let parsed: serde_json::Value =
        serde_json::from_str(pp_storage::BUNDLED_FILAMENT_CATALOG_JSON).unwrap();
    let colors = parsed["colors"].as_array().unwrap();
    assert!(!colors.is_empty());
}
