//! Typed JSON-RPC 2.0 client for peer Atman Daemons over SSH tunnels or HTTP(S).

use std::{
    collections::HashMap,
    path::Path,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    flow_store::inbox::DeliveryMode,
    message::Message,
    ssh_tunnel::{SshEndpoint, SshTunnelSpec, global_ssh_tunnels},
};

use super::{
    config::{
        ConfiguredHostEntry, is_loopback_url, parse_http_endpoint, read_token_env,
        validate_host_entry,
    },
    wire::{
        PublishedOutputItem, WireConversationResponse, WireFlowExecution, WireFlowListPage,
        WireFlowOutputPage, WireFlowOverviewResponse, WireHostSessionsPage, WireInputConsumption,
        WireInputStatusResponse, WireSearchHistoryResponse, WireTerminalDirectory,
        WireTerminalFrame, conversation_item_to_message, extract_published_message,
    },
};

const RPC_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_SESSION_SCAN_PAGES: usize = 20;
const MAX_OUTPUT_PAGES: usize = 32;
pub(crate) const DEFAULT_CONVERSATION_MAX_PAGES: usize = 64;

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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flow_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loaded_flows: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RemoteSessionPage {
    pub host: String,
    pub sessions: Vec<RemoteSessionEntry>,
    pub next_cursor: Option<Uuid>,
    pub total: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct RemoteFlowEntry {
    pub host: String,
    pub handle: String,
    pub session_id: Uuid,
    pub instance_id: Uuid,
    pub entry: Option<String>,
    pub name: Option<String>,
    pub historical: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution: Option<serde_json::Value>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RemoteFlowPage {
    pub host: String,
    pub session_id: Uuid,
    pub instances: Vec<RemoteFlowEntry>,
    pub next_cursor: Option<Uuid>,
    pub total: usize,
    pub default_flow: Option<Uuid>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RemoteFlowStatus {
    pub host: String,
    pub handle: String,
    pub session_id: Uuid,
    pub instance_id: Uuid,
    pub status: String,
    pub loaded: bool,
    pub paused: bool,
    pub revision: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interruption: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request: Option<serde_json::Value>,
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
    pub pre_submit_busy: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RemoteHistoryScope {
    Session,
    Project,
    Host,
}

#[derive(Clone, Debug, Serialize)]
pub struct RemoteHistoryHit {
    pub host: String,
    pub session_id: String,
    pub seq: u64,
    pub kind: String,
    pub ts: String,
    pub snippet: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub preview: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RemoteHistorySearchResult {
    pub hits: Vec<RemoteHistoryHit>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RemoteInputConsumption {
    Pending,
    Cancelled,
    Committed { turn: Uuid },
    Unavailable,
}

#[derive(Clone, Debug, serde::Serialize)]
pub(super) struct RemotePendingApprovalSummary {
    pub request_id: Uuid,
    pub revision: u64,
    pub tool: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

#[derive(Clone, Debug, serde::Serialize)]
pub(super) struct RemoteWaitingFormSummary {
    pub form_id: Uuid,
    pub prompts: Vec<String>,
}

#[derive(Clone, Debug)]
pub(super) struct RemoteBlockingInteraction {
    pub fingerprint: String,
    pub approvals: Vec<RemotePendingApprovalSummary>,
    pub waiting_forms: Vec<RemoteWaitingFormSummary>,
    pub compact_review: Option<(Uuid, usize)>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
pub struct RemoteTerminalTaskSummary {
    pub id: Uuid,
    pub label: String,
    pub command: Option<String>,
    pub status: String,
    pub finished: bool,
}

#[derive(Clone, Debug)]
pub struct RemoteTerminalScreenSnapshot {
    pub task: RemoteTerminalTaskSummary,
    pub revision: String,
    pub exit_code: Option<i32>,
    /// `None` when `known_revision` matched and no screen change occurred.
    pub lines: Option<Vec<String>>,
}

static TUNNEL_INVALIDATIONS_BY_ENDPOINT: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();

/// Distinguish transient transport/tunnel failures from remote application or HTTP 4xx errors.
pub(crate) fn is_transport_error(err: &anyhow::Error) -> bool {
    let msg = format!("{err:#}").to_ascii_lowercase();
    // Remote JSON-RPC errors (`-32xxx`) and HTTP 4xx client errors are never transport drops.
    if msg.contains("error (-32") || msg.contains("returned http 4") {
        return false;
    }
    for cause in err.chain() {
        if let Some(req_err) = cause.downcast_ref::<reqwest::Error>() {
            return req_err.is_connect()
                || req_err.is_timeout()
                || req_err.is_body()
                || req_err.is_request();
        }
        if let Some(io_err) = cause.downcast_ref::<std::io::Error>() {
            return matches!(
                io_err.kind(),
                std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::ConnectionRefused
                    | std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::UnexpectedEof
                    | std::io::ErrorKind::TimedOut
                    | std::io::ErrorKind::NotConnected
            );
        }
    }
    msg.contains("connection refused")
        || msg.contains("connection reset")
        || msg.contains("connection closed")
        || msg.contains("connection aborted")
        || msg.contains("broken pipe")
        || msg.contains("unexpected eof")
        || msg.contains("channel closed")
        || msg.contains("error sending request")
        || msg.contains("error reading a body from connection")
        || msg.contains("timed out")
        || msg.contains("ssh tunnel")
        || msg.contains("dns error")
        || msg.contains("failed to lookup address")
        || msg.contains("returned http 502")
        || msg.contains("returned http 503")
        || msg.contains("returned http 504")
}

fn is_method_unavailable_error(error: &anyhow::Error) -> bool {
    let text = format!("{error:#}").to_ascii_lowercase();
    text.contains("(-32601)")
        || text.contains("method not found")
        || text.contains("unknown method")
        || text.contains("unsupported method")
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
                    anyhow::anyhow!(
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

    /// Tear down any cached SSH tunnel for this Host so the next `connect()` establishes a fresh
    /// tunnel after a Wi-Fi / VPN / network drop.
    pub fn invalidate_tunnel(&self) {
        let map = TUNNEL_INVALIDATIONS_BY_ENDPOINT.get_or_init(|| Mutex::new(HashMap::new()));
        *map.lock()
            .unwrap()
            .entry(self.entry.endpoint.trim().to_owned())
            .or_insert(0) += 1;
        if SshEndpoint::is_ssh_url(&self.entry.endpoint)
            && let Ok(parsed) = SshEndpoint::parse(&self.entry.endpoint)
            && let Ok(spec) = SshTunnelSpec::new(
                parsed,
                self.entry.remote_port,
                self.entry.auto_start,
                self.entry.remote_atman.clone(),
            )
        {
            global_ssh_tunnels().invalidate(&spec);
        }
    }

    /// Per-endpoint monotonic count of `invalidate_tunnel()` calls (safe across parallel tests).
    pub fn tunnel_invalidation_count_for(endpoint: &str) -> u64 {
        TUNNEL_INVALIDATIONS_BY_ENDPOINT
            .get()
            .and_then(|map| map.lock().unwrap().get(endpoint.trim()).copied())
            .unwrap_or(0)
    }

    pub async fn rpc(&self, method: &str, params: serde_json::Value) -> Result<serde_json::Value> {
        self.rpc_with_timeout(method, params, RPC_TIMEOUT).await
    }

    pub async fn rpc_with_timeout(
        &self,
        method: &str,
        params: serde_json::Value,
        timeout: Duration,
    ) -> Result<serde_json::Value> {
        let url = self.base_url.join("rpc")?;
        let body = serde_json::json!({
            "jsonrpc": "2.0",
            "id": Uuid::now_v7().to_string(),
            "method": method,
            "params": params,
        });
        let mut req = self.http.post(url).timeout(timeout).json(&body);
        if !self.token.is_empty() {
            req = req.bearer_auth(&self.token);
        }
        let resp = req.send().await.with_context(|| {
            format!(
                "RPC `{method}` to remote host `{}` failed",
                self.entry.alias
            )
        })?;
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
                Some(code) => {
                    bail!(
                        "remote `{}` `{method}` error ({code}): {msg}",
                        self.entry.alias
                    )
                }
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
                    .list_sessions(None, 1)
                    .await
                    .ok()
                    .map(|page| page.total);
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

    /// Read-only paginated session listing (`host.sessions`), preserving real `next` & `total`.
    pub async fn list_sessions(
        &self,
        before: Option<Uuid>,
        limit: usize,
    ) -> Result<RemoteSessionPage> {
        let limit = limit.clamp(1, 50);
        let raw = self
            .rpc(
                "host.sessions",
                serde_json::json!({ "before": before, "limit": limit }),
            )
            .await?;
        let page: WireHostSessionsPage = serde_json::from_value(raw).with_context(|| {
            format!(
                "decode `host.sessions` response from remote host `{}`",
                self.entry.alias
            )
        })?;
        let sessions = page
            .sessions
            .into_iter()
            .map(|item| {
                let default_flow = item.resolved_default_flow().map(|u| u.to_string());
                let status = item.resolved_status();
                let updated_at = item.resolved_timestamp();
                let (flow_count, loaded_flows, unavailable) = match &item.persistent {
                    Some(p) => (p.flow_count, p.loaded_flows, p.unavailable.clone()),
                    None => (None, None, None),
                };
                let sid_str = item.id.to_string();
                let handle = match &default_flow {
                    Some(flow) => format!("{}:{sid_str}/{flow}", self.entry.alias),
                    None => format!("{}:{sid_str}", self.entry.alias),
                };
                RemoteSessionEntry {
                    host: self.entry.alias.clone(),
                    session_id: sid_str,
                    default_flow,
                    handle,
                    title: item.title,
                    project_root: item.project_root,
                    status,
                    updated_at,
                    flow_count,
                    loaded_flows,
                    unavailable,
                }
            })
            .collect();
        Ok(RemoteSessionPage {
            host: self.entry.alias.clone(),
            sessions,
            next_cursor: page.next,
            total: page.total,
        })
    }

    /// Read-only paginated flow listing for one remote Session (`session.flows`). Never opens an execution owner.
    pub async fn list_instances(
        &self,
        session_id: Uuid,
        before: Option<Uuid>,
        limit: usize,
    ) -> Result<RemoteFlowPage> {
        let limit = limit.clamp(1, 50);
        let raw = self
            .rpc(
                "session.flows",
                serde_json::json!({
                    "session_id": session_id,
                    "before": before,
                    "limit": limit,
                }),
            )
            .await?;
        let page: WireFlowListPage = serde_json::from_value(raw).with_context(|| {
            format!(
                "decode `session.flows` response from remote host `{}`",
                self.entry.alias
            )
        })?;
        let instances = page
            .instances
            .into_iter()
            .map(|item| {
                let sid = item.flow.session_id;
                let iid = item.flow.instance_id;
                let name = item.map.and_then(|m| m.title.or(m.label));
                RemoteFlowEntry {
                    host: self.entry.alias.clone(),
                    handle: format!("{}:{sid}/{iid}", self.entry.alias),
                    session_id: sid,
                    instance_id: iid,
                    entry: item.entry,
                    name,
                    historical: item.historical,
                    execution: item.execution,
                }
            })
            .collect();
        Ok(RemoteFlowPage {
            host: self.entry.alias.clone(),
            session_id,
            instances,
            next_cursor: page.next,
            total: page.total,
            default_flow: page.default_flow,
        })
    }

    /// Read-only resolution of a session's default/first flow via `session.flows` ONLY.
    /// Never calls `session.open` or `session.bootstrap`, preserving cold/detached sessions.
    pub async fn resolve_default_flow_readonly(&self, session_id: Uuid) -> Result<Uuid> {
        let page = self.list_instances(session_id, None, 10).await?;
        if let Some(id) = page.default_flow {
            return Ok(id);
        }
        if let Some(first) = page.instances.first() {
            return Ok(first.instance_id);
        }
        bail!(
            "remote session `{}` on `{}` has no flow instances yet",
            session_id,
            self.entry.alias
        )
    }

    /// Write-path resolution of a session's flow: prefers read-only `session.flows`, and only
    /// bootstraps via `session.bootstrap` if the session is genuinely empty.
    pub async fn resolve_or_bootstrap_flow(&self, session_id: Uuid) -> Result<Uuid> {
        let raw = self
            .rpc(
                "session.flows",
                serde_json::json!({
                    "session_id": session_id,
                    "before": null,
                    "limit": 10,
                }),
            )
            .await?;
        let page: WireFlowListPage = serde_json::from_value(raw).with_context(|| {
            format!(
                "decode `session.flows` response from remote host `{}`",
                self.entry.alias
            )
        })?;
        if let Some(id) = page.default_flow {
            return Ok(id);
        }
        if let Some(first) = page.instances.first() {
            return Ok(first.flow.instance_id);
        }
        let catalog = page.catalog.ok_or_else(|| {
            anyhow::anyhow!(
                "remote session `{}` on `{}` has no flow instances and no catalog cursor to bootstrap",
                session_id,
                self.entry.alias
            )
        })?;
        let launched = self
            .rpc(
                "session.bootstrap",
                serde_json::json!({
                    "session_id": session_id,
                    "expected_catalog": catalog,
                }),
            )
            .await?;
        launched
            .get("flow")
            .and_then(|f| f.get("instance_id"))
            .and_then(serde_json::Value::as_str)
            .and_then(|s| Uuid::parse_str(s).ok())
            .with_context(|| {
                format!(
                    "remote session.bootstrap on `{}` returned no flow instance_id",
                    self.entry.alias
                )
            })
    }

    /// Read-only execution status (`flow.execution`) + optional `flow.input_status(request_id)`.
    /// Never calls `flow.get` and never opens an execution owner.
    pub async fn read_status(
        &self,
        session_id: Uuid,
        instance_id: Uuid,
        request_id: Option<Uuid>,
    ) -> Result<RemoteFlowStatus> {
        let exec = self.read_execution(session_id, instance_id).await?;
        let request = match request_id {
            Some(req_id) => Some(
                self.rpc(
                    "flow.input_status",
                    serde_json::json!({
                        "flow": { "session_id": session_id, "instance_id": instance_id },
                        "request_id": req_id,
                    }),
                )
                .await?,
            ),
            None => None,
        };
        let status = if !exec.loaded && exec.phase != "closed" {
            "detached".to_owned()
        } else {
            exec.phase
        };
        Ok(RemoteFlowStatus {
            host: self.entry.alias.clone(),
            handle: format!("{}:{session_id}/{instance_id}", self.entry.alias),
            session_id,
            instance_id,
            status,
            loaded: exec.loaded,
            paused: exec.paused,
            revision: exec.revision,
            interruption: exec.interruption,
            request,
        })
    }

    pub(crate) async fn read_execution(
        &self,
        session_id: Uuid,
        instance_id: Uuid,
    ) -> Result<WireFlowExecution> {
        let raw = self
            .rpc(
                "flow.execution",
                serde_json::json!({
                    "flow": { "session_id": session_id, "instance_id": instance_id },
                    "request_id": null,
                }),
            )
            .await?;
        serde_json::from_value(raw).with_context(|| {
            format!(
                "decode `flow.execution` response from remote host `{}`",
                self.entry.alias
            )
        })
    }

    /// Read-only `flow.input_status` for causal reply correlation in `reply_watch`.
    ///
    /// Distinguishes network/transport disconnects (`Err(...)`, triggering tunnel teardown and
    /// retry) from legacy peers that lack `flow.input_status` (`Ok(Unavailable)`).
    pub(super) async fn read_input_consumption(
        &self,
        session_id: Uuid,
        instance_id: Uuid,
        request_id: Uuid,
    ) -> Result<RemoteInputConsumption> {
        let raw = match self
            .rpc(
                "flow.input_status",
                serde_json::json!({
                    "flow": { "session_id": session_id, "instance_id": instance_id },
                    "request_id": request_id,
                }),
            )
            .await
        {
            Ok(raw) => raw,
            Err(err) if is_method_unavailable_error(&err) => {
                return Ok(RemoteInputConsumption::Unavailable);
            }
            Err(err) => return Err(err),
        };
        let Ok(parsed) = serde_json::from_value::<WireInputStatusResponse>(raw) else {
            return Ok(RemoteInputConsumption::Unavailable);
        };
        Ok(match parsed.observation {
            Some(obs) => match obs.input {
                WireInputConsumption::Pending => RemoteInputConsumption::Pending,
                WireInputConsumption::Cancelled {} => RemoteInputConsumption::Cancelled,
                WireInputConsumption::Committed { lease } => {
                    RemoteInputConsumption::Committed { turn: lease.turn }
                }
            },
            None => RemoteInputConsumption::Unavailable,
        })
    }

    /// Read-only probe of pending operator permission approvals, waiting forms, and compaction
    /// reviews on a remote Flow without attaching an execution owner.
    pub(super) async fn read_blocking_interactions(
        &self,
        session_id: Uuid,
        instance_id: Uuid,
    ) -> Result<Option<RemoteBlockingInteraction>> {
        use super::wire::{
            WireApprovalQueueResponse, WireConversationResponse, WireInteractionsResponse,
        };

        let flow = serde_json::json!({ "session_id": session_id, "instance_id": instance_id });
        let mut approvals = Vec::new();
        match self
            .rpc("flow.approval_queue", serde_json::json!({ "flow": flow }))
            .await
        {
            Ok(raw) => {
                if let Ok(WireApprovalQueueResponse::Ready { requests }) =
                    serde_json::from_value(raw)
                {
                    for row in requests {
                        approvals.push(RemotePendingApprovalSummary {
                            request_id: row.request_id,
                            revision: row.revision,
                            tool: row.tool,
                            intent: row.detail.intent,
                            preview: row.detail.preview,
                        });
                    }
                }
            }
            Err(err) if is_method_unavailable_error(&err) => {}
            Err(err) => return Err(err),
        }

        let mut waiting_forms = Vec::new();
        let mut compact_review = None;
        let head_opt = match self
            .rpc(
                "flow.conversation",
                serde_json::json!({
                    "flow": flow,
                    "before": null,
                    "limit": 1,
                    "include_source_parts": false,
                }),
            )
            .await
        {
            Ok(raw) => match serde_json::from_value::<WireConversationResponse>(raw) {
                Ok(WireConversationResponse::Ready { page }) => page.head,
                _ => None,
            },
            Err(err) if is_method_unavailable_error(&err) => None,
            Err(err) => return Err(err),
        };
        if let Some(head) = head_opt {
            match self
                .rpc(
                    "flow.interactions",
                    serde_json::json!({ "flow": flow, "head": head }),
                )
                .await
            {
                Ok(raw) => {
                    if let Ok(WireInteractionsResponse::Ready { forms, compact }) =
                        serde_json::from_value(raw)
                    {
                        for form in forms {
                            if form.timing.eq_ignore_ascii_case("waiting") {
                                waiting_forms.push(RemoteWaitingFormSummary {
                                    form_id: form.id,
                                    prompts: form.questions.into_iter().map(|q| q.prompt).collect(),
                                });
                            }
                        }
                        if let Some(c) = compact {
                            compact_review = Some((c.id, c.slice_count));
                        }
                    }
                }
                Err(err) if is_method_unavailable_error(&err) => {}
                Err(err) => return Err(err),
            }
        }

        if approvals.is_empty() && waiting_forms.is_empty() && compact_review.is_none() {
            return Ok(None);
        }

        approvals.sort_by_key(|a| (a.request_id, a.revision));
        waiting_forms.sort_by_key(|f| f.form_id);
        let mut hasher = blake3::Hasher::new();
        for a in &approvals {
            hasher.update(b"approval:");
            hasher.update(a.request_id.as_bytes());
            hasher.update(&a.revision.to_le_bytes());
        }
        for f in &waiting_forms {
            hasher.update(b"form:");
            hasher.update(f.form_id.as_bytes());
        }
        if let Some((cid, count)) = &compact_review {
            hasher.update(b"compact:");
            hasher.update(cid.as_bytes());
            hasher.update(&(*count as u64).to_le_bytes());
        }
        let fingerprint = hasher.finalize().to_hex().to_string();
        Ok(Some(RemoteBlockingInteraction {
            fingerprint,
            approvals,
            waiting_forms,
            compact_review,
        }))
    }

    /// Read-only list of PTY terminals owned by a remote Flow (`flow.terminals`).
    pub async fn list_flow_terminals(
        &self,
        session_id: Uuid,
        instance_id: Uuid,
    ) -> Result<Vec<RemoteTerminalTaskSummary>> {
        let mut offset = 0usize;
        let mut tasks = Vec::new();
        for _ in 0..8 {
            let raw = self
                .rpc(
                    "flow.terminals",
                    serde_json::json!({
                        "flow": { "session_id": session_id, "instance_id": instance_id },
                        "offset": offset,
                    }),
                )
                .await?;
            let dir: WireTerminalDirectory = serde_json::from_value(raw).with_context(|| {
                format!(
                    "decode `flow.terminals` response from remote host `{}`",
                    self.entry.alias
                )
            })?;
            let batch_len = dir.tasks.len();
            for t in dir.tasks {
                tasks.push(RemoteTerminalTaskSummary {
                    id: t.id,
                    label: t.label,
                    command: t.command,
                    status: t.status,
                    finished: t.finished,
                });
            }
            if batch_len < 32 {
                break;
            }
            offset += batch_len;
        }
        Ok(tasks)
    }

    /// Read-only incremental PTY screen snapshot (`flow.terminal_screen`), passing `known_revision`
    /// so unchanged screens return `lines: None` with zero line transfer overhead.
    pub async fn read_terminal_screen(
        &self,
        session_id: Uuid,
        instance_id: Uuid,
        task_id: Uuid,
        known_revision: Option<&str>,
    ) -> Result<RemoteTerminalScreenSnapshot> {
        let raw = self
            .rpc(
                "flow.terminal_screen",
                serde_json::json!({
                    "flow": { "session_id": session_id, "instance_id": instance_id },
                    "task": task_id,
                    "top": 0,
                    "left": 0,
                    "known": known_revision,
                }),
            )
            .await?;
        let frame: WireTerminalFrame = serde_json::from_value(raw).with_context(|| {
            format!(
                "decode `flow.terminal_screen` response from remote host `{}`",
                self.entry.alias
            )
        })?;
        let lines = frame.lines.map(|rows| {
            rows.into_iter()
                .map(|runs| {
                    let mut line = String::new();
                    for run in runs {
                        line.push_str(&run.text);
                    }
                    line.trim_end().to_owned()
                })
                .collect()
        });
        Ok(RemoteTerminalScreenSnapshot {
            task: RemoteTerminalTaskSummary {
                id: frame.task.id,
                label: frame.task.label,
                command: frame.task.command,
                status: frame.task.status,
                finished: frame.task.finished,
            },
            revision: frame.revision,
            exit_code: frame.exit_code,
            lines,
        })
    }

    /// Read-only paginated list of public `FinalAnswer` publications after `after`.
    pub async fn list_output_publications(
        &self,
        session_id: Uuid,
        instance_id: Uuid,
        after: Option<Uuid>,
    ) -> Result<Vec<PublishedOutputItem>> {
        let mut cursor = after;
        let mut out = Vec::new();
        for _ in 0..MAX_OUTPUT_PAGES {
            let raw = self
                .rpc(
                    "flow.output",
                    serde_json::json!({
                        "flow": { "session_id": session_id, "instance_id": instance_id },
                        "after": cursor,
                        "limit": 50,
                    }),
                )
                .await?;
            let page: WireFlowOutputPage = serde_json::from_value(raw).with_context(|| {
                format!(
                    "decode `flow.output` response from remote host `{}`",
                    self.entry.alias
                )
            })?;
            for msg in &page.messages {
                let mut item = extract_published_message(msg);
                if item.publication_id.is_none() {
                    item.publication_id = page.next;
                }
                out.push(item);
            }
            if !page.has_more || page.next.is_none() || page.next == cursor {
                break;
            }
            cursor = page.next;
        }
        Ok(out)
    }

    /// Read-only full public output concatenated across all `FinalAnswer` publications, plus
    /// execution status via read-only `flow.execution`.
    pub async fn read_output(
        &self,
        session_id: Uuid,
        instance_id: Uuid,
    ) -> Result<RemoteFlowOutput> {
        let status = match self.read_execution(session_id, instance_id).await {
            Ok(exec) if !exec.loaded && exec.phase != "closed" => "detached".to_owned(),
            Ok(exec) => exec.phase,
            Err(_) => "unknown".to_owned(),
        };
        let pubs = self
            .list_output_publications(session_id, instance_id, None)
            .await?;
        let publication_id = pubs
            .last()
            .and_then(|p| p.publication_id)
            .map(|u| u.to_string());
        let joined: Vec<&str> = pubs
            .iter()
            .map(|p| p.text.as_str())
            .filter(|t| !t.is_empty())
            .collect();
        let output = if joined.is_empty() {
            None
        } else {
            Some(joined.join("\n"))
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

    /// Read-only chronological conversation transcript via `flow.conversation` (paginating backwards
    /// via `before`, then reversing pages into oldest→newest order matching local `memory.history.read`).
    pub async fn read_conversation(
        &self,
        session_id: Uuid,
        instance_id: Uuid,
        max_pages: usize,
    ) -> Result<Vec<Message>> {
        let mut pages: Vec<Vec<Message>> = Vec::new();
        let mut before: Option<serde_json::Value> = None;
        for _ in 0..max_pages.max(1) {
            let raw = self
                .rpc(
                    "flow.conversation",
                    serde_json::json!({
                        "flow": { "session_id": session_id, "instance_id": instance_id },
                        "before": before,
                        "limit": 32,
                        "include_source_parts": false,
                    }),
                )
                .await?;
            let resp: WireConversationResponse =
                serde_json::from_value(raw).with_context(|| {
                    format!(
                        "decode `flow.conversation` response from remote host `{}`",
                        self.entry.alias
                    )
                })?;
            match resp {
                WireConversationResponse::Ready { page } => {
                    let msgs: Vec<Message> = page
                        .items
                        .into_iter()
                        .filter_map(conversation_item_to_message)
                        .collect();
                    let next_before = page.before;
                    if !msgs.is_empty() {
                        pages.push(msgs);
                    }
                    match next_before {
                        Some(cursor) => before = Some(cursor),
                        None => break,
                    }
                }
                WireConversationResponse::Capacity {
                    kind,
                    required_at_least,
                    allowed,
                } => {
                    bail!(
                        "remote `{}` conversation page hit capacity limit `{kind}` (required {required_at_least}, allowed {allowed})",
                        self.entry.alias
                    );
                }
            }
        }
        pages.reverse();
        Ok(pages.into_iter().flatten().collect())
    }

    /// Read-only history search via `host.history_search` (for `Host` scope) or `flow.history_search`
    /// (for `Session` / `Project` scope).
    pub async fn search_history(
        &self,
        query: &str,
        scope: RemoteHistoryScope,
        target: Option<(Uuid, Uuid)>,
    ) -> Result<RemoteHistorySearchResult> {
        let raw = match scope {
            RemoteHistoryScope::Host => {
                self.rpc("host.history_search", serde_json::json!({ "query": query }))
                    .await?
            }
            RemoteHistoryScope::Session | RemoteHistoryScope::Project => {
                let (sid, iid) = target.ok_or_else(|| {
                    anyhow::anyhow!(
                        "remote history search with session/project scope requires a target session_id"
                    )
                })?;
                let scope_str = match scope {
                    RemoteHistoryScope::Session => "session",
                    RemoteHistoryScope::Project => "project",
                    RemoteHistoryScope::Host => unreachable!(),
                };
                self.rpc(
                    "flow.history_search",
                    serde_json::json!({
                        "flow": { "session_id": sid, "instance_id": iid },
                        "scope": scope_str,
                        "query": query,
                    }),
                )
                .await?
            }
        };
        let parsed: WireSearchHistoryResponse = serde_json::from_value(raw).with_context(|| {
            format!(
                "decode history search response from remote host `{}`",
                self.entry.alias
            )
        })?;
        let hits = parsed
            .hits
            .into_iter()
            .map(|h| RemoteHistoryHit {
                host: self.entry.alias.clone(),
                session_id: h.session,
                seq: h.sequence,
                kind: h.kind,
                ts: h.time,
                snippet: h.snippet,
                preview: h.preview,
            })
            .collect();
        Ok(RemoteHistorySearchResult {
            hits,
            warnings: parsed.warnings,
        })
    }

    /// Best-effort read-only `(title, project_root)` lookup for one remote session so tool results
    /// and UI cards identify the target session in human terms. Never opens an execution owner.
    pub async fn peek_session_metadata(
        &self,
        session_id: Uuid,
        instance_id: Uuid,
    ) -> (Option<String>, Option<String>) {
        let sid_str = session_id.to_string();
        if let Ok(page) = self.list_sessions(None, 50).await
            && let Some(found) = page.sessions.into_iter().find(|s| s.session_id == sid_str)
        {
            let title = (!found.title.trim().is_empty()).then_some(found.title);
            return (title, found.project_root);
        }
        let project_root = self
            .rpc(
                "flow.overview",
                serde_json::json!({
                    "flow": { "session_id": session_id, "instance_id": instance_id },
                }),
            )
            .await
            .ok()
            .and_then(|raw| serde_json::from_value::<WireFlowOverviewResponse>(raw).ok())
            .and_then(|overview| overview.project_root.map(|p| p.text))
            .filter(|s| !s.trim().is_empty());
        let title = self
            .list_instances(session_id, None, 10)
            .await
            .ok()
            .and_then(|page| {
                page.instances
                    .into_iter()
                    .find(|i| i.instance_id == instance_id)
                    .and_then(|i| i.name)
            })
            .filter(|s| !s.trim().is_empty());
        (title, project_root)
    }

    /// Read-only goal snapshot via `flow.overview` + `flow.execution`.
    /// Works on BOTH cold/detached and live/attached remote sessions without opening an execution owner
    /// or requiring a remote daemon upgrade.
    pub async fn read_goal(
        &self,
        session_id: Uuid,
        instance_id: Uuid,
    ) -> Result<serde_json::Value> {
        let raw = self
            .rpc(
                "flow.overview",
                serde_json::json!({
                    "flow": { "session_id": session_id, "instance_id": instance_id },
                }),
            )
            .await?;
        let overview: WireFlowOverviewResponse =
            serde_json::from_value(raw).with_context(|| {
                format!(
                    "decode `flow.overview` response from remote host `{}`",
                    self.entry.alias
                )
            })?;
        let status = self.read_status(session_id, instance_id, None).await?;
        let goal_json = overview.goal.map(|g| {
            serde_json::json!({
                "id": g.id,
                "revision": g.revision,
                "objective": g.objective.text,
                "objective_truncated": g.objective.truncated,
                "status": g.status,
                "pause_reason": g.pause_reason,
            })
        });
        Ok(serde_json::json!({
            "host": self.entry.alias,
            "handle": format!("{}:{session_id}/{instance_id}", self.entry.alias),
            "project_root": overview.project_root.map(|p| p.text),
            "goal": goal_json,
            "flow": status,
        }))
    }

    /// Open an existing remote session matching `project_path` (scanning across all pages up to
    /// `MAX_SESSION_SCAN_PAGES`), or create and bootstrap a new session bound to `project_path`.
    pub async fn open_or_create_session(
        &self,
        project_path: &str,
        title: Option<&str>,
        create_new: bool,
    ) -> Result<RemoteOpenedSession> {
        let trimmed_path = project_path.trim().trim_end_matches('/');
        ensure!(!trimmed_path.is_empty(), "project_path cannot be empty");

        if !create_new {
            let mut before: Option<Uuid> = None;
            for _ in 0..MAX_SESSION_SCAN_PAGES {
                let page = self.list_sessions(before, 50).await?;
                if let Some(found) = page.sessions.into_iter().find(|s| {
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
                        None => self.resolve_or_bootstrap_flow(sid).await?,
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
                match page.next_cursor {
                    Some(next) if Some(next) != before => before = Some(next),
                    _ => break,
                }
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

    pub async fn interject(
        &self,
        session_id: Uuid,
        instance_id: Uuid,
        text: &str,
        delivery: DeliveryMode,
        request_id: Uuid,
    ) -> Result<RemoteInterjectReceipt> {
        // Capture current latest public FinalAnswer ID and busy phase BEFORE submitting so a fast
        // remote flow cannot race ahead of our reply watcher and a busy turn won't be misread as
        // the reply to a `next_turn` submission.
        let baseline_publication_id = self
            .list_output_publications(session_id, instance_id, None)
            .await
            .ok()
            .and_then(|pubs| pubs.last().and_then(|p| p.publication_id));
        let pre_submit_busy = self
            .read_execution(session_id, instance_id)
            .await
            .ok()
            .is_some_and(|exec| match delivery {
                DeliveryMode::NextTurn => exec.is_active_turn_phase(),
                DeliveryMode::AtBoundary => exec.is_finishing_phase(),
                _ => false,
            });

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
            .get("acceptance")
            .and_then(|a| a.get("disposition"))
            .and_then(|d| {
                d.as_str().map(str::to_owned).or_else(|| {
                    d.get("state")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                })
            })
            .or_else(|| {
                res.get("status")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| "accepted".to_owned());
        Ok(RemoteInterjectReceipt {
            host: self.entry.alias.clone(),
            handle: format!("{}:{session_id}/{instance_id}", self.entry.alias),
            request_id,
            accepted: true,
            status,
            baseline_publication_id,
            pre_submit_busy,
        })
    }

    pub async fn teleport_probe(
        &self,
        project_slug: &str,
        remote_repo_hint: Option<&str>,
        manifest: &[crate::teleport::TeleportFileEntry],
    ) -> Result<Vec<String>> {
        let raw = self
            .rpc(
                "workspace.teleport_probe",
                serde_json::json!({
                    "project_slug": project_slug,
                    "remote_repo_hint": remote_repo_hint,
                    "manifest": manifest,
                }),
            )
            .await?;
        let missing = raw
            .get("missing_hashes")
            .and_then(serde_json::Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        Ok(missing)
    }

    pub async fn teleport_exec(
        &self,
        spec: &crate::teleport::TeleportExecSpec,
    ) -> Result<crate::teleport::TeleportExecOutcome> {
        self.teleport_exec_with_blobs(spec, true).await
    }

    pub async fn teleport_exec_with_blobs(
        &self,
        spec: &crate::teleport::TeleportExecSpec,
        include_blobs: bool,
    ) -> Result<crate::teleport::TeleportExecOutcome> {
        let rpc_timeout =
            Duration::from_millis(spec.timeout_ms.saturating_add(30_000)).max(RPC_TIMEOUT);
        let blobs = if include_blobs {
            spec.blobs.as_slice()
        } else {
            &[]
        };
        let raw = self
            .rpc_with_timeout(
                "workspace.teleport_exec",
                serde_json::json!({
                    "request_id": spec.request_id,
                    "project_slug": spec.project_slug,
                    "reuse_cache_key": spec.reuse_cache_key,
                    "manifest": spec.manifest,
                    "blobs": blobs,
                    "command": spec.command,
                    "cwd_rel": spec.cwd_rel,
                    "env": spec.env,
                    "pull_artifacts": spec.pull_artifacts,
                    "timeout_ms": spec.timeout_ms,
                }),
                rpc_timeout,
            )
            .await?;
        serde_json::from_value(raw).with_context(|| {
            format!(
                "decode `workspace.teleport_exec` response from remote host `{}`",
                self.entry.alias
            )
        })
    }
}
