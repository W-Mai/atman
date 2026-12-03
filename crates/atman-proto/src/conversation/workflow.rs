use super::*;

/// Disclosure of the original execution graph for one observed turn.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadConversationWorkflowRequest {
    pub locator: ConversationUsageLocator,
    pub structure: bool,
    /// Bounded document overview with the root and the most recent context.
    pub compact: bool,
    /// Refresh only the visible heading of a folded workflow. No outline or inspector is requested.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub summary_only: bool,
    #[schema(max_items = 64)]
    pub expanded_groups: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schema(max_items = 64)]
    pub collapsed_groups: Vec<String>,
    pub offset: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(min_length = 1, max_length = 1024)]
    pub inspect: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConversationWorkflowStatus {
    Pending,
    Running,
    Ok,
    Error,
    Cancelled,
    Empty,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct ConversationWorkflowNode {
    pub id: String,
    pub label: String,
    pub kind: String,
    pub status: ConversationWorkflowStatus,
    pub depth: usize,
    pub connector: String,
    pub has_children: bool,
    #[serde(default)]
    pub current: bool,
    pub completed_group: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_open: Option<bool>,
    pub parallel: bool,
    pub elapsed_ms: Option<u64>,
    pub arguments: Option<String>,
    pub result: Option<String>,
    pub permission: Option<String>,
    pub permission_detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_badge: Option<WorkflowApprovalBadge>,
    pub model: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct WorkflowApprovalBadge {
    pub state: WorkflowApprovalState,
    pub grouped: bool,
    pub pending_user_request: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowApprovalState {
    Pending,
    Approved,
    Denied,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct WorkflowSourceField {
    pub name: String,
    pub value: String,
    pub kind: WorkflowSourceKind,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowSourceKind {
    Text,
    Identity,
    Timestamp,
    Measurement,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct WorkflowInspector {
    pub node: ConversationWorkflowNode,
    pub fields: Vec<WorkflowSourceField>,
    pub pending_user_request: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct WorkflowHeadingUsage {
    pub routes: String,
    pub single: bool,
    pub input: u64,
    pub output: u64,
    pub cache: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct ConversationWorkflowSummary {
    pub status: ConversationWorkflowStatus,
    pub elapsed_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heading_usage: Option<WorkflowHeadingUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<usize>,
    pub nodes: usize,
    pub tools: usize,
    pub calls: usize,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub insertions: u64,
    pub deletions: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ReadConversationWorkflowResponse {
    Ready {
        locator: Box<ConversationUsageLocator>,
        summary: Box<ConversationWorkflowSummary>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        supports_inspection: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        supports_summary_only: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inspector: Option<Box<WorkflowInspector>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_tool: Option<Box<ConversationWorkflowNode>>,
        offset: usize,
        total: usize,
        #[schema(max_items = 96)]
        rows: Vec<ConversationWorkflowNode>,
    },
    Capacity {
        kind: ConversationCapacityKind,
        required_at_least: usize,
        allowed: usize,
    },
    SourceChanged,
    Unavailable,
}

/// Complete renderer input for a native client. The bounded browser outline remains independent.
#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ReadConversationWorkflowGraphResponse {
    Ready {
        locator: Box<ConversationUsageLocator>,
        #[schema(value_type = Object)]
        graph: serde_json::Value,
    },
    Capacity {
        kind: ConversationCapacityKind,
        required_at_least: usize,
        allowed: usize,
    },
    SourceChanged,
    Unavailable,
}
