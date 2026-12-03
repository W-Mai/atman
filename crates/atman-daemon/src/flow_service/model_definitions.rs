use super::*;
use atman_proto::model_definitions::*;
use atman_runtime::{
    config_hub::DefinitionChange,
    model_registry::{ModelConfigUpdate, reasoning_selection},
};

pub(super) async fn page(
    service: &SessionService,
    request: ModelDefinitionsQuery,
) -> Result<Value> {
    let (hub, scope, _) = config_scope(service, &request.flow).await?;
    let catalog = read_catalog(hub, scope, request.section, request.query, request.offset).await?;
    Ok(serde_json::to_value(ModelDefinitionsPage {
        flow: request.flow,
        catalog,
    })?)
}

pub(super) async fn read_catalog(
    hub: atman_runtime::config_hub::ConfigHub,
    scope: String,
    section: DefinitionSection,
    query: String,
    offset: usize,
) -> Result<ModelDefinitionsCatalog> {
    let (revision, config) = tokio::task::spawn_blocking(move || hub.model_definitions()).await??;
    let search = query.trim().to_lowercase();
    let matches = |value: &str| search.is_empty() || value.to_lowercase().contains(&search);
    let mut rows: Vec<ModelDefinitionRow> = match section {
        DefinitionSection::Models => config
            .models
            .into_iter()
            .filter(|(name, m)| {
                matches(name) || matches(&m.model) || m.provider.as_deref().is_some_and(matches)
            })
            .map(|(name, m)| {
                let reasoning = composer::reasoning(reasoning_selection(&m));
                ModelDefinitionRow {
                    name,
                    model: m.model,
                    options: Some(DefinitionOptions {
                        provider: m.provider,
                        api: m.api.map(|a| a.as_str().into()),
                        context_budget: m.context_budget,
                        max_tokens: m.max_tokens,
                        enabled: m.enabled.unwrap_or(true),
                        reasoning,
                    }),
                }
            })
            .collect(),
        DefinitionSection::Aliases => config
            .aliases
            .into_iter()
            .filter(|(name, a)| matches(name) || matches(&a.model))
            .map(|(name, a)| ModelDefinitionRow {
                name,
                model: a.model,
                options: None,
            })
            .collect(),
    };
    rows.sort_by(|a, b| a.name.cmp(&b.name));
    let total = rows.len();
    let rows = rows.into_iter().skip(offset).take(48).collect();
    Ok(ModelDefinitionsCatalog {
        scope,
        revision,
        section,
        query,
        offset,
        rows,
        total,
    })
}

fn identity(name: &str) -> Result<&str> {
    anyhow::ensure!(
        name == name.trim()
            && !name.is_empty()
            && name.len() <= 1024
            && !name.chars().any(char::is_control),
        "Enter a valid model or alias name"
    );
    Ok(name)
}

pub(super) async fn edit(service: &SessionService, request: ModelDefinitionEdit) -> Result<Value> {
    let (hub, scope, _) = config_scope(service, &request.flow).await?;
    anyhow::ensure!(scope == request.scope, "Configuration source changed");
    let name = apply_edit(hub, request.revision.clone(), request.change).await?;
    Ok(serde_json::to_value(ModelDefinitionReceipt {
        flow: request.flow,
        scope,
        name,
        observed_revision: request.revision,
    })?)
}

pub(super) async fn apply_edit(
    hub: atman_runtime::config_hub::ConfigHub,
    revision: String,
    change: ModelDefinitionChange,
) -> Result<String> {
    tokio::task::spawn_blocking(move || -> Result<String> {
        let (change, name) = match &change {
            ModelDefinitionChange::SaveModel {
                original,
                name,
                model,
                options: o,
            } => {
                let budget = o.context_budget.unwrap_or(32768);
                anyhow::ensure!(
                    (1..=i64::MAX as u64).contains(&budget) && o.max_tokens != Some(0),
                    "Token limits must be positive integers"
                );
                let reasoning =
                    composer::core_reasoning(o.reasoning.clone()).map_err(anyhow::Error::msg)?;
                anyhow::ensure!(
                    !matches!(
                        reasoning,
                        atman_runtime::provider::ReasoningSelection::BudgetTokens { tokens: 0 }
                    ),
                    "Reasoning budget must be positive"
                );
                let api = o
                    .api
                    .as_deref()
                    .map(str::parse)
                    .transpose()
                    .map_err(anyhow::Error::msg)?;
                (
                    DefinitionChange::SaveModel(Box::new(ModelConfigUpdate {
                        old_name: original.as_deref().map(identity).transpose()?,
                        name: identity(name)?,
                        model: identity(if model.is_empty() { name } else { model })?,
                        provider: o.provider.as_deref().map(identity).transpose()?,
                        api,
                        context_budget: budget,
                        max_tokens: o.max_tokens,
                        enabled: o.enabled,
                        reasoning,
                        capabilities: None,
                        image_detail: None,
                    })),
                    name,
                )
            }
            ModelDefinitionChange::SaveAlias {
                original,
                name,
                model,
            } => (
                DefinitionChange::SaveAlias {
                    old_alias: original.as_deref().map(identity).transpose()?,
                    new_alias: identity(name)?,
                    model: identity(model)?,
                },
                name,
            ),
            ModelDefinitionChange::RemoveModel { name } => {
                (DefinitionChange::RemoveModel(identity(name)?), name)
            }
            ModelDefinitionChange::RemoveAlias { name } => {
                (DefinitionChange::RemoveAlias(identity(name)?), name)
            }
            ModelDefinitionChange::SetDefault { name } => {
                (DefinitionChange::DefaultModel(identity(name)?), name)
            }
        };
        hub.edit_model_definitions(Some(&revision), change)
            .map_err(|e| match e {
                atman_runtime::config_hub::ConfigError::Parse(_) => {
                    anyhow::anyhow!("Invalid config.toml")
                }
                e => anyhow::Error::new(e),
            })?;
        Ok(name.clone())
    })
    .await?
}

pub(super) async fn test(
    state: &Arc<DaemonState>,
    service: &SessionService,
    request: ModelProbeRequest,
) -> Result<Value> {
    use atman_runtime::provider::model_probe::{DraftModelProbe, test_model_endpoint};

    let provider = identity(&request.provider)?;
    let model = identity(&request.model)?;
    let original = request.original.as_deref().map(identity).transpose()?;
    let api = request
        .api
        .as_deref()
        .map(str::parse)
        .transpose()
        .map_err(|_| anyhow::anyhow!("Invalid model API"))?;
    let reasoning = composer::core_reasoning(request.reasoning)
        .map_err(|_| anyhow::anyhow!("Invalid reasoning selection"))?;
    let (descriptor, worker) = config_target(service, &request.flow).await?;
    let hub = execution::config(&descriptor)?;
    let scope = config_binding(&hub)?;
    anyhow::ensure!(scope == request.scope, "Configuration source changed");
    let (revision, config) = tokio::task::spawn_blocking(move || hub.model_definitions())
        .await?
        .map_err(|_| anyhow::anyhow!("Could not read model definitions"))?;
    anyhow::ensure!(
        revision == request.revision
            && original.is_none_or(|name| config.models.contains_key(name)),
        "Model definitions changed. Reload the list."
    );
    let project = worker.project().await?;
    let executor = service
        .executor(
            state,
            &descriptor,
            project.as_ref(),
            execution::launcher_home(state),
        )
        .await
        .map_err(|_| anyhow::anyhow!("The Flow's provider registry is unavailable"))?;
    let result = test_model_endpoint(
        &executor.providers,
        DraftModelProbe {
            identity: original,
            provider,
            model,
            api,
            max_tokens: request.max_tokens,
            reasoning: &reasoning,
        },
        &state.shutdown_signal(),
    )
    .await;
    Ok(serde_json::to_value(ModelProbeReceipt {
        flow: request.flow,
        scope,
        revision,
        request_id: request.request_id,
        status: probe_status(result),
    })?)
}

pub(super) fn probe_status(
    result: Result<String, atman_runtime::provider::model_probe::ProbeError>,
) -> ModelProbeStatus {
    use atman_runtime::provider::model_probe::ProbeError;
    // Native diagnostics can contain endpoints and provider response bodies. Only return the outcome to the browser.
    match result {
        Ok(_) => ModelProbeStatus::Accepted,
        Err(ProbeError::Reasoning(_)) => ModelProbeStatus::UnsupportedReasoning,
        Err(ProbeError::Unavailable(_)) => ModelProbeStatus::Unavailable,
        Err(ProbeError::Failed(_)) => ModelProbeStatus::Failed,
        Err(ProbeError::TimedOut(_)) => ModelProbeStatus::TimedOut,
        Err(ProbeError::Cancelled) => ModelProbeStatus::Cancelled,
    }
}
