use anyhow::{Result, bail};
use atman_client::HttpClient;
use atman_proto::{
    flows::{FlowAddress, FlowRequest},
    mcp_browser::{
        BrowseMcpRequest, McpBrowseRows, McpBrowseTarget, McpConfigQuery, McpConfigTest,
    },
};
use atman_tui::mcp_manager::remote::{Command, Page, Reply};

pub(super) async fn run(
    client: &HttpClient,
    flow: &FlowAddress,
    command: Command,
) -> Result<Reply> {
    match command {
        Command::Browse { target, offset } => {
            let response = client
                .browse_mcp(&BrowseMcpRequest {
                    flow: flow.clone(),
                    target,
                    offset,
                    query: String::new(),
                })
                .await?;
            let total = response.total;
            match (response.target, response.rows) {
                (McpBrowseTarget::Servers, McpBrowseRows::Servers { servers }) => {
                    let page = Page {
                        offset,
                        count: servers.len(),
                        total,
                    };
                    let servers = servers
                        .into_iter()
                        .filter(|server| !server.name.truncated)
                        .map(super::overview::server_status)
                        .collect();
                    Ok(Reply::Servers { page, servers })
                }
                (
                    McpBrowseTarget::Entries { server, listing },
                    McpBrowseRows::Entries { entries },
                ) => {
                    let page = Page {
                        offset,
                        count: entries.len(),
                        total,
                    };
                    Ok(Reply::Entries {
                        page,
                        server,
                        listing,
                        entries,
                    })
                }
                _ => bail!("Host returned a different MCP directory"),
            }
        }
        Command::Test { server } => {
            let mut offset = 0;
            let (scope, revision) = loop {
                let catalog = client
                    .mcp_config(&McpConfigQuery {
                        flow: flow.clone(),
                        query: server.clone(),
                        offset,
                    })
                    .await?
                    .catalog;
                offset += catalog.rows.len();
                if let Some(entry) = catalog.rows.into_iter().find(|row| row.name == server) {
                    break (catalog.scope, entry.revision);
                }
                if offset >= catalog.total {
                    bail!("No configured registration for {server}");
                }
            };
            let receipt = client
                .test_mcp(&McpConfigTest {
                    flow: flow.clone(),
                    scope,
                    name: server,
                    revision,
                })
                .await?;
            Ok(Reply::Tested {
                server: receipt.name,
                tools: receipt.tools,
            })
        }
        Command::Reload => {
            client
                .reload_mcp(&FlowRequest { flow: flow.clone() })
                .await?;
            Ok(Reply::Reloaded)
        }
    }
}
