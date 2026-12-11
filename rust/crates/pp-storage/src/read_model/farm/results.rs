//! The facts a Checkoff result holds outside `printer.checkoff_links`
//! (GRE-2225): the send's grams from `print_link_grams` and the filament its
//! units' Parts name. Each is read in the farm read's own transaction and is
//! `null` when nothing is recorded; nothing here guesses.

use super::{CheckoffResult, Farm, GramsBasis};
use crate::read_model::views::{js_trim, part_catalog_color};
use anyhow::Result;
use rusqlite::{OptionalExtension, Transaction, params};

impl Farm {
    pub(super) fn add_recorded_facts(&mut self, tx: &Transaction<'_>, tenant: &str) -> Result<()> {
        if self.results.is_empty() {
            return Ok(());
        }
        let has_grams = tx
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type='table' AND name='print_link_grams'",
                [],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        let mut grams = has_grams
            .then(|| {
                tx.prepare(
                    "SELECT grams, basis FROM print_link_grams WHERE tenant_id=?1 AND link_id=?2",
                )
            })
            .transpose()?;
        let mut part = tx.prepare(
            "SELECT filament_color_id, filament_custom_hex FROM parts WHERE tenant_id=?1 AND id=?2",
        )?;
        for result in &mut self.results {
            if let Some(query) = grams.as_mut()
                && let Some((amount, basis)) = query
                    .query_row(params![tenant, result.id], |row| {
                        Ok((row.get::<_, f64>(0)?, row.get::<_, String>(1)?))
                    })
                    .optional()?
            {
                result.grams = Some((amount.max(0.0) + 0.5).floor() as u64);
                result.grams_basis = match basis.as_str() {
                    "estimated" => Some(GramsBasis::Estimated),
                    "measured" => Some(GramsBasis::Measured),
                    _ => None,
                };
            }
            let mut filaments = Vec::new();
            for unit in &result.units {
                let row = part
                    .query_row(params![tenant, unit.part_id], |row| {
                        Ok((
                            row.get::<_, Option<String>>(0)?,
                            row.get::<_, Option<String>>(1)?,
                        ))
                    })
                    .optional()?;
                filaments.push(row);
            }
            set_filament(result, &filaments);
        }
        Ok(())
    }
}

/// Fills the result's filament when every unit's Part exists and names the
/// same trimmed filament ID. A catalog colour gives the label and hex; any
/// other filament keeps the Parts' shared custom hex, if one.
fn set_filament(result: &mut CheckoffResult, parts: &[Option<(Option<String>, Option<String>)>]) {
    let Some(Some((Some(first), hex))) = parts.first() else {
        return;
    };
    let id = js_trim(first);
    let same = |row: &Option<(Option<String>, Option<String>)>| {
        row.as_ref()
            .and_then(|(color, _)| color.as_deref())
            .is_some_and(|color| js_trim(color) == id)
    };
    if id.is_empty() || !parts.iter().all(same) {
        return;
    }
    result.filament_color_id = Some(id.to_owned());
    if let Some(color) = part_catalog_color(Some(id)) {
        result.filament_label = Some(color.label());
        result.color_hex = Some(color.hex.clone());
        return;
    }
    let custom = hex.as_deref().map(js_trim).filter(|hex| !hex.is_empty());
    let shared = parts.iter().all(|row| {
        row.as_ref()
            .and_then(|(_, hex)| hex.as_deref())
            .map(js_trim)
            .filter(|hex| !hex.is_empty())
            == custom
    });
    result.color_hex = custom.filter(|_| shared).map(str::to_owned);
}
