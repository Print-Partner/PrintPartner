use super::*;
use crate::production::{Bed, Placement, Plate};
use rusqlite::{Connection, OptionalExtension, params};
pub(super) fn layouts(
    db: &Connection,
    pid: i64,
    state: &State,
    plans: &[Revision],
) -> Result<Vec<Prior>> {
    let mut records = Vec::new();
    if !super::read::exists(db, "accepted_plate_heads")? {
        return Ok(records);
    }
    let head = db
        .query_row(
            "SELECT current_revision_id FROM accepted_plate_heads WHERE profile_id=?",
            [pid],
            |r| r.get::<_, i64>(0),
        )
        .optional()?;
    let mut revisions=db.prepare("SELECT id,plan_revision_id,expected_plate_count,expected_unit_count FROM accepted_plate_revisions WHERE profile_id=?1 ORDER BY id=?2,revision_number")?;
    let mut list = revisions.query(params![pid, head])?;
    let mut trays=db.prepare("SELECT plate_id,printer_name,printer_model,bed_width_um,bed_depth_um,margin_um,ordinal,printer_id FROM accepted_plates WHERE revision_id=? ORDER BY ordinal")?;
    let mut positions=db.prepare("SELECT required_unit_token,x_um,y_um,pinned,placement,width_um,depth_um FROM accepted_plate_units WHERE revision_id=? AND plate_id=? ORDER BY required_unit_token")?;
    while let Some(r) = list.next()? {
        let layout = r.get::<_, i64>(0)?;
        let plan = r.get::<_, i64>(1)?.to_string();
        let revision = plans
            .iter()
            .find(|p| p.id == plan)
            .ok_or_else(|| Error::Invalid("A layout refers to a missing plan.".into()))?;
        let mut sizes = Map::new();
        let mut tokens = revision.ids.iter();
        for part in &revision.plan.parts {
            let dimensions = state
                .asset(&revision.plan, part)?
                .dimensions
                .ok_or(Error::Interrupted)?;
            for _ in 0..part.quantity {
                sizes.insert(tokens.next().ok_or(Error::Interrupted)?.clone(), dimensions);
            }
        }
        let mut plates = vec![];
        let mut rows = trays.query([layout])?;
        let mut seen = BTreeSet::new();
        while let Some(item) = rows.next()? {
            let plate = item.get::<_, String>(0)?;
            let key = super::read::printer_id(&item.get::<_, String>(7)?);
            let bed = Bed {
                name: item.get(1)?,
                model: item.get(2)?,
                width: item.get::<_, f64>(3)? / 1000.,
                depth: item.get::<_, f64>(4)? / 1000.,
                margin: item.get::<_, f64>(5)? / 1000.,
                printer: state.farm.printers.contains_key(&key).then_some(key),
            };
            let mut units = positions.query(params![layout, plate])?;
            let mut items = vec![];
            while let Some(p) = units.next()? {
                let unit = p.get::<_, String>(0)?;
                ensure(seen.insert(unit.clone()), "Repeated plate assignment.")?;
                let [w, d, _] = *sizes.get(&unit).ok_or_else(|| {
                    Error::Invalid("A plate lists a copy outside its plan.".into())
                })?;
                match p.get::<_, String>(4)?.as_str() {
                    "unplaced" => continue,
                    "manual" | "auto" => {}
                    _ => return Err(Error::Invalid("Unknown placement type.".into())),
                }
                let fits = |x: f64, y: f64| (x - w).abs() < 0.0011 && (y - d).abs() < 0.0011;
                let width = p.get::<_, f64>(5)? / 1000.;
                let depth = p.get::<_, f64>(6)? / 1000.;
                let angle = if fits(width, depth) {
                    0
                } else if fits(depth, width) {
                    90
                } else {
                    return Err(Error::Invalid(format!(
                        "Layout {layout} has an unmatched footprint. Check the previous plan and model."
                    )));
                };
                items.push(Placement {
                    unit,
                    x: p.get::<_, f64>(1)? / 1000.,
                    y: p.get::<_, f64>(2)? / 1000.,
                    angle,
                    pinned: p.get(3)?,
                });
            }
            plates.push(Plate {
                id: plate,
                name: format!("Plate {}", item.get::<_, u32>(6)?),
                bed,
                items,
            });
        }
        let actual = db.query_row(
            "SELECT count(*) FROM accepted_plate_units WHERE revision_id=?",
            [layout],
            |r| r.get::<_, u32>(0),
        )?;
        require(
            plates.len() == r.get::<_, u32>(2)? as usize
                && seen.len() == r.get::<_, u32>(3)? as usize
                && seen.len() == actual as usize,
            "Plate or copy totals differ from the saved layout.",
        )?;
        records.push(Prior {
            id: format!("layout-{layout}"),
            plan,
            plates,
        });
    }
    ensure(
        head.map(|v| format!("layout-{v}")).as_ref() == records.last().map(|r| &r.id),
        "Missing plate revision.",
    )?;
    Ok(records)
}
