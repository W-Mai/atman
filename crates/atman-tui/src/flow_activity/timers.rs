//! The Timers group of the Activity page: scheduled timers as cards, then one row that opens the Timers window.

use chrono::{DateTime, Utc};
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
};

use super::{FlowActivity, FooterFocus, Hit};

/// Width of the `↗` cell: one blank column of padding on each side belongs to the control.
const OPEN_CELL: &str = " ↗ ";
const CARD_ROWS: usize = 3;

impl FlowActivity {
    /// Rows the group wants when nothing else competes: header, up to two cards and the overflow row.
    pub(crate) fn timers_reserve(&self) -> u16 {
        let (scheduled, watching) = (self.timers.scheduled.len(), self.timers.watching.len());
        if !self.timers.loaded || scheduled + watching == 0 {
            return 0;
        }
        let cards = scheduled.min(2) as u16;
        3 + (cards * 4).saturating_sub(1) + u16::from(scheduled > 2)
    }

    /// Draw the group into `area`, which starts at the first row below the task groups.
    /// Lines and hit rectangles come from the same pass, so a drawn control is always clickable.
    pub(crate) fn timers_lines(&mut self, area: Rect, now: DateTime<Utc>) -> Vec<Line<'static>> {
        self.timers_drawn = false;
        let view = self.timers.clone();
        let (scheduled, watching) = (view.scheduled.len(), view.watching.len());
        if !view.loaded || scheduled + watching == 0 || area.height < 2 || area.width < 12 {
            return Vec::new();
        }
        let t = crate::theme::theme();
        let width = usize::from(area.width);
        let focused = |this: &Self, focus| this.keyboard_focus && this.footer_focus == Some(focus);
        let control_style = |this: &Self, hit: &Hit, focus| {
            let lit = focused(this, focus) || this.hover.as_ref() == Some(hit);
            Style::default()
                .bg(if lit { t.work_hover_bg } else { t.work_bg }.into())
                .fg(if focused(this, focus) {
                    t.accent.into()
                } else {
                    t.heading.into()
                })
        };
        let mut lines = vec![Line::default()];

        let open_width = crate::width::width(OPEN_CELL);
        // The caption gives way before the title or the open cell is clipped: counts, then scheduled only, then none.
        let fixed = 2 + "Timers".len() + open_width;
        let mut caption = format!(" {scheduled}");
        if watching > 0 {
            let full = format!("{caption} · {watching} watching");
            if fixed + crate::width::width(&full) <= width {
                caption = full;
            }
        }
        if fixed + crate::width::width(&caption) > width {
            caption.clear();
        }
        let used = fixed + crate::width::width(&caption);
        let open = Rect::new(
            area.right() - open_width as u16,
            area.y + lines.len() as u16,
            open_width as u16,
            1,
        );
        lines.push(Line::from(vec![
            Span::styled("⌄ ", Style::default().fg(t.subtle_fg.into())),
            Span::styled(
                "Timers",
                Style::default()
                    .fg(t.heading.into())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(caption.clone(), Style::default().fg(t.subtle_fg.into())),
            Span::raw(" ".repeat(width.saturating_sub(used))),
            Span::styled(
                OPEN_CELL,
                control_style(self, &Hit::TimersHeader, FooterFocus::TimersHeader),
            ),
        ]));
        self.hits.push((open, Hit::TimersHeader));
        self.timer_stops.push((FooterFocus::TimersHeader, open));
        if usize::from(area.height) > lines.len() {
            lines.push(Line::default());
        }

        let capacity = usize::from(area.height);
        let mut placed = 0;
        for (index, row) in view.scheduled.iter().enumerate() {
            let gap = usize::from(placed > 0);
            // Keep one row for the overflow control whenever another timer would remain hidden.
            let reserve = usize::from(index + 1 < scheduled);
            if capacity.saturating_sub(lines.len()) < gap + CARD_ROWS + reserve {
                break;
            }
            if gap == 1 {
                lines.push(Line::default());
            }
            let hit = Hit::Timer(row.id);
            let hovered = self.hover.as_ref() == Some(&hit);
            let bg: ratatui::style::Color = if hovered {
                t.code_bg.lerp(t.work_hover_bg, 0.3)
            } else {
                t.code_bg.into()
            };
            let bar = if hovered { "▌" } else { "▎" };
            let blank = || {
                Line::from(vec![
                    Span::styled(bar, Style::default().fg(t.subtle_fg.into()).bg(bg)),
                    Span::styled(" ".repeat(width - 1), Style::default().bg(bg)),
                ])
            };
            let countdown = crate::timers::countdown(row.due_at, now);
            let right = crate::width::width(&countdown) + 1;
            let label = crate::width::truncate(&row.label, width.saturating_sub(4 + right + 1));
            let pad = width.saturating_sub(4 + crate::width::width(&label) + right);
            self.hits.push((
                Rect::new(
                    area.x,
                    area.y + lines.len() as u16,
                    area.width,
                    CARD_ROWS as u16,
                ),
                hit,
            ));
            lines.push(blank());
            lines.push(Line::from(vec![
                Span::styled(bar, Style::default().fg(t.subtle_fg.into()).bg(bg)),
                Span::styled(" ◔ ", Style::default().fg(t.subtle_fg.into()).bg(bg)),
                Span::styled(label, Style::default().fg(t.subtle_fg.into()).bg(bg)),
                Span::styled(" ".repeat(pad), Style::default().bg(bg)),
                Span::styled(countdown, Style::default().fg(t.meta_fg.into()).bg(bg)),
                Span::styled(" ", Style::default().bg(bg)),
            ]));
            lines.push(blank());
            placed += 1;
        }

        self.timers_drawn = placed > 0;
        let hidden = scheduled - placed;
        if hidden > 0 && capacity > lines.len() {
            let hit = Hit::TimersMore;
            let style = control_style(self, &hit, FooterFocus::TimersMore);
            let text = format!("  ⋯ {hidden} more");
            let pad = width.saturating_sub(crate::width::width(&text) + open_width);
            let rect = Rect::new(area.x, area.y + lines.len() as u16, area.width, 1);
            lines.push(Line::from(vec![
                Span::styled(text, style),
                Span::styled(" ".repeat(pad), style),
                Span::styled(OPEN_CELL, style),
            ]));
            self.hits.push((rect, hit));
            self.timer_stops.push((FooterFocus::TimersMore, rect));
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timers::{TimerRow, TimersView};
    use atman_runtime::flow_store::timer::TimerStatus;
    use chrono::Duration;
    use std::sync::Arc;

    fn activity(timers: usize) -> FlowActivity {
        let now = Utc::now();
        FlowActivity {
            timers: Arc::new(TimersView {
                loaded: true,
                scheduled: (0..timers)
                    .map(|index| TimerRow {
                        id: uuid::Uuid::from_u128(index as u128 + 1),
                        label: format!("timer {index} 日本語"),
                        scheduled_at: now,
                        due_at: now + Duration::seconds(60 * (index as i64 + 1)),
                        ended_at: None,
                        status: TimerStatus::Scheduled,
                    })
                    .collect(),
                ..TimersView::default()
            }),
            ..FlowActivity::default()
        }
    }

    #[test]
    fn rows_fill_the_width_and_every_drawn_control_has_a_hitbox() {
        for (height, expected_cards, overflow) in [
            (2, 0, false),
            (6, 0, true),
            (9, 1, true),
            (12, 2, true),
            (40, 5, false),
        ] {
            let mut activity = activity(5);
            let area = Rect::new(2, 10, 36, height);
            let lines = activity.timers_lines(area, Utc::now());
            assert!(lines.len() <= usize::from(height));
            for line in lines.iter().filter(|line| !line.spans.is_empty()) {
                assert_eq!(crate::width::spans_width(line.spans.iter()), 36, "{line:?}");
            }
            let cards = activity
                .hits
                .iter()
                .filter(|(_, hit)| matches!(hit, Hit::Timer(_)))
                .count();
            assert_eq!(cards, expected_cards, "height {height}");
            let more = activity
                .hits
                .iter()
                .find(|(_, hit)| *hit == Hit::TimersMore);
            assert_eq!(more.is_some(), overflow, "height {height}");
            if let Some((rect, _)) = more {
                assert_eq!((rect.x, rect.width, rect.height), (2, 36, 1));
                assert!(
                    activity
                        .timer_stops
                        .iter()
                        .any(|(f, _)| *f == FooterFocus::TimersMore)
                );
            }
            // The header cell is always reachable, with a blank column on each side.
            let (open, _) = activity
                .hits
                .iter()
                .find(|(_, hit)| *hit == Hit::TimersHeader)
                .unwrap();
            assert_eq!((open.x, open.width), (area.right() - 3, 3));
        }
    }

    #[test]
    fn overflow_count_matches_hidden_timers_and_keyboard_reaches_both_stops() {
        let mut activity = activity(5);
        activity.timers_lines(Rect::new(0, 0, 40, 12), Utc::now());
        let shown = activity
            .hits
            .iter()
            .filter(|(_, hit)| matches!(hit, Hit::Timer(_)))
            .count();
        assert_eq!(shown, 2);
        activity.keyboard_focus = true;
        activity.key(&crate::keys::KeyAction::BackTab);
        assert_eq!(activity.footer_focus, Some(FooterFocus::TimersMore));
        activity.key(&crate::keys::KeyAction::Submit);
        assert_eq!(activity.take_timers_request(), Some(None));
        activity.key(&crate::keys::KeyAction::BackTab);
        assert_eq!(activity.footer_focus, Some(FooterFocus::TimersHeader));
        activity.key(&crate::keys::KeyAction::Char(' '));
        assert_eq!(activity.take_timers_request(), Some(None));
    }

    #[test]
    fn the_header_caption_gives_way_before_the_title_or_open_cell_is_clipped() {
        for (width, expect) in [(24, " 5"), (30, " 5 · 3 watching"), (12, "")] {
            let mut activity = activity(5);
            Arc::make_mut(&mut activity.timers).watching = (0..3)
                .map(|index| crate::timers::WatcherRow {
                    id: uuid::Uuid::from_u128(100 + index),
                    kind: "process",
                    status: "active".into(),
                    label: "build".into(),
                    registered_at: Utc::now(),
                    active: true,
                })
                .collect();
            let lines = activity.timers_lines(Rect::new(0, 0, width, 12), Utc::now());
            let header: String = lines[1].spans.iter().map(|s| s.content.as_ref()).collect();
            assert_eq!(
                crate::width::width(&header),
                usize::from(width),
                "{header:?}"
            );
            assert!(
                header.starts_with(&format!("⌄ Timers{expect}")),
                "{header:?}"
            );
            assert!(header.ends_with(" ↗ "), "{header:?}");
        }
    }

    #[test]
    fn unloaded_or_empty_timers_draw_nothing() {
        let mut activity = FlowActivity::default();
        assert!(
            activity
                .timers_lines(Rect::new(0, 0, 40, 10), Utc::now())
                .is_empty()
        );
        assert!(
            self::activity(0)
                .timers_lines(Rect::new(0, 0, 40, 10), Utc::now())
                .is_empty()
        );
    }
}
