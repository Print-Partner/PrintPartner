use crate::{domain::*, error::*};
use serde::{Deserialize, Serialize};

#[derive(schemars::JsonSchema, Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    pub name: String,
    pub specification: String,
    pub unit: String,
    pub on_hand: u32,
}
#[derive(schemars::JsonSchema, Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spool {
    pub label: String,
    pub material: String,
    pub color: String,
    pub grams: Option<f64>,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub remote: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Stock {
    pub items: Map<Item>,
    pub spools: Map<Spool>,
    pub deductions: Map<(Id, f64)>,
}
#[derive(schemars::JsonSchema, Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Adjustment {
    Receive,
    Count,
    Kit,
    Order,
    ReceiveOrder,
    Reserve,
    Release,
    UseShared,
    UseKit,
    Install,
    Uninstall,
    CorrectKit,
    CancelOrder,
    ReturnKit,
    ReturnShared,
}
#[derive(schemars::JsonSchema, Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    Hardware {
        item: Item,
    },
    Adjust {
        item: Id,
        build: Option<Id>,
        mode: Adjustment,
        amount: u32,
    },
    Spool {
        spool: Spool,
        id: Option<Id>,
    },
    Consume {
        spool: Id,
        grams: f64,
        receipt: Id,
    },
    Return {
        receipt: Id,
    },
}
#[derive(Clone, Debug, Serialize, Default)]
pub struct Need {
    pub grams: f64,
    pub unknown: u32,
    pub pieces: u32,
    pub stock: Option<f64>,
    pub total: Option<f64>,
    pub short: Option<f64>,
    pub ids: Vec<Id>,
}
#[derive(Clone, Debug, Serialize, Default)]
pub struct Estimate {
    pub materials: Map<Need>,
    pub pinned: Map<Need>,
    pub minutes: u64,
    pub grams: f64,
    pub unknown_times: u32,
    pub unknown_weights: u32,
    pub quote: Option<f64>,
}
impl Need {
    fn add(&mut self, part: &Part, n: u32) {
        if let Some(g) = part.grams {
            self.grams += g * f64::from(n)
        } else {
            self.unknown += n
        }
        self.pieces += n;
        self.ids.push(part.key.clone());
    }
    fn finish(&mut self, stock: Option<f64>, total: Option<f64>) {
        self.stock = stock;
        self.total = total;
        self.short = stock
            .filter(|_| self.unknown == 0)
            .map(|s| (self.grams - s).max(0.0))
    }
}

fn increase(value: &mut u32, n: u32) -> Result<()> {
    *value = value
        .checked_add(n)
        .filter(|v| *v <= 100_000_000)
        .ok_or_else(|| Error::Invalid("Quantity exceeds the item limit.".into()))?;
    Ok(())
}
fn decrease(value: &mut u32, n: u32) -> Result<()> {
    *value = value
        .checked_sub(n)
        .ok_or_else(|| Error::Conflict("The selected supply has too few items.".into()))?;
    Ok(())
}
pub fn material(p: &Part) -> String {
    format!("{} · {}", p.color.to_ascii_uppercase(), clean(&p.material))
}
impl State {
    pub fn reserved(&self, item: &str) -> u64 {
        self.builds
            .values()
            .filter_map(|b| b.supply.get(item))
            .map(|s| u64::from(s.reserved))
            .sum()
    }
    pub fn estimate(&self, plan: &Plan, units: &[Piece]) -> Estimate {
        let mut out = Estimate::default();
        let mut left = Map::<u32>::new();
        for u in units.iter().filter(|u| !u.mark.verified()) {
            *left.entry(u.part.clone()).or_default() += 1
        }
        for part in &plan.parts {
            let Some(&n) = left.get(&part.key) else {
                continue;
            };
            let mat = material(part);
            out.materials.entry(mat).or_default().add(part, n);
            if let Some(spool) = &part.spool {
                out.pinned.entry(spool.clone()).or_default().add(part, n)
            }
            if let Some(g) = part.grams {
                out.grams += g * f64::from(n)
            } else {
                out.unknown_weights += n
            }
            if let Some(m) = part.minutes {
                out.minutes += u64::from(m) * u64::from(n)
            } else {
                out.unknown_times += n
            }
        }
        for (mat, need) in &mut out.materials {
            let matched: Vec<_> = self
                .stock
                .spools
                .values()
                .filter(|s| {
                    format!("{} · {}", s.color.to_ascii_uppercase(), clean(&s.material)) == *mat
                })
                .collect();
            let total = if matched.is_empty() {
                None
            } else {
                matched.iter().map(|s| s.grams).sum::<Option<f64>>()
            };
            need.finish(total, total)
        }
        for (id, need) in &mut out.pinned {
            let stock = self.stock.spools.get(id).and_then(|s| s.grams);
            let total = plan
                .parts
                .iter()
                .find(|p| p.spool.as_ref() == Some(id))
                .and_then(|p| out.materials.get(&material(p)))
                .and_then(|m| m.total);
            need.finish(stock, total)
        }
        if out.unknown_times == 0 && out.unknown_weights == 0 {
            out.quote = Some(
                out.grams * self.settings.kg_cost / 1000.0
                    + out.minutes as f64 * self.settings.machine_hour / 60.0,
            )
        }
        out
    }
    pub fn record_stock(&mut self, change: &Change, id: &str) -> Result<String> {
        match change {
            Change::Hardware { item } => {
                text(&item.name, 120, "an item name")?;
                text(&item.unit, 24, "a unit")?;
                require(
                    item.specification.len() <= 200 && item.on_hand <= 100_000_000,
                    "Check the item specification or quantity.",
                )?;
                ensure(
                    !self.stock.items.values().any(|v| {
                        clean(&v.name) == clean(&item.name)
                            && clean(&v.unit) == clean(&item.unit)
                            && clean(&v.specification) == clean(&item.specification)
                    }),
                    "That item already exists. Record a receipt instead.",
                )?;
                self.stock.items.insert(id.to_owned(), item.clone());
                Ok(format!("Added {}", item.name))
            }
            Change::Adjust {
                item,
                build,
                mode,
                amount,
            } => {
                use Adjustment::*;
                let reserved = self.reserved(item);
                let thing = self
                    .stock
                    .items
                    .get_mut(item)
                    .ok_or_else(|| Error::Missing("Choose existing hardware.".into()))?;
                let n = *amount;
                require(
                    n <= 1_000_000 && (n > 0 || matches!(mode, Count)),
                    "Enter a valid quantity.",
                )?;
                match mode {
                    Receive => increase(&mut thing.on_hand, n)?,
                    Count => thing.on_hand = n,
                    _ => {
                        let b = build
                            .as_ref()
                            .and_then(|b| self.builds.get_mut(b))
                            .map(std::sync::Arc::make_mut)
                            .ok_or_else(|| Error::Missing("Choose a build.".into()))?;
                        ensure(
                            !b.archived || matches!(mode, Release),
                            "Reopen this build to record stock.",
                        )?;
                        ensure(
                            b.accepted()?.hardware.contains_key(item) || matches!(mode, Release),
                            "Add the hardware requirement to the accepted plan first.",
                        )?;
                        let s = b.supply.entry(item.clone()).or_default();
                        match mode {
                            Kit => increase(&mut s.received, n)?,
                            Order => increase(&mut s.ordered, n)?,
                            ReceiveOrder => {
                                decrease(&mut s.ordered, n)?;
                                increase(&mut s.received, n)?
                            }
                            Reserve => {
                                let free = u64::from(thing.on_hand).saturating_sub(reserved);
                                ensure(
                                    free >= u64::from(n),
                                    format!("Only {free} available. Choose a smaller reservation."),
                                )?;
                                increase(&mut s.reserved, n)?
                            }
                            Release => decrease(&mut s.reserved, n)?,
                            UseShared => {
                                decrease(&mut s.reserved, n)?;
                                decrease(&mut thing.on_hand, n)?;
                                increase(&mut s.used_shared, n)?
                            }
                            UseKit => {
                                decrease(&mut s.received, n)?;
                                increase(&mut s.used_kit, n)?
                            }
                            CorrectKit => decrease(&mut s.received, n)?,
                            CancelOrder => decrease(&mut s.ordered, n)?,
                            Uninstall => decrease(&mut s.installed, n)?,
                            ReturnKit | ReturnShared => {
                                ensure(
                                    s.installed + n <= s.used_kit + s.used_shared,
                                    "Remove installed hardware before returning it.",
                                )?;
                                if matches!(mode, ReturnKit) {
                                    decrease(&mut s.used_kit, n)?;
                                    increase(&mut s.received, n)?
                                } else {
                                    decrease(&mut s.used_shared, n)?;
                                    increase(&mut thing.on_hand, n)?;
                                    increase(&mut s.reserved, n)?
                                }
                            }
                            Install => {
                                ensure(
                                    s.installed + n <= s.used_kit + s.used_shared,
                                    "Record the supply used first.",
                                )?;
                                increase(&mut s.installed, n)?
                            }
                            Receive | Count => unreachable!(),
                        }
                    }
                }
                Ok(format!("{} · {mode:?} · {n} {}", thing.name, thing.unit))
            }
            Change::Spool { spool, id: prior } => {
                let spool_id = prior.as_deref().unwrap_or(id);
                text(&spool.label, 128, "a spool name")?;
                text(&spool.material, 96, "a material")?;
                require(
                    color(&spool.color)
                        && spool.grams.is_none_or(|g| (0.0..=1000000.).contains(&g)),
                    "Check filament color and remaining grams.",
                )?;
                if prior.is_some() {
                    let old = self
                        .stock
                        .spools
                        .get(spool_id)
                        .ok_or_else(|| Error::Missing("Unknown spool.".into()))?;
                    ensure(
                        old.provider == spool.provider
                            && old.remote == spool.remote
                            && clean(&old.material) == clean(&spool.material)
                            && old.color.eq_ignore_ascii_case(&spool.color),
                        "Keep this spool's original identity, material and color.",
                    )?
                }
                if !spool.provider.is_empty() || !spool.remote.is_empty() {
                    key(&spool.provider)?;
                    key(&spool.remote)?;
                    ensure(
                        !self.stock.spools.iter().any(|(k, s)| {
                            k != spool_id
                                && s.provider == spool.provider
                                && s.remote == spool.remote
                        }),
                        "This provider spool already exists.",
                    )?
                }
                self.stock.spools.insert(spool_id.into(), spool.clone());
                Ok(format!("Saved spool {}", spool.label))
            }
            Change::Consume {
                spool,
                grams,
                receipt,
            } => {
                key(receipt)?;
                ensure(
                    !self.stock.deductions.contains_key(receipt),
                    "This consumption is already recorded.",
                )?;
                let s = self
                    .stock
                    .spools
                    .get_mut(spool)
                    .ok_or_else(|| Error::Missing("Unknown spool.".into()))?;
                let available = s
                    .grams
                    .ok_or_else(|| Error::Conflict("Record remaining grams first.".into()))?;
                require(
                    *grams > 0. && *grams <= available,
                    "Enter a positive weight within the available amount.",
                )?;
                s.grams = Some(available - grams);
                self.stock
                    .deductions
                    .insert(receipt.clone(), (spool.clone(), *grams));
                Ok(format!("{} · {grams} g used", s.label))
            }
            Change::Return { receipt } => {
                let (spool, grams) = self
                    .stock
                    .deductions
                    .get_mut(receipt)
                    .ok_or_else(|| Error::Missing("Unknown deduction.".into()))?;
                ensure(*grams > 0., "This deduction was already reversed.")?;
                let s = self.stock.spools.get_mut(spool).ok_or(Error::Interrupted)?;
                let available = s
                    .grams
                    .ok_or_else(|| Error::Conflict("Record remaining grams first.".into()))?;
                s.grams = Some(available + *grams);
                *grams = 0.;
                Ok(format!("{} · consumption reversed", s.label))
            }
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BomLine {
    pub name: String,
    pub specification: String,
    pub unit: String,
    pub count: u32,
}
impl BomLine {
    fn matches(&self, a: &Item) -> bool {
        clean(&self.name) == clean(&a.name)
            && clean(&self.unit) == clean(&a.unit)
            && clean(&self.specification) == clean(&a.specification)
    }
}
pub fn read_bom(raw: &[u8]) -> Result<Vec<BomLine>> {
    require(
        !raw.is_empty() && raw.len() <= 2 * 1024 * 1024,
        "Choose a CSV or tab-separated BOM up to 2 MiB.",
    )?;
    let invalid = || {
        Error::Invalid("Use a Configurator BOM with Item and Quantity columns. Check each quantity and specification.".into())
    };
    let s = std::str::from_utf8(raw)
        .map_err(|_| invalid())?
        .trim_start_matches('\u{feff}');
    let header = s.lines().next().ok_or_else(invalid)?;
    let sep = if header.contains('\t') {
        b'\t'
    } else if header.contains(';') {
        b';'
    } else {
        b','
    };
    let mut csv = csv::ReaderBuilder::new()
        .delimiter(sep)
        .trim(csv::Trim::All)
        .from_reader(s.as_bytes());
    let headers = csv.headers().map_err(|_| invalid())?;
    let column = |names: &[&str]| {
        names
            .iter()
            .find_map(|n| headers.iter().position(|v| clean(v) == *n))
    };
    let name = column(&[
        "item",
        "part",
        "part name",
        "name",
        "component",
        "description",
        "product",
    ])
    .ok_or_else(invalid)?;
    let spec =
        column(&["specification", "size", "spec", "variant", "description"]).filter(|n| *n != name);
    let unit = column(&["unit", "units"]);
    let qty =
        column(&["quantity", "qty", "count", "required", "amount", "qnty"]).ok_or_else(invalid)?;
    let mut lines = vec![];
    for row in csv.records() {
        let r = row.map_err(|_| invalid())?;
        if r.iter().all(str::is_empty) {
            continue;
        }
        let count = r[qty].parse().map_err(|_| invalid())?;
        let line = BomLine {
            name: r[name].into(),
            specification: spec.map(|i| r[i].to_owned()).unwrap_or_default(),
            unit: unit.map_or("pcs", |i| &r[i]).into(),
            count,
        };
        require(
            lines.len() < 2000 && count > 0 && count <= 1_000_000,
            "Use up to 2,000 rows with positive quantities.",
        )?;
        lines.push(line)
    }
    require(!lines.is_empty(), "No requirements found.")?;
    Ok(lines)
}
impl State {
    pub fn match_bom(&self, line: &BomLine) -> Option<Id> {
        self.stock
            .items
            .iter()
            .find_map(|(id, a)| line.matches(a).then(|| id.clone()))
    }
    pub fn import_bom(&mut self, k: &str, lines: &[BomLine], id: &str) -> Result<String> {
        require(
            !lines.is_empty() && lines.len() <= 2000,
            "Choose up to 2,000 BOM rows.",
        )?;
        let mut p = self.build(k)?.working()?.clone();
        let mut seen = std::collections::BTreeSet::new();
        for (i, l) in lines.iter().enumerate() {
            let item = if let Some(found) = self.match_bom(l) {
                found
            } else {
                let key = format!("{id}.i{}", i + 1);
                ensure(
                    !self.stock.items.contains_key(&key),
                    "Choose a different receipt.",
                )?;
                self.record_stock(
                    &Change::Hardware {
                        item: Item {
                            name: l.name.clone(),
                            specification: l.specification.clone(),
                            unit: l.unit.clone(),
                            on_hand: 0,
                        },
                    },
                    &key,
                )?;
                key
            };
            require(
                l.count > 0 && seen.insert(item.clone()),
                "Use one positive count per compatible item. Combine duplicate lines in the BOM.",
            )?;
            p.hardware.entry(item).or_default().required = l.count
        }
        self.draft(k, p)?;
        Ok(format!("Reviewed {} hardware requirements", lines.len()))
    }
}
