//! Display strings from an original conversation message, without provider protocol state.

use super::{Message, MessagePart, MessageRole};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    sync::Arc,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextKind {
    Quote,
    Text,
    Thinking,
    ToolCall,
    ToolOutput,
    Image,
}

#[derive(Clone, Copy)]
pub struct TextPart<'a> {
    pub kind: TextKind,
    pub text: &'a str,
    /// Only message parts with an independent read API need their raw ordinal.
    pub tool_ordinal: Option<usize>,
}

pub fn parts(message: &Message) -> impl Iterator<Item = TextPart<'_>> {
    let authored = message.input_presentation();
    let quote = authored.and_then(|p| p.quote.as_ref()).map(|q| TextPart {
        kind: TextKind::Quote,
        text: &q.text,
        tool_ordinal: None,
    });
    let prompt = authored.map(|p| TextPart {
        kind: TextKind::Text,
        text: &p.prompt,
        tool_ordinal: None,
    });
    quote
        .into_iter()
        .chain(prompt)
        .chain(
            message
                .parts
                .iter()
                .enumerate()
                .filter_map(move |(ordinal, part)| {
                    let (kind, text, tool_ordinal) = match part {
                        MessagePart::Text { text } if authored.is_none() => {
                            (TextKind::Text, text.as_str(), None)
                        }
                        MessagePart::CompactSummary { summary, .. } => {
                            (TextKind::Text, summary.as_str(), None)
                        }
                        MessagePart::PeerInput { text, .. } => {
                            (TextKind::Text, text.as_str(), None)
                        }
                        MessagePart::Thinking { thinking, .. } => {
                            (TextKind::Thinking, thinking.as_str(), None)
                        }
                        MessagePart::ToolUse { name, .. } => {
                            (TextKind::ToolCall, name.as_str(), None)
                        }
                        MessagePart::ToolResult { content, .. } => {
                            (TextKind::ToolOutput, content.as_str(), Some(ordinal))
                        }
                        MessagePart::Image { .. } => (TextKind::Image, "", None),
                        _ => return None,
                    };
                    Some(TextPart {
                        kind,
                        text,
                        tool_ordinal,
                    })
                }),
        )
}

/// The host can retain this projection after validating the complete original batch.
pub struct DisplayText {
    pub role: MessageRole,
    parts: Vec<OwnedTextPart>,
}

struct OwnedTextPart {
    kind: TextKind,
    body: DisplayBody,
    tool_ordinal: Option<usize>,
}

enum DisplayBody {
    Inline(Box<str>),
    Stored(Arc<File>, FileSpan),
}

#[derive(Clone, Copy)]
pub(crate) struct FileSpan {
    pub(crate) start: u64,
    pub(crate) len: usize,
}

pub struct RecordedTextPart<'a> {
    pub kind: TextKind,
    pub text: ReadableText<'a>,
    pub tool_ordinal: Option<usize>,
}

pub struct ReadableText<'a>(TextSource<'a>);

enum TextSource<'a> {
    Inline(&'a str),
    Stored(&'a File, FileSpan),
}

impl<'a> From<TextPart<'a>> for RecordedTextPart<'a> {
    fn from(part: TextPart<'a>) -> Self {
        Self {
            kind: part.kind,
            text: ReadableText(TextSource::Inline(part.text)),
            tool_ordinal: part.tool_ordinal,
        }
    }
}

impl ReadableText<'_> {
    pub fn byte_len(&self) -> usize {
        match self.0 {
            TextSource::Inline(text) => text.len(),
            TextSource::Stored(_, span) => span.len,
        }
    }

    pub fn floor_offset(&self, offset: usize) -> io::Result<usize> {
        if offset == 0 {
            return Ok(0);
        }
        if offset >= self.byte_len() {
            return Err(invalid_range());
        }
        match self.0 {
            TextSource::Inline(text) => {
                let mut start = offset;
                while !text.is_char_boundary(start) {
                    start -= 1;
                }
                Ok(start)
            }
            TextSource::Stored(mut file, span) => {
                let start = offset.saturating_sub(3);
                let mut bytes = [0; 4];
                let bytes = &mut bytes[..=offset - start];
                file.seek(SeekFrom::Start(span.start + start as u64))?;
                file.read_exact(bytes)?;
                bytes
                    .iter()
                    .rposition(|byte| byte & 0xc0 != 0x80)
                    .map(|p| start + p)
                    .ok_or_else(invalid_range)
            }
        }
    }

    pub fn window(
        &self,
        offset: usize,
        limit: usize,
        preview: Option<usize>,
    ) -> io::Result<(String, bool)> {
        let len = self.byte_len();
        if offset > len || (offset != 0 && offset == len) {
            return Err(invalid_range());
        }
        if let Some(ceiling) = preview.filter(|&ceiling| ceiling < len) {
            let (text, _) = self.window(0, ceiling, None)?;
            return ReadableText(TextSource::Inline(&text)).window(offset, limit, None);
        }
        let count = (len - offset).min(limit);
        let text = match self.0 {
            TextSource::Inline(text) => {
                if !text.is_char_boundary(offset) {
                    return Err(invalid_range());
                }
                let mut end = offset + count;
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                text[offset..end].to_owned()
            }
            TextSource::Stored(mut file, span) => {
                file.seek(SeekFrom::Start(span.start + offset as u64))?;
                let mut bytes = vec![0; count];
                file.read_exact(&mut bytes)?;
                match std::str::from_utf8(&bytes) {
                    Ok(_) => {}
                    Err(error) if error.error_len().is_none() && offset + count < len => {
                        bytes.truncate(error.valid_up_to());
                    }
                    Err(_) => return Err(invalid_range()),
                }
                String::from_utf8(bytes).map_err(io::Error::other)?
            }
        };
        let more = offset + text.len() < len;
        Ok((text, more))
    }
}

fn invalid_range() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "Invalid message text range")
}

impl DisplayText {
    pub(crate) fn capture(message: &Message) -> Self {
        Self::capture_with(message, |_| None)
    }

    pub(crate) fn capture_with(
        message: &Message,
        storage: impl Fn(&str) -> Option<(Arc<File>, FileSpan)>,
    ) -> Self {
        Self {
            role: message.role,
            parts: parts(message)
                .map(|part| OwnedTextPart {
                    kind: part.kind,
                    body: storage(part.text).map_or_else(
                        || DisplayBody::Inline(part.text.into()),
                        |(file, span)| DisplayBody::Stored(file, span),
                    ),
                    tool_ordinal: part.tool_ordinal,
                })
                .collect(),
        }
    }

    pub fn parts(&self) -> impl Iterator<Item = RecordedTextPart<'_>> {
        self.parts.iter().map(|part| RecordedTextPart {
            kind: part.kind,
            text: ReadableText(match &part.body {
                DisplayBody::Inline(text) => TextSource::Inline(text),
                DisplayBody::Stored(file, span) => TextSource::Stored(file, *span),
            }),
            tool_ordinal: part.tool_ordinal,
        })
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        self.parts.capacity() * std::mem::size_of::<OwnedTextPart>()
            + self
                .parts
                .iter()
                .map(|part| match &part.body {
                    DisplayBody::Inline(text) => text.len(),
                    DisplayBody::Stored(_, _) => 0,
                })
                .sum::<usize>()
    }
}
