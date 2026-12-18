//! Symmetric cross-Host client, `hosts.toml` storage, handle/argument parsing, and remote reply
//! watcher.
//!
//! Any Atman Host (local TUI, local daemon, or remote server daemon) uses this module to register
//! peer Hosts in `hosts.toml` and talk to peer Daemons over SSH tunnels or HTTP(S) using the real
//! `atman-proto` JSON-RPC 2.0 wire contracts.

mod client;
mod config;
mod handle;
pub mod mesh_watch;
mod reply_watch;
mod wire;

use crate::{
    error::RuntimeError,
    flow_store::access::{AccessTarget, FlowAction},
    tool::ToolCtx,
};

pub(crate) use client::{DEFAULT_CONVERSATION_MAX_PAGES, is_transport_error};
pub use client::{
    RemoteFlowEntry, RemoteFlowOutput, RemoteFlowPage, RemoteFlowStatus, RemoteHistoryHit,
    RemoteHistoryScope, RemoteHistorySearchResult, RemoteHostClient, RemoteHostProbe,
    RemoteInterjectReceipt, RemoteOpenedSession, RemoteSessionEntry, RemoteSessionPage,
    RemoteTerminalScreenSnapshot, RemoteTerminalTaskSummary,
};
pub use config::{
    ConfiguredHostEntry, default_hosts_path, is_valid_host_alias, load_host_entry_at,
    resolve_hosts_path, save_host_entry_at, validate_host_entry,
};
pub use handle::{
    ParsedRemoteWatchHandle, RemoteWatchTargetSpec, parse_remote_handle, parse_remote_watch_handle,
};
pub(crate) use handle::{
    derive_deterministic_uuid, parse_delivery_mode, parse_request_id, remote_host_arg,
};
pub use mesh_watch::{
    MeshFlowWatchEvent, MeshWatchTarget, MeshWatcherStatus, PersistedMeshWatcher,
    RegisterMeshWatcherArgs, cancel_remote_mesh_watcher, cancel_remote_mesh_watcher_async,
    list_remote_mesh_watchers, list_remote_mesh_watchers_async, register_remote_mesh_watcher,
    register_remote_mesh_watcher_async, remote_mesh_watcher_change_signal,
};
pub(crate) use mesh_watch::{
    has_active_remote_mesh_watchers, normalize_terminal_lines,
    resume_persisted_remote_mesh_watchers,
};
pub(crate) use reply_watch::{
    has_active_remote_reply_watchers, resume_persisted_remote_reply_watchers,
    spawn_remote_reply_watcher,
};

pub(crate) fn has_active_remote_watchers(
    session_dir: &std::path::Path,
    instance_id: uuid::Uuid,
) -> bool {
    has_active_remote_mesh_watchers(session_dir, instance_id)
        || has_active_remote_reply_watchers(session_dir, instance_id)
}
pub use wire::PublishedOutputItem;

/// Unified entry point for every remote-capable tool: enforces `AccessTarget::RemoteHost(host)`
/// for all `required_actions`, loads the entry from `hosts.toml` on a blocking thread, and
/// establishes a connected `RemoteHostClient`.
pub(crate) async fn connect_authorized(
    ctx: &ToolCtx,
    host: &str,
    required_actions: &[FlowAction],
    tool_name: &str,
) -> Result<(ConfiguredHostEntry, RemoteHostClient), RuntimeError> {
    let failed = |msg: String| RuntimeError::ToolFailed(format!("{tool_name}: {msg}"));
    if let Ok(Some(client)) = ctx.instance_client() {
        let target = AccessTarget::RemoteHost(host.to_owned());
        for &action in required_actions {
            if !client.allows_scope(&target, action) {
                return Err(failed(format!(
                    "permission denied: remote host `{host}` access ({action:?}) is not authorized"
                )));
            }
        }
    }
    let hosts_path = resolve_hosts_path(ctx.remote_hosts_path.as_deref())
        .map_err(|e| failed(format!("{e:#}")))?;
    let alias = host.to_owned();
    let entry = tokio::task::spawn_blocking(move || load_host_entry_at(&hosts_path, &alias))
        .await
        .map_err(|e| failed(e.to_string()))?
        .map_err(|e| failed(format!("{e:#}")))?;
    let remote = RemoteHostClient::connect(&entry)
        .await
        .map_err(|e| failed(format!("{e:#}")))?;
    Ok((entry, remote))
}
