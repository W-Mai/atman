use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::app::OutputItem;
use crate::wm::WmHitmap;
use crate::wm::component::{
    EventCtx, HitRegion, HitTarget, RenderCtx, SizeHint, WindowComponent, WmEvent, WmEventResult,
};

const OVERSCAN_ROWS: usize = 8;

/// Hit handle prefix for finished timers; the id follows. The click opens the Timers window on that timer.
pub(crate) const TIMER_ROW_PREFIX: &str = "timer:";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HistoryRow {
    Task(usize),
    Timer(usize),
}

fn history_render_range(total: usize, scroll: u32, height: usize) -> (usize, usize, usize) {
    let scroll = (scroll as usize).min(total.saturating_sub(height));
    let start = scroll.saturating_sub(OVERSCAN_ROWS);
    let end = scroll
        .saturating_add(height)
        .saturating_add(OVERSCAN_ROWS)
        .min(total);
    (start, end, scroll)
}

#[derive(Default)]
pub struct HistoryPanelContent {
    pub scroll: u32,
    ordered_revision: Option<u64>,
    completed: Vec<usize>,
    timers: std::sync::Arc<crate::timers::TimersView>,
    rows: Vec<HistoryRow>,
    rows_stale: bool,
}

impl HistoryPanelContent {
    fn update_order(&mut self, snapshots: &[atman_runtime::TaskSnapshot], revision: u64) {
        if self.ordered_revision == Some(revision) {
            return;
        }
        self.completed.clear();
        self.completed.extend(
            snapshots
                .iter()
                .enumerate()
                .filter_map(|(index, snapshot)| (!snapshot.is_running()).then_some(index)),
        );
        self.completed
            .sort_by_key(|&index| std::cmp::Reverse(snapshots[index].ended_at));
        self.ordered_revision = Some(revision);
        self.rows_stale = true;
    }

    /// Tasks carry monotonic instants and timers carry UTC times, so both are placed on the wall clock
    /// when the order is built. Rebuilt only when tasks or timers changed.
    fn update_rows(&mut self, snapshots: &[atman_runtime::TaskSnapshot]) {
        if !std::mem::take(&mut self.rows_stale) {
            return;
        }
        let (now, wall) = (std::time::Instant::now(), chrono::Utc::now());
        let mut rows: Vec<(chrono::DateTime<chrono::Utc>, HistoryRow)> = self
            .completed
            .iter()
            .map(|&index| {
                let ended = snapshots[index].ended_at.unwrap_or(now);
                let ago = now.saturating_duration_since(ended);
                let ago = chrono::Duration::from_std(ago).unwrap_or_default();
                (wall - ago, HistoryRow::Task(index))
            })
            .chain(
                self.timers
                    .finished
                    .iter()
                    .enumerate()
                    .map(|(index, row)| (row.history_time(), HistoryRow::Timer(index))),
            )
            .collect();
        rows.sort_by_key(|(time, _)| std::cmp::Reverse(*time));
        self.rows = rows.into_iter().map(|(_, row)| row).collect();
    }
}

impl WindowComponent for HistoryPanelContent {
    fn set_timers(&mut self, view: std::sync::Arc<crate::timers::TimersView>) {
        if !std::sync::Arc::ptr_eq(&self.timers, &view) {
            self.timers = view;
            self.rows_stale = true;
        }
    }

    fn render_content(&mut self, area: Rect, frame: &mut Frame, ctx: &RenderCtx) -> Vec<HitRegion> {
        let area = Rect::new(
            area.x + 1,
            area.y,
            area.width.saturating_sub(2),
            area.height,
        );
        self.update_order(ctx.snapshots, ctx.task_snapshots_revision);
        self.update_rows(ctx.snapshots);
        let mut hitmap = WmHitmap::default();
        render_history_content(
            frame,
            area,
            ctx.snapshots,
            &self.rows,
            &self.timers,
            ctx.items,
            ctx.handle_index,
            &mut hitmap,
            ctx.hovered_history_row,
            self.scroll,
            ctx.window_id,
        );
        hitmap
            .history_row_rects
            .into_iter()
            .map(|(_, handle, rect)| HitRegion {
                target: HitTarget::HistoryRow(handle),
                rect,
            })
            .collect()
    }

    fn handle_event(&mut self, _event: &WmEvent, _ctx: &mut EventCtx) -> WmEventResult {
        WmEventResult::Ignored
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

#[allow(clippy::too_many_arguments)]
fn render_history_content(
    f: &mut Frame,
    area: Rect,
    snapshots: &[atman_runtime::TaskSnapshot],
    completed: &[HistoryRow],
    timers: &crate::timers::TimersView,
    items: crate::flow_view::OutputItems<'_>,
    handle_index: &std::collections::HashMap<String, usize>,
    hitmap: &mut WmHitmap,
    hovered_row: &Option<String>,
    scroll: u32,
    window_id: crate::wm::WindowId,
) {
    let t = crate::theme::theme();
    let bar_color: Color = t.subtle_fg.into();
    let content_bg: Color = t.code_bg.into();
    let hover_bg: Color = t.code_bg.lerp(t.work_hover_bg, 0.3);
    let visible_height = area.height as usize;
    let (render_start, render_end, scroll) =
        history_render_range(completed.len(), scroll, visible_height);

    let mut lines: Vec<Line> = Vec::new();
    for &entry in &completed[render_start..render_end] {
        let i = lines.len() + render_start;
        let (handle, kind_icon, icon, st_color, label_text, started, elapsed) = match entry {
            HistoryRow::Task(index) => {
                let snap = &snapshots[index];
                let summary = task_summary_line(
                    snap,
                    handle_index
                        .get(&snap.source_handle)
                        .and_then(|&index| items.get(index)),
                );
                (
                    snap.source_handle.clone(),
                    crate::wm::WindowContent::Task {
                        handle: snap.source_handle.clone(),
                        kind: snap.kind,
                    }
                    .icon(),
                    super::common::status_icon(snap.status),
                    super::common::status_color(snap.status),
                    if summary.is_empty() {
                        snap.label.clone()
                    } else {
                        format!("{} · {}", snap.label, summary)
                    },
                    format_started_at(snap),
                    super::common::format_elapsed(snap.elapsed_ms()),
                )
            }
            HistoryRow::Timer(index) => {
                // Started is the set time (timer ids are model-chosen, so they carry no time);
                // elapsed is the planned wait, and a dash when the timer was cancelled.
                let row = &timers.finished[index];
                let fired = row.status == atman_runtime::flow_store::timer::TimerStatus::Fired;
                let status = if fired {
                    atman_runtime::TaskStatus::Ok
                } else {
                    atman_runtime::TaskStatus::Killed
                };
                (
                    format!("{TIMER_ROW_PREFIX}{}", row.id),
                    "◔",
                    super::common::status_icon(status),
                    super::common::status_color(status),
                    row.label.clone(),
                    crate::timers::clock(row.scheduled_at),
                    format!(
                        "{:>5}",
                        if fired {
                            crate::timers::wait_text(row.scheduled_at, row.due_at)
                        } else {
                            "—".to_owned()
                        }
                    ),
                )
            }
        };
        let visible_i = i
            .checked_sub(scroll)
            .filter(|offset| *offset < visible_height);
        let is_hovered = hovered_row.as_deref() == Some(handle.as_str());
        if let Some(visible_i) = visible_i {
            hitmap.history_row_rects.push((
                window_id,
                handle.clone(),
                Rect {
                    x: area.x,
                    y: area.y + visible_i as u16,
                    width: area.width,
                    height: 1,
                },
            ));
        }
        let row_bg = if is_hovered { hover_bg } else { content_bg };
        let bar = if is_hovered { "▌" } else { "▎" };
        let label_fg = if is_hovered {
            t.tinted_fg.into()
        } else {
            t.subtle_fg.into()
        };
        let time_fg: Color = t.meta_fg.into();
        let bar_str = format!("{bar} ");
        let kind_str = format!("{kind_icon} ");
        let icon_str = format!("{icon} ");
        let prefix_w: u16 = crate::width::width(bar_str.as_str()) as u16
            + crate::width::width(kind_str.as_str()) as u16
            + crate::width::width(icon_str.as_str()) as u16;
        let suffix_w: u16 = crate::width::width(started.as_str()) as u16
            + 1
            + crate::width::width(elapsed.as_str()) as u16
            + 1;
        let content_max = area.width.saturating_sub(prefix_w + suffix_w + 1) as usize;
        let label = crate::width::truncate(&label_text, content_max);
        let label_w = crate::width::width(label.as_str()) as u16;
        let pad = area
            .width
            .saturating_sub(prefix_w)
            .saturating_sub(label_w)
            .saturating_sub(suffix_w)
            .max(1);
        lines.push(Line::from(vec![
            Span::styled(bar_str, Style::default().fg(bar_color).bg(row_bg)),
            Span::styled(kind_str, Style::default().fg(st_color).bg(row_bg)),
            Span::styled(icon_str, Style::default().fg(st_color).bg(row_bg)),
            Span::styled(label, Style::default().fg(label_fg).bg(row_bg)),
            Span::styled(" ".repeat(pad as usize), Style::default().bg(row_bg)),
            Span::styled(started, Style::default().fg(time_fg).bg(row_bg)),
            Span::styled(" ", Style::default().bg(row_bg)),
            Span::styled(elapsed, Style::default().fg(label_fg).bg(row_bg)),
            Span::styled(" ", Style::default().bg(row_bg)),
        ]));
    }
    if completed.is_empty() {
        let msg = "no completed tasks";
        let total_pad = area.width as usize;
        let left = total_pad.saturating_sub(msg.len()) / 2;
        lines.push(Line::from(vec![
            Span::styled(" ".repeat(left), Style::default()),
            Span::styled(msg, Style::default().fg(t.subtle_fg.into())),
        ]));
    }
    let local_scroll = scroll.saturating_sub(render_start) as u16;
    f.render_widget(Paragraph::new(lines).scroll((local_scroll, 0)), area);
}

fn task_summary_line(snap: &atman_runtime::TaskSnapshot, item: Option<&OutputItem>) -> String {
    use atman_runtime::TaskKind;
    match snap.kind {
        TaskKind::Bash => {
            if let Some(OutputItem::Bash { output, .. }) = item {
                for line in output.lines().rev() {
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        return trimmed.to_string();
                    }
                }
            }
            String::new()
        }
        TaskKind::Terminal => {
            if let Some(OutputItem::Terminal { screen, .. }) = item {
                let cols = screen.cols as usize;
                let rows = screen.rows as usize;
                if cols > 0 && rows > 0 {
                    for r in (0..rows).rev() {
                        let start = r * cols;
                        let end = start + cols;
                        let line: String = screen
                            .cells
                            .get(start..end)
                            .map(|cells| cells.iter().map(|c| c.chars.as_str()).collect::<String>())
                            .unwrap_or_default();
                        let trimmed = line.trim();
                        if !trimmed.is_empty() {
                            return trimmed.to_string();
                        }
                    }
                }
            }
            String::new()
        }
        _ => String::new(),
    }
}

fn format_started_at(snap: &atman_runtime::TaskSnapshot) -> String {
    if let Some(ts) = snap.id.0.get_timestamp() {
        let (secs, _nanos) = ts.to_unix();
        if let Some(dt) = chrono::DateTime::from_timestamp(secs as i64, 0) {
            return dt
                .with_timezone(&chrono::Local)
                .format("%H:%M:%S")
                .to_string();
        }
    }
    "--:--:--".to_string()
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use atman_runtime::{TaskId, TaskKind, TaskSnapshot, TaskStatus};

    use super::{HistoryPanelContent, OVERSCAN_ROWS, history_render_range};

    fn completed(handle: &str, ended_at: Instant) -> TaskSnapshot {
        TaskSnapshot {
            id: TaskId::now(),
            kind: TaskKind::Bash,
            label: handle.to_owned(),
            command: None,
            status: TaskStatus::Ok,
            started_at: ended_at - Duration::from_secs(1),
            ended_at: Some(ended_at),
            source_handle: handle.to_owned(),
            session_id: "session".into(),
            workspace_id: None,
            flow_run_id: None,
            termination: None,
        }
    }

    #[test]
    fn completed_order_rebuilds_only_for_a_new_snapshot_revision() {
        let now = Instant::now();
        let mut snapshots = vec![
            completed("older", now - Duration::from_secs(2)),
            completed("newer", now),
        ];
        let mut panel = HistoryPanelContent::default();

        panel.update_order(&snapshots, 1);
        assert_eq!(panel.completed, vec![1, 0]);

        snapshots[0].ended_at = Some(now + Duration::from_secs(2));
        panel.update_order(&snapshots, 1);
        assert_eq!(panel.completed, vec![1, 0]);

        panel.update_order(&snapshots, 2);
        assert_eq!(panel.completed, vec![0, 1]);
    }

    #[test]
    fn finished_timers_join_tasks_on_the_wall_clock_and_click_target_the_timer() {
        use crate::timers::{TimerRow, TimersView};
        use crate::wm::component::WindowComponent;
        use atman_runtime::flow_store::timer::TimerStatus;
        use ratatui::{Terminal, backend::TestBackend};

        let now = Instant::now();
        let wall = chrono::Utc::now();
        let mut snapshots = vec![completed("task-old", now - Duration::from_secs(600))];
        snapshots.push(completed("task-new", now - Duration::from_secs(1)));
        let timer = |id: u128, ended_ago: i64, status| TimerRow {
            id: uuid::Uuid::from_u128(id),
            label: format!("timer {id}"),
            scheduled_at: wall - chrono::Duration::seconds(ended_ago + 60),
            due_at: wall - chrono::Duration::seconds(ended_ago),
            ended_at: Some(wall - chrono::Duration::seconds(ended_ago)),
            status,
        };
        let mut panel = HistoryPanelContent::default();
        panel.set_timers(std::sync::Arc::new(TimersView {
            loaded: true,
            finished: vec![
                timer(1, 300, TimerStatus::Fired),
                timer(2, 3000, TimerStatus::Cancelled),
            ],
            ..TimersView::default()
        }));
        panel.update_order(&snapshots, 1);
        panel.update_rows(&snapshots);
        use super::HistoryRow::{Task, Timer};

        assert_eq!(panel.rows, [Task(1), Timer(0), Task(0), Timer(1)]);

        let mut hitmap = crate::wm::WmHitmap::default();
        let mut terminal = Terminal::new(TestBackend::new(70, 6)).unwrap();
        terminal
            .draw(|frame| {
                super::render_history_content(
                    frame,
                    frame.area(),
                    &snapshots,
                    &panel.rows,
                    &panel.timers,
                    crate::flow_view::OutputItems::from(&[][..]),
                    &std::collections::HashMap::new(),
                    &mut hitmap,
                    &None,
                    0,
                    crate::wm::WindowId(1),
                );
            })
            .unwrap();
        let text: Vec<String> = (0..4)
            .map(|y| {
                (0..70)
                    .map(|x| terminal.backend().buffer()[(x, y)].symbol().to_owned())
                    .collect()
            })
            .collect();
        assert!(text[1].contains("◔ ✓ timer 1"), "{}", text[1]);
        assert!(
            text[3].contains("◔ ⊘ timer 2") && text[3].contains('—'),
            "{}",
            text[3]
        );
        let handles: Vec<_> = hitmap
            .history_row_rects
            .iter()
            .map(|(_, handle, _)| handle.as_str())
            .collect();
        assert_eq!(handles[1], format!("timer:{}", uuid::Uuid::from_u128(1)));
        assert_eq!(handles.len(), 4);
    }

    #[test]
    fn history_window_stays_bounded_past_u16_indices() {
        let height = 25;
        let (start, end, scroll) = history_render_range(100_000, 70_000, height);

        assert_eq!(scroll, 70_000);
        assert_eq!(start, 70_000 - OVERSCAN_ROWS);
        assert_eq!(end, 70_000 + height + OVERSCAN_ROWS);
        assert!(end - start <= height + OVERSCAN_ROWS * 2);
    }
}
