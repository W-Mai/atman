//! Persistent view attachment: one committed source and one immutable control address.

use std::{io, num::NonZeroUsize, sync::Arc};

use atman_runtime::{
    flow_runtime::{FlowView, FlowWorker},
    projection::flow::LegacyFlowView,
    session::FormRegistry,
};

use crate::{
    ControlSender, TuiControl, TuiHandle,
    app::AppState,
    control::{BoundControl, ViewAddress, ViewBinding},
};

mod preparation;
pub use preparation::ViewPreparation;
mod live;
pub use live::LiveSource;
mod remote;
use remote::RemoteQuestionSource;
pub use remote::RemoteQuestionView;
pub(crate) use remote::reasoning_selection;
pub use remote::{
    RemoteApprovals, RemoteConversation, RemoteGoal, RemoteLive, RemoteResources, RemoteSource,
    RemoteWorkflow,
};
pub(crate) mod reading;

/// A live commit reader or a complete immutable archive, independent of surface placement.
pub enum FlowViewSource {
    Preparing(Box<ViewPreparation>),
    Live(Box<LiveSource>),
    Remote(RemoteSource),
    RemoteQuestion(RemoteQuestionSource),
    Archive {
        view: Box<FlowView>,
        delivered: bool,
    },
    Legacy {
        view: Box<LegacyFlowView>,
        delivered: bool,
    },
}

pub enum FlowViewContent<'a> {
    Remote {
        address: ViewAddress,
        conversation: std::sync::Arc<RemoteConversation>,
        live: RemoteLive,
    },
    RemoteQuestion {
        address: ViewAddress,
        view: std::sync::Arc<RemoteQuestionView>,
    },
    Initial {
        document: Box<crate::flow_view::FlowViewModel>,
        history: Vec<String>,
    },
    History {
        previous: atman_runtime::flow_store::branches::HistoryHead,
        document: Box<crate::flow_view::FlowViewModel>,
    },
    Instance(&'a FlowView),
    Materialized {
        view: &'a FlowView,
        tools: &'a crate::history::MaterializedTools,
    },
    Legacy(&'a LegacyFlowView),
}

impl<'a> From<&'a FlowView> for FlowViewContent<'a> {
    fn from(view: &'a FlowView) -> Self {
        Self::Instance(view)
    }
}

impl crate::flow_view::FlowViewModel {
    pub fn sync_content<'a>(
        &mut self,
        source: impl Into<FlowViewContent<'a>>,
        output: Option<&atman_runtime::tools::tool_output::OutputStore>,
    ) -> io::Result<bool> {
        match source.into() {
            FlowViewContent::Initial { document, .. } => {
                crate::render_work::discard(std::mem::replace(self, *document));
                Ok(true)
            }
            FlowViewContent::History { previous, document } => {
                self.install_history(&previous, *document)
            }
            FlowViewContent::Remote {
                address,
                conversation,
                live,
            } => {
                self.remote.address = Some(address);
                let changed = self.sync_remote(&conversation, live.drafts)?;
                let mut workflows = live.workflows;
                if workflows.is_empty()
                    && let Some(single) = live.workflow
                {
                    workflows.push(single);
                }
                let workflow = self.sync_remote_workflows(&conversation, &workflows);
                let terminals = self.sync_remote_terminals(&conversation, live.terminals, changed);
                Ok(workflow || terminals || changed)
            }
            FlowViewContent::RemoteQuestion { address, view } => {
                self.sync_remote_question(address, &view)
            }
            FlowViewContent::Instance(view) => self.sync_view(view, output),
            FlowViewContent::Materialized { view, tools } => self.sync_materialized(view, tools),
            FlowViewContent::Legacy(view) => self.sync_legacy(view, output),
        }
    }
}

impl FlowViewSource {
    /// Bind a native reader to retained background artifact preparation and local read progress.
    pub fn live(reader: atman_runtime::flow_runtime::FlowViewReader) -> Self {
        Self::Live(Box::new(LiveSource::new(reader)))
    }

    /// Bind a native reader and its original tool output store before background preparation.
    pub fn live_with_output(
        reader: atman_runtime::flow_runtime::FlowViewReader,
        output: std::sync::Arc<atman_runtime::tools::tool_output::OutputStore>,
    ) -> Self {
        let mut source = LiveSource::new(reader);
        source.set_output(Some(output));
        Self::Live(Box::new(source))
    }
    pub(crate) fn read_started_at(&self) -> Option<std::time::Instant> {
        match self {
            Self::Live(reader) => reader.read_started_at(),
            _ => None,
        }
    }

    pub(crate) fn subscribe_read_progress(
        &self,
    ) -> Option<tokio::sync::watch::Receiver<Option<std::time::Instant>>> {
        match self {
            Self::Live(reader) => Some(reader.subscribe_read_progress()),
            _ => None,
        }
    }

    pub(crate) fn address(&self) -> ViewAddress {
        match self {
            Self::Preparing(preparation) => preparation.address.clone(),
            Self::Live(reader) => reader.address().clone().into(),
            Self::Remote(source) => source.address.clone(),
            Self::RemoteQuestion(source) => source.address.clone(),
            Self::Archive { view, .. } => view.transcript().flow().clone().into(),
            Self::Legacy { view, .. } => ViewAddress::Legacy {
                session: view.session_id(),
                owner: view.owner().clone(),
            },
        }
    }

    pub(crate) fn set_pending_offset(&mut self, offset: usize) {
        if let Self::Preparing(preparation) = self {
            preparation.set_pending_offset(offset);
        }
        if let Self::Live(reader) = self {
            reader.set_pending_offset(offset);
        }
    }
    pub async fn next(&mut self) -> io::Result<FlowViewContent<'_>> {
        if matches!(self, Self::Preparing(_)) {
            return self.finish_initial().await;
        }
        self.read_content().await
    }

    async fn read_content(&mut self) -> io::Result<FlowViewContent<'_>> {
        match self {
            Self::Preparing(_) => Err(io::Error::other("view source is already preparing")),
            Self::Live(reader) => reader.next(false).await,
            Self::Remote(source) => source.next().await,
            Self::RemoteQuestion(source) => source.next().await,
            Self::Archive { view, delivered } if !*delivered => {
                *delivered = true;
                Ok(FlowViewContent::Instance(view))
            }
            Self::Legacy { view, delivered } if !*delivered => {
                *delivered = true;
                Ok(FlowViewContent::Legacy(view))
            }
            Self::Archive { .. } | Self::Legacy { .. } => std::future::pending().await,
        }
    }

    pub async fn refresh(&mut self) -> io::Result<FlowViewContent<'_>> {
        if matches!(self, Self::Preparing(_)) {
            return self.finish_initial().await;
        }
        self.refresh_content().await
    }

    async fn refresh_content(&mut self) -> io::Result<FlowViewContent<'_>> {
        match self {
            Self::Preparing(_) => Err(io::Error::other("view source is already preparing")),
            Self::Live(reader) => reader.next(true).await,
            Self::Remote(source) => Ok(source.current()),
            Self::RemoteQuestion(source) => Ok(source.current()),
            Self::Archive { view, delivered } => {
                *delivered = true;
                Ok(FlowViewContent::Instance(view))
            }
            Self::Legacy { view, delivered } => {
                *delivered = true;
                Ok(FlowViewContent::Legacy(view))
            }
        }
    }

    fn current_content(&mut self) -> io::Result<FlowViewContent<'_>> {
        match self {
            Self::Live(reader) => reader.current(),
            Self::Remote(source) => Ok(source.current()),
            Self::RemoteQuestion(source) => Ok(source.current()),
            Self::Archive { view, .. } => Ok(FlowViewContent::Instance(view)),
            Self::Legacy { view, .. } => Ok(FlowViewContent::Legacy(view)),
            Self::Preparing(_) => Err(io::Error::other("view is still preparing")),
        }
    }
}

pub(crate) async fn read_progress_changed(
    receiver: &mut Option<tokio::sync::watch::Receiver<Option<std::time::Instant>>>,
) {
    let Some(receiver) = receiver else {
        return std::future::pending().await;
    };
    if receiver.changed().await.is_err() {
        return std::future::pending().await;
    }
    let started = *receiver.borrow_and_update();
    if let Some(started) = started {
        tokio::time::sleep_until((started + crate::loading::REFRESH_DELAY).into()).await;
    }
}

impl TuiHandle {
    pub fn from_projects(
        host: &str,
        commands: tokio::sync::mpsc::UnboundedSender<BoundControl>,
    ) -> Self {
        let binding = ViewBinding {
            view_id: uuid::Uuid::now_v7(),
            revision: 1,
            flow: ViewAddress::Directory { host: host.into() },
        };
        Self::history_view(None, binding, commands, None, None)
    }

    pub fn from_remote_question(
        question: crate::quick_ask::QuickAsk,
        latest: tokio::sync::watch::Receiver<std::sync::Arc<RemoteQuestionView>>,
        binding: ViewBinding,
        commands: tokio::sync::mpsc::UnboundedSender<BoundControl>,
        project: Option<String>,
    ) -> io::Result<Self> {
        let position = latest.borrow().position.clone();
        if question
            .bound_flow(&binding.flow)
            .is_none_or(|flow| flow.instance_id.0.0 != position.flow_id)
        {
            return Err(io::Error::other(
                "remote question source does not match its view",
            ));
        }
        let source =
            FlowViewSource::RemoteQuestion(RemoteQuestionSource::new(binding.flow.clone(), latest))
                .prepare_initial(None, None, true);
        let mut handle = Self::history_view(
            Some(source),
            binding,
            commands,
            Some("Quick Ask".into()),
            project,
        );
        handle.quick_ask = Some(question);
        Ok(handle)
    }
    pub fn from_remote(
        latest: tokio::sync::watch::Receiver<std::sync::Arc<RemoteConversation>>,
        live: tokio::sync::watch::Receiver<RemoteLive>,
        binding: ViewBinding,
        commands: tokio::sync::mpsc::UnboundedSender<BoundControl>,
        title: Option<String>,
        project: Option<String>,
    ) -> io::Result<Self> {
        let ViewAddress::Remote { flow, .. } = &binding.flow else {
            return Err(io::Error::other("remote view has no Host binding"));
        };
        let observed = latest.borrow().page.flow.clone();
        if observed.session_id.0 != flow.session_id.0
            || observed.instance_id != flow.instance_id.0.0
        {
            return Err(io::Error::other(
                "remote conversation does not match its view",
            ));
        }
        let mut handle = Self::history_view(
            Some(FlowViewSource::Remote(RemoteSource::new(
                binding.flow.clone(),
                latest,
                live,
            ))),
            binding,
            commands,
            title,
            project,
        );
        handle.settings =
            crate::settings::SettingsSource::unavailable("Host settings have no remote reader");
        Ok(handle)
    }

    pub fn from_archive(
        view: FlowView,
        binding: ViewBinding,
        commands: tokio::sync::mpsc::UnboundedSender<BoundControl>,
        title: Option<String>,
        project: Option<String>,
    ) -> io::Result<Self> {
        if binding.flow.instance() != Some(view.transcript().flow())
            || !matches!(
                view.transcript().content(),
                Some(atman_runtime::flow_store::view::FlowContentSummary::History(_))
            )
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "archive view binding mismatch",
            ));
        }
        Ok(Self::history_view(
            Some(FlowViewSource::Archive {
                view: Box::new(view),
                delivered: false,
            }),
            binding,
            commands,
            title,
            project,
        ))
    }

    pub fn from_legacy(
        view: LegacyFlowView,
        binding: ViewBinding,
        commands: tokio::sync::mpsc::UnboundedSender<BoundControl>,
        title: Option<String>,
        project: Option<String>,
    ) -> io::Result<Self> {
        let expected = ViewAddress::Legacy {
            session: view.session_id(),
            owner: view.owner().clone(),
        };
        if binding.flow != expected {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "legacy view binding mismatch",
            ));
        }
        Ok(Self::history_view(
            Some(FlowViewSource::Legacy {
                view: Box::new(view),
                delivered: false,
            }),
            binding,
            commands,
            title,
            project,
        ))
    }

    /// A blank question owns an independent mailbox and no Session, reader or source history.
    pub fn from_question_draft(
        question: crate::quick_ask::QuickAsk,
        binding: ViewBinding,
        commands: tokio::sync::mpsc::UnboundedSender<BoundControl>,
        settings: crate::settings::SettingsSource,
        project: Option<String>,
    ) -> io::Result<Self> {
        if !matches!(question.phase(), crate::quick_ask::Phase::Draft)
            || binding.flow != question.address()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "question draft binding mismatch",
            ));
        }
        let mut handle =
            Self::history_view(None, binding, commands, Some("Quick Ask".into()), project);
        handle.settings = settings;
        handle.quick_ask = Some(question);
        Ok(handle)
    }

    fn history_view(
        source: Option<FlowViewSource>,
        binding: ViewBinding,
        commands: tokio::sync::mpsc::UnboundedSender<BoundControl>,
        title: Option<String>,
        project: Option<String>,
    ) -> Self {
        let session_id = binding
            .flow
            .session_id()
            .map(|id| id.to_string())
            .unwrap_or_default();
        let (sender, replies) = ControlSender::for_flow(binding, commands);
        Self {
            quick_ask: None,
            settings: crate::settings::SettingsSource::unavailable(
                "Archived flow has no execution settings",
            ),
            session_id,
            session_dir: String::new(),
            session_name: title,
            session_name_rx: None,
            continued_session: None,
            project_root: project,
            projects: Vec::new(),
            goal: None,
            stream_rx: None,
            task_event_rx: None,
            submit_tx: None,
            note_rx: None,
            shutdown_rx: None,
            exit_view: None,
            control_tx: Some(sender),
            cmd_rx: None,
            control_reply_rx: Some(replies),
            flow_view: source,
            live_output: None,
            activity: None,
            project_session: None,
            host_directory: None,
            initial_items: Vec::new(),
            goal_rx: None,
            context_rx: None,
            attach_rx: None,
            todos_rx: None,
            plans_rx: None,
            trust_rx: None,
            input_preferences: None,
            compact_review_rx: None,
            form_rx: None,
            form_registry: None,
            injection_rx: None,
            queued_submission_rx: None,
            flow_names: Vec::new(),
            session: None,
            startup_card: None,
            startup_intro: None,
            onboarding_recommended: false,
            trust: Default::default(),
            task_registry: None,
            permission_client: None,
            boot_toasts: Vec::new(),
        }
    }

    /// Bind the modal and Projects status to the same native form registry.
    pub fn observe_native_forms(&mut self, worker: &FlowWorker, forms: &Arc<FormRegistry>) {
        self.form_rx = Some(forms.subscribe_for(worker.context().deferred_form_inbox()));
        self.form_registry = Some(forms.clone());
    }

    pub async fn from_flow(
        worker: &FlowWorker,
        binding: ViewBinding,
        commands: tokio::sync::mpsc::UnboundedSender<BoundControl>,
        config: atman_runtime::config_hub::ConfigHub,
    ) -> io::Result<Self> {
        if binding.flow.instance() != Some(worker.address()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "view binding does not match flow",
            ));
        }
        let mut handle = Self::from_session(worker.context());
        if !worker
            .context()
            .model_registry()
            .is_some_and(|models| std::sync::Arc::ptr_eq(models, config.models()))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "view configuration does not match flow model scope",
            ));
        }
        handle.settings = config.into();
        handle.activity = Some(worker.subscribe_activity().await?);
        handle.project_session = worker.observe_session_directory().ok();
        handle.host_directory = worker.observe_host_directory().ok();
        handle.task_registry = Some(worker.resources().tasks().clone());
        handle.live_output = Some(worker.subscribe_live_output());
        handle.flow_view = Some(FlowViewSource::live(
            worker
                .subscribe_view(NonZeroUsize::new(64).unwrap())
                .await?,
        ));
        let (sender, replies) = ControlSender::for_flow(binding, commands);
        handle.control_tx = Some(sender);
        handle.control_reply_rx = Some(replies);
        // Persistent state is captured with the transcript, never from parallel watches.
        handle.goal_rx = None;
        handle.todos_rx = None;
        handle.plans_rx = None;
        handle.injection_rx = None;
        handle.queued_submission_rx = None;
        handle.attach_rx = None;
        Ok(handle)
    }
}

impl AppState {
    pub(crate) fn sync_live_output(
        &mut self,
        snapshot: atman_runtime::flow_runtime::live::LiveOutputSnapshot,
    ) -> io::Result<()> {
        if self.items.sync_live(snapshot)? {
            self.items_version = self.items_version.wrapping_add(1);
            self.streaming = self.items.has_live_output();
            self.mark_visual_dirty();
        }
        Ok(())
    }

    pub(crate) fn sync_instance_permissions(&mut self) {
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let (requests, groups) = session
            .permission_broker()
            .user_list(&session.id().to_string());
        self.pending_permissions = requests
            .into_iter()
            .map(|request| {
                let memberships = groups
                    .iter()
                    .filter(|group| group.request_ids.contains(&request.request_id))
                    .map(|group| group.group_id.clone())
                    .collect();
                let payload = atman_runtime::permission_audit::PermissionRequestAudit::from_request(
                    &request,
                    memberships,
                    None,
                    request.requested_at,
                );
                (
                    request.request_id.clone(),
                    crate::app::PendingPermission {
                        one_time_only: false,
                        session_flow_grant: payload.provenance.flow_access.is_some(),
                        preview: request.intent.preview,
                        request_id: request.request_id,
                        revision: request.revision,
                        payload,
                    },
                )
            })
            .collect();
        self.pending_permission_groups = groups
            .into_iter()
            .map(|group| {
                let payload = atman_runtime::permission_audit::PermissionGroupAudit::from_group(
                    &group,
                    &session.id().to_string(),
                    chrono::Utc::now(),
                );
                let expanded = self
                    .pending_permission_groups
                    .get(&group.group_id)
                    .is_some_and(|group| group.expanded);
                (
                    group.group_id.clone(),
                    crate::app::PendingPermissionGroup {
                        group_id: group.group_id,
                        revision: group.revision,
                        payload,
                        expanded,
                    },
                )
            })
            .collect();
        self.grouped_permission_request_ids = self
            .pending_permission_groups
            .values()
            .flat_map(|group| group.payload.request_ids.iter().cloned())
            .collect();
        self.mark_visual_dirty();
    }

    pub(crate) fn sync_flow_view<'a>(
        &mut self,
        view: impl Into<FlowViewContent<'a>>,
    ) -> io::Result<()> {
        let mut view = view.into();
        let mut inbox = None;
        let mut interaction_waiting = false;
        if let FlowViewContent::Remote {
            address,
            conversation: remote,
            live,
            ..
        } = &view
        {
            inbox = Some((address.clone(), remote.clone()));
            interaction_waiting =
                live.waiting_interaction
                    .as_ref()
                    .is_some_and(|(generation, head)| {
                        generation == &remote.generation && head == &remote.page.head
                    });
            self.goal = remote
                .goal
                .record
                .as_ref()
                .map(|goal| goal.objective.clone());
            let same_head = self.items.remote.head.as_ref() == Some(&remote.head());
            if let Some(overview) = &remote.overview
                && (!same_head
                    || self.items.remote.overview.as_ref().is_none_or(|previous| {
                        previous.planning.revision != overview.planning.revision
                    }))
            {
                (self.plans, self.todos) = remote::planning(&overview.planning);
            } else if !same_head && remote.overview.is_none() {
                self.plans.clear();
                self.todos.clear();
            }
            if let Some(context) = &remote.context {
                self.replace_context_snapshot(context.context.clone());
                if remote.disconnected.is_none()
                    && let Some(composer) = &context.composer
                {
                    self.install_remote_trust(composer);
                }
            }
            let observed = live
                .approvals
                .as_ref()
                .filter(|queue| remote.disconnected.is_none() && queue.head == remote.page.head);
            let current = self.items.remote.approvals.as_ref();
            let changed = match (current, observed) {
                (Some(current), Some(observed)) => !std::sync::Arc::ptr_eq(current, observed),
                (None, None) => false,
                _ => true,
            };
            if changed {
                self.items.remote.approvals = observed.cloned();
                self.install_remote_approvals(observed.map(std::sync::Arc::as_ref));
            }
            if let Some(terminals) = live.terminals.as_ref().filter(|terminals| {
                remote.disconnected.is_none() && terminals.generation == remote.generation
            }) {
                self.sync_remote_task_snapshots(remote.page.flow.session_id.0, terminals);
            }
        }
        if let FlowViewContent::Initial { history, .. } = &mut view {
            self.prepared_input_history = Some(std::mem::take(history));
        }
        if let FlowViewContent::RemoteQuestion { view, .. } = &view {
            if let Some(question) = &self.question {
                question.observe_remote(view.position.clone());
            }
        }
        let output = self.session.as_ref().map(|session| session.output_store());
        let before = self.items.revision_clock();
        let source = self.items.identity();
        let reading = matches!(&view, FlowViewContent::History { .. })
            .then(|| {
                self.history_reading.capture(
                    &self.items,
                    &self.layout_cache,
                    self.scroll_offset,
                    self.follow_tail,
                )
            })
            .flatten();
        self.items.sync_content(view, output.as_deref())?;
        let replaced = source != self.items.identity();
        if replaced {
            self.observed_cross_session_events.clear();
            self.cross_session_events_seeded = false;
            self.retire_document_interactions();
            if let Some(reading) = reading {
                self.pause_tail_following();
                let (offset, follow) = self.history_reading.install(reading, &self.items);
                self.scroll_offset = offset;
                self.follow_tail = follow;
            } else {
                self.history_reading = Default::default();
            }
        }
        if let Some((address, remote)) = inbox {
            let approval_waiting = self
                .items
                .remote
                .approvals
                .as_ref()
                .is_some_and(|queue| !queue.requests.is_empty() || !queue.groups.is_empty());
            self.project_sidebar.lock().unwrap().observe_remote_status(
                &address,
                &remote,
                approval_waiting || interaction_waiting,
            );
            self.sync_remote_inbox(address, &remote);
        }
        self.flow_loading = None;
        self.flow_view_error = None;
        if let Some(snapshot) = self.items.snapshot() {
            let flow = snapshot.status.execution.address().clone();
            let items = snapshot
                .pending
                .iter()
                .cloned()
                .map(|entry| crate::submission_queue::QueueItem::Instance {
                    flow: flow.clone(),
                    entry: Box::new(entry),
                })
                .collect();
            self.sync_queue(items);
        }
        if self.startup_card.is_some()
            && (self.items.has_work_input()
                || self.items.iter().any(|item| {
                    matches!(
                        item,
                        crate::app::OutputItem::UserTurn { .. }
                            | crate::app::OutputItem::Interjection { .. }
                    )
                }))
        {
            self.startup_card = None;
            self.startup_intro = None;
        }
        self.streaming = self.items.has_live_output();
        if self.items.remote.address.is_some() {
            for (index, item) in self.items.iter().enumerate() {
                if let crate::app::OutputItem::Terminal { handle, .. } = item {
                    self.handle_index.insert(handle.clone(), index);
                }
            }
        }
        self.sync_workflow_activity();
        if replaced || self.items.revision_clock() != before {
            self.items_version = self.items_version.wrapping_add(1);
        }
        if let Some(snapshot) = self.items.snapshot() {
            self.goal = snapshot
                .status
                .goal
                .as_ref()
                .map(|goal| goal.objective.clone());
            self.todos = snapshot.planning.todos.clone();
            self.plans = snapshot.planning.plans.clone();
        }
        self.mark_visual_dirty();
        Ok(())
    }

    fn install_remote_approvals(&mut self, queue: Option<&RemoteApprovals>) {
        let previous_front = self.pending_permissions.keys().next().cloned();
        let requests = queue.into_iter().flat_map(|queue| &queue.requests);
        self.pending_permissions = requests
            .map(|request| (request.request_id.clone(), request.clone()))
            .collect();
        let next_front = self.pending_permissions.keys().next().cloned();
        if next_front != previous_front {
            self.approval_scope_index = 0;
        }
        let groups = queue.into_iter().flat_map(|queue| &queue.groups);
        self.pending_permission_groups = groups
            .map(|group| {
                let mut group = group.clone();
                group.expanded = self
                    .pending_permission_groups
                    .get(&group.group_id)
                    .is_some_and(|previous| previous.expanded);
                (group.group_id.clone(), group)
            })
            .collect();
        self.grouped_permission_request_ids = self
            .pending_permission_groups
            .values()
            .flat_map(|group| group.payload.request_ids.iter().cloned())
            .collect();
    }

    fn sync_remote_task_snapshots(
        &mut self,
        session_id: uuid::Uuid,
        terminals: &crate::remote_terminal::RemoteTerminals,
    ) {
        use atman_runtime::{TaskId, TaskKind, TaskSnapshot, TaskStatus};
        let now = std::time::Instant::now();
        let previous: std::collections::HashMap<
            TaskId,
            (std::time::Instant, Option<std::time::Instant>),
        > = self
            .task_snapshots
            .iter()
            .map(|snap| (snap.id.clone(), (snap.started_at, snap.ended_at)))
            .collect();
        let session = session_id.to_string();
        let next = terminals
            .tasks
            .iter()
            .map(|terminal| {
                let id = TaskId(terminal.task.id);
                let status = if !terminal.task.finished {
                    TaskStatus::Running
                } else {
                    let lower = terminal.task.status.to_ascii_lowercase();
                    if lower.contains("kill") || lower.contains("cancel") {
                        TaskStatus::Killed
                    } else if lower.contains("fail")
                        || lower.contains("error")
                        || terminal.exit_code.is_some_and(|code| code != 0)
                    {
                        TaskStatus::Err
                    } else {
                        TaskStatus::Ok
                    }
                };
                let (started_at, prev_ended) = previous.get(&id).copied().unwrap_or((now, None));
                let ended_at = if terminal.task.finished {
                    Some(prev_ended.unwrap_or(now))
                } else {
                    None
                };
                TaskSnapshot {
                    id,
                    kind: TaskKind::Terminal,
                    label: terminal.task.label.clone(),
                    command: terminal.task.command.clone(),
                    status,
                    started_at,
                    ended_at,
                    source_handle: format!("{}:{}", terminals.generation, terminal.task.id),
                    session_id: session.clone(),
                    workspace_id: None,
                    flow_run_id: None,
                    termination: None,
                }
            })
            .collect::<Vec<_>>();
        self.task_snapshots = next;
    }

    pub(crate) fn goal_record(&self) -> Option<atman_runtime::memory::goal::GoalRecord> {
        if let Some(snapshot) = self.items.snapshot() {
            return snapshot.status.goal.clone();
        }
        if let Some(remote) = &self.items.remote.goal {
            return remote.record.clone();
        }
        self.session
            .as_ref()
            .and_then(|session| session.goal_control.record())
    }

    pub(crate) fn goal_presentation(&self) -> Option<crate::agent_presentation::GoalPresentation> {
        if let Some(snapshot) = self.items.snapshot() {
            snapshot.status.goal.as_ref()?;
            return Some(crate::agent_presentation::GoalPresentation::for_instance(
                snapshot,
            ));
        }
        if let Some(remote) = &self.items.remote.goal {
            let goal = remote.record.as_ref()?;
            return Some(crate::agent_presentation::GoalPresentation::for_record(
                goal,
                remote.editable,
            ));
        }
        let snapshot = self.session.as_ref()?.goal_control.snapshot();
        snapshot.goal.as_ref()?;
        Some(crate::agent_presentation::GoalPresentation::new(&snapshot))
    }

    pub(crate) fn goal_toggle_control(&self) -> Option<TuiControl> {
        let goal = self.goal_record()?;
        let action = self.goal_presentation()?.action?;
        if let Some(remote) = &self.items.remote.goal {
            return Some(TuiControl::EditRemoteGoal {
                request_id: None,
                edit: Box::new(remote.edit(
                    remote.head.clone(),
                    Some((goal.id, goal.revision)),
                    action,
                )),
            });
        }
        Some(TuiControl::GoalControl {
            request_id: None,
            target: None,
            goal_id: Some(goal.id),
            revision: Some(goal.revision),
            action,
        })
    }
}
