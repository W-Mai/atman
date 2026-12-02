//! Project the native Flow owner's PTYs without taking ownership of their processes.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    future::pending,
    num::NonZeroU16,
    sync::{Arc, Mutex, OnceLock},
};

use agent_client_protocol::{Error, schema::MaybeUndefined, v2::schema};
use atman_runtime::{
    flow_runtime::FlowWorker,
    redact::Redactor,
    task_registry::{
        KillOutcome, TaskEvent, TaskFilter, TaskId, TaskKind, TaskSnapshot, TaskStatus,
    },
    tools::term::{RawTermEvent, TermEntry},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use tokio::{
    sync::{broadcast::error::RecvError, mpsc},
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;

const EXISTING_OUTPUT_TAIL: u64 = 64 * 1024;
static DEFAULT_REDACTOR: OnceLock<Redactor> = OnceLock::new();

pub(super) enum TerminalEvent {
    Update(Box<schema::SessionUpdate>),
    BackgroundChanged,
}

impl TerminalEvent {
    fn update(update: schema::SessionUpdate) -> Self {
        Self::Update(Box::new(update))
    }
}

#[derive(Clone, Default)]
pub(super) struct ChildTerminals {
    routes: Arc<Mutex<HashMap<schema::SessionId, Arc<ChildTerminalRoute>>>>,
}

impl ChildTerminals {
    pub(super) fn get(&self, id: &schema::SessionId) -> Option<Arc<ChildTerminalRoute>> {
        self.routes.lock().unwrap().get(id).cloned()
    }

    pub(super) fn attach(
        &self,
        id: &schema::SessionId,
        worker: &FlowWorker,
        owner: CancellationToken,
        initial: Option<schema::StateUpdate>,
    ) -> Option<Arc<ChildTerminalRoute>> {
        let mut routes = self.routes.lock().unwrap();
        if routes.get(id).is_some_and(|route| route.owns(worker)) {
            return None;
        }
        let route = Arc::new(ChildTerminalRoute {
            terminals: Terminals::new(worker),
            owner,
            state: Mutex::new(initial),
        });
        routes.insert(id.clone(), route.clone());
        Some(route)
    }

    pub(super) fn retire(&self, id: &schema::SessionId, route: &Arc<ChildTerminalRoute>) {
        let mut routes = self.routes.lock().unwrap();
        if routes
            .get(id)
            .is_some_and(|current| Arc::ptr_eq(current, route))
        {
            routes.remove(id);
        }
    }

    pub(super) fn with_current(
        &self,
        id: &schema::SessionId,
        route: &Arc<ChildTerminalRoute>,
        emit: impl FnOnce() -> Result<(), Error>,
    ) -> Result<(), Error> {
        let routes = self.routes.lock().unwrap();
        if routes
            .get(id)
            .is_some_and(|current| Arc::ptr_eq(current, route))
        {
            emit()?;
        }
        Ok(())
    }
}

pub(super) struct ChildTerminalRoute {
    pub(super) terminals: Terminals,
    pub(super) owner: CancellationToken,
    state: Mutex<Option<schema::StateUpdate>>,
}

impl ChildTerminalRoute {
    pub(super) fn owns(&self, worker: &FlowWorker) -> bool {
        !self.owner.is_cancelled()
            && self.terminals.worker.address() == worker.address()
            && Arc::ptr_eq(&self.terminals.worker.context(), &worker.context())
    }

    pub(super) fn report_state(
        &self,
        update: Option<schema::StateUpdate>,
        emit: impl FnOnce(Option<schema::StateUpdate>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let mut state = self.state.lock().unwrap();
        *state = update;
        emit(self.with_background(state.clone()))
    }

    pub(super) fn report_background(
        &self,
        emit: impl FnOnce(schema::StateUpdate) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let state = self.state.lock().unwrap();
        let mut update = self.with_background(state.clone()).unwrap_or_else(|| {
            schema::StateUpdate::Unknown(
                schema::UnknownStateUpdate::new().background(self.terminals.background()),
            )
        });
        if let schema::StateUpdate::Idle(idle) = &mut update {
            idle.stop_reason = None;
        }
        emit(update)
    }

    fn with_background(&self, state: Option<schema::StateUpdate>) -> Option<schema::StateUpdate> {
        let mut state = state?;
        let background = match &mut state {
            schema::StateUpdate::Running(state) => &mut state.background,
            schema::StateUpdate::Idle(state) => &mut state.background,
            schema::StateUpdate::RequiresAction(state) => &mut state.background,
            schema::StateUpdate::Unknown(state) => &mut state.background,
            _ => return Some(state),
        };
        *background = Some(self.terminals.background());
        Some(state)
    }
}

#[derive(Default)]
struct Announced {
    active: BTreeMap<String, TaskId>,
    tools: HashMap<schema::ToolCallId, ToolLinks>,
}

#[derive(Default)]
struct ToolLinks {
    announced: bool,
    terminals: Vec<schema::TerminalId>,
}

#[derive(Clone)]
pub(super) struct Terminals {
    worker: FlowWorker,
    announced: Arc<Mutex<Announced>>,
}

impl Terminals {
    pub(super) fn new(worker: &FlowWorker) -> Self {
        Self {
            worker: worker.clone(),
            announced: Arc::default(),
        }
    }

    pub(super) fn background(&self) -> Vec<schema::BackgroundWork> {
        self.announced
            .lock()
            .unwrap()
            .active
            .keys()
            .map(|id| {
                schema::BackgroundWork::Terminal(schema::BackgroundTerminal::new(id.as_str()))
            })
            .collect()
    }

    pub(super) async fn cancel(
        &self,
        id: &schema::TerminalId,
        attached: impl FnOnce() -> bool + Send + 'static,
    ) -> Result<(), Error> {
        let task = self
            .announced
            .lock()
            .unwrap()
            .active
            .get(id.0.as_ref())
            .cloned();
        let task = task.ok_or_else(|| super::invalid("Terminal is not active on this session"))?;
        let worker = self.worker.clone();
        let id = id.clone();
        tokio::task::spawn_blocking(move || {
            let tasks = worker.resources().tasks();
            let snapshot = tasks
                .lookup(&task)
                .filter(|snapshot| snapshot.source_handle.as_str() == id.0.as_ref());
            if snapshot.and_then(|task| source(&worker, &task)).is_some()
                && attached()
                && matches!(tasks.kill_from_operator(&task), KillOutcome::Killed { .. })
            {
                return Ok(());
            }
            Err(super::invalid("Terminal is not active on this session"))
        })
        .await
        .map_err(super::runtime_error)?
    }

    /// Serialize content replacements with terminal link appends for the same native tool call.
    pub(super) fn report_tool_update(
        &self,
        mut update: schema::ToolCallUpdate,
        mut emit: impl FnMut(schema::SessionUpdate) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let mut announced = self.announced.lock().unwrap();
        let id = update.tool_call_id.clone();
        let links = announced.tools.entry(id.clone()).or_default();
        let replacement = !update.content.is_undefined();
        if replacement && !links.terminals.is_empty() {
            if update.content.is_null() {
                update.content = MaybeUndefined::Value(Vec::new());
            }
            if let MaybeUndefined::Value(content) = &mut update.content {
                for terminal in &links.terminals {
                    let link = terminal_content(terminal);
                    if !content.contains(&link) {
                        content.push(link);
                    }
                }
            }
        }
        emit(schema::SessionUpdate::ToolCallUpdate(update))?;
        if !links.announced && !replacement {
            for terminal in &links.terminals {
                emit(link_update(&id, terminal))?;
            }
        }
        links.announced = true;
        Ok(())
    }

    pub(super) async fn observe(
        &self,
        lifetime: CancellationToken,
        owner_retired: Option<CancellationToken>,
        mut emit: impl FnMut(TerminalEvent) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let tasks = self.worker.resources().tasks();
        let mut events = tasks.subscribe();
        let filter = TaskFilter {
            kind: Some(TaskKind::Terminal),
            session_id: Some(self.worker.context().id().to_string()),
            ..TaskFilter::default()
        };
        let (send, mut output) = mpsc::channel(32);
        let mut readers = JoinSet::new();
        let mut seen = HashSet::new();
        for task in tasks.list(&filter) {
            if seen.insert(task.id.clone()) {
                self.track(&task, EXISTING_OUTPUT_TAIL, &mut readers, &send, &mut emit)?;
            }
        }

        let retirement = async {
            match owner_retired {
                Some(owner) => owner.cancelled().await,
                None => pending().await,
            }
        };
        tokio::pin!(retirement);
        let mut retiring = false;
        loop {
            if retiring && readers.is_empty() && output.is_empty() {
                return Ok(());
            }
            tokio::select! {
                _ = lifetime.cancelled() => return Ok(()),
                _ = &mut retirement, if !retiring => {
                    retiring = true;
                    for task in tasks.list(&filter) {
                        if seen.insert(task.id.clone()) {
                            self.track(&task, u64::MAX, &mut readers, &send, &mut emit)?;
                        }
                    }
                },
                event = events.recv(), if !retiring => match event {
                    Ok(TaskEvent::Registered(task)) if task.kind == TaskKind::Terminal => {
                        if seen.insert(task.id.clone()) {
                            self.track(&task, u64::MAX, &mut readers, &send, &mut emit)?;
                        }
                    }
                    Ok(TaskEvent::StatusChanged { id, kind: TaskKind::Terminal, new: TaskStatus::Killing, .. }) => {
                        let announced = self.announced.lock().unwrap();
                        if let Some((handle, _)) = announced.active.iter().find(|(_, task)| **task == id) {
                            emit(TerminalEvent::update(schema::SessionUpdate::TerminalUpdate(
                                schema::TerminalUpdate::new(handle.as_str()).capabilities(MaybeUndefined::Null),
                            )))?;
                        }
                    }
                    Err(RecvError::Lagged(_)) => {
                        for task in tasks.list(&filter) {
                            if seen.insert(task.id.clone()) {
                                self.track(&task, u64::MAX, &mut readers, &send, &mut emit)?;
                            }
                        }
                    }
                    Err(RecvError::Closed) => return Ok(()),
                    _ => {}
                },
                Some((id, event)) = output.recv() => match event {
                    RawTermEvent::Size { rows, cols } => {
                        if let (Some(rows), Some(cols)) = (NonZeroU16::new(rows), NonZeroU16::new(cols)) {
                            emit(TerminalEvent::update(schema::SessionUpdate::TerminalUpdate(
                                schema::TerminalUpdate::new(id).size(schema::TerminalSize::new(cols, rows)),
                            )))?;
                        }
                    }
                    RawTermEvent::Bytes(bytes) => {
                        emit(TerminalEvent::update(schema::SessionUpdate::TerminalOutputChunk(
                            schema::TerminalOutputChunk::new(id, STANDARD.encode(bytes)),
                        )))?;
                    }
                    RawTermEvent::Exited(exit) => {
                        let ended = {
                            let mut announced = self.announced.lock().unwrap();
                            emit(TerminalEvent::update(schema::SessionUpdate::TerminalUpdate(
                                schema::TerminalUpdate::new(id.clone())
                                    .capabilities(MaybeUndefined::Null)
                                    .exit_status(schema::TerminalExitStatus::new()
                                        .exit_code(exit.exit_code.map(i64::from))
                                        .signal(exit.signal)),
                            )))?;
                            announced.active.remove(id.0.as_ref())
                        };
                        if ended.is_some() {
                            emit(TerminalEvent::BackgroundChanged)?;
                        }
                    }
                },
                Some(joined) = readers.join_next(), if !readers.is_empty() => {
                    joined.map_err(super::runtime_error)?;
                }
            }
        }
    }

    fn track(
        &self,
        task: &TaskSnapshot,
        retained_tail: u64,
        readers: &mut JoinSet<()>,
        send: &mpsc::Sender<(schema::TerminalId, RawTermEvent)>,
        emit: &mut impl FnMut(TerminalEvent) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let Some(entry) = source(&self.worker, task) else {
            return Ok(());
        };
        let id = schema::TerminalId::new(task.source_handle.as_str());
        let mut update = schema::TerminalUpdate::new(id.clone());
        if let Some(command) = &task.command {
            let configured = self.worker.context().sink().redactor();
            let redactor = configured
                .as_deref()
                .unwrap_or_else(|| DEFAULT_REDACTOR.get_or_init(Redactor::builtin));
            update = update.command(redactor.redact(command).0);
        }
        let active = task.is_running() && entry.raw_exit().is_none();
        if active && task.status == TaskStatus::Running {
            update = update.capabilities(
                schema::TerminalCapabilities::new()
                    .cancel(schema::TerminalCancelCapabilities::new()),
            );
        }
        {
            let mut announced = self.announced.lock().unwrap();
            if active {
                announced
                    .active
                    .insert(task.source_handle.clone(), task.id.clone());
            }
            emit(TerminalEvent::update(
                schema::SessionUpdate::TerminalUpdate(update),
            ))?;
            if let Some(origin) = entry.origin() {
                let tool = schema::ToolCallId::new(super::observation::tool_id(
                    &origin.run,
                    &origin.tool_use_id,
                ));
                let links = announced.tools.entry(tool.clone()).or_default();
                links.terminals.push(id.clone());
                if links.announced {
                    emit(TerminalEvent::update(link_update(&tool, &id)))?;
                }
            }
        }
        if active {
            emit(TerminalEvent::BackgroundChanged)?;
        }
        let send = send.clone();
        readers.spawn(read_terminal(entry, id, retained_tail, send));
        Ok(())
    }
}

fn source(worker: &FlowWorker, task: &TaskSnapshot) -> Option<Arc<TermEntry>> {
    let owner = worker.context().id().to_string();
    if task.kind != TaskKind::Terminal || task.session_id != owner {
        return None;
    }
    let entry = worker
        .resources()
        .terminals()
        .lookup(&task.source_handle, &owner)
        .ok()?;
    let same = entry.task_id.lock().unwrap().as_ref() == Some(&task.id);
    same.then_some(entry)
}

fn terminal_content(terminal: &schema::TerminalId) -> schema::ToolCallContent {
    schema::ToolCallContent::Terminal(schema::Terminal::new(terminal.clone()))
}

fn link_update(tool: &schema::ToolCallId, terminal: &schema::TerminalId) -> schema::SessionUpdate {
    schema::SessionUpdate::ToolCallContentChunk(schema::ToolCallContentChunk::new(
        tool.clone(),
        terminal_content(terminal),
    ))
}

async fn read_terminal(
    entry: Arc<TermEntry>,
    id: schema::TerminalId,
    retained_tail: u64,
    send: mpsc::Sender<(schema::TerminalId, RawTermEvent)>,
) {
    let failure = async {
        let mut reader = entry.observe_raw_output(retained_tail).await?;
        while let Some(event) = reader.next().await? {
            if send.send((id.clone(), event)).await.is_err() {
                break;
            }
        }
        Ok::<_, std::io::Error>(())
    }
    .await;
    if let Err(error) = failure {
        eprintln!("Atman ACP terminal {id} output observation ended: {error}");
        if let Ok(exit) = entry.wait_raw_exit().await {
            let _ = send.send((id, RawTermEvent::Exited(exit))).await;
        }
    }
}
