//! Zero-mock end-to-end integration tests for symmetric cross-Host collaboration.
//!
//! Every test spins up a REAL `atman-daemon` HTTP JSON-RPC 2.0 server (`atman_daemon::http::router`
//! backed by a real `DaemonState`, real `RuntimeHost`, and isolated temp `data_dir`) and drives
//! `atman-runtime` tools (`host.add`, `flow.sessions`, `flow.instances`, `flow.status`,
//! `flow.output`, `flow.open`, `flow.interject`, `memory.history.read/count/search`,
//! `memory.goal.get`) directly against that live server.

use std::sync::Arc;
use std::time::Duration;

use atman_daemon::{
    DaemonState,
    http::{HttpState, router, serve},
    run::RunLauncher,
};
use atman_rt::{FlowInstanceId, RunId, TurnId, TurnLease};
use atman_runtime::{
    approval::{ApprovalOutcome, request_approval},
    config_hub::ConfigHub,
    event::AtmanUuid,
    flow_authority::EffectiveAuthority,
    flow_runtime::{
        FlowWorker,
        host::{RuntimeHost, SessionHandle},
    },
    flow_store::{
        EntrySnapshot, FlowDescriptor, FlowRef, FlowTransition, RuntimeStore, SessionConfiguration,
        SessionDescriptor,
        access::{AccessTarget, FlowAction},
        goal::GoalRequest,
        inbox::SenderIdentity,
        inbox_view::InboxSide,
        launch::{EntryBinding, EntryRequest, EntryStart, LaunchInput},
        publication::MessagePublication,
    },
    memory::goal::GoalEdit,
    message::{Message, MessageOrigin, MessagePart, MessageRole},
    permission::{
        GrantScope, PermissionAction, PermissionBroker, PermissionClientGuard,
        UserApprovalOperation, UserApprovalSelection,
    },
    remote_host::{ConfiguredHostEntry, save_host_entry_at},
    source_program::RevisionBundle,
    storage::ProjectContext,
    tool::{Tool, ToolArgs, ToolCtx, ToolRegistry},
    tools::{
        agent_ctrl::{AgentOutput, AgentStatus, FlowInterject, FlowRegistry},
        dispatch::DispatchAll,
        flow_list::{FlowInstances, FlowSessions},
        flow_open::FlowOpen,
        hosts::HostAdd,
        memory::{MemoryGoalGet, MemoryHistoryCount, MemoryHistoryRead, MemoryHistorySearch},
    },
    trust::{EscalationPolicy, RiskKind, TrustConfig, TrustMode},
    value::{AtmanPayload, AtmanValue as Value, ValueJson},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

struct RealRemoteDaemon {
    _dir: tempfile::TempDir,
    data_dir: std::path::PathBuf,
    config_dir: std::path::PathBuf,
    daemon: Arc<DaemonState>,
    endpoint: String,
    token_env: String,
    shutdown: CancellationToken,
    server: tokio::task::JoinHandle<()>,
}

impl RealRemoteDaemon {
    async fn start(token_env_suffix: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let config_dir = dir.path().join("config");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&config_dir).unwrap();

        let daemon = Arc::new(DaemonState::new(data_dir.clone()));
        daemon.set_launcher(Arc::new(
            RunLauncher::new(dir.path().to_path_buf(), Some(config_dir.clone()), None).unwrap(),
        ));

        let token = format!("test-token-{}", Uuid::now_v7().simple());
        let token_env = format!("ATMAN_TEST_REMOTE_TOKEN_{token_env_suffix}");
        // SAFETY: unique env var name per test; set before starting the HTTP client.
        unsafe {
            std::env::set_var(&token_env, &token);
        }

        let app = router(Arc::new(HttpState {
            daemon: daemon.clone(),
            auth_token: token,
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let shutdown = CancellationToken::new();
        let shutdown_srv = shutdown.clone();
        let server = tokio::spawn(async move {
            let _ = serve(listener, app, shutdown_srv).await;
        });

        Self {
            _dir: dir,
            data_dir,
            config_dir,
            daemon,
            endpoint: format!("http://{addr}"),
            token_env,
            shutdown,
            server,
        }
    }

    async fn shutdown(self) {
        self.shutdown.cancel();
        let _ = self.server.await;
        let _ = self.daemon.shutdown().await;
    }
}

struct LocalCallerFixture {
    _dir: tempfile::TempDir,
    data_dir: std::path::PathBuf,
    hosts_path: std::path::PathBuf,
    _host: RuntimeHost,
    sess_a: SessionHandle,
    worker_a: FlowWorker,
    broker: Arc<PermissionBroker>,
    _client_guard: PermissionClientGuard,
    ctx: ToolCtx,
}

fn flow_descriptor(
    session_id: Uuid,
    instance_id: Option<FlowInstanceId<AtmanUuid>>,
) -> FlowDescriptor {
    FlowDescriptor {
        address: FlowRef {
            session_id: session_id.into(),
            instance_id: instance_id.unwrap_or_else(FlowInstanceId::now),
        },
        creation_request: Uuid::now_v7(),
        created_by: None,
        content: EntrySnapshot {
            name: "main".into(),
            path: "main.at".into(),
            bundle: RevisionBundle {
                entry: "entry:main.at".into(),
                sources: [(
                    "entry:main.at".into(),
                    "flow main(user_message: string) -> string {\n    contract { invocation { user_message: user_message } }\n    when user_message == \"MSG-1\" {\n        sleep(ms: 1500)\n        return final.answer(message: \"ACK MSG-1\")\n    }\n    return final.answer(message: \"ACK \" + user_message)\n}\n".into(),
                )]
                .into(),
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

fn start_store_turn(store: &mut atman_runtime::flow_store::FlowStore) -> TurnLease<AtmanUuid> {
    let rev = store.state().revision();
    let _ = store.transition(rev, FlowTransition::Activated);
    let lease = store
        .state()
        .clone()
        .begin_turn(TurnId::now(), RunId::now())
        .unwrap();
    let rev = store.state().revision();
    store
        .transition(
            rev,
            FlowTransition::TurnStarted {
                turn: lease.turn.clone(),
                run: lease.run.clone(),
            },
        )
        .unwrap();
    lease
}

fn finish_store_turn(
    store: &mut atman_runtime::flow_store::FlowStore,
    lease: TurnLease<AtmanUuid>,
) {
    let rev = store.state().revision();
    store
        .transition(
            rev,
            FlowTransition::TurnFinished {
                lease,
                outcome: atman_rt::TurnOutcome::Completed,
            },
        )
        .unwrap();
}

fn publish_on_store(
    store: &mut atman_runtime::flow_store::FlowStore,
    lease: &TurnLease<AtmanUuid>,
    message: Message,
) {
    store
        .publish_message(MessagePublication {
            id: Uuid::now_v7(),
            lease: lease.clone(),
            run: lease.run.clone(),
            context_run: None,
            message,
            tool_artifacts: Vec::new(),
        })
        .unwrap();
}

async fn build_local_caller(trust: TrustConfig) -> LocalCallerFixture {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let config_dir = dir.path().join("config");
    let project_a = dir.path().join("local-project");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::create_dir_all(&project_a).unwrap();

    let hub = ConfigHub::from_config_dir(&config_dir);
    let proj_a = ProjectContext::resolve(&hub, &project_a, &data_dir).unwrap();
    let root = RuntimeStore::open(&data_dir).unwrap();
    let host = RuntimeHost::default();

    let sess_a_id = Uuid::now_v7();
    let sess_a = host
        .attach_session(
            root.create_session(SessionDescriptor {
                id: sess_a_id,
                title: "Local Caller".into(),
                project: Some(proj_a.clone()),
                configuration: SessionConfiguration::Atman(hub.source()),
            })
            .unwrap(),
        )
        .unwrap();
    let worker_a = sess_a
        .create_flow(flow_descriptor(sess_a_id, None))
        .await
        .unwrap();
    let lease_a = start_worker(&worker_a).await;
    let client = host.bind_invocation(lease_a.clone()).await.unwrap();

    let flow_registry = Arc::new(FlowRegistry::new());
    let authority = EffectiveAuthority::root(&trust, true, Some(proj_a.root().to_path_buf()));
    let identity = flow_registry
        .register_instance(worker_a.address().clone(), lease_a.run.clone(), authority)
        .unwrap();
    let broker = PermissionBroker::shared(flow_registry.clone());
    let client_guard = broker.register_client();

    let hosts_path = dir.path().join("hosts.toml");
    let tool_registry = ToolRegistry::new();
    tool_registry.register(Arc::new(HostAdd));
    tool_registry.register(Arc::new(FlowSessions));
    tool_registry.register(Arc::new(FlowInstances));
    tool_registry.register(Arc::new(AgentStatus));
    tool_registry.register(Arc::new(AgentOutput));
    tool_registry.register(Arc::new(FlowOpen));
    tool_registry.register(Arc::new(FlowInterject));
    tool_registry.register(Arc::new(MemoryHistoryRead));
    tool_registry.register(Arc::new(MemoryHistoryCount));
    tool_registry.register(Arc::new(MemoryHistorySearch));
    tool_registry.register(Arc::new(MemoryGoalGet::default()));

    let mut ctx = ToolCtx::for_project(Some(proj_a)).with_flow_client(client);
    ctx.session_id = Some(identity.session_id.clone());
    ctx.flow_run_id = Some(identity.run_id.clone());
    ctx.flow_identity = Some(identity);
    ctx.flow_registry = Some(flow_registry);
    ctx.registry = Some(Arc::new(tool_registry));
    ctx.permission_broker = Some(broker.clone());
    ctx.trust = Some(trust);
    ctx.runtime_data_dir = Some(data_dir.clone());
    ctx.remote_hosts_path = Some(hosts_path.clone());

    LocalCallerFixture {
        _dir: dir,
        data_dir,
        hosts_path,
        _host: host,
        sess_a,
        worker_a,
        broker,
        _client_guard: client_guard,
        ctx,
    }
}

fn eager_allow_trust() -> TrustConfig {
    TrustConfig {
        mode: TrustMode::Eager,
        escalation: EscalationPolicy::Allow,
        ..Default::default()
    }
}

async fn approve_next_cross_host_prompt(
    broker: Arc<PermissionBroker>,
    session_id: String,
    scope: GrantScope,
    expected_action: Option<FlowAction>,
) {
    for _ in 0..80 {
        let reqs = broker
            .inspect_user_queue(&session_id, 16, |reqs, _| {
                reqs.into_iter().cloned().collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if let Some(req) = reqs.first() {
            assert!(
                req.intent.risks.contains(&RiskKind::CrossHost),
                "expected CrossHost risk, got {:?}",
                req.intent.risks
            );
            if let Some(action) = expected_action {
                let fa = req
                    .intent
                    .provenance
                    .flow_access
                    .as_ref()
                    .expect("expected flow_access provenance");
                assert!(
                    fa.actions.contains(&action),
                    "expected action {action:?} in {:?}",
                    fa.actions
                );
            }
            let op = UserApprovalOperation {
                id: Uuid::now_v7(),
                principal: Uuid::now_v7(),
                selection: UserApprovalSelection::Requests(
                    [(req.request_id.clone(), req.revision)].into(),
                ),
                action: PermissionAction::Approve,
                scope: Some(scope),
            };
            broker
                .resolve_user_approval(&session_id, op, |_| Ok(()))
                .unwrap();
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for CrossHost approval prompt");
}

async fn seed_cold_remote_session(
    data_dir: &std::path::Path,
    config_dir: &std::path::Path,
    session_id: Uuid,
    title: &str,
    project_path: Option<&std::path::Path>,
    with_flow: bool,
) -> (Uuid, Option<FlowInstanceId<AtmanUuid>>) {
    let root = RuntimeStore::open(data_dir).unwrap();
    let hub = ConfigHub::from_config_dir(config_dir);
    let project = project_path.map(|p| {
        std::fs::create_dir_all(p).unwrap();
        ProjectContext::resolve(&hub, p, data_dir).unwrap()
    });
    let seed_host = RuntimeHost::default();
    let sess = seed_host
        .attach_session(
            root.create_session(SessionDescriptor {
                id: session_id,
                title: title.into(),
                project,
                configuration: SessionConfiguration::Atman(hub.source()),
            })
            .unwrap(),
        )
        .unwrap();
    let flow_id = if with_flow {
        let fid = FlowInstanceId(session_id.into());
        let worker = sess
            .create_flow(flow_descriptor(session_id, Some(fid.clone())))
            .await
            .unwrap();
        let rev = worker.state().await.unwrap().revision();
        let _ = worker.transition(rev, FlowTransition::Activated).await;
        let snap = sess.snapshot().await.unwrap();
        let _ = sess.select_default(snap.cursor, fid.clone()).await;
        Some(fid)
    } else {
        None
    };
    seed_host.shutdown().await.unwrap();
    (session_id, flow_id)
}

async fn register_and_remember_peer(
    local: &LocalCallerFixture,
    remote: &RealRemoteDaemon,
    alias: &str,
) {
    save_host_entry_at(
        &local.hosts_path,
        ConfiguredHostEntry {
            alias: alias.into(),
            endpoint: remote.endpoint.clone(),
            token_env: remote.token_env.clone(),
            ..Default::default()
        },
        true,
    )
    .unwrap();
    let sess_args = ToolArgs {
        positional: vec![],
        named: [("host".into(), Value::Str(alias.into()))].into(),
    };
    let approver = tokio::spawn(approve_next_cross_host_prompt(
        local.broker.clone(),
        local.ctx.session_id.clone().unwrap(),
        GrantScope::SessionFlowAccess,
        Some(FlowAction::Discover),
    ));
    let outcome = request_approval(
        &local.ctx,
        "call_remember_peer",
        FlowSessions.name(),
        &sess_args,
        FlowSessions.approval_level(&sess_args, &local.ctx),
        Some(&FlowSessions),
    )
    .await;
    approver.await.unwrap();
    assert!(matches!(outcome, ApprovalOutcome::Approve { .. }));
}

/// `host.add` asks once even under `Eager+Allow`, probes REAL daemon, remembers `RemoteHost`
/// via `Allow host`, and revoking immediately restores prompting.
#[tokio::test]
async fn real_daemon_host_add_ask_once_remember_and_revoke() {
    let remote = RealRemoteDaemon::start("auth").await;
    let local = build_local_caller(eager_allow_trust()).await;

    let proj = remote._dir.path().join("srv-app");
    seed_cold_remote_session(
        &remote.data_dir,
        &remote.config_dir,
        Uuid::now_v7(),
        "Existing Server Session",
        Some(&proj),
        true,
    )
    .await;

    // 1. `host.add` with `test_connection: true` asks once even under Eager+Allow!
    let add_args = ToolArgs {
        positional: vec![],
        named: [
            ("alias".into(), Value::Str("peer".into())),
            ("endpoint".into(), Value::Str(remote.endpoint.clone())),
            ("token_env".into(), Value::Str(remote.token_env.clone())),
            ("test_connection".into(), Value::Bool(true)),
        ]
        .into(),
    };
    let approver = tokio::spawn(approve_next_cross_host_prompt(
        local.broker.clone(),
        local.ctx.session_id.clone().unwrap(),
        GrantScope::CurrentCall,
        None,
    ));
    let outcome = request_approval(
        &local.ctx,
        "call_host_add",
        HostAdd.name(),
        &add_args,
        HostAdd.approval_level(&add_args, &local.ctx),
        Some(&HostAdd),
    )
    .await;
    approver.await.unwrap();
    assert!(matches!(outcome, ApprovalOutcome::Approve { .. }));

    let add_res = HostAdd
        .call(add_args, &local.ctx)
        .await
        .unwrap()
        .to_json()
        .unwrap();
    assert_eq!(add_res["probe"]["ok"], true, "{add_res}");
    assert_eq!(add_res["probe"]["sessions"], 1, "{add_res}");
    assert!(add_res["probe"]["protocol_revision"].as_u64().is_some());

    // 2. First `flow.sessions(host: "peer")` prompts -> user clicks `Allow host`!
    let sess_args = ToolArgs {
        positional: vec![],
        named: [("host".into(), Value::Str("peer".into()))].into(),
    };
    let approver = tokio::spawn(approve_next_cross_host_prompt(
        local.broker.clone(),
        local.ctx.session_id.clone().unwrap(),
        GrantScope::SessionFlowAccess,
        Some(FlowAction::Discover),
    ));
    let outcome = request_approval(
        &local.ctx,
        "call_sessions_first",
        FlowSessions.name(),
        &sess_args,
        FlowSessions.approval_level(&sess_args, &local.ctx),
        Some(&FlowSessions),
    )
    .await;
    approver.await.unwrap();
    assert!(matches!(outcome, ApprovalOutcome::Approve { .. }));

    let listed = FlowSessions
        .call(sess_args.clone(), &local.ctx)
        .await
        .unwrap()
        .to_json()
        .unwrap();
    assert_eq!(listed["host"], "peer");
    assert_eq!(listed["total"], 1);
    assert!(
        listed["sessions"][0]["handle"]
            .as_str()
            .unwrap()
            .contains('/'),
        "real persistent.default_flow must produce `<host>:<sid>/<iid>` handle: {listed}"
    );

    // 3. Subsequent calls require ZERO prompt while grant is active.
    assert!(
        FlowSessions
            .invocation_provenance(&sess_args, &local.ctx)
            .unwrap()
            .flow_access
            .is_none()
    );

    // 4. Revoking the RemoteHost grant in SessionAccess immediately restores prompting!
    let snap = local.sess_a.snapshot().await.unwrap();
    let grant_id = snap
        .catalog
        .access
        .grants()
        .find(|g| !g.revoked && g.grant.target == AccessTarget::RemoteHost("peer".into()))
        .expect("RemoteHost durable grant")
        .grant
        .id;
    local
        .sess_a
        .revoke_access(snap.cursor, grant_id)
        .await
        .unwrap();
    let after_revoke = FlowSessions
        .invocation_provenance(&sess_args, &local.ctx)
        .unwrap();
    assert!(after_revoke.flow_access.is_some());
    assert!(after_revoke.risks.contains(&RiskKind::CrossHost));

    remote.shutdown().await;
}

/// Pagination beyond 50 sessions (`before` / `next_cursor` / real `total`) and cross-page
/// `flow.open` reuse + brand-new remote session creation on REAL daemon.
#[tokio::test]
async fn real_daemon_pagination_beyond_50_sessions_and_cross_page_flow_open() {
    let remote = RealRemoteDaemon::start("pagination").await;
    let local = build_local_caller(eager_allow_trust()).await;

    // Seed 55 real persistent sessions. Place `/deep-project` as session #0 (oldest -> page 2!).
    let deep_project = remote._dir.path().join("deep-project");
    std::fs::create_dir_all(&deep_project).unwrap();
    let deep_project_canonical = std::fs::canonicalize(&deep_project)
        .unwrap()
        .to_string_lossy()
        .into_owned();

    let mut seeded_ids = Vec::with_capacity(55);
    let mut deep_sid = Uuid::nil();
    for i in 0..55usize {
        let sid =
            Uuid::from_u128(0x0190_0000_0000_7000_8000_0000_0000_0001u128 + (i as u128) * 100);
        let proj = if i == 0 {
            deep_sid = sid;
            Some(deep_project.as_path())
        } else {
            None
        };
        seed_cold_remote_session(
            &remote.data_dir,
            &remote.config_dir,
            sid,
            &format!("Session #{i}"),
            proj,
            true,
        )
        .await;
        seeded_ids.push(sid.to_string());
    }

    register_and_remember_peer(&local, &remote, "peer").await;

    // Page 1: 50 sessions, total = 55, non-null next_cursor.
    let page1 = FlowSessions
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("host".into(), Value::Str("peer".into())),
                    ("limit".into(), Value::Int(50)),
                ]
                .into(),
            },
            &local.ctx,
        )
        .await
        .unwrap()
        .to_json()
        .unwrap();
    assert_eq!(page1["total"], 55, "{page1}");
    let list1 = page1["sessions"].as_array().unwrap();
    assert_eq!(list1.len(), 50);
    let cursor1 = page1["next_cursor"]
        .as_str()
        .expect("page 1 of 55 must return next_cursor")
        .to_owned();
    for entry in list1 {
        let handle = entry["handle"].as_str().unwrap();
        assert!(
            handle.starts_with("peer:") && handle.contains('/'),
            "expected peer:<sid>/<iid>, got {handle}"
        );
    }

    // Page 2: remaining 5 sessions, next_cursor == null, zero duplicates/gaps.
    let page2 = FlowSessions
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("host".into(), Value::Str("peer".into())),
                    ("before".into(), Value::Str(cursor1)),
                    ("limit".into(), Value::Int(50)),
                ]
                .into(),
            },
            &local.ctx,
        )
        .await
        .unwrap()
        .to_json()
        .unwrap();
    assert_eq!(page2["total"], 55);
    let list2 = page2["sessions"].as_array().unwrap();
    assert_eq!(list2.len(), 5);
    assert!(page2["next_cursor"].is_null());

    let mut seen: std::collections::BTreeSet<String> = list1
        .iter()
        .chain(list2.iter())
        .map(|s| s["session_id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        seen.len(),
        55,
        "all 55 unique sessions must be returned across 2 pages"
    );
    for id in &seeded_ids {
        assert!(seen.remove(id), "missing session {id}");
    }

    // `flow.open` on `/deep-project` (which is on PAGE 2!) MUST find & reuse it (`created: false`).
    let reopened = FlowOpen
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("host".into(), Value::Str("peer".into())),
                    ("project_path".into(), Value::Str(deep_project_canonical)),
                ]
                .into(),
            },
            &local.ctx,
        )
        .await
        .unwrap()
        .to_json()
        .unwrap();
    assert_eq!(
        reopened["created"], false,
        "must reuse page-2 session: {reopened}"
    );
    assert_eq!(reopened["session_id"], deep_sid.to_string());

    // `flow.open` on a brand-new directory creates & bootstraps a new remote session (`created: true`).
    let brand_new = remote._dir.path().join("brand-new-repo");
    std::fs::create_dir_all(&brand_new).unwrap();
    let created = FlowOpen
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("host".into(), Value::Str("peer".into())),
                    (
                        "project_path".into(),
                        Value::Str(brand_new.to_string_lossy().into_owned()),
                    ),
                    ("title".into(), Value::Str("Brand New Remote".into())),
                ]
                .into(),
            },
            &local.ctx,
        )
        .await
        .unwrap()
        .to_json()
        .unwrap();
    assert_eq!(created["created"], true, "{created}");
    assert_eq!(created["host"], "peer");
    assert!(created["handle"].as_str().unwrap().contains('/'));

    remote.shutdown().await;
}

/// Cold/detached read-only invariant (ZERO execution owner creation on remote daemon!)
/// across ALL 8 read-only tools: `flow.sessions`, `flow.instances`, `flow.status`, `flow.output`,
/// `memory.history.count`, `memory.history.read` (>32 items across pages!), `memory.history.search`
/// (`session` / `project` / `host`), and `memory.goal.get` — plus `ReadContext` permission separation!
#[tokio::test]
async fn real_daemon_cold_readonly_parity_history_search_goal_and_read_context_gate() {
    let remote = RealRemoteDaemon::start("readonly").await;
    let local = build_local_caller(eager_allow_trust()).await;

    let proj_alpha = remote._dir.path().join("proj-alpha");
    let proj_beta = remote._dir.path().join("proj-beta");
    std::fs::create_dir_all(&proj_alpha).unwrap();
    std::fs::create_dir_all(&proj_beta).unwrap();

    let hub = ConfigHub::from_config_dir(&remote.config_dir);
    let ctx_alpha = ProjectContext::resolve(&hub, &proj_alpha, &remote.data_dir).unwrap();
    let ctx_beta = ProjectContext::resolve(&hub, &proj_beta, &remote.data_dir).unwrap();

    // Seed 3 sessions directly into FlowStore on disk so remote daemon starts 100% COLD!
    let sid_main = Uuid::now_v7();
    let sid_sibling = Uuid::now_v7();
    let sid_other = Uuid::now_v7();
    let main_flow_id = FlowInstanceId(sid_main.into());
    {
        let root = RuntimeStore::open(&remote.data_dir).unwrap();
        let host_gen = Uuid::now_v7();

        // Main session: 20 user + 20 assistant turns = 40 messages (>32-item conversation page!),
        // 2 public FinalAnswers, and a Goal!
        let mut s_main = root
            .create_session(SessionDescriptor {
                id: sid_main,
                title: "Alpha Main".into(),
                project: Some(ctx_alpha.clone()),
                configuration: SessionConfiguration::Atman(hub.source()),
            })
            .unwrap();
        let mut f_main = s_main
            .create_flow(flow_descriptor(sid_main, Some(main_flow_id.clone())))
            .unwrap();
        let cursor = s_main.cursor().clone();
        s_main
            .select_default(&cursor, main_flow_id.clone())
            .unwrap();

        for turn_idx in 1..=20usize {
            let lease = start_store_turn(&mut f_main);
            let user_text = if turn_idx == 1 {
                "Turn 1 alpha-needle question".to_owned()
            } else {
                format!("Turn {turn_idx} user message")
            };
            publish_on_store(
                &mut f_main,
                &lease,
                Message::user_text(lease.turn.clone(), user_text),
            );

            let asst_text = match turn_idx {
                1 => "First remote answer".to_owned(),
                20 => "Second remote answer".to_owned(),
                n => format!("Turn {n} assistant reply"),
            };
            let mut asst_msg = Message::assistant_text(lease.turn.clone(), asst_text);
            if turn_idx == 1 || turn_idx == 20 {
                asst_msg.origin = MessageOrigin::FinalAnswer;
            }
            publish_on_store(&mut f_main, &lease, asst_msg);
            finish_store_turn(&mut f_main, lease);
        }

        // Attach a committed Goal to f_main!
        let goal_req = GoalRequest {
            id: Uuid::now_v7(),
            sender: SenderIdentity::Host(host_gen),
            expected: None,
            expected_head: None,
            edit: GoalEdit::Set {
                text: "Ship cross-host parity".into(),
                replace_completed: false,
            },
            start_turn: false,
        };
        f_main.edit_goal(goal_req, |_| Ok(())).unwrap();

        // Sibling session in SAME project (`proj-alpha`) with `project-shared-needle`.
        let mut s_sib = root
            .create_session(SessionDescriptor {
                id: sid_sibling,
                title: "Alpha Sibling".into(),
                project: Some(ctx_alpha),
                configuration: SessionConfiguration::Atman(hub.source()),
            })
            .unwrap();
        let sib_fid = FlowInstanceId(sid_sibling.into());
        let mut f_sib = s_sib
            .create_flow(flow_descriptor(sid_sibling, Some(sib_fid.clone())))
            .unwrap();
        let lease_sib = start_store_turn(&mut f_sib);
        let mut msg_sib = Message::assistant_text(
            lease_sib.turn.clone(),
            "Sibling note containing project-shared-needle",
        );
        msg_sib.origin = MessageOrigin::FinalAnswer;
        publish_on_store(&mut f_sib, &lease_sib, msg_sib);
        finish_store_turn(&mut f_sib, lease_sib);
        let cursor = s_sib.cursor().clone();
        s_sib.select_default(&cursor, sib_fid).unwrap();

        // Unrelated project (`proj-beta`) session with `host-wide-needle`.
        let mut s_other = root
            .create_session(SessionDescriptor {
                id: sid_other,
                title: "Beta Other".into(),
                project: Some(ctx_beta),
                configuration: SessionConfiguration::Atman(hub.source()),
            })
            .unwrap();
        let other_fid = FlowInstanceId(sid_other.into());
        let mut f_other = s_other
            .create_flow(flow_descriptor(sid_other, Some(other_fid.clone())))
            .unwrap();
        let lease_other = start_store_turn(&mut f_other);
        let mut msg_other = Message::assistant_text(
            lease_other.turn.clone(),
            "Beta repo note containing host-wide-needle",
        );
        msg_other.origin = MessageOrigin::FinalAnswer;
        publish_on_store(&mut f_other, &lease_other, msg_other);
        finish_store_turn(&mut f_other, lease_other);
        let cursor = s_other.cursor().clone();
        s_other.select_default(&cursor, other_fid).unwrap();
    }

    // Verify remote daemon starts completely cold (0 attached execution owners).
    assert!(remote.daemon.runtime_host().sessions().is_empty());

    // Remember collaboration `[Discover, ReadOutput, Send, Watch]` via `flow.sessions`.
    register_and_remember_peer(&local, &remote, "peer").await;

    // 1. `flow.instances(host: "peer", session_id: sid_main)`
    let instances = FlowInstances
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("host".into(), Value::Str("peer".into())),
                    ("session_id".into(), Value::Str(sid_main.to_string())),
                ]
                .into(),
            },
            &local.ctx,
        )
        .await
        .unwrap()
        .to_json()
        .unwrap();
    assert_eq!(instances["host"], "peer");
    assert_eq!(instances["instances"].as_array().unwrap().len(), 1);
    assert_eq!(instances["default_flow"], main_flow_id.0.0.to_string());

    // 2. `flow.status(handle: "peer:<sid_main>")` — read-only, shows detached & loaded == false!
    let status = AgentStatus
        .call(
            ToolArgs {
                positional: vec![],
                named: [("handle".into(), Value::Str(format!("peer:{sid_main}")))].into(),
            },
            &local.ctx,
        )
        .await
        .unwrap()
        .to_json()
        .unwrap();
    assert_eq!(status["host"], "peer");
    assert_eq!(status["loaded"], false, "{status}");
    assert_eq!(status["status"], "detached", "{status}");

    // 3. `flow.output(handle: "peer:<sid_main>")` — decodes REAL PublishedMessage parts!
    let output = AgentOutput
        .call(
            ToolArgs {
                positional: vec![],
                named: [("handle".into(), Value::Str(format!("peer:{sid_main}")))].into(),
            },
            &local.ctx,
        )
        .await
        .unwrap()
        .to_json()
        .unwrap();
    assert_eq!(output["host"], "peer");
    assert_eq!(
        output["chunk"].as_str().unwrap(),
        "First remote answer\nSecond remote answer",
        "must decode real PublishedMessage.publication.message.parts, not raw JSON: {output}"
    );

    // 4. `memory.history.read` MUST STILL PROMPT ONCE for `ReadContext` even after
    //    `Allow host` on `flow.sessions`!
    let read_args = ToolArgs {
        positional: vec![],
        named: [
            ("host".into(), Value::Str("peer".into())),
            ("session_id".into(), Value::Str(sid_main.to_string())),
            ("offset".into(), Value::Int(1)),
            ("limit".into(), Value::Int(50)),
        ]
        .into(),
    };
    let prov = MemoryHistoryRead
        .invocation_provenance(&read_args, &local.ctx)
        .unwrap();
    assert!(
        prov.flow_access
            .as_ref()
            .is_some_and(|fa| fa.actions.contains(&FlowAction::ReadContext)),
        "collaboration grant must NOT silently unlock ReadContext: {prov:?}"
    );
    let approver = tokio::spawn(approve_next_cross_host_prompt(
        local.broker.clone(),
        local.ctx.session_id.clone().unwrap(),
        GrantScope::SessionFlowAccess,
        Some(FlowAction::ReadContext),
    ));
    let outcome = request_approval(
        &local.ctx,
        "call_remote_history_read",
        MemoryHistoryRead.name(),
        &read_args,
        MemoryHistoryRead.approval_level(&read_args, &local.ctx),
        Some(&MemoryHistoryRead),
    )
    .await;
    approver.await.unwrap();
    assert!(matches!(outcome, ApprovalOutcome::Approve { .. }));

    // 5. `memory.history.read` across >32-item conversation (40 messages across 2 pages!)
    let Value::Struct(read_fields) = MemoryHistoryRead.call(read_args, &local.ctx).await.unwrap()
    else {
        panic!("expected Struct from memory.history.read");
    };
    let total_val = read_fields
        .iter()
        .find(|(k, _)| k == "total")
        .map(|(_, v)| v.clone());
    assert!(
        matches!(total_val, Some(Value::Int(40))),
        "must paginate past 32-item page cap: {total_val:?}"
    );
    let Some(Value::List(items)) = read_fields
        .iter()
        .find(|(k, _)| k == "items")
        .map(|(_, v)| v.clone())
    else {
        panic!("missing items");
    };
    assert_eq!(items.len(), 40);
    let first_msg = match &items[0] {
        Value::Host(AtmanPayload::Message(m)) => m,
        other => panic!("expected Message, got {other:?}"),
    };
    let last_msg = match &items[39] {
        Value::Host(AtmanPayload::Message(m)) => m,
        other => panic!("expected Message, got {other:?}"),
    };
    assert_eq!(first_msg.role, MessageRole::User);
    assert!(first_msg.text_concat().contains("alpha-needle"));
    assert_eq!(last_msg.role, MessageRole::Assistant);
    assert!(last_msg.text_concat().contains("Second remote answer"));

    // 6. `memory.history.count` (all + role_filter: "user") — ZERO extra prompt now!
    let count_all = MemoryHistoryCount
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("host".into(), Value::Str("peer".into())),
                    ("session_id".into(), Value::Str(sid_main.to_string())),
                ]
                .into(),
            },
            &local.ctx,
        )
        .await
        .unwrap();
    assert!(matches!(count_all, Value::Int(40)), "{count_all:?}");

    let count_users = MemoryHistoryCount
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("host".into(), Value::Str("peer".into())),
                    ("session_id".into(), Value::Str(sid_main.to_string())),
                    ("role_filter".into(), Value::Str("user".into())),
                ]
                .into(),
            },
            &local.ctx,
        )
        .await
        .unwrap();
    assert!(matches!(count_users, Value::Int(20)), "{count_users:?}");

    // 7. `memory.history.search` across session / project / host scopes — ZERO extra prompt!
    let search_session = MemoryHistorySearch
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("host".into(), Value::Str("peer".into())),
                    ("session_id".into(), Value::Str(sid_main.to_string())),
                    ("scope".into(), Value::Str("session".into())),
                    ("query".into(), Value::Str("alpha-needle".into())),
                ]
                .into(),
            },
            &local.ctx,
        )
        .await
        .unwrap()
        .to_json()
        .unwrap();
    assert!(
        search_session["total"].as_u64().unwrap() >= 1,
        "remote session search failed: {search_session}"
    );

    let search_project = MemoryHistorySearch
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("host".into(), Value::Str("peer".into())),
                    ("session_id".into(), Value::Str(sid_main.to_string())),
                    ("scope".into(), Value::Str("project".into())),
                    ("query".into(), Value::Str("project-shared-needle".into())),
                ]
                .into(),
            },
            &local.ctx,
        )
        .await
        .unwrap()
        .to_json()
        .unwrap();
    assert!(
        search_project["total"].as_u64().unwrap() >= 1,
        "remote project search must find sibling session: {search_project}"
    );

    let search_host = MemoryHistorySearch
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("host".into(), Value::Str("peer".into())),
                    ("scope".into(), Value::Str("host".into())),
                    ("query".into(), Value::Str("host-wide-needle".into())),
                ]
                .into(),
            },
            &local.ctx,
        )
        .await
        .unwrap()
        .to_json()
        .unwrap();
    assert!(
        search_host["total"].as_u64().unwrap() >= 1,
        "remote host search must find unrelated project session: {search_host}"
    );

    // 8. `memory.goal.get(target_handle: "peer:<sid_main>")` — read-only via `flow.overview`!
    let goal = MemoryGoalGet::default()
        .call(
            ToolArgs {
                positional: vec![],
                named: [(
                    "target_handle".into(),
                    Value::Str(format!("peer:{sid_main}")),
                )]
                .into(),
            },
            &local.ctx,
        )
        .await
        .unwrap()
        .to_json()
        .unwrap();
    assert_eq!(
        goal["goal"]["objective"], "Ship cross-host parity",
        "remote goal overview mismatch: {goal}"
    );
    assert_eq!(goal["goal"]["status"], "active");
    assert_eq!(goal["flow"]["loaded"], false);
    assert_eq!(goal["flow"]["status"], "detached");

    // CRITICAL INVARIANT: NONE of the 8 read-only remote calls attached an execution owner!
    assert!(
        remote.daemon.runtime_host().sessions().is_empty(),
        "read-only remote calls must NEVER open execution owners; attached: {:?}",
        remote.daemon.runtime_host().sessions()
    );

    remote.shutdown().await;
}

/// Concurrent 3-message `DispatchAll` batch to a BUSY remote flow on a REAL daemon +
/// causal `flow.input_status` reply watcher (skips Turn 1's `ACK MSG-1`, delivers Turn 2's
/// `ACK MSG-2/3/4` into local caller's durable inbox!).
#[tokio::test]
async fn real_daemon_concurrent_interject_batch_and_busy_target_causal_reply_watcher() {
    let remote = RealRemoteDaemon::start("concurrent").await;
    let local = build_local_caller(eager_allow_trust()).await;

    // Attach a LIVE busy session directly inside the real remote daemon's RuntimeHost running Turn 1!
    let remote_sid = Uuid::now_v7();
    let remote_fid = FlowInstanceId(remote_sid.into());
    let hub = ConfigHub::from_config_dir(&remote.config_dir);
    let root = RuntimeStore::open(&remote.data_dir).unwrap();
    let remote_sess = remote
        .daemon
        .runtime_host()
        .attach_session(
            root.create_session(SessionDescriptor {
                id: remote_sid,
                title: "Busy Remote Target".into(),
                project: None,
                configuration: SessionConfiguration::Atman(hub.source()),
            })
            .unwrap(),
        )
        .unwrap();
    let desc = flow_descriptor(remote_sid, Some(remote_fid.clone()));
    let launch_id = desc.creation_request;
    let launched = remote
        .daemon
        .runtime_host()
        .launch_flow(
            desc,
            LaunchInput {
                name: None,
                display_label: None,
                scope: None,
                workspace: None,
                initial_goal: None,
                execution: Some(EntryBinding {
                    user_routes: false,
                    session_start: false,
                    first_turn: TurnId(launch_id.into()),
                    first_run: RunId(launch_id.into()),
                    authority: EffectiveAuthority::root(&TrustConfig::default(), false, None),
                }),
                request: EntryRequest {
                    request_id: launch_id,
                    sender: SenderIdentity::Host(Uuid::now_v7()),
                    recipient: FlowRef {
                        session_id: remote_sid.into(),
                        instance_id: remote_fid.clone(),
                    },
                    arguments: Default::default(),
                    invocation: Default::default(),
                    start: EntryStart::Waiting,
                },
                inherited_outputs: vec![],
                continued_from: None,
                inherited_context: vec![],
                result_route: None,
            },
            |_, _| Ok(()),
        )
        .await
        .unwrap();
    let remote_worker = launched.worker;
    let snap = remote_sess.snapshot().await.unwrap();
    remote_sess
        .select_default(snap.cursor, remote_fid.clone())
        .await
        .unwrap();
    drop(remote_worker);
    drop(remote_sess);

    register_and_remember_peer(&local, &remote, "peer").await;

    // Step 1: Send MSG-1 (`watch_reply: false`) so the REAL remote Atman VM enters Turn 1 and
    // sleeps for 1200ms before publishing `ACK MSG-1`.
    let handle = format!("peer:{remote_sid}/{}", remote_fid.0.0);
    let _msg1_receipt = FlowInterject
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("handle".into(), Value::Str(handle.clone())),
                    ("text".into(), Value::Str("MSG-1".into())),
                    ("delivery".into(), Value::Str("next_turn".into())),
                    ("watch_reply".into(), Value::Bool(false)),
                    ("request_id".into(), Value::Str(Uuid::now_v7().to_string())),
                ]
                .into(),
            },
            &local.ctx,
        )
        .await
        .unwrap();

    // Wait until the real remote daemon reports Turn 1 is actively running (`sleep(ms: 1200)`).
    let mut busy = false;
    for _ in 0..40 {
        let st = AgentStatus
            .call(
                ToolArgs {
                    positional: vec![],
                    named: [("handle".into(), Value::Str(handle.clone()))].into(),
                },
                &local.ctx,
            )
            .await
            .unwrap()
            .to_json()
            .unwrap();
        if st["status"].as_str() == Some("running") {
            busy = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        busy,
        "remote Turn 1 must be actively running before concurrent batch"
    );

    // Step 2: While Turn 1 is mid-sleep, dispatch 3 concurrent remote `flow.interject`
    // (`delivery: "next_turn"`, default `watch_reply: true`) via real `DispatchAll`!
    let req_ids = [Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7()];
    let uses = Value::List(
        req_ids
            .iter()
            .enumerate()
            .map(|(i, req_id)| {
                Value::Struct(vec![
                    ("id".into(), Value::Str(format!("call_remote_{i}"))),
                    ("name".into(), Value::Str("flow.interject".into())),
                    ("intent".into(), Value::Str(format!("Remote MSG-{}", i + 2))),
                    (
                        "input".into(),
                        Value::Struct(vec![
                            ("handle".into(), Value::Str(handle.clone())),
                            ("text".into(), Value::Str(format!("MSG-{}", i + 2))),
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
            &local.ctx,
        )
        .await
        .unwrap()
    else {
        panic!("expected DispatchAll results");
    };
    assert_eq!(results.len(), 3);
    for (i, item) in results.iter().enumerate() {
        let Value::Host(AtmanPayload::Message(msg)) = item else {
            panic!("expected tool message");
        };
        let MessagePart::ToolResult {
            is_error, content, ..
        } = &msg.parts[0]
        else {
            panic!("expected tool result");
        };
        assert!(
            !*is_error,
            "concurrent remote interject #{i} failed: {content}"
        );
    }

    // Step 3: Verify `flow.status(handle, request_id)` observes `pending` consumption while
    // Turn 1 is still sleeping!
    let st = AgentStatus
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("handle".into(), Value::Str(handle.clone())),
                    ("request_id".into(), Value::Str(req_ids[0].to_string())),
                ]
                .into(),
            },
            &local.ctx,
        )
        .await
        .unwrap()
        .to_json()
        .unwrap();
    if st["request"]["observation"]["input"]["state"] != "pending" {
        let out = AgentOutput
            .call(
                ToolArgs {
                    positional: vec![],
                    named: [("handle".into(), Value::Str(handle.clone()))].into(),
                },
                &local.ctx,
            )
            .await
            .unwrap()
            .to_json()
            .unwrap();
        let disk_sess = RuntimeStore::inspect_session(&remote.data_dir, remote_sid).unwrap();
        let disk_state = disk_sess.inspect_flow(&remote_fid).unwrap();
        let disk_res = disk_sess.read_flow_result(&remote_fid, None).unwrap();
        panic!(
            "expected pending while Turn 1 is active:\nstatus={st}\noutput={out}\ndisk_state={disk_state:?}\ndisk_res={disk_res:?}"
        );
    }

    // Step 4: Let the real remote daemon finish Turn 1 (`ACK MSG-1`) and automatically coalesce
    // and execute all 3 queued `next_turn` inputs in Turn 2 (`ACK MSG-2\n\nMSG-3\n\nMSG-4`).
    // Local caller's durable inbox MUST receive all 3 causal reply deliveries matching Turn 2's
    // exact answer (with NO duplicated `FinalAnswerSummary` line) and NEVER receive Turn 1's
    // `ACK MSG-1`!
    let expected_turn2_answer = "ACK MSG-2\n\nMSG-3\n\nMSG-4";
    let mut received_all = false;
    let mut last_rendered = String::new();
    for _ in 0..120 {
        let page =
            RuntimeStore::inspect_session(&local.data_dir, local.worker_a.address().session_id.0)
                .unwrap()
                .inspect_inbox(
                    &local.worker_a.address().instance_id,
                    InboxSide::Received,
                    None,
                    20,
                )
                .unwrap();
        let rendered = format!("{:?}", page.items);
        if page.items.len() == 3 {
            assert!(
                !rendered.contains("ACK MSG-1"),
                "busy-target next_turn remote reply watchers must NEVER deliver Turn 1's ACK MSG-1: {rendered}"
            );
            for entry in &page.items {
                let atman_runtime::flow_store::inbox_view::InboxHistoryItem::Received(item) = entry
                else {
                    panic!("expected received inbox entry: {entry:?}");
                };
                let atman_runtime::flow_store::inbox::InboxPayload::Watcher { content, .. } =
                    &item.envelope.request.payload
                else {
                    panic!("expected Watcher payload: {item:?}");
                };
                assert_eq!(
                    content["answer"], expected_turn2_answer,
                    "watcher must deliver exact Turn 2 FinalAnswer without duplicated summary: {content}"
                );
            }
            received_all = true;
            break;
        }
        last_rendered = rendered;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        received_all,
        "remote reply watchers must deliver all 3 causal replies into local caller's durable inbox; got: {last_rendered}"
    );

    // Step 5: Confirm remote `flow.output` recorded BOTH Turn 1 (`ACK MSG-1`) and Turn 2
    // (`ACK MSG-2\n\nMSG-3\n\nMSG-4`) cleanly.
    let remote_out = AgentOutput
        .call(
            ToolArgs {
                positional: vec![],
                named: [("handle".into(), Value::Str(handle))].into(),
            },
            &local.ctx,
        )
        .await
        .unwrap()
        .to_json()
        .unwrap();
    let out_text = remote_out["chunk"].as_str().unwrap_or("");
    assert!(
        out_text.contains("ACK MSG-1"),
        "expected Turn 1 `ACK MSG-1` in remote flow.output: {remote_out}"
    );
    assert!(
        out_text.contains(expected_turn2_answer),
        "expected Turn 2 `{expected_turn2_answer}` in remote flow.output: {remote_out}"
    );

    remote.shutdown().await;
}

/// Error & edge cases — empty session (0 flows) stays read-only & errors cleanly,
/// destructive remote `l4_hard_stop` is blocked, unknown host alias gives actionable hint.
#[tokio::test]
async fn real_daemon_error_and_edge_cases() {
    let remote = RealRemoteDaemon::start("errors").await;
    let local = build_local_caller(eager_allow_trust()).await;

    // Seed an empty remote session (0 flows).
    let (empty_sid, _) = seed_cold_remote_session(
        &remote.data_dir,
        &remote.config_dir,
        Uuid::now_v7(),
        "Empty Session",
        None,
        false,
    )
    .await;

    register_and_remember_peer(&local, &remote, "peer").await;

    // 1. Read-only calls against empty session return clear errors AND never attach owners.
    for res in [
        AgentStatus
            .call(
                ToolArgs {
                    positional: vec![],
                    named: [("handle".into(), Value::Str(format!("peer:{empty_sid}")))].into(),
                },
                &local.ctx,
            )
            .await,
        AgentOutput
            .call(
                ToolArgs {
                    positional: vec![],
                    named: [("handle".into(), Value::Str(format!("peer:{empty_sid}")))].into(),
                },
                &local.ctx,
            )
            .await,
    ] {
        let err = res.expect_err("empty session read must return clear error");
        assert!(
            err.to_string().contains("no flow instances"),
            "unexpected error: {err}"
        );
    }
    assert!(
        remote.daemon.runtime_host().sessions().is_empty(),
        "empty session read-only calls must never open execution owners"
    );

    // 2. Remote destructive `l4_hard_stop` is explicitly disabled.
    let kill_err = FlowInterject
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("handle".into(), Value::Str(format!("peer:{empty_sid}"))),
                    ("text".into(), Value::Str("stop".into())),
                    ("level".into(), Value::Str("l4_hard_stop".into())),
                ]
                .into(),
            },
            &local.ctx,
        )
        .await
        .expect_err("remote l4_hard_stop must be rejected");
    assert!(
        kill_err.to_string().contains("l1_nudge"),
        "unexpected error: {kill_err}"
    );

    // 3. Unknown host alias returns actionable guidance.
    let unknown_err = FlowSessions
        .call(
            ToolArgs {
                positional: vec![],
                named: [("host".into(), Value::Str("nonexistent-box".into()))].into(),
            },
            &local.ctx,
        )
        .await
        .expect_err("unregistered host must fail");
    let msg = unknown_err.to_string();
    assert!(
        msg.contains("permission denied") || msg.contains("host.add") || msg.contains("host.list"),
        "unexpected error: {msg}"
    );

    remote.shutdown().await;
}

/// When a remote delegated session pauses on an operator permission approval (`flow.approval_queue`),
/// the local reply watcher delivers a deduplicated `remote_interaction_waiting` notification into
/// the caller's durable inbox, stays alive without spamming duplicates across poll ticks, and then
/// delivers `remote_final_answer` (cleaning up `remote_reply_watchers.json`) once approved.
#[tokio::test]
async fn real_daemon_remote_interaction_waiting_notifies_local_caller_then_delivers_final_answer() {
    let remote = RealRemoteDaemon::start("interaction_waiting").await;
    let local = build_local_caller(eager_allow_trust()).await;

    let remote_sid = Uuid::now_v7();
    let remote_fid = FlowInstanceId(remote_sid.into());
    let hub = ConfigHub::from_config_dir(&remote.config_dir);
    let root = RuntimeStore::open(&remote.data_dir).unwrap();
    let remote_sess = remote
        .daemon
        .runtime_host()
        .attach_session(
            root.create_session(SessionDescriptor {
                id: remote_sid,
                title: "Approval Gated Remote Target".into(),
                project: None,
                configuration: SessionConfiguration::Atman(hub.source()),
            })
            .unwrap(),
        )
        .unwrap();

    let mut desc = flow_descriptor(remote_sid, Some(remote_fid.clone()));
    desc.content = EntrySnapshot {
        name: "main".into(),
        path: "main.at".into(),
        bundle: RevisionBundle {
            entry: "entry:main.at".into(),
            sources: [(
                "entry:main.at".into(),
                "flow main(user_message: string) -> string {\n    contract { invocation { user_message: user_message } }\n    flow.sessions()\n    return final.answer(message: \"APPROVED \" + user_message)\n}\n".into(),
            )]
            .into(),
            edges: Default::default(),
        },
    }
    .into();
    let launch_id = desc.creation_request;
    let launched = remote
        .daemon
        .runtime_host()
        .launch_flow(
            desc,
            LaunchInput {
                name: None,
                display_label: None,
                scope: None,
                workspace: None,
                initial_goal: None,
                execution: Some(EntryBinding {
                    user_routes: false,
                    session_start: false,
                    first_turn: TurnId(launch_id.into()),
                    first_run: RunId(launch_id.into()),
                    authority: EffectiveAuthority::root(&TrustConfig::default(), true, None),
                }),
                request: EntryRequest {
                    request_id: launch_id,
                    sender: SenderIdentity::Host(Uuid::now_v7()),
                    recipient: FlowRef {
                        session_id: remote_sid.into(),
                        instance_id: remote_fid.clone(),
                    },
                    arguments: Default::default(),
                    invocation: Default::default(),
                    start: EntryStart::Waiting,
                },
                inherited_outputs: vec![],
                continued_from: None,
                inherited_context: vec![],
                result_route: None,
            },
            |_, _| Ok(()),
        )
        .await
        .unwrap();
    let remote_worker = launched.worker;
    let remote_broker = remote_worker.context().permission_broker().clone();
    let _remote_operator_client = remote_broker.register_client();
    let snap = remote_sess.snapshot().await.unwrap();
    remote_sess
        .select_default(snap.cursor, remote_fid.clone())
        .await
        .unwrap();
    drop(remote_worker);
    drop(remote_sess);

    register_and_remember_peer(&local, &remote, "peer").await;

    let handle = format!("peer:{remote_sid}/{}", remote_fid.0.0);
    let local_sid = local.worker_a.address().session_id.0;
    let persisted_file = local
        .data_dir
        .join("runtime-v1")
        .join("sessions")
        .join(local_sid.to_string())
        .join("remote_reply_watchers.json");

    FlowInterject
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("handle".into(), Value::Str(handle.clone())),
                    ("text".into(), Value::Str("DEPLOY-42".into())),
                    ("delivery".into(), Value::Str("next_turn".into())),
                    ("request_id".into(), Value::Str(Uuid::now_v7().to_string())),
                ]
                .into(),
            },
            &local.ctx,
        )
        .await
        .unwrap();

    assert!(
        persisted_file.exists(),
        "active cross-host reply watcher must be persisted at {}",
        persisted_file.display()
    );

    // Step 1: Remote `.at` VM blocks on `bash` approval; local caller's durable inbox receives
    // `remote_interaction_waiting` within ~1.2s.
    let mut got_waiting = false;
    for _ in 0..80 {
        let page = RuntimeStore::inspect_session(&local.data_dir, local_sid)
            .unwrap()
            .inspect_inbox(
                &local.worker_a.address().instance_id,
                InboxSide::Received,
                None,
                20,
            )
            .unwrap();
        if let Some(atman_runtime::flow_store::inbox_view::InboxHistoryItem::Received(item)) =
            page.items.first()
            && let atman_runtime::flow_store::inbox::InboxPayload::Watcher { content, .. } =
                &item.envelope.request.payload
            && content["kind"] == "remote_interaction_waiting"
        {
            assert_eq!(content["host"], "peer");
            assert_eq!(content["handle"], handle);
            assert_eq!(
                content["approvals"][0]["tool"], "flow.sessions",
                "expected pending `flow.sessions` approval detail in notification: {content}"
            );
            got_waiting = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        got_waiting,
        "local caller must receive `remote_interaction_waiting` when remote flow blocks on approval"
    );

    // Step 2: Wait across another full interaction probe cycle (~1.2s) and verify zero duplicate spam.
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let page_after_wait = RuntimeStore::inspect_session(&local.data_dir, local_sid)
        .unwrap()
        .inspect_inbox(
            &local.worker_a.address().instance_id,
            InboxSide::Received,
            None,
            20,
        )
        .unwrap();
    assert_eq!(
        page_after_wait.items.len(),
        1,
        "unchanged remote approval fingerprint must not emit duplicate notifications"
    );

    // Step 3: Remote operator approves the pending `bash` call on the remote host.
    let remote_sid_str = remote_sid.to_string();
    let pending = remote_broker
        .inspect_user_queue(&remote_sid_str, 16, |reqs, _| {
            reqs.into_iter().cloned().collect::<Vec<_>>()
        })
        .unwrap();
    let req = pending
        .first()
        .expect("remote permission broker must hold pending bash request");
    remote_broker
        .resolve_user_approval(
            &remote_sid_str,
            UserApprovalOperation {
                id: Uuid::now_v7(),
                principal: Uuid::now_v7(),
                selection: UserApprovalSelection::Requests(
                    [(req.request_id.clone(), req.revision)].into(),
                ),
                action: PermissionAction::Approve,
                scope: Some(GrantScope::CurrentCall),
            },
            |_| Ok(()),
        )
        .unwrap();

    // Step 4: Remote flow finishes and publishes `APPROVED DEPLOY-42`; local watcher delivers
    // `remote_final_answer` and cleans up `remote_reply_watchers.json`.
    let mut got_final = false;
    for _ in 0..80 {
        let page = RuntimeStore::inspect_session(&local.data_dir, local_sid)
            .unwrap()
            .inspect_inbox(
                &local.worker_a.address().instance_id,
                InboxSide::Received,
                None,
                20,
            )
            .unwrap();
        if page.items.len() == 2 {
            let has_final = page.items.iter().any(|entry| {
                matches!(
                    entry,
                    atman_runtime::flow_store::inbox_view::InboxHistoryItem::Received(item)
                    if matches!(
                        &item.envelope.request.payload,
                        atman_runtime::flow_store::inbox::InboxPayload::Watcher { content, .. }
                        if content["kind"] == "remote_final_answer"
                            && content["answer"] == "APPROVED DEPLOY-42"
                    )
                )
            });
            assert!(
                has_final,
                "expected second inbox delivery to be `remote_final_answer`: {:?}",
                page.items
            );
            got_final = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        got_final,
        "local caller must receive `remote_final_answer` after remote operator resolves approval"
    );

    for _ in 0..20 {
        if !persisted_file.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        !persisted_file.exists(),
        "completed reply watcher must clean up {}",
        persisted_file.display()
    );

    remote.shutdown().await;
}

/// When both the network transport drops (remote HTTP server unreachable) AND the local
/// `RuntimeHost` restarts while a remote delegated turn finishes, re-attaching the local session
/// automatically resumes `remote_reply_watchers.json`, reconnects once the network recovers,
/// delivers `remote_final_answer` exactly once, and cleans up the persisted watcher file.
#[tokio::test]
async fn real_daemon_reply_watcher_survives_network_outage_and_local_host_restart() {
    let remote_dir = tempfile::tempdir().unwrap();
    let remote_data_dir = remote_dir.path().join("data");
    let remote_config_dir = remote_dir.path().join("config");
    std::fs::create_dir_all(&remote_data_dir).unwrap();
    std::fs::create_dir_all(&remote_config_dir).unwrap();

    let remote_daemon = Arc::new(DaemonState::new(remote_data_dir.clone()));
    remote_daemon.set_launcher(Arc::new(
        RunLauncher::new(
            remote_dir.path().to_path_buf(),
            Some(remote_config_dir.clone()),
            None,
        )
        .unwrap(),
    ));
    let auth_token = format!("test-token-{}", Uuid::now_v7().simple());
    let token_env = "ATMAN_TEST_REMOTE_TOKEN_outage_restart".to_owned();
    // SAFETY: unique env var name per test.
    unsafe {
        std::env::set_var(&token_env, &auth_token);
    }

    let listener1 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener1.local_addr().unwrap();
    let endpoint = format!("http://{addr}");
    let http_shutdown1 = CancellationToken::new();
    let http_shutdown1_srv = http_shutdown1.clone();
    let app1 = router(Arc::new(HttpState {
        daemon: remote_daemon.clone(),
        auth_token: auth_token.clone(),
    }));
    let server1 = tokio::spawn(async move {
        let _ = serve(listener1, app1, http_shutdown1_srv).await;
    });

    let remote_stub = RealRemoteDaemon {
        _dir: remote_dir,
        data_dir: remote_data_dir.clone(),
        config_dir: remote_config_dir.clone(),
        daemon: remote_daemon.clone(),
        endpoint: endpoint.clone(),
        token_env: token_env.clone(),
        shutdown: http_shutdown1.clone(),
        server: server1,
    };

    let local = build_local_caller(eager_allow_trust()).await;

    // Launch a live remote flow where `MSG-1` sleeps 1500ms before publishing `ACK MSG-1`.
    let remote_sid = Uuid::now_v7();
    let remote_fid = FlowInstanceId(remote_sid.into());
    let hub = ConfigHub::from_config_dir(&remote_config_dir);
    let root = RuntimeStore::open(&remote_data_dir).unwrap();
    let remote_sess = remote_daemon
        .runtime_host()
        .attach_session(
            root.create_session(SessionDescriptor {
                id: remote_sid,
                title: "Outage Target".into(),
                project: None,
                configuration: SessionConfiguration::Atman(hub.source()),
            })
            .unwrap(),
        )
        .unwrap();
    let desc = flow_descriptor(remote_sid, Some(remote_fid.clone()));
    let launch_id = desc.creation_request;
    let launched = remote_daemon
        .runtime_host()
        .launch_flow(
            desc,
            LaunchInput {
                name: None,
                display_label: None,
                scope: None,
                workspace: None,
                initial_goal: None,
                execution: Some(EntryBinding {
                    user_routes: false,
                    session_start: false,
                    first_turn: TurnId(launch_id.into()),
                    first_run: RunId(launch_id.into()),
                    authority: EffectiveAuthority::root(&TrustConfig::default(), false, None),
                }),
                request: EntryRequest {
                    request_id: launch_id,
                    sender: SenderIdentity::Host(Uuid::now_v7()),
                    recipient: FlowRef {
                        session_id: remote_sid.into(),
                        instance_id: remote_fid.clone(),
                    },
                    arguments: Default::default(),
                    invocation: Default::default(),
                    start: EntryStart::Waiting,
                },
                inherited_outputs: vec![],
                continued_from: None,
                inherited_context: vec![],
                result_route: None,
            },
            |_, _| Ok(()),
        )
        .await
        .unwrap();
    drop(launched.worker);
    let snap = remote_sess.snapshot().await.unwrap();
    remote_sess
        .select_default(snap.cursor, remote_fid.clone())
        .await
        .unwrap();
    drop(remote_sess);

    register_and_remember_peer(&local, &remote_stub, "peer").await;

    let handle = format!("peer:{remote_sid}/{}", remote_fid.0.0);
    let local_sid = local.worker_a.address().session_id.0;
    let local_fid = local.worker_a.address().instance_id.clone();
    let local_data_dir = local.data_dir.clone();
    let _local_tempdir = local._dir;
    let persisted_file = local_data_dir
        .join("runtime-v1")
        .join("sessions")
        .join(local_sid.to_string())
        .join("remote_reply_watchers.json");

    FlowInterject
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("handle".into(), Value::Str(handle.clone())),
                    ("text".into(), Value::Str("MSG-1".into())),
                    ("delivery".into(), Value::Str("next_turn".into())),
                    ("request_id".into(), Value::Str(Uuid::now_v7().to_string())),
                ]
                .into(),
            },
            &local.ctx,
        )
        .await
        .unwrap();

    assert!(
        persisted_file.exists(),
        "watcher record must be persisted immediately after interject"
    );

    // Step 1: Drop the HTTP listener (network blackhole / refused) AND shut down the local host!
    remote_stub.shutdown.cancel();
    let _ = remote_stub.server.await;

    let local_host = local._host;
    drop(local.ctx);
    drop(local.worker_a);
    drop(local.sess_a);
    let _ = local_host.shutdown().await;

    assert!(
        persisted_file.exists(),
        "shutting down local RuntimeHost must preserve unfinished remote_reply_watchers.json"
    );

    // Step 2: Re-attach local session to a brand-new RuntimeHost WHILE the network is STILL down!
    // The resumed watcher must survive TCP connection-refused errors with backoff.
    let fresh_local_host = RuntimeHost::default();
    let fresh_local_sess = fresh_local_host
        .attach_session(
            RuntimeStore::open(&local_data_dir)
                .unwrap()
                .open_session(local_sid)
                .unwrap(),
        )
        .unwrap();

    // Wait long enough for remote Turn 1 (`sleep(ms: 1500)`) to finish while offline and for at
    // least 2 failed reconnect attempts on the resumed local watcher.
    tokio::time::sleep(Duration::from_millis(1700)).await;
    assert!(
        persisted_file.exists(),
        "watcher must remain persisted across failed reconnect ticks while network is down"
    );

    // Step 3: Restore the network (re-bind the exact TCP address serving `remote_daemon`).
    let listener2 = tokio::net::TcpListener::bind(addr).await.unwrap();
    let http_shutdown2 = CancellationToken::new();
    let http_shutdown2_srv = http_shutdown2.clone();
    let app2 = router(Arc::new(HttpState {
        daemon: remote_daemon.clone(),
        auth_token,
    }));
    let server2 = tokio::spawn(async move {
        let _ = serve(listener2, app2, http_shutdown2_srv).await;
    });

    // Step 4: Resumed watcher automatically reconnects, correlates `request_id` -> `consumed_turn`,
    // delivers `ACK MSG-1` into the local caller's durable inbox once, and deletes the file.
    let mut delivered = false;
    for _ in 0..100 {
        let page = RuntimeStore::inspect_session(&local_data_dir, local_sid)
            .unwrap()
            .inspect_inbox(&local_fid, InboxSide::Received, None, 20)
            .unwrap();
        if !page.items.is_empty() {
            assert_eq!(page.items.len(), 1, "reply must be delivered exactly once");
            let atman_runtime::flow_store::inbox_view::InboxHistoryItem::Received(item) =
                &page.items[0]
            else {
                panic!("expected received item");
            };
            let atman_runtime::flow_store::inbox::InboxPayload::Watcher { content, .. } =
                &item.envelope.request.payload
            else {
                panic!("expected Watcher payload");
            };
            assert_eq!(content["kind"], "remote_final_answer");
            assert_eq!(content["answer"], "ACK MSG-1");
            delivered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        delivered,
        "resumed reply watcher must deliver `ACK MSG-1` after network recovery and local host restart"
    );

    for _ in 0..20 {
        if !persisted_file.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        !persisted_file.exists(),
        "persisted watcher file must be removed once reply is durably delivered"
    );

    drop(fresh_local_sess);
    fresh_local_host.shutdown().await.unwrap();
    http_shutdown2.cancel();
    let _ = server2.await;
    let _ = remote_daemon.shutdown().await;
}

/// Phase 1 (#6): Persistent cross-Host mesh watcher (`watch` + `watcher.list` + `watcher.unwatch`)
/// matches regex patterns on a REAL remote daemon, coalesces rapid storm bursts inside `cooldown_ms`
/// into a single inbox notification, survives local `RuntimeHost` restart without replaying old
/// cursor history, and stops cleanly on `watcher.unwatch`.
#[tokio::test]
async fn real_daemon_persistent_mesh_watcher_coalesces_storms_survives_restart_and_unwatches() {
    use atman_runtime::watch::{Watch, WatcherList, WatcherUnwatch};

    let remote = RealRemoteDaemon::start("mesh_watch").await;
    let local = build_local_caller(eager_allow_trust()).await;
    local
        .ctx
        .registry
        .as_ref()
        .unwrap()
        .register(Arc::new(Watch));
    local
        .ctx
        .registry
        .as_ref()
        .unwrap()
        .register(Arc::new(WatcherList));
    local
        .ctx
        .registry
        .as_ref()
        .unwrap()
        .register(Arc::new(WatcherUnwatch));

    // Launch a live remote flow that echoes whatever message is sent (`ACK <msg>`).
    let remote_sid = Uuid::now_v7();
    let remote_fid = FlowInstanceId(remote_sid.into());
    let hub = ConfigHub::from_config_dir(&remote.config_dir);
    let root = RuntimeStore::open(&remote.data_dir).unwrap();
    let remote_sess = remote
        .daemon
        .runtime_host()
        .attach_session(
            root.create_session(SessionDescriptor {
                id: remote_sid,
                title: "Staging Service".into(),
                project: None,
                configuration: SessionConfiguration::Atman(hub.source()),
            })
            .unwrap(),
        )
        .unwrap();
    let desc = flow_descriptor(remote_sid, Some(remote_fid.clone()));
    let launch_id = desc.creation_request;
    let launched = remote
        .daemon
        .runtime_host()
        .launch_flow(
            desc,
            LaunchInput {
                name: None,
                display_label: None,
                scope: None,
                workspace: None,
                initial_goal: None,
                execution: Some(EntryBinding {
                    user_routes: false,
                    session_start: false,
                    first_turn: TurnId(launch_id.into()),
                    first_run: RunId(launch_id.into()),
                    authority: EffectiveAuthority::root(&TrustConfig::default(), false, None),
                }),
                request: EntryRequest {
                    request_id: launch_id,
                    sender: SenderIdentity::Host(Uuid::now_v7()),
                    recipient: FlowRef {
                        session_id: remote_sid.into(),
                        instance_id: remote_fid.clone(),
                    },
                    arguments: Default::default(),
                    invocation: Default::default(),
                    start: EntryStart::Waiting,
                },
                inherited_outputs: vec![],
                continued_from: None,
                inherited_context: vec![],
                result_route: None,
            },
            |_, _| Ok(()),
        )
        .await
        .unwrap();
    drop(launched.worker);
    let snap = remote_sess.snapshot().await.unwrap();
    remote_sess
        .select_default(snap.cursor, remote_fid.clone())
        .await
        .unwrap();
    drop(remote_sess);

    register_and_remember_peer(&local, &remote, "peer").await;

    let handle = format!("peer:{remote_sid}/{}", remote_fid.0.0);

    // 1. Pre-watch baseline event MUST NOT be replayed when the watcher registers later.
    FlowInterject
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("handle".into(), Value::Str(handle.clone())),
                    ("text".into(), Value::Str("PANIC pre-watch".into())),
                    ("watch_reply".into(), Value::Bool(false)),
                ]
                .into(),
            },
            &local.ctx,
        )
        .await
        .unwrap();
    for _ in 0..40 {
        let out = AgentOutput
            .call(
                ToolArgs {
                    positional: vec![],
                    named: [("handle".into(), Value::Str(handle.clone()))].into(),
                },
                &local.ctx,
            )
            .await
            .unwrap()
            .to_json()
            .unwrap();
        if out["chunk"]
            .as_str()
            .unwrap_or("")
            .contains("PANIC pre-watch")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // 2. Register a persistent cross-Host sentinel watcher with regex `PANIC|CUDA_OOM` and
    // `cooldown_ms: 1500`.
    let reg_res = Watch
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("handle".into(), Value::Str(handle.clone())),
                    ("pattern".into(), Value::Str("PANIC|CUDA_OOM".into())),
                    ("mode".into(), Value::Str("persist".into())),
                    ("cooldown_ms".into(), Value::Int(1500)),
                ]
                .into(),
            },
            &local.ctx,
        )
        .await
        .unwrap()
        .to_json()
        .unwrap();
    let watcher_id = reg_res["watcher_id"].as_str().unwrap().to_owned();
    assert!(watcher_id.starts_with("w_"));

    // Verify `watcher.list` includes the active cross-Host sentinel!
    let list_json = WatcherList
        .call(ToolArgs::default(), &local.ctx)
        .await
        .unwrap()
        .to_json()
        .unwrap();
    let list_arr = list_json.as_array().unwrap();
    assert!(
        list_arr
            .iter()
            .any(|item| item["watcher_id"].as_str() == Some(&watcher_id)
                && item["source"]["host"].as_str() == Some("peer")),
        "watcher.list must include active remote mesh watcher: {list_json}"
    );

    // 3. Emit 1st incident (`PANIC disk full`) + 1 non-matching message (`healthy heartbeat`),
    // followed immediately by 2 burst incidents (`CUDA_OOM gpu0`, `PANIC worker died`) inside the
    // 1500ms cooldown window!
    let local_sid = local.worker_a.address().session_id.0;
    let local_fid = local.worker_a.address().instance_id.clone();

    FlowInterject
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("handle".into(), Value::Str(handle.clone())),
                    ("text".into(), Value::Str("PANIC disk full".into())),
                    ("watch_reply".into(), Value::Bool(false)),
                ]
                .into(),
            },
            &local.ctx,
        )
        .await
        .unwrap();

    // Wait for first immediate sentinel fire (`fire_sequence == 1`).
    let mut got_fire_1 = false;
    for _ in 0..60 {
        let page = RuntimeStore::inspect_session(&local.data_dir, local_sid)
            .unwrap()
            .inspect_inbox(&local_fid, InboxSide::Received, None, 20)
            .unwrap();
        if page.items.len() == 1 {
            let atman_runtime::flow_store::inbox_view::InboxHistoryItem::Received(item) =
                &page.items[0]
            else {
                panic!("expected received item");
            };
            let atman_runtime::flow_store::inbox::InboxPayload::Watcher { content, .. } =
                &item.envelope.request.payload
            else {
                panic!("expected Watcher payload");
            };
            assert_eq!(content["kind"], "remote_watch_matched");
            assert_eq!(content["fire_sequence"], 1);
            assert!(
                !format!("{content}").contains("pre-watch"),
                "pre-watch baseline output must never be replayed"
            );
            got_fire_1 = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(got_fire_1, "first incident must fire immediately");

    // Emit non-matching message + 2 rapid storm incidents while inside the 1500ms cooldown!
    for msg in ["healthy heartbeat", "CUDA_OOM gpu0", "PANIC worker died"] {
        FlowInterject
            .call(
                ToolArgs {
                    positional: vec![],
                    named: [
                        ("handle".into(), Value::Str(handle.clone())),
                        ("text".into(), Value::Str(msg.into())),
                        ("watch_reply".into(), Value::Bool(false)),
                    ]
                    .into(),
                },
                &local.ctx,
            )
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(120)).await;
    }

    // Wait for cooldown window to flush both burst incidents as ONE single coalesced delivery!
    let mut got_coalesced_fire_2 = false;
    for _ in 0..80 {
        let page = RuntimeStore::inspect_session(&local.data_dir, local_sid)
            .unwrap()
            .inspect_inbox(&local_fid, InboxSide::Received, None, 20)
            .unwrap();
        if page.items.len() == 2 {
            let has_fire_2 = page.items.iter().any(|entry| {
                let atman_runtime::flow_store::inbox_view::InboxHistoryItem::Received(item) = entry
                else {
                    return false;
                };
                let atman_runtime::flow_store::inbox::InboxPayload::Watcher { content, .. } =
                    &item.envelope.request.payload
                else {
                    return false;
                };
                content["fire_sequence"] == 2
                    && content["merged_count"] == 2
                    && !format!("{content}").contains("healthy heartbeat")
            });
            assert!(
                has_fire_2,
                "expected 2nd inbox delivery to coalesce the 2 storm matches (excluding non-matching output): {:?}",
                page.items
            );
            got_coalesced_fire_2 = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        got_coalesced_fire_2,
        "storm burst inside cooldown_ms must flush as one coalesced delivery"
    );

    // 4. Cancel via `watcher.unwatch` and confirm subsequent remote `PANIC` produces ZERO deliveries!
    WatcherUnwatch
        .call(
            ToolArgs {
                positional: vec![Value::Str(watcher_id.clone())],
                named: vec![],
            },
            &local.ctx,
        )
        .await
        .unwrap();

    let list_after = WatcherList
        .call(ToolArgs::default(), &local.ctx)
        .await
        .unwrap()
        .to_json()
        .unwrap();
    assert!(
        !list_after
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["watcher_id"].as_str() == Some(&watcher_id)),
        "cancelled mesh watcher must disappear from active watcher.list"
    );

    FlowInterject
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("handle".into(), Value::Str(handle)),
                    ("text".into(), Value::Str("PANIC after unwatch".into())),
                    ("watch_reply".into(), Value::Bool(false)),
                ]
                .into(),
            },
            &local.ctx,
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(900)).await;
    let final_page = RuntimeStore::inspect_session(&local.data_dir, local_sid)
        .unwrap()
        .inspect_inbox(&local_fid, InboxSide::Received, None, 20)
        .unwrap();
    assert_eq!(
        final_page.items.len(),
        2,
        "unwatched sentinel must never deliver post-cancel events"
    );

    remote.shutdown().await;
}

/// Phase 2 (#4): Compute Teleport (`workspace.offload`) syncs a dirty workspace to a REAL remote
/// daemon, hard-excludes `.env` / `.local` / private keys & `.gitignore` files, executes using a
/// persistent remote `CARGO_TARGET_DIR` build cache, pulls back whitelisted artifacts without
/// touching local source files, uploads ONLY changed delta blobs on subsequent runs, and returns
/// idempotent receipts on `request_id` retries.
#[tokio::test]
async fn real_daemon_compute_teleport_offloads_dirty_workspace_excludes_secrets_and_caches_delta() {
    use atman_runtime::tools::teleport::WorkspaceOffload;

    let remote = RealRemoteDaemon::start("teleport").await;
    let local = build_local_caller(eager_allow_trust()).await;
    local
        .ctx
        .registry
        .as_ref()
        .unwrap()
        .register(Arc::new(WorkspaceOffload));

    register_and_remember_peer(&local, &remote, "gpu-box").await;

    let project_root = local.ctx.project().unwrap().root().to_path_buf();
    std::fs::write(project_root.join(".gitignore"), "ignored.bin\n").unwrap();
    std::fs::write(project_root.join("ignored.bin"), "ignored-payload").unwrap();

    // Sensitive files that MUST NEVER reach the remote workspace!
    std::fs::write(project_root.join(".env"), "API_SECRET=never-ship-me\n").unwrap();
    std::fs::create_dir_all(project_root.join(".local")).unwrap();
    std::fs::write(project_root.join(".local/hosts.toml"), "internal = true\n").unwrap();
    std::fs::create_dir_all(project_root.join("keys")).unwrap();
    std::fs::write(project_root.join("keys/id_ed25519"), "PRIVATE KEY").unwrap();

    // Legitimate dirty source files (including an executable script on Unix).
    std::fs::create_dir_all(project_root.join("src")).unwrap();
    std::fs::write(project_root.join("src/lib.rs"), "pub fn v() -> i32 { 1 }\n").unwrap();
    std::fs::write(project_root.join("notes.txt"), "rev-1").unwrap();
    std::fs::create_dir_all(project_root.join("scripts")).unwrap();
    let script_path = project_root.join("scripts/check.sh");
    std::fs::write(
        &script_path,
        "#!/bin/sh\nset -eu\n[ ! -e .env ]\n[ ! -e .local ]\n[ ! -e keys/id_ed25519 ]\n[ ! -e ignored.bin ]\nmkdir -p dist \"$CARGO_TARGET_DIR\"\necho \"cached-marker\" > \"$CARGO_TARGET_DIR/marker.txt\"\ncat notes.txt\nprintf '{\"ok\":true}' > dist/report.json\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    // Run 1: First offload transfers the 4 eligible files (.gitignore, src/lib.rs, notes.txt, scripts/check.sh).
    let req1 = Uuid::now_v7();
    let run1 = WorkspaceOffload
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("host".into(), Value::Str("gpu-box".into())),
                    ("command".into(), Value::Str("./scripts/check.sh".into())),
                    (
                        "pull_artifacts".into(),
                        Value::List(vec![Value::Str("dist/report.json".into())]),
                    ),
                    ("request_id".into(), Value::Str(req1.to_string())),
                ]
                .into(),
            },
            &local.ctx,
        )
        .await
        .unwrap()
        .to_json()
        .unwrap();

    assert_eq!(run1["exit_code"], 0, "run1 failed: {run1}");
    assert_eq!(run1["stdout"].as_str().unwrap().trim(), "rev-1");
    assert_eq!(run1["synced_files_total"], 4);
    assert_eq!(run1["uploaded_delta_blobs"], 4);
    assert_eq!(run1["reused_receipt"], false);

    let excluded: Vec<&str> = run1["excluded_sensitive_paths"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(excluded.contains(&".env"), "missing .env in {excluded:?}");
    assert!(
        excluded.contains(&"keys/id_ed25519"),
        "missing private key in {excluded:?}"
    );

    let local_pulled = run1["pulled_artifacts"][0]["local_path"]
        .as_str()
        .expect("expected pulled artifact path");
    assert_eq!(
        std::fs::read_to_string(local_pulled).unwrap(),
        "{\"ok\":true}"
    );
    assert!(
        !project_root.join("dist/report.json").exists(),
        "pulled artifacts must land in .atman/teleport-artifacts, never overwriting working tree"
    );

    // Retry Run 1 with the exact same `request_id`: returns `reused_receipt == true` without re-running!
    let retry1 = WorkspaceOffload
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("host".into(), Value::Str("gpu-box".into())),
                    ("command".into(), Value::Str("./scripts/check.sh".into())),
                    ("request_id".into(), Value::Str(req1.to_string())),
                ]
                .into(),
            },
            &local.ctx,
        )
        .await
        .unwrap()
        .to_json()
        .unwrap();
    assert_eq!(retry1["reused_receipt"], true);
    assert_eq!(retry1["stdout"].as_str().unwrap().trim(), "rev-1");

    // Run 2: Edit ONLY `notes.txt`! Confirm ONLY 1 delta blob is uploaded, persistent
    // `$CARGO_TARGET_DIR/marker.txt` from Run 1 is still warm, AND ephemeral `dist/report.json`
    // from Run 1 does NOT pollute the fresh Run 2 workspace!
    std::fs::write(project_root.join("notes.txt"), "rev-2").unwrap();
    let run2 = WorkspaceOffload
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("host".into(), Value::Str("gpu-box".into())),
                    (
                        "command".into(),
                        Value::Str(
                            "set -eu && [ ! -e dist/report.json ] && cat \"$CARGO_TARGET_DIR/marker.txt\" && cat notes.txt"
                                .into(),
                        ),
                    ),
                ]
                .into(),
            },
            &local.ctx,
        )
        .await
        .unwrap()
        .to_json()
        .unwrap();

    assert_eq!(run2["exit_code"], 0, "run2 failed: {run2}");
    assert_eq!(run2["synced_files_total"], 4);
    assert_eq!(
        run2["uploaded_delta_blobs"], 1,
        "only the 1 edited file blob should be uploaded on Run 2: {run2}"
    );
    assert_eq!(
        run2["stdout"].as_str().unwrap().trim(),
        "cached-marker\nrev-2"
    );

    remote.shutdown().await;
}

/// Batch C (#4) real-daemon E2E verification:
/// 1. Non-zero exit code is flagged by `tool_result_failed("workspace.offload", ...)`.
/// 2. Timeout preserves partial captured `stdout` and `stderr` AND kills/reaps the entire child
///    process group (no surviving grandchild background processes).
/// 3. Glob artifact pulls (`dist/*.txt`) + `target/release/*.bin` from `$CARGO_TARGET_DIR` +
///    over-budget (>16 MiB) artifact produce `artifact_warnings` without losing the receipt.
/// 4. `remote_repo_hint` rejects sensitive paths (`.env`) and symlinks while seeding valid blobs.
/// 5. `/teleport` slash command parses unquoted multi-word commands & `RUST_BACKTRACE=1` cleanly.
/// 6. Mid-flight HTTP disconnect leaves the detached leader running (retaining `HostOperationToken`)
///    and recovers the receipt with `request_id` and EMPTY `blobs: []` without re-uploading.
#[cfg(unix)]
#[tokio::test]
async fn real_daemon_compute_teleport_hardening_timeout_artifacts_hint_and_disconnect_recovery() {
    use atman_runtime::{
        remote_host::{RemoteHostClient, load_host_entry_at},
        teleport::{
            TeleportExecSpec, TeleportFileEntry, build_workspace_snapshot, pack_missing_blobs,
        },
        tools::{result_shape::tool_result_failed, teleport::WorkspaceOffload},
        user_input::resolve_slash_command,
    };

    let remote = RealRemoteDaemon::start("teleport_hardening").await;
    let local = build_local_caller(eager_allow_trust()).await;
    local
        .ctx
        .registry
        .as_ref()
        .unwrap()
        .register(Arc::new(WorkspaceOffload));

    register_and_remember_peer(&local, &remote, "gpu-box").await;

    let project_root = local.ctx.project().unwrap().root().to_path_buf();
    std::fs::create_dir_all(project_root.join("src")).unwrap();
    std::fs::write(project_root.join("src/main.rs"), "fn main() {}\n").unwrap();

    // 1. Non-zero exit code -> `tool_result_failed` returns true while stdout/stderr are preserved.
    let fail_res = WorkspaceOffload
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("host".into(), Value::Str("gpu-box".into())),
                    (
                        "command".into(),
                        Value::Str(
                            "echo out-before-fail && echo err-before-fail >&2 && exit 42".into(),
                        ),
                    ),
                ]
                .into(),
            },
            &local.ctx,
        )
        .await
        .unwrap()
        .to_json()
        .unwrap();
    assert_eq!(fail_res["exit_code"], 42, "{fail_res}");
    assert_eq!(fail_res["timed_out"], false);
    assert!(
        fail_res["stdout"]
            .as_str()
            .unwrap()
            .contains("out-before-fail")
    );
    assert!(
        fail_res["stderr"]
            .as_str()
            .unwrap()
            .contains("err-before-fail")
    );
    assert!(
        tool_result_failed("workspace.offload", &fail_res.to_string()),
        "non-zero exit_code must mark workspace.offload as failed"
    );
    assert!(
        !std::path::Path::new(fail_res["remote_workspace"].as_str().unwrap()).exists(),
        "ephemeral remote workspace must be cleaned immediately after write_receipt"
    );

    // 2. Timeout preserves partial stdout/stderr AND kills/reaps child process group.
    let zombie_marker = remote._dir.path().join("grandchild-survived.marker");
    let timeout_cmd = format!(
        "echo partial-stdout-line; echo partial-stderr-line >&2; (sleep 1.2 && echo leaked > '{}') & sleep 10",
        zombie_marker.display()
    );
    let timeout_res = WorkspaceOffload
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("host".into(), Value::Str("gpu-box".into())),
                    ("command".into(), Value::Str(timeout_cmd)),
                    ("timeout_ms".into(), Value::Int(600)),
                ]
                .into(),
            },
            &local.ctx,
        )
        .await
        .unwrap()
        .to_json()
        .unwrap();
    assert_eq!(timeout_res["timed_out"], true, "{timeout_res}");
    assert!(timeout_res["exit_code"].is_null(), "{timeout_res}");
    assert!(
        timeout_res["stdout"]
            .as_str()
            .unwrap()
            .contains("partial-stdout-line"),
        "timeout must preserve captured partial stdout: {timeout_res}"
    );
    assert!(
        timeout_res["stderr"]
            .as_str()
            .unwrap()
            .contains("partial-stderr-line"),
        "timeout must preserve captured partial stderr: {timeout_res}"
    );
    assert!(
        timeout_res["stderr"]
            .as_str()
            .unwrap()
            .contains("timed out"),
        "timeout must note timeout in stderr: {timeout_res}"
    );
    assert!(
        tool_result_failed("workspace.offload", &timeout_res.to_string()),
        "timed_out=true must mark workspace.offload as failed"
    );
    // Wait past grandchild sleep duration to prove process-group kill reaped the entire tree.
    tokio::time::sleep(Duration::from_millis(1400)).await;
    assert!(
        !zombie_marker.exists(),
        "grandchild background process must be killed with the process group on timeout"
    );

    // 3. Glob artifact pull (`dist/*.txt`) + `target/release/*.bin` from `$CARGO_TARGET_DIR` +
    //    over-budget (>16 MiB) artifact producing `artifact_warnings` without losing receipt!
    let artifact_cmd = concat!(
        "mkdir -p dist \"$CARGO_TARGET_DIR/release\" && ",
        "printf 'alpha' > dist/a.txt && ",
        "printf 'beta' > dist/b.txt && ",
        "printf 'ignored' > dist/skip.log && ",
        "printf 'ELF-BIN' > \"$CARGO_TARGET_DIR/release/demo.bin\" && ",
        "dd if=/dev/zero of=dist/giant.bin bs=1048576 count=0 seek=17 2>/dev/null && ",
        "echo build-receipt-intact"
    );
    let art_res = WorkspaceOffload
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("host".into(), Value::Str("gpu-box".into())),
                    ("command".into(), Value::Str(artifact_cmd.into())),
                    (
                        "pull_artifacts".into(),
                        Value::List(vec![
                            Value::Str("dist/*.txt".into()),
                            Value::Str("target/release/*.bin".into()),
                            Value::Str("dist/giant.bin".into()),
                            Value::Str("dist/nonexistent.json".into()),
                        ]),
                    ),
                ]
                .into(),
            },
            &local.ctx,
        )
        .await
        .unwrap()
        .to_json()
        .unwrap();
    assert_eq!(art_res["exit_code"], 0, "{art_res}");
    assert_eq!(
        art_res["stdout"].as_str().unwrap().trim(),
        "build-receipt-intact"
    );
    let pulled: Vec<(&str, &str)> = art_res["pulled_artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| {
            (
                a["rel_path"].as_str().unwrap(),
                a["local_path"].as_str().unwrap(),
            )
        })
        .collect();
    let pulled_rels: Vec<&str> = pulled.iter().map(|(r, _)| *r).collect();
    assert_eq!(
        pulled_rels,
        vec!["dist/a.txt", "dist/b.txt", "target/release/demo.bin"],
        "unexpected pulled_artifacts: {art_res}"
    );
    assert_eq!(std::fs::read_to_string(pulled[0].1).unwrap(), "alpha");
    assert_eq!(std::fs::read_to_string(pulled[1].1).unwrap(), "beta");
    assert_eq!(std::fs::read_to_string(pulled[2].1).unwrap(), "ELF-BIN");
    let warnings: Vec<&str> = art_res["artifact_warnings"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("dist/giant.bin") && w.contains("16 MiB")),
        "missing over-budget artifact warning: {warnings:?}"
    );
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("dist/nonexistent.json") && w.contains("not found")),
        "missing not-found artifact warning: {warnings:?}"
    );

    // 4. `remote_repo_hint` against real daemon: seeds normal file, rejects `.env` and symlink.
    let hint_repo = remote._dir.path().join("hint-repo");
    let outside = remote._dir.path().join("outside-secret");
    std::fs::create_dir_all(&hint_repo).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let seed_bytes = b"pub const SEEDED: u32 = 99;\n";
    let env_bytes = b"REMOTE_SECRET=do-not-seed\n";
    let outside_bytes = b"OUTSIDE_SYMLINK_SECRET\n";
    std::fs::write(hint_repo.join("seeded.rs"), seed_bytes).unwrap();
    std::fs::write(hint_repo.join(".env"), env_bytes).unwrap();
    std::fs::write(outside.join("secret.txt"), outside_bytes).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.join("secret.txt"), hint_repo.join("link.txt")).unwrap();

    let host_entry = load_host_entry_at(&local.hosts_path, "gpu-box").unwrap();
    let remote_client = RemoteHostClient::connect(&host_entry).await.unwrap();
    let mut probe_manifest = vec![
        TeleportFileEntry {
            rel_path: "seeded.rs".into(),
            blake3: blake3::hash(seed_bytes).to_hex().to_string(),
            size: seed_bytes.len() as u64,
            executable: false,
        },
        TeleportFileEntry {
            rel_path: ".env".into(),
            blake3: blake3::hash(env_bytes).to_hex().to_string(),
            size: env_bytes.len() as u64,
            executable: false,
        },
    ];
    #[cfg(unix)]
    probe_manifest.push(TeleportFileEntry {
        rel_path: "link.txt".into(),
        blake3: blake3::hash(outside_bytes).to_hex().to_string(),
        size: outside_bytes.len() as u64,
        executable: false,
    });
    let missing = remote_client
        .teleport_probe(
            "hint-test",
            Some(hint_repo.to_str().unwrap()),
            &probe_manifest,
        )
        .await
        .unwrap();
    assert!(
        !missing.contains(&blake3::hash(seed_bytes).to_hex().to_string()),
        "normal matching file under remote_repo_hint must be seeded: {missing:?}"
    );
    assert!(
        missing.contains(&blake3::hash(env_bytes).to_hex().to_string()),
        ".env under remote_repo_hint must be rejected: {missing:?}"
    );
    #[cfg(unix)]
    assert!(
        missing.contains(&blake3::hash(outside_bytes).to_hex().to_string()),
        "symlink under remote_repo_hint must be rejected: {missing:?}"
    );

    // 5. `/teleport` slash command ergonomics (unquoted multi-word + RUST_BACKTRACE=1).
    let (_, flow_name, args_nocapture, _) = resolve_slash_command(
        "/teleport gpu-box cargo test -p atman-runtime -- --nocapture",
        &remote.config_dir,
        Some(&project_root),
    )
    .unwrap();
    assert_eq!(flow_name, "teleport");
    assert!(matches!(
        &args_nocapture[..],
        [(k1, Value::Str(h)), (k2, Value::Str(c))]
            if k1 == "host" && h == "gpu-box"
                && k2 == "command" && c == "cargo test -p atman-runtime -- --nocapture"
    ));
    let (_, _, args_env, _) = resolve_slash_command(
        "/teleport gpu-box RUST_BACKTRACE=1 cargo test",
        &remote.config_dir,
        Some(&project_root),
    )
    .unwrap();
    assert!(matches!(
        &args_env[..],
        [(k1, Value::Str(h)), (k2, Value::Str(c))]
            if k1 == "host" && h == "gpu-box"
                && k2 == "command" && c == "RUST_BACKTRACE=1 cargo test"
    ));

    // 6. Mid-flight HTTP disconnect recovery via `request_id` with EMPTY `blobs: []` (no re-upload!).
    std::fs::write(project_root.join("disconnect.txt"), "payload-before-drop").unwrap();
    let snap = build_workspace_snapshot(&project_root, 1024 * 1024).unwrap();
    let missing_for_disc = remote_client
        .teleport_probe(&snap.project_slug, None, &snap.manifest)
        .await
        .unwrap();
    let blobs_for_disc = pack_missing_blobs(&snap, &missing_for_disc).unwrap();
    let req_disc = Uuid::now_v7();
    let disc_spec = TeleportExecSpec {
        request_id: req_disc,
        project_slug: snap.project_slug.clone(),
        reuse_cache_key: None,
        manifest: snap.manifest.clone(),
        blobs: blobs_for_disc,
        command: "sleep 1.0 && cat disconnect.txt".into(),
        cwd_rel: None,
        env: Default::default(),
        pull_artifacts: vec![],
        timeout_ms: 10_000,
    };

    // Launch RPC over real HTTP, subscribe to host operations, then abort the client future mid-flight after 250ms!
    let mut host_ops_rx = remote.daemon.runtime_host().subscribe_host_operations();
    let client_for_drop = RemoteHostClient::connect(&host_entry).await.unwrap();
    let spec_for_drop = disc_spec.clone();
    let dropped_call = tokio::spawn(async move {
        let _ = client_for_drop
            .teleport_exec_with_blobs(&spec_for_drop, true)
            .await;
    });
    tokio::time::sleep(Duration::from_millis(250)).await;
    dropped_call.abort();
    let _ = dropped_call.await;
    // Give axum a brief moment to drop the cancelled HTTP handler future.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !host_ops_rx.has_changed().unwrap(),
        "HostOperationToken must stay held by the detached teleport leader after HTTP client disconnect"
    );

    // Recover using EMPTY `blobs: []`! Joins in-flight leader (or reads finished receipt) with zero re-upload.
    let recovered = remote_client
        .teleport_exec_with_blobs(&disc_spec, false)
        .await
        .expect("mid-flight disconnect recovery with empty blobs must succeed");
    assert_eq!(recovered.request_id, req_disc);
    assert_eq!(recovered.exit_code, Some(0));
    assert!(recovered.reused_receipt);
    assert_eq!(recovered.stdout.trim(), "payload-before-drop");
    assert!(
        !std::path::Path::new(&recovered.workspace_dir).exists(),
        "detached leader must still clean up single-use workspace after disconnect recovery"
    );
    // Once the detached leader finishes, its HostOperationToken drops and notifies host operations watch.
    tokio::time::timeout(Duration::from_secs(2), host_ops_rx.changed())
        .await
        .expect("HostOperationToken must release once detached teleport leader completes")
        .unwrap();

    remote.shutdown().await;
}

async fn launch_real_remote_flow(
    remote: &RealRemoteDaemon,
    title: &str,
) -> (Uuid, FlowInstanceId<AtmanUuid>, FlowWorker) {
    let remote_sid = Uuid::now_v7();
    let remote_fid = FlowInstanceId(remote_sid.into());
    let hub = ConfigHub::from_config_dir(&remote.config_dir);
    let root = RuntimeStore::open(&remote.data_dir).unwrap();
    let remote_sess = remote
        .daemon
        .runtime_host()
        .attach_session(
            root.create_session(SessionDescriptor {
                id: remote_sid,
                title: title.into(),
                project: None,
                configuration: SessionConfiguration::Atman(hub.source()),
            })
            .unwrap(),
        )
        .unwrap();
    let desc = flow_descriptor(remote_sid, Some(remote_fid.clone()));
    let launch_id = desc.creation_request;
    let launched = remote
        .daemon
        .runtime_host()
        .launch_flow(
            desc,
            LaunchInput {
                name: None,
                display_label: None,
                scope: None,
                workspace: None,
                initial_goal: None,
                execution: Some(EntryBinding {
                    user_routes: false,
                    session_start: false,
                    first_turn: TurnId(launch_id.into()),
                    first_run: RunId(launch_id.into()),
                    authority: EffectiveAuthority::root(&TrustConfig::default(), false, None),
                }),
                request: EntryRequest {
                    request_id: launch_id,
                    sender: SenderIdentity::Host(Uuid::now_v7()),
                    recipient: FlowRef {
                        session_id: remote_sid.into(),
                        instance_id: remote_fid.clone(),
                    },
                    arguments: Default::default(),
                    invocation: Default::default(),
                    start: EntryStart::Waiting,
                },
                inherited_outputs: vec![],
                continued_from: None,
                inherited_context: vec![],
                result_route: None,
            },
            |_, _| Ok(()),
        )
        .await
        .unwrap();
    let snap = remote_sess.snapshot().await.unwrap();
    remote_sess
        .select_default(snap.cursor, remote_fid.clone())
        .await
        .unwrap();
    (remote_sid, remote_fid, launched.worker)
}

fn received_watcher_payloads(
    data_dir: &std::path::Path,
    session_id: Uuid,
    instance_id: &FlowInstanceId<AtmanUuid>,
) -> Vec<serde_json::Value> {
    let page = RuntimeStore::inspect_session(data_dir, session_id)
        .unwrap()
        .inspect_inbox(instance_id, InboxSide::Received, None, 50)
        .unwrap();
    page.items
        .into_iter()
        .filter_map(|entry| {
            let atman_runtime::flow_store::inbox_view::InboxHistoryItem::Received(item) = entry
            else {
                return None;
            };
            let atman_runtime::flow_store::inbox::InboxPayload::Watcher { content, .. } =
                item.envelope.request.payload
            else {
                return None;
            };
            Some(content)
        })
        .collect()
}

/// Batch D E2E #1: Genuine `RuntimeHost` shutdown + `attach_session` restart resumes persisted
/// `remote_mesh_watchers.json` and delivers subsequent remote matches without replaying baseline.
#[tokio::test]
async fn real_daemon_mesh_watch_survives_genuine_runtime_host_restart() {
    use atman_runtime::{remote_host::RemoteHostClient, watch::Watch};

    let remote = RealRemoteDaemon::start("mesh_restart").await;
    let local = build_local_caller(eager_allow_trust()).await;
    let (remote_sid, remote_fid, _remote_worker) =
        launch_real_remote_flow(&remote, "Restart Target").await;
    drop(_remote_worker);
    register_and_remember_peer(&local, &remote, "peer").await;

    let handle = format!("peer:{remote_sid}/{}", remote_fid.0.0);
    let local_sid = local.worker_a.address().session_id.0;
    let local_fid = local.worker_a.address().instance_id.clone();

    // Register persistent cross-Host sentinel on Host A.
    let reg = Watch
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("handle".into(), Value::Str(handle.clone())),
                    ("pattern".into(), Value::Str("AFTER_RESTART".into())),
                    ("mode".into(), Value::Str("persist".into())),
                    ("cooldown_ms".into(), Value::Int(100)),
                ]
                .into(),
            },
            &local.ctx,
        )
        .await
        .unwrap()
        .to_json()
        .unwrap();
    let watcher_id = reg["watcher_id"].as_str().unwrap().to_owned();
    assert!(watcher_id.starts_with("w_"));

    // Complete Host A's active setup turn so the session shuts down cleanly as an idle session,
    // then genuinely shut down Host A's RuntimeHost (preserving TempDir & data_dir on disk)!
    let LocalCallerFixture {
        _dir: _keep_local_dir,
        data_dir: local_data_dir,
        _host: host_a,
        sess_a,
        worker_a,
        ctx,
        ..
    } = local;
    let st = worker_a.state().await.unwrap();
    if let atman_rt::InstanceState::Open(atman_rt::InstanceActivity::Active(active)) = st.state() {
        worker_a
            .transition(
                st.revision(),
                FlowTransition::TurnFinished {
                    lease: active.lease.clone(),
                    outcome: atman_rt::TurnOutcome::Completed,
                },
            )
            .await
            .unwrap();
    }
    drop(ctx);
    drop(worker_a);
    drop(sess_a);
    host_a.shutdown().await.unwrap();

    // Boot a brand-new RuntimeHost and attach Host A's persisted session -> resumes mesh watchers!
    let restarted_host = RuntimeHost::default();
    let reopened = RuntimeStore::open(&local_data_dir)
        .unwrap()
        .open_session(local_sid)
        .unwrap();
    let restarted_sess = restarted_host.attach_session(reopened).unwrap();
    // Ensure local recipient flow worker is ready to accept resumed deliveries.
    let _restarted_worker = restarted_host
        .flow(&FlowRef {
            session_id: local_sid.into(),
            instance_id: local_fid.clone(),
        })
        .await
        .unwrap();

    // Publish a new matching answer on Host B using a fresh RemoteHostClient.
    let peer_client = RemoteHostClient::connect(&ConfiguredHostEntry {
        alias: "peer".into(),
        endpoint: remote.endpoint.clone(),
        token_env: remote.token_env.clone(),
        ..Default::default()
    })
    .await
    .unwrap();
    peer_client
        .interject(
            remote_sid,
            remote_fid.0.0,
            "AFTER_RESTART incident on worker 3",
            atman_runtime::flow_store::inbox::DeliveryMode::NextTurn,
            Uuid::now_v7(),
        )
        .await
        .unwrap();

    let mut matched = false;
    for _ in 0..80 {
        let payloads = received_watcher_payloads(&local_data_dir, local_sid, &local_fid);
        if payloads.iter().any(|c| {
            c["kind"] == "remote_watch_matched"
                && format!("{c}").contains("AFTER_RESTART incident on worker 3")
        }) {
            matched = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        matched,
        "restarted RuntimeHost must resume persisted remote_mesh_watchers.json and deliver match"
    );

    drop(_restarted_worker);
    drop(restarted_sess);
    restarted_host.shutdown().await.unwrap();
    remote.shutdown().await;
}

/// Batch D E2E #2: Buffered cooldown matches are flushed BEFORE `expires_at_unix_ms` transitions
/// the watcher to `Expired`, so BOTH `remote_watch_matched` and `remote_watch_expired` arrive!
#[tokio::test]
async fn real_daemon_mesh_watch_expiry_flushes_pending_coalesced_before_expiring() {
    use atman_runtime::{
        remote_host::{MeshWatcherStatus, list_remote_mesh_watchers},
        watch::Watch,
    };

    let remote = RealRemoteDaemon::start("mesh_expiry_flush").await;
    let local = build_local_caller(eager_allow_trust()).await;
    let (remote_sid, remote_fid, _remote_worker) =
        launch_real_remote_flow(&remote, "Expiry Target").await;
    drop(_remote_worker);
    register_and_remember_peer(&local, &remote, "peer").await;

    let handle = format!("peer:{remote_sid}/{}", remote_fid.0.0);
    let local_sid = local.worker_a.address().session_id.0;
    let local_fid = local.worker_a.address().instance_id.clone();

    // Long cooldown (15s) + shorter lifetime (4s): 1st hit fires immediately and starts cooldown;
    // 2nd hit buffers in `pending_coalesced`; expiry at 4s must flush 2nd hit BEFORE expiring!
    let reg = Watch
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("handle".into(), Value::Str(handle.clone())),
                    ("pattern".into(), Value::Str("ALERT".into())),
                    ("mode".into(), Value::Str("persist".into())),
                    ("cooldown_ms".into(), Value::Int(15_000)),
                    ("timeout_ms".into(), Value::Int(4_000)),
                ]
                .into(),
            },
            &local.ctx,
        )
        .await
        .unwrap()
        .to_json()
        .unwrap();
    let watch_uuid = Uuid::parse_str(
        reg["watcher_id"]
            .as_str()
            .unwrap()
            .strip_prefix("w_")
            .unwrap(),
    )
    .unwrap();

    // 1st hit fires immediately -> fire_sequence = 1.
    FlowInterject
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("handle".into(), Value::Str(handle.clone())),
                    ("text".into(), Value::Str("ALERT initial".into())),
                    ("watch_reply".into(), Value::Bool(false)),
                ]
                .into(),
            },
            &local.ctx,
        )
        .await
        .unwrap();

    let mut saw_first = false;
    for _ in 0..60 {
        let payloads = received_watcher_payloads(&local.data_dir, local_sid, &local_fid);
        if payloads
            .iter()
            .any(|c| c["kind"] == "remote_watch_matched" && c["fire_sequence"] == 1)
        {
            saw_first = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(saw_first, "first match must fire immediately");

    // 2nd hit arrives inside the 15s cooldown window and gets buffered in `pending_coalesced`.
    FlowInterject
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("handle".into(), Value::Str(handle.clone())),
                    (
                        "text".into(),
                        Value::Str("ALERT buffered-before-expiry".into()),
                    ),
                    ("watch_reply".into(), Value::Bool(false)),
                ]
                .into(),
            },
            &local.ctx,
        )
        .await
        .unwrap();

    // Wait for expiry (~4s) to flush BOTH the buffered match AND `remote_watch_expired`.
    let mut saw_flushed_and_expired = false;
    for _ in 0..160 {
        let payloads = received_watcher_payloads(&local.data_dir, local_sid, &local_fid);
        let has_flushed = payloads.iter().any(|c| {
            c["kind"] == "remote_watch_matched"
                && c["fire_sequence"] == 2
                && format!("{c}").contains("ALERT buffered-before-expiry")
        });
        let has_expired = payloads.iter().any(|c| c["kind"] == "remote_watch_expired");
        if has_flushed && has_expired {
            saw_flushed_and_expired = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(
        saw_flushed_and_expired,
        "expiry must flush buffered pending_coalesced match BEFORE delivering remote_watch_expired; got: {:?}",
        received_watcher_payloads(&local.data_dir, local_sid, &local_fid)
    );

    let session_dir = local.worker_a.session_storage_dir().unwrap();
    let persisted = list_remote_mesh_watchers(&session_dir, local_fid.0.0, false);
    let rec = persisted.iter().find(|r| r.watch_id == watch_uuid).unwrap();
    assert_eq!(rec.status, MeshWatcherStatus::Expired);
    assert_eq!(rec.fires_count, 2);

    remote.shutdown().await;
}

/// Batch D E2E #3: `flow.watch_directory` & `host.watch_directory` include flows that have ONLY
/// remote mesh watchers; `flow.watchers` exposes `remote_mesh` metadata + real `pending` count;
/// `flow.save_watcher` rejects editing a remote mesh watcher cleanly; `flow.cancel_watcher`
/// cancels it and immediately wakes `wait_for_watchers` + `ActivityReader`.
#[tokio::test]
async fn real_daemon_mesh_watch_directory_visibility_edit_guard_and_cancel_wakes_wait() {
    use atman_proto::directories::{
        FlowWatchersPage, HostWatchDirectoryPage, WatchDirectoryPage, WatcherStatus,
    };
    use atman_runtime::{remote_host::RemoteHostClient, watch::Watch};

    let host_a_daemon = RealRemoteDaemon::start("mesh_dir_host_a").await;
    let host_b_daemon = RealRemoteDaemon::start("mesh_dir_host_b").await;

    // Create Host A's session & flow inside `host_a_daemon` so `host_a_daemon` owns the worker!
    let local_sid = Uuid::now_v7();
    let hub_a = ConfigHub::from_config_dir(&host_a_daemon.config_dir);
    let root_a = RuntimeStore::open(&host_a_daemon.data_dir).unwrap();
    let sess_a = host_a_daemon
        .daemon
        .runtime_host()
        .attach_session(
            root_a
                .create_session(SessionDescriptor {
                    id: local_sid,
                    title: "Mesh Observer".into(),
                    project: None,
                    configuration: SessionConfiguration::Atman(hub_a.source()),
                })
                .unwrap(),
        )
        .unwrap();
    let worker_a = sess_a
        .create_flow(flow_descriptor(local_sid, None))
        .await
        .unwrap();
    let lease_a = start_worker(&worker_a).await;
    let client_a = host_a_daemon
        .daemon
        .runtime_host()
        .bind_invocation(lease_a.clone())
        .await
        .unwrap();
    let hosts_path_a = host_a_daemon.config_dir.join("hosts.toml");
    save_host_entry_at(
        &hosts_path_a,
        ConfiguredHostEntry {
            alias: "peer".into(),
            endpoint: host_b_daemon.endpoint.clone(),
            token_env: host_b_daemon.token_env.clone(),
            ..Default::default()
        },
        true,
    )
    .unwrap();
    let snap_a = sess_a.snapshot().await.unwrap();
    sess_a
        .grant_access(
            snap_a.cursor,
            atman_runtime::flow_store::access::FlowGrant {
                id: Uuid::now_v7(),
                grantee: worker_a.address().clone(),
                target: AccessTarget::RemoteHost("peer".into()),
                actions: [
                    FlowAction::Discover,
                    FlowAction::ReadOutput,
                    FlowAction::ReadContext,
                    FlowAction::Send,
                    FlowAction::Watch,
                ]
                .into_iter()
                .collect(),
            },
        )
        .await
        .unwrap();

    let mut ctx_a = ToolCtx::new()
        .with_flow_client(client_a)
        .with_session_runtime(worker_a.context().clone());
    ctx_a.turn_id = Some(lease_a.turn.clone());
    ctx_a.runtime_data_dir = Some(host_a_daemon.data_dir.clone());
    ctx_a.remote_hosts_path = Some(hosts_path_a);

    let (remote_sid, remote_fid, _remote_worker) =
        launch_real_remote_flow(&host_b_daemon, "Directory Remote Target").await;
    drop(_remote_worker);
    let remote_handle = format!("peer:{remote_sid}/{}", remote_fid.0.0);

    // Subscribe to Host A's ActivityReader to verify `:timers` observes remote mesh watchers live!
    let mut activity_reader = worker_a.subscribe_activity().await.unwrap();

    // Register ONLY a remote mesh watcher on Host A (0 local FlowStore watchers!).
    let reg = Watch
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("handle".into(), Value::Str(remote_handle.clone())),
                    ("pattern".into(), Value::Str("BURST".into())),
                    ("mode".into(), Value::Str("persist".into())),
                    ("cooldown_ms".into(), Value::Int(10_000)),
                ]
                .into(),
            },
            &ctx_a,
        )
        .await
        .unwrap()
        .to_json()
        .unwrap();
    let watch_uuid = Uuid::parse_str(
        reg["watcher_id"]
            .as_str()
            .unwrap()
            .strip_prefix("w_")
            .unwrap(),
    )
    .unwrap();

    // ActivityReader must live-refresh `remote_mesh_watchers` without a FlowStore commit!
    let mut saw_in_activity = false;
    for _ in 0..40 {
        let snap = activity_reader.snapshot();
        if snap
            .remote_mesh_watchers
            .iter()
            .any(|m| m.watch_id == watch_uuid && m.status.is_active())
        {
            saw_in_activity = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        saw_in_activity,
        "ActivityReader must observe active persisted remote mesh watcher for :timers"
    );

    // Connect an RPC client to Host A daemon.
    let rpc_a = RemoteHostClient::connect(&ConfiguredHostEntry {
        alias: "host_a".into(),
        endpoint: host_a_daemon.endpoint.clone(),
        token_env: host_a_daemon.token_env.clone(),
        ..Default::default()
    })
    .await
    .unwrap();

    let local_fid = worker_a.address().instance_id.0.0;
    let flow_addr_json = serde_json::json!({ "session_id": local_sid, "instance_id": local_fid });

    // 1. Both `host.watch_directory` and `flow.watch_directory` MUST list Host A's flow even though
    // it has 0 local FlowStore watchers and only 1 remote mesh watcher!
    let host_dir: HostWatchDirectoryPage = serde_json::from_value(
        rpc_a
            .rpc("host.watch_directory", serde_json::json!({ "after": null }))
            .await
            .unwrap(),
    )
    .unwrap();
    let owner_row = host_dir
        .owners
        .iter()
        .find(|o| o.owner.session_id.0 == local_sid && o.owner.instance_id == local_fid)
        .expect("host.watch_directory must include flow with only remote mesh watchers");
    assert_eq!(owner_row.active, 1);
    assert_eq!(owner_row.total, 1);

    let flow_dir: WatchDirectoryPage = serde_json::from_value(
        rpc_a
            .rpc(
                "flow.watch_directory",
                serde_json::json!({ "flow": flow_addr_json, "after": null }),
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(
        flow_dir
            .owners
            .iter()
            .any(|o| o.owner.session_id.0 == local_sid
                && o.owner.instance_id == local_fid
                && o.active == 1
                && o.total == 1),
        "flow.watch_directory must include flow with only remote mesh watchers"
    );

    // 2. Trigger 1st hit (fires immediately) + 2nd hit (buffered in `pending_coalesced` during 10s cooldown).
    for text in ["BURST one", "BURST two-buffered"] {
        FlowInterject
            .call(
                ToolArgs {
                    positional: vec![],
                    named: [
                        ("handle".into(), Value::Str(remote_handle.clone())),
                        ("text".into(), Value::Str(text.into())),
                        ("watch_reply".into(), Value::Bool(false)),
                    ]
                    .into(),
                },
                &ctx_a,
            )
            .await
            .unwrap();
    }

    // Wait until `flow.watchers` shows `fires_count == 1` and `pending >= 1` with rich `remote_mesh` meta!
    let mut found_row = None;
    for _ in 0..80 {
        let page: FlowWatchersPage = serde_json::from_value(
            rpc_a
                .rpc(
                    "flow.watchers",
                    serde_json::json!({ "flow": flow_addr_json, "before": null }),
                )
                .await
                .unwrap(),
        )
        .unwrap();
        if let Some(row) = page
            .records
            .into_iter()
            .find(|r| r.definition.id == watch_uuid)
            && row.pending >= 1
            && row.input_committed >= 1
        {
            found_row = Some(row);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let row = found_row
        .expect("flow.watchers must expose remote mesh watcher with real pending & fires_count");
    assert_eq!(row.status, WatcherStatus::Active);
    assert!(row.last_event.is_some());
    let meta = row
        .remote_mesh
        .as_ref()
        .expect("WatcherRow.remote_mesh must be populated");
    assert_eq!(meta.host, "peer");
    assert_eq!(meta.target_kind, "flow");
    assert!(meta.target.starts_with("@peer:"), "{}", meta.target);
    assert_eq!(meta.event.as_deref(), Some("final_answer"));
    assert_eq!(meta.cooldown_ms, 10_000);
    assert_eq!(meta.fires_count, 1);
    assert!(meta.last_matched_at.is_some());

    // 3. `flow.save_watcher` MUST reject editing a remote mesh watcher in place cleanly!
    let mut replacement = row.definition.clone();
    replacement.id = Uuid::now_v7();
    let edit_err = rpc_a
        .rpc(
            "flow.save_watcher",
            serde_json::json!({
                "flow": flow_addr_json,
                "expected": row.definition,
                "replacement": replacement,
            }),
        )
        .await
        .expect_err("editing a remote mesh watcher via flow.save_watcher must be rejected");
    assert!(
        format!("{edit_err:#}").contains("Remote mesh watchers cannot be edited in place"),
        "{edit_err:#}"
    );

    // 4. Start `wait_for_watchers(30s)` (after draining the 1st inbox notification so it blocks on
    // the active remote mesh watcher), then cancel via `flow.cancel_watcher` and verify IMMEDIATE wake!
    let _drained = worker_a
        .wait_for_watchers(lease_a.clone(), ctx_a.clone(), Duration::from_secs(2))
        .await
        .unwrap();
    let wait_worker = worker_a.clone();
    let wait_lease = lease_a.clone();
    let wait_ctx = ctx_a.clone();
    let wait_task = tokio::spawn(async move {
        wait_worker
            .wait_for_watchers(wait_lease, wait_ctx, Duration::from_secs(30))
            .await
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !wait_task.is_finished(),
        "wait_for_watchers must stay waiting while remote mesh watcher is active"
    );

    let cancel_started = std::time::Instant::now();
    rpc_a
        .rpc(
            "flow.cancel_watcher",
            serde_json::json!({
                "flow": flow_addr_json,
                "id": watch_uuid,
            }),
        )
        .await
        .expect("flow.cancel_watcher must cancel remote mesh watcher");

    let wait_result = tokio::time::timeout(Duration::from_secs(3), wait_task)
        .await
        .expect("cancelling remote mesh watcher must immediately wake wait_for_watchers")
        .unwrap()
        .unwrap();
    assert_eq!(wait_result, 0);
    assert!(
        cancel_started.elapsed() < Duration::from_secs(3),
        "wake latency was {:?}",
        cancel_started.elapsed()
    );

    drop(worker_a);
    drop(sess_a);
    host_a_daemon.shutdown().await;
    host_b_daemon.shutdown().await;
}

/// Batch D E2E #4: Non-transport RPC errors (`Flow not found` / `Terminal owner is unavailable` /
/// closed remote flow) AND `AccessTarget::RemoteHost` grant revocation transition watchers cleanly
/// to `SourceClosed`, emit `remote_watch_source_closed`, and NEVER invalidate the shared tunnel!
#[tokio::test]
async fn real_daemon_mesh_watch_non_transport_error_and_revocation_preserve_tunnel() {
    use atman_runtime::{
        remote_host::{
            MeshFlowWatchEvent, MeshWatchTarget, MeshWatcherStatus, RegisterMeshWatcherArgs,
            RemoteHostClient, list_remote_mesh_watchers, register_remote_mesh_watcher_async,
        },
        watch::Watch,
    };

    let remote = RealRemoteDaemon::start("mesh_nontransport").await;
    let local = build_local_caller(eager_allow_trust()).await;
    let (remote_sid, remote_fid, _remote_worker) =
        launch_real_remote_flow(&remote, "Revocation Target").await;
    drop(_remote_worker);
    register_and_remember_peer(&local, &remote, "peer").await;

    let local_sid = local.worker_a.address().session_id.0;
    let local_fid = local.worker_a.address().instance_id.clone();
    let session_dir = local.worker_a.session_storage_dir().unwrap();

    // Part A: A persisted watcher targeting a nonexistent remote flow triggers a real JSON-RPC
    // `-32000` application error from Host B. It must transition cleanly to `SourceClosed` WITHOUT
    // calling `client.invalidate_tunnel()`!
    let missing_sid = Uuid::now_v7();
    let missing_iid = Uuid::now_v7();
    let inv_before = RemoteHostClient::tunnel_invalidation_count_for(&remote.endpoint);
    let missing_watch_id = register_remote_mesh_watcher_async(RegisterMeshWatcherArgs {
        local_host: local._host.downgrade(),
        local_recipient: local.worker_a.address().clone(),
        session_storage_dir: session_dir.clone(),
        entry: ConfiguredHostEntry {
            alias: "peer".into(),
            endpoint: remote.endpoint.clone(),
            token_env: remote.token_env.clone(),
            ..Default::default()
        },
        hosts_path: Some(local.hosts_path.clone()),
        target: MeshWatchTarget::Flow {
            session_id: missing_sid,
            instance_id: missing_iid,
            event: MeshFlowWatchEvent::FinalAnswer,
        },
        pattern: Some("ERR".into()),
        once: false,
        cooldown_ms: Some(100),
        max_fires: None,
        expires_at_unix_ms: None,
        baseline_publication_id: None,
        baseline_flow_revision: None,
        baseline_flow_active: None,
        baseline_active_turn: None,
        baseline_terminal_revision: None,
        baseline_terminal_lines: Vec::new(),
        authorized_by_durable_grant: true,
    })
    .await
    .unwrap();

    let mut closed_cleanly = false;
    for _ in 0..80 {
        let recs = list_remote_mesh_watchers(&session_dir, local_fid.0.0, false);
        if let Some(rec) = recs.iter().find(|r| r.watch_id == missing_watch_id)
            && rec.status == MeshWatcherStatus::SourceClosed
            && rec.last_error.is_some()
        {
            closed_cleanly = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        closed_cleanly,
        "non-transport RPC error must transition watcher to SourceClosed with last_error"
    );
    assert_eq!(
        RemoteHostClient::tunnel_invalidation_count_for(&remote.endpoint),
        inv_before,
        "non-transport RPC error must NEVER call invalidate_tunnel()"
    );
    let payloads_after_missing = received_watcher_payloads(&local.data_dir, local_sid, &local_fid);
    assert!(
        payloads_after_missing
            .iter()
            .any(|c| c["kind"] == "remote_watch_source_closed"),
        "expected remote_watch_source_closed delivery, got {payloads_after_missing:?}"
    );

    // Part B: Verify `watch(event: "turn_completed", turn_id: <unrelated>)` does NOT false-fire
    // when an unrelated turn completes, AND revoking the durable `RemoteHost("peer")` grant stops
    // the active durable-grant-authorized watcher cleanly without invalidating the tunnel!
    let unrelated_turn_target = Uuid::now_v7();
    let handle = format!("peer:{remote_sid}/{}", remote_fid.0.0);
    let reg_turn = Watch
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("handle".into(), Value::Str(handle.clone())),
                    ("event".into(), Value::Str("turn_completed".into())),
                    (
                        "turn_id".into(),
                        Value::Str(unrelated_turn_target.to_string()),
                    ),
                    ("mode".into(), Value::Str("persist".into())),
                    ("cooldown_ms".into(), Value::Int(100)),
                ]
                .into(),
            },
            &local.ctx,
        )
        .await
        .unwrap()
        .to_json()
        .unwrap();
    let turn_watch_id = Uuid::parse_str(
        reg_turn["watcher_id"]
            .as_str()
            .unwrap()
            .strip_prefix("w_")
            .unwrap(),
    )
    .unwrap();

    // Run an UNRELATED turn on Host B -> must NOT trigger the `turn_id`-filtered watcher!
    FlowInterject
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("handle".into(), Value::Str(handle)),
                    ("text".into(), Value::Str("unrelated turn".into())),
                    ("watch_reply".into(), Value::Bool(false)),
                ]
                .into(),
            },
            &local.ctx,
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(900)).await;
    let after_unrelated = received_watcher_payloads(&local.data_dir, local_sid, &local_fid);
    assert!(
        !after_unrelated
            .iter()
            .any(|c| c["kind"] == "remote_watch_matched"),
        "turn_completed(turn_id: X) must NOT false-fire on an unrelated turn: {after_unrelated:?}"
    );

    // Now revoke the durable `RemoteHost("peer")` grant on Host A!
    let snap = local.sess_a.snapshot().await.unwrap();
    let peer_grants: Vec<Uuid> = snap
        .catalog
        .access
        .grants()
        .filter(|g| !g.revoked && g.grant.target == AccessTarget::RemoteHost("peer".into()))
        .map(|g| g.grant.id)
        .collect();
    assert!(!peer_grants.is_empty());
    for gid in peer_grants {
        let cur = local.sess_a.snapshot().await.unwrap().cursor;
        local.sess_a.revoke_access(cur, gid).await.unwrap();
    }

    let mut revoked_closed = false;
    for _ in 0..80 {
        let recs = list_remote_mesh_watchers(&session_dir, local_fid.0.0, false);
        if let Some(rec) = recs.iter().find(|r| r.watch_id == turn_watch_id)
            && rec.status == MeshWatcherStatus::SourceClosed
            && rec
                .last_error
                .as_deref()
                .is_some_and(|e| e.contains("revoked"))
        {
            revoked_closed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        revoked_closed,
        "revoking AccessTarget::RemoteHost grant must stop durable-grant-authorized mesh watcher"
    );
    assert_eq!(
        RemoteHostClient::tunnel_invalidation_count_for(&remote.endpoint),
        inv_before,
        "grant revocation must not invalidate the shared tunnel"
    );

    // Confirm a healthy RemoteHostClient still pings Host B without disruption.
    let healthy_client = RemoteHostClient::connect(&ConfiguredHostEntry {
        alias: "peer".into(),
        endpoint: remote.endpoint.clone(),
        token_env: remote.token_env.clone(),
        ..Default::default()
    })
    .await
    .unwrap();
    assert!(healthy_client.probe().await.ok);

    remote.shutdown().await;
}

/// Batch D E2E #5 (Unix): Real cross-Host remote PTY terminal watching over `flow.terminals` and
/// `flow.terminal_screen`: synchronous baseline suppresses pre-existing lines, complete viewport
/// turnover sets `gap_detected: true`, and non-zero terminal exit delivers `exit_code` + `Exited`.
#[cfg(unix)]
#[tokio::test]
async fn real_daemon_mesh_watch_remote_terminal_baseline_gap_and_nonzero_exit() {
    use atman_runtime::{
        remote_host::{MeshWatcherStatus, list_remote_mesh_watchers},
        tools::term::{TermInput, TermSpawn},
        watch::Watch,
    };

    let remote = RealRemoteDaemon::start("mesh_terminal").await;
    let local = build_local_caller(eager_allow_trust()).await;
    let (remote_sid, remote_fid, remote_worker) =
        launch_real_remote_flow(&remote, "Remote PTY Host").await;
    register_and_remember_peer(&local, &remote, "peer").await;

    // Spawn a real 10x80 PTY shell owned by Host B's live FlowWorker via real `DispatchAll`!
    let pty_workspace = tempfile::tempdir().unwrap();
    let pty_session_dir = remote_worker.session_storage_dir().unwrap();
    let pty_registry = ToolRegistry::new();
    pty_registry.register(Arc::new(TermSpawn));
    pty_registry.register(Arc::new(TermInput));
    let pty_flow_registry = Arc::new(FlowRegistry::new());
    let reckless = TrustConfig {
        mode: TrustMode::Reckless,
        ..Default::default()
    };
    let pty_identity = pty_flow_registry
        .register_root(
            remote_worker.context().id().to_string(),
            RunId::now(),
            EffectiveAuthority::root(&reckless, true, Some(pty_workspace.path().to_path_buf())),
        )
        .unwrap();
    let pty_broker = PermissionBroker::shared(pty_flow_registry.clone());
    let _pty_guard = pty_broker.register_client();
    let mut pty_ctx = ToolCtx::new()
        .with_term_registry(remote_worker.resources().terminals().clone())
        .with_task_registry(remote_worker.resources().tasks().clone())
        .with_session_dir(pty_session_dir)
        .with_fs_access(atman_runtime::fs_access::FsAccessPolicy::workspace_write(
            pty_workspace.path().to_path_buf(),
        ));
    pty_ctx.session_id = Some(remote_worker.context().id().to_string());
    pty_ctx.flow_run_id = Some(pty_identity.run_id.clone());
    pty_ctx.flow_identity = Some(pty_identity);
    pty_ctx.flow_registry = Some(pty_flow_registry);
    pty_ctx.registry = Some(Arc::new(pty_registry));
    pty_ctx.permission_broker = Some(pty_broker);
    pty_ctx.trust = Some(reckless);

    let dispatch_pty = |id: &str, name: &str, input: Vec<(String, Value)>| {
        let pty_ctx = pty_ctx.clone();
        let id = id.to_owned();
        let name = name.to_owned();
        async move {
            let uses = Value::List(vec![Value::Struct(vec![
                ("id".into(), Value::Str(id)),
                ("name".into(), Value::Str(name)),
                ("intent".into(), Value::Str("drive remote PTY".into())),
                ("input".into(), Value::Struct(input)),
            ])]);
            let Value::List(results) = DispatchAll
                .call(
                    ToolArgs {
                        positional: vec![uses],
                        named: Vec::new(),
                    },
                    &pty_ctx,
                )
                .await
                .unwrap()
            else {
                panic!("expected DispatchAll list result");
            };
            let Value::Host(AtmanPayload::Message(msg)) = &results[0] else {
                panic!("expected tool message");
            };
            let MessagePart::ToolResult {
                is_error, content, ..
            } = &msg.parts[0]
            else {
                panic!("expected ToolResult");
            };
            assert!(!is_error, "PTY tool failed: {content}");
            serde_json::from_str::<serde_json::Value>(content).unwrap()
        }
    };

    let spawned = dispatch_pty(
        "pty_spawn",
        "term.spawn",
        vec![
            ("cmd".into(), Value::Str("sh".into())),
            ("rows".into(), Value::Int(10)),
            ("cols".into(), Value::Int(80)),
            (
                "cwd".into(),
                Value::Str(pty_workspace.path().to_string_lossy().into()),
            ),
        ],
    )
    .await;
    let term_handle = spawned["handle"].as_str().unwrap().to_owned();

    // Seed a pre-watch line containing `SENTINEL_ERR` BEFORE watch registration!
    dispatch_pty(
        "pty_seed",
        "term.input",
        vec![
            ("handle".into(), Value::Str(term_handle.clone())),
            (
                "text".into(),
                Value::Str("printf 'SENTINEL_ERR pre-baseline\\n'\n".into()),
            ),
        ],
    )
    .await;
    // Deterministically wait for the remote PTY screen to render the pre-baseline line via real
    // `flow.terminal_screen` RPC instead of relying on a blind sleep.
    let remote_client =
        atman_runtime::remote_host::RemoteHostClient::connect(&ConfiguredHostEntry {
            alias: "peer".into(),
            endpoint: remote.endpoint.clone(),
            token_env: remote.token_env.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
    let remote_terms = remote_client
        .list_flow_terminals(remote_sid, remote_fid.0.0)
        .await
        .unwrap();
    let term_task_id = remote_terms
        .iter()
        .find(|t| !t.finished)
        .expect("remote terminal task must be listed")
        .id;
    let mut saw_pre_baseline = false;
    for _ in 0..60 {
        if let Ok(snap) = remote_client
            .read_terminal_screen(remote_sid, remote_fid.0.0, term_task_id, None)
            .await
            && snap
                .lines
                .unwrap_or_default()
                .iter()
                .any(|line| line.contains("SENTINEL_ERR pre-baseline"))
        {
            saw_pre_baseline = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        saw_pre_baseline,
        "pre-baseline output must appear on remote terminal screen before watch registration"
    );

    // Register remote terminal watch from Host A using `/term` handle syntax.
    let term_watch_handle = format!("peer:{remote_sid}/{}/term", remote_fid.0.0);
    let reg = Watch
        .call(
            ToolArgs {
                positional: vec![],
                named: [
                    ("handle".into(), Value::Str(term_watch_handle)),
                    ("pattern".into(), Value::Str("SENTINEL_ERR".into())),
                    ("mode".into(), Value::Str("persist".into())),
                    ("cooldown_ms".into(), Value::Int(150)),
                ]
                .into(),
            },
            &local.ctx,
        )
        .await
        .unwrap()
        .to_json()
        .unwrap();
    let watch_uuid = Uuid::parse_str(
        reg["watcher_id"]
            .as_str()
            .unwrap()
            .strip_prefix("w_")
            .unwrap(),
    )
    .unwrap();

    let local_sid = local.worker_a.address().session_id.0;
    let local_fid = local.worker_a.address().instance_id.clone();

    // Synchronous baseline must suppress the pre-existing `SENTINEL_ERR pre-baseline`!
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(
        received_watcher_payloads(&local.data_dir, local_sid, &local_fid).is_empty(),
        "pre-existing remote terminal lines must not fire after synchronous baseline"
    );

    // Emit a 30-line burst in one atomic command on the 10-row PTY so the entire viewport turns
    // over between polls -> must match `SENTINEL_ERR_AFTER_BURST` WITH `gap_detected: true`!
    dispatch_pty(
        "pty_burst",
        "term.input",
        vec![
            ("handle".into(), Value::Str(term_handle.clone())),
            (
                "text".into(),
                Value::Str(
                    "awk 'BEGIN{for(i=1;i<=30;i++) print \"BURST_LINE_\" i; print \"SENTINEL_ERR_AFTER_BURST\"}'\n"
                        .into(),
                ),
            ),
        ],
    )
    .await;

    let mut saw_gap_match = false;
    for _ in 0..80 {
        let payloads = received_watcher_payloads(&local.data_dir, local_sid, &local_fid);
        if payloads.iter().any(|c| {
            c["kind"] == "remote_watch_matched"
                && c["source_kind"] == "terminal"
                && c["gap_detected"] == true
                && format!("{c}").contains("SENTINEL_ERR_AFTER_BURST")
        }) {
            saw_gap_match = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        saw_gap_match,
        "complete remote terminal viewport turnover must deliver match with gap_detected=true; got: {:?}",
        received_watcher_payloads(&local.data_dir, local_sid, &local_fid)
    );

    // Now exit the remote PTY with non-zero status 42 -> must deliver exit_code=42 and transition to Exited!
    dispatch_pty(
        "pty_exit",
        "term.input",
        vec![
            ("handle".into(), Value::Str(term_handle)),
            ("text".into(), Value::Str("exit 42\n".into())),
        ],
    )
    .await;

    let mut saw_nonzero_exit = false;
    for _ in 0..80 {
        let payloads = received_watcher_payloads(&local.data_dir, local_sid, &local_fid);
        if payloads
            .iter()
            .any(|c| c["kind"] == "remote_watch_matched" && c["exit_code"] == 42)
        {
            saw_nonzero_exit = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        saw_nonzero_exit,
        "remote terminal non-zero exit must deliver exit_code=42; got: {:?}",
        received_watcher_payloads(&local.data_dir, local_sid, &local_fid)
    );

    let local_session_dir = local.worker_a.session_storage_dir().unwrap();
    let mut saw_exited_status = false;
    for _ in 0..40 {
        let recs = list_remote_mesh_watchers(&local_session_dir, local_fid.0.0, false);
        if recs
            .iter()
            .any(|r| r.watch_id == watch_uuid && r.status == MeshWatcherStatus::Exited)
        {
            saw_exited_status = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        saw_exited_status,
        "remote terminal watcher must transition to MeshWatcherStatus::Exited after exit"
    );

    drop(remote_worker);
    remote.shutdown().await;
}
