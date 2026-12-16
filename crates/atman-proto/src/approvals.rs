//! User permission review over one explicit Flow.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    FlowRunId, PermissionGroupView, PermissionRpcAction, PermissionRpcScope, flows::FlowAddress,
};

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadFlowApprovalQueueRequest {
    pub flow: FlowAddress,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum FlowApprovalQueueResponse {
    Ready {
        flow: FlowAddress,
        /// The owner returns a typed receipt from the User resolve RPC.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decision_receipts: Option<bool>,
        requests: Vec<FlowApprovalRow>,
        groups: Vec<PermissionGroupView>,
    },
    Unavailable {
        flow: FlowAddress,
    },
    Capacity {
        flow: FlowAddress,
    },
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct FlowApprovalRow {
    pub request_id: Uuid,
    pub revision: u64,
    pub requesting_run_id: FlowRunId,
    /// Absence means the original ID exceeded the review projection budget.
    pub tool_use_id: Option<String>,
    /// Opaque correlation with the same Flow's tool presentation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_key: Option<String>,
    pub tool: String,
    pub tier: ApprovalTier,
    pub detail: FlowApprovalDetail,
    /// Exact arguments for a same-path grant. Absent when unavailable or unsafe to display.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_relative_grant_path: Option<String>,
    /// Whether the original tool identity is available for a same-tool grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub same_tool_grant: Option<bool>,
    /// Whether approving can durably grant cross-session access to the target Session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_flow_grant: Option<bool>,
    /// Redacted native renderer data. The ordinary paired surface omits it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Object)]
    pub native_audit: Option<serde_json::Value>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalTier {
    Zero,
    One,
    Two,
    Three,
    Four,
}

#[derive(Debug, Clone, Deserialize, Serialize, ToSchema)]
pub struct ApprovalFlowAccessView {
    pub cross_project: bool,
    pub target_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_session_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_instance_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_session_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_project: Option<String>,
    pub actions: Vec<String>,
    pub remembered_actions: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct FlowApprovalDetail {
    pub intent: Option<String>,
    pub preview: Option<String>,
    pub cwd: Option<String>,
    pub targets: Vec<String>,
    pub path_origin: Option<ApprovalPathOrigin>,
    pub risks: Vec<ApprovalRisk>,
    pub network: bool,
    pub execution_boundary: Option<ApprovalExecutionBoundary>,
    /// Structured cross-session / cross-project flow collaboration target metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flow_access: Option<ApprovalFlowAccessView>,
    /// Some review content is unavailable because it exceeded the projection budget.
    pub incomplete: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalExecutionBoundary {
    Direct,
    Sandboxed,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalRisk {
    WorkspaceExternal,
    Network,
    Irreversible,
    FilesystemWrite,
    ProcessSpawn,
    RepositoryMutation,
    CrossSession,
    CrossProject,
    CrossHost,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalPathOrigin {
    Omitted,
    Relative,
    ExplicitInside,
    ExplicitExternal,
    Unbound,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecisionAction {
    Approved,
    Denied,
    Cancelled,
}

#[derive(Debug, Clone, Deserialize, Serialize, ToSchema)]
pub struct ApprovalDecisionView {
    pub decision_id: Uuid,
    pub action: ApprovalDecisionAction,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FlowApprovalOperation {
    pub flow: FlowAddress,
    pub operation_id: Uuid,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum FlowApprovalSelection {
    Request { request_id: Uuid, revision: u64 },
    Group { group_id: Uuid, revision: u64 },
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ApplyFlowApprovalRequest {
    pub operation: FlowApprovalOperation,
    pub selection: FlowApprovalSelection,
    pub action: PermissionRpcAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<PermissionRpcScope>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct FlowApprovalDecision {
    pub request_id: Uuid,
    pub decision: ApprovalDecisionView,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct FlowApprovalOperationResponse {
    pub operation: FlowApprovalOperation,
    /// Absence does not establish that the operation was rejected.
    pub decisions: Option<Vec<FlowApprovalDecision>>,
}
