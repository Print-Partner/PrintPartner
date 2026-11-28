use pp_services::kit::{
    AcceptedKitBundlePart, EditableKitRecipe, KitBundle, KitBundlePart, build_accepted_kit_bundle,
    source_refs::KitSourceRef,
};
use pp_storage::{
    build_graph::kit_recipe::{
        AcceptedKitPart, AcceptedKitRecipeCapture, EditableKitRecipeCapture, KitPart, KitRecipe,
        KitSource,
    },
    manifest_text::JsText,
};
use serde_json::{Value, json, value::RawValue};

pub fn project(capture: EditableKitRecipeCapture) -> serde_json::Result<EditableKitRecipe> {
    project_recipe(
        capture.recipe,
        capture
            .parts
            .into_iter()
            .map(part)
            .collect::<Result<_, _>>()?,
    )
}

pub fn encode_accepted(
    capture: AcceptedKitRecipeCapture,
    exported_at: &str,
) -> serde_json::Result<KitBundle> {
    let recipe = project_recipe(capture.recipe, Vec::new())?;
    let parts = capture
        .basis
        .into_iter()
        .flat_map(|basis| basis.parts)
        .map(project_accepted_part)
        .collect::<Result<Vec<_>, _>>()?;
    build_accepted_kit_bundle(&recipe, &parts, exported_at)
}

fn project_accepted_part(capture: AcceptedKitPart) -> serde_json::Result<AcceptedKitBundlePart> {
    Ok(AcceptedKitBundlePart {
        part: part(capture.part)?,
        print_units: capture.print_units,
    })
}

fn project_recipe(
    capture: KitRecipe,
    working_parts: Vec<KitBundlePart>,
) -> serde_json::Result<EditableKitRecipe> {
    let sources: Vec<Value> = capture.sources.into_iter().map(source).collect();
    let layers = capture
        .layers
        .into_iter()
        .map(|layer| {
            json!({
                "layer_order": layer.order,
                "layer_type": layer.kind,
                "project": layer.source_index.and_then(|index| sources.get(index)),
            })
        })
        .collect();
    let mut manifest = Vec::new();
    capture.manifest.write_json(&mut manifest);
    let kit_manifest = serde_json::from_slice(&manifest)?;
    Ok(EditableKitRecipe {
        profile_name: capture.name,
        order_number: capture.order_number,
        layers,
        sources,
        kit_manifest,
        working_parts,
    })
}

fn source(source: KitSource) -> Value {
    KitSourceRef {
        name: source.name,
        url: source.url,
        branch: source.branch,
        tag: source.tag,
        source_kind: source.kind,
        source_type: source.source_type,
        role: source.role,
        category: source.category.unwrap_or_else(|| "unassigned".to_owned()),
        import_rules: source.import_rules,
        manifest_community_slug: source.manifest_community_slug,
        layer_type: None,
    }
    .to_export_record()
}

fn part(part: KitPart) -> serde_json::Result<KitBundlePart> {
    Ok(KitBundlePart {
        match_key: part.match_key,
        relative_path: part.relative_path,
        filename: part.filename,
        source_layer: part.source_layer,
        status: part.status,
        role: part.role,
        filament_color_id: part.filament_color_id,
        filament_custom_hex: part.filament_custom_hex,
        quantity_inferred: part.quantity_inferred,
        quantity_override: part.quantity_override,
        quantity_effective: part.quantity_effective,
        included: part.included,
        notes: part.notes,
        geometry_same: part.geometry_same,
        requirement: part
            .manifest
            .requirement
            .map(|value| json_text(value.0))
            .transpose()?,
        option_group_id: part
            .manifest
            .option_group_id
            .map(|value| json_text(value.0))
            .transpose()?,
        manifest_source: part.manifest.manifest_source,
    })
}

fn json_text(text: JsText) -> serde_json::Result<Box<RawValue>> {
    let mut json = Vec::new();
    text.write_json(&mut json);
    serde_json::from_slice(&json)
}
