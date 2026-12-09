//! Authenticated preview observation without opening a Session or Flow.

use std::{
    hash::{DefaultHasher, Hash, Hasher},
    time::Duration,
};

use atman_proto::{
    JsonRpcError,
    preview::{
        FlowPreviewCompletion, FlowPreviewEdition, FlowPreviewOutcome, FlowPreviewSnapshot,
        ReadFlowPreviewRequest, ReadFlowPreviewResponse, SessionPreviewActivity,
        SessionPreviewStatus,
    },
};
use atman_rt::{Interruption, TurnOutcome};
use atman_runtime::{
    flow_runtime::live::{CompactPreview, CompactPreviewReader, PreviewCompletion},
    session::FormPendingReader,
};
use serde_json::Value;
use tokio::sync::watch;
use uuid::Uuid;

use super::{SessionService, address, core_address, interactions, live, wire};
use crate::DaemonState;

const MAX_RESPONSE_BYTES: usize = 8 * 1024;
const OBSERVATION_WAIT: Duration = Duration::from_secs(8);
static OBSERVATION_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(32);

pub(super) async fn read(
    state: &DaemonState,
    request: ReadFlowPreviewRequest,
) -> Result<Value, JsonRpcError> {
    let flow = core_address(request.flow.clone());
    let shutdown = state.shutdown_signal();
    let source = (!shutdown.is_cancelled())
        .then(|| state.session_service.get())
        .flatten()
        .and_then(|service| {
            let status = SessionStatusObserver::new(state, service, flow.session_id.0);
            let session = service.host.session(flow.session_id.0).ok()?;
            let worker = session.loaded_flow(&flow.instance_id)?;
            let reader = worker.observe_compact_preview()?;
            Some((reader, status))
        });
    let observation = match source {
        None => None,
        Some((reader, status)) => {
            wait_for_preview(reader, status, request.known.as_ref(), &shutdown).await?
        }
    };
    let response = match observation {
        None => ReadFlowPreviewResponse::Unavailable { flow: request.flow },
        Some(snapshot) if request.known.as_ref() == Some(&snapshot.edition) => {
            ReadFlowPreviewResponse::Unchanged {
                flow: request.flow,
                edition: snapshot.edition,
            }
        }
        Some(snapshot) => ReadFlowPreviewResponse::Ready {
            snapshot: Box::new(snapshot),
        },
    };
    let result = serde_json::to_value(response).map_err(|_| encode_error())?;
    if serde_json::to_vec(&result)
        .map_err(|_| encode_error())?
        .len()
        > MAX_RESPONSE_BYTES
    {
        return Err(encode_error());
    }
    Ok(result)
}

async fn wait_for_preview(
    mut reader: CompactPreviewReader,
    mut status: SessionStatusObserver<'_>,
    known: Option<&FlowPreviewEdition>,
    shutdown: &tokio_util::sync::CancellationToken,
) -> Result<Option<FlowPreviewSnapshot>, JsonRpcError> {
    let observation = reader
        .snapshot()
        .map(|preview| project(preview, status.snapshot()));
    let unchanged = |value: &FlowPreviewSnapshot| known == Some(&value.edition);
    if !observation.as_ref().is_some_and(unchanged) {
        return Ok(observation);
    }
    drop(observation);
    let _slot = OBSERVATION_SLOTS
        .try_acquire()
        .map_err(|_| JsonRpcError::application("Flow preview observers are busy"))?;
    let timeout = tokio::time::sleep(OBSERVATION_WAIT);
    tokio::pin!(timeout);
    loop {
        let expired = tokio::select! {
            biased;
            _ = shutdown.cancelled() => return Ok(None),
            _ = &mut timeout => true,
            changed = reader.changed() => {
                if !changed {
                    return Ok(None);
                }
                false
            }
            alive = status.changed() => {
                if !alive {
                    return Ok(None);
                }
                false
            }
        };
        let observation = reader
            .snapshot()
            .map(|preview| project(preview, status.snapshot()));
        if expired || !observation.as_ref().is_some_and(unchanged) {
            return Ok(observation);
        }
    }
}

struct FlowStatusReader {
    preview: CompactPreviewReader,
    forms: Vec<FormPendingReader>,
    running: bool,
    completion: Option<PreviewCompletion>,
}

/// Directory notifications discover newly opened siblings. Only compact readers survive a wait.
struct SessionStatusObserver<'a> {
    state: &'a DaemonState,
    service: &'a SessionService,
    session: Uuid,
    directory: watch::Receiver<()>,
    flows: Vec<FlowStatusReader>,
}

impl<'a> SessionStatusObserver<'a> {
    fn new(state: &'a DaemonState, service: &'a SessionService, session: Uuid) -> Self {
        let mut observer = Self {
            state,
            service,
            session,
            directory: service.host.subscribe_changes(),
            flows: Vec::new(),
        };
        observer.refresh();
        observer
    }

    fn refresh(&mut self) {
        self.directory.borrow_and_update();
        self.flows = self
            .service
            .host
            .session(self.session)
            .into_iter()
            .flat_map(|session| session.loaded_flows())
            .filter_map(|worker| {
                let preview = worker.observe_compact_preview()?;
                let context = worker.context();
                let inbox = context.deferred_form_inbox();
                let forms = interactions::registries(self.state, self.service, context.forms())
                    .into_iter()
                    .map(|registry| registry.observe_pending(inbox.clone()))
                    .collect();
                Some(FlowStatusReader {
                    preview,
                    forms,
                    running: false,
                    completion: None,
                })
            })
            .collect();
    }

    fn snapshot(&mut self) -> SessionPreviewStatus {
        let mut waiting = false;
        let mut running = false;
        let completions = self.flows.iter_mut().filter_map(|flow| {
            (flow.running, flow.completion) = flow.preview.lifecycle()?;
            for form in &mut flow.forms {
                waiting |= form.has_pending();
            }
            running |= flow.running;
            flow.completion.as_ref()
        });
        let completion = completions.max_by_key(|completion| {
            (
                completion.finished_at,
                completion.lease.run.0.0,
                completion.lease.epoch,
            )
        });
        let finished_at_micros =
            completion.map(|completion| completion.finished_at.timestamp_micros());
        let completion = completion.cloned().map(wire_completion);
        let activity = if waiting {
            SessionPreviewActivity::Waiting
        } else if running {
            SessionPreviewActivity::Running
        } else {
            SessionPreviewActivity::Idle
        };
        SessionPreviewStatus {
            activity,
            running: Some(running),
            completion,
            finished_at_micros,
        }
    }

    async fn changed(&mut self) -> bool {
        let refresh = {
            let has_flows = !self.flows.is_empty();
            let flows = self.flows.iter_mut().map(|flow| Box::pin(async move {
                tokio::select! {
                    alive = flow.preview.lifecycle_changed(flow.running, flow.completion.as_ref()) => !alive,
                    _ = futures::future::select_all(flow.forms.iter_mut().map(|form| Box::pin(form.changed()))) => false,
                }
            }));
            tokio::select! {
                update = self.directory.changed() => {
                    let Ok(()) = update else {
                        return false;
                    };
                    true
                }
                (retired, _, _) = futures::future::select_all(flows), if has_flows => retired,
            }
        };
        if refresh {
            self.refresh();
        }
        true
    }
}

fn project(value: CompactPreview, session_status: SessionPreviewStatus) -> FlowPreviewSnapshot {
    let mut revision = DefaultHasher::new();
    value.revision.hash(&mut revision);
    session_status.activity.hash(&mut revision);
    session_status.running.hash(&mut revision);
    session_status.finished_at_micros.hash(&mut revision);
    if let Some(completion) = &session_status.completion {
        completion.lease.turn.hash(&mut revision);
        completion.lease.run.hash(&mut revision);
        completion.lease.epoch.hash(&mut revision);
        completion.outcome.hash(&mut revision);
    }
    let edition = FlowPreviewEdition {
        host_generation: value.host_generation,
        worker_incarnation: value.worker_incarnation,
        // This is an opaque equality token. Keep it exact through JSON number consumers.
        revision: revision.finish() & ((1 << 53) - 1),
    };
    let snapshot = value.snapshot;
    FlowPreviewSnapshot {
        flow: address(&snapshot.flow),
        edition,
        head: wire::head(&value.head),
        text: snapshot.text,
        active: snapshot.active.map(live::turn),
        completion: snapshot.completion.map(wire_completion),
        session_status: Some(session_status),
    }
}

fn wire_completion(completion: PreviewCompletion) -> FlowPreviewCompletion {
    FlowPreviewCompletion {
        lease: live::turn(completion.lease),
        outcome: match completion.outcome {
            TurnOutcome::Completed => FlowPreviewOutcome::Completed,
            TurnOutcome::Interrupted(Interruption::Cancelled) => FlowPreviewOutcome::Cancelled,
            TurnOutcome::Interrupted(Interruption::Failed) => FlowPreviewOutcome::Failed,
            TurnOutcome::Interrupted(Interruption::HostLost) => FlowPreviewOutcome::HostLost,
        },
    }
}

fn encode_error() -> JsonRpcError {
    JsonRpcError::internal("Flow preview could not be encoded within its limits")
}
