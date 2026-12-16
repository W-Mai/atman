//! View-owned permission decisions and their original host results.

use std::collections::VecDeque;

use atman_runtime::permission::{
    BatchRequestOutcome, BatchResolution, ExecutionBoundary, GrantScope, PermissionAction,
    PermissionDecision, PermissionRequestId, PermissionSelector,
};
use atman_runtime::permission_audit::{
    PermissionAuditScope, PermissionAuditTarget, PermissionProjectionActor,
};
use atman_runtime::tool::Tier;
use atman_runtime::workflow::WorkflowPermissionState;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionRequest {
    pub id: Uuid,
    pub selector: PermissionSelector,
    pub expected_revision: u64,
    pub action: PermissionAction,
    pub grant_scope: Option<GrantScope>,
    pub reason: Option<String>,
}

pub type DecisionResult = Result<Vec<BatchResolution>, String>;

pub(crate) struct DecisionOperation {
    pub request: DecisionRequest,
    pub members: Vec<PermissionRequestId>,
    pub result: Option<DecisionResult>,
    settled: bool,
    feedback: String,
    failed: bool,
}

#[derive(Default)]
pub(crate) struct Decisions {
    operations: VecDeque<DecisionOperation>,
}

impl Decisions {
    pub fn is_waiting(&self) -> bool {
        self.operations.iter().any(|operation| !operation.settled)
    }

    pub fn blocks(&self, members: &[PermissionRequestId]) -> bool {
        self.operations.iter().any(|operation| {
            !operation.settled && operation.members.iter().any(|id| members.contains(id))
        })
    }

    pub fn begin(&mut self, request: DecisionRequest, members: Vec<PermissionRequestId>) {
        self.operations.push_back(DecisionOperation {
            request,
            members,
            result: None,
            settled: false,
            feedback: "Submitting".into(),
            failed: false,
        });
    }

    pub fn finish(&mut self, id: Uuid, result: DecisionResult) -> bool {
        let Some(operation) = self
            .operations
            .iter_mut()
            .find(|operation| operation.request.id == id && !operation.settled)
        else {
            return false;
        };
        let (message, failed) = match &result {
            Err(error) => (error.clone(), true),
            Ok(rows) => {
                use atman_runtime::permission::BatchRequestOutcome;
                let mut counts = [0usize; 4];
                for row in rows {
                    counts[match row.outcome {
                        BatchRequestOutcome::Approved(_) => 0,
                        BatchRequestOutcome::Denied(_) => 1,
                        BatchRequestOutcome::Deferred(_) => 2,
                        _ => 3,
                    }] += 1;
                }
                (decision_message(counts), counts[3] > 0)
            }
        };
        operation.feedback = message;
        operation.failed = failed;
        operation.result = Some(result);
        operation.settled = true;
        self.prune();
        true
    }

    pub fn finish_remote(
        &mut self,
        id: Uuid,
        decisions: &[atman_proto::approvals::FlowApprovalDecision],
    ) -> bool {
        use atman_proto::approvals::ApprovalDecisionAction as Action;
        use atman_runtime::permission::{
            BatchRequestOutcome, BatchResolution, DecisionActor, ExecutionBoundary, GrantScope,
            PermissionAction, PermissionDecision, PermissionDecisionId, PermissionRequestId,
        };
        let Some(operation) = self
            .operations
            .iter_mut()
            .find(|operation| operation.request.id == id && !operation.settled)
        else {
            return false;
        };
        let mut counts = [0usize; 4];
        let mut rows = Vec::with_capacity(decisions.len());
        let now = chrono::Utc::now();
        for decision in decisions {
            let (idx, action, grant_scope) = match decision.decision.action {
                Action::Approved => (0, PermissionAction::Approve, Some(GrantScope::CurrentCall)),
                Action::Denied => (1, PermissionAction::Deny, None),
                Action::Cancelled => (2, PermissionAction::Defer, None),
            };
            counts[idx] += 1;
            let record = PermissionDecision {
                decision_id: PermissionDecisionId(decision.decision.decision_id),
                request_id: PermissionRequestId(decision.request_id),
                actor: DecisionActor::User {
                    session_id: String::new(),
                    principal_id: None,
                },
                action,
                execution_boundary: ExecutionBoundary::default(),
                grant_scope,
                reason: operation.request.reason.clone(),
                decided_at: now,
            };
            let outcome = match decision.decision.action {
                Action::Approved => BatchRequestOutcome::Approved(record),
                Action::Denied => BatchRequestOutcome::Denied(record),
                Action::Cancelled => BatchRequestOutcome::Deferred(record),
            };
            rows.push(BatchResolution {
                request_id: PermissionRequestId(decision.request_id),
                outcome,
            });
        }
        operation.feedback = decision_message(counts);
        operation.failed = false;
        operation.result = Some(Ok(rows));
        operation.settled = true;
        self.prune();
        true
    }

    fn prune(&mut self) {
        while self.operations.len() > 32 {
            let Some(index) = self
                .operations
                .iter()
                .position(|operation| operation.settled)
            else {
                break;
            };
            self.operations.remove(index);
        }
    }

    pub fn feedback(&self, id: Uuid) -> Option<(&str, bool)> {
        self.operations
            .iter()
            .find(|operation| operation.request.id == id)
            .map(|operation| (operation.feedback.as_str(), operation.failed))
    }

    pub fn feedback_for(&self, members: &[PermissionRequestId]) -> Option<(&str, bool, bool)> {
        self.operations
            .iter()
            .rev()
            .find(|operation| operation.members.iter().any(|id| members.contains(id)))
            .map(|operation| {
                (
                    operation.feedback.as_str(),
                    operation.failed,
                    !operation.settled,
                )
            })
    }

    pub fn result_for(&self, members: &[PermissionRequestId]) -> Option<&DecisionResult> {
        self.operations
            .iter()
            .rev()
            .find(|operation| operation.members.iter().any(|id| members.contains(id)))?
            .result
            .as_ref()
    }
}

fn decision_message(counts: [usize; 4]) -> String {
    let parts = counts
        .into_iter()
        .zip(["allowed", "denied", "cancelled", "rejected"])
        .filter(|(count, _)| *count > 0)
        .map(|(count, label)| format!("{count} {label}"))
        .collect::<Vec<_>>();
    if parts.is_empty() {
        "0 decisions".into()
    } else {
        parts.join(" · ")
    }
}

pub(crate) fn grant_scope(
    request: &crate::app::PendingPermission,
    index: u8,
) -> Option<GrantScope> {
    if request.payload.provenance.flow_access.is_some() {
        return match index {
            0 => Some(GrantScope::CurrentCall),
            1 if request.session_flow_grant => Some(GrantScope::SessionFlowAccess),
            _ => None,
        };
    }
    if request.one_time_only && index != 0 {
        return None;
    }
    match index {
        0 => Some(GrantScope::CurrentCall),
        1 => Some(GrantScope::ChildRunSameTool {
            run_id: request.payload.requesting_run_id.clone(),
            tool_name: request.payload.tool.clone(),
        }),
        2 => {
            let path = request.payload.provenance.path.as_ref()?;
            let root = request.payload.provenance.workspace_root.as_ref()?;
            let relative = std::path::Path::new(path)
                .strip_prefix(root)
                .ok()?
                .to_str()?;
            Some(GrantScope::ChildRunSamePathRule {
                run_id: request.payload.requesting_run_id.clone(),
                tool_name: request.payload.tool.clone(),
                workspace_relative_path: relative.into(),
            })
        }
        _ => None,
    }
}

impl crate::app::AppState {
    pub(crate) fn submit_permission(
        &mut self,
        sender: &crate::ControlSender,
        request: DecisionRequest,
    ) {
        if request.action == PermissionAction::Approve && request.grant_scope.is_none() {
            self.push_toast(
                "Scope unavailable; select Current call or Same run/tool",
                crate::app::NoteLevel::Warn,
                std::time::Duration::from_secs(4),
                crate::app::ToastPosition::TopRight,
            );
            return;
        }
        let members = match &request.selector {
            PermissionSelector::RequestIds(ids) => ids.clone(),
            PermissionSelector::Group(id) => self
                .pending_permission_groups
                .get(id)
                .map(|group| group.payload.request_ids.clone())
                .unwrap_or_default(),
            _ => return,
        };
        if members.is_empty() {
            self.push_toast(
                "Request changed; refresh the review",
                crate::app::NoteLevel::Warn,
                std::time::Duration::from_secs(4),
                crate::app::ToastPosition::TopRight,
            );
            return;
        }
        if self.approval_decisions.blocks(&members) {
            return;
        }
        let id = request.id;
        self.approval_decisions.begin(request.clone(), members);
        if sender
            .send(crate::TuiControl::ResolvePermission(request))
            .is_err()
        {
            self.approval_decisions
                .finish(id, Err("Approval connection closed".into()));
            self.push_toast(
                "Approval connection closed",
                crate::app::NoteLevel::Error,
                std::time::Duration::from_secs(4),
                crate::app::ToastPosition::TopRight,
            );
        }
        self.mark_visual_dirty();
    }
}

/// Plain-word actor text. Every identity field stays visible.
pub(crate) fn actor_text(actor: &PermissionProjectionActor) -> String {
    match actor {
        PermissionProjectionActor::Policy {
            policy_version,
            rule_id,
        } => format!("Policy · {policy_version} / {rule_id}"),
        PermissionProjectionActor::Flow { session_id, run_id } => {
            format!("Flow · {run_id} · session {session_id}")
        }
        PermissionProjectionActor::User {
            session_id,
            principal_id: Some(principal),
        } => format!("User · {principal} · session {session_id}"),
        PermissionProjectionActor::User {
            session_id,
            principal_id: None,
        } => format!("User · session {session_id}"),
        PermissionProjectionActor::System { component } => format!("System · {component}"),
        PermissionProjectionActor::UnknownLegacy { label } => format!("Legacy · {label}"),
    }
}

/// Plain-word grant scope. Run, tool and exact path are never dropped, so an
/// exact path scope cannot read as a broader one.
pub(crate) fn scope_text(scope: &PermissionAuditScope) -> String {
    match scope {
        PermissionAuditScope::CurrentCall => "Current call".into(),
        PermissionAuditScope::ChildRunSameTool { run_id, tool_name } => {
            format!("Same run/tool · {run_id} / {tool_name}")
        }
        PermissionAuditScope::ChildRunSamePathRule {
            run_id,
            tool_name,
            workspace_relative_path,
        } => format!("Exact path · {run_id} / {tool_name} / {workspace_relative_path}"),
        PermissionAuditScope::SessionFlowAccess => "Target session flow access".into(),
    }
}

pub(crate) fn target_text(target: &PermissionAuditTarget) -> String {
    match target {
        PermissionAuditTarget::Flow { run_id } => format!("Flow · {run_id}"),
        PermissionAuditTarget::User => "User".into(),
    }
}

pub(crate) fn tier_text(tier: Tier) -> &'static str {
    match tier {
        Tier::Zero => "tier 0",
        Tier::One => "tier 1",
        Tier::Two => "tier 2",
        Tier::Three => "tier 3",
        Tier::Four => "tier 4",
    }
}

pub(crate) fn state_text(state: WorkflowPermissionState) -> &'static str {
    match state {
        WorkflowPermissionState::Pending => "pending",
        WorkflowPermissionState::Approved => "approved",
        WorkflowPermissionState::Denied => "denied",
        WorkflowPermissionState::Cancelled => "cancelled",
        WorkflowPermissionState::Interrupted => "interrupted",
        WorkflowPermissionState::Unrestricted => "unrestricted",
    }
}

/// Verdict word plus the facts behind it: scope, execution boundary, actor,
/// time and reason of the host's decision.
pub(crate) fn outcome_text(outcome: &BatchRequestOutcome) -> (&'static str, String) {
    let decided = |decision: &PermissionDecision| {
        let mut parts = Vec::new();
        if let Some(scope) = &decision.grant_scope {
            parts.push(scope_text(&scope.into()));
        }
        parts.push(
            match decision.execution_boundary {
                ExecutionBoundary::Sandboxed => "Sandboxed",
                ExecutionBoundary::Direct => "Direct",
            }
            .to_owned(),
        );
        parts.push(actor_text(&(&decision.actor).into()));
        parts.push(
            decision
                .decided_at
                .format("%Y-%m-%d %H:%M:%S UTC")
                .to_string(),
        );
        if let Some(reason) = &decision.reason {
            parts.push(reason.clone());
        }
        parts.join(" · ")
    };
    match outcome {
        BatchRequestOutcome::Approved(decision) => ("Approved", decided(decision)),
        BatchRequestOutcome::Denied(decision) => ("Denied", decided(decision)),
        BatchRequestOutcome::Deferred(decision) => ("Cancelled", decided(decision)),
        BatchRequestOutcome::SkippedAlreadyResolved => ("Skipped", "already resolved".into()),
        BatchRequestOutcome::RejectedNotAncestor => ("Rejected", "not an ancestor run".into()),
        BatchRequestOutcome::RejectedOverAuthority => ("Rejected", "over your authority".into()),
        BatchRequestOutcome::RejectedStale => ("Rejected", "request changed".into()),
        BatchRequestOutcome::RejectedNotFound => ("Rejected", "request not found".into()),
        BatchRequestOutcome::RejectedNotRunning => ("Rejected", "flow not running".into()),
        BatchRequestOutcome::RejectedPermissionManagementRequired => {
            ("Rejected", "permission management required".into())
        }
        BatchRequestOutcome::RejectedUnsupportedGrantScope => {
            ("Rejected", "grant scope unsupported".into())
        }
        BatchRequestOutcome::RejectedNoEscalationTarget => {
            ("Rejected", "no escalation target".into())
        }
        BatchRequestOutcome::Rejected(error) => ("Rejected", error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atman_runtime::permission::DecisionActor;

    #[test]
    fn plain_text_keeps_every_scope_and_actor_fact_without_debug_syntax() {
        let run = atman_rt::RunId::<atman_runtime::event::AtmanUuid>::now();
        let exact = scope_text(&PermissionAuditScope::ChildRunSamePathRule {
            run_id: run.clone(),
            tool_name: "fs.write".into(),
            workspace_relative_path: "src/a.rs".into(),
        });
        assert_eq!(exact, format!("Exact path · {run} / fs.write / src/a.rs"));
        assert_eq!(
            scope_text(&PermissionAuditScope::ChildRunSameTool {
                run_id: run.clone(),
                tool_name: "fs.write".into()
            }),
            format!("Same run/tool · {run} / fs.write")
        );
        let user = actor_text(&PermissionProjectionActor::User {
            session_id: "s1".into(),
            principal_id: Some("op".into()),
        });
        assert_eq!(user, "User · op · session s1");
        let denied = BatchRequestOutcome::Denied(PermissionDecision {
            decision_id: atman_runtime::permission::PermissionDecisionId::now(),
            request_id: PermissionRequestId::now(),
            actor: DecisionActor::System {
                component: "ui".into(),
            },
            action: PermissionAction::Deny,
            execution_boundary: ExecutionBoundary::Direct,
            grant_scope: None,
            reason: Some("no".into()),
            decided_at: chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
        });
        let (word, rest) = outcome_text(&denied);
        assert_eq!(word, "Denied");
        assert_eq!(rest, "Direct · System · ui · 2023-11-14 22:13:20 UTC · no");
        for text in [&exact, &user, &rest] {
            assert!(!text.contains(['{', '}', '(']), "{text}");
        }
    }

    #[test]
    fn decision_identity_owns_completion_and_duplicate_admission() {
        let member = PermissionRequestId::now();
        let request = DecisionRequest {
            id: Uuid::now_v7(),
            selector: PermissionSelector::RequestIds(vec![member.clone()]),
            expected_revision: 7,
            action: PermissionAction::Approve,
            grant_scope: Some(GrantScope::CurrentCall),
            reason: None,
        };
        let mut decisions = Decisions::default();
        decisions.begin(request.clone(), vec![member.clone()]);
        assert!(decisions.blocks(std::slice::from_ref(&member)));
        assert!(!decisions.finish(Uuid::now_v7(), Ok(Vec::new())));
        assert!(decisions.is_waiting());
        assert!(decisions.finish(request.id, Err("stale revision".into())));
        assert!(!decisions.is_waiting());
        assert!(!decisions.blocks(&[member]));
        assert!(!decisions.finish(request.id, Ok(Vec::new())));
        assert_eq!(
            decisions
                .operations
                .back()
                .unwrap()
                .request
                .expected_revision,
            7
        );
        assert_eq!(
            decisions
                .operations
                .back()
                .unwrap()
                .result
                .as_ref()
                .unwrap()
                .as_ref()
                .unwrap_err(),
            "stale revision"
        );
    }

    #[test]
    fn cross_session_request_offers_current_call_and_target_session_scopes() {
        use atman_runtime::flow_store::access::{AccessTarget, FlowAction};
        use atman_runtime::flow_store::{FlowInstanceId, FlowRef};
        use atman_runtime::permission::FlowAccessIntent;
        use atman_runtime::permission_audit::{
            PermissionAuditTarget, PermissionPolicyReference, PermissionProvenanceSummary,
            PermissionRequestAudit,
        };

        let request_id = PermissionRequestId::now();
        let run_id = atman_rt::RunId::<atman_runtime::event::AtmanUuid>::now();
        let source = FlowRef {
            session_id: Uuid::now_v7().into(),
            instance_id: FlowInstanceId::now(),
        };
        let target_session = Uuid::now_v7();
        let mut pending = crate::app::PendingPermission {
            one_time_only: true,
            session_flow_grant: true,
            preview: Some("check tests".into()),
            request_id: request_id.clone(),
            revision: 1,
            payload: PermissionRequestAudit {
                request_id: Some(request_id),
                revision: 1,
                session_id: source.session_id.0.to_string(),
                requesting_run_id: run_id.clone(),
                parent_run_id: None,
                root_run_id: run_id,
                tool_use_id: "call-1".into(),
                tool: "flow.interject".into(),
                call_intent: None,
                tier: Tier::Zero,
                execution_boundary: None,
                provenance: PermissionProvenanceSummary {
                    flow_access: Some(FlowAccessIntent {
                        source,
                        target: AccessTarget::Session(target_session),
                        actions: [FlowAction::Send].into(),
                        source_project_root: Some("/workspace/a".into()),
                        target_session_title: Some("Backend".into()),
                        target_project_root: Some("/workspace/b".into()),
                        cross_project: true,
                    }),
                    ..Default::default()
                },
                target: PermissionAuditTarget::User,
                group_ids: Vec::new(),
                policy: PermissionPolicyReference {
                    snapshot_id: "snap".into(),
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
        };

        assert_eq!(grant_scope(&pending, 0), Some(GrantScope::CurrentCall));
        assert_eq!(
            grant_scope(&pending, 1),
            Some(GrantScope::SessionFlowAccess)
        );
        assert_eq!(grant_scope(&pending, 2), None);
        assert_eq!(
            scope_text(&PermissionAuditScope::SessionFlowAccess),
            "Target session flow access"
        );

        pending.session_flow_grant = false;
        assert_eq!(grant_scope(&pending, 0), Some(GrantScope::CurrentCall));
        assert_eq!(grant_scope(&pending, 1), None);
    }
}
