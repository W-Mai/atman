use std::{sync::Arc, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use atman_client::{ClientError, HttpClient};
use atman_proto::{
    PermissionRpcAction,
    approvals::{
        ApplyFlowApprovalRequest, FlowApprovalDecision, FlowApprovalOperation,
        FlowApprovalQueueResponse, FlowApprovalSelection, ReadFlowApprovalQueueRequest,
    },
    flows::FlowAddress,
    history::HistoryHead,
};
use atman_runtime::{
    permission::{
        GrantScope, PermissionAction, PermissionGroupId, PermissionRequestId, PermissionSelector,
    },
    permission_audit::{
        PermissionAuditTarget, PermissionGroupAudit, PermissionGroupAuditOwner,
        PermissionRequestAudit,
    },
};
use atman_tui::{
    RemoteApprovals, RemoteConversation, RemoteLive,
    app::{PendingPermission, PendingPermissionGroup},
    approval::DecisionRequest,
    control::ControlTicket,
};
use tokio::sync::watch;

pub(super) async fn observe(
    mut clients: watch::Receiver<HttpClient>,
    mut conversation: watch::Receiver<Arc<RemoteConversation>>,
    updates: watch::Sender<RemoteLive>,
    wake: Arc<tokio::sync::Notify>,
) {
    let mut interval = tokio::time::interval(Duration::from_millis(200));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let view = conversation.borrow_and_update().clone();
        let client = clients.borrow_and_update().clone();
        let next = if view.disconnected.is_none() && view.turn_active {
            tokio::select! {
                _ = updates.closed() => return,
                result = queue(&client, &view) => result.ok().flatten(),
            }
        } else {
            None
        };
        if clients.has_changed().unwrap_or(false)
            || conversation.borrow().page.head != view.page.head
        {
            continue;
        }
        updates.send_if_modified(|updates| {
            let changed = match (&updates.approvals, &next) {
                (None, None) => false,
                (Some(old), Some(new)) => {
                    old.head != new.head
                        || old.generation != new.generation
                        || !old
                            .requests
                            .iter()
                            .map(|r| (&r.request_id, r.revision))
                            .eq(new.requests.iter().map(|r| (&r.request_id, r.revision)))
                        || !old
                            .groups
                            .iter()
                            .map(|g| (&g.group_id, g.revision))
                            .eq(new.groups.iter().map(|g| (&g.group_id, g.revision)))
                }
                _ => true,
            };
            if changed {
                updates.approvals = next.map(Arc::new);
            }
            changed
        });
        tokio::select! {
            _ = updates.closed() => return,
            updated = clients.changed() => if updated.is_err() { return; },
            updated = conversation.changed() => if updated.is_err() { return; },
            _ = wake.notified(), if view.turn_active => {},
            _ = interval.tick(), if view.turn_active => {},
        }
    }
}

async fn queue(client: &HttpClient, view: &RemoteConversation) -> Result<Option<RemoteApprovals>> {
    let flow = &view.page.flow;
    let generation = client
        .host_generation()
        .context("Host generation is unavailable")?;
    let response = client
        .approval_queue(ReadFlowApprovalQueueRequest { flow: flow.clone() })
        .await?;
    let FlowApprovalQueueResponse::Ready {
        requests, groups, ..
    } = response
    else {
        return Ok(None);
    };
    let requests = requests
        .into_iter()
        .filter_map(|row| {
            let payload: PermissionRequestAudit = serde_json::from_value(row.native_audit?).ok()?;
            let request_id = PermissionRequestId(row.request_id);
            (payload.request_id.as_ref() == Some(&request_id)
                && payload.revision == row.revision
                && payload.requesting_run_id.0.0 == row.requesting_run_id.0
                && matches!(payload.target, PermissionAuditTarget::User))
            .then_some(PendingPermission {
                one_time_only: true,
                session_flow_grant: row.session_flow_grant.unwrap_or(false),
                preview: row.detail.preview,
                request_id,
                revision: row.revision,
                payload,
            })
        })
        .collect::<Vec<_>>();
    if requests.is_empty() {
        return Ok(None);
    }
    let groups = groups
        .into_iter()
        .filter(|group| {
            group
                .request_ids
                .iter()
                .all(|id| requests.iter().any(|request| request.request_id.0 == *id))
        })
        .map(|group| {
            let group_id = PermissionGroupId(group.group_id);
            PendingPermissionGroup {
                payload: PermissionGroupAudit {
                    group_id: group_id.clone(),
                    owner: PermissionGroupAuditOwner::User {
                        session_id: flow.session_id.0.to_string(),
                    },
                    label: group.label,
                    request_ids: group
                        .request_ids
                        .into_iter()
                        .map(PermissionRequestId)
                        .collect(),
                    revision: group.revision,
                    at: chrono::Utc::now(),
                },
                group_id,
                revision: group.revision,
                expanded: false,
            }
        })
        .collect();
    Ok(Some(RemoteApprovals {
        head: view.page.head.clone(),
        generation: generation.into(),
        requests,
        groups,
    }))
}

pub(super) async fn apply(
    client: &HttpClient,
    flow: &FlowAddress,
    ticket: &ControlTicket,
    request: &DecisionRequest,
    observed: Option<Arc<RemoteApprovals>>,
) -> Result<Vec<FlowApprovalDecision>> {
    let observed = observed.context("The Host no longer has this pending approval")?;
    let head = ticket
        .history_head
        .as_ref()
        .map(|head| HistoryHead {
            branch: *head.branch.as_uuid(),
            version: head.version.get(),
        })
        .context("The approval has no displayed conversation")?;
    ensure!(
        client.host_generation() == Some(observed.generation.as_str()) && head == observed.head,
        "The Host approval source changed. Reopen the request."
    );
    ensure!(
        matches!(
            request.grant_scope,
            None | Some(GrantScope::CurrentCall | GrantScope::SessionFlowAccess)
        ),
        "The Host approval applies only to the displayed call or target session flow access"
    );
    let revision = request.expected_revision;
    let (selection, members) = match &request.selector {
        PermissionSelector::RequestIds(ids) if ids.len() == 1 => {
            let id = &ids[0];
            ensure!(
                observed
                    .requests
                    .iter()
                    .any(|row| row.request_id == *id && row.revision == revision),
                "The Host approval changed. Reopen the request."
            );
            (
                FlowApprovalSelection::Request {
                    request_id: id.0,
                    revision,
                },
                ids.clone(),
            )
        }
        PermissionSelector::Group(id) => {
            let group = observed
                .groups
                .iter()
                .find(|group| group.group_id == *id && group.revision == revision)
                .context("The Host approval group changed. Reopen the request.")?;
            (
                FlowApprovalSelection::Group {
                    group_id: id.0,
                    revision,
                },
                group.payload.request_ids.clone(),
            )
        }
        _ => bail!("Select one Host approval or its original group"),
    };
    let action = match request.action {
        PermissionAction::Approve => PermissionRpcAction::Approve,
        PermissionAction::Deny => PermissionRpcAction::Deny,
        PermissionAction::Defer => PermissionRpcAction::Defer,
    };
    let operation = FlowApprovalOperation {
        flow: flow.clone(),
        operation_id: request.id,
    };
    let scope = match request.grant_scope {
        Some(GrantScope::SessionFlowAccess) => {
            Some(atman_proto::PermissionRpcScope::SessionFlowAccess)
        }
        Some(GrantScope::CurrentCall) => Some(atman_proto::PermissionRpcScope::CurrentCall),
        _ => None,
    };
    let response = match client
        .apply_approval(ApplyFlowApprovalRequest {
            operation: operation.clone(),
            selection,
            action,
            scope,
        })
        .await
    {
        Ok(response) => response,
        Err(ClientError::Transport(_)) => client.approval_status(operation).await?,
        Err(error) => return Err(error.into()),
    };
    let decisions = response
        .decisions
        .context("Host has not confirmed the approval")?;
    ensure!(
        decisions.len() == members.len()
            && members
                .iter()
                .all(|id| { decisions.iter().any(|decision| decision.request_id == id.0) }),
        "Host approval receipt has different members"
    );
    Ok(decisions)
}
