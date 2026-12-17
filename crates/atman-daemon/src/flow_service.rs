//! Daemon-owned persistent session catalogs. Reading or selecting a flow never installs a scheduler.

use std::{
    collections::HashMap,
    path::Path,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result};
use atman_proto::{
    JsonRpcError,
    composer::{
        ComposerPreferenceStatusRequest, FlowComposerRequest, SetComposerPreferenceRequest,
    },
    flows::*,
    methods::Method,
};
use atman_rt::FlowInstanceId;
use atman_runtime::flow_runtime::{
    FlowWorker,
    host::{HostServices, RuntimeHost, SessionHandle},
};
use atman_runtime::flow_store::{FlowRef, SessionDescriptor, inbox::DeliveryMode};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::OnceCell;
use uuid::Uuid;

use crate::DaemonState;

pub(crate) mod access;
pub(crate) mod approvals;
pub(crate) mod catalog;
pub(crate) mod events;
mod execution;
pub(crate) use execution::launch_run;
pub(crate) mod activity;
pub(crate) mod composer;
pub(crate) mod controls;
mod conversation;
pub(crate) mod directories;
pub(crate) mod fork;
pub(crate) mod goal;
pub(crate) mod historical;
pub(crate) mod history;
pub(crate) mod history_search;
mod history_wire;
mod human;
pub(crate) mod inbox;
pub(crate) mod interactions;
mod knowledge;
mod live;
mod management;
mod mcp_browser;
mod mcp_config;
mod media;
mod media_settings;
mod model_definitions;
pub(crate) mod operator_session;
pub(crate) mod overview;
mod preview;
pub(crate) mod preview_artifact;
pub(crate) mod project_storage;
pub(crate) mod prompt_suggestion;
pub(crate) mod provider_login;
mod providers;
pub(crate) mod questions;
mod suggestions;
mod terminals;
mod timers;
mod wire;
pub(crate) mod worktrees;

pub(crate) use human::submit_device_input;

fn floor_char_boundary(text: &str, limit: usize) -> usize {
    let mut end = text.len().min(limit);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    end
}

// Transport authentication identifies this operator; callers cannot supply sender provenance.
pub(crate) const OPERATOR: Uuid = Uuid::from_bytes(*b"atman-operator!!");
const CONTROL_OPERATOR: Uuid = Uuid::from_bytes(*b"atman-local-user");

pub(crate) struct SessionService {
    data_dir: PathBuf,
    host: RuntimeHost,
    _permission_clients: Arc<atman_runtime::permission::PermissionClients>,
    executors: Mutex<HashMap<execution::ExecutorScope, Arc<OnceCell<atman_runtime::Executor>>>>,
    operator: Uuid,
    control_operator: Uuid,
    prompts: Option<crate::SharedPrompts>,
    interaction_replies: interactions::ReplyReceipts,
    provider_logins: Arc<Mutex<provider_login::Logins>>,
    naming_sessions: Mutex<std::collections::HashSet<Uuid>>,
}

impl SessionService {
    fn new(data_dir: PathBuf, redactor: Option<Arc<atman_runtime::redact::Redactor>>) -> Self {
        let permission_clients = Arc::new(atman_runtime::permission::PermissionClients::default());
        Self {
            data_dir,
            host: RuntimeHost::with_services(HostServices {
                redactor,
                session_redactor: None,
                permission_clients: Arc::downgrade(&permission_clients),
                retain_compact_reviews: true,
            }),
            _permission_clients: permission_clients,
            executors: Default::default(),
            operator: OPERATOR,
            control_operator: CONTROL_OPERATOR,
            prompts: None,
            interaction_replies: Default::default(),
            provider_logins: Default::default(),
            naming_sessions: Default::default(),
        }
    }

    pub(crate) fn shared(data_dir: PathBuf, services: crate::SharedHostServices) -> Self {
        Self {
            data_dir,
            host: services.host,
            _permission_clients: services.permissions,
            executors: Default::default(),
            operator: services.operator,
            control_operator: services.operator,
            prompts: services.prompts,
            interaction_replies: Default::default(),
            provider_logins: Default::default(),
            naming_sessions: Default::default(),
        }
    }

    async fn attach(&self, id: Uuid, create: Option<SessionDescriptor>) -> Result<SessionHandle> {
        anyhow::ensure!(!id.is_nil(), "session identity must not be nil");
        // Unavailable management authority must not prevent unrelated work. Initialization reports its diagnostic once and management endpoints return the error.
        let _ = self.profile().await;
        let session = match create {
            Some(descriptor) => self.host.create_session(&self.data_dir, descriptor).await?,
            None => self.host.open_session(&self.data_dir, id).await?,
        };
        // Opening history and recovering an accepted request remain possible with invalid settings.
        let _ = session.refresh_input_preferences().await;
        Ok(session)
    }

    fn session(&self, id: Uuid) -> Result<SessionHandle> {
        self.host
            .session(id)
            .context("open the persistent session before accessing its flows")
    }
}

async fn config_target(
    service: &SessionService,
    flow: &FlowAddress,
) -> Result<(SessionDescriptor, FlowWorker)> {
    let worker = service.host.flow(&core_address(flow.clone())).await?;
    anyhow::ensure!(
        !worker.is_stopped() && !worker.is_transient(),
        "Configuration is unavailable for this Flow"
    );
    let session = service.session(flow.session_id.0)?.snapshot().await?;
    Ok((session.catalog.descriptor, worker))
}

async fn config_scope(
    service: &SessionService,
    flow: &FlowAddress,
) -> Result<(atman_runtime::config_hub::ConfigHub, String, FlowWorker)> {
    let (descriptor, worker) = config_target(service, flow).await?;
    let hub = execution::config(&descriptor)?;
    let scope = config_binding(&hub)?;
    Ok((hub, scope, worker))
}

fn config_binding(hub: &atman_runtime::config_hub::ConfigHub) -> Result<String> {
    Ok(blake3::hash(&serde_json::to_vec(&hub.source())?)
        .to_hex()
        .to_string())
}

pub async fn read_host_settings(
    hub: atman_runtime::config_hub::ConfigHub,
    request: atman_proto::hosts::ReadHostSettingsRequest,
) -> Result<atman_proto::hosts::HostSettingsPage> {
    use atman_proto::{
        hosts::{HostSettingsPage as Page, HostSettingsSection as Section},
        model_definitions::DefinitionSection,
    };
    anyhow::ensure!(request.query.len() <= 256, "Settings search is too long");
    let scope = config_binding(&hub)?;
    let offset = request.offset;
    let query = request.query;
    Ok(match request.section {
        Section::Providers => Page::Providers {
            catalog: providers::read_catalog(hub, scope, query, offset).await?,
        },
        Section::Models => Page::Models {
            catalog: model_definitions::read_catalog(
                hub,
                scope,
                DefinitionSection::Models,
                query,
                offset,
            )
            .await?,
        },
        Section::Aliases => Page::Aliases {
            catalog: model_definitions::read_catalog(
                hub,
                scope,
                DefinitionSection::Aliases,
                query,
                offset,
            )
            .await?,
        },
        Section::Mcp => Page::Mcp {
            catalog: mcp_config::read_catalog(hub, scope, query, offset).await?,
        },
        Section::Media => Page::Media {
            catalog: media_settings::read_catalog(hub, scope).await?,
        },
    })
}

pub async fn edit_host_media(
    hub: atman_runtime::config_hub::ConfigHub,
    request: atman_proto::media_settings::EditHostMediaRequest,
) -> Result<atman_proto::media_settings::HostMediaReceipt> {
    anyhow::ensure!(
        request.scope.len() == 64 && request.revision.len() == 64,
        "Invalid media settings revision"
    );
    let scope = config_binding(&hub)?;
    anyhow::ensure!(scope == request.scope, "Configuration source changed");
    let kind = request.change.kind();
    let warnings = media_settings::apply_edit(hub, request.revision, request.change).await?;
    Ok(atman_proto::media_settings::HostMediaReceipt {
        scope,
        kind,
        warnings,
    })
}

pub async fn edit_host_model_definitions(
    hub: atman_runtime::config_hub::ConfigHub,
    request: atman_proto::hosts::EditHostModelDefinitionsRequest,
) -> Result<atman_proto::hosts::HostModelDefinitionReceipt> {
    let scope = config_binding(&hub)?;
    anyhow::ensure!(scope == request.scope, "Configuration source changed");
    let name = model_definitions::apply_edit(hub, request.revision.clone(), request.change).await?;
    Ok(atman_proto::hosts::HostModelDefinitionReceipt {
        scope,
        observed_revision: request.revision,
        name,
    })
}

pub async fn edit_host_mcp(
    hub: atman_runtime::config_hub::ConfigHub,
    request: atman_proto::mcp_browser::EditHostMcpRequest,
) -> Result<atman_proto::mcp_browser::HostMcpReceipt> {
    let scope = config_binding(&hub)?;
    anyhow::ensure!(scope == request.scope, "Configuration source changed");
    let name = mcp_config::apply_edit(
        hub,
        request.original.clone(),
        request.expected_revision,
        request.change,
    )
    .await?;
    Ok(atman_proto::mcp_browser::HostMcpReceipt {
        scope,
        original: request.original,
        name,
    })
}

pub async fn edit_host_provider(
    hub: atman_runtime::config_hub::ConfigHub,
    request: atman_proto::providers::EditHostProviderRequest,
) -> Result<atman_proto::providers::HostProviderReceipt> {
    providers::validate_identity(&request.scope, &request.revision, &request.name)
        .map_err(|error| anyhow::anyhow!(error.message))?;
    let scope = config_binding(&hub)?;
    anyhow::ensure!(scope == request.scope, "Configuration source changed");
    providers::apply_edit(
        hub,
        request.revision.clone(),
        request.name.clone(),
        request.change,
        request.prompt_cache_key,
    )
    .await?;
    Ok(atman_proto::providers::HostProviderReceipt {
        scope,
        observed_revision: request.revision,
        name: request.name,
    })
}

pub async fn edit_host_provider_account(
    lifecycle: atman_runtime::ProviderLifecycle,
    request: atman_proto::providers::HostProviderAccountRequest,
) -> Result<atman_proto::providers::HostProviderAccountReceipt> {
    providers::validate_identity(&request.scope, &request.revision, &request.id)
        .map_err(|error| anyhow::anyhow!(error.message))?;
    let scope = config_binding(lifecycle.config_hub())?;
    anyhow::ensure!(scope == request.scope, "Configuration source changed");
    let refreshed_models =
        providers::apply_account(&lifecycle, &request.id, &request.revision, request.action)
            .await?;
    Ok(atman_proto::providers::HostProviderAccountReceipt {
        request,
        refreshed_models,
    })
}

pub(crate) async fn dispatch(
    state: Arc<DaemonState>,
    method: Method,
    params: Value,
    principal: &str,
) -> Result<Value, JsonRpcError> {
    authorize_operator(principal)?;
    let request = Request::parse(method, params)?;
    if let Request::ExecutionControl(request) = request {
        return catalog::execution_control(&state, request)
            .await
            .map_err(wire::application_error);
    }
    if let Request::GoalPanel(request) = request {
        return goal::panel(&state, request.flow, None, request.request_id)
            .await
            .map_err(wire::application_error);
    }
    if let Request::GoalEdit(request) = request {
        return tokio::spawn(async move {
            goal::panel(&state, request.flow.clone(), Some(request), None).await
        })
        .await
        .map_err(|e| JsonRpcError::internal(e.to_string()))?
        .map_err(wire::application_error);
    }
    if let Request::Knowledge(request) = request {
        return knowledge::read(&state, request)
            .await
            .map_err(wire::application_error);
    }
    if let Request::HistorySearch(request) = request {
        return history_search::read(&state, request)
            .await
            .map_err(wire::application_error);
    }
    if let Request::Overview(request) = request {
        return overview::snapshot(&state, request)
            .await
            .map_err(wire::application_error);
    }
    if let Request::OverviewResources(request) = request {
        return overview::resources(&state, request).map_err(wire::application_error);
    }
    if let Request::Workspace(request) = request {
        return overview::workspace(&state, request)
            .await
            .map_err(wire::application_error);
    }
    if let Request::Composer(request) = request {
        return composer::snapshot(&state, request)
            .await
            .map_err(wire::application_error);
    }
    if let Request::PromptSuggestion(request) = request {
        return prompt_suggestion::flow(&state, request)
            .await
            .map_err(wire::application_error);
    }
    if let Request::CommandCompletions(request) = request {
        return composer::command_completions(&state, request)
            .await
            .map_err(wire::application_error);
    }
    if let Request::PathCompletions(request, include_files) = request {
        return composer::path_completions(&state, request, include_files)
            .await
            .map_err(wire::application_error);
    }
    if let Request::ComposerPreferenceStatus(request) = request {
        return composer::status(&state, request, None)
            .await
            .map_err(wire::application_error);
    }
    if let Request::Inbox(request) = request {
        return inbox::snapshot(&state, request)
            .await
            .map_err(wire::application_error);
    }
    if let Request::WorktreeDirectory(request) = request {
        return worktrees::directory(&state, request)
            .await
            .map_err(wire::application_error);
    }
    if let Request::WorktreeRegistry(request) = request {
        return worktrees::registry(&state, request)
            .await
            .map_err(wire::application_error);
    }
    if let Request::Links(request) = request {
        return directories::links(&state, request)
            .await
            .map_err(wire::application_error);
    }
    if let Request::WatchDirectory(request) = request {
        return directories::watch_directory(&state, request)
            .await
            .map_err(wire::application_error);
    }
    if let Request::Watchers(request) = request {
        return directories::watchers(&state, request)
            .await
            .map_err(wire::application_error);
    }
    if let Request::InboxHistory(request) = request {
        return inbox::history(&state, request)
            .await
            .map_err(wire::application_error);
    }
    if let Request::InputStatus(request) = request {
        return catalog::input_status(&state, request)
            .await
            .map_err(|error| JsonRpcError::application(error.to_string()));
    }
    if let Request::HistoryRecoverInput(request) = request {
        return history::recover_input(
            &state,
            request,
            history::HistoryActor::local(state.operator_id()),
        )
        .await
        .map_err(wire::application_error);
    }
    if let Request::HistoryStatus(request) = request {
        return history::status(
            &state,
            request,
            history::HistoryActor::local(state.operator_id()),
        )
        .await
        .map_err(wire::application_error);
    }
    if let Request::ForkSourceReview(request) = request {
        return fork::review(&state, request)
            .await
            .map_err(wire::application_error);
    }
    if let Request::ForkStatus(request) = request {
        return fork::status(&state, request)
            .await
            .map_err(wire::application_error);
    }
    if request.question_source().is_some() {
        let actor = questions::Actor::local(state.operator_id());
        if request.question_writes() {
            return tokio::spawn(async move {
                anyhow::ensure!(!state.is_stopping(), "daemon is stopping");
                questions::dispatch(&state, request, actor).await
            })
            .await
            .map_err(|error| JsonRpcError::internal(error.to_string()))?
            .map_err(wire::application_error);
        }
        return questions::dispatch(&state, request, actor)
            .await
            .map_err(wire::application_error);
    }
    if let Request::Conversation(request) = request {
        // Store the read state only for conversation requests.
        return Box::pin(conversation::read(&state, request)).await;
    }
    if let Request::ConversationArtifact(request) = request {
        return Box::pin(conversation::artifact(&state, request)).await;
    }
    if let Request::ConversationMessage(request, mode, seek) = request {
        return Box::pin(conversation::message(&state, request, mode, seek)).await;
    }
    if let Request::ConversationImage(request) = request {
        return Box::pin(conversation::image(&state, request)).await;
    }
    if let Request::ConversationDiff(request) = request {
        return Box::pin(conversation::diff(&state, request)).await;
    }
    if let Request::ConversationLog(request) = request {
        return Box::pin(conversation::log(&state, request)).await;
    }
    if let Request::ConversationUsage(request) = request {
        return Box::pin(conversation::usage(&state, request)).await;
    }
    if let Request::ConversationWorkflow(request) = request {
        return Box::pin(conversation::workflow(&state, request)).await;
    }
    if let Request::ConversationWorkflowGraph(request) = request {
        return Box::pin(conversation::workflow_graph(&state, request)).await;
    }
    if let Request::PreviewBlock(request) = request {
        return preview_artifact::read_block(&state, request).await;
    }
    if let Request::ApprovalQueue(request) = request {
        return approvals::snapshot(&state, request);
    }
    if let Request::ApprovalApply(request) = request {
        let principal = state.operator_id();
        return approvals::apply(state, request, principal, || Ok(())).await;
    }
    if let Request::ApprovalStatus(request) = request {
        return approvals::status(&state, request, state.operator_id()).await;
    }
    if let Request::Interactions(request) = request {
        return interactions::snapshot(&state, request, true);
    }
    if let Request::InteractionStatus(operation) = request {
        return interactions::status(&state, operation, None).await;
    }
    if let Request::CompactResult(operation) = request {
        return interactions::compact_result(&state, operation, None);
    }
    if let Request::InteractionReply(request) = request {
        return tokio::spawn(async move {
            interactions::submit(&state, request, None, |_| Ok(())).await
        })
        .await
        .map_err(|_| JsonRpcError::application("Interaction outcome is unknown"))?;
    }
    if let Request::Preview(request) = request {
        return preview::read(&state, request).await;
    }
    if let Request::Drafts(request) = request {
        return live::read(&state, request).await;
    }
    if let Request::ControlHistory(request) = request {
        return Box::pin(service(&state).control_history(request))
            .await
            .map_err(wire::application_error);
    }
    // An unsaved probe follows its RPC waiter. Dropping the stream cancels the provider call.
    if matches!(request, Request::ModelTest(_)) {
        return dispatch_owned(&state, request)
            .await
            .map_err(wire::application_error);
    }
    // Accepted management work survives a disconnected RPC waiter.
    tokio::spawn(async move { dispatch_owned(&state, request).await })
        .await
        .map_err(|error| JsonRpcError::internal(error.to_string()))?
        .map_err(wire::application_error)
}

pub(crate) fn authorize_operator(principal: &str) -> Result<(), JsonRpcError> {
    // Both authenticated transports represent this one local operator. Unknown principals must not acquire storage ownership.
    if principal != crate::state::LOCAL_OPERATOR {
        return Err(JsonRpcError::application(
            "permission denied for persistent session management",
        ));
    }
    Ok(())
}

pub(crate) async fn context(
    state: &DaemonState,
    flow: FlowAddress,
    principal: &str,
) -> Result<Arc<atman_runtime::Session>, JsonRpcError> {
    Ok(worker(state, flow, principal).await?.context())
}

pub(crate) fn uses_persistent(
    state: &DaemonState,
    session: &atman_proto::SessionId,
    instance: Option<Uuid>,
) -> bool {
    instance.is_some()
        || state
            .session_service
            .get()
            .is_some_and(|service| service.host.session(session.0).is_ok())
}

/// Resolve a view once at admission. Subsequent default-view changes do not retarget accepted work.
pub(crate) async fn resolve_target(
    state: &DaemonState,
    session: &atman_proto::SessionId,
    instance: Option<Uuid>,
    principal: &str,
) -> Result<Option<FlowAddress>, JsonRpcError> {
    if !uses_persistent(state, session, instance) {
        return Ok(None);
    }
    authorize_operator(principal)?;
    if session.0.is_nil() || instance.is_some_and(|id| id.is_nil()) {
        return Err(JsonRpcError::invalid_params(
            "session and flow identities must not be nil",
        ));
    }
    let instance_id = match instance {
        Some(id) => id,
        None => {
            let service = state
                .session_service
                .get()
                .expect("attached session has a service");
            let snapshot = service
                .session(session.0)
                .map_err(|error| JsonRpcError::application(error.to_string()))?
                .snapshot()
                .await
                .map_err(|error| JsonRpcError::application(error.to_string()))?;
            snapshot
                .catalog
                .default_flow
                .ok_or_else(|| JsonRpcError::application("session has no default flow"))?
                .0
                .0
        }
    };
    Ok(Some(FlowAddress {
        session_id: session.clone(),
        instance_id,
    }))
}

pub(crate) async fn cancel_run(
    state: &DaemonState,
    run: &atman_proto::FlowRunId,
    principal: &str,
) -> Result<bool> {
    authorize_operator(principal).map_err(|error| anyhow::anyhow!(error.message))?;
    let Some(service) = state.session_service.get() else {
        return Ok(false);
    };
    // Observe only already-owned instances; cancellation must not recover unrelated journals.
    for id in service.host.sessions() {
        for view in service.session(id)?.observe().await?.loaded {
            if !matches!(view.execution.state(), atman_rt::InstanceState::Open(atman_rt::InstanceActivity::Active(active)) if active.lease.run.0.0 == run.0)
            {
                continue;
            }
            let worker = service.host.flow(view.execution.address()).await?;
            if worker
                .cancel_run(run.clone().into_core(), |_| Ok(()))
                .await?
                .is_some()
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub(crate) async fn worker(
    state: &DaemonState,
    flow: FlowAddress,
    principal: &str,
) -> Result<FlowWorker, JsonRpcError> {
    authorize_operator(principal)?;
    if flow.session_id.0.is_nil() || flow.instance_id.is_nil() {
        return Err(JsonRpcError::invalid_params(
            "session and flow identities must not be nil",
        ));
    }
    let service = state.session_service.get().ok_or_else(|| {
        JsonRpcError::application("open the persistent session before accessing its flows")
    })?;
    service
        .host
        .flow(&core_address(flow))
        .await
        .map_err(|error| JsonRpcError::application(error.to_string()))
}

enum Request {
    ManagementGet,
    ManagementOpen,
    ManagementSelect(SelectManagementRequest),
    Create(CreateSessionRequest),
    Open(SessionRequest),
    AutoName(atman_proto::projects::NameSessionRequest),
    Edit(atman_proto::projects::EditSessionRequest),
    Bootstrap(BootstrapSessionRequest),
    NewFlow(NewSessionFlowRequest),
    List(ListFlowsRequest),
    Select(FlowRequest),
    Get(FlowRequest),
    ExecutionControl(atman_proto::execution::FlowExecutionRequest),
    Composer(FlowComposerRequest),
    PromptSuggestion(atman_proto::composer::FlowPromptSuggestionRequest),
    CommandCompletions(atman_proto::composer::CommandCompletionQuery),
    PathCompletions(atman_proto::composer::ImagePathQuery, bool),
    PrepareComposer(FlowRequest),
    SetComposerPreference(SetComposerPreferenceRequest),
    ComposerPreferenceStatus(ComposerPreferenceStatusRequest),
    Overview(FlowRequest),
    OverviewResources(FlowRequest),
    Workspace(FlowRequest),
    GoalPanel(atman_proto::overview::FlowGoalPanelRequest),
    GoalEdit(atman_proto::overview::FlowGoalEdit),
    McpConfig(atman_proto::mcp_browser::McpConfigQuery),
    McpTest(atman_proto::mcp_browser::McpConfigTest),
    ProjectStorage(FlowRequest),
    ProjectStorageSet(atman_proto::settings::SetProjectStorageRequest),
    ModelTest(atman_proto::model_definitions::ModelProbeRequest),
    Providers(atman_proto::providers::ProviderQuery),
    ProviderTest(atman_proto::providers::ProviderProbe),
    Terminals(atman_proto::terminals::TerminalQuery),
    TerminalScreen(atman_proto::terminals::TerminalScreenQuery),
    TerminalResize(atman_proto::terminals::TerminalSize),
    TerminalStop(atman_proto::terminals::TerminalStop),
    Timers(atman_proto::timers::ReadFlowTimers),
    CancelTimer(atman_proto::timers::CancelTimerRequest),
    Media(atman_proto::media::ReadFlowMedia),
    PreviewBlock(atman_proto::preview_artifact::ReadFlowPreviewBlock),
    PreviewInteract(atman_proto::preview_artifact::InteractFlowPreviewBlock),
    MediaSettings(atman_proto::media_settings::MediaSettingsQuery),
    MediaSettingsEdit(atman_proto::media_settings::MediaSettingsEdit),
    ProviderLogin(atman_proto::providers::StartProviderLogin),
    ProviderLoginStatus(atman_proto::providers::ProviderLoginSource),
    ProviderAccount(atman_proto::providers::ProviderAccountRequest),
    ProviderEdit(atman_proto::providers::ProviderEdit),
    ModelDefinitions(atman_proto::model_definitions::ModelDefinitionsQuery),
    ModelDefinitionEdit(atman_proto::model_definitions::ModelDefinitionEdit),
    McpConfigEdit(atman_proto::mcp_browser::McpConfigEdit),
    McpReload(FlowRequest),
    McpBrowse(atman_proto::mcp_browser::BrowseMcpRequest),
    KnowledgeOrganize(atman_proto::knowledge::KnowledgeOrganizationRequest),
    KnowledgeEdit(atman_proto::knowledge::EditKnowledgeRequest),
    Knowledge(atman_proto::knowledge::FlowKnowledgeRequest),
    HistorySearch(atman_proto::history::SearchHistoryRequest),
    Control(ControlFlowRequest),
    ControlBatch(ControlFlowBatchRequest),
    ControlStatus(ControlFlowStatusRequest),
    ControlHistory(atman_proto::execution::FlowControlHistoryRequest),
    Launch(LaunchFlowRequest),
    Bind(FlowRequest),
    Invoke(InvokeFlowRequest),
    Submit(SubmitFlowRequest, DeliveryMode),
    QuestionStart(atman_proto::questions::StartQuestionRequest),
    QuestionStatus(atman_proto::questions::QuestionStatusRequest),
    QuestionTranscript(atman_proto::questions::ReadQuestionTranscriptRequest),
    QuestionImage(atman_proto::questions::ReadQuestionImageRequest),
    QuestionObserve(atman_proto::questions::ReadQuestionObservationRequest),
    QuestionFollowup(atman_proto::questions::QuestionFollowupRequest),
    QuestionFollowupStatus(atman_proto::questions::QuestionFollowupStatusRequest),
    QuestionExecution(atman_proto::questions::QuestionExecutionRequest),
    QuestionStop(atman_proto::questions::QuestionStopRequest),
    QuestionDiscard(atman_proto::questions::QuestionDiscardRequest),
    QuestionDiscardStatus(atman_proto::questions::QuestionDiscardStatusRequest),
    QuestionRefresh(atman_proto::questions::QuestionRefreshRequest),
    QuestionRefreshStatus(atman_proto::questions::QuestionRefreshStatusRequest),
    QuestionKeep(atman_proto::questions::QuestionKeepRequest),
    QuestionKeepStatus(atman_proto::questions::QuestionKeepStatusRequest),
    QuestionKeepInstalled(atman_proto::questions::QuestionKeepInstalledRequest),
    QuestionModelCheck(atman_proto::questions::QuestionModelCheckRequest),
    QuestionModelOptions(atman_proto::questions::QuestionModelOptionsRequest),
    QuestionPromptSuggestion(atman_proto::questions::QuestionPromptSuggestionRequest),
    InputStatus(InputStatusRequest),
    Inbox(atman_proto::inbox::ReadFlowInboxRequest),
    Links(atman_proto::directories::ReadLinks),
    WatchDirectory(atman_proto::directories::ReadWatchDirectory),
    Watchers(atman_proto::directories::ReadFlowWatchers),
    WorktreeDirectory(atman_proto::worktrees::ReadWorktreeDirectory),
    WorktreeRegistry(atman_proto::worktrees::ReadWorktreeRegistry),
    WorktreeChange(atman_proto::worktrees::ChangeWorktree),
    SaveWatcher(atman_proto::directories::SaveWatcherRequest),
    CancelWatcher(atman_proto::directories::CancelWatcherRequest),
    InboxHistory(atman_proto::inbox::ReadInboxHistory),
    InboxEdit(atman_proto::inbox::EditFlowInboxRequest),
    Interactions(atman_proto::interactions::ReadFlowInteractionsRequest),
    InteractionReply(atman_proto::interactions::ReplyFlowInteractionRequest),
    InteractionStatus(atman_proto::interactions::FlowInteractionOperation),
    Suggest(atman_proto::interactions::FlowSuggestionRequest),
    CompactStart(atman_proto::interactions::StartManualCompactRequest),
    CompactResult(atman_proto::interactions::FlowInteractionOperation),
    Conversation(atman_proto::conversation::ReadConversationRequest),
    ConversationArtifact(atman_proto::conversation::ReadConversationArtifactRequest),
    ConversationMessage(
        atman_proto::conversation::ReadConversationMessageRequest,
        conversation::TextMode,
        Option<atman_proto::conversation::ConversationTextSeek>,
    ),
    ConversationImage(atman_proto::conversation::ReadConversationImageRequest),
    ConversationDiff(atman_proto::conversation::ReadConversationDiffRequest),
    ConversationLog(atman_proto::conversation::ReadConversationLogRequest),
    ConversationUsage(atman_proto::conversation::ReadConversationUsageRequest),
    ConversationWorkflow(atman_proto::conversation::ReadConversationWorkflowRequest),
    ConversationWorkflowGraph(atman_proto::conversation::ReadConversationUsageRequest),
    Preview(atman_proto::preview::ReadFlowPreviewRequest),
    Drafts(atman_proto::live::ReadFlowDraftsRequest),
    ApprovalQueue(atman_proto::approvals::ReadFlowApprovalQueueRequest),
    ApprovalApply(atman_proto::approvals::ApplyFlowApprovalRequest),
    ApprovalStatus(atman_proto::approvals::FlowApprovalOperation),
    HistoryBranches(atman_proto::history::HistoryBranchesRequest),
    HistoryReview(atman_proto::history::HistoryReviewRequest),
    ForkSourceReview(atman_proto::history::ForkSourceReviewRequest),
    ForkCreate(atman_proto::history::CreateForkRequest),
    ForkStatus(atman_proto::history::ForkStatusRequest),
    HistoryBegin(atman_proto::history::HistoryOperationRequest),
    HistoryAction(Method, atman_proto::history::HistoryOperationQuery),
    HistoryStatus(atman_proto::history::HistoryOperationQuery),
    HistoryPending(FlowRequest),
    HistoryReleaseHold(atman_proto::history::HistorySource),
    HistoryRecoverInput(atman_proto::history::HistoryRecoverInputRequest),
    Output(ReadFlowOutputRequest),
    OutputDetail(ReadFlowOutputDetailRequest),
    Events(ReadFlowEventsRequest),
}

impl Request {
    fn question_source(&self) -> Option<&FlowAddress> {
        Some(match self {
            Self::QuestionStatus(request) => &request.identity.source,
            Self::QuestionTranscript(request) => &request.identity.source,
            Self::QuestionImage(request) => &request.locator.question.identity.source,
            Self::QuestionObserve(request) => &request.page.identity.source,
            Self::QuestionFollowupStatus(request) => &request.question.identity.source,
            Self::QuestionExecution(request) => &request.question.identity.source,
            Self::QuestionDiscardStatus(request) => &request.question.identity.source,
            Self::QuestionRefreshStatus(request) => &request.question.identity.source,
            Self::QuestionKeepStatus(request) => &request.question.identity.source,
            Self::QuestionModelCheck(request) => &request.question.identity.source,
            Self::QuestionModelOptions(request) => &request.flow,
            Self::QuestionPromptSuggestion(request) => &request.question.identity.source,
            Self::QuestionStart(request) => &request.identity.source,
            Self::QuestionFollowup(request) => &request.question.identity.source,
            Self::QuestionStop(request) => &request.question.identity.source,
            Self::QuestionDiscard(request) => &request.question.identity.source,
            Self::QuestionRefresh(request) => &request.question.identity.source,
            Self::QuestionKeep(request) => &request.question.identity.source,
            Self::QuestionKeepInstalled(request) => &request.question.identity.source,
            _ => return None,
        })
    }

    fn question_writes(&self) -> bool {
        matches!(
            self,
            Self::QuestionStart(_)
                | Self::QuestionFollowup(_)
                | Self::QuestionStop(_)
                | Self::QuestionDiscard(_)
                | Self::QuestionRefresh(_)
                | Self::QuestionKeep(_)
                | Self::QuestionKeepInstalled(_)
        )
    }

    fn parse(method: Method, params: Value) -> Result<Self, JsonRpcError> {
        let request = match method {
            Method::FlowControlBatch => {
                let request: ControlFlowBatchRequest = decode(params)?;
                controls::validate_batch(&request)?;
                return Ok(Self::ControlBatch(request));
            }
            Method::FlowControlStatus => {
                let request: ControlFlowStatusRequest = decode(params)?;
                controls::validate_identity(request.request_id)?;
                return Ok(Self::ControlStatus(request));
            }
            Method::FlowControlHistory => {
                let request: atman_proto::execution::FlowControlHistoryRequest = decode(params)?;
                if let Some(before) = request.before {
                    controls::validate_identity(before)?;
                }
                if !(1..=200).contains(&request.limit) {
                    return Err(JsonRpcError::invalid_params(
                        "control history page size must be between 1 and 200",
                    ));
                }
                return Ok(Self::ControlHistory(request));
            }
            Method::ManagementGet | Method::ManagementOpen => {
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Empty {}
                let _: Empty = decode(params)?;
                return Ok(if method == Method::ManagementGet {
                    Self::ManagementGet
                } else {
                    Self::ManagementOpen
                });
            }
            Method::ManagementSelect => Self::ManagementSelect(decode(params)?),
            Method::SessionCreate => Self::Create(decode(params)?),
            Method::SessionAutoName => Self::AutoName(decode(params)?),
            Method::SessionEdit => Self::Edit(decode(params)?),
            Method::SessionOpen => Self::Open(decode(params)?),
            Method::SessionBootstrap => Self::Bootstrap(decode(params)?),
            Method::SessionNewFlow => Self::NewFlow(decode(params)?),
            Method::SessionFlows => Self::List(decode(params)?),
            Method::SessionSelectFlow => Self::Select(decode(params)?),
            Method::FlowGet => Self::Get(decode(params)?),
            Method::FlowCommandCompletions => Self::CommandCompletions(decode(params)?),
            Method::FlowImagePaths | Method::FlowPathCompletions => {
                Self::PathCompletions(decode(params)?, method == Method::FlowPathCompletions)
            }
            Method::FlowExecution => Self::ExecutionControl(decode(params)?),
            Method::FlowGoalPanel => Self::GoalPanel(decode(params)?),
            Method::FlowGoalEdit => Self::GoalEdit(decode(params)?),
            Method::FlowMcpBrowse => Self::McpBrowse(decode(params)?),
            Method::FlowMcpConfig => Self::McpConfig(decode(params)?),
            Method::FlowMcpTest => Self::McpTest(decode(params)?),
            Method::FlowProjectStorage => Self::ProjectStorage(decode(params)?),
            Method::FlowProjectStorageSet => Self::ProjectStorageSet(decode(params)?),
            Method::FlowModelTest => Self::ModelTest(decode(params)?),
            Method::FlowProviders => Self::Providers(decode(params)?),
            Method::FlowProviderTest => Self::ProviderTest(decode(params)?),
            Method::FlowTerminals => Self::Terminals(decode(params)?),
            Method::FlowTerminalScreen => Self::TerminalScreen(decode(params)?),
            Method::FlowTerminalResize => Self::TerminalResize(decode(params)?),
            Method::FlowTerminalStop => Self::TerminalStop(decode(params)?),
            Method::FlowTimers => Self::Timers(decode(params)?),
            Method::FlowCancelTimer => Self::CancelTimer(decode(params)?),
            Method::FlowMedia => Self::Media(decode(params)?),
            Method::FlowPreviewBlock => Self::PreviewBlock(decode(params)?),
            Method::FlowPreviewInteract => Self::PreviewInteract(decode(params)?),
            Method::FlowMediaSettings => Self::MediaSettings(decode(params)?),
            Method::FlowMediaSettingsEdit => Self::MediaSettingsEdit(decode(params)?),
            Method::FlowProviderLogin => Self::ProviderLogin(decode(params)?),
            Method::FlowProviderLoginStatus => Self::ProviderLoginStatus(decode(params)?),
            Method::FlowProviderAccount => Self::ProviderAccount(decode(params)?),
            Method::FlowProviderEdit => Self::ProviderEdit(decode(params)?),
            Method::FlowModelDefinitions => Self::ModelDefinitions(decode(params)?),
            Method::FlowModelDefinitionEdit => Self::ModelDefinitionEdit(decode(params)?),
            Method::FlowMcpConfigEdit => Self::McpConfigEdit(decode(params)?),
            Method::FlowMcpReload => Self::McpReload(decode(params)?),
            Method::FlowKnowledgeOrganize => Self::KnowledgeOrganize(decode(params)?),
            Method::FlowKnowledgeEdit => Self::KnowledgeEdit(decode(params)?),
            Method::FlowKnowledge => Self::Knowledge(decode(params)?),
            Method::FlowHistorySearch => Self::HistorySearch(decode(params)?),
            Method::FlowOverview => Self::Overview(decode(params)?),
            Method::FlowOverviewResources => Self::OverviewResources(decode(params)?),
            Method::FlowWorkspace => Self::Workspace(decode(params)?),
            Method::FlowComposer => Self::Composer(decode(params)?),
            Method::FlowPromptSuggestion => Self::PromptSuggestion(decode(params)?),
            Method::FlowComposerPrepare => Self::PrepareComposer(decode(params)?),
            Method::FlowComposerPreferenceSet => Self::SetComposerPreference(decode(params)?),
            Method::FlowComposerPreferenceStatus => Self::ComposerPreferenceStatus(decode(params)?),
            Method::FlowControl => Self::Control(decode(params)?),
            Method::FlowLaunch => {
                let mut request: LaunchFlowRequest = decode(params)?;
                validate_working_directory(&mut request)?;
                Self::Launch(request)
            }
            Method::FlowBind => Self::Bind(decode(params)?),
            Method::FlowInvoke => Self::Invoke(decode(params)?),
            Method::FlowSubmit => Self::Submit(decode(params)?, DeliveryMode::NextTurn),
            Method::FlowNudge => Self::Submit(decode(params)?, DeliveryMode::AtBoundary),
            Method::FlowCourseCorrect => Self::Submit(decode(params)?, DeliveryMode::CourseCorrect),
            Method::FlowRedirect => Self::Submit(decode(params)?, DeliveryMode::Redirect),
            Method::QuestionStart => Self::QuestionStart(decode(params)?),
            Method::QuestionStatus => Self::QuestionStatus(decode(params)?),
            Method::QuestionTranscript => Self::QuestionTranscript(decode(params)?),
            Method::QuestionImage => Self::QuestionImage(decode(params)?),
            Method::QuestionObserve => Self::QuestionObserve(decode(params)?),
            Method::QuestionFollowup => Self::QuestionFollowup(decode(params)?),
            Method::QuestionFollowupStatus => Self::QuestionFollowupStatus(decode(params)?),
            Method::QuestionExecution => Self::QuestionExecution(decode(params)?),
            Method::QuestionStop => Self::QuestionStop(decode(params)?),
            Method::QuestionDiscard => Self::QuestionDiscard(decode(params)?),
            Method::QuestionDiscardStatus => Self::QuestionDiscardStatus(decode(params)?),
            Method::QuestionRefresh => Self::QuestionRefresh(decode(params)?),
            Method::QuestionRefreshStatus => Self::QuestionRefreshStatus(decode(params)?),
            Method::QuestionKeep => Self::QuestionKeep(decode(params)?),
            Method::QuestionKeepStatus => Self::QuestionKeepStatus(decode(params)?),
            Method::QuestionKeepInstalled => Self::QuestionKeepInstalled(decode(params)?),
            Method::QuestionModelCheck => Self::QuestionModelCheck(decode(params)?),
            Method::QuestionModelOptions => Self::QuestionModelOptions(decode(params)?),
            Method::QuestionPromptSuggestion => Self::QuestionPromptSuggestion(decode(params)?),
            Method::FlowInbox => Self::Inbox(decode(params)?),
            Method::FlowLinks => Self::Links(decode(params)?),
            Method::FlowWatchDirectory => Self::WatchDirectory(decode(params)?),
            Method::FlowWatchers => Self::Watchers(decode(params)?),
            Method::WorktreeDirectory => Self::WorktreeDirectory(decode(params)?),
            Method::WorktreeRegistry => Self::WorktreeRegistry(decode(params)?),
            Method::WorktreeChange => Self::WorktreeChange(decode(params)?),
            Method::FlowSaveWatcher => Self::SaveWatcher(decode(params)?),
            Method::FlowCancelWatcher => Self::CancelWatcher(decode(params)?),
            Method::FlowInboxHistory => Self::InboxHistory(decode(params)?),
            Method::FlowInboxEdit => Self::InboxEdit(decode(params)?),
            Method::FlowInteractions => Self::Interactions(decode(params)?),
            Method::FlowInteractionReply => Self::InteractionReply(decode(params)?),
            Method::FlowInteractionStatus => Self::InteractionStatus(decode(params)?),
            Method::FlowSuggest => Self::Suggest(decode(params)?),
            Method::FlowCompactStart => Self::CompactStart(decode(params)?),
            Method::FlowCompactResult => Self::CompactResult(decode(params)?),
            Method::FlowInputStatus => Self::InputStatus(decode(params)?),
            Method::FlowConversation => Self::Conversation(decode(params)?),
            Method::FlowConversationArtifact => Self::ConversationArtifact(decode(params)?),
            Method::FlowConversationMessage => {
                Self::ConversationMessage(decode(params)?, conversation::TextMode::Preview, None)
            }
            Method::FlowRecordedMessage => {
                let r: atman_proto::conversation::ReadRecordedMessageRequest = decode(params)?;
                Self::ConversationMessage(
                    atman_proto::conversation::ReadConversationMessageRequest {
                        locator: r.locator,
                        position: r.position,
                    },
                    if r.tool_only {
                        conversation::TextMode::ToolPart
                    } else {
                        conversation::TextMode::Recorded
                    },
                    r.seek,
                )
            }
            Method::FlowConversationImage => Self::ConversationImage(decode(params)?),
            Method::FlowConversationDiff => Self::ConversationDiff(decode(params)?),
            Method::FlowConversationLog => Self::ConversationLog(decode(params)?),
            Method::FlowConversationUsage => Self::ConversationUsage(decode(params)?),
            Method::FlowConversationWorkflow => Self::ConversationWorkflow(decode(params)?),
            Method::FlowConversationWorkflowGraph => {
                Self::ConversationWorkflowGraph(decode(params)?)
            }
            Method::FlowPreview => Self::Preview(decode(params)?),
            Method::FlowDrafts => Self::Drafts(decode(params)?),
            Method::FlowApprovalQueue => Self::ApprovalQueue(decode(params)?),
            Method::FlowApprovalApply => Self::ApprovalApply(decode(params)?),
            Method::FlowApprovalStatus => Self::ApprovalStatus(decode(params)?),
            Method::FlowHistoryBranches => Self::HistoryBranches(decode(params)?),
            Method::FlowHistoryReview => Self::HistoryReview(decode(params)?),
            Method::FlowForkSourceReview => Self::ForkSourceReview(decode(params)?),
            Method::SessionForkCreate => Self::ForkCreate(decode(params)?),
            Method::SessionForkStatus => Self::ForkStatus(decode(params)?),
            Method::FlowHistoryBegin => Self::HistoryBegin(decode(params)?),
            Method::FlowHistoryStop | Method::FlowHistoryApply | Method::FlowHistoryAbort => {
                Self::HistoryAction(method, decode(params)?)
            }
            Method::FlowHistoryStatus => Self::HistoryStatus(decode(params)?),
            Method::FlowHistoryPending => Self::HistoryPending(decode(params)?),
            Method::FlowHistoryReleaseHold => Self::HistoryReleaseHold(decode(params)?),
            Method::FlowHistoryRecoverInput => Self::HistoryRecoverInput(decode(params)?),
            Method::FlowOutput => Self::Output(decode(params)?),
            Method::FlowOutputDetail => Self::OutputDetail(decode(params)?),
            Method::FlowEvents => Self::Events(decode(params)?),
            _ => return Err(JsonRpcError::method_not_found(method.name())),
        };
        let (session, instance) = match &request {
            Self::ManagementGet
            | Self::ManagementOpen
            | Self::ControlBatch(_)
            | Self::ControlStatus(_)
            | Self::ControlHistory(_) => unreachable!(),
            Self::ManagementSelect(request) => {
                if request.request_id.is_nil()
                    || request.expected.journal_id.is_nil()
                    || request.expected.sequence == 0
                {
                    return Err(JsonRpcError::invalid_params(
                        "management selection requires request identity and profile receipt",
                    ));
                }
                (request.session_id.0, None)
            }
            Self::Create(request) => {
                if request.title.trim().is_empty() {
                    return Err(JsonRpcError::invalid_params(
                        "session title must not be empty",
                    ));
                }
                (request.session_id.0, None)
            }
            Self::Open(request) => (request.session_id.0, None),
            Self::AutoName(request) => {
                if request.expected_catalog.journal_id != request.flow.session_id.0
                    || request.expected_catalog.sequence == 0
                {
                    return Err(JsonRpcError::invalid_params(
                        "Invalid Session catalog receipt",
                    ));
                }
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::Edit(request) => {
                use atman_proto::projects::SessionDirectoryChange;
                let expected = &request.expected_catalog;
                if expected.journal_id != request.session_id.0
                    || expected.sequence == 0
                    || matches!(&request.change, SessionDirectoryChange::Rename { title: Some(title) }
                        if title.trim().is_empty() || title.len() > 4096)
                    || matches!(&request.change, SessionDirectoryChange::Move { project_root: Some(path) }
                        if !Path::new(path).is_absolute())
                {
                    return Err(JsonRpcError::invalid_params(
                        "Invalid Session edit or catalog receipt",
                    ));
                }
                let instance = match &request.change {
                    SessionDirectoryChange::SetDefaultFlow { instance_id }
                    | SessionDirectoryChange::SetFlowArchived { instance_id, .. } => {
                        Some(*instance_id)
                    }
                    _ => None,
                };
                (request.session_id.0, instance)
            }
            Self::Bootstrap(request) => {
                if request.expected_catalog.journal_id.is_nil()
                    || request.expected_catalog.sequence == 0
                {
                    return Err(JsonRpcError::invalid_params(
                        "bootstrap requires an observed catalog receipt",
                    ));
                }
                (request.session_id.0, None)
            }
            Self::NewFlow(request) => {
                if request.flow_id.is_nil()
                    || request.flow_id == request.session_id.0
                    || request.expected_catalog.journal_id != request.session_id.0
                    || request.expected_catalog.sequence == 0
                {
                    return Err(JsonRpcError::invalid_params(
                        "new flow requires a fresh Flow ID and the observed Session catalog receipt",
                    ));
                }
                (request.session_id.0, None)
            }
            Self::List(request) => {
                if !(1..=50).contains(&request.limit) {
                    return Err(JsonRpcError::invalid_params(
                        "instance page limit must be between 1 and 50",
                    ));
                }
                (request.session_id.0, request.before)
            }
            Self::Select(request)
            | Self::ProjectStorage(request)
            | Self::Get(request)
            | Self::Bind(request)
            | Self::PrepareComposer(request)
            | Self::Overview(request)
            | Self::McpReload(request)
            | Self::HistoryPending(request)
            | Self::OverviewResources(request)
            | Self::Workspace(request) => {
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::GoalPanel(request) => (request.flow.session_id.0, Some(request.flow.instance_id)),
            Self::GoalEdit(request) => {
                let set = matches!(
                    request.action,
                    atman_proto::overview::WorkbenchGoalAction::Set
                        | atman_proto::overview::WorkbenchGoalAction::Create
                );
                if request.request_id.is_nil()
                    || request.head.branch.is_nil()
                    || request.goal_id.is_some() != request.expected_revision.is_some()
                    || (set
                        && !request.text.as_ref().is_some_and(|text| {
                            !text.trim().is_empty() && text.len() <= goal::MAX_OBJECTIVE_BYTES
                        }))
                    || (!set && (request.goal_id.is_none() || request.text.is_some()))
                {
                    return Err(JsonRpcError::invalid_params(
                        "invalid goal edit or observed version",
                    ));
                }
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::McpConfig(request) => {
                if request.query.len() > 1024 {
                    return Err(JsonRpcError::invalid_params("Invalid MCP search"));
                }
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::PathCompletions(request, _) => {
                if request.prefix.len() > 4096 || request.prefix.chars().any(char::is_control) {
                    return Err(JsonRpcError::invalid_params("Invalid path prefix"));
                }
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::CommandCompletions(request) => {
                if request.prefix.len() > 255
                    || request
                        .prefix
                        .chars()
                        .any(|c| c.is_whitespace() || c.is_control() || c == '/')
                {
                    return Err(JsonRpcError::invalid_params("Invalid command prefix"));
                }
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::McpTest(request) => (request.flow.session_id.0, Some(request.flow.instance_id)),
            Self::ProjectStorageSet(request) => {
                if request.binding.len() != 64 {
                    return Err(JsonRpcError::invalid_params("Invalid project binding"));
                }
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::ModelTest(request) => {
                if request.scope.len() != 64
                    || request.revision.len() != 64
                    || request.request_id.is_nil()
                    || request.max_tokens == Some(0)
                {
                    return Err(JsonRpcError::invalid_params("Invalid model test request"));
                }
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::Providers(request) => {
                if request.query.len() > 1024 {
                    return Err(JsonRpcError::invalid_params("Invalid provider query"));
                }
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::Terminals(r) => (r.flow.session_id.0, Some(r.flow.instance_id)),
            Self::TerminalScreen(r) => {
                if r.task.is_nil() || r.known.as_ref().is_some_and(|k| k.len() > 128) {
                    return Err(JsonRpcError::invalid_params(
                        "Invalid terminal screen source",
                    ));
                }
                (r.flow.session_id.0, Some(r.flow.instance_id))
            }
            Self::TerminalResize(r) => {
                if r.task.is_nil() || !(1..=64).contains(&r.rows) || !(1..=160).contains(&r.cols) {
                    return Err(JsonRpcError::invalid_params("Invalid terminal dimensions"));
                }
                (r.flow.session_id.0, Some(r.flow.instance_id))
            }
            Self::TerminalStop(r) => {
                if r.task.is_nil() {
                    return Err(JsonRpcError::invalid_params("Invalid terminal task"));
                }
                (r.flow.session_id.0, Some(r.flow.instance_id))
            }
            Self::Timers(r) => (r.flow.session_id.0, Some(r.flow.instance_id)),
            Self::CancelTimer(r) => {
                controls::validate_identity(r.id)?;
                (r.flow.session_id.0, Some(r.flow.instance_id))
            }
            Self::Media(r) => {
                media::validate(r)?;
                (r.flow.session_id.0, Some(r.flow.instance_id))
            }
            Self::PreviewBlock(r) => {
                preview_artifact::validate_block(r)?;
                (r.flow.session_id.0, Some(r.flow.instance_id))
            }
            Self::PreviewInteract(r) => {
                preview_artifact::validate_interact(r)?;
                (r.flow.session_id.0, Some(r.flow.instance_id))
            }
            Self::MediaSettings(r) => (r.flow.session_id.0, Some(r.flow.instance_id)),
            Self::MediaSettingsEdit(r) => {
                if r.scope.len() != 64 || r.revision.len() != 64 {
                    return Err(JsonRpcError::invalid_params(
                        "Invalid media settings revision",
                    ));
                }
                (r.flow.session_id.0, Some(r.flow.instance_id))
            }
            Self::ProviderLogin(request) => {
                if request.request_id.is_nil()
                    || request.name.is_empty()
                    || request.name.trim() != request.name
                    || request.name.len() > 256
                    || request.name.chars().any(char::is_control)
                {
                    return Err(JsonRpcError::invalid_params(
                        "Invalid account name or sign-in request",
                    ));
                }
                provider_login::source(&request.source)?
            }
            Self::ProviderLoginStatus(source) => provider_login::source(source)?,
            Self::ProviderAccount(request) => {
                providers::validate_identity(&request.scope, &request.revision, &request.id)?;
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::ProviderEdit(request) => {
                providers::validate_identity(&request.scope, &request.revision, &request.name)?;
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::ProviderTest(request) => {
                providers::validate_identity(&request.scope, &request.revision, &request.name)?;
                if request.request_id.is_nil() {
                    return Err(JsonRpcError::invalid_params(
                        "Invalid provider test request",
                    ));
                }
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::ModelDefinitions(request) => {
                if request.query.len() > 1024 {
                    return Err(JsonRpcError::invalid_params("Invalid model query"));
                }
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::ModelDefinitionEdit(request) => {
                if request.scope.len() != 64 || request.revision.len() != 64 {
                    return Err(JsonRpcError::invalid_params(
                        "Invalid model catalog revision",
                    ));
                }
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::McpConfigEdit(request) => {
                if request.original.trim().is_empty()
                    || request.original.len() > 1024
                    || request.scope.len() != 64
                {
                    return Err(JsonRpcError::invalid_params(
                        "Invalid MCP configuration identity",
                    ));
                }
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::McpBrowse(request) => {
                if request.query.len() > 1024
                    || matches!(&request.target,
                    atman_proto::mcp_browser::McpBrowseTarget::Entries { server, .. } if server.is_empty() || server.len() > 1024)
                {
                    return Err(JsonRpcError::invalid_params(
                        "Invalid MCP catalog selection",
                    ));
                }
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::KnowledgeOrganize(request) => {
                knowledge::organization::validate(request)?;
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::KnowledgeEdit(request) => {
                if request.store.is_empty()
                    || request.store.len() > 8192
                    || !knowledge::valid_change(&request.change)
                {
                    return Err(JsonRpcError::invalid_params("Invalid knowledge change"));
                }
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::Knowledge(request) => {
                if request.query.len() > 1024
                    || request.selected.as_ref().is_some_and(|id| id.len() > 4096)
                    || ((request.history_offset.is_some() || request.related_offset.is_some())
                        && (!matches!(
                            request.section,
                            atman_proto::knowledge::KnowledgeSection::Confessions
                        ) || request.selected.is_none()))
                {
                    return Err(JsonRpcError::invalid_params("Invalid knowledge selection"));
                }
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::HistorySearch(request) => {
                history_search::validate_query(&request.query)?;
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::ExecutionControl(request) => {
                if let Some(request_id) = request.request_id {
                    controls::validate_identity(request_id)?;
                }
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::Composer(request) => {
                composer::validate(request)?;
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::PromptSuggestion(request) => {
                controls::validate_identity(request.head.branch)?;
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::SetComposerPreference(request) => {
                controls::validate_identity(request.request_id)?;
                composer::validate_edit(request)?;
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::ComposerPreferenceStatus(request) => {
                controls::validate_identity(request.request_id)?;
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::Control(request) => {
                controls::validate_control(request)?;
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::Launch(request) => {
                if request.request_id.is_nil()
                    || request.entry.trim().is_empty()
                    || !std::path::Path::new(&request.path).is_absolute()
                {
                    return Err(JsonRpcError::invalid_params(
                        "launch requires a request UUID, an absolute source path, and an entry name",
                    ));
                }
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::Invoke(request) => {
                if request.request_id.is_nil() {
                    return Err(JsonRpcError::invalid_params(
                        "request identity must not be nil",
                    ));
                }
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::Submit(request, _) => {
                controls::validate_identity(request.request_id)?;
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::QuestionStart(request) => {
                questions::validate_start(request)?;
                let flow = &request.identity.source;
                (flow.session_id.0, Some(flow.instance_id))
            }
            Self::QuestionStatus(request) => {
                questions::validate_identity(&request.identity, request.owner_generation)?;
                let flow = &request.identity.source;
                (flow.session_id.0, Some(flow.instance_id))
            }
            Self::QuestionTranscript(request) => {
                questions::validate_transcript(request)?;
                let flow = &request.identity.source;
                (flow.session_id.0, Some(flow.instance_id))
            }
            Self::QuestionImage(request) => {
                questions::validate_image(request)?;
                let flow = &request.locator.question.identity.source;
                (flow.session_id.0, Some(flow.instance_id))
            }
            Self::QuestionObserve(request) => {
                questions::validate_observation(request)?;
                let flow = &request.page.identity.source;
                (flow.session_id.0, Some(flow.instance_id))
            }
            Self::QuestionFollowup(request) => {
                questions::validate_followup(request)?;
                let flow = &request.question.identity.source;
                (flow.session_id.0, Some(flow.instance_id))
            }
            Self::QuestionFollowupStatus(request) => {
                questions::validate_target(&request.question, Some(request.followup_request_id))?;
                let flow = &request.question.identity.source;
                (flow.session_id.0, Some(flow.instance_id))
            }
            Self::QuestionExecution(request) => {
                questions::validate_target(&request.question, request.stop_request_id)?;
                let flow = &request.question.identity.source;
                (flow.session_id.0, Some(flow.instance_id))
            }
            Self::QuestionStop(request) => {
                questions::validate_stop(request)?;
                let flow = &request.question.identity.source;
                (flow.session_id.0, Some(flow.instance_id))
            }
            Self::QuestionDiscard(request) => {
                questions::validate_discard(request)?;
                let flow = &request.question.identity.source;
                (flow.session_id.0, Some(flow.instance_id))
            }
            Self::QuestionDiscardStatus(request) => {
                questions::validate_target(&request.question, Some(request.discard_request_id))?;
                let flow = &request.question.identity.source;
                (flow.session_id.0, Some(flow.instance_id))
            }
            Self::QuestionRefresh(request) => {
                questions::validate_refresh(request)?;
                let flow = &request.question.identity.source;
                (flow.session_id.0, Some(flow.instance_id))
            }
            Self::QuestionRefreshStatus(request) => {
                questions::validate_target(&request.question, Some(request.refresh_request_id))?;
                let flow = &request.question.identity.source;
                (flow.session_id.0, Some(flow.instance_id))
            }
            Self::QuestionKeep(request) => {
                questions::validate_keep(request)?;
                let flow = &request.question.identity.source;
                (flow.session_id.0, Some(flow.instance_id))
            }
            Self::QuestionKeepStatus(request) => {
                questions::validate_target(&request.question, Some(request.keep_request_id))?;
                let flow = &request.question.identity.source;
                (flow.session_id.0, Some(flow.instance_id))
            }
            Self::QuestionKeepInstalled(request) => {
                questions::validate_keep_installed(request)?;
                let flow = &request.question.identity.source;
                (flow.session_id.0, Some(flow.instance_id))
            }
            Self::QuestionModelCheck(request) => {
                questions::validate_model_check(request)?;
                let flow = &request.question.identity.source;
                (flow.session_id.0, Some(flow.instance_id))
            }
            Self::QuestionModelOptions(request) => {
                questions::validate_model_options(request)?;
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::QuestionPromptSuggestion(request) => {
                questions::validate_prompt_suggestion(request)?;
                let flow = &request.question.identity.source;
                (flow.session_id.0, Some(flow.instance_id))
            }
            Self::Inbox(request) => (request.flow.session_id.0, Some(request.flow.instance_id)),
            Self::Links(request) => {
                if let Some(id) = request.before {
                    controls::validate_identity(id)?;
                }
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::WatchDirectory(request) => {
                if let Some(cursor) = &request.after {
                    controls::validate_identity(cursor.session_id)?;
                    if let Some(id) = cursor.before {
                        controls::validate_identity(id)?;
                    }
                }
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::Watchers(request) => {
                if let Some(id) = request.before {
                    controls::validate_identity(id)?;
                }
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::WorktreeDirectory(request) => {
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::WorktreeRegistry(request) => {
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::WorktreeChange(request) => {
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::SaveWatcher(request) => {
                controls::validate_identity(request.replacement.id)?;
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::CancelWatcher(request) => {
                controls::validate_identity(request.id)?;
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::InboxHistory(request) => {
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::Interactions(request) => {
                controls::validate_identity(request.head.branch)?;
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::InteractionReply(request) => {
                interactions::validate_reply(request)?;
                let flow = &request.operation.flow;
                (flow.session_id.0, Some(flow.instance_id))
            }
            Self::Suggest(request) => {
                suggestions::validate(request)?;
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::CompactStart(request) => {
                if request.expected_revision.is_nil()
                    || request.request_id.is_nil()
                    || request.head.branch.is_nil()
                {
                    return Err(JsonRpcError::invalid_params(
                        "Invalid compaction request or observed version",
                    ));
                }
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::InteractionStatus(operation) | Self::CompactResult(operation) => {
                interactions::validate_operation(operation)?;
                if method == Method::FlowCompactResult
                    && operation.kind
                        != atman_proto::interactions::FlowInteractionKind::CompactReview
                {
                    return Err(JsonRpcError::invalid_params(
                        "Expected a Compact review operation",
                    ));
                }
                (
                    operation.flow.session_id.0,
                    Some(operation.flow.instance_id),
                )
            }
            Self::InboxEdit(request) => {
                inbox::validate(request)?;
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::InputStatus(request) => {
                controls::validate_identity(request.request_id)?;
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::Conversation(request) => {
                if !(1..=32).contains(&request.limit) {
                    return Err(JsonRpcError::invalid_params(
                        "conversation page limit must be between 1 and 32",
                    ));
                }
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::ConversationArtifact(request) => {
                conversation::validate_artifact(request)?;
                let flow = &request.locator.source.flow;
                (flow.session_id.0, Some(flow.instance_id))
            }
            Self::ConversationMessage(request, _, seek) => {
                conversation::validate_message(request)?;
                if *seek == Some(atman_proto::conversation::ConversationTextSeek::End)
                    && request.position.offset != 0
                {
                    return Err(JsonRpcError::invalid_params(
                        "End seek requires byte offset zero",
                    ));
                }
                let flow = &request.locator.source.flow;
                (flow.session_id.0, Some(flow.instance_id))
            }
            Self::ConversationImage(request) => {
                conversation::validate_image(request)?;
                let flow = &request.locator.source.flow;
                (flow.session_id.0, Some(flow.instance_id))
            }
            Self::ConversationDiff(request) => {
                conversation::validate_diff(request)?;
                let flow = &request.locator.source.flow;
                (flow.session_id.0, Some(flow.instance_id))
            }
            Self::ConversationLog(request) => {
                conversation::validate_log(request)?;
                let flow = &request.locator.source.flow;
                (flow.session_id.0, Some(flow.instance_id))
            }
            Self::ConversationUsage(request) | Self::ConversationWorkflowGraph(request) => {
                conversation::validate_usage(request)?;
                let flow = &request.locator.source.flow;
                (flow.session_id.0, Some(flow.instance_id))
            }
            Self::ConversationWorkflow(request) => {
                conversation::validate_workflow(request)?;
                let flow = &request.locator.source.flow;
                (flow.session_id.0, Some(flow.instance_id))
            }
            Self::ApprovalQueue(request) => {
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::ApprovalApply(request) => {
                let flow = &request.operation.flow;
                (flow.session_id.0, Some(flow.instance_id))
            }
            Self::ApprovalStatus(request) => {
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::Preview(request) => {
                if request.known.as_ref().is_some_and(|edition| {
                    edition.host_generation.is_nil() || edition.worker_incarnation.is_nil()
                }) {
                    return Err(JsonRpcError::invalid_params(
                        "preview edition requires an owner identity",
                    ));
                }
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::Drafts(request) => {
                if request.head.branch.is_nil() {
                    return Err(JsonRpcError::invalid_params(
                        "history branch must not be nil",
                    ));
                }
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::HistoryBranches(request) => {
                if !(1..=100).contains(&request.limit) {
                    return Err(JsonRpcError::invalid_params(
                        "branch page limit must be between 1 and 100",
                    ));
                }
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::HistoryReview(request) => {
                controls::validate_identity(request.request_id)?;
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::ForkSourceReview(request) => {
                fork::validate(request)?;
                let flow = &request.observed.flow;
                (flow.session_id.0, Some(flow.instance_id))
            }
            Self::ForkCreate(request) => {
                fork::validate_create(request)?;
                let flow = &request.review.observed.flow;
                (flow.session_id.0, Some(flow.instance_id))
            }
            Self::ForkStatus(request) => {
                fork::validate_status(request)?;
                (
                    request.source.session_id.0,
                    Some(request.source.instance_id),
                )
            }
            Self::HistoryBegin(request) => {
                controls::validate_identity(request.request_id)?;
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::HistoryRecoverInput(request) => {
                controls::validate_identity(request.request_id)?;
                controls::validate_identity(request.input)?;
                controls::validate_identity(request.applied_head.branch)?;
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::HistoryAction(_, request) | Self::HistoryStatus(request) => {
                controls::validate_identity(request.request_id)?;
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::HistoryReleaseHold(source) => {
                controls::validate_identity(source.branch)?;
                (source.flow.session_id.0, Some(source.flow.instance_id))
            }
            Self::Output(request) => {
                if !(1..=50).contains(&request.limit) {
                    return Err(JsonRpcError::invalid_params(
                        "output page limit must be between 1 and 50",
                    ));
                }
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::OutputDetail(request) => {
                if request.publication_id.is_nil() {
                    return Err(JsonRpcError::invalid_params(
                        "publication identity must not be nil",
                    ));
                }
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
            Self::Events(request) => {
                if !(1..=128).contains(&request.limit) {
                    return Err(JsonRpcError::invalid_params(
                        "event page limit must be between 1 and 128",
                    ));
                }
                (request.flow.session_id.0, Some(request.flow.instance_id))
            }
        };
        if session.is_nil() || instance.is_some_and(|id| id.is_nil()) {
            return Err(JsonRpcError::invalid_params(
                "session and flow identities must not be nil",
            ));
        }
        Ok(request)
    }
}

pub(crate) fn runtime_host(state: &DaemonState) -> RuntimeHost {
    service(state).host.clone()
}

pub(crate) async fn install_handoff(
    state: &Arc<DaemonState>,
    receipt: &atman_runtime::flow_runtime::host::SessionHandoffReceipt,
) -> std::io::Result<()> {
    let service = service(state);
    let session = service
        .host
        .acquire_handoff(state.data_dir(), receipt)
        .await?;
    for flow in &receipt.flows {
        if matches!(
            flow.scheduling,
            Some(atman_runtime::flow_runtime::host::HandoffScheduling::Running)
        ) && session
            .scheduling_status(flow.instance_id.clone())
            .await?
            .is_none()
        {
            service
                .bind(
                    state,
                    FlowRequest {
                        flow: address(&FlowRef {
                            session_id: receipt.session_id.into(),
                            instance_id: flow.instance_id.clone(),
                        }),
                    },
                )
                .await
                .map_err(std::io::Error::other)?;
        }
    }
    Ok(())
}

fn service(state: &DaemonState) -> &SessionService {
    let config_dir = state
        .launcher()
        .and_then(|launcher| launcher.config_dir.clone());
    service_with_config(state, config_dir.as_deref())
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub(crate) async fn bootstrap_workspace(
    state: &Arc<DaemonState>,
    catalog: atman_runtime::event_log::journal::CommitReceipt,
    proof: atman_runtime::flow_store::profile::workspace_open::WorkspaceBootstrap,
    reader: atman_runtime::project_catalog::workspace::WorkspaceReader,
) -> Result<atman_proto::responses::LaunchFlowResponse> {
    let service = service(state);
    let id = catalog.journal_id;
    let _workspace = proof.verify(reader.clone()).await?;
    let session = service.host.open_session(state.data_dir(), id).await?;
    let snapshot = session.snapshot().await?;
    anyhow::ensure!(
        proof.matches(&snapshot.catalog),
        "Workspace Session binding changed"
    );
    drop(_workspace);
    let result = service
        .bootstrap_scoped(
            state,
            BootstrapSessionRequest {
                session_id: atman_proto::SessionId(id),
                expected_catalog: events::cursor(&catalog),
            },
            human::BootstrapScope::Workspace {
                proof: Box::new(proof),
                reader,
            },
        )
        .await?;
    Ok(serde_json::from_value(result)?)
}

fn service_with_config<'a>(
    state: &'a DaemonState,
    config_dir: Option<&std::path::Path>,
) -> &'a SessionService {
    state.session_service.get_or_init(|| {
        SessionService::new(
            state.data_dir().to_path_buf(),
            crate::bootstrap::build_redactor(config_dir),
        )
    })
}

pub(crate) async fn shutdown(state: &DaemonState) -> Result<()> {
    // Initialize even an unused service so an already accepted RPC cannot install a fresh host after shutdown.
    let service = service(state);
    let result = service.host.shutdown().await;
    service.executors.lock().unwrap().clear();
    result.map_err(Into::into)
}

async fn dispatch_owned(state: &Arc<DaemonState>, request: Request) -> Result<Value> {
    anyhow::ensure!(!state.is_stopping(), "daemon is stopping");
    let service = service(state);
    service.ensure_target_waker(state);
    match request {
        Request::ManagementGet => Ok(serde_json::to_value(
            service.profile().await?.snapshot().await?,
        )?),
        Request::ManagementOpen => service.open_management(state).await,
        Request::ManagementSelect(request) => service.select_management(request).await,
        Request::ControlBatch(request) => service.submit_controls(request).await,
        Request::ControlStatus(request) => service.control_status(request).await,
        Request::ControlHistory(_) => unreachable!(),
        Request::Launch(request) => service.launch(state, request).await,
        Request::Bind(request) => service.bind(state, request).await,
        Request::Invoke(request) => service.invoke(request).await,
        Request::Submit(request, delivery) => service.submit(state, request, delivery).await,
        Request::QuestionStatus(_)
        | Request::QuestionTranscript(_)
        | Request::QuestionImage(_)
        | Request::QuestionObserve(_)
        | Request::QuestionFollowupStatus(_)
        | Request::QuestionExecution(_)
        | Request::QuestionDiscardStatus(_)
        | Request::QuestionRefreshStatus(_)
        | Request::QuestionKeepStatus(_)
        | Request::QuestionModelCheck(_)
        | Request::QuestionModelOptions(_)
        | Request::QuestionPromptSuggestion(_)
        | Request::QuestionStart(_)
        | Request::QuestionFollowup(_)
        | Request::QuestionStop(_)
        | Request::QuestionDiscard(_)
        | Request::QuestionRefresh(_)
        | Request::QuestionKeep(_)
        | Request::QuestionKeepInstalled(_) => unreachable!("Quick Ask has its own dispatch"),
        Request::Bootstrap(request) => service.bootstrap(state, request).await,
        Request::NewFlow(request) => service.new_flow(state, request).await,
        Request::Composer(_)
        | Request::PromptSuggestion(_)
        | Request::CommandCompletions(_)
        | Request::PathCompletions(..) => {
            unreachable!("read-only composer settings are dispatched without ownership")
        }
        Request::SetComposerPreference(request) => {
            composer::set(state, request, None, |_| Ok(())).await
        }
        Request::PrepareComposer(request) => composer::prepare(state, service, request).await,
        Request::ComposerPreferenceStatus(_) => {
            unreachable!("read-only preference status is dispatched without ownership")
        }
        Request::GoalPanel(_)
        | Request::GoalEdit(_)
        | Request::Knowledge(_)
        | Request::HistorySearch(_)
        | Request::Overview(_) => unreachable!("overview is dispatched without ownership"),
        Request::OverviewResources(_) | Request::Workspace(_) => {
            unreachable!("overview resources are dispatched without ownership")
        }
        Request::ExecutionControl(_) => {
            unreachable!("execution status is dispatched without ownership")
        }
        Request::Inbox(_) | Request::InboxHistory(_) => {
            unreachable!("read-only inbox is dispatched without ownership")
        }
        Request::Links(_) | Request::WatchDirectory(_) | Request::Watchers(_) => {
            unreachable!("directory reads are dispatched without ownership")
        }
        Request::WorktreeDirectory(_) | Request::WorktreeRegistry(_) => {
            unreachable!("worktree reads are dispatched without ownership")
        }
        Request::WorktreeChange(request) => worktrees::change(state, request).await,
        Request::SaveWatcher(request) => directories::save(state, request).await,
        Request::CancelWatcher(request) => directories::cancel(state, request).await,
        Request::InboxEdit(request) => service.edit_inbox(request).await,
        Request::Interactions(_) => unreachable!("pending interactions are read-only"),
        Request::InteractionReply(_)
        | Request::InteractionStatus(_)
        | Request::CompactResult(_) => {
            unreachable!("interaction replies have their own admission")
        }
        Request::InputStatus(_) => unreachable!("read-only status is dispatched without ownership"),
        Request::Conversation(_)
        | Request::ConversationArtifact(_)
        | Request::ConversationMessage(..)
        | Request::ConversationImage(_)
        | Request::ConversationDiff(_)
        | Request::ConversationLog(_)
        | Request::ConversationUsage(_)
        | Request::ConversationWorkflow(_)
        | Request::ConversationWorkflowGraph(_) => {
            unreachable!("conversation is dispatched without ownership")
        }
        Request::Preview(_) => unreachable!("preview is dispatched without ownership"),
        Request::PreviewBlock(_) => unreachable!("preview block is dispatched without ownership"),
        Request::PreviewInteract(request) => {
            preview_artifact::interact_block(state, service, request)
                .await
                .map_err(|e| anyhow::anyhow!(e.message))
        }
        Request::Drafts(_) => unreachable!("drafts are dispatched without ownership"),
        Request::ApprovalQueue(_) | Request::ApprovalApply(_) | Request::ApprovalStatus(_) => {
            unreachable!("approval requests are dispatched against the loaded owner")
        }
        Request::HistoryRecoverInput(_) => unreachable!("history recovery is read-only"),
        Request::HistoryStatus(_) => {
            unreachable!("read-only history status is dispatched without ownership")
        }
        Request::HistoryBranches(request) => service.history_branches(request).await,
        Request::HistoryPending(request) => service.history_pending(request.flow).await,
        Request::HistoryReview(request) => {
            service
                .history_review(request, history::HistoryActor::local(service.operator))
                .await
        }
        Request::ForkSourceReview(_) => unreachable!("Fork review is dispatched as an observation"),
        Request::ForkStatus(_) => unreachable!("Fork status is dispatched as an observation"),
        Request::ForkCreate(request) => fork::create(state, service, request).await,
        Request::HistoryBegin(request) => {
            service
                .history_begin(request, history::HistoryActor::local(service.operator))
                .await
        }
        Request::HistoryAction(method, request) => {
            service
                .history_action(
                    method,
                    request,
                    history::HistoryActor::local(service.operator),
                )
                .await
        }
        Request::HistoryReleaseHold(source) => service.release_history_hold(source).await,
        Request::Output(request) => service.output(request).await,
        Request::OutputDetail(request) => service.output_detail(request).await,
        Request::Events(request) => service.events(request).await,
        Request::Create(request) => {
            let config_dir = state
                .launcher()
                .and_then(|launcher| launcher.config_dir.clone());
            let hub = crate::bootstrap::resolve_config_hub(config_dir.as_deref())?;
            let project = request
                .project_root
                .map(|root| {
                    atman_runtime::storage::ProjectContext::resolve(
                        &hub,
                        std::path::Path::new(&root),
                        state.data_dir(),
                    )
                })
                .transpose()?;
            let descriptor = SessionDescriptor {
                id: request.session_id.0,
                title: request.title,
                configuration: atman_runtime::flow_store::SessionConfiguration::Atman(hub.source()),
                project,
            };
            describe_session(&service.attach(descriptor.id, Some(descriptor)).await?).await
        }
        Request::KnowledgeOrganize(request) => {
            knowledge::organization::handle(state, service, request).await
        }
        Request::KnowledgeEdit(request) => knowledge::edit(state, service, request).await,
        Request::McpConfig(request) => mcp_config::page(service, request).await,
        Request::McpTest(request) => mcp_config::test(service, request).await,
        Request::Suggest(request) => suggestions::handle(state, service, request).await,
        Request::CompactStart(request) => {
            interactions::start_compact(state, service, request).await
        }
        Request::ProjectStorage(request) => {
            project_storage::setting(service, request.flow, None).await
        }
        Request::ProjectStorageSet(request) => {
            project_storage::setting(service, request.flow.clone(), Some(request)).await
        }
        Request::ModelTest(request) => model_definitions::test(state, service, request).await,
        Request::Providers(request) => providers::page(service, request).await,
        Request::ProviderTest(request) => providers::test(state, service, request).await,
        Request::Terminals(request) => terminals::list(service, request).await,
        Request::TerminalScreen(request) => terminals::screen(service, request).await,
        Request::TerminalResize(request) => terminals::resize(service, request).await,
        Request::TerminalStop(request) => terminals::stop(service, request).await,
        Request::Timers(request) => timers::list(state, request).await,
        Request::CancelTimer(request) => timers::cancel(state, request).await,
        Request::Media(request) => media::read(state, request).await,
        Request::MediaSettings(request) => media_settings::page(service, request).await,
        Request::MediaSettingsEdit(request) => media_settings::edit(service, request).await,
        Request::ProviderLogin(request) => provider_login::start(state, service, request).await,
        Request::ProviderLoginStatus(request) => provider_login::status(service, request).await,
        Request::ProviderAccount(request) => providers::account(state, service, request).await,
        Request::ProviderEdit(request) => providers::edit(service, request).await,
        Request::ModelDefinitions(request) => model_definitions::page(service, request).await,
        Request::ModelDefinitionEdit(request) => model_definitions::edit(service, request).await,
        Request::McpConfigEdit(request) => mcp_config::edit(service, request).await,
        Request::McpBrowse(request) => mcp_browser::browse(state, service, request).await,
        Request::McpReload(request) => mcp_browser::reload(state, service, request.flow).await,
        Request::AutoName(request) => Box::pin(catalog::auto_name(state, service, request)).await,
        Request::Edit(request) => catalog::edit(service, request).await,
        Request::Open(request) => {
            describe_session(&service.attach(request.session_id.0, None).await?).await
        }
        Request::List(request) => {
            let page = atman_runtime::flow_runtime::catalog::SessionCatalog::new(
                Some(service.host.clone()),
                Some(service.data_dir.clone()),
            )
            .instances(
                request.session_id.0,
                request.before.map(|id| FlowInstanceId(id.into())),
                request.limit,
                |_| Ok(()),
            )
            .await?;
            let response = atman_proto::responses::FlowListPage {
                instances: page
                    .instances
                    .into_iter()
                    .map(|row| {
                        Ok::<_, anyhow::Error>(atman_proto::responses::FlowListEntry {
                            historical: row.historical,
                            flow: address(&row.address),
                            map: row.state.as_ref().map(|state| {
                                atman_proto::responses::FlowMapNode {
                                    parent: row.parent.as_ref().map(address),
                                    phase: atman_proto::execution::FlowExecutionPhase::observe(
                                        state.state(),
                                        row.loaded,
                                    ),
                                    paused: !state.pauses().is_empty(),
                                }
                            }),
                            entry: row.entry,
                            execution: row.state.as_ref().map(execution),
                            unavailable: row.unavailable,
                            loaded: row.loaded,
                            trailing_bytes: row.trailing_bytes,
                            archived: row.archived,
                            activity: row.activity.map(serde_json::to_value).transpose()?,
                        })
                    })
                    .collect::<Result<Vec<_>>>()?,
                next: page.next.map(|id| id.0.0),
                total: page.total,
                catalog: events::cursor(&page.catalog),
                default_flow: page.default_flow.map(|id| id.0.0),
            };
            Ok(serde_json::to_value(response)?)
        }
        Request::Select(request) => {
            let flow = core_address(request.flow);
            let session = service.session(flow.session_id.0)?;
            session
                .select_default(session.snapshot().await?.cursor, flow.instance_id)
                .await?;
            describe_session(&session).await
        }
        Request::Get(request) => {
            let flow = core_address(request.flow);
            let worker = service.host.flow(&flow).await?;
            let view = worker.status().await?;
            let scheduler = service
                .session(flow.session_id.0)?
                .scheduling_status(flow.instance_id.clone())
                .await?;
            let scheduler = scheduler.map(|status| scheduling(&status.borrow()));
            let close_error = worker.subscribe_close_error().borrow().clone();
            Ok(
                json!({"flow": address(&flow), "history_head": view.history_head.as_ref().map(wire::head), "execution": execution(&view.execution), "goal": view.goal, "last_completion": view.completion, "cursor": view.cursor, "scheduler": scheduler, "close_error": close_error}),
            )
        }
        Request::Control(request) => {
            let request = controls::operator_control(request, service.control_operator);
            let worker = service.host.flow(&request.target).await?;
            controls::apply_control(&worker, request, |_| Ok(())).await
        }
    }
}

fn decode<T: DeserializeOwned>(params: Value) -> Result<T, JsonRpcError> {
    serde_json::from_value(params).map_err(|error| JsonRpcError::invalid_params(error.to_string()))
}

fn validate_working_directory(request: &mut LaunchFlowRequest) -> Result<(), JsonRpcError> {
    let Some(value) = request.working_directory.as_mut() else {
        return Ok(());
    };
    let path = Path::new(value);
    if !path.is_absolute() {
        return Err(JsonRpcError::invalid_params(
            "working_directory must be an absolute existing directory",
        ));
    }
    let canonical = path.canonicalize().map_err(|error| {
        JsonRpcError::invalid_params(format!("working_directory is unavailable: {error}"))
    })?;
    if !canonical.is_dir() {
        return Err(JsonRpcError::invalid_params(
            "working_directory must be an existing directory",
        ));
    }
    *value = canonical
        .to_str()
        .ok_or_else(|| JsonRpcError::invalid_params("working_directory must be valid UTF-8"))?
        .to_owned();
    Ok(())
}

pub(crate) async fn select_device_default(
    state: &DaemonState,
    request: FlowRequest,
    forwarded: bool,
    authorize: impl FnOnce() -> std::io::Result<()> + Send + 'static,
) -> Result<Value> {
    let service = service(state);
    let _operation = service.host.retain_host_operation()?;
    let flow = core_address(request.flow);
    let session = match service.session(flow.session_id.0) {
        Ok(session) => session,
        Err(error) if forwarded => return Err(error),
        Err(_) => {
            service
                .host
                .open_session(state.data_dir(), flow.session_id.0)
                .await?
        }
    };
    let _owner = session.retain_operation().await?;
    session
        .select_default_authorized(
            session.snapshot().await?.cursor,
            flow.instance_id,
            authorize,
        )
        .await?;
    describe_session_view(&session, false).await
}

async fn describe_session(session: &SessionHandle) -> Result<Value> {
    describe_session_view(session, true).await
}

async fn describe_session_view(
    session: &SessionHandle,
    include_project_root: bool,
) -> Result<Value> {
    let snapshot = session.snapshot().await?;
    Ok(serde_json::to_value(atman_proto::responses::SessionView {
        session_id: atman_proto::SessionId(session.id()),
        title: snapshot.catalog.title,
        project_root: snapshot
            .catalog
            .project
            .as_ref()
            .filter(|_| include_project_root)
            .map(|project| {
                project
                    .root()
                    .to_str()
                    .map(str::to_owned)
                    .context("project root is not valid UTF-8")
            })
            .transpose()?,
        default_flow: snapshot.catalog.default_flow.map(|flow| flow.0.0),
        flow_count: snapshot.catalog.flows.len(),
        catalog: events::cursor(&snapshot.cursor),
    })?)
}

pub(crate) fn core_address(address: FlowAddress) -> FlowRef {
    FlowRef {
        session_id: address.session_id.0.into(),
        instance_id: FlowInstanceId(address.instance_id.into()),
    }
}

fn address(flow: &FlowRef) -> FlowAddress {
    FlowAddress {
        session_id: atman_proto::SessionId(flow.session_id.0),
        instance_id: flow.instance_id.0.0,
    }
}

fn execution(state: &atman_rt::FlowInstance<atman_runtime::event::AtmanUuid>) -> Value {
    json!({"revision": state.revision(), "state": state.state(), "pause_count": state.pauses().len(), "pause_keys": state.pauses(), "can_start_turn": state.can_start_turn()})
}

fn scheduling(
    status: &atman_runtime::flow_runtime::scheduler::SchedulingStatus,
) -> atman_proto::responses::SchedulingView {
    use atman_runtime::flow_runtime::scheduler::SchedulingStatus;
    match status {
        SchedulingStatus::Running => atman_proto::responses::SchedulingView::Running,
        SchedulingStatus::Stopped => atman_proto::responses::SchedulingView::Stopped,
        SchedulingStatus::Failed(error) => atman_proto::responses::SchedulingView::Failed {
            error: error.clone(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn launch_request(working_directory: Option<String>) -> LaunchFlowRequest {
        LaunchFlowRequest {
            flow: FlowAddress {
                session_id: atman_proto::SessionId(Uuid::now_v7()),
                instance_id: Uuid::now_v7(),
            },
            request_id: Uuid::now_v7(),
            expected_catalog_sequence: 0,
            path: "/tmp/entry.atman".into(),
            entry: "main".into(),
            working_directory,
            start: FlowStart::Waiting,
            initial_goal: None,
            arguments: BTreeMap::new(),
            invocation: BTreeMap::new(),
            user: None,
        }
    }

    #[test]
    fn launch_working_directory_is_canonicalized_and_must_be_a_directory() {
        let root = tempfile::tempdir().unwrap();
        let nested = root.path().join("nested");
        std::fs::create_dir(&nested).unwrap();
        let alias = nested.join("..").join("nested");
        let mut request = launch_request(Some(alias.to_string_lossy().into_owned()));
        validate_working_directory(&mut request).unwrap();
        assert_eq!(
            request.working_directory.as_deref(),
            Some(nested.canonicalize().unwrap().to_str().unwrap())
        );

        let mut request = launch_request(Some(
            root.path().join("missing").to_string_lossy().into_owned(),
        ));
        assert!(validate_working_directory(&mut request).is_err());

        let file = root.path().join("file");
        std::fs::write(&file, b"entry").unwrap();
        let mut request = launch_request(Some(file.to_string_lossy().into_owned()));
        assert!(validate_working_directory(&mut request).is_err());
    }
}
