use super::*;
use crate::model_registry::ProviderConfig;

pub enum DefinitionChange<'a> {
    SaveModel(Box<ModelConfigUpdate<'a>>),
    RemoveModel(&'a str),
    SaveAlias {
        old_alias: Option<&'a str>,
        new_alias: &'a str,
        model: &'a str,
    },
    RemoveAlias(&'a str),
    DefaultModel(&'a str),
}

enum Catalog {
    Models,
    Providers,
}

fn revision(doc: &toml_edit::DocumentMut, catalog: Catalog) -> String {
    let mut definitions = toml_edit::DocumentMut::new();
    let keys: &[&str] = match catalog {
        Catalog::Models => &["models", "alias"],
        Catalog::Providers => &["providers"],
    };
    for &key in keys {
        if let Some(item) = doc.get(key) {
            definitions.insert(key, item.clone());
        }
    }
    let text = definitions.to_string();
    // A revision for secret-bearing registrations must not be an offline credential verifier.
    static KEY: std::sync::LazyLock<[u8; 32]> = std::sync::LazyLock::new(rand::random);
    match catalog {
        Catalog::Models => blake3::hash(text.as_bytes()),
        Catalog::Providers => blake3::keyed_hash(&KEY, text.as_bytes()),
    }
    .to_hex()
    .to_string()
}

pub(super) fn check_provider_revision(
    doc: &toml_edit::DocumentMut,
    expected: Option<&str>,
) -> Result<(), ConfigError> {
    if expected.is_some_and(|r| r != revision(doc, Catalog::Providers)) {
        return Err(ConfigError::Invalid(
            "Provider configuration changed. Reload the list.".into(),
        ));
    }
    Ok(())
}

pub(super) fn parse(
    text: &str,
    document: &toml_edit::DocumentMut,
) -> Result<Option<ProviderConfig>, ConfigError> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    if document.get("providers").is_none()
        && document.get("models").is_none()
        && document.get("alias").is_none()
    {
        return Ok(None);
    }
    let has_model_entries = ["providers", "models", "alias"].iter().any(|section| {
        document
            .get(section)
            .and_then(toml_edit::Item::as_table)
            .is_some_and(|table| !table.is_empty())
    });
    if !has_model_entries {
        return Ok(None);
    }
    crate::model_registry::parse_config(text)
        .ok_or_else(|| ConfigError::Invalid("invalid model configuration".into()))
        .map(Some)
}

impl ConfigHub {
    pub fn model_definitions(&self) -> Result<(String, ProviderConfig), ConfigError> {
        self.read_definitions(Catalog::Models)
    }

    pub fn provider_definitions(&self) -> Result<(String, ProviderConfig), ConfigError> {
        self.read_definitions(Catalog::Providers)
    }

    fn read_definitions(&self, catalog: Catalog) -> Result<(String, ProviderConfig), ConfigError> {
        let text = self.read_config_toml()?;
        let document = text
            .parse()
            .map_err(|_| ConfigError::Invalid("Invalid config.toml".into()))?;
        Ok((
            revision(&document, catalog),
            parse(&text, &document)?.unwrap_or_default(),
        ))
    }

    pub fn edit_model_definitions(
        &self,
        expected: Option<&str>,
        change: DefinitionChange<'_>,
    ) -> Result<(), ConfigError> {
        self.update_config_toml(|doc| {
            if expected.is_some_and(|r| r != revision(doc, Catalog::Models)) {
                return Err(ConfigError::Invalid(
                    "Model definitions changed. Reload the catalog.".into(),
                ));
            }
            match change {
                DefinitionChange::SaveModel(update) => {
                    validate_model_name(doc, update.old_name, update.name)?;
                    crate::model_registry::apply_model_config_update(doc, *update)
                        .map_err(|error| ConfigError::Invalid(error.to_string()))
                }
                DefinitionChange::RemoveModel(name) => {
                    let aliases = table_entries(doc, "alias")?;
                    let mut dependents = aliases
                        .into_iter()
                        .filter_map(|(alias, entry)| {
                            (entry.get("model").and_then(toml_edit::Item::as_str) == Some(name))
                                .then_some(alias)
                        })
                        .collect::<Vec<_>>();
                    dependents.sort();
                    if !dependents.is_empty() {
                        return Err(ConfigError::Invalid(format!(
                            "model `{name}` is referenced by aliases: {}",
                            dependents.join(", ")
                        )));
                    }
                    let models = required_table_mut(doc, "models")?;
                    if models.remove(name).is_none() {
                        return Err(ConfigError::Invalid(format!(
                            "config model `{name}` does not exist"
                        )));
                    }
                    Ok(())
                }
                DefinitionChange::SaveAlias {
                    old_alias,
                    new_alias,
                    model,
                } => {
                    validate_alias_name(doc, old_alias, new_alias)?;
                    if doc.get("alias").is_none() {
                        doc.insert("alias", toml_edit::Item::Table(toml_edit::Table::new()));
                    }
                    let aliases = doc
                        .get_mut("alias")
                        .and_then(toml_edit::Item::as_table_mut)
                        .ok_or_else(|| ConfigError::Invalid("alias is not a table".into()))?;
                    if let Some(old) = old_alias.filter(|old| *old != new_alias) {
                        aliases.remove(old);
                    }
                    let mut entry = toml_edit::Table::new();
                    entry.insert("model", toml_edit::value(model));
                    aliases.insert(new_alias, toml_edit::Item::Table(entry));
                    Ok(())
                }
                DefinitionChange::RemoveAlias(alias) => {
                    let Some(aliases) = doc.get_mut("alias") else {
                        return Err(ConfigError::Invalid(format!(
                            "config alias `{alias}` does not exist"
                        )));
                    };
                    let aliases = aliases
                        .as_table_mut()
                        .ok_or_else(|| ConfigError::Invalid("alias is not a table".into()))?;
                    if aliases.remove(alias).is_none() {
                        return Err(ConfigError::Invalid(format!(
                            "config alias `{alias}` does not exist"
                        )));
                    }
                    Ok(())
                }
                DefinitionChange::DefaultModel(model) => bind_default_model_document(doc, model),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_revision_fences_stale_secrets_and_preserves_unedited_fields() {
        let dir = tempfile::tempdir().unwrap();
        let hub = ConfigHub::from_config_dir(dir.path());
        std::fs::write(
            hub.config_toml_path(),
            "[providers.sample]\nkind='openai-compat'\napi_key='first'\nextra='retained'\n",
        )
        .unwrap();
        let (old, _) = hub.provider_definitions().unwrap();
        let update = ProviderConfigUpdate {
            name: "sample",
            kind: "openai-compat",
            api_key: Some("second"),
            api_key_env: None,
            base_url: None,
            api: None,
            max_tokens: None,
            max_tools: None,
            reasoning_format: None,
            prompt_cache_key: None,
            enabled: true,
        };
        hub.upsert_provider(update).unwrap();
        assert!(hub.remove_observed_provider(&old, "sample").is_err());
        assert!(hub.save_observed_provider(&old, false, update).is_err());
        let (revision, current) = hub.provider_definitions().unwrap();
        assert_eq!(
            current.providers["sample"].api_key.as_deref(),
            Some("second")
        );
        hub.set_math_rendering_enabled(false).unwrap();
        hub.save_observed_provider(
            &revision,
            false,
            ProviderConfigUpdate {
                enabled: false,
                ..update
            },
        )
        .unwrap();
        assert!(hub.read_config_toml().unwrap().contains("retained"));
    }

    #[test]
    fn catalog_revision_tracks_definitions_across_native_and_web_edits() {
        let dir = tempfile::tempdir().unwrap();
        let hub = ConfigHub::from_config_dir(dir.path());
        std::fs::write(
            hub.config_toml_path(),
            "[models.base]\nmodel = 'vendor/base'\n",
        )
        .unwrap();
        let (original, _) = hub.model_definitions().unwrap();
        hub.set_math_rendering_enabled(false).unwrap();
        hub.edit_model_definitions(
            Some(&original),
            DefinitionChange::SaveAlias {
                old_alias: None,
                new_alias: "review",
                model: "base",
            },
        )
        .unwrap();
        let (edited, config) = hub.model_definitions().unwrap();
        assert_ne!(original, edited);
        assert_eq!(config.aliases["review"].model, "base");
        hub.update_alias(Some("review"), "review", "other").unwrap();
        assert!(
            hub.edit_model_definitions(Some(&edited), DefinitionChange::RemoveAlias("review"))
                .is_err()
        );
        assert_eq!(
            hub.model_definitions().unwrap().1.aliases["review"].model,
            "other"
        );
        assert!(!hub.math_rendering_enabled().unwrap());
    }
}
