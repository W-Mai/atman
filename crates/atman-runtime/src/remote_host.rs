//! Symmetric cross-Host client, `hosts.toml` writer, and remote reply watcher.
//!
//! Any Atman Host (local TUI, local daemon, or remote server daemon) can use this module to
//! register peer Hosts into `hosts.toml` and talk to peer Daemons over SSH tunnels or HTTPS
//! using the standard Atman JSON-RPC 2.0 protocol.

use std::{
    fs::OpenOptions,
    io,
    net::IpAddr,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    flow_runtime::host::WeakRuntimeHost,
    flow_store::{
        FlowRef,
        inbox::{DeliveryMode, DeliveryRequest, FlowEventRef, InboxPayload, SenderIdentity},
    },
    ssh_config,
    ssh_tunnel::{SshEndpoint, SshTunnelSpec, global_ssh_tunnels},
};

const LOCAL_ALIAS: &str = "local";
const RPC_TIMEOUT: Duration = Duration::from_secs(30);
const REPLY_WATCH_POLL: Duration = Duration::from_millis(600);
const REPLY_WATCH_MAX_DURATION: Duration = Duration::from_secs(30 * 60);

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

#[derive(Clone, Debug, Serialize)]
pub struct RemoteHostProbe {
    pub ok: bool,
    pub latency_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol_revision: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sessions: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RemoteSessionEntry {
    pub host: String,
    pub session_id: String,
    pub default_flow: Option<String>,
    pub handle: String,
    pub title: String,
    pub project_root: Option<String>,
    pub status: Option<String>,
    pub updated_at: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RemoteOpenedSession {
    pub host: String,
    pub session_id: Uuid,
    pub instance_id: Uuid,
    pub handle: String,
    pub title: String,
    pub project_root: Option<String>,
    pub created: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct RemoteFlowOutput {
    pub host: String,
    pub handle: String,
    pub session_id: String,
    pub instance_id: String,
    pub status: String,
    pub publication_id: Option<String>,
    pub output: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RemoteInterjectReceipt {
    pub host: String,
    pub handle: String,
    pub request_id: Uuid,
    pub accepted: bool,
    pub status: String,
    pub baseline_publication_id: Option<Uuid>,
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

/// Parse an explicit `host` or a `host:session_id[/instance_id]` remote handle.
/// Returns `None` for purely local handles (e.g. UUID or `UUID/UUID`).
pub fn parse_remote_handle(
    raw_handle: &str,
    explicit_host: Option<&str>,
) -> Result<Option<(String, Uuid, Option<Uuid>)>> {
    let trimmed = raw_handle.trim();
    if let Some(host) = explicit_host.map(str::trim).filter(|h| !h.is_empty()) {
        if host.eq_ignore_ascii_case(LOCAL_ALIAS) {
            return Ok(None);
        }
        let body = trimmed
            .strip_prefix(&format!("{host}:"))
            .unwrap_or(trimmed);
        let (sid, iid) = parse_session_flow_pair(body)?;
        return Ok(Some((host.to_owned(), sid, iid)));
    }
    let Some((prefix, rest)) = trimmed.split_once(':') else {
        return Ok(None);
    };
    let host = prefix.trim();
    if host.is_empty() || host.eq_ignore_ascii_case(LOCAL_ALIAS) {
        return Ok(None);
    }
    // Distinguish `host:uuid` from anything accidental like Windows drive letters or invalid aliases.
    if !is_valid_host_alias(host) {
        return Ok(None);
    }
    let (sid, iid) = parse_session_flow_pair(rest.trim())?;
    Ok(Some((host.to_owned(), sid, iid)))
}

fn parse_session_flow_pair(raw: &str) -> Result<(Uuid, Option<Uuid>)> {
    match raw.split_once('/') {
        Some((sid, iid)) => Ok((
            Uuid::parse_str(sid.trim()).with_context(|| format!("invalid session UUID `{sid}`"))?,
            Some(
                Uuid::parse_str(iid.trim())
                    .with_context(|| format!("invalid flow instance UUID `{iid}`"))?,
            ),
        )),
        None => Ok((
            Uuid::parse_str(raw.trim()).with_context(|| format!("invalid session UUID `{raw}`"))?,
            None,
        )),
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
        parse_http_endpoint(endpoint)?;
        if !entry.token_env.is_empty() {
            validate_env_name(&entry.alias, &entry.token_env)?;
        } else {
            // Allow tokenless loopback URLs only when explicitly configured with an env var or
            // loopback daemon token file; non-loopback HTTPS always requires `token_env`.
            let url = parse_http_endpoint(endpoint)?;
            if !is_loopback_url(&url) {
                bail!(
                    "Host {} uses HTTPS and requires `token_env` (environment variable holding the operator bearer token)",
                    entry.alias
                );
            }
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

fn is_loopback_url(url: &Url) -> bool {
    url.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    })
}

fn parse_http_endpoint(raw: &str) -> Result<Url> {
    let mut url = Url::parse(raw).context("Expected an absolute Host URL (ssh://, https://, or loopback http://)")?;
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
    // Check if the alias matches an unregistered ~/.ssh/config entry to give an actionable hint.
    let ssh_hosts = ssh_config::scan_default_ssh_config();
    if let Some(ssh) = ssh_hosts.into_iter().find(|h| {
        h.alias == alias
            || ssh_config::suggest_host_alias(&h.alias).as_deref() == Some(alias)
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

/// Authenticated JSON-RPC 2.0 client to a peer Atman Daemon (over SSH tunnel or HTTP/HTTPS).
#[derive(Clone)]
pub struct RemoteHostClient {
    pub entry: ConfiguredHostEntry,
    base_url: Url,
    token: String,
    http: reqwest::Client,
}

impl RemoteHostClient {
    pub async fn connect(entry: &ConfiguredHostEntry) -> Result<Self> {
        validate_host_entry(entry)?;
        if SshEndpoint::is_ssh_url(&entry.endpoint) {
            let parsed = SshEndpoint::parse(&entry.endpoint)?;
            let spec = SshTunnelSpec::new(
                parsed,
                entry.remote_port,
                entry.auto_start,
                entry.remote_atman.clone(),
            )?;
            let need_token = entry.token_env.is_empty();
            let resolved = global_ssh_tunnels()
                .ensure(&spec, need_token)
                .await
                .with_context(|| format!("connect SSH tunnel to host `{}`", entry.alias))?;
            let token = if !entry.token_env.is_empty() {
                read_token_env(&entry.alias, &entry.token_env)?
            } else {
                resolved.token.ok_or_else(|| {
                    anyhow!(
                        "remote daemon on `{}` did not return an operator token over SSH",
                        entry.alias
                    )
                })?
            };
            let http = reqwest::Client::builder()
                .no_proxy()
                .timeout(RPC_TIMEOUT)
                .build()?;
            return Ok(Self {
                entry: entry.clone(),
                base_url: resolved.local_url,
                token,
                http,
            });
        }

        let base_url = parse_http_endpoint(&entry.endpoint)?;
        let token = if !entry.token_env.is_empty() {
            read_token_env(&entry.alias, &entry.token_env)?
        } else {
            String::new()
        };
        let mut builder = reqwest::Client::builder().timeout(RPC_TIMEOUT);
        if entry.no_proxy == Some(true) || is_loopback_url(&base_url) {
            builder = builder.no_proxy();
        }
        if let Some(ca_path) = entry.ca_cert.as_deref() {
            let pem = std::fs::read(ca_path)
                .with_context(|| format!("read ca_cert `{ca_path}` for host `{}`", entry.alias))?;
            let cert = reqwest::Certificate::from_pem(&pem)
                .with_context(|| format!("parse ca_cert `{ca_path}` for host `{}`", entry.alias))?;
            builder = builder.add_root_certificate(cert);
        }
        let http = builder.build()?;
        Ok(Self {
            entry: entry.clone(),
            base_url,
            token,
            http,
        })
    }

    pub async fn rpc(&self, method: &str, params: serde_json::Value) -> Result<serde_json::Value> {
        let url = self.base_url.join("rpc")?;
        let body = serde_json::json!({
            "jsonrpc": "2.0",
            "id": Uuid::now_v7().to_string(),
            "method": method,
            "params": params,
        });
        let mut req = self.http.post(url).json(&body);
        if !self.token.is_empty() {
            req = req.bearer_auth(&self.token);
        }
        let resp = req
            .send()
            .await
            .with_context(|| format!("RPC `{method}` to remote host `{}` failed", self.entry.alias))?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            bail!(
                "remote host `{}` returned HTTP {} for `{method}`: {}",
                self.entry.alias,
                status.as_u16(),
                text.chars().take(240).collect::<String>()
            );
        }
        let payload: serde_json::Value = serde_json::from_str(&text).with_context(|| {
            format!(
                "remote host `{}` returned invalid JSON for `{method}`",
                self.entry.alias
            )
        })?;
        if let Some(error) = payload.get("error") {
            let msg = error
                .get("message")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown remote RPC error");
            let code = error.get("code").and_then(serde_json::Value::as_i64);
            match code {
                Some(code) => bail!("remote `{}` `{method}` error ({code}): {msg}", self.entry.alias),
                None => bail!("remote `{}` `{method}` error: {msg}", self.entry.alias),
            }
        }
        Ok(payload
            .get("result")
            .cloned()
            .unwrap_or(serde_json::Value::Null))
    }

    pub async fn probe(&self) -> RemoteHostProbe {
        let started = Instant::now();
        let ping = self.rpc("ping", serde_json::Value::Null).await;
        match ping {
            Ok(ping_val) => {
                let version = ping_val
                    .get("version")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned);
                let protocol_revision = self
                    .rpc("capabilities", serde_json::json!({}))
                    .await
                    .ok()
                    .and_then(|v| {
                        v.get("protocol_revision")
                            .and_then(serde_json::Value::as_u64)
                            .map(|n| n as u32)
                    });
                let sessions = self
                    .rpc("host.sessions", serde_json::json!({ "before": null, "limit": 50 }))
                    .await
                    .ok()
                    .and_then(|v| v.get("total").and_then(serde_json::Value::as_u64))
                    .map(|n| n as usize);
                RemoteHostProbe {
                    ok: true,
                    latency_ms: started.elapsed().as_millis() as u64,
                    version,
                    protocol_revision,
                    sessions,
                    error: None,
                }
            }
            Err(error) => RemoteHostProbe {
                ok: false,
                latency_ms: started.elapsed().as_millis() as u64,
                version: None,
                protocol_revision: None,
                sessions: None,
                error: Some(format!("{error:#}")),
            },
        }
    }

    pub async fn list_sessions(&self, limit: usize) -> Result<Vec<RemoteSessionEntry>> {
        let limit = limit.clamp(1, 50);
        let page = self
            .rpc(
                "host.sessions",
                serde_json::json!({ "before": null, "limit": limit }),
            )
            .await?;
        let sessions = page
            .get("sessions")
            .and_then(serde_json::Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut out = Vec::with_capacity(sessions.len());
        for item in sessions {
            let Some(sid) = item
                .get("id")
                .or_else(|| item.get("session_id"))
                .and_then(serde_json::Value::as_str)
            else {
                continue;
            };
            let title = item
                .get("title")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_owned();
            let project_root = item
                .get("project_root")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            let default_flow = item
                .get("default_flow")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            let status = item
                .get("status")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            let updated_at = item
                .get("updated_at")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            let handle = match &default_flow {
                Some(flow) => format!("{}:{sid}/{flow}", self.entry.alias),
                None => format!("{}:{sid}", self.entry.alias),
            };
            out.push(RemoteSessionEntry {
                host: self.entry.alias.clone(),
                session_id: sid.to_owned(),
                default_flow,
                handle,
                title,
                project_root,
                status,
                updated_at,
            });
        }
        Ok(out)
    }

    pub async fn resolve_default_flow(&self, session_id: Uuid) -> Result<Uuid> {
        let view = self
            .rpc(
                "session.open",
                serde_json::json!({ "session_id": session_id }),
            )
            .await?;
        if let Some(flow_str) = view
            .get("default_flow")
            .and_then(serde_json::Value::as_str)
            && let Ok(flow_id) = Uuid::parse_str(flow_str)
        {
            return Ok(flow_id);
        }
        let flows = self
            .rpc(
                "session.flows",
                serde_json::json!({ "session_id": session_id, "before": null, "limit": 10 }),
            )
            .await?;
        if let Some(first) = flows
            .get("flows")
            .and_then(serde_json::Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|f| {
                f.get("flow")
                    .and_then(|addr| addr.get("instance_id"))
                    .or_else(|| f.get("instance_id"))
                    .and_then(serde_json::Value::as_str)
            })
            && let Ok(flow_id) = Uuid::parse_str(first)
        {
            return Ok(flow_id);
        }
        // Empty session exists without any flow yet: bootstrap its default canonical flow!
        if let Some(catalog) = view.get("catalog").cloned() {
            let launched = self
                .rpc(
                    "session.bootstrap",
                    serde_json::json!({
                        "session_id": session_id,
                        "expected_catalog": catalog,
                    }),
                )
                .await?;
            if let Some(flow_str) = launched
                .get("flow")
                .and_then(|f| f.get("instance_id"))
                .and_then(serde_json::Value::as_str)
                && let Ok(flow_id) = Uuid::parse_str(flow_str)
            {
                return Ok(flow_id);
            }
        }
        bail!(
            "remote session `{}` on `{}` has no available flow",
            session_id,
            self.entry.alias
        )
    }

    pub async fn open_or_create_session(
        &self,
        project_path: &str,
        title: Option<&str>,
        create_new: bool,
    ) -> Result<RemoteOpenedSession> {
        let trimmed_path = project_path.trim().trim_end_matches('/');
        ensure!(!trimmed_path.is_empty(), "project_path cannot be empty");

        if !create_new {
            let existing = self.list_sessions(50).await?;
            if let Some(found) = existing.into_iter().find(|s| {
                s.project_root
                    .as_deref()
                    .map(|p| p.trim().trim_end_matches('/'))
                    == Some(trimmed_path)
            }) && let Ok(sid) = Uuid::parse_str(&found.session_id)
            {
                let iid = match found
                    .default_flow
                    .as_deref()
                    .and_then(|id| Uuid::parse_str(id).ok())
                {
                    Some(id) => id,
                    None => self.resolve_default_flow(sid).await?,
                };
                return Ok(RemoteOpenedSession {
                    host: self.entry.alias.clone(),
                    session_id: sid,
                    instance_id: iid,
                    handle: format!("{}:{sid}/{iid}", self.entry.alias),
                    title: found.title,
                    project_root: found.project_root,
                    created: false,
                });
            }
        }

        let new_session_id = Uuid::now_v7();
        let default_title = title
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                Path::new(trimmed_path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "Remote session".into())
            });
        let created_view = self
            .rpc(
                "session.create",
                serde_json::json!({
                    "session_id": new_session_id,
                    "title": default_title,
                    "project_root": trimmed_path,
                }),
            )
            .await?;
        let catalog = created_view
            .get("catalog")
            .cloned()
            .context("remote session.create response missing catalog cursor")?;
        let launched = self
            .rpc(
                "session.bootstrap",
                serde_json::json!({
                    "session_id": new_session_id,
                    "expected_catalog": catalog,
                }),
            )
            .await?;
        let instance_id = launched
            .get("flow")
            .and_then(|f| f.get("instance_id"))
            .and_then(serde_json::Value::as_str)
            .and_then(|s| Uuid::parse_str(s).ok())
            .context("remote session.bootstrap response missing flow instance_id")?;
        Ok(RemoteOpenedSession {
            host: self.entry.alias.clone(),
            session_id: new_session_id,
            instance_id,
            handle: format!("{}:{new_session_id}/{instance_id}", self.entry.alias),
            title: created_view
                .get("title")
                .and_then(serde_json::Value::as_str)
                .unwrap_or(&default_title)
                .to_owned(),
            project_root: created_view
                .get("project_root")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
                .or_else(|| Some(trimmed_path.to_owned())),
            created: true,
        })
    }

    pub async fn latest_output_publication(
        &self,
        session_id: Uuid,
        instance_id: Uuid,
        after: Option<Uuid>,
    ) -> Result<Option<(Option<Uuid>, String)>> {
        let mut cursor = after;
        let mut latest: Option<(Option<Uuid>, String)> = None;
        for _ in 0..16 {
            let page = self
                .rpc(
                    "flow.output",
                    serde_json::json!({
                        "flow": { "session_id": session_id, "instance_id": instance_id },
                        "after": cursor,
                        "limit": 50,
                    }),
                )
                .await?;
            let next = page
                .get("next")
                .and_then(serde_json::Value::as_str)
                .and_then(|s| Uuid::parse_str(s).ok());
            if let Some(messages) = page.get("messages").and_then(serde_json::Value::as_array)
                && let Some(last) = messages.last()
            {
                let text = extract_publication_text(last);
                let pub_id = last
                    .get("publication_id")
                    .or_else(|| last.get("id"))
                    .and_then(serde_json::Value::as_str)
                    .and_then(|s| Uuid::parse_str(s).ok())
                    .or(next);
                latest = Some((pub_id, text));
            }
            let has_more = page
                .get("has_more")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            if !has_more || next.is_none() || next == cursor {
                break;
            }
            cursor = next;
        }
        Ok(latest)
    }

    pub async fn read_output(
        &self,
        session_id: Uuid,
        instance_id: Uuid,
    ) -> Result<RemoteFlowOutput> {
        let obs = self
            .rpc(
                "flow.get",
                serde_json::json!({
                    "flow": { "session_id": session_id, "instance_id": instance_id }
                }),
            )
            .await
            .ok();
        let status = obs
            .as_ref()
            .and_then(|v| v.get("state").or_else(|| v.get("status")))
            .map(summarize_flow_state)
            .unwrap_or_else(|| "unknown".into());
        let latest = self
            .latest_output_publication(session_id, instance_id, None)
            .await?;
        let (publication_id, output) = match latest {
            Some((id, text)) => (id.map(|u| u.to_string()), Some(text)),
            None => (None, None),
        };
        Ok(RemoteFlowOutput {
            host: self.entry.alias.clone(),
            handle: format!("{}:{session_id}/{instance_id}", self.entry.alias),
            session_id: session_id.to_string(),
            instance_id: instance_id.to_string(),
            status,
            publication_id,
            output,
        })
    }

    pub async fn interject(
        &self,
        session_id: Uuid,
        instance_id: Uuid,
        text: &str,
        delivery: DeliveryMode,
        request_id: Uuid,
    ) -> Result<RemoteInterjectReceipt> {
        // Capture current latest public FinalAnswer ID BEFORE submitting so a fast remote flow
        // cannot race ahead of our reply watcher.
        let baseline_publication_id = self
            .latest_output_publication(session_id, instance_id, None)
            .await
            .ok()
            .flatten()
            .and_then(|(id, _)| id);

        let method = match delivery {
            DeliveryMode::AtBoundary => "flow.nudge",
            _ => "flow.submit",
        };
        let params = serde_json::json!({
            "flow": { "session_id": session_id, "instance_id": instance_id },
            "request_id": request_id,
            "user": { "text": text },
            "invocation": {},
        });
        let res = match self.rpc(method, params.clone()).await {
            Ok(v) => v,
            Err(_) if method == "flow.nudge" => self.rpc("flow.submit", params).await?,
            Err(err) => return Err(err),
        };
        let status = res
            .get("status")
            .and_then(serde_json::Value::as_str)
            .or_else(|| {
                res.get("acceptance")
                    .and_then(|a| a.get("status"))
                    .and_then(serde_json::Value::as_str)
            })
            .unwrap_or("accepted")
            .to_owned();
        Ok(RemoteInterjectReceipt {
            host: self.entry.alias.clone(),
            handle: format!("{}:{session_id}/{instance_id}", self.entry.alias),
            request_id,
            accepted: true,
            status,
            baseline_publication_id,
        })
    }
}

/// Spawn a detached background watcher that waits for the remote flow's next committed
/// `FinalAnswer` after `baseline_pub_id` and delivers it straight into the local caller's
/// durable inbox (auto-reconnecting over SSH/HTTP if the connection blips).
pub(crate) fn spawn_remote_reply_watcher(
    local_host: WeakRuntimeHost,
    local_recipient: FlowRef,
    entry: ConfiguredHostEntry,
    remote_session_id: Uuid,
    remote_instance_id: Uuid,
    baseline_pub_id: Option<Uuid>,
    watch_id: Uuid,
) {
    tokio::spawn(async move {
        let started = Instant::now();
        let remote_handle = format!("{}:{remote_session_id}/{remote_instance_id}", entry.alias);
        let remote_flow_ref = FlowRef {
            session_id: remote_session_id.into(),
            instance_id: atman_rt::FlowInstanceId(remote_instance_id.into()),
        };
        let mut client_opt = RemoteHostClient::connect(&entry).await.ok();
        let mut backoff = REPLY_WATCH_POLL;

        while started.elapsed() < REPLY_WATCH_MAX_DURATION {
            let Ok(host) = local_host.upgrade() else {
                return;
            };
            let Ok(worker) = host.flow(&local_recipient).await else {
                return;
            };
            if worker.is_stopped() {
                return;
            }
            drop(worker);
            drop(host);

            if client_opt.is_none() {
                client_opt = RemoteHostClient::connect(&entry).await.ok();
            }
            if let Some(client) = client_opt.as_ref() {
                match client
                    .latest_output_publication(
                        remote_session_id,
                        remote_instance_id,
                        baseline_pub_id,
                    )
                    .await
                {
                    Ok(Some((pub_id, answer_text)))
                        if pub_id != baseline_pub_id || baseline_pub_id.is_none() =>
                    {
                        deliver_remote_reply(
                            &local_host,
                            &local_recipient,
                            watch_id,
                            &entry.alias,
                            &remote_handle,
                            &remote_flow_ref,
                            pub_id,
                            &answer_text,
                        )
                        .await;
                        return;
                    }
                    Ok(_) => {
                        backoff = REPLY_WATCH_POLL;
                    }
                    Err(_) => {
                        // Drop stale client so the next iteration re-establishes SSH/HTTP cleanly.
                        client_opt = None;
                        backoff = (backoff * 2).min(Duration::from_secs(5));
                    }
                }
            } else {
                backoff = (backoff * 2).min(Duration::from_secs(5));
            }
            tokio::time::sleep(backoff).await;
        }
    });
}

#[allow(clippy::too_many_arguments)]
async fn deliver_remote_reply(
    local_host: &WeakRuntimeHost,
    local_recipient: &FlowRef,
    watch_id: Uuid,
    host_alias: &str,
    remote_handle: &str,
    remote_flow: &FlowRef,
    publication_id: Option<Uuid>,
    answer_text: &str,
) {
    let Ok(host) = local_host.upgrade() else {
        return;
    };
    let Ok(worker) = host.flow(local_recipient).await else {
        return;
    };
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"atman:remote-reply-delivery:v1:");
    hasher.update(watch_id.as_bytes());
    if let Some(pub_id) = publication_id {
        hasher.update(pub_id.as_bytes());
    }
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&hasher.finalize().as_bytes()[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let delivery_request_id = Uuid::from_bytes(bytes);

    let request = DeliveryRequest {
        expected_head: None,
        request_id: delivery_request_id,
        sender: SenderIdentity::Host(host.generation()),
        recipient: local_recipient.clone(),
        delivery: DeliveryMode::AtBoundary,
        cause: None,
        correlation: Some(watch_id),
        scope: None,
        payload: InboxPayload::Watcher {
            subscription: watch_id,
            source: FlowEventRef {
                flow: remote_flow.clone(),
                sequence: 0,
                index: 0,
            },
            content: serde_json::json!({
                "kind": "remote_final_answer",
                "host": host_alias,
                "handle": remote_handle,
                "publication_id": publication_id.map(|u| u.to_string()),
                "answer": answer_text,
            }),
        },
    };
    let _ = worker.accept_input(request, |_| Ok(())).await;
}

fn read_token_env(alias: &str, token_env: &str) -> Result<String> {
    let value = std::env::var(token_env).with_context(|| {
        format!("Host `{alias}` requires environment variable `{token_env}` to be set")
    })?;
    ensure!(
        !value.is_empty() && value.bytes().all(|c| c.is_ascii_graphic()),
        "Host `{alias}` token env `{token_env}` is empty or contains invalid characters"
    );
    Ok(value)
}

fn extract_publication_text(msg: &serde_json::Value) -> String {
    if let Some(text) = msg.get("text").and_then(serde_json::Value::as_str) {
        return text.to_owned();
    }
    if let Some(content) = msg.get("content").and_then(serde_json::Value::as_str) {
        return content.to_owned();
    }
    if let Some(parts) = msg
        .get("message")
        .and_then(|m| m.get("parts"))
        .or_else(|| msg.get("parts"))
        .and_then(serde_json::Value::as_array)
    {
        let mut chunks = Vec::new();
        for part in parts {
            if let Some(text) = part.get("text").and_then(serde_json::Value::as_str) {
                chunks.push(text);
            }
        }
        if !chunks.is_empty() {
            return chunks.join("\n");
        }
    }
    msg.to_string()
}

fn summarize_flow_state(state: &serde_json::Value) -> String {
    if let Some(s) = state.as_str() {
        return s.to_owned();
    }
    if let Some(obj) = state.as_object() {
        if let Some(open) = obj.get("open") {
            return summarize_flow_state(open);
        }
        if let Some((key, _)) = obj.iter().next() {
            return key.clone();
        }
    }
    "unknown".into()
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
        let (_, created2) = save_host_entry_at(&path, updated.clone(), true).unwrap();
        assert!(!created2);

        let loaded = load_host_entry_at(&path, "build-box").unwrap();
        assert_eq!(loaded.endpoint, "ssh://build.example");
        assert_eq!(loaded.remote_port, Some(65100));
        assert_eq!(loaded.auto_start, Some(true));
    }

    #[test]
    fn parse_remote_handle_distinguishes_local_and_remote() {
        let sid = Uuid::now_v7();
        let iid = Uuid::now_v7();
        assert_eq!(
            parse_remote_handle(&format!("{sid}/{iid}"), None).unwrap(),
            None
        );
        assert_eq!(
            parse_remote_handle(&format!("comp:{sid}/{iid}"), None).unwrap(),
            Some(("comp".into(), sid, Some(iid)))
        );
        assert_eq!(
            parse_remote_handle(&format!("{sid}"), Some("comp")).unwrap(),
            Some(("comp".into(), sid, None))
        );
        assert_eq!(
            parse_remote_handle(&format!("{sid}/{iid}"), Some("local")).unwrap(),
            None
        );
    }
}
