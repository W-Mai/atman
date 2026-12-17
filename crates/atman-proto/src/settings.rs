use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadGitCoAuthorRequest {}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct GitCoAuthorSetting {
    pub enabled: bool,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadPromptSuggestionRequest {}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PromptSuggestionSetting {
    pub enabled: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProjectStorageScope {
    Global,
    Local,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct ProjectStorageSetting {
    /// Identifies the actual project and configuration of this Session.
    pub binding: String,
    pub project_root: String,
    pub storage_root: String,
    pub session_scope: ProjectStorageScope,
    pub new_session_scope: ProjectStorageScope,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct FlowProjectStorage {
    pub flow: crate::flows::FlowAddress,
    pub project: Option<ProjectStorageSetting>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetProjectStorageRequest {
    pub flow: crate::flows::FlowAddress,
    pub binding: String,
    pub expected: ProjectStorageScope,
    pub scope: ProjectStorageScope,
}
