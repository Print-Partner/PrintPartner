use super::*;
use crate::{
    WriterFailure,
    build_graph::kit_recipe::{
        self, AcceptedKitRecipeCapture, EditableKitRecipeCapture, KitRecipeFailure,
    },
};
use pp_os::Dir;
use std::{
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

const DIRECTORY: &str = "kit-bundles";
const ARCHIVE_SUFFIX: &str = ".print-partner-kit.zip";
const MAX_DOWNLOAD_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum KitBundleError {
    #[error("Profile not found")]
    ProfileNotFound,
    #[error("Export file not found")]
    NotFound,
    #[error("Export file exceeds size limit")]
    TooLarge,
    #[error(transparent)]
    Storage(#[from] WriterFailure),
}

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
                let job = current(tx, lease, &self.worker.identity, self.policy, true)?;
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
            .write_job("kit_bundle.publish", cancelled, wait, move |tx, _| {
                let mut job = current(tx, &lease, &identity, policy, false)?;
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
                let download_url = Some(format!("/exports/{DIRECTORY}/{}", file.name));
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
                    download_url,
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

impl AtomicJobClient {
    /// Admits an `export-kit-bundle` job once the caller is authenticated and
    /// owns `profile_id`.
    pub fn enqueue_kit_bundle(
        &self,
        credential: Credential,
        key: String,
        profile_id: u64,
        include_print_progress: bool,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<JobRecord, KitBundleError> {
        model::text(&key, 128).map_err(WriterFailure::from)?;
        let plan = i64::try_from(profile_id).ok().filter(|id| *id > 0);
        let policy = self.policy;
        let storage = Arc::clone(&self.storage.shared);
        self.storage
            .write_job("kit_bundle.enqueue", cancelled, wait, move |tx, _| {
                let (tenant, subject, authority) =
                    auth::authority::admit(tx, credential, policy, &storage)
                        .map_err(WriterFailure::from)?;
                let Some(plan) = plan else {
                    return Err(KitBundleError::ProfileNotFound);
                };
                let exists: bool = tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM build_profiles WHERE tenant_id=?1 AND id=?2)",
                        params![&tenant, plan],
                        |row| row.get(0),
                    )
                    .map_err(WriterFailure::from)?;
                if !exists {
                    return Err(KitBundleError::ProfileNotFound);
                }
                let outcome = user(
                    tx,
                    &tenant,
                    &subject,
                    authority,
                    UserOperation::Enqueue {
                        key,
                        payload_version: 1,
                        payload: Payload::ExportKitBundle {
                            profile_id,
                            include_print_progress,
                        },
                    },
                )
                .map_err(WriterFailure::from)?;
                match outcome {
                    Outcome::Job(job, _) => Ok(job),
                    _ => Err(KitBundleError::Storage(WriterFailure::Internal(anyhow!(
                        "Unexpected kit bundle enqueue outcome"
                    )))),
                }
            })?
    }

    /// Reads one published `.print-partner-kit.zip` owned by the caller's
    /// tenant, after proving the job is completed and bound to `filename`.
    pub fn read_kit_bundle_download(
        &self,
        credential: Credential,
        filename: &str,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> Result<Vec<u8>, KitBundleError> {
        self.storage
            .read("kit_bundle.download", cancelled, wait, |tx| {
                let tenant =
                    authorize_readonly(tx, &credential, self.policy, &self.storage.shared)?;
                let Some(id) = filename.strip_suffix(ARCHIVE_SUFFIX) else {
                    return Err(KitBundleError::NotFound);
                };
                if !job_filename_id(id) {
                    return Err(KitBundleError::NotFound);
                }
                let Some(job) = load_owned_kit_job(tx, id, &tenant)? else {
                    return Err(KitBundleError::NotFound);
                };
                let expected_path = format!("exports/{DIRECTORY}/{filename}");
                let published = job.tenant == tenant
                    && job.job_id == id
                    && job.kind == JobKind::ExportKitBundle
                    && job.state == PersistentState::Succeeded
                    && matches!(
                        &job.public_result,
                        Some(CompletedResult::KitBundle(result)) if result.path == expected_path
                    );
                if !published {
                    return Err(KitBundleError::NotFound);
                }
                Ok(())
            })??;
        read_archive(&self.storage.shared.restoration.directory, filename)
    }
}

fn authorize_readonly(
    tx: &Transaction<'_>,
    credential: &Credential,
    policy: AuthPolicy,
    storage: &Arc<crate::Shared>,
) -> Result<String, KitBundleError> {
    match credential {
        Credential::Session(secret) => Ok(crate::write::authorize(
            tx,
            &crate::read_model::Credential::Session(Secret::new(secret.expose().to_owned())),
            policy,
        )?
        .id()
        .to_owned()),
        Credential::RoutedKey { tenant, key } => Ok(crate::write::authorize(
            tx,
            &crate::read_model::Credential::ApiKey {
                routed_tenant: tenant.clone(),
                secret: Secret::new(key.expose().to_owned()),
            },
            policy,
        )?
        .id()
        .to_owned()),
        Credential::PhysicalOwner(owner) => {
            if !Arc::ptr_eq(storage, owner.storage_identity()) {
                return Err(KitBundleError::Storage(WriterFailure::Auth(
                    auth::AuthFailure::SessionRequired,
                )));
            }
            Ok("default".to_owned())
        }
    }
}

fn load_owned_kit_job(
    tx: &Transaction<'_>,
    id: &str,
    tenant: &str,
) -> Result<Option<JobRecord>, KitBundleError> {
    if let Some(job) = load(tx, id).map_err(WriterFailure::from)? {
        return Ok((job.tenant == tenant).then_some(job));
    }
    let archived: Option<String> = tx
        .query_row(
            "SELECT archived_document FROM durable_job_keys WHERE tenant=?1 AND job_id=?2 AND archived_document IS NOT NULL LIMIT 1",
            params![tenant, id],
            |row| row.get(0),
        )
        .optional()
        .map_err(WriterFailure::from)?;
    Ok(archived
        .map(|document| decode(&document))
        .transpose()
        .map_err(WriterFailure::from)?)
}

fn read_archive(root: &Path, filename: &str) -> Result<Vec<u8>, KitBundleError> {
    let dir = match exports(root) {
        Ok(exports_dir) => match exports_dir.open_dir_nofollow(DIRECTORY) {
            Ok(dir) => dir,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(KitBundleError::NotFound);
            }
            Err(error) => {
                return Err(KitBundleError::Storage(WriterFailure::Internal(
                    error.into(),
                )));
            }
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(KitBundleError::NotFound);
        }
        Err(error) => {
            return Err(KitBundleError::Storage(WriterFailure::Internal(
                error.into(),
            )));
        }
    };
    let file = match dir.open_read_nofollow(filename) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(KitBundleError::NotFound);
        }
        Err(error) => {
            return Err(KitBundleError::Storage(WriterFailure::Internal(
                error.into(),
            )));
        }
    };
    let status = pp_os::status_of(&file)
        .map_err(|error| KitBundleError::Storage(WriterFailure::Internal(error.into())))?;
    if !status.is_file() {
        return Err(KitBundleError::NotFound);
    }
    let length = file
        .metadata()
        .map_err(|error| KitBundleError::Storage(WriterFailure::Internal(error.into())))?
        .len();
    if length > MAX_DOWNLOAD_BYTES {
        return Err(KitBundleError::TooLarge);
    }
    let mut bytes = Vec::with_capacity(length as usize);
    file.take(MAX_DOWNLOAD_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| KitBundleError::Storage(WriterFailure::Internal(error.into())))?;
    if bytes.len() as u64 > MAX_DOWNLOAD_BYTES {
        return Err(KitBundleError::TooLarge);
    }
    Ok(bytes)
}

fn current(
    tx: &Transaction<'_>,
    lease: &AttemptLease,
    identity: &str,
    policy: AuthPolicy,
    readonly: bool,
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
    if readonly {
        ensure_readonly_authority(tx, &job, policy).map_err(WriterFailure::from)?;
    } else {
        require_original_authority(tx, &job, policy).map_err(WriterFailure::from)?;
    }
    Ok(job)
}

fn ensure_readonly_authority(
    tx: &Transaction<'_>,
    job: &JobRecord,
    policy: AuthPolicy,
) -> Result<()> {
    ensure!(
        job.authority_disposition == AuthorityDisposition::Original,
        auth::AuthorityFailure::Missing
    );
    let basis = job
        .authority
        .as_ref()
        .ok_or(auth::AuthorityFailure::Missing)?;
    let (tenant, _) = auth::authority::resolve_readonly(tx, basis, policy)?;
    ensure!(tenant == job.tenant, auth::AuthorityFailure::TenantChanged);
    Ok(())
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
