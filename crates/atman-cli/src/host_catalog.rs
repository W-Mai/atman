//! Named operator endpoints shared by terminal and editor clients.

use std::{collections::BTreeMap, io, net::IpAddr, time::Duration};

use anyhow::{Context, Result, ensure};
use atman_client::HttpClient;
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
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error).with_context(|| format!("Read {}", path.display())),
        };
        // TOML diagnostics include source lines. This file may contain accidentally pasted secrets.
        let catalog: Self = toml::from_str(&text)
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
        let transport = reqwest::Client::builder()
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
