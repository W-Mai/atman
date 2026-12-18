//! Read-only activity subscription for a conversation surface.

use std::io;

use atman_rt::FlowInstance;
use tokio::sync::{broadcast, watch};
use tokio_util::task::AbortOnDropHandle;

use super::{FlowWorker, host::SessionHandle};
use crate::{
    TaskSnapshot,
    event::AtmanUuid,
    flow_store::{
        FlowRef,
        subscription::SubscriptionPurpose,
        timer::TimerRecord,
        watch_view::{WatchProgress, WatchRecord, WatchRegistration},
    },
    task_registry::TaskFilter,
};

#[derive(Clone, Debug)]
pub struct ActivityFlow {
    pub registration_order: usize,
    pub address: FlowRef,
    pub title: String,
    pub preview: String,
    pub state: Option<FlowInstance<AtmanUuid>>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct ActivitySnapshot {
    pub flows: Vec<ActivityFlow>,
    pub tasks: Vec<TaskSnapshot>,
    /// `None` until the viewing flow's durable timers were read, so loading is distinct from empty.
    pub timers: Option<Vec<TimerRecord>>,
    pub timers_error: Option<String>,
    /// Registrations only: progress counters need the full replay and stay at their defaults here.
    pub watchers: Option<Vec<WatchRecord>>,
    pub watchers_error: Option<String>,
    pub remote_mesh_watchers: Vec<crate::remote_host::PersistedMeshWatcher>,
    pub error: Option<String>,
}

type Schedule = (
    Vec<TimerRecord>,
    Vec<WatchRecord>,
    Vec<crate::remote_host::PersistedMeshWatcher>,
);

/// Projected user-visible fields of a `PersistedMeshWatcher` for `ActivitySnapshot` change
/// detection so volatile polling cursors (`seen_terminal_lines`, `last_terminal_revision`, etc.)
/// do not trigger spurious snapshot churn.
#[derive(Eq, PartialEq)]
struct RemoteMeshWatcherKey {
    watch_id: uuid::Uuid,
    host: String,
    target: crate::remote_host::MeshWatchTarget,
    pattern: Option<String>,
    once: bool,
    cooldown_ms: u64,
    max_fires: Option<u64>,
    status: crate::remote_host::MeshWatcherStatus,
    registered_at_unix_ms: u64,
    expires_at_unix_ms: Option<u64>,
    fires_count: u64,
    matched_total: u64,
    pending_coalesced: usize,
    last_fired_unix_ms: Option<u64>,
    last_matched_at_unix_ms: Option<u64>,
    last_error: Option<String>,
}

impl ActivitySnapshot {
    fn install_schedule(&mut self, read: io::Result<Schedule>) -> bool {
        let before = (
            self.timers.clone(),
            self.watchers_key(),
            self.remote_mesh_watchers_key(),
            self.timers_error.clone(),
        );
        match read {
            Ok((timers, watchers, remote_mesh_watchers)) => {
                self.timers = Some(timers);
                self.watchers = Some(watchers);
                self.remote_mesh_watchers = remote_mesh_watchers;
                self.timers_error = None;
                self.watchers_error = None;
            }
            // A failed refresh keeps the last rows and reports the reason beside them.
            Err(error) => {
                self.timers_error = Some(error.to_string());
                self.watchers_error = self.timers_error.clone();
            }
        }
        before
            != (
                self.timers.clone(),
                self.watchers_key(),
                self.remote_mesh_watchers_key(),
                self.timers_error.clone(),
            )
    }

    fn watchers_key(&self) -> Option<Vec<WatchRegistration>> {
        self.watchers
            .as_ref()
            .map(|rows| rows.iter().map(|row| row.registration.clone()).collect())
    }

    fn remote_mesh_watchers_key(&self) -> Vec<RemoteMeshWatcherKey> {
        self.remote_mesh_watchers
            .iter()
            .map(|row| RemoteMeshWatcherKey {
                watch_id: row.watch_id,
                host: row.entry.alias.clone(),
                target: row.target.clone(),
                pattern: row.pattern.clone(),
                once: row.once,
                cooldown_ms: row.cooldown_ms,
                max_fires: row.max_fires,
                status: row.status,
                registered_at_unix_ms: row.registered_at_unix_ms,
                expires_at_unix_ms: row.expires_at_unix_ms,
                fires_count: row.fires_count,
                matched_total: row.matched_total,
                pending_coalesced: row.pending_coalesced_count(),
                last_fired_unix_ms: row.last_fired_unix_ms,
                last_matched_at_unix_ms: row.last_matched_at_unix_ms,
                last_error: row.last_error.clone(),
            })
            .collect()
    }
}

async fn read_schedule(worker: &FlowWorker) -> io::Result<Schedule> {
    let (timers, watchers) = worker
        .request(|store| {
            let timers = store.timers().cloned().collect();
            let watchers = store
                .flow_subscriptions()
                .filter(|record| record.subscription.purpose == SubscriptionPurpose::Watcher)
                .cloned()
                .map(WatchRegistration::Flow)
                .chain(
                    store
                        .process_watches()
                        .cloned()
                        .map(WatchRegistration::Process),
                )
                .map(|registration| WatchRecord {
                    registration,
                    progress: WatchProgress::default(),
                })
                .collect();
            Ok((timers, watchers))
        })
        .await?;
    let remote_mesh = match worker.session_storage_dir() {
        Some(session_dir) => {
            crate::remote_host::list_remote_mesh_watchers_async(
                session_dir,
                worker.address.instance_id.0.0,
                false,
            )
            .await
        }
        None => Vec::new(),
    };
    Ok((timers, watchers, remote_mesh))
}

/// Dropping a view releases its observer without stopping any execution owner.
pub struct ActivityReader {
    snapshots: watch::Receiver<ActivitySnapshot>,
    refresh: std::sync::Arc<tokio::sync::Notify>,
    _task: AbortOnDropHandle<()>,
}

impl ActivityReader {
    pub fn snapshot(&mut self) -> ActivitySnapshot {
        self.snapshots.borrow_and_update().clone()
    }

    /// Re-read timers and watchers and publish the result even when nothing changed.
    pub fn refresh(&self) {
        self.refresh.notify_one();
    }

    pub async fn changed(&mut self) {
        if self.snapshots.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

struct ObservedFlow {
    index: usize,
    name: watch::Receiver<String>,
    state: watch::Receiver<FlowInstance<AtmanUuid>>,
    live: super::live::LiveOutputReader,
}

type States = Vec<ObservedFlow>;

async fn capture(
    session: &SessionHandle,
    owner: &FlowRef,
) -> io::Result<(Vec<ActivityFlow>, States)> {
    let catalog = session.snapshot().await?.catalog;
    let mut rows = Vec::new();
    let mut states = Vec::new();
    for (registration_order, registration) in catalog.flows.iter().enumerate().rev() {
        if registration.id == owner.instance_id || catalog.archived_flows.contains(&registration.id)
        {
            continue;
        }
        // Subscribe before reading so a transition during capture remains observable.
        let mut preview = String::new();
        if let Some(worker) = session.loaded_flow(&registration.id) {
            let mut live = worker.subscribe_live_output();
            preview = live.preview();
            states.push(ObservedFlow {
                index: rows.len(),
                name: worker.subscribe_name(),
                state: worker.subscribe_state(),
                live,
            });
        }
        let address = FlowRef {
            session_id: owner.session_id,
            instance_id: registration.id.clone(),
        };
        let (title, state, recorded_preview, error) =
            match session.describe_flow(registration.id.clone()).await {
                Ok(observation) => (
                    observation.display_title,
                    Some(observation.state),
                    observation.preview,
                    None,
                ),
                Err(error) => (
                    "Unavailable flow".into(),
                    None,
                    None,
                    Some(error.to_string()),
                ),
            };
        if preview.is_empty() {
            preview = recorded_preview.unwrap_or_default();
        }
        rows.push(ActivityFlow {
            registration_order,
            address,
            title,
            preview,
            state,
            error,
        });
    }
    Ok((rows, states))
}

async fn state_changed(states: &mut States) {
    if states.is_empty() {
        std::future::pending::<()>().await;
    }
    let waits: Vec<_> = states
        .iter_mut()
        .map(|flow| {
            Box::pin(async {
                tokio::select! {
                    result = flow.state.changed() => result.is_ok(),
                    result = flow.name.changed() => result.is_ok(),
                    _ = flow.live.changed() => true,
                }
            })
        })
        .collect();
    let (result, index, remaining) = futures::future::select_all(waits).await;
    drop(remaining);
    if !result {
        states.remove(index);
    }
}

impl FlowWorker {
    /// Read the native catalog and its live-owner notifications for this worker's owning Session.
    /// The local frontend must authenticate its attachment before it uses sibling handles.
    pub fn observe_session_directory(&self) -> io::Result<(SessionHandle, watch::Receiver<()>)> {
        let host = self
            .host
            .as_ref()
            .ok_or_else(|| io::Error::other("flow has no attached session host"))?
            .upgrade()?;
        Ok((
            host.session(self.address.session_id.into())?,
            host.changes(),
        ))
    }

    /// Weakly observe all attached Sessions on this worker's RuntimeHost without preventing host
    /// shutdown or cold-opening detached sessions.
    pub fn observe_host_directory(
        &self,
    ) -> io::Result<(
        crate::flow_runtime::host::WeakRuntimeHost,
        watch::Receiver<()>,
    )> {
        let weak = self
            .host
            .as_ref()
            .ok_or_else(|| io::Error::other("flow has no attached session host"))?
            .clone();
        let host = weak.upgrade()?;
        Ok((weak, host.changes()))
    }

    /// Observe sibling flow states and this flow's processes without loading inactive execution owners.
    pub async fn subscribe_activity(&self) -> io::Result<ActivityReader> {
        let host = self.host.as_ref().map(|host| host.upgrade()).transpose()?;
        let mut directory = host.as_ref().map(|host| host.changes());
        let session = host
            .as_ref()
            .map(|host| host.session(self.address.session_id.into()))
            .transpose()?;
        let owner = self.address.clone();
        let tasks = self.resources.tasks().clone();
        let mut events = tasks.subscribe();
        let mut snapshot = ActivitySnapshot {
            flows: Vec::new(),
            tasks: tasks.list(&TaskFilter::default()),
            timers: None,
            timers_error: None,
            watchers: None,
            watchers_error: None,
            remote_mesh_watchers: Vec::new(),
            error: None,
        };
        // Subscribe before the first read so a commit during capture stays observable.
        let worker = self.clone();
        let mut commits = self.subscribe_commits();
        commits.borrow_and_update();
        let mut remote_mesh_changes = crate::remote_host::remote_mesh_watcher_change_signal();
        remote_mesh_changes.borrow_and_update();
        let (sender, snapshots) = watch::channel(snapshot.clone());
        let refresh = std::sync::Arc::new(tokio::sync::Notify::new());
        let refresh_requests = refresh.clone();
        let task = tokio::spawn(async move {
            let mut states = Vec::new();
            // Catalog inspection can read inactive journals; keep it off the view attachment path.
            if let Some(session) = &session {
                match capture(session, &owner).await {
                    Ok((flows, current)) => {
                        snapshot.flows = flows;
                        states = current;
                    }
                    Err(error) => snapshot.error = Some(error.to_string()),
                }
            }
            snapshot.install_schedule(read_schedule(&worker).await);
            if sender.send(snapshot.clone()).is_err() {
                return;
            }
            loop {
                tokio::select! {
                    result = async {
                        match &mut directory {
                            Some(directory) => directory.changed().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        if result.is_err() { break; }
                        match capture(session.as_ref().unwrap(), &owner).await {
                            Ok((flows, current)) => {
                                snapshot.flows = flows;
                                states = current;
                                snapshot.error = None;
                            }
                            Err(error) => snapshot.error = Some(error.to_string()),
                        }
                    }
                    _ = state_changed(&mut states) => {}
                    _ = refresh_requests.notified() => {
                        snapshot.install_schedule(read_schedule(&worker).await);
                    }
                    result = commits.changed() => {
                        if result.is_err() { break; }
                        // Most commits are transcript writes; publish only when a timer or watcher row changed.
                        if !snapshot.install_schedule(read_schedule(&worker).await) { continue; }
                    }
                    result = remote_mesh_changes.changed() => {
                        if result.is_err() { break; }
                        if !snapshot.install_schedule(read_schedule(&worker).await) { continue; }
                    }
                    result = events.recv() => {
                        if matches!(result, Err(broadcast::error::RecvError::Closed)) { break; }
                        // A complete snapshot also repairs a lagged broadcast receiver.
                        snapshot.tasks = tasks.list(&TaskFilter::default());
                    }
                }
                for flow in &mut states {
                    snapshot.flows[flow.index].title = flow.name.borrow_and_update().clone();
                    snapshot.flows[flow.index].state = Some(flow.state.borrow_and_update().clone());
                    snapshot.flows[flow.index].preview = flow.live.preview();
                }
                if sender.send(snapshot.clone()).is_err() {
                    break;
                }
            }
        });
        Ok(ActivityReader {
            snapshots,
            refresh,
            _task: AbortOnDropHandle::new(task),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_schedule_ignores_volatile_remote_mesh_cursor_churn() {
        use crate::remote_host::{MeshWatchTarget, MeshWatcherStatus, PersistedMeshWatcher};

        let make_mesh = |rev: &str, lines: &[&str], status: MeshWatcherStatus, matched: u64| {
            serde_json::from_value::<PersistedMeshWatcher>(serde_json::json!({
                "watch_id": "0194f2c1-0000-7000-8000-0000000000aa",
                "local_session_id": "0194f2c1-0000-7000-8000-000000000001",
                "local_instance_id": "0194f2c1-0000-7000-8000-000000000002",
                "entry": {
                    "alias": "gpu-box",
                    "endpoint": "ssh://gpu-box.example",
                },
                "target": MeshWatchTarget::Terminal {
                    session_id: uuid::Uuid::parse_str("0194f2c1-0000-7000-8000-000000000003").unwrap(),
                    instance_id: uuid::Uuid::parse_str("0194f2c1-0000-7000-8000-000000000004").unwrap(),
                    task_id: uuid::Uuid::parse_str("0194f2c1-0000-7000-8000-000000000005").unwrap(),
                    label: "train".into(),
                },
                "pattern": null,
                "once": false,
                "cooldown_ms": 10_000,
                "max_fires": null,
                "status": status,
                "registered_at_unix_ms": 1_766_000_000_000u64,
                "expires_at_unix_ms": null,
                "fires_count": 0,
                "matched_total": matched,
                "last_terminal_revision": rev,
                "seen_terminal_lines": lines,
            }))
            .unwrap()
        };

        let mut snap = ActivitySnapshot::default();
        assert!(snap.install_schedule(Ok((
            Vec::new(),
            Vec::new(),
            vec![make_mesh(
                "rev-1",
                &["epoch 1"],
                MeshWatcherStatus::Active,
                0
            )],
        ))));
        // Volatile terminal cursor / viewport lines changing must NOT report a snapshot change.
        assert!(!snap.install_schedule(Ok((
            Vec::new(),
            Vec::new(),
            vec![make_mesh(
                "rev-2",
                &["epoch 1", "epoch 2"],
                MeshWatcherStatus::Active,
                0,
            )],
        ))));
        // Status or match count changes MUST still be reported.
        assert!(snap.install_schedule(Ok((
            Vec::new(),
            Vec::new(),
            vec![make_mesh(
                "rev-2",
                &["epoch 1", "epoch 2"],
                MeshWatcherStatus::Exited,
                1,
            )],
        ))));
    }
}
