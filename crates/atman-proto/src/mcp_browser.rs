//! Local operator inspection of servers bound to the selected Flow's executor.
use crate::{flows::FlowAddress, overview::OverviewMcpServer};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum McpListing {
    Tools,
    Resources,
    Prompts,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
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
