//! Shared cross-session and cross-project provenance gate for all persistent `flow.*`, `watch`,
//! and `memory.goal.*` tools.
//!
//! When an invocation targets another Session (or discovers all Sessions) and lacks a durable
//! `SessionAccess` / `ManagementBinding` grant, this gate attaches a structured `FlowAccessIntent`
//! with `RiskKind::CrossSession` / `RiskKind::CrossProject` to `ResourceProvenance` so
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
    // Check durable grants only — NEVER transient single-call permits held by sibling
    // concurrent tool calls in the same batch. Otherwise Call 1/2 in a parallel `dispatch_all`
    // batch observe Call 0's live `TransientFlowPermit`, skip acquiring their own permit, and
    // fail with `send target is outside current access grants` once Call 0 finishes and drops
    // its permit (or bypass human approval under Ask modes).
    let missing: BTreeSet<FlowAction> = actions
        .iter()
        .copied()
        .filter(|action| !client.allows_durable_scope(&target, *action))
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

    let (target_session_title, target_project_root, cross_project, risk) = match &target {
        AccessTarget::AllSessions => (
            Some("All sessions on host".into()),
            None,
            true,
            RiskKind::CrossProject,
        ),
        AccessTarget::RemoteHost(host) => (
            Some(format!("Remote host {host}")),
            None,
            true,
            RiskKind::CrossHost,
        ),
        AccessTarget::Session(id) => {
            let (title, root) = client.peek_session_metadata(*id, data_hint);
            let same_project = match (&source_project_root, &root) {
                (Some(left), Some(right)) => normalize_root(left) == normalize_root(right),
                _ => false,
            };
            let cross = !same_project;
            (
                title,
                root,
                cross,
                if cross {
                    RiskKind::CrossProject
                } else {
                    RiskKind::CrossSession
                },
            )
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
            let cross = !same_project;
            (
                title,
                root,
                cross,
                if cross {
                    RiskKind::CrossProject
                } else {
                    RiskKind::CrossSession
                },
            )
        }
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

/// Build `RiskKind::CrossHost` provenance for accessing a configured remote Host alias.
/// Returns `ResourceProvenance::none()` if a durable `SessionAccess` grant already covers
/// `(AccessTarget::RemoteHost(host), actions)`.
pub(crate) fn provenance_for_remote_host(
    ctx: &ToolCtx,
    host_alias: &str,
    target_detail: Option<String>,
    target_project_root: Option<String>,
    actions: &[FlowAction],
) -> Result<ResourceProvenance, RuntimeError> {
    let mut prov = provenance_for_target(
        ctx,
        AccessTarget::RemoteHost(host_alias.to_owned()),
        actions,
    )?;
    if let Some(intent) = prov.flow_access.as_mut() {
        if let Some(detail) = target_detail {
            intent.target_session_title = Some(detail);
        }
        if let Some(root) = target_project_root {
            intent.target_project_root = Some(root);
        }
    } else if ctx.instance_client()?.is_none() {
        // Legacy / non-persistent contexts still enforce CrossHost ask-once approval.
        prov = ResourceProvenance::for_ctx(ctx).with_risk(RiskKind::CrossHost);
    }
    Ok(prov)
}

/// Convenience helper for tools accepting a `handle` argument (named `"handle"` or positional 0),
/// transparently routing both local handles (`<sid>[/<iid>]`) and remote handles
/// (`<host>:<sid>[/<iid>]` or explicit `host` parameter) through the same trust gate.
pub(crate) fn provenance_for_handle(
    args: &ToolArgs,
    ctx: &ToolCtx,
    named_key: &str,
    positional_idx: Option<usize>,
    actions: &[FlowAction],
) -> Result<ResourceProvenance, RuntimeError> {
    let explicit_host = crate::remote_host::remote_host_arg(args);
    let handle = args
        .named(named_key)
        .or_else(|| positional_idx.and_then(|idx| args.positional(idx).ok()));
    if let Some(Value::Str(raw)) = handle {
        if let Ok(Some((host, sid, _))) =
            crate::remote_host::parse_remote_handle(raw, explicit_host.as_deref())
        {
            return provenance_for_remote_host(
                ctx,
                &host,
                Some(format!("{host}:{sid}")),
                None,
                actions,
            );
        }
        if let Ok(Some(parsed)) =
            crate::remote_host::parse_remote_watch_handle(raw, explicit_host.as_deref(), None, None)
        {
            let sid = match parsed.target {
                crate::remote_host::RemoteWatchTargetSpec::Flow { session_id, .. }
                | crate::remote_host::RemoteWatchTargetSpec::Terminal { session_id, .. } => {
                    session_id
                }
            };
            return provenance_for_remote_host(
                ctx,
                &parsed.host,
                Some(format!("{}:{sid}", parsed.host)),
                None,
                actions,
            );
        }
    } else if let Some(host) = explicit_host {
        return provenance_for_remote_host(
            ctx,
            &host,
            Some(format!("Remote host {host}")),
            None,
            actions,
        );
    }
    let Some(client) = ctx.instance_client()? else {
        return Ok(ResourceProvenance::none());
    };
    let Some(Value::Str(handle)) = handle else {
        return Ok(ResourceProvenance::none());
    };
    let Ok(address) = client.resolve_address(handle) else {
        return Ok(ResourceProvenance::none());
    };
    provenance_for_target(ctx, AccessTarget::Flow(address), actions)
}

/// Convenience helper for tools accepting a `session_id` argument (and optional `host` parameter or
/// `<host>:<session_id>` prefix), e.g. `flow.instances` and `memory.history.*`.
pub(crate) fn provenance_for_session_arg(
    args: &ToolArgs,
    ctx: &ToolCtx,
    named_key: &str,
    actions: &[FlowAction],
) -> Result<ResourceProvenance, RuntimeError> {
    let explicit_host = crate::remote_host::remote_host_arg(args);
    if let Some(Value::Str(raw)) = args.named(named_key) {
        if let Ok(Some((host, sid, _))) =
            crate::remote_host::parse_remote_handle(raw, explicit_host.as_deref())
        {
            return provenance_for_remote_host(
                ctx,
                &host,
                Some(format!("{host}:{sid}")),
                None,
                actions,
            );
        }
        if let Some(host) = explicit_host {
            return provenance_for_remote_host(
                ctx,
                &host,
                Some(format!("{host}:{}", raw.trim())),
                None,
                actions,
            );
        }
    } else if let Some(host) = explicit_host {
        return provenance_for_remote_host(
            ctx,
            &host,
            Some(format!("Remote host {host}")),
            None,
            actions,
        );
    }
    let Some(client) = ctx.instance_client()? else {
        return Ok(ResourceProvenance::none());
    };
    let Some(Value::Str(raw)) = args.named(named_key) else {
        return Ok(ResourceProvenance::none());
    };
    let Ok(session_id) = Uuid::parse_str(raw.trim()) else {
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
    use crate::value::ValueJson;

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
        let (
            _dir,
            _host,
            _sess_a,
            _worker_a,
            worker_b,
            broker,
            _client_guard,
            ctx,
            _guard,
            _pa,
            pb,
        ) = build_two_session_fixture(true, TrustConfig::default()).await;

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
            assert_eq!(
                flow_access.target_project_root.as_deref(),
                Some(pb.as_str())
            );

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
    async fn cross_project_prompts_under_eager_ask_and_remembers_target_session_until_revoked() {
        let eager_ask = TrustConfig {
            mode: TrustMode::Eager,
            escalation: crate::trust::EscalationPolicy::Ask,
            ..TrustConfig::default()
        };
        let (_dir, _host, sess_a, _worker_a, worker_b, broker, _client_guard, ctx, _guard, _pa, pb) =
            build_two_session_fixture(false, eager_ask).await;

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
            assert_eq!(
                pending.intent.preview.as_deref(),
                Some("please check build")
            );
            let flow_access = pending.intent.provenance.flow_access.as_ref().unwrap();
            assert!(flow_access.cross_project);
            assert_eq!(
                flow_access.target_project_root.as_deref(),
                Some(pb.as_str())
            );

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
        assert!(
            output
                .invocation_provenance(&out_args, &ctx)
                .unwrap()
                .flow_access
                .is_none()
        );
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
        let (
            _dir,
            _host,
            sess_a,
            _worker_a,
            worker_b,
            broker,
            _client_guard,
            ctx,
            _guard,
            _pa,
            _pb,
        ) = build_two_session_fixture(false, deny_policy).await;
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
            sess_a
                .snapshot()
                .await
                .unwrap()
                .catalog
                .access
                .grants()
                .count(),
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

    #[tokio::test]
    async fn detached_session_reads_succeed_without_attaching_target_owner() {
        use crate::flow_store::access::FlowGrant;
        use crate::flow_store::completion::InvocationResult;
        use crate::flow_store::publication::MessagePublication;
        use crate::message::{Message, MessageOrigin};

        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let root = RuntimeStore::open(&data_dir).unwrap();

        let sess_a_id = Uuid::now_v7();
        let sess_b_id = Uuid::now_v7();
        let seed_host = RuntimeHost::default();
        let sess_b = seed_host
            .attach_session(
                root.create_session(SessionDescriptor {
                    id: sess_b_id,
                    title: "Detached Target".into(),
                    project: None,
                    configuration: Default::default(),
                })
                .unwrap(),
            )
            .unwrap();
        let worker_b = sess_b
            .create_flow(flow_descriptor(sess_b_id))
            .await
            .unwrap();
        let lease_b = start_worker(&worker_b).await;
        let target_b = worker_b.address().clone();
        let mut msg = Message::assistant_text(lease_b.turn.clone(), "detached final answer");
        msg.origin = MessageOrigin::FinalAnswer;
        worker_b
            .request({
                let lease = lease_b.clone();
                move |store| {
                    store.publish_message(MessagePublication {
                        id: Uuid::now_v7(),
                        lease: lease.clone(),
                        run: FlowRunId::new(lease.run.0),
                        context_run: None,
                        message: msg,
                        tool_artifacts: Vec::new(),
                    })?;
                    store.finish_turn(
                        lease,
                        InvocationResult::Returned(
                            crate::flow_store::completion::StoredValue::String("ok".into()),
                        ),
                    )?;
                    Ok(())
                }
            })
            .await
            .unwrap();
        // Shut down seed_host completely so Session B is detached on disk.
        seed_host.shutdown().await.unwrap();

        // New host attaches ONLY Session A via open_session so data_dir is bound on RuntimeHost.
        root.create_session(SessionDescriptor {
            id: sess_a_id,
            title: "Reader".into(),
            project: None,
            configuration: Default::default(),
        })
        .unwrap();
        let host = RuntimeHost::default();
        let sess_a = host.open_session(&data_dir, sess_a_id).await.unwrap();
        let worker_a = sess_a
            .create_flow(flow_descriptor(sess_a_id))
            .await
            .unwrap();
        let lease_a = start_worker(&worker_a).await;
        let grant = FlowGrant {
            id: Uuid::now_v7(),
            grantee: worker_a.address().clone(),
            target: AccessTarget::Session(sess_b_id),
            actions: [FlowAction::Discover, FlowAction::ReadOutput].into(),
        };
        let cursor = sess_a.snapshot().await.unwrap().cursor;
        sess_a.grant_access(cursor, grant).await.unwrap();

        let client = host.bind_invocation(lease_a).await.unwrap();
        // Confirm Session B is NOT attached on host.
        assert!(host.session(sess_b_id).is_err());

        let instances = client.instances_in(sess_b_id, None, 10).await.unwrap();
        assert_eq!(instances.instances.len(), 1);
        let obs = client.observe(target_b.clone()).await.unwrap();
        assert!(!obs.loaded);
        let output = client.read_output(target_b.clone()).await.unwrap();
        assert_eq!(output.len(), 1);
        assert_eq!(
            output[0].publication.message.text_concat(),
            "detached final answer"
        );
        let result = client.read_result(target_b.clone(), None).await.unwrap();
        assert!(result.is_some());
        let (title, _) = client.read_name(target_b.clone()).await.unwrap();
        assert!(!title.is_empty());

        // Reading a detached session never cold-opened an execution owner!
        assert!(host.session(sess_b_id).is_err());
    }

    #[tokio::test]
    async fn target_waker_wakes_detached_target_only_after_authorization() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use crate::flow_store::access::FlowGrant;
        use crate::flow_store::inbox::DeliveryMode;
        use crate::flow_store::outbox::SendStatus;

        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let root = RuntimeStore::open(&data_dir).unwrap();

        let sess_a_id = Uuid::now_v7();
        let sess_b_id = Uuid::now_v7();

        // Seed Session B on disk then detach it.
        let seed_host = RuntimeHost::default();
        let sess_b = seed_host
            .attach_session(
                root.create_session(SessionDescriptor {
                    id: sess_b_id,
                    title: "Sleeping Target".into(),
                    project: None,
                    configuration: Default::default(),
                })
                .unwrap(),
            )
            .unwrap();
        let worker_b = sess_b
            .create_flow(flow_descriptor(sess_b_id))
            .await
            .unwrap();
        let rev = worker_b.state().await.unwrap().revision();
        worker_b
            .transition(rev, FlowTransition::Activated)
            .await
            .unwrap();
        let target_b = worker_b.address().clone();
        seed_host.shutdown().await.unwrap();

        // Live host attaches ONLY Session A and registers a target waker.
        let host = RuntimeHost::default();
        let wake_count = Arc::new(AtomicUsize::new(0));
        {
            let host_clone = host.clone();
            let data_clone = data_dir.clone();
            let count = wake_count.clone();
            host.set_target_waker(Arc::new(move |flow| {
                let host_clone = host_clone.clone();
                let data_clone = data_clone.clone();
                let count = count.clone();
                Box::pin(async move {
                    count.fetch_add(1, Ordering::SeqCst);
                    host_clone
                        .open_session(&data_clone, flow.session_id.0)
                        .await?;
                    let _ = host_clone.flow(&flow).await?;
                    Ok(())
                })
            }));
        }

        let sess_a = host
            .attach_session(
                root.create_session(SessionDescriptor {
                    id: sess_a_id,
                    title: "Caller".into(),
                    project: None,
                    configuration: Default::default(),
                })
                .unwrap(),
            )
            .unwrap();
        let worker_a = sess_a
            .create_flow(flow_descriptor(sess_a_id))
            .await
            .unwrap();
        let lease_a = start_worker(&worker_a).await;
        let client = host.bind_invocation(lease_a).await.unwrap();

        // 1. Unauthorized send MUST fail without waking the detached target!
        let denied = client
            .send(
                target_b.clone(),
                Uuid::now_v7(),
                "unauthorized".into(),
                DeliveryMode::NextTurn,
                None,
            )
            .await;
        assert!(denied.is_err());
        assert_eq!(wake_count.load(Ordering::SeqCst), 0);
        assert!(host.session(sess_b_id).is_err());

        // 2. Grant Send access -> send automatically wakes detached target & delivers!
        let cursor = sess_a.snapshot().await.unwrap().cursor;
        sess_a
            .grant_access(
                cursor,
                FlowGrant {
                    id: Uuid::now_v7(),
                    grantee: worker_a.address().clone(),
                    target: AccessTarget::Session(sess_b_id),
                    actions: [FlowAction::Send].into(),
                },
            )
            .await
            .unwrap();

        let attempt = client
            .send(
                target_b.clone(),
                Uuid::now_v7(),
                "wake up and check tests".into(),
                DeliveryMode::NextTurn,
                None,
            )
            .await
            .unwrap();
        assert!(matches!(attempt.record.status, SendStatus::Accepted { .. }));
        assert!(wake_count.load(Ordering::SeqCst) >= 1);
        assert!(host.session(sess_b_id).is_ok());
    }

    #[tokio::test]
    async fn flow_interject_auto_registers_final_answer_reply_watch_even_on_allow_once() {
        use crate::flow_store::publication::MessagePublication;
        use crate::flow_store::subscription::{FlowEventFilter, SubscriptionStatus};
        use crate::message::{Message, MessageOrigin};

        let (_dir, _host, _sess_a, worker_a, worker_b, broker, _client_guard, ctx, _guard, _, _) =
            build_two_session_fixture(false, TrustConfig::default()).await;
        let handle_b = flow_handle(worker_b.address());
        let interject = FlowInterject;
        let args = ToolArgs {
            positional: vec![],
            named: [
                ("handle".into(), Value::Str(handle_b.clone())),
                ("text".into(), Value::Str("ping with auto watch".into())),
            ]
            .into(),
        };

        let broker_task = {
            let broker = broker.clone();
            let sess_str = worker_a.address().session_id.0.to_string();
            tokio::spawn(async move {
                for _ in 0..50 {
                    let reqs = pending_for_user(&broker, &sess_str);
                    if let Some(req) = reqs.first() {
                        let fa = req
                            .intent
                            .provenance
                            .flow_access
                            .as_ref()
                            .expect("flow_access provenance");
                        assert!(fa.actions.contains(&FlowAction::Send));
                        assert!(fa.actions.contains(&FlowAction::Watch));
                        let op = UserApprovalOperation {
                            id: Uuid::now_v7(),
                            principal: Uuid::now_v7(),
                            selection: UserApprovalSelection::Requests(
                                [(req.request_id.clone(), req.revision)].into(),
                            ),
                            action: PermissionAction::Approve,
                            scope: Some(GrantScope::CurrentCall),
                        };
                        broker
                            .resolve_user_approval(&sess_str, op, |_| Ok(()))
                            .unwrap();
                        return;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                panic!("timed out waiting for cross-project flow.interject approval");
            })
        };

        let outcome = request_approval(
            &ctx,
            "call_interject_watch",
            "flow.interject",
            &args,
            interject.approval_level(&args, &ctx),
            Some(&interject),
        )
        .await;
        broker_task.await.unwrap();
        let ApprovalOutcome::Approve { authorization } = outcome else {
            panic!("expected approval");
        };
        let auth_ctx = ctx.authorized_for(*authorization);
        let res = interject.call(args, &auth_ctx).await.unwrap();
        let json = res.to_json().unwrap();
        assert!(
            json["reply_watcher_id"]
                .as_str()
                .is_some_and(|id| id.starts_with("w_")),
            "expected automatic reply_watcher_id, got {json}"
        );
        // Drop the transient single-call authorization BEFORE target B publishes its FinalAnswer!
        drop(auth_ctx);

        // Verify the one-shot FinalAnswers subscription was registered on A.
        let subs = worker_a.flow_subscriptions().await.unwrap();
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0].subscription.source, *worker_b.address());
        assert_eq!(subs[0].subscription.filter, FlowEventFilter::FinalAnswers);
        assert!(subs[0].subscription.once);
        assert_eq!(subs[0].status, SubscriptionStatus::Active);

        // Target B now publishes its FinalAnswer; A's observer must deliver it back into A's inbox!
        let state_b = worker_b.state().await.unwrap();
        let atman_rt::InstanceState::Open(atman_rt::InstanceActivity::Active(active_b)) =
            state_b.state()
        else {
            panic!("expected worker_b to be active");
        };
        let lease_b = active_b.lease.clone();
        let mut reply = Message::assistant_text(lease_b.turn.clone(), "pong from session B");
        reply.origin = MessageOrigin::FinalAnswer;
        let ctx_b = ToolCtx::default()
            .with_session_messages_handle(Arc::new(std::sync::Mutex::new(Vec::new())));
        worker_b
            .publish_final(
                MessagePublication {
                    id: Uuid::now_v7(),
                    lease: lease_b.clone(),
                    run: lease_b.run.clone(),
                    context_run: None,
                    message: reply,
                    tool_artifacts: Vec::new(),
                },
                ctx_b,
                None,
            )
            .await
            .unwrap();

        // Wait for A's observer to deliver the FinalAnswer and retire the one-shot subscription.
        let mut delivered = false;
        for _ in 0..80 {
            let subs = worker_a.flow_subscriptions().await.unwrap();
            if subs
                .first()
                .is_some_and(|s| s.status == SubscriptionStatus::Matched)
            {
                delivered = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(
            delivered,
            "target B's FinalAnswer should automatically complete A's reply watch"
        );
    }

    #[tokio::test]
    async fn remembering_target_session_on_read_covers_subsequent_interject_and_watch_without_prompting()
     {
        let (_dir, _host, _sess_a, worker_a, worker_b, broker, _client_guard, ctx, _guard, _, _) =
            build_two_session_fixture(false, TrustConfig::default()).await;
        let handle_b = flow_handle(worker_b.address());
        let output_tool = AgentOutput;
        let out_args = ToolArgs {
            positional: vec![],
            named: [("handle".into(), Value::Str(handle_b.clone()))].into(),
        };

        let broker_task = {
            let broker = broker.clone();
            let sess_str = worker_a.address().session_id.0.to_string();
            tokio::spawn(async move {
                for _ in 0..50 {
                    let reqs = pending_for_user(&broker, &sess_str);
                    if let Some(req) = reqs.first() {
                        let op = UserApprovalOperation {
                            id: Uuid::now_v7(),
                            principal: Uuid::now_v7(),
                            selection: UserApprovalSelection::Requests(
                                [(req.request_id.clone(), req.revision)].into(),
                            ),
                            action: PermissionAction::Approve,
                            scope: Some(GrantScope::SessionFlowAccess),
                        };
                        broker
                            .resolve_user_approval(&sess_str, op, |_| Ok(()))
                            .unwrap();
                        return;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                panic!("timed out waiting for initial flow.output approval");
            })
        };

        let first = request_approval(
            &ctx,
            "call_out_1",
            "flow.output",
            &out_args,
            output_tool.approval_level(&out_args, &ctx),
            Some(&output_tool),
        )
        .await;
        broker_task.await.unwrap();
        assert!(matches!(first, ApprovalOutcome::Approve { .. }));

        // Subsequent flow.interject (with automatic reply watch) MUST now require ZERO approvals!
        let interject = FlowInterject;
        let interject_args = ToolArgs {
            positional: vec![],
            named: [
                ("handle".into(), Value::Str(handle_b.clone())),
                ("text".into(), Value::Str("follow-up after remember".into())),
            ]
            .into(),
        };
        let prov = interject
            .invocation_provenance(&interject_args, &ctx)
            .unwrap();
        assert!(
            prov.flow_access.is_none(),
            "remembered target session grant must cover Send + Watch without re-prompting"
        );
        let res = interject.call(interject_args, &ctx).await.unwrap();
        let json = res.to_json().unwrap();
        assert!(json["reply_watcher_id"].as_str().is_some());

        // watch_reply: false skips reply watch registration cleanly.
        let no_watch_args = ToolArgs {
            positional: vec![],
            named: [
                ("handle".into(), Value::Str(handle_b)),
                ("text".into(), Value::Str("fire and forget".into())),
                ("watch_reply".into(), Value::Bool(false)),
            ]
            .into(),
        };
        let res_no_watch = interject.call(no_watch_args, &ctx).await.unwrap();
        assert!(res_no_watch.to_json().unwrap()["reply_watcher_id"].is_null());
    }

    #[tokio::test]
    async fn eager_allow_and_reckless_auto_approve_cross_project_without_prompt_while_explicit_deny_blocks()
     {
        // 1. Eager + Allow auto-approves cross-project flow.interject with a scoped single-call
        //    transient permit (no prompt, no durable SessionAccess mutation).
        for trust in [
            TrustConfig {
                mode: TrustMode::Eager,
                escalation: crate::trust::EscalationPolicy::Allow,
                ..Default::default()
            },
            TrustConfig {
                mode: TrustMode::Reckless,
                ..Default::default()
            },
        ] {
            let (
                _dir,
                _host,
                sess_a,
                _worker_a,
                worker_b,
                broker,
                _client_guard,
                ctx,
                _guard,
                _,
                _,
            ) = build_two_session_fixture(false, trust).await;
            let handle_b = flow_handle(worker_b.address());
            let interject = FlowInterject;
            let args = ToolArgs {
                positional: vec![],
                named: [
                    ("handle".into(), Value::Str(handle_b)),
                    (
                        "text".into(),
                        Value::Str("auto allowed cross-project".into()),
                    ),
                ]
                .into(),
            };
            let outcome = request_approval(
                &ctx,
                "call_auto_cp",
                "flow.interject",
                &args,
                interject.approval_level(&args, &ctx),
                Some(&interject),
            )
            .await;
            let ApprovalOutcome::Approve { authorization } = outcome else {
                panic!("eager+allow / reckless should approve immediately without prompting");
            };
            assert!(pending_for_user(&broker, ctx.session_id.as_deref().unwrap()).is_empty());
            let auth_ctx = ctx.authorized_for(*authorization);
            let res = interject.call(args, &auth_ctx).await.unwrap();
            assert!(
                res.to_json().unwrap()["reply_watcher_id"]
                    .as_str()
                    .is_some()
            );
            assert_eq!(
                sess_a
                    .snapshot()
                    .await
                    .unwrap()
                    .catalog
                    .access
                    .grants()
                    .count(),
                0,
                "auto approval must stay transient and not mutate durable SessionAccess"
            );
        }

        // 2. Explicit cross_project = Deny still blocks even under Eager + Allow.
        let eager_allow_deny_cp = TrustConfig {
            mode: TrustMode::Eager,
            escalation: crate::trust::EscalationPolicy::Allow,
            risks: RiskPolicyConfig {
                eager: RiskPolicyOverrides {
                    cross_project: Some(PolicyAction::Deny),
                    ..Default::default()
                },
            },
            ..Default::default()
        };
        let (_dir, _host, _sess_a, _worker_a, worker_b, broker, _client_guard, ctx, _guard, _, _) =
            build_two_session_fixture(false, eager_allow_deny_cp).await;
        let interject = FlowInterject;
        let args = ToolArgs {
            positional: vec![],
            named: [
                ("handle".into(), Value::Str(flow_handle(worker_b.address()))),
                ("text".into(), Value::Str("blocked by explicit deny".into())),
            ]
            .into(),
        };
        let denied = request_approval(
            &ctx,
            "call_deny_cp",
            "flow.interject",
            &args,
            interject.approval_level(&args, &ctx),
            Some(&interject),
        )
        .await;
        assert!(matches!(denied, ApprovalOutcome::Deny { .. }));
        assert!(pending_for_user(&broker, ctx.session_id.as_deref().unwrap()).is_empty());
    }

    #[tokio::test]
    async fn persistent_memory_history_search_project_and_cross_session_read_count_work() {
        use crate::flow_store::publication::MessagePublication;
        use crate::message::{Message, MessageOrigin};
        use crate::tools::memory::{MemoryHistoryCount, MemoryHistoryRead, MemoryHistorySearch};

        // Two persistent sessions in the SAME project under Eager + Allow.
        let eager_allow = TrustConfig {
            mode: TrustMode::Eager,
            escalation: crate::trust::EscalationPolicy::Allow,
            ..Default::default()
        };
        let (_dir, _host, _sess_a, _worker_a, worker_b, _broker, _client_guard, ctx, _guard, _, _) =
            build_two_session_fixture(true, eager_allow).await;

        // Publish a committed message in session B's persistent FlowStore.
        let state_b = worker_b.state().await.unwrap();
        let atman_rt::InstanceState::Open(atman_rt::InstanceActivity::Active(active_b)) =
            state_b.state()
        else {
            panic!("worker_b must be active");
        };
        let lease_b = active_b.lease.clone();
        let mut msg_b = Message::assistant_text(
            lease_b.turn.clone(),
            "unique_project_needle_42 confirmed in sibling session",
        );
        msg_b.origin = MessageOrigin::FinalAnswer;
        let ctx_b = ToolCtx::default()
            .with_session_messages_handle(Arc::new(std::sync::Mutex::new(Vec::new())));
        worker_b
            .publish_final(
                MessagePublication {
                    id: Uuid::now_v7(),
                    lease: lease_b.clone(),
                    run: lease_b.run.clone(),
                    context_run: None,
                    message: msg_b,
                    tool_artifacts: Vec::new(),
                },
                ctx_b,
                None,
            )
            .await
            .unwrap();

        // 1. memory.history.search(scope: "project") MUST succeed without legacy SQLite index
        //    and find session B's committed message!
        let search = MemoryHistorySearch;
        let search_args = ToolArgs {
            positional: vec![],
            named: [
                (
                    "query".into(),
                    Value::Str("unique_project_needle_42".into()),
                ),
                ("scope".into(), Value::Str("project".into())),
            ]
            .into(),
        };
        let search_res = search
            .call(search_args, &ctx)
            .await
            .expect("project scope search must work on persistent FlowStore")
            .to_json()
            .unwrap();
        assert_eq!(search_res["total"], 1, "{search_res}");
        assert_eq!(
            search_res["hits"][0]["session_id"],
            worker_b.address().session_id.0.to_string()
        );

        // 2. Direct unauthorized memory.history.count(session_id: B) fails closed.
        let count_tool = MemoryHistoryCount;
        let count_args = ToolArgs {
            positional: vec![],
            named: [(
                "session_id".into(),
                Value::Str(worker_b.address().session_id.0.to_string()),
            )]
            .into(),
        };
        assert!(
            count_tool.call(count_args.clone(), &ctx).await.is_err(),
            "reading another session without authorization must fail closed"
        );

        // 3. Through request_approval (Eager + Allow auto-issues transient ReadContext permit),
        //    memory.history.count and memory.history.read return session B's real messages!
        let outcome = request_approval(
            &ctx,
            "call_hist_count",
            count_tool.name(),
            &count_args,
            count_tool.approval_level(&count_args, &ctx),
            Some(&count_tool),
        )
        .await;
        let ApprovalOutcome::Approve { authorization } = outcome else {
            panic!("eager+allow should issue ReadContext transient permit");
        };
        let auth_ctx = ctx.authorized_for(*authorization);
        let count_val = count_tool
            .call(count_args, &auth_ctx)
            .await
            .unwrap()
            .to_json()
            .unwrap();
        assert_eq!(count_val, 1);

        let read_tool = MemoryHistoryRead;
        let read_args = ToolArgs {
            positional: vec![],
            named: [(
                "session_id".into(),
                Value::Str(worker_b.address().session_id.0.to_string()),
            )]
            .into(),
        };
        let read_outcome = request_approval(
            &ctx,
            "call_hist_read",
            read_tool.name(),
            &read_args,
            read_tool.approval_level(&read_args, &ctx),
            Some(&read_tool),
        )
        .await;
        let ApprovalOutcome::Approve { authorization } = read_outcome else {
            panic!("eager+allow should authorize memory.history.read");
        };
        let read_ctx = ctx.authorized_for(*authorization);
        let page = read_tool
            .call(read_args, &read_ctx)
            .await
            .unwrap()
            .to_json()
            .unwrap();
        assert_eq!(page["total"], 1, "{page}");
        let body = serde_json::to_string(&page["items"]).unwrap();
        assert!(body.contains("unique_project_needle_42"), "{body}");
    }

    #[tokio::test]
    async fn cross_host_asks_once_even_under_eager_allow_and_host_add_registers_entry() {
        use crate::tools::hosts::HostAdd;

        let eager_allow = TrustConfig {
            mode: TrustMode::Eager,
            escalation: crate::trust::EscalationPolicy::Allow,
            ..Default::default()
        };
        let (
            dir,
            _host,
            sess_a,
            _worker_a,
            _worker_b,
            broker,
            _client_guard,
            mut ctx,
            _guard,
            _,
            _,
        ) = build_two_session_fixture(true, eager_allow).await;
        let hosts_path = dir.path().join("hosts.toml");
        ctx.remote_hosts_path = Some(hosts_path.clone());

        // 1. `host.add` MUST prompt once even under Eager + Allow (CrossHost default ask-once).
        let add_tool = HostAdd;
        let add_args = ToolArgs {
            positional: vec![],
            named: [
                ("alias".into(), Value::Str("comp".into())),
                ("endpoint".into(), Value::Str("ssh://comp.example".into())),
                ("test_connection".into(), Value::Bool(false)),
            ]
            .into(),
        };
        let broker_task = {
            let broker = broker.clone();
            let sid = ctx.session_id.clone().unwrap();
            tokio::spawn(async move {
                for _ in 0..60 {
                    let pending = pending_for_user(&broker, &sid);
                    if let Some(req) = pending.first() {
                        assert!(req.intent.risks.contains(&RiskKind::CrossHost));
                        let op = UserApprovalOperation {
                            id: Uuid::now_v7(),
                            principal: Uuid::now_v7(),
                            selection: UserApprovalSelection::Requests(
                                [(req.request_id.clone(), req.revision)].into(),
                            ),
                            action: PermissionAction::Approve,
                            scope: Some(GrantScope::CurrentCall),
                        };
                        broker.resolve_user_approval(&sid, op, |_| Ok(())).unwrap();
                        return;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                panic!("host.add should prompt even under eager+allow");
            })
        };
        let outcome = request_approval(
            &ctx,
            "call_host_add",
            add_tool.name(),
            &add_args,
            add_tool.approval_level(&add_args, &ctx),
            Some(&add_tool),
        )
        .await;
        broker_task.await.unwrap();
        assert!(matches!(outcome, ApprovalOutcome::Approve { .. }));
        let res = add_tool
            .call(add_args, &ctx)
            .await
            .unwrap()
            .to_json()
            .unwrap();
        assert_eq!(res["alias"], "comp");
        assert_eq!(res["created"], true);

        // 2. Durable `AllSessions` NEVER covers `RemoteHost("comp")`.
        let client = ctx.instance_client().unwrap().unwrap();
        assert!(!client.allows_scope(
            &AccessTarget::RemoteHost("comp".into()),
            FlowAction::Discover
        ));
        let grant_id = Uuid::now_v7();
        sess_a
            .grant_access(
                sess_a.snapshot().await.unwrap().cursor,
                crate::flow_store::access::FlowGrant {
                    id: grant_id,
                    grantee: client.source().clone(),
                    target: AccessTarget::AllSessions,
                    actions: [FlowAction::Discover, FlowAction::Send, FlowAction::Watch]
                        .into_iter()
                        .collect(),
                },
            )
            .await
            .unwrap();
        assert!(
            !client.allows_scope(
                &AccessTarget::RemoteHost("comp".into()),
                FlowAction::Discover
            ),
            "local AllSessions must never cover RemoteHost"
        );

        // 3. Granting `AccessTarget::RemoteHost("comp")` satisfies subsequent checks with zero prompt.
        let remote_grant = Uuid::now_v7();
        sess_a
            .grant_access(
                sess_a.snapshot().await.unwrap().cursor,
                crate::flow_store::access::FlowGrant {
                    id: remote_grant,
                    grantee: client.source().clone(),
                    target: AccessTarget::RemoteHost("comp".into()),
                    actions: [
                        FlowAction::Discover,
                        FlowAction::ReadOutput,
                        FlowAction::Send,
                        FlowAction::Watch,
                    ]
                    .into_iter()
                    .collect(),
                },
            )
            .await
            .unwrap();
        let prov = provenance_for_remote_host(
            &ctx,
            "comp",
            None,
            None,
            &[FlowAction::Send, FlowAction::Watch],
        )
        .unwrap();
        assert!(
            prov.flow_access.is_none(),
            "remembered RemoteHost grant must clear subsequent prompts"
        );
    }

    #[tokio::test]
    async fn local_flow_open_creates_session_for_directory_reuses_it_and_watches_reply() {
        use crate::flow_store::publication::MessagePublication;
        use crate::flow_store::subscription::SubscriptionStatus;
        use crate::message::{Message, MessageOrigin};
        use crate::tools::flow_open::FlowOpen;

        let eager_allow = TrustConfig {
            mode: TrustMode::Eager,
            escalation: crate::trust::EscalationPolicy::Allow,
            ..Default::default()
        };
        let (dir, host, _sess_a, worker_a, _worker_b, _broker, _client_guard, ctx, _guard, _, _) =
            build_two_session_fixture(true, eager_allow).await;

        let project_c = dir.path().join("project-c");
        std::fs::create_dir_all(&project_c).unwrap();
        let project_c_str = project_c.to_string_lossy().into_owned();

        let open_tool = FlowOpen;
        let args = ToolArgs {
            positional: vec![],
            named: [
                ("project_path".into(), Value::Str(project_c_str.clone())),
                ("title".into(), Value::Str("Project C Worker".into())),
                (
                    "prompt".into(),
                    Value::Str("run checks in project C".into()),
                ),
            ]
            .into(),
        };

        // Eager + Allow approves local cross-project flow.open automatically without prompting.
        let outcome = request_approval(
            &ctx,
            "call_open_local",
            open_tool.name(),
            &args,
            open_tool.approval_level(&args, &ctx),
            Some(&open_tool),
        )
        .await;
        let ApprovalOutcome::Approve { authorization } = outcome else {
            panic!("eager+allow should approve local flow.open immediately");
        };
        let auth_ctx = ctx.authorized_for(*authorization);
        let res = open_tool
            .call(args, &auth_ctx)
            .await
            .unwrap()
            .to_json()
            .unwrap();
        assert_eq!(res["host"], "local");
        assert_eq!(res["created"], true);
        assert_eq!(res["prompt_sent"], true);
        assert!(
            res["reply_watcher_id"]
                .as_str()
                .is_some_and(|s| s.starts_with("w_"))
        );
        let created_sid = Uuid::parse_str(res["session_id"].as_str().unwrap()).unwrap();
        let created_iid = Uuid::parse_str(res["instance_id"].as_str().unwrap()).unwrap();

        // Simulate target C executing and publishing its FinalAnswer -> caller's auto watcher matches!
        let target_ref = FlowRef {
            session_id: created_sid.into(),
            instance_id: atman_rt::FlowInstanceId(created_iid.into()),
        };
        let worker_c = host.flow(&target_ref).await.unwrap();
        let lease_c = start_worker(&worker_c).await;
        let mut reply = Message::assistant_text(lease_c.turn.clone(), "project C checks passed");
        reply.origin = MessageOrigin::FinalAnswer;
        let ctx_c = ToolCtx::default()
            .with_session_messages_handle(Arc::new(std::sync::Mutex::new(Vec::new())));
        worker_c
            .publish_final(
                MessagePublication {
                    id: Uuid::now_v7(),
                    lease: lease_c.clone(),
                    run: lease_c.run.clone(),
                    context_run: None,
                    message: reply,
                    tool_artifacts: Vec::new(),
                },
                ctx_c,
                None,
            )
            .await
            .unwrap();

        let mut matched = false;
        for _ in 0..80 {
            let subs = worker_a.flow_subscriptions().await.unwrap();
            if subs.iter().any(|s| {
                s.subscription.source == target_ref && s.status == SubscriptionStatus::Matched
            }) {
                matched = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(
            matched,
            "newly created local session reply must complete auto reply watcher"
        );

        // Second flow.open on the same project_path reuses the existing session (created: false)!
        let reuse_args = ToolArgs {
            positional: vec![],
            named: [("project_path".into(), Value::Str(project_c_str))].into(),
        };
        let reuse = open_tool
            .call(reuse_args, &ctx)
            .await
            .unwrap()
            .to_json()
            .unwrap();
        assert_eq!(reuse["created"], false);
        assert_eq!(reuse["session_id"], created_sid.to_string());
    }

    #[tokio::test]
    async fn remote_host_end_to_end_asks_once_remembers_host_and_delivers_remote_reply() {
        use crate::tools::flow_list::FlowSessions;
        use crate::tools::flow_open::FlowOpen;
        use crate::tools::hosts::HostAdd;
        use std::sync::atomic::{AtomicBool, Ordering};

        // Spin up a real loopback HTTP JSON-RPC 2.0 mock remote Atman Daemon.
        let existing_sid = Uuid::now_v7();
        let existing_iid = Uuid::now_v7();
        let created_sid_slot = Arc::new(std::sync::Mutex::new(None::<Uuid>));
        let nudged = Arc::new(AtomicBool::new(false));
        let answer_pub_id = Uuid::now_v7();
        let answer_turn_id = Uuid::now_v7();
        let answer_run_id = Uuid::now_v7();

        let created_sid_srv = created_sid_slot.clone();
        let nudged_srv = nudged.clone();
        let app = axum::Router::new().route(
            "/rpc",
            axum::routing::post(move |axum::Json(body): axum::Json<serde_json::Value>| {
                let created_sid_srv = created_sid_srv.clone();
                let nudged_srv = nudged_srv.clone();
                async move {
                    let id = body.get("id").cloned().unwrap_or(serde_json::json!(1));
                    let method = body
                        .get("method")
                        .and_then(|m| m.as_str())
                        .unwrap_or_default();
                    let params = body.get("params").cloned().unwrap_or(serde_json::json!({}));
                    let result = match method {
                        "ping" => serde_json::json!({ "pong": true, "version": "1.27.1" }),
                        "capabilities" => serde_json::json!({ "protocol_revision": 2 }),
                        "host.sessions" => serde_json::json!({
                            "sessions": [{
                                "id": existing_sid,
                                "title": "Remote Existing",
                                "project_root": "/srv/existing",
                                "status": "idle",
                                "first_ts": "2026-12-16T00:00:00Z",
                                "persistent": {
                                    "default_flow": existing_iid,
                                    "flow_count": 1,
                                    "loaded_flows": 0,
                                },
                            }],
                            "next": null,
                            "total": 1,
                        }),
                        "session.create" => {
                            let sid = Uuid::parse_str(
                                params["session_id"].as_str().unwrap(),
                            )
                            .unwrap();
                            *created_sid_srv.lock().unwrap() = Some(sid);
                            serde_json::json!({
                                "session_id": sid,
                                "title": params["title"],
                                "project_root": params["project_root"],
                                "default_flow": null,
                                "flow_count": 0,
                                "catalog": { "journal_id": sid, "sequence": 1, "digest": "abc" },
                            })
                        }
                        "session.bootstrap" => {
                            let sid = Uuid::parse_str(
                                params["session_id"].as_str().unwrap(),
                            )
                            .unwrap();
                            serde_json::json!({
                                "flow": { "session_id": sid, "instance_id": sid },
                                "receipt": { "journal_id": sid, "sequence": 2, "digest": "def" },
                                "acceptance": null,
                            })
                        }
                        "flow.nudge" | "flow.submit" => {
                            nudged_srv.store(true, Ordering::SeqCst);
                            serde_json::json!({
                                "flow": params["flow"],
                                "request_id": params["request_id"],
                                "acceptance": {
                                    "message_id": Uuid::now_v7(),
                                    "receipt": { "journal_id": Uuid::now_v7(), "sequence": 3, "digest": "ghi" },
                                    "disposition": { "state": "queued" },
                                }
                            })
                        }
                        "flow.execution" => serde_json::json!({
                            "flow": params["flow"],
                            "cursor": { "journal_id": Uuid::now_v7(), "sequence": 3, "digest": "ghi" },
                            "revision": 3,
                            "loaded": true,
                            "paused": false,
                            "phase": "idle",
                            "interruption": null,
                            "allowed_actions": [],
                        }),
                        "flow.input_status" => {
                            let flow = params["flow"].clone();
                            serde_json::json!({
                                "flow": flow,
                                "request_id": params["request_id"],
                                "observation": if nudged_srv.load(Ordering::SeqCst) {
                                    serde_json::json!({
                                        "message_id": Uuid::now_v7(),
                                        "accepted": { "journal_id": Uuid::now_v7(), "sequence": 3, "digest": "ghi" },
                                        "observed_receipt": { "journal_id": Uuid::now_v7(), "sequence": 4, "digest": "jkl" },
                                        "input": {
                                            "state": "committed",
                                            "receipt": { "journal_id": Uuid::now_v7(), "sequence": 4, "digest": "jkl" },
                                            "lease": {
                                                "flow": params["flow"],
                                                "turn": answer_turn_id,
                                                "run": answer_run_id,
                                                "epoch": 1,
                                            }
                                        }
                                    })
                                } else {
                                    serde_json::Value::Null
                                }
                            })
                        }
                        "flow.output" => {
                            if nudged_srv.load(Ordering::SeqCst) {
                                serde_json::json!({
                                    "messages": [{
                                        "publication": {
                                            "id": answer_pub_id,
                                            "lease": { "turn": answer_turn_id, "run": answer_run_id, "epoch": 1 },
                                            "run": answer_run_id,
                                            "message": {
                                                "role": "assistant",
                                                "turn_id": answer_turn_id,
                                                "origin": "final_answer",
                                                "parts": [{ "type": "text", "text": "remote build green on comp" }]
                                            }
                                        },
                                        "receipt": { "journal_id": Uuid::now_v7(), "sequence": 5, "digest": "mno" }
                                    }],
                                    "next": answer_pub_id,
                                    "has_more": false,
                                })
                            } else {
                                serde_json::json!({
                                    "messages": [],
                                    "next": null,
                                    "has_more": false,
                                })
                            }
                        }
                        _ => serde_json::json!({}),
                    };
                    axum::Json(serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": result,
                    }))
                }
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let eager_allow = TrustConfig {
            mode: TrustMode::Eager,
            escalation: crate::trust::EscalationPolicy::Allow,
            ..Default::default()
        };
        let (
            dir,
            _host,
            _sess_a,
            worker_a,
            _worker_b,
            broker,
            _client_guard,
            mut ctx,
            _guard,
            _,
            _,
        ) = build_two_session_fixture(true, eager_allow).await;
        ctx.remote_hosts_path = Some(dir.path().join("hosts.toml"));

        // 1. Register remote host via `host.add` (asks once under Eager+Allow, probes loopback mock).
        let add_tool = HostAdd;
        let add_args = ToolArgs {
            positional: vec![],
            named: [
                ("alias".into(), Value::Str("comp".into())),
                ("endpoint".into(), Value::Str(format!("http://{addr}"))),
                ("test_connection".into(), Value::Bool(true)),
            ]
            .into(),
        };
        let approve_add = {
            let broker = broker.clone();
            let sid = ctx.session_id.clone().unwrap();
            tokio::spawn(async move {
                for _ in 0..60 {
                    if let Some(req) = pending_for_user(&broker, &sid).first() {
                        assert!(req.intent.risks.contains(&RiskKind::CrossHost));
                        let op = UserApprovalOperation {
                            id: Uuid::now_v7(),
                            principal: Uuid::now_v7(),
                            selection: UserApprovalSelection::Requests(
                                [(req.request_id.clone(), req.revision)].into(),
                            ),
                            action: PermissionAction::Approve,
                            scope: Some(GrantScope::CurrentCall),
                        };
                        broker.resolve_user_approval(&sid, op, |_| Ok(())).unwrap();
                        return;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                panic!("expected CrossHost prompt for host.add");
            })
        };
        let outcome = request_approval(
            &ctx,
            "call_add_comp",
            add_tool.name(),
            &add_args,
            add_tool.approval_level(&add_args, &ctx),
            Some(&add_tool),
        )
        .await;
        approve_add.await.unwrap();
        assert!(matches!(outcome, ApprovalOutcome::Approve { .. }));
        let add_res = add_tool
            .call(add_args, &ctx)
            .await
            .unwrap()
            .to_json()
            .unwrap();
        assert_eq!(add_res["probe"]["ok"], true, "{add_res}");
        assert_eq!(add_res["probe"]["sessions"], 1, "{add_res}");

        // 2. First cross-Host `flow.sessions(host: "comp")` asks once -> user clicks `Allow host`!
        let sessions_tool = FlowSessions;
        let sess_args = ToolArgs {
            positional: vec![],
            named: [("host".into(), Value::Str("comp".into()))].into(),
        };
        let approve_host = {
            let broker = broker.clone();
            let sid = ctx.session_id.clone().unwrap();
            tokio::spawn(async move {
                for _ in 0..60 {
                    if let Some(req) = pending_for_user(&broker, &sid).first() {
                        assert!(req.intent.risks.contains(&RiskKind::CrossHost));
                        let op = UserApprovalOperation {
                            id: Uuid::now_v7(),
                            principal: Uuid::now_v7(),
                            selection: UserApprovalSelection::Requests(
                                [(req.request_id.clone(), req.revision)].into(),
                            ),
                            action: PermissionAction::Approve,
                            scope: Some(GrantScope::SessionFlowAccess),
                        };
                        broker.resolve_user_approval(&sid, op, |_| Ok(())).unwrap();
                        return;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                panic!("expected CrossHost prompt for first flow.sessions(host: comp)");
            })
        };
        let sess_outcome = request_approval(
            &ctx,
            "call_remote_sessions",
            sessions_tool.name(),
            &sess_args,
            sessions_tool.approval_level(&sess_args, &ctx),
            Some(&sessions_tool),
        )
        .await;
        approve_host.await.unwrap();
        assert!(matches!(sess_outcome, ApprovalOutcome::Approve { .. }));
        let listed = sessions_tool
            .call(sess_args, &ctx)
            .await
            .unwrap()
            .to_json()
            .unwrap();
        assert_eq!(listed["host"], "comp");
        assert_eq!(listed["total"], 1);
        assert_eq!(
            listed["sessions"][0]["handle"],
            format!("comp:{existing_sid}/{existing_iid}")
        );

        // 3. Subsequent `flow.open(host: "comp", project_path: "/srv/trunk", prompt: ...)` needs
        //    ZERO approval prompt, creates new remote session, dispatches prompt, and automatically
        //    delivers the remote FinalAnswer back into local worker_a's durable inbox!
        let open_tool = FlowOpen;
        let open_args = ToolArgs {
            positional: vec![],
            named: [
                ("host".into(), Value::Str("comp".into())),
                ("project_path".into(), Value::Str("/srv/trunk".into())),
                ("prompt".into(), Value::Str("run remote checks".into())),
            ]
            .into(),
        };
        assert!(
            open_tool
                .invocation_provenance(&open_args, &ctx)
                .unwrap()
                .flow_access
                .is_none(),
            "remembered RemoteHost grant must bypass re-prompting on flow.open"
        );
        let opened = open_tool
            .call(open_args, &ctx)
            .await
            .unwrap()
            .to_json()
            .unwrap();
        assert_eq!(opened["host"], "comp");
        assert_eq!(opened["created"], true);
        assert_eq!(opened["prompt_sent"], true);
        assert!(opened["reply_watcher_id"].as_str().is_some());
        let remote_handle = opened["handle"].as_str().unwrap().to_owned();

        // Wait for background remote reply watcher to deliver into worker_a's durable inbox!
        let mut received_reply = false;
        let data_dir = ctx.runtime_data_dir.as_ref().unwrap();
        for _ in 0..40 {
            let page = RuntimeStore::inspect_session(data_dir, worker_a.address().session_id.0)
                .unwrap()
                .inspect_inbox(
                    &worker_a.address().instance_id,
                    crate::flow_store::inbox_view::InboxSide::Received,
                    None,
                    20,
                )
                .unwrap();
            if page
                .items
                .iter()
                .any(|item| format!("{item:?}").contains("remote build green on comp"))
            {
                received_reply = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(
            received_reply,
            "remote reply watcher must deliver remote FinalAnswer into caller's durable inbox"
        );

        // 4. `flow.output(handle: "comp:<sid>/<iid>")` also runs with ZERO prompt!
        let out_tool = AgentOutput;
        let out_args = ToolArgs {
            positional: vec![],
            named: [("handle".into(), Value::Str(remote_handle))].into(),
        };
        assert!(
            out_tool
                .invocation_provenance(&out_args, &ctx)
                .unwrap()
                .flow_access
                .is_none()
        );
        let out_res = out_tool
            .call(out_args, &ctx)
            .await
            .unwrap()
            .to_json()
            .unwrap();
        assert_eq!(out_res["host"], "comp");
        assert!(
            out_res["chunk"]
                .as_str()
                .unwrap()
                .contains("remote build green on comp"),
            "{out_res}"
        );

        server_task.abort();
    }

    #[tokio::test]
    async fn concurrent_dispatch_all_flow_interject_batch_all_three_succeed_under_eager_allow() {
        use crate::flow_store::inbox_view::InboxSide;
        use crate::message::MessagePart;
        use crate::tool::ToolRegistry;
        use crate::tools::dispatch::DispatchAll;
        use crate::value::AtmanPayload;

        // Exact scenario from live concurrency test: same-project target, Eager+Allow,
        // NO durable SessionAccess grant for target B, 3 parallel flow.interject calls
        // dispatched in a single DispatchAll batch.
        let eager_allow = TrustConfig {
            mode: TrustMode::Eager,
            escalation: crate::trust::EscalationPolicy::Allow,
            ..Default::default()
        };
        let (
            _dir,
            _host,
            sess_a,
            _worker_a,
            worker_b,
            _broker,
            _client_guard,
            mut ctx,
            _guard,
            _,
            _,
        ) = build_two_session_fixture(true, eager_allow).await;

        let tool_registry = ToolRegistry::new();
        tool_registry.register(Arc::new(FlowInterject));
        ctx.registry = Some(Arc::new(tool_registry));

        let handle_b = flow_handle(worker_b.address());
        let req_ids = [Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7()];
        let uses = Value::List(
            req_ids
                .iter()
                .enumerate()
                .map(|(i, req_id)| {
                    Value::Struct(vec![
                        ("id".into(), Value::Str(format!("call_batch_{i}"))),
                        ("name".into(), Value::Str("flow.interject".into())),
                        ("intent".into(), Value::Str(format!("Send MSG-{}", i + 3))),
                        (
                            "input".into(),
                            Value::Struct(vec![
                                ("handle".into(), Value::Str(handle_b.clone())),
                                ("text".into(), Value::Str(format!("MSG-{}", i + 3))),
                                ("delivery".into(), Value::Str("next_turn".into())),
                                ("request_id".into(), Value::Str(req_id.to_string())),
                            ]),
                        ),
                    ])
                })
                .collect(),
        );

        let Value::List(results) = DispatchAll
            .call(
                ToolArgs {
                    positional: vec![uses],
                    named: Vec::new(),
                },
                &ctx,
            )
            .await
            .unwrap()
        else {
            panic!("expected DispatchAll result list");
        };
        assert_eq!(results.len(), 3);
        for (i, item) in results.iter().enumerate() {
            let Value::Host(AtmanPayload::Message(msg)) = item else {
                panic!("expected tool_result message at {i}");
            };
            let MessagePart::ToolResult {
                content, is_error, ..
            } = &msg.parts[0]
            else {
                panic!("expected ToolResult part at {i}");
            };
            assert!(
                !*is_error,
                "concurrent flow.interject #{i} must not be rejected: {content}"
            );
            assert!(
                content.contains(&req_ids[i].to_string()),
                "result #{i} should echo request_id: {content}"
            );
        }

        // Verify all 3 messages landed once each in target B's durable inbox, and NO durable
        // grant was persisted or transient permit leaked.
        let data_dir = ctx.runtime_data_dir.as_ref().unwrap();
        let page = RuntimeStore::inspect_session(data_dir, worker_b.address().session_id.0)
            .unwrap()
            .inspect_inbox(
                &worker_b.address().instance_id,
                InboxSide::Received,
                None,
                20,
            )
            .unwrap();
        assert_eq!(
            page.items.len(),
            3,
            "all 3 concurrent messages must be accepted"
        );
        for req_id in &req_ids {
            assert!(
                page.items
                    .iter()
                    .any(|item| format!("{item:?}").contains(&req_id.to_string())),
                "missing accepted envelope for {req_id}"
            );
        }
        assert!(
            sess_a
                .snapshot()
                .await
                .unwrap()
                .catalog
                .access
                .grants()
                .next()
                .is_none(),
            "Eager+Allow single-call permits must not create durable grants"
        );
        let client = ctx.instance_client().unwrap().unwrap();
        assert!(
            !client.allows_scope(
                &AccessTarget::Flow(worker_b.address().clone()),
                FlowAction::Send
            ),
            "all transient permits must drop once DispatchAll finishes"
        );

        // Also verify under Ask mode that holding a live TransientFlowPermit for Call 0
        // NEVER suppresses `invocation_provenance` for a sibling Call 1.
        let permit0 = client
            .issue_transient_flow_permit(
                AccessTarget::Flow(worker_b.address().clone()),
                [FlowAction::Send, FlowAction::Watch].into(),
            )
            .unwrap();
        let sibling_args = ToolArgs {
            positional: vec![],
            named: [
                ("handle".into(), Value::Str(handle_b)),
                ("text".into(), Value::Str("sibling call".into())),
            ]
            .into(),
        };
        let sibling_prov = FlowInterject
            .invocation_provenance(&sibling_args, &ctx)
            .unwrap();
        assert!(
            sibling_prov.flow_access.is_some(),
            "sibling call must still report FlowAccessIntent while another call holds a transient permit"
        );
        assert!(sibling_prov.risks.contains(&RiskKind::CrossSession));
        drop(permit0);
    }

    #[tokio::test]
    async fn busy_target_next_turn_reply_watcher_skips_active_turn_and_delivers_next_turn_answer() {
        use crate::flow_store::inbox_view::InboxSide;
        use crate::flow_store::publication::MessagePublication;
        use crate::flow_store::subscription::{FlowEventFilter, SubscriptionStatus};
        use crate::message::{Message, MessageOrigin, MessagePart};
        use crate::tool::ToolRegistry;
        use crate::tools::dispatch::DispatchAll;
        use crate::value::AtmanPayload;

        let eager_allow = TrustConfig {
            mode: TrustMode::Eager,
            escalation: crate::trust::EscalationPolicy::Allow,
            ..Default::default()
        };
        let (
            _dir,
            _host,
            _sess_a,
            worker_a,
            worker_b,
            _broker,
            _client_guard,
            mut ctx,
            _guard,
            _,
            _,
        ) = build_two_session_fixture(true, eager_allow).await;

        let tool_registry = ToolRegistry::new();
        tool_registry.register(Arc::new(FlowInterject));
        ctx.registry = Some(Arc::new(tool_registry));
        let handle_b = flow_handle(worker_b.address());

        // Start from target B Idle (finish initial fixture turn cleanly).
        let init_lease = match worker_b.state().await.unwrap().state() {
            atman_rt::InstanceState::Open(atman_rt::InstanceActivity::Active(active)) => {
                active.lease.clone()
            }
            other => panic!("expected active initial state, got {other:?}"),
        };
        worker_b
            .transition(
                worker_b.state().await.unwrap().revision(),
                FlowTransition::TurnFinished {
                    lease: init_lease,
                    outcome: atman_rt::TurnOutcome::Completed,
                },
            )
            .await
            .unwrap();

        // 1. Send MSG-1 while target B is Idle -> registers FinalAnswers watcher.
        let req1 = Uuid::now_v7();
        let dispatch_one = |id: &str, text: &str, req: Uuid| {
            Value::List(vec![Value::Struct(vec![
                ("id".into(), Value::Str(id.into())),
                ("name".into(), Value::Str("flow.interject".into())),
                ("intent".into(), Value::Str(text.into())),
                (
                    "input".into(),
                    Value::Struct(vec![
                        ("handle".into(), Value::Str(handle_b.clone())),
                        ("text".into(), Value::Str(text.into())),
                        ("delivery".into(), Value::Str("next_turn".into())),
                        ("request_id".into(), Value::Str(req.to_string())),
                    ]),
                ),
            ])])
        };
        let _ = DispatchAll
            .call(
                ToolArgs {
                    positional: vec![dispatch_one("call_msg1", "MSG-1", req1)],
                    named: Vec::new(),
                },
                &ctx,
            )
            .await
            .unwrap();

        // 2. Target B starts Turn 1 (simulating `sleep 8s` processing MSG-1).
        let lease_t1 = start_worker(&worker_b).await;

        // 3. While Turn 1 is busy, concurrently send MSG-2 & MSG-3 with `delivery: next_turn`.
        let req2 = Uuid::now_v7();
        let req3 = Uuid::now_v7();
        let batch_23 = Value::List(vec![
            Value::Struct(vec![
                ("id".into(), Value::Str("call_msg2".into())),
                ("name".into(), Value::Str("flow.interject".into())),
                ("intent".into(), Value::Str("MSG-2".into())),
                (
                    "input".into(),
                    Value::Struct(vec![
                        ("handle".into(), Value::Str(handle_b.clone())),
                        ("text".into(), Value::Str("MSG-2".into())),
                        ("delivery".into(), Value::Str("next_turn".into())),
                        ("request_id".into(), Value::Str(req2.to_string())),
                    ]),
                ),
            ]),
            Value::Struct(vec![
                ("id".into(), Value::Str("call_msg3".into())),
                ("name".into(), Value::Str("flow.interject".into())),
                ("intent".into(), Value::Str("MSG-3".into())),
                (
                    "input".into(),
                    Value::Struct(vec![
                        ("handle".into(), Value::Str(handle_b.clone())),
                        ("text".into(), Value::Str("MSG-3".into())),
                        ("delivery".into(), Value::Str("next_turn".into())),
                        ("request_id".into(), Value::Str(req3.to_string())),
                    ]),
                ),
            ]),
        ]);
        let Value::List(res_23) = DispatchAll
            .call(
                ToolArgs {
                    positional: vec![batch_23],
                    named: Vec::new(),
                },
                &ctx,
            )
            .await
            .unwrap()
        else {
            panic!("expected results");
        };
        for item in &res_23 {
            let Value::Host(AtmanPayload::Message(msg)) = item else {
                panic!("expected tool message");
            };
            let MessagePart::ToolResult {
                is_error, content, ..
            } = &msg.parts[0]
            else {
                panic!("expected tool result");
            };
            assert!(!*is_error, "busy concurrent send failed: {content}");
        }

        // Verify MSG-1 watcher uses FinalAnswers while MSG-2 & MSG-3 exclude Turn 1!
        let subs = worker_a.flow_subscriptions().await.unwrap();
        assert_eq!(subs.len(), 3);
        let final_count = subs
            .iter()
            .filter(|s| s.subscription.filter == FlowEventFilter::FinalAnswers)
            .count();
        let except_t1_count = subs
            .iter()
            .filter(|s| {
                s.subscription.filter == FlowEventFilter::AnswersExceptTurn(lease_t1.turn.clone())
            })
            .count();
        assert_eq!(final_count, 1, "MSG-1 should use FinalAnswers: {subs:?}");
        assert_eq!(
            except_t1_count, 2,
            "MSG-2 & MSG-3 sent next_turn while T1 is busy must exclude T1: {subs:?}"
        );

        // 4. Turn 1 publishes `ACK MSG-1` and finishes!
        let mut ack1 = Message::assistant_text(lease_t1.turn.clone(), "ACK MSG-1");
        ack1.origin = MessageOrigin::FinalAnswer;
        let ctx_b = ToolCtx::default()
            .with_session_messages_handle(Arc::new(std::sync::Mutex::new(Vec::new())));
        worker_b
            .publish_final(
                MessagePublication {
                    id: Uuid::now_v7(),
                    lease: lease_t1.clone(),
                    run: lease_t1.run.clone(),
                    context_run: None,
                    message: ack1,
                    tool_artifacts: Vec::new(),
                },
                ctx_b.clone(),
                None,
            )
            .await
            .unwrap();
        worker_b
            .transition(
                worker_b.state().await.unwrap().revision(),
                FlowTransition::TurnFinished {
                    lease: lease_t1.clone(),
                    outcome: atman_rt::TurnOutcome::Completed,
                },
            )
            .await
            .unwrap();

        // Wait until MSG-1's watcher matches; MSG-2 & MSG-3 MUST remain Active!
        let mut msg1_matched = false;
        for _ in 0..80 {
            let subs = worker_a.flow_subscriptions().await.unwrap();
            let matched = subs
                .iter()
                .filter(|s| s.status == SubscriptionStatus::Matched)
                .count();
            if matched >= 1 {
                msg1_matched = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(msg1_matched, "MSG-1 watcher must match ACK MSG-1");
        let subs_after_t1 = worker_a.flow_subscriptions().await.unwrap();
        assert_eq!(
            subs_after_t1
                .iter()
                .filter(|s| s.status == SubscriptionStatus::Matched)
                .count(),
            1,
            "only MSG-1 should match T1; MSG-2 & MSG-3 must NOT prematurely match ACK MSG-1"
        );
        assert_eq!(
            subs_after_t1
                .iter()
                .filter(|s| s.status == SubscriptionStatus::Active)
                .count(),
            2,
            "MSG-2 & MSG-3 watchers must remain Active awaiting Turn 2"
        );

        // 5. Idempotent retry of MSG-2 with the SAME request_id now that T1 is finished (B is Idle)
        //    must succeed without conflicting on the recorded AnswersExceptTurn(T1) filter!
        let Value::List(retry_res) = DispatchAll
            .call(
                ToolArgs {
                    positional: vec![dispatch_one("call_msg2_retry", "MSG-2", req2)],
                    named: Vec::new(),
                },
                &ctx,
            )
            .await
            .unwrap()
        else {
            panic!("expected retry result");
        };
        let Value::Host(AtmanPayload::Message(retry_msg)) = &retry_res[0] else {
            panic!("expected tool message");
        };
        let MessagePart::ToolResult {
            is_error, content, ..
        } = &retry_msg.parts[0]
        else {
            panic!("expected tool result");
        };
        assert!(
            !*is_error,
            "idempotent retry of MSG-2 must succeed: {content}"
        );

        // 6. Target B runs Turn 2 (processing [MSG-2, MSG-3]) and publishes `ACK MSG-2\nACK MSG-3`!
        let lease_t2 = start_worker(&worker_b).await;
        let mut ack23 = Message::assistant_text(lease_t2.turn.clone(), "ACK MSG-2\nACK MSG-3");
        ack23.origin = MessageOrigin::FinalAnswer;
        worker_b
            .publish_final(
                MessagePublication {
                    id: Uuid::now_v7(),
                    lease: lease_t2.clone(),
                    run: lease_t2.run.clone(),
                    context_run: None,
                    message: ack23,
                    tool_artifacts: Vec::new(),
                },
                ctx_b,
                None,
            )
            .await
            .unwrap();

        // Wait until all 3 watchers are Matched and BOTH ACK MSG-1 and ACK MSG-2\nACK MSG-3
        // have been delivered to caller A's durable inbox!
        let mut all_matched = false;
        for _ in 0..80 {
            let subs = worker_a.flow_subscriptions().await.unwrap();
            if subs.iter().all(|s| s.status == SubscriptionStatus::Matched) {
                all_matched = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(
            all_matched,
            "MSG-2 & MSG-3 watchers must match Turn 2's ACK MSG-2\\nACK MSG-3"
        );

        let data_dir = ctx.runtime_data_dir.as_ref().unwrap();
        let inbox = RuntimeStore::inspect_session(data_dir, worker_a.address().session_id.0)
            .unwrap()
            .inspect_inbox(
                &worker_a.address().instance_id,
                InboxSide::Received,
                None,
                20,
            )
            .unwrap();
        assert!(
            inbox
                .items
                .iter()
                .any(|item| format!("{item:?}").contains("ACK MSG-1")),
            "caller inbox must contain ACK MSG-1 notification"
        );
        assert!(
            inbox
                .items
                .iter()
                .any(|item| format!("{item:?}").contains("ACK MSG-2")),
            "caller inbox must contain ACK MSG-2/MSG-3 notification from Turn 2"
        );
    }
}
