//! Local operator provider registrations. Saved credentials never enter a catalog response.
use crate::flows::FlowAddress;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ProviderQuery {
    pub flow: FlowAddress,
    pub query: String,
    pub offset: usize,
}

#[derive(Deserialize, Serialize, ToSchema)]
pub struct ProviderPreset {
    pub name: String,
    pub kind: String,
    pub base_url: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ProviderOptions {
    pub api_key_env: Option<String>,
    pub has_key: bool,
    pub base_url: Option<String>,
    pub endpoint_hidden: bool,
    pub api: Option<String>,
    pub reasoning_format: Option<String>,
    pub max_tokens: Option<u32>,
    pub max_tools: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_cache_key: Option<bool>,
    pub enabled: bool,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProviderSource {
    Environment,
    SignIn,
    Config,
}

#[derive(Deserialize, Serialize, ToSchema)]
pub struct ProviderRow {
    pub name: String,
    pub source: ProviderSource,
    pub kind: String,
    pub status: String,
    pub models: Option<usize>,
    pub options: Option<ProviderOptions>,
    pub account: Option<ProviderAccount>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ProviderAccount {
    pub id: String,
    pub revision: String,
    pub label: Option<String>,
    pub enabled: bool,
    pub configured_models: usize,
}

#[derive(Clone, Copy, Deserialize, Serialize, ToSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AccountAction {
    Enable,
    Disable,
    Refresh,
    Remove,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ProviderAccountRequest {
    pub flow: FlowAddress,
    pub scope: String,
    pub id: String,
    pub revision: String,
    pub action: AccountAction,
}

#[derive(Deserialize, Serialize, ToSchema)]
pub struct ProviderAccountReceipt {
    pub request: ProviderAccountRequest,
    pub refreshed_models: Option<usize>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct HostProviderAccountRequest {
    pub scope: String,
    pub id: String,
    pub revision: String,
    pub action: AccountAction,
}

#[derive(Deserialize, Serialize, ToSchema)]
pub struct HostProviderAccountReceipt {
    pub request: HostProviderAccountRequest,
    pub refreshed_models: Option<usize>,
}

#[derive(Deserialize, Serialize, ToSchema)]
pub struct ProviderPage {
    pub flow: FlowAddress,
    #[serde(flatten)]
    pub catalog: ProviderCatalog,
}

#[derive(Deserialize, Serialize, ToSchema)]
pub struct ProviderCatalog {
    pub scope: String,
    pub revision: String,
    pub query: String,
    pub offset: usize,
    pub total: usize,
    #[schema(max_items = 48)]
    pub rows: Vec<ProviderRow>,
    pub types: Vec<String>,
    pub presets: Vec<ProviderPreset>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ProviderDraft {
    pub create: bool,
    pub provider_type: String,
    pub enabled: bool,
    /// None keeps the observed key. The empty string explicitly clears it.
    pub api_key: Option<String>,
    pub api_key_env: Option<String>,
    /// None retains the previous endpoint. The empty string uses the host default.
    pub base_url: Option<String>,
    pub api: Option<String>,
    pub reasoning_format: Option<String>,
    pub max_tokens: Option<u32>,
    pub max_tools: Option<usize>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProviderChange {
    Save {
        #[serde(flatten)]
        draft: ProviderDraft,
    },
    Remove,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ProviderProbe {
    pub flow: FlowAddress,
    pub scope: String,
    pub revision: String,
    pub request_id: uuid::Uuid,
    pub name: String,
    pub draft: ProviderDraft,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ProviderEdit {
    pub flow: FlowAddress,
    pub scope: String,
    pub revision: String,
    pub name: String,
    pub change: ProviderChange,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EditHostProviderRequest {
    pub scope: String,
    pub revision: String,
    pub name: String,
    pub change: ProviderChange,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_cache_key: Option<bool>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct HostProviderReceipt {
    pub scope: String,
    pub observed_revision: String,
    pub name: String,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ProviderLoginSource {
    pub flow: FlowAddress,
    pub scope: String,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StartProviderLogin {
    pub source: ProviderLoginSource,
    pub request_id: uuid::Uuid,
    pub name: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ProviderLoginState {
    Waiting { authorization_url: String },
    Exchanging,
    Installed { provider_id: String, models: usize },
    Failed,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ProviderLoginAttempt {
    pub request_id: uuid::Uuid,
    pub name: String,
    pub status: ProviderLoginState,
}

#[derive(Deserialize, Serialize, ToSchema)]
pub struct ProviderLoginReceipt {
    pub source: ProviderLoginSource,
    pub attempt: Option<ProviderLoginAttempt>,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct HostProviderLoginRequest {
    pub scope: String,
    pub request_id: uuid::Uuid,
    pub action: HostProviderLoginAction,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum HostProviderLoginAction {
    Start { name: String },
    Complete { code: String, state: String },
    Status,
    Cancel,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum HostProviderLoginState {
    Unseen,
    Waiting { authorization_url: String },
    Exchanging,
    Installed { provider_id: String, models: usize },
    Failed,
    Cancelled,
}

#[derive(Deserialize, Serialize, ToSchema)]
pub struct HostProviderLoginReceipt {
    pub scope: String,
    pub request_id: uuid::Uuid,
    pub status: HostProviderLoginState,
}
