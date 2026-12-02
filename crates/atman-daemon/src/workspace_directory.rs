//! Authenticated reads of the configured folders on the Profile host.

use std::sync::Arc;

use atman_proto::{
    JsonRpcError,
    projects::{
        ListWorkspaceFoldersRequest, ListWorkspaceRootsRequest, OpenWorkspaceRequest,
        WorkspaceFolderResponse, WorkspaceOpenResponse, WorkspaceOpenStatusRequest,
        WorkspaceRootsResponse,
    },
};
use serde_json::Value;

use crate::DaemonState;

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
fn config_dir(
    state: &DaemonState,
) -> Result<std::path::PathBuf, atman_proto::projects::WorkspaceBrowseFailure> {
    let launcher = state.launcher();
    let config = launcher
        .as_ref()
        .and_then(|launcher| launcher.config_dir.as_deref());
    crate::bootstrap::resolve_config_hub(config)
        .map(|hub| hub.config_dir().to_owned())
        .map_err(|_| atman_proto::projects::WorkspaceBrowseFailure::InvalidPolicy)
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub(crate) async fn complete_paths(
    state: &DaemonState,
    base: Option<std::path::PathBuf>,
    prefix: String,
    include_files: bool,
) -> Result<Vec<(String, bool)>, atman_proto::projects::WorkspaceBrowseFailure> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let result = reader(state)?
        .path_completions(base, prefix, include_files)
        .await;
    #[cfg(windows)]
    let result = atman_runtime::project_catalog::workspace_windows::path_completions(
        config_dir(state)?,
        state.data_dir().to_owned(),
        base,
        prefix,
        include_files,
    )
    .await;
    result.map_err(failure)
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
fn failure(error: BrowseError) -> atman_proto::projects::WorkspaceBrowseFailure {
    use atman_proto::projects::WorkspaceBrowseFailure;

    match error {
        BrowseError::Busy => WorkspaceBrowseFailure::Busy,
        BrowseError::InvalidPolicy => WorkspaceBrowseFailure::InvalidPolicy,
        BrowseError::UnknownRoot => WorkspaceBrowseFailure::UnknownRoot,
        BrowseError::Unavailable | BrowseError::ReadOnlyRoot => {
            WorkspaceBrowseFailure::DirectoryUnavailable
        }
        BrowseError::Changed => WorkspaceBrowseFailure::DirectoryChanged,
        BrowseError::TooLarge => WorkspaceBrowseFailure::DirectoryTooLarge,
        BrowseError::Unsupported => WorkspaceBrowseFailure::Unsupported,
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
use atman_runtime::project_catalog::workspace::BrowseError;
#[cfg(windows)]
use atman_runtime::project_catalog::workspace_windows::BrowseError;

pub(crate) fn parse_roots(params: Value) -> Result<ListWorkspaceRootsRequest, JsonRpcError> {
    serde_json::from_value(params)
        .map_err(|_| JsonRpcError::invalid_params("Invalid workspace roots query"))
}

pub(crate) fn parse_open(params: Value) -> Result<OpenWorkspaceRequest, JsonRpcError> {
    let request: OpenWorkspaceRequest = serde_json::from_value(params)
        .map_err(|_| JsonRpcError::invalid_params("Invalid workspace open command"))?;
    if request.operation_id.is_nil()
        || request.selection.is_nil()
        || request.operation_id == request.selection
    {
        return Err(JsonRpcError::invalid_params(
            "Workspace open requires independent operation and selection identities",
        ));
    }
    Ok(request)
}

pub(crate) fn parse_status(params: Value) -> Result<WorkspaceOpenStatusRequest, JsonRpcError> {
    let request: WorkspaceOpenStatusRequest = serde_json::from_value(params)
        .map_err(|_| JsonRpcError::invalid_params("Invalid workspace open status query"))?;
    if request.operation_id.is_nil() {
        return Err(JsonRpcError::invalid_params(
            "Workspace operation identity must not be nil",
        ));
    }
    Ok(request)
}

pub(crate) fn parse_folders(params: Value) -> Result<ListWorkspaceFoldersRequest, JsonRpcError> {
    let request: ListWorkspaceFoldersRequest = serde_json::from_value(params)
        .map_err(|_| JsonRpcError::invalid_params("Invalid workspace folder query"))?;
    if request
        .limit
        .is_some_and(|limit| !(1..=50).contains(&limit))
        || request.after.is_some_and(|id| id.is_nil())
    {
        return Err(JsonRpcError::invalid_params(
            "Invalid workspace folder page",
        ));
    }
    Ok(request)
}

pub(crate) async fn roots(
    state: &DaemonState,
    params: Value,
    principal: &str,
) -> Result<WorkspaceRootsResponse, JsonRpcError> {
    crate::flow_service::authorize_operator(principal)?;
    parse_roots(params)?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        Ok(local::roots(state).await)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = state;
        Ok(WorkspaceRootsResponse::Unavailable {
            reason: atman_proto::projects::WorkspaceBrowseFailure::Unsupported,
        })
    }
}

pub(crate) async fn folders(
    state: &DaemonState,
    params: Value,
    principal: &str,
) -> Result<WorkspaceFolderResponse, JsonRpcError> {
    crate::flow_service::authorize_operator(principal)?;
    let request = parse_folders(params)?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        local::folders(state, request).await
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (state, request);
        Ok(WorkspaceFolderResponse::Unavailable {
            reason: atman_proto::projects::WorkspaceBrowseFailure::Unsupported,
        })
    }
}

pub(crate) async fn open(
    state: Arc<DaemonState>,
    params: Value,
    principal: &str,
) -> Result<WorkspaceOpenResponse, JsonRpcError> {
    crate::flow_service::authorize_operator(principal)?;
    let request = parse_open(params)?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        local::open(state, request).await
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = state;
        Ok(unsupported(request.operation_id))
    }
}

pub(crate) async fn status(
    state: &DaemonState,
    params: Value,
    principal: &str,
) -> Result<WorkspaceOpenResponse, JsonRpcError> {
    crate::flow_service::authorize_operator(principal)?;
    let request = parse_status(params)?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        local::status(state, request.operation_id).await
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = state;
        Ok(unsupported(request.operation_id))
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn unsupported(operation_id: uuid::Uuid) -> WorkspaceOpenResponse {
    WorkspaceOpenResponse {
        operation_id,
        progress: atman_proto::projects::WorkspaceOpenProgress::Unseen,
        failure: Some(atman_proto::projects::WorkspaceOpenFailure::Unsupported),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod local;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) use local::{FolderReceipts, reader};
