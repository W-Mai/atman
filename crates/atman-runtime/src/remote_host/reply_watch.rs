//! Durable, reconnect-resilient background watcher that delivers a remote Host's pending blocking
//! interactions (`remote_interaction_waiting`) and terminal `FinalAnswer` (`remote_final_answer`)
//! into the local caller's durable inbox using causal `flow.input_status` turn correlation.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    flow_runtime::host::WeakRuntimeHost,
    flow_store::{
        FlowRef,
        inbox::{DeliveryMode, DeliveryRequest, FlowEventRef, InboxPayload, SenderIdentity},
    },
};

use super::{
    client::{RemoteBlockingInteraction, RemoteHostClient, RemoteInputConsumption},
    config::{ConfiguredHostEntry, load_host_entry_at, resolve_hosts_path},
    handle::derive_deterministic_uuid,
};

const REPLY_WATCH_POLL: Duration = Duration::from_millis(250);
const REPLY_WATCH_MAX_BACKOFF: Duration = Duration::from_secs(10);
const REPLY_WATCH_TTL_MS: u64 = 24 * 60 * 60 * 1000;
const PERSISTED_FILE_NAME: &str = "remote_reply_watchers.json";

static ACTIVE_WATCHERS: OnceLock<Mutex<HashSet<(Uuid, Uuid)>>> = OnceLock::new();
static PERSIST_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

pub(crate) fn has_active_remote_reply_watchers(session_dir: &Path, instance_id: Uuid) -> bool {
    let now_ms = now_unix_ms();
    load_persisted(session_dir)
        .into_iter()
        .any(|r| r.local_instance_id == instance_id && !r.is_expired(now_ms))
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

struct ActiveWatchGuard {
    key: (Uuid, Uuid),
}

impl ActiveWatchGuard {
    fn try_acquire(host_generation: Uuid, watch_id: Uuid) -> Option<Self> {
        let set = ACTIVE_WATCHERS.get_or_init(|| Mutex::new(HashSet::new()));
        let key = (host_generation, watch_id);
        let mut guard = set.lock().unwrap();
        if !guard.insert(key) {
            return None;
        }
        Some(Self { key })
    }
}

impl Drop for ActiveWatchGuard {
    fn drop(&mut self) {
        if let Some(set) = ACTIVE_WATCHERS.get() {
            set.lock().unwrap().remove(&self.key);
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PersistedRemoteReplyWatcher {
    watch_id: Uuid,
    local_session_id: Uuid,
    local_instance_id: Uuid,
    entry: ConfiguredHostEntry,
    remote_session_id: Uuid,
    remote_instance_id: Uuid,
    request_id: Uuid,
    baseline_pub_id: Option<Uuid>,
    pre_submit_busy: bool,
    #[serde(default)]
    consumed_turn: Option<Uuid>,
    #[serde(default)]
    notified_interaction_fingerprint: Option<String>,
    #[serde(default)]
    hosts_path: Option<PathBuf>,
    created_at_unix_ms: u64,
}

impl PersistedRemoteReplyWatcher {
    fn is_expired(&self, now_ms: u64) -> bool {
        now_ms.saturating_sub(self.created_at_unix_ms) >= REPLY_WATCH_TTL_MS
    }

    fn local_recipient(&self) -> FlowRef {
        FlowRef {
            session_id: self.local_session_id.into(),
            instance_id: atman_rt::FlowInstanceId(self.local_instance_id.into()),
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
}

fn load_persisted(storage_dir: &Path) -> Vec<PersistedRemoteReplyWatcher> {
    let _lock = PERSIST_LOCK.get_or_init(|| Mutex::new(())).lock().unwrap();
    let path = storage_dir.join(PERSISTED_FILE_NAME);
    let Ok(bytes) = std::fs::read(&path) else {
        return Vec::new();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

fn upsert_persisted(storage_dir: &Path, record: &PersistedRemoteReplyWatcher) {
    let _lock = PERSIST_LOCK.get_or_init(|| Mutex::new(())).lock().unwrap();
    let path = storage_dir.join(PERSISTED_FILE_NAME);
    let mut records: Vec<PersistedRemoteReplyWatcher> = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let now_ms = now_unix_ms();
    records.retain(|item| !item.is_expired(now_ms) && item.watch_id != record.watch_id);
    records.push(record.clone());
    write_persisted_locked(storage_dir, &path, &records);
}

fn remove_persisted(storage_dir: &Path, watch_id: Uuid) {
    let _lock = PERSIST_LOCK.get_or_init(|| Mutex::new(())).lock().unwrap();
    let path = storage_dir.join(PERSISTED_FILE_NAME);
    let Ok(bytes) = std::fs::read(&path) else {
        return;
    };
    let mut records: Vec<PersistedRemoteReplyWatcher> =
        serde_json::from_slice(&bytes).unwrap_or_default();
    let before = records.len();
    let now_ms = now_unix_ms();
    records.retain(|item| !item.is_expired(now_ms) && item.watch_id != watch_id);
    if records.len() != before {
        write_persisted_locked(storage_dir, &path, &records);
    }
}

fn write_persisted_locked(
    storage_dir: &Path,
    path: &Path,
    records: &[PersistedRemoteReplyWatcher],
) {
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

/// Resume any unfinished cross-Host reply watchers recorded in a Session's durable storage
/// directory when the Session is attached (surviving network outages, sleep, or local restarts).
pub(crate) fn resume_persisted_remote_reply_watchers(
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
            move || load_persisted(&storage_dir)
        })
        .await
        .unwrap_or_default();
        let now_ms = now_unix_ms();
        for record in records {
            if record.local_session_id != session_id {
                continue;
            }
            if record.is_expired(now_ms) {
                remove_persisted(&storage_dir, record.watch_id);
                continue;
            }
            spawn_watcher_loop(local_host.clone(), Some(storage_dir.clone()), record);
        }
    });
}

/// Spawn a durable, auto-reconnecting background watcher that waits for the remote flow's
/// `FinalAnswer` replying to `request_id` (while surfacing any intermediate remote permission
/// approval / form interaction blocks) and delivers events into the local caller's durable inbox.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_remote_reply_watcher(
    local_host: WeakRuntimeHost,
    local_recipient: FlowRef,
    entry: ConfiguredHostEntry,
    hosts_path: Option<PathBuf>,
    remote_session_id: Uuid,
    remote_instance_id: Uuid,
    request_id: Uuid,
    baseline_pub_id: Option<Uuid>,
    pre_submit_busy: bool,
    watch_id: Uuid,
) {
    let storage_dir = local_host
        .upgrade()
        .ok()
        .and_then(|host| host.session_storage_dir(local_recipient.session_id.0));
    let record = PersistedRemoteReplyWatcher {
        watch_id,
        local_session_id: local_recipient.session_id.0,
        local_instance_id: local_recipient.instance_id.0.0,
        entry,
        remote_session_id,
        remote_instance_id,
        request_id,
        baseline_pub_id,
        pre_submit_busy,
        consumed_turn: None,
        notified_interaction_fingerprint: None,
        hosts_path,
        created_at_unix_ms: now_unix_ms(),
    };
    if let Some(dir) = &storage_dir {
        upsert_persisted(dir, &record);
    }
    spawn_watcher_loop(local_host, storage_dir, record);
}

fn spawn_watcher_loop(
    local_host: WeakRuntimeHost,
    storage_dir: Option<PathBuf>,
    mut record: PersistedRemoteReplyWatcher,
) {
    let Ok(host) = local_host.upgrade() else {
        return;
    };
    let Some(_active_guard) = ActiveWatchGuard::try_acquire(host.generation(), record.watch_id)
    else {
        return;
    };
    drop(host);

    tokio::spawn(async move {
        let _active_guard = _active_guard;
        let local_recipient = record.local_recipient();
        let remote_flow_ref = FlowRef {
            session_id: record.remote_session_id.into(),
            instance_id: atman_rt::FlowInstanceId(record.remote_instance_id.into()),
        };
        let mut entry = record.refreshed_entry();
        let mut remote_handle = format!(
            "{}:{}/{}",
            entry.alias, record.remote_session_id, record.remote_instance_id
        );
        let mut client_opt = RemoteHostClient::connect(&entry).await.ok();
        let mut backoff = REPLY_WATCH_POLL;
        let mut poll_ticks: u64 = 0;

        loop {
            if record.is_expired(now_unix_ms()) {
                if let Some(dir) = &storage_dir {
                    remove_persisted(dir, record.watch_id);
                }
                return;
            }

            // Exit without deleting the persisted record if the local host or session is detached/shutting down
            // so `attach_session` resumes seamlessly later.
            let Ok(host) = local_host.upgrade() else {
                return;
            };
            if !host.is_session_attached(local_recipient.session_id.0) {
                return;
            }
            drop(host);

            if client_opt.is_none() {
                entry = record.refreshed_entry();
                remote_handle = format!(
                    "{}:{}/{}",
                    entry.alias, record.remote_session_id, record.remote_instance_id
                );
                client_opt = RemoteHostClient::connect(&entry).await.ok();
            }

            let mut disconnected = false;
            if let Some(client) = client_opt.as_ref() {
                let mut wait_for_consumption = false;
                if record.consumed_turn.is_none() {
                    match client
                        .read_input_consumption(
                            record.remote_session_id,
                            record.remote_instance_id,
                            record.request_id,
                        )
                        .await
                    {
                        Ok(RemoteInputConsumption::Committed { turn }) => {
                            record.consumed_turn = Some(turn);
                            if let Some(dir) = &storage_dir {
                                upsert_persisted(dir, &record);
                            }
                        }
                        Ok(RemoteInputConsumption::Cancelled) => {
                            if let Some(dir) = &storage_dir {
                                remove_persisted(dir, record.watch_id);
                            }
                            return;
                        }
                        Ok(RemoteInputConsumption::Pending) => {
                            wait_for_consumption = true;
                        }
                        Ok(RemoteInputConsumption::Unavailable) => {
                            wait_for_consumption = record.pre_submit_busy;
                        }
                        Err(_) => {
                            disconnected = true;
                        }
                    }
                }

                if !disconnected && !wait_for_consumption {
                    match client
                        .list_output_publications(
                            record.remote_session_id,
                            record.remote_instance_id,
                            record.baseline_pub_id,
                        )
                        .await
                    {
                        Ok(pubs) => {
                            backoff = REPLY_WATCH_POLL;
                            let matched = if let Some(target_turn) = record.consumed_turn {
                                pubs.iter()
                                    .rev()
                                    .find(|p| p.turn_id == Some(target_turn))
                                    .or_else(|| {
                                        pubs.iter().rev().find(|p| {
                                            p.turn_id.is_none()
                                                && (p.publication_id != record.baseline_pub_id
                                                    || record.baseline_pub_id.is_none())
                                        })
                                    })
                            } else {
                                pubs.iter().rev().find(|p| {
                                    p.publication_id != record.baseline_pub_id
                                        || record.baseline_pub_id.is_none()
                                })
                            };
                            if let Some(item) = matched {
                                match deliver_remote_reply(
                                    &local_host,
                                    &local_recipient,
                                    record.watch_id,
                                    &entry.alias,
                                    &remote_handle,
                                    &remote_flow_ref,
                                    item.publication_id,
                                    &item.text,
                                )
                                .await
                                {
                                    DeliveryAttempt::Delivered | DeliveryAttempt::TargetClosed => {
                                        if let Some(dir) = &storage_dir {
                                            remove_persisted(dir, record.watch_id);
                                        }
                                        return;
                                    }
                                    DeliveryAttempt::RetryLater => {}
                                }
                            }
                        }
                        Err(_) => {
                            disconnected = true;
                        }
                    }
                }

                // Probe pending remote operator interactions/approvals every 4th tick (~1s) so
                // a remote session blocked on approval or `form.ask` immediately notifies the local
                // session instead of waiting silently.
                if !disconnected && poll_ticks % 4 == 3 {
                    match client
                        .read_blocking_interactions(
                            record.remote_session_id,
                            record.remote_instance_id,
                        )
                        .await
                    {
                        Ok(Some(blocking)) => {
                            backoff = REPLY_WATCH_POLL;
                            if record.notified_interaction_fingerprint.as_deref()
                                != Some(blocking.fingerprint.as_str())
                                && deliver_remote_interaction_waiting(
                                    &local_host,
                                    &local_recipient,
                                    record.watch_id,
                                    &entry.alias,
                                    &remote_handle,
                                    &remote_flow_ref,
                                    &blocking,
                                )
                                .await
                            {
                                record.notified_interaction_fingerprint =
                                    Some(blocking.fingerprint);
                                if let Some(dir) = &storage_dir {
                                    upsert_persisted(dir, &record);
                                }
                            }
                        }
                        Ok(None) => {
                            backoff = REPLY_WATCH_POLL;
                        }
                        Err(_) => {
                            disconnected = true;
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
                backoff = (backoff * 2).min(REPLY_WATCH_MAX_BACKOFF);
            }
            poll_ticks = poll_ticks.wrapping_add(1);
            tokio::time::sleep(backoff).await;
        }
    });
}

enum DeliveryAttempt {
    Delivered,
    TargetClosed,
    RetryLater,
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
) -> DeliveryAttempt {
    let Ok(host) = local_host.upgrade() else {
        return DeliveryAttempt::RetryLater;
    };
    let worker = match host.flow(local_recipient).await {
        Ok(worker) => worker,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return DeliveryAttempt::TargetClosed;
        }
        Err(_) => return DeliveryAttempt::RetryLater,
    };
    if let Ok(state) = worker.state().await
        && *state.state() == atman_rt::InstanceState::Closed
    {
        return DeliveryAttempt::TargetClosed;
    }
    let pub_bytes = publication_id.map(|u| *u.as_bytes());
    let delivery_request_id = match &pub_bytes {
        Some(bytes) => derive_deterministic_uuid(
            b"atman:remote-reply-delivery:v1:",
            &[watch_id.as_bytes(), bytes],
        ),
        None => {
            derive_deterministic_uuid(b"atman:remote-reply-delivery:v1:", &[watch_id.as_bytes()])
        }
    };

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
    if worker.accept_input(request, |_| Ok(())).await.is_ok() {
        host.ensure_local_target_awake(local_recipient).await;
        DeliveryAttempt::Delivered
    } else if let Ok(state) = worker.state().await
        && *state.state() == atman_rt::InstanceState::Closed
    {
        DeliveryAttempt::TargetClosed
    } else {
        DeliveryAttempt::RetryLater
    }
}

async fn deliver_remote_interaction_waiting(
    local_host: &WeakRuntimeHost,
    local_recipient: &FlowRef,
    watch_id: Uuid,
    host_alias: &str,
    remote_handle: &str,
    remote_flow: &FlowRef,
    blocking: &RemoteBlockingInteraction,
) -> bool {
    let Ok(host) = local_host.upgrade() else {
        return false;
    };
    let Ok(worker) = host.flow(local_recipient).await else {
        return false;
    };
    let delivery_request_id = derive_deterministic_uuid(
        b"atman:remote-interaction-waiting:v1:",
        &[watch_id.as_bytes(), blocking.fingerprint.as_bytes()],
    );
    let compact_json = blocking.compact_review.map(|(id, slice_count)| {
        serde_json::json!({
            "id": id.to_string(),
            "slice_count": slice_count,
        })
    });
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
                "hint": "Remote flow is paused waiting for operator approval or form input on that Host. Notify the user which Host/Session needs approval or input; the reply watcher stays active and will still deliver remote_final_answer once resolved.",
            }),
        },
    };
    let ok = worker.accept_input(request, |_| Ok(())).await.is_ok();
    if ok {
        host.ensure_local_target_awake(local_recipient).await;
    }
    ok
}
