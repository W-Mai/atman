use atman_proto::hosts::ReadHostSettingsRequest;
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::{Frame, layout::Rect, widgets::Paragraph};
use tokio_util::sync::CancellationToken;

use super::SettingsHost;
use crate::{flow_hub::Action, input::InputEditor, keys::KeyAction, settings_form};

#[derive(Clone)]
pub struct HostLoginSource {
    pub host: SettingsHost,
    pub scope: String,
    pub read: ReadHostSettingsRequest,
}

#[derive(Clone)]
pub struct StartHostLogin {
    pub source: HostLoginSource,
    pub name: String,
    pub cancel: CancellationToken,
}

pub(in crate::flow_hub) struct Editor {
    source: HostLoginSource,
    input: InputEditor,
    open: Rect,
    cancel: CancellationToken,
}

impl Editor {
    pub fn new(source: HostLoginSource) -> Self {
        let mut input = InputEditor::default();
        input.replace_with("ChatGPT");
        Self {
            source,
            input,
            open: Rect::default(),
            cancel: CancellationToken::new(),
        }
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    fn start(&mut self) -> Action {
        let name = self.input.buf().trim().to_owned();
        if name.is_empty() || name.len() > 120 {
            return Action::None;
        }
        self.cancel = CancellationToken::new();
        Action::StartHostLogin(Box::new(StartHostLogin {
            source: self.source.clone(),
            name,
            cancel: self.cancel.clone(),
        }))
    }

    pub fn key(&mut self, key: KeyAction) -> Action {
        if key == KeyAction::Submit {
            return self.start();
        }
        self.input.handle_key(&key);
        Action::None
    }

    pub fn paste(&mut self, value: &str) {
        self.input.paste_single_line(value);
    }

    pub fn mouse(&mut self, event: MouseEvent) -> Action {
        if event.kind == MouseEventKind::Down(MouseButton::Left)
            && self.open.contains((event.column, event.row).into())
        {
            return self.start();
        }
        Action::None
    }

    pub fn render(&mut self, frame: &mut Frame, area: Rect, pending: bool, error: Option<&str>) {
        self.open = Rect::default();
        if area.height < 10 || area.width < 32 {
            return;
        }
        let width = area.width.saturating_sub(4).min(72);
        let row = |y| Rect::new(area.x + (area.width - width) / 2, area.y + y, width, 1);
        let theme = crate::theme::theme();
        frame.render_widget(
            Paragraph::new(format!("{} · ChatGPT sign-in", self.source.host.label())),
            row(2),
        );
        settings_form::render_field(
            frame,
            row(4),
            &settings_form::Field {
                label: "Account name",
                value: self.input.buf(),
                placeholder: "ChatGPT",
                focused: !pending,
                hovered: false,
                cursor: Some(self.input.cursor_display_col()),
                selector: false,
                locked: pending,
            },
            &theme,
        );
        self.open = row(6);
        settings_form::render_action(
            frame,
            self.open,
            &settings_form::Action {
                label: if pending {
                    "Waiting for browser"
                } else {
                    "Open browser"
                },
                shortcut: if pending { "Esc cancel" } else { "↵" },
                disabled: pending,
                ..Default::default()
            },
            &theme,
        );
        if let Some(error) = error {
            frame.render_widget(Paragraph::new(error), row(8));
        }
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}
