use crate::control::{ControlTicket, FlowPlacement, ViewAddress};
use crate::keys::KeyAction;
use crate::wm::modal::ModalAction;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use uuid::Uuid;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HandoffPeerDiagnostic {
    pub process_id: Option<u32>,
    pub role: Option<String>,
    pub presentation: Option<String>,
    pub transport_generation: String,
    pub endpoint: Option<String>,
    pub live: bool,
    pub is_self: bool,
    pub owns_session: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HandoffRecordDiagnostic {
    pub request_id: Uuid,
    pub phase: String,
    pub source: HandoffPeerDiagnostic,
    pub destination: HandoffPeerDiagnostic,
    pub has_receipt: bool,
    pub supersedes: Option<Uuid>,
    pub stale_cleanable: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HandoffConflict {
    pub flow: ViewAddress,
    pub placement: FlowPlacement,
    pub session_id: Uuid,
    pub session_title: Option<String>,
    pub error: String,
    pub current_owner: Option<HandoffPeerDiagnostic>,
    pub pending_records: Vec<HandoffRecordDiagnostic>,
}

impl HandoffConflict {
    pub fn cleanable_stale_count(&self) -> usize {
        self.pending_records
            .iter()
            .filter(|record| record.stale_cleanable)
            .count()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ConflictAction {
    CleanAndRetry,
    Retry,
    Dismiss,
}

pub struct HandoffConflictModal {
    pub conflict: HandoffConflict,
    pending: Option<ControlTicket>,
    pending_clean: bool,
    scroll: u16,
    max_scroll: u16,
    body_rect: Option<Rect>,
    action_hits: Vec<(ConflictAction, Rect)>,
    hovered_action: Option<usize>,
    dismissed: bool,
}

impl std::fmt::Debug for HandoffConflictModal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HandoffConflictModal")
            .field("session_id", &self.conflict.session_id)
            .field("pending", &self.pending.is_some())
            .field("dismissed", &self.dismissed)
            .finish()
    }
}

impl HandoffConflictModal {
    pub fn new(conflict: HandoffConflict) -> Self {
        Self {
            conflict,
            pending: None,
            pending_clean: false,
            scroll: 0,
            max_scroll: 0,
            body_rect: None,
            action_hits: Vec::new(),
            hovered_action: None,
            dismissed: false,
        }
    }

    pub fn update(&mut self, conflict: HandoffConflict) {
        self.conflict = conflict;
        self.pending = None;
        self.pending_clean = false;
        self.scroll = 0;
        self.max_scroll = 0;
        self.dismissed = false;
        self.action_hits.clear();
        self.hovered_action = None;
    }

    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub fn is_dismissed(&self) -> bool {
        self.dismissed
    }

    pub fn owns_reply(&self, ticket: Option<&ControlTicket>) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|pending| ticket == Some(pending))
    }

    pub fn fail_pending(&mut self, ticket: Option<&ControlTicket>, error: String) -> bool {
        if !self.owns_reply(ticket) {
            return false;
        }
        self.pending = None;
        self.pending_clean = false;
        self.conflict.error = error;
        true
    }

    fn dispatch(&mut self, action: ConflictAction, tx: Option<&crate::ControlSender>) {
        match action {
            ConflictAction::Dismiss => {
                self.pending = None;
                self.pending_clean = false;
                self.dismissed = true;
            }
            ConflictAction::CleanAndRetry => {
                if self.pending.is_some() || self.conflict.cleanable_stale_count() == 0 {
                    return;
                }
                self.send_resolution(true, tx);
            }
            ConflictAction::Retry => {
                if self.pending.is_some() {
                    return;
                }
                self.send_resolution(false, tx);
            }
        }
    }

    fn send_resolution(&mut self, settle_stale: bool, tx: Option<&crate::ControlSender>) {
        let Some(tx) = tx else {
            self.conflict.error = "Host control channel is unavailable".into();
            return;
        };
        let command = crate::TuiControl::ResolveHandoffConflict {
            flow: self.conflict.flow.clone(),
            placement: self.conflict.placement,
            settle_stale,
        };
        match tx.send_tracked(command) {
            Ok(Some(ticket)) => {
                self.pending = Some(ticket);
                self.pending_clean = settle_stale;
            }
            Ok(None) => {
                self.pending = None;
                self.pending_clean = false;
            }
            Err(_) => {
                self.conflict.error = "Host control channel closed".into();
            }
        }
    }

    pub fn handle_mouse(
        &mut self,
        event: &crossterm::event::MouseEvent,
        _app: &mut crate::app::AppState,
        tx: Option<&crate::ControlSender>,
    ) {
        use crossterm::event::{MouseButton, MouseEventKind};
        let point = (event.column, event.row).into();
        let hit = self
            .action_hits
            .iter()
            .position(|(_, rect)| rect.contains(point));
        match event.kind {
            MouseEventKind::Moved => self.hovered_action = hit,
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(index) = hit {
                    let action = self.action_hits[index].0;
                    self.dispatch(action, tx);
                }
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                if self.body_rect.is_some_and(|rect| rect.contains(point)) =>
            {
                self.scroll = if event.kind == MouseEventKind::ScrollUp {
                    self.scroll.saturating_sub(3)
                } else {
                    self.scroll.saturating_add(3).min(self.max_scroll)
                };
            }
            _ => {}
        }
    }

    fn build_lines(&self, t: &crate::theme::Theme) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        let short_session = short_id(&self.conflict.session_id.to_string());
        let session_label = match self.conflict.session_title.as_deref().map(sanitize_inline) {
            Some(title) if !title.is_empty() => format!("{title} ({short_session})"),
            _ => format!("Session {short_session}"),
        };
        let error_text = sanitize_inline(&self.conflict.error);
        lines.push(Line::from(vec![
            Span::styled("Session: ", Style::default().fg(t.subtle_fg.into())),
            Span::styled(
                session_label,
                Style::default()
                    .fg(t.tinted_fg.into())
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
        lines.push(Line::from(vec![
            Span::styled("Error: ", Style::default().fg(t.error.into())),
            Span::styled(error_text, Style::default().fg(t.error.into())),
        ]));
        lines.push(Line::default());

        lines.push(Line::from(Span::styled(
            "Current Owner",
            Style::default()
                .fg(t.accent.into())
                .add_modifier(Modifier::BOLD),
        )));
        if let Some(owner) = &self.conflict.current_owner {
            lines.push(Line::from(vec![
                Span::raw("  "),
                Span::styled(format_peer(owner), Style::default().fg(t.tinted_fg.into())),
            ]));
            if let Some(endpoint) = &owner.endpoint {
                lines.push(Line::from(Span::styled(
                    format!(
                        "  endpoint {} · gen {}",
                        sanitize_inline(endpoint),
                        short_id(&sanitize_inline(&owner.transport_generation))
                    ),
                    Style::default().fg(t.subtle_fg.into()),
                )));
            }
        } else {
            lines.push(Line::from(Span::styled(
                "  No live host currently advertises ownership of this session.",
                Style::default().fg(t.subtle_fg.into()),
            )));
        }

        if !self.conflict.pending_records.is_empty() {
            lines.push(Line::default());
            lines.push(Line::from(Span::styled(
                format!(
                    "Unfinished Handoff Records ({})",
                    self.conflict.pending_records.len()
                ),
                Style::default()
                    .fg(t.warn.into())
                    .add_modifier(Modifier::BOLD),
            )));
            for record in &self.conflict.pending_records {
                let (tag, tag_color) = if record.stale_cleanable {
                    ("cleanable", t.success)
                } else {
                    ("protected", t.warn)
                };
                lines.push(Line::from(vec![
                    Span::raw("  • "),
                    Span::styled(
                        short_id(&record.request_id.to_string()),
                        Style::default()
                            .fg(t.tinted_fg.into())
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("  phase={}  ", sanitize_inline(&record.phase)),
                        Style::default().fg(t.subtle_fg.into()),
                    ),
                    Span::styled(
                        format!("[{tag}]"),
                        Style::default()
                            .fg(tag_color.into())
                            .add_modifier(Modifier::BOLD),
                    ),
                ]));
                lines.push(Line::from(Span::styled(
                    format!(
                        "    {} -> {}{}",
                        format_peer(&record.source),
                        format_peer(&record.destination),
                        if record.has_receipt {
                            " · has receipt"
                        } else {
                            ""
                        }
                    ),
                    Style::default().fg(t.subtle_fg.into()),
                )));
            }
        }

        lines.push(Line::default());
        let cleanable = self.conflict.cleanable_stale_count();
        let guidance = if cleanable > 0 {
            format!(
                "{cleanable} stale uninstalled record(s) can be safely settled without breaking single-writer locks, then takeover will retry. Or press Esc to leave the session untouched."
            )
        } else {
            "No stale handoff records can be safely cleared. Wait for the owning process to finish or exit, then retry — or press Esc to cancel.".to_owned()
        };
        lines.push(Line::from(Span::styled(
            guidance,
            Style::default().fg(t.subtle_fg.into()),
        )));
        lines
    }
}

fn sanitize_inline(text: &str) -> String {
    crate::history::summary::clean_text(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}

fn format_peer(peer: &HandoffPeerDiagnostic) -> String {
    let mut parts = Vec::new();
    if let Some(pid) = peer.process_id {
        parts.push(format!("PID {pid}"));
    } else {
        parts.push(format!(
            "gen {}",
            short_id(&sanitize_inline(&peer.transport_generation))
        ));
    }
    if let Some(role) = &peer.role {
        let role = sanitize_inline(role);
        if !role.is_empty() {
            parts.push(role);
        }
    }
    if let Some(pres) = &peer.presentation {
        let pres = sanitize_inline(pres);
        if !pres.is_empty() {
            parts.push(pres);
        }
    }
    if peer.is_self {
        parts.push("this host".into());
    } else if peer.live {
        parts.push("live".into());
    } else {
        parts.push("exited".into());
    }
    if peer.owns_session {
        parts.push("owns session".into());
    }
    parts.join(" · ")
}

fn render_footer(
    f: &mut ratatui::Frame,
    rect: Rect,
    modal: &mut HandoffConflictModal,
    animation_frame: u32,
    t: &crate::theme::Theme,
) {
    modal.action_hits.clear();
    if rect.height == 0 || rect.width == 0 {
        return;
    }
    if modal.is_pending() {
        let label = if modal.pending_clean {
            "Settling stale handoff records and retrying"
        } else {
            "Retrying session handoff"
        };
        let status_h = u16::from(rect.height >= 4);
        if status_h > 0 {
            f.render_widget(
                Paragraph::new(crate::loading::line(label, animation_frame, rect.width)),
                Rect::new(rect.x, rect.y, rect.width, 1),
            );
        }
        let button_y = rect.y + status_h;
        let button_h = rect.height.saturating_sub(status_h).min(3);
        let button_w = rect.width.min(20);
        let button_x = rect.x + rect.width.saturating_sub(button_w) / 2;
        let button = Rect::new(button_x, button_y, button_w, button_h);
        crate::settings_form::render_action(
            f,
            button,
            &crate::settings_form::Action {
                label: "Cancel",
                shortcut: "Esc",
                hovered: modal.hovered_action == Some(0),
                ..Default::default()
            },
            t,
        );
        modal.action_hits.push((ConflictAction::Dismiss, button));
        return;
    }

    let cleanable = modal.conflict.cleanable_stale_count() > 0;
    let actions: Vec<(&str, &str, ConflictAction)> = if cleanable {
        vec![
            (
                "Clean stale & retry",
                "Enter/F",
                ConflictAction::CleanAndRetry,
            ),
            ("Retry", "R", ConflictAction::Retry),
            ("Leave it", "Esc", ConflictAction::Dismiss),
        ]
    } else {
        vec![
            ("Retry", "Enter/R", ConflictAction::Retry),
            ("Leave it", "Esc", ConflictAction::Dismiss),
        ]
    };

    let gap = u16::from(rect.width >= actions.len() as u16 * 4);
    let available = rect.width.saturating_sub(gap * (actions.len() as u16 - 1));
    let desired: Vec<u16> = actions
        .iter()
        .map(|(label, shortcut, _)| (label.len() + shortcut.len() + 4) as u16)
        .collect();
    let desired_total = desired.iter().sum::<u16>();
    let mut x = rect.x;
    for (index, (label, shortcut, action)) in actions.iter().enumerate() {
        let width = if index + 1 == actions.len() {
            rect.right().saturating_sub(x)
        } else if available >= desired_total {
            desired[index] + (available - desired_total) / actions.len() as u16
        } else {
            (u32::from(available) * u32::from(desired[index]) / u32::from(desired_total)) as u16
        };
        let button = Rect::new(x, rect.y, width, rect.height.min(3));
        crate::settings_form::render_action(
            f,
            button,
            &crate::settings_form::Action {
                label,
                shortcut,
                hovered: modal.hovered_action == Some(index),
                ..Default::default()
            },
            t,
        );
        modal.action_hits.push((*action, button));
        x = button.right().saturating_add(gap).min(rect.right());
    }
    if rect.height > 3 {
        let hint = if cleanable {
            "Enter/F: settle stale records & retry · R: retry · Esc: leave untouched · ↑↓: scroll"
        } else {
            "Enter/R: retry · Esc: leave untouched · ↑↓: scroll"
        };
        f.render_widget(
            Paragraph::new(crate::width::truncate(hint, rect.width as usize))
                .style(Style::default().fg(t.subtle_fg.into())),
            Rect::new(rect.x, rect.y + 3, rect.width, 1),
        );
    }
}

impl crate::wm::modal::ModalOverlay for HandoffConflictModal {
    fn render_content(
        &mut self,
        f: &mut ratatui::Frame,
        area: Rect,
        app: &crate::app::AppState,
        t: &crate::theme::Theme,
    ) {
        self.action_hits.clear();
        self.body_rect = None;
        if area.height == 0 || area.width == 0 {
            return;
        }
        let footer_h: u16 = if area.height >= 9 {
            4
        } else {
            area.height.min(3)
        };
        let body_h = area.height.saturating_sub(footer_h);
        let body_rect = Rect::new(area.x, area.y, area.width, body_h);
        self.body_rect = Some(body_rect);
        let lines = self.build_lines(t);
        let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
        let total_rows = paragraph.line_count(body_rect.width);
        self.max_scroll = total_rows.saturating_sub(usize::from(body_rect.height)) as u16;
        self.scroll = self.scroll.min(self.max_scroll);
        f.render_widget(paragraph.scroll((self.scroll, 0)), body_rect);
        let footer_rect = Rect::new(area.x, area.y.saturating_add(body_h), area.width, footer_h);
        render_footer(f, footer_rect, self, app.animation_frame, t);
    }

    fn handle_key(
        &mut self,
        action: &KeyAction,
        app: &mut crate::app::AppState,
        tx: Option<&crate::ControlSender>,
    ) -> Option<ModalAction> {
        match action {
            KeyAction::Escape
            | KeyAction::Char('c')
            | KeyAction::Char('C')
            | KeyAction::Char('q') => {
                self.dispatch(ConflictAction::Dismiss, tx);
            }
            KeyAction::Submit => {
                if self.conflict.cleanable_stale_count() > 0 {
                    self.dispatch(ConflictAction::CleanAndRetry, tx);
                } else {
                    self.dispatch(ConflictAction::Retry, tx);
                }
            }
            KeyAction::Char('f') | KeyAction::Char('F') => {
                self.dispatch(ConflictAction::CleanAndRetry, tx);
            }
            KeyAction::Char('r') | KeyAction::Char('R') => {
                self.dispatch(ConflictAction::Retry, tx);
            }
            KeyAction::HistoryUp => {
                self.scroll = self.scroll.saturating_sub(1);
            }
            KeyAction::HistoryDown => {
                self.scroll = self.scroll.saturating_add(1).min(self.max_scroll);
            }
            KeyAction::PageUp => {
                self.scroll = self.scroll.saturating_sub(6);
            }
            KeyAction::PageDown => {
                self.scroll = self.scroll.saturating_add(6).min(self.max_scroll);
            }
            KeyAction::Quit => app.should_quit = true,
            _ => {}
        }
        Some(ModalAction::Consumed)
    }

    fn cursor_position(&self) -> Option<(u16, u16)> {
        None
    }

    fn title(&self) -> Line<'static> {
        let t = crate::theme::theme();
        Line::from(Span::styled(
            "Session Handoff Blocked",
            Style::default()
                .fg(t.warn.into())
                .add_modifier(Modifier::BOLD),
        ))
    }

    fn icon(&self) -> &str {
        "!"
    }

    fn accent(&self, t: &crate::theme::Theme) -> ratatui::style::Color {
        t.warn.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wm::modal::ModalOverlay;

    fn sample_conflict(cleanable: bool) -> HandoffConflict {
        let session_id = Uuid::now_v7();
        let owner = HandoffPeerDiagnostic {
            process_id: Some(3831311),
            role: Some("tui".into()),
            presentation: Some("attached".into()),
            transport_generation: Uuid::now_v7().to_string(),
            endpoint: Some("127.0.0.1:38151".into()),
            live: true,
            is_self: false,
            owns_session: true,
        };
        HandoffConflict {
            flow: ViewAddress::Instance(atman_runtime::flow_store::FlowRef {
                session_id: session_id.into(),
                instance_id: atman_rt::FlowInstanceId(session_id.into()),
            }),
            placement: FlowPlacement::Main,
            session_id,
            session_title: Some("Bit audit".into()),
            error: "handoff host identities are invalid".into(),
            current_owner: Some(owner.clone()),
            pending_records: vec![HandoffRecordDiagnostic {
                request_id: Uuid::now_v7(),
                phase: "releasing".into(),
                source: HandoffPeerDiagnostic {
                    process_id: None,
                    role: None,
                    presentation: None,
                    transport_generation: Uuid::now_v7().to_string(),
                    endpoint: None,
                    live: false,
                    is_self: false,
                    owns_session: false,
                },
                destination: HandoffPeerDiagnostic {
                    owns_session: false,
                    ..owner
                },
                has_receipt: false,
                supersedes: Some(Uuid::now_v7()),
                stale_cleanable: cleanable,
            }],
        }
    }

    fn test_control_channel() -> (
        crate::ControlSender,
        tokio::sync::mpsc::UnboundedReceiver<crate::control::BoundControl>,
    ) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let flow = atman_runtime::flow_store::FlowRef {
            session_id: Uuid::now_v7().into(),
            instance_id: atman_rt::FlowInstanceId(Uuid::now_v7().into()),
        };
        let binding = crate::control::ViewBinding {
            view_id: Uuid::now_v7(),
            revision: 1,
            flow: ViewAddress::Instance(flow),
        };
        let (sender, _replies) = crate::ControlSender::for_flow(binding, tx);
        (sender, rx)
    }

    #[test]
    fn renders_cleanly_across_viewport_sizes_and_dispatches_mouse_clicks() {
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        use ratatui::{Terminal, backend::TestBackend};

        let (tx, mut rx) = test_control_channel();
        let mut app = crate::app::AppState::default();
        let theme = crate::theme::theme();
        let mut modal = HandoffConflictModal::new(sample_conflict(true));
        let mut terminal = Terminal::new(TestBackend::new(100, 32)).unwrap();
        for width in [20, 48, 84] {
            for height in [6, 14, 24] {
                let area = Rect::new(2, 1, width, height);
                terminal
                    .draw(|frame| modal.render_content(frame, area, &app, &theme))
                    .unwrap();
                for (_, rect) in &modal.action_hits {
                    assert!(rect.x >= area.x && rect.y >= area.y);
                    assert!(rect.right() <= area.right() && rect.bottom() <= area.bottom());
                }
                for pair in modal.action_hits.windows(2) {
                    assert!(pair[0].1.right() <= pair[1].1.x);
                }
            }
        }
        let clean_btn = modal.action_hits[0].1;
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: clean_btn.x,
            row: clean_btn.y,
            modifiers: KeyModifiers::NONE,
        };
        modal.handle_mouse(&click, &mut app, Some(&tx));
        assert!(modal.is_pending());
        let sent = rx.try_recv().unwrap();
        assert!(matches!(
            sent.command,
            crate::TuiControl::ResolveHandoffConflict {
                settle_stale: true,
                ..
            }
        ));
    }

    #[test]
    fn enter_dispatches_clean_when_stale_and_retry_otherwise() {
        let (tx, mut rx) = test_control_channel();
        let mut app = crate::app::AppState::default();

        let mut cleanable = HandoffConflictModal::new(sample_conflict(true));
        cleanable.handle_key(&KeyAction::Submit, &mut app, Some(&tx));
        assert!(cleanable.is_pending());
        let sent = rx.try_recv().unwrap();
        assert!(cleanable.owns_reply(Some(&sent.ticket)));
        assert!(matches!(
            sent.command,
            crate::TuiControl::ResolveHandoffConflict {
                settle_stale: true,
                ..
            }
        ));

        let mut non_cleanable = HandoffConflictModal::new(sample_conflict(false));
        non_cleanable.handle_key(&KeyAction::Submit, &mut app, Some(&tx));
        assert!(non_cleanable.is_pending());
        let sent = rx.try_recv().unwrap();
        assert!(matches!(
            sent.command,
            crate::TuiControl::ResolveHandoffConflict {
                settle_stale: false,
                ..
            }
        ));
    }

    #[test]
    fn escape_dismisses_modal_and_invalidates_inflight_reply() {
        let (tx, mut rx) = test_control_channel();
        let mut app = crate::app::AppState::default();
        let mut modal = HandoffConflictModal::new(sample_conflict(true));
        modal.handle_key(&KeyAction::Char('f'), &mut app, Some(&tx));
        let sent = rx.try_recv().unwrap();
        assert!(modal.owns_reply(Some(&sent.ticket)));
        modal.handle_key(&KeyAction::Escape, &mut app, Some(&tx));
        assert!(modal.is_dismissed());
        assert!(!modal.is_pending());
        assert!(!modal.owns_reply(Some(&sent.ticket)));
    }

    #[test]
    fn clamps_scroll_and_sanitizes_control_sequences() {
        use ratatui::{Terminal, backend::TestBackend};

        let mut conflict = sample_conflict(true);
        conflict.session_title = Some("\x1b[31mEvil\nTitle\x1b[0m".into());
        conflict.error = "bad\r\n\x1b[32merror".into();
        let mut modal = HandoffConflictModal::new(conflict);
        let mut app = crate::app::AppState::default();
        let theme = crate::theme::theme();
        let lines = modal.build_lines(&theme);
        let rendered = lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!rendered.contains('\x1b'));
        assert!(rendered.contains("Evil Title"));
        assert!(rendered.contains("bad error"));

        let mut terminal = Terminal::new(TestBackend::new(80, 14)).unwrap();
        terminal
            .draw(|frame| modal.render_content(frame, Rect::new(0, 0, 80, 14), &app, &theme))
            .unwrap();
        for _ in 0..40 {
            modal.handle_key(&KeyAction::PageDown, &mut app, None);
        }
        assert!(modal.scroll <= modal.max_scroll);
    }
}
