//! Committed facts for one Flow's overview.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::flows::{FlowAddress, FlowCursor};

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct FlowOverviewResponse {
    pub flow: FlowAddress,
    pub cursor: FlowCursor,
    pub project_root: Option<OverviewText>,
    pub goal: Option<OverviewGoal>,
    pub planning: OverviewPlanning,
    /// Recorded intent only; this does not confirm a worktree exists or is held.
    pub workspace: Option<OverviewWorkspace>,
}

#[derive(Debug, Deserialize, PartialEq, Serialize, ToSchema)]
pub struct FlowOverviewResourcesResponse {
    pub flow: FlowAddress,
    pub context: Option<OverviewContext>,
    pub mcp: Option<OverviewMcp>,
}

#[derive(Debug, Deserialize, PartialEq, Serialize, ToSchema)]
pub struct OverviewContext {
    pub model: Option<OverviewText>,
    pub window_tokens: Option<u64>,
    pub window_budget: Option<u64>,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub last_ttft_ms: Option<u64>,
    pub last_tokens_per_sec: Option<f64>,
    pub memory_recent_count: u16,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct OverviewMcp {
    pub connected: usize,
    pub total: usize,
    pub servers: Vec<OverviewMcpServer>,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct OverviewMcpServer {
    pub name: OverviewText,
    pub transport: OverviewMcpTransport,
    pub state: OverviewMcpState,
    pub tool_count: Option<usize>,
    /// Why the server is not connected. Present only for the error, disconnected and timeout
    /// states, with credentials hidden.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<OverviewText>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OverviewMcpTransport {
    Stdio,
    Http,
    Sse,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OverviewMcpState {
    Disabled,
    Pending,
    Connecting,
    Connected,
    Error,
    Disconnected,
    Timeout,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct OverviewText {
    pub text: String,
    pub truncated: bool,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct OverviewGoal {
    pub id: String,
    pub revision: u64,
    pub objective: OverviewText,
    pub status: OverviewGoalStatus,
    pub pause_reason: Option<OverviewGoalPauseReason>,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OverviewGoalStatus {
    Active,
    Paused,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OverviewGoalPauseReason {
    UserRequested,
    ParentRequested,
    Completed,
    NeedsInput,
    Blocked,
    Cancelled,
    RunFailed,
    Interrupted,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct OverviewPlanning {
    pub revision: u64,
    pub plan: Option<OverviewPlan>,
    pub todos: Vec<OverviewTodo>,
    /// Counts cover all Todos, even when the item list is truncated.
    pub todo_counts: OverviewTodoCounts,
    pub todos_truncated: bool,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct OverviewPlan {
    pub id: OverviewText,
    pub title: OverviewText,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<chrono::DateTime<chrono::Utc>>,
    pub steps: Vec<OverviewPlanStep>,
    pub done: usize,
    pub total: usize,
    pub steps_truncated: bool,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct OverviewPlanStep {
    pub index: usize,
    pub text: OverviewText,
    pub done: bool,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct OverviewTodo {
    pub id: Uuid,
    #[serde(rename = "where")]
    pub where_: OverviewText,
    pub why: OverviewText,
    pub how: OverviewText,
    pub expected_result: OverviewText,
    pub status: OverviewTodoStatus,
}

#[derive(Debug, Default, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct OverviewTodoCounts {
    pub pending: usize,
    pub in_progress: usize,
    pub done: usize,
    pub cancelled: usize,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OverviewTodoStatus {
    Pending,
    InProgress,
    Done,
    Cancelled,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct OverviewWorkspace {
    pub path: OverviewText,
    pub kind: OverviewWorkspaceKind,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OverviewWorkspaceKind {
    Allocate,
    Share,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct FlowWorkspaceDetails {
    pub flow: FlowAddress,
    pub workspace: Option<WorkbenchWorkspace>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct WorkbenchWorkspace {
    pub id: OverviewText,
    pub path: OverviewText,
    pub repository: OverviewText,
    pub kind: OverviewWorkspaceKind,
    pub sponsor: Option<FlowAddress>,
    pub allocation_base: Option<OverviewText>,
    pub registry_state: Option<OverviewText>,
    pub retained: Option<bool>,
    pub checkout: WorkbenchCheckout,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum WorkbenchCheckout {
    Available {
        head: OverviewText,
        branch: Option<OverviewText>,
        dirty: bool,
    },
    Missing,
    Unregistered,
    Unavailable {
        reason: OverviewText,
    },
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct FlowGoalPanelRequest {
    pub flow: FlowAddress,
    pub request_id: Option<Uuid>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct FlowGoalPanel {
    pub flow: FlowAddress,
    pub head: crate::history::HistoryHead,
    pub goal: Option<OverviewGoal>,
    pub editable: bool,
    pub committed_request: Option<Uuid>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkbenchGoalAction {
    Set,
    Create,
    Pause,
    Resume,
    Clear,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FlowGoalEdit {
    pub flow: FlowAddress,
    pub head: crate::history::HistoryHead,
    pub request_id: Uuid,
    pub goal_id: Option<String>,
    pub expected_revision: Option<u64>,
    pub action: WorkbenchGoalAction,
    pub text: Option<String>,
}
