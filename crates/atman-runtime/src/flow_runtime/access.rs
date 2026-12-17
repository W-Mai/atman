//! Invocation-bound peer operations with live capability checks.

use std::{
    io,
    sync::{Arc, RwLock},
};

use atman_rt::{FlowInstance, InstanceActivity, InstanceState, TurnLease, TurnPhase};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use uuid::Uuid;

use super::{host::RuntimeHost, send::SendAttempt};
use crate::event::AtmanUuid;
use crate::event_log::journal::CommitReceipt;
use crate::flow_store::access::{AccessTarget, FlowAction, SessionAccess};
use crate::flow_store::inbox::{DeliveryMode, DeliveryRequest, InboxPayload, SenderIdentity};
use crate::flow_store::position::FlowPosition;
use crate::flow_store::publication::PublishedMessage;
use crate::flow_store::subscription::{FlowEventFilter, FlowSubscription, SubscriptionRecord};
use crate::flow_store::{FlowInstanceId, FlowRef, FlowTransition, invalid};
use crate::message::Message;

pub use crate::flow_store::control::ControlAction as PeerControl;

macro_rules! peer_reply {
    ($client:expr, $operation:expr, State) => {
        if let Some(reply) = $client.peer_operation($operation).await? {
            return match reply {
                $crate::flow_runtime::peer::PeerReply::State { state } => Ok(state),
                _ => Err($crate::flow_runtime::peer::protocol(
                    "peer reply does not match the original operation",
                )),
            };
        }
    };
    ($client:expr, $operation:expr, $variant:ident) => {
        if let Some(reply) = $client.peer_operation($operation).await? {
            return match reply {
                $crate::flow_runtime::peer::PeerReply::$variant(value) => Ok(value),
                _ => Err($crate::flow_runtime::peer::protocol(
                    "peer reply does not match the original operation",
                )),
            };
        }
    };
}

#[path = "permission_access.rs"]
pub(super) mod permission_access;

/// An opaque host-issued identity for one admitted invocation, not a serializable model argument.
#[derive(Clone)]
pub struct FlowClient {
    pub(super) host: RuntimeHost,
    pub(super) lease: TurnLease<AtmanUuid>,
    pub(super) state: watch::Receiver<FlowInstance<AtmanUuid>>,
    pub(super) access: Arc<RwLock<SessionAccess>>,
    pub(super) identity: Arc<super::peer::InvocationIdentity>,
    cleanup_run: Option<crate::event::FlowRunId>,
}

/// One owner snapshot of externally registered watchers. Internal result routes are excluded.
pub struct OwnedWatchers {
    pub processes: Vec<crate::flow_store::process_watch::ProcessWatchRecord>,
    pub flows: Vec<SubscriptionRecord>,
}

/// Output patterns accept process or Flow sources; structured events require a Flow source.
pub enum WatchSelection {
    OutputPattern(String),
    Flow(FlowEventFilter),
}

/// A bounded catalog page. Execution states are sampled independently of catalog membership.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct InstancePage {
    pub instances: Vec<InstanceSummary>,
    pub next: Option<FlowInstanceId>,
    pub total: usize,
    pub catalog: CommitReceipt,
    #[serde(default)]
    pub default_flow: Option<FlowInstanceId>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct InstanceSummary {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub historical: bool,
    pub archived: bool,
    pub address: FlowRef,
    pub entry: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<FlowRef>,
    pub name: Option<String>,
    #[serde(with = "crate::flow_store::execution::optional_instance_wire")]
    pub state: Option<FlowInstance<AtmanUuid>>,
    /// A registered instance remains discoverable when its journal cannot be opened.
    pub unavailable: Option<String>,
    pub loaded: bool,
    pub trailing_bytes: Option<u64>,
    pub activity: Option<crate::flow_store::activity::RecordedActivity>,
    pub observation: Option<crate::flow_store::execution::ExecutionObservation>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct InstanceObservation {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub historical: bool,
    pub display_title: String,
    pub entry: String,
    // The directory filters parent identity before publishing it in InstanceSummary.
    #[serde(skip)]
    parent: Option<FlowRef>,
    #[serde(with = "crate::flow_store::execution::instance_wire")]
    pub state: FlowInstance<AtmanUuid>,
    pub loaded: bool,
    pub trailing_bytes: u64,
    pub activity: Option<crate::flow_store::activity::RecordedActivity>,
    pub preview: Option<String>,
    pub naming: crate::flow_store::name::NameSnapshot,
    pub observation: crate::flow_store::execution::ExecutionObservation,
    pub pending_inputs: usize,
}

impl InstanceObservation {
    /// Original creation relation from the authorized catalog sample.
    pub fn creation_parent(&self) -> Option<&FlowRef> {
        self.parent.as_ref()
    }

    pub(crate) fn live(store: &mut crate::flow_store::FlowStore) -> io::Result<Self> {
        Ok(Self {
            historical: matches!(
                store.descriptor().content,
                crate::flow_store::FlowContent::History(_)
            ),
            display_title: store.display_title(),
            entry: store.descriptor().content.title().to_owned(),
            parent: store.descriptor().created_by.clone(),
            state: store.state().clone(),
            loaded: true,
            trailing_bytes: 0,
            activity: store.activity().cloned(),
            preview: store.preview()?,
            naming: store.name().clone(),
            observation: store.execution_observation(),
            pending_inputs: store.pending_input_entries().count(),
        })
    }

    pub(crate) fn recorded(flow: crate::flow_store::FlowInspection) -> Self {
        Self {
            display_title: flow.display_title,
            historical: matches!(
                flow.descriptor.content,
                crate::flow_store::FlowContent::History(_)
            ),
            entry: flow.descriptor.content.title().to_owned(),
            parent: flow.descriptor.created_by,
            state: flow.state,
            loaded: false,
            trailing_bytes: flow.journal.trailing_bytes,
            activity: flow.activity,
            preview: flow.preview,
            naming: flow.name,
            observation: flow.execution,
            pending_inputs: flow.pending_inputs,
        }
    }
}

impl RuntimeHost {
    /// Bind only after authenticating the invocation in the trusted execution adapter.
    pub async fn bind_invocation(&self, lease: TurnLease<AtmanUuid>) -> io::Result<FlowClient> {
        let source = self.flow(&lease.flow).await?;
        FlowClient::bind(self.clone(), &source, lease)
    }
}

impl super::host::SessionHandle {
    /// Enumerate one bounded page without requiring an executing caller. The host authenticates callers; authorization is checked around each independently sampled instance.
    pub async fn instances(
        &self,
        before: Option<FlowInstanceId>,
        limit: usize,
        authorize: impl Fn(&FlowRef) -> io::Result<()>,
    ) -> io::Result<InstancePage> {
        instance_page(self.snapshot().await?, before, limit, authorize, |id| {
            self.describe_flow(id)
        })
        .await
    }
}

pub(crate) async fn instance_page<
    Fut: std::future::Future<Output = io::Result<InstanceObservation>>,
>(
    snapshot: super::host::SessionSnapshot,
    before: Option<FlowInstanceId>,
    limit: usize,
    authorize: impl Fn(&FlowRef) -> io::Result<()>,
    observe: impl Fn(FlowInstanceId) -> Fut,
) -> io::Result<InstancePage> {
    if !(1..=50).contains(&limit) {
        return Err(invalid("instance page limit must be between 1 and 50"));
    }
    let registrations = &snapshot.catalog.flows;
    let end = match before {
        Some(id) => registrations
            .iter()
            .position(|entry| entry.id == id)
            .ok_or_else(|| invalid("instance page cursor is not in this session"))?,
        None => registrations.len(),
    };
    let start = end.saturating_sub(limit);
    let mut instances = Vec::with_capacity(end - start);
    for registration in registrations[start..end].iter().rev() {
        let address = FlowRef {
            session_id: snapshot.catalog.descriptor.id.into(),
            instance_id: registration.id.clone(),
        };
        authorize(&address)?;
        let summary = observe(registration.id.clone()).await;
        let parent = summary.as_ref().ok().and_then(|view| {
            let parent = view.parent.as_ref()?;
            (parent.session_id == address.session_id
                && registrations.iter().any(|row| row.id == parent.instance_id)
                && authorize(parent).is_ok())
            .then(|| parent.clone())
        });
        // An expired caller must not turn a failed authorization into an unavailable row.
        authorize(&address)?;
        let historical = summary.as_ref().is_ok_and(|v| v.historical);
        let (entry, name, state, unavailable, loaded, trailing_bytes, activity, observation) =
            match summary {
                Ok(view) => (
                    Some(view.entry),
                    Some(view.display_title),
                    Some(view.state),
                    None,
                    view.loaded,
                    Some(view.trailing_bytes),
                    view.activity,
                    Some(view.observation),
                ),
                Err(error) => (
                    None,
                    None,
                    None,
                    Some(error.to_string()),
                    false,
                    None,
                    None,
                    None,
                ),
            };
        instances.push(InstanceSummary {
            historical,
            archived: snapshot.catalog.archived_flows.contains(&registration.id),
            address,
            entry,
            parent,
            name,
            state,
            unavailable,
            loaded,
            trailing_bytes,
            activity,
            observation,
        });
    }
    Ok(InstancePage {
        next: (start > 0).then(|| registrations[start].id.clone()),
        instances,
        total: registrations.len(),
        catalog: snapshot.cursor,
        default_flow: snapshot.catalog.default_flow,
    })
}

impl FlowClient {
    /// Resolve a persistent flow address relative to the invoking session.
    pub fn resolve_address(&self, handle: &str) -> io::Result<FlowRef> {
        let (session, instance) = match handle.split_once('/') {
            Some((session, instance)) => (Uuid::parse_str(session).map_err(invalid)?, instance),
            None => (self.source().session_id.0, handle),
        };
        Ok(FlowRef {
            session_id: session.into(),
            instance_id: FlowInstanceId::new(Uuid::parse_str(instance).map_err(invalid)?.into()),
        })
    }

    /// Register observation using the source's existing owner and durable subscription path.
    pub async fn watch(
        &self,
        id: Uuid,
        handle: String,
        selection: WatchSelection,
        once: bool,
        expires_at: Option<chrono::DateTime<chrono::Utc>>,
    ) -> io::Result<()> {
        self.authenticate()?;
        let worker = self.host.flow(self.source()).await?;
        if worker.resources.tasks().lookup_by_handle(&handle).is_some() {
            let WatchSelection::OutputPattern(pattern) = selection else {
                return Err(invalid("structured watch events require a Flow source"));
            };
            self.watch_process(id, handle, pattern, once, expires_at)
                .await?;
        } else {
            let filter = match selection {
                WatchSelection::OutputPattern(pattern) => FlowEventFilter::AnswerContains(pattern),
                WatchSelection::Flow(filter) => filter,
            };
            self.watch_events(FlowSubscription {
                id,
                source: self.resolve_address(&handle)?,
                filter,
                once,
                expires_at,
                purpose: crate::flow_store::subscription::SubscriptionPurpose::Watcher,
                reply: None,
            })
            .await?;
        }
        Ok(())
    }

    /// Observe an owned process through the instance resource owner. Registration survives the calling turn.
    pub async fn watch_process(
        &self,
        id: Uuid,
        handle: String,
        pattern: String,
        once: bool,
        expires_at: Option<chrono::DateTime<chrono::Utc>>,
    ) -> io::Result<crate::flow_store::process_watch::ProcessWatchRecord> {
        self.authenticate()?;
        let client = self.clone();
        self.host
            .flow(self.source())
            .await?
            .watch_process(id, handle, pattern, once, expires_at, move |_| {
                client.authenticate()
            })
            .await
    }

    pub async fn watchers(&self) -> io::Result<OwnedWatchers> {
        self.authenticate()?;
        let client = self.clone();
        self.host
            .flow(self.source())
            .await?
            .request(move |store| {
                client.authenticate()?;
                Ok(OwnedWatchers {
                    processes: store.process_watches().cloned().collect(),
                    flows: store
                        .flow_subscriptions()
                        .filter(|record| {
                            record.subscription.purpose
                                == crate::flow_store::subscription::SubscriptionPurpose::Watcher
                        })
                        .cloned()
                        .collect(),
                })
            })
            .await
    }

    pub async fn unwatch(&self, id: Uuid) -> io::Result<FlowPosition> {
        self.authenticate()?;
        let client = self.clone();
        let worker = self.host.flow(self.source()).await?;
        worker.unwatch(id, move |_| client.authenticate()).await
    }

    pub async fn read_planning(
        &self,
        target: FlowRef,
    ) -> io::Result<crate::flow_store::planning::PlanningSnapshot> {
        peer_reply!(
            self,
            super::peer::PeerOperation::Planning {
                target: target.clone()
            },
            Planning
        );
        self.authorize(&target, FlowAction::ReadContext)?;
        let client = self.clone();
        self.host
            .flow(&target)
            .await?
            .request(move |store| {
                client.authorize(store.state().address(), FlowAction::ReadContext)?;
                Ok(store.planning().clone())
            })
            .await
    }

    /// Tool actions edit only their own instance, under the admitted turn's live identity.
    pub async fn edit_planning(
        &self,
        request_id: Uuid,
        expected_revision: Option<u64>,
        edit: crate::flow_store::planning::PlanningEdit,
    ) -> io::Result<crate::flow_store::planning::CommittedPlanningUpdate> {
        self.authenticate_context()?;
        let client = self.clone();
        self.host
            .flow(self.source())
            .await?
            .edit_planning(
                crate::flow_store::planning::PlanningRequest {
                    id: request_id,
                    sender: SenderIdentity::Flow(self.source().clone()),
                    expected_revision,
                    edit,
                },
                move |_| client.authenticate_context(),
            )
            .await
    }

    /// Submit an entry policy's suggestion for this instance's next turn.
    pub async fn schedule_goal(
        &self,
        goal: crate::flow_store::goal::GoalVersion,
        text: String,
    ) -> io::Result<Option<crate::flow_store::inbox::Acceptance>> {
        self.authorize(self.source(), FlowAction::ManageGoal)?;
        let client = self.clone();
        self.host
            .flow(self.source())
            .await?
            .request(move |store| {
                store.schedule_goal(client.lease.clone(), goal, text, |_| {
                    client.authorize(client.source(), FlowAction::ManageGoal)
                })
            })
            .await
    }

    pub async fn read_goal(&self, target: FlowRef) -> io::Result<super::goal::GoalView> {
        peer_reply!(
            self,
            super::peer::PeerOperation::Goal {
                target: target.clone()
            },
            Goal
        );
        self.authorize_goal_read(&target)?;
        let client = self.clone();
        self.host
            .flow(&target)
            .await?
            .request(move |store| {
                client.authorize_goal_read(store.state().address())?;
                Ok(super::goal::GoalView {
                    history_head: store.history_head(),
                    goal: store.goal().cloned(),
                    execution: store.state().clone(),
                })
            })
            .await
    }

    fn authorize_goal_read(&self, target: &FlowRef) -> io::Result<()> {
        self.authorize(target, FlowAction::ReadContext)
            .or_else(|_| self.authorize(target, FlowAction::ManageGoal))
    }

    /// Actor identity comes from the authenticated invocation, not tool arguments.
    pub async fn edit_goal(
        &self,
        target: FlowRef,
        request_id: Uuid,
        expected: Option<crate::flow_store::goal::GoalVersion>,
        edit: crate::memory::goal::GoalEdit,
    ) -> io::Result<crate::flow_store::goal::CommittedGoalUpdate> {
        use crate::memory::goal::{GoalActor, GoalEdit};
        if matches!(&edit, GoalEdit::Pause { actor, .. } | GoalEdit::Resume { actor } if *actor != GoalActor::Agent)
        {
            return Err(denied("peer goal edits cannot impersonate another actor"));
        }
        if self.allows_scope(&AccessTarget::Flow(target.clone()), FlowAction::ManageGoal) {
            self.host.ensure_local_target_awake(&target).await;
        }
        peer_reply!(
            self,
            super::peer::PeerOperation::EditGoal {
                target: target.clone(),
                request: crate::flow_store::goal::GoalRequest {
                    expected_head: None,
                    start_turn: false,
                    id: request_id,
                    sender: SenderIdentity::Flow(self.source().clone()),
                    expected: expected.clone(),
                    edit: edit.clone()
                },
            },
            GoalEdited
        );
        self.authorize(&target, FlowAction::ManageGoal)?;
        let client = self.clone();
        let authorize_target = target.clone();
        self.host
            .flow(&target)
            .await?
            .edit_goal(
                crate::flow_store::goal::GoalRequest {
                    expected_head: None,
                    start_turn: false,
                    id: request_id,
                    sender: SenderIdentity::Flow(self.source().clone()),
                    expected,
                    edit,
                },
                move |_| client.authorize(&authorize_target, FlowAction::ManageGoal),
            )
            .await
    }

    /// Prepare continuation ownership before the corresponding subscription or request is published.
    pub async fn prepare_reply(
        &self,
        source: FlowRef,
        correlation: Uuid,
    ) -> io::Result<super::reply::ReplyWait> {
        if let Some(wait) = self.peer_prepare_reply(source.clone(), correlation).await? {
            return Ok(wait);
        }
        self.authorize(&source, FlowAction::Watch)?;
        let worker = self.host.flow(self.source()).await?;
        let waiter = crate::flow_store::waiter::ReplyWaiter {
            correlation,
            lease: self.lease.clone(),
            sender: SenderIdentity::Flow(source),
        };
        let waiting_worker = worker.clone();
        let client = self.clone();
        worker
            .request(move |store| {
                client.authenticate()?;
                let record = store.register_reply_waiter(waiter)?;
                if matches!(
                    record.status,
                    crate::flow_store::waiter::ReplyStatus::Cancelled { .. }
                ) {
                    return Err(invalid("reply wait was already cancelled"));
                }
                // The owner creates the guard only after registration succeeds. A rejected request
                // cannot cancel another waiter; losing the acknowledgement drops this guard safely.
                Ok(super::reply::ReplyWait::new(waiting_worker, record.waiter))
            })
            .await
    }

    /// Read the creation catalog without resolving services or opening an instance.
    pub(crate) async fn creation_catalog(&self) -> io::Result<super::host::SessionSnapshot> {
        self.authorize(self.source(), FlowAction::ReadContext)?;
        let snapshot = self.source_session()?.snapshot().await?;
        self.authorize(self.source(), FlowAction::ReadContext)?;
        Ok(snapshot)
    }

    /// Resolve product spawn services under the observed catalog and caller's live admission.
    pub(crate) async fn spawn_executor(
        &self,
        catalog: &CommitReceipt,
        inherited: crate::Executor,
    ) -> io::Result<crate::Executor> {
        self.authorize(self.source(), FlowAction::Send)?;
        let session = self.source_session()?;
        let snapshot = self.creation_catalog().await?;
        if &snapshot.cursor != catalog {
            return Err(invalid(
                "session catalog changed; inspect flow.instances before spawning",
            ));
        }
        let project = snapshot.catalog.project;
        let executor = if inherited.tool_ctx.project() == project.as_ref() {
            inherited
        } else {
            session.executor_for(project.clone()).await?
        };
        executor
            .validate_session_binding(&snapshot.catalog.descriptor.configuration, project.as_ref())
            .map_err(invalid)?;
        self.authorize(self.source(), FlowAction::Send)?;
        Ok(executor)
    }

    /// Creation stays in the authenticated caller's Session and rechecks grants at effect boundaries.
    pub(crate) async fn spawn(
        &self,
        descriptor: crate::flow_store::FlowDescriptor,
        input: crate::flow_store::launch::LaunchInput,
        execution: super::launch::EntryExecution,
    ) -> io::Result<super::launch::LaunchedFlow> {
        self.authorize(self.source(), FlowAction::Send)?;
        if descriptor.address.session_id != self.source().session_id
            || descriptor.created_by.as_ref() != Some(self.source())
            || input.request.sender != SenderIdentity::Flow(self.source().clone())
            || input
                .result_route
                .as_ref()
                .is_some_and(|route| &route.recipient != self.source())
        {
            return Err(denied("spawn identity does not match its admitted caller"));
        }
        let client = self.clone();
        self.host
            .launch_entry_with_access(
                descriptor.clone(),
                input,
                execution,
                Some(crate::flow_store::access::FlowGrant {
                    id: descriptor.creation_request,
                    grantee: self.source().clone(),
                    target: AccessTarget::Flow(descriptor.address),
                    actions: [FlowAction::Control].into(),
                }),
                move |_, _| client.authorize(client.source(), FlowAction::Send),
            )
            .await
    }

    pub(super) fn bind(
        host: RuntimeHost,
        source: &super::FlowWorker,
        lease: TurnLease<AtmanUuid>,
    ) -> io::Result<Self> {
        let state = source.subscribe_state();
        if source.address() != &lease.flow
            || state.has_changed().is_err()
            || !matches!(state.borrow().state(), InstanceState::Open(InstanceActivity::Active(active)) if active.lease == lease)
        {
            return Err(denied("peer client requires an admitted instance turn"));
        }
        // Binding is identity, not operation admission. Pauses are checked when using the client.
        let access = host.session(lease.flow.session_id.0)?.access;
        let identity =
            host.invocation_registry()
                .bind(&host, lease.clone(), state.clone(), &access);
        Ok(Self {
            access,
            host,
            state,
            lease,
            identity,
            cleanup_run: None,
        })
    }

    pub(super) fn from_peer_identity(
        host: RuntimeHost,
        identity: Arc<super::peer::InvocationIdentity>,
    ) -> io::Result<Self> {
        let access = identity
            .access
            .upgrade()
            .ok_or_else(|| denied("source access owner is unavailable"))?;
        let client = Self {
            host,
            lease: identity.lease.clone(),
            state: identity.state.clone(),
            access,
            identity,
            cleanup_run: None,
        };
        client.source_session()?;
        Ok(client)
    }

    pub(super) fn peer_principal(&self) -> super::peer::InvocationPrincipal {
        self.identity.principal.clone()
    }

    pub fn source(&self) -> &FlowRef {
        &self.lease.flow
    }

    pub(crate) fn for_cleanup(mut self, run: crate::event::FlowRunId) -> Self {
        self.cleanup_run = Some(run);
        self
    }

    pub(super) fn authenticate(&self) -> io::Result<()> {
        self.authenticate_owner(None)?;
        if self.state.has_changed().is_err()
            || !self
                .state
                .borrow()
                .can_receive_at_boundary(&self.lease)
                .unwrap_or(false)
        {
            return Err(denied(
                "invocation is no longer admitted for peer operations",
            ));
        }
        Ok(())
    }

    fn authorize(&self, target: &FlowRef, action: FlowAction) -> io::Result<()> {
        if target == self.source()
            && matches!(
                action,
                FlowAction::ReadContext | FlowAction::ReadOutput | FlowAction::ManageGoal
            )
        {
            self.authenticate_context()?;
        } else {
            self.authenticate()?;
        }
        self.authorize_delivery(target, action)
    }
}

/// RAII drop guard holding an "Allow once" transient permit on the caller's `SessionAccess`.
pub struct TransientFlowPermit {
    id: Uuid,
    access: Arc<std::sync::RwLock<crate::flow_store::access::SessionAccess>>,
}

impl std::fmt::Debug for TransientFlowPermit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TransientFlowPermit")
            .field("id", &self.id)
            .finish()
    }
}

impl PartialEq for TransientFlowPermit {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for TransientFlowPermit {}

impl Drop for TransientFlowPermit {
    fn drop(&mut self) {
        if let Ok(mut access) = self.access.write() {
            access.remove_transient(self.id);
        }
    }
}

impl FlowClient {
    pub(crate) fn allows_scope(&self, target: &AccessTarget, action: FlowAction) -> bool {
        let Ok(session) = self.source_session() else {
            return false;
        };
        self.host
            .allows_scope(&session, self.source(), target, action)
    }

    pub(crate) fn allows_durable_scope(&self, target: &AccessTarget, action: FlowAction) -> bool {
        let Ok(session) = self.source_session() else {
            return false;
        };
        self.host
            .allows_durable_scope(&session, self.source(), target, action)
    }

    pub(crate) fn issue_transient_flow_permit(
        &self,
        target: AccessTarget,
        actions: std::collections::BTreeSet<FlowAction>,
    ) -> io::Result<TransientFlowPermit> {
        self.authenticate()?;
        let session = self.source_session()?;
        let id = Uuid::now_v7();
        let grant = crate::flow_store::access::FlowGrant {
            id,
            grantee: self.source().clone(),
            target,
            actions,
        };
        session.access.write().unwrap().insert_transient(id, grant);
        Ok(TransientFlowPermit {
            id,
            access: session.access.clone(),
        })
    }

    pub(crate) async fn commit_user_flow_grant(
        &self,
        target: AccessTarget,
        actions: std::collections::BTreeSet<FlowAction>,
    ) -> io::Result<Uuid> {
        self.authenticate()?;
        let session = self.source_session()?;
        let id = Uuid::now_v7();
        let grant = crate::flow_store::access::FlowGrant {
            id,
            grantee: self.source().clone(),
            target,
            actions,
        };
        for attempt in 0..3 {
            let expected = session.snapshot().await?.cursor;
            match session.grant_access(expected, grant.clone()).await {
                Ok(_) => return Ok(id),
                Err(error)
                    if attempt < 2
                        && error.kind() == io::ErrorKind::InvalidInput
                        && error.to_string().contains("cursor") =>
                {
                    continue;
                }
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::other(
            "could not commit session flow access grant",
        ))
    }

    /// Resolve the host data directory for inspecting persisted session stores on disk.
    pub(crate) fn resolve_data_dir(
        &self,
        data_dir_hint: Option<&std::path::Path>,
    ) -> Option<std::path::PathBuf> {
        self.host
            .storage_root(self.source().session_id.0)
            .or_else(|| {
                self.host
                    .session_catalog()
                    .data_dir()
                    .map(std::path::Path::to_path_buf)
            })
            .or_else(|| data_dir_hint.map(std::path::Path::to_path_buf))
            .or_else(|| crate::storage::data_dir().ok())
    }

    pub(crate) fn weak_host(&self) -> crate::flow_runtime::host::WeakRuntimeHost {
        self.host.downgrade()
    }

    pub(crate) fn runtime_host(&self) -> &crate::flow_runtime::host::RuntimeHost {
        &self.host
    }

    /// Best-effort synchronous peek of a Session's display title and project root for approval cards.
    pub(crate) fn peek_session_metadata(
        &self,
        session_id: Uuid,
        data_dir_hint: Option<&std::path::Path>,
    ) -> (Option<String>, Option<String>) {
        let live_title = self
            .host
            .session(session_id)
            .ok()
            .and_then(|session| session.subscribe_title().borrow().clone());
        let data_dir = self
            .host
            .storage_root(session_id)
            .or_else(|| self.resolve_data_dir(data_dir_hint));
        let Some(data_dir) = data_dir else {
            return (live_title, None);
        };
        let Ok(recorded) = crate::flow_store::RuntimeStore::inspect_session(&data_dir, session_id)
        else {
            return (live_title, None);
        };
        let title = live_title
            .or(Some(recorded.projection.descriptor.title))
            .filter(|t| !t.trim().is_empty());
        let root = recorded
            .projection
            .descriptor
            .project
            .map(|p| p.root().to_string_lossy().into_owned());
        (title, root)
    }

    /// Owned cleanup may settle its conversation and planning without admitting peer work.
    pub(super) fn authenticate_context(&self) -> io::Result<()> {
        if self.state.has_changed().is_ok()
            && matches!(self.state.borrow().state(), InstanceState::Open(InstanceActivity::Active(active)) if active.lease == self.lease && active.phase == atman_rt::TurnPhase::Finishing)
        {
            return self.authenticate_owner(self.cleanup_run.as_ref());
        }
        self.authenticate()
    }

    fn authenticate_owner(&self, cleanup: Option<&crate::event::FlowRunId>) -> io::Result<()> {
        let session = self.source_session()?;
        let worker = session
            .loaded_flow(&self.source().instance_id)
            .filter(|worker| !worker.is_stopped())
            .ok_or_else(|| denied("original invocation owner is unavailable"))?;
        let registry = &worker.context().flow_registry;
        let available = match cleanup {
            Some(run) => registry.lookup_run(run).is_some_and(|identity| {
                identity.instance.as_ref() == Some(self.source()) && identity.principal_available()
            }),
            None => registry
                .lookup_run(&crate::event::FlowRunId::new(self.lease.run.0))
                .is_none_or(|identity| identity.principal_available()),
        };
        if !available {
            return Err(denied(
                "original invocation no longer admits peer operations",
            ));
        }
        Ok(())
    }

    pub(super) fn authorize_delivery(
        &self,
        target: &FlowRef,
        action: FlowAction,
    ) -> io::Result<()> {
        let session = self.source_session()?;
        if self
            .host
            .allows_access(&session, &self.lease.flow, target, action)
        {
            Ok(())
        } else {
            Err(denied("flow action is outside the current access grants"))
        }
    }

    pub(super) fn source_session(&self) -> io::Result<super::host::SessionHandle> {
        let session = self.host.session(self.lease.flow.session_id.0)?;
        if session.is_stopped() || !Arc::ptr_eq(&session.access, &self.access) {
            return Err(denied("source access owner is unavailable or replaced"));
        }
        Ok(session)
    }

    fn discovers_session(&self, id: Uuid) -> io::Result<bool> {
        self.authenticate()?;
        Ok(self.host.allows_scope(
            &self.source_session()?,
            self.source(),
            &AccessTarget::Session(id),
            FlowAction::Discover,
        ))
    }

    /// Page authorized Session metadata, including detached catalogs. Only Session-wide discovery grants permit browsing a foreign container.
    pub async fn sessions(
        &self,
        before: Option<Uuid>,
        limit: usize,
    ) -> io::Result<super::catalog::SessionPage> {
        peer_reply!(
            self,
            super::peer::PeerOperation::Sessions { before, limit },
            Sessions
        );
        self.authenticate()?;
        let page = self
            .host
            .session_catalog()
            .page(before, limit, |id| self.discovers_session(id))
            .await?;
        self.authenticate()?;
        Ok(page)
    }

    pub async fn read_name(
        &self,
        target: FlowRef,
    ) -> io::Result<(String, crate::flow_store::name::NameSnapshot)> {
        if let Some(reply) = self
            .peer_operation(super::peer::PeerOperation::Name {
                target: target.clone(),
            })
            .await?
        {
            return match reply {
                super::peer::PeerReply::Name { title, snapshot } => Ok((title, snapshot)),
                _ => Err(super::peer::protocol("peer name reply kind differs")),
            };
        }
        self.authorize_name(&target, FlowAction::Discover)?;
        if self.host.session(target.session_id.0).is_ok() {
            let client = self.clone();
            self.host
                .flow(&target)
                .await?
                .request(move |store| {
                    client.authorize_name(store.state().address(), FlowAction::Discover)?;
                    Ok((store.display_title(), store.name().clone()))
                })
                .await
        } else {
            self.host
                .session_catalog()
                .read_name(&target, |address| {
                    self.authorize_name(address, FlowAction::Discover)
                })
                .await
        }
    }

    pub async fn update_name(
        &self,
        target: FlowRef,
        id: Uuid,
        expected_revision: Option<u64>,
        name: String,
        source: crate::flow_store::name::NameSource,
    ) -> io::Result<crate::flow_store::name::CommittedName> {
        if self.allows_scope(&AccessTarget::Flow(target.clone()), FlowAction::Rename) {
            self.host.ensure_local_target_awake(&target).await;
        }
        peer_reply!(
            self,
            super::peer::PeerOperation::Rename {
                target: target.clone(),
                request: crate::flow_store::name::NameRequest {
                    id,
                    sender: SenderIdentity::Flow(self.source().clone()),
                    expected_revision,
                    name: name.clone(),
                    source
                },
            },
            Renamed
        );
        self.authorize_name(&target, FlowAction::Rename)?;
        let client = self.clone();
        self.host
            .flow(&target)
            .await?
            .request(move |store| {
                client.authorize_name(store.state().address(), FlowAction::Rename)?;
                store.update_name(crate::flow_store::name::NameRequest {
                    id,
                    sender: SenderIdentity::Flow(client.source().clone()),
                    expected_revision,
                    name,
                    source,
                })
            })
            .await
    }

    fn authorize_name(&self, target: &FlowRef, action: FlowAction) -> io::Result<()> {
        if target == self.source() {
            self.authenticate_context()?;
            self.authorize_delivery(target, action)
        } else {
            self.authorize(target, action)
        }
    }

    pub async fn inspect(&self, target: FlowRef) -> io::Result<FlowInstance<AtmanUuid>> {
        peer_reply!(
            self,
            super::peer::PeerOperation::Inspect {
                target: target.clone()
            },
            State
        );
        self.authorize(&target, FlowAction::Discover)?;
        let client = self.clone();
        self.host
            .flow(&target)
            .await?
            .request(move |store| {
                client.authorize(store.state().address(), FlowAction::Discover)?;
                Ok(store.state().clone())
            })
            .await
    }

    /// Observe metadata without opening an inactive execution owner or recovering a lost turn.
    pub async fn observe(&self, target: FlowRef) -> io::Result<InstanceObservation> {
        peer_reply!(
            self,
            super::peer::PeerOperation::Observe {
                target: target.clone()
            },
            Observation
        );
        self.authorize(&target, FlowAction::Discover)?;
        let observation = self
            .host
            .session_catalog()
            .describe_flow(&target, |target| {
                self.authorize(target, FlowAction::Discover)
            })
            .await?;
        self.authorize(&target, FlowAction::Discover)?;
        Ok(observation)
    }

    pub(crate) fn can_inspect_controls(&self, target: &FlowRef) -> io::Result<bool> {
        self.authenticate()?;
        Ok(self.authorize(target, FlowAction::Control).is_ok())
    }

    /// Query only this sender's own intent and its receiver's body-free admission fact.
    pub async fn observe_request(
        &self,
        target: FlowRef,
        request_id: Uuid,
    ) -> io::Result<serde_json::Value> {
        if let Some(status) = self.peer_request_status(target.clone(), request_id).await? {
            return Ok(status);
        }
        self.authorize(&target, FlowAction::Send)?;
        self.authorize(&target, FlowAction::Discover)?;
        let client = self.clone();
        let (sent, source_receipt) =
            self.host
                .flow(self.source())
                .await?
                .request(move |store| {
                    client.authenticate()?;
                    Ok((
                        store.send_summary(request_id).cloned().ok_or_else(|| {
                            invalid("request does not belong to the current sender")
                        })?,
                        store.cursor().clone(),
                    ))
                })
                .await?;
        if sent.recipient != target {
            return Err(invalid(
                "request recipient does not match the selected flow",
            ));
        }
        let input = self
            .host
            .session_catalog()
            .observe_input_request(
                &target,
                SenderIdentity::Flow(self.source().clone()),
                request_id,
                |target| self.authorize(target, FlowAction::Send),
            )
            .await?;
        if let crate::flow_store::outbox::SendStatus::Accepted { delivery, .. } = &sent.status {
            let receiver = input
                .as_ref()
                .ok_or_else(|| invalid("accepted request is absent from the receiver journal"))?;
            if receiver.message_id != delivery.message_id || receiver.accepted != delivery.receipt {
                return Err(invalid(
                    "receiver acceptance differs from the recorded delivery receipt",
                ));
            }
        }
        self.authorize(&target, FlowAction::Send)?;
        self.authorize(&target, FlowAction::Discover)?;
        Ok(
            serde_json::json!({ "request_id": request_id, "delivery": sent.status, "source_receipt": source_receipt, "receiver": input }),
        )
    }

    /// Discover the current session, newest registration first. A stable instance cursor avoids repeating earlier entries when another flow is registered between pages. This does not expose private message history, start execution, or grant authority to control the listed instances.
    pub async fn instances(
        &self,
        before: Option<FlowInstanceId>,
        limit: usize,
    ) -> io::Result<InstancePage> {
        self.instances_in(self.source().session_id.0, before, limit)
            .await
    }

    pub async fn instances_in(
        &self,
        session: Uuid,
        before: Option<FlowInstanceId>,
        limit: usize,
    ) -> io::Result<InstancePage> {
        peer_reply!(
            self,
            super::peer::PeerOperation::Instances {
                session,
                before: before.clone(),
                limit
            },
            Instances
        );
        if !self.discovers_session(session)? {
            return Err(denied(
                "session discovery is outside the current access grants",
            ));
        }
        let page = self
            .host
            .session_catalog()
            .instances(session, before, limit, |target| {
                self.authorize(target, FlowAction::Discover)
            })
            .await?;
        if !self.discovers_session(session)? {
            return Err(denied("session discovery authority changed"));
        }
        Ok(page)
    }

    pub async fn read_output(&self, target: FlowRef) -> io::Result<Vec<PublishedMessage>> {
        if !self.host.is_transient(&target)
            && let Some(output) = self.peer_output_snapshot(target.clone()).await?
        {
            return Ok(output);
        }
        peer_reply!(
            self,
            super::peer::PeerOperation::Output {
                target: target.clone()
            },
            Output
        );
        self.authorize(&target, FlowAction::ReadOutput)?;
        if self.host.session(target.session_id.0).is_ok() {
            let client = self.clone();
            self.host
                .flow(&target)
                .await?
                .read_output(move |address| client.authorize(address, FlowAction::ReadOutput))
                .await
        } else {
            self.host
                .session_catalog()
                .read_published_output(&target, |address| {
                    self.authorize(address, FlowAction::ReadOutput)
                })
                .await
        }
    }

    /// Read one committed entry result under the same authority as public output.
    /// An absent record is not evidence that an invocation succeeded or failed.
    pub async fn read_result(
        &self,
        target: FlowRef,
        turn: Option<crate::event::TurnId>,
    ) -> io::Result<Option<crate::flow_store::completion::CommittedCompletion>> {
        peer_reply!(
            self,
            super::peer::PeerOperation::Result {
                target: target.clone(),
                turn: turn.clone()
            },
            Result
        );
        self.authorize(&target, FlowAction::ReadOutput)?;
        if self.host.session(target.session_id.0).is_ok() {
            let client = self.clone();
            self.host
                .flow(&target)
                .await?
                .request(move |store| {
                    client.authorize(store.state().address(), FlowAction::ReadOutput)?;
                    Ok(store.completion(turn.as_ref()).cloned())
                })
                .await
        } else {
            self.host
                .session_catalog()
                .read_result(&target, turn, |address| {
                    self.authorize(address, FlowAction::ReadOutput)
                })
                .await
        }
    }

    pub async fn read_context(&self, target: FlowRef) -> io::Result<Vec<Message>> {
        if !self.host.is_transient(&target)
            && let Some(context) = self.peer_context_snapshot(target.clone()).await?
        {
            return Ok(context);
        }
        peer_reply!(
            self,
            super::peer::PeerOperation::Context {
                target: target.clone()
            },
            Context
        );
        self.authorize(&target, FlowAction::ReadContext)?;
        let client = self.clone();
        self.host
            .flow(&target)
            .await?
            .request(move |store| {
                client.authorize(store.state().address(), FlowAction::ReadContext)?;
                store.context_messages()
            })
            .await
    }

    /// Read bounded context and its original cursor under the same live ReadContext grant.
    pub async fn capture_reference(
        &self,
        request: super::source_capture::ReferenceRequest,
    ) -> io::Result<super::source_capture::SourceCapture<super::source_capture::ReferenceSnapshot>>
    {
        if let Some(captured) = self
            .peer_capture(super::peer::capture::CaptureRequest::Reference(Box::new(
                request.clone(),
            )))
            .await?
        {
            return Ok(super::source_capture::SourceCapture {
                source: captured.source,
                origin: captured.origin,
                product: captured.product.reference,
            });
        }
        let client = self.clone();
        self.host
            .capture_reference(request, move |target| {
                client.authorize(target, FlowAction::ReadContext)
            })
            .await
    }

    /// Capture a bounded reference at an authenticated committed conversation boundary.
    pub async fn capture_reference_at_boundary(
        &self,
        request: super::source_capture::BoundaryReferenceRequest,
    ) -> io::Result<
        super::source_capture::SourceCapture<super::source_capture::BoundaryReferenceSnapshot>,
    > {
        if let Some(captured) = self
            .peer_capture(super::peer::capture::CaptureRequest::Boundary(Box::new(
                request.clone(),
            )))
            .await?
        {
            return Ok(super::source_capture::SourceCapture {
                source: captured.source,
                origin: captured.origin,
                product: super::source_capture::BoundaryReferenceSnapshot {
                    boundary: captured
                        .product
                        .boundary
                        .ok_or_else(|| invalid("snapshot boundary is absent"))?,
                    reference: captured.product.reference,
                },
            });
        }
        let client = self.clone();
        self.host
            .capture_reference_at_boundary(request, move |target| {
                client.authorize(target, FlowAction::ReadContext)
            })
            .await
    }

    /// Register before returning. The subscription outlives this invocation and keeps its original
    /// source position on retry; current watch grants are rechecked for every subsequent delivery.
    pub async fn watch_events(
        &self,
        subscription: FlowSubscription,
    ) -> io::Result<SubscriptionRecord> {
        let mut registered_pending = false;
        if self.allows_scope(
            &AccessTarget::Flow(subscription.source.clone()),
            FlowAction::Watch,
        ) {
            if subscription.once
                && !self.allows_durable_scope(
                    &AccessTarget::Flow(subscription.source.clone()),
                    FlowAction::Watch,
                )
                && let Ok(session) = self.source_session()
            {
                session.access.write().unwrap().allow_pending_watch(
                    subscription.id,
                    self.source().clone(),
                    subscription.source.clone(),
                );
                registered_pending = true;
            }
            self.host
                .ensure_local_target_awake(&subscription.source)
                .await;
        }
        let result = async {
            if let Some(record) = self.peer_watch_events(subscription.clone()).await? {
                return Ok(record);
            }
            self.authenticate()?;
            let client = self.clone();
            self.host
                .watch_events(self.source().clone(), subscription.clone(), move |_| {
                    client.authenticate()?;
                    client.source_session()?;
                    Ok(())
                })
                .await
        }
        .await;
        if result.is_err()
            && registered_pending
            && let Ok(session) = self.source_session()
        {
            session
                .access
                .write()
                .unwrap()
                .clear_pending_watch(subscription.id);
        }
        result
    }

    /// Register a one-shot final-answer reply watcher for an interjection.
    /// Automatically excludes the target's currently active turn when `delivery` cannot be
    /// consumed by that turn (`NextTurn`, or `AtBoundary` during a finishing/cancelling turn),
    /// and remains idempotent across retries with the same `id` even after that turn ends.
    pub async fn watch_interject_reply(
        &self,
        id: Uuid,
        source: FlowRef,
        delivery: DeliveryMode,
    ) -> io::Result<SubscriptionRecord> {
        let mut registered_pending = false;
        if self.allows_scope(&AccessTarget::Flow(source.clone()), FlowAction::Watch) {
            if !self.allows_durable_scope(&AccessTarget::Flow(source.clone()), FlowAction::Watch)
                && let Ok(session) = self.source_session()
            {
                session.access.write().unwrap().allow_pending_watch(
                    id,
                    self.source().clone(),
                    source.clone(),
                );
                registered_pending = true;
            }
            self.host.ensure_local_target_awake(&source).await;
        }
        let result = async {
            if let Some(record) = self
                .peer_watch_interject_reply(id, source.clone(), delivery)
                .await?
            {
                return Ok(record);
            }
            self.authenticate()?;
            let client = self.clone();
            self.host
                .watch_interject_reply(
                    self.source().clone(),
                    id,
                    source.clone(),
                    delivery,
                    move |_| {
                        client.authenticate()?;
                        client.source_session()?;
                        Ok(())
                    },
                )
                .await
        }
        .await;
        if result.is_err()
            && registered_pending
            && let Ok(session) = self.source_session()
        {
            session.access.write().unwrap().clear_pending_watch(id);
        }
        result
    }

    /// Cancel owned observation even if access to its source has since been revoked.
    pub async fn unwatch_events(&self, id: Uuid) -> io::Result<FlowPosition> {
        self.authenticate()?;
        let client = self.clone();
        let receipt = self
            .host
            .flow(self.source())
            .await?
            .request(move |store| {
                client.authenticate()?;
                store.unsubscribe_events(id)
            })
            .await?;
        if let Ok(session) = self.source_session() {
            session.access.write().unwrap().clear_pending_watch(id);
        }
        Ok(receipt)
    }

    /// Schedule durable input for this instance. The registration survives the admitting turn.
    pub async fn schedule_timer(
        &self,
        timer: crate::flow_store::timer::Timer,
    ) -> io::Result<crate::flow_store::timer::TimerRecord> {
        self.authenticate()?;
        let client = self.clone();
        self.host
            .flow(self.source())
            .await?
            .schedule_timer(timer, move |_| client.authenticate())
            .await
    }

    pub async fn cancel_timer(&self, id: Uuid) -> io::Result<FlowPosition> {
        self.authenticate()?;
        let client = self.clone();
        self.host
            .flow(self.source())
            .await?
            .cancel_timer(id, move |_| client.authenticate())
            .await
    }

    pub async fn timers(&self) -> io::Result<Vec<crate::flow_store::timer::TimerRecord>> {
        self.authenticate()?;
        let client = self.clone();
        self.host
            .flow(self.source())
            .await?
            .timers(move |_| client.authenticate())
            .await
    }

    /// Create an explicitly owned cancellation group without binding any existing peer.
    pub async fn create_task_scope(
        &self,
        definition: crate::flow_store::task_scope::TaskScopeDefinition,
    ) -> io::Result<crate::flow_store::task_scope::TaskScopeRecord> {
        self.authenticate()?;
        let client = self.clone();
        self.host
            .flow(self.source())
            .await?
            .create_task_scope(definition, move |_| client.authenticate())
            .await
    }

    pub async fn cancel_task_scope(&self, id: Uuid) -> io::Result<FlowPosition> {
        self.authenticate()?;
        let client = self.clone();
        self.host
            .flow(self.source())
            .await?
            .cancel_task_scope(id, move |_| client.authenticate())
            .await
    }

    pub async fn task_scopes(
        &self,
    ) -> io::Result<Vec<crate::flow_store::task_scope::TaskScopeRecord>> {
        self.authenticate()?;
        let client = self.clone();
        self.host
            .flow(self.source())
            .await?
            .task_scopes(move |_| client.authenticate())
            .await
    }

    pub async fn send(
        &self,
        target: FlowRef,
        request_id: Uuid,
        text: String,
        delivery: DeliveryMode,
        scope: Option<crate::flow_store::task_scope::TaskScopeRef>,
    ) -> io::Result<SendAttempt> {
        if self.allows_scope(&AccessTarget::Flow(target.clone()), FlowAction::Send) {
            if !self.allows_durable_scope(&AccessTarget::Flow(target.clone()), FlowAction::Send)
                && let Ok(session) = self.source_session()
            {
                session.access.write().unwrap().allow_pending_send(
                    request_id,
                    self.source().clone(),
                    target.clone(),
                );
            }
            self.host.ensure_local_target_awake(&target).await;
        }
        if let Some(attempt) = self
            .peer_send(DeliveryRequest {
                expected_head: None,
                request_id,
                sender: SenderIdentity::Flow(self.source().clone()),
                recipient: target.clone(),
                delivery,
                cause: None,
                correlation: None,
                scope: scope.clone(),
                payload: InboxPayload::Interjection { text: text.clone() },
            })
            .await?
        {
            return Ok(attempt);
        }
        // Authenticate before consulting the durable intent. Matching retries retain their receipt;
        // only a new intent and a new receiver admission require current send authority.
        self.authenticate()?;
        let source = self.clone();
        let receiver = self.clone();
        self.host
            .send_authorized(
                self.lease.clone(),
                DeliveryRequest {
                    expected_head: None,
                    request_id,
                    sender: SenderIdentity::Flow(self.lease.flow.clone()),
                    recipient: target,
                    delivery,
                    cause: None,
                    correlation: None,
                    scope,
                    payload: InboxPayload::Interjection { text },
                },
                None,
                crate::flow_store::outbox::SendAuthorization::PeerGrants,
                move |request| source.authorize(&request.recipient, FlowAction::Send),
                // A committed send can outlive its originating turn, but new receiver admission still checks current grants.
                move |request| receiver.authorize_delivery(&request.recipient, FlowAction::Send),
            )
            .await
    }

    pub async fn control(
        &self,
        request_id: Uuid,
        target: FlowRef,
        expected_revision: u64,
        control: PeerControl,
    ) -> io::Result<FlowPosition> {
        if self.allows_scope(&AccessTarget::Flow(target.clone()), FlowAction::Control) {
            self.host.ensure_local_target_awake(&target).await;
        }
        if let Some(reply) = self
            .peer_operation(super::peer::PeerOperation::Control {
                request: crate::flow_store::control::ControlRequest {
                    id: request_id,
                    sender: SenderIdentity::Flow(self.source().clone()),
                    target: target.clone(),
                    expected_revision,
                    pause_key: pause_key(self.source(), &target),
                    action: control,
                },
            })
            .await?
        {
            return match reply {
                super::peer::PeerReply::Controlled(record) => Ok(record.receipt),
                _ => Err(super::peer::protocol("peer control reply kind differs")),
            };
        }
        self.authorize(&target, FlowAction::Control)?;
        let client = self.clone();
        let key = pause_key(&self.lease.flow, &target);
        self.host
            .flow(&target)
            .await?
            .control(
                crate::flow_store::control::ControlRequest {
                    id: request_id,
                    sender: SenderIdentity::Flow(self.lease.flow.clone()),
                    target,
                    expected_revision,
                    pause_key: key,
                    action: control,
                },
                move |address| client.authorize(address, FlowAction::Control),
            )
            .await
            .map(|record| record.receipt)
    }

    /// Bind one immutable batch to this invocation's actor. Accepted work survives this flow's pause or closure; new target effects still require current grants.
    pub async fn control_batch(
        &self,
        request_id: Uuid,
        targets: Vec<(FlowRef, u64, PeerControl)>,
    ) -> io::Result<crate::flow_store::profile::ControlBatchRecord> {
        self.authenticate()?;
        let sender = SenderIdentity::Flow(self.source().clone());
        let commands = targets
            .into_iter()
            .map(
                |(target, expected_revision, action)| crate::flow_store::control::ControlRequest {
                    id: request_id,
                    sender: sender.clone(),
                    pause_key: pause_key(self.source(), &target),
                    target,
                    expected_revision,
                    action,
                },
            )
            .collect();
        let request = crate::flow_store::profile::ControlBatchRequest {
            id: request_id,
            sender,
            commands,
        };
        peer_reply!(
            self,
            super::peer::PeerOperation::ControlBatch {
                request: request.clone()
            },
            ControlBatch
        );
        let client = self.clone();
        self.host
            .submit_controls(request, move |request| {
                client.authenticate()?;
                for command in &request.commands {
                    client.authorize(&command.target, FlowAction::Control)?;
                }
                Ok(())
            })
            .await
    }

    /// Read this flow's durable control history from any admitted turn, subject to current target control grants. Reading does not start delivery or open targets.
    pub async fn control_status(
        &self,
        request_id: Uuid,
    ) -> io::Result<Option<crate::flow_store::profile::ControlBatchRecord>> {
        peer_reply!(
            self,
            super::peer::PeerOperation::ControlStatus {
                source: self.source().clone(),
                id: request_id
            },
            ControlStatus
        );
        self.authenticate()?;
        self.source_session()?;
        if request_id.is_nil() {
            return Err(invalid("control request identity must not be nil"));
        }
        let record = self
            .host
            .control_batch(SenderIdentity::Flow(self.source().clone()), request_id)
            .await?;
        self.authenticate()?;
        self.source_session()?;
        if let Some(record) = &record {
            for item in &record.items {
                self.authorize(&item.request.target, FlowAction::Control)?;
            }
        }
        Ok(record)
    }
}

impl super::FlowWorker {
    /// Cancel only the named active invocation, atomically with checking its identity.
    pub async fn cancel_run(
        &self,
        run: crate::event::FlowRunId,
        authorize: impl FnOnce(&FlowRef) -> io::Result<()> + Send + 'static,
    ) -> io::Result<Option<FlowPosition>> {
        self.request(move |store| {
            authorize(store.state().address())?;
            let InstanceState::Open(InstanceActivity::Active(active)) = store.state().state()
            else {
                return Ok(None);
            };
            if active.lease.run != run {
                return Ok(None);
            }
            let transition = FlowTransition::PhaseChanged {
                lease: active.lease.clone(),
                phase: TurnPhase::Cancelling,
            };
            store
                .transition(store.state().revision(), transition)
                .map(Some)
        })
        .await
    }

    /// Read committed final answers under the writer's authorization boundary.
    pub async fn read_output(
        &self,
        authorize: impl FnOnce(&FlowRef) -> io::Result<()> + Send + 'static,
    ) -> io::Result<Vec<PublishedMessage>> {
        self.request(move |store| {
            authorize(store.state().address())?;
            let ids: Vec<_> = store
                .published_messages()
                .iter()
                .filter(|record| record.is_shared_final())
                .map(|record| record.id)
                .collect();
            ids.into_iter()
                .map(|id| {
                    store
                        .published_message(id)?
                        .ok_or_else(|| invalid("published output disappeared"))
                })
                .collect()
        })
        .await
    }
}

fn pause_key(source: &FlowRef, target: &FlowRef) -> AtmanUuid {
    let mut hash = Sha256::new();
    hash.update(b"atman.peer.execution-pause\0");
    for id in [
        source.session_id.0,
        source.instance_id.0.0,
        target.session_id.0,
        target.instance_id.0.0,
    ] {
        hash.update(id.as_bytes());
    }
    let digest = hash.finalize();
    let mut key = [0; 16];
    key.copy_from_slice(&digest[..16]);
    Uuid::from_bytes(key).into()
}

fn denied(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message)
}
