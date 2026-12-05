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

/// One row of a catalog page. A tool also carries its parameter table and the server's hints; the
/// schema is the server's text, so it goes through `tool_schema_view` and never as published.
fn catalog_entry(
    name: &str,
    description: &str,
    detail: &str,
    tool: Option<&atman_runtime::mcp::McpToolSchema>,
    redactor: &atman_runtime::redact::Redactor,
) -> McpCatalogEntry {
    // The server decides these words too: cleaned, masked and cut like the parameter text.
    let show =
        |text: &str, max: usize| atman_runtime::presentation::masked_line(text, max, redactor).0;
    let hints = tool.and_then(|tool| tool.annotations.as_ref());
    McpCatalogEntry {
        name: show(name, 512),
        description: show(description, 1024),
        detail: show(detail, 512),
        input_schema: tool
            .and_then(|tool| tool.input_schema.as_ref())
            .and_then(|schema| atman_runtime::presentation::tool_schema_view(schema, redactor)),
        read_only: hints.and_then(|hints| hints.read_only_hint),
        destructive: hints.and_then(|hints| hints.destructive_hint),
    }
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
            let mut add =
                |name: &str,
                 description: Option<&str>,
                 detail: &str,
                 tool: Option<&atman_runtime::mcp::McpToolSchema>| {
                    let desc = description.unwrap_or_default();
                    if (matches(name) || matches(desc) || matches(detail)) && admitted() {
                        // Only the page's own rows are reduced, so the work is bounded by the page.
                        entries.push(catalog_entry(name, desc, detail, tool, &redactor));
                    }
                };
            match listing {
                McpListing::Tools => {
                    for tool in mcp.server_tools(server)?.tools.iter() {
                        add(&tool.name, tool.description.as_deref(), "", Some(tool));
                    }
                }
                McpListing::Resources => {
                    for item in mcp.server_resources(server).await? {
                        add(&item.name, item.description.as_deref(), &item.uri, None);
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
                        add(&item.name, item.description.as_deref(), &args, None);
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

#[cfg(test)]
mod tests {
    use super::*;
    use atman_runtime::mcp::{McpToolAnnotations, McpToolSchema};

    fn tool(schema: Option<Value>, hints: Option<McpToolAnnotations>) -> McpToolSchema {
        McpToolSchema {
            name: "query".into(),
            description: Some("Run a query".into()),
            input_schema: schema,
            annotations: hints,
        }
    }

    #[test]
    fn a_tool_row_carries_a_masked_parameter_table_and_the_servers_hints() {
        let redactor = atman_runtime::redact::Redactor::builtin();
        let schema = serde_json::json!({
            "type": "object",
            "required": ["sql"],
            "properties": {
                "sql": {"type": "string", "description": "Use DB_PASS=hunter2222 to connect", "default": "sk-abcdefghijklmnop1234567890"},
            },
        });
        let hints = McpToolAnnotations {
            read_only_hint: Some(true),
            destructive_hint: Some(false),
        };
        let row = catalog_entry(
            "query",
            "Run a query",
            "",
            Some(&tool(Some(schema), Some(hints))),
            &redactor,
        );
        let wire = serde_json::to_value(&row).unwrap();
        assert_eq!(
            wire["input_schema"],
            serde_json::json!({
                "type": "object",
                "required": ["sql"],
                "properties": {"sql": {"type": "string", "description": "Use DB_PASS=•••••••• to connect"}},
            })
        );
        assert_eq!(
            (wire["read_only"].as_bool(), wire["destructive"].as_bool()),
            (Some(true), Some(false))
        );
        assert!(
            !wire.to_string().contains("hunter2222")
                && !wire.to_string().contains("abcdefghijklmnop")
        );
        // The row's own name, description and detail are masked like the table beside them.
        let row = catalog_entry(
            "run API_KEY=hunter2222",
            "Needs --password 'a b hunter2222' or sk-abcdefghijklmnop1234567890",
            "https://bob:hunter2222@h.test/x?access_token=hunter2222",
            None,
            &redactor,
        );
        let wire = serde_json::to_string(&row).unwrap();
        assert!(
            !wire.contains("hunter2222") && !wire.contains("abcdefghijklmnop"),
            "{wire}"
        );
        assert_eq!(row.detail, "https://h.test/x?access_token=••••••••");
        // A resource, or a tool without a schema or hints, has none of the three fields at all.
        for row in [
            catalog_entry("r", "", "file:///a", None, &redactor),
            catalog_entry("t", "", "", Some(&tool(None, None)), &redactor),
        ] {
            let wire = serde_json::to_value(row).unwrap();
            for field in ["input_schema", "read_only", "destructive"] {
                assert!(wire.get(field).is_none(), "{field}");
            }
        }
        // A schema that is too big is left out; the row stays.
        let huge = serde_json::json!({"properties": (0..48).map(|i| (format!("p{i}"), serde_json::json!({"description": "w ".repeat(300)}))).collect::<serde_json::Map<_, _>>()});
        let row = catalog_entry("big", "", "", Some(&tool(Some(huge), None)), &redactor);
        assert!(row.input_schema.is_none() && row.name == "big");
    }
}
