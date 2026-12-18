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
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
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

static ACTIVE_MESH_LOOPS: OnceLock<Mutex<HashSet<(Uuid, Uuid)>>> = OnceLock::new();
static MESH_PERSIST_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

struct ActiveMeshLoopGuard {
    key: (Uuid, Uuid),
}

impl ActiveMeshLoopGuard {
    fn try_acquire(host_generation: Uuid, watch_id: Uuid) -> Option<Self> {
        let set = ACTIVE_MESH_LOOPS.get_or_init(|| Mutex::new(HashSet::new()));
        let key = (host_generation, watch_id);
        let mut guard = set.lock().unwrap();
        if !guard.insert(key) {
            return None;
        }
        Some(Self { key })
    }
}

impl Drop for ActiveMeshLoopGuard {
    fn drop(&mut self) {
        if let Some(set) = ACTIVE_MESH_LOOPS.get() {
            set.lock().unwrap().remove(&self.key);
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

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct CoalescedPendingBatch {
    merged_count: u64,
    samples: Vec<String>,
    exit_code: Option<i32>,
}

impl CoalescedPendingBatch {
    fn record(&mut self, snippet: String, exit_code: Option<i32>) {
        self.merged_count = self.merged_count.saturating_add(1);
        if exit_code.is_some() {
            self.exit_code = exit_code;
        }
        if !snippet.is_empty() && !self.samples.contains(&snippet) {
            if self.samples.len() >= MAX_COALESCED_SAMPLES {
                self.samples.remove(1);
            }
            self.samples.push(snippet);
        }
    }

    fn is_empty(&self) -> bool {
        self.merged_count == 0
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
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
    pub last_publication_id: Option<Uuid>,
    #[serde(default)]
    pub last_flow_revision: Option<u64>,
    #[serde(default)]
    pub last_flow_active: Option<bool>,
    #[serde(default)]
    pub last_active_turn: Option<Uuid>,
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
        let _ = std::fs::rename(&tmp, path);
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

/// Cancel an active remote mesh watcher by `watch_id`. Returns `true` if owned by `local_instance_id`.
pub fn cancel_remote_mesh_watcher(
    session_storage_dir: &Path,
    local_instance_id: Uuid,
    watch_id: Uuid,
) -> bool {
    mutate_persisted(session_storage_dir, |records| {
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
    })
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
}

/// Persist and start a cross-Host mesh watcher, returning its stable `watch_id`.
pub fn register_remote_mesh_watcher(args: RegisterMeshWatcherArgs) -> Result<Uuid, RuntimeError> {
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
    let record = PersistedMeshWatcher {
        watch_id,
        local_session_id: args.local_recipient.session_id.0,
        local_instance_id: args.local_recipient.instance_id.0.0,
        entry: args.entry,
        hosts_path: args.hosts_path,
        target: args.target,
        pattern: args.pattern,
        once: args.once,
        cooldown_ms,
        max_fires: args.max_fires,
        status: MeshWatcherStatus::Active,
        registered_at_unix_ms: now_unix_ms(),
        expires_at_unix_ms: args.expires_at_unix_ms,
        fires_count: 0,
        matched_total: 0,
        last_fired_unix_ms: None,
        last_publication_id: args.baseline_publication_id,
        last_flow_revision: args.baseline_flow_revision,
        last_flow_active: args.baseline_flow_active,
        last_active_turn: None,
        notified_interaction_fingerprint: None,
        last_terminal_revision: None,
        seen_terminal_lines: Vec::new(),
        pending_coalesced: CoalescedPendingBatch::default(),
    };
    mutate_persisted(&args.session_storage_dir, |records| {
        records.push(record.clone());
    });
    spawn_mesh_watcher_loop(args.local_host, args.session_storage_dir, record);
    Ok(watch_id)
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
            && r.expires_at_unix_ms.is_none_or(|exp| now_ms < exp)
    })
}

fn is_currently_cancelled_on_disk(storage_dir: &Path, watch_id: Uuid) -> bool {
    load_all_persisted(storage_dir)
        .into_iter()
        .find(|r| r.watch_id == watch_id)
        .is_none_or(|r| !r.status.is_active())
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

fn spawn_mesh_watcher_loop(
    local_host: WeakRuntimeHost,
    storage_dir: PathBuf,
    mut record: PersistedMeshWatcher,
) {
    let Ok(host) = local_host.upgrade() else {
        return;
    };
    let Some(_guard) = ActiveMeshLoopGuard::try_acquire(host.generation(), record.watch_id) else {
        return;
    };
    drop(host);

    tokio::spawn(async move {
        let _guard = _guard;
        let local_recipient = record.local_recipient();
        let remote_flow = record.remote_flow_ref();
        let mut entry = record.refreshed_entry();
        let mut client_opt = RemoteHostClient::connect(&entry).await.ok();
        let mut backoff = MESH_WATCH_POLL;
        let mut poll_ticks: u64 = 0;

        loop {
            let Ok(host) = local_host.upgrade() else {
                return;
            };
            if !host.is_session_attached(local_recipient.session_id.0) {
                return;
            }
            drop(host);

            if is_currently_cancelled_on_disk(&storage_dir, record.watch_id) {
                return;
            }

            let now_ms = now_unix_ms();
            if let Some(exp) = record.expires_at_unix_ms
                && now_ms >= exp
            {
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
                record.status = MeshWatcherStatus::Expired;
                let _ = save_record(&storage_dir, &record);
                return;
            }

            // Flush any coalesced matches whose cooldown window has now elapsed!
            if !record.pending_coalesced.is_empty() {
                let cooldown_done = record
                    .last_fired_unix_ms
                    .is_none_or(|last| now_ms >= last.saturating_add(record.cooldown_ms));
                if cooldown_done
                    && flush_coalesced(
                        &local_host,
                        &local_recipient,
                        &remote_flow,
                        &storage_dir,
                        &entry.alias,
                        &mut record,
                        now_ms,
                    )
                    .await
                {
                    return;
                }
            }

            if client_opt.is_none() {
                entry = record.refreshed_entry();
                client_opt = RemoteHostClient::connect(&entry).await.ok();
            }

            let mut disconnected = false;
            if let Some(client) = client_opt.as_ref() {
                match record.target.clone() {
                    MeshWatchTarget::Flow {
                        session_id,
                        instance_id,
                        event,
                    } => {
                        match poll_remote_flow(
                            client,
                            &local_host,
                            &local_recipient,
                            &remote_flow,
                            &storage_dir,
                            &entry.alias,
                            session_id,
                            instance_id,
                            &event,
                            poll_ticks,
                            &mut record,
                        )
                        .await
                        {
                            Ok(true) => return,
                            Ok(false) => backoff = MESH_WATCH_POLL,
                            Err(()) => disconnected = true,
                        }
                    }
                    MeshWatchTarget::Terminal {
                        session_id,
                        instance_id,
                        task_id,
                        ..
                    } => {
                        match poll_remote_terminal(
                            client,
                            &local_host,
                            &local_recipient,
                            &remote_flow,
                            &storage_dir,
                            &entry.alias,
                            session_id,
                            instance_id,
                            task_id,
                            &mut record,
                        )
                        .await
                        {
                            Ok(true) => return,
                            Ok(false) => backoff = MESH_WATCH_POLL,
                            Err(()) => disconnected = true,
                        }
                    }
                }
            } else {
                disconnected = true;
            }

            if disconnected {
                if let Some(client) = client_opt.take() {
                    client.invalidate_tunnel();
                }
                backoff = (backoff * 2).min(MESH_WATCH_MAX_BACKOFF);
            }
            poll_ticks = poll_ticks.wrapping_add(1);
            tokio::time::sleep(backoff).await;
        }
    });
}

#[allow(clippy::too_many_arguments)]
async fn poll_remote_flow(
    client: &RemoteHostClient,
    local_host: &WeakRuntimeHost,
    local_recipient: &FlowRef,
    remote_flow: &FlowRef,
    storage_dir: &Path,
    host_alias: &str,
    session_id: Uuid,
    instance_id: Uuid,
    event: &MeshFlowWatchEvent,
    poll_ticks: u64,
    record: &mut PersistedMeshWatcher,
) -> Result<bool, ()> {
    match event {
        MeshFlowWatchEvent::FinalAnswer => {
            let pubs = client
                .list_output_publications(session_id, instance_id, record.last_publication_id)
                .await
                .map_err(|_| ())?;
            for item in pubs {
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
                    record.pending_coalesced.record(snippet, None);
                    let _ = save_record(storage_dir, record);
                } else {
                    let _ = save_record(storage_dir, record);
                }
            }
        }
        MeshFlowWatchEvent::TurnCompleted { .. } | MeshFlowWatchEvent::InstanceClosed => {
            let exec = client
                .read_execution(session_id, instance_id)
                .await
                .map_err(|_| ())?;
            let was_active = record.last_flow_active.unwrap_or(false);
            let prev_turn = record.last_active_turn;
            let now_active = exec.is_active_turn_phase();
            let rev_changed = record.last_flow_revision != Some(exec.revision);
            record.last_flow_active = Some(now_active);
            record.last_flow_revision = Some(exec.revision);
            if now_active {
                if exec.active_turn.is_some() {
                    record.last_active_turn = exec.active_turn;
                }
            } else {
                record.last_active_turn = None;
            }

            if matches!(event, MeshFlowWatchEvent::InstanceClosed) && exec.phase == "closed" {
                record.matched_total = record.matched_total.saturating_add(1);
                record
                    .pending_coalesced
                    .record("remote flow closed".into(), None);
                let _ = flush_coalesced(
                    local_host,
                    local_recipient,
                    remote_flow,
                    storage_dir,
                    host_alias,
                    record,
                    now_unix_ms(),
                )
                .await;
                record.status = MeshWatcherStatus::SourceClosed;
                let _ = save_record(storage_dir, record);
                return Ok(true);
            }
            if let MeshFlowWatchEvent::TurnCompleted { turn: target_turn } = event {
                let became_idle = was_active && !now_active && rev_changed;
                let advanced_turn = prev_turn.is_some()
                    && exec.active_turn.is_some()
                    && exec.active_turn != prev_turn;
                let turn_matches =
                    target_turn.is_none() || prev_turn.is_none_or(|t| *target_turn == Some(t));
                if (became_idle || advanced_turn) && turn_matches {
                    record.matched_total = record.matched_total.saturating_add(1);
                    record
                        .pending_coalesced
                        .record(format!("remote turn finished (phase={})", exec.phase), None);
                    let _ = save_record(storage_dir, record);
                }
            }
        }
    }

    // Flush immediately if outside cooldown window.
    if !record.pending_coalesced.is_empty() {
        let now_ms = now_unix_ms();
        let cooldown_done = record
            .last_fired_unix_ms
            .is_none_or(|last| now_ms >= last.saturating_add(record.cooldown_ms));
        if cooldown_done
            && flush_coalesced(
                local_host,
                local_recipient,
                remote_flow,
                storage_dir,
                host_alias,
                record,
                now_ms,
            )
            .await
        {
            return Ok(true);
        }
    }

    // Also probe blocking interactions every 4th tick (~1.4s) for active remote Flow sentinels.
    if poll_ticks % 4 == 3
        && let Ok(Some(blocking)) = client
            .read_blocking_interactions(session_id, instance_id)
            .await
        && record.notified_interaction_fingerprint.as_deref() != Some(blocking.fingerprint.as_str())
        && deliver_mesh_blocking_interaction(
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
        let _ = save_record(storage_dir, record);
    }

    Ok(false)
}

#[allow(clippy::too_many_arguments)]
async fn poll_remote_terminal(
    client: &RemoteHostClient,
    local_host: &WeakRuntimeHost,
    local_recipient: &FlowRef,
    remote_flow: &FlowRef,
    storage_dir: &Path,
    host_alias: &str,
    session_id: Uuid,
    instance_id: Uuid,
    task_id: Uuid,
    record: &mut PersistedMeshWatcher,
) -> Result<bool, ()> {
    let snap = client
        .read_terminal_screen(
            session_id,
            instance_id,
            task_id,
            record.last_terminal_revision.as_deref(),
        )
        .await
        .map_err(|_| ())?;

    if let Some(lines) = snap.lines {
        let is_initial_baseline = record.last_terminal_revision.is_none();
        record.last_terminal_revision = Some(snap.revision);
        let mut new_seen = Vec::with_capacity(lines.len());
        let mut prev_counts: std::collections::HashMap<&str, usize> =
            std::collections::HashMap::new();
        for old in &record.seen_terminal_lines {
            *prev_counts.entry(old.as_str()).or_insert(0) += 1;
        }
        for line in lines {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            new_seen.push(trimmed.to_owned());
            if is_initial_baseline {
                continue;
            }
            if let Some(rem) = prev_counts.get_mut(trimmed)
                && *rem > 0
            {
                *rem -= 1;
                continue;
            }
            let matched = match &record.pattern {
                Some(pat) => match_pattern(trimmed, pat),
                None => None,
            };
            if let Some(hit) = matched {
                record.matched_total = record.matched_total.saturating_add(1);
                record.pending_coalesced.record(hit, snap.exit_code);
            }
        }
        record.seen_terminal_lines = new_seen;
        let _ = save_record(storage_dir, record);
    }

    let now_ms = now_unix_ms();
    if snap.task.finished || snap.exit_code.is_some() {
        // If no pattern was supplied, or the terminal exited with a non-zero exit code, ensure exit is surfaced!
        if record.pending_coalesced.is_empty()
            && (record.pattern.is_none() || snap.exit_code.is_some_and(|code| code != 0))
        {
            let code_label = snap
                .exit_code
                .map_or_else(|| "finished".into(), |c| format!("exit_code={c}"));
            record.matched_total = record.matched_total.saturating_add(1);
            record.pending_coalesced.record(
                format!(
                    "remote terminal `{}` exited ({code_label})",
                    snap.task.label
                ),
                snap.exit_code,
            );
        }
        if !record.pending_coalesced.is_empty() {
            let _ = flush_coalesced(
                local_host,
                local_recipient,
                remote_flow,
                storage_dir,
                host_alias,
                record,
                now_ms,
            )
            .await;
        }
        if record.status.is_active() {
            record.status = MeshWatcherStatus::Exited;
            let _ = save_record(storage_dir, record);
        }
        return Ok(true);
    }

    if !record.pending_coalesced.is_empty() {
        let cooldown_done = record
            .last_fired_unix_ms
            .is_none_or(|last| now_ms >= last.saturating_add(record.cooldown_ms));
        if cooldown_done
            && flush_coalesced(
                local_host,
                local_recipient,
                remote_flow,
                storage_dir,
                host_alias,
                record,
                now_ms,
            )
            .await
        {
            return Ok(true);
        }
    }

    Ok(false)
}

/// Deliver the pending coalesced batch. Returns `true` if the watcher reached a terminal state
/// (`once == true` or `fires_count >= max_fires`).
async fn flush_coalesced(
    local_host: &WeakRuntimeHost,
    local_recipient: &FlowRef,
    remote_flow: &FlowRef,
    storage_dir: &Path,
    host_alias: &str,
    record: &mut PersistedMeshWatcher,
    now_ms: u64,
) -> bool {
    let next_fire_seq = record.fires_count.saturating_add(1);
    let source_kind = match &record.target {
        MeshWatchTarget::Flow { .. } => "flow",
        MeshWatchTarget::Terminal { .. } => "terminal",
    };
    let payload = serde_json::json!({
        "kind": "remote_watch_matched",
        "host": host_alias,
        "handle": record.display_handle(),
        "source_kind": source_kind,
        "pattern": record.pattern,
        "merged_count": record.pending_coalesced.merged_count,
        "matches": record.pending_coalesced.samples,
        "exit_code": record.pending_coalesced.exit_code,
        "fire_sequence": next_fire_seq,
    });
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
        return false;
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
    let _ = save_record(storage_dir, record);
    reached_limit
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
}
