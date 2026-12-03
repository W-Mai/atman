use atman_proto::{
    hosts::ReadHostSettingsRequest,
    providers::{AccountAction, HostProviderAccountRequest, ProviderAccount},
};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::{Frame, layout::Rect, widgets::Paragraph};

use super::SettingsHost;
use crate::{flow_hub::Action, keys::KeyAction, settings_form};

#[derive(Clone)]
pub struct HostAccountSelection {
    pub host: SettingsHost,
    pub read: ReadHostSettingsRequest,
    pub scope: String,
    pub name: String,
    pub account: ProviderAccount,
}

#[derive(Clone)]
pub struct SaveHostAccount {
    pub host: SettingsHost,
    pub read: ReadHostSettingsRequest,
    pub edit: HostProviderAccountRequest,
}

pub(in crate::flow_hub) struct Editor {
    source: HostAccountSelection,
    actions: Vec<AccountAction>,
    selected: usize,
    confirm_remove: bool,
    buttons: Vec<Rect>,
}

impl Editor {
    pub fn new(source: HostAccountSelection) -> Self {
        let mut actions = if source.account.enabled {
            vec![AccountAction::Disable, AccountAction::Refresh]
        } else {
            vec![AccountAction::Enable]
        };
        actions.push(AccountAction::Remove);
        Self {
            source,
            actions,
            selected: 0,
            confirm_remove: false,
            buttons: Vec::new(),
        }
    }

    fn select(&mut self, selected: usize) {
        if self.selected != selected {
            self.selected = selected;
            self.confirm_remove = false;
        }
    }

    fn activate(&mut self) -> Action {
        let action = self.actions[self.selected];
        if action == AccountAction::Remove && !self.confirm_remove {
            self.confirm_remove = true;
            return Action::None;
        }
        self.confirm_remove = false;
        Action::SaveHostAccount(Box::new(SaveHostAccount {
            host: self.source.host.clone(),
            read: self.source.read.clone(),
            edit: HostProviderAccountRequest {
                scope: self.source.scope.clone(),
                id: self.source.account.id.clone(),
                revision: self.source.account.revision.clone(),
                action,
            },
        }))
    }

    pub fn key(&mut self, key: KeyAction) -> Action {
        match key {
            KeyAction::Submit if !self.buttons.is_empty() => return self.activate(),
            KeyAction::Tab | KeyAction::HistoryDown => {
                self.select((self.selected + 1) % self.actions.len())
            }
            KeyAction::BackTab | KeyAction::HistoryUp => {
                self.select((self.selected + self.actions.len() - 1) % self.actions.len());
            }
            _ => {}
        }
        Action::None
    }

    pub fn mouse(&mut self, event: MouseEvent) -> Action {
        if event.kind == MouseEventKind::Down(MouseButton::Left)
            && let Some(selected) = self
                .buttons
                .iter()
                .position(|button| button.contains((event.column, event.row).into()))
        {
            self.select(selected);
            return self.activate();
        }
        Action::None
    }

    pub fn render(&mut self, frame: &mut Frame, area: Rect, pending: bool, error: Option<&str>) {
        self.buttons.clear();
        if area.height < 10 || area.width < 30 {
            return;
        }
        let width = area.width.saturating_sub(4).min(72);
        let row = |y| Rect::new(area.x + (area.width - width) / 2, area.y + y, width, 1);
        let theme = crate::theme::theme();
        let account = &self.source.account;
        let status = if account.enabled {
            "Enabled"
        } else {
            "Disabled"
        };
        frame.render_widget(
            Paragraph::new(format!(
                "{} · {}",
                self.source.host.label(),
                self.source.name
            )),
            row(2),
        );
        frame.render_widget(
            Paragraph::new(format!(
                "{} · {status} · {} configured models",
                account.label.as_deref().unwrap_or("Signed-in account"),
                account.configured_models,
            )),
            row(3),
        );
        for (index, action) in self.actions.iter().enumerate() {
            let rect = row(5 + index as u16);
            let label = match action {
                AccountAction::Enable => "Enable account",
                AccountAction::Disable => "Disable account",
                AccountAction::Refresh => "Refresh models",
                AccountAction::Remove if self.confirm_remove => "Confirm removal from this Host",
                AccountAction::Remove => "Remove account",
            };
            settings_form::render_action(
                frame,
                rect,
                &settings_form::Action {
                    label,
                    shortcut: if index == self.selected { "↵" } else { "" },
                    focused: index == self.selected,
                    disabled: pending,
                    ..Default::default()
                },
                &theme,
            );
            self.buttons.push(rect);
        }
        if let Some(error) = error {
            frame.render_widget(Paragraph::new(error), row(9));
        }
    }
}
