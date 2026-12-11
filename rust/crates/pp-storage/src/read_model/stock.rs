//! Spoolman shortfalls for accepted Build work.
//!
//! Grams needed come from past sends: each Printer Checkoff link's grams
//! (`print_link_grams`, see [`crate::print_grams`]) divided by the units that
//! send prints, averaged over the most recent [`MEASURED_JOBS`] sends with a
//! unit checked off for the Part, and multiplied by the Part's remaining
//! units. Measured grams win: a Part with any measured send uses only those,
//! and its estimated sends count only when none is measured. A Part with no
//! checked-off unit under a send with grams has unknown need. Grams available
//! come from Spoolman, which alone owns stock counts. Unreadable inventory is
//! unknown, never zero, and an unknown on either side never yields a shortfall.
//!
//! Everything here reads. Nothing reserves or deducts stock.

use super::{AcceptedRead, Snapshot};
use crate::features::modules::{self, Module, ModuleOffReason, ModuleStatus};
pub use crate::print_grams::Basis;
use anyhow::Result;
use rusqlite::Connection;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Sends averaged per Part, most recent first.
pub const MEASURED_JOBS: usize = 5;
/// Node's `PUT /integrations` setting key: a JSON array of integrations.
const INTEGRATIONS_KEY: &str = "integrations";

/// A configured Spoolman integration. `Debug` hides the API key.
#[derive(Clone, PartialEq, Eq)]
pub struct SpoolmanIntegration {
    pub id: String,
    pub base_url: String,
    pub api_key: Option<String>,
    /// `false` only when the stored config says `enabled: false`, as Node's
    /// Spoolman readers check it. A disabled integration is never contacted.
    pub enabled: bool,
}

impl std::fmt::Debug for SpoolmanIntegration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpoolmanIntegration")
            .field("id", &self.id)
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "****"))
            .field("enabled", &self.enabled)
            .finish()
    }
}

/// Recorded grams for one projection Part.
#[derive(Clone, Debug, PartialEq)]
pub struct PartGrams {
    pub grams_per_unit: f64,
    /// `Measured` when every averaged send was measured, else `Estimated`.
    pub basis: Basis,
    /// An averaged estimated send has a printer-measured length that its
    /// file gave no grams per millimetre to convert.
    pub unconverted: bool,
    /// The averaged sends' Checkoff link IDs, most recent first.
    pub link_ids: Vec<String>,
}

/// Stock inputs read in the same transaction as the accepted snapshot.
#[derive(Clone, Debug, PartialEq)]
pub enum StockInputs {
    Off(ModuleOffReason),
    On {
        integrations: Vec<SpoolmanIntegration>,
        /// Keyed by projection Part ID.
        grams: HashMap<i64, PartGrams>,
    },
}

/// One Spoolman inventory, as read through a checked connection.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Inventory {
    pub filaments: HashMap<i64, InventoryFilament>,
    /// Unarchived spools only.
    pub spools: Vec<InventorySpool>,
}

/// One Spoolman filament. `None` is a value Spoolman did not report.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct InventoryFilament {
    /// Vendor, material and name as one display label.
    pub label: String,
    /// `#rrggbb` (or Spoolman's short or alpha form), lower case: the
    /// filament's `color_hex`.
    pub hex: Option<String>,
    /// Spoolman's `material` (`PLA`, `PETG`), or `None` when it names none.
    /// `label` folds it into display text; this keeps it apart.
    pub material: Option<String>,
    /// Spoolman's own `name`, without vendor or material.
    pub name: Option<String>,
    /// The vendor's name.
    pub vendor: Option<String>,
}

/// One unarchived Spoolman spool. `None` is a value Spoolman did not report.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct InventorySpool {
    pub id: i64,
    pub filament_id: i64,
    /// `None` when Spoolman reports no remaining weight.
    pub remaining_g: Option<f64>,
    /// The spool's starting net weight (`initial_weight`), grams.
    pub initial_g: Option<f64>,
    pub location: Option<String>,
    pub lot_nr: Option<String>,
    pub comment: Option<String>,
    /// When Spoolman last recorded use, as Spoolman wrote it.
    pub last_used: Option<String>,
}

/// `GET /plans/{id}/filament-shortfalls`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FilamentShortfalls {
    /// The Spoolman Module is off; nothing was read from Spoolman.
    ModuleOff {
        module: Module,
        reason: ModuleOffReason,
    },
    /// The Build has no accepted Plan yet.
    NoAcceptedPlan { profile_id: i64 },
    Ready {
        profile_id: i64,
        revision_id: i64,
        plan_version: i64,
        /// One row per filament with remaining units, sorted by filament ID.
        filaments: Vec<FilamentNeed>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct FilamentNeed {
    /// The Parts' trimmed filament ID, exactly as accepted; empty when none.
    pub filament_color_id: String,
    /// Spoolman's label, else the catalog label, else empty.
    pub label: String,
    /// Spoolman's material, kept apart from `label`; omitted for a catalog
    /// colour (the catalog names no material) or an unread inventory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub material: Option<String>,
    /// `#rrggbb` from Spoolman, else from the catalog; omitted when neither
    /// names one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color_hex: Option<String>,
    pub grams_needed: GramsNeeded,
    pub grams_available: GramsAvailable,
    pub status: Sufficiency,
    /// Sorted by Part ID.
    pub parts: Vec<PartNeed>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct PartNeed {
    /// Projection Part ID.
    pub part_id: i64,
    pub filename: String,
    pub remaining_units: u64,
    pub grams_needed: GramsNeeded,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GramsNeeded {
    /// From the grams printers measured, rounded up. `job_count` is the
    /// distinct sends used.
    Measured { grams: u64, job_count: u64 },
    /// From slicer estimates recorded at send, rounded up; a finished print
    /// replaces its estimate with the measured value. A filament is
    /// `estimated` when any of its Parts is.
    Estimated {
        grams: u64,
        job_count: u64,
        /// Why a printer's measurement did not replace the estimate; `null`
        /// when no measurement was kept back.
        #[cfg_attr(
            feature = "codegen",
            schemars(with = "pp_contracts::RequiredNullable<EstimateKept>")
        )]
        reason: Option<EstimateKept>,
    },
    /// At least one Part has no checked-off unit under a send with grams.
    Unknown { reason: NeedUnknown },
}

impl GramsNeeded {
    fn known(&self) -> Option<u64> {
        match *self {
            Self::Measured { grams, .. } | Self::Estimated { grams, .. } => Some(grams),
            Self::Unknown { .. } => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum EstimateKept {
    /// The printer measured the filament length at finish, but the sent file
    /// stated no length, so there was no grams per millimetre to convert it.
    MeasuredLengthNotConvertible,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum NeedUnknown {
    /// No checked-off unit of this Build belongs to a send with grams.
    GramsNotRecorded,
    /// Other Parts of this Build have sends with grams; this Part has none.
    PartNotPrinted,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GramsAvailable {
    /// Spoolman's remaining weight over the filament's unarchived spools,
    /// rounded down. No spools reads as zero grams.
    Spoolman {
        grams: u64,
        spool_ids: Vec<i64>,
    },
    Unknown {
        reason: InventoryUnknown,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum InventoryUnknown {
    /// A catalog or custom colour, or no filament: Spoolman does not track it.
    NotSpoolman,
    /// No configured Spoolman integration has the ID the filament names.
    IntegrationMissing,
    /// The integration is turned off (`enabled: false`); it is not contacted.
    IntegrationDisabled,
    /// The Spoolman read failed.
    Unreachable,
    /// Spoolman has no filament with this ID.
    FilamentMissing,
    /// A spool of this filament reports no remaining weight.
    SpoolWeightMissing,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Sufficiency {
    Sufficient,
    Short {
        short_grams: u64,
    },
    /// Need or stock is unknown, so no shortfall is claimed.
    Unknown,
}

/// Spoolman's state for the Build (the user's choice under its Plan
/// override, as Checkoff's deduction reads it), configured integrations and
/// recorded grams for `profile_id`, read on the accepted-read transaction.
pub(super) fn read_inputs_with_secrets(
    connection: &Connection,
    secret_store: &crate::secret_store::SecretStore,
    tenant: &str,
    profile_id: i64,
) -> Result<StockInputs> {
    if let ModuleStatus::Off { reason, .. } =
        modules::plan_status_in(connection, tenant, Module::Spoolman, profile_id)?
    {
        return Ok(StockInputs::Off(reason));
    }
    let integrations = match crate::snapshot(connection, tenant, INTEGRATIONS_KEY)? {
        crate::SettingSnapshot::Stored { value } => {
            parse_integrations(&value, secret_store, tenant)?
        }
        crate::SettingSnapshot::Missing => Vec::new(),
    };
    Ok(StockInputs::On {
        integrations,
        grams: read_grams(connection, tenant, profile_id)?,
    })
}

#[cfg(test)]
pub(super) fn read_inputs(
    connection: &Connection,
    tenant: &str,
    profile_id: i64,
) -> Result<StockInputs> {
    let dir = pp_testkit::private_temp_dir(None)?;
    let store = crate::secret_store::SecretStore::open(dir.path());
    read_inputs_with_secrets(connection, &store, tenant, profile_id)
}

/// The stored Spoolman integration `id`, if the integrations document names it.
/// A document that is not a list reads as no integration. `Err` is a storage
/// failure, not a missing integration.
pub(crate) fn spoolman_integration(
    connection: &Connection,
    secret_store: &crate::secret_store::SecretStore,
    tenant: &str,
    id: &str,
) -> Result<Option<SpoolmanIntegration>> {
    match crate::snapshot(connection, tenant, INTEGRATIONS_KEY)? {
        crate::SettingSnapshot::Stored { value } => {
            Ok(parse_integrations(&value, secret_store, tenant)?
                .into_iter()
                .find(|r| r.id == id))
        }
        crate::SettingSnapshot::Missing => Ok(None),
    }
}

/// Spoolman entries of Node's integration list. Corrupt entries are skipped,
/// as Node's `loadRaw` skips them.
pub(super) fn parse_integrations(
    value: &str,
    secret_store: &crate::secret_store::SecretStore,
    tenant: &str,
) -> Result<Vec<SpoolmanIntegration>> {
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(value) else {
        return Ok(Vec::new());
    };
    let text = |config: &Value, keys: [&str; 2]| {
        keys.iter()
            .find_map(|key| config.get(*key)?.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let mut parsed = Vec::new();
    for item in items {
        let (Some("spoolman"), Some(config), Some(id)) = (
            item.get("type").and_then(Value::as_str),
            item.get("config"),
            item.get("id").and_then(Value::as_str),
        ) else {
            continue;
        };
        let Some(base_url) = text(config, ["base_url", "baseUrl"]) else {
            continue;
        };
        let api_key = secret_store
            .read_integration_secret(tenant, id, "api_key")?
            .and_then(|s| (!s.trim().is_empty()).then(|| s.trim().to_owned()))
            .or_else(|| text(config, ["api_key", "apiKey"]));
        parsed.push(SpoolmanIntegration {
            id: id.to_owned(),
            base_url,
            api_key,
            enabled: config.get("enabled") != Some(&Value::Bool(false)),
        });
    }
    Ok(parsed)
}

fn read_grams(
    connection: &Connection,
    tenant: &str,
    profile_id: i64,
) -> Result<HashMap<i64, PartGrams>> {
    let mut statement = connection.prepare(
        "SELECT part_id, link_id, grams, units, basis, unconverted FROM (
           SELECT p.part_id, g.link_id, g.grams, g.units, g.basis,
                  g.measured_mm IS NOT NULL AND g.basis='estimated' AS unconverted,
                  ROW_NUMBER() OVER (PARTITION BY p.part_id, g.basis
                    ORDER BY max(p.at) DESC, g.link_id DESC) AS recency
             FROM print_job_parts p
             JOIN print_link_grams g ON g.tenant_id=p.tenant_id AND g.link_id=p.link_id
            WHERE p.tenant_id=?1 AND p.profile_id=?2
            GROUP BY p.part_id, g.link_id)
          WHERE recency<=?3
          ORDER BY part_id, basis DESC, recency",
    )?;
    let mut rows = statement.query(rusqlite::params![tenant, profile_id, MEASURED_JOBS as i64])?;
    let mut sends = BTreeMap::<i64, (Basis, bool, Vec<(String, f64)>)>::new();
    while let Some(row) = rows.next()? {
        let (part, link, grams, units, basis): (i64, String, f64, i64, String) = (
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
            row.get(4)?,
        );
        let unconverted: bool = row.get(5)?;
        let basis = match basis.as_str() {
            "measured" => Basis::Measured,
            _ => Basis::Estimated,
        };
        let (kept, any_unconverted, links) =
            sends.entry(part).or_insert((basis, false, Vec::new()));
        if *kept == basis {
            *any_unconverted |= unconverted;
            links.push((link, grams / units as f64));
        }
    }
    Ok(sends
        .into_iter()
        .map(|(part, (basis, unconverted, links))| {
            let grams_per_unit = links.iter().map(|(_, g)| g).sum::<f64>() / links.len() as f64;
            let link_ids = links.into_iter().map(|(link, _)| link).collect();
            (
                part,
                PartGrams {
                    grams_per_unit,
                    basis,
                    unconverted,
                    link_ids,
                },
            )
        })
        .collect())
}

/// `(integration ID, filament ID)` when `id` names a Spoolman filament.
pub fn spoolman_filament(id: &str) -> Option<(&str, i64)> {
    spoolman_ref(id, ":filament:")
}

/// `(integration ID, n)` when `id` is `spoolman:{integration}{kind}{n}`, with
/// one non-empty integration segment and a positive `n`.
pub(crate) fn spoolman_ref<'a>(id: &'a str, kind: &str) -> Option<(&'a str, i64)> {
    let rest = id.strip_prefix("spoolman:")?;
    let (integration, number) = rest.split_once(kind)?;
    let number = number.parse::<i64>().ok().filter(|n| *n > 0)?;
    (!integration.is_empty() && !integration.contains(':')).then_some((integration, number))
}

/// Included Parts with remaining units, grouped by trimmed filament ID.
fn remaining_work(snapshot: &Snapshot) -> BTreeMap<String, Vec<(&super::Part, u64)>> {
    let mut groups = BTreeMap::<String, Vec<_>>::new();
    for part in snapshot.parts.iter().filter(|part| part.included) {
        let remaining = part.units.iter().filter(|unit| !unit.completed).count() as u64;
        if remaining == 0 {
            continue;
        }
        let id = super::views::js_trim(part.filament_color_id.as_deref().unwrap_or(""));
        groups
            .entry(id.to_owned())
            .or_default()
            .push((part, remaining));
    }
    groups
}

/// The configured integrations the remaining work names, in ID order. Only
/// these are read from Spoolman.
pub fn integrations_to_read(snapshot: &Snapshot, inputs: &StockInputs) -> Vec<SpoolmanIntegration> {
    let StockInputs::On { integrations, .. } = inputs else {
        return Vec::new();
    };
    let work = remaining_work(snapshot);
    let named: BTreeSet<&str> = work
        .keys()
        .filter_map(|id| spoolman_filament(id).map(|(integration, _)| integration))
        .collect();
    named
        .into_iter()
        .filter_map(|id| integrations.iter().find(|known| known.id == id))
        .filter(|integration| integration.enabled)
        .cloned()
        .collect()
}

/// Shortfalls for an accepted read. `inventories` maps an integration ID to
/// its inventory, or `None` when the read failed. Returns `None` for reads
/// that have no Build to answer for (missing, unavailable, corrupt).
pub fn shortfalls(
    profile_id: i64,
    accepted: &AcceptedRead,
    inputs: &StockInputs,
    inventories: &HashMap<String, Option<Inventory>>,
) -> Option<FilamentShortfalls> {
    let snapshot = match accepted {
        AcceptedRead::Ready { snapshot } => snapshot,
        AcceptedRead::Empty { .. } => {
            return Some(match inputs {
                StockInputs::Off(reason) => module_off(*reason),
                StockInputs::On { .. } => FilamentShortfalls::NoAcceptedPlan { profile_id },
            });
        }
        _ => return None,
    };
    let (integrations, recorded) = match inputs {
        StockInputs::Off(reason) => return Some(module_off(*reason)),
        StockInputs::On {
            integrations,
            grams,
        } => (integrations, grams),
    };
    let missing = GramsNeeded::Unknown {
        reason: match recorded.is_empty() {
            true => NeedUnknown::GramsNotRecorded,
            false => NeedUnknown::PartNotPrinted,
        },
    };
    let filaments = remaining_work(snapshot)
        .into_iter()
        .map(|(id, parts)| {
            let parts: Vec<(PartNeed, Vec<&str>)> = parts
                .into_iter()
                .map(|(part, remaining)| {
                    let recorded = recorded.get(&part.projection_part_id);
                    let need = PartNeed {
                        part_id: part.projection_part_id,
                        filename: part.filename.clone(),
                        remaining_units: remaining,
                        grams_needed: recorded.map_or(missing.clone(), |r| {
                            let grams = (r.grams_per_unit * remaining as f64).ceil() as u64;
                            let job_count = r.link_ids.len() as u64;
                            match r.basis {
                                Basis::Measured => GramsNeeded::Measured { grams, job_count },
                                Basis::Estimated => GramsNeeded::Estimated {
                                    grams,
                                    job_count,
                                    reason: r
                                        .unconverted
                                        .then_some(EstimateKept::MeasuredLengthNotConvertible),
                                },
                            }
                        }),
                    };
                    let links = recorded
                        .map_or(vec![], |r| r.link_ids.iter().map(String::as_str).collect());
                    (need, links)
                })
                .collect();
            let needed = group_need(&parts);
            let (shown, available) = available(&id, integrations, inventories);
            let status = match (needed.known(), &available) {
                (Some(need), GramsAvailable::Spoolman { grams: have, .. }) if need > *have => {
                    Sufficiency::Short {
                        short_grams: need - have,
                    }
                }
                (Some(_), GramsAvailable::Spoolman { .. }) => Sufficiency::Sufficient,
                _ => Sufficiency::Unknown,
            };
            let mut parts: Vec<PartNeed> = parts.into_iter().map(|(need, _)| need).collect();
            parts.sort_by_key(|part| part.part_id);
            FilamentNeed {
                filament_color_id: id,
                label: shown.label,
                material: shown.material,
                color_hex: shown.color_hex,
                grams_needed: needed,
                grams_available: available,
                status,
                parts,
            }
        })
        .collect();
    Some(FilamentShortfalls::Ready {
        profile_id,
        revision_id: snapshot.revision_id,
        plan_version: snapshot.plan_version,
        filaments,
    })
}

/// Collapses Spoolman shortfalls into the shared workflow projection's
/// [`super::workflow::Stock`]. Never claims zero shortfalls while any filament
/// is unknown or when no filaments remain.
pub fn workflow_stock(shortfalls: &FilamentShortfalls) -> super::workflow::Stock {
    use super::workflow::Stock;
    match shortfalls {
        FilamentShortfalls::ModuleOff { .. } | FilamentShortfalls::NoAcceptedPlan { .. } => {
            Stock::NotReady
        }
        FilamentShortfalls::Ready { filaments, .. } => {
            let short = filaments
                .iter()
                .filter(|f| matches!(f.status, Sufficiency::Short { .. }))
                .count() as u64;
            let any_unknown = filaments
                .iter()
                .any(|f| matches!(f.status, Sufficiency::Unknown));
            if short > 0 {
                Stock::Ready { shortfalls: short }
            } else if !filaments.is_empty() && !any_unknown {
                Stock::Ready { shortfalls: 0 }
            } else {
                Stock::NotReady
            }
        }
    }
}

fn module_off(reason: ModuleOffReason) -> FilamentShortfalls {
    FilamentShortfalls::ModuleOff {
        module: Module::Spoolman,
        reason,
    }
}

fn group_need(parts: &[(PartNeed, Vec<&str>)]) -> GramsNeeded {
    let mut grams = 0u64;
    let mut jobs = BTreeSet::new();
    let mut estimated = false;
    let mut kept = None;
    for (part, part_jobs) in parts {
        let Some(g) = part.grams_needed.known() else {
            return part.grams_needed.clone();
        };
        if let GramsNeeded::Estimated { reason, .. } = part.grams_needed {
            estimated = true;
            kept = kept.or(reason);
        }
        grams = grams.saturating_add(g);
        jobs.extend(part_jobs.iter().copied());
    }
    let job_count = jobs.len() as u64;
    match estimated {
        true => GramsNeeded::Estimated {
            grams,
            job_count,
            reason: kept,
        },
        false => GramsNeeded::Measured { grams, job_count },
    }
}

/// How a filament reads: the label plus the structured facts it folds in.
#[derive(Default)]
struct Shown {
    label: String,
    material: Option<String>,
    color_hex: Option<String>,
}

fn available(
    id: &str,
    integrations: &[SpoolmanIntegration],
    inventories: &HashMap<String, Option<Inventory>>,
) -> (Shown, GramsAvailable) {
    let catalog = || {
        super::views::part_catalog_color(Some(id))
            .map(|color| Shown {
                label: color.display_name.clone(),
                material: None,
                color_hex: Some(color.hex.clone()),
            })
            .unwrap_or_default()
    };
    let unknown = |reason| GramsAvailable::Unknown { reason };
    let Some((integration, filament_id)) = spoolman_filament(id) else {
        return (catalog(), unknown(InventoryUnknown::NotSpoolman));
    };
    match integrations.iter().find(|known| known.id == integration) {
        None => {
            return (
                Shown::default(),
                unknown(InventoryUnknown::IntegrationMissing),
            );
        }
        Some(known) if !known.enabled => {
            return (
                Shown::default(),
                unknown(InventoryUnknown::IntegrationDisabled),
            );
        }
        Some(_) => {}
    }
    let Some(Some(inventory)) = inventories.get(integration) else {
        return (Shown::default(), unknown(InventoryUnknown::Unreachable));
    };
    let Some(filament) = inventory.filaments.get(&filament_id) else {
        return (Shown::default(), unknown(InventoryUnknown::FilamentMissing));
    };
    let shown = Shown {
        label: filament.label.clone(),
        material: filament.material.clone(),
        color_hex: filament.hex.clone(),
    };
    let spools: Vec<&InventorySpool> = inventory
        .spools
        .iter()
        .filter(|spool| spool.filament_id == filament_id)
        .collect();
    let mut total = 0.0;
    for spool in &spools {
        match spool.remaining_g {
            Some(grams) if grams.is_finite() => total += grams.max(0.0),
            _ => return (shown, unknown(InventoryUnknown::SpoolWeightMissing)),
        }
    }
    (
        shown,
        GramsAvailable::Spoolman {
            grams: total.floor() as u64,
            spool_ids: spools.iter().map(|spool| spool.id).collect(),
        },
    )
}

#[cfg(test)]
mod tests;
