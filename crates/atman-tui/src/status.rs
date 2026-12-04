use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

/// Typed state shown by the header chip. It is derived from execution state, never from display text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeaderState {
    Running,
    Streaming,
    Thinking,
    Waiting,
    Idle,
    Failed,
    Stopped,
    Stopping,
    Interrupted,
    Paused(usize),
    Closing,
    Closed,
    Disconnected,
    ReadOnly,
}

impl HeaderState {
    pub fn from_instance<I>(state: &atman_rt::InstanceState<I>, pauses: usize) -> Self {
        use atman_rt::{InstanceActivity, InstanceState, Interruption, TurnPhase};
        let paused = |state| {
            if pauses > 0 {
                Self::Paused(pauses)
            } else {
                state
            }
        };
        match state {
            InstanceState::Prepared | InstanceState::Open(InstanceActivity::Idle) => {
                paused(Self::Idle)
            }
            InstanceState::Open(InstanceActivity::Active(active)) => paused(match active.phase {
                TurnPhase::Running | TurnPhase::Finishing => Self::Running,
                TurnPhase::Waiting(_) => Self::Waiting,
                TurnPhase::Cancelling => Self::Stopping,
            }),
            InstanceState::Open(InstanceActivity::Interrupted { reason, .. }) => match reason {
                Interruption::Cancelled => Self::Stopped,
                Interruption::Failed => Self::Failed,
                Interruption::HostLost => Self::Interrupted,
            },
            InstanceState::Closing { .. } => Self::Closing,
            InstanceState::Closed => Self::Closed,
        }
    }

    /// States that reuse the shared loading spinner; every other state is a fixed symbol.
    pub fn spins(self) -> bool {
        matches!(
            self,
            Self::Running | Self::Streaming | Self::Thinking | Self::Waiting
        )
    }

    fn chip(self, frame: u32) -> Vec<Span<'static>> {
        let t = crate::theme::theme();
        let spin = crate::loading::glyph(frame);
        // (glyph, glyph colour, label, label colour, bold)
        let (glyph, glyph_fg, label, label_fg, bold) = match self {
            Self::Running => (spin, t.success, "Running".to_owned(), t.tinted_fg, true),
            Self::Streaming => (spin, t.success, "Streaming".to_owned(), t.tinted_fg, true),
            Self::Thinking => (spin, t.success, "Thinking".to_owned(), t.tinted_fg, true),
            Self::Waiting => (spin, t.warn, "Waiting".to_owned(), t.warn, true),
            Self::Idle => ("○", t.subtle_fg, "Idle".to_owned(), t.meta_fg, false),
            Self::Failed => ("✗", t.error, "Failed".to_owned(), t.error, true),
            Self::Stopped => ("⊘", t.subtle_fg, "Stopped".to_owned(), t.meta_fg, false),
            Self::Stopping => ("⊘", t.subtle_fg, "Stopping".to_owned(), t.meta_fg, false),
            Self::Interrupted => ("⚠", t.warn, "Interrupted".to_owned(), t.warn, true),
            Self::Paused(count) => (
                "Ⅱ",
                t.warn,
                if count > 1 {
                    format!("Paused ×{count}")
                } else {
                    "Paused".to_owned()
                },
                t.warn,
                true,
            ),
            Self::Closing => ("⊘", t.subtle_fg, "Closing".to_owned(), t.meta_fg, false),
            Self::Closed => ("⊘", t.subtle_fg, "Closed".to_owned(), t.meta_fg, false),
            Self::Disconnected => ("⚠", t.warn, "Disconnected".to_owned(), t.warn, true),
            Self::ReadOnly => ("⊘", t.subtle_fg, "Read-only".to_owned(), t.meta_fg, false),
        };
        let mut label_style = Style::default().fg(label_fg.into());
        if bold {
            label_style = label_style.add_modifier(Modifier::BOLD);
        }
        vec![
            Span::styled(format!("{glyph} "), Style::default().fg(glyph_fg.into())),
            Span::styled(label, label_style),
        ]
    }
}

pub struct StatusInputs<'a> {
    /// Header width in cells. Truncation is decided here, not by the terminal edge.
    pub width: u16,
    /// Floating windows already draw their own title row: no badge and no title here.
    pub embedded: bool,
    pub state: Option<HeaderState>,
    /// Spinner clock, the same frame the other loading notes use.
    pub frame: u32,
    pub title: Option<&'a str>,
    pub goal: Option<&'a str>,
    pub approvals: usize,
    pub queued: usize,
    pub status_notes: &'a std::collections::HashMap<String, String>,
    pub activity: Option<&'a crate::app::ActivityTotals>,
}

/// Transient loading notes, most urgent first. Only the first present one is drawn.
const NOTE_ORDER: [&str; 8] = [
    "controls",
    "clipboard",
    "attachments",
    "view-read",
    "layout",
    "display",
    "settings",
    "preferences",
];

pub fn render_bar<'a>(inputs: StatusInputs<'a>) -> Paragraph<'a> {
    Paragraph::new(top_line(&inputs))
}

fn spaces(count: usize) -> Span<'static> {
    Span::raw(" ".repeat(count))
}

fn spans_width(spans: &[Span<'_>]) -> usize {
    spans
        .iter()
        .map(|span| crate::width::width(&span.content))
        .sum()
}

/// One row. Never cut: state chip, then the transient note. Cut last to first: approvals text,
/// title, goal, right-aligned items (hint, queued, activity).
fn top_line(inputs: &StatusInputs<'_>) -> Line<'static> {
    let t = crate::theme::theme();
    let width = usize::from(inputs.width);
    let mut left = vec![spaces(crate::layout::CONTENT_GUTTER as usize)];
    if !inputs.embedded {
        left.push(Span::styled(
            if width >= 80 { " ∴ atman " } else { " ∴ " },
            Style::default()
                .fg(t.code_bg.into())
                .bg(t.accent.into())
                .add_modifier(Modifier::BOLD),
        ));
        left.push(spaces(1));
    }
    if let Some(state) = inputs.state {
        left.extend(state.chip(inputs.frame));
    }
    // The reconnect action is part of the transient slot so it is never cut before metadata.
    let note = NOTE_ORDER
        .iter()
        .find_map(|key| inputs.status_notes.get(*key).map(String::as_str))
        .or((inputs.state == Some(HeaderState::Disconnected))
            .then_some("Switch session to reconnect"));
    if let Some(note) = note {
        left.push(spaces(2));
        left.push(Span::styled(
            note.to_owned(),
            Style::default().fg(t.tinted_fg.into()),
        ));
    }
    if inputs.approvals > 0 {
        let room = width.saturating_sub(2 + spans_width(&left));
        let full = format!(
            "⚠ {} approval{}",
            inputs.approvals,
            if inputs.approvals > 1 { "s" } else { "" }
        );
        let text = if room >= crate::width::width(&full) + 2 + 10 {
            full
        } else {
            format!("⚠ {}", inputs.approvals)
        };
        left.push(spaces(2));
        left.push(Span::styled(
            text,
            Style::default()
                .fg(t.warn.into())
                .add_modifier(Modifier::BOLD),
        ));
    }
    let mut remaining = width.saturating_sub(2 + spans_width(&left));
    let mut title = None;
    if let Some(text) = inputs.title.filter(|_| !inputs.embedded)
        && remaining >= 2 + 8
    {
        let text =
            crate::width::truncate(text, crate::width::width(text).min(36).min(remaining - 2));
        remaining -= 2 + crate::width::width(&text);
        title = Some(text);
    }
    const GOAL_LABEL: usize = 5;
    const GOAL_MIN: usize = GOAL_LABEL + 16;
    let goal = inputs
        .goal
        .filter(|_| remaining >= 2 + GOAL_MIN)
        .map(|text| (text, GOAL_LABEL + crate::width::width(text)));
    // Right items join only while the goal keeps its full text, up to 40 cells.
    let mut available = remaining.saturating_sub(goal.map_or(0, |(_, goal_width)| {
        2 + goal_width.min(40).min(remaining - 2)
    }));
    let mut candidates = Vec::new();
    if inputs.queued > 0 {
        candidates.push(format!("{} queued", inputs.queued));
    }
    if let Some(activity) = inputs
        .activity
        .filter(|activity| activity.attempted_calls > 0 || activity.applied_edits > 0)
    {
        candidates.push(activity.compact_label());
    }
    let mut right = Vec::new();
    for item in candidates {
        let item_width = crate::width::width(&item);
        if available >= 2 + item_width {
            available -= 2 + item_width;
            right.push(item);
        }
    }
    let right_width = right
        .iter()
        .map(|item| crate::width::width(item))
        .sum::<usize>()
        + 2 * right.len().saturating_sub(1);
    if let Some(text) = title {
        left.push(spaces(2));
        left.push(Span::styled(
            text,
            Style::default()
                .fg(t.tinted_fg.into())
                .add_modifier(Modifier::BOLD),
        ));
    }
    if let Some((text, goal_width)) = goal {
        let room = remaining
            .saturating_sub(2)
            .saturating_sub(if right.is_empty() { 0 } else { right_width + 2 });
        let allowed = goal_width.min(GOAL_LABEL + 60).min(room);
        left.push(spaces(2));
        left.push(Span::styled("goal ", Style::default().fg(t.meta_fg.into())));
        left.push(Span::styled(
            crate::width::truncate(text, allowed.saturating_sub(GOAL_LABEL)),
            Style::default().fg(t.work_title_fg.into()),
        ));
    }
    let mut spans = left;
    let gap = width.saturating_sub(2 + spans_width(&spans) + right_width);
    spans.push(spaces(gap));
    for (index, item) in right.into_iter().enumerate() {
        if index > 0 {
            spans.push(spaces(2));
        }
        spans.push(Span::styled(item, Style::default().fg(t.meta_fg.into())));
    }
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn inputs(notes: &HashMap<String, String>, width: u16) -> StatusInputs<'_> {
        StatusInputs {
            width,
            embedded: false,
            state: Some(HeaderState::Running),
            frame: 0,
            title: Some("Fix flaky vm cancel test"),
            goal: Some("Make vm::cancel_wins stable on CI and keep the retry budget"),
            approvals: 0,
            queued: 0,
            status_notes: notes,
            activity: None,
        }
    }

    fn row(inputs: StatusInputs<'_>) -> String {
        let width = inputs.width;
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 1)).unwrap();
        terminal
            .draw(|frame| frame.render_widget(render_bar(inputs), frame.area()))
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    #[test]
    fn durable_exit_progress_remains_visible_before_long_view_metadata() {
        let notes = [
            ("controls".into(), "⠧ Finishing".into()),
            ("settings".into(), "Settings unavailable".into()),
        ]
        .into();
        let text = row(StatusInputs {
            title: Some("A long retained conversation title"),
            ..inputs(&notes, 40)
        });
        assert!(text.contains("Running"), "{text}");
        assert!(text.contains("Finishing"), "{text}");
        assert!(!text.contains("Settings unavailable"), "{text}");
    }

    #[test]
    fn state_stays_visible_and_zero_counts_stay_hidden_at_every_width() {
        let notes = HashMap::new();
        for width in [120, 80, 50] {
            let text = row(inputs(&notes, width));
            assert!(text.contains("Running"), "{width}: {text}");
            assert!(text.contains("∴"), "{width}: {text}");
            for hidden in ["queued", "tools", "approval", "pending", "pauses", "Flow"] {
                assert!(!text.contains(hidden), "{width}: {text}");
            }
            assert_eq!(text.chars().count(), usize::from(width), "{text}");
        }
        let wide = row(inputs(&notes, 120));
        assert!(wide.contains("∴ atman") && wide.contains("goal "), "{wide}");
        let narrow = row(inputs(&notes, 50));
        assert!(!narrow.contains("∴ atman"), "{narrow}");
        let activity = crate::app::ActivityTotals::default();
        let text = row(StatusInputs {
            queued: 3,
            approvals: 2,
            activity: Some(&activity),
            ..inputs(&notes, 120)
        });
        assert!(
            text.contains("3 queued") && text.contains("⚠ 2 approvals"),
            "{text}"
        );
        assert!(!text.contains("tools"), "{text}");
    }

    #[test]
    fn only_running_streaming_and_waiting_use_the_loading_spinner() {
        let notes = HashMap::new();
        let spinner = |frame| crate::loading::glyph(frame);
        let states = [
            (HeaderState::Running, true),
            (HeaderState::Streaming, true),
            (HeaderState::Thinking, true),
            (HeaderState::Waiting, true),
            (HeaderState::Idle, false),
            (HeaderState::Failed, false),
            (HeaderState::Stopped, false),
            (HeaderState::Stopping, false),
            (HeaderState::Interrupted, false),
            (HeaderState::Paused(2), false),
            (HeaderState::Closing, false),
            (HeaderState::Closed, false),
            (HeaderState::Disconnected, false),
            (HeaderState::ReadOnly, false),
        ];
        for width in [120, 80, 50] {
            for (state, spins) in states {
                assert_eq!(state.spins(), spins);
                let first = row(StatusInputs {
                    state: Some(state),
                    frame: 0,
                    ..inputs(&notes, width)
                });
                let next = row(StatusInputs {
                    state: Some(state),
                    frame: 1,
                    ..inputs(&notes, width)
                });
                assert_eq!(
                    first.contains(spinner(0)),
                    spins,
                    "{state:?} {width}: {first}"
                );
                assert_eq!(
                    next.contains(spinner(1)),
                    spins,
                    "{state:?} {width}: {next}"
                );
                assert_eq!(first == next, !spins, "{state:?} {width}");
            }
        }
        let paused = row(StatusInputs {
            state: Some(HeaderState::Paused(2)),
            ..inputs(&notes, 120)
        });
        assert!(paused.contains("Ⅱ Paused ×2"), "{paused}");
    }

    #[test]
    fn execution_state_maps_to_typed_header_states() {
        use atman_rt::{InstanceActivity, InstanceState};
        let idle = InstanceState::<u8>::Open(InstanceActivity::Idle);
        assert_eq!(HeaderState::from_instance(&idle, 0), HeaderState::Idle);
        assert_eq!(HeaderState::from_instance(&idle, 2), HeaderState::Paused(2));
        assert_eq!(
            HeaderState::from_instance(&InstanceState::<u8>::Closed, 3),
            HeaderState::Closed
        );
    }

    #[test]
    fn embedded_windows_drop_the_badge_and_title() {
        let notes = HashMap::new();
        let text = row(StatusInputs {
            embedded: true,
            ..inputs(&notes, 80)
        });
        assert!(text.contains("Running") && text.contains("goal "), "{text}");
        assert!(!text.contains("∴") && !text.contains("Fix flaky"), "{text}");
    }

    #[test]
    fn disconnected_view_keeps_the_header_and_names_the_action() {
        let notes = HashMap::new();
        let text = row(StatusInputs {
            state: Some(HeaderState::Disconnected),
            ..inputs(&notes, 120)
        });
        assert!(text.contains("⚠ Disconnected"), "{text}");
        assert!(text.contains("Switch session to reconnect"), "{text}");
    }
}
