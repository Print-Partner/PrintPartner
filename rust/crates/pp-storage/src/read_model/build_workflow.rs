//! Build workflow reads (GRE-1123): `GET /plans/{id}/workflow`, the ranked
//! task feed `GET /api/v1/tasks` and MCP `get_build_workflow`.
//!
//! Storage reads every Build's `workflow::Facts` in one deferred transaction,
//! the same facts `context::capture` resolves for Build reads. The client then
//! adds the inputs other owners compute (`WorkflowInputs`: due date and stock
//! shortfall), resolves each Build with `workflow::resolve` and, for the task
//! feed, orders the results. Every consumer goes through `WorkflowClient::read`,
//! so the feed is a view over the projection, not a second ranking engine.

use super::{
    AcceptedRead, Credential, context, graph,
    stock::{self, Inventory, SpoolmanIntegration, StockInputs},
    workflow,
};
use crate::{Envelope, Shared, WriterOwner, auth};
use anyhow::{Context, Result, anyhow, ensure};
use pp_domain::PositiveId;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use workflow::{ActionKind, Facts, NextAction, Stock, Workspace};

/// Open Builds the task feed reads. More answers `Failure::TooManyBuilds`
/// instead of a partial ranking.
pub const MAX_BUILDS: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    TooManyBuilds,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "More than {MAX_BUILDS} open Builds")
    }
}

impl std::error::Error for Failure {}

/// What other owners know about a Build: stock shortfall belongs to the
/// Spoolman computation. The due date is the Build's own, read from
/// `build_profile_details` in the same transaction as its facts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BuildInputs {
    pub stock: Stock,
}

/// Supplies `BuildInputs` after the storage read. Called outside the writer
/// thread, once per Build in the read.
pub trait WorkflowInputs: Send + Sync {
    fn inputs(&self, tenant: &str, build: i64) -> BuildInputs;
}

/// Stock not ready: the input until its owner exists.
pub struct PendingInputs;

impl WorkflowInputs for PendingInputs {
    fn inputs(&self, _tenant: &str, _build: i64) -> BuildInputs {
        BuildInputs::default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    /// One Build. `None` names no Build: the read still checks the
    /// credential, then answers `Outcome::MissingBuild`.
    Build(Option<PositiveId>),
    /// Every open Build's next action, most urgent first.
    Tasks,
}

/// One entry of the task feed: a Build's next action and why it ranks where
/// it does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct Task {
    pub plan_id: i64,
    pub build_name: String,
    /// `YYYY-MM-DD`, when the Build has one.
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<String>")
    )]
    pub due_date: Option<String>,
    /// The next action is blocked on the user; these rank first.
    pub attention: bool,
    pub rank_reason: String,
    pub next_action: NextAction,
}

/// An open Build whose stored data failed a check, so it has no next action.
/// The rest of the feed still answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct UnavailableBuild {
    pub plan_id: i64,
    pub build_name: String,
    pub reason: String,
}

/// The body of `GET /api/v1/tasks`. Builds whose every unit is checked off
/// have no task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct TaskFeed {
    pub tasks: Vec<Task>,
    /// Open Builds that could not be read, in id order.
    pub unavailable: Vec<UnavailableBuild>,
    /// Set when free space on the data volume is below the import reserve.
    /// Absent from JSON when there is nothing to say, so older clients still
    /// parse the feed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_notice: Option<String>,
}

#[derive(Debug)]
pub enum Outcome {
    Workspace(Box<Workspace>),
    Tasks(TaskFeed),
    MissingBuild,
}

#[derive(Clone)]
pub struct WorkflowClient {
    shared: Arc<Shared>,
    policy: auth::AuthPolicy,
    repos: PathBuf,
    inputs: Arc<dyn WorkflowInputs>,
}

pub(crate) struct Command {
    credential: Credential,
    policy: auth::AuthPolicy,
    repos: PathBuf,
    request: Request,
    cancelled: Arc<AtomicBool>,
}

/// One Build's facts, due date, and optional stock inputs read in one storage
/// transaction.
#[derive(Debug, Clone)]
pub(crate) struct PreparedBuild {
    facts: Facts,
    due: Option<time::Date>,
    stock: Option<(AcceptedRead, StockInputs)>,
}

/// The caller's tenant, each requested Build's prepared facts/stock inputs,
/// and the task feed's unreadable Builds, in id order. `None` when the
/// requested Build does not exist.
pub(crate) type Read = Option<(String, Vec<PreparedBuild>, Vec<UnavailableBuild>, u64)>;

/// Storage-side workflow read ready for Spoolman inventory fetches outside
/// storage before [`WorkflowClient::finish_prepared`].
#[derive(Debug, Clone)]
pub struct PreparedRead {
    request: Request,
    tenant: String,
    builds: Vec<PreparedBuild>,
    unavailable: Vec<UnavailableBuild>,
    reserve: u64,
}

impl PreparedRead {
    /// Configured, enabled Spoolman integrations referenced by Builds with
    /// remaining units and recorded grams, deduplicated and sorted by ID.
    pub fn integrations_to_read(&self) -> Vec<SpoolmanIntegration> {
        let mut by_id = BTreeMap::new();
        for build in &self.builds {
            if let Some((AcceptedRead::Ready { snapshot }, inputs @ StockInputs::On { grams, .. })) =
                &build.stock
                && !grams.is_empty()
            {
                for integration in stock::integrations_to_read(snapshot, inputs) {
                    by_id.entry(integration.id.clone()).or_insert(integration);
                }
            }
        }
        by_id.into_values().collect()
    }
}

impl WriterOwner {
    pub fn build_workflow(
        &self,
        policy: auth::AuthPolicy,
        inputs: Arc<dyn WorkflowInputs>,
    ) -> Result<WorkflowClient> {
        auth::validate_policy(policy)?;
        Ok(WorkflowClient {
            shared: self.client.shared.clone(),
            policy,
            repos: self
                .lease
                .as_ref()
                .ok_or_else(|| anyhow!("Storage owner is closed"))?
                .data_dir()
                .join("repos"),
            inputs,
        })
    }
}

impl WorkflowClient {
    pub fn read(
        &self,
        credential: Credential,
        request: Request,
        cancelled: Arc<AtomicBool>,
        wait: Duration,
    ) -> Result<Outcome> {
        match self.read_prepared(credential, request, cancelled, wait)? {
            Some(prepared) => self.finish_prepared(prepared, None),
            None => Ok(Outcome::MissingBuild),
        }
    }

    pub fn read_prepared(
        &self,
        credential: Credential,
        request: Request,
        cancelled: Arc<AtomicBool>,
        wait: Duration,
    ) -> Result<Option<PreparedRead>> {
        let flag = cancelled.clone();
        let read = super::submit_read(&self.shared, &flag, wait, |reply| Envelope::Workflow {
            command: Command {
                credential,
                policy: self.policy,
                repos: self.repos.clone(),
                request,
                cancelled,
            },
            reply,
        })?;
        Ok(
            read.map(|(tenant, builds, unavailable, reserve)| PreparedRead {
                request,
                tenant,
                builds,
                unavailable,
                reserve,
            }),
        )
    }

    pub fn finish_prepared(
        &self,
        prepared: PreparedRead,
        inventories: Option<&HashMap<String, Option<Inventory>>>,
    ) -> Result<Outcome> {
        let PreparedRead {
            request,
            tenant,
            builds,
            unavailable,
            reserve,
        } = prepared;
        let mut resolved = Vec::with_capacity(builds.len());
        for mut build in builds {
            build.facts.stock = match inventories {
                Some(inv) => build
                    .stock
                    .as_ref()
                    .and_then(|(accepted, inputs)| {
                        stock::shortfalls(build.facts.build.id, accepted, inputs, inv)
                    })
                    .as_ref()
                    .map_or(Stock::NotReady, stock::workflow_stock),
                None => self.inputs.inputs(&tenant, build.facts.build.id).stock,
            };
            resolved.push((workflow::resolve(&build.facts)?, build.due));
        }
        Ok(match request {
            Request::Build(_) => Outcome::Workspace(Box::new(
                resolved
                    .pop()
                    .ok_or_else(|| anyhow!("Build workflow missing"))?
                    .0,
            )),
            Request::Tasks => {
                let volume = self.repos.parent().unwrap_or(self.repos.as_path());
                let free = fs2::available_space(volume).ok();
                let mut feed = rank(resolved, unavailable);
                feed.disk_notice = import_disk_notice(free, reserve);
                Outcome::Tasks(feed)
            }
        })
    }
}

/// Orders open Builds: work blocked on the user first, then the earliest due
/// date, then Builds without one, then Build id. Completed Builds drop out.
pub fn rank(
    resolved: Vec<(Workspace, Option<time::Date>)>,
    unavailable: Vec<UnavailableBuild>,
) -> TaskFeed {
    let mut ranked: Vec<_> = resolved
        .into_iter()
        .filter(|(workspace, _)| workspace.next_action.kind != ActionKind::ViewCompletedBuild)
        .map(|(workspace, due)| {
            let attention = workspace.next_action.kind.needs_attention();
            let rank_reason = match (attention, due) {
                (true, Some(due)) => format!("Needs attention now. Due {due}."),
                (true, None) => "Needs attention now.".to_owned(),
                (false, Some(due)) => format!("Due {due}."),
                (false, None) => "No due date.".to_owned(),
            };
            let task = Task {
                plan_id: workspace.build.id,
                build_name: workspace.build.name,
                due_date: due.map(|due| due.to_string()),
                attention,
                rank_reason,
                next_action: workspace.next_action,
            };
            ((!attention, due.is_none(), due, task.plan_id), task)
        })
        .collect();
    ranked.sort_by_key(|(key, _)| *key);
    TaskFeed {
        tasks: ranked.into_iter().map(|(_, task)| task).collect(),
        unavailable,
        disk_notice: None,
    }
}

pub(crate) fn execute(
    connection: &mut Connection,
    secret_store: &crate::secret_store::SecretStore,
    command: Command,
) -> Result<Read> {
    let cancelled = || command.cancelled.load(Ordering::Acquire);
    ensure!(!cancelled(), "Cancelled before admission");
    let tx = connection.transaction_with_behavior(TransactionBehavior::Deferred)?;
    let tenant = super::read_tenant(&tx, &command.credential, command.policy)?;
    let ids = match command.request {
        Request::Build(None) => Vec::new(),
        Request::Build(Some(build)) => tx
            .query_row(
                "SELECT id,name FROM build_profiles WHERE tenant_id=?1 AND id=?2",
                params![tenant, i64::try_from(build.get())?],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .into_iter()
            .collect(),
        Request::Tasks => {
            let mut statement = tx.prepare(
                "SELECT id,name FROM build_profiles WHERE tenant_id=?1 AND archived_at IS NULL ORDER BY id LIMIT ?2",
            )?;
            let ids = statement
                .query_map(params![tenant, MAX_BUILDS as i64 + 1], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?
                .collect::<rusqlite::Result<Vec<(i64, String)>>>()?;
            ensure!(ids.len() <= MAX_BUILDS, Failure::TooManyBuilds);
            ids
        }
    };
    if ids.is_empty() && matches!(command.request, Request::Build(_)) {
        tx.commit()?;
        return Ok(None);
    }
    let farm = super::farm::FarmTasks::read(&tx, &tenant)?;
    let mut facts = Vec::with_capacity(ids.len());
    let mut unavailable = Vec::new();
    // The task feed reads every open Build: tables no index serves are
    // scanned once for the whole feed.
    let mut budget = graph::Budget::default();
    budget.scan_tables = matches!(command.request, Request::Tasks);
    for (id, name) in ids {
        ensure!(!cancelled(), "Cancelled before admission");
        let accepted = super::accepted_read(&tx, &tenant, id, &command.repos, &mut budget)?;
        let captured = context::capture(&tx, &tenant, id, &accepted, &mut budget)
            .and_then(|captured| Ok((captured, due_date(&tx, &tenant, id)?)));
        match captured {
            Ok((captured, due)) => {
                let mut build = captured
                    .ok_or_else(|| anyhow!("Build context missing"))?
                    .facts;
                build.checkoff.beds_to_clear =
                    farm.beds(id).min(build.checkoff.awaiting_verification);
                build.checkoff.match_suggestions = farm.matches(id);
                let stock = match (&accepted, &build.accepted_plan) {
                    (
                        AcceptedRead::Ready { .. },
                        workflow::Accepted::Ready {
                            remaining_units, ..
                        },
                    ) if *remaining_units > 0 => Some((
                        accepted,
                        super::stock::read_inputs_with_secrets(&tx, secret_store, &tenant, id)?,
                    )),
                    _ => None,
                };
                facts.push(PreparedBuild {
                    facts: build,
                    due,
                    stock,
                });
            }
            Err(error)
                if command.request == Request::Tasks
                    && !matches!(
                        error.downcast_ref::<crate::build_graph::Failure>(),
                        Some(crate::build_graph::Failure::BudgetExhausted { .. })
                    ) =>
            {
                unavailable.push(UnavailableBuild {
                    plan_id: id,
                    build_name: name,
                    reason: error.to_string(),
                });
            }
            Err(error) => return Err(error),
        }
    }
    let reserve = import_reserve(&tx, &tenant)?;
    tx.commit()?;
    Ok(Some((tenant, facts, unavailable, reserve)))
}

/// The caller's import reserve, read in the same transaction as the Builds.
fn import_reserve(tx: &Transaction<'_>, tenant: &str) -> Result<u64> {
    let stored = match crate::snapshot(tx, tenant, crate::app_settings::IMPORT_RESERVE_KEY)? {
        crate::SettingSnapshot::Stored { value } if !value.is_empty() => Some(value),
        _ => None,
    };
    Ok(crate::app_settings::import_reserve_bytes(stored.as_deref()))
}

/// Today's notice when `free` is below `reserve`. A missing measurement says
/// nothing. Equal to the reserve is still enough.
pub fn import_disk_notice(free: Option<u64>, reserve: u64) -> Option<String> {
    match free {
        Some(free) if free < reserve => Some("Free space is below the import reserve.".to_owned()),
        _ => None,
    }
}

/// The Build's `due_date` from `build_profile_details`, which Accept writes and
/// whose CHECK keeps it a calendar date.
fn due_date(tx: &Transaction<'_>, tenant: &str, build: i64) -> Result<Option<time::Date>> {
    let stored: Option<String> = tx
        .query_row(
            "SELECT due_date FROM build_profile_details WHERE tenant_id=?1 AND profile_id=?2",
            params![tenant, build],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    let format = time::format_description::well_known::Iso8601::DATE;
    stored
        .map(|date| time::Date::parse(&date, &format).context("Invalid stored due date"))
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::import_disk_notice;

    #[test]
    fn disk_notice_appears_only_below_the_reserve() {
        let reserve = 5 * 1024 * 1024 * 1024;
        assert_eq!(import_disk_notice(None, reserve), None);
        assert_eq!(import_disk_notice(Some(reserve), reserve), None);
        assert_eq!(
            import_disk_notice(Some(reserve - 1), reserve).as_deref(),
            Some("Free space is below the import reserve.")
        );
    }
}
