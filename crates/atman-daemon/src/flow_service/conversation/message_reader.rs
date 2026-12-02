//! Page through the display text of one recorded message without returning its protocol payload.
use super::*;
use atman_proto::conversation::{
    ConversationTextExtent, ConversationTextKind, ConversationTextPosition, ConversationTextSeek,
    ReadConversationMessageRequest, ReadConversationMessageResponse as Reply,
};
use atman_runtime::{
    flow_runtime::catalog::ConversationRecordResult,
    message::{
        Message,
        display_text::{RecordedTextPart, TextKind, TextPart, parts},
    },
};
use std::io;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::flow_service) enum TextMode {
    Preview,
    Recorded,
    ToolPart,
}

pub(in crate::flow_service) fn validate_message(
    request: &ReadConversationMessageRequest,
) -> Result<(), JsonRpcError> {
    let locator = &request.locator;
    if !valid_part(&locator.source, &locator.head, &locator.item) {
        return Err(JsonRpcError::invalid_params(
            "Message requires an observed conversation record",
        ));
    }
    Ok(())
}

pub(in crate::flow_service) async fn message(
    state: &DaemonState,
    request: ReadConversationMessageRequest,
    mode: TextMode,
    seek: Option<ConversationTextSeek>,
) -> Result<serde_json::Value, JsonRpcError> {
    let locator = request.locator;
    let position = request.position;
    let catalog = SessionCatalog::new(None, Some(state.data_dir().to_path_buf()));
    let result = catalog
        .read_conversation_text(
            &core_source(&locator.source),
            &wire::core_head(locator.head.clone()),
            core_item(locator.item),
            state.conversation_artifacts.clone(),
            |_| Ok(()),
            move |message| slice_parts(message.role, message.parts(), position, mode, seek),
        )
        .await;
    let reply = match result {
        Ok(ConversationRecordResult::Ready(((role, kind, text, next), extent))) => Reply::Ready {
            locator: Box::new(locator),
            role,
            kind,
            text,
            position,
            next,
            extent,
        },
        Ok(ConversationRecordResult::Capacity(value)) => Reply::Capacity {
            kind: capacity_kind(value.kind),
            required_at_least: value.required_at_least,
            allowed: value.allowed,
        },
        Ok(ConversationRecordResult::SourceChanged) => Reply::SourceChanged,
        Ok(ConversationRecordResult::InvalidRange) => Reply::InvalidRange,
        Ok(ConversationRecordResult::Unavailable) | Err(_) => Reply::Unavailable,
    };
    serde_json::to_value(reply).map_err(|_| JsonRpcError::internal("Could not encode message text"))
}

type TextPage = (
    ConversationRole,
    ConversationTextKind,
    String,
    Option<ConversationTextPosition>,
);
const PAGE_BYTES: usize = 8192;

pub(in crate::flow_service) fn display_parts(
    message: &Message,
    mode: TextMode,
) -> impl Iterator<Item = (ConversationTextKind, &str)> {
    parts(message).map(move |part| project_part(part, mode))
}

fn project_part(part: TextPart<'_>, mode: TextMode) -> (ConversationTextKind, &str) {
    let kind = text_kind(part.kind, mode);
    let text = if kind == ConversationTextKind::ToolPreview {
        &part.text[..floor_char_boundary(part.text, MAX_TOOL_PREVIEW_BYTES)]
    } else {
        part.text
    };
    (kind, text)
}

fn text_kind(kind: TextKind, mode: TextMode) -> ConversationTextKind {
    use ConversationTextKind as Kind;
    match kind {
        TextKind::Quote => Kind::Quote,
        TextKind::Text => Kind::Text,
        TextKind::Thinking => Kind::Thinking,
        TextKind::ToolCall => Kind::ToolCall,
        TextKind::ToolOutput if mode == TextMode::Preview => Kind::ToolPreview,
        TextKind::ToolOutput => Kind::ToolOutput,
        TextKind::Image => Kind::Image,
    }
}

pub(in crate::flow_service) fn slice(
    message: &Message,
    position: ConversationTextPosition,
    mode: TextMode,
) -> io::Result<TextPage> {
    slice_parts(
        message.role,
        parts(message).map(RecordedTextPart::from),
        position,
        mode,
        None,
    )
    .map(|(page, _)| page)
}

fn slice_parts<'a>(
    role: MessageRole,
    mut parts: impl Iterator<Item = RecordedTextPart<'a>>,
    position: ConversationTextPosition,
    mode: TextMode,
    seek: Option<ConversationTextSeek>,
) -> io::Result<(TextPage, Option<ConversationTextExtent>)> {
    let bad_range = || io::Error::new(io::ErrorKind::InvalidInput, "Invalid message text range");
    let selected = if mode == TextMode::ToolPart {
        Some(
            parts
                .find(|part| part.tool_ordinal == Some(position.part))
                .ok_or_else(bad_range)?,
        )
    } else {
        parts.nth(position.part)
    };
    let mut start = position.offset;
    let mut extent = None;
    let (kind, text, has_more) = match selected {
        Some(part) => {
            let kind = text_kind(part.kind, mode);
            let preview =
                (kind == ConversationTextKind::ToolPreview).then_some(MAX_TOOL_PREVIEW_BYTES);
            if mode != TextMode::Preview {
                let bytes = part.text.byte_len();
                start = match seek {
                    Some(ConversationTextSeek::Byte) => part.text.floor_offset(start)?,
                    Some(ConversationTextSeek::End) if bytes > PAGE_BYTES => {
                        // At most three leading bytes can be reclaimed by flooring to UTF-8.
                        part.text.floor_offset(bytes - PAGE_BYTES + 3)?
                    }
                    Some(ConversationTextSeek::End) => 0,
                    None => start,
                };
                extent = Some(ConversationTextExtent { start, bytes });
            }
            let (text, more) = part.text.window(start, PAGE_BYTES, preview)?;
            (kind, text, more)
        }
        None if position == ConversationTextPosition::default() && seek.is_none() => {
            (ConversationTextKind::Text, String::new(), false)
        }
        None => return Err(bad_range()),
    };
    let next = if has_more {
        Some(ConversationTextPosition {
            offset: start + text.len(),
            ..position
        })
    } else if mode == TextMode::ToolPart {
        None
    } else {
        parts.next().map(|_| ConversationTextPosition {
            part: position.part + 1,
            offset: 0,
        })
    };
    let role = match role {
        MessageRole::User => ConversationRole::User,
        MessageRole::Assistant => ConversationRole::Assistant,
        MessageRole::Tool => ConversationRole::Tool,
        MessageRole::System => ConversationRole::System,
    };
    Ok(((role, kind, text, next), extent))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_pages_stay_on_the_selected_ordinal_and_preserve_the_old_preview() {
        let mut message = Message::assistant_text(atman_rt::TurnId::now(), "first");
        let output = "a".repeat(8191) + "界 tail";
        message.parts.push(MessagePart::ToolResult {
            tool_use_id: "call".into(),
            content: output.clone(),
            is_error: false,
        });
        message.parts.push(MessagePart::Text {
            text: "another part".into(),
        });
        let start = ConversationTextPosition { part: 1, offset: 0 };
        assert!(slice(&message, Default::default(), TextMode::ToolPart).is_err());
        let (_, kind, first, next) = slice(&message, start, TextMode::ToolPart).unwrap();
        assert_eq!(kind, ConversationTextKind::ToolOutput);
        let (_, _, tail, end) = slice(&message, next.unwrap(), TextMode::ToolPart).unwrap();
        assert_eq!(first + &tail, output);
        assert!(end.is_none());
        assert_eq!(
            slice(&message, start, TextMode::Preview).unwrap().2.len(),
            MAX_TOOL_PREVIEW_BYTES
        );
        let (_, _, _, next) = slice(&message, next.unwrap(), TextMode::Recorded).unwrap();
        assert_eq!(next.unwrap().part, 2);
    }

    #[test]
    fn unicode_ranges_and_part_transitions_preserve_only_display_text() {
        let text = "a".repeat(8191) + "界";
        let mut message = Message::assistant_text(atman_rt::TurnId::now(), text.clone());
        message.parts.push(MessagePart::Thinking {
            thinking: "visible thought".into(),
            signature: Some("hidden signature".into()),
        });
        let (_, _, first, next) = slice(&message, Default::default(), TextMode::Preview).unwrap();
        let next = next.unwrap();
        assert_eq!(next.offset, 8191);
        assert!(
            slice(
                &message,
                ConversationTextPosition {
                    offset: 8192,
                    ..next
                },
                TextMode::Preview
            )
            .is_err()
        );
        let (_, _, rest, next) = slice(&message, next, TextMode::Preview).unwrap();
        assert_eq!(first + &rest, text);
        let (_, kind, thought, end) = slice(&message, next.unwrap(), TextMode::Preview).unwrap();
        assert_eq!(
            (kind, thought.as_str(), end),
            (ConversationTextKind::Thinking, "visible thought", None)
        );
    }
}
