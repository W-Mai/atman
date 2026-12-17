use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use tokio::sync::{broadcast, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::event::{Event, EventSink, FlowRunId, TurnId};
#[cfg(test)]
use crate::event_log::reader::replay_context_snapshot_from;
use crate::event_log::replay::{SessionReplay, TranscriptReplayObserver};
use crate::event_writer::EventWriter;
use crate::flow_store::branches::HistoryHead;
use crate::form::{FormAnswerTiming, FormReplyOperation, FormSubmission, ObservedFormAnswer};
use crate::injection::{Injection, InjectionId, InjectionState};
use crate::message::{Message, MessageRole};
use crate::projection::message_window::replay_transcript_from;
#[cfg(test)]
use crate::projection::message_window::{
    TranscriptEntry, replay_all_messages_with_seq, replay_messages_from,
};
use crate::stream::StreamFrame;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SessionId(pub Uuid);

fn is_auto_name_threshold(mut count: u64) -> bool {
    if count < 3 {
        return false;
    }
    while count % 3 == 0 {
        count /= 3;
    }
    count == 1
}

impl SessionId {
    pub fn now() -> Self {
        Self(Uuid::new_v4())
    }

    pub fn parse(s: &str) -> Result<Self, uuid::Error> {
        Uuid::parse_str(s).map(Self)
    }
}

impl std::fmt::Display for SessionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

type WatchKeepalive = (
    watch::Receiver<ContextSnapshot>,
    watch::Receiver<Option<String>>,
    watch::Receiver<usize>,
    watch::Receiver<Vec<crate::memory::todo::Todo>>,
    watch::Receiver<Vec<crate::memory::plan::Plan>>,
);

#[derive(Debug)]
pub struct TurnState {
    pub current_turn: Mutex<Option<TurnId>>,
    pub flow_cancel: Mutex<CancellationToken>,
}

impl TurnState {
    fn new() -> Self {
        Self {
            current_turn: Mutex::new(None),
            flow_cancel: Mutex::new(CancellationToken::new()),
        }
    }
}

pub struct WatchHub {
    pub stream_tx: broadcast::Sender<StreamFrame>,
    pub context: watch::Sender<ContextSnapshot>,
    pub goal: watch::Sender<Option<String>>,
    pub attach: watch::Sender<usize>,
    pub todos: watch::Sender<Vec<crate::memory::todo::Todo>>,
    pub plans: watch::Sender<Vec<crate::memory::plan::Plan>>,
    _keepalive: WatchKeepalive,
}

pub struct CompactionState {
    pub manual: std::sync::Arc<crate::compaction::manual::ManualCompactions>,
    pub manual_pending: std::sync::atomic::AtomicBool,
    model_window: Mutex<ModelWindowMeasurement>,
    pub review_mode: Mutex<CompactReviewMode>,
    pub lock: std::sync::Arc<tokio::sync::Mutex<()>>,
    last_context_usage: Mutex<LastContextUsageStore>,
    last_context_prefix: Mutex<crate::context_plan::ContextPrefixTracker>,
    context_epoch: Mutex<Option<String>>,
}

#[derive(Default)]
struct ModelWindowMeasurement {
    provider: String,
    model: String,
    tokens: u64,
    estimated_tokens: u64,
}

impl CompactionState {
    fn new() -> Self {
        Self {
            manual: Default::default(),
            manual_pending: std::sync::atomic::AtomicBool::new(false),
            model_window: Mutex::new(ModelWindowMeasurement::default()),
            review_mode: Mutex::new(CompactReviewMode::default()),
            lock: std::sync::Arc::new(tokio::sync::Mutex::new(())),
            last_context_usage: Mutex::new(LastContextUsageStore::default()),
            last_context_prefix: Mutex::new(crate::context_plan::ContextPrefixTracker::default()),
            context_epoch: Mutex::new(None),
        }
    }

    fn store_model_window(&self, model: &str, tokens: u64) {
        let mut measurement = self
            .model_window
            .lock()
            .expect("context window measurement lock poisoned");
        measurement.provider.clear();
        measurement.model = model.to_owned();
        measurement.tokens = tokens;
        measurement.estimated_tokens = 0;
    }

    fn store_calibrated_model_window(
        &self,
        provider: &str,
        model: &str,
        tokens: u64,
        estimated_tokens: u64,
    ) {
        let mut measurement = self
            .model_window
            .lock()
            .expect("context window measurement lock poisoned");
        measurement.provider = provider.to_owned();
        measurement.model = model.to_owned();
        measurement.tokens = tokens;
        measurement.estimated_tokens = estimated_tokens;
    }

    fn model_window_for(&self, model: &str) -> Option<u64> {
        let measurement = self
            .model_window
            .lock()
            .expect("context window measurement lock poisoned");
        (measurement.model == model).then_some(measurement.tokens)
    }

    fn calibrated_estimate(&self, provider: &str, model: &str, estimate: u64) -> u64 {
        let measurement = self
            .model_window
            .lock()
            .expect("context window measurement lock poisoned");
        if measurement.model != model || measurement.tokens == 0 {
            return estimate;
        }
        if measurement.estimated_tokens == 0 {
            return estimate.max(measurement.tokens);
        }
        if measurement.provider != provider {
            return estimate;
        }
        let scaled = (estimate as u128)
            .saturating_mul(measurement.tokens as u128)
            .div_ceil(measurement.estimated_tokens as u128)
            .min(u64::MAX as u128) as u64;
        estimate.max(scaled)
    }

    fn model_window_measurement(&self) -> ModelWindowMeasurement {
        let measurement = self
            .model_window
            .lock()
            .expect("context window measurement lock poisoned");
        ModelWindowMeasurement {
            provider: measurement.provider.clone(),
            model: measurement.model.clone(),
            tokens: measurement.tokens,
            estimated_tokens: measurement.estimated_tokens,
        }
    }

    fn restore_context_epoch(&self, epoch: Option<String>) {
        *self
            .context_epoch
            .lock()
            .expect("context epoch lock poisoned") = epoch;
    }

    fn update_context_epoch(&self, messages: &[Message]) {
        self.restore_context_epoch(Some(checkpoint_epoch_digest(messages)));
    }

    fn context_epoch(&self) -> Option<String> {
        self.context_epoch
            .lock()
            .expect("context epoch lock poisoned")
            .clone()
    }
}

fn checkpoint_epoch_digest(messages: &[Message]) -> String {
    crate::flow_store::context::context_digest(messages)
        .expect("checkpoint messages must serialize")
}

fn replayed_checkpoint_epoch(messages: &[(u64, Message)]) -> Option<String> {
    let checkpoint = messages
        .iter()
        .filter(|(seq, _)| *seq > u64::MAX / 2)
        .map(|(_, message)| message.clone())
        .collect::<Vec<_>>();
    (!checkpoint.is_empty()).then(|| checkpoint_epoch_digest(&checkpoint))
}

const MAX_LAST_CONTEXT_USAGES: usize = 256;

#[derive(Default)]
struct LastContextUsageStore {
    entries: HashMap<crate::context_plan::ContextUsageKey, crate::context_plan::ContextUsageRecord>,
    order: VecDeque<crate::context_plan::ContextUsageKey>,
}

impl LastContextUsageStore {
    fn insert(
        &mut self,
        key: crate::context_plan::ContextUsageKey,
        record: crate::context_plan::ContextUsageRecord,
    ) {
        self.order.retain(|existing| existing != &key);
        self.order.push_back(key.clone());
        self.entries.insert(key, record);
        while self.entries.len() > MAX_LAST_CONTEXT_USAGES {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            }
        }
    }

    fn get(
        &self,
        key: &crate::context_plan::ContextUsageKey,
    ) -> Option<crate::context_plan::ContextUsageRecord> {
        self.entries.get(key).cloned()
    }
}

pub struct InteractionServices {
    pub approval: std::sync::Arc<ApprovalRegistry>,
    pub compact_reviews: std::sync::Arc<CompactReviewRegistry>,
    pub forms: std::sync::Arc<FormRegistry>,
}

impl InteractionServices {
    fn new(inbox: std::sync::Arc<DeferredFormInbox>) -> Self {
        Self {
            approval: std::sync::Arc::new(ApprovalRegistry::new()),
            compact_reviews: std::sync::Arc::new(CompactReviewRegistry::new()),
            forms: std::sync::Arc::new(FormRegistry::with_inbox(inbox)),
        }
    }
}

pub struct Session {
    mcp_projection: std::sync::Mutex<Option<std::sync::Arc<crate::mcp_service::McpProjection>>>,
    flow_instance: Option<crate::flow_store::FlowRef>,
    configuration: crate::flow_store::SessionConfiguration,
    project: Option<crate::storage::ProjectContext>,
    models: std::sync::OnceLock<std::sync::Arc<crate::model_registry::ModelRegistry>>,
    instance_writer: std::sync::OnceLock<crate::flow_runtime::context::ContextWriter>,
    pub goal_control: std::sync::Arc<crate::goal::GoalController>,
    pub goal_turn: Mutex<Option<crate::goal::GoalTurn>>,
    id: SessionId,
    dir: PathBuf,
    writer: std::sync::Mutex<Option<EventWriter>>,
    sink: EventSink,
    message_stream: crate::message_stream::MessageStream,
    messages: std::sync::Arc<std::sync::Mutex<Vec<Message>>>,
    pub turn: TurnState,
    pub watch: WatchHub,
    pub watch_hub: std::sync::Arc<crate::watch::WatchHub>,
    pub flow_registry: std::sync::Arc<crate::tools::agent_ctrl::FlowRegistry>,
    /// Broker for the structured permission pipeline. Bound to `flow_registry`
    /// so identity authentication and terminal cleanup observe the same runs.
    pub permission_broker: std::sync::Arc<crate::permission::PermissionBroker>,
    trust: watch::Sender<crate::trust::TrustConfig>,
    trust_update_lock: std::sync::Mutex<()>,
    input_preferences:
        Option<watch::Receiver<crate::user_input::preferences::EffectiveInputPreferences>>,
    /// Handle of the current root FlowRun; set per turn.
    current_root: std::sync::Mutex<Option<String>>,
    successful_flow_count: std::sync::atomic::AtomicU64,
    pub compaction: CompactionState,
    pub organization: crate::memory::organization_review::OrganizationReview,
    pub suggestions: std::sync::Arc<crate::suggest::review::Suggestions>,
    pub prompt_suggestions: std::sync::Arc<crate::prompt_suggestion::PromptSuggestionCache>,
    pub interactions: InteractionServices,
    injection_queue: Mutex<Vec<Injection>>,
    injected_submissions: Mutex<HashMap<InjectionId, crate::submission_queue::QueuedSubmission>>,
    injection_tx: broadcast::Sender<Injection>,
    submission_queue: Mutex<VecDeque<crate::submission_queue::QueuedSubmission>>,
    submission_watch: watch::Sender<Vec<crate::submission_queue::QueuedSubmissionView>>,
    deferred_form_inbox: std::sync::Arc<DeferredFormInbox>,
    last_image_user_msg: Mutex<Option<LastImageUserMsg>>,
    pending_images: Mutex<Vec<crate::message::ImageSource>>,
    read_files: std::sync::Arc<std::sync::Mutex<std::collections::HashSet<std::path::PathBuf>>>,
    output_store: std::sync::Arc<crate::tools::tool_output::OutputStore>,
    tool_output_budget: Mutex<crate::tools::tool_output::ToolOutputBudget>,
    fs_access_mode: Mutex<Option<crate::fs_access::FsAccessMode>>,
    project_index: Option<std::sync::Arc<crate::index::AnchorIndex>>,
}

#[derive(Debug, Clone)]
pub struct PendingCompactReview {
    pub review_id: String,
    pub summary: String,
    pub slice_preview: String,
    pub slice_count: usize,
    pub range_start: usize,
    pub range_end: usize,
    pub tokens_before: u64,
    pub emitted_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone)]
pub enum CompactReviewDecision {
    AcceptAsIs,
    AcceptEdited { summary: String },
    Reject,
}

/// Final observation of the compaction that received the original review decision.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CompactReviewResult {
    Applied(crate::flow_store::position::FlowPosition),
    Retained,
    Unconfirmed,
}

#[derive(Clone, Debug, Default)]
pub struct CompactReviewReceipt {
    result: std::sync::Arc<std::sync::OnceLock<CompactReviewResult>>,
}

impl CompactReviewReceipt {
    pub fn result(&self) -> Option<&CompactReviewResult> {
        self.result.get()
    }
}

pub(crate) struct FinishCompactReview(pub(crate) CompactReviewReceipt);

impl FinishCompactReview {
    pub(crate) fn complete(self, result: CompactReviewResult) {
        let _ = self.0.result.set(result);
    }
}

impl Drop for FinishCompactReview {
    fn drop(&mut self) {
        let _ = self.0.result.set(CompactReviewResult::Unconfirmed);
    }
}

pub struct CompactReviewRegistry {
    entry: std::sync::Mutex<Option<CompactReviewEntry>>,
    watch_tx: watch::Sender<Option<PendingCompactReview>>,
    owner_lifetime: Option<tokio_util::sync::CancellationToken>,
    retain_without_observer: bool,
}

struct CompactReviewEntry {
    pending: PendingCompactReview,
    history_head: Option<HistoryHead>,
    responder: tokio::sync::oneshot::Sender<CompactReviewDecision>,
    receipt: CompactReviewReceipt,
}

impl Default for CompactReviewRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl CompactReviewRegistry {
    pub fn new() -> Self {
        let (watch_tx, _) = watch::channel(None);
        Self {
            entry: std::sync::Mutex::new(None),
            watch_tx,
            owner_lifetime: None,
            retain_without_observer: false,
        }
    }

    fn with_owner(
        lifetime: tokio_util::sync::CancellationToken,
        retain_without_observer: bool,
    ) -> Self {
        Self {
            owner_lifetime: Some(lifetime),
            retain_without_observer,
            ..Self::new()
        }
    }

    pub fn subscribe(&self) -> watch::Receiver<Option<PendingCompactReview>> {
        self.watch_tx.subscribe()
    }

    pub fn list_pending(&self) -> Option<PendingCompactReview> {
        self.entry
            .lock()
            .unwrap()
            .as_ref()
            .map(|e| e.pending.clone())
    }

    /// Observe the review on the history selection from which its summary was prepared.
    pub(crate) fn inspect_at<T>(
        &self,
        head: &HistoryHead,
        project: impl FnOnce(&PendingCompactReview) -> T,
    ) -> Option<T> {
        let slot = self.entry.lock().unwrap();
        let entry = slot.as_ref()?;
        (entry.history_head.as_ref() == Some(head) && !entry.responder.is_closed())
            .then(|| project(&entry.pending))
    }

    pub fn subscriber_count(&self) -> usize {
        self.watch_tx.receiver_count()
    }

    pub(crate) fn can_review(&self, has_history_head: bool) -> bool {
        (self.retain_without_observer && has_history_head) || self.subscriber_count() > 0
    }

    pub(crate) async fn owner_retired(&self) {
        match &self.owner_lifetime {
            Some(lifetime) => lifetime.cancelled().await,
            None => std::future::pending().await,
        }
    }

    pub fn request(
        &self,
        pending: PendingCompactReview,
    ) -> tokio::sync::oneshot::Receiver<CompactReviewDecision> {
        self.request_at(pending, None, CompactReviewReceipt::default())
    }

    pub(crate) fn request_at(
        &self,
        pending: PendingCompactReview,
        history_head: Option<HistoryHead>,
        receipt: CompactReviewReceipt,
    ) -> tokio::sync::oneshot::Receiver<CompactReviewDecision> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        if !self.can_review(history_head.is_some()) {
            let _ = tx.send(CompactReviewDecision::AcceptAsIs);
            return rx;
        }
        {
            let mut slot = self.entry.lock().unwrap();
            if let Some(prev) = slot.take() {
                let _ = prev.responder.send(CompactReviewDecision::Reject);
            }
            *slot = Some(CompactReviewEntry {
                pending,
                history_head,
                responder: tx,
                receipt,
            });
        }
        self.broadcast_snapshot();
        rx
    }

    pub fn decide(&self, review_id: &str, decision: CompactReviewDecision) -> bool {
        self.decide_matching(review_id, decision, |_| true)
            .is_some()
    }

    pub(crate) fn decide_at(
        &self,
        review_id: &str,
        head: &HistoryHead,
        decision: CompactReviewDecision,
    ) -> Option<CompactReviewReceipt> {
        self.decide_matching(review_id, decision, |entry| {
            entry.history_head.as_ref() == Some(head)
        })
    }

    fn decide_matching(
        &self,
        review_id: &str,
        decision: CompactReviewDecision,
        matches: impl FnOnce(&CompactReviewEntry) -> bool,
    ) -> Option<CompactReviewReceipt> {
        let entry = {
            let mut slot = self.entry.lock().unwrap();
            match slot.as_ref() {
                Some(entry) if entry.pending.review_id == review_id && matches(entry) => {
                    slot.take()
                }
                _ => None,
            }
        };
        let entry = entry?;
        let accepted = entry.responder.send(decision).is_ok();
        self.broadcast_snapshot();
        accepted.then_some(entry.receipt)
    }

    fn broadcast_snapshot(&self) {
        self.watch_tx
            .send_modify(|snapshot| *snapshot = self.list_pending());
    }
}

#[derive(Debug, Clone)]
pub struct PendingApproval {
    pub tool_use_id: String,
    pub tool_name: String,
    pub args_preview: String,
    pub preview: Option<String>,
    pub level: crate::tool::ApprovalLevel,
    pub run_id: FlowRunId,
    pub emitted_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone)]
pub enum ApprovalDecision {
    Approve,
    Deny { reason: String },
}

pub struct DeferredFormInbox {
    entries: std::sync::Mutex<VecDeque<crate::form::DeferredFormAnswer>>,
    unresolved: std::sync::Mutex<PendingFormOwner>,
    sink: EventSink,
    instance: std::sync::OnceLock<crate::flow_store::FlowRef>,
    writer: std::sync::OnceLock<crate::flow_runtime::context::ContextWriter>,
}

#[derive(Default)]
struct PendingFormOwner {
    head: Option<HistoryHead>,
    token: std::sync::Arc<()>,
}

impl DeferredFormInbox {
    /// Capture prompt ownership without preparing or reading conversation bodies.
    pub fn history_head(&self) -> Option<crate::flow_store::branches::HistoryHead> {
        self.writer.get().and_then(|writer| writer.history_head())
    }

    fn new(sink: EventSink, pending: Vec<crate::form::DeferredFormAnswer>) -> Self {
        Self {
            entries: std::sync::Mutex::new(pending.into()),
            unresolved: Default::default(),
            sink,
            instance: Default::default(),
            writer: Default::default(),
        }
    }

    pub async fn record(&self, answer: crate::form::DeferredFormAnswer) -> std::io::Result<bool> {
        if !matches!(
            answer.submission,
            crate::form::FormSubmission::Submitted { .. }
        ) {
            return Ok(false);
        }
        if !answer.form.accepts(&answer.submission) {
            return Err(std::io::Error::other("answer does not match its form"));
        }
        if self.instance.get().is_some() {
            self.writer
                .get()
                .ok_or_else(|| std::io::Error::other("flow storage writer is unavailable"))?
                .record_form(answer)
                .await?;
            return Ok(true);
        }
        let mut entries = self.entries.lock().unwrap();
        if entries
            .iter()
            .any(|item| item.prompt_id == answer.prompt_id)
        {
            return Ok(false);
        }
        self.sink.emit(Event::DeferredFormRecorded {
            answer: answer.clone(),
        });
        entries.push_back(answer);
        Ok(true)
    }

    fn claim(&self, turn_id: &TurnId) -> Vec<Message> {
        let mut entries = self.entries.lock().unwrap();
        let mut claimed = Vec::with_capacity(entries.len());
        while let Some(answer) = entries.pop_front() {
            let mut message = Message::user_text(turn_id.clone(), answer.as_user_text());
            message.origin = crate::message::MessageOrigin::Interjection;
            self.sink.emit(Event::DeferredFormApplied {
                prompt_id: answer.prompt_id,
                flow_run_id: None,
                message: message.clone(),
            });
            claimed.push(message);
        }
        claimed
    }

    pub fn pending_count(&self) -> usize {
        self.entries.lock().unwrap().len()
    }

    pub(crate) fn has_unresolved_form(&self) -> bool {
        let owner = self.unresolved.lock().unwrap();
        std::sync::Arc::strong_count(&owner.token) > 1 && owner.head == self.history_head()
    }

    fn track_form(&self) -> (Option<HistoryHead>, std::sync::Arc<()>) {
        let mut owner = self.unresolved.lock().unwrap();
        let head = self.history_head();
        if owner.head != head {
            *owner = PendingFormOwner {
                head: head.clone(),
                token: Default::default(),
            };
        }
        (head, owner.token.clone())
    }
}

pub struct FormRegistry {
    entries: std::sync::Mutex<Vec<FormEntry>>,
    confirmations: std::sync::Mutex<VecDeque<(String, crate::form::FormConfirmationReceipt)>>,
    watch_tx: watch::Sender<Vec<crate::form::PendingForm>>,
    pending_changed: watch::Sender<()>,
    inbox: std::sync::Arc<DeferredFormInbox>,
}

/// Read-only form status. Only interactive subscriptions count toward form admission.
pub struct FormPendingReader {
    registry: std::sync::Arc<FormRegistry>,
    inbox: std::sync::Arc<DeferredFormInbox>,
    changed: watch::Receiver<()>,
}

impl FormPendingReader {
    pub fn has_pending(&mut self) -> bool {
        self.changed.borrow_and_update();
        self.registry
            .entries
            .lock()
            .unwrap()
            .iter()
            .any(|entry| std::sync::Arc::ptr_eq(&entry.inbox, &self.inbox))
    }

    pub async fn changed(&mut self) {
        let _ = self.changed.changed().await;
    }
}

struct FormEntry {
    pending: crate::form::PendingForm,
    history_head: Option<crate::flow_store::branches::HistoryHead>,
    responder: Option<tokio::sync::oneshot::Sender<crate::form::FormSubmission>>,
    expired: bool,
    inbox: std::sync::Arc<DeferredFormInbox>,
    notice: Option<FormNotice>,
    submission: std::sync::Arc<tokio::sync::Mutex<()>>,
    _unresolved: std::sync::Arc<()>,
}

pub(crate) struct FormNotice {
    pub id: Uuid,
    pub sink: EventSink,
}

impl FormNotice {
    fn resolved(&self, submission: Option<&FormSubmission>) {
        self.sink.emit(Event::PromptResolved {
            prompt_id: self.id,
            answer: submission
                .and_then(|answer| serde_json::to_value(answer).ok())
                .unwrap_or(serde_json::Value::Null),
        });
    }
}

enum PreparedFormAnswer {
    Resumed,
    Deferred(
        std::sync::Arc<DeferredFormInbox>,
        crate::form::DeferredFormAnswer,
    ),
    Unavailable,
}

impl FormEntry {
    fn timing(&self) -> Option<FormAnswerTiming> {
        if self.expired {
            Some(FormAnswerTiming::Deferred)
        } else {
            self.responder
                .as_ref()
                .filter(|responder| !responder.is_closed())
                .map(|_| FormAnswerTiming::Waiting)
        }
    }

    fn belongs_to(&self, inbox: &std::sync::Arc<DeferredFormInbox>, head: &HistoryHead) -> bool {
        std::sync::Arc::ptr_eq(&self.inbox, inbox) && self.history_head.as_ref() == Some(head)
    }
}

impl Default for FormRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl FormRegistry {
    pub fn new() -> Self {
        Self::with_inbox(std::sync::Arc::new(DeferredFormInbox::new(
            EventSink::new(),
            Vec::new(),
        )))
    }

    fn with_inbox(inbox: std::sync::Arc<DeferredFormInbox>) -> Self {
        let (watch_tx, _) = watch::channel(Vec::new());
        Self {
            entries: std::sync::Mutex::new(Vec::new()),
            confirmations: std::sync::Mutex::new(VecDeque::new()),
            watch_tx,
            pending_changed: watch::channel(()).0,
            inbox,
        }
    }

    pub fn subscribe(&self) -> watch::Receiver<Vec<crate::form::PendingForm>> {
        self.watch_tx.subscribe()
    }

    pub fn observe_pending(
        self: &std::sync::Arc<Self>,
        inbox: std::sync::Arc<DeferredFormInbox>,
    ) -> FormPendingReader {
        FormPendingReader {
            registry: self.clone(),
            inbox,
            changed: self.pending_changed.subscribe(),
        }
    }

    pub fn list_pending(&self) -> Vec<crate::form::PendingForm> {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .map(|e| e.pending.clone())
            .collect()
    }

    /// Subscribe to forms whose normal and late answers belong to this destination.
    pub fn subscribe_for(
        self: &std::sync::Arc<Self>,
        inbox: std::sync::Arc<DeferredFormInbox>,
    ) -> watch::Receiver<Vec<crate::form::PendingForm>> {
        // Subscribe before reading the initial snapshot; concurrent requests remain observable.
        let mut changes = self.subscribe();
        let (tx, rx) = watch::channel(self.pending_for(&inbox));
        let registry = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = tx.closed() => break,
                    result = changes.changed() => {
                        if result.is_err() { break; }
                        tx.send_replace(registry.pending_for(&inbox));
                    }
                }
            }
        });
        rx
    }

    fn pending_for(
        &self,
        inbox: &std::sync::Arc<DeferredFormInbox>,
    ) -> Vec<crate::form::PendingForm> {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .filter(|entry| std::sync::Arc::ptr_eq(&entry.inbox, inbox))
            .map(|entry| entry.pending.clone())
            .collect()
    }

    pub fn owns_form(&self, form_id: &str, inbox: &std::sync::Arc<DeferredFormInbox>) -> bool {
        self.entries.lock().unwrap().iter().any(|entry| {
            entry.pending.form_id == form_id && std::sync::Arc::ptr_eq(&entry.inbox, inbox)
        })
    }

    /// Inspect current answers for one original destination and history selection without cloning other forms.
    pub fn inspect_for_flow<T>(
        &self,
        inbox: &std::sync::Arc<DeferredFormInbox>,
        head: &HistoryHead,
        limit: usize,
        mut project: impl FnMut(&crate::form::PendingForm, FormAnswerTiming) -> T,
    ) -> Vec<T> {
        if inbox.history_head().as_ref() != Some(head) {
            return Vec::new();
        }
        self.entries
            .lock()
            .unwrap()
            .iter()
            .filter(|entry| entry.belongs_to(inbox, head))
            .filter_map(|entry| Some((&entry.pending, entry.timing()?)))
            .take(limit)
            .map(|(pending, timing)| project(pending, timing))
            .collect()
    }

    /// Read just the original form while constructing a typed response.
    pub fn inspect_form_for_flow<T>(
        &self,
        inbox: &std::sync::Arc<DeferredFormInbox>,
        head: &HistoryHead,
        form_id: &str,
        timing: FormAnswerTiming,
        project: impl FnOnce(&crate::form::PendingForm) -> T,
    ) -> Option<T> {
        if inbox.history_head().as_ref() != Some(head) {
            return None;
        }
        let entries = self.entries.lock().unwrap();
        let mut matches = entries.iter().filter(|entry| {
            entry.pending.form_id == form_id
                && entry.belongs_to(inbox, head)
                && entry.timing() == Some(timing)
        });
        let entry = matches.next()?;
        matches.next().is_none().then(|| project(&entry.pending))
    }

    pub fn subscriber_count(&self) -> usize {
        self.watch_tx.receiver_count()
    }

    pub fn record_confirmation(
        &self,
        id: String,
        binding: crate::form::FormConfirmationBinding,
        submission: crate::form::FormSubmission,
    ) {
        const MAX_CONFIRMATIONS: usize = 128;
        let mut confirmations = self.confirmations.lock().unwrap();
        confirmations.retain(|(existing, _)| existing != &id);
        confirmations.push_back((
            id,
            crate::form::FormConfirmationReceipt {
                binding,
                submission,
            },
        ));
        while confirmations.len() > MAX_CONFIRMATIONS {
            confirmations.pop_front();
        }
    }

    pub fn consume_confirmation(&self, id: &str) -> Option<crate::form::FormConfirmationReceipt> {
        let mut confirmations = self.confirmations.lock().unwrap();
        let index = confirmations
            .iter()
            .position(|(existing, _)| existing == id)?;
        confirmations.remove(index).map(|(_, receipt)| receipt)
    }

    // No TUI attached → auto-cancel so flows don't hang forever. Otherwise
    // enqueue and hand a receiver back to the caller.
    pub fn request(
        &self,
        pending: crate::form::PendingForm,
    ) -> tokio::sync::oneshot::Receiver<crate::form::FormSubmission> {
        self.request_with_inbox(pending, self.inbox.clone())
    }

    /// Display a form here while retaining its original destination for late answers.
    pub fn request_with_inbox(
        &self,
        pending: crate::form::PendingForm,
        inbox: std::sync::Arc<DeferredFormInbox>,
    ) -> tokio::sync::oneshot::Receiver<crate::form::FormSubmission> {
        self.request_inner(pending, inbox, None)
    }

    pub(crate) fn request_observed(
        &self,
        pending: crate::form::PendingForm,
        inbox: std::sync::Arc<DeferredFormInbox>,
        notice: FormNotice,
        kind: String,
        payload: serde_json::Value,
    ) -> tokio::sync::oneshot::Receiver<crate::form::FormSubmission> {
        self.request_inner(pending, inbox, Some((notice, kind, payload)))
    }

    fn request_inner(
        &self,
        pending: crate::form::PendingForm,
        inbox: std::sync::Arc<DeferredFormInbox>,
        observation: Option<(FormNotice, String, serde_json::Value)>,
    ) -> tokio::sync::oneshot::Receiver<crate::form::FormSubmission> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        if self.watch_tx.receiver_count() == 0 {
            let _ = tx.send(crate::form::FormSubmission::Rejected);
            return rx;
        }
        {
            let mut entries = self.entries.lock().unwrap();
            let (history_head, unresolved) = inbox.track_form();
            let notice = observation.map(|(notice, kind, payload)| {
                notice.sink.emit(Event::PendingPrompt {
                    prompt_id: notice.id,
                    kind,
                    payload,
                });
                notice
            });
            entries.push(FormEntry {
                pending,
                history_head,
                responder: Some(tx),
                expired: false,
                _unresolved: unresolved,
                inbox,
                notice,
                submission: Default::default(),
            });
        }
        self.broadcast_snapshot();
        rx
    }

    pub async fn submit(&self, form_id: &str, submission: FormSubmission) -> std::io::Result<bool> {
        self.submit_matching(form_id, submission, |_| true).await
    }

    async fn submit_for_session(
        &self,
        form_id: &str,
        session: Option<Uuid>,
        submission: FormSubmission,
    ) -> std::io::Result<bool> {
        self.submit_matching(form_id, submission, |entry| match session {
            Some(session) => entry
                .inbox
                .instance
                .get()
                .is_some_and(|owner| owner.session_id.0 == session),
            None => !entry.expired,
        })
        .await
    }

    fn contains_form(&self, form_id: &str) -> bool {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .any(|entry| entry.pending.form_id == form_id)
    }

    /// Take the compatibility route only when this registry holds that prompt.
    pub async fn resolve_for_session(
        &self,
        form_id: &str,
        session: Option<Uuid>,
        value: &serde_json::Value,
    ) -> std::io::Result<Option<bool>> {
        if !self.contains_form(form_id) {
            return Ok(None);
        }
        let Ok(submission) = serde_json::from_value(value.clone()) else {
            return Ok(Some(false));
        };
        self.submit_for_session(form_id, session, submission)
            .await
            .map(Some)
    }

    /// Read the pending identifiers without copying their form bodies.
    pub fn pending_ids(&self) -> Vec<String> {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .map(|entry| entry.pending.form_id.clone())
            .collect()
    }

    async fn submit_matching(
        &self,
        form_id: &str,
        submission: FormSubmission,
        matches_scope: impl Fn(&FormEntry) -> bool,
    ) -> std::io::Result<bool> {
        let guard = self.submission_guard(form_id, &matches_scope);
        let Some(guard) = guard else { return Ok(false) };
        let _submission_guard = guard.lock().await;
        match self.prepare_answer(&guard, submission, matches_scope) {
            PreparedFormAnswer::Resumed => Ok(true),
            PreparedFormAnswer::Deferred(inbox, answer) => {
                let submission = answer.submission.clone();
                inbox.record(answer).await?;
                self.retire_answer(&guard, &submission);
                Ok(true)
            }
            PreparedFormAnswer::Unavailable => Ok(false),
        }
    }

    /// Submit the displayed phase under the original Flow writer and return its actual acceptance.
    pub async fn submit_for_flow(
        self: &std::sync::Arc<Self>,
        worker: &crate::flow_runtime::FlowWorker,
        form_id: &str,
        head: HistoryHead,
        timing: FormAnswerTiming,
        submission: FormSubmission,
    ) -> std::io::Result<ObservedFormAnswer> {
        self.submit_for_flow_with_operation(worker, form_id, head, timing, submission, None)
            .await
    }

    /// Attach the original client operation to the existing durable FormReply admission.
    pub async fn submit_for_flow_with_operation(
        self: &std::sync::Arc<Self>,
        worker: &crate::flow_runtime::FlowWorker,
        form_id: &str,
        head: HistoryHead,
        timing: FormAnswerTiming,
        submission: FormSubmission,
        operation: Option<FormReplyOperation>,
    ) -> std::io::Result<ObservedFormAnswer> {
        self.submit_flow_reply(
            worker,
            crate::form::FlowFormReply {
                form_id,
                head,
                timing,
                submission,
                operation,
            },
            |_| Ok(()),
        )
        .await
    }

    /// Revalidate access under the original writer before delivery or durable late admission.
    pub async fn submit_flow_reply(
        self: &std::sync::Arc<Self>,
        worker: &crate::flow_runtime::FlowWorker,
        reply: crate::form::FlowFormReply<'_>,
        authorize: impl FnOnce(&crate::flow_store::FlowRef) -> std::io::Result<()> + Send + 'static,
    ) -> std::io::Result<ObservedFormAnswer> {
        let crate::form::FlowFormReply {
            form_id,
            head,
            timing,
            submission,
            operation,
        } = reply;
        let inbox = worker.context().deferred_form_inbox();
        let Some(guard) = self.submission_guard(form_id, |entry| {
            entry.belongs_to(&inbox, &head) && entry.timing() == Some(timing)
        }) else {
            return Ok(ObservedFormAnswer::Unavailable);
        };
        let locked = guard.clone().lock_owned().await;
        let registry = self.clone();
        let address = worker.address().clone();
        worker
            .request(move |store| {
                let _locked = locked;
                authorize(store.state().address())?;
                if head != store.history_head() {
                    return Ok(ObservedFormAnswer::Unavailable);
                }
                match registry.prepare_answer(&guard, submission, |entry| {
                    entry.belongs_to(&inbox, &head) && entry.timing() == Some(timing)
                }) {
                    PreparedFormAnswer::Resumed => Ok(ObservedFormAnswer::Resumed),
                    PreparedFormAnswer::Deferred(_, mut answer) => {
                        let submission = answer.submission.clone();
                        if submission == FormSubmission::Rejected {
                            registry.retire_answer(&guard, &submission);
                            return Ok(ObservedFormAnswer::Dismissed);
                        }
                        answer.operation = operation;
                        let receipt = store.accept_input(
                            crate::flow_runtime::context::form_delivery(address, answer),
                            |_| Ok(()),
                        )?;
                        registry.retire_answer(&guard, &submission);
                        Ok(ObservedFormAnswer::Deferred(receipt))
                    }
                    PreparedFormAnswer::Unavailable => Ok(ObservedFormAnswer::Unavailable),
                }
            })
            .await
    }

    fn submission_guard(
        &self,
        form_id: &str,
        matches_scope: impl Fn(&FormEntry) -> bool,
    ) -> Option<std::sync::Arc<tokio::sync::Mutex<()>>> {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .find(|entry| entry.pending.form_id == form_id && matches_scope(entry))
            .map(|entry| entry.submission.clone())
    }

    fn prepare_answer(
        &self,
        guard: &std::sync::Arc<tokio::sync::Mutex<()>>,
        submission: FormSubmission,
        matches_scope: impl FnOnce(&FormEntry) -> bool,
    ) -> PreparedFormAnswer {
        let delivered = {
            let mut entries = self.entries.lock().unwrap();
            let Some(index) = entries
                .iter()
                .position(|entry| std::sync::Arc::ptr_eq(&entry.submission, guard))
            else {
                return PreparedFormAnswer::Unavailable;
            };
            let entry = &entries[index];
            if !matches_scope(entry) || !entry.pending.form.accepts(&submission) {
                return PreparedFormAnswer::Unavailable;
            }
            if entry.expired {
                return PreparedFormAnswer::Deferred(
                    entry.inbox.clone(),
                    crate::form::DeferredFormAnswer {
                        expected_head: entry.history_head.clone(),
                        prompt_id: entry.pending.form_id.clone(),
                        operation: None,
                        form: entry.pending.form.clone(),
                        submission,
                    },
                );
            }
            let entry = entries.remove(index);
            if let Some(notice) = entry.notice {
                notice.resolved(Some(&submission));
            }
            entry
                .responder
                .is_some_and(|responder| responder.send(submission).is_ok())
        };
        self.broadcast_snapshot();
        if delivered {
            PreparedFormAnswer::Resumed
        } else {
            PreparedFormAnswer::Unavailable
        }
    }

    fn retire_answer(
        &self,
        guard: &std::sync::Arc<tokio::sync::Mutex<()>>,
        submission: &FormSubmission,
    ) {
        {
            let mut entries = self.entries.lock().unwrap();
            if let Some(index) = entries
                .iter()
                .position(|entry| std::sync::Arc::ptr_eq(&entry.submission, guard))
            {
                if let Some(notice) = entries.remove(index).notice {
                    notice.resolved(Some(submission));
                }
            }
        }
        self.broadcast_snapshot();
    }

    pub fn cancel(&self, form_id: &str) -> bool {
        self.retire_form(form_id, Some(FormSubmission::Rejected))
    }

    /// Withdraw an invocation's pending registration without fabricating an operator response.
    pub fn withdraw(&self, form_id: &str) -> bool {
        self.retire_form(form_id, None)
    }

    fn retire_form(&self, form_id: &str, answer: Option<FormSubmission>) -> bool {
        let entry = {
            let mut entries = self.entries.lock().unwrap();
            entries
                .iter()
                .position(|e| e.pending.form_id == form_id)
                .map(|p| entries.remove(p))
        };
        let Some(entry) = entry else { return false };
        if let Some(notice) = entry.notice {
            notice.resolved(answer.as_ref());
        }
        if let (Some(responder), Some(answer)) = (entry.responder, answer) {
            let _ = responder.send(answer);
        }
        self.broadcast_snapshot();
        true
    }

    pub fn expire(&self, form_id: &str) -> bool {
        let mut entries = self.entries.lock().unwrap();
        let Some(entry) = entries.iter_mut().find(|e| e.pending.form_id == form_id) else {
            return false;
        };
        if entry.expired {
            return true;
        }
        entry.expired = true;
        if let Some(notice) = &entry.notice {
            notice.sink.emit(Event::PromptExpired {
                prompt_id: notice.id,
            });
        }
        entry.responder.take();
        drop(entries);
        self.broadcast_snapshot();
        true
    }

    pub fn cancel_all(&self) {
        let drained: Vec<FormEntry> = {
            let mut entries = self.entries.lock().unwrap();
            std::mem::take(&mut *entries)
        };
        for e in drained {
            if let Some(notice) = e.notice {
                notice.resolved(Some(&FormSubmission::Rejected));
            }
            if let Some(responder) = e.responder {
                let _ = responder.send(crate::form::FormSubmission::Rejected);
            }
        }
        self.broadcast_snapshot();
    }

    pub fn promote(&self, form_id: &str) {
        let mut entries = self.entries.lock().unwrap();
        if let Some(pos) = entries.iter().position(|e| e.pending.form_id == form_id) {
            if pos == 0 {
                return;
            }
            let entry = entries.remove(pos);
            entries.insert(0, entry);
        }
        drop(entries);
        self.broadcast_snapshot();
    }

    fn broadcast_snapshot(&self) {
        self.watch_tx
            .send_modify(|snapshot| *snapshot = self.list_pending());
        self.pending_changed.send_replace(());
    }
}

pub struct ApprovalRegistry {
    entries: std::sync::Mutex<Vec<ApprovalEntry>>,
    watch_tx: watch::Sender<Vec<PendingApproval>>,
    next_entry_id: std::sync::atomic::AtomicU64,
}

struct ApprovalEntry {
    entry_id: u64,
    pending: PendingApproval,
    responder: tokio::sync::oneshot::Sender<ApprovalDecision>,
}

/// Identifies one queued approval entry. Providers can reuse a `tool_use_id`
/// across concurrent runs, so cleanup must target the exact entry it created
/// rather than the first entry that happens to share the id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApprovalTicket(u64);

impl Default for ApprovalRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ApprovalRegistry {
    pub fn new() -> Self {
        let (watch_tx, _) = watch::channel(Vec::new());
        Self {
            entries: std::sync::Mutex::new(Vec::new()),
            watch_tx,
            next_entry_id: std::sync::atomic::AtomicU64::new(0),
        }
    }

    pub fn subscribe(&self) -> watch::Receiver<Vec<PendingApproval>> {
        self.watch_tx.subscribe()
    }

    pub fn has_subscribers(&self) -> bool {
        self.watch_tx.receiver_count() > 0
    }

    pub fn list_pending(&self) -> Vec<PendingApproval> {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .map(|e| e.pending.clone())
            .collect()
    }

    pub fn request(
        &self,
        pending: PendingApproval,
    ) -> tokio::sync::oneshot::Receiver<ApprovalDecision> {
        self.request_tracked(pending).1
    }

    /// Same as [`Self::request`], but also returns a ticket that identifies this
    /// exact queue entry for later [`Self::cancel`].
    pub fn request_tracked(
        &self,
        pending: PendingApproval,
    ) -> (
        Option<ApprovalTicket>,
        tokio::sync::oneshot::Receiver<ApprovalDecision>,
    ) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let entry_id = self
            .next_entry_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        {
            let mut entries = self.entries.lock().unwrap();
            entries.push(ApprovalEntry {
                entry_id,
                pending,
                responder: tx,
            });
        }
        self.broadcast_snapshot();
        (Some(ApprovalTicket(entry_id)), rx)
    }

    /// Removes one queued entry and denies it, so a request already settled
    /// elsewhere (broker cancellation, flow terminal) cannot linger in the UI.
    pub fn cancel(&self, ticket: ApprovalTicket, reason: impl Into<String>) -> bool {
        let mut entries = self.entries.lock().unwrap();
        let Some(pos) = entries.iter().position(|e| e.entry_id == ticket.0) else {
            return false;
        };
        let entry = entries.remove(pos);
        let _ = entry.responder.send(ApprovalDecision::Deny {
            reason: reason.into(),
        });
        drop(entries);
        self.broadcast_snapshot();
        true
    }

    pub fn decide(&self, tool_use_id: &str, decision: ApprovalDecision) -> bool {
        let mut entries = self.entries.lock().unwrap();
        if let Some(pos) = entries
            .iter()
            .position(|e| e.pending.tool_use_id == tool_use_id)
        {
            let entry = entries.remove(pos);
            let _ = entry.responder.send(decision);
            drop(entries);
            self.broadcast_snapshot();
            true
        } else {
            false
        }
    }

    pub fn decide_all(&self, decision: ApprovalDecision) -> usize {
        let mut entries = self.entries.lock().unwrap();
        let count = entries.len();
        for entry in entries.drain(..) {
            let _ = entry.responder.send(decision.clone());
        }
        drop(entries);
        self.broadcast_snapshot();
        count
    }

    fn broadcast_snapshot(&self) {
        self.watch_tx
            .send_modify(|snapshot| *snapshot = self.list_pending());
    }
}
type ImagePart = (usize, String);

#[derive(Debug, Clone)]
struct LastImageUserMsg {
    message_seq: u64,
    message_turn_id: crate::event::TurnId,
    images: Vec<ImagePart>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CompactReviewMode {
    Always,
    #[default]
    ManualOnly,
    Never,
}

impl CompactReviewMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "always" => Some(Self::Always),
            "manual-only" | "manual_only" => Some(Self::ManualOnly),
            "never" => Some(Self::Never),
            _ => None,
        }
    }

    pub fn should_review(self, forced: bool) -> bool {
        match self {
            Self::Always => true,
            Self::ManualOnly => forced,
            Self::Never => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactResult {
    pub before_tokens: u64,
    pub after_tokens: u64,
    pub compacted_start: usize,
    pub compacted_end: usize,
}

struct ContextReplacement {
    messages: Vec<Message>,
    summary: String,
    range: std::ops::Range<usize>,
    count: usize,
    before_tokens: u64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ContextUsageBucket {
    pub provider: String,
    pub model: String,
    pub call_purpose: crate::context_plan::ContextCallPurpose,
    pub call_scope: crate::context_plan::ContextCallScope,
    pub calls: u64,
    /// Total prompt input, including cache hits.
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl ContextUsageBucket {
    pub fn is_primary(&self) -> bool {
        self.call_purpose == crate::context_plan::ContextCallPurpose::General
            && self.call_scope == crate::context_plan::ContextCallScope::Root
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ContextSnapshot {
    pub model: String,
    pub provider: String,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub cost_usd: f64,
    pub mcp_servers: Vec<crate::mcp::McpServerStatus>,
    pub memory_recent_count: u16,
    pub window_tokens: u64,
    pub window_budget: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub last_ttft_ms: u64,
    pub last_tokens_per_sec: f64,
    pub usage_buckets: Vec<ContextUsageBucket>,
}

impl ContextSnapshot {
    pub fn primary_usage(&self) -> Option<&ContextUsageBucket> {
        self.usage_buckets.iter().find(|bucket| {
            bucket.is_primary()
                && bucket.model == self.model
                && (self.provider.is_empty() || bucket.provider == self.provider)
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SessionOpenError {
    #[error("invalid session id `{sid}` (want a UUID)")]
    InvalidId { sid: String },
    #[error("session `{sid}` not found at {}", dir.display())]
    NotFound { sid: String, dir: PathBuf },
    #[error("session writer init: {0}")]
    WriterInit(#[source] std::io::Error),
    #[error("replay {}: {source}", path.display())]
    Replay {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("load session trust {}: {source}", path.display())]
    Trust {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum TrustUpdateError {
    #[error("persist session trust: {0}")]
    Session(#[source] std::io::Error),
    #[error("persist global trust: {0}")]
    Global(#[source] std::io::Error),
    #[error(
        "persist global trust failed ({global}); rollback session trust also failed ({rollback})"
    )]
    RollbackFailed {
        global: std::io::Error,
        rollback: std::io::Error,
    },
}

fn trust_path(dir: &Path) -> PathBuf {
    dir.join("trust.json")
}

fn read_trust(dir: &Path) -> std::io::Result<crate::trust::TrustConfig> {
    let path = trust_path(dir);
    let bytes = std::fs::read(&path)?;
    serde_json::from_slice(&bytes)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

fn write_trust(dir: &Path, trust: &crate::trust::TrustConfig) -> std::io::Result<()> {
    if dir.as_os_str().is_empty() {
        return Ok(());
    }
    let bytes = serde_json::to_vec_pretty(trust)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    crate::platform::atomic_replace(&trust_path(dir), &bytes)
}

fn load_goal(dir: &Path) -> Option<String> {
    if dir.as_os_str().is_empty() {
        return None;
    }
    let store = crate::memory::goal::GoalStore::at(dir);
    match store.get() {
        Ok(s) if !s.is_empty() => Some(s),
        _ => None,
    }
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct PersistedContextState {
    #[serde(default)]
    provider: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    window_tokens: u64,
    #[serde(default)]
    estimated_window_tokens: u64,
    #[serde(default)]
    window_budget: u64,
}

impl PersistedContextState {
    fn path(dir: &Path) -> PathBuf {
        dir.join("context_state.json")
    }

    fn load(dir: &Path) -> Self {
        match std::fs::read_to_string(Self::path(dir)) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    fn save(&self, dir: &Path) {
        if dir.as_os_str().is_empty() {
            return;
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(Self::path(dir), &json);
        }
    }
}

/// Builds the flow registry and its permission broker as one unit. The broker
/// authenticates requesters against this exact registry, so both must be the
/// same Arc for every session constructor.
fn new_permission_pipeline(
    sink: &EventSink,
    stream: &broadcast::Sender<StreamFrame>,
) -> (
    std::sync::Arc<crate::tools::agent_ctrl::FlowRegistry>,
    std::sync::Arc<crate::permission::PermissionBroker>,
) {
    let flow_registry = std::sync::Arc::new(crate::tools::agent_ctrl::FlowRegistry::new());
    let broker = crate::permission::PermissionBroker::shared(std::sync::Arc::clone(&flow_registry));
    broker.set_audit_projector(crate::permission_audit::PermissionAuditProjector::new(
        sink.clone(),
        stream.clone(),
    ));
    (flow_registry, broker)
}

fn default_project_index(root: &Path) -> Option<std::sync::Arc<crate::index::AnchorIndex>> {
    match crate::index::AnchorIndex::open_project(root) {
        Ok(idx) => Some(std::sync::Arc::new(idx)),
        Err(e) => {
            crate::notify!(
                warn,
                "project index unavailable at {} — history search disabled: {e}",
                root.display()
            );
            None
        }
    }
}

impl Session {
    pub fn open(root: impl AsRef<Path>) -> std::io::Result<Self> {
        Self::open_with_redactor(root, None)
    }

    pub fn open_with_trust(
        root: impl AsRef<Path>,
        trust: crate::trust::TrustConfig,
    ) -> std::io::Result<Self> {
        let root_ref = root.as_ref();
        let project_index = default_project_index(root_ref);
        Self::open_with_context_and_trust(root_ref, None, project_index, trust)
    }

    pub fn open_with_redactor(
        root: impl AsRef<Path>,
        redactor: Option<std::sync::Arc<crate::redact::Redactor>>,
    ) -> std::io::Result<Self> {
        let root_ref = root.as_ref();
        let project_index = default_project_index(root_ref);
        Self::open_with_context_and_trust(
            root_ref,
            redactor,
            project_index,
            crate::trust::TrustConfig::default(),
        )
    }

    pub fn open_with_context_and_trust(
        root: impl AsRef<Path>,
        redactor: Option<std::sync::Arc<crate::redact::Redactor>>,
        project_index: Option<std::sync::Arc<crate::index::AnchorIndex>>,
        trust: crate::trust::TrustConfig,
    ) -> std::io::Result<Self> {
        let session = Self::open_with_context_inner(root, redactor, project_index)?;
        write_trust(&session.dir, &trust)?;
        session.trust.send_replace(trust);
        Ok(session)
    }

    pub fn open_with_context(
        root: impl AsRef<Path>,
        redactor: Option<std::sync::Arc<crate::redact::Redactor>>,
        project_index: Option<std::sync::Arc<crate::index::AnchorIndex>>,
    ) -> std::io::Result<Self> {
        Self::open_with_context_and_trust(
            root,
            redactor,
            project_index,
            crate::trust::TrustConfig::default(),
        )
    }

    fn open_with_context_inner(
        root: impl AsRef<Path>,
        redactor: Option<std::sync::Arc<crate::redact::Redactor>>,
        project_index: Option<std::sync::Arc<crate::index::AnchorIndex>>,
    ) -> std::io::Result<Self> {
        let id = SessionId::now();
        let dir = root.as_ref().join("sessions").join(id.to_string());
        if let Some(ls) = crate::notify::log_sink() {
            ls.set_session_id(Some(id.to_string()));
        }
        let writer = EventWriter::spawn_full(
            &dir,
            redactor.clone(),
            project_index.clone(),
            Some(id.to_string()),
        )?;
        if let Err(e) = crate::session_meta::SessionMeta::from_cwd().save(&dir) {
            crate::notify!(error, "session meta write failed: {e}");
        }
        let mut sink = EventSink::new().with_forwarder(writer.sender());
        if let Some(r) = redactor {
            sink = sink.with_redactor(r);
        }
        let (injection_tx, _) = broadcast::channel(32);
        let (stream_tx, _) = broadcast::channel(2048);
        let (context_watch, context_rx) = watch::channel(ContextSnapshot::default());
        let (goal_watch, goal_rx) = watch::channel(None);
        let (attach_watch, attach_rx) = watch::channel(0);
        let (todos_watch, todos_rx) = watch::channel(Vec::new());
        let (plans_watch, plans_rx) = watch::channel(Vec::new());
        let events_handle = sink.events_handle();
        let output_store = std::sync::Arc::new(crate::tools::tool_output::OutputStore::at(&dir));
        let (flow_registry, permission_broker) = new_permission_pipeline(&sink, &stream_tx);
        let deferred_form_inbox =
            std::sync::Arc::new(DeferredFormInbox::new(sink.clone(), Vec::new()));
        let goal_control = crate::goal::GoalController::open(
            crate::memory::goal::GoalStore::at(&dir).with_notify(goal_watch.clone()),
            id.to_string(),
        )?;
        goal_control.bind_events(sink.clone());
        Ok(Self {
            flow_instance: None,
            configuration: Default::default(),
            project: None,
            instance_writer: Default::default(),
            models: Default::default(),
            mcp_projection: Default::default(),
            watch_hub: goal_control.watch_hub.clone(),
            goal_control,
            goal_turn: Mutex::new(None),
            id,
            dir,
            writer: std::sync::Mutex::new(Some(writer)),
            sink,
            message_stream: crate::message_stream::MessageStream::new(events_handle),
            messages: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            output_store: output_store.clone(),
            tool_output_budget: Mutex::new(Default::default()),
            turn: TurnState::new(),
            watch: WatchHub {
                stream_tx,
                context: context_watch,
                goal: goal_watch,
                attach: attach_watch,
                todos: todos_watch,
                plans: plans_watch,
                _keepalive: (context_rx, goal_rx, attach_rx, todos_rx, plans_rx),
            },
            flow_registry,
            permission_broker,
            trust: watch::channel(crate::trust::TrustConfig::default()).0,
            trust_update_lock: std::sync::Mutex::new(()),
            input_preferences: None,
            current_root: std::sync::Mutex::new(None),
            successful_flow_count: std::sync::atomic::AtomicU64::new(0),
            organization: Default::default(),
            suggestions: Default::default(),
            prompt_suggestions: Default::default(),
            compaction: CompactionState::new(),
            interactions: InteractionServices::new(deferred_form_inbox.clone()),
            injection_queue: Mutex::new(Vec::new()),
            injected_submissions: Mutex::new(HashMap::new()),
            injection_tx,
            submission_queue: Mutex::new(VecDeque::new()),
            submission_watch: watch::channel(Vec::new()).0,
            deferred_form_inbox,
            last_image_user_msg: Mutex::new(None),
            pending_images: Mutex::new(Vec::new()),
            read_files: std::sync::Arc::new(
                std::sync::Mutex::new(std::collections::HashSet::new()),
            ),
            fs_access_mode: Mutex::new(None),
            project_index,
        })
    }

    pub fn open_existing(root: impl AsRef<Path>, sid: &str) -> Result<Self, SessionOpenError> {
        Self::open_existing_with_redactor(root, sid, None)
    }

    pub fn open_existing_with_trust(
        root: impl AsRef<Path>,
        sid: &str,
        trust: crate::trust::TrustConfig,
    ) -> Result<Self, SessionOpenError> {
        let root_ref = root.as_ref();
        let project_index = default_project_index(root_ref);
        Self::open_existing_with_context_and_trust(root_ref, sid, None, project_index, trust)
    }

    pub fn open_existing_with_redactor(
        root: impl AsRef<Path>,
        sid: &str,
        redactor: Option<std::sync::Arc<crate::redact::Redactor>>,
    ) -> Result<Self, SessionOpenError> {
        let project_index = default_project_index(root.as_ref());
        Self::open_existing_with_context_and_trust(
            root,
            sid,
            redactor,
            project_index,
            crate::trust::TrustConfig::default(),
        )
    }

    pub fn open_existing_with_context_and_trust(
        root: impl AsRef<Path>,
        sid: &str,
        redactor: Option<std::sync::Arc<crate::redact::Redactor>>,
        project_index: Option<std::sync::Arc<crate::index::AnchorIndex>>,
        global_trust: crate::trust::TrustConfig,
    ) -> Result<Self, SessionOpenError> {
        Self::open_existing_with_context_trust_and_observer(
            root,
            sid,
            redactor,
            project_index,
            global_trust,
            None,
        )
    }

    pub fn open_existing_with_replay_observer(
        root: impl AsRef<Path>,
        sid: &str,
        redactor: Option<std::sync::Arc<crate::redact::Redactor>>,
        project_index: Option<std::sync::Arc<crate::index::AnchorIndex>>,
        global_trust: crate::trust::TrustConfig,
        observer: &mut dyn TranscriptReplayObserver,
    ) -> Result<Self, SessionOpenError> {
        Self::open_existing_with_context_trust_and_observer(
            root,
            sid,
            redactor,
            project_index,
            global_trust,
            Some(observer),
        )
    }

    fn open_existing_with_context_trust_and_observer(
        root: impl AsRef<Path>,
        sid: &str,
        redactor: Option<std::sync::Arc<crate::redact::Redactor>>,
        project_index: Option<std::sync::Arc<crate::index::AnchorIndex>>,
        global_trust: crate::trust::TrustConfig,
        observer: Option<&mut dyn TranscriptReplayObserver>,
    ) -> Result<Self, SessionOpenError> {
        let session =
            Self::open_existing_with_context_inner(root, sid, redactor, project_index, observer)?;
        let path = trust_path(&session.dir);
        let trust = if path.exists() {
            read_trust(&session.dir).map_err(|source| SessionOpenError::Trust {
                path: path.clone(),
                source,
            })?
        } else {
            write_trust(&session.dir, &global_trust).map_err(|source| SessionOpenError::Trust {
                path: path.clone(),
                source,
            })?;
            global_trust
        };
        session.trust.send_replace(trust);
        Ok(session)
    }

    pub fn open_existing_with_context(
        root: impl AsRef<Path>,
        sid: &str,
        redactor: Option<std::sync::Arc<crate::redact::Redactor>>,
        project_index: Option<std::sync::Arc<crate::index::AnchorIndex>>,
    ) -> Result<Self, SessionOpenError> {
        Self::open_existing_with_context_and_trust(
            root,
            sid,
            redactor,
            project_index,
            crate::trust::TrustConfig::default(),
        )
    }

    fn open_existing_with_context_inner(
        root: impl AsRef<Path>,
        sid: &str,
        redactor: Option<std::sync::Arc<crate::redact::Redactor>>,
        project_index: Option<std::sync::Arc<crate::index::AnchorIndex>>,
        observer: Option<&mut dyn TranscriptReplayObserver>,
    ) -> Result<Self, SessionOpenError> {
        let id = SessionId::parse(sid).map_err(|_| SessionOpenError::InvalidId {
            sid: sid.to_string(),
        })?;
        let dir = root.as_ref().join("sessions").join(id.to_string());
        if let Some(ls) = crate::notify::log_sink() {
            ls.set_session_id(Some(id.to_string()));
        }
        if !dir.exists() {
            return Err(SessionOpenError::NotFound {
                sid: sid.to_string(),
                dir: dir.clone(),
            });
        }
        let writer = EventWriter::spawn_full(
            &dir,
            redactor.clone(),
            project_index.clone(),
            Some(id.to_string()),
        )
        .map_err(SessionOpenError::WriterInit)?;
        let mut sink = EventSink::new().with_forwarder(writer.sender());
        if let Some(r) = redactor {
            sink = sink.with_redactor(r);
        }
        let events_path = dir.join("events.jsonl");
        let replay = SessionReplay::from_path(&events_path, observer)?;
        let initial_msgs = replay.compacted_messages;
        let messages = initial_msgs
            .iter()
            .map(|(_, message)| message.clone())
            .collect();
        let checkpoint_epoch = replayed_checkpoint_epoch(&initial_msgs);
        let all_msgs = replay.all_messages;
        if let Some(last_seq) = replay.last_seq {
            sink.restore_seq(last_seq);
        }
        let mut initial_context = replay.context;
        let persisted = PersistedContextState::load(&dir);
        if !persisted.model.is_empty() {
            initial_context.model = persisted.model.clone();
        }
        if !persisted.provider.is_empty() {
            initial_context.provider = persisted.provider.clone();
        }
        initial_context.window_tokens = persisted.window_tokens;
        initial_context.window_budget = persisted.window_budget;
        let initial_goal = load_goal(&dir);
        let (injection_tx, _) = broadcast::channel(32);
        let (stream_tx, _) = broadcast::channel(2048);
        let (context_watch, context_rx) = watch::channel(initial_context);
        let (goal_watch, goal_rx) = watch::channel(initial_goal);
        let (attach_watch, attach_rx) = watch::channel(0);
        let (todos_watch, todos_rx) = watch::channel(Vec::new());
        let (plans_watch, plans_rx) = watch::channel(Vec::new());
        let events_handle = sink.events_handle();
        let output_store = std::sync::Arc::new(crate::tools::tool_output::OutputStore::at(&dir));
        let (flow_registry, permission_broker) = new_permission_pipeline(&sink, &stream_tx);
        let deferred_form_inbox = std::sync::Arc::new(DeferredFormInbox::new(
            sink.clone(),
            replay.deferred_form_answers,
        ));
        let goal_control = crate::goal::GoalController::open(
            crate::memory::goal::GoalStore::at(&dir).with_notify(goal_watch.clone()),
            id.to_string(),
        )
        .map_err(|source| SessionOpenError::Replay {
            path: dir.join("goal.json"),
            source,
        })?;
        goal_control.bind_events(sink.clone());
        Ok(Self {
            flow_instance: None,
            configuration: Default::default(),
            project: None,
            instance_writer: Default::default(),
            models: Default::default(),
            mcp_projection: Default::default(),
            watch_hub: goal_control.watch_hub.clone(),
            goal_control,
            goal_turn: Mutex::new(None),
            id,
            dir,
            writer: std::sync::Mutex::new(Some(writer)),
            sink,
            message_stream: crate::message_stream::MessageStream::with_initial(
                events_handle,
                initial_msgs,
                all_msgs,
            ),
            messages: std::sync::Arc::new(std::sync::Mutex::new(messages)),
            output_store: output_store.clone(),
            tool_output_budget: Mutex::new(Default::default()),
            turn: TurnState::new(),
            watch: WatchHub {
                stream_tx,
                context: context_watch,
                goal: goal_watch,
                attach: attach_watch,
                todos: todos_watch,
                plans: plans_watch,
                _keepalive: (context_rx, goal_rx, attach_rx, todos_rx, plans_rx),
            },
            flow_registry,
            permission_broker,
            trust: watch::channel(crate::trust::TrustConfig::default()).0,
            trust_update_lock: std::sync::Mutex::new(()),
            input_preferences: None,
            current_root: std::sync::Mutex::new(None),
            successful_flow_count: std::sync::atomic::AtomicU64::new(0),
            organization: Default::default(),
            suggestions: Default::default(),
            prompt_suggestions: Default::default(),
            compaction: {
                let c = CompactionState::new();
                c.restore_context_epoch(checkpoint_epoch);
                if persisted.window_tokens > 0 {
                    if persisted.provider.is_empty() || persisted.estimated_window_tokens == 0 {
                        c.store_model_window(&persisted.model, persisted.window_tokens);
                    } else {
                        c.store_calibrated_model_window(
                            &persisted.provider,
                            &persisted.model,
                            persisted.window_tokens,
                            persisted.estimated_window_tokens,
                        );
                    }
                }
                c
            },
            interactions: InteractionServices::new(deferred_form_inbox.clone()),
            injection_queue: Mutex::new(Vec::new()),
            injected_submissions: Mutex::new(HashMap::new()),
            injection_tx,
            submission_queue: Mutex::new(VecDeque::new()),
            submission_watch: watch::channel(Vec::new()).0,
            deferred_form_inbox,
            last_image_user_msg: Mutex::new(None),
            pending_images: Mutex::new(Vec::new()),
            read_files: std::sync::Arc::new(
                std::sync::Mutex::new(std::collections::HashSet::new()),
            ),
            fs_access_mode: Mutex::new(None),
            project_index,
        })
    }

    pub fn open_ephemeral() -> Self {
        Self::ephemeral_with_sink(EventSink::new())
    }

    fn ephemeral_with_sink(sink: EventSink) -> Self {
        let (injection_tx, _) = broadcast::channel(32);
        let (stream_tx, _) = broadcast::channel(2048);
        let (context_watch, context_rx) = watch::channel(ContextSnapshot::default());
        let (goal_watch, goal_rx) = watch::channel(None);
        let (attach_watch, attach_rx) = watch::channel(0);
        let (todos_watch, todos_rx) = watch::channel(Vec::new());
        let (plans_watch, plans_rx) = watch::channel(Vec::new());
        let events_handle = sink.events_handle();
        let output_store = std::sync::Arc::new(crate::tools::tool_output::OutputStore::default());
        let (flow_registry, permission_broker) = new_permission_pipeline(&sink, &stream_tx);
        let deferred_form_inbox =
            std::sync::Arc::new(DeferredFormInbox::new(sink.clone(), Vec::new()));
        let id = SessionId::now();
        let goal_control = crate::goal::GoalController::ephemeral(id.to_string());
        goal_control.bind_events(sink.clone());
        Self {
            flow_instance: None,
            configuration: Default::default(),
            project: None,
            instance_writer: Default::default(),
            models: Default::default(),
            mcp_projection: Default::default(),
            watch_hub: goal_control.watch_hub.clone(),
            goal_control,
            goal_turn: Mutex::new(None),
            id,
            dir: PathBuf::new(),
            writer: std::sync::Mutex::new(None),
            sink,
            message_stream: crate::message_stream::MessageStream::new(events_handle),
            messages: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            output_store: output_store.clone(),
            tool_output_budget: Mutex::new(Default::default()),
            turn: TurnState::new(),
            watch: WatchHub {
                stream_tx,
                context: context_watch,
                goal: goal_watch,
                attach: attach_watch,
                todos: todos_watch,
                plans: plans_watch,
                _keepalive: (context_rx, goal_rx, attach_rx, todos_rx, plans_rx),
            },
            flow_registry,
            permission_broker,
            trust: watch::channel(crate::trust::TrustConfig::default()).0,
            trust_update_lock: std::sync::Mutex::new(()),
            input_preferences: None,
            current_root: std::sync::Mutex::new(None),
            successful_flow_count: std::sync::atomic::AtomicU64::new(0),
            organization: Default::default(),
            suggestions: Default::default(),
            prompt_suggestions: Default::default(),
            compaction: CompactionState::new(),
            interactions: InteractionServices::new(deferred_form_inbox.clone()),
            injection_queue: Mutex::new(Vec::new()),
            injected_submissions: Mutex::new(HashMap::new()),
            injection_tx,
            submission_queue: Mutex::new(VecDeque::new()),
            submission_watch: watch::channel(Vec::new()).0,
            deferred_form_inbox,
            last_image_user_msg: Mutex::new(None),
            pending_images: Mutex::new(Vec::new()),
            read_files: std::sync::Arc::new(
                std::sync::Mutex::new(std::collections::HashSet::new()),
            ),
            fs_access_mode: Mutex::new(None),
            project_index: None,
        }
    }

    /// Isolated execution context for one persistent instance. Persistence is owned by its FlowStore.
    pub fn open_instance_context(address: crate::flow_store::FlowRef) -> Self {
        Self::restore_instance_context(
            EventSink::new(),
            address,
            Default::default(),
            None,
            Vec::new(),
            Vec::new(),
            None,
            None,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn restore_instance_context(
        sink: EventSink,
        address: crate::flow_store::FlowRef,
        configuration: crate::flow_store::SessionConfiguration,
        project: Option<crate::storage::ProjectContext>,
        messages: Vec<Message>,
        history: Vec<Message>,
        checkpoint: Option<&[Message]>,
        goal: Option<crate::memory::goal::GoalRecord>,
        history_head: Option<crate::flow_store::branches::HistoryHead>,
    ) -> Self {
        let mut context = Self::ephemeral_with_sink(sink);
        context.id = SessionId(address.session_id.0);
        context.goal_control =
            crate::goal::GoalController::for_instance(address.instance_id.to_string(), goal);
        context
            .watch
            .goal
            .send_replace(context.goal_control.record().map(|goal| goal.objective));
        context.goal_control.bind_events(context.sink.clone());
        context.watch_hub = context.goal_control.watch_hub.clone();
        context.flow_instance = Some(address);
        context
            .deferred_form_inbox
            .instance
            .set(context.flow_instance.clone().unwrap())
            .unwrap();
        context.configuration = configuration;
        context.project = project;
        // Seed the same message projection used by live delivery without emitting new events or notifications.
        // These sequence numbers are local projection positions, not authoritative journal cursors.
        let initial: Vec<_> = messages
            .iter()
            .cloned()
            .enumerate()
            .map(|(index, message)| ((index + 1) as u64, message))
            .collect();
        let full = history
            .into_iter()
            .enumerate()
            .map(|(index, message)| ((index + 1) as u64, message))
            .collect::<Vec<_>>();
        context
            .sink
            .restore_seq(messages.len().max(full.len()) as u64);
        context.message_stream = crate::message_stream::MessageStream::with_initial(
            context.sink.events_handle(),
            initial,
            full,
        )
        .with_history_head(history_head);
        *context.messages.lock().unwrap() = messages;
        if let Some(messages) = checkpoint {
            context.compaction.update_context_epoch(messages);
        }
        context
    }

    pub(crate) fn bind_instance_writer(&self, writer: crate::flow_runtime::context::ContextWriter) {
        assert!(
            self.deferred_form_inbox.writer.set(writer.clone()).is_ok(),
            "form writer already bound"
        );
        assert!(
            self.instance_writer.set(writer).is_ok(),
            "instance writer already bound"
        );
    }

    pub(crate) fn configure_instance_compact_reviews(
        &mut self,
        owner_lifetime: tokio_util::sync::CancellationToken,
        retain_without_observer: bool,
    ) {
        if let crate::flow_store::SessionConfiguration::Atman(source) = &self.configuration
            && let Ok(Some(mode)) = crate::config_hub::ConfigHub::from_source(source)
                .and_then(|hub| hub.compact_review_mode())
        {
            self.set_compact_review_mode(mode);
        }
        self.interactions.compact_reviews = std::sync::Arc::new(CompactReviewRegistry::with_owner(
            owner_lifetime,
            retain_without_observer,
        ));
    }

    /// Apply one bounded synchronous owner effect under the original instance's authority fence and acknowledgement.
    pub async fn apply_instance_effect<T: Send + 'static>(
        &self,
        effect: impl FnOnce() -> T + Send + 'static,
    ) -> std::io::Result<T> {
        match self.instance_writer.get() {
            Some(writer) => writer.apply_effect(effect).await,
            None if self.flow_instance().is_some() => Err(std::io::Error::other(
                "instance effect requires its original writer",
            )),
            None => Ok(effect()),
        }
    }

    pub(crate) fn bind_instance_storage(
        &mut self,
        directory: Option<&Path>,
        outputs: std::sync::Arc<crate::tools::tool_output::OutputStore>,
    ) {
        self.dir = directory.map(Path::to_path_buf).unwrap_or_default();
        self.output_store = outputs;
    }

    pub(crate) fn project_instance_goal(&self, record: Option<crate::memory::goal::GoalRecord>) {
        assert!(self.flow_instance.is_some(), "instance goal projection");
        self.watch
            .goal
            .send_replace(record.as_ref().map(|goal| goal.objective.clone()));
        self.goal_control.project_record(record);
    }

    pub(crate) fn project_selected_history(
        &self,
        selected: crate::flow_store::history_operation::SelectedHistory,
    ) {
        self.sink
            .advance_seq_floor(selected.messages.len().max(selected.history.len()) as u64);
        self.message_stream
            .select_history(&selected.messages, selected.history, selected.head);
        let estimated = crate::compaction::estimate_tokens_for_messages(&selected.messages);
        let retired = std::mem::replace(
            &mut *self.messages.lock().expect("context messages poisoned"),
            selected.messages,
        );
        drop(retired);
        self.compaction
            .restore_context_epoch(selected.checkpoint_epoch);
        *self
            .compaction
            .model_window
            .lock()
            .expect("context window measurement lock poisoned") = ModelWindowMeasurement::default();
        *self
            .compaction
            .last_context_usage
            .lock()
            .expect("context usage lock poisoned") = LastContextUsageStore::default();
        *self
            .compaction
            .last_context_prefix
            .lock()
            .expect("context prefix lock poisoned") = Default::default();
        self.watch
            .context
            .send_modify(|snapshot| snapshot.window_tokens = estimated);
    }

    pub fn flow_instance(&self) -> Option<&crate::flow_store::FlowRef> {
        self.flow_instance.as_ref()
    }

    pub(crate) fn project_instance_planning(
        &self,
        state: &crate::flow_store::planning::PlanningSnapshot,
    ) {
        assert!(self.flow_instance.is_some(), "instance planning projection");
        self.watch.todos.send_if_modified(|todos| {
            if *todos == state.todos {
                return false;
            }
            *todos = state.todos.clone();
            true
        });
        self.watch.plans.send_if_modified(|plans| {
            if *plans == state.plans {
                return false;
            }
            *plans = state.plans.clone();
            true
        });
    }

    pub fn project_index(&self) -> Option<std::sync::Arc<crate::index::AnchorIndex>> {
        self.project_index.clone()
    }

    pub fn approval(&self) -> std::sync::Arc<ApprovalRegistry> {
        self.interactions.approval.clone()
    }

    pub fn permission_broker(&self) -> std::sync::Arc<crate::permission::PermissionBroker> {
        std::sync::Arc::clone(&self.permission_broker)
    }

    pub fn trust_config(&self) -> crate::trust::TrustConfig {
        if let Some(preferences) = &self.input_preferences {
            let preferences = preferences.borrow();
            if preferences.is_loaded() {
                return preferences.trust.clone();
            }
            return crate::trust::TrustConfig {
                mode: crate::trust::TrustMode::Calm,
                ..preferences.trust.clone()
            };
        }
        self.trust.borrow().clone()
    }

    pub(crate) fn bind_input_preferences(
        &mut self,
        preferences: Option<
            watch::Receiver<crate::user_input::preferences::EffectiveInputPreferences>,
        >,
    ) {
        self.input_preferences = preferences;
    }

    /// Resolved ordinary Session settings for this Flow's current owner.
    pub fn input_preferences(
        &self,
    ) -> Option<crate::user_input::preferences::EffectiveInputPreferences> {
        let settings = self.input_preferences.as_ref()?.borrow();
        settings.is_loaded().then(|| settings.clone())
    }

    pub fn subscribe_trust(&self) -> watch::Receiver<crate::trust::TrustConfig> {
        self.trust.subscribe()
    }

    pub fn update_trust(
        &self,
        trust: crate::trust::TrustConfig,
        persist_global: impl FnOnce(&crate::trust::TrustConfig) -> std::io::Result<()>,
    ) -> Result<(), TrustUpdateError> {
        let _guard = self.trust_update_lock.lock().unwrap();
        let previous = self.trust_config();
        write_trust(&self.dir, &trust).map_err(TrustUpdateError::Session)?;
        if let Err(global) = persist_global(&trust) {
            return match write_trust(&self.dir, &previous) {
                Ok(()) => Err(TrustUpdateError::Global(global)),
                Err(rollback) => Err(TrustUpdateError::RollbackFailed { global, rollback }),
            };
        }
        self.trust.send_replace(trust);
        Ok(())
    }

    pub fn compact_reviews(&self) -> std::sync::Arc<CompactReviewRegistry> {
        self.interactions.compact_reviews.clone()
    }

    pub fn forms(&self) -> std::sync::Arc<FormRegistry> {
        self.interactions.forms.clone()
    }

    pub fn fs_access_mode(&self) -> Option<crate::fs_access::FsAccessMode> {
        *self.fs_access_mode.lock().unwrap()
    }

    pub fn set_fs_access_mode(&self, mode: crate::fs_access::FsAccessMode) {
        *self.fs_access_mode.lock().unwrap() = Some(mode);
    }

    pub fn compact_review_mode(&self) -> CompactReviewMode {
        *self.compaction.review_mode.lock().unwrap()
    }

    pub fn set_compact_review_mode(&self, mode: CompactReviewMode) {
        *self.compaction.review_mode.lock().unwrap() = mode;
    }

    pub fn read_files(
        &self,
    ) -> std::sync::Arc<std::sync::Mutex<std::collections::HashSet<std::path::PathBuf>>> {
        self.read_files.clone()
    }

    pub fn output_store(&self) -> std::sync::Arc<crate::tools::tool_output::OutputStore> {
        self.output_store.clone()
    }

    pub fn set_tool_output_budget(&self, budget: crate::tools::tool_output::ToolOutputBudget) {
        *self.tool_output_budget.lock().unwrap() = budget;
    }

    pub fn tool_output_budget(&self) -> crate::tools::tool_output::ToolOutputBudget {
        *self.tool_output_budget.lock().unwrap()
    }

    pub fn mark_file_read(&self, path: &std::path::Path) {
        if let Ok(mut set) = self.read_files.lock() {
            set.insert(path.to_path_buf());
            if let Ok(canonical) = std::fs::canonicalize(path) {
                set.insert(canonical);
            }
        }
    }

    pub fn stream_tx(&self) -> broadcast::Sender<StreamFrame> {
        self.watch.stream_tx.clone()
    }

    pub fn set_current_root(&self, handle: String) {
        *self.current_root.lock().unwrap() = Some(handle);
    }

    pub fn current_root(&self) -> Option<String> {
        self.current_root.lock().unwrap().clone()
    }

    pub fn clear_current_root(&self) {
        *self.current_root.lock().unwrap() = None;
    }

    pub fn record_successful_flow(&self) -> Option<u64> {
        let count = self
            .successful_flow_count
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        is_auto_name_threshold(count).then_some(count)
    }

    pub fn successful_flow_count(&self) -> u64 {
        self.successful_flow_count
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn stream_subscribe(&self) -> broadcast::Receiver<StreamFrame> {
        self.watch.stream_tx.subscribe()
    }

    pub fn id(&self) -> &SessionId {
        &self.id
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// A memory-only execution context never supplies an empty filesystem path.
    pub fn storage_directory(&self) -> Option<&Path> {
        (!self.dir.as_os_str().is_empty()).then_some(self.dir.as_path())
    }

    pub fn transcript_since_open(&self) -> Vec<crate::projection::message_window::TranscriptEntry> {
        crate::event_log::replay::transcript_from_envelopes(&self.sink.snapshot_envelopes())
    }

    pub fn transcript_replay(&self) -> Vec<crate::projection::message_window::TranscriptEntry> {
        let Some(path) = self.events_path() else {
            return Vec::new();
        };
        replay_transcript_from(&path).unwrap_or_default()
    }

    pub fn events_path(&self) -> Option<std::path::PathBuf> {
        self.writer
            .lock()
            .unwrap()
            .as_ref()
            .map(|w| w.events_path().to_path_buf())
    }

    pub fn activity_summary(&self) -> crate::activity::ActivitySummary {
        crate::activity::summarize_events(&self.sink.snapshot_envelopes())
    }

    pub async fn plan_system_prompt(&self) -> Option<String> {
        if self.flow_instance.is_some() {
            return self
                .watch
                .plans
                .borrow()
                .iter()
                .max_by_key(|plan| plan.updated_at)
                .map(crate::tools::plan::render_plan);
        }
        let store = crate::memory::plan::PlanStore::at(&self.dir);
        let plan = store.latest().await.ok().flatten()?;
        Some(crate::tools::plan::render_plan(&plan))
    }

    pub fn goal(&self) -> Option<String> {
        if self.flow_instance.is_some() {
            return self.goal_control.record().map(|goal| goal.objective);
        }
        if let Some(cached) = self.watch.goal.borrow().clone() {
            return Some(cached);
        }
        load_goal(&self.dir)
    }

    pub fn subscribe_goal(&self) -> watch::Receiver<Option<String>> {
        self.watch.goal.subscribe()
    }

    pub fn goal_watch(&self) -> &watch::Sender<Option<String>> {
        &self.watch.goal
    }

    pub fn subscribe_context(&self) -> watch::Receiver<ContextSnapshot> {
        self.watch.context.subscribe()
    }

    pub fn subscribe_attach(&self) -> watch::Receiver<usize> {
        self.watch.attach.subscribe()
    }

    pub fn subscribe_pending_approvals(&self) -> watch::Receiver<Vec<PendingApproval>> {
        self.interactions.approval.subscribe()
    }

    pub fn meta(&self) -> Option<crate::session_meta::SessionMeta> {
        crate::session_meta::SessionMeta::load(self.storage_directory()?)
    }

    pub fn request_manual_compact(&self) {
        self.compaction
            .manual_pending
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn take_manual_compact_request(&self) -> bool {
        self.compaction
            .manual_pending
            .swap(false, std::sync::atomic::Ordering::SeqCst)
    }

    pub fn set_goal(&self, goal: Option<String>) {
        let _ = self.watch.goal.send(goal);
    }

    pub fn set_attach_count(&self, count: usize) {
        let _ = self.watch.attach.send(count);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_llm_call(
        &self,
        model: &str,
        tokens_in: u64,
        tokens_out: u64,
        cache_read: u64,
        cache_write: u64,
        ttft_ms: Option<u64>,
        tokens_per_sec: Option<f64>,
    ) {
        self.record_llm_usage(
            None,
            model,
            tokens_in,
            tokens_out,
            cache_read,
            cache_write,
            ttft_ms,
            tokens_per_sec,
            true,
            None,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_context_plan_call(
        &self,
        provider: &str,
        model: &str,
        plan_id: crate::context_plan::ContextPlanId,
        call_purpose: crate::context_plan::ContextCallPurpose,
        call_identity: crate::context_plan::ContextCallIdentity,
        measured_context_tokens: Option<&crate::context_plan::ContextTokenLanes>,
        usage: &crate::provider::TokenUsage,
        ttft_ms: Option<u64>,
        tokens_per_sec: Option<f64>,
    ) {
        let key = crate::context_plan::ContextUsageKey {
            provider: provider.to_string(),
            model: model.to_string(),
            call_purpose,
            call_identity: call_identity.clone(),
        };
        let record = crate::context_plan::ContextUsageRecord {
            plan_id,
            usage: usage.clone(),
        };
        self.compaction
            .last_context_usage
            .lock()
            .expect("context usage lock poisoned")
            .insert(key, record);

        let total_input = usage.prompt_input();
        self.watch.context.send_modify(|snap| {
            let bucket_idx = snap
                .usage_buckets
                .iter()
                .position(|bucket| {
                    bucket.provider == provider
                        && bucket.model == model
                        && bucket.call_purpose == call_purpose
                        && bucket.call_scope == call_identity.scope
                })
                .unwrap_or_else(|| {
                    snap.usage_buckets.push(ContextUsageBucket {
                        provider: provider.to_string(),
                        model: model.to_string(),
                        call_purpose,
                        call_scope: call_identity.scope,
                        ..Default::default()
                    });
                    snap.usage_buckets.len() - 1
                });
            let bucket = &mut snap.usage_buckets[bucket_idx];
            bucket.calls = bucket.calls.saturating_add(1);
            bucket.tokens_in = bucket.tokens_in.saturating_add(total_input);
            bucket.tokens_out = bucket.tokens_out.saturating_add(usage.output);
            bucket.cache_read = bucket.cache_read.saturating_add(usage.cached_input);
            bucket.cache_write = bucket.cache_write.saturating_add(usage.cache_write);
        });

        let updates_model_window = matches!(
            (call_identity.scope, call_purpose),
            (
                crate::context_plan::ContextCallScope::Root,
                crate::context_plan::ContextCallPurpose::General
            )
        );
        self.record_llm_usage(
            Some(provider),
            model,
            total_input,
            usage.output,
            usage.cached_input,
            usage.cache_write,
            ttft_ms,
            tokens_per_sec,
            updates_model_window,
            measured_context_tokens.map(crate::context_plan::ContextTokenLanes::total),
        );
    }

    pub fn last_context_usage(
        &self,
        key: &crate::context_plan::ContextUsageKey,
    ) -> Option<crate::context_plan::ContextUsageRecord> {
        self.compaction
            .last_context_usage
            .lock()
            .expect("context usage lock poisoned")
            .get(key)
    }

    pub(crate) fn observe_context_prefix(
        &self,
        provider: &str,
        model: &str,
        call_purpose: crate::context_plan::ContextCallPurpose,
        call_identity: crate::context_plan::ContextCallIdentity,
        snapshot: crate::context_plan::ContextPrefixSnapshot,
    ) -> crate::context_plan::ContextCacheObservation {
        self.compaction
            .last_context_prefix
            .lock()
            .expect("context prefix lock poisoned")
            .observe(call_purpose, call_identity, provider, model, snapshot)
    }

    pub(crate) fn context_epoch(&self) -> Option<String> {
        let checkpoint = self.compaction.context_epoch();
        let Some(head) = self.history_head().filter(|head| head.version.get() != 0) else {
            return checkpoint;
        };
        let mut hash = blake3::Hasher::new();
        hash.update(b"atman.selected-history.context\0");
        hash.update(&serde_json::to_vec(&head).expect("history head must serialize"));
        if let Some(checkpoint) = checkpoint {
            hash.update(checkpoint.as_bytes());
        }
        Some(hash.finalize().to_hex().to_string())
    }

    #[allow(clippy::too_many_arguments)]
    fn record_llm_usage(
        &self,
        provider: Option<&str>,
        model: &str,
        tokens_in: u64,
        tokens_out: u64,
        cache_read: u64,
        cache_write: u64,
        ttft_ms: Option<u64>,
        tokens_per_sec: Option<f64>,
        updates_model_window: bool,
        estimated_input_tokens: Option<u64>,
    ) {
        if updates_model_window && tokens_in > 0 {
            if let (Some(provider), Some(estimated_input_tokens)) = (
                provider,
                estimated_input_tokens.filter(|tokens| *tokens > 0),
            ) {
                self.compaction.store_calibrated_model_window(
                    provider,
                    model,
                    tokens_in,
                    estimated_input_tokens,
                );
            } else {
                self.compaction.store_model_window(model, tokens_in);
            }
        }
        self.watch.context.send_modify(|snap| {
            snap.tokens_in = snap.tokens_in.saturating_add(tokens_in);
            snap.tokens_out = snap.tokens_out.saturating_add(tokens_out);
            snap.cache_read = snap.cache_read.saturating_add(cache_read);
            snap.cache_write = snap.cache_write.saturating_add(cache_write);
            if updates_model_window {
                snap.model = model.to_string();
                if let Some(provider) = provider {
                    snap.provider = provider.to_string();
                }
                snap.last_ttft_ms = ttft_ms.unwrap_or(0);
                snap.last_tokens_per_sec = tokens_per_sec.unwrap_or(0.0);
            }
        });
        if updates_model_window {
            self.refresh_window_snapshot();
        }
    }

    pub fn last_input_tokens(&self) -> u64 {
        self.compaction
            .model_window
            .lock()
            .expect("context window measurement lock poisoned")
            .tokens
    }

    pub(crate) fn calibrated_context_input_estimate(
        &self,
        provider: &str,
        model: &str,
        estimate: u64,
    ) -> u64 {
        self.compaction
            .calibrated_estimate(provider, model, estimate)
    }

    pub async fn acquire_compact_lock(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.compaction.lock.lock().await
    }

    pub async fn acquire_compact_lock_owned(&self) -> tokio::sync::OwnedMutexGuard<()> {
        self.compaction.lock.clone().lock_owned().await
    }

    pub fn compact_lock_handle(&self) -> std::sync::Arc<tokio::sync::Mutex<()>> {
        self.compaction.lock.clone()
    }

    pub fn refresh_window_snapshot(&self) {
        let model = self.last_model();
        let provider_tokens = self.compaction.model_window_for(&model).unwrap_or_default();
        let estimated = crate::compaction::estimate_tokens_for_messages(&self.messages());
        let window = if provider_tokens > 0 {
            provider_tokens
        } else {
            estimated
        };
        let budget = self
            .model_registry()
            .map_or(0, |models| models.model_info(&model).context_budget);
        self.watch.context.send_modify(|snap| {
            snap.window_tokens = window;
            if budget > 0 {
                snap.window_budget = budget;
            }
        });
        let snap = self.watch.context.borrow();
        let measurement = self.compaction.model_window_measurement();
        PersistedContextState {
            provider: measurement.provider,
            model,
            window_tokens: snap.window_tokens,
            estimated_window_tokens: measurement.estimated_tokens,
            window_budget: snap.window_budget,
        }
        .save(&self.dir);
    }

    pub fn cumulative_input_tokens(&self) -> u64 {
        self.watch.context.borrow().tokens_in
    }

    pub fn reset_input_tokens_to(&self, tokens: u64) {
        self.watch.context.send_modify(|snap| {
            snap.tokens_in = tokens;
        });
    }

    pub fn last_model(&self) -> String {
        self.watch.context.borrow().model.clone()
    }

    /// Check recorded resource bindings before claiming execution or consuming input.
    pub fn bind_executor(
        &self,
        executor: &crate::Executor,
    ) -> Result<(), crate::error::RuntimeError> {
        if self.flow_instance.is_some() {
            executor.validate_session_binding(&self.configuration, self.project.as_ref())?;
        }
        self.bind_model_registry(executor.providers.models().clone())?;
        let mut projection = self.mcp_projection.lock().unwrap();
        if let Some(service) = executor.tool_ctx.mcp_service() {
            if projection
                .as_ref()
                .is_some_and(|current| current.belongs_to(service))
            {
                return Ok(());
            }
            if projection
                .as_ref()
                .is_some_and(|current| !current.is_closed())
            {
                return Err(crate::error::RuntimeError::ToolFailed(
                    "session MCP service is already bound to another runtime".into(),
                ));
            }
            *projection = Some(service.project(self.watch.context.clone()));
        } else if projection.is_some() {
            return Err(crate::error::RuntimeError::ToolFailed(
                "executor is missing the session's MCP service".into(),
            ));
        }
        Ok(())
    }

    /// Validate durable configuration before binding this context to live provider connections.
    pub fn bind_provider_registry(
        &self,
        providers: &crate::provider::ProviderRegistry,
    ) -> Result<(), crate::error::RuntimeError> {
        if self.flow_instance.is_some() {
            crate::executor::validate_provider_binding(providers, &self.configuration)?;
        }
        self.bind_model_registry(providers.models().clone())
    }

    /// Bind the context to one model directory without allowing another host scope to replace it.
    pub fn bind_model_registry(
        &self,
        models: std::sync::Arc<crate::model_registry::ModelRegistry>,
    ) -> Result<(), crate::error::RuntimeError> {
        let bound = self.models.get_or_init(|| models.clone());
        if !std::sync::Arc::ptr_eq(bound, &models) {
            return Err(crate::error::RuntimeError::ToolFailed(
                "session is bound to a different model registry scope".into(),
            ));
        }
        Ok(())
    }

    /// Persistent contexts require host binding; unbound legacy contexts use the default directory.
    pub fn model_registry(&self) -> Option<&std::sync::Arc<crate::model_registry::ModelRegistry>> {
        self.models.get().or_else(|| {
            self.flow_instance
                .is_none()
                .then(crate::model_registry::default_registry)
        })
    }

    pub fn set_current_model(&self, model: impl Into<String>) {
        let model = model.into();
        let budget = self
            .model_registry()
            .map_or(0, |models| models.model_info(&model).context_budget);
        let estimated = crate::compaction::estimate_tokens_for_messages(&self.messages());
        let changed = self.last_model() != model;
        if changed {
            self.compaction.store_model_window(&model, estimated);
        }
        self.watch.context.send_modify(|snap| {
            if changed {
                snap.provider.clear();
                snap.window_tokens = estimated;
            }
            snap.model = model.clone();
            if budget > 0 {
                snap.window_budget = budget;
            }
        });
        let snap = self.watch.context.borrow();
        let measurement = self.compaction.model_window_measurement();
        PersistedContextState {
            provider: measurement.provider,
            model,
            window_tokens: snap.window_tokens,
            estimated_window_tokens: measurement.estimated_tokens,
            window_budget: snap.window_budget,
        }
        .save(&self.dir);
    }

    pub fn update_mcp_server(&self, status: crate::mcp::McpServerStatus) {
        self.watch.context.send_modify(|snap| {
            if let Some(existing) = snap.mcp_servers.iter_mut().find(|s| s.name == status.name) {
                *existing = status;
            } else {
                snap.mcp_servers.push(status);
            }
        });
    }

    pub fn set_memory_recent_count(&self, count: u16) {
        self.watch.context.send_modify(|snap| {
            snap.memory_recent_count = count;
        });
    }

    pub fn subscribe_todos(&self) -> watch::Receiver<Vec<crate::memory::todo::Todo>> {
        self.watch.todos.subscribe()
    }

    pub fn todos_watch(&self) -> &watch::Sender<Vec<crate::memory::todo::Todo>> {
        &self.watch.todos
    }

    pub fn subscribe_plans(&self) -> watch::Receiver<Vec<crate::memory::plan::Plan>> {
        self.watch.plans.subscribe()
    }

    pub fn plans_watch(&self) -> &watch::Sender<Vec<crate::memory::plan::Plan>> {
        &self.watch.plans
    }

    pub async fn refresh_plans_from_store_async(&self) {
        let Some(directory) = self.legacy_memory_directory() else {
            return;
        };
        let store = crate::memory::plan::PlanStore::at(directory);
        match store.list().await {
            Ok(list) => {
                let _ = self.watch.plans.send(list);
            }
            Err(e) => {
                crate::notify!(
                    warn,
                    location = Log,
                    stack = dedupe("memory.refresh_plans_async", 60_000),
                    "refresh_plans_from_store_async: {e}"
                );
            }
        }
    }

    pub fn refresh_todos_from_store(&self) {
        let Some(directory) = self.legacy_memory_directory() else {
            return;
        };
        let store = crate::memory::todo::TodoStore::at(directory);
        match tokio::task::block_in_place(|| {
            tokio::runtime::Handle::try_current()
                .ok()
                .map(|h| h.block_on(store.list()))
        }) {
            Some(Ok(list)) => {
                let _ = self.watch.todos.send(list);
            }
            Some(Err(e)) => {
                crate::notify!(
                    warn,
                    location = Log,
                    stack = dedupe("memory.refresh_todos", 60_000),
                    "refresh_todos_from_store: {e}"
                );
            }
            None => {}
        }
    }

    pub async fn refresh_todos_from_store_async(&self) {
        let Some(directory) = self.legacy_memory_directory() else {
            return;
        };
        let store = crate::memory::todo::TodoStore::at(directory);
        match store.list().await {
            Ok(list) => {
                let _ = self.watch.todos.send(list);
            }
            Err(e) => {
                crate::notify!(
                    warn,
                    location = Log,
                    stack = dedupe("memory.refresh_todos_async", 60_000),
                    "refresh_todos_from_store_async: {e}"
                );
            }
        }
    }

    fn legacy_memory_directory(&self) -> Option<&Path> {
        (self.flow_instance.is_none() && !self.dir.as_os_str().is_empty()).then_some(&self.dir)
    }

    pub fn sink(&self) -> &EventSink {
        &self.sink
    }

    pub fn import_image_path(
        &self,
        path: impl AsRef<Path>,
    ) -> Result<crate::message::ImageSource, crate::error::RuntimeError> {
        crate::attachment_store::AttachmentStore::at(&self.dir).import_path(path)
    }

    pub fn import_image_bytes(
        &self,
        bytes: &[u8],
        name: Option<&str>,
    ) -> Result<crate::message::ImageSource, crate::error::RuntimeError> {
        crate::attachment_store::AttachmentStore::at(&self.dir).import_bytes(bytes, name)
    }

    pub fn import_image_base64(
        &self,
        data: &str,
        name: Option<&str>,
    ) -> Result<crate::message::ImageSource, crate::error::RuntimeError> {
        crate::attachment_store::AttachmentStore::at(&self.dir).import_base64(data, name)
    }

    pub fn queue_image_bytes(
        &self,
        bytes: &[u8],
        name: Option<&str>,
    ) -> Result<usize, crate::error::RuntimeError> {
        let source = self.import_image_bytes(bytes, name)?;
        Ok(self.queue_image_source(source))
    }

    pub fn queue_image_path(
        &self,
        path: impl AsRef<Path>,
    ) -> Result<usize, crate::error::RuntimeError> {
        let source = self.import_image_path(path)?;
        Ok(self.queue_image_source(source))
    }

    pub fn queue_image_base64(
        &self,
        data: &str,
        name: Option<&str>,
    ) -> Result<usize, crate::error::RuntimeError> {
        let source = self.import_image_base64(data, name)?;
        Ok(self.queue_image_source(source))
    }

    pub fn queue_image_source(&self, source: crate::message::ImageSource) -> usize {
        let mut pending = self.pending_images.lock().unwrap();
        pending.push(source);
        let count = pending.len();
        let _ = self.watch.attach.send(count);
        count
    }

    pub fn pop_pending_image(&self) -> Option<crate::message::ImageSource> {
        let mut pending = self.pending_images.lock().unwrap();
        let removed = pending.pop();
        let _ = self.watch.attach.send(pending.len());
        removed
    }

    pub fn remove_pending_image(&self, source: &crate::message::ImageSource) -> bool {
        let mut pending = self.pending_images.lock().unwrap();
        let Some(index) = pending.iter().position(|candidate| candidate == source) else {
            return false;
        };
        pending.remove(index);
        let _ = self.watch.attach.send(pending.len());
        true
    }

    pub fn take_pending_images(&self) -> Vec<crate::message::ImageSource> {
        let images = std::mem::take(&mut *self.pending_images.lock().unwrap());
        let _ = self.watch.attach.send(0);
        images
    }

    pub fn restore_pending_images(&self, mut images: Vec<crate::message::ImageSource>) -> usize {
        let mut pending = self.pending_images.lock().unwrap();
        images.append(&mut pending);
        *pending = images;
        let count = pending.len();
        let _ = self.watch.attach.send(count);
        count
    }

    pub fn clear_pending_images(&self) {
        self.pending_images.lock().unwrap().clear();
        let _ = self.watch.attach.send(0);
    }

    pub fn pending_image_names(&self) -> Vec<String> {
        self.pending_images
            .lock()
            .unwrap()
            .iter()
            .map(crate::attachment_store::display_name)
            .collect()
    }

    pub fn pending_images(&self) -> Vec<crate::message::ImageSource> {
        self.pending_images.lock().unwrap().clone()
    }

    pub fn pending_image_count(&self) -> usize {
        self.pending_images.lock().unwrap().len()
    }

    /// Single-writer append. Emits the matching event before the in-memory push
    /// so events.jsonl remains the authority (§I5).
    pub fn append_message(&self, msg: Message, flow_run_id: Option<FlowRunId>) {
        AppendMessageCommand {
            msg,
            flow_run_id,
            presentation: None,
            injection_id: None,
        }
        .execute(self);
    }

    pub fn append_user_input(
        &self,
        msg: Message,
        presentation: Option<crate::user_input::UserInputPresentation>,
        injection_id: Option<InjectionId>,
    ) {
        AppendMessageCommand {
            msg,
            flow_run_id: None,
            presentation,
            injection_id,
        }
        .execute(self);
    }

    pub(crate) fn append_message_with_stream_scope(
        &self,
        msg: Message,
        flow_run_id: Option<FlowRunId>,
        stream_flow_run_id: Option<FlowRunId>,
    ) {
        AppendMessageCommand {
            msg,
            flow_run_id,
            presentation: None,
            injection_id: None,
        }
        .execute_with_stream_scope(self, stream_flow_run_id.as_ref());
    }

    pub fn append_context_records(
        &self,
        turn_id: TurnId,
        specs: impl IntoIterator<Item = crate::context_plan::ContextRecordSpec>,
    ) -> Vec<crate::context_plan::ContextRecord> {
        let mut messages = self.messages.lock().unwrap();
        let records = crate::context_plan::compile_context_records(&messages, specs);
        for record in &records {
            AppendMessageCommand {
                msg: Message::context_record(turn_id.clone(), record.clone()),
                flow_run_id: None,
                presentation: None,
                injection_id: None,
            }
            .execute_with_messages(self, &mut messages);
        }
        records
    }

    pub fn emit_attachment_degrade(
        &self,
        message_seq: u64,
        part_index: usize,
        file_basename: String,
        reason: String,
    ) {
        self.sink.emit(Event::AttachmentDegraded {
            turn_id: None,
            flow_run_id: None,
            message_seq,
            part_index,
            file_basename,
            reason,
        });
    }

    pub fn record_attachment_degrade(&self, reason: &str) -> usize {
        let target = self.last_image_user_msg.lock().unwrap().take();
        let Some(entry) = target else {
            return 0;
        };
        let turn_id = self.turn.current_turn.lock().unwrap().clone();
        for (part_index, basename) in &entry.images {
            self.sink.emit(Event::AttachmentDegraded {
                turn_id: turn_id.clone(),
                flow_run_id: None,
                message_seq: entry.message_seq,
                part_index: *part_index,
                file_basename: basename.clone(),
                reason: reason.into(),
            });
        }
        if let Ok(mut messages) = self.messages.lock()
            && let Some(message) = messages.iter_mut().find(|message| {
                message.role == MessageRole::User && message.turn_id == entry.message_turn_id
            })
        {
            for (part_index, basename) in &entry.images {
                if let Some(part) = message.parts.get_mut(*part_index)
                    && matches!(part, crate::message::MessagePart::Image { .. })
                {
                    *part = crate::message::MessagePart::Text {
                        text: format!("[attachment unavailable: {basename} — {reason}]"),
                    };
                }
            }
        }
        entry.images.len()
    }

    pub fn messages(&self) -> crate::message_stream::MessageWindow {
        self.message_stream.window()
    }

    pub(crate) fn history_head(&self) -> Option<crate::flow_store::branches::HistoryHead> {
        self.message_stream.history_head()
    }

    pub fn messages_full(&self) -> std::sync::Arc<Vec<Message>> {
        self.message_stream.full_messages()
    }

    /// Publish an ordinary flow's interactive return value when its root turn has no reply. This does not finalize an agent turn or notify a parent of a final answer.
    pub async fn publish_flow_result(&self, turn_id: TurnId, text: String) -> bool {
        if text.trim().is_empty() {
            return false;
        }
        let _compact = self.acquire_compact_lock().await;
        if self.message_stream.has_turn_reply(&turn_id) {
            return false;
        }
        let mut message = Message::assistant_text(turn_id, text);
        message.origin = crate::message::MessageOrigin::FlowResult;
        self.append_message(message, None);
        true
    }

    pub fn messages_handle(&self) -> std::sync::Arc<std::sync::Mutex<Vec<Message>>> {
        self.messages.clone()
    }

    pub fn message_count(&self) -> usize {
        self.messages().len()
    }

    pub fn user_message_count(&self) -> usize {
        self.messages()
            .iter()
            .filter(|m| {
                m.role == MessageRole::User
                    && matches!(
                        m.origin,
                        crate::message::MessageOrigin::User
                            | crate::message::MessageOrigin::Interjection
                    )
            })
            .count()
    }

    pub fn push_system_note(&self, text: String) {
        let _ = self
            .watch
            .stream_tx
            .send(crate::stream::StreamFrame::Note(text));
    }

    pub fn approval_cooldown_ok_for_compact(&self) -> bool {
        self.sink.last_compact_ago_seconds().is_none_or(|s| s >= 60)
    }

    pub fn emit_compact_warning(
        &self,
        model: &str,
        current_tokens: u64,
        threshold: u64,
        budget: u64,
        reason: &str,
    ) {
        let message = format!(
            "context {current_tokens} > threshold {threshold} (budget {budget}, model {model}); skipping compaction: {reason}"
        );
        self.sink.emit(Event::WatchWarn {
            turn_id: self.turn.current_turn.lock().unwrap().clone(),
            flow_run_id: None,
            target: "context.compaction".into(),
            trigger: "auto_compact".into(),
            message,
        });
        self.push_system_note(format!("[warn] compaction skipped: {reason}"));
    }

    /// Convenience wrapper that computes the compact range and token count
    /// from the current message window. Used by tests and internal callers
    /// that don't already have a pre-computed range.
    pub async fn compact_messages_auto(
        &self,
        summary: String,
    ) -> std::io::Result<Option<CompactResult>> {
        let msgs = self.messages();
        let tokens = crate::compaction::estimate_tokens_for_messages(&msgs);
        let models = self
            .model_registry()
            .ok_or_else(|| std::io::Error::other("instance model registry is not bound"))?;
        let target = models
            .model_info(&self.last_model())
            .compaction_target_after();
        let Some(range) = crate::compaction::find_compact_range(&msgs, target) else {
            return Ok(None);
        };
        self.compact_messages(summary, range, tokens).await
    }

    pub async fn commit_rewritten_window(
        &self,
        expected: &crate::message_stream::MessageWindow,
        replacement: Vec<Message>,
        before_tokens: u64,
        rewritten_count: usize,
    ) -> std::io::Result<Option<CompactResult>> {
        self.commit_context_window(
            expected,
            ContextReplacement {
                messages: replacement,
                summary: format!("[atman: persistently compacted output from {rewritten_count} retained messages]"),
                range: 0..0,
                count: rewritten_count,
                before_tokens,
            },
            None,
        )
        .await
    }

    pub async fn commit_compacted_window(
        &self,
        summary: String,
        expected: &crate::message_stream::MessageWindow,
        replacement: Vec<Message>,
        range: crate::compaction::CompactRange,
        before_tokens: u64,
    ) -> std::io::Result<Option<CompactResult>> {
        self.commit_reviewed_window(summary, expected, replacement, range, before_tokens, None)
            .await
    }

    pub(crate) async fn commit_reviewed_window(
        &self,
        summary: String,
        expected: &crate::message_stream::MessageWindow,
        replacement: Vec<Message>,
        range: crate::compaction::CompactRange,
        before_tokens: u64,
        review: Option<FinishCompactReview>,
    ) -> std::io::Result<Option<CompactResult>> {
        let count = range.end.saturating_sub(range.start);
        self.commit_context_window(
            expected,
            ContextReplacement {
                messages: replacement,
                summary,
                range: range.start..range.end,
                count,
                before_tokens,
            },
            review,
        )
        .await
    }

    pub async fn compact_messages(
        &self,
        summary: String,
        range: crate::compaction::CompactRange,
        before_tokens: u64,
    ) -> std::io::Result<Option<CompactResult>> {
        let msgs = self.messages();
        let turn_id = msgs
            .get(range.start)
            .map(|message| message.turn_id.clone())
            .unwrap_or_else(TurnId::now);
        let replacement =
            crate::compaction::replace_range_with_summary(&msgs, &range, summary.clone(), turn_id);
        self.commit_compacted_window(summary, &msgs, replacement, range, before_tokens)
            .await
    }

    async fn commit_context_window(
        &self,
        expected: &crate::message_stream::MessageWindow,
        replacement: ContextReplacement,
        review: Option<FinishCompactReview>,
    ) -> std::io::Result<Option<CompactResult>> {
        use crate::flow_store::context::{ContextCheckpoint, context_digest};
        let ContextReplacement {
            messages,
            summary,
            range,
            count,
            before_tokens,
        } = replacement;
        let after_tokens = crate::compaction::estimate_tokens_for_messages(&messages);
        if count == 0 || after_tokens >= crate::compaction::estimate_tokens_for_messages(expected) {
            if let Some(review) = review {
                review.complete(CompactReviewResult::Retained);
            }
            return Ok(None);
        }
        let result = CompactResult {
            before_tokens,
            after_tokens,
            compacted_start: range.start,
            compacted_end: range.end,
        };
        let checkpoint = ContextCheckpoint {
            expected_head: expected.history_head().cloned(),
            purpose: Default::default(),
            id: Uuid::now_v7(),
            expected: context_digest(expected)?,
            messages,
            summary,
            range,
            count,
            before_tokens,
            after_tokens,
        };
        if self.flow_instance.is_some() {
            let writer = self
                .instance_writer
                .get()
                .ok_or_else(|| std::io::Error::other("instance context has no storage writer"))?;
            writer.commit(checkpoint, review).await?;
        } else {
            if self.messages().as_ref() != expected.as_ref() {
                return Err(std::io::Error::other("context changed during compaction"));
            }
            self.project_checkpoint(&checkpoint);
        }
        Ok(Some(result))
    }

    /// Apply a committed replacement to the model window; full transcript messages stay intact.
    pub(crate) fn project_checkpoint(
        &self,
        checkpoint: &crate::flow_store::context::ContextCheckpoint,
    ) {
        let start = checkpoint.range.start;
        let end = checkpoint.range.end.saturating_sub(1);
        if checkpoint.purpose.is_compaction() {
            self.sink.mark_compacted();
            self.sink.emit(Event::ContextCompact {
                session_id: self.id.to_string(),
                flow_run_id: None,
                before_tokens: checkpoint.before_tokens,
                after_tokens: checkpoint.after_tokens,
                compacted_range_start: start as u64,
                compacted_range_end: end as u64,
                summary_text: Some(checkpoint.summary.clone()),
                replacement_msg_seq: None,
            });
            self.sink.emit(Event::CompactionSummary {
                session_id: self.id.to_string(),
                flow_run_id: None,
                range_start: start as u64,
                range_end: end as u64,
                compacted_count: checkpoint.count,
                before_tokens: checkpoint.before_tokens,
                after_tokens: checkpoint.after_tokens,
                summary: checkpoint.summary.clone(),
            });
        }
        self.sink.emit(Event::Checkpoint {
            session_id: self.id.to_string(),
            flow_run_id: None,
            messages: checkpoint.messages.clone(),
            window_tokens: checkpoint.after_tokens,
        });
        *self.messages.lock().expect("context messages poisoned") = checkpoint.messages.clone();
        self.compaction.update_context_epoch(&checkpoint.messages);
        self.compaction
            .store_model_window(&self.last_model(), checkpoint.after_tokens);
        self.refresh_window_snapshot();
        if checkpoint.purpose.is_compaction() {
            let _ = self
                .watch
                .stream_tx
                .send(crate::stream::StreamFrame::CompactionSummary {
                    phase: crate::stream::CompactionPhase::Finished,
                    range_start: start,
                    range_end: end,
                    summary: checkpoint.summary.clone(),
                    before_tokens: checkpoint.before_tokens,
                    after_tokens: checkpoint.after_tokens,
                    compacted_count: checkpoint.count,
                });
        }
    }

    pub fn begin_turn(&self, user_msg: Message) -> TurnId {
        self.begin_turn_with_presentation(user_msg, None)
    }

    pub fn begin_turn_with_presentation(
        &self,
        user_msg: Message,
        presentation: Option<crate::user_input::UserInputPresentation>,
    ) -> TurnId {
        if user_msg.origin == crate::message::MessageOrigin::User {
            self.goal_control.begin_user_turn();
        }
        BeginTurnCommand {
            user_msg,
            presentation,
        }
        .execute(self)
    }

    pub fn end_turn(&self) {
        let turn_id = self.turn.current_turn.lock().unwrap().take();
        if let Some(turn_id) = turn_id {
            let mut submissions = self.submission_queue.lock().unwrap();
            let mut q = self.injection_queue.lock().unwrap();
            let mut returned = Vec::new();
            let mut injected_submissions = self.injected_submissions.lock().unwrap();
            for inj in q.iter_mut() {
                if matches!(
                    inj.state,
                    InjectionState::Pending | InjectionState::Reserved
                ) && inj.turn_id == turn_id
                {
                    inj.state = InjectionState::Cancelled;
                    if let Some(submission) = injected_submissions.remove(&inj.id) {
                        returned.push(submission);
                    }
                    let _ = self.injection_tx.send(inj.clone());
                }
            }
            if !returned.is_empty() {
                for submission in returned.into_iter().rev() {
                    submissions.push_front(submission);
                }
                for submission in submissions.iter_mut() {
                    submission.revision = submission.revision.saturating_add(1);
                }
                self.publish_submission_queue(&submissions);
            }
            drop(injected_submissions);
            drop(q);
            drop(submissions);
            self.sink.emit(Event::TurnEnd {
                turn_id: turn_id.clone(),
            });
            let _ = self
                .stream_tx()
                .send(crate::stream::StreamFrame::TurnEnded {
                    turn_id: turn_id.to_string(),
                });
        }
    }

    pub fn current_turn(&self) -> Option<TurnId> {
        self.turn.current_turn.lock().unwrap().clone()
    }

    pub(crate) fn commit_notification(
        &self,
        receipt: &crate::goal::NotificationReceipt,
        message: Message,
    ) -> Result<bool, crate::error::RuntimeError> {
        let current = self.turn.current_turn.lock().unwrap();
        if current.as_ref() != Some(&message.turn_id) {
            return Err(crate::error::RuntimeError::Cancelled(
                "turn ended before notification pickup".into(),
            ));
        }
        receipt.commit(|| {
            self.append_message(message, None);
            Ok(())
        })
    }

    pub fn enqueue_injection(&self, text: impl Into<String>) -> Result<InjectionId, EnqueueError> {
        self.enqueue_injection_with_level(text, crate::injection::InjectionLevel::L1Nudge, None)
    }

    pub fn enqueue_injection_with_level(
        &self,
        text: impl Into<String>,
        level: crate::injection::InjectionLevel,
        redirect_target: Option<String>,
    ) -> Result<InjectionId, EnqueueError> {
        let current_turn = self.turn.current_turn.lock().unwrap();
        let turn_id = current_turn.clone().ok_or(EnqueueError::NoActiveTurn)?;
        let inj = Injection::with_level(turn_id.clone(), text, level, redirect_target);
        let id = inj.id.clone();
        self.sink.emit(Event::UserInject {
            turn_id,
            injection: inj.clone(),
        });
        self.injection_queue.lock().unwrap().push(inj.clone());
        let _ = self.injection_tx.send(inj);
        Ok(id)
    }

    pub fn insert_queued_submission_l1(
        &self,
        id: &crate::submission_queue::SubmissionId,
        expected_revision: u64,
    ) -> Result<InjectionId, crate::submission_queue::SubmissionQueueError> {
        use crate::submission_queue::SubmissionQueueError;
        let current_turn = self.turn.current_turn.lock().unwrap();
        let turn_id = current_turn
            .clone()
            .ok_or(SubmissionQueueError::NoActiveTurn)?;
        let mut queue = self.submission_queue.lock().unwrap();
        let index = queue
            .iter()
            .position(|submission| submission.id == *id)
            .ok_or(SubmissionQueueError::NotFound)?;
        let selected = &queue[index];
        if selected.revision != expected_revision {
            return Err(SubmissionQueueError::RevisionConflict);
        }
        if let Some(reason) = selected.direct_insert_block_reason(false) {
            return Err(SubmissionQueueError::NotInjectable(reason));
        }
        if selected.origin != crate::message::MessageOrigin::User {
            return Err(SubmissionQueueError::NotInjectable(
                "only user tasks can be inserted",
            ));
        }
        let submission = queue
            .remove(index)
            .expect("queued submission index came from the same queue");
        let mut injection = Injection::new_pending(turn_id.clone(), submission.text.clone());
        injection.queued_submission_id = Some(submission.id.clone());
        injection.presentation = submission.presentation.clone();
        let injection_id = injection.id.clone();
        let mut injections = self.injection_queue.lock().unwrap();
        let mut transferred = self.injected_submissions.lock().unwrap();
        self.sink.emit(Event::UserInject {
            turn_id,
            injection: injection.clone(),
        });
        transferred.insert(injection_id.clone(), submission);
        injections.push(injection.clone());
        for remaining in queue.iter_mut().skip(index) {
            remaining.revision = remaining.revision.saturating_add(1);
        }
        self.publish_submission_queue(&queue);
        let _ = self.injection_tx.send(injection);
        Ok(injection_id)
    }

    pub fn subscribe_injections(&self) -> broadcast::Receiver<Injection> {
        self.injection_tx.subscribe()
    }

    pub fn mark_injection_consumed(&self, id: &InjectionId) {
        let mut q = self.injection_queue.lock().unwrap();
        for inj in q.iter_mut() {
            if inj.id == *id && inj.state == InjectionState::Pending {
                inj.state = InjectionState::Injected;
                let _ = self.injection_tx.send(inj.clone());
                return;
            }
        }
    }

    pub fn peek_pending_l2_or_higher(&self, turn_id: &TurnId) -> Option<Injection> {
        let q = self.injection_queue.lock().unwrap();
        q.iter()
            .find(|i| {
                i.state == InjectionState::Pending
                    && i.turn_id == *turn_id
                    && !matches!(i.level, crate::injection::InjectionLevel::L1Nudge)
            })
            .cloned()
    }

    /// Reserve pending injections for one LLM request without acknowledging pickup.
    pub fn reserve_injections(&self, turn_id: &TurnId) -> Vec<Injection> {
        self.reserve_injections_for_call(turn_id, true)
    }

    pub fn reserve_injections_for_call(
        &self,
        turn_id: &TurnId,
        task_facing: bool,
    ) -> Vec<Injection> {
        let mut q = self.injection_queue.lock().unwrap();
        let mut out = Vec::new();
        for inj in q.iter_mut() {
            if inj.state == InjectionState::Pending
                && inj.turn_id == *turn_id
                && (task_facing || inj.queued_submission_id.is_none())
                && matches!(
                    inj.level,
                    crate::injection::InjectionLevel::L1Nudge
                        | crate::injection::InjectionLevel::L2CourseCorrect
                )
            {
                inj.state = InjectionState::Reserved;
                let _ = self.injection_tx.send(inj.clone());
                out.push(inj.clone());
            }
        }
        out
    }

    pub fn release_reserved_injections(&self, ids: &[InjectionId]) {
        let mut q = self.injection_queue.lock().unwrap();
        for inj in q.iter_mut() {
            if ids.contains(&inj.id) && inj.state == InjectionState::Reserved {
                inj.state = InjectionState::Pending;
                let _ = self.injection_tx.send(inj.clone());
            }
        }
    }

    pub fn drain_injections(&self, turn_id: &TurnId) -> Vec<Injection> {
        let mut q = self.injection_queue.lock().unwrap();
        let mut out = Vec::new();
        for injection in q.iter_mut() {
            if injection.state == InjectionState::Pending
                && injection.turn_id == *turn_id
                && injection.queued_submission_id.is_none()
            {
                injection.state = InjectionState::Injected;
                let _ = self.injection_tx.send(injection.clone());
                out.push(injection.clone());
            }
        }
        out
    }

    pub fn commit_reserved_injections(&self, messages: &[(Injection, Message)]) -> bool {
        let current_turn = self.turn.current_turn.lock().unwrap();
        let mut q = self.injection_queue.lock().unwrap();
        if messages.iter().any(|(injection, _)| {
            current_turn.as_ref() != Some(&injection.turn_id)
                || !q.iter().any(|candidate| {
                    candidate.id == injection.id && candidate.state == InjectionState::Reserved
                })
        }) {
            return false;
        }
        let mut transferred = self.injected_submissions.lock().unwrap();
        for (injection, message) in messages {
            let candidate = q
                .iter_mut()
                .find(|candidate| candidate.id == injection.id)
                .expect("reserved injection was validated under the same lock");
            candidate.state = InjectionState::Injected;
            let _ = self.injection_tx.send(candidate.clone());
            if let Some(submission) = transferred.remove(&injection.id) {
                let presentation =
                    submission
                        .presentation
                        .or(Some(crate::user_input::UserInputPresentation {
                            image_offsets: Vec::new(),
                            prompt: submission.text,
                            quote: None,
                        }));
                self.append_user_input(message.clone(), presentation, Some(injection.id.clone()));
            }
        }
        true
    }

    pub fn list_pending_injections(&self) -> Vec<Injection> {
        self.injection_queue
            .lock()
            .unwrap()
            .iter()
            .filter(|i| matches!(i.state, InjectionState::Pending | InjectionState::Reserved))
            .cloned()
            .collect()
    }

    fn publish_submission_queue(
        &self,
        queue: &VecDeque<crate::submission_queue::QueuedSubmission>,
    ) {
        self.submission_watch.send_replace(
            queue
                .iter()
                .map(crate::submission_queue::QueuedSubmissionView::from)
                .collect(),
        );
    }

    pub fn enqueue_submission(
        &self,
        text: impl Into<String>,
        images: Vec<crate::message::ImageSource>,
        invocation_env: crate::InvocationEnv,
        origin: crate::message::MessageOrigin,
    ) -> Result<
        crate::submission_queue::QueuedSubmissionView,
        crate::submission_queue::SubmissionQueueError,
    > {
        self.enqueue_submission_with_presentation(text, images, invocation_env, origin, None)
    }

    pub fn enqueue_submission_with_presentation(
        &self,
        text: impl Into<String>,
        images: Vec<crate::message::ImageSource>,
        invocation_env: crate::InvocationEnv,
        origin: crate::message::MessageOrigin,
        presentation: Option<crate::user_input::UserInputPresentation>,
    ) -> Result<
        crate::submission_queue::QueuedSubmissionView,
        crate::submission_queue::SubmissionQueueError,
    > {
        let text = presentation
            .as_ref()
            .map_or_else(|| text.into(), |value| value.model_text());
        if text.trim().is_empty() {
            return Err(crate::submission_queue::SubmissionQueueError::EmptyText);
        }
        let mut submission =
            crate::submission_queue::QueuedSubmission::new(text, images, invocation_env, origin);
        submission.presentation = presentation;
        let view = crate::submission_queue::QueuedSubmissionView::from(&submission);
        let mut queue = self.submission_queue.lock().unwrap();
        queue.push_back(submission);
        self.publish_submission_queue(&queue);
        Ok(view)
    }

    pub fn subscribe_queued_submissions(
        &self,
    ) -> watch::Receiver<Vec<crate::submission_queue::QueuedSubmissionView>> {
        self.submission_watch.subscribe()
    }

    pub fn queued_submissions(&self) -> Vec<crate::submission_queue::QueuedSubmissionView> {
        self.submission_queue
            .lock()
            .unwrap()
            .iter()
            .map(crate::submission_queue::QueuedSubmissionView::from)
            .collect()
    }

    pub fn edit_queued_submission(
        &self,
        id: &crate::submission_queue::SubmissionId,
        expected_revision: u64,
        text: impl Into<String>,
    ) -> Result<(), crate::submission_queue::SubmissionQueueError> {
        let text = text.into();
        let mut queue = self.submission_queue.lock().unwrap();
        let submission = queue
            .iter_mut()
            .find(|submission| submission.id == *id)
            .ok_or(crate::submission_queue::SubmissionQueueError::NotFound)?;
        if submission.revision != expected_revision {
            return Err(crate::submission_queue::SubmissionQueueError::RevisionConflict);
        }
        if text.trim().is_empty() && submission.presentation.is_none() {
            return Err(crate::submission_queue::SubmissionQueueError::EmptyText);
        }
        submission.text = if let Some(presentation) = submission.presentation.as_mut() {
            presentation.replace_prompt(text);
            presentation.model_text()
        } else {
            text
        };
        submission.revision = submission.revision.saturating_add(1);
        self.publish_submission_queue(&queue);
        Ok(())
    }

    pub fn move_queued_submission(
        &self,
        id: &crate::submission_queue::SubmissionId,
        expected_revision: u64,
        direction: crate::submission_queue::SubmissionMove,
    ) -> Result<(), crate::submission_queue::SubmissionQueueError> {
        let mut queue = self.submission_queue.lock().unwrap();
        let index = queue
            .iter()
            .position(|submission| submission.id == *id)
            .ok_or(crate::submission_queue::SubmissionQueueError::NotFound)?;
        if queue[index].revision != expected_revision {
            return Err(crate::submission_queue::SubmissionQueueError::RevisionConflict);
        }
        let target = match direction {
            crate::submission_queue::SubmissionMove::Up => index.checked_sub(1),
            crate::submission_queue::SubmissionMove::Down => {
                (index + 1 < queue.len()).then_some(index + 1)
            }
        };
        if let Some(target) = target {
            queue.swap(index, target);
            queue[index].revision = queue[index].revision.saturating_add(1);
            queue[target].revision = queue[target].revision.saturating_add(1);
            self.publish_submission_queue(&queue);
        }
        Ok(())
    }

    pub fn delete_queued_submission(
        &self,
        id: &crate::submission_queue::SubmissionId,
        expected_revision: u64,
    ) -> Result<
        crate::submission_queue::QueuedSubmission,
        crate::submission_queue::SubmissionQueueError,
    > {
        let mut queue = self.submission_queue.lock().unwrap();
        let index = queue
            .iter()
            .position(|submission| submission.id == *id)
            .ok_or(crate::submission_queue::SubmissionQueueError::NotFound)?;
        if queue[index].revision != expected_revision {
            return Err(crate::submission_queue::SubmissionQueueError::RevisionConflict);
        }
        let removed = queue
            .remove(index)
            .expect("queued submission index came from the same queue");
        for submission in queue.iter_mut().skip(index) {
            submission.revision = submission.revision.saturating_add(1);
        }
        self.publish_submission_queue(&queue);
        Ok(removed)
    }

    pub fn intervene_queued_submission(
        &self,
        id: &crate::submission_queue::SubmissionId,
        expected_revision: u64,
    ) -> Result<(), crate::submission_queue::SubmissionQueueError> {
        let mut queue = self.submission_queue.lock().unwrap();
        let index = queue
            .iter()
            .position(|submission| submission.id == *id)
            .ok_or(crate::submission_queue::SubmissionQueueError::NotFound)?;
        if queue[index].revision != expected_revision {
            return Err(crate::submission_queue::SubmissionQueueError::RevisionConflict);
        }
        if index > 0 {
            let mut submission = queue
                .remove(index)
                .expect("queued submission index came from the same queue");
            submission.revision = submission.revision.saturating_add(1);
            for shifted in queue.iter_mut().take(index) {
                shifted.revision = shifted.revision.saturating_add(1);
            }
            queue.push_front(submission);
            self.publish_submission_queue(&queue);
        }
        drop(queue);
        self.cancel_flow();
        Ok(())
    }

    pub fn pop_queued_submission(&self) -> Option<crate::submission_queue::QueuedSubmission> {
        let mut queue = self.submission_queue.lock().unwrap();
        let submission = queue.pop_front();
        if submission.is_some() {
            for shifted in queue.iter_mut() {
                shifted.revision = shifted.revision.saturating_add(1);
            }
            self.publish_submission_queue(&queue);
        }
        submission
    }

    pub fn claim_queued_submissions_for_llm(
        &self,
        turn_id: &TurnId,
        allow_images: bool,
    ) -> Vec<Message> {
        let current_turn = self.turn.current_turn.lock().unwrap();
        if current_turn.as_ref() != Some(turn_id) {
            return Vec::new();
        }
        let mut queue = self.submission_queue.lock().unwrap();
        let mut claimed = Vec::new();
        let mut presentations = Vec::new();
        while let Some(front) = queue.front() {
            if front.next_call_block_reason(allow_images).is_some() {
                break;
            }
            let submission = queue
                .pop_front()
                .expect("queued submission was checked under the same lock");
            let presentation = submission.presentation.clone();
            let mut message = Message::user_text(turn_id.clone(), submission.text);
            message.origin = crate::message::MessageOrigin::Interjection;
            message.parts.extend(
                submission
                    .images
                    .into_iter()
                    .map(|source| crate::message::MessagePart::Image { source }),
            );
            presentations.push(presentation);
            claimed.push(message);
        }
        if !claimed.is_empty() {
            for remaining in queue.iter_mut() {
                remaining.revision = remaining.revision.saturating_add(claimed.len() as u64);
            }
            self.publish_submission_queue(&queue);
        }
        drop(queue);
        for (message, presentation) in claimed.iter().zip(presentations) {
            self.append_user_input(message.clone(), presentation, None);
        }
        claimed
    }

    pub fn deferred_form_inbox(&self) -> std::sync::Arc<DeferredFormInbox> {
        self.deferred_form_inbox.clone()
    }

    pub fn claim_deferred_form_answers_for_llm(&self, turn_id: &TurnId) -> Vec<Message> {
        let current_turn = self.turn.current_turn.lock().unwrap();
        if current_turn.as_ref() != Some(turn_id) {
            return Vec::new();
        }
        let claimed = self.deferred_form_inbox.claim(turn_id);
        self.messages
            .lock()
            .unwrap()
            .extend(claimed.iter().cloned());
        claimed
    }

    pub fn control_goal(
        &self,
        target: Option<&str>,
        action: crate::goal::GoalAction,
        expected: Option<(&str, u64)>,
    ) -> std::io::Result<crate::goal::GoalSnapshot> {
        use crate::goal::GoalAction;
        use crate::memory::goal::{GoalActor, GoalPauseReason};
        let entry = target
            .filter(|h| *h != "root")
            .map(|handle| self.flow_registry.lookup(handle))
            .transpose()
            .map_err(std::io::Error::other)?;
        let control = match &entry {
            Some(entry) => entry
                .goal_control
                .get()
                .ok_or_else(|| std::io::Error::other("agent has no goal"))?,
            None => &self.goal_control,
        };
        if !std::sync::Arc::ptr_eq(control, &self.goal_control)
            && !self.goal_control.is_ancestor_of(control)
        {
            return Err(std::io::Error::other("goal belongs to another session"));
        }
        if matches!(action, GoalAction::Resume | GoalAction::Create { .. })
            && entry
                .as_ref()
                .is_some_and(|entry| entry.cancel.is_cancelled())
        {
            return Err(std::io::Error::other("cancelled agent cannot be resumed"));
        }
        match action {
            GoalAction::Pause => control.pause(
                GoalActor::User,
                GoalPauseReason::UserRequested,
                "Paused by user".into(),
                expected,
            )?,
            GoalAction::Resume => control.resume(GoalActor::User, expected)?,
            GoalAction::Set { text } => control.set(&text, expected)?,
            GoalAction::Create { text } => control.create(&text, expected)?,
            GoalAction::Clear => {
                control.pause(
                    GoalActor::User,
                    GoalPauseReason::Cancelled,
                    "Cleared by user".into(),
                    expected,
                )?;
                if let Some(entry) = &entry {
                    entry.cancel.cancel();
                } else {
                    self.cancel_flow();
                }
                control.clear()?;
            }
        }
        Ok(control.snapshot())
    }

    pub fn cancel_flow(&self) {
        let _ = self.goal_control.pause(
            crate::memory::goal::GoalActor::User,
            crate::memory::goal::GoalPauseReason::Cancelled,
            "Cancelled by user".into(),
            None,
        );
        self.turn.flow_cancel.lock().unwrap().cancel();
    }

    pub fn flow_cancel_token(&self) -> CancellationToken {
        self.turn.flow_cancel.lock().unwrap().clone()
    }

    pub async fn shutdown(&self) {
        self.flow_registry.cancel_managed_agents();
        let writer = self.writer.lock().unwrap().take();
        if let Some(writer) = writer {
            writer.shutdown().await;
        }
    }

    // Rides FIFO queue ordering: once flush's own barrier is written,
    // every earlier sink.emit is on disk too.
    #[allow(clippy::await_holding_lock)]
    pub async fn flush_writer(&self) {
        let guard = self.writer.lock().unwrap();
        let Some(ref writer) = *guard else {
            return;
        };
        writer.flush().await;
    }
}

#[derive(Debug, thiserror::Error)]
pub enum EnqueueError {
    #[error("enqueue_injection called with no active turn")]
    NoActiveTurn,
}

pub struct AppendMessageCommand {
    pub msg: Message,
    pub flow_run_id: Option<FlowRunId>,
    pub presentation: Option<crate::user_input::UserInputPresentation>,
    pub injection_id: Option<InjectionId>,
}

impl AppendMessageCommand {
    pub fn execute(&self, session: &Session) -> u64 {
        let mut messages = session.messages.lock().unwrap();
        self.execute_with_messages(session, &mut messages)
    }

    fn execute_with_stream_scope(
        &self,
        session: &Session,
        stream_flow_run_id: Option<&FlowRunId>,
    ) -> u64 {
        let mut messages = session.messages.lock().unwrap();
        self.execute_with_messages_and_stream(session, &mut messages, stream_flow_run_id)
    }

    fn execute_with_messages(&self, session: &Session, messages: &mut Vec<Message>) -> u64 {
        self.execute_with_messages_and_stream(session, messages, self.flow_run_id.as_ref())
    }

    fn execute_with_messages_and_stream(
        &self,
        session: &Session,
        messages: &mut Vec<Message>,
        stream_flow_run_id: Option<&FlowRunId>,
    ) -> u64 {
        let flow_run_id_str = stream_flow_run_id
            .or(self.flow_run_id.as_ref())
            .map(|run_id| run_id.0.to_string());
        let msg = crate::tools::tool_output::maybe_truncate_tool_message_with_budget(
            &self.msg,
            Some(&session.output_store),
            session.tool_output_budget(),
        );
        let is_internal = msg.origin == crate::message::MessageOrigin::Internal;
        let event =
            match msg.role {
                MessageRole::User => Event::UserMsg {
                    turn_id: msg.turn_id.clone(),
                    flow_run_id: self.flow_run_id.clone(),
                    message: msg.clone(),
                    presentation: self.presentation.clone(),
                    injection_id: self.injection_id.clone(),
                },
                MessageRole::Assistant => {
                    if !is_internal {
                        let _ = session.watch.stream_tx.send(
                            crate::stream::StreamFrame::AssistantMsg {
                                flow_run_id: flow_run_id_str.clone(),
                                message: msg.clone(),
                            },
                        );
                        for source in extract_mermaid_blocks(&msg) {
                            let _ = session.watch.stream_tx.send(
                                crate::stream::StreamFrame::MermaidDiagram {
                                    source: source.clone(),
                                },
                            );
                            session
                                .sink
                                .emit(crate::event::Event::MermaidDiagram { source });
                        }
                    }
                    Event::AssistantMsg {
                        turn_id: msg.turn_id.clone(),
                        flow_run_id: self.flow_run_id.clone(),
                        message: msg.clone(),
                    }
                }
                MessageRole::Tool => {
                    if !is_internal {
                        let _ = session.watch.stream_tx.send(
                            crate::stream::StreamFrame::ToolResultMsg {
                                flow_run_id: flow_run_id_str.clone(),
                                message: msg.clone(),
                            },
                        );
                    }
                    Event::ToolResultMsg {
                        turn_id: msg.turn_id.clone(),
                        flow_run_id: self.flow_run_id.clone(),
                        message: msg.clone(),
                    }
                }
                MessageRole::System => Event::SystemMsg {
                    turn_id: msg.turn_id.clone(),
                    flow_run_id: self.flow_run_id.clone(),
                    message: msg.clone(),
                },
            };
        let seq = session.sink.emit_returning_seq(event);
        if msg.origin == crate::message::MessageOrigin::ChildResult {
            let _ = session.stream_tx().send(StreamFrame::ToolResultMsg {
                flow_run_id: flow_run_id_str.clone(),
                message: msg.clone(),
            });
        }
        if matches!(msg.role, MessageRole::User)
            && msg.origin == crate::message::MessageOrigin::Interjection
        {
            let _ = session.stream_tx().send(StreamFrame::UserInputApplied {
                message: msg.clone(),
                presentation: self.presentation.clone(),
                injection_id: self.injection_id.clone(),
            });
        }
        if matches!(msg.role, MessageRole::User) {
            let images: Vec<(usize, String)> = msg
                .parts
                .iter()
                .enumerate()
                .filter_map(|(i, p)| match p {
                    crate::message::MessagePart::Image { source } => {
                        let basename = match &source.data {
                            crate::message::ImageData::Path { path } => path
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("unknown")
                                .to_string(),
                            crate::message::ImageData::Base64 { .. } => "base64".into(),
                            crate::message::ImageData::Artifact { .. } => {
                                crate::attachment_store::display_name(source)
                            }
                        };
                        Some((i, basename))
                    }
                    _ => None,
                })
                .collect();
            if !images.is_empty() {
                *session.last_image_user_msg.lock().unwrap() = Some(LastImageUserMsg {
                    message_seq: seq,
                    message_turn_id: msg.turn_id.clone(),
                    images,
                });
            }
        }
        messages.push(msg.clone());
        seq
    }
}

pub struct BeginTurnCommand {
    pub user_msg: Message,
    pub presentation: Option<crate::user_input::UserInputPresentation>,
}

impl BeginTurnCommand {
    pub fn execute(&self, session: &Session) -> TurnId {
        let turn_id = self.user_msg.turn_id.clone();
        *session.turn.current_turn.lock().unwrap() = Some(turn_id.clone());
        *session.turn.flow_cancel.lock().unwrap() = tokio_util::sync::CancellationToken::new();
        session.sink.emit(Event::TurnStart {
            turn_id: turn_id.clone(),
        });
        let _ = session
            .stream_tx()
            .send(crate::stream::StreamFrame::TurnStarted {
                turn_id: turn_id.to_string(),
            });
        AppendMessageCommand {
            msg: self.user_msg.clone(),
            flow_run_id: None,
            presentation: self.presentation.clone(),
            injection_id: None,
        }
        .execute(session);
        turn_id
    }
}

fn extract_mermaid_blocks(msg: &crate::message::Message) -> Vec<String> {
    let text = msg.text_concat();
    let mut blocks = Vec::new();
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            let lang = trimmed.trim_start_matches("```").trim();
            if lang == "mermaid" {
                let mut source = String::new();
                for inner in lines.by_ref() {
                    if inner.trim() == "```" {
                        break;
                    }
                    if !source.is_empty() {
                        source.push('\n');
                    }
                    source.push_str(inner);
                }
                if !source.is_empty() {
                    blocks.push(source);
                }
            } else {
                for inner in lines.by_ref() {
                    if inner.trim() == "```" {
                        break;
                    }
                }
            }
        }
    }
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use tempfile::TempDir;

    #[test]
    fn context_window_measurement_is_paired_with_its_model() {
        let state = CompactionState::new();
        state.store_model_window("model-a", 42);

        assert_eq!(state.model_window_for("model-a"), Some(42));
        assert_eq!(state.model_window_for("model-b"), None);
    }

    #[test]
    fn provider_measurement_calibrates_a_fresh_estimate_without_becoming_a_stale_floor() {
        let state = CompactionState::new();
        state.store_calibrated_model_window("provider-a", "model-a", 1_040_000, 860_000);

        assert_eq!(
            state.calibrated_estimate("provider-a", "model-a", 870_000),
            1_052_094
        );
        assert_eq!(
            state.calibrated_estimate("provider-a", "model-a", 430_000),
            520_000
        );
        assert_eq!(
            state.calibrated_estimate("provider-b", "model-a", 870_000),
            870_000
        );
        assert_eq!(
            state.calibrated_estimate("provider-a", "model-b", 870_000),
            870_000
        );
    }

    #[test]
    fn legacy_provider_measurement_remains_a_preflight_floor() {
        let state = CompactionState::new();
        state.store_model_window("model-a", 1_045_605);

        assert_eq!(
            state.calibrated_estimate("provider-a", "model-a", 864_732),
            1_045_605
        );
        assert_eq!(
            state.calibrated_estimate("provider-a", "model-b", 864_732),
            864_732
        );

        state.store_model_window("model-a", 250_000);
        assert_eq!(
            state.calibrated_estimate("provider-a", "model-a", 300_000),
            300_000
        );
    }

    #[test]
    fn last_context_usage_store_evicts_the_oldest_identity() {
        let mut store = LastContextUsageStore::default();
        for index in 0..=MAX_LAST_CONTEXT_USAGES {
            store.insert(
                crate::context_plan::ContextUsageKey {
                    provider: "provider".into(),
                    model: format!("model-{index}"),
                    call_purpose: crate::context_plan::ContextCallPurpose::General,
                    call_identity: crate::context_plan::ContextCallIdentity::detached(),
                },
                crate::context_plan::ContextUsageRecord {
                    plan_id: crate::context_plan::ContextPlanId::now(),
                    usage: crate::provider::TokenUsage::default(),
                },
            );
        }

        assert_eq!(store.entries.len(), MAX_LAST_CONTEXT_USAGES);
        assert!(!store.entries.keys().any(|key| key.model == "model-0"));
        assert!(
            store
                .entries
                .keys()
                .any(|key| key.model == format!("model-{MAX_LAST_CONTEXT_USAGES}"))
        );
    }

    fn permission_authority() -> crate::flow_authority::EffectiveAuthority {
        use crate::trust::{ExecutionPolicy, PolicyAction, RiskKind};
        crate::flow_authority::EffectiveAuthority {
            execution_policy: ExecutionPolicy::Controlled,
            allowed_tiers: [true; 5],
            allowed_risks: BTreeSet::from([
                RiskKind::Network,
                RiskKind::WorkspaceExternal,
                RiskKind::Irreversible,
                RiskKind::FilesystemWrite,
                RiskKind::ProcessSpawn,
                RiskKind::RepositoryMutation,
                RiskKind::CrossSession,
                RiskKind::CrossProject,
                RiskKind::CrossHost,
            ]),
            tier_ceiling: [PolicyAction::Auto; 5],
            risk_ceiling: [PolicyAction::Auto; 9],
            shell: true,
            permission_management: true,
            workspace_root: None,
            filesystem_scope: crate::flow_authority::FilesystemScope::Workspace,
        }
    }

    fn submit_session_permission(session: &Session) -> crate::permission::PermissionRequestId {
        let identity = session
            .flow_registry
            .register_root(
                session.id().to_string(),
                crate::event::FlowRunId::now(),
                permission_authority(),
            )
            .unwrap();
        let intent = crate::permission::PermissionIntent {
            tool_use_id: "session-constructor-call".into(),
            tool_name: "bash.spawn".into(),
            call_intent: None,
            tier: crate::tool::Tier::Two,
            risks: BTreeSet::new(),
            args_digest: "sha256:session-constructor".into(),
            preview: None,
            provenance: crate::permission::ResourceProvenance::none(),
        };
        let policy = crate::trust::TrustConfig {
            mode: crate::trust::TrustMode::Steady,
            ..crate::trust::TrustConfig::default()
        };
        let crate::permission::SubmissionOutcome::Pending(pending) = session
            .permission_broker
            .submit(
                Some(&identity.session_id),
                Some(&identity.run_id),
                intent,
                false,
                &policy,
            )
            .unwrap()
        else {
            panic!("expected pending session permission");
        };
        pending.request.request_id.clone()
    }

    fn write_events(dir: &Path, lines: &[&str]) {
        let path = dir.join("events.jsonl");
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();
    }

    #[tokio::test]
    async fn resumed_session_parses_each_event_once_and_hands_off_transcript() {
        let root = TempDir::new().unwrap();
        let created = Session::open(root.path()).unwrap();
        let sid = created.id().to_string();
        let turn_id = crate::event::TurnId::now();
        created.sink().emit(crate::event::Event::UserMsg {
            turn_id: turn_id.clone(),
            flow_run_id: None,
            message: crate::message::Message::user_text(turn_id, "once"),
            presentation: None,
            injection_id: None,
        });
        created.flush_writer().await;
        created.shutdown().await;
        drop(created);
        crate::event_log::reader::reset_parse_attempts();
        let mut transcript = Vec::new();
        let mut observer = |entry| transcript.push(entry);

        let reopened = Session::open_existing_with_replay_observer(
            root.path(),
            &sid,
            None,
            None,
            crate::trust::TrustConfig::default(),
            &mut observer,
        )
        .unwrap();

        assert_eq!(crate::event_log::reader::parse_attempts(), 1);
        assert!(matches!(
            transcript.as_slice(),
            [TranscriptEntry::Message { message, .. }] if message.text_concat() == "once"
        ));
        assert_eq!(reopened.messages_full().len(), 1);
        let turn_id = crate::event::TurnId::now();
        reopened.sink().emit(crate::event::Event::AssistantMsg {
            turn_id: turn_id.clone(),
            flow_run_id: None,
            message: crate::message::Message::assistant_text(turn_id, "after open"),
        });
        let suffix = reopened.transcript_since_open();
        assert!(matches!(
            suffix.as_slice(),
            [TranscriptEntry::Message { message, .. }] if message.text_concat() == "after open"
        ));
        reopened.shutdown().await;
    }

    #[test]
    #[ignore = "large synthetic verification for the streaming resume path"]
    fn resume_parses_five_hundred_thousand_lines_once() {
        use std::io::Write;

        const EVENT_COUNT: usize = 500_000;
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("events.jsonl");
        let envelope = crate::event::EventEnvelope::new(
            1,
            crate::event::Event::TurnStart {
                turn_id: crate::event::TurnId::now(),
            },
        );
        let mut line = serde_json::to_vec(&envelope).unwrap();
        line.push(b'\n');
        let file = std::fs::File::create(&path).unwrap();
        let mut writer = std::io::BufWriter::new(file);
        for _ in 0..EVENT_COUNT {
            writer.write_all(&line).unwrap();
        }
        writer.flush().unwrap();
        let file_bytes = std::fs::metadata(&path).unwrap().len();

        crate::event_log::reader::reset_parse_attempts();
        let started = std::time::Instant::now();
        let mut transcript = Vec::new();
        let mut observer = |entry| transcript.push(entry);
        let _ =
            crate::event_log::replay::SessionReplay::from_path(&path, Some(&mut observer)).unwrap();
        let elapsed = started.elapsed();
        let attempts = crate::event_log::reader::parse_attempts();
        assert_eq!(attempts, EVENT_COUNT as u64);
        eprintln!(
            "baseline resume: events={EVENT_COUNT} file_bytes={file_bytes} parses={attempts} elapsed_ms={}",
            elapsed.as_millis()
        );
    }

    #[test]
    fn new_session_constructor_persists_supplied_trust() {
        let root = TempDir::new().unwrap();
        let trust = crate::trust::TrustConfig {
            mode: crate::trust::TrustMode::Eager,
            ..crate::trust::TrustConfig::default()
        };
        let session = Session::open_with_trust(root.path(), trust.clone()).unwrap();
        assert_eq!(session.trust_config(), trust);
        assert_eq!(read_trust(session.dir()).unwrap(), trust);
    }

    #[test]
    fn existing_session_constructor_preserves_session_trust_over_global() {
        let root = TempDir::new().unwrap();
        let session_trust = crate::trust::TrustConfig {
            mode: crate::trust::TrustMode::Eager,
            ..crate::trust::TrustConfig::default()
        };
        let created = Session::open_with_trust(root.path(), session_trust.clone()).unwrap();
        let sid = created.id().to_string();
        drop(created);
        let global_trust = crate::trust::TrustConfig {
            mode: crate::trust::TrustMode::Reckless,
            ..crate::trust::TrustConfig::default()
        };
        let reopened = Session::open_existing_with_trust(root.path(), &sid, global_trust).unwrap();
        assert_eq!(reopened.trust_config(), session_trust);
    }

    #[test]
    fn missing_trust_uses_global_and_persists_it() {
        let root = TempDir::new().unwrap();
        let created = Session::open(root.path()).unwrap();
        let sid = created.id().to_string();
        let session_dir = created.dir().to_path_buf();
        drop(created);
        std::fs::remove_file(trust_path(&session_dir)).unwrap();
        let global_trust = crate::trust::TrustConfig {
            mode: crate::trust::TrustMode::Reckless,
            ..crate::trust::TrustConfig::default()
        };
        let reopened =
            Session::open_existing_with_trust(root.path(), &sid, global_trust.clone()).unwrap();
        assert_eq!(reopened.trust_config(), global_trust);
        assert_eq!(read_trust(&session_dir).unwrap(), global_trust);
    }

    #[test]
    fn corrupt_trust_rejects_existing_session() {
        let root = TempDir::new().unwrap();
        let created = Session::open(root.path()).unwrap();
        let sid = created.id().to_string();
        let session_dir = created.dir().to_path_buf();
        drop(created);
        std::fs::write(trust_path(&session_dir), b"not json").unwrap();
        let error = match Session::open_existing_with_trust(
            root.path(),
            &sid,
            crate::trust::TrustConfig::default(),
        ) {
            Ok(_) => panic!("corrupt trust snapshot was accepted"),
            Err(error) => error,
        };
        assert!(matches!(error, SessionOpenError::Trust { .. }));
    }

    #[test]
    fn open_existing_rejects_obsolete_outside_in_trust_snapshot() {
        let root = TempDir::new().unwrap();
        let created = Session::open(root.path()).unwrap();
        let sid = created.id().to_string();
        let session_dir = created.dir().to_path_buf();
        drop(created);
        std::fs::write(
            trust_path(&session_dir),
            br#"{"mode":"steady","outside":"allow"}"#,
        )
        .unwrap();

        let error = match Session::open_existing_with_trust(
            root.path(),
            &sid,
            crate::trust::TrustConfig::default(),
        ) {
            Ok(_) => panic!("obsolete outside field was accepted"),
            Err(error) => error,
        };

        assert!(
            matches!(error, SessionOpenError::Trust { source, .. } if source.to_string().contains("outside"))
        );
    }

    #[test]
    fn open_existing_rejects_obsolete_nested_risk_in_trust_snapshot() {
        let root = TempDir::new().unwrap();
        let created = Session::open(root.path()).unwrap();
        let sid = created.id().to_string();
        let session_dir = created.dir().to_path_buf();
        drop(created);
        std::fs::write(
            trust_path(&session_dir),
            br#"{"mode":"eager","risks":{"eager":{"outside_workspace":"deny"}}}"#,
        )
        .unwrap();
        let valid = Session::open_existing_with_trust(
            root.path(),
            &sid,
            crate::trust::TrustConfig::default(),
        )
        .unwrap();
        assert_eq!(
            valid
                .trust_config()
                .resolve_risk(crate::trust::RiskKind::WorkspaceExternal),
            crate::trust::PolicyAction::Deny
        );
        drop(valid);

        std::fs::write(
            trust_path(&session_dir),
            br#"{"mode":"eager","risks":{"eager":{"sandbox_violation":"deny","outside_workspace":"deny"}}}"#,
        )
        .unwrap();
        let error = match Session::open_existing_with_trust(
            root.path(),
            &sid,
            crate::trust::TrustConfig::default(),
        ) {
            Ok(_) => panic!("obsolete sandbox_violation risk was accepted"),
            Err(error) => error,
        };

        assert!(
            matches!(error, SessionOpenError::Trust { source, .. } if source.to_string().contains("sandbox_violation"))
        );
    }

    #[test]
    fn session_permission_pipeline_a_b_binds_each_broker_to_only_its_registry() {
        let root = TempDir::new().unwrap();
        let session_a = Session::open(root.path()).unwrap();
        let session_b = Session::open(root.path()).unwrap();
        assert!(
            session_a
                .permission_broker
                .is_for_registry(&session_a.flow_registry)
        );
        assert!(
            session_b
                .permission_broker
                .is_for_registry(&session_b.flow_registry)
        );
        assert!(
            !session_a
                .permission_broker
                .is_for_registry(&session_b.flow_registry)
        );
        assert!(
            !session_b
                .permission_broker
                .is_for_registry(&session_a.flow_registry)
        );
    }

    #[tokio::test]
    async fn fresh_persistent_session_persists_permission_before_matching_stream_frame() {
        let root = TempDir::new().unwrap();
        let session = Session::open(root.path()).unwrap();
        let mut stream = session.stream_subscribe();

        let request_id = submit_session_permission(&session);

        assert!(session.sink().snapshot().iter().any(|event| matches!(
            event,
            crate::event::Event::PermissionRequestCreated { payload }
                if payload.request_id.as_ref() == Some(&request_id)
        )));
        session.flush_writer().await;
        let persisted = std::fs::read_to_string(session.dir().join("events.jsonl")).unwrap();
        let request_id_text = request_id.to_string();
        assert!(persisted.lines().any(|line| {
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            value["type"] == "permission_request_created"
                && value["payload"]["request_id"].as_str() == Some(request_id_text.as_str())
        }));
        assert!(matches!(
            stream.try_recv().unwrap(),
            StreamFrame::PermissionRequestCreated { payload, .. }
                if payload.request_id.as_ref() == Some(&request_id)
        ));
        session.shutdown().await;
    }

    #[tokio::test]
    async fn reopened_and_ephemeral_sessions_install_permission_projectors() {
        let root = TempDir::new().unwrap();
        let created = Session::open(root.path()).unwrap();
        let sid = created.id().to_string();
        created.shutdown().await;
        drop(created);

        let reopened = Session::open_existing(root.path(), &sid).unwrap();
        let mut reopened_stream = reopened.stream_subscribe();
        let reopened_id = submit_session_permission(&reopened);
        assert!(reopened.sink().snapshot().iter().any(|event| matches!(
            event,
            crate::event::Event::PermissionRequestCreated { payload }
                if payload.request_id.as_ref() == Some(&reopened_id)
        )));
        assert!(matches!(
            reopened_stream.try_recv().unwrap(),
            StreamFrame::PermissionRequestCreated { payload, .. }
                if payload.request_id.as_ref() == Some(&reopened_id)
        ));
        reopened.shutdown().await;

        let ephemeral = Session::open_ephemeral();
        let mut ephemeral_stream = ephemeral.stream_subscribe();
        let ephemeral_id = submit_session_permission(&ephemeral);
        assert!(ephemeral.sink().snapshot().iter().any(|event| matches!(
            event,
            crate::event::Event::PermissionRequestCreated { payload }
                if payload.request_id.as_ref() == Some(&ephemeral_id)
        )));
        assert!(matches!(
            ephemeral_stream.try_recv().unwrap(),
            StreamFrame::PermissionRequestCreated { payload, .. }
                if payload.request_id.as_ref() == Some(&ephemeral_id)
        ));
    }

    #[tokio::test]
    async fn reopening_session_does_not_hydrate_permission_broker_state() {
        let root = TempDir::new().unwrap();
        let created = Session::open(root.path()).unwrap();
        let sid = created.id().to_string();
        submit_session_permission(&created);
        created.flush_writer().await;
        created.shutdown().await;
        drop(created);

        let reopened = Session::open_existing(root.path(), &sid).unwrap();
        assert!(reopened.permission_broker.list().is_empty());
        assert!(reopened.permission_broker.grants().is_empty());
        let actor = reopened
            .flow_registry
            .register_root(sid, crate::event::FlowRunId::now(), permission_authority())
            .unwrap();
        assert!(
            reopened
                .permission_broker
                .visible_group_list(&actor)
                .unwrap()
                .is_empty()
        );
        reopened.shutdown().await;
    }

    #[test]
    fn update_trust_persists_then_notifies_subscribers() {
        let root = TempDir::new().unwrap();
        let session =
            Session::open_with_trust(root.path(), crate::trust::TrustConfig::default()).unwrap();
        let mut rx = session.subscribe_trust();
        let mut next = session.trust_config();
        next.mode = crate::trust::TrustMode::Eager;

        session.update_trust(next.clone(), |_| Ok(())).unwrap();

        assert!(rx.has_changed().unwrap());
        assert_eq!(*rx.borrow_and_update(), next);
        assert_eq!(read_trust(&session.dir).unwrap(), next);
    }

    #[test]
    fn update_trust_rolls_back_session_when_global_persist_fails() {
        let root = TempDir::new().unwrap();
        let previous = crate::trust::TrustConfig::default();
        let session = Session::open_with_trust(root.path(), previous.clone()).unwrap();
        let rx = session.subscribe_trust();
        let mut next = previous.clone();
        next.mode = crate::trust::TrustMode::Reckless;

        let error = session
            .update_trust(next, |_| Err(std::io::Error::other("global write failed")))
            .unwrap_err();

        assert!(
            matches!(error, TrustUpdateError::Global(source) if source.to_string() == "global write failed")
        );
        assert!(!rx.has_changed().unwrap());
        assert_eq!(session.trust_config(), previous);
        assert_eq!(read_trust(&session.dir).unwrap(), previous);
    }

    #[test]
    fn update_trust_reports_rollback_failure() {
        let root = TempDir::new().unwrap();
        let previous = crate::trust::TrustConfig::default();
        let session = Session::open_with_trust(root.path(), previous.clone()).unwrap();
        let trust_file = trust_path(session.dir());
        let mut next = previous;
        next.mode = crate::trust::TrustMode::Eager;

        let error = session
            .update_trust(next, |_| {
                std::fs::remove_file(&trust_file).unwrap();
                std::fs::create_dir(&trust_file).unwrap();
                Err(std::io::Error::other("global write failed"))
            })
            .unwrap_err();

        assert!(matches!(error, TrustUpdateError::RollbackFailed { .. }));
    }

    #[test]
    fn successful_flow_count_triggers_at_powers_of_three_and_resets_per_session() {
        let session = Session::open_ephemeral();
        let mut hits = Vec::new();
        for _ in 0..27 {
            if let Some(count) = session.record_successful_flow() {
                hits.push(count);
            }
        }
        assert_eq!(hits, vec![3, 9, 27]);
        assert_eq!(session.successful_flow_count(), 27);
        assert_eq!(Session::open_ephemeral().successful_flow_count(), 0);
    }

    #[tokio::test]
    async fn commit_rewritten_window_uses_checkpoint_without_legacy_range_replay() {
        let session = Session::open_ephemeral();
        assert_eq!(session.context_epoch(), None);
        let original = vec![
            Message::user_text(TurnId::now(), "first user"),
            Message::assistant_text(TurnId::now(), "large output".repeat(2_000)),
            Message::user_text(TurnId::now(), "current user"),
        ];
        for message in original.clone() {
            session.append_message(message, None);
        }
        let replacement = vec![
            original[0].clone(),
            Message::assistant_text(TurnId::now(), "persisted omission"),
            original[2].clone(),
        ];
        let before_tokens = crate::compaction::estimate_tokens_for_messages(&original);
        let captured = session.messages();

        session
            .commit_rewritten_window(&captured, replacement.clone(), before_tokens, 1)
            .await
            .expect("checkpoint write")
            .expect("rewrite commit");

        assert_eq!(
            session.context_epoch(),
            Some(checkpoint_epoch_digest(&replacement))
        );
        assert_eq!(session.messages().as_ref(), replacement.as_slice());
        let events = session.sink().snapshot();
        assert!(events.iter().any(|event| matches!(
            event,
            Event::ContextCompact {
                replacement_msg_seq: None,
                ..
            }
        )));
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::SystemMsg { .. }))
        );
        let checkpoint = events
            .into_iter()
            .find(|event| matches!(event, Event::Checkpoint { .. }))
            .expect("checkpoint");
        let replay = crate::message_stream::MessageStream::new(std::sync::Arc::new(
            std::sync::Mutex::new(vec![crate::event::EventEnvelope::new(1, checkpoint)]),
        ));
        assert_eq!(&*replay.window(), replacement.as_slice());
    }

    #[test]
    fn replayed_context_epoch_ignores_messages_appended_after_checkpoint() {
        let checkpoint = vec![Message::assistant_text(TurnId::now(), "rewritten")];
        let mut replay = checkpoint
            .iter()
            .cloned()
            .enumerate()
            .map(|(index, message)| (u64::MAX - index as u64, message))
            .collect::<Vec<_>>();
        let expected = replayed_checkpoint_epoch(&replay);
        replay.push((42, Message::user_text(TurnId::now(), "later")));

        assert_eq!(replayed_checkpoint_epoch(&replay), expected);
        assert_eq!(expected, Some(checkpoint_epoch_digest(&checkpoint)));
    }

    #[tokio::test]
    async fn commit_compacted_window_updates_live_handle_and_checkpoint_replay() {
        let session = Session::open_ephemeral();
        let old = vec![
            Message::user_text(TurnId::now(), "old user".repeat(2_000)),
            Message::assistant_text(TurnId::now(), "old assistant".repeat(2_000)),
            Message::user_text(TurnId::now(), "current user"),
        ];
        for message in old.clone() {
            session.append_message(message, None);
        }
        let replacement = vec![
            Message::system_compact_summary(TurnId::now(), "anchor", 0, 1, 2),
            old[2].clone(),
            Message::assistant_text(TurnId::now(), "persisted omission"),
        ];
        let before_tokens = crate::compaction::estimate_tokens_for_messages(&old);
        let range = crate::compaction::CompactRange {
            start: 0,
            end: 2,
            tokens_saved_estimate: before_tokens,
        };

        session
            .commit_compacted_window(
                "anchor".into(),
                &session.messages(),
                replacement.clone(),
                range,
                before_tokens,
            )
            .await
            .expect("checkpoint write")
            .expect("commit");

        assert_eq!(session.messages().as_ref(), replacement.as_slice());
        assert_eq!(
            session.messages_handle().lock().unwrap().as_slice(),
            replacement.as_slice()
        );
        let checkpoint = session
            .sink()
            .snapshot()
            .into_iter()
            .find(|event| matches!(event, Event::Checkpoint { .. }))
            .expect("checkpoint");
        let replay = crate::message_stream::MessageStream::new(std::sync::Arc::new(
            std::sync::Mutex::new(vec![crate::event::EventEnvelope::new(1, checkpoint)]),
        ));
        assert_eq!(&*replay.window(), replacement.as_slice());
    }

    #[test]
    fn replay_applies_attachment_degraded_patch() {
        let dir = TempDir::new().unwrap();
        let user_msg = r#"{"type":"user_msg","seq":5,"turn_id":"019f0000-0000-7000-0000-000000000001","message":{"role":"user","parts":[{"type":"image","source":{"media_type":"image/png","data":{"kind":"path","path":"/tmp/photo.png"}}},{"type":"text","text":"describe"}],"turn_id":"019f0000-0000-7000-0000-000000000001"},"ts":"2026-07-07T00:00:00Z"}"#;
        let degrade = r#"{"type":"attachment_degraded","seq":6,"turn_id":null,"flow_run_id":null,"message_seq":5,"part_index":0,"file_basename":"photo.png","reason":"image_too_large","ts":"2026-07-07T00:00:01Z"}"#;
        write_events(dir.path(), &[user_msg, degrade]);
        let entries = replay_transcript_from(&dir.path().join("events.jsonl")).unwrap();
        let msg = entries
            .into_iter()
            .find_map(|e| match e {
                TranscriptEntry::Message { message, .. } => Some(message),
                _ => None,
            })
            .unwrap();
        assert_eq!(msg.parts.len(), 2);
        match &msg.parts[0] {
            crate::message::MessagePart::Text { text } => {
                assert!(text.contains("photo.png"), "expected basename: {text}");
                assert!(text.contains("image_too_large"), "expected reason: {text}");
                assert!(text.starts_with("[attachment unavailable"));
            }
            other => panic!("expected Text stub, got {other:?}"),
        }
        assert!(matches!(
            msg.parts[1],
            crate::message::MessagePart::Text { .. }
        ));
    }

    #[test]
    fn approval_registry_always_queues_for_manual_decision() {
        let reg = std::sync::Arc::new(ApprovalRegistry::new());
        let pending = PendingApproval {
            tool_use_id: "tu42".into(),
            tool_name: "fs.write".into(),
            args_preview: "{}".into(),
            preview: None,
            level: crate::tool::ApprovalLevel::Approve,
            run_id: FlowRunId::now(),
            emitted_at: chrono::Utc::now(),
        };
        let mut rx = reg.request(pending);
        assert_eq!(reg.list_pending().len(), 1);
        assert!(rx.try_recv().is_err(), "should still be queued");
        let view = reg.subscribe();
        assert_eq!(
            view.borrow().len(),
            1,
            "late subscribers must see pending approvals"
        );
        drop(view);
        assert!(reg.decide("tu42", ApprovalDecision::Approve));
        let got = rx.blocking_recv().unwrap();
        assert!(matches!(got, ApprovalDecision::Approve));
        assert!(reg.list_pending().is_empty());
        assert!(reg.subscribe().borrow().is_empty());
    }

    #[test]
    fn approval_registry_decide_all_flushes_queue() {
        let reg = ApprovalRegistry::new();
        let mut rxs = Vec::new();
        for i in 0..3 {
            rxs.push(reg.request(PendingApproval {
                tool_use_id: format!("tu{i}"),
                tool_name: "bash.exec".into(),
                args_preview: "{}".into(),
                preview: None,
                level: crate::tool::ApprovalLevel::Dangerous,
                run_id: FlowRunId::now(),
                emitted_at: chrono::Utc::now(),
            }));
        }
        assert_eq!(reg.list_pending().len(), 3);
        assert_eq!(
            reg.decide_all(ApprovalDecision::Deny {
                reason: "user cancelled".into()
            }),
            3
        );
        assert!(reg.list_pending().is_empty());
    }

    #[test]
    fn compact_review_registry_auto_accepts_when_no_subscriber() {
        let reg = CompactReviewRegistry::new();
        let pending = PendingCompactReview {
            review_id: "r1".into(),
            summary: "gist".into(),
            slice_preview: String::new(),
            slice_count: 0,
            range_start: 0,
            range_end: 0,
            tokens_before: 0,
            emitted_at: chrono::Utc::now(),
        };
        let rx = reg.request(pending);
        let got = rx.blocking_recv().unwrap();
        assert!(matches!(got, CompactReviewDecision::AcceptAsIs));
        assert!(reg.list_pending().is_none());
    }

    #[test]
    fn compact_review_registry_holds_pending_and_decides() {
        let reg = std::sync::Arc::new(CompactReviewRegistry::new());
        let _sub = reg.subscribe();
        let pending = PendingCompactReview {
            review_id: "r2".into(),
            summary: "old".into(),
            slice_preview: "slice".into(),
            slice_count: 3,
            range_start: 1,
            range_end: 4,
            tokens_before: 500,
            emitted_at: chrono::Utc::now(),
        };
        let mut rx = reg.request(pending);
        assert!(rx.try_recv().is_err(), "should be queued");
        assert!(reg.list_pending().is_some());
        assert!(reg.decide(
            "r2",
            CompactReviewDecision::AcceptEdited {
                summary: "new".into()
            }
        ));
        let got = rx.blocking_recv().unwrap();
        match got {
            CompactReviewDecision::AcceptEdited { summary } => assert_eq!(summary, "new"),
            other => panic!("unexpected decision: {other:?}"),
        }
        assert!(reg.list_pending().is_none());
    }

    #[test]
    fn compact_review_registry_reject_flushes() {
        let reg = std::sync::Arc::new(CompactReviewRegistry::new());
        let _sub = reg.subscribe();
        let rx = reg.request(PendingCompactReview {
            review_id: "r3".into(),
            summary: String::new(),
            slice_preview: String::new(),
            slice_count: 0,
            range_start: 0,
            range_end: 0,
            tokens_before: 0,
            emitted_at: chrono::Utc::now(),
        });
        assert!(reg.decide("r3", CompactReviewDecision::Reject));
        let got = rx.blocking_recv().unwrap();
        assert!(matches!(got, CompactReviewDecision::Reject));
    }

    #[test]
    fn replay_context_snapshot_accumulates_llm_call_usage() {
        let dir = TempDir::new().unwrap();
        let events = [
            r#"{"type":"llm_call","seq":1,"model":"anthropic/claude-4","provider":"anthropic","usage":{"input":100,"cached_input":10,"output":50,"cache_write":0},"wallclock_ms":1000,"status":{"kind":"ok"},"run_id":"019f0000-0000-7000-0000-000000000099","ts":"2026-07-08T00:00:00Z"}"#,
            r#"{"type":"user_msg","seq":2,"turn_id":"019f0000-0000-7000-0000-000000000002","message":{"role":"user","parts":[{"type":"text","text":"hi"}],"turn_id":"019f0000-0000-7000-0000-000000000002"},"ts":"2026-07-08T00:00:00Z"}"#,
            r#"{"type":"llm_call","seq":3,"model":"anthropic/claude-4","provider":"anthropic","usage":{"input":200,"cached_input":0,"output":80,"cache_write":0},"wallclock_ms":1000,"status":{"kind":"ok"},"run_id":"019f0000-0000-7000-0000-000000000099","ts":"2026-07-08T00:00:01Z"}"#,
        ];
        write_events(dir.path(), &events);
        let snap = replay_context_snapshot_from(&dir.path().join("events.jsonl"));
        assert_eq!(snap.model, "anthropic/claude-4");
        assert_eq!(snap.provider, "anthropic");
        assert_eq!(snap.tokens_in, 310);
        assert_eq!(snap.tokens_out, 130);
        assert_eq!(snap.cache_read, 10);
        assert_eq!(snap.primary_usage().unwrap().tokens_in, 310);
    }

    #[test]
    fn replay_context_snapshot_ignores_errored_llm_call_usage() {
        let dir = TempDir::new().unwrap();
        let events = [
            r#"{"type":"llm_call","seq":1,"model":"primary-model","provider":"primary-provider","context_call_purpose":"general","context_call_identity":{"scope":"root","session_id":"session"},"usage":{"input":280000,"cached_input":0,"output":0,"cache_write":0},"usage_source":"estimated","wallclock_ms":1000,"status":{"kind":"errored","message":"rate limited"},"run_id":"019f0000-0000-7000-0000-000000000099","ts":"2026-07-08T00:00:00Z"}"#,
            r#"{"type":"llm_call","seq":2,"model":"primary-model","provider":"primary-provider","context_call_purpose":"general","context_call_identity":{"scope":"root","session_id":"session"},"usage":{"input":100,"cached_input":400,"output":20,"cache_write":0},"usage_source":"provider","wallclock_ms":1000,"status":{"kind":"ok"},"run_id":"019f0000-0000-7000-0000-000000000099","ts":"2026-07-08T00:00:01Z"}"#,
        ];
        write_events(dir.path(), &events);

        let snap = replay_context_snapshot_from(&dir.path().join("events.jsonl"));

        assert_eq!(snap.tokens_in, 500);
        assert_eq!(snap.tokens_out, 20);
        assert_eq!(snap.usage_buckets.len(), 1);
        assert_eq!(snap.primary_usage().unwrap().calls, 1);
    }

    #[test]
    fn replay_context_snapshot_skips_subagent_llm_calls() {
        let dir = TempDir::new().unwrap();
        let events = [
            r#"{"type":"llm_call","seq":1,"model":"zhipuai/glm-5.2","provider":"zhipu","usage":{"input":100,"cached_input":0,"output":50,"cache_write":0},"wallclock_ms":1000,"status":{"kind":"ok"},"run_id":"019f0000-0000-7000-0000-000000000099","ts":"2026-07-08T00:00:00Z"}"#,
            r#"{"type":"llm_call","seq":2,"model":"gpt-4o-mini","provider":"openai","usage":{"input":200,"cached_input":0,"output":80,"cache_write":0},"wallclock_ms":1000,"status":{"kind":"ok"},"run_id":null,"ts":"2026-07-08T00:00:01Z"}"#,
        ];
        write_events(dir.path(), &events);
        let snap = replay_context_snapshot_from(&dir.path().join("events.jsonl"));
        assert_eq!(snap.model, "zhipuai/glm-5.2");
        assert_eq!(snap.tokens_in, 100);
        assert_eq!(snap.tokens_out, 50);
        assert_eq!(snap.usage_buckets.len(), 1);
    }

    #[test]
    fn replay_context_snapshot_separates_explicit_helper_usage() {
        let dir = TempDir::new().unwrap();
        let events = [
            r#"{"type":"llm_call","seq":1,"model":"primary-model","provider":"primary-provider","context_call_purpose":"general","context_call_identity":{"scope":"root","session_id":"session"},"usage":{"input":20,"cached_input":80,"output":10,"cache_write":50},"wallclock_ms":1000,"ttft_ms":120,"tokens_per_second":20.0,"status":{"kind":"ok"},"run_id":"019f0000-0000-7000-0000-000000000099","ts":"2026-07-08T00:00:00Z"}"#,
            r#"{"type":"llm_call","seq":2,"model":"helper-model","provider":"helper-provider","context_call_purpose":"extraction","context_call_identity":{"scope":"detached"},"usage":{"input":1000,"cached_input":0,"output":80,"cache_write":0},"wallclock_ms":1000,"status":{"kind":"ok"},"run_id":null,"ts":"2026-07-08T00:00:01Z"}"#,
        ];
        write_events(dir.path(), &events);
        let snap = replay_context_snapshot_from(&dir.path().join("events.jsonl"));

        assert_eq!(snap.model, "primary-model");
        assert_eq!(snap.provider, "primary-provider");
        assert_eq!(snap.tokens_in, 1_150);
        assert_eq!(snap.usage_buckets.len(), 2);
        let primary = snap.primary_usage().unwrap();
        assert_eq!(primary.tokens_in, 150);
        assert_eq!(primary.cache_read, 80);
        assert_eq!(snap.last_ttft_ms, 120);
    }

    #[test]
    fn compact_review_mode_parses_all_variants() {
        assert_eq!(
            CompactReviewMode::parse("always"),
            Some(CompactReviewMode::Always)
        );
        assert_eq!(
            CompactReviewMode::parse("manual-only"),
            Some(CompactReviewMode::ManualOnly)
        );
        assert_eq!(
            CompactReviewMode::parse("manual_only"),
            Some(CompactReviewMode::ManualOnly)
        );
        assert_eq!(
            CompactReviewMode::parse("never"),
            Some(CompactReviewMode::Never)
        );
        assert_eq!(CompactReviewMode::parse(" bogus "), None);
    }

    #[test]
    fn compact_review_mode_should_review_matrix() {
        assert!(CompactReviewMode::Always.should_review(false));
        assert!(CompactReviewMode::Always.should_review(true));
        assert!(!CompactReviewMode::ManualOnly.should_review(false));
        assert!(CompactReviewMode::ManualOnly.should_review(true));
        assert!(!CompactReviewMode::Never.should_review(false));
        assert!(!CompactReviewMode::Never.should_review(true));
    }

    #[test]
    fn compact_review_registry_new_request_rejects_previous() {
        let reg = std::sync::Arc::new(CompactReviewRegistry::new());
        let _sub = reg.subscribe();
        let rx_a = reg.request(PendingCompactReview {
            review_id: "rA".into(),
            summary: String::new(),
            slice_preview: String::new(),
            slice_count: 0,
            range_start: 0,
            range_end: 0,
            tokens_before: 0,
            emitted_at: chrono::Utc::now(),
        });
        let _rx_b = reg.request(PendingCompactReview {
            review_id: "rB".into(),
            summary: String::new(),
            slice_preview: String::new(),
            slice_count: 0,
            range_start: 0,
            range_end: 0,
            tokens_before: 0,
            emitted_at: chrono::Utc::now(),
        });
        let got = rx_a.blocking_recv().unwrap();
        assert!(matches!(got, CompactReviewDecision::Reject));
    }

    fn mk_form(form_id: &str, prompt: &str) -> crate::form::PendingForm {
        crate::form::PendingForm {
            form_id: form_id.into(),
            run_id: crate::event::FlowRunId::now(),
            tool_use_id: "tu".into(),
            kind: crate::form::FormKind::Confirm {
                prompt: prompt.into(),
            },
            form: crate::form::CompositeForm {
                questions: vec![crate::form::FormQuestion {
                    id: "question".into(),
                    kind: crate::form::FormKind::Confirm {
                        prompt: prompt.into(),
                    },
                }],
            },
            emitted_at: chrono::Utc::now(),
        }
    }

    #[test]
    fn form_registry_auto_cancels_without_subscriber() {
        let reg = FormRegistry::new();
        let rx = reg.request(mk_form("f1", "sure?"));
        let got = rx.blocking_recv().unwrap();
        assert_eq!(got, crate::form::FormSubmission::Rejected);
        assert!(reg.list_pending().is_empty());
    }

    #[tokio::test]
    async fn form_subscriptions_keep_their_answer_destination() {
        let registry = std::sync::Arc::new(FormRegistry::new());
        let a = std::sync::Arc::new(DeferredFormInbox::new(EventSink::new(), vec![]));
        let b = std::sync::Arc::new(DeferredFormInbox::new(EventSink::new(), vec![]));
        let mut a_view = registry.subscribe_for(a.clone());
        let mut b_view = registry.subscribe_for(b.clone());
        let _a_answer = registry.request_with_inbox(mk_form("a", "A"), a.clone());
        let _b_answer = registry.request_with_inbox(mk_form("b", "B"), b.clone());
        for (view, expected) in [(&mut a_view, "a"), (&mut b_view, "b")] {
            tokio::time::timeout(std::time::Duration::from_secs(2), async {
                loop {
                    view.changed().await.unwrap();
                    let forms = view.borrow_and_update();
                    if !forms.is_empty() {
                        assert_eq!(forms.len(), 1);
                        assert_eq!(forms[0].form_id, expected);
                        break;
                    }
                }
            })
            .await
            .unwrap();
        }
        assert!(registry.owns_form("a", &a));
        assert!(!registry.owns_form("a", &b));
        registry.expire("a");
        let reattached = registry.subscribe_for(a.clone());
        assert_eq!(reattached.borrow()[0].form_id, "a");
        registry.cancel("a");
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                a_view.changed().await.unwrap();
                if a_view.borrow_and_update().is_empty() {
                    break;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(b_view.borrow()[0].form_id, "b");
        drop(a_view);
        drop(b_view);
        drop(reattached);
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while registry.subscriber_count() != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }

    #[test]
    fn interaction_registry_snapshots_remain_current_while_views_are_detached() {
        let forms = FormRegistry::new();
        let view = forms.subscribe();
        let _answer = forms.request(mk_form("f1", "Proceed?"));
        assert_eq!(view.borrow().len(), 1);
        drop(view);
        assert!(forms.cancel("f1"));
        assert!(forms.subscribe().borrow().is_empty());

        let reviews = CompactReviewRegistry::new();
        let view = reviews.subscribe();
        let _answer = reviews.request(PendingCompactReview {
            review_id: "r1".into(),
            summary: "summary".into(),
            slice_preview: String::new(),
            slice_count: 0,
            range_start: 0,
            range_end: 0,
            tokens_before: 0,
            emitted_at: chrono::Utc::now(),
        });
        assert!(view.borrow().is_some());
        drop(view);
        assert!(reviews.decide("r1", CompactReviewDecision::Reject));
        assert!(reviews.subscribe().borrow().is_none());
    }

    #[tokio::test]
    async fn form_registry_delivers_answer_by_form_id() {
        let reg = std::sync::Arc::new(FormRegistry::new());
        let _sub = reg.subscribe();
        let rx = reg.request(mk_form("fA", "?"));
        assert_eq!(reg.list_pending().len(), 1);
        let ok = reg.submit(
            "fA",
            crate::form::FormSubmission::Submitted {
                answers: vec![crate::form::FormAnswer::Confirmed { value: true }],
            },
        );
        assert!(ok.await.unwrap());
        let got = rx.await.unwrap();
        assert_eq!(
            got,
            crate::form::FormSubmission::Submitted {
                answers: vec![crate::form::FormAnswer::Confirmed { value: true }],
            }
        );
        assert!(reg.list_pending().is_empty());
    }

    #[tokio::test]
    async fn form_registry_submit_unknown_id_is_noop() {
        let reg = std::sync::Arc::new(FormRegistry::new());
        let _sub = reg.subscribe();
        let _rx = reg.request(mk_form("real", "?"));
        assert!(
            !reg.submit("ghost", crate::form::FormSubmission::Rejected)
                .await
                .unwrap()
        );
        assert_eq!(reg.list_pending().len(), 1);
    }

    #[test]
    fn form_registry_cancel_removes_one_pending_form() {
        let reg = std::sync::Arc::new(FormRegistry::new());
        let _sub = reg.subscribe();
        let rx = reg.request(mk_form("cancel", "?"));
        assert!(reg.cancel("cancel"));
        assert_eq!(
            rx.blocking_recv().unwrap(),
            crate::form::FormSubmission::Rejected
        );
        assert!(reg.list_pending().is_empty());
    }

    #[test]
    fn form_registry_cancel_all_flushes_pending() {
        let reg = std::sync::Arc::new(FormRegistry::new());
        let _sub = reg.subscribe();
        let rx_a = reg.request(mk_form("a", "?"));
        let rx_b = reg.request(mk_form("b", "?"));
        reg.cancel_all();
        assert_eq!(
            rx_a.blocking_recv().unwrap(),
            crate::form::FormSubmission::Rejected
        );
        assert_eq!(
            rx_b.blocking_recv().unwrap(),
            crate::form::FormSubmission::Rejected
        );
        assert!(reg.list_pending().is_empty());
    }

    #[test]
    fn form_registry_queues_multiple_pending() {
        let reg = std::sync::Arc::new(FormRegistry::new());
        let _sub = reg.subscribe();
        let _rx1 = reg.request(mk_form("1", "?"));
        let _rx2 = reg.request(mk_form("2", "?"));
        let pending = reg.list_pending();
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[0].form_id, "1");
        assert_eq!(pending[1].form_id, "2");
    }

    #[test]
    fn replay_without_degraded_events_preserves_image_parts() {
        let dir = TempDir::new().unwrap();
        let user_msg = r#"{"type":"user_msg","seq":1,"turn_id":"019f0000-0000-7000-0000-000000000002","message":{"role":"user","parts":[{"type":"image","source":{"media_type":"image/png","data":{"kind":"path","path":"/tmp/x.png"}}}],"turn_id":"019f0000-0000-7000-0000-000000000002"},"ts":"2026-07-07T00:00:00Z"}"#;
        write_events(dir.path(), &[user_msg]);
        let entries = replay_transcript_from(&dir.path().join("events.jsonl")).unwrap();
        let msg = entries
            .into_iter()
            .find_map(|e| match e {
                TranscriptEntry::Message { message, .. } => Some(message),
                _ => None,
            })
            .unwrap();
        assert!(matches!(
            msg.parts[0],
            crate::message::MessagePart::Image { .. }
        ));
    }

    #[test]
    fn attachment_degrade_updates_only_the_target_user_message() {
        fn image_message(path: &str) -> Message {
            Message {
                role: MessageRole::User,
                parts: vec![crate::message::MessagePart::Image {
                    source: crate::message::ImageSource {
                        media_type: "image/png".into(),
                        data: crate::message::ImageData::Path { path: path.into() },
                        detail: crate::provider::ImageDetail::Auto,
                    },
                }],
                turn_id: TurnId::now(),
                origin: crate::message::MessageOrigin::User,
            }
        }

        let session = Session::open_ephemeral();
        session.append_message(image_message("/tmp/first.png"), None);
        session.append_message(image_message("/tmp/second.png"), None);

        assert_eq!(session.record_attachment_degrade("invalid_image"), 1);
        let messages = session.messages_handle();
        let messages = messages.lock().unwrap();
        assert!(matches!(
            messages[0].parts[0],
            crate::message::MessagePart::Image { .. }
        ));
        assert!(matches!(
            &messages[1].parts[0],
            crate::message::MessagePart::Text { text } if text.contains("second.png")
        ));
    }

    #[test]
    fn replay_messages_from_old_format_no_seq_no_ts() {
        let dir = TempDir::new().unwrap();
        // Old-style JSONL: no seq, no ts on events
        let user_json = r#"{"type":"user_msg","turn_id":"019f0000-0000-7000-0000-000000000001","message":{"role":"user","parts":[{"type":"text","text":"hello"}],"turn_id":"019f0000-0000-7000-0000-000000000001"}}"#;
        let asst_json = r#"{"type":"assistant_msg","turn_id":"019f0000-0000-7000-0000-000000000001","message":{"role":"assistant","parts":[{"type":"text","text":"hi there"}],"turn_id":"019f0000-0000-7000-0000-000000000001"},"flow_run_id":null}"#;
        write_events(dir.path(), &[user_json, asst_json]);
        let msgs = replay_messages_from(&dir.path().join("events.jsonl")).unwrap();
        assert_eq!(msgs.len(), 2, "should load both messages from old format");
        assert_eq!(msgs[0].text_concat(), "hello");
        assert_eq!(msgs[1].text_concat(), "hi there");
    }

    #[test]
    fn replay_messages_from_old_format_with_null_fields() {
        let dir = TempDir::new().unwrap();
        // Old JSON with null turn_id / flow_run_id (graceful parse)
        let sys_json = r#"{"type":"system_msg","turn_id":"019f0000-0000-7000-0000-000000000003","message":{"role":"system","parts":[{"type":"text","text":"note"}],"turn_id":"019f0000-0000-7000-0000-000000000003"}}"#;
        write_events(dir.path(), &[sys_json]);
        let msgs = replay_messages_from(&dir.path().join("events.jsonl")).unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].text_concat(), "note");
    }

    #[test]
    fn replay_messages_from_applies_attachment_degrade_event() {
        let dir = TempDir::new().unwrap();
        let user_msg = r#"{"type":"user_msg","seq":5,"turn_id":"019f0000-0000-7000-0000-000000000001","message":{"role":"user","parts":[{"type":"image","source":{"media_type":"image/png","data":{"kind":"path","path":"/tmp/photo.png"}}},{"type":"text","text":"describe"}],"turn_id":"019f0000-0000-7000-0000-000000000001"},"ts":"2026-07-07T00:00:00Z"}"#;
        let degrade = r#"{"type":"attachment_degraded","seq":6,"turn_id":null,"flow_run_id":null,"message_seq":5,"part_index":0,"file_basename":"photo.png","reason":"image_too_large","ts":"2026-07-07T00:00:01Z"}"#;
        write_events(dir.path(), &[user_msg, degrade]);
        let msgs = replay_messages_from(&dir.path().join("events.jsonl")).unwrap();
        assert_eq!(msgs.len(), 1, "only the user message");
        assert_eq!(msgs[0].parts.len(), 2);
        assert!(matches!(
            &msgs[0].parts[0],
            crate::message::MessagePart::Text { text }
                if text.contains("photo.png") && text.contains("image_too_large")
        ));
        assert!(
            matches!(msgs[0].parts[1], crate::message::MessagePart::Text { .. }),
            "second part should remain text"
        );
    }

    #[test]
    fn replay_messages_from_degrade_before_message_is_noop() {
        let dir = TempDir::new().unwrap();
        // Degrade event appears BEFORE the message it references (should not crash)
        let degrade = r#"{"type":"attachment_degraded","seq":1,"turn_id":null,"flow_run_id":null,"message_seq":99,"part_index":0,"file_basename":"x.png","reason":"test","ts":"2026-07-07T00:00:00Z"}"#;
        let user_msg = r#"{"type":"user_msg","seq":2,"turn_id":"019f0000-0000-7000-0000-000000000001","message":{"role":"user","parts":[{"type":"image","source":{"media_type":"image/png","data":{"kind":"path","path":"/tmp/x.png"}}}],"turn_id":"019f0000-0000-7000-0000-000000000001"},"ts":"2026-07-07T00:00:01Z"}"#;
        write_events(dir.path(), &[degrade, user_msg]);
        let msgs = replay_messages_from(&dir.path().join("events.jsonl")).unwrap();
        assert_eq!(msgs.len(), 1);
        // Image part preserved — degrade referenced unknown message_seq
        assert!(
            matches!(msgs[0].parts[0], crate::message::MessagePart::Image { .. }),
            "image should remain when degrade targets unknown seq"
        );
    }

    #[test]
    fn replay_messages_from_degrade_wrong_seq_leaves_image() {
        let dir = TempDir::new().unwrap();
        let user_msg = r#"{"type":"user_msg","seq":1,"turn_id":"019f0000-0000-7000-0000-000000000001","message":{"role":"user","parts":[{"type":"image","source":{"media_type":"image/png","data":{"kind":"path","path":"/tmp/x.png"}}}],"turn_id":"019f0000-0000-7000-0000-000000000001"},"ts":"2026-07-07T00:00:00Z"}"#;
        // Degrade references wrong message_seq (2, but message has seq 1)
        let degrade = r#"{"type":"attachment_degraded","seq":2,"turn_id":null,"flow_run_id":null,"message_seq":2,"part_index":0,"file_basename":"x.png","reason":"test","ts":"2026-07-07T00:00:01Z"}"#;
        write_events(dir.path(), &[user_msg, degrade]);
        let msgs = replay_messages_from(&dir.path().join("events.jsonl")).unwrap();
        assert_eq!(msgs.len(), 1);
        assert!(
            matches!(msgs[0].parts[0], crate::message::MessagePart::Image { .. }),
            "image should remain when degrade targets wrong seq"
        );
    }

    #[test]
    fn replay_messages_from_applies_context_compact() {
        let dir = TempDir::new().unwrap();
        let user1 = r#"{"type":"user_msg","seq":1,"turn_id":"019f0000-0000-7000-0000-000000000001","message":{"role":"user","parts":[{"type":"text","text":"old u1"}],"turn_id":"019f0000-0000-7000-0000-000000000001"},"ts":"2026-07-07T00:00:00Z"}"#;
        let asst1 = r#"{"type":"assistant_msg","seq":2,"turn_id":"019f0000-0000-7000-0000-000000000001","message":{"role":"assistant","parts":[{"type":"text","text":"old a1"}],"turn_id":"019f0000-0000-7000-0000-000000000001"},"flow_run_id":null,"ts":"2026-07-07T00:00:01Z"}"#;
        let user2 = r#"{"type":"user_msg","seq":3,"turn_id":"019f0000-0000-7000-0000-000000000002","message":{"role":"user","parts":[{"type":"text","text":"old u2"}],"turn_id":"019f0000-0000-7000-0000-000000000002"},"ts":"2026-07-07T00:00:02Z"}"#;
        // replacement message (compact summary)
        let summary = r#"{"type":"system_msg","seq":4,"turn_id":"019f0000-0000-7000-0000-000000000002","message":{"role":"system","parts":[{"type":"compact_summary","summary":"two messages compacted","seq_start":0,"seq_end":1,"count":2}],"turn_id":"019f0000-0000-7000-0000-000000000002"},"ts":"2026-07-07T00:00:03Z"}"#;
        let compact = r#"{"type":"context_compact","seq":5,"session_id":"sess","before_tokens":200,"after_tokens":50,"compacted_range_start":0,"compacted_range_end":1,"summary_text":"two messages compacted","replacement_msg_seq":4,"ts":"2026-07-07T00:00:04Z"}"#;
        let after = r#"{"type":"user_msg","seq":6,"turn_id":"019f0000-0000-7000-0000-000000000003","message":{"role":"user","parts":[{"type":"text","text":"after compact"}],"turn_id":"019f0000-0000-7000-0000-000000000003"},"ts":"2026-07-07T00:00:05Z"}"#;
        write_events(dir.path(), &[user1, asst1, user2, summary, compact, after]);
        let msgs = replay_messages_from(&dir.path().join("events.jsonl")).unwrap();
        // compact range 0-1 removes user1+asst1; user2 (outside range) + summary + after = 3
        assert_eq!(msgs.len(), 3, "compact summary + user2 + after compact");
        assert!(
            matches!(
                msgs[0].parts[0],
                crate::message::MessagePart::CompactSummary { .. }
            ),
            "first should be compact summary"
        );
        if let crate::message::MessagePart::CompactSummary { summary, .. } = &msgs[0].parts[0] {
            assert_eq!(summary, "two messages compacted");
        }
        assert_eq!(msgs[1].text_concat(), "old u2");
        assert_eq!(msgs[2].text_concat(), "after compact");
    }

    #[test]
    fn replay_messages_from_no_replacement_seq_ignores_compact() {
        let dir = TempDir::new().unwrap();
        let user1 = r#"{"type":"user_msg","seq":1,"turn_id":"019f0000-0000-7000-0000-000000000001","message":{"role":"user","parts":[{"type":"text","text":"hello"}],"turn_id":"019f0000-0000-7000-0000-000000000001"},"ts":"2026-07-07T00:00:00Z"}"#;
        // context_compact with no replacement_msg_seq → should be ignored
        let compact = r#"{"type":"context_compact","seq":2,"session_id":"sess","before_tokens":200,"after_tokens":50,"compacted_range_start":0,"compacted_range_end":0,"summary_text":"ignored","replacement_msg_seq":null,"ts":"2026-07-07T00:00:01Z"}"#;
        write_events(dir.path(), &[user1, compact]);
        let msgs = replay_messages_from(&dir.path().join("events.jsonl")).unwrap();
        assert_eq!(msgs.len(), 1, "compact without replacement seq is ignored");
        assert_eq!(msgs[0].text_concat(), "hello");
    }

    #[test]
    fn replay_messages_from_compact_after_no_change_ignored() {
        let dir = TempDir::new().unwrap();
        let user1 = r#"{"type":"user_msg","seq":1,"turn_id":"019f0000-0000-7000-0000-000000000001","message":{"role":"user","parts":[{"type":"text","text":"hello"}],"turn_id":"019f0000-0000-7000-0000-000000000001"},"ts":"2026-07-07T00:00:00Z"}"#;
        let summary = r#"{"type":"system_msg","seq":2,"turn_id":"019f0000-0000-7000-0000-000000000001","message":{"role":"system","parts":[{"type":"compact_summary","summary":"no change","seq_start":0,"seq_end":0,"count":1}],"turn_id":"019f0000-0000-7000-0000-000000000001"},"ts":"2026-07-07T00:00:01Z"}"#;
        // after_tokens >= before_tokens → compaction is no-op
        let compact = r#"{"type":"context_compact","seq":3,"session_id":"sess","before_tokens":50,"after_tokens":100,"compacted_range_start":0,"compacted_range_end":0,"summary_text":"no change","replacement_msg_seq":2,"ts":"2026-07-07T00:00:02Z"}"#;
        write_events(dir.path(), &[user1, summary, compact]);
        let msgs = replay_messages_from(&dir.path().join("events.jsonl")).unwrap();
        assert_eq!(msgs.len(), 2, "compact with after>=before is ignored");
    }

    #[test]
    fn replay_messages_from_missing_file_returns_empty() {
        let dir = TempDir::new().unwrap();
        let msgs = replay_messages_from(&dir.path().join("events.jsonl")).unwrap();
        assert!(msgs.is_empty());
    }

    #[test]
    fn replay_messages_from_empty_file_returns_empty() {
        let dir = TempDir::new().unwrap();
        write_events(dir.path(), &[]);
        let msgs = replay_messages_from(&dir.path().join("events.jsonl")).unwrap();
        assert!(msgs.is_empty());
    }

    #[test]
    fn replay_all_messages_with_seq_includes_compacted() {
        let dir = TempDir::new().unwrap();
        let user1 = r#"{"type":"user_msg","seq":1,"turn_id":"019f0000-0000-7000-0000-000000000001","message":{"role":"user","parts":[{"type":"text","text":"old"}],"turn_id":"019f0000-0000-7000-0000-000000000001"},"ts":"2026-07-07T00:00:00Z"}"#;
        let summary = r#"{"type":"system_msg","seq":4,"turn_id":"019f0000-0000-7000-0000-000000000002","message":{"role":"system","parts":[{"type":"compact_summary","summary":"s","seq_start":0,"seq_end":0,"count":1}],"turn_id":"019f0000-0000-7000-0000-000000000002"},"ts":"2026-07-07T00:00:01Z"}"#;
        let compact = r#"{"type":"context_compact","seq":5,"session_id":"sess","before_tokens":200,"after_tokens":50,"compacted_range_start":0,"compacted_range_end":0,"summary_text":"s","replacement_msg_seq":4,"ts":"2026-07-07T00:00:02Z"}"#;
        write_events(dir.path(), &[user1, summary, compact]);
        let all = replay_all_messages_with_seq(&dir.path().join("events.jsonl")).unwrap();
        // all includes both user1 and summary — compaction NOT applied
        assert_eq!(all.len(), 2, "all messages preserved (no compaction)");
        assert_eq!(all[0].1.text_concat(), "old");
    }

    #[test]
    fn queued_submissions_preserve_order_and_publish_lightweight_views() {
        let session = Session::open_ephemeral();
        let watch = session.subscribe_queued_submissions();
        let first = session
            .enqueue_submission(
                "first",
                Vec::new(),
                crate::InvocationEnv::default(),
                crate::message::MessageOrigin::User,
            )
            .unwrap();
        let second = session
            .enqueue_submission(
                "second",
                Vec::new(),
                crate::InvocationEnv::default(),
                crate::message::MessageOrigin::User,
            )
            .unwrap();

        session
            .move_queued_submission(
                &second.id,
                second.revision,
                crate::submission_queue::SubmissionMove::Up,
            )
            .unwrap();

        let views = session.queued_submissions();
        assert_eq!(
            views
                .iter()
                .map(|view| view.text.as_str())
                .collect::<Vec<_>>(),
            ["second", "first"]
        );
        assert_eq!(views[0].revision, 1);
        assert_eq!(watch.borrow().as_slice(), views.as_slice());
        assert_eq!(session.pop_queued_submission().unwrap().id, second.id);
        assert_eq!(session.pop_queued_submission().unwrap().id, first.id);
        assert!(session.pop_queued_submission().is_none());
    }

    #[test]
    fn llm_claim_stops_at_commands_and_records_consumed_messages() {
        let session = Session::open_ephemeral();
        let turn_id = TurnId::now();
        session.begin_turn(Message::user_text(turn_id.clone(), "initial"));
        for text in ["change direction", ":goal inspect", "later"] {
            session
                .enqueue_submission(
                    text,
                    Vec::new(),
                    crate::InvocationEnv::default(),
                    crate::message::MessageOrigin::User,
                )
                .unwrap();
        }

        let claimed = session.claim_queued_submissions_for_llm(&turn_id, false);
        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0].text_concat(), "change direction");
        assert_eq!(claimed[0].turn_id, turn_id);
        assert_eq!(
            claimed[0].origin,
            crate::message::MessageOrigin::Interjection
        );
        assert_eq!(session.messages().last().unwrap(), &claimed[0]);
        assert_eq!(
            session
                .queued_submissions()
                .iter()
                .map(|item| item.text.as_str())
                .collect::<Vec<_>>(),
            [":goal inspect", "later"]
        );
    }

    #[test]
    fn llm_claim_preserves_effort_images_and_path_attachments_for_new_turns() {
        let session = Session::open_ephemeral();
        let turn_id = TurnId::now();
        for (text, env) in [
            ("@./image.png inspect", crate::InvocationEnv::default()),
            (
                "think harder",
                crate::InvocationEnv::single("effort", crate::value::Value::Str("high".into())),
            ),
        ] {
            session
                .enqueue_submission(text, Vec::new(), env, crate::message::MessageOrigin::User)
                .unwrap();
        }

        assert!(
            session
                .claim_queued_submissions_for_llm(&turn_id, true)
                .is_empty()
        );
        session.begin_turn(Message::user_text(turn_id.clone(), "initial"));
        assert!(
            session
                .claim_queued_submissions_for_llm(&turn_id, true)
                .is_empty()
        );
        assert_eq!(session.queued_submissions().len(), 2);
    }

    #[test]
    fn direct_insert_bypasses_blocked_prefix_and_only_appears_after_pickup() {
        let session = Session::open_ephemeral();
        let turn_id = TurnId::now();
        session.begin_turn(Message::user_text(turn_id.clone(), "initial"));
        session
            .enqueue_submission(
                ":goal inspect",
                Vec::new(),
                crate::InvocationEnv::default(),
                crate::message::MessageOrigin::User,
            )
            .unwrap();
        let presentation = crate::user_input::UserInputPresentation {
            image_offsets: Vec::new(),
            prompt: "check this".into(),
            quote: Some(crate::user_input::QuoteSnapshot {
                text: "selected line".into(),
            }),
        };
        let selected = session
            .enqueue_submission_with_presentation(
                presentation.model_text(),
                Vec::new(),
                crate::InvocationEnv::default(),
                crate::message::MessageOrigin::User,
                Some(presentation.clone()),
            )
            .unwrap();
        let before = session.transcript_since_open().len();
        let id = session
            .insert_queued_submission_l1(&selected.id, selected.revision)
            .unwrap();
        assert_eq!(session.transcript_since_open().len(), before);
        assert_eq!(session.queued_submissions().len(), 1);
        let reserved = session.reserve_injections(&turn_id);
        assert_eq!(reserved.len(), 1);
        assert_eq!(reserved[0].id, id);
        let mut message = Message::user_text(turn_id.clone(), "model-facing insertion");
        message.origin = crate::message::MessageOrigin::Interjection;
        assert!(session.commit_reserved_injections(&[(reserved[0].clone(), message.clone())]));
        assert!(!session.commit_reserved_injections(&[(reserved[0].clone(), message.clone())]));
        assert!(session.reserve_injections(&turn_id).is_empty());
        assert_eq!(session.messages().last(), Some(&message));
        let transcript = session.transcript_since_open();
        assert_eq!(transcript.len(), before + 1);
        assert!(matches!(
            transcript.last(),
            Some(crate::projection::message_window::TranscriptEntry::Message {
                presentation: Some(actual),
                ..
            }) if actual == &presentation
        ));
        session.end_turn();
        assert_eq!(session.queued_submissions().len(), 1);
        assert_eq!(session.queued_submissions()[0].text, ":goal inspect");
    }

    #[test]
    fn direct_insert_returns_to_next_when_turn_ends_before_pickup() {
        let session = Session::open_ephemeral();
        let selected = session
            .enqueue_submission(
                "check the result",
                Vec::new(),
                crate::InvocationEnv::single("effort", crate::value::Value::Str("medium".into())),
                crate::message::MessageOrigin::User,
            )
            .unwrap();
        assert_eq!(selected.insert_block_reason, None);
        assert_eq!(
            session.insert_queued_submission_l1(&selected.id, selected.revision),
            Err(crate::submission_queue::SubmissionQueueError::NoActiveTurn)
        );
        let turn_id = TurnId::now();
        session.begin_turn(Message::user_text(turn_id.clone(), "initial"));
        assert!(
            session
                .claim_queued_submissions_for_llm(&turn_id, false)
                .is_empty()
        );
        session
            .insert_queued_submission_l1(&selected.id, selected.revision)
            .unwrap();
        assert!(
            session
                .reserve_injections_for_call(&turn_id, false)
                .is_empty()
        );
        assert_eq!(session.reserve_injections(&turn_id).len(), 1);
        session.end_turn();
        let restored = session.queued_submissions();
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].id, selected.id);
        assert_eq!(restored[0].text, selected.text);
        let restored_submission = session.pop_queued_submission().unwrap();
        assert!(matches!(
            restored_submission.invocation_env.get("effort"),
            Some(crate::value::Value::Str(value)) if value == "medium"
        ));
        assert!(restored[0].revision > selected.revision);
        assert!(session.list_pending_injections().is_empty());
        assert!(
            !session.transcript_since_open().iter().any(|entry| matches!(
                entry,
                crate::projection::message_window::TranscriptEntry::Message { message, .. }
                    if message.origin == crate::message::MessageOrigin::Interjection
            ))
        );
    }

    #[tokio::test]
    async fn deferred_form_answer_survives_replay_until_claimed() {
        let root = tempfile::tempdir().unwrap();
        let session = Session::open(root.path()).unwrap();
        let id = session.id().to_string();
        let answer = crate::form::DeferredFormAnswer {
            expected_head: None,
            operation: None,
            prompt_id: "prompt-1".into(),
            form: crate::form::CompositeForm {
                questions: vec![crate::form::FormQuestion {
                    id: "question".into(),
                    kind: crate::form::FormKind::Text {
                        prompt: "Where?".into(),
                        placeholder: None,
                        multiline: false,
                    },
                }],
            },
            submission: crate::form::FormSubmission::Submitted {
                answers: vec![crate::form::FormAnswer::TextEntered {
                    text: "the next turn".into(),
                }],
            },
        };
        assert!(
            session
                .deferred_form_inbox()
                .record(answer.clone())
                .await
                .unwrap()
        );
        session.flush_writer().await;
        drop(session);

        let reopened = Session::open_existing(root.path(), &id).unwrap();
        assert_eq!(reopened.deferred_form_inbox().pending_count(), 1);
        let turn_id = TurnId::now();
        reopened.begin_turn(Message::user_text(turn_id.clone(), "continue"));
        let claimed = reopened.claim_deferred_form_answers_for_llm(&turn_id);
        assert_eq!(claimed.len(), 1);
        assert!(claimed[0].text_concat().contains("Where?: the next turn"));
        assert!(
            reopened
                .claim_deferred_form_answers_for_llm(&turn_id)
                .is_empty()
        );
        reopened.flush_writer().await;
        drop(reopened);

        let replayed = Session::open_existing(root.path(), &id).unwrap();
        assert_eq!(replayed.deferred_form_inbox().pending_count(), 0);
        assert!(
            replayed
                .messages()
                .iter()
                .any(|message| message == &claimed[0])
        );
        replayed.shutdown().await;
    }

    #[test]
    fn queued_submission_mutations_reject_stale_revisions() {
        let session = Session::open_ephemeral();
        let queued = session
            .enqueue_submission(
                "before",
                Vec::new(),
                crate::InvocationEnv::default(),
                crate::message::MessageOrigin::User,
            )
            .unwrap();
        session
            .edit_queued_submission(&queued.id, queued.revision, "after")
            .unwrap();

        assert_eq!(
            session
                .delete_queued_submission(&queued.id, queued.revision)
                .unwrap_err(),
            crate::submission_queue::SubmissionQueueError::RevisionConflict
        );
        assert_eq!(session.queued_submissions()[0].text, "after");
    }

    #[test]
    fn intervening_promotes_submission_and_cancels_current_flow() {
        let session = Session::open_ephemeral();
        let cancel = session.flow_cancel_token();
        session
            .enqueue_submission(
                "later",
                Vec::new(),
                crate::InvocationEnv::default(),
                crate::message::MessageOrigin::User,
            )
            .unwrap();
        let urgent = session
            .enqueue_submission(
                "urgent",
                Vec::new(),
                crate::InvocationEnv::default(),
                crate::message::MessageOrigin::User,
            )
            .unwrap();

        session
            .intervene_queued_submission(&urgent.id, urgent.revision)
            .unwrap();

        assert!(cancel.is_cancelled());
        assert_eq!(session.pop_queued_submission().unwrap().text, "urgent");
        assert_eq!(session.pop_queued_submission().unwrap().text, "later");
    }
}
