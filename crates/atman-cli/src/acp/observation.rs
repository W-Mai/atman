//! Project the original Flow's live output and committed conversation for ACP.

use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet, VecDeque},
    io,
    num::NonZeroUsize,
    path::PathBuf,
    sync::{Arc, OnceLock},
};

use atman_rt::{RunId, TurnLease, instance::TurnPhase};
use atman_runtime::{
    event::{AtmanUuid, Event},
    flow_runtime::{
        FlowWorker,
        catalog::{
            ConversationArtifactSources, ConversationImageRequest, ConversationImageResult,
            SessionCatalog,
        },
        live::{DraftHandoffPart, DraftObservation, DraftObservationReader, ObservedDraftPartBody},
    },
    flow_store::{
        FlowTransition,
        branches::{ConversationItemId, ConversationView},
        completion::Completion,
        inbox::{InboxChange, InputContent},
        planning::PlanningEdit,
        position::{FlowBatch, FlowPosition},
        publication::MessagePublication,
        source_capture::{ConversationCutoff, SourceSelection},
        trace::ExecutionEvent,
        view::FlowUpdate,
    },
    memory::plan::Plan,
    message::{Message, MessageOrigin, MessagePart, MessageRole},
    projection::flow::{AuthoredTurnInputs, FlowRecord, FlowRecordId, ImportedHistoryRecord},
    redact::Redactor,
    tools::final_answer::FINAL_ANSWER_TOOL,
};
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use tokio::sync::watch;
use uuid::Uuid;

use super::subagents::{SubagentControls, SubagentUpdate, Subagents};

const PAGE: usize = 8;
const UPDATE_TEXT: usize = 64 * 1024;
const PLAN_LIMIT: usize = 16;
const PLAN_STEP_LIMIT: usize = 64;
const PLAN_TEXT_LIMIT: usize = 512;
static BUILTIN_REDACTOR: OnceLock<Redactor> = OnceLock::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TextKind {
    Answer,
    Thought,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum ImageRole {
    User,
    Answer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ToolStatus {
    Pending,
    InProgress,
    Completed,
    Failed,
}

#[derive(Debug)]
pub(super) struct ToolDiff {
    pub path: PathBuf,
    pub old: Option<String>,
    pub new: String,
}

#[derive(Debug)]
pub(super) struct ToolUpdate {
    pub id: String,
    pub name: Option<String>,
    pub status: ToolStatus,
    pub input: Option<serde_json::Value>,
    pub output: Option<String>,
    pub diff: Option<ToolDiff>,
}

#[derive(Debug, PartialEq, Eq, Clone)]
pub(super) struct ProjectedPlan {
    pub id: String,
    pub title: String,
    pub steps: Vec<ProjectedPlanStep>,
    pub current: bool,
}

#[derive(Debug, PartialEq, Eq, Clone)]
pub(super) struct ProjectedPlanStep {
    pub text: String,
    pub done: bool,
}

impl ToolUpdate {
    fn new(id: String, status: ToolStatus) -> Self {
        Self {
            id,
            name: None,
            status,
            input: None,
            output: None,
            diff: None,
        }
    }
}

#[derive(Debug)]
pub(super) enum Update {
    User {
        id: String,
        text: String,
    },
    Text {
        id: String,
        kind: TextKind,
        text: String,
        replace: bool,
    },
    Audio {
        id: String,
        source: atman_runtime::audio::AudioSource,
    },
    Image {
        id: String,
        role: ImageRole,
        mime_type: String,
        data: String,
    },
    Subagent(SubagentUpdate),
    SubagentEvent {
        id: String,
        update: Box<Update>,
    },
    ForkCursor {
        anchor: String,
        cutoff: ConversationCutoff,
    },
    Tool(ToolUpdate),
    Plan(ProjectedPlan),
    InputCommitted {
        ids: Vec<Uuid>,
        lease: TurnLease<AtmanUuid>,
    },
    Started(TurnLease<AtmanUuid>),
    Phase {
        lease: TurnLease<AtmanUuid>,
        phase: TurnPhase,
    },
    Completed(Completion),
    ReplayComplete,
}

struct Replay {
    through: FlowPosition,
    history: Option<Arc<ConversationView>>,
    plans: Vec<ProjectedPlan>,
    active: Option<(TurnLease<AtmanUuid>, TurnPhase)>,
    imported: Option<std::vec::IntoIter<ImportedHistoryRecord>>,
}

struct HistoryImages {
    catalog: SessionCatalog,
    cache: Arc<ConversationArtifactSources>,
}

struct RetainedImage {
    id: String,
    role: ImageRole,
    item: ConversationItemId,
    part: u32,
}

enum PendingUpdate {
    Ready(Update),
    Image(RetainedImage),
}

pub(super) struct Observation {
    worker: FlowWorker,
    commits: watch::Receiver<FlowPosition>,
    drafts: Option<DraftObservationReader>,
    cursor: Option<FlowPosition>,
    replay: Option<Replay>,
    pending: VecDeque<PendingUpdate>,
    history_images: Option<HistoryImages>,
    subagents: Option<Subagents>,
    prefer_child: bool,
    authored_inputs: Option<AuthoredTurnInputs>,
    last_replayed_user: Option<String>,
    plans: Vec<ProjectedPlan>,
    active: Option<TurnLease<AtmanUuid>>,
    live_text: HashMap<String, String>,
    retired_text: HashSet<String>,
    tools: HashMap<String, ToolStatus>,
    hidden_tools: HashSet<String>,
    redactor: Option<Arc<Redactor>>,
}

impl Observation {
    /// Call before admitting a prompt. Replay ends at the captured branch boundary;
    /// later facts are delivered by subsequent calls to `next`.
    pub(super) async fn open(worker: &FlowWorker, replay: bool) -> io::Result<Self> {
        let mut commits = worker.subscribe_commits();
        commits.borrow_and_update();
        let drafts = worker.observe_workbench_drafts();
        let view = worker.view_snapshot().await?;
        let plans = project_plans(&view.planning.plans);
        let running = match view.status.execution.state() {
            atman_rt::InstanceState::Open(atman_rt::InstanceActivity::Active(active)) => {
                Some((active.lease.clone(), active.phase))
            }
            _ => None,
        };
        let mut authored = AuthoredTurnInputs::default();
        if !replay {
            for input in &view.pending_order {
                let envelope = &input.envelope;
                authored.accept(
                    envelope
                        .request
                        .is_editable_user_input()
                        .then_some(envelope.id),
                );
            }
        }
        let (cursor, replay, initial_plans) = if replay {
            (
                None,
                Some(Replay {
                    through: view.status.cursor,
                    history: view.history,
                    plans,
                    active: running.clone(),
                    imported: None,
                }),
                Vec::new(),
            )
        } else {
            (Some(view.status.cursor), None, plans)
        };
        let mut observation = Self {
            worker: worker.clone(),
            commits,
            drafts,
            cursor,
            replay,
            pending: VecDeque::new(),
            history_images: None,
            subagents: None,
            prefer_child: false,
            authored_inputs: Some(authored),
            last_replayed_user: None,
            plans: Vec::new(),
            active: None,
            live_text: HashMap::new(),
            retired_text: HashSet::new(),
            tools: HashMap::new(),
            hidden_tools: HashSet::new(),
            redactor: worker.context().sink().redactor(),
        };
        observation.observe_plans(initial_plans);
        if observation.replay.is_none() {
            observation.install_active(running);
        }
        Ok(observation)
    }

    pub(super) fn enable_history_images(&mut self, catalog: SessionCatalog) {
        self.history_images = Some(HistoryImages {
            catalog,
            cache: Arc::default(),
        });
    }

    pub(super) async fn enable_subagents(&mut self) -> io::Result<SubagentControls> {
        let (subagents, controls) = Subagents::start(&self.worker)?;
        self.subagents = Some(subagents);
        Ok(controls)
    }

    pub(super) fn disable_fork_cursors(&mut self) {
        self.authored_inputs = None;
    }

    async fn initialize_imported(&mut self) -> io::Result<()> {
        let records = match (
            &self.history_images,
            self.replay
                .as_ref()
                .and_then(|replay| replay.history.clone()),
        ) {
            (Some(history), Some(view)) => history
                .catalog
                .read_imported_history(view, |target| self.authorize_history(target))
                .await?
                .map_or_else(Vec::new, |history| history.records),
            _ => Vec::new(),
        };
        self.replay.as_mut().expect("current replay").imported = Some(records.into_iter());
        Ok(())
    }

    fn observe_imported(&mut self, record: ImportedHistoryRecord) {
        let position = record.position;
        let prefix = format!(
            "import:{}:{}",
            position.receipt.journal_id, position.ordinal
        );
        match record.record {
            FlowRecord::Input(input) => {
                for (index, message) in input.messages.iter().enumerate() {
                    let id = format!("{prefix}:{index}");
                    self.replay_message(id.clone(), message);
                    self.queue_images(
                        message,
                        ConversationItemId::imported(&position, index),
                        |_| id.clone(),
                    );
                }
            }
            FlowRecord::Publication(publication) if publication.context_run.is_none() => {
                let item = ConversationItemId::imported(&position, 0);
                self.publication(
                    &publication,
                    &FlowPosition::Durable(position.receipt),
                    None,
                    Some(&prefix),
                );
                self.queue_images(&publication.message, item, |part| {
                    format!("{prefix}:{part}")
                });
            }
            FlowRecord::Execution(event) => self.execution(&event),
            FlowRecord::Completion(_) => {
                self.tools.clear();
                self.hidden_tools.clear();
            }
            _ => {}
        }
    }

    /// Cancel-safe. Acquiring an update does not wait for the transport to send it.
    pub(super) async fn next(&mut self) -> io::Result<Option<Update>> {
        loop {
            match self.pending.front() {
                Some(PendingUpdate::Image(image)) => {
                    let result = self.read_history_image(image).await;
                    self.pending.pop_front();
                    if let Some(update) = result? {
                        if let Update::Image {
                            id,
                            role: ImageRole::User,
                            ..
                        } = &update
                        {
                            self.last_replayed_user = Some(id.clone());
                        }
                        return Ok(Some(update));
                    }
                    continue;
                }
                Some(PendingUpdate::Ready(_)) => {
                    let Some(PendingUpdate::Ready(update)) = self.pending.pop_front() else {
                        unreachable!()
                    };
                    if self.replay.is_some() {
                        match &update {
                            Update::User { id, .. } | Update::Audio { id, .. } => {
                                self.last_replayed_user = Some(id.clone())
                            }
                            Update::ForkCursor { anchor, .. }
                                if self.last_replayed_user.as_ref() != Some(anchor) =>
                            {
                                continue;
                            }
                            _ => {}
                        }
                    }
                    self.prefer_child = true;
                    return Ok(Some(update));
                }
                None => {}
            }
            if let Some(replay) = &self.replay {
                if replay.imported.is_none() {
                    self.initialize_imported().await?;
                }
                let replay = self.replay.as_mut().expect("current replay");
                if let Some(record) = replay.imported.as_mut().and_then(Iterator::next) {
                    self.observe_imported(record);
                    continue;
                }
                if self.cursor.as_ref() == Some(&replay.through) {
                    let replay = self.replay.take().expect("current replay");
                    self.last_replayed_user = None;
                    self.observe_plans(replay.plans);
                    self.tools.clear();
                    self.hidden_tools.clear();
                    self.emit(Update::ReplayComplete);
                    self.install_active(replay.active);
                    continue;
                }
                let target = replay.through.clone();
                self.read_through(&target, None).await?;
                continue;
            }

            if self.prefer_child
                && let Some(update) = self.subagents.as_mut().and_then(Subagents::try_next)
            {
                self.prefer_child = false;
                return Ok(Some(update));
            }

            let commit = self.commits.borrow_and_update().clone();
            let draft = self
                .drafts
                .as_mut()
                .and_then(DraftObservationReader::snapshot)
                .filter(|draft| {
                    self.cursor.as_ref().is_none_or(|cursor| {
                        cursor.same_history(&draft.after)
                            && cursor.sequence() <= draft.after.sequence()
                    })
                });
            let target = draft.as_ref().map_or(&commit, |draft| {
                if draft.after.same_history(&commit) && draft.after.sequence() > commit.sequence() {
                    &draft.after
                } else {
                    &commit
                }
            });
            if self.cursor.as_ref().is_none_or(|cursor| {
                !cursor.same_history(target) || cursor.sequence() < target.sequence()
            }) {
                self.read_through(target, draft.as_ref()).await?;
                continue;
            }
            if let Some(draft) = draft.filter(|draft| Some(&draft.after) == self.cursor.as_ref()) {
                self.observe_draft(draft);
                if !self.pending.is_empty() {
                    continue;
                }
            }
            if self.worker.is_stopped() {
                return Ok(None);
            }
            tokio::select! {
                result = self.commits.changed() => {
                    if result.is_err() { return Ok(None); }
                }
                changed = async {
                    match &mut self.drafts {
                        Some(reader) => reader.changed().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if !changed { self.drafts = None; }
                }
                child = async {
                    match &mut self.subagents {
                        Some(reader) => reader.next().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if let Some(child) = child {
                        self.prefer_child = false;
                        return Ok(Some(child));
                    }
                    self.subagents = None;
                }
            }
        }
    }

    async fn read_through(
        &mut self,
        target: &FlowPosition,
        draft: Option<&DraftObservation>,
    ) -> io::Result<()> {
        let sequence = self.cursor.as_ref().map_or(0, FlowPosition::sequence);
        if self
            .cursor
            .as_ref()
            .is_some_and(|cursor| !cursor.same_history(target))
        {
            return Err(io::Error::other("ACP observation changed Flow journal"));
        }
        let count = target.sequence().saturating_sub(sequence).min(PAGE as u64) as usize;
        let limit = NonZeroUsize::new(count)
            .ok_or_else(|| io::Error::other("ACP observation cannot advance its Flow cursor"))?;
        let page = self.worker.read_updates(self.cursor.clone(), limit).await?;
        if page.batches.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "incomplete Flow updates",
            ));
        }
        let plan_refresh = self.replay.is_none()
            && page
                .batches
                .iter()
                .flat_map(|batch| &batch.facts)
                .any(plan_changed);
        let mut plans = if plan_refresh {
            Some(project_plans(&self.worker.planning().await?.plans))
        } else {
            None
        };
        for batch in page.batches {
            if batch.facts.iter().any(plan_changed)
                && let Some(plans) = plans.take()
            {
                self.observe_plans(plans);
            }
            self.observe_batch(&batch, draft)?;
            self.cursor = Some(batch.receipt);
        }
        Ok(())
    }

    fn observe_batch(
        &mut self,
        batch: &FlowBatch<FlowUpdate>,
        draft: Option<&DraftObservation>,
    ) -> io::Result<()> {
        let replaying = self.replay.is_some();
        let visible = !self
            .replay
            .as_ref()
            .and_then(|replay| replay.history.as_ref())
            .is_some_and(|history| !history.contains(batch.receipt.sequence()));
        for (fact_index, fact) in batch.facts.iter().enumerate() {
            let authored = self.observe_authored_input(fact);
            if !visible {
                continue;
            }
            let record = FlowRecordId {
                commit: batch.receipt.sequence(),
                fact: fact_index,
                item: 0,
            };
            match fact {
                FlowUpdate::Activated { .. } if replaying => {
                    for (index, message) in fact.shared_messages().iter().enumerate() {
                        let id = format!(
                            "inherited:{}:{fact_index}:{index}",
                            batch.receipt.sequence()
                        );
                        self.replay_message(id.clone(), message);
                        self.queue_images(
                            message,
                            ConversationItemId {
                                record,
                                message: index,
                            },
                            |_| id.clone(),
                        );
                    }
                }
                FlowUpdate::InputCommitted(input) => {
                    if !replaying {
                        self.started(&input.lease);
                        self.emit(Update::InputCommitted {
                            ids: input.message_ids.clone(),
                            lease: input.lease.clone(),
                        });
                    }
                    let messages = match &input.content {
                        InputContent::Context { messages }
                        | InputContent::InvocationInput { messages, .. } => messages.as_slice(),
                        InputContent::WaitingContinuation { .. }
                        | InputContent::Redirect { .. } => &[],
                    };
                    for (index, message) in messages.iter().enumerate() {
                        let matched = (input.message_ids.len() == messages.len())
                            .then(|| input.message_ids[index]);
                        let id = matched.map_or_else(
                            || format!("input:{}:{fact_index}:{index}", batch.receipt.sequence()),
                            |id| id.to_string(),
                        );
                        self.user_message(id.clone(), message);
                        self.queue_images(
                            message,
                            ConversationItemId {
                                record,
                                message: index,
                            },
                            |_| id.clone(),
                        );
                        if let Some(input_id) = authored.filter(|authored| Some(*authored) == matched)
                            && let FlowPosition::Durable(receipt) = &batch.receipt
                            && is_user_message(message)
                            && message.parts.iter().any(|part| matches!(part, MessagePart::Image { .. }) || matches!(part, MessagePart::Text { text } if !text.is_empty()))
                        {
                            self.emit(Update::ForkCursor {
                                anchor: id,
                                cutoff: ConversationCutoff::BeforeUserTurn { lease: input.lease.clone(), input: input_id, receipt: receipt.clone() },
                            });
                        }
                    }
                }
                FlowUpdate::Transition(FlowTransition::PhaseChanged { lease, phase })
                    if !replaying =>
                {
                    self.started(lease);
                    self.emit(Update::Phase {
                        lease: lease.clone(),
                        phase: *phase,
                    });
                }
                FlowUpdate::MessagePublished(publication) if publication.context_run.is_none() => {
                    if !replaying {
                        self.started(&publication.lease);
                    }
                    self.publication(publication, &batch.receipt, draft, None);
                    self.queue_images(
                        &publication.message,
                        ConversationItemId { record, message: 0 },
                        |part| text_id(publication.id, part),
                    );
                }
                FlowUpdate::ExecutionEvents(events) => {
                    for event in events {
                        self.execution(event);
                    }
                }
                FlowUpdate::TurnCompleted(completion) => {
                    self.live_text.clear();
                    self.retired_text.clear();
                    self.tools.clear();
                    self.hidden_tools.clear();
                    self.active = None;
                    if !replaying {
                        self.emit(Update::Completed((**completion).clone()));
                    }
                }
                FlowUpdate::HistoryHeadChanged(_) if !replaying => {
                    return Err(io::Error::other(
                        "Flow history changed during ACP observation",
                    ));
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn install_active(&mut self, active: Option<(TurnLease<AtmanUuid>, TurnPhase)>) {
        if let Some((lease, phase)) = active {
            self.started(&lease);
            if phase != TurnPhase::Running {
                self.emit(Update::Phase { lease, phase });
            }
        }
    }

    fn started(&mut self, lease: &TurnLease<AtmanUuid>) {
        if self.active.as_ref() != Some(lease) {
            self.active = Some(lease.clone());
            self.emit(Update::Started(lease.clone()));
        }
    }

    fn observe_authored_input(&mut self, fact: &FlowUpdate) -> Option<Uuid> {
        let authored = self.authored_inputs.as_mut()?;
        match fact {
            FlowUpdate::Activated { input, .. } => {
                authored.accept(input.as_deref().and_then(|input| input.editable_user_id()));
            }
            FlowUpdate::InputAccepted(input) => authored.accept(input.editable_user_id()),
            FlowUpdate::InboxEdited(edit) if matches!(&edit.change, InboxChange::Cancel) => {
                authored.cancel(edit.message);
            }
            FlowUpdate::InputCommitted(input) => return authored.commit(input),
            _ => {}
        }
        None
    }

    fn observe_plans(&mut self, projected: Vec<ProjectedPlan>) {
        for plan in &projected {
            if !self.plans.contains(plan) {
                self.emit(Update::Plan(plan.clone()));
            }
        }
        self.plans = projected;
    }

    fn observe_draft(&mut self, draft: DraftObservation) {
        if let Some(lease) = &draft.active {
            self.started(lease);
        }
        for call in draft.calls.into_iter().chain(draft.final_answer) {
            for part in call.parts {
                let (kind, value) = match part.body {
                    ObservedDraftPartBody::Thinking(value) => (TextKind::Thought, value),
                    ObservedDraftPartBody::Text(value)
                    | ObservedDraftPartBody::FinalAnswer(value) => (TextKind::Answer, value),
                    ObservedDraftPartBody::Tool { call_id, name, .. } => {
                        if !call_id.text.is_empty() && !call_id.truncated {
                            let id = tool_id(&call.run, &call_id.text);
                            if !self.tools.contains_key(&id) {
                                let mut update = ToolUpdate::new(id, ToolStatus::Pending);
                                update.name = Some(name.text);
                                self.tool(update);
                            }
                        }
                        continue;
                    }
                };
                let stream = part.provider.unwrap_or(part.id);
                let id = live_text_id(stream.call, stream.part, kind);
                if self.retired_text.contains(&id) {
                    continue;
                }
                let text = value.text;
                let prior = self.live_text.get(&id).map_or("", String::as_str);
                let Some((new, replace)) = draft_delta(prior, &text) else {
                    continue;
                };
                self.emit(Update::Text {
                    id: id.clone(),
                    kind,
                    text: new.to_owned(),
                    replace,
                });
                self.live_text.insert(id, text);
            }
        }
    }

    fn publication(
        &mut self,
        publication: &MessagePublication,
        receipt: &FlowPosition,
        draft: Option<&DraftObservation>,
        prefix: Option<&str>,
    ) {
        let read_handoff = draft.and_then(|draft| {
            draft.handoffs.iter().find(|handoff| {
                &handoff.receipt == receipt
                    && handoff.publication == publication.id
                    && handoff.lease == publication.lease
                    && handoff.run == publication.run
            })
        });
        let display_id = |index| {
            prefix.map_or_else(
                || text_id(publication.id, index),
                |prefix| format!("{prefix}:{index}"),
            )
        };
        for (index, part) in publication.message.parts.iter().enumerate() {
            match part {
                MessagePart::Text { text }
                    if publication.message.role == MessageRole::Assistant =>
                {
                    self.publish_text(
                        display_id(index),
                        read_handoff.as_ref().and_then(|handoff| {
                            handoff
                                .parts
                                .iter()
                                .find(|part| part.published_parts.as_slice() == [index])
                        }),
                        TextKind::Answer,
                        text,
                    );
                }
                MessagePart::Thinking { thinking, .. }
                    if publication.message.role == MessageRole::Assistant =>
                {
                    self.publish_text(
                        display_id(index),
                        read_handoff.as_ref().and_then(|handoff| {
                            handoff
                                .parts
                                .iter()
                                .find(|part| part.published_parts.as_slice() == [index])
                        }),
                        TextKind::Thought,
                        thinking,
                    );
                }
                MessagePart::ToolUse {
                    id, name, input, ..
                } if publication.message.role == MessageRole::Assistant => {
                    let mut update =
                        ToolUpdate::new(tool_id(&publication.run, id), ToolStatus::Pending);
                    update.name = Some(name.clone());
                    let mut input = input.clone();
                    self.redactor().redact_json(&mut input);
                    update.input = Some(input);
                    self.tool(update);
                }
                MessagePart::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                } if publication.message.role == MessageRole::Tool => {
                    let status = if *is_error {
                        ToolStatus::Failed
                    } else {
                        ToolStatus::Completed
                    };
                    let mut update =
                        ToolUpdate::new(tool_id(&publication.run, tool_use_id), status);
                    update.output = Some(self.redacted(content));
                    self.tool(update);
                }
                _ => {}
            }
        }
    }

    fn publish_text(
        &mut self,
        id: String,
        handoff: Option<&DraftHandoffPart>,
        kind: TextKind,
        text: &str,
    ) {
        let id = handoff.map_or(id, |part| {
            let stream = part.provider.as_ref().unwrap_or(&part.live);
            live_text_id(stream.call, stream.part, kind)
        });
        self.retired_text.insert(id.clone());
        let prior = self.live_text.remove(&id).unwrap_or_default();
        let (text, replace) = text_delta(&prior, text);
        self.emit_text(id, kind, text, replace);
    }

    fn replay_message(&mut self, id: String, message: &Message) {
        match message.role {
            MessageRole::User => self.user_message(id, message),
            MessageRole::Assistant => {
                self.emit_text(id, TextKind::Answer, &visible_text(message), false)
            }
            _ => {}
        }
    }

    fn user_message(&mut self, id: String, message: &Message) {
        if !is_user_message(message) {
            return;
        }
        let text = message
            .input_presentation()
            .map_or_else(|| visible_text(message), |input| input.model_text());
        if !text.is_empty() {
            self.emit(Update::User {
                id: id.clone(),
                text,
            });
        }
        if self.replay.is_some() {
            for part in &message.parts {
                if let MessagePart::Audio { source } = part {
                    self.emit(Update::Audio {
                        id: id.clone(),
                        source: source.clone(),
                    });
                }
            }
        }
    }

    fn queue_images(
        &mut self,
        message: &Message,
        item: ConversationItemId,
        id: impl Fn(usize) -> String,
    ) {
        if self.history_images.is_none()
            || self
                .replay
                .as_ref()
                .and_then(|replay| replay.history.as_ref())
                .is_none()
        {
            return;
        }
        let role = match message.role {
            MessageRole::Assistant => ImageRole::Answer,
            MessageRole::User if is_user_message(message) => ImageRole::User,
            _ => return,
        };
        for (index, part) in message.parts.iter().enumerate() {
            if matches!(part, MessagePart::Image { .. })
                && let Ok(part) = u32::try_from(index)
            {
                self.pending.push_back(PendingUpdate::Image(RetainedImage {
                    id: id(index),
                    role,
                    item,
                    part,
                }));
            }
        }
    }

    async fn read_history_image(&self, image: &RetainedImage) -> io::Result<Option<Update>> {
        let (Some(images), Some(view)) = (
            &self.history_images,
            self.replay
                .as_ref()
                .and_then(|replay| replay.history.as_ref()),
        ) else {
            return Ok(None);
        };
        let request = ConversationImageRequest {
            source: SourceSelection {
                flow: view.flow().clone(),
                branch: view.head().branch,
                cursor: view.through().require_durable()?.clone(),
            },
            head: view.head().clone(),
            item: image.item,
            part: image.part,
        };
        let result = images
            .catalog
            .read_conversation_image(request, images.cache.clone(), |target| {
                self.authorize_history(target)
            })
            .await?;
        match result {
            ConversationImageResult::Ready { media_type, bytes } => Ok(Some(Update::Image {
                id: image.id.clone(),
                role: image.role,
                mime_type: media_type,
                data: BASE64.encode(bytes),
            })),
            ConversationImageResult::SourceChanged => Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "ACP image replay source changed",
            )),
            _ => Ok(None),
        }
    }

    fn authorize_history(&self, target: &atman_runtime::flow_store::FlowRef) -> io::Result<()> {
        if target == self.worker.address() && !self.worker.is_stopped() {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "ACP replay owner changed",
            ))
        }
    }

    fn emit(&mut self, update: Update) {
        self.pending.push_back(PendingUpdate::Ready(update));
    }

    fn emit_text(&mut self, id: String, kind: TextKind, mut text: &str, mut replace: bool) {
        while !text.is_empty() || replace {
            let prefix = bounded(text, UPDATE_TEXT);
            self.emit(Update::Text {
                id: id.clone(),
                kind,
                text: prefix.to_owned(),
                replace,
            });
            text = &text[prefix.len()..];
            replace = false;
        }
    }

    fn execution(&mut self, record: &ExecutionEvent) {
        let update = match &record.event {
            Event::ToolNode {
                run_id,
                tool_use_id,
                tool_name,
                ..
            }
            | Event::ToolPendingApproval {
                run_id,
                tool_use_id,
                tool_name,
                ..
            } => {
                let mut update = ToolUpdate::new(tool_id(run_id, tool_use_id), ToolStatus::Pending);
                update.name = Some(tool_name.clone());
                update
            }
            Event::ToolApproved {
                run_id,
                tool_use_id,
                ..
            } => ToolUpdate::new(tool_id(run_id, tool_use_id), ToolStatus::InProgress),
            Event::ToolDenied {
                run_id,
                tool_use_id,
                reason,
            } => {
                let mut update = ToolUpdate::new(tool_id(run_id, tool_use_id), ToolStatus::Failed);
                update.output = Some(self.redacted(reason));
                update
            }
            Event::DiffPreview {
                flow_run_id: Some(run),
                tool_use_id: Some(call),
                title,
                old_content,
                new_content,
                unified_diff,
                ..
            } => {
                let id = tool_id(run, call);
                let status = self
                    .tools
                    .get(&id)
                    .copied()
                    .unwrap_or(ToolStatus::InProgress);
                let mut update = ToolUpdate::new(id, status);
                let path = PathBuf::from(title);
                if let Some(new) = new_content.as_ref().filter(|new| new.len() <= UPDATE_TEXT)
                    && old_content
                        .as_ref()
                        .is_none_or(|old| old.len() <= UPDATE_TEXT)
                    && path.is_absolute()
                {
                    update.diff = Some(ToolDiff {
                        path,
                        old: old_content.as_ref().map(|old| self.redacted(old)),
                        new: self.redacted(new),
                    });
                } else if let Some(patch) = unified_diff {
                    update.output = Some(self.redacted(patch));
                } else {
                    return;
                }
                update
            }
            _ => return,
        };
        self.tool(update);
    }

    fn tool(&mut self, mut update: ToolUpdate) {
        if update.name.as_deref() == Some(FINAL_ANSWER_TOOL) {
            self.hidden_tools.insert(update.id);
            return;
        }
        if self.hidden_tools.contains(&update.id) {
            return;
        }
        if let Some(&status) = self.tools.get(&update.id) {
            if matches!(status, ToolStatus::Completed | ToolStatus::Failed)
                || (status == ToolStatus::InProgress && update.status == ToolStatus::Pending)
            {
                update.status = status;
            }
            if status == update.status
                && update.name.is_none()
                && update.input.is_none()
                && update.output.is_none()
                && update.diff.is_none()
            {
                return;
            }
        }
        self.tools.insert(update.id.clone(), update.status);
        self.emit(Update::Tool(update));
    }

    fn redactor(&self) -> &Redactor {
        self.redactor
            .as_deref()
            .unwrap_or_else(|| BUILTIN_REDACTOR.get_or_init(Redactor::builtin))
    }

    fn redacted(&self, text: &str) -> String {
        let (text, _) = self.redactor().redact(text);
        bounded(&text, UPDATE_TEXT).to_owned()
    }
}

// A retry can switch from reasoning to an answer at the same part index.
fn live_text_id(call: Uuid, part: usize, kind: TextKind) -> String {
    match kind {
        TextKind::Answer => text_id(call, part),
        TextKind::Thought => format!("{call}:{part}:thought"),
    }
}

fn text_id(message: Uuid, part: usize) -> String {
    format!("{message}:{part}")
}

fn is_user_message(message: &Message) -> bool {
    message.role == MessageRole::User
        && matches!(
            message.origin,
            MessageOrigin::User | MessageOrigin::Interjection
        )
}

fn plan_changed(fact: &FlowUpdate) -> bool {
    matches!(fact, FlowUpdate::PlanningUpdated(update) if matches!(&update.request.edit,
        PlanningEdit::WritePlan { .. } | PlanningEdit::TickPlan { .. }))
}

fn project_plans(plans: &[Plan]) -> Vec<ProjectedPlan> {
    let mut newest = plans.iter().enumerate().collect::<Vec<_>>();
    newest.sort_unstable_by_key(|(index, plan)| Reverse((plan.updated_at, *index)));
    newest.truncate(PLAN_LIMIT);
    newest
        .into_iter()
        .enumerate()
        .rev()
        .map(|(rank, (_, plan))| ProjectedPlan {
            id: format!("atman-plan-{}", blake3::hash(plan.id.as_bytes())),
            title: bounded(&plan.title, PLAN_TEXT_LIMIT).to_owned(),
            steps: plan
                .steps
                .iter()
                .take(PLAN_STEP_LIMIT)
                .map(|step| ProjectedPlanStep {
                    text: bounded(&step.text, PLAN_TEXT_LIMIT).to_owned(),
                    done: step.done,
                })
                .collect(),
            current: rank == 0,
        })
        .collect()
}

fn visible_text(message: &Message) -> String {
    message
        .parts
        .iter()
        .filter_map(|part| match part {
            MessagePart::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<String>()
}

pub(super) fn tool_id(run: &RunId<AtmanUuid>, id: &str) -> String {
    format!("{run}:{id}")
}

fn bounded(text: &str, max: usize) -> &str {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

// A retry can replay a shorter prefix across several snapshots. Only a
// publication is authoritative enough to replace a draft with a shorter answer.
fn draft_delta<'a>(prior: &str, current: &'a str) -> Option<(&'a str, bool)> {
    (!prior.starts_with(current)).then(|| text_delta(prior, current))
}

fn text_delta<'a>(prior: &str, current: &'a str) -> (&'a str, bool) {
    current
        .strip_prefix(prior)
        .map_or((current, true), |suffix| (suffix, false))
}

#[cfg(test)]
mod tests {
    use super::{draft_delta, text_delta};

    #[test]
    fn retry_catches_up_before_appending_and_preserves_authoritative_corrections() {
        let prior = "已有回复";
        for prefix in ["", "已", "已有", prior] {
            assert_eq!(draft_delta(prior, prefix), None);
        }
        assert_eq!(draft_delta(prior, "已有回复。"), Some(("。", false)));
        assert_eq!(draft_delta(prior, "已有更改"), Some(("已有更改", true)));
        assert_eq!(text_delta(prior, "已有"), ("已有", true));
    }

    #[test]
    fn snapshots_append_missing_text_and_do_not_repeat_committed_drafts() {
        assert_eq!(text_delta("有", "有答案"), ("答案", false));
        assert_eq!(text_delta("有答案", "有答案"), ("", false));
        assert_eq!(text_delta("有答案", "改了"), ("改了", true));
    }
}
