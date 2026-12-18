//! Authenticated authored queue projection and original Flow edits.

use anyhow::{Result, ensure};
use atman_proto::{JsonRpcError, inbox::*};
use atman_runtime::{
    flow_runtime::catalog::SessionCatalog,
    flow_store::{
        FlowRef,
        inbox::{
            DeliveryMode, InboxDisposition, InboxMove, InboxPayload, OPERATOR_INBOX_MAX_MOVE,
            OPERATOR_INBOX_MAX_TEXT_BYTES, OperatorInboxChange, OperatorInboxEdit, SenderIdentity,
        },
        inbox_view::{InboxHistoryCursor, InboxHistoryItem, InboxSide},
        local_operator::LocalOperator,
        outbox::SendStatus,
    },
};

use super::{SessionService, controls, core_address, events, wire};
use crate::DaemonState;

pub(crate) fn validate(request: &EditFlowInboxRequest) -> Result<(), JsonRpcError> {
    controls::validate_identity(request.request_id)?;
    controls::validate_identity(request.message_id)?;
    let revision = &request.expected_revision;
    if request.expected_head.branch.is_nil()
        || revision.journal_id.is_nil()
        || revision.sequence == 0
        || revision.digest.len() != 64
        || !revision.digest.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(JsonRpcError::invalid_params(
            "inbox edits require the observed history head and message revision",
        ));
    }
    match &request.change {
        FlowInboxChange::EditText { text } if text.len() > OPERATOR_INBOX_MAX_TEXT_BYTES => Err(
            JsonRpcError::invalid_params("inbox edit text exceeds the supported size"),
        ),
        FlowInboxChange::Move { expected_order, .. }
            if !(2..=OPERATOR_INBOX_MAX_MOVE).contains(&expected_order.len()) =>
        {
            Err(JsonRpcError::invalid_params(
                "inbox move requires the complete observed next-turn order",
            ))
        }
        _ => Ok(()),
    }
}

fn delivery(value: DeliveryMode) -> FlowInboxDelivery {
    match value {
        DeliveryMode::NextTurn => FlowInboxDelivery::NextTurn,
        DeliveryMode::AtBoundary => FlowInboxDelivery::AtBoundary,
        DeliveryMode::CourseCorrect => FlowInboxDelivery::CourseCorrect,
        DeliveryMode::Redirect => FlowInboxDelivery::Redirect,
    }
}

pub(super) async fn history(
    state: &DaemonState,
    request: ReadInboxHistory,
) -> Result<serde_json::Value> {
    ensure!(
        (1..=50).contains(&request.limit),
        "invalid inbox history page limit"
    );
    let flow = core_address(request.flow.clone());
    let side = match request.side {
        InboxHistoryDirection::Received => InboxSide::Received,
        InboxHistoryDirection::Sent => InboxSide::Sent,
    };
    let before = request
        .before
        .map(|before| {
            ensure!(
                before.flow == request.flow && before.side == request.side && !before.id.is_nil(),
                "inbox history cursor belongs to another view"
            );
            ensure!(
                before.receipt.journal_id == request.flow.instance_id
                    && before.receipt.sequence > 0
                    && before.receipt.digest.len() == 64
                    && before
                        .receipt
                        .digest
                        .bytes()
                        .all(|byte| byte.is_ascii_hexdigit()),
                "invalid inbox history receipt"
            );
            Ok(InboxHistoryCursor {
                owner: flow.clone(),
                side,
                id: before.id,
                receipt: atman_runtime::event_log::journal::CommitReceipt {
                    journal_id: before.receipt.journal_id,
                    sequence: before.receipt.sequence,
                    digest: before.receipt.digest,
                }
                .into(),
            })
        })
        .transpose()?;
    let catalog = SessionCatalog::new(
        state
            .session_service
            .get()
            .map(|service| service.host.clone()),
        Some(state.data_dir().to_path_buf()),
    );
    let page = catalog
        .inbox_page(&flow, side, before, request.limit, |_| Ok(()))
        .await?;
    let next = page
        .next
        .map(|cursor| {
            Ok::<_, std::io::Error>(InboxHistoryPosition {
                flow: request.flow.clone(),
                side: request.side,
                id: cursor.id,
                receipt: wire::cursor(&cursor.receipt)?,
            })
        })
        .transpose()?;
    Ok(serde_json::to_value(InboxHistoryView {
        flow: request.flow,
        side: request.side,
        cursor: wire::cursor(&page.cursor)?,
        items: page.items.iter().map(history_row).collect(),
        total: page.total,
        next,
    })?)
}

fn history_row(item: &InboxHistoryItem) -> InboxHistoryRow {
    let (id, request, status, timestamp) = match item {
        InboxHistoryItem::Received(entry) => (
            entry.envelope.id,
            &entry.envelope.request,
            match entry.acceptance.disposition {
                InboxDisposition::Pending => "Pending input",
                InboxDisposition::InputCommitted { .. } => "Input committed",
                InboxDisposition::Cancelled { .. } => "Cancelled",
            },
            entry.envelope.accepted_at,
        ),
        InboxHistoryItem::Sent(entry) => (
            entry.intent.request.request_id,
            &entry.intent.request,
            match entry.status {
                SendStatus::PendingDelivery => "Pending delivery",
                SendStatus::Accepted { .. } => "Receiver accepted",
                SendStatus::Failed { .. } => "Delivery failed",
            },
            entry.intent.queued_at,
        ),
    };
    let (kind, text): (&str, std::borrow::Cow<'_, str>) = match &request.payload {
        InboxPayload::UserSubmission { content, .. } => {
            ("User input", content.text.as_str().into())
        }
        InboxPayload::Command { user, .. } => (
            "Command",
            user.as_ref().map_or("", |user| user.text.as_str()).into(),
        ),
        InboxPayload::Invocation { user, .. } => (
            "Invocation",
            user.as_ref().map_or("", |user| user.text.as_str()).into(),
        ),
        InboxPayload::Interjection { text } => ("Interjection", text.as_str().into()),
        InboxPayload::Redirect { target, .. } => ("Redirect", target.as_str().into()),
        InboxPayload::GoalContinuation { text, .. } => ("Goal continuation", text.as_str().into()),
        InboxPayload::GoalResume { objective, .. } => ("Goal resume", objective.as_str().into()),
        InboxPayload::FormReply { .. } => ("Form reply", "".into()),
        InboxPayload::FlowEvent { .. } => ("Flow event", "".into()),
        InboxPayload::Watcher { .. } => ("Watcher", "".into()),
        InboxPayload::ProcessEvent { .. } => ("Process event", "".into()),
        InboxPayload::Timer { .. } => ("Timer", "".into()),
        InboxPayload::Internal { kind, content } if kind == "preview_interaction" => (
            "Preview interaction",
            atman_runtime::preview_store::format_preview_interaction_summary(content)
                .unwrap_or_else(|| {
                    content
                        .get("action")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_owned()
                })
                .into(),
        ),
        InboxPayload::Internal { .. } => ("Internal", "".into()),
    };
    let end = super::floor_char_boundary(&text, 2048);
    InboxHistoryRow {
        id,
        kind: kind.into(),
        status: status.into(),
        timestamp: timestamp.to_rfc3339(),
        sender: match &request.sender {
            SenderIdentity::User(id) => format!("User {id}"),
            SenderIdentity::Host(id) => format!("Host {id}"),
            SenderIdentity::Flow(flow) => format!("Flow {}/{}", flow.session_id, flow.instance_id),
        },
        recipient: super::address(&request.recipient),
        delivery: delivery(request.delivery),
        text: text[..end].to_owned(),
        text_truncated: end < text.len(),
    }
}

pub(super) async fn snapshot(
    state: &DaemonState,
    request: ReadFlowInboxRequest,
) -> Result<serde_json::Value> {
    Ok(serde_json::to_value(
        snapshot_for(state, request, LocalOperator::new(state.operator_id())).await?,
    )?)
}

pub(crate) async fn device_snapshot(
    state: &DaemonState,
    request: ReadFlowInboxRequest,
    operator: LocalOperator,
) -> Result<ReadFlowInboxResponse> {
    let mut view = snapshot_for(state, request, operator).await?;
    let target = core_address(view.flow.clone());
    view.edits_available &= state
        .session_service
        .get()
        .and_then(|service| service.session(target.session_id.0).ok())
        .and_then(|session| session.loaded_flow(&target.instance_id))
        .is_some();
    view.insertion_available &= view.edits_available;
    Ok(view)
}

async fn snapshot_for(
    state: &DaemonState,
    request: ReadFlowInboxRequest,
    operator: LocalOperator,
) -> Result<ReadFlowInboxResponse> {
    let catalog = SessionCatalog::new(
        state
            .session_service
            .get()
            .map(|service| service.host.clone()),
        Some(state.data_dir().to_path_buf()),
    );
    let page = catalog
        .operator_inbox_page(
            &core_address(request.flow.clone()),
            operator,
            request.offset,
        )
        .await?;
    Ok(ReadFlowInboxResponse {
        flow: request.flow,
        cursor: wire::cursor(&page.cursor)?,
        head: wire::head(&page.head),
        items: page
            .items
            .into_iter()
            .map(|item| {
                Ok::<_, std::io::Error>(FlowInboxItem {
                    id: item.id,
                    revision: wire::cursor(&item.revision)?,
                    text: item.text,
                    text_truncated: item.text_truncated,
                    image_count: item.image_count,
                    has_quote: item.has_quote,
                    delivery: delivery(item.delivery),
                    held: item.held,
                    separate_turn: item.separate_turn,
                })
            })
            .collect::<Result<_, _>>()?,
        next_turn_lanes: page.next_turn_lanes,
        offset: page.offset,
        total: page.total,
        edits_available: page.edits_available && !state.is_stopping(),
        insertion_available: page.insertion_available && !state.is_stopping(),
    })
}

pub(crate) async fn edit_device_inbox(
    state: &DaemonState,
    request: EditFlowInboxRequest,
    operator: LocalOperator,
    authorize: impl FnOnce(&FlowRef) -> std::io::Result<()> + Send + 'static,
) -> Result<serde_json::Value, JsonRpcError> {
    let service = state
        .session_service
        .get()
        .ok_or_else(|| JsonRpcError::application("the Flow has no active execution owner"))?;
    service
        .edit_inbox_for(request, operator, true, authorize)
        .await
        .map_err(wire::application_error)
}

impl SessionService {
    pub(super) async fn edit_inbox(
        &self,
        request: EditFlowInboxRequest,
    ) -> Result<serde_json::Value> {
        self.edit_inbox_for(
            request,
            LocalOperator::new(self.operator),
            false,
            |_| Ok(()),
        )
        .await
    }

    async fn edit_inbox_for(
        &self,
        request: EditFlowInboxRequest,
        operator: LocalOperator,
        device: bool,
        authorize: impl FnOnce(&FlowRef) -> std::io::Result<()> + Send + 'static,
    ) -> Result<serde_json::Value> {
        let _operation = self.host.retain_host_operation()?;
        let address = core_address(request.flow.clone());
        let session = self.session(address.session_id.0)?;
        let _owner = session.retain_operation().await?;
        let worker = if device {
            session
                .loaded_flow(&address.instance_id)
                .ok_or_else(|| anyhow::anyhow!("the Flow has no active execution owner"))?
        } else {
            self.host.flow(&address).await?
        };
        let change = match request.change {
            FlowInboxChange::Cancel => OperatorInboxChange::Cancel,
            FlowInboxChange::EditText { text } => OperatorInboxChange::EditText(text),
            FlowInboxChange::SetDelivery { delivery } => {
                OperatorInboxChange::SetDelivery(match delivery {
                    FlowInboxDelivery::NextTurn => DeliveryMode::NextTurn,
                    FlowInboxDelivery::AtBoundary => DeliveryMode::AtBoundary,
                    FlowInboxDelivery::CourseCorrect => DeliveryMode::CourseCorrect,
                    FlowInboxDelivery::Redirect => {
                        anyhow::bail!("redirect requires a newly authored intervention")
                    }
                })
            }
            FlowInboxChange::Move {
                direction,
                expected_order,
            } => OperatorInboxChange::Move {
                direction: match direction {
                    FlowInboxMove::Earlier => InboxMove::Earlier,
                    FlowInboxMove::Later => InboxMove::Later,
                },
                expected_order,
            },
        };
        let receipt = worker
            .edit_operator_inbox_with_authorization(
                operator,
                OperatorInboxEdit {
                    expected_head: wire::core_head(request.expected_head),
                    id: request.request_id,
                    message: request.message_id,
                    expected: events::receipt(request.expected_revision).into(),
                    change,
                },
                authorize,
            )
            .await?;
        Ok(serde_json::to_value(EditFlowInboxResponse {
            flow: request.flow,
            request_id: request.request_id,
            message_id: request.message_id,
            receipt: wire::cursor(&receipt)?,
        })?)
    }
}
