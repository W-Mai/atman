use std::sync::Arc;

use atman_runtime::goal::{GoalAction, GoalController};
use crossterm::event::{MouseButton, MouseEventKind};
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    widgets::{Paragraph, Wrap},
};

use crate::input::{InputEditor, cursor_from_wrapped, wrapped_cursor_position};
use crate::keys::KeyAction;
use crate::settings_form::{Action, render_action, render_record};
use crate::wm::component::{
    EventCtx, HitRegion, RenderCtx, SizeHint, WindowComponent, WmCommand, WmEvent, WmEventResult,
};

pub(crate) fn command(
    control: &GoalController,
    target: Option<String>,
    action: GoalAction,
) -> WmCommand {
    let record = control.record();
    WmCommand::GoalControl {
        request_id: None,
        target,
        goal_id: record.as_ref().map(|g| g.id.clone()),
        revision: record.map(|g| g.revision),
        action,
    }
}

pub struct GoalPanelContent {
    session: Option<Arc<atman_runtime::Session>>,
    remote: Option<Arc<crate::RemoteGoal>>,
    snapshot: Option<Arc<atman_runtime::flow_runtime::FlowViewSnapshot>>,
    selected: usize,
    focus: usize,
    hover: Option<usize>,
    hits: Vec<(usize, Rect)>,
    text_rect: Rect,
    editor: Option<InputEditor>,
    edit_revision: Option<(String, u64)>,
    edit_head: Option<atman_proto::history::HistoryHead>,
    edit_target: Option<String>,
    creating: bool,
    scroll: u16,
    confirm_clear: bool,
    cursor_visible: bool,
    pending_save: Option<u64>,
    save_error: Option<String>,
}

impl GoalPanelContent {
    pub fn new(session: Arc<atman_runtime::Session>) -> Self {
        Self::with_source(Some(session), None)
    }

    pub fn remote(goal: Arc<crate::RemoteGoal>) -> Self {
        Self::with_source(None, Some(goal))
    }

    fn with_source(
        session: Option<Arc<atman_runtime::Session>>,
        remote: Option<Arc<crate::RemoteGoal>>,
    ) -> Self {
        Self {
            session,
            remote,
            snapshot: None,
            selected: 0,
            focus: 4,
            hover: None,
            hits: vec![],
            text_rect: Rect::default(),
            editor: None,
            edit_revision: None,
            edit_head: None,
            edit_target: None,
            creating: false,
            scroll: 0,
            confirm_clear: false,
            cursor_visible: false,
            pending_save: None,
            save_error: None,
        }
    }

    fn choices(&self) -> Vec<(Option<String>, Option<Arc<GoalController>>)> {
        let Some(session) = &self.session else {
            return vec![(None, None)];
        };
        let mut entries = vec![(None, Some(session.goal_control.clone()))];
        if self.snapshot.is_some() {
            return entries;
        }
        entries.extend(
            session
                .flow_registry
                .managed_goals()
                .into_iter()
                .map(|(h, c)| (Some(h), Some(c))),
        );
        entries
    }

    fn presentation(
        &self,
        target: &Option<String>,
        control: Option<&GoalController>,
    ) -> crate::agent_presentation::GoalPresentation {
        if let Some(snapshot) = &self.snapshot {
            return crate::agent_presentation::GoalPresentation::for_instance(snapshot);
        }
        if let Some(remote) = &self.remote {
            return remote.record.as_ref().map_or_else(
                || crate::agent_presentation::GoalPresentation {
                    status: "No goal".into(),
                    action: None,
                    action_label: "No goal",
                },
                |goal| {
                    crate::agent_presentation::GoalPresentation::for_record(goal, remote.editable)
                },
            );
        }
        target
            .as_ref()
            .and_then(|handle| self.session.as_ref()?.flow_registry.lookup(handle).ok())
            .and_then(|entry| crate::agent_presentation::GoalPresentation::for_flow(&entry))
            .unwrap_or_else(|| {
                crate::agent_presentation::GoalPresentation::new(
                    &control.expect("native goal controller").snapshot(),
                )
            })
    }

    fn record(
        &self,
        control: Option<&GoalController>,
    ) -> Option<atman_runtime::memory::goal::GoalRecord> {
        if let Some(remote) = &self.remote {
            return remote.record.clone();
        }
        self.snapshot.as_ref().map_or_else(
            || control.and_then(GoalController::record),
            |snapshot| snapshot.status.goal.clone(),
        )
    }

    fn goal_command(
        &mut self,
        control: Option<&GoalController>,
        target: Option<String>,
        action: GoalAction,
    ) -> WmCommand {
        let record = self.record(control);
        self.send_goal(target, record.map(|g| (g.id, g.revision)), action, false)
    }

    fn send_goal(
        &mut self,
        target: Option<String>,
        expected: Option<(String, u64)>,
        action: GoalAction,
        saving: bool,
    ) -> WmCommand {
        static NEXT_SAVE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let request_id = (saving || self.remote.is_some())
            .then(|| NEXT_SAVE.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
        self.pending_save = request_id;
        self.save_error = None;
        if let Some(remote) = &self.remote {
            let head = self
                .edit_head
                .clone()
                .filter(|_| saving)
                .unwrap_or_else(|| remote.head.clone());
            return WmCommand::EditRemoteGoal {
                request_id: request_id.expect("remote goal requests are tracked"),
                edit: Box::new(remote.edit(head, expected, action)),
            };
        }
        let (goal_id, revision) = expected.unzip();
        WmCommand::GoalControl {
            request_id,
            target,
            goal_id,
            revision,
            action,
        }
    }

    fn activate(&mut self, index: usize) -> Vec<WmCommand> {
        if self.pending_save.is_some()
            || self.remote.as_ref().is_some_and(|remote| !remote.editable)
        {
            return vec![];
        }
        let choices = self.choices();
        let (target, control) = &choices[self.selected.min(choices.len() - 1)];
        let control = control.as_deref();
        match index {
            0 if self.editor.is_none() => {
                self.selected = (self.selected + 1) % choices.len();
                self.scroll = 0;
                self.confirm_clear = false;
                vec![]
            }
            1 if self.editor.is_none() && self.record(control).is_some() => self
                .presentation(target, control)
                .action
                .map(|action| vec![self.goal_command(control, target.clone(), action)])
                .unwrap_or_default(),
            2 => {
                if let Some(editor) = self.editor.as_ref() {
                    if editor.buf().trim().is_empty() {
                        self.save_error = Some("Enter an objective before saving.".into());
                        return vec![];
                    }
                    let text = editor.buf().into();
                    let action = if self.creating {
                        GoalAction::Create { text }
                    } else {
                        GoalAction::Set { text }
                    };
                    vec![self.send_goal(
                        self.edit_target.clone(),
                        self.edit_revision.clone(),
                        action,
                        true,
                    )]
                } else {
                    let record = self.record(control);
                    if record.is_none() {
                        return vec![];
                    }
                    let mut editor = InputEditor::default();
                    if let Some(goal) = &record {
                        editor.insert_str(&goal.objective);
                    }
                    self.edit_revision = record.map(|g| (g.id, g.revision));
                    self.edit_head = self.remote.as_ref().map(|remote| remote.head.clone());
                    self.creating = self.edit_revision.is_none();
                    self.edit_target = target.clone();
                    self.editor = Some(editor);
                    self.save_error = None;
                    self.focus = 2;
                    self.scroll = 0;
                    vec![]
                }
            }
            3 if self.record(control).is_some() && self.editor.is_none() => {
                if self.confirm_clear {
                    self.confirm_clear = false;
                    vec![self.goal_command(control, target.clone(), GoalAction::Clear)]
                } else {
                    self.confirm_clear = true;
                    vec![]
                }
            }
            4 if self.editor.is_none() => {
                self.edit_revision = self.record(control).map(|g| (g.id, g.revision));
                self.edit_head = self.remote.as_ref().map(|remote| remote.head.clone());
                self.edit_target = target.clone();
                self.creating = true;
                self.editor = Some(InputEditor::default());
                self.save_error = None;
                self.confirm_clear = false;
                self.focus = 2;
                self.scroll = 0;
                vec![]
            }
            _ => vec![],
        }
    }
}

impl WindowComponent for GoalPanelContent {
    fn set_flow_snapshot(&mut self, snapshot: Arc<atman_runtime::flow_runtime::FlowViewSnapshot>) {
        self.snapshot = Some(snapshot);
    }
    fn set_remote_goal(&mut self, goal: Arc<crate::RemoteGoal>) {
        if self
            .remote
            .as_ref()
            .is_some_and(|current| current.flow == goal.flow)
        {
            self.remote = Some(goal);
        }
    }
    fn render_content(&mut self, area: Rect, frame: &mut Frame, _: &RenderCtx) -> Vec<HitRegion> {
        self.hits.clear();
        self.cursor_visible = false;
        if area.width < 8 || area.height < 9 {
            return vec![];
        }
        let t = crate::theme::theme();
        let width = area.width.saturating_sub(4).min(88);
        let x = area.x + (area.width - width) / 2;
        let new_width = 14.min(width / 2);
        let top = Rect::new(x, area.y + 1, width.saturating_sub(new_width + 1), 3);
        let choices = self.choices();
        self.selected = self.selected.min(choices.len() - 1);
        let (target, control) = &choices[self.selected];
        let record = self.record(control.as_deref());
        let presentation = self.presentation(target, control.as_deref());
        let unavailable = self.remote.as_ref().is_some_and(|remote| !remote.editable);
        let name =
            target
                .as_deref()
                .unwrap_or(if self.snapshot.is_some() || self.remote.is_some() {
                    "Selected flow"
                } else {
                    "Main agent"
                });
        render_action(
            frame,
            top,
            &Action {
                label: &format!("Agent {} / {} · {name}", self.selected + 1, choices.len()),
                shortcut: "← →",
                focused: self.focus == 0,
                hovered: self.hover == Some(0),
                disabled: self.editor.is_some() || self.remote.is_some(),
            },
            &t,
        );
        self.hits.push((0, top));
        let new_rect = Rect::new(top.right() + 1, top.y, new_width, 3);
        render_action(
            frame,
            new_rect,
            &Action {
                label: "New goal",
                shortcut: "N",
                focused: self.focus == 4,
                hovered: self.hover == Some(4),
                disabled: self.editor.is_some() || unavailable,
            },
            &t,
        );
        self.hits.push((4, new_rect));
        let error_rows = self
            .save_error
            .as_ref()
            .map_or(0, |error| {
                crate::width::word_wrap(error, width.max(1) as usize).len() as u16
            })
            .min(area.height.saturating_sub(11));
        if let Some(error) = &self.save_error {
            frame.render_widget(
                Paragraph::new(error.as_str())
                    .wrap(Wrap { trim: false })
                    .style(Style::default().fg(t.error.into())),
                Rect::new(x, top.bottom(), width, error_rows),
            );
        }
        let body = Rect::new(
            x,
            top.bottom() + 1 + error_rows,
            width,
            area.height.saturating_sub(10 + error_rows),
        );
        render_record(frame, body, self.editor.is_some(), false, &t);
        self.text_rect = Rect::new(
            body.x + 2,
            body.y,
            body.width.saturating_sub(4),
            body.height,
        );
        let text = self
            .editor
            .as_ref()
            .map(|e| e.buf().to_owned())
            .unwrap_or_else(|| {
                let goal = record.as_ref();
                format!(
                    "{}\n\n{}{}",
                    presentation.status,
                    goal.map(|g| g.objective.as_str())
                        .unwrap_or("Create a goal for work that should continue across turns."),
                    goal.and_then(|g| g.pause.as_ref())
                        .map(|p| format!("\n\n{}", p.summary))
                        .unwrap_or_default()
                )
            });
        let wrapped = crate::width::word_wrap(&text, self.text_rect.width.max(1) as usize);
        self.scroll = self
            .scroll
            .min((wrapped.len() as u16).saturating_sub(self.text_rect.height));
        if let Some(editor) = &self.editor {
            let (row, col) = wrapped_cursor_position(
                editor.buf(),
                editor.cursor(),
                self.text_rect.width.max(1) as usize,
            );
            if row < self.scroll as usize {
                self.scroll = row as u16;
            }
            if row >= (self.scroll + self.text_rect.height) as usize {
                self.scroll = (row + 1).saturating_sub(self.text_rect.height as usize) as u16;
            }
            if self.text_rect.height > 0 {
                frame.set_cursor_position((
                    self.text_rect.x + col as u16,
                    self.text_rect.y + row as u16 - self.scroll,
                ));
                self.cursor_visible = true;
            }
        }
        frame.render_widget(
            Paragraph::new(text)
                .wrap(Wrap { trim: false })
                .scroll((self.scroll, 0))
                .style(Style::default().fg(t.tinted_fg.into())),
            self.text_rect,
        );
        let labels = [
            presentation.action_label,
            if self.pending_save.is_some() {
                "Saving…"
            } else if self.editor.is_some() {
                "Save"
            } else {
                "Edit"
            },
            if self.confirm_clear {
                "Confirm clear"
            } else {
                "Clear"
            },
        ];
        let button_w = width.saturating_sub(4) / 3;
        for (i, label) in labels.iter().enumerate() {
            let index = i + 1;
            let rect = Rect::new(
                x + i as u16 * (button_w + 2),
                area.bottom() - 4,
                button_w,
                3,
            );
            render_action(
                frame,
                rect,
                &Action {
                    label,
                    shortcut: if index == 2 && self.editor.is_some() {
                        "Ctrl+S"
                    } else {
                        "Enter"
                    },
                    focused: self.focus == index,
                    hovered: self.hover == Some(index),
                    disabled: (index == 1 && presentation.action.is_none())
                        || self.pending_save.is_some()
                        || unavailable
                        || (index == 2 && self.editor.is_none() && record.is_none())
                        || (index != 2 && (record.is_none() || self.editor.is_some())),
                },
                &t,
            );
            self.hits.push((index, rect));
        }
        frame.render_widget(
            Paragraph::new(
                if self.editor.is_some() && self.creating && self.edit_revision.is_some() {
                    "Ctrl+S replace current goal · Esc cancel"
                } else if self.editor.is_some() {
                    "Ctrl+S save · Esc discard · click to place cursor"
                } else {
                    "Tab focus · Space pause/resume · ↑↓ scroll · Esc close"
                },
            )
            .style(Style::default().fg(t.subtle_fg.into())),
            Rect::new(x, area.bottom() - 1, width, 1),
        );
        vec![]
    }

    fn handle_event(&mut self, event: &WmEvent, _: &mut EventCtx) -> WmEventResult {
        let mut commands = vec![];
        match event {
            WmEvent::GoalSaved { request_id, result } if self.pending_save == Some(*request_id) => {
                self.pending_save = None;
                match result {
                    Ok(()) => {
                        self.editor = None;
                        self.edit_revision = None;
                        self.edit_head = None;
                        self.save_error = None;
                        self.scroll = 0;
                    }
                    Err(error) => self.save_error = Some(error.clone()),
                }
            }
            WmEvent::GoalSaved { .. } => return WmEventResult::Ignored,
            _ if self.pending_save.is_some() => return WmEventResult::Consumed(vec![]),
            WmEvent::Mouse(mouse) => {
                let point = (mouse.column, mouse.row).into();
                self.hover = self
                    .hits
                    .iter()
                    .find(|(_, r)| r.contains(point))
                    .map(|(i, _)| *i);
                match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left) => {
                        if let Some(index) = self.hover {
                            self.focus = index;
                            commands = self.activate(index);
                        } else if self.text_rect.contains(point)
                            && let Some(editor) = &mut self.editor
                        {
                            editor.set_cursor(cursor_from_wrapped(
                                editor.buf(),
                                (mouse.row - self.text_rect.y + self.scroll) as usize,
                                (mouse.column - self.text_rect.x) as usize,
                                self.text_rect.width.max(1) as usize,
                            ));
                        }
                    }
                    MouseEventKind::ScrollUp => self.scroll = self.scroll.saturating_sub(3),
                    MouseEventKind::ScrollDown => self.scroll = self.scroll.saturating_add(3),
                    _ => {}
                }
            }
            WmEvent::Paste(text) if self.editor.is_some() => {
                self.editor.as_mut().unwrap().insert_str(text)
            }
            WmEvent::Key(key) if self.editor.is_some() => match key {
                KeyAction::Escape => {
                    self.editor = None;
                    self.edit_revision = None;
                    self.edit_head = None;
                    self.save_error = None;
                    self.confirm_clear = false;
                }
                KeyAction::Save => commands = self.activate(2),
                KeyAction::HistoryUp => {
                    self.editor
                        .as_mut()
                        .unwrap()
                        .move_line_up_visual(self.text_rect.width.max(1) as usize);
                }
                KeyAction::HistoryDown => {
                    self.editor
                        .as_mut()
                        .unwrap()
                        .move_line_down_visual(self.text_rect.width.max(1) as usize);
                }
                KeyAction::Submit => self.editor.as_mut().unwrap().insert_str("\n"),
                _ => {
                    self.editor.as_mut().unwrap().handle_key(key);
                }
            },
            WmEvent::Key(key) => match key {
                KeyAction::Tab => {
                    self.focus = match self.focus {
                        0 => 4,
                        4 => 1,
                        1 => 2,
                        2 => 3,
                        _ => 0,
                    }
                }
                KeyAction::BackTab => {
                    self.focus = match self.focus {
                        0 => 3,
                        3 => 2,
                        2 => 1,
                        1 => 4,
                        _ => 0,
                    }
                }
                KeyAction::Char('n' | 'N') => commands = self.activate(4),
                KeyAction::Submit => commands = self.activate(self.focus),
                KeyAction::Char(' ') | KeyAction::ToggleGoal => commands = self.activate(1),
                KeyAction::CursorRight if self.focus == 0 => commands = self.activate(0),
                KeyAction::CursorLeft if self.focus == 0 => {
                    let len = self.choices().len();
                    self.selected = (self.selected + len - 1) % len;
                    self.scroll = 0;
                }
                KeyAction::HistoryUp | KeyAction::PageUp => {
                    self.scroll = self.scroll.saturating_sub(3)
                }
                KeyAction::HistoryDown | KeyAction::PageDown => {
                    self.scroll = self.scroll.saturating_add(3)
                }
                KeyAction::Escape if self.confirm_clear => self.confirm_clear = false,
                _ => return WmEventResult::Ignored,
            },
            _ => return WmEventResult::Ignored,
        }
        WmEventResult::Consumed(commands)
    }
    fn cursor_visible(&self) -> bool {
        self.cursor_visible
    }
    fn on_close(&mut self) -> crate::wm::component::CloseOutcome {
        if self.editor.is_some() {
            crate::wm::component::CloseOutcome::Block(
                "Save with Ctrl+S or discard with Esc before closing".into(),
            )
        } else {
            crate::wm::component::CloseOutcome::Close
        }
    }
    fn preferred_size(&self, _: Rect) -> SizeHint {
        SizeHint {
            min: (32, 14),
            max: None,
            preferred: (92, 26),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    fn draw(panel: &mut GoalPanelContent, terminal: &mut Terminal<TestBackend>) {
        let index = Default::default();
        let details = Default::default();
        let set = Default::default();
        let resources = Default::default();
        let prompts = Default::default();
        let browser = crate::mcp_manager::McpBrowserState {
            tab: Default::default(),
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
                        handle_index: &index,
                        detached_task_details: &details,
                        task_handle_index: &index,
                        workflow_run_to_panel: &index,
                        task_snapshots_revision: 0,
                        interaction_revision: 0,
                        animation_frame: 0,
                        expanded_tools: &set,
                        activity_nodes: &[],
                        mcp_servers: &[],
                        expanded_mcp_servers: &set,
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
    fn parent_pause_disables_the_same_keyboard_and_mouse_action() {
        use atman_runtime::memory::goal::{GoalActor, GoalPauseReason};
        let session = Arc::new(atman_runtime::Session::open_ephemeral());
        session.goal_control.set("parent", None).unwrap();
        let child = session
            .goal_control
            .child("child".into(), "child".into(), None)
            .unwrap();
        let entry = session.flow_registry.create_entry(
            "child".into(),
            "child".into(),
            String::new(),
            atman_rt::RunId::now(),
        );
        entry.goal_control.set(child).ok().unwrap();
        let mut panel = GoalPanelContent::new(session.clone());
        panel.selected = 1;
        let mut terminal = Terminal::new(TestBackend::new(92, 26)).unwrap();
        let mut scroll = 0;
        let mut horizontal = 0;
        let mut ctx = EventCtx {
            scroll: &mut scroll,
            h_scroll: &mut horizontal,
        };
        for paused in [true, false] {
            if paused {
                session
                    .goal_control
                    .pause(
                        GoalActor::User,
                        GoalPauseReason::UserRequested,
                        "stop".into(),
                        None,
                    )
                    .unwrap();
            } else {
                session.goal_control.resume(GoalActor::User, None).unwrap();
            }
            draw(&mut panel, &mut terminal);
            let (_, rect) = *panel.hits.iter().find(|(index, _)| *index == 1).unwrap();
            for event in [
                WmEvent::Key(KeyAction::ToggleGoal),
                WmEvent::Mouse(crossterm::event::MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: rect.x + 1,
                    row: rect.y + 1,
                    modifiers: crossterm::event::KeyModifiers::NONE,
                }),
            ] {
                let WmEventResult::Consumed(commands) = panel.handle_event(&event, &mut ctx) else {
                    panic!("goal action ignored");
                };
                if paused {
                    assert!(commands.is_empty());
                } else {
                    assert!(
                        matches!(commands.as_slice(), [WmCommand::GoalControl { target: Some(target), action: GoalAction::Pause, .. }] if target == "child")
                    );
                }
            }
        }
    }

    #[test]
    fn goal_panel_uses_padded_actions_and_shared_keyboard_mouse_commands() {
        for (width, height) in [(92, 26), (40, 16)] {
            let session = Arc::new(atman_runtime::Session::open_ephemeral());
            session
                .goal_control
                .set("Finish the requested change", None)
                .unwrap();
            let mut panel = GoalPanelContent::new(session.clone());
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            draw(&mut panel, &mut terminal);
            assert_eq!(panel.hits.len(), 5);
            assert!(panel.hits.iter().all(|(_, rect)| rect.height == 3
                && rect.right() <= width
                && rect.bottom() <= height));
            let (_, rect) = *panel.hits.iter().find(|(index, _)| *index == 1).unwrap();
            assert!(rect.y >= panel.text_rect.bottom());
            let mut scroll = 0;
            let mut horizontal = 0;
            let mut ctx = EventCtx {
                scroll: &mut scroll,
                h_scroll: &mut horizontal,
            };
            for event in [
                WmEvent::Key(KeyAction::Char(' ')),
                WmEvent::Key(crate::keys::map(crossterm::event::KeyEvent::new(
                    crossterm::event::KeyCode::Char('y'),
                    crossterm::event::KeyModifiers::CONTROL,
                ))),
                WmEvent::Mouse(crossterm::event::MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: rect.x + 1,
                    row: rect.y + 1,
                    modifiers: crossterm::event::KeyModifiers::NONE,
                }),
            ] {
                let WmEventResult::Consumed(commands) = panel.handle_event(&event, &mut ctx) else {
                    panic!("goal action ignored")
                };
                assert!(matches!(
                    commands.as_slice(),
                    [WmCommand::GoalControl {
                        target: None,
                        action: GoalAction::Pause,
                        revision: Some(1),
                        ..
                    }]
                ));
                let (tx, mut rx) = crate::ControlSender::channel();
                crate::wm::WindowManager::default().apply_commands(
                    &mut crate::app::AppState::new("goal-test".into(), None),
                    commands,
                    Some(&tx),
                );
                assert!(matches!(
                    rx.try_recv(),
                    Ok(crate::TuiControl::GoalControl {
                        target: None,
                        action: GoalAction::Pause,
                        revision: Some(1),
                        ..
                    })
                ));
            }
            panel.activate(2);
            let original = panel.selected;
            panel.activate(0);
            assert_eq!(
                panel.selected, original,
                "editing must not switch the target"
            );
            assert!(matches!(
                panel.on_close(),
                crate::wm::component::CloseOutcome::Block(_)
            ));
            for use_mouse in [false, true] {
                if panel.editor.is_none() {
                    panel.activate(2);
                }
                panel.editor.as_mut().unwrap().insert_str(" updated");
                draw(&mut panel, &mut terminal);
                let save = panel.hits.iter().find(|(i, _)| *i == 2).unwrap().1;
                let event = if use_mouse {
                    WmEvent::Mouse(crossterm::event::MouseEvent {
                        kind: MouseEventKind::Down(MouseButton::Left),
                        column: save.x + 1,
                        row: save.y + 1,
                        modifiers: crossterm::event::KeyModifiers::NONE,
                    })
                } else {
                    WmEvent::Key(KeyAction::Save)
                };
                let WmEventResult::Consumed(commands) = panel.handle_event(&event, &mut ctx) else {
                    panic!("save ignored")
                };
                let [
                    WmCommand::GoalControl {
                        request_id: Some(request_id),
                        target,
                        goal_id,
                        revision,
                        action,
                    },
                ] = commands.as_slice()
                else {
                    panic!("missing save command")
                };
                assert!(panel.editor.is_some(), "wait for the persistence result");
                panel.handle_event(
                    &WmEvent::GoalSaved {
                        request_id: request_id + 1,
                        result: Ok(()),
                    },
                    &mut ctx,
                );
                assert!(panel.editor.is_some(), "ignore unrelated replies");
                let result = session
                    .control_goal(
                        target.as_deref(),
                        action.clone(),
                        goal_id.as_deref().zip(*revision),
                    )
                    .map(|_| ())
                    .map_err(|e| e.to_string());
                assert!(result.is_ok());
                panel.handle_event(
                    &WmEvent::GoalSaved {
                        request_id: *request_id,
                        result,
                    },
                    &mut ctx,
                );
                assert!(panel.editor.is_none(), "successful save exits editing");
            }
            panel.activate(2);
            let draft = panel.editor.as_ref().unwrap().buf().to_string();
            panel.activate(2);
            let request_id = panel.pending_save.unwrap();
            panel.handle_event(
                &WmEvent::GoalSaved {
                    request_id,
                    result: Err("Goal revision changed".into()),
                },
                &mut ctx,
            );
            assert_eq!(panel.editor.as_ref().unwrap().buf(), draft);
            assert_eq!(panel.save_error.as_deref(), Some("Goal revision changed"));
            panel.handle_event(&WmEvent::Key(KeyAction::Escape), &mut ctx);
            assert!(panel.editor.is_none());
            for use_mouse in [false, true] {
                draw(&mut panel, &mut terminal);
                let old = session.goal_control.record().unwrap();
                let rect = panel.hits.iter().find(|(index, _)| *index == 4).unwrap().1;
                let event = if use_mouse {
                    WmEvent::Mouse(crossterm::event::MouseEvent {
                        kind: MouseEventKind::Down(MouseButton::Left),
                        column: rect.x + 1,
                        row: rect.y + 1,
                        modifiers: crossterm::event::KeyModifiers::NONE,
                    })
                } else {
                    WmEvent::Key(KeyAction::Char('n'))
                };
                panel.handle_event(&event, &mut ctx);
                assert!(panel.editor.as_ref().unwrap().buf().is_empty());
                assert_eq!(
                    session.goal_control.record().unwrap(),
                    old,
                    "opening a new draft must not replace the goal"
                );
                panel.handle_event(&WmEvent::Key(KeyAction::Escape), &mut ctx);
                assert_eq!(
                    session.goal_control.record().unwrap(),
                    old,
                    "cancelling preserves the goal"
                );
                panel.handle_event(&event, &mut ctx);
                panel
                    .editor
                    .as_mut()
                    .unwrap()
                    .insert_str("A fresh objective");
                let commands = panel.activate(2);
                let [
                    WmCommand::GoalControl {
                        request_id: Some(request_id),
                        target,
                        goal_id,
                        revision,
                        action: action @ GoalAction::Create { .. },
                    },
                ] = commands.as_slice()
                else {
                    panic!("expected a new goal command")
                };
                session
                    .control_goal(
                        target.as_deref(),
                        action.clone(),
                        goal_id.as_deref().zip(*revision),
                    )
                    .unwrap();
                let new = session.goal_control.record().unwrap();
                assert_ne!(new.id, old.id);
                assert_eq!(new.objective, "A fresh objective");
                panel.handle_event(
                    &WmEvent::GoalSaved {
                        request_id: *request_id,
                        result: Ok(()),
                    },
                    &mut ctx,
                );
                assert!(panel.editor.is_none());
            }
        }
    }
}
