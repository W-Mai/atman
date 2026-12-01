use super::*;
use crate::model_registry::ProviderConfig;

pub enum DefinitionChange<'a> {
    SaveModel(ModelConfigUpdate<'a>),
    RemoveModel(&'a str),
    SaveAlias {
        old_alias: Option<&'a str>,
        new_alias: &'a str,
        model: &'a str,
    },
    RemoveAlias(&'a str),
    DefaultModel(&'a str),
}

fn revision(doc: &toml_edit::DocumentMut) -> String {
    let mut definitions = toml_edit::DocumentMut::new();
    for key in ["models", "alias"] {
        if let Some(item) = doc.get(key) {
            definitions.insert(key, item.clone());
        }
    }
    blake3::hash(definitions.to_string().as_bytes())
        .to_hex()
        .to_string()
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
        let text = self.read_config_toml()?;
        let document = text
            .parse()
            .map_err(|_| ConfigError::Invalid("Invalid config.toml".into()))?;
        Ok((
            revision(&document),
            parse(&text, &document)?.unwrap_or_default(),
        ))
    }

    pub fn edit_model_definitions(
        &self,
        expected: Option<&str>,
        change: DefinitionChange<'_>,
    ) -> Result<(), ConfigError> {
        self.update_config_toml(|doc| {
            if expected.is_some_and(|r| r != revision(doc)) {
                return Err(ConfigError::Invalid(
                    "Model definitions changed. Reload the catalog.".into(),
                ));
            }
            match change {
                DefinitionChange::SaveModel(update) => {
                    validate_model_name(doc, update.old_name, update.name)?;
                    crate::model_registry::apply_model_config_update(doc, update)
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
