use std::collections::BTreeSet;

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Clear, Paragraph},
};

use super::Action;
use crate::{input::InputEditor, keys::map as map_key, settings_form, theme::Theme};

#[derive(Default)]
pub(super) struct HostFilter {
    search: InputEditor,
    search_open: bool,
    selected: usize,
    keyboard_selection: bool,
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
        anchor: Rect,
        preferred_width: u16,
        hosts: impl Iterator<Item = String>,
        hidden: &BTreeSet<String>,
    ) {
        self.hits.clear();
        self.search_hit = None;
        let mut hosts: Vec<_> = hosts.collect();
        let total = hosts.len();
        let show_search = total > 5 || self.search_open || !self.search.buf().is_empty();
        let show_all = hosts.iter().any(|host| hidden.contains(host));
        // top pad (1) + optional search (1) + breathing gap (1) + primary actions (1) + optional show_all (2) + bottom pad (1)
        let action_rows: u16 = if show_all { 3 } else { 1 };
        let chrome = 3 + u16::from(show_search) + action_rows;
        let canvas = frame.area();
        let room = anchor
            .y
            .saturating_sub(canvas.y)
            .max(canvas.bottom().saturating_sub(anchor.bottom()))
            .saturating_sub(1);
        let height = (total.min(8) as u16 + chrome).min(room.max(5));
        let area = crate::input_reasoning::floating_rect(
            canvas,
            anchor,
            preferred_width.max(28),
            height,
        );
        self.area = area;
        if area.width < 16 || area.height <= chrome {
            self.painted.clear();
            return;
        }

        let query = self.search.buf().trim().to_ascii_lowercase();
        let selected = self.painted.get(self.selected).cloned();
        hosts.retain(|host| host.to_ascii_lowercase().contains(&query));
        self.selected = selected
            .and_then(|host| hosts.iter().position(|row| row == &host))
            .unwrap_or(self.selected.min(hosts.len().saturating_sub(1)));

        let theme = crate::theme::theme();
        crate::sanitize_widget_edges(frame, area);
        frame.render_widget(Clear, area);
        frame.render_widget(crate::surface::block(crate::surface::Role::Overlay), area);
        let row = |y| Rect::new(area.x + 1, area.y + y, area.width - 2, 1);
        if show_search {
            self.render_search(frame, row(1), &theme);
        }

        let list_y = 1 + u16::from(show_search);
        let capacity = usize::from(area.height - chrome);
        let offset = self.selected.saturating_add(1).saturating_sub(capacity);
        for (index, host) in hosts.iter().enumerate().skip(offset).take(capacity) {
            let rect = row(list_y + (index - offset) as u16);
            let remote = host != "local";
            let body = Rect {
                width: rect.width.saturating_sub(if remote { 6 } else { 0 }),
                ..rect
            };
            let hovered = self.pointer.is_some_and(|point| body.contains(point));
            let background = settings_form::render_record(
                frame,
                body,
                self.keyboard_selection && index == self.selected,
                hovered,
                &theme,
            );
            let (mark, color) = if hidden.contains(host) {
                ("○", theme.meta_fg)
            } else {
                ("✓", theme.accent)
            };
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(format!("{mark} "), Style::default().fg(color.into())),
                    Span::styled(
                        crate::width::truncate(host, usize::from(body.width.saturating_sub(4))),
                        Style::default().fg(theme.work_action_fg.into()),
                    ),
                ]))
                .style(Style::default().bg(background)),
                Rect::new(body.x + 1, body.y, body.width.saturating_sub(2), 1),
            );
            self.hits.push((body, Action::HostFilter(host.clone())));
            if remote {
                for (column, label, action) in [
                    (body.right(), " ✎ ", Action::EditHost(host.clone())),
                    (body.right() + 3, " × ", Action::RemoveHost(host.clone())),
                ] {
                    self.icon_button(
                        frame,
                        Rect::new(column, body.y, 3, 1),
                        label,
                        action,
                        &theme,
                    );
                }
            }
        }
        if hosts.is_empty() {
            frame.render_widget(
                Paragraph::new(" No matching hosts")
                    .style(Style::default().fg(theme.meta_fg.into())),
                row(list_y),
            );
        }
        self.painted = hosts;

        let actions_y = area.height.saturating_sub(1 + action_rows);
        let footer = row(actions_y);
        let gap = u16::from(footer.width >= 20);
        let add_width = footer.width.saturating_sub(gap) / 2;
        let ssh_width = footer.width.saturating_sub(add_width + gap);
        self.pill_button(
            frame,
            Rect {
                width: add_width,
                ..footer
            },
            "+ Add host",
            Action::AddHost,
            &theme,
        );
        if ssh_width > 0 {
            self.pill_button(
                frame,
                Rect::new(footer.x + add_width + gap, footer.y, ssh_width, 1),
                "Import SSH",
                Action::ImportSshHosts,
                &theme,
            );
        }
        if show_all && actions_y + 2 < area.height {
            self.pill_button(
                frame,
                row(actions_y + 2),
                "Show all",
                Action::ShowAllHosts,
                &theme,
            );
        }
        if actions_y > list_y {
            let hover_tip = match self.pointer.and_then(|point| self.action_at(point)) {
                Some(Action::EditHost(host)) => Some(format!(" Edit {host}")),
                Some(Action::RemoveHost(host)) => Some(format!(" Remove {host}")),
                _ => None,
            };
            if let Some(tip) = hover_tip {
                frame.render_widget(
                    Paragraph::new(crate::width::truncate(&tip, usize::from(footer.width)))
                        .style(Style::default().fg(theme.meta_fg.into())),
                    row(actions_y - 1),
                );
            }
        }
    }

    fn render_search(&mut self, frame: &mut Frame, search: Rect, theme: &Theme) {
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
            ])),
            search,
        );
        self.search_hit = Some((value, offset));
        if !self.search.buf().is_empty() {
            let caret = value.x
                + cursor
                    .saturating_sub(offset)
                    .min(usize::from(value.width - 1)) as u16;
            frame.buffer_mut()[(caret, value.y)]
                .set_style(Style::default().add_modifier(Modifier::UNDERLINED));
        }
    }

    fn pill_button(
        &mut self,
        frame: &mut Frame,
        rect: Rect,
        label: &str,
        action: Action,
        theme: &Theme,
    ) {
        let hovered = self.pointer.is_some_and(|point| rect.contains(point));
        settings_form::render_action(
            frame,
            rect,
            &settings_form::Action {
                label,
                hovered,
                ..Default::default()
            },
            theme,
        );
        self.hits.push((rect, action));
    }

    fn icon_button(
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
                    .fg(if hovered {
                        theme.heading
                    } else {
                        theme.meta_fg
                    }
                    .into()),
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
                KeyCode::Esc => Action::CloseHostFilter,
                KeyCode::Enter => {
                    if self.keyboard_selection
                        && let Some(host) = self.painted.get(self.selected).cloned()
                    {
                        Action::HostFilter(host)
                    } else {
                        Action::CloseHostFilter
                    }
                }
                KeyCode::Char('a') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    Action::ShowAllHosts
                }
                KeyCode::Char('n') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    Action::AddHost
                }
                KeyCode::Char('i') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    Action::ImportSshHosts
                }
                KeyCode::Char('e') if key.modifiers.contains(KeyModifiers::CONTROL) => self
                    .selected_remote()
                    .map_or(Action::Consume, |host| Action::EditHost(host.to_owned())),
                KeyCode::Delete | KeyCode::Char('d')
                    if key.modifiers.contains(KeyModifiers::CONTROL) =>
                {
                    self.selected_remote()
                        .map_or(Action::Consume, |host| Action::RemoveHost(host.to_owned()))
                }
                KeyCode::Up => {
                    self.keyboard_selection = true;
                    self.selected = self.selected.saturating_sub(1);
                    Action::Consume
                }
                KeyCode::Down => {
                    self.keyboard_selection = true;
                    self.selected = (self.selected + 1).min(self.painted.len().saturating_sub(1));
                    Action::Consume
                }
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.search.clear();
                    self.search_open = false;
                    self.reset_rows();
                    Action::Consume
                }
                KeyCode::Char('j')
                    if self.search_hit.is_none()
                        && !self.search_open
                        && !key
                            .modifiers
                            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    self.keyboard_selection = true;
                    self.selected = (self.selected + 1).min(self.painted.len().saturating_sub(1));
                    Action::Consume
                }
                KeyCode::Char('k')
                    if self.search_hit.is_none()
                        && !self.search_open
                        && !key
                            .modifiers
                            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    self.keyboard_selection = true;
                    self.selected = self.selected.saturating_sub(1);
                    Action::Consume
                }
                KeyCode::Char('/')
                    if self.search_hit.is_none()
                        && !self.search_open
                        && !key
                            .modifiers
                            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    self.search_open = true;
                    Action::Consume
                }
                KeyCode::Char(' ') => self
                    .painted
                    .get(self.selected)
                    .cloned()
                    .map_or(Action::Consume, Action::HostFilter),
                _ => {
                    if self.search_hit.is_some() || self.search_open {
                        let previous = self.search.buf().to_owned();
                        self.search.handle_key(&map_key(*key));
                        if self.search.buf() != previous {
                            self.reset_rows();
                        }
                    }
                    Action::Consume
                }
            },
            Event::Paste(text) => {
                self.search_open = true;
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
                                self.keyboard_selection = false;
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
                        self.keyboard_selection = true;
                        self.selected =
                            (self.selected + 1).min(self.painted.len().saturating_sub(1));
                    }
                    MouseEventKind::ScrollUp if self.pointer.is_some() => {
                        self.keyboard_selection = true;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn small_host_list_navigates_with_jk_and_opens_search_on_slash() {
        let mut filter = HostFilter::default();
        let hidden = BTreeSet::new();
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        let hosts = ["local", "alpha", "beta"];
        let draw = |filter: &mut HostFilter, terminal: &mut Terminal<TestBackend>| {
            terminal
                .draw(|frame| {
                    filter.render(
                        frame,
                        Rect::new(2, 1, 10, 1),
                        28,
                        hosts.iter().map(|s| (*s).to_owned()),
                        &hidden,
                    );
                })
                .unwrap();
        };

        draw(&mut filter, &mut terminal);
        assert!(filter.search_hit.is_none());
        assert_eq!(filter.selected, 0);

        let key = |c: char| Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        assert_eq!(filter.event(&key('j')), Action::Consume);
        assert_eq!(filter.selected, 1);
        assert!(filter.search.buf().is_empty());
        assert!(!filter.search_open);

        assert_eq!(filter.event(&key('k')), Action::Consume);
        assert_eq!(filter.selected, 0);

        assert_eq!(filter.event(&key('/')), Action::Consume);
        assert!(filter.search_open);
        assert_eq!(filter.event(&key('b')), Action::Consume);
        assert_eq!(filter.search.buf(), "b");
    }
}
