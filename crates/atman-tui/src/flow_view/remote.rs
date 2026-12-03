//! Install remote previews and the records that replace them in the native document.

use std::{io, sync::Arc, time::Instant};

use atman_proto::{
    composer::FlowComposerResponse,
    conversation::{
        ConversationBody, ConversationItem, ConversationItemId, ConversationPart, ConversationRole,
    },
    flows::FlowCursor,
    live::{FlowDraftId, FlowDraftPartBody, FlowDraftSnapshot},
    overview::FlowOverviewResponse,
    responses::InputTurn,
};
use atman_runtime::{
    flow_store::branches::HistoryHead,
    memory::goal::GoalRecord,
    user_input::{QuoteSnapshot, UserInputPresentation},
    workflow::NodeStatus,
};
use uuid::Uuid;

use super::{FlowDocument, FlowViewModel, OutputMutation};
use crate::{
    app::{Disclosure, NoteLevel, OutputItem, OutputRevision},
    control::ViewAddress,
    instance_view::{RemoteConversation, RemoteWorkflow},
};

#[derive(Default)]
pub(crate) struct RemoteDocument {
    pub(crate) address: Option<ViewAddress>,
    pub(crate) head: Option<HistoryHead>,
    tail: Option<ConversationItemId>,
    cursor: Option<FlowCursor>,
    pub(crate) mcp_counts: Option<(usize, usize)>,
    pub(crate) composer: Option<Arc<FlowComposerResponse>>,
    pub(crate) goal: Option<GoalRecord>,
    pub(crate) overview: Option<Arc<FlowOverviewResponse>>,
    pub(crate) turn_active: bool,
    drafts: Option<Arc<FlowDraftSnapshot>>,
    previews: Vec<PreviewKey>,
    work_anchor: Option<(InputTurn, usize)>,
    workflow: Option<(Arc<RemoteWorkflow>, usize)>,
    workflow_count: usize,
}

impl RemoteDocument {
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
    pub(crate) fn sync_remote(
        &mut self,
        remote: &RemoteConversation,
        drafts: Option<Arc<FlowDraftSnapshot>>,
    ) -> io::Result<bool> {
        self.updated_workflows.clear();
        let head = remote.head();
        self.remote.turn_active = remote.turn_active && remote.disconnected.is_none();
        self.remote.goal = remote.goal.clone();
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
        let current = &self.remote;
        let drafts = drafts.filter(|drafts| covers(cursor, &drafts.after));
        if start.is_some() && fresh.is_empty() && same_snapshot(&current.drafts, &drafts) {
            return Ok(false);
        }
        let previews = drafts.as_deref().map(previews).unwrap_or_default();
        let preview_start = self.document.len() - current.previews.len();
        if same_worker
            && fresh.is_empty()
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
            self.remote.previews.clear();
            self.remote.work_anchor = None;
            self.remote.workflow = None;
            self.remote.workflow_count = 0;
        } else {
            let tail = self.document.take_tail(preview_start);
            previous = std::mem::take(&mut self.remote.previews)
                .into_iter()
                .zip(tail)
                .map(Some)
                .collect();
        }
        for item in fresh {
            let anchor = self.document.len();
            for (ordinal, output) in items(item) {
                let prior = drafts
                    .as_deref()
                    .filter(|_| same_worker)
                    .and_then(|drafts| {
                        let ordinal = ordinal?;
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
                                    part.live == key.part && part.published_parts == [ordinal]
                                })
                                && same_text(old, &output)
                        })
                    });
                append(&mut self.document, output, prior);
            }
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
        let started_at = Instant::now();
        self.remote.workflow_count += 1;
        self.document.push(OutputItem::WorkflowPanel {
            turn_index: self.remote.workflow_count,
            graph: workflow.graph.clone(),
            presentation: Default::default(),
            expanded_nodes: Default::default(),
            panel_expanded: false,
            started_at,
            ended_at: finished.then_some(started_at),
            cancelled,
        });
        // The graph arrives independently of the messages. Keep the existing tail item identities.
        self.document.values[index..].rotate_right(1);
        self.document.revisions[index..].rotate_right(1);
        self.remote.workflow = Some((workflow, index));
        self.updated_workflows.push(index);
        true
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
    let mut previews = Vec::new();
    let Some(active) = &snapshot.active else {
        return previews;
    };
    for call in snapshot.calls.iter().chain(snapshot.final_answer.iter()) {
        if &call.lease != active || call.lease.flow != snapshot.flow {
            continue;
        }
        for (index, part) in call.parts.iter().enumerate() {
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
                FlowDraftPartBody::Tool { .. } => continue,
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

fn same_text(old: &OutputItem, current: &OutputItem) -> bool {
    match (old, current) {
        (OutputItem::AssistantMd { md: old, .. }, OutputItem::AssistantMd { md: next, .. })
        | (OutputItem::Thinking { text: old, .. }, OutputItem::Thinking { text: next, .. }) => {
            old == next
        }
        _ => false,
    }
}

fn preserve_disclosure(old: &OutputItem, next: &mut OutputItem) {
    if let (
        OutputItem::Thinking { disclosure, .. },
        OutputItem::Thinking {
            disclosure: next, ..
        },
    ) = (old, next)
    {
        *next = *disclosure;
    }
}

fn append(
    document: &mut FlowDocument,
    mut output: OutputItem,
    previous: Option<(Arc<OutputItem>, OutputRevision)>,
) {
    if let Some((old, revision)) = previous {
        preserve_disclosure(&old, &mut output);
        document.restore_item(output, revision);
        document.touch(document.len() - 1, OutputMutation::SemanticPreserveSource);
    } else {
        document.push(output);
    }
}

fn update_preview(document: &mut FlowDocument, index: usize, mut output: OutputItem) -> bool {
    let old = &document[index];
    if same_text(old, &output)
        && !matches!((old, &output), (
            OutputItem::Thinking { done: old, .. },
            OutputItem::Thinking { done: next, .. },
        ) if old != next)
    {
        return false;
    }
    preserve_disclosure(old, &mut output);
    document.replace_item(index, OutputMutation::SemanticPreserveSource, output);
    true
}

fn items(item: &ConversationItem) -> Vec<(Option<usize>, OutputItem)> {
    let ConversationBody::Message { role, parts, .. } = &item.body else {
        return vec![(
            None,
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
            .map(|_| "Remote image".into())
            .collect();
        return vec![(
            None,
            OutputItem::UserTurn {
                presentation: Some(UserInputPresentation {
                    prompt: text.clone(),
                    quote,
                    image_offsets: Vec::new(),
                }),
                text,
                images,
            },
        )];
    }
    parts
        .iter()
        .enumerate()
        .map(|(index, part)| {
            let ordinal = item
                .source_parts
                .as_ref()
                .and_then(|parts| parts.get(index))
                .copied()
                .flatten();
            (ordinal, part)
        })
        .filter_map(|(ordinal, part)| {
            Some((
                ordinal,
                match part {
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
                    ConversationPart::ToolResult {
                        failed,
                        preview: Some(text),
                        ..
                    } => OutputItem::SystemNote {
                        text: text.clone(),
                        level: if *failed {
                            NoteLevel::Error
                        } else {
                            NoteLevel::Info
                        },
                    },
                    _ => return None,
                },
            ))
        })
        .collect()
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
            activity: "Running".into(),
            turn_active: true,
            context: None,
            goal: None,
            overview: None,
            disconnected: None,
        };
        let call = Uuid::now_v7();
        let part = FlowDraftId {
            call,
            attempt: 0,
            part: 0,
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
                parts: vec![FlowDraftPart {
                    id: part.clone(),
                    body: FlowDraftPartBody::Thinking {
                        value: DraftText {
                            text: "retained thinking".into(),
                            truncated: false,
                        },
                    },
                }],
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
        let committed = ConversationItem {
            id: item,
            body: ConversationBody::Message {
                role: ConversationRole::Assistant,
                turn: lease.turn,
                parts: vec![ConversationPart::Thinking {
                    text: "retained thinking".into(),
                }],
            },
            source_parts: Some(vec![Some(0)]),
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
                parts: vec![FlowDraftHandoffPart {
                    live: part,
                    published_parts: vec![0],
                }],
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
        assert!(view.sync_remote(&conversation, Some(published)).unwrap());
        assert_eq!(view.document.len(), 1);
        assert_eq!(view.document.revisions()[0].id, id);
        assert!(matches!(
            &view.document[0],
            OutputItem::Thinking {
                done: true,
                disclosure: Disclosure::Full,
                ..
            }
        ));
    }
}
