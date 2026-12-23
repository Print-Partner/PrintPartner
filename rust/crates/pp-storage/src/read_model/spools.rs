//! Fleet Spools (GRE-2226): every unarchived spool of each enabled Spoolman
//! integration, with the printer slots that hold it.
//!
//! Storage reads the Spoolman Module state, the Spoolman integrations and the
//! stored printers' slots in one transaction ([`read_inputs`]). The route
//! then reads each enabled integration's inventory once and joins them here
//! ([`fleet_spools`]). Nothing here guesses: a value Spoolman did not report
//! is `null`, and an integration whose read failed lists no spools.
//! `GET /api/v2/printers` never comes here and never contacts Spoolman.

use super::stock::{Inventory, SpoolmanIntegration};
use crate::features::modules::{self, Module, ModuleOffReason, ModuleStatus};
use anyhow::Result;
use rusqlite::Transaction;
use serde::Serialize;
use std::collections::HashMap;

/// What [`read_inputs`] found.
#[derive(Clone, Debug, PartialEq)]
pub enum SpoolInputs {
    Off(ModuleOffReason),
    On {
        /// In stored order, enabled or not.
        integrations: Vec<SpoolmanIntegration>,
        /// Each stored slot that names a spool.
        slots: Vec<LoadedSlot>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct LoadedSlot {
    pub printer_id: String,
    pub printer_name: String,
    pub slot: u8,
    /// `spoolman:{integration}:spool:{id}` as stored.
    pub spool_id: String,
}

/// `GET /api/v2/spools`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FleetSpoolList {
    /// The Spoolman Module is off; nothing was read from Spoolman.
    ModuleOff {
        module: Module,
        reason: ModuleOffReason,
    },
    Ready {
        /// Each configured Spoolman integration, in stored order.
        integrations: Vec<SpoolIntegration>,
        /// Sorted by integration, then Spoolman spool ID.
        spools: Vec<FleetSpool>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct SpoolIntegration {
    pub id: String,
    pub status: SpoolIntegrationStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SpoolIntegrationStatus {
    /// Its inventory was read; its spools are listed.
    Read,
    /// `enabled: false`; it was not contacted.
    Disabled,
    /// The read failed; none of its spools are listed.
    Unreachable,
}

/// One unarchived Spoolman spool. Weights are whole grams, rounded down.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct FleetSpool {
    /// `spoolman:{integration}:spool:{id}`: what a printer slot stores.
    pub spool_id: String,
    pub integration_id: String,
    /// `spoolman:{integration}:filament:{id}`: what a Part's filament names.
    pub filament_id: String,
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<String>")
    )]
    pub name: Option<String>,
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<String>")
    )]
    pub vendor: Option<String>,
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<String>")
    )]
    pub material: Option<String>,
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<String>")
    )]
    pub color_hex: Option<String>,
    /// `null` when Spoolman reports no remaining weight; never zero for that.
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<u64>")
    )]
    pub remaining_grams: Option<u64>,
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<u64>")
    )]
    pub initial_grams: Option<u64>,
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<String>")
    )]
    pub location: Option<String>,
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<String>")
    )]
    pub lot_nr: Option<String>,
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<String>")
    )]
    pub comment: Option<String>,
    /// As Spoolman wrote it.
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<String>")
    )]
    pub last_used: Option<String>,
    /// The stored printer slots that hold this spool, in printer order.
    pub loaded_on: Vec<SpoolSlot>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct SpoolSlot {
    pub printer_id: String,
    pub printer_name: String,
    pub slot: u8,
}

/// The tenant's Spoolman Module state, integrations and spool slots.
pub(super) fn read_inputs(
    tx: &Transaction<'_>,
    secret_store: &crate::secret_store::SecretStore,
    tenant: &str,
) -> Result<SpoolInputs> {
    let spoolman = modules::statuses_in(tx, tenant)?
        .into_iter()
        .find(|status| status.module() == Module::Spoolman);
    match spoolman {
        Some(ModuleStatus::On { .. }) => {}
        Some(ModuleStatus::Off { reason, .. }) => return Ok(SpoolInputs::Off(reason)),
        None => return Ok(SpoolInputs::Off(ModuleOffReason::SettingUnreadable)),
    }
    let integrations = match crate::snapshot(tx, tenant, "integrations")? {
        crate::SettingSnapshot::Stored { value } => {
            super::stock::parse_integrations(&value, secret_store, tenant)?
        }
        crate::SettingSnapshot::Missing => Vec::new(),
    };
    let fleet = super::farm::setting_list(tx, tenant, crate::FLEET_SETTING)?;
    let slots = super::farm::spool_slots(&fleet)
        .into_iter()
        .map(|(printer_id, printer_name, slot, spool_id)| LoadedSlot {
            printer_id,
            printer_name,
            slot,
            spool_id,
        })
        .collect();
    Ok(SpoolInputs::On {
        integrations,
        slots,
    })
}

/// The enabled integrations the route reads; none while the Module is off.
pub fn integrations_to_read(inputs: &SpoolInputs) -> Vec<SpoolmanIntegration> {
    match inputs {
        SpoolInputs::Off(_) => Vec::new(),
        SpoolInputs::On { integrations, .. } => integrations
            .iter()
            .filter(|integration| integration.enabled)
            .cloned()
            .collect(),
    }
}

/// Joins `inventories` (integration ID to inventory, `None` when its read
/// failed) with the stored slots.
pub fn fleet_spools(
    inputs: &SpoolInputs,
    inventories: &HashMap<String, Option<Inventory>>,
) -> FleetSpoolList {
    let (integrations, slots) = match inputs {
        SpoolInputs::Off(reason) => {
            return FleetSpoolList::ModuleOff {
                module: Module::Spoolman,
                reason: *reason,
            };
        }
        SpoolInputs::On {
            integrations,
            slots,
        } => (integrations, slots),
    };
    let mut listed = Vec::new();
    let mut spools = Vec::new();
    for integration in integrations {
        let inventory = inventories.get(&integration.id).and_then(Option::as_ref);
        let status = match (integration.enabled, inventory) {
            (false, _) => SpoolIntegrationStatus::Disabled,
            (true, None) => SpoolIntegrationStatus::Unreachable,
            (true, Some(_)) => SpoolIntegrationStatus::Read,
        };
        listed.push(SpoolIntegration {
            id: integration.id.clone(),
            status,
        });
        let Some(inventory) = inventory.filter(|_| integration.enabled) else {
            continue;
        };
        let mut owned: Vec<_> = inventory.spools.iter().collect();
        owned.sort_by_key(|spool| spool.id);
        for spool in owned {
            let spool_id = spool_ref(&integration.id, spool.id);
            let filament = inventory.filaments.get(&spool.filament_id);
            let text = |pick: fn(&super::stock::InventoryFilament) -> &Option<String>| {
                filament.and_then(|filament| pick(filament).clone())
            };
            spools.push(FleetSpool {
                filament_id: filament_ref(&integration.id, spool.filament_id),
                integration_id: integration.id.clone(),
                name: text(|filament| &filament.name),
                vendor: text(|filament| &filament.vendor),
                material: text(|filament| &filament.material),
                color_hex: text(|filament| &filament.hex),
                remaining_grams: grams(spool.remaining_g),
                initial_grams: grams(spool.initial_g),
                location: spool.location.clone(),
                lot_nr: spool.lot_nr.clone(),
                comment: spool.comment.clone(),
                last_used: spool.last_used.clone(),
                loaded_on: slots
                    .iter()
                    .filter(|slot| slot.spool_id == spool_id)
                    .map(|slot| SpoolSlot {
                        printer_id: slot.printer_id.clone(),
                        printer_name: slot.printer_name.clone(),
                        slot: slot.slot,
                    })
                    .collect(),
                spool_id,
            });
        }
    }
    FleetSpoolList::Ready {
        integrations: listed,
        spools,
    }
}

/// A spool as Spoolman reported it, for a check that must not round.
#[derive(Clone, Debug, PartialEq)]
pub struct LiveSpool {
    /// `spoolman:{integration}:filament:{id}`.
    pub filament_id: String,
    /// `None` when Spoolman reports no usable remaining weight.
    pub remaining_grams: Option<f64>,
}

/// Every spool in `inventories`, by the ID a printer slot stores.
pub fn live_spools(inventories: &HashMap<String, Option<Inventory>>) -> HashMap<String, LiveSpool> {
    let read = inventories
        .iter()
        .filter_map(|(id, inventory)| Some((id, inventory.as_ref()?)));
    read.flat_map(|(integration, inventory)| {
        inventory.spools.iter().map(move |spool| {
            let live = LiveSpool {
                filament_id: filament_ref(integration, spool.filament_id),
                remaining_grams: weight(spool.remaining_g),
            };
            (spool_ref(integration, spool.id), live)
        })
    })
    .collect()
}

pub(crate) fn spool_ref(integration: &str, id: i64) -> String {
    format!("spoolman:{integration}:spool:{id}")
}

fn filament_ref(integration: &str, id: i64) -> String {
    format!("spoolman:{integration}:filament:{id}")
}

/// The largest whole number a JSON reader holds exactly (`2^53 - 1`), the
/// generated client's bound on gram fields.
const MAX_SAFE_GRAMS: f64 = 9_007_199_254_740_991.0;

/// Grams, with a negative reading as zero. A value that is not finite or
/// exceeds [`MAX_SAFE_GRAMS`] is unknown, never a guess.
fn weight(value: Option<f64>) -> Option<f64> {
    value
        .filter(|grams| grams.is_finite() && *grams <= MAX_SAFE_GRAMS)
        .map(|grams| grams.max(0.0))
}

/// [`weight`] in whole grams, rounded down.
fn grams(value: Option<f64>) -> Option<u64> {
    weight(value).map(|grams| grams.floor() as u64)
}

#[cfg(test)]
mod tests;
