//! Browse the selected Profile's published workspace roots and open with its original receipt.

use anyhow::{Result, bail};
use atman_client::HttpClient;
use atman_proto::projects::{
    ListWorkspaceFoldersRequest, OpenWorkspaceRequest, WorkspaceBrowseFailure,
    WorkspaceFolderResponse, WorkspaceOpenFailure, WorkspaceOpenProgress, WorkspaceRootsResponse,
};
use atman_proto::{composer::ImagePathQuery, flows::FlowAddress};
use atman_tui::completion::CompletionItem;
use atman_tui::{
    TuiCommand,
    flow_hub::{FlowHubPage, RemoteProjectOpen, RemoteProjectPage, RemoteProjectRequest},
};
use uuid::Uuid;

use super::{HostCatalog, NativeControls, connect};

pub(crate) async fn read(request: RemoteProjectRequest) -> Result<Box<FlowHubPage>> {
    let source = match &request {
        RemoteProjectRequest::Roots(host) => host,
        RemoteProjectRequest::Folders { path, .. } => &path.host,
    };
    let (client, host, _) =
        connect(&HostCatalog::load()?, &source.alias, Some(source.profile)).await?;
    let page = match request {
        RemoteProjectRequest::Roots(_) => {
            let roots = match client.workspace_roots().await? {
                WorkspaceRootsResponse::Ready { directory } => directory.roots,
                WorkspaceRootsResponse::Unavailable { reason } => bail!("{}", browse_error(reason)),
            };
            let title = format!("{} · Workspace roots", host.alias);
            RemoteProjectPage::Roots { host, roots, title }
        }
        RemoteProjectRequest::Folders { path, after } => {
            let request = ListWorkspaceFoldersRequest {
                root_id: path.root_id.clone(),
                components: path.components.clone(),
                limit: Some(40),
                after,
            };
            let page = match client.workspace_folders(&request).await? {
                WorkspaceFolderResponse::Ready { page } => page,
                WorkspaceFolderResponse::Unavailable { reason } => {
                    bail!("{}", browse_error(reason))
                }
            };
            let location = std::iter::once(path.label.as_str())
                .chain(path.components.iter().map(String::as_str))
                .collect::<Vec<_>>()
                .join(" / ");
            let title = format!("{} · {location}", host.alias);
            RemoteProjectPage::Folders {
                path,
                page,
                operation: Uuid::now_v7(),
                title,
            }
        }
    };
    Ok(Box::new(FlowHubPage::RemoteProject(page)))
}

pub(crate) async fn open(intent: RemoteProjectOpen, native: NativeControls) -> Result<TuiCommand> {
    let (client, host, _) = connect(
        &HostCatalog::load()?,
        &intent.host.alias,
        Some(intent.host.profile),
    )
    .await?;
    let request = OpenWorkspaceRequest {
        operation_id: intent.operation,
        selection: intent.selection,
    };
    let response = match client.open_workspace(&request).await {
        Err(atman_client::ClientError::Transport(_)) => {
            client.workspace_open_status(intent.operation).await?
        }
        result => result?,
    };
    if let WorkspaceOpenProgress::ConversationReady { flow, .. } = response.progress {
        return super::attach_created_session(host, flow.session_id.0, flow.instance_id, native)
            .await;
    }
    let reason = match response.failure {
        Some(WorkspaceOpenFailure::SelectionExpired | WorkspaceOpenFailure::DirectoryChanged) => {
            "The folder selection has expired. Refresh the directory."
        }
        Some(WorkspaceOpenFailure::ReadOnlyRoot) => "This workspace root is read-only.",
        Some(WorkspaceOpenFailure::Unsupported) => "This Host cannot open workspaces.",
        Some(
            WorkspaceOpenFailure::DirectoryUnavailable | WorkspaceOpenFailure::ProjectUnavailable,
        ) => "The selected directory is unavailable.",
        Some(WorkspaceOpenFailure::InvalidConfiguration) => {
            "The workspace configuration is invalid."
        }
        Some(
            WorkspaceOpenFailure::SessionUnavailable
            | WorkspaceOpenFailure::ConversationUnavailable,
        )
        | None => "The Session is still unavailable. Retry the original operation.",
    };
    bail!("{reason}")
}

pub(super) async fn complete_paths(
    client: HttpClient,
    flow: FlowAddress,
    prefix: String,
    mut reply: tokio::sync::oneshot::Sender<Vec<CompletionItem>>,
) {
    let query = ImagePathQuery { flow, prefix };
    let response = tokio::select! {
        biased;
        _ = reply.closed() => return,
        response = client.path_completions(&query) => response,
    };
    let Ok(response) = response else {
        return;
    };
    let parent = query
        .prefix
        .rfind(['/', '\\'])
        .map_or("./", |index| &query.prefix[..=index]);
    let entries = response
        .entries
        .into_iter()
        .filter_map(|entry| {
            let path = format!("{parent}{}", entry.name);
            let insert = if entry.directory {
                let slash = if parent.ends_with('\\') { '\\' } else { '/' };
                format!("@{path}{slash}")
            } else if path.chars().any(char::is_whitespace) {
                format!("@{} ", serde_json::to_string(&path).ok()?)
            } else {
                format!("@{path} ")
            };
            Some(CompletionItem {
                insert,
                hint: if entry.directory { "dir" } else { "file" }.into(),
            })
        })
        .collect();
    let _ = reply.send(entries);
}

fn browse_error(reason: WorkspaceBrowseFailure) -> &'static str {
    match reason {
        WorkspaceBrowseFailure::Busy => "The Host's directory reader is busy. Retry the request.",
        WorkspaceBrowseFailure::InvalidPolicy => "The workspace root configuration is invalid.",
        WorkspaceBrowseFailure::UnknownRoot => {
            "This root is no longer available. Return to workspace roots."
        }
        WorkspaceBrowseFailure::DirectoryUnavailable => {
            "This directory is unavailable on the Host."
        }
        WorkspaceBrowseFailure::DirectoryChanged => {
            "This directory changed. Refresh to browse it again."
        }
        WorkspaceBrowseFailure::DirectoryTooLarge => {
            "This directory exceeds the Host's browse limit."
        }
        WorkspaceBrowseFailure::Unsupported => "Workspace browsing is unavailable on this Host.",
    }
}
