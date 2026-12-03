use std::sync::Arc;

use atman_proto::terminals::{TerminalFrame, TerminalTask};
use atman_runtime::tools::term::{TerminalCell, TerminalColor, TerminalScreen};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub struct RemoteTerminals {
    pub generation: String,
    pub tasks: Vec<Arc<RemoteTerminal>>,
}

pub struct RemoteTerminal {
    pub task: TerminalTask,
    pub revision: String,
    pub exit_code: Option<i32>,
    pub screen: Arc<TerminalScreen>,
}

impl RemoteTerminal {
    pub fn from_frame(frame: TerminalFrame, previous: Option<&Self>) -> Option<Self> {
        let screen = match frame.lines {
            Some(lines) => Arc::new(decode_screen(
                frame.rows.min(64),
                frame.cols.min(160),
                lines,
            )),
            None => previous
                .filter(|previous| previous.revision == frame.revision)?
                .screen
                .clone(),
        };
        Some(Self {
            task: frame.task,
            revision: frame.revision,
            exit_code: frame.exit_code,
            screen,
        })
    }

    pub(crate) fn title(&self) -> String {
        match self.exit_code {
            Some(code) => format!("{} ({code}) · {}", self.task.status, self.task.label),
            None => format!("{} · {}", self.task.status, self.task.label),
        }
    }
}

fn decode_screen(
    rows: u16,
    cols: u16,
    lines: Vec<Vec<atman_proto::terminals::TerminalRun>>,
) -> TerminalScreen {
    let color = |value| match value {
        None => TerminalColor::Default,
        Some(index @ 0..=255) => TerminalColor::Idx(index as u8),
        Some(rgb) => {
            let [_, r, g, b] = u32::to_be_bytes(rgb);
            TerminalColor::Rgb(r, g, b)
        }
    };
    let mut cells = vec![TerminalCell::default(); usize::from(rows) * usize::from(cols)];
    for (runs, line) in lines
        .into_iter()
        .zip(cells.chunks_mut(usize::from(cols.max(1))))
    {
        let mut column = 0;
        for run in runs {
            let end = (column + usize::from(run.columns)).min(line.len());
            let prototype = TerminalCell {
                fg: color(run.fg),
                bg: color(run.bg),
                bold: run.bold,
                italic: run.italic,
                underline: run.underline,
                inverse: run.inverse,
                dim: run.dim,
                ..Default::default()
            };
            line[column..end].fill(prototype.clone());
            for grapheme in run.text.graphemes(true) {
                let width = grapheme.width().clamp(1, 2);
                if column + width > end {
                    break;
                }
                let cell = &mut line[column];
                if !grapheme.chars().any(char::is_control) {
                    cell.chars = grapheme.into();
                }
                cell.wide = width == 2;
                column += 1;
                if width == 2 {
                    line[column].wide_continuation = true;
                    column += 1;
                }
            }
            column = end;
        }
    }
    TerminalScreen {
        rows,
        cols,
        cells,
        cursor: None,
        alt_screen: false,
    }
}
