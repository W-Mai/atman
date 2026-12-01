//! Page through the display text of one recorded message without returning its protocol payload.
use super::*;
use atman_proto::conversation::{
    ConversationTextKind, ConversationTextPosition, ReadConversationMessageRequest,
    ReadConversationMessageResponse as Reply,
};
use atman_runtime::{flow_runtime::catalog::ConversationRecordResult, message::Message};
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
) -> Result<serde_json::Value, JsonRpcError> {
    let locator = request.locator;
    let position = request.position;
    let catalog = SessionCatalog::new(None, Some(state.data_dir().to_path_buf()));
    let result = catalog
        .read_conversation_message(
            &core_source(&locator.source),
            &wire::core_head(locator.head.clone()),
            core_item(locator.item),
            state.conversation_artifacts.clone(),
            |_| Ok(()),
            move |message| slice(message, position, mode),
        )
        .await;
    let reply = match result {
        Ok(ConversationRecordResult::Ready((role, kind, text, next))) => Reply::Ready {
            locator: Box::new(locator),
            role,
            kind,
            text,
            position,
            next,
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

pub(in crate::flow_service) fn display_parts(
    message: &Message,
    mode: TextMode,
) -> impl Iterator<Item = (ConversationTextKind, &str)> {
    use ConversationTextKind as Kind;
    let authored = message.input_presentation();
    let quote = authored
        .and_then(|p| p.quote.as_ref())
        .map(|q| (Kind::Quote, q.text.as_str()));
    let prompt = authored.map(|p| (Kind::Text, p.prompt.as_str()));
    let parts = message.parts.iter().filter_map(move |part| {
        Some(match part {
            MessagePart::Text { text } if authored.is_none() => (Kind::Text, text.as_str()),
            MessagePart::CompactSummary { summary, .. } => (Kind::Text, summary.as_str()),
            MessagePart::PeerInput { text, .. } => (Kind::Text, text.as_str()),
            MessagePart::Thinking { thinking, .. } => (Kind::Thinking, thinking.as_str()),
            MessagePart::ToolUse { name, .. } => (Kind::ToolCall, name.as_str()),
            MessagePart::ToolResult { content, .. } if mode == TextMode::Recorded => {
                (Kind::ToolOutput, content.as_str())
            }
            MessagePart::ToolResult { content, .. } => (
                Kind::ToolPreview,
                &content[..content.floor_char_boundary(content.len().min(MAX_TOOL_PREVIEW_BYTES))],
            ),
            MessagePart::Image { .. } => (Kind::Image, ""),
            _ => return None,
        })
    });
    quote.into_iter().chain(prompt).chain(parts)
}

pub(in crate::flow_service) fn slice(
    message: &Message,
    position: ConversationTextPosition,
    mode: TextMode,
) -> io::Result<TextPage> {
    let mut parts = display_parts(message, mode);
    let bad_range = || io::Error::new(io::ErrorKind::InvalidInput, "Invalid message text range");
    let (kind, text) = if mode == TextMode::ToolPart {
        let Some(MessagePart::ToolResult { content, .. }) = message.parts.get(position.part) else {
            return Err(bad_range());
        };
        (ConversationTextKind::ToolOutput, content.as_str())
    } else {
        match parts.nth(position.part) {
            Some(part) => part,
            None if position == ConversationTextPosition::default() => {
                (ConversationTextKind::Text, "")
            }
            None => return Err(bad_range()),
        }
    };
    if !text.is_char_boundary(position.offset)
        || (position.offset != 0 && position.offset == text.len())
    {
        return Err(bad_range());
    }
    let end = text.floor_char_boundary(position.offset.saturating_add(8192).min(text.len()));
    let next = if end < text.len() {
        Some(ConversationTextPosition {
            offset: end,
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
    let role = match message.role {
        MessageRole::User => ConversationRole::User,
        MessageRole::Assistant => ConversationRole::Assistant,
        MessageRole::Tool => ConversationRole::Tool,
        MessageRole::System => ConversationRole::System,
    };
    Ok((role, kind, text[position.offset..end].to_owned(), next))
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
