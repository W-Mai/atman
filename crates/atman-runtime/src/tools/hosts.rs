//! Host inventory and registration tools (`host.list`, `host.add`).
//!
//! `host.list` is read-only (Tier 0) and exposes configured Atman remote Hosts (`hosts.toml`)
//! alongside concrete `~/.ssh/config` servers (never reading keys or secrets).
//! `host.add` registers a remote Host into `hosts.toml` behind a mandatory `RiskKind::CrossHost`
//! user approval gate (asks once even under `eager / allow`), then optionally tests connectivity.

use crate::error::RuntimeError;
use crate::remote_host::{
    ConfiguredHostEntry, RemoteHostClient, resolve_hosts_path, save_host_entry_at,
    validate_host_entry,
};
use crate::ssh_config;
use crate::tool::{ApprovalLevel, BoxFut, Tier, Tool, ToolArgs, ToolCtx, ToolResult};
use crate::trust::RiskKind;
use crate::value::{Value, ValueJson};

pub struct HostList;

impl Tool for HostList {
    fn name(&self) -> &str {
        "host.list"
    }

    fn tier(&self) -> Tier {
        Tier::Zero
    }

    fn description(&self) -> Option<&str> {
        Some(
            "List known remote servers and hosts: configured Atman remote Hosts from hosts.toml \
             and concrete SSH host aliases scanned from ~/.ssh/config (alias, hostname, user, port, \
             proxy_jump, and whether already registered in Atman; never reads keys or secrets). \
             Use whenever the user asks about remote servers, SSH hosts, or available machines.",
        )
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "filter": {
                    "type": "string",
                    "description": "Optional case-insensitive substring filter matching alias, hostname, user, endpoint, or proxy_jump."
                }
            }
        })
    }

    fn call<'a>(&'a self, args: ToolArgs, ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
        Box::pin(async move {
            let filter = match args.named("filter") {
                Some(Value::Str(s)) => Some(s.clone()),
                _ => None,
            };
            let override_path = ctx.remote_hosts_path.clone();
            let inventory = tokio::task::spawn_blocking(move || {
                if let Some(path) = override_path {
                    let configured = ssh_config::load_configured_hosts_from(&path);
                    let ssh_hosts = ssh_config::scan_default_ssh_config();
                    ssh_config::build_inventory(configured, ssh_hosts, filter.as_deref())
                } else {
                    ssh_config::load_remote_host_inventory(filter.as_deref())
                }
            })
            .await
            .map_err(|error| RuntimeError::ToolFailed(error.to_string()))?;

            let payload = serde_json::json!({
                "configured_hosts": inventory.configured_hosts,
                "ssh_config_hosts": inventory.ssh_config_hosts,
                "summary": {
                    "configured_count": inventory.configured_hosts.len(),
                    "ssh_config_count": inventory.ssh_config_hosts.len(),
                }
            });
            Ok(Value::from_json(payload))
        })
    }
}

pub struct HostAdd;

fn parse_host_add_entry(
    args: &ToolArgs,
) -> Result<(ConfiguredHostEntry, Option<String>), RuntimeError> {
    let ssh_alias = args.named("ssh_alias").and_then(|v| match v {
        Value::Str(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        _ => None,
    });
    let explicit_endpoint = args.named("endpoint").and_then(|v| match v {
        Value::Str(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        _ => None,
    });
    let explicit_alias = args.named("alias").and_then(|v| match v {
        Value::Str(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        _ => None,
    });

    let (alias, endpoint, ssh_detail) = match (ssh_alias, explicit_endpoint) {
        (Some(ssh_name), None) => {
            let scanned = ssh_config::scan_default_ssh_config();
            let found = scanned.into_iter().find(|h| h.alias == ssh_name);
            let detail = found.as_ref().map(|h| h.display_target());
            let endpoint = format!("ssh://{ssh_name}");
            let alias = match explicit_alias {
                Some(a) => a,
                None => ssh_config::suggest_host_alias(&ssh_name).ok_or_else(|| {
                    RuntimeError::ToolFailed(format!(
                        "host.add: cannot derive valid hosts.toml alias from ssh_alias `{ssh_name}`; pass `alias` explicitly"
                    ))
                })?,
            };
            (alias, endpoint, detail)
        }
        (None, Some(ep)) => {
            let alias = match explicit_alias {
                Some(a) => a,
                None => {
                    if let Ok(parsed) = crate::ssh_tunnel::SshEndpoint::parse(&ep) {
                        ssh_config::suggest_host_alias(&parsed.host).ok_or_else(|| {
                            RuntimeError::ToolFailed(
                                "host.add: pass `alias` explicitly for this endpoint".into(),
                            )
                        })?
                    } else {
                        return Err(RuntimeError::ToolFailed(
                            "host.add: `alias` is required when registering an HTTP/HTTPS endpoint"
                                .into(),
                        ));
                    }
                }
            };
            (alias, ep, None)
        }
        (Some(ssh_name), Some(ep)) => {
            let alias = explicit_alias
                .or_else(|| ssh_config::suggest_host_alias(&ssh_name))
                .ok_or_else(|| {
                    RuntimeError::ToolFailed("host.add: invalid or missing `alias`".into())
                })?;
            (alias, ep, None)
        }
        (None, None) => {
            return Err(RuntimeError::ToolFailed(
                "host.add: provide either `ssh_alias` (from ~/.ssh/config) or `endpoint` (ssh://... or https://...)"
                    .into(),
            ));
        }
    };

    let token_env = args
        .named("token_env")
        .and_then(|v| match v {
            Value::Str(s) => Some(s.trim().to_owned()),
            _ => None,
        })
        .unwrap_or_default();
    let remote_port = match args.named("remote_port") {
        Some(Value::Int(p)) if *p > 0 && *p <= i64::from(u16::MAX) => Some(*p as u16),
        Some(Value::Int(_)) => {
            return Err(RuntimeError::ToolFailed(
                "host.add: remote_port must be 1..=65535".into(),
            ));
        }
        _ => None,
    };
    let auto_start = match args.named("auto_start") {
        Some(Value::Bool(b)) => Some(*b),
        _ => None,
    };
    let remote_atman = args.named("remote_atman").and_then(|v| match v {
        Value::Str(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        _ => None,
    });
    let ca_cert = args.named("ca_cert").and_then(|v| match v {
        Value::Str(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        _ => None,
    });
    let no_proxy = match args.named("no_proxy") {
        Some(Value::Bool(b)) => Some(*b),
        _ => None,
    };

    let entry = ConfiguredHostEntry {
        alias,
        endpoint,
        token_env,
        ca_cert,
        no_proxy,
        remote_port,
        auto_start,
        remote_atman,
    };
    validate_host_entry(&entry)
        .map_err(|e| RuntimeError::ToolFailed(format!("host.add: {e:#}")))?;
    Ok((entry, ssh_detail))
}

impl Tool for HostAdd {
    fn name(&self) -> &str {
        "host.add"
    }

    fn tier(&self) -> Tier {
        Tier::Two
    }

    fn approval_level(&self, _args: &ToolArgs, _ctx: &ToolCtx) -> ApprovalLevel {
        ApprovalLevel::Approve
    }

    fn description(&self) -> Option<&str> {
        Some(
            "Register a remote Atman Host in hosts.toml (e.g. importing an SSH server from \
             ~/.ssh/config via `ssh_alias`, or adding an explicit `ssh://` / `https://` endpoint) \
             so TUI, Web UI, and cross-Host `flow.*` tools can connect to it. Always prompts the \
             user once for CrossHost approval before writing hosts.toml.",
        )
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "ssh_alias": {
                    "type": "string",
                    "description": "Concrete Host alias from ~/.ssh/config (auto-fills endpoint as ssh://<ssh_alias> and suggests a clean hosts.toml alias)."
                },
                "alias": {
                    "type": "string",
                    "description": "Alias in hosts.toml (1-64 ASCII letters, digits, '-' or '_'; not 'local'). Optional when ssh_alias or ssh:// endpoint is given."
                },
                "endpoint": {
                    "type": "string",
                    "description": "Remote endpoint URI (`ssh://[user@]host[:port][/remote_port]`, `https://...`, or loopback `http://...`)."
                },
                "token_env": {
                    "type": "string",
                    "description": "Optional environment variable name holding the bearer token (optional for ssh:// auto-token; required for non-loopback https://)."
                },
                "remote_port": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 65535,
                    "description": "Optional remote Atman daemon loopback port for ssh:// hosts (default 65099)."
                },
                "auto_start": {
                    "type": "boolean",
                    "description": "Whether SSH tunnel bootstrap should auto-start the remote atman daemon if stopped (default true)."
                },
                "remote_atman": {
                    "type": "string",
                    "description": "Optional path to the `atman` binary on the remote machine."
                },
                "overwrite": {
                    "type": "boolean",
                    "default": false,
                    "description": "Set true to update an existing alias in hosts.toml."
                },
                "test_connection": {
                    "type": "boolean",
                    "default": true,
                    "description": "Probe the remote daemon after saving to verify reachability."
                }
            }
        })
    }

    fn preview_call<'a>(
        &'a self,
        args: &'a ToolArgs,
        _ctx: &'a ToolCtx,
    ) -> BoxFut<'a, Option<String>> {
        Box::pin(async move {
            let Ok((entry, detail)) = parse_host_add_entry(args) else {
                return None;
            };
            let mut line = format!("Add host `{}` → {}", entry.alias, entry.endpoint);
            if let Some(target) = detail {
                line.push_str(&format!(" ({target})"));
            }
            if let Some(port) = entry.remote_port {
                line.push_str(&format!(" · remote port {port}"));
            }
            Some(line)
        })
    }

    fn invocation_provenance(
        &self,
        _args: &ToolArgs,
        ctx: &ToolCtx,
    ) -> Result<crate::permission::ResourceProvenance, RuntimeError> {
        Ok(crate::permission::ResourceProvenance::for_ctx(ctx).with_risk(RiskKind::CrossHost))
    }

    fn call<'a>(&'a self, args: ToolArgs, ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
        Box::pin(async move {
            let (entry, ssh_detail) = parse_host_add_entry(&args)?;
            let overwrite = matches!(args.named("overwrite"), Some(Value::Bool(true)));
            let test_connection =
                !matches!(args.named("test_connection"), Some(Value::Bool(false)));
            let hosts_path = resolve_hosts_path(ctx.remote_hosts_path.as_deref())
                .map_err(|e| RuntimeError::ToolFailed(format!("host.add: {e:#}")))?;

            let entry_for_save = entry.clone();
            let path_for_save = hosts_path.clone();
            let (saved, created) = tokio::task::spawn_blocking(move || {
                save_host_entry_at(&path_for_save, entry_for_save, overwrite)
            })
            .await
            .map_err(|e| RuntimeError::ToolFailed(format!("host.add: {e}")))?
            .map_err(|e| RuntimeError::ToolFailed(format!("host.add: {e:#}")))?;

            let probe = if test_connection {
                match RemoteHostClient::connect(&saved).await {
                    Ok(client) => Some(client.probe().await),
                    Err(err) => Some(crate::remote_host::RemoteHostProbe {
                        ok: false,
                        latency_ms: 0,
                        version: None,
                        protocol_revision: None,
                        sessions: None,
                        error: Some(format!("{err:#}")),
                    }),
                }
            } else {
                None
            };

            Ok(Value::from_json(serde_json::json!({
                "alias": saved.alias,
                "endpoint": saved.endpoint,
                "ssh_target": ssh_detail,
                "created": created,
                "hosts_path": hosts_path.display().to_string(),
                "probe": probe,
            })))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn host_list_returns_structured_inventory_json() {
        let tool = HostList;
        let ctx = ToolCtx::default();
        let value = tool.call(ToolArgs::default(), &ctx).await.unwrap();
        let json = value.to_json().unwrap();
        assert!(json.get("configured_hosts").is_some());
        assert!(json.get("ssh_config_hosts").is_some());
        assert!(json.get("summary").is_some());
    }

    #[tokio::test]
    async fn host_add_writes_hosts_toml_and_reports_cross_host_provenance() {
        let dir = tempfile::tempdir().unwrap();
        let hosts_path = dir.path().join("hosts.toml");
        let mut ctx = ToolCtx::default();
        ctx.remote_hosts_path = Some(hosts_path.clone());

        let tool = HostAdd;
        let args = ToolArgs {
            positional: vec![],
            named: [
                ("alias".into(), Value::Str("gpu-node".into())),
                ("endpoint".into(), Value::Str("ssh://gpu.example".into())),
                ("test_connection".into(), Value::Bool(false)),
            ]
            .into(),
        };
        let prov = tool.invocation_provenance(&args, &ctx).unwrap();
        assert!(prov.risks.contains(&RiskKind::CrossHost));

        let res = tool.call(args, &ctx).await.unwrap().to_json().unwrap();
        assert_eq!(res["alias"], "gpu-node");
        assert_eq!(res["endpoint"], "ssh://gpu.example");
        assert_eq!(res["created"], true);

        // Immediately visible to host.list!
        let list_res = HostList
            .call(ToolArgs::default(), &ctx)
            .await
            .unwrap()
            .to_json()
            .unwrap();
        assert_eq!(list_res["summary"]["configured_count"], 1);
        assert_eq!(list_res["configured_hosts"][0]["alias"], "gpu-node");
    }
}
