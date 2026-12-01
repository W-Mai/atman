//! ACP stdio uses the same durable owners as the native CLI.

use std::{
    collections::{HashMap, HashSet},
    future::Future,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
};

use agent_client_protocol::{Agent, ConnectTo, Error, Stdio};
use atman_rt::{
    RunId,
    instance::{Interruption, TurnOutcome},
};
use atman_runtime::{
    event::AtmanUuid,
    flow_store::{
        completion::Completion, inbox::UserContent, input_observation::InputDisposition,
        local_operator::LocalOperator,
    },
    mcp::McpServerConfig,
    message::{ImageData, ImageSource},
    tool::Tier,
};
use tokio::sync::{Mutex, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::peer_repl::acp_host::{Host, Session};
use interactions::{ApprovalChoice, Approvals, Forms, PendingApproval};
use observation::{Observation, Update};

mod elicitation;
mod interactions;
mod observation;
mod v1;
mod v2;

pub(crate) async fn run(root: &Path) -> anyhow::Result<()> {
    let state = Arc::new(State {
        host: Host::new(root),
        bindings: Mutex::new(HashMap::new()),
        forms_enabled: AtomicBool::new(false),
    });
    let result = Agent
        .protocol_router()
        .with_v1(v1::handlers(state.clone()))
        .with_v2(v2::handlers(state.clone()))
        .connect_to(Stdio::new())
        .await;
    for binding in state.bindings.lock().await.values() {
        binding.lifetime.cancel();
    }
    let shutdown = state.host.shutdown().await;
    result?;
    shutdown
}

struct State {
    host: Host,
    bindings: Mutex<HashMap<Uuid, Arc<Binding>>>,
    forms_enabled: AtomicBool,
}

impl State {
    async fn attach(
        &self,
        id: Option<Uuid>,
        cwd: &Path,
        mcp: Vec<McpServerConfig>,
        replay: bool,
    ) -> Result<(Arc<Binding>, Observation), Error> {
        if !cwd.is_absolute() {
            return Err(invalid("session working directory must be absolute"));
        }
        let mut names = HashSet::new();
        if mcp.iter().any(|server| !names.insert(&server.name)) {
            return Err(invalid("MCP server names must be unique"));
        }
        let mut bindings = self.bindings.lock().await;
        if let Some(id) = id
            && bindings.contains_key(&id)
        {
            return Err(invalid("session is already attached"));
        }
        let session = match id {
            Some(id) => self.host.load(id, Some(cwd), mcp).await,
            None => self.host.create(cwd, mcp).await,
        }
        .map_err(runtime_error)?;
        let observer = match Observation::open(&session.worker, replay).await {
            Ok(observer) => observer,
            Err(error) => {
                self.host.close(session.id).await.map_err(runtime_error)?;
                return Err(runtime_error(error));
            }
        };
        let binding = Arc::new(Binding {
            session,
            prompt_gate: Mutex::new(()),
            cancel_generation: std::sync::Mutex::new(CancellationToken::new()),
            lifetime: CancellationToken::new(),
            observation_ended: CancellationToken::new(),
            ready: AtomicBool::new(false),
            presenting_input: watch::channel(InputPresentation::Idle).0,
            active: std::sync::Mutex::new(None),
            completion: watch::channel(None).0,
        });
        bindings.insert(binding.session.id, binding.clone());
        Ok((binding, observer))
    }

    async fn binding(&self, id: Uuid) -> Result<Arc<Binding>, Error> {
        self.bindings
            .lock()
            .await
            .get(&id)
            .filter(|binding| binding.ready.load(std::sync::atomic::Ordering::Acquire))
            .cloned()
            .ok_or_else(|| session_not_found(id))
    }

    async fn close(&self, id: Uuid) -> Result<(), Error> {
        let mut bindings = self.bindings.lock().await;
        if let Some(binding) = bindings.remove(&id) {
            binding.lifetime.cancel();
            let cancellation = binding.cancel().await;
            self.host.close(id).await.map_err(runtime_error)?;
            cancellation?;
        }
        Ok(())
    }

    async fn delete(&self, id: Uuid) -> Result<(), Error> {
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

struct Binding {
    session: Session,
    prompt_gate: Mutex<()>,
    cancel_generation: std::sync::Mutex<CancellationToken>,
    lifetime: CancellationToken,
    observation_ended: CancellationToken,
    ready: AtomicBool,
    presenting_input: watch::Sender<InputPresentation>,
    active: std::sync::Mutex<Option<RunId<AtmanUuid>>>,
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
    fn ready(&self) {
        self.ready.store(true, std::sync::atomic::Ordering::Release);
    }

    fn prompt_scope(&self) -> CancellationToken {
        self.cancel_generation.lock().unwrap().clone()
    }

    async fn cancel(&self) -> Result<(), Error> {
        std::mem::take(&mut *self.cancel_generation.lock().unwrap()).cancel();
        let run = self.active.lock().unwrap().clone();
        if let Some(run) = run {
            self.session.cancel_run(run).await.map_err(runtime_error)?;
        }
        Ok(())
    }

    async fn prompt(
        &self,
        scope: CancellationToken,
        request_id: Uuid,
        content: UserContent,
        wait_for_output: bool,
        inserted: impl FnOnce(Uuid) -> Result<(), Error>,
    ) -> Result<TurnOutcome, Error> {
        let _turn = tokio::select! {
            biased;
            _ = scope.cancelled() => return Err(prompt_cancelled()),
            _ = self.lifetime.cancelled() => return Err(prompt_cancelled()),
            turn = self.prompt_gate.lock() => turn,
        };
        if self.observation_ended.is_cancelled() {
            return Err(runtime_error("session observation ended"));
        }
        let mut completion = self.completion.subscribe();
        self.presenting_input
            .send_replace(InputPresentation::Submitting);
        let presentation = PresentInput(&self.presenting_input);
        let acceptance = self
            .session
            .submit(request_id, content, Default::default(), scope.clone())
            .await
            .map_err(|error| {
                if scope.is_cancelled() {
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
            result = &mut wait => result,
            _ = scope.cancelled() => {
                self.session.withdraw_pending(request_id, &acceptance).await.map_err(runtime_error)?;
                wait.await
            }
        }.map_err(runtime_error)?;
        let InputDisposition::Committed { lease, .. } = observation.input else {
            return Err(prompt_cancelled());
        };
        if scope.is_cancelled() {
            self.session
                .cancel_run(lease.run.clone())
                .await
                .map_err(runtime_error)?;
        }
        inserted(acceptance.message_id)?;
        drop(presentation);
        if !wait_for_output {
            return self
                .session
                .wait_completion(&lease)
                .await
                .map(|completion| completion.outcome)
                .map_err(runtime_error);
        }
        tokio::select! {
            result = completion.wait_for(|value| value.as_ref().is_some_and(|value| value.lease == lease)) => {
                Ok(result.map_err(runtime_error)?.as_ref().unwrap().outcome)
            }
            _ = self.observation_ended.cancelled() => Err(runtime_error("session observation ended")),
        }
    }

    async fn observe(
        &self,
        mut observer: Observation,
        mut emit: impl FnMut(Update, bool) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let _end = self.observation_ended.clone().drop_guard();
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
                    if self.active.lock().unwrap().as_ref() == Some(&lease.run) =>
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
                    *self.active.lock().unwrap() = Some(lease.run.clone());
                }
                Update::Completed(completion) => {
                    let run = &completion.lease.run;
                    let mut active = self.active.lock().unwrap();
                    if active.as_ref() == Some(run) {
                        *active = None;
                    }
                }
                _ => {}
            }
            let completion = match &update {
                Update::Completed(completion) => Some(completion.clone()),
                _ => None,
            };
            emit(update, false)?;
            if let Some(completion) = completion {
                self.completion.send_replace(Some(completion));
            }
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
                            let _ = binding.cancel().await;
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
        let binding = self.clone();
        let mut forms = Forms::new(&self.session.worker);
        tokio::spawn(async move {
            let mut shown = HashSet::new();
            loop {
                let pending = forms.pending();
                shown.retain(|id| pending.iter().any(|offer| &offer.form.form_id == id));
                if let Some(offer) = pending
                    .into_iter()
                    .find(|offer| shown.insert(offer.form.form_id.clone()))
                {
                    let scope = binding.prompt_scope();
                    let values = if enabled {
                        tokio::select! {
                            _ = binding.lifetime.cancelled() => return,
                            _ = scope.cancelled() => continue,
                            result = ask(forms.schema(&offer)) => match result {
                                Ok(values) => values,
                                Err(error) => {
                                    eprintln!("Atman ACP form request ended: {error}");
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

#[derive(Default)]
struct Prompt {
    text: Vec<String>,
    images: Vec<ImageSource>,
}

impl Prompt {
    fn image(&mut self, mime_type: String, data: String) {
        self.images.push(ImageSource {
            media_type: mime_type,
            data: ImageData::Base64 { data },
            detail: Default::default(),
        });
    }

    fn finish(self) -> Result<UserContent, Error> {
        let text = self.text.join("\n");
        if text.trim().is_empty() && self.images.is_empty() {
            return Err(invalid("prompt content is empty"));
        }
        Ok(UserContent {
            text,
            images: self.images,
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
