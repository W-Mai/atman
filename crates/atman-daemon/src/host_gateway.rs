//! Target-bound routing between authenticated local execution hosts.

use std::{io, sync::Arc, time::Duration};

use atman_proto::{
    JsonRpcError, JsonRpcRequest, JsonRpcResponse, flows::FlowAddress, hosts::HostDescription,
    methods::Method,
};
use axum::{
    body::Body,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures::StreamExt;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{DaemonState, host_directory::HostRecord};

pub use atman_proto::hosts::GENERATION_HEADER;
pub const FORWARDED_HEADER: &str = "x-atman-rpc-forwarded";

pub(crate) struct HostRouting {
    token: String,
    rpc: reqwest::Client,
    stream: reqwest::Client,
}

impl HostRouting {
    pub(crate) fn new(token: String) -> io::Result<Self> {
        if token.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "host routing credential is empty",
            ));
        }
        let client = || {
            atman_runtime::tls::client_builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(3))
        };
        Ok(Self {
            token,
            rpc: client()
                .timeout(Duration::from_secs(30))
                .build()
                .map_err(io::Error::other)?,
            stream: client().build().map_err(io::Error::other)?,
        })
    }

    pub(crate) fn token(&self) -> &str {
        &self.token
    }

    pub(crate) fn check_token(&self, token: &str) -> io::Result<()> {
        if self.token == token {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "host routing credential is already configured",
            ))
        }
    }

    fn request(
        &self,
        record: &HostRecord,
        client: &reqwest::Client,
        path: &str,
    ) -> reqwest::RequestBuilder {
        client
            .post(format!("http://{}{path}", record.endpoint))
            .bearer_auth(&self.token)
            .header(GENERATION_HEADER, record.generation.to_string())
            .header(FORWARDED_HEADER, "1")
    }

    async fn describe(&self, record: &HostRecord) -> Result<HostDescription, JsonRpcError> {
        let request = JsonRpcRequest::new(1, atman_proto::methods::HOST_DESCRIBE, json!({}));
        let response = self
            .request(record, &self.rpc, "/rpc")
            .json(&request)
            .send()
            .await
            .map_err(|_| unavailable("host identity observation failed"))?;
        let response = decode(response, record, &request).await?;
        if let Some(error) = response.error {
            return Err(error);
        }
        let description: HostDescription = serde_json::from_value(
            response
                .result
                .ok_or_else(|| unavailable("host identity response is absent"))?,
        )
        .map_err(|_| unavailable("host identity response is invalid"))?;
        if description.generation != record.generation.to_string()
            || description.role != record.role
        {
            return Err(unavailable("host identity changed; refresh discovery"));
        }
        Ok(description)
    }
}

#[derive(Clone, Copy)]
enum Target {
    Session(Uuid),
    Profile,
}

fn parsed<T: DeserializeOwned>(
    params: &Value,
    session: impl FnOnce(T) -> Option<Uuid>,
) -> Option<Target> {
    let value = serde_json::from_value(params.clone()).ok()?;
    session(value)
        .filter(|id| !id.is_nil())
        .map(Target::Session)
}

pub(crate) fn conversation_detail_flow(method: Method, params: &Value) -> Option<FlowAddress> {
    use atman_proto::conversation::{
        ReadConversationArtifactRequest, ReadConversationDiffRequest, ReadConversationImageRequest,
        ReadConversationLogRequest, ReadConversationMessageRequest, ReadConversationUsageRequest,
        ReadConversationWorkflowRequest,
    };
    use serde::Deserialize;

    let flow = match method {
        Method::FlowConversationArtifact => {
            ReadConversationArtifactRequest::deserialize(params)
                .ok()?
                .locator
                .source
                .flow
        }
        Method::FlowRecordedMessage => {
            atman_proto::conversation::ReadRecordedMessageRequest::deserialize(params)
                .ok()?
                .locator
                .source
                .flow
        }
        Method::FlowConversationMessage => {
            ReadConversationMessageRequest::deserialize(params)
                .ok()?
                .locator
                .source
                .flow
        }
        Method::FlowConversationImage => {
            ReadConversationImageRequest::deserialize(params)
                .ok()?
                .locator
                .source
                .flow
        }
        Method::FlowConversationDiff => {
            ReadConversationDiffRequest::deserialize(params)
                .ok()?
                .locator
                .source
                .flow
        }
        Method::FlowConversationLog => {
            ReadConversationLogRequest::deserialize(params)
                .ok()?
                .locator
                .source
                .flow
        }
        Method::FlowConversationUsage | Method::FlowConversationWorkflowGraph => {
            ReadConversationUsageRequest::deserialize(params)
                .ok()?
                .locator
                .source
                .flow
        }
        Method::FlowConversationWorkflow => {
            ReadConversationWorkflowRequest::deserialize(params)
                .ok()?
                .locator
                .source
                .flow
        }
        _ => return None,
    };
    (!flow.session_id.0.is_nil()).then_some(flow)
}

fn target(method: Method, params: &Value) -> Option<Target> {
    use atman_proto::{flows::*, history::*};
    match method {
        Method::SessionCreate => {
            parsed::<CreateSessionRequest>(params, |value| Some(value.session_id.0))
        }
        Method::SessionOpen => parsed::<SessionRequest>(params, |value| Some(value.session_id.0)),
        Method::SessionAutoName => {
            parsed::<atman_proto::projects::NameSessionRequest>(params, |v| {
                Some(v.flow.session_id.0)
            })
        }
        Method::SessionEdit => {
            parsed::<atman_proto::projects::EditSessionRequest>(params, |value| {
                Some(value.session_id.0)
            })
        }
        Method::SessionBootstrap => {
            parsed::<BootstrapSessionRequest>(params, |value| Some(value.session_id.0))
        }
        Method::SessionNewFlow => {
            parsed::<NewSessionFlowRequest>(params, |value| Some(value.session_id.0))
        }
        Method::SessionFlows => {
            parsed::<ListFlowsRequest>(params, |value| Some(value.session_id.0))
        }
        Method::SessionAccess => {
            parsed::<atman_proto::access::ReadSessionAccessRequest>(params, |value| {
                Some(value.session_id)
            })
        }
        Method::SessionGrantAccess => {
            parsed::<atman_proto::access::GrantSessionAccessRequest>(params, |value| {
                Some(value.session_id)
            })
        }
        Method::SessionRevokeAccess => {
            parsed::<atman_proto::access::RevokeSessionAccessRequest>(params, |value| {
                Some(value.session_id)
            })
        }
        Method::SessionSelectFlow
        | Method::FlowProjectStorage
        | Method::FlowGet
        | Method::FlowBind
        | Method::FlowOverview
        | Method::FlowMcpReload
        | Method::FlowHistoryPending
        | Method::FlowOverviewResources
        | Method::FlowWorkspace => {
            parsed::<FlowRequest>(params, |value| Some(value.flow.session_id.0))
        }
        Method::FlowGoalPanel => {
            parsed::<atman_proto::overview::FlowGoalPanelRequest>(params, |value| {
                Some(value.flow.session_id.0)
            })
        }
        Method::FlowGoalEdit => parsed::<atman_proto::overview::FlowGoalEdit>(params, |value| {
            Some(value.flow.session_id.0)
        }),
        Method::FlowMcpConfig => parsed::<atman_proto::mcp_browser::McpConfigQuery>(params, |v| {
            Some(v.flow.session_id.0)
        }),
        Method::FlowMcpTest => {
            parsed::<atman_proto::mcp_browser::McpConfigTest>(params, |v| Some(v.flow.session_id.0))
        }
        Method::FlowProjectStorageSet => {
            parsed::<atman_proto::settings::SetProjectStorageRequest>(params, |v| {
                Some(v.flow.session_id.0)
            })
        }
        Method::FlowModelTest => {
            parsed::<atman_proto::model_definitions::ModelProbeRequest>(params, |v| {
                Some(v.flow.session_id.0)
            })
        }
        Method::FlowProviders => {
            parsed::<atman_proto::providers::ProviderQuery>(params, |v| Some(v.flow.session_id.0))
        }
        Method::FlowProviderTest => {
            parsed::<atman_proto::providers::ProviderProbe>(params, |v| Some(v.flow.session_id.0))
        }
        Method::FlowTerminals => {
            parsed::<atman_proto::terminals::TerminalQuery>(params, |v| Some(v.flow.session_id.0))
        }
        Method::FlowTerminalScreen => {
            parsed::<atman_proto::terminals::TerminalScreenQuery>(params, |v| {
                Some(v.flow.session_id.0)
            })
        }
        Method::FlowTerminalResize => {
            parsed::<atman_proto::terminals::TerminalSize>(params, |v| Some(v.flow.session_id.0))
        }
        Method::FlowTerminalStop => {
            parsed::<atman_proto::terminals::TerminalStop>(params, |v| Some(v.flow.session_id.0))
        }
        Method::FlowTimers => {
            parsed::<atman_proto::timers::ReadFlowTimers>(params, |v| Some(v.flow.session_id.0))
        }
        Method::FlowCancelTimer => {
            parsed::<atman_proto::timers::CancelTimerRequest>(params, |v| Some(v.flow.session_id.0))
        }
        Method::FlowMedia => {
            parsed::<atman_proto::media::ReadFlowMedia>(params, |v| Some(v.flow.session_id.0))
        }
        Method::FlowPreviewBlock => {
            parsed::<atman_proto::preview_artifact::ReadFlowPreviewBlock>(params, |v| {
                Some(v.flow.session_id.0)
            })
        }
        Method::FlowPreviewInteract => parsed::<
            atman_proto::preview_artifact::InteractFlowPreviewBlock,
        >(params, |v| Some(v.flow.session_id.0)),
        Method::FlowMediaSettings => {
            parsed::<atman_proto::media_settings::MediaSettingsQuery>(params, |v| {
                Some(v.flow.session_id.0)
            })
        }
        Method::FlowMediaSettingsEdit => {
            parsed::<atman_proto::media_settings::MediaSettingsEdit>(params, |v| {
                Some(v.flow.session_id.0)
            })
        }
        Method::FlowProviderLogin => {
            parsed::<atman_proto::providers::StartProviderLogin>(params, |v| {
                Some(v.source.flow.session_id.0)
            })
        }
        Method::FlowProviderLoginStatus => {
            parsed::<atman_proto::providers::ProviderLoginSource>(params, |v| {
                Some(v.flow.session_id.0)
            })
        }
        Method::FlowProviderAccount => {
            parsed::<atman_proto::providers::ProviderAccountRequest>(params, |v| {
                Some(v.flow.session_id.0)
            })
        }
        Method::FlowProviderEdit => {
            parsed::<atman_proto::providers::ProviderEdit>(params, |v| Some(v.flow.session_id.0))
        }
        Method::FlowModelDefinitions => parsed::<
            atman_proto::model_definitions::ModelDefinitionsQuery,
        >(params, |v| Some(v.flow.session_id.0)),
        Method::FlowModelDefinitionEdit => parsed::<
            atman_proto::model_definitions::ModelDefinitionEdit,
        >(params, |v| Some(v.flow.session_id.0)),
        Method::FlowMcpConfigEdit => {
            parsed::<atman_proto::mcp_browser::McpConfigEdit>(params, |v| Some(v.flow.session_id.0))
        }
        Method::FlowMcpBrowse => {
            parsed::<atman_proto::mcp_browser::BrowseMcpRequest>(params, |v| {
                Some(v.flow.session_id.0)
            })
        }
        Method::FlowKnowledgeOrganize => parsed::<
            atman_proto::knowledge::KnowledgeOrganizationRequest,
        >(params, |v| Some(v.flow.session_id.0)),
        Method::ContinuationOrigin => {
            parsed::<atman_proto::indexed_history::ContinuationOriginQuery>(params, |q| {
                Some(q.session)
            })
        }
        Method::HistoricalSessionContinue => parsed::<
            atman_proto::indexed_history::ContinueHistoricalSession,
        >(params, |v| Some(v.destination)),
        Method::FlowKnowledgeEdit => {
            parsed::<atman_proto::knowledge::EditKnowledgeRequest>(params, |v| {
                Some(v.flow.session_id.0)
            })
        }
        Method::FlowKnowledge => {
            parsed::<atman_proto::knowledge::FlowKnowledgeRequest>(params, |value| {
                Some(value.flow.session_id.0)
            })
        }
        Method::FlowHistorySearch => {
            parsed::<SearchHistoryRequest>(params, |value| Some(value.flow.session_id.0))
        }
        Method::FlowExecution => {
            parsed::<atman_proto::execution::FlowExecutionRequest>(params, |value| {
                Some(value.flow.session_id.0)
            })
        }
        Method::FlowSuggest => {
            parsed::<atman_proto::interactions::FlowSuggestionRequest>(params, |v| {
                Some(v.flow.session_id.0)
            })
        }
        Method::FlowCompactStart => {
            parsed::<atman_proto::interactions::StartManualCompactRequest>(params, |v| {
                Some(v.flow.session_id.0)
            })
        }
        Method::FlowInteractions => {
            parsed::<atman_proto::interactions::ReadFlowInteractionsRequest>(params, |value| {
                Some(value.flow.session_id.0)
            })
        }
        Method::FlowInteractionReply => {
            parsed::<atman_proto::interactions::ReplyFlowInteractionRequest>(params, |value| {
                Some(value.operation.flow.session_id.0)
            })
        }
        Method::FlowInteractionStatus | Method::FlowCompactResult => {
            parsed::<atman_proto::interactions::FlowInteractionOperation>(params, |value| {
                Some(value.flow.session_id.0)
            })
        }
        Method::FlowComposer => {
            parsed::<atman_proto::composer::FlowComposerRequest>(params, |value| {
                Some(value.flow.session_id.0)
            })
        }
        Method::FlowPromptSuggestion => {
            parsed::<atman_proto::composer::FlowPromptSuggestionRequest>(params, |value| {
                Some(value.flow.session_id.0)
            })
        }
        Method::FlowComposerPrepare => {
            parsed::<FlowRequest>(params, |value| Some(value.flow.session_id.0))
        }
        Method::FlowImagePaths | Method::FlowPathCompletions => {
            parsed::<atman_proto::composer::ImagePathQuery>(params, |v| Some(v.flow.session_id.0))
        }
        Method::FlowCommandCompletions => {
            parsed::<atman_proto::composer::CommandCompletionQuery>(params, |v| {
                Some(v.flow.session_id.0)
            })
        }
        Method::FlowComposerPreferenceSet => {
            parsed::<atman_proto::composer::SetComposerPreferenceRequest>(params, |value| {
                Some(value.flow.session_id.0)
            })
        }
        Method::FlowComposerPreferenceStatus => {
            parsed::<atman_proto::composer::ComposerPreferenceStatusRequest>(params, |value| {
                Some(value.flow.session_id.0)
            })
        }
        Method::FlowControl => {
            parsed::<ControlFlowRequest>(params, |value| Some(value.flow.session_id.0))
        }
        Method::FlowLaunch => {
            parsed::<LaunchFlowRequest>(params, |value| Some(value.flow.session_id.0))
        }
        Method::FlowInvoke => {
            parsed::<InvokeFlowRequest>(params, |value| Some(value.flow.session_id.0))
        }
        Method::FlowSubmit
        | Method::FlowNudge
        | Method::FlowCourseCorrect
        | Method::FlowRedirect => {
            parsed::<SubmitFlowRequest>(params, |value| Some(value.flow.session_id.0))
        }
        Method::QuestionStart => {
            parsed::<atman_proto::questions::StartQuestionRequest>(params, |value| {
                Some(value.identity.source.session_id.0)
            })
        }
        Method::QuestionStatus => {
            parsed::<atman_proto::questions::QuestionStatusRequest>(params, |value| {
                Some(value.identity.source.session_id.0)
            })
        }
        Method::QuestionTranscript => {
            parsed::<atman_proto::questions::ReadQuestionTranscriptRequest>(params, |value| {
                Some(value.identity.source.session_id.0)
            })
        }
        Method::QuestionImage => {
            parsed::<atman_proto::questions::ReadQuestionImageRequest>(params, |value| {
                Some(value.locator.question.identity.source.session_id.0)
            })
        }
        Method::QuestionObserve => {
            parsed::<atman_proto::questions::ReadQuestionObservationRequest>(params, |value| {
                Some(value.page.identity.source.session_id.0)
            })
        }
        Method::QuestionFollowup => {
            parsed::<atman_proto::questions::QuestionFollowupRequest>(params, |value| {
                Some(value.question.identity.source.session_id.0)
            })
        }
        Method::QuestionFollowupStatus => {
            parsed::<atman_proto::questions::QuestionFollowupStatusRequest>(params, |value| {
                Some(value.question.identity.source.session_id.0)
            })
        }
        Method::QuestionExecution => {
            parsed::<atman_proto::questions::QuestionExecutionRequest>(params, |value| {
                Some(value.question.identity.source.session_id.0)
            })
        }
        Method::QuestionStop => {
            parsed::<atman_proto::questions::QuestionStopRequest>(params, |value| {
                Some(value.question.identity.source.session_id.0)
            })
        }
        Method::QuestionDiscard => {
            parsed::<atman_proto::questions::QuestionDiscardRequest>(params, |value| {
                Some(value.question.identity.source.session_id.0)
            })
        }
        Method::QuestionDiscardStatus => {
            parsed::<atman_proto::questions::QuestionDiscardStatusRequest>(params, |value| {
                Some(value.question.identity.source.session_id.0)
            })
        }
        Method::QuestionRefresh => {
            parsed::<atman_proto::questions::QuestionRefreshRequest>(params, |value| {
                Some(value.question.identity.source.session_id.0)
            })
        }
        Method::QuestionRefreshStatus => {
            parsed::<atman_proto::questions::QuestionRefreshStatusRequest>(params, |value| {
                Some(value.question.identity.source.session_id.0)
            })
        }
        Method::QuestionKeep => {
            parsed::<atman_proto::questions::QuestionKeepRequest>(params, |value| {
                Some(value.question.identity.source.session_id.0)
            })
        }
        Method::QuestionKeepStatus => {
            parsed::<atman_proto::questions::QuestionKeepStatusRequest>(params, |value| {
                Some(value.question.identity.source.session_id.0)
            })
        }
        Method::QuestionKeepInstalled => {
            parsed::<atman_proto::questions::QuestionKeepInstalledRequest>(params, |value| {
                Some(value.question.identity.source.session_id.0)
            })
        }
        Method::QuestionModelCheck => {
            parsed::<atman_proto::questions::QuestionModelCheckRequest>(params, |value| {
                Some(value.question.identity.source.session_id.0)
            })
        }
        Method::QuestionModelOptions => {
            parsed::<atman_proto::questions::QuestionModelOptionsRequest>(params, |value| {
                Some(value.flow.session_id.0)
            })
        }
        Method::QuestionPromptSuggestion => {
            parsed::<atman_proto::questions::QuestionPromptSuggestionRequest>(params, |value| {
                Some(value.question.identity.source.session_id.0)
            })
        }
        Method::FlowInbox => parsed::<atman_proto::inbox::ReadFlowInboxRequest>(params, |value| {
            Some(value.flow.session_id.0)
        }),
        Method::FlowLinks => parsed::<atman_proto::directories::ReadLinks>(params, |value| {
            Some(value.flow.session_id.0)
        }),
        Method::FlowWatchDirectory => {
            parsed::<atman_proto::directories::ReadWatchDirectory>(params, |value| {
                Some(value.flow.session_id.0)
            })
        }
        Method::FlowWatchers => {
            parsed::<atman_proto::directories::ReadFlowWatchers>(params, |value| {
                Some(value.flow.session_id.0)
            })
        }
        Method::FlowSaveWatcher => {
            parsed::<atman_proto::directories::SaveWatcherRequest>(params, |value| {
                Some(value.flow.session_id.0)
            })
        }
        Method::FlowCancelWatcher => {
            parsed::<atman_proto::directories::CancelWatcherRequest>(params, |value| {
                Some(value.flow.session_id.0)
            })
        }
        Method::FlowInboxHistory => {
            parsed::<atman_proto::inbox::ReadInboxHistory>(params, |value| {
                Some(value.flow.session_id.0)
            })
        }
        Method::FlowInboxEdit => {
            parsed::<atman_proto::inbox::EditFlowInboxRequest>(params, |value| {
                Some(value.flow.session_id.0)
            })
        }
        Method::FlowInputStatus => {
            parsed::<InputStatusRequest>(params, |value| Some(value.flow.session_id.0))
        }
        Method::FlowConversation => {
            parsed::<atman_proto::conversation::ReadConversationRequest>(params, |value| {
                Some(value.flow.session_id.0)
            })
        }
        Method::FlowConversationArtifact
        | Method::FlowRecordedMessage
        | Method::FlowConversationMessage
        | Method::FlowConversationImage
        | Method::FlowConversationDiff
        | Method::FlowConversationLog
        | Method::FlowConversationWorkflow
        | Method::FlowConversationWorkflowGraph
        | Method::FlowConversationUsage => {
            conversation_detail_flow(method, params).map(|flow| Target::Session(flow.session_id.0))
        }
        Method::FlowApprovalQueue => {
            parsed::<atman_proto::approvals::ReadFlowApprovalQueueRequest>(params, |value| {
                Some(value.flow.session_id.0)
            })
        }
        Method::FlowApprovalApply => {
            parsed::<atman_proto::approvals::ApplyFlowApprovalRequest>(params, |value| {
                Some(value.operation.flow.session_id.0)
            })
        }
        Method::FlowApprovalStatus => {
            parsed::<atman_proto::approvals::FlowApprovalOperation>(params, |value| {
                Some(value.flow.session_id.0)
            })
        }
        Method::FlowPreview => {
            parsed::<atman_proto::preview::ReadFlowPreviewRequest>(params, |value| {
                Some(value.flow.session_id.0)
            })
        }
        Method::FlowDrafts => parsed::<atman_proto::live::ReadFlowDraftsRequest>(params, |value| {
            Some(value.flow.session_id.0)
        }),
        Method::FlowHistoryRecoverInput => {
            parsed::<HistoryRecoverInputRequest>(params, |value| Some(value.flow.session_id.0))
        }
        Method::FlowHistoryBranches => {
            parsed::<HistoryBranchesRequest>(params, |value| Some(value.flow.session_id.0))
        }
        Method::FlowHistoryReview => {
            parsed::<HistoryReviewRequest>(params, |value| Some(value.flow.session_id.0))
        }
        Method::FlowHistoryReleaseHold => {
            parsed::<HistorySource>(params, |value| Some(value.flow.session_id.0))
        }
        Method::FlowForkSourceReview => parsed::<ForkSourceReviewRequest>(params, |value| {
            Some(value.observed.flow.session_id.0)
        }),
        Method::SessionForkCreate => parsed::<CreateForkRequest>(params, |value| {
            Some(value.review.observed.flow.session_id.0)
        }),
        Method::FlowHistoryBegin => {
            parsed::<HistoryOperationRequest>(params, |value| Some(value.flow.session_id.0))
        }
        Method::FlowHistoryStop
        | Method::FlowHistoryApply
        | Method::FlowHistoryAbort
        | Method::FlowHistoryStatus => {
            parsed::<HistoryOperationQuery>(params, |value| Some(value.flow.session_id.0))
        }
        Method::FlowOutput => {
            parsed::<ReadFlowOutputRequest>(params, |value| Some(value.flow.session_id.0))
        }
        Method::FlowOutputDetail => {
            parsed::<ReadFlowOutputDetailRequest>(params, |value| Some(value.flow.session_id.0))
        }
        Method::FlowEvents => {
            parsed::<ReadFlowEventsRequest>(params, |value| Some(value.flow.session_id.0))
        }
        Method::GoalGet
        | Method::GoalSet
        | Method::GoalPause
        | Method::GoalResume
        | Method::GoalClear => {
            parsed::<atman_proto::GoalRequest>(params, |value| Some(value.session_id.0))
        }
        Method::ListPermissionRequests => {
            parsed::<atman_proto::ListPermissionRequestsRequest>(params, |value| {
                Some(value.target.session_id.0)
            })
        }
        Method::CreatePermissionGroup => {
            parsed::<atman_proto::CreatePermissionGroupRequest>(params, |value| {
                Some(value.target.session_id.0)
            })
        }
        Method::ResolvePermissionRequests => {
            parsed::<atman_proto::ResolvePermissionRequestsRequest>(params, |value| {
                Some(value.target.session_id.0)
            })
        }
        Method::ResolvePrompt => parsed::<atman_proto::ResolvePromptRequest>(params, |value| {
            value.session_id.map(|id| id.0)
        }),
        Method::ManagementGet | Method::ManagementOpen => {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Empty {}
            serde_json::from_value::<Empty>(params.clone())
                .ok()
                .map(|_| Target::Profile)
        }
        Method::ProjectSetPinned => crate::project_directory::parse_pin(params.clone())
            .ok()
            .map(|_| Target::Profile),
        Method::ProjectEdit => crate::project_directory::parse_edit(params.clone())
            .ok()
            .map(|_| Target::Profile),
        Method::ProjectWorkspaceRoots => crate::workspace_directory::parse_roots(params.clone())
            .ok()
            .map(|_| Target::Profile),
        Method::ProjectWorkspaceFolders => {
            crate::workspace_directory::parse_folders(params.clone())
                .ok()
                .map(|_| Target::Profile)
        }
        Method::ProjectOpenWorkspace => crate::workspace_directory::parse_open(params.clone())
            .ok()
            .map(|_| Target::Profile),
        Method::ProjectWorkspaceOpenStatus => {
            crate::workspace_directory::parse_status(params.clone())
                .ok()
                .map(|_| Target::Profile)
        }
        Method::ManagementSelect => {
            serde_json::from_value::<SelectManagementRequest>(params.clone())
                .ok()
                .map(|_| Target::Profile)
        }
        Method::FlowControlBatch => {
            serde_json::from_value::<ControlFlowBatchRequest>(params.clone())
                .ok()
                .map(|_| Target::Profile)
        }
        Method::FlowControlStatus => {
            serde_json::from_value::<ControlFlowStatusRequest>(params.clone())
                .ok()
                .map(|_| Target::Profile)
        }
        Method::FlowControlHistory => serde_json::from_value::<
            atman_proto::execution::FlowControlHistoryRequest,
        >(params.clone())
        .ok()
        .map(|_| Target::Profile),
        _ => None,
    }
}

fn local(state: &DaemonState, target: Target) -> bool {
    if state.session_service.get().is_none() {
        return false;
    }
    let host = state.runtime_host();
    match target {
        Target::Session(id) => host.sessions().contains(&id),
        Target::Profile => host.profile_handle().is_some(),
    }
}

fn unavailable(message: &str) -> JsonRpcError {
    JsonRpcError::application(message.to_owned())
}

async fn destination(
    state: &DaemonState,
    target: Target,
    prefer_creator: bool,
    live_lookup: bool,
) -> Result<Option<HostRecord>, JsonRpcError> {
    if local(state, target) {
        return Ok(None);
    }
    let Some(routing) = state.host_routing.get() else {
        return Ok(None);
    };
    let data = state.data_dir().to_owned();
    let records = tokio::task::spawn_blocking(move || crate::host_directory::discover(&data))
        .await
        .map_err(|_| unavailable("host discovery worker failed"))?
        .map_err(|_| unavailable("host discovery failed"))?;
    if records.len() > 64 {
        return Err(unavailable("host discovery exceeds its connection budget"));
    }
    let mut selected = None;
    let mut failed = None;
    let mut creators = Vec::new();
    for record in records {
        if record.generation.to_string() == state.daemon_generation() {
            continue;
        }
        if let Target::Session(id) = target
            && !live_lookup
            && !record.sessions.contains(&id)
        {
            continue;
        }
        let description = match routing.describe(&record).await {
            Ok(description) => description,
            Err(error) => {
                if !live_lookup
                    || matches!(target, Target::Profile)
                    || (prefer_creator && record.role == atman_proto::hosts::HostRole::Tui)
                    || matches!(target, Target::Session(id) if record.sessions.contains(&id))
                {
                    failed = Some(error);
                }
                continue;
            }
        };
        let owns = match target {
            Target::Session(id) => description.sessions.iter().any(|session| session.0 == id),
            Target::Profile => description.profile_owner,
        };
        if !owns {
            if matches!(target, Target::Session(id) if record.sessions.contains(&id)) {
                failed = Some(unavailable("session owner changed; refresh host discovery"));
            }
            if prefer_creator
                && description.role == atman_proto::hosts::HostRole::Tui
                && description.presentation == atman_proto::hosts::HostPresentation::Attached
            {
                creators.push(record);
            }
            continue;
        }
        if selected.is_some() {
            return Err(unavailable(
                "multiple hosts claim the same execution authority",
            ));
        }
        selected = Some(record);
    }
    if selected.is_none()
        && let Some(error) = failed
    {
        return Err(error);
    }
    if selected.is_none() && prefer_creator {
        selected = creators.into_iter().max_by_key(|record| record.generation);
    }
    Ok(selected)
}

async fn record_for_generation(state: &DaemonState, generation: &str) -> Option<HostRecord> {
    let generation = Uuid::parse_str(generation).ok()?;
    let data = state.data_dir().to_owned();
    let records = tokio::task::spawn_blocking(move || crate::host_directory::discover(&data))
        .await
        .ok()?
        .ok()?;
    if records.len() > 64 {
        return None;
    }
    records
        .into_iter()
        .find(|record| record.generation == generation)
}

/// Route only authenticated, typed targets. A failed write is never sent a second time.
pub(crate) async fn rpc(
    state: &Arc<DaemonState>,
    request: &JsonRpcRequest,
    method: Method,
    principal: &str,
    forwarded: bool,
) -> Option<JsonRpcResponse> {
    if principal != crate::state::LOCAL_OPERATOR {
        return None;
    }
    if matches!(
        method,
        Method::FlowInteractionStatus | Method::FlowCompactResult
    ) && let Some(params) = request.params.as_ref()
        && let Ok(operation) = serde_json::from_value::<
            atman_proto::interactions::FlowInteractionOperation,
        >(params.clone())
    {
        if forwarded || operation.host_generation == state.daemon_generation() {
            return None;
        }
        if let Some(routing) = state.host_routing.get()
            && let Some(record) = record_for_generation(state, &operation.host_generation).await
            && let Ok(response) = forward_rpc(routing, &record, request).await
        {
            return Some(response);
        }
    }
    if !forwarded
        && state.host_routing.get().is_some()
        && method == Method::SessionForkCreate
        && let Some(params) = request.params.as_ref()
        && let Ok(command) = serde_json::from_value(params.clone())
    {
        match crate::flow_service::fork::completed_retry(state, &command).await {
            Ok(Some(result)) => return Some(JsonRpcResponse::ok(request.id.clone(), result)),
            Ok(None) => {}
            Err(error) => return Some(JsonRpcResponse::err(request.id.clone(), error)),
        }
    }
    let target = target(method, request.params.as_ref().unwrap_or(&json!({})))?;
    if local(state, target) {
        return None;
    }
    if forwarded
        && method == Method::SessionCreate
        && state.host_role() == atman_proto::hosts::HostRole::Tui
    {
        return None;
    }
    let routed = if forwarded {
        Err(unavailable(
            "execution owner changed; refresh host discovery",
        ))
    } else {
        let create = method == Method::SessionCreate
            && state.host_role() == atman_proto::hosts::HostRole::Daemon;
        let eager_live_lookup = create
            || matches!(
                method,
                Method::SessionOpen | Method::SessionBootstrap | Method::SessionNewFlow
            );
        match destination(state, target, create, eager_live_lookup).await {
            Ok(None) if !eager_live_lookup => destination(state, target, false, true).await,
            other => other,
        }
    };
    let record = match routed {
        Ok(Some(record)) => record,
        Ok(None) => return None,
        Err(error) => return Some(JsonRpcResponse::err(request.id.clone(), error)),
    };
    let routing = state.host_routing.get().expect("routing was configured");
    let response = forward_rpc_compat(routing, &record, method, request).await;
    Some(response.unwrap_or_else(|error| JsonRpcResponse::err(request.id.clone(), error)))
}

fn is_unknown_field_error(response: &JsonRpcResponse) -> bool {
    response.error.as_ref().is_some_and(|err| {
        err.code == atman_proto::JsonRpcError::INVALID_PARAMS
            && err.message.contains("unknown field")
    })
}

async fn forward_rpc_compat(
    routing: &HostRouting,
    record: &HostRecord,
    method: Method,
    request: &JsonRpcRequest,
) -> Result<JsonRpcResponse, JsonRpcError> {
    let response = forward_rpc(routing, record, request).await?;
    if !is_unknown_field_error(&response) {
        return Ok(response);
    }
    let Some(mut params) = request.params.as_ref().and_then(|v| v.as_object()).cloned() else {
        return Ok(response);
    };
    match method {
        Method::FlowConversation => {
            if params.remove("include_tool_input").is_some() {
                let downgraded = JsonRpcRequest {
                    jsonrpc: request.jsonrpc.clone(),
                    id: request.id.clone(),
                    method: request.method.clone(),
                    params: Some(serde_json::Value::Object(params.clone())),
                };
                let retry = forward_rpc(routing, record, &downgraded).await?;
                if !is_unknown_field_error(&retry) {
                    return Ok(retry);
                }
            }
            let removed_work = params.remove("include_work_diffs").is_some()
                | params.remove("include_work_logs").is_some()
                | params.remove("inherited_logs_after").is_some();
            if removed_work {
                let downgraded = JsonRpcRequest {
                    jsonrpc: request.jsonrpc.clone(),
                    id: request.id.clone(),
                    method: request.method.clone(),
                    params: Some(serde_json::Value::Object(params)),
                };
                return forward_rpc(routing, record, &downgraded).await;
            }
        }
        Method::FlowComposerPreferenceSet if params.remove("session_only").is_some() => {
            let downgraded = JsonRpcRequest {
                jsonrpc: request.jsonrpc.clone(),
                id: request.id.clone(),
                method: request.method.clone(),
                params: Some(serde_json::Value::Object(params)),
            };
            return forward_rpc(routing, record, &downgraded).await;
        }
        _ => {}
    }
    Ok(response)
}

async fn forward_rpc(
    routing: &HostRouting,
    record: &HostRecord,
    request: &JsonRpcRequest,
) -> Result<JsonRpcResponse, JsonRpcError> {
    forward_rpc_to(routing, record, request, "/rpc").await
}

async fn forward_rpc_to(
    routing: &HostRouting,
    record: &HostRecord,
    request: &JsonRpcRequest,
    path: &str,
) -> Result<JsonRpcResponse, JsonRpcError> {
    let mut outgoing = routing.request(record, &routing.rpc, path).json(request);
    if matches!(
        request.method.as_str(),
        atman_proto::methods::FLOW_MODEL_TEST | atman_proto::methods::SESSION_AUTO_NAME
    ) {
        outgoing = outgoing.timeout(Duration::from_secs(70));
    }
    match outgoing.send().await {
        Ok(response) => decode(response, record, request).await,
        Err(error) => {
            let reason = if error.is_timeout() {
                "forwarded request timed out; query or retry its original identity"
            } else if error.is_connect() {
                "host is unreachable; forwarded request was not delivered"
            } else {
                "forwarded request outcome is unknown; query or retry its original identity"
            };
            Err(unavailable(reason))
        }
    }
}

pub(crate) async fn event_receipts_page(
    state: &DaemonState,
    session: Uuid,
    request: &JsonRpcRequest,
) -> Result<Option<JsonRpcResponse>, JsonRpcError> {
    let Some(routing) = state.host_routing.get() else {
        return Ok(None);
    };
    let Some(record) = destination(state, Target::Session(session), false, false).await? else {
        return Ok(None);
    };
    forward_rpc_to(routing, &record, request, "/rpc/receipts")
        .await
        .map(Some)
}

pub(crate) async fn notification_events_page(
    state: &DaemonState,
    session: Uuid,
    request: &JsonRpcRequest,
) -> Result<Option<JsonRpcResponse>, JsonRpcError> {
    let Some(routing) = state.host_routing.get() else {
        return Ok(None);
    };
    let Some(record) = destination(state, Target::Session(session), false, true).await? else {
        return Ok(None);
    };
    forward_rpc_to(
        routing,
        &record,
        request,
        crate::remote::notification_source::PATH,
    )
    .await
    .map(Some)
}

pub(crate) async fn forward_device_rpc(
    state: &DaemonState,
    session: Uuid,
    receipt_host: Option<&str>,
    input: &crate::remote::device_rpc::ForwardedDeviceRpc,
) -> Result<Option<JsonRpcResponse>, JsonRpcError> {
    let Some(routing) = state.host_routing.get() else {
        return Ok(None);
    };
    if let Some(generation) = receipt_host {
        if generation == state.daemon_generation() {
            return Ok(None);
        }
        if let Some(record) = record_for_generation(state, generation).await
            && let Ok(response) = forward_device_rpc_to(routing, &record, input).await
        {
            return Ok(Some(response));
        }
    }
    let Some(record) = destination(state, Target::Session(session), false, true).await? else {
        return Ok(None);
    };
    forward_device_rpc_to(routing, &record, input)
        .await
        .map(Some)
}

async fn forward_device_rpc_to(
    routing: &HostRouting,
    record: &HostRecord,
    input: &crate::remote::device_rpc::ForwardedDeviceRpc,
) -> Result<JsonRpcResponse, JsonRpcError> {
    let response = routing
        .request(record, &routing.rpc, "/rpc/device-input")
        .json(input)
        .send()
        .await
        .map_err(|_| {
            unavailable("forwarded device request outcome is unknown; query its original identity")
        })?;
    decode(response, record, &input.request).await
}

pub(crate) enum EventProjection {
    Updates,
    Receipts,
}

impl DaemonState {
    /// Forward an authenticated operator upgrade to the observed existing owner.
    pub async fn forward_operator_upgrade(
        &self,
        session: Uuid,
        path: &'static str,
        protocol: &'static str,
        query: &impl serde::Serialize,
    ) -> Result<Option<reqwest::Response>, (StatusCode, String)> {
        let record = destination(self, Target::Session(session), false, false)
            .await
            .map_err(|error| (StatusCode::BAD_GATEWAY, error.message))?;
        let Some(record) = record else {
            return Ok(None);
        };
        let routing = self.host_routing.get().expect("routing was configured");
        let response = tokio::time::timeout(
            Duration::from_secs(5),
            routing
                .request(&record, &routing.stream, path)
                .header(header::CONNECTION, "upgrade")
                .header(header::UPGRADE, protocol)
                .query(query)
                .send(),
        )
        .await
        .map_err(|_| {
            (
                StatusCode::GATEWAY_TIMEOUT,
                "ACP owner connection timed out".into(),
            )
        })?
        .map_err(|_| {
            (
                StatusCode::BAD_GATEWAY,
                "ACP owner connection failed".into(),
            )
        })?;
        if response
            .headers()
            .get(GENERATION_HEADER)
            .and_then(|value| value.to_str().ok())
            != Some(record.generation.to_string().as_str())
        {
            return Err((StatusCode::CONFLICT, "ACP owner generation changed".into()));
        }
        if response.status() == StatusCode::SWITCHING_PROTOCOLS
            && response
                .headers()
                .get(header::UPGRADE)
                .and_then(|value| value.to_str().ok())
                != Some(protocol)
        {
            return Err((
                StatusCode::BAD_GATEWAY,
                "Invalid ACP owner upgrade response".into(),
            ));
        }
        Ok(Some(response))
    }
}

async fn decode(
    response: reqwest::Response,
    record: &HostRecord,
    request: &JsonRpcRequest,
) -> Result<JsonRpcResponse, JsonRpcError> {
    if !response.status().is_success() {
        let status = response.status();
        let detail = response
            .text()
            .await
            .ok()
            .map(|text| {
                let cleaned: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
                cleaned.chars().take(256).collect::<String>()
            })
            .filter(|text| !text.is_empty());
        let message = match detail {
            Some(detail) => format!(
                "host RPC failed (HTTP {}): {detail}; the original request outcome may be unknown",
                status.as_u16()
            ),
            None => format!(
                "host RPC failed (HTTP {}); the original request outcome may be unknown",
                status.as_u16()
            ),
        };
        return Err(unavailable(&message));
    }
    if response
        .headers()
        .get(GENERATION_HEADER)
        .and_then(|value| value.to_str().ok())
        != Some(record.generation.to_string().as_str())
    {
        return Err(unavailable(
            "host response identity changed; refresh discovery",
        ));
    }
    let value: Value = response.json().await.map_err(|_| {
        unavailable("host RPC response is invalid; the original outcome may be unknown")
    })?;
    if value.get("jsonrpc") != Some(&json!(atman_proto::JSONRPC_VERSION))
        || value.get("id").unwrap_or(&Value::Null) != request.id.as_ref().unwrap_or(&Value::Null)
        || value.get("result").is_some() == value.get("error").is_some()
    {
        return Err(unavailable(
            "host RPC response identity or envelope is invalid",
        ));
    }
    let error = value
        .get("error")
        .map(|error| serde_json::from_value(error.clone()))
        .transpose()
        .map_err(|_| unavailable("host RPC error is invalid"))?;
    Ok(JsonRpcResponse {
        jsonrpc: atman_proto::JSONRPC_VERSION.into(),
        id: request.id.clone(),
        result: value.get("result").cloned(),
        error,
    })
}

pub(crate) async fn events(
    state: &Arc<DaemonState>,
    query: &crate::http::SseQuery,
    headers: &HeaderMap,
    shutdown: tokio_util::sync::CancellationToken,
    projection: EventProjection,
) -> Result<Option<Response>, (StatusCode, String)> {
    let target = Target::Session(query.session_id.0);
    if local(state, target) {
        return Ok(None);
    }
    if headers.contains_key(FORWARDED_HEADER) {
        return Err((
            StatusCode::CONFLICT,
            "execution owner changed; refresh host discovery".into(),
        ));
    }
    let record = destination(state, target, false, false)
        .await
        .map_err(|error| (StatusCode::BAD_GATEWAY, error.message))?;
    let Some(record) = record else {
        return Ok(None);
    };
    let routing = state.host_routing.get().expect("routing was configured");
    let path = match projection {
        EventProjection::Updates => "/events",
        EventProjection::Receipts => "/events/receipts",
    };
    let mut request = routing
        .stream
        .get(format!("http://{}{path}", record.endpoint))
        .bearer_auth(&routing.token)
        .header(GENERATION_HEADER, record.generation.to_string())
        .header(FORWARDED_HEADER, "1")
        .query(query);
    if let Some(last) = headers.get("last-event-id") {
        request = request.header("Last-Event-ID", last);
    }
    let response = tokio::time::timeout(Duration::from_secs(15), request.send())
        .await
        .map_err(|_| {
            (
                StatusCode::GATEWAY_TIMEOUT,
                "event source connection timed out".into(),
            )
        })?
        .map_err(|_| {
            (
                StatusCode::BAD_GATEWAY,
                "event source connection failed".into(),
            )
        })?;
    if !response.status().is_success() {
        return Err((
            response.status(),
            "event source rejected the original subscription".into(),
        ));
    }
    if response
        .headers()
        .get(GENERATION_HEADER)
        .and_then(|value| value.to_str().ok())
        != Some(record.generation.to_string().as_str())
    {
        return Err((
            StatusCode::CONFLICT,
            "event source generation changed".into(),
        ));
    }
    if !response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/event-stream"))
    {
        return Err((
            StatusCode::BAD_GATEWAY,
            "event source response is invalid".into(),
        ));
    }
    let body = Body::from_stream(
        response
            .bytes_stream()
            .take_until(shutdown.cancelled_owned()),
    );
    let mut response = body.into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("text/event-stream"),
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-cache"),
    );
    response.headers_mut().insert(
        axum::http::HeaderName::from_static("x-accel-buffering"),
        axum::http::HeaderValue::from_static("no"),
    );
    Ok(Some(response))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_flow_media_settings_methods_are_sent_to_the_host_of_their_session() {
        let session = Uuid::from_u128(5);
        let flow = serde_json::json!({"session_id": session, "instance_id": Uuid::from_u128(6)});
        let scope = "a".repeat(64);
        for (method, params) in [
            (Method::FlowMediaSettings, serde_json::json!({"flow": flow})),
            (
                Method::FlowMediaSettingsEdit,
                serde_json::json!({"flow": flow, "scope": scope, "revision": scope,
                    "change": {"action": "remove", "kind": "image"}}),
            ),
        ] {
            assert!(
                matches!(target(method, &params), Some(Target::Session(id)) if id == session),
                "{}",
                method.name()
            );
        }
    }
}
