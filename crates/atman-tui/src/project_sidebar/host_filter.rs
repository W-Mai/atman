use std::collections::BTreeSet;

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

use super::Action;
use crate::{input::InputEditor, keys::map as map_key, settings_form, theme::Theme};

#[derive(Default)]
pub(super) struct HostFilter {
    pub(super) opened_drawer: bool,
    search: InputEditor,
    selected: usize,
    painted: Vec<String>,
    hits: Vec<(Rect, Action)>,
    search_hit: Option<(Rect, usize)>,
    pointer: Option<Position>,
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
        self.search_hit = None;
        if area.width < 12 || area.height < 5 {
            self.painted.clear();
            return;
        }
        let mut hosts: Vec<_> = hosts.collect();
        let visible = hosts.iter().filter(|host| !hidden.contains(*host)).count();
        let total = hosts.len();
        let query = self.search.buf().trim().to_ascii_lowercase();
        let selected = self.painted.get(self.selected).cloned();
        hosts.retain(|host| host.to_ascii_lowercase().contains(&query));
        self.selected = selected
            .and_then(|host| hosts.iter().position(|row| row == &host))
            .unwrap_or(self.selected.min(hosts.len().saturating_sub(1)));

        let theme = crate::theme::theme();
        let row = |y| Rect::new(area.x + 1, area.y + y, area.width - 2, 1);
        let header = row(1);
        self.button(
            frame,
            Rect { width: 3, ..header },
            " ‹ ",
            Action::CloseHostFilter,
            &theme,
        );
        frame.render_widget(
            Paragraph::new(" Hosts").style(
                Style::default()
                    .fg(theme.project_title_fg.into())
                    .add_modifier(Modifier::BOLD),
            ),
            Rect::new(header.x + 3, header.y, header.width - 3, 1),
        );
        let count = format!("{visible}/{total} ");
        let count_w = crate::width::width(&count) as u16;
        if header.width > count_w + 9 {
            frame.render_widget(
                Paragraph::new(count).style(Style::default().fg(theme.meta_fg.into())),
                Rect::new(header.right() - count_w, header.y, count_w, 1),
            );
        }

        let search = row(2);
        let value = Rect::new(search.x + 3, search.y, search.width - 4, 1);
        let cursor = self.search.cursor_display_col();
        let offset = cursor.saturating_sub(usize::from(value.width - 1));
        let (text, foreground) = if self.search.buf().is_empty() {
            ("Search hosts", theme.meta_fg)
        } else {
            (self.search.buf(), theme.tinted_fg)
        };
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(" / ", Style::default().fg(theme.accent.into())),
                Span::styled(
                    crate::width::trim_display_offset(text, offset, usize::from(value.width)),
                    Style::default().fg(foreground.into()),
                ),
            ]))
            .style(Style::default().bg(theme.work_detail_bg.into())),
            search,
        );
        self.search_hit = Some((value, offset));
        let caret = value.x
            + cursor
                .saturating_sub(offset)
                .min(usize::from(value.width - 1)) as u16;
        frame.buffer_mut()[(caret, value.y)]
            .set_style(Style::default().add_modifier(Modifier::UNDERLINED));

        let actions = row(3);
        let split = actions.width / 2;
        self.button(
            frame,
            Rect {
                width: split,
                ..actions
            },
            " + Add host ",
            Action::AddHost,
            &theme,
        );
        self.button(
            frame,
            Rect::new(actions.x + split, actions.y, actions.width - split, 1),
            " Show all ",
            Action::ShowAllHosts,
            &theme,
        );

        let list_y = 5.min(area.height - 1);
        let capacity = usize::from(area.height.saturating_sub(list_y + 1));
        let offset = self.selected.saturating_add(1).saturating_sub(capacity);
        for (index, host) in hosts.iter().enumerate().skip(offset).take(capacity) {
            let rect = row(list_y + (index - offset) as u16);
            let action = Action::HostFilter(host.clone());
            let body_width = if host == "local" {
                rect.width
            } else {
                rect.width - 6
            };
            let body = Rect {
                width: body_width,
                ..rect
            };
            let hovered = self.pointer.is_some_and(|point| body.contains(point));
            let background =
                settings_form::record_background(&theme, index == self.selected, hovered);
            let shown = !hidden.contains(host);
            let glyph = if shown { "▣" } else { "□" };
            let alias = crate::width::truncate(host, usize::from(body_width.saturating_sub(4)));
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(
                        format!(" {glyph} "),
                        Style::default()
                            .fg(if shown { theme.accent } else { theme.meta_fg }.into()),
                    ),
                    Span::styled(alias, Style::default().fg(theme.tinted_fg.into())),
                ]))
                .style(Style::default().bg(background)),
                body,
            );
            self.hits.push((body, action));
            if host != "local" {
                for (column, label, action) in [
                    (body.right(), " ✎ ", Action::EditHost(host.clone())),
                    (body.right() + 3, " × ", Action::RemoveHost(host.clone())),
                ] {
                    self.button(
                        frame,
                        Rect::new(column, rect.y, 3, 1),
                        label,
                        action,
                        &theme,
                    );
                }
            }
        }
        if hosts.is_empty() && capacity > 0 {
            frame.render_widget(
                Paragraph::new(" No matching hosts")
                    .style(Style::default().fg(theme.meta_fg.into())),
                row(list_y),
            );
        }
        self.painted = hosts;

        if area.height > 5 {
            let action = self.pointer.and_then(|point| self.action_at(point));
            let hint = match action {
                Some(Action::EditHost(host)) => format!(" Edit {host}"),
                Some(Action::RemoveHost(host)) => format!(" Remove {host}"),
                Some(Action::HostFilter(host)) => {
                    format!(
                        " {} {host}",
                        if hidden.contains(host) {
                            "Show"
                        } else {
                            "Hide"
                        }
                    )
                }
                Some(Action::CloseHostFilter) => " Back to Projects".into(),
                _ => " Space toggle · Esc back".into(),
            };
            frame.render_widget(
                Paragraph::new(hint).style(Style::default().fg(theme.meta_fg.into())),
                row(area.height - 1),
            );
        }
    }

    fn button(
        &mut self,
        frame: &mut Frame,
        rect: Rect,
        label: &str,
        action: Action,
        theme: &Theme,
    ) {
        let hovered = self.pointer.is_some_and(|point| rect.contains(point));
        frame.render_widget(
            Paragraph::new(crate::width::truncate(label, usize::from(rect.width))).style(
                Style::default()
                    .bg(settings_form::record_background(theme, false, hovered))
                    .fg(if hovered { theme.accent } else { theme.heading }.into()),
            ),
            rect,
        );
        self.hits.push((rect, action));
    }

    fn action_at(&self, point: Position) -> Option<&Action> {
        self.hits
            .iter()
            .find(|(rect, _)| rect.contains(point))
            .map(|(_, action)| action)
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
            Event::Mouse(mouse) => {
                let point = Position::new(mouse.column, mouse.row);
                self.pointer = self.area.contains(point).then_some(point);
                match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left) if self.pointer.is_none() => {
                        return Action::CloseHostFilter;
                    }
                    MouseEventKind::Down(MouseButton::Left) => {
                        if let Some(action) = self.action_at(point).cloned() {
                            if let Action::HostFilter(host) = &action
                                && let Some(index) = self.painted.iter().position(|row| row == host)
                            {
                                self.selected = index;
                            }
                            return action;
                        }
                        if let Some((input, offset)) = self.search_hit
                            && input.contains(point)
                        {
                            self.search.set_cursor_by_display(
                                0,
                                (point.x - input.x)
                                    .saturating_add(offset.min(u16::MAX as usize) as u16),
                            );
                        }
                    }
                    MouseEventKind::ScrollDown if self.pointer.is_some() => {
                        self.selected =
                            (self.selected + 1).min(self.painted.len().saturating_sub(1));
                    }
                    MouseEventKind::ScrollUp if self.pointer.is_some() => {
                        self.selected = self.selected.saturating_sub(1);
                    }
                    _ => {}
                }
                Action::Consume
            }
            _ => Action::Consume,
        }
    }

    fn reset_rows(&mut self) {
        self.selected = 0;
        self.painted.clear();
        self.hits.clear();
    }

    fn selected_remote(&self) -> Option<&str> {
        self.painted
            .get(self.selected)
            .map(String::as_str)
            .filter(|host| *host != "local")
    }
}
