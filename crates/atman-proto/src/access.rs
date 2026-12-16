use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::flows::FlowAddress;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FlowAccessAction {
    Discover,
    ReadOutput,
    ReadContext,
    Send,
    Watch,
    Control,
    ManageGoal,
    Rename,
    ApprovePermission,
    Delegate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SessionAccessTarget {
    Flow { flow: FlowAddress },
    Session { session_id: Uuid },
    AllSessions,
    RemoteHost { host: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionAccessGrantView {
    pub grant_id: Uuid,
    pub grantee: FlowAddress,
    pub target: SessionAccessTarget,
    pub actions: Vec<FlowAccessAction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_session_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_project_root: Option<String>,
    pub cross_project: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadSessionAccessRequest {
    pub session_id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadSessionAccessResponse {
    pub session_id: Uuid,
    pub grants: Vec<SessionAccessGrantView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct GrantSessionAccessRequest {
    pub session_id: Uuid,
    pub grantee: FlowAddress,
    pub target: SessionAccessTarget,
    pub actions: Vec<FlowAccessAction>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct GrantSessionAccessResponse {
    pub session_id: Uuid,
    pub grant: SessionAccessGrantView,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RevokeSessionAccessRequest {
    pub session_id: Uuid,
    pub grant_id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RevokeSessionAccessResponse {
    pub session_id: Uuid,
    pub grant_id: Uuid,
}
