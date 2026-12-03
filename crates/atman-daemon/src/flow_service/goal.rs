//! Goal controls and explicit resume inputs share the persistent instance writer.

use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use atman_proto::{GoalRequest, JsonRpcError, methods, overview::WorkbenchGoalAction};
use atman_runtime::flow_store::{
    goal::{GoalRequest as StoredRequest, GoalVersion},
    inbox::SenderIdentity,
    local_operator::LocalOperator,
};
use atman_runtime::memory::goal::{GoalActor, GoalEdit, GoalPauseReason};
use serde_json::{Value, json};

use super::{address, authorize_operator, core_address, execution, resolve_target};
use crate::DaemonState;

pub(crate) async fn dispatch(
    state: Arc<DaemonState>,
    method: String,
    request: GoalRequest,
    principal: &str,
) -> Result<Value, JsonRpcError> {
    authorize_operator(principal)?;
    if request.session_id.0.is_nil()
        || request.instance_id.is_some_and(|id| id.is_nil())
        || request.target_handle.is_some()
    {
        return Err(JsonRpcError::invalid_params(
            "persistent goals require a session and optional instance UUID, not a legacy target handle",
        ));
    }
    if method != methods::GOAL_GET
        && (request.instance_id.is_none()
            || request.request_id.is_none_or(|id| id.is_nil())
            || request.goal_id.is_some() != request.expected_revision.is_some())
    {
        return Err(JsonRpcError::invalid_params(
            "persistent goal changes require instance_id, request_id and a paired goal_id/expected_revision",
        ));
    }
    let action = match method.as_str() {
        methods::GOAL_GET => None,
        methods::GOAL_SET => Some(WorkbenchGoalAction::Set),
        methods::GOAL_PAUSE => Some(WorkbenchGoalAction::Pause),
        methods::GOAL_RESUME => Some(WorkbenchGoalAction::Resume),
        methods::GOAL_CLEAR => Some(WorkbenchGoalAction::Clear),
        _ => return Err(JsonRpcError::method_not_found(&method)),
    };
    // The single-writer operation survives a disconnected caller.
    tokio::spawn(async move {
        let (flow, view, committed) = apply(&state, action, request).await?;
        Ok(json!({"flow": flow, "goal": view.goal, "history_head": super::wire::head(&view.history_head),
            "execution": execution(&view.execution), "committed": committed}))
    })
        .await
        .map_err(|error| JsonRpcError::internal(error.to_string()))?
        .map_err(super::wire::application_error)
}

pub(super) const MAX_OBJECTIVE_BYTES: usize = 64 * 1024;

type Applied = (
    atman_proto::flows::FlowAddress,
    atman_runtime::flow_runtime::goal::GoalView,
    Option<atman_runtime::flow_store::goal::CommittedGoalUpdate>,
);

pub(super) async fn panel(
    state: &DaemonState,
    flow: atman_proto::flows::FlowAddress,
    edit: Option<atman_proto::overview::FlowGoalEdit>,
    check: Option<uuid::Uuid>,
) -> Result<Value> {
    use atman_proto::overview::FlowGoalPanel;
    let mut request = GoalRequest {
        session_id: flow.session_id,
        instance_id: Some(flow.instance_id),
        request_id: None,
        target_handle: None,
        goal_id: None,
        expected_revision: None,
        expected_head: None,
        text: None,
    };
    let action = if let Some(edit) = edit {
        request.expected_head = Some(edit.head);
        request.goal_id = edit.goal_id;
        request.expected_revision = edit.expected_revision;
        request.request_id = Some(edit.request_id);
        request.text = edit.text;
        Some(edit.action)
    } else {
        None
    };
    let (flow, view, mut committed) = apply(state, action, request).await?;
    if let Some(id) = check {
        let service = state.session_service.get().context("session unavailable")?;
        let worker = service.host.flow(&core_address(flow.clone())).await?;
        committed = worker
            .operator_goal_update(LocalOperator::new(service.operator), id)
            .await?;
    }
    Ok(serde_json::to_value(FlowGoalPanel {
        flow,
        head: super::wire::head(&view.history_head),
        goal: view
            .goal
            .as_ref()
            .map(|goal| super::overview::project_goal(goal, MAX_OBJECTIVE_BYTES)),
        editable: matches!(view.execution.state(), atman_rt::InstanceState::Open(_)),
        committed_request: committed.map(|value| value.update.request.id),
    })?)
}

async fn apply(
    state: &DaemonState,
    action: Option<WorkbenchGoalAction>,
    request: GoalRequest,
) -> Result<Applied> {
    ensure!(!state.is_stopping(), "daemon is stopping");
    let service = state
        .session_service
        .get()
        .context("open the persistent session before accessing its flows")?;
    let flow = core_address(
        resolve_target(
            state,
            &request.session_id,
            request.instance_id,
            crate::state::LOCAL_OPERATOR,
        )
        .await
        .map_err(|error| anyhow::anyhow!(error.message))?
        .context("persistent session is not attached")?,
    );
    let worker = service.host.flow(&flow).await?;
    let committed = if let Some(action) = action {
        let edit = match action {
            WorkbenchGoalAction::Pause => GoalEdit::Pause {
                actor: GoalActor::User,
                reason: GoalPauseReason::UserRequested,
                summary: String::new(),
            },
            WorkbenchGoalAction::Resume => GoalEdit::Resume {
                actor: GoalActor::User,
            },
            WorkbenchGoalAction::Clear => GoalEdit::Clear,
            WorkbenchGoalAction::Set => GoalEdit::Set {
                text: request.text.unwrap_or_default(),
                replace_completed: false,
            },
            WorkbenchGoalAction::Create => GoalEdit::Create {
                text: request.text.unwrap_or_default(),
            },
        };
        Some(
            worker
                .edit_operator_goal(
                    LocalOperator::new(service.operator),
                    StoredRequest {
                        expected_head: request.expected_head.map(super::wire::core_head),
                        id: request.request_id.context("request_id is required")?,
                        sender: SenderIdentity::User(service.operator),
                        expected: request
                            .goal_id
                            .zip(request.expected_revision)
                            .map(|(id, revision)| GoalVersion { id, revision }),
                        edit,
                        start_turn: matches!(action, WorkbenchGoalAction::Resume),
                    },
                    |_| Ok(()),
                )
                .await?,
        )
    } else {
        None
    };
    let view = worker.goal().await?;
    // A fast turn may already have changed the goal again; keep the command receipt separate.
    Ok((address(&flow), view, committed))
}
