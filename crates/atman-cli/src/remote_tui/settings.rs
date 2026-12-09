use anyhow::{Context, Result, bail};
use atman_tui::flow_hub::{
    FlowHubPage, HubRequest, SaveHostAccount, SaveHostDefinition, SaveHostMcp, SaveHostMedia,
    SaveHostProvider, SettingsHost, SettingsPage,
};
use futures::StreamExt;

use super::{HostCatalog, connect};

mod login;
pub(crate) use login::start_login;

pub(crate) async fn browse(request: HubRequest) -> Result<Box<FlowHubPage>> {
    let page = match request {
        HubRequest::SettingsHosts => {
            let catalog = HostCatalog::load()?;
            let aliases = catalog.aliases().map(str::to_owned).collect::<Vec<_>>();
            let catalog = &catalog;
            let mut hosts = futures::stream::iter(aliases)
                .map(|alias| async move {
                    let result = match tokio::time::timeout(
                        std::time::Duration::from_secs(5),
                        connect(catalog, &alias, None),
                    )
                    .await
                    {
                        Ok(connected) => connected
                            .map(|(_, host, _)| host)
                            .map_err(|error| format!("{error:#}")),
                        Err(_) => Err("Timed out connecting to Host".into()),
                    };
                    (alias, result)
                })
                .buffer_unordered(4)
                .collect::<Vec<_>>()
                .await;
            hosts.sort_by(|a, b| a.0.cmp(&b.0));
            SettingsPage::Hosts(hosts)
        }
        HubRequest::SettingsHost(host) => SettingsPage::Sections { host },
        HubRequest::SettingsCatalog { host, request } => {
            let page = match &host {
                SettingsHost::Local => {
                    let hub = atman_runtime::config_hub::ConfigHub::global()?;
                    atman_daemon::read_host_settings(hub, request.clone()).await?
                }
                SettingsHost::Remote(target) => {
                    let catalog = HostCatalog::load()?;
                    let (client, _, _) =
                        connect(&catalog, &target.alias, Some(target.profile)).await?;
                    // An older daemon cannot read the media section and answers with a parser error.
                    if request.section == atman_proto::hosts::HostSettingsSection::Media
                        && !client
                            .has_method(atman_proto::methods::Method::HostMediaEdit)
                            .await?
                    {
                        bail!(
                            "Host {} has no media settings. It needs a newer daemon.",
                            target.alias
                        );
                    }
                    client.host_settings(request.clone()).await?
                }
            };
            SettingsPage::Catalog {
                host,
                request,
                page,
            }
        }
        _ => bail!("Settings require an explicit Host"),
    };
    Ok(Box::new(FlowHubPage::Settings(page)))
}

pub(crate) async fn save_definition(save: SaveHostDefinition) -> Result<Box<FlowHubPage>> {
    let request = save.edit;
    let read = save.read;
    let page = match &save.host {
        SettingsHost::Local => {
            let hub = atman_runtime::config_hub::ConfigHub::global()?;
            atman_daemon::edit_host_model_definitions(hub.clone(), request).await?;
            atman_daemon::read_host_settings(hub, read.clone()).await
        }
        SettingsHost::Remote(target) => {
            let catalog = HostCatalog::load()?;
            let (client, _, _) = connect(&catalog, &target.alias, Some(target.profile)).await?;
            client.edit_host_model_definitions(request).await?;
            client
                .host_settings(read.clone())
                .await
                .map_err(anyhow::Error::from)
        }
    }
    .context("Definition saved. Settings refresh failed.")?;
    Ok(Box::new(FlowHubPage::Settings(SettingsPage::Catalog {
        host: save.host,
        request: read,
        page,
    })))
}

pub(crate) async fn save_mcp(save: SaveHostMcp) -> Result<Box<FlowHubPage>> {
    let request = save.edit;
    let read = save.read;
    let page = match &save.host {
        SettingsHost::Local => {
            let hub = atman_runtime::config_hub::ConfigHub::global()?;
            atman_daemon::edit_host_mcp(hub.clone(), request).await?;
            atman_daemon::read_host_settings(hub, read.clone()).await
        }
        SettingsHost::Remote(target) => {
            let catalog = HostCatalog::load()?;
            let (client, _, _) = connect(&catalog, &target.alias, Some(target.profile)).await?;
            client.edit_host_mcp(request).await?;
            client
                .host_settings(read.clone())
                .await
                .map_err(anyhow::Error::from)
        }
    }
    .context("MCP configuration saved. Refresh to read the updated catalog.")?;
    Ok(Box::new(FlowHubPage::Settings(SettingsPage::Catalog {
        host: save.host,
        request: read,
        page,
    })))
}

/// The page after a save lists what the save left unusable, so the user sees it without a form.
fn with_media_warnings(
    mut page: atman_proto::hosts::HostSettingsPage,
    warnings: Vec<String>,
) -> atman_proto::hosts::HostSettingsPage {
    if let atman_proto::hosts::HostSettingsPage::Media { catalog } = &mut page {
        catalog.problems.extend(warnings);
    }
    page
}

pub(crate) async fn save_media(save: SaveHostMedia) -> Result<Box<FlowHubPage>> {
    let request = save.edit;
    let read = save.read;
    let page = match &save.host {
        SettingsHost::Local => {
            let hub = atman_runtime::config_hub::ConfigHub::global()?;
            let receipt = atman_daemon::edit_host_media(hub.clone(), request).await?;
            atman_daemon::read_host_settings(hub, read.clone())
                .await
                .map(|page| with_media_warnings(page, receipt.warnings))
        }
        SettingsHost::Remote(target) => {
            let catalog = HostCatalog::load()?;
            let (client, _, _) = connect(&catalog, &target.alias, Some(target.profile)).await?;
            let receipt = client.edit_host_media(request).await?;
            client
                .host_settings(read.clone())
                .await
                .map(|page| with_media_warnings(page, receipt.warnings))
                .map_err(anyhow::Error::from)
        }
    }
    .context("Media settings saved. Refresh to read the updated page.")?;
    Ok(Box::new(FlowHubPage::Settings(SettingsPage::Catalog {
        host: save.host,
        request: read,
        page,
    })))
}

pub(crate) async fn save_provider(save: SaveHostProvider) -> Result<Box<FlowHubPage>> {
    let request = save.edit;
    let read = save.read;
    let page = match &save.host {
        SettingsHost::Local => {
            let hub = atman_runtime::config_hub::ConfigHub::global()?;
            atman_daemon::edit_host_provider(hub.clone(), request).await?;
            atman_daemon::read_host_settings(hub, read.clone()).await
        }
        SettingsHost::Remote(target) => {
            let catalog = HostCatalog::load()?;
            let (client, _, _) = connect(&catalog, &target.alias, Some(target.profile)).await?;
            client.edit_host_provider(request).await?;
            client
                .host_settings(read.clone())
                .await
                .map_err(anyhow::Error::from)
        }
    }
    .context("Provider saved. Refresh to read the updated catalog.")?;
    Ok(Box::new(FlowHubPage::Settings(SettingsPage::Catalog {
        host: save.host,
        request: read,
        page,
    })))
}

pub(crate) async fn save_account(save: SaveHostAccount) -> Result<Box<FlowHubPage>> {
    let read = save.read;
    let page = match &save.host {
        SettingsHost::Local => {
            let lifecycle = tokio::task::spawn_blocking(|| -> Result<_> {
                let hub = atman_runtime::config_hub::ConfigHub::global()?;
                let registry =
                    atman_runtime::provider::ProviderRegistry::with_models(hub.models().clone());
                Ok(atman_runtime::ProviderLifecycle::new(hub, registry)?)
            })
            .await??;
            let hub = lifecycle.config_hub().clone();
            atman_daemon::edit_host_provider_account(lifecycle, save.edit).await?;
            atman_daemon::read_host_settings(hub, read.clone()).await
        }
        SettingsHost::Remote(target) => {
            let (client, _, _) =
                connect(&HostCatalog::load()?, &target.alias, Some(target.profile)).await?;
            client.edit_host_provider_account(save.edit).await?;
            client
                .host_settings(read.clone())
                .await
                .map_err(anyhow::Error::from)
        }
    }
    .context("Account updated. Refresh Settings to see the current state.")?;
    Ok(Box::new(FlowHubPage::Settings(SettingsPage::Catalog {
        host: save.host,
        request: read,
        page,
    })))
}
