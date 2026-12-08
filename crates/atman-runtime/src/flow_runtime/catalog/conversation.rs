//! Incremental recent conversation reads on the shared storage workers.

use std::{io, num::NonZeroUsize, ops::ControlFlow, sync::Arc};

use tokio::sync::{Semaphore, SemaphorePermit};

use super::SessionCatalog;
use crate::{
    event::AtmanUuid,
    event_log::journal::InspectionBudget,
    flow_store::{
        FlowRef, RuntimeStore,
        branches::{
            ConversationCapacity, ConversationCapacityKind, ConversationPageStep,
            ConversationPreparationStep, ConversationView, PreparedConversationSource,
            RecentConversationLimits, RecentConversationPage, RecentConversationRequest,
        },
        source_capture::SourceCaptureControl,
    },
    projection::flow::ImportedHistory,
};

const MAX_READERS: usize = 2;
static READERS: Semaphore = Semaphore::const_new(MAX_READERS);

mod artifact;
mod usage;
pub use artifact::{
    ConversationArtifactRequest, ConversationArtifactResult, ConversationArtifactSources,
    ConversationArtifactVerification, ConversationDiffRequest, ConversationDiffResult,
    ConversationImageRequest, ConversationImageResult, ConversationLogRequest,
    ConversationRecordResult,
};
pub use usage::{ConversationUsageRequest, ConversationUsageResult};

#[derive(Default)]
struct Observation(SourceCaptureControl);

impl Drop for Observation {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

impl SessionCatalog {
    /// Retain the immutable Fork prefix selected by an already captured native view. The import
    /// is read once on a bounded storage worker, and its records keep their destination ordinals.
    pub async fn read_imported_history(
        &self,
        selection: Arc<ConversationView>,
        authorize: impl Fn(&FlowRef) -> io::Result<()>,
    ) -> io::Result<Option<ImportedHistory>> {
        let flow = selection.flow().clone();
        authorize(&flow)?;
        let root = self.recorded_root()?;
        let permit = Arc::new(READERS.acquire().await.map_err(io::Error::other)?);
        let target = flow.clone();
        let history = read_step(&permit, move || {
            let through = selection.through().require_durable()?;
            let recorded = RuntimeStore::inspect_session(&root, target.session_id.0)?;
            let Some(import) = recorded.inspect_flow_fork_import(&target)? else {
                return Ok(None);
            };
            let history = import.publication.history;
            if history.receipt.journal_id != through.journal_id
                || history.receipt.sequence > through.sequence
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Fork import is newer than its captured view",
                ));
            }
            Ok(selection
                .contains(history.receipt.sequence)
                .then_some(history))
        })
        .await?;
        authorize(&flow)?;
        Ok(history)
    }

    /// Inspect one recent display page without opening execution. Each Flow scan/decode step
    /// yields the storage worker. Session catalog registration uses the original complete read.
    pub async fn read_recent_conversation(
        &self,
        request: RecentConversationRequest,
        authorize: impl Fn(&FlowRef) -> io::Result<()>,
    ) -> io::Result<Result<RecentConversationPage, ConversationCapacity>> {
        self.read_recent_conversation_inner(request, None, authorize)
            .await
    }

    pub async fn read_cached_conversation(
        &self,
        request: RecentConversationRequest,
        cache: Arc<ConversationArtifactSources>,
        authorize: impl Fn(&FlowRef) -> io::Result<()>,
    ) -> io::Result<Result<RecentConversationPage, ConversationCapacity>> {
        self.read_recent_conversation_inner(request, Some(cache), authorize)
            .await
    }

    async fn read_recent_conversation_inner(
        &self,
        request: RecentConversationRequest,
        cache: Option<Arc<ConversationArtifactSources>>,
        authorize: impl Fn(&FlowRef) -> io::Result<()>,
    ) -> io::Result<Result<RecentConversationPage, ConversationCapacity>> {
        request.validate()?;
        authorize(&request.flow)?;
        let Ok(permit) = READERS.try_acquire() else {
            return Ok(Err(ConversationCapacity {
                kind: ConversationCapacityKind::ReadersBusy,
                required_at_least: MAX_READERS + 1,
                allowed: MAX_READERS,
                restart_required: true,
            }));
        };
        let permit = Arc::new(permit);
        let observation = Observation::default();
        let root = self.recorded_root()?;
        let retained = cache
            .as_ref()
            .and_then(|cache| cache.take_page(&root, &request));
        let cached = if let Some(mut retained) = retained {
            let control = observation.0.clone();
            let reused = read_step(&permit, move || {
                if retained.storage_is_current() {
                    retained.set_observation(control);
                    return Ok(Reuse::Current(retained));
                }
                if !retained.can_extend() {
                    return Ok(Reuse::Stale);
                }
                // The journal only grew: read the appended batches, not the whole journal.
                Ok(match retained.begin_extension(control) {
                    Ok(preparation) => Reuse::Extend(Box::new(preparation)),
                    Err(_) => Reuse::Stale,
                })
            })
            .await?;
            match reused {
                Reuse::Current(source) => Some(source),
                Reuse::Stale => None,
                Reuse::Extend(preparation) => {
                    let budget = inspection_budget(RecentConversationLimits::for_catalog());
                    match finish_preparation(preparation, &permit, budget).await {
                        Ok(Ok(source)) => Some(source),
                        Ok(Err(value)) => return Ok(Err(value)),
                        // A failed extension is read again from the start, as without a cache.
                        Err(_) => None,
                    }
                }
            }
        } else {
            None
        };
        let mut source = match cached {
            Some(source) => source,
            None => match self
                .prepare_conversation(request.clone(), &permit, &observation.0, None)
                .await?
            {
                Ok(source) => source,
                Err(value) => return Ok(Err(value)),
            },
        };

        if let Err(error) = authorize(&request.flow) {
            crate::read_work::retire((source, Arc::clone(&permit)));
            return Err(error);
        }
        let flow = request.flow.clone();
        let control = observation.0.clone();
        let started = read_step(&permit, move || {
            Ok(source
                .start_page(request, control)?
                .map(|page| (source, page)))
        })
        .await?;
        let mut page;
        (source, page) = match started {
            Ok(started) => started,
            Err(value) => return Ok(Err(restart_capacity(value))),
        };
        let budget = inspection_budget(RecentConversationLimits::for_catalog());
        loop {
            let result = read_step(&permit, move || {
                Ok(match page.step(&mut source, budget)? {
                    ConversationPageStep::Loading => ControlFlow::Continue((source, page)),
                    ConversationPageStep::Capacity(value) => {
                        ControlFlow::Break(Err(restart_capacity(value)))
                    }
                    ConversationPageStep::Ready(page) => ControlFlow::Break(Ok((source, *page))),
                })
            })
            .await?;
            match result {
                ControlFlow::Continue(next) => (source, page) = next,
                ControlFlow::Break(Err(value)) => return Ok(Err(value)),
                ControlFlow::Break(Ok((source, page))) => {
                    if let Err(error) = authorize(&flow) {
                        crate::read_work::retire((source, Arc::clone(&permit)));
                        return Err(error);
                    }
                    if let Some(cache) = cache {
                        read_step(&permit, move || {
                            // A source the journal has outgrown stays useful: the next read extends it.
                            if source.storage_is_current() || source.can_extend() {
                                cache.retain(root, source);
                            }
                            Ok(())
                        })
                        .await?;
                        authorize(&flow)?;
                    } else {
                        crate::read_work::retire((source, Arc::clone(&permit)));
                    }
                    return Ok(Ok(page));
                }
            }
        }
    }

    async fn prepare_conversation(
        &self,
        request: RecentConversationRequest,
        permit: &Arc<SemaphorePermit<'static>>,
        control: &SourceCaptureControl,
        detail: Option<(
            atman_rt::TurnLease<AtmanUuid>,
            crate::flow_store::branches::TurnDetail,
        )>,
    ) -> io::Result<Result<Box<PreparedConversationSource>, ConversationCapacity>> {
        request.validate()?;
        let data = self.recorded_root()?;
        let control = control.clone();
        let limits = RecentConversationLimits::for_catalog();
        let budget = inspection_budget(limits);
        let prepared = read_step(permit, move || {
            let session = RuntimeStore::inspect_session(&data, request.flow.session_id.0)?;
            let mut pending = session.prepare_recent_conversation(request, limits, control)?;
            if let Some((lease, kind)) = detail {
                pending.observe_turn_detail(lease, kind)?;
            }
            Ok(Box::new(pending))
        })
        .await?;
        finish_preparation(prepared, permit, budget).await
    }
}

/// Drive a started or extended preparation to its source in bounded storage-worker steps.
async fn finish_preparation(
    mut pending: Box<crate::flow_store::branches::RecentConversationPreparation>,
    permit: &Arc<SemaphorePermit<'static>>,
    budget: InspectionBudget,
) -> io::Result<Result<Box<PreparedConversationSource>, ConversationCapacity>> {
    loop {
        let result = read_step(permit, move || {
            Ok(match pending.step_catalog(budget)? {
                ConversationPreparationStep::Loading(_) => ControlFlow::Continue(pending),
                ConversationPreparationStep::Capacity(value) => {
                    ControlFlow::Break(Err(restart_capacity(value)))
                }
                ConversationPreparationStep::Ready(source) => ControlFlow::Break(Ok(source)),
            })
        })
        .await?;
        match result {
            ControlFlow::Continue(next) => pending = next,
            ControlFlow::Break(result) => return Ok(result),
        }
    }
}

/// What a retained source offers a new read of the newest head.
enum Reuse {
    Current(Box<PreparedConversationSource>),
    Extend(Box<crate::flow_store::branches::RecentConversationPreparation>),
    Stale,
}

fn inspection_budget(limits: RecentConversationLimits) -> InspectionBudget {
    InspectionBudget {
        work_bytes: limits
            .source_record_bytes
            .saturating_mul(NonZeroUsize::new(2).unwrap()),
        max_batches: NonZeroUsize::new(128).unwrap(),
        max_record_bytes: limits.source_record_bytes,
    }
}

async fn read_step<T: Send + 'static>(
    permit: &Arc<SemaphorePermit<'static>>,
    operation: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    let permit = Arc::clone(permit);
    // Abandoned work and unread results retain admission until their worker-side retirement.
    let (result, _permit) = crate::read_work::capture(move || (operation(), permit))
        .await
        .map_err(io::Error::other)?;
    result
}

fn restart_capacity(mut value: ConversationCapacity) -> ConversationCapacity {
    value.restart_required = true;
    value
}
