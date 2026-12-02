//! Attach editor requests to an original child Flow and its announced ACP address.

use std::{collections::HashSet, future::Future, sync::Arc};

use agent_client_protocol::Error;
use atman_rt::{FlowInstance, InstanceActivity, InstanceState, RunId, instance::TurnPhase};
use atman_runtime::{
    event::AtmanUuid, flow_runtime::FlowWorker, flow_store::local_operator::LocalOperator,
};
use futures::future::BoxFuture;
use serde_json::{Map, Value};
use tokio::sync::watch;
use tokio_util::{sync::CancellationToken, task::AbortOnDropHandle};

use super::{
    foreground::Foreground,
    interactions::{ApprovalChoice, Approvals, Forms, PendingApproval},
};

type ApprovalReply = Result<(PendingApproval, ApprovalChoice), Error>;
type FormReply = Result<Option<Map<String, Value>>, Error>;
type FormRequest = dyn Fn(String, Value) -> BoxFuture<'static, FormReply> + Send + Sync;

pub(super) struct ChildRequests {
    approve:
        Box<dyn Fn(String, PendingApproval) -> BoxFuture<'static, ApprovalReply> + Send + Sync>,
    form: Option<Box<FormRequest>>,
}

impl ChildRequests {
    pub(super) fn new<A, F>(
        forms_enabled: bool,
        approve: impl Fn(String, PendingApproval) -> A + Send + Sync + 'static,
        form: impl Fn(String, Value) -> F + Send + Sync + 'static,
    ) -> Self
    where
        A: Future<Output = ApprovalReply> + Send + 'static,
        F: Future<Output = FormReply> + Send + 'static,
    {
        Self {
            approve: Box::new(move |id, approval| Box::pin(approve(id, approval))),
            form: if forms_enabled {
                Some(Box::new(move |id, schema| Box::pin(form(id, schema))))
            } else {
                None
            },
        }
    }

    pub(super) fn watch(
        worker: FlowWorker,
        id: String,
        mut configuration: watch::Receiver<Option<Arc<Self>>>,
        announced: CancellationToken,
        lifetime: CancellationToken,
        foreground: Arc<Foreground>,
    ) -> AbortOnDropHandle<()> {
        // Register as soon as the native child is attached. Native queues keep their own
        // target and identity, while editor requests wait until the destination is addressable.
        let approvals = Approvals::new(&worker, LocalOperator::NATIVE.id());
        let forms = Forms::new(&worker);
        AbortOnDropHandle::new(tokio::spawn(async move {
            let Some(requests) = (tokio::select! {
                biased;
                _ = lifetime.cancelled() => None,
                configuration = configuration.wait_for(|value| value.is_some()) => {
                    configuration.ok().and_then(|value| value.clone())
                }
            }) else {
                return;
            };
            tokio::select! {
                biased;
                _ = lifetime.cancelled() => return,
                _ = announced.cancelled() => {},
            }
            let child = Child {
                id,
                worker,
                lifetime,
                foreground,
            };
            tokio::join!(
                child.approvals(approvals, &requests),
                child.forms(forms, &requests)
            );
        }))
    }
}

struct Child {
    id: String,
    worker: FlowWorker,
    lifetime: CancellationToken,
    foreground: Arc<Foreground>,
}

impl Child {
    async fn approvals(&self, mut approvals: Approvals, requests: &ChildRequests) {
        let mut shown = HashSet::new();
        loop {
            if self.lifetime.is_cancelled() {
                return;
            }
            let pending = match approvals.pending() {
                Ok(pending) => pending,
                Err(error) => {
                    eprintln!("Atman ACP child approval observation stopped: {error}");
                    return;
                }
            };
            shown.retain(|key| {
                pending
                    .iter()
                    .any(|row| key == &(row.request_id.clone(), row.revision))
            });
            if let Some(approval) = pending
                .into_iter()
                .find(|row| shown.insert((row.request_id.clone(), row.revision)))
            {
                let run = approval.run.clone();
                let request_id = approval.request_id.clone();
                let revision = approval.revision;
                let mut scope = RequestScope::new(&self.worker, &run);
                let _interaction = scope.run.as_ref().map(|run| {
                    self.foreground
                        .interaction(run.clone(), self.lifetime.clone())
                });
                let result = tokio::select! {
                    biased;
                    _ = self.lifetime.cancelled() => return,
                    _ = scope.expired() => continue,
                    result = (requests.approve)(self.id.clone(), approval) => result,
                };
                if self.lifetime.is_cancelled() || !scope.current() {
                    continue;
                }
                match result {
                    Ok((approval, choice)) => {
                        if let Err(error) = approvals.resolve(&approval, choice).await {
                            eprintln!("Atman ACP child approval changed: {error}");
                        }
                    }
                    Err(error) => {
                        eprintln!("Atman ACP child approval request ended: {error}");
                        let address = self.worker.address().clone();
                        let lifetime = self.lifetime.clone();
                        let cancelled = self
                            .worker
                            .cancel_run(run, move |target| {
                                if target == &address && !lifetime.is_cancelled() {
                                    Ok(())
                                } else {
                                    Err(std::io::Error::other("ACP child request was detached"))
                                }
                            })
                            .await;
                        // An inline tool request can name its own run rather than the
                        // instance invocation. Settle only that exact unresolved request.
                        if matches!(cancelled, Ok(None))
                            && !self.lifetime.is_cancelled()
                            && let Ok(pending) = approvals.pending()
                            && let Some(original) = pending.into_iter().find(|row| {
                                row.request_id == request_id && row.revision == revision
                            })
                        {
                            let _ = approvals
                                .resolve(&original, ApprovalChoice::RejectOnce)
                                .await;
                        }
                    }
                }
                continue;
            }
            tokio::select! {
                biased;
                _ = self.lifetime.cancelled() => return,
                changed = approvals.changed() => if !changed { return; },
            }
        }
    }

    async fn forms(&self, mut forms: Forms, requests: &ChildRequests) {
        let mut shown = HashSet::new();
        loop {
            if self.lifetime.is_cancelled() {
                return;
            }
            let pending = forms.pending();
            shown.retain(|id| pending.iter().any(|offer| &offer.form.form_id == id));
            if let Some(offer) = pending
                .into_iter()
                .find(|offer| shown.insert(offer.form.form_id.clone()))
            {
                let mut scope = RequestScope::new(&self.worker, &offer.form.run_id);
                let values = if let Some(ask) = &requests.form {
                    let _interaction = scope
                        .run
                        .as_ref()
                        .filter(|_| offer.blocks_foreground())
                        .map(|run| {
                            self.foreground
                                .interaction(run.clone(), self.lifetime.clone())
                        });
                    tokio::select! {
                        biased;
                        _ = self.lifetime.cancelled() => return,
                        _ = scope.expired(), if offer.blocks_foreground() => continue,
                        result = ask(self.id.clone(), forms.schema(&offer)) => match result {
                            Ok(values) => values,
                            Err(error) => {
                                eprintln!("Atman ACP child form request ended: {error}");
                                None
                            }
                        },
                    }
                } else {
                    None
                };
                if self.lifetime.is_cancelled() || (offer.blocks_foreground() && !scope.current()) {
                    continue;
                }
                if let Err(error) = forms.resolve(&offer, values.as_ref()).await {
                    eprintln!("Atman ACP child form changed: {error}");
                    let _ = forms.resolve(&offer, None).await;
                }
                continue;
            }
            tokio::select! {
                biased;
                _ = self.lifetime.cancelled() => return,
                changed = forms.changed() => if !changed { return; },
            }
        }
    }
}

/// A foreground request only lives as long as the matching native invocation. A native
/// background or deferred request retains its original broker/registry authority instead.
struct RequestScope {
    state: watch::Receiver<FlowInstance<AtmanUuid>>,
    run: Option<RunId<AtmanUuid>>,
}

impl RequestScope {
    fn new(worker: &FlowWorker, run: &RunId<AtmanUuid>) -> Self {
        let state = worker.subscribe_state();
        let phase = phase(&state.borrow(), run);
        Self {
            state,
            run: phase.map(|_| run.clone()),
        }
    }

    fn current(&self) -> bool {
        self.run.as_ref().is_none_or(|run| {
            matches!(
                phase(&self.state.borrow(), run),
                Some(TurnPhase::Running | TurnPhase::Waiting(_))
            )
        })
    }

    async fn expired(&mut self) {
        let Some(run) = &self.run else {
            return std::future::pending().await;
        };
        let _result = self
            .state
            .wait_for(|state| {
                !matches!(
                    phase(state, run),
                    Some(TurnPhase::Running | TurnPhase::Waiting(_))
                )
            })
            .await;
    }
}

fn phase(state: &FlowInstance<AtmanUuid>, run: &RunId<AtmanUuid>) -> Option<TurnPhase> {
    let InstanceState::Open(InstanceActivity::Active(active)) = state.state() else {
        return None;
    };
    (&active.lease.run == run).then_some(active.phase)
}

#[cfg(test)]
mod tests {
    use super::*;
    use atman_rt::{FlowInstanceId, FlowRef, TurnId, TurnOutcome};

    #[tokio::test]
    async fn child_request_expires_instead_of_moving_to_next_run() {
        let mut native = FlowInstance::prepared(FlowRef {
            session_id: uuid::Uuid::now_v7().into(),
            instance_id: FlowInstanceId::now(),
        });
        native.activate().unwrap();
        let first = native.begin_turn(TurnId::now(), RunId::now()).unwrap();
        let (sender, state) = watch::channel(native.clone());
        let mut request = RequestScope {
            state,
            run: Some(first.run.clone()),
        };
        assert!(request.current());
        native.finish_turn(&first, TurnOutcome::Completed).unwrap();
        let second = native.begin_turn(TurnId::now(), RunId::now()).unwrap();
        assert_ne!(second.run, first.run);
        sender.send_replace(native);
        request.expired().await;
        assert!(!request.current());
    }
}
