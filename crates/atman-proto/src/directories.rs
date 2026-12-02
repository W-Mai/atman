//! Read-only relation and watcher directories for the local operator.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::flows::FlowAddress;

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct ReadLinks {
    pub flow: FlowAddress,
    pub global: bool,
    pub before: Option<Uuid>,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct LinksPage {
    pub flow: FlowAddress,
    pub global: bool,
    pub next: Option<Uuid>,
    pub inspected: usize,
    pub total_sessions: usize,
    pub links: Vec<FlowLink>,
    pub failures: Vec<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LinkKind {
    Created,
    Read,
    Watch,
    Interject,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(tag = "kind", content = "target", rename_all = "snake_case")]
pub enum LinkTarget {
    Flow(FlowAddress),
    Session(Uuid),
    AllSessions,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct FlowLink {
    pub id: Uuid,
    pub source: FlowAddress,
    pub target: LinkTarget,
    pub kind: LinkKind,
    pub active: bool,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, ToSchema)]
pub struct WatchDirectoryPosition {
    pub session_id: Uuid,
    pub before: Option<Uuid>,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct ReadWatchDirectory {
    pub flow: FlowAddress,
    pub after: Option<WatchDirectoryPosition>,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct WatchDirectoryPage {
    pub flow: FlowAddress,
    pub next: Option<WatchDirectoryPosition>,
    pub inspected: usize,
    pub total_sessions: usize,
    pub owners: Vec<WatcherDirectoryOwner>,
    pub failures: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct WatcherDirectoryOwner {
    pub owner: FlowAddress,
    pub title: String,
    pub active: usize,
    pub total: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct ReadFlowWatchers {
    pub flow: FlowAddress,
    pub before: Option<Uuid>,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct FlowWatchersPage {
    pub flow: FlowAddress,
    pub next: Option<Uuid>,
    pub title: String,
    pub records: Vec<WatcherRow>,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct WatcherRow {
    pub id: Uuid,
    pub source: WatcherSourceView,
    pub status: WatcherStatus,
    pub once: bool,
    pub registered_at: String,
    pub expires_at: Option<String>,
    pub matched: usize,
    pub pending: usize,
    pub input_committed: usize,
    pub cancelled: usize,
    pub last_event: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WatcherSourceView {
    Flow { source: FlowAddress, filter: String },
    Process { handle: String, pattern: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WatcherStatus {
    Active,
    Matched,
    Cancelled,
    Expired,
    SourceClosed,
    Exited,
    SourceLost,
    HistoryGap,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct CancelWatcherRequest {
    pub flow: FlowAddress,
    pub id: Uuid,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct CancelWatcherResponse {
    pub flow: FlowAddress,
    pub id: Uuid,
    pub receipt: crate::flows::FlowCursor,
}
