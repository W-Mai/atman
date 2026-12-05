//! Bounded browser display projection over a persistent Flow journal.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    flows::{FlowAddress, FlowCursor},
    history::{HistoryHead, HistorySource},
    responses::InputTurn,
};

mod workflow;
pub use workflow::*;
mod usage;
pub use usage::*;
mod work_log;
pub use work_log::*;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ConversationItemId {
    pub commit: u64,
    pub fact: usize,
    pub item: usize,
    pub message: usize,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ConversationBefore {
    pub source: HistorySource,
    pub head: HistoryHead,
    pub item: ConversationItemId,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadConversationRequest {
    pub flow: FlowAddress,
    pub before: Option<ConversationBefore>,
    pub limit: u32,
    /// Requests original message-part ordinals for use with the flow.drafts capability.
    #[serde(default)]
    pub include_source_parts: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_work_diffs: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_work_logs: bool,
    /// Requests only the next page of the inherited log directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited_logs_after: Option<ConversationInheritedLogCursor>,
    /// Requests the audited fields of each tool call input (`ToolCall.input`). Needs
    /// `include_source_parts`. Operator tokens only: a paired device that sets it is refused.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_tool_input: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct ConversationPage {
    pub flow: FlowAddress,
    pub source: HistorySource,
    pub head: HistoryHead,
    pub trailing_bytes: u64,
    pub items: Vec<ConversationItem>,
    pub before: Option<ConversationBefore>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_diffs: Option<ConversationWorkDiffs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_logs: Option<ConversationWorkLogs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited_logs: Option<ConversationInheritedLogs>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ConversationDiffRecord {
    pub commit: u64,
    pub fact: usize,
    pub item: usize,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ConversationDiffSource {
    pub receipt: FlowCursor,
    pub record: ConversationDiffRecord,
    pub lease: InputTurn,
    pub title: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ConversationWorkDiffs {
    #[schema(max_items = 64)]
    pub entries: Vec<ConversationDiffSource>,
    pub truncated: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ConversationDiffLocator {
    pub source: HistorySource,
    pub head: HistoryHead,
    pub receipt: FlowCursor,
    pub record: ConversationDiffRecord,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadConversationDiffRequest {
    pub locator: ConversationDiffLocator,
    pub offset: usize,
    #[schema(minimum = 1, maximum = 64)]
    pub limit: u32,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConversationDiffLineKind {
    Header,
    Hunk,
    Added,
    Removed,
    Context,
    Meta,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ConversationDiffLine {
    pub kind: ConversationDiffLineKind,
    pub before: Option<u32>,
    pub after: Option<u32>,
    pub text: String,
    pub truncated: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ReadConversationDiffResponse {
    Ready {
        locator: Box<ConversationDiffLocator>,
        offset: usize,
        next_offset: usize,
        total_lines: usize,
        #[schema(max_items = 64)]
        lines: Vec<ConversationDiffLine>,
    },
    Capacity {
        kind: ConversationCapacityKind,
        required_at_least: usize,
        allowed: usize,
    },
    SourceChanged,
    InvalidRange,
    Unavailable,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct ConversationItem {
    pub id: ConversationItemId,
    pub body: ConversationBody,
    /// Emitted only on request. Synthetic authored rows have null ordinals.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_parts: Option<Vec<Option<usize>>>,
    /// UTF-8 byte boundaries in the displayed authored prompt, in image order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub image_offsets: Vec<Option<usize>>,
    /// Verified authored admission for a User row; absent for inherited or host input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_turn: Option<crate::history::ConversationCutoff>,
    /// Successful completion of the same authored turn within this observation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_turn: Option<crate::history::ConversationCutoff>,
    /// Provenance of a read-only record retained by a Fork's destination.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imported_from: Option<ForkRecordSource>,
    /// Emitted with source_parts when the selected record has a native turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work: Option<ConversationWorkMember>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ForkRecordSource {
    pub flow: FlowAddress,
    pub receipt: FlowCursor,
    pub record: ConversationDiffRecord,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct ConversationWorkMember {
    /// User-visible summary attached to the final publication for this turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(max_length = 120)]
    pub summary: Option<String>,
    pub lease: InputTurn,
    pub role: ConversationWorkRole,
    pub publication: Option<Uuid>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConversationWorkRole {
    Invocation,
    Work,
    FinalAnswer,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConversationRole {
    User,
    Assistant,
    System,
    Tool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConversationBody {
    Message {
        role: ConversationRole,
        turn: Uuid,
        parts: Vec<ConversationPart>,
    },
    Deferred {
        required_at_least: usize,
        allowed: usize,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConversationPart {
    Text {
        text: String,
    },
    Quote {
        text: String,
    },
    Thinking {
        text: String,
    },
    ToolCall {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(max_length = 120)]
        action_label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(max_length = 120)]
        intent: Option<String>,
        /// What the call is about: only the fields `path`, `paths`, `file`, `target`, `cmd`,
        /// `command`, `cwd`, `url`, `query`, `pattern`, `name`, `server`, `tool` and `handle` of the
        /// call input, as masked text, at most 512 bytes each and 2 KiB together. No other field
        /// of the input is ever sent. Present only when the request asks for it with
        /// `include_tool_input`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(value_type = Object)]
        input: Option<serde_json::Value>,
        /// Opaque correlation with the loaded Flow's User approval queue.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        approval_key: Option<String>,
    },
    ToolResult {
        /// The tool itself returned an error.
        failed: bool,
        /// The tool returned without an error, but its own result says the work failed (a failing
        /// test run, a rejected push, an HTTP error status, an MCP error). Decided on the whole
        /// committed result, before the preview is cut. False when the tool is not known.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        soft_failed: bool,
        /// Name of the tool that produced this result. Absent when its call is not in the same page.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool: Option<String>,
        /// Matches the originating tool call within its producing run.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call_key: Option<String>,
        /// Bounded text from the committed message.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(max_length = 2048)]
        preview: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        preview_truncated: bool,
        /// Byte length of the committed inline result when its displayed preview is truncated.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        recorded_bytes: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        artifact: Option<ConversationArtifact>,
    },
    Image,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConversationCapacityKind {
    SourceRecord,
    DecodeWork,
    RetainedIndex,
    BranchMetadata,
    SelectionWork,
    PageSourceBytes,
    ScanBytes,
    ReadersBusy,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ReadConversationResponse {
    Ready {
        page: Box<ConversationPage>,
    },
    Capacity {
        flow: FlowAddress,
        kind: ConversationCapacityKind,
        required_at_least: usize,
        allowed: usize,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ConversationArtifact {
    #[schema(min_length = 36, max_length = 36)]
    pub id: String,
    pub bytes: usize,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ConversationArtifactLocator {
    pub source: HistorySource,
    pub head: HistoryHead,
    pub item: ConversationItemId,
    pub part: u32,
    #[schema(min_length = 36, max_length = 36)]
    pub id: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadConversationArtifactRequest {
    pub locator: ConversationArtifactLocator,
    pub offset: usize,
    #[schema(minimum = 4, maximum = 32768)]
    pub limit: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<ArtifactVerification>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ArtifactVerification {
    pub id: uuid::Uuid,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cancel: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ReadConversationArtifactResponse {
    Ready {
        locator: Box<ConversationArtifactLocator>,
        content: String,
        offset: usize,
        next_offset: usize,
        total_bytes: usize,
        has_more: bool,
    },
    Capacity {
        kind: ConversationCapacityKind,
        required_at_least: usize,
        allowed: usize,
    },
    VerificationBudget {
        required: usize,
        allowed: usize,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        progressive: bool,
    },
    Verifying {
        locator: Box<ConversationArtifactLocator>,
        verified_bytes: usize,
        total_bytes: usize,
    },
    VerificationCancelled,
    SourceChanged,
    ContentChanged,
    InvalidRange,
    Unavailable,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ConversationMessageLocator {
    pub source: HistorySource,
    pub head: HistoryHead,
    pub item: ConversationItemId,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ConversationTextPosition {
    pub part: usize,
    pub offset: usize,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadRecordedMessageRequest {
    pub locator: ConversationMessageLocator,
    pub position: ConversationTextPosition,
    /// Address an original tool-result ordinal and stay inside that part.
    pub tool_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seek: Option<ConversationTextSeek>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConversationTextSeek {
    /// Align the requested byte offset to the preceding UTF-8 boundary.
    Byte,
    /// Read the final window of the selected part. The request offset is zero.
    End,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct ConversationTextExtent {
    pub start: usize,
    pub bytes: usize,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadConversationMessageRequest {
    pub locator: ConversationMessageLocator,
    pub position: ConversationTextPosition,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConversationTextKind {
    Text,
    Quote,
    Thinking,
    ToolCall,
    ToolPreview,
    ToolOutput,
    Image,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ReadConversationMessageResponse {
    Ready {
        locator: Box<ConversationMessageLocator>,
        role: ConversationRole,
        kind: ConversationTextKind,
        #[schema(max_length = 8192)]
        text: String,
        position: ConversationTextPosition,
        next: Option<ConversationTextPosition>,
        /// Extent of the authorized display part, including the aligned start of this window.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        extent: Option<ConversationTextExtent>,
    },
    Capacity {
        kind: ConversationCapacityKind,
        required_at_least: usize,
        allowed: usize,
    },
    SourceChanged,
    InvalidRange,
    Unavailable,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ConversationImageLocator {
    pub source: HistorySource,
    pub head: HistoryHead,
    pub item: ConversationItemId,
    pub part: u32,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadConversationImageRequest {
    pub locator: ConversationImageLocator,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub enum ConversationImageMediaType {
    #[serde(rename = "image/png")]
    Png,
    #[serde(rename = "image/jpeg")]
    Jpeg,
    #[serde(rename = "image/gif")]
    Gif,
    #[serde(rename = "image/webp")]
    Webp,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ReadConversationImageResponse {
    Ready {
        locator: Box<ConversationImageLocator>,
        media_type: ConversationImageMediaType,
        #[schema(min_length = 4, max_length = 5592408)]
        data_base64: String,
    },
    Capacity {
        kind: ConversationCapacityKind,
        required_at_least: usize,
        allowed: usize,
    },
    ByteLimit {
        allowed: usize,
    },
    SourceChanged,
    ContentChanged,
    Unavailable,
}
