use atman_proto::conversation::{
    ConversationCapacityKind, ConversationWorkflowNode, ConversationWorkflowStatus as Status,
    ConversationWorkflowSummary, ReadConversationWorkflowRequest,
    ReadConversationWorkflowResponse as Reply, WorkflowApprovalBadge, WorkflowApprovalState,
};
use atman_runtime::{
    flow_runtime::catalog::ConversationUsageResult,
    nodegraph::NodeKind,
    projection::{
        workflow::{WorkflowAggregateStatus, WorkflowProjection},
        workflow_outline::{self, Outline},
    },
    workflow::{ApprovalState, NodeStatus, Parallelism, WorkflowNodeKind, WorkflowPermissionState},
};

use super::*;

const PAGE: usize = 96;
const ID_BYTES: usize = 1024;

pub(in crate::flow_service) fn validate(
    request: &ReadConversationWorkflowRequest,
) -> Result<(), JsonRpcError> {
    work_usage::validate_locator(&request.locator)?;
    if request.compact && (request.offset != 0 || request.structure) {
        return Err(JsonRpcError::invalid_params(
            "invalid compact workflow window",
        ));
    }
    if request.summary_only
        && (request.offset != 0
            || request.structure
            || request.inspect.is_some()
            || !request.expanded_groups.is_empty()
            || !request.collapsed_groups.is_empty())
    {
        return Err(JsonRpcError::invalid_params(
            "A workflow summary has no outline selection",
        ));
    }
    if request
        .inspect
        .as_ref()
        .is_some_and(|id| id.is_empty() || id.len() > ID_BYTES)
        || request.expanded_groups.len() > 64
        || request.collapsed_groups.len() > 64
        || request
            .collapsed_groups
            .iter()
            .any(|id| request.expanded_groups.contains(id))
        || request
            .expanded_groups
            .iter()
            .chain(&request.collapsed_groups)
            .any(|id| id.is_empty() || id.len() > ID_BYTES)
    {
        return Err(JsonRpcError::invalid_params(
            "invalid workflow group selection",
        ));
    }
    Ok(())
}

fn preview(value: &str) -> String {
    let mut chars = value.chars();
    let mut text: String = chars.by_ref().take(512).collect();
    if chars.next().is_some() {
        text.push('…');
    }
    text
}

fn project_node(
    graph: &WorkflowProjection,
    node: &atman_runtime::workflow::WorkflowNode,
    wrapper: Option<&atman_runtime::workflow::WorkflowNode>,
    depth: usize,
    connector: String,
    completed_group: usize,
) -> ConversationWorkflowNode {
    let wrapper = wrapper.or_else(|| workflow_outline::wrapper_for(graph, &node.id));
    let arguments = match &node.kind {
        WorkflowNodeKind::ToolCall { args_preview, .. } => Some(args_preview),
        WorkflowNodeKind::Stmt {
            node_kind: NodeKind::When { condition_preview },
        } => Some(condition_preview),
        _ => None,
    };
    let audit = graph.permission_request_for_node(&node.id);
    let approval = workflow_outline::row_approval(node, audit);
    let permission = audit
        .map(|request| match request.state {
            WorkflowPermissionState::Pending => "Pending",
            WorkflowPermissionState::Approved => "Approved",
            WorkflowPermissionState::Denied => "Denied",
            WorkflowPermissionState::Cancelled => "Cancelled",
            WorkflowPermissionState::Interrupted => "Interrupted",
            WorkflowPermissionState::Unrestricted => "Unrestricted",
        })
        .or_else(|| {
            approval.map(|approval| match approval {
                ApprovalState::Pending { .. } => "Pending",
                ApprovalState::Approved => "Approved",
                ApprovalState::Denied { .. } => "Denied",
            })
        });
    ConversationWorkflowNode {
        id: node.id.clone(),
        label: preview(&workflow_outline::label(node)),
        kind: workflow_outline::kind_name(node).into(),
        status: match node.status {
            NodeStatus::Ok => Status::Ok,
            NodeStatus::Pending => Status::Pending,
            NodeStatus::Running => Status::Running,
            NodeStatus::Err => Status::Error,
            NodeStatus::Cancelled => Status::Cancelled,
        },
        depth,
        connector,
        has_children: !node.children.is_empty(),
        current: workflow_outline::is_current(node),
        completed_group,
        group_open: None,
        parallel: node.parallelism == Parallelism::Parallel,
        elapsed_ms: node
            .started_at
            .zip(node.ended_at)
            .map(|(a, b)| (b - a).num_milliseconds().max(0) as u64),
        arguments: arguments
            .filter(|value| !value.is_empty())
            .map(|value| preview(value)),
        result: workflow_outline::result_preview(node, wrapper).map(preview),
        permission: permission.map(str::to_owned),
        approval_badge: if completed_group > 0 {
            None
        } else {
            approval.map(|approval| WorkflowApprovalBadge {
                state: match approval {
                    ApprovalState::Pending { .. } => WorkflowApprovalState::Pending,
                    ApprovalState::Approved => WorkflowApprovalState::Approved,
                    ApprovalState::Denied { .. } => WorkflowApprovalState::Denied,
                },
                grouped: audit.is_some_and(|r| !r.payload.group_ids.is_empty()),
                pending_user_request: audit
                    .and_then(|r| r.pending_user_id())
                    .map(ToString::to_string),
            })
        },
        permission_detail: audit.map(|request| {
            use atman_runtime::{
                permission::ExecutionBoundary,
                permission_audit::{PermissionAuditScope, PermissionAuditTarget},
            };
            let audit = &request.payload;
            let mut lines = vec![format!(
                "Target  {}",
                match &audit.target {
                    PermissionAuditTarget::User => "User".into(),
                    PermissionAuditTarget::Flow { run_id } => format!("Flow {}", run_id.0),
                }
            )];
            if let Some(scope) = &audit.scope {
                lines.push(format!(
                    "Scope   {}",
                    match scope {
                        PermissionAuditScope::CurrentCall => "Current call".into(),
                        PermissionAuditScope::ChildRunSameTool { run_id, tool_name } =>
                            format!("{} in {}", preview(tool_name), run_id.0),
                        PermissionAuditScope::ChildRunSamePathRule {
                            run_id,
                            tool_name,
                            workspace_relative_path,
                        } => format!(
                            "{} · {} in {}",
                            preview(tool_name),
                            preview(workspace_relative_path),
                            run_id.0
                        ),
                        PermissionAuditScope::SessionFlowAccess => {
                            "Target session flow access".into()
                        }
                    }
                ));
            }
            if let Some(boundary) = audit.execution_boundary {
                lines.push(format!(
                    "Execution  {}",
                    match boundary {
                        ExecutionBoundary::Sandboxed => "Sandboxed",
                        ExecutionBoundary::Direct => "Direct",
                    }
                ));
            }
            if let Some(reason) = &audit.reason {
                lines.push(preview(reason));
            }
            lines.join("\n")
        }),
        model: node
            .llm_stats
            .as_ref()
            .or_else(|| wrapper.and_then(|node| node.llm_stats.as_ref()))
            .map(|stats| preview(&stats.model)),
    }
}

fn heading_summary(graph: &WorkflowProjection) -> ConversationWorkflowSummary {
    let summary = graph.summary();
    let edits = graph.applied_edits();
    let mut metrics = ConversationWorkflowSummary {
        status: match summary.status() {
            WorkflowAggregateStatus::Empty => Status::Empty,
            WorkflowAggregateStatus::Running => Status::Running,
            WorkflowAggregateStatus::Error => Status::Error,
            WorkflowAggregateStatus::Ok
                if graph
                    .root
                    .iter()
                    .any(|node| node.status == NodeStatus::Cancelled) =>
            {
                Status::Cancelled
            }
            WorkflowAggregateStatus::Ok => Status::Ok,
        },
        elapsed_secs: summary.elapsed_secs(chrono::Utc::now()).max(0) as u64,
        heading_usage: atman_runtime::projection::workflow::workflow_llm_display(
            summary.llm_routes(),
        )
        .map(|display| atman_proto::conversation::WorkflowHeadingUsage {
            routes: format!("{:016x}", display.identity),
            single: display.routes == 1,
            input: display.stats.total_in,
            output: display.stats.total_out,
            cache: display.stats.cache_read,
        }),
        files: Some(edits.files),
        nodes: summary.counts().nodes,
        tools: summary.counts().tools,
        calls: 0,
        input: 0,
        output: 0,
        cache_read: 0,
        insertions: edits.insertions as u64,
        deletions: edits.deletions as u64,
    };
    for route in summary.llm_routes().values() {
        metrics.calls = metrics.calls.saturating_add(route.calls);
        metrics.input = metrics.input.saturating_add(route.total_in);
        metrics.output = metrics.output.saturating_add(route.total_out);
        metrics.cache_read = metrics.cache_read.saturating_add(route.cache_read);
    }
    metrics
}

fn project(graph: &WorkflowProjection, request: ReadConversationWorkflowRequest) -> Reply {
    let metrics = heading_summary(graph);
    if request.summary_only {
        return Reply::Ready {
            locator: Box::new(request.locator),
            summary: Box::new(metrics),
            supports_inspection: Some(true),
            supports_summary_only: Some(true),
            inspector: None,
            last_tool: None,
            offset: 0,
            total: 0,
            rows: Vec::new(),
        };
    }
    let inspector = request.inspect.as_deref().and_then(|id| {
        use atman_proto::conversation::{
            WorkflowInspector, WorkflowSourceField, WorkflowSourceKind,
        };
        use workflow_outline::SourceKind;
        let node = graph.find_node(id)?;
        let wrapper = workflow_outline::wrapper_for(graph, id);
        let mut fields = Vec::new();
        workflow_outline::source_fields(node, wrapper, true, |kind, name, value| {
            let value = if kind == SourceKind::Identity && value.len() <= ID_BYTES {
                value.to_owned()
            } else {
                preview(value)
            };
            fields.push(WorkflowSourceField {
                name: name.into(),
                value,
                kind: match kind {
                    SourceKind::Text => WorkflowSourceKind::Text,
                    SourceKind::Identity => WorkflowSourceKind::Identity,
                    SourceKind::Timestamp => WorkflowSourceKind::Timestamp,
                    SourceKind::Measurement => WorkflowSourceKind::Measurement,
                },
            });
        });
        let pending_user_request = graph
            .permission_request_for_node(id)
            .and_then(|r| r.pending_user_id())
            .map(ToString::to_string);
        Some(Box::new(WorkflowInspector {
            node: project_node(graph, node, wrapper, 0, String::new(), 0),
            fields,
            pending_user_request,
        }))
    });
    let completed = request
        .expanded_groups
        .into_iter()
        .map(|id| (id, true))
        .chain(request.collapsed_groups.into_iter().map(|id| (id, false)))
        .collect();
    let outline = workflow_outline::rows(
        &graph.root,
        &Outline {
            selected: request.inspect.as_deref(),
            structure: request.structure,
            completed: &completed,
            collapsed: &Default::default(),
        },
    );
    let total = outline.len();
    let mut rows = Vec::new();
    let tail = total.saturating_sub(workflow_outline::OVERVIEW_ROWS - 1);
    for (_, row) in outline
        .into_iter()
        .enumerate()
        .filter(|(i, _)| !request.compact || *i == 0 || *i >= tail)
        .skip(request.offset)
        .take(PAGE)
    {
        let node = row.node;
        if node.id.len() > ID_BYTES {
            return Reply::Capacity {
                kind: ConversationCapacityKind::SelectionWork,
                required_at_least: node.id.len(),
                allowed: ID_BYTES,
            };
        }
        let mut connector = String::new();
        for &last in row.ancestors.iter().skip(1) {
            connector.push_str(if last { "  " } else { "│ " });
        }
        if row.depth > 0 {
            connector.push_str(if row.last { "└─" } else { "├─" });
        }
        let mut projected = project_node(
            graph,
            node,
            row.wrapper,
            row.depth,
            connector,
            row.completed.len(),
        );
        if !row.completed.is_empty() {
            projected.group_open = Some(row.completed_open);
        }
        rows.push(projected);
    }
    Reply::Ready {
        locator: Box::new(request.locator),
        offset: request.offset,
        rows,
        total,
        summary: Box::new(metrics),
        supports_inspection: Some(true),
        supports_summary_only: Some(true),
        inspector,
        last_tool: graph
            .last_tool()
            .filter(|(node, _)| node.id.len() <= ID_BYTES)
            .map(|(node, path)| {
                Box::new(project_node(
                    graph,
                    node,
                    None,
                    path.len().saturating_sub(1),
                    String::new(),
                    0,
                ))
            }),
    }
}

pub(in crate::flow_service) async fn read(
    state: &DaemonState,
    request: ReadConversationWorkflowRequest,
) -> Result<serde_json::Value, JsonRpcError> {
    let catalog = SessionCatalog::new(None, Some(state.data_dir().to_path_buf()));
    let reply = match catalog
        .read_conversation_workflow(
            work_usage::core_request(&request.locator),
            |_| Ok(()),
            move |graph| project(graph, request),
        )
        .await
    {
        Ok(ConversationUsageResult::Ready(reply)) => reply,
        Ok(ConversationUsageResult::Capacity(value)) => Reply::Capacity {
            kind: capacity_kind(value.kind),
            required_at_least: value.required_at_least,
            allowed: value.allowed,
        },
        Ok(ConversationUsageResult::SourceChanged) => Reply::SourceChanged,
        Ok(ConversationUsageResult::Unavailable) | Err(_) => Reply::Unavailable,
    };
    serde_json::to_value(reply)
        .map_err(|_| JsonRpcError::internal("Workflow response could not be encoded"))
}

pub(in crate::flow_service) async fn read_graph(
    state: &DaemonState,
    request: atman_proto::conversation::ReadConversationUsageRequest,
) -> Result<serde_json::Value, JsonRpcError> {
    use atman_proto::conversation::ReadConversationWorkflowGraphResponse as Reply;

    const MAX_NODES: usize = 4096;
    const MAX_DEPTH: usize = 48;
    const MAX_BYTES: usize = 2 * 1024 * 1024;
    let locator = request.locator;
    let catalog = SessionCatalog::new(None, Some(state.data_dir().to_path_buf()));
    let result = catalog
        .read_conversation_workflow(
            work_usage::core_request(&locator),
            |_| Ok(()),
            |graph| {
                let mut count = 0;
                let mut levels = vec![(0usize, graph.root.as_slice())];
                while let Some((depth, nodes)) = levels.pop() {
                    count += nodes.len();
                    if depth > MAX_DEPTH {
                        return Ok::<_, serde_json::Error>(Err((depth, MAX_DEPTH)));
                    }
                    if count > MAX_NODES {
                        return Ok(Err((count, MAX_NODES)));
                    }
                    levels.extend(nodes.iter().filter_map(|node| {
                        (!node.children.is_empty()).then_some((depth + 1, node.children.as_slice()))
                    }));
                }
                let encoded = serde_json::to_vec(&graph.read_graph())?;
                if encoded.len() > MAX_BYTES {
                    return Ok(Err((encoded.len(), MAX_BYTES)));
                }
                Ok(Ok(serde_json::from_slice(&encoded)?))
            },
        )
        .await;
    let reply = match result {
        Ok(ConversationUsageResult::Ready(Ok(Ok(graph)))) => Reply::Ready {
            locator: Box::new(locator),
            graph,
        },
        Ok(ConversationUsageResult::Ready(Ok(Err((required_at_least, allowed))))) => {
            Reply::Capacity {
                kind: ConversationCapacityKind::SelectionWork,
                required_at_least,
                allowed,
            }
        }
        Ok(ConversationUsageResult::Capacity(value)) => Reply::Capacity {
            kind: capacity_kind(value.kind),
            required_at_least: value.required_at_least,
            allowed: value.allowed,
        },
        Ok(ConversationUsageResult::SourceChanged) => Reply::SourceChanged,
        _ => Reply::Unavailable,
    };
    serde_json::to_value(reply)
        .map_err(|_| JsonRpcError::internal("Workflow graph response could not be encoded"))
}
