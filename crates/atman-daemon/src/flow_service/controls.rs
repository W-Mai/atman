//! Operator controls share identities and target receipts across individual and batch requests.

use std::collections::HashSet;

use anyhow::{Result, anyhow};
use atman_proto::{JsonRpcError, flows::*, responses::ControlFlowResponse};
use atman_runtime::{
    flow_runtime::FlowWorker,
    flow_store::{
        FlowRef,
        control::{ControlAction, ControlRequest},
        inbox::SenderIdentity,
        profile::ControlBatchRequest,
    },
};
use serde_json::Value;
use uuid::Uuid;

use super::{SessionService, core_address};

pub(super) fn validate_identity(id: Uuid) -> Result<(), JsonRpcError> {
    if id.is_nil() {
        return Err(JsonRpcError::invalid_params(
            "control identity must not be nil",
        ));
    }
    Ok(())
}

pub(crate) fn validate_control(request: &ControlFlowRequest) -> Result<(), JsonRpcError> {
    for id in [
        request.request_id,
        request.flow.session_id.0,
        request.flow.instance_id,
    ] {
        validate_identity(id)?;
    }
    match (request.action, request.pause_key) {
        (FlowControl::ReleasePause, Some(key)) => validate_identity(key)?,
        (FlowControl::ReleasePause, None) => {
            return Err(JsonRpcError::invalid_params(
                "release_pause requires a selected pause_key",
            ));
        }
        (_, Some(_)) => {
            return Err(JsonRpcError::invalid_params(
                "pause_key is only valid for release_pause",
            ));
        }
        (_, None) => (),
    }
    Ok(())
}

pub(super) fn validate_batch(request: &ControlFlowBatchRequest) -> Result<(), JsonRpcError> {
    validate_identity(request.request_id)?;
    if request.commands.is_empty() {
        return Err(JsonRpcError::invalid_params(
            "control batch must contain targets",
        ));
    }
    let mut targets = HashSet::new();
    for command in &request.commands {
        validate_control(command)?;
        if !targets.insert((command.flow.session_id.0, command.flow.instance_id)) {
            return Err(JsonRpcError::invalid_params(
                "control batch contains a duplicate target",
            ));
        }
    }
    Ok(())
}

pub(super) fn operator_control(request: ControlFlowRequest, operator: Uuid) -> ControlRequest {
    ControlRequest {
        id: request.request_id,
        sender: SenderIdentity::User(operator),
        target: core_address(request.flow),
        expected_revision: request.expected_revision,
        // Ordinary actions share the terminal's stable controller key.
        pause_key: request
            .pause_key
            .unwrap_or(Uuid::from_bytes(*b"atman-user-pause"))
            .into(),
        action: match request.action {
            FlowControl::Pause => ControlAction::Pause,
            FlowControl::Resume => ControlAction::Resume,
            FlowControl::ReleasePause => ControlAction::ReleasePause,
            FlowControl::CancelTurn => ControlAction::CancelTurn,
            FlowControl::Recover => ControlAction::Recover,
            FlowControl::Close => ControlAction::Close,
        },
    }
}

pub(super) async fn apply_control(
    worker: &FlowWorker,
    request: ControlRequest,
    authorize: impl FnOnce(&FlowRef) -> std::io::Result<()> + Send + 'static,
) -> Result<Value> {
    let request_id = request.id;
    let receipt = worker.control(request, authorize).await?;
    Ok(serde_json::to_value(ControlFlowResponse {
        request_id,
        receipt: super::wire::cursor(&receipt.receipt)?,
    })?)
}

pub(crate) async fn apply_device_control(
    state: &crate::DaemonState,
    request: ControlFlowRequest,
    device_id: Uuid,
    authorize: impl FnOnce(&FlowRef) -> std::io::Result<()> + Send + 'static,
) -> Result<Value> {
    let request = operator_control(request, device_id);
    let worker = state
        .session_service
        .get()
        .and_then(|service| service.session(request.target.session_id.0).ok())
        .and_then(|session| session.loaded_flow(&request.target.instance_id))
        .ok_or_else(|| anyhow!("the Flow has no active execution owner"))?;
    apply_control(&worker, request, authorize).await
}

impl SessionService {
    pub(super) async fn submit_controls(&self, request: ControlFlowBatchRequest) -> Result<Value> {
        self.profile().await?;
        let record = self
            .host
            .submit_controls(
                ControlBatchRequest {
                    id: request.request_id,
                    sender: SenderIdentity::User(self.control_operator),
                    commands: request
                        .commands
                        .into_iter()
                        .map(|request| operator_control(request, self.control_operator))
                        .collect(),
                },
                |_| Ok(()),
            )
            .await?;
        Ok(serde_json::to_value(record)?)
    }

    pub(super) async fn control_status(&self, request: ControlFlowStatusRequest) -> Result<Value> {
        let record = self
            .profile()
            .await?
            .control_batch(
                SenderIdentity::User(self.control_operator),
                request.request_id,
            )
            .await?
            .ok_or_else(|| anyhow!("control batch not found"))?;
        Ok(serde_json::to_value(record)?)
    }

    pub(super) async fn control_history(
        &self,
        request: atman_proto::execution::FlowControlHistoryRequest,
    ) -> Result<Value> {
        let page = self
            .profile()
            .await?
            .control_batches(
                SenderIdentity::User(self.control_operator),
                request.before,
                request.limit,
            )
            .await?;
        Ok(serde_json::to_value(page)?)
    }
}
