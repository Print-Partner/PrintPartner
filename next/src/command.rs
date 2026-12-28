use crate::{
    checkoff::Move,
    domain::*,
    error::*,
    planning::{Resolution, set_steps},
    stock::Change,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub request: Id,
    pub base: u64,
    pub command: Command,
}
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Event {
    pub actor: String,
    pub at: i64,
    pub input: Request,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    BringBuild {
        record: Box<crate::legacy::PlanHistory>,
    },
    BringNote {
        build: Id,
        text: String,
    },
    Settings {
        settings: Settings,
    },
    KeepLocal {
        change: Id,
        digest: String,
        other: String,
    },
    Publish {
        source: Option<Id>,
        name: String,
        category: String,
        repository: String,
        pin: String,
        reference: String,
        files: Vec<Asset>,
    },
    Category {
        old: Option<String>,
        name: Option<String>,
    },
    Source {
        source: Id,
        name: String,
        category: String,
        pin: String,
        watch: bool,
        archived: bool,
    },
    Create {
        plan: Plan,
        #[serde(default)]
        preset: Option<Id>,
    },
    Duplicate {
        build: Id,
        name: String,
    },
    Archive {
        builds: Vec<Id>,
        archived: bool,
    },
    Draft {
        build: Id,
        plan: Plan,
    },
    Header {
        build: Id,
        name: String,
        order: Option<Order>,
    },
    Accept {
        build: Id,
        #[serde(default)]
        resolve: Map<Resolution>,
        #[serde(default)]
        ack: Vec<Id>,
    },
    RestoreDraft {
        build: Id,
        revision: Id,
    },
    Discard {
        build: Id,
    },
    SavePreset {
        build: Id,
        preset: Option<Id>,
        name: String,
        includes: Includes,
    },
    EditPreset {
        preset: Id,
        name: String,
        kit: String,
        size: String,
        variant: String,
        roles: Map<RoleStyle>,
    },
    UsePreset {
        build: Id,
        preset: Id,
    },
    Steps {
        build: Id,
        steps: Vec<Step>,
    },
    AddTasks {
        build: Id,
        items: Vec<String>,
    },
    SetTask {
        build: Id,
        task: Id,
        done: Option<bool>,
    },
    ResolveNeed {
        build: Id,
        name: String,
        reason: Option<String>,
    },
    Note {
        build: Id,
        text: String,
    },
    EditNote {
        build: Id,
        note: Id,
        body: Option<String>,
    },
    Inventory {
        provider: Id,
        spools: Vec<crate::stock::Spool>,
    },
    Stock {
        change: Change,
    },
    Farm {
        action: crate::farm::Action,
    },
    Bom {
        build: Id,
        lines: Vec<crate::stock::BomLine>,
    },
    Check {
        build: Id,
        change: Move,
    },
    FilenameGroups {
        build: Id,
        definition: Option<crate::grouping::Definition>,
    },
    Layout {
        build: Id,
        change: crate::production::Layout,
    },
}
impl Command {
    pub fn internal(&self) -> bool {
        match self {
            Self::BringBuild { .. }
            | Self::BringNote { .. }
            | Self::Inventory { .. }
            | Self::Publish { .. }
            | Self::KeepLocal { .. } => true,
            Self::Farm { action } => action.restricted(),
            _ => false,
        }
    }
    pub fn files(&self) -> &[Asset] {
        match self {
            Self::Publish { files, .. } => files,
            Self::Farm {
                action: crate::farm::Action::Stage { file, .. },
            } => std::slice::from_ref(file),
            _ => &[],
        }
    }
    pub fn build_id(&self, request: &str) -> Option<Id> {
        use Command::*;
        match self {
            BringBuild { .. } | Create { .. } | Duplicate { .. } => Some(request.into()),
            BringNote { build, .. }
            | Draft { build, .. }
            | Header { build, .. }
            | Accept { build, .. }
            | RestoreDraft { build, .. }
            | Discard { build }
            | Bom { build, .. }
            | SavePreset { build, .. }
            | UsePreset { build, .. }
            | Steps { build, .. }
            | AddTasks { build, .. }
            | SetTask { build, .. }
            | ResolveNeed { build, .. }
            | Note { build, .. }
            | EditNote { build, .. }
            | Check { build, .. }
            | FilenameGroups { build, .. }
            | Layout { build, .. } => Some(build.clone()),
            Farm { action } => action.build_id(),
            Stock {
                change: Change::Adjust { build, .. },
            } => build.clone(),
            _ => None,
        }
    }
}
impl State {
    pub fn apply(&mut self, event: &Event) -> Result<()> {
        use Command::*;
        let Request {
            request: id,
            base,
            command,
        } = &event.input;
        key(id)?;
        require(id.len() <= 64, "Use a shorter request ID.")?;
        ensure(
            *base == self.version,
            "Another change was saved. Review the latest version before saving.",
        )?;
        let at = event.at;
        let log = match command {
            BringBuild { record } => {
                require(
                    event.actor == "import",
                    "Only an import can supply plan history.",
                )?;
                self.bring_build(id, record, at)?
            }
            BringNote { build, text: body } => {
                require(
                    event.actor == "import" && !body.trim().is_empty() && body.len() <= 16000,
                    "Invalid workshop record.",
                )?;
                let b = self.builds.get_mut(build).ok_or(Error::Interrupted)?;
                std::sync::Arc::make_mut(b).notes.push(crate::domain::Note {
                    id: id.clone(),
                    at,
                    body: body.clone(),
                });
                "Imported a workshop record".into()
            }
            KeepLocal {
                change,
                digest,
                other,
            } => {
                key(change)?;
                require(
                    crate::storage::hash(other.as_bytes()) == *digest,
                    "The review copy changed.",
                )?;
                format!("Kept local work after comparing {change}")
            }
            Settings { settings } => {
                require(
                    (0.0..=1e6).contains(&settings.kg_cost)
                        && (0.0..=1e6).contains(&settings.machine_hour)
                        && settings.currency.len() <= 12,
                    "Check price and currency settings.",
                )?;
                require(
                    settings.modules.len() <= 64 && settings.integrations.len() <= 32,
                    "Too many settings.",
                )?;
                self.settings = settings.clone();
                "Saved preferences".into()
            }
            Publish {
                source,
                name,
                category,
                repository,
                pin,
                reference,
                files,
            } => {
                text(name, 128, "a source name")?;
                require(
                    !files.is_empty() && files.len() <= 5000,
                    "Choose a source with 1 to 5,000 files.",
                )?;
                let mut paths = BTreeSet::new();
                for file in files {
                    require(
                        paths.insert(clean(&file.path)),
                        "Choose distinct file paths for this source.",
                    )?;
                    require(
                        file.hash.len() == 64 && file.hash.bytes().all(|c| c.is_ascii_hexdigit()),
                        "Invalid model digest.",
                    )?;
                }
                if !category.is_empty() {
                    text(category, 96, "a category")?;
                    self.categories.insert(category.clone());
                }
                let revision = SourceVersion {
                    id: id.clone(),
                    at,
                    reference: reference.clone(),
                    files: files.clone(),
                };
                if let Some(k) = source {
                    let s = self
                        .sources
                        .get_mut(k)
                        .ok_or_else(|| Error::Missing("Source missing.".into()))?;
                    ensure(
                        !s.archived && s.repository == *repository,
                        "The source changed. Reopen its details.",
                    )?;
                    ensure(
                        !s.versions
                            .last()
                            .is_some_and(|v| v.files == *files && v.reference == *reference),
                        "This source is already current.",
                    )?;
                    s.versions.push(revision);
                } else {
                    self.sources.insert(
                        id.clone(),
                        crate::domain::Source {
                            name: name.clone(),
                            category: category.clone(),
                            repository: repository.clone(),
                            pin: pin.clone(),
                            watch: false,
                            archived: false,
                            versions: vec![revision],
                        },
                    );
                }
                format!("{name} · saved {} source files", files.len())
            }
            Category { old, name } => {
                require(old.is_some() || name.is_some(), "Choose a category.")?;
                if let Some(n) = name {
                    text(n, 96, "a category name")?;
                    ensure(
                        self.categories.insert(n.clone()),
                        "Choose a distinct category.",
                    )?
                }
                if let Some(previous) = old {
                    ensure(self.categories.remove(previous), "Unknown category.")?;
                    for s in self
                        .sources
                        .values_mut()
                        .filter(|s| s.category == *previous)
                    {
                        s.category = name.clone().unwrap_or_default();
                    }
                }
                "Updated source categories".into()
            }
            Source {
                source,
                name,
                category,
                pin,
                watch,
                archived,
            } => {
                text(name, 128, "a source name")?;
                let s = self
                    .sources
                    .get_mut(source)
                    .ok_or_else(|| Error::Missing("Unknown source.".into()))?;
                if !category.is_empty() {
                    text(category, 96, "a category")?;
                    self.categories.insert(category.clone());
                }
                s.name = name.clone();
                s.category = category.clone();
                s.pin = pin.clone();
                s.watch = *watch;
                s.archived = *archived;
                format!("Updated source {name}")
            }
            Create { plan, preset } => {
                require(
                    self.settings.orders || plan.order == Order::default(),
                    "Enable Orders to add order details.",
                )?;
                let mut b = Build {
                    started: at,
                    ..Build::default()
                };
                let plan = if let Some(k) = preset {
                    let copy = self.use_preset(k, plan.clone())?;
                    b.suggested = Some(self.presets[k].layout_for(&copy));
                    copy
                } else {
                    plan.clone()
                };
                self.validate_plan(&plan)?;
                b.draft = Some(plan);
                self.builds.insert(id.clone(), b.into());
                "Created a draft build".into()
            }
            Duplicate { build, name } => {
                text(name, 96, "a new build name")?;
                let b = self.build(build)?;
                let p = Plan {
                    name: name.clone(),
                    order: Order::default(),
                    brief: String::new(),
                    pending: Vec::new(),
                    requirements: Vec::new(),
                    ..b.working()?.clone()
                };
                let fresh = Build {
                    started: at,
                    draft: Some(p),
                    steps: b.steps.clone(),
                    ..Build::default()
                };
                self.builds.insert(id.clone(), fresh.into());
                format!("Created {name} with no progress or order data")
            }
            Archive { builds, archived } => {
                require(
                    distinct(builds) && !builds.is_empty(),
                    "Select each build once.",
                )?;
                for k in builds {
                    let b = self.build(k)?;
                    if !*archived && let Ok(p) = b.accepted() {
                        ensure(
                            self.duplicate_order(k, &p.order.number).is_none(),
                            "Another active build holds this order.",
                        )?
                    }
                    std::sync::Arc::make_mut(self.builds.get_mut(k).ok_or(Error::Interrupted)?)
                        .archived = *archived
                }
                format!(
                    "{} {} builds",
                    if *archived { "Archived" } else { "Reopened" },
                    builds.len()
                )
            }
            Draft { build, plan } => {
                self.draft(build, plan.clone())?;
                "Saved plan draft".into()
            }
            Header { build, name, order } => {
                let b = self.build(build)?;
                ensure(
                    b.draft.is_none(),
                    "This build already has a draft. Open Plan to review all changes.",
                )?;
                let mut p = b.accepted()?.clone();
                p.name = name.clone();
                if let Some(value) = order {
                    require(self.settings.orders, "Orders are off.")?;
                    p.order = value.clone()
                }
                self.draft(build, p)?;
                "Order and name ready for review".into()
            }
            Accept {
                build,
                resolve,
                ack,
            } => {
                self.accept(build, id, at, resolve, ack)?;
                format!(
                    "Accepted revision {} · {}",
                    self.builds[build].revisions.len(),
                    self.builds[build].accepted()?.name
                )
            }
            RestoreDraft { build, revision } => {
                let b = self.active(build)?;
                ensure(
                    b.draft.is_none(),
                    "Resolve the current draft before restoring a snapshot.",
                )?;
                let mut plan = b
                    .revisions
                    .iter()
                    .find(|p| p.id == *revision)
                    .ok_or_else(|| Error::Missing("Unknown revision.".into()))?
                    .plan
                    .clone();
                let label = plan.name.clone();
                if !self.settings.orders {
                    plan.order = self.build(build)?.accepted()?.order.clone()
                }
                self.draft(build, plan)?;
                format!("Restored {label} for review")
            }
            Discard { build } => {
                let b = self.active(build)?;
                b.accepted()?;
                b.suggested = None;
                ensure(b.draft.take().is_some(), "There is no draft to discard.")?;
                "Discarded the working draft".into()
            }
            SavePreset {
                build,
                preset,
                name,
                includes,
            } => {
                if let Some(k) = preset {
                    ensure(self.presets.contains_key(k), "Preset missing.")?
                }
                self.save_preset(preset.as_deref().unwrap_or(id), build, name, includes)?;
                format!("Saved preset {name}")
            }
            EditPreset {
                preset,
                name,
                kit,
                size,
                variant,
                roles,
            } => {
                text(name, 96, "a preset name")?;
                for s in [kit, size, variant] {
                    if !s.is_empty() {
                        text(s, 120, "a kit name, size or variant")?
                    }
                }
                ensure(
                    !self
                        .presets
                        .iter()
                        .any(|(k, p)| k != preset && clean(&p.name) == clean(name)),
                    "Choose a distinct preset name.",
                )?;
                let p = self
                    .presets
                    .get_mut(preset)
                    .ok_or_else(|| Error::Missing("Choose a preset.".into()))?;
                p.name = name.trim().into();
                p.plan.kit = kit.clone();
                p.plan.size = size.clone();
                p.plan.variant = variant.clone();
                p.includes.size = !size.is_empty();
                p.includes.variant = !variant.is_empty();
                p.style(roles)?;
                format!("Edited preset {name}")
            }
            UsePreset { build, preset } => {
                let p = self.use_preset(preset, self.build(build)?.working()?.clone())?;
                let hint = self.presets[preset].layout_for(&p);
                self.draft(build, p)?;
                self.active(build)?.suggested = Some(hint);
                "Applied preset to draft".into()
            }
            Steps { build, steps } => {
                set_steps(self.active(build)?, steps)?;
                "Saved assembly sequence".into()
            }
            AddTasks { build, items } => {
                self.active(build)?.add_tasks(id, items)?;
                format!("Added {} checklist items", items.len())
            }
            SetTask { build, task, done } => {
                let tasks = &mut self.active(build)?.checklist;
                let i = tasks
                    .iter()
                    .position(|v| v.id == *task)
                    .ok_or_else(|| Error::Missing("Choose a current checklist item.".into()))?;
                match done {
                    Some(flag) => {
                        tasks[i].done = *flag;
                        if *flag {
                            "Completed checklist item"
                        } else {
                            "Reopened checklist item"
                        }
                    }
                    None => {
                        tasks.remove(i);
                        "Removed checklist item"
                    }
                }
                .into()
            }
            ResolveNeed {
                build,
                name,
                reason,
            } => {
                let mut plan = self.build(build)?.working()?.clone();
                plan.resolve_need(name, reason.clone())?;
                self.draft(build, plan)?;
                "Draft requirement decision updated".into()
            }
            Note {
                build,
                text: message,
            } => {
                require(
                    !message.trim().is_empty() && message.len() <= 16000,
                    "Enter a note up to 16,000 bytes.",
                )?;
                self.active(build)?.notes.push(crate::domain::Note {
                    id: id.clone(),
                    at,
                    body: message.clone(),
                });
                "Saved a private note".into()
            }
            EditNote { build, note, body } => {
                let b = self.active(build)?;
                let pos = b
                    .notes
                    .iter()
                    .position(|n| n.id == *note)
                    .ok_or_else(|| Error::Missing("Unknown note.".into()))?;
                if let Some(raw) = body {
                    require(
                        !raw.trim().is_empty() && raw.len() <= 16000,
                        "Enter a note up to 16,000 bytes.",
                    )?;
                    b.notes[pos].body = raw.clone();
                    "Updated a private note".into()
                } else {
                    b.notes.remove(pos);
                    "Removed a private note".into()
                }
            }
            Inventory { provider, spools } => self.inventory(provider, spools)?,
            Stock { change } => self.record_stock(change, id)?,
            Bom { build, lines } => self.import_bom(build, lines, id)?,
            FilenameGroups { build, definition } => {
                let b = self.active(build)?;
                let p = b.accepted()?;
                if let Some(d) = definition {
                    d.validate(p)?;
                }
                b.filename_groups = definition.clone();
                if definition.is_some() {
                    "Saved filename groups".into()
                } else {
                    "Cleared filename groups".into()
                }
            }
            Layout { build, change } => self.layout(build, change, id)?,
            Farm { action } => {
                use crate::farm::Action as A;
                let detail = match action {
                    A::Order { job, .. }
                    | A::Requeue { job, .. }
                    | A::Lock { job, .. }
                    | A::Cancel { job } => Some(self.job(job)?.file.path.clone()),
                    A::Move { jobs, .. } => Some(format!("{} selected", jobs.len())),
                    A::Reflow { moves } => Some(format!("Reflow · {} selected", moves.len())),
                    A::UndoQueue { .. } => Some("Undo".into()),
                    _ => None,
                };
                let msg = self.manage(action, id, at)?;
                if let Some(label) = detail {
                    self.farm
                        .queue_records
                        .insert(id.clone(), format!("{label} · {msg}"));
                }
                msg
            }
            Check { build, change } => self.check_build(build, change, id, at)?,
        };
        // Only commands with a single-build write set may use the short refresh.
        self.changed = match command {
            Check { build, change } => Some((
                build.clone(),
                matches!(
                    change,
                    Move::Inspect {
                        evidence: Some(_),
                        ..
                    } | Move::Undo { .. }
                ),
            )),
            Create { .. } | Duplicate { .. } => Some((id.clone(), false)),
            Draft { build, .. }
            | Header { build, .. }
            | Accept { build, .. }
            | RestoreDraft { build, .. }
            | Discard { build }
            | UsePreset { build, .. }
            | Steps { build, .. }
            | AddTasks { build, .. }
            | SetTask { build, .. }
            | ResolveNeed { build, .. }
            | Note { build, .. }
            | EditNote { build, .. }
            | FilenameGroups { build, .. }
            | Layout { build, .. } => Some((build.clone(), false)),
            _ => None,
        };
        self.version += 1;
        self.history.push(History {
            id: id.clone(),
            at,
            actor: event.actor.clone(),
            build: command.build_id(id),
            message: log,
        });
        Ok(())
    }
}
