//! Read-only tool exposing configured Atman remote Hosts (`hosts.toml`) and scanned `~/.ssh/config` servers.

use crate::ssh_config;
use crate::tool::{BoxFut, Tier, Tool, ToolArgs, ToolCtx, ToolResult};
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

    fn call<'a>(&'a self, args: ToolArgs, _ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
        Box::pin(async move {
            let filter = match args.named("filter") {
                Some(Value::Str(s)) => Some(s.clone()),
                _ => None,
            };
            let inventory = tokio::task::spawn_blocking(move || {
                ssh_config::load_remote_host_inventory(filter.as_deref())
            })
            .await
            .map_err(|error| crate::error::RuntimeError::ToolFailed(error.to_string()))?;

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
}
