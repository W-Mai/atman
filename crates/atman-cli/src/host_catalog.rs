//! Named operator endpoints shared by terminal and editor clients.

use std::{collections::BTreeMap, io, net::IpAddr, path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use atman_client::HttpClient;
use atman_tui::host_registration::{
    HostRegistration, HostRegistrationChange, HostRegistrationSaved,
};
use fs2::FileExt;
use reqwest::Url;
use serde::Deserialize;

pub(crate) const LOCAL: &str = "local";

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HostCatalog {
    #[serde(default)]
    hosts: BTreeMap<String, ConfiguredHost>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConfiguredHost {
    endpoint: String,
    token_env: String,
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

    fn parse(path: &Path, text: &str) -> Result<Self> {
        // TOML diagnostics include source lines. This file may contain accidentally pasted secrets.
        let catalog: Self = toml::from_str(text)
            .map_err(|_| anyhow::anyhow!("Invalid host catalog {}", path.display()))?;
        for (name, host) in &catalog.hosts {
            ensure!(
                !name.eq_ignore_ascii_case(LOCAL)
                    && !name.is_empty()
                    && name.len() <= 64
                    && name
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')),
                "Invalid configured Host alias {name:?}"
            );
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
        let (alias, expected, entry) = match &change {
            HostRegistrationChange::Save { expected, entry } => {
                (&entry.alias, expected.as_ref(), Some(entry))
            }
            HostRegistrationChange::Remove(entry) => (&entry.alias, Some(entry), None),
        };
        ensure!(
            current.registration(alias).as_ref() == expected,
            "Host {alias} changed. Reopen the editor to load the current registration."
        );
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
            for (key, value) in [
                ("endpoint", &entry.endpoint),
                ("token_env", &entry.token_env),
            ] {
                let field = &mut registration[key];
                let mut updated = toml_edit::Value::from(value);
                if let Some(original) = field.as_value() {
                    *updated.decor_mut() = original.decor().clone();
                }
                *field = toml_edit::Item::Value(updated);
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
        Ok(HostRegistrationSaved {
            alias: alias.clone(),
            registrations,
        })
    }

    pub(crate) fn connect(&self, name: &str) -> Result<HostConnection> {
        let host = self
            .hosts
            .get(name)
            .with_context(|| format!("Unknown Host {name:?}"))?;
        let endpoint = host.endpoint()?;
        let token = std::env::var(&host.token_env)
            .with_context(|| format!("Host {name} requires {}", host.token_env))?;
        ensure!(
            !token.is_empty() && token.bytes().all(|c| c.is_ascii_graphic()),
            "Host {name} has an invalid operator credential"
        );
        let transport = atman_runtime::tls::client_builder()
            .no_proxy()
            .http1_only()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .build()?;
        let rpc =
            HttpClient::with_http_client(transport.clone(), endpoint.as_str(), token.as_str())?;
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
