//! Read and change managed checkout records on the selected Host.

use anyhow::{Context, Result, ensure};
use atman_client::HttpClient;
use atman_proto::worktrees::{ReadWorktreeDirectory, ReadWorktreeRegistry};
use atman_tui::flow_hub::{
    FlowHubPage, RemoteWorktreeChange, RemoteWorktreeTarget, RemoteWorktreesPage,
    RemoteWorktreesRequest, RemoteWorktreesView,
};

use super::{HostCatalog, connect};

pub(crate) async fn browse(request: RemoteWorktreesRequest) -> Result<Box<FlowHubPage>> {
    let host = &request.scope.host;
    let (client, _, _) = connect(&HostCatalog::load()?, &host.alias, Some(host.profile)).await?;
    read(&client, request).await
}

async fn read(client: &HttpClient, request: RemoteWorktreesRequest) -> Result<Box<FlowHubPage>> {
    let flow = request.scope.flow.clone();
    let view = match &request.target {
        RemoteWorktreeTarget::Directory { after } => RemoteWorktreesView::Directory(
            client
                .worktrees(ReadWorktreeDirectory {
                    flow,
                    after: after.clone(),
                })
                .await?,
        ),
        RemoteWorktreeTarget::Registry { source } | RemoteWorktreeTarget::Record { source, .. } => {
            RemoteWorktreesView::Registry(
                client
                    .worktree_registry(ReadWorktreeRegistry {
                        flow,
                        source: source.clone(),
                    })
                    .await?,
            )
        }
    };
    Ok(Box::new(FlowHubPage::RemoteWorktrees(
        RemoteWorktreesPage::new(request, view),
    )))
}

pub(crate) async fn change(request: RemoteWorktreeChange) -> Result<Box<FlowHubPage>> {
    ensure!(
        request.change.flow == request.scope.flow,
        "Checkout belongs to another Flow view"
    );
    let host = &request.scope.host;
    let (client, _, _) = connect(&HostCatalog::load()?, &host.alias, Some(host.profile)).await?;
    let details = request.details();
    client.change_worktree(request.change).await?;
    read(&client, details)
        .await
        .context("Worktree change saved. Refresh to read the updated checkout.")
}
