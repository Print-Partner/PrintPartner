//! Read the same optional addon documents as Node. Paths are installation
//! constants; no MCP argument chooses a filesystem path.
use super::super::yaml::{Document, Node};
use super::*;
use serde_json::{Value, json};
use std::sync::atomic::AtomicBool;
pub(crate) fn parse_yaml_value(bytes: &[u8]) -> Option<Value> {
    let flag = AtomicBool::new(false);
    let mut budget = PreparationBudget::new(&flag, Default::default()).ok()?;
    let doc = Document::parse(bytes, &mut budget).ok()?;
    fn value(
        doc: &Document,
        id: usize,
        depth: usize,
        budget: &mut PreparationBudget<'_>,
    ) -> ReadResult<Value> {
        budget.visit(depth)?;
        Ok(match doc.node(id, budget)? {
            Node::Null => Value::Null,
            Node::Bool(b) => json!(b),
            Node::Number(n) => {
                if n.is_finite()
                    && n.fract() == 0.0
                    && *n >= (i64::MIN as f64)
                    && *n <= (i64::MAX as f64)
                {
                    let integer = *n as i64;
                    if (integer as f64) == *n {
                        return Ok(json!(integer));
                    }
                }
                json!(n)
            }
            Node::String(s) => json!(String::from_utf16_lossy(s.units())),
            Node::Sequence(ids) => Value::Array(
                ids.iter()
                    .map(|id| value(doc, *id, depth + 1, budget))
                    .collect::<ReadResult<_>>()?,
            ),
            Node::Mapping(entries) => Value::Object(
                entries
                    .iter()
                    .map(|(k, id)| {
                        Ok((
                            String::from_utf16_lossy(k.units()),
                            value(doc, *id, depth + 1, budget)?,
                        ))
                    })
                    .collect::<ReadResult<_>>()?,
            ),
            Node::Alias(_) => return Err(super::super::observation::ReadFailure::InvalidDocument),
        })
    }
    value(&doc, doc.root, 0, &mut budget).ok()
}
fn read(path: &Path) -> Option<Value> {
    // Bound optional document input like the existing Source read port.
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > 1024 * 1024 {
        return None;
    }
    if path.extension().is_some_and(|s| s == "json") {
        serde_json::from_slice(&bytes).ok()
    } else {
        parse_yaml_value(&bytes)
    }
}
fn shipped_catalog() -> Value {
    parse_yaml_value(include_bytes!(
        // ast-grep-ignore: no-writer-family-literal -- Read-only addon evidence; no catalog or domain-pack writes.
        "../../../data/kit-catalog.yaml"
    ))
    .unwrap_or_default()
}

fn installed_catalog(data: &Path) -> Option<Value> {
    [
        // ast-grep-ignore: no-writer-family-literal -- Read-only addon evidence; no catalog or domain-pack writes.
        "kit-catalog.json",
        // ast-grep-ignore: no-writer-family-literal -- Read-only addon evidence; no catalog or domain-pack writes.
        "kit-catalog.yaml",
        // ast-grep-ignore: no-writer-family-literal -- Read-only addon evidence; no catalog or domain-pack writes.
        "manifests/kit-catalog.json",
        // ast-grep-ignore: no-writer-family-literal -- Read-only addon evidence; no catalog or domain-pack writes.
        "manifests/kit-catalog.yaml",
    ]
    .iter()
    .find_map(|p| read(&data.join(p)).filter(Value::is_object))
}

const SHIPPED_MERGE_CONFLICTS: &[u8] = include_bytes!(
    // ast-grep-ignore: no-writer-family-literal -- Read-only addon evidence; no catalog or domain-pack writes.
    "../../../data/assistant-domain/_global/merge_conflicts.yaml"
);

pub(crate) fn load_with_catalog(data: &Path, catalog_override: Option<Value>) -> Value {
    let shipped_catalog = shipped_catalog();
    let catalog = catalog_override
        .or_else(|| installed_catalog(data))
        .unwrap_or_else(|| shipped_catalog.clone());
    // ast-grep-ignore: no-writer-family-literal -- Read-only addon evidence; no catalog or domain-pack writes.
    let root = data.join("assistant-domain");
    let sources: Vec<_> = fs::read_dir(root.join("sources"))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|d| d.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|d| read(&d.path().join("compatibility.yaml")))
        .collect();
    let conflicts = read(&root.join("_global/merge_conflicts.yaml"))
        .unwrap_or_else(|| parse_yaml_value(SHIPPED_MERGE_CONFLICTS).unwrap_or_default());
    json!({"catalog":catalog,"default_catalog":shipped_catalog,"sources":sources,"merge_conflicts":conflicts})
}
