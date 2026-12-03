use crate::wm::modal::ModalAction;

use crate::input::InputEditor;
use crate::keys::KeyAction;
use atman_proto::history::{HostHistorySearchResponse, SearchHistoryHit, SearchHistoryResponse};
pub use atman_runtime::history_search::HistoryHit;
#[cfg(test)]
pub(crate) use atman_runtime::history_search::extract_event_text;
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, ListState, Paragraph, Wrap};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryArea {
    Results,
    Preview,
}

pub struct HistoryHitPreview {
    host: Option<String>,
    session_id: String,
    seq: u64,
    ts: String,
    kind: String,
    snippet: String,
    preview: Vec<String>,
}

impl From<HistoryHit> for HistoryHitPreview {
    fn from(hit: HistoryHit) -> Self {
        Self {
            host: None,
            session_id: hit.session_id,
            seq: hit.seq,
            ts: hit.ts,
            kind: hit.kind,
            snippet: hit.snippet,
            preview: hit.preview,
        }
    }
}

impl From<SearchHistoryHit> for HistoryHitPreview {
    fn from(hit: SearchHistoryHit) -> Self {
        Self {
            host: None,
            session_id: hit.session,
            seq: hit.sequence,
            ts: hit.time,
            kind: hit.kind,
            snippet: hit.snippet,
            preview: hit.preview,
        }
    }
}

pub enum SelectedHistoryResult {
    Local(Result<atman_runtime::history_search::SearchResults, String>),
    Remote {
        alias: String,
        result: Result<HostHistorySearchResponse, String>,
    },
    Finished,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HistorySearchScope {
    #[default]
    Session,
    Project,
    Hosts,
}

impl HistorySearchScope {
    pub fn toggle(self) -> Self {
        match self {
            HistorySearchScope::Session => HistorySearchScope::Project,
            HistorySearchScope::Project => HistorySearchScope::Session,
            HistorySearchScope::Hosts => HistorySearchScope::Session,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            HistorySearchScope::Session => "this session",
            HistorySearchScope::Project => "whole project",
            HistorySearchScope::Hosts => "selected Hosts",
        }
    }
}

#[derive(Default)]
pub struct HistorySearchModal {
    pending: Option<crate::control::ControlTicket>,
    cancellation: Option<tokio_util::sync::DropGuard>,
    pending_query: String,
    host: Option<std::sync::Arc<str>>,
    hidden_hosts: Option<std::collections::BTreeSet<String>>,
    directory_only: bool,
    warnings: Vec<String>,
    pub open: bool,
    pub editor: InputEditor,
    pub scope: HistorySearchScope,
    pub results: Vec<HistoryHitPreview>,
    pub selected: usize,
    pub error: Option<String>,
    pub last_query: String,
    pub preview_lines: Vec<String>,
    pub preview_scroll: u16,
    pub preview_rect: Option<Rect>,
    pub results_rect: Option<Rect>,
    pub last_input_rect: Option<Rect>,
    query_scroll: usize,
    results_content_rect: Option<Rect>,
    results_offset: usize,
    hovered_result: Option<usize>,
    help_hits: Vec<(Rect, KeyAction)>,
    hovered_help: Option<usize>,
    pub input_focused: bool,
}

impl std::fmt::Debug for HistorySearchModal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HistorySearchModal")
            .field("open", &self.open)
            .field("scope", &self.scope)
            .field("results", &self.results.len())
            .field("selected", &self.selected)
            .finish()
    }
}

impl HistorySearchModal {
    pub(crate) fn is_waiting(&self) -> bool {
        self.open && self.pending.is_some()
    }

    fn cancel_search(&mut self) {
        self.cancellation = None;
        self.pending = None;
    }

    pub fn open(&mut self) {
        self.cancel_search();
        self.pending_query.clear();
        self.host = None;
        self.hidden_hosts = None;
        self.directory_only = false;
        self.help_hits.clear();
        self.hovered_help = None;
        self.warnings.clear();
        self.open = true;
        self.editor.replace_with("");
        self.results.clear();
        self.selected = 0;
        self.error = None;
        self.last_query.clear();
        self.preview_lines.clear();
        self.preview_scroll = 0;
        self.preview_rect = None;
        self.results_rect = None;
        self.results_content_rect = None;
        self.results_offset = 0;
        self.hovered_result = None;
        self.last_input_rect = None;
        self.input_focused = true;
        self.query_scroll = 0;
    }

    pub(crate) fn open_for(
        &mut self,
        app: &crate::app::AppState,
        tx: Option<&crate::ControlSender>,
    ) {
        self.open();
        self.directory_only = app.conversation_closed
            || tx.and_then(|tx| tx.binding()).is_some_and(|binding| {
                matches!(binding.flow, crate::control::ViewAddress::Directory { .. })
            });
        let sidebar = app.project_sidebar.lock().unwrap();
        self.hidden_hosts =
            (self.directory_only || sidebar.has_configured_hosts()).then(|| sidebar.hidden_hosts());
        if self.directory_only {
            self.scope = HistorySearchScope::Hosts;
        } else if self.hidden_hosts.is_none() && self.scope == HistorySearchScope::Hosts {
            self.scope = HistorySearchScope::Session;
        }
    }

    pub fn close(&mut self) {
        self.cancel_search();
        self.open = false;
        self.results.clear();
        self.error = None;
        self.preview_lines.clear();
    }

    pub fn move_up(&mut self) {
        self.selected = self.selected.saturating_sub(1);
        self.preview_scroll = 0;
        self.refresh_preview();
    }

    pub fn move_down(&mut self) {
        if self.selected + 1 < self.results.len() {
            self.selected += 1;
            self.preview_scroll = 0;
            self.refresh_preview();
        }
    }

    pub fn scroll_preview(&mut self, up: bool, amount: u16) {
        if up {
            self.preview_scroll = self.preview_scroll.saturating_sub(amount);
        } else {
            self.preview_scroll = self.preview_scroll.saturating_add(amount);
        }
    }

    pub fn hit_test(&self, col: u16, row: u16) -> Option<HistoryArea> {
        if let Some(r) = self.preview_rect {
            if col >= r.x && col < r.x + r.width && row >= r.y && row < r.y + r.height {
                return Some(HistoryArea::Preview);
            }
        }
        if let Some(r) = self.results_rect {
            if col >= r.x && col < r.x + r.width && row >= r.y && row < r.y + r.height {
                return Some(HistoryArea::Results);
            }
        }
        None
    }

    pub fn click_result(&self, col: u16, row: u16) -> Option<usize> {
        let r = self.results_content_rect?;
        if !r.contains((col, row).into()) {
            return None;
        }
        let idx = self.results_offset + (row - r.y) as usize;
        if idx < self.results.len() {
            Some(idx)
        } else {
            None
        }
    }

    /// Mouse hints dispatch the same actions as keyboard shortcuts.
    pub fn mouse_action(&self, event: &MouseEvent) -> Option<KeyAction> {
        (event.kind == MouseEventKind::Down(MouseButton::Left))
            .then(|| {
                self.help_hits
                    .iter()
                    .find(|(rect, _)| rect.contains((event.column, event.row).into()))
                    .map(|(_, action)| action.clone())
            })
            .flatten()
    }

    pub fn handle_mouse(&mut self, event: &MouseEvent) -> bool {
        let previous = self.selected;
        match event.kind {
            MouseEventKind::Moved => {
                self.hovered_result = self.click_result(event.column, event.row);
                self.hovered_help = self
                    .help_hits
                    .iter()
                    .position(|(rect, _)| rect.contains((event.column, event.row).into()));
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(rect) = self.last_input_rect
                    && rect.contains((event.column, event.row).into())
                {
                    let col = self.query_scroll + usize::from(event.column - rect.x);
                    self.editor
                        .set_cursor_by_display(0, col.min(u16::MAX as usize) as u16);
                    self.input_focused = true;
                } else if let Some(index) = self.click_result(event.column, event.row) {
                    self.selected = index;
                    self.input_focused = false;
                    if previous != index {
                        self.preview_scroll = 0;
                    }
                }
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let up = event.kind == MouseEventKind::ScrollUp;
                match self.hit_test(event.column, event.row) {
                    Some(HistoryArea::Preview) => self.scroll_preview(up, 3),
                    Some(HistoryArea::Results) if up => self.move_up(),
                    Some(HistoryArea::Results) => self.move_down(),
                    None => {}
                }
            }
            _ => {}
        }
        if self.selected != previous {
            self.refresh_preview();
        }
        self.selected != previous
    }

    pub fn selected_hit(&self) -> Option<&HistoryHitPreview> {
        self.results.get(self.selected)
    }

    pub fn set_results(&mut self, hits: Vec<HistoryHit>, query: String) {
        self.set_previews(hits.into_iter().map(Into::into).collect(), query);
    }

    fn set_previews(&mut self, hits: Vec<HistoryHitPreview>, query: String) {
        self.selected = 0;
        self.results = hits;
        self.last_query = query;
        self.error = None;
        self.preview_lines.clear();
        self.results_content_rect = None;
        self.results_offset = 0;
        self.hovered_result = None;
        self.preview_scroll = 0;
        self.refresh_preview();
    }

    pub fn set_error(&mut self, msg: String) {
        self.error = Some(msg);
        self.results.clear();
        self.selected = 0;
        self.preview_lines.clear();
    }

    fn refresh_preview(&mut self) {
        self.preview_lines = self
            .selected_hit()
            .map(|hit| hit.preview.clone())
            .unwrap_or_default();
    }

    pub(crate) fn receive(
        &mut self,
        ticket: Option<&crate::control::ControlTicket>,
        result: Result<atman_runtime::history_search::SearchResults, String>,
    ) {
        self.receive_previews(
            ticket,
            result.map(|result| {
                (
                    result.hits.into_iter().map(Into::into).collect(),
                    result.warnings,
                )
            }),
        );
    }

    pub(crate) fn receive_remote(
        &mut self,
        ticket: Option<&crate::control::ControlTicket>,
        result: Result<SearchHistoryResponse, String>,
    ) {
        self.receive_previews(
            ticket,
            result.map(|result| {
                (
                    result.hits.into_iter().map(Into::into).collect(),
                    result.warnings,
                )
            }),
        );
    }

    pub(crate) fn receive_selected(
        &mut self,
        ticket: Option<&crate::control::ControlTicket>,
        batch: SelectedHistoryResult,
    ) {
        if !self.open
            || self
                .pending
                .as_ref()
                .is_none_or(|pending| Some(pending) != ticket)
        {
            return;
        }
        let (host, result) = match batch {
            SelectedHistoryResult::Local(result) => (
                "local".to_owned(),
                result.map(|result| {
                    (
                        result
                            .hits
                            .into_iter()
                            .map(HistoryHitPreview::from)
                            .collect::<Vec<_>>(),
                        result.warnings,
                    )
                }),
            ),
            SelectedHistoryResult::Remote { alias, result } => (
                alias,
                result.map(|result| {
                    (
                        result
                            .hits
                            .into_iter()
                            .map(HistoryHitPreview::from)
                            .collect::<Vec<_>>(),
                        result.warnings,
                    )
                }),
            ),
            SelectedHistoryResult::Finished => {
                self.last_query.clone_from(&self.pending_query);
                self.cancel_search();
                return;
            }
        };
        match result {
            Ok((mut hits, warnings)) => {
                self.warnings.extend(
                    warnings
                        .into_iter()
                        .map(|warning| format!("{host}: {warning}")),
                );
                if hits.is_empty() {
                    return;
                }
                for hit in &mut hits {
                    hit.host = Some(host.clone());
                }
                let first = self.results.is_empty();
                self.results.extend(hits);
                self.last_query.clone_from(&self.pending_query);
                self.results_content_rect = None;
                self.hovered_result = None;
                if first {
                    self.selected = 0;
                    self.refresh_preview();
                }
            }
            Err(error) => self.warnings.push(format!("{host}: {error}")),
        }
    }

    fn receive_previews(
        &mut self,
        ticket: Option<&crate::control::ControlTicket>,
        result: Result<(Vec<HistoryHitPreview>, Vec<String>), String>,
    ) {
        if !self.open
            || self
                .pending
                .as_ref()
                .is_none_or(|pending| Some(pending) != ticket)
        {
            return;
        }
        self.cancel_search();
        match result {
            Ok((hits, warnings)) => {
                self.warnings = warnings;
                let query = std::mem::take(&mut self.pending_query);
                self.set_previews(hits, query);
            }
            Err(error) => self.set_error(error),
        }
    }

    /// Execute a search using the current editor content as query.
    /// Called on Enter (Submit).
    pub fn run_search(&mut self, tx: Option<&crate::ControlSender>) {
        let query = self.editor.buf().to_string();
        self.cancel_search();
        self.error = None;
        self.warnings.clear();
        self.results.clear();
        self.preview_lines.clear();
        self.host = tx
            .filter(|_| self.scope != HistorySearchScope::Hosts)
            .and_then(|tx| match &tx.binding()?.flow {
                crate::control::ViewAddress::Remote { host, .. } => Some(host.alias.clone()),
                _ => None,
            });
        if query.trim().is_empty() {
            self.last_query.clear();
            return;
        }
        let cancellation = tokio_util::sync::CancellationToken::new();
        self.cancellation = Some(cancellation.clone().drop_guard());
        match tx
            .filter(|tx| tx.binding().is_some())
            .and_then(|tx| {
                let command = match self.scope {
                    HistorySearchScope::Hosts => crate::TuiControl::SearchSelectedHistory {
                        query: query.clone(),
                        hidden: self.hidden_hosts.clone().unwrap_or_default(),
                        cancellation,
                    },
                    scope => crate::TuiControl::SearchHistory {
                        request: atman_runtime::history_search::SearchRequest {
                            query: query.clone(),
                            scope: if scope == HistorySearchScope::Session {
                                atman_runtime::history_search::SearchScope::Session
                            } else {
                                atman_runtime::history_search::SearchScope::Project
                            },
                        },
                        cancellation,
                    },
                };
                tx.send_tracked(command).ok()
            })
            .flatten()
        {
            Some(ticket) => {
                self.pending = Some(ticket);
                self.pending_query = query;
            }
            None => {
                self.set_error("History search is unavailable: no connected history service".into())
            }
        }
    }
}

impl crate::wm::modal::ModalOverlay for HistorySearchModal {
    fn render_content(
        &mut self,
        f: &mut ratatui::Frame,
        area: Rect,
        app: &crate::app::AppState,
        _t: &crate::theme::Theme,
    ) {
        let content_h = area.height.saturating_sub(1);
        let content_area = Rect {
            x: area.x,
            y: area.y,
            width: area.width,
            height: content_h,
        };
        let help_area = Rect {
            x: area.x,
            y: area.y + content_h,
            width: area.width,
            height: 1,
        };
        let (results_height, preview_height) = if content_h >= 17 {
            (6, 8)
        } else {
            let available = content_h.saturating_sub(3);
            let results = if available >= 6 {
                available / 2
            } else {
                available
            };
            (results, available.saturating_sub(results))
        };
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3),
                Constraint::Min(results_height),
                Constraint::Min(preview_height),
            ])
            .split(content_area);
        render_query_row(f, rows[0], self);
        render_results_row(f, rows[1], self, app.animation_frame);
        render_preview_row(f, rows[2], self);
        self.results_rect = Some(rows[1]);
        self.preview_rect = Some(rows[2]);
        render_help_bar(f, help_area, self);
    }

    fn handle_key(
        &mut self,
        action: &crate::keys::KeyAction,
        _app: &mut crate::app::AppState,
        tx: Option<&crate::ControlSender>,
    ) -> Option<ModalAction> {
        match action {
            KeyAction::Escape => self.close(),
            KeyAction::HistoryUp => {
                self.move_up();
            }
            KeyAction::HistoryDown => {
                self.move_down();
            }
            KeyAction::CursorLeft
            | KeyAction::CursorRight
            | KeyAction::CursorHome
            | KeyAction::CursorEnd
            | KeyAction::Backspace
            | KeyAction::Delete
            | KeyAction::DeleteWordBackward
            | KeyAction::Char(_) => {
                self.input_focused = true;
                if matches!(
                    action,
                    KeyAction::Backspace
                        | KeyAction::Delete
                        | KeyAction::DeleteWordBackward
                        | KeyAction::Char(_)
                ) {
                    self.cancel_search();
                }
                self.editor.handle_key(action);
            }
            KeyAction::PageUp => self.scroll_preview(true, 10),
            KeyAction::PageDown => self.scroll_preview(false, 10),
            KeyAction::ScrollUp => self.scroll_preview(true, 3),
            KeyAction::ScrollDown => self.scroll_preview(false, 3),
            KeyAction::Tab => {
                if !self.directory_only {
                    self.scope = if self.scope == HistorySearchScope::Project
                        && self.hidden_hosts.is_some()
                    {
                        HistorySearchScope::Hosts
                    } else {
                        self.scope.toggle()
                    };
                }
                self.run_search(tx);
            }
            KeyAction::Submit => {
                self.run_search(tx);
                self.input_focused = false;
            }
            _ => {}
        }
        Some(ModalAction::Consumed)
    }

    fn handle_paste(&mut self, text: &str) {
        self.cancel_search();
        self.input_focused = true;
        self.editor.paste_single_line(text);
    }

    fn cursor_position(&self) -> Option<(u16, u16)> {
        if !self.input_focused {
            return None;
        }
        self.last_input_rect
            .filter(|r| r.width > 0 && r.height > 0)
            .map(|r| {
                let before_cursor = &self.editor.buf()[..self.editor.cursor()];
                let col = crate::width::width(before_cursor).saturating_sub(self.query_scroll);
                (
                    r.x + col.min(r.width.saturating_sub(1) as usize) as u16,
                    r.y,
                )
            })
    }

    fn title(&self) -> Line<'static> {
        let t = crate::theme::theme();
        let scope_color = match self.scope {
            HistorySearchScope::Session | HistorySearchScope::Hosts => t.accent,
            HistorySearchScope::Project => t.warn,
        };
        let mut title = vec![
            Span::styled(
                "Search History · ",
                Style::default()
                    .fg(t.accent.into())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                self.scope.label(),
                Style::default()
                    .fg(scope_color.into())
                    .add_modifier(Modifier::BOLD),
            ),
        ];
        if let Some(host) = &self.host {
            title.push(Span::styled(
                format!(" · {host}"),
                Style::default().fg(t.subtle_fg.into()),
            ));
        }
        Line::from(title)
    }

    fn icon(&self) -> &str {
        "⌕"
    }

    fn accent(&self, t: &crate::theme::Theme) -> ratatui::style::Color {
        t.accent.into()
    }
}

fn section_inner(rect: Rect) -> Rect {
    Rect {
        x: rect.x,
        y: rect.y.saturating_add(2),
        width: rect.width,
        height: rect.height.saturating_sub(2),
    }
}

fn render_help_bar(f: &mut ratatui::Frame, area: Rect, modal: &mut HistorySearchModal) {
    let t = crate::theme::theme();
    let hints = [
        ("Enter", "search", Some(KeyAction::Submit)),
        ("Tab", "scope", Some(KeyAction::Tab)),
        ("Esc", "close", Some(KeyAction::Escape)),
        ("↑↓", "navigate", None),
        ("regex", "/pattern/", None),
    ];
    let mut spans: Vec<Span<'static>> = Vec::new();
    modal.help_hits.clear();
    let mut x = area.x;
    for (i, (key, desc, action)) in hints.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled("  ", Style::default().fg(t.subtle_fg.into())));
            x = x.saturating_add(2);
        }
        let width = crate::width::width(&format!("{key} {desc}")) as u16;
        let hovered = action.is_some() && modal.hovered_help == Some(modal.help_hits.len());
        let bg = if hovered { t.work_hover_bg } else { t.code_bg };
        if let Some(action) = action
            && x.saturating_add(width) <= area.right()
        {
            modal
                .help_hits
                .push((Rect::new(x, area.y, width, area.height), action.clone()));
        }
        x = x.saturating_add(width);
        spans.push(Span::styled(
            *key,
            Style::default()
                .bg(bg.into())
                .fg(t.tinted_fg.into())
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            format!(" {desc}"),
            Style::default().fg(t.subtle_fg.into()).bg(bg.into()),
        ));
    }
    f.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(t.code_bg.into())),
        area,
    );
}

fn render_query_row(f: &mut ratatui::Frame, rect: Rect, modal: &mut HistorySearchModal) {
    let t = crate::theme::theme();
    crate::wm::shell::render_section_header(
        f,
        rect,
        Line::from(Span::styled("Query", Style::default().fg(t.warn.into()))),
        &t,
    );
    let inner = section_inner(rect);
    modal.last_input_rect = Some(inner);
    let cursor_col = crate::width::width(&modal.editor.buf()[..modal.editor.cursor()]);
    if cursor_col < modal.query_scroll {
        modal.query_scroll = cursor_col;
    } else if cursor_col >= modal.query_scroll + inner.width as usize {
        modal.query_scroll = cursor_col.saturating_sub(inner.width.saturating_sub(1) as usize);
    }
    let text = crate::width::trim_display_offset(
        modal.editor.buf(),
        modal.query_scroll,
        inner.width as usize,
    );
    let para = Paragraph::new(text);
    f.render_widget(para, inner);
}

fn render_results_row(
    f: &mut ratatui::Frame,
    rect: Rect,
    modal: &mut HistorySearchModal,
    animation_frame: u32,
) {
    modal.results_content_rect = None;
    if rect.height == 0 || rect.width == 0 {
        return;
    }
    let t = crate::theme::theme();
    crate::wm::shell::render_section_header(
        f,
        rect,
        Line::from(Span::styled(
            if modal.pending.is_some() && !modal.results.is_empty() {
                "Results · searching…"
            } else {
                "Results"
            },
            Style::default().fg(t.subtle_fg.into()),
        )),
        &t,
    );
    let mut inner = section_inner(rect);
    if let Some(err) = &modal.error {
        let para = Paragraph::new(err.as_str()).wrap(Wrap { trim: false });
        f.render_widget(para, inner);
        return;
    }
    if modal.pending.is_some() && modal.results.is_empty() {
        f.render_widget(
            Paragraph::new(crate::loading::line(
                "Searching history…",
                animation_frame,
                inner.width,
            )),
            inner,
        );
        return;
    }
    if !modal.warnings.is_empty() {
        f.render_widget(
            Paragraph::new(modal.warnings.join(" · ")).style(Style::default().fg(t.warn.into())),
            Rect {
                height: inner.height.min(1),
                ..inner
            },
        );
        inner.y = inner.y.saturating_add(1);
        inner.height = inner.height.saturating_sub(1);
    }
    if modal.results.is_empty() {
        let t = crate::theme::theme();
        let lines = if modal.last_query.is_empty() {
            vec![
                Line::from(""),
                Line::from(Span::styled(
                    "Search across session or project history.",
                    Style::default().fg(t.subtle_fg.into()),
                )),
                Line::from(""),
                Line::from(vec![
                    Span::styled("  try:  ", Style::default().fg(t.subtle_fg.into())),
                    Span::styled("error", Style::default().fg(t.tinted_fg.into())),
                    Span::styled(
                        "           full-text search",
                        Style::default().fg(t.subtle_fg.into()),
                    ),
                ]),
                Line::from(vec![
                    Span::styled("        ", Style::default().fg(t.subtle_fg.into())),
                    Span::styled("/regex/", Style::default().fg(t.tinted_fg.into())),
                    Span::styled(
                        "          regex match",
                        Style::default().fg(t.subtle_fg.into()),
                    ),
                ]),
                Line::from(vec![
                    Span::styled("        ", Style::default().fg(t.subtle_fg.into())),
                    Span::styled("Tab", Style::default().fg(t.tinted_fg.into())),
                    Span::styled(
                        "              toggle scope",
                        Style::default().fg(t.subtle_fg.into()),
                    ),
                ]),
            ]
        } else {
            vec![Line::from(Span::styled(
                "no matches",
                Style::default().fg(t.subtle_fg.into()),
            ))]
        };
        f.render_widget(Paragraph::new(lines), inner);
        return;
    }
    let items: Vec<ListItem<'static>> = modal
        .results
        .iter()
        .enumerate()
        .map(|(index, hit)| {
            let sid_short: String = hit.session_id.chars().take(8).collect();
            let ts_short: String = chrono::DateTime::parse_from_rfc3339(&hit.ts)
                .ok()
                .map(|dt| {
                    dt.with_timezone(&chrono::Local)
                        .format("%Y-%m-%dT%H:%M:%S")
                        .to_string()
                })
                .unwrap_or_else(|| hit.ts.chars().take(19).collect());
            let snippet: String = hit.snippet.chars().take(80).collect();
            let mut spans = vec![
                Span::styled(
                    format!("{sid_short:<10}"),
                    Style::default()
                        .fg(crate::theme::theme().warn.into())
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{:>5} ", hit.seq),
                    Style::default().fg(crate::theme::theme().subtle_fg.into()),
                ),
                Span::styled(
                    format!("{ts_short:<19} "),
                    Style::default().fg(crate::theme::theme().accent.into()),
                ),
                Span::styled(
                    format!("{:<15} ", hit.kind),
                    Style::default().fg(crate::theme::theme().success.into()),
                ),
            ];
            if let Some(host) = &hit.host {
                spans.insert(
                    0,
                    Span::styled(
                        format!("{} · ", crate::width::truncate(host, 16)),
                        Style::default().fg(t.accent.into()),
                    ),
                );
            }
            spans.extend(highlight_snippet(&snippet, &modal.last_query));
            let item = ListItem::new(Line::from(spans));
            if modal.hovered_result == Some(index) {
                item.style(Style::default().bg(t.work_hover_bg.into()))
            } else {
                item
            }
        })
        .collect();
    let list = List::new(items)
        .highlight_style(
            Style::default()
                .bg(t.work_hover_bg.into())
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▶ ");
    let mut state = ListState::default().with_offset(modal.results_offset);
    state.select(Some(modal.selected));
    f.render_stateful_widget(list, inner, &mut state);
    modal.results_content_rect = Some(inner);
    modal.results_offset = state.offset();
}

fn highlight_snippet(snippet: &str, query: &str) -> Vec<Span<'static>> {
    let base_style = Style::default().fg(crate::theme::theme().tinted_fg.into());
    let hl_style = Style::default()
        .fg(crate::theme::theme().accent.into())
        .add_modifier(Modifier::BOLD | Modifier::REVERSED);
    if query.is_empty() {
        return vec![Span::styled(snippet.to_string(), base_style)];
    }
    let mut lowered = String::with_capacity(snippet.len());
    let mut original = Vec::with_capacity(snippet.len());
    for (start, character) in snippet.char_indices() {
        let end = start + character.len_utf8();
        for value in character.to_lowercase() {
            lowered.push(value);
            original.extend(std::iter::repeat_n((start, end), value.len_utf8()));
        }
    }
    let mut spans = Vec::new();
    let needle = query.to_lowercase();
    let mut through = 0;
    for (position, part) in lowered.match_indices(&needle) {
        let start = original[position].0.max(through);
        let end = original[position + part.len() - 1].1;
        if start >= end {
            continue;
        }
        if through < start {
            spans.push(Span::styled(snippet[through..start].to_owned(), base_style));
        }
        spans.push(Span::styled(snippet[start..end].to_owned(), hl_style));
        through = end;
    }
    if through < snippet.len() {
        spans.push(Span::styled(snippet[through..].to_owned(), base_style));
    }
    spans
}

fn render_preview_row(f: &mut ratatui::Frame, rect: Rect, modal: &mut HistorySearchModal) {
    if rect.height == 0 || rect.width == 0 {
        return;
    }
    let t = crate::theme::theme();
    crate::wm::shell::render_section_header(
        f,
        rect,
        Line::from(Span::styled(
            "Preview",
            Style::default().fg(t.subtle_fg.into()),
        )),
        &t,
    );
    let inner = section_inner(rect);
    let text = if modal.preview_lines.is_empty() {
        modal
            .selected_hit()
            .map(|h| h.snippet.clone())
            .unwrap_or_default()
    } else {
        modal.preview_lines.join("\n\n")
    };
    if text.trim().is_empty() {
        return;
    }
    let lines = crate::markdown::render_markdown_with_width(&text, inner.width);
    let max_scroll = lines.len().saturating_sub(inner.height as usize);
    if modal.preview_scroll as usize > max_scroll {
        modal.preview_scroll = max_scroll as u16;
    }
    let scroll = modal.preview_scroll as usize;
    for (i, line) in lines.iter().enumerate().skip(scroll) {
        let display_row = i - scroll;
        if display_row as u16 >= inner.height {
            break;
        }
        f.render_widget(
            line.clone(),
            Rect {
                x: inner.x,
                y: inner.y + display_row as u16,
                width: inner.width,
                height: 1,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wm::modal::ModalOverlay;

    #[test]
    fn long_query_keeps_cursor_in_single_line_viewport() {
        use ratatui::{Terminal, backend::TestBackend};

        let mut modal = HistorySearchModal::default();
        modal.open();
        modal.editor.replace_with("abcdefghijkl");
        let mut terminal = Terminal::new(TestBackend::new(20, 5)).unwrap();
        terminal
            .draw(|frame| render_query_row(frame, Rect::new(2, 1, 8, 3), &mut modal))
            .unwrap();
        assert_eq!(modal.query_scroll, 5);
        assert_eq!(modal.cursor_position(), Some((9, 3)));
        assert!(!modal.handle_mouse(&MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 3,
            row: 3,
            modifiers: crossterm::event::KeyModifiers::NONE,
        }));
        assert_eq!(modal.editor.cursor(), 6);
        assert_eq!(modal.cursor_position(), Some((3, 3)));

        terminal
            .draw(|frame| render_query_row(frame, Rect::new(2, 1, 1, 2), &mut modal))
            .unwrap();
        assert_eq!(modal.cursor_position(), None);
    }

    #[test]
    fn narrow_layout_keeps_the_query_and_a_result_visible() {
        use ratatui::{Terminal, backend::TestBackend};

        let mut modal = HistorySearchModal::default();
        modal.open();
        modal.editor.replace_with("needle");
        modal.set_results(vec![hit("session", 1, "result")], String::new());
        let app = crate::app::AppState::default();
        let theme = crate::theme::theme();
        let mut terminal = Terminal::new(TestBackend::new(40, 18)).unwrap();
        for height in [7, 10, 14] {
            let area = Rect::new(2, 2, 36, height);
            terminal
                .draw(|frame| modal.render_content(frame, area, &app, &theme))
                .unwrap();
            let query = modal.last_input_rect.unwrap();
            assert!(query.height >= 1);
            assert!(area.contains(modal.cursor_position().unwrap().into()));
            let text: String = (query.x..query.right())
                .map(|x| terminal.backend().buffer()[(x, query.y)].symbol())
                .collect();
            assert!(text.contains("needle"), "query must remain visible: {text}");
            let results = modal.results_content_rect.unwrap();
            assert!(results.height >= 1);
            assert!(results.y >= query.bottom());
            assert!(results.bottom() <= area.bottom());
            assert_eq!(modal.click_result(results.x, results.y), Some(0));
        }
    }

    fn hit(sid: &str, seq: u64, snippet: &str) -> HistoryHit {
        HistoryHit {
            location: atman_runtime::history_search::HistoryLocation::Indexed {
                index: "/index.db".into(),
                session: sid.into(),
                seq,
            },
            session_id: sid.into(),
            seq,
            ts: "2026-07-08T00:00:00".into(),
            kind: "user_msg".into(),
            snippet: snippet.into(),
            preview: vec![format!("preview {seq}: {snippet}")],
        }
    }

    #[test]
    fn open_resets_state() {
        let mut m = HistorySearchModal::default();
        m.results.push(hit("a", 1, "stale").into());
        m.error = Some("stale".into());
        m.open();
        assert!(m.open);
        assert!(m.results.is_empty());
        assert!(m.error.is_none());
        assert_eq!(m.editor.buf(), "");
    }

    #[test]
    fn set_results_replaces_and_resets_selection() {
        let mut m = HistorySearchModal {
            selected: 5,
            ..Default::default()
        };
        m.set_results(vec![hit("a", 1, "foo"), hit("b", 2, "bar")], "foo".into());
        assert_eq!(m.selected, 0);
        assert_eq!(m.results.len(), 2);
        assert_eq!(m.last_query, "foo");
    }

    #[test]
    fn move_down_clamps_at_end() {
        let mut m = HistorySearchModal::default();
        m.set_results(vec![hit("a", 1, ""), hit("b", 2, "")], "q".into());
        m.move_down();
        m.move_down();
        m.move_down();
        assert_eq!(m.selected, 1);
    }

    #[test]
    fn scope_toggle_flips() {
        assert_eq!(
            HistorySearchScope::Session.toggle(),
            HistorySearchScope::Project
        );
        assert_eq!(
            HistorySearchScope::Project.toggle(),
            HistorySearchScope::Session
        );
    }

    #[test]
    fn highlight_snippet_splits_at_match() {
        let spans = highlight_snippet("hello world foo", "world");
        assert_eq!(spans.len(), 3);
        let text: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, "hello world foo");
    }

    #[test]
    fn highlight_snippet_case_insensitive() {
        let spans = highlight_snippet("Hello WORLD", "world");
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].content.as_ref(), "Hello ");
        assert_eq!(spans[1].content.as_ref(), "WORLD");
    }

    #[test]
    fn highlight_snippet_uses_original_utf8_boundaries() {
        let spans = highlight_snippet("İstanbul 東京 Ð", "i");
        assert_eq!(spans[0].content.as_ref(), "İ");
        assert_eq!(spans[1].content.as_ref(), "stanbul 東京 Ð");
    }

    #[test]
    fn highlight_snippet_empty_query_returns_single_span() {
        let spans = highlight_snippet("plain text", "");
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].content.as_ref(), "plain text");
    }

    #[test]
    fn click_result_maps_row_to_index() {
        use ratatui::{Terminal, backend::TestBackend};

        let mut m = HistorySearchModal::default();
        m.set_results((0..20).map(|i| hit("a", i, "result")).collect(), "q".into());
        let mut terminal = Terminal::new(TestBackend::new(100, 15)).unwrap();
        let section = Rect::new(10, 5, 80, 6);
        terminal
            .draw(|frame| render_results_row(frame, section, &mut m, 0))
            .unwrap();
        assert_eq!(m.click_result(10, 5), None, "header should not select");
        assert_eq!(m.click_result(10, 6), None, "spacer should not select");
        assert_eq!(m.click_result(10, 7), Some(0));
        assert_eq!(m.click_result(10, 10), Some(3));
        assert_eq!(m.click_result(10, 11), None, "outside viewport");

        m.selected = 19;
        terminal
            .draw(|frame| render_results_row(frame, section, &mut m, 0))
            .unwrap();
        assert_eq!(m.click_result(10, 7), Some(16));
        assert_eq!(m.click_result(89, 10), Some(19));
        assert!(m.handle_mouse(&MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 10,
            row: 7,
            modifiers: crossterm::event::KeyModifiers::NONE,
        }));
        assert_eq!(m.selected_hit().unwrap().seq, 16);
        assert_eq!(m.preview_lines, ["preview 16: result"]);
    }

    #[test]
    fn mouse_hints_share_keyboard_actions() {
        use ratatui::{Terminal, backend::TestBackend};
        let mut modal = HistorySearchModal::default();
        let mut terminal = Terminal::new(TestBackend::new(80, 3)).unwrap();
        terminal
            .draw(|frame| render_help_bar(frame, Rect::new(0, 1, 80, 1), &mut modal))
            .unwrap();
        for (rect, action) in &modal.help_hits {
            assert_eq!(
                modal.mouse_action(&MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: rect.x,
                    row: rect.y,
                    modifiers: crossterm::event::KeyModifiers::NONE,
                }),
                Some(action.clone())
            );
        }
        assert_eq!(
            modal
                .help_hits
                .iter()
                .map(|(_, action)| action.clone())
                .collect::<Vec<_>>(),
            [KeyAction::Submit, KeyAction::Tab, KeyAction::Escape]
        );
    }
}
