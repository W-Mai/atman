//! Implemented JSON-RPC methods and their public wire contracts.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::capabilities::MethodCapability;

/// Client outcome classification when a request's response is unavailable. This does not control dispatcher task ownership or authorize automatic retries.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientOperation {
    Query,
    Command,
}

macro_rules! methods {
    ($( $variant:ident, $constant:ident, $name:literal, $operation:ident, $request:expr, $response:expr; )+) => {
        $(pub const $constant: &str = $name;)+

        /// Methods accepted by the daemon dispatcher. Unknown names are not capabilities.
        #[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
        pub enum Method {
            $(#[serde(rename = $name)] $variant,)+
        }

        impl Method {
            pub const ALL: &'static [Self] = &[$(Self::$variant,)+];

            pub fn from_name(name: &str) -> Option<Self> {
                match name { $($name => Some(Self::$variant),)+ _ => None }
            }

            pub const fn name(self) -> &'static str {
                match self { $(Self::$variant => $name,)+ }
            }

            pub const fn client_operation(self) -> ClientOperation {
                match self { $(Self::$variant => ClientOperation::$operation,)+ }
            }

            pub fn capability(self) -> MethodCapability {
                let (request, response): (Option<&str>, Option<&str>) = match self {
                    $(Self::$variant => ($request, $response),)+
                };
                MethodCapability {
                    revision: self.revision(),
                    features: match self {
                        Self::FlowSubmit | Self::FlowNudge | Self::FlowCourseCorrect |
                        Self::FlowRedirect | Self::QuestionStart | Self::QuestionFollowup => {
                            vec![crate::capabilities::AUTHORED_IMAGE_OFFSETS.into()]
                        }
                        Self::FlowConversation => vec![crate::capabilities::TOOL_INPUT.into()],
                        _ => Vec::new(),
                    },
                    request_schema: request.map(str::to_owned),
                    response_schema: response.map(str::to_owned),
                }
            }
        }
    };
}

impl Method {
    const fn revision(self) -> u32 {
        match self {
            Self::FlowGet
            | Self::FlowInvoke
            | Self::GoalGet
            | Self::GoalSet
            | Self::GoalPause
            | Self::GoalResume
            | Self::GoalClear => 2,
            _ => 1,
        }
    }
}

methods! {
    Capabilities, CAPABILITIES, "capabilities", Query, Some("CapabilitiesRequest"), Some("CapabilitiesResponse");
    Ping, PING, "ping", Query, None, Some("PingResponse");
    HostDescribe, HOST_DESCRIBE, "host.describe", Query, None, Some("HostDescription");
    HostSettings, HOST_SETTINGS, "host.settings", Query, Some("ReadHostSettingsRequest"), Some("HostSettingsPage");
    HostLinks, HOST_LINKS, "host.links", Query, Some("ReadHostLinks"), Some("HostLinksPage");
    HostModelDefinitionsEdit, HOST_MODEL_DEFINITIONS_EDIT, "host.model_definitions.edit", Command, Some("EditHostModelDefinitionsRequest"), Some("HostModelDefinitionReceipt");
    HostMcpEdit, HOST_MCP_EDIT, "host.mcp.edit", Command, Some("EditHostMcpRequest"), Some("HostMcpReceipt");
    HostMediaEdit, HOST_MEDIA_EDIT, "host.media.edit", Command, Some("EditHostMediaRequest"), Some("HostMediaReceipt");
    HostProviderEdit, HOST_PROVIDER_EDIT, "host.provider.edit", Command, Some("EditHostProviderRequest"), Some("HostProviderReceipt");
    HostProviderAccount, HOST_PROVIDER_ACCOUNT, "host.provider.account", Command, Some("HostProviderAccountRequest"), Some("HostProviderAccountReceipt");
    HostProviderLogin, HOST_PROVIDER_LOGIN, "host.provider.login", Command, Some("HostProviderLoginRequest"), Some("HostProviderLoginReceipt");
    HostHandoff, HOST_HANDOFF, "host.handoff", Command, Some("HandoffSessionRequest"), Some("SessionHandoffOutcome");
    DaemonShutdown, DAEMON_SHUTDOWN, "daemon.shutdown", Command, None, None;
    ManagementGet, MANAGEMENT_GET, "management.get", Command, Some("ManagementRequest"), Some("ManagementProfileView");
    ManagementOpen, MANAGEMENT_OPEN, "management.open", Command, Some("ManagementRequest"), Some("OpenManagementResponse");
    ManagementSelect, MANAGEMENT_SELECT, "management.select", Command, Some("SelectManagementRequest"), Some("SelectManagementResponse");
    ProjectList, PROJECT_LIST, "project.list", Query, Some("ListProjectsRequest"), Some("ProjectListPage");
    OriginalHistoryReview, ORIGINAL_HISTORY_REVIEW, "history.original_review", Query, Some("OriginalHistoryQuery"), Some("OriginalHistoryReview");
    OriginalHistoryEdit, ORIGINAL_HISTORY_EDIT, "history.original_edit", Command, Some("EditOriginalHistory"), Some("OriginalHistoryReceipt");
    ContinuationOrigin, CONTINUATION_ORIGIN, "history.continuation_origin", Query, Some("ContinuationOriginQuery"), Some("ContinuationOrigin");
    HistoricalSessionReview, HISTORICAL_SESSION_REVIEW, "history.session_review", Query, Some("HistoricalSessionQuery"), Some("HistoricalSessionReview");
    HistoricalRecordedMessage, HISTORICAL_RECORDED_MESSAGE, "history.recorded_message", Query, Some("HistoricalMessageQuery"), Some("HistoricalMessagePage");
    HistoricalMessage, HISTORICAL_MESSAGE, "history.session_message", Query, Some("HistoricalMessageQuery"), Some("HistoricalMessagePage");
    HistoricalSessionContinue, HISTORICAL_SESSION_CONTINUE, "history.session_continue", Command, Some("ContinueHistoricalSession"), Some("HistoricalContinuation");
    IndexedHistoryList, INDEXED_HISTORY_LIST, "history.index_list", Query, Some("IndexedHistoryQuery"), Some("IndexedHistoryPage");
    IndexedHistoryReview, INDEXED_HISTORY_REVIEW, "history.index_review", Query, Some("IndexedHistorySource"), Some("IndexedHistoryReview");
    IndexedHistoryRecover, INDEXED_HISTORY_RECOVER, "history.index_recover", Command, Some("RecoverIndexedHistoryRequest"), Some("RecoveredIndexedHistory");
    ProjectDirectory, PROJECT_DIRECTORY, "project.directory", Query, Some("ReadProjectDirectoryRequest"), Some("ReadProjectDirectoryResponse");
    ProjectSetPinned, PROJECT_SET_PINNED, "project.set_pinned", Command, Some("SetProjectPinnedRequest"), Some("SetProjectPinnedResponse");
    ProjectEdit, PROJECT_EDIT, "project.edit", Command, Some("EditProjectRequest"), Some("EditProjectResponse");
    ProjectWorkspaceRoots, PROJECT_WORKSPACE_ROOTS, "project.workspaceRoots", Query, Some("ListWorkspaceRootsRequest"), Some("WorkspaceRootsResponse");
    ProjectWorkspaceFolders, PROJECT_WORKSPACE_FOLDERS, "project.workspaceFolders", Query, Some("ListWorkspaceFoldersRequest"), Some("WorkspaceFolderResponse");
    ProjectOpenWorkspace, PROJECT_OPEN_WORKSPACE, "project.openWorkspace", Command, Some("OpenWorkspaceRequest"), Some("WorkspaceOpenResponse");
    ProjectWorkspaceOpenStatus, PROJECT_WORKSPACE_OPEN_STATUS, "project.workspaceOpenStatus", Query, Some("WorkspaceOpenStatusRequest"), Some("WorkspaceOpenResponse");
    SettingsGitCoAuthor, SETTINGS_GIT_CO_AUTHOR, "settings.git_co_author", Query, Some("ReadGitCoAuthorRequest"), Some("GitCoAuthorSetting");
    SettingsGitCoAuthorSet, SETTINGS_GIT_CO_AUTHOR_SET, "settings.git_co_author.set", Command, Some("GitCoAuthorSetting"), Some("GitCoAuthorSetting");
    SettingsPromptSuggestion, SETTINGS_PROMPT_SUGGESTION, "settings.prompt_suggestion", Query, Some("ReadPromptSuggestionRequest"), Some("PromptSuggestionSetting");
    SettingsPromptSuggestionSet, SETTINGS_PROMPT_SUGGESTION_SET, "settings.prompt_suggestion.set", Command, Some("PromptSuggestionSetting"), Some("PromptSuggestionSetting");
    SessionCreate, SESSION_CREATE, "session.create", Command, Some("CreateSessionRequest"), Some("SessionView");
    SessionOpen, SESSION_OPEN, "session.open", Command, Some("SessionRequest"), Some("SessionView");
    SessionAutoName, SESSION_AUTO_NAME, "session.auto_name", Command, Some("NameSessionRequest"), Some("EditSessionResponse");
    SessionEdit, SESSION_EDIT, "session.edit", Command, Some("EditSessionRequest"), Some("EditSessionResponse");
    SessionBootstrap, SESSION_BOOTSTRAP, "session.bootstrap", Command, Some("BootstrapSessionRequest"), Some("LaunchFlowResponse");
    SessionNewFlow, SESSION_NEW_FLOW, "session.new_flow", Command, Some("NewSessionFlowRequest"), Some("LaunchFlowResponse");
    SessionFlows, SESSION_FLOWS, "session.flows", Query, Some("ListFlowsRequest"), Some("FlowListPage");
    SessionSelectFlow, SESSION_SELECT_FLOW, "session.select_flow", Command, Some("FlowRequest"), Some("SessionView");
    SessionAccess, SESSION_ACCESS, "session.access", Query, Some("ReadSessionAccessRequest"), Some("ReadSessionAccessResponse");
    SessionGrantAccess, SESSION_GRANT_ACCESS, "session.grant_access", Command, Some("GrantSessionAccessRequest"), Some("GrantSessionAccessResponse");
    SessionRevokeAccess, SESSION_REVOKE_ACCESS, "session.revoke_access", Command, Some("RevokeSessionAccessRequest"), Some("RevokeSessionAccessResponse");
    FlowGet, FLOW_GET, "flow.get", Command, Some("FlowRequest"), None;
    FlowExecution, FLOW_EXECUTION, "flow.execution", Query, Some("FlowExecutionRequest"), Some("FlowExecutionResponse");
    FlowGoalPanel, FLOW_GOAL_PANEL, "flow.goal_panel", Query, Some("FlowGoalPanelRequest"), Some("FlowGoalPanel");
    FlowGoalEdit, FLOW_GOAL_EDIT, "flow.goal_edit", Command, Some("FlowGoalEdit"), Some("FlowGoalPanel");
    FlowMcpBrowse, FLOW_MCP_BROWSE, "flow.mcp_browse", Command, Some("BrowseMcpRequest"), Some("McpBrowsePage");
    FlowMcpConfig, FLOW_MCP_CONFIG, "flow.mcp_config", Query, Some("McpConfigQuery"), Some("McpConfigPage");
    FlowMcpTest, FLOW_MCP_TEST, "flow.mcp_test", Command, Some("McpConfigTest"), Some("McpTestReceipt");
    FlowProjectStorage, FLOW_PROJECT_STORAGE, "flow.project_storage", Query, Some("FlowRequest"), Some("FlowProjectStorage");
    FlowProjectStorageSet, FLOW_PROJECT_STORAGE_SET, "flow.project_storage.set", Command, Some("SetProjectStorageRequest"), Some("FlowProjectStorage");
    FlowModelTest, FLOW_MODEL_TEST, "flow.model_test", Command, Some("ModelProbeRequest"), Some("ModelProbeReceipt");
    FlowProviders, FLOW_PROVIDERS, "flow.providers", Query, Some("ProviderQuery"), Some("ProviderPage");
    FlowProviderTest, FLOW_PROVIDER_TEST, "flow.provider_test", Command, Some("ProviderProbe"), Some("ModelProbeReceipt");
    FlowTerminals, FLOW_TERMINALS, "flow.terminals", Query, Some("TerminalQuery"), Some("TerminalDirectory");
    FlowTerminalScreen, FLOW_TERMINAL_SCREEN, "flow.terminal_screen", Query, Some("TerminalScreenQuery"), Some("TerminalFrame");
    FlowTerminalResize, FLOW_TERMINAL_RESIZE, "flow.terminal_resize", Command, Some("TerminalSize"), Some("TerminalSize");
    FlowTerminalStop, FLOW_TERMINAL_STOP, "flow.terminal_stop", Command, Some("TerminalStop"), Some("TerminalStopReceipt");
    FlowTimers, FLOW_TIMERS, "flow.timers", Query, Some("ReadFlowTimers"), Some("FlowTimersPage");
    FlowCancelTimer, FLOW_CANCEL_TIMER, "flow.cancel_timer", Command, Some("CancelTimerRequest"), Some("CancelTimerResponse");
    FlowMedia, FLOW_MEDIA, "flow.media", Query, Some("ReadFlowMedia"), Some("FlowMediaChunk");
    FlowPreviewBlock, FLOW_PREVIEW_BLOCK, "flow.preview_block", Query, Some("ReadFlowPreviewBlock"), Some("FlowPreviewBlockResponse");
    FlowPreviewInteract, FLOW_PREVIEW_INTERACT, "flow.preview_interact", Command, Some("InteractFlowPreviewBlock"), Some("FlowPreviewInteractResponse");
    ProjectPreviewTopics, PROJECT_PREVIEW_TOPICS, "project.preview_topics", Query, Some("ListProjectPreviews"), Some("ProjectPreviewsResponse");
    ProjectPreviewTopic, PROJECT_PREVIEW_TOPIC, "project.preview_topic", Query, Some("ReadProjectPreviewTopic"), Some("ProjectPreviewTopicResponse");
    WorkspaceTeleportProbe, WORKSPACE_TELEPORT_PROBE, "workspace.teleport_probe", Query, Some("TeleportProbeRequest"), Some("TeleportProbeResponse");
    WorkspaceTeleportExec, WORKSPACE_TELEPORT_EXEC, "workspace.teleport_exec", Command, Some("TeleportExecRequest"), Some("TeleportExecResponse");
    FlowMediaSettings, FLOW_MEDIA_SETTINGS, "flow.media_settings", Query, Some("MediaSettingsQuery"), Some("MediaSettingsPage");
    FlowMediaSettingsEdit, FLOW_MEDIA_SETTINGS_EDIT, "flow.media_settings_edit", Command, Some("MediaSettingsEdit"), Some("MediaSettingsReceipt");
    FlowProviderLogin, FLOW_PROVIDER_LOGIN, "flow.provider_login", Command, Some("StartProviderLogin"), Some("ProviderLoginReceipt");
    FlowProviderLoginStatus, FLOW_PROVIDER_LOGIN_STATUS, "flow.provider_login_status", Query, Some("ProviderLoginSource"), Some("ProviderLoginReceipt");
    FlowProviderAccount, FLOW_PROVIDER_ACCOUNT, "flow.provider_account", Command, Some("ProviderAccountRequest"), Some("ProviderAccountReceipt");
    FlowProviderEdit, FLOW_PROVIDER_EDIT, "flow.provider_edit", Command, Some("ProviderEdit"), Some("ModelDefinitionReceipt");
    FlowModelDefinitions, FLOW_MODEL_DEFINITIONS, "flow.model_definitions", Query, Some("ModelDefinitionsQuery"), Some("ModelDefinitionsPage");
    FlowModelDefinitionEdit, FLOW_MODEL_DEFINITION_EDIT, "flow.model_definition_edit", Command, Some("ModelDefinitionEdit"), Some("ModelDefinitionReceipt");
    FlowMcpConfigEdit, FLOW_MCP_CONFIG_EDIT, "flow.mcp_config_edit", Command, Some("McpConfigEdit"), Some("McpConfigReceipt");
    FlowMcpReload, FLOW_MCP_RELOAD, "flow.mcp_reload", Command, Some("FlowRequest"), Some("McpReloadReceipt");
    FlowKnowledgeOrganize, FLOW_KNOWLEDGE_ORGANIZE, "flow.knowledge_organize", Command, Some("KnowledgeOrganizationRequest"), Some("KnowledgeOrganizationPage");
    FlowKnowledgeEdit, FLOW_KNOWLEDGE_EDIT, "flow.knowledge_edit", Command, Some("EditKnowledgeRequest"), Some("KnowledgeReceipt");
    FlowKnowledge, FLOW_KNOWLEDGE, "flow.knowledge", Query, Some("FlowKnowledgeRequest"), Some("FlowKnowledgePage");
    FlowHistorySearch, FLOW_HISTORY_SEARCH, "flow.history_search", Query, Some("SearchHistoryRequest"), Some("SearchHistoryResponse");
    FlowOverview, FLOW_OVERVIEW, "flow.overview", Query, Some("FlowRequest"), Some("FlowOverviewResponse");
    FlowOverviewResources, FLOW_OVERVIEW_RESOURCES, "flow.overview_resources", Query, Some("FlowRequest"), Some("FlowOverviewResourcesResponse");
    FlowWorkspace, FLOW_WORKSPACE, "flow.workspace", Query, Some("FlowRequest"), Some("FlowWorkspaceDetails");
    FlowComposer, FLOW_COMPOSER, "flow.composer", Query, Some("FlowComposerRequest"), Some("FlowComposerResponse");
    FlowPromptSuggestion, FLOW_PROMPT_SUGGESTION, "flow.prompt_suggestion", Query, Some("FlowPromptSuggestionRequest"), Some("FlowPromptSuggestionResponse");
    FlowComposerPrepare, FLOW_COMPOSER_PREPARE, "flow.composer.prepare", Command, Some("FlowRequest"), Some("FlowComposerResponse");
    FlowCommandCompletions, FLOW_COMMAND_COMPLETIONS, "flow.command_completions", Query, Some("CommandCompletionQuery"), Some("CommandCompletions");
    FlowPathCompletions, FLOW_PATH_COMPLETIONS, "flow.path_completions", Query, Some("ImagePathQuery"), Some("ImagePathCompletions");
    FlowImagePaths, FLOW_IMAGE_PATHS, "flow.image_paths", Query, Some("ImagePathQuery"), Some("ImagePathCompletions");
    FlowComposerPreferenceSet, FLOW_COMPOSER_PREFERENCE_SET, "flow.composer.preference.set", Command, Some("SetComposerPreferenceRequest"), Some("ComposerPreferenceResponse");
    FlowComposerPreferenceStatus, FLOW_COMPOSER_PREFERENCE_STATUS, "flow.composer.preference.status", Query, Some("ComposerPreferenceStatusRequest"), Some("ComposerPreferenceResponse");
    FlowControl, FLOW_CONTROL, "flow.control", Command, Some("ControlFlowRequest"), Some("ControlFlowResponse");
    FlowControlBatch, FLOW_CONTROL_BATCH, "flow.control_batch", Command, Some("ControlFlowBatchRequest"), Some("FlowControlBatchRecord");
    FlowControlStatus, FLOW_CONTROL_STATUS, "flow.control_status", Command, Some("ControlFlowStatusRequest"), Some("FlowControlBatchRecord");
    FlowControlHistory, FLOW_CONTROL_HISTORY, "flow.control_history", Query, Some("FlowControlHistoryRequest"), Some("FlowControlHistoryPage");
    FlowLaunch, FLOW_LAUNCH, "flow.launch", Command, Some("LaunchFlowRequest"), Some("LaunchFlowResponse");
    FlowBind, FLOW_BIND, "flow.bind", Command, Some("FlowRequest"), Some("BindFlowResponse");
    FlowInvoke, FLOW_INVOKE, "flow.invoke", Command, Some("InvokeFlowRequest"), Some("InvokeFlowResponse");
    FlowSubmit, FLOW_SUBMIT, "flow.submit", Command, Some("SubmitFlowRequest"), Some("SubmitFlowResponse");
    FlowNudge, FLOW_NUDGE, "flow.nudge", Command, Some("SubmitFlowRequest"), Some("SubmitFlowResponse");
    FlowCourseCorrect, FLOW_COURSE_CORRECT, "flow.course_correct", Command, Some("SubmitFlowRequest"), Some("SubmitFlowResponse");
    FlowRedirect, FLOW_REDIRECT, "flow.redirect", Command, Some("SubmitFlowRequest"), Some("SubmitFlowResponse");
    QuestionStart, QUESTION_START, "question.start", Command, Some("StartQuestionRequest"), Some("StartQuestionResponse");
    QuestionStatus, QUESTION_STATUS, "question.status", Query, Some("QuestionStatusRequest"), Some("QuestionStatusResponse");
    QuestionTranscript, QUESTION_TRANSCRIPT, "question.transcript", Query, Some("ReadQuestionTranscriptRequest"), Some("ReadQuestionTranscriptResponse");
    QuestionImage, QUESTION_IMAGE, "question.image", Query, Some("ReadQuestionImageRequest"), Some("ReadQuestionImageResponse");
    QuestionObserve, QUESTION_OBSERVE, "question.observe", Query, Some("ReadQuestionObservationRequest"), Some("ReadQuestionObservationResponse");
    QuestionFollowup, QUESTION_FOLLOWUP, "question.followup", Command, Some("QuestionFollowupRequest"), Some("QuestionFollowupResponse");
    QuestionFollowupStatus, QUESTION_FOLLOWUP_STATUS, "question.followup_status", Query, Some("QuestionFollowupStatusRequest"), Some("QuestionFollowupStatusResponse");
    QuestionExecution, QUESTION_EXECUTION, "question.execution", Query, Some("QuestionExecutionRequest"), Some("QuestionExecutionResponse");
    QuestionStop, QUESTION_STOP, "question.stop", Command, Some("QuestionStopRequest"), Some("QuestionStopResponse");
    QuestionDiscard, QUESTION_DISCARD, "question.discard", Command, Some("QuestionDiscardRequest"), Some("QuestionDiscardResponse");
    QuestionDiscardStatus, QUESTION_DISCARD_STATUS, "question.discard_status", Query, Some("QuestionDiscardStatusRequest"), Some("QuestionDiscardResponse");
    QuestionRefresh, QUESTION_REFRESH, "question.refresh", Command, Some("QuestionRefreshRequest"), Some("QuestionRefreshResponse");
    QuestionRefreshStatus, QUESTION_REFRESH_STATUS, "question.refresh_status", Query, Some("QuestionRefreshStatusRequest"), Some("QuestionRefreshStatusResponse");
    QuestionKeep, QUESTION_KEEP, "question.keep", Command, Some("QuestionKeepRequest"), Some("QuestionKeepResponse");
    QuestionKeepStatus, QUESTION_KEEP_STATUS, "question.keep_status", Query, Some("QuestionKeepStatusRequest"), Some("QuestionKeepResponse");
    QuestionKeepInstalled, QUESTION_KEEP_INSTALLED, "question.keep_installed", Command, Some("QuestionKeepInstalledRequest"), Some("QuestionKeepResponse");
    QuestionModelCheck, QUESTION_MODEL_CHECK, "question.model_check", Query, Some("QuestionModelCheckRequest"), Some("QuestionModelCheckResponse");
    QuestionModelOptions, QUESTION_MODEL_OPTIONS, "question.model_options", Query, Some("QuestionModelOptionsRequest"), Some("QuestionModelOptionsResponse");
    QuestionPromptSuggestion, QUESTION_PROMPT_SUGGESTION, "question.prompt_suggestion", Query, Some("QuestionPromptSuggestionRequest"), Some("QuestionPromptSuggestionResponse");
    FlowInbox, FLOW_INBOX, "flow.inbox", Query, Some("ReadFlowInboxRequest"), Some("ReadFlowInboxResponse");
    FlowLinks, FLOW_LINKS, "flow.links", Query, Some("ReadLinks"), Some("LinksPage");
    FlowWatchDirectory, FLOW_WATCH_DIRECTORY, "flow.watch_directory", Query, Some("ReadWatchDirectory"), Some("WatchDirectoryPage");
    HostWatchDirectory, HOST_WATCH_DIRECTORY, "host.watch_directory", Query, Some("ReadHostWatchDirectory"), Some("HostWatchDirectoryPage");
    HostHistorySearch, HOST_HISTORY_SEARCH, "host.history_search", Query, Some("HostHistorySearchRequest"), Some("HostHistorySearchResponse");
    HostActivity, HOST_ACTIVITY, "host.activity", Query, Some("HostActivityRequest"), Some("HostActivityPage");
    FlowWatchers, FLOW_WATCHERS, "flow.watchers", Query, Some("ReadFlowWatchers"), Some("FlowWatchersPage");
    WorktreeDirectory, WORKTREE_DIRECTORY, "worktrees.directory", Query, Some("ReadWorktreeDirectory"), Some("WorktreeDirectoryPage");
    WorktreeRegistry, WORKTREE_REGISTRY, "worktrees.registry", Query, Some("ReadWorktreeRegistry"), Some("WorktreeRegistryView");
    WorktreeChange, WORKTREE_CHANGE, "worktrees.change", Command, Some("ChangeWorktree"), Some("WorktreeChangeResponse");
    HostWorktreeDirectory, HOST_WORKTREE_DIRECTORY, "host.worktrees_directory", Query, Some("ReadHostWorktreeDirectory"), Some("HostWorktreeDirectoryPage");
    HostWorktreeRegistry, HOST_WORKTREE_REGISTRY, "host.worktrees_registry", Query, Some("ReadHostWorktreeRegistry"), Some("HostWorktreeRegistryView");
    HostWorktreeChange, HOST_WORKTREE_CHANGE, "host.worktrees_change", Command, Some("ChangeHostWorktree"), Some("HostWorktreeChangeResponse");
    FlowSaveWatcher, FLOW_SAVE_WATCHER, "flow.save_watcher", Command, Some("SaveWatcherRequest"), Some("SaveWatcherResponse");
    FlowCancelWatcher, FLOW_CANCEL_WATCHER, "flow.cancel_watcher", Command, Some("CancelWatcherRequest"), Some("CancelWatcherResponse");
    FlowInboxHistory, FLOW_INBOX_HISTORY, "flow.inbox_history", Query, Some("ReadInboxHistory"), Some("InboxHistoryView");
    FlowInboxEdit, FLOW_INBOX_EDIT, "flow.inbox_edit", Command, Some("EditFlowInboxRequest"), Some("EditFlowInboxResponse");
    FlowInteractions, FLOW_INTERACTIONS, "flow.interactions", Query, Some("ReadFlowInteractionsRequest"), Some("ReadFlowInteractionsResponse");
    FlowInteractionReply, FLOW_INTERACTION_REPLY, "flow.interaction_reply", Command, Some("ReplyFlowInteractionRequest"), Some("FlowInteractionReplyResponse");
    FlowInteractionStatus, FLOW_INTERACTION_STATUS, "flow.interaction_status", Query, Some("FlowInteractionOperation"), Some("FlowInteractionReplyResponse");
    FlowSuggest, FLOW_SUGGEST, "flow.suggest", Command, Some("FlowSuggestionRequest"), Some("FlowSuggestionResponse");
    FlowCompactStart, FLOW_COMPACT_START, "flow.compact_start", Command, Some("StartManualCompactRequest"), Some("StartManualCompactResponse");
    FlowCompactResult, FLOW_COMPACT_RESULT, "flow.compact_result", Query, Some("FlowInteractionOperation"), Some("FlowCompactResultResponse");
    FlowInputStatus, FLOW_INPUT_STATUS, "flow.input_status", Query, Some("InputStatusRequest"), Some("InputStatusResponse");
    FlowConversation, FLOW_CONVERSATION, "flow.conversation", Query, Some("ReadConversationRequest"), Some("ReadConversationResponse");
    FlowConversationArtifact, FLOW_CONVERSATION_ARTIFACT, "flow.conversation_artifact", Query, Some("ReadConversationArtifactRequest"), Some("ReadConversationArtifactResponse");
    FlowRecordedMessage, FLOW_RECORDED_MESSAGE, "flow.recorded_message", Query, Some("ReadRecordedMessageRequest"), Some("ReadConversationMessageResponse");
    FlowConversationMessage, FLOW_CONVERSATION_MESSAGE, "flow.conversation_message", Query, Some("ReadConversationMessageRequest"), Some("ReadConversationMessageResponse");
    FlowConversationImage, FLOW_CONVERSATION_IMAGE, "flow.conversation_image", Query, Some("ReadConversationImageRequest"), Some("ReadConversationImageResponse");
    FlowConversationDiff, FLOW_CONVERSATION_DIFF, "flow.conversation_diff", Query, Some("ReadConversationDiffRequest"), Some("ReadConversationDiffResponse");
    FlowConversationLog, FLOW_CONVERSATION_LOG, "flow.conversation_log", Query, Some("ReadConversationLogRequest"), Some("ReadConversationLogResponse");
    FlowConversationUsage, FLOW_CONVERSATION_USAGE, "flow.conversation_usage", Query, Some("ReadConversationUsageRequest"), Some("ReadConversationUsageResponse");
    FlowConversationWorkflow, FLOW_CONVERSATION_WORKFLOW, "flow.conversation_workflow", Query, Some("ReadConversationWorkflowRequest"), Some("ReadConversationWorkflowResponse");
    FlowConversationWorkflowGraph, FLOW_CONVERSATION_WORKFLOW_GRAPH, "flow.conversation_workflow_graph", Query, Some("ReadConversationUsageRequest"), Some("ReadConversationWorkflowGraphResponse");
    FlowApprovalQueue, FLOW_APPROVAL_QUEUE, "flow.approval_queue", Query, Some("ReadFlowApprovalQueueRequest"), Some("FlowApprovalQueueResponse");
    FlowApprovalApply, FLOW_APPROVAL_APPLY, "flow.approval_apply", Command, Some("ApplyFlowApprovalRequest"), Some("FlowApprovalOperationResponse");
    FlowApprovalStatus, FLOW_APPROVAL_STATUS, "flow.approval_status", Query, Some("FlowApprovalOperation"), Some("FlowApprovalOperationResponse");
    FlowPreview, FLOW_PREVIEW, "flow.preview", Query, Some("ReadFlowPreviewRequest"), Some("ReadFlowPreviewResponse");
    FlowDrafts, FLOW_DRAFTS, "flow.drafts", Query, Some("ReadFlowDraftsRequest"), Some("ReadFlowDraftsResponse");
    FlowHistoryBranches, FLOW_HISTORY_BRANCHES, "flow.history_branches", Command, Some("HistoryBranchesRequest"), Some("HistoryBranchesResponse");
    FlowHistoryReview, FLOW_HISTORY_REVIEW, "flow.history_review", Command, Some("HistoryReviewRequest"), Some("HistoryReviewResponse");
    FlowForkSourceReview, FLOW_FORK_SOURCE_REVIEW, "flow.fork_source_review", Command, Some("ForkSourceReviewRequest"), Some("ForkSourceReviewResponse");
    SessionForkCreate, SESSION_FORK_CREATE, "session.fork_create", Command, Some("CreateForkRequest"), Some("ForkOperationResponse");
    SessionForkStatus, SESSION_FORK_STATUS, "session.fork_status", Query, Some("ForkStatusRequest"), Some("ForkOperationResponse");
    FlowHistoryBegin, FLOW_HISTORY_BEGIN, "flow.history_begin", Command, Some("HistoryOperationRequest"), Some("HistoryOperationRecord");
    FlowHistoryStop, FLOW_HISTORY_STOP, "flow.history_stop", Command, Some("HistoryOperationQuery"), Some("HistoryOperationRecord");
    FlowHistoryApply, FLOW_HISTORY_APPLY, "flow.history_apply", Command, Some("HistoryOperationQuery"), Some("HistoryOperationRecord");
    FlowHistoryAbort, FLOW_HISTORY_ABORT, "flow.history_abort", Command, Some("HistoryOperationQuery"), Some("HistoryOperationRecord");
    FlowHistoryStatus, FLOW_HISTORY_STATUS, "flow.history_status", Query, Some("HistoryOperationQuery"), Some("HistoryStatusResponse");
    FlowHistoryPending, FLOW_HISTORY_PENDING, "flow.history_pending", Query, Some("FlowRequest"), Some("HistoryPendingResponse");
    FlowHistoryReleaseHold, FLOW_HISTORY_RELEASE_HOLD, "flow.history_release_hold", Command, Some("HistorySource"), Some("HistoryHoldReleaseResponse");
    FlowHistoryRecoverInput, FLOW_HISTORY_RECOVER_INPUT, "flow.history_recover_input", Query, Some("HistoryRecoverInputRequest"), Some("HistoryRecoveredInput");
    FlowOutput, FLOW_OUTPUT, "flow.output", Query, Some("ReadFlowOutputRequest"), Some("FlowOutputPage");
    FlowOutputDetail, FLOW_OUTPUT_DETAIL, "flow.output_detail", Query, Some("ReadFlowOutputDetailRequest"), Some("FlowOutputDetail");
    FlowEvents, FLOW_EVENTS, "flow.events", Query, Some("ReadFlowEventsRequest"), Some("FlowEventPage");
    GoalRun, GOAL_RUN, "goal.run", Command, Some("RunFlowRequest"), None;
    GoalGet, GOAL_GET, "goal.get", Command, Some("GoalRequest"), None;
    GoalSet, GOAL_SET, "goal.set", Command, Some("GoalRequest"), None;
    GoalPause, GOAL_PAUSE, "goal.pause", Command, Some("GoalRequest"), None;
    GoalResume, GOAL_RESUME, "goal.resume", Command, Some("GoalRequest"), None;
    GoalClear, GOAL_CLEAR, "goal.clear", Command, Some("GoalRequest"), None;
    RunFlow, RUN_FLOW, "run_flow", Command, Some("RunFlowRequest"), Some("RunFlowResponse");
    CancelRun, CANCEL_RUN, "cancel_run", Command, Some("CancelRunRequest"), Some("CancelRunResponse");
    ListSessions, LIST_SESSIONS, "list_sessions", Query, Some("ListSessionsRequest"), Some("ListSessionsResponse");
    HostSessions, HOST_SESSIONS, "host.sessions", Query, Some("ReadHostSessions"), Some("HostSessionsPage");
    RenameSession, RENAME_SESSION, "rename_session", Command, None, Some("SessionSummary");
    ResolvePrompt, RESOLVE_PROMPT, "resolve_prompt", Command, Some("ResolvePromptRequest"), Some("ResolvePromptResponse");
    ListPermissionRequests, LIST_PERMISSION_REQUESTS, "list_permission_requests", Command, Some("ListPermissionRequestsRequest"), Some("ListPermissionRequestsResponse");
    CreatePermissionGroup, CREATE_PERMISSION_GROUP, "create_permission_group", Command, Some("CreatePermissionGroupRequest"), Some("PermissionGroupView");
    ResolvePermissionRequests, RESOLVE_PERMISSION_REQUESTS, "resolve_permission_requests", Command, Some("ResolvePermissionRequestsRequest"), Some("ResolvePermissionRequestsResponse");
}

/// Historical constant; the daemon does not dispatch this method.
pub const GET_EVENTS: &str = "get_events";

#[cfg(test)]
mod tests {
    use super::{ClientOperation, Method};

    #[test]
    fn client_outcomes_keep_owner_opening_separate_from_read_only_observation() {
        for method in [
            Method::SessionOpen,
            Method::FlowGet,
            Method::GoalGet,
            Method::ManagementGet,
            Method::FlowControlStatus,
            Method::FlowHistoryReview,
            Method::FlowInboxEdit,
            Method::FlowInteractionReply,
            Method::FlowApprovalApply,
            Method::FlowComposerPreferenceSet,
            Method::FlowComposerPrepare,
            Method::ListPermissionRequests,
        ] {
            assert_eq!(method.client_operation(), ClientOperation::Command);
        }
        for method in [
            Method::Capabilities,
            Method::SessionFlows,
            Method::FlowComposer,
            Method::FlowComposerPreferenceStatus,
            Method::FlowApprovalQueue,
            Method::FlowApprovalStatus,
            Method::FlowExecution,
            Method::FlowInputStatus,
            Method::FlowInbox,
            Method::FlowInteractions,
            Method::FlowInteractionStatus,
            Method::FlowCompactResult,
            Method::FlowHistoryStatus,
            Method::FlowOutput,
            Method::FlowEvents,
        ] {
            assert_eq!(method.client_operation(), ClientOperation::Query);
        }
        assert_eq!(
            serde_json::to_value(ClientOperation::Query).unwrap(),
            "query"
        );
        assert_eq!(
            serde_json::to_value(ClientOperation::Command).unwrap(),
            "command"
        );
    }
}
