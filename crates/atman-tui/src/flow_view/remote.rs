//! Install remote previews and the records that replace them in the native document.

use std::{collections::HashMap, io, sync::Arc, time::Instant};

use atman_proto::{
    composer::FlowComposerResponse,
    conversation::{
        ConversationArtifactLocator, ConversationBefore, ConversationBody, ConversationItem,
        ConversationItemId, ConversationMessageLocator, ConversationPage, ConversationPart,
        ConversationRole, ConversationUsageLocator,
    },
    flows::FlowCursor,
    live::{FlowDraftId, FlowDraftPartBody, FlowDraftSnapshot},
    overview::FlowOverviewResponse,
    responses::InputTurn,
};
use atman_runtime::{
    flow_store::{
        branches::HistoryHead,
        position::{FlowPosition, TransientPosition},
    },
    user_input::{QuoteSnapshot, UserInputPresentation},
    workflow::NodeStatus,
};
use uuid::Uuid;

use super::{FlowDocument, FlowViewModel, OutputMutation};
use crate::{
    app::{Disclosure, NoteLevel, OutputItem, OutputRevision, ToolCallStatus, ToolCallView},
    control::{ControlTicket, ViewAddress},
    instance_view::{
        RemoteApprovals, RemoteConversation, RemoteGoal, RemoteQuestionView, RemoteWorkflow,
    },
    window::output_panel::remote::{Source as ToolOutputSource, Target as ToolOutputTarget},
};

mod inherited;
mod terminal;
mod work;

#[derive(Default)]
pub(crate) struct RemoteDocument {
    pub(crate) address: Option<ViewAddress>,
    pub(crate) head: Option<HistoryHead>,
    tail: Option<ConversationItemId>,
    before: Option<ConversationBefore>,
    earlier: Option<(ControlTicket, ConversationBefore)>,
    inherited: Option<inherited::Directory>,
    cursor: Option<FlowCursor>,
    pub(super) position: Option<FlowPosition>,
    source: Option<atman_proto::history::HistorySource>,
    user_turns: HashMap<u64, atman_proto::history::ConversationCutoff>,
    turn_workflows: HashMap<u64, ConversationUsageLocator>,
    pub(crate) mcp_counts: Option<(usize, usize)>,
    pub(crate) composer: Option<Arc<FlowComposerResponse>>,
    pub(crate) question_models: Option<(
        String,
        Arc<atman_proto::questions::QuestionModelOptionsResponse>,
    )>,
    pub(crate) goal: Option<Arc<RemoteGoal>>,
    pub(crate) overview: Option<Arc<FlowOverviewResponse>>,
    pub(crate) inbox: Option<Arc<atman_proto::inbox::ReadFlowInboxResponse>>,
    pub(crate) approvals: Option<Arc<RemoteApprovals>>,
    pub(crate) turn_active: bool,
    /// Typed header state observed from the host; `None` before the first conversation capture.
    pub(crate) header_state: Option<crate::status::HeaderState>,
    pub(crate) disconnected: Option<String>,
    drafts: Option<Arc<FlowDraftSnapshot>>,
    question_drafts: Option<Arc<atman_proto::questions::QuestionDraftSnapshot>>,
    previews: Vec<PreviewKey>,
    work_anchor: Option<(InputTurn, usize)>,
    workflow: Option<(Arc<RemoteWorkflow>, usize)>,
    workflow_count: usize,
    calls: HashMap<String, usize>,
    tool_outputs: HashMap<String, ToolOutputTarget>,
    terminal_rows: HashMap<Uuid, u64>,
    terminals: Option<Arc<crate::remote_terminal::RemoteTerminals>>,
}

impl RemoteDocument {
    pub(super) fn durable_source(&self) -> Option<&atman_proto::history::HistorySource> {
        self.source.as_ref()
    }

    pub(super) fn has_drafts(&self) -> bool {
        !self.previews.is_empty()
    }
}

#[derive(PartialEq, Eq)]
struct PreviewKey {
    lease: InputTurn,
    run: Uuid,
    part: FlowDraftId,
}

impl FlowViewModel {
    pub(crate) fn read_earlier(&mut self, control: &crate::ControlSender) -> bool {
        if control.binding().map(|binding| &binding.flow) != self.remote.address.as_ref() {
            return false;
        }
        let inherited = self.read_inherited_logs(control);
        let Some(before) = self
            .remote
            .before
            .clone()
            .filter(|_| self.remote.earlier.is_none())
        else {
            return inherited;
        };
        match control.send_tracked(crate::TuiControl::ReadEarlierConversation(before.clone())) {
            Ok(Some(ticket)) => {
                self.remote.earlier = Some((ticket, before));
                true
            }
            _ => inherited,
        }
    }

    pub(crate) fn install_earlier(
        &mut self,
        ticket: Option<&ControlTicket>,
        result: Result<ConversationPage, String>,
    ) -> Result<bool, String> {
        let Some((pending, boundary)) = &self.remote.earlier else {
            return Ok(false);
        };
        if Some(pending) != ticket || self.remote.before.as_ref() != Some(boundary) {
            return Ok(false);
        }
        let (_, boundary) = self
            .remote
            .earlier
            .take()
            .expect("validated history request");
        let page = result?;
        let same_branch = page.flow == boundary.source.flow
            && page.head == boundary.head
            && page.source.branch == boundary.source.branch;
        let ordered = |item: ConversationItemId| (item.commit, item.fact, item.item, item.message);
        if !same_branch
            || page
                .items
                .iter()
                .any(|item| ordered(item.id) >= ordered(boundary.item))
            || page.before.as_ref().is_some_and(|before| {
                before.source != page.source
                    || before.head != page.head
                    || page
                        .items
                        .first()
                        .is_none_or(|first| before.item != first.id)
            })
        {
            return Err("Host returned a different conversation page".into());
        }
        self.remote.before = page.before.clone();
        let start = self.document.len();
        let mut work = work::rows(&page).into_iter().peekable();
        for item in &page.items {
            self.install_work_before(&mut work, item.id);
            self.attach_tool_results(item, Some((&page.source, &page.head)));
            let anchor = self.document.len();
            for (_, output) in items(item) {
                self.register_calls(&output);
                self.document.push(output);
            }
            self.register_user_turn(&page, item, anchor);
        }
        work.for_each(|row| self.install_work(row));
        let added = self.document.len() - start;
        if added == 0 {
            return Ok(false);
        }
        self.document.move_tail_to_front(start);
        for index in self.remote.calls.values_mut() {
            *index = if *index < start {
                *index + added
            } else {
                *index - start
            };
        }
        if let Some((_, index)) = &mut self.remote.work_anchor {
            *index += added;
        }
        if let Some((_, index)) = &mut self.remote.workflow {
            *index += added;
        }
        self.updated_workflows
            .iter_mut()
            .for_each(|index| *index += added);
        Ok(true)
    }

    pub(crate) fn remote_fork_boundary(
        &self,
        index: usize,
    ) -> Option<atman_proto::history::ForkSourceReviewRequest> {
        let source = self.remote.source.as_ref()?;
        let head = self.remote.head.as_ref()?;
        let id = self.document.revisions().get(index)?.id;
        Some(atman_proto::history::ForkSourceReviewRequest {
            observed: source.clone(),
            expected_head: atman_proto::history::HistoryHead {
                branch: *head.branch.as_uuid(),
                version: head.version.get(),
            },
            cutoff: Some(self.remote.user_turns.get(&id)?.clone()),
        })
    }

    pub(crate) fn sync_remote(
        &mut self,
        remote: &RemoteConversation,
        drafts: Option<Arc<FlowDraftSnapshot>>,
    ) -> io::Result<bool> {
        self.updated_workflows.clear();
        let head = remote.head();
        self.remote.turn_active = remote.turn_active && remote.disconnected.is_none();
        self.remote.disconnected = remote.disconnected.clone();
        self.remote.header_state = Some(if remote.disconnected.is_some() {
            crate::status::HeaderState::Disconnected
        } else {
            crate::status::HeaderState::from_instance(&remote.state, remote.pauses)
        });
        self.remote.goal = Some(remote.goal.clone());
        if self.remote.head.as_ref() != Some(&head) || remote.overview.is_some() {
            self.remote.overview = remote.overview.clone();
        }
        self.remote.composer = remote
            .context
            .as_ref()
            .filter(|_| remote.disconnected.is_none())
            .and_then(|resources| resources.composer.clone());
        if let Some(resources) = &remote.context {
            self.remote.mcp_counts = resources.mcp_counts;
        }
        let current = &self.remote;
        let start = if current.head.as_ref() == Some(&head) {
            match current.tail {
                Some(tail) => remote
                    .page
                    .items
                    .iter()
                    .position(|item| item.id == tail)
                    .map(|index| index + 1),
                None => Some(0),
            }
        } else {
            None
        };
        let fresh = &remote.page.items[start.unwrap_or_default()..];
        let cursor = &remote.page.source.cursor;
        let drafts = drafts.filter(|drafts| {
            remote.disconnected.is_none()
                && drafts.flow == remote.page.flow
                && drafts.head == remote.page.head
                && drafts.after.journal_id == cursor.journal_id
                && (drafts.after.sequence != cursor.sequence || drafts.after == *cursor)
        });
        let same_worker = start.is_some()
            && current
                .drafts
                .as_ref()
                .zip(drafts.as_ref())
                .is_some_and(|(old, new)| {
                    old.host_generation == new.host_generation
                        && old.worker_incarnation == new.worker_incarnation
                });
        if same_worker
            && current.has_drafts()
            && drafts.as_ref().is_some_and(|drafts| {
                // Wait for the receipts and draft handoffs before replacing an on-screen draft.
                drafts.after.sequence > cursor.sequence
                    || fresh.iter().any(|item| {
                        item.id.commit > drafts.after.sequence
                            && matches!(
                                &item.body,
                                ConversationBody::Message {
                                    role: ConversationRole::Assistant,
                                    ..
                                }
                            )
                    })
            })
        {
            return Ok(false);
        }
        self.remote.cursor = Some(cursor.clone());
        self.remote.position = Some(FlowPosition::Durable(
            atman_runtime::event_log::journal::CommitReceipt {
                journal_id: cursor.journal_id,
                sequence: cursor.sequence,
                digest: cursor.digest.clone(),
            },
        ));
        self.remote.source = Some(remote.page.source.clone());
        let mut work = work::rows(&remote.page)
            .into_iter()
            .filter(|row| start.is_none() || row.changed_since(&self.remote.tool_outputs))
            .collect::<Vec<_>>()
            .into_iter()
            .peekable();
        let current = &self.remote;
        let drafts = drafts.filter(|drafts| covers(cursor, &drafts.after));
        if start.is_some()
            && fresh.is_empty()
            && work.peek().is_none()
            && same_snapshot(&current.drafts, &drafts)
        {
            return Ok(false);
        }
        let previews = drafts.as_deref().map(previews).unwrap_or_default();
        let preview_start = self.document.len() - current.previews.len();
        if same_worker
            && fresh.is_empty()
            && work.peek().is_none()
            && current
                .previews
                .iter()
                .eq(previews.iter().map(|(key, _)| key))
        {
            self.remote.drafts = drafts;
            let mut changed = false;
            for (offset, (_, output)) in previews.into_iter().enumerate() {
                changed |= update_preview(&mut self.document, preview_start + offset, output);
            }
            return Ok(changed);
        }

        // A retained page boundary preserves the committed prefix and its item IDs.
        let mut previous = Vec::new();
        if start.is_none() {
            self.replace(Vec::new());
            self.remote.before = remote.page.before.clone();
            self.remote.earlier = None;
            self.remote.previews.clear();
            self.remote.work_anchor = None;
            self.remote.workflow = None;
            self.remote.workflow_count = 0;
            self.remote.calls.clear();
            self.remote.tool_outputs.clear();
            self.remote.inherited = None;
            self.remote.user_turns.clear();
            self.remote.turn_workflows.clear();
            self.remote.terminal_rows.clear();
            self.install_first_inherited_logs(&remote.page);
        } else {
            let tail = self.document.take_tail(preview_start);
            previous = std::mem::take(&mut self.remote.previews)
                .into_iter()
                .zip(tail)
                .map(Some)
                .collect();
        }
        for item in fresh {
            self.install_work_before(&mut work, item.id);
            self.attach_tool_results(item, Some((&remote.page.source, &remote.page.head)));
            let anchor = self.document.len();
            for (ordinals, output) in items(item) {
                let prior = drafts
                    .as_deref()
                    .filter(|_| same_worker)
                    .and_then(|drafts| {
                        if ordinals.is_empty() {
                            return None;
                        }
                        let work = item.work.as_ref()?;
                        let publication = work.publication?;
                        let handoff = drafts.handoffs.iter().find(|handoff| {
                            handoff.item == item.id
                                && handoff.lease == work.lease
                                && handoff.publication == publication
                                && handoff.receipt.sequence == item.id.commit
                                && covers(cursor, &handoff.receipt)
                        })?;
                        take_preview(&mut previous, |key, old| {
                            key.lease == handoff.lease
                                && key.run == handoff.run
                                && handoff.parts.iter().any(|part| {
                                    part.live == key.part && part.published_parts == ordinals
                                })
                                && same_publication(old, &output)
                        })
                    });
                self.register_calls(&output);
                append(&mut self.document, output, prior);
            }
            self.register_user_turn(&remote.page, item, anchor);
            if let Some(work) = &item.work
                && self
                    .remote
                    .work_anchor
                    .as_ref()
                    .is_none_or(|(lease, _)| lease != &work.lease)
            {
                let anchor = if matches!(
                    &item.body,
                    ConversationBody::Message {
                        role: ConversationRole::User,
                        ..
                    }
                ) {
                    self.document.len()
                } else {
                    anchor
                };
                self.remote.work_anchor = Some((work.lease.clone(), anchor));
            }
        }
        work.for_each(|row| self.install_work(row));
        self.remote.head = Some(head);
        for (key, output) in previews {
            let prior = if same_worker {
                take_preview(&mut previous, |old, _| *old == key)
            } else {
                None
            };
            append(&mut self.document, output, prior);
            self.remote.previews.push(key);
        }
        crate::render_work::discard(previous);
        self.remote.drafts = drafts;
        self.remote.tail = remote.page.items.last().map(|item| item.id);
        Ok(true)
    }

    pub(crate) fn sync_remote_question(
        &mut self,
        address: ViewAddress,
        view: &RemoteQuestionView,
    ) -> io::Result<bool> {
        let position = FlowPosition::Transient {
            transient: TransientPosition {
                host_generation: view.position.host_generation,
                flow_id: view.position.flow_id,
                sequence: view.position.sequence,
                digest: view.position.digest.clone(),
            },
        };
        let previous = self.remote.position.as_ref();
        if previous.is_some_and(|previous| {
            !previous.same_history(&position) || previous.sequence() > position.sequence()
        }) {
            return Err(io::Error::other(
                "remote question observation changed source",
            ));
        }
        self.remote.address = Some(address);
        let disconnect_changed = self.remote.disconnected != view.disconnected;
        self.remote.disconnected = view.disconnected.clone();
        self.remote.turn_active = view.running && view.disconnected.is_none();
        if !disconnect_changed
            && previous == Some(&position)
            && self.remote.question_drafts.as_ref().map(Arc::as_ptr)
                == view.drafts.as_ref().map(Arc::as_ptr)
        {
            return Ok(false);
        }
        let sequence = previous.map_or(0, FlowPosition::sequence);
        let tail = self
            .document
            .take_tail(self.document.len() - self.remote.previews.len());
        let mut old = std::mem::take(&mut self.remote.previews)
            .into_iter()
            .zip(tail)
            .map(Some)
            .collect::<Vec<_>>();
        let drafts = view.drafts.as_ref().filter(|drafts| {
            drafts.after.host_generation == view.position.host_generation
                && drafts.after.flow_id == view.position.flow_id
                && (drafts.after == view.position || drafts.after.sequence < view.position.sequence)
        });
        for batch in view
            .batches
            .iter()
            .filter(|batch| batch.receipt.sequence > sequence)
        {
            for item in &batch.items {
                self.attach_tool_results(item, None);
                for (ordinals, output) in items(item) {
                    let prior = drafts.and_then(|drafts| {
                        let work = item.work.as_ref()?;
                        let publication = work.publication?;
                        let handoff = drafts.handoffs.iter().find(|handoff| {
                            handoff.item == item.id
                                && handoff.receipt == batch.receipt
                                && handoff.lease == work.lease
                                && handoff.publication == publication
                        })?;
                        take_preview(&mut old, |key, previous| {
                            key.lease == handoff.lease
                                && key.run == handoff.run
                                && handoff.parts.iter().any(|part| {
                                    part.live == key.part && part.published_parts == ordinals
                                })
                                && same_publication(previous, &output)
                        })
                    });
                    self.register_calls(&output);
                    append(&mut self.document, output, prior);
                }
            }
        }
        if let Some(drafts) = drafts
            && let Some(active) = &drafts.active
        {
            for (key, output) in call_previews(
                active,
                &active.flow,
                drafts.calls.iter().chain(drafts.final_answer.iter()),
            ) {
                let prior = take_preview(&mut old, |previous, _| *previous == key);
                append(&mut self.document, output, prior);
                self.remote.previews.push(key);
            }
        }
        self.remote.question_drafts = view.drafts.clone();
        self.remote.position = Some(position);
        crate::render_work::discard(old);
        Ok(true)
    }

    pub(crate) fn sync_remote_workflow(
        &mut self,
        remote: &RemoteConversation,
        workflow: Option<Arc<RemoteWorkflow>>,
    ) -> bool {
        let Some(workflow) = workflow.filter(|workflow| {
            remote.disconnected.is_none()
                && workflow.locator.source.flow == remote.page.flow
                && workflow.locator.head == remote.page.head
                && self.remote.head.as_ref() == Some(&remote.head())
                && self
                    .remote
                    .cursor
                    .as_ref()
                    .is_some_and(|cursor| covers(cursor, &workflow.locator.source.cursor))
        }) else {
            return false;
        };
        let Some((lease, anchor)) = &self.remote.work_anchor else {
            return false;
        };
        if lease != &workflow.locator.lease || workflow.graph.root.is_empty() {
            return false;
        }
        let finished = workflow.graph.root.iter().all(|node| {
            matches!(
                node.status,
                NodeStatus::Ok | NodeStatus::Err | NodeStatus::Cancelled
            )
        });
        let cancelled = workflow
            .graph
            .root
            .iter()
            .any(|node| node.status == NodeStatus::Cancelled);
        if let Some((previous, index)) = &mut self.remote.workflow
            && previous.locator.lease == workflow.locator.lease
        {
            if Arc::ptr_eq(previous, &workflow) || previous.graph == workflow.graph {
                return false;
            }
            let changed = self
                .document
                .mutate(*index, OutputMutation::Semantic, |item| {
                    let OutputItem::WorkflowPanel {
                        graph,
                        started_at,
                        ended_at,
                        cancelled: state,
                        ..
                    } = item
                    else {
                        return false;
                    };
                    *graph = workflow.graph.clone();
                    *ended_at = finished.then_some(*started_at);
                    *state = cancelled;
                    true
                });
            *previous = workflow;
            if changed {
                self.updated_workflows.push(*index);
            }
            return changed;
        }
        let index = *anchor;
        self.insert_remote_workflow(index, &workflow, finished, cancelled);
        self.remote.workflow = Some((workflow, index));
        true
    }

    fn insert_remote_workflow(
        &mut self,
        index: usize,
        workflow: &RemoteWorkflow,
        finished: bool,
        cancelled: bool,
    ) {
        let started_at = Instant::now();
        self.remote.workflow_count += 1;
        self.document.insert(
            index,
            OutputItem::WorkflowPanel {
                turn_index: self.remote.workflow_count,
                graph: workflow.graph.clone(),
                presentation: Default::default(),
                expanded_nodes: Default::default(),
                panel_expanded: false,
                started_at,
                ended_at: finished.then_some(started_at),
                cancelled,
            },
        );
        for call in self
            .remote
            .calls
            .values_mut()
            .filter(|call| **call >= index)
        {
            *call += 1;
        }
        for previous in &mut self.updated_workflows {
            if *previous >= index {
                *previous += 1;
            }
        }
        self.updated_workflows.push(index);
    }

    pub(crate) fn remote_workflow_at(
        &self,
        index: usize,
    ) -> Option<(u64, ConversationUsageLocator)> {
        let id = self.document.revisions().get(index)?.id;
        Some((id, self.remote.turn_workflows.get(&id)?.clone()))
    }

    pub(crate) fn owns_remote_workflow(&self, row: u64, source: &ConversationUsageLocator) -> bool {
        self.remote.turn_workflows.get(&row) == Some(source)
            && self.remote.head.as_ref().is_some_and(|head| {
                *head.branch.as_uuid() == source.head.branch
                    && head.version.get() == source.head.version
            })
    }

    pub(crate) fn install_historical_workflow(
        &mut self,
        row: u64,
        workflow: Arc<RemoteWorkflow>,
    ) -> Result<(usize, bool), String> {
        let source = &workflow.locator;
        let index = self
            .document
            .revisions()
            .iter()
            .position(|revision| revision.id == row);
        let Some(index) = index.filter(|_| self.owns_remote_workflow(row, source)) else {
            return Err("The Workflow's source is no longer displayed".into());
        };
        if let Some(existing) = self.document.values.iter().position(|item| {
            matches!(item.as_ref(), OutputItem::WorkflowPanel { graph, .. } if graph.turn_id == workflow.graph.turn_id)
        }) {
            return Ok((existing, false));
        }
        let index = index + 1;
        let active = self
            .remote
            .work_anchor
            .as_ref()
            .is_some_and(|(lease, _)| *lease == source.lease)
            && self.remote.turn_active;
        let cancelled = workflow
            .graph
            .root
            .iter()
            .any(|node| node.status == NodeStatus::Cancelled);
        self.insert_remote_workflow(index, &workflow, !active, cancelled);
        if let Some((_, current)) = &mut self.remote.workflow
            && *current >= index
        {
            *current += 1;
        }
        if let Some((lease, anchor)) = &mut self.remote.work_anchor {
            if *lease == source.lease {
                self.remote.workflow = Some((workflow, index));
            } else if *anchor >= index {
                *anchor += 1;
            }
        }
        Ok((index, true))
    }

    fn register_calls(&mut self, output: &OutputItem) {
        if let OutputItem::ToolDispatch { calls } = output {
            for call in calls {
                self.remote
                    .calls
                    .insert(call.id.clone(), self.document.len());
            }
        }
    }

    fn register_user_turn(
        &mut self,
        page: &ConversationPage,
        item: &ConversationItem,
        anchor: usize,
    ) {
        if let Some(cutoff) = &item.user_turn
            && matches!(self.document.get(anchor), Some(OutputItem::UserTurn { .. }))
            && let Some(revision) = self.document.revisions().get(anchor)
        {
            self.remote.user_turns.insert(revision.id, cutoff.clone());
            if let Some(work) = &item.work
                && item.id.item == 0
                && item.imported_from.is_none()
            {
                self.remote.turn_workflows.insert(
                    revision.id,
                    ConversationUsageLocator {
                        source: page.source.clone(),
                        head: page.head.clone(),
                        item: item.id,
                        lease: work.lease.clone(),
                    },
                );
            }
        }
    }

    pub(crate) fn remote_tool_output(&self, index: usize, key: &str) -> Option<ToolOutputTarget> {
        let OutputItem::ToolDispatch { calls } = self.document.get(index)? else {
            return None;
        };
        if !calls.iter().any(|call| call.id == key) {
            return None;
        }
        self.remote.tool_outputs.get(key).cloned()
    }

    fn attach_tool_results(
        &mut self,
        item: &ConversationItem,
        scope: Option<(
            &atman_proto::history::HistorySource,
            &atman_proto::history::HistoryHead,
        )>,
    ) {
        let ConversationBody::Message {
            role: ConversationRole::Tool,
            parts,
            ..
        } = &item.body
        else {
            return;
        };
        for (index, part) in parts.iter().enumerate() {
            let ConversationPart::ToolResult {
                failed,
                soft_failed,
                call_key,
                preview,
                preview_truncated,
                artifact,
                recorded_bytes,
                ..
            } = part
            else {
                continue;
            };
            // A result that reports its own failure turns the row red like a tool error does.
            let failed = &(*failed || *soft_failed);
            let target = scope.and_then(|(source, head)| {
                let part = item.source_parts.as_ref()?.get(index)?.as_ref().copied()?;
                if let Some(artifact) = artifact
                    && let Ok(part) = u32::try_from(part)
                {
                    Some(ToolOutputTarget {
                        source: ToolOutputSource::Artifact(ConversationArtifactLocator {
                            source: source.clone(),
                            head: head.clone(),
                            item: item.id,
                            part,
                            id: artifact.id.clone(),
                        }),
                        bytes: Some(artifact.bytes),
                        failed: *failed,
                    })
                } else if let Some(bytes) = recorded_bytes {
                    Some(ToolOutputTarget {
                        source: ToolOutputSource::Recorded {
                            locator: ConversationMessageLocator {
                                source: source.clone(),
                                head: head.clone(),
                                item: item.id,
                            },
                            part,
                        },
                        bytes: Some(*bytes),
                        failed: *failed,
                    })
                } else {
                    None
                }
            });
            let detail = (preview.is_some() || target.is_some()).then(|| {
                let preview = preview.as_deref().unwrap_or_default();
                let text = if *preview_truncated {
                    format!("{preview}\n…")
                } else {
                    preview.to_owned()
                };
                let item = if target.is_some() {
                    OutputItem::FsDetail {
                        view: crate::app::FsDetail::Raw {
                            tool: "Tool output".into(),
                            path: None,
                            content: text,
                            is_error: *failed,
                        },
                        expanded: false,
                    }
                } else {
                    OutputItem::SystemNote {
                        text,
                        level: if *failed {
                            NoteLevel::Error
                        } else {
                            NoteLevel::Info
                        },
                    }
                };
                Arc::new(item)
            });
            let attached = call_key
                .as_ref()
                .and_then(|key| {
                    let index = *self.remote.calls.get(key)?;
                    let mut detail = detail.clone();
                    Some(
                        self.document
                            .mutate(index, OutputMutation::Semantic, |item| {
                                crate::history::finish_restored_call_shared(
                                    std::slice::from_mut(item),
                                    key,
                                    *failed,
                                    &mut detail,
                                )
                            }),
                    )
                })
                .unwrap_or(false);
            if let Some(target) = target {
                let key = if attached {
                    call_key.clone().expect("linked tool result")
                } else {
                    let key = format!(
                        "tool-output:{}:{}:{}:{}:{index}",
                        item.id.commit, item.id.fact, item.id.item, item.id.message,
                    );
                    let mut call = tool(key.clone(), "Tool output".into(), Some(""));
                    call.status = if *failed {
                        ToolCallStatus::Error
                    } else {
                        ToolCallStatus::Ok
                    };
                    call.detail = detail;
                    self.push(OutputItem::ToolDispatch { calls: vec![call] });
                    key
                };
                self.remote.tool_outputs.insert(key, target);
            } else if !attached && let Some(detail) = detail {
                self.push(Arc::unwrap_or_clone(detail));
            }
        }
    }
}

fn covers(cursor: &FlowCursor, receipt: &FlowCursor) -> bool {
    cursor.journal_id == receipt.journal_id
        && (cursor.sequence > receipt.sequence || cursor == receipt)
}

fn same_snapshot(
    previous: &Option<Arc<FlowDraftSnapshot>>,
    next: &Option<Arc<FlowDraftSnapshot>>,
) -> bool {
    match (previous, next) {
        (Some(previous), Some(next)) => Arc::ptr_eq(previous, next),
        (None, None) => true,
        _ => false,
    }
}

fn previews(snapshot: &FlowDraftSnapshot) -> Vec<(PreviewKey, OutputItem)> {
    let Some(active) = &snapshot.active else {
        return Vec::new();
    };
    call_previews(
        active,
        &snapshot.flow,
        snapshot.calls.iter().chain(snapshot.final_answer.iter()),
    )
}

fn call_previews<'a>(
    active: &InputTurn,
    flow: &atman_proto::flows::FlowAddress,
    calls: impl Iterator<Item = &'a atman_proto::live::FlowDraftCall>,
) -> Vec<(PreviewKey, OutputItem)> {
    let mut previews = Vec::new();
    for call in calls {
        if &call.lease != active || &call.lease.flow != flow {
            continue;
        }
        let mut parts = call.parts.iter().enumerate().peekable();
        while let Some((index, part)) = parts.next() {
            if part.id.call != call.id || part.id.attempt != call.attempt {
                continue;
            }
            let output = match &part.body {
                FlowDraftPartBody::Text { value } | FlowDraftPartBody::FinalAnswer { value } => {
                    OutputItem::AssistantMd {
                        md: value.text.clone(),
                        streaming: true,
                        retried: false,
                    }
                }
                FlowDraftPartBody::Thinking { value } => OutputItem::Thinking {
                    text: value.text.clone(),
                    done: index + 1 < call.parts.len(),
                    disclosure: Disclosure::Summary,
                    retried: false,
                },
                FlowDraftPartBody::Tool { .. } => {
                    let Some(first) = live_tool(part) else {
                        continue;
                    };
                    let mut calls = vec![first];
                    while let Some((_, next)) = parts.peek()
                        && next.id.call == call.id
                        && next.id.attempt == call.attempt
                        && let Some(view) = live_tool(next)
                    {
                        parts.next();
                        calls.push(view);
                    }
                    OutputItem::ToolDispatch { calls }
                }
            };
            previews.push((
                PreviewKey {
                    lease: call.lease.clone(),
                    run: call.run,
                    part: part.id.clone(),
                },
                output,
            ));
        }
    }
    previews
}

fn live_tool(part: &atman_proto::live::FlowDraftPart) -> Option<ToolCallView> {
    let FlowDraftPartBody::Tool {
        index,
        name,
        approval_key,
        action_label,
        ..
    } = &part.body
    else {
        return None;
    };
    if name.text == atman_runtime::tools::final_answer::FINAL_ANSWER_TOOL {
        return None;
    }
    let id = approval_key
        .clone()
        .unwrap_or_else(|| format!("draft:{}:{index}", part.id.call));
    let mut view = tool(id, name.text.clone(), action_label.as_deref());
    view.status = ToolCallStatus::Running;
    view.draft_index = Some(*index);
    Some(view)
}

fn tool(id: String, name: String, intent: Option<&str>) -> ToolCallView {
    ToolCallView {
        id,
        intent: intent.unwrap_or(&name).into(),
        tool: name,
        input: serde_json::Value::Null,
        status: ToolCallStatus::Recorded,
        disclosure: Disclosure::Summary,
        detail: None,
        draft_index: None,
        draft_preview: Default::default(),
        applied_edit: None,
        started_at: Instant::now(),
        ended_at: None,
    }
}

type DetachedPreview = (PreviewKey, (Arc<OutputItem>, OutputRevision));

fn take_preview(
    previous: &mut [Option<DetachedPreview>],
    matches: impl Fn(&PreviewKey, &OutputItem) -> bool,
) -> Option<(Arc<OutputItem>, OutputRevision)> {
    previous.iter_mut().find_map(|slot| {
        if slot
            .as_ref()
            .is_some_and(|(key, (old, _))| matches(key, old))
        {
            slot.take().map(|(_, row)| row)
        } else {
            None
        }
    })
}

fn same_publication(old: &OutputItem, current: &OutputItem) -> bool {
    match (old, current) {
        (OutputItem::AssistantMd { md: old, .. }, OutputItem::AssistantMd { md: next, .. })
        | (OutputItem::Thinking { text: old, .. }, OutputItem::Thinking { text: next, .. }) => {
            old == next
        }
        (OutputItem::ToolDispatch { calls: old }, OutputItem::ToolDispatch { calls: next }) => old
            .iter()
            .map(|call| (&call.id, &call.tool))
            .eq(next.iter().map(|call| (&call.id, &call.tool))),
        _ => false,
    }
}

fn preserve_disclosure(old: &OutputItem, next: &mut OutputItem) {
    if let (
        OutputItem::Thinking { disclosure, .. },
        OutputItem::Thinking {
            disclosure: next, ..
        },
    ) = (old, &mut *next)
    {
        *next = *disclosure;
    }
    if let (OutputItem::ToolDispatch { calls: old }, OutputItem::ToolDispatch { calls: next }) =
        (old, next)
    {
        for call in next {
            if let Some(previous) = old.iter().find(|previous| {
                previous.id == call.id
                    || call
                        .draft_index
                        .is_some_and(|index| previous.draft_index == Some(index))
            }) {
                call.disclosure = previous.disclosure;
                call.started_at = previous.started_at;
            }
        }
    }
}

fn append(
    document: &mut FlowDocument,
    mut output: OutputItem,
    previous: Option<(Arc<OutputItem>, OutputRevision)>,
) {
    if let Some((old, revision)) = previous {
        let impact = if matches!(&output, OutputItem::ToolDispatch { calls } if calls.iter().all(|call| call.draft_index.is_none()))
        {
            OutputMutation::Semantic
        } else {
            OutputMutation::SemanticPreserveSource
        };
        preserve_disclosure(&old, &mut output);
        document.restore_item(output, revision);
        document.touch(document.len() - 1, impact);
    } else {
        document.push(output);
    }
}

fn update_preview(document: &mut FlowDocument, index: usize, mut output: OutputItem) -> bool {
    let old = &document[index];
    if same_publication(old, &output)
        && !matches!((old, &output), (
            OutputItem::Thinking { done: old, .. },
            OutputItem::Thinking { done: next, .. },
        ) if old != next)
        && !matches!((old, &output), (
            OutputItem::ToolDispatch { calls: old },
            OutputItem::ToolDispatch { calls: next },
        ) if !old.iter().map(|call| &call.intent).eq(next.iter().map(|call| &call.intent)))
    {
        return false;
    }
    preserve_disclosure(old, &mut output);
    document.replace_item(index, OutputMutation::SemanticPreserveSource, output);
    true
}

fn items(item: &ConversationItem) -> Vec<(Vec<usize>, OutputItem)> {
    let ConversationBody::Message { role, parts, .. } = &item.body else {
        return vec![(
            Vec::new(),
            OutputItem::SystemNote {
                text: "Message exceeds this conversation page’s size limit".into(),
                level: NoteLevel::Warn,
            },
        )];
    };
    if *role == ConversationRole::User {
        let text = parts
            .iter()
            .filter_map(|part| match part {
                ConversationPart::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<String>();
        let quote = parts.iter().find_map(|part| match part {
            ConversationPart::Quote { text } => Some(QuoteSnapshot { text: text.clone() }),
            _ => None,
        });
        let images = parts
            .iter()
            .filter(|part| matches!(part, ConversationPart::Image))
            .map(|_| "image".into())
            .collect();
        return vec![(
            Vec::new(),
            OutputItem::UserTurn {
                presentation: Some(UserInputPresentation {
                    prompt: text.clone(),
                    quote,
                    image_offsets: item.image_offsets.clone(),
                }),
                text,
                images,
            },
        )];
    }
    let mut output = Vec::new();
    let mut parts = parts.iter().enumerate().peekable();
    let ordinal = |index: usize| {
        item.source_parts
            .as_ref()
            .and_then(|parts| parts.get(index))
            .copied()
            .flatten()
    };
    while let Some((index, part)) = parts.next() {
        let mut ordinals = ordinal(index).into_iter().collect::<Vec<_>>();
        let value = match part {
            ConversationPart::Text { text } if *role == ConversationRole::Assistant => {
                OutputItem::AssistantMd {
                    md: text.clone(),
                    streaming: false,
                    retried: false,
                }
            }
            ConversationPart::Text { text } => OutputItem::SystemNote {
                text: text.clone(),
                level: NoteLevel::Info,
            },
            ConversationPart::Thinking { text } => OutputItem::Thinking {
                text: text.clone(),
                done: true,
                disclosure: Disclosure::Summary,
                retried: false,
            },
            ConversationPart::ToolCall { name, .. }
                if name != atman_runtime::tools::final_answer::FINAL_ANSWER_TOOL =>
            {
                let mut calls = Vec::new();
                let mut current = (index, part);
                loop {
                    let (
                        index,
                        ConversationPart::ToolCall {
                            name,
                            action_label,
                            intent,
                            approval_key,
                            ..
                        },
                    ) = current
                    else {
                        unreachable!("tool group contains a non-tool part");
                    };
                    let id = approval_key.clone().unwrap_or_else(|| {
                        format!(
                            "{}:{}:{}:{}:{index}",
                            item.id.commit, item.id.fact, item.id.item, item.id.message
                        )
                    });
                    calls.push(tool(
                        id,
                        name.clone(),
                        intent.as_deref().or(action_label.as_deref()),
                    ));
                    let Some((index, next @ ConversationPart::ToolCall { name, .. })) =
                        parts.peek().copied()
                    else {
                        break;
                    };
                    if name == atman_runtime::tools::final_answer::FINAL_ANSWER_TOOL {
                        break;
                    }
                    parts.next();
                    ordinals.extend(ordinal(index));
                    current = (index, next);
                }
                OutputItem::ToolDispatch { calls }
            }
            _ => continue,
        };
        output.push((ordinals, value));
    }
    output
}

#[cfg(test)]
mod tests {
    use atman_proto::{
        SessionId,
        conversation::{ConversationPage, ConversationWorkMember, ConversationWorkRole},
        flows::FlowAddress,
        history::{HistoryHead, HistorySource},
        live::{DraftText, FlowDraftCall, FlowDraftHandoff, FlowDraftHandoffPart, FlowDraftPart},
    };

    use super::*;

    #[test]
    fn remote_publication_waits_for_both_sources_and_preserves_the_display_id() {
        let flow = FlowAddress {
            session_id: SessionId(Uuid::now_v7()),
            instance_id: Uuid::now_v7(),
        };
        let head = HistoryHead {
            branch: Uuid::now_v7(),
            version: 1,
        };
        let cursor = |sequence: u64| FlowCursor {
            journal_id: flow.instance_id,
            sequence,
            digest: sequence.to_string(),
        };
        let lease = InputTurn {
            flow: flow.clone(),
            run: Uuid::now_v7(),
            turn: Uuid::now_v7(),
            epoch: 1,
        };
        let mut conversation = RemoteConversation {
            generation: "fixture-generation".into(),
            page: ConversationPage {
                flow: flow.clone(),
                source: HistorySource {
                    flow: flow.clone(),
                    branch: head.branch,
                    cursor: cursor(1),
                },
                head: head.clone(),
                trailing_bytes: 0,
                items: Vec::new(),
                before: None,
                work_diffs: None,
                work_logs: None,
                inherited_logs: None,
            },
            state: atman_rt::InstanceState::Open(atman_rt::InstanceActivity::Idle),
            pauses: 0,
            turn_active: true,
            waiting_for_reply: false,
            completion: None,
            context: None,
            goal: Arc::new(RemoteGoal {
                flow: flow.clone(),
                head: head.clone(),
                record: None,
                editable: false,
            }),
            overview: None,
            inbox: None,
            inbox_offset: 0,
            disconnected: None,
        };
        let call = Uuid::now_v7();
        let part = FlowDraftId {
            call,
            attempt: 0,
            part: 0,
        };
        let draft_tool = |index, key: &str| FlowDraftPart {
            id: FlowDraftId {
                part: index + 1,
                ..part.clone()
            },
            body: FlowDraftPartBody::Tool {
                index,
                call_id: DraftText {
                    text: key.into(),
                    truncated: false,
                },
                approval_key: Some(key.into()),
                action_label: None,
                name: DraftText {
                    text: "fs.read".into(),
                    truncated: false,
                },
            },
        };
        let draft = Arc::new(FlowDraftSnapshot {
            flow: flow.clone(),
            head,
            host_generation: Uuid::now_v7(),
            worker_incarnation: Uuid::now_v7(),
            revision: 1,
            after: cursor(1),
            active: Some(lease.clone()),
            work: None,
            calls: vec![FlowDraftCall {
                id: call,
                lease: lease.clone(),
                run: lease.run,
                attempt: 0,
                revision: 1,
                publication_pending: true,
                parts: vec![
                    FlowDraftPart {
                        id: part.clone(),
                        body: FlowDraftPartBody::Thinking {
                            value: DraftText {
                                text: "retained thinking".into(),
                                truncated: false,
                            },
                        },
                    },
                    draft_tool(0, "first"),
                    draft_tool(1, "second"),
                ],
            }],
            final_answer: None,
            handoffs: Vec::new(),
            truncated: false,
        });

        let mut view = FlowViewModel::default();
        assert!(
            view.sync_remote(&conversation, Some(draft.clone()))
                .unwrap()
        );
        let id = view.document.revisions()[0].id;
        let dispatch_id = view.document.revisions()[1].id;
        view.document
            .mutate(0, OutputMutation::Interaction, |output| {
                let OutputItem::Thinking { disclosure, .. } = output else {
                    unreachable!()
                };
                *disclosure = Disclosure::Full;
                true
            });

        let item = ConversationItemId {
            commit: 2,
            fact: 0,
            item: 0,
            message: 0,
        };
        let publication = Uuid::now_v7();
        let committed_tool = |key: &str| ConversationPart::ToolCall {
            name: "fs.read".into(),
            action_label: None,
            intent: None,
            input: None,
            approval_key: Some(key.into()),
        };
        let committed = ConversationItem {
            id: item,
            body: ConversationBody::Message {
                role: ConversationRole::Assistant,
                turn: lease.turn,
                parts: vec![
                    ConversationPart::Thinking {
                        text: "retained thinking".into(),
                    },
                    committed_tool("first"),
                    committed_tool("second"),
                ],
            },
            source_parts: Some(vec![Some(0), Some(1), Some(2)]),
            image_offsets: Vec::new(),
            user_turn: None,
            completed_turn: None,
            imported_from: None,
            work: Some(ConversationWorkMember {
                summary: None,
                lease: lease.clone(),
                role: ConversationWorkRole::Work,
                publication: Some(publication),
            }),
        };
        let published = Arc::new(FlowDraftSnapshot {
            revision: 2,
            after: cursor(2),
            calls: Vec::new(),
            handoffs: vec![FlowDraftHandoff {
                lease: lease.clone(),
                run: lease.run,
                publication,
                receipt: cursor(2),
                item,
                parts: vec![
                    FlowDraftHandoffPart {
                        live: part.clone(),
                        published_parts: vec![0],
                    },
                    FlowDraftHandoffPart {
                        live: FlowDraftId { part: 1, ..part },
                        published_parts: vec![1, 2],
                    },
                ],
            }],
            ..draft.as_ref().clone()
        });

        assert!(
            !view
                .sync_remote(&conversation, Some(published.clone()))
                .unwrap()
        );
        conversation.page.items.push(committed);
        conversation.page.source.cursor = cursor(2);
        assert!(!view.sync_remote(&conversation, Some(draft)).unwrap());
        assert!(
            view.sync_remote(&conversation, Some(published.clone()))
                .unwrap()
        );
        assert_eq!(view.document.len(), 2);
        assert_eq!(view.document.revisions()[0].id, id);
        assert_eq!(view.document.revisions()[1].id, dispatch_id);
        assert!(matches!(
            &view.document[0],
            OutputItem::Thinking {
                done: true,
                disclosure: Disclosure::Full,
                ..
            }
        ));
        conversation.page.items.push(ConversationItem {
            id: ConversationItemId { commit: 3, ..item },
            body: ConversationBody::Message {
                role: ConversationRole::Tool,
                turn: lease.turn,
                parts: vec![ConversationPart::ToolResult {
                    failed: false,
                    // The tool returned without an error but reports a failure itself.
                    soft_failed: true,
                    tool: None,
                    call_key: Some("second".into()),
                    preview: Some("from the original owner".into()),
                    preview_truncated: false,
                    recorded_bytes: None,
                    artifact: None,
                }],
            },
            ..conversation.page.items[0].clone()
        });
        conversation.page.source.cursor = cursor(3);
        let published = Arc::new(FlowDraftSnapshot {
            after: cursor(3),
            ..published.as_ref().clone()
        });
        assert!(view.sync_remote(&conversation, Some(published)).unwrap());
        assert_eq!(view.document.len(), 2);
        assert_eq!(view.document.revisions()[1].id, dispatch_id);
        let OutputItem::ToolDispatch { calls } = &view.document[1] else {
            unreachable!()
        };
        assert!(matches!(calls[0].status, ToolCallStatus::Recorded));
        assert!(matches!(calls[1].status, ToolCallStatus::Error));
        assert!(
            matches!(calls[1].detail.as_deref(), Some(OutputItem::SystemNote { text, level: NoteLevel::Error }) if text == "from the original owner")
        );
    }

    #[test]
    fn remote_header_state_follows_typed_state_and_disconnect() {
        use crate::status::HeaderState;
        let flow = FlowAddress {
            session_id: SessionId(Uuid::now_v7()),
            instance_id: Uuid::now_v7(),
        };
        let head = HistoryHead {
            branch: Uuid::now_v7(),
            version: 1,
        };
        let mut conversation = RemoteConversation {
            generation: "fixture-generation".into(),
            page: ConversationPage {
                flow: flow.clone(),
                source: HistorySource {
                    flow: flow.clone(),
                    branch: head.branch,
                    cursor: FlowCursor {
                        journal_id: flow.instance_id,
                        sequence: 1,
                        digest: "1".into(),
                    },
                },
                head: head.clone(),
                trailing_bytes: 0,
                items: Vec::new(),
                before: None,
                work_diffs: None,
                work_logs: None,
                inherited_logs: None,
            },
            state: atman_rt::InstanceState::Open(atman_rt::InstanceActivity::Idle),
            pauses: 0,
            turn_active: false,
            waiting_for_reply: false,
            completion: None,
            context: None,
            goal: Arc::new(RemoteGoal {
                flow,
                head,
                record: None,
                editable: false,
            }),
            overview: None,
            inbox: None,
            inbox_offset: 0,
            disconnected: None,
        };
        let mut view = FlowViewModel::default();
        assert_eq!(view.remote.header_state, None);
        view.sync_remote(&conversation, None).unwrap();
        assert_eq!(view.remote.header_state, Some(HeaderState::Idle));
        conversation.pauses = 2;
        view.sync_remote(&conversation, None).unwrap();
        assert_eq!(view.remote.header_state, Some(HeaderState::Paused(2)));
        conversation.disconnected = Some("subscription read failed".into());
        view.sync_remote(&conversation, None).unwrap();
        assert_eq!(view.remote.header_state, Some(HeaderState::Disconnected));
        conversation.disconnected = None;
        view.sync_remote(&conversation, None).unwrap();
        assert_eq!(view.remote.header_state, Some(HeaderState::Paused(2)));
    }
}
