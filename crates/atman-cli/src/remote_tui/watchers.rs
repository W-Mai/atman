//! Observe and manage subscriptions on the authenticated recipient Host.

use anyhow::{Context, Result, bail, ensure};
use atman_client::HttpClient;
use atman_proto::directories::{
    CancelWatcherRequest, ReadFlowWatchers, ReadWatchDirectory, SaveWatcherRequest,
};
use atman_tui::flow_hub::{FlowHubPage, HubRequest, RemoteWatchOwner, WatchDirectory};
use uuid::Uuid;

use super::{HostCatalog, connect};

pub(crate) async fn browse(request: HubRequest) -> Result<Box<FlowHubPage>> {
    let owner = match &request {
        HubRequest::RemoteWatchers { owner, .. }
        | HubRequest::RemoteWatchCatalog { owner, .. }
        | HubRequest::RemoteProcessSources { owner } => owner,
        _ => bail!("Watcher browsing requires a remote recipient"),
    };
    let (client, _, _) = connect(
        &HostCatalog::load()?,
        &owner.host.alias,
        Some(owner.host.profile),
    )
    .await?;
    let page = match request {
        HubRequest::RemoteWatchers { owner, before } => flow_page(&client, owner, before).await?,
        HubRequest::RemoteWatchCatalog { owner, after } => {
            let page = client
                .watch_directory(ReadWatchDirectory {
                    flow: owner.flow.clone(),
                    after: after.clone(),
                })
                .await?;
            WatchDirectory::remote_catalog(owner, after, page)
        }
        HubRequest::RemoteProcessSources { owner } => {
            let page = client
                .watchers(ReadFlowWatchers {
                    flow: owner.flow.clone(),
                    before: None,
                })
                .await?;
            return Ok(Box::new(FlowHubPage::RemoteProcessSources {
                owner,
                sources: page.processes,
            }));
        }
        _ => unreachable!("validated watcher query"),
    };
    Ok(Box::new(FlowHubPage::Watchers(page)))
}

pub(crate) async fn save(
    owner: RemoteWatchOwner,
    request: SaveWatcherRequest,
) -> Result<Box<FlowHubPage>> {
    ensure!(request.flow == owner.flow, "Watcher recipient changed");
    let (client, _, _) = connect(
        &HostCatalog::load()?,
        &owner.host.alias,
        Some(owner.host.profile),
    )
    .await?;
    client.save_watcher(request).await?;
    let directory = flow_page(&client, owner, None)
        .await
        .context("Watcher saved. Refresh to read the updated list.")?;
    Ok(Box::new(FlowHubPage::Watchers(directory)))
}

async fn flow_page(
    client: &HttpClient,
    owner: RemoteWatchOwner,
    before: Option<Uuid>,
) -> Result<WatchDirectory> {
    let page = client
        .watchers(ReadFlowWatchers {
            flow: owner.flow.clone(),
            before,
        })
        .await?;
    Ok(WatchDirectory::remote_flow(owner, before, page))
}

pub(crate) async fn cancel(owner: RemoteWatchOwner, id: Uuid) -> Result<Box<FlowHubPage>> {
    let (client, _, _) = connect(
        &HostCatalog::load()?,
        &owner.host.alias,
        Some(owner.host.profile),
    )
    .await?;
    client
        .cancel_watcher(CancelWatcherRequest {
            flow: owner.flow.clone(),
            id,
        })
        .await?;
    let directory = flow_page(&client, owner, None)
        .await
        .context("Watcher cancelled. Refresh to read the updated list.")?;
    Ok(Box::new(FlowHubPage::Watchers(directory)))
}
