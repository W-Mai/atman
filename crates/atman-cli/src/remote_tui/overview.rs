//! Project the daemon's bounded resources into the existing terminal Overview.

use std::sync::Arc;

use atman_client::HttpClient;
use atman_proto::{
    composer::{ComposerModelState, FlowComposerRequest},
    flows::{FlowAddress, FlowRequest},
    overview::{OverviewMcpServer, OverviewMcpState, OverviewMcpTransport},
};
use atman_runtime::{
    ContextSnapshot,
    mcp::{McpServerState, McpServerStatus, TransportKind},
};
use atman_tui::RemoteResources;

pub(super) async fn resources(client: &HttpClient, flow: &FlowAddress) -> Option<RemoteResources> {
    let response = client
        .overview_resources(FlowRequest { flow: flow.clone() })
        .await
        .ok()?;
    let mut result = ContextSnapshot::default();
    if let Some(context) = response.context {
        result.model = context.model.map(|model| model.text).unwrap_or_default();
        result.window_tokens = context.window_tokens.unwrap_or_default();
        result.window_budget = context.window_budget.unwrap_or_default();
        result.tokens_in = context.tokens_in;
        result.tokens_out = context.tokens_out;
        result.cache_read = context.cache_read;
        result.cache_write = context.cache_write;
        result.last_ttft_ms = context.last_ttft_ms.unwrap_or_default();
        result.last_tokens_per_sec = context.last_tokens_per_sec.unwrap_or_default();
        result.memory_recent_count = context.memory_recent_count;
    }
    let mcp_counts = response.mcp.as_ref().map(|mcp| (mcp.connected, mcp.total));
    if let Some(mcp) = response.mcp {
        result.mcp_servers = mcp.servers.into_iter().map(server_status).collect();
    }
    let composer = client
        .composer(FlowComposerRequest {
            flow: flow.clone(),
            model: None,
            reasoning: None,
            catalog_query: Some(String::new()),
        })
        .await
        .ok();
    if let Some(ComposerModelState::Ready {
        model,
        provider,
        context_budget,
        ..
    }) = composer.as_ref().map(|composer| &composer.model)
    {
        result.model = model.clone();
        result.provider = provider.clone();
        if result.window_budget == 0 {
            result.window_budget = context_budget.unwrap_or_default();
        }
    }
    Some(RemoteResources {
        context: result,
        mcp_counts,
        composer: composer.map(Arc::new),
    })
}

pub(super) fn server_status(server: OverviewMcpServer) -> McpServerStatus {
    let transport = match server.transport {
        OverviewMcpTransport::Stdio => TransportKind::Stdio,
        OverviewMcpTransport::Http => TransportKind::Http,
        OverviewMcpTransport::Sse => TransportKind::Sse,
    };
    let state = match server.state {
        OverviewMcpState::Disabled => McpServerState::Disabled,
        OverviewMcpState::Pending => McpServerState::Pending,
        OverviewMcpState::Connecting => McpServerState::Connecting,
        OverviewMcpState::Connected => McpServerState::Connected {
            tool_count: server.tool_count.unwrap_or_default(),
            tools: Vec::new(),
        },
        OverviewMcpState::Error => McpServerState::Error {
            message: server
                .message
                .map(|m| m.text)
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| "Host connection error".into()),
        },
        OverviewMcpState::Disconnected => McpServerState::Disconnected {
            message: server
                .message
                .map(|m| m.text)
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| "Host server disconnected".into()),
        },
        OverviewMcpState::Timeout => McpServerState::Timeout {
            message: server
                .message
                .map(|m| m.text)
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| "Host connection timed out".into()),
        },
    };
    McpServerStatus {
        name: server.name.text,
        transport,
        state,
    }
}
