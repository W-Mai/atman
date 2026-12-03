use anyhow::Result;
use atman_proto::activity::HostActivityRequest;
use atman_runtime::flow_runtime::catalog::SessionCatalog;
use atman_tui::flow_hub::{ActivityPage, ActivityRequest, CatalogHost, FlowHubPage};
use futures::StreamExt;

use crate::host_catalog::HostCatalog;

pub(crate) async fn read_selected(
    request: ActivityRequest,
    local: &SessionCatalog,
) -> Result<Box<FlowHubPage>> {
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
    let local_page = async {
        if !local_selected {
            return None;
        }
        let result =
            atman_daemon::read_host_activity(local, HostActivityRequest { after: local_after })
                .await
                .map(|page| (CatalogHost::Local, page));
        Some(("local".to_owned(), result))
    };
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
        .buffer_unordered(4)
        .collect::<Vec<_>>();
    let (local_page, mut results) = tokio::join!(local_page, remote_pages);
    results.extend(local_page);
    results.sort_unstable_by(|left, right| left.0.cmp(&right.0));
    let mut page = ActivityPage {
        request,
        batches: Vec::new(),
        failures: Vec::new(),
    };
    for (alias, result) in results {
        match result {
            Ok(batch) => page.batches.push(batch),
            Err(error) => page.failures.push((alias, format!("{error:#}"))),
        }
    }
    Ok(Box::new(FlowHubPage::SelectedActivity(page)))
}
