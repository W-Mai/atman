use anyhow::Result;
use atman_proto::activity::HostActivityRequest;
use atman_runtime::flow_runtime::catalog::SessionCatalog;
use atman_tui::{
    control::ControlReplies,
    flow_hub::{ActivityPage, ActivityRequest, CatalogHost, FlowHubPage},
};
use futures::StreamExt;

use crate::host_catalog::HostCatalog;

pub(crate) async fn read_selected(
    request: ActivityRequest,
    local: &SessionCatalog,
    replies: &ControlReplies,
) -> Result<()> {
    let catalog = HostCatalog::load()?;
    let local_after = request
        .after
        .iter()
        .find_map(|(source, after)| (*source == CatalogHost::Local).then(|| after.clone()));
    let local_selected =
        !request.hidden.contains("local") && (local_after.is_some() || request.after.is_empty());
    let remote_targets = if request.after.is_empty()
        || request
            .after
            .iter()
            .any(|(source, _)| matches!(source, CatalogHost::Remote(_)))
    {
        super::catalog_targets(&catalog, &request.hidden, &request.after)
    } else {
        Vec::new()
    };
    let local_page = futures::stream::once(async {
        if !local_selected {
            return None;
        }
        let result =
            atman_daemon::read_host_activity(local, HostActivityRequest { after: local_after })
                .await
                .map(|page| (CatalogHost::Local, page));
        Some(("local".to_owned(), result))
    })
    .filter_map(std::future::ready);
    let catalog = &catalog;
    let remote_pages = futures::stream::iter(remote_targets)
        .map(|(alias, profile, after)| async move {
            let result = async {
                let (client, host, _) = super::connect(catalog, &alias, profile).await?;
                let page = client.host_activity(&HostActivityRequest { after }).await?;
                Ok::<_, anyhow::Error>((CatalogHost::Remote(host), page))
            }
            .await;
            (alias, result)
        })
        .buffer_unordered(4);
    super::stream_catalog(
        replies,
        futures::stream::select(local_page, remote_pages),
        |entry| {
            let mut page = ActivityPage {
                request: request.clone(),
                batches: Vec::new(),
                failures: Vec::new(),
            };
            match entry {
                Some((_, Ok(batch))) => page.batches.push(batch),
                Some((alias, Err(error))) => page.failures.push((alias, format!("{error:#}"))),
                None => {}
            }
            FlowHubPage::SelectedActivity(page)
        },
    )
    .await;
    Ok(())
}
