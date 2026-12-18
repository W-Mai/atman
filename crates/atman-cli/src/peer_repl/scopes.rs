//! Session runtimes retained independently of view selection.

use super::*;
use atman_runtime::user_input::{PreparedConversationEntry, prepare_conversation_entry};
use atman_runtime::{flow_runtime::catalog::SessionCatalog, flow_store::SessionRemoval};

pub(super) struct SessionSeed {
    pub config: ConfigHub,
    pub project: Option<atman_runtime::storage::ProjectContext>,
    pub directory: Option<std::path::PathBuf>,
    pub prompt_resolver: Option<Arc<dyn atman_runtime::rendezvous::PromptResolver>>,
}

impl From<&Attachment> for SessionSeed {
    fn from(scope: &Attachment) -> Self {
        Self {
            config: scope.config.clone(),
            project: scope.project.clone(),
            directory: None,
            prompt_resolver: scope.executor.tool_ctx.prompt_resolver.clone(),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum CreationMode {
    Interactive,
    Deferred,
}

pub(super) struct Scopes {
    pub(super) background: super::background::Services,
    pub(super) rpc: Arc<tokio::sync::OnceCell<super::rpc::RpcHost>>,
    rpc_state: std::sync::OnceLock<Arc<atman_daemon::DaemonState>>,
    rpc_opening: Arc<tokio::sync::Mutex<()>>,
    rpc_enabled: std::sync::atomic::AtomicBool,
    rpc_detached: Arc<std::sync::atomic::AtomicBool>,
    pub(super) startup_directory: Result<std::path::PathBuf, String>,
    startup_sessions: std::sync::Mutex<Vec<SessionRemoval>>,
    pub(super) root: std::path::PathBuf,
    pub(super) host: RuntimeHost,
    permissions: Option<Arc<PermissionClients>>,
    pub(super) prompts: Arc<prompts::Prompts>,
    loaded: Arc<tokio::sync::Mutex<HashMap<Uuid, Attachment>>>,
    pub catalog: SessionCatalog,
    pub(super) browse: super::tui::browse::DetailsCache,
    pub(super) indexed: Arc<atman_runtime::history_index::DiscoveryCache>,
    pub(super) indexed_read: tokio::sync::Mutex<()>,
}

impl Scopes {
    #[cfg(test)]
    pub fn new(root: &Path, initial: Attachment) -> Self {
        let scopes = Self::empty(
            root,
            initial.host.clone(),
            initial.permissions.clone(),
            initial.prompts.clone(),
        );
        scopes
            .loaded
            .try_lock()
            .expect("new scopes are unshared")
            .insert(initial.session.id(), initial);
        scopes
    }

    pub fn empty(
        root: &Path,
        host: RuntimeHost,
        permissions: Option<Arc<PermissionClients>>,
        prompts: Arc<prompts::Prompts>,
    ) -> Self {
        Self {
            background: Default::default(),
            rpc: Default::default(),
            rpc_state: Default::default(),
            rpc_opening: Default::default(),
            rpc_enabled: Default::default(),
            rpc_detached: Default::default(),
            root: root.to_owned(),
            startup_directory: std::env::current_dir()
                .and_then(|path| path.canonicalize())
                .map_err(|error| format!("Startup directory unavailable: {error}")),
            startup_sessions: Default::default(),
            catalog: SessionCatalog::new(Some(host.clone()), Some(root.to_owned())),
            host,
            permissions,
            prompts,
            loaded: Default::default(),
            browse: Default::default(),
            indexed: Default::default(),
            indexed_read: Default::default(),
        }
    }

    /// Install the local RuntimeHost target waker so authorized cross-session sends/watches/controls
    /// can attach a detached session and restore its entry scheduler automatically.
    pub(super) fn install_target_waker(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        self.host.set_target_waker(Arc::new(move |flow| {
            let weak = weak.clone();
            Box::pin(async move {
                let scopes = weak
                    .upgrade()
                    .ok_or_else(|| std::io::Error::other("local session scopes unavailable"))?;
                let attachment = scopes
                    .open_flow_scope(&flow)
                    .await
                    .map_err(std::io::Error::other)?;
                let _ = attachment
                    .restore_scheduling()
                    .await
                    .map_err(std::io::Error::other)?;
                Ok(())
            })
        }));
    }

    pub(super) async fn track_startup_session(&self, id: Uuid) -> Result<()> {
        let expected = self.host.session(id)?.snapshot().await?.cursor;
        let mut sessions = self.startup_sessions.lock().unwrap();
        if !sessions.iter().any(|session| session.session_id == id) {
            sessions.push(SessionRemoval {
                session_id: id,
                expected,
            });
        }
        Ok(())
    }

    pub(super) async fn discard_startup_sessions(&self, release_owners: bool) -> Vec<Uuid> {
        let sessions = std::mem::take(&mut *self.startup_sessions.lock().unwrap());
        let mut discarded = Vec::new();
        for request in sessions {
            let id = request.session_id;
            if release_owners {
                match self.host.release_unused_session(&request).await {
                    Ok(true) => {}
                    result => {
                        if let Err(error) = result {
                            atman_runtime::notify!(
                                warn,
                                "unused session release failed: {error:#}"
                            );
                        }
                        self.startup_sessions.lock().unwrap().push(request);
                        continue;
                    }
                }
            }
            let root = self.root.clone();
            let cleanup = tokio::task::spawn_blocking(move || {
                RuntimeStore::open(&root)?.discard_unused_session(&request)
            })
            .await;
            match cleanup
                .map_err(anyhow::Error::from)
                .and_then(|result| result)
            {
                Ok(true) => discarded.push(id),
                Ok(false) => {}
                Err(error) => {
                    atman_runtime::notify!(warn, "unused session cleanup failed: {error:#}")
                }
            }
        }
        discarded
    }

    pub fn enable_rpc(&self) {
        self.rpc_enabled
            .store(true, std::sync::atomic::Ordering::Release);
    }

    pub(super) fn rpc_initializing(&self) -> bool {
        self.rpc.get().is_none() && self.rpc_opening.try_lock().is_err()
    }

    /// One owned initializer installs the original endpoint even when a navigation waiter closes.
    pub async fn ensure_rpc(&self) -> Result<Option<&super::rpc::RpcHost>> {
        if !self.rpc_enabled.load(std::sync::atomic::Ordering::Acquire) {
            return Ok(None);
        }
        if self.rpc.get().is_none() {
            let opening = self.rpc_opening.clone().lock_owned().await;
            if self.rpc.get().is_none() {
                let permissions = self
                    .permissions
                    .clone()
                    .context("Native permission endpoints are unavailable")?;
                let state = self
                    .rpc_state
                    .get_or_init(|| {
                        super::rpc::state(
                            self.root.clone(),
                            self.host.clone(),
                            permissions,
                            self.prompts.clone(),
                        )
                    })
                    .clone();
                let slot = self.rpc.clone();
                let root = self.root.clone();
                let host = self.host.clone();
                let takeover = super::acp_host::takeover::Takeover::new(
                    root.clone(),
                    host.clone(),
                    self.loaded.clone(),
                );
                let detached = self.rpc_detached.clone();
                tokio::spawn(async move {
                    let _opening = opening;
                    let endpoint = super::rpc::start(root, host, state, takeover).await?;
                    slot.set(endpoint).map_err(|_| {
                        anyhow::anyhow!("Native RPC endpoint was already installed")
                    })?;
                    if detached.load(std::sync::atomic::Ordering::Acquire) {
                        slot.get().expect("installed endpoint").retire().await?;
                    }
                    Ok::<_, anyhow::Error>(())
                })
                .await??;
            }
        }
        let endpoint = self
            .rpc
            .get()
            .context("Native RPC initialization did not install an endpoint")?;
        endpoint.state.ensure_profile_port().await?;
        Ok(Some(endpoint))
    }

    pub async fn retire_presentation(&self) -> Result<()> {
        self.rpc_detached
            .store(true, std::sync::atomic::Ordering::Release);
        if let Some(endpoint) = self.rpc.get() {
            endpoint.retire().await?;
        }
        Ok(())
    }

    pub async fn enable_management(&self) {
        let _ = self.profile().await;
    }

    pub(super) async fn profile(&self) -> Result<atman_runtime::flow_runtime::host::ProfileHandle> {
        self.ensure_rpc().await?;
        let profile = match self.host.profile_control_port() {
            Some(profile) => profile,
            None => self.host.open_profile(&self.root).await?,
        };
        self.host.start_control_service()?;
        Ok(profile)
    }

    /// Explicit operator navigation initializes only missing entry data, never scheduling or grants.
    pub async fn open_management(
        self: &Arc<Self>,
        configuration: ConfigHub,
    ) -> Result<atman_runtime::flow_store::FlowRef> {
        let scopes = self.clone();
        tokio::spawn(async move {
            let profile = scopes.profile().await?;
            let view = profile
                .bootstrap(SessionConfiguration::Atman(configuration.source()))
                .await?;
            ensure!(
                view.unavailable.is_none(),
                "management profile unavailable: {}",
                view.unavailable.as_deref().unwrap_or_default()
            );
            let descriptor = view.profile.management
                .context("management binding is absent")?.session;
            let catalog = scopes.catalog.overview(descriptor.id).await?;
            let initial = atman_rt::FlowInstanceId(descriptor.id.into());
            let address = if let Some(instance_id) = catalog.summary.default_flow
                .filter(|id| id != &initial)
            {
                atman_runtime::flow_store::FlowRef {
                    session_id: descriptor.id.into(), instance_id,
                }
            } else {
                let SessionConfiguration::Atman(source) = &descriptor.configuration else {
                    bail!("management session requires an Atman configuration source to initialize its entry");
                };
                scopes.initialize_session_entry(
                    SessionSeed {
                        config: ConfigHub::from_source(source)?,
                        project: descriptor.project.clone(),
                        directory: None,
                        prompt_resolver: None,
                    },
                    descriptor.id,
                    descriptor,
                    CreationMode::Deferred,
                    None,
                ).await?
            };
            let current = profile.snapshot().await?;
            ensure!(
                current.unavailable.is_none()
                    && current.profile.management.as_ref().is_some_and(|binding|
                        binding.session.id == address.session_id.0),
                "management binding changed during navigation"
            );
            Ok(address)
        }).await?
    }

    pub async fn open(&self, id: Uuid) -> Result<Attachment> {
        self.open_selected(id, None).await
    }

    pub(super) async fn execution_session(&self, id: Uuid) -> Result<SessionHandle> {
        self.claim_session(id).await?;
        Ok(self.host.open_session(&self.root, id).await?)
    }

    pub(super) async fn claim_session(&self, id: Uuid) -> Result<()> {
        if let Some(endpoint) = self.ensure_rpc().await? {
            endpoint.claim(id).await?;
        }
        Ok(())
    }

    pub(super) async fn inspect_handoff_conflict(
        &self,
        id: Uuid,
        error: String,
    ) -> Option<atman_daemon::peer_transport::HandoffConflictReport> {
        let endpoint = self.ensure_rpc().await.ok()??;
        Some(endpoint.inspect_handoff_conflict(id, error).await)
    }

    pub(super) async fn settle_stale_handoffs(&self, id: Uuid) -> Result<usize> {
        let Some(endpoint) = self.ensure_rpc().await? else {
            return Ok(0);
        };
        Ok(endpoint.settle_stale_handoffs(id).await?)
    }

    pub async fn open_flow_scope(
        &self,
        flow: &atman_runtime::flow_store::FlowRef,
    ) -> Result<Attachment> {
        self.open_selected(flow.session_id.0, Some(flow.instance_id.clone()))
            .await
    }

    async fn open_selected(
        &self,
        id: Uuid,
        instance: Option<FlowInstanceId>,
    ) -> Result<Attachment> {
        self.claim_session(id).await?;
        self.enable_management().await;
        // Only navigation loads serialize. Existing views retain their own immutable scope.
        let mut loaded = self.loaded.lock().await;
        if let Some(scope) = loaded.get(&id)
            && !self
                .host
                .session(id)
                .is_ok_and(|current| scope.session.same_owner(&current))
        {
            loaded.remove(&id);
        }
        if let Some(scope) = loaded.get(&id) {
            let scope = scope.clone();
            drop(loaded);
            let catalog = scope.session.snapshot().await?.catalog;
            let project = execution::selected_project(&catalog, instance.as_ref())?;
            return scope.for_project(project).await;
        }
        let scope = Attachment::open_selected(
            &self.root,
            id,
            self.host.clone(),
            self.permissions.clone(),
            self.prompts.clone(),
            instance,
        )
        .await?;
        loaded.insert(id, scope.clone());
        Ok(scope)
    }

    pub async fn remove_session(
        self: &Arc<Self>,
        request: atman_tui::flow_hub::SessionRemovalRequest,
        current: Option<atman_tui::project_hub::SessionTarget>,
    ) -> Result<()> {
        ensure!(
            current.as_ref() != Some(&request.target()),
            "Cannot delete the current session; switch to another session first"
        );
        let scopes = self.clone();
        tokio::spawn(async move {
            let request = match request {
                atman_tui::flow_hub::SessionRemovalRequest::Persistent(request) => request,
                atman_tui::flow_hub::SessionRemovalRequest::Legacy(request) => {
                    let root = scopes.root.clone();
                    // The review action explicitly confirms the old executor has stopped.
                    return tokio::task::spawn_blocking(move || {
                        RuntimeStore::open(&root)?.delete_legacy_session(&request, true)
                    })
                    .await?;
                }
                atman_tui::flow_hub::SessionRemovalRequest::Remote { .. } => {
                    anyhow::bail!("Open this Session's Host to delete it")
                }
            };
            let mut loaded = scopes.loaded.lock().await;
            let id = request.session_id;
            let result = scopes
                .host
                .close_and_delete_session(&scopes.root, request)
                .await;
            // Eviction follows accepted removal even if the requesting view disappears.
            if scopes.host.session(id).is_err() {
                loaded.remove(&id);
            }
            result
        })
        .await?
    }

    pub async fn cancel_watcher(
        &self,
        owner: atman_runtime::flow_store::FlowRef,
        id: Uuid,
    ) -> Result<()> {
        if let Some(session_dir) = self
            .host
            .session_storage_dir(owner.session_id.0)
            .or_else(|| self.catalog.session_storage_dir(owner.session_id.0))
            && atman_runtime::remote_host::cancel_remote_mesh_watcher_async(
                session_dir,
                owner.instance_id.0.0,
                id,
            )
            .await
        {
            return Ok(());
        }
        // UI controls are authenticated operator requests; they never borrow a model turn lease.
        let worker = self.host.flow(&owner).await?;
        worker
            .unwatch(id, move |actual| {
                if actual == &owner {
                    Ok(())
                } else {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "watcher owner differs from selected flow",
                    ))
                }
            })
            .await?;
        Ok(())
    }

    pub async fn register_process_watcher(
        &self,
        owner: atman_runtime::flow_store::FlowRef,
        watch: atman_runtime::flow_store::process_watch::ProcessWatch,
    ) -> Result<()> {
        self.host
            .flow(&owner)
            .await?
            .watch_process_source(watch, move |actual| {
                if actual == &owner {
                    Ok(())
                } else {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "watcher owner differs from selected flow",
                    ))
                }
            })
            .await?;
        Ok(())
    }

    pub async fn process_watch_sources(
        &self,
        owner: &atman_runtime::flow_store::FlowRef,
    ) -> Result<Vec<atman_runtime::flow_runtime::ProcessWatchSource>> {
        Ok(self
            .host
            .session(owner.session_id.0)?
            .process_watch_sources(owner.instance_id.clone())
            .await?)
    }

    pub async fn register_watcher(
        &self,
        owner: atman_runtime::flow_store::FlowRef,
        subscription: atman_runtime::flow_store::subscription::FlowSubscription,
    ) -> Result<()> {
        use atman_runtime::flow_store::subscription::SubscriptionPurpose;
        ensure!(
            subscription.purpose == SubscriptionPurpose::Watcher && subscription.reply.is_none(),
            "watcher controls cannot create internal result routes"
        );
        self.prepare_watch_source(&owner, &subscription).await?;
        self.ensure_operator_watch_grant(&owner, &subscription.source)
            .await?;
        self.host
            .watch_events(owner.clone(), subscription, move |actual| {
                if actual == &owner {
                    Ok(())
                } else {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "watcher owner differs from selected flow",
                    ))
                }
            })
            .await?;
        Ok(())
    }

    pub async fn replace_watcher(
        &self,
        owner: atman_runtime::flow_store::FlowRef,
        expected: atman_runtime::flow_store::watch_edit::WatchDefinition,
        replacement: atman_runtime::flow_store::watch_edit::WatchDefinition,
    ) -> Result<()> {
        if let Some(session_dir) = self
            .host
            .session_storage_dir(owner.session_id.0)
            .or_else(|| self.catalog.session_storage_dir(owner.session_id.0))
        {
            let is_remote_mesh = atman_runtime::remote_host::list_remote_mesh_watchers_async(
                session_dir,
                owner.instance_id.0.0,
                false,
            )
            .await
            .into_iter()
            .any(|mesh| mesh.watch_id == expected.id());
            if is_remote_mesh {
                anyhow::bail!(
                    "Remote mesh watchers cannot be edited in place; cancel and re-create instead."
                );
            }
        }
        if let atman_runtime::flow_store::watch_edit::WatchDefinition::Flow(subscription) =
            &replacement
        {
            self.prepare_watch_source(&owner, subscription).await?;
            self.ensure_operator_watch_grant(&owner, &subscription.source)
                .await?;
        }
        self.host
            .replace_watcher(owner.clone(), expected, replacement, move |actual| {
                if actual == &owner {
                    Ok(())
                } else {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "watcher owner differs from selected flow",
                    ))
                }
            })
            .await?;
        Ok(())
    }

    async fn ensure_operator_watch_grant(
        &self,
        owner: &atman_runtime::flow_store::FlowRef,
        source: &atman_runtime::flow_store::FlowRef,
    ) -> Result<()> {
        use atman_runtime::flow_store::access::{AccessTarget, FlowAction, FlowGrant};
        if owner.session_id == source.session_id {
            return Ok(());
        }
        let session = self.host.session(owner.session_id.0)?;
        if self.host.allows_durable_scope(
            &session,
            owner,
            &AccessTarget::Flow(source.clone()),
            FlowAction::Watch,
        ) {
            return Ok(());
        }
        let grant = FlowGrant {
            id: Uuid::now_v7(),
            grantee: owner.clone(),
            target: AccessTarget::Flow(source.clone()),
            actions: [FlowAction::Discover, FlowAction::Watch].into(),
        };
        for attempt in 0..3 {
            let expected = session.snapshot().await?.cursor;
            match session.grant_access(expected, grant.clone()).await {
                Ok(_) => return Ok(()),
                Err(error)
                    if attempt < 2
                        && error.kind() == std::io::ErrorKind::InvalidInput
                        && error.to_string().contains("cursor") =>
                {
                    continue;
                }
                Err(error) => return Err(error.into()),
            }
        }
        anyhow::bail!("could not commit cross-session watcher access grant")
    }

    async fn prepare_watch_source(
        &self,
        owner: &atman_runtime::flow_store::FlowRef,
        subscription: &atman_runtime::flow_store::subscription::FlowSubscription,
    ) -> Result<()> {
        let recorded = self
            .host
            .flow(owner)
            .await?
            .flow_subscriptions()
            .await?
            .iter()
            .any(|record| record.subscription.id == subscription.id);
        let id = subscription.source.session_id.0;
        if !recorded {
            if let Some(port) = self.host.peer_port() {
                match port
                    .locate(atman_runtime::flow_runtime::peer::PeerTarget::Session(id))
                    .await
                {
                    Ok(_) => return Ok(()),
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotConnected
                        ) => {}
                    Err(error) => return Err(error.into()),
                }
            }
            self.execution_session(id).await?;
        }
        Ok(())
    }

    /// Read durable `SessionAccess` grants for `:links` without cold-opening an execution owner.
    pub(super) async fn read_session_access_grants(
        &self,
        session_id: Uuid,
    ) -> Vec<atman_proto::access::SessionAccessGrantView> {
        use atman_proto::access::{FlowAccessAction, SessionAccessGrantView, SessionAccessTarget};
        use atman_runtime::flow_store::access::{AccessTarget, FlowAction};

        let to_wire_action = |action: FlowAction| match action {
            FlowAction::Discover => FlowAccessAction::Discover,
            FlowAction::ReadOutput => FlowAccessAction::ReadOutput,
            FlowAction::ReadContext => FlowAccessAction::ReadContext,
            FlowAction::Send => FlowAccessAction::Send,
            FlowAction::Watch => FlowAccessAction::Watch,
            FlowAction::Control => FlowAccessAction::Control,
            FlowAction::ManageGoal => FlowAccessAction::ManageGoal,
            FlowAction::Rename => FlowAccessAction::Rename,
            FlowAction::ApprovePermission => FlowAccessAction::ApprovePermission,
            FlowAction::Delegate => FlowAccessAction::Delegate,
        };
        let to_wire_address =
            |flow: &atman_runtime::flow_store::FlowRef| atman_proto::flows::FlowAddress {
                session_id: atman_proto::SessionId(flow.session_id.0),
                instance_id: flow.instance_id.0.0,
            };
        let normalize = |raw: &str| {
            let path = std::path::Path::new(raw);
            std::fs::canonicalize(path)
                .unwrap_or_else(|_| path.to_path_buf())
                .to_string_lossy()
                .into_owned()
        };
        let root = self.root.clone();
        let peek = |id: Uuid| -> (Option<String>, Option<String>) {
            let live = self
                .host
                .session(id)
                .ok()
                .and_then(|s| s.subscribe_title().borrow().clone());
            let Ok(recorded) = RuntimeStore::inspect_session(&root, id) else {
                return (live, None);
            };
            let title = live
                .or(recorded.projection.title)
                .or(Some(recorded.projection.descriptor.title))
                .filter(|v| !v.trim().is_empty());
            let project = recorded
                .projection
                .project
                .or(recorded.projection.descriptor.project)
                .map(|p| p.root().to_string_lossy().into_owned());
            (title, project)
        };

        let (_, source_project) = peek(session_id);
        let raw_grants = if let Ok(handle) = self.host.session(session_id) {
            handle
                .snapshot()
                .await
                .map(|snap| {
                    snap.catalog
                        .access
                        .grants()
                        .filter(|r| !r.revoked)
                        .map(|r| r.grant.clone())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        } else {
            let data = self.root.clone();
            tokio::task::spawn_blocking(move || RuntimeStore::inspect_session(&data, session_id))
                .await
                .ok()
                .and_then(Result::ok)
                .map(|rec| {
                    rec.projection
                        .access
                        .grants()
                        .filter(|r| !r.revoked)
                        .map(|r| r.grant.clone())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };

        raw_grants
            .into_iter()
            .map(|grant| {
                let (target_session_title, target_project_root, cross_project, target) =
                    match &grant.target {
                        AccessTarget::AllSessions => (
                            Some("All sessions on host".into()),
                            None,
                            true,
                            SessionAccessTarget::AllSessions,
                        ),
                        AccessTarget::RemoteHost(host) => (
                            Some(format!("Remote host {host}")),
                            None,
                            true,
                            SessionAccessTarget::RemoteHost { host: host.clone() },
                        ),
                        AccessTarget::Session(id) => {
                            let (title, proj) = peek(*id);
                            let same = *id == session_id
                                || match (source_project.as_deref(), proj.as_deref()) {
                                    (Some(l), Some(r)) => normalize(l) == normalize(r),
                                    _ => false,
                                };
                            (
                                title,
                                proj,
                                !same,
                                SessionAccessTarget::Session { session_id: *id },
                            )
                        }
                        AccessTarget::Flow(flow) => {
                            let (title, proj) = peek(flow.session_id.0);
                            let same = flow.session_id.0 == session_id
                                || match (source_project.as_deref(), proj.as_deref()) {
                                    (Some(l), Some(r)) => normalize(l) == normalize(r),
                                    _ => false,
                                };
                            (
                                title,
                                proj,
                                !same,
                                SessionAccessTarget::Flow {
                                    flow: to_wire_address(flow),
                                },
                            )
                        }
                    };
                SessionAccessGrantView {
                    grant_id: grant.id,
                    grantee: to_wire_address(&grant.grantee),
                    target,
                    actions: grant.actions.into_iter().map(to_wire_action).collect(),
                    target_session_title,
                    target_project_root,
                    cross_project,
                }
            })
            .collect()
    }

    pub(super) async fn revoke_session_access(
        &self,
        session_id: Uuid,
        grant_id: Uuid,
    ) -> Result<()> {
        let session = self.execution_session(session_id).await?;
        for attempt in 0..3 {
            let expected = session.snapshot().await?.cursor;
            match session.revoke_access(expected, grant_id).await {
                Ok(_) => return Ok(()),
                Err(error)
                    if attempt < 2
                        && error.kind() == std::io::ErrorKind::InvalidInput
                        && error.to_string().contains("cursor") =>
                {
                    continue;
                }
                Err(error) => return Err(error.into()),
            }
        }
        anyhow::bail!("could not revoke session access grant")
    }

    pub async fn startup_recent(
        &self,
        source: &Attachment,
        limit: usize,
    ) -> Result<Vec<atman_tui::app::StartupSessionEntry>> {
        enum Candidate {
            Instance(Uuid),
            Legacy(crate::SessionRow),
        }
        let ids = self.catalog.ids().await?;
        let root = self.root.clone();
        let current = source.session.id();
        let project = source.project.as_ref().map(|p| p.root().to_owned());
        let rows = tokio::task::spawn_blocking(move || {
            let mut rows = Vec::new();
            for id in ids.into_iter().filter(|id| *id != current) {
                let Ok(read) = RuntimeStore::inspect_session(&root, id) else {
                    continue;
                };
                if read.projection.default_flow.is_none()
                    || read.projection.project.as_ref().map(|p| p.root()) != project.as_deref()
                {
                    continue;
                }
                rows.push((
                    read.activity_time(),
                    id.to_string(),
                    Candidate::Instance(id),
                ));
            }
            if let Some(project) = project {
                let query =
                    atman_runtime::session_meta::SessionDiscoveryQuery::current_project(&project);
                for row in crate::list_recent_sessions(&root, limit, Some(&query))? {
                    if Uuid::parse_str(&row.sid).is_ok()
                        && std::fs::symlink_metadata(root.join("sessions").join(&row.sid))
                            .is_ok_and(|metadata| metadata.file_type().is_dir())
                    {
                        rows.push((Some(row.mtime), row.sid.clone(), Candidate::Legacy(row)));
                    }
                }
            }
            rows.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| right.1.cmp(&left.1)));
            Ok::<_, anyhow::Error>(rows)
        })
        .await??;
        let mut recent = Vec::new();
        for (activity, _, candidate) in rows {
            if recent.len() == limit {
                break;
            }
            let id = match candidate {
                Candidate::Instance(id) => id,
                Candidate::Legacy(row) => {
                    let root = self.root.clone();
                    recent.push(
                        tokio::task::spawn_blocking(move || {
                            crate::legacy_startup_entry(&root, row, std::time::SystemTime::now())
                        })
                        .await?,
                    );
                    continue;
                }
            };
            let Ok(view) = self.catalog.overview(id).await else {
                continue;
            };
            let Some(instance_id) = view.summary.default_flow else {
                continue;
            };
            let age = activity
                .map(|time| {
                    crate::format_age(
                        std::time::SystemTime::now()
                            .duration_since(time)
                            .unwrap_or_default()
                            .as_secs(),
                    )
                })
                .unwrap_or_else(|| "Recorded".into());
            let activity = match view.summary.flow_count {
                Some(1) => format!("{age}  ·  1 flow"),
                Some(count) => format!("{age}  ·  {count} flows"),
                None => age,
            };
            recent.push(atman_tui::app::StartupSessionEntry {
                target: atman_tui::app::StartupSessionTarget::Flow(
                    atman_runtime::flow_store::FlowRef {
                        session_id: id.into(),
                        instance_id,
                    },
                ),
                short_id: id.to_string().chars().take(8).collect(),
                goal: view.default_goal.or(view.summary.title),
                project: view
                    .summary
                    .project_root
                    .as_deref()
                    .map(crate::short_project_path),
                activity,
            });
        }
        Ok(recent)
    }

    /// Accepted creation outlives its caller and requires no existing session.
    pub async fn create_session(
        self: &Arc<Self>,
        source: SessionSeed,
        request: Uuid,
        mode: CreationMode,
    ) -> Result<atman_runtime::flow_store::FlowRef> {
        let scopes = self.clone();
        tokio::spawn(async move { scopes.create_session_owned(source, request, mode).await })
            .await?
    }

    async fn create_session_owned(
        &self,
        source: SessionSeed,
        request: Uuid,
        mode: CreationMode,
    ) -> Result<atman_runtime::flow_store::FlowRef> {
        let descriptor = SessionDescriptor {
            id: request,
            title: "New session".into(),
            project: source.project.clone(),
            configuration: SessionConfiguration::Atman(source.config.source()),
        };
        self.initialize_session_entry(source, request, descriptor, mode, None)
            .await
    }

    pub(super) async fn initialize_session_entry(
        &self,
        source: SessionSeed,
        request: Uuid,
        descriptor: SessionDescriptor,
        mode: CreationMode,
        continuation: Option<super::continuation::HistorySeed>,
    ) -> Result<atman_runtime::flow_store::FlowRef> {
        self.claim_session(request).await?;
        if matches!(mode, CreationMode::Interactive) {
            self.enable_management().await;
        }
        use atman_runtime::flow_runtime::launch::EntryExecution;
        use atman_runtime::flow_store::{
            FlowDescriptor, FlowRef,
            launch::{EntryBinding, EntryRequest, LaunchInput},
        };
        ensure!(
            !request.is_nil(),
            "session creation requires a request identity"
        );
        let address = FlowRef {
            session_id: request.into(),
            instance_id: atman_rt::FlowInstanceId(request.into()),
        };
        let mut loaded = self.loaded.lock().await;
        let prepared = if loaded.contains_key(&request) {
            None
        } else {
            let root = self.root.clone();
            let expected = descriptor.clone();
            let exists = tokio::task::spawn_blocking(move || {
                match RuntimeStore::inspect_session(&root, request) {
                    Ok(existing) if existing.projection.descriptor == expected => Ok(true),
                    Ok(_) => Err(std::io::Error::other(
                        "session creation identity conflicts with another scope",
                    )),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
                    Err(error) => Err(error),
                }
            })
            .await??;
            if exists {
                None
            } else {
                Some(prepare_conversation_entry(
                    &source.config,
                    &descriptor,
                    descriptor.project.as_ref(),
                    None,
                    continuation.is_none(),
                    source.directory.as_deref(),
                )?)
            }
        };
        let session = self
            .host
            .create_session(&self.root, descriptor.clone())
            .await?;
        let catalog = session.snapshot().await?;
        ensure!(
            catalog.catalog.descriptor == descriptor,
            "session creation identity conflicts with another scope"
        );
        let registered = catalog
            .catalog
            .flows
            .iter()
            .find(|row| row.id == address.instance_id);
        let project = registered.map_or_else(
            || catalog.catalog.project.clone(),
            |row| row.project.clone(),
        );
        let retained = if registered.is_some() {
            let worker = session.open_flow(address.instance_id.clone()).await?;
            let entry = worker.descriptor().await?;
            ensure!(
                entry.creation_request == request && entry.created_by.is_none(),
                "initial flow creation identity conflicts with the request"
            );
            if let Some(record) = worker.launch_record().await? {
                if let Some(directory) = &source.directory {
                    ensure!(
                        record
                            .input
                            .execution
                            .as_ref()
                            .and_then(|entry| entry.authority.workspace_root.as_ref())
                            == Some(directory),
                        "session creation identity conflicts with its working directory"
                    );
                }
                ensure!(
                    record
                        .input
                        .continued_from
                        .as_ref()
                        .map(|source| (source.session_id, &source.owner))
                        == continuation
                            .as_ref()
                            .map(|seed| (seed.source.session_id, &seed.source.owner)),
                    "session creation identity conflicts with its history source"
                );
                return Ok(address);
            }
            Some(entry)
        } else {
            None
        };
        let PreparedConversationEntry {
            entry,
            start,
            trust,
            authority,
        } = match prepared.filter(|_| retained.is_none() && project == descriptor.project) {
            Some(prepared) => prepared,
            None => prepare_conversation_entry(
                &source.config,
                &descriptor,
                project.as_ref(),
                retained.as_ref().map(FlowDescriptor::entry).transpose()?,
                continuation.is_none(),
                source.directory.as_deref(),
            )?,
        };
        let descriptor = retained.unwrap_or(FlowDescriptor {
            address: address.clone(),
            creation_request: request,
            created_by: None,
            content: entry.into(),
        });
        let inherited = continuation
            .as_ref()
            .map(|seed| seed.prepare())
            .transpose()?;
        let input = LaunchInput {
            name: None,
            display_label: None,
            scope: None,
            workspace: None,
            initial_goal: None,
            inherited_outputs: inherited
                .as_ref()
                .map(|(_, outputs)| outputs.clone())
                .unwrap_or_default(),
            continued_from: continuation.as_ref().map(|seed| seed.source.clone()),
            inherited_context: continuation
                .as_ref()
                .map(|seed| seed.transcript.context.clone())
                .unwrap_or_default(),
            result_route: None,
            request: EntryRequest {
                request_id: request,
                sender: SenderIdentity::Host(USER),
                recipient: address.clone(),
                arguments: Default::default(),
                invocation: Default::default(),
                start,
            },
            execution: Some(EntryBinding {
                user_routes: true,
                session_start: continuation.is_none(),
                first_turn: atman_rt::TurnId(request.into()),
                first_run: atman_rt::RunId(request.into()),
                authority: authority.clone(),
            }),
        };
        if let CreationMode::Interactive = mode {
            let preferences = session.subscribe_input_preferences();
            let trust = {
                let settings = preferences.borrow();
                if settings.is_loaded() {
                    settings.trust.clone()
                } else {
                    trust
                }
            };
            let mut scope = match loaded.get(&request) {
                Some(scope) => scope.clone(),
                None => {
                    Attachment::open_selected(
                        &self.root,
                        request,
                        self.host.clone(),
                        self.permissions.clone(),
                        self.prompts.clone(),
                        registered.map(|row| row.id.clone()),
                    )
                    .await?
                }
            }
            .for_project(project)
            .await?;
            scope.executor.tool_ctx.prompt_resolver = source.prompt_resolver;
            // Retain the scoped prompt transport before scheduling startup work.
            loaded.insert(request, scope.clone());
            self.host
                .launch_entry(
                    descriptor,
                    input,
                    EntryExecution {
                        executor: scope.executor.clone(),
                        authority,
                        trust,
                        yield_interval: YIELD,
                        catalog: catalog.cursor,
                    },
                    |_, _| Ok(()),
                )
                .await?;
        } else {
            self.host
                .launch_flow_at(descriptor, input, catalog.cursor, |_, _| Ok(()))
                .await?;
        }
        Ok(address)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atman_runtime::flow_store::{EntrySnapshot, FlowDescriptor, FlowRef, FlowTransition};

    #[tokio::test]
    async fn session_removal_protects_current_target_before_opening_or_closing_storage() {
        let data = tempfile::tempdir().unwrap();
        let host = RuntimeHost::default();
        let (notices, _received) = mpsc::unbounded_channel();
        let scopes = Arc::new(Scopes::empty(
            data.path(),
            host.clone(),
            None,
            Arc::new(prompts::Prompts::new(notices)),
        ));
        let id = Uuid::now_v7();
        let request = atman_tui::flow_hub::SessionRemovalRequest::Persistent(
            atman_runtime::flow_store::SessionRemoval {
                session_id: id,
                expected: atman_runtime::event_log::journal::CommitReceipt {
                    journal_id: id,
                    sequence: 1,
                    digest: "a".repeat(64),
                },
            },
        );
        let error = scopes
            .remove_session(
                request,
                Some(atman_tui::project_hub::SessionTarget::Persistent(id)),
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("current session"));
        assert!(host.sessions().is_empty());
        assert!(!data.path().join("runtime-v1").exists());
        host.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn prepared_initial_entry_reuses_retained_source_and_project_after_reopening() {
        use atman_runtime::{source_program::load_program, storage::ProjectContext};
        for mode in [CreationMode::Interactive, CreationMode::Deferred] {
            let data = tempfile::tempdir().unwrap();
            let config = ConfigHub::from_config_dir(data.path().join("config"));
            let a = data.path().join("a");
            let b = data.path().join("b");
            let c = data.path().join("c");
            for path in [config.config_dir(), &a, &b, &c] {
                std::fs::create_dir_all(path).unwrap();
            }
            std::fs::write(config.config_dir().join("config.toml"), "").unwrap();
            std::fs::create_dir_all(config.config_dir().join("commands")).unwrap();
            std::fs::write(
                config.config_dir().join("commands/agent.at"),
                "flow broken(",
            )
            .unwrap();
            std::fs::write(
                config.config_dir().join("on_session_start.at"),
                "flow startup() -> string { return final.answer(message: \"ready\") }",
            )
            .unwrap();
            for (path, label) in [(&a, "ALPHA"), (&b, "BETA"), (&c, "GAMMA")] {
                std::fs::write(path.join("AGENTS.md"), format!("# scope-rule\n{label}")).unwrap();
            }
            let original = ProjectContext::resolve(&config, &a, data.path()).unwrap();
            let captured = ProjectContext::resolve(&config, &b, data.path()).unwrap();
            let current = ProjectContext::resolve(&config, &c, data.path()).unwrap();
            let request = Uuid::now_v7();
            let descriptor = SessionDescriptor {
                id: request,
                title: "New session".into(),
                project: Some(original.clone()),
                configuration: SessionConfiguration::Atman(config.source()),
            };
            let path = b.join("main.at");
            let helper = b.join("helper.at");
            std::fs::write(&helper, "pub flow tag() -> string { return \"retained\" }").unwrap();
            std::fs::write(
                &path,
                r#"
                use "./helper.at"::tag
                flow main(input: string) -> string {
                    contract { invocation { user_message: input } }
                    tag = tag().await
                    rule = rule.fetch(name: "scope-rule")
                    return final.answer(message: tag + "|" + rule + "|" + input)
                }
            "#,
            )
            .unwrap();
            let program =
                load_program(&path, &descriptor.source_roots_for(Some(&captured))).unwrap();
            let entry = FlowDescriptor {
                address: FlowRef {
                    session_id: request.into(),
                    instance_id: atman_rt::FlowInstanceId(request.into()),
                },
                creation_request: request,
                created_by: None,
                content: EntrySnapshot {
                    path: program.entry_path().unwrap().to_owned(),
                    name: "main".into(),
                    bundle: program.revision_bundle(),
                }
                .into(),
            };
            let store = RuntimeStore::open(data.path()).unwrap();
            let mut writer = store.create_session(descriptor.clone()).unwrap();
            writer
                .set_project(&writer.cursor().clone(), Some(captured.clone()))
                .unwrap();
            let prepared = writer.create_flow(entry.clone()).unwrap();
            writer
                .set_project(&writer.cursor().clone(), Some(current.clone()))
                .unwrap();
            let mut selected = entry.clone();
            selected.address.instance_id = FlowInstanceId::now();
            selected.creation_request = Uuid::now_v7();
            let selected_id = selected.address.instance_id.clone();
            let selected_flow = writer.create_flow(selected).unwrap();
            writer
                .select_default(&writer.cursor().clone(), selected_id.clone())
                .unwrap();
            drop(selected_flow);
            drop(prepared);
            drop(writer);
            std::fs::remove_file(path).unwrap();
            std::fs::remove_file(helper).unwrap();
            let host = RuntimeHost::default();
            let (notices, _received) = mpsc::unbounded_channel();
            let scopes = Arc::new(Scopes::empty(
                data.path(),
                host.clone(),
                None,
                Arc::new(prompts::Prompts::new(notices)),
            ));
            // The default view may be bound to another instance while this entry remains Prepared.
            let opened = scopes.open(request).await.unwrap();
            assert_eq!(opened.project.as_ref(), Some(&current));
            let seed = || SessionSeed {
                config: config.clone(),
                project: Some(original.clone()),
                directory: None,
                prompt_resolver: None,
            };
            let address = scopes.create_session(seed(), request, mode).await.unwrap();
            assert_eq!(address, entry.address);
            let worker = host.flow(&address).await.unwrap();
            assert_eq!(worker.descriptor().await.unwrap(), entry);
            assert_eq!(worker.project().await.unwrap().as_ref(), Some(&captured));
            let record = worker.launch_record().await.unwrap().unwrap();
            assert_eq!(
                record
                    .input
                    .execution
                    .as_ref()
                    .unwrap()
                    .authority
                    .workspace_root
                    .as_deref(),
                Some(captured.root()),
            );
            if matches!(mode, CreationMode::Deferred) {
                assert!(worker.context().messages_full().is_empty());
                assert_eq!(worker.snapshot().await.unwrap().pending.len(), 1);
                assert!(
                    host.session(request)
                        .unwrap()
                        .scheduling_status(address.instance_id.clone())
                        .await
                        .unwrap()
                        .is_none()
                );
            }
            let scope = scopes.open_flow_scope(&address).await.unwrap();
            scope.bind(&worker).await.unwrap();
            host.wait_quiescent().await.unwrap();
            let before = worker.snapshot().await.unwrap().cursor;
            // Once activated, retries do not reload startup or enqueue another greeting.
            std::fs::write(
                config.config_dir().join("on_session_start.at"),
                "flow broken(",
            )
            .unwrap();
            assert_eq!(
                scopes.create_session(seed(), request, mode).await.unwrap(),
                address
            );
            assert_eq!(worker.snapshot().await.unwrap().cursor, before);
            std::fs::remove_file(config.config_dir().join("on_session_start.at")).unwrap();
            scope
                .command(&worker, ":invoke {\"input\":\"hello\"}")
                .await
                .unwrap();
            host.wait_quiescent().await.unwrap();
            let messages = worker.context().messages_full();
            let answer = messages.last().unwrap().text_concat();
            assert!(
                answer.contains("retained|")
                    && answer.contains("BETA")
                    && answer.ends_with("|hello"),
                "{answer}"
            );
            assert!(!answer.contains("ALPHA") && !answer.contains("GAMMA"));
            assert_eq!(
                messages
                    .iter()
                    .filter(|message| message.text_concat() == "ready")
                    .count(),
                1
            );
            let catalog = host.session(request).unwrap().snapshot().await.unwrap();
            assert_eq!(catalog.catalog.descriptor, descriptor);
            assert_eq!(catalog.catalog.project.as_ref(), Some(&current));
            assert_eq!(catalog.catalog.flows.len(), 2);
            assert_eq!(catalog.catalog.default_flow.as_ref(), Some(&selected_id));
            host.shutdown().await.unwrap();
        }
    }

    #[tokio::test]
    async fn watcher_registration_attaches_storage_without_models_and_retains_retry_identity() {
        use atman_runtime::flow_store::{
            access::{AccessTarget, FlowAction, FlowGrant},
            subscription::{FlowEventFilter, FlowSubscription, SubscriptionPurpose},
        };
        let data = tempfile::tempdir().unwrap();
        let config = ConfigHub::from_config_dir(data.path().join("config"));
        std::fs::create_dir_all(config.config_dir()).unwrap();
        std::fs::write(config.config_dir().join("config.toml"), "").unwrap();
        let host = RuntimeHost::default();
        let (notices, _received) = mpsc::unbounded_channel();
        let scopes = Arc::new(Scopes::empty(
            data.path(),
            host.clone(),
            None,
            Arc::new(prompts::Prompts::new(notices)),
        ));
        let owner = scopes.open_management(config).await.unwrap();
        let recipient = host.flow(&owner).await.unwrap();
        let before = recipient.snapshot().await.unwrap();
        let mut descriptor = recipient.descriptor().await.unwrap();
        let source_id = Uuid::now_v7();
        descriptor.address.session_id = source_id.into();
        descriptor.creation_request = Uuid::now_v7();
        let source = descriptor.address.clone();
        let mut stored = RuntimeStore::open(data.path())
            .unwrap()
            .create_session(SessionDescriptor {
                id: source_id,
                project: None,
                configuration: Default::default(),
                title: "Detached source".into(),
            })
            .unwrap();
        let mut flow = stored.create_flow(descriptor).unwrap();
        flow.transition(flow.state().revision(), FlowTransition::Activated)
            .unwrap();
        drop(flow);
        drop(stored);
        assert!(host.session(source_id).is_err());
        let subscription = FlowSubscription {
            id: Uuid::now_v7(),
            source: source.clone(),
            filter: FlowEventFilter::FinalAnswers,
            once: false,
            purpose: SubscriptionPurpose::Watcher,
            expires_at: None,
            reply: None,
        };
        assert!(
            scopes
                .register_watcher(owner.clone(), subscription.clone())
                .await
                .is_err()
        );
        assert!(recipient.flow_subscriptions().await.unwrap().is_empty());
        let session = host.session(owner.session_id.0).unwrap();
        let grant = Uuid::now_v7();
        session
            .grant_access(
                session.snapshot().await.unwrap().cursor,
                FlowGrant {
                    id: grant,
                    grantee: owner.clone(),
                    target: AccessTarget::Flow(source),
                    actions: [FlowAction::Watch].into(),
                },
            )
            .await
            .unwrap();
        scopes
            .register_watcher(owner.clone(), subscription.clone())
            .await
            .unwrap();
        let registered = recipient.snapshot().await.unwrap();
        assert_eq!(registered.state, before.state);
        assert_eq!(registered.pending.len(), before.pending.len());
        assert!(scopes.loaded.lock().await.is_empty());
        assert!(
            host.session(source_id)
                .unwrap()
                .scheduling_status(subscription.source.instance_id.clone())
                .await
                .unwrap()
                .is_none()
        );
        let original =
            atman_runtime::flow_store::watch_edit::WatchDefinition::Flow(subscription.clone());
        let subscription = FlowSubscription {
            id: Uuid::now_v7(),
            once: true,
            ..subscription
        };
        let edited =
            atman_runtime::flow_store::watch_edit::WatchDefinition::Flow(subscription.clone());
        scopes
            .replace_watcher(owner.clone(), original.clone(), edited.clone())
            .await
            .unwrap();
        let registered = recipient.snapshot().await.unwrap();
        assert_eq!(registered.state, before.state);
        assert_eq!(registered.pending, before.pending);
        assert!(scopes.loaded.lock().await.is_empty());
        session
            .revoke_access(session.snapshot().await.unwrap().cursor, grant)
            .await
            .unwrap();
        scopes
            .register_watcher(owner.clone(), subscription.clone())
            .await
            .unwrap();
        assert_eq!(
            recipient.snapshot().await.unwrap().cursor,
            registered.cursor
        );
        let mut conflict = subscription.clone();
        conflict.once = !subscription.once;
        assert!(
            scopes
                .register_watcher(owner.clone(), conflict)
                .await
                .is_err()
        );
        scopes
            .cancel_watcher(owner.clone(), subscription.id)
            .await
            .unwrap();
        let cancelled = recipient.snapshot().await.unwrap().cursor;
        scopes
            .register_watcher(owner.clone(), subscription.clone())
            .await
            .unwrap();
        assert_eq!(recipient.snapshot().await.unwrap().cursor, cancelled);
        scopes
            .replace_watcher(owner.clone(), original.clone(), edited.clone())
            .await
            .unwrap();
        assert_eq!(recipient.snapshot().await.unwrap().cursor, cancelled);
        host.shutdown().await.unwrap();
        let source_path = data
            .path()
            .join("runtime-v1/sessions")
            .join(source_id.to_string());
        std::fs::rename(source_path, data.path().join("unavailable-source")).unwrap();
        let restored_host = RuntimeHost::default();
        restored_host
            .attach_session(
                RuntimeStore::open(data.path())
                    .unwrap()
                    .open_session(owner.session_id.0)
                    .unwrap(),
            )
            .unwrap();
        let (notices, _received) = mpsc::unbounded_channel();
        let restored = Scopes::empty(
            data.path(),
            restored_host.clone(),
            None,
            Arc::new(prompts::Prompts::new(notices)),
        );
        restored
            .register_watcher(owner.clone(), subscription)
            .await
            .unwrap();
        restored
            .replace_watcher(owner.clone(), original, edited)
            .await
            .unwrap();
        assert!(restored_host.session(source_id).is_err());
        assert_eq!(
            restored_host
                .flow(&owner)
                .await
                .unwrap()
                .snapshot()
                .await
                .unwrap()
                .cursor,
            cancelled
        );
        restored_host.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn projectless_management_entry_can_bind_without_model_work() {
        let data = tempfile::tempdir().unwrap();
        let config = ConfigHub::from_config_dir(data.path().join("config"));
        std::fs::create_dir_all(config.config_dir()).unwrap();
        std::fs::write(config.config_dir().join("config.toml"), "").unwrap();
        let host = RuntimeHost::default();
        let (notices, _received) = mpsc::unbounded_channel();
        let scopes = Arc::new(Scopes::empty(
            data.path(),
            host.clone(),
            None,
            Arc::new(prompts::Prompts::new(notices)),
        ));
        let flow = scopes.open_management(config.clone()).await.unwrap();
        let scope = scopes.open(flow.session_id.0).await.unwrap();
        let worker = host.flow(&flow).await.unwrap();
        scope.bind(&worker).await.unwrap();
        assert!(worker.context().messages_full().is_empty());
        let mut selected = worker.descriptor().await.unwrap();
        selected.address.instance_id = atman_rt::FlowInstanceId(Uuid::now_v7().into());
        selected.creation_request = Uuid::now_v7();
        let selected_address = selected.address.clone();
        let session = host.session(flow.session_id.0).unwrap();
        session.create_flow(selected).await.unwrap();
        session
            .select_default(
                session.snapshot().await.unwrap().cursor,
                selected_address.instance_id.clone(),
            )
            .await
            .unwrap();
        assert_eq!(
            scopes.open_management(config).await.unwrap(),
            selected_address
        );
        assert!(
            session
                .scheduling_status(selected_address.instance_id)
                .await
                .unwrap()
                .is_none()
        );
        host.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn management_navigation_retains_identity_configuration_and_execution_gates() {
        let data = tempfile::tempdir().unwrap();
        let config = ConfigHub::from_config_dir(data.path().join("config"));
        std::fs::create_dir_all(config.config_dir()).unwrap();
        std::fs::write(config.config_dir().join("config.toml"), "").unwrap();
        std::fs::write(
            config.config_dir().join("on_session_start.at"),
            "flow startup() -> string { return final.answer(message: \"ready\") }",
        )
        .unwrap();
        let host = RuntimeHost::default();
        let (notices, _received) = mpsc::unbounded_channel();
        let scopes = Arc::new(Scopes::empty(
            data.path(),
            host.clone(),
            None,
            Arc::new(prompts::Prompts::new(notices)),
        ));
        let (first, second) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(
                scopes.open_management(config.clone()),
                scopes.open_management(config.clone())
            )
        })
        .await
        .unwrap();
        let flow = first.unwrap();
        assert_eq!(flow, second.unwrap());
        let profile = scopes.profile().await.unwrap();
        let initial_profile = profile.snapshot().await.unwrap();
        let binding = initial_profile.profile.management.as_ref().unwrap();
        assert_eq!(binding.session.id, flow.session_id.0);
        assert!(binding.session.project.is_none());
        assert!(binding.grants.is_empty());
        assert_eq!(
            binding.session.configuration,
            SessionConfiguration::Atman(config.source())
        );
        let session = host.session(flow.session_id.0).unwrap();
        let worker = host.flow(&flow).await.unwrap();
        let snapshot = worker.snapshot().await.unwrap();
        assert_eq!(snapshot.pending.len(), 1);
        assert!(worker.context().messages_full().is_empty());
        assert!(
            session
                .scheduling_status(flow.instance_id.clone())
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(session.snapshot().await.unwrap().catalog.flows.len(), 1);
        let pause = Uuid::now_v7().into();
        worker
            .transition(
                snapshot.state.revision(),
                FlowTransition::ExecutionPaused { key: pause },
            )
            .await
            .unwrap();
        let paused = worker.snapshot().await.unwrap();
        // A different caller configuration and deleted source cannot reinitialize a committed entry.
        std::fs::remove_file(config.config_dir().join("commands/agent.at")).unwrap();
        let other_config = ConfigHub::from_config_dir(data.path().join("other-config"));
        assert_eq!(
            scopes.open_management(other_config.clone()).await.unwrap(),
            flow
        );
        assert_eq!(worker.snapshot().await.unwrap().cursor, paused.cursor);
        assert_eq!(
            profile.snapshot().await.unwrap().profile.cursor,
            initial_profile.profile.cursor
        );
        assert!(!other_config.config_dir().exists());
        worker
            .transition(paused.state.revision(), FlowTransition::CloseRequested)
            .await
            .unwrap();
        worker
            .transition(
                worker.state().await.unwrap().revision(),
                FlowTransition::Closed,
            )
            .await
            .unwrap();
        let closed = worker.snapshot().await.unwrap();
        assert_eq!(scopes.open_management(config.clone()).await.unwrap(), flow);
        assert_eq!(worker.snapshot().await.unwrap().cursor, closed.cursor);
        host.shutdown().await.unwrap();
        drop(worker);
        drop(session);
        drop(scopes);

        let host = RuntimeHost::default();
        let (notices, _received) = mpsc::unbounded_channel();
        let scopes = Arc::new(Scopes::empty(
            data.path(),
            host.clone(),
            None,
            Arc::new(prompts::Prompts::new(notices)),
        ));
        assert_eq!(scopes.open_management(config).await.unwrap(), flow);
        assert_eq!(
            host.flow(&flow)
                .await
                .unwrap()
                .snapshot()
                .await
                .unwrap()
                .cursor,
            closed.cursor
        );
        assert_eq!(
            RuntimeStore::session_ids(data.path()).unwrap(),
            [flow.session_id.0]
        );
        host.shutdown().await.unwrap();
    }
}
