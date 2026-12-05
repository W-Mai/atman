use super::*;
use atman_proto::mcp_browser::*;
use atman_runtime::mcp_service::McpService;

async fn bound(
    state: &Arc<DaemonState>,
    service: &SessionService,
    flow: &FlowAddress,
) -> Result<Arc<McpService>> {
    let worker = service.host.flow(&core_address(flow.clone())).await?;
    anyhow::ensure!(
        !worker.is_transient() && !worker.is_stopped(),
        "MCP source is unavailable"
    );
    let project = worker.project().await?;
    let session = service.session(flow.session_id.0)?.snapshot().await?;
    let executor = service
        .executor(
            state,
            &session.catalog.descriptor,
            project.as_ref(),
            execution::launcher_home(state),
        )
        .await?;
    executor
        .tool_ctx
        .mcp_service()
        .cloned()
        .context("No MCP service for this Flow")
}

pub(super) async fn reload(
    state: &Arc<DaemonState>,
    service: &SessionService,
    flow: FlowAddress,
) -> Result<Value> {
    let mcp = bound(state, service, &flow).await?;
    tokio::task::spawn_blocking(move || mcp.reload()).await??;
    Ok(serde_json::to_value(McpReloadReceipt { flow })?)
}

pub(super) async fn browse(
    state: &Arc<DaemonState>,
    service: &SessionService,
    request: BrowseMcpRequest,
) -> Result<Value> {
    let mcp = bound(state, service, &request.flow).await?;
    let query = request.query.trim().to_lowercase();
    let matches = |text: &str| query.is_empty() || text.to_lowercase().contains(&query);
    let mut total = 0;
    let mut admitted = || {
        let at = total;
        total += 1;
        at >= request.offset && at - request.offset < 48
    };
    let redactor = overview::flow_redactor(state, &request.flow);
    let rows = match &request.target {
        McpBrowseTarget::Servers => {
            let watch = mcp.subscribe();
            let servers = watch
                .borrow()
                .iter()
                .filter(|s| matches(&s.name) && admitted())
                .map(|server| overview::mcp_server(server, &redactor, true))
                .collect();
            McpBrowseRows::Servers { servers }
        }
        McpBrowseTarget::Entries { server, listing } => {
            let mut entries = vec![];
            let mut add = |name: &str, description: Option<&str>, detail: &str| {
                let desc = description.unwrap_or_default();
                if (matches(name) || matches(desc) || matches(detail)) && admitted() {
                    let clip = |v: &str, max: usize| v[..floor_char_boundary(v, max)].to_owned();
                    entries.push(McpCatalogEntry {
                        name: clip(name, 512),
                        description: clip(desc, 1024),
                        detail: clip(detail, 512),
                    });
                }
            };
            match listing {
                McpListing::Tools => {
                    for tool in mcp.server_tools(server)?.tools.iter() {
                        add(&tool.name, tool.description.as_deref(), "");
                    }
                }
                McpListing::Resources => {
                    for item in mcp.server_resources(server).await? {
                        add(&item.name, item.description.as_deref(), &item.uri);
                    }
                }
                McpListing::Prompts => {
                    for item in mcp.server_prompts(server).await? {
                        let args = item
                            .arguments
                            .iter()
                            .take(48)
                            .map(|a| {
                                if a.required {
                                    format!("{}*", a.name)
                                } else {
                                    a.name.clone()
                                }
                            })
                            .collect::<Vec<_>>()
                            .join(", ");
                        add(&item.name, item.description.as_deref(), &args);
                    }
                }
            }
            McpBrowseRows::Entries { entries }
        }
    };
    Ok(serde_json::to_value(McpBrowsePage {
        flow: request.flow,
        target: request.target,
        query: request.query,
        offset: request.offset,
        total,
        rows,
    })?)
}
