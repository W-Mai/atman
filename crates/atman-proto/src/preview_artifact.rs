//! Read pushed Atman preview artifacts (`preview.push`) directly over JSON-RPC.
//!
//! `flow.preview_block` serves inline artifact cards in the conversation stream (including for
//! paired devices once the daemon confirms the target Flow's journal emitted that block).
//! `project.preview_topics` and `project.preview_topic` are operator-only queries powering the
//! in-app Previews browser without needing a separate localhost HTTP viewer.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::flows::FlowAddress;

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadFlowPreviewBlock {
    pub flow: FlowAddress,
    #[schema(max_length = 128)]
    pub project_id: String,
    #[schema(max_length = 128)]
    pub topic_id: String,
    #[schema(max_length = 128)]
    pub block_id: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct PreviewBlockDto {
    pub id: String,
    pub created_at: String,
    pub kind: String,
    #[schema(value_type = Object)]
    pub payload: serde_json::Value,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct FlowPreviewBlockResponse {
    pub flow: FlowAddress,
    pub project_id: String,
    pub project_name: String,
    pub topic_id: String,
    pub topic_title: String,
    pub block: PreviewBlockDto,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interaction_token: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct InteractFlowPreviewBlock {
    pub flow: FlowAddress,
    #[schema(max_length = 128)]
    pub project_id: String,
    #[schema(max_length = 128)]
    pub topic_id: String,
    #[schema(max_length = 128)]
    pub block_id: String,
    #[schema(max_length = 256)]
    pub interaction_token: String,
    pub request_id: Uuid,
    #[schema(max_length = 64)]
    pub action: String,
    #[schema(value_type = Object)]
    pub payload: serde_json::Value,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct FlowPreviewInteractResponse {
    pub flow: FlowAddress,
    pub request_id: Uuid,
    pub accepted: bool,
    pub delivery: String,
    pub message_id: Uuid,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ListProjectPreviews {
    /// Absolute path of the project root, matching `project.directory`.
    #[schema(max_length = 4096)]
    pub project_root: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct PreviewTopicSummaryDto {
    pub id: String,
    pub title: String,
    pub updated_at: String,
    pub block_count: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct ProjectPreviewsResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_name: Option<String>,
    pub topics: Vec<PreviewTopicSummaryDto>,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadProjectPreviewTopic {
    #[schema(max_length = 128)]
    pub project_id: String,
    #[schema(max_length = 128)]
    pub topic_id: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct ProjectPreviewTopicResponse {
    pub project_id: String,
    pub project_name: String,
    pub id: String,
    pub title: String,
    pub created_at: String,
    pub updated_at: String,
    pub blocks: Vec<PreviewBlockDto>,
}
