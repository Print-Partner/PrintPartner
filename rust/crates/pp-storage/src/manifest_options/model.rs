use super::ManifestInputDetail;
use super::json::{self, JsText, JsonError, JsonLimit, JsonValue, OrderedObject};
use crate::manifest_text::{OptionGroupId, VariantId};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct KitManifest {
    name: Option<JsText>,
    layers: Vec<JsText>,
    base_source_id: Option<JsText>,
    addon_source_ids: Vec<JsText>,
    selections: OrderedObject<Selection>,
    include: Vec<JsText>,
    exclude: Vec<JsText>,
    replacements: OrderedObject<JsText>,
    choice_tree: Vec<JsonValue>,
    category_links: Vec<JsonValue>,
}

#[derive(Debug, Clone, PartialEq)]
enum Selection {
    Scalar(JsText),
    Array(Vec<JsText>),
}

impl Selection {
    fn values(&self) -> Box<dyn Iterator<Item = &JsText> + '_> {
        match self {
            Self::Scalar(value) => Box::new(std::iter::once(value)),
            Self::Array(values) => Box::new(values.iter()),
        }
    }

    fn write_json(&self, output: &mut Vec<u8>) {
        match self {
            Self::Scalar(value) => value.write_json(output),
            Self::Array(values) => write_text_array(values, output),
        }
    }
}

impl KitManifest {
    pub fn from_request(bytes: &[u8]) -> Result<Self, ManifestInputDetail> {
        // Node's Fastify leaves an empty body without a content type undefined.
        if bytes.is_empty() {
            return Err("kit is required".into());
        }
        let value = json::parse(bytes).map_err(request_error)?;
        let JsonValue::Object(wrapper) = value else {
            return Err("kit is required".into());
        };
        let Some(value) = wrapper.get("kit") else {
            return Err("kit is required".into());
        };
        let JsonValue::Object(kit) = value else {
            return Err("kit must be an object".into());
        };
        parse_kit(kit)
    }

    pub fn from_stored(raw: &str) -> Result<KitManifest, ManifestInputDetail> {
        let value = json::parse(raw.as_bytes()).map_err(stored_error)?;
        let JsonValue::Object(kit) = value else {
            return Err("stored kit is malformed".into());
        };
        parse_kit(&kit).map_err(|_| "stored kit is malformed".into())
    }

    pub(super) fn from_stored_or_empty(value: JsonValue) -> KitManifest {
        match value {
            JsonValue::Object(kit) => parse_kit(&kit).unwrap_or_default(),
            _ => KitManifest::default(),
        }
    }
}

fn request_error(error: JsonError) -> ManifestInputDetail {
    match error {
        JsonError::Syntax => "Request is invalid".into(),
        JsonError::Limit(JsonLimit::Bytes) => "Request body too large".into(),
        JsonError::Limit(JsonLimit::Depth) => "kit JSON exceeds the supported depth limit".into(),
        JsonError::Limit(JsonLimit::Nodes) => "kit JSON exceeds the supported node limit".into(),
    }
}

fn stored_error(error: JsonError) -> ManifestInputDetail {
    match error {
        JsonError::Syntax => "stored kit is malformed".into(),
        JsonError::Limit(JsonLimit::Bytes) => "stored kit exceeds the supported byte limit".into(),
        JsonError::Limit(JsonLimit::Depth) => "stored kit exceeds the supported depth limit".into(),
        JsonError::Limit(JsonLimit::Nodes) => "stored kit exceeds the supported node limit".into(),
    }
}

fn parse_kit(object: &OrderedObject<JsonValue>) -> Result<KitManifest, ManifestInputDetail> {
    Ok(KitManifest {
        name: nullable_text(object, "name")?,
        layers: text_array(object, "layers")?,
        base_source_id: nullable_text(object, "base_source_id")?,
        addon_source_ids: text_array(object, "addon_source_ids")?,
        selections: selections(object)?,
        include: text_array(object, "include")?,
        exclude: text_array(object, "exclude")?,
        replacements: replacements(object)?,
        choice_tree: dynamic_array(object, "choice_tree")?,
        category_links: dynamic_array(object, "category_links")?,
    })
}

fn nullable_text(
    object: &OrderedObject<JsonValue>,
    key: &str,
) -> Result<Option<JsText>, ManifestInputDetail> {
    match object.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::Text(value)) => Ok(Some(value.clone())),
        Some(_) => Err(format!("kit.{key} must be a string or null").into()),
    }
}

fn text_array(
    object: &OrderedObject<JsonValue>,
    key: &str,
) -> Result<Vec<JsText>, ManifestInputDetail> {
    match object.get(key) {
        None => Ok(Vec::new()),
        Some(JsonValue::Array(values)) => values
            .iter()
            .map(|value| match value {
                JsonValue::Text(value) => Ok(value.clone()),
                _ => Err(format!("kit.{key} must be an array of strings").into()),
            })
            .collect(),
        Some(_) => Err(format!("kit.{key} must be an array of strings").into()),
    }
}

fn selections(
    object: &OrderedObject<JsonValue>,
) -> Result<OrderedObject<Selection>, ManifestInputDetail> {
    let Some(value) = object.get("selections") else {
        return Ok(OrderedObject::default());
    };
    let JsonValue::Object(groups) = value else {
        return Err("kit.selections must be an object".into());
    };
    let mut output = OrderedObject::default();
    // Node's parseManifestSelections: every entry must be a nonblank string
    // before duplicates are checked, and each refusal names its path.
    for (group, value) in groups.iter() {
        if group.is_ecmascript_blank() {
            return Err("kit.selections group ids must not be empty".into());
        }
        let selection =
            match value {
                JsonValue::Array(values) => {
                    let mut normalized = Vec::with_capacity(values.len());
                    for (index, value) in values.iter().enumerate() {
                        normalized.push(variant(value).ok_or_else(|| {
                            ManifestInputDetail::group(
                                group,
                                &format!("[{index}] must be a non-empty string"),
                            )
                        })?);
                    }
                    let mut unique = BTreeSet::new();
                    if !normalized
                        .iter()
                        .all(|value| unique.insert(value.units().to_vec()))
                    {
                        return Err(ManifestInputDetail::group(
                            group,
                            " must not contain duplicate variant ids",
                        ));
                    }
                    Selection::Array(normalized)
                }
                value => Selection::Scalar(variant(value).ok_or_else(|| {
                    ManifestInputDetail::group(group, " must be a non-empty string")
                })?),
            };
        output.insert(group.clone(), selection);
    }
    Ok(output)
}

/// A variant id: a string that is not blank after an ECMAScript trim.
fn variant(value: &JsonValue) -> Option<JsText> {
    let JsonValue::Text(value) = value else {
        return None;
    };
    let value = value.clone().trim_ecmascript();
    (!value.units().is_empty()).then_some(value)
}

fn replacements(
    object: &OrderedObject<JsonValue>,
) -> Result<OrderedObject<JsText>, ManifestInputDetail> {
    let Some(value) = object.get("replacements") else {
        return Ok(OrderedObject::default());
    };
    let JsonValue::Object(values) = value else {
        return Err("kit.replacements must be an object".into());
    };
    let mut output = OrderedObject::default();
    for (key, value) in values.iter() {
        let JsonValue::Text(value) = value else {
            return Err(ManifestInputDetail::keyed(
                "kit.replacements.",
                key,
                " must be a string",
            ));
        };
        output.insert(key.clone(), value.clone());
    }
    Ok(output)
}

fn dynamic_array(
    object: &OrderedObject<JsonValue>,
    key: &str,
) -> Result<Vec<JsonValue>, ManifestInputDetail> {
    match object.get(key) {
        None => Ok(Vec::new()),
        Some(JsonValue::Array(values)) => Ok(values.clone()),
        Some(_) => Err(format!("kit.{key} must be an array").into()),
    }
}

impl KitManifest {
    pub fn selection_projection(&self) -> Vec<(OptionGroupId, Vec<VariantId>)> {
        self.selections
            .iter()
            .map(|(group, selection)| {
                (
                    OptionGroupId(group.clone()),
                    selection
                        .values()
                        .map(|value| VariantId(value.clone()))
                        .collect(),
                )
            })
            .collect()
    }

    pub(super) fn insert_default_selection(
        &mut self,
        group: OptionGroupId,
        values: Vec<VariantId>,
        scalar: bool,
    ) {
        if self.selections.iter().any(|(key, _)| *key == group.0) {
            return;
        }
        let selection = match values.as_slice() {
            [value] if scalar => Selection::Scalar(value.0.clone()),
            _ => Selection::Array(values.into_iter().map(|value| value.0).collect()),
        };
        self.selections.insert(group.0, selection);
    }

    pub(crate) fn set_catalog_selections(
        &mut self,
        selections: &std::collections::BTreeMap<String, crate::kit_catalog::SelectionValue>,
    ) {
        let mut next = OrderedObject::default();
        for (group, value) in selections {
            let entry = match value {
                crate::kit_catalog::SelectionValue::Single(id) => {
                    Selection::Scalar(JsText::scalar(crate::read_model::views::js_trim(id)))
                }
                crate::kit_catalog::SelectionValue::Multiple(ids) => Selection::Array(
                    ids.iter()
                        .map(|id| JsText::scalar(crate::read_model::views::js_trim(id)))
                        .collect(),
                ),
            };
            next.insert(JsText::scalar(group), entry);
        }
        self.selections = next;
    }

    pub(crate) fn merge_excludes(&mut self, excludes: &[String]) -> Option<Vec<String>> {
        let incoming: Vec<String> = excludes
            .iter()
            .map(|value| crate::read_model::views::js_trim(value).to_owned())
            .filter(|value| !value.is_empty())
            .collect();
        if incoming.is_empty() {
            return None;
        }
        let mut merged = Vec::new();
        for value in self
            .exclude
            .iter()
            .cloned()
            .chain(incoming.into_iter().map(|value| JsText::scalar(&value)))
        {
            if !merged.contains(&value) {
                merged.push(value);
            }
        }
        self.exclude = merged;
        Some(
            self.exclude
                .iter()
                .map(|value| String::from_utf16_lossy(value.units()))
                .collect(),
        )
    }

    pub(super) fn write_selections_json(&self, output: &mut Vec<u8>) {
        self.selections
            .write_json(output, |selection, output| selection.write_json(output));
    }

    pub fn write_json(&self, output: &mut Vec<u8>) {
        output.push(b'{');
        write_key("name", output);
        write_nullable_text(self.name.as_ref(), output);
        output.push(b',');
        write_key("layers", output);
        write_text_array(&self.layers, output);
        output.push(b',');
        write_key("base_source_id", output);
        write_nullable_text(self.base_source_id.as_ref(), output);
        output.push(b',');
        write_key("addon_source_ids", output);
        write_text_array(&self.addon_source_ids, output);
        output.push(b',');
        write_key("selections", output);
        self.write_selections_json(output);
        output.push(b',');
        write_key("include", output);
        write_text_array(&self.include, output);
        output.push(b',');
        write_key("exclude", output);
        write_text_array(&self.exclude, output);
        output.push(b',');
        write_key("replacements", output);
        self.replacements
            .write_json(output, |value, output| value.write_json(output));
        output.push(b',');
        write_key("choice_tree", output);
        write_dynamic_array(&self.choice_tree, output);
        output.push(b',');
        write_key("category_links", output);
        write_dynamic_array(&self.category_links, output);
        output.push(b'}');
    }
}

fn write_key(key: &str, output: &mut Vec<u8>) {
    JsText::scalar(key).write_json(output);
    output.push(b':');
}

fn write_nullable_text(value: Option<&JsText>, output: &mut Vec<u8>) {
    match value {
        Some(value) => value.write_json(output),
        None => output.extend_from_slice(b"null"),
    }
}

fn write_text_array(values: &[JsText], output: &mut Vec<u8>) {
    output.push(b'[');
    for (index, value) in values.iter().enumerate() {
        if index > 0 {
            output.push(b',');
        }
        value.write_json(output);
    }
    output.push(b']');
}

fn write_dynamic_array(values: &[JsonValue], output: &mut Vec<u8>) {
    output.push(b'[');
    for (index, value) in values.iter().enumerate() {
        if index > 0 {
            output.push(b',');
        }
        value.write_json(output);
    }
    output.push(b']');
}
