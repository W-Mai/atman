//! Conversation selection identities for client observations and write admission.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

pub const HISTORY_ADMISSION_ERROR: i32 = -32002;

/// A selected conversation generation, independent of execution and journal revisions.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct HistoryHead {
    pub branch: Uuid,
    pub version: u64,
}

/// Fresh input was rejected before acceptance; an accepted retry retains its original receipt.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HistoryAdmissionError {
    Required {
        current: HistoryHead,
    },
    Changed {
        expected: HistoryHead,
        current: HistoryHead,
    },
}

use crate::{
    flows::{FlowAddress, FlowCursor},
    responses::InputTurn,
};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct HistorySource {
    pub flow: FlowAddress,
    pub branch: Uuid,
    pub cursor: FlowCursor,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct HistoryBranchesRequest {
    pub flow: FlowAddress,
    pub expected_head: HistoryHead,
    pub offset: u64,
    /// Number of rows, between 1 and 100.
    pub limit: u32,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct HistoryBranch {
    pub id: Uuid,
    pub parent: Option<HistorySource>,
    pub created: FlowCursor,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct HistoryBranchesResponse {
    pub flow: FlowAddress,
    pub head: HistoryHead,
    pub observed: FlowCursor,
    pub branches: Vec<HistoryBranch>,
    pub total: u64,
    pub next_offset: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ConversationCutoff {
    BeforeUserTurn {
        lease: InputTurn,
        input: Uuid,
        receipt: FlowCursor,
    },
    AfterCompletedTurn {
        lease: InputTurn,
        receipt: FlowCursor,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ForkSourceReviewRequest {
    pub observed: HistorySource,
    pub expected_head: HistoryHead,
    /// When absent, select the latest successful turn at the observed cursor.
    pub cutoff: Option<ConversationCutoff>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct ForkSourceReviewResponse {
    pub observed: HistorySource,
    pub head: HistoryHead,
    pub source: HistorySource,
    pub selected: Option<ConversationCutoff>,
    pub admission: Option<FlowCursor>,
    pub excluded_turns: usize,
    pub catalog: FlowCursor,
    pub session_project: Option<String>,
    pub flow_project: Option<String>,
    pub working_directory: Option<String>,
    pub history_records: usize,
    pub snapshot_bytes: usize,
    pub asset_copy_bytes: usize,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForkLocation {
    SourceProject,
    SourceWorkingDirectory,
}

/// Submit the reviewed source and the independently selected destination binding.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateForkRequest {
    pub operation_id: Uuid,
    pub review: ForkSourceReviewRequest,
    pub source: HistorySource,
    pub catalog: FlowCursor,
    pub asset_copy_bytes: usize,
    pub location: ForkLocation,
    pub title: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ForkStatusRequest {
    pub operation_id: Uuid,
    pub source: FlowAddress,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ForkProgress {
    Unseen,
    Preparing {
        destination: FlowAddress,
    },
    RetryRequired {
        destination: FlowAddress,
    },
    Ready {
        destination: FlowAddress,
        activation: FlowCursor,
        publication_digest: String,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct ForkOperationResponse {
    pub operation_id: Uuid,
    pub source: FlowAddress,
    pub progress: ForkProgress,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum HistoryTarget {
    Revert {
        observed: HistorySource,
        cutoff: Box<ConversationCutoff>,
        branch: Uuid,
    },
    Restore {
        branch: Uuid,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct HistoryReviewRequest {
    pub flow: FlowAddress,
    pub request_id: Uuid,
    pub expected_head: HistoryHead,
    pub target: HistoryTarget,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct HistoryGoalVersion {
    pub id: String,
    pub revision: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct HistoryQueueItem {
    pub message: Uuid,
    pub revision: FlowCursor,
}

/// Submit exactly the reviewed request; sender identity is supplied by authentication.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct HistoryOperationRequest {
    pub flow: FlowAddress,
    pub request_id: Uuid,
    pub expected_head: HistoryHead,
    pub execution_revision: u64,
    pub active: Option<InputTurn>,
    pub goal: Option<HistoryGoalVersion>,
    pub queued: Vec<HistoryQueueItem>,
    pub target: HistoryTarget,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HistorySelection {
    Create { branch: Uuid, parent: HistorySource },
    Restore { branch: Uuid },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct HistoryReviewResponse {
    pub request: HistoryOperationRequest,
    pub selection: HistorySelection,
    pub affected_turns: Option<usize>,
    pub admitted_inputs: Vec<Uuid>,
    #[serde(default)]
    pub recoverable_inputs: Vec<Uuid>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct HistoryOperationQuery {
    pub flow: FlowAddress,
    pub request_id: Uuid,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct HistoryRecoverInputRequest {
    pub flow: FlowAddress,
    pub request_id: Uuid,
    pub input: Uuid,
    pub applied_head: HistoryHead,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct HistoryRecoveredInput {
    pub flow: FlowAddress,
    pub request_id: Uuid,
    pub input: Uuid,
    pub head: HistoryHead,
    pub acceptance: FlowCursor,
    pub recoverable_inputs: Vec<Uuid>,
    pub text: String,
    pub quote: Option<String>,
    pub images: Vec<crate::InlineImage>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum HistoryOperationStatus {
    Preparing,
    Stopping,
    Ready {
        receipt: FlowCursor,
        completion: Option<FlowCursor>,
    },
    Aborted {
        receipt: FlowCursor,
    },
    Applied {
        receipt: FlowCursor,
        head: HistoryHead,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct HistoryCancellation {
    pub request_id: Uuid,
    pub receipt: FlowCursor,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct HistoryOperationRecord {
    pub request: HistoryOperationRequest,
    pub selection: HistorySelection,
    pub accepted: FlowCursor,
    pub cancellation: Option<HistoryCancellation>,
    pub status: HistoryOperationStatus,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct HistoryStatusResponse {
    pub flow: FlowAddress,
    pub request_id: Uuid,
    pub operation: Option<HistoryOperationRecord>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct HistoryPendingResponse {
    pub flow: FlowAddress,
    pub operation: Option<HistoryOperationRecord>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct HistoryHoldReleaseResponse {
    pub flow: FlowAddress,
    pub released: Option<HistoryOperationRecord>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SearchHistoryScope {
    Session,
    Project,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchHistoryRequest {
    pub flow: crate::flows::FlowAddress,
    pub scope: SearchHistoryScope,
    #[schema(max_length = 512)]
    pub query: String,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct SearchHistoryHit {
    pub session: String,
    pub sequence: u64,
    pub kind: String,
    pub time: String,
    pub snippet: String,
    pub preview: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct SearchHistoryResponse {
    pub flow: crate::flows::FlowAddress,
    pub scope: SearchHistoryScope,
    pub query: String,
    #[schema(max_items = 50)]
    pub hits: Vec<SearchHistoryHit>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct HostHistorySearchRequest {
    #[schema(max_length = 512)]
    pub query: String,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct HostHistorySearchResponse {
    pub query: String,
    #[schema(max_items = 50)]
    pub hits: Vec<SearchHistoryHit>,
    pub warnings: Vec<String>,
}
