use std::collections::HashMap;

use atman_rt::ast::{File, FlowDecl};

use crate::error::RuntimeError;
use crate::event::{Event, EventSink, FlowRunId, FlowStatus, TurnId};
use crate::exec::exec_flow_with_linked_siblings;
use crate::invocation_env::InvocationEnv;
use crate::provider::ProviderRegistry;
use crate::provider_lifecycle::ProviderLifecycle;
use crate::session::Session;
use crate::source_program::{LinkedProgram, ModuleId};
use crate::tool::{ToolCtx, ToolRegistry};
use crate::value::Value;

#[derive(Clone, Default)]
pub struct RootInvocation {
    pub turn_id: Option<TurnId>,
    pub session: Option<std::sync::Arc<Session>>,
    pub first_run_id: Option<FlowRunId>,
    pub env: InvocationEnv,
    pub instance: Option<InstanceInvocation>,
}

/// Host-selected identity, authority ceiling, and cancellation for an admitted persistent turn.
///
/// The host verifies and durably admits the lease before execution. This binding does not grant root permissions or recover an interrupted turn.
#[derive(Clone)]
pub struct InstanceInvocation {
    pub lease: atman_rt::TurnLease<crate::event::AtmanUuid>,
    pub authority: crate::flow_authority::EffectiveAuthority,
    pub cancellation: tokio_util::sync::CancellationToken,
    storage: Option<crate::flow_runtime::FlowWorker>,
    options: Option<atman_rt::VmRunOptions>,
    session_start: bool,
    workspace: Option<crate::git_workspace::WorkspaceBinding>,
    started: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl InstanceInvocation {
    pub fn new(
        lease: atman_rt::TurnLease<crate::event::AtmanUuid>,
        authority: crate::flow_authority::EffectiveAuthority,
        cancellation: tokio_util::sync::CancellationToken,
    ) -> Self {
        Self {
            lease,
            authority,
            cancellation,
            storage: None,
            options: None,
            session_start: false,
            workspace: None,
            started: Default::default(),
        }
    }

    /// Bind execution to the journal's owned context and durable message publication.
    pub fn with_storage(
        mut self,
        storage: crate::flow_runtime::FlowWorker,
    ) -> Result<Self, RuntimeError> {
        if storage.address() != &self.lease.flow {
            return Err(RuntimeError::ToolFailed(
                "instance storage does not match its lease".into(),
            ));
        }
        self.storage = Some(storage);
        Ok(self)
    }

    pub(crate) fn with_workspace(
        mut self,
        workspace: Option<crate::git_workspace::WorkspaceBinding>,
    ) -> Self {
        self.workspace = workspace;
        self
    }

    fn claim(&self) -> Result<(), RuntimeError> {
        self.started
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .map(|_| ())
            .map_err(|_| {
                RuntimeError::ToolFailed("instance execution binding was already used".into())
            })
    }

    pub fn with_vm_options(mut self, options: atman_rt::VmRunOptions) -> Self {
        self.options = Some(options);
        self
    }

    pub(crate) fn with_session_start(mut self, enabled: bool) -> Self {
        self.session_start = enabled;
        self
    }
}

struct FlowSource<'a> {
    context_cleanup: bool,
    linked_program: Option<&'a LinkedProgram>,
    module: Option<ModuleId>,
    dir: Option<std::path::PathBuf>,
}

#[derive(Clone)]
pub struct Executor {
    pub tools: ToolRegistry,
    pub providers: ProviderRegistry,
    pub events: EventSink,
    pub tool_ctx: ToolCtx,
    pub safety: Option<crate::safety::SafetyConfig>,
    /// When set, relative `@` paths are resolved against this directory.
    pub source_dir: Option<std::path::PathBuf>,
}

impl Executor {
    pub fn new() -> Self {
        let tools = ToolRegistry::new();
        crate::tools::register_tier_zero(&tools);
        Self {
            tools,
            providers: ProviderRegistry::new(),
            events: EventSink::new(),
            tool_ctx: ToolCtx::new(),
            safety: None,
            source_dir: None,
        }
    }

    pub fn with_events(events: EventSink) -> Self {
        let tools = ToolRegistry::new();
        crate::tools::register_tier_zero(&tools);
        Self {
            tools,
            providers: ProviderRegistry::new(),
            events,
            tool_ctx: ToolCtx::new(),
            safety: None,
            source_dir: None,
        }
    }

    pub fn attach_provider_lifecycle(
        &mut self,
        hub: crate::config_hub::ConfigHub,
    ) -> Result<ProviderLifecycle, crate::provider_lifecycle::ProviderLifecycleError> {
        self.providers.attach_provider_lifecycle(hub)
    }

    pub fn provider_lifecycle(&self) -> Option<ProviderLifecycle> {
        self.providers.provider_lifecycle()
    }

    /// Validate persistent resource identity without binding a context or changing storage.
    pub fn validate_session_binding(
        &self,
        configuration: &crate::flow_store::SessionConfiguration,
        project: Option<&crate::storage::ProjectContext>,
    ) -> Result<(), RuntimeError> {
        if project != self.tool_ctx.project() {
            return Err(RuntimeError::ToolFailed(
                "executor project does not match the persistent session binding".into(),
            ));
        }
        validate_provider_binding(&self.providers, configuration)
    }

    pub fn with_safety(mut self, safety: crate::safety::SafetyConfig) -> Self {
        self.safety = Some(safety);
        self
    }

    pub async fn run(
        &self,
        file: &File,
        flow_name: &str,
        args: Vec<(String, Value)>,
    ) -> Result<Value, RuntimeError> {
        self.run_in_turn(file, flow_name, args, None, None).await
    }

    pub async fn run_in_turn(
        &self,
        file: &File,
        flow_name: &str,
        args: Vec<(String, Value)>,
        turn_id: Option<TurnId>,
        session: Option<std::sync::Arc<Session>>,
    ) -> Result<Value, RuntimeError> {
        self.run_with_invocation(
            file,
            flow_name,
            args,
            RootInvocation {
                turn_id,
                session,
                ..RootInvocation::default()
            },
        )
        .await
    }

    pub async fn run_in_turn_with_env(
        &self,
        file: &File,
        flow_name: &str,
        args: Vec<(String, Value)>,
        turn_id: Option<TurnId>,
        session: Option<std::sync::Arc<Session>>,
        invocation_env: InvocationEnv,
    ) -> Result<Value, RuntimeError> {
        self.run_with_invocation(
            file,
            flow_name,
            args,
            RootInvocation {
                turn_id,
                session,
                env: invocation_env,
                ..RootInvocation::default()
            },
        )
        .await
    }

    pub async fn run_in_turn_with_run_id(
        &self,
        file: &File,
        flow_name: &str,
        args: Vec<(String, Value)>,
        turn_id: Option<TurnId>,
        session: Option<std::sync::Arc<Session>>,
        first_run_id: Option<FlowRunId>,
    ) -> Result<Value, RuntimeError> {
        self.run_with_invocation(
            file,
            flow_name,
            args,
            RootInvocation {
                turn_id,
                session,
                first_run_id,
                ..RootInvocation::default()
            },
        )
        .await
    }

    pub async fn run_with_invocation(
        &self,
        file: &File,
        flow_name: &str,
        args: Vec<(String, Value)>,
        invocation: RootInvocation,
    ) -> Result<Value, RuntimeError> {
        let program = crate::source_program::link_inline(file.clone())
            .map_err(|error| RuntimeError::ToolFailed(error.to_string()))?;
        self.run_linked_with_invocation(&program, flow_name, args, invocation)
            .await
    }

    pub async fn run_linked_in_turn_with_env(
        &self,
        program: &LinkedProgram,
        flow_name: &str,
        args: Vec<(String, Value)>,
        turn_id: Option<TurnId>,
        session: Option<std::sync::Arc<Session>>,
        invocation_env: InvocationEnv,
    ) -> Result<Value, RuntimeError> {
        self.run_linked_with_invocation(
            program,
            flow_name,
            args,
            RootInvocation {
                turn_id,
                session,
                env: invocation_env,
                ..RootInvocation::default()
            },
        )
        .await
    }

    pub async fn run_linked_with_invocation(
        &self,
        program: &LinkedProgram,
        flow_name: &str,
        args: Vec<(String, Value)>,
        mut invocation: RootInvocation,
    ) -> Result<Value, RuntimeError> {
        if let Some(binding) = &invocation.instance {
            if let Some(storage) = &binding.storage {
                let context = storage.context();
                if invocation
                    .session
                    .as_ref()
                    .is_some_and(|session| !std::sync::Arc::ptr_eq(session, &context))
                {
                    return Err(RuntimeError::ToolFailed(
                        "instance storage owns a different context".into(),
                    ));
                }
                invocation.session = Some(context);
            }
            if invocation
                .turn_id
                .as_ref()
                .is_some_and(|id| id != &binding.lease.turn)
                || invocation
                    .first_run_id
                    .as_ref()
                    .is_some_and(|id| id != &binding.lease.run)
                || invocation
                    .session
                    .as_ref()
                    .is_some_and(|session| session.flow_instance() != Some(&binding.lease.flow))
            {
                return Err(RuntimeError::ToolFailed(
                    "invocation context does not match its instance lease".into(),
                ));
            }
            invocation.turn_id = Some(binding.lease.turn.clone());
            invocation.first_run_id = Some(binding.lease.run.clone());
        } else if invocation
            .session
            .as_ref()
            .is_some_and(|session| session.flow_instance().is_some())
        {
            return Err(RuntimeError::ToolFailed(
                "instance context requires an explicit execution binding".into(),
            ));
        }
        if let Some(session) = &invocation.session {
            session.bind_executor(self)?;
        }
        let mut _execution_owner = None;
        if let Some(binding) = &invocation.instance {
            binding.claim()?;
            if let Some(storage) = &binding.storage {
                _execution_owner = Some(
                    storage
                        .validate_execution(binding.lease.clone())
                        .await
                        .map_err(|error| RuntimeError::ToolFailed(error.to_string()))?,
                );
            }
        }
        let mut executor = self.clone();
        if let Some(binding) = &invocation.instance {
            if let Some(storage) = &binding.storage {
                storage.bind_resources(&mut executor.tool_ctx);
                executor.tool_ctx.workspace = binding.workspace.clone();
                executor.events = storage.execution_sink(binding.lease.clone(), &self.events);
            } else {
                executor.tool_ctx.bg_registry = None;
                executor.tool_ctx.term_registry = None;
                executor.tool_ctx.task_registry = None;
            }
        }
        let persistent = invocation
            .instance
            .as_ref()
            .is_some_and(|binding| binding.storage.is_some());
        let (lifecycle_tx, mut lifecycle_rx) = tokio::sync::mpsc::unbounded_channel();
        if persistent {
            executor.tool_ctx.lifecycle_fire_tx = Some(lifecycle_tx);
            // All runs in this turn share one visible entry, including host hooks.
            let binding = invocation.instance.as_ref().expect("persistent invocation");
            let session = invocation.session.as_ref().expect("persistent context");
            let entry_id = binding.lease.flow.instance_id.to_string();
            let entry = session.flow_registry.create_entry_with_workspace(
                entry_id.clone(),
                session.goal().unwrap_or_else(|| flow_name.to_owned()),
                String::new(),
                binding.lease.run.clone(),
                binding.workspace.clone(),
            );
            if binding.workspace.is_some() {
                *entry.workspace_state.lock().unwrap() =
                    Some(crate::git_workspace::WorkspaceState::Bound);
            }
            if program
                .entry_flow(flow_name)
                .and_then(|id| program.flow(&id))
                .is_some_and(crate::goal::is_managed)
            {
                let _ = entry.goal_control.set(session.goal_control.clone());
            }
            executor.tool_ctx.agent_entry = Some(entry);
            session.set_current_root(entry_id);
        }
        let executor = &executor;
        if let Some(session) = &invocation.session
            && program
                .entry_flow(flow_name)
                .and_then(|id| program.flow(&id))
                .is_some_and(crate::goal::is_managed)
        {
            *session.goal_turn.lock().unwrap() = Some(crate::goal::GoalTurn {
                program: program.clone(),
                flow_name: flow_name.into(),
                args: args.clone(),
                env: invocation.env.clone(),
            });
        }
        // Keep the execution state machine out of its callers' suspended stack frames.
        let execution = Box::pin(async {
            if persistent {
                if invocation
                    .instance
                    .as_ref()
                    .is_some_and(|binding| binding.session_start)
                {
                    executor
                        .fire_invocation_hook(
                            &invocation,
                            atman_rt::ast::LifecycleEvent::SessionStart,
                        )
                        .await;
                }
                executor
                    .fire_invocation_hook(&invocation, atman_rt::ast::LifecycleEvent::TurnStart)
                    .await;
            }
            let result = executor
                .run_linked_body(
                    program,
                    flow_name,
                    args,
                    &invocation,
                    invocation.first_run_id.clone(),
                    false,
                )
                .await;
            if let Some(binding) = &invocation.instance
                && let Some(storage) = &binding.storage
            {
                if !storage
                    .begin_finishing(binding.lease.clone())
                    .await
                    .map_err(|error| RuntimeError::ToolFailed(error.to_string()))?
                {
                    return result;
                }
                while let Ok(event) = lifecycle_rx.try_recv() {
                    if event == atman_rt::ast::LifecycleEvent::ContextCompact {
                        executor.fire_invocation_hook(&invocation, event).await;
                    }
                }
                executor
                    .fire_invocation_hook(&invocation, atman_rt::ast::LifecycleEvent::TurnEnd)
                    .await;
            }
            result
        });
        if let Some(binding) = &invocation.instance
            && let Some(storage) = &binding.storage
        {
            crate::flow_runtime::execution::drive(
                storage,
                &binding.lease,
                &binding.cancellation,
                execution,
            )
            .await?
        } else {
            execution.await
        }
    }

    async fn fire_invocation_hook(
        &self,
        invocation: &RootInvocation,
        event: atman_rt::ast::LifecycleEvent,
    ) {
        let Some(hooks) = &self.tool_ctx.lifecycle_hooks else {
            return;
        };
        // Host hooks are non-reentrant; compacting inside a hook cannot enqueue more hooks.
        let mut executor = self.clone();
        executor.tool_ctx.lifecycle_fire_tx = None;
        let executor = &executor;
        let context_cleanup = matches!(
            event,
            atman_rt::ast::LifecycleEvent::ContextCompact | atman_rt::ast::LifecycleEvent::TurnEnd
        );
        hooks
            .fire_with(event, |program, name| async move {
                executor
                    .run_linked_body(
                        &program,
                        &name,
                        Vec::new(),
                        invocation,
                        None,
                        context_cleanup,
                    )
                    .await
            })
            .await;
    }

    /// Execute under an already claimed invocation. Only the outer entry drives its lease.
    async fn run_linked_body(
        &self,
        program: &LinkedProgram,
        flow_name: &str,
        args: Vec<(String, Value)>,
        invocation: &RootInvocation,
        mut next_run_id: Option<FlowRunId>,
        context_cleanup: bool,
    ) -> Result<Value, RuntimeError> {
        if invocation
            .instance
            .as_ref()
            .is_some_and(|binding| binding.cancellation.is_cancelled())
        {
            return Err(RuntimeError::Cancelled(
                "instance turn was cancelled".into(),
            ));
        }
        let flows = program.flatten_flows();
        let _redirect_scope = invocation
            .instance
            .as_ref()
            .and_then(|binding| {
                binding
                    .storage
                    .as_ref()
                    .map(|worker| worker.expose_redirect_entries(binding.lease.clone(), program))
            })
            .transpose()
            .map_err(|error| RuntimeError::ToolFailed(error.to_string()))?;
        let outcome = atman_rt::run_redirects(
            flow_name.to_string(),
            args,
            crate::flow_runtime::redirect::MAX_LINKED_RUNS,
            |current, current_args| {
                let run_id = next_run_id.take();
                let flows = &flows;
                async move {
                    if invocation
                        .instance
                        .as_ref()
                        .is_some_and(|binding| binding.cancellation.is_cancelled())
                    {
                        return Err(RuntimeError::Cancelled(
                            "instance turn was cancelled".into(),
                        ));
                    }
                    let id = program
                        .entry_flow(&current)
                        .ok_or_else(|| RuntimeError::UndefinedTool(format!("flow `{current}`")))?;
                    let flow = program
                        .flow(&id)
                        .ok_or_else(|| RuntimeError::UndefinedTool(format!("flow `{current}`")))?;
                    let outcome = self
                        .run_flow(
                            flow,
                            current_args,
                            flows,
                            invocation,
                            run_id,
                            FlowSource {
                                context_cleanup,
                                linked_program: Some(program),
                                module: Some(id.module),
                                dir: program
                                    .source_dir(&id)
                                    .map(std::path::Path::to_path_buf)
                                    .or_else(|| self.source_dir.clone()),
                            },
                        )
                        .await;
                    if let Some(binding) = &invocation.instance
                        && let Some(target) = binding
                            .storage
                            .as_ref()
                            .and_then(|worker| worker.take_applied_redirect(&binding.lease))
                    {
                        return Err(if binding.cancellation.is_cancelled() {
                            RuntimeError::Cancelled("instance turn was cancelled".into())
                        } else {
                            RuntimeError::Redirect(target)
                        });
                    }
                    outcome
                }
            },
            |error| match error {
                RuntimeError::Redirect(target) => Some(target.clone()),
                _ => None,
            },
        )
        .await;
        match outcome {
            atman_rt::RedirectOutcome::Completed(result) => result,
            atman_rt::RedirectOutcome::LimitExceeded => Err(RuntimeError::ToolFailed(
                "redirect chain exceeded max depth (5)".into(),
            )),
        }
    }

    async fn run_flow(
        &self,
        flow: &FlowDecl,
        args: Vec<(String, Value)>,
        flows: &HashMap<String, FlowDecl>,
        invocation: &RootInvocation,
        run_id: Option<FlowRunId>,
        source: FlowSource<'_>,
    ) -> Result<Value, RuntimeError> {
        let turn_id = invocation.turn_id.clone();
        let session = invocation.session.clone();
        if let Some(session) = session.as_ref() {
            session.set_tool_output_budget(self.tool_ctx.tool_output_budget);
        }
        let run_id = run_id.unwrap_or_else(FlowRunId::now);
        let task_label = root_task_label(
            &flow.name.name,
            &args,
            session.as_ref().and_then(|session| session.goal()),
        );
        let flow_cancel = invocation
            .instance
            .as_ref()
            .map(|binding| binding.cancellation.clone())
            .or_else(|| session.as_ref().map(|s| s.flow_cancel_token()))
            .unwrap_or_default();
        let flow_registry = session
            .as_ref()
            .map(|session| std::sync::Arc::clone(&session.flow_registry))
            .or_else(|| self.tool_ctx.flow_registry.clone())
            .unwrap_or_else(|| std::sync::Arc::new(crate::tools::agent_ctrl::FlowRegistry::new()));
        // The broker authenticates against a specific registry, so an inherited
        // broker is only reusable when it is bound to the registry resolved above.
        // Otherwise mint one for this registry, keeping standalone runs (no session)
        // on the same permission pipeline as session-backed runs.
        let permission_broker = session
            .as_ref()
            .map(|session| session.permission_broker())
            .or_else(|| {
                self.tool_ctx
                    .permission_broker
                    .clone()
                    .filter(|broker| broker.is_for_registry(&flow_registry))
            })
            .unwrap_or_else(|| {
                crate::permission::PermissionBroker::shared(std::sync::Arc::clone(&flow_registry))
            });
        let session_id = invocation
            .instance
            .as_ref()
            .map(|binding| binding.lease.flow.session_id.to_string())
            .or_else(|| session.as_ref().map(|session| session.id().to_string()))
            .or_else(|| self.tool_ctx.session_id.clone())
            .unwrap_or_else(|| format!("standalone-{}", uuid::Uuid::now_v7()));
        let trust = session
            .as_ref()
            .map(|session| session.trust_config())
            .or_else(|| self.tool_ctx.trust.clone())
            .unwrap_or_default();
        let workspace_root = self
            .tool_ctx
            .workspace
            .as_ref()
            .map(|binding| binding.path.clone())
            .or_else(|| self.tool_ctx.fs_access.workspace.clone());
        let (identity, lifecycle_guard) = if let Some(binding) = &invocation.instance {
            let mut authority = binding.authority.clone();
            authority.shell &= crate::flow_authority::contract_allows_shell(flow.contract.as_ref());
            match &binding.storage {
                Some(worker) => {
                    flow_registry
                        .register_owned_instance(worker, run_id.clone(), authority)
                        .await?
                }
                None => {
                    let identity = flow_registry.register_instance(
                        binding.lease.flow.clone(),
                        run_id.clone(),
                        authority,
                    )?;
                    (identity, flow_registry.lifecycle_guard(&run_id))
                }
            }
        } else {
            let identity = flow_registry.register_root(
                session_id.clone(),
                run_id.clone(),
                crate::flow_authority::EffectiveAuthority::root(
                    &trust,
                    crate::flow_authority::contract_allows_shell(flow.contract.as_ref()),
                    workspace_root,
                ),
            )?;
            (identity, flow_registry.lifecycle_guard(&run_id))
        };
        let task_id = self.tool_ctx.task_registry.as_ref().map(|tr| {
            tr.register_flow_with_run_id(
                task_label,
                run_id.0.to_string(),
                session_id.clone(),
                flow_cancel.clone(),
                None,
                run_id.clone(),
            )
        });
        let lifecycle = atman_rt::FlowLifecycle::new(atman_rt::FlowStartFact {
            run_id: run_id.clone(),
            flow_name: flow.name.name.clone(),
            parent_run_id: None,
            parent_node_id: None,
            spawned: false,
        });
        let body_session = session.clone();
        let body_run_id = run_id.clone();
        let body_flow_cancel = flow_cancel.clone();
        let body_task_id = task_id.clone();
        let invocation_env = invocation.env.clone();
        let finish_session = session.clone();
        lifecycle
            .run(
                |start| {
                    self.events.emit(start.clone().into());
                    if let Some(sess) = session.as_ref() {
                        let _ = sess.stream_tx().send(start.into());
                    }
                    let graph = crate::nodegraph::extract_graph(flow);
                    self.events.emit(Event::FlowGraph {
                        run_id: run_id.clone(),
                        graph: graph.clone(),
                    });
                    if let Some(sess) = session.as_ref() {
                        let _ = sess
                            .stream_tx()
                            .send(crate::stream::StreamFrame::FlowGraph {
                                run_id: run_id.0.to_string(),
                                graph,
                            });
                    }
                },
                move || async move {
                    let result = async move {
                        // Root's tool_ctx carries session stream_tx so emit sites use
                        // tool_ctx.stream_tx uniformly.
                        let mut tool_ctx =
                            self.tool_ctx.clone().with_invocation_env(invocation_env);
                        tool_ctx.peer_client = invocation
                            .instance
                            .as_ref()
                            .and_then(|binding| {
                                binding.storage.as_ref().map(|worker| (binding, worker))
                            })
                            .map(|(binding, worker)| worker.peer_client(binding.lease.clone()))
                            .transpose()
                            .map_err(|error| RuntimeError::ToolFailed(error.to_string()))?
                            .flatten()
                            .map(|client| {
                                if source.context_cleanup {
                                    client.for_cleanup(identity.run_id.clone())
                                } else {
                                    client
                                }
                            });
                        tool_ctx.vm_run_options = invocation
                            .instance
                            .as_ref()
                            .and_then(|binding| binding.options);
                        tool_ctx.instance_publication =
                            invocation.instance.as_ref().and_then(|binding| {
                                binding.storage.clone().map(|worker| {
                                    crate::flow_runtime::InstancePublication {
                                        worker,
                                        lease: binding.lease.clone(),
                                    }
                                })
                            });
                        tool_ctx.model_tool_exposures = Some(Default::default());
                        tool_ctx.flow_registry = Some(std::sync::Arc::clone(&flow_registry));
                        tool_ctx.permission_broker =
                            Some(std::sync::Arc::clone(&permission_broker));
                        tool_ctx.trust = Some(trust);
                        if identity.instance.is_some() {
                            let root = identity.effective_authority.workspace_root.as_deref();
                            tool_ctx.fs_access.workspace = root.map(std::path::Path::to_path_buf);
                            if tool_ctx.workspace.as_ref().is_some_and(|workspace| {
                                root.is_none_or(|root| {
                                    crate::fs_access::canonicalize_stable(&workspace.path)
                                        != crate::fs_access::canonicalize_stable(root)
                                })
                            }) {
                                // A host's checkout metadata must not claim ownership of another instance's directory.
                                tool_ctx.workspace = None;
                            }
                        }
                        tool_ctx.flow_identity = Some(identity);
                        tool_ctx.flow_run_id = Some(body_run_id.clone());
                        tool_ctx.session_id = Some(session_id);
                        if let Some(sess) = body_session.as_ref() {
                            if crate::goal::is_managed(flow) {
                                tool_ctx.goal_control = Some(sess.goal_control.clone());
                                tool_ctx.goal_resume_allowed = sess
                                    .messages_handle()
                                    .lock()
                                    .unwrap()
                                    .iter()
                                    .rev()
                                    .find(|message| {
                                        message.role == crate::message::MessageRole::User
                                    })
                                    .is_some_and(|message| {
                                        message.origin == crate::message::MessageOrigin::User
                                    });
                            }
                            tool_ctx.stream_tx = Some(sess.stream_tx());
                            tool_ctx.session_messages_handle = Some(sess.messages_handle());
                            if invocation
                                .instance
                                .as_ref()
                                .is_none_or(|binding| binding.storage.is_none())
                            {
                                let entry_id = sess
                                    .flow_instance()
                                    .map(|address| address.instance_id.to_string())
                                    .unwrap_or_else(|| "root".to_string());
                                let root_entry = sess.flow_registry.create_entry(
                                    entry_id.clone(),
                                    sess.goal().unwrap_or_else(|| flow.name.name.clone()),
                                    String::new(),
                                    body_run_id.clone(),
                                );
                                if let Some(control) = &tool_ctx.goal_control {
                                    let _ = root_entry.goal_control.set(control.clone());
                                }
                                tool_ctx.agent_entry = Some(root_entry);
                                sess.set_current_root(entry_id);
                            }
                        }
                        let _goal_turn = tool_ctx.goal_control.as_ref().map(|g| g.start_turn());
                        if let Some(control) = &tool_ctx.goal_control {
                            control.record_turn(
                                turn_id.clone().or_else(|| {
                                    body_session.as_ref().and_then(|s| s.current_turn())
                                }),
                                body_run_id.clone(),
                            );
                        }
                        let result = exec_flow_with_linked_siblings(
                            flow,
                            args,
                            &self.tools,
                            &tool_ctx,
                            &self.providers,
                            flows,
                            Some(&self.events),
                            turn_id,
                            Some(body_run_id),
                            body_session.clone(),
                            body_flow_cancel.clone(),
                            self.safety.as_ref(),
                            source.dir,
                            source.linked_program,
                            source.module,
                        )
                        .await;
                        if let Err(RuntimeError::Cancelled(_)) = &result {
                            let suicide =
                                body_task_id.as_ref().and_then(|id| {
                                    self.tool_ctx
                                        .task_registry
                                        .as_ref()
                                        .and_then(|tr| tr.lookup(id))
                                        .and_then(|snap| snap.termination)
                                }) == Some(crate::task_registry::TaskTermination::Suicide);
                            if suicide {
                                return Err(RuntimeError::Cancelled(
                                    "flow terminated by suicide".into(),
                                ));
                            }
                        }
                        result
                    }
                    .await;
                    lifecycle_guard
                        .finish()
                        .await
                        .map_err(|error| RuntimeError::ToolFailed(error.to_string()))?;
                    result
                },
                |result| {
                    FlowStatus::from(atman_rt::classify_result(result, |error| {
                        matches!(error, RuntimeError::Cancelled(_))
                    }))
                },
                move |end, _result| {
                    let status = end.status.clone();
                    let cancelled = matches!(status, FlowStatus::Cancelled);
                    let suicide = task_id.as_ref().and_then(|id| {
                        self.tool_ctx
                            .task_registry
                            .as_ref()
                            .and_then(|tr| tr.lookup(id))
                            .and_then(|snap| snap.termination)
                    }) == Some(crate::task_registry::TaskTermination::Suicide);
                    if let (Some(tr), Some(tid)) = (self.tool_ctx.task_registry.as_ref(), &task_id)
                    {
                        let ts = match &status {
                            FlowStatus::Ok => crate::task_registry::TaskStatus::Ok,
                            FlowStatus::Cancelled => crate::task_registry::TaskStatus::Killed,
                            FlowStatus::Errored { .. } => crate::task_registry::TaskStatus::Err,
                        };
                        tr.finish(tid, ts);
                    }
                    let done_run_id = end.run_id.0.to_string();
                    let done_flow_name = end.flow_name.clone();
                    self.events.emit(end.into());
                    if let Some(sess) = finish_session.as_ref() {
                        let _ = sess.stream_tx().send(crate::stream::StreamFrame::FlowDone {
                            run_id: done_run_id,
                            flow_name: done_flow_name,
                            ok: matches!(status, FlowStatus::Ok),
                            cancelled,
                            suicide,
                        });
                    }
                },
            )
            .await
    }
}

impl Default for Executor {
    fn default() -> Self {
        Self::new()
    }
}

fn root_task_label(
    flow_name: &str,
    args: &[(String, Value)],
    session_goal: Option<String>,
) -> String {
    const USER_TEXT_KEYS: &[&str] = &["input", "prompt", "goal", "task", "message", "query"];

    let named_user_text = USER_TEXT_KEYS.iter().find_map(|wanted| {
        args.iter().find_map(|(name, value)| {
            (name == wanted)
                .then_some(value)
                .and_then(|value| match value {
                    Value::Str(value) => crate::task_registry::normalize_task_label(value),
                    _ => None,
                })
        })
    });
    named_user_text
        .or_else(|| {
            args.iter().find_map(|(_, value)| match value {
                Value::Str(value) => crate::task_registry::normalize_task_label(value),
                _ => None,
            })
        })
        .or_else(|| {
            session_goal
                .as_deref()
                .and_then(crate::task_registry::normalize_task_label)
        })
        .unwrap_or_else(|| flow_name.to_owned())
}

pub(crate) fn validate_provider_binding(
    providers: &ProviderRegistry,
    configuration: &crate::flow_store::SessionConfiguration,
) -> Result<(), RuntimeError> {
    use crate::flow_store::SessionConfiguration;
    let current = providers
        .provider_lifecycle()
        .map(|lifecycle| lifecycle.config_hub().source());
    let matches = match (configuration, &current) {
        (SessionConfiguration::HostProvided, None) => true,
        (SessionConfiguration::Atman(expected), Some(actual)) => expected == actual,
        _ => false,
    };
    if matches {
        Ok(())
    } else {
        Err(RuntimeError::ToolFailed(
            "provider configuration does not match the persistent session source".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attached_provider_lifecycle_uses_and_retains_the_executor_registry() {
        let dir = tempfile::tempdir().unwrap();
        let hub = crate::config_hub::ConfigHub::from_config_dir(dir.path());
        let mut executor = Executor::new();
        executor.providers = ProviderRegistry::with_models(hub.models().clone());
        let lifecycle = executor.attach_provider_lifecycle(hub).unwrap();

        assert!(
            lifecycle
                .provider_registry()
                .shares_storage_with(&executor.providers)
        );
        executor.tool_ctx = ToolCtx::new();
        assert!(executor.provider_lifecycle().is_some());
        let cloned = executor.clone();
        drop(lifecycle);
        drop(executor);
        assert!(cloned.provider_lifecycle().is_some());
    }

    #[test]
    fn provider_lifecycle_rejects_repeated_attachment() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let hub = crate::config_hub::ConfigHub::from_config_dir(first.path());
        let mut executor = Executor::new();
        executor.providers = ProviderRegistry::with_models(hub.models().clone());
        executor.attach_provider_lifecycle(hub).unwrap();

        assert!(matches!(
            executor.attach_provider_lifecycle(crate::config_hub::ConfigHub::from_config_dir(
                second.path()
            )),
            Err(crate::provider_lifecycle::ProviderLifecycleError::AlreadyAttached)
        ));
    }

    #[test]
    fn root_task_title_prefers_named_user_text() {
        let args = vec![
            ("model".into(), Value::Str("gpt-example".into())),
            ("input".into(), Value::Str("  检查   当前项目  ".into())),
        ];

        assert_eq!(
            root_task_label("agent", &args, Some("旧目标".into())),
            "检查 当前项目"
        );
    }

    #[test]
    fn root_task_title_falls_back_to_goal_then_flow_name() {
        assert_eq!(
            root_task_label("agent", &[], Some("  完成   审计 ".into())),
            "完成 审计"
        );
        assert_eq!(root_task_label("agent", &[], None), "agent");
    }

    #[tokio::test]
    async fn root_invocation_projects_tool_output_budget_into_session() {
        let budget = crate::tools::tool_output::ToolOutputBudget {
            max_lines: 7,
            max_bytes: 777,
            max_line_bytes: 111,
        };
        let mut executor = Executor::new();
        executor.tool_ctx.tool_output_budget = budget;
        let session = std::sync::Arc::new(Session::open_ephemeral());
        let file = atman_rt::parse_file(
            r#"flow start() -> string {
    return "ok"
}"#,
        )
        .unwrap();

        executor
            .run_in_turn(&file, "start", Vec::new(), None, Some(session.clone()))
            .await
            .unwrap();

        assert_eq!(session.tool_output_budget(), budget);
    }
}
