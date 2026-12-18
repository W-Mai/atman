//! Native document-stream renderer for `OutputItem::InteractiveCard`.
//!
//! Renders declarative widgets (`kpi`, `progress`, `checklist`) and interactive preview controls
//! directly inside the TUI transcript with exact non-overlapping `NodeRegion` hitboxes and
//! Atman's flat surface aesthetic (left accent rail, controlled spacing rhythm, 4-tier control
//! hierarchy, dark & light contrast discipline).

use atman_runtime::preview_store::{
    PreviewChecklistStatus, PreviewControlField, PreviewFieldKind, PreviewWidgetSpec,
    PreviewWidgetTone,
};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::{NodeRegion, RenderCtx};
use crate::inline_widget::{
    InlineControlAction, InlineSubmitStatus, InlineWidgetStore, InteractiveCardSpec,
    discrete_integer_scale, format_number_display,
};
use crate::theme::{Theme, ThemeMode};

/// Left gutter: 1-col rail (`▎`) + 2-col inner padding (`DOCUMENT_PAD`).
const LEFT_GUTTER_COLS: usize = 3;
/// Trailing inner padding on the right of every card row.
const RIGHT_MARGIN_COLS: usize = 2;

fn tone_color(theme: Theme, tone: PreviewWidgetTone) -> Color {
    match tone {
        PreviewWidgetTone::Neutral => theme.work_action_fg.into(),
        PreviewWidgetTone::Accent => theme.accent.into(),
        PreviewWidgetTone::Success => theme.success.into(),
        PreviewWidgetTone::Warn => theme.warn.into(),
        PreviewWidgetTone::Error => theme.error.into(),
    }
}

fn primary_cta_fg(theme: Theme) -> Color {
    match theme.mode {
        ThemeMode::Dark => theme.modal_bg.into(),
        ThemeMode::Light => Color::Rgb(250, 250, 250),
    }
}

fn primary_cta_hover_bg(theme: Theme) -> Color {
    match theme.mode {
        ThemeMode::Dark => theme.accent.lerp(Color::White, 0.15),
        ThemeMode::Light => theme.accent.lerp(Color::Black, 0.12),
    }
}

fn selected_accent_bg(theme: Theme) -> Color {
    let t = match theme.mode {
        ThemeMode::Dark => 0.22,
        ThemeMode::Light => 0.16,
    };
    theme.work_bg.lerp(theme.accent, t)
}

fn selected_accent_hover_bg(theme: Theme) -> Color {
    let t = match theme.mode {
        ThemeMode::Dark => 0.30,
        ThemeMode::Light => 0.24,
    };
    theme.work_bg.lerp(theme.accent, t)
}

fn selected_success_bg(theme: Theme) -> Color {
    let t = match theme.mode {
        ThemeMode::Dark => 0.22,
        ThemeMode::Light => 0.16,
    };
    theme.work_bg.lerp(theme.success, t)
}

fn selected_success_hover_bg(theme: Theme) -> Color {
    let t = match theme.mode {
        ThemeMode::Dark => 0.30,
        ThemeMode::Light => 0.24,
    };
    theme.work_bg.lerp(theme.success, t)
}

fn sanitize_single_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push(' ');
            }
            '\n' | '\t' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn truncate_display(text: &str, max_cols: usize) -> String {
    if max_cols == 0 {
        return String::new();
    }
    let clean = sanitize_single_line(text);
    if clean.width() <= max_cols {
        return clean;
    }
    let mut out = String::new();
    let mut used = 0usize;
    for ch in clean.chars() {
        let w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w + 1 > max_cols {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push('…');
    out
}

#[derive(Clone, Copy)]
enum RegionHover {
    /// Lift background to `work_hover_bg` and keep foreground styles intact.
    SurfaceLift,
    /// Lift background to `work_hover_bg` and lift foreground to `work_action_fg`.
    SurfaceLiftForeground,
    /// Replace background with a custom hover fill (e.g. tinted pill or primary CTA).
    CustomBg(Color),
    /// Direct rating pip hover highlight.
    PipAccent,
}

#[derive(Clone, Copy)]
enum RegionFocus {
    /// Standard inverted accent pill (`accent` bg + high-contrast fg + bold).
    AccentInverted,
    /// Primary CTA focus (already accent-filled): high-contrast inverted `work_action_fg` fill.
    PrimaryCtaFocus,
}

struct RowBuilder<'a> {
    theme: Theme,
    width: usize,
    surface_bg: Color,
    body_rail_fg: Color,
    item_index: usize,
    hovered_key: Option<&'a str>,
    focused_key: Option<&'a str>,
    lines: Vec<Line<'static>>,
    regions: Vec<NodeRegion>,
}

impl<'a> RowBuilder<'a> {
    fn new(
        theme: Theme,
        width: u16,
        item_index: usize,
        hovered_key: Option<&'a str>,
        focused_key: Option<&'a str>,
    ) -> Self {
        Self {
            theme,
            width: usize::from(width.max(20)),
            surface_bg: theme.work_bg.into(),
            body_rail_fg: theme.work_bg.lerp(theme.accent, 0.68),
            item_index,
            hovered_key,
            focused_key,
            lines: Vec::new(),
            regions: Vec::new(),
        }
    }

    fn content_end(&self) -> usize {
        self.width.saturating_sub(RIGHT_MARGIN_COLS)
    }

    fn content_width(&self) -> usize {
        self.width
            .saturating_sub(LEFT_GUTTER_COLS + RIGHT_MARGIN_COLS)
    }

    fn is_hovered(&self, key: &str) -> bool {
        self.hovered_key == Some(key)
    }

    fn is_focused(&self, key: &str) -> bool {
        self.focused_key == Some(key)
    }

    fn header_rail_prefix(&self) -> Vec<Span<'static>> {
        self.body_rail_prefix()
    }

    fn body_rail_prefix(&self) -> Vec<Span<'static>> {
        vec![
            Span::styled(
                "▎",
                Style::default().fg(self.body_rail_fg).bg(self.surface_bg),
            ),
            Span::styled("  ", Style::default().bg(self.surface_bg)),
        ]
    }

    fn push_blank_surface_row(&mut self) {
        let spans = self.body_rail_prefix();
        self.finish_line(spans);
    }

    fn push_hairline_row(&mut self) {
        let mut spans = self.body_rail_prefix();
        let w = self.content_width();
        spans.push(Span::styled(
            "─".repeat(w),
            Style::default()
                .fg(self.theme.work_boundary_fg.into())
                .bg(self.surface_bg),
        ));
        self.finish_line(spans);
    }

    fn finish_line(&mut self, mut spans: Vec<Span<'static>>) {
        let used: usize = spans.iter().map(|s| s.content.width()).sum();
        if used < self.width {
            spans.push(Span::styled(
                " ".repeat(self.width - used),
                Style::default().bg(self.surface_bg),
            ));
        }
        self.lines
            .push(Line::from(spans).style(Style::default().bg(self.surface_bg)));
    }

    #[allow(clippy::too_many_arguments)]
    fn push_region_parts(
        &mut self,
        row: u32,
        col: &mut usize,
        spans: &mut Vec<Span<'static>>,
        parts: &[(String, Style)],
        hover: RegionHover,
        focus: RegionFocus,
        action: InlineControlAction,
    ) {
        let key = action.to_region_key();
        let focused = self.is_focused(&key);
        let hovered = self.is_hovered(&key);
        let start = *col;
        let mut total_w = 0usize;

        for (text, base_style) in parts {
            let effective = if focused {
                match focus {
                    RegionFocus::AccentInverted => Style::default()
                        .fg(primary_cta_fg(self.theme))
                        .bg(self.theme.accent.into())
                        .add_modifier(Modifier::BOLD),
                    RegionFocus::PrimaryCtaFocus => Style::default()
                        .fg(primary_cta_fg(self.theme))
                        .bg(self.theme.work_action_fg.into())
                        .add_modifier(Modifier::BOLD),
                }
            } else if hovered {
                match hover {
                    RegionHover::SurfaceLift => base_style.bg(self.theme.work_hover_bg.into()),
                    RegionHover::SurfaceLiftForeground => base_style
                        .fg(self.theme.work_action_fg.into())
                        .bg(self.theme.work_hover_bg.into()),
                    RegionHover::CustomBg(c) => base_style.bg(c),
                    RegionHover::PipAccent => Style::default()
                        .fg(self.theme.accent.into())
                        .bg(self.theme.work_hover_bg.into())
                        .add_modifier(Modifier::BOLD),
                }
            } else {
                *base_style
            };
            let w = text.width();
            spans.push(Span::styled(text.clone(), effective));
            total_w += w;
        }

        let end = (start + total_w).min(self.width);
        if start < end {
            self.regions.push(NodeRegion {
                panel_item_index: self.item_index,
                path_key: key,
                start_row: row,
                end_row: row.saturating_add(1),
                col_start: start.min(u16::MAX as usize) as u16,
                col_end: end.min(u16::MAX as usize) as u16,
            });
        }
        *col += total_w;
    }

    fn push_text(col: &mut usize, spans: &mut Vec<Span<'static>>, text: String, style: Style) {
        let w = text.width();
        spans.push(Span::styled(text, style));
        *col += w;
    }
}

/// Exact cold row estimate so `ItemCacheEntry::defer_body` never collapses an `InteractiveCard`
/// to `rows = 1` before layout installs.
pub(crate) fn estimated_rows(spec: &InteractiveCardSpec, width: u16) -> u32 {
    render_interactive_card(spec, &RenderCtx::empty(), 0, width)
        .0
        .len()
        .max(1) as u32
}

pub(crate) fn render_interactive_card(
    spec: &InteractiveCardSpec,
    ctx: &RenderCtx<'_>,
    item_index: usize,
    width: u16,
) -> (Vec<Line<'static>>, Vec<NodeRegion>) {
    crate::inline_widget::with_active_render_state(|store, focused| {
        render_interactive_card_with_state(spec, ctx, item_index, width, store, focused)
    })
}

pub(crate) fn render_interactive_card_with_state(
    spec: &InteractiveCardSpec,
    ctx: &RenderCtx<'_>,
    item_index: usize,
    width: u16,
    store: &InlineWidgetStore,
    focused: Option<&(usize, String)>,
) -> (Vec<Line<'static>>, Vec<NodeRegion>) {
    let theme = crate::theme::theme();
    let hovered_key = ctx
        .hovered_output_node
        .filter(|(idx, _)| *idx == item_index)
        .map(|(_, key)| key.as_str());
    let focused_key = focused
        .filter(|(idx, _)| *idx == item_index)
        .map(|(_, key)| key.as_str());

    let mut b = RowBuilder::new(theme, width, item_index, hovered_key, focused_key);
    let content_width = b.content_width();
    let content_end = b.content_end();
    let bg = b.surface_bg;
    let card_key = spec.card_key();

    let quick_indices = spec.quick_control_indices();
    let form_indices = spec.form_control_indices();
    let has_visible_controls = !quick_indices.is_empty() || !form_indices.is_empty();
    let has_body = !spec.widgets.is_empty() || has_visible_controls;

    // Top outer card surface breathing row.
    b.push_blank_surface_row();

    // 1. Header row: `▎  ▣  <title>  [<kind>]          [Alt+I  ][ Form ↗ ]`
    {
        let row = b.lines.len() as u32;
        let mut spans = b.header_rail_prefix();
        let mut col = LEFT_GUTTER_COLS;

        let show_form_btn = !spec.controls.is_empty();
        let form_btn = if show_form_btn { " Form ↗ " } else { "" };
        let key_hint = if show_form_btn && b.width >= 60 {
            "Alt+I  "
        } else {
            ""
        };
        let badge = if !spec.kind.trim().is_empty() && !spec.kind.eq_ignore_ascii_case("markdown") {
            format!("  {}", spec.kind.trim())
        } else {
            String::new()
        };

        let glyph = "▣  ";
        let right_w = key_hint.width() + form_btn.width();
        let min_gap = if show_form_btn { 2 } else { 0 };
        let reserved = glyph.width() + badge.width() + right_w + min_gap;
        let title_budget = content_width.saturating_sub(reserved).max(4);
        let title = truncate_display(&spec.title, title_budget);

        RowBuilder::push_text(
            &mut col,
            &mut spans,
            glyph.into(),
            Style::default().fg(theme.accent.into()).bg(bg),
        );
        RowBuilder::push_text(
            &mut col,
            &mut spans,
            title,
            Style::default()
                .fg(theme.heading.into())
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        );
        if !badge.is_empty() {
            let rem_badge = content_end.saturating_sub(col + right_w + min_gap);
            if rem_badge >= 3 {
                RowBuilder::push_text(
                    &mut col,
                    &mut spans,
                    truncate_display(&badge, rem_badge),
                    Style::default().fg(theme.work_meta_fg.into()).bg(bg),
                );
            }
        }
        if show_form_btn {
            let gap = content_end.saturating_sub(col + right_w).max(1);
            if col + gap + right_w <= b.width {
                RowBuilder::push_text(
                    &mut col,
                    &mut spans,
                    " ".repeat(gap),
                    Style::default().bg(bg),
                );
                if !key_hint.is_empty() {
                    RowBuilder::push_text(
                        &mut col,
                        &mut spans,
                        key_hint.into(),
                        Style::default().fg(theme.work_meta_fg.into()).bg(bg),
                    );
                }
                b.push_region_parts(
                    row,
                    &mut col,
                    &mut spans,
                    &[(
                        form_btn.into(),
                        Style::default()
                            .fg(theme.work_title_fg.into())
                            .bg(theme.panel_bg.into()),
                    )],
                    RegionHover::SurfaceLiftForeground,
                    RegionFocus::AccentInverted,
                    InlineControlAction::OpenForm,
                );
            }
        }
        b.finish_line(spans);
    }

    if has_body {
        b.push_hairline_row();
    }

    // 2. Declarative widgets (`kpi`, `progress`, `checklist`)
    if !spec.widgets.is_empty() {
        for (widget_idx, widget) in spec.widgets.iter().enumerate() {
            if widget_idx > 0 {
                b.push_blank_surface_row();
            }
            match widget {
                PreviewWidgetSpec::Kpi { title, items } => {
                    let has_title = title.as_deref().is_some_and(|t| !t.trim().is_empty());
                    if let Some(t) = title.as_deref().filter(|t| !t.trim().is_empty()) {
                        let mut spans = b.body_rail_prefix();
                        let mut col = LEFT_GUTTER_COLS;
                        RowBuilder::push_text(
                            &mut col,
                            &mut spans,
                            truncate_display(t, content_width),
                            Style::default().fg(theme.work_title_fg.into()).bg(bg),
                        );
                        b.finish_line(spans);
                    }
                    let indent = if has_title { 2usize } else { 0usize };
                    let row_start = LEFT_GUTTER_COLS + indent;
                    let avail_w = content_end.saturating_sub(row_start).max(1);
                    let mut spans = b.body_rail_prefix();
                    let mut col = LEFT_GUTTER_COLS;
                    if indent > 0 {
                        RowBuilder::push_text(
                            &mut col,
                            &mut spans,
                            " ".repeat(indent),
                            Style::default().bg(bg),
                        );
                    }
                    let mut on_row = 0usize;
                    let sep = "  ·  ";
                    let sep_w = sep.width();
                    for item in items {
                        let note_str = item
                            .note
                            .as_deref()
                            .filter(|n| !n.trim().is_empty())
                            .map(|n| format!(" ({n})"))
                            .unwrap_or_default();
                        let entry_w =
                            item.label.width() + 1 + item.value.width() + note_str.width();
                        let need_sep = if on_row > 0 { sep_w } else { 0 };
                        if on_row > 0 && col + need_sep + entry_w > content_end {
                            b.finish_line(spans);
                            spans = b.body_rail_prefix();
                            col = LEFT_GUTTER_COLS;
                            if indent > 0 {
                                RowBuilder::push_text(
                                    &mut col,
                                    &mut spans,
                                    " ".repeat(indent),
                                    Style::default().bg(bg),
                                );
                            }
                            on_row = 0;
                        }
                        if on_row > 0 {
                            RowBuilder::push_text(
                                &mut col,
                                &mut spans,
                                sep.into(),
                                Style::default().fg(theme.work_boundary_fg.into()).bg(bg),
                            );
                        }
                        // Ensure even a single oversized metric stays strictly within content_end.
                        let rem_for_item = content_end.saturating_sub(col).min(avail_w);
                        let label_budget =
                            if item.label.width() + 1 + item.value.width() <= rem_for_item {
                                item.label.width()
                            } else {
                                rem_for_item
                                    .saturating_sub(item.value.width().min(rem_for_item / 2) + 1)
                                    .max(3)
                            };
                        let label_text = truncate_display(&item.label, label_budget);
                        RowBuilder::push_text(
                            &mut col,
                            &mut spans,
                            format!("{label_text} "),
                            Style::default().fg(theme.work_title_fg.into()).bg(bg),
                        );
                        let val_rem = content_end.saturating_sub(col).max(1);
                        let val_text = truncate_display(&item.value, val_rem);
                        RowBuilder::push_text(
                            &mut col,
                            &mut spans,
                            val_text,
                            Style::default()
                                .fg(tone_color(theme, item.tone))
                                .bg(bg)
                                .add_modifier(Modifier::BOLD),
                        );
                        if !note_str.is_empty() {
                            let note_rem = content_end.saturating_sub(col);
                            if note_rem >= 4 {
                                RowBuilder::push_text(
                                    &mut col,
                                    &mut spans,
                                    truncate_display(&note_str, note_rem),
                                    Style::default().fg(theme.work_meta_fg.into()).bg(bg),
                                );
                            }
                        }
                        on_row += 1;
                    }
                    if on_row > 0 {
                        b.finish_line(spans);
                    }
                }
                PreviewWidgetSpec::Progress {
                    label,
                    value,
                    max,
                    tone,
                    note,
                } => {
                    let ratio = if *max > 0.0 {
                        (*value / *max).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let pct = format!(" {:>3}%", (ratio * 100.0).round() as u32);
                    let note_part = note
                        .as_deref()
                        .filter(|n| !n.trim().is_empty())
                        .map(|n| format!(" · {n}"))
                        .unwrap_or_default();
                    let min_label = 4usize;
                    let bar_w = if content_width >= 52 {
                        16
                    } else if content_width >= 22 {
                        10
                    } else {
                        content_width
                            .saturating_sub(min_label + 2 + pct.width())
                            .clamp(3, 10)
                    };
                    let filled = ((ratio * bar_w as f64).round() as usize).min(bar_w);
                    let note_reserve = note_part.width().min(content_width / 3);
                    let fixed_w = 2 + bar_w + pct.width();
                    let max_label = content_width.saturating_sub(fixed_w).max(1);
                    let label_budget = content_width
                        .saturating_sub(fixed_w + note_reserve)
                        .clamp(min_label.min(max_label), max_label);

                    let mut spans = b.body_rail_prefix();
                    let mut col = LEFT_GUTTER_COLS;
                    let tone_fg = tone_color(theme, *tone);

                    RowBuilder::push_text(
                        &mut col,
                        &mut spans,
                        truncate_display(label, label_budget),
                        Style::default().fg(theme.work_action_fg.into()).bg(bg),
                    );
                    RowBuilder::push_text(
                        &mut col,
                        &mut spans,
                        "  ".into(),
                        Style::default().bg(bg),
                    );
                    if filled > 0 {
                        RowBuilder::push_text(
                            &mut col,
                            &mut spans,
                            "━".repeat(filled),
                            Style::default().fg(tone_fg).bg(bg),
                        );
                    }
                    if filled < bar_w {
                        RowBuilder::push_text(
                            &mut col,
                            &mut spans,
                            "─".repeat(bar_w - filled),
                            Style::default().fg(theme.work_boundary_fg.into()).bg(bg),
                        );
                    }
                    RowBuilder::push_text(
                        &mut col,
                        &mut spans,
                        pct,
                        Style::default()
                            .fg(tone_fg)
                            .bg(bg)
                            .add_modifier(Modifier::BOLD),
                    );
                    if !note_part.is_empty() {
                        let rem = content_end.saturating_sub(col);
                        if rem >= 4 {
                            RowBuilder::push_text(
                                &mut col,
                                &mut spans,
                                truncate_display(&note_part, rem),
                                Style::default().fg(theme.work_meta_fg.into()).bg(bg),
                            );
                        }
                    }
                    b.finish_line(spans);
                }
                PreviewWidgetSpec::Checklist { title, items } => {
                    let has_title = title.as_deref().is_some_and(|t| !t.trim().is_empty());
                    if let Some(t) = title.as_deref().filter(|t| !t.trim().is_empty()) {
                        let mut spans = b.body_rail_prefix();
                        let mut col = LEFT_GUTTER_COLS;
                        RowBuilder::push_text(
                            &mut col,
                            &mut spans,
                            truncate_display(t, content_width),
                            Style::default().fg(theme.work_title_fg.into()).bg(bg),
                        );
                        b.finish_line(spans);
                    }
                    let indent = if has_title { 2usize } else { 0usize };
                    for item in items {
                        let (glyph, glyph_color, label_style) = match item.status {
                            PreviewChecklistStatus::Done => (
                                "✓",
                                Color::from(theme.success),
                                Style::default().fg(theme.work_title_fg.into()).bg(bg),
                            ),
                            PreviewChecklistStatus::Running => (
                                "◐",
                                Color::from(theme.accent),
                                Style::default()
                                    .fg(theme.work_action_fg.into())
                                    .bg(bg)
                                    .add_modifier(Modifier::BOLD),
                            ),
                            PreviewChecklistStatus::Warn => (
                                "!",
                                Color::from(theme.warn),
                                Style::default().fg(theme.work_action_fg.into()).bg(bg),
                            ),
                            PreviewChecklistStatus::Error => (
                                "✗",
                                Color::from(theme.error),
                                Style::default().fg(theme.work_action_fg.into()).bg(bg),
                            ),
                            PreviewChecklistStatus::Pending => (
                                "○",
                                Color::from(theme.work_meta_fg),
                                Style::default().fg(theme.work_title_fg.into()).bg(bg),
                            ),
                        };
                        let mut spans = b.body_rail_prefix();
                        let mut col = LEFT_GUTTER_COLS;
                        if indent > 0 {
                            RowBuilder::push_text(
                                &mut col,
                                &mut spans,
                                " ".repeat(indent),
                                Style::default().bg(bg),
                            );
                        }
                        RowBuilder::push_text(
                            &mut col,
                            &mut spans,
                            format!("{glyph} "),
                            Style::default().fg(glyph_color).bg(bg),
                        );
                        let note_str = item
                            .note
                            .as_deref()
                            .filter(|n| !n.trim().is_empty())
                            .map(|n| format!(" · {n}"))
                            .unwrap_or_default();
                        let rem_after_glyph = content_end.saturating_sub(col).max(1);
                        let note_reserve = note_str.width().min(rem_after_glyph / 2);
                        let label_budget = rem_after_glyph
                            .saturating_sub(note_reserve)
                            .clamp(4.min(rem_after_glyph), rem_after_glyph);
                        RowBuilder::push_text(
                            &mut col,
                            &mut spans,
                            truncate_display(&item.label, label_budget),
                            label_style,
                        );
                        if !note_str.is_empty() {
                            let rem = content_end.saturating_sub(col);
                            if rem >= 4 {
                                RowBuilder::push_text(
                                    &mut col,
                                    &mut spans,
                                    truncate_display(&note_str, rem),
                                    Style::default().fg(theme.work_meta_fg.into()).bg(bg),
                                );
                            }
                        }
                        b.finish_line(spans);
                    }
                }
            }
        }
    }

    if !spec.widgets.is_empty() && has_visible_controls {
        b.push_hairline_row();
    }

    // 3. Quick action buttons (`fields.is_empty()`) with per-button inline status badges
    if !quick_indices.is_empty() {
        let mut spans = b.body_rail_prefix();
        let mut col = LEFT_GUTTER_COLS;
        let mut on_row = 0usize;
        let mut prev_had_badge = false;
        let prefix = " ▸ ";
        let pill_overhead = prefix.width() + 1;
        let max_label_w = content_width.saturating_sub(pill_overhead).max(4);

        for ctrl_idx in &quick_indices {
            let ctrl = &spec.controls[*ctrl_idx];
            let status = store.control_status(&card_key, *ctrl_idx);
            let label = truncate_display(&ctrl.label, max_label_w);
            let pill_w = prefix.width() + label.width() + 1;
            let gap_w = if on_row > 0 {
                if prev_had_badge { 2 } else { 1 }
            } else {
                0
            };
            let badge_hint_w = status.map_or(0, |s| status_badge_width(s).min(14) + 2);
            let fits_current = col + gap_w + pill_w <= content_end
                && (status.is_none() || col + gap_w + pill_w + badge_hint_w <= content_end);
            if on_row > 0 && !fits_current {
                b.finish_line(spans);
                spans = b.body_rail_prefix();
                col = LEFT_GUTTER_COLS;
                on_row = 0;
                prev_had_badge = false;
            }
            if on_row > 0 {
                let gap = if prev_had_badge { "  " } else { " " };
                RowBuilder::push_text(&mut col, &mut spans, gap.into(), Style::default().bg(bg));
            }
            let row = b.lines.len() as u32;
            let parts = [
                (
                    prefix.to_owned(),
                    Style::default()
                        .fg(theme.accent.into())
                        .bg(theme.panel_bg.into())
                        .add_modifier(Modifier::BOLD),
                ),
                (
                    format!("{label} "),
                    Style::default()
                        .fg(theme.work_action_fg.into())
                        .bg(theme.panel_bg.into())
                        .add_modifier(Modifier::BOLD),
                ),
            ];
            b.push_region_parts(
                row,
                &mut col,
                &mut spans,
                &parts,
                RegionHover::SurfaceLift,
                RegionFocus::AccentInverted,
                InlineControlAction::QuickSubmit {
                    ctrl_idx: *ctrl_idx,
                },
            );
            let appended = append_status_badge(&mut b, &mut col, &mut spans, status, content_end);
            if let Some(status) = status
                && !appended
            {
                b.finish_line(spans);
                push_wrapped_status_badge_row(&mut b, status);
                spans = b.body_rail_prefix();
                col = LEFT_GUTTER_COLS;
                on_row = 0;
                prev_had_badge = false;
            } else {
                prev_had_badge = appended;
                on_row += 1;
            }
        }
        if on_row > 0 {
            b.finish_line(spans);
        }
    }

    if !quick_indices.is_empty() && !form_indices.is_empty() {
        b.push_blank_surface_row();
    }

    // 4. Field-bearing interactive controls (tabs + live inline inputs + primary Submit CTA)
    if let Some(active_ctrl_idx) = store.active_form_ctrl(spec) {
        if form_indices.len() > 1 {
            let mut spans = b.body_rail_prefix();
            let mut col = LEFT_GUTTER_COLS;
            let mut on_row = 0usize;
            let max_tab_label = content_width.saturating_sub(4).clamp(4, 24);
            for &ctrl_idx in &form_indices {
                let ctrl = &spec.controls[ctrl_idx];
                let selected = ctrl_idx == active_ctrl_idx;
                let label = truncate_display(&ctrl.label, max_tab_label);
                let text = if selected {
                    format!(" ▸ {label} ")
                } else {
                    format!(" {label} ")
                };
                let gap = if on_row > 0 { 1 } else { 0 };
                if on_row > 0 && col + gap + text.width() > content_end {
                    b.finish_line(spans);
                    spans = b.body_rail_prefix();
                    col = LEFT_GUTTER_COLS;
                    on_row = 0;
                }
                if on_row > 0 {
                    RowBuilder::push_text(
                        &mut col,
                        &mut spans,
                        " ".into(),
                        Style::default().bg(bg),
                    );
                }
                let row = b.lines.len() as u32;
                let (style, hover) = if selected {
                    (
                        Style::default()
                            .fg(theme.accent.into())
                            .bg(selected_accent_bg(theme))
                            .add_modifier(Modifier::BOLD),
                        RegionHover::CustomBg(selected_accent_hover_bg(theme)),
                    )
                } else {
                    (
                        Style::default().fg(theme.work_title_fg.into()).bg(bg),
                        RegionHover::SurfaceLiftForeground,
                    )
                };
                b.push_region_parts(
                    row,
                    &mut col,
                    &mut spans,
                    &[(text, style)],
                    hover,
                    RegionFocus::AccentInverted,
                    InlineControlAction::SelectTab { ctrl_idx },
                );
                on_row += 1;
            }
            if on_row > 0 {
                b.finish_line(spans);
            }
            b.push_blank_surface_row();
        }

        let ctrl = &spec.controls[active_ctrl_idx];
        let label_w = ctrl
            .fields
            .iter()
            .map(|f| f.prompt.as_deref().unwrap_or(&f.name).width())
            .max()
            .unwrap_or(8)
            .clamp(8, 18)
            .min(content_width.saturating_sub(16).max(8));

        for (field_idx, field) in ctrl.fields.iter().enumerate() {
            render_inline_field(
                &mut b,
                spec,
                store,
                active_ctrl_idx,
                field_idx,
                field,
                label_w,
            );
        }

        // Blank row before primary Submit CTA.
        b.push_blank_surface_row();

        // Primary Submit CTA + per-control inline receipt.
        let row = b.lines.len() as u32;
        let mut spans = b.body_rail_prefix();
        let mut col = LEFT_GUTTER_COLS;
        let form_status = store.control_status(&card_key, active_ctrl_idx);
        let cta_prefix = " ▸ ";
        let cta_max = content_width.saturating_sub(cta_prefix.width() + 1).max(6);
        let submit_text = format!("{cta_prefix}{} ", truncate_display(&ctrl.label, cta_max));
        b.push_region_parts(
            row,
            &mut col,
            &mut spans,
            &[(
                submit_text,
                Style::default()
                    .fg(primary_cta_fg(theme))
                    .bg(theme.accent.into())
                    .add_modifier(Modifier::BOLD),
            )],
            RegionHover::CustomBg(primary_cta_hover_bg(theme)),
            RegionFocus::PrimaryCtaFocus,
            InlineControlAction::SubmitForm {
                ctrl_idx: active_ctrl_idx,
            },
        );
        let appended = append_status_badge(&mut b, &mut col, &mut spans, form_status, content_end);
        b.finish_line(spans);
        if let Some(status) = form_status
            && !appended
        {
            push_wrapped_status_badge_row(&mut b, status);
        }
    }

    // Bottom outer card surface breathing row.
    b.push_blank_surface_row();

    // Clean outer gap separating the card from the next transcript item.
    b.lines.push(Line::default());

    (b.lines, b.regions)
}

fn status_badge_fg(theme: Theme, status: &InlineSubmitStatus) -> Color {
    match status {
        InlineSubmitStatus::Sending { .. } => theme.accent.into(),
        InlineSubmitStatus::Sent { .. } => theme.success.into(),
        InlineSubmitStatus::Failed { .. } => theme.error.into(),
    }
}

fn status_badge_text(status: &InlineSubmitStatus) -> String {
    match status {
        InlineSubmitStatus::Sending { .. } => "⠋ sending…".to_owned(),
        InlineSubmitStatus::Sent { .. } => "✓ sent".to_owned(),
        InlineSubmitStatus::Failed { error, .. } => format!("✗ {}", sanitize_single_line(error)),
    }
}

fn status_badge_width(status: &InlineSubmitStatus) -> usize {
    status_badge_text(status).width()
}

fn push_wrapped_status_badge_row(b: &mut RowBuilder<'_>, status: &InlineSubmitStatus) {
    let content_width = b.content_width();
    if content_width == 0 {
        return;
    }
    let mut spans = b.body_rail_prefix();
    let mut col = LEFT_GUTTER_COLS;
    let text = status_badge_text(status);
    RowBuilder::push_text(
        &mut col,
        &mut spans,
        truncate_display(&text, content_width),
        Style::default()
            .fg(status_badge_fg(b.theme, status))
            .bg(b.surface_bg),
    );
    b.finish_line(spans);
}

fn append_status_badge(
    b: &mut RowBuilder<'_>,
    col: &mut usize,
    spans: &mut Vec<Span<'static>>,
    status: Option<&InlineSubmitStatus>,
    content_end: usize,
) -> bool {
    let Some(status) = status else {
        return false;
    };
    let bg = b.surface_bg;
    let rem = content_end.saturating_sub(*col + 2);
    if rem < 4 {
        return false;
    }
    let fg = status_badge_fg(b.theme, status);
    let text = status_badge_text(status);
    RowBuilder::push_text(
        col,
        spans,
        format!("  {}", truncate_display(&text, rem)),
        Style::default().fg(fg).bg(bg),
    );
    true
}

fn render_inline_field(
    b: &mut RowBuilder<'_>,
    spec: &InteractiveCardSpec,
    store: &InlineWidgetStore,
    ctrl_idx: usize,
    field_idx: usize,
    field: &PreviewControlField,
    label_w: usize,
) {
    let theme = b.theme;
    let bg = b.surface_bg;
    let content_end = b.content_end();
    let label_raw = field.prompt.as_deref().unwrap_or(&field.name);
    let clipped_label = truncate_display(label_raw, label_w);
    let label_pad = label_w.saturating_sub(clipped_label.width());
    let label = format!("{clipped_label}{}", " ".repeat(label_pad));
    let current = store.field_value(spec, ctrl_idx, field);

    let mut spans = b.body_rail_prefix();
    let mut col = LEFT_GUTTER_COLS;
    RowBuilder::push_text(
        &mut col,
        &mut spans,
        format!("{label}  "),
        Style::default().fg(theme.work_title_fg.into()).bg(bg),
    );
    let value_col = col;
    let value_avail = content_end.saturating_sub(value_col).max(4);

    match &field.kind {
        PreviewFieldKind::Confirm { .. } => {
            let on = current.as_bool().unwrap_or(false);
            let row = b.lines.len() as u32;
            if on {
                let chip_bg = selected_success_bg(theme);
                b.push_region_parts(
                    row,
                    &mut col,
                    &mut spans,
                    &[(
                        " ● On ".into(),
                        Style::default()
                            .fg(theme.success.into())
                            .bg(chip_bg)
                            .add_modifier(Modifier::BOLD),
                    )],
                    RegionHover::CustomBg(selected_success_hover_bg(theme)),
                    RegionFocus::AccentInverted,
                    InlineControlAction::ToggleConfirm {
                        ctrl_idx,
                        field_idx,
                    },
                );
            } else {
                let panel_bg: Color = theme.panel_bg.into();
                b.push_region_parts(
                    row,
                    &mut col,
                    &mut spans,
                    &[
                        (
                            " ○ ".into(),
                            Style::default().fg(theme.work_meta_fg.into()).bg(panel_bg),
                        ),
                        (
                            "Off ".into(),
                            Style::default().fg(theme.work_title_fg.into()).bg(panel_bg),
                        ),
                    ],
                    RegionHover::SurfaceLiftForeground,
                    RegionFocus::AccentInverted,
                    InlineControlAction::ToggleConfirm {
                        ctrl_idx,
                        field_idx,
                    },
                );
            }
            b.finish_line(spans);
        }
        PreviewFieldKind::SingleSelect { options, .. } => {
            let chosen = current.as_str().unwrap_or("");
            let max_opt_w = value_avail.saturating_sub(4).clamp(3, 24);
            let mut on_row = 0usize;
            for (opt_idx, opt) in options.iter().enumerate() {
                let selected = opt == chosen;
                let glyph_part = if selected { " ● " } else { " ○ " };
                let opt_label = truncate_display(opt, max_opt_w);
                let chip_w = glyph_part.width() + opt_label.width() + 1;
                let gap = if on_row > 0 { 1 } else { 0 };
                if on_row > 0 && col + gap + chip_w > content_end {
                    b.finish_line(spans);
                    spans = b.body_rail_prefix();
                    col = LEFT_GUTTER_COLS;
                    RowBuilder::push_text(
                        &mut col,
                        &mut spans,
                        " ".repeat(value_col - LEFT_GUTTER_COLS),
                        Style::default().bg(bg),
                    );
                    on_row = 0;
                }
                if on_row > 0 {
                    RowBuilder::push_text(
                        &mut col,
                        &mut spans,
                        " ".into(),
                        Style::default().bg(bg),
                    );
                }
                let row = b.lines.len() as u32;
                if selected {
                    let chip_bg = selected_accent_bg(theme);
                    let style = Style::default()
                        .fg(theme.accent.into())
                        .bg(chip_bg)
                        .add_modifier(Modifier::BOLD);
                    b.push_region_parts(
                        row,
                        &mut col,
                        &mut spans,
                        &[(format!("{glyph_part}{opt_label} "), style)],
                        RegionHover::CustomBg(selected_accent_hover_bg(theme)),
                        RegionFocus::AccentInverted,
                        InlineControlAction::SelectSingle {
                            ctrl_idx,
                            field_idx,
                            opt_idx,
                        },
                    );
                } else {
                    let panel_bg: Color = theme.panel_bg.into();
                    b.push_region_parts(
                        row,
                        &mut col,
                        &mut spans,
                        &[
                            (
                                glyph_part.into(),
                                Style::default().fg(theme.work_meta_fg.into()).bg(panel_bg),
                            ),
                            (
                                format!("{opt_label} "),
                                Style::default().fg(theme.work_title_fg.into()).bg(panel_bg),
                            ),
                        ],
                        RegionHover::SurfaceLiftForeground,
                        RegionFocus::AccentInverted,
                        InlineControlAction::SelectSingle {
                            ctrl_idx,
                            field_idx,
                            opt_idx,
                        },
                    );
                }
                on_row += 1;
            }
            b.finish_line(spans);
        }
        PreviewFieldKind::MultiSelect { options, .. } => {
            let selected_list: Vec<&str> = current
                .as_array()
                .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect())
                .unwrap_or_default();
            let max_opt_w = value_avail.saturating_sub(4).clamp(3, 24);
            let mut on_row = 0usize;
            for (opt_idx, opt) in options.iter().enumerate() {
                let active = selected_list.contains(&opt.as_str());
                let glyph_part = if active { " ✓ " } else { " □ " };
                let opt_label = truncate_display(opt, max_opt_w);
                let chip_w = glyph_part.width() + opt_label.width() + 1;
                let gap = if on_row > 0 { 1 } else { 0 };
                if on_row > 0 && col + gap + chip_w > content_end {
                    b.finish_line(spans);
                    spans = b.body_rail_prefix();
                    col = LEFT_GUTTER_COLS;
                    RowBuilder::push_text(
                        &mut col,
                        &mut spans,
                        " ".repeat(value_col - LEFT_GUTTER_COLS),
                        Style::default().bg(bg),
                    );
                    on_row = 0;
                }
                if on_row > 0 {
                    RowBuilder::push_text(
                        &mut col,
                        &mut spans,
                        " ".into(),
                        Style::default().bg(bg),
                    );
                }
                let row = b.lines.len() as u32;
                if active {
                    let chip_bg = selected_accent_bg(theme);
                    let style = Style::default()
                        .fg(theme.accent.into())
                        .bg(chip_bg)
                        .add_modifier(Modifier::BOLD);
                    b.push_region_parts(
                        row,
                        &mut col,
                        &mut spans,
                        &[(format!("{glyph_part}{opt_label} "), style)],
                        RegionHover::CustomBg(selected_accent_hover_bg(theme)),
                        RegionFocus::AccentInverted,
                        InlineControlAction::ToggleMulti {
                            ctrl_idx,
                            field_idx,
                            opt_idx,
                        },
                    );
                } else {
                    let panel_bg: Color = theme.panel_bg.into();
                    b.push_region_parts(
                        row,
                        &mut col,
                        &mut spans,
                        &[
                            (
                                glyph_part.into(),
                                Style::default().fg(theme.work_meta_fg.into()).bg(panel_bg),
                            ),
                            (
                                format!("{opt_label} "),
                                Style::default().fg(theme.work_title_fg.into()).bg(panel_bg),
                            ),
                        ],
                        RegionHover::SurfaceLiftForeground,
                        RegionFocus::AccentInverted,
                        InlineControlAction::ToggleMulti {
                            ctrl_idx,
                            field_idx,
                            opt_idx,
                        },
                    );
                }
                on_row += 1;
            }
            b.finish_line(spans);
        }
        PreviewFieldKind::Number { min, max, .. } => {
            let val = current.as_f64().unwrap_or_else(|| min.unwrap_or(0.0));
            let row = b.lines.len() as u32;
            let step_style = Style::default()
                .fg(theme.work_action_fg.into())
                .bg(theme.panel_bg.into());

            b.push_region_parts(
                row,
                &mut col,
                &mut spans,
                &[(" − ".into(), step_style)],
                RegionHover::SurfaceLift,
                RegionFocus::AccentInverted,
                InlineControlAction::StepNumber {
                    ctrl_idx,
                    field_idx,
                    delta_sign: -1,
                },
            );

            let discrete = discrete_integer_scale(*min, *max);
            let readout = if let Some((lo, count)) = discrete
                && (lo == 0 || lo == 1)
            {
                let hi = lo + count as i64 - 1;
                format!(" {} / {} ", format_number_display(val), hi)
            } else {
                format!(" {} ", format_number_display(val))
            };
            RowBuilder::push_text(
                &mut col,
                &mut spans,
                readout,
                Style::default()
                    .fg(theme.heading.into())
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            );

            b.push_region_parts(
                row,
                &mut col,
                &mut spans,
                &[(" + ".into(), step_style)],
                RegionHover::SurfaceLift,
                RegionFocus::AccentInverted,
                InlineControlAction::StepNumber {
                    ctrl_idx,
                    field_idx,
                    delta_sign: 1,
                },
            );

            if let Some((lo, count)) = discrete {
                let pips_w = count.saturating_mul(2).saturating_sub(1);
                if col + 2 + pips_w <= content_end {
                    RowBuilder::push_text(
                        &mut col,
                        &mut spans,
                        "  ".into(),
                        Style::default().bg(bg),
                    );
                    push_discrete_pips(
                        b, row, &mut col, &mut spans, ctrl_idx, field_idx, lo, count, val,
                    );
                } else if value_avail >= pips_w {
                    b.finish_line(spans);
                    spans = b.body_rail_prefix();
                    col = LEFT_GUTTER_COLS;
                    RowBuilder::push_text(
                        &mut col,
                        &mut spans,
                        " ".repeat(value_col - LEFT_GUTTER_COLS),
                        Style::default().bg(bg),
                    );
                    let pip_row = b.lines.len() as u32;
                    push_discrete_pips(
                        b, pip_row, &mut col, &mut spans, ctrl_idx, field_idx, lo, count, val,
                    );
                }
            } else if let (Some(lo), Some(hi)) = (*min, *max)
                && hi > lo
            {
                let rem = content_end.saturating_sub(col + 2);
                if rem >= 8 {
                    let gauge_w = rem.min(12);
                    let ratio = ((val - lo) / (hi - lo)).clamp(0.0, 1.0);
                    let filled = ((ratio * gauge_w as f64).round() as usize).min(gauge_w);
                    RowBuilder::push_text(
                        &mut col,
                        &mut spans,
                        "  ".into(),
                        Style::default().bg(bg),
                    );
                    if filled > 0 {
                        RowBuilder::push_text(
                            &mut col,
                            &mut spans,
                            "━".repeat(filled),
                            Style::default().fg(theme.accent.into()).bg(bg),
                        );
                    }
                    if filled < gauge_w {
                        RowBuilder::push_text(
                            &mut col,
                            &mut spans,
                            "─".repeat(gauge_w - filled),
                            Style::default().fg(theme.work_boundary_fg.into()).bg(bg),
                        );
                    }
                }
            }
            b.finish_line(spans);
        }
        PreviewFieldKind::Text { placeholder, .. } => {
            let text_val = current.as_str().unwrap_or("");
            let prefix = " ✎ ";
            let overhead = prefix.width() + 1;
            let avail = value_avail.saturating_sub(overhead).max(4);
            let (display, fg) = if text_val.trim().is_empty() {
                (
                    truncate_display(placeholder.as_deref().unwrap_or("click to edit…"), avail),
                    Color::from(theme.work_meta_fg),
                )
            } else {
                (
                    truncate_display(text_val, avail),
                    Color::from(theme.work_action_fg),
                )
            };
            let row = b.lines.len() as u32;
            let panel_bg: Color = theme.panel_bg.into();
            b.push_region_parts(
                row,
                &mut col,
                &mut spans,
                &[
                    (
                        prefix.to_owned(),
                        Style::default().fg(theme.accent.into()).bg(panel_bg),
                    ),
                    (format!("{display} "), Style::default().fg(fg).bg(panel_bg)),
                ],
                RegionHover::SurfaceLift,
                RegionFocus::AccentInverted,
                InlineControlAction::EditText {
                    ctrl_idx,
                    field_idx,
                },
            );
            b.finish_line(spans);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn push_discrete_pips(
    b: &mut RowBuilder<'_>,
    row: u32,
    col: &mut usize,
    spans: &mut Vec<Span<'static>>,
    ctrl_idx: usize,
    field_idx: usize,
    lo: i64,
    count: usize,
    val: f64,
) {
    let theme = b.theme;
    let bg = b.surface_bg;
    for step_idx in 0..count {
        if step_idx > 0 {
            RowBuilder::push_text(col, spans, " ".into(), Style::default().bg(bg));
        }
        let pip_val = lo + step_idx as i64;
        let filled = (pip_val as f64) <= val + 1e-9;
        let (glyph, fg) = if filled {
            ("●", Color::from(theme.accent))
        } else {
            ("○", Color::from(theme.work_boundary_fg))
        };
        b.push_region_parts(
            row,
            col,
            spans,
            &[(glyph.into(), Style::default().fg(fg).bg(bg))],
            RegionHover::PipAccent,
            RegionFocus::AccentInverted,
            InlineControlAction::SetNumber {
                ctrl_idx,
                field_idx,
                step_idx,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atman_runtime::preview_store::{parse_preview_controls, parse_preview_widgets};

    fn rich_card_spec(kind: &str) -> InteractiveCardSpec {
        InteractiveCardSpec {
            project_id: Some("p".into()),
            topic_id: "microapp-demo2".into(),
            block_id: Some("b1".into()),
            call_id: None,
            title: "Microapp Demo v2".into(),
            kind: kind.into(),
            widgets: parse_preview_widgets(&serde_json::json!([
                {
                    "kind": "kpi",
                    "title": "链路状态",
                    "items": [
                        { "label": "渲染模式", "value": "内联卡片", "tone": "accent" },
                        { "label": "通道", "value": "preview_interaction", "tone": "success" },
                        { "label": "延迟", "value": "14ms", "tone": "neutral", "note": "P99" }
                    ]
                },
                {
                    "kind": "progress",
                    "label": "验收进度",
                    "value": 75,
                    "max": 100,
                    "tone": "accent",
                    "note": "3/4 完成"
                },
                {
                    "kind": "checklist",
                    "title": "待验项",
                    "items": [
                        { "label": "内联卡片渲染正常", "status": "done" },
                        { "label": "点击交互测试中", "status": "running", "note": "等待反馈" },
                        { "label": "边界告警验证", "status": "warn" },
                        { "label": "异常回执校验", "status": "error" },
                        { "label": "提交评分验证", "status": "pending" }
                    ]
                }
            ]))
            .unwrap(),
            controls: parse_preview_controls(&serde_json::json!([
                { "action": "ping", "label": "Ping v2（零字段）" },
                {
                    "action": "submit_rating",
                    "label": "提交评分",
                    "fields": [
                        {
                            "name": "verdict",
                            "prompt": "内联卡片怎么样",
                            "kind": "single_select",
                            "options": ["渲染正常", "排版有问题", "交互无响应"],
                            "default": "渲染正常"
                        },
                        {
                            "name": "score",
                            "prompt": "评分",
                            "kind": "number",
                            "min": 1,
                            "max": 5,
                            "default": 3
                        },
                        {
                            "name": "temp",
                            "prompt": "温度",
                            "kind": "number",
                            "min": 0.0,
                            "max": 2.0,
                            "default": 0.7
                        },
                        {
                            "name": "tags",
                            "prompt": "标签",
                            "kind": "multi_select",
                            "options": ["gpu", "mac", "linux"]
                        },
                        {
                            "name": "canary",
                            "prompt": "灰度发布",
                            "kind": "confirm",
                            "default": true
                        },
                        {
                            "name": "note",
                            "prompt": "备注",
                            "kind": "text",
                            "required": false,
                            "placeholder": "可选补充说明"
                        }
                    ]
                }
            ]))
            .unwrap(),
        }
    }

    fn line_text(line: &Line<'_>) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn renders_atman_grade_card_across_dark_and_light_widths_with_exact_estimate_and_hitboxes() {
        let spec = rich_card_spec("markdown");

        for theme in Theme::test_modes() {
            theme.with(|| {
                for width in [44u16, 64u16, 80u16, 100u16, 120u16] {
                    let (lines, regions) =
                        render_interactive_card(&spec, &RenderCtx::empty(), 3, width);
                    assert_eq!(
                        lines.len() as u32,
                        estimated_rows(&spec, width),
                        "exact estimate mismatch at width {width} ({:?})",
                        theme.mode
                    );
                    assert!(!regions.is_empty());

                    // Top & bottom surface rows + outer blank gap.
                    let card_rows = lines.len() - 1;
                    assert!(
                        line_text(&lines[lines.len() - 1]).is_empty(),
                        "expected outer blank Line::default() after card"
                    );
                    assert!(
                        line_text(&lines[0]).starts_with("▎  ")
                            && line_text(&lines[0])
                                .trim_start_matches('▎')
                                .trim()
                                .is_empty(),
                        "expected top blank surface row with left rail"
                    );
                    assert!(
                        line_text(&lines[card_rows - 1]).starts_with("▎  ")
                            && line_text(&lines[card_rows - 1])
                                .trim_start_matches('▎')
                                .trim()
                                .is_empty(),
                        "expected bottom blank surface row with left rail"
                    );

                    // Header hides noisy `markdown` badge and shares the continuous refined left rail.
                    let header = &lines[1];
                    let header_str = line_text(header);
                    assert!(header_str.contains("▣  Microapp Demo v2"));
                    assert!(!header_str.contains("markdown"));
                    let expected_rail = Some(theme.work_bg.lerp(theme.accent, 0.68));
                    assert_eq!(header.spans[0].style.fg, expected_rail);
                    assert_eq!(lines[0].spans[0].style.fg, expected_rail);

                    // Every card row matches exact panel width and begins with left rail.
                    for (row_idx, line) in lines[..card_rows].iter().enumerate() {
                        let text = line_text(line);
                        assert!(
                            text.starts_with('▎'),
                            "row {row_idx} at width {width} missing left rail: {text:?}"
                        );
                        assert_eq!(
                            text.width(),
                            usize::from(width),
                            "row {row_idx} at width {width} overflowed or underfilled: {text:?}"
                        );
                    }

                    // Progress uses hairline glyphs (━ / ─) and never heavy blocks (█ / ░).
                    let all_text: String =
                        lines.iter().map(line_text).collect::<Vec<_>>().join("\n");
                    assert!(all_text.contains('━'));
                    assert!(all_text.contains('─'));
                    assert!(!all_text.contains('█'));
                    assert!(!all_text.contains('░'));

                    // Discrete rating (1..=5) emits `3 / 5` + 5 clickable pip regions.
                    assert!(all_text.contains("3 / 5"));
                    let pip_count = regions
                        .iter()
                        .filter(|r| {
                            matches!(
                                InlineControlAction::parse(&r.path_key),
                                Some(InlineControlAction::SetNumber {
                                    ctrl_idx: 1,
                                    field_idx: 1,
                                    ..
                                })
                            )
                        })
                        .count();
                    assert_eq!(pip_count, 5, "expected 5 rating pips at width {width}");

                    // Continuous temp (0.0..=2.0) does NOT emit SetNumber pips and renders hairline bar on wide widths.
                    let temp_pip_count = regions
                        .iter()
                        .filter(|r| {
                            matches!(
                                InlineControlAction::parse(&r.path_key),
                                Some(InlineControlAction::SetNumber {
                                    ctrl_idx: 1,
                                    field_idx: 2,
                                    ..
                                })
                            )
                        })
                        .count();
                    assert_eq!(temp_pip_count, 0);
                    assert!(all_text.contains(" 0.7 "));

                    // All regions strictly in-bounds and non-overlapping.
                    for (i, a) in regions.iter().enumerate() {
                        assert_eq!(a.panel_item_index, 3);
                        assert!(
                            a.col_start >= LEFT_GUTTER_COLS as u16,
                            "region starts inside left gutter at width {width}: {a:?}"
                        );
                        assert!(a.col_start < a.col_end, "empty region: {a:?}");
                        assert!(a.col_end <= width, "region exceeds width {width}: {a:?}");
                        assert!((a.end_row as usize) <= card_rows);
                        for b in &regions[i + 1..] {
                            if a.start_row == b.start_row {
                                assert!(
                                    a.col_end <= b.col_start || b.col_end <= a.col_start,
                                    "overlapping regions at width {width}: {a:?} vs {b:?}"
                                );
                            }
                        }
                    }
                }
            });
        }
    }

    #[test]
    fn non_markdown_kind_displays_format_badge_and_cjk_labels_align_to_single_value_column() {
        let spec = rich_card_spec("html");
        let (lines, regions) = render_interactive_card(&spec, &RenderCtx::empty(), 0, 100);
        let header_str = line_text(&lines[1]);
        assert!(header_str.contains("html"));

        // All form fields share the exact same aligned value column (3 gutter + 14 CJK prompt + 2 gap = 19).
        let verdict_first_chip = regions
            .iter()
            .find(|r| {
                InlineControlAction::parse(&r.path_key)
                    == Some(InlineControlAction::SelectSingle {
                        ctrl_idx: 1,
                        field_idx: 0,
                        opt_idx: 0,
                    })
            })
            .unwrap();
        let score_dec = regions
            .iter()
            .find(|r| {
                InlineControlAction::parse(&r.path_key)
                    == Some(InlineControlAction::StepNumber {
                        ctrl_idx: 1,
                        field_idx: 1,
                        delta_sign: -1,
                    })
            })
            .unwrap();
        let temp_dec = regions
            .iter()
            .find(|r| {
                InlineControlAction::parse(&r.path_key)
                    == Some(InlineControlAction::StepNumber {
                        ctrl_idx: 1,
                        field_idx: 2,
                        delta_sign: -1,
                    })
            })
            .unwrap();
        let canary_toggle = regions
            .iter()
            .find(|r| {
                InlineControlAction::parse(&r.path_key)
                    == Some(InlineControlAction::ToggleConfirm {
                        ctrl_idx: 1,
                        field_idx: 4,
                    })
            })
            .unwrap();
        let note_edit = regions
            .iter()
            .find(|r| {
                InlineControlAction::parse(&r.path_key)
                    == Some(InlineControlAction::EditText {
                        ctrl_idx: 1,
                        field_idx: 5,
                    })
            })
            .unwrap();

        assert_eq!(verdict_first_chip.col_start, 19);
        assert_eq!(score_dec.col_start, 19);
        assert_eq!(temp_dec.col_start, 19);
        assert_eq!(canary_toggle.col_start, 19);
        assert_eq!(note_edit.col_start, 19);
    }

    #[test]
    fn renders_per_control_status_badges_next_to_each_button_independently() {
        let spec = rich_card_spec("markdown");
        let mut store = InlineWidgetStore::default();
        let card_key = spec.card_key();
        store.mark_sent(card_key.clone(), 0, "ping".into());
        store.mark_failed(card_key, 1, "submit_rating".into(), "rate limited".into());

        for theme in Theme::test_modes() {
            theme.with(|| {
                let (lines, regions) = render_interactive_card_with_state(
                    &spec,
                    &RenderCtx::empty(),
                    0,
                    90,
                    &store,
                    None,
                );
                let quick_region = regions
                    .iter()
                    .find(|r| {
                        InlineControlAction::parse(&r.path_key)
                            == Some(InlineControlAction::QuickSubmit { ctrl_idx: 0 })
                    })
                    .unwrap();
                let submit_region = regions
                    .iter()
                    .find(|r| {
                        InlineControlAction::parse(&r.path_key)
                            == Some(InlineControlAction::SubmitForm { ctrl_idx: 1 })
                    })
                    .unwrap();

                let quick_line = line_text(&lines[quick_region.start_row as usize]);
                let submit_line = line_text(&lines[submit_region.start_row as usize]);
                assert!(
                    quick_line.contains("Ping v2") && quick_line.contains("✓ sent"),
                    "quick button line missing own sent badge: {quick_line:?}"
                );
                assert!(
                    !quick_line.contains("rate limited"),
                    "quick button line leaked form error: {quick_line:?}"
                );
                assert!(
                    submit_line.contains("提交评分") && submit_line.contains("✗ rate limited"),
                    "submit CTA line missing own error badge: {submit_line:?}"
                );
                assert!(
                    !submit_line.contains("✓ sent"),
                    "submit CTA line leaked quick button status: {submit_line:?}"
                );

                // Primary Submit CTA uses solid accent fill + contrasting foreground in both themes.
                let cta_span = lines[submit_region.start_row as usize]
                    .spans
                    .iter()
                    .find(|s| s.content.contains("提交评分"))
                    .unwrap();
                assert_eq!(cta_span.style.bg, Some(Color::from(theme.accent)));
                assert_eq!(cta_span.style.fg, Some(primary_cta_fg(theme)));
            });
        }
    }

    #[test]
    fn renders_multi_tab_forms_and_distinct_hover_focus_states_in_dark_and_light() {
        let controls = parse_preview_controls(&serde_json::json!([
            {
                "action": "tab_a",
                "label": "Basic Config",
                "fields": [
                    { "name": "env", "kind": "single_select", "options": ["dev", "prod"], "default": "dev" }
                ]
            },
            {
                "action": "tab_b",
                "label": "Advanced Options",
                "fields": [
                    { "name": "retries", "kind": "number", "min": 1, "max": 5, "default": 2 }
                ]
            }
        ]))
        .unwrap();
        let spec = InteractiveCardSpec {
            project_id: Some("p".into()),
            topic_id: "tabs".into(),
            block_id: Some("b_tabs".into()),
            call_id: None,
            title: "Multi Form".into(),
            kind: "markdown".into(),
            widgets: Vec::new(),
            controls,
        };
        let mut store = InlineWidgetStore::default();
        store.select_tab(&spec, 1);

        let submit_key = InlineControlAction::SubmitForm { ctrl_idx: 1 }.to_region_key();
        let pip_key = InlineControlAction::SetNumber {
            ctrl_idx: 1,
            field_idx: 0,
            step_idx: 4,
        }
        .to_region_key();

        for theme in Theme::test_modes() {
            theme.with(|| {
                // Verify focused primary CTA uses unmistakable focus fill distinct from normal accent bg.
                let focused = (0usize, submit_key.clone());
                let hovered = (0usize, pip_key.clone());
                let mut ctx = RenderCtx::empty();
                ctx.hovered_output_node = Some(&hovered);
                let (lines, regions) =
                    render_interactive_card_with_state(&spec, &ctx, 0, 80, &store, Some(&focused));
                let submit_region = regions.iter().find(|r| r.path_key == submit_key).unwrap();
                let cta_span = lines[submit_region.start_row as usize]
                    .spans
                    .iter()
                    .find(|s| s.content.contains("Advanced Options"))
                    .unwrap();
                assert_eq!(cta_span.style.bg, Some(Color::from(theme.work_action_fg)));
                assert_eq!(cta_span.style.fg, Some(primary_cta_fg(theme)));

                // Verify hovered pip receives hover background and accent bold highlight.
                let pip_region = regions.iter().find(|r| r.path_key == pip_key).unwrap();
                let pip_line = &lines[pip_region.start_row as usize];
                assert!(pip_line.spans.iter().any(|s| {
                    s.content == "○"
                        && s.style.bg == Some(Color::from(theme.work_hover_bg))
                        && s.style.fg == Some(Color::from(theme.accent))
                }));

                // Verify both tabs exist as clickable regions even at narrow width 44.
                let (narrow_lines, narrow_regions) = render_interactive_card_with_state(
                    &spec,
                    &RenderCtx::empty(),
                    0,
                    44,
                    &store,
                    None,
                );
                assert!(
                    narrow_regions
                        .iter()
                        .any(|r| InlineControlAction::parse(&r.path_key)
                            == Some(InlineControlAction::SelectTab { ctrl_idx: 0 }))
                );
                assert!(
                    narrow_regions
                        .iter()
                        .any(|r| InlineControlAction::parse(&r.path_key)
                            == Some(InlineControlAction::SelectTab { ctrl_idx: 1 }))
                );
                for line in &narrow_lines[..narrow_lines.len() - 1] {
                    assert_eq!(line_text(line).width(), 44);
                }
            });
        }
    }

    #[test]
    fn widget_only_card_omits_controls_chrome_and_trailing_hairline() {
        let spec = InteractiveCardSpec {
            project_id: None,
            topic_id: "status".into(),
            block_id: None,
            call_id: Some("call_1".into()),
            title: "Build Status".into(),
            kind: "markdown".into(),
            widgets: parse_preview_widgets(&serde_json::json!([
                { "kind": "progress", "label": "Compile", "value": 100, "max": 100, "tone": "success" }
            ]))
            .unwrap(),
            controls: Vec::new(),
        };
        let (lines, regions) = render_interactive_card(&spec, &RenderCtx::empty(), 0, 80);
        assert!(regions.is_empty());
        assert_eq!(lines.len() as u32, estimated_rows(&spec, 80));
        // Rows: [0: top pad, 1: header, 2: hairline, 3: progress, 4: bottom pad, 5: outer blank]
        assert_eq!(lines.len(), 6);
        assert!(!line_text(&lines[1]).contains("Form"));
        assert!(!line_text(&lines[1]).contains("markdown"));
    }

    #[test]
    fn narrow_width_wraps_status_badges_and_sanitizes_control_chars() {
        let spec = InteractiveCardSpec {
            project_id: Some("p".into()),
            topic_id: "narrow".into(),
            block_id: Some("b_narrow".into()),
            call_id: None,
            title: "Narrow\nCard\tTitle".into(),
            kind: "markdown".into(),
            widgets: Vec::new(),
            controls: parse_preview_controls(&serde_json::json!([
                {
                    "action": "quick_long",
                    "label": "Run Extremely Long Quick Verification Action"
                },
                {
                    "action": "submit_long",
                    "label": "Confirm & Publish Production Release Bundle",
                    "fields": [
                        { "name": "ok", "kind": "confirm", "default": true }
                    ]
                }
            ]))
            .unwrap(),
        };
        let mut store = InlineWidgetStore::default();
        store.mark_failed(
            spec.card_key(),
            0,
            "quick_long".into(),
            "quick\nerror\ttext".into(),
        );
        store.mark_failed(
            spec.card_key(),
            1,
            "submit_long".into(),
            "rate limit\r\nexceeded".into(),
        );

        let (lines, regions) =
            render_interactive_card_with_state(&spec, &RenderCtx::empty(), 0, 44, &store, None);
        let card_rows = lines.len() - 1;
        for (idx, line) in lines[..card_rows].iter().enumerate() {
            let text = line_text(line);
            assert_eq!(text.width(), 44, "row {idx} width mismatch: {text:?}");
            assert!(
                !text.contains('\n') && !text.contains('\r') && !text.contains('\t'),
                "row {idx} contains unsanitized control char: {text:?}"
            );
        }
        let all_text: String = lines.iter().map(line_text).collect::<Vec<_>>().join("\n");
        assert!(
            all_text.contains("✗ quick error text"),
            "quick error badge vanished at width 44:\n{all_text}"
        );
        assert!(
            all_text.contains("✗ rate limit exceeded"),
            "submit CTA error badge vanished at width 44:\n{all_text}"
        );
        for r in &regions {
            assert!(r.col_end <= 44);
            assert!((r.end_row as usize) <= card_rows);
        }
    }

    #[test]
    fn negative_and_offset_integer_number_ranges_render_accurately() {
        let spec = InteractiveCardSpec {
            project_id: Some("p".into()),
            topic_id: "ranges".into(),
            block_id: Some("b_ranges".into()),
            call_id: None,
            title: "Numeric Ranges".into(),
            kind: "markdown".into(),
            widgets: Vec::new(),
            controls: parse_preview_controls(&serde_json::json!([
                {
                    "action": "apply",
                    "label": "Apply",
                    "fields": [
                        { "name": "bias", "prompt": "Bias", "kind": "number", "min": -3, "max": 3, "default": -2 },
                        { "name": "tier", "prompt": "Tier", "kind": "number", "min": 5, "max": 10, "default": 6 }
                    ]
                }
            ]))
            .unwrap(),
        };
        let (lines, regions) = render_interactive_card(&spec, &RenderCtx::empty(), 0, 80);
        let all_text: String = lines.iter().map(line_text).collect::<Vec<_>>().join("\n");

        // Negative range -3..=3 uses hairline gauge without discrete pips or `/ 3`.
        assert!(all_text.contains(" -2 "), "missing -2 readout:\n{all_text}");
        assert!(
            !all_text.contains("-2 / 3"),
            "negative range must not render / 3:\n{all_text}"
        );
        let bias_pips = regions
            .iter()
            .filter(|r| {
                matches!(
                    InlineControlAction::parse(&r.path_key),
                    Some(InlineControlAction::SetNumber {
                        ctrl_idx: 0,
                        field_idx: 0,
                        ..
                    })
                )
            })
            .count();
        assert_eq!(bias_pips, 0);

        // Positive offset scale 5..=10 emits 6 pips and omits misleading `/ 10` readout.
        assert!(all_text.contains(" 6 "), "missing 6 readout:\n{all_text}");
        assert!(
            !all_text.contains("6 / 10"),
            "offset range 5..=10 must not render 6 / 10:\n{all_text}"
        );
        let tier_pips = regions
            .iter()
            .filter(|r| {
                matches!(
                    InlineControlAction::parse(&r.path_key),
                    Some(InlineControlAction::SetNumber {
                        ctrl_idx: 0,
                        field_idx: 1,
                        ..
                    })
                )
            })
            .count();
        assert_eq!(tier_pips, 6);
    }

    #[test]
    fn progress_widget_scales_bar_cleanly_at_extreme_narrow_widths() {
        let spec = InteractiveCardSpec {
            project_id: None,
            topic_id: "progress".into(),
            block_id: None,
            call_id: Some("call_prog".into()),
            title: "Build Progress".into(),
            kind: "markdown".into(),
            widgets: parse_preview_widgets(&serde_json::json!([
                {
                    "kind": "progress",
                    "label": "Compiling Workspace Crates",
                    "value": 65,
                    "max": 100,
                    "tone": "accent",
                    "note": "13/20 done"
                }
            ]))
            .unwrap(),
            controls: Vec::new(),
        };
        for width in 20u16..=25u16 {
            let (lines, _) = render_interactive_card(&spec, &RenderCtx::empty(), 0, width);
            let card_rows = lines.len() - 1;
            for (idx, line) in lines[..card_rows].iter().enumerate() {
                let text = line_text(line);
                assert_eq!(
                    text.width(),
                    usize::from(width),
                    "extreme narrow width {width} row {idx} overflowed: {text:?}"
                );
            }
        }
    }
}
