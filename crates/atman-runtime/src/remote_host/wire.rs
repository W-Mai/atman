//! Strictly typed wire DTOs mirroring `atman-proto` JSON-RPC 2.0 contracts.
//!
//! Keeping deserialization typed here prevents silent field-name drift against `atman-daemon`.

use serde::Deserialize;
use uuid::Uuid;

use crate::message::{Message, MessageOrigin, MessagePart, MessageRole, ToolCallIntent};

#[derive(Debug, Deserialize)]
pub(super) struct WireFlowAddress {
    pub session_id: Uuid,
    pub instance_id: Uuid,
}

#[derive(Debug, Deserialize)]
pub(super) struct WirePersistentSessionSummary {
    #[serde(default)]
    pub default_flow: Option<Uuid>,
    #[serde(default)]
    pub flow_count: Option<usize>,
    #[serde(default)]
    pub loaded_flows: Option<usize>,
    #[serde(default)]
    pub unavailable: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct WireSessionSummary {
    #[serde(alias = "session_id")]
    pub id: Uuid,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub project_root: Option<String>,
    #[serde(default)]
    pub status: Option<serde_json::Value>,
    #[serde(default)]
    pub first_ts: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub default_flow: Option<Uuid>,
    #[serde(default)]
    pub persistent: Option<WirePersistentSessionSummary>,
}

impl WireSessionSummary {
    pub(super) fn resolved_default_flow(&self) -> Option<Uuid> {
        self.persistent
            .as_ref()
            .and_then(|p| p.default_flow)
            .or(self.default_flow)
    }

    pub(super) fn resolved_status(&self) -> Option<String> {
        self.status.as_ref().map(summarize_json_enum)
    }

    pub(super) fn resolved_timestamp(&self) -> Option<String> {
        self.updated_at.clone().or_else(|| self.first_ts.clone())
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct WireHostSessionsPage {
    #[serde(default)]
    pub sessions: Vec<WireSessionSummary>,
    #[serde(default)]
    pub next: Option<Uuid>,
    #[serde(default)]
    pub total: usize,
}

#[derive(Debug, Deserialize)]
pub(super) struct WireFlowMapNode {
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct WireFlowListEntry {
    #[serde(default)]
    pub historical: bool,
    pub flow: WireFlowAddress,
    #[serde(default)]
    pub map: Option<WireFlowMapNode>,
    #[serde(default)]
    pub entry: Option<String>,
    #[serde(default)]
    pub execution: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
pub(super) struct WireFlowListPage {
    #[serde(default)]
    pub instances: Vec<WireFlowListEntry>,
    #[serde(default)]
    pub next: Option<Uuid>,
    #[serde(default)]
    pub total: usize,
    #[serde(default)]
    pub catalog: Option<serde_json::Value>,
    #[serde(default)]
    pub default_flow: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct WireFlowExecution {
    #[allow(dead_code)]
    flow: WireFlowAddress,
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub loaded: bool,
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub phase: String,
    #[serde(default)]
    pub active_turn: Option<Uuid>,
    #[serde(default)]
    pub interruption: Option<serde_json::Value>,
}

impl WireFlowExecution {
    pub(crate) fn is_active_turn_phase(&self) -> bool {
        matches!(
            self.phase.as_str(),
            "running" | "waiting" | "finishing" | "cancelling"
        )
    }

    pub(super) fn is_finishing_phase(&self) -> bool {
        matches!(self.phase.as_str(), "finishing" | "cancelling")
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct WireInputTurn {
    pub turn: Uuid,
    #[allow(dead_code)]
    pub run: Uuid,
    #[allow(dead_code)]
    pub epoch: u64,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(super) enum WireInputConsumption {
    Pending,
    Cancelled {},
    Committed { lease: WireInputTurn },
}

#[derive(Debug, Deserialize)]
pub(super) struct WireInputObservation {
    #[allow(dead_code)]
    pub message_id: Uuid,
    pub input: WireInputConsumption,
}

#[derive(Debug, Deserialize)]
pub(super) struct WireInputStatusResponse {
    #[serde(default)]
    pub observation: Option<WireInputObservation>,
}

#[derive(Debug, Deserialize)]
pub(super) struct WireFlowOutputPage {
    #[serde(default)]
    pub messages: Vec<serde_json::Value>,
    #[serde(default)]
    pub next: Option<Uuid>,
    #[serde(default)]
    pub has_more: bool,
}

/// One decoded public `FinalAnswer` publication from remote `flow.output`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PublishedOutputItem {
    pub publication_id: Option<Uuid>,
    pub turn_id: Option<Uuid>,
    pub text: String,
}

/// Decode a single item from `FlowOutputPage.messages`, handling real `PublishedMessage`
/// (`{ publication: { id, lease: { turn }, message: { parts } }, receipt }`) as primary format
/// with flat fallbacks for legacy payloads.
pub(super) fn extract_published_message(raw: &serde_json::Value) -> PublishedOutputItem {
    let pub_obj = raw.get("publication").unwrap_or(raw);
    let publication_id = pub_obj
        .get("id")
        .or_else(|| raw.get("publication_id"))
        .or_else(|| raw.get("id"))
        .and_then(serde_json::Value::as_str)
        .and_then(|s| Uuid::parse_str(s).ok());
    let turn_id = pub_obj
        .get("lease")
        .and_then(|l| l.get("turn"))
        .or_else(|| pub_obj.get("message").and_then(|m| m.get("turn_id")))
        .or_else(|| raw.get("turn_id"))
        .and_then(serde_json::Value::as_str)
        .and_then(|s| Uuid::parse_str(s).ok());
    let text = extract_message_text(pub_obj);
    PublishedOutputItem {
        publication_id,
        turn_id,
        text,
    }
}

fn extract_message_text(obj: &serde_json::Value) -> String {
    if let Some(parts) = obj
        .get("message")
        .and_then(|m| m.get("parts"))
        .or_else(|| obj.get("parts"))
        .and_then(serde_json::Value::as_array)
    {
        let mut text_chunks = Vec::new();
        let mut summary_chunks = Vec::new();
        for part in parts {
            let kind = part
                .get("type")
                .or_else(|| part.get("kind"))
                .and_then(serde_json::Value::as_str);
            let Some(text) = part.get("text").and_then(serde_json::Value::as_str) else {
                continue;
            };
            if text.is_empty() {
                continue;
            }
            match kind {
                Some("text") | None => text_chunks.push(text),
                Some("final_answer_summary") => summary_chunks.push(text),
                _ => {}
            }
        }
        return if !text_chunks.is_empty() {
            text_chunks.join("\n")
        } else {
            summary_chunks.join("\n")
        };
    }
    if let Some(text) = obj.get("text").and_then(serde_json::Value::as_str) {
        return text.to_owned();
    }
    if let Some(content) = obj.get("content").and_then(serde_json::Value::as_str) {
        return content.to_owned();
    }
    String::new()
}

#[derive(Debug, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(super) enum WireConversationResponse {
    Ready {
        page: WireConversationPage,
    },
    Capacity {
        kind: String,
        required_at_least: usize,
        allowed: usize,
    },
}

#[derive(Debug, Deserialize)]
pub(super) struct WireConversationPage {
    #[serde(default)]
    pub head: Option<serde_json::Value>,
    #[serde(default)]
    pub items: Vec<WireConversationItem>,
    #[serde(default)]
    pub before: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
pub(super) struct WireConversationItem {
    pub body: WireConversationBody,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum WireConversationBody {
    Message {
        role: String,
        turn: Uuid,
        #[serde(default)]
        parts: Vec<WireConversationPart>,
    },
    Deferred {},
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum WireConversationPart {
    Text {
        text: String,
    },
    Quote {
        text: String,
    },
    Thinking {
        text: String,
    },
    ToolCall {
        name: String,
        #[serde(default)]
        intent: Option<String>,
        #[serde(default)]
        input: Option<serde_json::Value>,
    },
    ToolResult {
        #[serde(default)]
        failed: bool,
        #[serde(default)]
        tool: Option<String>,
        #[serde(default)]
        call_key: Option<String>,
        #[serde(default)]
        preview: Option<String>,
    },
    Image,
    #[serde(other)]
    Other,
}

/// Convert a wire `ConversationItem` from remote `flow.conversation` into a runtime `Message`
/// so `memory.history.read` and `memory.history.count` produce identical output locally & remotely.
pub(super) fn conversation_item_to_message(item: WireConversationItem) -> Option<Message> {
    let WireConversationBody::Message { role, turn, parts } = item.body else {
        return None;
    };
    let msg_role = match role.as_str() {
        "user" => MessageRole::User,
        "assistant" => MessageRole::Assistant,
        "system" => MessageRole::System,
        "tool" => MessageRole::Tool,
        _ => return None,
    };
    let mut out_parts = Vec::with_capacity(parts.len());
    for (idx, part) in parts.into_iter().enumerate() {
        match part {
            WireConversationPart::Text { text } => {
                out_parts.push(MessagePart::Text { text });
            }
            WireConversationPart::Quote { text } => {
                out_parts.push(MessagePart::Text {
                    text: format!("> {text}"),
                });
            }
            WireConversationPart::Thinking { text } => {
                out_parts.push(MessagePart::Thinking {
                    thinking: text,
                    signature: None,
                });
            }
            WireConversationPart::ToolCall {
                name,
                intent,
                input,
            } => {
                out_parts.push(MessagePart::ToolUse {
                    id: format!("remote_call_{}_{idx}", turn.simple()),
                    name,
                    input: input.unwrap_or_else(|| serde_json::json!({})),
                    intent: intent.and_then(ToolCallIntent::new),
                });
            }
            WireConversationPart::ToolResult {
                failed,
                tool,
                call_key,
                preview,
            } => {
                out_parts.push(MessagePart::ToolResult {
                    tool_use_id: call_key
                        .or(tool)
                        .unwrap_or_else(|| format!("remote_res_{}_{idx}", turn.simple())),
                    content: preview.unwrap_or_default(),
                    is_error: failed,
                });
            }
            WireConversationPart::Image => {
                out_parts.push(MessagePart::Text {
                    text: "[image]".into(),
                });
            }
            WireConversationPart::Other => {}
        }
    }
    Some(Message {
        role: msg_role,
        parts: out_parts,
        turn_id: atman_rt::TurnId(turn.into()),
        origin: MessageOrigin::default(),
    })
}

#[derive(Debug, Deserialize)]
pub(super) struct WireSearchHistoryHit {
    pub session: String,
    pub sequence: u64,
    pub kind: String,
    pub time: String,
    pub snippet: String,
    #[serde(default)]
    pub preview: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct WireSearchHistoryResponse {
    #[serde(default)]
    pub hits: Vec<WireSearchHistoryHit>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Wire shape for `flow.overview` (`atman_proto::overview::FlowOverviewResponse`).
/// Works read-only on BOTH cold/detached and live/attached sessions without opening an owner.
#[derive(Debug, Deserialize)]
pub(super) struct WireFlowOverviewResponse {
    #[serde(default)]
    pub project_root: Option<WireOverviewText>,
    #[serde(default)]
    pub goal: Option<WireOverviewGoal>,
}

#[derive(Debug, Deserialize)]
pub(super) struct WireOverviewText {
    pub text: String,
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Deserialize)]
pub(super) struct WireOverviewGoal {
    pub id: String,
    pub revision: u64,
    pub objective: WireOverviewText,
    pub status: String,
    #[serde(default)]
    pub pause_reason: Option<String>,
}

fn summarize_json_enum(value: &serde_json::Value) -> String {
    if let Some(s) = value.as_str() {
        return s.to_owned();
    }
    if let Some(obj) = value.as_object() {
        if let Some(open) = obj.get("open") {
            return summarize_json_enum(open);
        }
        if let Some((key, _)) = obj.iter().next() {
            return key.clone();
        }
    }
    "unknown".into()
}

#[derive(Debug, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(super) enum WireApprovalQueueResponse {
    Ready {
        #[serde(default)]
        requests: Vec<WireApprovalRow>,
    },
    Unavailable {},
    Capacity {},
}

#[derive(Debug, Deserialize)]
pub(super) struct WireApprovalRow {
    pub request_id: Uuid,
    pub revision: u64,
    pub tool: String,
    #[serde(default)]
    pub detail: WireApprovalDetail,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct WireApprovalDetail {
    #[serde(default)]
    pub intent: Option<String>,
    #[serde(default)]
    pub preview: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(super) enum WireInteractionsResponse {
    Ready {
        #[serde(default)]
        forms: Vec<WireFlowForm>,
        #[serde(default)]
        compact: Option<WireCompactReview>,
    },
    Unavailable {},
    SourceChanged {},
}

#[derive(Debug, Deserialize)]
pub(super) struct WireFlowForm {
    pub id: Uuid,
    pub timing: String,
    #[serde(default)]
    pub questions: Vec<WireFlowFormQuestion>,
}

#[derive(Debug, Deserialize)]
pub(super) struct WireFlowFormQuestion {
    pub prompt: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct WireCompactReview {
    pub id: Uuid,
    #[serde(default)]
    pub slice_count: usize,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct WireTerminalTask {
    pub id: Uuid,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub finished: bool,
}

#[derive(Debug, Deserialize)]
pub(super) struct WireTerminalDirectory {
    #[serde(default)]
    pub tasks: Vec<WireTerminalTask>,
}

#[derive(Debug, Deserialize)]
pub(super) struct WireTerminalRun {
    #[serde(default)]
    pub text: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct WireTerminalFrame {
    pub task: WireTerminalTask,
    #[serde(default)]
    pub revision: String,
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub lines: Option<Vec<Vec<WireTerminalRun>>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_real_published_message_wire_shape() {
        let pub_id = Uuid::now_v7();
        let turn_id = Uuid::now_v7();
        let wire = serde_json::json!({
            "publication": {
                "id": pub_id,
                "lease": { "turn": turn_id, "run": Uuid::now_v7(), "epoch": 1 },
                "run": Uuid::now_v7(),
                "message": {
                    "role": "assistant",
                    "turn_id": turn_id,
                    "origin": "final_answer",
                    "parts": [
                        { "type": "thinking", "thinking": "internal thought" },
                        { "type": "text", "text": "hello from remote" },
                        { "type": "final_answer_summary", "text": "hello" }
                    ]
                }
            },
            "receipt": { "journal_id": Uuid::now_v7(), "sequence": 7, "digest": "abc" }
        });
        let decoded = extract_published_message(&wire);
        assert_eq!(decoded.publication_id, Some(pub_id));
        assert_eq!(decoded.turn_id, Some(turn_id));
        assert_eq!(decoded.text, "hello from remote");
    }

    #[test]
    fn decodes_real_session_summary_persistent_default_flow() {
        let sid = Uuid::now_v7();
        let fid = Uuid::now_v7();
        let wire = serde_json::json!({
            "sessions": [{
                "id": sid,
                "title": "Server Work",
                "project_root": "/srv/app",
                "status": "idle",
                "first_ts": "2026-12-16T00:00:00Z",
                "persistent": {
                    "default_flow": fid,
                    "flow_count": 1,
                    "loaded_flows": 0
                }
            }],
            "next": sid,
            "total": 55
        });
        let page: WireHostSessionsPage = serde_json::from_value(wire).unwrap();
        assert_eq!(page.total, 55);
        assert_eq!(page.next, Some(sid));
        assert_eq!(page.sessions.len(), 1);
        assert_eq!(page.sessions[0].resolved_default_flow(), Some(fid));
        assert_eq!(
            page.sessions[0].resolved_timestamp().as_deref(),
            Some("2026-12-16T00:00:00Z")
        );
    }

    #[test]
    fn decodes_real_flow_list_page_instances_field() {
        let sid = Uuid::now_v7();
        let fid = Uuid::now_v7();
        let wire = serde_json::json!({
            "instances": [{
                "historical": false,
                "flow": { "session_id": sid, "instance_id": fid },
                "entry": "agent"
            }],
            "next": null,
            "total": 1,
            "default_flow": fid
        });
        let page: WireFlowListPage = serde_json::from_value(wire).unwrap();
        assert_eq!(page.default_flow, Some(fid));
        assert_eq!(page.instances.len(), 1);
        assert_eq!(page.instances[0].flow.instance_id, fid);
    }
}
