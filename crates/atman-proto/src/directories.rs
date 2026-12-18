//! Relation and watcher directories for the local operator.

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
#[serde(deny_unknown_fields)]
pub struct ReadHostLinks {
    pub before: Option<Uuid>,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct HostLinksPage {
    pub next: Option<Uuid>,
    pub inspected: usize,
    pub total_sessions: usize,
    pub links: Vec<FlowLink>,
    pub failures: Vec<String>,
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
    RemoteHost(String),
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct FlowLink {
    pub id: Uuid,
    pub source: FlowAddress,
    pub target: LinkTarget,
    pub kind: LinkKind,
    pub active: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize, ToSchema)]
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
#[serde(deny_unknown_fields)]
pub struct ReadHostWatchDirectory {
    pub after: Option<WatchDirectoryPosition>,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct HostWatchDirectoryPage {
    pub next: Option<WatchDirectoryPosition>,
    pub inspected: usize,
    pub total_sessions: usize,
    pub owners: Vec<WatcherDirectoryOwner>,
    pub failures: Vec<String>,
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
    pub processes: Vec<WatcherProcessChoice>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
pub struct RemoteMeshWatcherMeta {
    pub host: String,
    pub target_kind: String,
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
    pub cooldown_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_fires: Option<u64>,
    pub fires_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_matched_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct WatcherRow {
    pub definition: WatcherDefinition,
    pub status: WatcherStatus,
    pub registered_at: String,
    pub matched: usize,
    pub pending: usize,
    pub input_committed: usize,
    pub cancelled: usize,
    pub last_event: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_mesh: Option<RemoteMeshWatcherMeta>,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct WatcherDefinition {
    pub id: Uuid,
    pub once: bool,
    pub expires_at: Option<String>,
    pub source: WatcherSource,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WatcherSource {
    Flow {
        source: FlowAddress,
        filter: WatchEventRule,
    },
    Process {
        source: WatcherProcess,
        pattern: String,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WatchEventRule {
    FinalAnswers,
    AnswerContains { text: String },
    AnswersExceptTurn { turn: Uuid },
    TurnCompleted { turn: Option<Uuid> },
    InstanceClosed,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct WatcherProcess {
    pub kind: WatcherProcessKind,
    pub handle: String,
    pub incarnation: Uuid,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WatcherProcessKind {
    Bash,
    Terminal,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct WatcherProcessChoice {
    pub source: WatcherProcess,
    pub label: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct SaveWatcherRequest {
    pub flow: FlowAddress,
    pub expected: Option<WatcherDefinition>,
    pub replacement: WatcherDefinition,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct SaveWatcherResponse {
    pub flow: FlowAddress,
    pub id: Uuid,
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
