//! Node's addon replacement warnings over captured domain-pack documents.
use super::interaction_graph::replacements_when_adding;
use serde_json::{Value, json};
pub(crate) fn trim(s: &str) -> &str {
    s.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}')
}
pub(crate) fn list(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| {
            if v.is_string() {
                Some(super::js_string(v))
            } else {
                ["base", "source", "name"]
                    .iter()
                    .find_map(|k| v.get(*k).filter(|v| !v.is_null()).map(super::js_string))
            }
        })
        .map(|s| trim(&s).to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}
fn prose_parts(line: &str) -> Vec<(String, Option<String>)> {
    let line = trim(line);
    let Ok(paths) = regress::Regex::with_flags(r"[\w./-]+\.stl", "i") else {
        return Vec::new();
    };
    let first = |s: &str| {
        paths
            .find(s)
            .map(|m| s[m.range()].to_owned())
            .unwrap_or_else(|| s.to_owned())
    };
    let arrow = [
        line.find("->").map(|i| (i, 2)),
        line.find('→').map(|i| (i, 3)),
    ]
    .into_iter()
    .flatten()
    .filter(|(i, n)| *i > 0 && *i + *n < line.len())
    .min_by_key(|(i, _)| *i);
    if let Some((i, n)) = arrow {
        let (from, to) = (&line[..i], &line[i + n..]);
        return vec![(first(trim(from)), Some(first(trim(to))))];
    }
    paths
        .find_iter(line)
        .take(3)
        .map(|m| (line[m.range()].to_owned(), None))
        .collect()
}
pub(crate) fn parts(row: &Value) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    for part in row["replaces_parts"].as_array().into_iter().flatten() {
        if let Some(line) = part.as_str() {
            out.extend(prose_parts(line));
            continue;
        }
        let from = part
            .get("from_slug_or_path")
            .filter(|v| !v.is_null())
            .or_else(|| part.get("from"))
            .filter(|v| !v.is_null())
            .map(super::js_string)
            .unwrap_or_default();
        if trim(&from).is_empty() {
            continue;
        }
        let to = part
            .get("to_slug_or_path")
            .filter(|v| !v.is_null())
            .or_else(|| part.get("to"))
            .filter(|v| !v.is_null())
            .map(super::js_string);
        out.push((trim(&from).into(), to));
    }
    if out.is_empty() {
        for line in list(&row["replaces"]) {
            out.extend(prose_parts(&line));
        }
    }
    out
}
pub(crate) fn unique(items: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    for item in items {
        if !out.contains(&item) {
            out.push(item);
        }
    }
    out
}
pub(crate) struct Source {
    pub(crate) name: String,
    pub(crate) raw_conflicts: Vec<String>,
    pub(crate) conflicts: Vec<String>,
    pub(crate) slots: Vec<String>,
    pub(crate) not_for: Vec<String>,
    pub(crate) parts: Vec<(String, Option<String>)>,
    pub(crate) replaces: Vec<String>,
    pub(crate) kind: Option<String>,
    pub(crate) attaches_to_bases: Vec<String>,
    pub(crate) catalog_category: Option<String>,
    pub(crate) catalog_slot: Option<String>,
}
fn source_name(row: &Value) -> Option<&str> {
    row["source_name"]
        .as_str()
        .or_else(|| row["name"].as_str())
        .map(trim)
        .filter(|s| !s.is_empty())
}
pub(crate) fn explain(name: &str, docs: &Value) -> Option<Source> {
    let rows = docs["sources"].as_array();
    let row = rows
        .into_iter()
        .flatten()
        .find(|r| source_name(r) == Some(name))
        .or_else(|| {
            rows.into_iter()
                .flatten()
                .find(|r| source_name(r).is_some_and(|s| s.to_lowercase() == name.to_lowercase()))
        });
    let resolved = row.and_then(source_name).unwrap_or(name);
    let mut conflicts = Vec::new();
    let mut slots = Vec::new();
    let category = docs["catalog"]["addon_categories"]
        .as_object()
        .and_then(|cats| {
            cats.iter()
                .filter(|(_, c)| c["rule"] == "pick_one")
                .rfind(|(_, c)| {
                    c["sources"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|s| s["name"] == resolved)
                })
        });
    if row.is_none() && category.is_none() {
        return None;
    }
    let has_row = row.is_some();
    let empty = Value::Null;
    let row = row.unwrap_or(&empty);
    conflicts.extend(list(&row["conflicts_with"]));
    conflicts.extend(list(&row["conflicts"]));
    let raw_conflicts = unique(conflicts.clone());
    slots.extend(list(
        row.get("replaces_slots")
            .filter(|v| !v.is_null())
            .unwrap_or(&row["slots"]),
    ));
    if slots.is_empty() {
        let kind = row["kind"].as_str().unwrap_or_default().to_lowercase();
        for (needle, slot) in [
            ("probe", "probe"),
            ("toolhead", "toolhead"),
            ("extruder", "extruder"),
            ("electronics", "controller"),
            ("controller", "controller"),
        ] {
            if kind.contains(needle) {
                slots.push(slot.into());
                break;
            }
        }
    }
    if slots.is_empty() {
        let prose = list(&row["replaces"]).join(" ").to_lowercase();
        if prose.contains("probe")
            || prose.contains("zendstop")
            || prose.contains("z_endstop")
            || prose.contains("z-endstop")
            || prose.contains("z endstop")
        {
            slots.push("probe".into());
        }
        if prose.contains("inlet") {
            slots.push("power_inlet".into());
        }
    }
    let (catalog_category, catalog_slot) = if let Some((id, cat)) = category {
        conflicts.extend(
            cat["sources"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|s| s["name"].as_str())
                .filter(|s| *s != resolved)
                .map(str::to_owned),
        );
        let slot = docs["catalog"]["addon_categories"][id]["replaces_slot"]
            .as_str()
            .unwrap_or(id)
            .to_owned();
        slots.push(slot.clone());
        (Some(id.clone()), Some(slot))
    } else {
        (None, None)
    };
    let attaches_to_bases = unique(
        row.get("attaches_to")
            .filter(|v| !v.is_null())
            .unwrap_or(&row["attaches_to_bases"])
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| {
                if v.is_string() {
                    Some(super::js_string(v))
                } else {
                    v.get("base").filter(|x| !x.is_null()).map(super::js_string)
                }
            })
            .map(|s| trim(&s).to_owned())
            .filter(|s| !s.is_empty())
            .chain(list(&row["attaches_to_bases"])),
    );
    let kind = has_row
        .then(|| {
            row.get("kind")
                .filter(|v| !v.is_null())
                .map(|v| trim(&super::js_string(v)).to_owned())
        })
        .flatten();
    Some(Source {
        name: resolved.into(),
        raw_conflicts,
        conflicts: unique(conflicts),
        slots: unique(slots),
        not_for: list(&row["not_for"]),
        parts: parts(row),
        replaces: list(&row["replaces"]),
        kind,
        attaches_to_bases,
        catalog_category,
        catalog_slot,
    })
}
pub fn check(name: &str, layers: &[String], docs: &Value) -> Value {
    serde_json::to_value(replacements_when_adding(name, layers, docs))
        .unwrap_or_else(|_| json!({"warnings":[],"suggested_excludes":[],"conflicts":[]}))
}
#[test]
fn addon_compatibility_preserves_node_aliases_and_category_order() {
    let docs = json!({"sources":[{"source_name":" A ","replaces_slots":null,"slots":["explicit"],"replaces_parts":[{"from":null}]},{"source_name":"Z","replaces":["zendstop"]}],"catalog":{"addon_categories":{"first":{"rule":"pick_one","sources":[{"name":"A"},{"name":"Early"}]},"toolhead":{"rule":"pick_one","replaces_slot":"custom_head","sources":[{"name":"A"},{"name":"Late"}]}}},"default_catalog":{"addon_categories":{"toolhead":{"replaces_slot":"shipped_head"}}}});
    let source = explain("A", &docs).unwrap();
    assert_eq!(source.name, "A");
    assert_eq!(source.slots, ["explicit", "custom_head"]);
    assert_eq!(source.conflicts, ["Late"]);
    assert!(source.parts.is_empty());
    assert_eq!(explain("Z", &docs).unwrap().slots, ["probe"]);
    assert_eq!(
        prose_parts("A → B -> C"),
        vec![("A".into(), Some("B -> C".into()))]
    );
    assert_eq!(
        prose_parts("A -> B → C"),
        vec![("A".into(), Some("B → C".into()))]
    );
}
