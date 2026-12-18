use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::event::TurnId;

pub mod display_text;

pub const TOOL_CALL_INTENT_FIELD: &str = "_atman_intent";
pub const TOOL_CALL_INTENT_MAX_CHARS: usize = 120;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct ToolCallIntent(String);

impl ToolCallIntent {
    pub fn new(value: impl AsRef<str>) -> Option<Self> {
        let normalized = value
            .as_ref()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(TOOL_CALL_INTENT_MAX_CHARS)
            .collect::<String>();
        (!normalized.is_empty()).then_some(Self(normalized))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for ToolCallIntent {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Self::new(value).ok_or_else(|| serde::de::Error::custom("tool call intent is empty"))
    }
}

/// Compact action shown for a tool call that has no authored intent.
pub fn tool_action_label(name: &str) -> String {
    match name {
        "fs.read" => "read file".into(),
        "fs.write" => "write file".into(),
        "fs.edit" => "edit file".into(),
        "fs.list" => "list directory".into(),
        "fs.grep" => "search files".into(),
        tool if tool.starts_with("bash.") => "run command".into(),
        tool if tool.starts_with("term.") || tool == "terminal" => "run terminal".into(),
        "flow.spawn" => "start flow".into(),
        "flow.status" => "inspect flow".into(),
        "flow.interject" => "guide flow".into(),
        "flow.kill" => "stop flow".into(),
        "flow.crystallize" => "crystallize skill".into(),
        "workspace.offload" => "offload".into(),
        "watch" => "watch".into(),
        "watcher.list" => "list watchers".into(),
        "watcher.unwatch" => "cancel watcher".into(),
        tool => tool
            .rsplit_once('.')
            .map_or(tool, |(_, action)| action)
            .replace('_', " "),
    }
}

pub fn decode_tool_call_input(
    wire_input: serde_json::Value,
    tool_name: &str,
    tools: &[crate::tool::ToolSpec],
) -> (serde_json::Value, Option<ToolCallIntent>) {
    if !crate::tool::tool_spec_supports_call_intent(tool_name, tools) {
        return (wire_input, None);
    }
    let serde_json::Value::Object(mut input) = wire_input else {
        return (wire_input, None);
    };
    let intent = input
        .remove(TOOL_CALL_INTENT_FIELD)
        .and_then(|value| value.as_str().and_then(ToolCallIntent::new));
    (serde_json::Value::Object(input), intent)
}

pub fn encode_tool_call_input(
    clean_input: &serde_json::Value,
    intent: Option<&ToolCallIntent>,
    tool_name: &str,
    tools: &[crate::tool::ToolSpec],
) -> serde_json::Value {
    let Some(intent) = intent else {
        return clean_input.clone();
    };
    if crate::tool::tool_spec_blocks_call_intent(tool_name, tools) {
        return clean_input.clone();
    }
    let serde_json::Value::Object(mut input) = clean_input.clone() else {
        return clean_input.clone();
    };
    input.insert(
        TOOL_CALL_INTENT_FIELD.into(),
        serde_json::Value::String(intent.as_str().into()),
    );
    serde_json::Value::Object(input)
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum MessageOrigin {
    #[default]
    User,
    Watcher,
    ChildResult,
    Interjection,
    Peer,
    FlowResult,
    FinalAnswer,
    Internal,
}

fn is_default_origin(origin: &MessageOrigin) -> bool {
    matches!(origin, MessageOrigin::User)
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Message {
    pub role: MessageRole,
    pub parts: Vec<MessagePart>,
    pub turn_id: TurnId,
    #[serde(default, skip_serializing_if = "is_default_origin")]
    pub origin: MessageOrigin,
}

impl<'de> Deserialize<'de> for Message {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct RawMessage {
            role: MessageRole,
            parts: Vec<MessagePart>,
            turn_id: TurnId,
            #[serde(default)]
            origin: MessageOrigin,
        }

        let raw = RawMessage::deserialize(deserializer)?;
        let RawMessage {
            role,
            parts,
            turn_id,
            origin,
        } = raw;
        Ok(Self {
            role,
            parts: normalize_legacy_compact_summary(role, parts),
            turn_id,
            origin,
        })
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MessageRole {
    User,
    Assistant,
    System,
    Tool,
}

/// Identifies the connection and model that can replay opaque Responses state.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResponsesRoute {
    pub provider: String,
    pub endpoint: String,
    pub model: String,
}

/// Protocol state retained with its assistant message, never rendered as text.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ResponsesReasoningItem {
    pub id: String,
    #[serde(default)]
    pub summary: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encrypted_content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResponsesState {
    Reasoning(ResponsesReasoningItem),
    Message {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        phase: Option<String>,
    },
    FunctionCall {
        id: String,
        call_id: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MessagePart {
    ResponsesState {
        route: ResponsesRoute,
        state: ResponsesState,
    },
    ContextRecord(crate::context_plan::ContextRecord),
    CompactSummary {
        summary: String,
        seq_start: u64,
        seq_end: u64,
        count: usize,
    },
    Text {
        text: String,
    },
    Thinking {
        thinking: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
    },
    FinalAnswerSummary {
        text: String,
    },
    /// Display metadata retained with the input, excluded from model protocol content.
    InputPresentation {
        presentation: crate::user_input::UserInputPresentation,
    },
    /// Display-only provenance and body of a committed flow message.
    PeerInput {
        sender: crate::flow_store::FlowRef,
        text: String,
    },
    Image {
        source: ImageSource,
    },
    Audio {
        source: crate::audio::AudioSource,
    },
    ToolUse {
        id: String,
        name: String,
        input: serde_json::Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        intent: Option<ToolCallIntent>,
    },
    ToolResult {
        tool_use_id: String,
        content: String,
        #[serde(default, skip_serializing_if = "core::ops::Not::not")]
        is_error: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ImageSource {
    pub media_type: String,
    pub data: ImageData,
    #[serde(default, skip_serializing_if = "is_auto_image_detail")]
    pub detail: crate::provider::ImageDetail,
}

fn is_auto_image_detail(detail: &crate::provider::ImageDetail) -> bool {
    matches!(detail, crate::provider::ImageDetail::Auto)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ImageData {
    Base64 {
        data: String,
    },
    Path {
        path: PathBuf,
    },
    Artifact {
        id: String,
        path: PathBuf,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
}

impl Message {
    /// Captured reference records project as user-level data without changing stored roles.
    pub(crate) fn model_role(&self) -> MessageRole {
        if self.parts.iter().any(|part| matches!(part, MessagePart::ContextRecord(record) if record.body().is_reference())) {
            MessageRole::User
        } else { self.role }
    }

    /// Return display metadata only when it represents the actual human input text.
    pub fn input_presentation(&self) -> Option<&crate::user_input::UserInputPresentation> {
        if self.role != MessageRole::User
            || !matches!(
                self.origin,
                MessageOrigin::User | MessageOrigin::Interjection
            )
        {
            return None;
        }
        self.parts.iter().find_map(|part| match part {
            MessagePart::InputPresentation { presentation }
                if presentation.model_text() == self.text_concat() =>
            {
                Some(presentation)
            }
            _ => None,
        })
    }

    pub fn context_record(turn_id: TurnId, record: crate::context_plan::ContextRecord) -> Self {
        Self {
            role: MessageRole::System,
            parts: vec![MessagePart::ContextRecord(record)],
            turn_id,
            origin: MessageOrigin::Internal,
        }
    }

    pub fn user_text(turn_id: TurnId, text: impl Into<String>) -> Self {
        Self {
            role: MessageRole::User,
            parts: vec![MessagePart::Text { text: text.into() }],
            turn_id,
            origin: MessageOrigin::User,
        }
    }

    pub fn assistant_text(turn_id: TurnId, text: impl Into<String>) -> Self {
        Self {
            role: MessageRole::Assistant,
            parts: vec![MessagePart::Text { text: text.into() }],
            turn_id,
            origin: MessageOrigin::User,
        }
    }

    /// Whether this committed message contains a user-visible assistant reply.
    pub fn is_visible_assistant_reply(&self) -> bool {
        self.role == MessageRole::Assistant
            && self.origin != MessageOrigin::Internal
            && self
                .parts
                .iter()
                .any(|part| matches!(part, MessagePart::Text { text } if !text.trim().is_empty()))
    }

    pub fn system_text(turn_id: TurnId, text: impl Into<String>) -> Self {
        Self {
            role: MessageRole::System,
            parts: vec![MessagePart::Text { text: text.into() }],
            turn_id,
            origin: MessageOrigin::User,
        }
    }

    pub fn system_compact_summary(
        turn_id: TurnId,
        summary: impl Into<String>,
        seq_start: u64,
        seq_end: u64,
        count: usize,
    ) -> Self {
        Self {
            role: MessageRole::System,
            parts: vec![MessagePart::CompactSummary {
                summary: summary.into(),
                seq_start,
                seq_end,
                count,
            }],
            turn_id,
            origin: MessageOrigin::User,
        }
    }

    pub fn text_concat(&self) -> String {
        let mut out = String::new();
        for p in &self.parts {
            match p {
                MessagePart::ContextRecord(record) => out.push_str(&record.render_for_model()),
                MessagePart::Text { text } => out.push_str(text),
                MessagePart::CompactSummary { summary, .. } => out.push_str(summary),
                _ => {}
            }
        }
        out
    }

    pub fn thinking_concat(&self) -> String {
        let mut out = String::new();
        for p in &self.parts {
            if let MessagePart::Thinking { thinking, .. } = p {
                out.push_str(thinking);
            }
        }
        out
    }

    pub fn thinking_signature(&self) -> Option<String> {
        self.parts.iter().rev().find_map(|p| {
            if let MessagePart::Thinking { signature, .. } = p {
                signature.clone()
            } else {
                None
            }
        })
    }

    pub fn contains_context_record(&self) -> bool {
        self.parts
            .iter()
            .any(|part| matches!(part, MessagePart::ContextRecord(_)))
    }
}

fn complete_tool_parts(messages: &[Message]) -> std::collections::HashSet<(usize, usize)> {
    use std::collections::{HashMap, HashSet, VecDeque};
    let mut pending = HashMap::<_, VecDeque<(usize, usize)>>::new();
    let mut paired = HashSet::new();
    for (message_index, message) in messages.iter().enumerate() {
        for (part_index, part) in message.parts.iter().enumerate() {
            match part {
                MessagePart::ToolUse { id, .. } => pending
                    .entry((message.turn_id.clone(), id.clone()))
                    .or_default()
                    .push_back((message_index, part_index)),
                MessagePart::ToolResult { tool_use_id, .. } => {
                    if let Some(call) = pending
                        .get_mut(&(message.turn_id.clone(), tool_use_id.clone()))
                        .and_then(VecDeque::pop_front)
                    {
                        paired.insert(call);
                        paired.insert((message_index, part_index));
                    }
                }
                _ => {}
            }
        }
    }
    paired
}

/// Check chronological, turn-scoped pairing without dropping any original content.
pub(crate) fn tool_pairs_complete(messages: &[Message]) -> bool {
    complete_tool_parts(messages).len()
        == messages
            .iter()
            .flat_map(|message| &message.parts)
            .filter(|part| {
                matches!(
                    part,
                    MessagePart::ToolUse { .. } | MessagePart::ToolResult { .. }
                )
            })
            .count()
}

pub fn retain_complete_tool_pairs(messages: &mut Vec<Message>) {
    let paired = complete_tool_parts(messages);
    for (message_index, message) in messages.iter_mut().enumerate() {
        let mut removed_call = false;
        let mut part_index = 0;
        message.parts.retain(|part| {
            let retain = match part {
                MessagePart::ToolUse { .. } => {
                    let retain = paired.contains(&(message_index, part_index));
                    removed_call |= !retain;
                    retain
                }
                MessagePart::ToolResult { .. } => paired.contains(&(message_index, part_index)),
                _ => true,
            };
            part_index += 1;
            retain
        });
        if removed_call {
            message
                .parts
                .retain(|part| !matches!(part, MessagePart::ResponsesState { .. }));
        }
    }
    messages.retain(|message| !message.parts.is_empty());
}

pub fn normalize_tool_pairs_for_model(messages: &[Message]) -> Vec<Message> {
    #[derive(Clone)]
    struct ToolResultRecord {
        part: MessagePart,
        turn_id: TurnId,
        origin: MessageOrigin,
    }

    let mut results = std::collections::HashMap::new();
    for message in messages {
        for part in &message.parts {
            if let MessagePart::ToolResult { tool_use_id, .. } = part {
                results
                    .entry(tool_use_id.clone())
                    .or_insert_with(|| ToolResultRecord {
                        part: part.clone(),
                        turn_id: message.turn_id.clone(),
                        origin: message.origin,
                    });
            }
        }
    }

    let mut normalized = Vec::with_capacity(messages.len() + 4);
    for message in messages {
        let tool_use_ids: Vec<String> = message
            .parts
            .iter()
            .filter_map(|part| match part {
                MessagePart::ToolUse { id, .. } => Some(id.clone()),
                _ => None,
            })
            .collect();
        let mut projected = message.clone();
        projected
            .parts
            .retain(|part| !matches!(part, MessagePart::ToolResult { .. }));
        if !projected.parts.is_empty() {
            if projected.role == MessageRole::Tool {
                projected.role = MessageRole::User;
            }
            normalized.push(projected);
        }

        for tool_use_id in tool_use_ids {
            let result = results.get(&tool_use_id);
            normalized.push(Message {
                role: MessageRole::Tool,
                parts: vec![result.map_or_else(
                    || MessagePart::ToolResult {
                        tool_use_id,
                        content: "[tool execution interrupted — no result captured]".into(),
                        is_error: true,
                    },
                    |result| result.part.clone(),
                )],
                turn_id: result
                    .map(|result| result.turn_id.clone())
                    .unwrap_or_else(|| message.turn_id.clone()),
                origin: result.map_or(message.origin, |result| result.origin),
            });
        }
    }
    normalized
}

impl MessageRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            MessageRole::User => "user",
            MessageRole::Assistant => "assistant",
            MessageRole::System => "system",
            MessageRole::Tool => "tool",
        }
    }
}

fn normalize_legacy_compact_summary(
    role: MessageRole,
    parts: Vec<MessagePart>,
) -> Vec<MessagePart> {
    if role != MessageRole::System {
        return parts;
    }
    if parts.len() != 1 {
        return parts;
    }
    let MessagePart::Text { text } = &parts[0] else {
        return parts;
    };
    let Some((summary, seq_start, seq_end, count)) = parse_legacy_compact_summary_text(text) else {
        return parts;
    };
    vec![MessagePart::CompactSummary {
        summary,
        seq_start,
        seq_end,
        count,
    }]
}

pub(crate) fn parse_legacy_compact_summary_text(text: &str) -> Option<(String, u64, u64, usize)> {
    let start_marker = "[atman:compact ";
    let start = text.rfind(start_marker)?;
    let after = &text[start + start_marker.len()..];
    let end = after.find(']')?;
    let inner = &after[..end];
    let mut seq_start = None;
    let mut seq_end = None;
    let mut count = None;
    for token in inner.split_whitespace() {
        let Some((k, v)) = token.split_once('=') else {
            continue;
        };
        match k {
            "seq_start" => seq_start = v.parse().ok(),
            "seq_end" => seq_end = v.parse().ok(),
            "count" => count = v.parse().ok(),
            _ => {}
        }
    }
    let summary = text[..start].trim_end().to_string();
    Some((summary, seq_start?, seq_end?, count?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complete_tool_pairs_follow_turn_scoped_occurrences_in_message_order() {
        let old = TurnId::now();
        let current = TurnId::now();
        let call = |id: &str| MessagePart::ToolUse {
            id: id.into(),
            name: "fs.read".into(),
            input: serde_json::json!({}),
            intent: None,
        };
        let result = |id: &str| MessagePart::ToolResult {
            tool_use_id: id.into(),
            content: "result".into(),
            is_error: false,
        };
        let message = |turn_id: TurnId, role, parts| Message {
            turn_id,
            role,
            origin: MessageOrigin::Internal,
            parts,
        };
        let mut messages = vec![
            message(old, MessageRole::Tool, vec![result("reused")]),
            message(
                current.clone(),
                MessageRole::Assistant,
                vec![call("reused")],
            ),
            message(current.clone(), MessageRole::Tool, vec![result("too-late")]),
            message(
                current.clone(),
                MessageRole::Assistant,
                vec![call("too-late")],
            ),
            message(
                current.clone(),
                MessageRole::Assistant,
                vec![call("a"), call("b")],
            ),
            message(
                current.clone(),
                MessageRole::Tool,
                vec![result("b"), result("a")],
            ),
            message(current.clone(), MessageRole::Assistant, vec![call("a")]),
            message(current, MessageRole::Tool, vec![result("a"), result("a")]),
        ];
        assert!(!tool_pairs_complete(&messages));
        retain_complete_tool_pairs(&mut messages);
        assert!(tool_pairs_complete(&messages));
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[0].parts, [call("a"), call("b")]);
        assert_eq!(messages[1].parts, [result("b"), result("a")]);
        assert_eq!(messages[2].parts, [call("a")]);
        assert_eq!(messages[3].parts, [result("a")]);
    }

    #[test]
    fn input_presentation_roundtrips_without_changing_model_protocols_or_budget() {
        use crate::provider::LlmRequest;
        use crate::user_input::{QuoteSnapshot, UserInputPresentation};
        let presentation = UserInputPresentation {
            image_offsets: Vec::new(),
            prompt: "Explain this".into(),
            quote: Some(QuoteSnapshot {
                text: "selected text".into(),
            }),
        };
        let mut request = LlmRequest {
            model: "model".into(),
            messages: vec![Message::user_text(TurnId::now(), presentation.model_text())],
            system: None,
            input: crate::value::Value::Unit,
            schema: None,
            cache_prompt: true,
            prompt_cache_key: Some("stable".into()),
            tools: vec![],
            reasoning: Default::default(),
            stall_timeout_secs: 0,
        };
        let bodies = |request: &LlmRequest| {
            [
                crate::providers::openai::OpenAiProvider::new("example", "test")
                    .wire_body_bytes(request, true),
                crate::providers::anthropic::AnthropicProvider::new("example", "test")
                    .wire_body_bytes(request, true),
                serde_json::to_vec(
                    &crate::providers::responses::build_body(
                        request,
                        &ResponsesRoute {
                            provider: "example".into(),
                            endpoint: "https://gateway.example/v1".into(),
                            model: "model".into(),
                        },
                    )
                    .unwrap(),
                )
                .unwrap(),
            ]
        };
        let before = bodies(&request);
        let tokens = crate::compaction::estimate_tokens_for_message(&request.messages[0]);
        request.messages[0]
            .parts
            .push(MessagePart::InputPresentation {
                presentation: presentation.clone(),
            });
        let encoded = serde_json::to_vec(&request.messages[0]).unwrap();
        request.messages[0] = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(
            request.messages[0].input_presentation(),
            Some(&presentation)
        );
        assert_eq!(
            crate::compaction::estimate_tokens_for_message(&request.messages[0]),
            tokens
        );
        assert_eq!(bodies(&request), before);
        request.messages[0].origin = MessageOrigin::Internal;
        assert!(request.messages[0].input_presentation().is_none());
        request.messages[0].parts.truncate(1);
        let before = bodies(&request);
        let tokens = crate::compaction::estimate_tokens_for_message(&request.messages[0]);
        request.messages[0].origin = MessageOrigin::Peer;
        request.messages[0].parts.push(MessagePart::PeerInput {
            sender: crate::flow_store::FlowRef {
                session_id: uuid::Uuid::new_v4().into(),
                instance_id: crate::flow_store::FlowInstanceId::now(),
            },
            text: "Display body without the delivery envelope".into(),
        });
        let encoded = serde_json::to_vec(&request.messages[0]).unwrap();
        request.messages[0] = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(request.messages[0].origin, MessageOrigin::Peer);
        assert_eq!(bodies(&request), before);
        assert_eq!(
            crate::compaction::estimate_tokens_for_message(&request.messages[0]),
            tokens
        );
        assert!(request.messages[0].input_presentation().is_none());
        request.messages[0].origin = MessageOrigin::User;
        request.messages[0].parts.truncate(1);
        request.messages[0]
            .parts
            .push(MessagePart::InputPresentation { presentation });
        request.messages[0].parts[0] = MessagePart::Text {
            text: "different content".into(),
        };
        assert!(request.messages[0].input_presentation().is_none());
    }

    #[test]
    fn user_text_roundtrips_via_serde_json() {
        let msg = Message::user_text(TurnId::now(), "hello");
        let s = serde_json::to_string(&msg).unwrap();
        let back: Message = serde_json::from_str(&s).unwrap();
        assert_eq!(msg, back);
    }

    #[test]
    fn legacy_compact_summary_deserializes_to_structured_variant() {
        let turn_id = TurnId::now();
        let msg = Message {
            role: MessageRole::System,
            parts: vec![MessagePart::Text {
                text: "handoff\n\n[atman:compact seq_start=2 seq_end=7 count=6]".into(),
            }],
            turn_id,
            origin: MessageOrigin::User,
        };
        let s = serde_json::to_string(&msg).unwrap();
        let back: Message = serde_json::from_str(&s).unwrap();
        assert!(matches!(
            back.parts.as_slice(),
            [MessagePart::CompactSummary { .. }]
        ));
        assert_eq!(back.text_concat(), "handoff");
    }

    #[test]
    fn text_concat_skips_non_text_parts() {
        let msg = Message {
            role: MessageRole::User,
            parts: vec![
                MessagePart::Text { text: "a ".into() },
                MessagePart::Image {
                    source: ImageSource {
                        media_type: "image/png".into(),
                        data: ImageData::Path {
                            path: PathBuf::from("/tmp/x.png"),
                        },
                        detail: crate::provider::ImageDetail::Auto,
                    },
                },
                MessagePart::Text { text: "b".into() },
            ],
            turn_id: TurnId::now(),
            origin: MessageOrigin::User,
        };
        assert_eq!(msg.text_concat(), "a b");
    }

    #[test]
    fn tool_result_is_error_defaults_to_false_and_skips_serialize_when_false() {
        let msg = Message {
            role: MessageRole::Tool,
            parts: vec![MessagePart::ToolResult {
                tool_use_id: "toolu_1".into(),
                content: "ok".into(),
                is_error: false,
            }],
            turn_id: TurnId::now(),
            origin: MessageOrigin::User,
        };
        let s = serde_json::to_string(&msg).unwrap();
        assert!(!s.contains("is_error"), "should skip when false: {s}");

        let err_msg = Message {
            role: MessageRole::Tool,
            parts: vec![MessagePart::ToolResult {
                tool_use_id: "toolu_1".into(),
                content: "nope".into(),
                is_error: true,
            }],
            turn_id: TurnId::now(),
            origin: MessageOrigin::User,
        };
        let s = serde_json::to_string(&err_msg).unwrap();
        assert!(s.contains("\"is_error\":true"), "{s}");
    }

    #[test]
    fn role_as_str_matches_wire_format() {
        assert_eq!(MessageRole::User.as_str(), "user");
        assert_eq!(MessageRole::Assistant.as_str(), "assistant");
        assert_eq!(MessageRole::System.as_str(), "system");
        assert_eq!(MessageRole::Tool.as_str(), "tool");
    }

    #[test]
    fn default_origin_is_user() {
        assert_eq!(MessageOrigin::default(), MessageOrigin::User);
    }

    #[test]
    fn user_origin_skipped_in_json() {
        let msg = Message::user_text(TurnId::now(), "hi");
        let s = serde_json::to_string(&msg).unwrap();
        assert!(
            !s.contains("origin"),
            "default origin should not be serialized: {s}"
        );
    }

    #[test]
    fn watcher_origin_serialized() {
        let mut msg = Message::user_text(TurnId::now(), "watcher event");
        msg.origin = MessageOrigin::Watcher;
        let s = serde_json::to_string(&msg).unwrap();
        assert!(s.contains("\"origin\":\"watcher\""), "{s}");
        let back: Message = serde_json::from_str(&s).unwrap();
        assert_eq!(back.origin, MessageOrigin::Watcher);
    }

    #[test]
    fn old_json_without_origin_defaults_to_user() {
        let json = r#"{"role":"user","parts":[{"type":"text","text":"legacy"}],"turn_id":"019f0000-0000-7000-0000-000000000001"}"#;
        let msg: Message = serde_json::from_str(json).unwrap();
        assert_eq!(msg.origin, MessageOrigin::User);
        assert_eq!(msg.text_concat(), "legacy");
    }

    #[test]
    fn context_record_message_round_trips_as_internal_system_context() {
        let message = Message::context_record(
            TurnId::now(),
            crate::context_plan::ContextRecord::new(
                "session.workspace",
                1,
                crate::context_plan::ContextRecordAuthority::Runtime,
                crate::context_plan::ContextRecordRetention::Latest,
                crate::context_plan::ContextRecordBody::text("/workspace"),
            ),
        );
        let encoded = serde_json::to_string(&message).unwrap();
        let decoded: Message = serde_json::from_str(&encoded).unwrap();

        assert_eq!(decoded, message);
        assert_eq!(decoded.role, MessageRole::System);
        assert_eq!(decoded.origin, MessageOrigin::Internal);
        assert!(decoded.text_concat().contains("/workspace"));
    }

    #[test]
    fn tool_call_intent_normalizes_whitespace_and_caps_unicode_chars() {
        let raw = format!("  inspect\n\t{}  ", "界".repeat(200));
        let intent = ToolCallIntent::new(raw).unwrap();
        assert_eq!(intent.as_str().chars().count(), TOOL_CALL_INTENT_MAX_CHARS);
        assert!(intent.as_str().starts_with("inspect 界"));
        assert!(!intent.as_str().contains('\n'));
    }

    #[test]
    fn legacy_tool_use_defaults_intent_to_none() {
        let part: MessagePart = serde_json::from_value(serde_json::json!({
            "type": "tool_use",
            "id": "call-1",
            "name": "probe",
            "input": {"value": 1}
        }))
        .unwrap();
        assert!(matches!(part, MessagePart::ToolUse { intent: None, .. }));
    }

    #[test]
    fn model_normalization_splits_parallel_results_in_call_order() {
        let turn = TurnId::now();
        let messages = vec![
            Message {
                role: MessageRole::Assistant,
                parts: vec![
                    MessagePart::ToolUse {
                        id: "call-b".into(),
                        name: "probe".into(),
                        input: serde_json::json!({}),
                        intent: None,
                    },
                    MessagePart::ToolUse {
                        id: "call-a".into(),
                        name: "probe".into(),
                        input: serde_json::json!({}),
                        intent: None,
                    },
                ],
                turn_id: turn.clone(),
                origin: MessageOrigin::User,
            },
            Message {
                role: MessageRole::Tool,
                parts: vec![
                    MessagePart::ToolResult {
                        tool_use_id: "call-a".into(),
                        content: "A".into(),
                        is_error: false,
                    },
                    MessagePart::ToolResult {
                        tool_use_id: "call-b".into(),
                        content: "B".into(),
                        is_error: false,
                    },
                ],
                turn_id: turn,
                origin: MessageOrigin::User,
            },
        ];

        let normalized = normalize_tool_pairs_for_model(&messages);
        let results: Vec<(&str, &str)> = normalized
            .iter()
            .flat_map(|message| &message.parts)
            .filter_map(|part| match part {
                MessagePart::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } => Some((tool_use_id.as_str(), content.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(results, vec![("call-b", "B"), ("call-a", "A")]);
        assert_eq!(normalize_tool_pairs_for_model(&normalized), normalized);
    }

    #[test]
    fn model_normalization_preserves_mixed_content_and_drops_orphan_results() {
        let turn = TurnId::now();
        let messages = vec![
            Message {
                role: MessageRole::Assistant,
                parts: vec![
                    MessagePart::Text {
                        text: "checking".into(),
                    },
                    MessagePart::ToolUse {
                        id: "call-ok".into(),
                        name: "probe".into(),
                        input: serde_json::json!({}),
                        intent: None,
                    },
                ],
                turn_id: turn.clone(),
                origin: MessageOrigin::User,
            },
            Message {
                role: MessageRole::Tool,
                parts: vec![
                    MessagePart::Text {
                        text: "preserve me".into(),
                    },
                    MessagePart::ToolResult {
                        tool_use_id: "call-ok".into(),
                        content: "done".into(),
                        is_error: false,
                    },
                    MessagePart::ToolResult {
                        tool_use_id: "orphan".into(),
                        content: "drop me".into(),
                        is_error: false,
                    },
                ],
                turn_id: turn,
                origin: MessageOrigin::Watcher,
            },
            Message {
                role: MessageRole::User,
                parts: Vec::new(),
                turn_id: TurnId::now(),
                origin: MessageOrigin::User,
            },
        ];

        let normalized = normalize_tool_pairs_for_model(&messages);
        assert_eq!(normalized.len(), 3);
        assert_eq!(normalized[0].text_concat(), "checking");
        assert!(matches!(
            &normalized[1].parts[..],
            [MessagePart::ToolResult { tool_use_id, content, .. }]
                if tool_use_id == "call-ok" && content == "done"
        ));
        assert_eq!(normalized[2].role, MessageRole::User);
        assert_eq!(normalized[2].origin, MessageOrigin::Watcher);
        assert_eq!(normalized[2].text_concat(), "preserve me");
        assert!(!normalized.iter().any(|message| {
            message.parts.iter().any(|part| {
                matches!(part, MessagePart::ToolResult { tool_use_id, .. } if tool_use_id == "orphan")
            })
        }));
    }
}
