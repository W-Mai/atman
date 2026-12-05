use std::io;
use std::sync::{Arc, OnceLock};

use anyhow::Result;
use atman_proto::{
    flows::{FlowAddress, FlowRequest},
    overview::*,
};
use atman_runtime::{
    ContextSnapshot,
    flow_runtime::catalog::SessionCatalog,
    flow_store::{FlowOverviewFacts, workspace::WorkspaceSource},
    git_workspace::WorkspaceCheckout,
    mcp::{McpServerState, TransportKind},
    memory::{
        goal::{GoalPauseReason, GoalStatus},
        todo::TodoStatus,
    },
    redact::Redactor,
};
use serde_json::Value;

use crate::DaemonState;

const MAX_TEXT_BYTES: usize = 512;
const MAX_PATH_BYTES: usize = 4096;
const MAX_ITEMS: usize = 24;

pub(super) fn catalog(state: &DaemonState) -> SessionCatalog {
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
    resources_view(state, request, false)
}

/// The same view for a paired device, without the reason an MCP server is down.
pub(crate) fn device_resources(state: &DaemonState, request: FlowRequest) -> Result<Value> {
    resources_view(state, request, true)
}

fn resources_view(state: &DaemonState, request: FlowRequest, device: bool) -> Result<Value> {
    let address = super::core_address(request.flow.clone());
    let redactor = flow_redactor(state, &request.flow);
    let (context, mcp) = catalog(state)
        .flow_context(&address, |snapshot| {
            (
                project_context(snapshot),
                project_mcp(snapshot, &redactor, device),
            )
        })?
        .unwrap_or_default();
    Ok(serde_json::to_value(FlowOverviewResourcesResponse {
        flow: request.flow,
        context,
        mcp,
    })?)
}

pub(super) async fn workspace(state: &DaemonState, request: FlowRequest) -> Result<Value> {
    let address = super::core_address(request.flow.clone());
    let workspace = catalog(state)
        .inspect_flow_workspace(&address, |_| Ok(()))
        .await?
        .map(|inspection| {
            let request = inspection.request;
            let (kind, sponsor, allocation_base) = match request.source {
                WorkspaceSource::Allocate { base, .. } => {
                    (OverviewWorkspaceKind::Allocate, None, Some(text(&base)))
                }
                WorkspaceSource::Share { sponsor } => (
                    OverviewWorkspaceKind::Share,
                    Some(super::address(&sponsor)),
                    None,
                ),
            };
            let (registry_state, retained, checkout) = match inspection.checkout {
                Ok(Some(observed)) => (
                    Some(text(&observed.record.state)),
                    Some(observed.record.retained),
                    checkout_view(observed.checkout),
                ),
                Ok(None) => (None, None, WorkbenchCheckout::Unregistered),
                Err(error) => (
                    None,
                    None,
                    WorkbenchCheckout::Unavailable {
                        reason: text(&error.to_string()),
                    },
                ),
            };
            WorkbenchWorkspace {
                id: text(&request.binding.workspace_id),
                path: display_path(&request.binding.path, false),
                repository: display_path(&request.binding.repository_root, false),
                kind,
                sponsor,
                allocation_base,
                registry_state,
                retained,
                checkout,
            }
        });
    Ok(serde_json::to_value(FlowWorkspaceDetails {
        flow: request.flow,
        workspace,
    })?)
}

pub(super) fn checkout_view(checkout: WorkspaceCheckout) -> WorkbenchCheckout {
    match checkout {
        WorkspaceCheckout::Available {
            head,
            branch,
            dirty,
        } => WorkbenchCheckout::Available {
            head: text(&head),
            branch: branch.as_deref().map(text),
            dirty,
        },
        WorkspaceCheckout::Missing => WorkbenchCheckout::Missing,
        WorkspaceCheckout::Unavailable { reason } => WorkbenchCheckout::Unavailable {
            reason: text(&reason),
        },
    }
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

/// The Flow's configured redactor, or the built-in one when the Flow is not loaded.
pub(super) fn flow_redactor(state: &DaemonState, flow: &FlowAddress) -> Arc<Redactor> {
    static BUILTIN: OnceLock<Arc<Redactor>> = OnceLock::new();
    super::approvals::loaded_context(state, flow)
        .and_then(|context| context.sink().redactor())
        .unwrap_or_else(|| {
            BUILTIN
                .get_or_init(|| Arc::new(Redactor::builtin()))
                .clone()
        })
}

fn project_mcp(
    snapshot: &ContextSnapshot,
    redactor: &Redactor,
    device: bool,
) -> Option<OverviewMcp> {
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
            .map(|server| mcp_server(server, redactor, !device))
            .collect(),
    })
}

/// A server's failure text is written by the server or the operating system, so it can hold a URL
/// with a login, a command line or a header. It is cleaned and masked by shape first, then by the
/// Flow's value patterns, and only then cut, so a cut never leaves part of a secret.
fn failure_message(message: &str, redactor: &Redactor) -> OverviewText {
    // The work is bounded by the window, not by what the server wrote. Four times the shown length
    // leaves room for the characters that cleaning and masking remove. A secret that the window
    // cuts loses its value or its name with it, so nothing partial is shown.
    // shortcut: control sequences and whitespace runs beyond the window are not counted, so a
    // message that is mostly escape codes shows less text; raise the factor if that matters.
    let message = message.trim_start();
    let end = super::floor_char_boundary(message, MAX_TEXT_BYTES * 4);
    let masked = atman_runtime::presentation::redact_line(&message[..end]);
    let mut shown = clipped(&redactor.redact(&masked).0, MAX_TEXT_BYTES);
    shown.truncated |= end < message.len();
    shown
}

/// `with_reason` is false for a paired device: it learns the state, not the text.
pub(super) fn mcp_server(
    server: &atman_runtime::mcp::McpServerStatus,
    redactor: &Redactor,
    with_reason: bool,
) -> OverviewMcpServer {
    use OverviewMcpState::*;
    let reason = |text: &str| with_reason.then(|| failure_message(text, redactor));
    let mut message = None;
    let (state, tool_count) = match &server.state {
        McpServerState::Disabled => (Disabled, None),
        McpServerState::Pending => (Pending, None),
        McpServerState::Connecting => (Connecting, None),
        McpServerState::Connected { tool_count, .. } => (Connected, Some(*tool_count)),
        McpServerState::Error { message: text } => {
            message = reason(text);
            (Error, None)
        }
        McpServerState::Disconnected { message: text } => {
            message = reason(text);
            (Disconnected, None)
        }
        McpServerState::Timeout { message: text } => {
            message = reason(text);
            (Timeout, None)
        }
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
        message: message.filter(|message| !message.text.is_empty()),
    }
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

fn display_path(path: &std::path::Path, device: bool) -> OverviewText {
    let display = if device {
        path.file_name().unwrap_or_default().to_string_lossy()
    } else {
        path.to_string_lossy()
    };
    clipped(&display, MAX_PATH_BYTES)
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
    let goal = facts.goal.map(|goal| project_goal(goal, MAX_TEXT_BYTES));
    let plan = facts.planning.plan(None).map(|plan| {
        let (done, total) = plan.progress();
        OverviewPlan {
            id: text(&plan.id),
            title: text(&plan.title),
            created_at: Some(plan.created_at),
            updated_at: Some(plan.updated_at),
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
        path: display_path(&request.binding.path, device),
        kind: match request.source {
            WorkspaceSource::Allocate { .. } => OverviewWorkspaceKind::Allocate,
            WorkspaceSource::Share { .. } => OverviewWorkspaceKind::Share,
        },
    });
    Ok(FlowOverviewResponse {
        flow,
        cursor: super::wire::cursor(facts.cursor)?,
        project_root: facts.project_root.map(|path| display_path(path, device)),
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

#[cfg(test)]
mod tests {
    use super::*;
    use atman_runtime::mcp::McpServerStatus;

    fn server(state: McpServerState) -> McpServerStatus {
        McpServerStatus {
            name: "docs".into(),
            transport: TransportKind::Stdio,
            state,
        }
    }

    #[test]
    fn only_failed_servers_carry_a_masked_and_bounded_reason() {
        let redactor = Redactor::builtin();
        let hostile = "spawn failed \u{1b}[31mred\u{1b}[0m \
            https://u:hunter2@h.example/x?api_key=abc123 Authorization: Bearer abcdefgh12345 \
            --token=zzz9 ghp_0123456789abcdefghijklmnopqrstuvwxyz01 \
            --password flagpw1 password = spacedpw2 x-api-key:nospacekey3 X-Auth-Token: sh0rt \
            Cookie: sess=cookiea4; other=cookieb5 api%5Fkey=encodedkey6";
        for state in [
            McpServerState::Error {
                message: hostile.into(),
            },
            McpServerState::Disconnected {
                message: hostile.into(),
            },
            McpServerState::Timeout {
                message: hostile.into(),
            },
        ] {
            let view = mcp_server(&server(state), &redactor, true);
            let message = view.message.unwrap();
            assert!(
                message
                    .text
                    .starts_with("spawn failed red https://h.example/x")
            );
            for secret in [
                "hunter2",
                "abc123",
                "abcdefgh12345",
                "zzz9",
                "ghp_0123",
                "flagpw1",
                "spacedpw2",
                "nospacekey3",
                "sh0rt",
                "cookiea4",
                "cookieb5",
                "encodedkey6",
                "\u{1b}",
            ] {
                assert!(
                    !message.text.contains(secret),
                    "{secret} in {}",
                    message.text
                );
            }
        }
        for state in [
            McpServerState::Disabled,
            McpServerState::Pending,
            McpServerState::Connecting,
            McpServerState::Connected {
                tool_count: 2,
                tools: Vec::new(),
            },
        ] {
            assert!(
                mcp_server(&server(state), &redactor, true)
                    .message
                    .is_none()
            );
        }
        // The cut comes after masking: a secret that straddles the limit is hidden, not split.
        let long = format!("{} API_KEY=SECRETSECRET", "x".repeat(MAX_TEXT_BYTES - 6));
        let view = mcp_server(
            &server(McpServerState::Error { message: long }),
            &redactor,
            true,
        );
        let message = view.message.unwrap();
        assert!(message.truncated && message.text.len() <= MAX_TEXT_BYTES);
        assert!(!message.text.contains("SECRET"), "{}", message.text);
        // An empty reason is no reason.
        let blank = McpServerState::Error {
            message: " \n ".into(),
        };
        assert!(
            mcp_server(&server(blank), &redactor, true)
                .message
                .is_none()
        );
    }

    #[test]
    fn a_huge_failure_text_is_cut_before_it_is_cleaned_and_masked() {
        let redactor = Redactor::builtin();
        // Leading blanks do not use up the window, and a secret behind the window is never read.
        let huge = format!(
            " \n{}API_KEY=visible1 {} API_KEY=BEYONDWINDOW",
            "é".repeat(10),
            "x".repeat(10 * 1024 * 1024)
        );
        let started = std::time::Instant::now();
        let message = failure_message(&huge, &redactor);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        assert!(message.truncated && message.text.len() <= MAX_TEXT_BYTES);
        assert!(message.text.starts_with("éééééééééé"), "{}", message.text);
        assert!(!message.text.contains("visible1") && !message.text.contains("BEYOND"));
        // A message inside the window keeps its own truncation flag.
        assert!(!failure_message("short", &redactor).truncated);
    }

    #[test]
    fn a_paired_device_gets_the_state_of_a_failed_server_but_not_the_reason() {
        let redactor = Redactor::builtin();
        let snapshot = ContextSnapshot {
            mcp_servers: vec![server(McpServerState::Error {
                message: "spawn failed".into(),
            })],
            ..ContextSnapshot::default()
        };
        let operator = project_mcp(&snapshot, &redactor, false).unwrap();
        assert_eq!(
            operator.servers[0].message.as_ref().unwrap().text,
            "spawn failed"
        );
        let device = project_mcp(&snapshot, &redactor, true).unwrap();
        assert_eq!(device.servers[0].state, OverviewMcpState::Error);
        assert!(device.servers[0].message.is_none());
        assert!(
            !serde_json::to_string(&device)
                .unwrap()
                .contains("spawn failed")
        );
    }
}
