//! Display strings from an original conversation message, without provider protocol state.

use super::{Message, MessagePart, MessageRole};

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
    text: Box<str>,
    tool_ordinal: Option<usize>,
}

impl DisplayText {
    pub(crate) fn capture(message: &Message) -> Self {
        Self {
            role: message.role,
            parts: parts(message)
                .map(|part| OwnedTextPart {
                    kind: part.kind,
                    text: part.text.into(),
                    tool_ordinal: part.tool_ordinal,
                })
                .collect(),
        }
    }

    pub fn parts(&self) -> impl Iterator<Item = TextPart<'_>> {
        self.parts.iter().map(|part| TextPart {
            kind: part.kind,
            text: &part.text,
            tool_ordinal: part.tool_ordinal,
        })
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        self.parts.capacity() * std::mem::size_of::<OwnedTextPart>()
            + self.parts.iter().map(|part| part.text.len()).sum::<usize>()
    }
}
