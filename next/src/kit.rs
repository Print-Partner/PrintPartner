use crate::{domain::*, error::*, web::Host};
use axum::{
    Json,
    extract::{Path, State as App},
    http::HeaderMap,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;
#[derive(Default, Deserialize)]
#[serde(default)]
struct Kit {
    kit: String,
    size: String,
    variant: String,
    options: Map<String>,
    #[serde(alias = "parts")]
    rules: Vec<Rule>,
    #[serde(alias = "steps")]
    phases: Vec<Phase>,
}
#[derive(Deserialize)]
struct Rule {
    #[serde(rename = "match", alias = "path", alias = "glob", alias = "pattern")]
    pattern: String,
    name: Option<String>,
    orientation: Option<i16>,
    quantity: Option<u32>,
    role: Option<String>,
    slot: Option<String>,
    material: Option<String>,
    color: Option<String>,
    grams: Option<f64>,
    minutes: Option<u32>,
    requirement: Option<String>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct Phase {
    id: String,
    name: String,
    section: String,
    parts: Vec<String>,
    #[serde(alias = "groups")]
    folders: Vec<String>,
    #[serde(alias = "depends_on", alias = "dependsOn", alias = "dependencies")]
    after: Vec<String>,
}
#[derive(Serialize)]
pub struct Suggested {
    pub plan: Plan,
    pub steps: Vec<Step>,
    pub messages: Vec<String>,
}
fn matches(pattern: &str, path: &str) -> bool {
    let pattern: Vec<_> = pattern.to_lowercase().chars().collect();
    let (mut pos, mut star, mut restart) = (0, None, 0);
    let path: Vec<_> = path.to_lowercase().chars().collect();
    let mut i = 0;
    while i < path.len() {
        if pattern.get(pos) == Some(&'*') {
            star = Some(pos);
            pos += 1;
            restart = i
        } else if pattern.get(pos).is_some_and(|c| *c == '?' || *c == path[i]) {
            pos += 1;
            i += 1
        } else if let Some(index) = star {
            restart += 1;
            i = restart;
            pos = index + 1
        } else {
            return false;
        }
    }
    pattern[pos..].iter().all(|c| *c == '*')
}
pub fn read(source: &str, plan: &Plan, bytes: &[u8]) -> Result<Suggested> {
    require(bytes.len() <= 1024 * 1024, "Choose a kit file up to 1 MiB.")?;
    let k: Kit = serde_yaml_ng::from_slice(bytes)
        .map_err(|_| Error::Invalid("Choose a YAML or JSON kit with rules or phases.".into()))?;
    require(
        k.rules.len() <= 2048 && k.phases.len() <= 512,
        "Choose at most 2,048 part rules and 512 steps.",
    )?;
    let mut p = plan.clone();
    let mut messages = Vec::new();
    if !k.kit.is_empty() {
        p.kit = k.kit
    }
    if !k.size.is_empty() {
        p.size = k.size
    }
    if !k.variant.is_empty() {
        p.variant = k.variant
    }
    p.options.extend(k.options);
    for rule in k.rules {
        text(&rule.pattern, 768, "a path pattern")?;
        let mut n = 0;
        for part in p
            .parts
            .iter_mut()
            .filter(|a| a.source == source && matches(&rule.pattern, &a.path))
        {
            if let Some(name) = &rule.name {
                part.name = name.clone()
            }
            if let Some(angle) = rule.orientation {
                part.orientation = angle
            }
            if let Some(q) = rule.quantity {
                part.quantity = q
            }
            if let Some(v) = &rule.slot {
                part.slot = v.clone()
            }
            if let Some(v) = &rule.role {
                part.role = v.clone()
            }
            if let Some(v) = &rule.material {
                part.material = v.clone()
            }
            if let Some(v) = &rule.color {
                part.color = v.clone()
            }
            if let Some(v) = rule.grams {
                part.grams = Some(v)
            }
            if let Some(v) = rule.minutes {
                part.minutes = Some(v)
            }
            if let Some(v) = &rule.requirement {
                messages.push(format!("{} · {v}", part.path))
            }
            n += 1;
        }
        messages.push(format!("{} · {n} matches", rule.pattern))
    }
    let mut steps = vec![];
    let mut claimed = BTreeSet::new();
    let mut ids = Map::new();
    for (i, s) in k.phases.into_iter().enumerate() {
        let id = if s.id.is_empty() {
            format!("step{}", i + 1)
        } else {
            s.id
        };
        let after = s
            .after
            .iter()
            .map(|old| {
                ids.get(old).cloned().ok_or_else(|| {
                    Error::Invalid("List each prerequisite before the step that uses it.".into())
                })
            })
            .collect::<Result<_>>()?;
        let unique = format!("{source}.s{}", i + 1);
        require(
            ids.insert(id.clone(), unique.clone()).is_none(),
            "A phase ID occurs twice.",
        )?;
        let mut parts = vec![];
        for a in p.parts.iter().filter(|a| a.source == source) {
            if s.parts.iter().any(|pattern| matches(pattern, &a.path))
                || s.folders
                    .iter()
                    .any(|d| a.path.starts_with(&format!("{}/", d.trim_end_matches('/'))))
            {
                if claimed.insert(&a.key) {
                    parts.push(a.key.clone())
                } else {
                    messages.push(format!("{} already belongs to an earlier step", a.path))
                }
            }
        }
        steps.push(Step {
            id: unique,
            name: if s.name.is_empty() { id } else { s.name },
            parts,
            section: s.section,
            after,
        });
    }
    require(
        p != *plan || !messages.is_empty() || !steps.is_empty(),
        "No kit choices or phases found.",
    )?;
    Ok(Suggested {
        plan: p,
        steps,
        messages,
    })
}
pub async fn suggest(
    App(host): App<Host>,
    h: HeaderMap,
    Path((build, source, digest, mode)): Path<(Id, Id, Id, String)>,
) -> Result<Json<Value>> {
    host.reader(&h)?;
    let state = host.store()?.read();
    let b = state.build(&build)?;
    let p = if mode == "steps" {
        b.accepted()?
    } else {
        b.working()?
    };
    let l = p
        .layers
        .iter()
        .find(|l| l.source == source)
        .ok_or_else(|| Error::Missing("Attach this source first.".into()))?;
    require(
        state
            .version(&l.source, &l.version)?
            .files
            .iter()
            .any(|file| file.hash == digest && file.kind == "manifest"),
        "Choose a kit file from this revision.",
    )?;
    let raw = host.store()?.file(&digest)?;
    let result = read(&source, p, &raw)?;
    if mode != "steps" {
        state.validate_plan(&result.plan)?
    }
    Ok(Json(json!({"base":state.version,"result":result})))
}
#[test]
fn rules_are_source_local_and_overlaps_do_not_duplicate() {
    let mut p = Plan::default();
    for s in ["left", "right"] {
        p.parts.push(Part {
            source: s.into(),
            key: s.into(),
            quantity: 1,
            path: "Frame/corner.stl".into(),
            ..Part::default()
        })
    }
    let input=b"rules: [{match: '*/corner.stl', quantity: 3}]\nphases: [{id: frame, folders: [Frame]}, {id: base, after: [frame], parts: ['*.stl']}]";
    let result = read("left", &p, input).unwrap();
    assert_eq!(
        result
            .plan
            .parts
            .iter()
            .map(|x| x.quantity)
            .collect::<Vec<_>>(),
        [3, 1]
    );
    assert_eq!(result.steps[0].parts, ["left"]);
    assert!(result.steps[1].parts.is_empty());
    assert_eq!(result.steps[1].after, ["left.s1"]);
    assert!(read("left", &p, b"phases: [{id: f, after: [unknown]}]").is_err())
}
