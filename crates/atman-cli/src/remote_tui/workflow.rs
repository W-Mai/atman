use std::{sync::Arc, time::Duration};

use anyhow::{Result, bail, ensure};
use atman_client::HttpClient;
use atman_proto::conversation::{
    ConversationUsageLocator, ConversationWorkflowNode, ConversationWorkflowStatus,
    ConversationWorkflowSummary, ReadConversationWorkflowGraphResponse,
    ReadConversationWorkflowRequest, ReadConversationWorkflowResponse,
};
use atman_runtime::{
    event::AtmanUuid,
    nodegraph::NodeKind,
    projection::workflow::{WorkflowProjection, WorkflowReadGraph},
    workflow::{LlmStats, NodeStatus, Parallelism, WorkflowGraph, WorkflowNode, WorkflowNodeKind},
};
use atman_tui::{
    RemoteConversation, RemoteLive, RemoteWorkflow,
    flow_hub::{FlowHubPage, RemoteWorkflowOutline, RemoteWorkflowRequest},
};
use chrono::{TimeDelta, Utc};
use tokio::sync::watch;

pub(super) enum Load {
    Full(Arc<RemoteWorkflow>),
    Outline(Box<ConversationUsageLocator>),
}

pub(super) async fn load(client: &HttpClient, locator: ConversationUsageLocator) -> Result<Load> {
    use ReadConversationWorkflowGraphResponse::*;
    let response = match client.workflow_graph(locator.clone()).await {
        Err(atman_client::ClientError::Capability(_)) => {
            return load_from_outline(client, locator).await;
        }
        Err(atman_client::ClientError::Rpc(atman_proto::client::RpcDecodeError::Remote(err)))
            if err.code == atman_proto::JsonRpcError::METHOD_NOT_FOUND =>
        {
            return load_from_outline(client, locator).await;
        }
        response => response?,
    };
    let (locator, graph) = match response {
        Ready { locator, graph } => (locator, graph),
        SourceChanged => bail!("The Workflow's history source changed"),
        Capacity { .. } => return load_from_outline(client, locator).await,
        Unavailable => bail!("The Host has no Workflow for this turn"),
    };
    let graph = serde_json::from_value::<WorkflowReadGraph>(graph)?.into_projection();
    ensure!(
        graph.turn_id.0.0 == locator.lease.turn,
        "The Host returned a different Workflow"
    );
    ensure!(
        !graph.root.is_empty(),
        "The Host has no Workflow for this turn"
    );
    Ok(Load::Full(Arc::new(RemoteWorkflow {
        locator: *locator,
        graph,
    })))
}

async fn load_from_outline(client: &HttpClient, locator: ConversationUsageLocator) -> Result<Load> {
    const MAX_OUTLINE_ROWS: usize = 512;
    let mut offset = 0usize;
    let mut all_rows = Vec::new();
    let mut final_locator = locator.clone();
    let mut final_summary: Option<ConversationWorkflowSummary> = None;
    loop {
        let request = ReadConversationWorkflowRequest {
            locator: locator.clone(),
            structure: true,
            compact: false,
            summary_only: false,
            expanded_groups: Vec::new(),
            collapsed_groups: Vec::new(),
            offset,
            inspect: None,
        };
        let response = match client.workflow_outline(&request).await {
            Ok(resp) => resp,
            Err(_) if all_rows.is_empty() => return Ok(Load::Outline(Box::new(locator))),
            Err(_) => break,
        };
        match response {
            ReadConversationWorkflowResponse::Ready {
                locator: resp_locator,
                summary,
                rows,
                total,
                ..
            } => {
                final_locator = *resp_locator;
                final_summary = Some(*summary);
                let count = rows.len();
                all_rows.extend(rows);
                offset = offset.saturating_add(count);
                if count == 0 || offset >= total || all_rows.len() >= MAX_OUTLINE_ROWS {
                    break;
                }
            }
            ReadConversationWorkflowResponse::Capacity { .. } => {
                if all_rows.is_empty() {
                    return Ok(Load::Outline(Box::new(locator)));
                }
                break;
            }
            ReadConversationWorkflowResponse::SourceChanged => {
                bail!("The Workflow's history source changed")
            }
            ReadConversationWorkflowResponse::Unavailable => {
                bail!("The Host has no Workflow for this turn")
            }
        }
    }
    let Some(summary) = final_summary else {
        return Ok(Load::Outline(Box::new(locator)));
    };
    if all_rows.is_empty() {
        return Ok(Load::Outline(Box::new(locator)));
    }
    let graph = build_projection_from_outline(&final_locator, &summary, all_rows);
    Ok(Load::Full(Arc::new(RemoteWorkflow {
        locator: final_locator,
        graph,
    })))
}

fn outline_status(status: ConversationWorkflowStatus) -> NodeStatus {
    match status {
        ConversationWorkflowStatus::Pending => NodeStatus::Pending,
        ConversationWorkflowStatus::Running => NodeStatus::Running,
        ConversationWorkflowStatus::Ok | ConversationWorkflowStatus::Empty => NodeStatus::Ok,
        ConversationWorkflowStatus::Error => NodeStatus::Err,
        ConversationWorkflowStatus::Cancelled => NodeStatus::Cancelled,
    }
}

fn outline_node_kind(row: &ConversationWorkflowNode) -> WorkflowNodeKind {
    match row.kind.as_str() {
        "Flow" => WorkflowNodeKind::Flow {
            run_id: row.id.clone(),
            flow_name: row.label.clone(),
        },
        "Subflow" => WorkflowNodeKind::Subflow {
            run_id: row.id.clone(),
            flow_name: row.label.clone(),
        },
        "ToolCall" => WorkflowNodeKind::ToolCall {
            tool_use_id: row.id.clone(),
            tool: row.label.clone(),
            args_preview: row.arguments.clone().unwrap_or_default(),
            call_intent: None,
            result_preview: row.result.clone(),
        },
        "Branch" => WorkflowNodeKind::FanoutBranch { branch_index: 0 },
        "LLM" => WorkflowNodeKind::Stmt {
            node_kind: NodeKind::Llm {
                model: row.model.clone(),
            },
        },
        "Fanout" => WorkflowNodeKind::Stmt {
            node_kind: NodeKind::Fanout,
        },
        "UserConfirm" => WorkflowNodeKind::Stmt {
            node_kind: NodeKind::UserConfirm,
        },
        "Future" => WorkflowNodeKind::Stmt {
            node_kind: NodeKind::FlowFuture {
                name: row.label.clone(),
            },
        },
        "Await" => WorkflowNodeKind::Stmt {
            node_kind: NodeKind::FlowAwait {
                target: row.label.clone(),
            },
        },
        "Message" => WorkflowNodeKind::Stmt {
            node_kind: NodeKind::Message {
                role: row.label.clone(),
            },
        },
        "FixUntilTest" => WorkflowNodeKind::Stmt {
            node_kind: NodeKind::FixUntilTest,
        },
        "When" => WorkflowNodeKind::Stmt {
            node_kind: NodeKind::When {
                condition_preview: row.arguments.clone().unwrap_or_else(|| row.label.clone()),
            },
        },
        "Loop" => WorkflowNodeKind::Stmt {
            node_kind: NodeKind::Loop,
        },
        "Yield" => WorkflowNodeKind::Stmt {
            node_kind: NodeKind::Yield,
        },
        "Return" => WorkflowNodeKind::Stmt {
            node_kind: NodeKind::Return,
        },
        _ => WorkflowNodeKind::Stmt {
            node_kind: NodeKind::ToolCall {
                path: row.label.clone(),
            },
        },
    }
}

fn attach_summary_llm_stats(
    nodes: &mut [WorkflowNode],
    summary: &ConversationWorkflowSummary,
) -> bool {
    for node in nodes.iter_mut() {
        if matches!(
            node.kind,
            WorkflowNodeKind::Stmt {
                node_kind: NodeKind::Llm { .. }
            }
        ) {
            let model = match &node.kind {
                WorkflowNodeKind::Stmt {
                    node_kind: NodeKind::Llm { model: Some(m) },
                } => m.clone(),
                _ => node.label.clone(),
            };
            node.llm_stats = Some(LlmStats {
                model,
                input_tokens: summary.input,
                output_tokens: summary.output,
                cache_read: summary.cache_read,
                wallclock_ms: summary.elapsed_secs.saturating_mul(1000),
                ..Default::default()
            });
            return true;
        }
        if attach_summary_llm_stats(&mut node.children, summary) {
            return true;
        }
    }
    false
}

fn build_projection_from_outline(
    locator: &ConversationUsageLocator,
    summary: &ConversationWorkflowSummary,
    rows: Vec<ConversationWorkflowNode>,
) -> WorkflowProjection {
    let now = Utc::now();
    let mut graph = WorkflowGraph::new(atman_rt::TurnId(AtmanUuid(locator.lease.turn)));
    let mut stack: Vec<(usize, WorkflowNode)> = Vec::new();
    let mut roots: Vec<WorkflowNode> = Vec::new();

    let flush_to = |stack: &mut Vec<(usize, WorkflowNode)>,
                    roots: &mut Vec<WorkflowNode>,
                    target_depth: usize| {
        while stack.last().is_some_and(|(d, _)| *d >= target_depth) {
            let (_, node) = stack.pop().unwrap();
            if let Some((_, parent)) = stack.last_mut() {
                parent.children.push(node);
            } else {
                roots.push(node);
            }
        }
    };

    for row in rows {
        let depth = row.depth;
        flush_to(&mut stack, &mut roots, depth);
        let status = outline_status(row.status);
        let finished = matches!(
            status,
            NodeStatus::Ok | NodeStatus::Err | NodeStatus::Cancelled
        );
        let elapsed_ms = row.elapsed_ms.unwrap_or(0) as i64;
        let ended_at = finished.then_some(now);
        let started_at = Some(now - TimeDelta::milliseconds(elapsed_ms.max(0)));
        let node = WorkflowNode {
            id: row.id.clone(),
            kind: outline_node_kind(&row),
            label: row.label,
            status,
            started_at,
            ended_at,
            output_preview: row.result,
            children: Vec::new(),
            parallelism: if row.parallel {
                Parallelism::Parallel
            } else {
                Parallelism::Serial
            },
            approval: None,
            llm_stats: None,
        };
        stack.push((depth, node));
    }
    flush_to(&mut stack, &mut roots, 0);

    if (summary.input > 0 || summary.output > 0 || summary.calls > 0)
        && !attach_summary_llm_stats(&mut roots, summary)
        && let Some(first) = roots.first_mut()
    {
        first.llm_stats = Some(LlmStats {
            input_tokens: summary.input,
            output_tokens: summary.output,
            cache_read: summary.cache_read,
            wallclock_ms: summary.elapsed_secs.saturating_mul(1000),
            ..Default::default()
        });
    }
    graph.root = roots;
    WorkflowProjection::from(graph)
}

pub(crate) async fn outline(request: RemoteWorkflowRequest) -> Result<Box<FlowHubPage>> {
    let (client, host, _) = super::connect(
        &super::HostCatalog::load()?,
        &request.host.alias,
        Some(request.host.profile),
    )
    .await?;
    match client.workflow_outline(&request.query).await? {
        ReadConversationWorkflowResponse::Ready {
            summary,
            rows,
            inspector,
            total,
            supports_inspection,
            ..
        } => {
            let title = format!("{} · Workflow", host.alias);
            Ok(Box::new(FlowHubPage::RemoteWorkflowOutline(Box::new(
                RemoteWorkflowOutline {
                    request,
                    title,
                    summary,
                    rows,
                    inspector,
                    total,
                    supports_inspection: supports_inspection.unwrap_or(false),
                },
            ))))
        }
        ReadConversationWorkflowResponse::Capacity { .. } => {
            bail!("The Host could not serve the Workflow outline within its read limits")
        }
        ReadConversationWorkflowResponse::SourceChanged => {
            bail!("The Workflow's history source changed")
        }
        ReadConversationWorkflowResponse::Unavailable => {
            bail!("The Host has no Workflow outline for this turn")
        }
    }
}

pub(super) async fn observe(
    mut clients: watch::Receiver<HttpClient>,
    mut conversation: watch::Receiver<Arc<RemoteConversation>>,
    live: watch::Sender<RemoteLive>,
    wake: Arc<tokio::sync::Notify>,
) {
    loop {
        let client = clients.borrow_and_update().clone();
        live.send_if_modified(|previous| {
            let had = previous.workflow.take().is_some() || !previous.workflows.is_empty();
            previous.workflows.clear();
            had
        });
        tokio::select! {
            biased;
            _ = live.closed() => return,
            changed = clients.changed() => {
                if changed.is_err() {
                    return;
                }
            },
            _ = read(&client, &mut conversation, &live, &wake) => return,
        }
    }
}

async fn read(
    client: &HttpClient,
    conversation: &mut watch::Receiver<Arc<RemoteConversation>>,
    live: &watch::Sender<RemoteLive>,
    wake: &tokio::sync::Notify,
) {
    let mut cached_head: Option<atman_proto::history::HistoryHead> = None;
    let mut completed: std::collections::HashMap<(uuid::Uuid, u64), Arc<RemoteWorkflow>> =
        std::collections::HashMap::new();
    let mut unavailable: std::collections::HashSet<(uuid::Uuid, u64)> =
        std::collections::HashSet::new();
    loop {
        let current = conversation.borrow_and_update().clone();
        if current.disconnected.is_none() {
            if cached_head.as_ref() != Some(&current.page.head) {
                cached_head = Some(current.page.head.clone());
                completed.clear();
                unavailable.clear();
            }
            let locators = current.workflow_locators();
            let last_index = locators.len().saturating_sub(1);
            let mut workflows = Vec::with_capacity(locators.len());
            for (index, locator) in locators.into_iter().enumerate() {
                let key = (locator.lease.turn, locator.lease.epoch);
                if let Some(existing) = completed.get(&key) {
                    workflows.push(existing.clone());
                    continue;
                }
                if index < last_index && unavailable.contains(&key) {
                    continue;
                }
                match load(client, locator).await {
                    Ok(Load::Full(workflow)) => {
                        let finished = workflow.graph.root.iter().all(|node| {
                            matches!(
                                node.status,
                                atman_runtime::workflow::NodeStatus::Ok
                                    | atman_runtime::workflow::NodeStatus::Err
                                    | atman_runtime::workflow::NodeStatus::Cancelled
                            )
                        });
                        if finished {
                            completed.insert(key, workflow.clone());
                        }
                        workflows.push(workflow);
                    }
                    Ok(Load::Outline(_)) | Err(_) => {
                        if index < last_index {
                            unavailable.insert(key);
                        }
                    }
                }
            }
            if !workflows.is_empty() {
                let latest = workflows.last().cloned();
                live.send_modify(|updates| {
                    updates.workflow = latest;
                    updates.workflows = workflows;
                });
            }
        }
        tokio::select! {
            changed = conversation.changed() => if changed.is_err() { return; },
            _ = wake.notified(), if current.turn_active && current.disconnected.is_none() => {},
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atman_proto::{
        SessionId,
        conversation::ConversationItemId,
        flows::{FlowAddress, FlowCursor},
        history::{HistoryHead, HistorySource},
        responses::InputTurn,
    };
    use uuid::Uuid;

    #[test]
    fn outline_rows_reconstruct_nested_workflow_projection() {
        let sid = Uuid::now_v7();
        let turn = Uuid::now_v7();
        let flow = FlowAddress {
            session_id: SessionId(sid),
            instance_id: sid,
        };
        let locator = ConversationUsageLocator {
            source: HistorySource {
                flow: flow.clone(),
                branch: sid,
                cursor: FlowCursor {
                    journal_id: sid,
                    sequence: 1,
                    digest: "0".repeat(64),
                },
            },
            head: HistoryHead {
                branch: sid,
                version: 1,
            },
            item: ConversationItemId {
                commit: 1,
                fact: 0,
                item: 0,
                message: 0,
            },
            lease: InputTurn {
                flow,
                turn,
                run: sid,
                epoch: 1,
            },
        };
        let summary = ConversationWorkflowSummary {
            status: ConversationWorkflowStatus::Ok,
            elapsed_secs: 2,
            heading_usage: None,
            files: Some(0),
            nodes: 3,
            tools: 1,
            calls: 1,
            input: 1200,
            output: 80,
            cache_read: 900,
            insertions: 0,
            deletions: 0,
        };
        let row = |id: &str, label: &str, kind: &str, depth: usize| ConversationWorkflowNode {
            id: id.into(),
            label: label.into(),
            kind: kind.into(),
            status: ConversationWorkflowStatus::Ok,
            depth,
            connector: String::new(),
            has_children: depth < 2,
            current: false,
            completed_group: 0,
            group_open: None,
            parallel: false,
            elapsed_ms: Some(100),
            arguments: None,
            result: None,
            permission: None,
            permission_detail: None,
            approval_badge: None,
            model: (kind == "LLM").then(|| "vendor/model".into()),
        };
        let proj = build_projection_from_outline(
            &locator,
            &summary,
            vec![
                row("r", "agent", "Flow", 0),
                row("r::0", "rule.fetch", "Statement", 1),
                row("t1", "rule.fetch", "ToolCall", 2),
                row("r::1", "llm.call", "LLM", 1),
            ],
        );
        assert_eq!(proj.root.len(), 1);
        assert_eq!(proj.root[0].children.len(), 2);
        assert_eq!(proj.root[0].children[0].children.len(), 1);
        assert_eq!(
            proj.root[0].children[1].llm_stats.as_ref().map(|s| (
                s.input_tokens,
                s.output_tokens,
                s.cache_read
            )),
            Some((1200, 80, 900))
        );
    }
}
