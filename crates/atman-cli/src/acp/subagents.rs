//! Scoped ACP observation of native child instances.

use std::{
    collections::{HashMap, HashSet},
    io,
    sync::{Arc, Mutex},
};

use atman_rt::{InstanceActivity, InstanceState, RunId, instance::TurnOutcome};
use atman_runtime::{
    Session,
    event::AtmanUuid,
    flow_runtime::{FlowWorker, host::SessionHandle},
    flow_store::FlowRef,
};
use tokio::{
    sync::{mpsc, watch},
    task::JoinSet,
};
use tokio_util::{sync::CancellationToken, task::AbortOnDropHandle};

use super::{
    child_requests::ChildRequests,
    foreground::{Activity, Foreground},
    observation::{Observation, Update},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ChildState {
    Unknown,
    Running,
    RequiresAction,
    Idle(Option<TurnOutcome>),
}

#[derive(Clone, Debug)]
pub(super) struct SubagentUpdate {
    pub parent_id: Option<String>,
    pub id: String,
    pub title: String,
    pub state: ChildState,
    pub can_cancel: bool,
}

#[derive(Clone)]
struct ChildOwner {
    worker: FlowWorker,
    lifetime: CancellationToken,
    run: Option<RunId<AtmanUuid>>,
}

/// Only active turns of already announced children of the bound root can be cancelled.
#[derive(Clone)]
pub(super) struct SubagentControls {
    workers: Arc<Mutex<HashMap<String, ChildOwner>>>,
    announcements: Arc<Mutex<HashMap<String, CancellationToken>>>,
    requests: watch::Sender<Option<Arc<ChildRequests>>>,
    lifetime: CancellationToken,
}

impl SubagentControls {
    pub(super) async fn cancel(&self, id: &str) -> io::Result<bool> {
        let Some(ChildOwner {
            worker,
            lifetime,
            run: Some(run),
        }) = self.announced_owner(id)
        else {
            return Ok(false);
        };
        let address = worker.address().clone();
        worker
            .cancel_run(run, move |target| {
                if !lifetime.is_cancelled() && target == &address {
                    Ok(())
                } else {
                    Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "ACP child control is no longer attached",
                    ))
                }
            })
            .await?;
        Ok(true)
    }

    pub(super) fn observe_worker(&self, id: &str) -> Option<(FlowWorker, CancellationToken)> {
        let owner = self.announced_owner(id)?;
        Some((owner.worker, owner.lifetime))
    }

    fn announced_owner(&self, id: &str) -> Option<ChildOwner> {
        if !self
            .announcements
            .lock()
            .unwrap()
            .get(id)
            .is_some_and(CancellationToken::is_cancelled)
        {
            return None;
        }
        let owner = self.workers.lock().unwrap().get(id).cloned()?;
        (!owner.lifetime.is_cancelled()).then_some(owner)
    }

    pub(super) fn configure_requests(&self, requests: ChildRequests) {
        self.requests.send_replace(Some(Arc::new(requests)));
    }

    /// Called once the association is enqueued on the editor connection. Child requests use
    /// the same connection after this gate, so the editor has an address for the request.
    pub(super) fn announced(&self, id: &str) {
        self.announcement_gate(id).cancel();
    }

    fn announcement_gate(&self, id: &str) -> CancellationToken {
        self.announcements
            .lock()
            .unwrap()
            .entry(id.to_owned())
            .or_default()
            .clone()
    }

    fn set_run(&self, id: &str, run: Option<RunId<AtmanUuid>>) {
        if let Some(owner) = self.workers.lock().unwrap().get_mut(id) {
            owner.run = run;
        }
    }
}

pub(super) struct Subagents {
    events: mpsc::Receiver<Update>,
    controls: SubagentControls,
    _task: AbortOnDropHandle<()>,
}

impl Subagents {
    pub(super) fn start(owner: &FlowWorker) -> io::Result<(Self, SubagentControls)> {
        let (session, mut directory) = owner.observe_session_directory()?;
        let root = owner.address().clone();
        let (send, events) = mpsc::channel(64);
        let controls = SubagentControls {
            workers: Default::default(),
            announcements: Default::default(),
            requests: watch::channel(None).0,
            lifetime: CancellationToken::new(),
        };
        let tracking = controls.clone();
        let task = tokio::spawn(async move {
            let _retire = tracking.lifetime.clone().drop_guard();
            let mut tracked = Children::default();
            let mut workers = JoinSet::new();
            loop {
                directory.borrow_and_update();
                if let Err(error) = discover(
                    &session,
                    &root,
                    &send,
                    &tracking,
                    &mut tracked,
                    &mut workers,
                )
                .await
                {
                    if error.kind() != io::ErrorKind::BrokenPipe {
                        eprintln!("Atman ACP child observation stopped: {error}");
                    }
                    break;
                }
                loop {
                    tokio::select! {
                        result = directory.changed() => {
                            if result.is_err() { return; }
                            break;
                        }
                        joined = workers.join_next(), if !workers.is_empty() => {
                            match joined {
                                Some(Ok((address, previous))) => {
                                    tracked.observed.remove(&address);
                                    if session.loaded_flow(&address.instance_id).is_some_and(|worker| {
                                        !Arc::ptr_eq(&previous, &worker.context())
                                    }) {
                                        break;
                                    }
                                }
                                Some(Err(error)) => eprintln!("Atman ACP child observer failed: {error}"),
                                None => {}
                            }
                        }
                    }
                }
            }
        });
        Ok((
            Self {
                events,
                controls: controls.clone(),
                _task: AbortOnDropHandle::new(task),
            },
            controls,
        ))
    }

    pub(super) async fn next(&mut self) -> Option<Update> {
        self.events.recv().await
    }

    pub(super) fn try_next(&mut self) -> Option<Update> {
        self.events.try_recv().ok()
    }
}

#[derive(Default)]
struct Children {
    checked: HashSet<FlowRef>,
    pending: Vec<ChildCandidate>,
    announced: HashMap<FlowRef, SubagentUpdate>,
    observed: HashSet<FlowRef>,
}

struct ChildCandidate {
    address: FlowRef,
    parent: FlowRef,
    title: String,
}

impl Drop for Subagents {
    fn drop(&mut self) {
        self.controls.lifetime.cancel();
        self.controls.workers.lock().unwrap().clear();
    }
}

async fn discover(
    session: &SessionHandle,
    root: &FlowRef,
    send: &mpsc::Sender<Update>,
    controls: &SubagentControls,
    tracked: &mut Children,
    workers: &mut JoinSet<(FlowRef, Arc<Session>)>,
) -> io::Result<()> {
    let snapshot = session.snapshot().await?;
    for registration in &snapshot.catalog.flows {
        let address = FlowRef {
            session_id: root.session_id,
            instance_id: registration.id.clone(),
        };
        if &address == root || tracked.checked.contains(&address) {
            continue;
        }
        let Ok(observed) = session.describe_flow(registration.id.clone()).await else {
            // A registered Flow may still be waiting for its original owner to install.
            continue;
        };
        tracked.checked.insert(address.clone());
        if let Some(parent) = observed
            .creation_parent()
            .filter(|parent| parent.session_id == root.session_id)
        {
            tracked.pending.push(ChildCandidate {
                address,
                parent: parent.clone(),
                title: observed.display_title,
            });
        }
    }
    while let Some(index) = tracked
        .pending
        .iter()
        .position(|row| &row.parent == root || tracked.announced.contains_key(&row.parent))
    {
        let row = tracked.pending.swap_remove(index);
        let child = announcement(&row, root, &tracked.announced);
        send.send(Update::Subagent(child.clone()))
            .await
            .map_err(disconnected)?;
        tracked.announced.insert(row.address, child);
    }
    for (address, child) in &tracked.announced {
        if !tracked.observed.contains(address)
            && let Some(worker) = session.loaded_flow(&address.instance_id)
            && worker.address() == address
        {
            tracked.observed.insert(address.clone());
            let (address, child, send, controls) = (
                address.clone(),
                child.clone(),
                send.clone(),
                controls.clone(),
            );
            workers.spawn(async move {
                let context = worker.context();
                observe_child(worker, child, send, controls).await;
                (address, context)
            });
        }
    }
    Ok(())
}

fn announcement(
    row: &ChildCandidate,
    root: &FlowRef,
    announced: &HashMap<FlowRef, SubagentUpdate>,
) -> SubagentUpdate {
    let parent = &row.parent;
    SubagentUpdate {
        parent_id: (parent != root).then(|| announced[parent].id.clone()),
        id: format!(
            "atman-child-{}-{}",
            row.address.session_id.0, row.address.instance_id.0.0
        ),
        title: row.title.clone(),
        state: ChildState::Unknown,
        can_cancel: false,
    }
}

async fn observe_child(
    worker: FlowWorker,
    mut child: SubagentUpdate,
    send: mpsc::Sender<Update>,
    controls: SubagentControls,
) {
    let foreground = Arc::new(Foreground::default());
    let (activity_sender, activity) = watch::channel(None);
    foreground.report_to(move |value| {
        activity_sender.send_replace(Some(value));
    });
    let lifetime = controls.lifetime.child_token();
    let _retire = lifetime.clone().drop_guard();
    {
        let mut workers = controls.workers.lock().unwrap();
        if lifetime.is_cancelled() {
            return;
        }
        workers.insert(
            child.id.clone(),
            ChildOwner {
                worker: worker.clone(),
                lifetime: lifetime.clone(),
                run: None,
            },
        );
    }
    let _requests = ChildRequests::watch(
        worker.clone(),
        child.id.clone(),
        controls.requests.subscribe(),
        controls.announcement_gate(&child.id),
        lifetime.clone(),
        foreground.clone(),
    );
    if let Err(error) =
        stream_child(&worker, &mut child, &send, &controls, foreground, activity).await
        && error.kind() != io::ErrorKind::BrokenPipe
    {
        eprintln!("Atman ACP child {} observation stopped: {error}", child.id);
    }
    lifetime.cancel();
    controls.workers.lock().unwrap().remove(&child.id);
    if matches!(
        child.state,
        ChildState::Running | ChildState::RequiresAction
    ) {
        child.state = ChildState::Unknown;
        child.can_cancel = false;
        let _ = send.send(Update::Subagent(child)).await;
    }
}

async fn stream_child(
    worker: &FlowWorker,
    child: &mut SubagentUpdate,
    send: &mpsc::Sender<Update>,
    controls: &SubagentControls,
    foreground: Arc<Foreground>,
    mut activity: watch::Receiver<Option<Activity>>,
) -> io::Result<()> {
    let mut observation = Observation::open(worker, true).await?;
    observation.disable_fork_cursors();
    let mut name = worker.subscribe_name();
    loop {
        let title = name.borrow_and_update().clone();
        if child.title != title {
            child.title = title;
            send.send(Update::Subagent(child.clone()))
                .await
                .map_err(disconnected)?;
        }
        let update = tokio::select! {
            result = observation.next() => result?,
            Ok(()) = name.changed() => continue,
            changed = activity.changed() => {
                if changed.is_ok()
                    && let Some(run) = foreground.run()
                {
                    let current = *activity.borrow_and_update();
                    if let Some(current) = current {
                        publish_state(child, send, controls, child_activity(current), Some(run)).await?;
                    }
                }
                continue;
            }
        };
        let Some(update) = update else {
            break;
        };
        let state = match update {
            Update::ReplayComplete => {
                let status = worker.status().await?;
                match status.execution.state() {
                    InstanceState::Open(InstanceActivity::Active(active)) => {
                        foreground.started(&active.lease.run);
                        foreground.phase(&active.lease.run, active.phase);
                        let state = (*activity.borrow_and_update())
                            .map_or(ChildState::Running, child_activity);
                        Some((state, Some(active.lease.run.clone())))
                    }
                    InstanceState::Open(InstanceActivity::Interrupted { reason, .. }) => Some((
                        ChildState::Idle(Some(TurnOutcome::Interrupted(*reason))),
                        None,
                    )),
                    InstanceState::Open(InstanceActivity::Idle) | InstanceState::Closed => Some((
                        ChildState::Idle(status.completion.map(|result| result.completion.outcome)),
                        None,
                    )),
                    _ => None,
                }
            }
            Update::Started(lease) => {
                foreground.started(&lease.run);
                let state =
                    (*activity.borrow_and_update()).map_or(ChildState::Running, child_activity);
                Some((state, Some(lease.run)))
            }
            Update::Completed(completion) => {
                foreground.finished(&completion.lease.run);
                Some((ChildState::Idle(Some(completion.outcome)), None))
            }
            Update::Phase { lease, phase } => {
                foreground.phase(&lease.run, phase);
                None
            }
            Update::InputCommitted { .. } | Update::User { .. } => None,
            update => {
                send.send(Update::SubagentEvent {
                    id: child.id.clone(),
                    update: Box::new(update),
                })
                .await
                .map_err(disconnected)?;
                None
            }
        };
        if let Some((state, run)) = state {
            publish_state(child, send, controls, state, run).await?;
        }
    }
    Ok(())
}

fn child_activity(activity: Activity) -> ChildState {
    match activity {
        Activity::Running => ChildState::Running,
        Activity::RequiresAction => ChildState::RequiresAction,
    }
}

async fn publish_state(
    child: &mut SubagentUpdate,
    send: &mpsc::Sender<Update>,
    controls: &SubagentControls,
    state: ChildState,
    run: Option<RunId<AtmanUuid>>,
) -> io::Result<()> {
    let can_cancel = run.is_some();
    controls.set_run(&child.id, run);
    if child.state != state || child.can_cancel != can_cancel {
        child.state = state;
        child.can_cancel = can_cancel;
        send.send(Update::Subagent(child.clone()))
            .await
            .map_err(disconnected)?;
    }
    Ok(())
}

fn disconnected<T>(_: mpsc::error::SendError<T>) -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "ACP child observer disconnected")
}
