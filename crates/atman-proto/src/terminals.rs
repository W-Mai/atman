//! Local operator views of the PTY owned by a particular Flow task.
use crate::flows::FlowAddress;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TerminalQuery {
    pub flow: FlowAddress,
    pub offset: usize,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct TerminalTask {
    pub id: Uuid,
    pub label: String,
    pub command: Option<String>,
    pub status: String,
    pub finished: bool,
    /// Same presentation identity as the originating conversation tool call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_key: Option<String>,
}

#[derive(Deserialize, Serialize, ToSchema)]
pub struct TerminalDirectory {
    pub flow: FlowAddress,
    pub offset: usize,
    pub total: usize,
    #[schema(max_items = 32)]
    pub tasks: Vec<TerminalTask>,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TerminalScreenQuery {
    pub flow: FlowAddress,
    pub task: Uuid,
    pub top: u16,
    pub left: u16,
    pub known: Option<String>,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TerminalSize {
    pub flow: FlowAddress,
    pub task: Uuid,
    pub rows: u16,
    pub cols: u16,
}

/// Stop a running terminal the way the operator's stop control does. Operator tokens only.
#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TerminalStop {
    pub flow: FlowAddress,
    pub task: Uuid,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TerminalStopOutcome {
    /// The stop was requested, or was already under way.
    Stopping,
    /// The terminal had already finished.
    NotRunning,
}

#[derive(Deserialize, Serialize, ToSchema)]
pub struct TerminalStopReceipt {
    pub flow: FlowAddress,
    pub task: Uuid,
    pub outcome: TerminalStopOutcome,
}

#[derive(Deserialize, Serialize, ToSchema)]
pub struct TerminalRun {
    pub text: String,
    pub columns: u16,
    /// An xterm palette index or 0x1000000 + RGB. Default uses the viewer theme.
    pub fg: Option<u32>,
    pub bg: Option<u32>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub dim: bool,
    pub inverse: bool,
}

#[derive(Deserialize, Serialize, ToSchema)]
pub struct TerminalFrame {
    pub flow: FlowAddress,
    pub task: TerminalTask,
    pub rows: u16,
    pub cols: u16,
    pub top: u16,
    pub left: u16,
    pub revision: String,
    pub exit_code: Option<i32>,
    pub lines: Option<Vec<Vec<TerminalRun>>>,
}
