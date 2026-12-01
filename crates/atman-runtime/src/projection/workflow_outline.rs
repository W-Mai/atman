//! Source-preserving outline shared by terminal and remote workflow views.

use crate::{
    nodegraph::NodeKind,
    workflow::{NodeStatus, WorkflowNode, WorkflowNodeKind},
};
use std::collections::{HashMap, HashSet};

pub const OVERVIEW_ROWS: usize = 19;

pub struct Outline<'a> {
    pub structure: bool,
    pub selected: Option<&'a str>,
    pub collapsed: &'a HashSet<String>,
    pub completed: &'a HashMap<String, bool>,
}

pub fn is_current(node: &WorkflowNode) -> bool {
    node.status == NodeStatus::Running
        && !node
            .children
            .iter()
            .any(|child| child.status == NodeStatus::Running)
}

/// An ordinary successful tool is distinct from a recorded permission grant.
pub fn row_approval<'a>(
    node: &'a WorkflowNode,
    request: Option<&crate::workflow::WorkflowPermissionRequest>,
) -> Option<&'a crate::workflow::ApprovalState> {
    use crate::workflow::{ApprovalState, WorkflowPermissionState};
    match node.approval.as_ref() {
        Some(ApprovalState::Approved)
            if !request.is_some_and(|r| r.state == WorkflowPermissionState::Approved) =>
        {
            None
        }
        approval => approval,
    }
}

pub fn label(node: &WorkflowNode) -> String {
    match &node.kind {
        WorkflowNodeKind::ToolCall {
            tool, call_intent, ..
        } => call_intent
            .as_ref()
            .map(|intent| intent.as_str())
            .unwrap_or(tool)
            .to_owned(),
        WorkflowNodeKind::Stmt {
            node_kind: crate::nodegraph::NodeKind::ToolCall { path },
        } => path.clone(),
        WorkflowNodeKind::FanoutBranch { branch_index } => {
            format!("⇉ {branch_index}  {}", node.label)
        }
        _ => node.label.clone(),
    }
}

pub fn kind_name(node: &WorkflowNode) -> &'static str {
    use crate::nodegraph::NodeKind;
    match &node.kind {
        WorkflowNodeKind::Flow { .. } => "Flow",
        WorkflowNodeKind::Subflow { .. } => "Subflow",
        WorkflowNodeKind::ToolCall { .. } => "ToolCall",
        WorkflowNodeKind::FanoutBranch { .. } => "Branch",
        WorkflowNodeKind::Stmt { node_kind } => match node_kind {
            NodeKind::Llm { .. } => "LLM",
            NodeKind::ToolCall { .. } => "Statement",
            NodeKind::Fanout => "Fanout",
            NodeKind::UserConfirm => "UserConfirm",
            NodeKind::FlowFuture { .. } => "Future",
            NodeKind::FlowAwait { .. } => "Await",
            NodeKind::Subflow { .. } => "Subflow",
            NodeKind::Message { .. } => "Message",
            NodeKind::FixUntilTest => "FixUntilTest",
            NodeKind::When { .. } => "When",
            NodeKind::Loop => "Loop",
            NodeKind::Yield => "Yield",
            NodeKind::Return => "Return",
        },
    }
}

/// Source facts for the selected node. Views decide how to format identity and time rows.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    Text,
    Identity,
    Timestamp,
    Measurement,
}

pub fn source_fields(
    node: &WorkflowNode,
    wrapper: Option<&WorkflowNode>,
    timestamps: bool,
    mut field: impl FnMut(SourceKind, &'static str, &str),
) {
    use SourceKind::*;
    match &node.kind {
        WorkflowNodeKind::ToolCall {
            tool, tool_use_id, ..
        } => {
            field(Text, "tool", tool);
            field(Identity, "call", tool_use_id);
        }
        WorkflowNodeKind::Flow { run_id, .. } | WorkflowNodeKind::Subflow { run_id, .. } => {
            field(Identity, "run", run_id);
        }
        WorkflowNodeKind::Stmt { node_kind } => match node_kind {
            NodeKind::ToolCall { path } => field(Text, "tool", path),
            NodeKind::When { condition_preview } => field(Text, "when", condition_preview),
            NodeKind::Llm { model: Some(model) } => field(Text, "model", model),
            NodeKind::FlowFuture { name } | NodeKind::Subflow { name } => field(Text, "flow", name),
            NodeKind::FlowAwait { target } => field(Text, "await", target),
            NodeKind::Message { role } => field(Text, "role", role),
            _ => {}
        },
        WorkflowNodeKind::FanoutBranch { branch_index } => {
            field(Text, "branch", &branch_index.to_string())
        }
    }
    field(Identity, "node", &node.id);
    if let Some(wrapper) = wrapper {
        field(Identity, "parent", &wrapper.id);
    }
    if timestamps && let Some(start) = node.started_at {
        field(Timestamp, "started", &start.to_rfc3339());
    }
    if timestamps && let Some(end) = node.ended_at {
        field(Timestamp, "ended", &end.to_rfc3339());
    }
    if let Some(stats) = node
        .llm_stats
        .as_ref()
        .or_else(|| wrapper.and_then(|w| w.llm_stats.as_ref()))
    {
        field(Measurement, "model", &stats.model);
        field(
            Measurement,
            "route",
            &format!(
                "{} · {} / {}",
                stats.provider,
                stats.context_call_purpose.as_str(),
                stats.context_call_scope.as_str()
            ),
        );
        let input = stats
            .input_tokens
            .saturating_add(stats.cache_read)
            .saturating_add(stats.cache_write);
        field(
            Measurement,
            "tokens",
            &format!("↑{}  ↓{}", input, stats.output_tokens),
        );
        field(
            Measurement,
            "cache",
            &format!("read {} / write {}", stats.cache_read, stats.cache_write),
        );
        field(Measurement, "TTFT", &format!("{}ms", stats.ttft_ms));
        field(
            Measurement,
            "speed",
            &format!("{:.1} tok/s", stats.tokens_per_second),
        );
        field(Measurement, "wall", &format!("{}ms", stats.wallclock_ms));
    }
}

pub struct Row<'a> {
    pub node: &'a WorkflowNode,
    pub wrapper: Option<&'a WorkflowNode>,
    pub depth: usize,
    pub ancestors: Vec<bool>,
    pub last: bool,
    pub completed: Vec<&'a WorkflowNode>,
    pub completed_open: bool,
}

/// Direct source parentage and the recorded callee establish a transparent call.
pub fn paired(node: &WorkflowNode) -> Option<&WorkflowNode> {
    let WorkflowNodeKind::Stmt {
        node_kind: NodeKind::ToolCall { path },
    } = &node.kind
    else {
        return None;
    };
    let [child] = node.children.as_slice() else {
        return None;
    };
    let WorkflowNodeKind::ToolCall {
        tool,
        result_preview,
        ..
    } = &child.kind
    else {
        return None;
    };
    let result = result_preview.as_ref().or(child.output_preview.as_ref());
    (path == tool
        && node.status == child.status
        && node.approval.is_none()
        && node.parallelism == crate::workflow::Parallelism::Serial
        && node
            .output_preview
            .as_ref()
            .zip(result)
            .is_none_or(|(a, b)| a == b)
        && node
            .llm_stats
            .as_ref()
            .zip(child.llm_stats.as_ref())
            .is_none_or(|(a, b)| a == b))
    .then_some(child)
}

pub fn wrapper_for<'a>(
    graph: &'a super::workflow::WorkflowProjection,
    id: &str,
) -> Option<&'a WorkflowNode> {
    let parent = graph.parent_node(id)?;
    paired(parent)
        .filter(|child| child.id == id)
        .map(|_| parent)
}

pub fn result_preview<'a>(
    node: &'a WorkflowNode,
    wrapper: Option<&'a WorkflowNode>,
) -> Option<&'a str> {
    let result = match &node.kind {
        WorkflowNodeKind::ToolCall { result_preview, .. } => result_preview.as_deref(),
        _ => None,
    };
    result
        .or(node.output_preview.as_deref())
        .or_else(|| wrapper.and_then(|node| node.output_preview.as_deref()))
}

#[derive(Clone, Copy)]
struct Facts {
    completed: bool,
    selected: bool,
}

pub fn rows<'a>(nodes: &'a [WorkflowNode], state: &Outline<'_>) -> Vec<Row<'a>> {
    fn classify<'a>(
        nodes: &'a [WorkflowNode],
        selected: Option<&str>,
        facts: &mut HashMap<&'a str, Facts>,
    ) {
        for node in nodes {
            classify(&node.children, selected, facts);
            let ordinary = matches!(
                node.kind,
                WorkflowNodeKind::ToolCall { .. }
                    | WorkflowNodeKind::Stmt {
                        node_kind: NodeKind::ToolCall { .. }
                    }
            );
            facts.insert(
                &node.id,
                Facts {
                    completed: ordinary
                        && node.status == NodeStatus::Ok
                        && !matches!(
                            node.approval,
                            Some(
                                crate::workflow::ApprovalState::Pending { .. }
                                    | crate::workflow::ApprovalState::Denied { .. }
                            )
                        )
                        && node
                            .children
                            .iter()
                            .all(|child| facts[child.id.as_str()].completed),
                    selected: selected == Some(node.id.as_str())
                        || node
                            .children
                            .iter()
                            .any(|child| facts[child.id.as_str()].selected),
                },
            );
        }
    }
    fn append<'a>(
        original: &'a WorkflowNode,
        state: &Outline<'_>,
        ancestors: &[bool],
        last: bool,
        facts: &HashMap<&str, Facts>,
        out: &mut Vec<Row<'a>>,
    ) {
        let pair = (!state.structure).then(|| paired(original)).flatten();
        let node = pair.unwrap_or(original);
        out.push(Row {
            node,
            wrapper: pair.map(|_| original),
            depth: ancestors.len(),
            ancestors: ancestors.to_vec(),
            last,
            completed: Vec::new(),
            completed_open: false,
        });
        if !state.collapsed.contains(&node.id) {
            let mut next = ancestors.to_vec();
            next.push(last);
            visit(&node.children, state, &next, facts, out);
        }
    }
    fn visit<'a>(
        nodes: &'a [WorkflowNode],
        state: &Outline<'_>,
        ancestors: &[bool],
        facts: &HashMap<&str, Facts>,
        out: &mut Vec<Row<'a>>,
    ) {
        let mut index = 0;
        while let Some(original) = nodes.get(index) {
            if !state.structure && facts[original.id.as_str()].completed {
                let count = nodes[index..]
                    .iter()
                    .take_while(|node| facts[node.id.as_str()].completed)
                    .count();
                if count >= 3 {
                    let members = &nodes[index..index + count];
                    let last = index + count == nodes.len();
                    let open = state
                        .completed
                        .get(&original.id)
                        .copied()
                        .unwrap_or_else(|| {
                            members.iter().any(|node| facts[node.id.as_str()].selected)
                        });
                    out.push(Row {
                        node: original,
                        wrapper: None,
                        depth: ancestors.len(),
                        ancestors: ancestors.to_vec(),
                        last,
                        completed: members.iter().collect(),
                        completed_open: open,
                    });
                    if open {
                        let mut next = ancestors.to_vec();
                        next.push(last);
                        for (member, node) in members.iter().enumerate() {
                            append(node, state, &next, member + 1 == count, facts, out);
                        }
                    }
                    index += count;
                    continue;
                }
            }
            append(
                original,
                state,
                ancestors,
                index + 1 == nodes.len(),
                facts,
                out,
            );
            index += 1;
        }
    }
    let mut facts = HashMap::new();
    classify(nodes, state.selected, &mut facts);
    let mut out = Vec::new();
    visit(nodes, state, &[], &facts, &mut out);
    out
}
