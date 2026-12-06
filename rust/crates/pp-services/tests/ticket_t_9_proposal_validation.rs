//! GRE-476 (PP-T9): stage-time schema validation of `propose_*` arguments.
//!
//! [`McpSession`] checks each proposal against the schema `tools/list` shows
//! and refuses a mismatch with field errors before the domain port runs, so
//! nothing becomes pending.

use pp_services::mcp_domain::proposal_validation::{self, CODE, input_schema, validate};
use pp_services::mcp_domain::{McpSession, UnportedDomain};
use serde_json::{Value, json};

/// Keeps Node's schema until PR #2089 updates `pp-api`'s planning tests.
const DEFERRED: &str = "propose_update_build_brief";

fn proposal_tools() -> Vec<(String, Value)> {
    let listed = McpSession::new(UnportedDomain, None).list_tools().unwrap();
    listed["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|tool| tool["name"].as_str().unwrap().starts_with("propose_"))
        .map(|tool| {
            (
                tool["name"].as_str().unwrap().to_owned(),
                tool["inputSchema"].clone(),
            )
        })
        .collect()
}

/// The smallest arguments `schema` accepts: each required key, recursively.
fn sample(schema: &Value) -> Value {
    if let Some(first) = schema["enum"].as_array().and_then(|e| e.first()) {
        return first.clone();
    }
    let ty = match &schema["type"] {
        Value::Array(types) => types[0].as_str().unwrap(),
        ty => ty.as_str().unwrap_or("object"),
    };
    match ty {
        "string" => json!("x"),
        "number" | "integer" => json!(1),
        "boolean" => json!(true),
        "array" => json!([]),
        _ => {
            let mut out = serde_json::Map::new();
            for key in schema["required"].as_array().into_iter().flatten() {
                let key = key.as_str().unwrap();
                out.insert(key.into(), sample(&schema["properties"][key]));
            }
            Value::Object(out)
        }
    }
}

/// Calls `tool` on a fresh session; expects the schema refusal and that
/// nothing is pending. Returns the field errors.
fn refused(tool: &str, args: Value) -> Vec<Value> {
    let session = McpSession::new(UnportedDomain, None);
    let result = session.call_tool(tool, &args).unwrap();
    assert!(result.is_error, "{tool} {args}: {}", result.text);
    let body: Value = serde_json::from_str(&result.text).unwrap();
    assert_eq!(body["ok"], false);
    assert_eq!(body["code"], CODE, "{tool} {args}: {body}");
    assert_eq!(body["tool"], tool);
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .starts_with(&format!("Invalid {tool} arguments: "))
    );
    assert!(session.pending_ids().is_empty());
    let errors = body["field_errors"].as_array().unwrap().clone();
    for error in &errors {
        let keys: Vec<&String> = error.as_object().unwrap().keys().collect();
        assert_eq!(keys.len(), 3, "{error}");
        assert!(
            error["path"].is_string() && error["code"].is_string() && error["message"].is_string()
        );
    }
    errors
}

#[test]
fn ticket_t_9_every_proposal_tool_lists_a_closed_schema_and_refuses_unknown_keys() {
    let tools = proposal_tools();
    assert_eq!(tools.len(), 26);
    for (name, schema) in &tools {
        assert!(proposal_validation::is_proposal_tool(name));
        assert_eq!(input_schema(name), Some(schema));
        let valid = sample(schema);
        assert!(validate(schema, &valid).is_empty(), "{name}: {valid}");
        // A valid payload reaches the port, which has no Rust port here.
        let passed = McpSession::new(UnportedDomain, None)
            .call_tool(name, &valid)
            .unwrap();
        assert!(!passed.text.contains(CODE), "{name}: {}", passed.text);

        let errors = refused(name, json!(["not", "an", "object"]));
        assert_eq!(errors[0]["path"], "$");
        assert_eq!(errors[0]["code"], "invalid_type");
        assert_eq!(
            errors[0]["message"],
            "arguments must be a JSON object, not array"
        );
        if name == DEFERRED {
            assert_eq!(schema.get("additionalProperties"), None);
            continue;
        }
        assert_eq!(schema["additionalProperties"], false, "{name}");
        let mut extra = valid.clone();
        extra["unexpected"] = json!(true);
        let errors = refused(name, extra);
        assert_eq!(errors.len(), 1, "{name}: {errors:?}");
        assert_eq!(errors[0]["path"], "unexpected");
        assert_eq!(errors[0]["code"], "unknown_key");
    }
}

#[test]
fn ticket_t_9_valid_custom_filament_still_stages() {
    let session = McpSession::new(UnportedDomain, None);
    let result = session
        .call_tool(
            "propose_add_custom_filament",
            &json!({ "display_name": "Galaxy Black", "hex": "#1a1a1a", "product_line": "PLA" }),
        )
        .unwrap();
    assert!(!result.is_error, "{}", result.text);
    assert_eq!(session.pending_ids().len(), 1);
}

#[test]
fn ticket_t_9_quantity_is_refused_with_a_hint_toward_quantity_override() {
    let errors = refused(
        "propose_edit_plan_draft_parts",
        json!({ "plan_id": 1, "draft_id": 2, "parts": [{ "part_id": 4, "quantity": 2 }] }),
    );
    assert_eq!(
        errors,
        [json!({
            "path": "parts[0].quantity",
            "code": "unknown_key",
            "message": "Unknown key \"quantity\" in Part edit at parts[0]; accepted keys: part_id, included, quantity_override. Did you mean \"quantity_override\"?",
        })]
    );
    // quantity_override is an integer from 1 to 10,000 or null.
    let schema = input_schema("propose_edit_plan_draft_parts").unwrap();
    for (value, code) in [
        (json!(0), "too_small"),
        (json!(10_001), "too_large"),
        (json!(1.5), "invalid_type"),
    ] {
        let errors = validate(
            schema,
            &json!({ "plan_id": 1, "draft_id": 2, "parts": [{ "part_id": 4, "quantity_override": value }] }),
        );
        assert_eq!(errors[0].code, code, "{value}");
    }
    let accepted = json!({ "plan_id": 1, "draft_id": 2, "parts": [{ "part_id": 4, "quantity_override": null }, { "part_id": 5, "quantity_override": 2.0 }] });
    assert!(validate(schema, &accepted).is_empty());
}

#[test]
fn ticket_t_9_base_is_not_a_build_source_role() {
    let errors = refused(
        "propose_set_build_source_roles",
        json!({ "plan_id": 1, "roles": [{ "evidence_id": "E1", "role": "base" }] }),
    );
    assert_eq!(errors[0]["path"], "roles[0].role");
    assert_eq!(errors[0]["code"], "invalid_enum");
    assert_eq!(
        errors[0]["message"],
        "Invalid source role: base at roles[0].role; expected one of structural_base, overlay, addon, evidence"
    );
    // A Library Source may still have the role "base".
    let schema = input_schema("propose_add_source").unwrap();
    assert!(validate(schema, &json!({ "name": "Kit", "role": "base" })).is_empty());
}

#[test]
fn ticket_t_9_malformed_requirement_is_refused() {
    let errors = refused(
        DEFERRED,
        json!({ "plan_id": 1, "requirements": ["key=value"] }),
    );
    assert_eq!(errors[0]["path"], "requirements[0]");
    assert_eq!(errors[0]["code"], "invalid_type");
    assert_eq!(
        errors[0]["message"],
        "requirements[0] must be object, not string"
    );
}

#[test]
fn ticket_t_9_node_validation_shapes_get_field_errors() {
    // Missing required keys, in schema order.
    let errors = refused("propose_resolve_build_differences", json!({ "plan_id": 1 }));
    let paths: Vec<&str> = errors.iter().map(|e| e["path"].as_str().unwrap()).collect();
    assert_eq!(paths, ["group_id", "resolution", "rationale"]);
    assert!(errors.iter().all(|e| e["code"] == "required"));
    // Wrong type and invalid enum.
    let errors = refused(
        "propose_resolve_build_differences",
        json!({ "plan_id": "1", "group_id": "g", "resolution": "pick", "rationale": "r" }),
    );
    assert_eq!(
        errors[0],
        json!({ "path": "plan_id", "code": "invalid_type", "message": "plan_id must be number, not string" })
    );
    assert_eq!(errors[1]["code"], "invalid_enum");
    // Nested unknown keys and required keys.
    let errors = refused(
        "propose_assign_role_filament",
        json!({ "plan_id": 1, "assignment": { "role": "accent", "inventory_kind": "catalog", "colour": "#000000" } }),
    );
    let found: Vec<(&str, &str)> = errors
        .iter()
        .map(|e| (e["path"].as_str().unwrap(), e["code"].as_str().unwrap()))
        .collect();
    assert_eq!(
        found,
        [
            ("assignment.color_hex", "required"),
            ("assignment.colour", "unknown_key")
        ]
    );
    // oneOf, minLength and uniqueItems in option_groups.
    let schema = input_schema("propose_source_mapping").unwrap();
    for groups in [
        json!({ "g": "" }),
        json!({ "g": ["a", "a"] }),
        json!({ "g": 3 }),
    ] {
        let errors = validate(
            schema,
            &json!({ "category": "Mods", "option_groups": groups }),
        );
        assert_eq!(errors.len(), 1, "{groups}: {errors:?}");
        assert_eq!(errors[0].code, "no_match");
        assert_eq!(errors[0].path, "option_groups.g");
    }
    let groups = json!({ "category": "Mods", "source_id": 3, "option_groups": { "mount": "a", "extras": ["b", "c"] } });
    assert!(validate(schema, &groups).is_empty());
}

#[test]
fn ticket_t_9_tools_that_are_not_proposals_are_unchecked() {
    assert!(proposal_validation::check("list_plans", &json!("x")).is_ok());
    assert!(proposal_validation::check("propose_nothing", &json!("x")).is_ok());
    let session = McpSession::new(UnportedDomain, None);
    let result = session.call_tool("propose_nothing", &json!({})).unwrap();
    assert_eq!(result.text, r#"{"error":"Unknown tool: propose_nothing"}"#);
}
