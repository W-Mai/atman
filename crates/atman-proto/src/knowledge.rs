//! Operator browsing of the selected Flow's loaded rules and project knowledge.
use crate::flows::FlowAddress;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeSection {
    Rules,
    Confessions,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct FlowKnowledgeRequest {
    pub flow: FlowAddress,
    pub section: KnowledgeSection,
    pub query: String,
    pub offset: usize,
    /// A returned catalog identity. Never interpreted as a path.
    pub selected: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct KnowledgeEntry {
    pub id: String,
    pub title: String,
    pub scope: String,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct FlowKnowledgePage {
    pub flow: FlowAddress,
    pub section: KnowledgeSection,
    pub query: String,
    pub offset: usize,
    pub selected: Option<String>,
    pub content: Option<String>,
    pub total: usize,
    #[schema(max_items = 48)]
    pub rows: Vec<KnowledgeEntry>,
}
