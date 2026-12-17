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

async fn read_all_model_rows(
    client: &atman_client::HttpClient,
    section: atman_proto::hosts::HostSettingsSection,
) -> Result<(
    String,
    String,
    Vec<atman_proto::model_definitions::ModelDefinitionRow>,
)> {
    let mut offset = 0usize;
    let mut scope = String::new();
    let mut revision = String::new();
    let mut rows = Vec::new();
    loop {
        let page = client
            .host_settings(atman_proto::hosts::ReadHostSettingsRequest {
                section,
                query: String::new(),
                offset,
            })
            .await?;
        let catalog = match page {
            atman_proto::hosts::HostSettingsPage::Models { catalog }
            | atman_proto::hosts::HostSettingsPage::Aliases { catalog } => catalog,
            _ => bail!("Unexpected Host settings section response"),
        };
        if scope.is_empty() {
            scope = catalog.scope;
            revision = catalog.revision;
        }
        let batch_len = catalog.rows.len();
        rows.extend(catalog.rows);
        offset = offset.saturating_add(batch_len);
        if batch_len == 0 || offset >= catalog.total {
            break;
        }
    }
    Ok((scope, revision, rows))
}

async fn read_all_provider_rows(
    client: &atman_client::HttpClient,
) -> Result<(String, String, Vec<atman_proto::providers::ProviderRow>)> {
    let mut offset = 0usize;
    let mut scope = String::new();
    let mut revision = String::new();
    let mut rows = Vec::new();
    loop {
        let page = client
            .host_settings(atman_proto::hosts::ReadHostSettingsRequest {
                section: atman_proto::hosts::HostSettingsSection::Providers,
                query: String::new(),
                offset,
            })
            .await?;
        let atman_proto::hosts::HostSettingsPage::Providers { catalog } = page else {
            bail!("Unexpected Host providers settings response");
        };
        if scope.is_empty() {
            scope = catalog.scope;
            revision = catalog.revision;
        }
        let batch_len = catalog.rows.len();
        rows.extend(catalog.rows);
        offset = offset.saturating_add(batch_len);
        if batch_len == 0 || offset >= catalog.total {
            break;
        }
    }
    Ok((scope, revision, rows))
}

pub(crate) async fn read_snapshot(
    host_alias: String,
) -> Result<atman_tui::settings::RemoteHostSettingsSnapshot> {
    let catalog = HostCatalog::load()?;
    let (client, _, _) = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        connect(&catalog, &host_alias, None),
    )
    .await
    .context("Timed out connecting to Host")??;
    read_snapshot_from_client(&client, host_alias).await
}

async fn read_snapshot_from_client(
    client: &atman_client::HttpClient,
    host_alias: String,
) -> Result<atman_tui::settings::RemoteHostSettingsSnapshot> {
    let (providers_res, models_res, aliases_res) = tokio::try_join!(
        read_all_provider_rows(client),
        read_all_model_rows(client, atman_proto::hosts::HostSettingsSection::Models),
        read_all_model_rows(client, atman_proto::hosts::HostSettingsSection::Aliases),
    )?;
    let (p_scope, providers_revision, providers) = providers_res;
    let (m_scope, models_revision, models) = models_res;
    let (_, _, aliases) = aliases_res;
    let scope = if !m_scope.is_empty() {
        m_scope
    } else {
        p_scope
    };
    Ok(atman_tui::settings::RemoteHostSettingsSnapshot {
        host_alias,
        scope,
        models_revision,
        providers_revision,
        models,
        aliases,
        providers,
    })
}

fn proto_reasoning(
    reasoning: &atman_runtime::provider::ReasoningSelection,
) -> atman_proto::composer::ComposerReasoning {
    use atman_proto::composer::ComposerReasoning;
    use atman_runtime::provider::ReasoningSelection;
    match reasoning {
        ReasoningSelection::ProviderDefault => ComposerReasoning::ProviderDefault,
        ReasoningSelection::Disabled => ComposerReasoning::Disabled,
        ReasoningSelection::Auto { execution_mode } => ComposerReasoning::Auto {
            execution_mode: execution_mode.as_ref().map(ToString::to_string),
        },
        ReasoningSelection::Effort {
            effort,
            execution_mode,
        } => ComposerReasoning::Effort {
            effort: effort.to_string(),
            execution_mode: execution_mode.as_ref().map(ToString::to_string),
        },
        ReasoningSelection::BudgetTokens { tokens } => {
            ComposerReasoning::BudgetTokens { tokens: *tokens }
        }
    }
}

pub(crate) fn spawn_read_snapshot(
    host: String,
    request_id: u64,
    replies: atman_tui::control::ControlReplies,
) {
    let Some(replies) = replies.begin_publication() else {
        return;
    };
    tokio::spawn(async move {
        let result = read_snapshot(host.clone())
            .await
            .map(Box::new)
            .map_err(|error| format!("{error:#}"));
        let _ = replies.send(atman_tui::TuiCommand::RemoteSettingsLoaded {
            host,
            request_id,
            result,
        });
    });
}

pub(crate) fn spawn_mutate_remote_host(
    host: String,
    scope: String,
    revision: String,
    account_revision: Option<String>,
    mutation: atman_tui::RemoteHostMutation,
    replies: atman_tui::control::ControlReplies,
) {
    let Some(replies) = replies.begin_publication() else {
        return;
    };
    tokio::spawn(async move {
        let catalog = match HostCatalog::load() {
            Ok(catalog) => catalog,
            Err(error) => {
                send_remote_mutation_error(mutation, format!("{error:#}"), &replies);
                return;
            }
        };
        let client = match tokio::time::timeout(
            std::time::Duration::from_secs(10),
            connect(&catalog, &host, None),
        )
        .await
        {
            Ok(Ok((client, _, _))) => client,
            Ok(Err(error)) => {
                send_remote_mutation_error(mutation, format!("{error:#}"), &replies);
                return;
            }
            Err(_) => {
                send_remote_mutation_error(
                    mutation,
                    format!("Timed out connecting to Host {host}"),
                    &replies,
                );
                return;
            }
        };

        match mutation {
            atman_tui::RemoteHostMutation::Model(request) => {
                let change = match &request.action {
                    atman_tui::ModelMutation::Upsert {
                        old_name,
                        name,
                        model,
                        provider,
                        context_budget,
                        reasoning,
                        max_tokens,
                        api,
                        enabled,
                    } => atman_proto::model_definitions::ModelDefinitionChange::SaveModel {
                        original: old_name.clone(),
                        name: name.clone(),
                        model: model.clone(),
                        options: atman_proto::model_definitions::DefinitionOptions {
                            provider: provider.clone(),
                            api: api.map(|value| value.as_str().into()),
                            context_budget: Some(*context_budget),
                            max_tokens: *max_tokens,
                            reasoning: proto_reasoning(reasoning),
                            enabled: *enabled,
                        },
                    },
                    atman_tui::ModelMutation::Remove { name } => {
                        atman_proto::model_definitions::ModelDefinitionChange::RemoveModel {
                            name: name.clone(),
                        }
                    }
                };
                let outcome = client
                    .edit_host_model_definitions(
                        atman_proto::hosts::EditHostModelDefinitionsRequest {
                            scope,
                            revision,
                            change,
                        },
                    )
                    .await;
                let result = match outcome {
                    Ok(_) => {
                        if let Ok(snapshot) = read_snapshot_from_client(&client, host.clone()).await
                        {
                            let _ = replies.send(atman_tui::TuiCommand::RemoteSettingsLoaded {
                                host,
                                request_id: 0,
                                result: Ok(Box::new(snapshot)),
                            });
                        }
                        Ok(match &request.action {
                            atman_tui::ModelMutation::Upsert { name, .. } => {
                                atman_tui::ModelMutationSuccess::Saved { name: name.clone() }
                            }
                            atman_tui::ModelMutation::Remove { name } => {
                                atman_tui::ModelMutationSuccess::Removed { name: name.clone() }
                            }
                        })
                    }
                    Err(error) => Err(format!("{error:#}")),
                };
                let _ =
                    replies.send(atman_tui::TuiCommand::ModelMutationResult { request, result });
            }
            atman_tui::RemoteHostMutation::Alias(request) => {
                let change = match &request.action {
                    atman_tui::settings::SettingsMutation::CreateAlias { name, model } => Ok(
                        atman_proto::model_definitions::ModelDefinitionChange::SaveAlias {
                            original: None,
                            name: name.clone(),
                            model: model.clone(),
                        },
                    ),
                    atman_tui::settings::SettingsMutation::UpdateAlias {
                        original,
                        name,
                        model,
                    } => Ok(
                        atman_proto::model_definitions::ModelDefinitionChange::SaveAlias {
                            original: original.clone(),
                            name: name.clone(),
                            model: model.clone(),
                        },
                    ),
                    atman_tui::settings::SettingsMutation::RemoveAlias { name } => Ok(
                        atman_proto::model_definitions::ModelDefinitionChange::RemoveAlias {
                            name: name.clone(),
                        },
                    ),
                    atman_tui::settings::SettingsMutation::DefaultModel { model } => Ok(
                        atman_proto::model_definitions::ModelDefinitionChange::SetDefault {
                            name: model.clone(),
                        },
                    ),
                    _ => Err(format!(
                        "This setting cannot be edited on remote Host {host}"
                    )),
                };
                let result = match change {
                    Ok(change) => match client
                        .edit_host_model_definitions(
                            atman_proto::hosts::EditHostModelDefinitionsRequest {
                                scope,
                                revision,
                                change,
                            },
                        )
                        .await
                    {
                        Ok(receipt) => {
                            if let Ok(snapshot) =
                                read_snapshot_from_client(&client, host.clone()).await
                            {
                                let _ = replies.send(atman_tui::TuiCommand::RemoteSettingsLoaded {
                                    host: host.clone(),
                                    request_id: 0,
                                    result: Ok(Box::new(snapshot)),
                                });
                            }
                            Ok(format!("Updated {} on {host}", receipt.name))
                        }
                        Err(error) => Err(format!("{error:#}")),
                    },
                    Err(error) => Err(error),
                };
                let _ =
                    replies.send(atman_tui::TuiCommand::SettingsMutationResult { request, result });
            }
            atman_tui::RemoteHostMutation::Provider {
                request,
                had_key,
                endpoint_hidden,
            } => {
                let result: Result<atman_tui::ProviderMutationSuccess, String> = match &request
                    .action
                {
                    atman_tui::ProviderMutation::UpsertConfig {
                        name,
                        kind,
                        api_key,
                        api_key_env,
                        base_url,
                        max_tokens,
                        api,
                        max_tools,
                        reasoning_format,
                        enabled,
                        create,
                    } => {
                        let api_key_draft = if !*create && had_key && api_key.trim().is_empty() {
                            None
                        } else {
                            Some(api_key.trim().to_owned())
                        };
                        let base_url_draft =
                            if !*create && endpoint_hidden && base_url.trim().is_empty() {
                                None
                            } else {
                                Some(base_url.trim().to_owned())
                            };
                        let edit = atman_proto::providers::EditHostProviderRequest {
                            scope,
                            revision,
                            name: name.clone(),
                            change: atman_proto::providers::ProviderChange::Save {
                                draft: atman_proto::providers::ProviderDraft {
                                    create: *create,
                                    provider_type: kind.clone(),
                                    enabled: *enabled,
                                    api_key: api_key_draft,
                                    api_key_env: (!api_key_env.trim().is_empty())
                                        .then(|| api_key_env.trim().to_owned()),
                                    base_url: base_url_draft,
                                    api: api.map(|value| value.as_str().into()),
                                    reasoning_format: (!reasoning_format.trim().is_empty())
                                        .then(|| reasoning_format.trim().to_owned()),
                                    max_tokens: *max_tokens,
                                    max_tools: *max_tools,
                                },
                            },
                            prompt_cache_key: None,
                        };
                        client
                            .edit_host_provider(edit)
                            .await
                            .map(|_| atman_tui::ProviderMutationSuccess::ConfigSaved {
                                name: name.clone(),
                                created: *create,
                            })
                            .map_err(|error| format!("{error:#}"))
                    }
                    atman_tui::ProviderMutation::RemoveConfig { name } => {
                        let edit = atman_proto::providers::EditHostProviderRequest {
                            scope,
                            revision,
                            name: name.clone(),
                            change: atman_proto::providers::ProviderChange::Remove,
                            prompt_cache_key: None,
                        };
                        client
                            .edit_host_provider(edit)
                            .await
                            .map(|_| atman_tui::ProviderMutationSuccess::ConfigRemoved {
                                name: name.clone(),
                            })
                            .map_err(|error| format!("{error:#}"))
                    }
                    atman_tui::ProviderMutation::SetEnabled {
                        provider_id,
                        enabled,
                    } => {
                        let action = if *enabled {
                            atman_proto::providers::AccountAction::Enable
                        } else {
                            atman_proto::providers::AccountAction::Disable
                        };
                        client
                            .edit_host_provider_account(
                                atman_proto::providers::HostProviderAccountRequest {
                                    scope,
                                    id: provider_id.clone(),
                                    revision: account_revision.unwrap_or_default(),
                                    action,
                                },
                            )
                            .await
                            .map(|_| atman_tui::ProviderMutationSuccess::StateChanged {
                                provider_id: provider_id.clone(),
                                enabled: Some(*enabled),
                                change: Default::default(),
                                catalog: None,
                            })
                            .map_err(|error| format!("{error:#}"))
                    }
                    atman_tui::ProviderMutation::Refresh { provider_id } => client
                        .edit_host_provider_account(
                            atman_proto::providers::HostProviderAccountRequest {
                                scope,
                                id: provider_id.clone(),
                                revision: account_revision.unwrap_or_default(),
                                action: atman_proto::providers::AccountAction::Refresh,
                            },
                        )
                        .await
                        .map(|receipt| atman_tui::ProviderMutationSuccess::Refreshed {
                            provider_id: provider_id.clone(),
                            delta: atman_runtime::model_registry::CatalogDelta {
                                total: receipt.refreshed_models.unwrap_or(0),
                                ..Default::default()
                            },
                        })
                        .map_err(|error| format!("{error:#}")),
                    atman_tui::ProviderMutation::Remove { provider_id } => client
                        .edit_host_provider_account(
                            atman_proto::providers::HostProviderAccountRequest {
                                scope,
                                id: provider_id.clone(),
                                revision: account_revision.unwrap_or_default(),
                                action: atman_proto::providers::AccountAction::Remove,
                            },
                        )
                        .await
                        .map(|_| atman_tui::ProviderMutationSuccess::StateChanged {
                            provider_id: provider_id.clone(),
                            enabled: None,
                            change: Default::default(),
                            catalog: None,
                        })
                        .map_err(|error| format!("{error:#}")),
                    atman_tui::ProviderMutation::Login { .. } => Err(format!(
                        "Use Host Settings (:settings) to sign in on remote Host {host}"
                    )),
                    _ => Err(format!(
                        "This provider operation is unavailable on remote Host {host}"
                    )),
                };
                if result.is_ok()
                    && let Ok(snapshot) = read_snapshot_from_client(&client, host.clone()).await
                {
                    let _ = replies.send(atman_tui::TuiCommand::RemoteSettingsLoaded {
                        host,
                        request_id: 0,
                        result: Ok(Box::new(snapshot)),
                    });
                }
                let _ =
                    replies.send(atman_tui::TuiCommand::ProviderMutationResult { request, result });
            }
        }
    });
}

fn send_remote_mutation_error(
    mutation: atman_tui::RemoteHostMutation,
    error: String,
    replies: &atman_tui::control::ControlReplies,
) {
    match mutation {
        atman_tui::RemoteHostMutation::Model(request) => {
            let _ = replies.send(atman_tui::TuiCommand::ModelMutationResult {
                request,
                result: Err(error),
            });
        }
        atman_tui::RemoteHostMutation::Alias(request) => {
            let _ = replies.send(atman_tui::TuiCommand::SettingsMutationResult {
                request,
                result: Err(error),
            });
        }
        atman_tui::RemoteHostMutation::Provider { request, .. } => {
            let _ = replies.send(atman_tui::TuiCommand::ProviderMutationResult {
                request,
                result: Err(error),
            });
        }
    }
}

pub(crate) fn spawn_mutate_local_model(
    request: atman_tui::ModelMutationRequest,
    replies: atman_tui::control::ControlReplies,
) {
    let Some(replies) = replies.begin_publication() else {
        return;
    };
    tokio::spawn(async move {
        let action = request.action.clone();
        let result = tokio::task::spawn_blocking(move || {
            let config = atman_runtime::config_hub::ConfigHub::global()?;
            crate::execute_model_mutation(&config, &action)
        })
        .await
        .map_err(|error| error.to_string())
        .and_then(|res| res.map_err(|error| format!("{error:#}")));
        let _ = replies.send(atman_tui::TuiCommand::ModelMutationResult { request, result });
    });
}

pub(crate) fn spawn_mutate_local_provider(
    request: atman_tui::ProviderMutationRequest,
    replies: atman_tui::control::ControlReplies,
) {
    let Some(replies) = replies.begin_publication() else {
        return;
    };
    tokio::spawn(async move {
        let action = request.action.clone();
        let lifecycle = tokio::task::spawn_blocking(|| -> Result<_> {
            let hub = atman_runtime::config_hub::ConfigHub::global()?;
            let registry =
                atman_runtime::provider::ProviderRegistry::with_models(hub.models().clone());
            Ok(atman_runtime::ProviderLifecycle::new(hub, registry)?)
        })
        .await
        .map_err(|error| error.to_string())
        .and_then(|res| res.map_err(|error| format!("{error:#}")));
        let result = match lifecycle {
            Ok(lifecycle) => crate::execute_provider_mutation(&lifecycle, action)
                .await
                .map_err(|error| format!("{error:#}")),
            Err(error) => Err(error),
        };
        let _ = replies.send(atman_tui::TuiCommand::ProviderMutationResult { request, result });
    });
}
