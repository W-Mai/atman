use crate::error::RuntimeError;
use crate::event::{Event, FlowRunId, FlowStatus, TurnId};
use crate::git_workspace::{
    WorkspaceBinding, WorkspaceFinalizeOutcome, WorkspacePolicy, WorkspaceState,
};
use crate::message::Message;
use crate::tool::{ApprovalLevel, BoxFut, Tier, Tool, ToolArgs, ToolCtx, ToolResult};
use crate::tool_schedule::{AccessMode, ResourceAccess, ResourceKey, SchedulingClaims};
use crate::value::{Value, ValueJson};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

const SPAWN_PERMIT_TTL: Duration = Duration::from_secs(300);

pub(super) mod instance;
mod instance_spawn;

pub struct AgentSpawn;

#[derive(Debug, Clone)]
pub enum FlowRunStatus {
    Running {
        started_at: chrono::DateTime<chrono::Utc>,
    },
    Ok {
        ended_at: chrono::DateTime<chrono::Utc>,
        final_text: String,
    },
    Err {
        ended_at: chrono::DateTime<chrono::Utc>,
        message: String,
    },
    Killed {
        ended_at: chrono::DateTime<chrono::Utc>,
    },
}

impl FlowRunStatus {
    pub fn is_running(&self) -> bool {
        matches!(self, Self::Running { .. })
    }

    pub fn kind_str(&self) -> &'static str {
        match self {
            Self::Running { .. } => "running",
            Self::Ok { .. } => "ok",
            Self::Err { .. } => "err",
            Self::Killed { .. } => "killed",
        }
    }
}

#[derive(Debug, Clone)]
pub enum FlowEvent {
    OutputReady,
    Exited { status: FlowRunStatus },
}

#[derive(Default)]
struct FlowOutput {
    text: String,
    turn: Option<TurnId>,
    turn_start: usize,
    delivered: std::collections::HashSet<TurnId>,
}

impl FlowOutput {
    fn enter_turn(&mut self, turn: Option<&TurnId>) {
        if self.turn.as_ref() != turn {
            self.turn = turn.cloned();
            self.turn_start = self.text.len();
        }
    }

    fn append_answer(&mut self, answer: &str) {
        // A final delivery of already streamed text must not replay its matches.
        if !answer.is_empty() && !self.text[self.turn_start..].ends_with(answer) {
            if !self.text.is_empty() {
                self.text.push('\n');
            }
            self.text.push_str(answer);
        }
    }
}

pub struct FlowEntry {
    result_route: std::sync::OnceLock<Arc<crate::agent_results::ResultRoute>>,
    pub goal_control: std::sync::OnceLock<Arc<crate::goal::GoalController>>,
    pub handle: String,
    pub goal: String,
    pub display_label: String,
    pub status: Arc<Mutex<FlowRunStatus>>,
    output: Mutex<FlowOutput>,
    pub cancel: tokio_util::sync::CancellationToken,
    pub stream_tx: tokio::sync::broadcast::Sender<FlowEvent>,
    pub messages: Arc<Mutex<Vec<Message>>>,
    pub iteration: Arc<std::sync::atomic::AtomicU64>,
    pub child_run_id: FlowRunId,
    pub model: String,
    pub started_at: chrono::DateTime<chrono::Utc>,
    pub compact_lock: Arc<tokio::sync::Mutex<()>>,
    pub interjection_tx: tokio::sync::broadcast::Sender<crate::injection::Injection>,
    pub pending_injections: Arc<std::sync::Mutex<Vec<crate::injection::Injection>>>,
    pub injection_notify: Arc<tokio::sync::Notify>,
    pub frame_tx: tokio::sync::broadcast::Sender<crate::stream::StreamFrame>,
    pub workspace: Option<WorkspaceBinding>,
    pub workspace_state: Arc<Mutex<Option<WorkspaceState>>>,
    pub cleanup_error: Arc<Mutex<Option<String>>>,
}

impl FlowEntry {
    /// Cumulative output keeps stream and watcher cursors valid across turns.
    pub fn output(&self) -> String {
        self.output.lock().unwrap().text.clone()
    }

    pub(crate) fn append_output(&self, turn: Option<&TurnId>, text: &str) {
        let mut output = self.output.lock().unwrap();
        output.enter_turn(turn);
        output.text.push_str(text);
    }

    pub(crate) fn complete_output(&self) {
        let _ = self.stream_tx.send(FlowEvent::OutputReady);
    }

    pub(crate) fn publish_final_answer(&self, turn: &TurnId, answer: &str) {
        let mut output = self.output.lock().unwrap();
        if !output.delivered.insert(turn.clone()) {
            return;
        }
        output.enter_turn(Some(turn));
        output.append_answer(answer);
        let _ = self.stream_tx.send(FlowEvent::OutputReady);
    }

    pub(crate) fn finish(&self, status: FlowRunStatus) {
        let mut output = self.output.lock().unwrap();
        if let FlowRunStatus::Ok { final_text, .. } = &status {
            output.append_answer(final_text);
        }
        *self.status.lock().unwrap() = status.clone();
        let _ = self.stream_tx.send(FlowEvent::Exited { status });
    }
}

impl crate::watch::Watchable for FlowEntry {
    fn watch_output(
        self: Arc<Self>,
        pattern: String,
    ) -> futures::stream::BoxStream<'static, crate::watch::WatchResult> {
        use crate::watch::{OutputCursor, WatchResult};
        // Output is append-only, so the initial history also survives a delayed
        // first poll or broadcast lag. Keep the subscription across all matches.
        let rx = self.stream_tx.subscribe();
        let state = Some((self, rx, OutputCursor::default(), pattern));
        Box::pin(futures::stream::unfold(state, |state| async move {
            let (entry, mut rx, mut cursor, pattern) = state?;
            loop {
                // Observe status first so an exit racing with the output snapshot
                // is either included here or delivered through the receiver.
                let running = entry.status.lock().unwrap().is_running();
                let matched = {
                    let output = entry.output.lock().unwrap();
                    cursor.find(output.text.as_bytes(), 0, &pattern).is_some()
                };
                if matched {
                    return Some((
                        WatchResult::Matched {
                            row: None,
                            col: None,
                            text: pattern.clone(),
                        },
                        Some((entry, rx, cursor, pattern)),
                    ));
                }
                if !running {
                    return Some((WatchResult::SourceExited, None));
                }
                match rx.recv().await {
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        return Some((WatchResult::SourceExited, None));
                    }
                }
            }
        }))
    }
}

/// Observes flow terminal transitions while the lifecycle arbitration is held, so
/// subsystems keyed by run liveness can be updated inside the same linearization point.
pub(crate) trait FlowTerminalObserver: Send + Sync {
    fn flow_became_terminal(
        &self,
        session_id: &str,
        run_id: &FlowRunId,
    ) -> Option<Box<dyn FnOnce() + Send>>;
}

#[derive(Default)]
pub struct FlowRegistry {
    entries: Mutex<std::collections::HashMap<String, Arc<FlowEntry>>>,
    runs: Mutex<std::collections::HashMap<FlowRunId, Arc<crate::flow_authority::FlowIdentity>>>,
    /// Serializes every identity/execution-state transition. Held around observer
    /// notification so a run cannot go terminal between a liveness check and a
    /// decision commit in another subsystem. Lock order: lifecycle -> runs -> identity.
    lifecycle: Mutex<()>,
    terminal_observers: Mutex<Vec<std::sync::Weak<dyn FlowTerminalObserver>>>,
    spawn_admission: Mutex<SpawnAdmission>,
    lifecycle_writers: Mutex<
        std::collections::HashMap<
            FlowRunId,
            crate::flow_runtime::lifecycle_admission::LifecycleWriter,
        >,
    >,
    owned_self: std::sync::OnceLock<std::sync::Weak<FlowRegistry>>,
}

#[derive(Default)]
struct SpawnAdmission {
    revisions: std::collections::HashMap<String, u64>,
    permits: std::collections::HashMap<String, SpawnPermit>,
}

struct SpawnPermit {
    session_id: String,
    parent_run_id: FlowRunId,
    revision: u64,
    expires_at: Instant,
    catalog: Option<crate::event_log::journal::CommitReceipt>,
}

#[derive(Debug, Clone)]
pub struct FlowInstanceInfo {
    pub handle: String,
    pub goal: String,
    pub model: String,
    pub status: String,
    pub child_run_id: FlowRunId,
    pub started_at: chrono::DateTime<chrono::Utc>,
}

pub struct DescendantBlockGuard {
    registry: Arc<FlowRegistry>,
    parent_run_id: FlowRunId,
    child_run_id: FlowRunId,
    active: bool,
}

#[path = "agent_ctrl/lifecycle.rs"]
mod guarded_lifecycle;

pub struct FlowLifecycleGuard {
    registry: Arc<FlowRegistry>,
    run_id: FlowRunId,
    active: bool,
    token: Option<tokio_util::task::task_tracker::TaskTrackerToken>,
    runtime: Option<tokio::runtime::Handle>,
}

impl Drop for DescendantBlockGuard {
    fn drop(&mut self) {
        if self.active {
            self.registry
                .finish_descendant(self.parent_run_id.clone(), self.child_run_id.clone());
        }
    }
}

impl Drop for FlowLifecycleGuard {
    fn drop(&mut self) {
        if self.active {
            self.registry
                .queue_terminal(self.run_id.clone(), self.token.take());
        }
    }
}

impl FlowRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    fn bump_spawn_inventory(&self, session_id: &str) {
        let mut admission = self.spawn_admission.lock().unwrap();
        let revision = admission
            .revisions
            .entry(session_id.to_owned())
            .or_default();
        *revision = revision.wrapping_add(1);
        admission
            .permits
            .retain(|_, permit| permit.session_id != session_id);
    }

    pub fn issue_spawn_permit(&self, identity: &crate::flow_authority::FlowIdentity) -> String {
        let mut admission = self.spawn_admission.lock().unwrap();
        Self::issue_spawn_permit_locked(&mut admission, identity, None)
    }

    pub(crate) fn issue_instance_spawn_permit(
        &self,
        identity: &crate::flow_authority::FlowIdentity,
        catalog: crate::event_log::journal::CommitReceipt,
    ) -> String {
        Self::issue_spawn_permit_locked(
            &mut self.spawn_admission.lock().unwrap(),
            identity,
            Some(catalog),
        )
    }

    fn issue_spawn_permit_locked(
        admission: &mut SpawnAdmission,
        identity: &crate::flow_authority::FlowIdentity,
        catalog: Option<crate::event_log::journal::CommitReceipt>,
    ) -> String {
        let now = Instant::now();
        admission
            .permits
            .retain(|_, permit| permit.expires_at > now);
        let revision = admission
            .revisions
            .get(&identity.session_id)
            .copied()
            .unwrap_or_default();
        let token = format!("spawn_{}", uuid::Uuid::now_v7().simple());
        admission.permits.insert(
            token.clone(),
            SpawnPermit {
                session_id: identity.session_id.clone(),
                parent_run_id: identity.run_id.clone(),
                revision,
                expires_at: now + SPAWN_PERMIT_TTL,
                catalog,
            },
        );
        token
    }

    pub fn inspect_for_spawn(
        &self,
        identity: &crate::flow_authority::FlowIdentity,
    ) -> (Vec<FlowInstanceInfo>, String) {
        let mut admission = self.spawn_admission.lock().unwrap();
        let instances = self.instances_for_session(&identity.session_id);
        let token = Self::issue_spawn_permit_locked(&mut admission, identity, None);
        (instances, token)
    }

    pub fn consume_spawn_permit(
        &self,
        token: &str,
        identity: &crate::flow_authority::FlowIdentity,
    ) -> Result<Option<crate::event_log::journal::CommitReceipt>, RuntimeError> {
        if !identity.principal_available() {
            return Err(RuntimeError::ToolFailed(
                "flow.spawn: invoking flow is no longer available".into(),
            ));
        }
        let mut admission = self.spawn_admission.lock().unwrap();
        let Some(permit) = admission.permits.remove(token) else {
            return Err(RuntimeError::ToolFailed(
                "flow.spawn: missing, expired, or already used spawn_token; call flow.instances again, inspect existing flows, then reuse a suitable peer or use the new token to spawn; cancelling or closing peers is not required"
                    .into(),
            ));
        };
        let current_revision = admission
            .revisions
            .get(&identity.session_id)
            .copied()
            .unwrap_or_default();
        if permit.expires_at <= Instant::now()
            || permit.session_id != identity.session_id
            || permit.parent_run_id != identity.run_id
        {
            return Err(RuntimeError::ToolFailed(
                "flow.spawn: spawn_token does not belong to this caller or has expired; call flow.instances again"
                    .into(),
            ));
        }
        if permit.revision != current_revision {
            return Err(RuntimeError::ToolFailed(
                "flow.spawn: flow inventory changed after inspection; call flow.instances again before spawning"
                    .into(),
            ));
        }
        let revision = admission
            .revisions
            .entry(identity.session_id.clone())
            .or_default();
        *revision = revision.wrapping_add(1);
        admission
            .permits
            .retain(|_, permit| permit.session_id != identity.session_id);
        Ok(permit.catalog)
    }

    pub fn instances_for_session(&self, session_id: &str) -> Vec<FlowInstanceInfo> {
        let runs = self.runs.lock().unwrap();
        let entries = self.entries.lock().unwrap();
        let mut instances = entries
            .values()
            .filter(|entry| {
                runs.get(&entry.child_run_id)
                    .is_some_and(|identity| identity.session_id == session_id)
            })
            .map(|entry| FlowInstanceInfo {
                handle: entry.handle.clone(),
                goal: entry.display_label.clone(),
                model: entry.model.clone(),
                status: entry.status.lock().unwrap().kind_str().to_owned(),
                child_run_id: entry.child_run_id.clone(),
                started_at: entry.started_at,
            })
            .collect::<Vec<_>>();
        instances.sort_by_key(|entry| entry.started_at);
        instances
    }

    /// Runs `f` under the lifecycle arbitration. Callers must not already hold it,
    /// and must not acquire it again from inside `f`.
    pub(crate) fn with_lifecycle_arbitration<T>(&self, f: impl FnOnce() -> T) -> T {
        let _lifecycle = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        f()
    }

    pub(crate) fn register_terminal_observer(
        &self,
        observer: std::sync::Weak<dyn FlowTerminalObserver>,
    ) {
        let mut observers = self.terminal_observers.lock().unwrap();
        observers.retain(|existing| existing.strong_count() > 0);
        observers.push(observer);
    }

    pub fn register_root(
        &self,
        session_id: String,
        run_id: FlowRunId,
        authority: crate::flow_authority::EffectiveAuthority,
    ) -> Result<Arc<crate::flow_authority::FlowIdentity>, RuntimeError> {
        self.with_lifecycle_arbitration(|| self.register_root_locked(session_id, run_id, authority))
    }

    fn register_root_locked(
        &self,
        session_id: String,
        run_id: FlowRunId,
        authority: crate::flow_authority::EffectiveAuthority,
    ) -> Result<Arc<crate::flow_authority::FlowIdentity>, RuntimeError> {
        self.register_entry_locked(session_id, run_id, authority, None)
    }

    /// Register a host-authorized instance invocation without assigning root privileges.
    pub fn register_instance(
        &self,
        address: crate::flow_store::FlowRef,
        run_id: FlowRunId,
        authority: crate::flow_authority::EffectiveAuthority,
    ) -> Result<Arc<crate::flow_authority::FlowIdentity>, RuntimeError> {
        self.with_lifecycle_arbitration(|| {
            self.register_entry_locked(
                address.session_id.to_string(),
                run_id,
                authority,
                Some(address),
            )
        })
    }

    fn register_entry_locked(
        &self,
        session_id: String,
        run_id: FlowRunId,
        authority: crate::flow_authority::EffectiveAuthority,
        instance: Option<crate::flow_store::FlowRef>,
    ) -> Result<Arc<crate::flow_authority::FlowIdentity>, RuntimeError> {
        let identity = Arc::new(crate::flow_authority::FlowIdentity {
            session_id,
            run_id: run_id.clone(),
            parent_run_id: None,
            root_run_id: run_id.clone(),
            invocation: if instance.is_some() {
                crate::flow_authority::InvocationKind::Instance
            } else {
                crate::flow_authority::InvocationKind::Root
            },
            instance,
            effective_authority: authority,
            execution_state: Mutex::new(crate::flow_authority::FlowExecutionState::Running),
            admission_closed: Default::default(),
        });
        let mut runs = self.runs.lock().unwrap();
        if runs.contains_key(&run_id) {
            return Err(RuntimeError::ToolFailed(format!(
                "flow identity '{run_id}' is already registered"
            )));
        }
        runs.insert(run_id, Arc::clone(&identity));
        Ok(identity)
    }

    pub fn register_child(
        &self,
        parent_run_id: &FlowRunId,
        child_run_id: FlowRunId,
        invocation: crate::flow_authority::InvocationKind,
        contract_allows_shell: bool,
        workspace: crate::flow_authority::ChildWorkspaceAuthority,
    ) -> Result<Arc<crate::flow_authority::FlowIdentity>, RuntimeError> {
        if self
            .lifecycle_writers
            .lock()
            .unwrap()
            .contains_key(parent_run_id)
        {
            return Err(RuntimeError::ToolFailed(
                "instance child registration requires asynchronous lifecycle admission".into(),
            ));
        }
        self.with_lifecycle_arbitration(|| {
            self.register_child_locked(
                parent_run_id,
                child_run_id,
                invocation,
                contract_allows_shell,
                workspace,
            )
        })
    }

    fn register_child_locked(
        &self,
        parent_run_id: &FlowRunId,
        child_run_id: FlowRunId,
        invocation: crate::flow_authority::InvocationKind,
        contract_allows_shell: bool,
        workspace: crate::flow_authority::ChildWorkspaceAuthority,
    ) -> Result<Arc<crate::flow_authority::FlowIdentity>, RuntimeError> {
        if matches!(
            invocation,
            crate::flow_authority::InvocationKind::Root
                | crate::flow_authority::InvocationKind::Instance
        ) {
            return Err(RuntimeError::ToolFailed(
                "child flow identity cannot use root invocation".into(),
            ));
        }
        let mut runs = self.runs.lock().unwrap();
        if runs.contains_key(&child_run_id) {
            return Err(RuntimeError::ToolFailed(format!(
                "flow identity '{child_run_id}' is already registered"
            )));
        }
        let parent = runs.get(parent_run_id).cloned().ok_or_else(|| {
            RuntimeError::ToolFailed(format!(
                "parent flow identity '{parent_run_id}' is not registered"
            ))
        })?;
        if !parent.principal_available() {
            return Err(RuntimeError::ToolFailed(format!(
                "parent flow identity '{parent_run_id}' is terminal"
            )));
        }
        let identity = Arc::new(crate::flow_authority::FlowIdentity {
            instance: if invocation == crate::flow_authority::InvocationKind::InlineSubflow {
                parent.instance.clone()
            } else {
                None
            },
            session_id: parent.session_id.clone(),
            run_id: child_run_id.clone(),
            parent_run_id: Some(parent_run_id.clone()),
            root_run_id: parent.root_run_id.clone(),
            invocation,
            effective_authority: parent
                .effective_authority
                .inherited_child(contract_allows_shell, workspace)
                .map_err(|error| RuntimeError::ToolFailed(format!("child authority: {error}")))?,
            execution_state: Mutex::new(crate::flow_authority::FlowExecutionState::Running),
            admission_closed: Default::default(),
        });
        runs.insert(child_run_id, Arc::clone(&identity));
        Ok(identity)
    }

    pub fn lookup_run(
        &self,
        run_id: &FlowRunId,
    ) -> Option<Arc<crate::flow_authority::FlowIdentity>> {
        self.runs.lock().unwrap().get(run_id).cloned()
    }

    pub fn is_strict_ancestor(&self, ancestor: &FlowRunId, descendant: &FlowRunId) -> bool {
        if ancestor == descendant {
            return false;
        }
        let runs = self.runs.lock().unwrap();
        let Some(ancestor_identity) = runs.get(ancestor) else {
            return false;
        };
        let Some(mut current) = runs.get(descendant).cloned() else {
            return false;
        };
        if ancestor_identity.session_id != current.session_id {
            return false;
        }
        let mut visited = std::collections::HashSet::new();
        while let Some(parent_run_id) = current.parent_run_id.as_ref() {
            if !visited.insert(current.run_id.clone()) {
                return false;
            }
            if parent_run_id == ancestor {
                return true;
            }
            let Some(parent) = runs.get(parent_run_id) else {
                return false;
            };
            if parent.session_id != ancestor_identity.session_id {
                return false;
            }
            current = Arc::clone(parent);
        }
        false
    }

    pub fn strict_ancestors(
        &self,
        run_id: &FlowRunId,
    ) -> Vec<Arc<crate::flow_authority::FlowIdentity>> {
        let runs = self.runs.lock().unwrap();
        let Some(start) = runs.get(run_id) else {
            return Vec::new();
        };
        let session_id = start.session_id.clone();
        let mut current = Arc::clone(start);
        let mut ancestors = Vec::new();
        let mut visited = std::collections::HashSet::new();
        while let Some(parent_run_id) = current.parent_run_id.as_ref() {
            if !visited.insert(current.run_id.clone()) {
                return Vec::new();
            }
            let Some(parent) = runs.get(parent_run_id) else {
                return Vec::new();
            };
            if parent.session_id != session_id {
                return Vec::new();
            }
            ancestors.push(Arc::clone(parent));
            current = Arc::clone(parent);
        }
        ancestors
    }

    pub fn execution_state(
        &self,
        run_id: &FlowRunId,
    ) -> Option<crate::flow_authority::FlowExecutionState> {
        self.lookup_run(run_id)
            .map(|identity| identity.execution_state())
    }

    pub fn mark_terminal(&self, run_id: &FlowRunId) {
        if self.lookup_run(run_id).is_some_and(|identity| {
            matches!(
                identity.execution_state(),
                crate::flow_authority::FlowExecutionState::Terminal
            )
        }) {
            return;
        }
        if let Some(registry) = self.owned_self.get().and_then(std::sync::Weak::upgrade)
            && self.lifecycle_writers.lock().unwrap().contains_key(run_id)
        {
            registry.queue_terminal(run_id.clone(), None);
            return;
        }
        let completions = self.with_lifecycle_arbitration(|| self.mark_terminal_locked(run_id));
        for completion in completions {
            completion();
        }
    }

    fn mark_terminal_locked(&self, run_id: &FlowRunId) -> Vec<Box<dyn FnOnce() + Send>> {
        let Some(identity) = self.lookup_run(run_id) else {
            return Vec::new();
        };
        if matches!(
            identity.execution_state(),
            crate::flow_authority::FlowExecutionState::Terminal
        ) {
            return Vec::new();
        }
        identity.close_principal_admission();
        *identity.execution_state.lock().unwrap() =
            crate::flow_authority::FlowExecutionState::Terminal;
        self.bump_spawn_inventory(&identity.session_id);
        let observers: Vec<_> = {
            let mut observers = self.terminal_observers.lock().unwrap();
            observers.retain(|existing| existing.strong_count() > 0);
            observers
                .iter()
                .filter_map(std::sync::Weak::upgrade)
                .collect()
        };
        observers
            .into_iter()
            .filter_map(|observer| observer.flow_became_terminal(&identity.session_id, run_id))
            .collect()
    }

    pub fn lifecycle_guard(self: &Arc<Self>, run_id: &FlowRunId) -> FlowLifecycleGuard {
        self.owned_self.get_or_init(|| Arc::downgrade(self));
        let writer = self.lifecycle_writers.lock().unwrap().get(run_id).cloned();
        let token = writer.as_ref().and_then(|writer| writer.token());
        let runtime = writer.map(|writer| writer.runtime_handle());
        FlowLifecycleGuard {
            registry: Arc::clone(self),
            run_id: run_id.clone(),
            active: true,
            token,
            runtime,
        }
    }

    pub fn block_on_descendant(
        self: &Arc<Self>,
        parent_run_id: &FlowRunId,
        child_run_id: &FlowRunId,
    ) -> Result<DescendantBlockGuard, RuntimeError> {
        if self
            .lifecycle_writers
            .lock()
            .unwrap()
            .contains_key(parent_run_id)
        {
            return Err(RuntimeError::ToolFailed(
                "instance descendant blocking requires asynchronous lifecycle admission".into(),
            ));
        }
        self.with_lifecycle_arbitration(|| {
            self.block_on_descendant_locked(parent_run_id, child_run_id)
        })
    }

    fn block_on_descendant_locked(
        self: &Arc<Self>,
        parent_run_id: &FlowRunId,
        child_run_id: &FlowRunId,
    ) -> Result<DescendantBlockGuard, RuntimeError> {
        if !self.is_strict_ancestor(parent_run_id, child_run_id) {
            return Err(RuntimeError::ToolFailed(format!(
                "flow '{parent_run_id}' is not a strict ancestor of '{child_run_id}'"
            )));
        }
        let parent = self.lookup_run(parent_run_id).ok_or_else(|| {
            RuntimeError::ToolFailed(format!("flow identity '{parent_run_id}' is not registered"))
        })?;
        let mut state = parent.execution_state.lock().unwrap();
        match &mut *state {
            crate::flow_authority::FlowExecutionState::Running => {
                *state = crate::flow_authority::FlowExecutionState::BlockedOnDescendants {
                    child_run_counts: std::collections::HashMap::from([(child_run_id.clone(), 1)]),
                };
            }
            crate::flow_authority::FlowExecutionState::BlockedOnDescendants {
                child_run_counts,
            } => {
                *child_run_counts.entry(child_run_id.clone()).or_default() += 1;
            }
            crate::flow_authority::FlowExecutionState::Terminal => {
                return Err(RuntimeError::ToolFailed(format!(
                    "flow identity '{parent_run_id}' is terminal"
                )));
            }
        }
        drop(state);
        Ok(DescendantBlockGuard {
            registry: Arc::clone(self),
            parent_run_id: parent_run_id.clone(),
            child_run_id: child_run_id.clone(),
            active: true,
        })
    }

    fn unblock_descendant(&self, parent_run_id: &FlowRunId, child_run_id: &FlowRunId) {
        self.with_lifecycle_arbitration(|| {
            self.unblock_descendant_locked(parent_run_id, child_run_id)
        });
    }

    fn unblock_descendant_locked(&self, parent_run_id: &FlowRunId, child_run_id: &FlowRunId) {
        let Some(parent) = self.lookup_run(parent_run_id) else {
            return;
        };
        let mut state = parent.execution_state.lock().unwrap();
        let crate::flow_authority::FlowExecutionState::BlockedOnDescendants { child_run_counts } =
            &mut *state
        else {
            return;
        };
        if let Some(count) = child_run_counts.get_mut(child_run_id) {
            *count -= 1;
            if *count == 0 {
                child_run_counts.remove(child_run_id);
            }
        }
        if child_run_counts.is_empty() {
            *state = crate::flow_authority::FlowExecutionState::Running;
        }
    }

    pub fn create_entry(
        &self,
        handle: String,
        goal: String,
        model: String,
        child_run_id: FlowRunId,
    ) -> Arc<FlowEntry> {
        self.create_entry_with_workspace(handle, goal, model, child_run_id, None)
    }

    pub fn create_entry_with_workspace(
        &self,
        handle: String,
        goal: String,
        model: String,
        child_run_id: FlowRunId,
        workspace: Option<WorkspaceBinding>,
    ) -> Arc<FlowEntry> {
        let display_label = goal.clone();
        self.create_entry_with_workspace_label(
            handle,
            goal,
            display_label,
            model,
            child_run_id,
            workspace,
        )
    }

    fn create_entry_with_workspace_label(
        &self,
        handle: String,
        goal: String,
        display_label: String,
        model: String,
        child_run_id: FlowRunId,
        workspace: Option<WorkspaceBinding>,
    ) -> Arc<FlowEntry> {
        let (stream_tx, _) = tokio::sync::broadcast::channel(64);
        let entry = Arc::new(FlowEntry {
            result_route: Default::default(),
            goal_control: std::sync::OnceLock::new(),
            handle: handle.clone(),
            goal,
            display_label,
            status: Arc::new(Mutex::new(FlowRunStatus::Running {
                started_at: chrono::Utc::now(),
            })),
            output: Mutex::new(FlowOutput::default()),
            cancel: tokio_util::sync::CancellationToken::new(),
            stream_tx,
            messages: Arc::new(Mutex::new(Vec::new())),
            iteration: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            child_run_id,
            model,
            started_at: chrono::Utc::now(),
            compact_lock: Arc::new(tokio::sync::Mutex::new(())),
            interjection_tx: tokio::sync::broadcast::channel(32).0,
            pending_injections: Arc::new(std::sync::Mutex::new(Vec::new())),
            injection_notify: Arc::new(tokio::sync::Notify::new()),
            frame_tx: tokio::sync::broadcast::channel(2048).0,
            workspace_state: Arc::new(Mutex::new(
                workspace.as_ref().map(|_| WorkspaceState::Active),
            )),
            workspace,
            cleanup_error: Arc::new(Mutex::new(None)),
        });
        self.entries
            .lock()
            .unwrap()
            .insert(handle, Arc::clone(&entry));
        if let Some(identity) = self.lookup_run(&entry.child_run_id) {
            self.bump_spawn_inventory(&identity.session_id);
        }
        entry
    }

    pub fn lookup(&self, handle: &str) -> Result<Arc<FlowEntry>, RuntimeError> {
        self.entries
            .lock()
            .unwrap()
            .get(handle)
            .map(Arc::clone)
            .ok_or_else(|| RuntimeError::ToolFailed(format!("agent: handle '{handle}' not found")))
    }

    pub fn remove(&self, handle: &str) {
        let removed = self.entries.lock().unwrap().remove(handle);
        if let Some(entry) = removed
            && let Some(identity) = self.lookup_run(&entry.child_run_id)
        {
            self.bump_spawn_inventory(&identity.session_id);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.lock().unwrap().is_empty()
    }

    /// Retained completed instances are not live work; executing descendants are.
    pub fn has_background_work(&self) -> bool {
        self.entries.lock().unwrap().values().any(|entry| {
            !entry.cancel.is_cancelled()
                && entry
                    .result_route
                    .get()
                    .is_some_and(|route| route.is_current())
                && entry.status.lock().unwrap().is_running()
                && entry.goal_control.get().is_none_or(|control| {
                    control.allows_background_turn()
                        && (control.turn_running()
                            || control.should_continue()
                            || control.child_results.has_pending()
                            || control.watch_hub.has_work())
                })
        })
    }

    pub fn cancel_managed_agents(&self) {
        for entry in self.entries.lock().unwrap().values() {
            if entry.goal_control.get().is_some() {
                entry.cancel.cancel();
            }
        }
    }

    pub fn managed_goals(&self) -> Vec<(String, Arc<crate::goal::GoalController>)> {
        let mut goals: Vec<_> = self
            .entries
            .lock()
            .unwrap()
            .values()
            .filter(|entry| entry.handle != "root")
            .filter_map(|entry| {
                entry
                    .goal_control
                    .get()
                    .map(|control| (entry.handle.clone(), control.clone()))
            })
            .collect();
        goals.sort_by(|a, b| a.0.cmp(&b.0));
        goals
    }
}

impl Tool for AgentSpawn {
    fn manages_goal_operations(&self) -> bool {
        true
    }
    fn name(&self) -> &str {
        "flow.spawn"
    }

    fn tier(&self) -> Tier {
        Tier::Two
    }

    fn approval_level(&self, _args: &ToolArgs, _ctx: &ToolCtx) -> ApprovalLevel {
        ApprovalLevel::Approve
    }

    fn description(&self) -> Option<&str> {
        Some(
            "Spawn a DSL flow as an independent sub-agent with its own message history and \
             iteration counter. Put target flow parameters in `arguments`. Use flow.search for \
             bounded discovery and flow.describe for the selected parameter contract.\n\n\
             Flow reference syntax: `file@flow_name`\n\
             - \"subagent.at@subagent\" — run the `subagent` flow in subagent.at\n\
             - \"subagent@research_loop\" — .at suffix optional\n\
             - \"subagent.at\" — no @, takes first non-describe flow\n\
             - \"/abs/path/my.at@main\" — absolute path\n\n\
             Default flow is `subagent.at` (research/verify/implement/review roles). \
             Required: `flow` and a single-use `spawn_token` from flow.instances. `version` rejects source changes after discovery. `async` is optional (default true). \
             Target flow parameters must be passed through `arguments`. \
             A flow may declare `contract { invocation { user_message: param } }` to seed its child message context. \
             Use flow.status/flow.output to inspect peers, flow.kill to cancel a turn, and flow.close to release an instance. \
             Persistent spawn records a revocable Control grant for the caller over the new instance. \
             In a persistent instance, both modes create a retained peer; async=false waits for its first turn only. \
             Later text input requires the declared invocation user_message mapping. Workspace references persist across turns until the instance is closed. \
             Pass only parameters declared by flow.describe. Missing params use flow-defined defaults.",
        )
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "flow": {"type": "string", "description": "Flow reference (e.g. \"subagent.at@subagent\")."},
                "name": {"type": "string", "minLength": 1, "description": "Explicit display name for the new flow."},
                "spawn_token": {"type": "string", "minLength": 1, "description": "Single-use admission token returned by the latest flow.instances call. Inspect existing instances and reuse suitable available peers. Listing does not require cancelling or closing existing work."},
                "scope": super::task_scope::reference_schema(),
                "version": {"type": "string", "minLength": 1, "description": "Staleness guard. Pass the non-empty source fingerprint returned by the current flow.search or flow.describe result verbatim. Omit this field when no fingerprint is available; never send an empty or invented value."},
                "arguments": {
                    "type": "object",
                    "additionalProperties": true,
                    "description": "Target flow parameters as key-value pairs. Use flow.search then flow.describe when the parameter contract is unknown. Example: arguments={\"goal\":\"read Cargo.toml\",\"role\":\"research\"}"
                },
                "async": {"type": "boolean", "default": true, "description": "If true (default), run in background and return a handle. If false, block until done."},
                "inherit_context": {"type": "boolean", "default": false, "description": "If true, seed the sub-agent's context with the parent snapshot through its last complete tool transaction. Every child also receives an explicit handoff.parent context record."},
                "workspace": {"type": "string", "enum": ["none", "auto", "retain"], "default": "none", "description": "Workspace policy for the child flow."}
            },
            "required": ["flow", "spawn_token"],
            "additionalProperties": false
        })
    }

    fn call<'a>(&'a self, args: ToolArgs, ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
        Box::pin(async move {
            let token = extract_spawn_token(&args)?;
            let flow_registry = ctx.flow_registry.as_ref().ok_or_else(|| {
                RuntimeError::ToolFailed("flow.spawn: trusted flow registry is unavailable".into())
            })?;
            let identity = ctx.flow_identity.as_ref().ok_or_else(|| {
                RuntimeError::ToolFailed(
                    "flow.spawn: trusted caller flow identity is unavailable".into(),
                )
            })?;
            let catalog = flow_registry.consume_spawn_permit(&token, identity)?;
            let is_async = args
                .named("async")
                .and_then(|v| {
                    if let Value::Bool(b) = v {
                        Some(*b)
                    } else {
                        None
                    }
                })
                .unwrap_or(true);
            if identity.instance.is_some() {
                return instance_spawn::spawn(args, ctx, is_async, catalog).await;
            }
            if args.named("scope").is_some() {
                return Err(RuntimeError::ToolFailed(
                    "flow.spawn: task scopes require a persistent instance".into(),
                ));
            }
            if is_async {
                run_sub_agent_async(args, ctx, true).await
            } else {
                run_sub_agent(args, ctx).await
            }
        })
    }
}

fn workspace_policy(args: &ToolArgs) -> Result<WorkspacePolicy, RuntimeError> {
    match args.named("workspace") {
        None => Ok(WorkspacePolicy::None),
        Some(Value::Str(value)) => value.parse().map_err(|error| {
            RuntimeError::ToolFailed(format!("flow.spawn: invalid workspace policy: {error}"))
        }),
        Some(_) => Err(RuntimeError::ToolFailed(
            "flow.spawn: workspace must be one of none, auto, or retain".into(),
        )),
    }
}

fn workspace_session(
    ctx: &ToolCtx,
    policy: WorkspacePolicy,
) -> Result<Option<String>, RuntimeError> {
    if policy == WorkspacePolicy::None {
        return Ok(ctx.session_id.clone().filter(|id| !id.is_empty()));
    }
    ctx.session_id
        .clone()
        .filter(|id| !id.is_empty())
        .map(Some)
        .ok_or_else(|| {
            RuntimeError::ToolFailed(
                "flow.spawn: workspace auto/retain requires a non-empty session id".into(),
            )
        })
}

fn allocate_workspace(
    ctx: &ToolCtx,
    policy: WorkspacePolicy,
    session_id: Option<&str>,
    run_id: &FlowRunId,
) -> Result<Option<WorkspaceBinding>, RuntimeError> {
    if policy == WorkspacePolicy::None {
        return Ok(None);
    }
    let service = ctx.flow_workspace_service.as_ref().ok_or_else(|| {
        RuntimeError::ToolFailed("flow.spawn: workspace service is unavailable".into())
    })?;
    service
        .allocate(
            policy,
            session_id.expect("validated managed workspace session"),
            &run_id.0.to_string(),
            ctx.workspace.as_ref().map(|binding| binding.path.as_path()),
        )
        .map_err(|error| RuntimeError::ToolFailed(format!("flow.spawn: {error}")))
}

struct WorkspaceFinalizeGuard {
    ctx: ToolCtx,
    binding: Option<WorkspaceBinding>,
    session_id: Option<String>,
    run_id: FlowRunId,
    state_projection: Option<Arc<Mutex<Option<WorkspaceState>>>>,
    error_projection: Option<Arc<Mutex<Option<String>>>>,
}

impl WorkspaceFinalizeGuard {
    fn new(
        ctx: &ToolCtx,
        binding: Option<WorkspaceBinding>,
        session_id: Option<String>,
        run_id: FlowRunId,
    ) -> Self {
        Self {
            ctx: ctx.clone(),
            binding,
            session_id,
            run_id,
            state_projection: None,
            error_projection: None,
        }
    }

    fn with_projections(
        mut self,
        state_projection: Arc<Mutex<Option<WorkspaceState>>>,
        error_projection: Arc<Mutex<Option<String>>>,
    ) -> Self {
        self.state_projection = Some(state_projection);
        self.error_projection = Some(error_projection);
        self
    }

    fn binding(&self) -> Option<&WorkspaceBinding> {
        self.binding.as_ref()
    }
}

impl Drop for WorkspaceFinalizeGuard {
    fn drop(&mut self) {
        finalize_workspace(
            &self.ctx,
            self.binding.as_ref(),
            self.session_id.as_deref(),
            &self.run_id,
            self.state_projection.as_ref(),
            self.error_projection.as_ref(),
        );
    }
}

fn finalize_workspace(
    ctx: &ToolCtx,
    binding: Option<&WorkspaceBinding>,
    session_id: Option<&str>,
    run_id: &FlowRunId,
    state_projection: Option<&Arc<Mutex<Option<WorkspaceState>>>>,
    error_projection: Option<&Arc<Mutex<Option<String>>>>,
) {
    let Some(binding) = binding else {
        return;
    };
    let service = ctx.flow_workspace_service.as_ref();
    let result = service
        .ok_or_else(|| "workspace service is unavailable".to_string())
        .and_then(|service| {
            service
                .finalize(
                    binding,
                    session_id.unwrap_or_default(),
                    &run_id.0.to_string(),
                )
                .map_err(|error| error.to_string())
        });
    let (state, cleanup_error) = match result {
        Ok(outcome) => {
            let record = match outcome {
                WorkspaceFinalizeOutcome::Released(record)
                | WorkspaceFinalizeOutcome::Referenced(record)
                | WorkspaceFinalizeOutcome::Dirty(record)
                | WorkspaceFinalizeOutcome::Retained(record)
                | WorkspaceFinalizeOutcome::AlreadyReleased(record) => record,
            };
            (record.lifecycle_state(), None)
        }
        Err(error) => (
            service
                .and_then(|service| service.persisted_state(binding))
                .unwrap_or_else(|| WorkspaceState::Unknown("unknown".into())),
            Some(error),
        ),
    };
    if let Some(projection) = state_projection {
        *projection.lock().unwrap() = Some(state.clone());
    }
    if let Some(projection) = error_projection {
        *projection.lock().unwrap() = cleanup_error.clone();
    }
    if let Some(sink) = &ctx.events {
        sink.emit(Event::WorkspaceLifecycle {
            run_id: run_id.clone(),
            workspace_id: binding.workspace_id.clone(),
            path: binding.path.display().to_string(),
            state: state.as_str().into(),
            cleanup_error,
        });
    }
}

struct PreparedFlowAgent {
    flow: atman_rt::ast::FlowDecl,
    flow_id: crate::source_program::FlowId,
    program: crate::source_program::LinkedProgram,
}

async fn prepare_flow_agent(
    flow_ref: &str,
    expected_version: Option<&str>,
    ctx: &ToolCtx,
) -> Result<PreparedFlowAgent, RuntimeError> {
    let (file_part, flow_name) = match flow_ref.split_once('@') {
        Some((file, name)) => (file, Some(name)),
        None => (flow_ref, None),
    };
    let path = resolve_flow_path(file_part, ctx).await?;
    let program =
        crate::source_program::load_program(&path, &super::flow_source::source_roots_for_ctx(ctx))
            .map_err(|error| RuntimeError::ToolFailed(format!("flow.spawn: {error:#}")))?;
    let actual_version = format!("blake3:{}", program.closure_digest());
    if expected_version.is_some_and(|version| version != actual_version) {
        return Err(RuntimeError::ToolFailed(format!(
            "flow.spawn: stale version for `{flow_ref}`; search again"
        )));
    }
    let selected_name = match flow_name {
        Some(name) => Some(name),
        None => program
            .entry_file()
            .flows
            .iter()
            .find(|flow| flow.name.name != "describe")
            .map(|flow| flow.name.name.as_str()),
    };
    let flow_id = selected_name
        .and_then(|name| program.entry_flow(name))
        .ok_or_else(|| {
            RuntimeError::ToolFailed(format!(
                "flow.spawn: target flow not found in {}",
                path.display()
            ))
        })?;
    let flow = program
        .flow(&flow_id)
        .expect("entry flow ID resolves to a declaration")
        .clone();
    Ok(PreparedFlowAgent {
        flow,
        flow_id,
        program,
    })
}

async fn register_prepared_identity(
    prepared: &PreparedFlowAgent,
    ctx: &ToolCtx,
    child_run_id: &FlowRunId,
    invocation: crate::flow_authority::InvocationKind,
    workspace: crate::flow_authority::ChildWorkspaceAuthority,
) -> Result<(Arc<crate::flow_authority::FlowIdentity>, FlowLifecycleGuard), RuntimeError> {
    let registry = ctx.flow_registry.as_ref().ok_or_else(|| {
        RuntimeError::ToolFailed("flow.spawn: trusted flow registry is unavailable".into())
    })?;
    let parent = ctx.flow_identity.as_ref().ok_or_else(|| {
        RuntimeError::ToolFailed("flow.spawn: trusted parent flow identity is unavailable".into())
    })?;
    registry
        .register_child_owned(
            &parent.run_id,
            child_run_id.clone(),
            invocation,
            crate::flow_authority::contract_allows_shell(prepared.flow.contract.as_ref()),
            workspace,
        )
        .await
}

fn spawned_workspace_authority(
    binding: Option<&WorkspaceBinding>,
) -> crate::flow_authority::ChildWorkspaceAuthority {
    match binding {
        Some(binding) => {
            crate::flow_authority::ChildWorkspaceAuthority::TrustedDelegation(binding.path.clone())
        }
        None => crate::flow_authority::ChildWorkspaceAuthority::Inherit,
    }
}

async fn run_sub_agent(args: ToolArgs, ctx: &ToolCtx) -> ToolResult {
    let flow = extract_flow(&args)?.unwrap_or_else(|| "subagent.at".to_string());
    let version = extract_flow_version(&args)?;
    let prepared = prepare_flow_agent(&flow, version.as_deref(), ctx).await?;
    if crate::goal::is_managed(&prepared.flow) {
        let spawned = run_sub_agent_async(args, ctx, false).await?;
        let Value::Struct(fields) = &spawned else {
            return Ok(spawned);
        };
        let handle = fields
            .iter()
            .find_map(|(key, value)| match value {
                Value::Str(handle) if key == "handle" => Some(handle.clone()),
                _ => None,
            })
            .ok_or_else(|| RuntimeError::ToolFailed("managed agent handle missing".into()))?;
        let entry = ctx
            .flow_registry
            .as_ref()
            .expect("spawn registered")
            .lookup(&handle)?;
        struct EnableResults(Option<Arc<crate::agent_results::ResultRoute>>);
        impl Drop for EnableResults {
            fn drop(&mut self) {
                if let Some(route) = &self.0 {
                    route.enable();
                }
            }
        }
        let _enable_results = EnableResults(entry.result_route.get().cloned());
        let control = entry
            .goal_control
            .get()
            .expect("managed goal installed before spawn");
        let mut changes = control.subscribe();
        let mut events = entry.stream_tx.subscribe();
        loop {
            let snapshot = control.snapshot();
            if snapshot.goal.as_ref().is_some_and(|g| {
                g.status == crate::memory::goal::GoalStatus::Paused
                    && (g
                        .pause
                        .as_ref()
                        .is_none_or(|p| p.actor != crate::memory::goal::GoalActor::Agent)
                        || !control.turn_running())
            }) || snapshot.paused_by.is_some()
                || !entry.status.lock().unwrap().is_running()
            {
                let output = entry
                    .result_route
                    .get()
                    .map(|route| route.finish_sync().unwrap_or_default())
                    .unwrap_or_else(|| entry.output());
                return Ok(Value::Struct(vec![
                    ("handle".into(), Value::Str(handle)),
                    (
                        "goal_state".into(),
                        Value::from_json(
                            serde_json::to_value(snapshot)
                                .map_err(|e| RuntimeError::ToolFailed(e.to_string()))?,
                        ),
                    ),
                    ("output".into(), Value::Str(output)),
                ]));
            }
            tokio::select! {
                _ = ctx.cancel.cancelled() => return Err(RuntimeError::Cancelled("flow cancelled by user".into())),
                _ = changes.changed() => {},
                _ = events.recv() => {},
            }
        }
    }
    let flow_args = resolve_flow_arguments(&prepared.flow, &args)?;
    let inherit_context = should_inherit_context(&args);
    let run_id = FlowRunId::now();
    let policy = workspace_policy(&args)?;
    let session_id = workspace_session(ctx, policy)?;
    let workspace_guard = WorkspaceFinalizeGuard::new(
        ctx,
        allocate_workspace(ctx, policy, session_id.as_deref(), &run_id)?,
        session_id,
        run_id.clone(),
    );
    let (child_identity, _lifecycle_guard) = register_prepared_identity(
        &prepared,
        ctx,
        &run_id,
        crate::flow_authority::InvocationKind::SpawnSync,
        spawned_workspace_authority(workspace_guard.binding()),
    )
    .await?;
    let flow_registry = ctx.flow_registry.as_ref().expect("validated flow registry");
    let parent_run_id = ctx
        .flow_identity
        .as_ref()
        .expect("validated parent flow identity")
        .run_id
        .clone();
    let _block_guard = flow_registry
        .block_on_descendant_owned(&parent_run_id, &run_id)
        .await?;
    let mut child_ctx = match workspace_guard.binding().cloned() {
        Some(binding) => ctx.clone().with_workspace(binding),
        None => ctx.clone(),
    };
    child_ctx.flow_run_id = Some(run_id.clone());
    child_ctx.flow_identity = Some(child_identity);
    child_ctx.call_intent = None;
    child_ctx.watch_hub = Some(Arc::new(crate::watch::WatchHub::new()));
    child_ctx.agent_entry = None;
    child_ctx.result_route = None;
    child_ctx.child_results = Some(
        ctx.result_inbox()
            .map(|inbox| inbox.child())
            .unwrap_or_else(|| {
                crate::agent_results::ResultInbox::new(Arc::new(tokio::sync::watch::channel(0).0))
            }),
    );
    child_ctx.turn_id = Some(crate::event::TurnId::now());
    let child_messages = Arc::new(Mutex::new(Vec::new()));
    if inherit_context && let Some(parent) = &ctx.session_messages_handle {
        *child_messages.lock().unwrap() = inherited_context_snapshot(parent);
    }
    let result = run_prepared_flow_agent(
        prepared,
        flow_args,
        &child_ctx,
        run_id,
        child_messages,
        Arc::new(tokio::sync::Mutex::new(())),
        inherit_context,
    )
    .await;
    _lifecycle_guard
        .finish()
        .await
        .map_err(|error| RuntimeError::ToolFailed(error.to_string()))?;
    _block_guard
        .finish()
        .await
        .map_err(|error| RuntimeError::ToolFailed(error.to_string()))?;
    result
}

async fn run_sub_agent_async(args: ToolArgs, ctx: &ToolCtx, notify_parent: bool) -> ToolResult {
    // Use the first string-typed argument as a display label for the FlowEntry.
    let goal = match args.named("arguments") {
        Some(Value::Struct(fields)) => fields.iter().find_map(|(_, value)| match value {
            Value::Str(value) => Some(value.clone()),
            _ => None,
        }),
        _ => None,
    }
    .unwrap_or_default();
    let display_label = ctx
        .call_intent
        .as_ref()
        .map(|intent| intent.as_str().to_string())
        .unwrap_or_else(|| goal.clone());
    let inherit_context = should_inherit_context(&args);
    let flow_registry = ctx.flow_registry.clone().ok_or_else(|| {
        RuntimeError::ToolFailed("flow.spawn: no agent registry available on ctx".into())
    })?;

    let flow_ref = extract_flow(&args)?.unwrap_or_else(|| "subagent.at".to_string());
    let version = extract_flow_version(&args)?;
    let prepared = prepare_flow_agent(&flow_ref, version.as_deref(), ctx).await?;
    let flow_args = resolve_flow_arguments(&prepared.flow, &args)?;
    let model = flow_args
        .iter()
        .find_map(|(name, value)| match (name.as_str(), value) {
            ("model", Value::Str(model)) => Some(model.clone()),
            _ => None,
        })
        .or_else(|| {
            prepared
                .flow
                .params
                .iter()
                .find(|parameter| parameter.name.name == "model")
                .and_then(|parameter| match parameter.default.as_ref() {
                    Some(atman_rt::ast::Expr::Literal(atman_rt::ast::Literal::Str(model))) => {
                        Some(model.clone())
                    }
                    _ => None,
                })
        })
        .unwrap_or_default();

    let handle = format!("agent_{}", uuid::Uuid::now_v7().simple());
    let child_run_id = FlowRunId::now();
    let policy = workspace_policy(&args)?;
    let session_id = workspace_session(ctx, policy)?;
    let mut workspace_guard = WorkspaceFinalizeGuard::new(
        ctx,
        allocate_workspace(ctx, policy, session_id.as_deref(), &child_run_id)?,
        session_id.clone(),
        child_run_id.clone(),
    );
    let (child_identity, lifecycle_guard) = register_prepared_identity(
        &prepared,
        ctx,
        &child_run_id,
        crate::flow_authority::InvocationKind::SpawnAsync,
        spawned_workspace_authority(workspace_guard.binding()),
    )
    .await?;
    let workspace = workspace_guard.binding().cloned();
    let entry = flow_registry.create_entry_with_workspace_label(
        handle.clone(),
        goal,
        display_label,
        model,
        child_run_id.clone(),
        workspace.clone(),
    );
    if let Some(inbox) = ctx.result_inbox() {
        let _ = entry
            .result_route
            .set(Arc::new(inbox.route(handle.clone(), notify_parent)));
    }
    if crate::goal::is_managed(&prepared.flow) {
        let parent = ctx
            .goal_control
            .clone()
            .or_else(|| ctx.session_runtime.as_ref().map(|s| s.goal_control.clone()))
            .ok_or_else(|| {
                RuntimeError::ToolFailed("managed subagent requires a session goal context".into())
            })?;
        let objective = invocation_user_message(&prepared.flow, &flow_args)?
            .unwrap_or_else(|| entry.goal.clone());
        let control = parent
            .child(
                entry.handle.clone(),
                objective,
                ctx.session_dir
                    .as_deref()
                    .filter(|p| !p.as_os_str().is_empty()),
            )
            .map_err(|e| RuntimeError::ToolFailed(format!("child goal: {e}")))?;
        let _ = entry.goal_control.set(control);
    }
    workspace_guard = workspace_guard.with_projections(
        Arc::clone(&entry.workspace_state),
        Arc::clone(&entry.cleanup_error),
    );
    if inherit_context {
        if let Some(parent) = &ctx.session_messages_handle {
            let snapshot = inherited_context_snapshot(parent);
            *entry.messages.lock().unwrap() = snapshot;
        }
    }

    let task_registry = ctx.task_registry.clone();
    let task_id = task_registry.as_ref().map(|tr| {
        tr.register_flow_with_run_id(
            entry.display_label.clone(),
            handle.clone(),
            session_id.clone().unwrap_or_default(),
            entry.cancel.clone(),
            workspace
                .as_ref()
                .map(|binding| binding.workspace_id.clone()),
            child_run_id.clone(),
        )
    });

    let entry_clone = Arc::clone(&entry);
    let ctx_clone = ctx.clone();
    let parent_stream_tx = ctx.stream_tx.clone();
    let child_run_id_str = child_run_id.0.to_string();
    let tool_use_id = ctx.tool_use_id.clone();
    tokio::spawn(async move {
        let _lifecycle_guard = lifecycle_guard;
        let _workspace_guard = workspace_guard;
        // Send SubAgentStarted so the TUI creates a SubAgentActivity item and
        // registers child_run_id in sub_agent_run_ids for frame routing.
        if let Some(tx) = &parent_stream_tx {
            let _ = tx.send(crate::stream::StreamFrame::SubAgentStarted {
                handle: entry_clone.handle.clone(),
                tool_use_id,
                goal: entry_clone.display_label.clone(),
                child_run_id: child_run_id_str.clone(),
                model: entry_clone.model.clone(),
            });
        }

        // Replace ctx.cancel with entry.cancel so flow.kill can actually cancel
        // the sub-agent's flow execution. Pass entry into ctx so the DSL runtime
        // can write output/messages/iteration synchronously during LLM calls.
        // Bind the sub-agent's own compact_lock so it can compact its segment
        // independently.
        let mut ctx_for_flow = ctx_clone;
        ctx_for_flow.cancel = entry_clone.cancel.clone();
        ctx_for_flow.call_intent = None;
        ctx_for_flow.agent_entry = Some(Arc::clone(&entry_clone));
        ctx_for_flow.goal_control = entry_clone.goal_control.get().cloned();
        ctx_for_flow.watch_hub = Some(
            ctx_for_flow
                .goal_control
                .as_ref()
                .map(|control| control.watch_hub.clone())
                .unwrap_or_else(|| Arc::new(crate::watch::WatchHub::new())),
        );
        ctx_for_flow.result_route = entry_clone.result_route.get().cloned();
        ctx_for_flow.child_results = Some(
            ctx_for_flow
                .goal_control
                .as_ref()
                .map(|control| control.child_results.clone())
                .unwrap_or_else(|| {
                    ctx_for_flow
                        .result_inbox()
                        .map(|inbox| inbox.child())
                        .unwrap_or_else(|| {
                            crate::agent_results::ResultInbox::new(Arc::new(
                                tokio::sync::watch::channel(0).0,
                            ))
                        })
                }),
        );
        ctx_for_flow.turn_id = Some(crate::event::TurnId::now());
        ctx_for_flow.goal_resume_allowed = false;
        ctx_for_flow.flow_run_id = Some(child_run_id.clone());
        ctx_for_flow.flow_identity = Some(child_identity);
        ctx_for_flow.compact_lock_handle = Some(Arc::clone(&entry_clone.compact_lock));
        if let Some(binding) = entry_clone.workspace.clone() {
            ctx_for_flow = ctx_for_flow.with_workspace(binding);
        }

        let result = run_prepared_flow_agent(
            prepared,
            flow_args,
            &ctx_for_flow,
            child_run_id.clone(),
            Arc::clone(&entry_clone.messages),
            Arc::clone(&entry_clone.compact_lock),
            inherit_context,
        )
        .await;
        let killed = entry_clone.cancel.is_cancelled();
        let status = match &result {
            _ if killed => FlowRunStatus::Killed {
                ended_at: chrono::Utc::now(),
            },
            Ok(Value::Str(s)) => FlowRunStatus::Ok {
                ended_at: chrono::Utc::now(),
                final_text: s.clone(),
            },
            Ok(_) => FlowRunStatus::Ok {
                ended_at: chrono::Utc::now(),
                final_text: String::new(),
            },
            Err(e) => FlowRunStatus::Err {
                ended_at: chrono::Utc::now(),
                message: e.to_string(),
            },
        };

        entry_clone.finish(status.clone());
        if let Some(route) = entry_clone.result_route.get() {
            route.wake_receiver();
        }

        // Send SubAgentDone so the TUI updates the SubAgentActivity item.
        if let Some(tx) = &parent_stream_tx {
            let final_text = match &status {
                FlowRunStatus::Ok { final_text, .. } => final_text.clone(),
                _ => String::new(),
            };
            let _ = tx.send(crate::stream::StreamFrame::SubAgentDone {
                handle: entry_clone.handle.clone(),
                status: status.kind_str().to_string(),
                final_text,
            });
        }

        if let (Some(tr), Some(tid)) = (&task_registry, &task_id) {
            let ts = if killed {
                crate::task_registry::TaskStatus::Killed
            } else {
                match result {
                    Ok(_) => crate::task_registry::TaskStatus::Ok,
                    Err(_) => crate::task_registry::TaskStatus::Err,
                }
            };
            tr.finish(tid, ts);
        }
    });

    let mut fields = vec![
        ("handle".into(), Value::Str(handle)),
        ("status".into(), Value::Str("running".into())),
    ];
    if let Some(binding) = workspace {
        fields.push(("workspace_id".into(), Value::Str(binding.workspace_id)));
        fields.push((
            "workspace_path".into(),
            Value::Str(binding.path.display().to_string()),
        ));
        fields.push((
            "workspace_state".into(),
            Value::Str(WorkspaceState::Active.as_str().into()),
        ));
    }
    Ok(Value::Struct(fields))
}

pub struct AgentStatus;
impl Tool for AgentStatus {
    fn name(&self) -> &str {
        "flow.status"
    }
    fn tier(&self) -> Tier {
        Tier::Zero
    }
    fn description(&self) -> Option<&str> {
        Some(
            "Observe flow state without starting inactive execution. Persistent instances return revision, execution pauses, and a receipt-bound observation. Active timing is monotonic since admission only when this host observed the start; otherwise it is unknown. Last execution events are not heartbeats or proof of a stall. Optional request_id reads only this sender's own delivery and consumed turn lease; acceptance or consumption does not prove completion. Control-authorized readers also receive the pending input count, which recover may release.",
        )
    }
    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "handle": {"type": "string", "description": instance::HANDLE_DESCRIPTION},
                "request_id": {"type": "string", "format": "uuid", "description": "Optional request ID returned by this sender's flow.interject. Does not accept another sender's request or a spawn creation ID."}
            },
            "required": ["handle"]
        })
    }
    fn scheduling_claims(
        &self,
        args: &ToolArgs,
        ctx: &ToolCtx,
    ) -> Result<SchedulingClaims, RuntimeError> {
        flow_handle_scheduling_claim(args, ctx, AccessMode::Read)
    }
    fn invocation_provenance(
        &self,
        args: &ToolArgs,
        ctx: &ToolCtx,
    ) -> Result<crate::permission::ResourceProvenance, RuntimeError> {
        super::flow_access_gate::provenance_for_handle(
            args,
            ctx,
            "handle",
            Some(0),
            &[crate::flow_store::access::FlowAction::Discover],
        )
    }
    fn call<'a>(&'a self, args: ToolArgs, ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
        Box::pin(async move {
            let handle = extract_string(&args, "handle", 0)?;
            let request = match args.named("request_id") {
                None => None,
                Some(Value::Str(id)) => Some(
                    Uuid::parse_str(id)
                        .map_err(|error| RuntimeError::ToolFailed(error.to_string()))?,
                ),
                _ => {
                    return Err(RuntimeError::ToolFailed(
                        "flow.status: request_id must be a UUID".into(),
                    ));
                }
            };
            if request.is_some_and(|id| id.is_nil()) {
                return Err(RuntimeError::ToolFailed(
                    "flow.status: request_id must not be nil".into(),
                ));
            }
            if let Some(target) = instance::resolve(&handle, ctx)? {
                return target.status(handle, request).await;
            }
            if request.is_some() {
                return Err(RuntimeError::ToolFailed(
                    "flow.status: request observation requires a persistent instance".into(),
                ));
            }
            let reg = ctx
                .flow_registry
                .clone()
                .ok_or_else(|| RuntimeError::ToolFailed("flow.status: no agent registry".into()))?;
            let entry = reg.lookup(&handle)?;
            let st = entry.status.lock().unwrap().clone();
            let goal = entry.goal.clone();
            let mut fields = vec![
                ("handle".into(), Value::Str(handle)),
                ("status".into(), Value::Str(st.kind_str().into())),
                ("goal".into(), Value::Str(goal)),
            ];
            if let Some(control) = entry.goal_control.get() {
                fields.push((
                    "goal_state".into(),
                    Value::from_json(
                        serde_json::to_value(control.snapshot())
                            .map_err(|e| RuntimeError::ToolFailed(e.to_string()))?,
                    ),
                ));
            }
            if let FlowRunStatus::Err { message, .. } = &st {
                fields.push(("error".into(), Value::Str(message.clone())));
            }
            if let Some(binding) = &entry.workspace {
                fields.push((
                    "workspace_id".into(),
                    Value::Str(binding.workspace_id.clone()),
                ));
                fields.push((
                    "workspace_path".into(),
                    Value::Str(binding.path.display().to_string()),
                ));
                if let Some(state) = entry.workspace_state.lock().unwrap().clone() {
                    fields.push(("workspace_state".into(), Value::Str(state.as_str().into())));
                }
                if let Some(error) = entry.cleanup_error.lock().unwrap().clone() {
                    fields.push(("cleanup_error".into(), Value::Str(error)));
                }
            }
            Ok(Value::Struct(fields))
        })
    }
}

pub struct FlowResult;
impl Tool for FlowResult {
    fn name(&self) -> &str {
        "flow.result"
    }
    fn tier(&self) -> Tier {
        Tier::Zero
    }
    fn description(&self) -> Option<&str> {
        Some(
            "Read a durable entry result from a persistent flow instance. Omit turn for the latest completed entry; otherwise pass its turn UUID. Returns a completion with outcome, typed result, and receipt, or null if no matching completion exists. Ordinary returns do not become final answers. Process-local values are explicitly unavailable for restoration.",
        )
    }
    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object", "properties": {
                "handle": {"type": "string", "description": instance::HANDLE_DESCRIPTION},
                "turn": {"type": "string", "description": "Exact turn UUID. Omit to read the most recent completion."}
            }, "required": ["handle"], "additionalProperties": false
        })
    }
    fn scheduling_claims(
        &self,
        args: &ToolArgs,
        ctx: &ToolCtx,
    ) -> Result<SchedulingClaims, RuntimeError> {
        flow_handle_scheduling_claim(args, ctx, AccessMode::Read)
    }
    fn invocation_provenance(
        &self,
        args: &ToolArgs,
        ctx: &ToolCtx,
    ) -> Result<crate::permission::ResourceProvenance, RuntimeError> {
        super::flow_access_gate::provenance_for_handle(
            args,
            ctx,
            "handle",
            Some(0),
            &[crate::flow_store::access::FlowAction::ReadOutput],
        )
    }
    fn call<'a>(&'a self, args: ToolArgs, ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
        Box::pin(async move {
            let handle = extract_string(&args, "handle", 0)?;
            let turn = match args.named("turn") {
                None => None,
                Some(Value::Str(id)) => Some(TurnId::new(
                    uuid::Uuid::parse_str(id)
                        .map_err(|error| RuntimeError::ToolFailed(error.to_string()))?
                        .into(),
                )),
                _ => {
                    return Err(RuntimeError::ToolFailed(
                        "flow.result: turn must be a UUID string".into(),
                    ));
                }
            };
            let target = instance::resolve(&handle, ctx)?.ok_or_else(|| {
                RuntimeError::ToolFailed(
                    "flow.result requires a persistent instance binding".into(),
                )
            })?;
            target.result(turn).await
        })
    }
}

pub struct AgentOutput;
impl Tool for AgentOutput {
    fn name(&self) -> &str {
        "flow.output"
    }
    fn tier(&self) -> Tier {
        Tier::Zero
    }
    fn description(&self) -> Option<&str> {
        Some(
            "Read flow output with a character cursor (local or remote Host via `host` or `<host>:<session_id>/<instance_id>`). Persistent instances expose committed public final answers.",
        )
    }
    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "handle": {"type": "string", "description": instance::HANDLE_DESCRIPTION},
                "host": {"type": "string", "description": "Optional configured remote Host alias from hosts.toml (or prefix handle with `<host>:`)."},
                "cursor": {"type": "integer", "default": 0},
                "limit": {"type": "integer", "default": 4096}
            },
            "required": ["handle"]
        })
    }
    fn scheduling_claims(
        &self,
        args: &ToolArgs,
        ctx: &ToolCtx,
    ) -> Result<SchedulingClaims, RuntimeError> {
        flow_handle_scheduling_claim(args, ctx, AccessMode::Read)
    }
    fn invocation_provenance(
        &self,
        args: &ToolArgs,
        ctx: &ToolCtx,
    ) -> Result<crate::permission::ResourceProvenance, RuntimeError> {
        let explicit_host = args.named("host").and_then(|v| match v {
            Value::Str(s) => Some(s.as_str()),
            _ => None,
        });
        if let Ok(handle) = extract_string(args, "handle", 0)
            && let Ok(Some((host, sid, _))) =
                crate::remote_host::parse_remote_handle(&handle, explicit_host)
        {
            return super::flow_access_gate::provenance_for_remote_host(
                ctx,
                &host,
                Some(format!("{host}:{sid}")),
                None,
                &[crate::flow_store::access::FlowAction::ReadOutput],
            );
        }
        super::flow_access_gate::provenance_for_handle(
            args,
            ctx,
            "handle",
            Some(0),
            &[crate::flow_store::access::FlowAction::ReadOutput],
        )
    }
    fn call<'a>(&'a self, args: ToolArgs, ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
        Box::pin(async move {
            let handle = extract_string(&args, "handle", 0)?;
            let explicit_host = args.named("host").and_then(|v| match v {
                Value::Str(s) => Some(s.as_str()),
                _ => None,
            });
            let cursor = args
                .named("cursor")
                .and_then(|v| {
                    if let Value::Int(n) = v {
                        Some(*n)
                    } else {
                        None
                    }
                })
                .unwrap_or(0)
                .max(0) as usize;
            let limit = args
                .named("limit")
                .and_then(|v| {
                    if let Value::Int(n) = v {
                        Some(*n)
                    } else {
                        None
                    }
                })
                .unwrap_or(4096)
                .max(1) as usize;

            if let Some((host, sid, maybe_iid)) =
                crate::remote_host::parse_remote_handle(&handle, explicit_host)
                    .map_err(|e| RuntimeError::ToolFailed(format!("flow.output: {e:#}")))?
            {
                if let Ok(Some(client)) = ctx.instance_client()
                    && !client.allows_scope(
                        &crate::flow_store::access::AccessTarget::RemoteHost(host.clone()),
                        crate::flow_store::access::FlowAction::ReadOutput,
                    )
                {
                    return Err(RuntimeError::ToolFailed(format!(
                        "flow.output: permission denied for remote host `{host}`"
                    )));
                }
                let hosts_path =
                    crate::remote_host::resolve_hosts_path(ctx.remote_hosts_path.as_deref())
                        .map_err(|e| RuntimeError::ToolFailed(format!("flow.output: {e:#}")))?;
                let alias = host.clone();
                let entry = tokio::task::spawn_blocking(move || {
                    crate::remote_host::load_host_entry_at(&hosts_path, &alias)
                })
                .await
                .map_err(|e| RuntimeError::ToolFailed(format!("flow.output: {e}")))?
                .map_err(|e| RuntimeError::ToolFailed(format!("flow.output: {e:#}")))?;
                let remote = crate::remote_host::RemoteHostClient::connect(&entry)
                    .await
                    .map_err(|e| RuntimeError::ToolFailed(format!("flow.output: {e:#}")))?;
                let iid = match maybe_iid {
                    Some(id) => id,
                    None => remote
                        .resolve_default_flow(sid)
                        .await
                        .map_err(|e| RuntimeError::ToolFailed(format!("flow.output: {e:#}")))?,
                };
                let remote_out = remote
                    .read_output(sid, iid)
                    .await
                    .map_err(|e| RuntimeError::ToolFailed(format!("flow.output: {e:#}")))?;
                let output = remote_out.output.unwrap_or_default();
                let chunk = output.chars().skip(cursor).take(limit).collect::<String>();
                let next_cursor = cursor + chunk.chars().count();
                let eof = next_cursor >= output.chars().count();
                return Ok(Value::Struct(vec![
                    ("host".into(), Value::Str(remote_out.host)),
                    ("handle".into(), Value::Str(remote_out.handle)),
                    ("status".into(), Value::Str(remote_out.status)),
                    ("chunk".into(), Value::Str(chunk)),
                    ("cursor".into(), Value::Int(cursor as i64)),
                    ("next_cursor".into(), Value::Int(next_cursor as i64)),
                    ("eof".into(), Value::Bool(eof)),
                ]));
            }

            let output = if let Some(target) = instance::resolve(&handle, ctx)? {
                target.output().await?
            } else {
                let reg = ctx.flow_registry.as_ref().ok_or_else(|| {
                    RuntimeError::ToolFailed("flow.output: no agent registry".into())
                })?;
                reg.lookup(&handle)?.output()
            };
            let chunk = output.chars().skip(cursor).take(limit).collect::<String>();
            let next_cursor = cursor + chunk.chars().count();
            let eof = next_cursor >= output.chars().count();
            Ok(Value::Struct(vec![
                ("handle".into(), Value::Str(handle)),
                ("chunk".into(), Value::Str(chunk)),
                ("cursor".into(), Value::Int(cursor as i64)),
                ("next_cursor".into(), Value::Int(next_cursor as i64)),
                ("eof".into(), Value::Bool(eof)),
            ]))
        })
    }
}

pub struct AgentKill;
impl Tool for AgentKill {
    fn name(&self) -> &str {
        "flow.kill"
    }
    fn tier(&self) -> Tier {
        Tier::Four
    }
    fn description(&self) -> Option<&str> {
        Some(
            "Cancel flow execution by handle. Persistent instances require expected_revision from flow.status and remain addressable after cleanup.",
        )
    }
    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "handle": {"type": "string", "description": instance::HANDLE_DESCRIPTION},
                "expected_revision": {"type": "integer", "minimum": 0},
                "request_id": {"type": "string", "description": "Stable UUID for identical persistent control retries. Returned when omitted."}
            },
            "required": ["handle"]
        })
    }
    fn scheduling_claims(
        &self,
        args: &ToolArgs,
        ctx: &ToolCtx,
    ) -> Result<SchedulingClaims, RuntimeError> {
        flow_handle_scheduling_claim(args, ctx, AccessMode::Exclusive)
    }
    fn invocation_provenance(
        &self,
        args: &ToolArgs,
        ctx: &ToolCtx,
    ) -> Result<crate::permission::ResourceProvenance, RuntimeError> {
        super::flow_access_gate::provenance_for_handle(
            args,
            ctx,
            "handle",
            Some(0),
            &[crate::flow_store::access::FlowAction::Control],
        )
    }
    fn call<'a>(&'a self, args: ToolArgs, ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
        Box::pin(async move {
            let handle = extract_string(&args, "handle", 0)?;
            if let Some(target) = instance::resolve(&handle, ctx)? {
                return target.cancel(&args).await;
            }
            let reg = ctx
                .flow_registry
                .clone()
                .ok_or_else(|| RuntimeError::ToolFailed("flow.kill: no agent registry".into()))?;
            let entry = reg.lookup(&handle)?;
            entry.cancel.cancel();
            Ok(Value::Unit)
        })
    }
}

pub struct FlowClose;
impl Tool for FlowClose {
    fn name(&self) -> &str {
        "flow.close"
    }
    fn tier(&self) -> Tier {
        Tier::Four
    }
    fn description(&self) -> Option<&str> {
        Some(
            "Close a persistent flow instance. Rejects new input, cancels execution, and stops its resources. Returns an acceptance receipt; flow.status reports closing until cleanup finishes. History remains readable and other instances keep running.",
        )
    }
    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "handle": {"type": "string", "description": instance::HANDLE_DESCRIPTION},
                "expected_revision": {"type": "integer", "minimum": 0},
                "request_id": {"type": "string", "description": "Stable UUID for identical persistent control retries. Returned when omitted."}
            },
            "required": ["handle", "expected_revision"]
        })
    }
    fn scheduling_claims(
        &self,
        args: &ToolArgs,
        ctx: &ToolCtx,
    ) -> Result<SchedulingClaims, RuntimeError> {
        flow_handle_scheduling_claim(args, ctx, AccessMode::Exclusive)
    }
    fn invocation_provenance(
        &self,
        args: &ToolArgs,
        ctx: &ToolCtx,
    ) -> Result<crate::permission::ResourceProvenance, RuntimeError> {
        super::flow_access_gate::provenance_for_handle(
            args,
            ctx,
            "handle",
            Some(0),
            &[crate::flow_store::access::FlowAction::Control],
        )
    }
    fn call<'a>(&'a self, args: ToolArgs, ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
        Box::pin(async move {
            let handle = extract_string(&args, "handle", 0)?;
            instance::resolve(&handle, ctx)?
                .ok_or_else(|| {
                    RuntimeError::ToolFailed(
                        "flow.close requires persistent instance ownership".into(),
                    )
                })?
                .close(&args)
                .await
        })
    }
}

pub struct FlowInterject;
impl Tool for FlowInterject {
    fn name(&self) -> &str {
        "flow.interject"
    }
    fn tier(&self) -> Tier {
        Tier::Two
    }
    fn approval_level(&self, _args: &ToolArgs, _ctx: &ToolCtx) -> ApprovalLevel {
        ApprovalLevel::Approve
    }
    fn description(&self) -> Option<&str> {
        Some(
            "Interject a text message into a FlowRun (same-session or cross-session/cross-project) by handle. \
             L1 (nudge): inject text into context, flow continues. \
             L2 (course_correct): inject text, cancel current LLM call, flow continues with correction. \
             L3 (redirect): cancel current LLM call, redirect to a different flow. \
             L4 (hard_stop): kill the FlowRun immediately. \
             Legacy sessions accept handle \"root\" for the main agent. \
             Persistent instances accept L1 through their durable inbox at a model boundary or the next turn; L4 requires expected_revision. L2/L3 are not supported for persistent instances. \
             For persistent L1 interjections to another flow, watch_reply defaults to true: a one-shot final_answer watcher is registered before sending so the target's final answer is automatically delivered back to this flow without polling.",
        )
    }
    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "handle": {"type": "string", "description": instance::HANDLE_DESCRIPTION},
                "host": {"type": "string", "description": "Optional configured remote Host alias from hosts.toml (or prefix handle with `<host>:`)."},
                "text": {"type": "string", "description": "Interjection text."},
                "level": {"type": "string", "enum": ["l1_nudge", "l2_course_correct", "l3_redirect", "l4_hard_stop"], "default": "l1_nudge", "description": "Interjection level."},
                "redirect_target": {"type": "string", "description": "Required for L3 redirect: the flow to redirect to."},
                "delivery": {"type": "string", "enum": ["at_boundary", "next_turn"], "default": "at_boundary"},
                "watch_reply": {"type": "boolean", "default": true, "description": "Automatically register a one-shot final_answer watcher on the target flow before sending so its reply is delivered back automatically (local or remote Host)."},
                "scope": super::task_scope::reference_schema(),
                "request_id": {"type": "string", "description": "Stable UUID for a persistent send; reuse only for an identical retry."},
                "expected_revision": {"type": "integer", "minimum": 0}
            },
            "required": ["handle", "text"]
        })
    }
    fn scheduling_claims(
        &self,
        args: &ToolArgs,
        ctx: &ToolCtx,
    ) -> Result<SchedulingClaims, RuntimeError> {
        flow_handle_scheduling_claim(args, ctx, AccessMode::Exclusive)
    }
    fn preview_call<'a>(
        &'a self,
        args: &'a ToolArgs,
        _ctx: &'a ToolCtx,
    ) -> BoxFut<'a, Option<String>> {
        Box::pin(async move {
            let text = args
                .named("text")
                .or_else(|| args.positional(1).ok())
                .and_then(|v| match v {
                    Value::Str(s) => Some(s.as_str()),
                    _ => None,
                })?;
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return None;
            }
            let preview: String = trimmed.chars().take(400).collect();
            Some(if trimmed.chars().count() > 400 {
                format!("{preview}…")
            } else {
                preview
            })
        })
    }
    fn invocation_provenance(
        &self,
        args: &ToolArgs,
        ctx: &ToolCtx,
    ) -> Result<crate::permission::ResourceProvenance, RuntimeError> {
        use crate::flow_store::access::{AccessTarget, FlowAction};
        let explicit_host = args.named("host").and_then(|v| match v {
            Value::Str(s) => Some(s.as_str()),
            _ => None,
        });
        if let Ok(handle) = extract_string(args, "handle", 0)
            && let Ok(Some((host, sid, _))) =
                crate::remote_host::parse_remote_handle(&handle, explicit_host)
        {
            let watch = !matches!(args.named("watch_reply"), Some(Value::Bool(false)));
            let actions: &[FlowAction] = if watch {
                &[FlowAction::Send, FlowAction::Watch]
            } else {
                &[FlowAction::Send]
            };
            return super::flow_access_gate::provenance_for_remote_host(
                ctx,
                &host,
                Some(format!("{host}:{sid}")),
                None,
                actions,
            );
        }
        if matches!(args.named("level"), Some(Value::Str(level)) if level == "l4_hard_stop") {
            return super::flow_access_gate::provenance_for_handle(
                args,
                ctx,
                "handle",
                Some(0),
                &[FlowAction::Control],
            );
        }
        let explicit_watch = match args.named("watch_reply") {
            Some(Value::Bool(enabled)) => Some(*enabled),
            _ => None,
        };
        if explicit_watch == Some(false) {
            return super::flow_access_gate::provenance_for_handle(
                args,
                ctx,
                "handle",
                Some(0),
                &[FlowAction::Send],
            );
        }
        // When watch_reply is omitted (default true), request Send + Watch together whenever Send
        // is not already granted (so one approval authorizes both sending and receiving the reply),
        // while keeping existing Send-only grants working without an unexpected extra prompt.
        let need_watch = if explicit_watch == Some(true) {
            true
        } else if let Ok(Some(client)) = ctx.instance_client() {
            let handle = args
                .named("handle")
                .or_else(|| args.positional(0).ok())
                .and_then(|v| match v {
                    Value::Str(s) => Some(s.as_str()),
                    _ => None,
                });
            match handle.and_then(|h| client.resolve_address(h).ok()) {
                Some(target) if target != *client.source() => {
                    !client.allows_durable_scope(&AccessTarget::Flow(target), FlowAction::Send)
                }
                _ => false,
            }
        } else {
            false
        };
        if need_watch {
            super::flow_access_gate::provenance_for_handle(
                args,
                ctx,
                "handle",
                Some(0),
                &[FlowAction::Send, FlowAction::Watch],
            )
        } else {
            super::flow_access_gate::provenance_for_handle(
                args,
                ctx,
                "handle",
                Some(0),
                &[FlowAction::Send],
            )
        }
    }
    fn call<'a>(&'a self, args: ToolArgs, ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
        Box::pin(async move {
            let handle = extract_string(&args, "handle", 0)?;
            let text = extract_string(&args, "text", 1)?;
            let explicit_host = args.named("host").and_then(|v| match v {
                Value::Str(s) => Some(s.as_str()),
                _ => None,
            });
            if let Some((host, sid, maybe_iid)) =
                crate::remote_host::parse_remote_handle(&handle, explicit_host)
                    .map_err(|e| RuntimeError::ToolFailed(format!("flow.interject: {e:#}")))?
            {
                let failed = |msg: String| RuntimeError::ToolFailed(format!("flow.interject: {msg}"));
                if let Some(Value::Str(level)) = args.named("level")
                    && level != "l1_nudge"
                {
                    return Err(failed(
                        "remote Host interjections only support l1_nudge (remote control/hard_stop is disabled)".into(),
                    ));
                }
                let local_client = ctx.instance_client()?;
                if let Some(client) = local_client.as_ref()
                    && !client.allows_scope(
                        &crate::flow_store::access::AccessTarget::RemoteHost(host.clone()),
                        crate::flow_store::access::FlowAction::Send,
                    )
                {
                    return Err(failed(format!(
                        "permission denied for remote host `{host}`"
                    )));
                }
                let delivery = match args.named("delivery") {
                    Some(Value::Str(mode)) if mode == "next_turn" => {
                        crate::flow_store::inbox::DeliveryMode::NextTurn
                    }
                    Some(Value::Str(mode)) if mode == "at_boundary" => {
                        crate::flow_store::inbox::DeliveryMode::AtBoundary
                    }
                    None => crate::flow_store::inbox::DeliveryMode::AtBoundary,
                    _ => return Err(failed("delivery must be at_boundary or next_turn".into())),
                };
                let request_id = match args.named("request_id") {
                    Some(Value::Str(raw)) => uuid::Uuid::parse_str(raw.trim())
                        .map_err(|_| failed("request_id must be a valid UUID".into()))?,
                    None => uuid::Uuid::now_v7(),
                    _ => return Err(failed("request_id must be a UUID string".into())),
                };
                let watch_reply = !matches!(args.named("watch_reply"), Some(Value::Bool(false)));
                let hosts_path =
                    crate::remote_host::resolve_hosts_path(ctx.remote_hosts_path.as_deref())
                        .map_err(|e| failed(format!("{e:#}")))?;
                let alias = host.clone();
                let entry = tokio::task::spawn_blocking(move || {
                    crate::remote_host::load_host_entry_at(&hosts_path, &alias)
                })
                .await
                .map_err(|e| failed(e.to_string()))?
                .map_err(|e| failed(format!("{e:#}")))?;
                let remote = crate::remote_host::RemoteHostClient::connect(&entry)
                    .await
                    .map_err(|e| failed(format!("{e:#}")))?;
                let iid = match maybe_iid {
                    Some(id) => id,
                    None => remote
                        .resolve_default_flow(sid)
                        .await
                        .map_err(|e| failed(format!("{e:#}")))?,
                };
                let receipt = remote
                    .interject(sid, iid, &text, delivery, request_id)
                    .await
                    .map_err(|e| failed(format!("{e:#}")))?;
                let reply_watcher_id = if watch_reply
                    && let Some(client) = local_client.as_ref()
                {
                    let mut hasher = blake3::Hasher::new();
                    hasher.update(b"atman:remote-interject-final-answer-watch:v1:");
                    hasher.update(request_id.as_bytes());
                    let mut bytes = [0u8; 16];
                    bytes.copy_from_slice(&hasher.finalize().as_bytes()[..16]);
                    bytes[6] = (bytes[6] & 0x0f) | 0x50;
                    bytes[8] = (bytes[8] & 0x3f) | 0x80;
                    let watch_id = uuid::Uuid::from_bytes(bytes);
                    crate::remote_host::spawn_remote_reply_watcher(
                        client.weak_host(),
                        client.source().clone(),
                        entry,
                        sid,
                        iid,
                        receipt.baseline_publication_id,
                        watch_id,
                    );
                    Some(format!("w_{}", watch_id.simple()))
                } else {
                    None
                };
                return Ok(Value::from_json(serde_json::json!({
                    "host": receipt.host,
                    "handle": receipt.handle,
                    "request_id": receipt.request_id,
                    "delivery": receipt.status,
                    "reply_watcher_id": reply_watcher_id,
                })));
            }
            if let Some(target) = instance::resolve(&handle, ctx)? {
                return target.interject(&args, text).await;
            }
            if args.named("scope").is_some() {
                return Err(RuntimeError::ToolFailed(
                    "flow.interject: task scopes require a persistent instance".into(),
                ));
            }
            let level_str = args
                .named("level")
                .and_then(|v| {
                    if let Value::Str(s) = v {
                        Some(s.clone())
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| "l1_nudge".to_string());
            let level = match level_str.as_str() {
                "l2_course_correct" => crate::injection::InjectionLevel::L2CourseCorrect,
                "l3_redirect" => crate::injection::InjectionLevel::L3Redirect,
                "l4_hard_stop" => crate::injection::InjectionLevel::L4HardStop,
                _ => crate::injection::InjectionLevel::L1Nudge,
            };
            let redirect_target = args.named("redirect_target").and_then(|v| {
                if let Value::Str(s) = v {
                    Some(s.clone())
                } else {
                    None
                }
            });
            let reg = ctx.flow_registry.clone().ok_or_else(|| {
                RuntimeError::ToolFailed("flow.interject: no agent registry".into())
            })?;
            let entry = reg.lookup(&handle)?;
            let inj = crate::injection::Injection::with_level(
                crate::event::TurnId::now(),
                text,
                level,
                redirect_target,
            );
            entry.pending_injections.lock().unwrap().push(inj);
            entry.injection_notify.notify_one();
            Ok(Value::Unit)
        })
    }
}

fn extract_string(args: &ToolArgs, name: &str, pos: usize) -> Result<String, RuntimeError> {
    let value = match args.named(name) {
        Some(v) => v,
        None => args.positional(pos)?,
    };
    match value {
        Value::Str(s) => Ok(s.clone()),
        other => Err(RuntimeError::TypeMismatch {
            expected: "string".into(),
            actual: other.kind_name().into(),
        }),
    }
}

fn flow_handle_scheduling_claim(
    args: &ToolArgs,
    ctx: &ToolCtx,
    mode: AccessMode,
) -> Result<SchedulingClaims, RuntimeError> {
    let handle = extract_string(args, "handle", 0)?;
    let explicit_host = args.named("host").and_then(|v| match v {
        Value::Str(s) => Some(s.as_str()),
        _ => None,
    });
    if let Ok(Some((host, sid, _))) =
        crate::remote_host::parse_remote_handle(&handle, explicit_host)
    {
        return Ok(SchedulingClaims::declared([ResourceAccess::new(
            ResourceKey::Flow(format!("remote:{host}:{sid}")),
            mode,
        )]));
    }
    if let Some(target) = instance::resolve(&handle, ctx)? {
        return Ok(SchedulingClaims::declared([ResourceAccess::new(
            ResourceKey::Flow(target.resource_key()),
            mode,
        )]));
    }
    let Some(session_id) = ctx.session_id.as_deref().filter(|id| !id.is_empty()) else {
        return Ok(SchedulingClaims::opaque());
    };
    Ok(SchedulingClaims::declared([ResourceAccess::new(
        ResourceKey::Flow(format!("{session_id}:{handle}")),
        mode,
    )]))
}

async fn run_prepared_flow_agent(
    prepared: PreparedFlowAgent,
    flow_args: Vec<(String, Value)>,
    ctx: &ToolCtx,
    run_id: FlowRunId,
    child_messages: Arc<Mutex<Vec<Message>>>,
    child_compact_lock: Arc<tokio::sync::Mutex<()>>,
    inherited_parent_context: bool,
) -> ToolResult {
    let Some(registry) = ctx.registry.as_ref() else {
        return Err(RuntimeError::ToolFailed(
            "flow.spawn: no tool registry available on ctx".into(),
        ));
    };
    let Some(providers) = ctx.providers.as_ref() else {
        return Err(RuntimeError::ToolFailed(
            "flow.spawn: no provider registry available on ctx".into(),
        ));
    };
    let PreparedFlowAgent {
        flow,
        flow_id,
        program,
    } = prepared;
    let managed = crate::goal::is_managed(&flow);
    let flows = program.flatten_flows();
    let initial_prompt = invocation_user_message(&flow, &flow_args)?;
    struct StopWatchers(Option<Arc<crate::watch::WatchHub>>);
    impl Drop for StopWatchers {
        fn drop(&mut self) {
            if let Some(hub) = &self.0 {
                hub.cancel_all();
            }
        }
    }
    let _watchers = StopWatchers(ctx.watch_hub.clone());
    let lifecycle = atman_rt::FlowLifecycle::new(child_flow_start(ctx, &run_id, &flow.name.name));
    let owned_lifecycle = ctx
        .flow_registry
        .as_ref()
        .map(|registry| registry.lifecycle_guard(&run_id));
    lifecycle
        .run(
            |start| emit_flow_agent_start(ctx, start),
            move || async move {
                let result = async {
                    let mut child_ctx = sanitize_child_ctx(ctx);
                    if managed {
                        child_ctx.turn_id = Some(crate::event::TurnId::now());
                    }
                    child_ctx.session_messages_handle = Some(child_messages);
                    child_ctx.compact_lock_handle = Some(child_compact_lock);
                    child_ctx.context_epoch_handle =
                        Some(Arc::new(std::sync::atomic::AtomicU64::new(0)));
                    child_ctx.context_prefix_tracker = Some(Arc::new(std::sync::Mutex::new(
                        crate::context_plan::ContextPrefixTracker::default(),
                    )));
                    seed_parent_handoff_context(
                        &child_ctx,
                        &flow,
                        &run_id,
                        initial_prompt.as_deref(),
                        inherited_parent_context,
                    )?;
                    if let Some(prompt) = initial_prompt {
                        seed_child_message_context(&child_ctx, prompt)?;
                    }
                    let mut iteration = 0u64;
                    loop {
                        let mut turn_prompt = None;
                        let goal_turn =
                            if managed && let Some(control) = child_ctx.goal_control.clone() {
                                loop {
                                    control.wait_active(&child_ctx.cancel).await?;
                                    let lock = child_ctx.compact_lock_handle.clone().unwrap();
                                    let _compact = lock.lock().await;
                                    let started = control
                                .with_background_gate(|| {
                                    if child_ctx.cancel.is_cancelled() {
                                        return Err(RuntimeError::Cancelled(
                                            "flow cancelled by user".into(),
                                        ));
                                    }
                                    if iteration > 0 {
                                        let receipt = control.reserve_notification();
                                        if receipt.is_none() && !control.should_continue() {
                                            return Ok(None);
                                        }
                                        let turn_id = crate::event::TurnId::now();
                                        let message = if let Some(receipt) = &receipt {
                                            receipt.message(turn_id.clone())
                                        } else {
                                            let mut message = Message::user_text(
                                                turn_id.clone(),
                                                crate::goal::continuation_prompt(&control),
                                            );
                                            message.origin =
                                                crate::message::MessageOrigin::Internal;
                                            message
                                        };
                                        let prompt = message.text_concat();
                                        child_ctx.turn_id = Some(turn_id);
                                        if let Some(receipt) = receipt {
                                            if !receipt.commit(|| {
                                                crate::tools::session::append_message_to_context(
                                                    &child_ctx, message,
                                                )
                                            })? {
                                                return Ok(None);
                                            }
                                        } else {
                                            crate::tools::session::append_message_to_context(
                                                &child_ctx, message,
                                            )?;
                                        }
                                        turn_prompt = Some(prompt);
                                    }
                                    Ok(Some(control.start_turn()))
                                })
                                .transpose()?;
                                    if let Some(Some(guard)) = started {
                                        break Some(guard);
                                    }
                                }
                            } else {
                                None
                            };
                        let (turn_run, turn_lifecycle) = if managed {
                            let next = FlowRunId::now();
                            let (identity, lifecycle) = ctx
                                .flow_registry
                                .as_ref()
                                .expect("managed flow registry")
                                .register_child_owned(
                                    &run_id,
                                    next.clone(),
                                    crate::flow_authority::InvocationKind::SpawnAsync,
                                    ctx.flow_identity
                                        .as_ref()
                                        .is_some_and(|i| i.effective_authority.shell),
                                    crate::flow_authority::ChildWorkspaceAuthority::Inherit,
                                )
                                .await?;
                            child_ctx.flow_identity = Some(identity);
                            child_ctx.flow_run_id = Some(next.clone());
                            (next, Some(lifecycle))
                        } else {
                            (run_id.clone(), None)
                        };
                        if managed && let Some(control) = &child_ctx.goal_control {
                            control.record_turn(child_ctx.turn_id.clone(), turn_run.clone());
                        }
                        if managed {
                            let start = child_flow_start(&child_ctx, &turn_run, &flow.name.name);
                            emit_flow_agent_start(&child_ctx, start);
                        }
                        let mut turn_args = flow_args.clone();
                        if let Some(prompt) = turn_prompt {
                            let recipe = crate::goal::GoalTurn {
                                program: program.clone(),
                                flow_name: flow.name.name.clone(),
                                args: turn_args,
                                env: ctx.invocation_env.clone(),
                            };
                            turn_args = recipe.continuation_args(&prompt);
                        }
                        let result = crate::exec::exec_flow_with_linked_siblings(
                            &flow,
                            turn_args,
                            registry.as_ref(),
                            &child_ctx,
                            providers.as_ref(),
                            &flows,
                            child_ctx.events.as_ref(),
                            child_ctx.turn_id.clone(),
                            Some(turn_run.clone()),
                            None,
                            child_ctx.cancel.clone(),
                            None,
                            program
                                .source_dir(&flow_id)
                                .map(std::path::Path::to_path_buf),
                            Some(&program),
                            Some(flow_id.module),
                        )
                        .await;
                        if let Some(turn_lifecycle) = turn_lifecycle {
                            turn_lifecycle
                                .finish()
                                .await
                                .map_err(|error| RuntimeError::ToolFailed(error.to_string()))?;
                            mark_terminal_and_emit_child_flow_end(
                                &child_ctx,
                                atman_rt::FlowEndFact {
                                    run_id: turn_run,
                                    flow_name: flow.name.name.clone(),
                                    status: match &result {
                                        Ok(_) => FlowStatus::Ok,
                                        Err(RuntimeError::Cancelled(_)) => FlowStatus::Cancelled,
                                        Err(error) => FlowStatus::Errored {
                                            message: error.to_string(),
                                        },
                                    },
                                },
                            );
                        }
                        drop(goal_turn);
                        if !managed {
                            return result;
                        }
                        let Some(control) = &child_ctx.goal_control else {
                            return result;
                        };
                        if let Err(error) = &result {
                            let _ = control.pause(
                                crate::memory::goal::GoalActor::Runtime,
                                crate::memory::goal::GoalPauseReason::RunFailed,
                                error.to_string(),
                                None,
                            );
                            if child_ctx.cancel.is_cancelled() {
                                return result;
                            }
                        }
                        iteration = iteration.saturating_add(1);
                        // A paused goal keeps its stable handle and context available for resume.
                        // Waiting is event-driven and does not issue a model request.
                    }
                }
                .await;
                if let Some(owned_lifecycle) = owned_lifecycle {
                    owned_lifecycle
                        .finish()
                        .await
                        .map_err(|error| RuntimeError::ToolFailed(error.to_string()))?;
                }
                result
            },
            |out| match out {
                Ok(_) => FlowStatus::Ok,
                Err(error) => FlowStatus::Errored {
                    message: error.to_string(),
                },
            },
            |end, _out| mark_terminal_and_emit_child_flow_end(ctx, end),
        )
        .await
}

fn resolve_flow_arguments(
    flow: &atman_rt::ast::FlowDecl,
    args: &ToolArgs,
) -> Result<Vec<(String, Value)>, RuntimeError> {
    let mut flow_args = Vec::new();
    let mut unknown = Vec::new();
    // Extract the structured flow parameters first.
    match args.named("arguments") {
        Some(Value::Struct(fields)) => {
            for (key, value) in fields {
                if flow
                    .params
                    .iter()
                    .any(|parameter| parameter.name.name == *key)
                {
                    flow_args.push((key.clone(), value.clone()));
                } else {
                    unknown.push(key.clone());
                }
            }
        }
        Some(Value::Unit) | None => {}
        Some(other) => {
            return Err(RuntimeError::ToolFailed(format!(
                "flow.spawn: `arguments` must be a struct, got {}",
                other.kind_name()
            )));
        }
    }
    // Backward compat: top-level named args (pre-arguments schema).
    for (key, value) in &args.named {
        if key == "flow"
            || key == "name"
            || key == "version"
            || key == "spawn_token"
            || key == "async"
            || key == "inherit_context"
            || key == "arguments"
            || key == "workspace"
            || key == "scope"
        {
            continue;
        }
        if !flow
            .params
            .iter()
            .any(|parameter| parameter.name.name == *key)
        {
            unknown.push(key.clone());
        } else if flow_args.iter().any(|(name, _)| name == key) {
            return Err(RuntimeError::ToolFailed(format!(
                "flow.spawn: argument `{key}` was provided twice"
            )));
        } else {
            flow_args.push((key.clone(), value.clone()));
        }
    }
    if !unknown.is_empty() {
        unknown.sort();
        unknown.dedup();
        return Err(RuntimeError::ToolFailed(format!(
            "flow.spawn: unknown argument(s) for `{}`: {}",
            flow.name.name,
            unknown.join(", ")
        )));
    }
    Ok(flow_args)
}

fn should_inherit_context(args: &ToolArgs) -> bool {
    matches!(args.named("inherit_context"), Some(Value::Bool(true)))
}

fn inherited_context_snapshot(parent: &Arc<Mutex<Vec<Message>>>) -> Vec<Message> {
    let mut snapshot = parent.lock().unwrap().clone();
    crate::message::retain_complete_tool_pairs(&mut snapshot);
    snapshot
}

fn invocation_user_message(
    flow: &atman_rt::ast::FlowDecl,
    flow_args: &[(String, Value)],
) -> Result<Option<String>, RuntimeError> {
    let Some(parameter_name) = crate::validate::invocation_message_parameter(flow)
        .map_err(|error| RuntimeError::ToolFailed(error.to_string()))?
    else {
        return Ok(None);
    };
    let parameter = flow
        .params
        .iter()
        .find(|parameter| parameter.name.name == parameter_name)
        .expect("validated invocation parameter");
    match flow_args
        .iter()
        .find(|(name, _)| name == parameter_name)
        .map(|(_, value)| value)
    {
        Some(Value::Str(value)) => Ok(Some(value.clone())),
        Some(value) => Err(RuntimeError::TypeMismatch {
            expected: "string invocation user_message".into(),
            actual: value.kind_name().into(),
        }),
        None => match parameter.default.as_ref() {
            Some(atman_rt::ast::Expr::Literal(atman_rt::ast::Literal::Str(value))) => {
                Ok(Some(value.clone()))
            }
            Some(_) => Err(RuntimeError::ToolFailed(format!(
                "flow.spawn: invocation user_message parameter `{parameter_name}` requires a literal string default"
            ))),
            None => Err(RuntimeError::ToolFailed(format!(
                "flow.spawn: invocation user_message parameter `{parameter_name}` was not provided"
            ))),
        },
    }
}

fn seed_child_message_context(ctx: &ToolCtx, prompt: String) -> Result<(), RuntimeError> {
    let turn_id = ctx
        .turn_id
        .clone()
        .unwrap_or_else(crate::event::TurnId::now);
    crate::tools::session::append_message_to_context(
        ctx,
        crate::message::Message::user_text(turn_id, prompt),
    )
}

fn seed_parent_handoff_context(
    ctx: &ToolCtx,
    flow: &atman_rt::ast::FlowDecl,
    child_run_id: &FlowRunId,
    invocation_prompt: Option<&str>,
    inherited_parent_context: bool,
) -> Result<(), RuntimeError> {
    let parent_run_id = ctx
        .flow_identity
        .as_ref()
        .and_then(|identity| identity.parent_run_id.as_ref())
        .map(ToString::to_string);
    let spec = handoff_spec(
        flow,
        parent_run_id,
        child_run_id,
        invocation_prompt,
        inherited_parent_context,
    );
    let turn_id = ctx
        .turn_id
        .clone()
        .unwrap_or_else(crate::event::TurnId::now);
    let record = {
        let messages = ctx.session_messages_handle.as_ref().ok_or_else(|| {
            RuntimeError::ToolFailed("flow.spawn: child message context is unavailable".into())
        })?;
        let messages = messages.lock().unwrap();
        crate::context_plan::compile_context_records(&messages, [spec])
            .into_iter()
            .next()
            .ok_or_else(|| {
                RuntimeError::ToolFailed(
                    "flow.spawn: child handoff record was not materialized".into(),
                )
            })?
    };
    crate::tools::session::append_message_to_context(ctx, Message::context_record(turn_id, record))
}

fn handoff_spec(
    flow: &atman_rt::ast::FlowDecl,
    parent_run_id: Option<String>,
    child_run_id: &FlowRunId,
    invocation_prompt: Option<&str>,
    inherited_parent_context: bool,
) -> crate::context_plan::ContextRecordSpec {
    let expected_result = flow
        .ret
        .as_ref()
        .map(super::flow_list::render_type)
        .unwrap_or_else(|| "unit".into());
    let task_digest = invocation_prompt
        .map(|prompt| format!("blake3:{}", blake3::hash(prompt.as_bytes()).to_hex()));
    let handoff = serde_json::json!({
        "parent_run_id": parent_run_id,
        "child_run_id": child_run_id.to_string(),
        "flow": flow.name.name,
        "task_source": if invocation_prompt.is_some() { "following_user_message" } else { "flow_parameters" },
        "task_digest": task_digest,
        "parent_context": if inherited_parent_context {
            "materialized_window_through_last_complete_tool_transaction"
        } else {
            "not_inherited"
        },
        "capability_boundary": "Only tools exposed by the current child model request are callable.",
        "task_boundary": "Execute only this delegated flow invocation and return its declared result to the parent.",
        "expected_result": expected_result,
    });
    crate::context_plan::ContextRecordSpec::new(
        "handoff.parent",
        crate::context_plan::ContextRecordAuthority::Runtime,
        crate::context_plan::ContextRecordRetention::Latest,
        crate::context_plan::ContextRecordBody::text(handoff.to_string()),
    )
}

fn mark_terminal_and_emit_child_flow_end(
    ctx: &ToolCtx,
    mut end: atman_rt::FlowEndFact<FlowRunId, FlowStatus>,
) {
    let run_id = end.run_id.clone();
    end.flow_name = "agent.sub".into();
    terminal_then_emit(
        || {
            if let Some(flow_registry) = &ctx.flow_registry {
                if !matches!(
                    flow_registry.execution_state(&run_id),
                    Some(crate::flow_authority::FlowExecutionState::Terminal)
                ) {
                    flow_registry.mark_terminal(&run_id);
                }
            }
        },
        || emit_child_flow_end(ctx, &end),
    );
}

fn terminal_then_emit(mark_terminal: impl FnOnce(), emit: impl FnOnce()) {
    mark_terminal();
    emit();
}

fn extract_flow(args: &ToolArgs) -> Result<Option<String>, RuntimeError> {
    match args.named("flow") {
        Some(Value::Str(s)) if !s.trim().is_empty() => Ok(Some(s.clone())),
        Some(Value::Unit) | None => Ok(None),
        Some(other) => Err(RuntimeError::TypeMismatch {
            expected: "flow string".into(),
            actual: other.kind_name().into(),
        }),
    }
}

fn extract_flow_version(args: &ToolArgs) -> Result<Option<String>, RuntimeError> {
    match args.named("version") {
        Some(Value::Str(version)) if !version.trim().is_empty() => Ok(Some(version.clone())),
        Some(Value::Str(_)) => Ok(None),
        Some(Value::Unit) | None => Ok(None),
        Some(other) => Err(RuntimeError::TypeMismatch {
            expected: "version string".into(),
            actual: other.kind_name().into(),
        }),
    }
}

fn extract_spawn_token(args: &ToolArgs) -> Result<String, RuntimeError> {
    match args.named("spawn_token") {
        Some(Value::Str(token)) if !token.trim().is_empty() => Ok(token.clone()),
        _ => Err(RuntimeError::ToolFailed(
            "flow.spawn: spawn_token is required; call flow.instances, inspect existing flows, then reuse a suitable peer or use the token to spawn; cancelling or closing peers is not required"
                .into(),
        )),
    }
}

async fn resolve_flow_path(flow_ref: &str, ctx: &ToolCtx) -> Result<PathBuf, RuntimeError> {
    for path in super::flow_source::candidates(flow_ref, ctx) {
        match tokio::fs::metadata(&path).await {
            Ok(metadata) if metadata.is_file() => return Ok(path),
            Ok(_) => {
                return Err(RuntimeError::ToolFailed(format!(
                    "flow.spawn: source {} is not a file",
                    path.display()
                )));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(RuntimeError::ToolFailed(format!(
                    "flow.spawn: read {}: {e}",
                    path.display()
                )));
            }
        }
    }
    Err(RuntimeError::ToolFailed(format!(
        "flow.spawn: flow `{flow_ref}` not found"
    )))
}

fn child_flow_start(
    ctx: &ToolCtx,
    run_id: &FlowRunId,
    flow_name: &str,
) -> atman_rt::FlowStartFact<FlowRunId, String> {
    let parent_run_id = ctx
        .flow_identity
        .as_ref()
        .and_then(|identity| identity.parent_run_id.clone())
        .or_else(|| {
            ctx.flow_run_id
                .clone()
                .filter(|candidate| candidate != run_id)
        });
    let parent_node_id = ctx.current_node_id.clone();
    atman_rt::FlowStartFact {
        run_id: run_id.clone(),
        flow_name: flow_name.into(),
        parent_run_id,
        parent_node_id,
        spawned: true,
    }
}

fn emit_flow_agent_start(ctx: &ToolCtx, start: atman_rt::FlowStartFact<FlowRunId, String>) {
    if let Some(sink) = &ctx.events {
        sink.emit(start.clone().into());
    }
    if let Some(tx) = &ctx.stream_tx {
        let _ = tx.send(start.into());
    }
}

fn emit_child_flow_end(ctx: &ToolCtx, end: &atman_rt::FlowEndFact<FlowRunId, FlowStatus>) {
    let run_id = &end.run_id;
    let status = &end.status;
    let suicide = ctx.task_registry.as_ref().is_some_and(|registry| {
        registry
            .list(&crate::task_registry::TaskFilter::default())
            .iter()
            .any(|snapshot| {
                snapshot.flow_run_id.as_ref() == Some(run_id)
                    && snapshot.termination == Some(crate::task_registry::TaskTermination::Suicide)
            })
    });
    if let Some(sink) = &ctx.events {
        sink.emit(end.clone().into());
    }
    if let Some(tx) = &ctx.stream_tx {
        let _ = tx.send(crate::stream::StreamFrame::FlowDone {
            run_id: run_id.0.to_string(),
            flow_name: end.flow_name.clone(),
            ok: matches!(status, FlowStatus::Ok),
            cancelled: matches!(status, FlowStatus::Cancelled),
            suicide,
        });
    }
}

fn sanitize_child_ctx(parent: &ToolCtx) -> ToolCtx {
    let mut c = parent.clone();
    c.instance_publication = None;
    c.peer_client = None;
    c.vm_run_options = None;
    c.session_runtime = None;
    c.context_records_session = None;
    c.history_segment = crate::tool::HistorySegment::Spawned;
    c.session_messages_handle = None;
    c.compact_lock_handle = None;
    c.context_epoch_handle = None;
    c.context_prefix_tracker = None;
    c.forms = None;
    c.on_memory_recent = None;
    c
}

#[cfg(test)]
mod tests {
    use super::{
        AgentKill, AgentOutput, AgentSpawn, AgentStatus, FlowClose, FlowInterject, FlowRegistry,
        FlowRunStatus, child_flow_start, emit_child_flow_end, emit_flow_agent_start,
        extract_flow_version, inherited_context_snapshot, prepare_flow_agent,
        resolve_flow_arguments, terminal_then_emit,
    };
    use crate::event::{Event, EventSink, FlowRunId, FlowStatus};
    use crate::message::{Message, MessageOrigin, MessagePart, MessageRole};
    use crate::permission::PermissionBroker;
    use crate::provider::ProviderRegistry;
    use crate::tool::{Tier, Tool, ToolArgs, ToolCtx, ToolRegistry};
    use crate::{InvocationEnv, value::Value};
    use std::cell::Cell;
    use std::sync::Arc;

    #[tokio::test]
    async fn flow_source_tools_share_the_bound_configuration_and_module_closure() {
        use crate::config_hub::ConfigHub;
        use crate::flow_authority::EffectiveAuthority;
        use crate::flow_store::{FlowInstanceId, FlowRef};
        use crate::tools::flow_check::FlowCheck;
        use crate::tools::flow_list::{FlowDescribe, FlowSearch};
        use crate::value::ValueJson;

        let root = tempfile::tempdir().unwrap();
        let identities = FlowRegistry::default();
        let identity = identities
            .register_instance(
                FlowRef {
                    session_id: uuid::Uuid::new_v4().into(),
                    instance_id: FlowInstanceId::now(),
                },
                FlowRunId::now(),
                EffectiveAuthority::root(&Default::default(), false, None),
            )
            .unwrap();
        let argument = |key: &str, value: &str| ToolArgs {
            named: vec![(key.into(), Value::Str(value.into()))],
            ..Default::default()
        };
        let mut versions = Vec::new();
        for name in ["a", "b"] {
            let config = root.path().join(name);
            std::fs::create_dir_all(config.join("commands")).unwrap();
            std::fs::create_dir_all(config.join("lib")).unwrap();
            std::fs::write(
                config.join("commands/scoped.at"),
                "use \"user:helper.at\"::value\nflow scoped() -> string { return value().await }",
            )
            .unwrap();
            std::fs::write(
                config.join("lib/helper.at"),
                format!("pub flow value() -> string {{ return \"{name}\" }}"),
            )
            .unwrap();
            let hub = ConfigHub::from_config_dir(&config);
            let providers = ProviderRegistry::with_models(hub.models().clone());
            providers.attach_provider_lifecycle(hub.clone()).unwrap();
            let mut ctx = ToolCtx::for_project(None);
            ctx.flow_identity = Some(identity.clone());
            ctx.providers = Some(Arc::new(providers));
            ctx.registry = Some(Arc::new(ToolRegistry::new()));
            let search = FlowSearch
                .call(argument("query", "scoped"), &ctx)
                .await
                .unwrap()
                .to_json()
                .unwrap();
            assert!(search.to_string().contains("scoped.at@scoped"));
            let description = FlowDescribe
                .call(argument("ref", "scoped.at"), &ctx)
                .await
                .unwrap()
                .to_json()
                .unwrap();
            let checked = FlowCheck
                .call(argument("flow", "scoped.at"), &ctx)
                .await
                .unwrap()
                .to_json()
                .unwrap();
            assert_eq!(checked["valid"], true, "{checked}");
            let version = description["version"].as_str().unwrap();
            let prepared = prepare_flow_agent("scoped.at", Some(version), &ctx)
                .await
                .unwrap();
            assert_eq!(
                prepared.program.entry_path().unwrap(),
                hub.config_dir().join("commands/scoped.at")
            );
            versions.push(version.to_owned());
        }
        assert_ne!(versions[0], versions[1]);

        let mut host_provided = ToolCtx::for_project(None);
        host_provided.flow_identity = Some(identity);
        assert!(
            crate::tools::flow_source::source_roots_for_ctx(&host_provided)
                .config_dir
                .is_none()
        );
        assert!(crate::tools::flow_source::candidates("scoped.at", &host_provided).is_empty());
        assert!(
            FlowDescribe
                .call(argument("ref", "scoped.at"), &host_provided)
                .await
                .is_err()
        );
    }

    #[test]
    fn flow_claims_are_scoped_by_session_and_handle() {
        let args = ToolArgs {
            named: vec![("handle".into(), Value::Str("root".into()))],
            ..ToolArgs::default()
        };
        let first_ctx = ToolCtx::new().with_session_id("session_a");
        let second_ctx = ToolCtx::new().with_session_id("session_b");

        let status = AgentStatus.scheduling_claims(&args, &first_ctx).unwrap();
        let output = AgentOutput.scheduling_claims(&args, &first_ctx).unwrap();
        let kill = AgentKill.scheduling_claims(&args, &first_ctx).unwrap();
        assert_eq!(
            FlowClose
                .scheduling_claims(&args, &first_ctx)
                .unwrap()
                .accesses,
            kill.accesses
        );
        let interject = FlowInterject.scheduling_claims(&args, &second_ctx).unwrap();

        assert_eq!(
            status.accesses,
            vec![crate::tool_schedule::ResourceAccess::read(
                crate::tool_schedule::ResourceKey::Flow("session_a:root".into())
            )]
        );
        assert!(!status.conflicts_with(&output));
        assert!(status.conflicts_with(&kill));
        assert!(!kill.conflicts_with(&interject));
        assert!(
            AgentStatus
                .scheduling_claims(&args, &ToolCtx::new())
                .unwrap()
                .is_opaque()
        );
    }

    #[test]
    fn spawned_flow_facts_preserve_event_and_stream_identity() {
        let parent = FlowRunId::now();
        let child = FlowRunId::now();
        let sink = EventSink::new();
        let (tx, mut rx) = tokio::sync::broadcast::channel(4);
        let mut ctx = ToolCtx::new();
        ctx.events = Some(sink.clone());
        ctx.stream_tx = Some(tx);
        ctx.flow_run_id = Some(parent.clone());
        ctx.current_node_id = Some("2".into());

        emit_flow_agent_start(&ctx, child_flow_start(&ctx, &child, "worker"));
        assert!(matches!(
            sink.snapshot().last(),
            Some(Event::FlowStart {
                run_id,
                flow_name,
                parent_run_id: Some(parent_run_id),
                parent_node_id: Some(parent_node_id),
                spawned: true,
            }) if *run_id == child && flow_name == "worker" && *parent_run_id == parent && parent_node_id == "2"
        ));
        assert!(matches!(
            rx.try_recv(),
            Ok(crate::stream::StreamFrame::FlowStart {
                run_id,
                flow_name,
                parent_run_id: Some(parent_run_id),
                parent_node_id: Some(parent_node_id),
            }) if run_id == child.to_string() && flow_name == "worker" && parent_run_id == parent.to_string() && parent_node_id == "2"
        ));

        emit_child_flow_end(
            &ctx,
            &atman_rt::FlowEndFact {
                run_id: child.clone(),
                flow_name: "agent.sub".into(),
                status: FlowStatus::Ok,
            },
        );
        assert!(matches!(
            sink.snapshot().last(),
            Some(Event::FlowEnd { run_id, flow_name, status: FlowStatus::Ok })
                if *run_id == child && flow_name == "agent.sub"
        ));
    }

    struct SandboxProbe;

    struct SessionTextProbe;

    #[test]
    fn spawned_context_keeps_only_deferred_input_access_to_root_session() {
        let session = Arc::new(crate::session::Session::open_ephemeral());
        let parent = ToolCtx::new().with_session_runtime(session.clone());

        let child = super::sanitize_child_ctx(&parent);

        assert!(child.session_runtime.is_none());
        assert!(Arc::ptr_eq(
            child.deferred_input_session.as_ref().unwrap(),
            &session
        ));
    }

    fn root_identity(
        registry: &FlowRegistry,
        session_id: &str,
    ) -> Arc<crate::flow_authority::FlowIdentity> {
        let run_id = crate::event::FlowRunId::now();
        registry
            .register_root(
                session_id.to_owned(),
                run_id,
                crate::flow_authority::EffectiveAuthority::root(&Default::default(), false, None),
            )
            .unwrap()
    }

    fn admitted_args(registry: &FlowRegistry, ctx: &ToolCtx, mut args: ToolArgs) -> ToolArgs {
        args.named.push((
            "spawn_token".into(),
            Value::Str(
                registry.issue_spawn_permit(ctx.flow_identity.as_ref().expect("flow identity")),
            ),
        ));
        args
    }

    #[tokio::test]
    async fn child_watcher_delivery_is_owned_retained_across_pauses_and_stops_on_kill() {
        use crate::memory::goal::{GoalActor, GoalPauseReason};
        use crate::tool::{BoxFut, ToolResult};
        use crate::value::ValueJson;
        use std::time::Duration;
        struct Work;
        impl Tool for Work {
            fn name(&self) -> &str {
                "watch_work"
            }
            fn tier(&self) -> Tier {
                Tier::Zero
            }
            fn call<'a>(&'a self, _: ToolArgs, ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
                Box::pin(async move {
                    let control = ctx.goal_control.as_ref().unwrap();
                    let entry = ctx.agent_entry.as_ref().unwrap();
                    let delivered = ctx
                        .session_messages_handle
                        .as_ref()
                        .unwrap()
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|m| m.origin == MessageOrigin::Watcher)
                        .count();
                    if delivered == 0 {
                        crate::watch::Watch
                            .call(
                                ToolArgs {
                                    positional: vec![
                                        Value::Str(entry.handle.clone()),
                                        Value::Str("ready".into()),
                                    ],
                                    named: vec![("mode".into(), Value::Str("persist".into()))],
                                },
                                ctx,
                            )
                            .await?;
                        control
                            .pause(
                                GoalActor::Agent,
                                GoalPauseReason::UserRequested,
                                "hold after final".into(),
                                None,
                            )
                            .unwrap();
                        Ok(Value::Str("ready".into()))
                    } else {
                        assert_eq!(delivered, 1);
                        control
                            .pause(
                                GoalActor::Agent,
                                GoalPauseReason::Completed,
                                "handled".into(),
                                None,
                            )
                            .unwrap();
                        Ok(Value::Str("handled watcher".into()))
                    }
                })
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("child.at");
        std::fs::write(
            &path,
            r#"flow child(prompt: string) -> string {
            contract { invocation { goal: true, user_message: prompt } }
            answer = watch_work()
            return final.answer(message: answer)
        }"#,
        )
        .unwrap();
        let session = Arc::new(crate::session::Session::open_ephemeral());
        session.goal_control.set("parent task", None).unwrap();
        let registry = session.flow_registry.clone();
        let identity = root_identity(&registry, "watch-session");
        let tools = Arc::new(ToolRegistry::new());
        crate::tools::register_tier_zero(&tools);
        tools.register(Arc::new(Work));
        let mut ctx = ToolCtx::new()
            .with_registry(tools)
            .with_providers(Arc::new(ProviderRegistry::new()))
            .with_flow_registry(registry.clone())
            .with_task_registry(crate::task_registry::TaskRegistry::new())
            .with_watch_hub(session.watch_hub.clone())
            .with_session_runtime(session.clone());
        ctx.goal_control = Some(session.goal_control.clone());
        ctx.flow_run_id = Some(identity.run_id.clone());
        ctx.flow_identity = Some(identity);
        ctx.session_id = Some("watch-session".into());
        ctx.permission_broker = Some(crate::permission::PermissionBroker::shared(
            registry.clone(),
        ));
        ctx.trust = Some(Default::default());
        let spawned = AgentSpawn
            .call(
                admitted_args(
                    &registry,
                    &ctx,
                    ToolArgs {
                        positional: vec![],
                        named: vec![
                            ("flow".into(), Value::Str(path.display().to_string())),
                            (
                                "arguments".into(),
                                Value::Struct(vec![(
                                    "prompt".into(),
                                    Value::Str("watch self".into()),
                                )]),
                            ),
                        ],
                    },
                ),
                &ctx,
            )
            .await
            .unwrap();
        let entry = registry
            .lookup(spawned.to_json().unwrap()["handle"].as_str().unwrap())
            .unwrap();
        let control = entry.goal_control.get().unwrap();
        let hub = &control.watch_hub;
        tokio::time::timeout(Duration::from_secs(3), hub.wait_for_pending())
            .await
            .unwrap();
        let mut changes = control.subscribe();
        tokio::time::timeout(Duration::from_secs(3), async {
            while control.turn_running() {
                changes.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        assert!(!control.allows_background_turn());
        assert!(hub.has_pending_events());
        assert!(!session.watch_hub.has_work());
        session
            .goal_control
            .pause(
                GoalActor::User,
                GoalPauseReason::UserRequested,
                "parent pause".into(),
                None,
            )
            .unwrap();
        control.resume(GoalActor::User, None).unwrap();
        assert!(!control.allows_background_turn());
        assert!(hub.has_pending_events());
        session.goal_control.resume(GoalActor::User, None).unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            while !entry.output().contains("handled watcher") || control.turn_running() {
                changes.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        assert!(!hub.has_pending_events());
        assert_eq!(
            entry
                .messages
                .lock()
                .unwrap()
                .iter()
                .filter(|m| m.origin == MessageOrigin::Watcher)
                .count(),
            1
        );
        assert!(!session.watch_hub.has_work());
        assert!(registry.has_background_work());
        let cancel = hub.get_cancel(&hub.list_active()[0].id);
        entry.cancel.cancel();
        tokio::time::timeout(Duration::from_secs(3), cancel.cancelled())
            .await
            .unwrap();
        assert!(!hub.has_work());
    }

    #[tokio::test]
    async fn child_final_answers_wake_direct_parents_and_sync_returns_are_not_replayed() {
        use crate::memory::goal::{GoalActor, GoalPauseReason};
        use crate::tool::{BoxFut, ToolResult};
        use crate::value::ValueJson;
        use std::time::Duration;
        struct Work {
            path: std::path::PathBuf,
            release: Arc<tokio::sync::Notify>,
        }
        impl Tool for Work {
            fn name(&self) -> &str {
                "child_work"
            }
            fn tier(&self) -> Tier {
                Tier::Zero
            }
            fn call<'a>(&'a self, _: ToolArgs, ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
                Box::pin(async move {
                    let entry = ctx.agent_entry.as_ref().unwrap();
                    let has_result = ctx
                        .session_messages_handle
                        .as_ref()
                        .unwrap()
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|m| m.origin == MessageOrigin::ChildResult);
                    let answer = if entry.goal == "branch" && !has_result {
                        let registry = ctx.flow_registry.as_ref().unwrap();
                        AgentSpawn
                            .call(
                                admitted_args(
                                    registry,
                                    ctx,
                                    ToolArgs {
                                        positional: vec![],
                                        named: vec![
                                            (
                                                "flow".into(),
                                                Value::Str(self.path.display().to_string()),
                                            ),
                                            (
                                                "arguments".into(),
                                                Value::Struct(vec![(
                                                    "prompt".into(),
                                                    Value::Str("leaf".into()),
                                                )]),
                                            ),
                                        ],
                                    },
                                ),
                                ctx,
                            )
                            .await?;
                        "branch waiting"
                    } else if entry.goal == "leaf" {
                        self.release.notified().await;
                        "leaf delivered"
                    } else if entry.goal == "branch" {
                        "branch handled leaf"
                    } else {
                        "sync delivered"
                    };
                    ctx.goal_control
                        .as_ref()
                        .unwrap()
                        .pause(
                            GoalActor::Agent,
                            GoalPauseReason::Completed,
                            answer.into(),
                            None,
                        )
                        .unwrap();
                    Ok(Value::Str(answer.into()))
                })
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("child.at");
        std::fs::write(
            &path,
            r#"flow child(prompt: string) -> string {
            contract { invocation { goal: true, user_message: prompt } }
            answer = child_work()
            return final.answer(message: answer)
        }"#,
        )
        .unwrap();
        let release = Arc::new(tokio::sync::Notify::new());
        let tools = Arc::new(ToolRegistry::new());
        crate::tools::register_tier_zero(&tools);
        tools.register(Arc::new(Work {
            path: path.clone(),
            release: release.clone(),
        }));
        let session = Arc::new(crate::session::Session::open_ephemeral());
        let registry = session.flow_registry.clone();
        let identity = root_identity(&registry, "result-session");
        session.goal_control.set("parent", None).unwrap();
        session
            .goal_control
            .pause(
                GoalActor::Agent,
                GoalPauseReason::Completed,
                "parent ended".into(),
                None,
            )
            .unwrap();
        let mut ctx = ToolCtx::new()
            .with_registry(tools)
            .with_providers(Arc::new(ProviderRegistry::new()))
            .with_flow_registry(registry.clone())
            .with_task_registry(crate::task_registry::TaskRegistry::new())
            .with_watch_hub(session.watch_hub.clone())
            .with_session_runtime(session.clone());
        ctx.goal_control = Some(session.goal_control.clone());
        ctx.flow_run_id = Some(identity.run_id.clone());
        ctx.flow_identity = Some(identity);
        ctx.session_id = Some("result-session".into());
        ctx.permission_broker = Some(crate::permission::PermissionBroker::shared(
            registry.clone(),
        ));
        ctx.trust = Some(Default::default());
        let args = |prompt: &str, asynchronous| {
            admitted_args(
                &registry,
                &ctx,
                ToolArgs {
                    positional: vec![],
                    named: vec![
                        ("flow".into(), Value::Str(path.display().to_string())),
                        ("async".into(), Value::Bool(asynchronous)),
                        (
                            "arguments".into(),
                            Value::Struct(vec![("prompt".into(), Value::Str(prompt.into()))]),
                        ),
                    ],
                },
            )
        };
        let branch = AgentSpawn.call(args("branch", true), &ctx).await.unwrap();
        let branch = registry
            .lookup(branch.to_json().unwrap()["handle"].as_str().unwrap())
            .unwrap();
        crate::watch::Watch
            .call(
                ToolArgs {
                    positional: vec![
                        Value::Str(branch.handle.clone()),
                        Value::Str("branch".into()),
                    ],
                    named: vec![("mode".into(), Value::Str("persist".into()))],
                },
                &ctx,
            )
            .await
            .unwrap();
        let mut changes = session.goal_control.subscribe();
        for expected in ["branch waiting", "branch handled leaf"] {
            tokio::time::timeout(Duration::from_secs(3), async {
                while !crate::goal::has_next_turn(&session.goal_control, &session.watch_hub) {
                    changes.changed().await.unwrap();
                }
            })
            .await
            .unwrap();
            tokio::time::timeout(Duration::from_secs(3), session.watch_hub.wait_for_pending())
                .await
                .unwrap();
            // Both delivery channels retain their notifications across a user pause.
            session
                .goal_control
                .pause(
                    GoalActor::User,
                    GoalPauseReason::UserRequested,
                    "hold notifications".into(),
                    None,
                )
                .unwrap();
            assert!(crate::goal::begin_background_turn(&session).await.is_none());
            assert!(session.goal_control.child_results.has_pending());
            assert!(session.watch_hub.has_pending_events());
            session.goal_control.resume(GoalActor::User, None).unwrap();
            session
                .goal_control
                .pause(
                    GoalActor::Agent,
                    GoalPauseReason::Completed,
                    "parent ended".into(),
                    None,
                )
                .unwrap();
            let message = crate::goal::begin_background_turn(&session).await.unwrap();
            assert_eq!(message.origin, MessageOrigin::ChildResult);
            let payload: serde_json::Value =
                serde_json::from_str(message.text_concat().split_once('\n').unwrap().1).unwrap();
            assert_eq!(payload.as_array().unwrap().len(), 1);
            assert_eq!(payload[0]["handle"], branch.handle);
            assert_eq!(payload[0]["answer"], expected);
            assert!(crate::goal::begin_background_turn(&session).await.is_none());
            session.end_turn();
            let (a, b) = tokio::join!(
                crate::goal::begin_background_turn(&session),
                crate::goal::begin_background_turn(&session)
            );
            assert_eq!(usize::from(a.is_some()) + usize::from(b.is_some()), 1);
            let notification = a.or(b).unwrap();
            assert_eq!(notification.origin, MessageOrigin::Watcher);
            assert_eq!(
                notification
                    .text_concat()
                    .matches("matched 'branch'")
                    .count(),
                1
            );
            session.end_turn();
            assert!(!session.watch_hub.has_pending_events());
            assert!(!session.goal_control.child_results.has_pending());
            if expected == "branch waiting" {
                assert!(registry.has_background_work());
                release.notify_one();
            }
        }
        tokio::time::timeout(Duration::from_secs(3), async {
            while registry.has_background_work() {
                changes.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        let branch_messages = branch.messages.lock().unwrap().clone();
        assert_eq!(
            branch_messages
                .iter()
                .filter(|m| m.origin == MessageOrigin::FinalAnswer)
                .count(),
            2
        );
        assert_eq!(
            branch_messages
                .iter()
                .filter(|m| m.origin == MessageOrigin::ChildResult)
                .count(),
            1
        );
        assert_eq!(branch.output(), "branch waiting\nbranch handled leaf");
        let watch = session.watch_hub.list_active().pop().unwrap();
        session.watch_hub.unregister(&watch.id);

        let sync = AgentSpawn
            .call(args("sync", false), &ctx)
            .await
            .unwrap()
            .to_json()
            .unwrap();
        assert_eq!(sync["output"], "sync delivered");
        assert!(!session.goal_control.child_results.has_pending());
        let sync = registry.lookup(sync["handle"].as_str().unwrap()).unwrap();
        sync.goal_control
            .get()
            .unwrap()
            .resume(GoalActor::Parent, None)
            .unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            while !session.goal_control.child_results.has_pending() {
                changes.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        let message = crate::goal::begin_background_turn(&session).await.unwrap();
        assert!(message.text_concat().contains("sync delivered"));
        session.end_turn();
        let plain = dir.path().join("plain.at");
        std::fs::write(
            &plain,
            "flow plain() -> string { return final.answer(message: \"plain return\") }",
        )
        .unwrap();
        let result = tokio::time::timeout(
            Duration::from_secs(3),
            AgentSpawn.call(
                admitted_args(
                    &registry,
                    &ctx,
                    ToolArgs {
                        positional: vec![],
                        named: vec![
                            ("flow".into(), Value::Str(plain.display().to_string())),
                            ("async".into(), Value::Bool(false)),
                        ],
                    },
                ),
                &ctx,
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(result.to_json().unwrap(), "plain return");
        assert!(!session.goal_control.child_results.has_pending());
        registry.cancel_managed_agents();
    }

    #[tokio::test]
    async fn managed_goal_reuses_child_handle_with_distinct_turns_and_parent_updates() {
        use crate::tool::{BoxFut, ToolResult};
        use crate::value::ValueJson;
        use std::sync::Mutex;
        struct Tick(Arc<Mutex<Vec<FlowRunId>>>);
        impl Tool for Tick {
            fn name(&self) -> &str {
                "tick"
            }
            fn tier(&self) -> Tier {
                Tier::Zero
            }
            fn call<'a>(&'a self, _: ToolArgs, ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
                Box::pin(async move {
                    let count = {
                        let mut runs = self.0.lock().unwrap();
                        runs.push(ctx.flow_run_id.clone().unwrap());
                        runs.len()
                    };
                    if count >= 2 {
                        ctx.goal_control
                            .as_ref()
                            .unwrap()
                            .pause(
                                crate::memory::goal::GoalActor::Agent,
                                crate::memory::goal::GoalPauseReason::Completed,
                                format!("Completed turn {count}"),
                                None,
                            )
                            .unwrap();
                    }
                    Ok(Value::Str(format!("turn {count}")))
                })
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("child.at");
        std::fs::write(
            &path,
            r#"flow child(prompt: string) -> string {
            contract { invocation { goal: true, user_message: prompt } }
            return tick()
        }"#,
        )
        .unwrap();
        let runs = Arc::new(Mutex::new(Vec::new()));
        let tools = Arc::new(ToolRegistry::new());
        tools.register(Arc::new(Tick(runs.clone())));
        let registry = Arc::new(FlowRegistry::new());
        let identity = root_identity(&registry, "goal-session");
        let parent = crate::goal::GoalController::ephemeral("parent".into());
        parent.set("parent work", None).unwrap();
        parent
            .pause(
                crate::memory::goal::GoalActor::Agent,
                crate::memory::goal::GoalPauseReason::NeedsInput,
                "Previous objective needs input".into(),
                None,
            )
            .unwrap();
        parent.begin_user_turn();
        assert!(!parent.should_continue());
        let mut ctx = ToolCtx::new()
            .with_registry(tools)
            .with_providers(Arc::new(ProviderRegistry::new()))
            .with_flow_registry(registry.clone());
        ctx.flow_run_id = Some(identity.run_id.clone());
        ctx.flow_identity = Some(identity);
        ctx.goal_control = Some(parent.clone());
        ctx.permission_broker = Some(crate::permission::PermissionBroker::shared(
            registry.clone(),
        ));
        ctx.trust = Some(Default::default());
        ctx.session_id = Some("goal-session".into());
        let result = AgentSpawn
            .call(
                admitted_args(
                    &registry,
                    &ctx,
                    ToolArgs {
                        positional: vec![],
                        named: vec![
                            ("flow".into(), Value::Str(path.display().to_string())),
                            (
                                "arguments".into(),
                                Value::Struct(vec![("prompt".into(), Value::Str("work".into()))]),
                            ),
                        ],
                    },
                ),
                &ctx,
            )
            .await
            .unwrap();
        let handle = result.to_json().unwrap()["handle"]
            .as_str()
            .unwrap()
            .to_string();
        let entry = registry.lookup(&handle).unwrap();
        let control = entry.goal_control.get().unwrap();
        let mut changes = control.subscribe();
        for expected in [2, 3] {
            tokio::time::timeout(std::time::Duration::from_secs(3), async {
                loop {
                    if !control.should_continue()
                        && !control.turn_running()
                        && runs.lock().unwrap().len() == expected
                    {
                        break;
                    }
                    changes.changed().await.unwrap();
                }
            })
            .await
            .unwrap_or_else(|e| {
                panic!(
                    "{e}: runs={:?}, status={:?}, goal={:?}",
                    runs.lock().unwrap(),
                    entry.status.lock().unwrap(),
                    control.snapshot()
                )
            });
            assert_eq!(
                parent.descendant_updates()[0]
                    .pause
                    .as_ref()
                    .unwrap()
                    .summary,
                format!("Completed turn {expected}")
            );
            if expected == 2 {
                registry.mark_terminal(&ctx.flow_run_id.clone().unwrap());
                parent
                    .pause(
                        crate::memory::goal::GoalActor::Agent,
                        crate::memory::goal::GoalPauseReason::Completed,
                        "Parent delivered its answer; child work remains available".into(),
                        None,
                    )
                    .unwrap();
                assert!(!parent.should_continue());
                assert!(!control.should_continue());
                control
                    .resume(crate::memory::goal::GoalActor::Parent, None)
                    .unwrap();
            }
        }
        let recorded = runs.lock().unwrap();
        assert!(recorded.windows(2).all(|pair| pair[0] != pair[1]));
        drop(recorded);
        assert!(Arc::ptr_eq(&entry, &registry.lookup(&handle).unwrap()));
        entry.cancel.cancel();
    }

    #[test]
    fn spawn_permits_are_single_use_and_bound_to_the_caller() {
        let registry = FlowRegistry::new();
        let owner = root_identity(&registry, "session");
        let sibling = root_identity(&registry, "session");
        let foreign = root_identity(&registry, "other-session");

        let token = registry.issue_spawn_permit(&owner);
        assert!(registry.consume_spawn_permit(&token, &foreign).is_err());

        let token = registry.issue_spawn_permit(&owner);
        assert!(registry.consume_spawn_permit(&token, &sibling).is_err());

        let token = registry.issue_spawn_permit(&owner);
        registry.consume_spawn_permit(&token, &owner).unwrap();
        assert!(registry.consume_spawn_permit(&token, &owner).is_err());
    }

    #[test]
    fn spawn_inventory_changes_invalidate_issued_permits() {
        let registry = FlowRegistry::new();
        let owner = root_identity(&registry, "session");
        let token = registry.issue_spawn_permit(&owner);

        registry.bump_spawn_inventory("session");

        assert!(registry.consume_spawn_permit(&token, &owner).is_err());
    }

    #[test]
    fn empty_spawn_version_is_treated_as_omitted() {
        for value in ["", " ", "\t\n"] {
            let args = ToolArgs {
                named: vec![("version".into(), Value::Str(value.into()))],
                ..Default::default()
            };
            assert_eq!(extract_flow_version(&args).unwrap(), None);
        }
    }

    #[tokio::test]
    async fn prepared_flow_rejects_a_stale_discovery_version() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("child.at");
        std::fs::write(&path, "flow child(goal: string) -> string { return goal }").unwrap();
        let flow_ref = format!("{}@child", path.display());
        let version = format!(
            "blake3:{}",
            crate::source_program::load_program(
                &path,
                &crate::source_program::SourceRoots::default(),
            )
            .unwrap()
            .closure_digest()
        );
        let ctx = ToolCtx::new();

        prepare_flow_agent(&flow_ref, Some(&version), &ctx)
            .await
            .unwrap();
        let error = match prepare_flow_agent(&flow_ref, Some("blake3:stale"), &ctx).await {
            Ok(_) => panic!("stale version should fail"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("stale version"));
    }

    #[tokio::test]
    async fn prepared_flow_version_includes_used_sources() {
        let dir = tempfile::tempdir().unwrap();
        let dependency = dir.path().join("helper.at");
        let entry = dir.path().join("child.at");
        std::fs::write(
            &dependency,
            "pub flow helper() -> string { return \"first\" }",
        )
        .unwrap();
        std::fs::write(
            &entry,
            "use \"./helper.at\"::helper\nflow child() -> string { return helper().await }",
        )
        .unwrap();
        let flow_ref = format!("{}@child", entry.display());
        let ctx = ToolCtx::new();
        let prepared = prepare_flow_agent(&flow_ref, None, &ctx).await.unwrap();
        let version = format!("blake3:{}", prepared.program.closure_digest());
        prepare_flow_agent(&flow_ref, Some(&version), &ctx)
            .await
            .unwrap();

        std::fs::write(
            &dependency,
            "pub flow helper() -> string { return \"second\" }",
        )
        .unwrap();
        let error = prepare_flow_agent(&flow_ref, Some(&version), &ctx)
            .await
            .err()
            .expect("dependency edit must stale the discovered version");
        assert!(error.to_string().contains("stale version"));
    }

    #[test]
    fn flow_arguments_reject_unknown_and_duplicate_fields() {
        let file = atman_rt::parse_file(
            "flow child(goal: string, retries: int = 1) -> string { return goal }",
        )
        .unwrap();
        let flow = &file.flows[0];
        let unknown = ToolArgs {
            named: vec![(
                "arguments".into(),
                Value::Struct(vec![
                    ("goal".into(), Value::Str("work".into())),
                    ("typo".into(), Value::Bool(true)),
                ]),
            )],
            ..Default::default()
        };
        let error = resolve_flow_arguments(flow, &unknown).unwrap_err();
        assert!(error.to_string().contains("unknown argument(s)"));
        assert!(error.to_string().contains("typo"));

        let duplicate = ToolArgs {
            named: vec![
                (
                    "arguments".into(),
                    Value::Struct(vec![("goal".into(), Value::Str("nested".into()))]),
                ),
                ("goal".into(), Value::Str("top-level".into())),
            ],
            ..Default::default()
        };
        assert!(
            resolve_flow_arguments(flow, &duplicate)
                .unwrap_err()
                .to_string()
                .contains("provided twice")
        );
    }

    #[test]
    fn flow_entry_keeps_execution_goal_separate_from_display_label() {
        let registry = FlowRegistry::new();
        let entry = registry.create_entry_with_workspace_label(
            "agent-test".into(),
            "Audit the full provider chain".into(),
            "Review provider routing".into(),
            "smart".into(),
            crate::event::FlowRunId::now(),
            None,
        );
        assert_eq!(entry.goal, "Audit the full provider chain");
        assert_eq!(entry.display_label, "Review provider routing");
    }

    #[test]
    fn inherited_context_excludes_incomplete_parent_tool_transactions() {
        let turn_id = crate::event::TurnId::now();
        let parent = Arc::new(std::sync::Mutex::new(vec![
            Message::user_text(turn_id.clone(), "delegate work"),
            Message {
                role: MessageRole::Assistant,
                parts: vec![
                    MessagePart::Text {
                        text: "starting tools".into(),
                    },
                    MessagePart::ToolUse {
                        id: "active-spawn".into(),
                        name: "flow.spawn".into(),
                        input: serde_json::json!({}),
                        intent: None,
                    },
                    MessagePart::ToolUse {
                        id: "complete-read".into(),
                        name: "fs.read".into(),
                        input: serde_json::json!({"path": "README.md"}),
                        intent: None,
                    },
                ],
                turn_id: turn_id.clone(),
                origin: MessageOrigin::User,
            },
            Message {
                role: MessageRole::Tool,
                parts: vec![MessagePart::ToolResult {
                    tool_use_id: "complete-read".into(),
                    content: "contents".into(),
                    is_error: false,
                }],
                turn_id,
                origin: MessageOrigin::User,
            },
        ]));

        let snapshot = inherited_context_snapshot(&parent);

        assert!(snapshot.iter().any(|message| {
            message
                .parts
                .iter()
                .any(|part| matches!(part, MessagePart::Text { text } if text == "starting tools"))
        }));
        assert!(snapshot.iter().any(|message| {
            message.parts.iter().any(
                |part| matches!(part, MessagePart::ToolUse { id, .. } if id == "complete-read"),
            )
        }));
        assert!(!snapshot.iter().any(|message| {
            message
                .parts
                .iter()
                .any(|part| matches!(part, MessagePart::ToolUse { id, .. } if id == "active-spawn"))
        }));
        assert!(parent.lock().unwrap().iter().any(|message| {
            message
                .parts
                .iter()
                .any(|part| matches!(part, MessagePart::ToolUse { id, .. } if id == "active-spawn"))
        }));
    }

    impl Tool for SandboxProbe {
        fn name(&self) -> &str {
            "sandbox.probe"
        }

        fn tier(&self) -> Tier {
            Tier::Zero
        }

        fn call<'a>(
            &'a self,
            _args: ToolArgs,
            ctx: &'a ToolCtx,
        ) -> crate::tool::BoxFut<'a, crate::tool::ToolResult> {
            Box::pin(async move { Ok(Value::Bool(ctx.sandbox.is_some())) })
        }
    }

    impl Tool for SessionTextProbe {
        fn name(&self) -> &str {
            "session.text"
        }

        fn tier(&self) -> Tier {
            Tier::Zero
        }

        fn call<'a>(
            &'a self,
            _args: ToolArgs,
            ctx: &'a ToolCtx,
        ) -> crate::tool::BoxFut<'a, crate::tool::ToolResult> {
            Box::pin(async move {
                let text = ctx
                    .session_messages_handle
                    .as_ref()
                    .map(|handle| {
                        handle
                            .lock()
                            .unwrap()
                            .iter()
                            .filter(|message| {
                                !message
                                    .parts
                                    .iter()
                                    .any(|part| matches!(part, MessagePart::ContextRecord(_)))
                            })
                            .map(crate::message::Message::text_concat)
                            .collect::<Vec<_>>()
                            .join("|")
                    })
                    .unwrap_or_default();
                Ok(Value::Str(text))
            })
        }
    }

    #[test]
    fn terminal_transition_happens_before_flow_end_emit() {
        let terminal = Cell::new(false);

        terminal_then_emit(
            || terminal.set(true),
            || assert!(terminal.get(), "FlowEnd emitted before terminal transition"),
        );
    }

    #[tokio::test]
    async fn sync_and_async_spawned_flows_inherit_invocation_snapshot() {
        for is_async in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("child.at");
            std::fs::write(&path, r#"flow child() -> string { return env("effort") }"#).unwrap();

            let registry = Arc::new(FlowRegistry::new());
            let root_run_id = crate::event::FlowRunId::now();
            let root_identity = registry
                .register_root(
                    "test-session".into(),
                    root_run_id.clone(),
                    crate::flow_authority::EffectiveAuthority::root(
                        &Default::default(),
                        false,
                        None,
                    ),
                )
                .unwrap();
            let mut ctx = ToolCtx::new()
                .with_registry(Arc::new(ToolRegistry::new()))
                .with_providers(Arc::new(ProviderRegistry::new()))
                .with_flow_registry(Arc::clone(&registry))
                .with_invocation_env(InvocationEnv::single("effort", Value::Str("high".into())));
            ctx.flow_run_id = Some(root_run_id);
            ctx.flow_identity = Some(root_identity);

            let result = AgentSpawn
                .call(
                    admitted_args(
                        &registry,
                        &ctx,
                        ToolArgs {
                            positional: Vec::new(),
                            named: vec![
                                (
                                    "flow".into(),
                                    Value::Str(format!("{}@child", path.display())),
                                ),
                                ("async".into(), Value::Bool(is_async)),
                            ],
                        },
                    ),
                    &ctx,
                )
                .await
                .unwrap();

            if !is_async {
                assert!(matches!(result, Value::Str(value) if value == "high"));
                continue;
            }

            let Value::Struct(fields) = result else {
                panic!("expected async spawn handle");
            };
            let handle = fields
                .into_iter()
                .find_map(|(name, value)| {
                    (name == "handle")
                        .then_some(value)
                        .and_then(|value| match value {
                            Value::Str(handle) => Some(handle),
                            _ => None,
                        })
                })
                .expect("async spawn handle");
            let status = tokio::time::timeout(std::time::Duration::from_secs(2), async {
                loop {
                    let status = registry
                        .lookup(&handle)
                        .unwrap()
                        .status
                        .lock()
                        .unwrap()
                        .clone();
                    if !status.is_running() {
                        break status;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            assert!(matches!(
                status,
                FlowRunStatus::Ok { final_text, .. } if final_text == "high"
            ));
        }
    }

    #[tokio::test]
    async fn async_spawn_announces_declared_model() {
        for (arguments, expected) in [
            (Vec::new(), "smart"),
            (
                vec![("model".into(), Value::Str("vendor/model".into()))],
                "vendor/model",
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("child.at");
            std::fs::write(
                &path,
                r#"flow child(model: string = "smart") -> string { return model }"#,
            )
            .unwrap();

            let registry = Arc::new(FlowRegistry::new());
            let root_run_id = crate::event::FlowRunId::now();
            let root_identity = registry
                .register_root(
                    "test-session".into(),
                    root_run_id.clone(),
                    crate::flow_authority::EffectiveAuthority::root(
                        &Default::default(),
                        false,
                        None,
                    ),
                )
                .unwrap();
            let (stream_tx, mut stream_rx) = tokio::sync::broadcast::channel(16);
            let mut ctx = ToolCtx::new()
                .with_registry(Arc::new(ToolRegistry::new()))
                .with_providers(Arc::new(ProviderRegistry::new()))
                .with_flow_registry(Arc::clone(&registry))
                .with_stream_tx(stream_tx);
            ctx.flow_run_id = Some(root_run_id);
            ctx.flow_identity = Some(root_identity);

            AgentSpawn
                .call(
                    admitted_args(
                        &registry,
                        &ctx,
                        ToolArgs {
                            positional: Vec::new(),
                            named: vec![
                                (
                                    "flow".into(),
                                    Value::Str(format!("{}@child", path.display())),
                                ),
                                ("async".into(), Value::Bool(true)),
                                ("arguments".into(), Value::Struct(arguments)),
                            ],
                        },
                    ),
                    &ctx,
                )
                .await
                .unwrap();

            let announced_model = tokio::time::timeout(std::time::Duration::from_secs(2), async {
                loop {
                    if let crate::stream::StreamFrame::SubAgentStarted { model, .. } =
                        stream_rx.recv().await.unwrap()
                    {
                        break model;
                    }
                }
            })
            .await
            .unwrap();
            assert_eq!(announced_model, expected);
        }
    }

    #[tokio::test]
    async fn flow_spawn_retains_sandbox_for_child_tool_invocations() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("child.at");
        std::fs::write(&path, r#"flow child() -> bool { return sandbox.probe() }"#).unwrap();

        let tools = Arc::new(ToolRegistry::new());
        tools.register(Arc::new(SandboxProbe));
        let flows = Arc::new(FlowRegistry::new());
        let broker = PermissionBroker::shared(Arc::clone(&flows));
        let root_run_id = crate::event::FlowRunId::now();
        let trust = crate::trust::TrustConfig::default();
        let root_identity = flows
            .register_root(
                "test-session".into(),
                root_run_id.clone(),
                crate::flow_authority::EffectiveAuthority::root(&trust, false, None),
            )
            .unwrap();
        let sandbox: Arc<dyn crate::sandbox::Sandbox> =
            Arc::new(crate::sandbox::SandboxExec::new(dir.path()));
        let mut ctx = ToolCtx::new()
            .with_registry(tools)
            .with_providers(Arc::new(ProviderRegistry::new()))
            .with_flow_registry(Arc::clone(&flows))
            .with_permission_broker(broker)
            .with_session_id("test-session")
            .with_trust(trust)
            .with_sandbox(sandbox)
            .for_tool_invocation(Tier::Two);
        ctx.flow_run_id = Some(root_run_id);
        ctx.flow_identity = Some(root_identity);

        let result = AgentSpawn
            .call(
                admitted_args(
                    &flows,
                    &ctx,
                    ToolArgs {
                        positional: Vec::new(),
                        named: vec![
                            (
                                "flow".into(),
                                Value::Str(format!("{}@child", path.display())),
                            ),
                            ("async".into(), Value::Bool(false)),
                        ],
                    },
                ),
                &ctx,
            )
            .await
            .unwrap();

        assert!(matches!(result, Value::Bool(true)));
    }

    #[tokio::test]
    async fn flow_spawn_owns_one_isolated_invocation_message() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("child.at");
        std::fs::write(
            &path,
            r#"flow child(user_prompt: string) -> string {
    contract { invocation { user_message: user_prompt } }
    return session.text()
}

flow plain(user_prompt: string) -> string {
    return session.text()
}"#,
        )
        .unwrap();

        let tools = Arc::new(ToolRegistry::new());
        tools.register(Arc::new(SessionTextProbe));
        let flows = Arc::new(FlowRegistry::new());
        let broker = PermissionBroker::shared(Arc::clone(&flows));
        let event_session = Arc::new(crate::session::Session::open_ephemeral());
        let root_run_id = crate::event::FlowRunId::now();
        let trust = crate::trust::TrustConfig::default();
        let root_identity = flows
            .register_root(
                "test-session".into(),
                root_run_id.clone(),
                crate::flow_authority::EffectiveAuthority::root(&trust, false, None),
            )
            .unwrap();
        let root_entry = flows.create_entry(
            "root".into(),
            "parent prompt".into(),
            String::new(),
            root_run_id.clone(),
        );
        let parent_messages = Arc::new(std::sync::Mutex::new(vec![
            crate::message::Message::user_text(crate::event::TurnId::now(), "parent prompt"),
        ]));
        let mut ctx = ToolCtx::new()
            .with_registry(tools)
            .with_providers(Arc::new(ProviderRegistry::new()))
            .with_flow_registry(Arc::clone(&flows))
            .with_permission_broker(broker)
            .with_events(event_session.sink().clone())
            .with_session_id("test-session")
            .with_trust(trust)
            .with_agent_entry(Arc::clone(&root_entry))
            .with_session_messages_handle(Arc::clone(&parent_messages));
        ctx.flow_run_id = Some(root_run_id);
        ctx.flow_identity = Some(root_identity);

        let result = AgentSpawn
            .call(
                admitted_args(
                    &flows,
                    &ctx,
                    ToolArgs {
                        positional: Vec::new(),
                        named: vec![
                            (
                                "flow".into(),
                                Value::Str(format!("{}@child", path.display())),
                            ),
                            ("async".into(), Value::Bool(false)),
                            (
                                "arguments".into(),
                                Value::Struct(vec![(
                                    "user_prompt".into(),
                                    Value::Str("child prompt".into()),
                                )]),
                            ),
                        ],
                    },
                ),
                &ctx,
            )
            .await
            .unwrap();

        assert!(matches!(result, Value::Str(text) if text == "child prompt"));
        assert_eq!(parent_messages.lock().unwrap().len(), 1);
        assert!(
            root_entry.messages.lock().unwrap().is_empty(),
            "sync child must not reuse the parent FlowEntry message segment"
        );

        let plain_result = AgentSpawn
            .call(
                admitted_args(
                    &flows,
                    &ctx,
                    ToolArgs {
                        positional: Vec::new(),
                        named: vec![
                            (
                                "flow".into(),
                                Value::Str(format!("{}@plain", path.display())),
                            ),
                            ("async".into(), Value::Bool(false)),
                            (
                                "arguments".into(),
                                Value::Struct(vec![(
                                    "user_prompt".into(),
                                    Value::Str("not implicit".into()),
                                )]),
                            ),
                        ],
                    },
                ),
                &ctx,
            )
            .await
            .unwrap();

        assert!(matches!(plain_result, Value::Str(text) if text.is_empty()));

        let async_result = AgentSpawn
            .call(
                admitted_args(
                    &flows,
                    &ctx,
                    ToolArgs {
                        positional: Vec::new(),
                        named: vec![
                            (
                                "flow".into(),
                                Value::Str(format!("{}@child", path.display())),
                            ),
                            ("async".into(), Value::Bool(true)),
                            (
                                "arguments".into(),
                                Value::Struct(vec![(
                                    "user_prompt".into(),
                                    Value::Str("async child prompt".into()),
                                )]),
                            ),
                        ],
                    },
                ),
                &ctx,
            )
            .await
            .unwrap();
        let Value::Struct(fields) = async_result else {
            panic!("expected async spawn handle");
        };
        let handle = fields
            .into_iter()
            .find_map(|(name, value)| match (name.as_str(), value) {
                ("handle", Value::Str(handle)) => Some(handle),
                _ => None,
            })
            .expect("async spawn handle");
        let entry = flows.lookup(&handle).unwrap();
        let status = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                let status = entry.status.lock().unwrap().clone();
                if !status.is_running() {
                    break status;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(matches!(
            status,
            FlowRunStatus::Ok { final_text, .. } if final_text == "async child prompt"
        ));
        let entry_messages = entry.messages.lock().unwrap();
        assert_eq!(entry_messages.len(), 2);
        assert!(matches!(
            entry_messages[0].parts.as_slice(),
            [MessagePart::ContextRecord(record)] if record.key() == "handoff.parent"
        ));
        let MessagePart::ContextRecord(handoff) = &entry_messages[0].parts[0] else {
            unreachable!("validated handoff record")
        };
        let rendered_handoff = handoff.render_for_model();
        assert!(rendered_handoff.contains("following_user_message"));
        assert!(rendered_handoff.contains("expected_result"));
        assert!(!rendered_handoff.contains("async child prompt"));
        assert_eq!(entry_messages[1].text_concat(), "async child prompt");
        drop(entry_messages);
        assert_eq!(parent_messages.lock().unwrap().len(), 1);
        assert!(root_entry.messages.lock().unwrap().is_empty());
        assert!(
            event_session.messages_full().is_empty(),
            "spawned handoff records must not project into root history"
        );
        let invocation_events = event_session
            .sink()
            .snapshot()
            .into_iter()
            .filter_map(|event| match event {
                crate::event::Event::UserMsg {
                    flow_run_id,
                    message,
                    ..
                } => Some((flow_run_id, message.text_concat())),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(invocation_events.len(), 2);
        assert!(
            invocation_events
                .iter()
                .all(|(flow_run_id, _)| flow_run_id.is_some()),
            "child invocation events must not project into root history"
        );
        let handoff_events = event_session
            .sink()
            .snapshot()
            .into_iter()
            .filter_map(|event| match event {
                crate::event::Event::SystemMsg {
                    flow_run_id,
                    message,
                    ..
                } if message.parts.iter().any(
                    |part| matches!(part, MessagePart::ContextRecord(record) if record.key() == "handoff.parent"),
                ) => Some(flow_run_id),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(handoff_events.len(), 3);
        assert!(handoff_events.iter().all(Option::is_some));
    }
}
