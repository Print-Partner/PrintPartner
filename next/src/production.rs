use crate::{domain::*, error::*};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Placement {
    pub unit: Id,
    pub x: f64,
    pub y: f64,
    pub angle: u16,
    pub pinned: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Bed {
    pub name: String,
    pub width: f64,
    pub depth: f64,
    pub margin: f64,
    #[serde(default)]
    pub printer: Option<Id>,
    #[serde(default)]
    pub model: String,
}
impl Bed {
    fn validate(&self) -> Result<()> {
        text(&self.name, 96, "a printer or bed name")?;
        if let Some(k) = &self.printer {
            key(k)?
        }
        require(
            [self.width, self.depth]
                .iter()
                .all(|x| (10.0..=5000.0).contains(x))
                && self.margin >= 0.0
                && self.margin * 2.0 < self.width.min(self.depth)
                && self.model.len() <= 128,
            "Enter a valid bed size and edge margin in millimetres.",
        )
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Plate {
    pub id: Id,
    pub name: String,
    pub bed: Bed,
    pub items: Vec<Placement>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Prior {
    pub id: Id,
    pub plan: Id,
    pub plates: Vec<Plate>,
}
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Production {
    pub revision: Id,
    pub plan: Id,
    pub plates: Vec<Plate>,
    pub saved: Vec<Prior>,
    pub assigned: Map<Bed>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Layout {
    Clear {
        include_pinned: bool,
    },
    Assign {
        units: Vec<Id>,
        bed: Bed,
    },
    Arrange {
        bed: Bed,
        #[serde(default)]
        units: Vec<Id>,
        #[serde(default)]
        separate: bool,
    },
    Empty {
        bed: Bed,
        name: String,
    },
    Position {
        plate: Id,
        item: Placement,
    },
    Unplace {
        unit: Id,
    },
    Restore {
        revision: Id,
    },
}
impl Production {
    pub fn affected(&self, kept: &BTreeSet<&Id>, changed: &[Id], b: &Build) -> Vec<Id> {
        let by_id: Map<_> = b.pieces.iter().map(|u| (u.id.clone(), &u.part)).collect();
        self.plates
            .iter()
            .filter(|p| {
                p.items.iter().any(|u| {
                    !kept.contains(&u.unit)
                        || by_id.get(&u.unit).is_some_and(|k| changed.contains(k))
                })
            })
            .map(|p| p.id.clone())
            .collect()
    }
    fn publish(&mut self, next: Vec<Plate>, revision: &str, plan: &str) {
        if !self.revision.is_empty() {
            self.saved.push(Prior {
                id: self.revision.clone(),
                plan: self.plan.clone(),
                plates: std::mem::take(&mut self.plates),
            });
        }
        self.plan = plan.into();
        self.revision = revision.into();
        self.plates = next
    }
    pub fn retire(&mut self, plates: &[Id], seed: &str, ids: &BTreeSet<Id>) {
        self.assigned.retain(|k, _| ids.contains(k));
        if !self.plates.is_empty() {
            let visible = self
                .plates
                .iter()
                .filter(|p| !plates.contains(&p.id))
                .cloned()
                .collect();
            self.publish(visible, seed, seed)
        }
    }
}
#[derive(Clone, Copy)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    d: f64,
}
impl Rect {
    fn inside(&self, b: &Bed) -> bool {
        self.x >= b.margin
            && self.y >= b.margin
            && self.x + self.w <= b.width - b.margin + 1e-6
            && self.y + self.d <= b.depth - b.margin + 1e-6
    }
    fn overlaps(&self, other: &Self, gap: f64) -> bool {
        self.x < other.x + other.w + gap - 1e-6
            && other.x < self.x + self.w + gap - 1e-6
            && self.y < other.y + other.d + gap - 1e-6
            && other.y < self.y + self.d + gap - 1e-6
    }
}
struct Shape {
    w: f64,
    d: f64,
    angle: u16,
    group: String,
    done: bool,
}
impl Shape {
    fn at(&self, item: &Placement) -> Rect {
        let (w, d) = if item.angle == 90 || item.angle == 270 {
            (self.d, self.w)
        } else {
            (self.w, self.d)
        };
        Rect {
            x: item.x,
            y: item.y,
            w,
            d,
        }
    }
}
fn validate(plates: &[Plate], shapes: &Map<Shape>, gap: f64) -> Result<()> {
    require(
        plates.len() <= 5000,
        "Split this job into fewer than 5,001 plates.",
    )?;
    let mut used = BTreeSet::new();
    let mut keys = BTreeSet::new();
    for p in plates {
        p.bed.validate()?;
        key(&p.id)?;
        require(
            keys.insert(&p.id) && p.items.len() <= 2048,
            "Choose unique plates with up to 2,048 pieces each.",
        )?;
        let mut rects = vec![];
        for item in &p.items {
            require(
                used.insert(&item.unit) && matches!(item.angle, 0 | 90 | 180 | 270),
                "Use each copy once at 0, 90, 180 or 270 degrees.",
            )?;
            let shape = shapes
                .get(&item.unit)
                .ok_or_else(|| Error::Conflict("A copy is no longer on this plan.".into()))?;
            let area = shape.at(item);
            require(
                area.inside(&p.bed) && !rects.iter().any(|r| area.overlaps(r, gap)),
                if gap > 0. {
                    "Check the bed margin and leave 2 mm between pieces."
                } else {
                    "Pieces overlap or extend beyond the bed margin."
                },
            )?;
            rects.push(area)
        }
    }
    Ok(())
}
struct Shelf {
    plate: usize,
    x: f64,
    y: f64,
    row: f64,
    blocked: Vec<Rect>,
}
impl Shelf {
    fn find(&mut self, bed: &Bed, size: Rect) -> Option<(f64, f64)> {
        loop {
            if self.x + size.w > bed.width - bed.margin + 1e-6 {
                if self.row == 0.0 {
                    return None;
                }
                self.y += self.row + 2.;
                self.x = bed.margin;
                self.row = 0.;
            }
            let r = Rect {
                x: self.x,
                y: self.y,
                ..size
            };
            if !r.inside(bed) {
                return None;
            }
            if let Some(block) = self.blocked.iter().find(|other| r.overlaps(other, 2.)) {
                self.x = block.x + block.w + 2.;
                self.row = self.row.max(block.d + block.y - self.y);
                continue;
            }
            self.row = self.row.max(size.d);
            self.x += size.w + 2.;
            return Some((r.x, r.y));
        }
    }
}
impl State {
    pub(crate) fn validate_saved_layout(&self, r: &Revision, plates: &[Plate]) -> Result<()> {
        let mut shapes = Map::new();
        let mut ids = r.ids.iter();
        for p in &r.plan.parts {
            let [w, d, _] = self
                .asset(&r.plan, p)?
                .dimensions
                .ok_or(Error::Interrupted)?;
            for _ in 0..p.quantity {
                shapes.insert(
                    ids.next().ok_or(Error::Interrupted)?.clone(),
                    Shape {
                        w: w.max(0.01),
                        d: d.max(0.01),
                        angle: p.orientation as u16,
                        group: crate::stock::material(p),
                        done: false,
                    },
                );
            }
        }
        validate(plates, &shapes, 0.)
    }
    pub fn layout(&mut self, k: &str, change: &Layout, seed: &str) -> Result<String> {
        let b = self.build(k)?;
        let plan = b.accepted()?;
        let revision = b.revisions.last().ok_or(Error::Interrupted)?.id.clone();
        let data = &b.production;
        let mut shapes = Map::new();
        let mut parts = Map::new();
        for p in &plan.parts {
            let [w, d, _] = self.asset(plan, p)?.dimensions.ok_or(Error::Interrupted)?;
            parts.insert(p.key.clone(), (p, w.max(0.01), d.max(0.01)));
        }
        for u in &b.pieces {
            let (p, w, d) = parts[&u.part];
            shapes.insert(
                u.id.clone(),
                Shape {
                    w,
                    d,
                    angle: p.orientation as u16,
                    group: crate::stock::material(p),
                    done: u.mark.verified(),
                },
            );
        }
        let mut next = data.plates.clone();
        match change {
            Layout::Clear { include_pinned } => {
                for p in &mut next {
                    p.items
                        .retain(|i| shapes[&i.unit].done || (i.pinned && !include_pinned))
                }
                next.retain(|p| !p.items.is_empty());
            }
            Layout::Assign { bed, units } => {
                bed.validate()?;
                require(
                    !units.is_empty()
                        && distinct(units)
                        && units.iter().all(|k| shapes.get(k).is_some_and(|s| !s.done)),
                    "Choose unverified copies to assign.",
                )?;
                let prod = &mut self.active(k)?.production;
                for unit in units {
                    prod.assigned.insert(unit.clone(), bed.clone());
                }
                return Ok(format!(
                    "Assigned {} copies to {} for the next arrangement",
                    units.len(),
                    bed.name
                ));
            }
            Layout::Empty { bed, name } => {
                text(name, 80, "a plate name")?;
                next.push(Plate {
                    id: format!("{seed}.plate"),
                    name: name.clone(),
                    bed: bed.clone(),
                    items: vec![],
                })
            }
            Layout::Restore { revision: wanted } => {
                let saved = data
                    .saved
                    .iter()
                    .find(|r| r.id == *wanted)
                    .ok_or_else(|| Error::Missing("Unknown layout.".into()))?;
                ensure(
                    saved.plan == revision,
                    "Restore a layout from this accepted plan.",
                )?;
                next = saved.plates.clone()
            }
            Layout::Position { plate, item } => {
                ensure(
                    shapes.get(&item.unit).is_some_and(|s| !s.done),
                    "Choose an outstanding copy.",
                )?;
                for p in &mut next {
                    p.items.retain(|u| u.unit != item.unit)
                }
                next.iter_mut()
                    .find(|p| p.id == *plate)
                    .ok_or_else(|| Error::Missing("Unknown target plate.".into()))?
                    .items
                    .push(item.clone())
            }
            Layout::Unplace { unit } => {
                ensure(
                    shapes.get(unit).is_some_and(|s| !s.done),
                    "Choose an outstanding copy.",
                )?;
                for p in &mut next {
                    p.items.retain(|u| u.unit != *unit)
                }
            }
            Layout::Arrange {
                bed,
                units,
                separate,
            } => {
                bed.validate()?;
                require(
                    distinct(units) && units.iter().all(|k| shapes.contains_key(k)),
                    "Choose each required copy once.",
                )?;
                let chosen: BTreeSet<_> = units.iter().collect();
                let mut fixed = BTreeSet::new();
                let mut shelves = Map::<Shelf>::new();
                for p in &mut next {
                    p.items.retain(|u| {
                        let keep = u.pinned
                            || shapes[&u.unit].done
                            || (!chosen.is_empty() && !chosen.contains(&u.unit));
                        if keep {
                            fixed.insert(u.unit.clone());
                        }
                        keep
                    })
                }
                next.retain(|p| !p.items.is_empty());
                let mut serial = 0;
                for u in &b.pieces {
                    let shape = &shapes[&u.id];
                    if shape.done
                        || fixed.contains(&u.id)
                        || (!chosen.is_empty() && !chosen.contains(&u.id))
                    {
                        continue;
                    }
                    let dest = data.assigned.get(&u.id).unwrap_or(bed);
                    let tag = serde_json::to_string(&(
                        dest,
                        if *separate { shape.group.as_str() } else { "" },
                    ))?;
                    let mut item = Placement {
                        unit: u.id.clone(),
                        x: dest.margin,
                        y: dest.margin,
                        angle: shape.angle,
                        pinned: false,
                    };
                    let area = shape.at(&item);
                    require(
                        area.inside(dest),
                        format!(
                            "Copy {} will not fit on {}. Check its orientation and bed size.",
                            u.number, dest.name
                        ),
                    )?;
                    if !shelves.contains_key(&tag)
                        && let Some((i, p)) = next.iter().enumerate().find(|(i, p)| {
                            p.bed == *dest
                                && p.items.iter().all(|a| {
                                    a.pinned
                                        && !shapes[&a.unit].done
                                        && (!*separate || shapes[&a.unit].group == shape.group)
                                })
                                && !shelves.values().any(|s| s.plate == *i)
                        })
                    {
                        shelves.insert(
                            tag.clone(),
                            Shelf {
                                plate: i,
                                x: dest.margin,
                                y: dest.margin,
                                row: 0.,
                                blocked: p.items.iter().map(|i| shapes[&i.unit].at(i)).collect(),
                            },
                        );
                    }
                    let position = shelves.get_mut(&tag).and_then(|s| {
                        (next[s.plate].items.len() < 2048)
                            .then(|| s.find(dest, area))
                            .flatten()
                            .map(|xy| (s.plate, xy))
                    });
                    let (index, (x, y)) = if let Some(place) = position {
                        place
                    } else {
                        let index = next.len();
                        serial += 1;
                        require(index < 5000, "Choose a larger bed or a smaller batch.")?;
                        next.push(Plate {
                            id: format!("{seed}.p{serial}"),
                            name: format!("Plate {}", index + 1),
                            bed: dest.clone(),
                            items: vec![],
                        });
                        shelves.insert(
                            tag,
                            Shelf {
                                plate: index,
                                x: dest.margin + area.w + 2.,
                                y: dest.margin,
                                row: area.d,
                                blocked: vec![],
                            },
                        );
                        (index, (dest.margin, dest.margin))
                    };
                    item.x = x;
                    item.y = y;
                    next[index].items.push(item);
                }
            }
        }
        validate(
            &next,
            &shapes,
            if matches!(change, Layout::Position { .. }) {
                2.
            } else {
                0.
            },
        )?;
        ensure(next != data.plates, "No layout changes.")?;
        let message = format!("Published {} plates", next.len());
        self.active(k)?.production.publish(next, seed, &revision);
        Ok(message)
    }
}
