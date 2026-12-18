use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::error::RuntimeError;
use crate::value::Value;

/// Sendable boxed future used by provider and tool traits.
pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub type ToolResult = Result<Value, RuntimeError>;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    Zero,
    One,
    Two,
    Three,
    Four,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ApprovalLevel {
    Auto,
    Approve,
    Dangerous,
}

impl ApprovalLevel {
    pub fn from_tier(tier: Tier) -> Self {
        match tier {
            Tier::Zero => ApprovalLevel::Auto,
            Tier::One | Tier::Two => ApprovalLevel::Approve,
            Tier::Three | Tier::Four => ApprovalLevel::Dangerous,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelBehavior {
    AbortSafe,
    Revertible,
    Atomic,
    Irreversible,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvocationPlane {
    Ordinary,
    PermissionControl,
}

#[derive(Debug, Default, Clone)]
pub struct ToolArgs {
    pub positional: Vec<Value>,
    pub named: Vec<(String, Value)>,
}

impl ToolArgs {
    pub fn positional(&self, index: usize) -> Result<&Value, RuntimeError> {
        self.positional
            .get(index)
            .ok_or_else(|| RuntimeError::MissingArg(format!("positional[{index}]")))
    }

    pub fn named(&self, name: &str) -> Option<&Value> {
        self.named.iter().find(|(k, _)| k == name).map(|(_, v)| v)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HistorySegment {
    #[default]
    Root,
    Spawned,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PathOrigin {
    Omitted,
    Relative,
    ExplicitInside,
    ExplicitExternal,
    Unbound,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedPath {
    pub path: std::path::PathBuf,
    pub origin: PathOrigin,
}

#[derive(Clone, Default)]
enum ProjectBinding {
    #[default]
    Unbound,
    Bound(Option<crate::storage::ProjectContext>),
}

#[derive(Clone, Default)]
pub struct ToolCtx {
    pub(crate) mcp_service: Option<Arc<crate::mcp_service::McpService>>,
    /// Optional session-bound editor file/terminal transport, after native tool policy.
    pub editor_resources: Option<Arc<dyn crate::editor_resources::EditorResources>>,
    pub(crate) vm_run_options: Option<atman_rt::VmRunOptions>,
    pub(crate) instance_publication: Option<crate::flow_runtime::InstancePublication>,
    pub(crate) peer_client: Option<crate::flow_runtime::access::FlowClient>,
    pub(crate) child_results: Option<Arc<crate::agent_results::ResultInbox>>,
    pub(crate) result_route: Option<Arc<crate::agent_results::ResultRoute>>,
    pub goal_control: Option<Arc<crate::goal::GoalController>>,
    pub(crate) goal_resume_allowed: bool,
    pub cancel: CancellationToken,
    /// Cancelled when the persistent Flow that runs this call closes. Background work that
    /// outlives one call (such as a video job) ties itself to it so closing the Flow stops it.
    pub(crate) instance_lifetime: Option<CancellationToken>,
    pub turn_id: Option<crate::event::TurnId>,
    pub flow_run_id: Option<crate::event::FlowRunId>,
    pub history_segment: HistorySegment,
    pub event_seq: Option<u64>,
    pub prompt_resolver: Option<std::sync::Arc<dyn crate::rendezvous::PromptResolver>>,
    pub registry: Option<std::sync::Arc<ToolRegistry>>,
    pub sandbox: Option<std::sync::Arc<dyn crate::sandbox::Sandbox>>,
    pub events: Option<crate::event::EventSink>,
    pub stdout_broadcast: Option<tokio::sync::broadcast::Sender<String>>,
    pub session_messages: Option<std::sync::Arc<Vec<crate::message::Message>>>,
    pub session_messages_handle:
        Option<std::sync::Arc<std::sync::Mutex<Vec<crate::message::Message>>>>,
    pub session_runtime: Option<std::sync::Arc<crate::session::Session>>,
    pub(crate) context_records_session: Option<std::sync::Arc<crate::session::Session>>,
    pub(crate) deferred_input_session: Option<std::sync::Arc<crate::session::Session>>,
    pub compact_lock_handle: Option<std::sync::Arc<tokio::sync::Mutex<()>>>,
    pub(crate) context_epoch_handle: Option<std::sync::Arc<std::sync::atomic::AtomicU64>>,
    pub(crate) context_prefix_tracker:
        Option<std::sync::Arc<std::sync::Mutex<crate::context_plan::ContextPrefixTracker>>>,
    pub current_node_id: Option<String>,
    pub stream_tx: Option<tokio::sync::broadcast::Sender<crate::stream::StreamFrame>>,
    pub read_files:
        Option<std::sync::Arc<std::sync::Mutex<std::collections::HashSet<std::path::PathBuf>>>>,
    pub approval: Option<std::sync::Arc<crate::session::ApprovalRegistry>>,
    pub permission_broker: Option<std::sync::Arc<crate::permission::PermissionBroker>>,
    pub(crate) invocation_authorization: Option<crate::permission::InvocationAuthorization>,
    pub forms: Option<std::sync::Arc<crate::session::FormRegistry>>,
    pub providers: Option<std::sync::Arc<crate::provider::ProviderRegistry>>,
    pub session_dir: Option<std::path::PathBuf>,
    pub output_store: Option<std::sync::Arc<crate::tools::tool_output::OutputStore>>,
    pub data_root: Option<std::path::PathBuf>,
    /// Daemon/runtime data root (`~/.local/share/atman` or `--data-dir`) for host-level stores such as previews.
    pub runtime_data_dir: Option<std::path::PathBuf>,
    /// Optional override path for `hosts.toml` (used by tests and isolated environments).
    pub remote_hosts_path: Option<std::path::PathBuf>,
    pub project_index: Option<std::sync::Arc<crate::index::AnchorIndex>>,
    project_binding: ProjectBinding,
    pub fs_access: crate::fs_access::FsAccessPolicy,
    pub workspace: Option<crate::git_workspace::WorkspaceBinding>,
    pub flow_workspace_service: Option<std::sync::Arc<crate::flow_workspace::FlowWorkspaceService>>,
    /// Host configuration hooks, shared as immutable code by persistent peers.
    pub lifecycle_hooks: Option<Arc<crate::lifecycle::LifecycleRunner>>,
    pub lifecycle_fire_tx:
        Option<tokio::sync::mpsc::UnboundedSender<atman_rt::ast::LifecycleEvent>>,
    pub bg_registry: Option<std::sync::Arc<crate::tools::bash_bg::BgRegistry>>,
    pub term_registry: Option<std::sync::Arc<crate::tools::term::TermRegistry>>,
    pub watch_hub: Option<std::sync::Arc<crate::watch::WatchHub>>,
    pub flow_registry: Option<std::sync::Arc<crate::tools::agent_ctrl::FlowRegistry>>,
    pub flow_identity: Option<std::sync::Arc<crate::flow_authority::FlowIdentity>>,
    pub task_registry: Option<crate::task_registry::TaskRegistry>,
    pub session_id: Option<String>,
    pub trust: Option<crate::trust::TrustConfig>,
    pub safety: Option<crate::safety::SafetyConfig>,
    pub current_model: Option<String>,
    pub call_intent: Option<crate::message::ToolCallIntent>,
    pub tool_use_id: Option<String>,
    pub(crate) model_tool_exposures: Option<ToolExposureRegistry>,
    pub(crate) model_mcp_scope: Option<McpToolScope>,
    pub(crate) model_tool_catalog: Option<Arc<crate::tools::capability::ToolCatalog>>,
    pub(crate) invocation_env: crate::invocation_env::InvocationEnv,
    pub watch_rules: Option<crate::streaming::WatchRules>,
    /// Called when memory.recent_turns is invoked, with the count of returned messages.
    pub on_memory_recent: Option<std::sync::Arc<dyn Fn(u16) + Send + Sync>>,
    pub history_store: Option<std::sync::Arc<dyn crate::history_store::HistoryStore>>,
    pub agent_entry: Option<std::sync::Arc<crate::tools::agent_ctrl::FlowEntry>>,
    pub tool_output_budget: crate::tools::tool_output::ToolOutputBudget,
}

#[derive(Clone, Default)]
pub(crate) struct ToolExposureRegistry {
    pending: std::sync::Arc<
        std::sync::Mutex<std::collections::HashMap<ToolExposureKey, PendingToolExposure>>,
    >,
}

struct PendingToolExposure {
    remaining: usize,
    authorization: Result<ToolRequestAuthorization, ToolExposureError>,
}

#[derive(Clone, Default)]
pub(crate) struct ToolRequestAuthorization {
    pub mcp: Option<McpToolScope>,
    pub catalog: Option<Arc<crate::tools::capability::ToolCatalog>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ToolExposureError {
    NotExposed {
        exposed_names: Arc<std::collections::HashSet<String>>,
        scope: McpToolScope,
    },
    AmbiguousCallId,
    MissingReceipt,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum McpToolScope {
    All,
    Selectors(std::collections::BTreeSet<String>),
}

impl Default for McpToolScope {
    fn default() -> Self {
        Self::Selectors(Default::default())
    }
}

impl McpToolScope {
    pub(crate) fn permits_server(&self, server: &str) -> bool {
        let namespace = crate::mcp::mcp_tool_namespace(server);
        match self {
            Self::All => true,
            Self::Selectors(selectors) => selectors.iter().any(|selector| {
                selector.strip_suffix('*').map_or_else(
                    || selector.starts_with(&namespace),
                    |prefix| namespace.starts_with(prefix) || prefix.starts_with(&namespace),
                )
            }),
        }
    }

    pub(crate) fn permits(&self, name: &str) -> bool {
        if !name.starts_with("mcp.") || crate::tools::mcp::CONTROL_TOOL_NAMES.contains(&name) {
            return false;
        }
        match self {
            Self::All => true,
            Self::Selectors(selectors) => selectors.iter().any(|selector| {
                selector == name
                    || selector
                        .strip_suffix('*')
                        .is_some_and(|prefix| name.starts_with(prefix))
            }),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ToolExposureKey {
    flow_run_id: Option<crate::event::FlowRunId>,
    tool_use_id: String,
    tool_name: String,
}

impl ToolExposureRegistry {
    #[cfg(test)]
    pub(crate) fn register_response<I, S>(
        &self,
        flow_run_id: Option<&crate::event::FlowRunId>,
        message: &crate::message::Message,
        exposed_names: I,
    ) where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let exposed_names: std::collections::HashSet<String> = exposed_names
            .into_iter()
            .map(|name| name.as_ref().to_string())
            .collect();
        let scope = McpToolScope::Selectors(exposed_names.iter().cloned().collect());
        self.register_response_with_mcp_scope(flow_run_id, message, exposed_names, scope);
    }

    #[cfg(test)]
    pub(crate) fn register_response_with_mcp_scope<I, S>(
        &self,
        flow_run_id: Option<&crate::event::FlowRunId>,
        message: &crate::message::Message,
        exposed_names: I,
        scope: McpToolScope,
    ) where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.register_scoped_response(
            flow_run_id,
            message,
            exposed_names,
            ToolRequestAuthorization {
                mcp: Some(scope),
                catalog: None,
            },
        );
    }

    pub(crate) fn register_scoped_response<I, S>(
        &self,
        flow_run_id: Option<&crate::event::FlowRunId>,
        message: &crate::message::Message,
        exposed_names: I,
        authorization: ToolRequestAuthorization,
    ) where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let exposed_names: std::collections::HashSet<String> = exposed_names
            .into_iter()
            .map(|name| name.as_ref().to_string())
            .collect();
        let mut id_counts = std::collections::HashMap::new();
        for part in &message.parts {
            if let crate::message::MessagePart::ToolUse { id, .. } = part {
                *id_counts.entry(id.as_str()).or_insert(0usize) += 1;
            }
        }

        let mut pending = self.pending.lock().unwrap();
        let exposed_names = Arc::new(exposed_names);
        for part in &message.parts {
            let crate::message::MessagePart::ToolUse { id, name, .. } = part else {
                continue;
            };
            let authorization = if id_counts.get(id.as_str()) != Some(&1) {
                Err(ToolExposureError::AmbiguousCallId)
            } else if !exposed_names.contains(name) {
                Err(ToolExposureError::NotExposed {
                    exposed_names: Arc::clone(&exposed_names),
                    scope: authorization.mcp.clone().unwrap_or_default(),
                })
            } else {
                Ok(authorization.clone())
            };
            pending
                .entry(ToolExposureKey {
                    flow_run_id: flow_run_id.cloned(),
                    tool_use_id: id.clone(),
                    tool_name: name.clone(),
                })
                .and_modify(|exposure| {
                    // Wire IDs can repeat across responses. An outstanding collision
                    // cannot identify which request authorized either invocation.
                    exposure.remaining += 1;
                    exposure.authorization = Err(ToolExposureError::AmbiguousCallId);
                })
                .or_insert(PendingToolExposure {
                    remaining: 1,
                    authorization,
                });
        }
    }

    #[cfg(test)]
    pub(crate) fn claim(
        &self,
        flow_run_id: Option<&crate::event::FlowRunId>,
        tool_use_id: &str,
        tool_name: &str,
    ) -> bool {
        self.claim_with_mcp_scope(flow_run_id, tool_use_id, tool_name)
            .is_ok()
    }

    #[cfg(test)]
    pub(crate) fn claim_with_mcp_scope(
        &self,
        flow_run_id: Option<&crate::event::FlowRunId>,
        tool_use_id: &str,
        tool_name: &str,
    ) -> Result<McpToolScope, ToolExposureError> {
        self.claim_authorization(flow_run_id, tool_use_id, tool_name)
            .map(|authorization| authorization.mcp.unwrap_or_default())
    }

    pub(crate) fn claim_authorization(
        &self,
        flow_run_id: Option<&crate::event::FlowRunId>,
        tool_use_id: &str,
        tool_name: &str,
    ) -> Result<ToolRequestAuthorization, ToolExposureError> {
        let key = ToolExposureKey {
            flow_run_id: flow_run_id.cloned(),
            tool_use_id: tool_use_id.to_string(),
            tool_name: tool_name.to_string(),
        };
        let mut pending = self.pending.lock().unwrap();
        let exposure = pending
            .get_mut(&key)
            .ok_or(ToolExposureError::MissingReceipt)?;
        exposure.remaining -= 1;
        let authorization = exposure.authorization.clone();
        if exposure.remaining == 0 {
            pending.remove(&key);
        }
        authorization
    }
}

impl ToolCtx {
    pub fn mcp_service(&self) -> Option<&Arc<crate::mcp_service::McpService>> {
        self.mcp_service.as_ref()
    }

    pub fn project(&self) -> Option<&crate::storage::ProjectContext> {
        match &self.project_binding {
            ProjectBinding::Unbound => None,
            ProjectBinding::Bound(project) => project.as_ref(),
        }
    }

    pub(crate) fn has_project_binding(&self) -> bool {
        matches!(self.project_binding, ProjectBinding::Bound(_))
    }

    /// Create an explicit resource context without retaining services from another project.
    pub fn for_project(project: Option<crate::storage::ProjectContext>) -> Self {
        Self {
            fs_access: crate::fs_access::FsAccessPolicy {
                workspace: project.as_ref().map(|project| project.root().to_path_buf()),
                ..Default::default()
            },
            project_binding: ProjectBinding::Bound(project),
            ..Default::default()
        }
    }

    /// Identity-bound peer access supplied by the executing instance's host.
    pub fn flow_client(&self) -> Option<&crate::flow_runtime::access::FlowClient> {
        self.peer_client.as_ref()
    }

    /// Attach an identity-bound `FlowClient` to this tool context.
    pub fn with_flow_client(mut self, client: crate::flow_runtime::access::FlowClient) -> Self {
        self.peer_client = Some(client);
        self
    }

    pub(crate) fn instance_client(
        &self,
    ) -> Result<Option<&crate::flow_runtime::access::FlowClient>, crate::RuntimeError> {
        let address = self
            .flow_identity
            .as_ref()
            .and_then(|identity| identity.instance.as_ref())
            .or_else(|| {
                self.session_runtime
                    .as_ref()
                    .and_then(|session| session.flow_instance())
            });
        let Some(address) = address else {
            return Ok(None);
        };
        self.flow_client()
            .filter(|client| client.source() == address)
            .map(Some)
            .ok_or_else(|| {
                crate::RuntimeError::ToolFailed(
                    "operation requires this instance's host binding".into(),
                )
            })
    }

    pub(crate) fn result_inbox(&self) -> Option<Arc<crate::agent_results::ResultInbox>> {
        self.child_results
            .clone()
            .or_else(|| {
                self.goal_control
                    .as_ref()
                    .map(|control| control.child_results.clone())
            })
            .or_else(|| {
                self.session_runtime
                    .as_ref()
                    .map(|session| session.goal_control.child_results.clone())
            })
    }

    pub(crate) fn publish_final_answer(&self, message: &crate::message::Message) {
        if message.origin == crate::message::MessageOrigin::FinalAnswer
            && let Some(answer) = crate::tools::final_answer::extract(message)
        {
            let turn = self.turn_id.as_ref().unwrap_or(&message.turn_id);
            if let Some(route) = &self.result_route
                && let Some(run_id) = &self.flow_run_id
            {
                route.publish(run_id.clone(), turn.clone(), answer.clone());
            }
            // Make the result claimable before waking synchronous flow waiters.
            if let Some(entry) = &self.agent_entry {
                entry.publish_final_answer(turn, &answer);
            }
        }
    }

    pub(crate) async fn enter_goal_operation(
        &self,
        tool: &dyn Tool,
    ) -> Result<Option<crate::goal::GoalOperation>, RuntimeError> {
        let Some(control) = &self.goal_control else {
            return Ok(None);
        };
        if tool.manages_goal_operations() {
            control.wait(&self.cancel).await?;
            Ok(None)
        } else {
            control.enter(&self.cancel).await.map(Some)
        }
    }

    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_anchors(
        mut self,
        turn_id: Option<crate::event::TurnId>,
        flow_run_id: Option<crate::event::FlowRunId>,
        event_seq: Option<u64>,
    ) -> Self {
        self.turn_id = turn_id;
        self.flow_run_id = flow_run_id;
        self.event_seq = event_seq;
        self
    }

    pub fn with_history_segment(mut self, segment: HistorySegment) -> Self {
        self.history_segment = segment;
        self
    }

    pub fn with_call_intent(mut self, call_intent: Option<crate::message::ToolCallIntent>) -> Self {
        self.call_intent = call_intent;
        self
    }

    pub fn with_tool_use_id(mut self, tool_use_id: impl Into<String>) -> Self {
        self.tool_use_id = Some(tool_use_id.into());
        self
    }

    pub(crate) fn with_invocation_env(
        mut self,
        invocation_env: crate::invocation_env::InvocationEnv,
    ) -> Self {
        self.invocation_env = invocation_env;
        self
    }

    pub fn message_flow_run_id(&self) -> Option<crate::event::FlowRunId> {
        match self.history_segment {
            HistorySegment::Root => None,
            HistorySegment::Spawned => self.flow_run_id.clone(),
        }
    }

    pub fn with_registry(mut self, registry: std::sync::Arc<ToolRegistry>) -> Self {
        self.registry = Some(registry);
        self
    }

    pub fn with_sandbox(mut self, sandbox: std::sync::Arc<dyn crate::sandbox::Sandbox>) -> Self {
        self.sandbox = Some(sandbox);
        self
    }

    pub fn with_events(mut self, events: crate::event::EventSink) -> Self {
        self.events = Some(events);
        self
    }

    pub fn with_stdout_broadcast(mut self, tx: tokio::sync::broadcast::Sender<String>) -> Self {
        self.stdout_broadcast = Some(tx);
        self
    }

    pub fn with_session_messages(
        mut self,
        msgs: std::sync::Arc<Vec<crate::message::Message>>,
    ) -> Self {
        self.session_messages = Some(msgs);
        self
    }

    pub fn with_session_messages_handle(
        mut self,
        handle: std::sync::Arc<std::sync::Mutex<Vec<crate::message::Message>>>,
    ) -> Self {
        self.session_messages_handle = Some(handle);
        self
    }

    pub fn with_session_runtime(
        mut self,
        session: std::sync::Arc<crate::session::Session>,
    ) -> Self {
        self.deferred_input_session = Some(session.clone());
        self.session_runtime = Some(session);
        self
    }

    pub fn with_compact_lock_handle(
        mut self,
        handle: std::sync::Arc<tokio::sync::Mutex<()>>,
    ) -> Self {
        self.compact_lock_handle = Some(handle);
        self
    }

    pub(crate) fn context_epoch_seed(&self) -> Option<String> {
        self.context_epoch_handle.as_ref().map(|epoch| {
            format!(
                "generation:{}",
                epoch.load(std::sync::atomic::Ordering::Relaxed)
            )
        })
    }

    pub(crate) fn advance_context_epoch(&self) {
        if let Some(epoch) = self.context_epoch_handle.as_ref() {
            epoch.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    pub fn with_current_node(mut self, node_id: Option<String>) -> Self {
        self.current_node_id = node_id;
        self
    }

    pub fn with_read_files(
        mut self,
        set: std::sync::Arc<std::sync::Mutex<std::collections::HashSet<std::path::PathBuf>>>,
    ) -> Self {
        self.read_files = Some(set);
        self
    }

    pub fn with_providers(
        mut self,
        providers: std::sync::Arc<crate::provider::ProviderRegistry>,
    ) -> Self {
        self.providers = Some(providers);
        self
    }

    pub fn with_session_dir(mut self, dir: std::path::PathBuf) -> Self {
        self.output_store = Some(std::sync::Arc::new(
            crate::tools::tool_output::OutputStore::at(dir.clone()),
        ));
        self.session_dir = Some(dir);
        self
    }

    pub fn with_output_store(
        mut self,
        store: std::sync::Arc<crate::tools::tool_output::OutputStore>,
    ) -> Self {
        self.output_store = Some(store);
        self
    }

    pub fn with_data_root(mut self, dir: std::path::PathBuf) -> Self {
        self.data_root = Some(dir);
        self
    }

    pub fn with_approval(
        mut self,
        approval: std::sync::Arc<crate::session::ApprovalRegistry>,
    ) -> Self {
        self.approval = Some(approval);
        self
    }

    pub fn with_permission_broker(
        mut self,
        broker: std::sync::Arc<crate::permission::PermissionBroker>,
    ) -> Self {
        self.permission_broker = Some(broker);
        self
    }

    // A per-call clone prevents concurrent dispatch entries from sharing permits.
    pub(crate) fn authorized_for(
        &self,
        authorization: crate::permission::InvocationAuthorization,
    ) -> Self {
        let mut ctx = self.clone();
        ctx.invocation_authorization = Some(authorization);
        ctx
    }

    pub(crate) fn invocation_authorization(
        &self,
    ) -> Option<&crate::permission::InvocationAuthorization> {
        self.invocation_authorization.as_ref()
    }

    pub(crate) fn invocation_authorization_for(
        &self,
        tool_name: &str,
    ) -> Result<&crate::permission::InvocationAuthorization, crate::error::RuntimeError> {
        let authorization = self.invocation_authorization.as_ref().ok_or_else(|| {
            crate::error::RuntimeError::ToolFailed(format!(
                "{tool_name}: missing invocation authorization"
            ))
        })?;
        if authorization.tool_name() != tool_name {
            return Err(crate::error::RuntimeError::ToolFailed(format!(
                "{tool_name}: invocation authorization belongs to {}",
                authorization.tool_name()
            )));
        }
        Ok(authorization)
    }

    pub fn with_fs_access(mut self, policy: crate::fs_access::FsAccessPolicy) -> Self {
        self.fs_access = policy;
        self
    }

    pub fn with_workspace(mut self, binding: crate::git_workspace::WorkspaceBinding) -> Self {
        self.fs_access.workspace = Some(binding.path.clone());
        self.workspace = Some(binding);
        self
    }

    pub fn with_flow_workspace_service(
        mut self,
        service: std::sync::Arc<crate::flow_workspace::FlowWorkspaceService>,
    ) -> Self {
        self.flow_workspace_service = Some(service);
        self
    }

    pub fn resolve_cwd(
        &self,
        explicit: Option<&std::path::Path>,
    ) -> Result<std::path::PathBuf, RuntimeError> {
        Ok(self.resolve_cwd_with_origin(explicit)?.path)
    }

    pub fn resolve_cwd_with_origin(
        &self,
        explicit: Option<&std::path::Path>,
    ) -> Result<ResolvedPath, RuntimeError> {
        match explicit {
            Some(path) => self.resolve_path_with_origin(path),
            None => {
                let mut resolved = self.resolve_path_with_origin(std::path::Path::new("."))?;
                resolved.origin = if self.bound_path_root().is_some() {
                    PathOrigin::Omitted
                } else {
                    PathOrigin::Unbound
                };
                Ok(resolved)
            }
        }
    }

    pub fn resolve_path(&self, path: &std::path::Path) -> Result<std::path::PathBuf, RuntimeError> {
        Ok(self.resolve_path_with_origin(path)?.path)
    }

    fn bound_path_root(&self) -> Option<&std::path::Path> {
        if let Some(identity) = self
            .flow_identity
            .as_ref()
            .filter(|identity| identity.instance.is_some())
        {
            identity.effective_authority.workspace_root.as_deref()
        } else {
            self.workspace
                .as_ref()
                .map(|binding| binding.path.as_path())
                .or_else(|| self.project().map(|project| project.root()))
        }
    }

    pub fn resolve_path_with_origin(
        &self,
        path: &std::path::Path,
    ) -> Result<ResolvedPath, RuntimeError> {
        let Some(base) = self.bound_path_root() else {
            if self
                .flow_identity
                .as_ref()
                .is_some_and(|identity| identity.instance.is_some())
                || matches!(self.project_binding, ProjectBinding::Bound(_))
            {
                if !path.is_absolute() {
                    return Err(RuntimeError::ToolFailed(
                        "flow has no working directory; use an absolute path or bind a project"
                            .into(),
                    ));
                }
                return Ok(ResolvedPath {
                    path: crate::fs_access::canonicalize_stable(path),
                    origin: PathOrigin::ExplicitExternal,
                });
            }
            let base = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
            let candidate = if path.is_absolute() {
                path.to_path_buf()
            } else {
                base.join(path)
            };
            return Ok(ResolvedPath {
                path: crate::fs_access::canonicalize_stable(&candidate),
                origin: PathOrigin::Unbound,
            });
        };
        let root = crate::fs_access::canonicalize_stable(base);
        let candidate = if path.is_absolute() {
            path.to_path_buf()
        } else {
            base.join(path)
        };
        let resolved = crate::fs_access::canonicalize_stable(&candidate);
        if path.is_absolute() {
            return Ok(ResolvedPath {
                origin: if resolved.starts_with(&root) {
                    PathOrigin::ExplicitInside
                } else {
                    PathOrigin::ExplicitExternal
                },
                path: resolved,
            });
        }
        if !resolved.starts_with(&root) {
            return Err(RuntimeError::ToolFailed(format!(
                "managed workspace path {} escapes workspace root {}",
                path.display(),
                base.display()
            )));
        }
        Ok(ResolvedPath {
            path: resolved,
            origin: PathOrigin::Relative,
        })
    }

    pub fn with_lifecycle_fire_tx(
        mut self,
        tx: tokio::sync::mpsc::UnboundedSender<atman_rt::ast::LifecycleEvent>,
    ) -> Self {
        self.lifecycle_fire_tx = Some(tx);
        self
    }

    pub fn with_forms(mut self, forms: std::sync::Arc<crate::session::FormRegistry>) -> Self {
        self.forms = Some(forms);
        self
    }

    pub fn with_bg_registry(
        mut self,
        registry: std::sync::Arc<crate::tools::bash_bg::BgRegistry>,
    ) -> Self {
        self.bg_registry = Some(registry);
        self
    }

    pub fn with_session_id(mut self, id: impl Into<String>) -> Self {
        self.session_id = Some(id.into());
        self
    }

    pub fn with_trust(mut self, trust: crate::trust::TrustConfig) -> Self {
        self.trust = Some(trust);
        self
    }

    /// Freezes the active trust policy for one tool invocation. The broker uses
    /// this snapshot to mint an invocation authorization carrying the selected
    /// execution boundary.
    pub fn for_tool_invocation(mut self, _tier: Tier) -> Self {
        if let Some(session) = self.session_runtime.as_ref() {
            self.trust = Some(session.trust_config());
        }
        self
    }

    pub fn with_safety(mut self, safety: crate::safety::SafetyConfig) -> Self {
        self.safety = Some(safety);
        self
    }

    pub fn with_current_model(mut self, model: impl Into<String>) -> Self {
        self.current_model = Some(model.into());
        self
    }

    pub fn with_watch_rules(mut self, rules: crate::streaming::WatchRules) -> Self {
        self.watch_rules = Some(rules);
        self
    }

    pub fn with_term_registry(
        mut self,
        registry: std::sync::Arc<crate::tools::term::TermRegistry>,
    ) -> Self {
        self.term_registry = Some(registry);
        self
    }

    pub fn with_watch_hub(mut self, hub: std::sync::Arc<crate::watch::WatchHub>) -> Self {
        self.watch_hub = Some(hub);
        self
    }

    pub fn with_flow_registry(
        mut self,
        registry: std::sync::Arc<crate::tools::agent_ctrl::FlowRegistry>,
    ) -> Self {
        self.flow_registry = Some(registry);
        self
    }

    pub fn with_task_registry(mut self, registry: crate::task_registry::TaskRegistry) -> Self {
        self.task_registry = Some(registry);
        self
    }

    pub fn note_read(&self, path: &std::path::Path) {
        if let Some(set) = &self.read_files
            && let Ok(mut lock) = set.lock()
        {
            lock.insert(path.to_path_buf());
        }
    }

    pub fn has_read(&self, path: &std::path::Path) -> bool {
        self.read_files
            .as_ref()
            .and_then(|set| set.lock().ok().map(|lock| lock.contains(path)))
            .unwrap_or(false)
    }

    pub fn with_project_index(mut self, idx: std::sync::Arc<crate::index::AnchorIndex>) -> Self {
        self.project_index = Some(idx);
        self
    }

    pub fn with_history_store(
        mut self,
        store: std::sync::Arc<dyn crate::history_store::HistoryStore>,
    ) -> Self {
        self.history_store = Some(store);
        self
    }

    pub fn with_agent_entry(
        mut self,
        entry: std::sync::Arc<crate::tools::agent_ctrl::FlowEntry>,
    ) -> Self {
        self.agent_entry = Some(entry);
        self
    }

    pub fn with_stream_tx(
        mut self,
        tx: tokio::sync::broadcast::Sender<crate::stream::StreamFrame>,
    ) -> Self {
        self.stream_tx = Some(tx);
        self
    }
}

pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn tier(&self) -> Tier;
    /// Orchestrators count their inner effects instead of their entire suspended call.
    fn manages_goal_operations(&self) -> bool {
        false
    }
    fn requires_call_intent(&self) -> bool {
        true
    }
    fn invocation_plane(&self) -> InvocationPlane {
        InvocationPlane::Ordinary
    }
    fn scheduling_claims(
        &self,
        _args: &ToolArgs,
        _ctx: &ToolCtx,
    ) -> Result<crate::tool_schedule::SchedulingClaims, RuntimeError> {
        Ok(crate::tool_schedule::SchedulingClaims::opaque())
    }
    fn approval_level(&self, _args: &ToolArgs, _ctx: &ToolCtx) -> ApprovalLevel {
        ApprovalLevel::from_tier(self.tier())
    }
    /// Effective permission tier for a specific call. Defaults to `self.tier()`, allowing
    /// tools with read-only `dry_run: true` modes to avoid gating read-only previews on write tiers.
    fn invocation_tier(&self, _args: &ToolArgs, _ctx: &ToolCtx) -> Tier {
        self.tier()
    }
    fn cancel_behavior(&self) -> CancelBehavior {
        CancelBehavior::AbortSafe
    }
    fn call_mode(&self) -> atman_rt::ToolCallMode {
        atman_rt::ToolCallMode::Immediate
    }
    fn description(&self) -> Option<&str> {
        None
    }
    fn mcp_identity(&self) -> Option<(&str, &str)> {
        None
    }
    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({"type": "object"})
    }
    // Defaulting to none avoids treating arbitrary command or URL arguments as paths.
    fn invocation_provenance(
        &self,
        _args: &ToolArgs,
        _ctx: &ToolCtx,
    ) -> Result<crate::permission::ResourceProvenance, RuntimeError> {
        Ok(crate::permission::ResourceProvenance::none())
    }
    fn model_followups(&self, _result: &Value, _ctx: &ToolCtx) -> Vec<crate::message::Message> {
        Vec::new()
    }
    fn call<'a>(&'a self, args: ToolArgs, ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult>;
    fn preview_call<'a>(
        &'a self,
        _args: &'a ToolArgs,
        _ctx: &'a ToolCtx,
    ) -> BoxFut<'a, Option<String>> {
        Box::pin(async { None })
    }
}

/// Metadata for a function-backed tool.
pub struct ToolDefinition {
    name: String,
    tier: Tier,
    description: Option<String>,
    input_schema: serde_json::Value,
    cancel_behavior: CancelBehavior,
    call_mode: atman_rt::ToolCallMode,
    requires_call_intent: bool,
    scheduling_claims: SchedulingClaimsFn,
}

type SchedulingClaimsFn = std::sync::Arc<
    dyn Fn(&ToolArgs, &ToolCtx) -> Result<crate::tool_schedule::SchedulingClaims, RuntimeError>
        + Send
        + Sync,
>;

impl ToolDefinition {
    pub fn new(name: impl Into<String>, tier: Tier) -> Self {
        Self {
            name: name.into(),
            tier,
            description: None,
            input_schema: serde_json::json!({"type": "object"}),
            cancel_behavior: CancelBehavior::AbortSafe,
            call_mode: atman_rt::ToolCallMode::Immediate,
            requires_call_intent: true,
            scheduling_claims: std::sync::Arc::new(|_, _| {
                Ok(crate::tool_schedule::SchedulingClaims::opaque())
            }),
        }
    }

    pub(crate) fn from_tool(tool: &dyn Tool) -> Self {
        Self {
            name: tool.name().to_owned(),
            tier: tool.tier(),
            description: tool.description().map(str::to_owned),
            input_schema: tool.input_schema(),
            cancel_behavior: tool.cancel_behavior(),
            call_mode: tool.call_mode(),
            requires_call_intent: tool.requires_call_intent(),
            scheduling_claims: std::sync::Arc::new(|_, _| {
                Ok(crate::tool_schedule::SchedulingClaims::opaque())
            }),
        }
    }

    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn input_schema(mut self, schema: serde_json::Value) -> Self {
        self.input_schema = schema;
        self
    }

    pub fn cancel_behavior(mut self, behavior: CancelBehavior) -> Self {
        self.cancel_behavior = behavior;
        self
    }

    /// Controls whether an Atman call executes immediately or yields a cold future.
    pub fn call_mode(mut self, mode: atman_rt::ToolCallMode) -> Self {
        self.call_mode = mode;
        self
    }

    pub fn requires_call_intent(mut self, required: bool) -> Self {
        self.requires_call_intent = required;
        self
    }

    pub fn scheduling_claims_with<F>(mut self, claims: F) -> Self
    where
        F: Fn(&ToolArgs, &ToolCtx) -> Result<crate::tool_schedule::SchedulingClaims, RuntimeError>
            + Send
            + Sync
            + 'static,
    {
        self.scheduling_claims = std::sync::Arc::new(claims);
        self
    }

    pub fn scheduling_claims(self, claims: crate::tool_schedule::SchedulingClaims) -> Self {
        self.scheduling_claims_with(move |_, _| Ok(claims.clone()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RegisterError {
    #[error("tool name cannot be empty")]
    EmptyName,
    #[error("tool name `{0}` is reserved for an evaluator intrinsic")]
    ReservedName(String),
}

struct FunctionTool<F, Fut> {
    definition: ToolDefinition,
    handler: F,
    future: std::marker::PhantomData<fn() -> Fut>,
}

impl<F, Fut> Tool for FunctionTool<F, Fut>
where
    F: Fn(ToolArgs, ToolCtx) -> Fut + Send + Sync,
    Fut: Future<Output = ToolResult> + Send + 'static,
{
    fn name(&self) -> &str {
        &self.definition.name
    }

    fn tier(&self) -> Tier {
        self.definition.tier
    }

    fn description(&self) -> Option<&str> {
        self.definition.description.as_deref()
    }

    fn input_schema(&self) -> serde_json::Value {
        self.definition.input_schema.clone()
    }

    fn cancel_behavior(&self) -> CancelBehavior {
        self.definition.cancel_behavior
    }

    fn call_mode(&self) -> atman_rt::ToolCallMode {
        self.definition.call_mode
    }

    fn requires_call_intent(&self) -> bool {
        self.definition.requires_call_intent
    }

    fn scheduling_claims(
        &self,
        args: &ToolArgs,
        ctx: &ToolCtx,
    ) -> Result<crate::tool_schedule::SchedulingClaims, RuntimeError> {
        (self.definition.scheduling_claims)(args, ctx)
    }

    fn call<'a>(&'a self, args: ToolArgs, ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
        Box::pin((self.handler)(args, ctx.clone()))
    }
}

pub fn tool_spec(tool: &dyn Tool) -> ToolSpec {
    let mut input_schema = tool.input_schema();
    if tool.requires_call_intent() {
        decorate_tool_input_schema(&mut input_schema);
    }
    canonicalize_json_object_keys(&mut input_schema);
    ToolSpec {
        name: tool.name().to_string(),
        description: tool.description().map(str::to_string),
        input_schema,
    }
}

pub(crate) fn canonicalize_json_object_keys(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(object) => {
            let mut entries: Vec<_> = std::mem::take(object).into_iter().collect();
            for (_, value) in &mut entries {
                canonicalize_json_object_keys(value);
            }
            entries.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
            object.extend(entries);
        }
        serde_json::Value::Array(items) => {
            for item in items {
                canonicalize_json_object_keys(item);
            }
        }
        _ => {}
    }
}

fn tool_call_intent_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "string",
        "minLength": 1,
        "maxLength": crate::message::TOOL_CALL_INTENT_MAX_CHARS,
        "pattern": "\\S"
    })
}

fn decorate_tool_input_schema(schema: &mut serde_json::Value) {
    let Some(root) = schema.as_object_mut() else {
        return;
    };
    if root.get("type").and_then(serde_json::Value::as_str) != Some("object") {
        return;
    }
    if root
        .get("properties")
        .and_then(serde_json::Value::as_object)
        .is_some_and(|properties| properties.contains_key(crate::message::TOOL_CALL_INTENT_FIELD))
    {
        return;
    }
    {
        let properties = root
            .entry("properties")
            .or_insert_with(|| serde_json::Value::Object(Default::default()));
        let Some(properties) = properties.as_object_mut() else {
            return;
        };
        properties.insert(
            crate::message::TOOL_CALL_INTENT_FIELD.into(),
            tool_call_intent_schema(),
        );
    }
    let required = root
        .entry("required")
        .or_insert_with(|| serde_json::Value::Array(Vec::new()));
    let Some(required) = required.as_array_mut() else {
        return;
    };
    if !required
        .iter()
        .any(|field| field.as_str() == Some(crate::message::TOOL_CALL_INTENT_FIELD))
    {
        required.push(crate::message::TOOL_CALL_INTENT_FIELD.into());
    }
}

fn tool_spec_call_intent_support(tool_name: &str, tools: &[ToolSpec]) -> Option<bool> {
    tools
        .iter()
        .find(|tool| tool.name == tool_name)
        .map(|tool| {
            tool.input_schema
                .get("properties")
                .and_then(serde_json::Value::as_object)
                .and_then(|properties| properties.get(crate::message::TOOL_CALL_INTENT_FIELD))
                == Some(&tool_call_intent_schema())
        })
}

pub fn tool_spec_supports_call_intent(tool_name: &str, tools: &[ToolSpec]) -> bool {
    tool_spec_call_intent_support(tool_name, tools) == Some(true)
}

pub fn tool_spec_blocks_call_intent(tool_name: &str, tools: &[ToolSpec]) -> bool {
    tool_spec_call_intent_support(tool_name, tools) == Some(false)
}

pub fn tool_schema_uses_call_intent_field(schema: &serde_json::Value) -> bool {
    schema
        .get("properties")
        .and_then(serde_json::Value::as_object)
        .is_some_and(|properties| properties.contains_key(crate::message::TOOL_CALL_INTENT_FIELD))
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ToolSpec {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub input_schema: serde_json::Value,
}

#[derive(Default, Clone)]
pub struct ToolRegistry {
    tools: Arc<std::sync::RwLock<Arc<RegisteredTools>>>,
}

#[derive(Clone)]
pub(crate) struct RegisteredTools {
    tools: HashMap<String, Arc<dyn Tool>>,
    revision: uuid::Uuid,
}

impl Default for RegisteredTools {
    fn default() -> Self {
        Self {
            tools: HashMap::new(),
            revision: uuid::Uuid::now_v7(),
        }
    }
}

impl RegisteredTools {
    pub(crate) fn revision(&self) -> uuid::Uuid {
        self.revision
    }

    fn edited(&mut self) -> &mut HashMap<String, Arc<dyn Tool>> {
        self.revision = uuid::Uuid::now_v7();
        &mut self.tools
    }
}

impl std::ops::Deref for RegisteredTools {
    type Target = HashMap<String, Arc<dyn Tool>>;

    fn deref(&self) -> &Self::Target {
        &self.tools
    }
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, tool: std::sync::Arc<dyn Tool>) {
        assert!(
            !crate::eval::is_evaluator_intrinsic(tool.name()),
            "tool name `{}` is reserved for an evaluator intrinsic",
            tool.name()
        );
        Arc::make_mut(&mut self.tools.write().unwrap())
            .edited()
            .insert(tool.name().to_string(), tool);
    }

    /// Register a function-backed tool through the same policy and dispatch path as `Tool`.
    /// An existing tool with the same name is replaced, as with `register`.
    pub fn register_fn<F, Fut>(
        &self,
        definition: ToolDefinition,
        handler: F,
    ) -> Result<(), RegisterError>
    where
        F: Fn(ToolArgs, ToolCtx) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ToolResult> + Send + 'static,
    {
        let name = definition.name.clone();
        if name.trim().is_empty() {
            return Err(RegisterError::EmptyName);
        }
        if crate::eval::is_evaluator_intrinsic(&name) {
            return Err(RegisterError::ReservedName(name));
        }
        let mut tools = self.tools.write().unwrap();
        let _ = Arc::make_mut(&mut tools).edited().insert(
            name,
            std::sync::Arc::new(FunctionTool {
                definition,
                handler,
                future: std::marker::PhantomData,
            }),
        );
        Ok(())
    }

    pub fn get(&self, name: &str) -> Option<std::sync::Arc<dyn Tool>> {
        self.tools.read().unwrap().get(name).cloned()
    }

    pub fn has(&self, name: &str) -> bool {
        self.tools.read().unwrap().contains_key(name)
    }

    pub fn names(&self) -> Vec<String> {
        self.tools.read().unwrap().keys().cloned().collect()
    }

    pub fn iter(&self) -> Vec<(String, std::sync::Arc<dyn Tool>)> {
        self.tools
            .read()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    /// Capture one registry edition for a complete request, including wildcard expansion.
    pub(crate) fn snapshot(&self) -> Arc<RegisteredTools> {
        Arc::clone(&self.tools.read().unwrap())
    }

    /// Replace one qualified tool namespace while holding a single write lock.
    pub fn replace_namespace(&self, prefix: &str, tools: Vec<std::sync::Arc<dyn Tool>>) {
        assert!(!prefix.is_empty(), "tool namespace prefix cannot be empty");
        assert!(
            tools.iter().all(|tool| tool.name().starts_with(prefix)),
            "replacement tools must belong to namespace `{prefix}`"
        );
        let mut tools_guard = self.tools.write().unwrap();
        let registry = Arc::make_mut(&mut tools_guard).edited();
        registry.retain(|name, _| !name.starts_with(prefix));
        for tool in tools {
            registry.insert(tool.name().to_string(), tool);
        }
    }

    /// Remove namespaced tools that are no longer backed by an enabled source.
    pub fn retain_namespaces(&self, root_prefix: &str, retained_prefixes: &[String]) {
        assert!(
            retained_prefixes
                .iter()
                .all(|prefix| prefix.starts_with(root_prefix)),
            "retained namespaces must belong to root `{root_prefix}`"
        );
        let retained = |name: &str| {
            !name.starts_with(root_prefix)
                || retained_prefixes
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
        };
        let mut edition = self.tools.write().unwrap();
        if edition.keys().any(|name| !retained(name)) {
            Arc::make_mut(&mut edition)
                .edited()
                .retain(|name, _| retained(name));
        }
    }

    /// Remove all tools whose name starts with `prefix` (e.g. `"mcp."`).
    pub fn unregister_prefix(&self, prefix: &str) {
        let mut edition = self.tools.write().unwrap();
        if edition.keys().any(|name| name.starts_with(prefix)) {
            Arc::make_mut(&mut edition)
                .edited()
                .retain(|name, _| !name.starts_with(prefix));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NamedTool(&'static str);

    impl Tool for NamedTool {
        fn name(&self) -> &str {
            self.0
        }

        fn tier(&self) -> Tier {
            Tier::Zero
        }

        fn call<'a>(&'a self, _args: ToolArgs, _ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
            Box::pin(async { Ok(crate::value::Value::Unit) })
        }
    }

    #[test]
    fn namespace_replacement_removes_stale_tools_without_touching_peers() {
        let registry = ToolRegistry::new();
        registry.register(std::sync::Arc::new(NamedTool("mcp.alpha.old")));
        registry.register(std::sync::Arc::new(NamedTool("mcp.beta.keep")));
        let in_flight = registry.snapshot();

        registry.replace_namespace(
            "mcp.alpha.",
            vec![std::sync::Arc::new(NamedTool("mcp.alpha.new"))],
        );

        assert!(!registry.has("mcp.alpha.old"));
        assert!(registry.has("mcp.alpha.new"));
        assert!(registry.has("mcp.beta.keep"));
        assert!(in_flight.contains_key("mcp.alpha.old"));
        assert!(!in_flight.contains_key("mcp.alpha.new"));
    }

    #[test]
    fn namespace_retention_only_removes_disabled_sources() {
        let registry = ToolRegistry::new();
        registry.register(std::sync::Arc::new(NamedTool("mcp.alpha.keep")));
        registry.register(std::sync::Arc::new(NamedTool("mcp.beta.remove")));
        registry.register(std::sync::Arc::new(NamedTool("fs.read")));

        registry.retain_namespaces("mcp.", &["mcp.alpha.".to_string()]);

        assert!(registry.has("mcp.alpha.keep"));
        assert!(!registry.has("mcp.beta.remove"));
        assert!(registry.has("fs.read"));
    }

    #[test]
    fn function_tool_preserves_metadata_and_uses_the_registry_dispatch_path() {
        let registry = ToolRegistry::new();
        registry
            .register_fn(
                ToolDefinition::new("probe.double", Tier::Two)
                    .description("Double an integer.")
                    .input_schema(serde_json::json!({
                        "type": "object",
                        "properties": {"value": {"type": "integer"}},
                        "required": ["value"]
                    }))
                    .cancel_behavior(CancelBehavior::Atomic)
                    .requires_call_intent(false),
                |args, ctx| async move {
                    assert_eq!(ctx.tool_use_id.as_deref(), Some("call-1"));
                    let Value::Int(value) = args.named("value").unwrap() else {
                        panic!("expected integer value");
                    };
                    Ok(Value::Int(*value * 2))
                },
            )
            .unwrap();

        let tool = registry.get("probe.double").unwrap();
        assert_eq!(tool.tier(), Tier::Two);
        assert_eq!(tool.call_mode(), atman_rt::ToolCallMode::Immediate);
        assert_eq!(tool.cancel_behavior(), CancelBehavior::Atomic);
        assert_eq!(
            tool.approval_level(&ToolArgs::default(), &ToolCtx::default()),
            ApprovalLevel::Approve
        );
        let spec = tool_spec(tool.as_ref());
        assert_eq!(spec.description.as_deref(), Some("Double an integer."));
        assert_eq!(spec.input_schema["required"], serde_json::json!(["value"]));
        assert!(!tool_spec_supports_call_intent("probe.double", &[spec]));

        let result = futures::executor::block_on(tool.call(
            ToolArgs {
                named: vec![("value".into(), Value::Int(21))],
                ..ToolArgs::default()
            },
            &ToolCtx::new().with_tool_use_id("call-1"),
        ))
        .unwrap();
        assert!(matches!(result, Value::Int(42)));
    }

    #[test]
    fn function_registration_rejects_invalid_names_and_replaces_existing_tools() {
        let registry = ToolRegistry::new();
        let handler = |_args, _ctx| async { Ok(Value::Unit) };
        assert_eq!(
            registry.register_fn(ToolDefinition::new(" ", Tier::Zero), handler),
            Err(RegisterError::EmptyName)
        );
        assert_eq!(
            registry.register_fn(ToolDefinition::new("env", Tier::Zero), handler),
            Err(RegisterError::ReservedName("env".into()))
        );
        registry.register(std::sync::Arc::new(NamedTool("existing")));
        registry
            .register_fn(ToolDefinition::new("existing", Tier::One), handler)
            .unwrap();
        assert_eq!(registry.get("existing").unwrap().tier(), Tier::One);
        registry
            .register_fn(ToolDefinition::new("new", Tier::Zero), handler)
            .unwrap();
        registry
            .register_fn(ToolDefinition::new("new", Tier::Four), handler)
            .unwrap();
        let tool = registry.get("new").unwrap();
        assert_eq!(tool.tier(), Tier::Four);
        assert!(tool_spec_supports_call_intent(
            "new",
            &[tool_spec(tool.as_ref())]
        ));
    }

    #[test]
    fn model_tool_exposure_is_scoped_exact_and_single_use() {
        let exposures = ToolExposureRegistry::default();
        let run = crate::event::FlowRunId::now();
        let other_run = crate::event::FlowRunId::now();
        let response = crate::message::Message {
            role: crate::message::MessageRole::Assistant,
            parts: vec![crate::message::MessagePart::ToolUse {
                id: "call-1".into(),
                name: "allowed.probe".into(),
                input: serde_json::json!({}),
                intent: None,
            }],
            turn_id: crate::event::TurnId::now(),
            origin: crate::message::MessageOrigin::User,
        };
        exposures.register_response(Some(&run), &response, ["allowed.probe"]);

        assert!(!exposures.claim(Some(&other_run), "call-1", "allowed.probe"));
        assert!(!exposures.claim(Some(&run), "call-1", "changed.probe"));
        assert!(exposures.claim(Some(&run), "call-1", "allowed.probe"));
        assert!(!exposures.claim(Some(&run), "call-1", "allowed.probe"));
    }

    #[test]
    fn model_tool_exposure_rejects_unexposed_and_duplicate_response_ids() {
        let exposures = ToolExposureRegistry::default();
        let run = crate::event::FlowRunId::now();
        let response = crate::message::Message {
            role: crate::message::MessageRole::Assistant,
            parts: vec![
                crate::message::MessagePart::ToolUse {
                    id: "duplicate".into(),
                    name: "allowed.probe".into(),
                    input: serde_json::json!({}),
                    intent: None,
                },
                crate::message::MessagePart::ToolUse {
                    id: "duplicate".into(),
                    name: "allowed.probe".into(),
                    input: serde_json::json!({}),
                    intent: None,
                },
                crate::message::MessagePart::ToolUse {
                    id: "hidden".into(),
                    name: "hidden.probe".into(),
                    input: serde_json::json!({}),
                    intent: None,
                },
            ],
            turn_id: crate::event::TurnId::now(),
            origin: crate::message::MessageOrigin::User,
        };
        exposures.register_response(Some(&run), &response, ["allowed.probe"]);

        for _ in 0..2 {
            assert_eq!(
                exposures.claim_with_mcp_scope(Some(&run), "duplicate", "allowed.probe"),
                Err(ToolExposureError::AmbiguousCallId)
            );
        }
        assert!(matches!(
            exposures.claim_with_mcp_scope(Some(&run), "hidden", "hidden.probe"),
            Err(ToolExposureError::NotExposed { exposed_names, .. })
                if exposed_names.contains("allowed.probe") && !exposed_names.contains("hidden.probe")
        ));
        assert_eq!(
            exposures.claim_with_mcp_scope(Some(&run), "hidden", "hidden.probe"),
            Err(ToolExposureError::MissingReceipt)
        );
    }

    #[test]
    fn model_tool_exposure_preserves_each_requests_mcp_scope() {
        let exposures = ToolExposureRegistry::default();
        let run = crate::event::FlowRunId::now();
        let mut response = crate::message::Message {
            role: crate::message::MessageRole::Assistant,
            parts: vec![crate::message::MessagePart::ToolUse {
                id: "restricted".into(),
                name: "mcp.call".into(),
                input: serde_json::json!({}),
                intent: None,
            }],
            turn_id: crate::event::TurnId::now(),
            origin: crate::message::MessageOrigin::User,
        };
        exposures.register_response_with_mcp_scope(
            Some(&run),
            &response,
            ["mcp.call"],
            McpToolScope::Selectors(["mcp.docs.*".into(), "mcp.tasks.read".into()].into()),
        );
        let crate::message::MessagePart::ToolUse { id, .. } = &mut response.parts[0] else {
            unreachable!()
        };
        *id = "unrestricted".into();
        exposures.register_response_with_mcp_scope(
            Some(&run),
            &response,
            ["mcp.call"],
            McpToolScope::All,
        );
        let scope = exposures
            .claim_with_mcp_scope(Some(&run), "restricted", "mcp.call")
            .unwrap();
        assert!(scope.permits("mcp.docs.read"));
        assert!(scope.permits("mcp.tasks.read"));
        assert!(!scope.permits("mcp.tasks.delete"));
        assert!(!scope.permits("mcp.docs_other.read"));
        assert!(!scope.permits("mcp.call"));
        assert!(
            exposures
                .claim_with_mcp_scope(Some(&run), "restricted", "mcp.call")
                .is_err()
        );
        let all = exposures
            .claim_with_mcp_scope(Some(&run), "unrestricted", "mcp.call")
            .unwrap();
        assert!(all.permits("mcp.tasks.delete"));
        assert!(!all.permits("fs.read"));
        assert!(!all.permits("mcp.call"));
    }

    struct ReservedEnvTool;

    struct ObjectTool;

    impl Tool for ObjectTool {
        fn name(&self) -> &str {
            "probe"
        }

        fn tier(&self) -> Tier {
            Tier::Zero
        }

        fn input_schema(&self) -> serde_json::Value {
            serde_json::json!({
                "type": "object",
                "properties": {"value": {"type": "integer"}},
                "required": ["value"]
            })
        }

        fn call<'a>(&'a self, _args: ToolArgs, _ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
            Box::pin(async { Ok(Value::Unit) })
        }
    }

    struct CollidingTool;

    impl Tool for CollidingTool {
        fn name(&self) -> &str {
            "collision"
        }

        fn tier(&self) -> Tier {
            Tier::Zero
        }

        fn input_schema(&self) -> serde_json::Value {
            serde_json::json!({
                "type": "object",
                "properties": {"_atman_intent": {"type": "integer"}}
            })
        }

        fn call<'a>(&'a self, _args: ToolArgs, _ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
            Box::pin(async { Ok(Value::Unit) })
        }
    }

    impl Tool for ReservedEnvTool {
        fn name(&self) -> &str {
            "env"
        }

        fn tier(&self) -> Tier {
            Tier::Zero
        }

        fn call<'a>(&'a self, _args: ToolArgs, _ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
            Box::pin(async { Ok(Value::Unit) })
        }
    }

    #[test]
    #[should_panic(expected = "tool name `env` is reserved for an evaluator intrinsic")]
    fn evaluator_intrinsic_names_cannot_be_registered_as_tools() {
        ToolRegistry::new().register(std::sync::Arc::new(ReservedEnvTool));
    }

    #[test]
    fn tool_spec_requires_call_intent_after_business_fields() {
        let spec = tool_spec(&ObjectTool);
        assert_eq!(
            spec.input_schema["required"],
            serde_json::json!(["value", "_atman_intent"])
        );
        assert_eq!(
            spec.input_schema["properties"][crate::message::TOOL_CALL_INTENT_FIELD],
            tool_call_intent_schema()
        );
        assert!(tool_spec_supports_call_intent("probe", &[spec]));
        assert_eq!(
            serde_json::to_vec(&tool_spec(&ObjectTool)).unwrap(),
            serde_json::to_vec(&tool_spec(&ObjectTool)).unwrap()
        );
    }

    #[test]
    fn tool_spec_preserves_business_field_collision() {
        let spec = tool_spec(&CollidingTool);
        assert_eq!(
            spec.input_schema["properties"][crate::message::TOOL_CALL_INTENT_FIELD],
            serde_json::json!({"type": "integer"})
        );
        assert!(!tool_spec_supports_call_intent("collision", &[spec]));
    }

    #[test]
    fn canonical_json_orders_nested_object_keys() {
        let mut left: serde_json::Value =
            serde_json::from_str(r#"{"zeta":{"y":1,"x":2},"alpha":0}"#).unwrap();
        let mut right: serde_json::Value =
            serde_json::from_str(r#"{"alpha":0,"zeta":{"x":2,"y":1}}"#).unwrap();
        canonicalize_json_object_keys(&mut left);
        canonicalize_json_object_keys(&mut right);
        assert_eq!(
            serde_json::to_vec(&left).unwrap(),
            serde_json::to_vec(&right).unwrap()
        );
    }

    #[test]
    fn tool_call_input_codec_round_trips_metadata_and_preserves_collisions() {
        let spec = tool_spec(&ObjectTool);
        let wire = serde_json::json!({
            "value": 7,
            "_atman_intent": "  inspect\nstate  "
        });
        let (clean, intent) =
            crate::message::decode_tool_call_input(wire, "probe", std::slice::from_ref(&spec));
        assert_eq!(clean, serde_json::json!({"value": 7}));
        assert_eq!(
            intent.as_ref().map(|value| value.as_str()),
            Some("inspect state")
        );
        assert_eq!(
            crate::message::encode_tool_call_input(&clean, intent.as_ref(), "probe", &[spec]),
            serde_json::json!({"value": 7, "_atman_intent": "inspect state"})
        );
        assert_eq!(
            crate::message::encode_tool_call_input(&clean, intent.as_ref(), "probe", &[]),
            serde_json::json!({"value": 7, "_atman_intent": "inspect state"})
        );

        let spec = tool_spec(&ObjectTool);
        let (clean, intent) = crate::message::decode_tool_call_input(
            serde_json::json!({"value": 7, "_atman_intent": 42}),
            "probe",
            &[spec],
        );
        assert_eq!(clean, serde_json::json!({"value": 7}));
        assert!(intent.is_none());

        let collision = tool_spec(&CollidingTool);
        let business_input = serde_json::json!({"_atman_intent": 42});
        let (clean, intent) = crate::message::decode_tool_call_input(
            business_input.clone(),
            "collision",
            &[collision],
        );
        assert_eq!(clean, business_input);
        assert!(intent.is_none());
    }

    #[test]
    fn approval_level_default_maps_from_tier() {
        assert_eq!(ApprovalLevel::from_tier(Tier::Zero), ApprovalLevel::Auto);
        assert_eq!(ApprovalLevel::from_tier(Tier::One), ApprovalLevel::Approve);
        assert_eq!(ApprovalLevel::from_tier(Tier::Two), ApprovalLevel::Approve);
        assert_eq!(
            ApprovalLevel::from_tier(Tier::Three),
            ApprovalLevel::Dangerous
        );
        assert_eq!(
            ApprovalLevel::from_tier(Tier::Four),
            ApprovalLevel::Dangerous
        );
    }

    #[test]
    fn approval_level_ordered_auto_lt_approve_lt_dangerous() {
        assert!(ApprovalLevel::Auto < ApprovalLevel::Approve);
        assert!(ApprovalLevel::Approve < ApprovalLevel::Dangerous);
    }

    #[test]
    fn invocation_snapshot_tracks_session_trust() {
        let dir = tempfile::tempdir().unwrap();
        let initial = crate::trust::TrustConfig::default();
        let session = std::sync::Arc::new(
            crate::session::Session::open_with_trust(dir.path(), initial.clone()).unwrap(),
        );
        let sandbox: std::sync::Arc<dyn crate::sandbox::Sandbox> =
            std::sync::Arc::new(crate::sandbox::SandboxExec::new(dir.path()));
        let flows = std::sync::Arc::new(crate::tools::agent_ctrl::FlowRegistry::new());
        let identity = flows
            .register_root(
                session.id().to_string(),
                crate::event::FlowRunId::now(),
                crate::flow_authority::EffectiveAuthority::root(&initial, true, None),
            )
            .unwrap();
        let mut base = ToolCtx::new()
            .with_trust(crate::trust::TrustConfig {
                mode: crate::trust::TrustMode::Reckless,
                ..crate::trust::TrustConfig::default()
            })
            .with_session_runtime(std::sync::Arc::clone(&session))
            .with_sandbox(sandbox);
        base.flow_identity = Some(identity);

        let controlled = base.clone().for_tool_invocation(Tier::Four);
        assert_eq!(controlled.trust, Some(initial));
        assert!(controlled.sandbox.is_some());

        let reckless = crate::trust::TrustConfig {
            mode: crate::trust::TrustMode::Reckless,
            ..crate::trust::TrustConfig::default()
        };
        session.update_trust(reckless.clone(), |_| Ok(())).unwrap();
        let unrestricted = base.for_tool_invocation(Tier::Four);

        assert_eq!(unrestricted.trust, Some(reckless));
        assert!(unrestricted.sandbox.is_some());
        assert!(controlled.sandbox.is_some());
    }

    #[test]
    fn invocation_context_retains_sandbox_across_control_tools() {
        let dir = tempfile::tempdir().unwrap();
        let sandbox: std::sync::Arc<dyn crate::sandbox::Sandbox> =
            std::sync::Arc::new(crate::sandbox::SandboxExec::new(dir.path()));
        let base = ToolCtx::new().with_sandbox(sandbox);

        let control_ctx = base.for_tool_invocation(Tier::Two);
        assert!(control_ctx.sandbox.is_some());
        assert!(
            control_ctx
                .for_tool_invocation(Tier::Four)
                .sandbox
                .is_some()
        );
    }

    fn binding(path: std::path::PathBuf) -> crate::git_workspace::WorkspaceBinding {
        crate::git_workspace::WorkspaceBinding {
            workspace_id: "workspace".into(),
            repository_root: path.clone(),
            path,
            branch: None,
        }
    }

    #[test]
    fn workspace_resolver_rebinds_policy_without_changing_process_cwd() {
        let workspace = tempfile::tempdir().unwrap();
        let process_cwd = std::env::current_dir().unwrap();
        let ctx = ToolCtx::new()
            .with_fs_access(crate::fs_access::FsAccessPolicy {
                mode: crate::fs_access::FsAccessMode::ReadOnly,
                workspace: Some(process_cwd.clone()),
            })
            .with_workspace(binding(workspace.path().to_path_buf()));

        let canonical_workspace = crate::fs_access::canonicalize_stable(workspace.path());
        let omitted = ctx.resolve_cwd_with_origin(None).unwrap();
        assert_eq!(omitted.path, canonical_workspace);
        assert_eq!(omitted.origin, PathOrigin::Omitted);

        let relative = ctx
            .resolve_path_with_origin(std::path::Path::new("nested/file"))
            .unwrap();
        assert_eq!(relative.path, canonical_workspace.join("nested/file"));
        assert_eq!(relative.origin, PathOrigin::Relative);

        let inside = ctx
            .resolve_path_with_origin(&workspace.path().join("inside"))
            .unwrap();
        assert_eq!(inside.origin, PathOrigin::ExplicitInside);

        let external = ctx.resolve_path_with_origin(&process_cwd).unwrap();
        assert_eq!(external.origin, PathOrigin::ExplicitExternal);
        assert_eq!(ctx.fs_access.mode, crate::fs_access::FsAccessMode::ReadOnly);
        assert_eq!(ctx.fs_access.workspace.as_deref(), Some(workspace.path()));
        assert_eq!(std::env::current_dir().unwrap(), process_cwd);
    }

    #[test]
    fn workspace_resolver_rejects_parent_escape() {
        let workspace = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_workspace(binding(workspace.path().to_path_buf()));
        let error = ctx
            .resolve_path(std::path::Path::new("../outside"))
            .unwrap_err();
        assert!(error.to_string().contains("escapes workspace root"));
    }

    #[cfg(unix)]
    #[test]
    fn workspace_resolver_rejects_symlink_escape() {
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), workspace.path().join("link")).unwrap();
        let ctx = ToolCtx::new().with_workspace(binding(workspace.path().to_path_buf()));

        let error = ctx
            .resolve_path(std::path::Path::new("link/file"))
            .unwrap_err();
        assert!(error.to_string().contains("escapes workspace root"));
    }

    #[test]
    fn instance_resolver_uses_its_bound_project_and_never_another_hosts_directory() {
        use crate::{
            event::FlowRunId,
            flow_authority::EffectiveAuthority,
            flow_store::{FlowInstanceId, FlowRef},
            tools::agent_ctrl::FlowRegistry,
        };
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let process_cwd = std::env::current_dir().unwrap();
        let registry = FlowRegistry::default();
        for project in [Some(a.path()), Some(b.path()), None] {
            let address = FlowRef {
                session_id: uuid::Uuid::new_v4().into(),
                instance_id: FlowInstanceId::now(),
            };
            let mut ctx = ToolCtx::new().with_workspace(binding(process_cwd.clone()));
            ctx.flow_identity = Some(
                registry
                    .register_instance(
                        address,
                        FlowRunId::now(),
                        EffectiveAuthority::root(
                            &Default::default(),
                            false,
                            project.map(std::path::Path::to_path_buf),
                        ),
                    )
                    .unwrap(),
            );
            if let Some(project) = project {
                let project = crate::fs_access::canonicalize_stable(project);
                assert_eq!(
                    crate::tools::flow_source::project_root_for_ctx(&ctx)
                        .map(|root| crate::fs_access::canonicalize_stable(&root)),
                    Some(project.clone())
                );
                assert_eq!(
                    crate::tools::flow_source::candidates("./worker.at", &ctx),
                    [project.join("./worker.at")]
                );
                assert_eq!(
                    crate::tools::fs::FsWrite.approval_level(
                        &ToolArgs {
                            positional: vec![Value::Str("inside.txt".into())],
                            ..Default::default()
                        },
                        &ctx
                    ),
                    ApprovalLevel::Auto
                );
                assert_eq!(ctx.resolve_cwd(None).unwrap(), project);
                assert_eq!(
                    ctx.resolve_path(std::path::Path::new("nested/file"))
                        .unwrap(),
                    project.join("nested/file")
                );
                assert_eq!(
                    ctx.resolve_cwd_with_origin(None).unwrap().origin,
                    PathOrigin::Omitted
                );
                assert!(
                    ctx.resolve_path(std::path::Path::new("../outside"))
                        .is_err()
                );
                assert_eq!(
                    ctx.resolve_path_with_origin(&project.join("missing"))
                        .unwrap()
                        .origin,
                    PathOrigin::ExplicitInside
                );
            } else {
                assert!(crate::tools::flow_source::project_root_for_ctx(&ctx).is_none());
                assert!(crate::tools::flow_source::candidates("./worker.at", &ctx).is_empty());
                assert_eq!(
                    crate::tools::fs::FsWrite.approval_level(
                        &ToolArgs {
                            positional: vec![Value::Str("inside.txt".into())],
                            ..Default::default()
                        },
                        &ctx
                    ),
                    ApprovalLevel::Approve
                );
                assert!(
                    ctx.resolve_cwd(None)
                        .unwrap_err()
                        .to_string()
                        .contains("no working directory")
                );
                assert!(ctx.resolve_path(std::path::Path::new("relative")).is_err());
            }
            assert_eq!(
                ctx.resolve_path_with_origin(&process_cwd).unwrap().origin,
                PathOrigin::ExplicitExternal
            );
        }
        assert_eq!(std::env::current_dir().unwrap(), process_cwd);
    }

    #[test]
    fn ordinary_context_keeps_process_cwd_semantics() {
        let process_cwd = std::env::current_dir().unwrap();
        let ctx = ToolCtx::new();
        assert_eq!(ctx.resolve_cwd(None).unwrap(), process_cwd);
        assert_eq!(
            ctx.resolve_path(std::path::Path::new("child")).unwrap(),
            process_cwd.join("child")
        );
    }
}
