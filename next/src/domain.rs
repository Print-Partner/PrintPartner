use crate::{error::*, production::Production, stock::Stock};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub type Id = String;
pub type Map<T> = BTreeMap<Id, T>;
pub fn key(s: &str) -> Result<()> {
    require(
        !s.is_empty()
            && s.len() <= 128
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            && !matches!(s, "." | ".." | "__proto__" | "prototype" | "constructor"),
        "Invalid identity.",
    )
}
pub fn text(s: &str, n: usize, field: &str) -> Result<()> {
    require(
        !s.trim().is_empty() && s.chars().count() <= n && !s.chars().any(char::is_control),
        format!("Enter {field} using 1 to {n} characters."),
    )
}
pub fn distinct(ids: &[Id]) -> bool {
    ids.iter().collect::<BTreeSet<_>>().len() == ids.len()
}
pub fn clean(s: &str) -> String {
    s.trim().to_lowercase()
}
pub fn color(s: &str) -> bool {
    s.len() == 7 && s.starts_with('#') && s.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Asset {
    pub path: String,
    pub hash: Id,
    pub bytes: u64,
    pub kind: String,
    pub dimensions: Option<[f64; 3]>,
    #[serde(default)]
    pub labels: Vec<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SourceVersion {
    pub id: Id,
    pub at: i64,
    pub reference: String,
    pub files: Vec<Asset>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Source {
    pub name: String,
    pub category: String,
    pub repository: String,
    pub pin: String,
    pub watch: bool,
    pub archived: bool,
    pub versions: Vec<SourceVersion>,
}
#[derive(schemars::JsonSchema, Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Layer {
    pub source: Id,
    pub version: Id,
    pub role: String,
    pub exclude: Vec<String>,
}
#[derive(schemars::JsonSchema, Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Order {
    pub customer: String,
    pub number: String,
    pub due: String,
    pub request: String,
    pub hold: bool,
}
impl Order {
    pub fn validate(&self) -> Result<()> {
        for (v, n, field) in [
            (&self.customer, 120, "a customer"),
            (&self.number, 64, "an order number"),
        ] {
            if !v.is_empty() {
                text(v, n, field)?
            }
        }
        require(self.request.len() <= 4096, "Shorten the order request.")?;
        if !self.due.is_empty() {
            require(
                self.due.len() == 10
                    && chrono::NaiveDate::parse_from_str(&self.due, "%Y-%m-%d").is_ok(),
                "Enter a calendar date in YYYY-MM-DD format.",
            )?
        }
        Ok(())
    }
}

#[derive(schemars::JsonSchema, Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Part {
    pub key: Id,
    pub name: String,
    pub slot: String,
    pub source: Id,
    pub path: String,
    pub hash: Id,
    pub quantity: u32,
    pub role: String,
    pub color: String,
    pub material: String,
    pub spool: Option<Id>,
    pub grams: Option<f64>,
    pub minutes: Option<u32>,
    pub orientation: i16,
}
#[derive(schemars::JsonSchema, Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Plan {
    pub name: String,
    pub order: Order,
    pub kit: String,
    pub size: String,
    pub variant: String,
    pub brief: String,
    pub requirements: Vec<crate::brief::Need>,
    pub pending: Vec<String>,
    pub layers: Vec<Layer>,
    pub parts: Vec<Part>,
    pub options: Map<String>,
    pub hardware: Map<Requirement>,
}
#[derive(schemars::JsonSchema, Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Requirement {
    pub required: u32,
    pub expected: u32,
}
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Supply {
    pub received: u32,
    pub reserved: u32,
    pub ordered: u32,
    pub used_kit: u32,
    pub used_shared: u32,
    pub installed: u32,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Revision {
    pub id: Id,
    pub at: i64,
    pub plan: Plan,
    pub ids: Vec<Id>,
}

#[derive(Copy, Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Mark {
    #[default]
    Open,
    Retry,
    Verified,
    Fitted,
}
impl Mark {
    pub fn verified(self) -> bool {
        matches!(self, Self::Verified | Self::Fitted)
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Piece {
    pub id: Id,
    pub part: Id,
    pub number: u32,
    pub mark: Mark,
    pub pending: bool,
    pub last: Id,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Burst {
    pub id: Id,
    pub at: i64,
    pub label: String,
    pub before: Vec<Piece>,
    pub undone: bool,
    pub evidence: Option<Id>,
}
#[derive(schemars::JsonSchema, Clone, Debug, Serialize, Deserialize)]
pub struct Batch {
    pub id: Id,
    pub name: String,
    pub ids: Vec<Id>,
}
#[derive(schemars::JsonSchema, Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Step {
    pub id: Id,
    pub name: String,
    pub parts: Vec<Id>,
    pub section: String,
    pub after: Vec<Id>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Note {
    pub id: Id,
    pub at: i64,
    pub body: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Build {
    pub archived: bool,
    pub started: i64,
    pub revisions: Vec<Revision>,
    pub draft: Option<Plan>,
    pub pieces: Vec<Piece>,
    pub batches: Vec<Batch>,
    pub steps: Vec<Step>,
    pub bursts: Vec<Burst>,
    pub supply: Map<Supply>,
    pub notes: Vec<Note>,
    pub checklist: Vec<crate::brief::Task>,
    pub production: Production,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename_groups: Option<crate::grouping::Definition>,
    pub suggested: Option<LayoutHint>,
    pub layout_notes: Vec<String>,
}
/// Read model shared by the workshop and the assistant. Never journal a suggestion.
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", content = "count", rename_all = "snake_case")]
pub enum NextStep {
    Archived,
    Review,
    Hold,
    Decisions(usize),
    Reprint(usize),
    Assign(usize),
    Check(usize),
    Choose(usize),
    Fit(usize),
    Checklist(usize),
    Complete,
}
impl Build {
    pub fn next_step(&self, orders: bool) -> NextStep {
        use NextStep::*;
        if self.archived {
            return Archived;
        }
        let Ok(plan) = self.accepted() else {
            return Review;
        };
        if self.draft.is_some() {
            return Review;
        }
        if orders && plan.order.hold {
            return Hold;
        }
        if !plan.pending.is_empty() {
            return Decisions(plan.pending.len());
        }
        let mut retry = 0;
        let mut pending = 0;
        let mut fit = 0;
        let mut open = BTreeSet::new();
        for piece in &self.pieces {
            pending += usize::from(piece.pending);
            match piece.mark {
                Mark::Retry => retry += 1,
                Mark::Verified => fit += 1,
                Mark::Open => {
                    open.insert(&piece.id);
                }
                Mark::Fitted => {}
            }
        }
        if retry > 0 {
            return Reprint(retry);
        }
        if pending > 0 {
            return Assign(pending);
        }
        if !open.is_empty() {
            let count = open.len();
            for id in self.batches.iter().flat_map(|batch| &batch.ids) {
                open.remove(id);
            }
            return if count == open.len() {
                Choose(count)
            } else {
                Check(count - open.len())
            };
        }
        if fit > 0 {
            return Fit(fit);
        }
        match self.checklist.iter().filter(|task| !task.done).count() {
            0 => Complete,
            n => Checklist(n),
        }
    }

    pub fn accepted(&self) -> Result<&Plan> {
        self.revisions
            .last()
            .map(|v| &v.plan)
            .ok_or_else(|| Error::Conflict("Accept a plan first.".into()))
    }
    pub fn working(&self) -> Result<&Plan> {
        self.draft
            .as_ref()
            .map(Ok)
            .unwrap_or_else(|| self.accepted())
    }
    pub fn piece(&self, id: &str) -> Result<&Piece> {
        self.pieces.iter().find(|u| u.id == id).ok_or_else(|| {
            Error::Conflict("This copy no longer belongs to the accepted plan.".into())
        })
    }
    pub fn summary(&self) -> (usize, usize) {
        (
            self.pieces.iter().filter(|x| x.mark.verified()).count(),
            self.pieces.len(),
        )
    }
}
#[derive(schemars::JsonSchema, Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct RoleStyle {
    pub color: Option<String>,
    pub material: Option<String>,
}
#[derive(schemars::JsonSchema, Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Includes {
    pub roles: Map<RoleStyle>,
    pub accepted: bool,
    pub layers: bool,
    pub size: bool,
    pub variant: bool,
    pub options: bool,
    pub choices: bool,
    pub quantities: bool,
    pub colors: bool,
    pub materials: bool,
    pub hardware: bool,
    pub expected: bool,
    pub steps: bool,
    pub batches: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Preset {
    pub name: String,
    pub includes: Includes,
    pub plan: Plan,
    pub layout: LayoutHint,
}
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct LayoutHint {
    pub steps: Vec<Step>,
    pub batches: Vec<(String, Vec<Id>)>,
}
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub orders: bool,
    pub currency: String,
    pub machine_hour: f64,
    pub kg_cost: f64,
    pub modules: Map<bool>,
    pub integrations: BTreeSet<String>,
    pub home: String,
    pub theme: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct History {
    pub id: Id,
    pub at: i64,
    pub build: Option<Id>,
    pub message: String,
    pub actor: String,
}
#[derive(Clone, Default, Debug, Serialize, Deserialize)]
pub struct State {
    #[serde(skip)]
    pub(crate) changed: Option<(Id, bool)>,
    pub version: u64,
    pub settings: Settings,
    pub sources: Map<Source>,
    pub builds: Map<std::sync::Arc<Build>>,
    pub presets: Map<Preset>,
    pub stock: Stock,
    pub history: Vec<History>,
    pub farm: crate::farm::Farm,
    pub categories: BTreeSet<String>,
}
impl State {
    pub fn build(&self, id: &str) -> Result<&Build> {
        self.builds
            .get(id)
            .map(AsRef::as_ref)
            .ok_or_else(|| Error::Missing("Choose an existing build.".into()))
    }
    pub fn active(&mut self, id: &str) -> Result<&mut Build> {
        let b = self
            .builds
            .get_mut(id)
            .map(std::sync::Arc::make_mut)
            .ok_or_else(|| Error::Missing("Choose an existing build.".into()))?;
        ensure(!b.archived, "Reopen this archived build first.")?;
        Ok(b)
    }
    pub fn version(&self, source: &str, version: &str) -> Result<&SourceVersion> {
        self.sources
            .get(source)
            .and_then(|s| s.versions.iter().find(|v| v.id == version))
            .ok_or_else(|| Error::Missing("This source revision is missing.".into()))
    }
    pub fn asset(&self, plan: &Plan, p: &Part) -> Result<&Asset> {
        let layer = plan
            .layers
            .iter()
            .find(|l| l.source == p.source)
            .ok_or_else(|| Error::Invalid("Choose a source layer for this part.".into()))?;
        let file = self
            .version(&layer.source, &layer.version)?
            .files
            .iter()
            .find(|a| a.path == p.path && a.hash == p.hash && a.dimensions.is_some())
            .ok_or_else(|| {
                Error::Conflict(format!(
                    "The geometry of {} changed. Review its source and choose a file.",
                    p.name
                ))
            })?;
        require(
            !layer
                .exclude
                .iter()
                .any(|ex| file.path == *ex || file.path.starts_with(&format!("{ex}/"))),
            "An excluded file is selected.",
        )?;
        Ok(file)
    }
}
