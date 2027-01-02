use crate::{checkoff::Move, domain::*, error::*};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Driver {
    Moonraker,
    PrusaLink,
    Bambu,
    HomeAssistant,
    Manual,
}
impl Driver {
    pub(crate) fn supports_upload(self) -> bool {
        matches!(self, Self::Moonraker | Self::PrusaLink)
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Printer {
    pub name: String,
    pub model: String,
    pub width: u32,
    pub depth: u32,
    pub height: u32,
    pub nozzle: f64,
    pub driver: Driver,
    #[serde(default)]
    pub slots: Map<Option<Id>>,
    #[serde(default)]
    pub maintenance: bool,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub offline: bool,
}
impl Printer {
    pub fn compatible(&self, other: &Self) -> bool {
        clean(&self.model) == clean(&other.model)
            && self.width == other.width
            && self.depth == other.depth
            && self.height == other.height
            && self.nozzle == other.nozzle
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Queued,
    Unknown,
    Sent,
    Failed,
    Cancelled,
    Finished,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Job {
    pub build: Id,
    pub printer: Id,
    pub profile: Printer,
    pub plan: Id,
    pub file: Asset,
    pub units: Vec<Id>,
    pub grams: Option<f64>,
    pub minutes: u32,
    pub start: bool,
    pub phase: Phase,
    pub attempt: Option<Id>,
    pub at: i64,
    pub finished: Option<i64>,
    pub reason: String,
    pub locked: bool,
    pub host: Option<Id>,
}
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Queue {
    pub jobs: Map<Job>,
    pub order: Vec<Id>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Evidence {
    pub name: String,
    pub printer: Option<Id>,
    pub build: Option<Id>,
    pub units: Vec<Id>,
    pub at: i64,
    pub grams: Option<f64>,
    pub dismissed: Option<Id>,
    pub verified: Option<Id>,
    pub failed: bool,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Farm {
    #[serde(default)]
    pub rooms: Map<String>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub positions: Map<u16>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub reminders: Map<Map<Reminder>>,
    #[serde(default)]
    pub service: Map<Vec<ServiceEntry>>,
    #[serde(default)]
    pub mapped_spools: Map<Map<Map<Id>>>,
    #[serde(default)]
    pub queue_records: Map<String>,
    pub printers: Map<Printer>,
    pub queue: Queue,
    pub evidence: Map<Evidence>,
    pub mapping: Map<Map<Map<String>>>,
    #[serde(skip)]
    pub undo: Option<(Id, Queue)>,
    pub undo_token: Option<Id>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServiceEntry {
    pub at: i64,
    pub note: String,
    pub next: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed: Option<Completion>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Completion {
    pub task: String,
    pub parts: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Reminder {
    pub task: String,
    pub hours: u32,
    pub days: Option<u32>,
    pub since: i64,
    pub cycle: Id,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Place {
        printer: Id,
        cell: Option<u16>,
    },
    Remind {
        printer: Id,
        task: String,
        hours: u32,
        days: Option<u32>,
    },
    ServiceDone {
        printer: Id,
        reminder: Id,
        parts: String,
        note: String,
    },
    RetireReminder {
        printer: Id,
        reminder: Id,
    },
    Location {
        printer: Id,
        room: String,
    },
    Service {
        printer: Id,
        note: String,
        next: Option<String>,
    },
    Printer {
        id: Option<Id>,
        printer: Printer,
    },
    MapSlots {
        build: Id,
        printer: Id,
        roles: Map<String>,
    },
    Stage {
        build: Id,
        printer: Id,
        file: Asset,
        units: Vec<Id>,
        grams: Option<f64>,
        minutes: u32,
        start: bool,
    },
    Claim {
        job: Id,
        host: Id,
    },
    Outcome {
        job: Id,
        attempt: Id,
        sent: bool,
        reason: String,
    },
    Reconcile {
        job: Id,
        attempt: Id,
        sent: bool,
    },
    Finish {
        job: Id,
        failed: bool,
        #[serde(default)]
        measured: Option<f64>,
    },
    Evidence {
        name: String,
        printer: Option<Id>,
        build: Option<Id>,
        units: Vec<Id>,
        grams: Option<f64>,
        failed: bool,
    },
    Dismiss {
        ids: Vec<Id>,
    },
    UndoDismiss {
        receipt: Id,
    },
    Cancel {
        job: Id,
    },
    Move {
        jobs: Vec<Id>,
        printer: Id,
    },
    Order {
        job: Id,
        position: usize,
    },
    Lock {
        job: Id,
        locked: bool,
    },
    Requeue {
        job: Id,
        printer: Option<Id>,
    },
    Reflow {
        moves: Map<Id>,
    },
    UndoQueue {
        receipt: Id,
    },
}
impl Action {
    pub fn restricted(&self) -> bool {
        matches!(
            self,
            Self::Stage { .. } | Self::Claim { .. } | Self::Outcome { .. } | Self::Reconcile { .. }
        )
    }
    pub fn build_id(&self) -> Option<Id> {
        match self {
            Self::Stage { build, .. } | Self::MapSlots { build, .. } => Some(build.clone()),
            Self::Evidence { build, .. } => build.clone(),
            _ => None,
        }
    }
}
#[derive(Serialize, Clone, Debug)]
pub struct Suggestion {
    pub printer: Option<Id>,
    pub reason: String,
    pub offset: u64,
    pub minutes: u32,
}
impl State {
    pub fn printer(&self, id: &str) -> Result<&Printer> {
        self.farm
            .printers
            .get(id)
            .ok_or_else(|| Error::Missing("Choose a printer.".into()))
    }
    pub fn job(&self, id: &str) -> Result<&Job> {
        self.farm
            .queue
            .jobs
            .get(id)
            .ok_or_else(|| Error::Missing("Unknown queue item.".into()))
    }
    pub fn ready(&self, job: &Job) -> Result<()> {
        let target = self.printer(&job.printer)?;
        let b = self.build(&job.build)?;
        ensure(
            !b.archived && b.revisions.last().is_some_and(|r| r.id == job.plan),
            "The build was archived or revised. Stage a new file.",
        )?;
        ensure(
            job.units
                .iter()
                .all(|id| b.piece(id).is_ok_and(|v| !v.mark.verified())),
            "A linked copy was already verified. Stage a new file.",
        )?;
        ensure(
            !target.offline && !target.maintenance && job.profile.compatible(target),
            "Review the target profile, maintenance and availability.",
        )?;
        ensure(
            job.phase == Phase::Queued,
            "Only an unsent queue item can be dispatched.",
        )?;
        ensure(
            !self.farm.queue.jobs.values().any(|v| {
                v.printer == job.printer
                    && (v.phase == Phase::Unknown || v.phase == Phase::Sent && v.start)
            }),
            "A previous job still needs reconciliation or completion.",
        )?;
        Ok(())
    }
    pub(crate) fn demand(
        &self,
        job: &Job,
        k: &str,
        allocated: &Map<f64>,
    ) -> std::result::Result<Map<f64>, String> {
        let Some(printer) = self.farm.printers.get(k) else {
            return Err("Printer missing".into());
        };
        if !job.profile.compatible(printer) {
            return Err("Model, bed or nozzle mismatch".into());
        }
        if printer.offline || printer.maintenance {
            return Err("Offline or in maintenance".into());
        }
        if self.farm.queue.jobs.values().any(|j| {
            j.printer == k && (j.phase == Phase::Unknown || (j.phase == Phase::Sent && j.start))
        }) {
            return Err("Reconcile or finish the previous print".into());
        }
        let b = &self.builds[&job.build];
        let Some(r) = b
            .revisions
            .last()
            .filter(|r| r.id == job.plan && !b.archived)
        else {
            return Err("Build changed".into());
        };
        if job.units.is_empty() {
            return Err("No linked copies".into());
        }
        let mut demand = Map::<f64>::new();
        let mut unknown_weight = false;
        let mapping = self.farm.mapping.get(&job.build).and_then(|m| m.get(k));
        let by_id: std::collections::BTreeMap<_, _> = b.pieces.iter().map(|u| (&u.id, u)).collect();
        let parts: std::collections::BTreeMap<_, _> =
            r.plan.parts.iter().map(|a| (&a.key, a)).collect();
        for unit in &job.units {
            let u = by_id.get(unit).ok_or("Copy removed")?;
            if u.mark.verified() {
                return Err("Already verified".into());
            }
            let part = parts.get(&u.part).ok_or("Part removed")?;
            let pin = mapping.and_then(|m| m.get(&part.role));
            if let Some(slot) = pin
                && let Some(spool) = self
                    .farm
                    .mapped_spools
                    .get(&job.build)
                    .and_then(|m| m.get(k))
                    .and_then(|m| m.get(&part.role))
                && printer.slots.get(slot).and_then(Option::as_ref) != Some(spool)
            {
                return Err("Loaded spool changed · review the assigned slot".into());
            }
            let unknown = printer.slots.is_empty() || printer.slots.values().any(Option::is_none);
            let (_, spool_id) = printer
                .slots
                .iter()
                .find(|(slot, spool)| {
                    pin.is_none_or(|id| id == *slot)
                        && spool.as_ref().is_some_and(|id| {
                            part.spool.as_ref().is_none_or(|x| x == id)
                                && self.stock.spools.get(id).is_some_and(|s| {
                                    s.color.eq_ignore_ascii_case(&part.color)
                                        && clean(&part.material) == clean(&s.material)
                                })
                        })
                })
                .ok_or(if pin.is_some() {
                    "Review assigned slot"
                } else if unknown {
                    "Loaded material unknown"
                } else {
                    "Wrong material or color"
                })?;
            let id = spool_id.as_ref().ok_or("Unassigned spool")?;
            unknown_weight |= part.grams.is_none();
            *demand.entry(id.clone()).or_default() += part.grams.unwrap_or_default();
        }
        if let Some(grams) = job.grams
            && demand.len() == 1
        {
            for value in demand.values_mut() {
                *value = grams
            }
        } else if unknown_weight {
            return Err("Weight unknown".into());
        }
        for (id, need) in &demand {
            let stock = self.stock.spools[id].grams.ok_or("Stock unknown")?;
            let free = (stock - allocated.get(id).copied().unwrap_or(0.)).max(0.);
            if free < *need {
                return Err(format!(
                    "Spool too light · {free:.1} g left in schedule, {need:.1} g needed"
                ));
            }
        }
        Ok(demand)
    }

    pub fn candidates(&self, job: &Job) -> Map<String> {
        self.farm
            .printers
            .keys()
            .map(|k| {
                let detail = match self.demand(job, k, &Map::new()) {
                    Ok(_) => "Matched material, color, slot and weight".to_string(),
                    Err(e) => e,
                };
                (k.clone(), detail)
            })
            .collect()
    }
    pub fn suggestions(&self) -> Map<Suggestion> {
        self.route_suggestions(None)
    }
    pub(crate) fn route_suggestions(&self, saved: Option<&Map<Suggestion>>) -> Map<Suggestion> {
        let mut load: Map<u64> = self.farm.printers.keys().map(|k| (k.clone(), 0)).collect();
        let mut allocated = Map::new();
        for j in self
            .farm
            .queue
            .jobs
            .values()
            .filter(|j| j.phase == Phase::Sent && j.start)
        {
            if let Ok(weights) = self.demand(j, &j.printer, &allocated) {
                for (k, g) in weights {
                    *allocated.entry(k).or_insert(0.) += g
                }
            }
            *load.entry(j.printer.clone()).or_default() += u64::from(j.minutes);
        }
        let mut out = Map::new();
        for id in &self.farm.queue.order {
            let j = &self.farm.queue.jobs[id];
            if j.phase != Phase::Queued {
                continue;
            }
            let to = if j.locked {
                None
            } else {
                load.iter()
                    .filter(|(k, _)| self.demand(j, k, &allocated).is_ok())
                    .min_by_key(|(k, n)| (**n, k.as_str() != j.printer))
                    .map(|(k, _)| k.clone())
            };
            // Charge time and material to the printer on which the job can actually run.
            let mut to = to.filter(|k| *k != j.printer);
            let blocked = saved.is_some_and(|plan| plan[id].printer != to);
            if blocked {
                to = None;
            }
            let selected = to.as_ref().unwrap_or(&j.printer);
            let reason = match self.demand(j, selected, &allocated) {
                Err(issue) => {
                    if j.locked {
                        format!("Pinned printer · {issue}")
                    } else {
                        issue
                    }
                }
                Ok(weights) => {
                    for (k, g) in weights {
                        *allocated.entry(k).or_insert(0.) += g
                    }
                    if j.locked {
                        "Pinned printer".into()
                    } else if selected == &j.printer {
                        "Keep compatible printer".into()
                    } else {
                        "Earlier opening with compatible stock and profile".into()
                    }
                }
            };
            let time = load.entry(selected.clone()).or_default();
            out.insert(
                id.clone(),
                Suggestion {
                    printer: to,
                    reason: if blocked {
                        "Refresh inventory before moving this job".into()
                    } else {
                        reason
                    },
                    offset: *time,
                    minutes: j.minutes,
                },
            );
            *time += u64::from(j.minutes);
        }
        out
    }
    pub fn check_build(&mut self, k: &str, m: &Move, id: &str, at: i64) -> Result<String> {
        let mut reopen = None;
        match m {
            Move::Inspect {
                evidence: Some(ev),
                good,
                retry,
                ..
            } => {
                let record = self
                    .farm
                    .evidence
                    .get_mut(ev)
                    .ok_or_else(|| Error::Missing("Choose a print record.".into()))?;
                ensure(
                    record.dismissed.is_none()
                        && record.verified.is_none()
                        && record.build.as_deref().is_none_or(|a| a == k),
                    "This print was already handled or belongs to another build.",
                )?;
                ensure(
                    record.units.is_empty()
                        || good
                            .iter()
                            .chain(retry)
                            .all(|unit| record.units.contains(unit)),
                    "Check only copies linked to this print.",
                )?;
                record.verified = Some(id.into());
                record.build = Some(k.into())
            }
            Move::Undo { burst } => {
                reopen = self
                    .build(k)?
                    .bursts
                    .iter()
                    .find(|b| b.id == *burst)
                    .and_then(|b| b.evidence.clone());
            }
            _ => {}
        }
        let label = self.active(k)?.check(m, id, at)?;
        if let Some(key) = reopen
            && let Some(ev) = self.farm.evidence.get_mut(&key)
        {
            ev.verified = None
        }
        Ok(label)
    }
}
fn estimate(value: Option<f64>) -> Result<()> {
    require(
        value.is_none_or(|v| (0.0..=1_000_000.).contains(&v)),
        "Check the estimated weight.",
    )
}
fn job_mut<'a>(queue: &'a mut Queue, key: &str) -> Result<&'a mut Job> {
    queue
        .jobs
        .get_mut(key)
        .ok_or_else(|| Error::Missing("Unknown queue item.".into()))
}
fn queued(j: &Job) -> Result<()> {
    ensure(
        j.phase == Phase::Queued,
        "Only queued files can change position or target.",
    )
}
impl State {
    pub(crate) fn valid_units(&self, build: &str, ids: &[Id]) -> Result<Id> {
        let b = self.build(build)?;
        let rev = b
            .revisions
            .last()
            .ok_or_else(|| Error::Conflict("Accept a plan first.".into()))?;
        let free: BTreeSet<_> = b
            .pieces
            .iter()
            .filter(|u| !u.mark.verified())
            .map(|u| &u.id)
            .collect();
        require(
            !b.archived
                && distinct(ids)
                && ids.len() <= 10000
                && ids.iter().all(|k| free.contains(k)),
            "Review the links to outstanding copies.",
        )?;
        Ok(rev.id.clone())
    }
    pub fn manage(&mut self, action: &Action, id: &str, at: i64) -> Result<String> {
        use Action::*;
        if matches!(
            action,
            Move { .. }
                | Order { .. }
                | Lock { .. }
                | Requeue { .. }
                | Reflow { .. }
                | Cancel { .. }
        ) {
            self.farm.undo = Some((id.to_owned(), self.farm.queue.clone()));
            self.farm.undo_token = Some(id.to_owned())
        } else if !matches!(action, UndoQueue { .. }) {
            self.farm.undo = None;
            self.farm.undo_token = None
        }
        match action {
            Place { printer, cell } => {
                let name = self.printer(printer)?.name.clone();
                require(
                    cell.is_none_or(|n| (1..=300).contains(&n)),
                    "Choose a shelf position.",
                )?;
                let room = |key: &str| self.farm.rooms.get(key).map(String::as_str).unwrap_or("");
                let prior = self.farm.positions.remove(printer);
                if let Some(to) = cell {
                    let displaced = self
                        .farm
                        .positions
                        .iter()
                        .find(|(k, pos)| **pos == *to && room(k) == room(printer))
                        .map(|(k, _)| k.clone());
                    if let Some(k) = displaced {
                        if let Some(from) = prior {
                            self.farm.positions.insert(k, from);
                        } else {
                            self.farm.positions.remove(&k);
                        }
                    }
                    self.farm.positions.insert(printer.clone(), *to);
                }
                Ok(format!("Moved {name} in the room layout"))
            }
            Remind {
                printer,
                task,
                hours,
                days,
            } => {
                let name = self.printer(printer)?.name.clone();
                text(task, 100, "a service task")?;
                require(
                    (1..=100_000).contains(hours) && days.is_none_or(|d| (1..=3650).contains(&d)),
                    "Choose 1 to 100,000 print hours and up to 3,650 days.",
                )?;
                let tasks = self.farm.reminders.entry(printer.clone()).or_default();
                require(
                    tasks.len() < 64 && !tasks.values().any(|r| clean(&r.task) == clean(task)),
                    "Use a different task name, up to 64 reminders per printer.",
                )?;
                tasks.insert(
                    id.into(),
                    Reminder {
                        task: task.trim().into(),
                        hours: *hours,
                        days: *days,
                        since: at,
                        cycle: id.into(),
                    },
                );
                Ok(format!("Added service reminder for {name}"))
            }
            RetireReminder { printer, reminder } => {
                let name = self.printer(printer)?.name.clone();
                let old = self
                    .farm
                    .reminders
                    .get_mut(printer)
                    .and_then(|tasks| tasks.remove(reminder))
                    .ok_or_else(|| Error::Conflict("This reminder has changed.".into()))?;
                Ok(format!("Stopped reminder for {name} · {}", old.task))
            }
            ServiceDone {
                printer,
                reminder,
                parts,
                note,
            } => {
                let name = self.printer(printer)?.name.clone();
                if !parts.is_empty() {
                    text(parts, 240, "the parts used")?;
                }
                if !note.is_empty() {
                    text(note, 500, "a service note")?;
                }
                let r = self
                    .farm
                    .reminders
                    .get_mut(printer)
                    .and_then(|tasks| tasks.get_mut(reminder))
                    .ok_or_else(|| Error::Conflict("This reminder has changed.".into()))?;
                r.cycle = id.into();
                r.since = at;
                self.farm
                    .service
                    .entry(printer.clone())
                    .or_default()
                    .push(ServiceEntry {
                        at,
                        note: note.clone(),
                        next: None,
                        completed: Some(Completion {
                            task: r.task.clone(),
                            parts: parts.clone(),
                        }),
                    });
                Ok(format!("Serviced {name} · {}", r.task))
            }
            Location { printer, room } => {
                self.printer(printer)?;
                if !room.is_empty() {
                    text(room, 100, "a printer location")?;
                }
                if self
                    .farm
                    .rooms
                    .get(printer)
                    .map(String::as_str)
                    .unwrap_or("")
                    != room
                {
                    self.farm.positions.remove(printer);
                }
                self.farm.rooms.insert(printer.clone(), room.clone());
                Ok("Saved printer location".into())
            }
            Service {
                printer,
                note,
                next,
            } => {
                let name = self.printer(printer)?.name.clone();
                text(note, 500, "a maintenance record")?;
                if let Some(date) = next {
                    require(
                        date.parse::<chrono::NaiveDate>().is_ok(),
                        "Choose a valid next service date.",
                    )?;
                }
                self.farm
                    .service
                    .entry(printer.clone())
                    .or_default()
                    .push(ServiceEntry {
                        at,
                        completed: None,
                        note: note.clone(),
                        next: next.clone(),
                    });
                Ok(format!("Recorded maintenance on {name}"))
            }
            Printer {
                id: prior,
                printer: p,
            } => {
                text(&p.name, 96, "a printer name")?;
                text(&p.model, 96, "a machine profile")?;
                require(
                    [p.width, p.depth, p.height]
                        .iter()
                        .all(|n| (10..=5000).contains(n))
                        && (0.05..=5.0).contains(&p.nozzle)
                        && p.notes.len() <= 4000,
                    "Check the bed size, nozzle and notes.",
                )?;
                require(
                    p.slots.len() <= 64
                        && p.slots.iter().all(|(k, v)| {
                            key(k).is_ok()
                                && v.as_ref().is_none_or(|i| self.stock.spools.contains_key(i))
                        }),
                    "Choose valid loaded spools or unknown.",
                )?;
                if let Some(k) = prior {
                    let old = self.printer(k)?;
                    ensure(
                        old.driver == p.driver,
                        "Add a separate printer to use another driver.",
                    )?;
                    ensure(
                        !self
                            .farm
                            .queue
                            .jobs
                            .values()
                            .any(|j| j.printer == *k && j.phase == Phase::Unknown),
                        "Reconcile this printer before editing it.",
                    )?
                }
                self.farm
                    .printers
                    .insert(prior.as_deref().unwrap_or(id).into(), p.clone());
                Ok(format!("Saved printer {}", p.name))
            }
            MapSlots {
                build,
                printer,
                roles,
            } => {
                let p = self.printer(printer)?;
                let plan = self.build(build)?.accepted()?;
                for (role, slot) in roles {
                    let spool = p
                        .slots
                        .get(slot)
                        .and_then(|v| v.as_ref())
                        .and_then(|v| self.stock.spools.get(v))
                        .ok_or_else(|| Error::Invalid("Choose a loaded slot.".into()))?;
                    require(
                        plan.parts.iter().any(|a| &a.role == role)
                            && plan.parts.iter().filter(|a| &a.role == role).all(|a| {
                                clean(&a.material) == clean(&spool.material)
                                    && a.color.eq_ignore_ascii_case(&spool.color)
                                    && a.spool
                                        .as_ref()
                                        .is_none_or(|i| p.slots[slot].as_ref() == Some(i))
                            }),
                        "Choose a slot matching this role's material, color and spool.",
                    )?
                }
                let assigned = roles
                    .iter()
                    .filter_map(|(role, slot)| Some((role.clone(), p.slots[slot].clone()?)))
                    .collect();
                self.farm
                    .mapped_spools
                    .entry(build.clone())
                    .or_default()
                    .insert(printer.clone(), assigned);
                self.farm
                    .mapping
                    .entry(build.clone())
                    .or_default()
                    .insert(printer.clone(), roles.clone());
                Ok("Saved manual slot choices".into())
            }
            Stage {
                build,
                printer,
                file,
                units,
                grams,
                minutes,
                start,
            } => {
                let plan = self.valid_units(build, units)?;
                let profile = self.printer(printer)?.clone();
                crate::files::path_ok(&file.path)?;
                require(
                    !file.path.contains('/')
                        && file.kind == "toolpath"
                        && file.bytes > 0
                        && file.bytes <= 64 * 1024 * 1024
                        && file.hash.len() == 64
                        && file.hash.bytes().all(|b| b.is_ascii_hexdigit()),
                    "Choose a sliced G-code file up to 64 MiB.",
                )?;
                estimate(*grams)?;
                require(*minutes <= 100000, "Enter a run time in minutes.")?;
                let item = Job {
                    build: build.clone(),
                    printer: printer.clone(),
                    profile,
                    plan,
                    file: file.clone(),
                    units: units.clone(),
                    grams: *grams,
                    minutes: *minutes,
                    start: *start,
                    phase: Phase::Queued,
                    attempt: None,
                    at,
                    finished: None,
                    reason: String::new(),
                    locked: false,
                    host: None,
                };
                self.farm.queue.jobs.insert(id.into(), item);
                self.farm.queue.order.push(id.into());
                Ok(format!(
                    "Queued {} for {} · no upload",
                    file.path,
                    self.printer(printer)?.name
                ))
            }
            Claim { job, host } => {
                let j = self.job(job)?;
                self.ready(j)?;
                key(host)?;
                ensure(
                    self.settings.integrations.contains("farm")
                        && self.printer(&j.printer)?.driver.supports_upload(),
                    "Enable a supported printer connection first.",
                )?;
                let j = job_mut(&mut self.farm.queue, job)?;
                j.phase = Phase::Unknown;
                j.attempt = Some(id.into());
                j.host = Some(host.clone());
                Ok(format!(
                    "Admitted one {} for {}",
                    if j.start {
                        "upload and start"
                    } else {
                        "upload"
                    },
                    j.file.path
                ))
            }
            Reconcile { job, attempt, sent }
            | Outcome {
                job, attempt, sent, ..
            } => {
                let j = job_mut(&mut self.farm.queue, job)?;
                ensure(
                    j.phase == Phase::Unknown && j.attempt.as_ref() == Some(attempt),
                    "Choose the outstanding attempt for this exact item.",
                )?;
                j.phase = if *sent { Phase::Sent } else { Phase::Failed };
                j.reason = match action {
                    Outcome { reason, .. } => reason.clone(),
                    _ => "User reconciliation".into(),
                };
                Ok(format!("{} · {:?} · {}", j.file.path, j.phase, j.reason))
            }
            Finish {
                job,
                failed,
                measured,
            } => {
                estimate(*measured)?;
                let j = job_mut(&mut self.farm.queue, job)?;
                ensure(
                    j.phase == Phase::Sent,
                    "Only an acknowledged send can finish.",
                )?;
                j.phase = if *failed {
                    Phase::Failed
                } else {
                    Phase::Finished
                };
                j.finished = Some(at);
                self.farm.evidence.insert(
                    id.into(),
                    crate::farm::Evidence {
                        name: j.file.path.clone(),
                        printer: Some(j.printer.clone()),
                        build: Some(j.build.clone()),
                        units: j.units.clone(),
                        at,
                        grams: measured.or(j.grams),
                        dismissed: None,
                        verified: None,
                        failed: *failed,
                    },
                );
                Ok(format!(
                    "{} · {:?} · inspection needed",
                    j.file.path, j.phase
                ))
            }
            Evidence {
                name,
                printer,
                build,
                units,
                grams,
                failed,
            } => {
                text(name, 255, "a print name")?;
                if let Some(k) = printer {
                    self.printer(k)?;
                }
                if let Some(b) = build {
                    self.valid_units(b, units)?;
                } else {
                    require(units.is_empty(), "Choose a build before linking copies.")?
                }
                estimate(*grams)?;
                self.farm.evidence.insert(
                    id.into(),
                    crate::farm::Evidence {
                        name: name.clone(),
                        printer: printer.clone(),
                        build: build.clone(),
                        units: units.clone(),
                        at,
                        grams: *grams,
                        dismissed: None,
                        verified: None,
                        failed: *failed,
                    },
                );
                Ok(format!("{name} · awaiting inspection"))
            }
            Dismiss { ids } => {
                require(
                    distinct(ids) && !ids.is_empty(),
                    "Choose distinct print records.",
                )?;
                for key in ids {
                    let e = self
                        .farm
                        .evidence
                        .get_mut(key)
                        .ok_or_else(|| Error::Missing("Unknown print.".into()))?;
                    ensure(
                        e.verified.is_none() && e.dismissed.is_none(),
                        "Check the latest print records.",
                    )?;
                    e.dismissed = Some(id.into())
                }
                Ok(format!("Dismissed {} print records", ids.len()))
            }
            UndoDismiss { receipt } => {
                let mut count = 0;
                for e in self
                    .farm
                    .evidence
                    .values_mut()
                    .filter(|e| e.dismissed.as_ref() == Some(receipt))
                {
                    e.dismissed = None;
                    count += 1
                }
                ensure(count > 0, "No dismissals remain for that action.")?;
                Ok(format!("Reopened {count} print records"))
            }

            Cancel { job } => {
                let item = job_mut(&mut self.farm.queue, job)?;
                queued(item)?;
                item.phase = Phase::Cancelled;
                Ok(format!("Removed {} from the queue", item.file.path))
            }
            Move { jobs, printer } => {
                let dest = self.printer(printer)?.clone();
                require(!jobs.is_empty() && distinct(jobs), "Choose distinct jobs.")?;
                let mut skipped = vec![];
                let mut n = 0;
                for k in jobs {
                    let j = job_mut(&mut self.farm.queue, k)?;
                    let reason = if j.phase != Phase::Queued {
                        "already handled"
                    } else if !dest.compatible(&j.profile) {
                        "profile mismatch"
                    } else if j.printer == *printer {
                        "already there"
                    } else {
                        j.printer = printer.clone();
                        j.locked = true;
                        n += 1;
                        continue;
                    };
                    skipped.push(format!("{} ({reason})", j.file.path))
                }
                ensure(n > 0, skipped.join(", "))?;
                Ok(format!(
                    "Moved {n} to {}. Skipped {} {}",
                    dest.name,
                    skipped.len(),
                    skipped.join(", ")
                ))
            }
            Order { job, position } => {
                let j = self.job(job)?;
                queued(j)?;
                let printer = &j.printer;
                let q = &self.farm.queue;
                let indices: Vec<_> = q
                    .order
                    .iter()
                    .enumerate()
                    .filter_map(|(i, k)| {
                        (q.jobs[k].phase == Phase::Queued && q.jobs[k].printer == *printer)
                            .then_some(i)
                    })
                    .collect();
                let mut subset: Vec<_> = indices.iter().map(|i| q.order[*i].clone()).collect();
                require(
                    *position < subset.len(),
                    "Choose a position in this printer's queue.",
                )?;
                subset.retain(|k| k != job);
                subset.insert(*position, job.clone());
                for (i, k) in indices.into_iter().zip(subset) {
                    self.farm.queue.order[i] = k
                }
                Ok(format!("Moved queue item to position {}", position + 1))
            }
            Lock { job, locked } => {
                let j = job_mut(&mut self.farm.queue, job)?;
                queued(j)?;
                j.locked = *locked;
                Ok(if *locked {
                    "Pinned target printer"
                } else {
                    "Released target printer"
                }
                .into())
            }
            Requeue { job, printer } => {
                let j = self.job(job)?;
                ensure(
                    matches!(j.phase, Phase::Failed | Phase::Finished | Phase::Cancelled),
                    "Only finished, cancelled or failed items can be queued again.",
                )?;
                let target = printer.as_ref().unwrap_or(&j.printer);
                ensure(
                    j.profile.compatible(self.printer(target)?),
                    "Different profile. Slice a new file.",
                )?;
                let item = Job {
                    phase: Phase::Queued,
                    start: false,
                    attempt: None,
                    at,
                    finished: None,
                    reason: String::new(),
                    host: None,
                    locked: true,
                    printer: target.clone(),
                    ..j.clone()
                };
                self.farm.queue.jobs.insert(id.into(), item);
                self.farm.queue.order.push(id.into());
                Ok("Queued a new upload-only copy".into())
            }
            Reflow { moves } => {
                let valid = self.suggestions();
                ensure(
                    !moves.is_empty()
                        && moves.iter().all(|(k, p)| {
                            valid.get(k).is_some_and(|v| v.printer.as_ref() == Some(p))
                        }),
                    "Review updated routing suggestions first.",
                )?;
                for (k, p) in moves {
                    job_mut(&mut self.farm.queue, k)?.printer = p.clone()
                }
                Ok(format!("Reassigned {} queued files", moves.len()))
            }
            UndoQueue { receipt } => {
                let (change, prior) = self.farm.undo.take().ok_or_else(|| {
                    Error::Conflict("The queue changed. Review the latest positions.".into())
                })?;
                ensure(
                    change == *receipt,
                    "This change is no longer the latest queue edit.",
                )?;
                self.farm.queue = prior;
                self.farm.undo_token = None;
                Ok("Reversed queue edit".into())
            }
        }
    }
}
