//! Named operator endpoints shared by terminal and editor clients.

use std::{collections::BTreeMap, io, net::IpAddr, path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use atman_client::HttpClient;
use atman_runtime::ssh_tunnel::{SshEndpoint, SshTunnelSpec, global_ssh_tunnels};
use atman_tui::host_registration::{
    HostRegistration, HostRegistrationChange, HostRegistrationSaved,
};
use fs2::FileExt;
use reqwest::Url;
use serde::Deserialize;

pub(crate) const LOCAL: &str = "local";

#[derive(Default)]
pub(crate) struct HostCatalog {
    hosts: BTreeMap<String, ConfiguredHost>,
    errors: BTreeMap<String, String>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConfiguredHost {
    endpoint: String,
    #[serde(default)]
    token_env: String,
    #[serde(default)]
    ca_cert: Option<String>,
    #[serde(default)]
    no_proxy: Option<bool>,
    #[serde(default)]
    remote_port: Option<u16>,
    #[serde(default)]
    auto_start: Option<bool>,
    #[serde(default)]
    remote_atman: Option<String>,
}

pub(crate) struct HostConnection {
    pub(crate) endpoint: Url,
    pub(crate) transport: reqwest::Client,
    pub(crate) rpc: HttpClient,
    pub(crate) token: String,
}

impl HostCatalog {
    pub(crate) fn aliases(&self) -> impl Iterator<Item = &str> {
        self.hosts.keys().map(String::as_str)
    }

    pub(crate) fn errors(&self) -> &BTreeMap<String, String> {
        &self.errors
    }

    pub(crate) fn load() -> Result<Self> {
        let path = atman_runtime::storage::config_dir()?.join("hosts.toml");
        Self::parse(&path, &Self::read(&path)?)
    }

    fn read(path: &Path) -> Result<String> {
        match std::fs::read_to_string(path) {
            Ok(text) => Ok(text),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
            Err(error) => Err(error).with_context(|| format!("Read {}", path.display())),
        }
    }

    fn validate_host(name: &str, host: &ConfiguredHost) -> Result<()> {
        ensure!(
            !name.eq_ignore_ascii_case(LOCAL)
                && !name.is_empty()
                && name.len() <= 64
                && name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')),
            "Invalid configured Host alias {name:?}"
        );
        let is_ssh = SshEndpoint::is_ssh_url(&host.endpoint);
        if is_ssh {
            host.ssh_spec().with_context(|| format!("Host {name}"))?;
            if !host.token_env.is_empty() {
                ensure!(
                    host.token_env
                        .bytes()
                        .next()
                        .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
                        && host
                            .token_env
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || c == b'_'),
                    "Host {name} has an invalid token_env variable name"
                );
            }
        } else {
            host.endpoint().with_context(|| format!("Host {name}"))?;
            ensure!(
                host.token_env
                    .bytes()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
                    && host
                        .token_env
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'_'),
                "Host {name} has an invalid token_env variable name"
            );
        }
        Ok(())
    }

    fn parse(path: &Path, text: &str) -> Result<Self> {
        if text.trim().is_empty() {
            return Ok(Self::default());
        }
        // TOML diagnostics can include source lines; never echo file text because it may contain pasted secrets.
        let root: toml::Table = toml::from_str(text).map_err(|error| {
            let location = error
                .span()
                .map(|span| {
                    let prefix = &text[..span.start.min(text.len())];
                    let line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
                    let col = prefix
                        .rfind('\n')
                        .map_or(prefix.len() + 1, |idx| prefix.len() - idx);
                    format!(" (line {line}, col {col})")
                })
                .unwrap_or_default();
            anyhow::anyhow!("Invalid host catalog {}{location}", path.display())
        })?;
        let mut catalog = Self::default();
        for (key, value) in root {
            if key != "hosts" {
                catalog.errors.insert(
                    key.clone(),
                    format!("Unknown top-level key '{key}' in hosts.toml"),
                );
                continue;
            }
            let Some(hosts_table) = value.as_table() else {
                anyhow::bail!(
                    "Invalid host catalog {}: [hosts] must be a table",
                    path.display()
                );
            };
            for (name, entry) in hosts_table {
                let Some(entry_table) = entry.as_table() else {
                    catalog.errors.insert(
                        name.clone(),
                        format!("Host {name}: entry must be a TOML table"),
                    );
                    continue;
                };
                if let Some(unknown) = entry_table.keys().find(|field| {
                    !matches!(
                        field.as_str(),
                        "endpoint"
                            | "token_env"
                            | "ca_cert"
                            | "no_proxy"
                            | "remote_port"
                            | "auto_start"
                            | "remote_atman"
                    )
                }) {
                    catalog.errors.insert(
                        name.clone(),
                        format!(
                            "Host {name}: unknown field '{unknown}' (expected endpoint, token_env, remote_port, auto_start, remote_atman, ca_cert, no_proxy)"
                        ),
                    );
                    continue;
                }
                let host: ConfiguredHost = match entry.clone().try_into() {
                    Ok(host) => host,
                    Err(_) => {
                        catalog.errors.insert(
                            name.clone(),
                            format!("Host {name}: missing or invalid endpoint / token_env"),
                        );
                        continue;
                    }
                };
                if let Err(error) = Self::validate_host(name, &host) {
                    catalog.errors.insert(name.clone(), format!("{error:#}"));
                    continue;
                }
                catalog.hosts.insert(name.clone(), host);
            }
        }
        Ok(catalog)
    }

    pub(crate) fn registration(&self, alias: &str) -> Option<HostRegistration> {
        self.hosts.get(alias).map(|host| host.registration(alias))
    }

    pub(crate) fn registrations(&self) -> Vec<HostRegistration> {
        self.hosts
            .iter()
            .map(|(alias, host)| host.registration(alias))
            .collect()
    }

    pub(crate) fn save(change: HostRegistrationChange) -> Result<HostRegistrationSaved> {
        Self::save_with_ssh_options(change, None, None, None)
    }

    pub(crate) fn save_with_ssh_options(
        change: HostRegistrationChange,
        remote_port: Option<u16>,
        auto_start: Option<bool>,
        remote_atman: Option<String>,
    ) -> Result<HostRegistrationSaved> {
        let directory = atman_runtime::storage::config_dir()?;
        std::fs::create_dir_all(&directory)?;
        let path = directory.join("hosts.toml");
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join(".hosts.toml.lock"))?;
        lock.lock_exclusive()?;
        let text = Self::read(&path)?;
        let current = Self::parse(&path, &text)?;
        if let HostRegistrationChange::ImportMany(entries) = change {
            ensure!(
                !entries.is_empty(),
                "Select at least one SSH host to import"
            );
            let mut document = text
                .parse::<toml_edit::DocumentMut>()
                .map_err(|_| anyhow::anyhow!("Invalid host catalog {}", path.display()))?;
            let mut implicit = toml_edit::Table::new();
            implicit.set_implicit(true);
            let hosts = document
                .as_table_mut()
                .entry("hosts")
                .or_insert(toml_edit::Item::Table(implicit));
            let mut imported = 0usize;
            let mut seen_in_batch = std::collections::HashSet::new();
            for entry in entries {
                if current.registration(&entry.alias).is_some()
                    || !seen_in_batch.insert(entry.alias.clone())
                {
                    continue;
                }
                Self::validate_host(
                    &entry.alias,
                    &ConfiguredHost {
                        endpoint: entry.endpoint.clone(),
                        token_env: entry.token_env.clone(),
                        ca_cert: None,
                        no_proxy: None,
                        remote_port: None,
                        auto_start: None,
                        remote_atman: None,
                    },
                )?;
                let registration = match hosts.as_table_mut() {
                    Some(hosts) => hosts
                        .entry(&entry.alias)
                        .or_insert(toml_edit::Item::Table(toml_edit::Table::new())),
                    None => &mut hosts[&entry.alias],
                };
                registration["endpoint"] =
                    toml_edit::Item::Value(toml_edit::Value::from(&entry.endpoint));
                if !entry.token_env.trim().is_empty() {
                    registration["token_env"] =
                        toml_edit::Item::Value(toml_edit::Value::from(&entry.token_env));
                }
                imported += 1;
            }
            let next = document.to_string();
            let registrations = Self::parse(&path, &next)?.registrations();
            ensure!(
                Self::read(&path)? == text,
                "Host catalog changed during the import. Retry."
            );
            if imported > 0 {
                atman_runtime::platform::atomic_replace(&path, next.as_bytes())?;
            }
            return Ok(HostRegistrationSaved {
                alias: format!("__imported__:{imported}"),
                registrations,
            });
        }
        let (alias, expected, entry) = match &change {
            HostRegistrationChange::Save { expected, entry } => {
                (&entry.alias, expected.as_ref(), Some(entry))
            }
            HostRegistrationChange::Remove(entry) => (&entry.alias, Some(entry), None),
            HostRegistrationChange::ImportMany(_) => unreachable!(),
        };
        let existing = current.registration(alias);
        if expected.is_none() && existing.is_some() {
            anyhow::bail!("Host {alias} already exists");
        }
        ensure!(
            existing.as_ref() == expected,
            "Host {alias} changed. Reopen the editor to load the current registration."
        );
        let previous_ssh = current
            .hosts
            .get(alias)
            .and_then(|host| host.ssh_spec().ok().flatten());
        if let Some(entry) = entry {
            let existing_cfg = current.hosts.get(&entry.alias);
            Self::validate_host(
                &entry.alias,
                &ConfiguredHost {
                    endpoint: entry.endpoint.clone(),
                    token_env: entry.token_env.clone(),
                    ca_cert: existing_cfg.and_then(|h| h.ca_cert.clone()),
                    no_proxy: existing_cfg.and_then(|h| h.no_proxy),
                    remote_port: remote_port.or_else(|| existing_cfg.and_then(|h| h.remote_port)),
                    auto_start: auto_start.or_else(|| existing_cfg.and_then(|h| h.auto_start)),
                    remote_atman: remote_atman
                        .clone()
                        .or_else(|| existing_cfg.and_then(|h| h.remote_atman.clone())),
                },
            )?;
        }
        let mut document = text
            .parse::<toml_edit::DocumentMut>()
            .map_err(|_| anyhow::anyhow!("Invalid host catalog {}", path.display()))?;
        if let Some(entry) = entry {
            let mut implicit = toml_edit::Table::new();
            implicit.set_implicit(true);
            let hosts = document
                .as_table_mut()
                .entry("hosts")
                .or_insert(toml_edit::Item::Table(implicit));
            let registration = match hosts.as_table_mut() {
                Some(hosts) => hosts
                    .entry(alias)
                    .or_insert(toml_edit::Item::Table(toml_edit::Table::new())),
                None => &mut hosts[alias],
            };
            let set_field = |registration: &mut toml_edit::Item, key: &str, value: &str| {
                let field = &mut registration[key];
                let mut updated = toml_edit::Value::from(value);
                if let Some(original) = field.as_value() {
                    *updated.decor_mut() = original.decor().clone();
                }
                *field = toml_edit::Item::Value(updated);
            };
            set_field(registration, "endpoint", &entry.endpoint);
            if entry.token_env.trim().is_empty() {
                if let Some(table) = registration.as_table_like_mut() {
                    table.remove("token_env");
                }
            } else {
                set_field(registration, "token_env", &entry.token_env);
            }
            if let Some(port) = remote_port {
                registration["remote_port"] =
                    toml_edit::Item::Value(toml_edit::Value::from(i64::from(port)));
            }
            if let Some(enabled) = auto_start {
                registration["auto_start"] =
                    toml_edit::Item::Value(toml_edit::Value::from(enabled));
            }
            if let Some(bin) = &remote_atman {
                set_field(registration, "remote_atman", bin);
            }
        } else if let Some(hosts) = document
            .get_mut("hosts")
            .and_then(toml_edit::Item::as_table_like_mut)
        {
            hosts.remove(alias);
        }
        let next = document.to_string();
        let registrations = Self::parse(&path, &next)?.registrations();
        ensure!(
            Self::read(&path)? == text,
            "Host catalog changed during the edit. Reopen the editor and retry."
        );
        atman_runtime::platform::atomic_replace(&path, next.as_bytes())?;
        if let Some(old_spec) = previous_ssh {
            global_ssh_tunnels().invalidate(&old_spec);
        }
        Ok(HostRegistrationSaved {
            alias: alias.clone(),
            registrations,
        })
    }

    pub(crate) fn is_ssh(&self, name: &str) -> bool {
        self.hosts
            .get(name)
            .is_some_and(|host| SshEndpoint::is_ssh_url(&host.endpoint))
    }

    pub(crate) fn invalidate_ssh(&self, name: &str) {
        if let Some(host) = self.hosts.get(name)
            && let Ok(Some(spec)) = host.ssh_spec()
        {
            global_ssh_tunnels().invalidate(&spec);
        }
    }

    pub(crate) async fn connect(&self, name: &str) -> Result<HostConnection> {
        if let Some(error) = self.errors.get(name) {
            anyhow::bail!("{error}");
        }
        let host = self
            .hosts
            .get(name)
            .with_context(|| format!("Unknown Host {name:?}"))?;
        let (endpoint, token, force_no_proxy) = if let Some(spec) = host.ssh_spec()? {
            let explicit_token = if host.token_env.is_empty() {
                None
            } else {
                let value = std::env::var(&host.token_env)
                    .with_context(|| format!("Host {name} requires {}", host.token_env))?;
                ensure!(
                    !value.is_empty() && value.bytes().all(|c| c.is_ascii_graphic()),
                    "Host {name} has an invalid operator credential"
                );
                Some(value)
            };
            let tunnel = global_ssh_tunnels()
                .ensure(&spec, explicit_token.is_none())
                .await?;
            let token = explicit_token
                .or(tunnel.token)
                .with_context(|| format!("Host {name} did not yield an operator token over SSH"))?;
            (tunnel.local_url, token, true)
        } else {
            let endpoint = host.endpoint()?;
            let token = std::env::var(&host.token_env)
                .with_context(|| format!("Host {name} requires {}", host.token_env))?;
            ensure!(
                !token.is_empty() && token.bytes().all(|c| c.is_ascii_graphic()),
                "Host {name} has an invalid operator credential"
            );
            (endpoint, token, false)
        };
        let build_client = |http1_only: bool| -> Result<reqwest::Client> {
            let mut builder = atman_runtime::tls::client_builder()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(10));
            if force_no_proxy || host.no_proxy == Some(true) {
                builder = builder.no_proxy();
            }
            if http1_only {
                builder = builder.http1_only();
            }
            if let Some(ca_path) = &host.ca_cert {
                let resolved = if Path::new(ca_path).is_absolute() {
                    std::path::PathBuf::from(ca_path)
                } else {
                    atman_runtime::storage::config_dir()?.join(ca_path)
                };
                let pem = std::fs::read(&resolved).with_context(|| {
                    format!("Read ca_cert {} for Host {name}", resolved.display())
                })?;
                let cert = reqwest::Certificate::from_pem(&pem).with_context(|| {
                    format!("Parse ca_cert {} for Host {name}", resolved.display())
                })?;
                builder = builder.add_root_certificate(cert);
            }
            Ok(builder.build()?)
        };
        let rpc_client = build_client(false)?;
        let transport = build_client(true)?;
        let rpc = HttpClient::with_http_client(rpc_client, endpoint.as_str(), token.as_str())?;
        Ok(HostConnection {
            endpoint,
            transport,
            rpc,
            token,
        })
    }
}

impl ConfiguredHost {
    fn registration(&self, alias: &str) -> HostRegistration {
        HostRegistration {
            alias: alias.to_owned(),
            endpoint: self.endpoint.clone(),
            token_env: self.token_env.clone(),
        }
    }

    fn ssh_spec(&self) -> Result<Option<SshTunnelSpec>> {
        if !SshEndpoint::is_ssh_url(&self.endpoint) {
            return Ok(None);
        }
        let endpoint = SshEndpoint::parse(&self.endpoint)?;
        Ok(Some(SshTunnelSpec::new(
            endpoint,
            self.remote_port,
            self.auto_start,
            self.remote_atman.clone(),
        )?))
    }

    fn endpoint(&self) -> Result<Url> {
        let mut url = Url::parse(&self.endpoint).context("Expected an absolute Host URL")?;
        let loopback = url.host_str().is_some_and(|host| {
            host == "localhost"
                || host
                    .trim_matches(['[', ']'])
                    .parse::<IpAddr>()
                    .is_ok_and(|address| address.is_loopback())
        });
        ensure!(
            url.host().is_some()
                && (url.scheme() == "https" || (url.scheme() == "http" && loopback)),
            "Host endpoint requires HTTPS or loopback HTTP"
        );
        ensure!(
            url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "Host endpoint cannot contain credentials, a query or a fragment"
        );
        if !url.path().ends_with('/') {
            url.set_path(&format!("{}/", url.path()));
        }
        Ok(url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tolerant_parse_keeps_healthy_hosts_and_isolates_invalid_entries() {
        let toml = r#"
[hosts.good]
endpoint = "https://build.example.com"
token_env = "ATMAN_GOOD_TOKEN"

[hosts.bad_scheme]
endpoint = "http://build.example.com"
token_env = "ATMAN_BAD_TOKEN"

[hosts.bad_field]
endpoint = "https://other.example.com"
token_env = "ATMAN_OTHER_TOKEN"
token = "should-never-echo-secret"
"#;
        let catalog = HostCatalog::parse(Path::new("/tmp/hosts.toml"), toml).unwrap();
        assert_eq!(catalog.aliases().collect::<Vec<_>>(), vec!["good"]);
        assert!(catalog.errors().contains_key("bad_scheme"));
        let bad_field_err = catalog.errors().get("bad_field").unwrap();
        assert!(bad_field_err.contains("unknown field 'token'"));
        assert!(!bad_field_err.contains("should-never-echo-secret"));
    }

    #[test]
    fn ssh_hosts_allow_optional_token_env_while_https_still_requires_it() {
        let toml = r#"
[hosts.gpu]
endpoint = "ssh://alice@gpu-box:2222"
remote_port = 65100
auto_start = true
remote_atman = "/usr/local/bin/atman"

[hosts.https_no_env]
endpoint = "https://build.example.com"
"#;
        let catalog = HostCatalog::parse(Path::new("/tmp/hosts.toml"), toml).unwrap();
        assert_eq!(catalog.aliases().collect::<Vec<_>>(), vec!["gpu"]);
        let gpu = catalog.registration("gpu").unwrap();
        assert_eq!(gpu.endpoint, "ssh://alice@gpu-box:2222");
        assert!(gpu.token_env.is_empty());
        assert!(catalog.errors().contains_key("https_no_env"));
    }
}
