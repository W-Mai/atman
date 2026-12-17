use atman_runtime::ContextSnapshot;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;

pub const GOAL_MAX_LINES: usize = 5;
const GOAL_CONTROL_ROWS: u16 = 11;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarPopupKind {
    Plan(usize),
    Todo(usize),
}

pub struct WorkspaceSummary<'a> {
    pub request: Option<&'a atman_runtime::flow_store::workspace::WorkspaceRequest>,
    pub remote: Option<&'a atman_proto::overview::OverviewWorkspace>,
    pub hovered: bool,
    pub auxiliary_page: bool,
}

pub struct SidebarInputs<'a> {
    pub remote_mcp_counts: Option<(usize, usize)>,
    pub remote_planning: Option<&'a atman_proto::overview::OverviewPlanning>,
    pub neighbor_height: u16,
    pub workspace: Option<WorkspaceSummary<'a>>,
    pub goal: Option<&'a str>,
    pub goal_status: Option<&'a crate::agent_presentation::GoalPresentation>,
    pub context: &'a ContextSnapshot,
    pub attach_count: usize,
    pub session_id: &'a str,
    pub session_dir: &'a str,
    pub project_root: Option<&'a str>,
    pub app_version: &'a str,
    pub latest_release: Option<&'a str>,
    pub streaming: bool,
    pub todos: &'a [atman_runtime::memory::todo::Todo],
    pub plans: &'a [atman_runtime::memory::plan::Plan],
    pub goal_scroll: u16,
    pub plans_scroll: u16,
    pub todos_scroll: u16,
    pub goal_collapsed: bool,
    pub plan_collapsed: bool,
    pub todo_collapsed: bool,
    pub context_collapsed: bool,
    pub meta_collapsed: bool,
    pub mcp_collapsed: bool,
    pub sidebar_collapsed: bool,
    pub upper_collapsed: bool,
    pub lower_collapsed: bool,
    pub animation_frame: u32,
    pub hovered_row: Option<&'a str>,
    pub hovered_hamburger: bool,
    pub hovered_lower: bool,
    pub hovered_more: bool,
    pub on_goal_scroll: &'a dyn Fn(u16),
    pub on_plans_scroll: &'a dyn Fn(u16),
    pub on_todos_scroll: &'a dyn Fn(u16),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SidebarMode {
    #[default]
    Open,
    Closed,
}

impl SidebarMode {
    pub fn parse_command(argument: &str) -> Result<Option<Self>, String> {
        match argument.trim() {
            "" | "toggle" => Ok(None),
            "on" | "open" => Ok(Some(Self::Open)),
            "off" | "close" | "closed" => Ok(Some(Self::Closed)),
            value => Err(format!("unknown sidebar argument `{value}`; use on | off")),
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::Open => Self::Closed,
            Self::Closed => Self::Open,
        }
    }

    // The old `resolve(wide_enough)` API let width auto-hide the sidebar;
    // now the mode is the single source of truth and the layout code
    // separately guards against tiny terminals.
    pub fn resolve(self, _wide_enough: bool) -> bool {
        matches!(self, Self::Open)
    }
}

pub struct SidebarRenderResult {
    pub shadow_panels: [Rect; 3],
    pub neighbor_rect: Option<Rect>,
    pub workspace_rect: Option<Rect>,
    pub goal_rect: Option<Rect>,
    pub plan_rect: Option<Rect>,
    pub todo_rect: Option<Rect>,
    pub goal_hdr_rect: Option<Rect>,
    pub plan_hdr_rect: Option<Rect>,
    pub todo_hdr_rect: Option<Rect>,
    pub ctx_hdr_rect: Option<Rect>,
    pub meta_hdr_rect: Option<Rect>,
    pub mcp_hdr_rect: Option<Rect>,
    pub collapse_btn_rect: Option<Rect>,
    pub expand_btn_rect: Option<Rect>,
    pub upper_title_rect: Option<Rect>,
    pub lower_title_rect: Option<Rect>,
    pub mcp_more_rect: Option<Rect>,
    pub strip_rects: std::collections::HashMap<String, Rect>,
    pub selection: crate::sidebar_selection::SidebarSelectionProjection,
}

impl SidebarRenderResult {
    pub(crate) fn empty() -> Self {
        Self {
            shadow_panels: Default::default(),
            neighbor_rect: None,
            workspace_rect: None,
            goal_rect: None,
            plan_rect: None,
            todo_rect: None,
            goal_hdr_rect: None,
            plan_hdr_rect: None,
            todo_hdr_rect: None,
            ctx_hdr_rect: None,
            meta_hdr_rect: None,
            mcp_hdr_rect: None,
            collapse_btn_rect: None,
            expand_btn_rect: None,
            upper_title_rect: None,
            lower_title_rect: None,
            mcp_more_rect: None,
            strip_rects: std::collections::HashMap::new(),
            selection: crate::sidebar_selection::SidebarSelectionProjection::default(),
        }
    }
}

pub fn render(
    f: &mut ratatui::Frame,
    area: Rect,
    inputs: SidebarInputs<'_>,
) -> SidebarRenderResult {
    let t = crate::theme::theme();

    // When entire sidebar is collapsed (user toggle or narrow terminal lock),
    // force both panels into collapsed stripe mode — uses the same two-panel
    // layout with centered ≡, not the old single-strip.
    let upper_collapsed = inputs.upper_collapsed || inputs.sidebar_collapsed;
    let lower_collapsed = inputs.lower_collapsed || inputs.sidebar_collapsed;

    // Don't blanket-clear the entire sidebar area — only clear where panels
    // actually render. This avoids black gaps next to collapsed stripes.
    let panel_bg = t.modal_bg.into();
    let content_bg_hover: ratatui::style::Color = t.modal_bg.lerp(t.work_hover_bg, 0.3);

    let gap: u16 = 1;

    // ── Dynamic height calculation ──

    // Calculate collapsed strip heights based on content
    let upper_strip_h: u16 = {
        let plan = inputs.plans.iter().max_by_key(|p| p.updated_at);
        let p_steps = plan.map(|p| p.steps.len() as u16).unwrap_or(0);
        let has_plan = plan.is_some();
        let has_todos = !inputs.todos.is_empty();
        let t_items = inputs.todos.len() as u16;
        let dots = (if has_plan { 1 } else { 0 })
            + p_steps
            + (if has_plan && has_todos { 1 } else { 0 })
            + (if has_todos { 1 } else { 0 })
            + t_items;
        2 + dots + 1 // top pad + title + dots + bottom pad
    };
    let lower_strip_h: u16 = {
        let mcp_count = inputs.context.mcp_servers.len() as u16;
        let dots = 1 + (if mcp_count > 0 { 1 } else { 0 }) + mcp_count;
        2 + dots + 1 // top pad + title + dots + bottom pad
    };

    // Calculate content needs
    let goal_lines = if inputs.goal_collapsed {
        2
    } else {
        GOAL_MAX_LINES as u16
            + 4
            + inputs
                .goal_status
                .map_or(0, |goal| if goal.action_label.is_empty() { 2 } else { 5 })
    };
    let plan_steps = inputs
        .plans
        .iter()
        .max_by_key(|p| p.updated_at)
        .map(|p| p.steps.len() as u16)
        .unwrap_or(0);
    let plan_lines = if inputs.plan_collapsed {
        0
    } else {
        2 + plan_steps
    };
    let todo_count = inputs.todos.len() as u16;
    let todo_lines = if inputs.todo_collapsed {
        0
    } else {
        2 + todo_count * 2
    };
    // upper content = sections + 2 gaps + 4 padding (top+title+blockpad+contentpad) + 1 bottom
    let upper_need: u16 = 4 + 1 + goal_lines + 1 + plan_lines + 1 + todo_lines + 1;

    let ctx_lines = if inputs.context_collapsed { 0 } else { 7 };
    let mcp_count = inputs.context.mcp_servers.len() as u16;
    let mcp_lines = if inputs.mcp_collapsed {
        0
    } else {
        1 + mcp_count + 1 // header + servers + more row
    };
    let lower_need: u16 = 4 + 1 + ctx_lines + 1 + mcp_lines + 1;

    // Meta only visible when both panels expanded
    let meta_height: u16 = if !upper_collapsed && !lower_collapsed {
        if inputs.workspace.is_some() { 8 } else { 4 }
    } else {
        0
    };
    let neighbor_height = inputs.neighbor_height.min(area.height.saturating_sub(8));
    let available = area
        .height
        .saturating_sub(meta_height + gap * 2 + neighbor_height + u16::from(neighbor_height > 0));
    let strip_w = crate::layout::SIDEBAR_STRIP_WIDTH;

    // Height allocation:
    // - Both expanded: lower takes content height, upper takes remaining
    // - Any collapsed: each panel takes its own content height (no "remaining")
    //   but clamped to available space so it doesn't push other panel off screen
    let (upper_expanded_h, lower_expanded_h) = if !upper_collapsed && !lower_collapsed {
        // Preserve one selectable objective row and the complete action before
        // allocating the remaining height to context.
        let upper_min = if inputs.goal_status.is_some() && !inputs.goal_collapsed {
            4 + GOAL_CONTROL_ROWS + 1
        } else {
            12
        };
        let lower_h = lower_need.min(available.saturating_sub(available.min(upper_min) + gap));
        let upper_h = available.saturating_sub(lower_h + gap).max(4);
        (upper_h, lower_h)
    } else if !upper_collapsed {
        // Only upper expanded — clamp to available minus collapsed stripe
        let max_h = available.saturating_sub(lower_strip_h + gap);
        (upper_need.min(max_h).max(4), 0)
    } else if !lower_collapsed {
        // Only lower expanded — clamp to available minus collapsed stripe
        let max_h = available.saturating_sub(upper_strip_h + gap);
        (0, lower_need.min(max_h).max(4))
    } else {
        (0, 0)
    };

    // Keep section positions stable when either section collapses.
    let layout = [
        (
            true,
            upper_collapsed,
            if upper_collapsed {
                upper_strip_h
            } else {
                upper_expanded_h
            },
        ),
        (
            false,
            lower_collapsed,
            if lower_collapsed {
                lower_strip_h
            } else {
                lower_expanded_h
            },
        ),
    ];

    // Compute rects for each layout item
    let mut y = area.y;
    let mut upper_area: Option<Rect> = None;
    let mut lower_area: Option<Rect> = None;
    let mut neighbor_area = None;
    for &(is_upper, is_collapsed, h) in &layout {
        let (r_x, r_w) = if is_collapsed {
            // Narrow stripe, right-aligned
            let x = area.x + area.width.saturating_sub(strip_w);
            (x, strip_w)
        } else {
            // Full width
            (area.x, area.width)
        };
        let r = Rect {
            x: r_x,
            y,
            width: r_w,
            height: h,
        }
        .intersection(area);
        if is_upper {
            upper_area = Some(r);
        } else {
            lower_area = Some(r);
        }
        y += h + gap;
        if is_upper && neighbor_height > 0 {
            neighbor_area =
                Some(Rect::new(area.x, y, area.width, neighbor_height).intersection(area));
            y += neighbor_height + gap;
        }
    }

    let meta_area = Rect {
        x: area.x,
        y: y + gap,
        width: area.width,
        height: meta_height,
    }
    .intersection(area);
    let mut result = SidebarRenderResult::empty();
    result.neighbor_rect = neighbor_area;

    // ── Upper panel ──
    if let Some(upper_area) = upper_area {
        crate::sanitize_widget_edges(f, upper_area);
        f.render_widget(ratatui::widgets::Clear, upper_area);
        if upper_collapsed {
            render_collapsed_strip(
                f,
                upper_area,
                panel_bg,
                &t,
                &inputs,
                true,
                inputs.hovered_hamburger,
            );
            result.upper_title_rect = Some(Rect {
                x: upper_area.x,
                y: upper_area.y + 1,
                width: upper_area.width,
                height: 1,
            });
        } else {
            render_panel_frame(
                f,
                upper_area,
                panel_bg,
                "Goal / Plan / Todos",
                &t,
                inputs.hovered_hamburger,
            );
            result.upper_title_rect = Some(Rect {
                x: upper_area.x,
                y: upper_area.y + 1,
                width: upper_area.width,
                height: 1,
            });
            result.collapse_btn_rect = Some(Rect {
                x: upper_area.x,
                y: upper_area.y + 1,
                width: upper_area.width,
                height: 1,
            });
            if upper_area.height > 4 {
                let inner = Rect {
                    x: upper_area.x + 2,
                    y: upper_area.y + 3,
                    width: upper_area.width.saturating_sub(4),
                    height: upper_area.height.saturating_sub(4),
                };
                if inner.height > 0 && inner.width > 0 {
                    result = render_upper_content(
                        f,
                        inner,
                        panel_bg,
                        content_bg_hover,
                        inner.width as usize,
                        &inputs,
                        &t,
                        result,
                    );
                }
            }
        }
    }

    // ── Lower panel ──
    if let Some(lower_area) = lower_area {
        crate::sanitize_widget_edges(f, lower_area);
        f.render_widget(ratatui::widgets::Clear, lower_area);
        if lower_collapsed {
            render_collapsed_strip(
                f,
                lower_area,
                panel_bg,
                &t,
                &inputs,
                false,
                inputs.hovered_lower,
            );
            result.lower_title_rect = Some(Rect {
                x: lower_area.x,
                y: lower_area.y + 1,
                width: lower_area.width,
                height: 1,
            });
        } else {
            render_panel_frame(
                f,
                lower_area,
                panel_bg,
                "Context / MCP",
                &t,
                inputs.hovered_lower,
            );
            result.lower_title_rect = Some(Rect {
                x: lower_area.x,
                y: lower_area.y + 1,
                width: lower_area.width,
                height: 1,
            });
            if lower_area.height > 4 {
                let inner = Rect {
                    x: lower_area.x + 2,
                    y: lower_area.y + 3,
                    width: lower_area.width.saturating_sub(4),
                    height: lower_area.height.saturating_sub(4),
                };
                if inner.height > 0 && inner.width > 0 {
                    result = render_lower_content(
                        f,
                        inner,
                        panel_bg,
                        content_bg_hover,
                        inner.width as usize,
                        &inputs,
                        &t,
                        result,
                    );
                }
            }
        }
    }

    result.shadow_panels = [upper_area, neighbor_area, lower_area].map(Option::unwrap_or_default);

    // ── Meta (only when both panels expanded) ──
    if !upper_collapsed && !lower_collapsed {
        if let Some(workspace) = &inputs.workspace {
            result.workspace_rect = render_workspace_summary(f, meta_area, workspace, &inputs, &t);
        } else {
            render_meta_plain(
                f,
                meta_area,
                inputs.project_root,
                inputs.app_version,
                inputs.latest_release,
                &t,
            );
        }
    }

    let clip = |slot: &mut Option<Rect>, bounds: Option<Rect>| {
        *slot = slot
            .and_then(|rect| bounds.map(|bounds| rect.intersection(bounds)))
            .filter(|rect| !rect.is_empty());
    };
    for slot in [
        &mut result.goal_rect,
        &mut result.plan_rect,
        &mut result.todo_rect,
        &mut result.goal_hdr_rect,
        &mut result.plan_hdr_rect,
        &mut result.todo_hdr_rect,
        &mut result.collapse_btn_rect,
        &mut result.expand_btn_rect,
        &mut result.upper_title_rect,
    ] {
        clip(slot, upper_area);
    }
    for slot in [
        &mut result.ctx_hdr_rect,
        &mut result.meta_hdr_rect,
        &mut result.mcp_hdr_rect,
        &mut result.lower_title_rect,
        &mut result.mcp_more_rect,
    ] {
        clip(slot, lower_area);
    }
    for surface in &mut result.selection.surfaces {
        let bounds = match surface.section {
            crate::sidebar_selection::SidebarSection::Context
            | crate::sidebar_selection::SidebarSection::Mcp => lower_area,
            _ => upper_area,
        };
        surface.atoms.retain(|atom| {
            bounds.is_some_and(|bounds| atom.rect.intersection(bounds) == atom.rect)
        });
    }
    result.strip_rects.retain(|_, rect| {
        [upper_area, lower_area]
            .into_iter()
            .flatten()
            .any(|area| rect.intersection(area) == *rect)
    });
    result
}

/// Render a collapsed panel as a thin vertical strip with centered ≡
/// and status dots (same logic as original sidebar strip mode).
fn render_collapsed_strip(
    f: &mut ratatui::Frame,
    area: Rect,
    panel_bg: ratatui::style::Color,
    t: &crate::theme::Theme,
    inputs: &SidebarInputs<'_>,
    is_upper: bool,
    hovered: bool,
) {
    let fg = if hovered {
        t.heading.lerp(ratatui::style::Color::White, 0.3)
    } else {
        t.heading.into()
    };
    let accent = Style::default().fg(t.accent.into());
    let tinted = Style::default().fg(t.tinted_fg.into());
    let success = Style::default().fg(t.success.into());

    // top padding row
    f.render_widget(
        ratatui::widgets::Block::default().style(Style::default().bg(panel_bg)),
        Rect {
            x: area.x,
            y: area.y,
            width: area.width,
            height: 1,
        },
    );
    // title row with centered ≡
    let glyph = "≡";
    let glyph_w = crate::width::width(glyph) as u16;
    let left_pad = area.width.saturating_sub(glyph_w) / 2;
    f.render_widget(
        ratatui::widgets::Block::default().style(Style::default().bg(panel_bg)),
        Rect {
            x: area.x,
            y: area.y + 1,
            width: area.width,
            height: area.height.saturating_sub(1),
        },
    );
    f.render_widget(
        ratatui::widgets::Paragraph::new(Line::from(vec![
            Span::styled(" ".repeat(left_pad as usize), Style::default().bg(panel_bg)),
            Span::styled(glyph, Style::default().fg(fg).add_modifier(Modifier::BOLD)),
            Span::styled(
                " ".repeat(area.width.saturating_sub(left_pad + glyph_w) as usize),
                Style::default().bg(panel_bg),
            ),
        ])),
        Rect {
            x: area.x,
            y: area.y + 1,
            width: area.width,
            height: 1,
        },
    );

    // ── Status dots ──
    let dot_start_y = area.y + 2;
    let dot_area = Rect {
        x: area.x,
        y: dot_start_y,
        width: area.width,
        height: area.height.saturating_sub(3), // top pad + title + bottom pad
    };
    if dot_area.height == 0 {
        // Still render bottom padding
        return;
    }

    if is_upper {
        let plan = inputs.plans.iter().max_by_key(|p| p.updated_at);
        let has_plan = plan.is_some();
        let has_todos = !inputs.todos.is_empty();
        let p_head: u16 = if has_plan { 1 } else { 0 };
        let p_steps: u16 = plan.map(|p| p.steps.len() as u16).unwrap_or(0);
        let p_gap: u16 = if has_plan && has_todos { 1 } else { 0 };
        let t_head: u16 = if has_todos { 1 } else { 0 };
        let t_items: u16 = inputs.todos.len() as u16;
        let needed = p_head + p_steps + p_gap + t_head + t_items;
        if needed == 0 {
            return;
        }

        let sections = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(p_head),
                Constraint::Length(p_steps),
                Constraint::Length(p_gap),
                Constraint::Length(t_head),
                Constraint::Length(t_items),
            ])
            .split(dot_area);

        let mut si = 0;
        if has_plan {
            f.render_widget(
                ratatui::widgets::Paragraph::new(Line::from(Span::styled("P", accent)))
                    .alignment(Alignment::Center),
                sections[si],
            );
        }
        si += 1;
        if has_plan {
            if let Some(p) = plan {
                for (r, step) in p.steps.iter().enumerate() {
                    let row_rect = Rect {
                        y: sections[si].y + r as u16,
                        height: 1,
                        ..sections[si]
                    };
                    let (sym, style) = if step.done {
                        ("✓", success)
                    } else {
                        ("○", tinted)
                    };
                    f.render_widget(
                        ratatui::widgets::Paragraph::new(Line::from(Span::styled(sym, style)))
                            .alignment(Alignment::Center),
                        row_rect,
                    );
                }
            }
        }
        si += 1;
        si += 1; // p_gap
        if has_todos {
            f.render_widget(
                ratatui::widgets::Paragraph::new(Line::from(Span::styled("T", accent)))
                    .alignment(Alignment::Center),
                sections[si],
            );
        }
        si += 1;
        if has_todos {
            let sec = sections[si];
            for (r, todo) in inputs.todos.iter().enumerate() {
                use atman_runtime::memory::todo::TodoStatus;
                let row_rect = Rect {
                    y: sec.y + r as u16,
                    height: 1,
                    ..sec
                };
                let (sym, style) = match todo.status {
                    TodoStatus::Done => ("✓", success),
                    TodoStatus::Cancelled => ("✕", Style::default().fg(t.subtle_fg.into())),
                    _ => ("○", tinted),
                };
                f.render_widget(
                    ratatui::widgets::Paragraph::new(Line::from(Span::styled(sym, style)))
                        .alignment(Alignment::Center),
                    row_rect,
                );
            }
        }
    } else {
        // Lower panel: context dot + MCP server status dots
        let ctx = &inputs.context;
        let ctx_dot_h: u16 = 1;
        let mcp_count = ctx.mcp_servers.len() as u16;
        let mcp_gap: u16 = if mcp_count > 0 { 1 } else { 0 };
        let needed = ctx_dot_h + mcp_gap + mcp_count;
        if needed == 0 {
            return;
        }

        let sections = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(ctx_dot_h),
                Constraint::Length(mcp_gap),
                Constraint::Length(mcp_count),
            ])
            .split(dot_area);

        let ctx_dot_span = if ctx.window_budget > 0 && ctx.window_tokens > ctx.window_budget {
            Span::styled("●", Style::default().fg(t.error.into()))
        } else if ctx.window_budget > 0 && ctx.window_tokens as f64 > ctx.window_budget as f64 * 0.8
        {
            Span::styled("●", Style::default().fg(t.warn.into()))
        } else {
            Span::styled("○", Style::default().fg(t.success.into()))
        };
        f.render_widget(
            ratatui::widgets::Paragraph::new(Line::from(ctx_dot_span)).alignment(Alignment::Center),
            sections[0],
        );

        if mcp_count > 0 {
            let sec = sections[2];
            for (r, s) in ctx.mcp_servers.iter().enumerate() {
                let row_rect = Rect {
                    y: sec.y + r as u16,
                    height: 1,
                    ..sec
                };
                let (g, color) = match &s.state {
                    atman_runtime::mcp::McpServerState::Connected { .. } => ("●", t.success),
                    atman_runtime::mcp::McpServerState::Connecting => ("◐", t.warn),
                    atman_runtime::mcp::McpServerState::Error { .. } => ("✗", t.error),
                    atman_runtime::mcp::McpServerState::Disabled => ("◌", t.subtle_fg),
                    atman_runtime::mcp::McpServerState::Disconnected { .. } => ("○", t.subtle_fg),
                    atman_runtime::mcp::McpServerState::Timeout { .. } => ("⏱", t.warn),
                    atman_runtime::mcp::McpServerState::Pending => ("·", t.subtle_fg),
                };
                f.render_widget(
                    ratatui::widgets::Paragraph::new(Line::from(Span::styled(
                        g,
                        Style::default().fg(color.into()),
                    )))
                    .alignment(Alignment::Center),
                    row_rect,
                );
            }
        }
    }
}

/// Render panel frame exactly like task_panel:
/// Row 0: modal_bg top padding
/// Row 1: modal_bg title row (≡ Title)
/// Row 2+: modal_bg (block inner, content drawn on top by caller)
fn render_panel_frame(
    f: &mut ratatui::Frame,
    area: Rect,
    panel_bg: ratatui::style::Color,
    title: &str,
    t: &crate::theme::Theme,
    hovered_hamburger: bool,
) {
    let hamburger_fg: ratatui::style::Color = if hovered_hamburger {
        t.heading.lerp(ratatui::style::Color::White, 0.3)
    } else {
        t.heading.into()
    };
    let title_fg: ratatui::style::Color = if hovered_hamburger {
        t.heading.lerp(ratatui::style::Color::White, 0.15)
    } else {
        t.heading.into()
    };
    // top padding row
    f.render_widget(
        ratatui::widgets::Block::default().style(Style::default().bg(panel_bg)),
        Rect {
            x: area.x,
            y: area.y,
            width: area.width,
            height: 1,
        },
    );
    // title block covers rest of area, with top padding for the title
    f.render_widget(
        ratatui::widgets::Block::default()
            .style(Style::default().bg(panel_bg))
            .title(Line::from(vec![
                Span::styled(
                    "  ≡",
                    Style::default()
                        .fg(hamburger_fg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(" "),
                Span::styled(
                    title,
                    Style::default().fg(title_fg).add_modifier(Modifier::BOLD),
                ),
            ]))
            .padding(ratatui::widgets::Padding {
                left: 0,
                right: 0,
                top: 1,
                bottom: 0,
            }),
        Rect {
            x: area.x,
            y: area.y + 1,
            width: area.width,
            height: area.height.saturating_sub(1),
        },
    );
}

#[allow(clippy::too_many_arguments)]
fn render_upper_content(
    f: &mut ratatui::Frame,
    area: Rect,
    content_bg: ratatui::style::Color,
    content_bg_hover: ratatui::style::Color,
    content_w: usize,
    inputs: &SidebarInputs<'_>,
    t: &crate::theme::Theme,
    mut result: SidebarRenderResult,
) -> SidebarRenderResult {
    let accent = Style::default()
        .fg(t.accent.into())
        .add_modifier(Modifier::BOLD);

    let mut lines: Vec<Line<'_>> = Vec::new();
    let goal_has_control = inputs
        .goal_status
        .is_some_and(|goal| !goal.action_label.is_empty());
    let goal_preview_rows = GOAL_MAX_LINES.min(area.height.saturating_sub(if goal_has_control {
        GOAL_CONTROL_ROWS
    } else {
        5
    }) as usize);

    // ── Goal section ──
    lines.push(Line::from(""));
    let goal_glyph = if inputs.goal_collapsed { "›" } else { "⌄" };
    let goal_hdr = format!("{goal_glyph} Goal");
    result.goal_hdr_rect = Some(Rect {
        x: area.x,
        y: area.y + lines.len() as u16,
        width: 2.min(area.width),
        height: 1,
    });
    let hint = "Open · :goal";
    let gap = content_w
        .saturating_sub(crate::width::width(&goal_hdr) + crate::width::width(hint) + 2)
        .max(1);
    lines.push(Line::from(vec![
        Span::styled(goal_hdr, accent),
        Span::raw(" ".repeat(gap)),
        Span::styled(hint, Style::default().fg(t.subtle_fg.into())),
    ]));
    lines.push(Line::from(""));

    if !inputs.goal_collapsed {
        let goal_text = inputs.goal.unwrap_or("No goal yet — click to set.");
        let goal_w = content_w.saturating_sub(4); // "  " indent
        let wrapped = crate::width::word_wrap(goal_text, goal_w);
        for l in wrapped.iter().take(goal_preview_rows) {
            lines.push(Line::from(Span::styled(
                format!("  {l}"),
                Style::default().fg(t.tinted_fg.into()),
            )));
        }
        if wrapped.len() > goal_preview_rows {
            lines.push(Line::from(Span::styled(
                "  …",
                Style::default().fg(t.subtle_fg.into()),
            )));
        }
        if let Some(presentation) = inputs.goal_status {
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                format!("  {}", presentation.status),
                Style::default().fg(t.subtle_fg.into()),
            )));
            if goal_has_control {
                lines.push(Line::from(""));
                let action = Rect::new(
                    area.x + 1,
                    area.y + lines.len() as u16,
                    area.width.saturating_sub(2),
                    3,
                );
                if action.bottom() <= area.bottom() {
                    result.strip_rects.insert("goal-control".into(), action);
                }
                lines.extend([Line::from(""), Line::from(""), Line::from("")]);
            }
        }
    }
    lines.push(Line::from(""));
    result.goal_rect =
        Some(Rect::new(area.x, area.y, area.width, lines.len() as u16).intersection(area));
    let goal_bg = if matches!(inputs.hovered_row, Some("goal-card" | "goal-control")) {
        content_bg_hover
    } else {
        content_bg
    };
    for line in &mut lines {
        line.style = line.style.bg(goal_bg);
    }
    lines.push(Line::from(""));

    // ── Plan section ──
    let plan_glyph = if inputs.plan_collapsed { "›" } else { "⌄" };
    let plan_hdr = {
        let latest = inputs.plans.iter().max_by_key(|p| p.updated_at);
        match latest {
            Some(p) => {
                let (done, total) = inputs
                    .remote_planning
                    .and_then(|source| source.plan.as_ref())
                    .map_or_else(|| p.progress(), |plan| (plan.done, plan.total));
                format!("{plan_glyph} Plan ({done}/{total})")
            }
            None => format!("{plan_glyph} Plan"),
        }
    };
    result.plan_hdr_rect = Some(Rect {
        x: area.x,
        y: area.y + lines.len() as u16,
        width: area.width,
        height: 1,
    });
    lines.push(Line::from(Span::styled(plan_hdr, accent)));

    if !inputs.plan_collapsed {
        let latest = inputs.plans.iter().max_by_key(|p| p.updated_at);
        match latest {
            None => {
                lines.push(Line::from(Span::styled(
                    "  (no active plan)",
                    Style::default().fg(t.subtle_fg.into()),
                )));
            }
            Some(p) => {
                let title_max = content_w.saturating_sub(2);
                lines.push(Line::from(Span::styled(
                    crate::width::truncate(&p.title, title_max),
                    Style::default()
                        .fg(t.tinted_fg.into())
                        .add_modifier(Modifier::BOLD),
                )));
                let total = p.steps.len();
                let step_max = content_w.saturating_sub(8);

                // Build all plan body lines into a temp vector
                let mut plan_body: Vec<(usize, Line<'_>)> = Vec::new();
                for (i, step) in p.steps.iter().enumerate() {
                    let row_key = format!("plan:{i}");
                    let is_hovered = inputs.hovered_row == Some(row_key.as_str());
                    let (glyph, glyph_style, text_style) = if step.done {
                        (
                            "✓",
                            Style::default().fg(t.success.into()),
                            Style::default().fg(t.meta_fg.into()),
                        )
                    } else {
                        (
                            "○",
                            Style::default().fg(t.subtle_fg.into()),
                            Style::default().fg(t.tinted_fg.into()),
                        )
                    };
                    let indent = if total <= 1 { " " } else { "│" };
                    let display = crate::width::truncate(&step.text, step_max);
                    let bg = if is_hovered {
                        content_bg_hover
                    } else {
                        content_bg
                    };
                    plan_body.push((
                        i,
                        Line::from(vec![
                            Span::styled(
                                format!(" {indent} "),
                                Style::default().fg(t.subtle_fg.into()).bg(bg),
                            ),
                            Span::styled(format!("{glyph} "), glyph_style.bg(bg)),
                            Span::styled(
                                format!("{:>2}. ", i + 1),
                                Style::default().fg(t.meta_fg.into()).bg(bg),
                            ),
                            Span::styled(display, text_style.bg(bg)),
                        ]),
                    ));
                }

                // Calculate visible height: remaining space minus todo minimum (header + 1 item)
                let lines_so_far = lines.len() as u16;
                let todo_min = if inputs.todo_collapsed { 1 } else { 2 };
                let avail = area
                    .height
                    .saturating_sub(lines_so_far + 1 + todo_min)
                    .max(1) as usize;
                let body_len = plan_body.len();
                let scroll = (inputs.plans_scroll as usize).min(body_len.saturating_sub(avail));
                let visible_count = body_len.min(avail);
                let can_scroll_up = scroll > 0;
                let can_scroll_down = scroll + visible_count < body_len;

                for (vi, (step_idx, mut line)) in plan_body
                    .into_iter()
                    .skip(scroll)
                    .take(visible_count)
                    .enumerate()
                {
                    let row_key = format!("plan:{step_idx}");
                    let row_y = area.y + lines.len() as u16;
                    result.strip_rects.insert(
                        row_key,
                        Rect {
                            x: area.x,
                            y: row_y,
                            width: area.width,
                            height: 1,
                        },
                    );
                    // Fade first visible if can scroll up, last visible if can scroll down
                    if (vi == 0 && can_scroll_up) || (vi == visible_count - 1 && can_scroll_down) {
                        line.spans
                            .iter_mut()
                            .for_each(|s| s.style = s.style.add_modifier(Modifier::DIM));
                    }
                    lines.push(line);
                }
            }
        }
        result.plan_rect = Some(Rect {
            x: area.x,
            y: area.y,
            width: area.width,
            height: lines.len() as u16,
        });
    } else {
        result.plan_rect = None;
    }

    lines.push(Line::from(""));

    // ── Todo section ──
    let todo_glyph = if inputs.todo_collapsed { "›" } else { "⌄" };
    let todo_hdr = {
        use atman_runtime::memory::todo::TodoStatus;
        let done = inputs
            .todos
            .iter()
            .filter(|tt| matches!(tt.status, TodoStatus::Done))
            .count();
        let (done, total) = inputs
            .remote_planning
            .map_or((done, inputs.todos.len()), |source| {
                let counts = &source.todo_counts;
                (
                    counts.done,
                    counts.done + counts.cancelled + counts.in_progress + counts.pending,
                )
            });
        format!("{todo_glyph} Todos ({done}/{total})")
    };
    result.todo_hdr_rect = Some(Rect {
        x: area.x,
        y: area.y + lines.len() as u16,
        width: area.width,
        height: 1,
    });
    lines.push(Line::from(Span::styled(todo_hdr, accent)));

    if !inputs.todo_collapsed {
        if inputs.todos.is_empty() {
            lines.push(Line::from(Span::styled(
                "  (no todos)",
                Style::default().fg(t.subtle_fg.into()),
            )));
        } else {
            let todo_max = content_w.saturating_sub(4);

            // Build all todo body lines into a temp vector
            let mut todo_body: Vec<(usize, Line<'_>)> = Vec::new();
            for (i, todo) in inputs.todos.iter().enumerate() {
                use atman_runtime::memory::todo::TodoStatus;
                let (glyph, glyph_style) = match todo.status {
                    TodoStatus::Pending => ("○", Style::default().fg(t.subtle_fg.into())),
                    TodoStatus::InProgress => (
                        "⚡",
                        Style::default()
                            .fg(t.warn.into())
                            .add_modifier(Modifier::BOLD),
                    ),
                    TodoStatus::Done => ("✓", Style::default().fg(t.success.into())),
                    TodoStatus::Cancelled => (
                        "✗",
                        Style::default()
                            .fg(t.subtle_fg.into())
                            .add_modifier(Modifier::CROSSED_OUT),
                    ),
                };
                let display = crate::width::truncate(&todo.why, todo_max);
                let is_hovered = inputs.hovered_row == Some(format!("todo:{i}").as_str());
                let bg = if is_hovered {
                    content_bg_hover
                } else {
                    content_bg
                };
                todo_body.push((
                    i,
                    Line::from(vec![
                        Span::styled(format!("  {glyph} "), glyph_style.bg(bg)),
                        Span::styled(display, Style::default().fg(t.tinted_fg.into()).bg(bg)),
                    ]),
                ));
            }

            // Calculate visible height: remaining space
            let lines_so_far = lines.len() as u16;
            let avail = area.height.saturating_sub(lines_so_far).max(1) as usize;
            let body_len = todo_body.len();
            let scroll = (inputs.todos_scroll as usize).min(body_len.saturating_sub(avail));
            let visible_count = body_len.min(avail);
            let can_scroll_up = scroll > 0;
            let can_scroll_down = scroll + visible_count < body_len;

            for (vi, (todo_i, mut line)) in todo_body
                .into_iter()
                .skip(scroll)
                .take(visible_count)
                .enumerate()
            {
                let row_key = format!("todo:{todo_i}");
                let row_y = area.y + lines.len() as u16;
                result.strip_rects.insert(
                    row_key,
                    Rect {
                        x: area.x,
                        y: row_y,
                        width: area.width,
                        height: 1,
                    },
                );
                if (vi == 0 && can_scroll_up) || (vi == visible_count - 1 && can_scroll_down) {
                    line.spans
                        .iter_mut()
                        .for_each(|s| s.style = s.style.add_modifier(Modifier::DIM));
                }
                lines.push(line);
            }
        }
        result.todo_rect = Some(Rect {
            x: area.x,
            y: area.y,
            width: area.width,
            height: lines.len() as u16,
        });
    } else {
        result.todo_rect = None;
    }

    // Build source-aware body projections from the same visible row geometry.
    if !inputs.goal_collapsed {
        let goal = inputs.goal.unwrap_or("No goal yet — click to set.");
        let wrapped = crate::width::word_wrap(goal, content_w.saturating_sub(4));
        let mut atoms = Vec::new();
        let mut source_start = 0;
        for (index, line) in wrapped.iter().take(goal_preview_rows).enumerate() {
            let row = area.y.saturating_add(3 + index as u16);
            if row >= area.bottom() {
                break;
            }
            let rect = Rect {
                x: area.x,
                y: row,
                width: area.width,
                height: 1,
            };
            atoms.extend(crate::sidebar_selection::row_atoms(
                rect,
                area.x.saturating_add(2),
                line,
                source_start,
            ));
            source_start = source_start.saturating_add(
                crate::width::grapheme_indices(line)
                    .count()
                    .saturating_add(1),
            );
        }
        result
            .selection
            .surfaces
            .push(crate::sidebar_selection::SidebarSurface::goal(
                wrapped
                    .iter()
                    .take(goal_preview_rows)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n"),
                atoms,
            ));
    }
    if !inputs.plan_collapsed
        && let Some(plan) = inputs.plans.iter().max_by_key(|p| p.updated_at)
    {
        let mut atoms = Vec::new();
        for (index, step) in plan.steps.iter().enumerate() {
            let Some(rect) = result.strip_rects.get(&format!("plan:{index}")) else {
                continue;
            };
            atoms.extend(crate::sidebar_selection::row_atoms(
                *rect,
                rect.x.saturating_add(8),
                &crate::width::truncate(&step.text, content_w.saturating_sub(8)),
                6 + plan.steps[..index]
                    .iter()
                    .map(|previous| 7 + previous.text.graphemes(true).count())
                    .sum::<usize>(),
            ));
        }
        result
            .selection
            .surfaces
            .push(crate::sidebar_selection::SidebarSurface::plan(
                plan.steps
                    .iter()
                    .map(|step| (step.done, step.text.as_str())),
                atoms,
            ));
    }
    if !inputs.todo_collapsed {
        let mut atoms = Vec::new();
        for (index, todo) in inputs.todos.iter().enumerate() {
            let Some(rect) = result.strip_rects.get(&format!("todo:{index}")) else {
                continue;
            };
            atoms.extend(crate::sidebar_selection::row_atoms(
                *rect,
                rect.x.saturating_add(4),
                &crate::width::truncate(&todo.why, content_w.saturating_sub(4)),
                6 + inputs.todos[..index]
                    .iter()
                    .map(|previous| 7 + previous.why.graphemes(true).count())
                    .sum::<usize>(),
            ));
        }
        result
            .selection
            .surfaces
            .push(crate::sidebar_selection::SidebarSurface::todo(
                inputs.todos.iter().map(|todo| {
                    (
                        matches!(todo.status, atman_runtime::memory::todo::TodoStatus::Done),
                        todo.why.as_str(),
                    )
                }),
                atoms,
            ));
    }

    // Render all lines, clipped to area
    if let Some(rect) = result.goal_rect {
        f.render_widget(
            ratatui::widgets::Block::default().style(Style::default().bg(goal_bg)),
            rect,
        );
    }
    let visible: Vec<Line<'_>> = lines.into_iter().take(area.height as usize).collect();
    f.render_widget(ratatui::widgets::Paragraph::new(visible), area);
    if let Some(rect) = result.strip_rects.get("goal-control")
        && let Some(presentation) = inputs.goal_status
    {
        crate::settings_form::render_action(
            f,
            *rect,
            &crate::settings_form::Action {
                label: presentation.action_label,
                shortcut: "Ctrl+Y",
                focused: false,
                hovered: inputs.hovered_row == Some("goal-control"),
                disabled: presentation.action.is_none(),
            },
            t,
        );
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn render_lower_content(
    f: &mut ratatui::Frame,
    area: Rect,
    content_bg: ratatui::style::Color,
    content_bg_hover: ratatui::style::Color,
    content_w: usize,
    inputs: &SidebarInputs<'_>,
    t: &crate::theme::Theme,
    mut result: SidebarRenderResult,
) -> SidebarRenderResult {
    let accent = Style::default()
        .fg(t.accent.into())
        .add_modifier(Modifier::BOLD);
    let mut lines: Vec<Line<'_>> = Vec::new();

    // ── Context section ──
    let ctx_glyph = if inputs.context_collapsed {
        "›"
    } else {
        "⌄"
    };
    let ctx_hdr = format!("{ctx_glyph} Context");
    result.ctx_hdr_rect = Some(Rect {
        x: area.x,
        y: area.y + lines.len() as u16,
        width: area.width,
        height: 1,
    });
    lines.push(Line::from(Span::styled(ctx_hdr, accent)));

    if !inputs.context_collapsed {
        let kv_w = content_w.saturating_sub(2);
        let context_rows = context_rows(
            inputs.context,
            inputs.attach_count,
            kv_w.saturating_sub(CONTEXT_VALUE_COL),
        );
        for row in &context_rows {
            lines.push(kv_line_bg(row, t, content_bg));
        }
        let atoms = context_atoms(&context_rows, area);
        let values: Vec<String> = context_rows.iter().map(ContextRow::value).collect();
        result
            .selection
            .surfaces
            .push(crate::sidebar_selection::SidebarSurface::context(
                context_rows
                    .iter()
                    .zip(&values)
                    .map(|(row, value)| (row.key, value.as_str())),
                atoms,
            ));
    }

    lines.push(Line::from(""));

    // ── MCP section ──
    let mcp_glyph = if inputs.mcp_collapsed { "›" } else { "⌄" };
    let (ok, total) = inputs.remote_mcp_counts.unwrap_or_else(|| {
        let (ok, total) = atman_runtime::mcp::mcp_counts(&inputs.context.mcp_servers);
        (ok.into(), total.into())
    });
    let mcp_hdr = format!("{mcp_glyph} MCP ({ok}/{total})");
    result.mcp_hdr_rect = Some(Rect {
        x: area.x,
        y: area.y + lines.len() as u16,
        width: area.width,
        height: 1,
    });
    lines.push(Line::from(Span::styled(mcp_hdr, accent)));

    if !inputs.mcp_collapsed {
        for s in &inputs.context.mcp_servers {
            let transport = match s.transport {
                atman_runtime::mcp::TransportKind::Stdio => "stdio",
                atman_runtime::mcp::TransportKind::Http => "http",
                atman_runtime::mcp::TransportKind::Sse => "sse",
            };
            let (glyph, color, detail) = match &s.state {
                atman_runtime::mcp::McpServerState::Disabled => ("◌", t.subtle_fg, String::new()),
                atman_runtime::mcp::McpServerState::Pending => ("○", t.subtle_fg, String::new()),
                atman_runtime::mcp::McpServerState::Connecting => {
                    ("◐", t.warn, "connecting".into())
                }
                atman_runtime::mcp::McpServerState::Connected { tool_count, .. } => {
                    let full = format!("{tool_count} tools");
                    let detail = if content_w >= 4 + 12 + 7 + crate::width::width(&full) {
                        full
                    } else {
                        format!("{tool_count}t")
                    };
                    ("●", t.success, detail)
                }
                atman_runtime::mcp::McpServerState::Error { message } => {
                    ("✗", t.error, crate::width::truncate(message, 16))
                }
                atman_runtime::mcp::McpServerState::Disconnected { message } => {
                    ("⏏", t.error, crate::width::truncate(message, 16))
                }
                atman_runtime::mcp::McpServerState::Timeout { message } => {
                    ("⏱", t.warn, crate::width::truncate(message, 16))
                }
            };
            let right_raw = if detail.is_empty() {
                format!(" {transport}")
            } else {
                format!(" {transport:<5} {detail}")
            };
            let right_max = content_w.saturating_sub(10);
            let right = crate::width::truncate(&right_raw, right_max);
            let name_max = content_w.saturating_sub(4 + crate::width::width(&right));
            lines.push(Line::from(vec![
                Span::styled(
                    format!("  {glyph} "),
                    Style::default().fg(color.into()).bg(content_bg),
                ),
                Span::styled(
                    crate::width::pad_right(&crate::width::truncate(&s.name, name_max), name_max),
                    Style::default().fg(t.tinted_fg.into()).bg(content_bg),
                ),
                Span::styled(
                    right,
                    Style::default().fg(t.subtle_fg.into()).bg(content_bg),
                ),
            ]));
        }
    }

    if !inputs.mcp_collapsed {
        let mut source_rows = Vec::new();
        let mut atoms = Vec::new();
        for (index, server) in inputs.context.mcp_servers.iter().enumerate() {
            let transport = match server.transport {
                atman_runtime::mcp::TransportKind::Stdio => "stdio",
                atman_runtime::mcp::TransportKind::Http => "http",
                atman_runtime::mcp::TransportKind::Sse => "sse",
            };
            let state = match &server.state {
                atman_runtime::mcp::McpServerState::Disabled => "disabled".to_string(),
                atman_runtime::mcp::McpServerState::Pending => "pending".to_string(),
                atman_runtime::mcp::McpServerState::Connecting => "connecting".to_string(),
                atman_runtime::mcp::McpServerState::Connected { tool_count, .. } => {
                    format!("{tool_count} tools")
                }
                atman_runtime::mcp::McpServerState::Error { message }
                | atman_runtime::mcp::McpServerState::Disconnected { message }
                | atman_runtime::mcp::McpServerState::Timeout { message } => message.clone(),
            };
            let source = format!("{} — {} — {}", server.name, transport, state);
            let source_start = source_rows
                .iter()
                .map(|item: &String| item.graphemes(true).count() + 1)
                .sum::<usize>();
            let row_y = result
                .mcp_hdr_rect
                .map_or(area.y, |rect| rect.y.saturating_add(1))
                .saturating_add(index as u16);
            let row_rect = Rect {
                x: area.x,
                y: row_y,
                width: area.width,
                height: 1,
            };
            atoms.extend(crate::sidebar_selection::row_atoms(
                row_rect,
                area.x.saturating_add(4),
                &server.name,
                source_start,
            ));
            source_rows.push(source);
        }
        result
            .selection
            .surfaces
            .push(crate::sidebar_selection::SidebarSurface {
                section: crate::sidebar_selection::SidebarSection::Mcp,
                source: source_rows.join("\n"),
                format: crate::sidebar_selection::SidebarCopyFormat::PlainText,
                atoms,
            });
    }

    // ── "More" row (··· centered) — opens MCP settings panel ──
    if !inputs.mcp_collapsed {
        let more_y = area.y + lines.len() as u16;
        let more_bg = if inputs.hovered_more {
            content_bg_hover
        } else {
            content_bg
        };
        let more_fg = if inputs.hovered_more {
            t.heading.lerp(ratatui::style::Color::White, 0.3)
        } else {
            t.subtle_fg.into()
        };
        let w = area.width as usize;
        let dots = "···";
        let dots_w = crate::width::width(dots);
        let left_pad = w.saturating_sub(dots_w) / 2;
        let right_pad = w.saturating_sub(left_pad + dots_w);
        lines.push(Line::from(vec![
            Span::styled(" ".repeat(left_pad), Style::default().bg(more_bg)),
            Span::styled(dots, Style::default().fg(more_fg).bg(more_bg)),
            Span::styled(" ".repeat(right_pad), Style::default().bg(more_bg)),
        ]));
        result.mcp_more_rect = Some(Rect {
            x: area.x,
            y: more_y,
            width: area.width,
            height: 1,
        });
    }

    let visible: Vec<Line<'_>> = lines.into_iter().take(area.height as usize).collect();
    f.render_widget(ratatui::widgets::Paragraph::new(visible), area);
    result
}

fn render_workspace_summary(
    f: &mut ratatui::Frame,
    area: Rect,
    workspace: &WorkspaceSummary<'_>,
    inputs: &SidebarInputs<'_>,
    t: &crate::theme::Theme,
) -> Option<Rect> {
    use atman_runtime::flow_store::workspace::WorkspaceSource;
    if area.height < 5 || area.width < 24 {
        return None;
    }
    let rect = Rect::new(area.x, area.y, area.width, 5);
    let bg = if workspace.hovered {
        t.work_bg.lerp(t.work_hover_bg, 0.5)
    } else {
        t.work_bg.into_inner()
    };
    let (path, source) = match (workspace.request, workspace.remote) {
        (Some(request), _) => (
            request.binding.path.display().to_string(),
            match &request.source {
                WorkspaceSource::Allocate { .. } => "Recorded · allocated".to_owned(),
                WorkspaceSource::Share { sponsor } => {
                    format!("Shared from {}", &sponsor.instance_id.to_string()[28..])
                }
            },
        ),
        (None, Some(remote)) => (
            remote.path.text.clone(),
            match remote.kind {
                atman_proto::overview::OverviewWorkspaceKind::Allocate => "Recorded · allocated",
                atman_proto::overview::OverviewWorkspaceKind::Share => "Recorded · shared",
            }
            .into(),
        ),
        (None, None) => (
            inputs
                .project_root
                .unwrap_or("No project binding")
                .to_owned(),
            "No managed worktree".to_owned(),
        ),
    };
    let shortcut = if workspace.auxiliary_page {
        "W"
    } else {
        ":workspace"
    };
    f.render_widget(
        ratatui::widgets::Block::default().style(Style::default().bg(bg)),
        rect,
    );
    for (offset, text, color) in [
        (1, format!("Workspace  {shortcut}"), t.heading),
        (2, path, t.meta_fg),
        (3, source, t.meta_fg),
    ] {
        f.render_widget(
            ratatui::widgets::Paragraph::new(crate::width::truncate(
                &text,
                usize::from(rect.width - 4),
            ))
            .style(Style::default().fg(color.into()).bg(bg)),
            Rect::new(rect.x + 2, rect.y + offset, rect.width - 4, 1),
        );
    }
    if area.height >= 7 {
        f.render_widget(
            ratatui::widgets::Paragraph::new(version_line(
                inputs.app_version,
                inputs.latest_release,
            ))
            .alignment(Alignment::Right),
            Rect::new(area.x, rect.bottom() + 1, area.width, 1),
        );
    }
    Some(rect)
}

/// Meta rendered as plain text, no panel, no bg fill.
/// Preserves the original version dot coloring and project path coloring.
fn render_meta_plain(
    f: &mut ratatui::Frame,
    area: Rect,
    project_root: Option<&str>,
    app_version: &str,
    latest_release: Option<&str>,
    _t: &crate::theme::Theme,
) {
    let mut lines: Vec<Line<'_>> = Vec::new();
    lines.push(Line::from("")); // move down one line
    if let Some(root) = project_root {
        lines.push(project_dir_line(root));
    }
    lines.push(Line::from("")); // blank between project and version
    lines.push(version_line(app_version, latest_release));
    f.render_widget(
        ratatui::widgets::Paragraph::new(lines).alignment(ratatui::layout::Alignment::Right),
        area,
    );
}

fn project_dir_line<'a>(dir: &str) -> Line<'a> {
    let t = crate::theme::theme();
    let short = abbreviate_dir(dir);
    if let Some(slash) = short.rfind('/') {
        let parent = short[..=slash].to_string();
        let name = short[slash + 1..].to_string();
        Line::from(vec![
            Span::styled(
                format!("  {parent}"),
                Style::default().fg(t.subtle_fg.into()),
            ),
            Span::styled(name, Style::default().fg(t.accent.into())),
        ])
    } else {
        Line::from(Span::styled(
            format!("  {short}"),
            Style::default().fg(t.accent.into()),
        ))
    }
}

fn version_line<'a>(version: &str, latest: Option<&'a str>) -> Line<'a> {
    let t = crate::theme::theme();
    let dot_color = match latest {
        Some(latest_ver) => {
            if version_is_newer(latest_ver, version) {
                t.warn
            } else {
                t.success
            }
        }
        None => t.subtle_fg,
    };
    let dots = Span::styled(" ∴ ", Style::default().fg(dot_color.into()));
    let brand = Span::styled("atman", Style::default().fg(t.accent.into()));
    let ver = Span::styled(
        format!(" v{version}"),
        Style::default().fg(t.tinted_fg.into()),
    );
    match latest {
        Some(latest_ver) if version_is_newer(latest_ver, version) => {
            let latest_span = Span::styled(
                format!("→ v{latest_ver}"),
                Style::default().fg(t.success.into()),
            );
            Line::from(vec![dots, brand, ver, Span::raw("  "), latest_span])
        }
        _ => Line::from(vec![dots, brand, ver]),
    }
}

fn version_is_newer(candidate: &str, current: &str) -> bool {
    let parse =
        |s: &str| -> Vec<u64> { s.split('.').filter_map(|p| p.parse::<u64>().ok()).collect() };
    let c = parse(candidate);
    let v = parse(current);
    if c.is_empty() || v.is_empty() {
        return false;
    }
    for (cv, vv) in c.iter().zip(v.iter()) {
        match cv.cmp(vv) {
            std::cmp::Ordering::Greater => return true,
            std::cmp::Ordering::Less => return false,
            std::cmp::Ordering::Equal => {}
        }
    }
    c.len() > v.len()
}

fn abbreviate_dir(dir: &str) -> String {
    let home =
        atman_runtime::platform::user_home_dir().map(|path| path.to_string_lossy().into_owned());
    let short = if let Some(h) = &home {
        if let Some(rest) = dir.strip_prefix(h) {
            format!("~{rest}")
        } else {
            dir.to_string()
        }
    } else {
        dir.to_string()
    };
    if crate::width::width(&short) <= 28 {
        return short;
    }
    let head: String = short.chars().take(10).collect();
    let tail: String = short
        .chars()
        .rev()
        .take(14)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    format!("{head}…{tail}")
}

/// Longest Context key ("window", "attach", "memory"). Every key is padded to this width so
/// all values start in the same column, whether or not the optional `other` row is shown.
const CONTEXT_KEY_W: usize = 6;
/// Display column (from the row's left edge) where Context values start:
/// two spaces, the key padded to `CONTEXT_KEY_W`, a colon and one space.
const CONTEXT_VALUE_COL: usize = 2 + CONTEXT_KEY_W + 1 + 1;
/// Cells in the window usage bar.
const WINDOW_BAR_CELLS: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tone {
    Value,
    Dim,
    Ok,
    Warn,
    Bad,
}

type Part = (String, Tone);

/// Level colour of the window usage percent: below 80% ok, 80% and above warn, 95% and above bad.
fn window_tone(percent: f64) -> Tone {
    if percent >= 95.0 {
        Tone::Bad
    } else if percent >= 80.0 {
        Tone::Warn
    } else {
        Tone::Ok
    }
}

/// Level colour of the cache hit rate: 90% and above ok, 70% and above warn, lower bad.
/// These cut-offs are a first guess; change them here only.
fn cache_tone(percent: u64) -> Tone {
    if percent >= 90 {
        Tone::Ok
    } else if percent >= 70 {
        Tone::Warn
    } else {
        Tone::Bad
    }
}

fn tone_style(tone: Tone, t: &crate::theme::Theme, bg: ratatui::style::Color) -> Style {
    let style = Style::default().bg(bg);
    match tone {
        Tone::Value => style,
        Tone::Dim => style.fg(t.subtle_fg.into()),
        Tone::Ok => style.fg(t.success.into()),
        Tone::Warn => style.fg(t.warn.into()),
        Tone::Bad => style.fg(t.error.into()),
    }
}

struct ContextRow {
    key: &'static str,
    parts: Vec<Part>,
}

impl ContextRow {
    /// The value text exactly as drawn; selection and copy use this same string.
    fn value(&self) -> String {
        self.parts.iter().map(|(text, _)| text.as_str()).collect()
    }
}

fn parts_width(parts: &[Part]) -> usize {
    parts
        .iter()
        .map(|(text, _)| crate::width::width(text))
        .sum()
}

/// End-truncate across styled parts so the result is at most `max_w` cells.
fn fit_parts(parts: Vec<Part>, max_w: usize) -> Vec<Part> {
    if parts_width(&parts) <= max_w {
        return parts;
    }
    if max_w == 0 {
        return Vec::new();
    }
    let mut budget = max_w - 1;
    let mut out = Vec::new();
    for (text, tone) in parts {
        let w = crate::width::width(&text);
        if w <= budget {
            budget -= w;
            out.push((text, tone));
        } else {
            let cut = crate::width::truncate_plain(&text, budget);
            if !cut.is_empty() {
                out.push((cut, tone));
            }
            break;
        }
    }
    out.push(("…".to_owned(), Tone::Dim));
    out
}

/// Model names that do not fit lose the provider prefix (through the last `/`) first,
/// then are end-truncated, so the part that tells models apart survives.
fn shorten_model(model: &str, max_w: usize) -> String {
    if crate::width::width(model) <= max_w {
        return model.to_owned();
    }
    // A trailing `/` leaves no name: keep the full model rather than draw nothing.
    let name = model.rsplit_once('/').map_or(model, |(_, name)| name);
    let name = if name.is_empty() { model } else { name };
    crate::width::truncate(name, max_w)
}

fn window_parts(ctx: &ContextSnapshot, max_w: usize) -> Vec<Part> {
    use atman_runtime::humanize::format_count;
    if ctx.window_budget == 0 && ctx.window_tokens == 0 {
        return vec![("—".to_owned(), Tone::Dim)];
    }
    if ctx.window_budget == 0 {
        return vec![(format_count(ctx.window_tokens), Tone::Value)];
    }
    let raw = ctx.window_tokens as f64 / ctx.window_budget as f64 * 100.0;
    let percent = if raw > 100.0 {
        "100%+".to_owned()
    } else {
        format!("{}%", raw as u64)
    };
    let tone = if raw > 100.0 {
        Tone::Bad
    } else {
        window_tone(raw)
    };
    let mut parts = vec![
        (format_count(ctx.window_tokens), Tone::Value),
        (" / ".to_owned(), Tone::Dim),
        (format_count(ctx.window_budget), Tone::Value),
        (" ".to_owned(), Tone::Value),
    ];
    let filled =
        ((raw.min(100.0) * WINDOW_BAR_CELLS as f64 / 100.0).round() as usize).min(WINDOW_BAR_CELLS);
    let with_bar = [
        ("▰".repeat(filled), tone),
        ("▱".repeat(WINDOW_BAR_CELLS - filled), Tone::Dim),
        (" ".to_owned(), Tone::Value),
    ];
    let bar_w = parts_width(&with_bar);
    let percent_w = crate::width::width(&percent);
    // The percent is the last thing to go: drop the bar first, then ` / budget`, then
    // shorten the token count; the percent itself is never cut.
    if parts_width(&parts) + bar_w + percent_w <= max_w {
        parts.extend(with_bar);
    } else if parts_width(&parts) + percent_w > max_w {
        let tokens_w = max_w.saturating_sub(percent_w + 1);
        parts = if tokens_w == 0 {
            Vec::new()
        } else {
            vec![
                (
                    crate::width::truncate(&format_count(ctx.window_tokens), tokens_w),
                    Tone::Value,
                ),
                (" ".to_owned(), Tone::Value),
            ]
        };
    }
    parts.push((percent, tone));
    parts
}

fn cache_parts(read: u64, write: u64, tokens_in: u64, max_w: usize) -> Vec<Part> {
    use atman_runtime::humanize::format_count;
    if read == 0 && write == 0 {
        return vec![("—".to_owned(), Tone::Dim)];
    }
    // Without input tokens the rate is unknown, so it is not coloured as a bad one.
    let (hit_rate, rate_tone) = if tokens_in > 0 {
        let rate = (read as f64 / tokens_in as f64 * 100.0) as u64;
        (rate, cache_tone(rate))
    } else {
        (0, Tone::Dim)
    };
    let mut parts = vec![
        (format!("{hit_rate}%"), rate_tone),
        (" · ".to_owned(), Tone::Dim),
        ("read ".to_owned(), Tone::Dim),
        (format_count(read), Tone::Value),
    ];
    if write > 0 {
        let tail = [
            (" · ".to_owned(), Tone::Dim),
            ("write ".to_owned(), Tone::Dim),
            (format_count(write), Tone::Value),
        ];
        // Only the lowest-priority tail may go; a half-cut write figure would mislead.
        if parts_width(&parts) + parts_width(&tail) <= max_w {
            parts.extend(tail);
        }
    }
    parts
}

fn context_rows(ctx: &ContextSnapshot, attach_count: usize, value_w: usize) -> Vec<ContextRow> {
    use atman_runtime::humanize::format_count;
    let dot = || (" · ".to_owned(), Tone::Dim);
    let primary = ctx.primary_usage();
    let tokens_in = primary.map_or(ctx.tokens_in, |usage| usage.tokens_in);
    let tokens_out = primary.map_or(ctx.tokens_out, |usage| usage.tokens_out);
    let cache_read = primary.map_or(ctx.cache_read, |usage| usage.cache_read);
    let cache_write = primary.map_or(ctx.cache_write, |usage| usage.cache_write);
    let model = if ctx.model.is_empty() {
        vec![("—".to_owned(), Tone::Dim)]
    } else {
        vec![(shorten_model(&ctx.model, value_w), Tone::Value)]
    };
    let main = vec![
        ("↑".to_owned(), Tone::Dim),
        (format_count(tokens_in), Tone::Value),
        dot(),
        ("↓".to_owned(), Tone::Dim),
        (format_count(tokens_out), Tone::Value),
    ];
    let last = vec![
        ("ttft ".to_owned(), Tone::Dim),
        if ctx.last_ttft_ms > 0 {
            (format!("{}ms", ctx.last_ttft_ms), Tone::Value)
        } else {
            ("—".to_owned(), Tone::Dim)
        },
        dot(),
        (format!("{:.0}", ctx.last_tokens_per_sec), Tone::Value),
        (" tok/s".to_owned(), Tone::Dim),
    ];
    let auxiliary_calls = ctx
        .usage_buckets
        .iter()
        .filter(|usage| usage.call_purpose != atman_runtime::ContextCallPurpose::General)
        .map(|usage| usage.calls)
        .sum::<u64>();
    let child_calls = ctx
        .usage_buckets
        .iter()
        .filter(|usage| usage.call_scope == atman_runtime::ContextCallScope::Child)
        .map(|usage| usage.calls)
        .sum::<u64>();
    let other = (auxiliary_calls > 0 || child_calls > 0).then(|| {
        vec![
            (format!("aux {auxiliary_calls}"), Tone::Value),
            dot(),
            (format!("child {child_calls}"), Tone::Value),
        ]
    });
    [
        ("model", model),
        ("window", window_parts(ctx, value_w)),
        ("main", main),
        (
            "cache",
            cache_parts(cache_read, cache_write, tokens_in, value_w),
        ),
        ("last", last),
        ("attach", vec![(attach_count.to_string(), Tone::Value)]),
        (
            "memory",
            vec![(format!("recent×{}", ctx.memory_recent_count), Tone::Value)],
        ),
    ]
    .into_iter()
    .chain(other.map(|parts| ("other", parts)))
    .map(|(key, parts)| ContextRow {
        key,
        parts: fit_parts(parts, value_w),
    })
    .collect()
}

/// Selection atoms for the value cells of every Context row. The grapheme offsets index
/// `SidebarSurface::context` source, which is `key: value` per row joined by newlines.
fn context_atoms(rows: &[ContextRow], area: Rect) -> Vec<crate::sidebar_selection::SidebarRowAtom> {
    let value_col = u16::try_from(CONTEXT_VALUE_COL).unwrap_or(u16::MAX);
    let mut atoms = Vec::new();
    let mut row_start = 0usize;
    for (index, row) in rows.iter().enumerate() {
        let value = row.value();
        let rect = Rect {
            x: area.x,
            y: area.y + 1 + index as u16,
            width: area.width,
            height: 1,
        };
        atoms.extend(crate::sidebar_selection::row_atoms(
            rect,
            rect.x.saturating_add(value_col),
            &value,
            row_start + format!("{}: ", row.key).graphemes(true).count(),
        ));
        row_start += format!("{}: {value}", row.key).graphemes(true).count() + 1;
    }
    atoms
}

/// One Context row: dim key padded to the shared key width, then the styled value parts.
fn kv_line_bg<'a>(
    row: &ContextRow,
    t: &crate::theme::Theme,
    bg: ratatui::style::Color,
) -> Line<'a> {
    let key_str = format!(
        "  {}:{} ",
        row.key,
        " ".repeat(CONTEXT_KEY_W.saturating_sub(row.key.len()))
    );
    let mut spans = vec![Span::styled(key_str, tone_style(Tone::Dim, t, bg))];
    spans.extend(
        row.parts
            .iter()
            .map(|(text, tone)| Span::styled(text.clone(), tone_style(*tone, t, bg))),
    );
    Line::from(spans)
}

/// Render a sidebar popup showing the full text of a clicked plan step or todo item.
/// Small floating panel to the left of the sidebar — no buttons, just content + shadow.
pub fn render_sidebar_popup(
    f: &mut ratatui::Frame,
    sidebar_rect: ratatui::layout::Rect,
    kind: SidebarPopupKind,
    plans: &[atman_runtime::memory::plan::Plan],
    todos: &[atman_runtime::memory::todo::Todo],
) -> ratatui::layout::Rect {
    let t = crate::theme::theme();
    let panel_bg = t.modal_bg.into();
    let accent = Style::default()
        .fg(t.accent.into())
        .add_modifier(Modifier::BOLD);

    // Get the full text for the clicked item
    let (title, full_text) = match kind {
        SidebarPopupKind::Plan(idx) => {
            let latest = plans.iter().max_by_key(|p| p.updated_at);
            match latest.and_then(|p| p.steps.get(idx)) {
                Some(step) => {
                    let label = if step.done { "✓" } else { "○" };
                    (format!(" {label} Step {}", idx + 1), step.text.clone())
                }
                None => return ratatui::layout::Rect::default(),
            }
        }
        SidebarPopupKind::Todo(idx) => match todos.get(idx) {
            Some(todo) => {
                use atman_runtime::memory::todo::TodoStatus;
                let label = match todo.status {
                    TodoStatus::Pending => "○",
                    TodoStatus::InProgress => "⚡",
                    TodoStatus::Done => "✓",
                    TodoStatus::Cancelled => "✗",
                };
                let mut text = todo.why.clone();
                if !todo.where_.is_empty() || !todo.how.is_empty() {
                    text.push_str(&format!("\n  {} · {}", todo.where_, todo.how));
                }
                (format!(" {label} Todo"), text)
            }
            None => return ratatui::layout::Rect::default(),
        },
    };

    // Build content lines with word wrap
    let popup_w: u16 = 52;
    let wrap_w = (popup_w as usize).saturating_sub(4);
    let mut lines: Vec<Line<'_>> = Vec::new();
    lines.push(Line::from(Span::styled(format!("  ≡{title}"), accent)));
    lines.push(Line::from(""));
    for line in full_text.lines() {
        let wrapped = crate::width::word_wrap(line, wrap_w);
        if wrapped.is_empty() {
            lines.push(Line::from(Span::styled(
                "  ",
                Style::default().fg(t.tinted_fg.into()),
            )));
        }
        for w in &wrapped {
            lines.push(Line::from(Span::styled(
                format!("  {w}"),
                Style::default().fg(t.tinted_fg.into()),
            )));
        }
    }

    let popup_h: u16 = (lines.len() as u16 + 2).min(sidebar_rect.height);
    let popup_w = popup_w.min(f.area().width);
    let popup_x = if sidebar_rect.right().saturating_add(popup_w + 1) <= f.area().right() {
        sidebar_rect.right() + 1
    } else {
        sidebar_rect.x.saturating_sub(popup_w + 1).max(f.area().x)
    };
    let popup_y = sidebar_rect.y;
    let popup_area = ratatui::layout::Rect {
        x: popup_x,
        y: popup_y,
        width: popup_w,
        height: popup_h,
    };

    crate::sanitize_widget_edges(f, popup_area);
    f.render_widget(ratatui::widgets::Clear, popup_area);

    // top padding row
    f.render_widget(
        ratatui::widgets::Block::default().style(Style::default().bg(panel_bg)),
        ratatui::layout::Rect {
            x: popup_area.x,
            y: popup_area.y,
            width: popup_area.width,
            height: 1,
        },
    );
    let content_area = ratatui::layout::Rect {
        x: popup_area.x,
        y: popup_area.y + 1,
        width: popup_area.width,
        height: popup_area.height.saturating_sub(1),
    };
    f.render_widget(
        ratatui::widgets::Block::default()
            .style(Style::default().bg(panel_bg))
            .padding(ratatui::widgets::Padding {
                left: 1,
                right: 1,
                top: 0,
                bottom: 1,
            }),
        content_area,
    );
    let visible: Vec<Line<'_>> = lines
        .into_iter()
        .take(content_area.height.saturating_sub(1) as usize)
        .collect();
    f.render_widget(ratatui::widgets::Paragraph::new(visible), content_area);

    crate::wm::render_shadow(f, popup_area, &t);
    popup_area
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidebar_mode_toggle_flips_open_and_closed() {
        assert_eq!(SidebarMode::Open.toggle(), SidebarMode::Closed);
        assert_eq!(SidebarMode::Closed.toggle(), SidebarMode::Open);
    }

    #[test]
    fn sidebar_mode_open_resolves_regardless_of_width() {
        assert!(SidebarMode::Open.resolve(false));
        assert!(SidebarMode::Open.resolve(true));
    }

    #[test]
    fn sidebar_mode_closed_always_hides() {
        assert!(!SidebarMode::Closed.resolve(true));
        assert!(!SidebarMode::Closed.resolve(false));
    }

    #[test]
    fn sidebar_mode_default_is_open() {
        assert_eq!(SidebarMode::default(), SidebarMode::Open);
    }

    fn worst_case_context() -> ContextSnapshot {
        ContextSnapshot {
            model: "vendor/very-long-reasoning-model-name-2026-12".into(),
            window_tokens: 1_020_000,
            window_budget: 1_020_000,
            tokens_in: 1_600_000_000,
            tokens_out: 340_000_000,
            cache_read: 1_500_000_000,
            cache_write: 12_000_000,
            last_ttft_ms: 12_345,
            last_tokens_per_sec: 123.0,
            memory_recent_count: 12,
            ..ContextSnapshot::default()
        }
    }

    fn normal_context() -> ContextSnapshot {
        ContextSnapshot {
            model: "vendor/model-x".into(),
            window_tokens: 470_000,
            window_budget: 1_020_000,
            tokens_in: 100_000_000,
            cache_read: 98_000_000,
            cache_write: 12_000_000,
            ..ContextSnapshot::default()
        }
    }

    /// Sidebar width -> value cells, the way `render_lower_content` derives them.
    fn value_w(sidebar_w: usize) -> usize {
        (sidebar_w - 4 - 2) - CONTEXT_VALUE_COL
    }

    fn drawn(row: &ContextRow) -> String {
        let t = crate::theme::theme();
        kv_line_bg(row, &t, ratatui::style::Color::Reset)
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn context_rows_fit_and_keep_percentages_at_narrow_widths() {
        for sidebar_w in [40, 34, 28] {
            let w = value_w(sidebar_w);
            let rows = context_rows(&worst_case_context(), 3, w);
            assert_eq!(rows.len(), 7);
            for row in &rows {
                assert!(
                    crate::width::width(&drawn(row)) <= sidebar_w - 4 - 2,
                    "{sidebar_w}: {}",
                    drawn(row)
                );
            }
        }
        // The percent survives every width: it ends the window row and starts the cache row.
        for sidebar_w in [40, 34, 28] {
            for ctx in [worst_case_context(), normal_context()] {
                let rows = context_rows(&ctx, 3, value_w(sidebar_w));
                let text = |key: &str| rows.iter().find(|row| row.key == key).unwrap().value();
                let window = text("window");
                assert!(window.ends_with('%'), "{sidebar_w}: {window}");
                assert!(!window.contains('…'), "{sidebar_w}: {window}");
                let cache = text("cache");
                let digits = cache.split('%').next().unwrap();
                assert!(
                    cache.contains('%')
                        && !digits.is_empty()
                        && digits.chars().all(|c| c.is_ascii_digit()),
                    "{sidebar_w}: {cache}"
                );
            }
        }
        let rows = context_rows(&worst_case_context(), 3, value_w(40));
        let text = |key: &str| rows.iter().find(|row| row.key == key).unwrap().value();
        assert_eq!(text("window"), "1.02M / 1.02M 100%");
        assert_eq!(text("cache"), "93% · read 1.50G");
    }

    #[test]
    fn window_row_drops_budget_before_the_percent_at_28_columns() {
        let row = |ctx: &ContextSnapshot, w: usize| {
            window_parts(ctx, w)
                .iter()
                .map(|p| p.0.as_str())
                .collect::<String>()
        };
        assert_eq!(row(&worst_case_context(), value_w(28)), "1.02M 100%");
        assert_eq!(row(&normal_context(), value_w(28)), "470K 46%");
        assert_eq!(row(&normal_context(), value_w(34)), "470K / 1.02M 46%");
        // Below that the token count shrinks; the percent stays whole.
        assert_eq!(row(&worst_case_context(), 7), "1… 100%");
        assert_eq!(row(&worst_case_context(), 4), "100%");
    }

    #[test]
    fn window_bar_levels_and_overflow() {
        let mut ctx = ContextSnapshot {
            window_budget: 1_020_000,
            window_tokens: 470_000,
            ..ContextSnapshot::default()
        };
        let parts = window_parts(&ctx, 24);
        assert_eq!(
            parts.iter().map(|p| p.0.as_str()).collect::<String>(),
            "470K / 1.02M ▰▰▰▱▱▱ 46%"
        );
        assert!(parts.iter().any(|p| p == &("▰▰▰".to_owned(), Tone::Ok)));
        ctx.window_tokens = 900_000;
        assert!(window_parts(&ctx, 40).iter().any(|p| p.1 == Tone::Warn));
        ctx.window_tokens = 2_000_000;
        let parts = window_parts(&ctx, 40);
        assert_eq!(
            parts.iter().map(|p| p.0.as_str()).collect::<String>(),
            "2.00M / 1.02M ▰▰▰▰▰▰ 100%+"
        );
        assert_eq!(parts.last().unwrap().1, Tone::Bad);
    }

    #[test]
    fn window_tone_boundaries_and_plain_branches() {
        assert_eq!(window_tone(79.0), Tone::Ok);
        assert_eq!(window_tone(80.0), Tone::Warn);
        assert_eq!(window_tone(94.0), Tone::Warn);
        assert_eq!(window_tone(95.0), Tone::Bad);
        let text = |ctx: &ContextSnapshot| {
            window_parts(ctx, 24)
                .iter()
                .map(|p| p.0.as_str())
                .collect::<String>()
        };
        let mut ctx = ContextSnapshot::default();
        assert_eq!(text(&ctx), "—");
        ctx.window_tokens = 470_000;
        assert_eq!(text(&ctx), "470K");
        // The row's last part carries the tone at the 79/80/94/95 percent cut-offs.
        ctx.window_budget = 100;
        for (tokens, tone) in [
            (79, Tone::Ok),
            (80, Tone::Warn),
            (94, Tone::Warn),
            (95, Tone::Bad),
        ] {
            ctx.window_tokens = tokens;
            assert_eq!(window_parts(&ctx, 40).last().unwrap().1, tone, "{tokens}");
        }
    }

    #[test]
    fn unknown_cache_rate_is_dim_and_empty_model_name_is_kept() {
        let parts = cache_parts(5, 0, 0, 40);
        assert_eq!(parts[0], ("0%".to_owned(), Tone::Dim));
        assert_eq!(cache_parts(5, 0, 10, 40)[0].1, Tone::Bad);
        assert_eq!(shorten_model("vendor/", 4), "ven…");
        assert_eq!(shorten_model("vendor/", 20), "vendor/");
    }

    #[test]
    fn cache_row_is_percent_first_and_write_is_optional() {
        let text = |parts: Vec<Part>| parts.iter().map(|p| p.0.as_str()).collect::<String>();
        assert_eq!(text(cache_parts(98, 0, 100, 40)), "98% · read 98",);
        assert_eq!(
            text(cache_parts(98_000_000, 12_000_000, 100_000_000, 40)),
            "98% · read 98.0M · write 12.0M"
        );
        assert_eq!(text(cache_parts(0, 0, 100, 40)), "—");
        assert_eq!(cache_tone(90), Tone::Ok);
        assert_eq!(cache_tone(70), Tone::Warn);
        assert_eq!(cache_tone(69), Tone::Bad);
    }

    #[test]
    fn context_values_start_in_one_column() {
        let mut ctx = worst_case_context();
        ctx.usage_buckets.push(atman_runtime::ContextUsageBucket {
            call_purpose: atman_runtime::ContextCallPurpose::Compaction,
            calls: 2,
            ..Default::default()
        });
        let rows = context_rows(&ctx, 3, value_w(40));
        assert_eq!(rows.len(), 8);
        for row in &rows {
            let line = drawn(row);
            let prefix = line.strip_suffix(&row.value()).unwrap();
            assert_eq!(crate::width::width(prefix), CONTEXT_VALUE_COL, "{line}");
        }
    }

    #[test]
    fn context_selection_copies_exactly_the_drawn_value() {
        assert_copy_matches_drawn(&worst_case_context(), 40);
        // Truncated rows at 28 columns: the `…` is drawn, selected and copied.
        let narrow = worst_case_context();
        let rows = context_rows(&narrow, 3, value_w(28));
        assert!(rows.iter().any(|row| row.value().contains('…')));
        assert_copy_matches_drawn(&narrow, 28);
        // Wide characters (CJK, emoji), truncated and whole.
        let mut wide = worst_case_context();
        wide.model = "vendor/模型名称很长的推理模型🙂".into();
        assert_copy_matches_drawn(&wide, 28);
        wide.model = "模型🙂".into();
        assert_copy_matches_drawn(&wide, 40);
    }

    fn assert_copy_matches_drawn(ctx: &ContextSnapshot, sidebar_w: usize) {
        let area = Rect::new(2, 10, 36, 20);
        let rows = context_rows(ctx, 3, value_w(sidebar_w));
        let atoms = context_atoms(&rows, area);
        let surface = crate::sidebar_selection::SidebarSurface::context(
            rows.iter()
                .map(|row| (row.key, row.value()))
                .collect::<Vec<_>>()
                .iter()
                .map(|(k, v)| (*k, v.as_str())),
            atoms,
        );
        for (index, row) in rows.iter().enumerate() {
            let y = area.y + 1 + index as u16;
            let first = surface
                .point_at(y, area.x + CONTEXT_VALUE_COL as u16)
                .unwrap();
            let last_col =
                area.x + (CONTEXT_VALUE_COL + crate::width::width(&row.value())) as u16 - 1;
            let last = surface.point_at(y, last_col).unwrap();
            assert_eq!(surface.serialize(first..last + 1).unwrap(), row.value());
        }
    }

    #[test]
    fn model_name_drops_provider_prefix_before_truncating() {
        assert_eq!(shorten_model("vendor/model-x", 24), "vendor/model-x");
        assert_eq!(
            shorten_model("vendor/reasoning-model-2026", 24),
            "reasoning-model-2026"
        );
        assert_eq!(
            shorten_model("a/b/c-model-name-long-enough", 12),
            "c-model-nam…"
        );
        assert_eq!(
            shorten_model("no-prefix-model-name-very-long", 12),
            "no-prefix-m…"
        );
    }
}
