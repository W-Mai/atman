//! ACP stdio uses the same durable owners as the native CLI.

use std::{
    collections::{HashMap, HashSet},
    future::Future,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, atomic::AtomicBool},
};

use agent_client_protocol::{
    Agent, ConnectTo, Error, RequestCancellation, RequestCancellationHandle, Stdio,
};
use anyhow::{Context, ensure};
use atman_rt::{
    RunId,
    instance::{Interruption, TurnOutcome},
};
use atman_runtime::{
    event::AtmanUuid,
    flow_runtime::catalog::SessionCatalog,
    flow_runtime::source_capture::ConversationCutoff,
    flow_store::{
        completion::Completion, inbox::UserContent, input_observation::InputDisposition,
        local_operator::LocalOperator,
    },
    mcp::McpServerConfig,
    message::{ImageData, ImageSource},
    provider::ReasoningSelection,
    tool::Tier,
};
use tokio::sync::{Mutex, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::peer_repl::acp_host::{Host, Session, provider_routes::ProviderRoutes};
use foreground::Foreground;
use interactions::{ApprovalChoice, Approvals, Forms, PendingApproval};
use observation::{Observation, Update};
use prompt_queue::{PromptQueue, PromptSlot, QueuedPrompt};
use subagents::SubagentControls;

mod child_requests;
mod editor_resources;
mod elicitation;
mod foreground;
mod interactions;
mod observation;
mod owner;
mod prompt_queue;
mod settings;
mod subagents;
pub(crate) mod takeover;
pub(crate) use takeover::{AttachTarget, connect_native};
mod terminals;
mod v1;
mod v2;

fn ssh_command(
    destination: &str,
    remote_atman: Option<&str>,
    attach: Option<AttachTarget>,
) -> anyhow::Result<Command> {
    ensure!(
        !destination.is_empty()
            && !destination
                .chars()
                .any(|c| c.is_whitespace() || c.is_control()),
        "invalid SSH destination"
    );
    let mut remote = match remote_atman {
        Some(path) => {
            ensure!(
                path.starts_with('/') && !path.chars().any(char::is_control),
                "remote Atman path must be absolute"
            );
            format!("'{}' acp", path.replace('\'', "'\\''"))
        }
        None => "atman acp".into(),
    };
    if let Some(target) = attach {
        use std::fmt::Write;
        write!(&mut remote, " --attach {}", target.session)?;
        if let Some(flow) = target.flow {
            write!(&mut remote, " --flow {flow}")?;
        }
    }
    let mut command = Command::new("ssh");
    command.args(["-T", "-o", "BatchMode=yes", "--", destination, &remote]);
    Ok(command)
}

/// Preserve the editor pipes as the ACP transport in both directions.
pub(crate) fn run_over_ssh(
    destination: &str,
    remote_atman: Option<&str>,
    attach: Option<AttachTarget>,
) -> anyhow::Result<()> {
    let mut command = ssh_command(destination, remote_atman, attach)?;
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;

        Err(command.exec()).context("start the SSH transport for ACP")
    }
    #[cfg(not(unix))]
    {
        let status = atman_runtime::platform::with_process_creation(|| command.spawn())
            .context("start the SSH transport for ACP")?
            .wait()
            .context("wait for the SSH transport for ACP")?;
        ensure!(status.success(), "ACP SSH transport exited with {status}");
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn remote_acp_preserves_ssh_and_remote_command_boundaries() {
    let command = ssh_command(
        "editor@example.invalid",
        Some("/opt/Atman's files/atman"),
        None,
    )
    .unwrap();
    assert_eq!(command.get_program(), "ssh");
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        [
            "-T",
            "-o",
            "BatchMode=yes",
            "--",
            "editor@example.invalid",
            "'/opt/Atman'\\''s files/atman' acp",
        ]
    );
    assert!(ssh_command("editor host", None, None).is_err());
    assert!(ssh_command("host", Some("atman"), None).is_err());
}

pub(crate) async fn run(root: &Path) -> anyhow::Result<()> {
    run_connected(
        root,
        Host::new(root),
        Stdio::new(),
        CancellationToken::new(),
    )
    .await
}

pub(crate) async fn run_connected(
    root: &Path,
    host: Host,
    transport: impl ConnectTo<agent_client_protocol::Agent>,
    stop: CancellationToken,
) -> anyhow::Result<()> {
    let state = Arc::new(State {
        host,
        data_root: root.to_owned(),
        bindings: Mutex::new(HashMap::new()),
        forms_enabled: AtomicBool::new(false),
        auth_locked: AtomicBool::new(false),
        subagents_enabled: AtomicBool::new(false),
        cursors_enabled: AtomicBool::new(false),
        provider_operations: Mutex::new(()),
        editor_capabilities: std::sync::Mutex::new(None),
    });
    let router = Agent
        .protocol_router()
        .with_v1(v1::handlers(state.clone()))
        .with_v2(v2::handlers(state.clone()));
    let result = tokio::select! {
        _ = stop.cancelled() => Ok(()),
        result = router.connect_to(transport) => result,
    };
    for binding in state.bindings.lock().await.values() {
        binding.lifetime.cancel();
    }
    let shutdown = state.host.shutdown().await;
    result?;
    shutdown
}

struct State {
    host: Host,
    data_root: PathBuf,
    bindings: Mutex<HashMap<Uuid, Arc<Binding>>>,
    forms_enabled: AtomicBool,
    auth_locked: AtomicBool,
    subagents_enabled: AtomicBool,
    cursors_enabled: AtomicBool,
    provider_operations: Mutex<()>,
    editor_capabilities:
        std::sync::Mutex<Option<agent_client_protocol::v1::schema::ClientCapabilities>>,
}

impl State {
    async fn list_providers(
        &self,
    ) -> Result<Vec<crate::peer_repl::acp_host::provider_routes::ProviderView>, Error> {
        let _operation = self.provider_operations.lock().await;
        self.check_auth()?;
        let host = self.host.clone();
        tokio::task::spawn_blocking(move || host.provider_routes.list(&host.provider_config()?))
            .await
            .map_err(runtime_error)?
            .map_err(runtime_error)
    }

    async fn set_provider(
        &self,
        id: String,
        protocol: crate::peer_repl::acp_host::provider_routes::Protocol,
        base_url: String,
        headers: Vec<(String, String)>,
    ) -> Result<(), Error> {
        let _operation = self.provider_operations.lock().await;
        self.check_auth()?;
        let host = self.host.clone();
        tokio::task::spawn_blocking(move || {
            host.provider_routes
                .set(&host.provider_config()?, id, protocol, base_url, headers)
        })
        .await
        .map_err(runtime_error)?
        .map_err(invalid)
    }

    async fn disable_provider(&self, id: String) -> Result<(), Error> {
        let _operation = self.provider_operations.lock().await;
        self.check_auth()?;
        let host = self.host.clone();
        tokio::task::spawn_blocking(move || {
            host.provider_routes.disable(&host.provider_config()?, id)
        })
        .await
        .map_err(runtime_error)?
        .map_err(runtime_error)
    }

    fn check_auth(&self) -> Result<(), Error> {
        if self.auth_locked.load(std::sync::atomic::Ordering::Acquire) {
            Err(Error::auth_required())
        } else {
            Ok(())
        }
    }

    async fn login(&self, method: &str) -> Result<(), Error> {
        settings::browser_login(self.host.clone(), method).await?;
        self.auth_locked
            .store(false, std::sync::atomic::Ordering::Release);
        Ok(())
    }

    async fn logout(&self) -> Result<(), Error> {
        self.auth_locked
            .store(true, std::sync::atomic::Ordering::Release);
        {
            let _operation = self.provider_operations.lock().await;
            self.host.provider_routes.clear();
        }
        let mut error = None;
        let sessions: Vec<_> = self.bindings.lock().await.keys().copied().collect();
        for id in sessions {
            if let Err(close) = self.close(id).await {
                error.get_or_insert(close);
            }
        }
        error.map_or(Ok(()), Err)
    }

    async fn attach(
        &self,
        id: Option<Uuid>,
        cwd: &Path,
        mcp: Vec<McpServerConfig>,
        replay: bool,
    ) -> Result<(Arc<Binding>, Observation), Error> {
        self.check_auth()?;
        if !cwd.is_absolute() {
            return Err(invalid("session working directory must be absolute"));
        }
        let mut names = HashSet::new();
        if mcp.iter().any(|server| !names.insert(&server.name)) {
            return Err(invalid("MCP server names must be unique"));
        }
        let mut bindings = self.bindings.lock().await;
        self.check_auth()?;
        if let Some(id) = id
            && bindings.contains_key(&id)
        {
            return Err(invalid("session is already attached"));
        }
        if self.host.is_native() && !bindings.is_empty() {
            return Err(invalid(
                "native Session is already attached to this connection",
            ));
        }
        let session = match id {
            Some(id) => self.host.load(id, Some(cwd), mcp).await,
            None => self.host.create(cwd, mcp).await,
        }
        .map_err(runtime_error)?;
        self.bind_session(&mut bindings, session, replay).await
    }

    async fn bind_session(
        &self,
        bindings: &mut HashMap<Uuid, Arc<Binding>>,
        session: Session,
        replay: bool,
    ) -> Result<(Arc<Binding>, Observation), Error> {
        let observed = async {
            let mut observer = Observation::open(&session.worker, replay).await?;
            observer.enable_history_images(SessionCatalog::new(None, Some(self.data_root.clone())));
            let children = if self
                .subagents_enabled
                .load(std::sync::atomic::Ordering::Acquire)
            {
                Some(observer.enable_subagents().await?)
            } else {
                None
            };
            Ok::<_, std::io::Error>((observer, children))
        }
        .await;
        let (observer, children) = match observed {
            Ok(observer) => observer,
            Err(error) => {
                self.host.close(session.id).await.map_err(runtime_error)?;
                return Err(runtime_error(error));
            }
        };
        if children.is_some() {
            session.enable_child_approvals();
        }
        let binding = Arc::new(Binding {
            terminals: terminals::Terminals::new(&session.worker),
            child_terminals: Default::default(),
            provider_routes: session
                .is_native()
                .then(|| self.host.provider_routes.clone()),
            session,
            children,
            cursors: std::sync::Mutex::new(HashMap::new()),
            settings: settings::Settings::default(),
            prompts: Arc::new(PromptQueue::default()),
            lifetime: CancellationToken::new(),
            observation_ended: CancellationToken::new(),
            ready: watch::channel(false).0,
            presenting_input: watch::channel(InputPresentation::Idle).0,
            foreground: Arc::new(Foreground::default()),
            completion: watch::channel(None).0,
        });
        bindings.insert(binding.session.id, binding.clone());
        Ok((binding, observer))
    }

    async fn fork(
        &self,
        id: Uuid,
        cwd: &Path,
        mcp: Vec<McpServerConfig>,
        cursor: Option<&str>,
    ) -> Result<(Arc<Binding>, Observation), Error> {
        self.check_auth()?;
        let cutoff = if let Some(cursor) = cursor {
            let source = self.binding(id).await?;
            Some(
                source
                    .cursors
                    .lock()
                    .unwrap()
                    .get(cursor)
                    .cloned()
                    .ok_or_else(|| invalid("unknown or expired fork cursor"))?,
            )
        } else {
            None
        };
        let mut bindings = self.bindings.lock().await;
        self.check_auth()?;
        let session = self
            .host
            .fork(id, cwd, mcp, cutoff)
            .await
            .map_err(runtime_error)?;
        self.bind_session(&mut bindings, session, false).await
    }

    async fn cancel_child(&self, id: &str) -> Result<(), Error> {
        self.check_auth()?;
        let Some(session) = child_session_owner(id) else {
            return Ok(());
        };
        if let Ok(binding) = self.binding(session).await
            && let Some(children) = &binding.children
        {
            children.cancel(id).await.map_err(runtime_error)?;
        }
        Ok(())
    }

    async fn binding(&self, id: Uuid) -> Result<Arc<Binding>, Error> {
        self.check_auth()?;
        self.bindings
            .lock()
            .await
            .get(&id)
            .filter(|binding| *binding.ready.borrow() && !binding.lifetime.is_cancelled())
            .cloned()
            .ok_or_else(|| session_not_found(id))
    }

    async fn close(&self, id: Uuid) -> Result<(), Error> {
        let mut bindings = self.bindings.lock().await;
        if let Some(binding) = bindings.remove(&id) {
            binding.lifetime.cancel();
            binding.prompts.cancel_received();
            let cancellation = if binding.session.is_native() {
                Ok(())
            } else {
                binding.cancel().await
            };
            self.host.close(id).await.map_err(runtime_error)?;
            cancellation?;
        }
        Ok(())
    }

    async fn stop_accepting(&self, id: Uuid) {
        if let Some(binding) = self.bindings.lock().await.get(&id) {
            binding.lifetime.cancel();
            binding.prompts.cancel_received();
        }
    }

    async fn delete(&self, id: Uuid) -> Result<(), Error> {
        self.check_auth()?;
        if self.host.is_native() {
            return Err(invalid(
                "Native Session removal belongs to its original host",
            ));
        }
        self.close(id).await?;
        self.host.delete(id).await.map_err(|error| {
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound)
            {
                session_not_found(id)
            } else {
                runtime_error(error)
            }
        })
    }
}

fn child_session_owner(id: &str) -> Option<Uuid> {
    Uuid::parse_str(id.strip_prefix("atman-child-")?.get(..36)?).ok()
}

struct Binding {
    provider_routes: Option<ProviderRoutes>,
    session: Session,
    terminals: terminals::Terminals,
    child_terminals: terminals::ChildTerminals,
    children: Option<SubagentControls>,
    cursors: std::sync::Mutex<HashMap<String, ConversationCutoff>>,
    settings: settings::Settings,
    prompts: Arc<PromptQueue>,
    lifetime: CancellationToken,
    observation_ended: CancellationToken,
    ready: watch::Sender<bool>,
    presenting_input: watch::Sender<InputPresentation>,
    foreground: Arc<Foreground>,
    completion: watch::Sender<Option<Completion>>,
}

enum InputPresentation {
    Idle,
    Submitting,
    Accepted(Uuid),
}

struct PresentInput<'a>(&'a watch::Sender<InputPresentation>);

impl Drop for PresentInput<'_> {
    fn drop(&mut self) {
        self.0.send_replace(InputPresentation::Idle);
    }
}

impl Binding {
    fn fork_cursor(&self, anchor: &str, boundary: ConversationCutoff) -> String {
        let id = format!("before-{anchor}");
        self.cursors.lock().unwrap().insert(id.clone(), boundary);
        id
    }

    fn ready(&self) {
        self.ready.send_replace(true);
    }

    async fn wait_ready(&self) -> bool {
        let mut ready = self.ready.subscribe();
        tokio::select! {
            _ = self.lifetime.cancelled() => false,
            result = ready.wait_for(|ready| *ready) => result.is_ok(),
        }
    }

    fn prompt_scope(&self) -> CancellationToken {
        self.prompts.scope()
    }

    fn queue_prompt(&self, key: Option<Uuid>, cancellation: RequestCancellation) -> QueuedPrompt {
        self.prompts.enqueue(key, cancellation)
    }

    fn cancel_received(&self) -> Option<RunId<AtmanUuid>> {
        self.prompts.cancel_received();
        self.foreground.run()
    }

    async fn cancel(&self) -> Result<(), Error> {
        self.cancel_run(self.cancel_received()).await
    }

    async fn cancel_run(&self, run: Option<RunId<AtmanUuid>>) -> Result<(), Error> {
        if let Some(run) = run {
            self.session.cancel_run(run).await.map_err(runtime_error)?;
        }
        Ok(())
    }

    async fn prompt(
        &self,
        slot: &PromptSlot,
        request_id: Uuid,
        content: UserContent,
        effort: Option<ReasoningSelection>,
        inserted: impl FnOnce(Uuid, bool) -> Result<(), Error>,
    ) -> Result<TurnOutcome, Error> {
        slot.enter(&self.lifetime).await?;
        if self.observation_ended.is_cancelled() {
            return Err(runtime_error("session observation ended"));
        }
        let mut completion = self.completion.subscribe();
        let mut request_id = request_id;
        while let Some(old) = self
            .session
            .worker
            .observe_operator_input(LocalOperator::NATIVE, request_id)
            .await
            .map_err(runtime_error)?
        {
            match old.input {
                InputDisposition::Committed { lease, .. } => {
                    slot.complete(old.message_id);
                    inserted(old.message_id, false)?;
                    return self
                        .session
                        .wait_completion(&lease)
                        .await
                        .map(|value| value.outcome)
                        .map_err(runtime_error);
                }
                InputDisposition::Cancelled { .. } => request_id = next_prompt_attempt(request_id),
                InputDisposition::Pending => break,
            }
        }
        self.presenting_input
            .send_replace(InputPresentation::Submitting);
        let presentation = PresentInput(&self.presenting_input);
        let admission = slot.session.child_token();
        let invocation = self.settings.invocation(&self.session, effort).await?;
        let provider_routes = self
            .provider_routes
            .as_ref()
            .and_then(ProviderRoutes::snapshot);
        let submit = self.session.submit(
            request_id,
            content,
            invocation,
            provider_routes,
            admission.clone(),
        );
        tokio::pin!(submit);
        let acceptance = tokio::select! {
            biased;
            _ = slot.cancelled_before_insertion() => {
                admission.cancel();
                submit.await
            }
            _ = self.lifetime.cancelled() => {
                admission.cancel();
                submit.await
            }
            result = &mut submit => result,
        }
        .map_err(|error| {
            if admission.is_cancelled() {
                prompt_cancelled()
            } else {
                runtime_error(error)
            }
        })?;
        self.presenting_input
            .send_replace(InputPresentation::Accepted(acceptance.message_id));
        let wait = self.session.wait_insertion(request_id, &acceptance);
        tokio::pin!(wait);
        let observation = tokio::select! {
            biased;
            _ = self.lifetime.cancelled(), if self.session.is_native() => return Err(prompt_cancelled()),
            result = &mut wait => result,
            _ = slot.cancelled_before_insertion() => {
                if self.session.is_native() && !slot.session.is_cancelled() {
                    return Err(prompt_cancelled());
                }
                self.session.withdraw_pending(request_id, &acceptance).await.map_err(runtime_error)?;
                wait.await
            }
        }.map_err(runtime_error)?;
        let InputDisposition::Committed { lease, .. } = observation.input else {
            return Err(prompt_cancelled());
        };
        if slot.session.is_cancelled()
            && (!self.session.is_native() || !self.lifetime.is_cancelled())
        {
            self.session
                .cancel_run(lease.run.clone())
                .await
                .map_err(runtime_error)?;
        }
        slot.complete(acceptance.message_id);
        inserted(acceptance.message_id, true)?;
        drop(presentation);
        let observed = tokio::select! {
            result = completion.wait_for(|value| value.as_ref().is_some_and(|value| value.lease.epoch >= lease.epoch)) => {
                result.map_err(runtime_error)?.clone().unwrap()
            }
            _ = self.observation_ended.cancelled() => return Err(if self.lifetime.is_cancelled() {
                prompt_cancelled()
            } else {
                runtime_error("session observation ended")
            }),
        };
        if observed.lease == lease {
            Ok(observed.outcome)
        } else {
            self.session
                .wait_completion(&lease)
                .await
                .map(|value| value.outcome)
                .map_err(runtime_error)
        }
    }

    async fn observe(
        &self,
        mut observer: Observation,
        mut emit: impl FnMut(Update, bool) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let _end = self.observation_ended.clone().drop_guard();
        if !self.wait_ready().await {
            return Ok(());
        }
        let mut input = self.presenting_input.subscribe();
        loop {
            let Some(update) = (tokio::select! {
                _ = self.lifetime.cancelled() => return Ok(()),
                update = observer.next() => update.map_err(runtime_error)?,
            }) else {
                return Ok(());
            };
            match &update {
                Update::InputCommitted { ids, lease }
                    if self.foreground.run().as_ref() == Some(&lease.run) =>
                {
                    tokio::select! {
                        _ = self.lifetime.cancelled() => return Ok(()),
                        result = input.wait_for(|presentation| match presentation {
                            InputPresentation::Idle => true,
                            InputPresentation::Submitting => false,
                            InputPresentation::Accepted(id) => !ids.contains(id),
                        }) => { result.map_err(runtime_error)?; }
                    }
                }
                Update::Started(lease) => {
                    self.foreground.started(&lease.run);
                }
                Update::Phase { lease, phase } => {
                    self.foreground.phase(&lease.run, *phase);
                }
                Update::Completed(completion) => {
                    let completion = completion.clone();
                    self.foreground
                        .finish_with(&completion.lease.run, || emit(update, false))?;
                    self.completion.send_replace(Some(completion));
                    continue;
                }
                _ => {}
            }
            emit(update, false)?;
        }
    }

    fn start_approvals<F>(
        self: &Arc<Self>,
        mut ask: impl FnMut(PendingApproval, Arc<Self>) -> F + Send + 'static,
    ) where
        F: Future<Output = Result<(PendingApproval, ApprovalChoice), Error>> + Send + 'static,
    {
        let binding = self.clone();
        // Register before the client can submit its first request.
        let mut approvals = Approvals::new(&binding.session.worker, LocalOperator::NATIVE.id());
        tokio::spawn(async move {
            if !binding.wait_ready().await {
                return;
            }
            let mut shown = HashSet::new();
            loop {
                let pending = match approvals.pending() {
                    Ok(pending) => pending,
                    Err(error) => {
                        eprintln!("Atman ACP approvals stopped: {error}");
                        return;
                    }
                };
                shown.retain(|identity| {
                    pending
                        .iter()
                        .any(|row| &(row.request_id.clone(), row.revision) == identity)
                });
                if let Some(approval) = pending
                    .into_iter()
                    .find(|row| shown.insert((row.request_id.clone(), row.revision)))
                {
                    let scope = binding.prompt_scope();
                    let _interaction = binding
                        .foreground
                        .interaction(approval.run.clone(), scope.clone());
                    let result = tokio::select! {
                        _ = binding.lifetime.cancelled() => return,
                        _ = scope.cancelled() => continue,
                        result = ask(approval, binding.clone()) => result,
                    };
                    match result {
                        Ok((approval, choice)) => {
                            if let Err(error) = approvals.resolve(&approval, choice).await {
                                eprintln!("Atman ACP approval changed: {error}");
                            }
                        }
                        Err(error) => {
                            eprintln!("Atman ACP approval ended: {error}");
                            if !binding.session.is_native() {
                                let _ = binding.cancel().await;
                            }
                        }
                    }
                    continue;
                }
                tokio::select! {
                    _ = binding.lifetime.cancelled() => return,
                    changed = approvals.changed() => if !changed { return; },
                }
            }
        });
    }

    fn start_forms<F>(
        self: &Arc<Self>,
        enabled: bool,
        mut ask: impl FnMut(serde_json::Value) -> F + Send + 'static,
    ) where
        F: Future<Output = Result<Option<serde_json::Map<String, serde_json::Value>>, Error>>
            + Send
            + 'static,
    {
        if !enabled && self.session.is_native() {
            return;
        }
        let binding = self.clone();
        let mut forms =
            Forms::from_registries(&self.session.worker, self.session.form_registries());
        tokio::spawn(async move {
            if !binding.wait_ready().await {
                return;
            }
            let mut shown = HashSet::new();
            loop {
                let pending = forms.pending();
                shown.retain(|id| pending.iter().any(|offer| &offer.form.form_id == id));
                if let Some(offer) = pending
                    .into_iter()
                    .find(|offer| shown.insert(offer.form.form_id.clone()))
                {
                    let scope = binding.prompt_scope();
                    let _interaction = (enabled && offer.blocks_foreground()).then(|| {
                        binding
                            .foreground
                            .interaction(offer.form.run_id.clone(), scope.clone())
                    });
                    let values = if enabled {
                        tokio::select! {
                            _ = binding.lifetime.cancelled() => return,
                            _ = scope.cancelled() => continue,
                            result = ask(forms.schema(&offer)) => match result {
                                Ok(values) => values,
                                Err(error) => {
                                    eprintln!("Atman ACP form request ended: {error}");
                                    if binding.session.is_native() {
                                        continue;
                                    }
                                    None
                                }
                            }
                        }
                    } else {
                        None
                    };
                    if let Err(error) = forms.resolve(&offer, values.as_ref()).await {
                        eprintln!("Atman ACP form changed: {error}");
                        let _ = forms.resolve(&offer, None).await;
                    }
                    continue;
                }
                tokio::select! {
                    _ = binding.lifetime.cancelled() => return,
                    changed = forms.changed() => if !changed { return; },
                }
            }
        });
    }
}

fn approval_tool_id(approval: &PendingApproval) -> String {
    approval.tool_use_id.as_deref().map_or_else(
        || approval.operation_id.to_string(),
        |id| observation::tool_id(&approval.run, id),
    )
}

async fn replay(
    observation: &mut Observation,
    mut emit: impl FnMut(Update, bool) -> Result<(), Error>,
) -> Result<(), Error> {
    loop {
        let update = observation
            .next()
            .await
            .map_err(runtime_error)?
            .ok_or_else(|| runtime_error("the history stream ended during replay"))?;
        let complete = matches!(update, Update::ReplayComplete);
        emit(update, true)?;
        if complete {
            return Ok(());
        }
    }
}

fn invalid(message: impl std::fmt::Display) -> Error {
    Error::invalid_params().data(message.to_string())
}

fn runtime_error(error: impl std::fmt::Display) -> Error {
    Error::internal_error().data(error.to_string())
}

fn session_not_found(id: impl std::fmt::Display) -> Error {
    Error::new(-32002, "Session not found").data(serde_json::json!({"sessionId": id.to_string()}))
}

fn session_id(value: &str) -> Result<Uuid, Error> {
    Uuid::parse_str(value).map_err(|_| session_not_found(value))
}

fn prompt_cancelled() -> Error {
    Error::new(-32800, "Prompt cancelled")
}

struct CancelPendingRequest(RequestCancellationHandle);

impl Drop for CancelPendingRequest {
    fn drop(&mut self) {
        let _ = self.0.cancel();
    }
}

fn was_cancelled(outcome: TurnOutcome) -> bool {
    matches!(outcome, TurnOutcome::Interrupted(Interruption::Cancelled))
}

fn request_id(session: Uuid, key: Option<&str>) -> Uuid {
    let Some(key) = key else {
        return Uuid::now_v7();
    };
    let mut hash = blake3::Hasher::new_derive_key("atman ACP prompt idempotency v1");
    hash.update(session.as_bytes());
    hash.update(key.as_bytes());
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&hash.finalize().as_bytes()[..16]);
    uuid::Builder::from_custom_bytes(bytes).into_uuid()
}

fn next_prompt_attempt(retired: Uuid) -> Uuid {
    let mut bytes = [0; 16];
    bytes.copy_from_slice(
        &blake3::derive_key(
            "atman ACP prompt after a retired insertion",
            retired.as_bytes(),
        )[..16],
    );
    uuid::Builder::from_custom_bytes(bytes).into_uuid()
}

#[derive(Default)]
struct Prompt {
    text: Vec<String>,
    images: Vec<ImageSource>,
    audio: Vec<atman_runtime::audio::AudioSource>,
    audio_bytes: usize,
}

impl Prompt {
    fn image(&mut self, mime_type: String, data: String) {
        self.images.push(ImageSource {
            media_type: mime_type,
            data: ImageData::Base64 { data },
            detail: Default::default(),
        });
    }

    fn audio(&mut self, mime_type: &str, data: String) -> Result<(), Error> {
        let source = atman_runtime::audio::AudioSource::new(mime_type, data).map_err(invalid)?;
        self.audio_bytes += source.bytes();
        if self.audio_bytes > atman_runtime::audio::MAX_PROMPT_AUDIO_BYTES {
            return Err(invalid("combined audio exceeds the prompt size limit"));
        }
        self.audio.push(source);
        Ok(())
    }

    fn finish(self) -> Result<UserContent, Error> {
        let text = self.text.join("\n");
        if text.trim().is_empty() && self.images.is_empty() && self.audio.is_empty() {
            return Err(invalid("prompt content is empty"));
        }
        Ok(UserContent {
            text,
            images: self.images,
            audio: self.audio,
            presentation: None,
        })
    }
}

fn stdio_mcp(
    name: String,
    command: PathBuf,
    args: Vec<String>,
    env: Vec<(String, String)>,
) -> Result<McpServerConfig, Error> {
    if !command.is_absolute() {
        return Err(invalid("MCP executable path must be absolute"));
    }
    let command = command
        .into_os_string()
        .into_string()
        .map_err(|_| invalid("MCP executable path is not UTF-8"))?;
    let mut config = McpServerConfig::stdio(name, command, args, Tier::Two, 30_000);
    config.env = env.into_iter().collect();
    Ok(config)
}

fn http_mcp(name: String, url: String, headers: Vec<(String, String)>) -> McpServerConfig {
    let mut config = McpServerConfig::http(name, url, None, Tier::Two, 30_000);
    config.headers = headers.into_iter().collect();
    config
}
