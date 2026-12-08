//! Bounded original conversation reads from a fixed, integrity-checked journal observation.

use std::{
    collections::{HashMap, VecDeque},
    io::{self, Write},
    num::NonZeroUsize,
    path::PathBuf,
    sync::Arc,
};

use super::{inspection::BranchInspection, *};
mod diff;
mod fork;
mod large;
mod usage;
mod workflow;
use workflow::WorkflowCapture;

#[derive(Clone, Copy)]
pub(crate) enum TurnDetail {
    Usage,
    Workflow,
}
mod work_log;
use crate::{
    event::{AtmanUuid, FlowRunId},
    event_log::journal::{
        InspectionBudget, InspectionCapacityKind, InspectionProgress, InspectionStep,
        JournalInspectionReader, JournalPrefix, JournalReader, ReadStamp,
    },
    flow_store::{
        FlowFact, SessionInspection,
        conversation::ConversationPlan,
        inbox::InputContent,
        publication::ToolResultArtifact,
        source_capture::{ConversationCutoff, SourceCaptureControl},
    },
    message::{ImageData, ImageSource, Message, MessageOrigin, MessagePart, MessageRole},
    projection::flow::{AuthoredTurnInputs, FlowRecordId},
};
pub use diff::{
    ConversationDiffLine, ConversationDiffLineKind, ConversationDiffPage, ConversationDiffSource,
};
pub use fork::{InheritedLogCursor, InheritedLogPage, InheritedLogSource};
use usage::UsageCapture;
pub use usage::{WorkUsage, WorkUsageSource};
pub use work_log::{ConversationLogFile, ConversationLogSource};

/// Stable identity inside one original display record; `record.item` retains its native meaning.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConversationItemId {
    pub record: FlowRecordId,
    pub message: usize,
}

impl ConversationItemId {
    // Positions in the destination's immutable Fork publication use a reserved
    // fact coordinate at the Waiting activation, separate from journal rows.
    const IMPORTED_FACT: usize = u32::MAX as usize;

    pub fn imported(
        position: &crate::projection::flow::ImportedRecordPosition,
        message: usize,
    ) -> Self {
        Self {
            record: FlowRecordId {
                commit: position.receipt.sequence,
                fact: Self::IMPORTED_FACT,
                item: position.ordinal,
            },
            message,
        }
    }

    fn is_imported(self) -> bool {
        self.record.fact == Self::IMPORTED_FACT
    }
}

/// File integrity and owner acknowledgement are distinct evidence.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConversationEvidence {
    OwnerAcknowledged,
    DiskPrefix { trailing_bytes: u64 },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConversationBoundary {
    pub source: SourceSelection,
    pub observed_head: HistoryHead,
    pub evidence: ConversationEvidence,
}

#[derive(Clone, Debug)]
pub struct RecentConversationRequest {
    pub flow: FlowRef,
    pub expected: Option<SourceSelection>,
    pub expected_head: Option<HistoryHead>,
    pub before: Option<ConversationItemId>,
    pub limit: NonZeroUsize,
    pub include_work_logs: bool,
    pub inherited_logs_after: Option<InheritedLogCursor>,
}

impl RecentConversationRequest {
    pub(crate) fn validate(&self) -> io::Result<()> {
        if self.limit.get() > 32 {
            return Err(invalid("conversation page limit must be between 1 and 32"));
        }
        if self
            .expected
            .as_ref()
            .is_some_and(|source| source.flow != self.flow)
        {
            return Err(invalid("conversation selection belongs to another Flow"));
        }
        if self.before.is_some() && (self.expected.is_none() || self.expected_head.is_none()) {
            return Err(invalid(
                "conversation continuation requires its original full source and head",
            ));
        }
        if self.inherited_logs_after.as_ref().is_some_and(|after| {
            !self.include_work_logs
                || self.before.is_some()
                || after.activation.journal_id != self.flow.instance_id.0.0
                || after.activation.sequence == 0
                || after.offset == 0
        }) {
            return Err(invalid("invalid inherited log directory request"));
        }
        Ok(())
    }
}

/// Host-admitted limits. Raising them is an explicit admission, never an automatic retry.
#[derive(Clone, Copy, Debug)]
pub struct RecentConversationLimits {
    pub retained_positions: NonZeroUsize,
    pub markers: NonZeroUsize,
    pub head_changes: NonZeroUsize,
    pub selection_work: NonZeroUsize,
    pub source_record_bytes: NonZeroUsize,
    pub page_source_bytes: NonZeroUsize,
    pub inline_bytes: NonZeroUsize,
}

impl Default for RecentConversationLimits {
    fn default() -> Self {
        let nonzero = |value| NonZeroUsize::new(value).expect("nonzero constant");
        Self {
            retained_positions: nonzero(16_384),
            markers: nonzero(16_384),
            head_changes: nonzero(256),
            selection_work: nonzero(4_096),
            source_record_bytes: nonzero(4 * 1024 * 1024),
            page_source_bytes: nonzero(8 * 1024 * 1024),
            inline_bytes: nonzero(64 * 1024),
        }
    }
}

impl RecentConversationLimits {
    const MAX_INDEX_ENTRIES: usize = 65_536;
    const MAX_HEAD_CHANGES: usize = 1_024;
    const MAX_SELECTION_WORK: usize = 16_384;
    const MAX_PAGE_SOURCE_BYTES: usize = 16 * 1024 * 1024;
    const MAX_SOURCE_RECORD_BYTES: usize = 64 * 1024 * 1024;

    pub(crate) fn for_catalog() -> Self {
        Self {
            retained_positions: NonZeroUsize::new(Self::MAX_INDEX_ENTRIES).unwrap(),
            markers: NonZeroUsize::new(Self::MAX_INDEX_ENTRIES).unwrap(),
            head_changes: NonZeroUsize::new(Self::MAX_HEAD_CHANGES).unwrap(),
            selection_work: NonZeroUsize::new(Self::MAX_SELECTION_WORK).unwrap(),
            source_record_bytes: NonZeroUsize::new(Self::MAX_SOURCE_RECORD_BYTES).unwrap(),
            page_source_bytes: NonZeroUsize::new(Self::MAX_PAGE_SOURCE_BYTES).unwrap(),
            ..Self::default()
        }
    }

    fn validate(self) -> io::Result<()> {
        if self.retained_positions.get() > Self::MAX_INDEX_ENTRIES
            || self.markers.get() > Self::MAX_INDEX_ENTRIES
            || self.head_changes.get() > Self::MAX_HEAD_CHANGES
            || self.selection_work.get() > Self::MAX_SELECTION_WORK
            || self.source_record_bytes.get() > Self::MAX_SOURCE_RECORD_BYTES
            || self.page_source_bytes.get() > Self::MAX_PAGE_SOURCE_BYTES
            || self.inline_bytes.get() > 256 * 1024
        {
            return Err(invalid("conversation admission exceeds its hard capacity"));
        }
        Ok(())
    }

    fn admit(self, previous: Self) -> io::Result<()> {
        self.validate()?;
        if self.retained_positions < previous.retained_positions
            || self.markers < previous.markers
            || self.head_changes < previous.head_changes
            || self.selection_work < previous.selection_work
            || self.source_record_bytes < previous.source_record_bytes
            || self.page_source_bytes < previous.page_source_bytes
            || self.inline_bytes < previous.inline_bytes
        {
            return Err(invalid(
                "conversation capacity admission cannot reduce a retained allowance",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConversationCapacityKind {
    ReadersBusy,
    ScanBytes,
    SourceRecord,
    DecodeWork,
    RetainedIndex,
    BranchMetadata,
    SelectionWork,
    PageSourceBytes,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConversationCapacity {
    pub kind: ConversationCapacityKind,
    pub required_at_least: usize,
    pub allowed: usize,
    pub restart_required: bool,
}

impl std::fmt::Display for ConversationCapacity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "conversation {:?} requires at least {}, allowed {}",
            self.kind, self.required_at_least, self.allowed
        )
    }
}
impl std::error::Error for ConversationCapacity {}

pub enum ConversationPreparationStep {
    Loading(InspectionProgress),
    Capacity(ConversationCapacity),
    Ready(Box<PreparedConversationSource>),
}

pub struct RecentConversationPreparation {
    pending: Option<ColdPreparation>,
}

struct ColdPreparation {
    scanner: JournalInspectionReader<FlowFact>,
    stamp: Option<ReadStamp>,
    branches: BranchInspection,
    markers: ConversationMarkers,
    directory: PathBuf,
    request: RecentConversationRequest,
    limits: RecentConversationLimits,
    control: SourceCaptureControl,
    usage: Option<UsageCapture>,
    workflow: Option<WorkflowCapture>,
    fork: Option<fork::ForkHistory>,
    large: HashMap<u64, large::Record>,
}

#[derive(Clone, Copy)]
struct ConversationMarker {
    sequence: u64,
    shared: bool,
}

#[derive(Default)]
struct ConversationMarkers {
    activation: Option<u64>,
    inputs: Vec<ConversationMarker>,
    publications: Vec<ConversationMarker>,
    authored: AuthoredTurnInputs,
    cutoffs: Vec<(u64, usize, Uuid)>,
    completions: HashMap<u64, (atman_rt::TurnLease<AtmanUuid>, u64)>,
    diffs: VecDeque<ConversationDiffSource>,
    dropped_diffs: bool,
    work_logs: Option<work_log::WorkLogIndex>,
}

impl ConversationMarkers {
    fn admit(&mut self, facts: &[FlowFact], limit: usize) -> io::Result<()> {
        let inputs = usize::from(
            facts
                .iter()
                .any(|fact| matches!(fact, FlowFact::InputCommitted(_))),
        );
        let publications = usize::from(
            facts
                .iter()
                .any(|fact| matches!(fact, FlowFact::MessagePublished(_))),
        );
        let required = self
            .inputs
            .len()
            .saturating_add(self.publications.len())
            .saturating_add(inputs)
            .saturating_add(publications);
        if required > limit {
            return Err(io::Error::other(ConversationCapacity {
                kind: ConversationCapacityKind::BranchMetadata,
                required_at_least: required,
                allowed: limit,
                restart_required: true,
            }));
        }
        reserve_markers(&mut self.inputs, inputs, limit)?;
        reserve_markers(&mut self.publications, publications, limit)?;
        Ok(())
    }

    fn apply(
        &mut self,
        receipt: &CommitReceipt,
        facts: &[FlowFact],
        limit: usize,
    ) -> io::Result<()> {
        let sequence = receipt.sequence;
        let mut input = None;
        let mut publication = None;
        for (index, fact) in facts.iter().enumerate() {
            if let Some(logs) = &mut self.work_logs {
                logs.observe(receipt, index, fact)?;
            }
            let shared = !fact.shared_messages().is_empty();
            match fact {
                FlowFact::Activated(activation) => {
                    if shared {
                        self.activation = Some(sequence);
                    }
                    self.authored
                        .accept(activation.envelope().and_then(|value| {
                            value.request.is_editable_user_input().then_some(value.id)
                        }));
                }
                FlowFact::EnvelopeAccepted(value) => {
                    self.authored
                        .accept(value.request.is_editable_user_input().then_some(value.id));
                }
                FlowFact::InboxEdited(edit)
                    if matches!(&edit.change, crate::flow_store::inbox::InboxChange::Cancel) =>
                {
                    self.authored.cancel(edit.message);
                }
                FlowFact::InputCommitted(committed) => {
                    input = Some(input.unwrap_or(false) || shared);
                    if let Some(authored) = self.authored.commit(committed).filter(|_| shared) {
                        self.cutoffs.try_reserve(1).map_err(io::Error::other)?;
                        self.cutoffs.push((sequence, index, authored));
                    }
                }
                FlowFact::MessagePublished(_) => {
                    publication = Some(publication.unwrap_or(false) || shared)
                }
                FlowFact::TurnCompleted(completion)
                    if completion.outcome == atman_rt::TurnOutcome::Completed =>
                {
                    if self.completions.len() >= limit {
                        return Err(io::Error::other(ConversationCapacity {
                            kind: ConversationCapacityKind::BranchMetadata,
                            required_at_least: self.completions.len().saturating_add(1),
                            allowed: limit,
                            restart_required: true,
                        }));
                    }
                    self.completions.try_reserve(1).map_err(io::Error::other)?;
                    self.completions
                        .insert(completion.lease.epoch, (completion.lease.clone(), sequence));
                }
                FlowFact::ExecutionEvents(events) => {
                    diff::record_sources(
                        &mut self.diffs,
                        &mut self.dropped_diffs,
                        receipt,
                        index,
                        events,
                    );
                }
                _ => {}
            }
            let required = self.authored.len().saturating_add(self.cutoffs.len());
            if required > limit {
                return Err(io::Error::other(ConversationCapacity {
                    kind: ConversationCapacityKind::BranchMetadata,
                    required_at_least: required,
                    allowed: limit,
                    restart_required: true,
                }));
            }
        }
        if let Some(shared) = input {
            self.inputs.push(ConversationMarker { sequence, shared });
        }
        if let Some(shared) = publication {
            self.publications
                .push(ConversationMarker { sequence, shared });
        }
        Ok(())
    }

    fn cutoff(
        &self,
        receipt: &CommitReceipt,
        index: usize,
        fact: &FlowFact,
    ) -> Option<ConversationCutoff> {
        let FlowFact::InputCommitted(committed) = fact else {
            return None;
        };
        let found = self
            .cutoffs
            .binary_search_by_key(&(receipt.sequence, index), |(sequence, fact, _)| {
                (*sequence, *fact)
            })
            .ok()?;
        Some(ConversationCutoff::BeforeUserTurn {
            lease: committed.lease.clone(),
            input: self.cutoffs[found].2,
            receipt: receipt.clone(),
        })
    }

    fn retained_bytes(&self) -> usize {
        self.inputs
            .capacity()
            .saturating_add(self.publications.capacity())
            .saturating_mul(std::mem::size_of::<ConversationMarker>())
            .saturating_add(
                self.diffs
                    .capacity()
                    .saturating_mul(std::mem::size_of::<ConversationDiffSource>()),
            )
            .saturating_add(
                self.diffs
                    .iter()
                    .map(|diff| diff.title.capacity() + diff.receipt.digest.capacity())
                    .sum::<usize>(),
            )
            .saturating_add(self.cutoffs.capacity().saturating_mul(std::mem::size_of::<(
                u64,
                usize,
                Uuid,
            )>()))
            .saturating_add(self.authored.retained_bytes())
            .saturating_add(
                self.completions
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(
                        u64,
                        atman_rt::TurnLease<AtmanUuid>,
                        u64,
                    )>()),
            )
            .saturating_add(
                self.work_logs
                    .as_ref()
                    .map_or(0, |logs| logs.retained_bytes()),
            )
    }
}

impl SessionInspection {
    /// Begin a fixed-length read without opening execution, recovering a tail or replaying a model window.
    pub fn prepare_recent_conversation(
        &self,
        request: RecentConversationRequest,
        limits: RecentConversationLimits,
        control: SourceCaptureControl,
    ) -> io::Result<RecentConversationPreparation> {
        request.validate()?;
        limits.validate()?;
        if request.flow.session_id.0 != self.projection.descriptor.id {
            return Err(invalid("conversation source belongs to another Session"));
        }
        cancelled(&control)?;
        let branches = BranchInspection::new(&self.projection, &request.flow.instance_id)?;
        let directory = self
            .dir
            .join("flows")
            .join(request.flow.instance_id.to_string());
        let scanner = JournalInspectionReader::open(
            &directory.join("events.jsonl"),
            request.flow.instance_id.0.0,
        )?;
        let fork = self
            .inspect_flow_fork_import(&request.flow)?
            .map(fork::ForkHistory::new);
        Ok(RecentConversationPreparation {
            pending: Some(ColdPreparation {
                stamp: scanner.read_stamp().ok(),
                scanner,
                branches,
                markers: ConversationMarkers {
                    work_logs: (request.include_work_logs
                        && request.inherited_logs_after.is_none())
                    .then(|| {
                        work_log::WorkLogIndex::new(
                            request.flow.clone(),
                            directory.clone(),
                            request
                                .expected
                                .as_ref()
                                .map_or(u64::MAX, |source| source.cursor.sequence),
                            limits.retained_positions.get(),
                        )
                    }),
                    ..Default::default()
                },
                directory,
                request,
                limits,
                control,
                usage: None,
                workflow: None,
                fork,
                large: HashMap::new(),
            }),
        })
    }
}

impl RecentConversationPreparation {
    pub(crate) fn observe_turn_detail(
        &mut self,
        lease: atman_rt::TurnLease<AtmanUuid>,
        detail: TurnDetail,
    ) -> io::Result<()> {
        let pending = self
            .pending
            .as_mut()
            .ok_or_else(|| invalid("conversation preparation is retired"))?;
        let source = pending
            .request
            .expected
            .as_ref()
            .filter(|source| source.flow == lease.flow)
            .ok_or_else(|| invalid("turn detail requires an original Flow and cursor"))?;
        match detail {
            TurnDetail::Usage => {
                pending.usage = Some(UsageCapture::new(lease, source.cursor.sequence))
            }
            TurnDetail::Workflow => {
                pending.workflow = Some(WorkflowCapture::new(lease, source.cursor.sequence))
            }
        }
        Ok(())
    }

    /// Explicitly admit a larger allowance after a resumable capacity response.
    pub fn admit_limits(&mut self, limits: RecentConversationLimits) -> io::Result<()> {
        let pending = self
            .pending
            .as_mut()
            .ok_or_else(|| invalid("conversation preparation is retired"))?;
        limits.admit(pending.limits)?;
        pending.limits = limits;
        Ok(())
    }

    pub fn step(&mut self, budget: InspectionBudget) -> io::Result<ConversationPreparationStep> {
        self.step_inner(budget, false)
    }

    pub(crate) fn step_catalog(
        &mut self,
        budget: InspectionBudget,
    ) -> io::Result<ConversationPreparationStep> {
        self.step_inner(budget, cfg!(any(unix, windows)))
    }

    fn step_inner(
        &mut self,
        mut budget: InspectionBudget,
        project_large: bool,
    ) -> io::Result<ConversationPreparationStep> {
        let pending = self
            .pending
            .as_mut()
            .ok_or_else(|| invalid("conversation preparation is retired"))?;
        if let Err(error) = cancelled(&pending.control) {
            self.pending.take();
            return Err(error);
        }
        let limits = pending.limits;
        if project_large {
            budget.max_record_bytes = NonZeroUsize::new(large::MAX_FRAME_BYTES).unwrap();
            budget.work_bytes = budget.work_bytes.min(limits.source_record_bytes);
        } else {
            budget.max_record_bytes = budget.max_record_bytes.min(limits.source_record_bytes);
        }
        let mut apply = |receipt: &CommitReceipt, facts: &[FlowFact], prefix: JournalPrefix<'_>| {
            cancelled(&pending.control)?;
            pending.markers.admit(facts, limits.markers.get())?;
            let changes = facts
                .iter()
                .filter(|fact| matches!(fact, FlowFact::HistoryHeadChanged(_)))
                .count();
            let required = pending.branches.change_count().saturating_add(changes);
            if required > limits.head_changes.get() {
                return Err(io::Error::other(ConversationCapacity {
                    kind: ConversationCapacityKind::BranchMetadata,
                    required_at_least: required,
                    allowed: limits.head_changes.get(),
                    restart_required: true,
                }));
            }
            pending.branches.apply(receipt, facts, &prefix)?;
            if let Some(workflow) = &mut pending.workflow {
                workflow.observe(receipt.sequence, facts);
            }
            if let Some(usage) = pending.usage.as_mut() {
                usage.observe(receipt.sequence, facts);
            }
            pending.markers.apply(receipt, facts, limits.markers.get())
        };
        let result = pending.scanner.step_with_prefix_retained(
            budget,
            limits.retained_positions,
            |receipt, facts, prefix| apply(&receipt, &facts, prefix),
        );
        #[cfg(any(unix, windows))]
        let result = match result {
            Ok(InspectionStep::Capacity(capacity))
                if project_large
                    && capacity.kind == InspectionCapacityKind::DecodeWork
                    && capacity.required_bytes > limits.source_record_bytes.get() =>
            {
                pending
                    .scanner
                    .project_complete_frame(
                        limits.retained_positions,
                        |bytes, input| large::Record::project(bytes, input, &pending.control),
                        |receipt, mut record, prefix| {
                            apply(receipt, &record.facts, prefix)?;
                            record.facts = super::super::images::resolve_owned(
                                &pending.directory,
                                record.facts,
                            )?;
                            pending.large.insert(receipt.sequence, record);
                            Ok(())
                        },
                    )
                    .and_then(|step| {
                        step.ok_or_else(|| large::unsupported(capacity.required_bytes))
                    })
            }
            result => result,
        };
        match result {
            Err(error) => {
                self.pending.take();
                if let Some(capacity) = error
                    .get_ref()
                    .and_then(|cause| cause.downcast_ref::<ConversationCapacity>())
                {
                    Ok(ConversationPreparationStep::Capacity(capacity.clone()))
                } else {
                    Err(error)
                }
            }
            Ok(InspectionStep::Loading(progress)) => {
                Ok(ConversationPreparationStep::Loading(progress))
            }
            Ok(InspectionStep::Capacity(capacity)) => Ok(ConversationPreparationStep::Capacity(
                ConversationCapacity {
                    kind: match capacity.kind {
                        InspectionCapacityKind::RecordBytes => {
                            ConversationCapacityKind::SourceRecord
                        }
                        InspectionCapacityKind::DecodeWork => ConversationCapacityKind::DecodeWork,
                    },
                    required_at_least: capacity.required_bytes,
                    allowed: capacity.allowed_bytes,
                    restart_required: false,
                },
            )),
            Ok(InspectionStep::RetentionCapacity(capacity)) => Ok(
                ConversationPreparationStep::Capacity(ConversationCapacity {
                    kind: ConversationCapacityKind::RetainedIndex,
                    required_at_least: capacity.required_entries,
                    allowed: capacity.allowed_entries,
                    restart_required: false,
                }),
            ),
            Ok(InspectionStep::Done(_)) => {
                let pending = self.pending.take().expect("active preparation");
                cancelled(&pending.control)?;
                let captured_bytes = pending.scanner.progress().captured_bytes;
                // A read of the newest head can continue over later appends. A fixed cutoff cannot.
                let extendable =
                    pending.request.expected.is_none() && pending.request.expected_head.is_none();
                let (reader, history, extension) = if extendable {
                    let (inspection, reader) = pending.scanner.snapshot()?;
                    let history = pending.branches.snapshot(inspection)?;
                    let extension = Extension {
                        scanner: pending.scanner,
                        branches: pending.branches,
                        request: pending.request.clone(),
                    };
                    (reader, history, Some(extension))
                } else {
                    let (inspection, reader) = pending.scanner.finish()?;
                    (reader, pending.branches.finish(inspection)?, None)
                };
                if pending
                    .request
                    .expected_head
                    .as_ref()
                    .is_some_and(|head| head != &history.head)
                {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "conversation history head changed",
                    ));
                }
                let source = pending.request.expected.unwrap_or_else(|| SourceSelection {
                    flow: pending.request.flow,
                    branch: history.head.branch,
                    cursor: history.observed.clone(),
                });
                reader.validate_receipt(&source.cursor)?;
                history.branch(source.branch)?;
                if !history.contains(source.branch, source.cursor.sequence)? {
                    return Err(invalid(
                        "conversation cutoff is outside the selected branch",
                    ));
                }
                let spans = history.ancestry_through(source.branch, source.cursor.sequence)?;
                Ok(ConversationPreparationStep::Ready(Box::new(
                    PreparedConversationSource {
                        identity: Arc::new(()),
                        boundary: ConversationBoundary {
                            source,
                            observed_head: history.head.clone(),
                            evidence: ConversationEvidence::DiskPrefix {
                                trailing_bytes: history.trailing_bytes,
                            },
                        },
                        reader,
                        markers: pending.markers,
                        history,
                        spans,
                        directory: pending.directory,
                        stamp: pending.stamp,
                        captured_bytes,
                        message_text: None,
                        limits: pending.limits,
                        control: pending.control,
                        usage: pending.usage,
                        workflow: pending.workflow,
                        fork: pending.fork,
                        large: pending.large,
                        extension,
                    },
                )))
            }
        }
    }
}

/// The scan of a newest-head read, kept so a later read can apply only the appended batches.
struct Extension {
    scanner: JournalInspectionReader<FlowFact>,
    branches: BranchInspection,
    request: RecentConversationRequest,
}

/// Retains the original reader, validated branch selection and one bounded display-text projection.
pub struct PreparedConversationSource {
    extension: Option<Extension>,
    usage: Option<UsageCapture>,
    workflow: Option<WorkflowCapture>,
    identity: Arc<()>,
    boundary: ConversationBoundary,
    reader: JournalReader,
    markers: ConversationMarkers,
    history: ConversationHistory,
    spans: Vec<ConversationSpan>,
    directory: PathBuf,
    stamp: Option<ReadStamp>,
    captured_bytes: u64,
    message_text: Option<(
        ConversationItemId,
        crate::message::display_text::DisplayText,
    )>,
    limits: RecentConversationLimits,
    control: SourceCaptureControl,
    fork: Option<fork::ForkHistory>,
    large: HashMap<u64, large::Record>,
}

#[derive(Clone, Debug)]
pub enum ConversationItemBody {
    Inline(Message),
    Deferred {
        required_at_least: usize,
        allowed: usize,
    },
}

#[derive(Clone, Debug)]
pub struct ConversationItem {
    pub id: ConversationItemId,
    pub body: ConversationItemBody,
    pub work: Option<ConversationWorkMember>,
    pub user_turn: Option<ConversationCutoff>,
    pub completed_turn: Option<ConversationCutoff>,
    pub imported_from: Option<crate::projection::flow::ConversationRecordSource>,
    pub tool_artifacts: Vec<ToolResultArtifact>,
}

/// Original turn membership for a journal record in the selected conversation.
#[derive(Clone, Debug)]
pub struct ConversationWorkMember {
    pub lease: atman_rt::TurnLease<AtmanUuid>,
    pub role: ConversationWorkRole,
    pub publication: Option<Uuid>,
    pub publication_run: Option<FlowRunId>,
}

#[derive(Clone, Copy, Debug)]
pub enum ConversationWorkRole {
    Invocation,
    Work,
    FinalAnswer,
}

impl ConversationWorkMember {
    pub(in crate::flow_store) fn from_fact(fact: &FlowFact) -> Option<Self> {
        match fact {
            FlowFact::InputCommitted(input) => Some(Self {
                lease: input.lease.clone(),
                role: if matches!(&input.content, InputContent::InvocationInput { .. }) {
                    ConversationWorkRole::Invocation
                } else {
                    ConversationWorkRole::Work
                },
                publication: None,
                publication_run: None,
            }),
            FlowFact::MessagePublished(value) if value.context_run.is_none() => Some(Self {
                lease: value.lease.clone(),
                role: if value.message.role == MessageRole::Assistant
                    && value.message.origin == MessageOrigin::FinalAnswer
                {
                    ConversationWorkRole::FinalAnswer
                } else {
                    ConversationWorkRole::Work
                },
                publication: Some(value.id),
                publication_run: Some(value.run.clone()),
            }),
            _ => None,
        }
    }
}

pub struct RecentConversationPage {
    pub boundary: ConversationBoundary,
    pub items: Vec<ConversationItem>,
    pub before: Option<ConversationItemId>,
    pub has_earlier: bool,
    pub source_bytes: usize,
    pub inspected_metadata: usize,
    pub work_diffs: Vec<ConversationDiffSource>,
    pub work_diffs_truncated: bool,
    pub work_logs: Vec<ConversationLogSource>,
    pub work_logs_truncated: bool,
    pub inherited_logs: Option<InheritedLogPage>,
}

pub enum ConversationPageStep {
    Loading,
    Capacity(ConversationCapacity),
    Ready(Box<RecentConversationPage>),
}

pub struct ConversationPagePreparation {
    identity: Arc<()>,
    source: ConversationBoundary,
    receipts: Vec<CommitReceipt>,
    next: usize,
    request: RecentConversationRequest,
    has_earlier_batches: bool,
    inspected_metadata: usize,
    before_checked: bool,
    selected: Vec<ConversationItem>,
    inline_bytes: usize,
    source_bytes: usize,
    regular_source_bytes: usize,
    control: SourceCaptureControl,
    finished: bool,
    extra_item: bool,
}

fn missing_record() -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        "part is not in the selected conversation record",
    )
}

impl PreparedConversationSource {
    pub fn boundary(&self) -> &ConversationBoundary {
        &self.boundary
    }

    pub(crate) fn set_observation(&mut self, control: SourceCaptureControl) {
        self.control = control;
    }

    pub(crate) fn matches_page(&self, request: &RecentConversationRequest) -> bool {
        let boundary = &self.boundary;
        request.flow == boundary.source.flow
            && request.expected.as_ref().map_or_else(
                || {
                    boundary.source.branch == self.history.head.branch
                        && boundary.source.cursor == self.history.observed
                },
                |expected| expected == &boundary.source,
            )
            && request
                .expected_head
                .as_ref()
                .is_none_or(|head| *head == boundary.observed_head)
            && (!request.include_work_logs
                || request.inherited_logs_after.is_some()
                || self.has_work_log_index())
    }

    pub(crate) fn storage_is_current(&self) -> bool {
        self.fork.as_ref().is_none_or(fork::ForkHistory::is_current)
            && self.stamp.as_ref().is_some_and(|stamp| {
                stamp.length() == self.captured_bytes
                    && ReadStamp::open(&self.directory.join("events.jsonl"))
                        .is_ok_and(|current| current == *stamp)
            })
    }

    /// The fixed captured ancestry remains a valid read if the journal only grew during the read.
    /// Cache reuse still requires an exact stamp so the next request observes any new head.
    pub(crate) fn storage_extends_capture(&self) -> bool {
        self.fork.as_ref().is_none_or(fork::ForkHistory::is_current)
            && self.stamp.as_ref().is_some_and(|stamp| {
                ReadStamp::open(&self.directory.join("events.jsonl"))
                    .is_ok_and(|current| current.continues_from(stamp))
            })
    }

    /// A newest-head observation whose journal only grew can apply the appended batches
    /// instead of reading the whole journal again.
    pub(crate) fn can_extend(&self) -> bool {
        self.extension.is_some() && self.storage_extends_capture()
    }

    /// Turn this observation back into a preparation positioned after its last verified batch.
    /// Finishing it yields the same source a complete read would, for the cost of the new bytes.
    pub(crate) fn begin_extension(
        mut self,
        control: SourceCaptureControl,
    ) -> io::Result<RecentConversationPreparation> {
        let Extension {
            mut scanner,
            branches,
            request,
        } = self
            .extension
            .take()
            .ok_or_else(|| invalid("conversation source cannot extend"))?;
        scanner.extend()?;
        Ok(RecentConversationPreparation {
            pending: Some(ColdPreparation {
                stamp: scanner.read_stamp().ok(),
                scanner,
                branches,
                markers: self.markers,
                directory: self.directory,
                request,
                limits: self.limits,
                control,
                usage: self.usage,
                workflow: self.workflow,
                fork: self.fork,
                large: self.large,
            }),
        })
    }

    pub(crate) fn read_artifact_record(
        &mut self,
        item: ConversationItemId,
        part: u32,
        id: &str,
    ) -> io::Result<Result<ToolResultArtifact, ConversationCapacity>> {
        if item.is_imported() {
            let artifact = self
                .inherited()
                .ok_or_else(missing_record)?
                .artifact(item, part, id)?;
            return Ok(Ok(artifact));
        }
        if item.message != 0 || item.record.item != 0 {
            return Err(missing_record());
        }
        let decoded;
        let facts = if let Some(record) = self.large.get(&item.record.commit) {
            self.validate_visible_record(item.record.commit)?;
            record.facts.as_slice()
        } else {
            match self.read_visible_batch(item.record.commit)? {
                Ok(facts) => decoded = facts,
                Err(capacity) => return Ok(Err(capacity)),
            }
            decoded.as_slice()
        };
        let Some(FlowFact::MessagePublished(publication)) = facts.get(item.record.fact) else {
            return Err(missing_record());
        };
        if publication.context_run.is_some() || publication.lease.flow != self.boundary.source.flow
        {
            return Err(missing_record());
        }
        let artifact = publication
            .tool_artifacts
            .iter()
            .find(|artifact| artifact.part == part && artifact.output.id == id)
            .filter(|artifact| artifact.matches_message(&publication.message));
        Ok(Ok(artifact.cloned().ok_or_else(missing_record)?))
    }

    pub(crate) fn project_message<T>(
        &mut self,
        item: ConversationItemId,
        project: impl FnOnce(&Message) -> io::Result<T>,
    ) -> io::Result<Result<T, ConversationCapacity>> {
        if item.is_imported() {
            let message = self.inherited().ok_or_else(missing_record)?.message(item)?;
            return project(message).map(Ok);
        }
        if item.record.item != 0 {
            return Err(missing_record());
        }
        let facts = match self.read_visible_batch(item.record.commit)? {
            Ok(facts) => facts,
            Err(capacity) => return Ok(Err(capacity)),
        };
        // Use the same visible message set and ordinals as the original page.
        let message = facts
            .get(item.record.fact)
            .and_then(|fact| fact.shared_messages().get(item.message))
            .ok_or_else(missing_record)?;
        project(message).map(Ok)
    }

    pub(crate) fn project_message_text<T>(
        &mut self,
        item: ConversationItemId,
        project: impl FnOnce(&crate::message::display_text::DisplayText) -> io::Result<T>,
    ) -> io::Result<Result<T, ConversationCapacity>> {
        if let Some(record) = self.large.get(&item.record.commit) {
            if item.record.item != 0 {
                return Err(missing_record());
            }
            self.validate_visible_record(item.record.commit)?;
            let message = record
                .facts
                .get(item.record.fact)
                .and_then(|fact| fact.shared_messages().get(item.message))
                .ok_or_else(missing_record)?;
            return project(&record.text(message)).map(Ok);
        }
        if !matches!(&self.message_text, Some((current, _)) if *current == item) {
            // Retire the previous projection before decoding another record.
            self.message_text = None;
            let text = match self.project_message(item, |message| {
                Ok(crate::message::display_text::DisplayText::capture(message))
            })? {
                Ok(text) => text,
                Err(capacity) => return Ok(Err(capacity)),
            };
            self.message_text = Some((item, text));
        }
        let (_, text) = self
            .message_text
            .as_ref()
            .expect("selected text was installed");
        project(text).map(Ok)
    }

    pub(crate) fn read_image_record(
        &mut self,
        item: ConversationItemId,
        part: u32,
    ) -> io::Result<Result<ImageSource, ConversationCapacity>> {
        if item.is_imported() {
            let image =
                self.inherited()
                    .ok_or_else(missing_record)?
                    .image(&self.directory, item, part)?;
            return Ok(Ok(image));
        }
        if item.record.item != 0 {
            return Err(missing_record());
        }
        let decoded;
        let facts = if let Some(record) = self.large.get(&item.record.commit) {
            self.validate_visible_record(item.record.commit)?;
            record.facts.as_slice()
        } else {
            let batch = match self.read_visible_batch(item.record.commit)? {
                Ok(facts) => facts,
                Err(capacity) => return Ok(Err(capacity)),
            };
            decoded = super::super::images::resolve_owned(&self.directory, batch)?;
            decoded.as_slice()
        };
        let message = facts
            .get(item.record.fact)
            .and_then(|fact| fact.shared_messages().get(item.message))
            .filter(|message| message.role != MessageRole::System)
            .ok_or_else(missing_record)?;
        let Some(MessagePart::Image { source }) = message.parts.get(part as usize) else {
            return Err(missing_record());
        };
        Ok(Ok(source.clone()))
    }

    fn validate_visible_record(&self, sequence: u64) -> io::Result<()> {
        if sequence == 0
            || sequence > self.boundary.source.cursor.sequence
            || !self.visible(sequence)
        {
            return Err(missing_record());
        }
        Ok(())
    }

    fn read_visible_batch(
        &mut self,
        sequence: u64,
    ) -> io::Result<Result<Vec<FlowFact>, ConversationCapacity>> {
        self.validate_visible_record(sequence)?;
        let receipt = self.reader.receipt_at(sequence)?;
        let bytes = self.reader.encoded_batch_bytes(&receipt)?;
        let allowed = self.limits.source_record_bytes.get();
        if bytes > allowed {
            return Ok(Err(ConversationCapacity {
                kind: ConversationCapacityKind::SourceRecord,
                required_at_least: bytes,
                allowed,
                restart_required: false,
            }));
        }
        let batch = self.reader.read_batch::<FlowFact>(&receipt)?;
        FlowFact::validate_batch(&batch.facts)?;
        Ok(Ok(batch.facts))
    }

    pub(crate) fn artifact_store(&self) -> crate::tools::tool_output::OutputStore {
        crate::tools::tool_output::OutputStore::at(self.directory.clone())
    }

    /// Raise page allowances only after a new explicit host admission.
    pub fn admit_limits(&mut self, limits: RecentConversationLimits) -> io::Result<()> {
        limits.admit(self.limits)?;
        self.limits = limits;
        Ok(())
    }

    /// Retained allocation charge for a host observation cache; no execution owner is retained.
    pub fn retained_metadata_bytes(&self) -> usize {
        self.reader
            .retained_index_bytes()
            .saturating_add(
                self.extension
                    .as_ref()
                    .map_or(0, |extension| extension.scanner.retained_index_bytes()),
            )
            .saturating_add(self.markers.retained_bytes())
            .saturating_add(
                self.spans
                    .capacity()
                    .saturating_mul(std::mem::size_of::<ConversationSpan>()),
            )
            .saturating_add(history_bytes(&self.history))
            .saturating_add(
                self.fork
                    .as_ref()
                    .map_or(0, fork::ForkHistory::retained_bytes),
            )
            .saturating_add(self.large.values().map(large::Record::retained_bytes).sum())
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        self.retained_metadata_bytes().saturating_add(
            self.message_text
                .as_ref()
                .map_or(0, |(_, text)| text.retained_bytes()),
        )
    }

    pub(crate) fn staged_display_bytes(&self) -> usize {
        self.large.values().map(large::Record::staged_bytes).sum()
    }

    pub(crate) fn discard_message_text(&mut self) {
        self.message_text = None;
    }

    fn inherited(&self) -> Option<&fork::ForkHistory> {
        self.fork.as_ref().filter(|fork| {
            let receipt = fork.receipt();
            self.visible(receipt.sequence)
                && self
                    .reader
                    .receipt_at(receipt.sequence)
                    .is_ok_and(|actual| actual == *receipt)
        })
    }

    pub fn start_page(
        &self,
        request: RecentConversationRequest,
        control: SourceCaptureControl,
    ) -> io::Result<Result<ConversationPagePreparation, ConversationCapacity>> {
        request.validate()?;
        cancelled(&self.control)?;
        cancelled(&control)?;
        if request.flow != self.boundary.source.flow
            || request
                .expected
                .as_ref()
                .is_some_and(|source| source != &self.boundary.source)
            || request
                .expected_head
                .as_ref()
                .is_some_and(|head| head != &self.boundary.observed_head)
        {
            return Err(invalid(
                "conversation page does not belong to this retained source",
            ));
        }
        let fork_before = request.before.filter(|before| before.is_imported());
        if let Some(before) = fork_before {
            self.inherited()
                .ok_or_else(missing_record)?
                .message(before)?;
        } else if let Some(before) = request.before {
            if before.record.item != 0
                || before.record.commit == 0
                || before.record.commit > self.boundary.source.cursor.sequence
                || !self.visible(before.record.commit)
            {
                return Err(invalid(
                    "conversation continuation is outside this selected source",
                ));
            }
            let shared = self.markers.activation == Some(before.record.commit)
                || [&self.markers.inputs, &self.markers.publications]
                    .into_iter()
                    .any(|markers| {
                        markers
                            .binary_search_by_key(&before.record.commit, |marker| marker.sequence)
                            .ok()
                            .is_some_and(|index| markers[index].shared)
                    });
            if !shared {
                return Err(invalid(
                    "conversation continuation is not a shared conversation record",
                ));
            }
        }
        let (receipts, inspected_metadata, has_earlier_batches) = if fork_before.is_some()
            || request.inherited_logs_after.is_some()
        {
            (Vec::new(), 0, false)
        } else {
            let maximum = NonZeroUsize::new(request.limit.get() + 2).expect("nonzero page limit");
            let through = request
                .before
                .map_or(self.boundary.source.cursor.sequence, |before| {
                    before.record.commit
                });
            let inputs = &self.markers.inputs[..self
                .markers
                .inputs
                .partition_point(|marker| marker.sequence <= through)];
            let publications = &self.markers.publications[..self
                .markers
                .publications
                .partition_point(|marker| marker.sequence <= through)];
            let selection = match ConversationPlan::select_recent(
                self.markers.activation,
                inputs.iter().map(|marker| (marker.sequence, marker.shared)),
                publications
                    .iter()
                    .map(|marker| (marker.sequence, marker.shared)),
                |sequence| {
                    self.visible(sequence)
                        && request
                            .before
                            .is_none_or(|before| sequence <= before.record.commit)
                },
                maximum,
                self.limits.selection_work,
            ) {
                Ok(selection) => selection,
                Err(capacity) => {
                    return Ok(Err(ConversationCapacity {
                        kind: ConversationCapacityKind::SelectionWork,
                        required_at_least: capacity.required_at_least,
                        allowed: capacity.allowed,
                        restart_required: false,
                    }));
                }
            };
            let inspected_metadata = selection.inspected_metadata;
            let has_earlier_batches = selection.has_earlier_batches;
            let plan =
                selection.resolve(|sequence| self.reader.receipt_at(sequence).map(Into::into))?;
            let receipts = plan
                .positions()
                .into_iter()
                .map(|position| position.require_durable().cloned())
                .collect::<io::Result<Vec<_>>>()?;
            (receipts, inspected_metadata, has_earlier_batches)
        };
        let next = receipts.len();
        Ok(Ok(ConversationPagePreparation {
            identity: self.identity.clone(),
            source: self.boundary.clone(),
            receipts,
            next,
            before_checked: request.before.is_none() || fork_before.is_some(),
            request,
            has_earlier_batches,
            inspected_metadata,
            selected: Vec::new(),
            inline_bytes: 0,
            source_bytes: 0,
            regular_source_bytes: 0,
            control,
            finished: false,
            extra_item: false,
        }))
    }

    fn visible(&self, sequence: u64) -> bool {
        self.spans
            .get(
                self.spans
                    .partition_point(|span| span.last_sequence < sequence),
            )
            .is_some_and(|span| span.first_sequence <= sequence)
    }
}

impl ConversationPagePreparation {
    fn take_body(
        message: &Message,
        maximum: usize,
        inline_bytes: &mut usize,
    ) -> io::Result<Option<ConversationItemBody>> {
        let already_used = *inline_bytes;
        let body = bounded_message(message, maximum, inline_bytes)?;
        // A message that does not fit the remainder gets its own fresh page budget.
        // On an empty budget, keep its stable deferred row so the cursor can advance.
        Ok(
            (already_used == 0 || !matches!(body, ConversationItemBody::Deferred { .. }))
                .then_some(body),
        )
    }

    /// Decode at most one admitted original batch per worker invocation.
    pub fn step(
        &mut self,
        source: &mut PreparedConversationSource,
        budget: InspectionBudget,
    ) -> io::Result<ConversationPageStep> {
        if self.finished {
            return Err(invalid("conversation page preparation is retired"));
        }
        let result = self.step_active(source, budget);
        if result.is_err() {
            self.finished = true;
            self.selected.clear();
        }
        result
    }

    fn step_active(
        &mut self,
        source: &mut PreparedConversationSource,
        budget: InspectionBudget,
    ) -> io::Result<ConversationPageStep> {
        cancelled(&self.control)?;
        cancelled(&source.control)?;
        if !Arc::ptr_eq(&self.identity, &source.identity) {
            return Err(invalid("conversation page source changed"));
        }
        if self.next == 0 || self.extra_item {
            return self.finish(source);
        }
        let receipt = &self.receipts[self.next - 1];
        let bytes = source.reader.encoded_batch_bytes(receipt)?;
        let projected = source.large.get(&receipt.sequence);
        let record_limit = source
            .limits
            .source_record_bytes
            .get()
            .min(budget.max_record_bytes.get());
        let page_limit = source.limits.page_source_bytes.get();
        let isolated = bytes > RecentConversationLimits::MAX_PAGE_SOURCE_BYTES
            && page_limit == RecentConversationLimits::MAX_PAGE_SOURCE_BYTES;
        if isolated && !self.selected.is_empty() && self.before_checked {
            return self.finish(source);
        }
        let capacity = if projected.is_none() && bytes > record_limit {
            Some((ConversationCapacityKind::SourceRecord, bytes, record_limit))
        } else if projected.is_none() && bytes.saturating_mul(2) > budget.work_bytes.get() {
            Some((
                ConversationCapacityKind::DecodeWork,
                bytes.saturating_mul(2),
                budget.work_bytes.get(),
            ))
        } else if !isolated && self.regular_source_bytes.saturating_add(bytes) > page_limit {
            if !self.selected.is_empty() && self.before_checked {
                return self.finish(source);
            }
            Some((
                ConversationCapacityKind::PageSourceBytes,
                self.regular_source_bytes.saturating_add(bytes),
                page_limit,
            ))
        } else {
            None
        };
        if let Some((kind, required_at_least, allowed)) = capacity {
            return Ok(ConversationPageStep::Capacity(ConversationCapacity {
                kind,
                required_at_least,
                allowed,
                restart_required: false,
            }));
        }
        let decoded;
        let facts = if let Some(record) = projected {
            record.facts.as_slice()
        } else {
            let batch = source.reader.read_batch::<FlowFact>(receipt)?;
            FlowFact::validate_batch(&batch.facts)?;
            decoded = super::super::images::resolve_owned(&source.directory, batch.facts)?;
            decoded.as_slice()
        };
        cancelled(&self.control)?;
        cancelled(&source.control)?;
        self.source_bytes += bytes;
        if !isolated {
            self.regular_source_bytes += bytes;
        }
        'records: for (fact_index, fact) in facts.iter().enumerate().rev() {
            let messages = fact.shared_messages();
            let end = if let Some(before) = self.request.before.filter(|before| {
                before.record.commit == receipt.sequence && before.record.fact == fact_index
            }) {
                if before.message >= messages.len() {
                    return Err(invalid(
                        "conversation continuation message is absent from its original record",
                    ));
                }
                self.before_checked = true;
                before.message
            } else if self.request.before.is_some_and(|before| {
                before.record.commit == receipt.sequence && fact_index > before.record.fact
            }) {
                continue;
            } else {
                messages.len()
            };
            for (message_index, message) in messages[..end].iter().enumerate().rev() {
                if self.selected.len() == self.request.limit.get() {
                    self.extra_item = true;
                    break 'records;
                }
                let id = ConversationItemId {
                    record: FlowRecordId {
                        commit: receipt.sequence,
                        fact: fact_index,
                        item: 0,
                    },
                    message: message_index,
                };
                let required = projected.map_or(0, |record| record.body_bytes(message));
                let allowed = source.limits.inline_bytes.get();
                let body = if required > 0 {
                    (self.inline_bytes == 0).then_some(ConversationItemBody::Deferred {
                        required_at_least: required,
                        allowed,
                    })
                } else {
                    Self::take_body(message, allowed, &mut self.inline_bytes)?
                };
                let Some(body) = body else {
                    self.extra_item = true;
                    break 'records;
                };
                let user_turn = (message.role == MessageRole::User)
                    .then(|| source.markers.cutoff(receipt, fact_index, fact))
                    .flatten();
                let completed_turn = match &user_turn {
                    Some(ConversationCutoff::BeforeUserTurn { lease, .. }) => source
                        .markers
                        .completions
                        .get(&lease.epoch)
                        .filter(|(completed, sequence)| {
                            completed == lease
                                && *sequence > receipt.sequence
                                && source.visible(*sequence)
                        })
                        .map(|(_, sequence)| {
                            source.reader.receipt_at(*sequence).map(|receipt| {
                                ConversationCutoff::AfterCompletedTurn {
                                    lease: lease.clone(),
                                    receipt,
                                }
                            })
                        })
                        .transpose()?,
                    _ => None,
                };
                self.selected.push(ConversationItem {
                    id,
                    body,
                    work: ConversationWorkMember::from_fact(fact),
                    user_turn,
                    completed_turn,
                    imported_from: None,
                    tool_artifacts: match fact {
                        FlowFact::MessagePublished(publication)
                            if publication.lease.flow == source.boundary.source.flow
                                && publication.context_run.is_none() =>
                        {
                            publication
                                .tool_artifacts
                                .iter()
                                .filter(|artifact| artifact.matches_message(message))
                                .cloned()
                                .collect()
                        }
                        _ => Vec::new(),
                    },
                });
            }
        }
        if self
            .request
            .before
            .is_some_and(|before| before.record.commit == receipt.sequence)
            && !self.before_checked
        {
            return Err(invalid(
                "conversation continuation fact is absent from its original record",
            ));
        }
        self.next -= 1;
        // An oversized record with display items gets its own page. If it only validated
        // the exact continuation, allow the older records to use the regular page allowance.
        if self.next == 0 || self.extra_item || (isolated && !self.selected.is_empty()) {
            self.finish(source)
        } else {
            Ok(ConversationPageStep::Loading)
        }
    }

    fn finish(&mut self, source: &PreparedConversationSource) -> io::Result<ConversationPageStep> {
        if !self.before_checked {
            return Err(invalid("conversation continuation was not validated"));
        }
        self.finished = true;
        let mut has_earlier = self.extra_item || self.next > 0 || self.has_earlier_batches;
        let log_only = self.request.inherited_logs_after.is_some();
        if !log_only
            && !has_earlier
            && let Some(fork) = source.inherited()
        {
            has_earlier = fork.add_earlier(self, source.limits.inline_bytes.get())?;
        }
        self.selected.truncate(self.request.limit.get());
        self.selected.reverse();
        let before = has_earlier
            .then(|| self.selected.first().map(|item| item.id))
            .flatten();
        let (work_diffs, work_diffs_truncated) = source.work_diffs(&self.selected);
        let (work_logs, work_logs_truncated) =
            source.work_logs(&self.selected, &self.control.read_control());
        let inherited_logs = match (self.request.include_work_logs, source.inherited()) {
            (true, Some(fork)) => fork.log_index(self.request.inherited_logs_after.as_ref())?,
            (_, _) if log_only => return Err(missing_record()),
            _ => None,
        };
        cancelled(&self.control)?;
        Ok(ConversationPageStep::Ready(Box::new(
            RecentConversationPage {
                boundary: self.source.clone(),
                items: std::mem::take(&mut self.selected),
                before,
                has_earlier,
                source_bytes: self.source_bytes,
                inspected_metadata: self.inspected_metadata,
                work_diffs,
                work_diffs_truncated,
                work_logs,
                work_logs_truncated,
                inherited_logs,
            },
        )))
    }
}

fn bounded_message(
    message: &Message,
    maximum: usize,
    inline_bytes: &mut usize,
) -> io::Result<ConversationItemBody> {
    let allowed = maximum.saturating_sub(*inline_bytes);
    // Image bytes are admitted with the original record and fetched by part identity.
    let image_bytes = message
        .parts
        .iter()
        .fold(0_usize, |total, part| match part {
            MessagePart::Image {
                source:
                    ImageSource {
                        data: ImageData::Base64 { data },
                        ..
                    },
            } => total.saturating_add(data.len()),
            _ => total,
        });
    let mut counter = LimitedCounter {
        bytes: 0,
        maximum: allowed.saturating_add(image_bytes),
    };
    let encoded = serde_json::to_writer(&mut counter, message);
    let projected_bytes = counter.bytes.saturating_sub(image_bytes);
    match encoded {
        Ok(()) => {
            *inline_bytes += projected_bytes;
            Ok(ConversationItemBody::Inline(message.clone()))
        }
        Err(_) if counter.bytes > counter.maximum => Ok(ConversationItemBody::Deferred {
            required_at_least: projected_bytes,
            allowed,
        }),
        Err(error) => Err(io::Error::other(error)),
    }
}

struct LimitedCounter {
    bytes: usize,
    maximum: usize,
}
impl Write for LimitedCounter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.bytes = self.bytes.saturating_add(bytes.len());
        if self.bytes > self.maximum {
            Err(io::Error::other("conversation inline body capacity"))
        } else {
            Ok(bytes.len())
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn cancelled(control: &SourceCaptureControl) -> io::Result<()> {
    if control.is_cancelled() {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "conversation observation cancelled",
        ))
    } else {
        Ok(())
    }
}

fn history_bytes(history: &ConversationHistory) -> usize {
    let receipt = |receipt: &CommitReceipt| receipt.digest.capacity();
    let parent = |parent: &SourceSelection| receipt(&parent.cursor);
    let branches = history
        .branches
        .capacity()
        .saturating_mul(std::mem::size_of::<ConversationBranch>())
        .saturating_add(
            history
                .branches
                .iter()
                .map(|branch| receipt(&branch.created) + branch.parent.as_ref().map_or(0, parent))
                .sum::<usize>(),
        );
    let changes = history
        .changes
        .capacity()
        .saturating_mul(std::mem::size_of::<CommittedHistoryHeadChange>())
        .saturating_add(
            history
                .changes
                .iter()
                .map(|change| {
                    receipt(&change.receipt)
                        + match &change.change.selection {
                            HistorySelection::Create { parent: source, .. } => parent(source),
                            HistorySelection::Restore { .. } => 0,
                        }
                })
                .sum::<usize>(),
        );
    branches
        .saturating_add(changes)
        .saturating_add(receipt(&history.observed))
}

fn reserve_markers(
    markers: &mut Vec<ConversationMarker>,
    additional: usize,
    maximum: usize,
) -> io::Result<()> {
    let required = markers.len().saturating_add(additional);
    if required > markers.capacity() {
        let target = required
            .max(markers.capacity().saturating_mul(2))
            .min(maximum);
        markers
            .try_reserve_exact(target - markers.len())
            .map_err(io::Error::other)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
