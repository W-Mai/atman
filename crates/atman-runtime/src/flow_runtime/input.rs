//! Durable inbox pickup at a shared conversation boundary.

use std::io;

use super::FlowWorker;
use crate::event::AtmanUuid;
pub use crate::flow_store::inbox::context_message;
use crate::flow_store::inbox::{
    DeliveryMode, DeliveryRequest, InboxChange, InboxEditRequest, InboxPayload, InputContent,
};
use crate::flow_store::invalid;
use crate::tool::{HistorySegment, ToolCtx};
use crate::value::ValueJson;

impl FlowWorker {
    pub(crate) async fn observe_authored_input(
        &self,
        operator: crate::flow_store::local_operator::LocalOperator,
        request_id: uuid::Uuid,
        authored: crate::flow_store::inbox::AuthoredInputFingerprint,
    ) -> io::Result<Option<crate::flow_store::inbox::Acceptance>> {
        self.request(move |store| store.observe_authored_input(operator, request_id, authored))
            .await
    }

    pub(crate) async fn accept_authored_input(
        &self,
        operator: crate::flow_store::local_operator::LocalOperator,
        request: DeliveryRequest,
        authored: crate::flow_store::inbox::AuthoredInputFingerprint,
        correction_lease: Option<atman_rt::TurnLease<AtmanUuid>>,
        provider_routes: Option<std::sync::Arc<crate::provider::ProviderOverrides>>,
        authorize_new: impl FnOnce(&DeliveryRequest) -> io::Result<()> + Send + 'static,
    ) -> io::Result<crate::flow_store::inbox::Acceptance> {
        let resources = self.resources.clone();
        self.request(move |store| {
            if let Some(accepted) = store.observe_authored_input(operator, request.request_id, authored)? {
                return Ok(accepted);
            }
            if let Some(expected) = correction_lease
                && !matches!(store.state().state(), atman_rt::InstanceState::Open(atman_rt::InstanceActivity::Active(active))
                    if active.lease == expected && matches!(active.phase, atman_rt::TurnPhase::Running | atman_rt::TurnPhase::Waiting(_)))
            {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, crate::user_input::CourseCorrectionRejection::TurnChanged));
            }
            let accepted = store.accept_authored_with_provider_binding(operator, request, authored, provider_routes.is_some(), authorize_new)?;
            if let Some(routes) = provider_routes {
                resources.provider_routes.lock().unwrap().insert(accepted.message_id, routes);
            }
            Ok(accepted)
        })
        .await
    }

    /// Observe the next applicable intervention for the current lease. The caller still owns the safe point.
    pub(crate) async fn wait_for_model_intervention(
        &self,
        lease: atman_rt::TurnLease<AtmanUuid>,
    ) -> io::Result<Option<DeliveryMode>> {
        let mut commits = self.subscribe_commits();
        loop {
            commits.borrow_and_update();
            let expected = lease.clone();
            let (active, intervention) = self.request(move |store| {
                let active = matches!(store.state().state(), atman_rt::InstanceState::Open(atman_rt::InstanceActivity::Active(active))
                    if active.lease == expected && matches!(active.phase, atman_rt::TurnPhase::Running | atman_rt::TurnPhase::Waiting(_)));
                let mut intervention = None;
                if active && store.state().can_receive_at_boundary(&expected).map_err(invalid)? {
                    for input in store.pending_inputs_at_head() {
                        match input.request.delivery {
                            DeliveryMode::Redirect => { intervention = Some(DeliveryMode::Redirect); break; }
                            DeliveryMode::CourseCorrect => intervention = Some(DeliveryMode::CourseCorrect),
                            _ => {}
                        }
                    }
                }
                Ok((active, intervention))
            }).await?;
            if !active || intervention.is_some() {
                return Ok(intervention);
            }
            commits.changed().await.map_err(io::Error::other)?;
        }
    }

    /// Reconcile and admit authenticated local input in one original writer transaction.
    pub async fn accept_operator_input(
        &self,
        operator: crate::flow_store::local_operator::LocalOperator,
        request: DeliveryRequest,
        authorize_new: impl FnOnce(&DeliveryRequest) -> io::Result<()> + Send + 'static,
    ) -> io::Result<crate::flow_store::inbox::Acceptance> {
        let Some(scope) = request.scope.clone() else {
            return self
                .request(move |store| store.accept_operator_input(operator, request, authorize_new))
                .await;
        };
        let admission = self.resolve_message_scope(scope, None).await;
        let dependencies = admission.as_ref().ok().cloned().unwrap_or_default();
        self.request_scoped(dependencies, move |store, snapshot| {
            store.accept_operator_input(operator, request, |request| {
                authorize_new(request)?;
                admission?.check(snapshot)
            })
        })
        .await
    }

    /// Read retained input provenance in one owner snapshot without admitting work.
    pub async fn observe_operator_input(
        &self,
        operator: crate::flow_store::local_operator::LocalOperator,
        request_id: uuid::Uuid,
    ) -> io::Result<Option<crate::flow_store::input_observation::InputObservation>> {
        self.request(move |store| store.observe_operator_input(operator, request_id))
            .await
    }

    /// Edit pending human input through the storage owner without consuming it or changing execution gates.
    ///
    /// The caller authenticates the sender; authorization is checked inside the owner for new edits and retries. Promotion uses the admitted turn's explicit configuration. Actual model boundaries retain incompatible attachments until a capable call or a later turn receives them.
    pub async fn edit_input(
        &self,
        edit: InboxEditRequest,
        authorize: impl FnOnce(&InboxEditRequest) -> io::Result<()> + Send + 'static,
    ) -> io::Result<crate::flow_store::position::FlowPosition> {
        self.request(move |store| {
            authorize(&edit)?;
            edit_pending(store, edit)
        })
        .await
    }

    /// Transform and apply a narrow queue edit under the same writer and input boundary checks as native edits.
    pub async fn edit_operator_inbox(
        &self,
        operator: crate::flow_store::local_operator::LocalOperator,
        edit: crate::flow_store::inbox::OperatorInboxEdit,
    ) -> io::Result<crate::flow_store::position::FlowPosition> {
        self.edit_operator_inbox_with_authorization(operator, edit, |_| Ok(()))
            .await
    }

    /// Revalidate scoped access under the writer before building or returning an edit receipt.
    pub async fn edit_operator_inbox_with_authorization(
        &self,
        operator: crate::flow_store::local_operator::LocalOperator,
        edit: crate::flow_store::inbox::OperatorInboxEdit,
        authorize: impl FnOnce(&crate::flow_store::FlowRef) -> io::Result<()> + Send + 'static,
    ) -> io::Result<crate::flow_store::position::FlowPosition> {
        self.request(move |store| {
            authorize(store.state().address())?;
            let edit = store.operator_inbox_edit(operator, edit)?;
            edit_pending(store, edit)
        })
        .await
    }

    /// Commit compatible input before projecting it into the shared model context.
    ///
    /// The worker owns reservation, commit, and projection even if the caller disappears. Isolated invocation contexts never claim shared input.
    pub(crate) async fn receive_context(
        &self,
        lease: atman_rt::TurnLease<AtmanUuid>,
        context: ToolCtx,
        accepts_images: bool,
        compact_guard: tokio::sync::OwnedMutexGuard<()>,
    ) -> io::Result<tokio::sync::OwnedMutexGuard<()>> {
        self.receive_input(lease, context, accepts_images, false, compact_guard)
            .await
            .map(|(_, guard, _)| guard)
    }

    async fn receive_input(
        &self,
        lease: atman_rt::TurnLease<AtmanUuid>,
        mut context: ToolCtx,
        accepts_images: bool,
        notifications_only: bool,
        compact_guard: tokio::sync::OwnedMutexGuard<()>,
    ) -> io::Result<(
        usize,
        tokio::sync::OwnedMutexGuard<()>,
        super::task_scope::MessageScopes,
    )> {
        if matches!(context.history_segment, HistorySegment::Spawned) {
            return Ok((0, compact_guard, Default::default()));
        }
        if context.turn_id.as_ref() != Some(&lease.turn)
            || !context
                .session_runtime
                .as_ref()
                .is_some_and(|session| std::sync::Arc::ptr_eq(session, &self.context))
        {
            return Err(invalid("inbox pickup requires its admitted shared context"));
        }
        context.instance_publication = None;
        let inputs = self
            .resolve_message_scopes(self.pending_input_scopes().await?)
            .await;
        let retained = inputs.clone();
        self.request_scoped(inputs.dependencies.clone(), move |store, snapshot| {
            // Once queued, the owner retains the lock through commit and projection even if the waiter is cancelled.
            // A pause/finish may win the command race. Retain input rather than turn it into a failed invocation.
            if context.cancel.is_cancelled()
                || !store
                    .state()
                    .can_receive_at_boundary(&lease)
                    .map_err(invalid)?
            {
                return Ok((0, compact_guard, retained));
            }
            inputs.invalidate(store, snapshot)?;
            let Some(reserved) = store.reserve_context_input(&lease, |envelope| {
                inputs.eligible(snapshot, &envelope.request)
                    && compatible(
                        &envelope.request,
                        |key| {
                            context
                                .invocation_env
                                .get(key)
                                .and_then(|value| value.to_json().ok())
                        },
                        accepts_images,
                    )
                    && (!notifications_only
                        || crate::flow_store::subscription::is_watcher_notification(envelope))
            })?
            else {
                return Ok((0, compact_guard, retained));
            };
            let messages = reserved
                .message_ids()
                .iter()
                .map(|id| {
                    let entry = store
                        .inbox_entry(*id)?
                        .ok_or_else(|| invalid("reserved input disappeared"))?;
                    context_message(&entry.envelope, &lease.turn)
                })
                .collect::<io::Result<Vec<_>>>()?;
            let receipt = store.commit_input(&reserved, InputContent::Context { messages })?;
            let count = super::project_committed_input(store, &receipt, &context)?;
            Ok((count, compact_guard, retained))
        })
        .await
    }

    /// Explicit waiting and model-boundary pickup commit the same inbox inputs into the shared context.
    pub async fn wait_for_watchers(
        &self,
        lease: atman_rt::TurnLease<AtmanUuid>,
        context: ToolCtx,
        timeout: std::time::Duration,
    ) -> io::Result<usize> {
        if matches!(context.history_segment, HistorySegment::Spawned) {
            return Err(invalid(
                "isolated invocation cannot consume shared watcher input",
            ));
        }
        let mut changes = self.subscribe_commits();
        let mut remote_mesh_changes = crate::remote_host::remote_mesh_watcher_change_signal();
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if context.cancel.is_cancelled() {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "watcher wait cancelled",
                ));
            }
            changes.borrow_and_update();
            remote_mesh_changes.borrow_and_update();
            let compact_guard = tokio::select! {
                biased;
                _ = context.cancel.cancelled() => return Err(io::Error::new(io::ErrorKind::Interrupted, "watcher wait cancelled")),
                _ = tokio::time::sleep_until(deadline) => return Ok(0),
                guard = self.context.acquire_compact_lock_owned() => guard,
            };
            let (count, guard, mut input_scopes) = self
                .receive_input(lease.clone(), context.clone(), false, true, compact_guard)
                .await?;
            drop(guard);
            if count > 0 {
                return Ok(count);
            }
            let expected = lease.clone();
            let waiting = self.request(move |store| {
                if !matches!(store.state().state(), atman_rt::InstanceState::Open(atman_rt::InstanceActivity::Active(active)) if active.lease == expected && active.phase == atman_rt::TurnPhase::Running) { return Ok(false); }
                let has_remote_watch = store
                    .directory()
                    .and_then(|d| d.parent())
                    .and_then(|p| p.parent())
                    .is_some_and(|session_dir| {
                        crate::remote_host::has_active_remote_watchers(
                            session_dir,
                            store.descriptor().address.instance_id.0.0,
                        )
                    });
                Ok(store.process_watches().any(|record| record.status == crate::flow_store::process_watch::ProcessWatchStatus::Active)
                    || store.flow_subscriptions().any(|record| record.status == crate::flow_store::subscription::SubscriptionStatus::Active && record.subscription.purpose == crate::flow_store::subscription::SubscriptionPurpose::Watcher)
                    || store.pending_inputs().any(|input| input.is_watcher_notification)
                    || has_remote_watch)
            }).await?;
            if !waiting {
                return Ok(0);
            }
            tokio::select! {
                _ = context.cancel.cancelled() => return Err(io::Error::new(io::ErrorKind::Interrupted, "watcher wait cancelled")),
                _ = tokio::time::sleep_until(deadline) => return Ok(0),
                result = changes.changed() => { result.map_err(io::Error::other)?; }
                _ = input_scopes.changed() => {}
                result = remote_mesh_changes.changed() => {
                    if result.is_err() {
                        std::future::pending::<()>().await;
                    }
                }
            }
        }
    }
}

fn compatible(
    request: &DeliveryRequest,
    invocation: impl Fn(&str) -> Option<serde_json::Value>,
    accepts_images: bool,
) -> bool {
    match &request.payload {
        InboxPayload::Invocation { .. } | InboxPayload::Command { user: None, .. } => false,
        InboxPayload::UserSubmission {
            content,
            invocation: requested,
            ..
        }
        | InboxPayload::Command {
            user: Some(content),
            invocation: requested,
            ..
        } => {
            (content.images.is_empty() || accepts_images)
                && requested
                    .iter()
                    .all(|(key, value)| invocation(key).as_ref() == Some(value))
        }
        _ => true,
    }
}

fn edit_pending(
    store: &mut crate::flow_store::FlowStore,
    edit: InboxEditRequest,
) -> io::Result<crate::flow_store::position::FlowPosition> {
    if let Some(receipt) = store.input_edit_receipt(&edit)? {
        return Ok(receipt);
    }
    if let InboxChange::Replace {
        delivery: DeliveryMode::CourseCorrect,
        ..
    }
    | InboxChange::OperatorReplace {
        delivery: DeliveryMode::CourseCorrect,
        ..
    } = &edit.change
        && !store.pending_inputs_at_head().any(|input| {
            input.id == edit.message && input.request.delivery == DeliveryMode::CourseCorrect
        })
    {
        return Err(invalid(
            "course correction requires a newly authored intervention",
        ));
    }
    if let InboxChange::Replace {
        delivery: DeliveryMode::AtBoundary,
        ..
    }
    | InboxChange::OperatorReplace {
        delivery: DeliveryMode::AtBoundary,
        ..
    } = &edit.change
    {
        let entry = store
            .inbox_entry(edit.message)?
            .ok_or_else(|| invalid("inbox message is no longer pending"))?;
        if entry.envelope.request.delivery == DeliveryMode::NextTurn {
            let atman_rt::InstanceState::Open(atman_rt::InstanceActivity::Active(active)) =
                store.state().state()
            else {
                return Err(invalid(
                    "no active turn; input remains queued for the next turn",
                ));
            };
            if matches!(
                active.phase,
                atman_rt::TurnPhase::Finishing | atman_rt::TurnPhase::Cancelling
            ) {
                return Err(invalid(
                    "turn is finishing; input remains queued for the next turn",
                ));
            }
            let lease = active.lease.clone();
            let admitted = store
                .last_invocation_input()?
                .filter(|record| record.input.lease == lease)
                .ok_or_else(|| invalid("current invocation settings are unavailable"))?;
            let InputContent::InvocationInput { invocation, .. } = &admitted.input.content else {
                unreachable!("last invocation is an invocation input")
            };
            if !compatible(
                &entry.envelope.request,
                |key| invocation.get(key).cloned(),
                true,
            ) {
                return Err(invalid(
                    "input requires a separate turn with its invocation settings",
                ));
            }
        }
    }
    store.edit_input(edit, |_| Ok(()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow_store::process_watch::{
        ProcessMatch, ProcessReport, ProcessSignal, ProcessSource, ProcessWatch,
    };
    use crate::flow_store::{
        EntrySnapshot, FlowDescriptor, FlowInstanceId, FlowRef, FlowTransition, RuntimeStore,
        SessionDescriptor,
    };
    use crate::message::MessageOrigin;
    use crate::source_program::RevisionBundle;
    use atman_rt::{RunId, TurnId};
    use chrono::Utc;
    use futures::FutureExt;
    use std::time::Duration;
    use uuid::Uuid;

    #[tokio::test]
    async fn explicit_wait_respects_compaction_cancellation_and_execution_pause() {
        let dir = tempfile::tempdir().unwrap();
        let root = RuntimeStore::open(dir.path()).unwrap();
        let id = Uuid::new_v4();
        let mut session = root
            .create_session(SessionDescriptor {
                configuration: Default::default(),
                id,
                title: "Watcher boundary".into(),
                project: None,
            })
            .unwrap();
        let mut store = session
            .create_flow(FlowDescriptor {
                address: FlowRef {
                    session_id: id.into(),
                    instance_id: FlowInstanceId::now(),
                },
                creation_request: Uuid::new_v4(),
                created_by: None,
                content: EntrySnapshot {
                    name: "main".into(),
                    path: "main.at".into(),
                    bundle: RevisionBundle {
                        entry: "main.at".into(),
                        sources: [("main.at".into(), "flow main() { }".into())].into(),
                        edges: Default::default(),
                    },
                }
                .into(),
            })
            .unwrap();
        store
            .transition(store.state().revision(), FlowTransition::Activated)
            .unwrap();
        let worker = FlowWorker::start(store).await.unwrap();
        let lease = worker
            .request(|store| {
                let lease = store
                    .state()
                    .clone()
                    .begin_turn(TurnId::now(), RunId::now())
                    .unwrap();
                store.transition(
                    store.state().revision(),
                    FlowTransition::TurnStarted {
                        turn: lease.turn.clone(),
                        run: lease.run.clone(),
                    },
                )?;
                let source = ProcessSource::Bash {
                    incarnation: Uuid::new_v4(),
                    handle: "bg-boundary".into(),
                };
                let watch = ProcessWatch {
                    id: Uuid::new_v4(),
                    source: source.clone(),
                    pattern: "ready".into(),
                    once: true,
                    expires_at: None,
                };
                store.register_process_watch(watch.clone(), 0)?;
                store.observe_process(ProcessReport {
                    source,
                    position: 1,
                    observed_at: Utc::now(),
                    signal: ProcessSignal::Matches(vec![ProcessMatch {
                        watcher: watch.id,
                        text: "ready".into(),
                        row: None,
                        col: None,
                    }]),
                })?;
                Ok(lease)
            })
            .await
            .unwrap();
        let mut ctx = ToolCtx::new().with_session_runtime(worker.context().clone());
        ctx.turn_id = Some(lease.turn.clone());
        let compact = worker.context().acquire_compact_lock_owned().await;
        let wait = worker.wait_for_watchers(lease.clone(), ctx.clone(), Duration::from_secs(1));
        tokio::pin!(wait);
        assert!(wait.as_mut().now_or_never().is_none());
        ctx.cancel.cancel();
        assert_eq!(wait.await.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert_eq!(worker.snapshot().await.unwrap().pending.len(), 1);
        ctx.cancel = tokio_util::sync::CancellationToken::new();
        assert_eq!(
            worker
                .wait_for_watchers(lease.clone(), ctx.clone(), Duration::from_millis(20))
                .await
                .unwrap(),
            0
        );
        assert_eq!(worker.snapshot().await.unwrap().pending.len(), 1);
        drop(compact);
        let pause = Uuid::new_v4().into();
        worker
            .transition(
                worker.state().await.unwrap().revision(),
                FlowTransition::ExecutionPaused { key: pause },
            )
            .await
            .unwrap();
        assert_eq!(
            worker
                .wait_for_watchers(lease.clone(), ctx.clone(), Duration::from_millis(20))
                .await
                .unwrap(),
            0
        );
        assert_eq!(worker.snapshot().await.unwrap().pending.len(), 1);
        worker
            .transition(
                worker.state().await.unwrap().revision(),
                FlowTransition::ExecutionResumed { key: pause },
            )
            .await
            .unwrap();
        assert_eq!(
            worker
                .wait_for_watchers(lease.clone(), ctx.clone(), Duration::from_secs(1))
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            worker
                .wait_for_watchers(lease, ctx, Duration::from_secs(1))
                .await
                .unwrap(),
            0
        );
        assert!(worker.snapshot().await.unwrap().pending.is_empty());
        assert_eq!(
            worker
                .context()
                .messages_full()
                .iter()
                .filter(|message| message.origin == MessageOrigin::Watcher)
                .count(),
            1
        );
    }
}
