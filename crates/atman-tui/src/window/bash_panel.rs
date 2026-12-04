use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::wm::component::{
    EventCtx, HitRegion, RenderCtx, SizeHint, WindowComponent, WmEvent, WmEventResult,
};

mod log;

pub struct BashPanelContent {
    pub handle: String,
    pub scroll: u32,
    projection: BashPanelProjection,
    selection_projection: Option<crate::selection::VisibleSelectionProjection>,
    log: log::LogSource,
    retry_rect: Option<Rect>,
    retry_hover: bool,
}

impl BashPanelContent {
    pub fn new(handle: String) -> Self {
        Self {
            handle,
            scroll: 0,
            projection: BashPanelProjection::default(),
            selection_projection: None,
            log: Default::default(),
            retry_rect: None,
            retry_hover: false,
        }
    }

    pub(crate) fn with_log_source(mut self, path: Option<std::path::PathBuf>) -> Self {
        self.log = log::LogSource::new(path);
        self
    }
}

impl WindowComponent for BashPanelContent {
    fn has_active_animation(&self) -> bool {
        self.log.is_waiting()
    }

    fn render_content(&mut self, area: Rect, frame: &mut Frame, ctx: &RenderCtx) -> Vec<HitRegion> {
        self.retry_rect = None;
        let area = Rect::new(
            area.x + 1,
            area.y,
            area.width.saturating_sub(2),
            area.height,
        );
        let snap = ctx
            .task_handle_index
            .get(&self.handle)
            .and_then(|&index| ctx.snapshots.get(index));
        let detail = ctx.task_detail(&self.handle);
        let item = detail.as_ref().map(|(_, item, _)| *item);
        let revision = detail.map_or(crate::app::OutputRevision::default(), |(_, _, revision)| {
            revision
        });
        let source_generation = revision.source_generation;
        self.selection_projection = None;
        use crate::app::OutputItem;
        let live = match item {
            Some(OutputItem::Bash {
                title,
                command,
                output,
                done,
                ..
            }) => Some((title.as_deref(), command.as_deref(), output.as_str(), *done)),
            _ => None,
        };
        if live.is_some() {
            self.log.suspend();
        }
        if live.is_none() {
            let body_width = usize::from(area.width).saturating_sub(3).max(1);
            if let Some(index) = self.log.prepare(body_width) {
                self.projection.index = index;
            }
            if self.log.is_waiting() {
                frame.render_widget(
                    Paragraph::new(crate::loading::line(
                        "Loading output",
                        ctx.animation_frame,
                        area.width,
                    )),
                    area,
                );
                return Vec::new();
            }
        }
        let source = live.or_else(|| {
            self.log.output().map(|output| {
                (
                    None,
                    snap.and_then(|snapshot| snapshot.command.as_deref()),
                    output,
                    snap.is_none_or(|snapshot| snapshot.status.is_terminal()),
                )
            })
        });
        if let Some((title, command, output, done)) = source {
            let source = BashPanelSource {
                command: command.or(snap.and_then(|snap| snap.command.as_deref())),
                output,
                generation: if live.is_some() { source_generation } else { 0 },
            };
            if let Some(snap) = snap {
                if let Some((body_area, lines)) = render_bash_content(
                    frame,
                    area,
                    snap,
                    source,
                    &mut self.scroll,
                    &mut self.projection,
                ) {
                    self.selection_projection =
                        Some(crate::window::common::window_text_projection(
                            ctx.window_id,
                            "bash-output",
                            revision,
                            &lines,
                            body_area,
                            0,
                        ));
                }
            } else {
                if let Some((body_area, lines)) = render_bash_screen(
                    frame,
                    area,
                    title.unwrap_or(&self.handle),
                    source,
                    done,
                    &mut self.scroll,
                    &mut self.projection,
                ) {
                    self.selection_projection =
                        Some(crate::window::common::window_text_projection(
                            ctx.window_id,
                            "bash-output",
                            revision,
                            &lines,
                            body_area,
                            0,
                        ));
                }
            }
        } else if let Some(error) = &self.log.error {
            frame.render_widget(
                Paragraph::new(vec![
                    Line::from("Output unavailable"),
                    Line::from(error.clone()),
                ])
                .style(Style::default().fg(crate::theme::theme().subtle_fg.into())),
                area,
            );
            if area.height > 2 {
                let height = area.height.saturating_sub(2).min(3);
                let button = Rect::new(area.x, area.y + 2, area.width.min(16), height);
                self.retry_rect = Some(button);
                let theme = crate::theme::theme();
                let mut style = Style::default().fg(theme.subtle_fg.into());
                if self.retry_hover {
                    style = style.bg(theme.work_hover_bg.into());
                }
                let mut lines = vec![Line::from(""); usize::from(height)];
                lines[usize::from(height / 2)] = Line::from("Retry  R");
                frame.render_widget(Paragraph::new(lines).centered().style(style), button);
                return vec![HitRegion {
                    target: crate::wm::component::HitTarget::Content,
                    rect: button,
                }];
            }
        } else if let Some(snap) = snap {
            super::common::render_task_meta(
                frame,
                area,
                atman_runtime::TaskKind::Bash,
                snap,
                &mut self.scroll,
            );
        } else {
            render_bash_unavailable(frame, area, &self.handle);
        }
        Vec::new()
    }

    fn selection_projection(&self) -> Option<crate::selection::VisibleSelectionProjection> {
        self.selection_projection.clone()
    }

    fn handle_event(&mut self, event: &WmEvent, _ctx: &mut EventCtx) -> WmEventResult {
        use crossterm::event::{MouseButton, MouseEventKind};
        if let WmEvent::Mouse(mouse) = event {
            self.retry_hover = self
                .retry_rect
                .is_some_and(|rect| rect.contains((mouse.column, mouse.row).into()));
        }
        if self.log.error.is_some()
            && (matches!(event, WmEvent::Key(crate::keys::KeyAction::Char('r' | 'R')))
                || matches!(event, WmEvent::Mouse(mouse) if self.retry_hover && mouse.kind == MouseEventKind::Down(MouseButton::Left)))
        {
            self.log.retry();
            return WmEventResult::Consumed(Vec::new());
        }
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
            min: (20, 6),
            max: None,
            preferred: (88, 29),
        }
    }
}

#[derive(Clone, Copy)]
struct BashPanelSource<'a> {
    command: Option<&'a str>,
    output: &'a str,
    generation: u64,
}

fn render_bash_content(
    f: &mut Frame,
    area: Rect,
    snap: &atman_runtime::TaskSnapshot,
    source: BashPanelSource<'_>,
    scroll: &mut u32,
    projection: &mut BashPanelProjection,
) -> Option<(Rect, Vec<Line<'static>>)> {
    let t = crate::theme::theme();
    let header = Line::from(vec![
        Span::styled(
            format!(" {} ", super::common::status_icon(snap.status)),
            Style::default().fg(super::common::status_color(snap.status)),
        ),
        Span::styled(&snap.label, Style::default().fg(t.tinted_fg.into())),
        Span::raw(" "),
        Span::styled(
            format!(
                "{} · {}",
                snap.status.display_label(),
                super::common::format_elapsed(snap.elapsed_ms())
            ),
            Style::default().fg(t.subtle_fg.into()),
        ),
    ]);
    let header_area = Rect { height: 1, ..area };
    f.render_widget(Paragraph::new(header), header_area);

    let body_area = Rect {
        y: area.y + 2,
        height: area.height.saturating_sub(2),
        ..area
    };
    if body_area.height == 0 {
        return None;
    }

    let lines = projection.visible_lines(
        source.command,
        source.output,
        source.generation,
        body_area.width as usize,
        body_area.height as usize,
        scroll,
    );
    f.render_widget(Paragraph::new(lines.clone()), body_area);
    Some((body_area, lines))
}

fn render_bash_unavailable(f: &mut Frame, area: Rect, title: &str) {
    let t = crate::theme::theme();
    let mut lines = vec![Line::from(""); area.height as usize / 2];
    lines.push(Line::from(vec![
        Span::styled(" ◐ ", Style::default().fg(t.subtle_fg.into())),
        Span::styled(
            "bash output unavailable",
            Style::default().fg(t.subtle_fg.into()),
        ),
    ]));
    lines.push(Line::from(vec![Span::styled(
        format!("task `{title}`: session log could not be loaded"),
        Style::default().fg(t.meta_fg.into()),
    )]));
    f.render_widget(Paragraph::new(lines), area);
}

fn render_bash_screen(
    f: &mut Frame,
    area: Rect,
    title: &str,
    source: BashPanelSource<'_>,
    done: bool,
    scroll: &mut u32,
    projection: &mut BashPanelProjection,
) -> Option<(Rect, Vec<Line<'static>>)> {
    let t = crate::theme::theme();
    let icon = if done { "✓" } else { "◐" };
    let icon_color = if done { t.success } else { t.accent };
    let header = Line::from(vec![
        Span::styled(format!(" {icon} "), Style::default().fg(icon_color.into())),
        Span::styled(title, Style::default().fg(t.tinted_fg.into())),
    ]);
    let header_area = Rect { height: 1, ..area };
    f.render_widget(Paragraph::new(header), header_area);

    let body_area = Rect {
        y: area.y + 2,
        height: area.height.saturating_sub(2),
        ..area
    };
    if body_area.height == 0 {
        return None;
    }

    let lines = projection.visible_lines(
        source.command,
        source.output,
        source.generation,
        body_area.width as usize,
        body_area.height as usize,
        scroll,
    );
    f.render_widget(Paragraph::new(lines.clone()), body_area);
    Some((body_area, lines))
}

#[derive(Default)]
struct BashPanelProjection {
    index: crate::wrapped_text::WrappedRowIndex,
    command: Option<String>,
    width: usize,
    theme: Option<crate::theme::ThemeMode>,
    fixed_lines: Vec<Line<'static>>,
    prepared_start: usize,
    prepared_end: usize,
    prepared_lines: Vec<Line<'static>>,
    #[cfg(test)]
    indexed_source_bytes: usize,
    #[cfg(test)]
    materialized_output_rows: usize,
}

impl BashPanelProjection {
    const OUTPUT_PREFIX: &'static str = " ";
    const RIGHT_PAD: usize = 2;

    fn visible_lines(
        &mut self,
        command: Option<&str>,
        output: &str,
        source_generation: u64,
        width: usize,
        viewport_rows: usize,
        scroll: &mut u32,
    ) -> Vec<Line<'static>> {
        let width = width.max(1);
        let body_width = width
            .saturating_sub(crate::width::width(Self::OUTPUT_PREFIX))
            .saturating_sub(Self::RIGHT_PAD)
            .max(1);
        let update = self.index.update(
            output,
            source_generation,
            body_width,
            crate::wrapped_text::WrappedLineMode::SplitNewline,
        );
        #[cfg(test)]
        {
            self.indexed_source_bytes = self
                .indexed_source_bytes
                .saturating_add(update.indexed_bytes);
        }
        let theme = crate::theme::current_mode();
        let fixed_changed =
            self.width != width || self.command.as_deref() != command || self.theme != Some(theme);
        if fixed_changed {
            self.width = width;
            self.theme = Some(theme);
            self.command = command.map(str::to_owned);
            self.fixed_lines.clear();
            if let Some(command) = command.filter(|command| !command.is_empty()) {
                self.fixed_lines
                    .extend(super::common::detail_command_lines(command, width));
                self.fixed_lines.push(Line::from(""));
            }
            self.fixed_lines
                .push(super::common::detail_section_label("output", width));
        }
        if fixed_changed || update.rebuilt || update.indexed_bytes > 0 {
            self.prepared_start = 0;
            self.prepared_end = 0;
            self.prepared_lines.clear();
        }

        let total_rows = self.fixed_lines.len().saturating_add(self.index.len());
        let max_scroll = total_rows
            .saturating_sub(viewport_rows)
            .min(u32::MAX as usize) as u32;
        *scroll = (*scroll).min(max_scroll);
        let start = *scroll as usize;
        let end = start.saturating_add(viewport_rows).min(total_rows);
        if start < self.prepared_start || end > self.prepared_end {
            let t = crate::theme::theme();
            let body_style = Style::default().fg(t.tinted_fg.into()).bg(t.code_bg.into());
            let output_offset = self.fixed_lines.len();
            let mut lines = Vec::with_capacity(end.saturating_sub(start));
            for row in start..end {
                if row < output_offset {
                    lines.push(self.fixed_lines[row].clone());
                } else {
                    let body = self
                        .index
                        .row(output, row.saturating_sub(output_offset))
                        .unwrap_or_default();
                    lines.push(crate::output::line_with_right_pad(
                        Self::OUTPUT_PREFIX,
                        body,
                        width,
                        body_style,
                        body_style,
                    ));
                    #[cfg(test)]
                    {
                        self.materialized_output_rows =
                            self.materialized_output_rows.saturating_add(1);
                    }
                }
            }
            self.prepared_start = start;
            self.prepared_end = end;
            self.prepared_lines = lines;
        }
        let local_start = start.saturating_sub(self.prepared_start);
        let local_end = end.saturating_sub(self.prepared_start);
        self.prepared_lines[local_start..local_end].to_vec()
    }
}

#[cfg(test)]
fn bash_detail_lines(command: Option<&str>, output: &str, width: usize) -> Vec<Line<'static>> {
    let t = crate::theme::theme();
    let body_style = Style::default().fg(t.tinted_fg.into()).bg(t.code_bg.into());
    let mut lines = Vec::new();
    if let Some(command) = command.filter(|command| !command.is_empty()) {
        lines.extend(super::common::detail_command_lines(command, width));
        lines.push(Line::from(""));
    }
    lines.push(super::common::detail_section_label("output", width));
    for row in crate::output::wrap_with_prefix(output, width, " ", " ") {
        lines.push(crate::output::line_with_right_pad(
            &row.prefix,
            &row.body,
            width,
            body_style,
            body_style,
        ));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use atman_runtime::task_registry::{TaskSnapshot, TaskStatus};
    use std::collections::HashSet;

    fn snapshot(src: &str) -> TaskSnapshot {
        TaskSnapshot {
            id: atman_runtime::TaskId::now(),
            kind: atman_runtime::TaskKind::Bash,
            label: format!("bash {src}"),
            command: Some("cargo test --workspace".into()),
            status: TaskStatus::Ok,
            started_at: std::time::Instant::now(),
            ended_at: Some(std::time::Instant::now()),
            source_handle: src.to_string(),
            session_id: "s".to_string(),
            workspace_id: None,
            flow_run_id: None,
            termination: None,
        }
    }

    fn bash_item(src: &str, output: &str, done: bool) -> crate::app::OutputItem {
        crate::app::OutputItem::Bash {
            handle: src.to_string(),
            title: None,
            command: Some("cargo test --workspace".into()),
            output: output.to_string(),
            outcome: Default::default(),
            done,
            expanded: false,
        }
    }

    fn render(panel: &mut BashPanelContent, ctx: &RenderCtx<'_>) -> Vec<String> {
        use ratatui::backend::TestBackend;
        let mut terminal = ratatui::Terminal::new(TestBackend::new(50, 10)).unwrap();
        terminal
            .draw(|f| {
                panel.render_content(f.area(), f, ctx);
            })
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content
            .chunks(50)
            .map(|row| row.iter().map(|c| c.symbol()).collect::<String>())
            .collect()
    }

    #[test]
    fn renders_output_when_item_and_snapshot_present() {
        let items = [bash_item("bg_s_1", "hello\nworld", true)];
        let snaps = [snapshot("bg_s_1")];
        let mut panel = BashPanelContent::new("bg_s_1".into());
        let empty_tools: HashSet<String> = HashSet::new();
        let empty_mcp: HashSet<String> = HashSet::new();
        let empty_resources = std::collections::HashMap::new();
        let empty_prompts = std::collections::HashMap::new();
        let browser = crate::mcp_manager::McpBrowserState {
            tab: crate::mcp_manager::McpBrowserTab::Resources,
            content_revision: 0,
            hovered_action: None,
            remove_armed: None,
            resources: &empty_resources,
            prompts: &empty_prompts,
            remote: None,
        };
        let handle_index = std::collections::HashMap::from([("bg_s_1".to_string(), 0)]);
        let detached_task_details = std::collections::HashMap::new();
        let task_handle_index = std::collections::HashMap::from([("bg_s_1".to_string(), 0)]);
        let ctx = RenderCtx {
            window_id: crate::wm::WindowId(1),
            snapshots: &snaps,
            items: (&items).into(),
            item_revisions: &[],
            handle_index: &handle_index,
            detached_task_details: &detached_task_details,
            task_handle_index: &task_handle_index,
            workflow_run_to_panel: &handle_index,
            task_snapshots_revision: 0,
            interaction_revision: 0,
            animation_frame: 0,
            expanded_tools: &empty_tools,
            activity_nodes: &[],
            mcp_servers: &[],
            expanded_mcp_servers: &empty_mcp,
            mcp_selected: 0,
            hovered_mcp_row: &None,
            mcp_browser: &browser,
            hovered_history_row: &None,
        };
        let lines = render(&mut panel, &ctx);
        let joined = lines.join("\n");
        assert!(
            joined.contains("hello") && joined.contains("world"),
            "panel should show bash output, got:\n{joined}"
        );
        assert!(
            joined.contains("cargo test --workspace"),
            "panel should show the raw command, got:\n{joined}"
        );
    }

    #[test]
    fn renders_output_nested_inside_tool_dispatch_without_top_level_handle_index() {
        let items = [crate::app::OutputItem::ToolDispatch {
            calls: vec![crate::app::ToolCallView {
                id: "call-1".into(),
                tool: "bash.spawn".into(),
                intent: "Inspect output".into(),
                input: serde_json::json!({"cmd": "printf nested"}),
                status: crate::app::ToolCallStatus::Ok,
                disclosure: crate::app::Disclosure::Summary,
                detail: Some(std::sync::Arc::new(bash_item(
                    "bg_nested_1",
                    "nested output is visible",
                    true,
                ))),
                draft_index: None,
                draft_preview: crate::app::ToolDraftPreview::default(),
                applied_edit: None,
                started_at: std::time::Instant::now(),
                ended_at: Some(std::time::Instant::now()),
            }],
        }];
        let mut panel = BashPanelContent::new("bg_nested_1".into());
        let empty_tools = HashSet::new();
        let empty_mcp = HashSet::new();
        let empty_resources = std::collections::HashMap::new();
        let empty_prompts = std::collections::HashMap::new();
        let empty_indices = std::collections::HashMap::new();
        let detached_task_details = std::collections::HashMap::new();
        let browser = crate::mcp_manager::McpBrowserState {
            tab: crate::mcp_manager::McpBrowserTab::Resources,
            content_revision: 0,
            hovered_action: None,
            remove_armed: None,
            resources: &empty_resources,
            prompts: &empty_prompts,
            remote: None,
        };
        let ctx = RenderCtx {
            window_id: crate::wm::WindowId(1),
            snapshots: &[],
            items: (&items).into(),
            item_revisions: &[crate::app::OutputRevision::default()],
            handle_index: &empty_indices,
            detached_task_details: &detached_task_details,
            task_handle_index: &empty_indices,
            workflow_run_to_panel: &empty_indices,
            task_snapshots_revision: 0,
            interaction_revision: 0,
            animation_frame: 0,
            expanded_tools: &empty_tools,
            activity_nodes: &[],
            mcp_servers: &[],
            expanded_mcp_servers: &empty_mcp,
            mcp_selected: 0,
            hovered_mcp_row: &None,
            mcp_browser: &browser,
            hovered_history_row: &None,
        };

        let joined = render(&mut panel, &ctx).join("\n");
        assert!(joined.contains("nested output is visible"), "{joined}");
        assert!(joined.contains("cargo test --workspace"), "{joined}");
    }

    #[test]
    fn projection_matches_direct_top_middle_and_tail_slices() {
        let command = "printf 'first'\nprintf 'second'";
        let output = (0..40)
            .map(|index| format!("line {index:02} 你好 {}", "x".repeat(index % 7)))
            .collect::<Vec<_>>()
            .join("\n");
        let width = 30;
        let viewport = 7;
        let direct = bash_detail_lines(Some(command), &output, width);
        let max_scroll = direct.len().saturating_sub(viewport);
        let mut projection = BashPanelProjection::default();

        for requested in [0, max_scroll / 2, max_scroll] {
            let mut scroll = requested as u32;
            let projected =
                projection.visible_lines(Some(command), &output, 1, width, viewport, &mut scroll);
            assert_eq!(scroll as usize, requested);
            assert_eq!(projected, direct[requested..requested + viewport]);
        }
    }

    #[test]
    fn unchanged_projection_does_not_reindex_or_rematerialize_source() {
        let output = (0..100)
            .map(|index| format!("line {index}\n"))
            .collect::<String>();
        let mut projection = BashPanelProjection::default();
        let mut scroll = 20;
        let first = projection.visible_lines(None, &output, 1, 40, 8, &mut scroll);
        let indexed = projection.indexed_source_bytes;
        let materialized = projection.materialized_output_rows;
        let second = projection.visible_lines(None, &output, 1, 40, 8, &mut scroll);

        assert_eq!(second, first);
        assert_eq!(projection.indexed_source_bytes, indexed);
        assert_eq!(projection.materialized_output_rows, materialized);
    }

    #[test]
    fn line_appends_and_scroll_materialize_only_new_and_visible_rows() {
        let mut output = "first\n".to_string();
        let mut projection = BashPanelProjection::default();
        let mut scroll = 0;
        projection.visible_lines(None, &output, 4, 40, 6, &mut scroll);
        let indexed = projection.indexed_source_bytes;
        let materialized = projection.materialized_output_rows;

        output.push_str("second\nthird\n");
        scroll = u32::MAX;
        projection.visible_lines(None, &output, 4, 40, 6, &mut scroll);

        assert_eq!(
            projection.indexed_source_bytes.saturating_sub(indexed),
            "second\nthird\n".len()
        );
        assert!(
            projection
                .materialized_output_rows
                .saturating_sub(materialized)
                <= 6
        );
    }
}
