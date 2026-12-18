use std::sync::Arc;

use atman_proto::inbox::{
    EditFlowInboxRequest, FlowInboxChange, FlowInboxDelivery, FlowInboxItem, FlowInboxMove,
    ReadFlowInboxResponse,
};
use atman_runtime::flow_store::{
    FlowRef,
    inbox::{
        DeliveryMode, InboxChange, InboxEditRequest, InboxEntry, InboxMove, InboxPayload,
        OPERATOR_INBOX_MAX_MOVE, OPERATOR_INBOX_PAGE_SIZE, UserContent,
    },
};
use atman_runtime::user_input::UserInputPresentation;
use uuid::Uuid;

use super::QueueAction;
use crate::{
    ControlSender, TuiControl,
    app::{AppState, NoteLevel, QueuedSubmissionEdit, ToastPosition},
    control::{ControlTicket, ViewAddress},
    input::InputEditor,
};

/// Source identities and revisions stay typed through display, editing, and submission.
#[derive(Clone, Debug)]
pub enum QueueItem {
    Session(atman_runtime::QueuedSubmissionView),
    Instance {
        flow: FlowRef,
        entry: Box<InboxEntry>,
    },
    Remote {
        address: ViewAddress,
        page: Arc<ReadFlowInboxResponse>,
        index: usize,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QueueKey {
    Session(atman_runtime::SubmissionId),
    Instance(FlowRef, Uuid),
    Remote(ViewAddress, Uuid),
}

impl QueueItem {
    pub fn is_inserted(&self) -> bool {
        match self {
            Self::Instance { entry, .. } => {
                self.editable() && entry.envelope.request.delivery.at_model_boundary()
            }
            Self::Remote { page, index, .. } => matches!(
                page.items[*index].delivery,
                FlowInboxDelivery::AtBoundary
                    | FlowInboxDelivery::CourseCorrect
                    | FlowInboxDelivery::Redirect
            ),
            Self::Session(_) => false,
        }
    }

    pub fn symbol(&self) -> &'static str {
        if self.is_inserted() {
            "↳"
        } else if self.editable() {
            "≡"
        } else {
            "·"
        }
    }

    pub fn key(&self) -> QueueKey {
        match self {
            Self::Session(value) => QueueKey::Session(value.id.clone()),
            Self::Instance { flow, entry } => QueueKey::Instance(flow.clone(), entry.envelope.id),
            Self::Remote {
                address,
                page,
                index,
            } => QueueKey::Remote(address.clone(), page.items[*index].id),
        }
    }

    pub fn editable(&self) -> bool {
        match self {
            Self::Session(_) => true,
            Self::Instance { entry, .. } => entry.envelope.request.is_editable_user_input(),
            Self::Remote { page, index, .. } => page.edits_available && !page.items[*index].held,
        }
    }

    pub fn text(&self) -> String {
        match self {
            Self::Session(value) => value.text.clone(),
            Self::Instance { entry, .. } => payload_text(&entry.envelope.request.payload),
            Self::Remote { page, index, .. } => {
                let text = &page.items[*index].text;
                atman_runtime::preview_store::format_preview_interaction_summary_str(text)
                    .unwrap_or_else(|| text.clone())
            }
        }
    }

    pub fn presentation(&self) -> Option<&UserInputPresentation> {
        match self {
            Self::Session(value) => value.presentation.as_ref(),
            Self::Instance { entry, .. } => match &entry.envelope.request.payload {
                InboxPayload::UserSubmission { content, .. } => content.presentation.as_ref(),
                InboxPayload::Command { user, .. } | InboxPayload::Invocation { user, .. } => {
                    user.as_ref().and_then(|body| body.presentation.as_ref())
                }
                _ => None,
            },
            Self::Remote { .. } => None,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Session(_) => "next",
            Self::Instance { entry, .. } if self.editable() => {
                match entry.envelope.request.delivery {
                    DeliveryMode::NextTurn => "next",
                    DeliveryMode::AtBoundary => "insert",
                    DeliveryMode::CourseCorrect => "correct",
                    DeliveryMode::Redirect => "redirect",
                }
            }
            Self::Instance { entry, .. } => match &entry.envelope.request.payload {
                InboxPayload::Redirect { .. } => "redirect",
                InboxPayload::Watcher { .. } | InboxPayload::ProcessEvent { .. } => "watch",
                InboxPayload::FlowEvent { .. } | InboxPayload::Interjection { .. } => "peer",
                InboxPayload::Timer { .. } => "timer",
                InboxPayload::Internal { kind, .. } if kind == "preview_interaction" => "preview",
                _ => "internal",
            },
            Self::Remote { page, index, .. } => match page.items[*index].delivery {
                FlowInboxDelivery::NextTurn => "next",
                FlowInboxDelivery::AtBoundary => "insert",
                FlowInboxDelivery::CourseCorrect => "correct",
                FlowInboxDelivery::Redirect => "redirect",
            },
        }
    }

    pub fn insert_block_reason(&self) -> Option<&str> {
        match self {
            Self::Session(value) => value.insert_block_reason.as_deref(),
            Self::Instance { .. } if !self.editable() => {
                Some("runtime notifications are read-only")
            }
            Self::Instance { entry, .. } => match (
                &entry.envelope.request.payload,
                entry.envelope.request.delivery,
            ) {
                (_, DeliveryMode::AtBoundary) => None,
                (InboxPayload::Invocation { .. }, _) => {
                    Some("explicit invocation arguments require a separate turn")
                }
                _ => None,
            },
            Self::Remote { page, index, .. } if page.items[*index].separate_turn => {
                Some("This input requires a separate turn")
            }
            Self::Remote { .. } => None,
        }
    }

    fn remote_item(&self) -> Option<&FlowInboxItem> {
        match self {
            Self::Remote { page, index, .. } => page.items.get(*index),
            _ => None,
        }
    }

    fn content(&self, text: Option<String>) -> Option<UserContent> {
        let Self::Instance { entry, .. } = self else {
            return None;
        };
        let mut content = match &entry.envelope.request.payload {
            InboxPayload::UserSubmission { content, .. } => content.clone(),
            InboxPayload::Command { user, .. } | InboxPayload::Invocation { user, .. } => {
                user.clone()?
            }
            InboxPayload::Interjection { text } => UserContent {
                audio: Vec::new(),
                text: text.clone(),
                images: vec![],
                presentation: None,
            },
            _ => return None,
        };
        if let Some(text) = text {
            content.text = match &mut content.presentation {
                Some(presentation) => {
                    presentation.replace_prompt(text);
                    presentation.model_text()
                }
                None => text,
            };
        }
        Some(content)
    }
}

enum QueueEdit {
    Instance(InboxEditRequest),
    Remote(EditFlowInboxRequest),
}

impl QueueEdit {
    fn id(&self) -> Uuid {
        match self {
            Self::Instance(edit) => edit.id,
            Self::Remote(edit) => edit.request_id,
        }
    }
}

pub(crate) struct QueueRequest {
    edit: QueueEdit,
    ticket: Option<ControlTicket>,
    editor: Option<Uuid>,
}

impl AppState {
    pub(crate) fn queue_recovery_view(&self) -> Option<super::RecoveryView<'_>> {
        let execution = &self.items.snapshot()?.status.execution;
        let atman_rt::InstanceState::Open(atman_rt::InstanceActivity::Interrupted {
            reason, ..
        }) = execution.state()
        else {
            return None;
        };
        Some(super::RecoveryView {
            reason: match reason {
                atman_rt::Interruption::Cancelled => "Execution cancelled",
                atman_rt::Interruption::Failed => "Execution failed",
                atman_rt::Interruption::HostLost => "Execution interrupted",
            },
            pending: self.queue_recovery_ticket.is_some(),
            blocked: if self.flow_view_error.is_some() {
                Some("View disconnected · reopen this flow")
            } else if !execution.pauses().is_empty() {
                Some("Execution paused · release the pause before recovering")
            } else if self.pending_submission.is_some() {
                Some("Waiting for input acknowledgement")
            } else {
                None
            },
            error: self.queue_recovery_error.as_deref(),
        })
    }

    fn recover_queue(&mut self, control: Option<&ControlSender>) {
        let Some(view) = self.queue_recovery_view() else {
            return;
        };
        if view.pending || view.blocked.is_some() || self.queued_submission_edit.is_some() {
            return;
        }
        let flow = self.items.flow();
        let Some(control) = control.filter(|control| {
            control
                .binding()
                .is_some_and(|binding| binding.flow.instance() == flow)
        }) else {
            self.queue_recovery_error = Some("Recovery controls are disconnected".into());
            self.mark_visual_dirty();
            return;
        };
        let command = TuiControl::Submit(crate::TuiSubmission {
            text: ":recover".into(),
            images: vec![],
            reasoning: None,
            presentation: None,
        });
        match control.send_tracked(command) {
            Ok(Some(ticket)) => {
                self.queue_recovery_ticket = Some(ticket);
                self.queue_recovery_error = None;
            }
            _ => self.queue_recovery_error = Some("Recovery controls are disconnected".into()),
        }
        self.mark_visual_dirty();
    }

    pub(crate) fn queue_recovery_result(
        &mut self,
        ticket: Option<&ControlTicket>,
        result: &Result<(), String>,
    ) -> bool {
        if self
            .queue_recovery_ticket
            .as_ref()
            .is_none_or(|pending| Some(pending) != ticket)
        {
            return false;
        }
        self.queue_recovery_ticket = None;
        self.queue_recovery_error = result.as_ref().err().cloned();
        if let Err(error) = result {
            self.push_toast(
                format!("Recovery failed: {error}"),
                NoteLevel::Warn,
                std::time::Duration::from_secs(6),
                ToastPosition::TopRight,
            );
        }
        self.mark_visual_dirty();
        true
    }

    pub(crate) fn queue_page(&self) -> Option<super::QueuePage> {
        if let Some(snapshot) = self.items.snapshot() {
            return Some(super::QueuePage {
                offset: snapshot.pending_offset,
                total: snapshot.pending_order.len(),
                size: atman_runtime::flow_runtime::PENDING_VIEW_PAGE_SIZE,
            });
        }
        self.items
            .remote
            .inbox
            .as_ref()
            .map(|page| super::QueuePage {
                offset: page.offset,
                total: page.total,
                size: OPERATOR_INBOX_PAGE_SIZE,
            })
    }
    pub(crate) fn queue_active_turn(&self) -> bool {
        if let Some(page) = &self.items.remote.inbox {
            return page.insertion_available;
        }
        self.items.snapshot().map_or_else(
            || self.session.as_ref().and_then(|session| session.current_turn()).is_some(),
            |snapshot| matches!(snapshot.status.execution.state(), atman_rt::InstanceState::Open(atman_rt::InstanceActivity::Active(active)) if !matches!(active.phase, atman_rt::TurnPhase::Finishing | atman_rt::TurnPhase::Cancelling)),
        )
    }

    pub(crate) fn queue_saving(&self) -> bool {
        self.queue_request
            .as_ref()
            .is_some_and(|request| request.ticket.is_some())
    }

    pub(crate) fn sync_queue(&mut self, items: Vec<QueueItem>) {
        let selected = self.selected_submission_key.clone();
        if let Some(snapshot) = self.items.snapshot() {
            let size = atman_runtime::flow_runtime::PENDING_VIEW_PAGE_SIZE;
            let last_page = snapshot.pending_order.len().saturating_sub(1) / size * size;
            self.pending_page_offset = self.pending_page_offset.min(last_page);
            if snapshot.pending_offset != self.pending_page_offset {
                return;
            }
            if let Some(QueueKey::Instance(flow, id)) = &selected
                && snapshot.status.execution.address() == flow
                && let Some(position) = snapshot
                    .pending_order
                    .iter()
                    .position(|input| input.envelope.id == *id)
                && position / size * size != snapshot.pending_offset
            {
                self.pending_page_offset = position / size * size;
                return;
            }
        }
        self.queued_submissions = items;
        self.selected_submission = selected
            .and_then(|key| {
                self.queued_submissions
                    .iter()
                    .position(|item| item.key() == key)
            })
            .unwrap_or_else(|| {
                self.selected_submission
                    .min(self.queued_submissions.len().saturating_sub(1))
            });
        self.selected_submission_key = self
            .queued_submissions
            .get(self.selected_submission)
            .map(QueueItem::key);
        if let Some(edit) = &mut self.queued_submission_edit {
            let pending = match edit.source.key() {
                QueueKey::Instance(flow, id) => self.items.snapshot().is_some_and(|snapshot| {
                    snapshot.status.execution.address() == &flow
                        && snapshot
                            .pending_order
                            .iter()
                            .any(|input| input.envelope.id == id)
                }),
                key @ (QueueKey::Session(_) | QueueKey::Remote(_, _)) => {
                    self.queued_submissions.iter().any(|item| item.key() == key)
                }
            };
            if !pending {
                edit.error = Some(
                    "Input is no longer pending. The draft is retained; Esc discards it.".into(),
                );
            }
        } else if self.queued_submissions.is_empty() {
            self.submission_focus = false;
        }
        self.mark_visual_dirty();
    }

    pub(crate) fn sync_remote_inbox(
        &mut self,
        address: ViewAddress,
        remote: &crate::instance_view::RemoteConversation,
    ) {
        if remote.inbox_offset != self.pending_page_offset && remote.disconnected.is_none() {
            return;
        }
        let page = remote
            .inbox
            .as_ref()
            .filter(|page| remote.disconnected.is_none() && page.head == remote.page.head);
        if match (page, self.items.remote.inbox.as_ref()) {
            (None, None) => true,
            (Some(next), Some(previous)) => Arc::ptr_eq(next, previous),
            _ => false,
        } {
            return;
        }
        self.submission_queue_hitmap = Default::default();
        self.items.remote.inbox = page.cloned();
        let items = page
            .map(|page| {
                self.pending_page_offset = page.offset;
                (0..page.items.len())
                    .map(|index| QueueItem::Remote {
                        address: address.clone(),
                        page: page.clone(),
                        index,
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.sync_queue(items);
    }

    pub(crate) fn select_submission(&mut self, index: usize) {
        if self
            .queue_page()
            .is_some_and(|page| page.offset != self.pending_page_offset)
        {
            return;
        }
        self.selected_submission = index.min(self.queued_submissions.len().saturating_sub(1));
        self.selected_submission_key = self
            .queued_submissions
            .get(self.selected_submission)
            .map(QueueItem::key);
    }

    pub(crate) fn queue_action(
        &mut self,
        index: usize,
        action: QueueAction,
        control: Option<&ControlSender>,
    ) {
        if action == QueueAction::Recover {
            self.recover_queue(control);
            return;
        }
        if matches!(action, QueueAction::PreviousPage | QueueAction::NextPage) {
            if self.queued_submission_edit.is_some() || self.queue_saving() {
                return;
            }
            let Some(page) = self.queue_page() else {
                return;
            };
            let size = page.size;
            let offset = if action == QueueAction::PreviousPage {
                self.pending_page_offset.saturating_sub(size)
            } else {
                self.pending_page_offset.saturating_add(size)
            };
            if offset < page.total && offset != self.pending_page_offset {
                if self.items.remote.inbox.is_some()
                    && !control.is_some_and(|control| {
                        control.send(TuiControl::ReadRemoteInbox { offset }).is_ok()
                    })
                {
                    self.queue_error("Input controls disconnected".into());
                    return;
                }
                self.pending_page_offset = offset;
                self.selected_submission = 0;
                self.selected_submission_key = None;
                self.submission_focus = true;
                self.mark_visual_dirty();
            }
            return;
        }
        if action == QueueAction::History {
            if let Some(request) = control
                .and_then(|tx| tx.binding())
                .and_then(|binding| binding.flow.inbox_request())
            {
                self.open_flow_hub = Some(crate::flow_hub::Action::Load(request));
            }
            return;
        }
        if action == QueueAction::Cancel {
            self.queued_submission_edit = None;
            if self.queued_submissions.is_empty() {
                self.submission_focus = false;
            }
            self.mark_visual_dirty();
            return;
        }
        if action == QueueAction::Save {
            self.save_queue_edit(control);
            return;
        }
        if self.queue_saving() {
            return;
        }
        if self
            .queue_page()
            .is_some_and(|page| page.offset != self.pending_page_offset)
        {
            return;
        }
        let Some(item) = self.queued_submissions.get(index).cloned() else {
            return;
        };
        self.select_submission(index);
        self.submission_focus = true;
        if !item.editable() {
            self.queue_error(
                if item.remote_item().is_some() {
                    "This input is currently read-only"
                } else {
                    "Runtime notifications are read-only"
                }
                .into(),
            );
            return;
        }
        if action == QueueAction::Edit {
            if item.remote_item().is_some_and(|item| item.text_truncated) {
                self.queue_error("This input exceeds the Host’s editable text limit".into());
                return;
            }
            let mut editor = InputEditor::default();
            editor.replace_with(&item.text());
            self.queued_submission_edit = Some(QueuedSubmissionEdit {
                id: Uuid::new_v4(),
                source: item,
                editor,
                error: None,
            });
            return;
        }
        if action == QueueAction::Insert && !item.is_inserted() {
            let reason = item.insert_block_reason().map(str::to_owned).or_else(|| {
                (!self.queue_active_turn()).then(|| "No active turn; input remains queued".into())
            });
            if let Some(reason) = reason {
                self.queue_error(reason);
                return;
            }
        }
        self.send_queue_change(item, action, None, control);
    }

    pub(crate) fn save_queue_edit(&mut self, control: Option<&ControlSender>) {
        if self.queue_saving() {
            return;
        }
        let Some(edit) = &self.queued_submission_edit else {
            return;
        };
        if edit.editor.buf() == edit.source.text() {
            self.queued_submission_edit = None;
            if self.queued_submissions.is_empty() {
                self.submission_focus = false;
            }
            self.mark_visual_dirty();
            return;
        }
        if matches!(edit.source, QueueItem::Session(_))
            && edit.editor.buf().trim().is_empty()
            && edit.source.presentation().is_none_or(|p| p.quote.is_none())
        {
            self.queue_error("Input requires text or a quote".into());
            return;
        }
        self.send_queue_change(
            edit.source.clone(),
            QueueAction::Edit,
            Some(edit.editor.buf().to_owned()),
            control,
        );
    }

    fn send_queue_change(
        &mut self,
        item: QueueItem,
        action: QueueAction,
        text: Option<String>,
        control: Option<&ControlSender>,
    ) {
        let Some(control) = control else {
            self.queue_error("Input controls are unavailable".into());
            return;
        };
        if let QueueItem::Remote {
            address,
            page,
            index,
        } = &item
        {
            if control
                .binding()
                .is_none_or(|binding| &binding.flow != address)
            {
                self.queue_error("Input belongs to another view".into());
                return;
            }
            let value = &page.items[*index];
            let change = match action {
                QueueAction::Delete => FlowInboxChange::Cancel,
                QueueAction::Edit => FlowInboxChange::EditText {
                    text: text.unwrap_or_default(),
                },
                QueueAction::Insert => FlowInboxChange::SetDelivery {
                    delivery: if item.is_inserted() {
                        FlowInboxDelivery::NextTurn
                    } else {
                        FlowInboxDelivery::AtBoundary
                    },
                },
                QueueAction::MoveUp | QueueAction::MoveDown => {
                    let Some(order) = page.next_turn_lanes.iter().find(|lane| {
                        lane.contains(&value.id)
                            && (2..=OPERATOR_INBOX_MAX_MOVE).contains(&lane.len())
                    }) else {
                        self.queue_error(
                            "A complete next-turn lane is required to reorder input".into(),
                        );
                        return;
                    };
                    FlowInboxChange::Move {
                        direction: if action == QueueAction::MoveUp {
                            FlowInboxMove::Earlier
                        } else {
                            FlowInboxMove::Later
                        },
                        expected_order: order.clone(),
                    }
                }
                _ => return,
            };
            let mut edit = EditFlowInboxRequest {
                flow: page.flow.clone(),
                expected_head: page.head.clone(),
                request_id: Uuid::new_v4(),
                message_id: value.id,
                expected_revision: value.revision.clone(),
                change,
            };
            if let Some(QueueEdit::Remote(previous)) =
                self.queue_request.as_ref().map(|pending| &pending.edit)
            {
                let mut retry = edit.clone();
                retry.request_id = previous.request_id;
                if retry == *previous {
                    edit = retry;
                }
            }
            match control.send_tracked(TuiControl::EditRemoteInbox(Box::new(edit.clone()))) {
                Ok(ticket) => self.track_queue_edit(QueueEdit::Remote(edit), ticket, action),
                Err(_) => self.queue_error("Input controls disconnected; draft retained".into()),
            }
            return;
        }
        if let QueueItem::Session(value) = item {
            let command = match action {
                QueueAction::Edit => TuiControl::EditQueuedSubmission {
                    id: value.id,
                    expected_revision: value.revision,
                    text: text.unwrap_or_default(),
                },
                QueueAction::Insert => TuiControl::InsertQueuedSubmission {
                    id: value.id,
                    expected_revision: value.revision,
                },
                QueueAction::Delete => TuiControl::DeleteQueuedSubmission {
                    id: value.id,
                    expected_revision: value.revision,
                },
                QueueAction::MoveUp | QueueAction::MoveDown => TuiControl::MoveQueuedSubmission {
                    id: value.id,
                    expected_revision: value.revision,
                    direction: if action == QueueAction::MoveUp {
                        atman_runtime::SubmissionMove::Up
                    } else {
                        atman_runtime::SubmissionMove::Down
                    },
                },
                QueueAction::Recover
                | QueueAction::Save
                | QueueAction::Cancel
                | QueueAction::History
                | QueueAction::PreviousPage
                | QueueAction::NextPage => return,
            };
            if control.send(command).is_ok() {
                if action == QueueAction::Edit {
                    self.queued_submission_edit = None;
                }
            } else {
                self.queue_error("Input controls disconnected".into());
            }
            return;
        }
        let QueueItem::Instance {
            ref flow,
            ref entry,
        } = item
        else {
            unreachable!()
        };
        if control
            .binding()
            .is_none_or(|binding| binding.flow.instance() != Some(flow))
        {
            self.queue_error("Input belongs to another view".into());
            return;
        }
        if matches!(action, QueueAction::MoveUp | QueueAction::MoveDown)
            && self.items.snapshot().is_none()
        {
            self.queue_error("Queue order is unavailable".into());
            return;
        }
        let change = match action {
            QueueAction::Delete => InboxChange::Cancel,
            QueueAction::MoveUp | QueueAction::MoveDown => InboxChange::Move {
                direction: if action == QueueAction::MoveUp {
                    InboxMove::Earlier
                } else {
                    InboxMove::Later
                },
                expected_order: self
                    .items
                    .snapshot()
                    .into_iter()
                    .flat_map(|snapshot| snapshot.pending_order.iter())
                    .filter(|other| {
                        other.envelope.request.sender == entry.envelope.request.sender
                            && other.envelope.request.delivery == DeliveryMode::NextTurn
                            && other.envelope.request.is_editable_user_input()
                    })
                    .map(|other| other.envelope.id)
                    .collect(),
            },
            QueueAction::Edit | QueueAction::Insert => {
                let Some(content) = item.content(text) else {
                    self.queue_error("Input cannot be edited".into());
                    return;
                };
                InboxChange::Replace {
                    content,
                    delivery: if action == QueueAction::Insert && item.is_inserted() {
                        DeliveryMode::NextTurn
                    } else if action == QueueAction::Insert {
                        DeliveryMode::AtBoundary
                    } else {
                        entry.envelope.request.delivery
                    },
                }
            }
            QueueAction::Recover
            | QueueAction::Save
            | QueueAction::Cancel
            | QueueAction::History
            | QueueAction::PreviousPage
            | QueueAction::NextPage => return,
        };
        let mut edit = InboxEditRequest {
            expected_head: self
                .items
                .snapshot()
                .and_then(|snapshot| snapshot.status.history_head.clone()),
            id: Uuid::new_v4(),
            sender: entry.envelope.request.sender.clone(),
            message: entry.envelope.id,
            expected: entry.revision.clone(),
            change,
        };
        if let Some(QueueEdit::Instance(previous)) =
            self.queue_request.as_ref().map(|pending| &pending.edit)
        {
            let mut retry = edit.clone();
            retry.id = previous.id;
            if retry == *previous {
                edit = retry;
            }
        }
        match control.send_tracked(TuiControl::EditInbox(Box::new(edit.clone()))) {
            Ok(ticket) => self.track_queue_edit(QueueEdit::Instance(edit), ticket, action),
            Err(_) => self.queue_error("Input controls disconnected; draft retained".into()),
        }
    }

    fn track_queue_edit(
        &mut self,
        edit: QueueEdit,
        ticket: Option<ControlTicket>,
        action: QueueAction,
    ) {
        self.queue_request = Some(QueueRequest {
            edit,
            ticket,
            editor: self
                .queued_submission_edit
                .as_ref()
                .filter(|_| action == QueueAction::Edit)
                .map(|value| value.id),
        });
    }

    pub(crate) fn queue_result(
        &mut self,
        ticket: Option<&ControlTicket>,
        id: Uuid,
        result: Result<atman_runtime::flow_store::position::FlowPosition, String>,
    ) {
        let Some(pending) = &mut self.queue_request else {
            return;
        };
        if pending.ticket.as_ref() != ticket || pending.ticket.is_none() || pending.edit.id() != id
        {
            return;
        }
        pending.ticket = None;
        match result {
            Ok(_) => {
                if pending.editor.is_some_and(|id| {
                    self.queued_submission_edit
                        .as_ref()
                        .is_some_and(|edit| edit.id == id)
                }) {
                    self.queued_submission_edit = None;
                }
                self.queue_request = None;
                if self.queued_submissions.is_empty() && self.queued_submission_edit.is_none() {
                    self.submission_focus = false;
                }
            }
            Err(error) => self.queue_error(error),
        }
        self.mark_visual_dirty();
    }

    fn queue_error(&mut self, message: String) {
        if let Some(edit) = &mut self.queued_submission_edit {
            edit.error = Some(message.clone());
        }
        self.push_toast(
            message,
            NoteLevel::Warn,
            std::time::Duration::from_secs(5),
            ToastPosition::TopRight,
        );
    }
}

/// Authored text or typed notification content, without captured entry source.
pub(crate) fn payload_text(payload: &InboxPayload) -> String {
    let body = match payload {
        InboxPayload::UserSubmission { content, .. } => Some(content),
        InboxPayload::Command { user, .. } | InboxPayload::Invocation { user, .. } => user.as_ref(),
        _ => None,
    };
    if let Some(body) = body {
        let authored = body
            .presentation
            .as_ref()
            .map_or_else(|| body.text.as_str(), |p| p.prompt.as_str());
        if let Some(summary) =
            atman_runtime::preview_store::format_preview_interaction_summary_str(authored)
        {
            return summary;
        }
        return authored.to_owned();
    }
    match payload {
        InboxPayload::Interjection { text } => {
            atman_runtime::preview_store::format_preview_interaction_summary_str(text)
                .unwrap_or_else(|| text.clone())
        }
        InboxPayload::GoalContinuation { text, .. } => text.clone(),
        InboxPayload::GoalResume { objective, .. } => objective.clone(),
        InboxPayload::Internal { kind, content } if kind == "preview_interaction" => {
            atman_runtime::preview_store::format_preview_interaction_summary(content)
                .unwrap_or_else(|| {
                    content
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| content.to_string())
                })
        }
        InboxPayload::Watcher { content, .. }
        | InboxPayload::FlowEvent { content, .. }
        | InboxPayload::ProcessEvent { content, .. }
        | InboxPayload::Timer { content, .. }
        | InboxPayload::Internal { content, .. } => content
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| content.to_string()),
        InboxPayload::FormReply { answer } => answer.as_user_text(),
        _ => "Entry invocation".into(),
    }
}
