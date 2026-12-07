//! Stage-time argument checks for `propose_*` tools (GRE-476).
//!
//! `catalog.json` is exported from Node and must stay byte-identical to it,
//! so the tightened Rust schemas live in `proposal_schemas.json`. Each one
//! keeps every property Node declares and adds `additionalProperties: false`,
//! item shapes and the enums the Rust handlers enforce. [`tighten`] swaps
//! them into the catalog, so `tools/list` shows exactly what [`check`]
//! enforces. `propose_update_build_brief` keeps Node's schema until the
//! `pp-api` planning tests owned by PR #2089 can change; its rows are still
//! checked at confirm.
//!
//! [`check`] runs before a proposal reaches its handler. A refusal is a
//! `ToolResult::error` with code `invalid_proposal_arguments` and one
//! `field_errors` entry per problem, and nothing is staged. The validator
//! covers the JSON Schema subset these schemas use: `type` (one or a list),
//! `properties`, `required`, `additionalProperties` (false or a schema),
//! `items`, `enum`, `oneOf`, `minLength`, `minimum`, `maximum` and
//! `uniqueItems`.

use super::ToolResult;
use serde_json::{Map, Value, json};
use std::fmt::Write as _;

/// Refusal code of a proposal whose arguments do not match its schema.
pub const CODE: &str = "invalid_proposal_arguments";

const SCHEMAS_JSON: &str = include_str!("proposal_schemas.json");

/// One schema violation. `path` is `$` for the arguments object, then
/// `field`, `field[0]` and `field[0].key` below it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldError {
    pub path: String,
    pub code: &'static str,
    pub message: String,
}

impl FieldError {
    fn to_json(&self) -> Value {
        json!({ "path": self.path, "code": self.code, "message": self.message })
    }
}

/// True for the catalog tools that only stage a proposal.
pub fn is_proposal_tool(name: &str) -> bool {
    name.starts_with("propose_") && super::is_product_tool(name)
}

/// Replaces each `propose_*` input schema in the parsed catalog with its
/// tightened version. A tool without one keeps Node's schema.
pub(super) fn tighten(catalog: &mut Map<String, Value>) {
    let Ok(Value::Object(mut schemas)) = serde_json::from_str::<Value>(SCHEMAS_JSON) else {
        return;
    };
    let Some(Value::Array(tools)) = catalog.get_mut("tools") else {
        return;
    };
    for tool in tools {
        let name = tool["name"].as_str().unwrap_or_default().to_owned();
        if let Some(schema) = schemas.remove(&name) {
            tool["inputSchema"] = schema;
        }
    }
}

/// The listed input schema of catalog tool `name`.
pub fn input_schema(name: &str) -> Option<&'static Value> {
    super::catalog_array("tools")
        .iter()
        .find(|tool| super::tool_name(tool) == name)
        .map(|tool| &tool["inputSchema"])
}

/// Checks `arguments` of proposal tool `name` against its catalog schema.
/// Tools that are not catalog proposals pass unchecked.
pub fn check(name: &str, arguments: &Value) -> Result<(), ToolResult> {
    match input_schema(name) {
        Some(schema) if is_proposal_tool(name) => check_against(name, schema, arguments),
        _ => Ok(()),
    }
}

/// Checks `arguments` against `schema` and builds the refusal for tool `name`.
pub fn check_against(name: &str, schema: &Value, arguments: &Value) -> Result<(), ToolResult> {
    let errors = validate(schema, arguments);
    let Some(first) = errors.first() else {
        return Ok(());
    };
    let mut error = format!("Invalid {name} arguments: {}", first.message);
    if errors.len() > 1 {
        let _ = write!(error, " ({} more)", errors.len() - 1);
    }
    Err(ToolResult::error(json!({
        "ok": false,
        "code": CODE,
        "tool": name,
        "error": error,
        "field_errors": errors.iter().map(FieldError::to_json).collect::<Vec<_>>(),
    })))
}

/// Every violation of `schema` by `value`, in document order.
pub fn validate(schema: &Value, value: &Value) -> Vec<FieldError> {
    let mut errors = Vec::new();
    walk(schema, value, "$", &mut errors);
    errors
}

fn child(path: &str, key: &str) -> String {
    if path == "$" {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    }
}

/// What the message calls the value: the schema `title`, else its path.
fn subject(schema: &Value, path: &str) -> String {
    match schema.get("title").and_then(Value::as_str) {
        Some(title) if path == "$" => title.to_owned(),
        Some(title) => format!("{title} at {path}"),
        None if path == "$" => "arguments".to_owned(),
        None => path.to_owned(),
    }
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_f64() => "number",
        Value::Number(_) => "integer",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn is_type(value: &Value, ty: &str) -> bool {
    match ty {
        "null" => value.is_null(),
        "boolean" => value.is_boolean(),
        // serde_json numbers are always finite.
        "number" => value.is_number(),
        "integer" => value
            .as_f64()
            .is_some_and(|n| value.is_i64() || value.is_u64() || n.fract() == 0.0),
        "string" => value.is_string(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        _ => true,
    }
}

fn types(schema: &Value) -> Vec<&str> {
    match schema.get("type") {
        Some(Value::String(ty)) => vec![ty.as_str()],
        Some(Value::Array(list)) => list.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

fn walk(schema: &Value, value: &Value, path: &str, errors: &mut Vec<FieldError>) {
    let push = |errors: &mut Vec<FieldError>, code, message| {
        errors.push(FieldError {
            path: path.to_owned(),
            code,
            message,
        });
    };
    let allowed = types(schema);
    if !allowed.is_empty() && !allowed.iter().any(|ty| is_type(value, ty)) {
        let message = if path == "$" {
            format!("arguments must be a JSON object, not {}", type_name(value))
        } else {
            format!(
                "{} must be {}, not {}",
                subject(schema, path),
                allowed.join(" or "),
                type_name(value)
            )
        };
        return push(errors, "invalid_type", message);
    }
    if let Some(Value::Array(options)) = schema.get("enum")
        && !options.contains(value)
    {
        let expected: Vec<String> = options
            .iter()
            .filter(|option| !option.is_null())
            .map(|option| {
                option
                    .as_str()
                    .map_or_else(|| option.to_string(), str::to_owned)
            })
            .collect();
        let label = schema.get("title").and_then(Value::as_str).map_or_else(
            || {
                path.rsplit(['.', ']'])
                    .next()
                    .unwrap_or(path)
                    .replace('_', " ")
            },
            str::to_owned,
        );
        let shown = value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned);
        let message = format!(
            "Invalid {label}: {shown} at {path}; expected one of {}",
            expected.join(", ")
        );
        return push(errors, "invalid_enum", message);
    }
    if let Some(Value::Array(options)) = schema.get("oneOf") {
        let matching = options
            .iter()
            .filter(|option| validate(option, value).is_empty())
            .count();
        if matching != 1 {
            let message = format!(
                "{} must match exactly one allowed shape",
                subject(schema, path)
            );
            return push(errors, "no_match", message);
        }
    }
    match value {
        Value::String(text) => {
            if let Some(min) = schema.get("minLength").and_then(Value::as_u64)
                && (text.chars().count() as u64) < min
            {
                let message = format!(
                    "{} must have at least {min} character(s)",
                    subject(schema, path)
                );
                push(errors, "too_short", message);
            }
        }
        Value::Number(number) => {
            let n = number.as_f64().unwrap_or_default();
            if let Some(min) = schema.get("minimum").and_then(Value::as_f64)
                && n < min
            {
                push(
                    errors,
                    "too_small",
                    format!("{} must be at least {min}", subject(schema, path)),
                );
            }
            if let Some(max) = schema.get("maximum").and_then(Value::as_f64)
                && n > max
            {
                push(
                    errors,
                    "too_large",
                    format!("{} must be at most {max}", subject(schema, path)),
                );
            }
        }
        Value::Array(items) => walk_array(schema, items, path, errors),
        Value::Object(fields) => walk_object(schema, fields, path, errors),
        Value::Null | Value::Bool(_) => {}
    }
}

fn walk_array(schema: &Value, items: &[Value], path: &str, errors: &mut Vec<FieldError>) {
    if schema.get("uniqueItems") == Some(&Value::Bool(true)) {
        for (index, item) in items.iter().enumerate() {
            if items[..index].contains(item) {
                errors.push(FieldError {
                    path: format!("{path}[{index}]"),
                    code: "duplicate_item",
                    message: format!("{path}[{index}] repeats an earlier item"),
                });
            }
        }
    }
    if let Some(item_schema) = schema.get("items") {
        for (index, item) in items.iter().enumerate() {
            walk(item_schema, item, &format!("{path}[{index}]"), errors);
        }
    }
}

fn walk_object(
    schema: &Value,
    fields: &Map<String, Value>,
    path: &str,
    errors: &mut Vec<FieldError>,
) {
    let empty = Map::new();
    let properties = schema
        .get("properties")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    for key in schema
        .get("required")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if !fields.contains_key(key) {
            errors.push(FieldError {
                path: child(path, key),
                code: "required",
                message: format!(
                    "Missing required key \"{key}\" in {}",
                    subject(schema, path)
                ),
            });
        }
    }
    for (key, value) in fields {
        let at = child(path, key);
        if let Some(property) = properties.get(key) {
            walk(property, value, &at, errors);
            continue;
        }
        match schema.get("additionalProperties") {
            Some(Value::Bool(false)) => errors.push(FieldError {
                message: unknown_key(schema, path, key, properties),
                path: at,
                code: "unknown_key",
            }),
            Some(extra @ Value::Object(_)) => walk(extra, value, &at, errors),
            _ => {}
        }
    }
}

fn unknown_key(schema: &Value, path: &str, key: &str, properties: &Map<String, Value>) -> String {
    let accepted: Vec<&str> = properties.keys().map(String::as_str).collect();
    let mut message = format!("Unknown key \"{key}\" in {}", subject(schema, path));
    if accepted.is_empty() {
        message.push_str("; it accepts no keys");
    } else {
        let _ = write!(message, "; accepted keys: {}", accepted.join(", "));
    }
    let lower = key.to_ascii_lowercase();
    if let Some(hint) = accepted
        .iter()
        .find(|known| lower.len() >= 3 && (known.starts_with(&lower) || lower.starts_with(*known)))
    {
        let _ = write!(message, ". Did you mean \"{hint}\"?");
    }
    message
}
