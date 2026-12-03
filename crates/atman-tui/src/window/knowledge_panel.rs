use std::cell::RefCell;
use std::collections::HashSet;

use atman_proto::knowledge::{
    FlowKnowledgePage, KnowledgeOrganizationOutcome, KnowledgeOrganizationPage,
};
mod details;
mod organization;
mod projection;
mod remote;
use std::sync::{Arc, Mutex};

use crossterm::event::{MouseButton, MouseEventKind};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::widgets::{Block, Paragraph, Wrap};

use atman_runtime::memory::MemoryId;
use atman_runtime::memory::confession::{ConfessionChange, ConfessionFields, ConfessionView};

use crate::input::{InputEditor, cursor_from_wrapped, visual_line_count, wrapped_cursor_position};
use crate::keys::KeyAction;
use crate::settings_form::{Action, render_action, render_record};
use crate::wm::component::{
    CloseOutcome, EventCtx, HitRegion, RenderCtx, SizeHint, WindowComponent, WmEvent, WmEventResult,
};
use crate::{OrganizationProposal, RuleView, TuiControl};

#[derive(Default)]
pub struct KnowledgeState {
    pub confessions: Arc<[ConfessionView]>,
    pub rules: Arc<[RuleView]>,
    pub proposals: Arc<[OrganizationProposal]>,
    pub message: String,
    pub loading: bool,
    pub applying: bool,
    pub archiving: bool,
    pub organize_request: u64,
    pub history_id: Option<MemoryId>,
    pub history: Arc<[ConfessionChange]>,
    pub saved_id: Option<MemoryId>,
    pub failed_save_id: Option<MemoryId>,
    pub read_request: Option<uuid::Uuid>,
    pub history_request: Option<(uuid::Uuid, MemoryId)>,
    pub read_error: Option<String>,
    remote: Option<remote::State>,
}

impl KnowledgeState {
    pub(crate) fn replace_catalog(
        &mut self,
        confessions: Vec<ConfessionView>,
        rules: Vec<RuleView>,
    ) {
        let retired = (
            std::mem::replace(&mut self.confessions, confessions.into()),
            std::mem::replace(&mut self.rules, rules.into()),
        );
        crate::render_work::discard(retired);
    }

    pub(crate) fn replace_history(&mut self, history: Vec<ConfessionChange>) {
        crate::render_work::discard(std::mem::replace(&mut self.history, history.into()));
    }

    pub(crate) fn replace_proposals(&mut self, proposals: Vec<OrganizationProposal>) {
        crate::render_work::discard(std::mem::replace(&mut self.proposals, proposals.into()));
    }

    pub(crate) fn retains_control_operation(&self) -> bool {
        self.read_request.is_some()
            || self.history_request.is_some()
            || self.loading
            || self.applying
            || self.archiving
            || self.remote.as_ref().is_some_and(|remote| {
                remote.saving.is_some()
                    || remote
                        .review
                        .pending
                        .as_ref()
                        .is_some_and(|(_, writes)| *writes)
            })
    }

    pub(crate) fn bind_remote(&mut self, tx: Option<&crate::ControlSender>) -> bool {
        let remote = tx.and_then(remote::State::new);
        if self.remote.as_ref().map(|remote| &remote.binding)
            != remote.as_ref().map(|remote| &remote.binding)
        {
            crate::render_work::discard(std::mem::replace(&mut self.remote, remote));
            self.replace_proposals(Vec::new());
        }
        self.remote.is_some()
    }

    pub(crate) fn remote_page(
        &mut self,
        ticket: Option<&crate::control::ControlTicket>,
        result: Result<FlowKnowledgePage, String>,
    ) {
        if let Some(remote) = &mut self.remote {
            remote.install(ticket, result);
        }
    }

    pub(crate) fn remote_edit(
        &mut self,
        ticket: Option<&crate::control::ControlTicket>,
        result: Result<(), String>,
    ) {
        let Some(remote) = &mut self.remote else {
            return;
        };
        if !remote
            .saving
            .as_ref()
            .is_some_and(|(expected, _)| Some(expected) == ticket)
        {
            return;
        }
        let Some((_, operation)) = remote.saving.take() else {
            return;
        };
        if result.is_ok() {
            remote.refresh();
        }
        self.message = match (operation, result) {
            (remote::Edit::Revise(id), Ok(())) => {
                self.saved_id = Some(MemoryId(id));
                "Confession saved".into()
            }
            (remote::Edit::Revise(id), Err(error)) => {
                self.failed_save_id = Some(MemoryId(id));
                error
            }
            (remote::Edit::Archive, result) => {
                self.archiving = false;
                result.map_or_else(|error| error, |()| "Confession archived".into())
            }
            (remote::Edit::Reload, result) => {
                result.map_or_else(|error| error, |()| "Rules reloaded".into())
            }
        };
    }

    pub(crate) fn request_read(&mut self, tx: Option<&crate::ControlSender>, reload: bool) {
        if self.read_request.is_some() {
            return;
        }
        let request_id = uuid::Uuid::now_v7();
        let command = if reload {
            TuiControl::ReloadRules { request_id }
        } else {
            TuiControl::ListKnowledge { request_id }
        };
        if tx.is_some_and(|tx| tx.send(command).is_ok()) {
            self.read_request = Some(request_id);
            self.read_error = None;
        } else {
            self.message = "Knowledge service unavailable".into();
            self.read_error = Some(self.message.clone());
        }
    }

    pub(crate) fn finish_read(&mut self, request: Option<uuid::Uuid>) -> bool {
        if let Some(request) = request {
            if self.read_request != Some(request) {
                return false;
            }
            self.read_request = None;
        }
        true
    }

    fn request_history(&mut self, tx: Option<&crate::ControlSender>, id: MemoryId) {
        if self
            .history_request
            .as_ref()
            .is_some_and(|(_, pending)| *pending == id)
        {
            return;
        }
        let request_id = uuid::Uuid::now_v7();
        if tx.is_some_and(|tx| {
            tx.send(TuiControl::GetConfessionHistory {
                request_id,
                id: id.clone(),
            })
            .is_ok()
        }) {
            self.history_request = Some((request_id, id));
        } else {
            self.history_request = None;
            self.message = "Knowledge service unavailable".into();
        }
    }

    pub(crate) fn finish_history(&mut self, request: uuid::Uuid, id: &MemoryId) -> bool {
        if !self
            .history_request
            .as_ref()
            .is_some_and(|(pending, target)| *pending == request && target == id)
        {
            return false;
        }
        self.history_request = None;
        true
    }
}

struct EditState {
    id: MemoryId,
    revision: u64,
    original: [String; 5],
    fields: [InputEditor; 5],
    focused: usize,
    saving: bool,
    scroll: [u16; 5],
    follow_cursor: bool,
    scope: Option<remote::Scope>,
}

impl EditState {
    fn new(view: &ConfessionView) -> Self {
        let c = &view.confession;
        Self::fields(
            c.id.clone(),
            view.revision,
            [
                &c.trigger,
                &c.rule_violated,
                &c.what_i_did,
                &c.why,
                &c.mitigation,
            ],
            None,
        )
    }

    fn fields(id: MemoryId, revision: u64, text: [&str; 5], scope: Option<remote::Scope>) -> Self {
        let fields = std::array::from_fn(|index| {
            let mut editor = InputEditor::default();
            editor.insert_str(text[index]);
            editor
        });
        Self {
            id,
            revision,
            original: text.map(ToOwned::to_owned),
            fields,
            focused: 0,
            saving: false,
            scroll: [0; 5],
            follow_cursor: true,
            scope,
        }
    }

    fn values(&self) -> ConfessionFields {
        ConfessionFields {
            trigger: self.fields[0].buf().to_owned(),
            rule_violated: self.fields[1].buf().to_owned(),
            what_i_did: self.fields[2].buf().to_owned(),
            why: self.fields[3].buf().to_owned(),
            mitigation: self.fields[4].buf().to_owned(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HoverTarget {
    Action(&'static str),
    Tab(usize),
    Row(usize),
    Details(usize),
    Search,
    Field(usize),
}

#[derive(Clone)]
struct ArchiveConfirm {
    id: MemoryId,
    base_revision: u64,
    trigger: Arc<str>,
    scope: Option<remote::Scope>,
}

pub struct KnowledgePanelContent {
    state: Arc<Mutex<KnowledgeState>>,
    filter: RefCell<projection::Filter>,
    details: details::Details,
    feedback_visible: Option<bool>,
    control_tx: Option<crate::ControlSender>,
    tab: usize,
    selected: usize,
    scroll: u32,
    detail_scroll: u16,
    list_rect: Rect,
    detail_rect: Rect,
    body_height: u16,
    visible_rows: usize,
    compact: bool,
    detail_open: bool,
    search: InputEditor,
    search_focused: bool,
    search_scroll: u16,
    edit: Option<EditState>,
    archive_confirm: Option<ArchiveConfirm>,
    selected_proposals: HashSet<MemoryId>,
    show_history: bool,
    tab_rects: [Rect; 3],
    search_rect: Rect,
    search_input_rect: Rect,
    row_rects: Vec<(usize, Rect)>,
    detail_toggle_rects: Vec<(usize, Rect)>,
    action_rects: Vec<(&'static str, Rect)>,
    edit_segment_rects: [Rect; 5],
    edit_text_rects: [Rect; 5],
    hovered: Option<HoverTarget>,
    cursor_on_screen: bool,
    remote_offset: usize,
    remote_detail_offset: usize,
    displayed_catalog: Option<Arc<FlowKnowledgePage>>,
    displayed_review: Option<Arc<KnowledgeOrganizationPage>>,
    remote_review_revision: Option<uuid::Uuid>,
    select_all_remote: bool,
}

impl KnowledgePanelContent {
    pub fn new(
        state: Arc<Mutex<KnowledgeState>>,
        control_tx: Option<crate::ControlSender>,
    ) -> Self {
        Self {
            state,
            filter: Default::default(),
            details: Default::default(),
            feedback_visible: None,
            control_tx,
            tab: 0,
            selected: 0,
            scroll: 0,
            detail_scroll: 0,
            list_rect: Rect::default(),
            detail_rect: Rect::default(),
            body_height: 0,
            visible_rows: 1,
            compact: false,
            detail_open: false,
            search: InputEditor::default(),
            search_focused: false,
            search_scroll: 0,
            edit: None,
            archive_confirm: None,
            selected_proposals: HashSet::new(),
            show_history: false,
            tab_rects: [Rect::default(); 3],
            search_rect: Rect::default(),
            search_input_rect: Rect::default(),
            row_rects: Vec::new(),
            detail_toggle_rects: Vec::new(),
            action_rects: Vec::new(),
            edit_segment_rects: [Rect::default(); 5],
            edit_text_rects: [Rect::default(); 5],
            hovered: None,
            cursor_on_screen: false,
            remote_offset: 0,
            remote_detail_offset: 0,
            displayed_catalog: None,
            displayed_review: None,
            remote_review_revision: None,
            select_all_remote: false,
        }
    }

    fn filtered_indices(&self, state: &KnowledgeState) -> projection::Indices {
        if let Some(remote) = &state.remote {
            if self.tab == 2 {
                let current = self
                    .displayed_review
                    .as_ref()
                    .zip(remote.review.page.as_ref())
                    .is_some_and(|(shown, page)| {
                        Arc::ptr_eq(shown, page)
                            && page.query == self.search.buf()
                            && page.offset == self.remote_offset
                    });
                return projection::Indices::All(if current { state.proposals.len() } else { 0 });
            }
            let count = self
                .displayed_catalog
                .as_ref()
                .zip(remote.catalog.as_ref())
                .filter(|(shown, current)| Arc::ptr_eq(shown, current))
                .map_or(0, |(page, _)| page.rows.len());
            return projection::Indices::All(count);
        }
        self.filter
            .borrow()
            .indices(state, self.tab, self.search.buf())
    }

    fn send(&self, control: TuiControl) {
        if let Some(tx) = &self.control_tx {
            let _ = tx.send(control);
        }
    }

    fn action_label(name: &str) -> &'static str {
        match name {
            "Edit" => "[E]dit",
            "Archive" => "[X] Archive",
            "Confirm Archive" => "[Y] Archive",
            "Cancel Archive" => "[N] Cancel",
            "Archiving…" => "Archiving…",
            "History" => "[H]istory",
            "Organize" => "[O]rganize",
            "Refresh" => "[R]efresh",
            "Reload" => "[⇧R]eload",
            "Previous" => "[[] Prev",
            "Next" => "[]] Next",
            "Earlier detail" => "[{] Detail",
            "More detail" => "[}] Detail",
            "Stop" => "[C]ancel",
            "Select All" => "[S]elect all",
            "Select" => "[Space] Select",
            "Apply" => "[A]pply",
            "Applying…" => "Applying…",
            _ => "",
        }
    }

    fn compact_action_label(name: &str) -> &'static str {
        match name {
            "Edit" => "[E]dit",
            "Archive" => "[X]arc",
            "History" => "[H]ist",
            "Organize" => "[O]rg",
            "Refresh" => "[R]ef",
            "Select All" => "[S] All",
            _ => Self::action_label(name),
        }
    }

    fn hover_at(&self, x: u16, y: u16) -> Option<HoverTarget> {
        let point = (x, y).into();
        if let Some((name, _)) = self
            .action_rects
            .iter()
            .find(|(_, rect)| rect.contains(point))
        {
            return Some(HoverTarget::Action(name));
        }
        if self.edit.is_some() {
            return self
                .edit_segment_rects
                .iter()
                .position(|rect| rect.contains(point))
                .map(HoverTarget::Field);
        }
        if let Some(index) = self.tab_rects.iter().position(|rect| rect.contains(point)) {
            return Some(HoverTarget::Tab(index));
        }
        if self.search_rect.contains(point) {
            return Some(HoverTarget::Search);
        }
        if let Some((index, _)) = self
            .detail_toggle_rects
            .iter()
            .find(|(_, rect)| rect.contains(point))
        {
            return Some(HoverTarget::Details(*index));
        }
        self.row_rects
            .iter()
            .find(|(_, rect)| rect.contains(point))
            .map(|(index, _)| HoverTarget::Row(*index))
    }

    fn action(&mut self, name: &str) {
        if name == "Retry detail" {
            self.details.retry();
            return;
        }
        self.search_focused = false;
        self.clear_geometry();
        if self.state.lock().unwrap().remote.is_some() {
            if self.tab == 2 || name == "Organize" {
                self.organize_remote(name);
            } else {
                self.remote_action(name);
            }
            return;
        }
        if let Some(confirm) = self.archive_confirm.take() {
            match name {
                "Confirm Archive" => {
                    let mut state = self.state.lock().unwrap();
                    state.archiving = true;
                    state.message = "Archiving confession…".into();
                    drop(state);
                    self.send(TuiControl::ArchiveConfession {
                        id: confirm.id,
                        base_revision: confirm.base_revision,
                    });
                }
                "Cancel Archive" => {
                    self.state.lock().unwrap().message = "Archive cancelled".into();
                }
                _ => self.archive_confirm = Some(confirm),
            }
            return;
        }
        let mut state = self.state.lock().unwrap();
        let indices = self.filtered_indices(&state);
        match name {
            "Refresh" => {
                self.filter.borrow_mut().retry();
                self.details.retry();
                state.request_read(self.control_tx.as_ref(), false);
            }
            "Reload" => {
                self.filter.borrow_mut().retry();
                self.details.retry();
                state.request_read(self.control_tx.as_ref(), true);
            }
            "Edit" => {
                if self.tab == 0
                    && let Some(index) = indices.get(self.selected)
                    && let Some(view) = state.confessions.get(index)
                {
                    self.edit = Some(EditState::new(view));
                }
            }
            "Archive" => {
                if self.tab == 0
                    && !state.archiving
                    && let Some(index) = indices.get(self.selected)
                    && let Some(view) = state.confessions.get(index)
                {
                    self.archive_confirm = Some(ArchiveConfirm {
                        id: view.confession.id.clone(),
                        base_revision: view.revision,
                        trigger: view.confession.trigger.as_str().into(),
                        scope: None,
                    });
                    self.detail_open = self.compact;
                    self.detail_scroll = 0;
                }
            }
            "History" => {
                if self.tab == 0
                    && let Some(index) = indices.get(self.selected)
                    && let Some(view) = state.confessions.get(index)
                {
                    let id = view.confession.id.clone();
                    drop(state);
                    self.show_history = !self.show_history;
                    self.detail_open = self.compact;
                    self.detail_scroll = 0;
                    if self.show_history {
                        self.state
                            .lock()
                            .unwrap()
                            .request_history(self.control_tx.as_ref(), id);
                    }
                }
            }
            "Organize" => {
                if state.loading || state.applying || state.archiving {
                    return;
                }
                state.loading = true;
                state.replace_proposals(Vec::new());
                state.message = "Generating suggestions…".into();
                state.organize_request = state.organize_request.wrapping_add(1);
                let request_id = state.organize_request;
                drop(state);
                self.selected_proposals.clear();
                self.tab = 2;
                self.detail_open = false;
                self.selected = 0;
                self.scroll = 0;
                self.detail_scroll = 0;
                self.send(TuiControl::SuggestOrganization { request_id });
            }
            "Stop" => {
                if !state.loading {
                    return;
                }
                state.loading = false;
                state.organize_request = state.organize_request.wrapping_add(1);
                state.message = "Organization cancelled".into();
                drop(state);
                self.send(TuiControl::CancelOrganization);
            }
            "Apply" => {
                if state.applying {
                    return;
                }
                let changes = state
                    .proposals
                    .iter()
                    .filter(|proposal| self.selected_proposals.contains(&proposal.id))
                    .map(|proposal| ConfessionChange::Organized {
                        id: proposal.id.clone(),
                        base_revision: proposal.base_revision,
                        category: proposal.category.clone(),
                        related_ids: proposal.related_ids.clone(),
                        changed_at: chrono::Utc::now(),
                    })
                    .collect::<Vec<_>>();
                if !changes.is_empty() {
                    state.applying = true;
                    state.message = "Applying organization…".into();
                    drop(state);
                    self.send(TuiControl::OrganizeConfessions(changes));
                } else {
                    state.message = "Select suggestions before applying".into();
                }
            }
            "Select All" => {
                let ids = state
                    .proposals
                    .iter()
                    .map(|proposal| proposal.id.clone())
                    .collect::<HashSet<_>>();
                if ids.iter().all(|id| self.selected_proposals.contains(id)) {
                    self.selected_proposals.clear();
                } else {
                    self.selected_proposals = ids;
                }
            }
            "Save" => {
                if let Some(edit) = &mut self.edit
                    && !edit.saving
                {
                    let fields = edit.values();
                    let id = edit.id.clone();
                    let base_revision = edit.revision;
                    edit.saving = true;
                    state.saved_id = None;
                    state.failed_save_id = None;
                    drop(state);
                    self.send(TuiControl::ReviseConfession {
                        id,
                        base_revision,
                        fields,
                    });
                }
            }
            "Select" if self.tab == 2 => {
                if let Some(index) = indices.get(self.selected) {
                    let id = state.proposals[index].id.clone();
                    if !self.selected_proposals.remove(&id) {
                        self.selected_proposals.insert(id);
                    }
                }
            }
            "Cancel" if self.edit.as_ref().is_some_and(|edit| !edit.saving) => self.edit = None,
            _ => {}
        }
    }

    fn clear_geometry(&mut self) {
        self.tab_rects = [Rect::default(); 3];
        self.search_rect = Rect::default();
        self.search_input_rect = Rect::default();
        self.list_rect = Rect::default();
        self.detail_rect = Rect::default();
        self.row_rects.clear();
        self.detail_toggle_rects.clear();
        self.action_rects.clear();
        self.edit_segment_rects = [Rect::default(); 5];
        self.edit_text_rects = [Rect::default(); 5];
        self.hovered = None;
        self.cursor_on_screen = false;
    }

    fn render_editor(&mut self, area: Rect, frame: &mut Frame, animation_frame: u32) {
        self.edit_segment_rects = [Rect::default(); 5];
        self.edit_text_rects = [Rect::default(); 5];
        self.action_rects.clear();
        self.cursor_on_screen = false;
        let Some(edit) = &mut self.edit else {
            return;
        };
        let t = crate::theme::theme();
        let surface = crate::wm::shell::surface_bg(&t);
        frame.render_widget(Block::default().style(Style::default().bg(surface)), area);
        if area.width < 5 || area.height < 10 {
            frame.render_widget(Paragraph::new("Enlarge window to edit memory"), area);
            return;
        }
        let labels = [
            "Trigger",
            "Rule violated",
            "What I did",
            "Why",
            "Mitigation",
        ];
        let changed = labels
            .iter()
            .enumerate()
            .filter_map(|(index, label)| {
                (edit.fields[index].buf() != edit.original[index]).then_some(*label)
            })
            .collect::<Vec<_>>();
        let title = if area.width < 60 {
            format!(
                " Edit · field {}/5 · revision {}",
                edit.focused + 1,
                edit.revision + 1
            )
        } else {
            format!(
                " Edit confession · revision {} · field {}/5",
                edit.revision + 1,
                edit.focused + 1
            )
        };
        frame.render_widget(
            Paragraph::new(title).style(Style::default().fg(t.subtle_fg.into()).bg(surface)),
            Rect::new(area.x, area.y, area.width, 1),
        );
        let body_rows = area.height.saturating_sub(7);
        let visible = (body_rows / 5).clamp(1, 5) as usize;
        let start = edit.focused.saturating_sub(visible - 1);
        let base_rows = body_rows / visible as u16;
        let extra_rows = body_rows % visible as u16;
        let mut y = area.y + 2;
        for (row, index) in (start..start + visible).enumerate() {
            let rows = base_rows + u16::from(row < extra_rows as usize);
            let segment = Rect::new(area.x, y, area.width, rows);
            let text_rect = Rect::new(
                area.x + 2,
                y + 2,
                area.width.saturating_sub(4),
                rows.saturating_sub(3),
            );
            self.edit_segment_rects[index] = segment;
            self.edit_text_rects[index] = text_rect;
            let focused = edit.focused == index;
            let bg = render_record(
                frame,
                segment,
                focused,
                self.hovered == Some(HoverTarget::Field(index)) && !edit.saving,
                &t,
            );
            frame.render_widget(
                Paragraph::new(labels[index]).style(Style::default().fg(t.subtle_fg.into()).bg(bg)),
                Rect::new(text_rect.x, y + 1, text_rect.width, 1),
            );
            let content_width = text_rect.width.max(1) as usize;
            let total_rows = visual_line_count(edit.fields[index].buf(), content_width);
            let cursor_position = focused.then(|| {
                wrapped_cursor_position(
                    edit.fields[index].buf(),
                    edit.fields[index].cursor(),
                    content_width,
                )
            });
            let max_scroll = total_rows
                .max(cursor_position.map_or(0, |(row, _)| row + 1))
                .saturating_sub(text_rect.height as usize);
            if let Some((cursor_row, _)) = cursor_position
                && edit.follow_cursor
            {
                let scroll = edit.scroll[index] as usize;
                if cursor_row < scroll {
                    edit.scroll[index] = cursor_row as u16;
                } else if cursor_row >= scroll + text_rect.height as usize {
                    edit.scroll[index] = cursor_row
                        .saturating_sub(text_rect.height as usize)
                        .saturating_add(1) as u16;
                }
            }
            edit.scroll[index] = edit.scroll[index].min(max_scroll as u16);
            frame.render_widget(
                Paragraph::new(edit.fields[index].buf())
                    .wrap(Wrap { trim: false })
                    .scroll((edit.scroll[index], 0))
                    .style(Style::default().fg(t.tinted_fg.into()).bg(bg)),
                text_rect,
            );
            if let Some((cursor_row, cursor_col)) = cursor_position.filter(|_| !edit.saving) {
                let visible_row = cursor_row.saturating_sub(edit.scroll[index] as usize);
                if cursor_row >= edit.scroll[index] as usize
                    && visible_row < text_rect.height as usize
                    && cursor_col < text_rect.width as usize
                {
                    frame.set_cursor_position((
                        text_rect.x + cursor_col as u16,
                        text_rect.y + visible_row as u16,
                    ));
                    self.cursor_on_screen = true;
                }
            }
            y += rows;
        }
        edit.follow_cursor = false;
        let status = Rect::new(
            area.x + 1,
            area.bottom() - 5,
            area.width.saturating_sub(2),
            1,
        );
        let message = if edit.saving {
            format!("{} Saving", crate::loading::glyph(animation_frame))
        } else {
            let state_message = self.state.lock().unwrap().message.clone();
            if state_message.is_empty() || state_message.contains(" confessions · ") {
                format!(
                    "Changed: {}",
                    if changed.is_empty() {
                        "none".into()
                    } else {
                        changed.join(", ")
                    }
                )
            } else {
                state_message
            }
        };
        frame.render_widget(
            Paragraph::new(crate::width::truncate(&message, status.width as usize))
                .style(Style::default().fg(t.subtle_fg.into()).bg(surface)),
            status,
        );
        let button_width = area.width.saturating_sub(2) / 2;
        for (name, shortcut, rect) in [
            (
                "Save",
                "Enter",
                Rect::new(area.x, status.bottom(), button_width, 3),
            ),
            (
                "Cancel",
                "Esc",
                Rect::new(
                    area.x + button_width + 2,
                    status.bottom(),
                    area.width - button_width - 2,
                    3,
                ),
            ),
        ] {
            render_action(
                frame,
                rect,
                &Action {
                    label: name,
                    shortcut,
                    hovered: self.hovered == Some(HoverTarget::Action(name)),
                    disabled: edit.saving,
                    ..Default::default()
                },
                &t,
            );
            if !edit.saving {
                self.action_rects.push((name, rect));
            }
        }
        let help = if area.width < 29 {
            "Tab fields · ⇧↵ newline"
        } else if area.width < 48 {
            "Tab field · Shift+↵ newline"
        } else {
            "Tab/Shift+Tab fields · Shift+Enter newline"
        };
        frame.render_widget(
            Paragraph::new(help).style(Style::default().fg(t.subtle_fg.into()).bg(surface)),
            Rect::new(
                area.x + 1,
                area.bottom() - 1,
                area.width.saturating_sub(2),
                1,
            ),
        );
    }

    fn sync_edit_result(&mut self) {
        let Some(id) = self.edit.as_ref().map(|edit| edit.id.clone()) else {
            return;
        };
        let mut state = self.state.lock().unwrap();
        if state.saved_id.as_ref() == Some(&id) {
            self.edit = None;
            state.saved_id = None;
        } else if state.failed_save_id.as_ref() == Some(&id) {
            if let Some(edit) = &mut self.edit {
                edit.saving = false;
            }
            state.failed_save_id = None;
        }
    }
}

impl WindowComponent for KnowledgePanelContent {
    fn bind_controls(&mut self, controls: Option<crate::ControlSender>) {
        self.state.lock().unwrap().bind_remote(controls.as_ref());
        self.control_tx = controls;
    }

    fn retains_control_operation(&self) -> bool {
        let state = self.state.lock().unwrap();
        self.edit.as_ref().is_some_and(|edit| {
            edit.saving
                && state.saved_id.as_ref() != Some(&edit.id)
                && state.failed_save_id.as_ref() != Some(&edit.id)
        })
    }

    fn has_active_animation(&self) -> bool {
        if self.feedback_visible == Some(false) {
            return false;
        }
        if let Some(edit) = &self.edit {
            return edit.saving;
        }
        let state = self.state.lock().unwrap();
        (self.detail_rect.height > 0 && self.details.is_pending())
            || self.filter.borrow().is_pending()
            || state.read_request.is_some()
            || state.loading
            || state.applying
            || state.archiving
            || state.remote.as_ref().is_some_and(|remote| {
                remote.pending.is_some()
                    || remote.saving.is_some()
                    || (self.tab == 2
                        && (remote.review.pending.is_some() || remote.review.watching()))
            })
            || (self.tab == 0 && self.show_history && state.history_request.is_some())
    }

    fn render_content(&mut self, area: Rect, frame: &mut Frame, ctx: &RenderCtx) -> Vec<HitRegion> {
        let width = area.width.saturating_sub(4).min(112);
        let top = u16::from(area.height >= 22);
        let area = Rect::new(
            area.x + area.width.saturating_sub(width) / 2,
            area.y + top,
            width,
            area.height.saturating_sub(top * 2),
        );
        let hovered = self.hovered;
        self.clear_geometry();
        self.hovered = hovered;
        self.feedback_visible = Some(area.width >= 25 && area.height >= 13);
        if self.feedback_visible == Some(false) {
            frame.render_widget(Paragraph::new("Enlarge window to edit memory"), area);
            return Vec::new();
        }
        self.sync_edit_result();
        if self.edit.is_some() {
            self.render_editor(area, frame, ctx.animation_frame);
            return Vec::new();
        }
        let state = self.state.clone();
        let mut state = state.lock().unwrap();
        let is_remote = state.remote.is_some();
        let t = crate::theme::theme();
        let surface = crate::wm::shell::surface_bg(&t);
        frame.render_widget(Block::default().style(Style::default().bg(surface)), area);
        self.compact = area.width < 84;
        if !self.compact {
            self.detail_open = false;
        }
        let mut tab_names = if area.width < 44 {
            ["Memory", "Rules", "Suggest"]
        } else {
            ["Confessions", "Rules", "Suggestions"]
        };
        if self.compact && self.detail_open {
            tab_names[self.tab] = "‹ List";
        }
        let tab_count = 3;
        let tab_width = area.width.saturating_sub((tab_count - 1) as u16) / tab_count as u16;
        for (index, name) in tab_names.into_iter().take(tab_count).enumerate() {
            let x = area.x + index as u16 * (tab_width + 1);
            let rect = Rect::new(
                x,
                area.y,
                if index + 1 == tab_count {
                    area.right() - x
                } else {
                    tab_width
                },
                3,
            );
            self.tab_rects[index] = rect;
            render_action(
                frame,
                rect,
                &Action {
                    label: name,
                    focused: self.tab == index,
                    hovered: self.hovered == Some(HoverTarget::Tab(index)),
                    ..Default::default()
                },
                &t,
            );
        }
        let search_rows = u16::from(!(self.compact && self.detail_open));
        self.search_rect = Rect::new(area.x, area.y + 3, area.width, search_rows);
        self.search_input_rect = Rect::new(
            area.x + 12,
            area.y + 3,
            area.width.saturating_sub(14),
            search_rows,
        );
        let search_bg = if self.search_focused {
            crate::theme::ThemeColor::new(surface).lerp(t.accent, 0.12)
        } else if self.hovered == Some(HoverTarget::Search) {
            crate::theme::ThemeColor::new(surface).lerp(t.work_hover_bg, 0.45)
        } else {
            surface
        };
        frame.render_widget(
            Block::default().style(Style::default().bg(search_bg)),
            self.search_rect,
        );
        frame.render_widget(
            Paragraph::new("  Search /")
                .style(Style::default().fg(t.subtle_fg.into()).bg(search_bg)),
            Rect::new(area.x, self.search_rect.y, 12, search_rows),
        );
        let search_width = self.search_input_rect.width.max(1) as usize;
        if self.search_focused {
            let col = self.search.cursor_display_col();
            if col < self.search_scroll as usize {
                self.search_scroll = col as u16;
            } else if col >= self.search_scroll as usize + search_width {
                self.search_scroll = col.saturating_sub(search_width - 1) as u16;
            }
            frame.set_cursor_position((
                self.search_input_rect.x + (col - self.search_scroll as usize) as u16,
                self.search_input_rect.y,
            ));
            self.cursor_on_screen = true;
        } else {
            self.search_scroll = 0;
        }
        frame.render_widget(
            Paragraph::new(crate::width::trim_display_offset(
                self.search.buf(),
                self.search_scroll as usize,
                search_width,
            ))
            .style(Style::default().fg(t.tinted_fg.into()).bg(search_bg)),
            self.search_input_rect,
        );
        let hint_rows = u16::from(area.height >= 20);
        let hint = if self.compact && self.detail_open {
            " Esc list · ↑/↓ scroll · PgUp/PgDn page"
        } else if self.tab == 2 {
            " ←/→ tabs · ↑/↓ rows · PgUp/PgDn page · Space select"
        } else {
            " ←/→ tabs · ↑/↓ rows · PgUp/PgDn page · u/d detail"
        };
        frame.render_widget(
            Paragraph::new(hint).style(Style::default().fg(t.subtle_fg.into()).bg(surface)),
            Rect::new(area.x, area.y + 3 + search_rows, area.width, hint_rows),
        );
        let review_visible = is_remote && self.tab == 2;
        let (indices, remote_detail) = if review_visible {
            (self.prepare_review(&mut state), None)
        } else if let Some(remote) = &mut state.remote {
            self.prepare_remote(remote)
        } else {
            (
                self.filter
                    .borrow_mut()
                    .update(&state, self.tab, self.search.buf()),
                None,
            )
        };
        let actions: &[&str] = if self.archive_confirm.is_some() {
            &["Confirm Archive", "Cancel Archive"]
        } else if review_visible {
            match self.displayed_review.as_ref().map(|page| &page.outcome) {
                Some(KnowledgeOrganizationOutcome::Generating { .. }) => &["Stop"],
                Some(KnowledgeOrganizationOutcome::Applying) => &["Applying…"],
                Some(KnowledgeOrganizationOutcome::Review { .. }) => &[
                    "Select All",
                    "Apply",
                    "Organize",
                    "Refresh",
                    "Previous",
                    "Next",
                ],
                _ => &["Organize", "Refresh"],
            }
        } else if is_remote {
            match (self.tab, self.compact && self.detail_open) {
                (0, true) => &[
                    "Edit",
                    "Archive",
                    "History",
                    "Earlier detail",
                    "More detail",
                    "Refresh",
                    "Organize",
                ],
                (0, false) => &[
                    "Edit",
                    "Archive",
                    "History",
                    "Refresh",
                    "Organize",
                    "Previous",
                    "Next",
                    "Earlier detail",
                    "More detail",
                ],
                (_, true) => &["Reload", "Refresh"],
                _ => &["Reload", "Refresh", "Previous", "Next"],
            }
        } else if self.compact && self.detail_open {
            match self.tab {
                0 if state.archiving => &["Archiving…", "History"],
                0 => &["Edit", "Archive", "History"],
                1 => &["Reload", "Refresh"],
                _ if state.loading => &["Stop"],
                _ if state.applying => &["Applying…"],
                _ => &["Select", "Apply"],
            }
        } else if state.archiving && self.tab == 0 {
            &["Archiving…", "History", "Organize", "Refresh"]
        } else {
            match self.tab {
                0 => &["Edit", "Archive", "History", "Organize", "Refresh"],
                1 => &["Reload", "Refresh"],
                _ if state.loading => &["Stop"],
                _ if state.applying => &["Applying…"],
                _ => &["Select All", "Apply", "Organize", "Refresh"],
            }
        };
        let mut buttons = Vec::new();
        let mut button_x = 0;
        let mut button_y = 0;
        for &name in actions {
            let label = if area.width < 65 {
                Self::compact_action_label(name)
            } else {
                Self::action_label(name)
            };
            let width = (crate::width::width(label) as u16 + 2).min(area.width);
            if button_x > 0 && button_x + width > area.width {
                button_x = 0;
                button_y += 4;
            }
            buttons.push((
                name,
                label,
                Rect::new(area.x + button_x, button_y, width, 3),
            ));
            button_x += width + 1;
        }
        let footer_height = button_y + 4;
        let body_y = area.y + 3 + search_rows + hint_rows;
        let body_height = area
            .height
            .saturating_sub(3 + search_rows + hint_rows + footer_height);
        let stacked = self.compact;
        let list_width = if stacked {
            area.width
        } else {
            area.width * 2 / 5
        };
        let list_height = if self.compact && self.detail_open {
            0
        } else if stacked {
            (body_height / 2 / 3 * 3).max(3).min(body_height)
        } else {
            body_height
        };
        let list_area = Rect::new(area.x, body_y, list_width, list_height);
        self.list_rect = list_area;
        let detail_area = if list_height == 0 {
            Rect::new(
                area.x + 2,
                body_y,
                area.width.saturating_sub(4),
                body_height,
            )
        } else if stacked {
            Rect::new(
                area.x + 2,
                list_area.bottom() + 1,
                area.width.saturating_sub(4),
                body_height.saturating_sub(list_height + 1),
            )
        } else {
            Rect::new(
                list_area.right() + 3,
                body_y + 1,
                area.width.saturating_sub(list_width + 5),
                body_height.saturating_sub(2),
            )
        };
        self.detail_rect = detail_area;
        self.body_height = detail_area.height;
        let row_height = if stacked { 3 } else { 4 };
        self.visible_rows = (list_area.height / row_height).max(1) as usize;
        self.selected = self.selected.min(indices.len().saturating_sub(1));
        self.scroll = self
            .scroll
            .min(indices.len().saturating_sub(self.visible_rows) as u32);
        if self.selected < self.scroll as usize {
            self.scroll = self.selected as u32;
        } else if self.selected >= self.scroll as usize + self.visible_rows {
            self.scroll = self.selected.saturating_sub(self.visible_rows - 1) as u32;
        }
        for (row, index) in indices
            .iter()
            .enumerate()
            .skip(self.scroll as usize)
            .take((list_area.height / row_height) as usize)
        {
            let (label, metadata) =
                if let Some(catalog) = self.displayed_catalog.as_ref().filter(|_| self.tab != 2) {
                    let row = &catalog.rows[index];
                    let label = if self.tab == 1 {
                        row.id.clone()
                    } else {
                        row.title.clone()
                    };
                    let metadata = if self.tab == 1 {
                        format!("{} · {}", row.scope, row.title)
                    } else {
                        row.scope.clone()
                    };
                    (label, metadata)
                } else {
                    match self.tab {
                        0 => {
                            let view = &state.confessions[index];
                            (
                                view.confession.trigger.clone(),
                                format!(
                                    "{} · {}",
                                    view.category.as_deref().unwrap_or("Uncategorized"),
                                    view.confession.created_at.format("%Y-%m-%d")
                                ),
                            )
                        }
                        1 => {
                            let rule = &state.rules[index];
                            (
                                rule.name.clone(),
                                format!("{} · {}", rule.scope, rule.description),
                            )
                        }
                        _ => {
                            let proposal = &state.proposals[index];
                            let trigger = state
                                .confessions
                                .iter()
                                .find(|view| view.confession.id == proposal.id)
                                .map(|view| view.confession.trigger.as_str())
                                .unwrap_or_else(|| {
                                    if proposal.title.is_empty() {
                                        "Unknown confession"
                                    } else {
                                        &proposal.title
                                    }
                                });
                            (
                                format!(
                                    "{} {}",
                                    if self.select_all_remote
                                        != self.selected_proposals.contains(&proposal.id)
                                    {
                                        "[x]"
                                    } else {
                                        "[ ]"
                                    },
                                    trigger
                                ),
                                proposal.category.clone(),
                            )
                        }
                    }
                };
            let rect = Rect::new(
                list_area.x,
                list_area.y + (row - self.scroll as usize) as u16 * row_height,
                list_area.width,
                row_height.min(list_area.height),
            );
            let bg = render_record(
                frame,
                rect,
                row == self.selected,
                self.hovered == Some(HoverTarget::Row(row)),
                &t,
            );
            let text = Rect::new(
                rect.x + 2,
                rect.y + 1,
                rect.width.saturating_sub(if stacked { 7 } else { 4 }),
                1,
            );
            frame.render_widget(
                Paragraph::new(crate::width::truncate(
                    &label.replace('\n', " "),
                    text.width as usize,
                ))
                .style(Style::default().fg(t.tinted_fg.into()).bg(bg)),
                text,
            );
            if row_height == 4 {
                frame.render_widget(
                    Paragraph::new(crate::width::truncate(
                        &metadata.replace('\n', " "),
                        text.width as usize,
                    ))
                    .style(Style::default().fg(t.subtle_fg.into()).bg(bg)),
                    Rect::new(text.x, text.y + 1, text.width, 1),
                );
            }
            if stacked {
                let toggle = Rect::new(
                    rect.right().saturating_sub(4),
                    rect.y,
                    4.min(rect.width),
                    rect.height,
                );
                render_action(
                    frame,
                    toggle,
                    &Action {
                        label: "›",
                        hovered: self.hovered == Some(HoverTarget::Details(row)),
                        ..Default::default()
                    },
                    &t,
                );
                self.detail_toggle_rects.push((row, toggle));
            }
            self.row_rects.push((row, rect));
        }
        let remote_state = state.remote.as_ref();
        let pending = remote_state.is_some_and(|remote| {
            remote.pending.is_some()
                || remote.saving.is_some()
                || (review_visible && remote.review.pending.is_some())
        });
        let detail_ready = remote_detail
            .as_ref()
            .and_then(|detail| detail.confession.as_ref());
        let editable = detail_ready.is_some_and(|confession| confession.fields.is_some());
        let (detail_offset, detail_count, detail_total) = remote_detail
            .as_ref()
            .and_then(|page| {
                if self.show_history {
                    page.history
                        .as_ref()
                        .map(|h| (h.offset, h.entries.len(), h.total))
                } else {
                    page.confession
                        .as_ref()
                        .and_then(|c| c.related.as_ref())
                        .map(|r| (r.offset, r.rows.len(), r.total))
                }
            })
            .unwrap_or_default();
        let request = details::Request::capture(
            &state,
            self.tab,
            (!is_remote || review_visible)
                .then(|| indices.get(self.selected))
                .flatten(),
            self.show_history,
            self.archive_confirm.as_ref(),
            self.filter.borrow().is_pending(),
        );
        let remote_error =
            remote_state.and_then(|remote| remote.error.as_ref().map(|(_, error)| error.as_str()));
        let request = if is_remote && !review_visible {
            request.remote(remote_detail.clone(), pending, remote_error)
        } else {
            request
        };
        if let Some(retry) = self.details.render(
            frame,
            detail_area,
            ctx,
            request,
            &mut self.detail_scroll,
            self.hovered == Some(HoverTarget::Action("Retry detail")),
        ) {
            self.action_rects.push(("Retry detail", retry));
        }
        let status = Rect::new(
            area.x + 1,
            area.bottom() - footer_height,
            area.width.saturating_sub(2),
            1,
        );
        let filter_error = self.filter.borrow().error().map(str::to_owned);
        let status_text = if review_visible {
            let remote = remote_state.unwrap();
            let status = remote.review.status(remote.catalog.as_deref());
            if pending || remote.review.watching() {
                format!("{} {status}", crate::loading::glyph(ctx.animation_frame))
            } else {
                status
            }
        } else if is_remote {
            if pending {
                format!(
                    "{} Loading from Host…",
                    crate::loading::glyph(ctx.animation_frame)
                )
            } else if let Some(error) = remote_error {
                format!("{error} · Refresh to retry")
            } else if let Some(page) = &self.displayed_catalog {
                let current = if page.rows.is_empty() {
                    0
                } else {
                    page.offset + self.selected + 1
                };
                format!("{current} / {} · {}", page.total, state.message)
            } else {
                state.message.clone()
            }
        } else if state.read_request.is_some()
            || self.filter.borrow().is_pending()
            || (self.detail_rect.height > 0 && self.details.is_pending())
        {
            format!(
                "{} {}",
                crate::loading::glyph(ctx.animation_frame),
                if state.confessions.is_empty() && state.rules.is_empty() {
                    "Loading"
                } else {
                    "Updating"
                }
            )
        } else if let Some(error) = filter_error {
            format!("{error} · Refresh to retry")
        } else {
            format!(
                "{} / {} · {}",
                if indices.is_empty() {
                    0
                } else {
                    self.selected + 1
                },
                indices.len(),
                state.message
            )
        };
        let status_text = if state.read_request.is_none()
            && !self.filter.borrow().is_pending()
            && !self.details.is_pending()
            && (state.loading
                || state.applying
                || state.archiving
                || (self.show_history && state.history_request.is_some()))
        {
            format!(
                "{} {status_text}",
                crate::loading::glyph(ctx.animation_frame)
            )
        } else {
            status_text
        };
        frame.render_widget(
            Paragraph::new(crate::width::truncate(&status_text, status.width as usize))
                .style(Style::default().fg(t.subtle_fg.into()).bg(surface)),
            status,
        );
        for (name, label, mut rect) in buttons {
            rect.y += status.bottom();
            let disabled = if review_visible {
                let review = self.displayed_review.as_ref();
                pending
                    || match name {
                        "Previous" => review.is_none_or(|page| page.offset == 0),
                        "Next" => !review.is_some_and(|page| {
                            matches!(&page.outcome,
                        KnowledgeOrganizationOutcome::Review { matches, rows, .. }
                        if !rows.is_empty() && page.offset + rows.len() < *matches)
                        }),
                        "Apply" => !review.is_some_and(|page| {
                            matches!(&page.outcome,
                        KnowledgeOrganizationOutcome::Review { total, .. }
                        if if self.select_all_remote { *total > self.selected_proposals.len() }
                           else { !self.selected_proposals.is_empty() })
                        }),
                        "Applying…" => true,
                        _ => false,
                    }
            } else if is_remote {
                pending
                    || match name {
                        "Edit" => !editable,
                        "Archive" => detail_ready.is_none(),
                        "History" => indices.is_empty(),
                        "Reload" => self
                            .displayed_catalog
                            .as_ref()
                            .is_none_or(|page| page.store.is_none()),
                        "Previous" => self
                            .displayed_catalog
                            .as_ref()
                            .is_none_or(|page| page.offset == 0),
                        "Next" => self.displayed_catalog.as_ref().is_none_or(|page| {
                            page.rows.is_empty() || page.offset + page.rows.len() >= page.total
                        }),
                        "Earlier detail" => detail_offset == 0,
                        "More detail" => detail_offset + detail_count >= detail_total,
                        _ => false,
                    }
            } else {
                matches!(name, "Applying…" | "Archiving…")
                    || (state.read_request.is_some() && matches!(name, "Refresh" | "Reload"))
                    || (indices.is_empty() && matches!(name, "Edit" | "Archive" | "History"))
            };
            render_action(
                frame,
                rect,
                &Action {
                    label,
                    hovered: self.hovered == Some(HoverTarget::Action(name)),
                    disabled,
                    ..Default::default()
                },
                &t,
            );
            if !disabled {
                self.action_rects.push((name, rect));
            }
        }
        Vec::new()
    }

    fn handle_event(&mut self, event: &WmEvent, _ctx: &mut EventCtx) -> WmEventResult {
        let is_remote = self.state.lock().unwrap().remote.is_some();
        if self.edit.is_none()
            && !self.search_focused
            && self.detail_rect.height > 0
            && self.details.error().is_some()
            && matches!(event, WmEvent::Key(KeyAction::Char('r' | 'R')))
        {
            self.details.retry();
            return WmEventResult::Consumed(Vec::new());
        }
        if let WmEvent::Paste(text) = event {
            if let Some(edit) = &mut self.edit {
                if !edit.saving {
                    edit.fields[edit.focused].paste_multiline(text);
                    edit.follow_cursor = true;
                }
                return WmEventResult::Consumed(Vec::new());
            }
            if self.search_focused {
                self.search.paste_single_line(text);
                self.selected = 0;
                self.scroll = 0;
                self.detail_scroll = 0;
                self.remote_offset = 0;
                self.remote_detail_offset = 0;
                self.clear_geometry();
                return WmEventResult::Consumed(Vec::new());
            }
        }
        if let WmEvent::Mouse(mouse) = event
            && matches!(mouse.kind, MouseEventKind::Moved)
        {
            self.hovered = self.hover_at(mouse.column, mouse.row);
            return if self.hovered.is_some() {
                WmEventResult::Consumed(Vec::new())
            } else {
                WmEventResult::Ignored
            };
        }
        if let WmEvent::Mouse(mouse) = event
            && matches!(
                mouse.kind,
                MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
            )
        {
            let down = matches!(mouse.kind, MouseEventKind::ScrollDown);
            if let Some(edit) = &mut self.edit {
                if let Some(index) = self
                    .edit_segment_rects
                    .iter()
                    .position(|rect| rect.contains((mouse.column, mouse.row).into()))
                {
                    let rect = self.edit_text_rects[index];
                    let max_scroll =
                        visual_line_count(edit.fields[index].buf(), rect.width.max(1) as usize)
                            .saturating_sub(rect.height as usize) as u16;
                    edit.scroll[index] = if down {
                        edit.scroll[index].saturating_add(2).min(max_scroll)
                    } else {
                        edit.scroll[index].saturating_sub(2)
                    };
                    edit.follow_cursor = false;
                }
                return WmEventResult::Consumed(Vec::new());
            }
            if self.detail_rect.contains((mouse.column, mouse.row).into()) {
                self.detail_scroll = if down {
                    self.detail_scroll.saturating_add(3)
                } else {
                    self.detail_scroll.saturating_sub(3)
                };
            } else if self.list_rect.contains((mouse.column, mouse.row).into())
                && self.archive_confirm.is_none()
            {
                let total = {
                    let state = self.state.lock().unwrap();
                    self.filtered_indices(&state).len()
                };
                self.scroll = if down {
                    self.scroll
                        .saturating_add(3)
                        .min(total.saturating_sub(self.visible_rows) as u32)
                } else {
                    self.scroll.saturating_sub(3)
                };
                self.selected = self.scroll as usize;
                self.show_history = false;
                self.detail_scroll = 0;
                self.row_rects.clear();
                self.detail_toggle_rects.clear();
            }
            return WmEventResult::Consumed(Vec::new());
        }
        if let WmEvent::Mouse(mouse) = event
            && matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
        {
            if let Some((name, _)) = self
                .action_rects
                .iter()
                .find(|(_, rect)| rect.contains((mouse.column, mouse.row).into()))
            {
                let name = *name;
                self.action(name);
                return WmEventResult::Consumed(Vec::new());
            }
            if let Some(edit) = &mut self.edit {
                if edit.saving {
                    return WmEventResult::Consumed(Vec::new());
                }
                if let Some(index) = self
                    .edit_segment_rects
                    .iter()
                    .position(|rect| rect.contains((mouse.column, mouse.row).into()))
                {
                    edit.focused = index;
                    let rect = self.edit_text_rects[index];
                    if rect.contains((mouse.column, mouse.row).into()) {
                        let row =
                            mouse.row.saturating_sub(rect.y) as usize + edit.scroll[index] as usize;
                        let col = mouse.column.saturating_sub(rect.x) as usize;
                        let pos = cursor_from_wrapped(
                            edit.fields[index].buf(),
                            row,
                            col,
                            rect.width.max(1) as usize,
                        );
                        edit.fields[index].set_cursor(pos);
                    }
                    edit.follow_cursor = true;
                    return WmEventResult::Consumed(Vec::new());
                }
            } else {
                if self.archive_confirm.is_some() {
                    return WmEventResult::Consumed(Vec::new());
                }
                if let Some(index) = self
                    .tab_rects
                    .iter()
                    .position(|rect| rect.contains((mouse.column, mouse.row).into()))
                {
                    self.tab = index;
                    self.remote_offset = 0;
                    self.remote_detail_offset = 0;
                    self.detail_open = false;
                    self.selected = 0;
                    self.scroll = 0;
                    self.search_focused = false;
                    self.show_history = false;
                    self.detail_scroll = 0;
                    self.clear_geometry();
                    return WmEventResult::Consumed(Vec::new());
                }
                if self.search_rect.contains((mouse.column, mouse.row).into()) {
                    self.search_focused = true;
                    if self
                        .search_input_rect
                        .contains((mouse.column, mouse.row).into())
                    {
                        let col = mouse.column.saturating_sub(self.search_input_rect.x) as usize
                            + self.search_scroll as usize;
                        self.search.set_cursor_by_display(0, col as u16);
                    }
                    return WmEventResult::Consumed(Vec::new());
                }
                if let Some((row, _)) = self
                    .detail_toggle_rects
                    .iter()
                    .find(|(_, rect)| rect.contains((mouse.column, mouse.row).into()))
                {
                    if is_remote
                        && self
                            .filtered_indices(&self.state.lock().unwrap())
                            .get(*row)
                            .is_none()
                    {
                        return WmEventResult::Consumed(Vec::new());
                    }
                    self.selected = *row;
                    self.detail_open = true;
                    self.detail_scroll = 0;
                    self.show_history = false;
                    self.remote_detail_offset = 0;
                    self.search_focused = false;
                    self.clear_geometry();
                    return WmEventResult::Consumed(Vec::new());
                }
                if let Some((row, _)) = self
                    .row_rects
                    .iter()
                    .find(|(_, rect)| rect.contains((mouse.column, mouse.row).into()))
                {
                    if is_remote
                        && self
                            .filtered_indices(&self.state.lock().unwrap())
                            .get(*row)
                            .is_none()
                    {
                        return WmEventResult::Consumed(Vec::new());
                    }
                    if self.selected != *row || self.show_history {
                        self.detail_scroll = 0;
                    }
                    self.selected = *row;
                    self.show_history = false;
                    self.remote_detail_offset = 0;
                    self.search_focused = false;
                    if self.tab == 2 && is_remote {
                        self.organize_remote("Select");
                    } else if self.tab == 2 {
                        let state = self.state.lock().unwrap();
                        if let Some(index) = self.filtered_indices(&state).get(self.selected) {
                            let id = state.proposals[index].id.clone();
                            if !self.selected_proposals.remove(&id) {
                                self.selected_proposals.insert(id);
                            }
                        }
                    }
                    return WmEventResult::Consumed(Vec::new());
                }
                self.search_focused = false;
            }
        }
        let WmEvent::Key(action) = event else {
            return WmEventResult::Ignored;
        };
        if let Some(edit) = &mut self.edit {
            if edit.saving {
                return WmEventResult::Consumed(Vec::new());
            }
            match action {
                KeyAction::Escape => {
                    self.edit = None;
                    self.clear_geometry();
                }
                KeyAction::Tab => {
                    edit.focused = (edit.focused + 1) % 5;
                    edit.follow_cursor = true;
                }
                KeyAction::BackTab => {
                    edit.focused = (edit.focused + 4) % 5;
                    edit.follow_cursor = true;
                }
                KeyAction::Submit => self.action("Save"),
                KeyAction::HistoryUp => {
                    edit.fields[edit.focused].move_line_up_visual(
                        self.edit_text_rects[edit.focused].width.max(1) as usize,
                    );
                    edit.follow_cursor = true;
                }
                KeyAction::HistoryDown => {
                    edit.fields[edit.focused].move_line_down_visual(
                        self.edit_text_rects[edit.focused].width.max(1) as usize,
                    );
                    edit.follow_cursor = true;
                }
                KeyAction::PageUp | KeyAction::PageDown => {
                    let rect = self.edit_text_rects[edit.focused];
                    for _ in 0..rect.height.max(1) {
                        if *action == KeyAction::PageUp {
                            edit.fields[edit.focused]
                                .move_line_up_visual(rect.width.max(1) as usize);
                        } else {
                            edit.fields[edit.focused]
                                .move_line_down_visual(rect.width.max(1) as usize);
                        }
                    }
                    edit.follow_cursor = true;
                }
                _ => {
                    if edit.fields[edit.focused].handle_key(action) {
                        edit.follow_cursor = true;
                    }
                }
            }
            return WmEventResult::Consumed(Vec::new());
        }
        if self.search_focused {
            match action {
                KeyAction::Escape | KeyAction::Submit => self.search_focused = false,
                KeyAction::Newline => {}
                _ => {
                    if self.search.handle_key(action) {
                        self.selected = 0;
                        self.scroll = 0;
                        self.detail_scroll = 0;
                        self.remote_offset = 0;
                        self.remote_detail_offset = 0;
                        self.row_rects.clear();
                        self.detail_toggle_rects.clear();
                    }
                }
            }
            return WmEventResult::Consumed(Vec::new());
        }
        if self.archive_confirm.is_some() {
            match action {
                KeyAction::Char('y') | KeyAction::Submit => self.action("Confirm Archive"),
                KeyAction::Char('n') | KeyAction::Escape => self.action("Cancel Archive"),
                KeyAction::HistoryUp => {
                    self.detail_scroll = self.detail_scroll.saturating_sub(1);
                }
                KeyAction::HistoryDown => {
                    self.detail_scroll = self.detail_scroll.saturating_add(1);
                }
                KeyAction::PageUp | KeyAction::Char('u') => {
                    self.detail_scroll = self.detail_scroll.saturating_sub(self.body_height.max(1));
                }
                KeyAction::PageDown | KeyAction::Char('d') => {
                    self.detail_scroll = self.detail_scroll.saturating_add(self.body_height.max(1));
                }
                _ => {}
            }
            return WmEventResult::Consumed(Vec::new());
        }
        let total = {
            let state = self.state.lock().unwrap();
            self.filtered_indices(&state).len()
        };
        let old_selected = self.selected;
        match action {
            KeyAction::Submit if self.compact => {
                self.detail_open = !self.detail_open;
                self.detail_scroll = 0;
                self.clear_geometry();
            }
            KeyAction::Escape if self.detail_open => {
                self.detail_open = false;
                self.clear_geometry();
            }
            KeyAction::HistoryUp | KeyAction::Char('k') if self.compact && self.detail_open => {
                self.detail_scroll = self.detail_scroll.saturating_sub(1);
            }
            KeyAction::HistoryDown | KeyAction::Char('j') if self.compact && self.detail_open => {
                self.detail_scroll = self.detail_scroll.saturating_add(1);
            }
            KeyAction::PageUp if self.compact && self.detail_open => {
                self.detail_scroll = self.detail_scroll.saturating_sub(self.body_height.max(1));
            }
            KeyAction::PageDown if self.compact && self.detail_open => {
                self.detail_scroll = self.detail_scroll.saturating_add(self.body_height.max(1));
            }
            KeyAction::HistoryUp | KeyAction::Char('k') => {
                self.selected = self.selected.saturating_sub(1);
                self.show_history = false;
            }
            KeyAction::HistoryDown | KeyAction::Char('j') => {
                self.selected = (self.selected + 1).min(total.saturating_sub(1));
                self.show_history = false;
            }
            KeyAction::PageUp => {
                self.selected = self.selected.saturating_sub(self.visible_rows);
                self.show_history = false;
            }
            KeyAction::PageDown => {
                self.selected = self
                    .selected
                    .saturating_add(self.visible_rows)
                    .min(total.saturating_sub(1));
                self.show_history = false;
            }
            KeyAction::Char('u') => {
                self.detail_scroll = self.detail_scroll.saturating_sub(self.body_height)
            }
            KeyAction::Char('d') => {
                self.detail_scroll = self.detail_scroll.saturating_add(self.body_height)
            }
            KeyAction::Char('/') => {
                self.search_focused = true;
                self.detail_open = false;
                self.clear_geometry();
            }
            KeyAction::Char('e') if self.tab == 0 => self.action("Edit"),
            KeyAction::Char('x') if self.tab == 0 => self.action("Archive"),
            KeyAction::Char('h') if self.tab == 0 => self.action("History"),
            KeyAction::Char('o') => self.action("Organize"),
            KeyAction::Char('[') if is_remote => self.action("Previous"),
            KeyAction::Char(']') if is_remote => self.action("Next"),
            KeyAction::Char('{') if is_remote => self.action("Earlier detail"),
            KeyAction::Char('}') if is_remote => self.action("More detail"),
            KeyAction::Char('c') if self.tab == 2 => self.action("Stop"),
            KeyAction::Char('r') => self.action("Refresh"),
            KeyAction::Char('R') if self.tab == 1 => self.action("Reload"),
            KeyAction::Char('a') if self.tab == 2 => self.action("Apply"),
            KeyAction::Char('s') if self.tab == 2 => self.action("Select All"),
            KeyAction::Char(' ') if self.tab == 2 => self.action("Select"),
            KeyAction::CursorLeft | KeyAction::BackTab => {
                self.tab = self.tab.saturating_sub(1);
                self.remote_offset = 0;
                self.remote_detail_offset = 0;
                self.selected = 0;
                self.detail_open = false;
                self.scroll = 0;
                self.show_history = false;
                self.detail_scroll = 0;
                self.clear_geometry();
            }
            KeyAction::CursorRight | KeyAction::Tab => {
                self.tab = (self.tab + 1).min(2);
                self.remote_offset = 0;
                self.remote_detail_offset = 0;
                self.selected = 0;
                self.detail_open = false;
                self.scroll = 0;
                self.show_history = false;
                self.detail_scroll = 0;
                self.clear_geometry();
            }
            _ => return WmEventResult::Ignored,
        }
        if self.selected < self.scroll as usize {
            self.scroll = self.selected as u32;
        }
        if self.selected >= self.scroll as usize + self.visible_rows {
            self.scroll = (self.selected + 1).saturating_sub(self.visible_rows) as u32;
        }
        if self.selected != old_selected {
            self.detail_scroll = 0;
            self.remote_detail_offset = 0;
            self.row_rects.clear();
            self.detail_toggle_rects.clear();
        }
        WmEventResult::Consumed(Vec::new())
    }

    fn cursor_visible(&self) -> bool {
        self.cursor_on_screen
    }

    fn on_close(&mut self) -> CloseOutcome {
        if self.edit.is_some() {
            CloseOutcome::Block("Discard or save the confession edit first".into())
        } else {
            let mut state = self.state.lock().unwrap();
            if let Some(remote) = &mut state.remote {
                if remote.review.watching() {
                    remote.review.cancel(self.control_tx.as_ref());
                }
            } else if state.loading {
                state.loading = false;
                state.organize_request = state.organize_request.wrapping_add(1);
                drop(state);
                self.send(TuiControl::CancelOrganization);
            }
            CloseOutcome::Close
        }
    }

    fn preferred_size(&self, _viewport: Rect) -> SizeHint {
        SizeHint {
            min: (55, 16),
            max: None,
            preferred: (100, 36),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atman_runtime::memory::Confession;
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent};
    use ratatui::{Terminal, backend::TestBackend};

    fn sample_view() -> ConfessionView {
        ConfessionView {
            confession: Confession {
                id: MemoryId::now(),
                trigger: "initial".into(),
                rule_violated: "rule".into(),
                what_i_did: "did".into(),
                why: "reason".into(),
                mitigation: "fix".into(),
                anchors: Vec::new(),
                created_at: chrono::Utc::now(),
            },
            revision: 0,
            category: None,
            related_ids: Vec::new(),
            archived: false,
        }
    }

    #[test]
    fn knowledge_pending_feedback_has_source_owned_keyboard_and_mouse_retry() {
        let state = Arc::new(Mutex::new(KnowledgeState::default()));
        let (tx, mut incoming) = crate::ControlSender::channel();
        let mut panel = KnowledgePanelContent::new(state.clone(), Some(tx));
        panel.action("Refresh");
        let TuiControl::ListKnowledge { request_id } = incoming.try_recv().unwrap() else {
            panic!("catalog read")
        };
        assert!(panel.has_active_animation());
        let mut terminal = Terminal::new(TestBackend::new(100, 36)).unwrap();
        render_panel(&mut panel, &mut terminal);
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("Loading"));
        assert!(!text.contains("No matching entries"));
        panel.action("Refresh");
        assert!(incoming.try_recv().is_err(), "coalesce pending refresh");
        assert!(state.lock().unwrap().finish_read(Some(request_id)));
        state.lock().unwrap().read_error = Some("read failed".into());
        assert!(!panel.has_active_animation());
        render_panel(&mut panel, &mut terminal);
        let rect = panel
            .action_rects
            .iter()
            .find(|(name, _)| *name == "Refresh")
            .unwrap()
            .1;
        let mut scroll = 0;
        let mut h_scroll = 0;
        let mut context = EventCtx {
            scroll: &mut scroll,
            h_scroll: &mut h_scroll,
        };
        assert!(matches!(
            panel.handle_event(
                &WmEvent::Mouse(MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: rect.x + 1,
                    row: rect.y + 1,
                    modifiers: KeyModifiers::NONE
                }),
                &mut context
            ),
            WmEventResult::Consumed(_)
        ));
        let TuiControl::ListKnowledge { request_id: retry } = incoming.try_recv().unwrap() else {
            panic!("retry read")
        };
        assert_ne!(retry, request_id);
        panel.edit = Some(EditState::new(&sample_view()));
        assert!(
            !panel.has_active_animation(),
            "covered read status does not animate an editor"
        );
        panel.edit.as_mut().unwrap().saving = true;
        assert!(panel.has_active_animation());
        panel.edit = None;
        assert!(state.lock().unwrap().finish_read(Some(retry)));
        assert!(!panel.has_active_animation());
        let view = sample_view();
        state
            .lock()
            .unwrap()
            .replace_catalog(vec![view], Vec::new());
        render_panel(&mut panel, &mut terminal);
        panel.action("History");
        let TuiControl::GetConfessionHistory { request_id, id } = incoming.try_recv().unwrap()
        else {
            panic!("history read")
        };
        assert!(panel.has_active_animation());
        panel.show_history = false;
        assert!(!panel.has_active_animation());
        assert!(state.lock().unwrap().finish_history(request_id, &id));
        panel.show_history = true;
        assert!(!panel.has_active_animation());
        drop(incoming);
        panel.action("Refresh");
        assert!(state.lock().unwrap().read_request.is_none());
        assert!(state.lock().unwrap().read_error.is_some());
    }

    pub(super) fn render_panel(
        panel: &mut KnowledgePanelContent,
        terminal: &mut Terminal<TestBackend>,
    ) {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            render_once(panel, terminal);
            if panel.edit.is_some()
                || (!panel.filter.borrow().is_pending()
                    && (panel.detail_rect.height == 0 || !panel.details.is_pending()))
            {
                break;
            }
            assert!(
                std::time::Instant::now() < until,
                "knowledge preparation did not finish"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    pub(super) fn render_once(
        panel: &mut KnowledgePanelContent,
        terminal: &mut Terminal<TestBackend>,
    ) {
        let empty_index = std::collections::HashMap::new();
        let empty_details = std::collections::HashMap::new();
        let empty_set = std::collections::HashSet::new();
        let resources = std::collections::HashMap::new();
        let prompts = std::collections::HashMap::new();
        let browser = crate::mcp_manager::McpBrowserState {
            tab: crate::mcp_manager::McpBrowserTab::default(),
            content_revision: 0,
            resources: &resources,
            prompts: &prompts,
            remote: None,
            hovered_action: None,
            remove_armed: None,
        };
        terminal
            .draw(|frame| {
                panel.render_content(
                    frame.area(),
                    frame,
                    &RenderCtx {
                        window_id: crate::wm::WindowId(1),
                        snapshots: &[],
                        items: (&[]).into(),
                        item_revisions: &[],
                        handle_index: &empty_index,
                        detached_task_details: &empty_details,
                        task_handle_index: &empty_index,
                        workflow_run_to_panel: &empty_index,
                        task_snapshots_revision: 0,
                        interaction_revision: 0,
                        animation_frame: 0,
                        expanded_tools: &empty_set,
                        activity_nodes: &[],
                        mcp_servers: &[],
                        expanded_mcp_servers: &empty_set,
                        mcp_selected: 0,
                        hovered_mcp_row: &None,
                        mcp_browser: &browser,
                        hovered_history_row: &None,
                    },
                );
            })
            .unwrap();
    }

    #[test]
    fn record_geometry_drives_padding_paging_and_click_selection() {
        let state = Arc::new(Mutex::new(KnowledgeState {
            confessions: (0..20).map(|_| sample_view()).collect(),
            ..Default::default()
        }));
        for (width, height) in [(100, 36), (55, 16), (40, 18), (34, 15)] {
            let mut panel = KnowledgePanelContent::new(state.clone(), None);
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            render_panel(&mut panel, &mut terminal);
            let visible = panel.visible_rows;
            let mut scroll = 0;
            let mut h_scroll = 0;
            let mut ctx = EventCtx {
                scroll: &mut scroll,
                h_scroll: &mut h_scroll,
            };
            panel.handle_event(&WmEvent::Key(KeyAction::PageDown), &mut ctx);
            render_panel(&mut panel, &mut terminal);
            assert_eq!(panel.selected, visible);
            assert!(panel.scroll > 0);
            let row_rects = panel.row_rects.clone();
            assert!(!row_rects.is_empty());
            let selected = panel.selected;
            for (row, rect) in row_rects {
                assert!(rect.height >= 3);
                assert!(panel.list_rect.contains((rect.x, rect.bottom() - 1).into()));
                if row == selected {
                    for y in rect.y..rect.bottom() {
                        assert_eq!(terminal.backend().buffer()[(rect.x, y)].symbol(), "▌");
                    }
                }
                panel.handle_event(
                    &WmEvent::Mouse(MouseEvent {
                        kind: MouseEventKind::Down(MouseButton::Left),
                        column: rect.x + 1,
                        row: rect.bottom() - 1,
                        modifiers: KeyModifiers::NONE,
                    }),
                    &mut ctx,
                );
                assert_eq!(panel.selected, row);
            }
            for (_, rect) in &panel.action_rects {
                assert_eq!(rect.height, 3);
                assert!(rect.right() <= width && rect.bottom() <= height);
            }
            assert!(panel.detail_rect.width >= if panel.compact { width - 8 } else { 30 });
            if panel.compact {
                let (_, toggle) = panel.detail_toggle_rects[0];
                panel.handle_event(
                    &WmEvent::Mouse(MouseEvent {
                        kind: MouseEventKind::Down(MouseButton::Left),
                        column: toggle.x,
                        row: toggle.bottom() - 1,
                        modifiers: KeyModifiers::NONE,
                    }),
                    &mut ctx,
                );
                assert!(panel.detail_open);
                assert!(panel.row_rects.is_empty());
                render_panel(&mut panel, &mut terminal);
                assert!(panel.row_rects.is_empty());
                assert!(panel.search_rect.is_empty());
                assert!(panel.detail_rect.height >= 8);
                assert_eq!(panel.action_rects.len(), 3);
                assert!(
                    panel
                        .action_rects
                        .iter()
                        .all(|(_, rect)| rect.y == panel.action_rects[0].1.y)
                );
                let selected = panel.selected;
                let page = panel.detail_rect.height;
                panel.handle_event(&WmEvent::Key(KeyAction::PageDown), &mut ctx);
                assert_eq!(panel.selected, selected);
                assert_eq!(panel.detail_scroll, page);
                panel.handle_event(&WmEvent::Key(KeyAction::HistoryUp), &mut ctx);
                assert_eq!(panel.detail_scroll, page - 1);
                panel.handle_event(&WmEvent::Key(KeyAction::Escape), &mut ctx);
                assert!(!panel.detail_open);
                render_panel(&mut panel, &mut terminal);
                panel.handle_event(&WmEvent::Key(KeyAction::Submit), &mut ctx);
                assert!(panel.detail_open);
            }
        }
    }

    #[test]
    fn editor_focus_keeps_fields_and_actions_visible_without_stale_targets() {
        for (width, height) in [(100, 36), (55, 16), (40, 18)] {
            let mut view = sample_view();
            view.confession.trigger = "one\ntwo\nthree\nfour\nfive\nsix\nseven".into();
            let state = Arc::new(Mutex::new(KnowledgeState {
                confessions: vec![view].into(),
                ..Default::default()
            }));
            let mut panel = KnowledgePanelContent::new(state, None);
            panel.action("Edit");
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            for focused in 0..5 {
                let edit = panel.edit.as_mut().unwrap();
                edit.focused = focused;
                edit.follow_cursor = true;
                render_panel(&mut panel, &mut terminal);
                assert!(panel.cursor_visible());
                let segment = panel.edit_segment_rects[focused];
                let text = panel.edit_text_rects[focused];
                assert!(segment.height >= 5);
                assert!(text.height >= 2);
                assert!(text.bottom() < segment.bottom());
                assert_eq!(panel.action_rects.len(), 2);
                for (_, rect) in &panel.action_rects {
                    assert_eq!(rect.height, 3);
                    assert!(rect.right() <= width && rect.bottom() <= height);
                }
            }
            panel.action("Cancel");
            assert!(panel.edit.is_none());
            assert!(panel.action_rects.is_empty());
            assert!(panel.edit_segment_rects.iter().all(|rect| rect.is_empty()));
        }
    }

    #[test]
    fn edit_keeps_draft_until_save_ack() {
        let view = sample_view();
        let state = Arc::new(Mutex::new(KnowledgeState {
            confessions: vec![view.clone()].into(),
            ..Default::default()
        }));
        let (tx, mut rx) = crate::ControlSender::channel();
        let mut panel = KnowledgePanelContent::new(state.clone(), Some(tx));
        panel.action("Edit");
        let mut scroll = 0;
        let mut h_scroll = 0;
        let mut ctx = EventCtx {
            scroll: &mut scroll,
            h_scroll: &mut h_scroll,
        };
        panel.handle_event(&WmEvent::Key(KeyAction::Char('!')), &mut ctx);
        panel.action("Save");
        assert!(panel.edit.is_some());
        assert!(panel.retains_control_operation());
        let control = rx.try_recv().unwrap();
        assert!(
            matches!(control, TuiControl::ReviseConfession { fields, .. } if fields.trigger == "initial!")
        );
        assert!(state.lock().unwrap().saved_id.is_none());
        panel.action("Save");
        assert!(rx.try_recv().is_err());
        state.lock().unwrap().failed_save_id = Some(view.confession.id.clone());
        assert!(!panel.retains_control_operation());
        panel.sync_edit_result();
        assert!(panel.edit.as_ref().is_some_and(|edit| !edit.saving));
        panel.action("Save");
        assert!(matches!(
            rx.try_recv(),
            Ok(TuiControl::ReviseConfession { .. })
        ));
        state.lock().unwrap().saved_id = Some(view.confession.id);
        panel.sync_edit_result();
        assert!(panel.edit.is_none());
    }

    #[test]
    fn proposal_row_mouse_click_selects_it() {
        let view = sample_view();
        let id = view.confession.id;
        let state = Arc::new(Mutex::new(KnowledgeState {
            proposals: vec![OrganizationProposal {
                title: "Record".into(),
                id: id.clone(),
                base_revision: 0,
                category: "workflow".into(),
                related_ids: Vec::new(),
                reason: "similar mitigation".into(),
            }]
            .into(),
            ..Default::default()
        }));
        let mut panel = KnowledgePanelContent::new(state, None);
        panel.tab = 2;
        panel.row_rects = vec![(0, Rect::new(1, 2, 20, 1))];
        let event = WmEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 3,
            row: 2,
            modifiers: KeyModifiers::NONE,
        });
        let mut scroll = 0;
        let mut h_scroll = 0;
        let mut ctx = EventCtx {
            scroll: &mut scroll,
            h_scroll: &mut h_scroll,
        };
        assert!(matches!(
            panel.handle_event(&event, &mut ctx),
            WmEventResult::Consumed(_)
        ));
        assert!(panel.selected_proposals.contains(&id));
        panel.action("Select All");
        assert!(panel.selected_proposals.is_empty());
        panel.action("Select All");
        assert!(panel.selected_proposals.contains(&id));
        panel.action("Select");
        assert!(panel.selected_proposals.is_empty());
    }

    #[test]
    fn panel_renders_confessions_and_rules_at_small_and_large_sizes() {
        let state = Arc::new(Mutex::new(KnowledgeState {
            confessions: vec![sample_view()].into(),
            rules: vec![RuleView {
                name: "AGENTS.md".into(),
                description: "project rules".into(),
                scope: "project".into(),
                source: "file".into(),
                source_path: "/project/AGENTS.md".into(),
                content: "Use keyboard and mouse".into(),
            }]
            .into(),
            ..Default::default()
        }));
        let mut panel = KnowledgePanelContent::new(state, None);
        for (width, height) in [(100, 36), (55, 16)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            for tab in 0..3 {
                panel.tab = tab;
                if tab == 2 {
                    panel.state.lock().unwrap().message =
                        "Organization failed: model unavailable".into();
                }
                render_panel(&mut panel, &mut terminal);
                let content = terminal
                    .backend()
                    .buffer()
                    .content()
                    .iter()
                    .map(|cell| cell.symbol())
                    .collect::<String>();
                assert!(content.contains(match tab {
                    0 => "initial",
                    1 => "AGENTS.md",
                    _ => "Organization failed",
                }));
                if tab == 0 {
                    assert!(content.contains("[E]dit"));
                    assert!(content.contains(if width < 65 { "[X]arc" } else { "[X] Archive" }));
                    assert!(content.contains(if width < 65 { "[H]ist" } else { "[H]istory" }));
                }
            }
        }
    }

    #[test]
    fn editor_uses_real_cursor_and_clicks_inside_cjk_text() {
        let mut view = sample_view();
        view.confession.trigger = "你好world".into();
        let state = Arc::new(Mutex::new(KnowledgeState {
            confessions: vec![view].into(),
            ..Default::default()
        }));
        let mut panel = KnowledgePanelContent::new(state, None);
        panel.action("Edit");
        panel.edit.as_mut().unwrap().fields[0].set_cursor("你".len());
        let mut terminal = Terminal::new(TestBackend::new(60, 24)).unwrap();
        terminal
            .draw(|frame| panel.render_editor(frame.area(), frame, 0))
            .unwrap();
        let rect = panel.edit_text_rects[0];
        let cursor = terminal.backend().cursor_position();
        assert_eq!((cursor.x, cursor.y), (rect.x + 2, rect.y));
        assert!(panel.cursor_visible());
        assert!(
            terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .all(|cell| cell.symbol() != "▏")
        );
        assert_eq!(panel.edit.as_ref().unwrap().fields[0].buf(), "你好world");

        let mut scroll = 0;
        let mut h_scroll = 0;
        let mut ctx = EventCtx {
            scroll: &mut scroll,
            h_scroll: &mut h_scroll,
        };
        let moved = WmEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            column: rect.x + 4,
            row: rect.y,
            modifiers: KeyModifiers::NONE,
        });
        panel.handle_event(&moved, &mut ctx);
        assert_eq!(panel.hovered, Some(HoverTarget::Field(0)));
        terminal
            .draw(|frame| panel.render_editor(frame.area(), frame, 0))
            .unwrap();
        let segment = panel.edit_segment_rects[0];
        assert_eq!(
            terminal.backend().buffer()[(segment.x, segment.y)].bg,
            crate::theme::ThemeColor::new(crate::wm::shell::surface_bg(&crate::theme::theme()))
                .lerp(crate::theme::theme().accent, 0.12)
        );
        let outside = WmEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            column: 59,
            row: 0,
            modifiers: KeyModifiers::NONE,
        });
        assert!(matches!(
            panel.handle_event(&outside, &mut ctx),
            WmEventResult::Ignored
        ));
        assert!(panel.hovered.is_none());
        let clicked = WmEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: rect.x + 4,
            row: rect.y,
            modifiers: KeyModifiers::NONE,
        });
        panel.handle_event(&clicked, &mut ctx);
        assert_eq!(
            panel.edit.as_ref().unwrap().fields[0].cursor(),
            "你好".len()
        );
        panel.handle_event(&WmEvent::Key(KeyAction::Char('!')), &mut ctx);
        assert_eq!(panel.edit.as_ref().unwrap().fields[0].buf(), "你好!world");
    }

    #[test]
    fn editor_click_maps_wrapped_row_to_original_byte() {
        let mut view = sample_view();
        view.confession.trigger = "hello world".into();
        let state = Arc::new(Mutex::new(KnowledgeState {
            confessions: vec![view].into(),
            ..Default::default()
        }));
        let mut panel = KnowledgePanelContent::new(state, None);
        panel.action("Edit");
        panel.edit_segment_rects[0] = Rect::new(1, 3, 20, 3);
        panel.edit_text_rects[0] = Rect::new(4, 4, 6, 2);
        let mut scroll = 0;
        let mut h_scroll = 0;
        let mut ctx = EventCtx {
            scroll: &mut scroll,
            h_scroll: &mut h_scroll,
        };
        panel.handle_event(
            &WmEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 6,
                row: 5,
                modifiers: KeyModifiers::NONE,
            }),
            &mut ctx,
        );
        assert_eq!(panel.edit.as_ref().unwrap().fields[0].cursor(), 8);
        panel.handle_event(&WmEvent::Key(KeyAction::Char('X')), &mut ctx);
        assert_eq!(panel.edit.as_ref().unwrap().fields[0].buf(), "hello woXrld");
    }

    #[test]
    fn editor_cursor_remains_visible_at_exact_wrap_edge() {
        let mut view = sample_view();
        view.confession.trigger = "abcdef".into();
        let state = Arc::new(Mutex::new(KnowledgeState {
            confessions: vec![view].into(),
            ..Default::default()
        }));
        let mut panel = KnowledgePanelContent::new(state, None);
        panel.action("Edit");
        let mut terminal = Terminal::new(TestBackend::new(20, 16)).unwrap();
        terminal
            .draw(|frame| panel.render_editor(Rect::new(0, 0, 10, 16), frame, 0))
            .unwrap();
        let rect = panel.edit_text_rects[0];
        assert_eq!(rect.width, 6);
        let cursor = terminal.backend().cursor_position();
        assert_eq!((cursor.x, cursor.y), (rect.x, rect.y + 1));
        assert!(panel.cursor_visible());
    }

    #[test]
    fn editor_scroll_and_click_keep_long_text_cursor_aligned() {
        let mut view = sample_view();
        view.confession.trigger = "a\nb\nc\nd\ne\nf\ng\nh\ni\nj".into();
        let state = Arc::new(Mutex::new(KnowledgeState {
            confessions: vec![view].into(),
            ..Default::default()
        }));
        let mut panel = KnowledgePanelContent::new(state, None);
        panel.action("Edit");
        let mut terminal = Terminal::new(TestBackend::new(55, 16)).unwrap();
        terminal
            .draw(|frame| panel.render_editor(frame.area(), frame, 0))
            .unwrap();
        let rect = panel.edit_text_rects[0];
        assert!(panel.edit.as_ref().unwrap().scroll[0] > 0);
        assert!(panel.cursor_visible());
        let mut scroll = 0;
        let mut h_scroll = 0;
        let mut ctx = EventCtx {
            scroll: &mut scroll,
            h_scroll: &mut h_scroll,
        };
        panel.handle_event(
            &WmEvent::Mouse(MouseEvent {
                kind: MouseEventKind::ScrollUp,
                column: rect.x,
                row: rect.y,
                modifiers: KeyModifiers::NONE,
            }),
            &mut ctx,
        );
        let visible_row = panel.edit.as_ref().unwrap().scroll[0] as usize;
        panel.handle_event(
            &WmEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: rect.x,
                row: rect.y,
                modifiers: KeyModifiers::NONE,
            }),
            &mut ctx,
        );
        let edit = panel.edit.as_ref().unwrap();
        assert_eq!(edit.fields[0].cursor(), visible_row * 2);
        panel.cursor_on_screen = false;
        terminal
            .draw(|frame| panel.render_editor(frame.area(), frame, 0))
            .unwrap();
        assert!(panel.cursor_visible());
    }

    #[test]
    fn search_click_moves_cursor_without_inserting_padding() {
        let state = Arc::new(Mutex::new(KnowledgeState::default()));
        let mut panel = KnowledgePanelContent::new(state, None);
        panel.search.insert_str("hello world");
        panel.search_rect = Rect::new(1, 1, 40, 1);
        panel.search_input_rect = Rect::new(13, 1, 28, 1);
        let mut scroll = 0;
        let mut h_scroll = 0;
        let mut ctx = EventCtx {
            scroll: &mut scroll,
            h_scroll: &mut h_scroll,
        };
        panel.handle_event(
            &WmEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 19,
                row: 1,
                modifiers: KeyModifiers::NONE,
            }),
            &mut ctx,
        );
        assert!(panel.search_focused);
        panel.handle_event(&WmEvent::Key(KeyAction::Char('X')), &mut ctx);
        assert_eq!(panel.search.buf(), "hello Xworld");
        let cursor = panel.search.cursor();
        panel.handle_event(
            &WmEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: panel.search_rect.x + 1,
                row: panel.search_rect.y,
                modifiers: KeyModifiers::NONE,
            }),
            &mut ctx,
        );
        assert_eq!(panel.search.cursor(), cursor);
    }

    #[test]
    fn organization_request_can_be_cancelled_without_reusing_its_id() {
        let state = Arc::new(Mutex::new(KnowledgeState::default()));
        let (tx, mut rx) = crate::ControlSender::channel();
        let mut panel = KnowledgePanelContent::new(state.clone(), Some(tx));
        panel.action("Organize");
        assert!(matches!(
            rx.try_recv(),
            Ok(TuiControl::SuggestOrganization { request_id: 1 })
        ));
        panel.action("Organize");
        assert!(rx.try_recv().is_err());
        panel.action("Stop");
        assert!(matches!(rx.try_recv(), Ok(TuiControl::CancelOrganization)));
        assert_eq!(state.lock().unwrap().organize_request, 2);
    }

    #[test]
    fn organization_apply_sends_one_reviewed_batch() {
        let view = sample_view();
        let id = view.confession.id.clone();
        let state = Arc::new(Mutex::new(KnowledgeState {
            confessions: vec![view].into(),
            proposals: vec![OrganizationProposal {
                title: "Record".into(),
                id: id.clone(),
                base_revision: 0,
                category: "workflow".into(),
                related_ids: Vec::new(),
                reason: "similar mitigation".into(),
            }]
            .into(),
            ..Default::default()
        }));
        let (tx, mut rx) = crate::ControlSender::channel();
        let mut panel = KnowledgePanelContent::new(state.clone(), Some(tx));
        panel.tab = 2;
        panel.search.insert_str("initial");
        let mut terminal = Terminal::new(TestBackend::new(100, 36)).unwrap();
        render_panel(&mut panel, &mut terminal);
        assert_eq!(
            panel
                .filtered_indices(&state.lock().unwrap())
                .iter()
                .collect::<Vec<_>>(),
            vec![0]
        );
        panel.selected_proposals.insert(id);
        panel.action("Apply");
        panel.action("Apply");
        assert!(matches!(
            rx.try_recv(),
            Ok(TuiControl::OrganizeConfessions(changes)) if changes.len() == 1
        ));
        assert!(rx.try_recv().is_err());
        assert!(state.lock().unwrap().applying);
    }

    #[test]
    fn archive_requires_confirmation_and_accepts_mouse_or_keyboard() {
        let view = sample_view();
        let id = view.confession.id.clone();
        let state = Arc::new(Mutex::new(KnowledgeState {
            confessions: vec![view].into(),
            ..Default::default()
        }));
        let (tx, mut rx) = crate::ControlSender::channel();
        let mut panel = KnowledgePanelContent::new(state.clone(), Some(tx));
        panel.action("Archive");
        assert!(panel.archive_confirm.is_some());
        assert!(rx.try_recv().is_err());
        panel.action("Cancel Archive");
        assert!(panel.archive_confirm.is_none());
        assert!(rx.try_recv().is_err());

        panel.action("Archive");
        let rect = Rect::new(2, 4, 16, 1);
        panel.action_rects = vec![("Confirm Archive", rect)];
        let mut scroll = 0;
        let mut h_scroll = 0;
        let mut ctx = EventCtx {
            scroll: &mut scroll,
            h_scroll: &mut h_scroll,
        };
        panel.body_height = 6;
        panel.handle_event(&WmEvent::Key(KeyAction::PageDown), &mut ctx);
        assert_eq!(panel.detail_scroll, 6);
        panel.handle_event(&WmEvent::Key(KeyAction::HistoryUp), &mut ctx);
        assert_eq!(panel.detail_scroll, 5);
        panel.handle_event(&WmEvent::Key(KeyAction::PageUp), &mut ctx);
        assert_eq!(panel.detail_scroll, 0);
        assert_eq!(panel.archive_confirm.as_ref().unwrap().id, id);
        assert!(rx.try_recv().is_err());
        panel.handle_event(
            &WmEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: rect.x + 1,
                row: rect.y,
                modifiers: KeyModifiers::NONE,
            }),
            &mut ctx,
        );
        assert!(
            matches!(rx.try_recv(), Ok(TuiControl::ArchiveConfession { id: archived_id, base_revision: 0 }) if archived_id == id)
        );
        assert!(state.lock().unwrap().archiving);

        state.lock().unwrap().archiving = false;
        panel.action("Archive");
        panel.handle_event(&WmEvent::Key(KeyAction::Char('n')), &mut ctx);
        assert!(panel.archive_confirm.is_none());
        assert!(rx.try_recv().is_err());
    }
}
