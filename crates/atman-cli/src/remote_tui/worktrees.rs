//! Read and change managed checkout records on the selected Host.

use anyhow::{Context, Result};
use atman_client::HttpClient;
use atman_proto::worktrees::{
    ChangeWorktree, ReadHostWorktreeDirectory, ReadHostWorktreeRegistry, ReadWorktreeDirectory,
    ReadWorktreeRegistry,
};
use atman_runtime::flow_runtime::catalog::SessionCatalog;
use atman_tui::flow_hub::{
    FlowHubPage, HubRequest, RemoteWorktreeChange, RemoteWorktreeScope, RemoteWorktreeTarget,
    RemoteWorktreesPage, RemoteWorktreesRequest, RemoteWorktreesView, SelectedWorktreeRequest,
    SelectedWorktreesPage, WorkspaceDirectory,
};
use futures::StreamExt;
use std::path::PathBuf;

use super::{HostCatalog, connect};

pub(super) async fn browse_local(request: HubRequest) -> Result<Box<FlowHubPage>> {
    use crate::peer_repl::workspaces;
    let page = match request {
        HubRequest::Workspaces { after } => {
            let root = atman_runtime::storage::data_dir()?;
            let catalog = SessionCatalog::new(None, Some(root.clone()));
            FlowHubPage::Workspaces(workspaces::directory(&catalog, root, after).await?)
        }
        HubRequest::Workspace { location } => {
            FlowHubPage::Workspace(workspaces::inspect(location).await?)
        }
        HubRequest::WorkspaceRecord { location, id } => {
            FlowHubPage::WorkspaceRecord(Box::new(workspaces::record(location, id).await?))
        }
        _ => anyhow::bail!("Worktree request belongs to another directory"),
    };
    Ok(Box::new(page))
}

pub(crate) async fn read_selected(
    request: SelectedWorktreeRequest,
    local: Option<(&SessionCatalog, PathBuf)>,
    replies: &atman_tui::control::ControlReplies,
) -> Result<()> {
    enum Batch {
        Local(Result<WorkspaceDirectory>),
        Remote(String, Result<Box<RemoteWorktreesPage>>),
    }
    let catalog = HostCatalog::load()?;
    let remotes = match &request.after {
        Some(cursor) if cursor.remote.is_empty() => Vec::new(),
        Some(cursor) => super::catalog_targets(&catalog, &request.hidden, &cursor.remote),
        None => super::catalog_targets(&catalog, &request.hidden, &[]),
    };
    let cursor = request
        .after
        .as_ref()
        .and_then(|cursor| cursor.local.clone());
    let local_selected =
        !request.hidden.contains("local") && (request.after.is_none() || cursor.is_some());
    let local = futures::stream::once(async {
        if !local_selected {
            return None;
        }
        let result: Result<WorkspaceDirectory> = async {
            let fallback;
            let (catalog, root) = match local {
                Some(context) => context,
                None => {
                    let root = atman_runtime::storage::data_dir()?;
                    fallback = SessionCatalog::new(None, Some(root.clone()));
                    (&fallback, root)
                }
            };
            crate::peer_repl::workspaces::directory(catalog, root, cursor).await
        }
        .await;
        Some(Batch::Local(result))
    })
    .filter_map(std::future::ready);
    let remotes = futures::stream::iter(remotes)
        .map(|(alias, profile, after)| {
            let catalog = &catalog;
            async move {
                let result: Result<RemoteWorktreesPage> = async {
                    let (client, host, _) = connect(catalog, &alias, profile).await?;
                    let page = client
                        .host_worktrees(ReadHostWorktreeDirectory {
                            after: after.clone(),
                        })
                        .await?;
                    Ok(RemoteWorktreesPage::new(
                        RemoteWorktreesRequest {
                            scope: RemoteWorktreeScope { host, flow: None },
                            target: RemoteWorktreeTarget::Directory { after },
                        },
                        RemoteWorktreesView::Directory(page),
                    ))
                }
                .await;
                Batch::Remote(alias, result.map(Box::new))
            }
        })
        .buffer_unordered(4);
    super::stream_catalog(replies, futures::stream::select(local, remotes), |entry| {
        let mut page = SelectedWorktreesPage {
            request: request.clone(),
            local: None,
            remotes: Vec::new(),
            failures: Vec::new(),
        };
        match entry {
            Some(Batch::Local(Ok(local))) => page.local = Some(local),
            Some(Batch::Remote(_, Ok(batch))) => page.remotes.push(*batch),
            Some(Batch::Local(Err(error))) => {
                page.failures.push(("local".into(), format!("{error:#}")))
            }
            Some(Batch::Remote(alias, Err(error))) => {
                page.failures.push((alias, format!("{error:#}")))
            }
            None => {}
        }
        FlowHubPage::SelectedWorktrees(page)
    })
    .await;
    Ok(())
}

pub(crate) async fn browse(request: RemoteWorktreesRequest) -> Result<Box<FlowHubPage>> {
    let host = &request.scope.host;
    let (client, _, _) = connect(&HostCatalog::load()?, &host.alias, Some(host.profile)).await?;
    read(&client, request).await
}

async fn read(client: &HttpClient, request: RemoteWorktreesRequest) -> Result<Box<FlowHubPage>> {
    let flow = request.scope.flow.clone();
    let view = match &request.target {
        RemoteWorktreeTarget::Directory { after } => RemoteWorktreesView::Directory(match flow {
            Some(flow) => {
                client
                    .worktrees(ReadWorktreeDirectory {
                        flow,
                        after: after.clone(),
                    })
                    .await?
                    .directory
            }
            None => {
                client
                    .host_worktrees(ReadHostWorktreeDirectory {
                        after: after.clone(),
                    })
                    .await?
            }
        }),
        RemoteWorktreeTarget::Registry { source } | RemoteWorktreeTarget::Record { source, .. } => {
            RemoteWorktreesView::Registry(match flow {
                Some(flow) => {
                    client
                        .worktree_registry(ReadWorktreeRegistry {
                            flow,
                            source: source.clone(),
                        })
                        .await?
                        .registry
                }
                None => {
                    client
                        .host_worktree_registry(ReadHostWorktreeRegistry {
                            source: source.clone(),
                        })
                        .await?
                }
            })
        }
    };
    Ok(Box::new(FlowHubPage::RemoteWorktrees(
        RemoteWorktreesPage::new(request, view),
    )))
}

pub(crate) async fn change(request: RemoteWorktreeChange) -> Result<Box<FlowHubPage>> {
    let host = &request.scope.host;
    let (client, _, _) = connect(&HostCatalog::load()?, &host.alias, Some(host.profile)).await?;
    let details = request.details();
    match request.scope.flow {
        Some(flow) => {
            client
                .change_worktree(ChangeWorktree {
                    flow,
                    operation: request.change,
                })
                .await?;
        }
        None => {
            client.change_host_worktree(request.change).await?;
        }
    }
    read(&client, details)
        .await
        .context("Worktree change saved. Refresh to read the updated checkout.")
}
