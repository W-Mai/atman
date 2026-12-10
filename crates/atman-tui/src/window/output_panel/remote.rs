use std::sync::Arc;

use atman_proto::{
    conversation::{
        ConversationArtifactLocator, ConversationDiffLocator, ConversationLogLocator,
        ConversationMessageLocator,
    },
    flows::FlowAddress,
};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::Style,
    widgets::Paragraph,
};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use crate::{ControlSender, TuiControl, app::OutputItem};

#[derive(Clone)]
pub enum Source {
    Artifact(ConversationArtifactLocator),
    Recorded {
        locator: ConversationMessageLocator,
        part: usize,
    },
    Diff {
        locator: ConversationDiffLocator,
        title: String,
    },
    Log(ConversationLogLocator),
}

impl Source {
    pub fn flow(&self) -> &FlowAddress {
        match self {
            Self::Artifact(locator) => &locator.source.flow,
            Self::Recorded { locator, .. } => &locator.source.flow,
            Self::Diff { locator, .. } => &locator.source.flow,
            Self::Log(locator) => &locator.source.flow,
        }
    }
}

#[derive(Clone)]
pub struct Target {
    pub source: Source,
    pub bytes: Option<usize>,
    pub failed: bool,
    pub(crate) tool_meta: Option<crate::history::ToolDisplayMeta>,
}

pub struct Read {
    pub target: Target,
    pub offset: usize,
    pub cancel: CancellationToken,
    pub reply: oneshot::Sender<Result<Page, String>>,
}

pub struct Page {
    pub content: String,
    pub offset: usize,
    pub next: Option<usize>,
    pub total: usize,
}

pub(super) struct Output {
    target: Target,
    controls: ControlSender,
    cancel: CancellationToken,
    reply: Option<oneshot::Receiver<Result<Page, String>>>,
    retry: usize,
    offset: usize,
    next: Option<usize>,
    total: usize,
    seen: Vec<usize>,
    accumulated: String,
    accumulated_end: usize,
    pub(super) error: Option<String>,
    pub(super) revision: u64,
    actions: Vec<(Rect, Action)>,
    hovered: Option<Position>,
}

#[derive(Clone, Copy)]
enum Action {
    Previous,
    Next,
    Retry,
}

impl Output {
    pub(super) fn new(target: Target, controls: ControlSender) -> Self {
        let mut output = Self {
            target,
            controls,
            cancel: CancellationToken::new(),
            reply: None,
            retry: 0,
            offset: 0,
            next: None,
            total: 0,
            seen: vec![0],
            accumulated: String::new(),
            accumulated_end: 0,
            error: None,
            revision: 0,
            actions: Vec::new(),
            hovered: None,
        };
        output.request(0);
        output
    }

    fn request(&mut self, offset: usize) {
        if self.reply.is_some() {
            return;
        }
        self.retry = offset;
        self.error = None;
        self.actions.clear();
        let (reply, receive) = oneshot::channel();
        if self
            .controls
            .send(TuiControl::ReadRemoteToolOutput(Read {
                target: self.target.clone(),
                offset,
                cancel: self.cancel.clone(),
                reply,
            }))
            .is_ok()
        {
            self.reply = Some(receive);
        } else {
            self.error = Some("Host connection unavailable".into());
        }
    }

    pub(super) fn pending(&self) -> bool {
        self.reply.is_some()
    }

    pub(super) fn consume(&mut self) -> Option<(Arc<OutputItem>, bool)> {
        let mut reply = self.reply.take()?;
        use tokio::sync::oneshot::error::TryRecvError;
        match reply.try_recv() {
            Ok(Ok(page)) => {
                let appended = page.offset > 0 && page.offset == self.accumulated_end;
                self.offset = page.offset;
                self.next = page.next;
                self.total = page.total;
                if !self.seen.contains(&page.offset) {
                    self.seen.push(page.offset);
                }
                if appended {
                    if matches!(self.target.source, Source::Diff { .. })
                        && !self.accumulated.is_empty()
                        && !self.accumulated.ends_with('\n')
                    {
                        self.accumulated.push('\n');
                    }
                    self.accumulated.push_str(&page.content);
                } else {
                    self.accumulated = page.content;
                }
                self.accumulated_end = page.next.unwrap_or(page.total);
                self.revision = self.revision.wrapping_add(1);
                let mut output = if let Source::Diff { title, .. } = &self.target.source {
                    OutputItem::DiffPreview {
                        title: title.clone(),
                        old_content: None,
                        new_content: None,
                        unified_diff: Some(self.accumulated.clone()),
                        expanded: true,
                    }
                } else if let Some(rich) = crate::history::restore_tool_item_with_output_store(
                    self.target.tool_meta.as_ref(),
                    &self.accumulated,
                    self.target.failed,
                    None,
                ) {
                    rich
                } else {
                    OutputItem::FsDetail {
                        view: crate::app::FsDetail::Raw {
                            tool: self
                                .target
                                .tool_meta
                                .as_ref()
                                .map(|meta| meta.name.clone())
                                .unwrap_or_else(|| "Tool output".into()),
                            path: self.target.tool_meta.as_ref().and_then(|meta| {
                                meta.input
                                    .as_ref()
                                    .and_then(|v| v.get("path").or_else(|| v.get("file")))
                                    .and_then(|s| s.as_str())
                                    .map(ToOwned::to_owned)
                            }),
                            content: self.accumulated.clone(),
                            is_error: self.target.failed,
                        },
                        expanded: true,
                    }
                };
                crate::output::set_detail_expanded(&mut output, true);
                Some((Arc::new(output), !appended))
            }
            Ok(Err(error)) => {
                self.error = Some(error);
                None
            }
            Err(TryRecvError::Empty) => {
                self.reply = Some(reply);
                None
            }
            Err(TryRecvError::Closed) => {
                self.error = Some("Host connection ended".into());
                None
            }
        }
    }

    pub(super) fn previous(&mut self) {
        if let Some(offset) = self
            .seen
            .iter()
            .copied()
            .take_while(|offset| *offset < self.offset)
            .last()
        {
            self.request(offset);
        }
    }

    pub(super) fn next(&mut self) {
        if let Some(offset) = self.next {
            self.request(offset);
        }
    }

    pub(super) fn retry(&mut self) {
        if self.error.is_some() {
            self.request(self.retry);
        }
    }

    fn status(&self) -> String {
        if let Some(error) = &self.error {
            return error.clone();
        }
        if self.pending() {
            return "Reading from Host…".into();
        }
        let unit = if matches!(self.target.source, Source::Diff { .. }) {
            "Lines"
        } else {
            "Bytes"
        };
        let end = self.next.unwrap_or(self.total);
        format!("{unit} {}–{end} / {}", self.offset, self.total)
    }

    pub(super) fn footer(&mut self, frame: &mut Frame, area: Rect) {
        self.actions.clear();
        let theme = crate::theme::theme();
        let mut end = area.right();
        for (available, label, action) in [
            (self.error.is_some(), " R Retry ", Action::Retry),
            (self.next.is_some(), " ] Next ", Action::Next),
            (self.offset > 0, " [ Prev ", Action::Previous),
        ] {
            let width = label.len() as u16;
            if available && !self.pending() && end.saturating_sub(area.x) > width {
                end -= width;
                let rect = Rect::new(end, area.y, width, 1);
                let style = Style::default().fg(theme.accent.into());
                let style = if self.hovered.is_some_and(|point| rect.contains(point)) {
                    style.bg(theme.work_hover_bg.into())
                } else {
                    style
                };
                frame.render_widget(Paragraph::new(label).style(style), rect);
                self.actions.push((rect, action));
            }
        }
        let width = end.saturating_sub(area.x);
        frame.render_widget(
            Paragraph::new(crate::width::truncate(&self.status(), usize::from(width)))
                .style(Style::default().fg(theme.subtle_fg.into())),
            Rect { width, ..area },
        );
    }

    pub(super) fn mouse(&mut self, event: &crossterm::event::MouseEvent) -> bool {
        use crossterm::event::{MouseButton, MouseEventKind};
        let point = Position::new(event.column, event.row);
        let action = self
            .actions
            .iter()
            .find(|(rect, _)| rect.contains(point))
            .map(|(_, action)| *action);
        let previous_hover = self.hovered.take();
        if action.is_some() {
            self.hovered = Some(point);
        }
        if event.kind == MouseEventKind::Moved {
            return previous_hover.is_some() || action.is_some();
        }
        if event.kind != MouseEventKind::Down(MouseButton::Left) {
            return false;
        }
        match action {
            Some(Action::Previous) => self.previous(),
            Some(Action::Next) => self.next(),
            Some(Action::Retry) => self.retry(),
            None => return false,
        }
        true
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}
