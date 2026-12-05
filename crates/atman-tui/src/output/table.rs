//! Table cards for tool results that are lists of records (`flow.instances`, `git.log`, ...).
//!
//! A card is built in two steps. `history::table` parses the tool's JSON into a width-free
//! [`TableData`] when the result is installed (in the artifact worker for restored history). The
//! functions here are the only part the draw path runs: they pick columns for a width and lay out
//! rows. The card height is a pure function of the data, the width and the expanded flag, so it is
//! fixed when the item is installed.

use super::{DOCUMENT_PAD, DOCUMENT_PAD_X, FS_DETAIL_PREVIEW_ROWS, RIGHT_PAD};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

/// Space between two columns.
const GAP: usize = 2;
/// Indent and label width of the lines under a row, and of the facts below the table.
const DETAIL_INDENT: usize = 2;
const DETAIL_LABEL: usize = 6;
const FACT_LABEL: usize = 8;
/// Rows a fact may take while the card is collapsed.
const FACT_ROWS: usize = 3;

/// Theme colour of a segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Value,
    Meta,
    Subtle,
    Accent,
    Success,
    Warn,
    Error,
}

/// A run of text in one tone. One segment of a cell may be marked `shrink`: it is cut first when the
/// cell does not fit, so a trailing id after it survives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seg {
    pub text: String,
    pub tone: Tone,
    pub bold: bool,
    pub shrink: bool,
}

impl Seg {
    pub fn new(text: impl Into<String>, tone: Tone) -> Self {
        Self {
            text: text.into(),
            tone,
            bold: false,
            shrink: false,
        }
    }

    pub fn shrink(mut self) -> Self {
        self.shrink = true;
        self
    }
}

pub type Cell = Vec<Seg>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sizing {
    /// Natural width, at most this many columns.
    Fixed(usize),
    /// Takes the space left over, in proportion to `weight`, and never less than `min`.
    Flex { weight: usize, min: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Right,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    pub label: &'static str,
    pub sizing: Sizing,
    pub align: Align,
    /// 0 keeps the column at every width; a larger number is dropped earlier on a narrow card.
    pub drop: u8,
}

/// A label and a value shown on lines of their own. The value is wrapped, never cut.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub label: &'static str,
    pub value: String,
    pub tone: Tone,
}

impl Field {
    pub fn new(label: &'static str, value: impl Into<String>) -> Self {
        Self {
            label,
            value: value.into(),
            tone: Tone::Value,
        }
    }

    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// One cell per column, in column order.
    pub cells: Vec<Cell>,
    /// Ids, receipts and other long values, shown under the row when the card is expanded.
    pub details: Vec<Field>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableData {
    pub heading: &'static str,
    /// Header variants, longest first: an optional subject next to the heading, and the count on
    /// the right. The first variant that fits the width is used.
    pub headers: Vec<(Option<String>, String)>,
    pub columns: Vec<Column>,
    pub rows: Vec<Row>,
    /// Always shown below the rows.
    pub facts: Vec<Field>,
    /// The cursor for the next page, shown only when expanded.
    pub cursor: Option<String>,
    pub empty: &'static str,
    /// What expanding the card shows beyond the rows, in the collapsed fold hint.
    pub hint: &'static str,
}

fn tone_color(tone: Tone) -> Color {
    let t = crate::theme::theme();
    match tone {
        Tone::Value => t.tinted_fg,
        Tone::Meta => t.meta_fg,
        Tone::Subtle => t.subtle_fg,
        Tone::Accent => t.accent,
        Tone::Success => t.success,
        Tone::Warn => t.warn,
        Tone::Error => t.error,
    }
    .into()
}

fn style(tone: Tone, bold: bool, bg: Color) -> Style {
    let style = Style::default().fg(tone_color(tone)).bg(bg);
    if bold {
        style.add_modifier(Modifier::BOLD)
    } else {
        style
    }
}

fn cell_width(cell: &[Seg]) -> usize {
    cell.iter().map(|seg| crate::width::width(&seg.text)).sum()
}

/// A cell cut to `max` columns: the shrinkable segment first, then the end with `…`.
fn cell_spans(cell: &[Seg], max: usize, bg: Color) -> Vec<Span<'static>> {
    let mut parts: Vec<(String, Tone, bool)> = cell
        .iter()
        .map(|seg| (seg.text.clone(), seg.tone, seg.bold))
        .collect();
    let total = cell_width(cell);
    if total > max
        && let Some(index) = cell.iter().position(|seg| seg.shrink)
    {
        let rest = total - crate::width::width(&parts[index].0);
        parts[index].0 = crate::width::truncate(&parts[index].0, max.saturating_sub(rest).max(1));
    }
    let total: usize = parts
        .iter()
        .map(|(text, ..)| crate::width::width(text))
        .sum();
    if total > max {
        let mut budget = max.saturating_sub(1);
        let mut out: Vec<(String, Tone, bool)> = Vec::new();
        for (text, tone, bold) in parts {
            let kept = crate::width::truncate_plain(&text, budget);
            budget -= crate::width::width(&kept);
            let cut = kept.len() < text.len();
            if !kept.is_empty() {
                out.push((kept, tone, bold));
            }
            if cut {
                break;
            }
        }
        if max > 0 {
            let (tone, bold) = out.last().map_or((Tone::Meta, false), |p| (p.1, p.2));
            out.push(("…".into(), tone, bold));
        }
        parts = out;
    }
    parts
        .into_iter()
        .map(|(text, tone, bold)| Span::styled(text, style(tone, bold, bg)))
        .collect()
}

/// The columns that fit `body` columns and their widths. A column whose cells are all empty is
/// left out. Columns are dropped by priority until the rest fit; what is left over goes to the
/// flexible columns by weight.
fn pick_columns(data: &TableData, body: usize) -> Vec<(usize, usize)> {
    let natural = |index: usize| {
        let column = &data.columns[index];
        match column.sizing {
            Sizing::Flex { min, .. } => min,
            Sizing::Fixed(cap) => data
                .rows
                .iter()
                .filter_map(|row| row.cells.get(index))
                .map(|cell| cell_width(cell))
                .chain([crate::width::width(column.label)])
                .max()
                .unwrap_or(0)
                .min(cap),
        }
    };
    let mut used: Vec<usize> = (0..data.columns.len())
        .filter(|&index| {
            data.rows.iter().any(|row| {
                row.cells
                    .get(index)
                    .is_some_and(|cell| cell_width(cell) > 0)
            })
        })
        .collect();
    let need = |used: &[usize]| {
        used.iter().map(|&index| natural(index)).sum::<usize>() + GAP * used.len().saturating_sub(1)
    };
    while need(&used) > body {
        let Some(drop) = used
            .iter()
            .copied()
            .filter(|&index| data.columns[index].drop > 0)
            .max_by_key(|&index| (data.columns[index].drop, index))
        else {
            break;
        };
        used.retain(|&index| index != drop);
    }
    let mut widths: Vec<usize> = used.iter().map(|&index| natural(index)).collect();
    let needed = need(&used);
    let flex: Vec<usize> = (0..used.len())
        .filter(|&slot| matches!(data.columns[used[slot]].sizing, Sizing::Flex { .. }))
        .collect();
    if needed < body && !flex.is_empty() {
        let extra = body - needed;
        let total: usize = flex
            .iter()
            .map(|&slot| match data.columns[used[slot]].sizing {
                Sizing::Flex { weight, .. } => weight.max(1),
                Sizing::Fixed(_) => 0,
            })
            .sum();
        let mut given = 0;
        for (position, &slot) in flex.iter().enumerate() {
            let weight = match data.columns[used[slot]].sizing {
                Sizing::Flex { weight, .. } => weight.max(1),
                Sizing::Fixed(_) => 0,
            };
            let add = if position + 1 == flex.len() {
                extra - given
            } else {
                extra * weight / total
            };
            given += add;
            widths[slot] += add;
        }
    } else if needed > body {
        // Only columns that never drop are left and they do not fit: shrink the widest one.
        let mut over = needed - body;
        while over > 0 {
            let Some(widest) = (0..widths.len()).max_by_key(|&slot| widths[slot]) else {
                break;
            };
            if widths[widest] <= 1 {
                break;
            }
            widths[widest] -= 1;
            over -= 1;
        }
    }
    used.into_iter().zip(widths).collect()
}

fn body_width(target: usize) -> usize {
    target.saturating_sub(DOCUMENT_PAD_X + RIGHT_PAD).max(1)
}

/// One card row: the document pad, the spans cut to the body width, padded to `target`.
fn card_line(spans: Vec<Span<'static>>, target: usize, bg: Color) -> Line<'static> {
    let mut out = vec![Span::styled(DOCUMENT_PAD, Style::default().bg(bg))];
    out.extend(crate::width::truncate_spans(
        spans,
        body_width(target),
        Some(bg),
    ));
    let used = crate::width::spans_width(out.iter());
    if used < target {
        out.push(Span::styled(
            " ".repeat(target - used),
            Style::default().bg(bg),
        ));
    }
    Line::from(out)
}

fn table_line(
    data: &TableData,
    columns: &[(usize, usize)],
    cell_of: impl Fn(usize) -> Vec<Seg>,
    target: usize,
    bg: Color,
) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    for (position, &(index, width)) in columns.iter().enumerate() {
        if position > 0 {
            spans.push(Span::styled(" ".repeat(GAP), Style::default().bg(bg)));
        }
        let cell = cell_spans(&cell_of(index), width, bg);
        let used = crate::width::spans_width(cell.iter());
        let fill = Span::styled(
            " ".repeat(width.saturating_sub(used)),
            Style::default().bg(bg),
        );
        if data.columns[index].align == Align::Right {
            spans.push(fill);
            spans.extend(cell);
        } else {
            spans.extend(cell);
            spans.push(fill);
        }
    }
    card_line(spans, target, bg)
}

/// Label and value lines. The value is hard-wrapped at the display width. It is cut only when it
/// needs more than `max_rows` rows: the last kept row then ends with an ellipsis.
fn field_lines(
    fields: &[Field],
    indent: usize,
    label_width: usize,
    max_rows: usize,
    target: usize,
    bg: Color,
) -> Vec<Line<'static>> {
    let room = body_width(target)
        .saturating_sub(indent + label_width)
        .max(1);
    let mut out = Vec::new();
    for field in fields {
        let mut parts: Vec<String> = vec![String::new()];
        let mut used = 0;
        for (grapheme, width) in crate::width::graphemes(&field.value) {
            if used + width > room && used > 0 {
                parts.push(String::new());
                used = 0;
            }
            parts.last_mut().expect("one part").push_str(grapheme);
            used += width;
        }
        if parts.len() > max_rows {
            parts.truncate(max_rows);
            if let Some(last) = parts.last_mut() {
                *last = crate::width::truncate(&format!("{last}…"), room);
            }
        }
        for (position, part) in parts.into_iter().enumerate() {
            let label = if position == 0 { field.label } else { "" };
            out.push(card_line(
                vec![
                    Span::styled(
                        format!(
                            "{}{}",
                            " ".repeat(indent),
                            crate::width::pad_right(label, label_width)
                        ),
                        style(Tone::Meta, false, bg),
                    ),
                    Span::styled(part, style(field.tone, false, bg)),
                ],
                target,
                bg,
            ));
        }
    }
    out
}

impl TableData {
    /// True when expanding shows more than the collapsed card: more rows than fit, or the ids and
    /// receipts under each row, or a next-page cursor.
    pub fn needs_full(&self) -> bool {
        self.rows.len() + 1 > FS_DETAIL_PREVIEW_ROWS
            || self.cursor.is_some()
            || self.rows.iter().any(|row| !row.details.is_empty())
    }

    /// Left and right parts of the header row: the first variant that fits `target` columns.
    pub fn header(&self, target: usize, bg: Color) -> (Vec<Span<'static>>, Vec<Span<'static>>) {
        let room = body_width(target);
        let build = |subject: &Option<String>, count: &str| {
            let mut left = vec![Span::styled(
                format!("◇{DOCUMENT_PAD}{}", self.heading),
                style(Tone::Accent, true, bg),
            )];
            if let Some(subject) = subject {
                left.push(Span::styled(
                    format!("{DOCUMENT_PAD}{subject}"),
                    style(Tone::Value, false, bg),
                ));
            }
            let right = if count.is_empty() {
                Vec::new()
            } else {
                vec![Span::styled(count.to_owned(), style(Tone::Meta, false, bg))]
            };
            (left, right)
        };
        let fits = |(left, right): &(Vec<Span<'static>>, Vec<Span<'static>>)| {
            let right_width = crate::width::spans_width(right.iter());
            crate::width::spans_width(left.iter()) + right_width + usize::from(right_width > 0)
                <= room
        };
        let mut last = build(&None, "");
        for (subject, count) in &self.headers {
            last = build(subject, count);
            if fits(&last) {
                break;
            }
        }
        last
    }

    /// The body rows of the card, with the fold hint. Collapsed shows at most
    /// `FS_DETAIL_PREVIEW_ROWS` table rows (the label row included); expanded shows every row
    /// followed by its details, then the cursor.
    pub fn body(&self, target: usize, bg: Color, expanded: bool) -> Vec<Line<'static>> {
        let meta = style(Tone::Meta, false, bg);
        let hint = |text: String| card_line(vec![Span::styled(text, meta)], target, bg);
        if self.rows.is_empty() {
            return vec![hint(self.empty.to_owned())];
        }
        let columns = pick_columns(self, body_width(target));
        // A label wider than the usual column (`default`) widens the column for the whole card.
        let detail_label = self
            .rows
            .iter()
            .flat_map(|row| &row.details)
            .map(|field| crate::width::width(field.label))
            .max()
            .filter(|width| *width > DETAIL_LABEL)
            .map_or(DETAIL_LABEL, |width| width + 1);
        let mut lines = vec![table_line(
            self,
            &columns,
            |index| vec![Seg::new(self.columns[index].label, Tone::Subtle)],
            target,
            bg,
        )];
        let mut shown = 0;
        for row in &self.rows {
            if !expanded && lines.len() >= FS_DETAIL_PREVIEW_ROWS {
                break;
            }
            lines.push(table_line(
                self,
                &columns,
                |index| row.cells.get(index).cloned().unwrap_or_default(),
                target,
                bg,
            ));
            shown += 1;
            if expanded {
                lines.extend(field_lines(
                    &row.details,
                    DETAIL_INDENT,
                    detail_label,
                    usize::MAX,
                    target,
                    bg,
                ));
            }
        }
        // shortcut: every table with facts also has per-row details, so `needs_full` is true and
        // the full text is one click away; a table with facts and no details would need a hint.
        let fact_rows = if expanded { usize::MAX } else { FACT_ROWS };
        lines.extend(field_lines(
            &self.facts,
            0,
            FACT_LABEL,
            fact_rows,
            target,
            bg,
        ));
        let hidden = self.rows.len() - shown;
        if expanded {
            if let Some(cursor) = &self.cursor {
                lines.extend(field_lines(
                    &[Field::new("next", cursor.clone())],
                    0,
                    DETAIL_LABEL,
                    usize::MAX,
                    target,
                    bg,
                ));
            }
            if self.needs_full() {
                lines.push(hint(format!("▲{DOCUMENT_PAD}click to collapse")));
            }
        } else if hidden > 0 {
            let noun = if hidden == 1 { "row" } else { "rows" };
            lines.push(hint(format!(
                "▼{DOCUMENT_PAD}{hidden} more {noun} — click to expand"
            )));
        } else if self.needs_full() {
            lines.push(hint(format!(
                "▼{DOCUMENT_PAD}{} — click to expand",
                self.hint
            )));
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(line: &Line<'_>) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    fn sample(rows: usize) -> TableData {
        let column = |label, sizing, align, drop| Column {
            label,
            sizing,
            align,
            drop,
        };
        TableData {
            heading: "things",
            headers: vec![
                (Some("a subject".into()), format!("{rows} things")),
                (None, rows.to_string()),
            ],
            columns: vec![
                column("name", Sizing::Flex { weight: 1, min: 12 }, Align::Left, 0),
                column("state", Sizing::Fixed(8), Align::Left, 0),
                column("rev", Sizing::Fixed(5), Align::Right, 2),
                column("seen", Sizing::Fixed(11), Align::Right, 1),
            ],
            rows: (0..rows)
                .map(|n| Row {
                    cells: vec![
                        vec![Seg::new(
                            format!("名前 {n} {}", "x".repeat(40)),
                            Tone::Value,
                        )],
                        vec![Seg::new("running", Tone::Accent)],
                        vec![Seg::new(n.to_string(), Tone::Meta)],
                        vec![Seg::new("12-04 15:01", Tone::Meta)],
                    ],
                    details: vec![Field::new("id", "0123456789abcdef".repeat(4))],
                })
                .collect(),
            facts: Vec::new(),
            cursor: Some("next-page".into()),
            empty: "(nothing)",
            hint: "ids and receipts",
        }
    }

    #[test]
    fn every_row_is_exactly_the_target_width_and_columns_drop_by_priority() {
        let bg = Color::Reset;
        for target in [20, 40, 56, 100] {
            for expanded in [false, true] {
                let data = sample(14);
                let lines = data.body(target, bg, expanded);
                for line in &lines {
                    assert_eq!(
                        crate::width::spans_width(line.spans.iter()),
                        target,
                        "{target}: {:?}",
                        text(line)
                    );
                }
            }
        }
        let data = sample(3);
        let header = |target| text(&data.body(target, bg, false)[0]);
        assert!(header(100).contains("rev") && header(100).contains("seen"));
        // The higher drop number goes first: rev, then seen.
        assert!(!header(40).contains("rev") && header(40).contains("seen"));
        assert!(!header(30).contains("seen") && header(30).contains("state"));
    }

    #[test]
    fn collapsed_card_is_capped_and_expanded_shows_ids_and_the_cursor() {
        let bg = Color::Reset;
        let data = sample(14);
        let collapsed = data.body(100, bg, false);
        // Label row plus nine data rows, then the hint.
        assert_eq!(collapsed.len(), FS_DETAIL_PREVIEW_ROWS + 1);
        assert!(text(collapsed.last().unwrap()).contains("▼  5 more rows — click to expand"));
        let expanded = data.body(100, bg, true);
        let all = expanded.iter().map(text).collect::<Vec<_>>().join("\n");
        assert!(all.contains(&"0123456789abcdef".repeat(4)) || all.contains("0123456789abcdef"));
        assert!(all.contains("next") && all.contains("next-page"));
        assert!(text(expanded.last().unwrap()).contains("▲  click to collapse"));
        // Nothing hidden, but ids exist: the hint says so.
        let few = sample(2).body(100, bg, false);
        assert!(text(few.last().unwrap()).contains("ids and receipts"));
        // Singular.
        let ten = sample(10).body(100, bg, false);
        assert!(text(ten.last().unwrap()).contains("1 more row —"));
        assert!(
            TableData {
                rows: vec![],
                ..sample(0)
            }
            .body(60, bg, false)
            .len()
                == 1
        );
    }

    #[test]
    fn a_long_multibyte_fact_is_capped_collapsed_and_whole_when_expanded() {
        let bg = Color::Reset;
        // The sample's own cells use other CJK characters, so 失 only appears in the fact.
        let data = TableData {
            facts: vec![Field::new("error", "失败原因：".repeat(200)).tone(Tone::Error)],
            ..sample(1)
        };
        for target in [20, 40, 100] {
            let fact_rows = |expanded| {
                data.body(target, bg, expanded)
                    .iter()
                    .inspect(|line| {
                        assert_eq!(crate::width::spans_width(line.spans.iter()), target);
                    })
                    .map(text)
                    .filter(|row| row.contains('失') || row.contains('原'))
                    .collect::<Vec<_>>()
            };
            let collapsed = fact_rows(false);
            assert_eq!(collapsed.len(), FACT_ROWS, "{target}");
            assert!(
                collapsed.last().unwrap().trim_end().ends_with('…'),
                "{target}"
            );
            let expanded = fact_rows(true);
            assert!(expanded.len() > FACT_ROWS, "{target}");
            let chars: usize = expanded.iter().map(|row| row.matches('失').count()).sum();
            assert_eq!(chars, 200, "{target}: nothing is cut when expanded");
        }
    }

    #[test]
    fn a_shrinkable_segment_keeps_the_trailing_id() {
        let bg = Color::Reset;
        let cell = vec![
            Seg::new("subagent.at", Tone::Meta).shrink(),
            Seg::new("  #42f06b", Tone::Meta),
        ];
        let line = |max| {
            cell_spans(&cell, max, bg)
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        };
        assert_eq!(line(30), "subagent.at  #42f06b");
        assert_eq!(line(14), "suba…  #42f06b");
        assert_eq!(crate::width::width(&line(5)), 5);
        assert_eq!(crate::width::width(&line(3)), 3);
    }

    #[test]
    fn header_uses_the_first_variant_that_fits() {
        let bg = Color::Reset;
        let data = sample(7);
        let joined = |(l, r): (Vec<Span<'static>>, Vec<Span<'static>>)| {
            l.iter()
                .chain(r.iter())
                .map(|s| s.content.as_ref())
                .collect::<String>()
        };
        assert!(joined(data.header(100, bg)).contains("a subject"));
        assert!(!joined(data.header(24, bg)).contains("a subject"));
    }
}
