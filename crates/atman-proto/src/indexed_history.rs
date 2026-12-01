//! Local operator discovery and recovery of partial, indexed Session history.
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct IndexedHistorySource {
    pub session: Uuid,
    /// Catalog identity of the index. The client never supplies a filesystem path.
    pub index: String,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct IndexedHistoryQuery {
    pub query: String,
    pub offset: usize,
    pub revision: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct IndexedHistoryEntry {
    pub source: IndexedHistorySource,
    pub title: String,
    pub project: Option<String>,
    pub messages: u64,
    pub updated_at: String,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct IndexedHistoryPage {
    pub revision: String,
    pub query: String,
    pub offset: usize,
    pub total: usize,
    #[schema(max_items = 32)]
    pub entries: Vec<IndexedHistoryEntry>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct IndexedHistoryReview {
    pub source: IndexedHistorySource,
    pub digest: String,
    pub records: u64,
    pub gaps: u64,
    pub missing_images: u64,
    pub missing_outputs: u64,
    #[schema(max_items = 3)]
    pub preview: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RecoverIndexedHistoryRequest {
    pub source: IndexedHistorySource,
    pub digest: String,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct RecoveredIndexedHistory {
    pub source: IndexedHistorySource,
    pub digest: String,
    pub session: Uuid,
}

/// A historical source is an ownership partition in an original log or a retained immutable archive.
#[derive(Clone, Debug, Deserialize, Serialize, ToSchema, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum HistoricalSession {
    Original {
        session: Uuid,
    },
    Archive {
        session: Uuid,
        instance: Option<Uuid>,
    },
}
#[derive(Clone, Debug, Deserialize, Serialize, ToSchema, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum HistoryPartition {
    Default,
    Agent { owner: String },
    SpawnedRun { run_id: String },
    Unassigned,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct HistoricalSessionQuery {
    pub partition_offset: usize,
    pub source: HistoricalSession,
    pub owner: Option<HistoryPartition>,
    pub offset: usize,
    pub digest: Option<String>,
}
#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct HistoricalPartitionEntry {
    pub owner: HistoryPartition,
    pub records: u64,
}
#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct HistoricalPreview {
    pub role: String,
    pub text: String,
    pub truncated: bool,
}
#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct HistoricalMessageQuery {
    pub source: HistoricalSession,
    pub owner: HistoryPartition,
    pub digest: String,
    /// Zero-based message in this ownership partition's retained context.
    pub message: usize,
    pub position: crate::conversation::ConversationTextPosition,
}
#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct HistoricalMessagePage {
    pub request: HistoricalMessageQuery,
    pub role: crate::conversation::ConversationRole,
    pub kind: crate::conversation::ConversationTextKind,
    #[schema(max_length = 8192)]
    pub text: String,
    pub next: Option<crate::conversation::ConversationTextPosition>,
}
#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct HistoricalSessionReview {
    pub source: HistoricalSession,
    pub owner: HistoryPartition,
    pub source_session: Uuid,
    pub title: String,
    pub digest: String,
    pub records: u64,
    pub context_messages: usize,
    pub omitted_records: usize,
    pub destination: Option<Uuid>,
    pub offset: usize,
    #[schema(max_items = 12)]
    pub preview: Vec<HistoricalPreview>,
    pub partition_offset: usize,
    pub partition_count: usize,
    #[schema(max_items = 32)]
    pub partitions: Vec<HistoricalPartitionEntry>,
}
#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ContinueHistoricalSession {
    pub source: HistoricalSession,
    pub owner: HistoryPartition,
    pub digest: String,
    pub source_session: Uuid,
    pub destination: Uuid,
}
#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct HistoricalContinuation {
    pub source: HistoricalSession,
    pub owner: HistoryPartition,
    pub digest: String,
    pub flow: crate::flows::FlowAddress,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct OriginalHistoryQuery {
    pub session: Uuid,
    pub deletion: bool,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct OriginalHistoryReview {
    pub session: Uuid,
    pub title: Option<String>,
    pub removal_digest: Option<String>,
    pub cleanup_pending: bool,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum OriginalHistoryChange {
    Rename {
        expected_title: Option<String>,
        title: Option<String>,
    },
    Delete {
        digest: String,
        old_executor_stopped: bool,
    },
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EditOriginalHistory {
    pub session: Uuid,
    pub change: OriginalHistoryChange,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OriginalHistoryReceipt {
    Renamed {
        session: Uuid,
        title: Option<String>,
    },
    Deleted {
        session: Uuid,
        digest: String,
    },
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ContinuationOriginQuery {
    pub session: Uuid,
    pub review_removal: bool,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct ContinuationOrigin {
    pub session: Uuid,
    pub original: Option<Uuid>,
    pub removal: Option<OriginalHistoryReview>,
}
