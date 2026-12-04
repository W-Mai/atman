//! Version-isolated session containers and persistent flow instances.
//!
//! Host-only storage: authorization and scheduling happen before commands reach this module. Each flow has one authoritative journal. Metadata files are disposable projections and never override facts. Blocking calls belong on storage workers.

pub mod access;
pub mod activity;
pub mod branches;
pub mod completion;
pub mod context;
pub mod continuation;
pub mod control;
pub mod conversation;
mod deletion;
mod delivery_tombstone;
pub mod execution;
mod form_receipt;
pub mod goal;
mod handoff;
pub mod history;
mod history_assets;
pub mod history_operation;
mod images;
pub mod inbox;
pub mod inbox_view;
mod input;
pub mod input_observation;
pub mod launch;
mod legacy_removal;
pub mod local_operator;
pub mod migration;
pub mod name;
pub mod notification;
pub mod outbox;
pub mod planning;
pub mod position;
pub mod process_watch;
pub mod profile;
pub mod publication;
pub mod relation;
mod replay;
pub mod retention;
pub mod source_capture;
pub mod subscription;
pub mod task_scope;
pub mod timer;
pub mod trace;
pub mod transient;
pub mod view;
pub mod waiter;
pub mod watch_edit;
pub mod watch_view;
pub mod workspace;

pub(crate) use deletion::ProjectDeletion;
pub use deletion::SessionRemoval;
pub use legacy_removal::LegacySessionRemoval;

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use atman_rt::{
    FlowInstance, InstanceActivity, InstanceState, Interruption, RunId, TurnId, TurnLease,
    TurnOutcome, TurnPhase,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::event::AtmanUuid;
use crate::event_log::journal::{
    CommitReceipt, Journal, RecoveredTail, private_file_options, sync_parent,
};
use crate::source_program::RevisionBundle;
use crate::user_input::preference_authority::{
    BoundPreferenceEdit, PreferenceIntent, PreferenceOutcome, PreferenceRejection,
};
use inbox::{
    Acceptance, AcceptedEnvelope, CommittedInput, DeliveryRequest, Inbox, InboxSummary,
    InputContent, InputEnvelope,
};
use position::{FlowBatch, FlowPage, FlowPosition};

pub type FlowInstanceId = atman_rt::FlowInstanceId<AtmanUuid>;
pub type FlowRef = atman_rt::FlowRef<AtmanUuid>;

const NAMESPACE: &str = "runtime-v1";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SessionDescriptor {
    pub id: Uuid,
    // A projectless session is explicit; a missing binding is not an implicit default.
    #[serde(deserialize_with = "Option::deserialize")]
    pub project: Option<crate::storage::ProjectContext>,
    pub configuration: SessionConfiguration,
    pub title: String,
}

/// Configuration is an explicit session binding, not a fallback inferred from the current process.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", content = "source", rename_all = "snake_case")]
pub enum SessionConfiguration {
    #[default]
    HostProvided,
    Atman(crate::config_hub::ConfigSource),
}

impl SessionDescriptor {
    /// Resolve recorded source namespaces without reading configuration or source files.
    pub fn source_roots(&self) -> crate::source_program::SourceRoots {
        self.source_roots_for(self.project.as_ref())
    }

    /// Resolve namespaces for an instance's captured project binding.
    pub fn source_roots_for(
        &self,
        project: Option<&crate::storage::ProjectContext>,
    ) -> crate::source_program::SourceRoots {
        crate::source_program::SourceRoots {
            project_root: project.map(|project| project.root().to_path_buf()),
            config_dir: match &self.configuration {
                SessionConfiguration::Atman(source) => Some(source.config_dir().to_path_buf()),
                SessionConfiguration::HostProvided => None,
            },
        }
    }

    fn validate(&self) -> io::Result<()> {
        if let Some(project) = &self.project {
            project.validate().map_err(invalid)?;
        }
        if let SessionConfiguration::Atman(source) = &self.configuration {
            source.validate().map_err(invalid)?;
        }
        Ok(())
    }
}

/// Recorded source closure; reading history never requires the original project directory.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EntrySnapshot {
    pub name: String,
    pub path: PathBuf,
    pub bundle: RevisionBundle,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum FlowContent {
    Entry(EntrySnapshot),
    History(history::LegacyArchive),
}

impl From<EntrySnapshot> for FlowContent {
    fn from(entry: EntrySnapshot) -> Self {
        Self::Entry(entry)
    }
}

impl FlowContent {
    pub fn title(&self) -> &str {
        match self {
            Self::Entry(entry) => &entry.name,
            Self::History(history) => history.title(),
        }
    }

    fn initial_state(&self, address: FlowRef) -> io::Result<FlowInstance<AtmanUuid>> {
        let mut state = FlowInstance::prepared(address);
        if let Self::History(history) = self {
            history.validate()?;
            state.begin_close().map_err(invalid)?;
            state.finish_close().map_err(invalid)?;
        }
        Ok(state)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct FlowDescriptor {
    pub address: FlowRef,
    pub creation_request: Uuid,
    pub content: FlowContent,
    /// Audit provenance only; this does not confer control or propagate cancellation.
    pub created_by: Option<FlowRef>,
}

impl FlowDescriptor {
    pub fn entry(&self) -> io::Result<&EntrySnapshot> {
        match &self.content {
            FlowContent::Entry(entry) => Ok(entry),
            FlowContent::History(_) => Err(invalid("history-only flow has no executable entry")),
        }
    }

    pub fn entry_mut(&mut self) -> io::Result<&mut EntrySnapshot> {
        match &mut self.content {
            FlowContent::Entry(entry) => Ok(entry),
            FlowContent::History(_) => Err(invalid("history-only flow has no executable entry")),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum FlowTransition {
    Activated,
    TurnStarted {
        turn: TurnId<AtmanUuid>,
        run: RunId<AtmanUuid>,
    },
    PhaseChanged {
        lease: TurnLease<AtmanUuid>,
        phase: TurnPhase,
    },
    ExecutionPaused {
        key: AtmanUuid,
    },
    ExecutionResumed {
        key: AtmanUuid,
    },
    InterruptionRecovered,
    TurnFinished {
        lease: TurnLease<AtmanUuid>,
        outcome: TurnOutcome,
    },
    CloseRequested,
    Closed,
}

impl FlowTransition {
    fn apply(&mut self, state: &mut FlowInstance<AtmanUuid>) -> io::Result<()> {
        let result = match self {
            Self::Activated => state.activate(),
            Self::TurnStarted { turn, run } => {
                state.begin_turn(turn.clone(), run.clone()).map(|_| ())
            }
            Self::PhaseChanged { lease, phase } => state.set_phase(lease, *phase),
            Self::ExecutionPaused { key } => state.pause(*key),
            Self::ExecutionResumed { key } => state.resume(key),
            Self::InterruptionRecovered => state.recover_interrupted(),
            Self::TurnFinished { lease, outcome } => state
                .finish_turn(lease, *outcome)
                .map(|actual| *outcome = actual),
            Self::CloseRequested => state.begin_close(),
            Self::Closed => state.finish_close(),
        };
        result.map_err(invalid)
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
enum FlowFact {
    ImagesRetained(Vec<images::RetainedImage>),
    LegacyRecords(Vec<history::LegacyHistoryRecord>),
    ExecutionEvents(Vec<trace::ExecutionEvent>),
    Created(Box<FlowDescriptor>),
    Activated(Box<launch::Activation>),
    WorkspaceRequested(Box<workspace::WorkspaceRequest>),
    Transition(FlowTransition),
    Controlled(Box<control::ControlUpdate>),
    TurnCompleted(Box<completion::Completion>),
    EnvelopeAccepted(Box<AcceptedEnvelope>),
    InboxEdited(Box<inbox::InboxEditRequest>),
    InboxRepairCancelled(Box<inbox::InboxRepairCancellation>),
    InputCommitted(Box<CommittedInput>),
    ReplyWaiterRegistered(Box<waiter::ReplyWaiter>),
    ReplyWaiterCancelled {
        lease: TurnLease<AtmanUuid>,
        correlation: Uuid,
    },
    SendQueued(Box<outbox::SendIntent>),
    MessagePublished(Box<publication::MessagePublication>),
    ContextCheckpoint(Box<context::ContextCheckpoint>),
    HistoryHeadChanged(Box<branches::HistoryHeadChange>),
    HistoryOperation(Box<history_operation::HistoryOperationEvent>),
    GoalUpdated(Box<goal::GoalUpdate>),
    PlanningUpdated(Box<planning::PlanningUpdate>),
    NameUpdated(Box<name::NameUpdate>),
    FlowSubscribed(Box<subscription::SubscriptionRecord>),
    FlowUnsubscribed(Uuid),
    EventsObserved(Box<subscription::Observation>),
    FlowWatchesExpired(Box<subscription::FlowWatchExpiry>),
    ProcessWatchRegistered(Box<process_watch::ProcessWatchRecord>),
    ProcessWatchCancelled(Uuid),
    WatcherReplaced(Box<watch_edit::WatcherReplacement>),
    ProcessObserved(Box<process_watch::ProcessObservation>),
    ProcessWatchesExpired(Box<process_watch::ProcessWatchExpiry>),
    TimerScheduled(Box<timer::TimerRecord>),
    TimerCancelled(timer::TimerCancellation),
    TimersFired(Box<timer::TimerDelivery>),
    TaskScopeCreated(Box<task_scope::TaskScopeCreated>),
    TaskScopeCancelled(Uuid),
    TaskScopeBound(task_scope::TaskScopeRef),
    InputScopeInvalidated(Box<inbox::InputScopeInvalidation>),
    DeliveryConfirmed {
        request_id: Uuid,
        delivery: outbox::DeliveryReceipt,
    },
    DeliveryFailed {
        request_id: Uuid,
        failure: outbox::DeliveryFailure,
    },
}

/// All mutation paths share the content boundary, including input commit closures.
struct FlowJournal {
    backend: FlowJournalBackend,
    history_only: bool,
    activity: Option<activity::RecordedActivity>,
}

enum FlowJournalBackend {
    Durable {
        journal: Journal,
        directory: PathBuf,
    },
    Transient(transient::MemoryJournal),
}

impl FlowJournal {
    fn validate(history_only: bool, facts: &[FlowFact]) -> io::Result<()> {
        let (facts, _) = images::split(facts)?;
        FlowFact::validate_batch(facts)?;
        if history_only {
            if !matches!(facts, [FlowFact::LegacyRecords(_)]) {
                return Err(invalid("history-only flow rejects execution facts"));
            }
        } else if facts
            .iter()
            .any(|fact| matches!(fact, FlowFact::LegacyRecords(_)))
        {
            return Err(invalid("executable flow rejects legacy history batches"));
        }
        Ok(())
    }

    fn commit(&mut self, facts: &[FlowFact]) -> io::Result<FlowPosition> {
        Self::validate(self.history_only, facts)?;
        let mut retained = facts.to_vec();
        let receipt = match &mut self.backend {
            FlowJournalBackend::Durable { journal, directory } => {
                for fact in &mut retained {
                    fact.visit_positions(&mut |position| position.require_durable().map(|_| ()))?;
                }
                let retained = images::retain(directory, retained)?;
                journal.commit(&retained)?.into()
            }
            FlowJournalBackend::Transient(journal) => {
                for fact in &mut retained {
                    fact.validate_transient()?;
                    fact.visit_positions(&mut |position| journal.validate_reference(position))?;
                }
                images::validate_transient(&mut retained)?;
                journal.commit(&retained)?
            }
        };
        activity::observe(&mut self.activity, &receipt, facts);
        Ok(receipt)
    }

    fn read_after(
        &mut self,
        after: Option<&FlowPosition>,
        limit: std::num::NonZeroUsize,
    ) -> io::Result<FlowPage<FlowFact>> {
        match &mut self.backend {
            FlowJournalBackend::Durable { journal, directory } => {
                let after = after.map(FlowPosition::require_durable).transpose()?;
                let mut page: FlowPage<FlowFact> =
                    journal.read_after::<FlowFact>(after, limit)?.into();
                for batch in &mut page.batches {
                    batch.facts = images::resolve(directory, &batch.facts)?;
                }
                Ok(page)
            }
            FlowJournalBackend::Transient(journal) => journal.read_after(after, limit),
        }
    }

    fn read_owned(&mut self, receipt: &FlowPosition) -> io::Result<FlowBatch<FlowFact>> {
        let batch = self.read_unresolved(receipt)?;
        match &self.backend {
            FlowJournalBackend::Durable { directory, .. } => {
                images::resolve_batch(directory, batch)
            }
            FlowJournalBackend::Transient(_) => Ok(batch),
        }
    }

    fn read_unresolved(&mut self, receipt: &FlowPosition) -> io::Result<FlowBatch<FlowFact>> {
        match &mut self.backend {
            FlowJournalBackend::Durable { journal, .. } => journal
                .read_batch(receipt.require_durable()?)
                .map(Into::into),
            FlowJournalBackend::Transient(journal) => journal.read(receipt),
        }
    }

    fn previous_durable_receipt(
        &self,
        receipt: &CommitReceipt,
    ) -> io::Result<Option<CommitReceipt>> {
        match &self.backend {
            FlowJournalBackend::Durable { journal, .. } => journal.previous_receipt(receipt),
            FlowJournalBackend::Transient(_) => {
                Err(invalid("transient history has no durable predecessor"))
            }
        }
    }

    fn capture_durable_batches(
        &self,
        through: &CommitReceipt,
        receipts: &[CommitReceipt],
        max_bytes: usize,
    ) -> io::Result<crate::event_log::journal::CapturedJournal> {
        match &self.backend {
            FlowJournalBackend::Durable { journal, .. } => {
                journal.capture_batches(through, receipts, max_bytes)
            }
            FlowJournalBackend::Transient(_) => {
                Err(invalid("transient history has no durable capture handle"))
            }
        }
    }

    fn capture_durable_prefix(
        &self,
        through: &CommitReceipt,
        max_batches: usize,
        max_bytes: usize,
    ) -> io::Result<crate::event_log::journal::CapturedJournal> {
        match &self.backend {
            FlowJournalBackend::Durable { journal, .. } => {
                journal.capture_prefix(through, max_batches, max_bytes)
            }
            FlowJournalBackend::Transient(_) => {
                Err(invalid("transient history has no durable capture handle"))
            }
        }
    }
}

impl FlowFact {
    fn validate_transient(&self) -> io::Result<()> {
        let unsupported = match self {
            Self::WorkspaceRequested(_)
            | Self::SendQueued(_)
            | Self::DeliveryConfirmed { .. }
            | Self::DeliveryFailed { .. }
            | Self::FlowSubscribed(_)
            | Self::FlowUnsubscribed(_)
            | Self::EventsObserved(_)
            | Self::FlowWatchesExpired(_)
            | Self::ProcessWatchRegistered(_)
            | Self::ProcessWatchCancelled(_)
            | Self::ProcessObserved(_)
            | Self::ProcessWatchesExpired(_)
            | Self::TaskScopeCreated(_)
            | Self::TaskScopeCancelled(_)
            | Self::TaskScopeBound(_)
            | Self::InputScopeInvalidated(_) => true,
            Self::WatcherReplaced(_) => true,
            Self::HistoryHeadChanged(_) | Self::HistoryOperation(_) => true,
            Self::Activated(activation) => {
                let input = &activation.input;
                input.scope.is_some()
                    || input.workspace.is_some()
                    || input.result_route.is_some()
                    || input.continued_from.is_some()
                    || !input.inherited_outputs.is_empty()
                    || matches!(input.request.sender, inbox::SenderIdentity::Flow(_))
            }
            Self::EnvelopeAccepted(envelope) => {
                envelope.request.scope.is_some()
                    || envelope.request.cause.is_some()
                    || matches!(envelope.request.sender, inbox::SenderIdentity::Flow(_))
            }
            Self::InboxRepairCancelled(_) => true,
            Self::ReplyWaiterRegistered(waiter) => {
                matches!(waiter.sender, inbox::SenderIdentity::Flow(_))
            }
            _ => false,
        };
        if unsupported {
            Err(invalid(
                "transient history cannot own a persistent cross-owner dependency",
            ))
        } else {
            Ok(())
        }
    }

    fn terminal_reservation(&self) -> Option<u8> {
        match self {
            Self::TurnCompleted(completion) => match completion.result {
                completion::InvocationResult::Failed(_)
                | completion::InvocationResult::Unobserved(_) => Some(1),
                completion::InvocationResult::Returned(_) => None,
            },
            Self::Transition(FlowTransition::TurnFinished { .. }) => Some(1),
            Self::Controlled(update) => match update.request.action {
                control::ControlAction::CancelTurn => Some(2),
                control::ControlAction::Close => Some(4),
                _ => None,
            },
            Self::Transition(FlowTransition::PhaseChanged { phase, .. }) => match phase {
                TurnPhase::Cancelling => Some(2),
                TurnPhase::Finishing => Some(8),
                _ => None,
            },
            Self::Transition(FlowTransition::CloseRequested) => Some(4),
            Self::Transition(FlowTransition::Closed) => Some(16),
            Self::Transition(FlowTransition::InterruptionRecovered) => Some(0),
            _ => None,
        }
    }

    /// Visit only typed publication references; authored text and arbitrary JSON remain opaque.
    fn visit_positions(
        &mut self,
        visit: &mut impl FnMut(&mut FlowPosition) -> io::Result<()>,
    ) -> io::Result<()> {
        match self {
            Self::Activated(activation) => activation.visit_positions(visit)?,
            Self::InboxEdited(edit) => visit(&mut edit.expected)?,
            Self::InboxRepairCancelled(repair) => visit(&mut repair.expected)?,
            Self::HistoryOperation(event) => match event.as_mut() {
                history_operation::HistoryOperationEvent::Started { request, .. } => {
                    for item in &mut request.queued {
                        visit(&mut item.revision)?;
                    }
                }
                history_operation::HistoryOperationEvent::ExecutionStopped {
                    completion: Some(completion),
                    ..
                } => visit(completion)?,
                _ => {}
            },
            Self::FlowSubscribed(record) => visit(&mut record.started_after)?,
            Self::EventsObserved(observation) => {
                if let Some(position) = &mut observation.source_closed {
                    visit(position)?;
                }
            }
            Self::WatcherReplaced(replacement) => {
                if let watch_view::WatchRegistration::Flow(record) = &mut replacement.replacement {
                    visit(&mut record.started_after)?;
                }
            }
            Self::InputScopeInvalidated(observation) => {
                visit(&mut observation.cancellation.receipt)?
            }
            Self::DeliveryConfirmed { delivery, .. } => visit(&mut delivery.receipt)?,
            Self::DeliveryFailed { failure, .. } => match failure {
                outbox::DeliveryFailure::RecipientClosed { observed } => visit(observed)?,
                outbox::DeliveryFailure::RecipientDeleted { .. } => {}
            },
            Self::ImagesRetained(_)
            | Self::LegacyRecords(_)
            | Self::ExecutionEvents(_)
            | Self::Created(_)
            | Self::WorkspaceRequested(_)
            | Self::Transition(_)
            | Self::Controlled(_)
            | Self::TurnCompleted(_)
            | Self::EnvelopeAccepted(_)
            | Self::InputCommitted(_)
            | Self::ReplyWaiterRegistered(_)
            | Self::ReplyWaiterCancelled { .. }
            | Self::SendQueued(_)
            | Self::MessagePublished(_)
            | Self::ContextCheckpoint(_)
            | Self::HistoryHeadChanged(_)
            | Self::GoalUpdated(_)
            | Self::PlanningUpdated(_)
            | Self::NameUpdated(_)
            | Self::FlowUnsubscribed(_)
            | Self::FlowWatchesExpired(_)
            | Self::ProcessWatchRegistered(_)
            | Self::ProcessWatchCancelled(_)
            | Self::ProcessObserved(_)
            | Self::ProcessWatchesExpired(_)
            | Self::TimerScheduled(_)
            | Self::TimerCancelled(_)
            | Self::TimersFired(_)
            | Self::TaskScopeCreated(_)
            | Self::TaskScopeCancelled(_)
            | Self::TaskScopeBound(_) => {}
        }
        Ok(())
    }

    fn validate_batch(facts: &[Self]) -> io::Result<()> {
        let (facts, _) = images::split(facts)?;
        if facts
            .iter()
            .any(|fact| matches!(fact, Self::HistoryOperation(_)))
        {
            return match facts {
                [
                    Self::HistoryOperation(event),
                    Self::HistoryHeadChanged(change),
                    rest @ ..,
                ] if matches!(event.as_ref(), history_operation::HistoryOperationEvent::Applied {id, ..} if *id == change.operation)
                    && matches!(rest, [] | [Self::GoalUpdated(_)]) =>
                {
                    Ok(())
                }
                [Self::HistoryOperation(event), Self::Controlled(update)]
                    if matches!(event.as_ref(), history_operation::HistoryOperationEvent::Stopping { control, at, .. }
                        if control.as_ref() == &update.request && at == &update.at) =>
                {
                    Ok(())
                }
                [Self::HistoryOperation(event)]
                    if !matches!(
                        event.as_ref(),
                        history_operation::HistoryOperationEvent::Stopping { .. }
                            | history_operation::HistoryOperationEvent::Applied { .. }
                    ) =>
                {
                    Ok(())
                }
                _ => Err(invalid(
                    "history operation requires its complete stage batch",
                )),
            };
        }
        if facts
            .iter()
            .any(|fact| matches!(fact, Self::HistoryHeadChanged(_)))
        {
            return if matches!(facts, [Self::HistoryHeadChanged(_)]) {
                Ok(())
            } else {
                Err(invalid(
                    "history head changes require one complete dedicated batch",
                ))
            };
        }
        if facts
            .iter()
            .any(|fact| matches!(fact, Self::NameUpdated(_)))
        {
            return if matches!(facts, [Self::NameUpdated(_)]) {
                Ok(())
            } else {
                Err(invalid("name updates require a dedicated batch"))
            };
        }
        if facts.iter().any(|fact| matches!(fact, Self::Controlled(_))) {
            return if matches!(facts, [Self::Controlled(_)]) {
                Ok(())
            } else {
                Err(invalid("execution control requires a dedicated batch"))
            };
        }
        if facts
            .iter()
            .any(|fact| matches!(fact, Self::InboxEdited(_)))
        {
            return if matches!(facts, [Self::InboxEdited(_)]) {
                Ok(())
            } else {
                Err(invalid("inbox edits require a dedicated batch"))
            };
        }
        if facts
            .iter()
            .any(|fact| matches!(fact, Self::InboxRepairCancelled(_)))
        {
            return if facts
                .iter()
                .all(|fact| matches!(fact, Self::InboxRepairCancelled(_)))
            {
                Ok(())
            } else {
                Err(invalid(
                    "inbox repair cancellations require a dedicated batch",
                ))
            };
        }
        if facts.iter().any(|fact| {
            matches!(
                fact,
                Self::Created(_) | Self::LegacyRecords(_) | Self::WorkspaceRequested(_)
            )
        }) {
            return if matches!(
                facts,
                [Self::Created(_)] | [Self::LegacyRecords(_)] | [Self::WorkspaceRequested(_)]
            ) {
                Ok(())
            } else {
                Err(invalid(
                    "creation and legacy history require dedicated batches",
                ))
            };
        }
        if facts
            .iter()
            .any(|fact| matches!(fact, Self::ExecutionEvents(_)))
        {
            return if matches!(facts, [Self::ExecutionEvents(_)]) {
                Ok(())
            } else {
                Err(invalid("execution diagnostics require their own batch"))
            };
        }
        if facts
            .iter()
            .any(|fact| matches!(fact, Self::Transition(FlowTransition::TurnFinished { .. })))
        {
            return Err(invalid("turn completion requires a result record"));
        }
        if facts
            .iter()
            .any(|fact| matches!(fact, Self::TurnCompleted(_)))
        {
            return if matches!(
                facts,
                [Self::TurnCompleted(_)]
                    | [
                        Self::TurnCompleted(_),
                        Self::Transition(FlowTransition::InterruptionRecovered)
                    ]
            ) {
                Ok(())
            } else {
                Err(invalid(
                    "turn completion permits only an optional interruption recovery in its batch",
                ))
            };
        }
        if facts.iter().any(|fact| matches!(fact, Self::Activated(_))) {
            return if match facts {
                [Self::Activated(activation)] => activation.goal_update().is_none(),
                [Self::Activated(activation), Self::GoalUpdated(goal)] => {
                    activation.goal_update().as_ref() == Some(goal.as_ref())
                }
                _ => false,
            } {
                Ok(())
            } else {
                Err(invalid(
                    "activation requires its input and exact initial goal in one batch",
                ))
            };
        }
        if facts.iter().any(|fact| {
            matches!(
                fact,
                Self::FlowSubscribed(_)
                    | Self::FlowUnsubscribed(_)
                    | Self::EventsObserved(_)
                    | Self::FlowWatchesExpired(_)
                    | Self::ProcessWatchRegistered(_)
                    | Self::ProcessWatchCancelled(_)
                    | Self::WatcherReplaced(_)
                    | Self::ProcessObserved(_)
                    | Self::ProcessWatchesExpired(_)
                    | Self::TimerScheduled(_)
                    | Self::TimerCancelled(_)
                    | Self::TimersFired(_)
                    | Self::TaskScopeCreated(_)
                    | Self::TaskScopeCancelled(_)
                    | Self::TaskScopeBound(_)
                    | Self::InputScopeInvalidated(_)
            )
        }) {
            return if facts.len() == 1
                || matches!(facts,
                [Self::ReplyWaiterRegistered(waiter), Self::FlowSubscribed(record)]
                    if record.subscription.reply.as_ref() == Some(waiter.as_ref()))
            {
                Ok(())
            } else {
                Err(invalid("subscription changes require their own batch"))
            };
        }
        if facts.iter().any(|fact| {
            matches!(
                fact,
                Self::MessagePublished(_)
                    | Self::ContextCheckpoint(_)
                    | Self::GoalUpdated(_)
                    | Self::PlanningUpdated(_)
            )
        }) {
            return if matches!(
                facts,
                [Self::MessagePublished(_)]
                    | [Self::ContextCheckpoint(_)]
                    | [Self::GoalUpdated(_)]
                    | [Self::PlanningUpdated(_)]
            ) {
                Ok(())
            } else {
                Err(invalid(
                    "context publication requires its own journal batch",
                ))
            };
        }
        if !facts
            .iter()
            .any(|fact| matches!(fact, Self::InputCommitted(_)))
        {
            return Ok(());
        }
        match facts {
            [Self::InputCommitted(input)]
                if matches!(
                    input.content,
                    InputContent::Context { .. }
                        | InputContent::WaitingContinuation { .. }
                        | InputContent::Redirect { .. }
                ) =>
            {
                Ok(())
            }
            [
                Self::Transition(FlowTransition::TurnStarted { turn, run }),
                Self::InputCommitted(input),
            ] if matches!(input.content, InputContent::InvocationInput { .. })
                && &input.lease.turn == turn
                && &input.lease.run == run =>
            {
                Ok(())
            }
            _ => Err(invalid(
                "invocation input and turn admission must share one batch",
            )),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct FlowRegistration {
    pub id: FlowInstanceId,
    pub creation_request: Uuid,
    /// Project at registration, retained independently of later container changes.
    pub project: Option<crate::storage::ProjectContext>,
    /// Fixed correspondence for a history transferred from host-local memory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention: Option<retention::RetentionReceipt>,
    /// Accepted user input that explicitly restored scheduling after retention.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention_resume: Option<inbox::Acceptance>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
enum SessionFact {
    Created(SessionDescriptor),
    TitleChanged(Option<String>),
    ProjectChanged(Option<crate::storage::ProjectContext>),
    InputPreferencesPrepared {
        request: Uuid,
        preferences: crate::user_input::preferences::SessionInputPreferences,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        intent: Option<(Uuid, PreferenceIntent, Uuid)>,
    },
    InputPreferencesSettled {
        request: Uuid,
        committed: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        outcome: Option<PreferenceOutcome>,
    },
    InputPreferenceDeclined {
        request: Uuid,
        intent: PreferenceIntent,
        outcome: PreferenceOutcome,
    },
    FlowRegistered {
        id: FlowInstanceId,
        creation_request: Uuid,
    },
    FlowRetained(Box<FlowRegistration>),
    FlowRetentionResumed {
        id: FlowInstanceId,
        request: Uuid,
        accepted: inbox::Acceptance,
    },
    DefaultFlowSelected(FlowInstanceId),
    FlowArchiveChanged {
        id: FlowInstanceId,
        archived: bool,
    },
    AccessGranted(access::FlowGrant),
    AccessRevoked(Uuid),
    LegacyImported(migration::LegacyMigration),
}

#[derive(Clone, Debug, Serialize)]
pub struct SessionProjection {
    pub descriptor: SessionDescriptor,
    /// Current association for discovery and new instance registration.
    pub project: Option<crate::storage::ProjectContext>,
    /// Mutable display name; the creation descriptor remains unchanged.
    pub title: Option<String>,
    #[serde(
        skip_serializing_if = "crate::user_input::preferences::SessionInputPreferences::is_empty"
    )]
    pub input_preferences: crate::user_input::preferences::SessionInputPreferences,
    #[serde(skip)]
    pending_input_preferences: Option<PendingInputPreference>,
    #[serde(skip)]
    preference_receipts:
        Arc<std::collections::BTreeMap<Uuid, (PreferenceIntent, PreferenceOutcome)>>,
    pub flows: Vec<FlowRegistration>,
    pub default_flow: Option<FlowInstanceId>,
    /// Reversible discovery metadata; archived instances remain readable and closed.
    pub archived_flows: std::collections::HashSet<FlowInstanceId>,
    pub access: access::SessionAccess,
    pub migrated_from: Option<migration::LegacyMigration>,
}

#[derive(Clone, Debug)]
struct PendingInputPreference {
    transaction: Uuid,
    preferences: crate::user_input::preferences::SessionInputPreferences,
    client: Option<(Uuid, Uuid)>,
}

pub(crate) struct PendingPreferenceEffect {
    pub request: Uuid,
    pub flow: FlowInstanceId,
    pub binding: Uuid,
    pub model: Option<String>,
}

impl SessionProjection {
    pub(crate) fn previous_preference_attempt(
        &self,
        request: Uuid,
        current: &PreferenceIntent,
    ) -> Option<PreferenceOutcome> {
        let (intent, outcome) = self.preference_receipts.get(&request)?;
        if intent != current {
            return Some(PreferenceRejection::DifferentIntent.into());
        }
        outcome.is_terminal().then_some(*outcome)
    }
    fn record_preference_receipt(
        &mut self,
        request: Uuid,
        intent: PreferenceIntent,
        outcome: PreferenceOutcome,
    ) -> io::Result<()> {
        if request.is_nil() || self.preference_receipts.contains_key(&request) {
            return Err(invalid("duplicate Session preference receipt"));
        }
        Arc::make_mut(&mut self.preference_receipts).insert(request, (intent, outcome));
        Ok(())
    }

    /// A receipt belongs to one target and does not grant authority to change it.
    pub fn preference_outcome(&self, flow: &FlowInstanceId, request: Uuid) -> PreferenceOutcome {
        self.preference_receipts
            .get(&request)
            .filter(|(intent, _)| &intent.flow == flow)
            .map(|(_, outcome)| *outcome)
            .unwrap_or(PreferenceOutcome::NotFound)
    }
    fn replay(projection: &mut Option<Self>, id: Uuid, facts: Vec<SessionFact>) -> io::Result<()> {
        for fact in facts {
            match (projection.as_mut(), fact) {
                (None, SessionFact::Created(descriptor)) if descriptor.id == id => {
                    descriptor.validate()?;
                    *projection = Some(SessionProjection {
                        title: (!descriptor.title.is_empty()).then(|| descriptor.title.clone()),
                        project: descriptor.project.clone(),
                        input_preferences: Default::default(),
                        pending_input_preferences: None,
                        preference_receipts: Default::default(),
                        descriptor,
                        flows: Vec::new(),
                        default_flow: None,
                        archived_flows: Default::default(),
                        access: Default::default(),
                        migrated_from: None,
                    });
                }
                (Some(state), fact) => state.apply(fact)?,
                _ => return Err(invalid("missing or mismatched session creation")),
            }
        }
        Ok(())
    }

    fn apply(&mut self, fact: SessionFact) -> io::Result<()> {
        match fact {
            SessionFact::Created(_) => return Err(invalid("duplicate session creation")),
            SessionFact::TitleChanged(title) => self.title = title,
            SessionFact::InputPreferencesPrepared {
                request,
                preferences,
                intent,
            } => {
                if request.is_nil() || self.pending_input_preferences.is_some() {
                    return Err(invalid("invalid pending Session preference edit"));
                }
                let client = if let Some((request, intent, binding)) = intent {
                    self.record_preference_receipt(request, intent, PreferenceOutcome::Pending)?;
                    Some((request, binding))
                } else {
                    None
                };
                self.pending_input_preferences = Some(PendingInputPreference {
                    transaction: request,
                    preferences,
                    client,
                });
            }
            SessionFact::InputPreferencesSettled {
                request,
                committed,
                outcome,
            } => {
                let Some(pending) = self.pending_input_preferences.take() else {
                    return Err(invalid("missing prepared Session preference edit"));
                };
                if pending.transaction != request {
                    return Err(invalid(
                        "Session preference receipt belongs to another edit",
                    ));
                }
                if committed {
                    self.input_preferences = pending.preferences;
                }
                if let Some((request, _binding)) = pending.client {
                    let outcome = outcome.unwrap_or(if committed {
                        PreferenceOutcome::Applied
                    } else {
                        PreferenceOutcome::Rejected(PreferenceRejection::Storage)
                    });
                    if committed != (outcome == PreferenceOutcome::Applied)
                        || !outcome.is_terminal()
                    {
                        return Err(invalid("inconsistent Session preference settlement"));
                    }
                    let (_, known) = Arc::make_mut(&mut self.preference_receipts)
                        .get_mut(&request)
                        .ok_or_else(|| invalid("missing Session preference receipt"))?;
                    *known = outcome;
                }
            }
            SessionFact::InputPreferenceDeclined {
                request,
                intent,
                outcome,
            } => {
                if !matches!(
                    outcome,
                    PreferenceOutcome::Conflict | PreferenceOutcome::Rejected(_)
                ) {
                    return Err(invalid("invalid declined Session preference edit"));
                }
                self.record_preference_receipt(request, intent, outcome)?;
            }
            SessionFact::ProjectChanged(project) => {
                if let Some(project) = &project {
                    project.validate().map_err(invalid)?;
                }
                self.project = project;
            }
            SessionFact::FlowRegistered {
                id,
                creation_request,
            } => {
                if self
                    .flows
                    .iter()
                    .any(|flow| flow.id == id || flow.creation_request == creation_request)
                {
                    return Err(invalid("duplicate flow registration"));
                }
                self.flows.push(FlowRegistration {
                    id,
                    creation_request,
                    project: self.project.clone(),
                    retention: None,
                    retention_resume: None,
                });
            }
            SessionFact::FlowRetained(registration) => {
                let receipt = registration
                    .retention
                    .as_ref()
                    .ok_or_else(|| invalid("retained flow has no transfer receipt"))?;
                receipt.validate()?;
                if registration.creation_request.is_nil()
                    || registration.retention_resume.is_some()
                    || receipt.flow.session_id.0 != self.descriptor.id
                    || receipt.flow.instance_id != registration.id
                    || self.flows.iter().any(|flow| {
                        flow.id == registration.id
                            || flow.creation_request == registration.creation_request
                            || flow
                                .retention
                                .as_ref()
                                .is_some_and(|previous| previous.request == receipt.request)
                    })
                {
                    return Err(invalid("retained flow conflicts with the Session catalog"));
                }
                if let Some(project) = &registration.project {
                    project.validate().map_err(invalid)?;
                }
                self.flows.push(*registration);
            }
            SessionFact::FlowRetentionResumed {
                id,
                request,
                accepted,
            } => {
                let registration = self
                    .flows
                    .iter_mut()
                    .find(|flow| flow.id == id)
                    .ok_or_else(|| invalid("retained scheduling Flow is not registered"))?;
                let retained = registration
                    .retention
                    .as_ref()
                    .ok_or_else(|| invalid("Flow has no retention scheduling gate"))?;
                let position = accepted.receipt.require_durable()?;
                if retained.request != request
                    || registration.retention_resume.is_some()
                    || accepted.message_id.is_nil()
                    || position.journal_id != retained.destination.journal_id
                    || position.sequence <= retained.destination.sequence
                {
                    return Err(invalid("invalid retained scheduling acceptance"));
                }
                registration.retention_resume = Some(accepted);
            }
            SessionFact::DefaultFlowSelected(id) => {
                if !self.flows.iter().any(|flow| flow.id == id) {
                    return Err(invalid("default flow is not registered"));
                }
                self.default_flow = Some(id);
            }
            SessionFact::FlowArchiveChanged { id, archived } => {
                if !self.flows.iter().any(|flow| flow.id == id) {
                    return Err(invalid("archived flow is not registered"));
                }
                if archived {
                    self.archived_flows.insert(id);
                } else {
                    self.archived_flows.remove(&id);
                }
            }
            SessionFact::AccessGranted(grant) => {
                if grant.grantee.session_id.0 != self.descriptor.id
                    || !self
                        .flows
                        .iter()
                        .any(|flow| flow.id == grant.grantee.instance_id)
                {
                    return Err(invalid("grant recipient is not registered in this session"));
                }
                self.access.grant(grant)?;
            }
            SessionFact::AccessRevoked(id) => self.access.revoke(id)?,
            SessionFact::LegacyImported(migration) => {
                migration.validate(self)?;
                self.migrated_from = Some(migration);
            }
        }
        Ok(())
    }
}

/// Recorded catalog state inspected without acquiring execution ownership or consulting disposable metadata.
#[derive(Debug)]
pub struct SessionInspection {
    pub dir: PathBuf,
    pub projection: SessionProjection,
    pub journal: crate::event_log::journal::JournalInspection,
}

/// Recorded flow facts without execution ownership, recovery, or cache writes. An active recorded turn is not evidence of a currently running owner.
#[derive(Debug)]
pub struct FlowInspection {
    pub display_title: String,
    pub name: name::NameSnapshot,
    pub archived: bool,
    /// Project captured by the session journal when the instance was registered.
    pub project: Option<crate::storage::ProjectContext>,
    pub descriptor: FlowDescriptor,
    pub state: FlowInstance<AtmanUuid>,
    pub journal: crate::event_log::journal::JournalInspection,
    pub relations: Vec<relation::FlowRelation>,
    pub watchers: Vec<watch_view::WatchRecord>,
    pub timers: Vec<timer::TimerRecord>,
    pub task_scopes: Vec<task_scope::TaskScopeRecord>,
    pub task_scope_binding: Option<task_scope::TaskScopeRef>,
    pub workspace: Option<workspace::WorkspaceRequest>,
    pub goal: Option<crate::memory::goal::GoalRecord>,
    pub pending_inputs: usize,
    /// Shared conversation messages, including inherited context or archived history and excluding isolated calls.
    pub message_count: usize,
    /// Compact latest assistant output for detached activity surfaces.
    pub preview: Option<String>,
    /// Unsettled sends retain their payloads and prevent removal of the owning Session.
    pub pending_sends: usize,
    pub activity: Option<activity::RecordedActivity>,
    pub execution: execution::ExecutionObservation,
}

pub(crate) fn preview_messages(messages: &[crate::message::Message]) -> Option<String> {
    messages.iter().rev().find_map(|message| {
        if message.role != crate::message::MessageRole::Assistant
            || message.origin == crate::message::MessageOrigin::Internal
        {
            return None;
        }
        let text = compact_preview(&message.text_concat());
        if !text.is_empty() {
            return Some(text);
        }
        let thinking = compact_preview(&message.thinking_concat());
        if !thinking.is_empty() {
            return Some(thinking);
        }
        let tools = message
            .parts
            .iter()
            .filter_map(|part| match part {
                crate::message::MessagePart::ToolUse { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();
        (!tools.is_empty()).then(|| tools.join(" "))
    })
}

pub(crate) fn compact_preview(text: &str) -> String {
    let tail: String = text.chars().rev().take(512).collect();
    tail.chars()
        .rev()
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Facts sampled together at a single committed Flow position.
pub struct FlowOverviewFacts<'a> {
    pub cursor: &'a FlowPosition,
    pub goal: Option<&'a crate::memory::goal::GoalRecord>,
    pub planning: &'a planning::PlanningSnapshot,
    pub project_root: Option<&'a Path>,
    pub workspace: Option<&'a workspace::WorkspaceRequest>,
}

impl SessionInspection {
    pub(crate) fn flow_overview<T>(
        &self,
        id: &FlowInstanceId,
        project: impl FnOnce(FlowOverviewFacts<'_>) -> io::Result<T>,
    ) -> io::Result<T> {
        let read = read_registered_flow(&self.dir, &self.projection, id, |_, _| Ok(()))?;
        let cursor = read
            .replay
            .cursor
            .as_ref()
            .ok_or_else(|| invalid("flow journal has no creation"))?;
        project(FlowOverviewFacts {
            cursor,
            goal: read.replay.goals.current(),
            planning: &read.replay.planning.current,
            project_root: read.project.as_ref().map(|project| project.root()),
            workspace: read.replay.workspace.as_ref(),
        })
    }

    /// Filesystem activity hint for directory ordering only; it is not an execution timestamp or journal cursor.
    pub fn activity_time(&self) -> Option<std::time::SystemTime> {
        session_activity_time(&self.dir, self.projection.flows.iter().map(|flow| &flow.id))
    }

    pub fn inspect_flow(&self, id: &FlowInstanceId) -> io::Result<FlowInspection> {
        inspect_registered_flow(&self.dir, &self.projection, id)
    }

    /// Read all durable relations from the session and its flow journals without opening writers.
    pub fn relations(&self) -> io::Result<Vec<relation::FlowRelation>> {
        let mut relations = relation::access_relations(&self.projection);
        for registration in &self.projection.flows {
            relations.extend(self.inspect_flow(&registration.id)?.relations);
        }
        relations.sort_by_key(|relation| {
            (
                format!("{:?}", relation.source),
                format!("{:?}", relation.target),
                relation.kind,
                relation.id,
            )
        });
        relations.dedup();
        Ok(relations)
    }
}

pub(crate) fn session_activity_time<'a>(
    dir: &Path,
    flows: impl IntoIterator<Item = &'a FlowInstanceId>,
) -> Option<std::time::SystemTime> {
    std::iter::once(dir.join("events.jsonl"))
        .chain(
            flows
                .into_iter()
                .map(|id| dir.join("flows").join(id.to_string()).join("events.jsonl")),
        )
        .filter_map(|path| path.metadata().and_then(|meta| meta.modified()).ok())
        .max()
}

fn inspect_registered_flow(
    dir: &Path,
    catalog: &SessionProjection,
    id: &FlowInstanceId,
) -> io::Result<FlowInspection> {
    inspect_registered_flow_with(dir, catalog, id, |_, _| Ok(()))
}

fn read_registered_flow(
    dir: &Path,
    catalog: &SessionProjection,
    id: &FlowInstanceId,
    mut observe: impl FnMut(&CommitReceipt, &[FlowFact]) -> io::Result<()>,
) -> io::Result<RecordedFlow> {
    let registration = catalog
        .flows
        .iter()
        .find(|flow| &flow.id == id)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "flow is not registered"))?;
    let address = FlowRef {
        session_id: catalog.descriptor.id.into(),
        instance_id: id.clone(),
    };
    let mut replay = replay::FlowReplay::default();
    let mut watch_deliveries = watch_view::WatchDeliveries::default();
    let flow_dir = dir.join("flows").join(id.to_string());
    let (journal, reader) = Journal::inspect_with_prefix_reader(
        &dir.join("flows").join(id.to_string()).join("events.jsonl"),
        id.0.0,
        |receipt, facts, prefix| {
            observe(&receipt, &facts)?;
            for fact in &facts {
                watch_deliveries.observe(fact)?;
            }
            replay.apply_with_prefix(&flow_dir, &address, receipt.into(), facts, Some(&prefix))
        },
    )?;
    let (descriptor, _, _) = replay
        .projection
        .as_ref()
        .ok_or_else(|| invalid("flow creation was not committed"))?;
    if descriptor.creation_request != registration.creation_request {
        return Err(invalid("flow creation does not match session registration"));
    }
    Ok(RecordedFlow {
        project: registration.project.clone(),
        replay,
        journal,
        reader,
        watch_deliveries,
    })
}

struct RecordedFlow {
    project: Option<crate::storage::ProjectContext>,
    replay: replay::FlowReplay,
    journal: crate::event_log::journal::JournalInspection,
    reader: crate::event_log::journal::JournalReader,
    watch_deliveries: watch_view::WatchDeliveries,
}

fn inspect_registered_flow_with(
    dir: &Path,
    catalog: &SessionProjection,
    id: &FlowInstanceId,
    observe: impl FnMut(&CommitReceipt, &[FlowFact]) -> io::Result<()>,
) -> io::Result<FlowInspection> {
    let RecordedFlow {
        project,
        replay,
        journal,
        watch_deliveries,
        reader: _,
    } = read_registered_flow(dir, catalog, id, observe)?;
    let (descriptor, state, inbox) = replay.projection.unwrap();
    let target = descriptor.address.clone();
    let mut relations = Vec::new();
    if let Some(source) = descriptor.created_by.clone() {
        relations.push(relation::FlowRelation::created(
            source,
            target.clone(),
            descriptor.creation_request,
        ));
    }
    relations.extend(
        replay
            .subscriptions
            .values()
            .filter(|record| {
                record.subscription.purpose == subscription::SubscriptionPurpose::Watcher
            })
            .map(|record| {
                relation::FlowRelation::watch(
                    target.clone(),
                    record.subscription.source.clone(),
                    record.subscription.id,
                    relation::watch_active(record.status),
                )
            }),
    );
    relations.sort_by_key(|relation| {
        (
            format!("{:?}", relation.source),
            format!("{:?}", relation.target),
            relation.kind,
            relation.id,
        )
    });
    relations.dedup();
    let watchers = watch_view::project(
        &replay.subscriptions,
        &replay.process_watches,
        &inbox,
        &watch_deliveries,
    );
    let execution = execution::ExecutionObservation::capture(
        &state,
        &journal
            .cursor
            .as_ref()
            .ok_or_else(|| invalid("flow journal has no creation"))?
            .clone()
            .into(),
        replay.trace.latest.as_ref(),
        None,
        false,
    );
    Ok(FlowInspection {
        name: replay.names.snapshot.clone(),
        display_title: replay.names.display_title(&descriptor.content),
        archived: catalog.archived_flows.contains(id),
        project,
        descriptor,
        state,
        journal,
        relations,
        watchers,
        timers: replay.timers.records().cloned().collect(),
        task_scopes: replay.task_scopes.records().cloned().collect(),
        task_scope_binding: replay.task_scopes.binding().cloned(),
        workspace: replay.workspace,
        goal: replay.goals.current().cloned(),
        pending_inputs: inbox.pending_entries().count(),
        message_count: replay.history.message_count
            + publication::message_count(
                &inbox,
                &replay.publications,
                replay.activation.as_ref().map(|(record, _)| record),
            ),
        preview: preview_messages(&replay.context_window),
        pending_sends: replay.outbox.pending().count(),
        activity: replay.activity,
        execution,
    })
}

/// The namespace never overlaps published flat session logs.
pub struct RuntimeStore {
    root: PathBuf,
}

impl RuntimeStore {
    /// Canonical on-disk location of a persistent Session within the supplied data root.
    pub fn session_directory(data_dir: &Path, id: Uuid) -> PathBuf {
        data_dir
            .join(NAMESPACE)
            .join("sessions")
            .join(id.to_string())
    }

    /// Discover published session directories without creating a namespace or opening an owner lease. Temporary directories and symlinks are excluded.
    pub fn session_ids(data_dir: &Path) -> io::Result<Vec<Uuid>> {
        let entries = match std::fs::read_dir(data_dir.join(NAMESPACE).join("sessions")) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            Err(error) => return Err(error),
        };
        let mut ids = Vec::new();
        for entry in entries {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let name = entry.file_name();
            if let Some(name) = name.to_str()
                && let Ok(id) = Uuid::parse_str(name)
                && id.to_string() == name
                && !(Self {
                    root: data_dir.join(NAMESPACE),
                })
                .deletion_path(id)
                .try_exists()?
            {
                ids.push(id);
            }
        }
        ids.sort_unstable();
        Ok(ids)
    }

    /// Read recorded catalog facts without repairing logs, rewriting metadata, or recovering execution. The source project and configuration need not exist. Use the owning host to observe acknowledged live state.
    pub fn inspect_session(data_dir: &Path, id: Uuid) -> io::Result<SessionInspection> {
        Self {
            root: data_dir.join(NAMESPACE),
        }
        .ensure_session_available(id)?;
        let dir = Self::session_directory(&std::path::absolute(data_dir)?, id);
        let mut projection = None;
        let journal = Journal::inspect(&dir.join("events.jsonl"), id, |_, facts| {
            SessionProjection::replay(&mut projection, id, facts)
        })?;
        Ok(SessionInspection {
            dir,
            projection: projection.ok_or_else(|| invalid("session creation was not recorded"))?,
            journal,
        })
    }

    pub fn open(data_dir: &Path) -> io::Result<Self> {
        let root = std::path::absolute(data_dir)?.join(NAMESPACE);
        ensure_dir(&root.join("sessions"))?;
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn create_session(&self, descriptor: SessionDescriptor) -> io::Result<SessionStore> {
        descriptor.validate()?;
        let _catalog = self.lock_catalog()?;
        self.create_session_locked(descriptor)
    }

    fn create_session_locked(&self, descriptor: SessionDescriptor) -> io::Result<SessionStore> {
        self.ensure_session_available(descriptor.id)?;
        let dir = self.root.join("sessions").join(descriptor.id.to_string());
        initialize_dir(&dir, |dir| {
            self.create_session_at(dir, descriptor.clone()).map(drop)
        })?;
        self.open_session_locked(descriptor.id)
    }

    fn lock_catalog(&self) -> io::Result<crate::file_lock::FileLock> {
        let file = private_file_options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.root.join(".catalog.lock"))?;
        crate::file_lock::FileLock::exclusive(file)
    }

    fn create_session_at(
        &self,
        dir: &Path,
        descriptor: SessionDescriptor,
    ) -> io::Result<SessionStore> {
        let owner = Arc::new(SessionOwner {
            _lock: SessionOwner::lock(dir)?,
            descriptor: descriptor.clone(),
        });
        ensure_dir(&dir.join("flows"))?;
        ensure_dir(&dir.join("artifacts"))?;
        let mut journal = Journal::create(&dir.join("events.jsonl"), descriptor.id)?;
        let cursor = journal.commit(&[SessionFact::Created(descriptor.clone())])?;
        let mut store = SessionStore {
            dir: dir.to_path_buf(),
            owner,
            journal,
            projection: SessionProjection {
                title: (!descriptor.title.is_empty()).then(|| descriptor.title.clone()),
                project: descriptor.project.clone(),
                input_preferences: Default::default(),
                pending_input_preferences: None,
                preference_receipts: Default::default(),
                descriptor,
                flows: Vec::new(),
                default_flow: None,
                archived_flows: Default::default(),
                access: Default::default(),
                migrated_from: None,
            },
            cursor,
            projection_error: None,
            recovered_tail: None,
        };
        store.refresh_projection();
        Ok(store)
    }

    pub fn open_session(&self, id: Uuid) -> io::Result<SessionStore> {
        let _catalog = self.lock_catalog()?;
        self.open_session_locked(id)
    }

    fn open_session_locked(&self, id: Uuid) -> io::Result<SessionStore> {
        self.ensure_session_available(id)?;
        let dir = self.root.join("sessions").join(id.to_string());
        let owner_lock = SessionOwner::lock(&dir)?;
        let mut projection: Option<SessionProjection> = None;
        let mut cursor = None;
        let (journal, recovered_tail) =
            Journal::open(&dir.join("events.jsonl"), id, |receipt, facts| {
                SessionProjection::replay(&mut projection, id, facts)?;
                cursor = Some(receipt);
                Ok(())
            })?;
        let projection = projection.ok_or_else(|| invalid("session creation was not committed"))?;
        let owner = Arc::new(SessionOwner {
            _lock: owner_lock,
            descriptor: projection.descriptor.clone(),
        });
        let mut store = SessionStore {
            dir,
            owner,
            journal,
            projection,
            cursor: cursor.ok_or_else(|| invalid("empty session journal"))?,
            projection_error: None,
            recovered_tail,
        };
        store.refresh_projection();
        Ok(store)
    }
}

struct SessionOwner {
    _lock: crate::file_lock::FileLock,
    descriptor: SessionDescriptor,
}

impl SessionOwner {
    fn lock(dir: &Path) -> io::Result<crate::file_lock::FileLock> {
        let mut options = private_file_options();
        let file = options
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join(".owner.lock"))?;
        crate::file_lock::FileLock::try_exclusive(file).map_err(|error| {
            if error.kind() == io::ErrorKind::WouldBlock {
                io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "session is already open in another Atman process; close that session before opening it here",
                )
            } else {
                error
            }
        })
    }
}

/// One session owner; each returned flow keeps its execution lease alive independently.
pub struct SessionStore {
    dir: PathBuf,
    owner: Arc<SessionOwner>,
    journal: Journal,
    projection: SessionProjection,
    cursor: CommitReceipt,
    projection_error: Option<io::Error>,
    pub recovered_tail: Option<RecoveredTail>,
}

impl SessionStore {
    pub fn dir(&self) -> &Path {
        &self.dir
    }
    pub fn projection(&self) -> &SessionProjection {
        &self.projection
    }
    pub fn cursor(&self) -> &CommitReceipt {
        &self.cursor
    }
    pub fn take_projection_error(&mut self) -> Option<io::Error> {
        self.projection_error.take()
    }

    /// Prepare and register before returning an addressable instance. Repeated creation requires the same immutable descriptor.
    pub fn create_flow(&mut self, descriptor: FlowDescriptor) -> io::Result<FlowStore> {
        self.create_flow_at(descriptor, None)
    }

    pub(crate) fn create_flow_at(
        &mut self,
        descriptor: FlowDescriptor,
        expected: Option<&CommitReceipt>,
    ) -> io::Result<FlowStore> {
        self.create_flow_with_access(descriptor, expected, None)
    }

    /// Create a host-owned history without registering a persistent instance.
    pub fn create_transient_flow(
        &mut self,
        descriptor: FlowDescriptor,
        expected: Option<&CommitReceipt>,
        retention: transient::TransientRetention,
    ) -> io::Result<FlowStore> {
        self.create_transient_flow_in(
            descriptor,
            expected,
            retention,
            self.projection.project.clone(),
        )
    }

    pub(crate) fn create_transient_flow_in(
        &mut self,
        descriptor: FlowDescriptor,
        expected: Option<&CommitReceipt>,
        retention: transient::TransientRetention,
        project: Option<crate::storage::ProjectContext>,
    ) -> io::Result<FlowStore> {
        if let Some(project) = &project {
            project.validate().map_err(invalid)?;
        }
        if descriptor.address.session_id.0 != self.projection.descriptor.id
            || descriptor.address.instance_id.0.0 != retention.flow_id()
            || !matches!(descriptor.content, FlowContent::Entry(_))
        {
            return Err(invalid(
                "transient flow identity or executable content is invalid",
            ));
        }
        if expected.is_some_and(|cursor| cursor != &self.cursor) {
            return Err(invalid("flow inventory changed after inspection"));
        }
        if self.projection.flows.iter().any(|flow| {
            flow.id == descriptor.address.instance_id
                || flow.creation_request == descriptor.creation_request
        }) {
            return Err(invalid(
                "transient flow conflicts with a persistent registration",
            ));
        }
        FlowStore::create_transient(self.owner.clone(), descriptor, project, retention)
    }

    pub(crate) fn create_flow_with_access(
        &mut self,
        descriptor: FlowDescriptor,
        expected: Option<&CommitReceipt>,
        grant: Option<access::FlowGrant>,
    ) -> io::Result<FlowStore> {
        self.require_published_fork(&descriptor.address.instance_id, descriptor.creation_request)?;
        self.create_flow_registration(descriptor, expected, grant)
    }

    fn create_flow_registration(
        &mut self,
        descriptor: FlowDescriptor,
        expected: Option<&CommitReceipt>,
        grant: Option<access::FlowGrant>,
    ) -> io::Result<FlowStore> {
        if descriptor.address.session_id.0 != self.projection.descriptor.id {
            return Err(invalid("flow belongs to another session"));
        }
        descriptor
            .content
            .initial_state(descriptor.address.clone())?;
        let id = descriptor.address.instance_id.clone();
        let existing = self
            .projection
            .flows
            .iter()
            .find(|flow| flow.id == id || flow.creation_request == descriptor.creation_request);
        if existing.is_none() && expected.is_some_and(|cursor| cursor != &self.cursor) {
            return Err(invalid(
                "flow inventory changed after inspection; call flow.instances again",
            ));
        }
        if let Some(existing) = existing {
            if existing.id != id || existing.creation_request != descriptor.creation_request {
                return Err(invalid(
                    "flow creation request conflicts with an existing registration",
                ));
            }
            let mut store = self.restore_registered_flow(existing)?;
            if store.descriptor != descriptor {
                return Err(invalid("flow creation payload changed"));
            }
            store.interrupt_lost_turn()?;
            return Ok(store);
        }
        let dir = self.dir.join("flows").join(id.to_string());
        let project = self.projection.project.clone();
        let mut flow = match initialize_dir(&dir, |dir| {
            FlowStore::create(dir, self.owner.clone(), descriptor.clone(), project.clone())
                .map(drop)
        }) {
            Ok(()) => FlowStore::open(
                &dir,
                self.owner.clone(),
                &descriptor.address,
                project.clone(),
            )?,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                // A crash between flow creation and container registration leaves a prepared orphan.
                let store =
                    FlowStore::open(&dir, self.owner.clone(), &descriptor.address, project)?;
                if store.descriptor != descriptor || store.cursor.sequence() != 1 {
                    return Err(invalid(
                        "unregistered flow does not match the prepared creation",
                    ));
                }
                store
            }
            Err(error) => return Err(error),
        };
        let mut facts = vec![SessionFact::FlowRegistered {
            id: id.clone(),
            creation_request: descriptor.creation_request,
        }];
        if let Some(grant) = grant {
            if grant.target != access::AccessTarget::Flow(descriptor.address.clone()) {
                return Err(invalid("creation grant must target the new instance"));
            }
            facts.push(SessionFact::AccessGranted(grant));
        }
        if self.projection.default_flow.is_none() {
            facts.push(SessionFact::DefaultFlowSelected(id));
        }
        self.commit(facts)?;
        flow.refresh_projection();
        Ok(flow)
    }

    /// Acquire the instance writer and durably interrupt any invocation left by its previous owner.
    pub fn open_flow(&self, id: &FlowInstanceId) -> io::Result<FlowStore> {
        let mut store = self.restore_flow(id)?;
        store.interrupt_lost_turn()?;
        Ok(store)
    }

    pub fn continuation_repair_candidates(
        &self,
        id: &FlowInstanceId,
    ) -> io::Result<Vec<inbox::InboxRepairCancellation>> {
        continuation::inspect_repair_candidates(&self.dir, &self.projection, id)
    }

    pub fn repair_continuations(
        &self,
        id: &FlowInstanceId,
    ) -> io::Result<Vec<inbox::InboxRepairCancellation>> {
        self.restore_flow(id)?.repair_continuations()
    }

    /// Inspect retained facts without opening a flow writer or recovering interrupted execution.
    pub fn inspect_flow(&self, id: &FlowInstanceId) -> io::Result<FlowInspection> {
        inspect_registered_flow(&self.dir, &self.projection, id)
    }

    fn restore_flow(&self, id: &FlowInstanceId) -> io::Result<FlowStore> {
        let registration = self
            .projection
            .flows
            .iter()
            .find(|flow| &flow.id == id)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "flow is not registered"))?;
        self.require_published_fork(id, registration.creation_request)?;
        self.restore_registered_flow(registration)
    }

    fn restore_registered_flow(&self, registration: &FlowRegistration) -> io::Result<FlowStore> {
        let id = &registration.id;
        let store = FlowStore::open(
            &self.dir.join("flows").join(id.to_string()),
            self.owner.clone(),
            &FlowRef {
                session_id: self.projection.descriptor.id.into(),
                instance_id: id.clone(),
            },
            registration.project.clone(),
        )?;
        if store.descriptor.creation_request != registration.creation_request {
            return Err(invalid("flow creation does not match session registration"));
        }
        Ok(store)
    }

    /// Select a registered view default without changing execution or authority. Repeating the current selection does not write; stale selections cannot replace it.
    pub fn select_default(
        &mut self,
        expected: &CommitReceipt,
        id: FlowInstanceId,
    ) -> io::Result<CommitReceipt> {
        if self.projection.default_flow.as_ref() == Some(&id) {
            return Ok(self.cursor.clone());
        }
        if expected != &self.cursor {
            return Err(invalid(
                "session catalog changed; refresh before selecting a default",
            ));
        }
        self.commit(vec![SessionFact::DefaultFlowSelected(id)])
    }

    /// Change discovery metadata for a closed instance without altering its history, default binding, permissions, or execution. Restoring visibility does not reopen execution.
    pub fn set_flow_archived(
        &mut self,
        expected: &CommitReceipt,
        id: FlowInstanceId,
        archived: bool,
    ) -> io::Result<CommitReceipt> {
        self.set_flow_archived_observed(expected, id, archived, None)
    }

    pub(crate) fn set_flow_archived_observed(
        &mut self,
        expected: &CommitReceipt,
        id: FlowInstanceId,
        archived: bool,
        observed: Option<FlowInstance<AtmanUuid>>,
    ) -> io::Result<CommitReceipt> {
        if !self.projection.flows.iter().any(|flow| flow.id == id) {
            return Err(invalid("flow is not registered"));
        }
        if self.projection.archived_flows.contains(&id) == archived {
            return Ok(self.cursor.clone());
        }
        if expected != &self.cursor {
            return Err(invalid(
                "session catalog changed; refresh before changing flow visibility",
            ));
        }
        let mut reader = None;
        if archived {
            if let Some(state) = observed {
                if state.address().session_id.0 != self.projection.descriptor.id
                    || state.address().instance_id != id
                    || !matches!(state.state(), InstanceState::Closed)
                {
                    return Err(invalid("flow writer has not acknowledged closure"));
                }
            } else {
                let file = File::open(
                    self.dir
                        .join("flows")
                        .join(id.to_string())
                        .join("events.jsonl"),
                )?;
                reader = Some(crate::file_lock::FileLock::try_shared(file)?);
            }
            let inspection = self.inspect_flow(&id)?;
            if inspection.journal.trailing_bytes != 0
                || !matches!(inspection.state.state(), InstanceState::Closed)
            {
                return Err(invalid(
                    "only closed flows with complete journals can be archived",
                ));
            }
        }
        let result = self.commit(vec![SessionFact::FlowArchiveChanged { id, archived }]);
        drop(reader);
        result
    }

    /// Persist a display name without changing creation identity or flow execution. An already applied value is a no-op; a stale snapshot cannot replace a different title.
    pub fn set_title(
        &mut self,
        expected: &CommitReceipt,
        title: Option<String>,
    ) -> io::Result<CommitReceipt> {
        if self.projection.title == title {
            return Ok(self.cursor.clone());
        }
        if expected != &self.cursor {
            return Err(invalid("session catalog changed; refresh before renaming"));
        }
        self.commit(vec![SessionFact::TitleChanged(title)])
    }

    /// Change the container association for discovery and future registrations. Existing instances, files, and resources retain their captured bindings.
    pub fn set_project(
        &mut self,
        expected: &CommitReceipt,
        project: Option<crate::storage::ProjectContext>,
    ) -> io::Result<CommitReceipt> {
        if self.projection.project == project {
            return Ok(self.cursor.clone());
        }
        if expected != &self.cursor {
            return Err(invalid(
                "session catalog changed; refresh before changing project",
            ));
        }
        // Project deletion scans associations under this lock before removing shared data.
        let runtime = RuntimeStore {
            root: self.dir.parent().unwrap().parent().unwrap().to_path_buf(),
        };
        let _catalog = runtime.lock_catalog()?;
        self.commit(vec![SessionFact::ProjectChanged(project)])
    }

    pub(crate) fn set_input_preference(
        &mut self,
        config: &crate::config_hub::ConfigHub,
        edit: crate::user_input::preferences::PreferenceEdit,
    ) -> io::Result<crate::user_input::preferences::EffectiveInputPreferences> {
        self.check_input_config(config)?;
        self.reconcile_input_preferences(config)?;
        self.persist_input_preference(config, edit, None, |_| Ok(()))
    }

    pub(crate) fn set_bound_input_preference(
        &mut self,
        config: &crate::config_hub::ConfigHub,
        request: Uuid,
        bound: &BoundPreferenceEdit,
    ) -> io::Result<(
        PreferenceOutcome,
        Option<crate::user_input::preferences::EffectiveInputPreferences>,
    )> {
        use PreferenceOutcome::{Applied, Pending, Rejected};
        let previous = self.projection.preference_receipts.get(&request);
        if let Some((intent, outcome)) = previous {
            if intent != &bound.intent {
                return Ok((Rejected(PreferenceRejection::DifferentIntent), None));
            }
            if outcome.is_terminal() {
                return Ok((*outcome, None));
            }
        }
        let own_pending = previous.is_some();
        self.check_input_config(config)?;
        if let Err(error) = self.reconcile_input_preferences(config) {
            // An unresolved prior transaction cannot stand in for a later command.
            return if own_pending {
                Ok((Pending, None))
            } else {
                Err(error)
            };
        }
        if let Some((_, outcome)) = self.projection.preference_receipts.get(&request) {
            return Ok((*outcome, None));
        }
        let sparse = self.projection.input_preferences.clone();
        let _config_guard = bound
            .authorize_session_only
            .as_ref()
            .map(|_| config.lock_config_file())
            .transpose()
            .map_err(io::Error::other)?;
        let normalized = config
            .read_config_toml()
            .map_err(|_| Rejected(PreferenceRejection::Storage))
            .and_then(|text| Ok((bound.normalize(&sparse, &text)?, text)));
        if let Some(authorize) = &bound.authorize_session_only {
            authorize(bound.worker.address())?;
        }
        let (normalized, text) = match normalized {
            Ok(value) => value,
            Err(outcome) => {
                self.commit(vec![SessionFact::InputPreferenceDeclined {
                    request,
                    intent: bound.intent.clone(),
                    outcome,
                }])?;
                return Ok((outcome, None));
            }
        };
        if bound.authorize_session_only.is_some() {
            let (reasoning, trust) = crate::config_hub::ConfigHub::input_defaults_from_text(&text)
                .map_err(io::Error::other)?;
            let mut preferences = sparse;
            preferences.apply(&normalized)?;
            let transaction = Uuid::new_v4();
            // A Session-only change and its acknowledgement share one catalog commit.
            self.commit(vec![
                SessionFact::InputPreferencesPrepared {
                    request: transaction,
                    preferences: preferences.clone(),
                    intent: Some((
                        request,
                        bound.intent.clone(),
                        bound.worker.preference_binding,
                    )),
                },
                SessionFact::InputPreferencesSettled {
                    request: transaction,
                    committed: true,
                    outcome: Some(Applied),
                },
            ])?;
            return Ok((Applied, Some(preferences.resolve(reasoning, trust))));
        }
        let result = self.persist_input_preference(
            config,
            normalized.clone(),
            Some((
                request,
                bound.intent.clone(),
                bound.worker.preference_binding,
            )),
            |text| {
                if bound.normalize(&sparse, text)? != normalized {
                    return Err(PreferenceOutcome::Conflict.into());
                }
                Ok(())
            },
        );
        match result {
            Ok(settings) => Ok((Applied, Some(settings))),
            Err(error) => match self
                .projection
                .preference_outcome(&bound.intent.flow, request)
            {
                PreferenceOutcome::NotFound => Err(error),
                outcome => Ok((outcome, None)),
            },
        }
    }

    pub(crate) fn pending_preference_effect(&self) -> Option<PendingPreferenceEffect> {
        let pending = self.projection.pending_input_preferences.as_ref()?;
        let (client, binding) = pending.client?;
        let (intent, _) = self.projection.preference_receipts.get(&client)?;
        let model = if matches!(
            &intent.edit,
            crate::user_input::preferences::PreferenceEdit::Model(_)
        ) {
            pending.preferences.concrete_model().cloned()
        } else {
            None
        };
        Some(PendingPreferenceEffect {
            request: client,
            flow: intent.flow.clone(),
            binding,
            model,
        })
    }

    fn check_input_config(&self, config: &crate::config_hub::ConfigHub) -> io::Result<()> {
        if self.projection.descriptor.configuration != SessionConfiguration::Atman(config.source())
        {
            return Err(invalid(
                "input preferences require the recorded configuration source",
            ));
        }
        Ok(())
    }

    fn persist_input_preference(
        &mut self,
        config: &crate::config_hub::ConfigHub,
        edit: crate::user_input::preferences::PreferenceEdit,
        intent: Option<(Uuid, PreferenceIntent, Uuid)>,
        validate: impl FnOnce(&str) -> io::Result<()>,
    ) -> io::Result<crate::user_input::preferences::EffectiveInputPreferences> {
        let mut next = self.projection.input_preferences.clone();
        next.apply(&edit)?;
        // The config file can be shared by several Sessions; don't let a client-chosen
        // request ID alias another Session's internal recovery receipt.
        let request = Uuid::new_v4();
        let client_request = intent.as_ref().map(|(id, ..)| *id);
        self.commit(vec![SessionFact::InputPreferencesPrepared {
            request,
            preferences: next.clone(),
            intent,
        }])?;
        match config.set_global_input_preference(request, &edit, validate) {
            Ok((reasoning, trust)) => {
                self.finish_input_preference(config, request, PreferenceOutcome::Applied)?;
                Ok(next.resolve(reasoning, trust))
            }
            Err(global) => {
                if let crate::config_hub::ConfigError::Io(error) = &global
                    && let Some(outcome) = error
                        .get_ref()
                        .and_then(|error| error.downcast_ref::<PreferenceOutcome>())
                {
                    // Validator failures precede the file write, so no commit can be hidden here.
                    self.finish_input_preference(config, request, *outcome)?;
                    return Err((*outcome).into());
                }
                self.reconcile_input_preferences(config)?;
                if client_request
                    .and_then(|id| self.projection.preference_receipts.get(&id))
                    .is_some_and(|(_, outcome)| *outcome == PreferenceOutcome::Applied)
                {
                    let (reasoning, trust) = config.input_defaults().map_err(io::Error::other)?;
                    Ok(next.resolve(reasoning, trust))
                } else {
                    Err(io::Error::other(global))
                }
            }
        }
    }

    pub(crate) fn reconcile_owned_catalog(&mut self) -> io::Result<()> {
        if !self.journal.needs_reconciliation() {
            return Ok(());
        }
        let id = self.projection.descriptor.id;
        let descriptor = self.owner.descriptor.clone();
        let mut projection = None;
        let mut cursor = None;
        let recovered =
            self.journal
                .reconcile_owned(&self.dir.join("events.jsonl"), |receipt, facts| {
                    SessionProjection::replay(&mut projection, id, facts)?;
                    if projection
                        .as_ref()
                        .is_none_or(|state| state.descriptor != descriptor)
                    {
                        return Err(invalid(
                            "Session owner identity changed during reconciliation",
                        ));
                    }
                    cursor = Some(receipt);
                    Ok(())
                })?;
        self.projection =
            projection.ok_or_else(|| invalid("reconciled catalog has no creation"))?;
        self.cursor =
            cursor.ok_or_else(|| invalid("reconciled catalog has no committed boundary"))?;
        if recovered.is_some() {
            self.recovered_tail = recovered;
        }
        self.refresh_projection();
        Ok(())
    }

    pub(crate) fn reconcile_input_preferences(
        &mut self,
        config: &crate::config_hub::ConfigHub,
    ) -> io::Result<()> {
        let Some(pending) = &self.projection.pending_input_preferences else {
            return Ok(());
        };
        let request = pending.transaction;
        let committed = config
            .has_input_preference_receipt(request)
            .map_err(io::Error::other)?;
        self.finish_input_preference(
            config,
            request,
            if committed {
                PreferenceOutcome::Applied
            } else {
                PreferenceOutcome::Rejected(PreferenceRejection::Storage)
            },
        )
    }

    fn finish_input_preference(
        &mut self,
        config: &crate::config_hub::ConfigHub,
        request: Uuid,
        outcome: PreferenceOutcome,
    ) -> io::Result<()> {
        let committed = outcome == PreferenceOutcome::Applied;
        let typed = self
            .projection
            .pending_input_preferences
            .as_ref()
            .is_some_and(|pending| pending.client.is_some())
            .then_some(outcome);
        self.commit(vec![SessionFact::InputPreferencesSettled {
            request,
            committed,
            outcome: typed,
        }])?;
        if committed {
            // The Session's settlement is durable before the cross-file recovery receipt is retired.
            let _ = config.clear_input_preference_receipt(request);
        }
        Ok(())
    }

    fn commit(&mut self, facts: Vec<SessionFact>) -> io::Result<CommitReceipt> {
        let mut candidate = self.projection.clone();
        for fact in &facts {
            candidate.apply(fact.clone())?;
        }
        let cursor = self.journal.commit(&facts)?;
        self.projection = candidate;
        self.cursor = cursor.clone();
        self.refresh_projection();
        Ok(cursor)
    }

    fn refresh_projection(&mut self) {
        self.projection_error = write_projection(
            &self.dir.join("session.json"),
            &self.cursor,
            &self.projection,
        )
        .err();
    }
}

pub struct FlowStore {
    dir: Option<PathBuf>,
    output_store: Arc<crate::tools::tool_output::OutputStore>,
    observed_retention_rejections: u64,
    _owner: Arc<SessionOwner>,
    project: Option<crate::storage::ProjectContext>,
    journal: FlowJournal,
    descriptor: FlowDescriptor,
    state: FlowInstance<AtmanUuid>,
    live_turn_clock: Option<execution::LiveTurnClock>,
    closed: Option<FlowPosition>,
    inbox: Inbox,
    outbox: outbox::Outbox,
    publications: publication::Publications,
    subscriptions: subscription::Subscriptions,
    process_watches: process_watch::ProcessWatches,
    timers: timer::Timers,
    task_scopes: task_scope::TaskScopes,
    watch_replacements: watch_edit::WatchReplacements,
    activation: Option<(launch::Activation, FlowPosition)>,
    workspace: Option<workspace::WorkspaceRequest>,
    completions: completion::Completions,
    checkpoints: context::Checkpoints,
    names: name::Names,
    goals: goal::Goals,
    planning: planning::Planning,
    controls: control::Controls,
    trace: trace::ExecutionTrace,
    history: history::HistoryProgress,
    history_operations: history_operation::HistoryOperations,
    branches: Option<branches::Projection>,
    cursor: FlowPosition,
    projection_error: Option<io::Error>,
    pub recovered_tail: Option<RecoveredTail>,
}

impl FlowStore {
    pub(crate) fn overview_facts(&self) -> FlowOverviewFacts<'_> {
        FlowOverviewFacts {
            cursor: self.cursor(),
            goal: self.goal(),
            planning: self.planning(),
            project_root: self.project().map(|project| project.root()),
            workspace: self.workspace_request(),
        }
    }

    /// Latest timestamped activity from committed facts, independent of filesystem modification time.
    pub fn activity(&self) -> Option<&activity::RecordedActivity> {
        self.journal.activity.as_ref()
    }

    pub fn session_descriptor(&self) -> &SessionDescriptor {
        &self._owner.descriptor
    }

    /// Immutable instance binding; does not follow the container's current project.
    pub fn project(&self) -> Option<&crate::storage::ProjectContext> {
        self.project.as_ref()
    }

    pub fn source_roots(&self) -> crate::source_program::SourceRoots {
        self.session_descriptor().source_roots_for(self.project())
    }

    fn create(
        dir: &Path,
        owner: Arc<SessionOwner>,
        descriptor: FlowDescriptor,
        project: Option<crate::storage::ProjectContext>,
    ) -> io::Result<Self> {
        ensure_dir(&dir.join("artifacts"))?;
        let mut journal = Journal::create(
            &dir.join("events.jsonl"),
            descriptor.address.instance_id.0.0,
        )?;
        let cursor = journal
            .commit(&[FlowFact::Created(Box::new(descriptor.clone()))])?
            .into();
        let journal = FlowJournal {
            backend: FlowJournalBackend::Durable {
                journal,
                directory: dir.to_path_buf(),
            },
            history_only: matches!(descriptor.content, FlowContent::History(_)),
            activity: None,
        };
        Self::initialized(
            Some(dir.to_path_buf()),
            Arc::new(crate::tools::tool_output::OutputStore::at(dir)),
            owner,
            descriptor,
            project,
            journal,
            cursor,
        )
    }

    fn create_transient(
        owner: Arc<SessionOwner>,
        descriptor: FlowDescriptor,
        project: Option<crate::storage::ProjectContext>,
        retention: transient::TransientRetention,
    ) -> io::Result<Self> {
        let outputs = Arc::new(crate::tools::tool_output::OutputStore::memory(
            retention.clone(),
            Default::default(),
        )?);
        let mut journal = FlowJournal {
            backend: FlowJournalBackend::Transient(transient::MemoryJournal::new(retention)),
            history_only: false,
            activity: None,
        };
        let cursor = journal.commit(&[FlowFact::Created(Box::new(descriptor.clone()))])?;
        Self::initialized(None, outputs, owner, descriptor, project, journal, cursor)
    }

    fn initialized(
        dir: Option<PathBuf>,
        output_store: Arc<crate::tools::tool_output::OutputStore>,
        owner: Arc<SessionOwner>,
        descriptor: FlowDescriptor,
        project: Option<crate::storage::ProjectContext>,
        journal: FlowJournal,
        cursor: FlowPosition,
    ) -> io::Result<Self> {
        let state = descriptor
            .content
            .initial_state(descriptor.address.clone())?;
        let inbox = Inbox::new(branches::HistoryHead::initial(
            &descriptor.address,
            cursor.journal_id(),
        ));
        let branches = match (&descriptor.content, &cursor) {
            (FlowContent::Entry(_), FlowPosition::Durable(receipt)) => Some(
                branches::Projection::new(descriptor.address.clone(), receipt.clone())?,
            ),
            _ => None,
        };
        Ok(Self {
            dir,
            output_store,
            observed_retention_rejections: 0,
            _owner: owner,
            project,
            journal,
            descriptor,
            state,
            live_turn_clock: None,
            closed: None,
            inbox,
            outbox: outbox::Outbox::default(),
            publications: publication::Publications::default(),
            subscriptions: subscription::Subscriptions::default(),
            process_watches: process_watch::ProcessWatches::default(),
            timers: timer::Timers::default(),
            task_scopes: task_scope::TaskScopes::default(),
            watch_replacements: watch_edit::WatchReplacements::default(),
            activation: None,
            workspace: None,
            completions: Default::default(),
            checkpoints: Default::default(),
            names: Default::default(),
            goals: Default::default(),
            planning: Default::default(),
            controls: Default::default(),
            trace: Default::default(),
            history: Default::default(),
            history_operations: Default::default(),
            branches,
            cursor,
            projection_error: None,
            recovered_tail: None,
        })
    }

    fn open(
        dir: &Path,
        owner: Arc<SessionOwner>,
        address: &FlowRef,
        project: Option<crate::storage::ProjectContext>,
    ) -> io::Result<Self> {
        let mut replay = replay::FlowReplay::default();
        let (journal, recovered_tail) = Journal::open_with_prefix(
            &dir.join("events.jsonl"),
            address.instance_id.0.0,
            |receipt, facts, prefix| {
                replay.apply_with_prefix(dir, address, receipt.into(), facts, Some(&prefix))
            },
        )?;
        let replay::FlowReplay {
            projection,
            outbox,
            publications,
            subscriptions,
            process_watches,
            timers,
            task_scopes,
            watch_replacements,
            activation,
            workspace,
            closed,
            completions,
            checkpoints,
            names,
            goals,
            planning,
            controls,
            trace,
            history,
            history_operations,
            branches,
            cursor,
            activity,
            context_window: _,
        } = replay;
        let (descriptor, state, inbox) =
            projection.ok_or_else(|| invalid("flow creation was not committed"))?;
        let journal = FlowJournal {
            backend: FlowJournalBackend::Durable {
                journal,
                directory: dir.to_path_buf(),
            },
            history_only: matches!(descriptor.content, FlowContent::History(_)),
            activity,
        };
        let mut store = Self {
            dir: Some(dir.into()),
            output_store: Arc::new(crate::tools::tool_output::OutputStore::at(dir)),
            observed_retention_rejections: 0,
            _owner: owner,
            project,
            journal,
            descriptor,
            state,
            live_turn_clock: None,
            closed,
            inbox,
            outbox,
            publications,
            subscriptions,
            process_watches,
            timers,
            task_scopes,
            watch_replacements,
            activation,
            workspace,
            completions,
            checkpoints,
            names,
            goals,
            planning,
            controls,
            trace,
            history,
            history_operations,
            branches,
            cursor: cursor.ok_or_else(|| invalid("empty flow journal"))?,
            projection_error: None,
            recovered_tail,
        };
        store.refresh_projection();
        Ok(store)
    }

    pub fn directory(&self) -> Option<&Path> {
        self.dir.as_deref()
    }
    pub fn require_directory(&self) -> io::Result<&Path> {
        self.directory()
            .ok_or_else(|| invalid("transient history has no storage directory"))
    }
    pub fn dir(&self) -> io::Result<&Path> {
        self.require_directory()
    }
    pub fn output_store(&self) -> Arc<crate::tools::tool_output::OutputStore> {
        self.output_store.clone()
    }
    pub fn transient_retention(&self) -> Option<&transient::TransientRetention> {
        match &self.journal.backend {
            FlowJournalBackend::Transient(journal) => Some(journal.retention()),
            FlowJournalBackend::Durable { .. } => None,
        }
    }

    /// Freeze an idle history after its owner has drained execution diagnostics.
    pub fn freeze_transient(&mut self) -> io::Result<transient::TransientSnapshot> {
        if matches!(
            self.state.state(),
            InstanceState::Open(InstanceActivity::Active(_))
                | InstanceState::Closing { active: Some(_) }
        ) {
            return Err(invalid(
                "temporary history must have no active invocation before retention",
            ));
        }
        match &mut self.journal.backend {
            FlowJournalBackend::Transient(journal) => journal.freeze(),
            FlowJournalBackend::Durable { .. } => {
                Err(invalid("persistent history does not need retention"))
            }
        }
    }

    pub fn thaw_transient(&mut self, capture: Uuid) -> io::Result<()> {
        match &mut self.journal.backend {
            FlowJournalBackend::Transient(journal) => journal.thaw(capture),
            FlowJournalBackend::Durable { .. } => Err(invalid(
                "persistent history does not have a retention capture",
            )),
        }
    }

    pub(crate) fn transient_frozen(&self) -> bool {
        matches!(&self.journal.backend, FlowJournalBackend::Transient(journal) if journal.frozen())
    }

    pub(crate) fn observe_retention_limit(&mut self) -> io::Result<()> {
        let Some(retention) = self.transient_retention() else {
            return Ok(());
        };
        let rejections = retention.usage().rejections;
        if rejections != self.observed_retention_rejections {
            self.observed_retention_rejections = rejections;
            self.cancel_for_retention_limit()?;
        }
        Ok(())
    }

    pub(crate) fn cancel_for_retention_limit(&mut self) -> io::Result<()> {
        let active = match self.state.state() {
            InstanceState::Open(InstanceActivity::Active(active))
            | InstanceState::Closing {
                active: Some(active),
            } if active.phase != TurnPhase::Cancelling => active,
            _ => return Ok(()),
        };
        self.transition(
            self.state.revision(),
            FlowTransition::PhaseChanged {
                lease: active.lease.clone(),
                phase: TurnPhase::Cancelling,
            },
        )?;
        crate::notify!(
            warn,
            "temporary conversation retention limit reached; execution stopped, retained history remains available"
        );
        Ok(())
    }
    pub fn descriptor(&self) -> &FlowDescriptor {
        &self.descriptor
    }
    pub fn state(&self) -> &FlowInstance<AtmanUuid> {
        &self.state
    }
    pub fn cursor(&self) -> &FlowPosition {
        &self.cursor
    }
    pub fn take_projection_error(&mut self) -> Option<io::Error> {
        self.projection_error.take()
    }

    pub fn inbox_entries(&self) -> &[InboxSummary] {
        self.inbox.entries()
    }

    pub fn pending_inputs(&self) -> impl Iterator<Item = &InputEnvelope> {
        self.inbox.pending()
    }

    pub(crate) fn input_is_pending(&self, id: Uuid) -> bool {
        self.inbox.summary(id).is_some_and(|input| {
            matches!(
                input.acceptance.disposition,
                inbox::InboxDisposition::Pending
            )
        })
    }

    /// Execution preparation excludes held input before reading bodies or resolving scopes.
    pub(crate) fn pending_inputs_at_head(&self) -> impl Iterator<Item = &InputEnvelope> {
        self.inbox.pending_at_head()
    }

    /// Pending entries in delivery order, including their current edit revisions.
    pub fn pending_input_entries(&self) -> impl Iterator<Item = &InboxSummary> {
        self.inbox.pending_entries()
    }

    /// Authenticate the sender before querying an original request receipt.
    pub(crate) fn input_acceptance(
        &self,
        request: &DeliveryRequest,
    ) -> io::Result<Option<Acceptance>> {
        if request.recipient != self.descriptor.address {
            return Err(invalid("delivery targets another flow"));
        }
        self.inbox.previous(request)
    }

    /// Authenticate the sender before this call; authorize only new delivery after checking accepted retries.
    pub fn accept_input(
        &mut self,
        request: DeliveryRequest,
        authorize_new: impl FnOnce(&DeliveryRequest) -> io::Result<()>,
    ) -> io::Result<Acceptance> {
        self.accept_input_with_authored(request, None, false, authorize_new)
    }

    fn accept_input_with_authored(
        &mut self,
        request: DeliveryRequest,
        authored: Option<inbox::AuthoredInputFingerprint>,
        provider_bound: bool,
        authorize_new: impl FnOnce(&DeliveryRequest) -> io::Result<()>,
    ) -> io::Result<Acceptance> {
        if let Some(previous) = self.input_acceptance(&request)? {
            return Ok(previous);
        }
        if !self.state.accepts_input() {
            if matches!(
                self.state.state(),
                InstanceState::Closing { .. } | InstanceState::Closed
            ) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    outbox::RecipientRejected(outbox::DeliveryFailure::RecipientClosed {
                        observed: self.cursor.clone(),
                    }),
                ));
            }
            return Err(invalid("flow does not accept new input"));
        }
        request.validate_source()?;
        request.validate_redirect_turn(&self.state)?;
        if matches!(
            request.delivery,
            inbox::DeliveryMode::CourseCorrect | inbox::DeliveryMode::Redirect
        ) && authored.is_none()
        {
            return Err(invalid(
                "intervention requires the original authored input path",
            ));
        }
        continuation::validate_request(&request, &self.state, self.goals.current())?;
        authorize_new(&request)?;
        self.inbox.validate_head(&request)?;
        let envelope = AcceptedEnvelope {
            id: Uuid::now_v7(),
            accepted_at: chrono::Utc::now(),
            request,
            authored,
            provider_bound,
        };
        let prepared = self.inbox.validate(&envelope)?;
        let mut candidate = self.state.clone();
        let recover = envelope.request.resumes_interruption()
            && matches!(
                candidate.state(),
                InstanceState::Open(atman_rt::InstanceActivity::Interrupted { .. })
            );
        let mut facts = vec![FlowFact::EnvelopeAccepted(Box::new(envelope.clone()))];
        if recover {
            candidate.recover_interrupted().map_err(invalid)?;
            facts.push(FlowFact::Transition(FlowTransition::InterruptionRecovered));
        }
        let receipt = self.journal.commit(&facts)?;
        let acceptance = self.inbox.apply(prepared, receipt.clone());
        if recover {
            self.publish_state(candidate, receipt);
        } else {
            self.cursor = receipt;
        }
        // Inbox bodies stay in the journal and its in-memory projection, not the metadata cache.
        Ok(acceptance)
    }

    /// Apply one authorized transition to a private candidate, then publish it only after durable commit.
    pub fn transition(
        &mut self,
        expected_revision: u64,
        mut transition: FlowTransition,
    ) -> io::Result<FlowPosition> {
        if expected_revision != self.state.revision() {
            return Err(invalid("stale flow state revision"));
        }
        if let FlowTransition::TurnFinished { lease, outcome } = transition {
            return self
                .finish_turn(lease, completion::InvocationResult::Unobserved(outcome))
                .map(|record| record.receipt);
        }
        if matches!(transition, FlowTransition::TurnStarted { .. }) {
            self.validate_turn_admission()?;
        }
        let mut candidate = self.state.clone();
        transition.apply(&mut candidate)?;
        if candidate == self.state {
            return Ok(self.cursor.clone());
        }
        let cursor = self.journal.commit(&[FlowFact::Transition(transition)])?;
        self.publish_state(candidate, cursor.clone());
        Ok(cursor)
    }

    fn publish_state(&mut self, candidate: FlowInstance<AtmanUuid>, cursor: FlowPosition) {
        self.install_state(candidate);
        if matches!(self.state.state(), InstanceState::Closed) {
            self.closed = Some(cursor.clone());
        }
        self.inbox.state_changed(&self.state, &cursor);
        if matches!(
            self.state.state(),
            InstanceState::Closing { .. } | InstanceState::Closed
        ) {
            self.inbox.close(&cursor);
            self.subscriptions.close();
            self.process_watches.close();
            self.timers.close();
            self.task_scopes.close(&cursor);
        }
        self.cursor = cursor;
        self.refresh_projection();
    }

    /// Record loss of an admitted invocation without rerunning its unknown external effects.
    pub fn interrupt_lost_turn(&mut self) -> io::Result<Option<FlowPosition>> {
        let lease = match self.state.state() {
            InstanceState::Open(InstanceActivity::Active(active))
            | InstanceState::Closing {
                active: Some(active),
            } => active.lease.clone(),
            _ => return Ok(None),
        };
        self.transition(
            self.state.revision(),
            FlowTransition::TurnFinished {
                lease,
                outcome: TurnOutcome::Interrupted(Interruption::HostLost),
            },
        )
        .map(Some)
    }

    fn refresh_projection(&mut self) {
        let Some(dir) = &self.dir else {
            return;
        };
        // Source bodies remain in the creation fact; metadata contains only the entry reference.
        let value = serde_json::json!({ "address": self.descriptor.address, "content": self.descriptor.content.summary(), "history": self.history, "creation_request": self.descriptor.creation_request, "created_by": self.descriptor.created_by, "state": self.state.state(), "revision": self.state.revision(), "pauses": self.state.pauses(), "workspace": self.workspace });
        self.projection_error =
            write_projection(&dir.join("flow.json"), &self.cursor, &value).err();
    }
}

fn write_projection(
    path: &Path,
    cursor: &impl Serialize,
    value: &impl Serialize,
) -> io::Result<()> {
    #[derive(Serialize)]
    struct Projection<'a, T, P> {
        schema: u32,
        cursor: &'a P,
        value: &'a T,
    }
    write_json(
        path,
        &Projection {
            schema: 1,
            cursor,
            value,
        },
    )
}

fn write_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(invalid)?;
    crate::platform::atomic_replace(path, &bytes)?;
    sync_parent(path)
}

/// Initialize privately before publishing a directory. The caller owns its namespace lock.
fn initialize_dir(path: &Path, initialize: impl FnOnce(&Path) -> io::Result<()>) -> io::Result<()> {
    if path.try_exists()? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "storage directory already exists",
        ));
    }
    let temporary = path.with_file_name(format!(".prepare-{}", Uuid::now_v7()));
    create_dir(&temporary)?;
    let result = (|| {
        initialize(&temporary)?;
        std::fs::rename(&temporary, path)?;
        sync_parent(path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(temporary);
    }
    result
}

fn create_dir(path: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)?;
    sync_parent(path)
}

fn ensure_dir(path: &Path) -> io::Result<()> {
    if path.is_dir() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        ensure_dir(parent)?;
    }
    match create_dir(path) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => Ok(()),
        result => result,
    }
}

pub(crate) fn invalid(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error)
}

#[cfg(test)]
mod preview_tests {
    #[test]
    fn shared_preview_keeps_public_output_tail_and_word_boundaries() {
        use crate::message::{Message, MessageOrigin};
        let turn = atman_rt::TurnId::now();
        let output = Message::assistant_text(
            turn.clone(),
            format!("old prefix {}\nlast answer", "界".repeat(600)),
        );
        let mut internal = Message::assistant_text(turn, "private rules");
        internal.origin = MessageOrigin::Internal;
        let preview = super::preview_messages(&[output, internal]).unwrap();
        assert!(preview.ends_with("last answer"));
        assert!(!preview.contains("old prefix") && !preview.contains("private rules"));
        assert!(preview.chars().count() <= 512);
    }
}
