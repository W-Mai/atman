//! Receiver-owned flow event subscriptions and atomic inbox delivery.

use std::{
    collections::{BTreeMap, HashMap},
    io,
    num::NonZeroUsize,
};

use atman_rt::{InstanceActivity, InstanceState, TurnPhase};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::branches::HistoryHead;
use super::completion::CommittedCompletion;
use super::inbox::{
    AcceptedEnvelope, DeliveryMode, DeliveryRequest, FlowEventRef, Inbox, InboxPayload,
    SenderIdentity,
};
use super::waiter::{ReplyStatus, ReplyWaiter};
use super::{FlowFact, FlowRef, FlowStore, invalid};
use crate::flow_store::position::FlowPosition;
use crate::message::MessageOrigin;

/// A cursor obtained from an actual source owner, not a caller-selected history offset.
#[derive(Clone, Debug)]
pub struct ObservationAnchor {
    source: FlowRef,
    cursor: FlowPosition,
    closed: bool,
    active_turn: Option<crate::event::TurnId>,
    active_turn_finishing: bool,
}

/// Transport data becomes an owner anchor only inside authenticated runtime coordination.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PeerObservationAnchor {
    source: FlowRef,
    cursor: FlowPosition,
    closed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    active_turn: Option<crate::event::TurnId>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    active_turn_finishing: bool,
}

impl From<ObservationAnchor> for PeerObservationAnchor {
    fn from(anchor: ObservationAnchor) -> Self {
        Self {
            source: anchor.source,
            cursor: anchor.cursor,
            closed: anchor.closed,
            active_turn: anchor.active_turn,
            active_turn_finishing: anchor.active_turn_finishing,
        }
    }
}

impl PeerObservationAnchor {
    pub(crate) fn into_anchor(self) -> ObservationAnchor {
        ObservationAnchor {
            source: self.source,
            cursor: self.cursor,
            closed: self.closed,
            active_turn: self.active_turn,
            active_turn_finishing: self.active_turn_finishing,
        }
    }
}

impl ObservationAnchor {
    pub(super) fn is_closed(&self) -> bool {
        self.closed
    }
    pub fn source(&self) -> &FlowRef {
        &self.source
    }
    pub fn cursor(&self) -> &FlowPosition {
        &self.cursor
    }
    /// Choose the final-answer filter for an interjection reply watcher anchored here.
    /// When the target is currently in an active turn that cannot consume `delivery`
    /// (`NextTurn` during any active turn, or `AtBoundary` once the active turn is already
    /// finishing/cancelling), exclude that in-flight turn so the watcher waits for the turn
    /// that actually processes the interjection.
    pub fn reply_filter(&self, delivery: DeliveryMode) -> FlowEventFilter {
        match (
            delivery,
            self.active_turn.as_ref(),
            self.active_turn_finishing,
        ) {
            (DeliveryMode::NextTurn, Some(turn), _)
            | (DeliveryMode::AtBoundary, Some(turn), true) => {
                FlowEventFilter::AnswersExceptTurn(turn.clone())
            }
            _ => FlowEventFilter::FinalAnswers,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum FlowEventFilter {
    FinalAnswers,
    AnswerContains(String),
    AnswersExceptTurn(crate::event::TurnId),
    TurnCompleted { turn: Option<crate::event::TurnId> },
    InstanceClosed,
}

impl FlowEventFilter {
    fn matches(&self, event: &ObservedEvent) -> bool {
        match (self, event) {
            (Self::InstanceClosed, ObservedEvent::InstanceClosed { .. }) => true,
            (Self::FinalAnswers, ObservedEvent::FinalAnswer { .. }) => true,
            (Self::AnswerContains(text), ObservedEvent::FinalAnswer { message }) => {
                message.text_concat().contains(text)
            }
            (Self::AnswersExceptTurn(turn), ObservedEvent::FinalAnswer { message }) => {
                &message.turn_id != turn
            }
            (Self::TurnCompleted { turn }, ObservedEvent::TurnCompleted { completion }) => turn
                .as_ref()
                .is_none_or(|turn| turn == &completion.completion.lease.turn),
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionPurpose {
    Watcher,
    SpawnResult,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct FlowSubscription {
    pub id: Uuid,
    pub source: FlowRef,
    pub filter: FlowEventFilter,
    pub once: bool,
    pub purpose: SubscriptionPurpose,
    /// Optional receiver-side deadline for a watcher; result routes have no implicit expiry.
    pub expires_at: Option<DateTime<Utc>>,
    /// An exact one-shot completion can belong to an existing continuation.
    pub reply: Option<ReplyWaiter>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionStatus {
    Active,
    Matched,
    Cancelled,
    Expired,
    SourceClosed,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SubscriptionRecord {
    pub subscription: FlowSubscription,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_head: Option<HistoryHead>,
    pub registered_at: DateTime<Utc>,
    pub started_after: FlowPosition,
    pub cursor: u64,
    pub status: SubscriptionStatus,
}

/// Proof obtained from a live recipient owner. Callers cannot manufacture it from serialized data.
#[derive(Clone, Debug)]
pub struct ResultSubscriptionProof(pub(super) ResultRegistration);

/// Transport proof installed only by authenticated original-owner coordination.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PeerResultSubscriptionProof(ResultRegistration);

impl From<ResultSubscriptionProof> for PeerResultSubscriptionProof {
    fn from(proof: ResultSubscriptionProof) -> Self {
        Self(proof.0)
    }
}

impl PeerResultSubscriptionProof {
    pub(crate) fn into_proof(self) -> ResultSubscriptionProof {
        ResultSubscriptionProof(self.0)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(super) struct ResultRegistration {
    pub recipient: FlowRef,
    pub record: SubscriptionRecord,
    pub completion: Option<SubscriptionRecord>,
    pub receipt: FlowPosition,
}

/// Source-authenticated page of final answers, entry completions, and closure; private context is absent.
#[derive(Clone, Debug)]
pub struct FlowEventPage {
    source: FlowRef,
    after: u64,
    through: u64,
    records: Vec<(FlowPosition, ObservedEvent)>,
}

#[derive(Clone, Copy)]
enum SelectedEvent {
    Answer(Uuid),
    Completion,
    Closed,
}

/// Original observable positions with independent bounded reads; no execution owner is created.
pub(crate) struct EventPagePlan {
    source: FlowRef,
    directory: std::path::PathBuf,
    after: u64,
    selected: Vec<(FlowPosition, SelectedEvent)>,
    journal: crate::event_log::journal::CapturedJournal,
    maximum: usize,
}

impl EventPagePlan {
    pub(crate) fn prepare(self) -> io::Result<FlowEventPage> {
        let mut remaining = self.maximum;
        let mut records = Vec::with_capacity(self.selected.len());
        for (index, (receipt, selected)) in self.selected.into_iter().enumerate() {
            let event = match selected {
                SelectedEvent::Closed => ObservedEvent::InstanceClosed {
                    receipt: receipt.clone(),
                },
                SelectedEvent::Answer(id) => {
                    let batch = self.journal.read::<FlowFact>(index)?;
                    let facts = super::images::resolve(&self.directory, &batch.facts)?;
                    let mut message = facts
                        .into_iter()
                        .find_map(|fact| match fact {
                            FlowFact::MessagePublished(publication) if publication.id == id => {
                                Some(publication.message)
                            }
                            _ => None,
                        })
                        .ok_or_else(|| {
                            invalid("observed publication is absent from its captured batch")
                        })?;
                    super::images::messages(std::slice::from_mut(&mut message), &mut |source| {
                        super::source_capture::inline_full_image(source, &mut remaining)
                    })?;
                    ObservedEvent::FinalAnswer { message }
                }
                SelectedEvent::Completion => {
                    let batch = self.journal.read::<FlowFact>(index)?;
                    let completion = batch
                        .facts
                        .into_iter()
                        .find_map(|fact| match fact {
                            FlowFact::TurnCompleted(completion) => Some(*completion),
                            _ => None,
                        })
                        .ok_or_else(|| {
                            invalid("observed completion is absent from its captured batch")
                        })?;
                    ObservedEvent::TurnCompleted {
                        completion: CommittedCompletion {
                            completion,
                            receipt: receipt.clone(),
                        },
                    }
                }
            };
            records.push((receipt, event));
        }
        Ok(FlowEventPage {
            source: self.source,
            after: self.after,
            through: records
                .last()
                .map_or(self.after, |(receipt, _)| receipt.sequence()),
            records,
        })
    }
}

/// Typed published-event data; deserializing it never creates an authenticated source page.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PeerFlowEventPage {
    source: FlowRef,
    after: u64,
    through: u64,
    records: Vec<(FlowPosition, ObservedEvent)>,
}

impl From<FlowEventPage> for PeerFlowEventPage {
    fn from(page: FlowEventPage) -> Self {
        Self {
            source: page.source,
            after: page.after,
            through: page.through,
            records: page.records,
        }
    }
}

impl PeerFlowEventPage {
    pub(crate) fn after(&self) -> u64 {
        self.after
    }
    pub(crate) fn source(&self) -> &FlowRef {
        &self.source
    }
    pub(crate) fn into_page(self) -> FlowEventPage {
        FlowEventPage {
            source: self.source,
            after: self.after,
            through: self.through,
            records: self.records,
        }
    }
}

impl FlowEventPage {
    pub fn through(&self) -> u64 {
        self.through
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct SubscriptionMatch {
    id: Uuid,
    purpose: SubscriptionPurpose,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ObservedEvent {
    FinalAnswer { message: crate::message::Message },
    TurnCompleted { completion: CommittedCompletion },
    InstanceClosed { receipt: FlowPosition },
}

impl ObservedEvent {
    fn validate_history(&self, anchor: &FlowPosition) -> io::Result<()> {
        let receipt = match self {
            Self::FinalAnswer { .. } => return Ok(()),
            Self::TurnCompleted { completion } => &completion.receipt,
            Self::InstanceClosed { receipt } => receipt,
        };
        if !anchor.same_history(receipt) {
            return Err(invalid(
                "observation belongs to another retained source history",
            ));
        }
        Ok(())
    }

    fn name(&self) -> &'static str {
        match self {
            Self::FinalAnswer { .. } => "final_answer",
            Self::TurnCompleted { .. } => "turn_completed",
            Self::InstanceClosed { .. } => "instance_closed",
        }
    }

    fn validate_source(&self, source: &FlowEventRef) -> io::Result<()> {
        let valid = match self {
            Self::FinalAnswer { message } => message.origin == MessageOrigin::FinalAnswer,
            Self::InstanceClosed { receipt } => {
                receipt.journal_id() == source.flow.instance_id.0.0
                    && receipt.sequence() == source.sequence
            }
            Self::TurnCompleted { completion } => {
                completion.completion.lease.flow == source.flow
                    && completion.receipt.journal_id() == source.flow.instance_id.0.0
                    && completion.receipt.sequence() == source.sequence
            }
        };
        if valid {
            Ok(())
        } else {
            Err(invalid("observation does not match its source fact"))
        }
    }
}

#[derive(Deserialize, Serialize)]
struct EventNotification {
    subscriptions: Vec<SubscriptionMatch>,
    #[serde(flatten)]
    event: ObservedEvent,
}

pub(super) fn watcher_matches(content: &serde_json::Value) -> io::Result<Vec<Uuid>> {
    #[derive(Deserialize)]
    struct Reasons {
        subscriptions: Vec<SubscriptionMatch>,
    }
    Ok(Reasons::deserialize(content)
        .map_err(invalid)?
        .subscriptions
        .into_iter()
        .filter(|reason| reason.purpose == SubscriptionPurpose::Watcher)
        .map(|reason| reason.id)
        .collect())
}

pub(crate) fn is_watcher_notification(envelope: &AcceptedEnvelope) -> bool {
    match &envelope.request.payload {
        InboxPayload::Watcher { .. } | InboxPayload::ProcessEvent { .. } => true,
        InboxPayload::Timer { purpose, .. } => *purpose == super::inbox::TimerPurpose::WatchExpiry,
        InboxPayload::FlowEvent { content, .. } => {
            serde_json::from_value::<EventNotification>(content.clone()).is_ok_and(|notification| {
                notification
                    .subscriptions
                    .iter()
                    .any(|reason| reason.purpose == SubscriptionPurpose::Watcher)
            })
        }
        _ => false,
    }
}

pub(crate) fn completion_notification(
    envelope: &AcceptedEnvelope,
) -> io::Result<CommittedCompletion> {
    let InboxPayload::FlowEvent {
        source,
        event,
        content,
    } = &envelope.request.payload
    else {
        return Err(invalid("reply does not contain a source completion"));
    };
    let notification: EventNotification =
        serde_json::from_value(content.clone()).map_err(invalid)?;
    notification.event.validate_source(source)?;
    if event != notification.event.name() {
        return Err(invalid("reply event type disagrees with its content"));
    }
    match notification.event {
        ObservedEvent::TurnCompleted { completion } => {
            completion.receipt.require_durable()?;
            Ok(completion)
        }
        _ => Err(invalid("reply is not an entry completion")),
    }
}

fn event_request_id(source: &FlowEventRef, head: Option<&HistoryHead>) -> io::Result<Uuid> {
    let mut digest = Sha256::new();
    digest.update(b"atman.flow.observation");
    digest.update(source.flow.session_id.0.as_bytes());
    digest.update(source.flow.instance_id.0.0.as_bytes());
    digest.update(source.sequence.to_be_bytes());
    digest.update(source.index.to_be_bytes());
    if let Some(head) = head.filter(|head| head.version.get() != 0) {
        digest.update(b"\0history-head\0");
        digest.update(serde_json::to_vec(head).map_err(invalid)?);
    }
    Ok(Uuid::from_bytes(
        digest.finalize()[..16].try_into().expect("digest prefix"),
    ))
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Observation {
    pub source: FlowRef,
    pub observed_at: DateTime<Utc>,
    pub through: u64,
    pub source_closed: Option<FlowPosition>,
    pub updates: Vec<(Uuid, SubscriptionStatus)>,
    pub envelopes: Vec<AcceptedEnvelope>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct FlowWatchExpiry {
    pub at: DateTime<Utc>,
    pub envelopes: Vec<AcceptedEnvelope>,
}

#[derive(Default)]
pub(super) struct Subscriptions {
    records: BTreeMap<Uuid, SubscriptionRecord>,
    // No subsequently registered subscription can backfill an already observed source position.
    observed: HashMap<FlowRef, u64>,
}

impl Subscriptions {
    fn initial_cursor(&self, subscription: &FlowSubscription, anchor: &FlowPosition) -> u64 {
        // Watchers may linearize after concurrent recipient progress. Internal result
        // routes retain their exact anchor so admission cannot skip a required result.
        if subscription.purpose == SubscriptionPurpose::Watcher && subscription.reply.is_none() {
            anchor.sequence().max(
                self.observed
                    .get(&subscription.source)
                    .copied()
                    .unwrap_or(0),
            )
        } else {
            anchor.sequence()
        }
    }

    pub(super) fn registration(
        &self,
        subscription: FlowSubscription,
        anchor: &ObservationAnchor,
        head: HistoryHead,
    ) -> SubscriptionRecord {
        SubscriptionRecord {
            history_head: Some(head),
            cursor: self.initial_cursor(&subscription, &anchor.cursor),
            subscription,
            registered_at: Utc::now(),
            started_after: anchor.cursor.clone(),
            status: SubscriptionStatus::Active,
        }
    }

    pub(super) fn values(&self) -> impl Iterator<Item = &SubscriptionRecord> {
        self.records.values()
    }

    pub fn contains(&self, id: Uuid) -> bool {
        self.records.contains_key(&id)
    }

    pub fn register(&mut self, record: SubscriptionRecord, inbox: &Inbox) -> io::Result<()> {
        self.validate_registration(&record, inbox)?;
        self.records.insert(record.subscription.id, record);
        Ok(())
    }

    pub(super) fn validate_registration(
        &self,
        record: &SubscriptionRecord,
        inbox: &Inbox,
    ) -> io::Result<()> {
        inbox.head().validate_write(record.history_head.as_ref())?;
        if record.subscription.id.is_nil()
            || record.started_after.journal_id() != record.subscription.source.instance_id.0.0
            || record.started_after.sequence() == 0
            || record.cursor != self.initial_cursor(&record.subscription, &record.started_after)
            || record.status != SubscriptionStatus::Active
            || self.records.contains_key(&record.subscription.id)
            || record.subscription.expires_at.is_some_and(|at| {
                at <= record.registered_at
                    || record.subscription.purpose != SubscriptionPurpose::Watcher
                    || record.subscription.reply.is_some()
            })
            || self
                .observed
                .get(&record.subscription.source)
                .is_some_and(|cursor| *cursor > record.cursor)
            || matches!(&record.subscription.filter, FlowEventFilter::AnswerContains(text) if text.is_empty())
        {
            return Err(invalid("invalid or stale flow subscription"));
        }
        if let Some(reply) = &record.subscription.reply {
            if !record.subscription.once
                || !matches!(
                    record.subscription.filter,
                    FlowEventFilter::TurnCompleted { turn: Some(_) }
                )
                || reply.sender != SenderIdentity::Flow(record.subscription.source.clone())
                || self.records.values().any(|existing| {
                    existing.status == SubscriptionStatus::Active
                        && existing.subscription.source == record.subscription.source
                        && existing.subscription.filter == record.subscription.filter
                        && existing
                            .subscription
                            .reply
                            .as_ref()
                            .is_some_and(|old| old.correlation != reply.correlation)
                })
            {
                return Err(invalid(
                    "a source completion cannot belong to conflicting reply waiters",
                ));
            }
        }
        Ok(())
    }

    pub fn validate_reply(
        record: &SubscriptionRecord,
        inbox: &Inbox,
        recipient: &FlowRef,
    ) -> io::Result<()> {
        if let Some(reply) = &record.subscription.reply
            && (reply.lease.flow != *recipient
                || !inbox
                    .waiters
                    .get(reply.correlation)
                    .is_some_and(|registered| {
                        registered.waiter == *reply && registered.status == ReplyStatus::Pending
                    }))
        {
            return Err(invalid(
                "completion subscription has no live matching reply registration",
            ));
        }
        Ok(())
    }

    pub fn cancel(
        &mut self,
        id: Uuid,
        inbox: &mut Inbox,
        receipt: &FlowPosition,
    ) -> io::Result<()> {
        let record = self
            .records
            .get_mut(&id)
            .ok_or_else(|| invalid("subscription does not exist"))?;
        if record.status != SubscriptionStatus::Active {
            return Err(invalid("subscription is no longer active"));
        }
        record.status = SubscriptionStatus::Cancelled;
        let correlation = record
            .subscription
            .reply
            .as_ref()
            .map(|reply| reply.correlation);
        if let Some(correlation) = correlation {
            self.cancel_unrouted_reply(correlation, inbox, receipt);
        }
        Ok(())
    }

    fn cancel_unrouted_reply(&self, correlation: Uuid, inbox: &mut Inbox, receipt: &FlowPosition) {
        if !self.records.values().any(|record| {
            record.status == SubscriptionStatus::Active
                && record
                    .subscription
                    .reply
                    .as_ref()
                    .is_some_and(|reply| reply.correlation == correlation)
        }) && !inbox
            .pending()
            .any(|envelope| envelope.request.correlation == Some(correlation))
            && inbox
                .waiters
                .get(correlation)
                .is_some_and(|record| record.status == ReplyStatus::Pending)
        {
            inbox.invalidate();
            inbox.waiters.cancel(correlation, receipt.clone());
        }
    }

    pub fn close(&mut self) {
        for record in self.records.values_mut() {
            if record.status == SubscriptionStatus::Active {
                record.status = SubscriptionStatus::Cancelled;
            }
        }
    }

    fn expiry_requests(&self, recipient: &FlowRef, at: DateTime<Utc>) -> Vec<DeliveryRequest> {
        self.records
            .values()
            .filter(|record| record.status == SubscriptionStatus::Active)
            .filter_map(|record| {
                let due_at = record
                    .subscription
                    .expires_at
                    .filter(|expiry| *expiry <= at)?;
                Some(DeliveryRequest {
                    expected_head: record.history_head.clone(),
                    request_id: record.subscription.id,
                    sender: SenderIdentity::Host(recipient.instance_id.0.0),
                    recipient: recipient.clone(),
                    delivery: DeliveryMode::AtBoundary,
                    cause: None,
                    correlation: None,
                    scope: None,
                    payload: InboxPayload::Timer {
                        timer: record.subscription.id,
                        due_at,
                        purpose: super::inbox::TimerPurpose::WatchExpiry,
                        content: serde_json::json!({
                            "kind": "flow_watch_expired",
                            "source": record.subscription.source,
                            "filter": record.subscription.filter,
                        }),
                    },
                })
            })
            .collect()
    }

    pub fn validate_expiry(
        &self,
        expiry: &FlowWatchExpiry,
        inbox: &Inbox,
        recipient: &FlowRef,
    ) -> io::Result<Vec<super::inbox::PreparedInput>> {
        let mut prepared = Vec::new();
        let expected = self.expiry_requests(recipient, expiry.at);
        if expected.is_empty()
            || expected
                != expiry
                    .envelopes
                    .iter()
                    .map(|envelope| envelope.request.clone())
                    .collect::<Vec<_>>()
        {
            return Err(invalid("invalid flow watch expiry batch"));
        }
        let mut identities = std::collections::HashSet::new();
        for envelope in &expiry.envelopes {
            if !identities.insert(envelope.id) {
                return Err(invalid("duplicate message identity in expiry batch"));
            }
            prepared.push(
                inbox.validate_registered_notification(
                    envelope,
                    self.records[&envelope.request.request_id]
                        .history_head
                        .as_ref(),
                )?,
            );
        }
        Ok(prepared)
    }

    pub fn apply_expiry(
        &mut self,
        expiry: FlowWatchExpiry,
        inbox: &mut Inbox,
        receipt: &FlowPosition,
        prepared: Vec<super::inbox::PreparedInput>,
    ) {
        for (envelope, prepared) in expiry.envelopes.into_iter().zip(prepared) {
            self.records
                .get_mut(&envelope.request.request_id)
                .expect("validated flow expiry")
                .status = SubscriptionStatus::Expired;
            inbox.apply(prepared, receipt.clone());
        }
    }

    pub fn validate(
        &self,
        observation: &Observation,
        inbox: &Inbox,
        recipient: &FlowRef,
    ) -> io::Result<Vec<super::inbox::PreparedInput>> {
        let mut prepared = Vec::new();
        if self
            .observed
            .get(&observation.source)
            .is_some_and(|cursor| *cursor >= observation.through)
            || observation.updates.is_empty()
            || observation.source_closed.as_ref().is_some_and(|receipt| {
                receipt.journal_id() != observation.source.instance_id.0.0
                    || receipt.sequence() != observation.through
            })
        {
            return Err(invalid("duplicate or empty source observation"));
        }
        let records: Vec<_> = self
            .records
            .values()
            .filter(|record| {
                record.subscription.source == observation.source
                    && record.status == SubscriptionStatus::Active
                    && record.cursor < observation.through
            })
            .collect();
        let mut updates: BTreeMap<_, _> = records
            .iter()
            .map(|record| (record.subscription.id, SubscriptionStatus::Active))
            .collect();
        let mut messages = std::collections::HashSet::new();
        let mut events = std::collections::HashSet::new();
        let mut last_sequence = self.observed.get(&observation.source).copied().unwrap_or(0);
        let mut remaining = observation.envelopes.as_slice();
        while let Some(envelope) = remaining.first() {
            let InboxPayload::FlowEvent {
                source,
                event,
                content,
            } = &envelope.request.payload
            else {
                return Err(invalid("observation requires a source event"));
            };
            if source.flow != observation.source
                || source.sequence > observation.through
                || source.sequence <= last_sequence
                || source.index != 0
            {
                return Err(invalid("invalid observation source order"));
            }
            let notification: EventNotification =
                serde_json::from_value(content.clone()).map_err(invalid)?;
            notification.event.validate_source(source)?;
            if let ObservedEvent::InstanceClosed { receipt } = &notification.event
                && observation.source_closed.as_ref() != Some(receipt)
            {
                return Err(invalid(
                    "closure notification does not match the observed closure",
                ));
            }
            if event != notification.event.name() {
                return Err(invalid("observation event type does not match its content"));
            }
            let requests = notification_requests(
                &records,
                source,
                &notification.event,
                observation.observed_at,
                recipient,
                &mut updates,
            )?;
            if requests.is_empty() || requests.len() > remaining.len() {
                return Err(invalid("observation has incomplete history groups"));
            }
            let (group, rest) = remaining.split_at(requests.len());
            for (envelope, expected) in group.iter().zip(requests) {
                if envelope.request != expected
                    || !messages.insert(envelope.id)
                    || !events.insert(envelope.request.request_id)
                {
                    return Err(invalid("observation reasons do not match subscriptions"));
                }
                prepared.push(
                    inbox.validate_registered_notification(
                        envelope,
                        expected.expected_head.as_ref(),
                    )?,
                );
            }
            last_sequence = source.sequence;
            remaining = rest;
        }
        if observation.source_closed.is_some() {
            retire_closed_source(&records, observation.observed_at, &mut updates);
        }
        if observation.updates != updates.into_iter().collect::<Vec<_>>() {
            return Err(invalid("observation cursor updates are incomplete"));
        }
        Ok(prepared)
    }

    pub fn apply(
        &mut self,
        observation: &Observation,
        inbox: &mut Inbox,
        receipt: &FlowPosition,
        prepared: Vec<super::inbox::PreparedInput>,
    ) {
        for (id, status) in &observation.updates {
            let record = self.records.get_mut(id).expect("validated subscription");
            record.cursor = observation.through;
            record.status = *status;
        }
        self.observed
            .insert(observation.source.clone(), observation.through);
        for input in prepared {
            inbox.apply(input, receipt.clone());
        }
        for (id, status) in &observation.updates {
            if *status == SubscriptionStatus::SourceClosed
                && let Some(reply) = &self.records[id].subscription.reply
            {
                self.cancel_unrouted_reply(reply.correlation, inbox, receipt);
            }
        }
    }
}

/// Writer and replay derive identical complete origin groups for each source event.
fn notification_requests(
    records: &[&SubscriptionRecord],
    source: &FlowEventRef,
    event: &ObservedEvent,
    observed_at: DateTime<Utc>,
    recipient: &FlowRef,
    updates: &mut BTreeMap<Uuid, SubscriptionStatus>,
) -> io::Result<Vec<DeliveryRequest>> {
    let mut groups = BTreeMap::<u64, Vec<&SubscriptionRecord>>::new();
    for record in records {
        if record.cursor < source.sequence
            && updates[&record.subscription.id] == SubscriptionStatus::Active
            && record
                .subscription
                .expires_at
                .is_none_or(|expiry| observed_at < expiry)
            && record.subscription.filter.matches(event)
        {
            event.validate_history(&record.started_after)?;
            if record.subscription.once || matches!(event, ObservedEvent::InstanceClosed { .. }) {
                updates.insert(record.subscription.id, SubscriptionStatus::Matched);
            }
            // Versions are unique within this recipient; absent legacy heads belong to zero.
            groups
                .entry(
                    record
                        .history_head
                        .as_ref()
                        .map_or(0, |head| head.version.get()),
                )
                .or_default()
                .push(record);
        }
    }
    groups
        .into_values()
        .map(|records| {
            let head = records
                .iter()
                .find_map(|record| record.history_head.clone());
            let correlation = records.iter().find_map(|record| {
                record
                    .subscription
                    .reply
                    .as_ref()
                    .map(|reply| reply.correlation)
            });
            Ok(DeliveryRequest {
                request_id: event_request_id(source, head.as_ref())?,
                expected_head: head,
                sender: SenderIdentity::Flow(source.flow.clone()),
                recipient: recipient.clone(),
                delivery: DeliveryMode::AtBoundary,
                cause: Some(source.clone()),
                correlation,
                scope: None,
                payload: InboxPayload::FlowEvent {
                    source: source.clone(),
                    event: event.name().into(),
                    content: serde_json::to_value(EventNotification {
                        subscriptions: records
                            .iter()
                            .map(|record| SubscriptionMatch {
                                id: record.subscription.id,
                                purpose: record.subscription.purpose,
                            })
                            .collect(),
                        event: event.clone(),
                    })
                    .map_err(invalid)?,
                },
            })
        })
        .collect()
}

fn retire_closed_source(
    records: &[&SubscriptionRecord],
    observed_at: DateTime<Utc>,
    updates: &mut BTreeMap<Uuid, SubscriptionStatus>,
) {
    for record in records {
        if updates[&record.subscription.id] == SubscriptionStatus::Active
            && record
                .subscription
                .expires_at
                .is_none_or(|expiry| observed_at < expiry)
        {
            updates.insert(record.subscription.id, SubscriptionStatus::SourceClosed);
        }
    }
}

impl FlowStore {
    pub fn result_subscription_proof(
        &self,
        id: Uuid,
        completion_id: Option<Uuid>,
    ) -> io::Result<ResultSubscriptionProof> {
        let record = self
            .subscriptions
            .records
            .get(&id)
            .ok_or_else(|| invalid("result subscription is not registered"))?;
        if !self.state.accepts_input()
            || record.status != SubscriptionStatus::Active
            || record.subscription.purpose != SubscriptionPurpose::SpawnResult
            || !matches!(
                record.subscription.filter,
                FlowEventFilter::FinalAnswers | FlowEventFilter::AnswersExceptTurn(_)
            )
            || record.subscription.once
            || record.subscription.reply.is_some()
        {
            return Err(invalid(
                "result subscription is not an active continuing answer route",
            ));
        }
        let completion = completion_id
            .map(|id| {
                let completion = self
                    .subscriptions
                    .records
                    .get(&id)
                    .ok_or_else(|| invalid("completion route is not registered"))?;
                if completion.status != SubscriptionStatus::Active
                    || completion.subscription.source != record.subscription.source
                    || completion.subscription.purpose != SubscriptionPurpose::SpawnResult
                    || completion.subscription.reply.is_none()
                {
                    return Err(invalid(
                        "completion route is not an active correlated subscription",
                    ));
                }
                Subscriptions::validate_reply(completion, &self.inbox, &self.descriptor.address)?;
                Ok(completion.clone())
            })
            .transpose()?;
        Ok(ResultSubscriptionProof(ResultRegistration {
            recipient: self.descriptor.address.clone(),
            record: record.clone(),
            completion,
            receipt: self.cursor.clone(),
        }))
    }
    pub fn observation_anchor(&self) -> ObservationAnchor {
        let (active_turn, active_turn_finishing) = match self.state.state() {
            InstanceState::Open(InstanceActivity::Active(active)) => (
                Some(active.lease.turn.clone()),
                matches!(active.phase, TurnPhase::Finishing | TurnPhase::Cancelling),
            ),
            _ => (None, false),
        };
        ObservationAnchor {
            source: self.descriptor.address.clone(),
            cursor: self.cursor.clone(),
            closed: matches!(self.state.state(), InstanceState::Closed),
            active_turn,
            active_turn_finishing,
        }
    }

    pub(crate) fn observable_sequence(&self) -> u64 {
        self.published_messages()
            .iter()
            .filter(|record| record.is_shared_final())
            .map(|record| record.receipt.sequence())
            .chain(
                self.completions()
                    .iter()
                    .map(|record| record.receipt.sequence()),
            )
            .chain(self.closed.iter().map(|position| position.sequence()))
            .max()
            .unwrap_or(0)
    }

    /// Read a bounded page without reopening a journal or observing private branch output.
    pub fn events_after(&mut self, after: u64, limit: NonZeroUsize) -> io::Result<FlowEventPage> {
        let selected = self.select_events(after, limit)?;
        let records = selected
            .into_iter()
            .map(|(receipt, selected)| {
                let event = match selected {
                    SelectedEvent::Closed => ObservedEvent::InstanceClosed {
                        receipt: receipt.clone(),
                    },
                    SelectedEvent::Completion => ObservedEvent::TurnCompleted {
                        completion: self
                            .completions()
                            .iter()
                            .find(|record| record.receipt == receipt)
                            .cloned()
                            .ok_or_else(|| invalid("observed completion disappeared"))?,
                    },
                    SelectedEvent::Answer(id) => ObservedEvent::FinalAnswer {
                        message: self
                            .published_message(id)?
                            .ok_or_else(|| invalid("observed publication disappeared"))?
                            .publication
                            .message,
                    },
                };
                Ok((receipt, event))
            })
            .collect::<io::Result<Vec<_>>>()?;
        Ok(FlowEventPage {
            source: self.descriptor.address.clone(),
            after,
            through: records
                .last()
                .map_or(after, |(receipt, _)| receipt.sequence()),
            records,
        })
    }

    pub(crate) fn capture_events_plan(
        &self,
        after: u64,
        limit: NonZeroUsize,
        maximum: usize,
    ) -> io::Result<EventPagePlan> {
        let mut selected = self.select_events(after, limit)?;
        let receipts = selected
            .iter()
            .map(|(receipt, _)| receipt.require_durable().cloned())
            .collect::<io::Result<Vec<_>>>()?;
        let journal = self.journal.capture_durable_batches(
            self.cursor().require_durable()?,
            &receipts,
            maximum,
        )?;
        // A capacity boundary can end a page only between original complete source records.
        selected.truncate(journal.len());
        Ok(EventPagePlan {
            source: self.descriptor.address.clone(),
            directory: self.dir()?.to_owned(),
            after,
            selected,
            journal,
            maximum,
        })
    }

    fn select_events(
        &self,
        after: u64,
        limit: NonZeroUsize,
    ) -> io::Result<Vec<(FlowPosition, SelectedEvent)>> {
        if after > self.cursor.sequence() {
            return Err(invalid("source cursor is ahead of its journal"));
        }
        let publications = self.published_messages();
        let mut answers = publications
            [publications.partition_point(|p| p.receipt.sequence() <= after)..]
            .iter()
            .filter(|record| record.is_shared_final())
            .map(|record| (record.receipt.clone(), SelectedEvent::Answer(record.id)))
            .peekable();
        let completions = self.completions();
        let mut completions = completions
            [completions.partition_point(|p| p.receipt.sequence() <= after)..]
            .iter()
            .map(|record| (record.receipt.clone(), SelectedEvent::Completion))
            .peekable();
        let records: Vec<_> = std::iter::from_fn(|| match (answers.peek(), completions.peek()) {
            (Some((a, _)), Some((b, _))) if a.sequence() < b.sequence() => answers.next(),
            (Some(_), None) => answers.next(),
            (_, Some(_)) => completions.next(),
            (None, None) => None,
        })
        .chain(
            self.closed
                .iter()
                .filter(|receipt| receipt.sequence() > after)
                .map(|receipt| (receipt.clone(), SelectedEvent::Closed)),
        )
        .take(limit.get())
        .collect();
        Ok(records)
    }

    pub fn flow_subscriptions(&self) -> impl Iterator<Item = &SubscriptionRecord> {
        self.subscriptions.records.values()
    }

    /// The trusted host checks watch authority before registration, then activates a prepared source.
    pub fn subscribe_events(
        &mut self,
        subscription: FlowSubscription,
        anchor: &ObservationAnchor,
    ) -> io::Result<FlowPosition> {
        if subscription.source != anchor.source {
            return Err(invalid("subscription anchor belongs to another source"));
        }
        if let Some(previous) = self.subscriptions.records.get(&subscription.id) {
            return if previous.subscription == subscription
                && previous.started_after == anchor.cursor
            {
                Ok(self.cursor.clone())
            } else {
                Err(invalid(
                    "subscription identity conflicts with recorded registration",
                ))
            };
        }
        if !self.state.accepts_input() {
            return Err(invalid("recipient cannot register subscriptions"));
        }
        if anchor.closed {
            return Err(invalid(
                "cannot register a new subscription to a closed source",
            ));
        }
        if self.process_watches.contains(subscription.id) {
            return Err(invalid("watcher identity is already assigned to a process"));
        }
        let record = self
            .subscriptions
            .registration(subscription, anchor, self.history_head());
        self.subscriptions
            .validate_registration(&record, &self.inbox)?;
        let mut facts = Vec::new();
        if let Some(reply) = &record.subscription.reply {
            if reply.lease.flow != self.descriptor.address {
                return Err(invalid("reply waiter belongs to another flow"));
            }
            if let Some(existing) = self.inbox.waiters.get(reply.correlation) {
                if existing.waiter != *reply || existing.status != ReplyStatus::Pending {
                    return Err(invalid(
                        "reply waiter conflicts with completion subscription",
                    ));
                }
            } else {
                self.inbox.validate_waiter(&self.state, reply)?;
                facts.push(FlowFact::ReplyWaiterRegistered(Box::new(reply.clone())));
            }
        }
        facts.push(FlowFact::FlowSubscribed(Box::new(record.clone())));
        FlowFact::validate_batch(&facts)?;
        let receipt = self.journal.commit(&facts)?;
        if let FlowFact::ReplyWaiterRegistered(reply) = &facts[0] {
            self.inbox.invalidate();
            self.inbox
                .waiters
                .register(reply.as_ref().clone(), receipt.clone());
        }
        self.subscriptions
            .records
            .insert(record.subscription.id, record);
        self.cursor = receipt.clone();
        Ok(receipt)
    }

    pub fn unsubscribe_events(&mut self, id: Uuid) -> io::Result<FlowPosition> {
        let record = self
            .subscriptions
            .records
            .get(&id)
            .ok_or_else(|| invalid("subscription does not exist"))?;
        if record.status != SubscriptionStatus::Active {
            return Ok(self.cursor.clone());
        }
        let receipt = self.journal.commit(&[FlowFact::FlowUnsubscribed(id)])?;
        self.subscriptions.cancel(id, &mut self.inbox, &receipt)?;
        self.cursor = receipt.clone();
        Ok(receipt)
    }

    /// Expiry and its notification share one commit and do not remove previously accepted input.
    pub fn expire_flow_watches(&mut self, at: DateTime<Utc>) -> io::Result<FlowPosition> {
        if !self.state.accepts_input() {
            return Err(invalid("recipient cannot expire flow watches"));
        }
        let envelopes = self
            .subscriptions
            .expiry_requests(&self.descriptor.address, at)
            .into_iter()
            .map(|request| AcceptedEnvelope {
                id: Uuid::now_v7(),
                accepted_at: at,
                authored: None,
                provider_bound: false,
                request,
            })
            .collect::<Vec<_>>();
        if envelopes.is_empty() {
            return Ok(self.cursor.clone());
        }
        let expiry = FlowWatchExpiry { at, envelopes };
        let prepared =
            self.subscriptions
                .validate_expiry(&expiry, &self.inbox, &self.descriptor.address)?;
        let receipt = self
            .journal
            .commit(&[FlowFact::FlowWatchesExpired(Box::new(expiry.clone()))])?;
        self.subscriptions
            .apply_expiry(expiry, &mut self.inbox, &receipt, prepared);
        self.cursor = receipt.clone();
        Ok(receipt)
    }

    /// Cursor movement and every matched input share one durable receiver commit.
    ///
    /// Register or cancel before this command to determine participation. No active turn is needed;
    /// execution pauses retain these inputs in the common inbox without running the recipient.
    pub fn observe_events(&mut self, page: &FlowEventPage) -> io::Result<FlowPosition> {
        let observed_at = Utc::now();
        if matches!(
            self.state.state(),
            InstanceState::Closing { .. } | InstanceState::Closed
        ) {
            return Err(invalid("recipient cannot observe new flow events"));
        }
        let records: Vec<_> = self
            .subscriptions
            .records
            .values()
            .filter(|record| {
                record.subscription.source == page.source
                    && record.status == SubscriptionStatus::Active
                    && record.cursor < page.through
            })
            .collect();
        if records.is_empty()
            || self
                .subscriptions
                .observed
                .get(&page.source)
                .is_some_and(|cursor| *cursor >= page.through)
        {
            return Ok(self.cursor.clone());
        }
        if records.iter().any(|record| record.cursor < page.after) {
            return Err(invalid("source page skips unobserved flow events"));
        }
        let mut updates: BTreeMap<_, _> = records
            .iter()
            .map(|record| (record.subscription.id, SubscriptionStatus::Active))
            .collect();
        let mut envelopes = Vec::new();
        for (receipt, event) in &page.records {
            let source = FlowEventRef {
                flow: page.source.clone(),
                sequence: receipt.sequence(),
                index: 0,
            };
            for request in notification_requests(
                &records,
                &source,
                event,
                observed_at,
                &self.descriptor.address,
                &mut updates,
            )? {
                envelopes.push(AcceptedEnvelope {
                    id: Uuid::now_v7(),
                    accepted_at: observed_at,
                    authored: None,
                    provider_bound: false,
                    request,
                });
            }
        }
        let source_closed = page.records.last().and_then(|(_, event)| match event {
            ObservedEvent::InstanceClosed { receipt } => Some(receipt.clone()),
            _ => None,
        });
        if source_closed.is_some() {
            retire_closed_source(&records, observed_at, &mut updates);
        }
        let observation = Observation {
            source: page.source.clone(),
            observed_at,
            through: page.through,
            source_closed,
            updates: updates.into_iter().collect(),
            envelopes,
        };
        let prepared =
            self.subscriptions
                .validate(&observation, &self.inbox, &self.descriptor.address)?;
        let receipt = self
            .journal
            .commit(&[FlowFact::EventsObserved(Box::new(observation.clone()))])?;
        self.subscriptions
            .apply(&observation, &mut self.inbox, &receipt, prepared);
        self.cursor = receipt.clone();
        Ok(receipt)
    }
}

#[cfg(test)]
mod retention_tests {
    use super::*;
    use crate::event_log::journal::CommitReceipt;
    use crate::flow_store::completion::{Completion, InvocationResult};
    use crate::flow_store::position::TransientPosition;

    #[test]
    fn completion_protocol_rejects_transient_receipts_in_durable_history() {
        let flow = FlowRef {
            session_id: Uuid::now_v7().into(),
            instance_id: super::super::FlowInstanceId::now(),
        };
        let receipt = CommitReceipt {
            journal_id: flow.instance_id.0.0,
            sequence: 3,
            digest: "captured".into(),
        };
        let durable = FlowPosition::from(receipt.clone());
        let transient = FlowPosition::Transient {
            transient: TransientPosition {
                host_generation: Uuid::now_v7(),
                flow_id: receipt.journal_id,
                sequence: receipt.sequence,
                digest: receipt.digest,
            },
        };
        let completion = Completion {
            lease: atman_rt::TurnLease {
                flow: flow.clone(),
                turn: atman_rt::TurnId::now(),
                run: atman_rt::RunId::now(),
                epoch: 1,
            },
            finished_at: Utc::now(),
            outcome: atman_rt::TurnOutcome::Completed,
            result: InvocationResult::Unobserved(atman_rt::TurnOutcome::Completed),
        };
        for receipt in [durable.clone(), transient] {
            let event = ObservedEvent::TurnCompleted {
                completion: CommittedCompletion {
                    completion: completion.clone(),
                    receipt: receipt.clone(),
                },
            };
            let expected = receipt.same_history(&durable);
            assert_eq!(event.validate_history(&durable).is_ok(), expected);
            let envelope = AcceptedEnvelope {
                id: Uuid::now_v7(),
                accepted_at: Utc::now(),
                authored: None,
                provider_bound: false,
                request: DeliveryRequest {
                    expected_head: None,
                    request_id: Uuid::now_v7(),
                    sender: SenderIdentity::Flow(flow.clone()),
                    recipient: flow.clone(),
                    delivery: DeliveryMode::AtBoundary,
                    cause: None,
                    correlation: None,
                    scope: None,
                    payload: InboxPayload::FlowEvent {
                        source: FlowEventRef {
                            flow: flow.clone(),
                            sequence: receipt.sequence(),
                            index: 0,
                        },
                        event: "turn_completed".into(),
                        content: serde_json::to_value(EventNotification {
                            subscriptions: Vec::new(),
                            event,
                        })
                        .unwrap(),
                    },
                },
            };
            assert_eq!(completion_notification(&envelope).is_ok(), expected);
        }
    }
}
