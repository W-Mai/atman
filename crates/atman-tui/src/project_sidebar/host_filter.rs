use std::collections::BTreeSet;

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::{Frame, layout::Rect, style::Style, widgets::Paragraph};

use super::Action;
use crate::{
    input::InputEditor,
    keys::map as map_key,
    settings_form::{self, Field},
};

#[derive(Default)]
pub(super) struct HostFilter {
    pub(super) opened_drawer: bool,
    search: InputEditor,
    selected: usize,
    painted: Vec<String>,
    hits: Vec<(Rect, String)>,
    all: Rect,
    manage: Vec<(Rect, Action)>,
    area: Rect,
}

impl HostFilter {
    pub(super) fn render(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        hosts: impl Iterator<Item = String>,
        hidden: &BTreeSet<String>,
    ) {
        self.area = area;
        self.hits.clear();
        self.manage.clear();
        self.all = Rect::default();
        if area.height < 12 || area.width < 16 {
            self.painted.clear();
            return;
        }
        let query = self.search.buf().trim().to_ascii_lowercase();
        let selected = self.painted.get(self.selected).cloned();
        self.painted = hosts
            .filter(|host| host.to_ascii_lowercase().contains(&query))
            .collect();
        self.selected = selected
            .and_then(|host| self.painted.iter().position(|row| row == &host))
            .unwrap_or(self.selected.min(self.painted.len().saturating_sub(1)));
        let row = |y| Rect::new(area.x + 2, area.y + y, area.width - 4, 1);
        let theme = crate::theme::theme();
        frame.render_widget(Paragraph::new("Filter Hosts"), row(1));
        settings_form::render_field(
            frame,
            Rect {
                height: 4,
                ..row(2)
            },
            &Field {
                label: "Search hosts",
                value: self.search.buf(),
                placeholder: "Host alias",
                focused: true,
                hovered: false,
                cursor: Some(self.search.cursor_display_col()),
                selector: false,
                locked: false,
            },
            &theme,
        );
        self.all = row(6);
        settings_form::render_action(
            frame,
            self.all,
            &settings_form::Action {
                label: "Show all",
                shortcut: "^A",
                ..Default::default()
            },
            &theme,
        );
        let controls = row(7);
        let selected = self.selected_remote().map(str::to_owned);
        let width = controls.width / 3;
        for (index, (label, action)) in [
            ("Add", Some(Action::AddHost)),
            ("Edit", selected.clone().map(Action::EditHost)),
            ("Remove", selected.map(Action::RemoveHost)),
        ]
        .into_iter()
        .enumerate()
        {
            let area = Rect::new(controls.x + index as u16 * width, controls.y, width, 1);
            settings_form::render_action(
                frame,
                area,
                &settings_form::Action {
                    label,
                    disabled: action.is_none(),
                    ..Default::default()
                },
                &theme,
            );
            if let Some(action) = action {
                self.manage.push((area, action));
            }
        }
        let visible = usize::from(area.height - 11);
        let offset = self.selected.saturating_add(1).saturating_sub(visible);
        for (index, host) in self.painted.iter().enumerate().skip(offset).take(visible) {
            let rect = row(9 + (index - offset) as u16);
            let background =
                settings_form::render_record(frame, rect, index == self.selected, false, &theme);
            let style = Style::default()
                .fg(theme.project_session_fg.into())
                .bg(background);
            let mark = if hidden.contains(host) { "□" } else { "▣" };
            frame.render_widget(
                Paragraph::new(format!(" {mark} {host} ")).style(style),
                rect,
            );
            self.hits.push((rect, host.clone()));
        }
        if self.painted.is_empty() {
            frame.render_widget(Paragraph::new("No matching hosts"), row(9));
        }
        frame.render_widget(
            Paragraph::new("Space toggle  ·  Enter done"),
            row(area.height - 2),
        );
    }

    pub(super) fn event(&mut self, event: &Event) -> Action {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => match key.code {
                KeyCode::Esc | KeyCode::Enter => Action::CloseHostFilter,
                KeyCode::Char('a') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    Action::ShowAllHosts
                }
                KeyCode::Char('n') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    Action::AddHost
                }
                KeyCode::Char('e') if key.modifiers.contains(KeyModifiers::CONTROL) => self
                    .selected_remote()
                    .map_or(Action::Consume, |host| Action::EditHost(host.to_owned())),
                KeyCode::Delete if key.modifiers.contains(KeyModifiers::CONTROL) => self
                    .selected_remote()
                    .map_or(Action::Consume, |host| Action::RemoveHost(host.to_owned())),
                KeyCode::Up => {
                    self.selected = self.selected.saturating_sub(1);
                    Action::Consume
                }
                KeyCode::Down => {
                    self.selected = (self.selected + 1).min(self.painted.len().saturating_sub(1));
                    Action::Consume
                }
                KeyCode::Char(' ') => self
                    .painted
                    .get(self.selected)
                    .cloned()
                    .map_or(Action::Consume, Action::HostFilter),
                _ => {
                    let previous = self.search.buf().to_owned();
                    self.search.handle_key(&map_key(*key));
                    if self.search.buf() != previous {
                        self.reset_rows();
                    }
                    Action::Consume
                }
            },
            Event::Paste(text) => {
                self.search.paste_single_line(text);
                self.reset_rows();
                Action::Consume
            }
            Event::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left) => {
                let point = (mouse.column, mouse.row).into();
                if !self.area.contains(point) {
                    return Action::CloseHostFilter;
                }
                if self.all.contains(point) {
                    return Action::ShowAllHosts;
                }
                if let Some((_, action)) = self.manage.iter().find(|(rect, _)| rect.contains(point))
                {
                    return action.clone();
                }
                if let Some((_, host)) = self.hits.iter().find(|(rect, _)| rect.contains(point)) {
                    if let Some(selected) = self.painted.iter().position(|row| row == host) {
                        self.selected = selected;
                    }
                    return Action::HostFilter(host.clone());
                }
                Action::Consume
            }
            Event::Mouse(mouse) if mouse.kind == MouseEventKind::ScrollDown => {
                self.selected = (self.selected + 1).min(self.painted.len().saturating_sub(1));
                Action::Consume
            }
            Event::Mouse(mouse) if mouse.kind == MouseEventKind::ScrollUp => {
                self.selected = self.selected.saturating_sub(1);
                Action::Consume
            }
            _ => Action::Consume,
        }
    }

    fn reset_rows(&mut self) {
        self.selected = 0;
        self.painted.clear();
        self.hits.clear();
        self.manage.clear();
    }

    fn selected_remote(&self) -> Option<&str> {
        self.painted
            .get(self.selected)
            .map(String::as_str)
            .filter(|host| *host != "local")
    }
}
