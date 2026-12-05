//! Local operator inspection of servers bound to the selected Flow's executor.
use crate::{flows::FlowAddress, overview::OverviewMcpServer};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum McpListing {
    Tools,
    Resources,
    Prompts,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum McpBrowseTarget {
    Servers,
    Entries { server: String, listing: McpListing },
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BrowseMcpRequest {
    pub flow: FlowAddress,
    pub target: McpBrowseTarget,
    pub offset: usize,
    pub query: String,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct McpCatalogEntry {
    pub name: String,
    pub description: String,
    pub detail: String,
    /// A tool's input schema reduced to a parameter table: types, descriptions, allowed values,
    /// bounds and `required`, masked, at most 4 KiB. No defaults, examples or other keywords.
    /// Absent for anything but a tool, and for a schema that is missing, too big or too deep.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Object)]
    pub input_schema: Option<serde_json::Value>,
    /// The server's own hint that the tool only reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only: Option<bool>,
    /// The server's own hint that the tool can destroy data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destructive: Option<bool>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum McpBrowseRows {
    Servers { servers: Vec<OverviewMcpServer> },
    Entries { entries: Vec<McpCatalogEntry> },
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct McpBrowsePage {
    pub flow: FlowAddress,
    pub target: McpBrowseTarget,
    pub offset: usize,
    pub query: String,
    pub total: usize,
    pub rows: McpBrowseRows,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct McpReloadReceipt {
    pub flow: FlowAddress,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct McpConfigQuery {
    pub flow: FlowAddress,
    pub query: String,
    pub offset: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct McpConfigRow {
    pub name: String,
    pub revision: String,
    pub transport: crate::overview::OverviewMcpTransport,
    /// Executable name or URL origin. Arguments, credentials and full URLs stay on the host.
    pub destination: String,
    pub arg_count: usize,
    pub env_count: usize,
    pub header_count: usize,
    pub has_token: bool,
    pub tier: u8,
    pub timeout_ms: u64,
    pub disabled: bool,
    pub json: bool,
    pub toml: bool,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct McpConfigPage {
    pub flow: FlowAddress,
    #[serde(flatten)]
    pub catalog: McpConfigCatalog,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct McpConfigCatalog {
    pub scope: String,
    pub query: String,
    pub offset: usize,
    pub total: usize,
    #[schema(max_items = 48)]
    pub rows: Vec<McpConfigRow>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum McpDestination {
    Stdio { command: String, args: Vec<String> },
    Http { url: String },
    Sse { url: String },
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum McpConfigChange {
    Save {
        name: String,
        tier: u8,
        timeout_ms: u64,
        disabled: bool,
        destination: Option<McpDestination>,
        keep_credentials: bool,
        env: Option<std::collections::BTreeMap<String, String>>,
        headers: Option<std::collections::BTreeMap<String, String>>,
        token: Option<String>,
    },
    SetEnabled {
        enabled: bool,
    },
    Remove,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct McpConfigEdit {
    pub flow: FlowAddress,
    pub scope: String,
    pub original: String,
    pub expected_revision: Option<String>,
    pub change: McpConfigChange,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EditHostMcpRequest {
    pub scope: String,
    pub original: String,
    pub expected_revision: Option<String>,
    pub change: McpConfigChange,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct HostMcpReceipt {
    pub scope: String,
    pub original: String,
    pub name: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct McpConfigReceipt {
    pub flow: FlowAddress,
    pub scope: String,
    pub original: String,
    pub name: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct McpConfigTest {
    pub flow: FlowAddress,
    pub scope: String,
    pub name: String,
    pub revision: String,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct McpTestReceipt {
    pub flow: FlowAddress,
    pub scope: String,
    pub name: String,
    pub revision: String,
    pub tools: usize,
}
