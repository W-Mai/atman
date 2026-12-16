//! `hosts.toml` configuration model, validation, and atomic file-locked CRUD.

use std::{
    fs::OpenOptions,
    io,
    net::IpAddr,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    ssh_config,
    ssh_tunnel::{SshEndpoint, SshTunnelSpec},
};

pub(crate) const LOCAL_ALIAS: &str = "local";

/// One configured remote Host record in `hosts.toml`.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ConfiguredHostEntry {
    pub alias: String,
    pub endpoint: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub token_env: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_cert: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_proxy: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_start: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_atman: Option<String>,
}

pub fn default_hosts_path() -> Result<PathBuf> {
    Ok(crate::storage::config_dir()?.join("hosts.toml"))
}

pub fn resolve_hosts_path(override_path: Option<&Path>) -> Result<PathBuf> {
    match override_path {
        Some(path) => Ok(path.to_path_buf()),
        None => default_hosts_path(),
    }
}

pub fn is_valid_host_alias(name: &str) -> bool {
    !name.eq_ignore_ascii_case(LOCAL_ALIAS)
        && !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

pub fn validate_host_entry(entry: &ConfiguredHostEntry) -> Result<()> {
    ensure!(
        is_valid_host_alias(&entry.alias),
        "Invalid Host alias {:?} (1-64 ASCII letters, digits, '-' or '_', not 'local')",
        entry.alias
    );
    let endpoint = entry.endpoint.trim();
    ensure!(!endpoint.is_empty(), "Host endpoint cannot be empty");
    if SshEndpoint::is_ssh_url(endpoint) {
        let parsed = SshEndpoint::parse(endpoint)?;
        SshTunnelSpec::new(
            parsed,
            entry.remote_port,
            entry.auto_start,
            entry.remote_atman.clone(),
        )?;
        if !entry.token_env.is_empty() {
            validate_env_name(&entry.alias, &entry.token_env)?;
        }
    } else {
        let url = parse_http_endpoint(endpoint)?;
        if !entry.token_env.is_empty() {
            validate_env_name(&entry.alias, &entry.token_env)?;
        } else if !is_loopback_url(&url) {
            bail!(
                "Host {} uses HTTPS and requires `token_env` (environment variable holding the operator bearer token)",
                entry.alias
            );
        }
    }
    Ok(())
}

fn validate_env_name(alias: &str, name: &str) -> Result<()> {
    ensure!(
        name.bytes()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_'),
        "Host {alias} has an invalid token_env variable name `{name}`"
    );
    Ok(())
}

pub(super) fn is_loopback_url(url: &Url) -> bool {
    url.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    })
}

pub(super) fn parse_http_endpoint(raw: &str) -> Result<Url> {
    let mut url = Url::parse(raw)
        .context("Expected an absolute Host URL (ssh://, https://, or loopback http://)")?;
    let loopback = is_loopback_url(&url);
    ensure!(
        url.scheme() == "https" || (url.scheme() == "http" && loopback),
        "Remote Hosts require ssh:// or https://; plain http:// is only allowed on loopback"
    );
    ensure!(
        url.username().is_empty() && url.password().is_none(),
        "Host endpoint must not embed credentials"
    );
    ensure!(
        url.query().is_none() && url.fragment().is_none(),
        "Host endpoint cannot contain a query or fragment"
    );
    if !url.path().ends_with('/') {
        let mut path = url.path().to_owned();
        path.push('/');
        url.set_path(&path);
    }
    Ok(url)
}

pub(super) fn read_token_env(alias: &str, token_env: &str) -> Result<String> {
    let value = std::env::var(token_env).with_context(|| {
        format!("Host `{alias}` requires environment variable `{token_env}` to be set")
    })?;
    ensure!(
        !value.is_empty() && value.bytes().all(|c| c.is_ascii_graphic()),
        "Host `{alias}` token env `{token_env}` is empty or contains invalid characters"
    );
    Ok(value)
}

fn read_hosts_text(path: &Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(err) => Err(err).with_context(|| format!("read {}", path.display())),
    }
}

/// Load a configured Host by alias from `hosts.toml`. If not registered, checks `~/.ssh/config`
/// so the returned error guides the agent to call `host.add`.
pub fn load_host_entry_at(path: &Path, alias: &str) -> Result<ConfiguredHostEntry> {
    let alias = alias.trim();
    ensure!(
        is_valid_host_alias(alias),
        "Invalid remote host alias `{alias}`"
    );
    let text = read_hosts_text(path)?;
    if !text.trim().is_empty() {
        let root: toml::Table = toml::from_str(&text)
            .map_err(|_| anyhow!("Invalid hosts.toml at {}", path.display()))?;
        if let Some(entry_val) = root
            .get("hosts")
            .and_then(toml::Value::as_table)
            .and_then(|hosts| hosts.get(alias))
            .and_then(toml::Value::as_table)
        {
            let endpoint = entry_val
                .get("endpoint")
                .and_then(toml::Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_owned();
            let entry = ConfiguredHostEntry {
                alias: alias.to_owned(),
                endpoint,
                token_env: entry_val
                    .get("token_env")
                    .and_then(toml::Value::as_str)
                    .unwrap_or_default()
                    .trim()
                    .to_owned(),
                ca_cert: entry_val
                    .get("ca_cert")
                    .and_then(toml::Value::as_str)
                    .map(str::to_owned),
                no_proxy: entry_val.get("no_proxy").and_then(toml::Value::as_bool),
                remote_port: entry_val
                    .get("remote_port")
                    .and_then(toml::Value::as_integer)
                    .and_then(|n| u16::try_from(n).ok()),
                auto_start: entry_val.get("auto_start").and_then(toml::Value::as_bool),
                remote_atman: entry_val
                    .get("remote_atman")
                    .and_then(toml::Value::as_str)
                    .map(str::to_owned),
            };
            validate_host_entry(&entry)?;
            return Ok(entry);
        }
    }
    let ssh_hosts = ssh_config::scan_default_ssh_config();
    if let Some(ssh) = ssh_hosts.into_iter().find(|h| {
        h.alias == alias || ssh_config::suggest_host_alias(&h.alias).as_deref() == Some(alias)
    }) {
        bail!(
            "Remote host `{alias}` is not registered in hosts.toml yet, but SSH host `{}` ({}) was found in ~/.ssh/config. Call `host.add(ssh_alias: \"{}\")` to register it (prompts the user once).",
            ssh.alias,
            ssh.display_target(),
            ssh.alias
        );
    }
    bail!(
        "Remote host `{alias}` is not registered in hosts.toml. Call `host.list` to see configured/SSH hosts or `host.add` to register one."
    )
}

/// Atomically save or update one remote Host entry in `hosts.toml` using the shared `.hosts.toml.lock`.
pub fn save_host_entry_at(
    path: &Path,
    mut entry: ConfiguredHostEntry,
    overwrite: bool,
) -> Result<(ConfiguredHostEntry, bool)> {
    entry.alias = entry.alias.trim().to_owned();
    entry.endpoint = entry.endpoint.trim().to_owned();
    entry.token_env = entry.token_env.trim().to_owned();
    validate_host_entry(&entry)?;

    let dir = path
        .parent()
        .context("hosts.toml has no parent directory")?;
    std::fs::create_dir_all(dir)?;
    let lock_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(".hosts.toml.lock"))?;
    let _lease = crate::platform::ExclusiveFileLease::try_acquire(lock_file)
        .context("hosts.toml is locked by another editor; retry")?;

    let text = read_hosts_text(path)?;
    let mut doc = if text.trim().is_empty() {
        toml_edit::DocumentMut::new()
    } else {
        text.parse::<toml_edit::DocumentMut>()
            .map_err(|_| anyhow!("Invalid TOML in {}", path.display()))?
    };

    if !doc.contains_key("hosts") {
        let mut hosts_tbl = toml_edit::Table::new();
        hosts_tbl.set_implicit(true);
        doc["hosts"] = toml_edit::Item::Table(hosts_tbl);
    }
    let hosts_table = doc["hosts"]
        .as_table_mut()
        .context("hosts.toml [hosts] must be a table")?;

    let existed = hosts_table.contains_key(&entry.alias);
    if existed && !overwrite {
        bail!(
            "Host `{}` already exists in hosts.toml (pass overwrite: true to update it)",
            entry.alias
        );
    }

    let mut host_tbl = toml_edit::Table::new();
    host_tbl.insert("endpoint", toml_edit::value(entry.endpoint.clone()));
    if !entry.token_env.is_empty() {
        host_tbl.insert("token_env", toml_edit::value(entry.token_env.clone()));
    }
    if let Some(port) = entry.remote_port {
        host_tbl.insert("remote_port", toml_edit::value(i64::from(port)));
    }
    if let Some(auto_start) = entry.auto_start {
        host_tbl.insert("auto_start", toml_edit::value(auto_start));
    }
    if let Some(remote_atman) = &entry.remote_atman {
        host_tbl.insert("remote_atman", toml_edit::value(remote_atman.clone()));
    }
    if let Some(ca_cert) = &entry.ca_cert {
        host_tbl.insert("ca_cert", toml_edit::value(ca_cert.clone()));
    }
    if let Some(no_proxy) = entry.no_proxy {
        host_tbl.insert("no_proxy", toml_edit::value(no_proxy));
    }
    hosts_table.insert(&entry.alias, toml_edit::Item::Table(host_tbl));

    let rendered = doc.to_string();
    let tmp = dir.join(format!(".hosts.toml.tmp.{}", Uuid::now_v7().simple()));
    std::fs::write(&tmp, rendered.as_bytes())?;
    std::fs::rename(&tmp, path)?;
    Ok((entry, !existed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_and_load_host_entry_round_trips_and_validates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hosts.toml");

        let entry = ConfiguredHostEntry {
            alias: "build-box".into(),
            endpoint: "ssh://build.example".into(),
            remote_port: Some(65099),
            auto_start: Some(true),
            ..Default::default()
        };
        let (saved, created) = save_host_entry_at(&path, entry.clone(), false).unwrap();
        assert!(created);
        assert_eq!(saved.alias, "build-box");

        // Duplicate without overwrite fails cleanly.
        assert!(save_host_entry_at(&path, entry.clone(), false).is_err());

        // Overwrite updates cleanly.
        let mut updated = entry;
        updated.remote_port = Some(65100);
        let (_, created2) = save_host_entry_at(&path, updated, true).unwrap();
        assert!(!created2);

        let loaded = load_host_entry_at(&path, "build-box").unwrap();
        assert_eq!(loaded.endpoint, "ssh://build.example");
        assert_eq!(loaded.remote_port, Some(65100));
        assert_eq!(loaded.auto_start, Some(true));
    }
}
