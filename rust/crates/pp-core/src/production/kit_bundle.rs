use super::kit_recipe::{encode_accepted, project};
use crate::DesktopRebuild;
use pp_services::kit::{build_editable_kit_bundle, kit_bundle_zip};
use pp_storage::{
    WriterOwner,
    auth::AuthPolicy,
    build_graph::kit_recipe::KitRecipeFailure,
    jobs::{
        ClaimedAttempt, KitBundleResult,
        kit_bundle::{CapturedKitJob, KitJobCapture, KitJobFailure, KitJobStore, KitRevision},
    },
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::Notify;

const IDLE: Duration = Duration::from_millis(250);

pub struct KitBundleWorker {
    store: Arc<KitJobStore>,
    wake: Arc<Notify>,
}

impl KitBundleWorker {
    pub fn new(
        gate: DesktopRebuild,
        owner: &WriterOwner,
        policy: AuthPolicy,
    ) -> anyhow::Result<Option<Self>> {
        if !gate.enabled() {
            return Ok(None);
        }
        let store = KitJobStore::new(owner, policy, crate::uploads::worker_admission())?;
        Ok(Some(Self {
            store: Arc::new(store),
            wake: Arc::new(Notify::new()),
        }))
    }

    pub fn waker(&self) -> Arc<Notify> {
        Arc::clone(&self.wake)
    }

    /// Claims and publishes kit-bundle export jobs until `cancelled` is set.
    pub fn spawn(self, cancelled: Arc<AtomicBool>) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            while !cancelled.load(Ordering::Acquire) {
                let store = Arc::clone(&self.store);
                let flag = Arc::clone(&cancelled);
                let ran = tokio::task::spawn_blocking(move || {
                    let Some(attempt) = store.claim(&flag, Duration::from_secs(1))? else {
                        return Ok::<_, anyhow::Error>(false);
                    };
                    let _ = run_attempt(&store, attempt, &flag, Duration::from_secs(5))?;
                    Ok(true)
                })
                .await;
                match ran {
                    Ok(Ok(true)) => {}
                    Ok(Ok(false)) => {
                        let _ = tokio::time::timeout(IDLE, self.wake.notified()).await;
                    }
                    Ok(Err(error)) => {
                        tracing::warn!(error = %error, "Kit bundle export failed");
                        let _ = tokio::time::timeout(IDLE, self.wake.notified()).await;
                    }
                    Err(_) => break,
                }
            }
        })
    }

    pub fn claim(
        &self,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> anyhow::Result<Option<ClaimedAttempt>> {
        self.store.claim(cancelled, wait)
    }

    pub fn run(
        &self,
        attempt: ClaimedAttempt,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> anyhow::Result<KitBundleResult> {
        run_attempt(&self.store, attempt, cancelled, wait)
    }
}

fn run_attempt(
    store: &KitJobStore,
    mut attempt: ClaimedAttempt,
    cancelled: &AtomicBool,
    wait: Duration,
) -> anyhow::Result<KitBundleResult> {
    let capture = match store.capture(&attempt.lease, cancelled, wait) {
        Ok(capture) => capture,
        Err(error) => {
            if matches!(error, KitJobFailure::Capture(ref failure) if !matches!(failure, KitRecipeFailure::Storage(_)))
            {
                store.fail(&mut attempt.lease, "Kit recipe unavailable")?;
            }
            return Err(error.into());
        }
    };
    let (bytes, revision) = match encode(capture) {
        Ok(prepared) => prepared,
        Err(error) => {
            store.fail(&mut attempt.lease, "Kit recipe cannot be encoded")?;
            return Err(error);
        }
    };
    match store.publish(&attempt.lease, revision, bytes, cancelled, wait) {
        Ok(result) => Ok(result),
        Err(error) => {
            if matches!(error, KitJobFailure::Publication(_)) {
                store.fail(&mut attempt.lease, "Kit bundle publication failed")?;
            }
            Err(error.into())
        }
    }
}

fn encode(capture: CapturedKitJob) -> anyhow::Result<(Vec<u8>, Option<KitRevision>)> {
    let (data, revision) = match capture.recipe {
        KitJobCapture::Editable(recipe) => (
            build_editable_kit_bundle(&project(recipe)?, &capture.exported_at)?,
            None,
        ),
        KitJobCapture::Accepted(recipe) => {
            let revision = recipe.basis.as_ref().map(|basis| KitRevision {
                plan_version: basis.plan_version as u64,
                revision_id: basis.revision_id as u64,
            });
            (encode_accepted(recipe, &capture.exported_at)?, revision)
        }
    };
    Ok((kit_bundle_zip(&data)?, revision))
}
