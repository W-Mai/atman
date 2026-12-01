use std::io;

use anyhow::Result;
use atman_proto::{
    flows::{FlowAddress, FlowRequest},
    overview::*,
};
use atman_runtime::{
    ContextSnapshot,
    flow_runtime::catalog::SessionCatalog,
    flow_store::{FlowOverviewFacts, workspace::WorkspaceSource},
    mcp::{McpServerState, TransportKind},
    memory::{
        goal::{GoalPauseReason, GoalStatus},
        todo::TodoStatus,
    },
};
use serde_json::Value;

use crate::DaemonState;

const MAX_TEXT_BYTES: usize = 512;
const MAX_PATH_BYTES: usize = 4096;
const MAX_ITEMS: usize = 24;

fn catalog(state: &DaemonState) -> SessionCatalog {
    SessionCatalog::new(
        state
            .session_service
            .get()
            .map(|service| service.host.clone()),
        Some(state.data_dir().to_path_buf()),
    )
}

pub(super) async fn snapshot(state: &DaemonState, request: FlowRequest) -> Result<Value> {
    snapshot_view(state, request, false).await
}

pub(crate) async fn device_snapshot(state: &DaemonState, request: FlowRequest) -> Result<Value> {
    snapshot_view(state, request, true).await
}

async fn snapshot_view(state: &DaemonState, request: FlowRequest, device: bool) -> Result<Value> {
    let address = super::core_address(request.flow.clone());
    let response = catalog(state)
        .flow_overview(
            &address,
            |_| Ok(()),
            move |facts| project(request.flow.clone(), facts, device),
        )
        .await?;
    Ok(serde_json::to_value(response)?)
}

pub(crate) fn resources(state: &DaemonState, request: FlowRequest) -> Result<Value> {
    let address = super::core_address(request.flow.clone());
    let (context, mcp) = catalog(state)
        .flow_context(&address, |snapshot| {
            (project_context(snapshot), project_mcp(snapshot))
        })?
        .unwrap_or_default();
    Ok(serde_json::to_value(FlowOverviewResourcesResponse {
        flow: request.flow,
        context,
        mcp,
    })?)
}

fn project_context(snapshot: &ContextSnapshot) -> Option<OverviewContext> {
    let primary = snapshot.primary_usage();
    let context = OverviewContext {
        model: (!snapshot.model.is_empty()).then(|| text(&snapshot.model)),
        window_tokens: (snapshot.window_tokens > 0 || snapshot.window_budget > 0)
            .then_some(snapshot.window_tokens),
        window_budget: (snapshot.window_budget > 0).then_some(snapshot.window_budget),
        tokens_in: primary.map_or(snapshot.tokens_in, |usage| usage.tokens_in),
        tokens_out: primary.map_or(snapshot.tokens_out, |usage| usage.tokens_out),
        cache_read: primary.map_or(snapshot.cache_read, |usage| usage.cache_read),
        cache_write: primary.map_or(snapshot.cache_write, |usage| usage.cache_write),
        last_ttft_ms: (snapshot.last_ttft_ms > 0).then_some(snapshot.last_ttft_ms),
        last_tokens_per_sec: (snapshot.last_tokens_per_sec.is_finite()
            && snapshot.last_tokens_per_sec > 0.0)
            .then_some(snapshot.last_tokens_per_sec),
        memory_recent_count: snapshot.memory_recent_count,
    };
    (context.model.is_some()
        || context.window_tokens.is_some()
        || context.tokens_in > 0
        || context.tokens_out > 0
        || context.cache_read > 0
        || context.cache_write > 0
        || context.memory_recent_count > 0
        || context.last_ttft_ms.is_some()
        || context.last_tokens_per_sec.is_some())
    .then_some(context)
}

fn project_mcp(snapshot: &ContextSnapshot) -> Option<OverviewMcp> {
    use OverviewMcpState::*;
    let total = snapshot.mcp_servers.len();
    (total > 0).then(|| OverviewMcp {
        connected: snapshot
            .mcp_servers
            .iter()
            .filter(|server| server.is_ok())
            .count(),
        total,
        servers: snapshot
            .mcp_servers
            .iter()
            .take(MAX_ITEMS)
            .map(|server| {
                let (state, tool_count) = match &server.state {
                    McpServerState::Disabled => (Disabled, None),
                    McpServerState::Pending => (Pending, None),
                    McpServerState::Connecting => (Connecting, None),
                    McpServerState::Connected { tool_count, .. } => (Connected, Some(*tool_count)),
                    McpServerState::Error { .. } => (Error, None),
                    McpServerState::Disconnected { .. } => (Disconnected, None),
                    McpServerState::Timeout { .. } => (Timeout, None),
                };
                OverviewMcpServer {
                    name: text(&server.name),
                    transport: match server.transport {
                        TransportKind::Stdio => OverviewMcpTransport::Stdio,
                        TransportKind::Http => OverviewMcpTransport::Http,
                        TransportKind::Sse => OverviewMcpTransport::Sse,
                    },
                    state,
                    tool_count,
                }
            })
            .collect(),
    })
}

fn clipped(value: &str, max: usize) -> OverviewText {
    let end = (0..=max.min(value.len()))
        .rev()
        .find(|&index| value.is_char_boundary(index))
        .unwrap_or(0);
    OverviewText {
        text: value[..end].to_owned(),
        truncated: end < value.len(),
    }
}

fn text(value: &str) -> OverviewText {
    clipped(value, MAX_TEXT_BYTES)
}

pub(super) fn project_goal(
    goal: &atman_runtime::memory::goal::GoalRecord,
    max_bytes: usize,
) -> OverviewGoal {
    OverviewGoal {
        id: goal.id.clone(),
        revision: goal.revision,
        objective: clipped(&goal.objective, max_bytes),
        status: match goal.status {
            GoalStatus::Active => OverviewGoalStatus::Active,
            GoalStatus::Paused => OverviewGoalStatus::Paused,
        },
        pause_reason: goal.pause.as_ref().map(|pause| match pause.reason {
            GoalPauseReason::UserRequested => OverviewGoalPauseReason::UserRequested,
            GoalPauseReason::ParentRequested => OverviewGoalPauseReason::ParentRequested,
            GoalPauseReason::Completed => OverviewGoalPauseReason::Completed,
            GoalPauseReason::NeedsInput => OverviewGoalPauseReason::NeedsInput,
            GoalPauseReason::Blocked => OverviewGoalPauseReason::Blocked,
            GoalPauseReason::Cancelled => OverviewGoalPauseReason::Cancelled,
            GoalPauseReason::RunFailed => OverviewGoalPauseReason::RunFailed,
            GoalPauseReason::Interrupted => OverviewGoalPauseReason::Interrupted,
        }),
    }
}

fn project(
    flow: FlowAddress,
    facts: FlowOverviewFacts<'_>,
    device: bool,
) -> io::Result<FlowOverviewResponse> {
    let display_path = |path: &std::path::Path| {
        let display = if device {
            path.file_name().unwrap_or_default().to_string_lossy()
        } else {
            path.to_string_lossy()
        };
        clipped(&display, MAX_PATH_BYTES)
    };
    let goal = facts.goal.map(|goal| project_goal(goal, MAX_TEXT_BYTES));
    let plan = facts.planning.plan(None).map(|plan| {
        let (done, total) = plan.progress();
        OverviewPlan {
            id: text(&plan.id),
            title: text(&plan.title),
            steps: plan
                .steps
                .iter()
                .take(MAX_ITEMS)
                .map(|step| OverviewPlanStep {
                    index: step.index,
                    text: text(&step.text),
                    done: step.done,
                })
                .collect(),
            done,
            total,
            steps_truncated: total > MAX_ITEMS,
        }
    });
    let mut todo_counts = OverviewTodoCounts::default();
    let mut todos = Vec::new();
    for todo in &facts.planning.todos {
        let status = match todo.status {
            TodoStatus::Pending => {
                todo_counts.pending += 1;
                OverviewTodoStatus::Pending
            }
            TodoStatus::InProgress => {
                todo_counts.in_progress += 1;
                OverviewTodoStatus::InProgress
            }
            TodoStatus::Done => {
                todo_counts.done += 1;
                OverviewTodoStatus::Done
            }
            TodoStatus::Cancelled => {
                todo_counts.cancelled += 1;
                OverviewTodoStatus::Cancelled
            }
        };
        if todos.len() < MAX_ITEMS {
            todos.push(OverviewTodo {
                id: todo.id.0,
                where_: text(&todo.where_),
                why: text(&todo.why),
                how: text(&todo.how),
                expected_result: text(&todo.expected_result),
                status,
            });
        }
    }
    let workspace = facts.workspace.map(|request| OverviewWorkspace {
        path: display_path(&request.binding.path),
        kind: match request.source {
            WorkspaceSource::Allocate { .. } => OverviewWorkspaceKind::Allocate,
            WorkspaceSource::Share { .. } => OverviewWorkspaceKind::Share,
        },
    });
    Ok(FlowOverviewResponse {
        flow,
        cursor: super::wire::cursor(facts.cursor)?,
        project_root: facts.project_root.map(display_path),
        goal,
        planning: OverviewPlanning {
            revision: facts.planning.revision,
            plan,
            todos_truncated: facts.planning.todos.len() > todos.len(),
            todos,
            todo_counts,
        },
        workspace,
    })
}
