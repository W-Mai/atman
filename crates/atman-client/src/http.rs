//! Authenticated HTTP transport; write failures retain an unknown outcome for the caller.

use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use atman_proto::{
    JsonRpcRequest, JsonRpcResponse,
    approvals::{
        ApplyFlowApprovalRequest, FlowApprovalOperation, FlowApprovalOperationResponse,
        FlowApprovalQueueResponse, ReadFlowApprovalQueueRequest,
    },
    capabilities::{CapabilitiesRequest, CapabilitiesResponse},
    client::{CapabilitySet, decode_response},
    composer::{
        ComposerPreferenceResponse, ComposerPreferenceStatusRequest, FlowComposerRequest,
        FlowComposerResponse, FlowPromptSuggestionRequest, FlowPromptSuggestionResponse,
        ImagePathCompletions, ImagePathQuery, SetComposerPreferenceRequest,
    },
    conversation::{
        ConversationUsageLocator, ReadConversationRequest, ReadConversationResponse,
        ReadConversationUsageRequest, ReadConversationWorkflowGraphResponse,
        ReadConversationWorkflowRequest, ReadConversationWorkflowResponse,
    },
    directories::{
        CancelWatcherRequest, CancelWatcherResponse, FlowWatchersPage, HostLinksPage,
        HostWatchDirectoryPage, LinksPage, ReadFlowWatchers, ReadHostLinks, ReadHostWatchDirectory,
        ReadLinks, ReadWatchDirectory, SaveWatcherRequest, SaveWatcherResponse, WatchDirectoryPage,
    },
    flows::{
        BootstrapSessionRequest, ControlFlowBatchRequest, ControlFlowRequest,
        ControlFlowStatusRequest, CreateSessionRequest, FlowRequest, InputStatusRequest,
        InvokeFlowRequest, ListFlowsRequest, ManagementProfileView, ManagementRequest,
        NewSessionFlowRequest, OpenManagementResponse, ReadFlowEventsRequest,
        SelectManagementRequest, SelectManagementResponse, SessionRequest, SubmitFlowRequest,
    },
    history::{
        CreateForkRequest, ForkOperationResponse, ForkProgress, ForkSourceReviewRequest,
        ForkSourceReviewResponse, ForkStatusRequest,
    },
    hosts::{
        EditHostModelDefinitionsRequest, GENERATION_HEADER, HostDescription,
        HostModelDefinitionReceipt, HostSettingsPage, HostSettingsSection, ReadHostSettingsRequest,
    },
    inbox::{
        EditFlowInboxRequest, EditFlowInboxResponse, InboxHistoryView, ReadFlowInboxRequest,
        ReadFlowInboxResponse, ReadInboxHistory,
    },
    interactions::{
        FlowInteractionOperation, FlowInteractionReplyResponse, ReadFlowInteractionsRequest,
        ReadFlowInteractionsResponse, ReplyFlowInteractionRequest,
    },
    knowledge::{
        EditKnowledgeRequest, FlowKnowledgePage, FlowKnowledgeRequest, KnowledgeChange,
        KnowledgeOrganizationAction, KnowledgeOrganizationOutcome, KnowledgeOrganizationPage,
        KnowledgeOrganizationRequest, KnowledgeReceipt,
    },
    live::{ReadFlowDraftsRequest, ReadFlowDraftsResponse},
    mcp_browser::{
        BrowseMcpRequest, EditHostMcpRequest, HostMcpReceipt, McpBrowsePage, McpBrowseRows,
        McpBrowseTarget, McpConfigChange, McpConfigPage, McpConfigQuery, McpConfigTest,
        McpReloadReceipt, McpTestReceipt,
    },
    media_settings::{EditHostMediaRequest, HostMediaReceipt},
    methods::Method,
    overview::{
        FlowGoalEdit, FlowGoalPanel, FlowGoalPanelRequest, FlowOverviewResourcesResponse,
        FlowOverviewResponse, FlowWorkspaceDetails,
    },
    preview_artifact::{
        FlowPreviewBlockResponse, FlowPreviewInteractResponse, InteractFlowPreviewBlock,
        ReadFlowPreviewBlock,
    },
    projects::{
        EditProjectRequest, EditProjectResponse, EditSessionRequest, EditSessionResponse,
        ListWorkspaceFoldersRequest, ListWorkspaceRootsRequest, NameSessionRequest,
        OpenWorkspaceRequest, ProjectDirectoryEdit, ProjectDirectoryRows, ProjectDirectoryTarget,
        ReadProjectDirectoryRequest, ReadProjectDirectoryResponse, SetProjectPinnedRequest,
        SetProjectPinnedResponse, WorkspaceFolderResponse, WorkspaceOpenProgress,
        WorkspaceOpenResponse, WorkspaceOpenStatusRequest, WorkspaceRootsResponse,
    },
    providers::{EditHostProviderRequest, HostProviderReceipt},
    questions::{
        QuestionDiscardRequest, QuestionDiscardResponse, QuestionExecutionRequest,
        QuestionExecutionResponse, QuestionFollowupRequest, QuestionFollowupResponse,
        QuestionFollowupStatusRequest, QuestionFollowupStatusResponse,
        QuestionKeepInstalledRequest, QuestionKeepRequest, QuestionKeepResponse,
        QuestionKeepStatusRequest, QuestionModelCheckRequest, QuestionModelCheckResponse,
        QuestionModelOptionsRequest, QuestionModelOptionsResponse, QuestionPromptSuggestionRequest,
        QuestionPromptSuggestionResponse, QuestionRefreshRequest, QuestionRefreshResponse,
        QuestionStatusRequest, QuestionStatusResponse, QuestionStopRequest, QuestionStopResponse,
        QuestionTranscriptState, ReadQuestionObservationRequest, ReadQuestionObservationResponse,
        StartQuestionRequest, StartQuestionResponse,
    },
    responses::{
        ControlFlowResponse, FlowEventBatch, FlowEventPage, FlowListPage, HostSessionsPage,
        InputStatusResponse, InvokeFlowResponse, LaunchFlowResponse, ListSessionsRequest,
        ListSessionsResponse, ReadHostSessions, SessionView, SubmitFlowResponse,
    },
    settings::{PromptSuggestionSetting, ReadPromptSuggestionRequest},
    worktrees::{
        ChangeHostWorktree, ChangeWorktree, HostWorktreeChangeResponse, HostWorktreeDirectoryPage,
        HostWorktreeRegistryView, ReadHostWorktreeDirectory, ReadHostWorktreeRegistry,
        ReadWorktreeDirectory, ReadWorktreeRegistry, WorktreeChangeResponse, WorktreeDirectoryPage,
        WorktreeRegistryView,
    },
};
use atman_runtime::flow_store::inbox::DeliveryMode;
use eventsource_stream::Eventsource;
use futures::{StreamExt, TryStreamExt};
use serde::{Serialize, de::DeserializeOwned};
use tokio::sync::OnceCell;

use crate::{ClientError, EventSubscription, FlowObservation, Result, flow_identity, limit};

mod history;
mod terminals;

const RESPONSE_BYTES: usize = 16 * 1024 * 1024;

/// HTTP credentials stay in the Authorization header and are excluded from Debug output.
const DEFAULT_EVENT_IDLE_TIMEOUT: Duration = Duration::from_secs(45);
const ERROR_BODY_BYTES: usize = 512;

#[derive(Clone)]
pub struct HttpClient {
    client: reqwest::Client,
    rpc: Arc<reqwest::Url>,
    events: Arc<reqwest::Url>,
    token: Arc<str>,
    next_id: Arc<AtomicU64>,
    capabilities: Arc<OnceCell<CapabilitiesResponse>>,
    generation: Option<reqwest::header::HeaderValue>,
    event_idle_timeout: Duration,
}

impl HttpClient {
    pub fn new(endpoint: &str, token: impl Into<Arc<str>>) -> Result<Self> {
        let client = atman_runtime::tls::client_builder()
            .connect_timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Self::with_http_client(client, endpoint, token)
    }

    pub fn with_http_client(
        client: reqwest::Client,
        endpoint: &str,
        token: impl Into<Arc<str>>,
    ) -> Result<Self> {
        let mut base = reqwest::Url::parse(endpoint)
            .map_err(|_| ClientError::InvalidEndpoint("expected an absolute HTTP URL"))?;
        if !matches!(base.scheme(), "http" | "https") || base.host_str().is_none() {
            return Err(ClientError::InvalidEndpoint(
                "expected an absolute HTTP URL",
            ));
        }
        if !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err(ClientError::InvalidEndpoint(
                "credentials, queries and fragments must not appear in the endpoint",
            ));
        }
        if !base.path().ends_with('/') {
            base.set_path(&format!("{}/", base.path()));
        }
        let rpc = base
            .join("rpc")
            .map_err(|_| ClientError::InvalidEndpoint("invalid RPC URL"))?;
        let events = base
            .join("events")
            .map_err(|_| ClientError::InvalidEndpoint("invalid event URL"))?;
        Ok(Self {
            client,
            rpc: Arc::new(rpc),
            events: Arc::new(events),
            token: token.into(),
            next_id: Arc::new(AtomicU64::new(1)),
            capabilities: Arc::new(OnceCell::new()),
            generation: None,
            event_idle_timeout: DEFAULT_EVENT_IDLE_TIMEOUT,
        })
    }

    pub fn with_event_idle_timeout(mut self, timeout: Duration) -> Self {
        self.event_idle_timeout = timeout;
        self
    }

    pub async fn capabilities(&self, request: CapabilitiesRequest) -> Result<CapabilitiesResponse> {
        let response: CapabilitiesResponse = self.call(Method::Capabilities, &request).await?;
        CapabilitySet::new(response.clone()).require(&request)?;
        let _ = self.capabilities.set(response.clone());
        Ok(response)
    }

    /// Observe the authenticated endpoint and verify that its transport and body identify the same generation.
    pub async fn describe_host(&self) -> Result<HostDescription> {
        let (description, generation) = self
            .call_with_generation::<_, HostDescription>(Method::HostDescribe, &())
            .await?;
        if generation.as_ref().and_then(|value| value.to_str().ok())
            != Some(description.generation.as_str())
            || description.generation.is_empty()
            || description.runtime_generation.is_nil()
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(description)
    }

    /// Bind subsequent observations and commands to the authenticated transport generation.
    pub async fn bind_host(mut self) -> Result<(Self, HostDescription)> {
        let host = self.describe_host().await?;
        self.generation = Some(
            reqwest::header::HeaderValue::from_str(&host.generation)
                .map_err(|_| ClientError::ResponseSource)?,
        );
        self.capabilities = Arc::new(OnceCell::new());
        Ok((self, host))
    }

    pub fn host_generation(&self) -> Option<&str> {
        self.generation.as_ref()?.to_str().ok()
    }

    pub async fn approval_queue(
        &self,
        request: ReadFlowApprovalQueueRequest,
    ) -> Result<FlowApprovalQueueResponse> {
        flow_identity(&request.flow)?;
        let response = self.typed(Method::FlowApprovalQueue, &request).await?;
        let flow = match &response {
            FlowApprovalQueueResponse::Ready { flow, .. }
            | FlowApprovalQueueResponse::Unavailable { flow }
            | FlowApprovalQueueResponse::Capacity { flow } => flow,
        };
        if flow != &request.flow {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn apply_approval(
        &self,
        request: ApplyFlowApprovalRequest,
    ) -> Result<FlowApprovalOperationResponse> {
        flow_identity(&request.operation.flow)?;
        let response: FlowApprovalOperationResponse =
            self.typed(Method::FlowApprovalApply, &request).await?;
        if response.operation.flow != request.operation.flow
            || response.operation.operation_id != request.operation.operation_id
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn approval_status(
        &self,
        operation: FlowApprovalOperation,
    ) -> Result<FlowApprovalOperationResponse> {
        flow_identity(&operation.flow)?;
        let response: FlowApprovalOperationResponse =
            self.typed(Method::FlowApprovalStatus, &operation).await?;
        if response.operation.flow != operation.flow
            || response.operation.operation_id != operation.operation_id
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn management_profile(&self) -> Result<ManagementProfileView> {
        let response: ManagementProfileView = self
            .typed(Method::ManagementGet, &ManagementRequest::default())
            .await?;
        if response.profile.profile_id.is_nil()
            || response.profile.cursor.journal_id != response.profile.profile_id
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn open_management(&self) -> Result<OpenManagementResponse> {
        let response: OpenManagementResponse = self
            .typed(Method::ManagementOpen, &ManagementRequest::default())
            .await?;
        if response.profile.profile_id.is_nil()
            || response.profile.cursor.journal_id != response.profile.profile_id
            || response.session.session_id.0.is_nil()
            || response.session.catalog.journal_id != response.session.session_id.0
            || response
                .profile
                .management
                .as_ref()
                .is_none_or(|binding| binding.session.id != response.session.session_id)
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn select_management(
        &self,
        request: SelectManagementRequest,
    ) -> Result<SelectManagementResponse> {
        let response: SelectManagementResponse =
            self.typed(Method::ManagementSelect, &request).await?;
        let profile = &response.current.profile;
        if response.receipt.journal_id != request.expected.journal_id
            || profile.profile_id != request.expected.journal_id
            || profile.cursor.journal_id != profile.profile_id
            || profile.cursor.sequence < response.receipt.sequence
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn host_settings(
        &self,
        request: ReadHostSettingsRequest,
    ) -> Result<HostSettingsPage> {
        let response = self.typed(Method::HostSettings, &request).await?;
        let (section, query, offset, len) = match &response {
            HostSettingsPage::Providers { catalog } => (
                HostSettingsSection::Providers,
                &catalog.query,
                catalog.offset,
                catalog.rows.len(),
            ),
            HostSettingsPage::Models { catalog } => (
                HostSettingsSection::Models,
                &catalog.query,
                catalog.offset,
                catalog.rows.len(),
            ),
            HostSettingsPage::Aliases { catalog } => (
                HostSettingsSection::Aliases,
                &catalog.query,
                catalog.offset,
                catalog.rows.len(),
            ),
            HostSettingsPage::Mcp { catalog } => (
                HostSettingsSection::Mcp,
                &catalog.query,
                catalog.offset,
                catalog.rows.len(),
            ),
            HostSettingsPage::Media { .. } => (
                HostSettingsSection::Media,
                &request.query,
                request.offset,
                0,
            ),
        };
        if section != request.section
            || query != &request.query
            || offset != request.offset
            || len > 48
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn edit_host_model_definitions(
        &self,
        request: EditHostModelDefinitionsRequest,
    ) -> Result<HostModelDefinitionReceipt> {
        let receipt: HostModelDefinitionReceipt = self
            .typed(Method::HostModelDefinitionsEdit, &request)
            .await?;
        if receipt.scope != request.scope || receipt.observed_revision != request.revision {
            return Err(ClientError::ResponseSource);
        }
        Ok(receipt)
    }

    pub async fn project_directory(
        &self,
        request: ReadProjectDirectoryRequest,
    ) -> Result<ReadProjectDirectoryResponse> {
        let page_limit = limit(request.limit.unwrap_or(50) as usize, 50)?;
        let result = self.typed(Method::ProjectDirectory, &request).await?;
        if let ReadProjectDirectoryResponse::Ready { page } = &result {
            let count = match (&request.target, &page.rows) {
                (ProjectDirectoryTarget::Projects, ProjectDirectoryRows::Projects { projects }) => {
                    projects.len()
                }
                (
                    ProjectDirectoryTarget::Sessions {
                        project_root: expected,
                    },
                    ProjectDirectoryRows::Sessions {
                        project_root,
                        sessions,
                    },
                ) if expected == project_root => sessions.len(),
                _ => return Err(ClientError::ResponseSource),
            };
            if count > page_limit.get() || page.sort != request.sort {
                return Err(ClientError::ResponseSource);
            }
        }
        Ok(result)
    }

    pub async fn workspace_roots(&self) -> Result<WorkspaceRootsResponse> {
        self.typed(
            Method::ProjectWorkspaceRoots,
            &ListWorkspaceRootsRequest::default(),
        )
        .await
    }

    pub async fn path_completions(&self, request: &ImagePathQuery) -> Result<ImagePathCompletions> {
        flow_identity(&request.flow)?;
        let result = self.typed(Method::FlowPathCompletions, request).await;
        let response: ImagePathCompletions = match result {
            Err(ClientError::Capability(_)) => self.typed(Method::FlowImagePaths, request).await?,
            result => result?,
        };
        if response.flow != request.flow
            || response.prefix != request.prefix
            || response.entries.len() > 32
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn workspace_folders(
        &self,
        request: &ListWorkspaceFoldersRequest,
    ) -> Result<WorkspaceFolderResponse> {
        let page_limit = limit(request.limit.unwrap_or(50) as usize, 50)?;
        let response = self.typed(Method::ProjectWorkspaceFolders, request).await?;
        if let WorkspaceFolderResponse::Ready { page } = &response
            && (page.root_id != request.root_id
                || page.components != request.components
                || page.selection.is_nil()
                || page.folders.len() > page_limit.get())
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn open_workspace(
        &self,
        request: &OpenWorkspaceRequest,
    ) -> Result<WorkspaceOpenResponse> {
        let response = self.typed(Method::ProjectOpenWorkspace, request).await?;
        verify_workspace_open(request.operation_id, response)
    }

    pub async fn workspace_open_status(
        &self,
        operation_id: uuid::Uuid,
    ) -> Result<WorkspaceOpenResponse> {
        let response = self
            .typed(
                Method::ProjectWorkspaceOpenStatus,
                &WorkspaceOpenStatusRequest { operation_id },
            )
            .await?;
        verify_workspace_open(operation_id, response)
    }

    pub async fn set_project_pinned(
        &self,
        request: &SetProjectPinnedRequest,
    ) -> Result<SetProjectPinnedResponse> {
        let response: SetProjectPinnedResponse =
            self.typed(Method::ProjectSetPinned, request).await?;
        if response.project.fingerprint != request.fingerprint
            || response.project.pinned != request.pinned
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn edit_project(&self, request: &EditProjectRequest) -> Result<EditProjectResponse> {
        let response: EditProjectResponse = self.typed(Method::ProjectEdit, request).await?;
        if response.fingerprint != request.fingerprint
            || match (&request.change, &response.project) {
                (ProjectDirectoryEdit::Delete, None) => false,
                (ProjectDirectoryEdit::SetArchived { archived }, Some(record)) => {
                    record.fingerprint != request.fingerprint || record.archived != *archived
                }
                _ => true,
            }
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn conversation(
        &self,
        request: ReadConversationRequest,
    ) -> Result<ReadConversationResponse> {
        flow_identity(&request.flow)?;
        limit(request.limit as usize, 32)?;
        let response = self.typed(Method::FlowConversation, &request).await?;
        let valid = match &response {
            ReadConversationResponse::Ready { page } => {
                page.flow == request.flow
                    && page.source.flow == request.flow
                    && page.source.cursor.journal_id == request.flow.instance_id
                    && page.source.branch == page.head.branch
                    && page.items.len() <= request.limit as usize
                    && request.before.as_ref().is_none_or(|before| {
                        page.head == before.head
                            && page.source.branch == before.source.branch
                            && (page.source.cursor == before.source.cursor
                                || page.source.cursor.sequence > before.source.cursor.sequence)
                    })
            }
            ReadConversationResponse::Capacity { flow, .. } => flow == &request.flow,
        };
        if !valid {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn question_status(
        &self,
        request: &QuestionStatusRequest,
    ) -> Result<QuestionStatusResponse> {
        flow_identity(&request.identity.source)?;
        let response: QuestionStatusResponse = self.typed(Method::QuestionStatus, request).await?;
        if response.identity != request.identity
            || request.owner_generation.is_some_and(|expected| {
                response
                    .owner_generation
                    .is_some_and(|observed| observed != expected)
            })
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn start_question(
        &self,
        request: &StartQuestionRequest,
    ) -> Result<StartQuestionResponse> {
        flow_identity(&request.identity.source)?;
        let mut compatible;
        let request = if self
            .omit_image_offsets(Method::QuestionStart, &request.user)
            .await?
        {
            compatible = request.clone();
            compatible.user.image_offsets.clear();
            &compatible
        } else {
            request
        };
        let response: StartQuestionResponse = self.typed(Method::QuestionStart, request).await?;
        let receipt = &response.receipt;
        if response.identity != request.identity
            || response.owner_generation != request.owner_generation
            || receipt.source.flow != request.identity.source
            || receipt.launch.host_generation != receipt.accepted.host_generation
            || receipt.launch.flow_id != receipt.accepted.flow_id
            || receipt.launch.sequence > receipt.accepted.sequence
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn observe_question(
        &self,
        request: &ReadQuestionObservationRequest,
    ) -> Result<ReadQuestionObservationResponse> {
        flow_identity(&request.page.identity.source)?;
        let response: ReadQuestionObservationResponse =
            self.typed(Method::QuestionObserve, request).await?;
        let page = &response.page;
        if page.identity != request.page.identity
            || page.owner_generation != request.page.owner_generation
            || page.host_generation != request.page.host_generation
        {
            return Err(ClientError::ResponseSource);
        }
        if let QuestionTranscriptState::Ready { batches, next, .. } = &page.transcript
            && (batches.len() > request.page.limit as usize
                || batches
                    .iter()
                    .any(|batch| batch.receipt.host_generation != page.host_generation)
                || next
                    .as_ref()
                    .is_some_and(|next| next.host_generation != page.host_generation))
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn followup_question(
        &self,
        request: &QuestionFollowupRequest,
    ) -> Result<QuestionFollowupResponse> {
        flow_identity(&request.question.identity.source)?;
        let mut compatible;
        let request = if self
            .omit_image_offsets(Method::QuestionFollowup, &request.user)
            .await?
        {
            compatible = request.clone();
            compatible.user.image_offsets.clear();
            &compatible
        } else {
            request
        };
        let response: QuestionFollowupResponse =
            self.typed(Method::QuestionFollowup, request).await?;
        if response.question != request.question
            || response.followup_request_id != request.followup_request_id
            || response.accepted.flow_id != request.observed.flow_id
            || response.accepted.host_generation != request.observed.host_generation
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn question_followup_status(
        &self,
        request: &QuestionFollowupStatusRequest,
    ) -> Result<QuestionFollowupStatusResponse> {
        flow_identity(&request.question.identity.source)?;
        let response: QuestionFollowupStatusResponse =
            self.typed(Method::QuestionFollowupStatus, request).await?;
        if response.question != request.question
            || response.followup_request_id != request.followup_request_id
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn question_execution(
        &self,
        request: &QuestionExecutionRequest,
    ) -> Result<QuestionExecutionResponse> {
        flow_identity(&request.question.identity.source)?;
        let response: QuestionExecutionResponse =
            self.typed(Method::QuestionExecution, request).await?;
        if response.question != request.question
            || response.stop_request_id != request.stop_request_id
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn stop_question(
        &self,
        request: &QuestionStopRequest,
    ) -> Result<QuestionStopResponse> {
        flow_identity(&request.question.identity.source)?;
        let response: QuestionStopResponse = self.typed(Method::QuestionStop, request).await?;
        if response.question != request.question
            || response.stop_request_id != request.stop_request_id
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn discard_question(
        &self,
        request: &QuestionDiscardRequest,
    ) -> Result<QuestionDiscardResponse> {
        flow_identity(&request.question.identity.source)?;
        let response: QuestionDiscardResponse =
            self.typed(Method::QuestionDiscard, request).await?;
        if response.question != request.question
            || response.discard_request_id != request.discard_request_id
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn keep_question(
        &self,
        request: &QuestionKeepRequest,
    ) -> Result<QuestionKeepResponse> {
        flow_identity(&request.question.identity.source)?;
        let response: QuestionKeepResponse = self.typed(Method::QuestionKeep, request).await?;
        if response.question != request.question
            || response.keep_request_id != request.keep_request_id
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn question_keep_status(
        &self,
        request: &QuestionKeepStatusRequest,
    ) -> Result<QuestionKeepResponse> {
        flow_identity(&request.question.identity.source)?;
        let response: QuestionKeepResponse =
            self.typed(Method::QuestionKeepStatus, request).await?;
        if response.question != request.question
            || response.keep_request_id != request.keep_request_id
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn question_keep_installed(
        &self,
        request: &QuestionKeepInstalledRequest,
    ) -> Result<QuestionKeepResponse> {
        flow_identity(&request.question.identity.source)?;
        let response: QuestionKeepResponse =
            self.typed(Method::QuestionKeepInstalled, request).await?;
        if response.question != request.question
            || response.keep_request_id != request.keep_request_id
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn refresh_question(
        &self,
        request: &QuestionRefreshRequest,
    ) -> Result<QuestionRefreshResponse> {
        flow_identity(&request.question.identity.source)?;
        let response: QuestionRefreshResponse =
            self.typed(Method::QuestionRefresh, request).await?;
        if response.question != request.question
            || response.refresh_request_id != request.refresh_request_id
            || response.receipt.source.flow != request.question.identity.source
            || response.receipt.applied.flow_id != request.expected.flow_id
            || response.receipt.applied.host_generation != request.expected.host_generation
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn question_model_check(
        &self,
        request: &QuestionModelCheckRequest,
    ) -> Result<QuestionModelCheckResponse> {
        flow_identity(&request.question.identity.source)?;
        let response: QuestionModelCheckResponse =
            self.typed(Method::QuestionModelCheck, request).await?;
        if response.question != request.question || response.checked != request.expected {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn question_model_options(
        &self,
        request: &QuestionModelOptionsRequest,
    ) -> Result<QuestionModelOptionsResponse> {
        flow_identity(&request.flow)?;
        let response: QuestionModelOptionsResponse =
            self.typed(Method::QuestionModelOptions, request).await?;
        if response.flow != request.flow || response.question != request.question {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn question_prompt_suggestion(
        &self,
        request: &QuestionPromptSuggestionRequest,
    ) -> Result<QuestionPromptSuggestionResponse> {
        flow_identity(&request.question.identity.source)?;
        let response: QuestionPromptSuggestionResponse = self
            .typed(Method::QuestionPromptSuggestion, request)
            .await?;
        if response.question != request.question || response.observed != request.observed {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn conversation_artifact(
        &self,
        request: &atman_proto::conversation::ReadConversationArtifactRequest,
    ) -> Result<atman_proto::conversation::ReadConversationArtifactResponse> {
        use atman_proto::conversation::ReadConversationArtifactResponse as Reply;
        flow_identity(&request.locator.source.flow)?;
        let reply = self
            .typed(Method::FlowConversationArtifact, request)
            .await?;
        let valid = match &reply {
            Reply::Ready {
                locator,
                content,
                offset,
                next_offset,
                total_bytes,
                has_more,
            } => {
                **locator == request.locator
                    && *offset == request.offset
                    && offset.checked_add(content.len()) == Some(*next_offset)
                    && content.len() <= request.limit as usize
                    && *next_offset <= *total_bytes
                    && *has_more == (*next_offset < *total_bytes)
                    && (!*has_more || *next_offset > *offset)
            }
            Reply::Verifying {
                locator,
                verified_bytes,
                total_bytes,
            } => **locator == request.locator && verified_bytes <= total_bytes,
            _ => true,
        };
        valid.then_some(reply).ok_or(ClientError::ResponseSource)
    }

    pub async fn recorded_message(
        &self,
        request: &atman_proto::conversation::ReadRecordedMessageRequest,
    ) -> Result<atman_proto::conversation::ReadConversationMessageResponse> {
        use atman_proto::conversation::ReadConversationMessageResponse as Reply;
        flow_identity(&request.locator.source.flow)?;
        let reply = self.typed(Method::FlowRecordedMessage, request).await?;
        if let Reply::Ready {
            locator, position, ..
        } = &reply
            && (**locator != request.locator || position.part != request.position.part)
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(reply)
    }

    pub async fn conversation_diff(
        &self,
        request: &atman_proto::conversation::ReadConversationDiffRequest,
    ) -> Result<atman_proto::conversation::ReadConversationDiffResponse> {
        use atman_proto::conversation::ReadConversationDiffResponse as Reply;
        flow_identity(&request.locator.source.flow)?;
        let reply = self.typed(Method::FlowConversationDiff, request).await?;
        if let Reply::Ready {
            locator,
            offset,
            next_offset,
            total_lines,
            lines,
        } = &reply
            && (**locator != request.locator
                || *offset != request.offset
                || lines.len() > request.limit as usize
                || offset.checked_add(lines.len()) != Some(*next_offset)
                || next_offset > total_lines
                || (next_offset < total_lines && lines.is_empty()))
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(reply)
    }

    pub async fn conversation_log(
        &self,
        request: &atman_proto::conversation::ReadConversationLogRequest,
    ) -> Result<atman_proto::conversation::ReadConversationLogResponse> {
        use atman_proto::conversation::ReadConversationLogResponse as Reply;
        flow_identity(&request.locator.source.flow)?;
        let reply = self.typed(Method::FlowConversationLog, request).await?;
        let valid = match &reply {
            Reply::Ready {
                locator,
                content,
                offset,
                next_offset,
                total_bytes,
                has_more,
            } => {
                **locator == request.locator
                    && *offset == request.offset
                    && offset.checked_add(content.len()) == Some(*next_offset)
                    && content.len() <= request.limit as usize
                    && next_offset <= total_bytes
                    && *has_more == (next_offset < total_bytes)
                    && (!*has_more || !content.is_empty())
            }
            Reply::Verifying {
                locator,
                verified_bytes,
                total_bytes,
            } => **locator == request.locator && verified_bytes <= total_bytes,
            _ => true,
        };
        valid.then_some(reply).ok_or(ClientError::ResponseSource)
    }

    pub async fn drafts(&self, request: ReadFlowDraftsRequest) -> Result<ReadFlowDraftsResponse> {
        flow_identity(&request.flow)?;
        let response = self.typed(Method::FlowDrafts, &request).await?;
        let valid = match &response {
            ReadFlowDraftsResponse::Ready { snapshot } => {
                snapshot.flow == request.flow
                    && snapshot.head == request.head
                    && snapshot.after.journal_id == request.flow.instance_id
                    && !snapshot.host_generation.is_nil()
                    && !snapshot.worker_incarnation.is_nil()
            }
            ReadFlowDraftsResponse::Unchanged { flow, head, known } => {
                flow == &request.flow
                    && head == &request.head
                    && request.known.as_ref() == Some(known)
            }
            ReadFlowDraftsResponse::HistoryChanged { flow, head } => {
                flow == &request.flow && head != &request.head
            }
            ReadFlowDraftsResponse::Unavailable { flow } => flow == &request.flow,
        };
        if !valid {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn workflow_outline(
        &self,
        request: &ReadConversationWorkflowRequest,
    ) -> Result<ReadConversationWorkflowResponse> {
        flow_identity(&request.locator.source.flow)?;
        let response = self
            .typed(Method::FlowConversationWorkflow, request)
            .await?;
        if let ReadConversationWorkflowResponse::Ready {
            locator,
            offset,
            total,
            rows,
            inspector,
            ..
        } = &response
            && (locator.as_ref() != &request.locator
                || *offset != request.offset
                || rows.len() > 96
                || offset
                    .checked_add(rows.len())
                    .is_none_or(|end| end > *total)
                || inspector
                    .as_ref()
                    .is_some_and(|details| request.inspect.as_ref() != Some(&details.node.id)))
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn workflow_graph(
        &self,
        locator: ConversationUsageLocator,
    ) -> Result<ReadConversationWorkflowGraphResponse> {
        flow_identity(&locator.source.flow)?;
        let request = ReadConversationUsageRequest { locator };
        let response = self
            .typed(Method::FlowConversationWorkflowGraph, &request)
            .await?;
        if let ReadConversationWorkflowGraphResponse::Ready { locator, .. } = &response
            && locator.as_ref() != &request.locator
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn submit(&self, request: SubmitFlowRequest) -> Result<SubmitFlowResponse> {
        self.submit_with_delivery(request, DeliveryMode::NextTurn)
            .await
    }

    pub async fn submit_with_delivery(
        &self,
        mut request: SubmitFlowRequest,
        delivery: DeliveryMode,
    ) -> Result<SubmitFlowResponse> {
        flow_identity(&request.flow)?;
        if request.request_id.is_nil() {
            return Err(ClientError::InvalidRequest(
                "request identity must not be nil",
            ));
        }
        let method = match delivery {
            DeliveryMode::NextTurn => Method::FlowSubmit,
            DeliveryMode::AtBoundary => Method::FlowNudge,
            DeliveryMode::CourseCorrect => Method::FlowCourseCorrect,
            DeliveryMode::Redirect => Method::FlowRedirect,
        };
        if self.omit_image_offsets(method, &request.user).await? {
            request.user.image_offsets.clear();
        }
        let response: SubmitFlowResponse = self.typed(method, &request).await?;
        if response.flow != request.flow
            || response.request_id != request.request_id
            || response.acceptance.receipt.journal_id != request.flow.instance_id
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn preview_block(
        &self,
        request: ReadFlowPreviewBlock,
    ) -> Result<FlowPreviewBlockResponse> {
        flow_identity(&request.flow)?;
        let response: FlowPreviewBlockResponse =
            self.typed(Method::FlowPreviewBlock, &request).await?;
        if response.flow != request.flow
            || response.project_id != request.project_id
            || response.topic_id != request.topic_id
            || response.block.id != request.block_id
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn preview_interact(
        &self,
        request: InteractFlowPreviewBlock,
    ) -> Result<FlowPreviewInteractResponse> {
        flow_identity(&request.flow)?;
        if request.request_id.is_nil() {
            return Err(ClientError::InvalidRequest(
                "request identity must not be nil",
            ));
        }
        let response: FlowPreviewInteractResponse =
            self.typed(Method::FlowPreviewInteract, &request).await?;
        if response.flow != request.flow || response.request_id != request.request_id {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn interactions(
        &self,
        request: ReadFlowInteractionsRequest,
    ) -> Result<ReadFlowInteractionsResponse> {
        flow_identity(&request.flow)?;
        let response = self.typed(Method::FlowInteractions, &request).await?;
        let valid = match &response {
            ReadFlowInteractionsResponse::Ready {
                flow,
                head,
                host_generation,
                ..
            } => *flow == request.flow && *head == request.head && !host_generation.is_empty(),
            ReadFlowInteractionsResponse::Unavailable { flow, head } => {
                *flow == request.flow && *head == request.head
            }
            ReadFlowInteractionsResponse::SourceChanged { flow, .. } => *flow == request.flow,
        };
        if !valid {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn reply_interaction(
        &self,
        request: ReplyFlowInteractionRequest,
    ) -> Result<FlowInteractionReplyResponse> {
        flow_identity(&request.operation.flow)?;
        let result: FlowInteractionReplyResponse =
            self.typed(Method::FlowInteractionReply, &request).await?;
        if result.operation != request.operation {
            return Err(ClientError::ResponseSource);
        }
        Ok(result)
    }

    pub async fn interaction_status(
        &self,
        operation: &FlowInteractionOperation,
    ) -> Result<FlowInteractionReplyResponse> {
        flow_identity(&operation.flow)?;
        let result: FlowInteractionReplyResponse =
            self.typed(Method::FlowInteractionStatus, operation).await?;
        if &result.operation != operation {
            return Err(ClientError::ResponseSource);
        }
        Ok(result)
    }

    pub async fn overview_resources(
        &self,
        request: FlowRequest,
    ) -> Result<FlowOverviewResourcesResponse> {
        flow_identity(&request.flow)?;
        let response: FlowOverviewResourcesResponse =
            self.typed(Method::FlowOverviewResources, &request).await?;
        if response.flow != request.flow {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn browse_mcp(&self, request: &BrowseMcpRequest) -> Result<McpBrowsePage> {
        flow_identity(&request.flow)?;
        let page: McpBrowsePage = self.typed(Method::FlowMcpBrowse, request).await?;
        let count = match (&request.target, &page.rows) {
            (McpBrowseTarget::Servers, McpBrowseRows::Servers { servers }) => servers.len(),
            (McpBrowseTarget::Entries { .. }, McpBrowseRows::Entries { entries }) => entries.len(),
            _ => return Err(ClientError::ResponseSource),
        };
        if page.flow != request.flow
            || page.target != request.target
            || page.offset != request.offset
            || page.query != request.query
            || count != page.total.saturating_sub(page.offset).min(48)
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(page)
    }

    pub async fn mcp_config(&self, request: &McpConfigQuery) -> Result<McpConfigPage> {
        flow_identity(&request.flow)?;
        let page: McpConfigPage = self.typed(Method::FlowMcpConfig, request).await?;
        let catalog = &page.catalog;
        if page.flow != request.flow
            || catalog.offset != request.offset
            || catalog.query != request.query
            || catalog.rows.len() != catalog.total.saturating_sub(catalog.offset).min(48)
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(page)
    }

    pub async fn test_mcp(&self, request: &McpConfigTest) -> Result<McpTestReceipt> {
        flow_identity(&request.flow)?;
        let response: McpTestReceipt = self.typed(Method::FlowMcpTest, request).await?;
        if response.flow != request.flow
            || response.scope != request.scope
            || response.name != request.name
            || response.revision != request.revision
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn reload_mcp(&self, request: &FlowRequest) -> Result<()> {
        flow_identity(&request.flow)?;
        let response: McpReloadReceipt = self.typed(Method::FlowMcpReload, request).await?;
        if response.flow != request.flow {
            return Err(ClientError::ResponseSource);
        }
        Ok(())
    }

    pub async fn knowledge(&self, request: &FlowKnowledgeRequest) -> Result<FlowKnowledgePage> {
        flow_identity(&request.flow)?;
        let page: FlowKnowledgePage = self.typed(Method::FlowKnowledge, request).await?;
        if page.flow != request.flow
            || page.section != request.section
            || page.query != request.query
            || page.offset != request.offset
            || page.selected != request.selected
            || page.rows.len() != page.total.saturating_sub(page.offset).min(48)
            || page.history.as_ref().is_some_and(|history| {
                Some(history.offset) != request.history_offset || history.entries.len() > 8
            })
            || page.confession.as_ref().is_some_and(|confession| {
                request.selected.as_deref() != Some(&confession.id.to_string())
            })
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(page)
    }

    pub async fn edit_knowledge(&self, request: &EditKnowledgeRequest) -> Result<KnowledgeReceipt> {
        flow_identity(&request.flow)?;
        let response: KnowledgeReceipt = self.typed(Method::FlowKnowledgeEdit, request).await?;
        let committed = match &request.change {
            KnowledgeChange::ReloadRules => response.id.is_none() && response.revision.is_none(),
            KnowledgeChange::Archive { id, revision }
            | KnowledgeChange::Revise { id, revision, .. } => {
                response.id == Some(*id) && response.revision == revision.checked_add(1)
            }
        };
        if response.flow != request.flow || response.store != request.store || !committed {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn organize_knowledge(
        &self,
        request: &KnowledgeOrganizationRequest,
    ) -> Result<KnowledgeOrganizationPage> {
        flow_identity(&request.flow)?;
        let page: KnowledgeOrganizationPage =
            self.typed(Method::FlowKnowledgeOrganize, request).await?;
        let mismatch = match request.action {
            KnowledgeOrganizationAction::Inspect => false,
            KnowledgeOrganizationAction::Generate { request, .. } => page.request != Some(request),
            KnowledgeOrganizationAction::Apply { revision, .. }
            | KnowledgeOrganizationAction::Cancel { revision } => page.revision != revision,
        };
        let invalid_rows = match &page.outcome {
            KnowledgeOrganizationOutcome::Review {
                total,
                matches,
                rows,
            } => *matches > *total || rows.len() != matches.saturating_sub(page.offset).min(25),
            _ => false,
        };
        if mismatch
            || invalid_rows
            || page.revision.is_nil()
            || page.flow != request.flow
            || page.store != request.store
            || page.offset != request.offset
            || page.query != request.query
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(page)
    }

    pub async fn composer(&self, request: FlowComposerRequest) -> Result<FlowComposerResponse> {
        flow_identity(&request.flow)?;
        let response: FlowComposerResponse = self.typed(Method::FlowComposer, &request).await?;
        if response.flow != request.flow {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn flow_prompt_suggestion(
        &self,
        request: FlowPromptSuggestionRequest,
    ) -> Result<FlowPromptSuggestionResponse> {
        flow_identity(&request.flow)?;
        if request.head.branch.is_nil() {
            return Err(ClientError::InvalidRequest(
                "history branch must not be nil",
            ));
        }
        let response: FlowPromptSuggestionResponse =
            self.typed(Method::FlowPromptSuggestion, &request).await?;
        if response.flow != request.flow || response.head != request.head {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn prompt_suggestion_setting(&self) -> Result<PromptSuggestionSetting> {
        self.typed(
            Method::SettingsPromptSuggestion,
            &ReadPromptSuggestionRequest {},
        )
        .await
    }

    pub async fn set_prompt_suggestion_setting(
        &self,
        enabled: bool,
    ) -> Result<PromptSuggestionSetting> {
        let response: PromptSuggestionSetting = self
            .typed(
                Method::SettingsPromptSuggestionSet,
                &PromptSuggestionSetting { enabled },
            )
            .await?;
        if response.enabled != enabled {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn overview(&self, request: FlowRequest) -> Result<FlowOverviewResponse> {
        flow_identity(&request.flow)?;
        let response: FlowOverviewResponse = self.typed(Method::FlowOverview, &request).await?;
        if response.flow != request.flow || response.cursor.journal_id != request.flow.instance_id {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn goal_panel(&self, request: FlowGoalPanelRequest) -> Result<FlowGoalPanel> {
        flow_identity(&request.flow)?;
        let response: FlowGoalPanel = self.typed(Method::FlowGoalPanel, &request).await?;
        if response.flow != request.flow
            || response
                .committed_request
                .is_some_and(|id| Some(id) != request.request_id)
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn edit_goal(&self, request: &FlowGoalEdit) -> Result<FlowGoalPanel> {
        flow_identity(&request.flow)?;
        let response: FlowGoalPanel = self.typed(Method::FlowGoalEdit, request).await?;
        if response.flow != request.flow || response.committed_request != Some(request.request_id) {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn edit_host_provider(
        &self,
        request: EditHostProviderRequest,
    ) -> Result<HostProviderReceipt> {
        let receipt: HostProviderReceipt = self.typed(Method::HostProviderEdit, &request).await?;
        if receipt.scope != request.scope
            || receipt.observed_revision != request.revision
            || receipt.name != request.name
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(receipt)
    }

    pub async fn edit_host_provider_account(
        &self,
        request: atman_proto::providers::HostProviderAccountRequest,
    ) -> Result<atman_proto::providers::HostProviderAccountReceipt> {
        use atman_proto::providers::HostProviderAccountReceipt;
        let receipt: HostProviderAccountReceipt =
            self.typed(Method::HostProviderAccount, &request).await?;
        if receipt.request.scope != request.scope
            || receipt.request.revision != request.revision
            || receipt.request.id != request.id
            || receipt.request.action != request.action
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(receipt)
    }

    pub async fn host_provider_login(
        &self,
        request: &atman_proto::providers::HostProviderLoginRequest,
    ) -> Result<atman_proto::providers::HostProviderLoginReceipt> {
        use atman_proto::providers::HostProviderLoginReceipt;
        let receipt: HostProviderLoginReceipt =
            self.typed(Method::HostProviderLogin, request).await?;
        if receipt.scope != request.scope || receipt.request_id != request.request_id {
            return Err(ClientError::ResponseSource);
        }
        Ok(receipt)
    }

    pub async fn edit_host_mcp(&self, request: EditHostMcpRequest) -> Result<HostMcpReceipt> {
        let receipt: HostMcpReceipt = self.typed(Method::HostMcpEdit, &request).await?;
        let name = match &request.change {
            McpConfigChange::Save { name, .. } => Some(name.as_str()),
            McpConfigChange::SetEnabled { .. } => Some(request.original.as_str()),
            McpConfigChange::Remove => None,
        };
        if receipt.scope != request.scope
            || receipt.original != request.original
            || receipt.name.as_deref() != name
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(receipt)
    }

    pub async fn edit_host_media(&self, request: EditHostMediaRequest) -> Result<HostMediaReceipt> {
        let receipt: HostMediaReceipt = self.typed(Method::HostMediaEdit, &request).await?;
        if receipt.scope != request.scope || receipt.kind != request.change.kind() {
            return Err(ClientError::ResponseSource);
        }
        Ok(receipt)
    }

    pub async fn workspace(&self, request: FlowRequest) -> Result<FlowWorkspaceDetails> {
        flow_identity(&request.flow)?;
        let response: FlowWorkspaceDetails = self.typed(Method::FlowWorkspace, &request).await?;
        if response.flow != request.flow {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn worktrees(&self, request: ReadWorktreeDirectory) -> Result<WorktreeDirectoryPage> {
        flow_identity(&request.flow)?;
        let page: WorktreeDirectoryPage = self.typed(Method::WorktreeDirectory, &request).await?;
        if page.flow != request.flow
            || page.directory.next.is_some() && page.directory.next == request.after
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(page)
    }

    pub async fn worktree_registry(
        &self,
        request: ReadWorktreeRegistry,
    ) -> Result<WorktreeRegistryView> {
        flow_identity(&request.flow)?;
        let page: WorktreeRegistryView = self.typed(Method::WorktreeRegistry, &request).await?;
        if page.flow != request.flow || page.registry.location.source != request.source {
            return Err(ClientError::ResponseSource);
        }
        Ok(page)
    }

    pub async fn change_worktree(&self, request: ChangeWorktree) -> Result<WorktreeChangeResponse> {
        flow_identity(&request.flow)?;
        let response: WorktreeChangeResponse = self.typed(Method::WorktreeChange, &request).await?;
        if response.flow != request.flow
            || response.receipt.source != request.operation.source
            || response.receipt.id != request.operation.id
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn host_worktrees(
        &self,
        request: ReadHostWorktreeDirectory,
    ) -> Result<HostWorktreeDirectoryPage> {
        let page: HostWorktreeDirectoryPage =
            self.typed(Method::HostWorktreeDirectory, &request).await?;
        if page.next.is_some() && page.next == request.after {
            return Err(ClientError::ResponseSource);
        }
        Ok(page)
    }

    pub async fn host_worktree_registry(
        &self,
        request: ReadHostWorktreeRegistry,
    ) -> Result<HostWorktreeRegistryView> {
        let page: HostWorktreeRegistryView =
            self.typed(Method::HostWorktreeRegistry, &request).await?;
        if page.location.source != request.source {
            return Err(ClientError::ResponseSource);
        }
        Ok(page)
    }

    pub async fn change_host_worktree(
        &self,
        request: ChangeHostWorktree,
    ) -> Result<HostWorktreeChangeResponse> {
        let receipt: HostWorktreeChangeResponse =
            self.typed(Method::HostWorktreeChange, &request).await?;
        if receipt.source != request.source || receipt.id != request.id {
            return Err(ClientError::ResponseSource);
        }
        Ok(receipt)
    }

    pub async fn inbox(&self, request: ReadFlowInboxRequest) -> Result<ReadFlowInboxResponse> {
        flow_identity(&request.flow)?;
        let response: ReadFlowInboxResponse = self.typed(Method::FlowInbox, &request).await?;
        if response.flow != request.flow
            || response.cursor.journal_id != request.flow.instance_id
            || response
                .items
                .iter()
                .any(|item| item.revision.journal_id != request.flow.instance_id)
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn links(&self, request: ReadLinks) -> Result<LinksPage> {
        flow_identity(&request.flow)?;
        let page: LinksPage = self.typed(Method::FlowLinks, &request).await?;
        if page.flow != request.flow || page.global != request.global {
            return Err(ClientError::ResponseSource);
        }
        Ok(page)
    }

    pub async fn host_links(&self, request: ReadHostLinks) -> Result<HostLinksPage> {
        let page: HostLinksPage = self.typed(Method::HostLinks, &request).await?;
        if page.inspected > page.total_sessions
            || page.next.is_some_and(|next| {
                next.is_nil() || request.before.is_some_and(|before| next >= before)
            })
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(page)
    }

    pub async fn watchers(&self, request: ReadFlowWatchers) -> Result<FlowWatchersPage> {
        flow_identity(&request.flow)?;
        let page: FlowWatchersPage = self.typed(Method::FlowWatchers, &request).await?;
        if page.flow != request.flow
            || page.next.is_some_and(|next| {
                next.is_nil() || request.before.is_some_and(|before| next >= before)
            })
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(page)
    }

    pub async fn watch_directory(&self, request: ReadWatchDirectory) -> Result<WatchDirectoryPage> {
        flow_identity(&request.flow)?;
        let page: WatchDirectoryPage = self.typed(Method::FlowWatchDirectory, &request).await?;
        if page.flow != request.flow || page.next.is_some() && page.next == request.after {
            return Err(ClientError::ResponseSource);
        }
        Ok(page)
    }

    pub async fn cancel_watcher(
        &self,
        request: CancelWatcherRequest,
    ) -> Result<CancelWatcherResponse> {
        flow_identity(&request.flow)?;
        let response: CancelWatcherResponse =
            self.typed(Method::FlowCancelWatcher, &request).await?;
        if response.flow != request.flow
            || response.id != request.id
            || response.receipt.journal_id != request.flow.instance_id
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn session_access(
        &self,
        request: atman_proto::access::ReadSessionAccessRequest,
    ) -> Result<atman_proto::access::ReadSessionAccessResponse> {
        if request.session_id.is_nil() {
            return Err(ClientError::InvalidRequest("session_id must not be nil"));
        }
        let response: atman_proto::access::ReadSessionAccessResponse =
            self.typed(Method::SessionAccess, &request).await?;
        if response.session_id != request.session_id {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn grant_session_access(
        &self,
        request: atman_proto::access::GrantSessionAccessRequest,
    ) -> Result<atman_proto::access::GrantSessionAccessResponse> {
        if request.session_id.is_nil() {
            return Err(ClientError::InvalidRequest("session_id must not be nil"));
        }
        let response: atman_proto::access::GrantSessionAccessResponse =
            self.typed(Method::SessionGrantAccess, &request).await?;
        if response.session_id != request.session_id {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn revoke_session_access(
        &self,
        request: atman_proto::access::RevokeSessionAccessRequest,
    ) -> Result<atman_proto::access::RevokeSessionAccessResponse> {
        if request.session_id.is_nil() || request.grant_id.is_nil() {
            return Err(ClientError::InvalidRequest(
                "session_id and grant_id must not be nil",
            ));
        }
        let response: atman_proto::access::RevokeSessionAccessResponse =
            self.typed(Method::SessionRevokeAccess, &request).await?;
        if response.session_id != request.session_id || response.grant_id != request.grant_id {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn host_activity(
        &self,
        request: &atman_proto::activity::HostActivityRequest,
    ) -> Result<atman_proto::activity::HostActivityPage> {
        let page: atman_proto::activity::HostActivityPage =
            self.typed(Method::HostActivity, request).await?;
        if page.after != request.after
            || page.entries.len() > 32
            || (page.next.is_some() && page.next == request.after)
        {
            return Err(ClientError::ResponseSource);
        }
        for row in &page.entries {
            flow_identity(&row.flow)?;
        }
        Ok(page)
    }

    pub async fn host_watch_directory(
        &self,
        request: ReadHostWatchDirectory,
    ) -> Result<HostWatchDirectoryPage> {
        let page: HostWatchDirectoryPage = self.typed(Method::HostWatchDirectory, &request).await?;
        if page
            .next
            .as_ref()
            .is_some_and(|next| Some(next) == request.after.as_ref())
            || page.owners.len() > page.inspected
            || page
                .owners
                .iter()
                .any(|owner| flow_identity(&owner.owner).is_err())
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(page)
    }

    pub async fn save_watcher(&self, request: SaveWatcherRequest) -> Result<SaveWatcherResponse> {
        flow_identity(&request.flow)?;
        let response: SaveWatcherResponse = self.typed(Method::FlowSaveWatcher, &request).await?;
        if response.flow != request.flow || response.id != request.replacement.id {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn inbox_history(&self, request: ReadInboxHistory) -> Result<InboxHistoryView> {
        flow_identity(&request.flow)?;
        let page: InboxHistoryView = self.typed(Method::FlowInboxHistory, &request).await?;
        if page.flow != request.flow
            || page.side != request.side
            || page.cursor.journal_id != page.flow.instance_id
            || page.next.as_ref().is_some_and(|next| {
                next.flow != page.flow
                    || next.side != page.side
                    || next.receipt.journal_id != page.flow.instance_id
            })
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(page)
    }

    pub async fn edit_inbox(&self, request: EditFlowInboxRequest) -> Result<EditFlowInboxResponse> {
        flow_identity(&request.flow)?;
        let response: EditFlowInboxResponse = self.typed(Method::FlowInboxEdit, &request).await?;
        if response.flow != request.flow
            || response.request_id != request.request_id
            || response.message_id != request.message_id
            || response.receipt.journal_id != request.flow.instance_id
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn set_composer_preference(
        &self,
        request: SetComposerPreferenceRequest,
    ) -> Result<ComposerPreferenceResponse> {
        flow_identity(&request.flow)?;
        let response: ComposerPreferenceResponse = self
            .typed(Method::FlowComposerPreferenceSet, &request)
            .await?;
        if response.flow != request.flow || response.request_id != request.request_id {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn composer_preference_status(
        &self,
        request: ComposerPreferenceStatusRequest,
    ) -> Result<ComposerPreferenceResponse> {
        flow_identity(&request.flow)?;
        let response: ComposerPreferenceResponse = self
            .typed(Method::FlowComposerPreferenceStatus, &request)
            .await?;
        if response.flow != request.flow || response.request_id != request.request_id {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn open_session(&self, request: SessionRequest) -> Result<SessionView> {
        if request.session_id.0.is_nil() {
            return Err(ClientError::InvalidRequest(
                "session identity must not be nil",
            ));
        }
        let response: SessionView = self.typed(Method::SessionOpen, &request).await?;
        if response.session_id != request.session_id
            || response.catalog.journal_id != request.session_id.0
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn create_session(&self, request: CreateSessionRequest) -> Result<SessionView> {
        if request.session_id.0.is_nil() || request.title.trim().is_empty() {
            return Err(ClientError::InvalidRequest(
                "creation requires a Session ID and title",
            ));
        }
        let response: SessionView = self.typed(Method::SessionCreate, &request).await?;
        if response.session_id != request.session_id
            || response.catalog.journal_id != request.session_id.0
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn bootstrap_session(
        &self,
        request: BootstrapSessionRequest,
    ) -> Result<LaunchFlowResponse> {
        if request.session_id.0.is_nil()
            || request.expected_catalog.journal_id != request.session_id.0
            || request.expected_catalog.sequence == 0
        {
            return Err(ClientError::InvalidRequest(
                "bootstrap requires the observed Session catalog",
            ));
        }
        let response: LaunchFlowResponse = self.typed(Method::SessionBootstrap, &request).await?;
        if response.flow.session_id != request.session_id
            || response.flow.instance_id != request.session_id.0
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn new_session_flow(
        &self,
        request: &NewSessionFlowRequest,
    ) -> Result<LaunchFlowResponse> {
        if request.session_id.0.is_nil()
            || request.flow_id.is_nil()
            || request.flow_id == request.session_id.0
            || request.expected_catalog.journal_id != request.session_id.0
            || request.expected_catalog.sequence == 0
        {
            return Err(ClientError::InvalidRequest(
                "new flow requires a fresh Flow ID and the observed Session catalog receipt",
            ));
        }
        let response: LaunchFlowResponse = self.typed(Method::SessionNewFlow, request).await?;
        if response.flow.session_id != request.session_id
            || response.flow.instance_id != request.flow_id
            || response.receipt.journal_id != request.flow_id
            || response.acceptance.is_some()
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn review_fork(
        &self,
        request: &ForkSourceReviewRequest,
    ) -> Result<ForkSourceReviewResponse> {
        flow_identity(&request.observed.flow)?;
        let response: ForkSourceReviewResponse =
            self.typed(Method::FlowForkSourceReview, request).await?;
        if response.observed != request.observed
            || response.head != request.expected_head
            || response.source.flow != request.observed.flow
            || response.source.branch != request.observed.branch
            || response.source.cursor.journal_id != request.observed.cursor.journal_id
            || response.source.cursor.sequence > request.observed.cursor.sequence
            || response.catalog.journal_id != request.observed.flow.session_id.0
            || request
                .cutoff
                .as_ref()
                .is_some_and(|cutoff| response.selected.as_ref() != Some(cutoff))
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn create_fork(&self, request: &CreateForkRequest) -> Result<ForkOperationResponse> {
        let response = self.typed(Method::SessionForkCreate, request).await?;
        fork_response(
            &request.review.observed.flow,
            request.operation_id,
            &response,
        )?;
        Ok(response)
    }

    pub async fn fork_status(&self, request: &ForkStatusRequest) -> Result<ForkOperationResponse> {
        let response = self.typed(Method::SessionForkStatus, request).await?;
        fork_response(&request.source, request.operation_id, &response)?;
        Ok(response)
    }

    pub async fn edit_session(&self, request: EditSessionRequest) -> Result<EditSessionResponse> {
        let response: EditSessionResponse = self.typed(Method::SessionEdit, &request).await?;
        if !match &response {
            EditSessionResponse::Updated { view } => {
                view.session_id == request.session_id
                    && view.catalog.journal_id == request.session_id.0
            }
            EditSessionResponse::Deleted {
                session_id,
                reviewed,
            } => *session_id == request.session_id && *reviewed == request.expected_catalog,
        } {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn auto_name_session(&self, request: NameSessionRequest) -> Result<SessionView> {
        flow_identity(&request.flow)?;
        let response = self.typed(Method::SessionAutoName, &request).await?;
        match response {
            EditSessionResponse::Updated { view }
                if view.session_id == request.flow.session_id
                    && view.catalog.journal_id == view.session_id.0 =>
            {
                Ok(view)
            }
            _ => Err(ClientError::ResponseSource),
        }
    }

    pub async fn list_flows(&self, request: ListFlowsRequest) -> Result<FlowListPage> {
        limit(request.limit, 50)?;
        if request.session_id.0.is_nil() {
            return Err(ClientError::InvalidRequest(
                "session identity must not be nil",
            ));
        }
        let response: FlowListPage = self.typed(Method::SessionFlows, &request).await?;
        if response.catalog.journal_id != request.session_id.0
            || response
                .instances
                .iter()
                .any(|row| row.flow.session_id != request.session_id)
            || response.instances.len() > request.limit
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn list_sessions(
        &self,
        request: ListSessionsRequest,
    ) -> Result<ListSessionsResponse> {
        let result: ListSessionsResponse = self.typed(Method::ListSessions, &request).await?;
        if request
            .limit
            .is_some_and(|limit| result.0.len() as u64 > limit)
            || result.0.iter().any(|row| row.id.0.is_nil())
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(result)
    }

    pub async fn host_sessions(&self, request: ReadHostSessions) -> Result<HostSessionsPage> {
        limit(request.limit, 50)?;
        let page: HostSessionsPage = self.typed(Method::HostSessions, &request).await?;
        let ordered = page
            .sessions
            .windows(2)
            .all(|pair| pair[0].id.0 > pair[1].id.0);
        if !ordered
            || page.sessions.len() > request.limit
            || page.sessions.len() > page.total
            || page.sessions.iter().any(|row| {
                row.id.0.is_nil()
                    || request
                        .before
                        .as_ref()
                        .is_some_and(|before| row.id.0 >= before.0)
            })
            || page
                .next
                .as_ref()
                .is_some_and(|next| page.sessions.last().is_none_or(|row| row.id != *next))
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(page)
    }

    pub async fn get_flow(&self, request: FlowRequest) -> Result<FlowObservation> {
        flow_identity(&request.flow)?;
        let response: FlowObservation = self.typed(Method::FlowGet, &request).await?;
        if response.flow != request.flow || response.cursor.journal_id != request.flow.instance_id {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn invoke(&self, request: InvokeFlowRequest) -> Result<InvokeFlowResponse> {
        flow_identity(&request.flow)?;
        if request.request_id.is_nil() {
            return Err(ClientError::InvalidRequest(
                "request identity must not be nil",
            ));
        }
        let response: InvokeFlowResponse = self.typed(Method::FlowInvoke, &request).await?;
        if response.acceptance.receipt.journal_id != request.flow.instance_id {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn input_status(&self, request: InputStatusRequest) -> Result<InputStatusResponse> {
        flow_identity(&request.flow)?;
        if request.request_id.is_nil() {
            return Err(ClientError::InvalidRequest(
                "request identity must not be nil",
            ));
        }
        let response: InputStatusResponse = self.typed(Method::FlowInputStatus, &request).await?;
        if response.flow != request.flow || response.request_id != request.request_id {
            return Err(ClientError::ResponseSource);
        }
        if let Some(observation) = &response.observation {
            if observation.accepted.journal_id != request.flow.instance_id
                || observation.observed_receipt.journal_id != request.flow.instance_id
            {
                return Err(ClientError::ResponseSource);
            }
            match &observation.input {
                atman_proto::responses::InputConsumption::Committed { receipt, lease } => {
                    if receipt.journal_id != request.flow.instance_id || lease.flow != request.flow
                    {
                        return Err(ClientError::ResponseSource);
                    }
                }
                atman_proto::responses::InputConsumption::Cancelled { receipt } => {
                    if receipt.journal_id != request.flow.instance_id {
                        return Err(ClientError::ResponseSource);
                    }
                }
                atman_proto::responses::InputConsumption::Pending => (),
            }
        }
        Ok(response)
    }

    pub async fn control(&self, request: ControlFlowRequest) -> Result<ControlFlowResponse> {
        flow_identity(&request.flow)?;
        if request.request_id.is_nil() {
            return Err(ClientError::InvalidRequest(
                "request identity must not be nil",
            ));
        }
        let response: ControlFlowResponse = self.typed(Method::FlowControl, &request).await?;
        if response.request_id != request.request_id
            || response.receipt.journal_id != request.flow.instance_id
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response)
    }

    pub async fn control_batch(
        &self,
        request: &ControlFlowBatchRequest,
    ) -> Result<atman_runtime::flow_store::profile::ControlBatchRecord> {
        let record: atman_runtime::flow_store::profile::ControlBatchRecord =
            self.typed(Method::FlowControlBatch, request).await?;
        verify_control_batch(request, record)
    }

    pub async fn control_batch_status(
        &self,
        request: &ControlFlowBatchRequest,
    ) -> Result<atman_runtime::flow_store::profile::ControlBatchRecord> {
        let record: atman_runtime::flow_store::profile::ControlBatchRecord = self
            .typed(
                Method::FlowControlStatus,
                &ControlFlowStatusRequest {
                    request_id: request.request_id,
                },
            )
            .await?;
        verify_control_batch(request, record)
    }

    pub async fn events(&self, request: ReadFlowEventsRequest) -> Result<FlowEventPage> {
        flow_identity(&request.flow)?;
        limit(request.limit, 128)?;
        let page: FlowEventPage = self.typed(Method::FlowEvents, &request).await?;
        crate::subscription::validate_page(&request.flow, &page)?;
        Ok(page)
    }

    /// Subscribe with a retained durable cursor. Reconnect explicitly with `subscription.last()`.
    ///
    /// No write is retried when this observer disconnects. A restarted host must be renegotiated by constructing a client for the newly authenticated endpoint.
    pub async fn subscribe_events(
        &self,
        request: ReadFlowEventsRequest,
    ) -> Result<EventSubscription> {
        flow_identity(&request.flow)?;
        limit(request.limit, 128)?;
        self.require(Method::FlowEvents).await?;
        let mut url = self.events.as_ref().clone();
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("session_id", &request.flow.session_id.to_string());
            query.append_pair("instance_id", &request.flow.instance_id.to_string());
            if let Some(after) = &request.after {
                query.append_pair("after", &after.to_string());
            }
        }
        let response = tokio::time::timeout(
            Duration::from_secs(15),
            self.authenticate(self.client.get(url))
                .header(reqwest::header::ACCEPT, "text/event-stream")
                .send(),
        )
        .await
        .map_err(|_| ClientError::EventStream("Timed out opening the event stream".into()))??;
        let response = Self::check_status(response).await?;
        self.check_generation(&response)?;
        if !response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| {
                value
                    .split(';')
                    .next()
                    .is_some_and(|value| value.trim() == "text/event-stream")
            })
        {
            return Err(ClientError::EventStream(
                "expected text/event-stream".into(),
            ));
        }
        let idle_timeout = self.event_idle_timeout;
        let input = response.bytes_stream();
        // Bound the parser's pending event before it can accumulate an oversized data field.
        let input = futures::stream::try_unfold(
            (Box::pin(input), 0usize, 0usize),
            move |(mut input, mut bytes, mut line)| async move {
                let next = tokio::time::timeout(idle_timeout, input.next())
                    .await
                    .map_err(|_| {
                        ClientError::EventStream(
                            "event stream timed out waiting for keepalive".into(),
                        )
                    })?;
                let Some(chunk) = next else {
                    return Ok(None);
                };
                let chunk = chunk.map_err(ClientError::from)?;
                for byte in chunk.iter().copied() {
                    bytes += 1;
                    if bytes > RESPONSE_BYTES {
                        return Err(ClientError::EventStream(
                            "event byte budget exceeded".into(),
                        ));
                    }
                    if byte == b'\n' {
                        if line == 0 {
                            bytes = 0;
                        }
                        line = 0;
                    } else if byte != b'\r' {
                        line += 1;
                    }
                }
                Ok(Some((chunk, (input, bytes, line))))
            },
        );
        let events = input
            .eventsource()
            .map_err(|error| ClientError::EventStream(error.to_string()));
        let stream = events.try_filter_map(|event| async move {
            if event.event != "flow_update" {
                return Ok(None);
            }
            let batch: FlowEventBatch =
                serde_json::from_str(&event.data).map_err(ClientError::from)?;
            if event.id != batch.receipt.to_string() {
                return Err(ClientError::EventStream(
                    "event ID differs from its durable receipt".into(),
                ));
            }
            let next = Some(batch.receipt.clone());
            Ok(Some(FlowEventPage {
                batches: vec![batch],
                next,
                has_more: false,
            }))
        });
        let stream = stream.boxed();
        Ok(EventSubscription::new(request.flow, request.after, stream))
    }

    async fn typed<P: Serialize + ?Sized, T: DeserializeOwned>(
        &self,
        method: Method,
        params: &P,
    ) -> Result<T> {
        self.require(method).await?;
        self.call(method, params).await
    }

    /// Whether the daemon lists `method`. An older daemon does not know the methods added later.
    pub async fn has_method(&self, method: Method) -> Result<bool> {
        Ok(self
            .negotiated_capabilities()
            .await?
            .methods
            .contains_key(method.name()))
    }

    /// Whether the daemon advertises `feature` on `method`.
    pub async fn has_feature(&self, method: Method, feature: &str) -> Result<bool> {
        Ok(self
            .negotiated_capabilities()
            .await?
            .methods
            .get(method.name())
            .is_some_and(|capability| capability.features.iter().any(|item| item == feature)))
    }

    async fn negotiated_capabilities(&self) -> Result<&CapabilitiesResponse> {
        self.capabilities
            .get_or_try_init(|| async {
                self.call::<_, CapabilitiesResponse>(
                    Method::Capabilities,
                    &CapabilitiesRequest::default(),
                )
                .await
            })
            .await
    }

    async fn omit_image_offsets(
        &self,
        method: Method,
        input: &atman_proto::flows::SubmittedUserContent,
    ) -> Result<bool> {
        if input.image_offsets.is_empty() {
            return Ok(false);
        }
        let capabilities = self.negotiated_capabilities().await?;
        Ok(!capabilities
            .methods
            .get(method.name())
            .is_some_and(|capability| {
                capability
                    .features
                    .iter()
                    .any(|feature| feature == atman_proto::capabilities::AUTHORED_IMAGE_OFFSETS)
            }))
    }

    async fn require(&self, method: Method) -> Result<()> {
        let capabilities = self.negotiated_capabilities().await?;
        let request = CapabilitiesRequest {
            protocol_revision: Some(atman_proto::capabilities::PROTOCOL_REVISION),
            schema_revision: Some(atman_proto::capabilities::SCHEMA_REVISION),
            methods: [(method.name().to_owned(), method.capability().revision)]
                .into_iter()
                .collect(),
        };
        CapabilitySet::new(capabilities.clone()).require(&request)?;
        Ok(())
    }

    async fn call<P: Serialize + ?Sized, T: DeserializeOwned>(
        &self,
        method: Method,
        params: &P,
    ) -> Result<T> {
        self.call_with_generation(method, params)
            .await
            .map(|(value, _)| value)
    }

    async fn call_with_generation<P: Serialize + ?Sized, T: DeserializeOwned>(
        &self,
        method: Method,
        params: &P,
    ) -> Result<(T, Option<reqwest::header::HeaderValue>)> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        if id == u64::MAX {
            return Err(ClientError::InvalidRequest(
                "RPC request identity exhausted",
            ));
        }
        let id = serde_json::Value::from(id);
        let request = JsonRpcRequest::new(id.clone(), method.name(), serde_json::to_value(params)?);
        let response = self
            .authenticate(self.client.post(self.rpc.as_ref().clone()))
            .timeout(Duration::from_secs(30))
            .json(&request)
            .send()
            .await?;
        let response = Self::check_status(response).await?;
        self.check_generation(&response)?;
        let generation = response.headers().get(GENERATION_HEADER).cloned();
        let mut chunks = response.bytes_stream();
        let mut body = Vec::new();
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk?;
            if body.len().saturating_add(chunk.len()) > RESPONSE_BYTES {
                return Err(ClientError::InvalidRequest(
                    "RPC response byte budget exceeded",
                ));
            }
            body.extend_from_slice(&chunk);
        }
        let response: JsonRpcResponse = serde_json::from_slice(&body)?;
        Ok((decode_response(response, Some(&id))?, generation))
    }

    fn authenticate(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let request = request.bearer_auth(self.token.as_ref());
        match &self.generation {
            Some(generation) => request.header(GENERATION_HEADER, generation),
            None => request,
        }
    }

    fn check_generation(&self, response: &reqwest::Response) -> Result<()> {
        if let Some(expected) = &self.generation
            && response.headers().get(GENERATION_HEADER) != Some(expected)
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(())
    }

    async fn check_status(response: reqwest::Response) -> Result<reqwest::Response> {
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let mut chunks = response.bytes_stream();
        let mut body = Vec::new();
        while body.len() < ERROR_BODY_BYTES {
            match tokio::time::timeout(Duration::from_secs(2), chunks.next()).await {
                Ok(Some(Ok(chunk))) => {
                    let take = chunk.len().min(ERROR_BODY_BYTES - body.len());
                    body.extend_from_slice(&chunk[..take]);
                }
                _ => break,
            }
        }
        let text = String::from_utf8_lossy(&body);
        let detail: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let message = if detail.is_empty() {
            status
                .canonical_reason()
                .unwrap_or("request failed")
                .to_owned()
        } else {
            detail
        };
        Err(ClientError::HttpStatus {
            status: status.as_u16(),
            message,
        })
    }
}

fn verify_workspace_open(
    operation: uuid::Uuid,
    response: WorkspaceOpenResponse,
) -> Result<WorkspaceOpenResponse> {
    if response.operation_id != operation
        || matches!(&response.progress,
        WorkspaceOpenProgress::ConversationReady { flow, catalog, receipt, .. }
            if flow.session_id.0.is_nil() || flow.session_id.0 != flow.instance_id
                || catalog.journal_id != flow.session_id.0 || receipt.journal_id != flow.instance_id)
    {
        return Err(ClientError::ResponseSource);
    }
    Ok(response)
}

fn verify_control_batch(
    request: &ControlFlowBatchRequest,
    record: atman_runtime::flow_store::profile::ControlBatchRecord,
) -> Result<atman_runtime::flow_store::profile::ControlBatchRecord> {
    if record.id != request.request_id
        || record.items.len() != request.commands.len()
        || !record
            .items
            .iter()
            .zip(&request.commands)
            .all(|(item, command)| {
                item.request.id == command.request_id
                    && item.request.target.session_id.0 == command.flow.session_id.0
                    && item.request.target.instance_id.0.0 == command.flow.instance_id
                    && item.request.expected_revision == command.expected_revision
            })
    {
        return Err(ClientError::ResponseSource);
    }
    Ok(record)
}

fn fork_response(
    source: &atman_proto::flows::FlowAddress,
    operation_id: uuid::Uuid,
    response: &ForkOperationResponse,
) -> Result<()> {
    if &response.source != source || response.operation_id != operation_id {
        return Err(ClientError::ResponseSource);
    }
    let destination = match &response.progress {
        ForkProgress::Ready {
            destination,
            activation,
            publication_digest,
        } => {
            if activation.journal_id != destination.instance_id
                || activation.sequence == 0
                || publication_digest.len() != 64
                || !publication_digest
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
            {
                return Err(ClientError::ResponseSource);
            }
            destination
        }
        ForkProgress::Preparing { destination } | ForkProgress::RetryRequired { destination } => {
            destination
        }
        ForkProgress::Unseen => return Ok(()),
    };
    flow_identity(destination)?;
    if destination.session_id == source.session_id {
        return Err(ClientError::ResponseSource);
    }
    Ok(())
}
