use crate::UiState;
use tokio::sync::mpsc;

use super::TuiControl;
use crate::app::AppState;
use crate::input::InputEditor;
use crate::keys::KeyAction;
use crate::{app, layout};

pub(crate) fn enter_selection_mode(app: &mut AppState) -> bool {
    let points = app.last_selection_projection.visual_points();
    let Some(index) = points.len().checked_sub(1) else {
        app.yank_mode = false;
        app.selection = None;
        app.push_note("no visible selectable content", app::NoteLevel::Warn);
        return false;
    };
    let current = &points[index];
    app.yank_mode = true;
    app.yank_index = index;
    app.selection = Some(crate::selection::selection_begin(
        current.point.clone(),
        current.owner_revision,
        app.last_selection_projection.structure_revision,
    ));
    app.push_note(
        "select & copy — move, v anchor, Enter copy, Esc cancel",
        app::NoteLevel::Info,
    );
    true
}

fn selection_cursor_note(app: &mut AppState, points: &[crate::selection::VisualSelectionPoint]) {
    let Some(current) = points.get(app.yank_index) else {
        return;
    };
    app.push_note(
        format!(
            "select & copy — row {} col {}",
            current.row + 1,
            current.col + 1
        ),
        app::NoteLevel::Info,
    );
}

pub(crate) fn copy_text(app: &mut AppState, text: &str, success: String) {
    app.copy_to_clipboard(
        crate::clipboard::writes::Payload::Text(text.to_owned()),
        Some(success),
        None,
    );
}

pub(crate) fn copy_last_message(app: &mut AppState) {
    let text = app.items.copy_message();
    match text {
        Some(t) if !t.is_empty() => {
            let n = t.chars().count();
            copy_text(app, &t, format!("copied {n} chars from last message"));
        }
        _ => app.push_note("no assistant message to copy", app::NoteLevel::Warn),
    }
}

pub(crate) fn copy_last_tool(app: &mut AppState) {
    let text = app.items.copy_tool();
    match text {
        Some(t) => {
            let n = t.chars().count();
            copy_text(app, &t, format!("copied {n} chars from last tool output"));
        }
        _ => app.push_note("no tool output to copy", app::NoteLevel::Warn),
    }
}

pub(crate) fn handle_yank_key(action: &KeyAction, app: &mut AppState) -> bool {
    let points = app.last_selection_projection.visual_points();
    if points.is_empty() {
        app.yank_mode = false;
        app.selection = None;
        app.push_note("no visible selectable content", app::NoteLevel::Warn);
        return true;
    }
    app.yank_index = app.yank_index.min(points.len() - 1);
    let anchored = app
        .selection
        .as_ref()
        .is_some_and(|state| state.phase != crate::selection::SelectionPhase::Pending);
    let domain = app
        .selection
        .as_ref()
        .map(|state| state.anchor.domain.clone());

    let eligible = |index: usize| !anchored || domain.as_ref() == Some(&points[index].point.domain);
    let move_to = |app: &mut AppState, index: usize| {
        let current = &points[index];
        app.yank_index = index;
        app.selection = match app.selection.as_ref() {
            Some(state) if anchored => crate::selection::selection_extend(
                state,
                current.point.clone(),
                state.owner_revision,
                app.last_selection_projection.structure_revision,
            ),
            _ => Some(crate::selection::selection_begin(
                current.point.clone(),
                current.owner_revision,
                app.last_selection_projection.structure_revision,
            )),
        };
    };

    match action {
        KeyAction::Escape => {
            app.yank_mode = false;
            app.selection = None;
            app.push_note("selection cancelled", app::NoteLevel::Info);
        }
        KeyAction::Char('v') | KeyAction::Char('V') => {
            let current = &points[app.yank_index];
            app.selection = Some(crate::selection::selection_begin(
                current.point.clone(),
                current.owner_revision,
                app.last_selection_projection.structure_revision,
            ));
            if let Some(state) = app.selection.as_mut() {
                state.phase = crate::selection::SelectionPhase::Active;
            }
            app.push_note("selection anchor set", app::NoteLevel::Info);
        }
        KeyAction::Char('h') | KeyAction::CursorLeft => {
            if let Some(index) = (0..app.yank_index).rev().find(|index| eligible(*index)) {
                move_to(app, index);
                selection_cursor_note(app, &points);
            }
        }
        KeyAction::Char('l') | KeyAction::CursorRight => {
            if let Some(index) = (app.yank_index + 1..points.len()).find(|index| eligible(*index)) {
                move_to(app, index);
                selection_cursor_note(app, &points);
            }
        }
        KeyAction::Char('j') | KeyAction::HistoryDown => {
            let current = &points[app.yank_index];
            if let Some(row) = points
                .iter()
                .enumerate()
                .filter(|(index, point)| eligible(*index) && point.row > current.row)
                .map(|(_, point)| point.row)
                .min()
                && let Some((index, _)) = points
                    .iter()
                    .enumerate()
                    .filter(|(index, point)| eligible(*index) && point.row == row)
                    .min_by_key(|(_, point)| point.col.abs_diff(current.col))
            {
                move_to(app, index);
                selection_cursor_note(app, &points);
            }
        }
        KeyAction::Char('k') | KeyAction::HistoryUp => {
            let current = &points[app.yank_index];
            if let Some(row) = points
                .iter()
                .enumerate()
                .filter(|(index, point)| eligible(*index) && point.row < current.row)
                .map(|(_, point)| point.row)
                .max()
                && let Some((index, _)) = points
                    .iter()
                    .enumerate()
                    .filter(|(index, point)| eligible(*index) && point.row == row)
                    .min_by_key(|(_, point)| point.col.abs_diff(current.col))
            {
                move_to(app, index);
                selection_cursor_note(app, &points);
            }
        }
        KeyAction::Char('g') | KeyAction::Char('G') => {
            let surface = points[app.yank_index].surface;
            let mut candidates = points
                .iter()
                .enumerate()
                .filter(|(index, point)| eligible(*index) && point.surface == surface)
                .map(|(index, _)| index);
            let index = if matches!(action, KeyAction::Char('g')) {
                candidates.next()
            } else {
                candidates.next_back()
            };
            if let Some(index) = index {
                move_to(app, index);
                selection_cursor_note(app, &points);
            }
        }
        KeyAction::Tab | KeyAction::BackTab if !anchored => {
            let surface = points[app.yank_index].surface;
            let index = if matches!(action, KeyAction::Tab) {
                points.iter().position(|point| point.surface > surface)
            } else {
                points
                    .iter()
                    .enumerate()
                    .rev()
                    .find(|(_, point)| point.surface < surface)
                    .map(|(index, _)| index)
            };
            if let Some(index) = index {
                move_to(app, index);
                selection_cursor_note(app, &points);
            }
        }
        KeyAction::Submit => {
            let payload = app.selection.as_ref().and_then(|state| {
                crate::selection::selection_copy_payload(&app.last_selection_projection, state)
            });
            match payload {
                Some(crate::selection::CopyPayload::Markdown(text))
                | Some(crate::selection::CopyPayload::PlainText(text))
                | Some(crate::selection::CopyPayload::Preview(text)) => {
                    let n = text.chars().count();
                    copy_text(app, &text, format!("copied {n} chars"));
                    app.yank_mode = false;
                }
                None => app.push_note("set an anchor and select text first", app::NoteLevel::Warn),
            }
        }
        _ => {}
    }
    true
}

pub(crate) fn is_approval_key(action: &KeyAction) -> bool {
    matches!(
        action,
        KeyAction::Char('1'..='9')
            | KeyAction::Char('a')
            | KeyAction::Char('A')
            | KeyAction::Char('m')
            | KeyAction::Char('M')
            | KeyAction::Char('d')
            | KeyAction::Char('D')
            | KeyAction::Char('s')
            | KeyAction::Char('S')
            | KeyAction::Char('x')
            | KeyAction::Char('X')
            | KeyAction::Char('g')
            | KeyAction::Char('G')
            | KeyAction::Char('f')
            | KeyAction::Char('F')
            | KeyAction::Char('[')
            | KeyAction::Char(']')
            | KeyAction::Escape
    )
}

pub(crate) fn handle_approval_key(
    action: &KeyAction,
    app: &mut AppState,
    control_tx: Option<&crate::ControlSender>,
) -> bool {
    let Some(tx) = control_tx else {
        return false;
    };
    let groups = app.approval_review.groups.clone();
    let canonical = if matches!(action, KeyAction::Char('1'..='9')) {
        app.approval_review.numbered.clone()
    } else {
        app.approval_review.requests.clone()
    };
    let scope = crate::approval::grant_scope;
    let deny_armed = app
        .deny_arm
        .map(|t| t.elapsed() < std::time::Duration::from_millis(2000))
        .unwrap_or(false);
    if !deny_armed {
        app.deny_arm = None;
    }
    match action {
        KeyAction::Char(c) => match c {
            '1'..='9' if deny_armed => {
                let idx = (*c as u8 - b'1') as usize;
                if let Some(p) = canonical.get(idx) {
                    app.submit_permission(
                        tx,
                        crate::approval::DecisionRequest {
                            id: uuid::Uuid::now_v7(),
                            selector: atman_runtime::permission::PermissionSelector::RequestIds(
                                vec![p.request_id.clone()],
                            ),
                            expected_revision: p.revision,
                            action: atman_runtime::permission::PermissionAction::Deny,
                            grant_scope: None,
                            reason: Some("denied by user".into()),
                        },
                    );
                }
                app.deny_arm = None;
                true
            }
            '1'..='9' => {
                let idx = (*c as u8 - b'1') as usize;
                if let Some(p) = canonical.get(idx) {
                    app.submit_permission(
                        tx,
                        crate::approval::DecisionRequest {
                            id: uuid::Uuid::now_v7(),
                            selector: atman_runtime::permission::PermissionSelector::RequestIds(
                                vec![p.request_id.clone()],
                            ),
                            expected_revision: p.revision,
                            action: atman_runtime::permission::PermissionAction::Approve,
                            grant_scope: scope(p, app.approval_scope_index),
                            reason: None,
                        },
                    );
                }
                true
            }
            '[' | ']' => {
                let ids: Vec<_> = groups.iter().map(|group| group.group_id.clone()).collect();
                if !ids.is_empty() {
                    let current = app
                        .selected_permission_group
                        .as_ref()
                        .and_then(|id| ids.iter().position(|candidate| candidate == id))
                        .unwrap_or(0);
                    let next = if *c == '[' {
                        current.checked_sub(1).unwrap_or(ids.len() - 1)
                    } else {
                        (current + 1) % ids.len()
                    };
                    app.selected_permission_group = Some(ids[next].clone());
                }
                true
            }
            's' | 'S' => {
                let has_path_scope = !canonical.is_empty()
                    && canonical.iter().all(|p| {
                        p.payload.provenance.path.is_some()
                            && p.payload.provenance.workspace_root.is_some()
                            && p.payload
                                .provenance
                                .path
                                .as_ref()
                                .zip(p.payload.provenance.workspace_root.as_ref())
                                .is_some_and(|(path, root)| {
                                    std::path::Path::new(path).strip_prefix(root).is_ok()
                                })
                    });
                let has_flow_access_grant = canonical.iter().any(|request| {
                    request.payload.provenance.flow_access.is_some() && request.session_flow_grant
                });
                let all_sessions_only = has_flow_access_grant
                    && canonical.iter().all(|request| {
                        request
                            .payload
                            .provenance
                            .flow_access
                            .as_ref()
                            .is_some_and(|fa| {
                                matches!(
                                    fa.target,
                                    atman_runtime::flow_store::access::AccessTarget::AllSessions
                                )
                            })
                    });
                let available = if has_flow_access_grant {
                    2
                } else if canonical.iter().any(|request| request.one_time_only) {
                    1
                } else if has_path_scope {
                    3
                } else {
                    2
                };
                app.approval_scope_index = (app.approval_scope_index + 1) % available;
                let label = match app.approval_scope_index {
                    0 => "call",
                    1 if all_sessions_only => "this session",
                    1 if has_flow_access_grant => "target session",
                    1 => "tool",
                    2 if has_path_scope => "path",
                    _ => "call",
                };
                app.push_toast(
                    format!("grant scope: {label}"),
                    app::NoteLevel::Info,
                    std::time::Duration::from_secs(3),
                    app::ToastPosition::TopRight,
                );
                true
            }
            'x' | 'X' => {
                if let Some(group) = app
                    .selected_permission_group
                    .as_ref()
                    .and_then(|id| groups.iter().find(|group| &group.group_id == id))
                    .or_else(|| groups.first())
                {
                    app.approval_review
                        .select_group(group, &app.pending_permissions);
                    app.approval_review.members = !app.approval_review.members;
                }
                true
            }
            'g' | 'G' | 'f' | 'F' => {
                let selected_group = app
                    .selected_permission_group
                    .clone()
                    .or_else(|| app.pending_permission_groups.keys().next().cloned());
                if let Some(group_id) = selected_group
                    && let Some(group) = groups
                        .iter()
                        .find(|group| group.group_id == group_id)
                        .cloned()
                {
                    let action = if matches!(c, 'f' | 'F') {
                        atman_runtime::permission::PermissionAction::Defer
                    } else if deny_armed {
                        atman_runtime::permission::PermissionAction::Deny
                    } else {
                        atman_runtime::permission::PermissionAction::Approve
                    };
                    app.submit_permission(
                        tx,
                        crate::approval::DecisionRequest {
                            id: uuid::Uuid::now_v7(),
                            selector: atman_runtime::permission::PermissionSelector::Group(
                                group.group_id.clone(),
                            ),
                            expected_revision: group.revision,
                            action,
                            grant_scope: (action
                                == atman_runtime::permission::PermissionAction::Approve)
                                .then_some(atman_runtime::permission::GrantScope::CurrentCall),
                            reason: (action == atman_runtime::permission::PermissionAction::Deny)
                                .then(|| "denied by user".into()),
                        },
                    );
                }
                app.deny_arm = None;
                true
            }
            'a' | 'A' => {
                for group in &groups {
                    app.submit_permission(
                        tx,
                        crate::approval::DecisionRequest {
                            id: uuid::Uuid::now_v7(),
                            selector: atman_runtime::permission::PermissionSelector::Group(
                                group.group_id.clone(),
                            ),
                            expected_revision: group.revision,
                            action: atman_runtime::permission::PermissionAction::Approve,
                            grant_scope: Some(atman_runtime::permission::GrantScope::CurrentCall),
                            reason: None,
                        },
                    );
                }
                for p in &canonical {
                    app.submit_permission(
                        tx,
                        crate::approval::DecisionRequest {
                            id: uuid::Uuid::now_v7(),
                            selector: atman_runtime::permission::PermissionSelector::RequestIds(
                                vec![p.request_id.clone()],
                            ),
                            expected_revision: p.revision,
                            action: atman_runtime::permission::PermissionAction::Approve,
                            grant_scope: scope(p, app.approval_scope_index),
                            reason: None,
                        },
                    );
                }

                app.deny_arm = None;
                true
            }
            'm' | 'M' => {
                if let Some(p) = app
                    .approval_review
                    .selected_flow_access_request()
                    .filter(|req| req.session_flow_grant)
                {
                    app.submit_permission(
                        tx,
                        crate::approval::DecisionRequest {
                            id: uuid::Uuid::now_v7(),
                            selector: atman_runtime::permission::PermissionSelector::RequestIds(
                                vec![p.request_id.clone()],
                            ),
                            expected_revision: p.revision,
                            action: atman_runtime::permission::PermissionAction::Approve,
                            grant_scope: Some(
                                atman_runtime::permission::GrantScope::SessionFlowAccess,
                            ),
                            reason: None,
                        },
                    );
                } else {
                    let rememberable: Vec<_> = canonical
                        .iter()
                        .filter(|p| {
                            p.payload.provenance.flow_access.is_some() && p.session_flow_grant
                        })
                        .collect();
                    if rememberable.is_empty() {
                        app.push_toast(
                            "Remember (m) is available for cross-session flow access",
                            app::NoteLevel::Info,
                            std::time::Duration::from_secs(3),
                            app::ToastPosition::TopRight,
                        );
                    } else {
                        for p in rememberable {
                            app.submit_permission(
                                tx,
                                crate::approval::DecisionRequest {
                                    id: uuid::Uuid::now_v7(),
                                    selector:
                                        atman_runtime::permission::PermissionSelector::RequestIds(
                                            vec![p.request_id.clone()],
                                        ),
                                    expected_revision: p.revision,
                                    action: atman_runtime::permission::PermissionAction::Approve,
                                    grant_scope: Some(
                                        atman_runtime::permission::GrantScope::SessionFlowAccess,
                                    ),
                                    reason: None,
                                },
                            );
                        }
                    }
                }
                app.deny_arm = None;
                true
            }
            'd' | 'D' => {
                let pending_len = canonical.len();
                let deny_first = pending_len <= 1 || deny_armed;
                if deny_first {
                    if let Some(p) = canonical.first() {
                        app.submit_permission(
                            tx,
                            crate::approval::DecisionRequest {
                                id: uuid::Uuid::now_v7(),
                                selector: atman_runtime::permission::PermissionSelector::RequestIds(
                                    vec![p.request_id.clone()],
                                ),
                                expected_revision: p.revision,
                                action: atman_runtime::permission::PermissionAction::Deny,
                                grant_scope: None,
                                reason: Some("denied by user".into()),
                            },
                        );
                    }
                    app.deny_arm = None;
                } else {
                    app.deny_arm = Some(std::time::Instant::now());
                    app.push_toast(
                        format!("d + N to deny nth, dd to deny first (of {pending_len})"),
                        app::NoteLevel::Info,
                        std::time::Duration::from_secs(3),
                        app::ToastPosition::TopRight,
                    );
                }
                true
            }
            _ => {
                app.deny_arm = None;
                false
            }
        },
        KeyAction::Escape => {
            for group in &groups {
                app.submit_permission(
                    tx,
                    crate::approval::DecisionRequest {
                        id: uuid::Uuid::now_v7(),
                        selector: atman_runtime::permission::PermissionSelector::Group(
                            group.group_id.clone(),
                        ),
                        expected_revision: group.revision,
                        action: atman_runtime::permission::PermissionAction::Deny,
                        grant_scope: None,
                        reason: Some("user pressed Esc".into()),
                    },
                );
            }
            for p in &canonical {
                app.submit_permission(
                    tx,
                    crate::approval::DecisionRequest {
                        id: uuid::Uuid::now_v7(),
                        selector: atman_runtime::permission::PermissionSelector::RequestIds(vec![
                            p.request_id.clone(),
                        ]),
                        expected_revision: p.revision,
                        action: atman_runtime::permission::PermissionAction::Deny,
                        grant_scope: None,
                        reason: Some("user pressed Esc".into()),
                    },
                );
            }
            let _ = tx.send(TuiControl::CancelFlow);

            app.deny_arm = None;
            app.cancel_running_activities();
            true
        }
        _ => false,
    }
}

pub(crate) fn dispatch_approval_click(
    click: crate::approval_bar::ApprovalClick,
    app: &mut AppState,
    control_tx: Option<&crate::ControlSender>,
) {
    crate::approval_bar::dispatch(click, app, control_tx);
}

fn submit_mcp_mutation(
    app: &mut UiState,
    tx: Option<&crate::ControlSender>,
    action: crate::settings::SettingsMutation,
) {
    if app.mcp_pending_mutation.is_some() {
        return;
    }
    match crate::settings::SettingsMutationRequest::send(action, tx) {
        Ok(request) => {
            app.mcp_pending_mutation = Some(request.id);
            app.push_toast(
                "Saving MCP settings…",
                app::NoteLevel::Info,
                std::time::Duration::from_secs(3),
                app::ToastPosition::TopRight,
            );
        }
        Err(error) => app.push_toast(
            error,
            app::NoteLevel::Error,
            std::time::Duration::from_secs(5),
            app::ToastPosition::TopRight,
        ),
    }
}

pub(crate) fn handle_mcp_panel_key(
    action: &KeyAction,
    app: &mut UiState,
    control_tx: Option<&crate::ControlSender>,
) -> bool {
    if app.modal_notification.is_some() || app.wm.modals.any_open() {
        return false;
    }
    let Some(id) = app.wm.focused_id().filter(|id| {
        app.wm.panels.iter().any(|panel| {
            panel.id == *id && matches!(panel.content_kind, crate::wm::WindowContent::Mcp)
        })
    }) else {
        return false;
    };
    if app.remote_mcp.is_some() {
        app.wm.interaction.last_hitmap.mcp_action_rects.clear();
        app.wm.interaction.last_hitmap.mcp_row_rects.clear();
        if matches!(action, KeyAction::Char('q')) {
            app.wm.request_close(id, &mut app.app);
            return true;
        }
        return control_tx.is_some_and(|tx| handle_remote_mcp_key(action, &mut app.app, tx));
    }
    if app.mcp_pending_mutation.is_some() && matches!(action, KeyAction::Char('d' | 'r')) {
        return true;
    }
    app.wm.interaction.last_hitmap.mcp_action_rects.clear();
    app.wm.interaction.last_hitmap.mcp_row_rects.clear();
    app.mcp_selected = app
        .mcp_selected
        .min(app.context.mcp_servers.len().saturating_sub(1));
    let selected_name = app
        .context
        .mcp_servers
        .get(app.mcp_selected)
        .map(|server| server.name.clone());
    if let Some(armed) = app.mcp_remove_armed.take() {
        if selected_name.as_deref() == Some(armed.as_str())
            && matches!(action, KeyAction::Submit | KeyAction::Char('r'))
        {
            submit_mcp_mutation(
                app,
                control_tx,
                crate::settings::SettingsMutation::RemoveMcp { name: armed },
            );
            return true;
        }
        if matches!(action, KeyAction::Escape) {
            return true;
        }
    }
    let server_count = app.context.mcp_servers.len();
    match action {
        KeyAction::Tab => {
            app.mcp_browser_tab = app.mcp_browser_tab.next();
            ensure_mcp_tab_data(app, control_tx);
            return true;
        }
        KeyAction::HistoryUp | KeyAction::Char('k') => {
            app.mcp_remove_armed = None;
            if app.mcp_selected > 0 {
                app.mcp_selected -= 1;
            }
            return true;
        }
        KeyAction::HistoryDown | KeyAction::Char('j') => {
            app.mcp_remove_armed = None;
            if app.mcp_selected + 1 < server_count {
                app.mcp_selected += 1;
            }
            return true;
        }
        KeyAction::Submit => {
            if let Some(s) = app.context.mcp_servers.get(app.mcp_selected) {
                let name = s.name.clone();
                if !app.expanded_mcp_servers.remove(&name) {
                    app.expanded_mcp_servers.insert(name);
                }
            }
            ensure_mcp_tab_data(app, control_tx);
            return true;
        }
        KeyAction::Char('d') => {
            if let Some(s) = app.context.mcp_servers.get(app.mcp_selected) {
                let name = s.name.clone();
                submit_mcp_mutation(
                    app,
                    control_tx,
                    crate::settings::SettingsMutation::ToggleMcp { name },
                );
            }
            return true;
        }
        KeyAction::Char('r') => {
            if let Some(s) = app.context.mcp_servers.get(app.mcp_selected) {
                app.mcp_remove_armed = Some(s.name.clone());
            }
            return true;
        }
        KeyAction::Char('a') => {
            app.wm.modals.open_mcp_add();
            return true;
        }
        KeyAction::Char('e') => {
            if let Some(server) = app.context.mcp_servers.get(app.mcp_selected) {
                let name = server.name.clone();
                if let Err(error) = app.wm.modals.open_mcp_edit(&name) {
                    app.push_toast(
                        error,
                        app::NoteLevel::Warn,
                        std::time::Duration::from_secs(4),
                        app::ToastPosition::TopRight,
                    );
                }
            }
            return true;
        }
        KeyAction::Char('t') => {
            if let Some(s) = app.context.mcp_servers.get(app.mcp_selected) {
                let name = s.name.clone();
                if let Some(tx) = control_tx {
                    let _ = tx.send(TuiControl::McpTest { name: name.clone() });
                    app.push_toast(
                        format!("testing {name}…"),
                        app::NoteLevel::Info,
                        std::time::Duration::from_secs(10),
                        app::ToastPosition::TopRight,
                    );
                } else {
                    app.push_toast(
                        "test not available (no control channel)",
                        app::NoteLevel::Warn,
                        std::time::Duration::from_secs(3),
                        app::ToastPosition::TopRight,
                    );
                }
            }
            return true;
        }
        KeyAction::Char('q') => {
            app.wm.request_close(id, &mut app.app);
            return true;
        }
        _ => {}
    }
    false
}

fn handle_remote_mcp_key(
    action: &KeyAction,
    app: &mut crate::app::AppState,
    tx: &crate::ControlSender,
) -> bool {
    use crate::mcp_manager::remote::Command;
    let Some(browser) = &mut app.remote_mcp else {
        return false;
    };
    if tx.binding() != Some(&browser.binding) {
        return false;
    }
    let selected = browser.servers.get(app.mcp_selected);
    let entry = selected
        .filter(|server| server.is_ok() && app.expanded_mcp_servers.contains(&server.name))
        .map(|server| server.name.clone());
    if browser.pending.is_some()
        && matches!(
            action,
            KeyAction::Tab | KeyAction::Submit | KeyAction::Char('t' | 'R' | 'f' | '[' | ']')
        )
    {
        return true;
    }
    match action {
        KeyAction::HistoryUp | KeyAction::Char('k') => {
            app.mcp_selected = app.mcp_selected.saturating_sub(1);
        }
        KeyAction::HistoryDown | KeyAction::Char('j') => {
            app.mcp_selected = (app.mcp_selected + 1).min(browser.servers.len().saturating_sub(1));
        }
        KeyAction::Submit => {
            if let Some(server) = selected {
                let was_open = app.expanded_mcp_servers.remove(&server.name);
                app.expanded_mcp_servers.clear();
                if !was_open {
                    let (name, connected) = (server.name.clone(), server.is_ok());
                    app.expanded_mcp_servers.insert(name.clone());
                    if connected {
                        browser.entries(tx, name, app.mcp_browser_tab, 0);
                    }
                }
            }
        }
        KeyAction::Tab => {
            app.mcp_browser_tab = app.mcp_browser_tab.next();
            if let Some(server) = browser
                .servers
                .iter()
                .find(|server| server.is_ok() && app.expanded_mcp_servers.contains(&server.name))
            {
                browser.entries(tx, server.name.clone(), app.mcp_browser_tab, 0);
            }
        }
        KeyAction::Char('t') => {
            if let Some(server) = selected {
                browser.request(
                    tx,
                    Command::Test {
                        server: server.name.clone(),
                    },
                );
            }
        }
        KeyAction::Char('R') => browser.request(tx, Command::Reload),
        KeyAction::Char('f' | '[' | ']') => {
            let page = browser.current_page(entry.as_deref(), app.mcp_browser_tab);
            let offset = match action {
                KeyAction::Char('f') => Some(page.map_or(0, |page| page.offset)),
                _ => page.and_then(|page| page.target(*action == KeyAction::Char(']'))),
            };
            if let Some(offset) = offset {
                match entry {
                    Some(server) => browser.entries(tx, server, app.mcp_browser_tab, offset),
                    None => browser.servers(tx, offset),
                }
            }
        }
        KeyAction::Char('e') => {
            use crate::flow_hub::{Action, HubRequest};
            use atman_proto::hosts::{HostSettingsSection, ReadHostSettingsRequest};
            app.open_flow_hub = Some(Action::Load(HubRequest::SettingsCatalog {
                host: crate::flow_hub::SettingsHost::Remote(browser.host.clone()),
                request: ReadHostSettingsRequest {
                    section: HostSettingsSection::Mcp,
                    query: String::new(),
                    offset: 0,
                },
            }));
        }
        // Configuration editing lives in the original Host Settings directory.
        KeyAction::Char('a' | 'd' | 'r') => {}
        _ => return false,
    }
    true
}

fn ensure_mcp_tab_data(app: &mut UiState, control_tx: Option<&crate::ControlSender>) {
    let Some(tx) = control_tx else {
        return;
    };
    for server in &app.context.mcp_servers {
        if !server.is_ok() || !app.expanded_mcp_servers.contains(&server.name) {
            continue;
        }
        let name = server.name.clone();
        let request = match app.mcp_browser_tab {
            crate::mcp_manager::McpBrowserTab::Resources
                if !app.mcp_resources_cache.contains_key(&name) =>
            {
                Some(TuiControl::McpListResources { name })
            }
            crate::mcp_manager::McpBrowserTab::Prompts
                if !app.mcp_prompts_cache.contains_key(&name) =>
            {
                Some(TuiControl::McpListPrompts { name })
            }
            _ => None,
        };
        if let Some(request) = request {
            let _ = tx.send(request);
        }
    }
}

pub(crate) fn handle_key(
    action: KeyAction,
    app: &mut UiState,
    editor: &mut InputEditor,
    interrupt_prompt: &mut Option<std::time::Instant>,
    submit_tx: Option<&mpsc::UnboundedSender<crate::TuiSubmission>>,
    control_tx: Option<&crate::ControlSender>,
) {
    if !app.composer_visible()
        && !matches!(
            action,
            KeyAction::Quit
                | KeyAction::Interrupt
                | KeyAction::HardStop
                | KeyAction::OpenCommandPalette
                | KeyAction::SearchHistory
                | KeyAction::OpenProjectHub
                | KeyAction::HelpModal
                | KeyAction::ToggleMouseCapture
                | KeyAction::CyclePanelForward
                | KeyAction::CyclePanelBackward
        )
    {
        return;
    }
    match action {
        crate::keys::KeyAction::CyclePanelForward => {
            app.wm.cycle_focus(true);
            return;
        }
        crate::keys::KeyAction::CyclePanelBackward => {
            app.wm.cycle_focus(false);
            return;
        }
        _ => {}
    }

    if let KeyAction::Tab = action {
        if !app.wm.modals.any_open()
            && let Some(id) = app.wm.focused_id()
            && let Some(panel) = app.wm.panels.iter_mut().find(|p| p.id == id)
            && matches!(panel.content_kind, crate::wm::WindowContent::Mermaid { .. })
        {
            panel.split = !panel.split;
            app.mark_visual_dirty();
            return;
        }
    }

    if handle_mcp_panel_key(&action, app, control_tx) {
        return;
    }
    if app.modal_notification.is_some() {
        if matches!(action, KeyAction::Escape) {
            app.modal_notification = None;
        }
        return;
    }
    if app.submission_focus {
        handle_submission_queue_key(&action, app, control_tx);
        return;
    }
    if app.focused_inline_control.is_some()
        && !app.wm.any_modal_open()
        && app.wm.focused_id().is_none()
    {
        handle_inline_widget_key(&action, app, control_tx);
        return;
    }
    if matches!(action, KeyAction::FocusInlineWidget) {
        if focus_first_inline_widget(&mut app.app) {
            app.popup.close();
        }
        return;
    }
    if matches!(action, KeyAction::BackTab) {
        if !app.queued_submissions.is_empty() || app.queued_submission_edit.is_some() {
            app.submission_focus = true;
            let selected = app.selected_submission;
            app.select_submission(selected);
            app.popup.close();
            return;
        }
        if focus_first_inline_widget(&mut app.app) {
            app.popup.close();
            return;
        }
    }
    app.wm.sync_modals();
    if let KeyAction::OpenCommandPalette = action {
        app.wm.modals.palette.open_for(&app.app);
        return;
    }
    if let KeyAction::OpenProjectHub = action {
        let canvas = app
            .last_full_rect
            .or(app.last_transcript_rect)
            .unwrap_or_default();
        let project_root = app.project_root.clone();
        let active_remote = match app.items.remote.address.as_ref() {
            Some(crate::control::ViewAddress::Remote { host, .. }) => Some(host.alias.to_string()),
            _ => None,
        };
        app.wm.open_project_hub(
            canvas,
            app.project_sidebar.clone(),
            project_root.as_deref(),
            control_tx,
        );
        if let Some(alias) = active_remote {
            app.wm.show_remote_projects(&alias, None);
        }
        return;
    }
    let startup_recent_len = app
        .startup_card
        .as_ref()
        .map(|card| card.recent.len().min(app.startup_session_rects.len()));
    let mut startup_released_to_input = false;
    if app.startup_intro.is_none() {
        match (app.startup_focus, startup_recent_len) {
            (crate::app::StartupFocus::Recent, Some(len)) if len > 0 => match &action {
                KeyAction::Tab | KeyAction::Escape => {
                    app.startup_focus = crate::app::StartupFocus::Input;
                    app.startup_last_click = None;
                    return;
                }
                KeyAction::BackTab => return,
                KeyAction::HistoryUp => {
                    app.startup_selected_session = app.startup_selected_session.saturating_sub(1);
                    return;
                }
                KeyAction::HistoryDown => {
                    app.startup_selected_session =
                        (app.startup_selected_session + 1).min(len.saturating_sub(1));
                    return;
                }
                KeyAction::Char(c) if c.is_ascii_digit() && *c != '0' => {
                    let index = (*c as usize) - ('1' as usize);
                    if index < len {
                        app.startup_selected_session = index;
                    }
                    return;
                }
                KeyAction::Submit => {
                    let index = app.startup_selected_session.min(len.saturating_sub(1));
                    request_startup_session(app, control_tx, index);
                    return;
                }
                KeyAction::Char(_) => {
                    app.startup_focus = crate::app::StartupFocus::Input;
                    app.startup_last_click = None;
                    startup_released_to_input = true;
                }
                _ => return,
            },
            (crate::app::StartupFocus::Input, Some(len))
                if len > 0 && matches!(action, KeyAction::BackTab) =>
            {
                app.startup_focus = crate::app::StartupFocus::Recent;
                app.startup_selected_session = app.startup_selected_session.min(len - 1);
                app.startup_last_click = None;
                app.popup.close();
                return;
            }
            (crate::app::StartupFocus::Recent, _) => {
                app.startup_focus = crate::app::StartupFocus::Input;
                app.startup_last_click = None;
            }
            _ => {}
        }
    }
    if matches!(action, KeyAction::Char('x'))
        && !startup_released_to_input
        && startup_recent_len.is_some()
        && !app.hints_dismissed
    {
        app.hints_dismissed = true;
        app.save_ui_state();
        return;
    }
    if matches!(action, KeyAction::Submit) {
        app.prune_composer_images(editor);
    }
    if matches!(action, KeyAction::Submit)
        && !app.popup.is_open()
        && app
            .wm
            .dispatch_meta_command(&editor.submission_text(), &mut app.app, control_tx)
    {
        let draft = editor.prepare_submission();
        app.acknowledge_composer(editor, draft, true, &[]);
        *interrupt_prompt = None;
        return;
    }
    if matches!(action, KeyAction::Submit)
        && !editor.buf().trim().is_empty()
        && app.startup_intro.is_none()
        && app.pending_submission.is_none()
        && app.flow_loading.is_none()
        && app.navigation_loading.is_none()
        && !app.popup.is_open()
        && let Some(card) = app.startup_card.take()
    {
        app.startup_focus = crate::app::StartupFocus::Input;
        app.startup_hovered_session = None;
        app.startup_container_rect = None;
        app.startup_projects_rect = None;
        app.startup_projects_hovered = false;
        app.startup_session_rects.clear();
        app.startup_last_click = None;
        app.startup_intro = Some(crate::app::StartupIntro {
            started_at: std::time::Instant::now(),
            version: card.version,
            recent: card.recent,
            directory: card.directory,
        });
    }
    if app.popup.is_open() {
        match &action {
            KeyAction::Escape => {
                app.popup.close();
                return;
            }
            KeyAction::HistoryUp => {
                app.popup.prev();
                return;
            }
            KeyAction::HistoryDown => {
                app.popup.next();
                return;
            }
            KeyAction::Tab | KeyAction::Submit => {
                if let Some(item) = app.popup.accept() {
                    editor.replace_with(&item.insert);
                    app.prune_composer_images(editor);
                }
                app.refresh_bound_popup(editor.buf(), control_tx);
                return;
            }
            _ => {
                app.popup.close();
            }
        }
    }
    if crate::approval_bar::owns_key(&action, app) {
        crate::approval_bar::handle_key(&action, app);
        return;
    }
    if (!app.pending_permissions.is_empty() || !app.pending_permission_groups.is_empty())
        && is_approval_key(&action)
    {
        handle_approval_key(&action, app, control_tx);
        return;
    }
    if app.yank_mode && handle_yank_key(&action, app) {
        return;
    }
    let mut edited = false;
    match action {
        KeyAction::ToggleQuote => {
            if app.pending_quote.is_some() {
                app.quote_expanded = !app.quote_expanded;
                app.quote_scroll = 0;
            }
            return;
        }
        KeyAction::PageUp
            if app.pending_quote.is_some() && app.quote_expanded && app.quote_rect.is_some() =>
        {
            app.quote_scroll = app.quote_scroll.saturating_sub(4);
            return;
        }
        KeyAction::PageDown
            if app.pending_quote.is_some() && app.quote_expanded && app.quote_rect.is_some() =>
        {
            let max_scroll = crate::render::quote_card_max_scroll(
                app.pending_quote.as_deref().unwrap_or_default(),
                app.quote_rect.expect("quote card is visible"),
            );
            app.quote_scroll = app.quote_scroll.saturating_add(4).min(max_scroll);
            return;
        }
        KeyAction::PasteImage => {
            app.paste_composer_image(editor);
            *interrupt_prompt = None;
        }
        KeyAction::RemoveAttachment => {
            if app.pending_quote.take().is_some() {
                app.quote_expanded = false;
                app.quote_scroll = 0;
                app.push_note("removed quoted selection", app::NoteLevel::Info);
                *interrupt_prompt = None;
                return;
            }
            app.sync_composer_images(editor);
            match editor.take_last_image() {
                Some(image) => {
                    if let Some(source) = image.source() {
                        app.remove_composer_images(editor, std::slice::from_ref(source));
                    }
                    app.prune_composer_images(editor);
                    let count = app.attach_count;
                    app.push_note(
                        format!("removed attachment {} ({} pending)", image.name, count),
                        app::NoteLevel::Info,
                    );
                }
                None => app.push_note("no pending image attachment", app::NoteLevel::Warn),
            }
            *interrupt_prompt = None;
        }
        KeyAction::CycleReasoning => {
            if input_has_focus(app) {
                app.reconcile_input_reasoning();
                app.cycle_input_reasoning_with(control_tx);
                app.reasoning_meter.show_feedback();
                app.mark_visual_dirty();
            }
            *interrupt_prompt = None;
        }
        KeyAction::Char(c) => {
            editor.insert_char(c);
            *interrupt_prompt = None;
            edited = true;
        }
        KeyAction::OpenCommandPalette => {
            app.wm.modals.palette.open_for(&app.app);
            *interrupt_prompt = None;
        }
        KeyAction::SearchHistory => {
            app.wm.modals.history_search.open_for(&app.app, control_tx);
            *interrupt_prompt = None;
        }
        KeyAction::Backspace => {
            editor.backspace();
            *interrupt_prompt = None;
            edited = true;
        }
        KeyAction::Delete => {
            editor.delete_forward();
            *interrupt_prompt = None;
            edited = true;
        }
        KeyAction::DeleteWordBackward => {
            editor.delete_word_backward();
            *interrupt_prompt = None;
            edited = true;
        }
        KeyAction::Newline => {
            editor.insert_newline();
            *interrupt_prompt = None;
            edited = true;
        }
        KeyAction::Submit => {
            if app.pending_submission.is_some() {
                return;
            }
            if app.question.as_ref().is_some_and(|question| {
                question.pending().is_some() || question.retention_pending() || question.retrying()
            }) {
                app.push_note(
                    "Question operation is pending; draft retained",
                    crate::app::NoteLevel::Info,
                );
                return;
            }
            if app.flow_loading.is_some() || app.navigation_loading.is_some() {
                app.push_note(
                    "Conversation is loading; draft retained",
                    crate::app::NoteLevel::Info,
                );
                return;
            }
            if app.items.is_archive() && control_tx.is_none_or(|tx| tx.binding().is_none()) {
                app.push_toast(
                    "Archived flow is read-only; select an executable flow to send input",
                    crate::app::NoteLevel::Info,
                    std::time::Duration::from_secs(6),
                    crate::app::ToastPosition::BottomRight,
                );
                return;
            }
            app.sync_composer_images(editor);
            if app.composer_attachment_command(editor) {
                *interrupt_prompt = None;
                return;
            }
            let prepared = editor.prepare_submission();
            if !prepared.is_empty() || app.pending_quote.is_some() {
                if app.reconcile_input_reasoning() {
                    app.save_ui_state();
                }
                let quote = app.pending_quote.clone();
                if control_tx.is_some() || submit_tx.is_some() {
                    let submission = match app.prepare_composer_submission(&prepared) {
                        Ok(submission) => submission,
                        Err(message) => {
                            app.push_note(message, app::NoteLevel::Info);
                            return;
                        }
                    };
                    let line = submission.text.clone();
                    let presentation = submission.presentation.clone();
                    let images = submission.images.clone();
                    let control_command = submission.control_command().is_some();
                    if !control_command && app.question.is_none() {
                        let uses_preferences = app.input_preferences.is_some();
                        if uses_preferences && app.wm.modals.model_picker.is_pending() {
                            app.push_note(
                                "Model is still saving; draft retained",
                                app::NoteLevel::Info,
                            );
                            return;
                        }
                        let model = app
                            .input_preferences
                            .as_ref()
                            .and_then(|prefs| prefs.model.clone());
                        if model.is_some() && app.input_model().is_none() {
                            app.wm.modals.model_picker.open_for(&app.app);
                            app.push_note(
                                "Selected Session model is unavailable; choose a model to continue",
                                app::NoteLevel::Warn,
                            );
                            return;
                        }
                        if app
                            .wm
                            .modals
                            .alias_manager
                            .require_execution_models_for(model)
                        {
                            *interrupt_prompt = None;
                            return;
                        }
                    }
                    let consumes_quote = presentation
                        .as_ref()
                        .is_some_and(|value| value.quote.is_some());
                    if let Some(reason) = app.items.remote.disconnected.as_deref() {
                        let host = match app.items.remote.address.as_ref() {
                            Some(crate::control::ViewAddress::Remote { host, .. }) => {
                                format!("Host {} is disconnected", host.alias)
                            }
                            _ => "Host is disconnected".to_owned(),
                        };
                        let message = format!("{host} ({reason}) — waiting to reconnect");
                        app.push_toast(
                            message,
                            crate::app::NoteLevel::Warn,
                            std::time::Duration::from_secs(5),
                            crate::app::ToastPosition::BottomRight,
                        );
                        *interrupt_prompt = None;
                        return;
                    }
                    if let Some(tx) = control_tx.filter(|tx| tx.binding().is_some()) {
                        match tx.send_tracked(TuiControl::Submit(submission)) {
                            Ok(Some(ticket)) => {
                                app.pending_submission = Some(crate::composer::PendingSubmission {
                                    ticket,
                                    draft: prepared,
                                    quote,
                                    consumes_quote,
                                    images,
                                });
                            }
                            _ => app.push_toast(
                                "Input was not sent; the connection is closed",
                                crate::app::NoteLevel::Error,
                                std::time::Duration::from_secs(6),
                                crate::app::ToastPosition::BottomRight,
                            ),
                        }
                        *interrupt_prompt = None;
                        return;
                    }
                    let failed = if let Some(tx) = control_tx {
                        tx.send(TuiControl::Submit(submission))
                            .err()
                            .and_then(|error| match *error.0 {
                                TuiControl::Submit(submission) => Some(submission),
                                _ => None,
                            })
                    } else {
                        submit_tx
                            .and_then(|tx| tx.send(submission).err())
                            .map(|error| error.0)
                    };
                    if failed.is_some() {
                        app.push_toast(
                            "Input was not sent; the connection is closed",
                            crate::app::NoteLevel::Error,
                            std::time::Duration::from_secs(6),
                            crate::app::ToastPosition::BottomRight,
                        );
                    } else {
                        app.acknowledge_composer(editor, prepared, true, &images);
                        if consumes_quote {
                            app.pending_quote = None;
                        }
                        if !control_command && !app.has_running_workflow() {
                            app.push_user_turn_with_presentation(line, presentation, &images);
                        }
                    }
                }
                app.sync_composer_images(editor);
            }
            *interrupt_prompt = None;
            edited = true;
        }
        KeyAction::HistoryUp => {
            let cw = app
                .input_rect
                .map(|r| r.width.saturating_sub(layout::INPUT_H_OVERHEAD) as usize)
                .unwrap_or(80);
            if !editor.move_line_up_visual(cw) {
                editor.history_up();
            }
            *interrupt_prompt = None;
            edited = true;
        }
        KeyAction::HistoryDown => {
            let cw = app
                .input_rect
                .map(|r| r.width.saturating_sub(layout::INPUT_H_OVERHEAD) as usize)
                .unwrap_or(80);
            if !editor.move_line_down_visual(cw) {
                editor.history_down();
            }
            *interrupt_prompt = None;
            edited = true;
        }
        KeyAction::CursorLeft => {
            editor.move_left();
            *interrupt_prompt = None;
        }
        KeyAction::CursorRight => {
            if let Some(suggestion) = app.accept_prompt_suggestion(editor) {
                editor.replace_with(&suggestion);
                *interrupt_prompt = None;
                edited = true;
            } else {
                editor.move_right();
                *interrupt_prompt = None;
            }
        }
        KeyAction::CursorHome => {
            editor.move_home();
            *interrupt_prompt = None;
        }
        KeyAction::CursorEnd => {
            editor.move_end();
            *interrupt_prompt = None;
        }
        KeyAction::Tab => {
            if app.question.is_none()
                && !app.wm.modals.input_console.is_pending()
                && !app.input_preferences_waiting()
                && app.trust.mode == atman_runtime::trust::TrustMode::Eager
            {
                let mut trust = app.trust.clone();
                trust.escalation = trust.escalation.next();
                let edit = atman_runtime::user_input::preferences::PreferenceEdit::Escalation(
                    trust.escalation,
                );
                if let Err(error) = app.edit_input_trust(edit, trust, control_tx) {
                    app.push_note(error, app::NoteLevel::Warn);
                }
            } else if editor.expand_paste_at_cursor() {
                edited = true;
            }
            *interrupt_prompt = None;
        }
        KeyAction::ToggleGoal => {
            if let Some(command) = app.goal_toggle_control()
                && let Some(tx) = control_tx
            {
                let _ = tx.send(command);
            }
        }
        KeyAction::NudgePrefill => {
            editor.prefill("!nudge ");
            *interrupt_prompt = None;
            edited = true;
        }
        KeyAction::CoursePrefill => {
            editor.prefill("!course-correct ");
            *interrupt_prompt = None;
            edited = true;
        }
        KeyAction::RedirectPrefill => {
            editor.prefill("!redirect ");
            *interrupt_prompt = None;
            edited = true;
        }
        KeyAction::HardStop => {
            if let Some(tx) = control_tx {
                let _ = tx.send(TuiControl::HardStop);
            }
            app.cancel_running_activities();
            *interrupt_prompt = None;
        }
        KeyAction::ScrollUp | KeyAction::PageUp => {
            if let Some(id) = app.wm.focused_id()
                && let Some(p) = app.wm.panels.iter_mut().find(|p| p.id == id)
            {
                p.scroll = p
                    .scroll
                    .saturating_sub(if matches!(action, KeyAction::PageUp) {
                        10
                    } else {
                        3
                    });
                return;
            }
            app.scroll_up(if matches!(action, KeyAction::PageUp) {
                10
            } else {
                1
            });
            app.read_earlier_at_top(control_tx);
            *interrupt_prompt = None;
        }
        KeyAction::ScrollDown | KeyAction::PageDown => {
            if let Some(id) = app.wm.focused_id()
                && let Some(p) = app.wm.panels.iter_mut().find(|p| p.id == id)
            {
                p.scroll = p
                    .scroll
                    .saturating_add(if matches!(action, KeyAction::PageDown) {
                        10
                    } else {
                        3
                    });
                return;
            }
            app.scroll_down(if matches!(action, KeyAction::PageDown) {
                10
            } else {
                1
            });
            *interrupt_prompt = None;
        }
        KeyAction::Home => {
            app.scroll_to_top();
            app.read_earlier_at_top(control_tx);
            *interrupt_prompt = None;
        }
        KeyAction::End => {
            app.animate_to_tail();
            *interrupt_prompt = None;
        }
        KeyAction::Escape => {
            if app.dismiss_prompt_suggestion(editor) {
                *interrupt_prompt = None;
                return;
            }
            if let Some(id) = app.wm.focused_id() {
                if app.wm.panels.iter().any(|p| p.id == id) {
                    app.wm.request_close(id, &mut app.app);
                    return;
                }
            }
            if app.streaming || app.has_running_workflow() {
                if let Some(tx) = control_tx {
                    let _ = tx.send(TuiControl::CancelFlow);
                }
                app.push_note("cancel requested", app::NoteLevel::Warn);
                app.cancel_running_activities();
            }
            *interrupt_prompt = None;
        }
        KeyAction::ToggleMouseCapture => {
            let now_on = app.toggle_mouse_capture();
            app.save_ui_state();
            if let Err(e) = crate::terminal_guard::set_mouse_capture(now_on) {
                app.push_note(
                    format!("mouse capture toggle failed: {e}"),
                    app::NoteLevel::Warn,
                );
            } else if !now_on && !app.select_mode_hinted {
                app.push_note(
                    "SELECT MODE — drag mouse to copy; press F3 to resume interaction",
                    app::NoteLevel::Info,
                );
                app.select_mode_hinted = true;
            }
            *interrupt_prompt = None;
        }
        KeyAction::ToggleLastTool => {
            app.toggle_last_tool_expansion();
            *interrupt_prompt = None;
        }
        KeyAction::ToggleLastWork => {
            app.toggle_latest_work_fold();
            *interrupt_prompt = None;
        }
        KeyAction::ToggleLastCard => {
            // Match the mouse path: a selection over the card would keep stale geometry.
            if app.toggle_last_card_disclosure() {
                app.selection = crate::selection::selection_clear();
                app.transcript_selection_pointer = None;
            }
            *interrupt_prompt = None;
        }
        KeyAction::HelpModal => {
            let canvas = app.last_transcript_rect.unwrap_or_default();
            app.wm.open(
                "cheatsheet",
                crate::wm::ContentKey::Cheatsheet,
                crate::wm::WindowContent::Cheatsheet,
                "Keybindings",
                canvas,
            );
            if let Some(p) = app
                .wm
                .panels
                .iter_mut()
                .find(|p| p.content_key == crate::wm::ContentKey::Cheatsheet)
            {
                p.content = Some(Box::new(
                    crate::window::cheatsheet_panel::CheatsheetPanelContent { scroll: 0 },
                ));
            }
            *interrupt_prompt = None;
        }
        KeyAction::Interrupt => {
            // Clear a draft first; a second empty-input interrupt retires the UI
            // even while the original owner's stop acknowledgement is pending.
            if !input_has_focus(app) {
                *interrupt_prompt = None;
            } else if !editor.buf().is_empty() {
                editor.clear();
                edited = true;
                *interrupt_prompt = None;
            } else if interrupt_prompt
                .is_some_and(|at| at.elapsed() < std::time::Duration::from_millis(1500))
            {
                app.should_quit = true;
            } else {
                *interrupt_prompt = Some(std::time::Instant::now());
                if app.streaming || app.has_running_workflow() {
                    if let Some(tx) = control_tx {
                        let _ = tx.send(TuiControl::HardStop);
                    }
                    app.push_note(
                        "stop requested; press Ctrl+C again to quit",
                        app::NoteLevel::Warn,
                    );
                    app.cancel_running_activities();
                } else {
                    app.push_note("press Ctrl+C again to quit", app::NoteLevel::Warn);
                }
            }
        }
        KeyAction::Quit => {
            app.should_quit = true;
        }
        KeyAction::Ignore => {
            *interrupt_prompt = None;
        }
        KeyAction::BackTab => {}
        KeyAction::Save => {}
        KeyAction::MoveItemUp | KeyAction::MoveItemDown => {}
        KeyAction::CyclePanelForward | KeyAction::CyclePanelBackward => {}
        KeyAction::OpenProjectHub | KeyAction::FilterRelations => {}
        KeyAction::OpenRelations => {
            app.wm
                .dispatch_meta_command(":links", &mut app.app, control_tx);
        }
        KeyAction::ToggleActivity => {
            app.wm
                .dispatch_meta_command(":activity", &mut app.app, control_tx);
        }
        KeyAction::FocusInlineWidget => {}
    }
    if edited {
        app.prune_composer_images(editor);
        app.refresh_bound_popup(editor.buf(), control_tx);
    }
}

pub(crate) fn input_has_focus(app: &UiState) -> bool {
    app.wm.focused_id().is_none()
        && !app.wm.any_modal_open()
        && app.modal_notification.is_none()
        && !app.submission_focus
        && app.focused_inline_control.is_none()
}

fn visible_inline_controls(app: &AppState) -> Vec<(usize, String)> {
    app.last_node_regions
        .iter()
        .filter(|r| {
            r.path_key
                .strip_prefix(crate::output::INLINE_WIDGET_REGION_PREFIX)
                .is_some_and(|rest| !rest.starts_with("p:"))
        })
        .map(|r| (r.panel_item_index, r.path_key.clone()))
        .collect()
}

fn focus_first_inline_widget(app: &mut AppState) -> bool {
    let controls = visible_inline_controls(app);
    // Prefer the first actionable control (quick button / field) of the newest (bottom-most)
    // visible InteractiveCard so pressing Alt+I lands directly on an interactive control rather
    // than the header `Form ↗` escape hatch, falling back to `OpenForm` only when no other
    // inline controls exist on that card.
    let Some(last_item) = controls.last().map(|(idx, _)| *idx) else {
        return false;
    };
    let open_form_key = crate::inline_widget::InlineControlAction::OpenForm.to_region_key();
    let target = controls
        .iter()
        .find(|(idx, key)| *idx == last_item && key != &open_form_key)
        .or_else(|| controls.iter().find(|(idx, _)| *idx == last_item))
        .cloned();
    app.set_focused_inline_control(target);
    app.focused_inline_control.is_some()
}

pub(crate) fn activate_inline_widget(
    ui: &mut UiState,
    item_index: usize,
    path_key: &str,
    control_tx: Option<&crate::ControlSender>,
) -> bool {
    let Some(action) = crate::inline_widget::InlineControlAction::parse(path_key) else {
        return false;
    };
    let Some(crate::app::OutputItem::InteractiveCard(spec)) = ui.app.items.get(item_index).cloned()
    else {
        return false;
    };
    use crate::inline_widget::InlineControlAction;
    match action {
        InlineControlAction::OpenForm => {
            if let Err(err) = ui
                .wm
                .modals
                .form_modal
                .open_preview_controls_for_card(&spec)
            {
                ui.app.push_note(err, crate::app::NoteLevel::Warn);
            } else {
                ui.wm.sync_modals();
            }
            true
        }
        InlineControlAction::SelectTab { ctrl_idx } => {
            ui.app.inline_widgets.select_tab(&spec, ctrl_idx);
            ui.app
                .touch_item(item_index, crate::flow_view::OutputMutation::Semantic);
            true
        }
        InlineControlAction::ToggleConfirm {
            ctrl_idx,
            field_idx,
        } => {
            if ui
                .app
                .inline_widgets
                .toggle_confirm(&spec, ctrl_idx, field_idx)
            {
                ui.app
                    .touch_item(item_index, crate::flow_view::OutputMutation::Semantic);
            }
            true
        }
        InlineControlAction::SelectSingle {
            ctrl_idx,
            field_idx,
            opt_idx,
        } => {
            if ui
                .app
                .inline_widgets
                .select_single(&spec, ctrl_idx, field_idx, opt_idx)
            {
                ui.app
                    .touch_item(item_index, crate::flow_view::OutputMutation::Semantic);
            }
            true
        }
        InlineControlAction::ToggleMulti {
            ctrl_idx,
            field_idx,
            opt_idx,
        } => {
            if ui
                .app
                .inline_widgets
                .toggle_multi(&spec, ctrl_idx, field_idx, opt_idx)
            {
                ui.app
                    .touch_item(item_index, crate::flow_view::OutputMutation::Semantic);
            }
            true
        }
        InlineControlAction::StepNumber {
            ctrl_idx,
            field_idx,
            delta_sign,
        } => {
            if ui
                .app
                .inline_widgets
                .step_number(&spec, ctrl_idx, field_idx, delta_sign)
            {
                ui.app
                    .touch_item(item_index, crate::flow_view::OutputMutation::Semantic);
            }
            true
        }
        InlineControlAction::SetNumber {
            ctrl_idx,
            field_idx,
            step_idx,
        } => {
            if ui
                .app
                .inline_widgets
                .set_number_step(&spec, ctrl_idx, field_idx, step_idx)
            {
                ui.app
                    .touch_item(item_index, crate::flow_view::OutputMutation::Semantic);
            }
            true
        }
        InlineControlAction::EditText {
            ctrl_idx,
            field_idx,
        } => {
            let current = spec
                .controls
                .get(ctrl_idx)
                .and_then(|c| c.fields.get(field_idx))
                .map(|field| {
                    ui.app
                        .inline_widgets
                        .field_value(&spec, ctrl_idx, field)
                        .as_str()
                        .unwrap_or("")
                        .to_owned()
                })
                .unwrap_or_default();
            if let Err(err) = ui
                .wm
                .modals
                .form_modal
                .open_inline_text_edit(&spec, ctrl_idx, field_idx, current)
            {
                ui.app.push_note(err, crate::app::NoteLevel::Warn);
            } else {
                ui.wm.sync_modals();
            }
            true
        }
        InlineControlAction::QuickSubmit { ctrl_idx }
        | InlineControlAction::SubmitForm { ctrl_idx } => {
            let is_quick = matches!(action, InlineControlAction::QuickSubmit { .. });
            let Some(ctrl) = spec.controls.get(ctrl_idx) else {
                return false;
            };
            let card_key = spec.card_key();
            if matches!(
                ui.app.inline_widgets.control_status(&card_key, ctrl_idx),
                Some(crate::inline_widget::InlineSubmitStatus::Sending { .. })
            ) {
                return true;
            }
            if is_quick && ui.app.inline_widgets.is_debounced(&card_key, ctrl_idx) {
                return true;
            }
            let payload = match ui.app.inline_widgets.build_payload(&spec, ctrl_idx) {
                Ok(payload) => payload,
                Err(error) => {
                    ui.app.inline_widgets.mark_failed(
                        card_key,
                        ctrl_idx,
                        ctrl.action.clone(),
                        error,
                    );
                    ui.app
                        .touch_item(item_index, crate::flow_view::OutputMutation::Semantic);
                    return true;
                }
            };
            let Some(tx) = control_tx else {
                ui.app.inline_widgets.mark_failed(
                    card_key,
                    ctrl_idx,
                    ctrl.action.clone(),
                    "Session submission channel is unavailable".into(),
                );
                ui.app
                    .touch_item(item_index, crate::flow_view::OutputMutation::Semantic);
                return true;
            };
            let interaction = crate::TuiPreviewInteraction {
                project_id: spec.project_id.clone(),
                topic_id: spec.topic_id.clone(),
                block_id: spec.block_id.clone(),
                title: spec.title.clone(),
                action: ctrl.action.clone(),
                delivery: ctrl.delivery,
                payload,
            };
            match tx.send_tracked(crate::TuiControl::PreviewInteract(Box::new(interaction))) {
                Ok(Some(ticket)) => {
                    ui.app.inline_widgets.mark_sending(
                        card_key,
                        ctrl_idx,
                        ctrl.action.clone(),
                        ticket,
                    );
                }
                Ok(None) => {
                    ui.app
                        .inline_widgets
                        .mark_sent(card_key, ctrl_idx, ctrl.action.clone());
                }
                Err(_) => {
                    ui.app.inline_widgets.mark_failed(
                        card_key,
                        ctrl_idx,
                        ctrl.action.clone(),
                        "Submission channel closed".into(),
                    );
                }
            }
            ui.app
                .touch_item(item_index, crate::flow_view::OutputMutation::Semantic);
            true
        }
    }
}

fn handle_inline_widget_key(
    action: &KeyAction,
    ui: &mut UiState,
    control_tx: Option<&crate::ControlSender>,
) {
    let controls = visible_inline_controls(&ui.app);
    if controls.is_empty() {
        ui.app.set_focused_inline_control(None);
        return;
    }
    let current = ui.app.focused_inline_control.clone();
    let pos = current
        .as_ref()
        .and_then(|cur| controls.iter().position(|entry| entry == cur))
        .unwrap_or(0);
    match action {
        KeyAction::Escape | KeyAction::FocusInlineWidget => {
            ui.app.set_focused_inline_control(None);
        }
        KeyAction::Tab | KeyAction::HistoryDown => {
            let next = (pos + 1) % controls.len();
            ui.app
                .set_focused_inline_control(Some(controls[next].clone()));
        }
        KeyAction::BackTab | KeyAction::HistoryUp => {
            let prev = (pos + controls.len() - 1) % controls.len();
            ui.app
                .set_focused_inline_control(Some(controls[prev].clone()));
        }
        KeyAction::Submit | KeyAction::Char(' ') => {
            let (item_index, path_key) = controls[pos].clone();
            activate_inline_widget(ui, item_index, &path_key, control_tx);
        }
        KeyAction::CursorLeft | KeyAction::Char('-') => {
            let (item_index, path_key) = controls[pos].clone();
            if let Some(crate::inline_widget::InlineControlAction::StepNumber {
                ctrl_idx,
                field_idx,
                ..
            }) = crate::inline_widget::InlineControlAction::parse(&path_key)
            {
                let dec_key = crate::inline_widget::InlineControlAction::StepNumber {
                    ctrl_idx,
                    field_idx,
                    delta_sign: -1,
                }
                .to_region_key();
                activate_inline_widget(ui, item_index, &dec_key, control_tx);
            } else {
                let prev = (pos + controls.len() - 1) % controls.len();
                ui.app
                    .set_focused_inline_control(Some(controls[prev].clone()));
            }
        }
        KeyAction::CursorRight | KeyAction::Char('+') | KeyAction::Char('=') => {
            let (item_index, path_key) = controls[pos].clone();
            if let Some(crate::inline_widget::InlineControlAction::StepNumber {
                ctrl_idx,
                field_idx,
                ..
            }) = crate::inline_widget::InlineControlAction::parse(&path_key)
            {
                let inc_key = crate::inline_widget::InlineControlAction::StepNumber {
                    ctrl_idx,
                    field_idx,
                    delta_sign: 1,
                }
                .to_region_key();
                activate_inline_widget(ui, item_index, &inc_key, control_tx);
            } else {
                let next = (pos + 1) % controls.len();
                ui.app
                    .set_focused_inline_control(Some(controls[next].clone()));
            }
        }
        _ => {}
    }
}

pub(crate) fn dispatch_submission_queue_action(
    app: &mut AppState,
    index: usize,
    action: crate::submission_queue::QueueAction,
    control_tx: Option<&crate::ControlSender>,
) {
    app.queue_action(index, action, control_tx);
}

fn handle_submission_queue_key(
    action: &KeyAction,
    app: &mut AppState,
    control_tx: Option<&crate::ControlSender>,
) {
    if app.queued_submission_edit.is_some() {
        match action {
            KeyAction::Submit | KeyAction::Save => app.save_queue_edit(control_tx),
            KeyAction::Escape => app.queued_submission_edit = None,
            KeyAction::Tab | KeyAction::BackTab => {
                app.submission_focus = false;
            }
            _ if !app.queue_saving() => {
                let width = app
                    .submission_queue_hitmap
                    .edit_area
                    .map_or(1, |(rect, _)| rect.width as usize);
                let editor = &mut app.queued_submission_edit.as_mut().unwrap().editor;
                match action {
                    KeyAction::HistoryUp => {
                        editor.move_line_up_visual(width);
                    }
                    KeyAction::HistoryDown => {
                        editor.move_line_down_visual(width);
                    }
                    _ => {
                        editor.handle_key(action);
                    }
                }
            }
            _ => {}
        }
        return;
    }

    match action {
        KeyAction::Tab | KeyAction::BackTab | KeyAction::Escape => {
            app.submission_focus = false;
        }
        KeyAction::Char('r' | 'R') => dispatch_submission_queue_action(
            app,
            app.selected_submission,
            crate::submission_queue::QueueAction::Recover,
            control_tx,
        ),
        KeyAction::HistoryUp => {
            app.select_submission(app.selected_submission.saturating_sub(1));
        }
        KeyAction::HistoryDown => {
            app.select_submission(app.selected_submission + 1);
        }
        KeyAction::MoveItemUp => dispatch_submission_queue_action(
            app,
            app.selected_submission,
            crate::submission_queue::QueueAction::MoveUp,
            control_tx,
        ),
        KeyAction::PageUp => app.queue_action(
            app.selected_submission,
            crate::submission_queue::QueueAction::PreviousPage,
            control_tx,
        ),
        KeyAction::PageDown => app.queue_action(
            app.selected_submission,
            crate::submission_queue::QueueAction::NextPage,
            control_tx,
        ),
        KeyAction::MoveItemDown => dispatch_submission_queue_action(
            app,
            app.selected_submission,
            crate::submission_queue::QueueAction::MoveDown,
            control_tx,
        ),
        KeyAction::Submit => dispatch_submission_queue_action(
            app,
            app.selected_submission,
            crate::submission_queue::QueueAction::Edit,
            control_tx,
        ),
        KeyAction::Char('e') => dispatch_submission_queue_action(
            app,
            app.selected_submission,
            crate::submission_queue::QueueAction::Edit,
            control_tx,
        ),
        KeyAction::Char('i') => dispatch_submission_queue_action(
            app,
            app.selected_submission,
            crate::submission_queue::QueueAction::Insert,
            control_tx,
        ),
        KeyAction::Delete | KeyAction::Backspace => dispatch_submission_queue_action(
            app,
            app.selected_submission,
            crate::submission_queue::QueueAction::Delete,
            control_tx,
        ),
        _ => {}
    }
}

pub(crate) fn request_startup_session(
    app: &mut AppState,
    control_tx: Option<&crate::ControlSender>,
    index: usize,
) {
    let target = app
        .startup_card
        .as_ref()
        .and_then(|card| card.recent.get(index))
        .map(|entry| entry.target.clone());
    match target {
        Some(crate::app::StartupSessionTarget::Legacy(sid)) => {
            request_session_switch(app, control_tx, sid);
        }
        Some(crate::app::StartupSessionTarget::Flow(flow)) => {
            app.open_flow_hub = Some(crate::flow_hub::Action::Focus(flow.into()));
        }
        None => {}
    }
}

// The outgoing tui exits fast; the incoming tui plays the fade+slide
// intro on top of the freshly rendered new session so content appears
// first, then the banner/sessions fade out and input docks bottom.
pub(crate) fn request_session_switch(
    app: &mut AppState,
    control_tx: Option<&crate::ControlSender>,
    sid: String,
) {
    if open_legacy_directory(app, control_tx, &sid) {
        return;
    }
    let intro = match app.startup_card.as_ref() {
        Some(crate::app::StartupCard {
            version,
            recent,
            directory,
        }) => crate::app::StartupIntro {
            started_at: std::time::Instant::now(),
            version: version.clone(),
            recent: recent.clone(),
            directory: *directory,
        },
        _ => {
            // No StartupCard (e.g. mid-session switch): still play the
            // fade transition so the user sees a smooth hand-off.
            crate::app::StartupIntro {
                started_at: std::time::Instant::now(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                recent: Vec::new(),
                directory: crate::app::StartupDirectory::Projects,
            }
        }
    };
    if let Some(tx) = control_tx {
        let _ = tx.send(TuiControl::SwitchSession {
            sid,
            intro: intro.clone(),
            project_root: None,
        });
    }
    app.startup_focus = crate::app::StartupFocus::Input;
    app.startup_hovered_session = None;
    app.startup_container_rect = None;
    app.startup_session_rects.clear();
    app.startup_last_click = None;
    app.should_quit = true;
}

pub(crate) fn request_project_session_switch(
    app: &mut AppState,
    control_tx: Option<&crate::ControlSender>,
    sid: String,
    project_root: std::path::PathBuf,
) {
    if open_legacy_directory(app, control_tx, &sid) {
        return;
    }
    let intro = crate::app::StartupIntro {
        started_at: std::time::Instant::now(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        recent: Vec::new(),
        directory: crate::app::StartupDirectory::Projects,
    };
    if let Some(tx) = control_tx {
        let _ = tx.send(TuiControl::SwitchSession {
            sid,
            intro,
            project_root: Some(project_root),
        });
    }
    app.startup_focus = crate::app::StartupFocus::Input;
    app.startup_hovered_session = None;
    app.startup_container_rect = None;
    app.startup_session_rects.clear();
    app.startup_last_click = None;
    app.should_quit = true;
}

fn open_legacy_directory(
    app: &mut AppState,
    control_tx: Option<&crate::ControlSender>,
    sid: &str,
) -> bool {
    if control_tx.and_then(|tx| tx.binding()).is_none() {
        return false;
    }
    match uuid::Uuid::parse_str(sid) {
        Ok(session) => {
            app.open_flow_hub = Some(crate::flow_hub::Action::OpenLegacySession {
                session,
                placement: crate::control::FlowPlacement::Main,
            })
        }
        Err(error) => app.push_note(
            format!("Invalid legacy session: {error}"),
            app::NoteLevel::Error,
        ),
    }
    true
}

#[cfg(test)]
mod tests {
    #[test]
    fn bound_legacy_navigation_does_not_exit_or_send_execution_commands() {
        use crate::control::{ViewAddress, ViewBinding};
        use atman_runtime::event_log::legacy::LegacyFlowKey;
        let id = uuid::Uuid::now_v7();
        let mut app = AppState::new("current".into(), None);
        app.pending_quote = Some("retained quote".into());
        let (host, mut incoming) = mpsc::unbounded_channel();
        let (sender, _replies) = crate::ControlSender::for_flow(
            ViewBinding {
                view_id: uuid::Uuid::now_v7(),
                revision: 1,
                flow: ViewAddress::Legacy {
                    session: id,
                    owner: LegacyFlowKey::Default,
                },
            },
            host,
        );
        request_session_switch(&mut app, Some(&sender), id.to_string());
        assert!(
            matches!(app.open_flow_hub.take(),Some(crate::flow_hub::Action::OpenLegacySession { session, placement: crate::control::FlowPlacement::Main }) if session==id)
        );
        request_session_switch(&mut app, Some(&sender), "invalid".into());
        assert!(app.open_flow_hub.is_none());
        assert!(!app.should_quit);
        assert_eq!(app.pending_quote.as_deref(), Some("retained quote"));
        assert!(incoming.try_recv().is_err());
    }

    use super::*;
    use crate::history_search_modal::extract_event_text;

    async fn configure_execution_models(state: &mut crate::UiState) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let config = atman_runtime::config_hub::ConfigHub::from_config_dir(dir.path());
        config
            .models()
            .replace_config_text(
                "[models.example]\nprovider = 'vendor'\nmodel = 'example'\ncontext_budget = 8192\n[alias.smart]\nmodel = 'example'\n[alias.cheap]\nmodel = 'smart'\n",
            )
            .unwrap();
        state.app.settings = config.into();
        state.app.settings.ready().await;
        state.wm.modals.bind_settings(state.app.settings.clone());
        dir
    }

    #[test]
    fn mcp_actions_share_selection_loading_and_modal_boundaries() {
        use atman_runtime::mcp::{McpServerState, McpServerStatus, TransportKind};
        let mut state = crate::UiState::new(AppState::default());
        state.context.mcp_servers = ["first", "second"]
            .into_iter()
            .map(|name| McpServerStatus {
                name: name.into(),
                transport: TransportKind::Stdio,
                state: McpServerState::Connected {
                    tool_count: 0,
                    tools: Vec::new(),
                },
            })
            .collect();
        state.wm.open(
            "mcp",
            crate::wm::ContentKey::Mcp,
            crate::wm::WindowContent::Mcp,
            "MCP",
            ratatui::layout::Rect::new(0, 0, 80, 30),
        );
        let (tx, mut rx) = crate::ControlSender::channel();
        assert!(handle_mcp_panel_key(
            &KeyAction::Submit,
            &mut state,
            Some(&tx)
        ));
        assert!(state.expanded_mcp_servers.contains("first"));
        assert!(handle_mcp_panel_key(&KeyAction::Tab, &mut state, Some(&tx)));
        assert!(
            matches!(rx.try_recv(), Ok(TuiControl::McpListResources { name }) if name == "first")
        );
        state.mcp_resources_cache.insert("first".into(), Vec::new());
        handle_mcp_panel_key(&KeyAction::HistoryDown, &mut state, Some(&tx));
        handle_mcp_panel_key(&KeyAction::Submit, &mut state, Some(&tx));
        assert!(
            matches!(rx.try_recv(), Ok(TuiControl::McpListResources { name }) if name == "second")
        );
        assert!(rx.try_recv().is_err());
        handle_mcp_panel_key(&KeyAction::Char('r'), &mut state, Some(&tx));
        assert_eq!(state.mcp_remove_armed.as_deref(), Some("second"));
        assert!(state.modal_notification.is_none());
        handle_mcp_panel_key(&KeyAction::Escape, &mut state, Some(&tx));
        assert!(state.mcp_remove_armed.is_none());
        state.wm.modals.model_picker.open = true;
        assert!(!handle_mcp_panel_key(
            &KeyAction::Submit,
            &mut state,
            Some(&tx)
        ));
        assert!(state.expanded_mcp_servers.contains("second"));
    }

    const PNG_BYTES: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d,
    ];

    fn startup_state() -> crate::UiState {
        let recent = (1..=3)
            .map(|index| crate::app::StartupSessionEntry {
                target: crate::app::StartupSessionTarget::Legacy(format!("session-{index}")),
                short_id: format!("session{index}"),
                goal: Some(format!("goal {index}")),
                project: Some("project".into()),
                activity: format!("1m ago  ·  {index} events"),
            })
            .collect();
        let mut state = crate::UiState::new(AppState::new("current".into(), None));
        state.app.startup_card = Some(crate::app::StartupCard {
            version: "1.0.0".into(),
            recent,
            directory: crate::app::StartupDirectory::Projects,
        });
        state.app.startup_session_rects = (0..3)
            .map(|index| ratatui::layout::Rect::new(10, 20 + index * 4, 40, 4))
            .collect();
        state
    }

    fn press_startup_key(
        state: &mut crate::UiState,
        editor: &mut InputEditor,
        action: KeyAction,
        control_tx: Option<&crate::ControlSender>,
    ) {
        let mut interrupt_prompt = None;
        handle_key(
            action,
            state,
            editor,
            &mut interrupt_prompt,
            None,
            control_tx,
        );
    }

    #[test]
    fn startup_input_keeps_digits_until_recent_is_focused() {
        let mut state = startup_state();
        let mut editor = InputEditor::default();
        let (tx, mut rx) = crate::ControlSender::channel();

        press_startup_key(&mut state, &mut editor, KeyAction::Char('2'), Some(&tx));

        assert_eq!(editor.buf(), "2");
        assert_eq!(state.app.startup_focus, crate::app::StartupFocus::Input);
        assert!(!state.app.should_quit);
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn startup_submission_preserves_existing_transcript_records() {
        let mut state = startup_state();
        let _config = configure_execution_models(&mut state).await;
        state.push_note("startup hook output", crate::app::NoteLevel::Info);
        let mut editor = InputEditor::default();
        editor.insert_str("hello");
        let (tx, mut rx) = crate::ControlSender::channel();

        press_startup_key(&mut state, &mut editor, KeyAction::Submit, Some(&tx));

        assert!(state.startup_card.is_none());
        assert!(state.startup_intro.is_some());
        assert!(
            matches!(state.items.first(), Some(crate::app::OutputItem::SystemNote { text, .. }) if text == "startup hook output")
        );
        assert!(matches!(rx.try_recv(), Ok(TuiControl::Submit(input)) if input.text == "hello"));
    }

    #[tokio::test]
    async fn loading_flow_keeps_send_control_dim_and_preserves_startup_card_on_submit() {
        use ratatui::{Terminal, backend::TestBackend, style::Modifier};

        let mut state = startup_state();
        let _config = configure_execution_models(&mut state).await;
        state.app.flow_loading = Some(crate::loading::ViewLoading {
            phase: crate::loading::ViewPhase::Reading,
            started_at: std::time::Instant::now(),
        });
        let mut editor = InputEditor::default();
        editor.insert_str("hold native");
        let (tx, mut rx) = crate::ControlSender::channel();

        let render_send_dim = |state: &mut UiState, editor: &InputEditor| -> bool {
            let mut terminal = Terminal::new(TestBackend::new(120, 36)).unwrap();
            terminal
                .draw(|frame| {
                    crate::render::render_frame(frame, state, editor);
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            let send = (0..36)
                .flat_map(|y| (0..120).map(move |x| (x, y)))
                .find(|&(x, y)| buffer[(x, y)].symbol() == "↑")
                .expect("painted send control");
            buffer[send].modifier.contains(Modifier::DIM)
        };

        assert!(
            render_send_dim(&mut state, &editor),
            "send control must stay DIM while flow_loading is active"
        );
        press_startup_key(&mut state, &mut editor, KeyAction::Submit, Some(&tx));
        assert!(state.startup_card.is_some());
        assert_eq!(editor.buf(), "hold native");
        assert!(rx.try_recv().is_err());

        state.app.flow_loading = None;
        assert!(
            !render_send_dim(&mut state, &editor),
            "send control must enable once flow_loading clears"
        );
        press_startup_key(&mut state, &mut editor, KeyAction::Submit, Some(&tx));
        assert!(state.startup_card.is_none());
        assert!(
            matches!(rx.try_recv(), Ok(TuiControl::Submit(input)) if input.text == "hold native")
        );
    }

    #[test]
    fn startup_ctrl_l_opens_maximized_project_hub() {
        let mut state = startup_state();
        state.app.last_full_rect = Some(ratatui::layout::Rect::new(0, 0, 120, 40));
        let mut editor = InputEditor::default();

        press_startup_key(&mut state, &mut editor, KeyAction::OpenProjectHub, None);

        let panel = state
            .wm
            .panels
            .iter()
            .find(|panel| panel.content_key == crate::wm::ContentKey::Projects)
            .expect("project hub panel");
        assert!(panel.maximized);
    }

    #[test]
    fn startup_recent_focus_selects_before_enter_switches() {
        let mut state = startup_state();
        let mut editor = InputEditor::default();
        let (tx, mut rx) = crate::ControlSender::channel();

        press_startup_key(&mut state, &mut editor, KeyAction::BackTab, Some(&tx));
        assert_eq!(state.app.startup_focus, crate::app::StartupFocus::Recent);

        press_startup_key(&mut state, &mut editor, KeyAction::Char('3'), Some(&tx));
        assert_eq!(state.app.startup_selected_session, 2);
        assert!(rx.try_recv().is_err());

        press_startup_key(&mut state, &mut editor, KeyAction::HistoryUp, Some(&tx));
        assert_eq!(state.app.startup_selected_session, 1);
        press_startup_key(&mut state, &mut editor, KeyAction::HistoryDown, Some(&tx));
        assert_eq!(state.app.startup_selected_session, 2);
        assert!(rx.try_recv().is_err());

        press_startup_key(&mut state, &mut editor, KeyAction::Submit, Some(&tx));
        assert!(state.app.should_quit);
        assert!(matches!(
            rx.try_recv(),
            Ok(TuiControl::SwitchSession { sid, .. }) if sid == "session-3"
        ));
    }

    #[test]
    fn startup_flow_navigation_preserves_the_current_view_and_draft() {
        let mut state = startup_state();
        let target = atman_runtime::flow_store::FlowRef {
            session_id: uuid::Uuid::now_v7().into(),
            instance_id: atman_runtime::flow_store::FlowInstanceId::now(),
        };
        state.startup_card.as_mut().unwrap().recent[0].target =
            crate::app::StartupSessionTarget::Flow(target.clone());
        let mut editor = InputEditor::default();
        editor.insert_str("keep draft");
        let (tx, mut rx) = crate::ControlSender::channel();
        press_startup_key(&mut state, &mut editor, KeyAction::BackTab, Some(&tx));
        press_startup_key(&mut state, &mut editor, KeyAction::Submit, Some(&tx));
        assert!(
            matches!(&state.open_flow_hub, Some(crate::flow_hub::Action::Focus(flow)) if flow.instance() == Some(&target))
        );
        assert!(!state.should_quit);
        assert!(state.startup_card.is_some());
        assert_eq!(editor.buf(), "keep draft");
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn startup_recent_focus_returns_to_input_without_losing_chars() {
        for exit in [KeyAction::Tab, KeyAction::Escape] {
            let mut state = startup_state();
            let mut editor = InputEditor::default();
            press_startup_key(&mut state, &mut editor, KeyAction::BackTab, None);
            press_startup_key(&mut state, &mut editor, exit, None);
            assert_eq!(state.app.startup_focus, crate::app::StartupFocus::Input);
        }

        let mut state = startup_state();
        let mut editor = InputEditor::default();
        press_startup_key(&mut state, &mut editor, KeyAction::BackTab, None);
        press_startup_key(&mut state, &mut editor, KeyAction::Char('q'), None);
        assert_eq!(state.app.startup_focus, crate::app::StartupFocus::Input);
        assert_eq!(editor.buf(), "q");
    }

    #[test]
    fn startup_recent_selection_is_limited_to_rendered_rows() {
        let mut state = startup_state();
        state.app.startup_session_rects.truncate(1);
        let mut editor = InputEditor::default();
        press_startup_key(&mut state, &mut editor, KeyAction::BackTab, None);
        press_startup_key(&mut state, &mut editor, KeyAction::Char('3'), None);
        press_startup_key(&mut state, &mut editor, KeyAction::HistoryDown, None);
        assert_eq!(state.app.startup_selected_session, 0);
    }

    #[test]
    fn enter_accepts_colon_and_slash_completions_without_submitting() {
        for (partial, completed, flows) in [
            (":he", ":help ", Vec::new()),
            (
                "/re",
                "/review ",
                vec![("review".into(), "review code".into())],
            ),
        ] {
            let app = AppState::new("session".into(), None).with_flow_names(flows);
            let mut state = crate::UiState::new(app);
            let mut editor = InputEditor::default();
            editor.replace_with(partial);
            state.app.refresh_popup(editor.buf());
            assert!(state.app.popup.is_open());
            let (tx, mut rx) = crate::ControlSender::channel();

            press_startup_key(&mut state, &mut editor, KeyAction::Submit, Some(&tx));

            assert_eq!(editor.buf(), completed);
            assert!(!state.app.popup.is_open());
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    fn panel_command_completes_before_opening_and_preserves_startup() {
        let mut state = startup_state();
        let mut editor = InputEditor::default();
        editor.replace_with(":pan");
        state.app.refresh_popup(editor.buf());
        let (tx, mut rx) = crate::ControlSender::channel();
        let count = state.items.len();

        press_startup_key(&mut state, &mut editor, KeyAction::Submit, Some(&tx));
        assert_eq!(editor.buf(), ":panel ");
        assert!(!state.wm.modals.palette.open);
        press_startup_key(&mut state, &mut editor, KeyAction::Submit, Some(&tx));
        assert!(state.wm.modals.palette.open);
        assert!(editor.buf().is_empty());
        assert!(state.startup_intro.is_none());
        assert!(state.startup_card.is_some());
        assert_eq!(state.items.len(), count);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn panel_commands_bypass_submission_and_preserve_pending_content() {
        for command in [
            ":panel",
            ":history",
            ":memory",
            ":sidebar on",
            ":sidebar off",
        ] {
            for (running, image_first, persistent) in [
                (false, false, false),
                (false, true, false),
                (true, false, false),
                (true, true, false),
                (false, false, true),
                (false, true, true),
                (true, false, true),
                (true, true, true),
            ] {
                let session = std::sync::Arc::new(if persistent {
                    atman_runtime::Session::open_instance_context(
                        atman_runtime::flow_store::FlowRef {
                            session_id: uuid::Uuid::now_v7().into(),
                            instance_id: atman_runtime::flow_store::FlowInstanceId::now(),
                        },
                    )
                } else {
                    atman_runtime::Session::open_ephemeral()
                });
                let image = session
                    .import_image_bytes(PNG_BYTES, Some("pending.png"))
                    .unwrap();
                let mut state = crate::UiState::new(AppState::new("session".into(), None));
                state.session = Some(session.clone());
                state.pending_quote = Some("pending quote".into());
                if running {
                    state.apply_stream_frame(atman_runtime::stream::StreamFrame::FlowStart {
                        run_id: "running".into(),
                        flow_name: "agent".into(),
                        parent_run_id: None,
                        parent_node_id: None,
                    });
                }
                let count = state.items.len();
                let mut editor = InputEditor::default();
                if image_first {
                    state.attach_composer_image(&mut editor, image);
                    editor.insert_str(command);
                } else {
                    editor.insert_str(command);
                    state.attach_composer_image(&mut editor, image);
                }
                assert!(editor.buf().contains("[image 1]"));
                let (control_tx, mut control_rx) = crate::ControlSender::channel();
                let (submit_tx, mut submit_rx) = mpsc::unbounded_channel();
                let mut interrupt = Some(std::time::Instant::now());
                handle_key(
                    KeyAction::Submit,
                    &mut state,
                    &mut editor,
                    &mut interrupt,
                    Some(&submit_tx),
                    Some(&control_tx),
                );
                match command {
                    ":panel" => assert!(state.wm.modals.palette.open),
                    ":history" => assert!(state.wm.modals.history_search.open),
                    ":memory" => {
                        assert!(state.wm.panels.iter().any(|panel| {
                            panel.content_key == crate::wm::ContentKey::Knowledge
                                && panel.content.is_some()
                        }));
                        assert!(matches!(
                            control_rx.try_recv(),
                            Ok(TuiControl::ListKnowledge { .. })
                        ));
                    }
                    ":sidebar on" => assert!(!state.sidebar_collapsed),
                    ":sidebar off" => assert!(state.sidebar_collapsed),
                    _ => unreachable!(),
                }
                assert!(control_rx.try_recv().is_err());
                assert!(submit_rx.try_recv().is_err());
                assert!(interrupt.is_none());
                assert_eq!(state.items.len(), count);
                assert_eq!(state.has_running_workflow(), running);
                assert_eq!(state.pending_quote.as_deref(), Some("pending quote"));
                assert_eq!(session.pending_image_count(), usize::from(!persistent));
                assert_eq!(editor.pending_images().len(), 1);
                assert!(!session.flow_cancel_token().is_cancelled());
                assert!(!editor.buf().contains(command));
                assert!(editor.buf().contains("[image 1]"));
            }
        }
    }

    #[test]
    fn empty_input_exits_on_second_interrupt() {
        let mut state = crate::UiState::new(AppState::new("session".into(), None));
        let mut editor = InputEditor::default();
        let mut interrupt_prompt = None;

        handle_key(
            KeyAction::Interrupt,
            &mut state,
            &mut editor,
            &mut interrupt_prompt,
            None,
            None,
        );
        assert!(interrupt_prompt.is_some());
        assert!(!state.app.should_quit);

        handle_key(
            KeyAction::Interrupt,
            &mut state,
            &mut editor,
            &mut interrupt_prompt,
            None,
            None,
        );
        assert!(state.app.should_quit);
    }

    #[tokio::test]
    async fn second_interrupt_exits_with_the_same_active_native_snapshot() {
        use atman_runtime::{
            flow_runtime::FlowWorker,
            flow_store::{
                EntrySnapshot, FlowDescriptor, FlowInstanceId, FlowRef, FlowTransition,
                RuntimeStore, SessionDescriptor,
            },
            source_program::RevisionBundle,
        };
        let directory = tempfile::tempdir().unwrap();
        let root = RuntimeStore::open(directory.path()).unwrap();
        let session_id = uuid::Uuid::now_v7();
        let mut session = root
            .create_session(SessionDescriptor {
                id: session_id,
                project: None,
                configuration: Default::default(),
                title: "Interrupt".into(),
            })
            .unwrap();
        let mut flow = session
            .create_flow(FlowDescriptor {
                address: FlowRef {
                    session_id: session_id.into(),
                    instance_id: FlowInstanceId::now(),
                },
                creation_request: uuid::Uuid::now_v7(),
                created_by: None,
                content: EntrySnapshot {
                    name: "main".into(),
                    path: "main.at".into(),
                    bundle: RevisionBundle {
                        entry: "main.at".into(),
                        sources: [("main.at".into(), "flow main() {}".into())].into(),
                        edges: Default::default(),
                    },
                }
                .into(),
            })
            .unwrap();
        flow.transition(flow.state().revision(), FlowTransition::Activated)
            .unwrap();
        flow.transition(
            flow.state().revision(),
            FlowTransition::TurnStarted {
                turn: atman_rt::TurnId::now(),
                run: atman_rt::RunId::now(),
            },
        )
        .unwrap();
        let worker = FlowWorker::start(flow).await.unwrap();
        let mut reader = worker
            .subscribe_view(std::num::NonZeroUsize::new(8).unwrap())
            .await
            .unwrap();
        let mut state = crate::UiState::new(AppState::new(session_id.to_string(), None));
        state
            .app
            .sync_flow_view(reader.refresh().await.unwrap())
            .unwrap();
        let cursor = state.items.cursor().cloned();
        assert!(state.items.flow().is_some());
        assert!(state.has_running_workflow());
        let mut editor = InputEditor::default();
        let mut interrupt_prompt = None;
        let (control_tx, mut control_rx) = crate::ControlSender::channel();

        handle_key(
            KeyAction::Interrupt,
            &mut state,
            &mut editor,
            &mut interrupt_prompt,
            None,
            Some(&control_tx),
        );
        assert!(matches!(control_rx.try_recv(), Ok(TuiControl::HardStop)));
        assert!(interrupt_prompt.is_some());
        assert!(!state.should_quit);
        // The owner's original Active snapshot stays installed until its real reply.
        assert!(state.has_running_workflow());
        assert_eq!(state.items.cursor().cloned(), cursor);

        handle_key(
            KeyAction::Interrupt,
            &mut state,
            &mut editor,
            &mut interrupt_prompt,
            None,
            Some(&control_tx),
        );
        assert!(state.should_quit);
        assert!(control_rx.try_recv().is_err());
        assert!(state.has_running_workflow());
        assert_eq!(state.items.cursor().cloned(), cursor);
        worker.shutdown().await.unwrap();
    }

    #[test]
    fn editing_and_clearing_a_draft_disarm_the_interrupt_exit_window() {
        let mut state = crate::UiState::new(AppState::new("session".into(), None));
        let mut editor = InputEditor::default();
        let mut interrupt_prompt = Some(std::time::Instant::now());
        for action in [KeyAction::Char('x'), KeyAction::Interrupt] {
            handle_key(
                action,
                &mut state,
                &mut editor,
                &mut interrupt_prompt,
                None,
                None,
            );
            assert!(interrupt_prompt.is_none());
            assert!(!state.should_quit);
        }
        assert!(editor.buf().is_empty());
        handle_key(
            KeyAction::Interrupt,
            &mut state,
            &mut editor,
            &mut interrupt_prompt,
            None,
            None,
        );
        assert!(interrupt_prompt.is_some());
        assert!(!state.should_quit);
    }

    #[test]
    fn interrupt_is_inert_while_floating_panel_has_focus() {
        let mut state = crate::UiState::new(AppState::new("session".into(), None));
        state.wm.open(
            "cheatsheet",
            crate::wm::ContentKey::Cheatsheet,
            crate::wm::WindowContent::Cheatsheet,
            "Keybindings",
            ratatui::layout::Rect::new(0, 0, 80, 24),
        );
        let mut editor = InputEditor::default();
        let mut interrupt_prompt = Some(std::time::Instant::now());

        handle_key(
            KeyAction::Interrupt,
            &mut state,
            &mut editor,
            &mut interrupt_prompt,
            None,
            None,
        );

        assert!(interrupt_prompt.is_none());
        assert!(!state.app.should_quit);
    }

    #[test]
    fn reasoning_cycle_is_inert_while_floating_panel_has_focus() {
        let mut state = crate::UiState::new(AppState::new("session".into(), None));
        state.app.input_reasoning = Some(atman_runtime::provider::ReasoningSelection::Auto {
            execution_mode: None,
        });
        state.wm.open(
            "cheatsheet",
            crate::wm::ContentKey::Cheatsheet,
            crate::wm::WindowContent::Cheatsheet,
            "Keybindings",
            ratatui::layout::Rect::new(0, 0, 80, 24),
        );
        let mut editor = InputEditor::default();
        let mut interrupt_prompt = None;

        handle_key(
            KeyAction::CycleReasoning,
            &mut state,
            &mut editor,
            &mut interrupt_prompt,
            None,
            None,
        );

        assert_eq!(
            state.app.input_reasoning,
            Some(atman_runtime::provider::ReasoningSelection::Auto {
                execution_mode: None,
            })
        );
    }

    #[test]
    fn modal_state_is_not_input_focus() {
        let mut state = crate::UiState::new(AppState::new("session".into(), None));
        state.wm.modals.theme_picker_open = true;
        assert!(!input_has_focus(&state));
    }

    #[test]
    fn pending_model_switch_blocks_submission_routing() {
        let mut state = crate::UiState::new(AppState::new("session".into(), None));
        state.wm.modals.model_picker.open = true;
        state
            .wm
            .modals
            .model_picker
            .begin_switch("provider:model".into())
            .unwrap();
        let mut editor = InputEditor::default();
        editor.insert_str("do not submit yet");
        let (submit_tx, mut submit_rx) = mpsc::unbounded_channel();
        let (control_tx, _control_rx) = crate::ControlSender::channel();
        let mut interrupt_prompt = None;

        let (escape_consumed, commands) =
            state
                .wm
                .dispatch_key(&KeyAction::Escape, &mut state.app, Some(&control_tx));
        state
            .wm
            .apply_commands(&mut state.app, commands, Some(&control_tx));
        assert!(escape_consumed);
        assert!(state.wm.modals.model_picker.open);

        let (consumed, commands) =
            state
                .wm
                .dispatch_key(&KeyAction::Submit, &mut state.app, Some(&control_tx));
        state
            .wm
            .apply_commands(&mut state.app, commands, Some(&control_tx));
        if !consumed {
            handle_key(
                KeyAction::Submit,
                &mut state,
                &mut editor,
                &mut interrupt_prompt,
                Some(&submit_tx),
                Some(&control_tx),
            );
        }

        assert!(consumed);
        assert!(submit_rx.try_recv().is_err());
        assert_eq!(editor.buf(), "do not submit yet");
        assert!(state.wm.modals.model_picker.open);
        assert!(state.wm.modals.model_picker.is_pending());
    }

    #[tokio::test]
    async fn submission_uses_control_channel_when_available() {
        let mut state = crate::UiState::new(AppState::new("session".into(), None));
        let _config = configure_execution_models(&mut state).await;
        let mut editor = InputEditor::default();
        editor.insert_str("run after mode update");
        let (submit_tx, mut submit_rx) = mpsc::unbounded_channel();
        let (control_tx, mut control_rx) = crate::ControlSender::channel();
        let mut interrupt_prompt = None;

        handle_key(
            KeyAction::Submit,
            &mut state,
            &mut editor,
            &mut interrupt_prompt,
            Some(&submit_tx),
            Some(&control_tx),
        );

        assert!(submit_rx.try_recv().is_err());
        let TuiControl::Submit(submission) = control_rx.try_recv().unwrap() else {
            panic!("submission must share the ordered control channel");
        };
        assert_eq!(submission.text, "run after mode update");
    }

    #[tokio::test]
    async fn missing_execution_models_keep_the_composer_until_configuration_and_resubmission() {
        use crate::control::{ViewAddress, ViewBinding};
        for bound in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let config = atman_runtime::config_hub::ConfigHub::from_config_dir(dir.path());
            std::fs::write(dir.path().join("config.toml"),
                "[providers.vendor]\ntype = 'openai'\napi_key = 'test-key'\n[models.example]\nprovider = 'vendor'\nmodel = 'example'\ncontext_budget = 8192\n[alias.cheap]\nmodel = 'smart'\n"
            ).unwrap();
            config.reload().unwrap();
            let mut app = AppState::new("session".into(), None);
            app.settings = config.clone().into();
            app.settings.ready().await;
            app.pending_quote = Some("retained quote".into());
            let mut state = crate::UiState::new(app);
            let mut editor = InputEditor::default();
            editor.insert_str("inspect this");
            let image = atman_runtime::message::ImageSource {
                media_type: "image/png".into(),
                data: atman_runtime::message::ImageData::Base64 {
                    data: "aW1hZ2U=".into(),
                },
                detail: Default::default(),
            };
            state.attach_composer_image(&mut editor, image.clone());
            let before = editor.buf().to_owned();
            let (legacy, mut messages) = crate::ControlSender::channel();
            let (host, mut requests) = mpsc::unbounded_channel();
            let (native, _replies) = crate::ControlSender::for_flow(
                ViewBinding {
                    view_id: uuid::Uuid::now_v7(),
                    revision: 1,
                    flow: ViewAddress::Instance(atman_runtime::flow_store::FlowRef {
                        session_id: uuid::Uuid::now_v7().into(),
                        instance_id: atman_runtime::flow_store::FlowInstanceId::now(),
                    }),
                },
                host,
            );
            let sender = if bound { &native } else { &legacy };
            let mut interrupt_prompt = None;
            handle_key(
                KeyAction::Submit,
                &mut state,
                &mut editor,
                &mut interrupt_prompt,
                None,
                Some(sender),
            );
            assert!(state.wm.modals.alias_manager.open);
            assert!(messages.try_recv().is_err() && requests.try_recv().is_err());
            assert!(state.pending_submission.is_none());
            assert_eq!(editor.buf(), before);
            assert_eq!(editor.pending_images()[0].source(), Some(&image));
            assert_eq!(state.pending_quote.as_deref(), Some("retained quote"));

            state.wm.modals.alias_manager.close();
            let marker = editor.pending_images()[0].marker.clone();
            editor.replace_with(&format!(":status {marker}"));
            handle_key(
                KeyAction::Submit,
                &mut state,
                &mut editor,
                &mut interrupt_prompt,
                None,
                Some(sender),
            );
            let (ticket, command) = if bound {
                let request = requests.try_recv().unwrap();
                (Some(request.ticket), request.command)
            } else {
                (None, messages.try_recv().unwrap())
            };
            let TuiControl::Submit(command) = command else {
                panic!("control command expected")
            };
            assert_eq!(command.control_command(), Some(":status"));
            assert!(command.images.is_empty());
            state
                .app
                .submission_result(&mut editor, ticket.as_ref(), Ok(()));

            editor.replace_with(&before);
            config.bind_default_model("example").unwrap();
            state.app.settings.invalidate();
            state.app.settings.ready().await;
            state.wm.modals.bind_settings(state.app.settings.clone());
            handle_key(
                KeyAction::Submit,
                &mut state,
                &mut editor,
                &mut interrupt_prompt,
                None,
                Some(sender),
            );
            assert!(!state.wm.modals.alias_manager.open);
            let (ticket, command) = if bound {
                let request = requests.try_recv().unwrap();
                (Some(request.ticket), request.command)
            } else {
                (None, messages.try_recv().unwrap())
            };
            let TuiControl::Submit(input) = command else {
                panic!("submission expected")
            };
            assert!(input.text.contains("inspect this"));
            assert!(input.text.contains("retained quote"));
            assert_eq!(input.images, vec![image]);
            state
                .app
                .submission_result(&mut editor, ticket.as_ref(), Ok(()));
            assert!(editor.buf().is_empty());
            assert!(state.pending_quote.is_none());
            assert!(messages.try_recv().is_err() && requests.try_recv().is_err());
        }
    }

    #[test]
    fn exit_commands_are_local_and_preserve_unsubmitted_context() {
        for command in [":exit", ":quit", ":q", "  :exit  "] {
            for native in [false, true] {
                let mut state = crate::UiState::new(AppState::new("session".into(), None));
                let mut editor = InputEditor::default();
                editor.insert_str(command);
                state.app.pending_quote = Some("keep quote".into());
                let (legacy, mut legacy_rx) = crate::ControlSender::channel();
                let (host, mut incoming) = mpsc::unbounded_channel();
                let (bound, _replies) = crate::ControlSender::for_flow(
                    crate::control::ViewBinding {
                        view_id: uuid::Uuid::now_v7(),
                        revision: 1,
                        flow: atman_runtime::flow_store::FlowRef {
                            session_id: uuid::Uuid::now_v7().into(),
                            instance_id: atman_runtime::flow_store::FlowInstanceId::now(),
                        }
                        .into(),
                    },
                    host,
                );
                handle_key(
                    KeyAction::Submit,
                    &mut state,
                    &mut editor,
                    &mut None,
                    None,
                    Some(if native { &bound } else { &legacy }),
                );
                assert!(state.app.should_quit);
                assert!(editor.buf().is_empty());
                assert_eq!(state.app.pending_quote.as_deref(), Some("keep quote"));
                assert!(state.app.pending_submission.is_none());
                assert!(legacy_rx.try_recv().is_err());
                assert!(incoming.try_recv().is_err());
            }
        }
    }

    #[tokio::test]
    async fn control_commands_preserve_unsubmitted_context_in_both_transports() {
        use crate::control::ViewBinding;
        use atman_runtime::flow_store::{FlowInstanceId, FlowRef};

        for (native, prompt, control) in [
            (false, ":status", ":status"),
            (true, ":status", ":status"),
            (false, "!stop", ":cancel"),
            (true, "!STOP", ":cancel"),
        ] {
            let mut state = crate::UiState::new(AppState::new("session".into(), None));
            let _config = configure_execution_models(&mut state).await;
            let mut editor = InputEditor::default();
            let image = atman_runtime::Session::open_ephemeral()
                .import_image_bytes(b"\x89PNG\r\n\x1a\n", None)
                .unwrap();
            let quote: std::sync::Arc<str> = "quoted @/not-a-file.png".into();
            state.app.pending_quote = Some(quote.clone());
            editor.insert_str(&format!("  {prompt}"));
            state.app.attach_composer_image(&mut editor, image.clone());
            let (legacy, mut legacy_rx) = crate::ControlSender::channel();
            let (host, mut incoming) = mpsc::unbounded_channel();
            let (bound, _replies) = crate::ControlSender::for_flow(
                ViewBinding {
                    view_id: uuid::Uuid::now_v7(),
                    revision: 1,
                    flow: FlowRef {
                        session_id: uuid::Uuid::now_v7().into(),
                        instance_id: FlowInstanceId::now(),
                    }
                    .into(),
                },
                host,
            );
            let sender = if native { &bound } else { &legacy };
            let mut interrupt = None;
            handle_key(
                KeyAction::Submit,
                &mut state,
                &mut editor,
                &mut interrupt,
                None,
                Some(sender),
            );
            let (command, ticket) = if native {
                let request = incoming.try_recv().unwrap();
                (request.command, Some(request.ticket))
            } else {
                (legacy_rx.try_recv().unwrap(), None)
            };
            let TuiControl::Submit(submission) = command else {
                panic!("missing submission")
            };
            assert_eq!(submission.text, control);
            assert!(submission.images.is_empty());
            assert!(submission.presentation.is_none());
            assert!(submission.reasoning.is_none());
            if native {
                assert!(editor.buf().contains(prompt));
                state
                    .app
                    .submission_result(&mut editor, ticket.as_ref(), Ok(()));
            }
            assert!(!editor.buf().contains(prompt));
            assert!(std::sync::Arc::ptr_eq(
                state.app.pending_quote.as_ref().unwrap(),
                &quote
            ));
            assert_eq!(editor.pending_images()[0].source(), Some(&image));
            assert!(
                !state
                    .app
                    .items
                    .iter()
                    .any(|item| matches!(item, crate::app::OutputItem::UserTurn { .. }))
            );

            editor.insert_str("/agent inspect");
            let submission = state
                .app
                .prepare_composer_submission(&editor.prepare_submission())
                .unwrap();
            assert!(submission.control_command().is_none());
            assert_eq!(submission.images, [image]);
            assert_eq!(
                submission.presentation.unwrap().quote.unwrap().text,
                quote.as_ref()
            );
        }
    }

    #[tokio::test]
    async fn submission_restores_pending_quote_as_markdown() {
        let mut state = crate::UiState::new(AppState::new("session".into(), None));
        let _config = configure_execution_models(&mut state).await;
        state.app.pending_quote = Some("quoted line".into());
        let mut editor = InputEditor::default();
        editor.insert_str("follow up");
        let (control_tx, mut control_rx) = crate::ControlSender::channel();
        let mut interrupt_prompt = None;

        handle_key(
            KeyAction::Submit,
            &mut state,
            &mut editor,
            &mut interrupt_prompt,
            None,
            Some(&control_tx),
        );

        let TuiControl::Submit(submission) = control_rx.try_recv().unwrap() else {
            panic!("quote submission must be sent");
        };
        assert_eq!(submission.text, "> quoted line\n\nfollow up");
        assert!(state.app.pending_quote.is_none());
    }

    #[tokio::test]
    async fn quote_only_submission_is_not_dropped() {
        let mut state = crate::UiState::new(AppState::new("session".into(), None));
        let _config = configure_execution_models(&mut state).await;
        state.app.pending_quote = Some("quoted line".into());
        let mut editor = InputEditor::default();
        let (control_tx, mut control_rx) = crate::ControlSender::channel();
        let mut interrupt_prompt = None;

        handle_key(
            KeyAction::Submit,
            &mut state,
            &mut editor,
            &mut interrupt_prompt,
            None,
            Some(&control_tx),
        );

        let TuiControl::Submit(submission) = control_rx.try_recv().unwrap() else {
            panic!("quote-only submission must be sent");
        };
        assert_eq!(submission.text, "> quoted line\n\n");
    }

    #[tokio::test]
    async fn trust_update_precedes_the_following_submission() {
        let mut state = crate::UiState::new(AppState::new("session".into(), None));
        let _config = configure_execution_models(&mut state).await;
        let (submit_tx, mut submit_rx) = mpsc::unbounded_channel();
        let (control_tx, mut control_rx) = crate::ControlSender::channel();
        state.wm.modals.open_trust_mode_picker(&mut state.app);
        state.app.picker_selected = atman_runtime::trust::TrustMode::all()
            .iter()
            .position(|mode| *mode == atman_runtime::trust::TrustMode::Reckless)
            .unwrap();

        let (consumed, commands) =
            state
                .wm
                .dispatch_key(&KeyAction::Submit, &mut state.app, Some(&control_tx));
        state
            .wm
            .apply_commands(&mut state.app, commands, Some(&control_tx));
        assert!(consumed);

        let mut editor = InputEditor::default();
        editor.insert_str("start the new flow");
        let mut interrupt_prompt = None;
        handle_key(
            KeyAction::Submit,
            &mut state,
            &mut editor,
            &mut interrupt_prompt,
            Some(&submit_tx),
            Some(&control_tx),
        );

        let TuiControl::UpdateTrust(trust) = control_rx.try_recv().unwrap() else {
            panic!("trust update must be queued first");
        };
        assert_eq!(trust.mode, atman_runtime::trust::TrustMode::Reckless);
        let TuiControl::Submit(submission) = control_rx.try_recv().unwrap() else {
            panic!("submission must follow the trust update");
        };
        assert_eq!(submission.text, "start the new flow");
        assert!(submit_rx.try_recv().is_err());
    }

    fn pending_permission(revision: u64) -> crate::app::PendingPermission {
        type FlowRunId = atman_rt::RunId<atman_runtime::event::AtmanUuid>;
        use atman_runtime::permission::PermissionRequestId;
        use atman_runtime::permission_audit::{
            PermissionAuditTarget, PermissionPolicyReference, PermissionProvenanceSummary,
            PermissionRequestAudit,
        };

        let request_id = PermissionRequestId::now();
        let run_id = FlowRunId::now();
        crate::app::PendingPermission {
            one_time_only: false,
            session_flow_grant: false,
            preview: None,
            request_id: request_id.clone(),
            revision,
            payload: PermissionRequestAudit {
                request_id: Some(request_id),
                revision,
                session_id: "session".into(),
                requesting_run_id: run_id.clone(),
                parent_run_id: None,
                root_run_id: run_id,
                tool_use_id: format!("tool-{revision}"),
                tool: "fs.read".into(),
                call_intent: None,
                tier: atman_runtime::tool::Tier::Two,
                execution_boundary: Default::default(),
                provenance: PermissionProvenanceSummary::default(),
                target: PermissionAuditTarget::User,
                group_ids: Vec::new(),
                policy: PermissionPolicyReference {
                    snapshot_id: "snapshot".into(),
                    rule_id: "rule".into(),
                },
                escalation_path: Vec::new(),
                decision_id: None,
                user_approval: None,
                actor: None,
                scope: None,
                reason: None,
                at: chrono::Utc::now(),
            },
        }
    }

    #[test]
    fn pending_approval_intercepts_escape_before_focused_flow_panel() {
        let mut state = crate::UiState::new(AppState::new("session".into(), None));
        let pending = pending_permission(1);
        state
            .app
            .pending_permissions
            .insert(pending.request_id.clone(), pending);
        state.wm.open(
            "child",
            crate::wm::ContentKey::Task("child".into()),
            crate::wm::WindowContent::Task {
                handle: "child".into(),
                kind: atman_runtime::TaskKind::Flow,
            },
            "child",
            ratatui::layout::Rect::new(0, 0, 80, 24),
        );

        let (consumed, commands) = state
            .wm
            .dispatch_key(&KeyAction::Escape, &mut state.app, None);

        assert!(!consumed, "approval handling must receive Escape first");
        assert!(commands.is_empty());
        assert_eq!(state.wm.panels.len(), 1, "the flow panel must stay open");
    }

    #[tokio::test]
    async fn submit_captures_the_current_composer_snapshot() {
        let session = std::sync::Arc::new(atman_runtime::Session::open_ephemeral());
        session
            .queue_image_bytes(PNG_BYTES, Some("first.png"))
            .unwrap();
        let mut state = crate::UiState::new(AppState::new("session".into(), None));
        let _config = configure_execution_models(&mut state).await;
        state.app.session = Some(session.clone());
        state.app.attach_count = 1;
        state.app.input_reasoning = Some(atman_runtime::provider::ReasoningSelection::Disabled);
        let mut editor = InputEditor::default();
        editor.insert_str("/agent inspect");
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut interrupt_prompt = None;

        handle_key(
            KeyAction::Submit,
            &mut state,
            &mut editor,
            &mut interrupt_prompt,
            Some(&tx),
            None,
        );
        session
            .queue_image_bytes(&[PNG_BYTES, &[0x01]].concat(), Some("second.png"))
            .unwrap();

        let submission = rx.try_recv().unwrap();
        assert_eq!(submission.text, "/agent inspect");
        assert_eq!(submission.images.len(), 1);
        assert_eq!(
            submission.reasoning,
            Some(atman_runtime::provider::ReasoningSelection::Disabled)
        );
        assert_eq!(
            state.app.input_reasoning,
            Some(atman_runtime::provider::ReasoningSelection::Disabled)
        );
        assert_eq!(session.pending_image_count(), 1);
    }

    #[tokio::test]
    async fn model_default_submission_captures_effective_reasoning() {
        use atman_runtime::model_registry::{
            AliasEntry, ModelEntry, ModelRegistry, ProviderConfig, ProviderEntry,
        };
        use atman_runtime::provider::{ReasoningEffort, ReasoningSelection};
        use atman_runtime::providers::openai::OpenAiReasoningFormat;

        let registry = std::sync::Arc::new(ModelRegistry::new());
        registry
            .replace_config(ProviderConfig {
                providers: std::collections::HashMap::from([(
                    "gateway".into(),
                    ProviderEntry {
                        kind: "openai".into(),
                        reasoning_format: Some(OpenAiReasoningFormat::Official),
                        ..Default::default()
                    },
                )]),
                models: std::collections::HashMap::from([(
                    "reasoning-model".into(),
                    ModelEntry {
                        model: "vendor/reasoning-model".into(),
                        provider: Some("gateway".into()),
                        context_budget: Some(128_000),
                        reasoning: Some("ultra".into()),
                        ..Default::default()
                    },
                )]),
                aliases: std::collections::HashMap::from([
                    (
                        "smart".into(),
                        AliasEntry {
                            model: "reasoning-model".into(),
                        },
                    ),
                    (
                        "cheap".into(),
                        AliasEntry {
                            model: "smart".into(),
                        },
                    ),
                ]),
            })
            .unwrap();

        let mut state = crate::UiState::new(AppState::new("session".into(), None));
        state.app.settings = crate::settings::SettingsSource::for_models(registry);
        state.app.settings.ready().await;
        state.wm.modals.bind_settings(state.app.settings.clone());
        assert_eq!(state.app.input_reasoning, None);
        assert_eq!(
            state.app.effective_input_reasoning_badge().as_deref(),
            Some("ultra")
        );
        let mut editor = InputEditor::default();
        editor.insert_str("first request after restart");
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut interrupt_prompt = None;

        handle_key(
            KeyAction::Submit,
            &mut state,
            &mut editor,
            &mut interrupt_prompt,
            Some(&tx),
            None,
        );

        assert_eq!(
            rx.try_recv().unwrap().reasoning,
            Some(ReasoningSelection::Effort {
                effort: ReasoningEffort::Ultra,
                execution_mode: None,
            })
        );
        assert_eq!(state.app.input_reasoning, None);
    }

    #[tokio::test]
    async fn failed_submit_retains_the_entire_draft_and_does_not_publish_a_turn() {
        let session = std::sync::Arc::new(atman_runtime::Session::open_ephemeral());
        session
            .queue_image_bytes(PNG_BYTES, Some("clipboard.png"))
            .unwrap();
        let mut state = crate::UiState::new(AppState::new("session".into(), None));
        let _config = configure_execution_models(&mut state).await;
        state.app.session = Some(session.clone());
        let mut editor = InputEditor::default();
        editor.insert_str("/agent inspect");
        editor.ingest_paste("one\ntwo\nthree\nfour\nfive\nsix");
        editor.reconcile_images(&session.pending_images());
        editor.move_home();
        state.app.pending_quote = Some("quoted source".into());
        let before = editor.buf().to_owned();
        let items = state.app.items.len();
        let (tx, rx) = mpsc::unbounded_channel();
        drop(rx);
        let mut interrupt_prompt = None;

        handle_key(
            KeyAction::Submit,
            &mut state,
            &mut editor,
            &mut interrupt_prompt,
            Some(&tx),
            None,
        );

        assert_eq!(session.pending_image_count(), 1);
        assert_eq!(state.app.attach_count, 1);
        assert_eq!(editor.buf(), before);
        assert_eq!(editor.cursor(), 0);
        assert_eq!(editor.pending_pastes().len(), 1);
        assert_eq!(state.app.pending_quote.as_deref(), Some("quoted source"));
        assert_eq!(state.app.items.len(), items);
    }

    #[test]
    fn canonical_numeric_selection_sends_stable_request_id_and_revision() {
        let mut app = AppState::new("session".into(), None);
        let first = pending_permission(7);
        let second = pending_permission(11);
        app.pending_permissions
            .insert(first.request_id.clone(), first.clone());
        app.pending_permissions
            .insert(second.request_id.clone(), second.clone());
        let selected = app.pending_permissions.values().next().unwrap().clone();
        let (tx, mut rx) = crate::ControlSender::channel();
        let transcript_len = app.items.len();

        app.approval_review.capture(
            &app.pending_permissions,
            &app.pending_permission_groups,
            &app.grouped_permission_request_ids,
        );
        assert!(handle_approval_key(
            &KeyAction::Char('1'),
            &mut app,
            Some(&tx)
        ));
        let TuiControl::ResolvePermission(crate::approval::DecisionRequest {
            selector,
            expected_revision,
            action,
            ..
        }) = rx.try_recv().unwrap()
        else {
            panic!("expected canonical permission control");
        };
        assert_eq!(
            selector,
            atman_runtime::permission::PermissionSelector::RequestIds(vec![
                selected.request_id.clone()
            ])
        );
        assert_eq!(expected_revision, selected.revision);
        assert_eq!(action, atman_runtime::permission::PermissionAction::Approve);
        assert_eq!(app.items.len(), transcript_len);
        assert!(
            app.toasts.is_empty(),
            "enqueue is not a successful permission decision"
        );
        assert!(app.approval_decisions.is_waiting());

        app.pending_permissions.remove(&selected.request_id);
        let remaining = app.pending_permissions.values().next().unwrap().clone();
        app.approval_review.capture(
            &app.pending_permissions,
            &app.pending_permission_groups,
            &app.grouped_permission_request_ids,
        );
        assert!(handle_approval_key(
            &KeyAction::Char('1'),
            &mut app,
            Some(&tx)
        ));
        let TuiControl::ResolvePermission(crate::approval::DecisionRequest { selector, .. }) =
            rx.try_recv().unwrap()
        else {
            panic!("expected canonical permission control");
        };
        assert_eq!(
            selector,
            atman_runtime::permission::PermissionSelector::RequestIds(vec![remaining.request_id])
        );
    }

    #[test]
    fn approval_review_keeps_displayed_authority_after_a_peer_update() {
        use atman_runtime::permission::PermissionSelector;
        let mut app = AppState::new("session".into(), None);
        let original = pending_permission(17);
        app.pending_permissions
            .insert(original.request_id.clone(), original.clone());
        app.approval_review.open = true;
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        let mut hitmap = crate::approval_bar::ApprovalHitMap::default();
        terminal
            .draw(|frame| {
                hitmap = crate::approval_bar::render(frame, frame.area(), &mut app);
            })
            .unwrap();
        let captured = hitmap
            .0
            .iter()
            .find_map(|(_, action)| match action {
                crate::approval_bar::ApprovalClick::Decide(request)
                    if request.action == atman_runtime::permission::PermissionAction::Approve =>
                {
                    Some(action.clone())
                }
                _ => None,
            })
            .expect("current approval action");
        app.pending_permissions.clear();
        let replacement = pending_permission(99);
        app.pending_permissions
            .insert(replacement.request_id.clone(), replacement.clone());
        let (sender, mut receiver) = crate::ControlSender::channel();
        crate::approval_bar::dispatch(captured, &mut app, Some(&sender));
        let TuiControl::ResolvePermission(request) = receiver.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(
            request.selector,
            PermissionSelector::RequestIds(vec![original.request_id.clone()])
        );
        assert_eq!(request.expected_revision, 17);
        assert!(app.toasts.is_empty());
        assert!(
            app.approval_decisions
                .finish(request.id, Err("handled elsewhere".into()))
        );
        terminal
            .draw(|frame| {
                hitmap = crate::approval_bar::render(frame, frame.area(), &mut app);
            })
            .unwrap();
        assert!(
            !hitmap
                .0
                .iter()
                .any(|(_, action)| matches!(action, crate::approval_bar::ApprovalClick::Decide(_)))
        );
        assert!(
            app.pending_permissions
                .contains_key(&replacement.request_id)
        );
        crate::approval_bar::dispatch(
            crate::approval_bar::ApprovalClick::Close,
            &mut app,
            Some(&sender),
        );
        assert!(
            receiver.try_recv().is_err(),
            "closing the review does not decide or stop execution"
        );
    }

    #[test]
    fn approval_review_controls_stay_inside_the_visible_surface() {
        for (width, height) in [(20, 8), (32, 10), (80, 24)] {
            let mut app = AppState::new("session".into(), None);
            for revision in 0..14 {
                let request = pending_permission(revision);
                app.pending_permissions
                    .insert(request.request_id.clone(), request);
            }
            app.approval_review.open = true;
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| {
                    let area = frame.area();
                    let hits = crate::approval_bar::render(frame, area, &mut app);
                    assert!(hits.0.iter().all(|(rect, _)| rect.x >= area.x
                        && rect.y >= area.y
                        && rect.right() <= area.right()
                        && rect.bottom() <= area.bottom()));
                    if width < 32 || height < 10 {
                        assert!(!hits.0.iter().any(|(_, action)| matches!(
                            action,
                            crate::approval_bar::ApprovalClick::Decide(_)
                        )));
                    }
                })
                .unwrap();
            assert!(!crate::approval_bar::owns_key(&KeyAction::Escape, &app));
        }
    }

    #[test]
    fn next_queue_enter_edits_without_cancelling_the_flow() {
        let session = atman_runtime::Session::open_ephemeral();
        session
            .enqueue_submission(
                "urgent next turn",
                Vec::new(),
                atman_runtime::InvocationEnv::default(),
                atman_runtime::message::MessageOrigin::User,
            )
            .unwrap();
        let cancel = session.flow_cancel_token();
        let mut state = crate::UiState::new(AppState::new("session".into(), None));
        state.app.sync_queue(
            session
                .queued_submissions()
                .into_iter()
                .map(crate::submission_queue::QueueItem::Session)
                .collect(),
        );
        let mut editor = InputEditor::default();
        let mut interrupt_prompt = None;
        let (tx, mut rx) = crate::ControlSender::channel();

        handle_key(
            KeyAction::BackTab,
            &mut state,
            &mut editor,
            &mut interrupt_prompt,
            None,
            Some(&tx),
        );
        assert!(state.app.submission_focus);
        handle_key(
            KeyAction::Submit,
            &mut state,
            &mut editor,
            &mut interrupt_prompt,
            None,
            Some(&tx),
        );

        assert_eq!(
            state
                .app
                .queued_submission_edit
                .as_ref()
                .map(|edit| edit.editor.buf()),
            Some("urgent next turn")
        );
        assert!(rx.try_recv().is_err());
        assert!(!cancel.is_cancelled());
        assert!(editor.buf().is_empty());
    }

    #[test]
    fn next_queue_accepts_mac_delete_key_for_removal() {
        let session = atman_runtime::Session::open_ephemeral();
        let queued = session
            .enqueue_submission(
                "remove me",
                Vec::new(),
                atman_runtime::InvocationEnv::default(),
                atman_runtime::message::MessageOrigin::User,
            )
            .unwrap();
        let cancel = session.flow_cancel_token();
        let mut state = crate::UiState::new(AppState::new("session".into(), None));
        state.app.sync_queue(
            session
                .queued_submissions()
                .into_iter()
                .map(crate::submission_queue::QueueItem::Session)
                .collect(),
        );
        state.app.submission_focus = true;
        let mut editor = InputEditor::default();
        let mut interrupt_prompt = None;
        let (tx, mut rx) = crate::ControlSender::channel();

        handle_key(
            KeyAction::Backspace,
            &mut state,
            &mut editor,
            &mut interrupt_prompt,
            None,
            Some(&tx),
        );

        let TuiControl::DeleteQueuedSubmission {
            id,
            expected_revision,
        } = rx.try_recv().expect("delete control")
        else {
            panic!("expected queued submission deletion");
        };
        assert_eq!(id, queued.id);
        assert_eq!(expected_revision, queued.revision);
        assert!(!cancel.is_cancelled());
    }

    #[test]
    fn extract_event_text_user_msg() {
        let payload = r#"{"type":"user_msg","seq":1,"message":{"role":"user","parts":[{"type":"text","text":"hello world"}]}}"#;
        assert_eq!(
            extract_event_text("user_msg", payload),
            Some("hello world".into())
        );
    }

    #[test]
    fn extract_event_text_assistant_with_thinking() {
        let payload = r#"{"type":"assistant_msg","message":{"role":"assistant","parts":[{"type":"thinking","thinking":"let me think"},{"type":"text","text":"answer"}]}}"#;
        let text = extract_event_text("assistant_msg", payload).unwrap();
        assert!(text.contains("answer"));
        assert!(text.contains("let me think"));
    }

    #[test]
    fn extract_event_text_tool_result_wraps_in_code_block() {
        let payload = r#"{"type":"tool_result_msg","message":{"role":"tool","parts":[{"type":"tool_result","tool_use_id":"x","content":"line1\nline2","is_error":false}]}}"#;
        let text = extract_event_text("tool_result_msg", payload).unwrap();
        assert!(text.contains("```"));
        assert!(text.contains("line1"));
    }

    #[test]
    fn extract_event_text_unknown_kind_returns_none() {
        let payload = r#"{"type":"flow_start"}"#;
        assert_eq!(extract_event_text("flow_start", payload), None);
    }

    #[test]
    fn approval_key_m_commits_session_flow_access_in_one_keystroke() {
        use atman_runtime::flow_store::access::{AccessTarget, FlowAction};
        use atman_runtime::flow_store::{FlowInstanceId, FlowRef};
        use atman_runtime::permission::{FlowAccessIntent, GrantScope, PermissionAction};
        use std::collections::BTreeSet;

        let mut app = AppState::new("session".into(), None);
        let mut req = pending_permission(4);
        let flow = FlowRef {
            session_id: uuid::Uuid::now_v7().into(),
            instance_id: FlowInstanceId::now(),
        };
        req.payload.provenance.flow_access = Some(FlowAccessIntent {
            source: flow.clone(),
            target: AccessTarget::Flow(flow),
            actions: BTreeSet::from([FlowAction::Send, FlowAction::Watch]),
            source_project_root: None,
            target_session_title: Some("Target".into()),
            target_project_root: None,
            cross_project: true,
        });
        req.session_flow_grant = true;
        app.pending_permissions
            .insert(req.request_id.clone(), req.clone());
        app.approval_review.select_request(&req);
        app.approval_review.capture(
            &app.pending_permissions,
            &app.pending_permission_groups,
            &app.grouped_permission_request_ids,
        );
        let (tx, mut rx) = crate::ControlSender::channel();
        assert!(is_approval_key(&KeyAction::Char('m')));
        assert!(handle_approval_key(
            &KeyAction::Char('m'),
            &mut app,
            Some(&tx)
        ));
        let TuiControl::ResolvePermission(decision) = rx.try_recv().unwrap() else {
            panic!("expected ResolvePermission control");
        };
        assert_eq!(decision.action, PermissionAction::Approve);
        assert_eq!(decision.grant_scope, Some(GrantScope::SessionFlowAccess));
        assert_eq!(decision.expected_revision, 4);
    }

    #[test]
    fn inline_widget_keyboard_focus_and_tracked_submit_preserve_composer_draft() {
        let mut ui = UiState::new(AppState::new("session".into(), None));
        let mut editor = InputEditor::default();
        editor.insert_str("keep my unsent draft");
        let spec = crate::inline_widget::InteractiveCardSpec {
            project_id: Some("p".into()),
            topic_id: "deploy".into(),
            block_id: Some("b1".into()),
            call_id: None,
            title: "Deploy Controls".into(),
            kind: "markdown".into(),
            widgets: Vec::new(),
            controls: atman_runtime::preview_store::parse_preview_controls(&serde_json::json!([
                {
                    "action": "rollout",
                    "label": "Start Rollout",
                    "fields": [
                        { "name": "canary", "kind": "confirm", "default": false }
                    ]
                }
            ]))
            .unwrap(),
        };
        let card_key = spec.card_key();
        ui.app.items.push(crate::app::OutputItem::InteractiveCard(
            std::sync::Arc::new(spec),
        ));
        // Project regions into last_node_regions just like render::draw does.
        let (_, regions) = crate::output::render_item_with_regions(
            &ui.app.items[0],
            &crate::output::RenderCtx::empty(),
            0,
        );
        ui.app.last_node_regions = regions;

        let (bound_tx, mut bound_rx) = tokio::sync::mpsc::unbounded_channel();
        let (tx, mut replies_rx) = crate::ControlSender::for_flow(
            crate::control::ViewBinding {
                view_id: uuid::Uuid::now_v7(),
                revision: 1,
                flow: crate::control::ViewAddress::Directory {
                    host: std::sync::Arc::from("local"),
                },
            },
            bound_tx,
        );
        let mut interrupt = None;
        // Alt+I focuses the inline widget and takes focus away from the composer.
        handle_key(
            KeyAction::FocusInlineWidget,
            &mut ui,
            &mut editor,
            &mut interrupt,
            None,
            Some(&tx),
        );
        assert!(!input_has_focus(&ui));
        assert!(ui.app.focused_inline_control.is_some());

        // Toggle confirm inline, then submit via tracked control channel.
        let toggle_key = crate::inline_widget::InlineControlAction::ToggleConfirm {
            ctrl_idx: 0,
            field_idx: 0,
        }
        .to_region_key();
        assert!(activate_inline_widget(&mut ui, 0, &toggle_key, Some(&tx)));
        let submit_key =
            crate::inline_widget::InlineControlAction::SubmitForm { ctrl_idx: 0 }.to_region_key();
        assert!(activate_inline_widget(&mut ui, 0, &submit_key, Some(&tx)));

        let bound = bound_rx.try_recv().unwrap();
        let TuiControl::PreviewInteract(interaction) = bound.command else {
            panic!("expected TuiControl::PreviewInteract");
        };
        assert_eq!(interaction.project_id.as_deref(), Some("p"));
        assert_eq!(interaction.topic_id, "deploy");
        assert_eq!(interaction.block_id.as_deref(), Some("b1"));
        assert_eq!(interaction.title, "Deploy Controls");
        assert_eq!(interaction.action, "rollout");
        assert_eq!(
            interaction.delivery,
            atman_runtime::preview_store::PreviewInteractionDelivery::NextTurn
        );
        assert_eq!(interaction.payload, serde_json::json!({ "canary": true }));
        // Unsent composer draft & pending_submission remain completely untouched!
        assert_eq!(editor.buf(), "keep my unsent draft");
        assert!(ui.app.pending_submission.is_none());
        assert!(ui.app.inline_widgets.has_pending());
        assert!(matches!(
            ui.app.inline_widgets.control_status(&card_key, 0),
            Some(crate::inline_widget::InlineSubmitStatus::Sending { action }) if action == "rollout"
        ));

        // Tracked receipt arrives on the replies mailbox and resolves inline card status without touching composer state.
        let _ = bound
            .replies
            .send(crate::TuiCommand::SubmissionResult { result: Ok(()) });
        let reply = replies_rx.try_recv().unwrap();
        let crate::TuiCommand::SubmissionResult { result } = reply.command else {
            panic!("expected SubmissionResult reply");
        };
        assert!(
            ui.app
                .inline_widget_submission_result(Some(&reply.ticket), &result)
        );
        assert!(!ui.app.inline_widgets.has_pending());
        assert_eq!(editor.buf(), "keep my unsent draft");
        assert!(matches!(
            ui.app.inline_widgets.control_status(&card_key, 0),
            Some(crate::inline_widget::InlineSubmitStatus::Sent { action }) if action == "rollout"
        ));

        // Esc returns focus cleanly to the composer.
        handle_key(
            KeyAction::Escape,
            &mut ui,
            &mut editor,
            &mut interrupt,
            None,
            Some(&tx),
        );
        assert!(input_has_focus(&ui));
    }

    #[test]
    fn inline_widget_set_number_pip_activation_tab_skip_and_quick_debounce() {
        let mut ui = UiState::new(AppState::new("session".into(), None));
        let controls = atman_runtime::preview_store::parse_preview_controls(&serde_json::json!([
            { "action": "ping", "label": "Ping v2" },
            {
                "action": "rate",
                "label": "Submit Rating",
                "fields": [
                    { "name": "score", "kind": "number", "min": 1, "max": 5, "default": 1 }
                ]
            }
        ]))
        .unwrap();
        let spec = crate::inline_widget::InteractiveCardSpec {
            project_id: Some("p".into()),
            topic_id: "demo".into(),
            block_id: Some("b2".into()),
            call_id: None,
            title: "Demo".into(),
            kind: "markdown".into(),
            widgets: Vec::new(),
            controls,
        };
        let card_key = spec.card_key();
        ui.app.items.push(crate::app::OutputItem::InteractiveCard(
            std::sync::Arc::new(spec.clone()),
        ));
        let (_, regions) = crate::output::render_item_with_regions(
            &ui.app.items[0],
            &crate::output::RenderCtx::empty(),
            0,
        );
        // Discrete 1..=5 scale must emit 5 clickable pip regions.
        let pip_regions: Vec<_> = regions
            .iter()
            .filter(|r| {
                r.path_key
                    .starts_with(&format!("{}p:", crate::output::INLINE_WIDGET_REGION_PREFIX))
            })
            .collect();
        assert_eq!(pip_regions.len(), 5);
        ui.app.last_node_regions = regions;

        // Keyboard Tab cycle excludes SetNumber pips while keeping StepNumber (-/+) and other controls.
        let tab_controls = visible_inline_controls(&ui.app);
        assert!(
            tab_controls
                .iter()
                .all(|(_, key)| !key.contains("__inline_widget__:p:"))
        );
        assert!(
            tab_controls
                .iter()
                .any(|(_, key)| key == "__inline_widget__:n:1:0:dec")
        );
        assert!(
            tab_controls
                .iter()
                .any(|(_, key)| key == "__inline_widget__:n:1:0:inc")
        );

        let (bound_tx, mut bound_rx) = tokio::sync::mpsc::unbounded_channel();
        let (tx, _replies_rx) = crate::ControlSender::for_flow(
            crate::control::ViewBinding {
                view_id: uuid::Uuid::now_v7(),
                revision: 1,
                flow: crate::control::ViewAddress::Directory {
                    host: std::sync::Arc::from("local"),
                },
            },
            bound_tx,
        );

        // Clicking pip index 3 sets score straight to 4.
        let pip_key = crate::inline_widget::InlineControlAction::SetNumber {
            ctrl_idx: 1,
            field_idx: 0,
            step_idx: 3,
        }
        .to_region_key();
        assert!(activate_inline_widget(&mut ui, 0, &pip_key, Some(&tx)));
        let payload = ui.app.inline_widgets.build_payload(&spec, 1).unwrap();
        assert_eq!(payload["score"], serde_json::json!(4));

        // QuickSubmit sends once, settles, and immediately ignores an accidental double-click within 450ms.
        let quick_key =
            crate::inline_widget::InlineControlAction::QuickSubmit { ctrl_idx: 0 }.to_region_key();
        assert!(activate_inline_widget(&mut ui, 0, &quick_key, Some(&tx)));
        let bound_ping = bound_rx.try_recv().unwrap();
        assert!(
            ui.app
                .inline_widget_submission_result(Some(&bound_ping.ticket), &Ok(()))
        );
        assert!(matches!(
            ui.app.inline_widgets.control_status(&card_key, 0),
            Some(crate::inline_widget::InlineSubmitStatus::Sent { action }) if action == "ping"
        ));
        // Rapid duplicate click within debounce window is ignored (no second envelope dispatched).
        assert!(activate_inline_widget(&mut ui, 0, &quick_key, Some(&tx)));
        assert!(bound_rx.try_recv().is_err());

        // Independent form control (ctrl_idx = 1) is NOT blocked by quick button (ctrl_idx = 0) status or debounce.
        let submit_key =
            crate::inline_widget::InlineControlAction::SubmitForm { ctrl_idx: 1 }.to_region_key();
        assert!(activate_inline_widget(&mut ui, 0, &submit_key, Some(&tx)));
        let bound_rate = bound_rx.try_recv().unwrap();
        let TuiControl::PreviewInteract(interaction) = bound_rate.command else {
            panic!("expected TuiControl::PreviewInteract");
        };
        assert_eq!(interaction.action, "rate");
        assert_eq!(interaction.payload, serde_json::json!({ "score": 4 }));
        assert!(matches!(
            ui.app.inline_widgets.control_status(&card_key, 1),
            Some(crate::inline_widget::InlineSubmitStatus::Sending { action }) if action == "rate"
        ));
        // Quick button's Sent receipt stays cleanly intact alongside form's Sending receipt.
        assert!(matches!(
            ui.app.inline_widgets.control_status(&card_key, 0),
            Some(crate::inline_widget::InlineSubmitStatus::Sent { action }) if action == "ping"
        ));
    }

    #[test]
    fn alt_i_focuses_first_actionable_control_before_open_form() {
        let mut ui = UiState::new(AppState::new("session".into(), None));
        let mut editor = InputEditor::default();
        let mut interrupt = None;

        // 1. Card with quick button + form field + Form ↗ lands on the quick button.
        let quick_and_form = crate::inline_widget::InteractiveCardSpec {
            project_id: Some("p".into()),
            topic_id: "demo".into(),
            block_id: Some("b_alt_i_1".into()),
            call_id: None,
            title: "Quick & Form".into(),
            kind: "markdown".into(),
            widgets: Vec::new(),
            controls: atman_runtime::preview_store::parse_preview_controls(&serde_json::json!([
                { "action": "ping", "label": "Ping" },
                {
                    "action": "apply",
                    "label": "Apply",
                    "fields": [{ "name": "ok", "kind": "confirm", "default": false }]
                }
            ]))
            .unwrap(),
        };
        ui.app.items.push(crate::app::OutputItem::InteractiveCard(
            std::sync::Arc::new(quick_and_form),
        ));
        let (_, regions) = crate::output::render_item_with_regions(
            &ui.app.items[0],
            &crate::output::RenderCtx::empty(),
            0,
        );
        ui.app.last_node_regions = regions;
        handle_key(
            KeyAction::FocusInlineWidget,
            &mut ui,
            &mut editor,
            &mut interrupt,
            None,
            None,
        );
        assert_eq!(
            ui.app.focused_inline_control,
            Some((
                0,
                crate::inline_widget::InlineControlAction::QuickSubmit { ctrl_idx: 0 }
                    .to_region_key()
            ))
        );

        // 2. Card with only a form field + Form ↗ lands on the field control, not OpenForm.
        let form_only = crate::inline_widget::InteractiveCardSpec {
            project_id: Some("p".into()),
            topic_id: "demo".into(),
            block_id: Some("b_alt_i_2".into()),
            call_id: None,
            title: "Form Only".into(),
            kind: "markdown".into(),
            widgets: Vec::new(),
            controls: atman_runtime::preview_store::parse_preview_controls(&serde_json::json!([
                {
                    "action": "apply",
                    "label": "Apply",
                    "fields": [{ "name": "ok", "kind": "confirm", "default": false }]
                }
            ]))
            .unwrap(),
        };
        ui.app.items.push(crate::app::OutputItem::InteractiveCard(
            std::sync::Arc::new(form_only),
        ));
        let (_, regions2) = crate::output::render_item_with_regions(
            &ui.app.items[1],
            &crate::output::RenderCtx::empty(),
            1,
        );
        ui.app.last_node_regions = regions2;
        ui.app.set_focused_inline_control(None);
        handle_key(
            KeyAction::FocusInlineWidget,
            &mut ui,
            &mut editor,
            &mut interrupt,
            None,
            None,
        );
        assert_eq!(
            ui.app.focused_inline_control,
            Some((
                1,
                crate::inline_widget::InlineControlAction::ToggleConfirm {
                    ctrl_idx: 0,
                    field_idx: 0
                }
                .to_region_key()
            ))
        );

        // 3. Card whose only inline region is Form ↗ (mermaid node_click) falls back to OpenForm.
        let open_form_only = crate::inline_widget::InteractiveCardSpec {
            project_id: Some("p".into()),
            topic_id: "diagram".into(),
            block_id: Some("b_alt_i_3".into()),
            call_id: None,
            title: "Flowchart".into(),
            kind: "mermaid".into(),
            widgets: Vec::new(),
            controls: atman_runtime::preview_store::parse_preview_controls(&serde_json::json!([
                { "action": "node_click", "label": "Inspect Node" }
            ]))
            .unwrap(),
        };
        ui.app.items.push(crate::app::OutputItem::InteractiveCard(
            std::sync::Arc::new(open_form_only),
        ));
        let (_, regions3) = crate::output::render_item_with_regions(
            &ui.app.items[2],
            &crate::output::RenderCtx::empty(),
            2,
        );
        ui.app.last_node_regions = regions3;
        ui.app.set_focused_inline_control(None);
        handle_key(
            KeyAction::FocusInlineWidget,
            &mut ui,
            &mut editor,
            &mut interrupt,
            None,
            None,
        );
        assert_eq!(
            ui.app.focused_inline_control,
            Some((
                2,
                crate::inline_widget::InlineControlAction::OpenForm.to_region_key()
            ))
        );
    }
}
