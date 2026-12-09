//! Operator-authenticated `hosts.toml` management and same-origin remote Host proxy for Web UI.

use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io,
    net::IpAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use atman_runtime::ssh_tunnel::{SshEndpoint, SshTunnelSpec, global_ssh_tunnels};
use axum::{
    Extension, Json, Router,
    body::Body,
    extract::{Path as AxumPath, Query, State},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use futures::StreamExt;
use reqwest::Url;
use serde::{Deserialize, Serialize};

use crate::http::{HttpState, ListenerShutdown};

const LOCAL: &str = "local";
const MAX_RPC_BODY_BYTES: usize = 16 * 1024 * 1024;
const MAX_ERROR_BYTES: usize = 512;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HostEntryView {
    pub alias: String,
    pub endpoint: String,
    pub token_env: String,
    pub token_present: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HostEntryInput {
    pub alias: String,
    pub endpoint: String,
    #[serde(default)]
    pub token_env: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct HostCatalogView {
    pub hosts: Vec<HostEntryView>,
    pub errors: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveHostRequest {
    #[serde(default)]
    pub expected: Option<HostEntryInput>,
    pub entry: HostEntryInput,
}

#[derive(Serialize)]
pub struct HostTestResponse {
    pub ok: bool,
    pub latency_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol_revision: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema_revision: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sessions: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfiguredHost {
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

#[derive(Default)]
struct Catalog {
    hosts: BTreeMap<String, ConfiguredHost>,
    errors: BTreeMap<String, String>,
}

impl ConfiguredHost {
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

    fn endpoint_url(&self) -> Result<Url> {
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
        host.endpoint_url()
            .with_context(|| format!("Host {name}"))?;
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

fn token_present(token_env: &str) -> bool {
    std::env::var(token_env)
        .is_ok_and(|value| !value.is_empty() && value.bytes().all(|c| c.is_ascii_graphic()))
}

fn read_text(path: &Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error).with_context(|| format!("Read {}", path.display())),
    }
}

fn parse_catalog(path: &Path, text: &str) -> Result<Catalog> {
    if text.trim().is_empty() {
        return Ok(Catalog::default());
    }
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
    let mut catalog = Catalog::default();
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
            if let Err(error) = validate_host(name, &host) {
                catalog.errors.insert(name.clone(), format!("{error:#}"));
                continue;
            }
            catalog.hosts.insert(name.clone(), host);
        }
    }
    Ok(catalog)
}

fn catalog_view(catalog: &Catalog) -> HostCatalogView {
    let hosts = catalog
        .hosts
        .iter()
        .map(|(alias, host)| {
            let is_ssh = SshEndpoint::is_ssh_url(&host.endpoint);
            HostEntryView {
                alias: alias.clone(),
                endpoint: host.endpoint.clone(),
                token_env: host.token_env.clone(),
                token_present: if is_ssh && host.token_env.is_empty() {
                    true
                } else {
                    token_present(&host.token_env)
                },
            }
        })
        .collect();
    HostCatalogView {
        hosts,
        errors: catalog.errors.clone(),
    }
}

#[derive(Clone)]
struct HostsPathOverride(PathBuf);

fn resolve_hosts_path(override_path: Option<Extension<HostsPathOverride>>) -> Result<PathBuf> {
    match override_path {
        Some(Extension(HostsPathOverride(path))) => Ok(path),
        None => hosts_path(),
    }
}

fn hosts_path() -> Result<PathBuf> {
    Ok(atman_runtime::storage::config_dir()?.join("hosts.toml"))
}

fn load_catalog_from(path: &Path) -> Result<Catalog> {
    parse_catalog(path, &read_text(path)?)
}

fn mutate_catalog_at(
    path: &Path,
    expected: Option<HostEntryInput>,
    entry: Option<HostEntryInput>,
    remove_alias: Option<&str>,
) -> Result<HostCatalogView> {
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
    let _lease = atman_runtime::platform::ExclusiveFileLease::try_acquire(lock_file)
        .context("hosts.toml is locked by another editor; retry")?;
    let text = read_text(path)?;
    let current = parse_catalog(path, &text)?;

    let mut root: toml::Table = if text.trim().is_empty() {
        toml::Table::new()
    } else {
        toml::from_str(&text)
            .map_err(|_| anyhow::anyhow!("Invalid host catalog {}", path.display()))?
    };

    let mut previous_ssh = None;
    if let Some(entry) = entry {
        let alias = entry.alias.trim().to_owned();
        let existing_cfg = current.hosts.get(&alias);
        previous_ssh = existing_cfg.and_then(|h| h.ssh_spec().ok().flatten());
        let host = ConfiguredHost {
            endpoint: entry.endpoint.trim().to_owned(),
            token_env: entry.token_env.trim().to_owned(),
            ca_cert: existing_cfg.and_then(|existing| existing.ca_cert.clone()),
            no_proxy: existing_cfg.and_then(|existing| existing.no_proxy),
            remote_port: existing_cfg.and_then(|existing| existing.remote_port),
            auto_start: existing_cfg.and_then(|existing| existing.auto_start),
            remote_atman: existing_cfg.and_then(|existing| existing.remote_atman.clone()),
        };
        validate_host(&alias, &host)?;
        let existing = current.hosts.get(&alias).map(|h| HostEntryInput {
            alias: alias.clone(),
            endpoint: h.endpoint.clone(),
            token_env: h.token_env.clone(),
        });
        if expected.is_none() && existing.is_some() {
            anyhow::bail!("Host {alias} already exists");
        }
        if let Some(exp) = &expected {
            ensure!(
                existing.as_ref() == Some(exp),
                "Host {alias} changed. Refresh and retry."
            );
        }
        let hosts_table = root
            .entry("hosts")
            .or_insert_with(|| toml::Value::Table(toml::Table::new()))
            .as_table_mut()
            .context("hosts.toml [hosts] must be a table")?;
        let mut table = hosts_table
            .get(&alias)
            .and_then(toml::Value::as_table)
            .cloned()
            .unwrap_or_default();
        table.insert("endpoint".into(), toml::Value::String(host.endpoint));
        if host.token_env.is_empty() {
            table.remove("token_env");
        } else {
            table.insert("token_env".into(), toml::Value::String(host.token_env));
        }
        hosts_table.insert(alias, toml::Value::Table(table));
    } else if let Some(alias) = remove_alias {
        ensure!(
            current.hosts.contains_key(alias) || current.errors.contains_key(alias),
            "Unknown Host {alias:?}"
        );
        previous_ssh = current
            .hosts
            .get(alias)
            .and_then(|h| h.ssh_spec().ok().flatten());
        if let Some(hosts_table) = root.get_mut("hosts").and_then(toml::Value::as_table_mut) {
            hosts_table.remove(alias);
        }
    }

    let next = toml::to_string_pretty(&root).context("Serialize hosts.toml")?;
    let parsed = parse_catalog(path, &next)?;
    atman_runtime::platform::atomic_replace(path, next.as_bytes())?;
    if let Some(spec) = previous_ssh {
        global_ssh_tunnels().invalidate(&spec);
    }
    Ok(catalog_view(&parsed))
}

struct ResolvedRemote {
    endpoint: Url,
    token: String,
    rpc_client: reqwest::Client,
    stream_client: reqwest::Client,
    ssh_spec: Option<SshTunnelSpec>,
}

async fn resolve_remote(
    alias: String,
    path: PathBuf,
) -> Result<ResolvedRemote, (StatusCode, String)> {
    let alias_for_load = alias.clone();
    let host = tokio::task::spawn_blocking(move || {
        let catalog = load_catalog_from(&path)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
        if let Some(error) = catalog.errors.get(&alias_for_load) {
            return Err((StatusCode::BAD_REQUEST, error.clone()));
        }
        catalog.hosts.get(&alias_for_load).cloned().ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                format!("Unknown Host {alias_for_load:?}"),
            )
        })
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;

    let ssh_spec = host
        .ssh_spec()
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("{e:#}")))?;

    let (endpoint, token, force_no_proxy) = if let Some(spec) = &ssh_spec {
        let explicit_token = if host.token_env.is_empty() {
            None
        } else {
            let token = std::env::var(&host.token_env).map_err(|_| {
                (
                    StatusCode::BAD_GATEWAY,
                    format!(
                        "Host {alias} requires environment variable {} on the local daemon",
                        host.token_env
                    ),
                )
            })?;
            if token.is_empty() || !token.bytes().all(|c| c.is_ascii_graphic()) {
                return Err((
                    StatusCode::BAD_GATEWAY,
                    format!("Host {alias} has an invalid operator credential"),
                ));
            }
            Some(token)
        };
        let tunnel = global_ssh_tunnels()
            .ensure(spec, explicit_token.is_none())
            .await
            .map_err(|e| (StatusCode::BAD_GATEWAY, format!("{e:#}")))?;
        let token = explicit_token.or(tunnel.token).ok_or_else(|| {
            (
                StatusCode::BAD_GATEWAY,
                format!("Host {alias} did not return an operator token over SSH"),
            )
        })?;
        (tunnel.local_url, token, true)
    } else {
        let endpoint = host
            .endpoint_url()
            .map_err(|e| (StatusCode::BAD_REQUEST, format!("{e:#}")))?;
        let token = std::env::var(&host.token_env).map_err(|_| {
            (
                StatusCode::BAD_GATEWAY,
                format!(
                    "Host {alias} requires environment variable {} on the local daemon",
                    host.token_env
                ),
            )
        })?;
        if token.is_empty() || !token.bytes().all(|c| c.is_ascii_graphic()) {
            return Err((
                StatusCode::BAD_GATEWAY,
                format!("Host {alias} has an invalid operator credential"),
            ));
        }
        (endpoint, token, false)
    };

    let build = |timeout: Option<Duration>| -> Result<reqwest::Client, (StatusCode, String)> {
        let mut builder = atman_runtime::tls::client_builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10));
        if let Some(timeout) = timeout {
            builder = builder.timeout(timeout);
        }
        if force_no_proxy || host.no_proxy == Some(true) {
            builder = builder.no_proxy();
        }
        if let Some(ca_path) = &host.ca_cert {
            let resolved = if Path::new(ca_path).is_absolute() {
                PathBuf::from(ca_path)
            } else {
                atman_runtime::storage::config_dir()
                    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?
                    .join(ca_path)
            };
            let pem = std::fs::read(&resolved).map_err(|e| {
                (
                    StatusCode::BAD_GATEWAY,
                    format!("Read ca_cert {} for Host {alias}: {e}", resolved.display()),
                )
            })?;
            let cert = reqwest::Certificate::from_pem(&pem).map_err(|e| {
                (
                    StatusCode::BAD_GATEWAY,
                    format!("Parse ca_cert {} for Host {alias}: {e}", resolved.display()),
                )
            })?;
            builder = builder.add_root_certificate(cert);
        }
        builder
            .build()
            .map_err(|e| (StatusCode::BAD_GATEWAY, format!("{e:#}")))
    };
    Ok(ResolvedRemote {
        endpoint,
        token,
        rpc_client: build(Some(Duration::from_secs(30)))?,
        stream_client: build(None)?,
        ssh_spec,
    })
}

pub(crate) fn routes() -> Router<Arc<HttpState>> {
    Router::new()
        .route("/hosts", get(list_hosts).post(save_host))
        .route("/hosts/ssh-config", get(scan_ssh_config))
        .route("/hosts/{alias}", delete(delete_host))
        .route("/hosts/{alias}/test", post(test_host))
        .route("/hosts/{alias}/rpc", post(proxy_rpc))
        .route("/hosts/{alias}/events", get(proxy_events))
}

async fn scan_ssh_config(
    override_path: Option<Extension<HostsPathOverride>>,
) -> Result<Json<Vec<atman_runtime::ssh_config::ScannedSshHostEntry>>, (StatusCode, String)> {
    tokio::task::spawn_blocking(move || {
        let path = resolve_hosts_path(override_path)?;
        let configured = atman_runtime::ssh_config::load_configured_hosts_from(&path);
        let ssh_hosts = atman_runtime::ssh_config::scan_default_ssh_config();
        let inventory = atman_runtime::ssh_config::build_inventory(configured, ssh_hosts, None);
        Ok::<_, anyhow::Error>(inventory.ssh_config_hosts)
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map(Json)
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))
}

async fn list_hosts(
    override_path: Option<Extension<HostsPathOverride>>,
) -> Result<Json<HostCatalogView>, (StatusCode, String)> {
    tokio::task::spawn_blocking(move || {
        let path = resolve_hosts_path(override_path)?;
        let catalog = load_catalog_from(&path)?;
        Ok::<_, anyhow::Error>(catalog_view(&catalog))
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map(Json)
    .map_err(|e| (StatusCode::BAD_REQUEST, format!("{e:#}")))
}

async fn save_host(
    override_path: Option<Extension<HostsPathOverride>>,
    Json(request): Json<SaveHostRequest>,
) -> Result<Json<HostCatalogView>, (StatusCode, String)> {
    tokio::task::spawn_blocking(move || {
        let path = resolve_hosts_path(override_path)?;
        mutate_catalog_at(&path, request.expected, Some(request.entry), None)
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map(Json)
    .map_err(|e| {
        let msg = format!("{e:#}");
        let status = if msg.contains("already exists") || msg.contains("changed.") {
            StatusCode::CONFLICT
        } else {
            StatusCode::BAD_REQUEST
        };
        (status, msg)
    })
}

async fn delete_host(
    override_path: Option<Extension<HostsPathOverride>>,
    AxumPath(alias): AxumPath<String>,
) -> Result<Json<HostCatalogView>, (StatusCode, String)> {
    tokio::task::spawn_blocking(move || {
        let path = resolve_hosts_path(override_path)?;
        mutate_catalog_at(&path, None, None, Some(&alias))
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map(Json)
    .map_err(|e| {
        let msg = format!("{e:#}");
        let status = if msg.contains("Unknown Host") {
            StatusCode::NOT_FOUND
        } else {
            StatusCode::BAD_REQUEST
        };
        (status, msg)
    })
}

async fn test_host(
    override_path: Option<Extension<HostsPathOverride>>,
    AxumPath(alias): AxumPath<String>,
) -> Json<HostTestResponse> {
    let started = Instant::now();
    let path = match resolve_hosts_path(override_path) {
        Ok(path) => path,
        Err(error) => {
            return Json(HostTestResponse {
                ok: false,
                latency_ms: started.elapsed().as_millis() as u64,
                protocol_revision: None,
                schema_revision: None,
                sessions: None,
                error: Some(format!("{error:#}")),
            });
        }
    };
    let resolved = match resolve_remote(alias, path).await {
        Ok(resolved) => resolved,
        Err((_, msg)) => {
            return Json(HostTestResponse {
                ok: false,
                latency_ms: started.elapsed().as_millis() as u64,
                protocol_revision: None,
                schema_revision: None,
                sessions: None,
                error: Some(msg),
            });
        }
    };
    let rpc_url = match resolved.endpoint.join("rpc") {
        Ok(url) => url,
        Err(error) => {
            return Json(HostTestResponse {
                ok: false,
                latency_ms: started.elapsed().as_millis() as u64,
                protocol_revision: None,
                schema_revision: None,
                sessions: None,
                error: Some(error.to_string()),
            });
        }
    };
    let call = |method: &'static str| {
        let client = resolved.rpc_client.clone();
        let url = rpc_url.clone();
        let token = resolved.token.clone();
        async move {
            let body = atman_proto::JsonRpcRequest::new(1, method, serde_json::json!({}));
            let response = tokio::time::timeout(
                Duration::from_secs(6),
                client.post(url).bearer_auth(&token).json(&body).send(),
            )
            .await
            .map_err(|_| anyhow::anyhow!("Timed out connecting to Host"))?
            .map_err(anyhow::Error::from)?;
            let status = response.status();
            if !status.is_success() {
                let text = read_bounded_error(response).await;
                anyhow::bail!("HTTP {}: {}", status.as_u16(), text);
            }
            let reply: atman_proto::JsonRpcResponse = response.json().await?;
            if let Some(error) = reply.error {
                anyhow::bail!("{}", error.message);
            }
            reply
                .result
                .ok_or_else(|| anyhow::anyhow!("Empty RPC result"))
        }
    };
    let probe = async {
        let caps_val = call(atman_proto::methods::Method::Capabilities.name()).await?;
        let caps: atman_proto::capabilities::CapabilitiesResponse =
            serde_json::from_value(caps_val)?;
        let sessions = call(atman_proto::methods::HOST_DESCRIBE)
            .await
            .ok()
            .and_then(|val| serde_json::from_value::<atman_proto::hosts::HostDescription>(val).ok())
            .map(|desc| desc.sessions.len());
        Ok::<_, anyhow::Error>((caps, sessions))
    }
    .await;
    let latency_ms = started.elapsed().as_millis() as u64;
    match probe {
        Ok((caps, sessions)) => Json(HostTestResponse {
            ok: true,
            latency_ms,
            protocol_revision: Some(caps.protocol_revision),
            schema_revision: Some(caps.schema_revision),
            sessions,
            error: None,
        }),
        Err(error) => {
            if let Some(spec) = &resolved.ssh_spec {
                global_ssh_tunnels().invalidate(spec);
            }
            Json(HostTestResponse {
                ok: false,
                latency_ms,
                protocol_revision: None,
                schema_revision: None,
                sessions: None,
                error: Some(format!("{error:#}")),
            })
        }
    }
}

async fn read_bounded_error(response: reqwest::Response) -> String {
    let status = response.status();
    let mut chunks = response.bytes_stream();
    let mut bytes = Vec::new();
    while bytes.len() < MAX_ERROR_BYTES {
        match tokio::time::timeout(Duration::from_secs(2), chunks.next()).await {
            Ok(Some(Ok(chunk))) => {
                let take = chunk.len().min(MAX_ERROR_BYTES - bytes.len());
                bytes.extend_from_slice(&chunk[..take]);
            }
            _ => break,
        }
    }
    let text = String::from_utf8_lossy(&bytes);
    let cleaned: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.is_empty() {
        status
            .canonical_reason()
            .unwrap_or("request failed")
            .to_owned()
    } else {
        cleaned
    }
}

async fn proxy_rpc(
    override_path: Option<Extension<HostsPathOverride>>,
    AxumPath(alias): AxumPath<String>,
    body: axum::body::Bytes,
) -> Result<Response, (StatusCode, String)> {
    if body.len() > MAX_RPC_BODY_BYTES {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            "RPC request exceeds byte budget".into(),
        ));
    }
    let path = resolve_hosts_path(override_path)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    let resolved = resolve_remote(alias, path).await?;
    let url = resolved
        .endpoint
        .join("rpc")
        .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;
    let upstream = resolved
        .rpc_client
        .post(url)
        .bearer_auth(&resolved.token)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json")
        .body(body)
        .send()
        .await
        .map_err(|e| {
            if let Some(spec) = &resolved.ssh_spec {
                global_ssh_tunnels().invalidate(spec);
            }
            (
                StatusCode::BAD_GATEWAY,
                format!("Remote Host RPC failed: {e}"),
            )
        })?;
    let status =
        StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let generation = upstream
        .headers()
        .get(atman_proto::hosts::GENERATION_HEADER)
        .cloned();
    if !status.is_success() {
        if status == StatusCode::UNAUTHORIZED
            && let Some(spec) = &resolved.ssh_spec
        {
            global_ssh_tunnels().invalidate(spec);
        }
        let detail = read_bounded_error(upstream).await;
        return Err((status, detail));
    }
    let content_type = upstream
        .headers()
        .get(header::CONTENT_TYPE)
        .cloned()
        .unwrap_or_else(|| HeaderValue::from_static("application/json"));
    let mut chunks = upstream.bytes_stream();
    let mut out = Vec::new();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|e| {
            (
                StatusCode::BAD_GATEWAY,
                format!("Remote Host RPC body read failed: {e}"),
            )
        })?;
        if out.len().saturating_add(chunk.len()) > MAX_RPC_BODY_BYTES {
            return Err((
                StatusCode::BAD_GATEWAY,
                "Remote Host RPC response exceeds byte budget".into(),
            ));
        }
        out.extend_from_slice(&chunk);
    }
    let mut response = (status, out).into_response();
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, content_type);
    if let Some(gen_value) = generation {
        response.headers_mut().insert(
            HeaderName::from_static(atman_proto::hosts::GENERATION_HEADER),
            gen_value,
        );
    }
    Ok(response)
}

#[derive(Deserialize)]
struct ProxyEventsQuery {
    session_id: String,
    #[serde(default)]
    instance_id: Option<String>,
    #[serde(default)]
    after: Option<String>,
    #[serde(default)]
    since_seq: Option<u64>,
}

async fn proxy_events(
    State(state): State<Arc<HttpState>>,
    listener: Option<Extension<ListenerShutdown>>,
    override_path: Option<Extension<HostsPathOverride>>,
    AxumPath(alias): AxumPath<String>,
    Query(query): Query<ProxyEventsQuery>,
    headers: HeaderMap,
) -> Result<Response, (StatusCode, String)> {
    let path = resolve_hosts_path(override_path)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    let resolved = resolve_remote(alias, path).await?;
    let mut url = resolved
        .endpoint
        .join("events")
        .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("session_id", &query.session_id);
        if let Some(instance_id) = &query.instance_id {
            pairs.append_pair("instance_id", instance_id);
        }
        if let Some(after) = &query.after {
            pairs.append_pair("after", after);
        }
        if let Some(since_seq) = query.since_seq {
            pairs.append_pair("since_seq", &since_seq.to_string());
        }
    }
    let mut req = resolved
        .stream_client
        .get(url)
        .bearer_auth(&resolved.token)
        .header(header::ACCEPT, "text/event-stream");
    if let Some(last_id) = headers.get("last-event-id").and_then(|v| v.to_str().ok()) {
        req = req.header("last-event-id", last_id);
    }
    let upstream = tokio::time::timeout(Duration::from_secs(15), req.send())
        .await
        .map_err(|_| {
            if let Some(spec) = &resolved.ssh_spec {
                global_ssh_tunnels().invalidate(spec);
            }
            (
                StatusCode::GATEWAY_TIMEOUT,
                "Timed out opening remote Host event stream".into(),
            )
        })?
        .map_err(|e| {
            if let Some(spec) = &resolved.ssh_spec {
                global_ssh_tunnels().invalidate(spec);
            }
            (
                StatusCode::BAD_GATEWAY,
                format!("Remote Host event stream failed: {e}"),
            )
        })?;
    let status =
        StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    if !status.is_success() {
        if status == StatusCode::UNAUTHORIZED
            && let Some(spec) = &resolved.ssh_spec
        {
            global_ssh_tunnels().invalidate(spec);
        }
        let detail = read_bounded_error(upstream).await;
        return Err((status, detail));
    }
    let generation = upstream
        .headers()
        .get(atman_proto::hosts::GENERATION_HEADER)
        .cloned();
    let stream_mode = upstream.headers().get("x-atman-stream-mode").cloned();
    let shutdown = listener.map_or_else(
        || state.daemon.shutdown_signal(),
        |Extension(listener)| listener.0,
    );
    let body = Body::from_stream(
        upstream
            .bytes_stream()
            .take_until(shutdown.cancelled_owned()),
    );
    let mut response = body.into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response.headers_mut().insert(
        HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    if let Some(gen_value) = generation {
        response.headers_mut().insert(
            HeaderName::from_static(atman_proto::hosts::GENERATION_HEADER),
            gen_value,
        );
    }
    if let Some(mode) = stream_mode {
        response
            .headers_mut()
            .insert(HeaderName::from_static("x-atman-stream-mode"), mode);
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_catalog_api_round_trip_never_leaks_tokens_and_rejects_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hosts.toml");
        let entry = HostEntryInput {
            alias: "build".into(),
            endpoint: "https://build.example.com".into(),
            token_env: "ATMAN_BUILD_TEST_TOKEN_UNSET".into(),
        };
        let saved = mutate_catalog_at(&path, None, Some(entry.clone()), None).unwrap();
        assert_eq!(saved.hosts.len(), 1);
        assert_eq!(saved.hosts[0].alias, "build");
        assert!(!saved.hosts[0].token_present);
        let duplicate = mutate_catalog_at(&path, None, Some(entry), None).unwrap_err();
        assert!(duplicate.to_string().contains("already exists"));
        let removed = mutate_catalog_at(&path, None, None, Some("build")).unwrap();
        assert!(removed.hosts.is_empty());

        let ssh_entry = HostEntryInput {
            alias: "gpu".into(),
            endpoint: "ssh://alice@gpu-box:2222".into(),
            token_env: String::new(),
        };
        let saved_ssh = mutate_catalog_at(&path, None, Some(ssh_entry), None).unwrap();
        assert_eq!(saved_ssh.hosts.len(), 1);
        assert_eq!(saved_ssh.hosts[0].alias, "gpu");
        assert!(saved_ssh.hosts[0].token_env.is_empty());
        assert!(saved_ssh.hosts[0].token_present);
    }

    #[tokio::test]
    async fn remote_hosts_http_and_sse_proxy_end_to_end() {
        use axum::body::to_bytes;
        use axum::http::Request;
        use tower::ServiceExt;

        let remote_token = "remote-secret-fixture-token-987654";
        let env_var = "ATMAN_TEST_REMOTE_HOST_E2E_TOKEN";
        // Unique test-only env var used exclusively by this test.
        unsafe { std::env::set_var(env_var, remote_token) };

        let remote_generation = uuid::Uuid::now_v7().to_string();
        let gen_rpc = remote_generation.clone();
        let gen_sse = remote_generation.clone();
        let expected_auth = format!("Bearer {remote_token}");
        let auth_rpc = expected_auth.clone();
        let auth_sse = expected_auth.clone();

        let mock_remote = Router::new()
            .route(
                "/rpc",
                post(move |headers: HeaderMap, body: axum::body::Bytes| {
                    let generation = gen_rpc.clone();
                    let expected = auth_rpc.clone();
                    async move {
                        if headers
                            .get(header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok())
                            != Some(expected.as_str())
                        {
                            return (StatusCode::UNAUTHORIZED, "bad remote token").into_response();
                        }
                        let req: atman_proto::JsonRpcRequest =
                            serde_json::from_slice(&body).unwrap();
                        if req.method == "fail.forbidden" {
                            return (StatusCode::FORBIDDEN, "remote denied action").into_response();
                        }
                        let result = match req.method.as_str() {
                            "capabilities" => serde_json::json!({
                                "protocol_revision": 1,
                                "schema_revision": 1,
                                "host_generation": generation,
                                "methods": {}
                            }),
                            "host.describe" => {
                                serde_json::to_value(atman_proto::hosts::HostDescription {
                                    generation: generation.clone(),
                                    runtime_generation: uuid::Uuid::now_v7(),
                                    role: atman_proto::hosts::HostRole::Daemon,
                                    sessions: vec![atman_proto::SessionId(uuid::Uuid::now_v7())],
                                    profile_owner: true,
                                    presentation: atman_proto::hosts::HostPresentation::Headless,
                                })
                                .unwrap()
                            }
                            _ => serde_json::json!({ "echo": req.method }),
                        };
                        let reply = atman_proto::JsonRpcResponse::ok(req.id, result);
                        let mut resp = Json(reply).into_response();
                        resp.headers_mut().insert(
                            HeaderName::from_static(atman_proto::hosts::GENERATION_HEADER),
                            HeaderValue::from_str(&generation).unwrap(),
                        );
                        resp
                    }
                }),
            )
            .route(
                "/events",
                get(move |headers: HeaderMap| {
                    let generation = gen_sse.clone();
                    let expected = auth_sse.clone();
                    async move {
                        if headers
                            .get(header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok())
                            != Some(expected.as_str())
                        {
                            return (StatusCode::UNAUTHORIZED, "bad remote token").into_response();
                        }
                        let mut resp =
                            Body::from(": keepalive\nevent: ready\ndata: {\"ok\":true}\n\n")
                                .into_response();
                        resp.headers_mut().insert(
                            header::CONTENT_TYPE,
                            HeaderValue::from_static("text/event-stream"),
                        );
                        resp.headers_mut().insert(
                            HeaderName::from_static("x-atman-stream-mode"),
                            HeaderValue::from_static("catchup"),
                        );
                        resp.headers_mut().insert(
                            HeaderName::from_static(atman_proto::hosts::GENERATION_HEADER),
                            HeaderValue::from_str(&generation).unwrap(),
                        );
                        resp
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let remote_addr = listener.local_addr().unwrap();
        let remote_task = tokio::spawn(async move {
            let _ = axum::serve(listener, mock_remote).await;
        });

        let dir = tempfile::tempdir().unwrap();
        let hosts_file = dir.path().join("hosts.toml");
        let local_token = "local-operator-token-123456";
        let app = crate::http::router(Arc::new(HttpState {
            daemon: Arc::new(crate::DaemonState::new(dir.path().to_path_buf())),
            auth_token: local_token.into(),
        }))
        .layer(Extension(HostsPathOverride(hosts_file)));

        // 1. Unauthenticated /hosts and /hosts/ssh-config are rejected.
        let unauth = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/hosts")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
        let unauth_ssh = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/hosts/ssh-config")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauth_ssh.status(), StatusCode::UNAUTHORIZED);

        // Authenticated /hosts/ssh-config returns a JSON array without leaking secrets.
        let scanned_ssh = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/hosts/ssh-config")
                    .header(header::AUTHORIZATION, format!("Bearer {local_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(scanned_ssh.status(), StatusCode::OK);
        let scanned_json: serde_json::Value =
            serde_json::from_slice(&to_bytes(scanned_ssh.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert!(scanned_json.is_array());

        // 2. Save remote host via POST /hosts (never leaks remote token).
        let save_body = serde_json::json!({
            "entry": {
                "alias": "mockbox",
                "endpoint": format!("http://{remote_addr}"),
                "token_env": env_var
            }
        });
        let saved = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/hosts")
                    .header(header::AUTHORIZATION, format!("Bearer {local_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(save_body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(saved.status(), StatusCode::OK);
        let saved_text = String::from_utf8(
            to_bytes(saved.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(!saved_text.contains(remote_token));
        let saved_json: serde_json::Value = serde_json::from_str(&saved_text).unwrap();
        assert_eq!(saved_json["hosts"][0]["alias"], "mockbox");
        assert_eq!(saved_json["hosts"][0]["token_present"], true);

        // 3. Test remote host via POST /hosts/mockbox/test.
        let tested = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/hosts/mockbox/test")
                    .header(header::AUTHORIZATION, format!("Bearer {local_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(tested.status(), StatusCode::OK);
        let tested_json: serde_json::Value =
            serde_json::from_slice(&to_bytes(tested.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(tested_json["ok"], true);
        assert_eq!(tested_json["protocol_revision"], 1);
        assert_eq!(tested_json["sessions"], 1);

        // 4. Proxy RPC preserves x-atman-host-generation and forwards bounded non-2xx errors.
        let rpc_ok = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/hosts/mockbox/rpc")
                    .header(header::AUTHORIZATION, format!("Bearer {local_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":7,"method":"ping","params":{}}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(rpc_ok.status(), StatusCode::OK);
        assert_eq!(
            rpc_ok
                .headers()
                .get(atman_proto::hosts::GENERATION_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some(remote_generation.as_str())
        );
        let rpc_err = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/hosts/mockbox/rpc")
                    .header(header::AUTHORIZATION, format!("Bearer {local_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":8,"method":"fail.forbidden","params":{}}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(rpc_err.status(), StatusCode::FORBIDDEN);
        let err_body = String::from_utf8(
            to_bytes(rpc_err.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(err_body.contains("remote denied action"));

        // 5. Proxy SSE preserves X-Accel-Buffering: no, x-atman-stream-mode, and host generation.
        let sse = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/hosts/mockbox/events?session_id=00000000-0000-4000-8000-000000000001")
                    .header(header::AUTHORIZATION, format!("Bearer {local_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(sse.status(), StatusCode::OK);
        assert_eq!(sse.headers()["x-accel-buffering"], "no");
        assert_eq!(sse.headers()["x-atman-stream-mode"], "catchup");
        assert_eq!(
            sse.headers()
                .get(atman_proto::hosts::GENERATION_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some(remote_generation.as_str())
        );
        let sse_body = String::from_utf8(
            to_bytes(sse.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(sse_body.contains("event: ready"));

        // 6. Delete remote host via DELETE /hosts/mockbox.
        let deleted = app
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/hosts/mockbox")
                    .header(header::AUTHORIZATION, format!("Bearer {local_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(deleted.status(), StatusCode::OK);
        let deleted_json: serde_json::Value =
            serde_json::from_slice(&to_bytes(deleted.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(deleted_json["hosts"].as_array().unwrap().len(), 0);

        remote_task.abort();
        unsafe { std::env::remove_var(env_var) };
    }
}
