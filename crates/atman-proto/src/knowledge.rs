//! Operator browsing of the selected Flow's loaded rules and project knowledge.
use crate::flows::FlowAddress;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeSection {
    Rules,
    Confessions,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
pub struct FlowKnowledgeRequest {
    pub flow: FlowAddress,
    pub section: KnowledgeSection,
    pub query: String,
    pub offset: usize,
    pub history_offset: Option<usize>,
    pub related_offset: Option<usize>,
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
    pub store: Option<String>,
    pub confession: Option<KnowledgeConfession>,
    pub rule_source: Option<KnowledgeRuleSource>,
    pub history: Option<KnowledgeHistory>,
    pub total: usize,
    #[schema(max_items = 48)]
    pub rows: Vec<KnowledgeEntry>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct KnowledgeFields {
    pub trigger: String,
    pub rule_violated: String,
    pub what_i_did: String,
    pub why: String,
    pub mitigation: String,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct KnowledgeRuleSource {
    pub scope: String,
    pub source: String,
    pub path: String,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct KnowledgeRelation {
    pub id: uuid::Uuid,
    /// The active record's trigger at read time.
    pub title: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct KnowledgeRelations {
    pub offset: usize,
    pub total: usize,
    #[schema(max_items = 24)]
    pub rows: Vec<KnowledgeRelation>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct KnowledgeConfession {
    pub category: Option<String>,
    pub related: Option<KnowledgeRelations>,
    pub id: uuid::Uuid,
    pub revision: u64,
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// Oversized records can be read and archived but never edited from a truncated preview.
    pub fields: Option<KnowledgeFields>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct KnowledgeHistory {
    pub offset: usize,
    pub total: usize,
    #[schema(max_items = 8)]
    pub entries: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum KnowledgeChange {
    ReloadRules,
    Revise {
        id: uuid::Uuid,
        revision: u64,
        fields: KnowledgeFields,
    },
    Archive {
        id: uuid::Uuid,
        revision: u64,
    },
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EditKnowledgeRequest {
    pub flow: FlowAddress,
    /// Identity from the displayed catalog. Never used to construct a path.
    pub store: String,
    pub change: KnowledgeChange,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct KnowledgeReceipt {
    pub flow: FlowAddress,
    pub store: String,
    pub id: Option<uuid::Uuid>,
    pub revision: Option<u64>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeOrganizationRequest {
    pub flow: FlowAddress,
    pub store: String,
    pub offset: usize,
    #[serde(default)]
    pub query: String,
    pub action: KnowledgeOrganizationAction,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum KnowledgeOrganizationAction {
    Inspect,
    Generate {
        previous: uuid::Uuid,
        request: uuid::Uuid,
    },
    Cancel {
        revision: uuid::Uuid,
    },
    Apply {
        revision: uuid::Uuid,
        except: bool,
        #[schema(max_items = 500)]
        ids: Vec<uuid::Uuid>,
    },
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct KnowledgeOrganizationPage {
    pub request: Option<uuid::Uuid>,
    pub flow: FlowAddress,
    pub store: String,
    pub revision: uuid::Uuid,
    pub offset: usize,
    #[serde(default)]
    pub query: String,
    pub outcome: KnowledgeOrganizationOutcome,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum KnowledgeOrganizationOutcome {
    Idle,
    Generating {
        completed: usize,
        total: usize,
    },
    Review {
        total: usize,
        matches: usize,
        #[schema(max_items = 25)]
        rows: Vec<KnowledgeProposal>,
    },
    Cancelled,
    Applying,
    Applied {
        count: usize,
    },
    GenerationFailed,
    ApplyFailed,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct KnowledgeProposal {
    pub id: uuid::Uuid,
    pub title: String,
    pub revision: u64,
    pub category: String,
    pub reason: String,
    #[schema(max_items = 12)]
    pub related_ids: Vec<uuid::Uuid>,
}
