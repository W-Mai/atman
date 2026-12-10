//! Browse the selected Profile's published workspace roots and open with its original receipt.

use std::path::{Component, Path, PathBuf};

use anyhow::{Result, bail};
use atman_client::HttpClient;
use atman_proto::projects::{
    ListWorkspaceFoldersRequest, OpenWorkspaceRequest, WorkspaceBrowseFailure,
    WorkspaceFolderResponse, WorkspaceOpenFailure, WorkspaceOpenProgress, WorkspaceRoot,
    WorkspaceRootsResponse,
};
use atman_proto::{composer::ImagePathQuery, flows::FlowAddress};
use atman_tui::completion::CompletionItem;
use atman_tui::{
    TuiCommand,
    control::RemoteHost,
    flow_hub::{FlowHubPage, RemoteProjectOpen, RemoteProjectPage, RemoteProjectRequest},
    project_picker::DirectoryListing,
};
use uuid::Uuid;

use super::{HostCatalog, NativeControls, connect};

fn root_display_path(root: &WorkspaceRoot) -> PathBuf {
    if root.label.starts_with('/') {
        PathBuf::from(&root.label)
    } else {
        PathBuf::from(format!("/{}", root.label.trim_start_matches('/')))
    }
}

fn resolve_root_path(
    roots: &[WorkspaceRoot],
    target: &Path,
) -> Option<(String, PathBuf, Vec<String>)> {
    let mut best: Option<(usize, String, PathBuf, Vec<String>)> = None;
    for root in roots {
        let base = root_display_path(root);
        if let Ok(rel) = target.strip_prefix(&base) {
            let mut components = Vec::new();
            for component in rel.components() {
                if let Component::Normal(part) = component {
                    components.push(part.to_string_lossy().into_owned());
                }
            }
            let score = base.as_os_str().len();
            if best.as_ref().is_none_or(|(prev, ..)| score > *prev) {
                let mut dir = base;
                for part in &components {
                    dir.push(part);
                }
                best = Some((score, root.id.clone(), dir, components));
            }
        }
    }
    best.map(|(_, id, dir, components)| (id, dir, components))
}

pub(crate) async fn browse_picker(
    host: RemoteHost,
    path: Option<PathBuf>,
) -> Result<DirectoryListing> {
    let (client, host, _) =
        connect(&HostCatalog::load()?, &host.alias, Some(host.profile)).await?;
    let roots = match client.workspace_roots().await? {
        WorkspaceRootsResponse::Ready { directory } => directory.roots,
        WorkspaceRootsResponse::Unavailable { reason } => bail!("{}", browse_error(reason)),
    };
    if roots.is_empty() {
        bail!("No workspace roots are configured on @{}", host.alias);
    }
    let root_paths: Vec<PathBuf> = roots.iter().map(root_display_path).collect();
    let (root_id, directory, components) = match path {
        None => (roots[0].id.clone(), root_paths[0].clone(), Vec::new()),
        Some(requested) => match resolve_root_path(&roots, &requested) {
            Some(resolved) => resolved,
            None => {
                // Navigating above a root shows all published roots so the user can switch roots.
                return Ok(DirectoryListing {
                    directory: PathBuf::from("/"),
                    folders: root_paths.clone(),
                    roots: root_paths,
                });
            }
        },
    };
    let mut folders = Vec::new();
    let mut after = None;
    for _ in 0..4 {
        let request = ListWorkspaceFoldersRequest {
            root_id: root_id.clone(),
            components: components.clone(),
            limit: Some(50),
            after,
        };
        let page = match client.workspace_folders(&request).await? {
            WorkspaceFolderResponse::Ready { page } => page,
            WorkspaceFolderResponse::Unavailable { reason } => bail!("{}", browse_error(reason)),
        };
        folders.extend(page.folders.into_iter().map(|name| directory.join(name)));
        match page.after {
            Some(cursor) => after = Some(cursor),
            None => break,
        }
    }
    Ok(DirectoryListing {
        directory,
        folders,
        roots: root_paths,
    })
}

pub(crate) async fn open_picker_directory(
    host: RemoteHost,
    path: PathBuf,
    creation: Uuid,
    native: NativeControls,
) -> Result<TuiCommand> {
    let (client, connected_host, _) =
        connect(&HostCatalog::load()?, &host.alias, Some(host.profile)).await?;
    if let Ok(WorkspaceRootsResponse::Ready { directory }) = client.workspace_roots().await
        && let Some((root_id, _, components)) = resolve_root_path(&directory.roots, &path)
    {
        let page = match client
            .workspace_folders(&ListWorkspaceFoldersRequest {
                root_id,
                components,
                limit: Some(1),
                after: None,
            })
            .await?
        {
            WorkspaceFolderResponse::Ready { page } => page,
            WorkspaceFolderResponse::Unavailable { reason } => bail!("{}", browse_error(reason)),
        };
        return open(
            RemoteProjectOpen {
                host: connected_host,
                operation: creation,
                selection: page.selection,
            },
            native,
        )
        .await;
    }
    let project_root = path
        .into_os_string()
        .into_string()
        .map_err(|_| anyhow::anyhow!("Project path must be valid UTF-8"))?;
    super::create_session(connected_host, Some(project_root), creation, native).await
}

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
