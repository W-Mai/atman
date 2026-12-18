use std::{path::PathBuf, sync::Arc};

use atman_proto::{
    JSONRPC_VERSION, JsonRpcError, JsonRpcRequest, JsonRpcResponse,
    approvals::{ApplyFlowApprovalRequest, FlowApprovalOperation, ReadFlowApprovalQueueRequest},
    composer::{
        ComposerPreferenceEdit, ComposerPreferenceStatusRequest, FlowComposerRequest,
        FlowPromptSuggestionRequest, SetComposerPreferenceRequest,
    },
    execution::FlowExecutionRequest,
    flows::{
        ControlFlowRequest, FlowAddress, FlowControl, FlowRequest, InputStatusRequest,
        SubmitFlowRequest,
    },
    inbox::{EditFlowInboxRequest, FlowInboxChange, ReadFlowInboxRequest},
    interactions::{
        FlowInteractionKind, FlowInteractionOperation, ReadFlowInteractionsRequest,
        ReplyFlowInteractionRequest,
    },
    methods::Method,
};
use atman_runtime::flow_store::local_operator::LocalOperator;
use axum::{Json, extract::State, http::HeaderMap};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Semaphore;

use crate::{
    DaemonState,
    flow_service::{
        self, composer, controls, fork, history::DeviceHistory, inbox, interactions, overview,
        questions,
    },
    host_gateway,
    http::HttpState,
};

use super::devices::{DeviceAuthority, Permission, RequiredScope, Scope};

static SUBMISSION_SLOTS: Semaphore = Semaphore::const_new(16);
static CONTROL_SLOTS: Semaphore = Semaphore::const_new(16);
static INTERACTION_SLOTS: Semaphore = Semaphore::const_new(16);
static PREFERENCE_SLOTS: Semaphore = Semaphore::const_new(8);

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ForwardedDeviceRpc {
    authority: DeviceAuthority,
    pub(crate) request: JsonRpcRequest,
}

enum DeviceRequest {
    Submit(SubmitFlowRequest),
    InputStatus(InputStatusRequest),
    Execution(FlowExecutionRequest),
    Overview(FlowRequest),
    OverviewDetails(FlowRequest),
    SelectDefault(FlowRequest),
    Composer(FlowComposerRequest),
    PromptSuggestion(FlowPromptSuggestionRequest),
    PreviewBlock(atman_proto::preview_artifact::ReadFlowPreviewBlock),
    PreviewInteract(atman_proto::preview_artifact::InteractFlowPreviewBlock),
    PrepareComposer(FlowRequest),
    SetComposerPreference(SetComposerPreferenceRequest),
    ComposerPreferenceStatus(ComposerPreferenceStatusRequest),
    Control(ControlFlowRequest),
    Inbox(ReadFlowInboxRequest),
    InboxEdit(EditFlowInboxRequest),
    Interactions(ReadFlowInteractionsRequest),
    InteractionReply(ReplyFlowInteractionRequest),
    InteractionStatus(FlowInteractionOperation),
    CompactResult(FlowInteractionOperation),
    ApprovalQueue(ReadFlowApprovalQueueRequest),
    ApprovalApply(ApplyFlowApprovalRequest),
    ApprovalStatus(FlowApprovalOperation),
    History(Box<DeviceHistory>),
    Question(Box<questions::DeviceQuestion>),
    Fork(Box<fork::DeviceFork>),
}

pub(super) fn required_scope(method: Method) -> Option<RequiredScope> {
    match method {
        Method::FlowExecution | Method::FlowPreviewBlock => Some(Permission::Read.into()),
        Method::FlowOverviewResources => Some(RequiredScope::Overview),
        Method::FlowOverview => Some(RequiredScope::OverviewDetails),
        Method::SessionSelectFlow => Some(RequiredScope::DefaultFlow),
        Method::FlowForkSourceReview | Method::SessionForkCreate | Method::SessionForkStatus => {
            Some(RequiredScope::SessionFork)
        }
        Method::QuestionObserve => Some(RequiredScope::QuickAskLive),
        method if questions::DeviceQuestion::supports(method) => Some(RequiredScope::QuickAsk),
        Method::FlowComposer
        | Method::FlowComposerPrepare
        | Method::FlowComposerPreferenceSet
        | Method::FlowComposerPreferenceStatus => Some(RequiredScope::ModelSettings),
        Method::FlowControl => Some(RequiredScope::ExecutionControl),
        Method::FlowInteractions
        | Method::FlowInteractionReply
        | Method::FlowInteractionStatus
        | Method::FlowCompactResult => Some(RequiredScope::Interactions),
        Method::FlowSubmit
        | Method::FlowPreviewInteract
        | Method::FlowInputStatus
        | Method::FlowInbox
        | Method::FlowInboxEdit
        | Method::FlowPromptSuggestion => Some(Permission::Send.into()),
        Method::FlowApprovalQueue | Method::FlowApprovalApply | Method::FlowApprovalStatus => {
            Some(Permission::Approve.into())
        }
        Method::FlowHistoryBranches
        | Method::FlowHistoryReview
        | Method::FlowHistoryBegin
        | Method::FlowHistoryStop
        | Method::FlowHistoryApply
        | Method::FlowHistoryAbort
        | Method::FlowHistoryStatus
        | Method::FlowHistoryRecoverInput => Some(RequiredScope::History),
        _ => None,
    }
}

impl DeviceRequest {
    fn parse(request: &JsonRpcRequest, method: Method) -> Result<Self, JsonRpcError> {
        if request.jsonrpc != JSONRPC_VERSION {
            return Err(JsonRpcError::invalid_params("expected JSON-RPC 2.0"));
        }
        let params = request.params.as_ref().cloned().unwrap_or(Value::Null);
        let invalid = |_| JsonRpcError::invalid_params("invalid device request");
        match method {
            Method::FlowSubmit => {
                let submit: SubmitFlowRequest = serde_json::from_value(params).map_err(invalid)?;
                if submit.request_id.is_nil()
                    || submit.expected_head.is_none()
                    || !submit.invocation.is_empty()
                    || submit.user.text.trim_start().starts_with('/')
                {
                    return Err(JsonRpcError::invalid_params(
                        "device input requires an observed head and cannot call slash commands or override invocation",
                    ));
                }
                Ok(Self::Submit(submit))
            }
            Method::FlowInputStatus => {
                let status: InputStatusRequest = serde_json::from_value(params).map_err(invalid)?;
                if status.request_id.is_nil() {
                    return Err(JsonRpcError::invalid_params(
                        "input request identity must not be nil",
                    ));
                }
                Ok(Self::InputStatus(status))
            }
            Method::FlowExecution => {
                let status: FlowExecutionRequest =
                    serde_json::from_value(params).map_err(invalid)?;
                if status.request_id.is_some_and(|id| id.is_nil()) {
                    return Err(JsonRpcError::invalid_params(
                        "control identity must not be nil",
                    ));
                }
                Ok(Self::Execution(status))
            }
            Method::FlowOverview => serde_json::from_value(params)
                .map(Self::OverviewDetails)
                .map_err(invalid),
            Method::SessionSelectFlow => serde_json::from_value(params)
                .map(Self::SelectDefault)
                .map_err(invalid),
            Method::FlowOverviewResources => serde_json::from_value(params)
                .map(Self::Overview)
                .map_err(invalid),
            Method::FlowComposerPrepare => serde_json::from_value(params)
                .map(Self::PrepareComposer)
                .map_err(invalid),
            Method::FlowComposer => {
                let request = serde_json::from_value(params).map_err(invalid)?;
                composer::validate(&request)?;
                Ok(Self::Composer(request))
            }
            Method::FlowPromptSuggestion => {
                let request: FlowPromptSuggestionRequest =
                    serde_json::from_value(params).map_err(invalid)?;
                if request.head.branch.is_nil() {
                    return Err(JsonRpcError::invalid_params(
                        "expected an observed history head",
                    ));
                }
                Ok(Self::PromptSuggestion(request))
            }
            Method::FlowPreviewBlock => {
                let request: atman_proto::preview_artifact::ReadFlowPreviewBlock =
                    serde_json::from_value(params).map_err(invalid)?;
                flow_service::preview_artifact::validate_block(&request)?;
                Ok(Self::PreviewBlock(request))
            }
            Method::FlowPreviewInteract => {
                let request: atman_proto::preview_artifact::InteractFlowPreviewBlock =
                    serde_json::from_value(params).map_err(invalid)?;
                flow_service::preview_artifact::validate_interact(&request)?;
                Ok(Self::PreviewInteract(request))
            }
            Method::FlowComposerPreferenceSet => {
                let request: SetComposerPreferenceRequest =
                    serde_json::from_value(params).map_err(invalid)?;
                if request.request_id.is_nil()
                    || !matches!(
                        request.edit,
                        ComposerPreferenceEdit::Model { .. }
                            | ComposerPreferenceEdit::Reasoning { .. }
                    )
                {
                    return Err(JsonRpcError::invalid_params(
                        "paired settings accept model and reasoning edits",
                    ));
                }
                composer::validate_edit(&request)?;
                Ok(Self::SetComposerPreference(request))
            }
            Method::FlowComposerPreferenceStatus => {
                let request: ComposerPreferenceStatusRequest =
                    serde_json::from_value(params).map_err(invalid)?;
                if request.request_id.is_nil() {
                    return Err(JsonRpcError::invalid_params(
                        "preference identity must not be nil",
                    ));
                }
                Ok(Self::ComposerPreferenceStatus(request))
            }
            Method::FlowControl => {
                let control: ControlFlowRequest =
                    serde_json::from_value(params).map_err(invalid)?;
                controls::validate_control(&control)?;
                if !matches!(
                    control.action,
                    FlowControl::CancelTurn | FlowControl::Recover
                ) {
                    return Err(JsonRpcError::invalid_params(
                        "expected a stop or recover control",
                    ));
                }
                Ok(Self::Control(control))
            }
            Method::FlowInbox => serde_json::from_value(params)
                .map(Self::Inbox)
                .map_err(invalid),
            Method::FlowInboxEdit => {
                let edit: EditFlowInboxRequest = serde_json::from_value(params).map_err(invalid)?;
                inbox::validate(&edit)?;
                if matches!(&edit.change, FlowInboxChange::EditText { text } if text.trim_start().starts_with('/'))
                {
                    return Err(JsonRpcError::invalid_params(
                        "slash commands require the local workbench",
                    ));
                }
                Ok(Self::InboxEdit(edit))
            }
            Method::FlowInteractions => {
                let read: ReadFlowInteractionsRequest =
                    serde_json::from_value(params).map_err(invalid)?;
                if read.head.branch.is_nil() {
                    return Err(JsonRpcError::invalid_params(
                        "expected an observed history head",
                    ));
                }
                Ok(Self::Interactions(read))
            }
            Method::FlowInteractionReply => {
                let reply = serde_json::from_value(params).map_err(invalid)?;
                interactions::validate_reply(&reply)?;
                Ok(Self::InteractionReply(reply))
            }
            Method::FlowInteractionStatus | Method::FlowCompactResult => {
                let operation: FlowInteractionOperation =
                    serde_json::from_value(params).map_err(invalid)?;
                interactions::validate_operation(&operation)?;
                if method == Method::FlowInteractionStatus {
                    Ok(Self::InteractionStatus(operation))
                } else if operation.kind == FlowInteractionKind::CompactReview {
                    Ok(Self::CompactResult(operation))
                } else {
                    Err(JsonRpcError::invalid_params(
                        "expected a compact review operation",
                    ))
                }
            }
            Method::FlowApprovalQueue => serde_json::from_value(params)
                .map(Self::ApprovalQueue)
                .map_err(invalid),
            Method::FlowApprovalApply => {
                let apply: ApplyFlowApprovalRequest =
                    serde_json::from_value(params).map_err(invalid)?;
                if apply.scope.as_ref().is_some_and(|scope| {
                    !matches!(scope, atman_proto::PermissionRpcScope::CurrentCall)
                }) {
                    return Err(JsonRpcError::invalid_params(
                        "paired devices can only approve for the current call",
                    ));
                }
                Ok(Self::ApprovalApply(apply))
            }
            Method::FlowApprovalStatus => serde_json::from_value(params)
                .map(Self::ApprovalStatus)
                .map_err(invalid),
            Method::FlowForkSourceReview
            | Method::SessionForkCreate
            | Method::SessionForkStatus => {
                fork::DeviceFork::parse(method, params).map(|request| Self::Fork(Box::new(request)))
            }
            method if questions::DeviceQuestion::supports(method) => {
                questions::DeviceQuestion::parse(method, params)
                    .map(|request| Self::Question(Box::new(request)))
            }
            method if matches!(required_scope(method), Some(RequiredScope::History)) => {
                DeviceHistory::parse(method, params).map(|request| Self::History(Box::new(request)))
            }
            _ => Err(JsonRpcError::invalid_params("expected a device method")),
        }
    }

    fn target(&self) -> &FlowAddress {
        match self {
            Self::Submit(request) => &request.flow,
            Self::InputStatus(request) => &request.flow,
            Self::Execution(request) => &request.flow,
            Self::Overview(request)
            | Self::OverviewDetails(request)
            | Self::SelectDefault(request) => &request.flow,
            Self::Composer(request) => &request.flow,
            Self::PromptSuggestion(request) => &request.flow,
            Self::PreviewBlock(request) => &request.flow,
            Self::PreviewInteract(request) => &request.flow,
            Self::PrepareComposer(request) => &request.flow,
            Self::SetComposerPreference(request) => &request.flow,
            Self::ComposerPreferenceStatus(request) => &request.flow,
            Self::Control(request) => &request.flow,
            Self::Inbox(request) => &request.flow,
            Self::InboxEdit(request) => &request.flow,
            Self::Interactions(request) => &request.flow,
            Self::InteractionReply(request) => &request.operation.flow,
            Self::InteractionStatus(operation) | Self::CompactResult(operation) => &operation.flow,
            Self::ApprovalQueue(request) => &request.flow,
            Self::ApprovalApply(request) => &request.operation.flow,
            Self::ApprovalStatus(request) => &request.flow,
            Self::History(request) => request.target(),
            Self::Question(request) => request.source(),
            Self::Fork(request) => request.source(),
        }
    }

    fn receipt_host(&self) -> Option<&str> {
        match self {
            Self::InteractionStatus(operation) | Self::CompactResult(operation) => {
                Some(&operation.host_generation)
            }
            _ => None,
        }
    }
}

pub(super) async fn dispatch(
    state: Arc<DaemonState>,
    authority: DeviceAuthority,
    request: JsonRpcRequest,
) -> JsonRpcResponse {
    respond(state, ForwardedDeviceRpc { authority, request }, false).await
}

pub(crate) async fn forwarded(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    Json(input): Json<ForwardedDeviceRpc>,
) -> Json<JsonRpcResponse> {
    if !headers.contains_key(host_gateway::FORWARDED_HEADER) {
        return Json(JsonRpcResponse::err(
            input.request.id,
            JsonRpcError::application("device RPC requires authenticated host forwarding"),
        ));
    }
    Json(respond(state.daemon.clone(), input, true).await)
}

async fn respond(
    state: Arc<DaemonState>,
    input: ForwardedDeviceRpc,
    forwarded: bool,
) -> JsonRpcResponse {
    let id = input.request.id.clone();
    match route(state, input, forwarded).await {
        Ok(response) => response,
        Err(error) => JsonRpcResponse::err(id, error),
    }
}

async fn route(
    state: Arc<DaemonState>,
    input: ForwardedDeviceRpc,
    forwarded: bool,
) -> Result<JsonRpcResponse, JsonRpcError> {
    let method = Method::from_name(&input.request.method)
        .ok_or_else(|| JsonRpcError::method_not_found(&input.request.method))?;
    let method_scope = required_scope(method)
        .ok_or_else(|| JsonRpcError::invalid_params("expected a device method"))?;
    let command = DeviceRequest::parse(&input.request, method)?;
    let required = match &command {
        DeviceRequest::Submit(request) if !request.user.images.is_empty() => {
            RequiredScope::ImageInput
        }
        DeviceRequest::InboxEdit(request)
            if matches!(request.change, FlowInboxChange::SetDelivery { .. }) =>
        {
            RequiredScope::InboxInsert
        }
        DeviceRequest::Question(question) if question.includes_images() => {
            RequiredScope::QuickAskImages
        }
        _ => method_scope,
    };
    let destination = command.target();
    let session = destination.session_id.0;
    if session != input.authority.session_id || session.is_nil() || destination.instance_id.is_nil()
    {
        return Err(JsonRpcError::application(
            "target is outside the device scope",
        ));
    }
    let data = state.data_dir().to_path_buf();
    let authority = input.authority;
    check(authority, data.clone(), session, required).await?;
    if forwarded
        && command.receipt_host() != Some(state.daemon_generation())
        && !state.runtime_host().sessions().contains(&session)
    {
        return Err(JsonRpcError::application(
            "execution owner changed; refresh host discovery",
        ));
    }
    if !forwarded
        && let Some(response) =
            host_gateway::forward_device_rpc(&state, session, command.receipt_host(), &input)
                .await?
    {
        return Ok(response);
    }
    let result = match command {
        DeviceRequest::Submit(request) => {
            let slot = SUBMISSION_SLOTS
                .try_acquire()
                .map_err(|_| JsonRpcError::application("device submissions are busy"))?;
            let authorize = Arc::new(move |target: &atman_runtime::flow_store::FlowRef| {
                authority.check(&data, target.session_id.0, required, Utc::now())
            });
            tokio::spawn(async move {
                let _slot = slot;
                let operator = LocalOperator::new(authority.device_id);
                flow_service::submit_device_input(state, request, operator, authorize, forwarded)
                    .await
            })
            .await
            .map_err(|_| JsonRpcError::application("device input outcome is unknown"))?
            .map_err(crate::permission_error)
        }
        DeviceRequest::InputStatus(request) => {
            let operator = LocalOperator::new(authority.device_id);
            let result = flow_service::catalog::input_status_for(&state, request, operator).await;
            check(authority, data, session, required).await?;
            result.map_err(crate::permission_error)
        }
        DeviceRequest::Execution(request) => {
            let result = flow_service::catalog::execution_control_for(
                &state,
                request,
                authority.device_id,
                false,
            )
            .await;
            let scope = check(authority, data, session, required).await?;
            result
                .and_then(|mut value| {
                    if !scope.allows(RequiredScope::ExecutionControl) || !value.loaded {
                        value.allowed_actions.clear();
                    }
                    Ok(serde_json::to_value(value)?)
                })
                .map_err(|_| {
                    JsonRpcError::application("device execution observation is unavailable")
                })
        }
        DeviceRequest::Overview(request) => {
            let result = overview::device_resources(&state, request);
            check(authority, data, session, required).await?;
            result.map_err(|_| JsonRpcError::application("device overview is unavailable"))
        }
        DeviceRequest::OverviewDetails(request) => {
            let result = overview::device_snapshot(&state, request).await;
            check(authority, data, session, required).await?;
            result.map_err(|_| JsonRpcError::application("device overview is unavailable"))
        }
        DeviceRequest::SelectDefault(request) => {
            let slot = PREFERENCE_SLOTS
                .try_acquire()
                .map_err(|_| JsonRpcError::application("device preference writes are busy"))?;
            let result = tokio::spawn(async move {
                let _slot = slot;
                let write_data = data.clone();
                let result =
                    flow_service::select_device_default(&state, request, forwarded, move || {
                        authority.check(&write_data, session, required, Utc::now())
                    })
                    .await;
                check(authority, data, session, required).await?;
                result.map_err(|_| JsonRpcError::application("default Flow could not be saved"))
            })
            .await;
            result.map_err(|_| JsonRpcError::application("default Flow outcome is unknown"))?
        }
        DeviceRequest::PrepareComposer(request) => {
            let result = composer::prepare_device(&state, request, forwarded).await;
            check(authority, data, session, required).await?;
            result.map_err(|_| JsonRpcError::application("model settings could not be prepared"))
        }
        DeviceRequest::Composer(request) => {
            let result = composer::snapshot(&state, request).await;
            check(authority, data, session, required).await?;
            result.map_err(|_| JsonRpcError::application("model settings are unavailable"))
        }
        DeviceRequest::PromptSuggestion(request) => {
            let result =
                flow_service::prompt_suggestion::flow_for(&state, request, forwarded).await;
            check(authority, data, session, required).await?;
            result.map_err(|_| JsonRpcError::application("prompt suggestion is unavailable"))
        }
        DeviceRequest::PreviewBlock(request) => {
            let result =
                flow_service::preview_artifact::read_block_for_device(&state, request).await;
            check(authority, data, session, required).await?;
            result
        }
        DeviceRequest::PreviewInteract(request) => {
            let slot = SUBMISSION_SLOTS
                .try_acquire()
                .map_err(|_| JsonRpcError::application("device submissions are busy"))?;
            tokio::spawn(async move {
                let _slot = slot;
                check(authority, data.clone(), session, required).await?;
                let result =
                    flow_service::preview_artifact::interact_block_for_device(&state, request)
                        .await;
                check(authority, data, session, required).await?;
                result
            })
            .await
            .map_err(|_| {
                JsonRpcError::application("device preview interaction outcome is unknown")
            })?
        }
        DeviceRequest::SetComposerPreference(request) => {
            let slot = PREFERENCE_SLOTS
                .try_acquire()
                .map_err(|_| JsonRpcError::application("device preference writes are busy"))?;
            tokio::spawn(async move {
                let _slot = slot;
                composer::set(&state, request, Some(authority.device_id), move |target| {
                    authority.check(&data, target.session_id.0, required, Utc::now())
                })
                .await
            })
            .await
            .map_err(|_| JsonRpcError::application("device preference outcome is unknown"))?
            .map_err(|_| JsonRpcError::application("device preference could not be saved"))
        }
        DeviceRequest::ComposerPreferenceStatus(request) => {
            let result = composer::status(&state, request, Some(authority.device_id)).await;
            check(authority, data, session, required).await?;
            result
                .map_err(|_| JsonRpcError::application("device preference receipt is unavailable"))
        }
        DeviceRequest::Control(request) => {
            let slot = CONTROL_SLOTS
                .try_acquire()
                .map_err(|_| JsonRpcError::application("device execution controls are busy"))?;
            tokio::spawn(async move {
                let _slot = slot;
                controls::apply_device_control(
                    &state,
                    request,
                    authority.device_id,
                    move |target| authority.check(&data, target.session_id.0, required, Utc::now()),
                )
                .await
            })
            .await
            .map_err(|_| JsonRpcError::application("device control outcome is unknown"))?
            .map_err(crate::permission_error)
        }
        DeviceRequest::Inbox(request) => {
            let operator = LocalOperator::new(authority.device_id);
            let result = inbox::device_snapshot(&state, request, operator).await;
            let scope = check(authority, data, session, required).await?;
            result
                .and_then(|mut value| {
                    value.insertion_available &= scope.allows(RequiredScope::InboxInsert);
                    Ok(serde_json::to_value(value)?)
                })
                .map_err(|_| JsonRpcError::application("device queue observation is unavailable"))
        }
        DeviceRequest::InboxEdit(request) => {
            let slot = SUBMISSION_SLOTS
                .try_acquire()
                .map_err(|_| JsonRpcError::application("device submissions are busy"))?;
            tokio::spawn(async move {
                let _slot = slot;
                let operator = LocalOperator::new(authority.device_id);
                inbox::edit_device_inbox(&state, request, operator, move |target| {
                    authority.check(&data, target.session_id.0, required, Utc::now())
                })
                .await
            })
            .await
            .map_err(|_| JsonRpcError::application("device queue edit outcome is unknown"))?
        }
        DeviceRequest::Interactions(request) => {
            let result = interactions::snapshot(&state, request, false);
            check(authority, data, session, required).await?;
            result
        }
        DeviceRequest::InteractionReply(request) => {
            let slot = INTERACTION_SLOTS
                .try_acquire()
                .map_err(|_| JsonRpcError::application("device interaction replies are busy"))?;
            tokio::spawn(async move {
                let _slot = slot;
                interactions::submit(&state, request, Some(authority.device_id), move |target| {
                    authority.check(&data, target.session_id.0, required, Utc::now())
                })
                .await
            })
            .await
            .map_err(|_| JsonRpcError::application("device interaction outcome is unknown"))?
        }
        DeviceRequest::InteractionStatus(operation) => {
            let result = interactions::status(&state, operation, Some(authority.device_id)).await;
            check(authority, data, session, required).await?;
            result
        }
        DeviceRequest::CompactResult(operation) => {
            let result = interactions::compact_result(&state, operation, Some(authority.device_id));
            check(authority, data, session, required).await?;
            result
        }
        DeviceRequest::ApprovalQueue(request) => {
            let result = flow_service::approvals::device_snapshot(&state, request);
            check(authority, data, session, required).await?;
            result
        }
        DeviceRequest::ApprovalApply(request) => {
            flow_service::approvals::apply(state, request, authority.device_id, move || {
                authority.check(&data, session, Permission::Approve, Utc::now())
            })
            .await
        }
        DeviceRequest::ApprovalStatus(request) => {
            let result =
                flow_service::approvals::status(&state, request, authority.device_id).await;
            check(authority, data, session, required).await?;
            result
        }
        DeviceRequest::Fork(command) => {
            let authorization_root = data.clone();
            let actor = fork::Actor::device(authority.device_id, move |flow| {
                authority.check(&authorization_root, flow.session_id.0, required, Utc::now())
            });
            let result = if matches!(*command, fork::DeviceFork::Create(_)) {
                let slot = CONTROL_SLOTS
                    .try_acquire()
                    .map_err(|_| JsonRpcError::application("Fork writes are busy"))?;
                tokio::spawn(async move {
                    let _slot = slot;
                    command.dispatch(&state, actor, forwarded).await
                })
                .await
                .map_err(|_| JsonRpcError::application("Fork outcome is unknown"))?
            } else {
                command.dispatch(&state, actor, forwarded).await
            };
            check(authority, data, session, required).await?;
            result.map_err(crate::permission_error)
        }
        DeviceRequest::Question(command) => {
            let authorization_root = data.clone();
            let actor = questions::Actor::device(authority.device_id, move |flow| {
                authority.check(&authorization_root, flow.session_id.0, required, Utc::now())
            });
            let result = if command.writes() {
                let slot = CONTROL_SLOTS
                    .try_acquire()
                    .map_err(|_| JsonRpcError::application("Quick Ask writes are busy"))?;
                tokio::spawn(async move {
                    let _slot = slot;
                    command.dispatch(&state, actor, forwarded).await
                })
                .await
                .map_err(|_| JsonRpcError::application("Quick Ask outcome is unknown"))?
            } else {
                command.dispatch(&state, actor, forwarded).await
            };
            check(authority, data, session, required).await?;
            result.map_err(crate::permission_error)
        }
        DeviceRequest::History(command) => {
            let authorization_root = data.clone();
            let image_root = data.clone();
            let authorize = Arc::new(move |target: &atman_runtime::flow_store::FlowRef| {
                authority.check(
                    &authorization_root,
                    target.session_id.0,
                    RequiredScope::History,
                    Utc::now(),
                )
            });
            let authorize_images = Arc::new(move |target: &atman_runtime::flow_store::FlowRef| {
                authority.check(
                    &image_root,
                    target.session_id.0,
                    RequiredScope::ImageInput,
                    Utc::now(),
                )
            });
            let result = command
                .dispatch(
                    &state,
                    authority.device_id,
                    authorize,
                    authorize_images,
                    forwarded,
                )
                .await;
            check(authority, data, session, required).await?;
            result.map_err(crate::permission_error)
        }
    };
    result.map(|value| JsonRpcResponse::ok(input.request.id, value))
}

async fn check(
    authority: DeviceAuthority,
    data: PathBuf,
    session: uuid::Uuid,
    required: RequiredScope,
) -> Result<Scope, JsonRpcError> {
    tokio::task::spawn_blocking(move || {
        authority.authorized_scope(&data, session, required, Utc::now())
    })
    .await
    .map_err(|_| JsonRpcError::application("device authorization is unavailable"))?
    .map_err(|_| JsonRpcError::application("device authorization is no longer valid"))
}
