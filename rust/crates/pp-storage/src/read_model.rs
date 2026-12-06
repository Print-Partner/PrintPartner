#[cfg(feature = "desktop_rebuild")]
pub mod build_workflow;
mod context;
#[cfg(feature = "desktop_rebuild")]
mod direct_export;
#[cfg(feature = "desktop_rebuild")]
pub use direct_export::DirectExportPlan;
#[cfg(feature = "desktop_rebuild")]
pub mod farm;
pub(crate) mod graph;
#[cfg(feature = "desktop_rebuild")]
pub mod history;
#[cfg(feature = "desktop_rebuild")]
mod json_body;
#[cfg(feature = "desktop_rebuild")]
pub mod metrics;
#[cfg(feature = "desktop_rebuild")]
pub mod planning;
pub use context::{CapturedContext, PlateRef, RevisionRef, UnitHistory};
#[cfg(feature = "desktop_rebuild")]
pub use json_body::{AcceptedBatchJsonBody, AcceptedReadJsonBody, AcceptedSnapshotJsonBody};
#[cfg(feature = "desktop_rebuild")]
pub mod stock;
pub mod views;
pub mod workflow;

use crate::{
    Envelope, Shared, WriterOwner,
    auth::{self, Secret},
};
use anyhow::{Result, anyhow, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use serde::Serialize;
use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

pub use graph::{Artifact, Input, Part, Profile, Provenance, Snapshot, Unit};

pub enum Credential {
    Session(Secret),
    ApiKey {
        routed_tenant: String,
        secret: Secret,
    },
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AcceptedRead {
    Ready {
        snapshot: Box<Snapshot>,
    },
    Empty {
        #[serde(skip)]
        profile: Profile,
    },
    Missing,
    CompatibilityDirty,
    Uninitialized,
    IntegrityFailure {
        code: String,
        message: String,
    },
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildRead {
    pub profile_id: i64,
    pub accepted: AcceptedRead,
    pub context: Option<CapturedContext>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_error: Option<String>,
}
#[derive(Debug, Serialize)]
pub struct Batch {
    pub builds: Vec<BuildRead>,
    /// Spoolman stock inputs, read only by [`ReadClient::read_stock`].
    #[cfg(feature = "desktop_rebuild")]
    #[serde(skip)]
    pub stock: Option<stock::StockInputs>,
    /// The head Plate revision and each placed unit's Plate, read only by
    /// [`ReadClient::read_checkoff_units`]; see [`crate::plates::head_plates`].
    #[cfg(feature = "desktop_rebuild")]
    #[serde(skip)]
    pub plates: Option<HeadPlates>,
}

/// A head Plate revision id and, by Required-unit token, the Plate id,
/// ordinal and Printer name the unit is placed on.
#[cfg(feature = "desktop_rebuild")]
pub type HeadPlates = (
    i64,
    std::collections::HashMap<String, (String, u32, String)>,
);

#[derive(Clone)]
pub struct ReadClient {
    /// The writer queue reads submit to, and the reader pool
    /// [`ReadClient::read_plan`] reads on.
    pub(crate) storage: crate::SettingsClient,
    pub(crate) repos: PathBuf,
    pub(crate) policy: auth::AuthPolicy,
}
pub(super) struct Command {
    credential: Credential,
    target: Target,
    repos: PathBuf,
    policy: auth::AuthPolicy,
}
enum Target {
    Profiles(Vec<i64>),
    /// The Plan that owns this tenant's projection Part, resolved in the same
    /// transaction as the read. No Part reads no Plan.
    Part(i64),
    /// One Plan plus its Spoolman stock inputs, in the same transaction.
    #[cfg(feature = "desktop_rebuild")]
    Stock(i64),
    /// One Plan plus the head Plate of each of its placed Required units.
    #[cfg(feature = "desktop_rebuild")]
    CheckoffUnits(i64),
}

impl WriterOwner {
    pub fn accepted_reads(&self) -> Result<ReadClient> {
        self.accepted_reads_with_policy(auth::AuthPolicy {
            registration: auth::RegistrationPolicy::Open,
            session_tenant: auth::SessionTenantPolicy::AccountTenant,
            first_user: auth::FirstUserTenant::NewUser,
        })
    }
    pub fn accepted_reads_with_policy(&self, policy: auth::AuthPolicy) -> Result<ReadClient> {
        auth::validate_policy(policy)?;
        Ok(ReadClient {
            policy,
            storage: self.client.clone(),
            repos: self
                .lease
                .as_ref()
                .ok_or_else(|| anyhow!("Storage owner is closed"))?
                .data_dir()
                .join("repos"),
        })
    }
}
impl ReadClient {
    pub fn read(
        &self,
        credential: Credential,
        profile_ids: &[i64],
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<Batch> {
        let mut seen = HashSet::new();
        let mut ids = Vec::new();
        for &id in profile_ids {
            ensure!(
                id > 0 && id <= 9_007_199_254_740_991,
                "Accepted Plan Progress profile IDs must be positive safe integers"
            );
            if seen.insert(id) {
                ids.push(id);
            }
            ensure!(
                ids.len() <= 64,
                "Accepted Plan Progress batches contain at most 64 Plans"
            );
        }
        self.submit(credential, Target::Profiles(ids), cancelled, wait)
    }

    /// Reads the Accepted Plan that owns projection Part `part_id`. The batch
    /// is empty when the caller's tenant has no such Part.
    pub fn read_part(
        &self,
        credential: Credential,
        part_id: i64,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<Batch> {
        ensure!(
            part_id > 0 && part_id <= 9_007_199_254_740_991,
            "Accepted Part IDs must be positive safe integers"
        );
        self.submit(credential, Target::Part(part_id), cancelled, wait)
    }

    /// Reads one Accepted Plan and, when the Plan exists, its Spoolman stock
    /// inputs in the same transaction. Reads only; never reserves stock.
    #[cfg(feature = "desktop_rebuild")]
    pub fn read_stock(
        &self,
        credential: Credential,
        profile_id: i64,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<Batch> {
        let target = Target::Stock(plan_id(profile_id)?);
        self.submit(credential, target, cancelled, wait)
    }

    /// Reads one Accepted Plan and, when it is ready, the head Plate each
    /// Required unit is placed on, in the same transaction.
    #[cfg(feature = "desktop_rebuild")]
    pub fn read_checkoff_units(
        &self,
        credential: Credential,
        profile_id: i64,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<Batch> {
        let target = Target::CheckoffUnits(plan_id(profile_id)?);
        self.submit(credential, target, cancelled, wait)
    }

    /// Opens a verified accepted artifact as a stream or within a byte bound.
    #[cfg(feature = "desktop_rebuild")]
    pub fn open_artifact(
        &self,
        artifact: &Artifact,
        mode: crate::accepted_artifacts::ArtifactOpenMode<'_>,
    ) -> Result<crate::accepted_artifacts::OpenedArtifact, crate::accepted_artifacts::ArtifactFailure>
    {
        match mode {
            crate::accepted_artifacts::ArtifactOpenMode::Stream => {
                crate::accepted_artifacts::open_verified(&self.repos, artifact).map(
                    |(file, length)| crate::accepted_artifacts::OpenedArtifact::Stream {
                        file,
                        length,
                    },
                )
            }
            crate::accepted_artifacts::ArtifactOpenMode::Bounded {
                max_bytes,
                cancelled,
            } => crate::accepted_artifacts::read_verified_bounded(
                &self.repos,
                artifact,
                max_bytes,
                cancelled,
            )
            .map(crate::accepted_artifacts::OpenedArtifact::Bounded),
        }
    }

    /// Reads one Accepted Plan on the read seam, never through the writer
    /// thread. `None` names no Build: the credential is still checked, and
    /// the answer is [`AcceptedRead::Missing`], as for a Build the caller's
    /// tenant does not have.
    #[cfg(feature = "desktop_rebuild")]
    pub fn read_plan(
        &self,
        credential: Credential,
        profile_id: Option<i64>,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<AcceptedRead, crate::WriterFailure> {
        self.with_plan(
            "read_model.read_plan",
            credential,
            profile_id,
            cancelled,
            wait,
            |_, _, plan| Ok(plan),
        )
    }

    #[cfg(feature = "desktop_rebuild")]
    fn with_plan<T>(
        &self,
        name: &'static str,
        credential: Credential,
        profile_id: Option<i64>,
        cancelled: &AtomicBool,
        wait: Duration,
        convert: impl FnOnce(
            &rusqlite::Transaction<'_>,
            &str,
            AcceptedRead,
        ) -> Result<T, crate::WriterFailure>,
    ) -> Result<T, crate::WriterFailure> {
        use crate::WriterFailure;
        let ids = match profile_id {
            Some(id) => vec![plan_id(id).map_err(WriterFailure::Internal)?],
            None => Vec::new(),
        };
        let (policy, repos, secret_store) = (self.policy, &self.repos, self.storage.secret_store());
        self.storage.read(name, cancelled, wait, |tx| {
            let installation = crate::write::authorize(tx, &credential, policy)?;
            let tenant = installation.id();
            let batch = read_batch(tx, secret_store, tenant, Target::Profiles(ids), repos)?;
            let plan = batch
                .builds
                .into_iter()
                .next()
                .map_or(AcceptedRead::Missing, |build| build.accepted);
            convert(tx, tenant, plan)
        })?
    }

    fn submit(
        &self,
        credential: Credential,
        target: Target,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<Batch> {
        submit_read(&self.storage.shared, cancelled, wait, |reply| {
            Envelope::Read {
                command: Command {
                    credential,
                    target,
                    repos: self.repos.clone(),
                    policy: self.policy,
                },
                reply,
            }
        })
    }
}

/// `id` when it can name one Accepted Plan: a positive safe integer.
#[cfg(feature = "desktop_rebuild")]
fn plan_id(id: i64) -> Result<i64> {
    ensure!(
        id > 0 && id <= 9_007_199_254_740_991,
        "Accepted Plan IDs must be positive safe integers"
    );
    Ok(id)
}

/// Queues the envelope `envelope` builds once the writer queue has room,
/// refusing after `wait`, on cancellation or after shutdown, then waits for the
/// reply. Shared by `ReadClient` and `history::HistoryClient`.
pub(crate) fn submit_read<T>(
    shared: &Shared,
    cancelled: &AtomicBool,
    wait: Duration,
    envelope: impl FnOnce(mpsc::Sender<Result<T>>) -> Envelope,
) -> Result<T> {
    submit(
        shared,
        cancelled,
        wait,
        "Storage stopped without read result",
        envelope,
    )
}

/// [`submit_read`] for any writer command; `lost` is the error when the
/// writer drops the reply after admission.
pub(crate) fn submit<T>(
    shared: &Shared,
    cancelled: &AtomicBool,
    wait: Duration,
    lost: &'static str,
    envelope: impl FnOnce(mpsc::Sender<Result<T>>) -> Envelope,
) -> Result<T> {
    let deadline = Instant::now() + wait;
    let mut queue = shared
        .queue
        .lock()
        .map_err(|_| anyhow!("Writer admission poisoned"))?;
    loop {
        ensure!(!queue.closed, "Storage stopped");
        ensure!(
            !cancelled.load(Ordering::Acquire),
            "Cancelled before admission"
        );
        if queue.pending.len() < shared.capacity {
            break;
        }
        ensure!(Instant::now() < deadline, "Writer queue full");
        queue = shared
            .changed
            .wait_timeout(queue, Duration::from_millis(5))
            .map_err(|_| anyhow!("Writer admission poisoned"))?
            .0;
    }
    let (reply, receiver) = mpsc::channel();
    queue.pending.push_back(envelope(reply));
    shared.changed.notify_all();
    drop(queue);
    receiver.recv().map_err(|_| anyhow!(lost))?
}
/// Opens a deferred read transaction unless `cancelled` is set, then returns
/// it with the caller's tenant and the Build `build` names, when that tenant
/// has it. The credential is checked even when `build` is `None`. Shared by the
/// History and planning reads.
#[cfg(feature = "desktop_rebuild")]
pub(crate) fn owned_build<'c>(
    connection: &'c mut Connection,
    cancelled: &AtomicBool,
    credential: &Credential,
    policy: auth::AuthPolicy,
    build: Option<pp_domain::PositiveId>,
) -> Result<(rusqlite::Transaction<'c>, Option<(String, i64)>)> {
    ensure!(
        !cancelled.load(Ordering::Acquire),
        "Cancelled before admission"
    );
    let tx = connection.transaction_with_behavior(TransactionBehavior::Deferred)?;
    let tenant = read_tenant(&tx, credential, policy)?;
    let Some(build) = build else {
        return Ok((tx, None));
    };
    let build = i64::try_from(build.get())?;
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM build_profiles WHERE tenant_id=?1 AND id=?2)",
        rusqlite::params![tenant, build],
        |row| row.get(0),
    )?;
    Ok((tx, exists.then_some((tenant, build))))
}

pub(super) fn execute(
    connection: &mut Connection,
    secret_store: &crate::secret_store::SecretStore,
    command: Command,
) -> Result<Batch> {
    let tx = connection.transaction_with_behavior(TransactionBehavior::Deferred)?;
    let tenant = read_tenant(&tx, &command.credential, command.policy)?;
    let batch = read_batch(&tx, secret_store, &tenant, command.target, &command.repos)?;
    tx.commit()?;
    Ok(batch)
}

/// Reads `target` for `tenant` inside `tx`. Shared by [`execute`] on the
/// writer thread and [`ReadClient::read_plan`] on the read seam.
fn read_batch(
    tx: &rusqlite::Transaction<'_>,
    secret_store: &crate::secret_store::SecretStore,
    tenant: &str,
    target: Target,
    repos: &std::path::Path,
) -> Result<Batch> {
    let _ = secret_store;
    #[cfg(feature = "desktop_rebuild")]
    let stock_profile = match target {
        Target::Stock(id) => Some(id),
        _ => None,
    };
    #[cfg(feature = "desktop_rebuild")]
    let plates_profile = match target {
        Target::CheckoffUnits(id) => Some(id),
        _ => None,
    };
    let profile_ids = match target {
        Target::Profiles(ids) => ids,
        #[cfg(feature = "desktop_rebuild")]
        Target::Stock(id) | Target::CheckoffUnits(id) => vec![id],
        Target::Part(part) => tx
            .query_row(
                "SELECT profile_id FROM parts WHERE tenant_id=?1 AND id=?2",
                rusqlite::params![tenant, part],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .into_iter()
            .collect(),
    };
    let mut builds = Vec::new();
    let mut budget = graph::Budget::default();
    for profile_id in profile_ids {
        let accepted = accepted_read(tx, tenant, profile_id, repos, &mut budget)?;
        let (context, context_error) =
            match context::capture(tx, tenant, profile_id, &accepted, &mut budget) {
                Ok(value) => (value, None),
                Err(error) => {
                    #[cfg(feature = "desktop_rebuild")]
                    if matches!(
                        error.downcast_ref::<crate::build_graph::Failure>(),
                        Some(crate::build_graph::Failure::BudgetExhausted { .. })
                    ) {
                        return Err(error);
                    }
                    (None, Some(error.to_string()))
                }
            };
        builds.push(BuildRead {
            profile_id,
            accepted,
            context,
            context_error,
        });
    }
    #[cfg(feature = "desktop_rebuild")]
    let stock = match stock_profile {
        Some(id)
            if builds
                .iter()
                .any(|b| !matches!(b.accepted, AcceptedRead::Missing)) =>
        {
            Some(stock::read_inputs_with_secrets(
                tx,
                secret_store,
                tenant,
                id,
            )?)
        }
        _ => None,
    };
    #[cfg(feature = "desktop_rebuild")]
    let plates = match (plates_profile, builds.first().map(|b| &b.accepted)) {
        (Some(id), Some(AcceptedRead::Ready { snapshot })) => {
            crate::plates::head_plates(tx, tenant, id, snapshot)?
        }
        _ => None,
    };
    Ok(Batch {
        builds,
        #[cfg(feature = "desktop_rebuild")]
        stock,
        #[cfg(feature = "desktop_rebuild")]
        plates,
    })
}

/// The tenant `credential` authenticates as, checked inside the read's own
/// transaction.
pub(crate) fn read_tenant(
    tx: &rusqlite::Transaction<'_>,
    credential: &Credential,
    policy: auth::AuthPolicy,
) -> Result<String> {
    match credential {
        Credential::Session(secret) => auth::read_session_tenant(tx, secret, policy),
        Credential::ApiKey {
            routed_tenant,
            secret,
        } => auth::read_key_tenant(tx, routed_tenant, secret),
    }
}

/// The Accepted Plan of `profile`, with integrity failures as a read result.
pub(crate) fn accepted_read(
    tx: &rusqlite::Transaction<'_>,
    tenant: &str,
    profile: i64,
    repos: &std::path::Path,
    budget: &mut graph::Budget,
) -> Result<AcceptedRead> {
    match graph::read(tx, tenant, profile, repos, budget) {
        Ok(read) => Ok(read),
        Err(error) => match error.downcast_ref::<graph::Integrity>() {
            Some(error) => Ok(AcceptedRead::IntegrityFailure {
                code: error.code.to_owned(),
                message: error.message.clone(),
            }),
            None => Err(error),
        },
    }
}

#[cfg(feature = "desktop_rebuild")]
pub(crate) fn reusable_draft_base(
    tx: &rusqlite::Transaction<'_>,
    tenant: &str,
    profile: i64,
    repos: &std::path::Path,
    preparation: &mut crate::working_drafts::observation::PreparationBudget<'_>,
) -> Result<bool> {
    preparation.check()?;
    let mut budget = graph::Budget::default();
    if !context::draft_freshness_current(tx, tenant, profile, &mut budget)? {
        preparation.check()?;
        return Ok(false);
    }
    let accepted = graph::read(tx, tenant, profile, repos, &mut budget)?;
    preparation.check()?;
    Ok(matches!(accepted, AcceptedRead::Ready { .. }))
}

/// Reads the Accepted Plan and its Build context after a committed Save. The
/// snapshot must be at least `minimum_version`, the receipt's Plan version.
#[cfg(feature = "desktop_rebuild")]
pub(crate) fn capture_published(
    tx: &rusqlite::Transaction<'_>,
    tenant: &str,
    profile: i64,
    repos: &std::path::Path,
    minimum_version: u64,
) -> Result<(Box<Snapshot>, CapturedContext)> {
    let mut budget = graph::Budget::default();
    let accepted = graph::read(tx, tenant, profile, repos, &mut budget)?;
    let context = context::capture(tx, tenant, profile, &accepted, &mut budget)?
        .ok_or_else(|| anyhow!("Published Build context missing"))?;
    let AcceptedRead::Ready { snapshot } = accepted else {
        return Err(anyhow!("Published accepted authority unavailable"));
    };
    ensure!(
        u64::try_from(snapshot.plan_version).is_ok_and(|version| version >= minimum_version),
        "Accepted capture predates Save receipt"
    );
    Ok((snapshot, context))
}

#[cfg(all(test, feature = "desktop_rebuild"))]
#[path = "read_model/preparation_tests.rs"]
mod preparation_tests;

#[cfg(all(test, feature = "desktop_rebuild"))]
#[path = "read_model/capture_published_tests.rs"]
mod capture_published_tests;
