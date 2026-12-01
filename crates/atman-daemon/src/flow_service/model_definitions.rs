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
    let (revision, config) = tokio::task::spawn_blocking(move || hub.model_definitions()).await??;
    let query = request.query.trim().to_lowercase();
    let matches = |value: &str| query.is_empty() || value.to_lowercase().contains(&query);
    let mut rows: Vec<ModelDefinitionRow> = match request.section {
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
    let rows = rows.into_iter().skip(request.offset).take(48).collect();
    Ok(serde_json::to_value(ModelDefinitionsPage {
        flow: request.flow,
        scope,
        revision,
        section: request.section,
        query: request.query,
        offset: request.offset,
        rows,
        total,
    })?)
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
    let revision = request.revision.clone();
    let name = tokio::task::spawn_blocking(move || -> Result<String> {
        let (change, name) = match &request.change {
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
                    DefinitionChange::SaveModel(ModelConfigUpdate {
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
                    }),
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
    .await??;
    Ok(serde_json::to_value(ModelDefinitionReceipt {
        flow: request.flow,
        scope,
        name,
        observed_revision: request.revision,
    })?)
}
