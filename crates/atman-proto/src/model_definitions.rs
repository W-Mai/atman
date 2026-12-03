//! Local operator management of the selected Flow's model configuration.
use crate::{composer::ComposerReasoning, flows::FlowAddress};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DefinitionSection {
    Models,
    Aliases,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelDefinitionsQuery {
    pub flow: FlowAddress,
    pub section: DefinitionSection,
    pub query: String,
    pub offset: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DefinitionOptions {
    pub provider: Option<String>,
    pub api: Option<String>,
    pub context_budget: Option<u64>,
    pub max_tokens: Option<u32>,
    pub reasoning: ComposerReasoning,
    pub enabled: bool,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct ModelDefinitionRow {
    pub name: String,
    pub model: String,
    pub options: Option<DefinitionOptions>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct ModelDefinitionsPage {
    pub flow: FlowAddress,
    #[serde(flatten)]
    pub catalog: ModelDefinitionsCatalog,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct ModelDefinitionsCatalog {
    pub scope: String,
    pub revision: String,
    pub section: DefinitionSection,
    pub query: String,
    pub offset: usize,
    pub total: usize,
    #[schema(max_items = 48)]
    pub rows: Vec<ModelDefinitionRow>,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ModelDefinitionChange {
    SaveModel {
        original: Option<String>,
        name: String,
        model: String,
        options: DefinitionOptions,
    },
    SaveAlias {
        original: Option<String>,
        name: String,
        model: String,
    },
    RemoveModel {
        name: String,
    },
    RemoveAlias {
        name: String,
    },
    SetDefault {
        name: String,
    },
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelDefinitionEdit {
    pub flow: FlowAddress,
    pub scope: String,
    pub revision: String,
    pub change: ModelDefinitionChange,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct ModelDefinitionReceipt {
    pub flow: FlowAddress,
    pub scope: String,
    pub observed_revision: String,
    pub name: String,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelProbeRequest {
    pub flow: FlowAddress,
    pub scope: String,
    pub revision: String,
    pub request_id: uuid::Uuid,
    pub original: Option<String>,
    pub provider: String,
    pub model: String,
    pub api: Option<String>,
    pub max_tokens: Option<u32>,
    pub reasoning: ComposerReasoning,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModelProbeStatus {
    Accepted,
    UnsupportedReasoning,
    Unavailable,
    Failed,
    TimedOut,
    Cancelled,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct ModelProbeReceipt {
    pub flow: FlowAddress,
    pub request_id: uuid::Uuid,
    pub scope: String,
    pub revision: String,
    pub status: ModelProbeStatus,
}
