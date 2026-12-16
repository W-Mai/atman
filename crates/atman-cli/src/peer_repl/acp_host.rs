//! Native, version-independent session ownership for the ACP stdio frontend.

use super::{
    Attachment, HostServices, RuntimeHost, execution, prompts::Prompts, scopes, session_redactor,
};
use anyhow::{Context, Result, bail, ensure};
use atman_rt::{InstanceActivity, InstanceState, Interruption, RunId, TurnLease};
use atman_runtime::{
    config_hub::ConfigHub,
    event::AtmanUuid,
    flow_runtime::{FlowWorker, access::PeerControl, scheduler::SchedulingStatus},
    flow_store::{
        FlowInstanceId, RuntimeStore, SessionProjection, SessionRemoval,
        completion::Completion,
        control::ControlRequest,
        inbox::{Acceptance, DeliveryMode, OperatorInboxChange, OperatorInboxEdit, UserContent},
        input_observation::{InputDisposition, InputObservation},
        local_operator::LocalOperator,
    },
    mcp::McpServerConfig,
    permission::PermissionClients,
    storage::ProjectContext,
    user_input::HumanInputRequest,
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    io,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};
use tokio::sync::{Mutex, mpsc};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[cfg(unix)]
mod config;
mod fork;
pub(crate) mod provider_routes;
pub(crate) mod takeover;

const OPERATOR: LocalOperator = LocalOperator::NATIVE;
const MARKER: &str = ".acp-session-v1";

/// The marker restricts ACP discovery to sessions created by this frontend. Conversation and
/// workspace metadata remain authoritative in the original Session and Flow journals.
#[derive(Clone)]
pub(crate) struct Host {
    root: PathBuf,
    config: Arc<OnceLock<ConfigHub>>,
    attached: Arc<Mutex<HashMap<Uuid, Session>>>,
    native: Option<Session>,
    stopping: CancellationToken,
    pub(crate) provider_routes: provider_routes::ProviderRoutes,
}

pub(crate) struct SessionInfo {
    pub id: Uuid,
    pub cwd: PathBuf,
    pub title: Option<String>,
    entry: FlowInstanceId,
}

#[derive(Clone)]
pub(crate) struct Session {
    pub id: Uuid,
    pub cwd: PathBuf,
    pub worker: FlowWorker,
    attachment: SessionAttachment,
    native: bool,
    pending: Arc<Mutex<HashMap<Uuid, Acceptance>>>,
    closing: CancellationToken,
}

#[derive(Clone)]
enum SessionAttachment {
    Local(Arc<Attachment>),
    Daemon(Arc<atman_daemon::OperatorSession>),
}

impl Host {
    pub(crate) fn new(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
            config: Default::default(),
            attached: Default::default(),
            native: None,
            stopping: CancellationToken::new(),
            provider_routes: Default::default(),
        }
    }

    fn with_native(root: &Path, session: Session) -> Self {
        Self {
            native: Some(session),
            ..Self::new(root)
        }
    }

    pub(crate) fn is_native(&self) -> bool {
        self.native.is_some()
    }

    pub(crate) fn provider_config(&self) -> Result<ConfigHub> {
        if let Some(session) = &self.native {
            return Ok(session.config().clone());
        }
        // Capability negotiation never needs credentials. Pin the source on
        // first use so provider operations and new Sessions cannot diverge.
        let directory = atman_runtime::storage::config_dir()?;
        Ok(self
            .config
            .get_or_init(|| {
                #[cfg(unix)]
                let directory = config::directory(directory);
                ConfigHub::from_config_dir(directory)
            })
            .clone())
    }

    pub(crate) async fn create(
        &self,
        cwd: &Path,
        client_mcp: Vec<McpServerConfig>,
    ) -> Result<Session> {
        let cwd = directory(cwd).await?;
        if let Some(native) = &self.native {
            return self.load_owned(native.id, Some(cwd), client_mcp).await;
        }
        let host = self.clone();
        tokio::spawn(async move { host.create_owned(cwd, client_mcp).await }).await?
    }

    async fn create_owned(
        &self,
        cwd: PathBuf,
        client_mcp: Vec<McpServerConfig>,
    ) -> Result<Session> {
        let mut attached = self.attached.lock().await;
        ensure!(!self.stopping.is_cancelled(), "ACP host is shutting down");
        let id = Uuid::now_v7();
        let permissions = Arc::new(PermissionClients::disconnected());
        let runtime = runtime_host(Some(&permissions));
        let prompts = disconnected_prompts();
        let scopes = Arc::new(scopes::Scopes::empty(
            &self.root,
            runtime.clone(),
            None,
            prompts.clone(),
        ));
        scopes.install_target_waker();
        let result = async {
            let config = self.provider_config()?;
            let project = ProjectContext::resolve(&config, &cwd, &self.root)?;
            scopes
                .create_session(
                    scopes::SessionSeed {
                        config,
                        project: Some(project),
                        directory: Some(cwd.clone()),
                        prompt_resolver: None,
                    },
                    id,
                    scopes::CreationMode::Deferred,
                )
                .await?;
            let session = self
                .attach(
                    runtime.clone(),
                    permissions,
                    prompts,
                    id,
                    atman_rt::FlowInstanceId(id.into()),
                    &cwd,
                    self.executors(client_mcp),
                )
                .await?;
            self.mark_session(session.worker.address()).await?;
            Ok::<_, anyhow::Error>(session)
        }
        .await;
        match result {
            Ok(session) => {
                attached.insert(id, session.clone());
                Ok(session)
            }
            Err(error) => {
                let discard = match runtime.session(id) {
                    Ok(session) => session
                        .snapshot()
                        .await
                        .ok()
                        .map(|snapshot| SessionRemoval {
                            session_id: id,
                            expected: snapshot.cursor,
                        }),
                    Err(_) => None,
                };
                drop(scopes);
                runtime
                    .shutdown()
                    .await
                    .context("retiring failed ACP session")?;
                if let Some(request) = discard {
                    let root = self.root.clone();
                    tokio::task::spawn_blocking(move || {
                        RuntimeStore::open(&root)?.discard_unused_session(&request)
                    })
                    .await??;
                }
                Err(error)
            }
        }
    }

    /// Automatic attachment has the same scope as a standalone ACP resume.
    pub(crate) async fn resume_entry(&self, id: Uuid, cwd: &Path) -> Result<Uuid> {
        let cwd = directory(cwd).await?;
        let info = self.resume_info(id, Some(&cwd)).await?;
        Ok(info.entry.0.0)
    }

    async fn resume_info(&self, id: Uuid, cwd: Option<&Path>) -> Result<SessionInfo> {
        let root = self.root.clone();
        let info = tokio::task::spawn_blocking(move || recorded_session(&root, id)).await??;
        check_directory(cwd, &info.cwd)?;
        // Startup cannot make a disappeared or redirected historical directory authoritative.
        ensure!(
            directory(&info.cwd).await? == info.cwd,
            "ACP session directory has changed"
        );
        Ok(info)
    }

    pub(crate) async fn load(
        &self,
        id: Uuid,
        cwd: Option<&Path>,
        client_mcp: Vec<McpServerConfig>,
    ) -> Result<Session> {
        let cwd = match cwd {
            Some(path) => Some(directory(path).await?),
            None => None,
        };
        let host = self.clone();
        tokio::spawn(async move { host.load_owned(id, cwd, client_mcp).await }).await?
    }

    async fn load_owned(
        &self,
        id: Uuid,
        cwd: Option<PathBuf>,
        client_mcp: Vec<McpServerConfig>,
    ) -> Result<Session> {
        let mut attached = self.attached.lock().await;
        ensure!(!self.stopping.is_cancelled(), "ACP host is shutting down");
        if let Some(session) = attached.get(&id) {
            check_directory(cwd.as_deref(), &session.cwd)?;
            ensure!(!session.closing.is_cancelled(), "ACP session is closing");
            ensure!(
                client_mcp.is_empty(),
                "ACP session is already attached with its MCP configuration"
            );
            return Ok(session.clone());
        }
        if let Some(native) = &self.native {
            ensure!(
                id == native.id,
                "This connection is scoped to the selected native Session"
            );
            ensure!(
                client_mcp.is_empty(),
                "A native Session keeps its existing MCP configuration"
            );
            check_directory(cwd.as_deref(), &native.cwd)?;
            let session = Session {
                pending: Default::default(),
                closing: CancellationToken::new(),
                ..native.clone()
            };
            attached.insert(id, session.clone());
            return Ok(session);
        }
        let info = self.resume_info(id, cwd.as_deref()).await?;
        let permissions = Arc::new(PermissionClients::disconnected());
        let runtime = runtime_host(Some(&permissions));
        let result = self
            .attach(
                runtime.clone(),
                permissions,
                disconnected_prompts(),
                id,
                info.entry,
                &info.cwd,
                self.executors(client_mcp),
            )
            .await;
        match result {
            Ok(session) => {
                attached.insert(id, session.clone());
                Ok(session)
            }
            Err(error) => {
                runtime
                    .shutdown()
                    .await
                    .context("retiring failed ACP attachment")?;
                Err(error)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn attach(
        &self,
        runtime: RuntimeHost,
        permissions: Arc<PermissionClients>,
        prompts: Arc<Prompts>,
        id: Uuid,
        instance: FlowInstanceId,
        cwd: &Path,
        executors: execution::ScopeExecutors,
    ) -> Result<Session> {
        let owner = runtime.open_session(&self.root, id).await?;
        let catalog = owner.snapshot().await?.catalog;
        let info = session_info(&catalog, id, instance.clone())?;
        check_directory(Some(cwd), &info.cwd)?;
        let worker = owner.open_flow(instance.clone()).await?;
        let recorded_cwd = worker
            .launch_record()
            .await?
            .and_then(|record| record.input.execution)
            .and_then(|execution| execution.authority.workspace_root);
        ensure!(
            recorded_cwd.as_deref() == Some(info.cwd.as_path()),
            "ACP entry has a different execution directory"
        );
        let attachment = Attachment::open_selected_with_executors(
            &self.root,
            id,
            runtime,
            Some(permissions),
            prompts,
            Some(instance),
            executors,
        )
        .await?;
        Ok(Session {
            id,
            cwd: info.cwd,
            worker,
            attachment: SessionAttachment::Local(Arc::new(attachment)),
            native: false,
            pending: Default::default(),
            closing: CancellationToken::new(),
        })
    }

    fn executors(&self, client_mcp: Vec<McpServerConfig>) -> execution::ScopeExecutors {
        Arc::new(execution::ExecutionServices::for_acp(
            client_mcp,
            self.provider_routes.snapshot(),
        ))
    }

    pub(crate) async fn list(&self, cwd: Option<&Path>) -> Result<Vec<SessionInfo>> {
        let cwd = match cwd {
            Some(path) => Some(directory(path).await?),
            None => None,
        };
        if let Some(native) = &self.native {
            if cwd.as_ref().is_some_and(|cwd| cwd != &native.cwd) {
                return Ok(Vec::new());
            }
            let snapshot = native.owner().snapshot().await?;
            return Ok(vec![SessionInfo {
                id: native.id,
                cwd: native.cwd.clone(),
                title: snapshot.catalog.title,
                entry: native.worker.address().instance_id.clone(),
            }]);
        }
        let root = self.root.clone();
        tokio::task::spawn_blocking(move || {
            let mut sessions = Vec::new();
            for id in RuntimeStore::session_ids(&root)?.into_iter().rev() {
                match recorded_session(&root, id) {
                    Ok(info) if cwd.as_ref().is_none_or(|cwd| *cwd == info.cwd) => {
                        sessions.push(info);
                    }
                    Ok(_) => (),
                    Err(error)
                        if error
                            .downcast_ref::<io::Error>()
                            .is_some_and(|error| error.kind() == io::ErrorKind::NotFound) => {}
                    Err(error) => return Err(error),
                }
            }
            Ok(sessions)
        })
        .await?
    }

    pub(crate) async fn close(&self, id: Uuid) -> Result<()> {
        let host = self.clone();
        tokio::spawn(async move { host.close_owned(id).await }).await?
    }

    async fn close_owned(&self, id: Uuid) -> Result<()> {
        let mut attached = self.attached.lock().await;
        let session = attached.get(&id).context("ACP session is not attached")?;
        let result = session.close().await;
        attached.remove(&id);
        result
    }

    pub(crate) async fn delete(&self, id: Uuid) -> Result<()> {
        let host = self.clone();
        tokio::spawn(async move { host.delete_owned(id).await }).await?
    }

    async fn delete_owned(&self, id: Uuid) -> Result<()> {
        ensure!(
            !self.is_native(),
            "Native Session removal belongs to its original host"
        );
        let mut attached = self.attached.lock().await;
        ensure!(!self.stopping.is_cancelled(), "ACP host is shutting down");
        if let Some(session) = attached.remove(&id) {
            session.close().await?;
        }
        let root = self.root.clone();
        let request = tokio::task::spawn_blocking(move || deletion_request(&root, id)).await??;
        let runtime = runtime_host(None);
        let result = runtime.close_and_delete_session(&self.root, request).await;
        let cleanup = runtime.shutdown().await;
        result?;
        Ok(cleanup?)
    }

    pub(crate) async fn shutdown(&self) -> Result<()> {
        self.stopping.cancel();
        let mut attached = self.attached.lock().await;
        let results = futures::future::join_all(attached.values().map(Session::close)).await;
        attached.clear();
        results.into_iter().collect()
    }

    async fn mark_session(&self, address: &atman_runtime::flow_store::FlowRef) -> Result<()> {
        let id = address.session_id.0;
        let entry_id = address.instance_id.0.0;
        let marker = marker(&self.root, id);
        tokio::task::spawn_blocking(move || {
            let mut content = Vec::from(*id.as_bytes());
            content.extend_from_slice(entry_id.as_bytes());
            atman_runtime::platform::atomic_replace(&marker, &content)?;
            #[cfg(unix)]
            std::fs::File::open(marker.parent().expect("ACP marker is inside a Session"))?
                .sync_all()?;
            Ok::<_, io::Error>(())
        })
        .await??;
        Ok(())
    }
}

impl Session {
    async fn from_native(attachment: Attachment, id: Option<Uuid>) -> Result<Self> {
        let catalog = attachment.session.snapshot().await?.catalog;
        let instance = id
            .map(|id| atman_rt::FlowInstanceId(id.into()))
            .or(catalog.default_flow)
            .context("The native Session has no default Flow")?;
        let worker = attachment
            .session
            .loaded_flow(&instance)
            .filter(|worker| !worker.is_stopped() && !worker.is_transient())
            .context("The selected Flow is not loaded by the native Session")?;
        let status = worker.status().await?;
        ensure!(
            matches!(status.execution.state(), InstanceState::Open(_)),
            "The selected native Flow is not open"
        );
        let cwd = borrowed_directory(&worker, attachment.project.as_ref()).await?;
        Ok(Self {
            id: attachment.session.id(),
            cwd,
            worker,
            attachment: SessionAttachment::Local(Arc::new(attachment)),
            native: true,
            pending: Default::default(),
            closing: CancellationToken::new(),
        })
    }

    async fn from_daemon(attachment: atman_daemon::OperatorSession) -> Result<Self> {
        let project = attachment.worker.project().await?;
        let cwd = borrowed_directory(&attachment.worker, project.as_ref()).await?;
        Ok(Self {
            id: attachment.owner.id(),
            cwd,
            worker: attachment.worker.clone(),
            attachment: SessionAttachment::Daemon(Arc::new(attachment)),
            native: true,
            pending: Default::default(),
            closing: CancellationToken::new(),
        })
    }

    pub(crate) fn is_native(&self) -> bool {
        self.native
    }

    /// Native child creation enrolls approval endpoints before starting their runtimes.
    /// The connection must enable its child observer before the first prompt is accepted.
    pub(crate) fn enable_child_approvals(&self) {
        if let SessionAttachment::Local(attachment) = &self.attachment
            && let Some(permissions) = &attachment.permissions
        {
            permissions.connect();
        }
    }

    pub(crate) fn owner(&self) -> &atman_runtime::flow_runtime::host::SessionHandle {
        match &self.attachment {
            SessionAttachment::Local(attachment) => &attachment.session,
            SessionAttachment::Daemon(attachment) => &attachment.owner,
        }
    }

    pub(crate) fn config(&self) -> &ConfigHub {
        match &self.attachment {
            SessionAttachment::Local(attachment) => &attachment.config,
            SessionAttachment::Daemon(attachment) => &attachment.config,
        }
    }

    pub(crate) fn form_registries(&self) -> Vec<Arc<atman_runtime::session::FormRegistry>> {
        match &self.attachment {
            SessionAttachment::Local(_) => vec![self.worker.context().forms()],
            SessionAttachment::Daemon(attachment) => attachment.forms.clone(),
        }
    }

    pub(crate) fn set_editor_resources(
        &self,
        resources: Option<Arc<dyn atman_runtime::editor_resources::EditorResources>>,
    ) {
        if !self.native
            && let SessionAttachment::Local(attachment) = &self.attachment
        {
            attachment.executors.set_editor_resources(resources);
        }
    }

    pub(crate) async fn submit(
        &self,
        request_id: Uuid,
        content: UserContent,
        invocation: BTreeMap<String, Value>,
        provider_routes: Option<provider_routes::ProviderSnapshot>,
        scope: CancellationToken,
    ) -> Result<Acceptance> {
        let session = self.clone();
        tokio::spawn(async move {
            session
                .submit_owned(request_id, content, invocation, provider_routes, scope)
                .await
        })
        .await?
    }

    async fn submit_owned(
        &self,
        request_id: Uuid,
        content: UserContent,
        invocation: BTreeMap<String, Value>,
        provider_routes: Option<provider_routes::ProviderSnapshot>,
        scope: CancellationToken,
    ) -> Result<Acceptance> {
        let mut pending = self.pending.lock().await;
        check_prompt_scope(&self.closing, &scope)?;
        let status = self.worker.status().await?;
        let request = HumanInputRequest {
            request_id,
            content,
            invocation,
            delivery: DeliveryMode::NextTurn,
            expected_head: status.history_head,
        };
        let input = match &self.attachment {
            SessionAttachment::Local(attachment) => attachment.human_input_service(&self.worker),
            SessionAttachment::Daemon(attachment) => attachment.input.clone(),
        };
        if input.accepted(OPERATOR, &request).await?.is_none() {
            match status.execution.state() {
                InstanceState::Open(InstanceActivity::Interrupted {
                    reason: Interruption::Cancelled,
                    ..
                }) => {
                    input.bind().await?;
                    let closing = self.closing.clone();
                    let recovery = scope.clone();
                    self.worker
                        .control(
                            ControlRequest {
                                id: Uuid::now_v7(),
                                sender: OPERATOR.sender(),
                                target: self.worker.address().clone(),
                                expected_revision: status.execution.revision(),
                                pause_key: Uuid::from_bytes(*b"atman-user-pause").into(),
                                action: PeerControl::Recover,
                            },
                            move |_| check_prompt_scope(&closing, &recovery),
                        )
                        .await?;
                }
                InstanceState::Open(InstanceActivity::Interrupted { reason, .. }) => {
                    bail!("ACP session is interrupted ({reason:?}) and requires recovery");
                }
                InstanceState::Open(_) => (),
                _ => bail!("ACP Flow is not open"),
            }
        }
        let closing = self.closing.clone();
        let authorize: atman_runtime::user_input::HumanInputAuthorization =
            Arc::new(move |_| check_prompt_scope(&closing, &scope));
        let acceptance = match provider_routes {
            Some(routes) => {
                ensure!(
                    self.native && self.config().source() == routes.source,
                    "ACP provider configuration source changed"
                );
                input
                    .submit_with_provider_routes(OPERATOR, request, authorize, routes.overrides)
                    .await?
            }
            None => {
                input
                    .submit_local_with_authorization(OPERATOR, request, authorize)
                    .await?
            }
        };
        pending.insert(request_id, acceptance.clone());
        Ok(acceptance)
    }

    pub(crate) async fn wait_insertion(
        &self,
        request_id: Uuid,
        acceptance: &Acceptance,
    ) -> Result<InputObservation> {
        let mut commits = self.worker.subscribe_commits();
        let mut scheduling = self
            .owner()
            .scheduling_status(self.worker.address().instance_id.clone())
            .await?;
        loop {
            let observed = self.observe_input(request_id, acceptance).await?;
            if !matches!(observed.input, InputDisposition::Pending) {
                self.pending.lock().await.remove(&request_id);
                return Ok(observed);
            }
            let running = scheduling
                .as_mut()
                .context("ACP input scheduling is missing")?;
            let status = running.borrow_and_update().clone();
            if status != SchedulingStatus::Running
                || !matches!(
                    self.worker.state().await?.state(),
                    InstanceState::Open(InstanceActivity::Idle | InstanceActivity::Active(_))
                )
            {
                // Check for a terminal input that committed between the initial read and the
                // scheduler transition before reporting the scheduler outcome.
                let observed = self.observe_input(request_id, acceptance).await?;
                if !matches!(observed.input, InputDisposition::Pending) {
                    self.pending.lock().await.remove(&request_id);
                    return Ok(observed);
                }
                if let SchedulingStatus::Failed(error) = status {
                    bail!("ACP input scheduling failed: {error}");
                }
                bail!("ACP input scheduling stopped before insertion");
            }
            tokio::select! {
                _ = self.closing.cancelled() => bail!("ACP session is closing"),
                result = commits.changed() => result?,
                result = running.changed() => result?,
            }
        }
    }

    async fn observe_input(
        &self,
        request_id: Uuid,
        acceptance: &Acceptance,
    ) -> Result<InputObservation> {
        let observed = self
            .worker
            .observe_operator_input(OPERATOR, request_id)
            .await?
            .context("ACP input receipt is unavailable")?;
        ensure!(
            observed.message_id == acceptance.message_id && observed.accepted == acceptance.receipt,
            "ACP input receipt has a different source"
        );
        Ok(observed)
    }

    pub(crate) async fn wait_completion(&self, lease: &TurnLease<AtmanUuid>) -> Result<Completion> {
        ensure!(
            &lease.flow == self.worker.address(),
            "ACP turn belongs to another Flow"
        );
        let mut commits = self.worker.subscribe_commits();
        loop {
            if let Some(record) = self.worker.completion(Some(lease.turn.clone())).await? {
                ensure!(
                    &record.completion.lease == lease,
                    "ACP turn completion has a different source"
                );
                return Ok(record.completion);
            }
            tokio::select! {
                _ = self.closing.cancelled() => bail!("ACP session is closing"),
                result = commits.changed() => result?,
            }
        }
    }

    pub(crate) async fn withdraw_pending(
        &self,
        request_id: Uuid,
        acceptance: &Acceptance,
    ) -> Result<bool> {
        let mut pending = self.pending.lock().await;
        let removed = self.withdraw_input(request_id, acceptance).await?;
        pending.remove(&request_id);
        Ok(removed)
    }

    async fn withdraw_input(&self, request_id: Uuid, acceptance: &Acceptance) -> Result<bool> {
        let observed = self.observe_input(request_id, acceptance).await?;
        match observed.input {
            InputDisposition::Cancelled { .. } => return Ok(true),
            InputDisposition::Committed { .. } => return Ok(false),
            InputDisposition::Pending => (),
        }
        let Some(expected_head) = self.worker.status().await?.history_head else {
            bail!("ACP input has no editable history head");
        };
        let result = self
            .worker
            .edit_operator_inbox(
                OPERATOR,
                OperatorInboxEdit {
                    expected_head,
                    id: Uuid::now_v7(),
                    message: acceptance.message_id,
                    expected: acceptance.receipt.clone(),
                    change: OperatorInboxChange::Cancel,
                },
            )
            .await;
        if let Err(error) = result {
            return match self.observe_input(request_id, acceptance).await?.input {
                InputDisposition::Committed { .. } => Ok(false),
                InputDisposition::Cancelled { .. } => Ok(true),
                InputDisposition::Pending => Err(error.into()),
            };
        }
        Ok(true)
    }

    pub(crate) async fn cancel_run(&self, run: RunId<AtmanUuid>) -> Result<bool> {
        let address = self.worker.address().clone();
        Ok(self
            .worker
            .cancel_run(run, move |target| {
                if target != &address {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "ACP run belongs to another Flow",
                    ));
                }
                Ok(())
            })
            .await?
            .is_some())
    }

    async fn close(&self) -> Result<()> {
        self.closing.cancel();
        let mut pending = self.pending.lock().await;
        if self.native {
            pending.clear();
            return Ok(());
        }
        let SessionAttachment::Local(attachment) = &self.attachment else {
            bail!("Owned ACP Session has no local services");
        };
        let mut failure = {
            if let Some(permissions) = &attachment.permissions {
                permissions.disconnect();
            }
            self.set_editor_resources(None);
            attachment
                .session
                .stop_scheduling(self.worker.address().instance_id.clone())
                .await
                .err()
                .map(anyhow::Error::from)
        };
        for (request_id, acceptance) in pending.drain() {
            if let Err(error) = self.withdraw_input(request_id, &acceptance).await {
                failure.get_or_insert(error);
            }
        }
        attachment.prompts.disconnect();
        attachment.host.shutdown().await?;
        failure.map_or(Ok(()), Err)
    }
}

async fn borrowed_directory(
    worker: &FlowWorker,
    project: Option<&ProjectContext>,
) -> Result<PathBuf> {
    let cwd = worker
        .launch_record()
        .await?
        .and_then(|record| record.input.execution)
        .and_then(|execution| execution.authority.workspace_root)
        .or_else(|| project.map(|project| project.root().to_owned()))
        .context("The Flow has no recorded working directory")?;
    ensure!(
        directory(&cwd).await? == cwd,
        "The Flow's working directory changed"
    );
    Ok(cwd)
}

fn runtime_host(permissions: Option<&Arc<PermissionClients>>) -> RuntimeHost {
    // The process owns only ACP-created sessions. Give each one its native retirement boundary.
    RuntimeHost::with_services(HostServices {
        session_redactor: Some(Arc::new(session_redactor)),
        permission_clients: permissions.map(Arc::downgrade).unwrap_or_default(),
        ..HostServices::default()
    })
}

fn check_prompt_scope(closing: &CancellationToken, scope: &CancellationToken) -> io::Result<()> {
    if closing.is_cancelled() {
        return Err(io::Error::new(
            io::ErrorKind::NotConnected,
            "ACP session is closing",
        ));
    }
    if scope.is_cancelled() {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "ACP prompt was cancelled",
        ));
    }
    Ok(())
}

fn disconnected_prompts() -> Arc<Prompts> {
    let (notices, _) = mpsc::unbounded_channel();
    Arc::new(Prompts::new(notices))
}

async fn directory(path: &Path) -> Result<PathBuf> {
    ensure!(path.is_absolute(), "ACP working directory must be absolute");
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        let canonical = path
            .canonicalize()
            .context("resolving ACP working directory")?;
        ensure!(
            canonical.is_dir(),
            "ACP working directory is not a directory"
        );
        Ok(canonical)
    })
    .await?
}

fn check_directory(requested: Option<&Path>, recorded: &Path) -> Result<()> {
    ensure!(
        requested.is_none_or(|requested| requested == recorded),
        "ACP session working directory differs from its recorded directory"
    );
    Ok(())
}

fn marker(root: &Path, id: Uuid) -> PathBuf {
    RuntimeStore::session_directory(root, id).join(MARKER)
}

fn recorded_session(root: &Path, id: Uuid) -> Result<SessionInfo> {
    let entry = verify_session_marker(root, id)?;
    let recorded = RuntimeStore::inspect_session(root, id)?;
    session_info(&recorded.projection, id, entry)
}

fn deletion_request(root: &Path, id: Uuid) -> Result<SessionRemoval> {
    let entry = verify_session_marker(root, id)?;
    if let Some(request) = RuntimeStore::inspect_session_removal(root, id)? {
        return Ok(request);
    }
    let recorded = RuntimeStore::inspect_session(root, id)?;
    session_info(&recorded.projection, id, entry)?;
    ensure!(
        recorded.journal.trailing_bytes == 0,
        "ACP Session journal is incomplete"
    );
    Ok(SessionRemoval {
        session_id: id,
        expected: recorded
            .journal
            .cursor
            .context("ACP Session has no creation receipt")?,
    })
}

fn verify_session_marker(root: &Path, id: Uuid) -> io::Result<FlowInstanceId> {
    let path = marker(root, id);
    let directory = path.parent().expect("ACP marker is inside a Session");
    if !std::fs::symlink_metadata(directory)?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "unknown ACP session",
        ));
    }
    let metadata = std::fs::symlink_metadata(&path)?;
    if !metadata.is_file() || !matches!(metadata.len(), 16 | 32) {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "unknown ACP session",
        ));
    }
    let content = std::fs::read(path)?;
    let owner = content.get(..16).filter(|owner| *owner == id.as_bytes());
    let entry = match (owner, content.len()) {
        (Some(_), 16) => id,
        (Some(_), 32) => Uuid::from_slice(&content[16..]).expect("16-byte entry UUID"),
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "unknown ACP session",
            ));
        }
    };
    Ok(atman_rt::FlowInstanceId(entry.into()))
}

fn session_info(
    catalog: &SessionProjection,
    id: Uuid,
    entry: FlowInstanceId,
) -> Result<SessionInfo> {
    ensure!(catalog.descriptor.id == id, "ACP Session owner changed");
    let entry = catalog
        .flows
        .iter()
        .find(|row| row.id == entry)
        .context("ACP session has no original entry")?;
    let project = entry
        .project
        .as_ref()
        .context("ACP session has no recorded project")?;
    Ok(SessionInfo {
        id,
        cwd: project.root().to_owned(),
        title: catalog.title.clone(),
        entry: entry.id.clone(),
    })
}
