use super::*;
use crate::{
    WriterFailure,
    build_graph::kit_recipe::{
        self, AcceptedKitRecipeCapture, EditableKitRecipeCapture, KitRecipeFailure,
    },
};
use pp_os::Dir;
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
};

const DIRECTORY: &str = "kit-bundles";

pub enum KitJobCapture {
    Editable(EditableKitRecipeCapture),
    Accepted(AcceptedKitRecipeCapture),
}

#[derive(Clone, Copy)]
pub struct KitRevision {
    pub plan_version: u64,
    pub revision_id: u64,
}

pub struct CapturedKitJob {
    pub recipe: KitJobCapture,
    pub exported_at: String,
}

#[derive(Debug, thiserror::Error)]
pub enum KitJobFailure {
    #[error("Kit job attempt is not current")]
    Attempt,
    #[error(transparent)]
    Capture(#[from] KitRecipeFailure),
    #[error("Kit bundle could not be published")]
    Publication(#[source] io::Error),
    #[error(transparent)]
    Storage(#[from] WriterFailure),
}

pub struct KitJobStore {
    root: PathBuf,
    worker: ServerWorkerClient,
    policy: AuthPolicy,
}

impl KitJobStore {
    pub fn new(
        owner: &WriterOwner,
        policy: AuthPolicy,
        admission: WorkerAdmission,
    ) -> Result<Self> {
        let root = owner
            .lease()
            .ok_or_else(|| anyhow!("Storage lease unavailable"))?
            .data_dir()
            .to_owned();
        Ok(Self {
            root,
            worker: owner.job_worker_with_policy(policy, admission)?,
            policy,
        })
    }

    pub fn claim(&self, cancelled: &AtomicBool, wait: Duration) -> Result<Option<ClaimedAttempt>> {
        self.worker
            .claim_pending_kind(JobKind::ExportKitBundle, cancelled, wait)?
            .receive()
    }

    pub fn capture(
        &self,
        lease: &AttemptLease,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<CapturedKitJob, KitJobFailure> {
        self.worker
            .storage
            .read("kit_bundle.capture", cancelled, wait, |tx| {
                let job = current(tx, lease, &self.worker.identity, self.policy)?;
                let Payload::ExportKitBundle {
                    profile_id,
                    include_print_progress,
                } = job.payload
                else {
                    return Err(KitJobFailure::Attempt);
                };
                let plan = i64::try_from(profile_id).map_err(|_| KitJobFailure::Attempt)?;
                let recipe = if include_print_progress {
                    KitJobCapture::Accepted(kit_recipe::accepted(
                        tx,
                        &job.tenant,
                        plan,
                        &self.root.join("repos"),
                        cancelled,
                    )?)
                } else {
                    KitJobCapture::Editable(kit_recipe::editable(tx, &job.tenant, plan, cancelled)?)
                };
                let exported_at = model::timestamp(job.created_at);
                Ok(CapturedKitJob {
                    recipe,
                    exported_at,
                })
            })?
    }

    pub fn publish(
        &self,
        lease: &AttemptLease,
        revision: Option<KitRevision>,
        bytes: Vec<u8>,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<KitBundleResult, KitJobFailure> {
        let lease = lease.clone();
        let policy = self.policy;
        let identity = self.worker.identity.clone();
        let root = self.root.clone();
        let content = hex::encode(Sha256::digest(&bytes));
        self.worker
            .storage
            .shared
            .write("kit_bundle.publish", cancelled, wait, move |tx, _| {
                let mut job = current(tx, &lease, &identity, policy)?;
                let Payload::ExportKitBundle {
                    profile_id,
                    include_print_progress,
                } = job.payload
                else {
                    return Err(KitJobFailure::Attempt);
                };
                if revision.is_some() && !include_print_progress {
                    return Err(KitJobFailure::Attempt);
                }
                let mut file = publish(&root, &job.job_id, job.attempt > 1, &bytes)
                    .map_err(KitJobFailure::Publication)?;
                let path = format!("exports/{DIRECTORY}/{}", file.name);
                let receipt = ResultArtifact {
                    receipt_id: job.job_id.clone(),
                    content_hash: content.clone(),
                    target: path.clone(),
                };
                let basis_hash = hex::encode(Sha256::digest(format!(
                    "kit-bundle-v1:{profile_id}:{include_print_progress}:{:?}",
                    revision.map(|r| (r.plan_version, r.revision_id)),
                )));
                job.effects.push(EffectReceipt {
                    intent: EffectIntent {
                        operation: EffectOperation::LocalArtifact,
                        basis_hash,
                        content_hash: content,
                        target: path.clone(),
                    },
                    attempt: job.attempt,
                    generation: job.generation,
                    confirmed: true,
                    no_effect: false,
                    receipt: Some(receipt.clone()),
                    checklist_completion: None,
                });
                let result = KitBundleResult {
                    path,
                    download_url: None,
                    profile_id,
                    plan_version: revision.map(|r| r.plan_version),
                    revision_id: revision.map(|r| r.revision_id),
                };
                let event = finish(&mut job, Some(receipt)).map_err(WriterFailure::from)?;
                job.public_result = Some(CompletedResult::KitBundle(result.clone()));
                save(tx, &mut job, event).map_err(WriterFailure::from)?;
                // SQLite commits after this returns. A crash before commit can
                // leave an orphan; recovery removes it before requeueing the job.
                file.keep = true;
                Ok(result)
            })?
    }

    pub fn fail(&self, lease: &mut AttemptLease, reason: &str) -> Result<()> {
        self.worker
            .update(lease, WorkerOperation::FailWith(reason.to_owned()))?;
        Ok(())
    }
}

fn current(
    tx: &Transaction<'_>,
    lease: &AttemptLease,
    identity: &str,
    policy: AuthPolicy,
) -> Result<JobRecord, KitJobFailure> {
    if lease.worker != identity {
        return Err(KitJobFailure::Attempt);
    }
    let job = claimed_job(tx, lease).map_err(WriterFailure::from)?;
    if job.kind != JobKind::ExportKitBundle
        || job.state != PersistentState::Running
        || job.cancel_requested
        || !job.effects.is_empty()
        || !job_filename_id(&job.job_id)
    {
        return Err(KitJobFailure::Attempt);
    }
    require_original_authority(tx, &job, policy).map_err(WriterFailure::from)?;
    Ok(job)
}

fn job_filename_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn names(id: &str) -> (String, String) {
    (
        format!(".{id}.pending"),
        format!("{id}.print-partner-kit.zip"),
    )
}

fn exports(root: &Path) -> io::Result<Dir> {
    Dir::open(root)?.open_dir_nofollow("exports")
}

fn remove(dir: &Dir, name: &str) -> io::Result<()> {
    match dir.remove_file(name) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

struct UncommittedFile {
    dir: Dir,
    name: String,
    keep: bool,
}

impl Drop for UncommittedFile {
    fn drop(&mut self) {
        if !self.keep {
            let _ = remove(&self.dir, &self.name).and_then(|_| self.dir.sync());
        }
    }
}

fn publish(root: &Path, job: &str, retry: bool, bytes: &[u8]) -> io::Result<UncommittedFile> {
    let exports = exports(root)?;
    match exports.create_dir(DIRECTORY) {
        Ok(()) => exports.sync()?,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let dir = exports.open_dir_nofollow(DIRECTORY)?;
    let (temp, final_name) = names(job);
    // Only an uncompleted, currently fenced job can replace its own orphan.
    if retry {
        remove(&dir, &temp)?;
        remove(&dir, &final_name)?;
    }
    let mut file = dir.create_new_nofollow(&temp)?;
    let mut guard = UncommittedFile {
        dir,
        name: temp,
        keep: false,
    };
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    guard.dir.rename_no_replace(&guard.name, &final_name)?;
    guard.name = final_name;
    guard.dir.sync()?;
    Ok(guard)
}

pub(crate) fn recover(db: &Connection, root: &Path) -> Result<()> {
    let mut query = db.prepare(
        "SELECT id FROM durable_jobs WHERE kind='export-kit-bundle' AND generation>0 AND (
            state IN ('running','queued','cancelled') OR (state='failed' AND EXISTS (
                SELECT 1 FROM durable_job_history
                WHERE job_id=durable_jobs.id AND version=durable_jobs.version
                    AND event='attempt_recovered'
            )))",
    )?;
    let ids = query.query_map([], |row| row.get::<_, String>(0))?;
    let ids = ids.collect::<rusqlite::Result<Vec<_>>>()?;
    if ids.is_empty() {
        return Ok(());
    }
    let dir = match exports(root)?.open_dir_nofollow(DIRECTORY) {
        Ok(dir) => dir,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for id in ids {
        if job_filename_id(&id) {
            let (temp, output) = names(&id);
            remove(&dir, &temp)?;
            remove(&dir, &output)?;
        }
    }
    dir.sync()?;
    Ok(())
}
