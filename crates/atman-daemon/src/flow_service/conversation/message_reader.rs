//! Page through the display text of one recorded message without returning its protocol payload.
use super::*;
use atman_proto::conversation::{
    ConversationTextKind, ConversationTextPosition, ReadConversationMessageRequest,
    ReadConversationMessageResponse as Reply,
};
use atman_runtime::{flow_runtime::catalog::ConversationRecordResult, message::Message};
use std::io;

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
            move |message| slice(message, position),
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
) -> io::Result<TextPage> {
    let mut parts = display_parts(message);
    let bad_range = || io::Error::new(io::ErrorKind::InvalidInput, "Invalid message text range");
    let (kind, text) = match parts.nth(position.part) {
        Some(part) => part,
        None if position == ConversationTextPosition::default() => (ConversationTextKind::Text, ""),
        None => return Err(bad_range()),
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
    fn unicode_ranges_and_part_transitions_preserve_only_display_text() {
        let text = "a".repeat(8191) + "界";
        let mut message = Message::assistant_text(atman_rt::TurnId::now(), text.clone());
        message.parts.push(MessagePart::Thinking {
            thinking: "visible thought".into(),
            signature: Some("hidden signature".into()),
        });
        let (_, _, first, next) = slice(&message, Default::default()).unwrap();
        let next = next.unwrap();
        assert_eq!(next.offset, 8191);
        assert!(
            slice(
                &message,
                ConversationTextPosition {
                    offset: 8192,
                    ..next
                }
            )
            .is_err()
        );
        let (_, _, rest, next) = slice(&message, next).unwrap();
        assert_eq!(first + &rest, text);
        let (_, kind, thought, end) = slice(&message, next.unwrap()).unwrap();
        assert_eq!(
            (kind, thought.as_str(), end),
            (ConversationTextKind::Thinking, "visible thought", None)
        );
    }
}
