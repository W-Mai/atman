use super::*;
use atman_proto::{mcp_browser::*, overview::OverviewMcpTransport};
use atman_runtime::{
    config_hub::{ConfigError, McpConfigEntry},
    mcp::{McpServerConfig, TransportKind},
    tool::Tier,
};

pub(super) async fn page(service: &SessionService, request: McpConfigQuery) -> Result<Value> {
    let (hub, scope, _) = config_scope(service, &request.flow).await?;
    let catalog = read_catalog(hub, scope, request.query, request.offset).await?;
    Ok(serde_json::to_value(McpConfigPage {
        flow: request.flow,
        catalog,
    })?)
}

pub(super) async fn read_catalog(
    hub: atman_runtime::config_hub::ConfigHub,
    scope: String,
    query: String,
    offset: usize,
) -> Result<McpConfigCatalog> {
    let entries = tokio::task::spawn_blocking(move || hub.mcp_entries()).await??;
    let search = query.trim().to_lowercase();
    let mut matching = entries
        .into_iter()
        .filter(|e| e.config.name.to_lowercase().contains(&search));
    let prefix = matching.by_ref().take(offset).count();
    let rows: Vec<_> = matching.by_ref().take(48).map(row).collect();
    let total = prefix + rows.len() + matching.count();
    Ok(McpConfigCatalog {
        scope,
        rows,
        total,
        offset,
        query,
    })
}

fn row(entry: McpConfigEntry) -> McpConfigRow {
    let c = entry.config;
    let destination = if c.transport == TransportKind::Stdio {
        Path::new(&c.command)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .into()
    } else {
        c.url
            .as_deref()
            .and_then(|s| reqwest::Url::parse(s).ok())
            .map(|u| u.origin().ascii_serialization())
            .unwrap_or_default()
    };
    McpConfigRow {
        name: c.name,
        revision: entry.revision,
        transport: match c.transport {
            TransportKind::Stdio => OverviewMcpTransport::Stdio,
            TransportKind::Http => OverviewMcpTransport::Http,
            TransportKind::Sse => OverviewMcpTransport::Sse,
        },
        destination,
        arg_count: c.args.len(),
        env_count: c.env.len(),
        header_count: c.headers.len(),
        has_token: c.auth_token.is_some(),
        tier: c.tier as u8,
        timeout_ms: c.timeout_ms,
        disabled: c.disabled,
        json: entry.json,
        toml: entry.toml,
    }
}

pub(super) async fn edit(service: &SessionService, request: McpConfigEdit) -> Result<Value> {
    let (hub, scope, _) = config_scope(service, &request.flow).await?;
    anyhow::ensure!(scope == request.scope, "Configuration source changed");
    let original = request.original;
    let name = apply_edit(
        hub,
        original.clone(),
        request.expected_revision,
        request.change,
    )
    .await?;
    Ok(serde_json::to_value(McpConfigReceipt {
        flow: request.flow,
        scope,
        original,
        name,
    })?)
}

pub(super) async fn apply_edit(
    hub: atman_runtime::config_hub::ConfigHub,
    key: String,
    expected_revision: Option<String>,
    edit: McpConfigChange,
) -> Result<Option<String>> {
    Ok(tokio::task::spawn_blocking(move || {
        hub.change_mcp(&key, |entry| {
            if entry.map(|e| &e.revision) != expected_revision.as_ref() {
                return Err(ConfigError::Invalid(
                    "MCP registration changed. Reload its settings.".into(),
                ));
            }
            let changed = change(entry, &key, edit)?;
            let name = changed.as_ref().map(|c| c.name.clone());
            Ok((changed, name))
        })
    })
    .await??)
}

pub(super) async fn test(service: &SessionService, request: McpConfigTest) -> Result<Value> {
    use atman_runtime::mcp::{McpClient, McpError};
    let (hub, scope, worker) = config_scope(service, &request.flow).await?;
    anyhow::ensure!(scope == request.scope, "Configuration source changed");
    let cwd = worker
        .project()
        .await?
        .map_or_else(|| hub.config_dir().to_owned(), |p| p.root().to_owned());
    let entries = tokio::task::spawn_blocking(move || hub.mcp_entries()).await??;
    let entry = entries
        .into_iter()
        .find(|e| e.config.name == request.name && e.revision == request.revision)
        .context("MCP registration changed. Reload its settings.")?;
    let client = McpClient::connect_config_in(&entry.config, Some(&cwd))
        .await
        .map_err(|e| match e {
            McpError::Io(_) => anyhow::anyhow!("Could not establish the MCP connection"),
            McpError::Protocol(_) => {
                anyhow::anyhow!("MCP initialization did not return a valid response")
            }
            McpError::ServerError { code, .. } => {
                anyhow::anyhow!("MCP server returned error {code}")
            }
            McpError::Disconnected => anyhow::anyhow!("MCP server disconnected"),
            McpError::Timeout { timeout_ms, .. } => {
                anyhow::anyhow!("MCP connection timed out after {timeout_ms} ms")
            }
        })?;
    let tools = client.tool_snapshot().tools.len();
    Ok(serde_json::to_value(McpTestReceipt {
        flow: request.flow,
        scope,
        name: request.name,
        revision: request.revision,
        tools,
    })?)
}

fn change(
    entry: Option<&McpConfigEntry>,
    original: &str,
    change: McpConfigChange,
) -> Result<Option<McpServerConfig>, ConfigError> {
    let invalid = |message: &str| ConfigError::Invalid(message.into());
    let existing = entry.map(|e| &e.config);
    match change {
        McpConfigChange::SetEnabled { enabled } => {
            let mut c = existing
                .cloned()
                .ok_or_else(|| invalid("MCP registration not found"))?;
            c.disabled = !enabled;
            Ok(Some(c))
        }
        McpConfigChange::Remove => {
            existing.ok_or_else(|| invalid("MCP registration not found"))?;
            Ok(None)
        }
        McpConfigChange::Save {
            name,
            tier,
            timeout_ms,
            disabled,
            destination,
            keep_credentials,
            env,
            headers,
            token,
        } => {
            if name.trim().is_empty()
                || name != name.trim()
                || name.len() > 1024
                || name.chars().any(char::is_control)
                || (existing.is_none() && (name != original || destination.is_none()))
                || timeout_ms == 0
            {
                return Err(invalid(
                    "A name, connection and positive timeout are required",
                ));
            }
            let mut c = existing
                .cloned()
                .unwrap_or_else(|| McpServerConfig::stdio("", "", vec![], Tier::Three, 30_000));
            c.name = name;
            c.disabled = disabled;
            c.timeout_ms = timeout_ms;
            c.tier = match tier {
                0 => Tier::Zero,
                1 => Tier::One,
                2 => Tier::Two,
                3 => Tier::Three,
                4 => Tier::Four,
                _ => return Err(invalid("Invalid approval tier")),
            };
            if let Some(target) = destination {
                if !keep_credentials {
                    c.env.clear();
                    c.headers.clear();
                    c.auth_token = None;
                }
                c.args.clear();
                c.command.clear();
                c.url = None;
                match target {
                    McpDestination::Stdio { command, args } => {
                        if command.trim().is_empty()
                            || command.contains('\0')
                            || args.iter().any(|a| a.contains('\0'))
                        {
                            return Err(invalid("Enter a valid executable and arguments"));
                        }
                        c.transport = TransportKind::Stdio;
                        c.command = command;
                        c.args = args;
                    }
                    target => {
                        let (kind, url) = match target {
                            McpDestination::Http { url } => (TransportKind::Http, url),
                            McpDestination::Sse { url } => (TransportKind::Sse, url),
                            McpDestination::Stdio { .. } => unreachable!(),
                        };
                        if !reqwest::Url::parse(&url).is_ok_and(|u| {
                            matches!(u.scheme(), "http" | "https") && u.host().is_some()
                        }) {
                            return Err(invalid("Enter an HTTP or HTTPS URL"));
                        }
                        c.transport = kind;
                        c.url = Some(url);
                    }
                }
            }
            if let Some(values) = env {
                if values
                    .iter()
                    .any(|(k, v)| k.is_empty() || k.contains(['=', '\0']) || v.contains('\0'))
                {
                    return Err(invalid("Invalid environment entry"));
                }
                c.env = values.into_iter().collect();
            }
            if let Some(values) = headers {
                if values.iter().any(|(k, v)| {
                    reqwest::header::HeaderName::from_bytes(k.as_bytes()).is_err()
                        || reqwest::header::HeaderValue::from_str(v).is_err()
                }) {
                    return Err(invalid("Invalid HTTP header"));
                }
                c.headers = values.into_iter().collect();
            }
            if let Some(token) = token {
                if token.contains(['\r', '\n', '\0']) {
                    return Err(invalid("Invalid bearer token"));
                }
                c.auth_token = (!token.is_empty()).then_some(token);
            }
            Ok(Some(c))
        }
    }
}
