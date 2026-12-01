//! Mutate one local MCP registration without flattening unrelated or inherited settings.
use super::*;
use crate::{mcp::McpServerConfig, mcp_config};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Debug)]
pub struct McpConfigEntry {
    pub config: McpServerConfig,
    pub revision: String,
    pub json: bool,
    pub toml: bool,
}

struct Catalog {
    entries: BTreeMap<String, McpConfigEntry>,
    json: Value,
    toml: String,
}

impl ConfigHub {
    fn mcp_catalog(&self) -> Result<Catalog, ConfigError> {
        let toml = self.read_config_toml()?;
        let json_text = match std::fs::read_to_string(self.mcp_json_path()) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => "{}".into(),
            Err(e) => return Err(e.into()),
        };
        // Parse errors can include source lines and credentials. Writes must preserve a damaged file.
        let invalid_json = || ConfigError::Invalid("Invalid mcp_servers.json".into());
        let json: Value = serde_json::from_str(&json_text).map_err(|_| invalid_json())?;
        if !json.is_object() || json.get("mcpServers").is_some_and(|v| !v.is_object()) {
            return Err(invalid_json());
        }
        let base = mcp_config::decode_toml(&toml)
            .map_err(|_| ConfigError::Invalid("Invalid MCP configuration in config.toml".into()))?;
        let overrides = mcp_config::decode_json(&json_text).map_err(|_| invalid_json())?;
        let mut entries = BTreeMap::<String, McpConfigEntry>::new();
        for (config, from_json) in base
            .into_iter()
            .map(|c| (c, false))
            .chain(overrides.into_iter().map(|c| (c, true)))
        {
            let name = config.name.clone();
            let base = entries.get(&name);
            let has_toml = base.is_some_and(|e| e.toml) || !from_json;
            let value = if from_json {
                json["mcpServers"][&name].clone()
            } else {
                mcp_config::config_to_json_value(&config)
            };
            let mut hash = blake3::Hasher::new();
            hash.update(if from_json { b"json" } else { b"toml" });
            hash.update(name.as_bytes());
            if let Some(previous) = base {
                hash.update(previous.revision.as_bytes());
            }
            hash.update(value.to_string().as_bytes());
            entries.insert(
                name,
                McpConfigEntry {
                    config,
                    revision: hash.finalize().to_hex().to_string(),
                    json: from_json,
                    toml: has_toml,
                },
            );
        }
        Ok(Catalog {
            entries,
            json,
            toml,
        })
    }

    pub fn mcp_entries(&self) -> Result<Vec<McpConfigEntry>, ConfigError> {
        Ok(self.mcp_catalog()?.entries.into_values().collect())
    }

    /// Lookup, revision check and commit share the file lock with native configuration writers.
    pub fn change_mcp<T>(
        &self,
        original: &str,
        apply: impl FnOnce(Option<&McpConfigEntry>) -> Result<(Option<McpServerConfig>, T), ConfigError>,
    ) -> Result<T, ConfigError> {
        let _guard = CONFIG_WRITE_LOCK.lock().unwrap();
        let _file_lock = self.lock_config_file()?;
        let mut catalog = self.mcp_catalog()?;
        let previous = catalog.entries.get(original);
        let (next, result) = apply(previous)?;
        if let Some(next) = &next
            && next.name != original
            && catalog.entries.contains_key(&next.name)
        {
            return Err(ConfigError::NameConflict {
                domain: "MCP servers",
                name: next.name.clone(),
            });
        }
        // Same-name edits override TOML in JSON. A rename or removal of a TOML-only row must retire the original declaration.
        if previous.is_some_and(|e| !e.json) && next.as_ref().is_none_or(|c| c.name != original) {
            let mut doc: toml_edit::DocumentMut = catalog.toml.parse()?;
            edit_toml_registration(&mut doc, original, next.as_ref())?;
            let text = doc.to_string();
            model_scope::publish(self, &text, || self.write_config_toml(&text))?;
        } else {
            let servers = catalog
                .json
                .as_object_mut()
                .unwrap()
                .entry("mcpServers")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .unwrap();
            let previous_raw = servers.remove(original);
            if let Some(config) = next {
                let mut raw = previous_raw
                    .and_then(|v| v.as_object().cloned())
                    .unwrap_or_default();
                let before = previous
                    .filter(|e| e.json)
                    .map(|e| mcp_config::config_to_json_value(&e.config))
                    .unwrap_or_default();
                let after = mcp_config::config_to_json_value(&config);
                if let Some(before) = before.as_object() {
                    for key in before.keys().filter(|k| after.get(*k).is_none()) {
                        raw.remove(key);
                    }
                }
                for (key, value) in after.as_object().unwrap() {
                    if before.get(key) != Some(value) {
                        raw.insert(key.clone(), value.clone());
                    }
                }
                servers.insert(config.name, Value::Object(raw));
            }
            let json = serde_json::to_string_pretty(&catalog.json).expect("JSON value");
            write_sensitive_atomic(&self.mcp_json_path(), (json + "\n").as_bytes())?;
        }
        model_scope::notify_mcp(self);
        Ok(result)
    }

    pub fn upsert_mcp(&self, config: McpServerConfig) -> Result<(), ConfigError> {
        self.change_mcp(&config.name.clone(), |_| Ok((Some(config), ())))
    }

    pub fn replace_mcp(&self, name: &str, config: McpServerConfig) -> Result<(), ConfigError> {
        self.change_mcp(name, |entry| {
            present(entry)?;
            Ok((Some(config), ()))
        })
    }

    pub fn toggle_mcp(&self, name: &str) -> Result<bool, ConfigError> {
        self.change_mcp(name, |entry| {
            let mut config = present(entry)?.config.clone();
            config.disabled = !config.disabled;
            let disabled = config.disabled;
            Ok((Some(config), disabled))
        })
    }

    pub fn remove_mcp(&self, name: &str) -> Result<(), ConfigError> {
        self.change_mcp(name, |entry| {
            present(entry)?;
            Ok((None, ()))
        })
    }
}

fn present(entry: Option<&McpConfigEntry>) -> Result<&McpConfigEntry, ConfigError> {
    entry.ok_or_else(|| ConfigError::Invalid("MCP server not found".into()))
}

fn edit_toml_registration(
    doc: &mut toml_edit::DocumentMut,
    original: &str,
    next: Option<&McpServerConfig>,
) -> Result<(), ConfigError> {
    let invalid = || ConfigError::Invalid("Invalid MCP declarations in config.toml".into());
    let mut item = doc.get("mcp").cloned().ok_or_else(invalid)?;
    let inline = item.is_array();
    let mut rows = item.into_array_of_tables().map_err(|_| invalid())?;
    let mut matched = false;
    for index in (0..rows.len()).rev() {
        let row = rows.get_mut(index).unwrap();
        if row.get("name").and_then(toml_edit::Item::as_str) != Some(original) {
            continue;
        }
        if let Some(config) = next.filter(|_| !matched) {
            let mut fields: Map<String, Value> = mcp_config::config_to_json_value(config)
                .as_object()
                .unwrap()
                .clone();
            fields.insert("name".into(), config.name.clone().into());
            fields.insert("tier".into(), (config.tier as u8).into());
            if let Some(kind) = fields.remove("type") {
                fields.insert("transport".into(), kind);
            }
            if let Some(token) = fields.remove("authToken") {
                fields.insert("auth_token".into(), token);
            }
            for key in [
                "name",
                "transport",
                "tier",
                "disabled",
                "args",
                "command",
                "env",
                "headers",
                "url",
                "auth_token",
                "timeout_ms",
            ] {
                row.remove(key);
            }
            let encoded = toml::to_string(&fields).map_err(|_| invalid())?;
            row.extend(encoded.parse::<toml_edit::DocumentMut>()?.into_table());
        } else {
            rows.remove(index);
        }
        matched = true;
    }
    if !matched {
        return Err(invalid());
    }
    item = toml_edit::Item::ArrayOfTables(rows);
    if inline {
        item = toml_edit::Item::Value(item.into_value().map_err(|_| invalid())?);
    }
    doc["mcp"] = item;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_only_changes_the_selected_registration_and_checks_its_revision_under_lock() {
        let dir = tempfile::tempdir().unwrap();
        let hub = ConfigHub::from_config_dir(dir.path());
        std::fs::write(
            hub.config_toml_path(),
            "[[mcp]]\nname='base'\ncommand='old'\n",
        )
        .unwrap();
        let original = r#"{"other":{"keep":1},"mcpServers":{"base":{"command":"override","opaque":true},"second":{"command":"second","opaque":[1]}}}"#;
        std::fs::write(hub.mcp_json_path(), original).unwrap();
        let first = hub.mcp_entries().unwrap().remove(0);
        assert!(first.json && first.toml);
        assert!(hub.toggle_mcp("base").unwrap());
        assert!(
            hub.change_mcp("base", |current| {
                if current.unwrap().revision != first.revision {
                    return Err(ConfigError::Invalid("stale".into()));
                }
                Ok((None, ()))
            })
            .is_err()
        );
        let current: Value =
            serde_json::from_str(&std::fs::read_to_string(hub.mcp_json_path()).unwrap()).unwrap();
        assert_eq!(current["mcpServers"]["base"]["opaque"], true);
        assert_eq!(current["mcpServers"]["second"]["opaque"], json!([1]));
        assert_eq!(current["other"]["keep"], 1);
        hub.remove_mcp("base").unwrap();
        let base = hub.mcp_entries().unwrap().remove(0);
        assert!(!base.json && base.toml);
        let mut config = base.config;
        assert_eq!(config.command, "old");
        config.name = "renamed".into();
        hub.replace_mcp("base", config).unwrap();
        hub.remove_mcp("renamed").unwrap();
        assert_eq!(hub.mcp_entries().unwrap().len(), 1);
        std::fs::write(hub.mcp_json_path(), "{invalid").unwrap();
        assert!(hub.remove_mcp("second").is_err());
        assert_eq!(
            std::fs::read_to_string(hub.mcp_json_path()).unwrap(),
            "{invalid"
        );
    }
}
