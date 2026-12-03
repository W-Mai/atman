//! Remote Management routing and Profile receipts.

use std::collections::BTreeSet;

use anyhow::{Result, ensure};
use atman_tui::{
    TuiCommand,
    control::{ControlReplies, RemoteHost},
    flow_hub::{FlowHubPage, RemoteManagementChange, RemoteManagementPage, SelectedManagementPage},
};
use futures::StreamExt;
use uuid::Uuid;

use super::{HostCatalog, connect};

pub(crate) async fn read_selected(
    hidden: BTreeSet<String>,
    include_local: bool,
    replies: &ControlReplies,
) -> Result<()> {
    let catalog = HostCatalog::load()?;
    let targets = super::catalog_targets::<()>(&catalog, &hidden, &[]);
    let remote = futures::stream::iter(targets)
        .map(|(alias, _, _)| {
            let catalog = &catalog;
            async move {
                let result: Result<_> = async {
                    let (client, host, _) = connect(catalog, &alias, None).await?;
                    let view = client.management_profile().await?;
                    ensure!(
                        view.profile.profile_id == host.profile,
                        "Management belongs to another Profile"
                    );
                    Ok((host, view))
                }
                .await;
                (alias, result)
            }
        })
        .buffer_unordered(4);
    if include_local && !hidden.contains("local") {
        let local = FlowHubPage::SelectedManagement(SelectedManagementPage {
            hidden: hidden.clone(),
            local: true,
            hosts: Vec::new(),
            failures: Vec::new(),
        });
        let _ = replies.send(TuiCommand::FlowCatalogBatch(
            atman_tui::flow_hub::CatalogBatch::Page(Box::new(local)),
        ));
    }
    super::stream_catalog(replies, remote, |entry| {
        let mut page = SelectedManagementPage {
            hidden: hidden.clone(),
            local: false,
            hosts: Vec::new(),
            failures: Vec::new(),
        };
        match entry {
            Some((_, Ok(host))) => page.hosts.push(host),
            Some((alias, Err(error))) => page.failures.push((alias, format!("{error:#}"))),
            None => {}
        }
        FlowHubPage::SelectedManagement(page)
    })
    .await;
    Ok(())
}

pub(crate) async fn read(host: RemoteHost, grant: Option<Uuid>) -> Result<Box<FlowHubPage>> {
    let (client, host, _) = connect(&HostCatalog::load()?, &host.alias, Some(host.profile)).await?;
    let view = client.management_profile().await?;
    let page = RemoteManagementPage::new(host, view, grant).map_err(anyhow::Error::msg)?;
    Ok(Box::new(FlowHubPage::RemoteManagement(Box::new(page))))
}

pub(crate) async fn update(change: RemoteManagementChange) -> Result<Box<FlowHubPage>> {
    let host = change.host;
    ensure!(
        change.request.expected.journal_id == host.profile,
        "Management edit targets another Profile"
    );
    let (client, host, _) = connect(&HostCatalog::load()?, &host.alias, Some(host.profile)).await?;
    let response = client.select_management(change.request).await?;
    let page =
        RemoteManagementPage::new(host, response.current, None).map_err(anyhow::Error::msg)?;
    Ok(Box::new(FlowHubPage::RemoteManagement(Box::new(page))))
}
