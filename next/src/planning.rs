use crate::{domain::*, error::*};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(schemars::JsonSchema, Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Resolution {
    Carry,
    Replace,
}
#[derive(Clone, Debug, Serialize)]
pub struct Difference {
    pub added: Vec<Id>,
    pub removed: Vec<Piece>,
    pub changed: Vec<Id>,
    pub unresolved: Vec<Id>,
    pub affected: Vec<Id>,
    pub units: Vec<Piece>,
    pub plates: Vec<Id>,
    pub batch_changes: Vec<Id>,
    pub duplicate: Option<String>,
    pub coverage: Vec<crate::brief::Coverage>,
}

impl State {
    pub fn validate_plan(&self, plan: &Plan) -> Result<()> {
        text(&plan.name, 96, "a build name")?;
        plan.order.validate()?;
        require(
            plan.parts.len() <= 2048 && plan.layers.len() <= 128,
            "A plan supports 2,048 parts and 128 sources.",
        )?;
        require(
            plan.brief.len() <= 32000 && plan.pending.len() <= 128 && plan.options.len() <= 256,
            "The brief or choice list is too long.",
        )?;
        for choice in &plan.pending {
            text(choice, 240, "a pending choice")?
        }
        for s in [&plan.kit, &plan.size, &plan.variant] {
            if !s.is_empty() {
                text(s, 120, "a kit, size or variant")?
            }
        }
        let mut layers = BTreeSet::new();
        for l in &plan.layers {
            require(
                layers.insert(&l.source),
                "A source may occur once per plan.",
            )?;
            self.version(&l.source, &l.version)?;
            require(
                matches!(l.role.as_str(), "base" | "layer" | "variant" | "reference"),
                "Choose a source role.",
            )?;
        }
        let mut keys = BTreeSet::new();
        let mut total = 0;
        for part in &plan.parts {
            key(&part.key)?;
            require(keys.insert(&part.key), "A part was included twice.")?;
            text(&part.name, 160, "a part name")?;
            text(&part.slot, 512, "a part slot")?;
            require(
                part.quantity > 0 && part.quantity <= 10000,
                "Enter a quantity between 1 and 10,000.",
            )?;
            total += part.quantity;
            require(total <= 50000, "This build exceeds 50,000 copies.")?;
            require(color(&part.color), "Choose a six-digit color.")?;
            require(
                part.grams
                    .is_none_or(|g| g.is_finite() && (0.0..=100000.0).contains(&g))
                    && part.minutes.is_none_or(|m| m <= 1000000),
                "Check the estimated weight and time.",
            )?;
            require(
                part.material.len() <= 100
                    && part.role.len() <= 120
                    && matches!(part.orientation, 0 | 90 | 180 | 270),
                "Check the material, role and rotation.",
            )?;
            self.asset(plan, part)?;
            if let Some(id) = &part.spool {
                let spool = self
                    .stock
                    .spools
                    .get(id)
                    .ok_or_else(|| Error::Invalid("The chosen spool is unavailable.".into()))?;
                require(
                    spool.color.eq_ignore_ascii_case(&part.color)
                        && clean(&spool.material) == clean(&part.material),
                    "The selected spool must match the material and color.",
                )?;
            }
        }
        plan.audit()?;
        for (item, r) in &plan.hardware {
            require(
                self.stock.items.contains_key(item)
                    && r.expected <= 1000000
                    && r.required <= 1000000,
                "Choose existing hardware and check the counts.",
            )?
        }
        Ok(())
    }
    pub fn duplicate_order(&self, exclude: &str, no: &str) -> Option<Id> {
        if no.trim().is_empty() {
            return None;
        }
        self.builds
            .iter()
            .find(|(k, b)| {
                k.as_str() != exclude
                    && !b.archived
                    && b.accepted()
                        .is_ok_and(|p| clean(&p.order.number) == clean(no))
            })
            .map(|(k, _)| k.clone())
    }
    pub fn draft(&mut self, id: &str, plan: Plan) -> Result<()> {
        self.validate_plan(&plan)?;
        let orders = self.settings.orders;
        let b = self.active(id)?;
        if !orders {
            require(
                b.working()?.order == plan.order,
                "Enable Orders before editing order details.",
            )?
        }
        b.draft = Some(plan);
        Ok(())
    }
    pub fn preview(
        &self,
        id: &str,
        candidate: &Plan,
        resolve: &Map<Resolution>,
        seed: &str,
    ) -> Result<Difference> {
        self.validate_plan(candidate)?;
        let b = self.build(id)?;
        let old: Map<_> = b
            .revisions
            .last()
            .into_iter()
            .flat_map(|r| &r.plan.parts)
            .map(|p| (p.key.clone(), p))
            .collect();
        let mut changed = vec![];
        let mut unresolved = vec![];
        let mut added = vec![];
        let mut units = vec![];
        let mut kept = BTreeSet::new();
        let mut prior: Map<Vec<_>> = Map::new();
        for u in &b.pieces {
            prior.entry(u.part.clone()).or_default().push(u)
        }
        for p in &candidate.parts {
            let mut copies = prior.remove(&p.key).unwrap_or_default();
            let replaced = old
                .get(&p.key)
                .is_some_and(|q| p.hash != q.hash || p.source != q.source || p.path != q.path);
            if replaced {
                changed.push(p.key.clone());
                match resolve.get(&p.key) {
                    None => unresolved.push(p.key.clone()),
                    Some(Resolution::Carry) => {}
                    Some(Resolution::Replace) => copies.clear(),
                }
            }
            // Protect fitted and verified identities when shrinking a quantity.
            copies.sort_by_key(|u| {
                (
                    match u.mark {
                        Mark::Fitted => 0,
                        Mark::Verified => 1,
                        Mark::Retry => 2,
                        Mark::Open => 3,
                    },
                    u.number,
                )
            });
            copies.truncate(p.quantity as usize);
            copies.sort_by_key(|u| u.number);
            let mut number = copies.last().map_or(0, |u| u.number);
            for u in &copies {
                kept.insert(&u.id);
                units.push((*u).clone())
            }
            for _ in copies.len()..p.quantity as usize {
                number += 1;
                let uid = format!("{seed}.u{}", added.len() + 1);
                units.push(Piece {
                    id: uid.clone(),
                    part: p.key.clone(),
                    number,
                    mark: Mark::Open,
                    pending: false,
                    last: seed.to_owned(),
                });
                added.push(uid)
            }
        }
        require(
            resolve.keys().all(|k| changed.contains(k)),
            "A replacement choice no longer applies.",
        )?;
        let removed: Vec<_> = b
            .pieces
            .iter()
            .filter(|u| !kept.contains(&u.id))
            .cloned()
            .collect();
        let affected = removed
            .iter()
            .filter(|u| u.mark.verified())
            .map(|u| u.id.clone())
            .collect();
        let resized = |us: &[Id]| us.iter().any(|u| !kept.contains(u));
        let batch_changes = b
            .batches
            .iter()
            .filter(|g| resized(&g.ids))
            .map(|g| g.id.clone())
            .collect();
        let mut layout_changes = changed.clone();
        layout_changes.extend(
            candidate
                .parts
                .iter()
                .filter(|p| {
                    old.get(&p.key).is_some_and(|q| {
                        p.orientation != q.orientation
                            || p.material != q.material
                            || p.color != q.color
                            || p.spool != q.spool
                    })
                })
                .map(|p| p.key.clone()),
        );
        let plates = b.production.affected(&kept, &layout_changes, b);
        let duplicate = self.duplicate_order(id, &candidate.order.number);
        Ok(Difference {
            added,
            removed,
            changed,
            unresolved,
            affected,
            units,
            duplicate,
            coverage: candidate.audit()?,
            batch_changes,
            plates,
        })
    }
    pub fn accept(
        &mut self,
        id: &str,
        seed: &str,
        at: i64,
        resolve: &Map<Resolution>,
        ack: &[Id],
    ) -> Result<()> {
        let plan = self
            .build(id)?
            .draft
            .as_ref()
            .ok_or_else(|| Error::Conflict("There is no draft to accept.".into()))?;
        ensure(
            self.settings.orders
                || self
                    .build(id)?
                    .accepted()
                    .map(|p| &p.order)
                    .cloned()
                    .unwrap_or_default()
                    == plan.order,
            "A hidden detail changed. Restore the relevant setting to review it before accepting.",
        )?;
        require(!plan.parts.is_empty(), "Choose at least one part.")?;
        let mut slots = BTreeSet::new();
        require(
            plan.parts.iter().all(|p| slots.insert(clean(&p.slot))),
            "Two files fill the same slot. Keep one or give them distinct slots.",
        )?;
        require(
            plan.layers.iter().filter(|l| l.role == "base").count() == 1,
            "Choose one base source.",
        )?;
        let diff = self.preview(id, plan, resolve, seed)?;
        ensure(
            diff.duplicate.is_none(),
            "That order number already belongs to another active build.",
        )?;
        ensure(
            !diff.coverage.iter().any(|c| c.unresolved()),
            "Resolve the differences in brief coverage first.",
        )?;
        ensure(
            diff.unresolved.is_empty(),
            "Review each changed file and decide whether prior pieces still fit.",
        )?;
        ensure(
            !diff.removed.iter().any(|u| u.mark == Mark::Fitted),
            "Remove fitted copies from the assembly before retiring them.",
        )?;
        ensure(
            distinct(ack)
                && diff.affected.len() == ack.len()
                && diff.affected.iter().all(|u| ack.contains(u)),
            "Confirm each verified copy that will leave this revision.",
        )?;
        let b = self.active(id)?;
        let draft = b
            .draft
            .take()
            .ok_or_else(|| Error::Conflict("The draft has changed.".into()))?;
        ensure(
            b.accepted().ok() != Some(&draft),
            "There are no changes to accept.",
        )?;
        let ids: BTreeSet<_> = diff.units.iter().map(|u| u.id.clone()).collect();
        let keys: BTreeSet<_> = draft.parts.iter().map(|p| p.key.clone()).collect();
        for g in &mut b.batches {
            g.ids.retain(|id| ids.contains(id))
        }
        b.batches.retain(|g| !g.ids.is_empty());
        for s in &mut b.steps {
            s.parts.retain(|k| keys.contains(k))
        }
        if let Some(groups) = &mut b.filename_groups {
            let previous = &b.revisions.last().ok_or(Error::Interrupted)?.plan;
            groups.exceptions.retain(|key, _| {
                previous
                    .parts
                    .iter()
                    .find(|p| &p.key == key)
                    .is_some_and(|old| {
                        draft.parts.iter().any(|new| {
                            new.key == old.key
                                && new.hash == old.hash
                                && new.path == old.path
                                && new.source == old.source
                        })
                    })
            });
        }
        b.production.retire(&diff.plates, seed, &ids);
        b.pieces = diff.units;
        b.apply_layout_hint(&draft, seed)?;
        b.revisions.push(Revision {
            id: seed.to_owned(),
            at,
            plan: draft,
            ids: b.pieces.iter().map(|u| u.id.clone()).collect(),
        });
        Ok(())
    }
}

impl State {
    pub fn save_preset(
        &mut self,
        id: &str,
        build: &str,
        name: &str,
        includes: &Includes,
    ) -> Result<()> {
        key(id)?;
        text(name, 96, "a preset name")?;
        ensure(
            !self
                .presets
                .iter()
                .any(|(k, p)| k != id && clean(&p.name) == clean(name)),
            "Choose another preset name.",
        )?;
        let b = self.build(build)?;
        let p = if includes.accepted {
            b.accepted()?
        } else {
            b.working()?
        };
        let mut plan = Plan {
            kit: p.kit.clone(),
            ..Plan::default()
        };
        if includes.layers || includes.choices {
            plan.layers = p.layers.clone()
        }
        if includes.size {
            plan.size = p.size.clone()
        }
        if includes.variant {
            plan.variant = p.variant.clone()
        }
        if includes.options {
            plan.options = p.options.clone()
        }
        if includes.hardware || includes.expected {
            plan.hardware = p
                .hardware
                .iter()
                .map(|(k, r)| {
                    (
                        k.clone(),
                        Requirement {
                            required: if includes.hardware { r.required } else { 0 },
                            expected: if includes.expected { r.expected } else { 0 },
                        },
                    )
                })
                .collect()
        }
        if includes.choices
            || includes.quantities
            || includes.colors
            || includes.materials
            || includes.batches
            || includes.steps
            || !includes.roles.is_empty()
        {
            for part in &p.parts {
                let mut row = Part {
                    key: part.key.clone(),
                    slot: part.slot.clone(),
                    role: part.role.clone(),
                    ..Part::default()
                };
                if includes.choices {
                    row.name = part.name.clone();
                    row.path = part.path.clone();
                    row.hash = part.hash.clone();
                    row.source = part.source.clone();
                    row.role = part.role.clone();
                    row.orientation = part.orientation;
                }
                if includes.quantities {
                    row.quantity = part.quantity
                }
                if includes.colors || includes.roles.contains_key(&part.role) {
                    row.color = part.color.clone()
                }
                if includes.materials || includes.roles.contains_key(&part.role) {
                    row.material = part.material.clone()
                }
                plan.parts.push(row)
            }
        }
        let steps = if includes.steps {
            b.steps.clone()
        } else {
            vec![]
        };
        let mut layout = LayoutHint {
            steps,
            ..LayoutHint::default()
        };
        if includes.batches {
            let parts: Map<_> = b
                .pieces
                .iter()
                .map(|u| (u.id.clone(), u.part.clone()))
                .collect();
            for batch in &b.batches {
                layout.batches.push((
                    batch.name.clone(),
                    batch.ids.iter().map(|i| parts[i].clone()).collect(),
                ))
            }
        }
        let mut preset = Preset {
            name: name.trim().into(),
            plan,
            includes: includes.clone(),
            layout,
        };
        if !includes.roles.is_empty() {
            preset.style(&includes.roles)?;
        }
        self.presets.insert(id.into(), preset);
        Ok(())
    }

    pub fn use_preset(&self, preset: &str, mut dest: Plan) -> Result<Plan> {
        let saved = self
            .presets
            .get(preset)
            .ok_or_else(|| Error::Missing("Choose a saved preset.".into()))?;
        let (src, inc) = (&saved.plan, &saved.includes);
        dest.kit = src.kit.clone();
        if inc.size {
            dest.size = src.size.clone()
        }
        if inc.variant {
            dest.variant = src.variant.clone()
        }
        if inc.hardware || inc.expected {
            for (k, r) in &src.hardware {
                let target = dest.hardware.entry(k.clone()).or_default();
                if inc.hardware {
                    target.required = r.required
                }
                if inc.expected {
                    target.expected = r.expected
                }
            }
        }
        if inc.options {
            dest.options = src.options.clone()
        }
        if inc.layers || inc.choices {
            for l in &src.layers {
                if !dest.layers.iter().any(|d| d.source == l.source) {
                    let mut l = l.clone();
                    if l.role == "base" && dest.layers.iter().any(|d| d.role == "base") {
                        l.role = "layer".into()
                    }
                    dest.layers.push(l)
                }
            }
        }
        for saved in &src.parts {
            let matching = dest
                .parts
                .iter()
                .position(|p| p.key == saved.key && clean(&p.slot) == clean(&saved.slot))
                .or_else(|| {
                    dest.parts
                        .iter()
                        .position(|p| clean(&p.slot) == clean(&saved.slot))
                });
            let original = matching.map(|i| dest.parts[i].clone());
            if original.is_none() && !inc.choices {
                continue;
            }
            let mut p = original.unwrap_or_else(|| Part {
                key: saved.key.clone(),
                slot: saved.slot.clone(),
                quantity: 1,
                color: "#596ad6".into(),
                ..Part::default()
            });
            if inc.choices {
                p.source = saved.source.clone();
                p.path = saved.path.clone();
                p.name = saved.name.clone();
                p.hash = saved.hash.clone();
                p.role = saved.role.clone();
                p.orientation = saved.orientation;
            }
            if inc.quantities {
                p.quantity = saved.quantity
            }
            if inc.colors && !saved.color.is_empty() && p.color != saved.color {
                p.color = saved.color.clone()
            }
            if inc.materials && !saved.material.is_empty() && p.material != saved.material {
                p.material = saved.material.clone()
            }
            if let Some(i) = matching {
                dest.parts[i] = p
            } else {
                dest.parts.push(p)
            }
        }
        self.validate_plan(&dest)?;
        Ok(dest)
    }
}

impl Preset {
    pub fn style(&mut self, roles: &Map<RoleStyle>) -> Result<()> {
        require(
            roles
                .keys()
                .all(|role| self.plan.parts.iter().any(|p| &p.role == role)),
            "Choose roles that occur in this kit.",
        )?;
        for p in &mut self.plan.parts {
            if let Some(style) = roles.get(&p.role) {
                p.color = match &style.color {
                    Some(c) if c.is_empty() => p.color.clone(),
                    Some(c) => {
                        require(color(c), "Choose a six-digit role color.")?;
                        c.clone()
                    }
                    None => String::new(),
                };
                p.material = match &style.material {
                    Some(m) if m.is_empty() => p.material.clone(),
                    Some(m) => {
                        text(m, 96, "a filament material")?;
                        m.clone()
                    }
                    None => String::new(),
                };
            }
        }
        self.includes.roles = roles.clone();
        self.includes.colors = self.plan.parts.iter().any(|p| !p.color.is_empty());
        self.includes.materials = self.plan.parts.iter().any(|p| !p.material.is_empty());
        Ok(())
    }
    pub fn layout_for(&self, plan: &Plan) -> LayoutHint {
        let mut hint = self.layout.clone();
        let map: Map<_> = self
            .plan
            .parts
            .iter()
            .filter_map(|p| {
                plan.parts
                    .iter()
                    .find(|q| clean(&p.slot) == clean(&q.slot))
                    .map(|q| (p.key.clone(), q.key.clone()))
            })
            .collect();
        for k in hint
            .steps
            .iter_mut()
            .flat_map(|step| &mut step.parts)
            .chain(hint.batches.iter_mut().flat_map(|(_, ids)| ids))
        {
            if let Some(id) = map.get(k) {
                *k = id.clone()
            } else {
                k.clear()
            }
        }
        hint
    }
}

pub fn set_steps(build: &mut Build, steps: &[Step]) -> Result<()> {
    let accepted = build.accepted()?;
    let mut keys = BTreeSet::new();
    let mut assigned = BTreeSet::new();
    for s in steps {
        text(&s.name, 160, "a step name")?;
        key(&s.id)?;
        require(
            s.section.len() <= 1024
                && s.after.iter().all(|k| keys.contains(k))
                && keys.insert(s.id.clone()),
            "Each step needs a unique ID and earlier prerequisites.",
        )?;
        for part in &s.parts {
            require(
                accepted.parts.iter().any(|p| &p.key == part) && assigned.insert(part),
                "Assign each known part to one step only.",
            )?;
        }
    }
    build.steps = steps.to_vec();
    Ok(())
}
impl Build {
    fn apply_layout_hint(&mut self, plan: &Plan, seed: &str) -> Result<()> {
        let Some(hint) = self.suggested.take() else {
            return Ok(());
        };
        self.layout_notes.clear();
        if self.steps.is_empty() {
            let keys: BTreeSet<_> = plan.parts.iter().map(|p| &p.key).collect();
            for mut step in hint.steps {
                let before = step.parts.len();
                step.parts.retain(|k| keys.contains(k));
                if before != step.parts.len() {
                    self.layout_notes
                        .push(format!("{} has omitted parts. Review Assembly.", step.name))
                }
                self.steps.push(step)
            }
        } else if !hint.steps.is_empty() {
            self.layout_notes
                .push("Kept this build's existing assembly sequence.".into())
        }
        if !hint.batches.is_empty() {
            if !self.batches.is_empty() {
                self.layout_notes.push(
                    "Kept this build's existing batches. Review unassigned quantities.".into(),
                );
                return Ok(());
            }
            let mut eligible = Map::<Vec<_>>::new();
            for u in self.pieces.iter().rev().filter(|u| !u.mark.verified()) {
                eligible.entry(u.part.clone()).or_default().push(&u.id)
            }
            for (n, (name, parts)) in hint.batches.into_iter().enumerate() {
                let ids: Vec<_> = parts
                    .iter()
                    .filter_map(|k| eligible.get_mut(k)?.pop().cloned())
                    .collect();
                if ids.len() < parts.len() {
                    self.layout_notes.push(format!(
                        "{name} has {} unavailable copies. Review Batches.",
                        parts.len() - ids.len()
                    ))
                }
                if !ids.is_empty() {
                    self.batches.push(Batch {
                        id: format!("{seed}.b{}", n + 1),
                        name,
                        ids,
                    })
                }
            }
        }
        Ok(())
    }
}
