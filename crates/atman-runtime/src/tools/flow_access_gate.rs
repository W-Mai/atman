//! Shared cross-session and cross-project provenance gate for all persistent `flow.*`, `watch`,
//! and `memory.goal.*` tools.
//!
//! When an invocation targets another Session (or discovers all Sessions) and lacks a durable
//! `SessionAccess` / `ManagementBinding` grant, this gate attaches structured `FlowAccessIntent`
//! + `RiskKind::CrossSession` / `RiskKind::CrossProject` to `ResourceProvenance` so
//! `PermissionBroker` routes the request to the human User for interactive approval instead of
//! failing closed with `PermissionDenied`.

use std::collections::BTreeSet;
use std::path::Path;

use uuid::Uuid;

use crate::error::RuntimeError;
use crate::flow_store::access::{AccessTarget, FlowAction};
use crate::permission::{FlowAccessIntent, ResourceProvenance};
use crate::tool::{ToolArgs, ToolCtx};
use crate::trust::RiskKind;
use crate::value::Value;

fn normalize_root(raw: &str) -> String {
    let path = Path::new(raw);
    std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

/// Build provenance for an explicit `AccessTarget` and required `FlowAction`s.
/// Returns `ResourceProvenance::none()` if the caller is not a persistent instance or already
/// holds durable/same-session access for every requested action.
pub(crate) fn provenance_for_target(
    ctx: &ToolCtx,
    target: AccessTarget,
    actions: &[FlowAction],
) -> Result<ResourceProvenance, RuntimeError> {
    let Some(client) = ctx.instance_client()? else {
        return Ok(ResourceProvenance::none());
    };
    let missing: BTreeSet<FlowAction> = actions
        .iter()
        .copied()
        .filter(|action| !client.allows_scope(&target, *action))
        .collect();
    if missing.is_empty() {
        return Ok(ResourceProvenance::none());
    }

    let source = client.source().clone();
    let data_hint = ctx.runtime_data_dir.as_deref().or(ctx.data_root.as_deref());
    let (_, source_project_from_session) =
        client.peek_session_metadata(source.session_id.0, data_hint);
    let source_project_root = ctx
        .project()
        .map(|project| project.root().to_string_lossy().into_owned())
        .or(source_project_from_session)
        .or_else(|| {
            ctx.fs_access
                .workspace
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
        });

    let (target_session_title, target_project_root, cross_project) = match &target {
        AccessTarget::AllSessions => (Some("All sessions on host".into()), None, true),
        AccessTarget::Session(id) => {
            let (title, root) = client.peek_session_metadata(*id, data_hint);
            let same_project = match (&source_project_root, &root) {
                (Some(left), Some(right)) => normalize_root(left) == normalize_root(right),
                _ => false,
            };
            (title, root, !same_project)
        }
        AccessTarget::Flow(flow) => {
            let (title, root) = client.peek_session_metadata(flow.session_id.0, data_hint);
            let same_project = if flow.session_id == source.session_id {
                true
            } else {
                match (&source_project_root, &root) {
                    (Some(left), Some(right)) => normalize_root(left) == normalize_root(right),
                    _ => false,
                }
            };
            (title, root, !same_project)
        }
    };

    let risk = if cross_project {
        RiskKind::CrossProject
    } else {
        RiskKind::CrossSession
    };

    let intent = FlowAccessIntent {
        source,
        target,
        actions: missing,
        source_project_root,
        target_session_title,
        target_project_root,
        cross_project,
    };

    Ok(ResourceProvenance::for_ctx(ctx)
        .with_risk(risk)
        .with_flow_access(intent))
}

/// Convenience helper for tools accepting a `handle` argument (named `"handle"` or positional 0).
pub(crate) fn provenance_for_handle(
    args: &ToolArgs,
    ctx: &ToolCtx,
    named_key: &str,
    positional_idx: Option<usize>,
    actions: &[FlowAction],
) -> Result<ResourceProvenance, RuntimeError> {
    let Some(client) = ctx.instance_client()? else {
        return Ok(ResourceProvenance::none());
    };
    let handle = args
        .named(named_key)
        .or_else(|| positional_idx.and_then(|idx| args.positional(idx).ok()));
    let Some(Value::Str(handle)) = handle else {
        return Ok(ResourceProvenance::none());
    };
    let Ok(address) = client.resolve_address(handle) else {
        return Ok(ResourceProvenance::none());
    };
    provenance_for_target(ctx, AccessTarget::Flow(address), actions)
}

/// Convenience helper for `flow.instances(session_id: ...)`.
pub(crate) fn provenance_for_session_arg(
    args: &ToolArgs,
    ctx: &ToolCtx,
    named_key: &str,
    actions: &[FlowAction],
) -> Result<ResourceProvenance, RuntimeError> {
    let Some(client) = ctx.instance_client()? else {
        return Ok(ResourceProvenance::none());
    };
    let Some(Value::Str(raw)) = args.named(named_key) else {
        return Ok(ResourceProvenance::none());
    };
    let Ok(session_id) = Uuid::parse_str(raw) else {
        return Ok(ResourceProvenance::none());
    };
    if session_id == client.source().session_id.0 {
        return Ok(ResourceProvenance::none());
    }
    provenance_for_target(ctx, AccessTarget::Session(session_id), actions)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use atman_rt::{RunId, TurnId, TurnLease};

    use super::*;
    use crate::approval::{ApprovalOutcome, request_approval};
    use crate::event::{AtmanUuid, FlowRunId};
    use crate::flow_authority::EffectiveAuthority;
    use crate::flow_runtime::FlowWorker;
    use crate::flow_runtime::host::{RuntimeHost, SessionHandle};
    use crate::flow_store::{
        EntrySnapshot, FlowDescriptor, FlowInstanceId, FlowRef, FlowTransition, RuntimeStore,
        SessionDescriptor,
    };
    use crate::permission::{
        GrantScope, PermissionAction, PermissionBroker, UserApprovalOperation,
        UserApprovalSelection,
    };
    use crate::source_program::RevisionBundle;
    use crate::storage::ProjectContext;
    use crate::tool::Tool;
    use crate::tools::agent_ctrl::{AgentOutput, FlowInterject, FlowLifecycleGuard, FlowRegistry};
    use crate::trust::{
        PolicyAction, RiskPolicyConfig, RiskPolicyOverrides, TrustConfig, TrustMode,
    };

    fn flow_handle(addr: &FlowRef) -> String {
        format!("{}/{}", addr.session_id.0, addr.instance_id.0.0)
    }

    fn pending_for_user(
        broker: &PermissionBroker,
        session_id: &str,
    ) -> Vec<crate::permission::PermissionRequest> {
        broker
            .inspect_user_queue(session_id, 16, |reqs, _| {
                reqs.into_iter().cloned().collect::<Vec<_>>()
            })
            .unwrap_or_default()
    }

    fn flow_descriptor(session_id: Uuid) -> FlowDescriptor {
        FlowDescriptor {
            address: FlowRef {
                session_id: session_id.into(),
                instance_id: FlowInstanceId::now(),
            },
            creation_request: Uuid::now_v7(),
            created_by: None,
            content: EntrySnapshot {
                name: "main".into(),
                path: "main.at".into(),
                bundle: RevisionBundle {
                    entry: "main.at".into(),
                    sources: [("main.at".into(), "flow main() { }".into())].into(),
                    edges: Default::default(),
                },
            }
            .into(),
        }
    }

    async fn start_worker(worker: &FlowWorker) -> TurnLease<AtmanUuid> {
        let rev = worker.state().await.unwrap().revision();
        let _ = worker.transition(rev, FlowTransition::Activated).await;
        let lease = worker
            .state()
            .await
            .unwrap()
            .begin_turn(TurnId::now(), RunId::now())
            .unwrap();
        let rev = worker.state().await.unwrap().revision();
        worker
            .transition(
                rev,
                FlowTransition::TurnStarted {
                    turn: lease.turn.clone(),
                    run: lease.run.clone(),
                },
            )
            .await
            .unwrap();
        lease
    }

    async fn build_two_session_fixture(
        same_project: bool,
        trust: TrustConfig,
    ) -> (
        tempfile::TempDir,
        RuntimeHost,
        SessionHandle,
        FlowWorker,
        FlowWorker,
        Arc<PermissionBroker>,
        crate::permission::PermissionClientGuard,
        ToolCtx,
        FlowLifecycleGuard,
        String,
        String,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let project_a = dir.path().join("project-a");
        let project_b = if same_project {
            project_a.clone()
        } else {
            dir.path().join("project-b")
        };
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&project_a).unwrap();
        std::fs::create_dir_all(&project_b).unwrap();

        let root = RuntimeStore::open(&data_dir).unwrap();
        let host = RuntimeHost::default();
        let hub = crate::config_hub::ConfigHub::from_config_dir(dir.path().join("config"));

        let proj_a = ProjectContext::resolve(&hub, &project_a, &data_dir).unwrap();
        let proj_b = ProjectContext::resolve(&hub, &project_b, &data_dir).unwrap();
        let proj_a_root = proj_a.root().to_string_lossy().into_owned();
        let proj_b_root = proj_b.root().to_string_lossy().into_owned();

        let sess_a_id = Uuid::now_v7();
        let sess_b_id = Uuid::now_v7();

        let sess_a = host
            .attach_session(
                root.create_session(SessionDescriptor {
                    id: sess_a_id,
                    title: "Caller Session".into(),
                    project: Some(proj_a.clone()),
                    configuration: Default::default(),
                })
                .unwrap(),
            )
            .unwrap();
        let sess_b = host
            .attach_session(
                root.create_session(SessionDescriptor {
                    id: sess_b_id,
                    title: "Target Session".into(),
                    project: Some(proj_b),
                    configuration: Default::default(),
                })
                .unwrap(),
            )
            .unwrap();

        let worker_a = sess_a
            .create_flow(flow_descriptor(sess_a_id))
            .await
            .unwrap();
        let worker_b = sess_b
            .create_flow(flow_descriptor(sess_b_id))
            .await
            .unwrap();
        let lease_a = start_worker(&worker_a).await;
        let _lease_b = start_worker(&worker_b).await;

        let client = host.bind_invocation(lease_a.clone()).await.unwrap();

        let registry = Arc::new(FlowRegistry::new());
        let authority = EffectiveAuthority::root(&trust, true, Some(proj_a.root().to_path_buf()));
        let (identity, lifecycle) = registry
            .register_owned_instance(&worker_a, FlowRunId::new(lease_a.run.0), authority)
            .await
            .unwrap();
        let broker = PermissionBroker::shared(registry.clone());
        let client_guard = broker.register_client();

        let mut ctx = ToolCtx::for_project(Some(proj_a));
        ctx.session_id = Some(identity.session_id.clone());
        ctx.flow_run_id = Some(identity.run_id.clone());
        ctx.flow_identity = Some(identity);
        ctx.flow_registry = Some(registry);
        ctx.permission_broker = Some(broker.clone());
        ctx.trust = Some(trust);
        ctx.runtime_data_dir = Some(data_dir);
        ctx.peer_client = Some(client);

        (
            dir,
            host,
            sess_a,
            worker_a,
            worker_b,
            broker,
            client_guard,
            ctx,
            lifecycle,
            proj_a_root,
            proj_b_root,
        )
    }

    #[tokio::test]
    async fn same_project_allow_once_issues_transient_permit_and_drops_after_call() {
        let (_dir, _host, _sess_a, _worker_a, worker_b, broker, _client_guard, ctx, _guard, _pa, pb) =
            build_two_session_fixture(true, TrustConfig::default()).await;

        let tool = AgentOutput;
        let mut args = ToolArgs::default();
        args.named
            .push(("handle".into(), Value::Str(flow_handle(worker_b.address()))));

        let broker_task = broker.clone();
        let session_id = ctx.session_id.clone().unwrap();
        let target_b = worker_b.address().clone();
        let resolver = tokio::spawn(async move {
            let pending = loop {
                let items = pending_for_user(&broker_task, &session_id);
                if let Some(item) = items.into_iter().next() {
                    break item;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            };
            assert!(pending.intent.risks.contains(&RiskKind::CrossSession));
            assert!(!pending.intent.risks.contains(&RiskKind::CrossProject));
            let flow_access = pending
                .intent
                .provenance
                .flow_access
                .as_ref()
                .expect("expected flow_access provenance");
            assert!(!flow_access.cross_project);
            assert_eq!(
                flow_access.target_session_title.as_deref(),
                Some("Target Session")
            );
            assert_eq!(flow_access.target, AccessTarget::Flow(target_b));
            assert_eq!(flow_access.target_project_root.as_deref(), Some(pb.as_str()));

            let op = UserApprovalOperation {
                id: Uuid::now_v7(),
                principal: Uuid::now_v7(),
                selection: UserApprovalSelection::Requests(
                    [(pending.request_id, pending.revision)].into(),
                ),
                action: PermissionAction::Approve,
                scope: Some(GrantScope::CurrentCall),
            };
            broker_task
                .resolve_user_approval(&session_id, op, |_| Ok(()))
                .unwrap();
        });

        let outcome = request_approval(
            &ctx,
            "call-1",
            tool.name(),
            &args,
            tool.approval_level(&args, &ctx),
            Some(&tool),
        )
        .await;
        resolver.await.unwrap();

        let ApprovalOutcome::Approve { authorization } = outcome else {
            panic!("expected Allow once approval");
        };
        let client = ctx.instance_client().unwrap().unwrap();
        let target = AccessTarget::Flow(worker_b.address().clone());
        assert!(client.allows_scope(&target, FlowAction::ReadOutput));
        assert!(!client.allows_durable_scope(&target, FlowAction::ReadOutput));

        // Actual tool call succeeds while authorization (holding TransientFlowPermit) is alive.
        let authed_ctx = ctx.authorized_for(*authorization);
        let result = tool.call(args.clone(), &authed_ctx).await;
        assert!(result.is_ok(), "flow.output failed: {result:?}");

        // Dropping the authorization immediately revokes the one-shot transient permit.
        drop(authed_ctx);
        assert!(!client.allows_scope(&target, FlowAction::ReadOutput));
        let next_prov = tool.invocation_provenance(&args, &ctx).unwrap();
        assert!(next_prov.flow_access.is_some());
    }

    #[tokio::test]
    async fn cross_project_prompts_even_under_reckless_and_remembers_target_session_until_revoked()
    {
        let reckless = TrustConfig {
            mode: TrustMode::Reckless,
            ..TrustConfig::default()
        };
        let (_dir, _host, sess_a, _worker_a, worker_b, broker, _client_guard, ctx, _guard, _pa, pb) =
            build_two_session_fixture(false, reckless).await;

        let interject = FlowInterject;
        let mut args = ToolArgs::default();
        args.named
            .push(("handle".into(), Value::Str(flow_handle(worker_b.address()))));
        args.named
            .push(("text".into(), Value::Str("please check build".into())));

        let broker_task = broker.clone();
        let session_id = ctx.session_id.clone().unwrap();
        let resolver = tokio::spawn(async move {
            let pending = loop {
                let items = pending_for_user(&broker_task, &session_id);
                if let Some(item) = items.into_iter().next() {
                    break item;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            };
            assert!(pending.intent.risks.contains(&RiskKind::CrossProject));
            assert_eq!(pending.intent.preview.as_deref(), Some("please check build"));
            let flow_access = pending.intent.provenance.flow_access.as_ref().unwrap();
            assert!(flow_access.cross_project);
            assert_eq!(flow_access.target_project_root.as_deref(), Some(pb.as_str()));

            let op = UserApprovalOperation {
                id: Uuid::now_v7(),
                principal: Uuid::now_v7(),
                selection: UserApprovalSelection::Requests(
                    [(pending.request_id, pending.revision)].into(),
                ),
                action: PermissionAction::Approve,
                scope: Some(GrantScope::SessionFlowAccess),
            };
            broker_task
                .resolve_user_approval(&session_id, op, |_| Ok(()))
                .unwrap();
        });

        let outcome = request_approval(
            &ctx,
            "call-2",
            interject.name(),
            &args,
            interject.approval_level(&args, &ctx),
            Some(&interject),
        )
        .await;
        resolver.await.unwrap();
        assert!(matches!(outcome, ApprovalOutcome::Approve { .. }));

        // Durable SessionAccess grant is persisted for the target session.
        let snapshot = sess_a.snapshot().await.unwrap();
        let grants: Vec<_> = snapshot.catalog.access.grants().cloned().collect();
        assert_eq!(grants.len(), 1);
        assert_eq!(
            grants[0].grant.target,
            AccessTarget::Session(worker_b.address().session_id.0)
        );
        assert!(grants[0].grant.actions.contains(&FlowAction::Send));
        assert!(grants[0].grant.actions.contains(&FlowAction::ReadOutput));

        // Follow-up calls to FlowOutput and FlowInterject require NO prompt now.
        let output = AgentOutput;
        let mut out_args = ToolArgs::default();
        out_args
            .named
            .push(("handle".into(), Value::Str(flow_handle(worker_b.address()))));
        assert!(output
            .invocation_provenance(&out_args, &ctx)
            .unwrap()
            .flow_access
            .is_none());
        let immediate = request_approval(
            &ctx,
            "call-3",
            output.name(),
            &out_args,
            output.approval_level(&out_args, &ctx),
            Some(&output),
        )
        .await;
        assert!(matches!(immediate, ApprovalOutcome::Approve { .. }));

        // Revoking the durable grant immediately restores the approval requirement.
        sess_a
            .revoke_access(snapshot.cursor, grants[0].grant.id)
            .await
            .unwrap();
        let after_revoke = output.invocation_provenance(&out_args, &ctx).unwrap();
        assert!(after_revoke.flow_access.is_some());
    }

    #[tokio::test]
    async fn explicit_policy_deny_and_user_deny_block_without_widening_access() {
        // 1. Explicit policy deny blocks immediately without prompting.
        let deny_policy = TrustConfig {
            mode: TrustMode::Eager,
            risks: RiskPolicyConfig {
                eager: RiskPolicyOverrides {
                    cross_project: Some(PolicyAction::Deny),
                    ..Default::default()
                },
            },
            ..TrustConfig::default()
        };
        let (_dir, _host, sess_a, _worker_a, worker_b, broker, _client_guard, ctx, _guard, _pa, _pb) =
            build_two_session_fixture(false, deny_policy).await;
        let output = AgentOutput;
        let mut args = ToolArgs::default();
        args.named
            .push(("handle".into(), Value::Str(flow_handle(worker_b.address()))));
        let denied = request_approval(
            &ctx,
            "call-deny-policy",
            output.name(),
            &args,
            output.approval_level(&args, &ctx),
            Some(&output),
        )
        .await;
        assert!(matches!(denied, ApprovalOutcome::Deny { .. }));
        assert!(pending_for_user(&broker, ctx.session_id.as_deref().unwrap()).is_empty());
        assert_eq!(
            sess_a.snapshot().await.unwrap().catalog.access.grants().count(),
            0
        );

        // 2. Interactive user deny returns Deny and leaves SessionAccess untouched.
        let (
            _dir2,
            _host2,
            sess_a2,
            _worker_a2,
            worker_b2,
            broker2,
            _client_guard2,
            ctx2,
            _guard2,
            _pa2,
            _pb2,
        ) = build_two_session_fixture(false, TrustConfig::default()).await;
        let mut args2 = ToolArgs::default();
        args2.named.push((
            "handle".into(),
            Value::Str(flow_handle(worker_b2.address())),
        ));
        let broker_task = broker2.clone();
        let session_id = ctx2.session_id.clone().unwrap();
        let resolver = tokio::spawn(async move {
            let pending = loop {
                let items = pending_for_user(&broker_task, &session_id);
                if let Some(item) = items.into_iter().next() {
                    break item;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            };
            let op = UserApprovalOperation {
                id: Uuid::now_v7(),
                principal: Uuid::now_v7(),
                selection: UserApprovalSelection::Requests(
                    [(pending.request_id, pending.revision)].into(),
                ),
                action: PermissionAction::Deny,
                scope: None,
            };
            broker_task
                .resolve_user_approval(&session_id, op, |_| Ok(()))
                .unwrap();
        });
        let denied_by_user = request_approval(
            &ctx2,
            "call-deny-user",
            output.name(),
            &args2,
            output.approval_level(&args2, &ctx2),
            Some(&output),
        )
        .await;
        resolver.await.unwrap();
        assert!(matches!(denied_by_user, ApprovalOutcome::Deny { .. }));
        assert_eq!(
            sess_a2
                .snapshot()
                .await
                .unwrap()
                .catalog
                .access
                .grants()
                .count(),
            0
        );
    }
}
