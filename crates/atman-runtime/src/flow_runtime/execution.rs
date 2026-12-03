//! Host-owned execution of durably admitted instance turns.

use std::{collections::BTreeMap, future::Future, io, num::NonZeroUsize};

use atman_rt::{InstanceActivity, InstanceState, RunId, TurnId, TurnLease, TurnOutcome, TurnPhase};
use futures::FutureExt;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::FlowWorker;
use crate::error::RuntimeError;
use crate::event::AtmanUuid;
use crate::flow_authority::EffectiveAuthority;
use crate::flow_store::inbox::InputContent;
use crate::flow_store::position::FlowPosition;
use crate::flow_store::{
    completion::{CommittedCompletion, InvocationResult},
    invalid,
};
use crate::message::Message;
use crate::{Executor, InstanceInvocation, RootInvocation, Value, ValueJson};

/// Host-prepared entry input and explicit authority; scheduling does not infer agent policy.
pub struct TurnRequest {
    pub turn: TurnId<AtmanUuid>,
    pub run: RunId<AtmanUuid>,
    /// The exact ordered pending envelope IDs selected by the host.
    pub messages: Vec<Uuid>,
    pub arguments: BTreeMap<String, serde_json::Value>,
    pub invocation: BTreeMap<String, serde_json::Value>,
    pub context: Vec<Message>,
    pub authority: EffectiveAuthority,
    /// Cooperative scheduling only; this does not impose an operation limit.
    pub yield_interval: NonZeroUsize,
}

pub struct TurnCompletion {
    pub lease: TurnLease<AtmanUuid>,
    pub outcome: TurnOutcome,
    pub result: Result<Value, RuntimeError>,
    pub receipt: FlowPosition,
}

/// Dropping this observation handle does not cancel execution or its terminal commit.
pub struct TurnTicket {
    pub lease: TurnLease<AtmanUuid>,
    completed: oneshot::Receiver<io::Result<TurnCompletion>>,
}

impl TurnTicket {
    pub async fn wait(self) -> io::Result<TurnCompletion> {
        self.completed.await.map_err(|_| {
            io::Error::other("instance execution stopped without a terminal acknowledgement")
        })?
    }
}

impl FlowWorker {
    /// Fence inbox pickup after entry return, retaining the lease for owned cleanup.
    pub(crate) async fn begin_finishing(&self, lease: TurnLease<AtmanUuid>) -> io::Result<bool> {
        self.request(move |store| {
            match store.state().state() {
                InstanceState::Open(InstanceActivity::Active(active)) if active.lease == lease => {
                    if active.phase == TurnPhase::Cancelling {
                        return Ok(false);
                    }
                }
                InstanceState::Closing {
                    active: Some(active),
                } if active.lease == lease => {
                    return Ok(false);
                }
                _ => return Err(invalid("entry no longer owns the turn lease")),
            }
            store.transition(
                store.state().revision(),
                crate::flow_store::FlowTransition::PhaseChanged {
                    lease,
                    phase: TurnPhase::Finishing,
                },
            )?;
            Ok(true)
        })
        .await
    }

    /// Read a recorded entry result without rerunning the entry or publishing an answer.
    pub async fn completion(
        &self,
        turn: Option<crate::event::TurnId>,
    ) -> io::Result<Option<CommittedCompletion>> {
        self.request(move |store| Ok(store.completion(turn.as_ref()).cloned()))
            .await
    }

    /// Compile the recorded entry, atomically admit actual input, and start an owned execution task.
    pub async fn start_turn(
        &self,
        executor: Executor,
        request: TurnRequest,
    ) -> io::Result<TurnTicket> {
        self.admit_turn(executor, request, None)
            .await?
            .ok_or_else(|| invalid("unconditional admission did not return a ticket"))
    }

    /// Admit a host-prepared batch only if its scheduling snapshot is still current.
    pub(super) async fn admit_turn(
        &self,
        executor: Executor,
        request: TurnRequest,
        expected: Option<FlowPosition>,
    ) -> io::Result<Option<TurnTicket>> {
        let worker = self.clone();
        let runtime = tokio::runtime::Handle::current();
        let scope = self.scope_admission().await?;
        let inputs = self
            .resolve_message_scopes(self.pending_input_scopes().await?)
            .await;
        let mut dependencies = inputs.dependencies.clone();
        dependencies.extend(&scope);
        self.request_scoped(dependencies, move |store, snapshot| {
            scope.validate_member(store)?;
            scope.check(snapshot)?;
            if worker.is_stopping() {
                return if expected.is_some() {
                    Ok(None)
                } else {
                    Err(invalid("instance host is stopping"))
                };
            }
            if expected
                .as_ref()
                .is_some_and(|cursor| cursor != store.cursor())
            {
                return Ok(None);
            }
            if request.messages.is_empty() {
                return Err(invalid("a turn requires selected pending input"));
            }
            let selected: std::collections::HashSet<_> = request.messages.iter().copied().collect();
            let mut count = 0;
            let mut eligible = true;
            let mut provider_bound = None;
            for input in store
                .pending_inputs()
                .filter(|input| selected.contains(&input.id))
            {
                count += 1;
                eligible &= inputs.eligible_scope(snapshot, input.request.scope.as_ref());
                if input.request.provider_bound {
                    provider_bound = Some(input.id);
                }
            }
            if count != request.messages.len() {
                return Err(invalid(
                    "selected input contains missing or duplicate message IDs",
                ));
            }
            if provider_bound.is_some() && count != 1 {
                return Err(invalid("provider-bound input requires its own turn"));
            }
            inputs.invalidate(store, snapshot)?;
            if !eligible {
                return if expected.is_some() {
                    Ok(None)
                } else {
                    Err(invalid(
                        "selected input is unavailable or its task scope is inactive",
                    ))
                };
            }
            let workspace = if let Some(workspace) = store.workspace_request() {
                workspace.validate_live(store.state().address())?;
                if request.authority.workspace_root.as_ref() != Some(&workspace.binding.path) {
                    return Err(invalid(
                        "execution authority does not match its workspace resource",
                    ));
                }
                Some(workspace.binding.clone())
            } else {
                None
            };
            worker.context().bind_executor(&executor).map_err(invalid)?;
            let selected_command = store.command_for_input(&request.messages)?;
            let command = selected_command.as_ref().map(|(id, _)| *id);
            let entry = selected_command
                .as_ref()
                .map_or_else(|| store.descriptor().entry(), |(_, entry)| Ok(entry))?;
            let program = crate::source_program::load_program_from_bundle(
                &entry.bundle,
                &entry.path,
                &store.source_roots(),
            )
            .map_err(invalid)?;
            let flow_name = entry.name.clone();
            let entry = program
                .entry_flow(&flow_name)
                .and_then(|id| program.flow(&id))
                .ok_or_else(|| invalid("recorded entry is unavailable"))?;
            let reserved = store
                .reserve_invocation_input(request.turn, request.run, |envelope| {
                    selected.contains(&envelope.id)
                })?
                .ok_or_else(|| invalid("selected input is not available"))?;
            if reserved.message_ids() != request.messages.as_slice() {
                return Err(invalid("selected input order or ownership changed"));
            }
            let lease = reserved.lease().clone();
            let args = request
                .arguments
                .iter()
                .map(|(key, value)| {
                    let decoded = match entry
                        .params
                        .iter()
                        .find(|parameter| &parameter.name.name == key)
                    {
                        Some(parameter) => {
                            super::entry::decode_argument(value.clone(), &parameter.ty)
                        }
                        None => Value::from_json(value.clone()),
                    };
                    (key.clone(), decoded)
                })
                .collect();
            let env = crate::InvocationEnv::from_values(
                request
                    .invocation
                    .iter()
                    .map(|(key, value)| (key.clone(), Value::from_json(value.clone()))),
            );
            let binding =
                InstanceInvocation::new(lease.clone(), request.authority, CancellationToken::new())
                    .with_workspace(workspace)
                    .with_session_start(
                        store.last_invocation_ref().is_none()
                            && store.launch_record().is_some_and(|record| {
                                record
                                    .input
                                    .execution
                                    .as_ref()
                                    .is_some_and(|binding| binding.session_start)
                            }),
                    )
                    .with_vm_options(
                        atman_rt::VmRunOptions::measure()
                            .with_yield_interval(request.yield_interval),
                    )
                    .with_storage(worker.clone())
                    .map_err(invalid)?;
            let receipt = store.commit_input(
                &reserved,
                InputContent::InvocationInput {
                    command,
                    arguments: request.arguments,
                    invocation: request.invocation,
                    messages: request.context,
                },
            )?;
            let context = worker.context();
            let ctx = crate::tool::ToolCtx::new().with_session_runtime(context);
            super::project_committed_input(store, &receipt, &ctx)?;
            let provider_routes = provider_bound.and_then(|id| {
                worker.resources.provider_routes.lock().unwrap().remove(&id)
            });
            let (completed, observed) = oneshot::channel();
            let owned_lease = lease.clone();
            let execution_owner = worker.resources.executions.token();
            runtime.spawn(async move {
                let _execution_owner = execution_owner;
                let result = std::panic::AssertUnwindSafe(async move {
                    let mut executor = executor;
                    if let Some(routes) = provider_routes {
                        executor.providers = executor.providers.with_connection_overrides(routes);
                    } else if provider_bound.is_some() {
                        return Err(RuntimeError::ToolFailed(
                            "The accepted editor provider configuration is unavailable. Reconfigure it and resubmit the prompt.".into(),
                        ));
                    }
                    executor.run_linked_with_invocation(
                        &program,
                        &flow_name,
                        args,
                        RootInvocation {
                            instance: Some(binding),
                            env,
                            ..Default::default()
                        },
                    ).await
                })
                .catch_unwind()
                .await
                .unwrap_or_else(|_| {
                    Err(RuntimeError::ToolFailed(
                        "instance execution panicked".into(),
                    ))
                });
                let end = worker
                    .request(move |store| {
                        let (record, result) = match store
                            .finish_turn(owned_lease.clone(), InvocationResult::capture(&result))
                        {
                            Ok(record) => (record, result),
                            Err(error)
                                if crate::flow_store::transient::is_capacity_error(&error) =>
                            {
                                let failure = RuntimeError::ToolFailed(error.to_string());
                                let record = store.finish_turn(
                                    owned_lease.clone(),
                                    InvocationResult::Failed(failure.clone()),
                                )?;
                                (record, Err(failure))
                            }
                            Err(error) => return Err(error),
                        };
                        Ok(TurnCompletion {
                            lease: owned_lease,
                            outcome: record.completion.outcome,
                            result,
                            receipt: record.receipt,
                        })
                    })
                    .await;
                let _ = completed.send(end);
            });
            Ok(Some(TurnTicket {
                lease,
                completed: observed,
            }))
        })
        .await
    }
}

impl FlowWorker {
    /// Stop admission under the writer, unwind active execution, then relinquish storage.
    pub(super) async fn stop_execution(self) -> io::Result<()> {
        let stopping = self.stopping.clone();
        let resources = self.resources.clone();
        let admission = self
            .request(move |store| {
                stopping.store(true, std::sync::atomic::Ordering::Release);
                let result = if let InstanceState::Open(InstanceActivity::Active(active)) =
                    store.state().state()
                    && active.phase != TurnPhase::Cancelling
                {
                    store
                        .transition(
                            store.state().revision(),
                            crate::flow_store::FlowTransition::PhaseChanged {
                                lease: active.lease.clone(),
                                phase: TurnPhase::Cancelling,
                            },
                        )
                        .map(drop)
                } else {
                    Ok(())
                };
                // Close admission in the same owner that hands out execution tokens.
                resources.close();
                result
            })
            .await;
        // Physical cancellation and ownership release cannot depend on a journal write.
        self.resources.close();
        self.resources.executions.wait().await;
        let cleanup = async {
            admission?;
            match self.state().await?.state() {
                InstanceState::Open(InstanceActivity::Active(_))
                | InstanceState::Closing { active: Some(_) } => Err(io::Error::other(
                    "execution stopped without a durable completion",
                )),
                InstanceState::Closing { active: None } => self.finish_close().await,
                _ => Ok(()),
            }
        }
        .await;
        // A failed terminal commit or workspace release must not retain the writer.
        let stopped = self.shutdown().await.map(drop);
        cleanup.and(stopped)
    }
}

/// Pause polling at suspension boundaries while preserving the actual executor future.
///
/// Host-selected VM cooperative yields also make CPU-only code reach these boundaries. Cancellation always permits polling so the executor can unwind its invocation resources.
pub(crate) async fn drive<T>(
    worker: &FlowWorker,
    lease: &TurnLease<AtmanUuid>,
    cancellation: &CancellationToken,
    execution: impl Future<Output = T>,
) -> Result<T, RuntimeError> {
    let mut state = worker.subscribe_state();
    tokio::pin!(execution);
    loop {
        if worker.resources.lifetime.is_cancelled() {
            cancellation.cancel();
        }
        let paused = {
            let snapshot = state.borrow_and_update();
            match snapshot.state() {
                InstanceState::Open(InstanceActivity::Active(active)) if &active.lease == lease => {
                    if active.phase == TurnPhase::Cancelling {
                        cancellation.cancel();
                    }
                    Some(!snapshot.pauses().is_empty() && active.phase != TurnPhase::Finishing)
                }
                InstanceState::Closing {
                    active: Some(active),
                } if &active.lease == lease => {
                    cancellation.cancel();
                    Some(false)
                }
                _ => None,
            }
        };
        let Some(paused) = paused else {
            cancellation.cancel();
            let _ = execution.await;
            return Err(RuntimeError::Cancelled(
                "instance turn lease is no longer active".into(),
            ));
        };
        if cancellation.is_cancelled() {
            return Ok(execution.await);
        }
        tokio::select! {
            biased;
            changed = state.changed() => {
                if changed.is_err() {
                    cancellation.cancel();
                    return Ok(execution.await);
                }
            }
            _ = cancellation.cancelled() => return Ok(execution.await),
            _ = worker.resources.lifetime.cancelled() => {
                cancellation.cancel();
                return Ok(execution.await);
            },
            output = std::future::poll_fn(|cx| {
                if worker.trace.poll_capacity(cx).is_pending() {
                    return std::task::Poll::Pending;
                }
                execution.as_mut().poll(cx)
            }), if !paused => return Ok(output),
        }
    }
}
