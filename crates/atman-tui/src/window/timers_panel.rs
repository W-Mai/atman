//! The Timers window: scheduled timers, active watchers and finished entries of the viewing flow.
//!
//! Layout is built when a snapshot arrives; drawing only slices the visible rows. Every control is drawn and
//! hit-tested by the same pass, and every control has a keyboard path.

use std::{collections::HashSet, sync::Arc};

use chrono::Utc;
use crossterm::event::{MouseButton, MouseEventKind};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
use uuid::Uuid;

use crate::keys::KeyAction;
use crate::timers::{TimerRow, TimersView, WatcherRow, clock, countdown, wait_text};
use crate::wm::component::{
    EventCtx, HitRegion, RenderCtx, SizeHint, WindowComponent, WmCommand, WmEvent, WmEventResult,
};

const CARD_ROWS: u32 = 3;
const EXPANDED_ROWS: u32 = 6;
const CANCEL_CELL: &str = " ✕ ";

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(crate) enum Key {
    Timer(Uuid),
    Watcher(Uuid),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Item {
    Scheduled(usize),
    Watching(usize),
    FinishedTimer(usize),
    FinishedWatcher(usize),
}

#[derive(Clone, Copy, Debug)]
enum Entry {
    Header(&'static str, usize),
    Gap,
    Card(Item),
    Row(Item),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Hit {
    Select(Key),
    Cancel(Key),
    Retry,
}

#[derive(Default)]
pub struct TimersPanelContent {
    view: Arc<TimersView>,
    entries: Vec<Entry>,
    /// Start row of each entry plus the total as the last element.
    offsets: Vec<u32>,
    selected: Option<Key>,
    expanded: HashSet<Key>,
    armed: Option<Key>,
    pending: HashSet<Key>,
    acked: HashSet<Key>,
    /// Keys settled as still active by a snapshot that may not have been the cancel's own refresh.
    still_active: HashSet<Key>,
    scroll: u32,
    reveal: bool,
    body_height: u16,
    animation_frame: u32,
    hits: Vec<(Rect, Hit)>,
    hover: Option<Hit>,
    status: Option<String>,
}

impl TimersPanelContent {
    pub(crate) fn new(view: Arc<TimersView>) -> Self {
        let mut content = Self::default();
        content.set_view(view);
        content
    }

    fn key_of(&self, item: Item) -> Key {
        let view = &self.view;
        match item {
            Item::Scheduled(index) => Key::Timer(view.scheduled[index].id),
            Item::Watching(index) => Key::Watcher(view.watching[index].id),
            Item::FinishedTimer(index) => Key::Timer(view.finished[index].id),
            Item::FinishedWatcher(index) => Key::Watcher(view.ended_watchers[index].id),
        }
    }

    fn height(&self, entry: &Entry) -> u32 {
        match entry {
            Entry::Card(item) if self.expanded.contains(&self.key_of(*item)) => EXPANDED_ROWS,
            Entry::Card(_) => CARD_ROWS,
            _ => 1,
        }
    }

    fn cancellable(&self, key: Key) -> bool {
        match key {
            Key::Timer(id) => self.view.scheduled.iter().any(|row| row.id == id),
            Key::Watcher(id) => self.view.watching.iter().any(|row| row.id == id),
        }
    }

    fn rebuild(&mut self) {
        let view = self.view.clone();
        let mut finished: Vec<_> = (0..view.finished.len())
            .map(|index| (view.finished[index].end(), Item::FinishedTimer(index)))
            .chain((0..view.ended_watchers.len()).map(|index| {
                (
                    view.ended_watchers[index].registered_at,
                    Item::FinishedWatcher(index),
                )
            }))
            .collect();
        finished.sort_by_key(|(time, _)| std::cmp::Reverse(*time));
        let groups: [(&'static str, Vec<Item>, bool); 3] = [
            (
                "Timers",
                (0..view.scheduled.len()).map(Item::Scheduled).collect(),
                true,
            ),
            (
                "Watchers",
                (0..view.watching.len()).map(Item::Watching).collect(),
                true,
            ),
            (
                "Finished",
                finished.into_iter().map(|(_, item)| item).collect(),
                false,
            ),
        ];
        self.entries.clear();
        for (name, items, card) in groups {
            if items.is_empty() {
                continue;
            }
            if !self.entries.is_empty() {
                self.entries.push(Entry::Gap);
            }
            self.entries.push(Entry::Header(name, items.len()));
            self.entries.push(Entry::Gap);
            let last = items.len() - 1;
            for (index, item) in items.into_iter().enumerate() {
                self.entries.push(if card {
                    Entry::Card(item)
                } else {
                    Entry::Row(item)
                });
                if card && index < last {
                    self.entries.push(Entry::Gap);
                }
            }
        }
        self.relayout();
        let keys: Vec<Key> = self.selectable().map(|(_, key)| key).collect();
        if self
            .selected
            .is_none_or(|selected| !keys.contains(&selected))
        {
            self.selected = keys.first().copied();
        }
        self.expanded.retain(|key| keys.contains(key));
    }

    fn relayout(&mut self) {
        let mut offset = 0;
        let mut offsets = Vec::with_capacity(self.entries.len() + 1);
        for entry in &self.entries {
            offsets.push(offset);
            offset += self.height(entry);
        }
        offsets.push(offset);
        self.offsets = offsets;
    }

    fn selectable(&self) -> impl Iterator<Item = (usize, Key)> + '_ {
        self.entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| match entry {
                Entry::Card(item) | Entry::Row(item) => Some((index, self.key_of(*item))),
                _ => None,
            })
    }

    pub(crate) fn set_view(&mut self, view: Arc<TimersView>) {
        let changed = !Arc::ptr_eq(&self.view, &view);
        self.view = view;
        if changed {
            self.rebuild();
        }
        // A cancel is settled by the snapshot that follows it, not by the receipt.
        let acked = std::mem::take(&mut self.acked);
        let settled: Vec<Key> = self
            .pending
            .iter()
            .copied()
            .filter(|key| !self.cancellable(*key) || acked.contains(key))
            .collect();
        // A snapshot that settled a cancel too early is corrected once the row actually leaves.
        let left: Vec<Key> = self
            .still_active
            .iter()
            .copied()
            .filter(|key| !self.cancellable(*key))
            .collect();
        for key in left {
            self.still_active.remove(&key);
            self.status = Some(self.outcome(key));
        }
        for key in settled {
            self.pending.remove(&key);
            self.status = Some(self.outcome(key));
            if self.cancellable(key) {
                self.still_active.insert(key);
            }
        }
        if self.armed.is_some_and(|key| !self.cancellable(key)) {
            self.armed = None;
        }
    }

    fn outcome(&self, key: Key) -> String {
        match key {
            Key::Timer(id) => match self.view.finished.iter().find(|row| row.id == id) {
                Some(row) if row.status == atman_runtime::flow_store::timer::TimerStatus::Fired => {
                    "Timer had already fired".into()
                }
                Some(_) => "Timer cancelled".into(),
                None if self.cancellable(key) => "Timer is still scheduled".into(),
                None => "Timer is gone".into(),
            },
            Key::Watcher(_) if self.cancellable(key) => "Watcher is still active".into(),
            Key::Watcher(_) => "Watcher cancelled".into(),
        }
    }

    pub(crate) fn select(&mut self, key: Key) {
        if self.selectable().any(|(_, candidate)| candidate == key) {
            self.selected = Some(key);
            self.reveal = true;
        }
    }

    pub(crate) fn cancel_failed(&mut self, id: Uuid, message: String) {
        for key in [Key::Timer(id), Key::Watcher(id)] {
            if self.pending.remove(&key) {
                self.status = Some(format!("Not cancelled: {message}"));
            }
        }
    }

    pub(crate) fn cancel_acked(&mut self, id: Uuid) {
        for key in [Key::Timer(id), Key::Watcher(id)] {
            if self.pending.contains(&key) {
                self.acked.insert(key);
            }
        }
    }

    fn move_selection(&mut self, delta: isize) {
        let keys: Vec<Key> = self.selectable().map(|(_, key)| key).collect();
        if keys.is_empty() {
            return;
        }
        let current = self
            .selected
            .and_then(|key| keys.iter().position(|k| *k == key));
        let next = match current {
            Some(index) => (index as isize + delta).clamp(0, keys.len() as isize - 1) as usize,
            None => 0,
        };
        self.select(keys[next]);
        self.armed = None;
    }

    fn select_edge(&mut self, last: bool) {
        let keys: Vec<Key> = self.selectable().map(|(_, key)| key).collect();
        if let Some(key) = if last { keys.last() } else { keys.first() } {
            self.select(*key);
            self.armed = None;
        }
    }

    fn page(&mut self, down: bool, ctx: &mut EventCtx) {
        let step = u32::from(self.body_height.saturating_sub(1).max(1));
        let max = self
            .offsets
            .last()
            .copied()
            .unwrap_or(0)
            .saturating_sub(u32::from(self.body_height));
        *ctx.scroll = if down {
            ctx.scroll.saturating_add(step).min(max)
        } else {
            ctx.scroll.saturating_sub(step)
        };
        self.scroll = *ctx.scroll;
        // Keep the selection on screen: pick the first selectable entry in view.
        let (top, bottom) = (self.scroll, self.scroll + u32::from(self.body_height));
        let visible = self
            .selectable()
            .find(|(index, _)| self.offsets[*index] >= top && self.offsets[*index] < bottom)
            .map(|(_, key)| key);
        if let Some(key) = visible
            && !self.selected_in_view(top, bottom)
        {
            self.selected = Some(key);
        }
    }

    fn selected_in_view(&self, top: u32, bottom: u32) -> bool {
        self.selected.is_some_and(|selected| {
            self.selectable()
                .find(|(_, key)| *key == selected)
                .is_some_and(|(index, _)| {
                    self.offsets[index] >= top && self.offsets[index] < bottom
                })
        })
    }

    /// First press arms (⚠), second press sends; the answer comes from the next snapshot.
    fn cancel_step(&mut self, key: Key) -> Vec<WmCommand> {
        if !self.cancellable(key) || self.pending.contains(&key) {
            return Vec::new();
        }
        if self.armed != Some(key) {
            self.armed = Some(key);
            self.selected = Some(key);
            self.status = None;
            return Vec::new();
        }
        self.armed = None;
        self.still_active.remove(&key);
        self.pending.insert(key);
        self.status = Some("Cancelling…".into());
        vec![match key {
            Key::Timer(id) => WmCommand::CancelTimer(id),
            Key::Watcher(id) => WmCommand::CancelWatcher(id),
        }]
    }

    fn toggle(&mut self, key: Key) {
        if self
            .selectable()
            .any(|(index, k)| k == key && matches!(self.entries[index], Entry::Card(_)))
            && !self.expanded.remove(&key)
        {
            self.expanded.insert(key);
        }
        self.relayout();
        self.reveal = true;
    }

    fn activate(&mut self, hit: Hit) -> Vec<WmCommand> {
        match hit {
            Hit::Select(key) => {
                self.selected = Some(key);
                if self.armed != Some(key) {
                    self.armed = None;
                }
                self.toggle(key);
                Vec::new()
            }
            Hit::Cancel(key) => {
                self.selected = Some(key);
                self.cancel_step(key)
            }
            Hit::Retry => vec![WmCommand::RetryActivity],
        }
    }
}

impl WindowComponent for TimersPanelContent {
    fn set_timers(&mut self, view: Arc<TimersView>) {
        self.set_view(view);
    }

    fn select_timer(&mut self, id: Uuid) {
        self.select(Key::Timer(id));
    }

    fn timer_cancel_result(&mut self, id: Uuid, result: Result<(), String>) {
        match result {
            Ok(()) => self.cancel_acked(id),
            Err(message) => self.cancel_failed(id, message),
        }
    }

    fn needs_clock(&self) -> bool {
        self.view.counts_down()
    }

    fn has_active_animation(&self) -> bool {
        !self.view.loaded && self.view.error.is_none()
    }

    fn render_content(&mut self, area: Rect, frame: &mut Frame, ctx: &RenderCtx) -> Vec<HitRegion> {
        self.draw(area, frame, ctx.animation_frame);
        Vec::new()
    }

    fn handle_event(&mut self, event: &WmEvent, ctx: &mut EventCtx) -> WmEventResult {
        let commands = match event {
            WmEvent::Key(action) => match action {
                KeyAction::HistoryDown => {
                    self.move_selection(1);
                    Vec::new()
                }
                KeyAction::HistoryUp => {
                    self.move_selection(-1);
                    Vec::new()
                }
                KeyAction::CursorHome | KeyAction::Home => {
                    self.select_edge(false);
                    Vec::new()
                }
                KeyAction::CursorEnd | KeyAction::End => {
                    self.select_edge(true);
                    Vec::new()
                }
                KeyAction::PageDown => {
                    self.page(true, ctx);
                    Vec::new()
                }
                KeyAction::PageUp => {
                    self.page(false, ctx);
                    Vec::new()
                }
                KeyAction::Submit | KeyAction::Char(' ') => match self.selected {
                    Some(key) => {
                        self.toggle(key);
                        Vec::new()
                    }
                    None if self.view.error.is_some() => vec![WmCommand::RetryActivity],
                    None => return WmEventResult::Ignored,
                },
                KeyAction::Char('r' | 'R') if self.view.error.is_some() => {
                    vec![WmCommand::RetryActivity]
                }
                KeyAction::Delete | KeyAction::Char('x') => match self.selected {
                    Some(key) => self.cancel_step(key),
                    None => return WmEventResult::Ignored,
                },
                // The first Escape disarms a pending cancel; the next one closes the window.
                KeyAction::Escape if self.armed.take().is_some() => Vec::new(),
                _ => return WmEventResult::Ignored,
            },
            WmEvent::Mouse(mouse) => {
                let point = (mouse.column, mouse.row).into();
                let hit = self
                    .hits
                    .iter()
                    .find(|(rect, _)| rect.contains(point))
                    .map(|(_, hit)| *hit);
                match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left) => match hit {
                        Some(hit) => self.activate(hit),
                        None => return WmEventResult::Ignored,
                    },
                    MouseEventKind::Moved => {
                        if self.hover == hit {
                            return WmEventResult::Ignored;
                        }
                        self.hover = hit;
                        Vec::new()
                    }
                    _ => return WmEventResult::Ignored,
                }
            }
            _ => return WmEventResult::Ignored,
        };
        self.scroll = *ctx.scroll;
        WmEventResult::Consumed(commands)
    }

    fn sync_state(&mut self, scroll: u32, _h_scroll: u16, _split: bool) {
        self.scroll = scroll;
    }

    fn extract_state(&self) -> (u32, u16, bool) {
        (self.scroll, 0, false)
    }

    fn preferred_size(&self, _viewport: Rect) -> SizeHint {
        SizeHint {
            min: (40, 10),
            max: None,
            preferred: (70, 30),
        }
    }
}

impl TimersPanelContent {
    fn draw(&mut self, area: Rect, frame: &mut Frame, animation_frame: u32) {
        let t = crate::theme::theme();
        self.animation_frame = animation_frame;
        let inner = Rect::new(
            area.x + 1,
            area.y,
            area.width.saturating_sub(2),
            area.height,
        );
        self.hits.clear();
        if inner.width < 12 || inner.height < 2 {
            return;
        }
        let width = usize::from(inner.width);
        let body = Rect::new(inner.x, inner.y, inner.width, inner.height - 1);
        self.body_height = body.height;
        let total = self.offsets.last().copied().unwrap_or(0);
        let max_scroll = total.saturating_sub(u32::from(body.height));
        let reveal_index = std::mem::take(&mut self.reveal)
            .then_some(self.selected)
            .flatten()
            .and_then(|selected| self.selectable().find(|(_, key)| *key == selected))
            .map(|(index, _)| index);
        if let Some(index) = reveal_index {
            let (top, bottom) = (self.offsets[index], self.offsets[index + 1]);
            if top < self.scroll {
                self.scroll = top;
            } else if bottom > self.scroll + u32::from(body.height) {
                self.scroll = bottom - u32::from(body.height);
            }
        }
        // Write the clamp back so scrolling past the end builds no hidden distance.
        self.scroll = self.scroll.min(max_scroll);

        let mut rows: Vec<Line<'static>> = vec![Line::default(); usize::from(body.height)];
        let now = Utc::now();
        if !self.view.loaded {
            let message = match &self.view.error {
                Some(error) => format!("Timers unavailable: {error}"),
                None => format!(
                    "{} Loading timers",
                    crate::output::spinner_char(animation_frame)
                ),
            };
            if let Some(row) = rows.get_mut(usize::from(body.height) / 2) {
                *row = centered(&message, width, t.subtle_fg.into());
            }
        } else if self.entries.is_empty() {
            if let Some(row) = rows.get_mut(usize::from(body.height) / 2) {
                *row = centered("No timers or watchers", width, t.subtle_fg.into());
            }
        } else {
            let height = u32::from(body.height);
            let first = self
                .offsets
                .partition_point(|&offset| offset <= self.scroll)
                .saturating_sub(1);
            for index in first..self.entries.len() {
                let top = self.offsets[index];
                if top >= self.scroll + height {
                    break;
                }
                let entry = self.entries[index];
                let lines = self.entry_lines(entry, width, now);
                let mut hit_rows = Vec::new();
                for (offset, line) in lines.into_iter().enumerate() {
                    let y = i64::from(top) + offset as i64 - i64::from(self.scroll);
                    if (0..i64::from(height)).contains(&y) {
                        rows[y as usize] = line;
                        hit_rows.push(y as u16);
                    }
                }
                if let (Some(&first_row), Some(&last_row)) = (hit_rows.first(), hit_rows.last()) {
                    self.record_hits(entry, body, first_row, last_row, top, now);
                }
            }
        }
        frame.render_widget(Paragraph::new(rows), body);

        let status_rect = Rect::new(inner.x, inner.bottom() - 1, inner.width, 1);
        let (text, retry) = match (&self.view.error, &self.status, self.armed) {
            (Some(error), _, _) => (format!(" ⚠ {error}"), true),
            (None, _, Some(_)) => (
                " ⚠ Press ✕ or Delete again to cancel, Esc to keep".to_owned(),
                false,
            ),
            (None, Some(status), None) => (format!(" {status}"), false),
            _ => (String::new(), false),
        };
        let retry_cell = " ↻ Retry ";
        let retry_width = if retry {
            crate::width::width(retry_cell)
        } else {
            0
        };
        let text = crate::width::truncate(&text, width.saturating_sub(retry_width));
        let pad = width.saturating_sub(crate::width::width(&text) + retry_width);
        let mut spans = vec![
            Span::styled(
                text,
                Style::default().fg(if self.armed.is_some() {
                    t.warn
                } else {
                    t.subtle_fg
                }
                .into()),
            ),
            Span::raw(" ".repeat(pad)),
        ];
        if retry {
            let hit = Hit::Retry;
            let lit = self.hover == Some(hit);
            spans.push(Span::styled(
                retry_cell,
                Style::default().fg(t.heading.into()).bg(if lit {
                    t.work_hover_bg
                } else {
                    t.work_bg
                }
                .into()),
            ));
            self.hits.push((
                Rect::new(
                    inner.right() - retry_width as u16,
                    status_rect.y,
                    retry_width as u16,
                    1,
                ),
                hit,
            ));
        }
        frame.render_widget(Paragraph::new(Line::from(spans)), status_rect);
    }
}

fn centered(text: &str, width: usize, fg: Color) -> Line<'static> {
    let text = crate::width::truncate(text, width);
    let left = width.saturating_sub(crate::width::width(&text)) / 2;
    Line::from(vec![
        Span::raw(" ".repeat(left)),
        Span::styled(text, Style::default().fg(fg)),
    ])
}

impl TimersPanelContent {
    fn record_hits(
        &mut self,
        entry: Entry,
        body: Rect,
        first: u16,
        last: u16,
        top: u32,
        now: chrono::DateTime<Utc>,
    ) {
        let _ = now;
        let (Entry::Card(item) | Entry::Row(item)) = entry else {
            return;
        };
        let key = self.key_of(item);
        let rect = Rect::new(body.x, body.y + first, body.width, last - first + 1);
        self.hits.push((rect, Hit::Select(key)));
        if matches!(entry, Entry::Card(_)) && self.cancellable(key) {
            // The ✕ sits on the card's middle row; three cells wide so hover never touches the glyph.
            let middle = i64::from(top) + 1 - i64::from(self.scroll);
            if (0..i64::from(body.height)).contains(&middle) {
                let cell = crate::width::width(CANCEL_CELL) as u16;
                self.hits.insert(
                    0,
                    (
                        Rect::new(body.right() - cell, body.y + middle as u16, cell, 1),
                        Hit::Cancel(key),
                    ),
                );
            }
        }
    }

    fn entry_lines(
        &self,
        entry: Entry,
        width: usize,
        now: chrono::DateTime<Utc>,
    ) -> Vec<Line<'static>> {
        let t = crate::theme::theme();
        match entry {
            Entry::Gap => vec![Line::default()],
            Entry::Header(name, count) => vec![Line::from(vec![
                Span::styled(
                    name,
                    Style::default()
                        .fg(t.heading.into())
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!(" {count}"), Style::default().fg(t.subtle_fg.into())),
            ])],
            Entry::Card(item) => self.card_lines(item, width, now),
            Entry::Row(item) => vec![self.finished_line(item, width)],
        }
    }

    fn surface(&self, key: Key) -> (Color, &'static str, Color) {
        let t = crate::theme::theme();
        let hovered = self.hover == Some(Hit::Select(key)) || self.hover == Some(Hit::Cancel(key));
        let selected = self.selected == Some(key);
        let bg: Color = if hovered || selected {
            t.code_bg.lerp(t.work_hover_bg, 0.3)
        } else {
            t.code_bg.into()
        };
        let bar = if hovered || selected { "▌" } else { "▎" };
        let bar_fg: Color = if selected {
            t.accent.into()
        } else {
            t.subtle_fg.into()
        };
        (bg, bar, bar_fg)
    }

    fn card_lines(
        &self,
        item: Item,
        width: usize,
        now: chrono::DateTime<Utc>,
    ) -> Vec<Line<'static>> {
        let t = crate::theme::theme();
        let key = self.key_of(item);
        let (bg, bar, bar_fg) = self.surface(key);
        let blank = || {
            Line::from(vec![
                Span::styled(bar, Style::default().fg(bar_fg).bg(bg)),
                Span::styled(" ".repeat(width - 1), Style::default().bg(bg)),
            ])
        };
        let (icon, label, right, details): (&str, &str, String, [String; 3]) = match item {
            Item::Scheduled(index) => {
                let row: &TimerRow = &self.view.scheduled[index];
                (
                    "◔",
                    &row.label,
                    countdown(row.due_at, now),
                    [
                        format!("id {}", row.id),
                        format!(
                            "set {} · due {}",
                            clock(row.scheduled_at),
                            clock(row.due_at)
                        ),
                        format!("content {}", row.label),
                    ],
                )
            }
            Item::Watching(index) => {
                let row: &WatcherRow = &self.view.watching[index];
                (
                    "◉",
                    &row.label,
                    row.kind.to_owned(),
                    [
                        format!("id {}", row.id),
                        format!(
                            "{} · {} · since {}",
                            row.kind,
                            row.status,
                            clock(row.registered_at)
                        ),
                        format!("when {}", row.label),
                    ],
                )
            }
            _ => unreachable!("finished entries are rows"),
        };
        let (glyph, glyph_fg, modifier) = if self.pending.contains(&key) {
            ("◑", t.warn, Modifier::empty())
        } else if self.armed == Some(key) {
            ("⚠", t.warn, Modifier::BOLD)
        } else {
            ("✕", t.error, Modifier::empty())
        };
        let cell = crate::width::width(CANCEL_CELL);
        let right_width = crate::width::width(&right) + 1 + cell;
        let label = crate::width::truncate(label, width.saturating_sub(4 + right_width + 1));
        let pad = width.saturating_sub(4 + crate::width::width(&label) + right_width);
        let mut lines = vec![
            blank(),
            Line::from(vec![
                Span::styled(bar, Style::default().fg(bar_fg).bg(bg)),
                Span::styled(
                    format!(" {icon} "),
                    Style::default().fg(t.subtle_fg.into()).bg(bg),
                ),
                Span::styled(label, Style::default().fg(t.tinted_fg.into()).bg(bg)),
                Span::styled(" ".repeat(pad), Style::default().bg(bg)),
                Span::styled(right, Style::default().fg(t.meta_fg.into()).bg(bg)),
                Span::styled(" ", Style::default().bg(bg)),
                Span::styled(
                    format!(" {glyph} "),
                    Style::default()
                        .fg(glyph_fg.into())
                        .bg(bg)
                        .add_modifier(modifier),
                ),
            ]),
        ];
        if self.expanded.contains(&key) {
            for detail in details {
                let text = crate::width::truncate(&detail, width.saturating_sub(5));
                let pad = width.saturating_sub(4 + crate::width::width(&text));
                lines.push(Line::from(vec![
                    Span::styled(bar, Style::default().fg(bar_fg).bg(bg)),
                    Span::styled("   ", Style::default().bg(bg)),
                    Span::styled(text, Style::default().fg(t.meta_fg.into()).bg(bg)),
                    Span::styled(" ".repeat(pad), Style::default().bg(bg)),
                ]));
            }
        }
        lines.push(blank());
        lines
    }

    fn finished_line(&self, item: Item, width: usize) -> Line<'static> {
        let t = crate::theme::theme();
        let key = self.key_of(item);
        let (bg, bar, bar_fg) = self.surface(key);
        let (kind, mark, ok, label, started, elapsed) = match item {
            Item::FinishedTimer(index) => {
                let row = &self.view.finished[index];
                let fired = row.status == atman_runtime::flow_store::timer::TimerStatus::Fired;
                (
                    "◔",
                    if fired { "✓" } else { "⊘" },
                    fired,
                    row.label.as_str(),
                    clock(row.scheduled_at),
                    if fired {
                        wait_text(row.scheduled_at, row.due_at)
                    } else {
                        "—".into()
                    },
                )
            }
            Item::FinishedWatcher(index) => {
                let row = &self.view.ended_watchers[index];
                let matched = row.status == "Matched";
                (
                    "◉",
                    if matched { "✓" } else { "⊘" },
                    matched,
                    row.label.as_str(),
                    clock(row.registered_at),
                    "—".into(),
                )
            }
            _ => unreachable!("scheduled entries are cards"),
        };
        let elapsed = format!("{elapsed:>5}");
        let prefix = format!(" {kind} {mark} ");
        let fixed = 1
            + crate::width::width(&prefix)
            + crate::width::width(&started)
            + 1
            + crate::width::width(&elapsed)
            + 1;
        let label = crate::width::truncate(label, width.saturating_sub(fixed + 1));
        let pad = width.saturating_sub(fixed + crate::width::width(&label));
        let mark_fg: Color = if ok {
            t.success.into()
        } else {
            t.subtle_fg.into()
        };
        Line::from(vec![
            Span::styled(bar, Style::default().fg(bar_fg).bg(bg)),
            Span::styled(prefix, Style::default().fg(mark_fg).bg(bg)),
            Span::styled(label, Style::default().fg(t.subtle_fg.into()).bg(bg)),
            Span::styled(" ".repeat(pad), Style::default().bg(bg)),
            Span::styled(started, Style::default().fg(t.meta_fg.into()).bg(bg)),
            Span::styled(" ", Style::default().bg(bg)),
            Span::styled(elapsed, Style::default().fg(t.subtle_fg.into()).bg(bg)),
            Span::styled(" ", Style::default().bg(bg)),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atman_runtime::flow_store::timer::TimerStatus;
    use chrono::Duration;

    fn row(index: u128, status: TimerStatus) -> TimerRow {
        let now = Utc::now();
        TimerRow {
            id: Uuid::from_u128(index),
            label: format!("timer {index} 日本語"),
            scheduled_at: now,
            due_at: now + Duration::minutes(index as i64) + Duration::seconds(5),
            ended_at: (status != TimerStatus::Scheduled)
                .then_some(now + Duration::seconds(index as i64)),
            status,
        }
    }

    fn view(scheduled: u128, finished: u128) -> Arc<TimersView> {
        Arc::new(TimersView {
            loaded: true,
            scheduled: (1..=scheduled)
                .map(|i| row(i, TimerStatus::Scheduled))
                .collect(),
            finished: (100..100 + finished)
                .map(|i| {
                    row(
                        i,
                        if i % 2 == 0 {
                            TimerStatus::Fired
                        } else {
                            TimerStatus::Cancelled
                        },
                    )
                })
                .collect(),
            ..TimersView::default()
        })
    }

    fn press(
        content: &mut TimersPanelContent,
        scroll: &mut u32,
        action: KeyAction,
    ) -> Vec<WmCommand> {
        let mut h_scroll = 0;
        let mut ctx = EventCtx {
            scroll,
            h_scroll: &mut h_scroll,
        };
        match content.handle_event(&WmEvent::Key(action), &mut ctx) {
            WmEventResult::Consumed(commands) => commands,
            WmEventResult::Ignored => Vec::new(),
        }
    }

    #[test]
    fn layout_offsets_cover_cards_gaps_and_expansion() {
        let mut content = TimersPanelContent::new(view(2, 3));
        // Timers header+gap (2), card 3, gap 1, card 3, gap 1, Finished header+gap (2), three rows.
        assert_eq!(*content.offsets.last().unwrap(), 2 + 3 + 1 + 3 + 1 + 2 + 3);
        let first = content.selected.unwrap();
        content.toggle(first);
        assert_eq!(*content.offsets.last().unwrap(), 15 + 3);
    }

    #[test]
    fn cancel_needs_two_presses_and_escape_disarms_first() {
        let mut content = TimersPanelContent::new(view(2, 0));
        let mut scroll = 0;
        assert!(press(&mut content, &mut scroll, KeyAction::Delete).is_empty());
        assert!(content.armed.is_some());
        // The first Escape only disarms; it does not reach the window close path.
        assert!(matches!(
            content.handle_event(
                &WmEvent::Key(KeyAction::Escape),
                &mut EventCtx {
                    scroll: &mut scroll,
                    h_scroll: &mut 0
                }
            ),
            WmEventResult::Consumed(_)
        ));
        assert!(content.armed.is_none());
        assert!(matches!(
            content.handle_event(
                &WmEvent::Key(KeyAction::Escape),
                &mut EventCtx {
                    scroll: &mut scroll,
                    h_scroll: &mut 0
                }
            ),
            WmEventResult::Ignored
        ));
        press(&mut content, &mut scroll, KeyAction::Char('x'));
        let commands = press(&mut content, &mut scroll, KeyAction::Char('x'));
        assert!(matches!(commands[..], [WmCommand::CancelTimer(id)] if id == Uuid::from_u128(1)));
        assert_eq!(content.pending.len(), 1);
        // The next snapshot without that timer settles it and reports what actually happened.
        let mut next = (*view(2, 0)).clone();
        let gone = next.scheduled.remove(0);
        next.finished.push(TimerRow {
            status: TimerStatus::Cancelled,
            ..gone
        });
        content.set_view(Arc::new(next));
        assert!(content.pending.is_empty());
        assert_eq!(content.status.as_deref(), Some("Timer cancelled"));
    }

    #[test]
    fn a_receipt_without_a_write_clears_the_spinner_on_the_next_snapshot() {
        let mut content = TimersPanelContent::new(view(1, 0));
        let mut scroll = 0;
        press(&mut content, &mut scroll, KeyAction::Delete);
        press(&mut content, &mut scroll, KeyAction::Delete);
        content.timer_cancel_result(Uuid::from_u128(1), Ok(()));
        assert_eq!(content.pending.len(), 1, "a receipt alone proves nothing");
        content.set_view(view(1, 0));
        assert!(content.pending.is_empty());
        assert_eq!(content.status.as_deref(), Some("Timer is still scheduled"));
        // The real refresh arrives later and shows the timer gone: the status follows it.
        let mut next = (*view(1, 0)).clone();
        let gone = next.scheduled.remove(0);
        next.finished.push(TimerRow {
            status: TimerStatus::Cancelled,
            ..gone
        });
        content.set_view(Arc::new(next));
        assert_eq!(content.status.as_deref(), Some("Timer cancelled"));
        let mut again = TimersPanelContent::new(view(1, 0));
        press(&mut again, &mut scroll, KeyAction::Delete);
        press(&mut again, &mut scroll, KeyAction::Delete);
        again.timer_cancel_result(Uuid::from_u128(1), Err("closed".into()));
        assert!(again.pending.is_empty());
        assert_eq!(again.status.as_deref(), Some("Not cancelled: closed"));
    }

    fn drawn(content: &mut TimersPanelContent, width: u16, height: u16) -> Vec<String> {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| content.draw(Rect::new(0, 0, width, height), frame, 0))
            .unwrap();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| terminal.backend().buffer()[(x, y)].symbol().to_owned())
                    .collect()
            })
            .collect()
    }

    fn click(content: &mut TimersPanelContent, x: u16, y: u16) -> Vec<WmCommand> {
        let event = crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x,
            row: y,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };
        let mut scroll = 0;
        let mut h_scroll = 0;
        let mut ctx = EventCtx {
            scroll: &mut scroll,
            h_scroll: &mut h_scroll,
        };
        match content.handle_event(&WmEvent::Mouse(event), &mut ctx) {
            WmEventResult::Consumed(commands) => commands,
            WmEventResult::Ignored => Vec::new(),
        }
    }

    #[test]
    fn every_drawn_row_fills_the_width_in_cards_expansion_and_finished_rows() {
        let mut content = TimersPanelContent::new(view(2, 2));
        let first = content.selected.unwrap();
        content.toggle(first);
        let now = Utc::now();
        for entry in content.entries.clone() {
            for line in content.entry_lines(entry, 50, now) {
                if !line.spans.is_empty() && !matches!(entry, Entry::Header(..)) {
                    assert_eq!(
                        crate::width::spans_width(line.spans.iter()),
                        50,
                        "{entry:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn mouse_toggles_a_card_and_the_cross_needs_two_clicks() {
        let mut content = TimersPanelContent::new(view(2, 1));
        let text = drawn(&mut content, 60, 24);
        // Header, gap, then the first card: blank row, main row, blank row.
        assert!(text[0].starts_with(" Timers 2"), "{}", text[0]);
        assert!(
            text[3].contains("◔ timer 1") && text[3].contains("in 1:0"),
            "{}",
            text[3]
        );
        assert!(text[3].contains(" ✕ "), "{}", text[3]);
        // A click on the card body expands it (height 6), pushing the next card down.
        assert!(click(&mut content, 20, 3).is_empty());
        let text = drawn(&mut content, 60, 24);
        assert!(
            text[4].contains(&format!("id {}", Uuid::from_u128(1))),
            "{}",
            text[4]
        );
        assert!(text[5].contains("set ") && text[5].contains("due "));
        // ✕ is a 3-cell target on the card's middle row: the first click arms, the second sends.
        assert!(click(&mut content, 57, 3).is_empty());
        let text = drawn(&mut content, 60, 24);
        assert!(text[3].contains(" ⚠ "), "{}", text[3]);
        assert!(text[23].contains("Press ✕ or Delete again"), "{}", text[23]);
        let commands = click(&mut content, 58, 3);
        assert!(matches!(commands[..], [WmCommand::CancelTimer(id)] if id == Uuid::from_u128(1)));
        assert!(drawn(&mut content, 60, 24)[3].contains(" ◑ "));
    }

    #[test]
    fn loading_empty_and_error_states_have_their_own_body_and_retry() {
        let mut content = TimersPanelContent::default();
        assert!(
            drawn(&mut content, 50, 12)
                .iter()
                .any(|row| row.contains("Loading timers"))
        );
        assert!(content.has_active_animation());
        content.set_view(Arc::new(TimersView {
            loaded: true,
            ..TimersView::default()
        }));
        assert!(
            drawn(&mut content, 50, 12)
                .iter()
                .any(|row| row.contains("No timers or watchers"))
        );
        assert!(!content.has_active_animation());
        content.set_view(Arc::new(TimersView {
            error: Some("journal busy".into()),
            ..TimersView::default()
        }));
        let text = drawn(&mut content, 50, 12);
        assert!(text[5].contains("Timers unavailable: journal busy"));
        assert!(text[11].contains("↻ Retry"));
        assert!(matches!(
            click(&mut content, 45, 11)[..],
            [WmCommand::RetryActivity]
        ));
        let mut scroll = 0;
        assert!(matches!(
            press(&mut content, &mut scroll, KeyAction::Char('r'))[..],
            [WmCommand::RetryActivity]
        ));
    }

    #[test]
    fn scrolling_clamps_and_keyboard_selection_stays_visible() {
        let mut content = TimersPanelContent::new(view(1, 30));
        let mut scroll = 0;
        drawn(&mut content, 60, 12);
        press(&mut content, &mut scroll, KeyAction::CursorEnd);
        drawn(&mut content, 60, 12);
        let (shown, _, _) = content.extract_state();
        let total = *content.offsets.last().unwrap();
        assert_eq!(
            shown,
            total - 11,
            "the last row is revealed and never scrolled past the end"
        );
        let mut past = 0;
        press(&mut content, &mut past, KeyAction::PageDown);
        assert!(past <= total - 11);
    }

    #[test]
    fn selection_moves_and_finished_rows_are_not_cancellable() {
        let mut content = TimersPanelContent::new(view(1, 2));
        let mut scroll = 0;
        press(&mut content, &mut scroll, KeyAction::CursorEnd);
        // Finished rows list the newest end first, so the last row is the oldest timer.
        assert_eq!(content.selected, Some(Key::Timer(Uuid::from_u128(100))));
        assert!(press(&mut content, &mut scroll, KeyAction::Delete).is_empty());
        assert!(content.armed.is_none());
        press(&mut content, &mut scroll, KeyAction::HistoryUp);
        assert_eq!(content.selected, Some(Key::Timer(Uuid::from_u128(101))));
    }
}
