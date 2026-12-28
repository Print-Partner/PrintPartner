use crate::{domain::*, error::*, storage::hash};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Rule {
    PickOne,
    PickAny,
    PickN { count: u32 },
    Copies { count: u32 },
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Need {
    pub name: String,
    pub group: String,
    pub slots: Vec<String>,
    pub rule: Rule,
    #[serde(default)]
    pub exception: Option<Exception>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Exception {
    pub reason: String,
    signature: String,
}
#[derive(Clone, Debug, Serialize)]
pub struct Coverage {
    pub name: String,
    pub group: String,
    pub matches: Vec<Id>,
    pub actual: u32,
    pub target: u32,
    pub met: bool,
    pub exception: Option<String>,
    #[serde(skip)]
    signature: String,
}
impl Coverage {
    pub fn unresolved(&self) -> bool {
        !self.met && self.exception.is_none()
    }
}
impl Plan {
    pub fn audit(&self) -> Result<Vec<Coverage>> {
        if self.requirements.is_empty() {
            return Ok(vec![]);
        }
        require(
            self.requirements.len() <= 128,
            "Use at most 128 requirements.",
        )?;
        let mut names = BTreeSet::new();
        let mut available = Map::<Vec<&Part>>::new();
        for p in &self.parts {
            available.entry(clean(&p.slot)).or_default().push(p);
        }
        let mut total = 0;
        let mut rows = Vec::new();
        for need in &self.requirements {
            text(&need.name, 120, "a requirement name")?;
            text(&need.group, 80, "a requirement group")?;
            require(
                names.insert(clean(&need.name)),
                "Give each requirement its own name.",
            )?;
            total += need.slots.len();
            require(
                !need.slots.is_empty() && total <= 2048,
                "Choose part slots. The plan supports 2,048 choices across requirements.",
            )?;
            let mut slots = BTreeSet::new();
            let mut parts = Vec::new();
            for slot in &need.slots {
                text(slot, 512, "a required slot")?;
                let k = clean(slot);
                require(
                    slots.insert(k.clone()),
                    "Use each slot once per requirement.",
                )?;
                if let Some(found) = available.get(&k) {
                    parts.extend_from_slice(found);
                }
            }
            let n = parts.len() as u32;
            let (target, actual, met) = match need.rule {
                Rule::PickAny => (1, n, n > 0),
                Rule::PickOne => (1, n, n == 1),
                Rule::PickN { count } => {
                    require(
                        count > 0 && count <= slots.len() as u32,
                        "Pick a positive number of distinct slots within this group.",
                    )?;
                    (count, n, n == count)
                }
                Rule::Copies { count } => {
                    require(
                        (1..=50000).contains(&count),
                        "Choose between 1 and 50,000 required copies.",
                    )?;
                    let q = parts.iter().map(|p| p.quantity).sum();
                    (count, q, q == count)
                }
            };
            let signature = hash(&serde_json::to_vec(&(
                &need.group,
                &need.name,
                &need.slots,
                &need.rule,
                &parts,
            ))?);
            if let Some(exception) = &need.exception {
                text(&exception.reason, 480, "a reason for this exception")?;
                require(
                    exception.signature.len() == 64,
                    "Review this exception again.",
                )?;
            }
            rows.push(Coverage {
                name: need.name.clone(),
                group: need.group.clone(),
                matches: parts.iter().map(|p| p.key.clone()).collect(),
                actual,
                target,
                met,
                exception: need
                    .exception
                    .as_ref()
                    .filter(|x| !met && x.signature == signature)
                    .map(|x| x.reason.clone()),
                signature,
            })
        }
        Ok(rows)
    }
    pub fn resolve_need(&mut self, name: &str, reason: Option<String>) -> Result<()> {
        let row = self
            .audit()?
            .into_iter()
            .find(|r| r.name == name)
            .ok_or_else(|| Error::Invalid("Choose an existing requirement.".into()))?;
        if let Some(note) = reason.as_deref() {
            require(!row.met, "This requirement is already met.")?;
            text(note, 480, "a reason for this exception")?;
        }
        let need = self
            .requirements
            .iter_mut()
            .find(|n| n.name == name)
            .ok_or(Error::Interrupted)?;
        need.exception = reason.map(|reason| Exception {
            signature: row.signature,
            reason,
        });
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Task {
    pub id: Id,
    pub label: String,
    pub done: bool,
}
impl Build {
    pub fn add_tasks(&mut self, seed: &str, items: &[String]) -> Result<()> {
        require(
            !items.is_empty() && self.checklist.len() + items.len() <= 256,
            "Use between 1 and 256 checklist items.",
        )?;
        let mut existing: BTreeSet<_> = self.checklist.iter().map(|t| clean(&t.label)).collect();
        for label in items {
            text(label, 240, "a checklist item")?;
            require(
                existing.insert(clean(label)),
                "Use a distinct label for each checklist item.",
            )?;
        }
        self.checklist
            .extend(items.iter().enumerate().map(|(i, label)| Task {
                id: format!("{seed}.task{i}"),
                label: label.clone(),
                done: false,
            }));
        Ok(())
    }
}
