//! Observe and manage subscriptions on the authenticated recipient Host.

use anyhow::{Context, Result, bail, ensure};
use atman_client::HttpClient;
use atman_proto::directories::{
    CancelWatcherRequest, ReadFlowWatchers, ReadHostWatchDirectory, ReadWatchDirectory,
    SaveWatcherRequest,
};
use atman_runtime::{
    flow_runtime::catalog::{SessionCatalog, WatchCatalogSnapshot},
    flow_store::FlowRef,
};
use atman_tui::flow_hub::{
    CatalogHost, FlowHubPage, HubRequest, RemoteWatchOwner, SelectedWatchPage,
    SelectedWatchRequest, WatchBatch, WatchDirectory,
};
use futures::StreamExt;
use uuid::Uuid;

use super::{HostCatalog, connect};

pub(crate) async fn read_local(
    catalog: &SessionCatalog,
    owner: FlowRef,
) -> Result<Box<FlowHubPage>> {
    let inspected = catalog.inspect_flow(&owner, |_| Ok(())).await?;
    let remote_mesh = catalog.remote_mesh_watchers(&owner).await;
    Ok(Box::new(FlowHubPage::Watchers(WatchDirectory::flow(
        owner,
        WatchCatalogSnapshot {
            title: inspected.descriptor.content.title().into(),
            cursor: inspected
                .journal
                .cursor
                .context("Flow journal has no creation")?,
            trailing_bytes: inspected.journal.trailing_bytes,
            records: inspected.watchers,
            remote_mesh,
        },
    ))))
}

pub(crate) async fn read_selected(
    request: SelectedWatchRequest,
    local: Option<&SessionCatalog>,
    replies: &atman_tui::control::ControlReplies,
) -> Result<()> {
    let catalog = HostCatalog::load()?;
    let remotes = super::catalog_targets(&catalog, &request.hidden, &request.after);
    let local_cursor = request
        .after
        .iter()
        .find_map(|(source, cursor)| (*source == CatalogHost::Local).then_some(cursor.clone()));
    let local_selected =
        !request.hidden.contains("local") && (request.after.is_empty() || local_cursor.is_some());
    let local = futures::stream::once(async {
        if !local_selected {
            return None;
        }
        let result: Result<WatchBatch> = async {
            let fallback;
            let catalog = match local {
                Some(catalog) => catalog,
                None => {
                    fallback = SessionCatalog::new(None, Some(atman_runtime::storage::data_dir()?));
                    &fallback
                }
            };
            Ok(WatchBatch {
                source: CatalogHost::Local,
                page: atman_daemon::read_host_watch_directory(catalog, local_cursor).await?,
            })
        }
        .await;
        Some(("local".to_owned(), result))
    })
    .filter_map(std::future::ready);
    let remotes = futures::stream::iter(remotes)
        .map(|(alias, profile, after)| {
            let catalog = &catalog;
            async move {
                let result = async {
                    let (client, host, _) = connect(catalog, &alias, profile).await?;
                    let page = client
                        .host_watch_directory(ReadHostWatchDirectory { after })
                        .await?;
                    Ok(WatchBatch {
                        source: CatalogHost::Remote(host),
                        page,
                    })
                }
                .await;
                (alias, result)
            }
        })
        .buffer_unordered(4);
    super::stream_catalog(replies, futures::stream::select(local, remotes), |entry| {
        let mut page = SelectedWatchPage {
            request: request.clone(),
            batches: Vec::new(),
            failures: Vec::new(),
        };
        match entry {
            Some((_, Ok(batch))) => page.batches.push(batch),
            Some((alias, Err(error))) => page.failures.push((alias, format!("{error:#}"))),
            None => {}
        }
        FlowHubPage::Watchers(WatchDirectory::selected(page))
    })
    .await;
    Ok(())
}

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
