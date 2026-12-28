use crate::{domain::*, error::*};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(schemars::JsonSchema, Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Move {
    Batch {
        name: String,
        ids: Vec<Id>,
        #[serde(default)]
        id: Option<Id>,
    },
    Release {
        batch: Id,
    },
    Arrange {
        batches: Vec<Batch>,
    },
    Inspect {
        good: Vec<Id>,
        retry: Vec<Id>,
        #[serde(default)]
        batch: Option<Id>,
        #[serde(default)]
        plate: Option<Id>,
        #[serde(default)]
        evidence: Option<Id>,
    },
    Outside {
        part: Id,
        count: u32,
    },
    Attribute {
        unit: Id,
        batch: Id,
    },
    Fit {
        ids: Vec<Id>,
    },
    Remove {
        ids: Vec<Id>,
    },
    Correct {
        ids: Vec<Id>,
    },
    Undo {
        burst: Id,
    },
}
impl Build {
    fn set_batches(&mut self, layout: Vec<Batch>) -> Result<()> {
        let mut names = BTreeSet::new();
        let mut groups = BTreeSet::new();
        let mut used = BTreeSet::new();
        let original: std::collections::BTreeMap<_, _> = self
            .batches
            .iter()
            .flat_map(|g| g.ids.iter().map(move |i| (i, &g.id)))
            .collect();
        let by_id: std::collections::BTreeMap<_, _> =
            self.pieces.iter().map(|u| (&u.id, u)).collect();
        for group in &layout {
            key(&group.id)?;
            text(&group.name, 80, "a batch name")?;
            require(
                names.insert(clean(&group.name))
                    && groups.insert(&group.id)
                    && !group.ids.is_empty(),
                "Use distinct names and include pieces in each batch.",
            )?;
            for id in &group.ids {
                let item = by_id.get(id).ok_or_else(|| {
                    Error::Conflict("This copy is absent from the accepted plan.".into())
                })?;
                ensure(
                    !item.mark.verified() || original.get(id).copied() == Some(&group.id),
                    "An inspected copy must stay in its original batch.",
                )?;
                require(used.insert(id), "A piece can only belong to one batch.")?;
            }
        }
        for u in &self.pieces {
            if u.pending {
                ensure(
                    original.contains_key(&u.id) == used.contains(&u.id),
                    "Resolve pending batch credit first.",
                )?
            }
        }
        self.batches = layout;
        Ok(())
    }
    fn apply_marks(
        &mut self,
        receipt: &str,
        at: i64,
        label: String,
        updates: Map<Mark>,
        pending: bool,
        evidence: Option<Id>,
    ) -> Result<()> {
        require(!updates.is_empty(), "Choose at least one copy.")?;
        let mut before = vec![];
        for u in &mut self.pieces {
            if let Some(next) = updates.get(&u.id) {
                let valid = match next {
                    Mark::Verified => matches!(u.mark, Mark::Open | Mark::Retry | Mark::Fitted),
                    Mark::Retry => u.mark != Mark::Fitted,
                    Mark::Fitted => u.mark == Mark::Verified,
                    Mark::Open => false,
                };
                ensure(
                    valid,
                    "The physical state changed. Check the selected pieces.",
                )?;
                before.push(u.clone());
                u.mark = *next;
                if matches!(next, Mark::Retry) {
                    u.pending = false
                } else if pending {
                    u.pending = true
                }
                u.last = receipt.into()
            }
        }
        require(
            before.len() == updates.len(),
            "A selected piece no longer belongs to this plan.",
        )?;
        self.bursts.push(Burst {
            id: receipt.into(),
            at,
            label,
            before,
            undone: false,
            evidence,
        });
        Ok(())
    }
    pub fn check(&mut self, m: &Move, id: &str, at: i64) -> Result<String> {
        self.accepted()?;
        let label = match m {
            Move::Batch {
                name,
                ids,
                id: existing,
            } => {
                let mut layout = self.batches.clone();
                if let Some(k) = existing {
                    let batch = layout
                        .iter_mut()
                        .find(|g| g.id == *k)
                        .ok_or_else(|| Error::Missing("Batch missing.".into()))?;
                    batch.name = name.clone();
                    batch.ids = ids.clone()
                } else {
                    layout.push(Batch {
                        id: id.into(),
                        name: name.clone(),
                        ids: ids.clone(),
                    })
                }
                self.set_batches(layout)?;
                format!("{name} · {} assigned", ids.len())
            }
            Move::Release { batch } => {
                let pos = self
                    .batches
                    .iter()
                    .position(|g| g.id == *batch)
                    .ok_or_else(|| Error::Missing("Choose a batch.".into()))?;
                let mut layout = self.batches.clone();
                let released = layout.remove(pos);
                self.set_batches(layout)?;
                format!("{} · remaining pieces released", released.name)
            }
            Move::Arrange { batches } => {
                self.set_batches(batches.clone())?;
                "Batch order and assignments saved".into()
            }
            Move::Inspect {
                good,
                retry,
                batch,
                plate,
                evidence,
            } => {
                let ids: Vec<_> = good.iter().chain(retry).cloned().collect();
                require(distinct(&ids), "A piece has two verdicts.")?;
                require(
                    batch.is_none() || plate.is_none(),
                    "Choose a single plate or batch.",
                )?;
                let chosen: BTreeSet<_> = ids.iter().collect();
                let label = if let Some(k) = plate {
                    let group = self
                        .production
                        .plates
                        .iter()
                        .find(|g| g.id == *k)
                        .ok_or_else(|| Error::Missing("Choose an existing plate.".into()))?;
                    require(
                        group
                            .items
                            .iter()
                            .filter(|p| chosen.contains(&p.unit))
                            .count()
                            == ids.len(),
                        "Check only the copies on this plate.",
                    )?;
                    group.name.clone()
                } else if let Some(k) = batch {
                    let group = self
                        .batches
                        .iter()
                        .find(|g| g.id == *k)
                        .ok_or_else(|| Error::Missing("Choose a batch.".into()))?;
                    require(
                        group.ids.iter().filter(|i| chosen.contains(*i)).count() == ids.len(),
                        "Check pieces from this batch only.",
                    )?;
                    group.name.clone()
                } else {
                    "Bench check".into()
                };
                ensure(
                    !self
                        .pieces
                        .iter()
                        .any(|u| u.mark.verified() && chosen.contains(&u.id)),
                    "A copy is already verified.",
                )?;
                if batch.is_none() && plate.is_none() && evidence.is_none() {
                    ensure(
                        !self
                            .batches
                            .iter()
                            .flat_map(|b| &b.ids)
                            .any(|uid| chosen.contains(uid)),
                        "Choose the batch for this piece, or record an outside print.",
                    )?
                }
                let updates = good
                    .iter()
                    .map(|u| (u.clone(), Mark::Verified))
                    .chain(retry.iter().map(|u| (u.clone(), Mark::Retry)))
                    .collect();
                let message = format!(
                    "{label} · {} verified · {} to reprint",
                    good.len(),
                    retry.len()
                );
                self.apply_marks(id, at, message.clone(), updates, false, evidence.clone())?;
                message
            }
            Move::Outside { part, count } => {
                let free: Vec<_> = self
                    .pieces
                    .iter()
                    .filter(|u| u.part == *part && !u.mark.verified())
                    .collect();
                require(
                    *count > 0 && *count as usize <= free.len(),
                    "Choose no more than the remaining pieces.",
                )?;
                let choices: BTreeSet<_> = free
                    .iter()
                    .map(|u| self.batches.iter().position(|g| g.ids.contains(&u.id)))
                    .collect();
                let pending = choices.len() > 1;
                let updates = free
                    .into_iter()
                    .take(*count as usize)
                    .map(|u| (u.id.clone(), Mark::Verified))
                    .collect();
                let message = format!(
                    "Outside print · {count} verified{}",
                    if pending { " · assign batch" } else { "" }
                );
                self.apply_marks(id, at, message.clone(), updates, pending, None)?;
                message
            }
            Move::Attribute { unit, batch } => {
                let piece = self.piece(unit)?;
                ensure(
                    piece.pending && piece.mark.verified(),
                    "This piece has no pending batch choice.",
                )?;
                let target = self
                    .batches
                    .iter()
                    .position(|g| g.id == *batch)
                    .ok_or_else(|| Error::Missing("Choose a batch.".into()))?;
                let prior = self.batches.iter().position(|g| g.ids.contains(unit));
                if prior != Some(target) {
                    let slot = self.batches[target]
                        .ids
                        .iter()
                        .position(|i| {
                            self.piece(i)
                                .is_ok_and(|u| u.part == piece.part && !u.mark.verified())
                        })
                        .ok_or_else(|| {
                            Error::Conflict("There is no matching space in this batch.".into())
                        })?;
                    let other =
                        std::mem::replace(&mut self.batches[target].ids[slot], unit.clone());
                    if let Some(before) = prior {
                        let slots = &mut self.batches[before].ids;
                        let pos = slots
                            .iter()
                            .position(|i| i == unit)
                            .ok_or(Error::Interrupted)?;
                        slots[pos] = other;
                    }
                }
                self.pieces
                    .iter_mut()
                    .find(|u| u.id == *unit)
                    .ok_or(Error::Interrupted)?
                    .pending = false;
                format!(
                    "One existing credit assigned to {}",
                    self.batches[target].name
                )
            }
            Move::Fit { ids } | Move::Remove { ids } | Move::Correct { ids } => {
                let (from, to, title) = match m {
                    Move::Fit { .. } => (Mark::Verified, Mark::Fitted, "Fitted"),
                    Move::Remove { .. } => (Mark::Fitted, Mark::Verified, "Removed from assembly"),
                    _ => (Mark::Verified, Mark::Retry, "Returned to reprint"),
                };
                require(distinct(ids), "Select a copy once.")?;
                let chosen: BTreeSet<_> = ids.iter().collect();
                ensure(
                    self.pieces
                        .iter()
                        .filter(|u| u.mark == from && chosen.contains(&u.id))
                        .count()
                        == ids.len(),
                    "Check whether this copy is verified or fitted first.",
                )?;
                let label = format!("{title} · {}", ids.len());
                self.apply_marks(
                    id,
                    at,
                    label.clone(),
                    ids.iter().map(|i| (i.clone(), to)).collect(),
                    false,
                    None,
                )?;
                label
            }
            Move::Undo { burst } => {
                let record = self
                    .bursts
                    .iter_mut()
                    .find(|u| u.id == *burst)
                    .ok_or_else(|| Error::Missing("Unknown inspection.".into()))?;
                ensure(!record.undone, "This change has already been undone.")?;
                let prior: std::collections::BTreeMap<_, _> =
                    record.before.iter().map(|p| (&p.id, p)).collect();
                let mut restored = 0;
                for item in &mut self.pieces {
                    if item.last == *burst
                        && let Some(before) = prior.get(&item.id)
                    {
                        *item = (*before).clone();
                        restored += 1;
                    }
                }
                ensure(
                    restored == prior.len(),
                    "Later work affects this piece. Undo that change first or correct it individually.",
                )?;
                record.undone = true;
                format!("Reversed {}", record.label)
            }
        };
        Ok(label)
    }
}
