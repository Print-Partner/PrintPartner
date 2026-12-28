//! One classifier feeds the preview, archive and manifest. Part keys are scoped to the accepted plan.
use crate::{
    domain::*,
    error::*,
    exports::{Options, slug, subset},
    web::Host,
};
use axum::{
    Json,
    extract::{Path, State as App},
    http::HeaderMap,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;

const OTHER: &str = "Unassigned";
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    suffix: String,
    group: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Definition {
    name: String,
    rules: Vec<Rule>,
    pub exceptions: Map<String>,
}
#[derive(Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Order {
    RoleFirst,
    GroupFirst,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    definition: Definition,
    order: Order,
    role: Option<String>,
    group: Option<String>,
}

impl Definition {
    pub fn validate(&self, p: &Plan) -> Result<()> {
        text(&self.name, 64, "a grouping name")?;
        require(
            (1..=64).contains(&self.rules.len()),
            "Choose 1 to 64 filename rules.",
        )?;
        let mut names = Map::new();
        for r in &self.rules {
            text(&r.suffix, 64, "a filename suffix")?;
            text(&r.group, 48, "a folder name")?;
            require(
                !r.suffix.contains(['/', '\\']) && r.suffix.trim() == r.suffix,
                "Use the ending before .stl without a path.",
            )?;
            let name = clean(&r.group);
            require(
                name != clean(OTHER)
                    && r.group.trim() == r.group
                    && r.group
                        .chars()
                        .all(|c| c.is_alphanumeric() || " -_".contains(c))
                    && !matches!(name.as_str(), "con" | "prn" | "aux" | "nul")
                    && !["com", "lpt"].iter().any(|s| {
                        name.strip_prefix(s)
                            .is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
                    }),
                "Choose a distinct folder name using letters, numbers, spaces, hyphens or underscores.",
            )?;
            if let Some(old) = names.insert(name, r.group.as_str()) {
                require(
                    old == r.group,
                    "Use the same capitalization for a group on every rule.",
                )?;
            }
        }
        let keys: BTreeSet<_> = p.parts.iter().map(|p| &p.key).collect();
        for (key, group) in &self.exceptions {
            require(
                keys.contains(key)
                    && (group == OTHER || names.get(&clean(group)).is_some_and(|s| *s == group)),
                "A file or group changed. Review its exception.",
            )?;
        }
        Ok(())
    }
    fn matches(&self, p: &Part) -> BTreeSet<String> {
        if let Some(group) = self.exceptions.get(&p.key) {
            return BTreeSet::from([group.clone()]);
        }
        let path = clean(p.path.rsplit(['/', '\\']).next().unwrap_or_default());
        let mut matches = BTreeSet::new();
        if let Some(name) = path.strip_suffix(".stl") {
            for rule in &self.rules {
                if name.ends_with(&clean(&rule.suffix)) {
                    matches.insert(rule.group.clone());
                }
            }
        }
        if matches.is_empty() {
            matches.insert(OTHER.into());
        }
        matches
    }
}
impl Filter {
    fn selected(&self, p: &Part, matches: &BTreeSet<String>) -> bool {
        self.role.as_ref().is_none_or(|r| r == &p.role)
            && self.group.as_ref().is_none_or(|g| matches.contains(g))
    }
    fn path(&self, p: &Part, group: &str) -> String {
        let role = slug(&p.role);
        match self.order {
            Order::RoleFirst => format!("{role}/{group}"),
            Order::GroupFirst => format!("{group}/{role}"),
        }
    }
    pub fn folders(&self, plan: &Plan, keys: &BTreeSet<&str>) -> Result<Map<String>> {
        self.definition.validate(plan)?;
        let mut folders = Map::new();
        for p in plan.parts.iter().filter(|p| keys.contains(p.key.as_str())) {
            let matches = self.definition.matches(p);
            if self.selected(p, &matches) {
                require(
                    matches.len() == 1,
                    format!(
                        "{} matches several groups. Assign an exception before downloading.",
                        p.path
                    ),
                )?;
                folders.insert(
                    p.key.clone(),
                    self.path(p, matches.first().ok_or(Error::Interrupted)?),
                );
            }
        }
        require(!folders.is_empty(), "No copies match those filters.")?;
        Ok(folders)
    }
}
pub async fn preview(
    App(host): App<Host>,
    h: HeaderMap,
    Path(k): Path<Id>,
    Json(opt): Json<Options>,
) -> Result<Json<Value>> {
    host.reader(&h)?;
    let state = host.store()?.read();
    ensure(
        opt.version == state.version,
        "The plan changed. Reopen the export.",
    )?;
    let b = state.build(&k)?;
    let plan = b.accepted()?;
    let f = opt
        .filename
        .as_ref()
        .ok_or_else(|| Error::Invalid("Choose filename rules.".into()))?;
    f.definition.validate(plan)?;
    let mut counts = Map::<usize>::new();
    for (p, _) in subset(b, &opt)? {
        *counts.entry(p.key.clone()).or_default() += 1;
    }
    let mut total = 0;
    let mut conflicts = 0;
    let mut rows = vec![];
    for p in &plan.parts {
        let Some(&copies) = counts.get(&p.key) else {
            continue;
        };
        let matches = f.definition.matches(p);
        let included = f.selected(p, &matches);
        if included {
            if matches.len() == 1 {
                total += copies
            } else {
                conflicts += 1
            }
        }
        let folder = if matches.len() == 1 {
            matches.first().map(|g| f.path(p, g))
        } else {
            None
        };
        rows.push(json!({"part":p.key,"copies":copies,"matches":matches,"included":included,"folder":folder}));
    }
    Ok(Json(
        json!({"rows":rows,"total":total,"conflicts":conflicts}),
    ))
}
