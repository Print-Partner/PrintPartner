//! Authenticated domain metrics read for `/metrics` (GRE-1395).
//!
//! One deferred read on the read seam proves the credential, checks the
//! tenant's `Module::Farm` setting before collecting domain data, and reads
//! `print_jobs` totals, active Accepted Plan progress states, and (when Farm is
//! enabled) the configured printers and integrations for live watcher counts.

use super::{AcceptedRead, Credential, ReadClient, accepted_read, farm, graph};
use crate::{
    WriterFailure,
    features::modules::{Module, ModuleOffReason, ModuleStatus, statuses_in},
    write::authorize,
};
use rusqlite::{Transaction, params};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

const MAX_ACTIVE_PLANS: usize = 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LabeledPlateCount {
    pub printer_id: String,
    pub material: String,
    pub count: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PrintJobMetrics {
    pub sent: Vec<LabeledPlateCount>,
    pub completed: Vec<LabeledPlateCount>,
    pub failed: Vec<LabeledPlateCount>,
    pub filament_consumed_g: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanMetricState {
    Ready { remaining_units: u64 },
    Empty,
    CompatibilityDirty,
    Uninitialized,
    Integrity,
}

impl PlanMetricState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ready { .. } => "ready",
            Self::Empty => "empty",
            Self::CompatibilityDirty => "compatibility_dirty",
            Self::Uninitialized => "uninitialized",
            Self::Integrity => "integrity",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivePlanMetric {
    pub id: i64,
    pub name: String,
    pub state: PlanMetricState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanProgressMetrics {
    Collected(Vec<ActivePlanMetric>),
    Unavailable,
}

pub enum FarmMetrics {
    Disabled,
    Enabled(Box<farm::Farm>),
    Unavailable,
}

pub struct DomainMetrics {
    pub print_jobs: PrintJobMetrics,
    pub plans: PlanProgressMetrics,
    pub farm: FarmMetrics,
}

#[derive(Debug, thiserror::Error)]
pub enum MetricsError {
    #[error("Stored feature toggles are invalid.")]
    InvalidFeatureToggles,
    #[error(transparent)]
    Reader(#[from] WriterFailure),
}

impl From<rusqlite::Error> for MetricsError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Reader(error.into())
    }
}

enum CollectPlansError {
    Cancelled,
    Failed,
}

impl ReadClient {
    /// Reads the caller tenant's print-job counters, active Accepted Plan
    /// progress states, and Farm configuration (when the user's Farm Module is
    /// enabled) inside one snapshot.
    pub fn read_metrics(
        &self,
        credential: Credential,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<DomainMetrics, MetricsError> {
        self.storage.read("metrics.read", cancelled, wait, |tx| {
            let installation = authorize(tx, &credential, self.policy)?;
            let tenant = installation.id();
            let statuses = statuses_in(tx, tenant).map_err(WriterFailure::from)?;
            let farm_enabled = match statuses
                .into_iter()
                .find(|status| status.module() == Module::Farm)
            {
                Some(ModuleStatus::On { .. }) => true,
                Some(ModuleStatus::Off {
                    reason: ModuleOffReason::SettingUnreadable,
                    ..
                })
                | None => return Err(MetricsError::InvalidFeatureToggles),
                Some(ModuleStatus::Off { .. }) => false,
            };
            let print_jobs = collect_print_jobs(tx, tenant)?;
            let plans = match collect_plans(tx, tenant, &self.repos, cancelled) {
                Ok(plans) => PlanProgressMetrics::Collected(plans),
                Err(CollectPlansError::Cancelled) => {
                    return Err(MetricsError::Reader(WriterFailure::Cancelled));
                }
                Err(CollectPlansError::Failed) => PlanProgressMetrics::Unavailable,
            };
            let farm = if farm_enabled {
                collect_farm(tx, tenant)
            } else {
                FarmMetrics::Disabled
            };
            Ok(DomainMetrics {
                print_jobs,
                plans,
                farm,
            })
        })?
    }
}

fn collect_print_jobs(tx: &Transaction<'_>, tenant: &str) -> Result<PrintJobMetrics, MetricsError> {
    let mut statement = tx.prepare(
        "SELECT COALESCE(printer_id, ''), COALESCE(material, ''), COALESCE(status, ''), \
                COUNT(*), TOTAL(filament_consumed_g) \
         FROM print_jobs \
         WHERE tenant_id = ?1 \
         GROUP BY COALESCE(printer_id, ''), COALESCE(material, ''), COALESCE(status, '') \
         ORDER BY 1, 2, 3",
    )?;
    let rows = statement.query_map(params![tenant], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, i64>(3)?,
            row.get::<_, f64>(4)?,
        ))
    })?;
    let mut metrics = PrintJobMetrics::default();
    for row in rows {
        let (printer_id, material, status, count, grams) = row?;
        if grams.is_finite() {
            metrics.filament_consumed_g += grams;
        }
        let count = u64::try_from(count).unwrap_or(0);
        let entry = LabeledPlateCount {
            printer_id,
            material,
            count,
        };
        match status.as_str() {
            "sent" => metrics.sent.push(entry),
            "completed" => metrics.completed.push(entry),
            "failed" => metrics.failed.push(entry),
            _ => {}
        }
    }
    if metrics.filament_consumed_g == 0.0 || !metrics.filament_consumed_g.is_finite() {
        metrics.filament_consumed_g = 0.0;
    }
    Ok(metrics)
}

fn collect_plans(
    tx: &Transaction<'_>,
    tenant: &str,
    repos: &std::path::Path,
    cancelled: &AtomicBool,
) -> Result<Vec<ActivePlanMetric>, CollectPlansError> {
    if cancelled.load(Ordering::Acquire) {
        return Err(CollectPlansError::Cancelled);
    }
    let mut statement = tx
        .prepare(
            "SELECT id, name FROM build_profiles \
             WHERE tenant_id = ?1 AND archived_at IS NULL \
             ORDER BY id LIMIT ?2",
        )
        .map_err(|_| CollectPlansError::Failed)?;
    let limit = i64::try_from(MAX_ACTIVE_PLANS + 1).map_err(|_| CollectPlansError::Failed)?;
    let profiles = statement
        .query_map(params![tenant, limit], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|_| CollectPlansError::Failed)?
        .collect::<rusqlite::Result<Vec<(i64, String)>>>()
        .map_err(|_| CollectPlansError::Failed)?;
    if profiles.len() > MAX_ACTIVE_PLANS {
        return Err(CollectPlansError::Failed);
    }
    let mut collected = Vec::with_capacity(profiles.len());
    for (id, name) in profiles {
        if cancelled.load(Ordering::Acquire) {
            return Err(CollectPlansError::Cancelled);
        }
        let mut budget = graph::Budget::default();
        let accepted = accepted_read(tx, tenant, id, repos, &mut budget)
            .map_err(|_| CollectPlansError::Failed)?;
        let state = match accepted {
            AcceptedRead::Ready { snapshot } => {
                let remaining_units = snapshot
                    .parts
                    .iter()
                    .filter(|part| part.included)
                    .flat_map(|part| part.units.iter())
                    .filter(|unit| !unit.completed)
                    .count() as u64;
                PlanMetricState::Ready { remaining_units }
            }
            AcceptedRead::Empty { .. } => PlanMetricState::Empty,
            AcceptedRead::CompatibilityDirty => PlanMetricState::CompatibilityDirty,
            AcceptedRead::Uninitialized => PlanMetricState::Uninitialized,
            AcceptedRead::IntegrityFailure { .. } => PlanMetricState::Integrity,
            AcceptedRead::Missing => continue,
        };
        collected.push(ActivePlanMetric { id, name, state });
    }
    Ok(collected)
}

fn collect_farm(tx: &Transaction<'_>, tenant: &str) -> FarmMetrics {
    let Ok(fleet) = farm::setting_list(tx, tenant, "printer.fleet") else {
        return FarmMetrics::Unavailable;
    };
    let Ok(integrations) = farm::setting_list(tx, tenant, "integrations") else {
        return FarmMetrics::Unavailable;
    };
    FarmMetrics::Enabled(Box::new(farm::Farm::parse(
        fleet,
        integrations,
        Vec::new(),
        Vec::new(),
        Vec::new(),
    )))
}

#[cfg(test)]
mod tests;
