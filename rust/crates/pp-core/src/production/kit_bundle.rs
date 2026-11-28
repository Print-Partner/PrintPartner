use super::kit_recipe::{encode_accepted, project};
use crate::DesktopRebuild;
use pp_services::kit::{build_editable_kit_bundle, kit_bundle_zip};
use pp_storage::{
    WriterOwner,
    auth::AuthPolicy,
    build_graph::kit_recipe::KitRecipeFailure,
    jobs::{
        ClaimedAttempt, JobKind, KitBundleResult, WorkerAdmission,
        kit_bundle::{CapturedKitJob, KitJobCapture, KitJobFailure, KitJobStore, KitRevision},
    },
};
use std::{sync::atomic::AtomicBool, time::Duration};

pub struct KitBundleWorker(KitJobStore);

impl KitBundleWorker {
    pub fn new(
        gate: DesktopRebuild,
        owner: &WriterOwner,
        policy: AuthPolicy,
    ) -> anyhow::Result<Option<Self>> {
        if !gate.enabled() {
            return Ok(None);
        }
        let admission = WorkerAdmission {
            kinds: vec![(JobKind::ExportKitBundle, 1)],
            total: crate::uploads::worker_admission().total.saturating_add(1),
            per_resource: 1,
            lease_seconds: 120,
        };
        Ok(Some(Self(KitJobStore::new(owner, policy, admission)?)))
    }

    pub fn claim(
        &self,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> anyhow::Result<Option<ClaimedAttempt>> {
        self.0.claim(cancelled, wait)
    }

    pub fn run(
        &self,
        mut attempt: ClaimedAttempt,
        cancelled: &AtomicBool,
        wait: Duration,
    ) -> anyhow::Result<KitBundleResult> {
        let capture = match self.0.capture(&attempt.lease, cancelled, wait) {
            Ok(capture) => capture,
            Err(error) => {
                if matches!(error, KitJobFailure::Capture(ref failure) if !matches!(failure, KitRecipeFailure::Storage(_)))
                {
                    self.0.fail(&mut attempt.lease, "Kit recipe unavailable")?;
                }
                return Err(error.into());
            }
        };
        let (bytes, revision) = match encode(capture) {
            Ok(prepared) => prepared,
            Err(error) => {
                self.0
                    .fail(&mut attempt.lease, "Kit recipe cannot be encoded")?;
                return Err(error);
            }
        };
        match self
            .0
            .publish(&attempt.lease, revision, bytes, cancelled, wait)
        {
            Ok(result) => Ok(result),
            Err(error) => {
                if matches!(error, KitJobFailure::Publication(_)) {
                    self.0
                        .fail(&mut attempt.lease, "Kit bundle publication failed")?;
                }
                Err(error.into())
            }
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
