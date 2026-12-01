//! Project the original Flow's live output and committed conversation for ACP.

use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet, VecDeque},
    io,
    num::NonZeroUsize,
    path::PathBuf,
    sync::{Arc, OnceLock},
};

use atman_rt::{RunId, TurnLease};
use atman_runtime::{
    event::{AtmanUuid, Event},
    flow_runtime::{
        FlowWorker,
        live::{DraftHandoffPart, DraftObservation, DraftObservationReader, ObservedDraftPartBody},
    },
    flow_store::{
        FlowTransition,
        branches::ConversationView,
        completion::Completion,
        inbox::InputContent,
        planning::PlanningEdit,
        position::{FlowBatch, FlowPosition},
        publication::MessagePublication,
        trace::ExecutionEvent,
        view::FlowUpdate,
    },
    memory::plan::Plan,
    message::{Message, MessageOrigin, MessagePart, MessageRole},
    redact::Redactor,
    tools::final_answer::FINAL_ANSWER_TOOL,
};
use tokio::sync::watch;
use uuid::Uuid;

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
    Tool(ToolUpdate),
    Plan(ProjectedPlan),
    InputCommitted {
        ids: Vec<Uuid>,
        lease: TurnLease<AtmanUuid>,
    },
    Started(TurnLease<AtmanUuid>),
    Completed(Completion),
    ReplayComplete,
}

struct Replay {
    through: FlowPosition,
    history: Option<Arc<ConversationView>>,
    plans: Vec<ProjectedPlan>,
}

pub(super) struct Observation {
    worker: FlowWorker,
    commits: watch::Receiver<FlowPosition>,
    drafts: Option<DraftObservationReader>,
    cursor: Option<FlowPosition>,
    replay: Option<Replay>,
    pending: VecDeque<Update>,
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
        let (cursor, replay, initial_plans) = if replay {
            (
                None,
                Some(Replay {
                    through: view.status.cursor,
                    history: view.history,
                    plans,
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
            plans: Vec::new(),
            active: None,
            live_text: HashMap::new(),
            retired_text: HashSet::new(),
            tools: HashMap::new(),
            hidden_tools: HashSet::new(),
            redactor: worker.context().sink().redactor(),
        };
        observation.observe_plans(initial_plans);
        Ok(observation)
    }

    /// Cancel-safe. Acquiring an update does not wait for the transport to send it.
    pub(super) async fn next(&mut self) -> io::Result<Option<Update>> {
        loop {
            if let Some(update) = self.pending.pop_front() {
                return Ok(Some(update));
            }
            if let Some(replay) = &self.replay {
                if self.cursor.as_ref() == Some(&replay.through) {
                    let replay = self.replay.take().expect("current replay");
                    self.observe_plans(replay.plans);
                    self.tools.clear();
                    self.hidden_tools.clear();
                    self.pending.push_back(Update::ReplayComplete);
                    continue;
                }
                let target = replay.through.clone();
                self.read_through(&target, None).await?;
                continue;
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
            match &mut self.drafts {
                Some(reader) => tokio::select! {
                    result = self.commits.changed() => {
                        if result.is_err() { return Ok(None); }
                    }
                    changed = reader.changed() => {
                        if !changed { self.drafts = None; }
                    }
                },
                None => {
                    if self.commits.changed().await.is_err() {
                        return Ok(None);
                    }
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
        if self
            .replay
            .as_ref()
            .and_then(|replay| replay.history.as_ref())
            .is_some_and(|history| !history.contains(batch.receipt.sequence()))
        {
            return Ok(());
        }
        for (fact_index, fact) in batch.facts.iter().enumerate() {
            match fact {
                FlowUpdate::Activated { .. } if replaying => {
                    for (index, message) in fact.shared_messages().iter().enumerate() {
                        let id = format!(
                            "inherited:{}:{fact_index}:{index}",
                            batch.receipt.sequence()
                        );
                        self.replay_message(id, message);
                    }
                }
                FlowUpdate::InputCommitted(input) => {
                    if !replaying {
                        self.started(&input.lease);
                        self.pending.push_back(Update::InputCommitted {
                            ids: input.message_ids.clone(),
                            lease: input.lease.clone(),
                        });
                    }
                    let messages = match &input.content {
                        InputContent::Context { messages }
                        | InputContent::InvocationInput { messages, .. } => messages.as_slice(),
                        InputContent::WaitingContinuation { .. } => &[],
                    };
                    for (index, message) in messages.iter().enumerate() {
                        let id = if input.message_ids.len() == messages.len() {
                            input.message_ids[index].to_string()
                        } else {
                            format!("input:{}:{fact_index}:{index}", batch.receipt.sequence())
                        };
                        self.user_message(id, message);
                    }
                }
                FlowUpdate::Transition(FlowTransition::PhaseChanged { lease, .. })
                    if !replaying =>
                {
                    self.started(lease);
                }
                FlowUpdate::MessagePublished(publication) if publication.context_run.is_none() => {
                    if !replaying {
                        self.started(&publication.lease);
                    }
                    self.publication(publication, &batch.receipt, draft);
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
                        self.pending
                            .push_back(Update::Completed((**completion).clone()));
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

    fn started(&mut self, lease: &TurnLease<AtmanUuid>) {
        if self.active.as_ref() != Some(lease) {
            self.active = Some(lease.clone());
            self.pending.push_back(Update::Started(lease.clone()));
        }
    }

    fn observe_plans(&mut self, projected: Vec<ProjectedPlan>) {
        for plan in &projected {
            if !self.plans.contains(plan) {
                self.pending.push_back(Update::Plan(plan.clone()));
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
                let id = text_id(part.id.call, part.id.part);
                if self.retired_text.contains(&id) {
                    continue;
                }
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
                let text = value.text;
                let prior = self.live_text.get(&id).map_or("", String::as_str);
                if prior == text || (value.truncated && prior.starts_with(&text)) {
                    continue;
                }
                let (new, replace) = text_delta(prior, &text);
                self.pending.push_back(Update::Text {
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
    ) {
        let read_handoff = draft.and_then(|draft| {
            draft.handoffs.iter().find(|handoff| {
                &handoff.receipt == receipt
                    && handoff.publication == publication.id
                    && handoff.lease == publication.lease
                    && handoff.run == publication.run
            })
        });
        for (index, part) in publication.message.parts.iter().enumerate() {
            match part {
                MessagePart::Text { text }
                    if publication.message.role == MessageRole::Assistant =>
                {
                    self.publish_text(
                        publication.id,
                        index,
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
                        publication.id,
                        index,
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
        publication: Uuid,
        index: usize,
        handoff: Option<&DraftHandoffPart>,
        kind: TextKind,
        text: &str,
    ) {
        let id = handoff.map_or_else(
            || text_id(publication, index),
            |part| text_id(part.live.call, part.live.part),
        );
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
        if message.role != MessageRole::User
            || !matches!(
                message.origin,
                MessageOrigin::User | MessageOrigin::Interjection
            )
        {
            return;
        }
        let text = message
            .input_presentation()
            .map_or_else(|| visible_text(message), |input| input.model_text());
        if !text.is_empty() {
            self.pending.push_back(Update::User { id, text });
        }
    }

    fn emit_text(&mut self, id: String, kind: TextKind, mut text: &str, mut replace: bool) {
        while !text.is_empty() || replace {
            let prefix = bounded(text, UPDATE_TEXT);
            self.pending.push_back(Update::Text {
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
        self.pending.push_back(Update::Tool(update));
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

fn text_id(message: Uuid, part: usize) -> String {
    format!("{message}:{part}")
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

fn text_delta<'a>(prior: &str, current: &'a str) -> (&'a str, bool) {
    current
        .strip_prefix(prior)
        .map_or((current, true), |suffix| (suffix, false))
}

#[cfg(test)]
mod tests {
    use super::text_delta;

    #[test]
    fn snapshots_append_missing_text_and_do_not_repeat_committed_drafts() {
        assert_eq!(text_delta("有", "有答案"), ("答案", false));
        assert_eq!(text_delta("有答案", "有答案"), ("", false));
        assert_eq!(text_delta("有答案", "改了"), ("改了", true));
    }
}
