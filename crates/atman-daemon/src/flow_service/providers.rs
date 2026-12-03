use super::*;
use atman_proto::{model_definitions::ModelDefinitionReceipt, providers::*};
use atman_runtime::{
    config_hub::{ConfigError, ProviderConfigUpdate},
    config_provider::{ConfigProviderAvailability as Availability, config_provider_availability},
    model_registry::{PROVIDER_PRESETS, ProviderEntry, config_provider_types},
};

fn public_endpoint(endpoint: &str) -> bool {
    reqwest::Url::parse(endpoint).is_ok_and(|u| {
        matches!(u.scheme(), "https" | "http")
            && u.username().is_empty()
            && u.password().is_none()
            && u.query().is_none()
            && u.fragment().is_none()
            && matches!(u.path(), "/" | "/v1" | "/v1/")
    })
}

pub(super) async fn page(service: &SessionService, request: ProviderQuery) -> Result<Value> {
    let (hub, scope, _) = config_scope(service, &request.flow).await?;
    let catalog = read_catalog(hub, scope, request.query, request.offset).await?;
    Ok(serde_json::to_value(ProviderPage {
        flow: request.flow,
        catalog,
    })?)
}

pub(super) async fn read_catalog(
    hub: atman_runtime::config_hub::ConfigHub,
    scope: String,
    query: String,
    offset: usize,
) -> Result<ProviderCatalog> {
    tokio::task::spawn_blocking(move || {
        let (revision, config) = hub.provider_definitions()?;
        let mut rows = Vec::new();
        let mut counts = std::collections::HashMap::<&str, usize>::new();
        for name in config.models.values().filter_map(|m| m.provider.as_deref()) {
            *counts.entry(name).or_default() += 1;
        }
        for (name, variable) in [
            ("Anthropic", "ANTHROPIC_API_KEY"),
            ("OpenAI", "OPENAI_API_KEY"),
        ] {
            if std::env::var(variable).is_ok() {
                rows.push(ProviderRow {
                    name: name.into(),
                    source: ProviderSource::Environment,
                    kind: variable.into(),
                    status: "Environment key".into(),
                    models: None,
                    account: None,
                    options: None,
                });
            }
        }
        for p in hub
            .load_auth()
            .map_err(|_| anyhow::anyhow!("Cannot read the sign-in catalog"))?
            .providers
        {
            let kind = serde_json::to_value(&p.kind)?;
            let account = ProviderAccount {
                revision: p.registration_revision(),
                configured_models: counts.get(p.id.as_str()).copied().unwrap_or(0),
                id: p.id,
                label: p.account,
                enabled: p.enabled,
            };
            rows.push(ProviderRow {
                name: p.name,
                source: ProviderSource::SignIn,
                kind: kind.as_str().unwrap_or_default().into(),
                status: if !p.enabled {
                    "Disabled"
                } else if p.model_cache.is_some() {
                    "Cached"
                } else {
                    "Active"
                }
                .into(),
                models: p.model_cache.map(|c| c.models.len()),
                account: Some(account),
                options: None,
            });
        }
        for (name, p) in config.providers {
            let status = match config_provider_availability(&p) {
                Availability::Available => "Available",
                Availability::Disabled => "Disabled",
                Availability::MissingCredential => "Missing credential",
                Availability::UnsupportedKind => "Unsupported type",
                Availability::InvalidConfiguration => "Invalid configuration",
                _ => "Unavailable",
            };
            let endpoint = p.base_url.filter(|url| !url.is_empty());
            let endpoint_hidden = endpoint.as_deref().is_some_and(|url| !public_endpoint(url));
            rows.push(ProviderRow {
                models: Some(counts.get(name.as_str()).copied().unwrap_or(0)),
                name,
                kind: p.kind,
                status: status.into(),
                source: ProviderSource::Config,
                account: None,
                options: Some(ProviderOptions {
                    has_key: p.api_key.is_some_and(|k| !k.is_empty()),
                    api_key_env: p.api_key_env,
                    base_url: endpoint.filter(|_| !endpoint_hidden),
                    endpoint_hidden,
                    api: p.api.map(|a| a.as_str().into()),
                    prompt_cache_key: p.prompt_cache_key,
                    reasoning_format: p.reasoning_format.map(|f| f.to_string()),
                    max_tokens: p.max_tokens,
                    max_tools: p.max_tools,
                    enabled: p.enabled.unwrap_or(true),
                }),
            });
        }
        let search = query.trim().to_lowercase();
        rows.retain(|row| {
            [row.name.as_str(), &row.kind, &row.status]
                .iter()
                .any(|s| s.to_lowercase().contains(&search))
        });
        rows.sort_by(|a, b| a.name.cmp(&b.name));
        let total = rows.len();
        let types = config_provider_types()
            .into_iter()
            .map(String::from)
            .collect();
        let presets = PROVIDER_PRESETS
            .iter()
            .filter(|p| p.provider_type != "codex")
            .map(|p| ProviderPreset {
                name: p.name.into(),
                kind: p.provider_type.into(),
                base_url: p.base_url.into(),
            })
            .collect();
        Ok(ProviderCatalog {
            scope,
            revision,
            query,
            offset,
            rows: rows.into_iter().skip(offset).take(48).collect(),
            total,
            types,
            presets,
        })
    })
    .await?
}

pub(super) fn validate_identity(
    scope: &str,
    revision: &str,
    name: &str,
) -> Result<(), JsonRpcError> {
    if scope.len() != 64
        || revision.len() != 64
        || name.trim().is_empty()
        || name.trim() != name
        || name.len() > 1024
        || name.chars().any(char::is_control)
    {
        return Err(JsonRpcError::invalid_params("Invalid provider identity"));
    }
    Ok(())
}

fn resolve_draft(
    hub: &atman_runtime::config_hub::ConfigHub,
    expected: &str,
    name: &str,
    draft: &ProviderDraft,
) -> Result<ProviderEntry> {
    let ProviderDraft {
        create,
        provider_type,
        enabled,
        api_key,
        api_key_env,
        base_url,
        api,
        reasoning_format,
        max_tokens,
        max_tools,
    } = draft;
    let (revision, config) = hub.provider_definitions()?;
    anyhow::ensure!(
        revision == expected,
        "Provider configuration changed. Reload the list."
    );
    let previous = config.providers.get(name);
    anyhow::ensure!(
        *create == previous.is_none(),
        "Provider registration changed. Reload the list."
    );
    anyhow::ensure!(
        config_provider_types().contains(&provider_type.as_str()),
        "Choose a supported provider type"
    );
    anyhow::ensure!(*max_tokens != Some(0), "Output limit must be positive");
    if let Some(value) = api_key_env.as_deref() {
        anyhow::ensure!(
            !value.is_empty()
                && !value.starts_with(|c: char| c.is_ascii_digit())
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_'),
            "Enter an environment variable name"
        );
    }
    if let Some(endpoint) = base_url.as_deref().filter(|s| !s.is_empty()) {
        anyhow::ensure!(
            reqwest::Url::parse(endpoint).is_ok_and(|url| matches!(url.scheme(), "https" | "http")
                && url.host().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()),
            "Enter an HTTP base URL without credentials, query or fragment"
        );
    }
    let previous_url = previous
        .and_then(|p| p.base_url.as_deref())
        .filter(|s| !s.is_empty());
    let endpoint = base_url
        .as_deref()
        .or(previous_url)
        .filter(|s| !s.is_empty());
    let saved_key = previous
        .and_then(|p| p.api_key.as_deref())
        .filter(|s| !s.is_empty());
    anyhow::ensure!(
        api_key.is_some()
            || saved_key.is_none()
            || (previous_url == endpoint && previous.is_some_and(|p| p.kind == *provider_type)),
        "Replace or clear the saved key before changing its destination"
    );
    anyhow::ensure!(
        api.is_none() || matches!(provider_type.as_str(), "openai" | "openai-compat"),
        "API selection is unavailable for this provider type"
    );
    Ok(ProviderEntry {
        name: name.to_owned(),
        kind: provider_type.clone(),
        enabled: Some(*enabled),
        api_key: api_key.as_deref().or(saved_key).map(str::to_owned),
        api_key_env: api_key_env.clone(),
        base_url: endpoint.map(str::to_owned),
        api: api
            .as_deref()
            .map(str::parse)
            .transpose()
            .map_err(|_| anyhow::anyhow!("Unknown API"))?,
        reasoning_format: reasoning_format
            .as_deref()
            .map(str::parse)
            .transpose()
            .map_err(|_| anyhow::anyhow!("Unknown reasoning format"))?,
        max_tokens: *max_tokens,
        max_tools: *max_tools,
        prompt_cache_key: previous.and_then(|p| p.prompt_cache_key),
    })
}

pub(super) async fn edit(service: &SessionService, request: ProviderEdit) -> Result<Value> {
    let (hub, scope, _) = config_scope(service, &request.flow).await?;
    anyhow::ensure!(scope == request.scope, "Configuration source changed");
    apply_edit(
        hub,
        request.revision.clone(),
        request.name.clone(),
        request.change,
        None,
    )
    .await?;
    Ok(serde_json::to_value(ModelDefinitionReceipt {
        flow: request.flow,
        scope,
        observed_revision: request.revision,
        name: request.name,
    })?)
}

pub(super) async fn apply_edit(
    hub: atman_runtime::config_hub::ConfigHub,
    revision: String,
    name: String,
    change: ProviderChange,
    prompt_cache_key: Option<bool>,
) -> Result<()> {
    tokio::task::spawn_blocking(move || {
        let name = name.as_str();
        let result = match change {
            ProviderChange::Remove => hub.remove_observed_provider(&revision, name),
            ProviderChange::Save { draft } => {
                let p = resolve_draft(&hub, &revision, name, &draft)?;
                hub.save_observed_provider(
                    &revision,
                    draft.create,
                    ProviderConfigUpdate {
                        name,
                        kind: &p.kind,
                        api_key: p.api_key.as_deref(),
                        api_key_env: p.api_key_env.as_deref(),
                        base_url: p.base_url.as_deref(),
                        api: p.api,
                        reasoning_format: p.reasoning_format,
                        max_tokens: p.max_tokens,
                        max_tools: p.max_tools,
                        prompt_cache_key: prompt_cache_key.or(p.prompt_cache_key),
                        enabled: draft.enabled,
                    },
                )
            }
        };
        result.map_err(|e| match e {
            ConfigError::Parse(_) => anyhow::anyhow!("Invalid config.toml"),
            e => anyhow::Error::new(e),
        })
    })
    .await?
}

pub(super) async fn lifecycle(
    state: &Arc<DaemonState>,
    service: &SessionService,
    flow: &FlowAddress,
    scope: &str,
) -> Result<atman_runtime::provider_lifecycle::ProviderLifecycle> {
    let (descriptor, worker) = config_target(service, flow).await?;
    let hub = execution::config(&descriptor)?;
    anyhow::ensure!(
        config_binding(&hub)? == scope,
        "Configuration source changed"
    );
    let project = worker.project().await?;
    let executor = service
        .executor(
            state,
            &descriptor,
            project.as_ref(),
            execution::launcher_home(state),
        )
        .await?;
    let lifecycle = executor
        .provider_lifecycle()
        .context("No provider management on this Flow")?;
    anyhow::ensure!(
        lifecycle.config_hub().source() == hub.source(),
        "Provider configuration changed"
    );
    Ok(lifecycle)
}

pub(super) async fn account(
    state: &Arc<DaemonState>,
    service: &SessionService,
    request: ProviderAccountRequest,
) -> Result<Value> {
    let lifecycle = lifecycle(state, service, &request.flow, &request.scope).await?;
    let refreshed_models =
        apply_account(&lifecycle, &request.id, &request.revision, request.action).await?;
    Ok(serde_json::to_value(ProviderAccountReceipt {
        request,
        refreshed_models,
    })?)
}

pub(super) async fn apply_account(
    lifecycle: &atman_runtime::ProviderLifecycle,
    id: &str,
    revision: &str,
    action: AccountAction,
) -> Result<Option<usize>> {
    use atman_runtime::oauth::create_supported_managed_oauth_provider;
    let hub = lifecycle.config_hub().clone();
    let (lookup_id, lookup_revision) = (id.to_owned(), revision.to_owned());
    let provider = tokio::task::spawn_blocking(move || -> Result<_> {
        hub.load_auth()
            .map_err(|_| anyhow::anyhow!("Cannot read the sign-in catalog"))?
            .providers
            .into_iter()
            .find(|p| p.id == lookup_id && p.registration_revision() == lookup_revision)
            .context("Sign-in changed. Reload the provider list.")
    })
    .await??;
    let refreshed_models = match action {
        AccountAction::Enable => {
            anyhow::ensure!(!provider.enabled, "This account is already enabled");
            let live =
                create_supported_managed_oauth_provider(&provider, lifecycle.config_hub().clone())?;
            lifecycle
                .enable_observed_provider(&provider.id, provider.kind, live, Some(revision))
                .await?;
            None
        }
        AccountAction::Refresh => {
            anyhow::ensure!(
                provider.enabled,
                "Enable the account before refreshing models"
            );
            let delta = lifecycle
                .refresh_observed_models(&provider.id, Some(revision))
                .await
                .map_err(|_| {
                    anyhow::anyhow!(
                        "Could not refresh this account’s models. Check the sign-in and try again."
                    )
                })?;
            Some(delta.total)
        }
        AccountAction::Remove | AccountAction::Disable => {
            let remove = action == AccountAction::Remove;
            anyhow::ensure!(
                remove || provider.enabled,
                "This account is already disabled"
            );
            let lifecycle = lifecycle.clone();
            let revision = revision.to_owned();
            tokio::task::spawn_blocking(move || {
                lifecycle.retire_observed_account(&provider.id, &revision, remove)
            })
            .await??;
            None
        }
    };
    Ok(refreshed_models)
}

pub(super) async fn test(
    state: &Arc<DaemonState>,
    service: &SessionService,
    request: ProviderProbe,
) -> Result<Value> {
    use atman_proto::model_definitions::ModelProbeReceipt;
    let (hub, scope, _) = config_scope(service, &request.flow).await?;
    anyhow::ensure!(scope == request.scope, "Configuration source changed");
    let (p, request) = tokio::task::spawn_blocking(move || -> Result<_> {
        let p = resolve_draft(&hub, &request.revision, &request.name, &request.draft)?;
        Ok((p, request))
    })
    .await??;
    let shutdown = state.shutdown_signal();
    let result = tokio::select! {
        biased;
        _ = shutdown.cancelled() => Err(atman_runtime::provider::model_probe::ProbeError::Cancelled),
        result = atman_runtime::config_provider::test_provider_endpoint(&request.name,p) => result,
    };
    Ok(serde_json::to_value(ModelProbeReceipt {
        flow: request.flow,
        scope,
        revision: request.revision,
        request_id: request.request_id,
        status: model_definitions::probe_status(result),
    })?)
}
