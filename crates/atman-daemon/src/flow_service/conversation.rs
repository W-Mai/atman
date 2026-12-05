//! Authenticated, read-only conversation pages for the local browser.

use std::collections::HashMap;
use std::num::NonZeroUsize;

use atman_proto::{
    JsonRpcError,
    conversation::{
        ConversationArtifact, ConversationBefore, ConversationBody,
        ConversationCapacityKind as WireCapacity, ConversationDiffRecord,
        ConversationImageMediaType, ConversationItem, ConversationItemId, ConversationPage,
        ConversationPart, ConversationRole, ConversationWorkMember, ConversationWorkRole,
        ForkRecordSource, ReadConversationArtifactRequest, ReadConversationArtifactResponse,
        ReadConversationImageRequest, ReadConversationImageResponse, ReadConversationRequest,
        ReadConversationResponse,
    },
    history::{HistoryHead, HistorySource},
};
use atman_runtime::{
    flow_runtime::catalog::{
        ConversationArtifactRequest, ConversationArtifactResult, ConversationArtifactVerification,
        ConversationImageRequest, ConversationImageResult, SessionCatalog,
    },
    flow_store::{
        branches::{
            ConversationCapacity, ConversationCapacityKind, ConversationEvidence,
            ConversationItemBody, ConversationItemId as CoreItemId,
            ConversationWorkRole as CoreWorkRole, InheritedLogCursor, RecentConversationPage,
            RecentConversationRequest,
        },
        source_capture::SourceSelection,
    },
    message::{MessagePart, MessageRole},
    projection::flow::FlowRecordId,
    redact::Redactor,
};

use super::{address, core_address, events, floor_char_boundary, wire};
use crate::DaemonState;

mod message_reader;
mod work_diff;
mod work_log;
mod work_usage;
pub(super) use message_reader::{
    TextMode, display_parts, message, slice as message_slice, validate_message,
};
mod workflow_panel;
pub(super) use work_diff::{read as diff, validate as validate_diff};
pub(super) use work_log::{read as log, validate as validate_log};
pub(super) use work_usage::{read as usage, validate as validate_usage};
pub(super) use workflow_panel::{
    read as workflow, read_graph as workflow_graph, validate as validate_workflow,
};

const MAX_TOOL_PREVIEW_BYTES: usize = 2048;

pub(super) async fn read(
    state: &DaemonState,
    wire: ReadConversationRequest,
) -> Result<serde_json::Value, JsonRpcError> {
    let flow = wire.flow.clone();
    let log_only = wire.inherited_logs_after.is_some();
    let include_work_diffs = wire.include_work_diffs && !log_only;
    let include_work_logs = wire.include_work_logs;
    let include_source_parts = wire.include_source_parts || include_work_diffs || include_work_logs;
    let include_tool_input = wire.include_tool_input;
    let redactor = super::overview::flow_redactor(state, &flow);
    let catalog = SessionCatalog::new(None, Some(state.data_dir().to_path_buf()));
    let result = catalog
        .read_cached_conversation(
            core_request(wire)?,
            state.conversation_artifacts.clone(),
            |_| Ok(()),
        )
        .await
        .map_err(|_| {
            JsonRpcError::application("Conversation is unavailable or its history changed")
        })?;
    let result = match result {
        Ok(page) => project(
            page,
            Shown {
                source_parts: include_source_parts,
                tool_input: include_tool_input,
                redactor: &redactor,
            },
            include_work_diffs,
            include_work_logs && !log_only,
        ),
        Err(value) => capacity(flow, value),
    };
    serde_json::to_value(result)
        .map_err(|_| JsonRpcError::internal("Conversation response could not be encoded"))
}

pub(super) fn validate_artifact(
    request: &ReadConversationArtifactRequest,
) -> Result<(), JsonRpcError> {
    let locator = &request.locator;
    if !(4..=32768).contains(&request.limit)
        || request
            .verification
            .as_ref()
            .is_some_and(|step| step.id.is_nil())
        || !valid_part(&locator.source, &locator.head, &locator.item)
        || !locator.id.strip_prefix("out_").is_some_and(|suffix| {
            suffix.len() == 32 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
    {
        return Err(JsonRpcError::invalid_params(
            "artifact range requires an observed conversation result and a bounded byte limit",
        ));
    }
    Ok(())
}

fn valid_part(source: &HistorySource, head: &HistoryHead, item: &ConversationItemId) -> bool {
    !source.branch.is_nil()
        && !head.branch.is_nil()
        && !source.cursor.journal_id.is_nil()
        && item.commit > 0
        && item.commit <= source.cursor.sequence
}

fn core_source(source: &HistorySource) -> SourceSelection {
    SourceSelection {
        flow: core_address(source.flow.clone()),
        branch: source.branch.into(),
        cursor: events::receipt(source.cursor.clone()),
    }
}

pub(super) fn core_item(item: ConversationItemId) -> CoreItemId {
    CoreItemId {
        record: FlowRecordId {
            commit: item.commit,
            fact: item.fact,
            item: item.item,
        },
        message: item.message,
    }
}

pub(super) async fn artifact(
    state: &DaemonState,
    request: ReadConversationArtifactRequest,
) -> Result<serde_json::Value, JsonRpcError> {
    use ReadConversationArtifactResponse as Reply;
    let locator = request.locator;
    let catalog = SessionCatalog::new(None, Some(state.data_dir().to_path_buf()));
    let result = catalog
        .read_conversation_artifact(
            ConversationArtifactRequest {
                source: core_source(&locator.source),
                head: wire::core_head(locator.head.clone()),
                item: core_item(locator.item),
                part: locator.part,
                id: locator.id.clone(),
                offset: request.offset,
                limit: request.limit as usize,
                verification: request.verification.map(|step| {
                    if step.cancel {
                        ConversationArtifactVerification::Cancel(step.id)
                    } else {
                        ConversationArtifactVerification::Read(step.id)
                    }
                }),
            },
            state.conversation_artifacts.clone(),
            |_| Ok(()),
        )
        .await;
    let reply = match result {
        Ok(ConversationArtifactResult::Ready(range)) => Reply::Ready {
            locator: Box::new(locator),
            content: range.content,
            offset: range.offset,
            next_offset: range.next_offset,
            total_bytes: range.total_bytes,
            has_more: range.has_more,
        },
        Ok(ConversationArtifactResult::Capacity(value)) => Reply::Capacity {
            kind: capacity_kind(value.kind),
            required_at_least: value.required_at_least,
            allowed: value.allowed,
        },
        Ok(ConversationArtifactResult::VerificationBudget {
            required,
            allowed,
            progressive,
        }) => Reply::VerificationBudget {
            required,
            allowed,
            progressive,
        },
        Ok(ConversationArtifactResult::Verifying {
            verified_bytes,
            total_bytes,
        }) => Reply::Verifying {
            locator: Box::new(locator),
            verified_bytes,
            total_bytes,
        },
        Ok(ConversationArtifactResult::VerificationCancelled) => Reply::VerificationCancelled,
        Ok(ConversationArtifactResult::SourceChanged) => Reply::SourceChanged,
        Ok(ConversationArtifactResult::ContentChanged) => Reply::ContentChanged,
        Ok(ConversationArtifactResult::InvalidRange) => Reply::InvalidRange,
        Ok(ConversationArtifactResult::Unavailable) | Err(_) => Reply::Unavailable,
    };
    serde_json::to_value(reply)
        .map_err(|_| JsonRpcError::internal("Artifact response could not be encoded"))
}

pub(super) fn validate_image(request: &ReadConversationImageRequest) -> Result<(), JsonRpcError> {
    let locator = &request.locator;
    if !valid_part(&locator.source, &locator.head, &locator.item) {
        return Err(JsonRpcError::invalid_params(
            "image requires an observed conversation part",
        ));
    }
    Ok(())
}

pub(super) async fn image(
    state: &DaemonState,
    request: ReadConversationImageRequest,
) -> Result<serde_json::Value, JsonRpcError> {
    use ReadConversationImageResponse as Reply;

    let locator = request.locator;
    let catalog = SessionCatalog::new(None, Some(state.data_dir().to_path_buf()));
    let result = catalog
        .read_conversation_image(
            ConversationImageRequest {
                source: core_source(&locator.source),
                head: wire::core_head(locator.head.clone()),
                item: core_item(locator.item),
                part: locator.part,
            },
            state.conversation_artifacts.clone(),
            |_| Ok(()),
        )
        .await;
    let reply = match result {
        Ok(ConversationImageResult::Ready { media_type, bytes }) => {
            let (media_type, data_base64) = image_payload(&media_type, &bytes)
                .ok_or_else(|| JsonRpcError::internal("Unsupported retained image type"))?;
            Reply::Ready {
                locator: Box::new(locator),
                media_type,
                data_base64,
            }
        }
        Ok(ConversationImageResult::Capacity(value)) => Reply::Capacity {
            kind: capacity_kind(value.kind),
            required_at_least: value.required_at_least,
            allowed: value.allowed,
        },
        Ok(ConversationImageResult::ByteLimit { allowed }) => Reply::ByteLimit { allowed },
        Ok(ConversationImageResult::SourceChanged) => Reply::SourceChanged,
        Ok(ConversationImageResult::ContentChanged) => Reply::ContentChanged,
        Ok(ConversationImageResult::Unavailable) | Err(_) => Reply::Unavailable,
    };
    serde_json::to_value(reply)
        .map_err(|_| JsonRpcError::internal("Image response could not be encoded"))
}

pub(super) fn image_payload(
    media_type: &str,
    bytes: &[u8],
) -> Option<(ConversationImageMediaType, String)> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let media_type = match media_type {
        "image/png" => ConversationImageMediaType::Png,
        "image/jpeg" => ConversationImageMediaType::Jpeg,
        "image/gif" => ConversationImageMediaType::Gif,
        "image/webp" => ConversationImageMediaType::Webp,
        _ => return None,
    };
    Some((media_type, STANDARD.encode(bytes)))
}

fn core_request(wire: ReadConversationRequest) -> Result<RecentConversationRequest, JsonRpcError> {
    let expected = wire
        .before
        .as_ref()
        .map(|before| core_source(&before.source));
    let inherited_logs_after = wire
        .inherited_logs_after
        .map(|cursor| {
            if !wire.include_work_logs
                || wire.before.is_some()
                || cursor.activation.journal_id != wire.flow.instance_id
                || cursor.activation.sequence == 0
                || cursor.offset == 0
                || blake3::Hash::from_hex(&cursor.activation.digest).is_err()
            {
                return Err(JsonRpcError::invalid_params(
                    "Invalid inherited log directory cursor",
                ));
            }
            Ok(InheritedLogCursor {
                activation: events::receipt(cursor.activation),
                publication_digest: blake3::Hash::from_hex(&cursor.publication_digest)
                    .map_err(|_| JsonRpcError::invalid_params("Invalid Fork publication digest"))?,
                offset: cursor.offset,
            })
        })
        .transpose()?;
    Ok(RecentConversationRequest {
        flow: core_address(wire.flow.clone()),
        expected,
        expected_head: wire
            .before
            .as_ref()
            .map(|before| wire::core_head(before.head.clone())),
        before: wire.before.map(|before| core_item(before.item)),
        limit: NonZeroUsize::new(wire.limit as usize).expect("validated page limit"),
        include_work_logs: wire.include_work_logs,
        inherited_logs_after,
    })
}

fn capacity(
    flow: atman_proto::flows::FlowAddress,
    value: ConversationCapacity,
) -> ReadConversationResponse {
    ReadConversationResponse::Capacity {
        flow,
        kind: capacity_kind(value.kind),
        required_at_least: value.required_at_least,
        allowed: value.allowed,
    }
}

fn capacity_kind(kind: ConversationCapacityKind) -> WireCapacity {
    match kind {
        ConversationCapacityKind::SourceRecord => WireCapacity::SourceRecord,
        ConversationCapacityKind::DecodeWork => WireCapacity::DecodeWork,
        ConversationCapacityKind::RetainedIndex => WireCapacity::RetainedIndex,
        ConversationCapacityKind::BranchMetadata => WireCapacity::BranchMetadata,
        ConversationCapacityKind::SelectionWork => WireCapacity::SelectionWork,
        ConversationCapacityKind::PageSourceBytes => WireCapacity::PageSourceBytes,
        ConversationCapacityKind::ScanBytes => WireCapacity::ScanBytes,
        ConversationCapacityKind::ReadersBusy => WireCapacity::ReadersBusy,
    }
}

fn item_id(value: CoreItemId) -> ConversationItemId {
    ConversationItemId {
        commit: value.record.commit,
        fact: value.record.fact,
        item: value.record.item,
        message: value.message,
    }
}

fn tool_result(
    mut content: String,
    failed: bool,
    tool: Option<String>,
    call_key: Option<String>,
    artifact: Option<ConversationArtifact>,
) -> ConversationPart {
    // Decided on the whole result: the keys that matter can sit behind the cut of the preview.
    // shortcut: a result that was too large is stored as an output reference, and this sees only the
    // reference (`content`, `output_id`, ...), so it never gets a verdict here although the terminal
    // reads the stored output and can. The web then shows such a result as ok. Resolve the reference
    // against the output store before this call when the web needs the verdict.
    let soft_failed = !failed
        && tool.as_deref().is_some_and(|tool| {
            atman_runtime::tools::result_shape::tool_result_failed(tool, &content)
        });
    let end = floor_char_boundary(&content, MAX_TOOL_PREVIEW_BYTES);
    let preview_truncated = end < content.len();
    let recorded_bytes = (preview_truncated && artifact.is_none()).then_some(content.len());
    content.truncate(end);
    ConversationPart::ToolResult {
        failed,
        soft_failed,
        tool,
        call_key,
        preview: (!content.is_empty()).then_some(content),
        preview_truncated,
        recorded_bytes,
        artifact,
    }
}

/// What a page may carry beyond the plain text, and the redactor that every shown text passes.
#[derive(Clone, Copy)]
pub(super) struct Shown<'a> {
    /// Intents, action labels, artifacts and original part ordinals.
    pub source_parts: bool,
    /// The audited fields of each call input. Needs `source_parts`. Never set for a paired device.
    pub tool_input: bool,
    pub redactor: &'a Redactor,
}

/// The built-in value patterns, for a view that has no loaded Flow to take a configured redactor from.
pub(super) fn builtin_redactor() -> &'static Redactor {
    static BUILTIN: std::sync::OnceLock<Redactor> = std::sync::OnceLock::new();
    BUILTIN.get_or_init(Redactor::builtin)
}

/// A model-written intent is shown to a person like any other text: masked by shape and by the
/// Flow's patterns, then held to the length of an intent.
fn shown_intent(text: &str, redactor: &Redactor) -> String {
    atman_runtime::presentation::masked_line(
        text,
        atman_runtime::message::TOOL_CALL_INTENT_MAX_CHARS * 4,
        redactor,
    )
    .0
    .chars()
    .take(atman_runtime::message::TOOL_CALL_INTENT_MAX_CHARS)
    .collect()
}

fn project(
    page: RecentConversationPage,
    shown: Shown<'_>,
    include_work_diffs: bool,
    include_work_logs: bool,
) -> ReadConversationResponse {
    let include_source_parts = shown.source_parts;
    let boundary = page.boundary;
    let flow = address(&boundary.source.flow);
    let source = HistorySource {
        flow: flow.clone(),
        branch: *boundary.source.branch.as_uuid(),
        cursor: events::cursor(&boundary.source.cursor),
    };
    let head = wire::head(&boundary.observed_head);
    let before = page.before.map(|item| ConversationBefore {
        source: source.clone(),
        head: head.clone(),
        item: item_id(item),
    });
    let trailing_bytes = match boundary.evidence {
        ConversationEvidence::DiskPrefix { trailing_bytes } => trailing_bytes,
        ConversationEvidence::OwnerAcknowledged => 0,
    };
    let mut tools = HashMap::new();
    let items = page
        .items
        .into_iter()
        .map(|item| {
            project_item(
                item,
                shown,
                include_source_parts.then_some(&flow),
                &mut tools,
            )
        })
        .collect();
    ReadConversationResponse::Ready {
        page: Box::new(ConversationPage {
            flow,
            source,
            head,
            trailing_bytes,
            items,
            before,
            work_diffs: include_work_diffs
                .then(|| work_diff::project(page.work_diffs, page.work_diffs_truncated)),
            work_logs: include_work_logs
                .then(|| work_log::project(page.work_logs, page.work_logs_truncated)),
            inherited_logs: page.inherited_logs.map(work_log::project_inherited),
        }),
    }
}

/// Items must come oldest first. `tools` maps a call id to the name of the nearest earlier call
/// with that id, so a result can name its tool when the call sits in an earlier item of the same
/// page. Call ids are only unique per run: a reused id takes the latest call seen before the result,
/// and a result listed before its call gets no name from a later one.
pub(super) fn project_item(
    item: atman_runtime::flow_store::branches::ConversationItem,
    shown: Shown<'_>,
    approval_flow: Option<&atman_proto::flows::FlowAddress>,
    tools: &mut HashMap<String, String>,
) -> ConversationItem {
    let Shown {
        source_parts: include_source_parts,
        tool_input,
        redactor,
    } = shown;
    // The input of a call is part of the source parts: asking for it alone gets nothing.
    let include_tool_input = tool_input && include_source_parts;
    let mut source_parts = None;
    let mut image_offsets = Vec::new();
    let mut summary = None;
    let body = match item.body {
        ConversationItemBody::Deferred {
            required_at_least,
            allowed,
        } => ConversationBody::Deferred {
            required_at_least,
            allowed,
        },
        ConversationItemBody::Inline(message) => {
            let role = match message.role {
                MessageRole::User => ConversationRole::User,
                MessageRole::Assistant => ConversationRole::Assistant,
                MessageRole::System => ConversationRole::System,
                MessageRole::Tool => ConversationRole::Tool,
            };
            if include_source_parts
                && item
                    .work
                    .as_ref()
                    .is_some_and(|work| matches!(work.role, CoreWorkRole::FinalAnswer))
            {
                summary = atman_runtime::tools::final_answer::summary(&message)
                    .and_then(atman_runtime::message::ToolCallIntent::new)
                    .map(|intent| shown_intent(intent.as_str(), redactor));
            }
            let authored = message.input_presentation().cloned();
            if let Some(value) = &authored {
                image_offsets.clone_from(&value.image_offsets);
            }
            let mut parts = Vec::new();
            source_parts = include_source_parts.then(Vec::new);
            let mut append = |part, ordinal| {
                parts.push(part);
                if let Some(ordinals) = &mut source_parts {
                    ordinals.push(ordinal);
                }
            };
            if let Some(value) = &authored {
                if let Some(quote) = &value.quote {
                    append(
                        ConversationPart::Quote {
                            text: quote.text.clone(),
                        },
                        None,
                    );
                }
                append(
                    ConversationPart::Text {
                        text: value.prompt.clone(),
                    },
                    None,
                );
            }
            let call_key = |id: &str| {
                item.work
                    .as_ref()
                    .filter(|work| {
                        approval_flow.is_some_and(|flow| address(&work.lease.flow) == *flow)
                    })
                    .and_then(|work| work.publication_run.as_ref())
                    .and_then(|run| super::approvals::tool_call_key(approval_flow?, run.0.0, id))
            };
            for (ordinal, part) in message.parts.into_iter().enumerate() {
                let part = match part {
                    MessagePart::Text { text } if authored.is_none() => {
                        ConversationPart::Text { text }
                    }
                    MessagePart::PeerInput { text, .. } => ConversationPart::Text { text },
                    MessagePart::Thinking { thinking, .. } => {
                        ConversationPart::Thinking { text: thinking }
                    }
                    MessagePart::ToolUse {
                        name,
                        id,
                        intent,
                        input,
                    } => {
                        tools.insert(id.clone(), name.clone());
                        // Only the fields the view lists leave the daemon; see `tool_input_view`.
                        let input = include_tool_input
                            .then(|| {
                                let (_, arguments) =
                                    atman_runtime::presentation::presented_tool_use(&name, &input);
                                atman_runtime::presentation::tool_input_view(arguments, redactor)
                            })
                            .flatten();
                        ConversationPart::ToolCall {
                            action_label: include_source_parts
                                .then(|| super::live::tool_action_label(&name)),
                            name,
                            intent: if include_source_parts {
                                intent.map(|value| shown_intent(value.as_str(), redactor))
                            } else {
                                None
                            },
                            input,
                            approval_key: call_key(&id),
                        }
                    }
                    MessagePart::ToolResult {
                        tool_use_id,
                        content,
                        is_error,
                    } => {
                        let artifact = include_source_parts
                            .then(|| {
                                item.tool_artifacts
                                    .iter()
                                    .find(|artifact| artifact.part as usize == ordinal)
                            })
                            .flatten()
                            .map(|artifact| ConversationArtifact {
                                id: artifact.output.id.clone(),
                                bytes: artifact.output.bytes,
                            });
                        let tool = tools.get(&tool_use_id).cloned();
                        tool_result(content, is_error, tool, call_key(&tool_use_id), artifact)
                    }
                    MessagePart::Image { .. } => ConversationPart::Image,
                    MessagePart::Audio { source } => ConversationPart::Text {
                        text: format!("[Audio · {}]", source.format().mime_type()),
                    },
                    _ => continue,
                };
                append(part, Some(ordinal));
            }
            ConversationBody::Message {
                role,
                turn: message.turn_id.0.0,
                parts,
            }
        }
    };
    ConversationItem {
        id: item_id(item.id),
        body,
        source_parts,
        image_offsets,
        user_turn: item.user_turn.as_ref().map(super::history_wire::cutoff),
        completed_turn: item
            .completed_turn
            .as_ref()
            .map(super::history_wire::cutoff),
        imported_from: item.imported_from.map(|source| ForkRecordSource {
            flow: address(&source.flow),
            receipt: events::cursor(&source.receipt),
            record: ConversationDiffRecord {
                commit: source.record.commit,
                fact: source.record.fact,
                item: source.record.item,
            },
        }),
        work: item
            .work
            .filter(|_| include_source_parts)
            .map(|work| ConversationWorkMember {
                summary,
                lease: super::live::turn(work.lease),
                role: match work.role {
                    CoreWorkRole::Invocation => ConversationWorkRole::Invocation,
                    CoreWorkRole::Work => ConversationWorkRole::Work,
                    CoreWorkRole::FinalAnswer => ConversationWorkRole::FinalAnswer,
                },
                publication: work.publication,
            }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atman_runtime::{
        flow_store::branches::ConversationItem as CoreItem,
        message::{Message, MessageOrigin},
    };

    fn core_item(commit: u64, role: MessageRole, parts: Vec<MessagePart>) -> CoreItem {
        CoreItem {
            id: CoreItemId {
                record: FlowRecordId {
                    commit,
                    fact: 0,
                    item: 0,
                },
                message: 0,
            },
            body: ConversationItemBody::Inline(Message {
                role,
                parts,
                turn_id: atman_rt::TurnId(uuid::Uuid::nil().into()),
                origin: MessageOrigin::default(),
            }),
            work: None,
            user_turn: None,
            completed_turn: None,
            imported_from: None,
            tool_artifacts: Vec::new(),
        }
    }

    fn call(id: &str, name: &str) -> MessagePart {
        MessagePart::ToolUse {
            id: id.into(),
            name: name.into(),
            input: serde_json::json!({}),
            intent: None,
        }
    }

    fn result(id: &str, content: &str, is_error: bool) -> MessagePart {
        MessagePart::ToolResult {
            tool_use_id: id.into(),
            content: content.into(),
            is_error,
        }
    }

    fn plain() -> Shown<'static> {
        Shown {
            source_parts: false,
            tool_input: false,
            redactor: builtin_redactor(),
        }
    }

    fn project_results(items: Vec<CoreItem>) -> Vec<serde_json::Value> {
        let mut tools = HashMap::new();
        items
            .into_iter()
            .flat_map(
                |item| match project_item(item, plain(), None, &mut tools).body {
                    ConversationBody::Message { parts, .. } => parts,
                    ConversationBody::Deferred { .. } => Vec::new(),
                },
            )
            .filter(|part| matches!(part, ConversationPart::ToolResult { .. }))
            .map(|part| serde_json::to_value(part).unwrap())
            .collect()
    }

    #[test]
    fn tool_preview_clips_without_splitting_utf8_and_keeps_original_status() {
        let prefix = "a".repeat(MAX_TOOL_PREVIEW_BYTES - 1);
        let content = format!("{prefix}🦀suffix");
        let recorded = content.len();
        assert_eq!(
            serde_json::to_value(tool_result(content, true, None, None, None)).unwrap(),
            serde_json::json!({
                "kind": "tool_result", "failed": true, "preview": prefix, "preview_truncated": true, "recorded_bytes": recorded,
            })
        );
        assert_eq!(
            serde_json::to_value(tool_result(String::new(), false, None, None, None)).unwrap(),
            serde_json::json!({"kind": "tool_result", "failed": false})
        );
        let literal = "<script>text</script> out_fixture";
        assert_eq!(
            serde_json::to_value(tool_result(literal.into(), false, None, None, None)).unwrap()["preview"],
            literal
        );
    }

    #[test]
    fn a_result_names_its_tool_and_reports_a_failure_the_tool_did_not_flag() {
        let bash = r#"{"handle":"b1","status":"exited","exit_code":2,"output":""}"#;
        let results = project_results(vec![
            core_item(
                1,
                MessageRole::Assistant,
                vec![call("c1", "bash.spawn"), call("c2", "git.push")],
            ),
            core_item(
                2,
                MessageRole::Tool,
                vec![
                    result("c1", bash, false),
                    result("c2", r#"{"ok":true}"#, false),
                    // A call that is not in the page: no name, no verdict.
                    result("gone", bash, false),
                    // A tool error stays `failed` alone, with no second flag.
                    result("c1", bash, true),
                ],
            ),
        ]);
        assert_eq!(results[0]["tool"], "bash.spawn");
        assert_eq!(results[0]["soft_failed"], true);
        assert_eq!(results[0]["failed"], false);
        assert_eq!(results[1]["tool"], "git.push");
        assert!(results[1].get("soft_failed").is_none());
        assert!(results[2].get("tool").is_none() && results[2].get("soft_failed").is_none());
        assert_eq!(results[3]["failed"], true);
        assert!(results[3].get("soft_failed").is_none());
    }

    #[test]
    fn a_reused_call_id_names_the_nearest_earlier_call() {
        let bash = r#"{"handle":"b1","status":"exited","exit_code":2,"output":""}"#;
        let results = project_results(vec![
            // A result listed before any call with its id gets no name.
            core_item(1, MessageRole::Tool, vec![result("c1", bash, false)]),
            core_item(2, MessageRole::Assistant, vec![call("c1", "bash.spawn")]),
            core_item(3, MessageRole::Tool, vec![result("c1", bash, false)]),
            // The same id again in a later run.
            core_item(4, MessageRole::Assistant, vec![call("c1", "fs.read")]),
            core_item(5, MessageRole::Tool, vec![result("c1", bash, false)]),
            // A result that comes before the call of a later run keeps the earlier name.
            core_item(6, MessageRole::Tool, vec![result("c1", bash, false)]),
            core_item(7, MessageRole::Assistant, vec![call("c1", "bash.spawn")]),
        ]);
        assert!(results[0].get("tool").is_none() && results[0].get("soft_failed").is_none());
        assert_eq!(results[1]["tool"], "bash.spawn");
        assert_eq!(results[1]["soft_failed"], true);
        assert_eq!(results[2]["tool"], "fs.read");
        assert!(results[2].get("soft_failed").is_none());
        assert_eq!(results[3]["tool"], "fs.read");
    }

    #[test]
    fn a_quick_ask_result_names_the_call_of_an_earlier_batch() {
        use atman_runtime::flow_store::position::{
            FlowBatch, FlowPage, FlowPosition, TransientPosition,
        };
        let bash = r#"{"handle":"b1","status":"exited","exit_code":2,"output":""}"#;
        let batch = |sequence: u64, facts| FlowBatch {
            receipt: FlowPosition::Transient {
                transient: TransientPosition {
                    host_generation: uuid::Uuid::nil(),
                    flow_id: uuid::Uuid::nil(),
                    sequence,
                    digest: String::new(),
                },
            },
            facts,
        };
        let page = FlowPage {
            batches: vec![
                batch(
                    1,
                    vec![core_item(
                        1,
                        MessageRole::Assistant,
                        vec![call("c1", "bash.spawn")],
                    )],
                ),
                batch(
                    2,
                    vec![core_item(
                        2,
                        MessageRole::Tool,
                        vec![result("c1", bash, false)],
                    )],
                ),
            ],
            next: None,
            has_more: false,
        };
        let atman_proto::questions::QuestionTranscriptState::Ready { batches, .. } =
            super::super::questions::project_page(page).unwrap()
        else {
            panic!("expected a ready page");
        };
        let ConversationBody::Message { parts, .. } = &batches[1].items[0].body else {
            panic!("expected a message");
        };
        let part = serde_json::to_value(&parts[0]).unwrap();
        assert_eq!(part["tool"], "bash.spawn");
        assert_eq!(part["soft_failed"], true);
    }

    #[test]
    fn a_result_stored_as_an_output_reference_gets_no_verdict_yet() {
        // Pins the known gap: the exit code sits in the stored output, not in the reference.
        let reference = serde_json::json!({
            "content": r#"{"exit":101,"timed_out":false}"#,
            "output_id": "out_0123456789abcdef",
            "total_bytes": 30_000,
        })
        .to_string();
        let results = project_results(vec![
            core_item(1, MessageRole::Assistant, vec![call("t", "test.run")]),
            core_item(2, MessageRole::Tool, vec![result("t", &reference, false)]),
        ]);
        assert_eq!(results[0]["tool"], "test.run");
        assert!(results[0].get("soft_failed").is_none());
    }

    fn call_with(id: &str, name: &str, input: serde_json::Value, intent: &str) -> MessagePart {
        MessagePart::ToolUse {
            id: id.into(),
            name: name.into(),
            input,
            intent: atman_runtime::message::ToolCallIntent::new(intent),
        }
    }

    /// The `ToolCall` parts of one item, as JSON, for the given flags.
    fn project_calls(
        parts: Vec<MessagePart>,
        source_parts: bool,
        tool_input: bool,
    ) -> Vec<serde_json::Value> {
        let shown = Shown {
            source_parts,
            tool_input,
            redactor: builtin_redactor(),
        };
        let item = core_item(1, MessageRole::Assistant, parts);
        let ConversationBody::Message { parts, .. } =
            project_item(item, shown, None, &mut HashMap::new()).body
        else {
            panic!("expected a message");
        };
        parts
            .iter()
            .map(|part| serde_json::to_value(part).unwrap())
            .collect()
    }

    #[test]
    fn a_call_carries_only_the_listed_input_fields_and_only_when_asked() {
        let input = serde_json::json!({
            "cmd": "DB_PASS=hunter2222 psql --password hunter2222 -h db",
            "cwd": "/work",
            "content": "fn main() {}",
            "new_str": "secret body sk-abcdefghijklmnop1234567890",
            "env": {"API_KEY": "abc"},
            "token": "tok_0123456789",
        });
        let calls = || vec![call_with("c1", "bash.spawn", input.clone(), "run the db")];
        let shown = project_calls(calls(), true, true);
        assert_eq!(
            shown[0]["input"],
            serde_json::json!({"cmd": "DB_PASS=•••••••• psql --password •••••••• -h db", "cwd": "/work"})
        );
        // Not asked for, or asked for without source parts: no input key at all.
        assert!(
            project_calls(calls(), true, false)[0]
                .get("input")
                .is_none()
        );
        assert!(
            project_calls(calls(), false, true)[0]
                .get("input")
                .is_none()
        );
        // Nothing unlisted anywhere in the part, whatever its name.
        let text = shown[0].to_string();
        for leaked in [
            "fn main",
            "secret body",
            "tok_0123456789",
            "API_KEY",
            "hunter2222",
        ] {
            assert!(!text.contains(leaked), "{leaked} in {text}");
        }
        // An input with no listed field has no `input`.
        let bare = vec![call_with(
            "c1",
            "fs.write",
            serde_json::json!({"content": "x"}),
            "write",
        )];
        assert!(project_calls(bare, true, true)[0].get("input").is_none());
    }

    #[test]
    fn a_capability_call_shows_the_input_of_its_target() {
        let input = serde_json::json!({"ref": {"name": "fs.read"}, "input": {"path": "src/a.rs", "content": "x"}});
        let shown = project_calls(
            vec![call_with("c1", "capability.call", input, "read")],
            true,
            true,
        );
        assert_eq!(shown[0]["name"], "capability.call");
        assert_eq!(shown[0]["input"], serde_json::json!({"path": "src/a.rs"}));
    }

    #[test]
    fn an_intent_is_masked_in_the_daemon_and_held_to_its_length() {
        let intent = "deploy sk-abcdefghijklmnop1234567890 with API_KEY=abc123 --password hunter2222 to https://bob:pw@h.test/x?token=t0k3n";
        for tool_input in [false, true] {
            let shown = project_calls(
                vec![call_with("c1", "bash.spawn", serde_json::json!({}), intent)],
                true,
                tool_input,
            );
            let text = shown[0]["intent"].as_str().unwrap();
            for secret in [
                "abc123",
                "hunter2222",
                "bob:pw",
                "t0k3n",
                "abcdefghijklmnop",
            ] {
                assert!(!text.contains(secret), "{secret} in {text}");
            }
            assert!(
                text.starts_with("deploy ") && text.chars().count() <= 120,
                "{text}"
            );
        }
        // Without source parts there is no intent to mask.
        let plain = project_calls(
            vec![call_with("c1", "bash.spawn", serde_json::json!({}), intent)],
            false,
            false,
        );
        assert!(plain[0].get("intent").is_none());
        // Masking can make a text longer: it is still held to the length of an intent.
        let grown = atman_runtime::message::ToolCallIntent::new("token=a ".repeat(15)).unwrap();
        let shown = shown_intent(grown.as_str(), builtin_redactor());
        assert_eq!(shown.chars().count(), 120);
        // A short plain intent is shown as written.
        assert_eq!(
            shown_intent("read the config", builtin_redactor()),
            "read the config"
        );
    }

    #[test]
    fn the_failure_is_read_on_the_whole_result_not_on_the_cut_preview() {
        // `exit` comes after a long value, so it is behind the 2048-byte cut.
        let content = format!(
            r#"{{"stdout_tail":"{}","exit":101,"timed_out":false}}"#,
            "x".repeat(MAX_TOOL_PREVIEW_BYTES * 2)
        );
        let results = project_results(vec![
            core_item(1, MessageRole::Assistant, vec![call("t", "test.run")]),
            core_item(2, MessageRole::Tool, vec![result("t", &content, false)]),
        ]);
        assert_eq!(results[0]["preview_truncated"], true);
        assert_eq!(results[0]["soft_failed"], true);
        assert!(!results[0]["preview"].as_str().unwrap().contains("101"));
    }
}
