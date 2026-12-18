//! Native document-stream renderer for `OutputItem::InteractiveCard`.
//!
//! Renders declarative widgets (`kpi`, `progress`, `checklist`) and interactive preview controls
//! directly inside the TUI transcript with exact non-overlapping `NodeRegion` hitboxes and
//! Atman's flat surface aesthetic (left accent rail, subtle hover/focus contrast, zero box noise).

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
    format_number_display,
};
use crate::theme::Theme;

fn tone_color(theme: Theme, tone: PreviewWidgetTone) -> Color {
    match tone {
        PreviewWidgetTone::Neutral => theme.work_action_fg.into(),
        PreviewWidgetTone::Accent => theme.accent.into(),
        PreviewWidgetTone::Success => theme.success.into(),
        PreviewWidgetTone::Warn => theme.warn.into(),
        PreviewWidgetTone::Error => theme.error.into(),
    }
}

fn truncate_display(text: &str, max_cols: usize) -> String {
    if max_cols == 0 {
        return String::new();
    }
    if text.width() <= max_cols {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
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

fn gauge_bar(ratio: f64, width: usize) -> String {
    let clamped = ratio.clamp(0.0, 1.0);
    let filled = ((clamped * width as f64).round() as usize).min(width);
    let mut s = String::with_capacity(width * 3);
    for _ in 0..filled {
        s.push('█');
    }
    for _ in filled..width {
        s.push('░');
    }
    s
}

struct RowBuilder<'a> {
    theme: Theme,
    width: usize,
    surface_bg: Color,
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
            item_index,
            hovered_key,
            focused_key,
            lines: Vec::new(),
            regions: Vec::new(),
        }
    }

    fn is_hovered(&self, key: &str) -> bool {
        self.hovered_key == Some(key)
    }

    fn is_focused(&self, key: &str) -> bool {
        self.focused_key == Some(key)
    }

    fn rail_prefix(&self) -> Vec<Span<'static>> {
        vec![
            Span::styled(
                "▎",
                Style::default()
                    .fg(self.theme.accent.into())
                    .bg(self.surface_bg),
            ),
            Span::styled(" ", Style::default().bg(self.surface_bg)),
        ]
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

    fn push_region_span(
        &mut self,
        row: u32,
        col: &mut usize,
        spans: &mut Vec<Span<'static>>,
        text: String,
        style: Style,
        action: InlineControlAction,
    ) {
        let key = action.to_region_key();
        let focused = self.is_focused(&key);
        let hovered = self.is_hovered(&key);
        let effective = if focused {
            style
                .fg(self.theme.work_bg.into())
                .bg(self.theme.accent.into())
                .add_modifier(Modifier::BOLD)
        } else if hovered {
            style.bg(self.theme.work_hover_bg.into())
        } else {
            style
        };
        let w = text.width();
        let start = (*col).min(u16::MAX as usize) as u16;
        let end = (*col + w).min(u16::MAX as usize) as u16;
        spans.push(Span::styled(text, effective));
        self.regions.push(NodeRegion {
            panel_item_index: self.item_index,
            path_key: key,
            start_row: row,
            end_row: row.saturating_add(1),
            col_start: start,
            col_end: end,
        });
        *col += w;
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
    let inner_width = b.width.saturating_sub(3);
    let bg = b.surface_bg;

    // 1. Header row: `▎ ▣ <title>  <kind>   [ Form ↗ ]`
    {
        let row = b.lines.len() as u32;
        let mut spans = b.rail_prefix();
        let mut col = 2usize;
        let form_btn = if !spec.controls.is_empty() {
            " Form ↗ "
        } else {
            ""
        };
        let badge = format!(" {}", spec.kind);
        let reserved = 2
            + badge.width()
            + if form_btn.is_empty() {
                0
            } else {
                form_btn.width() + 2
            };
        let title_budget = inner_width.saturating_sub(reserved).max(8);
        let title = truncate_display(&spec.title, title_budget);

        RowBuilder::push_text(
            &mut col,
            &mut spans,
            "▣ ".into(),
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
        RowBuilder::push_text(
            &mut col,
            &mut spans,
            badge,
            Style::default().fg(theme.meta_fg.into()).bg(bg),
        );
        if !form_btn.is_empty() {
            let key_hint = if b.width >= 56 { "Alt+I  " } else { "" };
            let right_w = key_hint.width() + form_btn.width();
            let gap = b.width.saturating_sub(col + right_w + 1).max(2);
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
                    Style::default()
                        .fg(theme.meta_fg.into())
                        .bg(bg)
                        .add_modifier(Modifier::DIM),
                );
            }
            b.push_region_span(
                row,
                &mut col,
                &mut spans,
                form_btn.into(),
                Style::default()
                    .fg(theme.subtle_fg.into())
                    .bg(theme.work_detail_bg.into()),
                InlineControlAction::OpenForm,
            );
        }
        b.finish_line(spans);
    }

    // 2. Declarative widgets (`kpi`, `progress`, `checklist`)
    if !spec.widgets.is_empty() {
        for widget in &spec.widgets {
            match widget {
                PreviewWidgetSpec::Kpi { title, items } => {
                    if let Some(t) = title {
                        let mut spans = b.rail_prefix();
                        let mut col = 2usize;
                        RowBuilder::push_text(
                            &mut col,
                            &mut spans,
                            truncate_display(t, inner_width),
                            Style::default().fg(theme.meta_fg.into()).bg(bg),
                        );
                        b.finish_line(spans);
                    }
                    let mut spans = b.rail_prefix();
                    let mut col = 2usize;
                    let mut on_row = 0usize;
                    for item in items {
                        let note_str = item
                            .note
                            .as_deref()
                            .map(|n| format!(" ({n})"))
                            .unwrap_or_default();
                        let entry_w =
                            item.label.width() + 1 + item.value.width() + note_str.width();
                        let sep_w = if on_row > 0 { 3 } else { 0 };
                        if on_row > 0 && col + sep_w + entry_w > b.width.saturating_sub(1) {
                            b.finish_line(spans);
                            spans = b.rail_prefix();
                            col = 2;
                            on_row = 0;
                        }
                        if on_row > 0 {
                            RowBuilder::push_text(
                                &mut col,
                                &mut spans,
                                " · ".into(),
                                Style::default().fg(theme.work_boundary_fg.into()).bg(bg),
                            );
                        }
                        RowBuilder::push_text(
                            &mut col,
                            &mut spans,
                            format!("{} ", item.label),
                            Style::default().fg(theme.subtle_fg.into()).bg(bg),
                        );
                        RowBuilder::push_text(
                            &mut col,
                            &mut spans,
                            item.value.clone(),
                            Style::default()
                                .fg(tone_color(theme, item.tone))
                                .bg(bg)
                                .add_modifier(Modifier::BOLD),
                        );
                        if !note_str.is_empty() {
                            RowBuilder::push_text(
                                &mut col,
                                &mut spans,
                                note_str,
                                Style::default().fg(theme.meta_fg.into()).bg(bg),
                            );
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
                        .map(|n| format!(" · {n}"))
                        .unwrap_or_default();
                    let bar_w = if inner_width >= 48 { 16 } else { 10 };
                    let label_budget = inner_width
                        .saturating_sub(bar_w + pct.width() + note_part.width() + 3)
                        .max(8);
                    let mut spans = b.rail_prefix();
                    let mut col = 2usize;
                    RowBuilder::push_text(
                        &mut col,
                        &mut spans,
                        format!("{} ", truncate_display(label, label_budget)),
                        Style::default().fg(theme.work_action_fg.into()).bg(bg),
                    );
                    RowBuilder::push_text(
                        &mut col,
                        &mut spans,
                        gauge_bar(ratio, bar_w),
                        Style::default().fg(tone_color(theme, *tone)).bg(bg),
                    );
                    RowBuilder::push_text(
                        &mut col,
                        &mut spans,
                        pct,
                        Style::default()
                            .fg(tone_color(theme, *tone))
                            .bg(bg)
                            .add_modifier(Modifier::BOLD),
                    );
                    if !note_part.is_empty() {
                        let rem = b.width.saturating_sub(col + 1);
                        if rem > 2 {
                            RowBuilder::push_text(
                                &mut col,
                                &mut spans,
                                truncate_display(&note_part, rem),
                                Style::default().fg(theme.meta_fg.into()).bg(bg),
                            );
                        }
                    }
                    b.finish_line(spans);
                }
                PreviewWidgetSpec::Checklist { title, items } => {
                    if let Some(t) = title {
                        let mut spans = b.rail_prefix();
                        let mut col = 2usize;
                        RowBuilder::push_text(
                            &mut col,
                            &mut spans,
                            truncate_display(t, inner_width),
                            Style::default().fg(theme.meta_fg.into()).bg(bg),
                        );
                        b.finish_line(spans);
                    }
                    for item in items {
                        let (glyph, color) = match item.status {
                            PreviewChecklistStatus::Done => ("✓", Color::from(theme.success)),
                            PreviewChecklistStatus::Running => ("◐", Color::from(theme.accent)),
                            PreviewChecklistStatus::Warn => ("!", Color::from(theme.warn)),
                            PreviewChecklistStatus::Error => ("✗", Color::from(theme.error)),
                            PreviewChecklistStatus::Pending => ("○", Color::from(theme.meta_fg)),
                        };
                        let mut spans = b.rail_prefix();
                        let mut col = 2usize;
                        RowBuilder::push_text(
                            &mut col,
                            &mut spans,
                            format!("{glyph} "),
                            Style::default().fg(color).bg(bg),
                        );
                        let note_str = item
                            .note
                            .as_deref()
                            .map(|n| format!(" · {n}"))
                            .unwrap_or_default();
                        let label_budget = inner_width
                            .saturating_sub(2 + note_str.width().min(inner_width / 2))
                            .max(10);
                        RowBuilder::push_text(
                            &mut col,
                            &mut spans,
                            truncate_display(&item.label, label_budget),
                            Style::default().fg(theme.work_action_fg.into()).bg(bg),
                        );
                        if !note_str.is_empty() {
                            let rem = b.width.saturating_sub(col + 1);
                            if rem > 2 {
                                RowBuilder::push_text(
                                    &mut col,
                                    &mut spans,
                                    truncate_display(&note_str, rem),
                                    Style::default().fg(theme.meta_fg.into()).bg(bg),
                                );
                            }
                        }
                        b.finish_line(spans);
                    }
                }
            }
        }
    }

    // 3. Quick action buttons (`fields.is_empty()`)
    let quick_indices = spec.quick_control_indices();
    let card_status = store
        .card_state(&spec.card_key())
        .and_then(|s| s.status.as_ref());
    if !quick_indices.is_empty() {
        let mut spans = b.rail_prefix();
        let mut col = 2usize;
        let mut on_row = 0usize;
        for ctrl_idx in quick_indices {
            let ctrl = &spec.controls[ctrl_idx];
            let sending = matches!(
                card_status,
                Some(InlineSubmitStatus::Sending { action }) if action == &ctrl.action
            );
            let pill = if sending {
                " ⠋ Sending… ".to_owned()
            } else {
                format!(
                    " ▸ {} ",
                    truncate_display(&ctrl.label, inner_width.saturating_sub(6).max(8))
                )
            };
            let gap = if on_row > 0 { 1 } else { 0 };
            if on_row > 0 && col + gap + pill.width() > b.width.saturating_sub(1) {
                b.finish_line(spans);
                spans = b.rail_prefix();
                col = 2;
                on_row = 0;
            }
            if on_row > 0 {
                RowBuilder::push_text(&mut col, &mut spans, " ".into(), Style::default().bg(bg));
            }
            let row = b.lines.len() as u32;
            b.push_region_span(
                row,
                &mut col,
                &mut spans,
                pill,
                Style::default()
                    .fg(theme.accent.into())
                    .bg(theme.work_detail_bg.into())
                    .add_modifier(Modifier::BOLD),
                InlineControlAction::QuickSubmit { ctrl_idx },
            );
            on_row += 1;
        }
        if on_row > 0 {
            b.finish_line(spans);
        }
    }

    // 4. Field-bearing interactive controls (tabs + live inline inputs + submit)
    let form_indices = spec.form_control_indices();
    if let Some(active_ctrl_idx) = store.active_form_ctrl(spec) {
        if form_indices.len() > 1 {
            let row = b.lines.len() as u32;
            let mut spans = b.rail_prefix();
            let mut col = 2usize;
            for (pos, &ctrl_idx) in form_indices.iter().enumerate() {
                if pos > 0 {
                    RowBuilder::push_text(
                        &mut col,
                        &mut spans,
                        " ".into(),
                        Style::default().bg(bg),
                    );
                }
                let ctrl = &spec.controls[ctrl_idx];
                let selected = ctrl_idx == active_ctrl_idx;
                let text = if selected {
                    format!(" ▸ {} ", truncate_display(&ctrl.label, 24))
                } else {
                    format!(" {} ", truncate_display(&ctrl.label, 24))
                };
                if col + text.width() > b.width.saturating_sub(1) {
                    break;
                }
                let style = if selected {
                    Style::default()
                        .fg(theme.accent.into())
                        .bg(theme.work_detail_bg.into())
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(theme.subtle_fg.into()).bg(bg)
                };
                b.push_region_span(
                    row,
                    &mut col,
                    &mut spans,
                    text,
                    style,
                    InlineControlAction::SelectTab { ctrl_idx },
                );
            }
            b.finish_line(spans);
        }

        let ctrl = &spec.controls[active_ctrl_idx];
        for (field_idx, field) in ctrl.fields.iter().enumerate() {
            render_inline_field(&mut b, spec, store, active_ctrl_idx, field_idx, field);
        }

        // Submit button + inline receipt
        let row = b.lines.len() as u32;
        let mut spans = b.rail_prefix();
        let mut col = 2usize;
        let sending = matches!(
            card_status,
            Some(InlineSubmitStatus::Sending { action }) if action == &ctrl.action
        );
        let submit_text = if sending {
            " ⠋ Sending… ".to_owned()
        } else {
            format!(
                " ▸ {} ",
                truncate_display(&ctrl.label, inner_width.saturating_sub(10).max(8))
            )
        };
        b.push_region_span(
            row,
            &mut col,
            &mut spans,
            submit_text,
            Style::default()
                .fg(theme.accent.into())
                .bg(theme.work_detail_bg.into())
                .add_modifier(Modifier::BOLD),
            InlineControlAction::SubmitForm {
                ctrl_idx: active_ctrl_idx,
            },
        );
        append_status_badge(&mut b, &mut col, &mut spans, card_status);
        b.finish_line(spans);
    } else if card_status.is_some() {
        let mut spans = b.rail_prefix();
        let mut col = 2usize;
        append_status_badge(&mut b, &mut col, &mut spans, card_status);
        b.finish_line(spans);
    }

    // Trailing clean blank line separating the card from the next transcript item (matches Document gap).
    b.lines.push(Line::default());

    (b.lines, b.regions)
}

fn append_status_badge(
    b: &mut RowBuilder<'_>,
    col: &mut usize,
    spans: &mut Vec<Span<'static>>,
    status: Option<&InlineSubmitStatus>,
) {
    let Some(status) = status else {
        return;
    };
    let bg = b.surface_bg;
    let rem = b.width.saturating_sub(*col + 3);
    if rem < 4 {
        return;
    }
    match status {
        InlineSubmitStatus::Sending { action } => {
            RowBuilder::push_text(
                col,
                spans,
                format!("  {}", truncate_display(&format!("sending {action}…"), rem)),
                Style::default().fg(b.theme.accent.into()).bg(bg),
            );
        }
        InlineSubmitStatus::Sent { action } => {
            RowBuilder::push_text(
                col,
                spans,
                format!("  {}", truncate_display(&format!("✓ {action} sent"), rem)),
                Style::default().fg(b.theme.success.into()).bg(bg),
            );
        }
        InlineSubmitStatus::Failed { error, .. } => {
            RowBuilder::push_text(
                col,
                spans,
                format!("  {}", truncate_display(&format!("✗ {error}"), rem)),
                Style::default().fg(b.theme.error.into()).bg(bg),
            );
        }
    }
}

fn render_inline_field(
    b: &mut RowBuilder<'_>,
    spec: &InteractiveCardSpec,
    store: &InlineWidgetStore,
    ctrl_idx: usize,
    field_idx: usize,
    field: &PreviewControlField,
) {
    let theme = b.theme;
    let bg = b.surface_bg;
    let label_raw = field.prompt.as_deref().unwrap_or(&field.name);
    let label_w = b.width.min(28).saturating_sub(14).clamp(8, 16);
    let clipped_label = truncate_display(label_raw, label_w);
    let label_pad = label_w.saturating_sub(clipped_label.width());
    let label = format!("{clipped_label}{}", " ".repeat(label_pad));
    let current = store.field_value(spec, ctrl_idx, field);

    let mut spans = b.rail_prefix();
    let mut col = 2usize;
    RowBuilder::push_text(
        &mut col,
        &mut spans,
        format!("{label} "),
        Style::default().fg(theme.subtle_fg.into()).bg(bg),
    );

    match &field.kind {
        PreviewFieldKind::Confirm { .. } => {
            let on = current.as_bool().unwrap_or(false);
            let row = b.lines.len() as u32;
            let (text, fg) = if on {
                (" ● On ", Color::from(theme.success))
            } else {
                (" ○ Off ", Color::from(theme.meta_fg))
            };
            b.push_region_span(
                row,
                &mut col,
                &mut spans,
                text.into(),
                Style::default().fg(fg).bg(theme.work_detail_bg.into()),
                InlineControlAction::ToggleConfirm {
                    ctrl_idx,
                    field_idx,
                },
            );
            b.finish_line(spans);
        }
        PreviewFieldKind::SingleSelect { options, .. } => {
            let chosen = current.as_str().unwrap_or("");
            let mut on_row = 0usize;
            for (opt_idx, opt) in options.iter().enumerate() {
                let selected = opt == chosen;
                let chip = format!(
                    " {} {} ",
                    if selected { "●" } else { "○" },
                    truncate_display(opt, 22)
                );
                let gap = if on_row > 0 { 1 } else { 0 };
                if on_row > 0 && col + gap + chip.width() > b.width.saturating_sub(1) {
                    b.finish_line(spans);
                    spans = b.rail_prefix();
                    col = 2;
                    RowBuilder::push_text(
                        &mut col,
                        &mut spans,
                        " ".repeat(label_w + 1),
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
                let style = if selected {
                    Style::default()
                        .fg(theme.accent.into())
                        .bg(theme.work_detail_bg.into())
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                        .fg(theme.work_action_fg.into())
                        .bg(theme.work_detail_bg.into())
                };
                b.push_region_span(
                    row,
                    &mut col,
                    &mut spans,
                    chip,
                    style,
                    InlineControlAction::SelectSingle {
                        ctrl_idx,
                        field_idx,
                        opt_idx,
                    },
                );
                on_row += 1;
            }
            b.finish_line(spans);
        }
        PreviewFieldKind::MultiSelect { options, .. } => {
            let selected_list: Vec<&str> = current
                .as_array()
                .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect())
                .unwrap_or_default();
            let mut on_row = 0usize;
            for (opt_idx, opt) in options.iter().enumerate() {
                let active = selected_list.contains(&opt.as_str());
                let chip = format!(
                    " {} {} ",
                    if active { "✓" } else { "□" },
                    truncate_display(opt, 22)
                );
                let gap = if on_row > 0 { 1 } else { 0 };
                if on_row > 0 && col + gap + chip.width() > b.width.saturating_sub(1) {
                    b.finish_line(spans);
                    spans = b.rail_prefix();
                    col = 2;
                    RowBuilder::push_text(
                        &mut col,
                        &mut spans,
                        " ".repeat(label_w + 1),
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
                let style = if active {
                    Style::default()
                        .fg(theme.accent.into())
                        .bg(theme.work_detail_bg.into())
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                        .fg(theme.work_action_fg.into())
                        .bg(theme.work_detail_bg.into())
                };
                b.push_region_span(
                    row,
                    &mut col,
                    &mut spans,
                    chip,
                    style,
                    InlineControlAction::ToggleMulti {
                        ctrl_idx,
                        field_idx,
                        opt_idx,
                    },
                );
                on_row += 1;
            }
            b.finish_line(spans);
        }
        PreviewFieldKind::Number { min, max, .. } => {
            let val = current.as_f64().unwrap_or_else(|| min.unwrap_or(0.0));
            let row = b.lines.len() as u32;
            b.push_region_span(
                row,
                &mut col,
                &mut spans,
                " − ".into(),
                Style::default()
                    .fg(theme.work_action_fg.into())
                    .bg(theme.work_detail_bg.into()),
                InlineControlAction::StepNumber {
                    ctrl_idx,
                    field_idx,
                    delta_sign: -1,
                },
            );
            RowBuilder::push_text(
                &mut col,
                &mut spans,
                format!(" {} ", format_number_display(val)),
                Style::default()
                    .fg(theme.heading.into())
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            );
            b.push_region_span(
                row,
                &mut col,
                &mut spans,
                " + ".into(),
                Style::default()
                    .fg(theme.work_action_fg.into())
                    .bg(theme.work_detail_bg.into()),
                InlineControlAction::StepNumber {
                    ctrl_idx,
                    field_idx,
                    delta_sign: 1,
                },
            );
            if let (Some(lo), Some(hi)) = (*min, *max)
                && hi > lo
                && b.width.saturating_sub(col + 1) >= 12
            {
                let ratio = ((val - lo) / (hi - lo)).clamp(0.0, 1.0);
                RowBuilder::push_text(
                    &mut col,
                    &mut spans,
                    format!("  {}", gauge_bar(ratio, 10)),
                    Style::default().fg(theme.accent.into()).bg(bg),
                );
            }
            b.finish_line(spans);
        }
        PreviewFieldKind::Text { placeholder, .. } => {
            let text_val = current.as_str().unwrap_or("");
            let avail = b.width.saturating_sub(col + 5).max(8);
            let (display, fg) = if text_val.trim().is_empty() {
                (
                    truncate_display(placeholder.as_deref().unwrap_or("click to edit…"), avail),
                    Color::from(theme.meta_fg),
                )
            } else {
                (
                    truncate_display(text_val, avail),
                    Color::from(theme.work_action_fg),
                )
            };
            let row = b.lines.len() as u32;
            b.push_region_span(
                row,
                &mut col,
                &mut spans,
                format!(" ✎ {display} "),
                Style::default().fg(fg).bg(theme.work_detail_bg.into()),
                InlineControlAction::EditText {
                    ctrl_idx,
                    field_idx,
                },
            );
            b.finish_line(spans);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atman_runtime::preview_store::{parse_preview_controls, parse_preview_widgets};

    #[test]
    fn renders_widgets_and_non_overlapping_control_hitboxes_with_exact_cold_estimate() {
        let spec = InteractiveCardSpec {
            project_id: Some("p".into()),
            topic_id: "release".into(),
            block_id: Some("b1".into()),
            call_id: None,
            title: "Release Readiness".into(),
            kind: "markdown".into(),
            widgets: parse_preview_widgets(&serde_json::json!([
                {
                    "kind": "kpi",
                    "items": [
                        { "label": "Tests", "value": "128/128", "tone": "success" },
                        { "label": "P99", "value": "14ms", "tone": "accent" }
                    ]
                },
                { "kind": "progress", "label": "Canary", "value": 80, "max": 100, "tone": "accent" },
                { "kind": "checklist", "items": [{ "label": "Signed build", "status": "done" }] }
            ]))
            .unwrap(),
            controls: parse_preview_controls(&serde_json::json!([
                { "action": "ship", "label": "Ship Now" },
                {
                    "action": "rollout",
                    "label": "Configure Rollout",
                    "fields": [
                        { "name": "canary", "kind": "confirm", "default": true },
                        { "name": "region", "kind": "single_select", "options": ["us", "eu"] },
                        { "name": "percent", "kind": "number", "min": 0, "max": 100, "default": 50 }
                    ]
                }
            ]))
            .unwrap(),
        };

        for width in [44u16, 80u16, 120u16] {
            let (lines, regions) = render_interactive_card(&spec, &RenderCtx::empty(), 3, width);
            assert_eq!(lines.len() as u32, estimated_rows(&spec, width));
            assert!(!regions.is_empty());
            // Ensure no two regions on the same row overlap horizontally.
            for (i, a) in regions.iter().enumerate() {
                assert_eq!(a.panel_item_index, 3);
                assert!(a.col_start < a.col_end);
                assert!((a.end_row as usize) <= lines.len());
                for b in &regions[i + 1..] {
                    if a.start_row == b.start_row {
                        assert!(
                            a.col_end <= b.col_start || b.col_end <= a.col_start,
                            "overlapping inline widget regions at width {width}: {a:?} vs {b:?}"
                        );
                    }
                }
            }
        }
    }
}
