//! A bounded outline and node reader for remote workflows beyond the full graph response limit.

use atman_proto::conversation::{
    ConversationUsageLocator, ConversationWorkflowNode, ConversationWorkflowStatus,
    ConversationWorkflowSummary, ReadConversationWorkflowRequest, WorkflowInspector,
};

use crate::control::RemoteHost;

use super::{
    Action, HubRequest,
    page::{Row, RowKey},
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteWorkflowRequest {
    pub host: RemoteHost,
    pub query: ReadConversationWorkflowRequest,
}

impl RemoteWorkflowRequest {
    pub(crate) fn new(host: RemoteHost, locator: ConversationUsageLocator) -> Self {
        Self {
            host,
            query: ReadConversationWorkflowRequest {
                locator,
                structure: true,
                compact: false,
                summary_only: false,
                expanded_groups: vec![],
                collapsed_groups: vec![],
                offset: 0,
                inspect: None,
            },
        }
    }

    pub(super) fn first(&self) -> Self {
        Self::new(self.host.clone(), self.query.locator.clone())
    }

    fn request(&self, offset: usize, inspect: Option<String>) -> HubRequest {
        HubRequest::RemoteWorkflowOutline(Box::new(Self {
            host: self.host.clone(),
            query: ReadConversationWorkflowRequest {
                offset,
                inspect,
                ..self.query.clone()
            },
        }))
    }
}

pub struct RemoteWorkflowOutline {
    pub request: RemoteWorkflowRequest,
    pub title: String,
    pub summary: Box<ConversationWorkflowSummary>,
    pub rows: Vec<ConversationWorkflowNode>,
    pub inspector: Option<Box<WorkflowInspector>>,
    pub total: usize,
    pub supports_inspection: bool,
}

impl RemoteWorkflowOutline {
    pub(super) fn first(&self) -> HubRequest {
        HubRequest::RemoteWorkflowOutline(Box::new(self.request.first()))
    }

    pub(super) fn next(&self) -> Option<HubRequest> {
        let next = self.request.query.offset + self.rows.len();
        (self.inspector.is_none() && !self.rows.is_empty() && next < self.total)
            .then(|| self.request.request(next, None))
    }

    pub(super) fn rows(&self) -> Vec<Row> {
        if let Some(inspector) = &self.inspector {
            let mut rows = vec![Row {
                key: RowKey::ControlField("workflow outline back".into()),
                title: "Back to Workflow outline".into(),
                detail: inspector.node.label.clone(),
                action: Action::Load(self.request.request(self.request.query.offset, None)),
            }];
            rows.extend(
                inspector
                    .fields
                    .iter()
                    .enumerate()
                    .map(|(index, field)| Row {
                        key: RowKey::ControlField(format!("workflow field {index}")),
                        title: field.name.clone(),
                        detail: field.value.clone(),
                        action: Action::None,
                    }),
            );
            return rows;
        }
        let mut rows = vec![Row {
            key: RowKey::ControlField("workflow summary".into()),
            title: format!(
                "{} · {} nodes · {}s",
                status(self.summary.status),
                self.summary.nodes,
                self.summary.elapsed_secs
            ),
            detail: format!(
                "{} tool calls · ↑ {} · ↓ {}",
                self.summary.calls, self.summary.input, self.summary.output
            ),
            action: Action::None,
        }];
        rows.extend(self.rows.iter().map(|node| {
            let detail = format!(
                "{} · {}{}",
                status(node.status),
                node.kind,
                node.elapsed_ms
                    .map_or_else(String::new, |ms| format!(" · {ms}ms"))
            );
            Row {
                key: RowKey::ControlField(node.id.clone()),
                title: format!("{}{}", node.connector, node.label),
                detail,
                action: if self.supports_inspection {
                    Action::Load(
                        self.request
                            .request(self.request.query.offset, Some(node.id.clone())),
                    )
                } else {
                    Action::Inspect {
                        title: node.label.clone(),
                        body: [
                            node.arguments.as_deref(),
                            node.result.as_deref(),
                            node.permission_detail.as_deref(),
                        ]
                        .into_iter()
                        .flatten()
                        .collect::<Vec<_>>()
                        .join("\n"),
                    }
                },
            }
        }));
        rows
    }
}

fn status(status: ConversationWorkflowStatus) -> &'static str {
    use ConversationWorkflowStatus::*;
    match status {
        Pending => "Pending",
        Running => "Running",
        Ok => "Completed",
        Error => "Failed",
        Cancelled => "Cancelled",
        Empty => "Empty",
    }
}
