//! Shared Foundation A: Durable Cross-Host Event-Driven Mesh Watchers (`mesh_watch`).
//!
//! Generalizes single-shot remote reply watching into persistent, cursor-resumable, anti-storm
//! cross-Host subscriptions over remote Flows (`FinalAnswer`, `TurnCompleted`, `InstanceClosed`,
//! plus blocking approval/form alerts) and remote PTY Terminals (`flow.terminal_screen` incremental
//! revision polling + exit code triggers).
//!
//! Records live atomically in `<session_storage_dir>/remote_mesh_watchers.json` so subscriptions
//! survive Wi-Fi/VPN drops, half-open SSH tunnels, local sleep, and full TUI/daemon restarts
//! without losing events or replaying pre-cursor history.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    error::RuntimeError,
    flow_runtime::host::WeakRuntimeHost,
    flow_store::{
        FlowRef,
        inbox::{DeliveryMode, DeliveryRequest, FlowEventRef, InboxPayload, SenderIdentity},
    },
};

use super::{
    client::{RemoteBlockingInteraction, RemoteHostClient},
    config::{ConfiguredHostEntry, load_host_entry_at, resolve_hosts_path},
    handle::derive_deterministic_uuid,
};

const MESH_WATCH_POLL: Duration = Duration::from_millis(350);
const MESH_WATCH_MAX_BACKOFF: Duration = Duration::from_secs(10);
const DEFAULT_PERSIST_COOLDOWN_MS: u64 = 10_000;
const MAX_COOLDOWN_MS: u64 = 3_600_000;
const MAX_RETAINED_INACTIVE: usize = 48;
const MAX_COALESCED_SAMPLES: usize = 5;
const PERSISTED_FILE_NAME: &str = "remote_mesh_watchers.json";

static ACTIVE_MESH_LOOPS: OnceLock<Mutex<HashMap<(Uuid, Uuid), CancellationToken>>> =
    OnceLock::new();
static MESH_PERSIST_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static MESH_WATCH_CHANGES: OnceLock<tokio::sync::watch::Sender<u64>> = OnceLock::new();

fn mesh_watch_changes_tx() -> &'static tokio::sync::watch::Sender<u64> {
    MESH_WATCH_CHANGES.get_or_init(|| tokio::sync::watch::channel(0).0)
}

fn notify_mesh_watchers_changed() {
    mesh_watch_changes_tx().send_modify(|rev| *rev = rev.wrapping_add(1));
}

/// Subscribe to any durable remote mesh watcher creation, status transition, or cancellation.
/// Used by `FlowWorker::wait_for_watchers` and `ActivityReader` to wake immediately without polling.
pub fn remote_mesh_watcher_change_signal() -> tokio::sync::watch::Receiver<u64> {
    mesh_watch_changes_tx().subscribe()
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

struct ActiveMeshLoopGuard {
    key: (Uuid, Uuid),
    cancel: CancellationToken,
}

impl ActiveMeshLoopGuard {
    fn try_acquire(host_generation: Uuid, watch_id: Uuid) -> Option<Self> {
        let map = ACTIVE_MESH_LOOPS.get_or_init(|| Mutex::new(HashMap::new()));
        let key = (host_generation, watch_id);
        let mut guard = map.lock().unwrap();
        if guard.contains_key(&key) {
            return None;
        }
        let cancel = CancellationToken::new();
        guard.insert(key, cancel.clone());
        Some(Self { key, cancel })
    }

    fn cancel_token(&self) -> CancellationToken {
        self.cancel.clone()
    }
}

impl Drop for ActiveMeshLoopGuard {
    fn drop(&mut self) {
        if let Some(map) = ACTIVE_MESH_LOOPS.get() {
            map.lock().unwrap().remove(&self.key);
        }
    }
}

fn cancel_active_mesh_watch_loops(watch_id: Uuid) {
    if let Some(map) = ACTIVE_MESH_LOOPS.get() {
        let guard = map.lock().unwrap();
        for (&(_, id), token) in guard.iter() {
            if id == watch_id {
                token.cancel();
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeshWatcherStatus {
    Active,
    Matched,
    Cancelled,
    Expired,
    Exited,
    SourceClosed,
}

impl MeshWatcherStatus {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Active)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MeshFlowWatchEvent {
    FinalAnswer,
    TurnCompleted { turn: Option<Uuid> },
    InstanceClosed,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MeshWatchTarget {
    Flow {
        session_id: Uuid,
        instance_id: Uuid,
        event: MeshFlowWatchEvent,
    },
    Terminal {
        session_id: Uuid,
        instance_id: Uuid,
        task_id: Uuid,
        label: String,
    },
}

impl MeshWatchTarget {
    pub fn remote_session_id(&self) -> Uuid {
        match self {
            Self::Flow { session_id, .. } | Self::Terminal { session_id, .. } => *session_id,
        }
    }

    pub fn remote_instance_id(&self) -> Uuid {
        match self {
            Self::Flow { instance_id, .. } | Self::Terminal { instance_id, .. } => *instance_id,
        }
    }

    pub fn display_handle(&self, host_alias: &str) -> String {
        match self {
            Self::Flow {
                session_id,
                instance_id,
                ..
            } => format!("{host_alias}:{session_id}/{instance_id}"),
            Self::Terminal {
                session_id,
                instance_id,
                task_id,
                ..
            } => format!("{host_alias}:{session_id}/{instance_id}/term/{task_id}"),
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
struct CoalescedPendingBatch {
    merged_count: u64,
    samples: Vec<String>,
    exit_code: Option<i32>,
    #[serde(default)]
    gap_detected: bool,
}

impl CoalescedPendingBatch {
    fn push_sample(&mut self, snippet: String) {
        if !snippet.is_empty() && !self.samples.contains(&snippet) {
            if self.samples.len() >= MAX_COALESCED_SAMPLES {
                self.samples.remove(1);
            }
            self.samples.push(snippet);
        }
    }

    fn record(&mut self, snippet: String, exit_code: Option<i32>, gap_detected: bool) {
        self.merged_count = self.merged_count.saturating_add(1);
        if exit_code.is_some() {
            self.exit_code = exit_code;
        }
        if gap_detected {
            self.gap_detected = true;
        }
        self.push_sample(snippet);
    }

    fn is_empty(&self) -> bool {
        self.merged_count == 0
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PersistedMeshWatcher {
    pub watch_id: Uuid,
    pub local_session_id: Uuid,
    pub local_instance_id: Uuid,
    pub entry: ConfiguredHostEntry,
    #[serde(default)]
    pub hosts_path: Option<PathBuf>,
    pub target: MeshWatchTarget,
    pub pattern: Option<String>,
    pub once: bool,
    pub cooldown_ms: u64,
    pub max_fires: Option<u64>,
    pub status: MeshWatcherStatus,
    pub registered_at_unix_ms: u64,
    pub expires_at_unix_ms: Option<u64>,
    #[serde(default)]
    pub fires_count: u64,
    #[serde(default)]
    pub matched_total: u64,
    #[serde(default)]
    pub last_fired_unix_ms: Option<u64>,
    #[serde(default)]
    pub last_matched_at_unix_ms: Option<u64>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub authorized_by_durable_grant: bool,
    #[serde(default)]
    pub last_publication_id: Option<Uuid>,
    #[serde(default)]
    pub last_flow_revision: Option<u64>,
    #[serde(default)]
    pub last_flow_active: Option<bool>,
    #[serde(default)]
    pub last_active_turn: Option<Uuid>,
    #[serde(default)]
    last_completed_turn: Option<Uuid>,
    #[serde(default)]
    pub notified_interaction_fingerprint: Option<String>,
    #[serde(default)]
    pub last_terminal_revision: Option<String>,
    #[serde(default)]
    pub seen_terminal_lines: Vec<String>,
    #[serde(default)]
    pending_coalesced: CoalescedPendingBatch,
}

impl PersistedMeshWatcher {
    fn local_recipient(&self) -> FlowRef {
        FlowRef {
            session_id: self.local_session_id.into(),
            instance_id: atman_rt::FlowInstanceId(self.local_instance_id.into()),
        }
    }

    fn remote_flow_ref(&self) -> FlowRef {
        FlowRef {
            session_id: self.target.remote_session_id().into(),
            instance_id: atman_rt::FlowInstanceId(self.target.remote_instance_id().into()),
        }
    }

    fn refreshed_entry(&self) -> ConfiguredHostEntry {
        if let Ok(hosts_path) = resolve_hosts_path(self.hosts_path.as_deref())
            && let Ok(fresh) = load_host_entry_at(&hosts_path, &self.entry.alias)
        {
            return fresh;
        }
        self.entry.clone()
    }

    pub fn display_handle(&self) -> String {
        self.target.display_handle(&self.entry.alias)
    }

    pub fn pending_coalesced_count(&self) -> usize {
        self.pending_coalesced.merged_count as usize
    }

    pub fn pending_coalesced_gap_detected(&self) -> bool {
        self.pending_coalesced.gap_detected
    }
}

fn load_all_persisted(storage_dir: &Path) -> Vec<PersistedMeshWatcher> {
    let _lock = MESH_PERSIST_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap();
    let path = storage_dir.join(PERSISTED_FILE_NAME);
    let Ok(bytes) = std::fs::read(&path) else {
        return Vec::new();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

fn mutate_persisted<R>(
    storage_dir: &Path,
    f: impl FnOnce(&mut Vec<PersistedMeshWatcher>) -> R,
) -> R {
    let _lock = MESH_PERSIST_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap();
    let path = storage_dir.join(PERSISTED_FILE_NAME);
    let mut records: Vec<PersistedMeshWatcher> = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let out = f(&mut records);

    // Prune excess inactive history while keeping all active records and recent inactive ones.
    let inactive_total = records.iter().filter(|r| !r.status.is_active()).count();
    if inactive_total > MAX_RETAINED_INACTIVE {
        let mut to_drop = inactive_total - MAX_RETAINED_INACTIVE;
        records.retain(|r| {
            if !r.status.is_active() && to_drop > 0 {
                to_drop -= 1;
                false
            } else {
                true
            }
        });
    }
    write_persisted_locked(storage_dir, &path, &records);
    notify_mesh_watchers_changed();
    out
}

fn write_persisted_locked(storage_dir: &Path, path: &Path, records: &[PersistedMeshWatcher]) {
    if records.is_empty() {
        let _ = std::fs::remove_file(path);
        return;
    }
    if std::fs::create_dir_all(storage_dir).is_err() {
        return;
    }
    let tmp = storage_dir.join(format!(".{PERSISTED_FILE_NAME}.tmp.{}", Uuid::now_v7()));
    if let Ok(encoded) = serde_json::to_vec_pretty(records)
        && std::fs::write(&tmp, encoded).is_ok()
    {
        if std::fs::rename(&tmp, path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// List persisted mesh watchers belonging to `(session_storage_dir, local_instance_id)`.
pub fn list_remote_mesh_watchers(
    session_storage_dir: &Path,
    local_instance_id: Uuid,
    active_only: bool,
) -> Vec<PersistedMeshWatcher> {
    load_all_persisted(session_storage_dir)
        .into_iter()
        .filter(|r| {
            r.local_instance_id == local_instance_id && (!active_only || r.status.is_active())
        })
        .collect()
}

/// Non-blocking async variant of `list_remote_mesh_watchers` running disk I/O via `spawn_blocking`.
pub async fn list_remote_mesh_watchers_async(
    session_storage_dir: PathBuf,
    local_instance_id: Uuid,
    active_only: bool,
) -> Vec<PersistedMeshWatcher> {
    tokio::task::spawn_blocking(move || {
        list_remote_mesh_watchers(&session_storage_dir, local_instance_id, active_only)
    })
    .await
    .unwrap_or_default()
}

/// Cancel an active remote mesh watcher by `watch_id`. Returns `true` if owned by `local_instance_id`.
pub fn cancel_remote_mesh_watcher(
    session_storage_dir: &Path,
    local_instance_id: Uuid,
    watch_id: Uuid,
) -> bool {
    let found = mutate_persisted(session_storage_dir, |records| {
        if let Some(rec) = records
            .iter_mut()
            .find(|r| r.watch_id == watch_id && r.local_instance_id == local_instance_id)
        {
            if rec.status.is_active() {
                rec.status = MeshWatcherStatus::Cancelled;
            }
            true
        } else {
            false
        }
    });
    if found {
        cancel_active_mesh_watch_loops(watch_id);
    }
    found
}

/// Non-blocking async variant of `cancel_remote_mesh_watcher` running disk I/O via `spawn_blocking`.
pub async fn cancel_remote_mesh_watcher_async(
    session_storage_dir: PathBuf,
    local_instance_id: Uuid,
    watch_id: Uuid,
) -> bool {
    tokio::task::spawn_blocking(move || {
        cancel_remote_mesh_watcher(&session_storage_dir, local_instance_id, watch_id)
    })
    .await
    .unwrap_or(false)
}

/// Resume all active persisted mesh watchers for a Session upon `RuntimeHost::attach_session`.
pub(crate) fn resume_persisted_remote_mesh_watchers(
    local_host: WeakRuntimeHost,
    session_id: Uuid,
    storage_dir: &Path,
) {
    let path = storage_dir.join(PERSISTED_FILE_NAME);
    if !path.exists() {
        return;
    }
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let storage_dir = storage_dir.to_path_buf();
    runtime.spawn(async move {
        let records = tokio::task::spawn_blocking({
            let storage_dir = storage_dir.clone();
            move || load_all_persisted(&storage_dir)
        })
        .await
        .unwrap_or_default();
        for record in records {
            if record.local_session_id == session_id && record.status.is_active() {
                spawn_mesh_watcher_loop(local_host.clone(), storage_dir.clone(), record);
            }
        }
    });
}

pub struct RegisterMeshWatcherArgs {
    pub local_host: WeakRuntimeHost,
    pub local_recipient: FlowRef,
    pub session_storage_dir: PathBuf,
    pub entry: ConfiguredHostEntry,
    pub hosts_path: Option<PathBuf>,
    pub target: MeshWatchTarget,
    pub pattern: Option<String>,
    pub once: bool,
    pub cooldown_ms: Option<u64>,
    pub max_fires: Option<u64>,
    pub expires_at_unix_ms: Option<u64>,
    pub baseline_publication_id: Option<Uuid>,
    pub baseline_flow_revision: Option<u64>,
    pub baseline_flow_active: Option<bool>,
    pub baseline_active_turn: Option<Uuid>,
    pub baseline_terminal_revision: Option<String>,
    pub baseline_terminal_lines: Vec<String>,
    pub authorized_by_durable_grant: bool,
}

fn build_mesh_watcher_record(
    args: &RegisterMeshWatcherArgs,
) -> Result<PersistedMeshWatcher, RuntimeError> {
    if let Some(pat) = &args.pattern
        && pat.is_empty()
    {
        return Err(RuntimeError::ToolFailed(
            "watch: pattern must not be empty".into(),
        ));
    }
    let cooldown_ms = match args.cooldown_ms {
        Some(ms) if ms > MAX_COOLDOWN_MS => {
            return Err(RuntimeError::ToolFailed(format!(
                "watch: cooldown_ms must be <= {MAX_COOLDOWN_MS}"
            )));
        }
        Some(ms) => ms,
        None if args.once => 0,
        None => DEFAULT_PERSIST_COOLDOWN_MS,
    };
    if let Some(max) = args.max_fires
        && max == 0
    {
        return Err(RuntimeError::ToolFailed(
            "watch: max_fires must be >= 1".into(),
        ));
    }
    let watch_id = Uuid::now_v7();
    Ok(PersistedMeshWatcher {
        watch_id,
        local_session_id: args.local_recipient.session_id.0,
        local_instance_id: args.local_recipient.instance_id.0.0,
        entry: args.entry.clone(),
        hosts_path: args.hosts_path.clone(),
        target: args.target.clone(),
        pattern: args.pattern.clone(),
        once: args.once,
        cooldown_ms,
        max_fires: args.max_fires,
        status: MeshWatcherStatus::Active,
        registered_at_unix_ms: now_unix_ms(),
        expires_at_unix_ms: args.expires_at_unix_ms,
        fires_count: 0,
        matched_total: 0,
        last_fired_unix_ms: None,
        last_matched_at_unix_ms: None,
        last_error: None,
        authorized_by_durable_grant: args.authorized_by_durable_grant,
        last_publication_id: args.baseline_publication_id,
        last_flow_revision: args.baseline_flow_revision,
        last_flow_active: args.baseline_flow_active,
        last_active_turn: args.baseline_active_turn,
        last_completed_turn: None,
        notified_interaction_fingerprint: None,
        last_terminal_revision: args.baseline_terminal_revision.clone(),
        seen_terminal_lines: args.baseline_terminal_lines.clone(),
        pending_coalesced: CoalescedPendingBatch::default(),
    })
}

/// Persist and start a cross-Host mesh watcher, returning its stable `watch_id`.
pub fn register_remote_mesh_watcher(args: RegisterMeshWatcherArgs) -> Result<Uuid, RuntimeError> {
    let record = build_mesh_watcher_record(&args)?;
    let watch_id = record.watch_id;
    mutate_persisted(&args.session_storage_dir, |records| {
        records.push(record.clone());
    });
    spawn_mesh_watcher_loop(args.local_host, args.session_storage_dir, record);
    Ok(watch_id)
}

/// Async non-blocking variant of `register_remote_mesh_watcher` that persists via `spawn_blocking`.
pub async fn register_remote_mesh_watcher_async(
    args: RegisterMeshWatcherArgs,
) -> Result<Uuid, RuntimeError> {
    let record = build_mesh_watcher_record(&args)?;
    let watch_id = record.watch_id;
    let storage_dir = args.session_storage_dir.clone();
    let persisted = record.clone();
    tokio::task::spawn_blocking(move || {
        mutate_persisted(&storage_dir, |records| {
            records.push(persisted);
        });
    })
    .await
    .map_err(|e| RuntimeError::ToolFailed(format!("watch: persist mesh watcher failed: {e}")))?;
    spawn_mesh_watcher_loop(args.local_host, args.session_storage_dir, record);
    Ok(watch_id)
}

/// Normalize terminal screen lines into non-empty trimmed lines for ordered viewport diffing.
pub(crate) fn normalize_terminal_lines(lines: Vec<String>) -> Vec<String> {
    lines
        .into_iter()
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty())
        .collect()
}

/// Compute newly appended terminal lines between two normalized viewports using longest
/// suffix-prefix overlap. Returns `(new_lines, gap_detected)` where `gap_detected == true` when
/// a non-empty previous viewport shares zero overlap with a non-empty current viewport (complete
/// viewport turnover between polls).
fn diff_terminal_viewport(prev: &[String], curr: &[String]) -> (Vec<String>, bool) {
    if curr.is_empty() {
        return (Vec::new(), false);
    }
    if prev.is_empty() {
        return (curr.to_vec(), false);
    }
    if prev == curr {
        return (Vec::new(), false);
    }

    // 1. Longest suffix of `prev` matching a prefix of `curr`.
    let max_overlap = prev.len().min(curr.len());
    for len in (1..=max_overlap).rev() {
        if prev[prev.len() - len..] == curr[..len] {
            return (curr[len..].to_vec(), false);
        }
    }

    // 2. Handle an in-place rewrite of the bottom line (e.g. interactive prompt or `\r` progress)
    // followed by new output, using the stable lines above the last line.
    if prev.len() >= 2 {
        let prev_stable = &prev[..prev.len() - 1];
        let max_stable = prev_stable.len().min(curr.len());
        for len in (1..=max_stable).rev() {
            if prev_stable[prev_stable.len() - len..] == curr[..len] {
                return (curr[len..].to_vec(), false);
            }
        }
    } else if prev.len() == 1
        && (curr.len() == 1
            || curr
                .first()
                .is_some_and(|first| first.starts_with(&prev[0])))
    {
        return (curr.to_vec(), false);
    }

    // 3. Zero overlap between two non-empty viewports: complete viewport turnover!
    (curr.to_vec(), true)
}

fn match_pattern(text: &str, pattern: &str) -> Option<String> {
    if let Ok(re) = regex::RegexBuilder::new(pattern)
        .size_limit(1 << 20)
        .build()
    {
        if let Some(m) = re.find(text) {
            return Some(extract_matching_line(text, m.start()));
        }
        return None;
    }
    text.find(pattern)
        .map(|idx| extract_matching_line(text, idx))
}

fn extract_matching_line(text: &str, byte_idx: usize) -> String {
    let start = text[..byte_idx].rfind('\n').map_or(0, |p| p + 1);
    let end = text[byte_idx..]
        .find('\n')
        .map_or(text.len(), |p| byte_idx + p);
    let line = text[start..end].trim();
    if line.chars().count() > 240 {
        let mut s: String = line.chars().take(240).collect();
        s.push('…');
        s
    } else {
        line.to_owned()
    }
}

pub(crate) fn has_active_remote_mesh_watchers(session_dir: &Path, instance_id: Uuid) -> bool {
    let now_ms = now_unix_ms();
    load_all_persisted(session_dir).into_iter().any(|r| {
        r.local_instance_id == instance_id
            && r.status.is_active()
            && (r.expires_at_unix_ms.is_none_or(|exp| now_ms < exp)
                || !r.pending_coalesced.is_empty())
    })
}

fn is_currently_cancelled_on_disk(storage_dir: &Path, watch_id: Uuid) -> bool {
    load_all_persisted(storage_dir)
        .into_iter()
        .find(|r| r.watch_id == watch_id)
        .is_none_or(|r| !r.status.is_active())
}

async fn is_currently_cancelled_on_disk_async(storage_dir: PathBuf, watch_id: Uuid) -> bool {
    tokio::task::spawn_blocking(move || is_currently_cancelled_on_disk(&storage_dir, watch_id))
        .await
        .unwrap_or(false)
}

fn save_record(storage_dir: &Path, updated: &PersistedMeshWatcher) -> bool {
    mutate_persisted(storage_dir, |records| {
        if let Some(existing) = records.iter_mut().find(|r| r.watch_id == updated.watch_id) {
            // Honor external cancellation (`watcher.unwatch` / `:watchers` cancel) if it raced.
            if existing.status == MeshWatcherStatus::Cancelled {
                return false;
            }
            *existing = updated.clone();
            true
        } else {
            false
        }
    })
}

async fn save_record_async(storage_dir: PathBuf, updated: PersistedMeshWatcher) -> bool {
    tokio::task::spawn_blocking(move || save_record(&storage_dir, &updated))
        .await
        .unwrap_or(false)
}

async fn refreshed_entry_async(record: &PersistedMeshWatcher) -> ConfiguredHostEntry {
    let cloned = record.clone();
    tokio::task::spawn_blocking(move || cloned.refreshed_entry())
        .await
        .unwrap_or_else(|_| record.entry.clone())
}

#[derive(Debug, Eq, PartialEq)]
enum PollError {
    /// Transient transport/network/SSH tunnel outage (including SSH HTTP 401 after remote
    /// daemon restart or token rotation): invalidate tunnel + exponential backoff.
    Transport(String),
    /// Explicit permanent target-gone or client error (`Flow not found`, `Terminal owner is
    /// unavailable`, HTTP 400/403/404/410, non-SSH HTTP 401, JSON-RPC `-32601`/`-32602`):
    /// transition to `SourceClosed` WITHOUT touching the shared SSH tunnel!
    TargetGone(String),
    /// Transient application/server error (HTTP 500/429, JSON-RPC `-32603`, `"daemon is stopping"`,
    /// `"owner changed"`, `"busy"`, truncated/invalid JSON): exponential backoff WITHOUT
    /// invalidating the SSH tunnel and WITHOUT marking `SourceClosed`.
    TransientApp(String),
}

fn classify_poll_error(err: anyhow::Error, is_ssh: bool) -> PollError {
    let msg = format!("{err:#}");
    let lower = msg.to_ascii_lowercase();

    // 1. Transport drops + SSH HTTP 401 (remote daemon restart / rotated auto-token).
    if super::client::is_transport_error(&err) || (is_ssh && lower.contains("returned http 401")) {
        return PollError::Transport(msg);
    }

    // 2. Explicit transient server/rate-limit/internal RPC errors never kill a healthy watcher
    //    and never tear down the shared SSH tunnel.
    if lower.contains("returned http 5")
        || lower.contains("returned http 429")
        || lower.contains("error (-32603)")
    {
        return PollError::TransientApp(msg);
    }

    // 3. Explicit permanent client / target-gone errors.
    let is_permanent_http = lower.contains("returned http 400")
        || (!is_ssh && lower.contains("returned http 401"))
        || lower.contains("returned http 403")
        || lower.contains("returned http 404")
        || lower.contains("returned http 410");

    let is_permanent_rpc_code =
        lower.contains("error (-32601)") || lower.contains("error (-32602)");

    let is_gone_marker = lower.contains("not found")
        || lower.contains("no such")
        || lower.contains("does not exist")
        || lower.contains("terminal owner is unavailable")
        || lower.contains("terminal task is unavailable")
        || lower.contains("terminal task changed")
        || lower.contains("flow is closed");

    if is_permanent_http || is_permanent_rpc_code || is_gone_marker {
        return PollError::TargetGone(msg);
    }

    // 4. Everything else (e.g. `"daemon is stopping"`, `"owner changed"`, `"busy"`, truncated
    //    JSON) is treated as a transient application error: retry with backoff.
    PollError::TransientApp(msg)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FlushOutcome {
    Continued,
    ReachedLimit,
    Cancelled,
}

fn spawn_mesh_watcher_loop(
    local_host: WeakRuntimeHost,
    storage_dir: PathBuf,
    mut record: PersistedMeshWatcher,
) {
    let Ok(host) = local_host.upgrade() else {
        return;
    };
    let Some(guard) = ActiveMeshLoopGuard::try_acquire(host.generation(), record.watch_id) else {
        return;
    };
    let cancel_token = guard.cancel_token();
    drop(host);

    tokio::spawn(async move {
        let _guard = guard;
        let local_recipient = record.local_recipient();
        let remote_flow = record.remote_flow_ref();
        let mut entry = refreshed_entry_async(&record).await;
        let mut client_opt: Option<RemoteHostClient> = None;
        let mut backoff = MESH_WATCH_POLL;
        let mut poll_ticks: u64 = 0;
        let mut had_transport_outage = false;

        loop {
            if cancel_token.is_cancelled() {
                return;
            }
            let Ok(host) = local_host.upgrade() else {
                return;
            };
            if !host.is_session_attached(local_recipient.session_id.0) {
                return;
            }
            if record.authorized_by_durable_grant
                && let Ok(session) = host.session(local_recipient.session_id.0)
            {
                let target_host =
                    crate::flow_store::access::AccessTarget::RemoteHost(entry.alias.clone());
                let still_allowed = host.allows_durable_scope(
                    &session,
                    &local_recipient,
                    &target_host,
                    crate::flow_store::access::FlowAction::Watch,
                ) && host.allows_durable_scope(
                    &session,
                    &local_recipient,
                    &target_host,
                    crate::flow_store::access::FlowAction::ReadOutput,
                );
                if !still_allowed {
                    drop(host);
                    if cancel_token.is_cancelled() {
                        return;
                    }
                    let reason = format!("Remote host `{}` access revoked", entry.alias);
                    record.last_error = Some(reason.clone());
                    record.status = MeshWatcherStatus::SourceClosed;
                    if !save_record_async(storage_dir.clone(), record.clone()).await {
                        return;
                    }
                    if cancel_token.is_cancelled() {
                        return;
                    }
                    let _ = deliver_source_closed(
                        &local_host,
                        &local_recipient,
                        &remote_flow,
                        &entry.alias,
                        &record,
                        &reason,
                    )
                    .await;
                    return;
                }
            }
            drop(host);

            if (poll_ticks == 0 || poll_ticks % 8 == 0)
                && is_currently_cancelled_on_disk_async(storage_dir.clone(), record.watch_id).await
            {
                return;
            }

            let now_ms = now_unix_ms();
            if let Some(exp) = record.expires_at_unix_ms
                && now_ms >= exp
            {
                // Flush any matches buffered during the final cooldown window BEFORE expiring!
                if !record.pending_coalesced.is_empty() {
                    match flush_coalesced(
                        &local_host,
                        &local_recipient,
                        &remote_flow,
                        &storage_dir,
                        &entry.alias,
                        &cancel_token,
                        &mut record,
                        now_ms,
                    )
                    .await
                    {
                        FlushOutcome::Cancelled | FlushOutcome::ReachedLimit => return,
                        FlushOutcome::Continued => {}
                    }
                }
                if cancel_token.is_cancelled() {
                    return;
                }
                record.status = MeshWatcherStatus::Expired;
                if !save_record_async(storage_dir.clone(), record.clone()).await {
                    return;
                }
                if cancel_token.is_cancelled() {
                    return;
                }
                let _ = deliver_mesh_event_with_domain(
                    &local_host,
                    &local_recipient,
                    &remote_flow,
                    record.watch_id,
                    record.fires_count.saturating_add(1),
                    b"atman:remote-mesh-watch-expired:v1:",
                    serde_json::json!({
                        "kind": "remote_watch_expired",
                        "host": entry.alias,
                        "handle": record.display_handle(),
                        "pattern": record.pattern,
                    }),
                )
                .await;
                return;
            }

            if client_opt.is_none() {
                if poll_ticks > 0 {
                    entry = refreshed_entry_async(&record).await;
                }
                let connect_res = tokio::select! {
                    biased;
                    _ = cancel_token.cancelled() => return,
                    res = RemoteHostClient::connect(&entry) => res,
                };
                match connect_res {
                    Ok(client) => client_opt = Some(client),
                    Err(err) => {
                        let reason = format!("{err:#}");
                        had_transport_outage = true;
                        if record.last_error.as_deref() != Some(reason.as_str()) {
                            record.last_error = Some(reason);
                            if !save_record_async(storage_dir.clone(), record.clone()).await {
                                return;
                            }
                        }
                    }
                }
            }

            let is_ssh = crate::ssh_tunnel::SshEndpoint::is_ssh_url(&entry.endpoint);
            let mut transport_err: Option<String> = None;
            let mut target_gone: Option<String> = None;
            let mut transient_err: Option<String> = None;
            if let Some(client) = client_opt.as_ref() {
                let target_clone = record.target.clone();
                let poll_res = tokio::select! {
                    biased;
                    _ = cancel_token.cancelled() => return,
                    res = async {
                        match target_clone {
                            MeshWatchTarget::Flow {
                                session_id,
                                instance_id,
                                event,
                            } => {
                                poll_remote_flow(
                                    client,
                                    &local_host,
                                    &local_recipient,
                                    &remote_flow,
                                    &storage_dir,
                                    &entry.alias,
                                    is_ssh,
                                    &cancel_token,
                                    session_id,
                                    instance_id,
                                    &event,
                                    poll_ticks,
                                    &mut record,
                                )
                                .await
                            }
                            MeshWatchTarget::Terminal {
                                session_id,
                                instance_id,
                                task_id,
                                ..
                            } => {
                                poll_remote_terminal(
                                    client,
                                    &local_host,
                                    &local_recipient,
                                    &remote_flow,
                                    &storage_dir,
                                    &entry.alias,
                                    is_ssh,
                                    &cancel_token,
                                    session_id,
                                    instance_id,
                                    task_id,
                                    &mut had_transport_outage,
                                    &mut record,
                                )
                                .await
                            }
                        }
                    } => res,
                };
                match poll_res {
                    Ok(true) => return,
                    Ok(false) => {
                        backoff = MESH_WATCH_POLL;
                        if record.last_error.is_some() {
                            record.last_error = None;
                            if !save_record_async(storage_dir.clone(), record.clone()).await {
                                return;
                            }
                        }
                    }
                    Err(PollError::Transport(reason)) => {
                        transport_err = Some(reason);
                    }
                    Err(PollError::TargetGone(reason)) => {
                        target_gone = Some(reason);
                    }
                    Err(PollError::TransientApp(reason)) => {
                        transient_err = Some(reason);
                    }
                }
            } else {
                transport_err = record.last_error.clone().or_else(|| {
                    Some(format!(
                        "unable to connect to remote host `{}`",
                        entry.alias
                    ))
                });
            }

            // Flush any newly polled or previously buffered matches once the cooldown window has
            // elapsed (doing this AFTER polling guarantees immediate delivery on first match and
            // ensures tail matches that arrived before the cooldown boundary are coalesced together).
            if !record.pending_coalesced.is_empty() {
                let flush_now = now_unix_ms();
                let cooldown_done = record
                    .last_fired_unix_ms
                    .is_none_or(|last| flush_now >= last.saturating_add(record.cooldown_ms));
                if cooldown_done {
                    match flush_coalesced(
                        &local_host,
                        &local_recipient,
                        &remote_flow,
                        &storage_dir,
                        &entry.alias,
                        &cancel_token,
                        &mut record,
                        flush_now,
                    )
                    .await
                    {
                        FlushOutcome::Cancelled | FlushOutcome::ReachedLimit => return,
                        FlushOutcome::Continued => {}
                    }
                }
            }

            if let Some(reason) = target_gone {
                // Explicit permanent target-gone / client error: do NOT invalidate the shared SSH tunnel!
                if !record.pending_coalesced.is_empty() {
                    match flush_coalesced(
                        &local_host,
                        &local_recipient,
                        &remote_flow,
                        &storage_dir,
                        &entry.alias,
                        &cancel_token,
                        &mut record,
                        now_unix_ms(),
                    )
                    .await
                    {
                        FlushOutcome::Cancelled | FlushOutcome::ReachedLimit => return,
                        FlushOutcome::Continued => {}
                    }
                }
                if cancel_token.is_cancelled() {
                    return;
                }
                if record.status.is_active() {
                    record.last_error = Some(reason.clone());
                    record.status = MeshWatcherStatus::SourceClosed;
                    if !save_record_async(storage_dir.clone(), record.clone()).await {
                        return;
                    }
                    if cancel_token.is_cancelled() {
                        return;
                    }
                    let _ = deliver_source_closed(
                        &local_host,
                        &local_recipient,
                        &remote_flow,
                        &entry.alias,
                        &record,
                        &reason,
                    )
                    .await;
                }
                return;
            }

            if let Some(reason) = transport_err {
                had_transport_outage = true;
                if record.last_error.as_deref() != Some(reason.as_str()) {
                    record.last_error = Some(reason);
                    if !save_record_async(storage_dir.clone(), record.clone()).await {
                        return;
                    }
                }
                if let Some(client) = client_opt.take() {
                    client.invalidate_tunnel();
                }
                backoff = (backoff * 2).min(MESH_WATCH_MAX_BACKOFF);
            } else if let Some(reason) = transient_err {
                // Transient application/server error: keep shared SSH tunnel intact, retry with backoff.
                if record.last_error.as_deref() != Some(reason.as_str()) {
                    record.last_error = Some(reason);
                    if !save_record_async(storage_dir.clone(), record.clone()).await {
                        return;
                    }
                }
                backoff = (backoff * 2).min(MESH_WATCH_MAX_BACKOFF);
            }

            poll_ticks = poll_ticks.wrapping_add(1);
            let mut sleep_dur = backoff;
            let now_after = now_unix_ms();
            if let Some(exp) = record.expires_at_unix_ms {
                let rem = exp.saturating_sub(now_after);
                sleep_dur = sleep_dur.min(Duration::from_millis(rem.max(10)));
            }
            if !record.pending_coalesced.is_empty()
                && let Some(last) = record.last_fired_unix_ms
            {
                let ready_at = last.saturating_add(record.cooldown_ms);
                let rem = ready_at.saturating_sub(now_after);
                sleep_dur = sleep_dur.min(Duration::from_millis(rem.max(10)));
            }
            tokio::select! {
                biased;
                _ = cancel_token.cancelled() => return,
                _ = tokio::time::sleep(sleep_dur) => {}
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn resolve_turn_completed_poll(
    record: &mut PersistedMeshWatcher,
    exec_phase: &str,
    exec_revision: u64,
    now_active: bool,
    exec_active_turn: Option<Uuid>,
    target_turn: Option<Uuid>,
    pubs: &[super::wire::PublishedOutputItem],
    now_ms: u64,
) -> bool {
    let was_active = record.last_flow_active.unwrap_or(false);
    let prev_turn = record.last_active_turn;
    let prev_rev = record.last_flow_revision;
    let rev_changed = prev_rev != Some(exec_revision);
    let became_idle = was_active && !now_active && rev_changed;
    let advanced_turn =
        prev_turn.is_some() && exec_active_turn.is_some() && exec_active_turn != prev_turn;
    let idle_rev_changed = !was_active && !now_active && rev_changed && prev_rev.is_some();

    let mut pub_turns: Vec<Uuid> = Vec::new();
    let mut pub_advanced = false;
    for item in pubs {
        if item.publication_id == record.last_publication_id && record.last_publication_id.is_some()
        {
            continue;
        }
        if let Some(pid) = item.publication_id {
            record.last_publication_id = Some(pid);
            pub_advanced = true;
        }
        if let Some(tid) = item.turn_id
            && !pub_turns.contains(&tid)
        {
            pub_turns.push(tid);
        }
    }

    let mut completed_turns: Vec<Option<Uuid>> = Vec::new();
    if became_idle || advanced_turn {
        if let Some(pt) = prev_turn {
            if record.last_completed_turn != Some(pt) {
                completed_turns.push(Some(pt));
            }
        } else if pub_turns.is_empty() {
            completed_turns.push(None);
        }
        for tid in pub_turns {
            if Some(tid) != prev_turn
                && record.last_completed_turn != Some(tid)
                && Some(tid) != exec_active_turn
                && !completed_turns.contains(&Some(tid))
            {
                completed_turns.push(Some(tid));
            }
        }
    } else if idle_rev_changed {
        for tid in pub_turns {
            if Some(tid) != prev_turn
                && record.last_completed_turn != Some(tid)
                && !completed_turns.contains(&Some(tid))
            {
                completed_turns.push(Some(tid));
            }
        }
    }

    let state_changed = record.last_flow_active != Some(now_active)
        || rev_changed
        || (now_active
            && exec_active_turn.is_some()
            && record.last_active_turn != exec_active_turn)
        || pub_advanced;

    record.last_flow_active = Some(now_active);
    record.last_flow_revision = Some(exec_revision);
    if now_active {
        if exec_active_turn.is_some() {
            record.last_active_turn = exec_active_turn;
        }
    } else {
        record.last_active_turn = None;
    }

    let mut matched_any = false;
    for completed in completed_turns {
        if let Some(tid) = completed {
            record.last_completed_turn = Some(tid);
        }
        let turn_matches = match target_turn {
            None => true,
            Some(expected) => completed == Some(expected),
        };
        if turn_matches {
            matched_any = true;
            record.matched_total = record.matched_total.saturating_add(1);
            record.last_matched_at_unix_ms = Some(now_ms);
            let label = match completed {
                Some(tid) => format!("remote turn {tid} finished (phase={exec_phase})"),
                None => format!("remote turn finished (phase={exec_phase})"),
            };
            record.pending_coalesced.record(label, None, false);
        }
    }
    matched_any || state_changed
}

#[allow(clippy::too_many_arguments)]
async fn poll_remote_flow(
    client: &RemoteHostClient,
    local_host: &WeakRuntimeHost,
    local_recipient: &FlowRef,
    remote_flow: &FlowRef,
    storage_dir: &Path,
    host_alias: &str,
    is_ssh: bool,
    cancel_token: &CancellationToken,
    session_id: Uuid,
    instance_id: Uuid,
    event: &MeshFlowWatchEvent,
    poll_ticks: u64,
    record: &mut PersistedMeshWatcher,
) -> Result<bool, PollError> {
    match event {
        MeshFlowWatchEvent::FinalAnswer => {
            let pubs = client
                .list_output_publications(session_id, instance_id, record.last_publication_id)
                .await
                .map_err(|e| classify_poll_error(e, is_ssh))?;
            let mut dirty = false;
            for item in pubs {
                if item.publication_id == record.last_publication_id
                    && record.last_publication_id.is_some()
                {
                    continue;
                }
                if let Some(pid) = item.publication_id {
                    record.last_publication_id = Some(pid);
                    dirty = true;
                }
                let matched_snippet = match &record.pattern {
                    Some(pat) => match_pattern(&item.text, pat),
                    None => Some(item.text.clone()),
                };
                if let Some(snippet) = matched_snippet {
                    record.matched_total = record.matched_total.saturating_add(1);
                    record.last_matched_at_unix_ms = Some(now_unix_ms());
                    record.pending_coalesced.record(snippet, None, false);
                    dirty = true;
                }
            }
            if dirty && !save_record_async(storage_dir.to_path_buf(), record.clone()).await {
                return Ok(true);
            }
            // Periodically check whether the watched Flow closed so `FinalAnswer` watchers never
            // poll a permanently closed remote Flow forever.
            if poll_ticks % 4 == 3 {
                let exec = client
                    .read_execution(session_id, instance_id)
                    .await
                    .map_err(|e| classify_poll_error(e, is_ssh))?;
                if exec.phase == "closed" {
                    // Drain any final publication emitted immediately before closing; propagate
                    // errors so a transient RPC drop retries before marking `SourceClosed`.
                    let final_pubs = client
                        .list_output_publications(
                            session_id,
                            instance_id,
                            record.last_publication_id,
                        )
                        .await
                        .map_err(|e| classify_poll_error(e, is_ssh))?;
                    for item in final_pubs {
                        if item.publication_id == record.last_publication_id
                            && record.last_publication_id.is_some()
                        {
                            continue;
                        }
                        if let Some(pid) = item.publication_id {
                            record.last_publication_id = Some(pid);
                        }
                        let matched_snippet = match &record.pattern {
                            Some(pat) => match_pattern(&item.text, pat),
                            None => Some(item.text.clone()),
                        };
                        if let Some(snippet) = matched_snippet {
                            record.matched_total = record.matched_total.saturating_add(1);
                            record.last_matched_at_unix_ms = Some(now_unix_ms());
                            record.pending_coalesced.record(snippet, None, false);
                        }
                    }
                    if !record.pending_coalesced.is_empty() {
                        match flush_coalesced(
                            local_host,
                            local_recipient,
                            remote_flow,
                            storage_dir,
                            host_alias,
                            cancel_token,
                            record,
                            now_unix_ms(),
                        )
                        .await
                        {
                            FlushOutcome::Cancelled | FlushOutcome::ReachedLimit => {
                                return Ok(true);
                            }
                            FlushOutcome::Continued => {}
                        }
                    }
                    if cancel_token.is_cancelled() {
                        return Ok(true);
                    }
                    let reason = "remote flow closed".to_owned();
                    record.last_error = Some(reason.clone());
                    record.status = MeshWatcherStatus::SourceClosed;
                    if !save_record_async(storage_dir.to_path_buf(), record.clone()).await {
                        return Ok(true);
                    }
                    if cancel_token.is_cancelled() {
                        return Ok(true);
                    }
                    let _ = deliver_source_closed(
                        local_host,
                        local_recipient,
                        remote_flow,
                        host_alias,
                        record,
                        &reason,
                    )
                    .await;
                    return Ok(true);
                }
            }
        }
        MeshFlowWatchEvent::InstanceClosed => {
            let exec = client
                .read_execution(session_id, instance_id)
                .await
                .map_err(|e| classify_poll_error(e, is_ssh))?;
            let now_active = exec.is_active_turn_phase();
            let rev_changed = record.last_flow_revision != Some(exec.revision);
            let state_changed = record.last_flow_active != Some(now_active)
                || rev_changed
                || (now_active
                    && exec.active_turn.is_some()
                    && record.last_active_turn != exec.active_turn);
            record.last_flow_active = Some(now_active);
            record.last_flow_revision = Some(exec.revision);
            if now_active {
                if exec.active_turn.is_some() {
                    record.last_active_turn = exec.active_turn;
                }
            } else {
                record.last_active_turn = None;
            }

            if exec.phase == "closed" {
                record.matched_total = record.matched_total.saturating_add(1);
                record.last_matched_at_unix_ms = Some(now_unix_ms());
                record
                    .pending_coalesced
                    .record("remote flow closed".into(), None, false);
                match flush_coalesced(
                    local_host,
                    local_recipient,
                    remote_flow,
                    storage_dir,
                    host_alias,
                    cancel_token,
                    record,
                    now_unix_ms(),
                )
                .await
                {
                    FlushOutcome::Cancelled => return Ok(true),
                    FlushOutcome::ReachedLimit | FlushOutcome::Continued => {}
                }
                record.status = MeshWatcherStatus::SourceClosed;
                let _ = save_record_async(storage_dir.to_path_buf(), record.clone()).await;
                return Ok(true);
            }
            if state_changed && !save_record_async(storage_dir.to_path_buf(), record.clone()).await
            {
                return Ok(true);
            }
        }
        MeshFlowWatchEvent::TurnCompleted { turn: target_turn } => {
            let exec = client
                .read_execution(session_id, instance_id)
                .await
                .map_err(|e| classify_poll_error(e, is_ssh))?;
            let was_active = record.last_flow_active.unwrap_or(false);
            let prev_turn = record.last_active_turn;
            let prev_rev = record.last_flow_revision;
            let now_active = exec.is_active_turn_phase();
            let rev_changed = prev_rev != Some(exec.revision);
            let became_idle = was_active && !now_active && rev_changed;
            let advanced_turn =
                prev_turn.is_some() && exec.active_turn.is_some() && exec.active_turn != prev_turn;
            let idle_rev_changed = !was_active && !now_active && rev_changed && prev_rev.is_some();

            // Fetch publications BEFORE advancing any execution cursors so transient publication
            // read errors retry cleanly on the next tick and never drop fast turns.
            let pubs = if became_idle || advanced_turn || idle_rev_changed {
                client
                    .list_output_publications(session_id, instance_id, record.last_publication_id)
                    .await
                    .map_err(|e| classify_poll_error(e, is_ssh))?
            } else {
                Vec::new()
            };

            let dirty = resolve_turn_completed_poll(
                record,
                &exec.phase,
                exec.revision,
                now_active,
                exec.active_turn,
                *target_turn,
                &pubs,
                now_unix_ms(),
            );
            if dirty && !save_record_async(storage_dir.to_path_buf(), record.clone()).await {
                return Ok(true);
            }
            if exec.phase == "closed" {
                if !record.pending_coalesced.is_empty() {
                    match flush_coalesced(
                        local_host,
                        local_recipient,
                        remote_flow,
                        storage_dir,
                        host_alias,
                        cancel_token,
                        record,
                        now_unix_ms(),
                    )
                    .await
                    {
                        FlushOutcome::Cancelled | FlushOutcome::ReachedLimit => return Ok(true),
                        FlushOutcome::Continued => {}
                    }
                }
                if cancel_token.is_cancelled() {
                    return Ok(true);
                }
                let reason = "remote flow closed".to_owned();
                record.last_error = Some(reason.clone());
                record.status = MeshWatcherStatus::SourceClosed;
                if !save_record_async(storage_dir.to_path_buf(), record.clone()).await {
                    return Ok(true);
                }
                if cancel_token.is_cancelled() {
                    return Ok(true);
                }
                let _ = deliver_source_closed(
                    local_host,
                    local_recipient,
                    remote_flow,
                    host_alias,
                    record,
                    &reason,
                )
                .await;
                return Ok(true);
            }
        }
    }

    // Flush immediately if outside cooldown window.
    if !record.pending_coalesced.is_empty() {
        let now_ms = now_unix_ms();
        let cooldown_done = record
            .last_fired_unix_ms
            .is_none_or(|last| now_ms >= last.saturating_add(record.cooldown_ms));
        if cooldown_done {
            match flush_coalesced(
                local_host,
                local_recipient,
                remote_flow,
                storage_dir,
                host_alias,
                cancel_token,
                record,
                now_ms,
            )
            .await
            {
                FlushOutcome::Cancelled | FlushOutcome::ReachedLimit => return Ok(true),
                FlushOutcome::Continued => {}
            }
        }
    }

    // Also probe blocking interactions every 4th tick (~1.4s) for active remote Flow sentinels.
    if poll_ticks % 4 == 3
        && let Ok(Some(blocking)) = client
            .read_blocking_interactions(session_id, instance_id)
            .await
        && record.notified_interaction_fingerprint.as_deref() != Some(blocking.fingerprint.as_str())
    {
        if cancel_token.is_cancelled()
            || is_currently_cancelled_on_disk_async(storage_dir.to_path_buf(), record.watch_id)
                .await
        {
            return Ok(true);
        }
        if deliver_mesh_blocking_interaction(
            local_host,
            local_recipient,
            remote_flow,
            record.watch_id,
            host_alias,
            &record.display_handle(),
            &blocking,
        )
        .await
        {
            record.notified_interaction_fingerprint = Some(blocking.fingerprint);
            if !save_record_async(storage_dir.to_path_buf(), record.clone()).await {
                return Ok(true);
            }
        }
    }

    Ok(false)
}

fn apply_terminal_exit_to_batch(
    record: &mut PersistedMeshWatcher,
    snap: &super::client::RemoteTerminalScreenSnapshot,
    now_ms: u64,
) {
    if !record.pending_coalesced.is_empty() {
        if let Some(code) = snap.exit_code {
            if record.pending_coalesced.exit_code.is_none() {
                record.pending_coalesced.exit_code = Some(code);
            }
            if code != 0 {
                record.pending_coalesced.push_sample(format!(
                    "remote terminal `{}` exited (exit_code={code})",
                    snap.task.label
                ));
            }
        }
        return;
    }
    // If no pattern was supplied, or the terminal exited with a non-zero exit code, ensure exit is surfaced!
    if record.pattern.is_none() || snap.exit_code.is_some_and(|code| code != 0) {
        let code_label = snap
            .exit_code
            .map_or_else(|| "finished".into(), |c| format!("exit_code={c}"));
        record.matched_total = record.matched_total.saturating_add(1);
        record.last_matched_at_unix_ms = Some(now_ms);
        record.pending_coalesced.record(
            format!(
                "remote terminal `{}` exited ({code_label})",
                snap.task.label
            ),
            snap.exit_code,
            false,
        );
    }
}

#[allow(clippy::too_many_arguments)]
async fn poll_remote_terminal(
    client: &RemoteHostClient,
    local_host: &WeakRuntimeHost,
    local_recipient: &FlowRef,
    remote_flow: &FlowRef,
    storage_dir: &Path,
    host_alias: &str,
    is_ssh: bool,
    cancel_token: &CancellationToken,
    session_id: Uuid,
    instance_id: Uuid,
    task_id: Uuid,
    had_transport_outage: &mut bool,
    record: &mut PersistedMeshWatcher,
) -> Result<bool, PollError> {
    let snap = client
        .read_terminal_screen(
            session_id,
            instance_id,
            task_id,
            record.last_terminal_revision.as_deref(),
        )
        .await
        .map_err(|e| classify_poll_error(e, is_ssh))?;

    if let Some(lines) = snap.lines.clone() {
        let is_initial_baseline = record.last_terminal_revision.is_none();
        record.last_terminal_revision = Some(snap.revision.clone());
        let curr_lines = normalize_terminal_lines(lines);
        if is_initial_baseline {
            record.seen_terminal_lines = curr_lines;
        } else {
            let (new_lines, viewport_gap) =
                diff_terminal_viewport(&record.seen_terminal_lines, &curr_lines);
            let gap_detected = viewport_gap || (*had_transport_outage && !new_lines.is_empty());
            *had_transport_outage = false;
            for line in &new_lines {
                let matched = match &record.pattern {
                    Some(pat) => match_pattern(line, pat),
                    None => None,
                };
                if let Some(hit) = matched {
                    record.matched_total = record.matched_total.saturating_add(1);
                    record.last_matched_at_unix_ms = Some(now_unix_ms());
                    record
                        .pending_coalesced
                        .record(hit, snap.exit_code, gap_detected);
                }
            }
            record.seen_terminal_lines = curr_lines;
        }
        if !save_record_async(storage_dir.to_path_buf(), record.clone()).await {
            return Ok(true);
        }
    } else if *had_transport_outage {
        *had_transport_outage = false;
    }

    let now_ms = now_unix_ms();
    if snap.task.finished || snap.exit_code.is_some() {
        apply_terminal_exit_to_batch(record, &snap, now_ms);
        if !record.pending_coalesced.is_empty() {
            match flush_coalesced(
                local_host,
                local_recipient,
                remote_flow,
                storage_dir,
                host_alias,
                cancel_token,
                record,
                now_ms,
            )
            .await
            {
                FlushOutcome::Cancelled | FlushOutcome::ReachedLimit => return Ok(true),
                FlushOutcome::Continued => {}
            }
        }
        if record.status.is_active() {
            record.status = MeshWatcherStatus::Exited;
            let _ = save_record_async(storage_dir.to_path_buf(), record.clone()).await;
        }
        return Ok(true);
    }

    if !record.pending_coalesced.is_empty() {
        let cooldown_done = record
            .last_fired_unix_ms
            .is_none_or(|last| now_ms >= last.saturating_add(record.cooldown_ms));
        if cooldown_done {
            match flush_coalesced(
                local_host,
                local_recipient,
                remote_flow,
                storage_dir,
                host_alias,
                cancel_token,
                record,
                now_ms,
            )
            .await
            {
                FlushOutcome::Cancelled | FlushOutcome::ReachedLimit => return Ok(true),
                FlushOutcome::Continued => {}
            }
        }
    }

    Ok(false)
}

fn build_matched_payload(
    host_alias: &str,
    record: &PersistedMeshWatcher,
    next_fire_seq: u64,
) -> serde_json::Value {
    let source_kind = match &record.target {
        MeshWatchTarget::Flow { .. } => "flow",
        MeshWatchTarget::Terminal { .. } => "terminal",
    };
    serde_json::json!({
        "kind": "remote_watch_matched",
        "host": host_alias,
        "handle": record.display_handle(),
        "source_kind": source_kind,
        "pattern": record.pattern,
        "merged_count": record.pending_coalesced.merged_count,
        "matches": record.pending_coalesced.samples,
        "exit_code": record.pending_coalesced.exit_code,
        "gap_detected": record.pending_coalesced.gap_detected,
        "fire_sequence": next_fire_seq,
    })
}

/// Deliver the pending coalesced batch while honoring cancellation both before delivery and upon
/// persisting the updated cursor.
#[allow(clippy::too_many_arguments)]
async fn flush_coalesced(
    local_host: &WeakRuntimeHost,
    local_recipient: &FlowRef,
    remote_flow: &FlowRef,
    storage_dir: &Path,
    host_alias: &str,
    cancel_token: &CancellationToken,
    record: &mut PersistedMeshWatcher,
    now_ms: u64,
) -> FlushOutcome {
    if cancel_token.is_cancelled()
        || is_currently_cancelled_on_disk_async(storage_dir.to_path_buf(), record.watch_id).await
    {
        return FlushOutcome::Cancelled;
    }

    let next_fire_seq = record.fires_count.saturating_add(1);
    let payload = build_matched_payload(host_alias, record, next_fire_seq);
    if !deliver_mesh_event(
        local_host,
        local_recipient,
        remote_flow,
        record.watch_id,
        next_fire_seq,
        payload,
    )
    .await
    {
        return if cancel_token.is_cancelled() {
            FlushOutcome::Cancelled
        } else {
            FlushOutcome::Continued
        };
    }

    record.fires_count = next_fire_seq;
    record.last_fired_unix_ms = Some(now_ms);
    record.pending_coalesced = CoalescedPendingBatch::default();
    let reached_limit = record.once
        || record
            .max_fires
            .is_some_and(|max| record.fires_count >= max);
    if reached_limit {
        record.status = MeshWatcherStatus::Matched;
    }
    if !save_record_async(storage_dir.to_path_buf(), record.clone()).await {
        return FlushOutcome::Cancelled;
    }
    if reached_limit {
        FlushOutcome::ReachedLimit
    } else {
        FlushOutcome::Continued
    }
}

async fn deliver_source_closed(
    local_host: &WeakRuntimeHost,
    local_recipient: &FlowRef,
    remote_flow: &FlowRef,
    host_alias: &str,
    record: &PersistedMeshWatcher,
    reason: &str,
) -> bool {
    let source_kind = match &record.target {
        MeshWatchTarget::Flow { .. } => "flow",
        MeshWatchTarget::Terminal { .. } => "terminal",
    };
    deliver_mesh_event_with_domain(
        local_host,
        local_recipient,
        remote_flow,
        record.watch_id,
        record.fires_count.saturating_add(1),
        b"atman:remote-mesh-watch-source-closed:v1:",
        serde_json::json!({
            "kind": "remote_watch_source_closed",
            "event": "remote_watch_source_closed",
            "host": host_alias,
            "handle": record.display_handle(),
            "target": record.display_handle(),
            "source_kind": source_kind,
            "pattern": record.pattern,
            "reason": reason,
        }),
    )
    .await
}

async fn deliver_mesh_event(
    local_host: &WeakRuntimeHost,
    local_recipient: &FlowRef,
    remote_flow: &FlowRef,
    watch_id: Uuid,
    fire_seq: u64,
    content: serde_json::Value,
) -> bool {
    deliver_mesh_event_with_domain(
        local_host,
        local_recipient,
        remote_flow,
        watch_id,
        fire_seq,
        b"atman:remote-mesh-watch:v1:",
        content,
    )
    .await
}

async fn deliver_mesh_event_with_domain(
    local_host: &WeakRuntimeHost,
    local_recipient: &FlowRef,
    remote_flow: &FlowRef,
    watch_id: Uuid,
    fire_seq: u64,
    domain: &[u8],
    content: serde_json::Value,
) -> bool {
    let Ok(host) = local_host.upgrade() else {
        return false;
    };
    let Ok(worker) = host.flow(local_recipient).await else {
        return false;
    };
    let seq_bytes = fire_seq.to_le_bytes();
    let delivery_request_id = derive_deterministic_uuid(domain, &[watch_id.as_bytes(), &seq_bytes]);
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
                sequence: fire_seq,
                index: 0,
            },
            content,
        },
    };
    let ok = worker.accept_input(request, |_| Ok(())).await.is_ok();
    if ok {
        host.ensure_local_target_awake(local_recipient).await;
    }
    ok
}

async fn deliver_mesh_blocking_interaction(
    local_host: &WeakRuntimeHost,
    local_recipient: &FlowRef,
    remote_flow: &FlowRef,
    watch_id: Uuid,
    host_alias: &str,
    remote_handle: &str,
    blocking: &RemoteBlockingInteraction,
) -> bool {
    let compact_json = blocking.compact_review.map(|(id, slice_count)| {
        serde_json::json!({
            "id": id.to_string(),
            "slice_count": slice_count,
        })
    });
    let Ok(host) = local_host.upgrade() else {
        return false;
    };
    let Ok(worker) = host.flow(local_recipient).await else {
        return false;
    };
    let delivery_request_id = derive_deterministic_uuid(
        b"atman:remote-mesh-blocking:v1:",
        &[watch_id.as_bytes(), blocking.fingerprint.as_bytes()],
    );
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
                "kind": "remote_interaction_waiting",
                "host": host_alias,
                "handle": remote_handle,
                "approvals": blocking.approvals,
                "waiting_forms": blocking.waiting_forms,
                "compact_review": compact_json,
                "hint": "Watched remote flow is paused waiting for operator approval or form input on that Host.",
            }),
        },
    };
    let ok = worker.accept_input(request, |_| Ok(())).await.is_ok();
    if ok {
        host.ensure_local_target_awake(local_recipient).await;
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regex_and_literal_pattern_matching_extracts_bounded_line() {
        let log = "INFO booting worker\n2026-12-18 PANIC: CUDA OOM on device 0\nINFO shutting down";
        assert_eq!(
            match_pattern(log, "PANIC|FATAL").as_deref(),
            Some("2026-12-18 PANIC: CUDA OOM on device 0")
        );
        // Unclosed bracket falls back gracefully to literal substring search.
        let rustc = "error[E0502]: cannot borrow `*app` as mutable";
        assert_eq!(
            match_pattern(rustc, "error[E0502").as_deref(),
            Some("error[E0502]: cannot borrow `*app` as mutable")
        );
        assert_eq!(match_pattern(log, "NOMATCH"), None);
    }

    #[test]
    fn ordered_terminal_viewport_diff_handles_duplicates_in_place_prompt_and_turnover_gap() {
        let s = |v: &[&str]| v.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();

        // 1. Duplicate line scrolling off top while identical line appends at bottom:
        // multiset diff would drop it, ordered tail-overlap diff catches it!
        let (new_lines, gap) =
            diff_terminal_viewport(&s(&["ERROR", "ok", "ERROR"]), &s(&["ok", "ERROR", "ERROR"]));
        assert_eq!(new_lines, s(&["ERROR"]));
        assert!(!gap);

        // 2. Normal scroll with partial overlap.
        let (new_lines, gap) =
            diff_terminal_viewport(&s(&["L1", "L2", "L3"]), &s(&["L2", "L3", "L4", "L5"]));
        assert_eq!(new_lines, s(&["L4", "L5"]));
        assert!(!gap);

        // 3. In-place prompt/progress rewrite on the last line followed by new lines: no false gap.
        let (new_lines, gap) = diff_terminal_viewport(
            &s(&["booting", "ready", "$ "]),
            &s(&["booting", "ready", "$ echo PANIC", "PANIC"]),
        );
        assert_eq!(new_lines, s(&["$ echo PANIC", "PANIC"]));
        assert!(!gap);

        // 4. Complete viewport turnover between polls -> gap_detected = true!
        let (new_lines, gap) =
            diff_terminal_viewport(&s(&["A1", "A2", "A3"]), &s(&["Z100", "Z101", "Z102"]));
        assert_eq!(new_lines, s(&["Z100", "Z101", "Z102"]));
        assert!(gap);

        // 5. Identical viewport -> empty, no gap.
        let (new_lines, gap) = diff_terminal_viewport(&s(&["A", "B"]), &s(&["A", "B"]));
        assert!(new_lines.is_empty());
        assert!(!gap);

        // 6. Initial empty previous viewport -> all lines new, no gap.
        let (new_lines, gap) = diff_terminal_viewport(&[], &s(&["A", "B"]));
        assert_eq!(new_lines, s(&["A", "B"]));
        assert!(!gap);

        // 7. Single-line prompt entering first command or single-line `\r` rewrite -> no false gap!
        let (new_lines, gap) = diff_terminal_viewport(&s(&["$ "]), &s(&["$ echo hi", "hi"]));
        assert_eq!(new_lines, s(&["$ echo hi", "hi"]));
        assert!(!gap);

        let (new_lines, gap) = diff_terminal_viewport(&s(&["10%"]), &s(&["20%"]));
        assert_eq!(new_lines, s(&["20%"]));
        assert!(!gap);

        // 8. Unrelated single-line -> multi-line turnover still flags gap_detected = true.
        let (new_lines, gap) = diff_terminal_viewport(&s(&["L1"]), &s(&["X1", "X2"]));
        assert_eq!(new_lines, s(&["X1", "X2"]));
        assert!(gap);
    }

    #[test]
    fn poll_error_classification_separates_transport_target_gone_and_transient_app() {
        // SSH HTTP 401 -> Transport (must invalidate tunnel to pick up rotated auto-token).
        assert!(matches!(
            classify_poll_error(
                anyhow::anyhow!(
                    "remote host `gpu` returned HTTP 401 for `flow.output`: unauthorized"
                ),
                true,
            ),
            PollError::Transport(_)
        ));
        // Non-SSH HTTP 401 -> TargetGone.
        assert!(matches!(
            classify_poll_error(
                anyhow::anyhow!(
                    "remote host `peer` returned HTTP 401 for `flow.output`: unauthorized"
                ),
                false,
            ),
            PollError::TargetGone(_)
        ));

        // Permanent TargetGone errors.
        assert!(matches!(
            classify_poll_error(
                anyhow::anyhow!(
                    "remote `peer` `flow.terminal_screen` error (-32000): Terminal owner is unavailable"
                ),
                true,
            ),
            PollError::TargetGone(_)
        ));
        assert!(matches!(
            classify_poll_error(
                anyhow::anyhow!("remote `peer` `flow.execution` error (-32000): Flow not found"),
                true,
            ),
            PollError::TargetGone(_)
        ));
        assert!(matches!(
            classify_poll_error(anyhow::anyhow!("Flow not found"), false),
            PollError::TargetGone(_)
        ));
        assert!(matches!(
            classify_poll_error(
                anyhow::anyhow!(
                    "remote host `peer` returned HTTP 404 for `flow.output`: not found"
                ),
                true,
            ),
            PollError::TargetGone(_)
        ));
        assert!(matches!(
            classify_poll_error(
                anyhow::anyhow!("remote `peer` `flow.output` error (-32601): method not found"),
                true,
            ),
            PollError::TargetGone(_)
        ));

        // Transient application/server errors -> TransientApp (never SourceClosed, never invalidate tunnel).
        for err_text in [
            "remote host `peer` returned HTTP 500 for `flow.output`: internal server error",
            "remote host `peer` returned HTTP 429 for `flow.output`: too many requests",
            "remote `peer` `flow.output` error (-32603): internal error",
            "remote `peer` `flow.execution` error (-32000): daemon is stopping",
            "remote `peer` `flow.execution` error (-32000): owner changed",
            "remote host `peer` returned invalid JSON for `flow.output`: EOF while parsing",
        ] {
            assert!(
                matches!(
                    classify_poll_error(anyhow::anyhow!("{err_text}"), true),
                    PollError::TransientApp(_)
                ),
                "expected TransientApp for `{err_text}`"
            );
        }

        // Transport errors.
        assert!(matches!(
            classify_poll_error(
                anyhow::anyhow!(
                    "RPC `flow.output` to remote host `peer` failed: connection reset by peer"
                ),
                true,
            ),
            PollError::Transport(_)
        ));
        assert!(matches!(
            classify_poll_error(
                anyhow::anyhow!(
                    "remote host `peer` returned HTTP 503 for `flow.output`: service unavailable"
                ),
                false,
            ),
            PollError::Transport(_)
        ));
    }

    #[test]
    fn coalesced_batch_preserves_gap_detected() {
        let mut batch = CoalescedPendingBatch::default();
        batch.record("first hit".into(), None, false);
        assert!(!batch.gap_detected);
        batch.record("second hit".into(), Some(1), true);
        assert!(batch.gap_detected);
        assert_eq!(batch.merged_count, 2);
        assert_eq!(batch.exit_code, Some(1));
    }

    fn test_mesh_record(target: MeshWatchTarget, pattern: Option<String>) -> PersistedMeshWatcher {
        PersistedMeshWatcher {
            watch_id: Uuid::now_v7(),
            local_session_id: Uuid::now_v7(),
            local_instance_id: Uuid::now_v7(),
            entry: ConfiguredHostEntry {
                alias: "gpu-box".into(),
                endpoint: "ssh://gpu-box.example".into(),
                ..Default::default()
            },
            hosts_path: None,
            target,
            pattern,
            once: false,
            cooldown_ms: 10_000,
            max_fires: None,
            status: MeshWatcherStatus::Active,
            registered_at_unix_ms: 1_000,
            expires_at_unix_ms: None,
            fires_count: 0,
            matched_total: 0,
            last_fired_unix_ms: None,
            last_matched_at_unix_ms: None,
            last_error: None,
            authorized_by_durable_grant: false,
            last_publication_id: None,
            last_flow_revision: Some(1),
            last_flow_active: Some(false),
            last_active_turn: None,
            last_completed_turn: None,
            notified_interaction_fingerprint: None,
            last_terminal_revision: Some("rev-1".into()),
            seen_terminal_lines: Vec::new(),
            pending_coalesced: CoalescedPendingBatch::default(),
        }
    }

    #[test]
    fn cancel_remote_mesh_watcher_triggers_active_token_and_blocks_post_cancel_save() {
        let dir = tempfile::tempdir().unwrap();
        let mut rec = test_mesh_record(
            MeshWatchTarget::Flow {
                session_id: Uuid::now_v7(),
                instance_id: Uuid::now_v7(),
                event: MeshFlowWatchEvent::FinalAnswer,
            },
            Some("ERR".into()),
        );
        mutate_persisted(dir.path(), |records| records.push(rec.clone()));

        let host_gen = Uuid::now_v7();
        let guard = ActiveMeshLoopGuard::try_acquire(host_gen, rec.watch_id)
            .expect("guard acquisition must succeed");
        let token = guard.cancel_token();
        assert!(!token.is_cancelled());

        assert!(cancel_remote_mesh_watcher(
            dir.path(),
            rec.local_instance_id,
            rec.watch_id
        ));
        assert!(
            token.is_cancelled(),
            "cancel_remote_mesh_watcher must immediately trigger the active poll task token"
        );
        assert!(is_currently_cancelled_on_disk(dir.path(), rec.watch_id));

        // Any racing in-flight save from the loop must be rejected after cancel.
        rec.fires_count = 1;
        rec.matched_total = 1;
        assert!(
            !save_record(dir.path(), &rec),
            "save_record must return false after external cancellation"
        );
        let persisted = list_remote_mesh_watchers(dir.path(), rec.local_instance_id, false);
        assert_eq!(persisted[0].status, MeshWatcherStatus::Cancelled);
        assert_eq!(persisted[0].fires_count, 0);
        drop(guard);
    }

    #[test]
    fn terminal_exit_preserves_nonzero_exit_code_when_pending_coalesced_non_empty() {
        let mut rec = test_mesh_record(
            MeshWatchTarget::Terminal {
                session_id: Uuid::now_v7(),
                instance_id: Uuid::now_v7(),
                task_id: Uuid::now_v7(),
                label: "train".into(),
            },
            Some("OOM".into()),
        );
        // Simulate an earlier pattern match buffered during cooldown (exit_code was None).
        rec.matched_total = 1;
        rec.pending_coalesced
            .record("CUDA OOM on step 12".into(), None, false);
        assert_eq!(rec.pending_coalesced.exit_code, None);

        let snap = super::super::client::RemoteTerminalScreenSnapshot {
            task: super::super::client::RemoteTerminalTaskSummary {
                id: Uuid::now_v7(),
                label: "train".into(),
                command: Some("python train.py".into()),
                status: "exited".into(),
                finished: true,
            },
            revision: "rev-2".into(),
            exit_code: Some(42),
            lines: None,
        };
        apply_terminal_exit_to_batch(&mut rec, &snap, 2_000);

        assert_eq!(rec.pending_coalesced.exit_code, Some(42));
        let payload = build_matched_payload("gpu-box", &rec, 1);
        assert_eq!(payload["exit_code"], serde_json::json!(42));
        assert_eq!(payload["merged_count"], serde_json::json!(1));
        assert!(
            payload["matches"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v.as_str().unwrap_or("").contains("CUDA OOM"))
        );
        assert!(
            payload["matches"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v.as_str().unwrap_or("").contains("exit_code=42"))
        );
    }

    #[test]
    fn turn_completed_advances_publication_cursor_and_does_not_double_fire_on_idle_revision_bump() {
        let mut rec = test_mesh_record(
            MeshWatchTarget::Flow {
                session_id: Uuid::now_v7(),
                instance_id: Uuid::now_v7(),
                event: MeshFlowWatchEvent::TurnCompleted { turn: None },
            },
            None,
        );
        let turn_1 = Uuid::now_v7();
        let pub_1 = Uuid::now_v7();

        // Poll 1: turn_1 is running (revision 2).
        assert!(resolve_turn_completed_poll(
            &mut rec,
            "running",
            2,
            true,
            Some(turn_1),
            None,
            &[],
            1_100,
        ));
        assert_eq!(rec.matched_total, 0);

        // Poll 2: turn_1 transitions to idle (revision 3); publication pub_1 isn't visible yet.
        assert!(resolve_turn_completed_poll(
            &mut rec,
            "idle",
            3,
            false,
            None,
            None,
            &[],
            1_200,
        ));
        assert_eq!(rec.matched_total, 1);
        assert_eq!(rec.last_completed_turn, Some(turn_1));
        rec.pending_coalesced = CoalescedPendingBatch::default();

        // Poll 3: still idle, revision bumps to 4 (e.g. metadata/goal commit) AND pub_1 for turn_1
        // now appears in list_output_publications -> must advance last_publication_id WITHOUT double-firing!
        let delayed_pub = super::super::wire::PublishedOutputItem {
            publication_id: Some(pub_1),
            turn_id: Some(turn_1),
            text: "done".into(),
        };
        assert!(resolve_turn_completed_poll(
            &mut rec,
            "idle",
            4,
            false,
            None,
            None,
            &[delayed_pub],
            1_300,
        ));
        assert_eq!(rec.last_publication_id, Some(pub_1));
        assert_eq!(
            rec.matched_total, 1,
            "idle revision bump must never double-fire the already completed turn"
        );
        assert!(rec.pending_coalesced.is_empty());

        // Poll 4: a fast turn_2 starts & finishes completely between idle polls (revision 6, pub_2).
        let turn_2 = Uuid::now_v7();
        let pub_2 = Uuid::now_v7();
        let fast_pub = super::super::wire::PublishedOutputItem {
            publication_id: Some(pub_2),
            turn_id: Some(turn_2),
            text: "fast".into(),
        };
        assert!(resolve_turn_completed_poll(
            &mut rec,
            "idle",
            6,
            false,
            None,
            None,
            &[fast_pub],
            1_400,
        ));
        assert_eq!(rec.last_publication_id, Some(pub_2));
        assert_eq!(rec.last_completed_turn, Some(turn_2));
        assert_eq!(rec.matched_total, 2);
    }

    #[test]
    fn has_active_remote_mesh_watchers_keeps_waiting_for_unflushed_expired_batch() {
        let dir = tempfile::tempdir().unwrap();
        let mut rec = test_mesh_record(
            MeshWatchTarget::Flow {
                session_id: Uuid::now_v7(),
                instance_id: Uuid::now_v7(),
                event: MeshFlowWatchEvent::FinalAnswer,
            },
            Some("ALERT".into()),
        );
        // Already past expiry, but still holding a buffered coalesced match waiting to flush.
        rec.expires_at_unix_ms = Some(1);
        rec.pending_coalesced
            .record("ALERT buffered".into(), None, false);
        mutate_persisted(dir.path(), |records| records.push(rec.clone()));

        assert!(
            has_active_remote_mesh_watchers(dir.path(), rec.local_instance_id),
            "expired watcher with unflushed pending_coalesced must remain active until flushed"
        );

        // Once flushed and empty, an already-expired watcher is no longer active.
        rec.pending_coalesced = CoalescedPendingBatch::default();
        assert!(save_record(dir.path(), &rec));
        assert!(!has_active_remote_mesh_watchers(
            dir.path(),
            rec.local_instance_id
        ));
    }
}
