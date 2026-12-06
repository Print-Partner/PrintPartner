//! GRE-476: `ProductMcp` checks every `propose_*` call against the input
//! schema `tools/list` shows before any handler runs, and stages nothing for
//! arguments the schema refuses.
use super::create_build::{database, json_call, orders_on, pending};
use super::reads::pairs;
use super::*;

/// Refusal code of arguments the input schema rejects.
pub(super) const INVALID_ARGUMENTS: &str = "invalid_proposal_arguments";

/// Its schema still matches Node's until PR #2089 updates `tests/planning.rs`.
const DEFERRED: &str = "propose_update_build_brief";

fn staged(server: &McpServer) -> i64 {
    database(server)
        .query_row("SELECT count(*) FROM pending_actions", [], |row| row.get(0))
        .unwrap()
}

async fn listed(server: &McpServer, headers: &[(String, String)]) -> Vec<Value> {
    let list = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" });
    let (status, body, _) = server.post("/api/v1/mcp", &pairs(headers), &list).await;
    assert_eq!(status, 200, "{body}");
    mcp_rpc::rpc(&body)["result"]["tools"]
        .as_array()
        .unwrap()
        .clone()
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
            let mut out = Map::new();
            for key in schema["required"].as_array().into_iter().flatten() {
                let key = key.as_str().unwrap();
                out.insert(key.into(), sample(&schema["properties"][key]));
            }
            Value::Object(out)
        }
    }
}

/// Calls `tool` with `args`, expects the schema refusal, and returns its
/// field errors.
async fn refused(
    server: &McpServer,
    headers: &[(String, String)],
    tool: &str,
    args: Value,
) -> Vec<Value> {
    let before = staged(server);
    let (body, error) = json_call(server, headers, tool, args.clone()).await;
    assert!(error, "{tool} {args}: {body}");
    assert_eq!(body["ok"], false, "{body}");
    assert_eq!(body["code"], INVALID_ARGUMENTS, "{tool} {args}: {body}");
    assert_eq!(body["tool"], tool, "{body}");
    assert!(body["error"].is_string(), "{body}");
    assert_eq!(staged(server), before, "{tool} staged a row");
    body["field_errors"].as_array().unwrap().clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_proposals_refuse_bad_arguments_for_every_tool_and_stage_nothing() {
    let (server, headers) = orders_on().await;
    // A valid proposal stages, so the table exists and the count is real.
    let (body, error) = json_call(
        &server,
        &headers,
        "propose_add_custom_filament",
        json!({ "display_name": "Galaxy Black", "hex": "#1a1a1a" }),
    )
    .await;
    assert!(!error, "{body}");
    assert_eq!(staged(&server), 1);

    let tools: Vec<Value> = listed(&server, &headers)
        .await
        .into_iter()
        .filter(|tool| tool["name"].as_str().unwrap().starts_with("propose_"))
        .collect();
    assert_eq!(tools.len(), 26);
    for tool in &tools {
        let name = tool["name"].as_str().unwrap();
        let schema = &tool["inputSchema"];
        assert!(
            pp_services::mcp_domain::proposal_validation::validate(schema, &sample(schema))
                .is_empty(),
            "{name}: {}",
            sample(schema)
        );
        if name != DEFERRED {
            assert_eq!(schema["additionalProperties"], false, "{name}");
            let mut args = sample(schema);
            args["bogus_key"] = json!(1);
            let errors = refused(&server, &headers, name, args).await;
            assert_eq!(errors.len(), 1, "{name}: {errors:?}");
            assert_eq!(errors[0]["path"], "bogus_key");
            assert_eq!(errors[0]["code"], "unknown_key");
        }
        // The first declared property with a value of the wrong type.
        let (key, property) = schema["properties"]
            .as_object()
            .unwrap()
            .iter()
            .next()
            .unwrap();
        let takes_text = property["type"] == "string" || property["type"][0] == "string";
        let mut args = sample(schema);
        args[key] = if takes_text { json!(7) } else { json!("wrong") };
        let errors = refused(&server, &headers, name, args).await;
        assert_eq!(errors[0]["path"], key.as_str(), "{name}: {errors:?}");
        assert_eq!(errors[0]["code"], "invalid_type", "{name}: {errors:?}");
    }
    assert_eq!(pending(&server, &headers).await.len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_proposals_name_the_field_for_each_gre_476_payload_class() {
    let (server, headers) = orders_on().await;
    let parts = refused(
        &server,
        &headers,
        "propose_edit_plan_draft_parts",
        json!({ "plan_id": 1, "draft_id": 2, "parts": [{ "part_id": 4, "quantity": 2 }] }),
    )
    .await;
    assert_eq!(parts[0]["path"], "parts[0].quantity");
    assert_eq!(parts[0]["code"], "unknown_key");
    let message = parts[0]["message"].as_str().unwrap();
    assert!(
        message.contains("\"quantity\"") && message.contains("Did you mean \"quantity_override\"?"),
        "{message}"
    );

    let roles = refused(
        &server,
        &headers,
        "propose_set_build_source_roles",
        json!({ "plan_id": 1, "roles": [{ "evidence_id": "E1", "role": "base" }] }),
    )
    .await;
    assert_eq!(roles[0]["path"], "roles[0].role");
    assert_eq!(roles[0]["code"], "invalid_enum");
    assert!(
        roles[0]["message"]
            .as_str()
            .unwrap()
            .starts_with("Invalid source role: base")
    );

    // The brief update keeps Node's schema for now, which still refuses a
    // requirement that is not an object.
    let brief = refused(
        &server,
        &headers,
        DEFERRED,
        json!({ "plan_id": 1, "requirements": ["x"] }),
    )
    .await;
    assert_eq!(brief[0]["path"], "requirements[0]");
    assert_eq!(brief[0]["code"], "invalid_type");

    let checkoff = refused(
        &server,
        &headers,
        "propose_verify_printer_checkoff",
        json!({ "link_id": "l", "decisions": [{ "part_id": 1.5, "unit_index": 0, "result": "confirmed", "why": "x" }] }),
    )
    .await;
    let paths: Vec<&str> = checkoff
        .iter()
        .map(|e| e["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["decisions[0].part_id", "decisions[0].why"]);

    let sliced = refused(
        &server,
        &headers,
        "propose_import_3mf_checkoff",
        json!({ "plan_id": 1, "file": "a.3mf" }),
    )
    .await;
    assert_eq!(sliced[0]["path"], "file");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_valid_proposals_still_stage() {
    let (server, headers) = orders_on().await;
    for (tool, args) in [
        (
            "propose_create_build",
            json!({ "name": "Schema Build", "request": "A small frame", "urls": [] }),
        ),
        (
            "propose_add_custom_filament",
            json!({ "display_name": "Orange", "hex": "#ff6600", "product_line": "PLA" }),
        ),
    ] {
        let (body, error) = json_call(&server, &headers, tool, args).await;
        assert!(!error, "{tool}: {body}");
        assert_eq!(body["status"], "proposed", "{body}");
    }
    assert_eq!(staged(&server), 2);
}
